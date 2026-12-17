"""Check the per-PID lifecycle against the Linux snapshots from turnover.py."""
import csv
import json
from pathlib import Path
import sys


def reconcile(lines, observed):
    live = set()
    for line in lines:
        _, _, pid, event, reason = line.split()
        pid = int(pid)
        if event == "start":
            assert pid not in live
            live.add(pid)
        else:
            assert pid in live, (event, reason, pid)
            if event == "stop":
                live.remove(pid)
    assert live == set(observed), (live, observed)


def table(name, rows):
    with open(name, "w", newline="") as output:
        writer = csv.writer(output, delimiter="\t", lineterminator="\n")
        writer.writerows(rows)


def report(root, dest):
    events = [["run", "phase", "ms", "pid", "event", "reason"]]
    total = [["run", "seconds", "ok", "http503", "http504", "dropped", "usage",
              "retained", "stopped", "after_probe_ms_by_app"]]
    for label in ("normal", "tight"):
        folder = root / label

        def read(name):
            return json.loads((folder / name).read_text())

        lines = (folder / "events.log").read_text().splitlines()
        snapshots = read("snapshots.json")
        start = 0
        for phase in ("warm", "load", "probe", "idle"):
            end = snapshots[phase]["events"]
            assert start <= end <= len(lines)
            reconcile(lines[:end], snapshots[phase]["pids"])
            events.extend([label, phase, *line.split()[1:]] for line in lines[start:end])
            start = end
        assert end == len(lines) and not snapshots["idle"]["pids"]
        load = lines[snapshots["warm"]["events"]:snapshots["load"]["events"]]
        metrics = read(label + ".json")

        def count(name):
            return metrics[name]["values"]["count"]

        ok = count("valid")
        busy = count("invalid{code:503}")
        expired = count("invalid{code:504}")
        assert busy + expired == count("invalid") and not count("wrong_data")
        before, after = read(label + ".drain")
        saved = [y - x for x, y in zip(before["counts"], after["counts"], strict=True)]
        assert saved == [count(f"valid{{app:{i}}}") + count(f"invalid{{app:{i}}}") for i in range(6)]
        assert sum(saved) == count("http_reqs") == ok + busy + expired
        stats = read(label + ".stats")
        assert stats["rate"] == 12000
        probes = read("probe-ms.json")
        assert len(probes) == 6
        total.append([label, stats["duration"], ok, busy, expired,
                      count("dropped_iterations") if "dropped_iterations" in metrics else 0,
                      sum(saved), sum(" retained " in line for line in load),
                      sum(" stop " in line for line in load), ",".join(map(str, probes))])
    table(dest / "events.tsv", events)
    table(dest / "load.tsv", total)


if __name__ == "__main__":
    report(Path(sys.argv[1]), Path(sys.argv[2]))
