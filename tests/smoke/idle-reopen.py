"""Check an idle S3 app with a private file using with-rustfs.py."""
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlsplit

from support import app as smoke
from support import installation
from support.s3 import S3Gate


def storage(root):
    env = dict(os.environ, **installation.setting(root))
    env.update(KONAE_STORAGE_SECRET="synthetic durable idle integration test key", KONAE_SETUP_KEY=smoke.SETUP_KEY,
               KONAE_STORAGE_BOOTSTRAP="1", KONAE_APP_IDLE_SECONDS="2",
               TOKIO_WORKER_THREADS="4", RUST_MIN_STACK="16777216")
    for key in ("ENDPOINT", "BUCKET", "ACCESS_KEY", "SECRET_KEY"):
        env["KONAE_STORAGE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]
        env["KONAE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]
    env["KONAE_S3_PATH_STYLE"] = "1"
    return env


def run(binary, root):
    env = storage(root)
    with S3Gate(env["KONAE_STORAGE_S3_ENDPOINT"]) as gate:
        env["KONAE_STORAGE_S3_ENDPOINT"] = gate.endpoint
        env["KONAE_S3_ENDPOINT"] = gate.endpoint
        with installation.server(binary, env) as (port, _):
            _, headers = installation.request(port, "/_konae/owner/signup", {
                "email": smoke.OWNER_EMAIL, "password": smoke.OWNER_PASSWORD,
                "setupKey": smoke.SETUP_KEY,
            }, {"Host": "localhost"})
            sources = {f"public/strokes/{n}.json": str(n) for n in range(48)}
            host, _ = smoke.publish(port, headers["Set-Cookie"].split(";")[0], extra_sources=sources)
            _, cookie = smoke.app_account(port, host, smoke.ACCOUNTS[0])
            contents = smoke.ACTIVE_ATTACHMENT
            file_id = smoke.upload_private(port, host, cookie, "private.txt", contents)
            app = root / "apps" / smoke.APP_ID
            data = app / "data"
            databases = [data / name for name in ("database.sqlite", "identity.sqlite",
                                                    "usage.sqlite", "secrets.sqlite")]
            route = f"/_konae/files/{file_id}"

            def wait_for_close():
                assert all(db.exists() for db in databases)
                installation.wait(lambda: not any(db.exists() for db in databases), "app stayed open")

            def assert_reused(start):
                paths = [urlsplit(e["path"]).path for e in gate.observe()[start:]]
                assert any(path.endswith(f'/apps/{smoke.APP_ID}/data/head') for path in paths)
                payloads = [path for path in paths if "/app-data/" in path or file_id in path]
                assert not payloads, payloads
                assert not list((data / "files").glob("*.blob"))

            for cycle in range(2):
                wait_for_close()
                start = len(gate.observe())
                rows = smoke.read_entries(port, host, cookie, function_reads=False)
                assert [row["body"] for row in rows] == ["saved"] * cycle
                assert_reused(start)
                body, _ = smoke.app_request(port, host, route, cookie=cookie)
                assert body == contents
                assert [e["method"] for e in gate.observe()[start:] if file_id in e["path"]] == ["GET"]
                smoke.add_entry(port, host, cookie, {
                    "key": str(cycle), "fileId": file_id, "body": "saved",
                }, function_writes=False)
            wait_for_close()

        del env["KONAE_STORAGE_BOOTSTRAP"]
        with installation.server(binary, env) as (port, _):
            start = len(gate.observe())
            assert len(smoke.read_entries(port, host, cookie, function_reads=False)) == 2
            assert_reused(start)

            wait_for_close()
            index = data / "files/index.json"
            expected = index.read_bytes()
            index.write_text("[]")
            stroke = app / "app/public/strokes/0.json"
            stroke.write_text("x")
            start = len(gate.observe())
            assert len(smoke.read_entries(port, host, cookie, function_reads=False)) == 2
            paths = [urlsplit(e["path"]).path for e in gate.observe()[start:]]
            blocks = [path for path in paths if "/app-data/" in path]
            assert 0 < len(blocks) < len(sources), len(blocks)
            assert stroke.read_text() == "0"
            assert not any(file_id in path for path in paths), paths
            assert index.read_bytes() == expected
            assert not list(index.parent.glob("*.blob"))
            assert smoke.app_request(port, host, route, cookie=cookie)[0] == contents

            wait_for_close()
            key = f'lab/{env["KONAE_TEST_S3_BUCKET"]}/apps/{smoke.APP_ID}/files/{file_id}'
            subprocess.run(["mc", "pipe", key], input=b"x" * len(contents),
                           check=True, stdout=subprocess.DEVNULL)
            start = len(gate.observe())
            assert len(smoke.read_entries(port, host, cookie, function_reads=False)) == 2
            assert_reused(start)
            try:
                smoke.app_request(port, host, route, cookie=cookie)
            except HTTPError as error:
                assert error.code == 503, error.code
            else:
                raise AssertionError("The Kernel served a file with the wrong digest.")

        # The published build answers a page without the app's databases. Reading
        # rows replays SQLite apart from the published files, and checks the head.
        env["KONAE_STORAGE_CACHE_BYTES"] = "0"
        with installation.server(binary, env) as (port, _):
            start = len(gate.observe())
            assert smoke.RELEASE_MARKER.encode() in smoke.app_request(port, host, "/")[0]
            paths = [urlsplit(e["path"]).path for e in gate.observe()[start:]]
            assert paths and all("/data/sources/" in path for path in paths), paths
            assert not any(db.exists() for db in databases)
            _, cookie = smoke.app_login(port, host, smoke.ACCOUNTS[0])
            assert len(smoke.read_entries(port, host, cookie, function_reads=False)) == 2
            assert_reused(start)
            assert not list(index.parent.glob("*.blob"))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        run(Path(sys.argv[1]).resolve(strict=True), Path(folder))
