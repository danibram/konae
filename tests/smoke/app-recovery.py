"""Publish a synthetic app over HTTP and check its account, row and file rules."""
import argparse
import base64
import hashlib
import json
import os
from functools import partial
from pathlib import Path
import runpy
import signal
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor, TimeoutError as FutureTimeout
from contextlib import closing, contextmanager
from urllib.error import HTTPError
from urllib.parse import unquote, urlsplit
from urllib.request import Request, urlopen

cut = runpy.run_path(str(Path(__file__).with_name("common-cut.py")))
server, request = cut["server"], cut["request"]
S3Gate = runpy.run_path(str(Path(__file__).with_name("s3-gate.py")))["S3Gate"]
OWNER_EMAIL = "owner@recovery.test"
OWNER_PASSWORD = "synthetic-owner-password"
ACCOUNTS = ["ana@recovery.test", "bea@recovery.test"]
PASSWORD = "synthetic-app-password"
APP_ID = "recovery_drill"
SETUP_KEY = "synthetic-recovery-setup-key"
RELEASE_MARKER = "recovery-http-r1"
SEED_ATTACHMENT = b"synthetic private attachment for recovery"
ACTIVE_ATTACHMENT = b"private attachment uploaded after S3 enrollment"

SCHEMA = """CREATE TABLE IF NOT EXISTS entries (
    idempotency_key TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    body TEXT NOT NULL
);"""

ACTION_DOCUMENT = {
    "version": 1,
    "actions": {
        "entries.add": {
            "kind": "mutation", "access": "authenticated", "bindings": [
                {"source": "input", "key": "key", "type": "string", "maxLength": 100},
                {"source": "actor", "field": "id"},
                {"source": "input", "key": "fileId", "type": "string", "maxLength": 100},
                {"source": "input", "key": "body", "type": "string", "maxLength": 200},
            ],
            "statement": "INSERT INTO entries VALUES (?1, ?2, ?3, ?4) ON CONFLICT(idempotency_key) DO NOTHING",
        },
        "entries.mine": {
            "kind": "query", "access": "authenticated", "bindings": [
                {"source": "actor", "field": "id"},
            ],
            "statement": "SELECT idempotency_key, file_id, body FROM entries WHERE owner_id=?1 ORDER BY idempotency_key LIMIT 50",
        },
    },
}


def call(port, host, name, arguments, cookie=None, owner=False):
    route = "/mcp" if owner else "/_konae/mcp"
    headers = {"Host": host}
    if cookie:
        headers["Cookie"] = cookie
    try:
        data, _ = request(port, route, {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }, headers)
    except HTTPError as error:
        detail = error.read().decode(errors="replace")
        raise AssertionError(f"HTTP {error.code}: {detail}") from error
    if "error" in data:
        raise AssertionError(data["error"])
    result = data["result"]
    if result.get("isError"):
        raise AssertionError(result.get("content"))
    return result["structuredContent"]["result"]


def upload(port, host, cookie, payload, project_id=None):
    params = {"size": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}
    if project_id:
        params["projectId"] = project_id
    begun = call(port, host, "transfer_begin", params, cookie, owner=bool(project_id))
    transfer_id = begun["transferId"]
    if begun.get("directUpload"):
        req = Request(f"http://127.0.0.1:{port}{begun['uploadUrl']}", data=payload,
                      method="PUT", headers={"Host": host, "Cookie": cookie,
                                               "Content-Type": "application/octet-stream"})
        with urlopen(req, timeout=30):
            pass
    else:
        chunk_size = begun["chunkBytes"]
        for offset in range(0, len(payload), chunk_size):
            block = payload[offset:offset + chunk_size]
            call(port, host, "transfer_write", {
                "transferId": transfer_id, "offset": offset,
                "data": base64.b64encode(block).decode("ascii"),
            }, cookie, owner=bool(project_id))
        call(port, host, "transfer_complete", {"transferId": transfer_id}, cookie,
             owner=bool(project_id))
    return transfer_id


def owner_cookie(port):
    data, headers = request(port, "/_konae/owner/signup", {
        "email": OWNER_EMAIL, "password": OWNER_PASSWORD, "setupKey": SETUP_KEY,
    })
    assert data.get("ok") is True or "result" in data, data
    return headers["Set-Cookie"].split(";")[0]


