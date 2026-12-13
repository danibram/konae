"""Measure continuous HTTP traffic across clean handoffs with an inherited listener."""
import argparse
import json
import math
import os
import socket
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from support import app, assertions, fixtures, installation
from support.fixtures import HOST as host
from support.s3 import S3Gate


def exercise(binary, root, gate, cycles, report):
    env = fixtures.storage(root, gate.endpoint)
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(128)
        port = listener.getsockname()[1]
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
            while not done.is_set() and len(writes) < 49:
                started = time.monotonic()
                key = f"op-{len(writes):03}"
                app.runtime_call(port, host, session, "entries.add",
                                    {"key": key, "fileId": private, "body": key})
                writes.append(time.monotonic() - started)
                wrote.set()
                done.wait(0.15)

        with ThreadPoolExecutor(2) as pool:
            try:
                with installation.server(binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1"), listener=listener):
                    owner = fixtures.create_owner(port)
                    fixtures.seed_two_apps(port, owner)
                    _, session = app.app_account(port, host, app.ACCOUNTS[0])
                    private = app.upload_private(port, host, session, "test.txt", b"private")
                    reading, writing = pool.submit(traffic), pool.submit(mutations)
                    assert wrote.wait(10)
                    stop = time.monotonic()
                for cycle in range(cycles):
                    down = time.monotonic()
                    offset = len(gate.observe())
                    with installation.server(binary, env, listener=listener):
                        ready = time.monotonic()
                        assertions.assert_page(port)
                        rows = assertions.entries(port, session)
                        now = time.monotonic()
                        assert rows
                        events = gate.observe()[offset:]
                        assert not any(private in e["path"] or "/startup_idle_beta/" in e["path"] for e in events)
                        assert not any(e["method"] == "GET" and any(s in e["path"] for s in
                                       ("/segments/", "/snapshots/")) for e in events)
                        report["cycles"].append({"shutdownMs": round((down-stop)*1000),
                            "startupMs": round((ready-down)*1000), "totalMs": round((now-stop)*1000),
                            "operations": len(events)})
                        if cycle + 1 == cycles:
                            done.set()
                            reading.result(timeout=15)
                            writing.result(timeout=15)
                            rows = assertions.entries(port, session)
                            assert [r["body"] for r in rows] == [f"op-{i:03}" for i in range(len(writes))]
                        stop = time.monotonic()
            finally:
                done.set()
                listener.close()
        report.update(reads=len(reads), confirmed=len(writes), maxReadMs=round(max(reads)*1000),
                      maxWriteMs=round(max(writes)*1000))
        assert len(writes) >= cycles and len(reads) >= cycles
        report["p95Ms"] = sorted(r["totalMs"] for r in report["cycles"])[math.ceil(cycles*0.95)-1]
        if cycles == 30:
            assert report["p95Ms"] < 3000, report
        report["ok"] = True


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without Python optimization")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--cycles", type=int, choices=[3, 30], default=3)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    report = {"ok": False, "cycles": []}
    try:
        with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
            gate.delay = 0.030
            exercise(args.binary.resolve(strict=True), Path(tmp), gate, args.cycles, report)
    finally:
        args.report.write_text(json.dumps(report, indent=2) + "\n")
