"""Measure batching, file transfers and a second app using disposable loopback MinIO."""
import argparse
import hashlib
import json
import os
import tempfile
import threading
import time
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import urlsplit

from support import app, assertions, fixtures, installation
from support.load import sample, summary
from support.fixtures import HOST as alpha
from support.fixtures import SLEEPER as beta
from support.s3 import S3Gate


def operations(events):
    result = Counter()
    for event in events:
        path = urlsplit(event["path"]).path
        method = event["method"]
        result[method] += 1
        if method == "PUT":
            size = len(event["body"])
            result["putBytes"] += size
            store = "installation" if "/installation/" in path else "other"
            kind = next((name for name in ("segments", "snapshots") if f"/{name}/" in path),
                        "head" if path.endswith("/head") else "other")
            result[f"{store}.{kind}.putBytes"] += size
            if path.endswith("/apps/startup_idle_alpha/data/head"):
                result["alphaHeadPuts"] += 1
            if path.endswith("/installation/head"):
                result["installationHeadPuts"] += 1
            if "/segments/" in path:
                result["segmentPuts"] += 1
    return dict(result)


def trial(args, gate, root, report):
    env = fixtures.storage(root, gate.endpoint)
    report["readerCpu"] = env.get("KONAE_TEST_READER_CPU")
    report["serverCpus"] = env.get("KONAE_TEST_SERVER_CPUS")
    if hasattr(os, "sched_getaffinity"):
        report["generatorCpus"] = sorted(os.sched_getaffinity(0))
    env["TOKIO_WORKER_THREADS"] = "2"
    env["KONAE_TEST_TIMING"] = "1"
    with installation.server(args.binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
        owner = fixtures.create_owner(port)
        idle_apps = {f"idle_{index:05d}" for index in range(args.dormant)}
        for number, app_id in enumerate(sorted(idle_apps), 1):
            fixtures.seed_apps(port, owner, [app_id])
            with gate.lock:
                gate.events.clear()
            if number % 100 == 0:
                print(f"Published {number} of {args.dormant} dormant apps", flush=True)
        fixtures.seed_apps(port, owner, fixtures.APPS, record_attempts=True)
        _, writer = app.app_account(port, alpha, app.ACCOUNTS[0])
        _, reader = app.app_account(port, beta, app.ACCOUNTS[1])

        readers = [reader] + [app.app_account(port, beta, f"reader{i}@example.test")[1] for i in range(3)]
        writers = [writer] + [app.app_account(port, alpha, f"writer{i}@example.test")[1] for i in range(4)]
        timings = {"reserve": [], "bodyAndCommit": [], "download": [],
                   "objectPut": [], "afterObjectPut": []}

        def upload(name, data):
            start = time.monotonic()
            transfer = app.runtime_call(port, alpha, writer, "transfer_begin", {
                "name": name, "type": "application/octet-stream", "visibility": "private",
                "size": len(data), "sha256": hashlib.sha256(data).hexdigest(),
            })
            if name == "object.bin":
                timings["reserve"].append(time.monotonic() - start)
            assert transfer["uploadUrl"] == "/_konae/transfers/" + transfer["transferId"]

            def put():
                response, _ = app.app_request(port, alpha, transfer["uploadUrl"], data,
                    cookie=writer, method="PUT", content_type="application/octet-stream")
                return json.loads(response)["result"]["id"]

            if name == "held.bin":
                gate.arm(lambda path: urlsplit(path).path.endswith("/" + transfer["transferId"]), "before")
                with ThreadPoolExecutor(2) as pool:
                    pending = pool.submit(put)
                    try:
                        assert gate.reached.wait(5), "The private object did not reach S3"
                        latency = pool.submit(read).result(timeout=3)
                        assert not pending.done(), "The blocked upload finished before the second app read"
                        report["neighborDuringBlockedPutMs"] = round(latency * 1000, 3)
                    finally:
                        gate.open()
                    return pending.result(timeout=10)
            started = time.monotonic()
            file_id = put()
            if name == "object.bin":
                completed = time.monotonic()
                timings["bodyAndCommit"].append(completed - started)
                event, = [e for e in gate.observe()[offset:] if e["method"] == "PUT" and file_id in e["path"]]
                timings["objectPut"].append(event["finished"] - event["started"])
                timings["afterObjectPut"].append(completed - event["finished"])
            if name == "seed.txt":
                assert put() == file_id
            return file_id

        tiny = upload("seed.txt", b"seed")
        gate.delay = args.delay_ms / 1000

        def read(index=0):
            start = time.monotonic()
            assert app.call(port, beta, "actions_invoke", {"name": "entries.mine", "input": {}},
                            readers[index % len(readers)]) == []
            return time.monotonic() - start

        def phase(*load):
            return sample(port, beta, readers, args.samples, *load)

        expected = [[] for _ in writers]

        def write(client, index):
            actor = client % len(writers)
            key = f"op-{concurrency}-{client}-{index:08}"
            app.runtime_call(port, alpha, writers[actor], "entries.add", {
                "key": key, "fileId": tiny, "body": key})
            expected[actor].append(key)

        for i in range(len(readers)):
            read(i)
        report["neighborIdle"], _, _ = phase()
        for concurrency in (1, 8):
            offset = len(gate.observe())
            neighbor, durations, elapsed = phase(write, concurrency, .17 if concurrency == 8 else .09)
            report[f"writers{concurrency}"] = {
                "alpha": summary(durations), "neighbor": neighbor,
                "elapsedMs": round(elapsed * 1000), "writesPerSecond": round(len(durations) / elapsed, 2),
                "s3": operations(gate.observe()[offset:])}

        offset = len(gate.observe())
        transfers = []
        def transfer(client, index):
            size = (32 * 1024, 1024 * 1024)[index % 2]
            data = os.urandom(size)
            start = time.monotonic()
            file = upload("object.bin", data)
            uploaded = time.monotonic()
            assert app.app_request(port, alpha, "/_konae/files/" + file, cookie=writer)[0] == data
            downloaded = time.monotonic()
            timings["download"].append(downloaded - uploaded)
            events = [e for e in gate.observe()[offset:] if file in e["path"]]
            assert [e["method"] for e in events] == ["PUT", "GET"]
            transfers.append({"bytes": size, "uploadMs": round((uploaded-start)*1000),
                              "downloadMs": round((downloaded-uploaded)*1000)})

        neighbor, _, _ = phase(transfer)
        report["files"] = {"objects": transfers, "neighbor": neighbor,
                           "phases": {k: summary(v) for k, v in timings.items()},
                           "s3": operations(gate.observe()[offset:])}
        assert not any(tiny in e["path"] for e in gate.observe()[offset:])
        held = upload("held.bin", b"slow object")
        assert app.app_request(port, alpha, "/_konae/files/" + held, cookie=writer)[0] == b"slow object"
        with ThreadPoolExecutor(2) as pool:
            gate.arm(lambda path: urlsplit(path).path.endswith("/installation/head"), "before")
            pending = pool.submit(upload, "shared.bin", b"slow publication")
            try:
                assert gate.reached.wait(5), "No installation publication during upload"
                started = threading.Event()

                def probe():
                    started.set()
                    return read()

                neighbor = pool.submit(probe)
                assert started.wait(3)
                time.sleep(.25)
                completed = neighbor.done()
            finally:
                gate.open()
            report["installationProbe"] = {
                "minimumHoldMs": 250, "readCompletedDuringHold": completed,
                "neighborMs": round(neighbor.result(timeout=3) * 1000, 3),
            }
            shared = pending.result(timeout=10)
            assert app.app_request(port, alpha, "/_konae/files/" + shared, cookie=writer)[0] == b"slow publication"
        assert completed, "The installation write stalled the second app"
        def verify_rows():
            for session, keys in zip(writers, expected):
                rows = assertions.all_entries(port, session)
                assert [r["body"] for r in rows] == sorted(keys)
                assert all(r["file_id"] == tiny and r["idempotency_key"] == r["body"] for r in rows)
        verify_rows()

    offset = len(gate.observe())
    begin = time.monotonic()
    with installation.server(args.binary, env) as (port, _):
        ready = time.monotonic()
        startup = gate.observe()[offset:]
        assert not fixtures.app_head_gets(startup)
        assert read() > 0
        first_read = time.monotonic()
        assert assertions.entries(port, writer)
        reopened = time.monotonic()
        verify_rows()
        observed = gate.observe()[offset:]
        dormant_access = sum(bool(set(urlsplit(e["path"]).path.split("/")) & idle_apps) for e in observed)
        history = sum(e["method"] == "GET" and any(part in e["path"] for part in
                      ("/segments/", "/snapshots/", "/app-data/")) for e in observed)
        report["restart"] = {
            "additionalDormantApps": args.dormant, "dormantRequests": dormant_access,
            "historyGets": history, "readyMs": round((ready - begin) * 1000),
            "firstReadMs": round((first_read - begin) * 1000),
            "bothReadMs": round((reopened - begin) * 1000), "s3": operations(observed),
            "startupS3": operations(startup),
        }
        assert dormant_access == history == 0
    report["confirmedAfterRestart"] = sum(map(len, expected))
    idle = report["neighborIdle"]["p95Ms"]
    report["neighborP95Ratio"] = {
        label: round(report[label]["neighbor"]["p95Ms"] / idle, 3)
        for label in ("writers1", "writers8", "files")
    }
    report["budgetFailures"] = [label for label in report["neighborP95Ratio"]
                                if report[label]["neighbor"]["p95Ms"] >= 1.2 * idle]
    if idle >= 10:
        report["budgetFailures"].append("neighborIdle")
    for label in ("writers1", "writers8"):
        group = report[label]
        group["writesPerHeadPut"] = round(group["alpha"]["count"] / group["s3"]["alphaHeadPuts"], 2)
    phases = [report["neighborIdle"], *(report[k]["neighbor"] for k in ("writers1", "writers8", "files"))]
    report["generatorDelayed"] = any(p["dispatch"]["p95Ms"] >= 2.5 for p in phases)
    report["functionalOk"] = True
    report["ok"] = not report["budgetFailures"] and not report["generatorDelayed"]


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without Python optimization")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--dormant", type=int, default=0, choices=range(10001), metavar="0..10000",
                        help="additional real publications, requires disk space for each app")
    parser.add_argument("--delay-ms", type=int, default=30, choices=range(301), metavar="0..300")
    parser.add_argument("--samples", type=int, default=500)
    parser.add_argument("--enforce", action="store_true", help="fail if latency exceeds the proposed budgets")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if args.samples < (500 if args.enforce else 25):
        parser.error("Use at least 25 samples or 500 with --enforce")
    args.binary = args.binary.resolve(strict=True)
    with args.binary.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    report = {"ok": False, "runId": uuid.uuid4().hex, "delayMs": args.delay_ms, "binarySha256": digest}
    try:
        with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
            try:
                trial(args, gate, Path(tmp), report)
            except Exception:
                report["httpStatus"] = dict(Counter(str(row.get("status")) for row in gate.observe()))
                raise
    finally:
        args.report.write_text(json.dumps(report, indent=2) + "\n")
    if args.enforce and report["generatorDelayed"]:
        raise SystemExit("The load generator missed its schedule. Repeat on an isolated worker.")
    if args.enforce and report["budgetFailures"]:
        raise SystemExit("Latency budget exceeded for " + ", ".join(report["budgetFailures"]))
