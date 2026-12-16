#!/usr/bin/env python3
"""Hop table from the traces of scripts/keystroke-bench.py.

  scripts/keystroke-hops.py target/keystroke-bench/*.trace.json [--keystrokes]

For every keystroke of every phase (field_animating = cards sliding under typing, field_still =
field frozen, field_hidden = field display:none), the time at each hop, in ms from the moment the
page dispatched the input event (all on CLOCK_MONOTONIC; the page's performance.now() is mapped
with the round-trip calibration the selftest did):

  to_rust      page dispatch -> Rust receives the event (forward_dom)
  rust_handle  Rust receives -> the actor has handled it (session + view.set)
  rust_render  actor done -> Root component renders (Dioxus builds the new VDOM)
  to_page      render -> the edits arrive in the page (websocket message, interpreter.rafEdits)
  ws_message   render -> the websocket 'message' event in the page (first part of to_page)
  to_ws_send   render -> Dioxus's websocket thread starts writing the edits (needs the send probe from branch card/pop-latency)
  ws_write     that write (tungstenite send + flush)
  ws_wire      write done -> the page's 'message' event (kernel, WebKit NetworkProcess, IPC, WebProcess)
  blob_read    that event -> rafEdits (Dioxus reads the message's Blob with arrayBuffer(); rest of to_page)
  wait_raf     edits arrived -> the animation frame that applies them starts (flushQueuedBytes)
  apply        flushQueuedBytes (DOM edits applied)
  mutation     applied -> MutationObserver on #pv fires
  ui_draw      applied -> first draw of the WebView widget in the GTK (UI) process at or after it
  painted      applied -> the end of that GTK frame's paint (GdkFrameClock after-paint); total_painted
               is page dispatch -> painted. This is the last hop measurable on XWayland.
  commit       applied -> that frame's wl_surface.commit (native Wayland, WAYLAND_DEBUG log only)
  gdk_presented applied -> GdkFrameTimings.presentation_time of that frame (NOT trusted, see README)
  presented    applied -> the compositor's frame-callback timestamp for that commit (WAYLAND_DEBUG log)
  total        page dispatch -> presented

`presented` is GdkFrameTimings.presentation_time of the first GTK frame whose WebView draw began
after the page applied the edits. See the README for how well that matches the real thing.
"""
import json, re, sys, statistics, bisect, os


def pct(v, p):
    v = sorted(x for x in v if x is not None)
    if not v:
        return None
    return v[min(len(v) - 1, int(len(v) * p / 100))]




def parse_wl(path, anchor_mono_ns=None):
    """WAYLAND_DEBUG=1 lines of the app log -> (commits, dones): commit times and, per commit, the
    compositor timestamp (ms, CLOCK_MONOTONIC) of the frame callback requested with it.
    Times are time-of-day in the log; they are mapped to CLOCK_MONOTONIC with the callbacks'
    own timestamps (the smallest arrival delay seen is taken as zero)."""
    ln = re.compile(r"^\[(\d+):(\d+):(\d+)\.(\d+)\] \{(.*?)\}\s+(->)?\s*(.*)$")
    pending = {}   # callback id -> index of its commit
    commits = []   # [wall_s, callback_id, done_ms or None]
    last_frame = None
    surf = None
    samples = []
    for line in open(path, errors="replace"):
        m = ln.match(line)
        if not m:
            continue
        h, mi, s, us, q, out, rest = m.groups()
        wall = int(h) * 3600 + int(mi) * 60 + int(s) + int(us) / 1e6
        if out and ".frame(new id wl_callback#" in rest:
            sm = re.match(r"wl_surface#(\d+)\.frame\(new id wl_callback#(\d+)\)", rest)
            if sm:
                last_frame = int(sm.group(2))
                surf = surf or sm.group(1)
        elif out and rest.startswith(f"wl_surface#{surf}.commit()") and last_frame is not None:
            commits.append([wall, last_frame, None])
            pending[last_frame] = len(commits) - 1
            last_frame = None
        else:
            dm = re.match(r"wl_callback#(\d+)\.done\((\d+)\)", rest)
            if dm and int(dm.group(1)) in pending:
                i = pending.pop(int(dm.group(1)))
                commits[i][2] = int(dm.group(2))
                samples.append((wall, int(dm.group(2))))
    # wall (time of day) -> mono ns: offset = min over samples of (wall - stamp)
    off = min(w - ms / 1e3 for w, ms in samples) if samples else 0
    return [(int((c[0] - off) * 1e9), c[2] * 1e6 if c[2] is not None else None) for c in commits]


