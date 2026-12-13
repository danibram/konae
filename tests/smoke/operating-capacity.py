"""Measure batching, file transfers and a second app using disposable loopback MinIO."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import math
import os
from pathlib import Path
import runpy
import tempfile
import threading
import time
from urllib.parse import urlsplit

restart = runpy.run_path(str(Path(__file__).with_name("durable-restart.py")))
app, cut, fixture, alpha, beta = (restart[k] for k in ("app", "cut", "fixture", "HOST", "SLEEPER"))


def percentile(values, fraction):
    return round(sorted(values)[math.ceil(len(values) * fraction) - 1] * 1000, 3)


def summary(values):
    return {"count": len(values), "p50Ms": percentile(values, .50),
            "p95Ms": percentile(values, .95), "maxMs": percentile(values, 1)}


def operations(events):
    result = Counter()
    for event in events:
        path = urlsplit(event["path"]).path
        method = event["method"]
        result[method] += 1
        if method == "PUT":
            result["putBytes"] += len(event["body"])
            if path.endswith("/startup_idle_alpha/head"):
                result["alphaHeadPuts"] += 1
            if path.endswith("/installation/head"):
                result["installationHeadPuts"] += 1
            if "/segments/" in path:
                result["segmentPuts"] += 1
    return dict(result)


def trial(args, gate, root, report):
    env = dict(os.environ, **cut["setting"](root))
    env.update(KONAE_DOMAIN="localhost", KONAE_PUBLIC_ORIGIN="http://app.localhost",
               KONAE_STORAGE_SECRET="synthetic durable startup fixture key",
               KONAE_SETUP_KEY=app["SETUP_KEY"], KONAE_STORAGE_LEASE_SECONDS="15",
               KONAE_STORAGE_S3_ENDPOINT=gate.endpoint, RUST_MIN_STACK="16777216")
    for key in ("BUCKET", "ACCESS_KEY", "SECRET_KEY"):
        env["KONAE_STORAGE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]
    with cut["server"](args.binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
        _, headers = cut["request"](port, "/_konae/owner/signup", {
            "email": app["OWNER_EMAIL"], "password": app["OWNER_PASSWORD"],
            "setupKey": app["SETUP_KEY"]}, {"Host": fixture["APP_HOST"]})
        owner = headers["Set-Cookie"].split(";")[0]
        assert app["call"](port, fixture["APP_HOST"], "session_inspect", {}, owner, owner=True)["can"]["publish"]
        idle_apps = {f"idle_{index:05d}" for index in range(args.dormant)}
        for app_id in sorted(idle_apps):
            fixture["seed_apps"](port, owner, [app_id])
            with gate.lock:
                gate.events.clear()
        fixture["seed_two_apps"](port, owner)
        _, writer = app["app_account"](port, alpha, app["ACCOUNTS"][0])
        _, reader = app["app_account"](port, beta, app["ACCOUNTS"][1])

        def upload(name, data):
            transfer = app["runtime_call"](port, alpha, writer, "transfer_begin", {
                "name": name, "type": "application/octet-stream", "visibility": "private",
                "size": len(data), "sha256": hashlib.sha256(data).hexdigest(),
            })
            assert transfer["uploadUrl"] == "/_konae/transfers/" + transfer["transferId"]

            def put():
                response, _ = app["app_request"](port, alpha, transfer["uploadUrl"], data,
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
            file_id = put()
            if name == "seed.txt":
                assert put() == file_id
            return file_id

        tiny = upload("seed.txt", b"seed")
        gate.delay = args.delay_ms / 1000

        def read():
            start = time.monotonic()
            assert app["runtime_call"](port, beta, reader, "entries.mine", {}) == []
            return time.monotonic() - start

        def write(index):
            key = f"op-{index:03}"
            start = time.monotonic()
            app["runtime_call"](port, alpha, writer, "entries.add", {
                "key": key, "fileId": tiny, "body": key})
            return time.monotonic() - start

        def measure_neighbor(started=None):
            if started:
                assert started.wait(timeout=10)
            durations = []
            for _ in range(25):
                durations.append(read())
                time.sleep(.025)
            return summary(durations)

        read()
        write(0)
        report["neighborIdle"] = measure_neighbor()
        for concurrency, count, start in ((1, 8, 1), (8, 32, 9)):
            offset = len(gate.observe())
            with ThreadPoolExecutor(concurrency + 1) as pool:
                event = threading.Event()
                neighbor = pool.submit(measure_neighbor, event)
                begin = time.monotonic()
                event.set()
                latencies = list(pool.map(write, range(start, start + count)))
                elapsed = time.monotonic() - begin
                events = gate.observe()[offset:]
                report[f"writers{concurrency}"] = {
                    "alpha": summary(latencies), "neighbor": neighbor.result(),
                    "elapsedMs": round(elapsed * 1000), "writesPerSecond": round(count / elapsed, 2),
                    "s3": operations(events)}
            expected = [f"op-{i:03}" for i in range(start + count)]
            assert [r["body"] for r in restart["entries"](port, writer)] == expected

        offset = len(gate.observe())
        with ThreadPoolExecutor(2) as pool:
            neighbor = pool.submit(measure_neighbor)
            transfers = []
            for size in (32 * 1024, 1024 * 1024):
                data = os.urandom(size)
                start = time.monotonic()
                file = upload("object.bin", data)
                uploaded = time.monotonic()
                assert app["app_request"](port, alpha, "/_konae/files/" + file, cookie=writer)[0] == data
                downloaded = time.monotonic()
                events = [e for e in gate.observe()[offset:] if file in e["path"]]
                assert [e["method"] for e in events] == ["PUT", "GET"]
                transfers.append({"bytes": size, "uploadMs": round((uploaded-start)*1000),
                                  "downloadMs": round((downloaded-uploaded)*1000)})
            report["files"] = {"objects": transfers, "neighbor": neighbor.result(),
                               "s3": operations(gate.observe()[offset:])}
        assert not any(tiny in e["path"] for e in gate.observe()[offset:])
        held = upload("held.bin", b"slow object")
        assert app["app_request"](port, alpha, "/_konae/files/" + held, cookie=writer)[0] == b"slow object"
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
            assert app["app_request"](port, alpha, "/_konae/files/" + shared, cookie=writer)[0] == b"slow publication"
        assert len(restart["entries"](port, writer)) == 41

    offset = len(gate.observe())
    begin = time.monotonic()
    with cut["server"](args.binary, env) as (port, _):
        ready = time.monotonic()
        startup = gate.observe()[offset:]
        assert not fixture["app_head_gets"](startup)
        assert [r["body"] for r in restart["entries"](port, writer)] == expected
        assert read() > 0
        reopened = time.monotonic()
        observed = gate.observe()[offset:]
        dormant_access = sum(bool(set(urlsplit(e["path"]).path.split("/")) & idle_apps) for e in observed)
        history = sum(e["method"] == "GET" and any(part in e["path"] for part in
                      ("/segments/", "/snapshots/", "/app-data/")) for e in observed)
        report["restart"] = {
            "additionalDormantApps": args.dormant, "dormantRequests": dormant_access,
            "historyGets": history, "readyMs": round((ready - begin) * 1000),
            "bothReadMs": round((reopened - begin) * 1000), "s3": operations(observed),
        }
        assert dormant_access == history == 0
    report["confirmedAfterRestart"] = len(expected)
    idle = report["neighborIdle"]["p95Ms"]
    report["neighborP95Ratio"] = {
        label: round(report[label]["neighbor"]["p95Ms"] / idle, 3)
        for label in ("writers1", "writers8", "files")
    }
    report["budgetFailures"] = [label for label, ratio in report["neighborP95Ratio"].items() if ratio >= 1.20]
    if idle >= 10:
        report["budgetFailures"].append("neighborIdle")
    for label in ("writers1", "writers8"):
        group = report[label]
        group["writesPerHeadPut"] = round(group["alpha"]["count"] / group["s3"]["alphaHeadPuts"], 2)
    report["ok"] = True


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without Python optimization")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--dormant", type=int, default=0, choices=range(10001), metavar="0..10000",
                        help="additional real publications, requires disk space for each app")
    parser.add_argument("--delay-ms", type=int, default=30, choices=range(301), metavar="0..300")
    parser.add_argument("--enforce", action="store_true", help="fail if latency exceeds the proposed budgets")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    args.binary = args.binary.resolve(strict=True)
    with args.binary.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    report = {"ok": False, "delayMs": args.delay_ms, "binarySha256": digest}
    try:
        with tempfile.TemporaryDirectory() as tmp, app["S3Gate"](os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
            try:
                trial(args, gate, Path(tmp), report)
            except Exception:
                report["httpStatus"] = dict(Counter(str(row.get("status")) for row in gate.observe()))
                raise
    finally:
        args.report.write_text(json.dumps(report, indent=2) + "\n")
    if args.enforce and report["budgetFailures"]:
        raise SystemExit("Latency budget exceeded for " + ", ".join(report["budgetFailures"]))
