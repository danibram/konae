"""Interrupt combined blob and SQLite publication through the live Kernel."""
import argparse
import ftplib
import io
import json
import os
import re
import shutil
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlsplit

from support import app as smoke
from support import installation
from support.s3 import S3Gate

APP = "modules_drill"
LEGACY = {"username": "drill-intake", "password": "synthetic-intake-password",
          "appId": APP, "sourceId": "camera"}
PAYLOAD = b"verified bytes from a synthetic sender\n"


def publish(port, owner):
    call = smoke.call
    call(port, "localhost", "project_create", {
        "projectId": APP, "name": "Protected modules", "slug": "protected-modules",
    }, owner, owner=True)
    actions = {
        "invoices.issue": {
            "kind": "mutation", "access": "authenticated",
            "bindings": [{"source": "input", "key": "id", "type": "string", "maxLength": 64},
                         {"source": "actor", "field": "id"}],
            "statement": "UPDATE invoices SET issued=1 WHERE id=? AND owner_id=?",
            "guard": "Invoice unavailable.",
            "issue": {"key": "id", "download": "invoices.read", "snapshot": ["id", "total"],
                      "template": '#text(issue.id)\n#text(str(issue.total))',
                      "resources": {}, "typstVersion": "0.14.2"},
        },
        "invoices.read": {
            "kind": "query", "access": "authenticated",
            "bindings": [{"source": "input", "key": "issueKey", "type": "string", "maxLength": 64},
                         {"source": "actor", "field": "id"}],
            "statement": "SELECT id FROM invoices WHERE id=? AND owner_id=? LIMIT 1",
        },
        "photos.accept": {
            "kind": "mutation", "access": "anonymous",
            "bindings": [{"source": "input", "key": "versionId", "type": "string", "maxLength": 100}],
            "statement": "INSERT INTO photos (version_id) VALUES (?)",
        },
    }
    source = {"id": "camera", "version": 1, "replay": "delivery-key-or-current-path-sha256"}
    intake = {"version": 1, "sources": [source],
              "consumers": [{"id": "record", "source": "camera", "action": "photos.accept", "input": {}}]}
    ftps = {"version": 1, "destinations": {"photos": {"kind": "member"}, "meter": {"kind": "device"}}}
    project = {
        "id": APP, "name": "Protected modules", "slug": "protected-modules",
        "manifest": {"version": 1, "visibility": "public"},
        "files": {
            "schema.sql": ("CREATE TABLE IF NOT EXISTS invoices(id TEXT PRIMARY KEY,owner_id TEXT NOT NULL,"
                           "total INTEGER NOT NULL,issued INTEGER NOT NULL DEFAULT 0);"
                           "CREATE TABLE IF NOT EXISTS photos(version_id TEXT NOT NULL);"),
            "actions.json": json.dumps({"version": 1, "actions": actions}),
            "file-intake.json": json.dumps(intake),
            "ftp.json": json.dumps(ftps),
        },
    }
    release = {"project": project, "visibility": "public", "initialSignupPolicy": smoke.OPEN_SIGNUP,
               "initialModules": {name: {"on": True} for name in
                                  ("auth", "actions", "files", "documents", "file-intake")},
               "artifact": {"version": 1, "entrypoint": "index.html",
                            "files": {"index.html": "<!doctype html><main>Protected modules</main>"}}}
    transfer = smoke.upload(port, "localhost", owner, json.dumps(release).encode(), APP)
    try:
        observed = call(port, "localhost", "project_inspect", {"projectId": APP}, owner, owner=True)
        plan = call(port, "localhost", "release_plan", {
            "transferId": transfer, "observedSourcesRevision": observed["sourcesRevision"],
        }, owner, owner=True)
        return call(port, "localhost", "release_apply", {"planId": plan["planId"]}, owner, owner=True)["hostname"]
    finally:
        call(port, "localhost", "transfer_cancel", {"transferId": transfer}, owner, owner=True)