def analyse(path):
    t = json.load(open(path))
    off = t["clock_offset_ns"]
    pm = lambda ms: off + ms * 1e6  # page ms -> mono ns
    marks = {}
    for w, s, ns in t["rust"]:
        marks.setdefault(w, []).append((s, ns))
    recv_by_seq = {s: ns for s, ns in marks.get("rust_recv", [])}
    start_by_seq = {s: ns for s, ns in marks.get("actor_start", [])}
    done = [ns for _, ns in marks.get("actor_done", [])]
    render = [ns for _, ns in marks.get("render", [])]
    ws_send = sorted(ns for _, ns in marks.get("ws_send", []))
    ws_sent = sorted(ns for _, ns in marks.get("ws_sent", []))
    # GDK
    aps, bps, wds, pres = {}, {}, [], {}
    for e in t["gdk"]:
        k = e[0]
        if k == "ap":
            aps[e[1]] = e[2]
        elif k == "bp":
            bps[e[1]] = e[2]
        elif k == "wd":
            wds.append(e[1])
        elif k == "t" and e[4]:
            pres[e[1]] = (e[4] * 1000, e[3] * 1000, e[5] * 1000)  # presentation ns, frame_time ns, interval
    wds.sort()
    # webview draw -> gdk frame counter (the paint that contains it)
    frames = sorted(aps)
    ap_list = [aps[f] for f in frames]

    def frame_of(ns):
        i = bisect.bisect_left(ap_list, ns)
        return frames[i] if i < len(frames) else None

    logp = path.replace(".trace.json", ".log")
    wl = parse_wl(logp) if os.path.exists(logp) and "wl_surface#" in open(logp, errors="replace").read(200000) else []
    wl_t = [c[0] for c in wl]
    out = {}
    for ph in t["phases"]:
        pg = ph["page"]
        recv = [pm(r[0]) for r in pg["recv"]]
        wsm = [pm(r[0]) for r in pg.get("ws", [])]
        flush = [(pm(f[0]), pm(f[1]), pm(f[2])) for f in pg["flush"]]
        muts = [pm(m) for m in pg["mut"]]
        rows = []
        for rec in pg["rec"]:
            d = pm(rec["d"])
            seq = rec["seq"]
            r = {}
            rr, st = recv_by_seq.get(seq), start_by_seq.get(seq)
            if rr is None or st is None:
                continue
            ad = next((x for x in done if x >= st), None)
            rn = next((x for x in render if x >= st), None)
            m = next((x for x in muts if x >= d), None)
            if ad is None or rn is None or m is None:
                continue
            fi = bisect.bisect_right([f[0] for f in flush], m) - 1
            if fi < 0:
                continue
            fs, fe, fts = flush[fi]
            rc = next((x for x in recv if x >= rn - 1e6), None)
            if rc is None or rc > fs + 1e6:
                rc = None
            wdt = next((x for x in wds if x >= fe), None)
            fr = frame_of(wdt) if wdt else None
            pr = pres.get(fr)
            r["to_rust"] = (rr - d) / 1e6
            r["rust_handle"] = (ad - rr) / 1e6
            r["rust_render"] = (rn - ad) / 1e6
            if rc is not None:
                r["to_page"] = (rc - rn) / 1e6
                wm = next((x for x in wsm if rn - 1e6 <= x <= rc + 1e6), None)
                if wm is not None:
                    r["ws_message"] = (wm - rn) / 1e6
                    r["blob_read"] = (rc - wm) / 1e6
                    sd = next((x for x in ws_send if x >= rn), None)
                    if sd is not None and sd <= wm:
                        r["to_ws_send"] = (sd - rn) / 1e6
                        se = next((x for x in ws_sent if x >= sd), sd)
                        r["ws_write"] = (se - sd) / 1e6
                        r["ws_wire"] = (wm - se) / 1e6
                r["wait_raf"] = (fs - rc) / 1e6
            r["apply"] = (fe - fs) / 1e6
            r["mutation"] = (m - fe) / 1e6
            r["dispatch_to_applied"] = (fe - d) / 1e6
            if wdt:
                r["ui_draw"] = (wdt - fe) / 1e6
            if fr in aps:
                r["painted"] = (aps[fr] - fe) / 1e6
                r["total_painted"] = (aps[fr] - d) / 1e6
            if pr:
                r["gdk_presented"] = (pr[0] - fe) / 1e6
            if fr in aps and wl:
                ci = bisect.bisect_left(wl_t, bps.get(fr, aps[fr]))  # the commit happens inside the paint phase
                if ci < len(wl) and wl[ci][1]:
                    r["presented"] = (wl[ci][1] - fe) / 1e6
                    r["commit"] = (wl[ci][0] - fe) / 1e6
                    r["total"] = (wl[ci][1] - d) / 1e6
            rows.append(r)
        # frames
        raf_ts = sorted({round(x[0], 3) for x in pg["raf"]})
        raf_gaps = [b - a for a, b in zip(raf_ts, raf_ts[1:])]
        t0 = pm(pg["raf"][0][1]) if pg["raf"] else 0
        t1 = pm(pg["raf"][-1][1]) if pg["raf"] else 0
        pr_t = sorted(v[0] for k, v in pres.items() if t0 <= v[0] <= t1)
        pr_gaps = [(b - a) / 1e6 for a, b in zip(pr_t, pr_t[1:])]
        ap_t = sorted(v for v in aps.values() if t0 <= v <= t1)
        ap_gaps = [(b - a) / 1e6 for a, b in zip(ap_t, ap_t[1:])]
        wd_t = [x for x in wds if t0 <= x <= t1]
        wd_gaps = [(b - a) / 1e6 for a, b in zip(wd_t, wd_t[1:])]
        paint = [(aps[f] - bps[f]) / 1e6 for f in frames if f in bps and t0 <= aps[f] <= t1]
        wl_gaps = [(b[0] - a[0]) / 1e6 for a, b in zip(wl, wl[1:]) if t0 <= a[0] <= t1]
        wl_lat = [(c[1] - c[0]) / 1e6 for c in wl if c[1] and t0 <= c[0] <= t1]
        out[ph["name"]] = dict(paint=paint, wl_gaps=wl_gaps, wl_lat=wl_lat, rows=rows, raf_gaps=raf_gaps, pres_gaps=pr_gaps, ap_gaps=ap_gaps, wd_gaps=wd_gaps,
                               tr=pg["tr"], span=(t1 - t0) / 1e9)
    return out


