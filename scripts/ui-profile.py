#!/usr/bin/env python3
"""Summarize the GTK-main-thread sampling profile (L15_SELFTEST_PROFILE, see crates/l15-desktop/src/prof.rs).

  scripts/ui-profile.py run.prof.json run.trace.json [--top 25] [--exe target/release/l15-desktop]

Per phase of the selftest (windows taken from the trace): how many 1 ms wall-clock samples fell
in a wait (the innermost frame is poll/ppoll/epoll/futex/read) and how many in running code; the
top innermost frames of the running samples ("self"), and the frames that appear in most running
samples ("total", i.e. including callees).
"""
import collections, json, sys

WAIT = ("poll", "ppoll", "epoll_wait", "epoll_pwait", "futex", "__futex", "pthread_cond", "read", "recv", "select", "syscall", "clock_nanosleep", "nanosleep", "__poll", "__ppoll", "sem_", "pthread_mutex_lock", "__lll", "wl_display_poll", "g_poll")


def is_wait(sym):
    s = sym.split(" [")[0]
    return s.startswith(WAIT) or s.lstrip("_").startswith(WAIT)


def resolve_exe(syms, exe):
    """`l15-desktop+hex` (offset in the binary) -> function name, with addr2line on the binary."""
    import re, subprocess
    idx = [(i, s) for i, s in enumerate(syms) if re.fullmatch(r"l15-desktop\+[0-9a-f]+", s)]
    if not idx or not exe:
        return syms
    out = subprocess.run(["addr2line", "-f", "-C", "-e", exe] + ["0x" + s.split("+")[1] for _, s in idx],
                         capture_output=True, text=True).stdout.splitlines()
    syms = list(syms)
    for (i, s), name in zip(idx, out[::2]):
        syms[i] = re.sub(r"::h[0-9a-f]{16}$", "", name)[:110] + " [l15-desktop]"
    return syms


def main():
    prof = json.load(open(sys.argv[1]))
    exe = sys.argv[sys.argv.index("--exe") + 1] if "--exe" in sys.argv else None
    prof["syms"] = resolve_exe(prof["syms"], exe)
    # The first two frames are the signal handler and the kernel's signal return trampoline.
    prof["samples"] = [[t, fr[2:]] for t, fr in prof["samples"]]
    tr = json.load(open(sys.argv[2]))
    top = int(sys.argv[sys.argv.index("--top") + 1]) if "--top" in sys.argv else 22
    syms = prof["syms"]
    samples = prof["samples"]
    off = tr["clock_offset_ns"]
    for ph in tr["phases"]:
        recs = ph["page"]["rec"]
        a, z = off + recs[0]["d"] * 1e6, off + recs[-1]["d"] * 1e6
        ss = [s for s in samples if a <= s[0] <= z]
        if not ss:
            continue
        # A wait: poll/futex/... within the three innermost frames (the leaf is often an unnamed
        # libc address inside the syscall wrapper).
        waiting = lambda s: any(is_wait(syms[i]) for i in s[1][:3])
        run = [s for s in ss if not s[1] or not waiting(s)]
        wait = collections.Counter(next(syms[i] for i in s[1][:3] if is_wait(syms[i])) for s in ss if s[1] and waiting(s))
        print(f"\n== {ph['name']}: {len(ss)} samples over {(z - a) / 1e9:.1f} s; running {len(run)} ({len(run) / len(ss) * 100:.0f}%), waiting {len(ss) - len(run)}")
        print("  waits:", ", ".join(f"{k} {v / len(ss) * 100:.0f}%" for k, v in wait.most_common(4)))
        selfc = collections.Counter(syms[s[1][0]] for s in run if s[1])
        print("  self (innermost frame of running samples):")
        for k, v in selfc.most_common(top // 2):
            print(f"    {v / len(ss) * 100:5.1f}%  {k}")
        tot = collections.Counter()
        for s in run:
            for k in {syms[i] for i in s[1]}:
                tot[k] += 1
        print("  total (frames present in running samples):")
        for k, v in tot.most_common(top):
            print(f"    {v / len(ss) * 100:5.1f}%  {k}")


if __name__ == "__main__":
    main()