def published_build(function_writes):
    page = f"<!doctype html><main>{RELEASE_MARKER}</main>"
    project = {
        "id": APP_ID, "name": "Recovery drill", "slug": "recovery-drill",
        "manifest": {"version": 1, "visibility": "public"},
        "files": {"index.html": page, "schema.sql": SCHEMA, "actions.json": json.dumps(ACTION_DOCUMENT)},
    }
    artifact = {"version": 1, "entrypoint": "index.html", "files": {"index.html": page}}
    build = {"project": project, "visibility": "public", "artifact": artifact}
    if function_writes:
        entry = "functions/add.js"
        read_entry = "functions/read.js"
        bundle = (
            'export async function handle(request, context) {'
            ' const input = await request.json();'
            ' await context.actions.call("entries.add", input);'
            ' return new Response(null, { status: 204 });'
            ' }'
        )
        read_bundle = (
            'export async function handle(_request, context) {'
            ' const rows = await context.actions.call("entries.mine", {});'
            ' return Response.json(rows);'
            ' }'
        )
        manifest = {"version": 1, "functions": {
            "add": {"entry": entry, "mount": "/api/entries", "methods": ["POST"],
                    "access": "authenticated", "actions": ["entries.add"]},
            "read": {"entry": read_entry, "mount": "/api/read-entries", "methods": ["GET"],
                     "access": "authenticated", "actions": ["entries.mine"]},
        }}
        project["files"].update({"functions.json": json.dumps(manifest), entry: bundle,
                                 read_entry: read_bundle})
        build["serverArtifact"] = {"version": 1, "abi": "konae-functions/1",
                                   "manifest": manifest, "bundles": {"add": bundle, "read": read_bundle}}
    return build


def publish(port, cookie, function_writes=False):
    call(port, "localhost", "project_create", {
        "projectId": APP_ID, "name": "Recovery drill", "slug": "recovery-drill",
    }, cookie, owner=True)
    modules = {"actions": {"on": True}, "auth": {"on": True}, "files": {"on": True}}
    if function_writes:
        modules["functions"] = {"on": True}
    payload = json.dumps(dict(published_build(function_writes), initialModules=modules)).encode()
    transfer = upload(port, "localhost", cookie, payload, APP_ID)
    try:
        observed = call(port, "localhost", "project_inspect", {"projectId": APP_ID}, cookie, owner=True)
        plan = call(port, "localhost", "release_plan", {
            "transferId": transfer, "observedSourcesRevision": observed["sourcesRevision"],
        }, cookie, owner=True)
        receipt = call(port, "localhost", "release_apply", {"planId": plan["planId"]}, cookie, owner=True)
        inspected = call(port, "localhost", "project_inspect", {"projectId": APP_ID}, cookie, owner=True)
        assert inspected["deployment"] is not None
        assert inspected["sourcesRevision"] >= observed["sourcesRevision"]
        return receipt["hostname"], inspected
    finally:
        call(port, "localhost", "transfer_cancel", {"transferId": transfer}, cookie, owner=True)


def app_request(port, host, route, body=None, cookie=None, method=None,
                content_type="application/json", extra_headers=None):
    headers = {"Host": host, "Sec-Fetch-Site": "same-origin", **(extra_headers or {})}
    if cookie:
        headers["Cookie"] = cookie
    data = body if isinstance(body, bytes) else (json.dumps(body).encode() if body is not None else None)
    if data is not None:
        headers["Content-Type"] = content_type
    req = Request(f"http://127.0.0.1:{port}{route}", data=data, headers=headers, method=method)
    with urlopen(req, timeout=30) as response:
        return response.read(), response.headers


def app_account(port, host, email):
    data, headers = app_request(port, host, "/_konae/auth/signup", {
        "email": email, "password": PASSWORD,
    })
    user_id = json.loads(data)["result"]["user"]["userId"]
    return user_id, headers["Set-Cookie"].split(";")[0]


def app_login(port, host, email):
    data, headers = app_request(port, host, "/_konae/auth/login", {
        "email": email, "password": PASSWORD,
    })
    user_id = json.loads(data)["result"]["user"]["userId"]
    return user_id, headers["Set-Cookie"].split(";")[0]


def runtime_call(port, host, cookie, name, arguments):
    if name.startswith("entries."):
        return call(port, host, "actions_invoke", {"name": name, "input": arguments}, cookie)
    return call(port, host, name, arguments, cookie)


def add_entry(port, host, cookie, arguments, *, function_writes, replay=False):
    if not function_writes:
        return runtime_call(port, host, cookie, "entries.add", arguments)
    try:
        app_request(port, host, "/api/entries", arguments, cookie,
                    extra_headers={"Idempotency-Key": arguments["key"]})
    except HTTPError as error:
        if not replay or error.code != 409:
            raise
        detail = json.load(error)
        assert detail.get("code") == "idempotency_replay", detail
    else:
        assert not replay, "A Function replay ran again after its receipt was committed."


def read_entries(port, host, cookie, *, function_reads):
    if not function_reads:
        return runtime_call(port, host, cookie, "entries.mine", {})
    body, _ = app_request(port, host, "/api/read-entries", cookie=cookie)
    return json.loads(body)


def upload_private(port, host, cookie, name, contents):
    transfer = upload(port, host, cookie, contents)
    file = runtime_call(port, host, cookie, "files_upload", {
        "transferId": transfer, "name": name, "type": "text/plain",
        "visibility": "private",
    })
    return file["id"]


