"""Publish a synthetic app over HTTP and check its account, row and file rules."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import runpy
import tempfile
from urllib.error import HTTPError
from urllib.request import Request, urlopen

cut = runpy.run_path(str(Path(__file__).with_name("common-cut.py")))
server, request = cut["server"], cut["request"]
OWNER_EMAIL = "owner@recovery.test"
OWNER_PASSWORD = "synthetic-owner-password"
ACCOUNTS = ["ana@recovery.test", "bea@recovery.test"]
PASSWORD = "synthetic-app-password"
APP_ID = "recovery_drill"
SETUP_KEY = "synthetic-recovery-setup-key"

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
                     "files": {"index.html": "<!doctype html><main>Recovery drill</main>"}},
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


def runtime_call(port, host, cookie, name, arguments):
    if name.startswith("entries."):
        return call(port, host, "actions_invoke", {"name": name, "input": arguments}, cookie)
    return call(port, host, name, arguments, cookie)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path,
                        help="Path to the konae binary used to publish the app")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="konae-app-recovery-") as root:
        env = cut["setting"](Path(root))
        env.update(KONAE_SETUP_KEY=SETUP_KEY, KONAE_COPY_INTERVAL_SECONDS="3600")
        with server(args.binary, env) as (port, _process):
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
            assert b"Recovery drill" in page
            print(json.dumps({
                "phase": "http-prevalidation", "appId": APP_ID,
                "publishedRevision": inspected["sourcesRevision"],
                "accounts": len(ACCOUNTS), "idempotentRows": len(first_rows),
                "secondAccountRows": len(second_rows), "privateReadDenied": True,
                "publishedCodeServed": True,
            }), flush=True)


if __name__ == "__main__":
    main()
