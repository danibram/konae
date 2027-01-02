"""Read confirmed rows while S3 publishes a write, except for the account that is saving."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import sys
import tempfile
import time
from urllib.parse import urlsplit

from support import app, fixtures, installation
from support.assertions import assert_signed_out
from support.s3 import S3Gate


ENTRY = [{"source": "input", "key": key, "type": "string", "maxLength": 100} for key in ("key", "body")]
ACTIONS = {
    "entries.all": {"kind": "query", "access": "anonymous", "bindings": [],
                    "statement": "SELECT body FROM entries ORDER BY body LIMIT 50"},
    "entries.guest": {"kind": "mutation", "access": "anonymous", "bindings": ENTRY,
                      "statement": "INSERT INTO entries VALUES (NULL, ?1, 'guest', 'fixture', ?2)"},
    "entries.flag": {"kind": "mutation", "access": "authenticated",
                     "bindings": [*ENTRY, {"source": "actor", "field": "id"}],
                     "signal": {"name": "entry.flagged"},
                     "statement": "INSERT INTO entries VALUES (NULL, ?1, ?3, 'fixture', ?2)"},
}


def data_head(path):
    return urlsplit(path).path.endswith(f"/apps/{fixtures.APPS[0]}/data/head")


def unavailable(call):
    try:
        call()
    except AssertionError as error:
        assert str(error).startswith("HTTP 503:"), error
        return
    raise AssertionError("The Kernel answered while the write outcome was unknown")


def main(binary):
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp), gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_APP_IDLE_SECONDS="0",
                   KONAE_STORAGE_REVALIDATE_SECONDS="2")
        with installation.server(binary, env) as (port, _), ThreadPoolExecutor(8) as pool:
            fixtures.seed_apps(port, fixtures.create_owner(port), [fixtures.APPS[0]], record_attempts=True,
                               extra_actions=ACTIONS)
            alice, bob, carol = [
                app.app_account(port, fixtures.HOST, email)[1] for email in [*app.ACCOUNTS[:2], "carol@recovery.test"]]

            def save(key, session=None):
                return app.runtime_call(port, fixtures.HOST, session or alice, "entries.add",
                                        {"key": key, "fileId": "fixture", "body": key})

            def read(session=None):
                rows = app.runtime_call(port, fixtures.HOST, session or alice, "entries.mine", {})
                return [row["body"] for row in rows]

            def everyone(session=None):
                return [row["body"] for row in app.runtime_call(port, fixtures.HOST, session, "entries.all", {})]

            def entry(name, key, session=None):
                return app.runtime_call(port, fixtures.HOST, session, name, {"key": key, "body": key})

            def recovered():
                try:
                    rows = read()
                except AssertionError as error:
                    if not str(error).startswith("HTTP 503:"):
                        raise
                    return False
                assert rows == expected, rows
                return True

            save("a")
            save("b", bob)
            expected = ["a"]
            for key, stage in [("committed", "before"), ("rejected", "before"), ("lost", "after")]:
                assert read() == expected
                start = len(gate.observe())
                gate.arm(data_head, stage, method=None)
                try:
                    writer = pool.submit(save, key)
                    assert gate.reached.wait(10), "No publication"
                    events = gate.observe()[start:]
                    assert any(data_head(e["path"]) and app.conditional_put(e) for e in events)
                    own = pool.submit(read)
                    own_public = pool.submit(everyone, alice)
                    for reader in [pool.submit(everyone, user) for user in [bob, None, bob]]:
                        assert reader.result(timeout=2) == sorted(expected + ["b"])
                    assert not own.done(), "An account read past its own pending save"
                    assert not own_public.done(), "A public query read past the account's pending save"
                    assert not writer.done(), "The write returned before S3 confirmation"
                    if key == "committed":
                        gate.open()
                        writer.result(timeout=15)
                        assert own.result(timeout=15) == sorted(expected + [key])
                        assert key in own_public.result(timeout=15)
                    else:
                        gate.abort()
                        unavailable(lambda: writer.result(timeout=20))
                        events = [e for e in gate.observe()[start:] if data_head(e["path"])]
                        assert any(e.get("response_dropped" if stage == "after" else "aborted")
                                   and app.conditional_put(e) for e in events)
                        unavailable(read)
                finally:
                    gate.open()
                if key != "rejected":
                    expected = sorted(expected + [key])
                installation.wait(recovered, "App did not recover", 20)
                try:
                    assert own.result(timeout=1) == expected
                except AssertionError as error:
                    assert str(error).startswith("HTTP 503:"), error
                assert read(bob) == ["b"]
                print(key, "recovered", expected, flush=True)

            for name, account in [("entries.flag", alice), ("entries.guest", None)]:
                key = name.removeprefix("entries.")
                everyone(bob)
                gate.arm(data_head, "before")
                try:
                    first = pool.submit(save, "before-" + key, bob)
                    assert gate.reached.wait(10)
                    second = pool.submit(entry, name, key, account)
                    time.sleep(.3)
                    own = pool.submit(everyone, account)
                    time.sleep(.15)
                    assert not own.done(), f"A read passed the save of {name} waiting for its turn"
                finally:
                    gate.open()
                first.result(timeout=15)
                second.result(timeout=15)
                rows = own.result(timeout=15)
                assert account is None or key in rows, rows

            everyone(bob)
            gate.arm(data_head, "before")
            try:
                first = pool.submit(save, "first", bob)
                assert gate.reached.wait(10)
                second = pool.submit(save, "queued")
                time.sleep(.3)
                own = pool.submit(read)
                assert "queued" not in pool.submit(everyone, carol).result(timeout=2)
                assert not own.done(), "A read passed its own save queued behind another account"
            finally:
                gate.open()
            for writer in (first, second):
                writer.result(timeout=15)
            expected = sorted(expected + ["flag", "queued"])
            assert own.result(timeout=15) == expected
            theirs = ["b", "before-flag", "before-guest", "first"]
            print("Every account waited for its own save", flush=True)

            gate.arm(data_head, "before")
            try:
                writer = pool.submit(save, "expired")
                assert gate.reached.wait(10)
                time.sleep(2.15)
                reader = pool.submit(everyone, bob)
                time.sleep(.15)
                assert not reader.done(), "An expired snapshot answered a query"
            finally:
                gate.open()
            writer.result(timeout=15)
            expected = sorted(expected + ["expired"])
            assert "expired" in reader.result(timeout=15)

        env.pop("KONAE_STORAGE_BOOTSTRAP")
        for stage in ("before", "after"):
            with installation.server(binary, env) as (port, server), ThreadPoolExecutor(2) as pool:
                if stage == "after":
                    assert_signed_out(port, fixtures.HOST, alice)
                    alice, bob = [app.app_login(port, fixtures.HOST, email)[1] for email in app.ACCOUNTS[:2]]
                assert read() == expected
                assert read(bob) == theirs
                save("warm-" + stage)
                expected = sorted(expected + ["warm-" + stage])
                gate.arm(data_head, stage)
                try:
                    writer = pool.submit(save, stage)
                    assert gate.reached.wait(10)
                    assert pool.submit(read, bob).result(timeout=2) == theirs
                    assert not writer.done()
                    server.kill()
                    server.wait(timeout=10)
                    gate.abort()
                    try:
                        writer.result(timeout=5)
                    except OSError:
                        pass
                    else:
                        raise AssertionError("The interrupted writer acknowledged a save")
                finally:
                    gate.open()
                if stage == "after":
                    expected = sorted(expected + [stage])

        with installation.server(binary, env) as (port, _):
            assert_signed_out(port, fixtures.HOST, alice)
            alice, bob = [app.app_login(port, fixtures.HOST, email)[1] for email in app.ACCOUNTS[:2]]
            assert read() == expected
            assert read(bob) == theirs
            save("resumed")
            assert read() == sorted(expected + ["resumed"])
            print("Recovered only accepted writes across both crashes", flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