def upload_private_from_browser(port, host, cookie, other_cookie, name, contents):
    transfer = runtime_call(port, host, cookie, "transfer_begin", {
        "name": name, "type": "text/plain", "visibility": "private",
        "size": len(contents), "sha256": hashlib.sha256(contents).hexdigest(),
    })
    url = transfer["uploadUrl"]
    assert url == "/_konae/transfers/" + transfer["transferId"], transfer

    def put(session, body):
        raw, _ = app_request(port, host, url, body=body, cookie=session,
                             method="PUT", content_type="application/octet-stream")
        return json.loads(raw)["result"]

    for session, payload in ((other_cookie, contents), (cookie, b"x" * len(contents))):
        try:
            put(session, payload)
        except HTTPError as error:
            assert error.code in (400, 404), error.code
        else:
            raise AssertionError("The upload accepted the wrong actor or bytes.")

    file = put(cookie, contents)
    assert put(cookie, contents) == file, "Retry did not return the same file."
    return file["id"]


def check_app_state(port, host, files, expected_keys):
    _, first_cookie = app_login(port, host, ACCOUNTS[0])
    _, second_cookie = app_login(port, host, ACCOUNTS[1])
    rows = runtime_call(port, host, first_cookie, "entries.mine", {})
    second_rows = runtime_call(port, host, second_cookie, "entries.mine", {})
    assert {row["idempotency_key"] for row in rows} == set(expected_keys), rows
    assert second_rows == [], second_rows
    for file_id, contents in files:
        own_file, _ = app_request(port, host, f"/_konae/files/{file_id}", cookie=first_cookie)
        assert own_file == contents
        try:
            app_request(port, host, f"/_konae/files/{file_id}", cookie=second_cookie)
        except HTTPError as error:
            assert error.code == 404, error.code
        else:
            raise AssertionError("A different app account read a private file.")
    page, _ = app_request(port, host, "/")
    assert RELEASE_MARKER.encode() in page, "The published app revision did not recover."
    return first_cookie, second_cookie


def conditional_put(event):
    headers = {name.lower() for name in event["headers"]}
    return event["method"] == "PUT" and bool(headers.intersection({"if-match", "if-none-match"}))


def last_confirmed_pointer(events):
    candidates = [event for event in events if conditional_put(event) and event.get("status", 0) in range(200, 300)]
    assert candidates, "No successful conditional S3 publication was observed."
    return candidates[-1]["path"]


def verify_read_checks(gate, pointer, read, expected):
    start = len(gate.observe())
    assert read() == expected
    calls = [event["path"] for event in gate.observe()[start:] if event["method"] == "GET"]
    assert len(calls) == 1 and urlsplit(calls[0]).path == urlsplit(pointer).path, calls
    head_get = calls[0]

    start = len(gate.observe())
    gate.arm(head_get, "after", method="GET")
    with ThreadPoolExecutor(max_workers=2) as executor:
        first = executor.submit(read)
        try:
            assert gate.reached.wait(10), "MinIO did not observe the first read proof."
            late = executor.submit(read)
            try:
                late.result(timeout=0.25)
                raise AssertionError("A later read used a head GET already in flight.")
            except FutureTimeout:
                pass
        finally:
            gate.open()
        assert first.result(timeout=10) == expected
        assert late.result(timeout=10) == expected
    calls = [event["path"] for event in gate.observe()[start:] if event["method"] == "GET"]
    assert calls == [head_get] * 2, calls
    return head_get


def durability_settings(env, app_id=APP_ID, bootstrap=False, endpoint=None):
    values = dict(env)
    values.update(
        KONAE_DURABILITY_APP_ID=app_id,
        KONAE_DURABILITY_SECRET="synthetic-app-recovery-key-with-32-bytes-minimum",
        KONAE_DURABILITY_S3_BUCKET=env["KONAE_TEST_S3_BUCKET"],
        KONAE_DURABILITY_S3_ENDPOINT=endpoint or env["KONAE_TEST_S3_ENDPOINT"],
        KONAE_DURABILITY_S3_ACCESS_KEY=env["KONAE_TEST_S3_ACCESS_KEY"],
        KONAE_DURABILITY_S3_SECRET_KEY=env["KONAE_TEST_S3_SECRET_KEY"],
        KONAE_DURABILITY_S3_PATH_STYLE="1",
    )
    if bootstrap:
        values["KONAE_DURABILITY_BOOTSTRAP"] = "1"
    else:
        values.pop("KONAE_DURABILITY_BOOTSTRAP", None)
    return values


