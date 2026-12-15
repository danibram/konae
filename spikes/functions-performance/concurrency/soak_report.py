"""Summarize Docker soak runs by application, workload and minute."""
import csv
import json
import math
import sys
from collections import Counter, defaultdict
from pathlib import Path


def percentile(values, pct):
    if not values:
        return ""
    return round(sorted(values)[math.ceil(len(values) * pct / 100) - 1] / 1000, 3)


def report(meta):
    info = json.loads(meta.read_text())
    seconds, apps = info["seconds"], info["apps"]
    last = info["client"][-1]
    http = defaultdict(list)
    usage = defaultdict(list)
    with meta.with_suffix(".http.csv").open() as file:
        for i, start, delay, duration, status in list_rows(file):
            http[int(i)].append((int(start), int(delay), int(duration), status))
    with meta.with_suffix(".usage.csv").open() as file:
        for i, seq, at, cold, queue, init, execution, outcome in list_rows(file):
            usage[int(i)].append((int(seq), int(cold), int(queue), int(init)))
    assert info["linuxWorkers"] and info["kernelUid"] == 10001
    assert info["workers"]["uid"] == info["workers"]["gid"] == 10002
    assert info["variant"] in info["sha256"]
    assert last["duration"] >= 1000 * seconds - 1
    assert set(http) == set(usage) == set(range(apps))
    for i, rows in http.items():
        assert sum(r[3] == "ok" for r in rows) == last["completed"][i]
        assert len(rows) == last["completed"][i] + last["failed"][i]
        if i >= 2:
            offset, period, count = (10 + (i - 2) * 80, 160, 4) if i < 4 else (4 + (i - 4) * 25, 100, 1)
            assert len(rows) == count * len(range(offset, seconds * 1000, period))
        assert all(b[0] > a[0] for a, b in zip(usage[i], usage[i][1:]))
        if len(usage[i]) != len(rows):
            print(f"{meta.stem} app {i} has {len(usage[i])} Usage rows for {len(rows)} requests", file=sys.stderr)
    groups = {chr(65 + i): [i] for i in range(apps)}
    groups.update(hot=[0, 1], burst=[2, 3], light=list(range(4, apps)), all=list(range(apps)))
    for group, indexes in groups.items():
        samples = [r for i in indexes for r in http[i]]
        timings = [r for i in indexes for r in usage[i]]
        for minute in range(1 + math.ceil(seconds / 60)):
            window = samples if not minute else [
                r for r in samples if min(int(r[0] / 60_000_000) + 1, math.ceil(seconds / 60)) == minute]
            duration = last["duration"] / 1000 if not minute else min(60, seconds - (minute - 1) * 60)
            ok = [r[2] for r in window if r[3] == "ok"]
            delay = [r[1] for r in window]
            errors = Counter(r[3] for r in window if r[3] != "ok")
            row = dict(run=meta.stem, group=group, minute=minute or "all", ok=len(ok),
                       errors=sum(errors.values()), ops_s=round(len(ok) / duration, 2),
                       p50_ms=percentile(ok, 50), p95_ms=percentile(ok, 95), p99_ms=percentile(ok, 99),
                       max_ms=percentile(ok, 100), delay_p99_ms=percentile(delay, 99),
                       over50ms=sum(t > 50_000 for t in ok), over100ms=sum(t > 100_000 for t in ok),
                       failures=json.dumps(errors, separators=(",", ":")))
            if not minute:
                cold = [r[3] for r in timings if r[1]]
                row.update(usage=len(timings), cold=len(cold), cold_pct=round(100 * len(cold) / len(timings), 3),
                           queue_p95_ms=percentile([r[2] for r in timings], 95), init_p50_ms=percentile(cold, 50))
            yield row


def list_rows(file):
    rows = csv.reader(file)
    next(rows)
    return rows


if __name__ == "__main__":
    root = Path(sys.argv[1])
    with (root / "soak.tsv").open("w") as file:
        writer = None
        for name in sys.argv[2:] or ("base6", "busy6", "busy8", "base8"):
            for row in report(root / (name + ".json")):
                if writer is None:
                    writer = csv.DictWriter(file, row.keys(), delimiter="\t", lineterminator="\n")
                    writer.writeheader()
                writer.writerow(row)
