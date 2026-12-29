"""Restore apps and a whole installation from the points kept beside the data. Use with-rustfs.py."""
import argparse
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import tempfile
import time
from contextlib import closing
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlsplit

from support import app, assertions, fixtures, installation
from support.fixtures import HOST
from support.s3 import S3Gate

ALPHA, BETA = fixtures.APPS
BETA_HOST = "startup-idle-beta.localhost"
GAMMA, GAMMA_HOST = "startup_idle_gamma", "startup-idle-gamma.localhost"
PRIVATE = b"kept by a restore point"
DELETED = os.urandom(300_000)
RETRIED = os.urandom(100_000)
SWEEP_SECONDS = 3
UNUSED = f"apps/{ALPHA}/data/sources/{'0' * 64}"


def stored(name):
    listed = subprocess.run(["mc", "stat", f"lab/{os.environ['KONAE_TEST_S3_BUCKET']}/{name}"], capture_output=True)
    return listed.returncode == 0


def download(port, host, session, file):
    try:
        return app.app_request(port, host, f"/_konae/files/{file}", cookie=session)[0]
    except HTTPError as error:
        assert error.code == 404, error.code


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


def save_draft(port, owner, name):
    """Save a file that the published app does not have. No app cut follows it."""
    def call(tool, **arguments):
        return app.call(port, fixtures.APP_HOST, tool, {"projectId": ALPHA, **arguments}, owner, owner=True)
    draft = {"format": "delta", "metadata": {
        "name": "Saved draft", "slug": ALPHA.replace("_", "-"), "directories": [],
        "manifest": {"version": 1, "visibility": "public"}, "updatedAt": int(time.time() * 1000)},
        "files": {name: "not published yet"}, "removedPaths": []}
    transfer = app.upload(port, fixtures.APP_HOST, owner, json.dumps(draft).encode(), ALPHA)
    call("project_sources_save", transferId=transfer, expectedRevision=call("project_inspect")["sourcesRevision"])
    app.call(port, fixtures.APP_HOST, "transfer_cancel", {"transferId": transfer}, owner, owner=True)


def import_files(binary, env, accounts, files):
    """Replace the rows and files of the first app, as an import of an edited folder does."""
    with closing(sqlite3.connect(f"{accounts.as_uri()}?mode=ro&immutable=1", uri=True)) as db:
        owner = db.execute("SELECT id FROM app_users ORDER BY id").fetchone()[0]
    with tempfile.TemporaryDirectory() as folder:
        blobs = Path(folder) / "data/files"
        blobs.mkdir(parents=True)
        with closing(sqlite3.connect(blobs.parent / "database.sqlite")) as db:
            db.executescript(app.SCHEMA)
        shutil.copy(accounts, blobs.parent / "identity.sqlite")
        for file, body in files.items():
            (blobs / f"{file}.blob").write_bytes(body)
        (blobs / "index.json").write_text(json.dumps([
            {"id": file, "ownerId": owner, "visibility": "private", "name": "file.txt",
             "type": "text/plain", "size": len(body)} for file, body in files.items()]))
        kernel = binary.with_name(binary.name.replace("konae", "kernel"))
        return subprocess.run([kernel, "import", folder, "--app", ALPHA], env=env, capture_output=True, text=True, timeout=90)


def retried_upload_survives_a_sweep(port, gate, data, session):
    transfer = app.runtime_call(port, HOST, session, "transfer_begin", {
        "name": "retried.bin", "type": "text/plain", "visibility": "private",
        "size": len(RETRIED), "sha256": hashlib.sha256(RETRIED).hexdigest()})
    file = transfer["transferId"]
    subprocess.run(["mc", "pipe", f"lab/{os.environ['KONAE_TEST_S3_BUCKET']}/apps/{ALPHA}/files/{file}"],
                   input=RETRIED, check=True, capture_output=True)
    condemned = data / ".points/condemned" / f"{ALPHA}.json"
    installation.wait(lambda: condemned.exists() and file in condemned.read_text(), "no sweep condemned the first try", 60)
    gate.arm(lambda path: "list-type=2" in path and f"{ALPHA}%2Ffiles" in path, "after", method="GET")
    try:
        assert gate.reached.wait(60), "no sweep listed the uploads again"
        app.app_request(port, HOST, transfer["uploadUrl"], body=RETRIED, cookie=session,
                        method="PUT", content_type="application/octet-stream")
        time.sleep(SWEEP_SECONDS + 1)
    finally:
        gate.open()
    installation.wait(lambda: file not in condemned.read_text(), "the sweep did not end", 60)
    assert download(port, HOST, session, file) == RETRIED, "The sweep removed an upload that a retry published"