HOPS = ["to_rust", "rust_handle", "rust_render", "to_ws_send", "ws_write", "ws_wire", "ws_message", "blob_read", "to_page", "wait_raf", "apply", "mutation", "dispatch_to_applied",
        "ui_draw", "painted", "total_painted", "commit", "gdk_presented", "presented", "total"]


KEYS = ["input_to_preview_polled_ms_p50", "input_to_preview_polled_ms_p95", "input_to_preview_mutation_ms_p50",
        "input_to_preview_mutation_ms_p95", "page_frames_per_second", "page_frame_gap_worst_ms", "card_transitions_started"]


def selftest_keys(paths):
    """The selftest's own summary line (polled and mutation-observer latencies, frame rate) per cell."""
    print("selftest summary line, per run (polled p50/p95 | page MutationObserver p50/p95 | page fps, worst gap):")
    for p in paths:
        log = p.replace(".trace.json", ".log")
        m = re.search(r"SELFTEST (\{.*\})", open(log, errors="replace").read()) if os.path.exists(log) else None
        if not m:
            continue
        d = dict(re.findall(r'"([a-z_0-9]+)": "([^"]*)"', m.group(1)))
        for ph in ("field_animating", "field_still", "field_hidden"):
            g = lambda k: d.get(f"{ph}_{k}", "-")
            print(f"  {p.split('/')[-1].replace('.trace.json',''):20} {ph:16} {g('input_to_preview_polled_ms_p50'):>3}/{g('input_to_preview_polled_ms_p95'):>3} | "
                  f"{g('input_to_preview_mutation_ms_p50'):>3}/{g('input_to_preview_mutation_ms_p95'):>3} | {g('page_frames_per_second')} fps, {g('page_frame_gap_worst_ms')} ms")


def main():
    paths = [a for a in sys.argv[1:] if not a.startswith("--")]
    selftest_keys(paths)
    cells = {}
    for p in paths:
        name = p.split("/")[-1].replace(".trace.json", "")
        cell = name.rsplit("-", 1)[0]
        for ph, d in analyse(p).items():
            cells.setdefault((cell, ph), []).append((name, d))
    for (cell, ph), runs in sorted(cells.items()):
        print(f"\n== {cell} / {ph}  ({len(runs)} runs, keystrokes per run: {[len(d['rows']) for _, d in runs]}, card transitions: {[d['tr'] for _, d in runs]})")
        print(f"{'hop':22} " + "  ".join(f"run{i} p50/p95".rjust(14) for i in range(len(runs))) + "   pooled p50/p95")
        for h in HOPS:
            cols, pool = [], []
            for _, d in runs:
                v = [r[h] for r in d["rows"] if h in r]
                pool += v
                cols.append("-" if not v else f"{pct(v, 50):.1f}/{pct(v, 95):.1f}")
            print(f"{h:22} " + "  ".join(c.rjust(14) for c in cols) + (f"   {pct(pool, 50):.1f}/{pct(pool, 95):.1f}" if pool else ""))
        for label, key in (("page rAF gap", "raf_gaps"), ("GTK webview-draw gap", "wd_gaps"), ("GTK paint gap", "ap_gaps"), ("GDK presentation gap", "pres_gaps"), ("wl commit gap", "wl_gaps"), ("GTK paint duration (bp->ap)", "paint"), ("wl commit->frame cb", "wl_lat")):
            pool = [g for _, d in runs for g in d[key]]
            if pool:
                late = sum(1 for g in pool if g > 25) / len(pool) * 100
                print(f"{label:22} n={len(pool)} p50 {pct(pool,50):.1f} p95 {pct(pool,95):.1f} max {max(pool):.1f}  >25ms: {late:.1f}%")


if __name__ == "__main__":
    main()
