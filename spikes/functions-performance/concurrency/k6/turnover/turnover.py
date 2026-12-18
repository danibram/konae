"""Reconcile the supervisor's lifecycle events against Linux and Usage after k6."""
import json
import os
import re
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import benchmark as b
from check import reconcile


def workers(pid):
    return sorted(p for p, sample in b.process_cpu(pid).items() if sample["role"] == "worker")


def events(log):
    return [line for line in log.read_text().splitlines()
            if re.fullmatch(r"kf06 \d+ \d+ [a-z_]+ [a-z_]+", line)]


def probe(ref, server, app, index, start):
    host = app["host"]
    headers = {"Host": host, "Origin": "http://" + host}
    raw, _ = ref.local_request(server, "/api/records/public", headers=headers)
    elapsed = round((time.monotonic() - start) * 1000, 3)
    expected = [{"id": f"seed-{n:04d}", "value": f"app{index}-00-{n:04d}-" + "a" * 96}
                for n in range(20)]
    assert raw == json.dumps(expected, separators=(",", ":")).encode()
    return elapsed


def run(root, label, timeout, seconds, binary, pair):
    os.environ.update(BENCH_RATE_CHECK="1", BENCH_USAGE_BARRIER="1")
    root.mkdir(exist_ok=True, mode=0o700)
    ref = b.run.fixture(root, Path("/fixture"))
    if not (root / "apps.json").exists():
        b.seed(ref, root)
    apps = json.loads((root / "apps.json").read_text())
    ref.HOST = apps[0]["host"]
    setup = b.config

    def config(*args):
        env, port = setup(*args)
        env["KONAE_FUNCTIONS_PREPARER"] = str(pair / "konae-functions-prepare")
        env["KONAE_FUNCTIONS_RUNNER"] = str(pair / "konae-functions-runner-wasm")
        env["KONAE_FUNCTIONS_TIMEOUT_MS"] = str(timeout)
        env["KONAE_FUNCTIONS_IDLE_MS"] = "5000"
        return env, port

    b.config = config
    verify = b.run.worker_snapshot

    def snapshot_or_empty(pid):
        return verify(pid) if workers(pid) else {"rssKiB": []}

    b.run.worker_snapshot = snapshot_or_empty
    b.OUT = b.OUT / label
    b.OUT.mkdir()
    log = root / "mimalloc.log"
    log.write_text("")
    initial = b.counts(apps)
    with b.serve(ref, root, apps, "mimalloc", 2, 12, binary) as servers:
        port, server = servers[0]
        b.trial(root, servers, "mimalloc", "warm", 5)
        warm = b.wait_counts(apps, initial, b.OUT / "warm.json", checks=3)
        snapshots = {}

        def snapshot(phase):
            observed = workers(server.pid)
            lines = events(log)
            reconcile(lines, observed)
            snapshots[phase] = dict(pids=observed, events=len(lines))
            (b.OUT / "events.log").write_text("".join(line + "\n" for line in lines))
            (b.OUT / "snapshots.json").write_text(json.dumps(snapshots))

        snapshot("warm")
        assert len(snapshots["warm"]["pids"]) == 12
        b.trial(root, servers, "mimalloc", label, seconds, rate=12000,
                expected_workers=12, usage_check=(apps, warm))
        snapshot("load")
        with ThreadPoolExecutor(max_workers=6) as pool:
            start = time.monotonic()
            futures = [pool.submit(probe, ref, port, app, i, start) for i, app in enumerate(apps)]
            times = [f.result() for f in futures]
        (b.OUT / "probe-ms.json").write_text(json.dumps(times))
        snapshot("probe")
        time.sleep(5.5)
        snapshot("idle")
        assert not snapshots["idle"]["pids"]
        assert not json.loads((b.OUT / (label + ".json")).read_text())["wrong_data"]["values"]["count"]
        print(snapshots, times)


if __name__ == "__main__":
    run(Path("/tmp/test"), sys.argv[1], int(sys.argv[2]), int(sys.argv[3]),
        Path(sys.argv[4]), Path(sys.argv[5]))
