#!/usr/bin/env python3
"""Run the l15-desktop selftest N times per backend in the real desktop session, keeping the hop
trace (L15_SELFTEST_TRACE) of every run.

  scripts/keystroke-bench.py [--runs 3] [--cells wayland,xwayland] [--out target/keystroke-bench]
                             [--bin target/release] [--extra-env K=V ...] [--sample]

Needs a release build with the selftest feature:
  capped cargo build --release -p l15-api -p l15-desktop --features l15-desktop/selftest
Then summarize with scripts/keystroke-hops.py.

--sample also runs scripts/thread-sampler.py on the app and its WebKit children for the whole run.
Only the processes started here are touched (and stopped by PID).
"""
import argparse, importlib.util, json, os, pathlib, re, shutil, subprocess, sys, threading, time

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent
_spec = importlib.util.spec_from_file_location("thread_sampler", HERE / "thread-sampler.py")
thread_sampler = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(thread_sampler)
CELLS = {
    "default": {},  # whatever the app picks with GDK_BACKEND unset
    "wayland": {"GDK_BACKEND": "wayland"},
    "xwayland": {"GDK_BACKEND": "x11"},
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--cells", default="wayland,xwayland")
    ap.add_argument("--out", default=str(ROOT / "target" / "keystroke-bench"))
    ap.add_argument("--bin", default=os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target")) + "/release")
    ap.add_argument("--extra-env", nargs="*", default=[])
    ap.add_argument("--sample", action="store_true")
    ap.add_argument("--profile", action="store_true", help="in-process sampling profile of the GTK main thread (L15_SELFTEST_PROFILE)")
    ap.add_argument("--tag", default="")
    ap.add_argument("--shot", action="store_true", help="screenshot the window (spectacle) once the field is full (after the sliding phase)")
    a = ap.parse_args()
    out = pathlib.Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    binp = pathlib.Path(a.bin)
    extra = dict(kv.split("=", 1) for kv in a.extra_env)
    port = 7499
    for i in range(a.runs):
        for cell in a.cells.split(","):
            name = f"{cell}{a.tag}-{i}"
            # With the screens blanked the compositor sends no frame callbacks, requestAnimationFrame
            # never fires and the page stays white: wake them first (KDE only; on COSMIC run the
            # bench under `systemd-inhibit --what=idle` and keep the screens on).
            if shutil.which("kscreen-doctor"):
                subprocess.run(["kscreen-doctor", "--dpms", "on"], capture_output=True)
            api = subprocess.Popen([binp / "l15-api"], env={**os.environ, "L15_STORE": "mem", "L15_BIND": f"127.0.0.1:{port}"},
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            sampler = None
            try:
                time.sleep(0.8)
                env = {**os.environ, "L15_SELFTEST": "1", "BROWSER": "/bin/true",
                       "L15_SELFTEST_TRACE": str(out / f"{name}.trace.json")}
                for k in ("GDK_BACKEND", "L15_WAYLAND", "GDK_SCALE"):
                    env.pop(k, None)
                if a.profile:
                    env["L15_SELFTEST_PROFILE"] = str(out / f"{name}.prof.json")
                if a.sample:
                    # The WebProcess runs in a bwrap sandbox whose threads /proc/<tid>/syscall hides.
                    env["WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS"] = "1"
                env.update(CELLS[cell]); env.update(extra)
                log = open(out / f"{name}.log", "w")
                app = subprocess.Popen([binp / "l15-desktop", "--api", f"http://127.0.0.1:{port}"], env=env,
                                       stdout=log, stderr=subprocess.STDOUT)
                if a.sample:
                    # In this process, not a child: /proc/<tid>/syscall needs a ptrace relation (Yama).
                    sampler = threading.Thread(target=thread_sampler.sample, args=(app.pid, str(out / f"{name}.threads.json")))
                    sampler.start()
                if a.shot:
                    t1 = time.time()
                    while app.poll() is None and "field_still_field_at_start" not in (out / f"{name}.log").read_text() and time.time() - t1 < 120:
                        time.sleep(0.2)
                    shot = (["spectacle", "-b", "-n", "-a", "-o", str(out / f"{name}.png")] if shutil.which("spectacle")
                            else ["cosmic-screenshot", "--interactive=false", "--notify=false", f"--save-dir={out}"])
                    r = subprocess.run(shot, capture_output=True, text=True, timeout=30)
                    print("screenshot", r.returncode, flush=True)
                t0 = time.time()
                while app.poll() is None and time.time() - t0 < 240:
                    time.sleep(1)
                    if time.time() - t0 > 30 and "selftest " not in (out / f"{name}.log").read_text():
                        print(name, "no progress after 30 s (screens off?)", flush=True)
                        app.kill()
                        break
                if app.poll() is None:
                    app.kill(); app.wait()
                log.close()
                if sampler:
                    sampler.join(timeout=30)
                m = re.search(r"SELFTEST (\{.*\})", (out / f"{name}.log").read_text())
                print(name, "rc", app.returncode, "ok" if m else "NO SELFTEST LINE", flush=True)
            finally:
                api.kill(); api.wait()


if __name__ == "__main__":
    main()
