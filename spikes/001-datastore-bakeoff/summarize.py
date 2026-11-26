#!/usr/bin/env python3
"""Build the head-to-head table from results/final/*.json (prints Markdown)."""
import json, pathlib, re

ORDER = ["postgres", "xtdb", "xtdb-lowmem", "surreal", "couch", "mongo"]
R = {}
for p in pathlib.Path("results/final").glob("*.json"):
    try:
        R[p.stem] = json.loads(p.read_text())
    except json.JSONDecodeError:
        pass
names = [n for n in ORDER if n in R]

def g(d, *path, fmt="{}"):
    for k in path:
        if not isinstance(d, dict) or k not in d:
            return "—"
        d = d[k]
    return fmt.format(d)

def yn(v):
    return {True: "yes", False: "no"}.get(v, "—")

rows = [
    ("Contract tests passed (of 5)", lambda d: g(d, "contract", "passed")),
    ("Feed latency p50 / p99 (ms)", lambda d: f'{g(d,"bench","feed_latency","latency_ms","p50")} / {g(d,"bench","feed_latency","latency_ms","p99")}'),
    ("Feed events lost", lambda d: g(d, "bench", "feed_latency", "lost")),
    ("Appends/s (8 concurrent typists)", lambda d: g(d, "bench", "write_throughput", "appends_per_sec", fmt="{:.0f}")),
    ("Append p50 / p99 (ms)", lambda d: f'{g(d,"bench","write_throughput","append_ms","p50")} / {g(d,"bench","write_throughput","append_ms","p99")}'),
    ("Load 2000-blob card p50 (ms)", lambda d: g(d, "bench", "load_compact", "load_ms", "p50")),
    ("Load after compaction p50 (ms)", lambda d: g(d, "bench", "load_compact", "load_after_ms", "p50")),
    ("Index 5000 cards (s)", lambda d: g(d, "bench", "search", "index_all_ms", fmt="{:.1f}") if g(d, "bench", "search", "index_all_ms") == "—" else f'{d["bench"]["search"]["index_all_ms"]/1000:.1f}'),
    ("Write → searchable (ms)", lambda d: g(d, "bench", "search", "index_to_searchable_ms", fmt="{:.0f}")),
    ("Search p50 / p99 (ms, 5000 cards)", lambda d: f'{g(d,"bench","search","search_ms","p50")} / {g(d,"bench","search","search_ms","p99")}'),
    ("Backlinks p50 (ms)", lambda d: g(d, "bench", "search", "backlinks_ms", "p50")),
    ("Stemming (runs→running)", lambda d: yn(d.get("contract", {}).get("search_probes", {}).get("stemming_run"))),
    ("Accent folding (cafe→café)", lambda d: yn(d.get("contract", {}).get("search_probes", {}).get("accent_folding"))),
    ("Relevance ranking", lambda d: yn(d.get("contract", {}).get("search_probes", {}).get("ranked_by_relevance"))),
    ("False hit on word fragment", lambda d: yn(d.get("contract", {}).get("search_probes", {}).get("fragment_false_hit"))),
    ("Start → ready (s)", lambda d: g(d, "resources", "ready_s")),
    ("RAM idle / after bench (MiB)", lambda d: f'{g(d,"resources","mem_idle_mib",fmt="{:.0f}")} / {g(d,"resources","mem_after_bench_mib",fmt="{:.0f}")}'),
    ("Data on disk after bench (MB)", lambda d: g(d, "resources", "data_bytes_after_bench", fmt="{}") if g(d, "resources", "data_bytes_after_bench") == "—" else f'{d["resources"]["data_bytes_after_bench"]/1e6:.0f}'),
    ("Image size (MB)", lambda d: g(d, "resources", "image_bytes") if g(d, "resources", "image_bytes") == "—" else f'{d["resources"]["image_bytes"]/1e6:.0f}'),
]
print("| | " + " | ".join(names) + " |")
print("|---|" + "---|" * len(names))
for label, f in rows:
    print(f"| {label} | " + " | ".join(str(f(R[n])) for n in names) + " |")
