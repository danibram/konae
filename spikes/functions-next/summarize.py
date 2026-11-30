"""Summarize verified HTTP samples, successful throughput, and refusals."""
import argparse
from collections import defaultdict
import json
from math import ceil
from pathlib import Path
from statistics import median


def percentile(values, p):
    return sorted(values)[ceil(len(values) * p) - 1]


def measure(batches):
    accepted = [sample for batch in batches for sample in batch["samples"]]
    refused = [sample for batch in batches for sample in batch["rejected"]]
    offered = sum(batch["requests"] for batch in batches)
    assert len(accepted) + len(refused) == offered
    assert all(batch["errors"] == 0 for batch in batches)
    medians = [median(batch["samples"]) for batch in batches if batch["samples"]]
    return {
        "offered": offered, "accepted": len(accepted), "refused": len(refused),
        "p50Ms": round(median(accepted), 3) if accepted else None,
        "p95Ms": percentile(accepted, .95) if accepted else None,
        "p99Ms": percentile(accepted, .99) if accepted else None,
        "sessionP50MinMs": round(min(medians), 3) if medians else None,
        "sessionP50MaxMs": round(max(medians), 3) if medians else None,
        "refusalP50Ms": round(median(refused), 3) if refused else None,
        "successfulPerSecond": round(median(len(batch["samples"]) * 1000 / batch["wallMs"] for batch in batches), 1),
        "clientCpuPercent": round(median(100 * batch["clientCpuMs"] / batch["wallMs"] for batch in batches), 1),
    }


def summarize_traces(traces):
    cutoff = percentile([sample["elapsed"] for sample in traces], .95)
    tail = [sample for sample in traces if sample["elapsed"] >= cutoff]

    def times(samples):
        phases = defaultdict(list)
        for sample in samples:
            for span in sample["spans"]:
                phases[span["name"]].append(span["durationUs"] / 1000)
        return phases

    all_phases, tail_phases = times(traces), times(tail)
    return {"samples": len(traces), "slowSamples": len(tail), "cutoffMs": cutoff,
            "phases": {name: {"p50Ms": round(median(values), 3), "p95Ms": round(percentile(values, .95), 3),
                              "slowP50Ms": round(median(tail_phases[name]), 3) if tail_phases[name] else None}
                       for name, values in sorted(all_phases.items())}}


def summarise(report):
    groups = defaultdict(dict)
    for server, batches in report["results"].items():
        for batch in batches:
            case = (batch["mode"], batch.get("scope"), batch.get("size"), batch["concurrency"])
            groups[case].setdefault(server, []).append(batch)
    cases = []
    for (mode, scope, size, concurrency), servers in groups.items():
        assert all(len(batches) == report["sessions"] for batches in servers.values())
        measurements = {side: measure(batches) for side, batches in servers.items()}
        if mode == "upload-refused":
            for measurement in measurements.values():
                assert measurement.pop("refused") == 0
                measurement["expectedDenials"] = measurement.pop("accepted")
                measurement["denialsPerSecond"] = measurement.pop("successfulPerSecond")
        cases.append({"mode": mode, "scope": scope, "size": size, "concurrency": concurrency,
                      **measurements})
    summary = {key: value for key, value in report.items() if key not in ("results", "tracePhases")}
    if report.get("tracePhases"):
        summary["traceSummary"] = summarize_traces(report["tracePhases"])
    return summary | {"cases": cases}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reports", type=Path, nargs="+")
    args = parser.parse_args()
    print(json.dumps([summarise(json.loads(path.read_text())) for path in args.reports], indent=2))


if __name__ == "__main__":
    main()
