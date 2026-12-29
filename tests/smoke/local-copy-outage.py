"""Run with with-rustfs.py and a Konae binary. Use only a disposable copy bucket."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError

from support import app, fixtures, installation
from support.s3 import S3Gate


def run(binary, duration):
    assert os.environ["KONAE_TEST_S3_BUCKET"] == "konae-test"
    with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        root = Path(work) / "data"
        root.mkdir()
        env = dict(os.environ, **installation.setting(root))
        env.update(KONAE_COPY_SECRET="test-local-only-restore-secret-key", KONAE_DOMAIN="localhost",
                   KONAE_SETUP_KEY=app.SETUP_KEY, KONAE_PUBLIC_ORIGIN="http://app.localhost",
                   KONAE_COPY_S3="1", KONAE_COPY_S3_ENDPOINT=gate.endpoint,
                   KONAE_COPY_S3_PATH_STYLE="1", RUST_MIN_STACK="16777216")
        for key in ("ACCESS_KEY", "SECRET_KEY", "BUCKET"):
            env["KONAE_COPY_S3_" + key] = env["KONAE_TEST_S3_" + key]
        host = fixtures.SLEEPER
        email = app.ACCOUNTS[1]
        with installation.server(binary, env) as (port, _):
            fixtures.seed_two_apps(port, fixtures.create_owner(port), private_beta=True)
            app.app_account(port, host, email)
            installation.wait(lambda: installation.complete(port), "no base copy", 90)

        env["KONAE_COPY_INTERVAL_SECONDS"] = "20"
        gate.arm(lambda path: True, "unavailable", method=None)
        start = time.monotonic()
        expected = []
        with installation.server(binary, env) as (port, _):
            while True:
                _, session = app.app_login(port, host, email)
                marker = f"marker-{len(expected):03}"
                if not expected:
                    private = app.upload_private(port, host, session, "test.txt", b"private")
                change = {"key": marker, "body": marker, "fileId": private}
                app.runtime_call(port, host, session, "entries.add", change)
                expected.append({"idempotency_key": marker, "body": marker, "file_id": private})
                assert app.runtime_call(port, host, session, "entries.mine", {}) == expected
                assert app.app_request(port, host, "/_konae/files/" + private, cookie=session)[0] == b"private"
                elapsed = time.monotonic() - start
                print("validated", len(expected), "elapsed", round(elapsed, 2), flush=True)
                if elapsed >= duration:
                    break
                time.sleep(min(60, duration - elapsed))
            assert any(event.get("status") == 503 for event in gate.observe())
            end = time.time() * 1000
            gate.open()

            def caught_up():
                target, = installation.targets(port)
                if (target["lastCutAt"] or 0) >= end and not target["lastError"] and not target["inProgress"]:
                    return target["lastCopyId"]

            point = installation.wait(caught_up, "copy did not catch up", 150)

        restored = Path(work) / "restored"
        restored.mkdir()
        env.update(KONAE_DATA_DIR=str(restored), KONAE_COPY_INTERVAL_SECONDS="3600")
        subprocess.run([binary, "restore", "--from", "s3://konae-test/copies", "--copy", point],
                       env=env, check=True, timeout=120)
        with installation.server(binary, env) as (port, _):
            _, fresh = app.app_login(port, host, email)
            assert app.runtime_call(port, host, fresh, "entries.mine", {}) == expected
            assert app.app_request(port, host, "/_konae/files/" + private, cookie=fresh)[0] == b"private"
            try:
                app.app_request(port, host, "/_konae/files/" + private, cookie=session)
            except HTTPError as refused:
                assert refused.code in (401, 403, 404)
            else:
                raise AssertionError("restore accepted the old session")
            print("restored", len(expected), "markers from", point, flush=True)


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True), int(sys.argv[2]) if len(sys.argv) > 2 else 1800)
