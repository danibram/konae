"""Restore a signed app point through a private local socket while a sibling reads."""
import argparse
import json
import os
import subprocess
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from support import app, assertions, fixtures, installation
from support.fixtures import HOST as alpha
from support.fixtures import SLEEPER as beta
from support.s3 import S3Gate


def exercise(binary, root, gate, remote):
    live = root / "live"
    live.mkdir()
    control = root / "operator"
    control.mkdir(mode=0o700)
    repo = root.resolve() / "copies-v3" / uuid.uuid4().hex
    env = fixtures.storage(live, gate.endpoint)
    env.update(KONAE_COPY_SECRET="synthetic-stable-ledger-secret-for-the-lab",
               KONAE_COPY_V3_SECRET="synthetic-first-block-data-secret-for-the-lab")
    with installation.server(binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner)
        _, writer = app.app_account(port, alpha, app.ACCOUNTS[0])
        _, reader = app.app_account(port, beta, app.ACCOUNTS[1])
        file = app.upload_private(port, alpha, writer, "old.txt", b"private upload")
        app.runtime_call(port, alpha, writer, "entries.add", {"key":"a", "fileId":file, "body":"old"})
        expected = assertions.entries(port, writer)
        assert [row["body"] for row in expected] == ["old"]

    kind = "s3-v3" if remote else "directory-v3"
    if remote:
        env["KONAE_COPY_V3_S3"] = repo.name
        repo = "s3://" + env["KONAE_STORAGE_S3_BUCKET"] + "/copies-v3/" + repo.name + "/"
    else:
        env["KONAE_COPY_V3_DIR"] = str(repo)
    # Create a signed point before introducing competing writes.
    with installation.server(binary, dict(env, KONAE_COPY_INTERVAL_SECONDS="3")) as (port, _):
        result = installation.wait(lambda: installation.complete(port), "No signed safety target", 90)
        point = next(target["lastCopyId"] for target in result if target["kind"] == kind)

    env["KONAE_LIVE_RESTORE_DIR"] = str(control)
    with installation.server(binary, env) as (port, proc):
        assert assertions.entries(port, writer) == expected
        app.runtime_call(port, alpha, writer, "entries.add", {"key":"b", "fileId":file, "body":"new"})
        assert len(assertions.entries(port, writer)) == 2

        def restore(source):
            return subprocess.run([binary, "restore", "--live", "--from", str(source),
                                   "--app", "startup_idle_alpha", "--copy", point],
                                  env=env, capture_output=True, timeout=120)

        refused = restore(root / "unconfigured")
        assert refused.returncode and b"configured split" in refused.stderr, refused.stderr
        assert len(assertions.entries(port, writer)) == 2
        gate.arm(lambda path: "/points/" in path, "before")
        with ThreadPoolExecutor(1) as pool:
            racing = pool.submit(restore, repo)
            try:
                assert gate.reached.wait(15), "The safety point did not reach the bucket"
                app.runtime_call(port, alpha, writer, "entries.add",
                                    {"key":"c", "fileId":file, "body":"concurrent"})
            finally:
                gate.open()
            rejected = racing.result()
        assert rejected.returncode and b"changed during the safety copy" in rejected.stderr, rejected.stderr
        assert [row["body"] for row in assertions.entries(port, writer)] == ["old", "new", "concurrent"]

    interval = 5
    with installation.server(binary, dict(env, KONAE_COPY_INTERVAL_SECONDS=str(interval))) as (port, proc):
        def status(target=kind):
            return next(t for t in installation.targets(port) if t["kind"] == target)

        assert len(assertions.entries(port, writer)) == 3
        reads = 0
        gate.arm(lambda path: "/points/" in path, "before")
        with ThreadPoolExecutor(1) as pool:
            request = pool.submit(restore, repo)
            try:
                assert gate.reached.wait(15), "The safety point did not reach the bucket"
                safety = status()
                assert status("points")["inProgress"], safety
                deadline = safety["lastAttemptAt"] / 1000 + interval + .25
                while time.time() < deadline:
                    assert app.runtime_call(port, beta, reader, "entries.mine", {}) == []
                    reads += 1
                    time.sleep(.1)
                waiting = status()
                assert status("points")["inProgress"] and waiting["lastAttemptAt"] == safety["lastAttemptAt"], waiting
            finally:
                gate.open()
            completed = request.result()
        assert completed.returncode == 0, completed.stderr
        receipt = json.loads(completed.stdout)
        assert receipt["restored"] and receipt["installationPoint"] == point
        assert receipt["safetyCopy"] != point
        def scheduled_copy():
            current = status()
            if current["lastAttemptAt"] == safety["lastAttemptAt"] or current["inProgress"]:
                return None
            assert not current["lastError"], current
            assert current["lastVerifiedRestoreCopyId"] == point, current
            assert current["lastAttemptAt"] >= current["lastVerifiedRestoreAt"], current
            assert current["lastCopyId"] != receipt["safetyCopy"], current
            return current

        installation.wait(scheduled_copy, "Scheduled copy did not resume after activation", 30)
        assert proc.poll() is None and reads > 0
        assertions.assert_signed_out(port, alpha, writer)
        _, fresh = app.app_login(port, alpha, app.ACCOUNTS[0])
        assert assertions.entries(port, fresh) == expected
        assert app.app_request(port, alpha, "/_konae/files/" + file, cookie=fresh)[0] == b"private upload"
        assert app.runtime_call(port, beta, reader, "entries.mine", {}) == []
        print(json.dumps({"target": kind, "restored": True, "siblingReads":reads, "restarted":False}))

    with installation.server(binary, env) as (port, _):
        assert assertions.entries(port, fresh) == expected
        assert app.runtime_call(port, beta, reader, "entries.mine", {}) == []


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without Python optimization")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--s3", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir="/tmp") as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        exercise(args.binary.resolve(strict=True), Path(work), gate, args.s3)
