"""Convert the bucket of an earlier release to layout 2, interrupt it, and retire layout 1."""
import argparse
import base64
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
import uuid
from contextlib import closing, contextmanager
from pathlib import Path
from urllib.error import HTTPError

from support import app, assertions, fixtures, installation
from support.fixtures import APP_HOST, APPS, HOST
from support.s3 import S3Gate

PRIVATE = b"kept by file id"
NAMED = b"kept by name"
KEPT = b"kept after the deletion"
DRAFT, LATER = "unpublished_draft", "created_later"
DRAFT_SECRETS = f"apps/{DRAFT}/data/secrets.sqlite"
# The earlier release deletes the first project for good. The candidate deletes the second one and keeps its data.
FORGOTTEN, DELETED = "deleted_for_good", "deleted_and_kept"
CLIENTS = "mcp-app-clients.json"
LAYOUT_1 = "sqlite-wal/v1/"
LAYOUT_2 = ("apps/", "installation/")


def host(name):
    return f"{name.replace('_', '-')}.localhost"


def bucket(prefix=""):
    listed = subprocess.run(["mc", "ls", "--recursive", "--json", f"lab/konae-test/{prefix}"],
                            check=True, capture_output=True, text=True).stdout
    return {row["key"]: row["etag"] for row in map(json.loads, listed.splitlines())}


def put(key, contents):
    subprocess.run(["mc", "pipe", f"lab/konae-test/{key}"], input=contents, check=True, capture_output=True)


def move(key, to):
    """Keeps the ETag, which `put` would change."""
    subprocess.run(["mc", "mv", f"lab/konae-test/{key}", f"lab/konae-test/{to}"], check=True, capture_output=True)


def remove(*prefixes):
    for prefix in prefixes:
        subprocess.run(["mc", "rm", "--recursive", "--force", f"lab/konae-test/{prefix}"], check=True, capture_output=True)


def under(objects, *prefixes):
    return {key: etag for key, etag in objects.items() if key.startswith(prefixes)}


def layout_1(objects):
    return {key: etag for key, etag in objects.items() if not key.startswith(LAYOUT_2)}


def contents(folder):
    return {path.relative_to(folder).as_posix(): path.read_bytes() for path in folder.rglob("*") if path.is_file()}


def local_state(lab):
    """Writes what an installation keeps only on its volume."""
    backup = str(uuid.uuid4())
    folder = f"apps/{APPS[0]}/.konae/backups/{backup}"
    record = {"id": backup, "key": backup, "label": "Before S3", "createdAt": 1, "sizeBytes": 4, "holds": ["data"]}
    files = {"email-intake.json": b'{"version":1}', "certs/ftps/key.pem": b"private key",
             "deleted/unfinished/data/database.sqlite": b"rows", f"{folder}.json": json.dumps(record).encode(),
             f"{folder}/database.sqlite": b"rows"}
    for name, body in files.items():
        path = lab.old / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)
        path.chmod(0o600)
    for project in (DRAFT, "orphan"):
        (lab.old / "apps" / project / "data").mkdir(parents=True, exist_ok=True)
        shutil.copy(lab.root / "archive/apps" / APPS[0] / "data/secrets.sqlite", lab.old / "apps" / project / "data")
    lab.local = files
    return {"email-intake.json", "certs", "deleted/unfinished", f"{folder}.json", folder, DRAFT_SECRETS}


def check_local_state(lab, volume):
    for name, body in lab.local.items():
        path = lab.root / volume / name
        assert path.read_bytes() == body and path.stat().st_mode & 0o777 == 0o600, name
    assert installation.number(lab.root / volume / DRAFT_SECRETS, "SELECT count(*) FROM sqlite_master")
    assert not (lab.root / volume / ".local-only").exists()


def conversion_record(volume):
    with closing(sqlite3.connect(volume / "konae.sqlite")) as db:
        return json.loads(db.execute("SELECT record FROM installation_layout_conversion").fetchone()[0])


def source_versions(volume):
    with closing(sqlite3.connect(volume / "konae.sqlite")) as db:
        return db.execute("SELECT project,kind,reference FROM source_versions ORDER BY 1,2").fetchall()