def delete_lab_object(env, key):
    mc = shutil.which("mc")
    assert mc, "MinIO client is missing from PATH."
    endpoint = urlsplit(env["KONAE_TEST_S3_ENDPOINT"])
    alias = urlsplit(env["MC_HOST_lab"])
    assert (endpoint.scheme, endpoint.hostname, endpoint.port) == (
        alias.scheme, alias.hostname, alias.port
    ) and endpoint.hostname == "127.0.0.1" and env["KONAE_TEST_S3_BUCKET"] == "konae-test", (
        "Dependency removal needs the disposable loopback MinIO bucket."
    )
    removal = subprocess.run([mc, "rm", "lab/konae-test/" + key],
                             capture_output=True, timeout=30)
    assert removal.returncode == 0, removal.stderr.decode(errors="replace")


def reserve_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def assert_reason(log, expected, context):
    log.flush()
    log.seek(0)
    detail = log.read().decode(errors="replace")
    lower = detail.lower()
    assert any(word.lower() in lower for word in expected), (
        f"{context} refused traffic without an expected recovery reason. "
        f"Expected one of {expected}; log tail: {detail[-1200:]}"
    )


def assert_app_refuses(binary, env, root, host, expected_reason, *, wait_for_lease=False):
    deadline = time.monotonic() + 90
    while True:
        port = reserve_port()
        process_env = dict(env, KONAE_DATA_DIR=str(root), KONAE_KERNEL_PORT=str(port))
        with tempfile.TemporaryFile() as log:
            process = subprocess.Popen([str(binary)], env=process_env, stdout=log, stderr=log)
            try:
                for _ in range(150):
                    if process.poll() is not None:
                        log.seek(0)
                        detail = log.read().decode(errors="replace")
                        if wait_for_lease and "already has a writer" in detail:
                            assert time.monotonic() < deadline, detail
                            time.sleep(0.25)
                            break
                        assert_reason(log, expected_reason, "App recovery")
                        return
                    try:
                        app_request(port, host, "/")
                        raise AssertionError("An app with unavailable recovery state served HTTP 200.")
                    except HTTPError as error:
                        assert error.code >= 400, error.code
                        assert_reason(log, expected_reason, "App recovery")
                        return
                    except OSError:
                        time.sleep(0.1)
                else:
                    raise AssertionError("The Kernel did not refuse app traffic with unavailable recovery state.")
            finally:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=10)


def terminate(process):
    if process.poll() is None:
        process.kill()
    process.wait(timeout=10)


@contextmanager
def start_after_takeover(binary, env, root, timeout=90):
    root.mkdir(exist_ok=True)
    deadline = time.monotonic() + timeout
    last_log = ""
    while time.monotonic() < deadline:
        port = reserve_port()
        process_env = dict(env, KONAE_DATA_DIR=str(root), KONAE_KERNEL_PORT=str(port))
        log = tempfile.TemporaryFile()
        process = subprocess.Popen([str(binary)], env=process_env, stdout=log, stderr=log)
        attempt_end = time.monotonic() + 15
        ready = False
        while time.monotonic() < attempt_end:
            if process.poll() is not None:
                break
            try:
                with urlopen(f"http://127.0.0.1:{port}/_konae/health", timeout=0.5) as response:
                    ready = response.status == 200
                if ready:
                    break
            except OSError:
                time.sleep(0.1)
        if ready:
            try:
                yield port, process
            finally:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=10)
                log.close()
            return

        if process.poll() is None:
            process.kill()
            process.wait(timeout=10)
        log.seek(0)
        last_log = log.read().decode(errors="replace")
        log.close()
        if not any(term in last_log.lower() for term in ("lease", "epoch", "already has a writer", "precondition failed", "412")):
            raise AssertionError(f"Takeover failed for a reason other than the old lease: {last_log[-1200:]}")
        time.sleep(0.25)
    raise AssertionError(f"The old lease did not expire in {timeout}s. Last startup error: {last_log[-1200:]}")


@contextmanager
def restore_published_app(binary, env, root, host, rebuild_input):
    app = root / "apps" / APP_ID
    pending = app / ".konae" / "rebuild-pending.json"
    with start_after_takeover(binary, env, root) as (port, _):
        assert pending.is_file(), "Fresh recovery did not mark the published build as missing."
        assert not (app / "dist").exists() and not (app / "server").exists()
        try:
            app_request(port, host, "/")
        except HTTPError as error:
            assert error.code == 404, error.code
        else:
            raise AssertionError("The recovered app served a page before rebuilding.")

    def rebuild():
        result = subprocess.run([str(binary), "rebuild", "--app", APP_ID, "--input", str(rebuild_input)],
                                env=dict(env, KONAE_DATA_DIR=str(root)), capture_output=True,
                                text=True, timeout=30)
        if result.returncode == 0:
            assert json.loads(result.stdout)["rebuilt"] is True
            return True
        assert "Durable database already has a writer." in result.stderr, result.stderr
        return False

    cut["wait"](rebuild, "The old writer lease did not expire before rebuilding.", 90)
    with start_after_takeover(binary, env, root) as (port, process):
        assert not pending.exists(), "Restart lost the rebuilt publication."
        yield port, process


