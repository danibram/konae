#!/usr/bin/env python3
"""Summarize the trie-* and base-* sessions: HTTP p50/p95, errors, body bytes and Wasm phase medians."""
import glob
import json
import os
import statistics
import sys

sys.path.insert(0, os.path.dirname(__file__))
from analyze import analyze, pct  # noqa: E402

R = "/private/tmp/konae-fn-measure-run"
PHASES = ["js_before_first_action", "instantiate", "component_load", "store_drop", "actions", "js_after_last_action", "kernel_before_worker", "realm_build", "module_load", "module_eval"]
out = {}
for session in sorted(os.path.basename(d) for d in glob.glob(f"{R}/results/*") if os.path.basename(d).split("-")[0] in ("trie", "base")):
    for run in ("read", "read0", "write", "alt"):
        f = f"{R}/results/{session}/{run}.json"
        if not os.path.exists(f):
            continue
        data = json.load(open(f))
        warm = [s for s in data["samples"] if s["warm"]]
        ok = sorted(s["ms"] for s in warm if s["ok"])
        entry = {
            "http": {"n": len(ok), "p50": pct(ok, .5), "p95": pct(ok, .95)},
            "errors_all": sum(not s["ok"] for s in data["samples"]),
            "statuses": sorted({s["status"] for s in data["samples"]}),
            "bytes_by_path": {p: sorted({s["bytes"] for s in warm if s["path"] == p and s["ok"]}) for p in sorted({s["path"] for s in warm})},
        }
        summary, rows = analyze(f, f"{R}/timing/{session}")
        entry["joined"], entry["problems"] = summary["joined"], summary["problems"]
        entry["median_ms"] = {k: summary["median_ms"].get(k) for k in PHASES if k in summary["median_ms"]}
        if run == "alt":
            entry["by_path"] = {}
            for p in sorted({r["path"] for r in rows}):
                sub = [r for r in rows if r["path"] == p]
                http = sorted(r["total"] for r in sub)
                miss = [r for r in sub if r["load_miss"]]
                entry["by_path"][p] = {
                    "n": len(sub), "http_p50": pct(http, .5), "http_p95": pct(http, .95), "load_miss": len(miss),
                    "switch_median": statistics.median([r["store_drop"] + r["component_load"] for r in miss]) if miss and "component_load" in miss[0] else None,
                    "median_ms": {k: statistics.median([r[k] for r in sub]) for k in PHASES if k in sub[0]},
                }
        out[f"{session}/{run}"] = entry
json.dump(out, open(sys.argv[1], "w"), indent=1)
for key, e in out.items():
    m = e["median_ms"]
    line = "%-20s n=%3d err=%d p50=%6.2f p95=%6.2f js0=%5.2f inst=%5.2f act=%5.2f" % (key, e["http"]["n"], e["errors_all"], e["http"]["p50"], e["http"]["p95"], m.get("js_before_first_action", 0), m.get("instantiate", m.get("module_load", 0)), m.get("actions", 0))
    print(line, e["problems"] or "")
    for p, b in e.get("by_path", {}).items():
        print("    %-32s n=%3d p50=%6.2f p95=%6.2f miss=%3d switch=%s js0=%5.2f" % (p, b["n"], b["http_p50"], b["http_p95"], b["load_miss"], None if b["switch_median"] is None else round(b["switch_median"], 2), b["median_ms"].get("js_before_first_action", 0)))
