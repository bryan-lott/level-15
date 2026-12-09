//! Click tests for `l15-desktop`: the real window, a private Xvfb display, real X11 input.
//!
//! A [`Harness`] starts three child processes of its own (Xvfb on a free display it picks itself
//! with `-displayfd`, an in-memory `l15-api`, and `l15-desktop` built with `--features uitest`) and kills
//! exactly those on drop, also when the test panics. Keys and clicks are sent with `xdotool`
//! through the X server's input path (XTEST), so they travel X -> GTK -> WebKit -> DOM like a
//! user's. What the window shows comes back through the JSON file the app writes when it is
//! built with `uitest` (`L15_UITEST_STATE`): focused element, field values, element rectangles.
//!
//! Tests start with `let Some(h) = harness!("name") else { return };`: that skips with a message
//! when Xvfb, xdotool or the binaries are missing.
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub use l15_client::Client;

/// How long any wait may take before the test fails.
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// Start a harness, or skip the test (print why and return `None`).
#[macro_export]
macro_rules! harness {
    ($name:expr) => {
        $crate::harness!($name, $crate::Options::default())
    };
    ($name:expr, $opts:expr) => {
        match $crate::Harness::start_with($name, $opts) {
            Ok(h) => Some(h),
            Err($crate::Unavailable(why)) => {
                // scripts/uitest.sh (and so CI) sets this: a run that tests nothing must fail.
                if std::env::var_os("L15_UITEST_REQUIRE").is_some() {
                    panic!("{} cannot run and L15_UITEST_REQUIRE is set: {why}", $name);
                }
                eprintln!("SKIPPED {}: {why}", $name);
                None
            }
        }
    };
}

/// Why a test cannot run here.
#[derive(Debug)]
pub struct Unavailable(pub String);

/// One element with a `data-test` id, as the page reports it. Rectangles are viewport pixels.
#[derive(Debug, Clone, Deserialize)]
pub struct Element {
    pub test: String,
    pub id: Option<String>,
    pub text: String,
    /// The element's other `data-*` attributes (`depth`, `slot`, `tier`, `leaving`, ...).
    #[serde(default)]
    pub attrs: std::collections::HashMap<String, String>,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Layout measurements of a card, when the harness was started with
    /// [`Options::metrics`] (see `SNAPSHOT_JS`: body text, line height, line rectangles,
    /// room left under the text).
    #[serde(default)]
    pub m: Option<CardMetrics>,
    /// A card's computed `transition-duration`.
    #[serde(default)]
    pub transition: String,
    /// How a card is drawn (computed colours), for cards.
    #[serde(default)]
    pub look: Option<CardLook>,
}

/// Computed colours of a card (`rgb(...)`/`rgba(...)` strings as the page reports them).
#[derive(Debug, Clone, Deserialize)]
pub struct CardLook {
    pub face: String,
    pub face_image: String,
    pub border: String,
    pub border_px: f64,
    /// The field's background, behind the card.
    pub field: String,
    pub title: String,
    pub title_rule: String,
    pub title_rule_px: f64,
    pub body: String,
}

/// `rgb(r, g, b)` / `rgba(r, g, b, a)` to `[r, g, b]`.
pub fn rgb(css: &str) -> [f64; 3] {
    let inner = css
        .split_once('(')
        .and_then(|(_, r)| r.split_once(')'))
        .map_or("", |(i, _)| i);
    let v: Vec<f64> = inner
        .split(',')
        .filter_map(|x| x.trim().parse().ok())
        .collect();
    assert!(v.len() >= 3, "not an rgb colour: {css:?}");
    [v[0], v[1], v[2]]
}

