"""Use with-rustfs.py to check an inline WAL across independent copies, points and sweeps."""
import argparse
import json
import os
import sqlite3
import subprocess
import tempfile
import time
import uuid
from contextlib import closing
from pathlib import Path
from urllib.parse import urlsplit

from support import app, assertions, fixtures, installation
from support.fixtures import HOST
from support.history import cli
from support.s3 import S3Gate

APP = fixtures.APPS[0]
EMAIL = app.ACCOUNTS[0]
PRIVATE = b"kept across a WAL rollover"


def insert(port, session, file, key):
    app.runtime_call(port, HOST, session, "entries.add", {"key": key, "fileId": file, "body": key})


def round_after(port, previous):
    def finished():
        reports = installation.targets(port)
        if reports and all(r["lastCopyId"] and r["lastCopyId"] != previous.get(r["kind"])
                           and not r["inProgress"] for r in reports):
            assert not any(r["lastError"] for r in reports), reports
            return {r["kind"]: r["lastCopyId"] for r in reports}
    return installation.wait(finished, "The next copy round did not complete", 90)


def check(binary, reader, layout1, root, gate):
    live = root / "live"
    live.mkdir()
    env = fixtures.storage(live, gate.endpoint)
    env.update(KONAE_COPY_SECRET="synthetic secret for inline WAL copies", KONAE_APP_IDLE_SECONDS="0")
    prefix = f"/sqlite-wal/v1/{APP}/" if layout1 else f"/apps/{APP}/data/"
    with installation.server(layout1 or reader, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
        fixtures.seed_apps(port, fixtures.create_owner(port), [APP])
        session = app.app_account(port, HOST, EMAIL)[1]
        file = app.upload_private(port, HOST, session, "kept.txt", PRIVATE)
        file = file if isinstance(file, str) else file["id"]
        insert(port, session, file, "before")

    copies = {"directory": root / "classic", "directory-v3": root / "copies-v3" / uuid.uuid4().hex}
    scheduled = dict(env, KONAE_COPY_DIR=str(copies["directory"]), KONAE_COPY_V3_DIR=str(copies["directory-v3"]),
                     KONAE_COPY_INTERVAL_SECONDS="2", KONAE_STORAGE_SWEEP_SECONDS="2")
    with installation.server(reader, scheduled) as (port, _):
        previous = round_after(port, {})

    with installation.server(binary, env) as (port, writer):
        session = app.app_login(port, HOST, EMAIL)[1]
        insert(port, session, file, "claimed")
        start = len(gate.observe())
        insert(port, session, file, "inline")
        puts = [e for e in gate.observe()[start:] if e["method"] == "PUT" and prefix in e["path"]]
        paths = [urlsplit(e["path"]).path for e in puts]
        assert len(puts) == 1 and paths[0].endswith(prefix + "head"), paths
        assert puts[0]["status"] == 200 and "if-match" in {k.lower() for k in puts[0]["headers"]}

        writer.kill()
        writer.wait(timeout=10)

    time.sleep(int(env["KONAE_STORAGE_LEASE_SECONDS"]) + 1)
    with installation.server(binary, scheduled) as (port, _):
        session = app.app_login(port, HOST, EMAIL)[1]
        assert [row["body"] for row in assertions.entries(port, session)] == ["before", "claimed", "inline"]
        if not layout1:
            sources = f"lab/{env['KONAE_STORAGE_S3_BUCKET']}{prefix}sources/"
            unused = "0" * 64
            subprocess.run(["mc", "pipe", sources + unused], input=b"unused", check=True, capture_output=True)
            subprocess.run(["mc", "stat", sources + unused], check=True, capture_output=True)
        start = len(gate.observe())
        insert(port, session, file, "saved")
        saved = round_after(port, round_after(port, previous))
        assert set(saved) == {*copies, "s3" if layout1 else "points"}, saved
        assert any(e["method"] == "PUT" and prefix + "segments/" in e["path"] and e.get("status") == 200
                   for e in gate.observe()[start:]), "The copy did not store the captured tail"
        for i in range(20):
            insert(port, session, file, f"later-{i}")
        assert len(assertions.entries(port, session)) == 24
        later = round_after(port, saved)
        if not layout1:
            def removed():
                time.sleep(.25)
                listing = subprocess.run(["mc", "ls", "--json", sources], check=True, capture_output=True)
                return all(json.loads(line)["key"] != unused for line in listing.stdout.splitlines())
            installation.wait(removed, "Two sweeps should remove the unused object", 60)
            round_after(port, later)

    subprocess.run(["mc", "mb", "lab/konae-restore-drill"], check=True, capture_output=True)
    drill = dict(env, KONAE_STORAGE_S3_BUCKET="konae-restore-drill", KONAE_DATA_DIR=str(root / "drill"))
    start = len(gate.observe())
    for kind, source in copies.items():
        for verifier, capture in [(binary, previous), (reader, saved)]:
            result = cli(verifier, drill, "restore", "--verify-only", "--from", source, "--copy", capture[kind])
            assert json.loads(result.splitlines()[-1])["verified"]
    assert not any(f"/{env['KONAE_STORAGE_S3_BUCKET']}/" in e["path"] for e in gate.observe()[start:])

    if not layout1:
        start = len(gate.observe())
        for capture in (previous, saved):
            for scope in ([], ["--app", APP]):
                result = cli(binary, env, "restore", "--verify-only", "--copy", capture["points"], *scope)
                assert json.loads(result.splitlines()[-1])["verified"]
        events = gate.observe()[start:]
        assert events and all(e["method"] in {"GET", "HEAD"} for e in events), [
            e["path"] for e in events if e["method"] not in {"GET", "HEAD"}]

    for capture, expected in [(previous, ["before"]), (saved, ["before", "claimed", "inline", "saved"])]:
        cold = root / ("old" if capture is previous else "new")
        cold.mkdir()
        target = dict(env, KONAE_DATA_DIR=str(cold))
        if layout1:
            cli(binary, target, "restore", "--from", "s3://konae-test/copies/", "--copy", capture["s3"])
            build = root / "build.json"
            build.write_text(json.dumps(fixtures.published(APP, 0)))

            def rebuilt():
                result = subprocess.run([binary, "rebuild", "--app", APP, "--input", build],
                                        env=target, capture_output=True, text=True, timeout=60)
                assert not result.returncode or "already has a writer" in result.stderr, result.stderr[-2000:]
                return not result.returncode
            installation.wait(rebuilt, "restore lease did not expire", 60)
        else:
            cli(binary, target, "restore", "--copy", capture["points"])
        with installation.server(binary, target) as (port, _):
            session = app.app_login(port, HOST, EMAIL)[1]
            assert app.app_request(port, HOST, f"/_konae/files/{file}", cookie=session)[0] == PRIVATE
            assert [row["body"] for row in assertions.entries(port, session)] == expected
            path = cold / "apps" / APP / "data/database.sqlite"
            with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
                assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
                assert db.execute("SELECT body FROM entries ORDER BY body").fetchall() == [(key,) for key in expected]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--reader", type=Path, help="create old copies and verify new ones with an earlier release")
    parser.add_argument("--layout1", type=Path, help="seed layout 1 with a 0.29.1 binary")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        check(args.binary.resolve(strict=True), (args.reader or args.binary).resolve(strict=True),
              args.layout1 and args.layout1.resolve(strict=True), Path(tmp), gate)
