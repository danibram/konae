"""Read the last confirmed app rows while a grouped S3 write is pending."""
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
                   KONAE_STORAGE_REVALIDATE_SECONDS="1")
        with installation.server(binary, env) as (port, _), ThreadPoolExecutor(6) as pool:
            fixtures.seed_apps(port, fixtures.create_owner(port), [fixtures.APPS[0]], record_attempts=True)
            alice, bob = [app.app_account(port, fixtures.HOST, email)[1] for email in app.ACCOUNTS[:2]]

            def save(key, session=None):
                return app.runtime_call(port, fixtures.HOST, session or alice, "entries.add",
                                        {"key": key, "fileId": "fixture", "body": key})

            def read(session=None):
                rows = app.runtime_call(port, fixtures.HOST, session or alice, "entries.mine", {})
                return [row["body"] for row in rows]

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
                    readers = [pool.submit(read, user) for user in [alice, bob, alice, bob]]
                    for reader, rows in zip(readers, [expected, ["b"], expected, ["b"]]):
                        assert reader.result(timeout=2) == rows
                    assert not writer.done(), "The write returned before S3 confirmation"
                    if key == "committed":
                        gate.open()
                        writer.result(timeout=15)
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
                assert read(bob) == ["b"]
                print(key, "recovered", expected, flush=True)

            gate.arm(data_head, "before")
            try:
                writer = pool.submit(save, "expired")
                assert gate.reached.wait(10)
                time.sleep(1.15)
                reader = pool.submit(read)
                time.sleep(.15)
                assert not reader.done(), "An expired snapshot answered a query"
            finally:
                gate.open()
            writer.result(timeout=15)
            expected = sorted(expected + ["expired"])
            assert reader.result(timeout=15) == expected

        env.pop("KONAE_STORAGE_BOOTSTRAP")
        for stage in ("before", "after"):
            with installation.server(binary, env) as (port, server), ThreadPoolExecutor(2) as pool:
                if stage == "after":
                    assert_signed_out(port, fixtures.HOST, alice)
                    alice, bob = [app.app_login(port, fixtures.HOST, email)[1] for email in app.ACCOUNTS[:2]]
                assert read() == expected
                assert read(bob) == ["b"]
                save("warm-" + stage)
                expected = sorted(expected + ["warm-" + stage])
                gate.arm(data_head, stage)
                try:
                    writer = pool.submit(save, stage)
                    assert gate.reached.wait(10)
                    assert pool.submit(read).result(timeout=2) == expected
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
            assert read(bob) == ["b"]
            save("resumed")
            assert read() == sorted(expected + ["resumed"])
            print("Recovered only accepted writes across both crashes", flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