/// WCAG contrast ratio between two `rgb(...)` colours (1.0 = the same, 21.0 = black on white).
pub fn contrast(a: &str, b: &str) -> f64 {
    let lum = |c: [f64; 3]| {
        let ch = |v: f64| {
            let v = v / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c[0]) + 0.7152 * ch(c[1]) + 0.0722 * ch(c[2])
    };
    let (x, y) = (lum(rgb(a)), lum(rgb(b)));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[derive(Debug, Clone, Deserialize)]
pub struct CardMetrics {
    pub body: String,
    /// Line height of the text, in layout pixels.
    pub lh: f64,
    pub font: f64,
    /// `[top, bottom]` of each line of text, relative to the top of the body.
    pub lines: Vec<[f64; 2]>,
    /// Space between the end of the text and the bottom of the card.
    pub room: f64,
    /// Height of the body box (a card in the background clips it to a line or two).
    pub ch: f64,
    pub w: f64,
    pub h: f64,
}

/// How to start a [`Harness`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// The desktop's animations setting is off (what `prefers-reduced-motion` follows).
    pub reduced_motion: bool,
    /// Measure the cards layout in every snapshot ([`Element::m`]); it costs time
    /// per snapshot, so only the tests that read it ask.
    pub metrics: bool,
}

impl Element {
    /// A `data-*` attribute (`attr("tier")` is `data-tier`).
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).map(String::as_str)
    }
    /// A card in the foreground layer.
    pub fn front(&self) -> bool {
        self.attr("tier") == Some("front") && self.attr("leaving") != Some("true")
    }
    pub fn depth(&self) -> f64 {
        self.attr("depth")
            .and_then(|d| d.parse().ok())
            .unwrap_or(-1.0)
    }
    pub fn slot(&self) -> usize {
        self.attr("slot")
            .and_then(|d| d.parse().ok())
            .unwrap_or(usize::MAX)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Hit {
    pub id: String,
    pub title: String,
}

/// The app's snapshot (see `crates/l15-desktop/src/uitest.rs`).
#[derive(Debug, Clone, Deserialize)]
pub struct State {
    /// Counts snapshots; changes whenever anything shown changed.
    pub n: u64,
    /// `data-test` of the focused element, else `tag:<name>` (`tag:body` when nothing is focused).
    pub focus: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub status: String,
    /// Id of the open card.
    pub open: Option<String>,
    pub hits: Vec<Hit>,
    /// The search query the app has taken in (and listed the hits of).
    #[serde(default)]
    pub query: String,
    /// The page matches `prefers-reduced-motion: reduce`.
    #[serde(default)]
    pub reduced_motion: bool,
    pub elements: Vec<Element>,
}

impl State {
    pub fn element(&self, test: &str) -> Option<&Element> {
        self.elements.iter().find(|e| e.test == test)
    }
    /// The list entry whose title is `title`.
    pub fn hit(&self, title: &str) -> Option<&Element> {
        self.elements
            .iter()
            .find(|e| e.test == "hit" && e.text == title)
    }
    /// The field card for card `id` (present while it is in the field, also while fading out).
    pub fn card(&self, id: &str) -> Option<&Element> {
        self.elements
            .iter()
            .find(|e| e.test == "card" && e.id.as_deref() == Some(id))
    }
    /// Every card in the field.
    pub fn cards(&self) -> impl Iterator<Item = &Element> {
        self.elements.iter().filter(|e| e.test == "card")
    }
    /// The field itself (its `frozen` and `queued` attributes).
    pub fn field(&self) -> Option<&Element> {
        self.element("field")
    }
    /// Is the field frozen (the mouse is over it, or the keyboard is in it)?
    pub fn frozen(&self) -> bool {
        self.field().and_then(|f| f.attr("frozen")) == Some("true")
    }
    /// Is a new ranking waiting for the field to thaw?
    pub fn queued(&self) -> bool {
        self.field().and_then(|f| f.attr("queued")) == Some("true")
    }
    /// The card with keyboard focus in the field.
    pub fn focused_card(&self) -> Option<&Element> {
        self.cards().find(|c| c.attr("focused") == Some("true"))
    }
    /// Where every card in the field is, as the field placed it: (id, slot, depth in tenths)
    /// sorted by id, for comparing two snapshots. A card on its way out does not count. (The
    /// rectangles in `elements` are where a card is on screen right now, which during a
    /// transition is somewhere between two places.)
    pub fn positions(&self) -> Vec<(String, usize, i64)> {
        let mut v: Vec<_> = self
            .cards()
            .filter(|c| c.attr("leaving") != Some("true"))
            .map(|c| {
                (
                    c.id.clone().unwrap_or_default(),
                    c.slot(),
                    (c.depth() * 10.0).round() as i64,
                )
            })
            .collect();
        v.sort();
        v
    }
}

pub struct Harness {
    name: String,
    display: String,
    window: String,
    api_url: String,
    state_file: PathBuf,
    dir: PathBuf,
    /// Spawn order; killed in reverse.
    children: Vec<(&'static str, Child)>,
    opts: Options,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

/// The binaries come from `L15_DESKTOP_BIN` / `L15_API_BIN`, which scripts/uitest.sh sets to
/// copies it made right after building with `--features uitest`. There is no fallback to
/// `target/debug`: a plain `cargo build` (or `cargo test --workspace`) rebuilds the app there
/// without the feature, and a test must not run against that.
fn binary(env: &str) -> Result<PathBuf, Unavailable> {
    let path = std::env::var_os(env).map(PathBuf::from);
    match path {
        Some(p) if p.is_file() => Ok(p),
        _ => Err(Unavailable(format!(
            "{env} is not set to a built binary (run scripts/uitest.sh)"
        ))),
    }
}

/// Make the child get SIGKILL when the thread that spawned it ends, so a test run that is
/// itself killed (Drop never runs) cannot leave an Xvfb, API or app window behind. Harnesses
/// are created and dropped on the test's own thread, which outlives them.
fn die_with_parent(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure runs in the forked child before exec and only calls `prctl`, which is
    // async-signal-safe; it allocates nothing and touches no locks.
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// `text` split into pieces of at most [`TYPE_CHUNK`] characters, on character boundaries.
const TYPE_CHUNK: usize = 100;
fn type_chunks(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let cut = rest
            .char_indices()
            .nth(TYPE_CHUNK)
            .map_or(rest.len(), |(i, _)| i);
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    out
}

/// The first complete (newline-terminated) line of `text` containing `needle`. A line without
/// its newline may still be being written: reading `http://127.` of a half-written address
/// made the app reject it and exit.
fn complete_line(text: &str, needle: &str) -> Option<String> {
    text.split_inclusive('\n')
        .filter_map(|l| l.strip_suffix('\n'))
        .find(|l| l.contains(needle))
        .map(str::to_string)
}

fn wait_for_line(file: &Path, needle: &str, child: &mut Child) -> Result<String, String> {
    let t0 = Instant::now();
    while t0.elapsed() < TIMEOUT {
        if let Some(l) = complete_line(&fs::read_to_string(file).unwrap_or_default(), needle) {
            return Ok(l);
        }
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!("exited early ({st})"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("no line with {needle:?} after {TIMEOUT:?}"))
}

impl Harness {
    /// Start Xvfb, an in-memory API and the app, and wait for the window's first snapshot.
    pub fn start(name: &str) -> Result<Harness, Unavailable> {
        Self::start_with(name, Options::default())
    }

    /// [`Harness::start`] with `opts`.
    pub fn start_with(name: &str, opts: Options) -> Result<Harness, Unavailable> {
        for tool in ["Xvfb", "xdotool"] {
            if !have_tool(tool) {
                return Err(Unavailable(format!("{tool} is not installed")));
            }
        }
        let app_bin = binary("L15_DESKTOP_BIN")?;
        let api_bin = binary("L15_API_BIN")?;
        let dir = std::env::temp_dir().join(format!(
            "l15-uitest-{}-{}",
            std::process::id(),
            name.replace(|c: char| !c.is_alphanumeric(), "_")
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| Unavailable(format!("temp dir: {e}")))?;
        let mut h = Harness {
            name: name.into(),
            display: String::new(),
            window: String::new(),
            api_url: String::new(),
            state_file: dir.join("state.json"),
            dir,
            children: vec![],
            opts,
        };
        // `h` owns the children from here on: an early return or panic kills them (Drop).
        // Past this point the tools exist, so a failure is a bug (in the app or the harness),
        // never a reason to skip: a crashed app must not pass as SKIPPED.
        let fail = |h: &Harness, e: Unavailable| -> ! {
            let keep = workspace_root()
                .join("target/uitest-failures")
                .join(&h.name);
            let _ = fs::create_dir_all(&keep);
            for f in ["xvfb.log", "api.log", "app.log"] {
                let _ = fs::copy(h.dir.join(f), keep.join(f));
            }
            // Was the display still there when the app gave up? (Tells an X problem from an app one.)
            let xvfb_alive = h
                .children
                .iter()
                .find(|(w, _)| *w == "xvfb")
                .map(|(_, c)| Path::new(&format!("/proc/{}", c.id())).exists());
            panic!(
                "{} failed to start: {} (display {}: answers={}, xvfb alive={:?}; logs: {})",
                h.name,
                e.0,
                h.display,
                h.display_answers(),
                xvfb_alive,
                keep.display()
            )
        };
        if let Err(e) = h.start_xvfb() {
            fail(&h, e)
        }
        if let Err(e) = h.start_api(&api_bin) {
            fail(&h, e)
        }
        if let Err(e) = h.start_app(&app_bin) {
            fail(&h, e)
        }
        Ok(h)
    }

    fn spawn(&mut self, what: &'static str, mut cmd: Command) -> Result<usize, Unavailable> {
        die_with_parent(&mut cmd);
        let log = fs::File::create(self.dir.join(format!("{what}.log")))
            .map_err(|e| Unavailable(e.to_string()))?;
        cmd.stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let child = cmd
            .spawn()
            .map_err(|e| Unavailable(format!("cannot start {what}: {e}")))?;
        self.children.push((what, child));
        Ok(self.children.len() - 1)
    }

    /// Start a private Xvfb. `-displayfd` makes the X server itself pick a free display number
    /// (it takes the display's lock file atomically, so concurrent tests can't collide) and
    /// write it to a pipe we hand it.
    fn start_xvfb(&mut self) -> Result<(), Unavailable> {
        let mut fds = [0i32; 2];
        // SAFETY: pipe2 fills `fds` with two new descriptors. No O_CLOEXEC: the write end must
        // survive exec into Xvfb.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), 0) } != 0 {
            return Err(Unavailable(format!(
                "pipe: {}",
                std::io::Error::last_os_error()
            )));
        }
        let (rd, wr) = (fds[0], fds[1]);
        let mut cmd = Command::new("Xvfb");
        cmd.args([
            "-displayfd",
            &wr.to_string(),
            "-screen",
            "0",
            "1280x800x24",
            "-nolisten",
            "tcp",
        ]);
        let spawned = self.spawn("xvfb", cmd);
        // SAFETY: `wr` is ours and no longer needed here; `rd` becomes an owned File below.
        unsafe { libc::close(wr) };
        let mut reader = {
            use std::os::fd::FromRawFd;
            // SAFETY: `rd` is a valid descriptor we own, handed over exactly once.
            unsafe { fs::File::from_raw_fd(rd) }
        };
        let i = spawned.unwrap_or_else(|e| panic!("Xvfb: {}", e.0));
        // Read the display number on a helper thread, so a silent Xvfb can't hang the test.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 16];
            let mut got = Vec::new();
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if got.contains(&b'\n') {
                    break;
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&got).trim().to_string());
        });
        let n = rx
            .recv_timeout(TIMEOUT)
            .ok()
            .filter(|n| n.parse::<u32>().is_ok())
            .unwrap_or_else(|| {
                let log = fs::read_to_string(self.dir.join("xvfb.log")).unwrap_or_default();
                let _ = self.children[i].1.try_wait();
                panic!("Xvfb reported no display number: {log}")
            });
        self.display = format!(":{n}");
        // A reported number doesn't prove the server answers yet: wait until a client gets in.
        let t0 = Instant::now();
        while !self.display_answers() {
            if self.children[i].1.try_wait().ok().flatten().is_some() || t0.elapsed() > TIMEOUT {
                return Err(Unavailable(format!(
                    "Xvfb on {} never answered",
                    self.display
                )));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// Does our display accept a client connection right now?
    fn display_answers(&self) -> bool {
        Command::new("timeout")
            .args(["5", "xdotool", "getdisplaygeometry"])
            .env("DISPLAY", &self.display)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn start_api(&mut self, bin: &Path) -> Result<(), Unavailable> {
        let mut cmd = Command::new(bin);
        cmd.env("L15_STORE", "mem").env("L15_BIND", "127.0.0.1:0");
        let i = self.spawn("api", cmd)?;
        let line = wait_for_line(
            &self.dir.join("api.log"),
            "API on http://",
            &mut self.children[i].1,
        )
        .map_err(|e| Unavailable(format!("api: {e}")))?;
        let url = line
            .split("http://")
            .nth(1)
            .and_then(|r| r.split_whitespace().next());
        self.api_url = format!("http://{}", url.unwrap_or_default());
        Ok(())
    }

    fn start_app(&mut self, bin: &Path) -> Result<(), Unavailable> {
        let mut cmd = Command::new(bin);
        if self.opts.metrics {
            cmd.env("L15_UITEST_METRICS", "1");
        }
        if self.opts.reduced_motion {
            // WebKitGTK's `prefers-reduced-motion` follows GTK's animations setting.
            let gtk = self.dir.join("config/gtk-3.0");
            fs::create_dir_all(&gtk).map_err(|e| Unavailable(format!("gtk config dir: {e}")))?;
            fs::write(
                gtk.join("settings.ini"),
                "[Settings]\ngtk-enable-animations=false\n",
            )
            .map_err(|e| Unavailable(format!("gtk settings: {e}")))?;
        }
        cmd.args(["--api", &self.api_url])
            .env("DISPLAY", &self.display)
            .env("GDK_BACKEND", "x11")
            .env("L15_UITEST_STATE", &self.state_file)
            .env("NO_AT_BRIDGE", "1")
            .env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
            .env("WEBKIT_DISABLE_COMPOSITING_MODE", "1")
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("L15_API_URL")
            .env_remove("L15_SELFTEST");
        let i = self.spawn("app", cmd)?;
        let pid = self.children[i].1.id();
        // Poll rather than `search --sync`, which waits forever if the app has already exited.
        let t0 = Instant::now();
        let win = loop {
            let log = || fs::read_to_string(self.dir.join("app.log")).unwrap_or_default();
            if let Ok(Some(st)) = self.children[i].1.try_wait() {
                return Err(Unavailable(format!("the app exited ({st}): {}", log())));
            }
            if t0.elapsed() > TIMEOUT {
                return Err(Unavailable(format!("the app opened no window: {}", log())));
            }
            let out = Command::new("xdotool")
                .args(["search", "--onlyvisible", "--pid", &pid.to_string()])
                .env("DISPLAY", &self.display)
                .output()
                .map_err(|e| Unavailable(format!("xdotool search: {e}")))?;
            let ids = String::from_utf8_lossy(&out.stdout).into_owned();
            if let Some(w) = ids.lines().map(str::trim).find(|l| !l.is_empty()) {
                break w.to_string();
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        self.window = win;
        // Without a window manager `windowfocus --sync` can wait forever for an event that
        // never comes: set focus, then poll until the X server reports it.
        let t0 = Instant::now();
        loop {
            self.xdotool(&["windowfocus", &self.window.clone()]);
            if self.xdotool(&["getwindowfocus"]).trim() == self.window {
                break;
            }
            assert!(
                t0.elapsed() < TIMEOUT,
                "the app window never got the input focus"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        self.wait_for("the first snapshot", |s| s.n > 0);
        Ok(())
    }

    // ---- observing -------------------------------------------------------------------

    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    /// A client for the test API (the app uses the same one).
    pub fn client(&self) -> Client {
        Client::new(&self.api_url)
    }

    pub fn state(&self) -> Option<State> {
        let text = fs::read_to_string(&self.state_file).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Poll the snapshot until `pred` holds; fail the test (with a screenshot) after
    /// [`TIMEOUT`]. Returns the snapshot that satisfied it.
    pub fn wait_for(&self, what: &str, pred: impl Fn(&State) -> bool) -> State {
        let t0 = Instant::now();
        while t0.elapsed() < TIMEOUT {
            if let Some(s) = self.state().filter(&pred) {
                return s;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out after {TIMEOUT:?} waiting for {what}");
    }

    /// Run `f` until it returns `Some`; fail after [`TIMEOUT`]. For things only the API shows.
    pub async fn until<T, Fut: std::future::Future<Output = Option<T>>>(
        &self,
        what: &str,
        mut f: impl FnMut() -> Fut,
    ) -> T {
        let t0 = Instant::now();
        while t0.elapsed() < TIMEOUT {
            if let Some(v) = f().await {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out after {TIMEOUT:?} waiting for {what}");
    }

    // ---- acting ----------------------------------------------------------------------

    fn xdotool(&self, args: &[&str]) -> String {
        // `timeout`: an xdotool that blocks (e.g. on a dead window) fails the test instead.
        let out = Command::new("timeout")
            .arg("10")
            .arg("xdotool")
            .args(args)
            .env("DISPLAY", &self.display)
            .output()
            .unwrap_or_else(|e| panic!("xdotool: {e}"));
        assert!(
            out.status.success(),
            "xdotool {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into()
    }

    /// Press a key chord such as `ctrl+n` or `Return`, through the X server's input path.
    pub fn key(&self, chord: &str) {
        self.xdotool(&["key", "--clearmodifiers", chord]);
    }

    /// Type text with real key events. Long text goes in chunks, so no single xdotool call
    /// comes near the 10 s limit on each call (648 characters at 12 ms each is ~8 s).
    pub fn type_text(&self, text: &str) {
        for chunk in type_chunks(text) {
            self.xdotool(&["type", "--clearmodifiers", "--delay", "12", "--", chunk]);
        }
    }

    /// Click the centre of the first element with this `data-test` id.
    pub fn click(&self, test: &str) {
        let s = self.state().expect("no snapshot yet");
        let e = s
            .element(test)
            .unwrap_or_else(|| panic!("no element with data-test={test:?}"))
            .clone();
        self.click_at(&e);
    }

    /// Click the list entry with this title.
    pub fn click_hit(&self, title: &str) {
        let s = self.state().expect("no snapshot yet");
        let e = s
            .hit(title)
            .unwrap_or_else(|| panic!("no list entry {title:?}"))
            .clone();
        self.click_at(&e);
    }

    /// Open the search overlay with Ctrl-K and wait for it.
    pub fn open_search(&self) {
        self.key("ctrl+k");
        self.wait_for("the search overlay", |s| s.element("search").is_some());
        self.wait_for("the search box focused", |s| {
            s.focus.as_deref() == Some("search")
        });
    }

    /// Open the card titled `title` from the search overlay, with the mouse.
    pub fn open_card_by_title(&self, title: &str) {
        self.open_search();
        // Narrow the list to it (the overlay scrolls, and a row below the fold cannot be clicked).
        self.type_text(title);
        // Typing is done when the app has taken the whole query in and the list shows its hits.
        let t0 = Instant::now();
        loop {
            let s = self.wait_for(&format!("{title:?} listed in the overlay"), |s| {
                s.hit(title).is_some()
            });
            let rows = s.elements.iter().filter(|e| e.test == "hit").count();
            if s.query == title && rows == s.hits.len() {
                break;
            }
            assert!(
                t0.elapsed() < TIMEOUT,
                "the app never took the query {title:?} in (has {:?})",
                s.query
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        self.settle();
        self.click_hit(title);
    }

    /// Wait until nothing on the page has moved for a quarter of a second (animations done).
    pub fn settle(&self) -> State {
        let t0 = Instant::now();
        let mut last = (u64::MAX, Instant::now());
        while t0.elapsed() < TIMEOUT {
            if let Some(s) = self.state() {
                if s.n != last.0 {
                    last = (s.n, Instant::now());
                } else if last.1.elapsed() >= Duration::from_millis(250) {
                    return s;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the page never settled within {TIMEOUT:?}");
    }

    /// Click the element with this `data-test` id and card id (a card, its link control). The
    /// element is looked up until it has stood still for a moment: a click on something that is
    /// still sliding lands where it was, not where it is going.
    pub fn click_for(&self, test: &str, id: &str) {
        let find = || {
            self.state().and_then(|s| {
                s.elements
                    .iter()
                    .find(|e| e.test == test && e.id.as_deref() == Some(id))
                    .cloned()
            })
        };
        let t0 = Instant::now();
        loop {
            let a = find();
            std::thread::sleep(Duration::from_millis(120));
            let b = find();
            if let (Some(a), Some(b)) = (a, b)
                && (a.x - b.x).abs() < 0.5
                && (a.y - b.y).abs() < 0.5
            {
                return self.click_at(&b);
            }
            assert!(t0.elapsed() < TIMEOUT, "no steady {test} for {id} to click");
        }
    }

    /// Click the field card for card `id`.
    pub fn click_card(&self, id: &str) {
        self.click_for("card", id);
    }

    /// Put the mouse over the centre of an element, without clicking.
    pub fn hover(&self, e: &Element) {
        let (x, y) = self.centre(e);
        self.xdotool(&["mousemove", &x.to_string(), &y.to_string()]);
    }

    /// Put the mouse over the card for `id` (once it has stood still: see `click_for`).
    pub fn hover_card(&self, id: &str) {
        let t0 = Instant::now();
        loop {
            let find = || self.state().and_then(|s| s.card(id).cloned());
            let a = find();
            std::thread::sleep(Duration::from_millis(120));
            let b = find();
            if let (Some(a), Some(b)) = (a, b)
                && (a.x - b.x).abs() < 0.5
                && (a.y - b.y).abs() < 0.5
            {
                return self.hover(&b);
            }
            assert!(t0.elapsed() < TIMEOUT, "no steady card {id} to hover");
        }
    }

    /// Move the mouse onto the editor (away from the field).
    pub fn hover_editor(&self) {
        let s = self.state().expect("no snapshot yet");
        let e = s.element("body").expect("no editor").clone();
        self.hover(&e);
    }

    /// Ask the page for the animation-frame timestamps (ms) since the last call.
    pub fn frames(&self) -> Vec<f64> {
        let req = self.state_file.with_extension("frames-req");
        let out = self.state_file.with_extension("frames");
        let _ = fs::remove_file(&out);
        fs::write(&req, "").expect("frames request");
        let t0 = Instant::now();
        while t0.elapsed() < TIMEOUT {
            if let Some(v) = fs::read_to_string(&out)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
            {
                return v;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the page never answered the frame request");
    }

    /// Screen coordinates of the centre of `e`. The window has no decorations (no window
    /// manager), so viewport pixels plus the window's origin are screen pixels.
    fn centre(&self, e: &Element) -> (i64, i64) {
        let geo = self.xdotool(&["getwindowgeometry", "--shell", &self.window]);
        let get = |k: &str| -> f64 {
            geo.lines()
                .find_map(|l| l.strip_prefix(&format!("{k}=")))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0)
        };
        (
            (get("X") + e.x + e.w / 2.0) as i64,
            (get("Y") + e.y + e.h / 2.0) as i64,
        )
    }

    pub fn click_at(&self, e: &Element) {
        self.hover_until_still(e);
        self.xdotool(&["click", "1"]);
    }

    /// Ctrl-click the element.
    pub fn ctrl_click_at(&self, e: &Element) {
        self.hover_until_still(e);
        self.xdotool(&["keydown", "ctrl", "click", "1", "keyup", "ctrl"]);
    }

    /// Move the pointer onto `e` and keep following it until it stops moving under the
    /// pointer, as a person aiming at it would. Hovering can itself move things: a field card
    /// lifts and unfolds its body on hover, which shifts its "link" button. Clicking straight
    /// after the move landed where the button had been.
    fn hover_until_still(&self, e: &Element) {
        let find = |s: &State| {
            s.elements
                .iter()
                .find(|x| x.test == e.test && x.id == e.id)
                .cloned()
        };
        let mut target = e.clone();
        let t0 = Instant::now();
        loop {
            let (x, y) = self.centre(&target);
            self.xdotool(&["mousemove", &x.to_string(), &y.to_string()]);
            std::thread::sleep(Duration::from_millis(150));
            let a = self.state().as_ref().and_then(find);
            std::thread::sleep(Duration::from_millis(150));
            let b = self.state().as_ref().and_then(find);
            if let (Some(a), Some(b)) = (a, b) {
                let steady = (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() < 0.5;
                let (bx, by) = self.centre(&b);
                if steady && (bx, by) == (x, y) {
                    return;
                }
                target = b;
            }
            assert!(
                t0.elapsed() < TIMEOUT,
                "{} {:?} never held still under the pointer",
                e.test,
                e.id
            );
        }
    }

    // ---- failures --------------------------------------------------------------------

    /// Where files for the operator go: `target/uitest-artifacts/<name>`.
    pub fn artifact(&self, name: &str) -> PathBuf {
        workspace_root().join("target/uitest-artifacts").join(name)
    }

    /// Save a screenshot of the whole display; returns its path.
    pub fn screenshot(&self, path: &Path) -> bool {
        fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).ok();
        Command::new("import")
            .args(["-window", "root", "-display", &self.display])
            .arg(format!("png:{}", path.display()))
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn save_failure(&self) {
        let out = workspace_root().join("target/uitest-failures");
        let stem = out.join(self.name.replace(|c: char| !c.is_alphanumeric(), "_"));
        let png = stem.with_extension("png");
        let json = stem.with_extension("json");
        let logs = stem.with_extension("log");
        if self.screenshot(&png) {
            eprintln!("uitest failure screenshot: {}", png.display());
        }
        if fs::copy(&self.state_file, &json).is_ok() {
            eprintln!("uitest failure state: {}", json.display());
        }
        let app = fs::read_to_string(self.dir.join("app.log")).unwrap_or_default();
        if fs::write(&logs, app).is_ok() {
            eprintln!("uitest failure app log: {}", logs.display());
        }
    }
}

fn have_tool(tool: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
        .unwrap_or(false)
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.display.is_empty() {
            self.save_failure();
        }
        // Only our own children, newest first (app, api, Xvfb); never by name. Xvfb gets
        // SIGTERM so it removes its own socket and lock file: deleting them ourselves could
        // delete those of a newer Xvfb that already took the same display number.
        for (what, c) in self.children.iter_mut().rev() {
            if *what == "xvfb" {
                // SAFETY: kill(2) on our own child's pid.
                unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
                let t0 = Instant::now();
                while t0.elapsed() < Duration::from_secs(3) {
                    if c.try_wait().ok().flatten().is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_dies_when_the_thread_that_spawned_it_ends() {
        let pid = std::thread::spawn(|| {
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            die_with_parent(&mut cmd);
            let child = cmd.spawn().unwrap();
            let pid = child.id();
            std::mem::forget(child); // no wait/kill from us: only the death signal may end it
            pid
        })
        .join()
        .unwrap();
        let t0 = Instant::now();
        // Gone, or a zombie (reaped by no one in a test): either way no longer running.
        let running = || {
            fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| {
                    s.rsplit_once(')')
                        .map(|x| x.1.trim_start().starts_with(['S', 'R']))
                })
                .unwrap_or(false)
        };
        while running() && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let still = running();
        if still {
            // SAFETY: plain kill(2) on the pid we spawned, to not leave it behind.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
        assert!(!still, "child {pid} outlived the thread that spawned it");
    }

    #[test]
    fn contrast_follows_wcag() {
        assert!((contrast("rgb(0, 0, 0)", "rgb(255, 255, 255)") - 21.0).abs() < 0.01);
        assert!((contrast("rgb(255, 255, 255)", "rgb(0, 0, 0)") - 21.0).abs() < 0.01);
        assert!((contrast("rgba(38, 43, 52, 1)", "rgb(38, 43, 52)") - 1.0).abs() < 1e-9);
        // A dark low step (#171a1f against #262b34) is small but over 1.
        let c = contrast("rgb(23, 26, 31)", "rgb(38, 43, 52)");
        assert!(c > 1.1 && c < 1.5, "{c}");
        assert_eq!(rgb("rgb(1, 2, 3)"), [1.0, 2.0, 3.0]);
    }

    #[test]
    fn long_text_is_typed_in_chunks_that_keep_every_character() {
        let text = "é".repeat(250);
        let chunks = type_chunks(&text);
        assert_eq!(
            chunks.iter().map(|c| c.chars().count()).collect::<Vec<_>>(),
            [100, 100, 50]
        );
        assert_eq!(chunks.concat(), text);
        assert_eq!(type_chunks("hi"), ["hi"]);
        assert!(type_chunks("").is_empty());
    }

    #[test]
    fn a_line_still_being_written_is_not_read() {
        let partial = "level-15 API on http://127.";
        assert_eq!(complete_line(partial, "API on http://"), None);
        let done = "level-15 API on http://127.0.0.1:43005 (store: mem)\n";
        assert_eq!(
            complete_line(done, "API on http://").as_deref(),
            Some("level-15 API on http://127.0.0.1:43005 (store: mem)")
        );
        let two = "warming up\nlevel-15 API on http://[::1]:7\nmore";
        assert_eq!(
            complete_line(two, "API on").as_deref(),
            Some("level-15 API on http://[::1]:7")
        );
        assert_eq!(complete_line("a\nb\n", "zzz"), None);
    }
}