def expect_fenced(label, operation):
    try:
        operation()
    except Exception as error:
        detail = str(error)
        if isinstance(error, HTTPError):
            detail += " " + error.read().decode(errors="replace")
        detail = detail.lower()
        http_error = error if isinstance(error, HTTPError) else error.__cause__
        reasons = ("lease", "epoch", "fencing", "durable state")
        if isinstance(http_error, HTTPError) and http_error.code == 503:
            reasons += (f"app {APP_ID} cannot verify database {APP_ID}.",
                        f"app {APP_ID} has no confirmed available s3 database.")
        assert any(reason in detail for reason in reasons), (
            f"{label} failed without a fencing reason: {detail}"
        )
        return
    raise AssertionError(f"The paused old writer accepted a {label} after takeover.")


def check_protected_admission(port, host, owner):
    try:
        app_account(port, host, "blocked@example.test")
    except HTTPError as error:
        detail = error.read().decode(errors="replace")
        assert error.code == 409 and "publish the matching app cut" in detail, detail
    else:
        raise AssertionError("The protected app accepted a new account outside the app cut.")

    if owner is None:
        return
    scope = {"projectId": APP_ID}
    before = call(port, "localhost", "secrets_list", scope, owner, owner=True)
    try:
        call(port, "localhost", "secret_set", {
            **scope, "name": "blocked-secret", "value": "synthetic-secret-for-admission",
        }, owner, owner=True)
    except AssertionError as error:
        assert "publish the matching app cut" in str(error), error
    else:
        raise AssertionError("The owner changed a signing secret outside the app cut.")
    after = call(port, "localhost", "secrets_list", scope, owner, owner=True)
    assert before == after, after


def check_installation_copy(port, copy_root):
    def copy_has_confirmed_row():
        report, = cut["targets"](port)
        if report["lastError"] == "the snapshot failed: The copy exceeded its staging pause.":
            # A scheduled cut can spend its pause budget while the fixture writes files.
            # The next cut must still include the confirmed row.
            return False
        assert not report["lastError"], report["lastError"]
        if report["inProgress"] or not report["lastCopyId"]:
            return False
        copy = copy_root / report["lastCopyId"]
        database = copy / "apps" / APP_ID / "data" / "database.sqlite"
        return database.is_file() and cut["number"](
            database, "SELECT COUNT(*) FROM entries WHERE idempotency_key='confirmed-before-cut'",
        ) == 1

    cut["wait"](copy_has_confirmed_row, "Installation copy did not include the confirmed app row")


