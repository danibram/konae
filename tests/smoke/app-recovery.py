"""Publish a synthetic app over HTTP and check its account, row and file rules."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import socket
import subprocess
import tempfile
import threading
import time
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
    data, _ = request(port, route, {
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    }, headers)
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


def publish(port, cookie):
    call(port, "localhost", "project_create", {
        "projectId": APP_ID, "name": "Recovery drill", "slug": "recovery-drill",
    }, cookie, owner=True)
    project = {
        "id": APP_ID, "name": "Recovery drill", "slug": "recovery-drill",
        "manifest": {"version": 1, "visibility": "public"},
        "files": {"schema.sql": SCHEMA, "actions.json": json.dumps(ACTION_DOCUMENT)},
    }
    payload = json.dumps({
        "project": project, "visibility": "public",
        "initialModules": {"actions": {"on": True}, "auth": {"on": True}, "files": {"on": True}},
        "artifact": {"version": 1, "entrypoint": "index.html",
                     "files": {"index.html": f"<!doctype html><main>{RELEASE_MARKER}</main>"}},
    }).encode()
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


def app_request(port, host, route, body=None, cookie=None, method=None, content_type="application/json"):
    headers = {"Host": host, "Sec-Fetch-Site": "same-origin"}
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


def check_app_state(port, host, file_id, expected_keys):
    _, first_cookie = app_login(port, host, ACCOUNTS[0])
    _, second_cookie = app_login(port, host, ACCOUNTS[1])
    rows = runtime_call(port, host, first_cookie, "entries.mine", {})
    second_rows = runtime_call(port, host, second_cookie, "entries.mine", {})
    assert {row["idempotency_key"] for row in rows} == set(expected_keys), rows
    assert second_rows == [], second_rows
    own_file, _ = app_request(port, host, f"/_konae/files/{file_id}", cookie=first_cookie)
    assert own_file == b"synthetic private attachment for recovery"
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


def reserve_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def assert_app_refuses(binary, env, root, host):
    port = reserve_port()
    process_env = dict(env, KONAE_DATA_DIR=str(root), KONAE_KERNEL_PORT=str(port))
    with tempfile.TemporaryFile() as log:
        process = subprocess.Popen([str(binary)], env=process_env, stdout=log, stderr=log)
        try:
            for _ in range(150):
                if process.poll() is not None:
                    return
                try:
                    response, _ = app_request(port, host, "/")
                    raise AssertionError("An app with unavailable recovery state served HTTP 200.")
                except HTTPError as error:
                    assert error.code >= 400, error.code
                    return
                except OSError:
                    time.sleep(0.1)
            raise AssertionError("The Kernel did not refuse app traffic with unavailable recovery state.")
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


def terminate(process):
    if process.poll() is None:
        process.kill()
    process.wait(timeout=10)


def recovery_drill(binary, env, lab_root, source_root, host, file_id, published_revision):
    if "KONAE_TEST_S3_ENDPOINT" not in env:
        raise AssertionError("The recovery drill needs tests/smoke/with-minio.py.")
    gate = S3Gate(env["KONAE_TEST_S3_ENDPOINT"]).start()
    durable = durability_settings(env, endpoint=gate.endpoint)
    lab_root.mkdir()
    initial = dict(durable, KONAE_DATA_DIR=str(source_root), KONAE_DURABILITY_BOOTSTRAP="1")
    with server(binary, initial) as (port, first_process):
        first_cookie, _ = check_app_state(port, host, file_id, {"entry-once"})
        initial_event = len(gate.observe())
        runtime_call(port, host, first_cookie, "entries.add", {
            "key": "confirmed-before-cut", "fileId": file_id, "body": "confirmed before crash",
        })
        confirmed = ["entry-once", "confirmed-before-cut"]
        pointer = last_confirmed_pointer(gate.observe()[initial_event:])

        before_start = len(gate.observe())
        gate.arm(pointer, "before", require_other_put=True)
        failure = []

        def blocked_action():
            try:
                runtime_call(port, host, first_cookie, "entries.add", {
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
        terminate(first_process)
        gate.abort()
        thread.join(timeout=10)
        assert not thread.is_alive(), "The interrupted HTTP request did not finish."
        assert failure and not isinstance(failure[0], AssertionError), failure

    time.sleep(3)
    recovered_root = lab_root / "recovered-before-pointer"
    recovered_root.mkdir()
    recovered_env = dict(durable, KONAE_DATA_DIR=str(recovered_root))
    with server(binary, recovered_env) as (port, replacement):
        cookie, _ = check_app_state(port, host, file_id, set(confirmed))
        rows = runtime_call(port, host, cookie, "entries.mine", {})
        assert "not-confirmed-before-pointer" not in {row["idempotency_key"] for row in rows}
        assert_app_refuses(binary, dict(durable), source_root, host)

        gate.arm(pointer, "after", require_other_put=True)
        lost_response = []

        def published_without_response():
            try:
                runtime_call(port, host, cookie, "entries.add", {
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
    time.sleep(3)
    final_root = lab_root / "recovered-after-pointer"
    final_root.mkdir()
    final_env = dict(durable, KONAE_DATA_DIR=str(final_root))
    final_start = len(gate.observe())
    with server(binary, final_env) as (port, final_process):
        cookie, _ = check_app_state(port, host, file_id, set(confirmed) | {"published-response-lost"})
        runtime_call(port, host, cookie, "entries.add", {
            "key": "published-response-lost", "fileId": file_id, "body": "same key retry",
        })
        rows = runtime_call(port, host, cookie, "entries.mine", {})
        assert sum(row["idempotency_key"] == "published-response-lost" for row in rows) == 1
        fetched = [event for event in gate.observe()[final_start:]
                   if event["method"] == "GET" and event.get("status", 0) in range(200, 300)
                   and not urlsplit(event["path"]).query]

    dependency_gets = [event for event in fetched if event["path"] != pointer]
    assert dependency_gets, "Recovery did not fetch an immutable S3 dependency."
    missing_path = dependency_gets[-1]["path"]

    parsed = urlsplit(missing_path)
    prefix = "/" + env["KONAE_TEST_S3_BUCKET"] + "/"
    assert parsed.path.startswith(prefix), missing_path
    missing_key = unquote(parsed.path[len(prefix):])
    mc = shutil.which("mc")
    assert mc, "MinIO client is missing from PATH."
    subprocess.run([mc, "rm", "lab/" + env["KONAE_TEST_S3_BUCKET"] + "/" + missing_key],
                   env=env, check=True, capture_output=True)
    assert_app_refuses(binary, final_env, lab_root / "missing-reference", host)

    unavailable = reserve_port()
    unavailable_env = durability_settings(env, endpoint=f"http://127.0.0.1:{unavailable}")
    assert_app_refuses(binary, unavailable_env, lab_root / "s3-unavailable", host)
    gate.close()
    print(json.dumps({
        "phase": "app-recovery", "confirmed": len(confirmed),
        "publishedRevision": published_revision, "artifactVersion": RELEASE_MARKER,
        "unconfirmedBeforePointerExcluded": True, "commitAfterPointerRecovered": True,
        "retryIdempotent": True, "privateFileBytesAndPermissionsRecovered": True,
        "staleDiskRefused": True, "missingReferenceRefused": True,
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
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="konae-app-recovery-") as root:
        env = cut["setting"](Path(root))
        env.update(KONAE_SETUP_KEY=SETUP_KEY, KONAE_COPY_INTERVAL_SECONDS="3600")
        env.update({key: value for key, value in os.environ.items()
                    if key.startswith("KONAE_TEST_S3_")})
        publisher = args.publisher or args.binary.with_name("konae")
        with server(publisher, env) as (port, _process):
            owner = owner_cookie(port)
            host, inspected = publish(port, owner)
            _, first_cookie = app_account(port, host, ACCOUNTS[0])
            _, second_cookie = app_account(port, host, ACCOUNTS[1])
            contents = b"synthetic private attachment for recovery"
            transfer = upload(port, host, first_cookie, contents)
            file = runtime_call(port, host, first_cookie, "files_upload", {
                "transferId": transfer, "name": "private.txt", "type": "text/plain",
                "visibility": "private",
            })
            file_id = file["id"]
            runtime_call(port, host, first_cookie, "entries.add", {
                "key": "entry-once", "fileId": file_id, "body": "owned by Ana",
            })
            runtime_call(port, host, first_cookie, "entries.add", {
                "key": "entry-once", "fileId": file_id, "body": "retry must not duplicate",
            })
            first_rows = runtime_call(port, host, first_cookie, "entries.mine", {})
            second_rows = runtime_call(port, host, second_cookie, "entries.mine", {})
            assert len(first_rows) == 1 and first_rows[0]["file_id"] == file_id, first_rows
            assert second_rows == [], second_rows
            body, _ = app_request(port, host, f"/_konae/files/{file_id}", cookie=first_cookie)
            assert body == contents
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
                "publishedRevision": inspected["sourcesRevision"],
                "accounts": len(ACCOUNTS), "idempotentRows": len(first_rows),
                "secondAccountRows": len(second_rows), "privateReadDenied": True,
                "publishedCodeServed": True,
            }), flush=True)
        if args.recovery:
            recovery_drill(args.binary, env, Path(root) / "lab", Path(root), host, file_id,
                           inspected["sourcesRevision"])


if __name__ == "__main__":
    main()
