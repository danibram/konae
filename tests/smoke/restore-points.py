"""Restore apps and a whole installation from the points kept beside the data. Use with-minio.py."""
import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path
from urllib.parse import urlsplit

from support import app, assertions, fixtures, installation
from support.fixtures import HOST
from support.s3 import S3Gate

ALPHA, BETA = fixtures.APPS
BETA_HOST = "startup-idle-beta.localhost"
PRIVATE = b"kept by a restore point"


def bodies(port, host, session):
    return [row["body"] for row in app.runtime_call(port, host, session, "entries.page", {"after": "!"})]


def add(port, host, session, file, key):
    app.runtime_call(port, host, session, "entries.add", {"key": key, "fileId": file, "body": key})


def next_point(port):
    def current():
        target = next(target for target in installation.targets(port) if target["kind"] == "points")
        return None if target["inProgress"] else target["lastCopyId"]
    before = installation.wait(current, "no restore point", 60)
    # The round in progress may have captured its heads before the last write.
    middle = installation.wait(lambda: (lambda now: now if now and now != before else None)(current()), "no second round", 60)
    return installation.wait(lambda: (lambda now: now if now and now != middle else None)(current()), "no third round", 60)


def scenario(binary, root):
    data = root / "data"
    data.mkdir()
    log = root / "server.log"
    with S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(data, gate.endpoint)
        env.update(KONAE_COPY_SECRET="synthetic secret for restore points", KONAE_COPY_INTERVAL_SECONDS="1",
                   KONAE_STORAGE_SWEEP_SECONDS="3", KONAE_STORAGE_LEASE_SECONDS="15", KONAE_APP_IDLE_SECONDS="2")

        def restore(*args, refuse=False):
            done = subprocess.run([binary, "restore", *args], env=env, capture_output=True, text=True, timeout=90)
            served = log.read_text()[-2000:] if log.exists() else ""
            assert bool(done.returncode) == refuse, "\n".join([*args, done.stdout, done.stderr[-3000:], served])
            return done.stderr if refuse else done.stdout

        with installation.server(binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
            fixtures.seed_two_apps(port, fixtures.create_owner(port))
            sessions, files = {}, {}
            for host in (HOST, BETA_HOST):
                sessions[host] = app.app_account(port, host, app.ACCOUNTS[0])[1]
                uploaded = app.upload_private(port, host, sessions[host], "kept.txt", PRIVATE)
                files[host] = uploaded if isinstance(uploaded, str) else uploaded["id"]
                add(port, host, sessions[host], files[host], "first")
            first = next_point(port)
            for host in (HOST, BETA_HOST):
                add(port, host, sessions[host], files[host], "second")
            second = next_point(port)
            databases = [data / "apps" / name / "data/database.sqlite" for name in fixtures.APPS]
            installation.wait(lambda: not any(path.exists() for path in databases), "the apps stayed open", 60)

            def quiet_rounds():
                start = len(gate.observe())
                next_point(port)
                return not any("/apps/" in urlsplit(event["path"]).path or "prefix=apps" in event["path"]
                               for event in gate.observe()[start:])
            # The rounds after the last write still save and sweep each app once.
            installation.wait(quiet_rounds, "the rounds keep asking for apps that nobody opens", 40)

        listed = restore("--list").split()
        assert listed == sorted(listed) and listed[0] <= first < second, listed
        assert "Name the restore point" in restore("--app", ALPHA, refuse=True)
        assert json.loads(restore("--verify-only", "--copy", first).splitlines()[-1])["deployments"] == 2
        verified = json.loads(restore("--verify-only", "--app", ALPHA, "--copy", first).splitlines()[-1])
        assert verified["verified"] and verified["appPoint"] <= first, verified

        exported = root / "exported"
        restore("--export", str(exported), "--copy", first)
        copy = max(path.name for path in exported.iterdir() if (path / "manifest.json").exists())
        assert copy in listed and copy <= first, (copy, first)

        def reopened(expected):
            with installation.server(binary, env, log_path=log) as (port, _):
                for host, rows in expected.items():
                    session = app.app_login(port, host, app.ACCOUNTS[0])[1]
                    assert bodies(port, host, session) == rows, (host, rows)
                    route = f"/_konae/files/{files[host]}"
                    assert app.app_request(port, host, route, cookie=session)[0] == PRIVATE
                    assertions.assert_signed_out(port, host, sessions[host])
                next_point(port)

        out = restore("--app", ALPHA, "--copy", first)
        assert "Restored app" in out, out
        with installation.server(binary, env) as (port, _):
            session = app.app_login(port, HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, HOST, session) == ["first"]
            other = app.app_login(port, BETA_HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, BETA_HOST, other) == ["first", "second"], "Another app changed"
            assert app.app_request(port, HOST, f"/_konae/files/{files[HOST]}", cookie=session)[0] == PRIVATE
            next_point(port)

        restore("--copy", second)
        reopened({HOST: ["first", "second"], BETA_HOST: ["first", "second"]})

        restore("--from", str(exported), "--copy", copy)
        reopened({HOST: ["first"], BETA_HOST: ["first"]})

        empty = root / "empty"
        empty.mkdir()
        env["KONAE_DATA_DIR"] = str(empty)
        reopened({HOST: ["first"], BETA_HOST: ["first"]})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        scenario(args.binary.resolve(strict=True), Path(tmp))
