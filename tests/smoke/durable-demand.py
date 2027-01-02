"""Exercise a running Kernel against a disposable store with selective outages."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit

from support import app, fixtures, installation
from support.s3 import S3Gate


def refused(work):
    try:
        work()
    except AssertionError as error:
        assert str(error).startswith("HTTP 503:"), error
        return
    raise AssertionError("request succeeded without confirmation")


def main(binary):
    host, name = fixtures.SLEEPER, fixtures.APPS[1]
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp), gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_REVALIDATE_SECONDS="1",
                   KONAE_APP_IDLE_SECONDS="0")
        with installation.server(binary, env) as (port, server):
            owner = fixtures.create_owner(port)
            gate.arm(lambda p: "/installation/segments/" in p, "unavailable")
            try:
                refused(lambda: app.call(port, fixtures.APP_HOST, "project_create", {
                    "projectId": "rejected", "name": "rejected", "slug": "rejected",
                    "manifest": {"version": 1, "visibility": "public"}}, owner, owner=True))
            finally:
                gate.open()
            fixtures.seed_apps(port, owner, fixtures.APPS, private_beta=True, record_attempts=True)
            print("installation resumed accepting projects", flush=True)
            _, sibling = app.app_account(port, fixtures.HOST, app.ACCOUNTS[0])
            user_id, session = app.app_account(port, host, app.ACCOUNTS[1])
            private = app.upload_private(port, host, session, "test.txt", b"private")

            def read():
                return [row["body"] for row in app.runtime_call(port, host, session, "entries.mine", {})]

            def write(key):
                app.runtime_call(port, host, session, "entries.add", {
                    "key": key, "fileId": private, "body": key})

            write("before")
            assert read() == ["before"]

            def installation_head(path):
                return urlsplit(path).path.endswith("/installation/head")

            with ThreadPoolExecutor(4) as pool:
                gate.arm(installation_head, "before")
                try:
                    pending = pool.submit(app.upload_private, port, fixtures.HOST, sibling, "held.txt", b"held")
                    assert gate.reached.wait(5), "No installation publication during upload"
                    time.sleep(1.1)
                    gate.edit_body = lambda path, body: b"damaged" if installation_head(path) else body
                    try:
                        pool.submit(refused, read).result(timeout=1)
                    finally:
                        gate.edit_body = None
                    offset = len(gate.observe())
                    readers = [pool.submit(read) for _ in range(3)]
                    for reader in readers:
                        assert reader.result(timeout=1) == ["before"]
                    checks = [e for e in gate.observe()[offset:] if e["method"] == "GET" and installation_head(e["path"])]
                    assert len(checks) == 1, "Readers must share one installation head check after expiry"
                    assert not pending.done(), "The upload finished before the reads"
                finally:
                    gate.open()
                pending.result(timeout=10)
                print("the sibling verified its reads during an installation write", flush=True)

            offset = len(gate.observe())
            time.sleep(17)
            puts = [e for e in gate.observe()[offset:] if e["method"] == "PUT"
                    and installation_head(e["path"])]
            print("idle installation PUTs", len(puts), flush=True)
            expected = ["before"]
            for role in ["usage", "secrets", "identity"]:
                time.sleep(1.2)
                gate.arm(lambda p: f"/apps/{name}/{role}/head" in p, "unavailable", method=None)
                try:
                    if role == "identity":
                        refused(read)
                        assert app.runtime_call(port, fixtures.HOST, sibling, "entries.mine", {}) == []
                    else:
                        _, session = app.app_login(port, host, app.ACCOUNTS[1])
                        assert app.runtime_call(port, host, session, "auth_session", {})["userId"] == user_id
                        assert b"<main>" in app.app_request(port, host, "/", cookie=session)[0]
                        write("during-" + role)
                        expected = sorted(expected + ["during-" + role])
                        assert read() == expected
                finally:
                    gate.open()
                assert read() == expected

            gate.arm(lambda p: f"/apps/{name}/identity/segments/" in p, "unavailable")
            try:
                try:
                    app.app_login(port, host, app.ACCOUNTS[1])
                    raise AssertionError("unconfirmed session accepted")
                except HTTPError as error:
                    assert error.code == 503
            finally:
                gate.open()
            assert read() == expected
            _, session = app.app_login(port, host, app.ACCOUNTS[1])
            print("identity recovered while the sibling stayed available", flush=True)

            write("armed")
            expected = sorted(expected + ["armed"])
            offset = len(gate.observe())
            gate.arm(lambda p: f"/apps/{name}/data/head" in p, "unavailable", method=None)
            try:
                refused(lambda: write("lost"))
                assert any(e["method"] == "PUT" and e.get("status") == 503 for e in gate.observe()[offset:])
            finally:
                gate.open()
            installation.wait(lambda: any(e["method"] == "GET" and f"/apps/{name}/data/snapshots/" in e["path"]
                                        for e in gate.observe()[offset:]), "no background recovery", 20)
            assert read() == expected
            write("fresh")
            expected = sorted(expected + ["fresh"])
            offset = len(gate.observe())
            gate.arm(lambda p: f"/apps/{name}/data/head" in p and not gate.reached.is_set(), "before")
            try:
                refused(lambda: write("late"))
                assert gate.reached.is_set()
                assert read() == expected
            finally:
                gate.open()
            installation.wait(lambda: any(e.get("status") == 412 and f"/apps/{name}/data/head" in e["path"]
                                        for e in gate.observe()[offset:]), "late publication was not fenced", 10)
            print("late PUT rejected after recovery", flush=True)
            write("recovered")
            assert read() == expected + ["recovered"]
            offset = len(gate.observe())
            gate.arm(lambda p: f"/apps/{name}/data/head" in p, "after", method=None)
            with ThreadPoolExecutor(1) as pool:
                waiting = pool.submit(refused, lambda: write("saved"))
                try:
                    assert gate.reached.wait(10), "missing publication"
                    gate.abort()
                    waiting.result(timeout=30)
                    events = gate.observe()[offset:]
                    assert any(e.get("response_dropped") and e["method"] == "PUT" for e in events)
                    assert any(e.get("aborted") and e["method"] == "GET" for e in events)
                finally:
                    gate.open()
            assert read() == expected + ["recovered", "saved"]
            write("then")
            assert read() == expected + ["recovered", "saved", "then"]
            assert server.poll() is None
            assert not puts, len(puts)
            print("recovered rejected and accepted publications without restart", flush=True)

        env.pop("KONAE_STORAGE_BOOTSTRAP")
        with installation.server(binary, env) as (port, _):
            assert read() == expected + ["recovered", "saved", "then"]
            print("confirmed rows and session survived restart", flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
