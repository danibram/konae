"""Measure continuous HTTP traffic across clean handoffs with an inherited listener."""
import argparse
import hashlib
import json
import math
import os
import socket
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
from pathlib import Path

from support import app, assertions, fixtures, installation
from support.fixtures import HOST as host
from support.s3 import S3Gate


@contextmanager
def local(binary, env):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(128)
        def server(bootstrap=False):
            boot = dict(env, KONAE_STORAGE_BOOTSTRAP="1") if bootstrap else env
            return installation.server(binary, boot, listener=listener)
        yield listener.getsockname()[1], server, None


def exercise(binary, root, gate, cycles, report, supervised):
    env = fixtures.storage(root, gate.endpoint)
    if supervised:
        from support.supervisor import stack
        backend = stack(root, env, report)
    else:
        backend = local(binary, env)
    with backend as (port, server, exercise_editor):
        done = threading.Event()
        wrote = threading.Event()
        reads, writes = [], []

        def traffic():
            while not done.is_set():
                started = time.monotonic()
                assertions.assert_page(port)
                reads.append(time.monotonic() - started)
                done.wait(0.05)

        def mutations():
            while not done.is_set():
                started = time.monotonic()
                key = f"op-{len(writes):08}"
                app.runtime_call(port, host, session, "entries.add",
                                    {"key": key, "fileId": private, "body": key})
                writes.append(time.monotonic() - started)
                wrote.set()
                done.wait(0.15)

        with ThreadPoolExecutor(2) as pool:
            try:
                with server(bootstrap=True):
                    owner = fixtures.create_owner(port)
                    fixtures.seed_apps(port, owner, fixtures.APPS, record_attempts=True)
                    _, session = app.app_account(port, host, app.ACCOUNTS[0])
                    private = app.upload_private(port, host, session, "test.txt", b"private")
                    reading, writing = pool.submit(traffic), pool.submit(mutations)
                    assert wrote.wait(10)
                    if exercise_editor:
                        exercise_editor()
                    stop = time.monotonic()
                for cycle in range(cycles):
                    down = time.monotonic()
                    offset = len(gate.observe())
                    key = f"handoff-{cycle:03}"
                    queued = HTTPConnection("127.0.0.1", port, timeout=15)
                    queued.request("POST", "/_konae/mcp", json.dumps({
                        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": "actions_invoke", "arguments": {"name": "entries.add",
                                   "input": {"key": key, "fileId": private, "body": key}}},
                    }), {"Host": host, "Cookie": session, "Content-Type": "application/json"})
                    with server():
                        ready = time.monotonic()
                        try:
                            reply = queued.getresponse()
                            assert reply.status == 200 and not json.load(reply)["result"].get("isError")
                        finally:
                            queued.close()
                        assertions.assert_page(port)
                        rows = app.runtime_call(port, host, session, "entries.page", {"after": f"handoff-{cycle-1:03}" if cycle else "!"})
                        now = time.monotonic()
                        assert rows and rows[0]["body"] == key and rows[0]["file_id"] == private
                        events = gate.observe()[offset:]
                        assert not any(private in e["path"] or "/startup_idle_beta/" in e["path"] for e in events)
                        assert not any(e["method"] == "GET" and any(s in e["path"] for s in
                                       ("/segments/", "/snapshots/")) for e in events)
                        report["cycles"].append({"shutdownMs": round((down-stop)*1000),
                            "startupMs": round((ready-down)*1000), "totalMs": round((now-stop)*1000),
                            "queuedWrite": key, "operations": len(events)})
                        if cycle + 1 == cycles:
                            done.set()
                            reading.result(timeout=15)
                            writing.result(timeout=15)
                            rows = assertions.all_entries(port, session)
                            expected = [f"handoff-{i:03}" for i in range(cycles)]
                            expected.extend(f"op-{i:08}" for i in range(len(writes)))
                            assert [r["idempotency_key"] for r in rows] == expected
                            assert all(r["body"] == r["idempotency_key"] and r["file_id"] == private for r in rows)
                        stop = time.monotonic()
            finally:
                done.set()

        report.update(reads=len(reads), confirmed=len(writes) + cycles, maxReadMs=round(max(reads)*1000),
                      maxWriteMs=round(max(writes)*1000))
        assert len(writes) >= cycles and len(reads) >= cycles
        report["p95Ms"] = sorted(r["totalMs"] for r in report["cycles"])[math.ceil(cycles*0.95)-1]
        if cycles >= 30:
            assert report["p95Ms"] < 3000, report
        report["ok"] = True


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without Python optimization")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--cycles", type=int, choices=[3, 30, 100], default=3)
    parser.add_argument("--supervised", action="store_true")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    with args.binary.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    report = {"ok": False, "cycles": [], "binarySha256": digest}
    try:
        with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
            gate.delay = 0.030
            exercise(args.binary.resolve(strict=True), Path(tmp), gate, args.cycles, report, args.supervised)
    finally:
        args.report.write_text(json.dumps(report, indent=2) + "\n")
