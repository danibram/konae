"""Rebuild the comparison from k6 summaries and Linux process counters."""

import csv
import json
import statistics
import sys
from pathlib import Path


def load(path):
    return json.loads(path.read_text())


def measure(data, group=""):
    def value(key, field):
        return data[key + group]["values"][field]

    ok = int(value("valid", "count"))
    bad = int(value("invalid", "count"))
    return (
        ok,
        bad,
        *[round(value("http_req_duration", stat), 3) for stat in ["med", "p(95)", "p(99)"]],
    )


def resources(run):
    samples = run["samples"]
    start, end = samples[0], samples[-1]
    ticks = (end["t"] - start["t"]) * run["hz"]
    cpu = [round((end[k] - start[k]) / ticks, 2) for k in ["server", "client"]]
    rss = round(statistics.median(s["rss"] for s in samples) / 2**20, 1)
    pids = set().union(*(s["workers"] for s in samples))
    return *cpu, rss, len(pids)


def write(root, filename, fields, rows):
    with (root / filename).open("w", newline="") as f:
        writer = csv.writer(f, delimiter="\t", lineterminator="\n")
        writer.writerow(fields.split())
        writer.writerows(rows)


def cpu_rows(job, snapshots, run, valid):
    first, last = snapshots
    if not valid or first.keys() != last.keys():
        raise ValueError(f"{job} needs a stable pool and successful reads to measure CPU per read")
    unit = 1e6 / run["hz"]
    for role, expected in [("kernel", 1), ("worker", run.get("expected_workers") or 6)]:
        pids = [p for p in first if first[p]["role"] == role]
        if len(pids) != expected:
            raise ValueError(f"{job} expected {expected} {role} processes")
        delta = {
            field: sum(last[p][field] - first[p][field] for p in pids) / valid
            for field in ("user", "system", "minor")
        }
        yield (
            job,
            role,
            valid,
            round(delta["user"] * unit, 2),
            round(delta["system"] * unit, 2),
            round((delta["system"] + delta["user"]) * unit, 2),
            round(delta["minor"], 3),
        )


def linux_row(job, snapshots, valid):
    start, end = snapshots
    first, last = start["threads"], end["threads"]
    if not valid or not first or first.keys() != last.keys():
        raise ValueError(f"{job} needs stable worker threads for scheduler measurements")
    totals = [sum(last[t][i] - first[t][i] for t in first) for i in range(3)]
    calls = [end["io"][k] - start["io"][k] for k in ("syscr", "syscw")]
    if min(totals + calls) < 0:
        raise ValueError(f"{job} has decreasing Linux counters")
    return (
        job, valid, len(first),
        round(totals[0] / valid / 1000, 2),
        round(totals[1] / valid / 1000, 2),
        *(round(count / valid, 3) for count in [totals[2], *calls]),
    )


def switch_rows(job, snapshots, valid):
    if not all("switches" in sample for sample in snapshots):
        return
    if not valid:
        raise ValueError(f"{job} needs successful reads to measure context switches")
    for role in ("kernel", "worker"):
        first, last = [
            {tid: row[1:] for tid, row in sample["switches"].items() if row[0] == role}
            for sample in snapshots
        ]
        common = first.keys() & last.keys()
        if not common:
            raise ValueError(f"{job} has no stable {role} threads")
        totals = [0, 0]
        for tid in common:
            for i in range(2):
                delta = last[tid][i] - first[tid][i]
                if delta < 0:
                    raise ValueError(f"{job} has decreasing context switches for {tid}")
                totals[i] += delta
        new = last.keys() - first.keys()
        new_totals = [sum(last[tid][i] for tid in new) for i in range(2)]
        yield (
            job, role, valid, len(common), len(first) - len(common), len(new),
            *(round(value / valid, 4) for value in totals + new_totals),
        )


