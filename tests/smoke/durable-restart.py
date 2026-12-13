"""Run via with-minio.py to check clean restarts and crashes on one volume."""
import hashlib
import os
from pathlib import Path
import runpy
import sys
import tempfile
import time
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
            private = app["upload_private"](port, HOST, session, "private.txt", b"private bytes")
            file_path = "/_konae/files/" + private
            assert app["app_request"](port, HOST, file_path, cookie=session)[0] == b"private bytes"
            app["runtime_call"](port, HOST, session, "entries.add",
                                {"key": "before", "fileId": private, "body": "confirmed"})
            rows = entries(port, session)
            assert [row["body"] for row in rows] == ["confirmed"]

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
                assert app["app_request"](port, HOST, file_path, cookie=session)[0] == b"private bytes"
                writes = [e for e in gate.observe()[offset:]
                          if e["method"] == "PUT" and private in e["path"]]
                assert not writes, "Restart rewrote an unchanged private upload"
                if cycle == 1:
                    assert not any("/app-data/" in e["path"] for e in gate.observe()[offset:]), (
                        "The verified app folder downloaded its package again")
                    process.kill()
                    process.wait(timeout=10)

        with cut["server"](binary, env) as (port, _):
            assert_page(port)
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


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