class Lab:
    def __init__(self, previous, candidate, root, gate):
        self.previous, self.candidate, self.root, self.gate = previous, candidate, root, gate
        self.old = root / "old"
        self.old.mkdir()
        self.env = fixtures.storage(self.old, gate.endpoint)
        self.env.update(KONAE_COPY_SECRET="synthetic secret for layout conversion")
        self.rows, self.files, self.backups = [], {}, {}
        self.clients = {"version": 1, "clients": [{"clientId": "desktop", "appId": APPS[0], "name": "Desktop",
                                                   "redirectUris": ["http://127.0.0.1:8765/callback"]}]}
        self.daily = time.strftime("%H:%M", time.gmtime(time.time() + 12 * 3600))
        self.owner = self.session = None

    def on(self, disk, **extra):
        (self.root / disk).mkdir(exist_ok=True)
        return dict(self.env, KONAE_DATA_DIR=str(self.root / disk), **extra)

    def bootstrap(self, disk, **extra):
        return self.on(disk, KONAE_STORAGE_BOOTSTRAP="1", **extra)

    def run(self, env, *args, refused=None):
        result = subprocess.run([self.candidate, *map(str, args)], env=env, capture_output=True, text=True, timeout=120)
        output = result.stdout + result.stderr
        if refused:
            assert result.returncode and refused in output, output[-3000:]
        else:
            assert result.returncode == 0, output[-3000:]
        return result.stdout

    def migrate(self, env, *args, refused=None):
        return self.run(env, "storage-migrate", *args, refused=refused)

    @contextmanager
    def hold(self, env, *args, path, stage, method):
        """Runs the command until the bucket holds one of its requests, and kills it at the end."""
        self.gate.arm(path, stage, method=method)
        process = subprocess.Popen([self.candidate, "storage-migrate", *map(str, args)], env=env,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        try:
            installation.wait(lambda: self.gate.reached.is_set() or process.poll() is not None, "no request to interrupt", 90)
            assert process.poll() is None, process.stdout.read().decode()[-3000:]
            yield process
        finally:
            process.kill()
            process.wait()
            self.gate.abort()
        time.sleep(.2)
        self.gate.open()

    def kill(self, env, *args, **request):
        with self.hold(env, *args, **request):
            pass

    def owner_call(self, port, tool, project=APPS[0], **arguments):
        return app.call(port, APP_HOST, tool, {"projectId": project, **arguments}, self.owner, owner=True)

    def backup_call(self, port, operation, **arguments):
        return self.owner_call(port, "database_execute", operation=operation, input=arguments)

    def add(self, port, key):
        app.runtime_call(port, HOST, self.session, "entries.add", {"key": key, "fileId": key, "body": key})
        self.rows.append({"idempotency_key": key, "body": key, "file_id": key})
        self.rows.sort(key=lambda row: row["idempotency_key"])

    def check(self, port, gone=(FORGOTTEN, DELETED)):
        _, self.session = app.app_login(port, HOST, app.ACCOUNTS[0])
        assert assertions.entries(port, self.session) == self.rows
        for file, contents in self.files.items():
            assert app.app_request(port, HOST, f"/_konae/files/{file}", cookie=self.session)[0] == contents
        assertions.assert_page(port)
        assert APPS[1].encode() in app.app_request(port, fixtures.SLEEPER, "/")[0]
        app.app_login(port, fixtures.SLEEPER, app.ACCOUNTS[1])
        _, headers = installation.request(port, "/_konae/owner/login", {
            "email": app.OWNER_EMAIL, "password": app.OWNER_PASSWORD}, {"Host": APP_HOST})
        self.owner = headers["Set-Cookie"].split(";")[0]
        listed = {backup["id"] for backup in self.backup_call(port, "list-backups")}
        assert set(self.backups.values()) <= listed, listed
        draft = self.owner_call(port, "project_inspect", DRAFT)
        assert draft["deployment"] is None and draft["sourcesRevision"] == self.draft_revision, draft
        for name in gone:
            try:
                app.app_request(port, host(name), "/")
            except HTTPError as error:
                assert error.code == 404, error
            else:
                raise AssertionError(f"{name} answers after its deletion")

    def deadline(self, disk):
        """When the Kernel will run the daily mutation of the first app."""
        database = self.root / disk / "konae.sqlite"
        sql = f"SELECT next_schedule_ms FROM installation_app_catalog WHERE app_id='{APPS[0]}'"
        return installation.wait(lambda: installation.number(database, sql), "the schedule has no deadline", 70)

    def check_schedule(self, port, disk):
        assert self.deadline(disk) == self.next_run
        runs = "SELECT count(*) FROM entries WHERE owner_id='schedule'"
        app.app_request(port, HOST, "/")
        assert installation.number(self.root / disk / "apps" / APPS[0] / "data/database.sqlite", runs) == 0

    def copied(self, port, after=None):
        def newest():
            target, = installation.targets(port)
            done = target["lastCopyId"] if not target["inProgress"] else None
            return done if done and done != after else None
        return installation.wait(newest, "no copy", 60)


def daily_release(lab):
    release = fixtures.published(APPS[0], 0)
    release["project"]["name"] = "Imported"
    actions = json.loads(release["project"]["files"]["actions.json"])
    actions["actions"]["day.record"] = {
        "kind": "mutation", "access": "authenticated", "bindings": [], "schedule": {"daily": lab.daily},
        "statement": "INSERT INTO entries VALUES (hex(randomblob(8)), 'schedule', '', '')"}
    release["project"]["files"]["actions.json"] = json.dumps(actions)
    return release


def upload_release(lab, port):
    return app.upload(port, APP_HOST, lab.owner, json.dumps(daily_release(lab)).encode(), APPS[0])


def import_rows(lab, port):
    """Replaces the rows with a copy of themselves, which backs them up first."""
    image = lab.root / "rows.sqlite"
    live = lab.old / "apps" / APPS[0] / "data/database.sqlite"
    with closing(sqlite3.connect(f"{live.as_uri()}?mode=ro", uri=True)) as rows, closing(sqlite3.connect(image)) as copy:
        rows.backup(copy)
    contents = image.read_bytes()
    content = {"name": "database", "size": len(contents), "sha256": hashlib.sha256(contents).hexdigest()}
    transfer = lab.owner_call(port, "transfer_begin", size=content["size"], sha256=content["sha256"], component="database")
    for offset in range(0, len(contents), transfer["chunkBytes"]):
        app.call(port, APP_HOST, "transfer_write", {
            "transferId": transfer["transferId"], "offset": offset,
            "data": base64.b64encode(contents[offset:offset + transfer["chunkBytes"]]).decode()}, lab.owner, owner=True)
    app.call(port, APP_HOST, "transfer_complete", {"transferId": transfer["transferId"]}, lab.owner, owner=True)
    package = {"manifest": {"format": "konae-package", "version": 1, "visibility": "public", "projectId": APPS[0],
                            "deploymentId": APPS[0], "contents": [content]},
               "components": {"database": transfer["transferId"]}}
    return lab.owner_call(port, "project_import", replace="data", package=package)["backup"]["id"]


def save_newer_draft(lab, port):
    """The second app then has a draft that differs from its release."""
    name = APPS[1]
    release = fixtures.published(name, 1)["project"]
    draft = {**release, "directories": [], "files": {**release["files"], "notes.txt": "not published"},
             "updatedAt": int(time.time() * 1000)}
    transfer = app.upload(port, APP_HOST, lab.owner, json.dumps(draft).encode(), name)
    lab.owner_call(port, "project_sources_save", name, transferId=transfer,
                   expectedRevision=lab.owner_call(port, "project_inspect", name)["sourcesRevision"])


def seed(lab):
    with installation.server(lab.previous, dict(lab.env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
        lab.owner = fixtures.create_owner(port)
        fixtures.seed_apps(port, lab.owner, (*APPS, FORGOTTEN, DELETED))
        lab.session = app.app_account(port, HOST, app.ACCOUNTS[0])[1]
        app.app_account(port, fixtures.SLEEPER, app.ACCOUNTS[1])
        for name, contents in (("kept.txt", PRIVATE), ("named.txt", NAMED)):
            lab.files[app.upload_private(port, HOST, lab.session, name, contents)] = contents
        for name in (FORGOTTEN, DELETED):
            session = app.app_account(port, host(name), app.ACCOUNTS[0])[1]
            lab.deleted_file = app.upload_private(port, host(name), session, "kept.txt", KEPT)
            lab.deleted_named = app.upload_private(port, host(name), session, "named.txt", NAMED)
            app.runtime_call(port, host(name), session, "entries.add", {"key": name, "fileId": lab.deleted_file, "body": name})

        lab.add(port, "a before the imports")
        transfer = upload_release(lab, port)
        lab.backups["sources"] = lab.owner_call(port, "project_import", replace="sources", transferId=transfer)["backup"]["id"]
        lab.backups["data"] = import_rows(lab, port)
        lab.before_import = list(lab.rows)
        lab.add(port, "b after the imports")

        draft = {"id": DRAFT, "name": "Draft", "slug": "draft", "manifest": {"version": 1, "visibility": "private"},
                 "directories": [], "files": {"notes.txt": "only a draft"}, "updatedAt": int(time.time() * 1000)}
        lab.owner_call(port, "project_create", DRAFT, name="Draft", slug="draft")
        transfer = app.upload(port, APP_HOST, lab.owner, json.dumps(draft).encode(), DRAFT)
        lab.owner_call(port, "project_sources_save", DRAFT, transferId=transfer, expectedRevision=0)
        lab.draft_revision = lab.owner_call(port, "project_inspect", DRAFT)["sourcesRevision"]
        lab.owner_call(port, "project_delete", FORGOTTEN, name="Idle startup fixture 3")
    with installation.server(lab.previous, dict(lab.env, KONAE_COPY_INTERVAL_SECONDS="2")) as (port, _):
        lab.check(port, gone=[FORGOTTEN])
        point = lab.copied(port)
        save_newer_draft(lab, port)
        lab.next_run = lab.deadline("old")
        assert lab.next_run > time.time() * 1000
    lab.named = name_uploads(lab)
    with installation.server(lab.candidate, lab.env) as (port, _):
        lab.deleted_backup = lab.owner_call(
            port, "database_execute", DELETED, operation="create-backup", input={"label": "kept"})["id"]
        lab.owner_call(port, "project_delete", DELETED, name="Idle startup fixture 4")
        lab.check(port)
    (lab.old / CLIENTS).write_text(json.dumps(lab.clients))
    lab.run(lab.env, "storage-config-save")
    lab.copy = point, list(lab.rows)


def name_uploads(lab):
    """`files-place apply` refuses installation storage, so a bucket has named
    uploads there only when they were activated before its databases moved to S3."""
    entry = {"folder": "invoices/2026", "name": "first.txt"}
    files = {APPS[0]: next(file for file, body in lab.files.items() if body == NAMED), DELETED: lab.deleted_named}
    catalog = {"version": 1, "deployments": {}}
    for project, file in files.items():
        catalog["deployments"][project] = [{"id": file, **entry}]
        document = json.dumps(catalog).encode()
        digest = hashlib.sha256(document).hexdigest()
        put(f".konae/files/layouts/{digest}.json", document)
        lab.run(dict(lab.env, KONAE_S3_FILE_LAYOUT=digest), "files-place", "stage", project)
        put(".konae/files/active-layout", digest.encode())
    return {f"{project}/{entry['folder']}/{entry['name']}" for project in files}


def convert(lab):
    source = bucket()
    assert not under(source, *LAYOUT_2)
    assert under(source, f"{LAYOUT_1}{FORGOTTEN}/") and under(source, f"{LAYOUT_1}{DELETED}/")
    lab.kill(lab.on("old"), "stage-s3", lab.root / "killed", path=lambda path: "/app-data/" in path, stage="before", method="GET")
    assert bucket() == source
    lab.run(lab.on("killed"), refused="restore is incomplete")
    lab.migrate(lab.on("old"), "stage-s3", lab.root / "killed", refused="empty")
    staged = json.loads(lab.migrate(lab.on("old"), "stage-s3", lab.root / "stage"))
    assert (staged["openedApps"], staged["deletedApps"]) == (2, 1), staged
    assert bucket() == source
    shutil.copytree(lab.root / "stage", lab.root / "archive")
    lab.run(lab.on("stage"), refused="restore is incomplete")
    lab.migrate(lab.bootstrap("old"), "to-s3", refused="stage-s3 destination")

    for key in (f"/apps/{APPS[0]}/files/", f"/apps/{DELETED}/data/head", "/installation/app-data/", f"/apps/{APPS[1]}/data/head"):
        lab.kill(lab.bootstrap("stage"), "to-s3", path=lambda path: key in path, stage="after", method="PUT")
        left = bucket()
        assert "installation/head" not in left and under(left, *LAYOUT_2), key
        assert layout_1(left) == source
    lab.migrate(lab.bootstrap("stage"), "to-s3", refused="Put back the copy you made after stage-s3")

    with installation.server(lab.previous, lab.on("old")) as (port, _):
        lab.check(port)
        lab.add(port, "c after a failed conversion")
    lab.migrate(lab.bootstrap("archive"), "to-s3", refused="wrote to its bucket after stage-s3")
    source = layout_1(bucket())
    head = f"{LAYOUT_1}{DELETED}/head"
    move(head, "aside")
    assert json.loads(lab.migrate(lab.on("old"), "stage-s3", lab.root / "partial"))["skippedProjects"] == [DELETED]
    # `retire` deletes the databases in this list and must keep those of a skipped project.
    assert set(conversion_record(lab.root / "partial")["deleted"].values()) == {FORGOTTEN}
    move("aside", head)
    # Another `to-s3` takes the bucket while this one writes its last object.
    with lab.hold(lab.bootstrap("partial"), "to-s3", path=lambda path: "/installation/head" in path,
                  stage="before", method="PUT") as process:
        put("installation/conversion", b"another attempt")
        lab.gate.open()
        output = process.communicate(timeout=60)[0].decode()
    assert process.returncode and "Another to-s3 took over this bucket" in output, output[-3000:]
    assert "installation/head" not in bucket()
    names = local_state(lab)
    lab.migrate(lab.on("old"), "stage-s3", lab.root / "again")
    lab.kill(lab.bootstrap("again"), "to-s3", path=lambda path: "/installation/head" in path, stage="after", method="PUT")
    lab.migrate(lab.bootstrap("again"), "to-s3")
    check_local_state(lab, "again")
    # This volume has the builds of the apps that it serves.
    restore_earlier_copy(lab, "again", waiting=[DELETED])

    # Going back to the old volume and converting again starts without layout 2.
    remove(*LAYOUT_2)
    staged = json.loads(lab.migrate(lab.on("old"), "stage-s3", lab.root / "final"))
    assert set(staged["localOnly"]) == names and staged["skippedProjects"] == [], staged
    assert staged["leftBehind"] == ["apps/orphan/data/secrets.sqlite"], staged
    # With this lease, another disk can start and write only if `to-s3` gives it up.
    lab.migrate(lab.bootstrap("final", KONAE_STORAGE_LEASE_SECONDS="300"), "to-s3")
    versions = source_versions(lab.root / "final")
    assert versions == source_versions(lab.old) and len({reference for *_, reference in versions}) == 4, versions
    converted = bucket()
    changed = {key for key, _ in layout_1(converted).items() ^ source.items()}
    assert not changed and "installation/conversion" not in converted, sorted(changed)[:20]
    uploads = {APPS[0]: set(lab.files), DELETED: {lab.deleted_file, lab.deleted_named}}
    for project, files in uploads.items():
        folder = f"apps/{project}/files/"
        assert under(converted, folder).keys() == {folder + file for file in files}, under(converted, folder)
    assert not under(converted, f"apps/{FORGOTTEN}/")
    copies = "".join(key for key in under(converted, "apps/") if "/app-data/" in key)
    assert not [body for body in (PRIVATE, KEPT, NAMED) if hashlib.sha256(body).hexdigest() in copies], "stored twice"
    lab.run(lab.on("old"), refused="Start Konae on the converted volume or on an empty one")
    lab.migrate(lab.on("old"), "stage-s3", lab.root / "stage", refused="first delete installation/ and apps/")
    lab.migrate(lab.on("final"), "retire", refused="no restore point yet")
    return source


def use(lab):
    # This disk has only the bucket, and no other server has opened it since `to-s3` ended.
    with installation.server(lab.candidate, lab.on("fresh")) as (port, _):
        assertions.assert_signed_out(port, HOST, lab.session)
        lab.check(port)
        lab.add(port, "c on a fresh disk")

    # The sweep visits both apps of the converted bucket before anything below reads it back.
    unused = {f"apps/{name}/files/{uuid.uuid4()}" for name in (APPS[0], DELETED)}
    for key in unused:
        put(key, b"nothing names this")
    often = {"KONAE_COPY_INTERVAL_SECONDS": "2", "KONAE_STORAGE_SWEEP_SECONDS": "3"}
    with installation.server(lab.candidate, lab.on("final", **often)) as (port, _):
        first = lab.copied(port)
        points = {key for key in bucket() if "/points/" in key}
        assert points == {f"apps/{name}/data/points/{first}" for name in (*APPS, DRAFT)} | {f"installation/points/{first}"}
        assertions.assert_signed_out(port, HOST, lab.session)
        lab.check(port)
        lab.check_schedule(port, "final")
        point = lab.copied(port, after=lab.copied(port))
        lab.add(port, "c after the point")
        installation.wait(lambda: not unused & bucket().keys(), "the sweep left an upload that nothing names", 90)
    check_local_state(lab, "final")
    lab.run(lab.on("restored"), "restore", "--copy", point)
    lab.rows = [row for row in lab.rows if row["body"] != "c after the point"]
    with installation.server(lab.candidate, lab.on("restored")) as (port, _):
        assertions.assert_signed_out(port, HOST, lab.session)
        lab.check(port)

    # The point holds every file of the owner backups that layout 1 had.
    lab.run(lab.on("empty"), "restore", "--export", lab.root / "exported", "--copy", point)
    for backup in lab.backups.values():
        folder = Path("apps") / APPS[0] / ".konae/backups" / backup
        converted, original = (contents(lab.root / volume / folder) for volume in (f"exported/{point}", "archive"))
        assert original and converted == original, (sorted(converted), sorted(original))
    with installation.server(lab.candidate, lab.on("empty", **often)) as (port, _):
        lab.check(port)
        lab.check_schedule(port, "empty")
        lab.add(port, "d on layout 2")
        fixtures.seed_apps(port, lab.owner, (LATER,))
        lab.backup_call(port, "restore-backup", backupId=lab.backups["data"])
        lab.rows = list(lab.before_import)
        _, lab.session = app.app_login(port, HOST, app.ACCOUNTS[0])
        assert assertions.entries(port, lab.session) == lab.rows
        # A data import does not name the stored build, and this disk has no other copy of it.
        revision = lab.owner_call(port, "project_inspect")["sourcesRevision"]
        plan = app.call(port, APP_HOST, "release_plan", {
            "transferId": upload_release(lab, port), "observedSourcesRevision": revision}, lab.owner, owner=True)
        app.call(port, APP_HOST, "release_apply", {"planId": plan["planId"]}, lab.owner, owner=True)
        lab.check(port)
        lab.add(port, "e after the restored backup")
        lab.copied(port, after=lab.copied(port))


def check_deleted_project(lab):
    """The interrupted `retire` left what it read back from layout 2."""
    scratch, = (lab.root / "empty").glob(".layout-check-*")
    folder = scratch / ".deleted-projects/apps" / DELETED
    data = folder / "data"
    with closing(sqlite3.connect(data / "database.sqlite")) as db:
        assert db.execute("SELECT body FROM entries").fetchall() == [(DELETED,)]
    for file, body in ((lab.deleted_file, KEPT), (lab.deleted_named, NAMED)):
        assert (data / f"files/{file}.blob").read_bytes() == body
    assert installation.number(data / "identity.sqlite", "SELECT count(*) FROM app_users") == 1
    assert list((folder / ".konae/backups" / lab.deleted_backup).iterdir())
    assert not (scratch / "apps" / DELETED).exists()
    assert list((scratch / ".saved-sources" / DELETED).iterdir())


def retire(lab, source):
    old = {key for key in source if key.startswith(LAYOUT_1)}
    uploads = {f"{APPS[0]}/{file}" for file in lab.files} | {
        f"{DELETED}/{file}" for file in (lab.deleted_file, lab.deleted_named)} | lab.named
    assert uploads <= set(source), uploads - set(source)
    put("operator/notes.txt", b"not Konae")
    put(f"{LAYOUT_1}nobody/head", b"unknown")
    before = bucket()
    lab.migrate(lab.on("old"), "retire", refused="layout 2")
    report = json.loads(lab.migrate(lab.on("empty"), "retire"))
    assert before == bucket()
    assert report["delete"]["databases"]["objects"] == len(old), report
    assert report["delete"]["uploads"]["objects"] == len(uploads), report
    assert report["deletedApps"] == [FORGOTTEN], report
    assert report["unknown"] == [{"id": "nobody", "objects": 1, "bytes": 7}], report
    kept = {"apps", "installation", "copies", ".konae", "operator", "sqlite-wal"}
    assert set(report["kept"]) == kept, report["kept"]
    lab.migrate(lab.on("empty"), "retire", "--confirm", "0" * 64, refused="not the one with that digest")
    assert before == bucket()

    for key in ("/head", "/app-data/"):
        digest = json.loads(lab.migrate(lab.on("empty"), "retire"))["digest"]
        lab.kill(lab.on("empty"), "retire", "--confirm", digest, path=lambda path: key in path, stage="after", method="DELETE")
        partial = bucket()
        assert old & partial.keys() and old - partial.keys()
        assert before.keys() - partial.keys() <= old | uploads
    check_deleted_project(lab)
    lab.migrate(lab.on("empty"), "retire", "--confirm", report["digest"], refused="not the one with that digest")
    resumed = json.loads(lab.migrate(lab.on("empty"), "retire"))
    lab.migrate(lab.on("empty"), "retire", "--confirm", resumed["digest"])
    left = bucket()
    assert before.keys() - left.keys() == old | uploads and left.items() <= before.items()
    assert {key.split("/")[0] for key in left} == kept
    assert json.loads(lab.migrate(lab.on("empty"), "retire"))["delete"]["databases"]["objects"] == 0


def restore_earlier_copy(lab, name, waiting=(*APPS, DELETED)):
    """The copies of layout 1 outlive it. This one is older than the configuration in use.
    It has no builds, so the apps in `waiting` do not open until the operator rebuilds them."""
    disk, current = lab.on(name), lab.rows
    point, lab.rows = lab.copy
    restored = lab.run(disk, "restore", "--from", "s3://konae-test/copies/", "--copy", point)
    assert "keeps the state it had before." in restored, restored
    build = lab.root / "build.json"
    for project, release in ((APPS[0], daily_release(lab)), (APPS[1], fixtures.published(APPS[1], 1)),
                             (DELETED, fixtures.published(DELETED, 3))):
        build.write_text(json.dumps(release))
        lab.run(disk, "rebuild", "--app", project, "--input", build,
                refused=None if project in waiting else "not waiting for its published build")
    with installation.server(lab.candidate, disk) as (port, _):
        lab.check(port, gone=[FORGOTTEN])
        assert DELETED.encode() in app.app_request(port, host(DELETED), "/")[0]
        assert json.loads((lab.root / name / CLIENTS).read_text()) == lab.clients
        lab.backup_call(port, "restore-backup", backupId=lab.backups["data"])
        _, session = app.app_login(port, HOST, app.ACCOUNTS[0])
        assert assertions.entries(port, session) == lab.before_import
    lab.migrate(disk, "retire", refused="wait for its first restore point of every app")
    lab.rows = current


def scenario(previous, candidate, root, gate):
    lab = Lab(previous, candidate, root, gate)
    started = time.monotonic()

    def done(step):
        print(f"{step} {time.monotonic() - started:.0f}s", flush=True)

    seed(lab)
    done("seeded layout 1")
    source = convert(lab)
    done("converted")
    use(lab)
    done("used layout 2")
    retire(lab, source)
    done("retired layout 1")
    with installation.server(candidate, lab.on("after")) as (port, _):
        lab.check(port)
        assert json.loads((root / "after" / CLIENTS).read_text()) == lab.clients
        assert LATER.encode() in app.app_request(port, host(LATER), "/")[0]
    restore_earlier_copy(lab, "after-retire")
    done("restored a copy made before the conversion")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        scenario(args.previous.resolve(strict=True), args.candidate.resolve(strict=True), Path(tmp), gate)
