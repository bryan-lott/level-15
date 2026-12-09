//! Selftest only: a wall-clock sampling profiler for the GTK main thread (the UI process's one
//! thread that runs GTK and WebKit's UI-side code). `perf` is not available here, so a 1 kHz
//! CLOCK_MONOTONIC timer signals that thread, the handler records `backtrace()`, and `dump` writes
//! the samples with names from `dladdr` (exported symbols only: GTK, cairo, pixman, libc and
//! libwayland resolve by function, WebKit's internals by library). Because the timer counts wall
//! time, a thread that waits shows its wait (poll, futex, ...) as a stack too.
//! `L15_SELFTEST_PROFILE=file` turns it on; `scripts/ui-profile.py` summarizes the file.
use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_SAMPLES: usize = 40_000;
const DEPTH: usize = 40;
const WORDS: usize = DEPTH + 2; // time, depth, frames
#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicUsize = AtomicUsize::new(0);
static BUF: [AtomicUsize; MAX_SAMPLES * WORDS] = [ZERO; MAX_SAMPLES * WORDS];
static N: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    fn backtrace(buf: *mut *mut libc::c_void, size: libc::c_int) -> libc::c_int;
}

extern "C" fn on_signal(_: libc::c_int) {
    let i = N.fetch_add(1, Ordering::Relaxed);
    if i >= MAX_SAMPLES {
        return;
    }
    let mut frames = [std::ptr::null_mut::<libc::c_void>(); DEPTH];
    // SAFETY: `frames` holds DEPTH pointers. backtrace is not formally async-signal-safe, but
    // it was called once before the timer started (so its unwinder is loaded) and the signal only
    // ever interrupts the thread that is being profiled.
    let d = unsafe { backtrace(frames.as_mut_ptr(), DEPTH as libc::c_int) }.max(0) as usize;
    let base = i * WORDS;
    BUF[base].store(crate::trace::mono_ns() as usize, Ordering::Relaxed);
    BUF[base + 1].store(d, Ordering::Relaxed);
    for (k, f) in frames.iter().take(d).enumerate() {
        BUF[base + 2 + k].store(*f as usize, Ordering::Relaxed);
    }
}

/// Start sampling the calling thread every millisecond.
pub fn start() {
    // SAFETY: plain libc calls with valid arguments; the handler is `extern "C"` and only touches
    // statics.
    unsafe {
        let mut warm = [std::ptr::null_mut::<libc::c_void>(); 8];
        backtrace(warm.as_mut_ptr(), 8);
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_signal as *const () as usize;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGPROF, &sa, std::ptr::null_mut());
        let mut ev: libc::sigevent = std::mem::zeroed();
        ev.sigev_notify = libc::SIGEV_THREAD_ID;
        ev.sigev_signo = libc::SIGPROF;
        ev.sigev_notify_thread_id = libc::syscall(libc::SYS_gettid) as libc::c_int;
        let mut timer: libc::timer_t = std::mem::zeroed();
        libc::timer_create(libc::CLOCK_MONOTONIC, &mut ev, &mut timer);
        let its = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 1_000_000,
            },
            it_value: libc::timespec {
                tv_sec: 0,
                tv_nsec: 1_000_000,
            },
        };
        libc::timer_settime(timer, 0, &its, std::ptr::null_mut());
        TIMER.store(timer as usize, Ordering::SeqCst);
    }
}

static TIMER: AtomicUsize = AtomicUsize::new(0);

fn name(pc: usize, cache: &mut HashMap<usize, String>) -> String {
    cache
        .entry(pc)
        .or_insert_with(|| {
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            // SAFETY: dladdr only reads the address and fills `info`; the strings it returns live as
            // long as the library stays loaded.
            if unsafe { libc::dladdr((pc - 1) as *const libc::c_void, &mut info) } == 0 {
                return format!("?+{pc:x}");
            }
            let lib = unsafe { CStr::from_ptr(info.dli_fname) }
                .to_string_lossy()
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string();
            if info.dli_sname.is_null() {
                format!("{lib}+{:x}", pc - info.dli_fbase as usize)
            } else {
                let s = unsafe { CStr::from_ptr(info.dli_sname) }.to_string_lossy();
                format!("{s} [{lib}]")
            }
        })
        .clone()
}

/// Stop sampling and write `{"syms": [...], "samples": [[t_ns, [sym index, ...]], ...]}`
/// (frames innermost first).
pub fn dump(path: &str) {
    let t = TIMER.load(Ordering::SeqCst);
    if t != 0 {
        // SAFETY: `t` came from timer_create in `start`.
        unsafe { libc::timer_delete(t as libc::timer_t) };
    }
    let n = N.load(Ordering::SeqCst).min(MAX_SAMPLES);
    let mut cache = HashMap::new();
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut syms: Vec<String> = vec![];
    let mut samples: Vec<String> = vec![];
    for i in 0..n {
        let base = i * WORDS;
        let d = BUF[base + 1].load(Ordering::Relaxed).min(DEPTH);
        let mut fr = vec![];
        for k in 0..d {
            let pc = BUF[base + 2 + k].load(Ordering::Relaxed);
            let nm = name(pc, &mut cache);
            let next = ids.len();
            let id = *ids.entry(nm.clone()).or_insert_with(|| {
                syms.push(nm);
                next
            });
            fr.push(id.to_string());
        }
        samples.push(format!(
            "[{},[{}]]",
            BUF[base].load(Ordering::Relaxed),
            fr.join(",")
        ));
    }
    let syms: Vec<String> = syms
        .iter()
        .map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();
    let _ = std::fs::write(
        path,
        format!(
            "{{\"syms\":[{}],\"samples\":[{}]}}",
            syms.join(","),
            samples.join(",")
        ),
    );
}
