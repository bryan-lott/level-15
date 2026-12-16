"""Where do websocket 'message' events land relative to the page's animation frames?
Usage: python3 ws-phase.py <trace.json>...   (level-15 selftest traces with page 'ws' marks)"""
import bisect, json, sys

for p in sys.argv[1:]:
    t = json.load(open(p))
    for ph in t["phases"]:
        pg = ph["page"]
        raf_end = sorted(r[2] for r in pg["raf"])   # page ms: when each rAF callback batch ended
        raf_start = sorted(r[1] for r in pg["raf"])
        since, until = [], []
        for w in pg.get("ws", []):
            x = w[0]
            i = bisect.bisect_right(raf_end, x) - 1
            j = bisect.bisect_left(raf_start, x)
            if i >= 0 and j < len(raf_start):
                since.append(x - raf_end[i]); until.append(raf_start[j] - x)
        if not since:
            continue
        since.sort(); until.sort()
        q = lambda v, f: v[int(f * (len(v) - 1))]
        hist = [0] * 9
        for s in since:
            hist[min(int(s // 2), 8)] += 1
        print(f"{p.split('/')[-1]:28} {ph['name'] if 'name' in ph else '':16} n={len(since):3} "
              f"after prev frame end p10/50/90 {q(since,.1):.1f}/{q(since,.5):.1f}/{q(since,.9):.1f}  "
              f"before next frame p50 {q(until,.5):.1f}  hist(2ms bins) {hist}")
