#!/usr/bin/env python3
"""Sample what every busy thread of a process tree is doing, about every millisecond.

  thread-sampler.py ROOT_PID out.json        (stops when ROOT_PID exits)
  thread-sampler.py --report out.json trace.json   (per phase table, uses the selftest trace for phase windows)

No perf here, so this reads /proc: per thread, `stat` (state R running / S, D sleeping) and, for a
sleeping thread, `syscall` (which system call it is blocked in, and the user-space pc, which is mapped
to the shared library it lies in). It sees where threads wait and for what; it cannot say which
function a running thread is in (no symbols, no stacks). Needs ptrace access (Yama scope 1: the
sampler must be an ancestor of the target, as when started by scripts/keystroke-bench.py).
"""
import bisect, collections, json, os, sys, time

SYS = {0: "read", 1: "write", 7: "poll", 16: "ioctl", 17: "pread64", 20: "writev", 23: "select", 24: "sched_yield",
       35: "nanosleep", 44: "sendto", 45: "recvfrom", 46: "sendmsg", 47: "recvmsg", 202: "futex", 229: "clock_getres",
       230: "clock_nanosleep", 232: "epoll_wait", 233: "epoll_ctl", 247: "waitid", 270: "pselect6", 271: "ppoll",
       281: "epoll_pwait", 285: "fallocate", 307: "sendmmsg", 299: "recvmmsg", 441: "epoll_pwait2", 61: "wait4"}


def tree(root):
    kids = collections.defaultdict(list)
    for p in os.listdir("/proc"):
        if p.isdigit():
            try:
                st = open(f"/proc/{p}/stat").read()
                kids[int(st.rsplit(")", 1)[1].split()[1])].append(int(p))
            except OSError:
                pass
    out, todo = [], [root]
    while todo:
        p = todo.pop()
        out.append(p)
        todo += kids.get(p, [])
    return out


class Maps:
    def __init__(self):
        self.cache = {}

    def lib(self, pid, pc):
        ent = self.cache.get(pid)
        if ent is None or time.time() - ent[0] > 3:
            rows = []
            try:
                for l in open(f"/proc/{pid}/maps"):
                    f = l.split()
                    a, b = f[0].split("-")
                    rows.append((int(a, 16), int(b, 16), os.path.basename(f[5]) if len(f) > 5 else "[anon]"))
            except OSError:
                rows = ent[1] if ent else []
            rows.sort()
            ent = self.cache[pid] = (time.time(), rows, [r[0] for r in rows])
        rows = ent[1]
        i = bisect.bisect_right(ent[2], pc) - 1
        return rows[i][2] if i >= 0 and rows[i][0] <= pc < rows[i][1] else "?"


def sample(root, out, stop=lambda: False):
    maps = Maps()
    fds = {}        # tid -> (statfd, sysfd)
    label = {}
    last_ticks = {}
    changed = {}
    active = set()
    counts = collections.Counter()  # (bucket, key, category) -> n
    t_refresh = 0
    t0 = time.monotonic_ns()
    n = 0
    while os.path.exists(f"/proc/{root}") and not stop():
        now = time.monotonic_ns()
        if now - t_refresh > 300e6:
            t_refresh = now
            for pid in tree(root):
                try:
                    pname = open(f"/proc/{pid}/comm").read().strip()
                    tids = os.listdir(f"/proc/{pid}/task")
                except OSError:
                    continue
                for tid in map(int, tids):
                    if tid not in fds:
                        try:
                            fds[tid] = (os.open(f"/proc/{pid}/task/{tid}/stat", os.O_RDONLY), os.open(f"/proc/{pid}/task/{tid}/syscall", os.O_RDONLY), pid)
                            label[tid] = f"{pname}:{open(f'/proc/{pid}/task/{tid}/comm').read().strip()}:{tid}"
                        except OSError:
                            continue
                    try:
                        f = os.pread(fds[tid][0], 512, 0).decode().rsplit(")", 1)[1].split()
                        ticks = int(f[11]) + int(f[12])
                    except OSError:
                        continue
                    if ticks != last_ticks.get(tid, ticks):
                        changed[tid] = now
                    last_ticks[tid] = ticks
                    if tid == pid or now - changed.get(tid, -10e9) < 3e9:
                        active.add(tid)
                    else:
                        active.discard(tid)
        b = (now - t0) // 100_000_000
        for tid in list(active):
            try:
                f = os.pread(fds[tid][0], 512, 0).decode().rsplit(")", 1)[1].split()
            except OSError:
                active.discard(tid)
                continue
            st = f[0]
            if st == "R":
                counts[(b, label[tid], "R")] += 1
            else:
                try:
                    sc = os.pread(fds[tid][1], 256, 0).decode().split()
                except OSError:
                    sc = []
                if len(sc) >= 9 and sc[0] != "running" and sc[0].lstrip("-").isdigit():
                    name = SYS.get(int(sc[0]), f"sys{sc[0]}")
                    counts[(b, label[tid], f"{st}:{name}@{maps.lib(fds[tid][2], int(sc[-1], 16))}")] += 1
                else:
                    counts[(b, label[tid], f"{st}:?")] += 1
        n += 1
        time.sleep(0.001)
    rows = [[b, k, c, v] for (b, k, c), v in counts.items()]
    json.dump({"t0_mono_ns": t0, "bucket_ms": 100, "samples": n, "rows": rows}, open(out, "w"))


def report(path, trace):
    d = json.load(open(path))
    tr = json.load(open(trace))
    for ph in tr["phases"]:
        off = tr["clock_offset_ns"]
        recs = ph["page"]["rec"]
        a = off + recs[0]["d"] * 1e6
        z = off + recs[-1]["d"] * 1e6
        ba, bz = int((a - d["t0_mono_ns"]) // 1e8), int((z - d["t0_mono_ns"]) // 1e8)
        per = collections.defaultdict(collections.Counter)
        for b, k, c, v in d["rows"]:
            if ba <= b <= bz:
                per[k][c] += v
        loops = max(sum(c.values()) for c in per.values()) if per else 1  # samples of the busiest-sampled thread
        print(f"\n== {ph['name']}: window {(bz - ba + 1) / 10:.1f} s, up to {loops} samples per thread (the sampler loops every ~1.3 ms; it perturbs the run a little)")
        for k, cnt in sorted(per.items(), key=lambda kv: -kv[1].get("R", 0)):
            tot = sum(cnt.values())
            r = cnt.get("R", 0)
            if r < 0.03 * tot:
                continue
            print(f"  {k:46} running {r / tot * 100:5.1f}% of its samples; otherwise " +
                  ", ".join(f"{c} {v / tot * 100:.1f}%" for c, v in cnt.most_common(4) if c != "R"))


if __name__ == "__main__":
    if sys.argv[1] == "--report":
        report(sys.argv[2], sys.argv[3])
    else:
        sample(int(sys.argv[1]), sys.argv[2])