def install_ftps(root):
    openssl = root / "openssl.cnf"
    openssl.write_text("[req]\ndistinguished_name=dn\nprompt=no\nx509_extensions=ext\n"
                       "[dn]\nCN=module-drill\n[ext]\nsubjectAltName=IP:127.0.0.1\n")
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-config", str(openssl), "-out", str(root / "ftps.pem"),
                    "-keyout", str(root / "ftps-key.pem")], check=True, capture_output=True)
    (root / "ftps-key.pem").chmod(0o600)
    settings = root / "ftp.json"
    settings.write_text(json.dumps({"bind": "127.0.0.1:0", "passivePorts": [30000, 30031],
                                    "certificate": "ftps.pem", "privateKey": "ftps-key.pem",
                                    "credentials": [LEGACY]}))
    settings.chmod(0o600)


def ftps_control_port(log):
    listener = re.compile(r"explicit FTPS listener is accepting connections at 127\.0\.0\.1:(\d+),")
    match = installation.wait(lambda: listener.search(log.read_text()), "FTPS listener did not start")
    return int(match.group(1))


def upload(root, port, username, password):
    context = ssl.create_default_context(cafile=str(root / "ftps.pem"))
    with ftplib.FTP_TLS(context=context, timeout=25) as client:
        client.connect("127.0.0.1", port)
        client.login(username, password)
        client.prot_p()
        return client.storbinary("STOR durable.bin", io.BytesIO(PAYLOAD))


def query(root, sql, params=()):
    db = root / "apps" / APP / "data" / "database.sqlite"
    with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as connection:
        return connection.execute(sql, params).fetchall()


def verify_scope(port, host, route, owner, other, expected):
    data, _ = smoke.app_request(port, host, route, cookie=owner)
    assert expected(data), data[:100]
    try:
        smoke.app_request(port, host, route, cookie=other)
    except HTTPError as error:
        assert error.code == 404, error.code
    else:
        raise AssertionError("A second account downloaded a private blob.")


def query_during_download(port, host, member, files, blob, route, expected, headers=None):
    def is_blob(path):
        return urlsplit(path).path.endswith("/" + blob)

    def read_issue():
        return smoke.call(port, host, "actions_invoke", {"name": "invoices.read", "input": {"issueKey": "invoice"}}, member)

    with ThreadPoolExecutor(max_workers=2) as pool:
        for stage, waits in (("before", True), ("halfway", False)):
            files.arm(is_blob, stage, method="GET")
            download = pool.submit(smoke.app_request, port, host, route, cookie=member, extra_headers=headers)
            try:
                assert files.reached.wait(20), f"{route} did not reach S3."
                rows = pool.submit(read_issue)
                if waits:
                    time.sleep(.5)
                    assert not rows.done(), f"{route} could be replaced before its download opened it."
                else:
                    assert rows.result(timeout=5) == [{"id": "invoice"}]
            finally:
                files.open()
            assert rows.result(timeout=20) == [{"id": "invoice"}]
            assert expected(download.result(timeout=20)[0])


def queries_during_downloads(root, port, host, member, files):
    pdf = query(root, "SELECT pdf_blob FROM __konae_documents")[0][0]
    query_during_download(port, host, member, files, pdf, "/_konae/documents/invoice",
                          lambda data: data.startswith(b"%PDF-"))
    contents = os.urandom(200_000)
    photo = smoke.upload_private(port, host, member, "photo.bin", contents)
    query_during_download(port, host, member, files, photo, f"/_konae/files/{photo}",
                          lambda data: data == contents[:10], {"Range": "bytes=0-9"})


