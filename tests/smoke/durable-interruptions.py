"""Interrupt only a disposable RustFS store and check private access after recovery."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import sys
import tempfile
import time

from support import app, fixtures, installation
from support.s3 import S3Gate


def unavailable(call):
    try:
        call()
    except (AssertionError, OSError):
        return True
    return False


def main(binary):
    host, email = fixtures.SLEEPER, app.ACCOUNTS[1]
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp), gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0")
        with installation.server(binary, env) as (port, server):
            fixtures.seed_two_apps(port, fixtures.create_owner(port), private_beta=True)
            _, session = app.app_account(port, host, email)
            private = app.upload_private(port, host, session, "test.txt", b"private")
            expected = []

            def read():
                return app.runtime_call(port, host, session, "entries.mine", {})

            def write(key):
                app.runtime_call(port, host, session, "entries.add", {
                    "key": key, "fileId": private, "body": key})
                expected.append({"idempotency_key": key, "body": key, "file_id": private})

            write("before")
            assert read() == expected
            for seconds in (5, 30, 120):
                time.sleep(6)
                offset = len(gate.observe())
                gate.arm(lambda path: True, "unavailable", method=None)
                with ThreadPoolExecutor(2) as pool:
                    login = pool.submit(unavailable, lambda: app.app_login(port, host, email))
                    mutation = pool.submit(unavailable, lambda: write("unconfirmed"))
                    time.sleep(seconds)
                    blocked = sum(e.get("status") == 503 for e in gate.observe()[offset:])
                    gate.open()
                    resumed = time.monotonic()
                    assert blocked > 0
                    print(seconds, "seconds", blocked, "rejections", flush=True)
                    assert login.result() and mutation.result(), "unexpected confirmation"
                while True:
                    try:
                        _, session = app.app_login(port, host, email)
                        break
                    except (AssertionError, OSError):
                        assert time.monotonic() - resumed < 60 and server.poll() is None
                        time.sleep(1)
                assert read() == expected
                write(f"recovered-{seconds:03}")
                assert read() == expected
                assert app.app_request(port, host, "/_konae/files/" + private, cookie=session)[0] == b"private"
                duration = time.monotonic() - resumed
                print("recovery", round(duration, 3), "seconds", flush=True)
                assert duration < 60


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