def main(root):
    overview = []
    cpu = []
    linux = []
    switches = []
    splits = []
    phases = []
    outcomes = []
    queues = []
    fields = "rows cold total_us queue_us init_us execution_us".split()
    failed = []
    worker = []
    jobs = ["next180", "konae180", "default60", "next3600", "konae3600", "default3600"]
    if (root / "runs.json").exists():
        jobs = load(root / "runs.json")
    for job in jobs:
        run = load(root / (job + ".stats"))
        data = load(root / (job + ".json"))
        assert run["label"] == job
        seconds = run["duration"]
        ok, bad, *latency = measure(data)
        assert (
            ok + bad
            == data["http_reqs"]["values"]["count"]
            == data["iterations"]["values"]["count"]
        )
        dropped = int(data.get("dropped_iterations", {"values": {"count": 0}})["values"]["count"])
        wrong = int(data["wrong_data"]["values"]["count"])
        refused = int(data["invalid{code:429}"]["values"]["count"])
        busy = int(data["invalid{code:503}"]["values"]["count"])
        successful = data["http_req_duration{expected_response:true}"]["values"]
        if bad or wrong or dropped or run["exit"]:
            failed.append(job)
        counters = root / (job + ".cpu")
        if ok and not wrong and not job.startswith("next") and counters.exists():
            snapshots = load(counters)
            first, last = snapshots
            expected = 1 + (run.get("expected_workers") or 6)
            if job not in failed or (first.keys() == last.keys() and len(first) == expected):
                cpu.extend(cpu_rows(job, snapshots, run, ok))
                path = root / (job + ".linux")
                if path.exists():
                    samples = load(path)
                    linux.append(linux_row(job, samples, ok))
                    switches.extend(switch_rows(job, samples, ok))
        if job in ("trace", "entry", "reply"):
            count = data.get("worker_samples", {}).get("values", {}).get("count", 0)
            if not ok or count != ok:
                raise ValueError(f"Only {count} of {ok} reads had a complete worker profile")
            stages = (
                "command load store instantiate input before_action exchange "
                "after_action finish output reply drop"
            )
            if job == "entry":
                stages = (
                    "entry decode adapter dispatch_parse request headers url "
                    "method context clients handler action"
                )
            elif job == "reply":
                stages = (
                    "decode parse resume stringify hono headers type "
                    "encode finish validate buffer chunk"
                )
            for stage in stages.split():
                values = data["worker_" + stage]["values"]
                stats = [round(values[k], 3) for k in ("avg", "med", "p(95)", "p(99)")]
                worker.append((job, stage, count, *stats))
        rps = round(data["valid"]["values"]["rate"], 1)
        overview.append(
            (
                job,
                seconds,
                run["rate"],
                ok,
                bad,
                wrong,
                refused,
                busy,
                dropped,
                rps,
                *latency,
                round(successful["p(95)"], 3),
                round(successful["p(99)"], 3),
                *resources(run),
            )
        )
        for key, values in [
            ("app", range(6)),
            ("scope", ["public", "member"]),
            ("window", range((seconds + 29) // 30)),
        ]:
            counts = 0
            for value in values:
                n, errors, *p = measure(data, "{" + key + ":" + str(value) + "}")
                counts += n + errors
                duration = min(30, seconds - value * 30) if key == "window" else seconds
                splits.append((job, key, value, n, errors, round(n / duration, 1), *p))
            assert counts == ok + bad, (job, key, counts, ok + bad)
        if not job.startswith("next"):
            rows = load(root / (job + ".usage"))
            assert [r["app"] for r in rows] == list(range(6))
            for r in rows:
                phases.append((job, r["app"], *(r[k] for k in fields)))
                groups = r.get("outcomes", {})
                if groups:
                    assert sum(row["rows"] for row in groups.values()) == r["rows"]
                for name, summary in groups.items():
                    outcomes.append((job, r["app"], name, *(summary[k] for k in fields)))
                    if "queue_p95_us" in summary:
                        queues.append((
                            job, r["app"], name, summary["rows"], summary["queue_us"],
                            summary["queue_p95_us"], summary["execution_us"],
                        ))
    write(
        root,
        "results.tsv",
        "run seconds target_rps correct errors wrong_data http429 http503 dropped correct_rps p50_ms p95_ms p99_ms success_p95_ms success_p99_ms server_cpus client_cpus rss_mib sampled_workers",
        overview,
    )
    write(
        root,
        "details.tsv",
        "run group value correct errors correct_rps p50_ms p95_ms p99_ms",
        splits,
    )
    write(root, "usage.tsv", "run app " + " ".join(fields), phases)
    if outcomes:
        write(root, "usage-outcomes.tsv", "run app outcome " + " ".join(fields), outcomes)
    if queues:
        write(root, "queue.tsv", "run app outcome rows queue_median_us queue_p95_us execution_median_us", queues)
    if worker:
        write(root, "phases.tsv", "run stage samples avg_us median_us p95_us p99_us", worker)
    if linux:
        write(
            root,
            "linux.tsv",
            "run correct threads worker_cpu_us worker_wait_us worker_slices kernel_reads kernel_writes",
            linux,
        )
    if switches:
        write(root, "switches.tsv",
              "run role correct stable_threads exited_threads new_threads voluntary_per_ok involuntary_per_ok "
              "new_voluntary_per_ok new_involuntary_per_ok",
              switches)
    if cpu:
        write(root, "cpu.tsv", "run role correct user_us system_us cpu_us minor_faults", cpu)
    print((root / "results.tsv").read_text())
    if failed:
        raise SystemExit(f"Check errors and dropped iterations in {failed}")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