def verify_restore(kind, kept, root, port, host, ticket, render_gate, live_bucket, files):
    _, owner = smoke.app_login(port, host, smoke.ACCOUNTS[0])
    _, other = smoke.app_login(port, host, smoke.ACCOUNTS[1])
    app = root / "apps" / APP / "data"
    if kind == "documents":
        assert query(root, "SELECT issued FROM invoices WHERE id='invoice'") == [(1,)]
        states = query(root, "SELECT state,pdf_blob FROM __konae_documents")
        assert len(states) == 1
        if not kept:
            assert states[0][0] != "ready" and states[0][1] is None, states
            render_gate.touch()
        installation.wait(
            lambda: query(root, "SELECT count(*) FROM __konae_documents WHERE state='ready'") == [(1,)],
            "Recovered document did not finish its render.",
        )
        verify_scope(port, host, "/_konae/documents/invoice", owner, other, lambda data: data.startswith(b"%PDF-"))
        if live_bucket:
            queries_during_downloads(root, port, host, owner, files)
    elif kind == "ftps-member":
        files = json.loads((app / "files/index.json").read_text())
        assert len(files) == int(kept), files
        if kept:
            assert files[0]["ownerOnly"] is True
            with sqlite3.connect((app / "secrets.sqlite").as_uri() + "?mode=ro", uri=True) as db:
                assert db.execute("SELECT count(*) FROM __konae_ftps_credentials WHERE kind='member'").fetchone() == (0,)

            receipt = smoke.call(port, host, "ftps_upload_status", {"uploadId": ticket["uploadId"]}, owner)
            assert receipt["status"] == "complete" and receipt["fileId"] == files[0]["id"], receipt
            verify_scope(port, host, f"/_konae/files/{receipt['fileId']}", owner, other, lambda data: data == PAYLOAD)
    else:
        if kind == "ftps-device":
            with sqlite3.connect((app / "secrets.sqlite").as_uri() + "?mode=ro", uri=True) as db:
                assert db.execute(
                    "SELECT generation,reserved_at FROM __konae_ftps_credentials WHERE id=?",
                    [ticket["credentialId"]],
                ).fetchone() == (2, None)
        versions = query(root, "SELECT id FROM __konae_intake_versions WHERE path='durable.bin'")
        assert len(versions) == int(kept), versions
        if kept:
            blob = app / "files" / (versions[0][0] + ".blob")
            assert blob.read_bytes() == PAYLOAD
            if live_bucket:
                stored = subprocess.check_output(["mc", "cat", f"lab/{live_bucket}/{APP}/{versions[0][0]}"])
                assert stored == PAYLOAD
            if kind == "file-intake":
                installation.wait(
                    lambda: query(root, "SELECT version_id FROM photos") == versions,
                    "Recovered Intake job did not write exactly one row.",
                )
                assert query(root, "SELECT count(*) FROM __konae_intake_effects") == [(1,)]
            else:
                assert query(root, "SELECT count(*) FROM __konae_intake_deliveries") == [(1,)]
        else:
            assert query(root, "SELECT count(*) FROM photos") == [(0,)]


def active_files(env, bucket):
    subprocess.run(["mc", "mb", f"lab/{bucket}"], check=True, capture_output=True)
    return dict(env, KONAE_S3_BUCKET=bucket, KONAE_S3_PATH_STYLE="1",
                **{f"KONAE_S3_{key}": env[f"KONAE_TEST_S3_{key}"]
                   for key in ("ENDPOINT", "ACCESS_KEY", "SECRET_KEY")})


