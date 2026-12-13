"""Run via with-minio.py to check clean restarts and crashes on one volume."""
import hashlib
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import runpy
import socket
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit

fixture = runpy.run_path(str(Path(__file__).with_name("durable-apps-startup.py")))
app = fixture["smoke"]
cut = fixture["cut"]
HOST = "startup-idle-alpha.localhost"
SLEEPER = "startup-idle-beta.localhost"


def assert_page(port):
    page, _ = app["app_request"](port, HOST, "/")
    assert b"<main>startup_idle_alpha</main>" in page, "The published page changed"


def entries(port, session):
    return app["runtime_call"](port, HOST, session, "entries.mine", {})


def assert_signed_out(port, host, session):
    try:
        app["runtime_call"](port, host, session, "entries.mine", {})
    except AssertionError as error:
        assert "authentication-required" in str(error), error
    else:
        raise AssertionError("Crash recovery accepted a pre-crash session")


def main(binary):
    with tempfile.TemporaryDirectory() as tmp, app["S3Gate"](os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        root = Path(tmp)
        env = dict(os.environ, **cut["setting"](root))
        env.update(KONAE_DOMAIN="localhost", KONAE_PUBLIC_ORIGIN="http://app.localhost",
                   KONAE_STORAGE_SECRET="synthetic durable startup fixture key",
                   KONAE_SETUP_KEY=app["SETUP_KEY"], KONAE_STORAGE_LEASE_SECONDS="15",
                   RUST_MIN_STACK="16777216", KONAE_STORAGE_S3_ENDPOINT=gate.endpoint)
        for key in ("BUCKET", "ACCESS_KEY", "SECRET_KEY"):
            env["KONAE_STORAGE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]

        with cut["server"](binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
            _, headers = cut["request"](port, "/_konae/owner/signup", {
                "email": app["OWNER_EMAIL"], "password": app["OWNER_PASSWORD"],
                "setupKey": app["SETUP_KEY"],
            }, {"Host": fixture["APP_HOST"]})
            owner = headers["Set-Cookie"].split(";")[0]
            assert app["call"](port, fixture["APP_HOST"], "session_inspect", {}, owner, owner=True)["can"]["publish"]
            fixture["seed_two_apps"](port, owner)
            _, dormant = app["app_account"](port, SLEEPER, app["ACCOUNTS"][0])
            assert app["runtime_call"](port, SLEEPER, dormant, "entries.mine", {}) == []
            assert_page(port)
            _, session = app["app_account"](port, HOST, app["ACCOUNTS"][0])
            offset = len(gate.observe())
            private = app["upload_private"](port, HOST, session, "private.txt", b"private bytes")
            file_path = "/_konae/files/" + private
            assert [e["method"] for e in gate.observe()[offset:] if private in e["path"]] == ["PUT"], (
                "Upload fetched its own bytes from S3")
            _, second = app["app_account"](port, HOST, app["ACCOUNTS"][1])
            other = app["upload_private_from_browser"](port, HOST, session, second, "other.txt", b"unrelated")
            assert app["app_request"](port, HOST, file_path, cookie=session)[0] == b"private bytes"
            app["runtime_call"](port, HOST, session, "entries.add",
                                {"key": "before", "fileId": private, "body": "confirmed"})
            rows = entries(port, session)
            assert [row["body"] for row in rows] == ["confirmed"]

        app["delete_lab_object"](env, f"startup_idle_alpha/{other}")
        for cycle in range(2):
            start = time.monotonic()
            offset = len(gate.observe())
            with cut["server"](binary, env) as (port, process):
                ready = time.monotonic()
                startup = gate.observe()[offset:]
                assert_page(port)
                opened = time.monotonic()
                reads = [urlsplit(e["path"]).path for e in startup if e["method"] == "GET"]
                history = [p for p in reads if "/segments/" in p or "/snapshots/" in p]
                sources = [p for p in reads if "/sources/" in p]
                print(f"Restart {cycle + 1}: ready {ready-start:.3f}s, first page {opened-ready:.3f}s, "
                      f"{len(history)} history reads, {len(sources)} configuration or project reads", flush=True)
                assert not history, "Restart downloaded the installation history"
                assert len(sources) <= 1, "Restart downloaded project sources alongside installation settings"
                assert not fixture["app_head_gets"](startup), "Startup opened a dormant app"
                assert entries(port, session) == rows
                try:
                    app["app_request"](port, HOST, file_path)
                except HTTPError as refused:
                    assert refused.code in (401, 403, 404)
                else:
                    raise AssertionError("Anonymous visitor read a private upload")
                opened_events = gate.observe()[offset:]
                assert not any(private in e["path"] or other in e["path"] for e in opened_events)
                assert not any(e["method"] == "GET" and any(part in e["path"] for part in
                               ("/app-data/", "/segments/", "/snapshots/")) for e in opened_events)
                assert not list((root / "apps/startup_idle_alpha/data/files").glob("*.blob"))
                assert app["app_request"](port, HOST, file_path, cookie=session)[0] == b"private bytes"
                accessed = [e for e in gate.observe()[offset:] if private in e["path"] or other in e["path"]]
                assert [(e["method"], private in e["path"]) for e in accessed] == [("GET", True)]
                try:
                    app["app_request"](port, HOST, "/_konae/files/" + other, cookie=session)
                except HTTPError as missing:
                    assert missing.code == 404
                else:
                    raise AssertionError("Opening the page recreated a missing object")
                assert_page(port)
                assert entries(port, session) == rows
                if cycle == 1:
                    process.kill()
                    process.wait(timeout=10)

        offset = len(gate.observe())
        with cut["server"](binary, env) as (port, _):
            assert not any("/installation/snapshots/" in e["path"] for e in gate.observe()[offset:]), (
                "Crash recovery discarded a verified installation prefix")
            assert_page(port)
            assert not any(private in e["path"] or other in e["path"] for e in gate.observe()[offset:])
            assert not list((root / "apps/startup_idle_alpha/data/files").glob("*.blob"))
            assert_signed_out(port, HOST, session)
            _, fresh = app["app_login"](port, HOST, app["ACCOUNTS"][0])
            assert entries(port, fresh) == rows

        with cut["server"](binary, env) as (port, _):
            assert entries(port, fresh) == rows
            assert_signed_out(port, SLEEPER, dormant)

        key = hashlib.sha256(b"installation").hexdigest()
        receipt = root / ".s3-sqlite-cache-v1" / key / "receipt"
        assert receipt.is_file()
        receipt.write_bytes(b"corrupt")
        offset = len(gate.observe())
        with cut["server"](binary, env) as (port, _):
            assert any("/installation/snapshots/" in e["path"] for e in gate.observe()[offset:])
            assert_page(port)
            assert_signed_out(port, HOST, fresh)
            _, recovered = app["app_login"](port, HOST, app["ACCOUNTS"][0])
            assert entries(port, recovered) == rows

        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(128)
            with cut["server"](binary, env, listener=listener) as (port, _):
                assert_page(port)
                assert entries(port, recovered) == rows

            start = time.monotonic()
            pending = [HTTPConnection("127.0.0.1", port, timeout=15) for _ in range(12)]
            for client in pending:
                client.request("GET", "/", headers={"Host": HOST})
            write = HTTPConnection("127.0.0.1", port, timeout=15)
            write.request("POST", "/_konae/mcp", json.dumps({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "actions_invoke", "arguments": {"name": "entries.add",
                           "input": {"key": "during", "fileId": private, "body": "queued"}}},
            }), {"Host": HOST, "Cookie": recovered, "Content-Type": "application/json"})
            with cut["server"](binary, env, listener=listener) as (port, _):
                for client in pending:
                    response = client.getresponse()
                    assert response.status == 200 and b"<main>startup_idle_alpha</main>" in response.read()
                    client.close()
                response = write.getresponse()
                assert response.status == 200 and not json.load(response)["result"].get("isError")
                write.close()
                assert sorted(row["body"] for row in entries(port, recovered)) == ["confirmed", "queued"]
                print(f"Served 12 queued pages and one write in {time.monotonic()-start:.3f}s", flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
