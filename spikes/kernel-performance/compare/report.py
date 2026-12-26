"""Summarize paired measurements. A slowdown is advisory, never a test failure."""

import json
import math
from statistics import median


def summarize(series):
    result = {}
    for key, samples in series.items():
        if not samples or any(type(n) is not int or n < 0 for n in samples):
            raise ValueError(f"Invalid observations for {key}")
        if len(samples) == 1:
            result[key] = samples[0]
        elif key.endswith("/small_reloads"):
            result[key] = median(samples)
        else:
            result[key + "/p50"] = median(samples)
            result[key + "/p95"] = sorted(samples)[math.ceil(0.95 * len(samples)) - 1]
    return result


def compare(key, pairs):
    count = key.endswith("/small_reloads")
    tail = key.endswith(("/p95", "/p99"))
    fraction, floor = (0, 1) if count else ((0.20, 2000) if tail else (0.10, 1000))
    changes = [b - a for a, b in pairs]
    votes = [
        d >= max(floor, fraction * a) or (not count and 0 < a < 1000 and d >= max(250, a))
        for (a, _), d in zip(pairs, changes)
    ]
    orders = [votes[::2], votes[1::2]]
    reliable = len(pairs) >= 6 and all(sum(v) >= math.ceil(0.75 * len(v)) for v in orders)
    base, candidate = [median(col) for col in zip(*pairs)]
    ratios = [100 * d / a for (a, _), d in zip(pairs, changes) if a]
    percent = median(ratios) if len(ratios) == len(pairs) else None
    delta = median(changes)
    status = "review" if reliable else "variable" if sum(votes) >= len(votes) / 2 else "below"
    if status == "below" and delta < 0:
        status = "lower"
    if len(pairs) < 6:
        status = "pilot"
    scale = 1 if count else 1000
    return {
        "case": key,
        "status": status,
        "unit": "count" if count else "µs",
        "base": base / scale,
        "candidate": candidate / scale,
        "delta": delta / scale,
        "mad": median(abs(d - delta) for d in changes) / scale,
        "percent": percent,
        "ab": sum(orders[0]),
        "ba": sum(orders[1]),
        "pairs": len(pairs),
    }


def analyze(rounds):
    if not rounds or len(rounds) % 2:
        raise ValueError("Expected complete AB/BA blocks")
    keys = set(rounds[0]["base"])
    if not keys:
        raise ValueError("No observations")
    for i, pair in enumerate(rounds):
        if pair["order"] != ("BA" if i % 2 else "AB"):
            raise ValueError("Unexpected pair order")
        for side in ("base", "candidate"):
            if set(pair[side]) != keys:
                raise ValueError(f"Case mismatch in pair {i + 1}, {side}")
    return [compare(key, [(r["base"][key], r["candidate"][key]) for r in rounds]) for key in sorted(keys)]


def write_report(folder):
    data = json.loads((folder / "paired.json").read_text())
    n = len(data["rounds"])
    if n != data["requested_pairs"]:
        raise ValueError(f"Incomplete comparison: {n} of {data['requested_pairs']} pairs")
    rows = analyze(data["rounds"])
    (folder / "metrics.json").write_text(json.dumps(rows, indent=2) + "\n")
    checks = data["checks"]
    outcomes = {
        (True, True): "passed",
        (True, False): "regression",
        (False, False): "also fails on base",
        (False, True): "fixed",
    }
    names = {key.split("/", 1)[1] for key in checks}
    results = {name: outcomes[checks["base/" + name], checks["candidate/" + name]] for name in sorted(names)}
    failures = [name for name in results if not checks["candidate/" + name]]
    alerts = sum(r["status"] == "review" for r in rows)
    signal = f"{alerts} flagged for review" if n >= 6 else "Pilot only. Warnings disabled"
    lines = [
        "# Kernel performance",
        "",
        f"Base `{data['base']}` and candidate `{data['candidate']}`.",
        f"{n} pairs, {len(rows)} metrics, {signal}.",
        "",
        "This run covers the action cache, direct upload metadata, search, starter actions, files and SQLite.",
        "",
        "## Correctness",
        "",
        *(f"- {name} {result}" for name, result in results.items()),
        "",
    ]
    if failures:
        lines += ["**Incorrect results.** Check " + ", ".join(failures) + " before interpreting timings.", ""]
    lines += [
        "## Paired measurements",
        "",
        "Review a slowdown of at least 10% and 1 µs, or 20% and 2 µs for p95 and p99.",
        "Below 1 µs, doubling the time and adding at least 0.25 µs also qualifies.",
        "One extra small program reload also qualifies. At least 75% of each order must qualify.",
        "These are review thresholds. They do not measure statistical significance.",
        "",
        "The delta and percentage are medians of paired changes. MAD measures the spread of the changes.",
        "AB and BA count pairs above both thresholds in each execution order.",
        "",
        "| Metric | Signal | Unit | Base | Candidate | Δ | Δ % | MAD | AB | BA |",
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for row in sorted(rows, key=lambda r: (r["status"] != "review", r["case"])):
        row = {**row, "case": row["case"].replace("_ns", "")}
        pct = "n/a" if row["percent"] is None else f"{row['percent']:+.1f}"
        lines.append(
            "| {case} | {status} | {unit} | {base:.3f} | {candidate:.3f} | {delta:+.3f} | ".format(**row)
            + pct
            + " | {mad:.3f} | {ab}/{total} | {ba}/{total} |".format(total=n // 2, **row)
        )
    (folder / "report.md").write_text("\n".join(lines) + "\n")
    print(lines[3], folder / "report.md")
    return not failures