def run_case(args, env, root, source, host, owner, kind, phase, typst):
    root.mkdir()
    original = root / "writer"
    shutil.copytree(source, original)
    install_ftps(original)
    bucket = f"module-{kind}-{phase}"
    subprocess.run(["mc", "mb", f"lab/{bucket}"], check=True, capture_output=True)
    base = dict(env, KONAE_TEST_S3_BUCKET=bucket, KONAE_DATA_DIR=str(original))
    if args.s3_files:
        base = active_files(base, f"{bucket}-live")
        subprocess.run([args.binary, "files-migrate", "--to", "s3"], env=base,
                       check=True, capture_output=True, timeout=30)
    recovered = root / "replacement"
    # A replacement can resume a pending PDF. Hold the render until we check its initial state.
    render_gate = root / "allow-render"
    wrapper = root / "typst"
    wrapper.write_text(f"#!{sys.executable}\nimport os, sys, time\nfrom pathlib import Path\n"
                       f"if sys.argv[1] != '--version':\n"
                       f"    while not Path({str(render_gate)!r}).exists(): time.sleep(.05)\n"
                       f"os.execv({str(typst)!r}, [{str(typst)!r}, *sys.argv[1:]])\n")
    wrapper.chmod(0o700)
    ticket = None
    with S3Gate(base["KONAE_TEST_S3_ENDPOINT"]) as gate:
        bootstrap = smoke.durability_settings(base, app_id=APP, bootstrap=True, endpoint=gate.endpoint)
        writer_log = root / "writer.log"
        with installation.server(args.binary, bootstrap, log_path=writer_log) as (port, process):
            _, member = smoke.app_login(port, host, smoke.ACCOUNTS[0])
            if kind == "ftps-member":
                ticket = smoke.call(port, host, "ftps_upload_create", {"destination": "photos"}, member)
            if kind == "ftps-device":
                first = smoke.call(port, "localhost", "ftps_device_create", {
                    "projectId": APP, "destination": "meter", "label": "drill",
                }, owner, owner=True)
                ticket = smoke.call(port, "localhost", "ftps_device_rotate", {
                    "projectId": APP, "credentialId": first["credentialId"],
                }, owner, owner=True)
                assert ticket["password"] != first["password"]
            pointer = smoke.last_confirmed_pointer(gate.observe())
            gate.arm(pointer, phase, after_puts=("/app-cuts/", "/segments/"))
            if kind == "documents":
                def submit():
                    return smoke.call(port, host, "actions_invoke", {
                        "name": "invoices.issue", "input": {"id": "invoice"},
                    }, member)
            else:
                ftp_port = ftps_control_port(writer_log)
                credential = ticket or LEGACY

                def submit():
                    return upload(original, ftp_port, credential["username"], credential["password"])
            with ThreadPoolExecutor(max_workers=1) as pool:
                reply = pool.submit(submit)
                try:
                    deadline = time.monotonic() + 35
                    while not gate.reached.wait(.1):
                        if reply.done():
                            try:
                                outcome = reply.result()
                            except Exception as error:
                                events = [(event["method"], event["path"]) for event in gate.observe()[-20:]]
                                error.add_note(f"{kind} {phase} stopped before the S3 cut. Recent requests {events}")
                                raise
                            assert kind == "documents", ("FTPS acknowledged before S3 confirmation", outcome)
                        assert time.monotonic() < deadline, [(event["method"], event["path"]) for event in gate.observe()[-20:]]
                    if kind != "documents":
                        assert not reply.done(), "FTPS acknowledged while its S3 confirmation was paused."
                    smoke.terminate(process)
                finally:
                    gate.abort()
                try:
                    reply.result(timeout=10)
                except (OSError, EOFError, ftplib.Error, AssertionError):
                    pass
    recovery = smoke.durability_settings(base, app_id=APP)
    if args.s3_files:
        recovery = active_files(recovery, f"{bucket}-replacement")
    if kind == "documents":
        recovery["KONAE_DOCUMENTS_TYPST_BIN"] = str(wrapper)
    with S3Gate(base["KONAE_TEST_S3_ENDPOINT"]) as files:
        if args.s3_files:
            recovery["KONAE_S3_ENDPOINT"] = files.endpoint
        with smoke.start_after_takeover(args.binary, recovery, recovered) as (port, _):
            verify_restore(kind, phase == "after", recovered, port, host, ticket, render_gate,
                           recovery.get("KONAE_S3_BUCKET"), files)
    return {"module": kind, "cut": phase, "recovered": phase == "after", "activeFiles": "s3" if args.s3_files else "disk"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--typst", required=True, type=Path)
    parser.add_argument("--s3-files", action="store_true")
    parser.add_argument("--case", choices=("documents", "file-intake", "ftps-member", "ftps-device"))
    args = parser.parse_args()
    typst = args.typst.resolve(strict=True)
    args.binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="konae-protected-modules-") as directory:
        root = Path(directory)
        source = root / "original"
        env = installation.setting(source)
        env.update({key: value for key, value in os.environ.items()
                    if key.startswith(("KONAE_TEST_S3_", "MC_"))})
        env.update(KONAE_SETUP_KEY=smoke.SETUP_KEY, KONAE_DOCUMENTS_TYPST_BIN=str(typst))
        with installation.server(args.binary, env) as (port, _):
            owner = smoke.owner_cookie(port)
            host = publish(port, owner)
            member, _ = smoke.app_account(port, host, smoke.ACCOUNTS[0])
            smoke.app_account(port, host, smoke.ACCOUNTS[1])
        with sqlite3.connect(source / "apps" / APP / "data" / "database.sqlite") as db:
            db.execute("INSERT INTO invoices(id,owner_id,total) VALUES('invoice',?,17)", [member])
        cases = (args.case,) if args.case else ("documents", "file-intake", "ftps-member", "ftps-device")
        for kind in cases:
            with ThreadPoolExecutor(max_workers=2) as pool:
                checks = [pool.submit(run_case, args, env, root / f"{kind}-{phase}",
                                      source, host, owner, kind, phase, typst) for phase in ("before", "after")]
                for check in checks:
                    print(json.dumps(check.result()), flush=True)


if __name__ == "__main__":
    main()