def recovery_drill(binary, env, lab_root, source_root, host, file_id, published_revision,
                   function_writes, owner):
    if "KONAE_TEST_S3_ENDPOINT" not in env:
        raise AssertionError("The recovery drill needs tests/smoke/with-minio.py.")
    gate = S3Gate(env["KONAE_TEST_S3_ENDPOINT"]).start()
    write = partial(add_entry, function_writes=function_writes)
    read = partial(read_entries, function_reads=function_writes)
    durable = durability_settings(env, endpoint=gate.endpoint)
    lab_root.mkdir()
    rebuild_input = lab_root / "published-build.json"
    rebuild_input.write_text(json.dumps(published_build(function_writes)))
    initial = dict(durable, KONAE_DATA_DIR=str(source_root), KONAE_DURABILITY_BOOTSTRAP="1")
    files = [(file_id, SEED_ATTACHMENT)]
    with tempfile.TemporaryDirectory(prefix="konae-protected-copy-") as copy_root, server(
        binary, dict(initial, KONAE_COPY_DIR=copy_root, KONAE_COPY_INTERVAL_SECONDS="2"),
    ) as (port, first_process):
        check_protected_admission(port, host, owner if binary.name == "konae" else None)
        first_cookie, second_cookie = check_app_state(port, host, files, {"entry-once"})
        upload_start = len(gate.observe())
        active_file = upload_private_from_browser(
            port, host, first_cookie, second_cookie, "active.txt", ACTIVE_ATTACHMENT,
        )
        seed_digest = hashlib.sha256(SEED_ATTACHMENT).hexdigest()
        upload_events = gate.observe()[upload_start:]
        assert not any(
            urlsplit(event["path"]).path.endswith(f"/app-data/{seed_digest}")
            for event in upload_events
        ), "A new upload transferred a file already in the confirmed recovery point."
        if env.get("KONAE_S3_BUCKET"):
            local_files = source_root / "apps" / APP_ID / "data" / "files"
            assert not (local_files / f"{active_file}.blob").exists()
            assert not list(local_files.glob(f".{active_file}.blob.upload-*"))
        files.append((active_file, ACTIVE_ATTACHMENT))
        discarded = upload_private(port, host, first_cookie, "discarded.txt", b"discarded before recovery")
        deleted = runtime_call(port, host, first_cookie, "files_delete", {"fileId": discarded})
        assert deleted["deleted"] is True, deleted
        initial_event = len(gate.observe())
        confirmed_entry = {
            "key": "confirmed-before-cut", "fileId": active_file, "body": "confirmed before crash",
        }
        write(port, host, first_cookie, confirmed_entry)
        confirmed = ["entry-once", "confirmed-before-cut"]
        write_events = gate.observe()[initial_event:]
        pointer = last_confirmed_pointer(write_events)
        if function_writes:
            head = urlsplit(pointer).path
            head_reads = [event for event in write_events
                          if event["method"] == "GET" and urlsplit(event["path"]).path == head]
            assert len(head_reads) == 3, [
                (event["method"], event["path"]) for event in write_events
            ]
            replay_start = len(gate.observe())
            write(port, host, first_cookie, confirmed_entry, replay=True)
            replay_objects = [(event["method"], urlsplit(event["path"]).path)
                              for event in gate.observe()[replay_start:]]
            assert replay_objects.count(("GET", head)) == 1, replay_objects
            assert not any("/segments/" in path for _, path in replay_objects), replay_objects
        check_installation_copy(port, Path(copy_root))
        expected_rows = runtime_call(port, host, first_cookie, "entries.mine", {})
        head_get = verify_read_checks(gate, pointer, lambda: read(port, host, first_cookie), expected_rows)

        before_start = len(gate.observe())
        gate.arm(pointer, "before", require_other_put=True)
        failure = []

        def blocked_action():
            try:
                write(port, host, first_cookie, {
                    "key": "not-confirmed-before-pointer", "fileId": file_id, "body": "must not publish",
                })
            except Exception as error:
                failure.append(error)
            else:
                failure.append(AssertionError("A write answered before the S3 pointer CAS."))

        thread = threading.Thread(target=blocked_action, daemon=True)
        thread.start()
        assert gate.reached.wait(30), "The next conditional pointer PUT did not reach the S3 gate."
        observed = gate.observe()[before_start:]
        assert any(event["method"] == "PUT" and event["path"] != pointer
                   and event.get("status", 0) in range(200, 300) for event in observed), observed
        database = source_root / "apps" / APP_ID / "data" / "database.sqlite"
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
            assert conn.execute("SELECT body FROM entries WHERE idempotency_key=?",
                                ("not-confirmed-before-pointer",)).fetchone() == ("must not publish",)
        with ThreadPoolExecutor(max_workers=1) as executor:
            pending = executor.submit(read, port, host, first_cookie)
            try:
                pending.result(timeout=0.25)
                raise AssertionError("A read exposed rows while their CAS was held.")
            except FutureTimeout:
                pass
            finally:
                terminate(first_process)
                gate.abort()
            try:
                pending.result(timeout=10)
            except OSError:
                pass
            else:
                raise AssertionError("The interrupted read returned rows.")
        thread.join(timeout=10)
        assert not thread.is_alive(), "The interrupted HTTP request did not finish."
        assert failure and not isinstance(failure[0], AssertionError), failure
        gate.open()

    if env.get("KONAE_S3_BUCKET"):
        for indexed_id, _ in files:
            delete_lab_object(env, f"files/{APP_ID}/{indexed_id}")
    recovered_root = lab_root / "recovered-before-pointer"
    with restore_published_app(binary, durable, recovered_root, host, rebuild_input) as (port, replacement):
        cookie, _ = check_app_state(port, host, files, set(confirmed))
        try:
            app_request(port, host, f"/_konae/files/{discarded}", cookie=cookie)
        except HTTPError as error:
            assert error.code == 404, error.code
        else:
            raise AssertionError("Recovery brought a deleted file back.")
        rows = read(port, host, cookie)
        assert "not-confirmed-before-pointer" not in {row["idempotency_key"] for row in rows}
        confirmed_file = next(row["file_id"] for row in rows
                              if row["idempotency_key"] == "confirmed-before-cut")
        assert confirmed_file == active_file, rows
        assert_app_refuses(binary, dict(durable), source_root, host,
                           ("lease", "epoch", "already has a writer"))
        assert_app_refuses(binary, dict(env), source_root, host,
                           ("s3-enrolled", "durability configuration"))

        gate.arm(pointer, "after", require_other_put=True)
        lost_response = []

        def published_without_response():
            try:
                write(port, host, cookie, {
                    "key": "published-response-lost", "fileId": file_id, "body": "retry is idempotent",
                })
            except Exception as error:
                lost_response.append(error)
            else:
                lost_response.append(AssertionError("The test did not cut the HTTP response."))

        thread = threading.Thread(target=published_without_response, daemon=True)
        thread.start()
        assert gate.reached.wait(30), "MinIO did not confirm the conditional pointer PUT."
        terminate(replacement)
        gate.abort()
        thread.join(timeout=10)
        assert not thread.is_alive(), "The lost HTTP response did not finish."
        assert lost_response and not isinstance(lost_response[0], AssertionError), lost_response
        gate.open()
    final_root = lab_root / "recovered-after-pointer"
    final_start = len(gate.observe())
    with restore_published_app(binary, durable, final_root, host, rebuild_input) as (port, final_process):
        old_cookie, _ = check_app_state(port, host, files, set(confirmed) | {"published-response-lost"})
        write(port, host, old_cookie, {
            "key": "published-response-lost", "fileId": file_id, "body": "retry is idempotent",
        }, replay=True)
        rows = runtime_call(port, host, old_cookie, "entries.mine", {})
        assert sum(row["idempotency_key"] == "published-response-lost" for row in rows) == 1
        os.kill(final_process.pid, signal.SIGSTOP)
        try:
            takeover_root = lab_root / "paused-writer-takeover"
            with restore_published_app(binary, durable, takeover_root, host, rebuild_input) as (takeover_port, _takeover):
                takeover_cookie, _ = check_app_state(
                    takeover_port, host, files, set(confirmed) | {"published-response-lost"}
                )
                write(takeover_port, host, takeover_cookie, {
                    "key": "takeover-writer", "fileId": file_id, "body": "new lease owner",
                })
                os.kill(final_process.pid, signal.SIGCONT)
                time.sleep(0.3)
                assert final_process.poll() is None, "The resumed old writer exited before fencing checks."
                expect_fenced("read", lambda: read(port, host, old_cookie))
                expect_fenced("write", lambda: write(port, host, old_cookie, {
                    "key": "stale-writer-write", "fileId": file_id, "body": "must be refused",
                }))
                rows = runtime_call(takeover_port, host, takeover_cookie, "entries.mine", {})
                keys = {row["idempotency_key"] for row in rows}
                assert "stale-writer-write" not in keys, rows
                assert "takeover-writer" in keys, rows
                start = len(gate.observe())
                gate.arm(head_get, "unavailable", method="GET")
                try:
                    expect_fenced("read during S3 failure",
                                  lambda: read(takeover_port, host, takeover_cookie))
                finally:
                    gate.open()
                assert any(event.get("status") == 503 and event["method"] == "GET"
                           and event["path"] == head_get for event in gate.observe()[start:])
                expect_fenced("read after S3 recovered",
                              lambda: read(takeover_port, host, takeover_cookie))
                fetched = [event for event in gate.observe()[final_start:]
                           if event["method"] == "GET" and event.get("status", 0) in range(200, 300)]
        finally:
            if final_process.poll() is None:
                os.kill(final_process.pid, signal.SIGCONT)
                terminate(final_process)

    dependency_gets = [event for event in fetched
                       if urlsplit(event["path"]).path != urlsplit(pointer).path]
    assert dependency_gets, "Recovery did not fetch an immutable S3 dependency."
    missing_path = dependency_gets[-1]["path"]

    parsed = urlsplit(missing_path)
    prefix = "/" + env["KONAE_TEST_S3_BUCKET"] + "/"
    assert parsed.path.startswith(prefix), missing_path
    missing_key = unquote(parsed.path[len(prefix):])
    delete_lab_object(env, missing_key)
    missing_start = len(gate.observe())
    assert_app_refuses(binary, durable, lab_root / "missing-reference", host,
                       ("nosuchkey", "not found", "missing", "manifest", "segment", "snapshot",
                        "dependency", "checksum"), wait_for_lease=True)
    assert any(event["method"] == "GET" and event.get("status") == 404
               and urlsplit(event["path"]).path == parsed.path
               for event in gate.observe()[missing_start:]), "Recovery did not check the deleted dependency."

    unavailable = reserve_port()
    unavailable_env = durability_settings(env, endpoint=f"http://127.0.0.1:{unavailable}")
    assert_app_refuses(binary, unavailable_env, lab_root / "s3-unavailable", host,
                       ("connection refused", "failed to connect", "connect error", "timed out",
                        "dispatch failure", "request timeout", "service unavailable"))
    gate.close()
    print(json.dumps({
        "phase": "app-recovery", "confirmed": len(confirmed),
        "writePath": "function" if function_writes else "action",
        "publishedRevision": published_revision, "publishedMarker": RELEASE_MARKER,
        "publishedBuildRebuilt": True,
        "unconfirmedBeforePointerExcluded": True, "commitAfterPointerRecovered": True,
        "retryIdempotent": True, "privateFileBytesAndPermissionsRecovered": True,
        "confirmedRowInInstallationCopy": True, "outsideCutWritesRefused": True,
        "fileStore": "s3" if env.get("KONAE_S3_BUCKET") else "local",
        "staleDiskRefused": True, "pausedWriterReadFenced": True,
        "pausedWriterWriteFenced": True, "missingReferenceRefused": True,
        "readPath": "function" if function_writes else "action",
        "oneHeadGetPerRead": True, "lateReadRevalidated": True, "pendingWalReadBlocked": True,
        "runningReaderClosedAfterS3Failure": True,
        "s3UnavailableRefused": True,
    }), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path,
                        help="Kernel binary to run for the app")
    parser.add_argument("--publisher", type=Path,
                        help="Konae binary used to publish the synthetic app")
    parser.add_argument("--recovery", action="store_true",
                        help="Run the app-level S3 crash and replacement drill")
    parser.add_argument("--s3-files", action="store_true",
                        help="Delete live S3 file objects after the crash and recover them from the cut")
    parser.add_argument("--functions-runner", type=Path,
                        help="Write through a Function with a local runner")
    parser.add_argument("--functions-preparer", type=Path,
                        help="Use a Wasm runner with this local component preparer")
    parser.add_argument("--starling-tools", type=Path,
                        help="Directory containing the Wasm preparation tools")
    args = parser.parse_args()
    if args.functions_preparer and not args.functions_runner:
        parser.error("--functions-preparer requires --functions-runner")
    with tempfile.TemporaryDirectory(prefix="konae-app-recovery-") as root:
        env = cut["setting"](Path(root))
        env.update(KONAE_SETUP_KEY=SETUP_KEY, KONAE_COPY_INTERVAL_SECONDS="3600")
        env.update({key: value for key, value in os.environ.items()
                    if key.startswith(("KONAE_TEST_S3_", "MC_"))})
        if args.s3_files:
            if not args.recovery or "KONAE_TEST_S3_ENDPOINT" not in env:
                parser.error("--s3-files requires --recovery under with-minio.py")
            env.update({f"KONAE_S3_{key}": env[f"KONAE_TEST_S3_{key}"]
                        for key in ("BUCKET", "ENDPOINT", "ACCESS_KEY", "SECRET_KEY")})
            env["KONAE_S3_PATH_STYLE"] = "1"
        function_writes = args.functions_runner is not None
        write = partial(add_entry, function_writes=function_writes)
        if args.functions_runner:
            env.update(KONAE_FUNCTIONS_RUNNER=str(args.functions_runner.resolve(strict=True)),
                       KONAE_FUNCTIONS_RUNNER_KIND="wasm" if args.functions_preparer else "deno",
                       KONAE_FUNCTIONS_DEVELOPMENT="1", KONAE_FUNCTIONS_TIMEOUT_MS="10000")
        if args.functions_preparer:
            cache = Path(root) / "wasm-cache"
            cache.mkdir(mode=0o700)
            env["PATH"] = os.environ["PATH"]
            env["KONAE_FUNCTIONS_PREPARER"] = str(args.functions_preparer.resolve(strict=True))
            env["KONAE_FUNCTIONS_WASM_CACHE"] = str(cache)
        if args.starling_tools:
            env["KONAE_STARLING_TOOLS"] = str(args.starling_tools.resolve(strict=True))
        publisher = args.publisher or args.binary.with_name("konae")
        with server(publisher, env) as (port, _process):
            owner = owner_cookie(port)
            host, inspected = publish(port, owner, function_writes)
            _, first_cookie = app_account(port, host, ACCOUNTS[0])
            _, second_cookie = app_account(port, host, ACCOUNTS[1])
            file_id = upload_private(port, host, first_cookie, "private.txt", SEED_ATTACHMENT)
            write(port, host, first_cookie, {
                "key": "entry-once", "fileId": file_id, "body": "owned by Ana",
            })
            write(port, host, first_cookie, {
                "key": "entry-once", "fileId": file_id, "body": "owned by Ana",
            }, replay=True)
            first_rows = runtime_call(port, host, first_cookie, "entries.mine", {})
            second_rows = runtime_call(port, host, second_cookie, "entries.mine", {})
            assert len(first_rows) == 1 and first_rows[0]["file_id"] == file_id, first_rows
            assert second_rows == [], second_rows
            if function_writes:
                assert read_entries(port, host, first_cookie, function_reads=True) == first_rows
                assert read_entries(port, host, second_cookie, function_reads=True) == []
            body, _ = app_request(port, host, f"/_konae/files/{file_id}", cookie=first_cookie)
            assert body == SEED_ATTACHMENT
            try:
                app_request(port, host, f"/_konae/files/{file_id}", cookie=second_cookie)
            except HTTPError as error:
                assert error.code == 404, error.code
            else:
                raise AssertionError("A different app account read a private file.")
            page, _ = app_request(port, host, "/")
            assert RELEASE_MARKER.encode() in page
            print(json.dumps({
                "phase": "http-prevalidation", "appId": APP_ID,
                "writePath": "function" if function_writes else "action",
                "publishedRevision": inspected["revision"],
                "accounts": len(ACCOUNTS), "idempotentRows": len(first_rows),
                "secondAccountRows": len(second_rows), "privateReadDenied": True,
                "publishedCodeServed": True,
            }), flush=True)
        if args.recovery:
            recovery_drill(args.binary, env, Path(root) / "lab", Path(root), host, file_id,
                           inspected["revision"], function_writes, owner)


if __name__ == "__main__":
    main()
