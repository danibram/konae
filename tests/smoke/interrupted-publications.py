"""Reject one S3 head write or lose its reply and check that serving resumes without a restart."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import sys
import tempfile
import threading
import time

from support import app, fixtures, installation
from support.s3 import S3Gate


def head_writes(gate, work):
    start = len(gate.observe())
    work()
    return list(dict.fromkeys(e["path"] for e in gate.observe()[start:]
                              if any(name.lower() == "if-match" for name in e["headers"])))


def main(binary, label):
    host, other, email = fixtures.SLEEPER, fixtures.HOST, app.ACCOUNTS[1]
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp), gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0",
                   KONAE_STORAGE_REVALIDATE_SECONDS="1")
        with installation.server(binary, env) as (port, server):
            fixtures.seed_two_apps(port, fixtures.create_owner(port), private_beta=True)
            _, session = app.app_account(port, host, email)
            files, transfers = {}, []

            def upload(name):
                while transfers:
                    app.runtime_call(port, host, session, "transfer_cancel", {"transferId": transfers[-1]})
                    transfers.pop()
                transfers.append(app.upload(port, host, session, name.encode()))
                file = app.runtime_call(port, host, session, "files_upload", {
                    "transferId": transfers[-1], "name": name, "type": "text/plain", "visibility": "private"})
                files[file["id"]] = name.encode()

            readers = [f"reader-{number}@recovery.test" for number in range(5)]
            for reader in readers:
                app.app_account(port, other, reader)

            def reset_password():
                app.app_request(port, other, "/_konae/auth/recover", {"email": readers.pop()})

            def serving():
                for file, contents in files.items():
                    if app.app_request(port, host, "/_konae/files/" + file, cookie=session)[0] != contents:
                        return False
                return b"" != app.app_request(port, other, "/")[0]

            def interrupt(head, work, lose_reply):
                start = len(gate.observe())
                gate.arm(head, "after" if lose_reply else "unavailable")
                with ThreadPoolExecutor(1) as pool:
                    pending = pool.submit(work)
                    if lose_reply:
                        assert gate.reached.wait(20)
                        time.sleep(1.5)
                        gate.abort()
                    try:
                        pending.result()
                        accepted = True
                    except (AssertionError, OSError):
                        accepted = False
                gate.open()
                events = [event for event in gate.observe()[start:] if event["path"] == head]
                assert any(event.get("status") == 503 or event.get("response_dropped") for event in events)
                return accepted

            def visit(stop):
                while not stop.is_set():
                    try:
                        app.app_request(port, host, "/_konae/files/" + next(iter(files)), cookie=session)
                    except OSError:
                        pass

            def resumes():
                try:
                    return serving()
                except OSError:
                    return False

            work = {"upload": lambda: upload("first.txt"), "email": reset_password}[label]
            upload("seed.txt")
            heads = head_writes(gate, work)
            for lose_reply in (False, True):
                for number, head in enumerate(heads):
                    stop = threading.Event()
                    with ThreadPoolExecutor(24) as visitors:
                        for _ in range(24):
                            visitors.submit(visit, stop)
                        try:
                            accepted = interrupt(head, work, lose_reply)
                            start = time.monotonic()
                            installation.wait(resumes, f"{label} {number} needs a restart", 45)
                        finally:
                            stop.set()
                    upload("after.txt")
                    _, session = app.app_login(port, host, email)
                    assert serving() and server.poll() is None
                    print(label, number, "lost reply" if lose_reply else "rejected", "accepted" if accepted else "refused",
                          "resumed in", round(time.monotonic() - start, 1), "seconds", flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(), sys.argv[2])
