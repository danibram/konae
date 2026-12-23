import base64
import hashlib
import json
import shutil
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from support.installation import request

OWNER_EMAIL = "owner@recovery.test"
OWNER_PASSWORD = "synthetic-owner-password"
ACCOUNTS = ["ana@recovery.test", "bea@recovery.test"]
PASSWORD = "synthetic-app-password"
APP_ID = "recovery_drill"
SETUP_KEY = "synthetic-recovery-setup-key"
RELEASE_MARKER = "recovery-http-r1"
OPEN_SIGNUP = {"mode": "open", "allowlist": []}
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
        "entries.page": {
            "kind": "query", "access": "authenticated", "bindings": [
                {"source": "actor", "field": "id"},
                {"source": "input", "key": "after", "type": "string", "maxLength": 100},
            ],
            "statement": "SELECT idempotency_key, file_id, body FROM entries WHERE owner_id=?1 AND idempotency_key>?2 ORDER BY idempotency_key LIMIT 50",
        },
        "entries.mine": {
            "kind": "query", "access": "authenticated", "bindings": [
                {"source": "actor", "field": "id"},
            ],
            "statement": "SELECT idempotency_key, file_id, body FROM entries WHERE owner_id=?1 ORDER BY idempotency_key LIMIT 50",
        },
    },
}


def call(port, host, name, arguments, cookie=None, owner=False, timing=None):
    route = "/mcp" if owner else "/_konae/mcp"
    headers = {"Host": host}
    if cookie:
        headers["Cookie"] = cookie
    try:
        data, response_headers = request(port, route, {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }, headers)
    except HTTPError as error:
        detail = error.read().decode(errors="replace")
        raise AssertionError(f"HTTP {error.code}: {detail}") from error
    if timing is not None and response_headers.get("Server-Timing"):
        for stage in response_headers["Server-Timing"].split(", "):
            label, duration = stage.split(";dur=")
            timing.setdefault(label, []).append(float(duration) / 1000)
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


def publish(port, cookie, function_writes=False, *, extra_sources=None):
    call(port, "localhost", "project_create", {
        "projectId": APP_ID, "name": "Recovery drill", "slug": "recovery-drill",
    }, cookie, owner=True)
    modules = {"actions": {"on": True}, "auth": {"on": True}, "files": {"on": True}}
    if function_writes:
        modules["functions"] = {"on": True}
    build = published_build(function_writes)
    if extra_sources:
        build["project"]["files"].update(extra_sources)
    payload = json.dumps(dict(build, initialModules=modules, initialSignupPolicy=OPEN_SIGNUP)).encode()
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


def conditional_put(event):
    headers = {name.lower() for name in event["headers"]}
    return event["method"] == "PUT" and bool(headers.intersection({"if-match", "if-none-match"}))


def last_confirmed_pointer(events):
    candidates = [event for event in events if conditional_put(event) and event.get("status", 0) in range(200, 300)]
    assert candidates, "No successful conditional S3 publication was observed."
    return candidates[-1]["path"]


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


def terminate(process):
    if process.poll() is None:
        process.kill()
    process.wait(timeout=10)


@contextmanager
def start_after_takeover(binary, env, root, timeout=90, *, log_path=None):
    root.mkdir(exist_ok=True)
    deadline = time.monotonic() + timeout
    last_log = ""
    while time.monotonic() < deadline:
        port = reserve_port()
        process_env = dict(env, KONAE_DATA_DIR=str(root), KONAE_KERNEL_PORT=str(port))
        log = log_path.open("w+b") if log_path else tempfile.TemporaryFile()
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