def owner_session(port):
    _, headers = installation.request(port, "/_konae/owner/login", {
        "email": app.OWNER_EMAIL, "password": app.OWNER_PASSWORD}, {"Host": fixtures.APP_HOST})
    return headers["Set-Cookie"].split(";")[0]


def scenario(binary, root):
    data = root / "data"
    data.mkdir()
    log = root / "server.log"
    with S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(data, gate.endpoint)
        env.update(KONAE_COPY_SECRET="synthetic secret for restore points", KONAE_COPY_INTERVAL_SECONDS="1",
                   KONAE_STORAGE_SWEEP_SECONDS=str(SWEEP_SECONDS), KONAE_STORAGE_LEASE_SECONDS="15", KONAE_APP_IDLE_SECONDS="2")

        def restore(*args, refuse=False):
            done = subprocess.run([binary, "restore", *args], env=env, capture_output=True, text=True, timeout=90)
            served = log.read_text()[-2000:] if log.exists() else ""
            assert bool(done.returncode) == refuse, "\n".join([*args, done.stdout, done.stderr[-3000:], served])
            return done.stderr if refuse else done.stdout

        with installation.server(binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
            owner = fixtures.create_owner(port)
            fixtures.seed_two_apps(port, owner)
            sessions, files = {}, {}
            for host in (HOST, BETA_HOST):
                sessions[host] = app.app_account(port, host, app.ACCOUNTS[0])[1]
                uploaded = app.upload_private(port, host, sessions[host], "kept.txt", PRIVATE)
                files[host] = uploaded if isinstance(uploaded, str) else uploaded["id"]
                add(port, host, sessions[host], files[host], "first")
            start = len(gate.observe())
            uploaded = app.upload_private(port, HOST, sessions[HOST], "deleted.txt", DELETED)
            deleted = uploaded if isinstance(uploaded, str) else uploaded["id"]
            puts = [(urlsplit(event["path"]).path, len(event["body"]))
                    for event in gate.observe()[start:] if event["method"] == "PUT"]
            assert sum(path.endswith(f"/apps/{ALPHA}/files/{deleted}") for path, _ in puts) == 1, puts
            assert sum(size for _, size in puts) < 1.5 * len(DELETED), f"The upload was stored twice: {puts}"
            subprocess.run(["mc", "pipe", f"lab/{env['KONAE_STORAGE_S3_BUCKET']}/{UNUSED}"],
                           input=b"nothing names this", check=True, capture_output=True)
            save_draft(port, owner, "first-draft.txt")
            first = next_point(port)
            app.runtime_call(port, HOST, sessions[HOST], "files_delete", {"fileId": deleted})
            assert download(port, HOST, sessions[HOST], deleted) is None
            for host in (HOST, BETA_HOST):
                add(port, host, sessions[host], files[host], "second")
            fixtures.seed_apps(port, owner, [GAMMA])
            add(port, GAMMA_HOST, app.app_account(port, GAMMA_HOST, app.ACCOUNTS[0])[1], deleted, "earlier life")
            save_draft(port, owner, "second-draft.txt")
            second = next_point(port)
            installation.wait(lambda: not stored(UNUSED), "the sweep left an object that nothing names", 60)
            retried_upload_survives_a_sweep(port, gate, data, app.app_account(port, HOST, "retry@example.test")[1])
            databases = [data / "apps" / name / "data/database.sqlite" for name in fixtures.APPS]
            installation.wait(lambda: not any(path.exists() for path in databases), "the apps stayed open", 60)

            def quiet_rounds():
                start = len(gate.observe())
                next_point(port)
                return not any("/apps/" in urlsplit(event["path"]).path or "prefix=apps" in event["path"]
                               for event in gate.observe()[start:])
            # The rounds after the last write still save and sweep each app once.
            installation.wait(quiet_rounds, "the rounds keep asking for apps that nobody opens", 40)
            uploaded = app.upload_private(port, HOST, app.app_account(port, HOST, app.ACCOUNTS[1])[1],
                                          "lost.txt", b"lost by the store")
            lost = uploaded if isinstance(uploaded, str) else uploaded["id"]
        subprocess.run(["mc", "rm", f"lab/{env['KONAE_STORAGE_S3_BUCKET']}/apps/{ALPHA}/files/{lost}"],
                       check=True, capture_output=True)

        listed = restore("--list").split()
        assert listed == sorted(listed) and listed[0] <= first < second, listed
        assert "Name the restore point" in restore("--app", ALPHA, refuse=True)
        assert "Name the restore point" in restore(refuse=True)
        assert json.loads(restore("--verify-only", "--copy", first).splitlines()[-1])["deployments"] == 2
        verified = json.loads(restore("--verify-only", "--app", ALPHA, "--copy", first).splitlines()[-1])
        assert verified["verified"] and verified["appPoint"] <= first, verified
        restore("--verify-only", "--app", ALPHA, "--copy", second)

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
            assert download(port, HOST, session, deleted) == DELETED, "The point lost a file that was deleted after it"
            drafts = sorted(path.name for path in (data / "apps" / ALPHA / "app").glob("*-draft.txt"))
            assert drafts == ["first-draft.txt"], drafts
            next_point(port)
            add(port, BETA_HOST, other, files[BETA_HOST], "third")

        out = restore("--copy", second)
        reopened({HOST: ["first", "second"], BETA_HOST: ["first", "second"]})
        restore("--app", BETA, "--copy", re.search(r"Point (\S+) keeps the state", out)[1])
        reopened({BETA_HOST: ["first", "second", "third"]})

        accounts = exported / copy / "apps" / ALPHA / "data/identity.sqlite"
        refused = import_files(binary, env, accounts, {files[HOST]: b"other contents"})
        assert "already stored other contents" in refused.stderr, refused
        imported = import_files(binary, env, accounts, {files[HOST]: PRIVATE, deleted: DELETED})
        assert imported.returncode == 0, imported.stderr[-3000:]
        with installation.server(binary, env) as (port, _):
            owner = owner_session(port)
            payload = json.dumps(fixtures.published(BETA, 1)).encode()
            transfer = app.upload(port, fixtures.APP_HOST, owner, payload, BETA)
            answer = app.call(port, fixtures.APP_HOST, "project_import", {
                "projectId": BETA, "replace": "sources", "transferId": transfer}, owner, owner=True)
            assert answer["imported"], answer

        def empty_disk(name):
            folder = root / name
            folder.mkdir()
            env["KONAE_DATA_DIR"] = str(folder)

        empty_disk("imported")
        with installation.server(binary, env) as (port, _):
            session = app.app_login(port, HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, HOST, session) == []
            assert download(port, HOST, session, files[HOST]) == PRIVATE
            assert download(port, HOST, session, deleted) == DELETED, "The import lost a file that was deleted before it"
            assert BETA.encode() in app.app_request(port, BETA_HOST, "/")[0], "The bucket lost the build of an import"
            next_point(port)

        empty_disk("replacement")
        restore("--copy", first)
        reopened({HOST: ["first"], BETA_HOST: ["first"]})
        with installation.server(binary, env) as (port, _):
            session = app.app_login(port, HOST, app.ACCOUNTS[0])[1]
            assert download(port, HOST, session, deleted) == DELETED, "The restore lost a file that was deleted after the point"
            # The point is older than this app, and its first databases are still in the bucket.
            fixtures.seed_apps(port, owner_session(port), [GAMMA])
            session = app.app_account(port, GAMMA_HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, GAMMA_HOST, session) == []
            add(port, GAMMA_HOST, session, deleted, "later life")
            later = next_point(port)
        restore("--copy", second)
        with installation.server(binary, env) as (port, _):
            session = app.app_login(port, GAMMA_HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, GAMMA_HOST, session) == ["earlier life"]
        restore("--copy", later)
        with installation.server(binary, env) as (port, _):
            session = app.app_login(port, GAMMA_HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, GAMMA_HOST, session) == ["later life"]

        out = restore("--from", str(exported), "--copy", copy)
        reopened({HOST: ["first"], BETA_HOST: ["first"]})
        with installation.server(binary, env) as (port, _):
            owner = owner_session(port)
            gate.arm(lambda path: urlsplit(path).path.endswith(f"/apps/{GAMMA}/data/head"), "unavailable")
            try:
                fixtures.seed_apps(port, owner, [GAMMA])
                refused = False
            except AssertionError:
                refused = True
            gate.open()
            assert refused, "The first release did not need its head"
            fixtures.seed_apps(port, owner, [GAMMA], create=False)
            session = app.app_account(port, GAMMA_HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, GAMMA_HOST, session) == []
        restore("--copy", re.search(r"Point (\S+) keeps the state", out)[1])
        with installation.server(binary, env) as (port, _):
            session = app.app_login(port, GAMMA_HOST, app.ACCOUNTS[0])[1]
            assert bodies(port, GAMMA_HOST, session) == ["later life"], "A restore from a copy lost the state it replaced"
        restore("--copy", first)

        empty_disk("empty")
        reopened({HOST: ["first"], BETA_HOST: ["first"]})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        scenario(args.binary.resolve(strict=True), Path(tmp))
