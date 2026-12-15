"""Summarize one run without pooling different sessions or adding nested spans."""
import csv
import json
import math
import sys
from pathlib import Path
from statistics import median


def quantiles(times):
    ordered = sorted(times)
    return [round(ordered[math.ceil(q * len(times)) - 1], 3) for q in (.50, .95, .99)]


def summarize(batch):
    ok = [s for s in batch["samples"] if not s.get("refused")]
    result = dict(name=batch["name"], ok=len(ok), refused=len(batch["samples"]) - len(ok),
                  ops=round(1000 * len(ok) / batch["ms"], 1))
    if not ok:
        return result
    result["httpMs"] = quantiles([s["elapsed"] for s in ok])
    if batch["name"] == "mixed":
        for write, name in [(True, "postMs"), (False, "getMs")]:
            times = [s["elapsed"] for s in ok if s["write"] == write]
            if times:
                result[name] = quantiles(times)
    if "phases" in ok[0]:
        names = sorted(set().union(*(s["phases"] for s in ok)))
        result["phasesUs"] = {name: quantiles([s["phases"][name] for s in ok if name in s["phases"]])
                              for name in names}
        result["cold"] = sum("konae.function.init" in s["phases"] for s in ok)
    return result


def report(path):
    with open(path) as file:
        raw = json.load(file)
    for trial in raw["trials"]:
        batches = trial["batches"]
        if any(b["name"] == "after" for b in batches):
            trial["burstCompletionMs"] = quantiles([b["ms"] for b in batches if b["name"] == "burst"])
            grouped = {}
            for b in batches:
                group = grouped.setdefault(b["name"], dict(name=b["name"], samples=[], ms=0))
                group["samples"].extend(b["samples"])
                group["ms"] += b["ms"]
            trial["batches"] = list(grouped.values())
        trial["batches"] = [summarize(batch) for batch in trial["batches"]]
    groups = {}
    for trial in raw["trials"]:
        if trial["traces"]:
            continue
        for batch in trial["batches"]:
            groups.setdefault((trial["slots"], batch["name"]), []).append(batch)
    raw["median"] = [
        dict(slots=slots, name=name, ops=median(b["ops"] for b in batches),
             **{k: [median(vals) for vals in zip(*(b[k] for b in batches))]
                for k in ("httpMs", "getMs", "postMs") if all(k in b for b in batches)})
        for (slots, name), batches in groups.items()]
    return raw


def main():
    if len(sys.argv) < 2:
        raise SystemExit("Pass one report.json or --tsv followed by report paths.")
    if sys.argv[1] != "--tsv":
        print(json.dumps(report(sys.argv[1]), indent=2))
        return
    phases = ["worker_wait", "blocking_wait", "write_slot_wait", "action_lock_wait",
              "statement_wait", "handler", "init"]
    table = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
    table.writerow(["run", "trial", "variant", "slots", "traces", "case", "ok", "refused",
                    "cold", "p50_ms", "p95_ms", "p99_ms", "ops_s", "burst_p95_ms",
                    *(p + "_p95_us" for p in phases)])
    for path in sys.argv[2:]:
        for i, t in enumerate(report(path)["trials"], 1):
            for b in t["batches"]:
                spans = b.get("phasesUs", {})
                burst = t["burstCompletionMs"][1] if b["name"] == "burst" else ""
                table.writerow([Path(path).stem, i, t.get("variant", "base"), t["slots"], t["traces"],
                                b["name"], b["ok"], b["refused"], b.get("cold", ""),
                                *b.get("httpMs", [""] * 3), b["ops"], burst,
                                *(spans.get("konae.function." + p, [0, "NA"])[1] for p in phases)])


if __name__ == "__main__":
    main()
