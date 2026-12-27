"""Count and overlap the S3 requests that a person waits for in an app with S3 heads."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection, IncompleteRead
import os
from pathlib import Path
import sys
import tempfile
import time
from urllib.parse import urlsplit

from support import app, fixtures, installation
from support.s3 import S3Gate

APP = "s3_waits"
HOST = "s3-waits.localhost"
PHOTO = os.urandom(600_000)
WINDOW, LEASE = 2, 15
HEAD_TIMEOUT = LEASE / 5
TIMEOUT = 20


def path_of(event):
    return urlsplit(event["path"]).path


def refusal(call):
    try:
        call()
    except AssertionError as error:
        return str(error)
    return None


@contextmanager
def held(gate, matches, stage, method="GET"):
    gate.arm(matches, stage, method=method)
    try:
        yield
    finally:
        gate.open()


@contextmanager
def download(port, photo, cookie):
    connection = HTTPConnection("127.0.0.1", port, timeout=TIMEOUT)
    try:
        connection.request("GET", f"/_konae/files/{photo}", headers={"Host": HOST, "Cookie": cookie})
        yield connection.getresponse()
    finally:
        connection.close()


def main(binary):
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp) / "state", gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_APP_IDLE_SECONDS="0",
                   KONAE_STORAGE_LEASE_SECONDS=str(LEASE), KONAE_STORAGE_REVALIDATE_SECONDS=str(WINDOW))
        with installation.server(binary, env) as (port, _), ThreadPoolExecutor(4) as pool:
            fixtures.seed_apps(port, fixtures.create_owner(port), [APP])
            _, ana = app.app_account(port, HOST, app.ACCOUNTS[0])
            _, bea = app.app_account(port, HOST, app.ACCOUNTS[1])

            def save(key):
                app.runtime_call(port, HOST, ana, "entries.add", {"key": key, "fileId": "none", "body": key})

            def saved():
                return [row["idempotency_key"] for row in app.runtime_call(port, HOST, ana, "entries.mine", {})]

            save("first")
            photo = app.upload_private(port, HOST, ana, "photo.bin", PHOTO)

            def is_photo(path):
                return urlsplit(path).path.endswith("/" + photo)

            def is_app_head(path):
                return f"/{APP}/" in path and urlsplit(path).path.endswith("/head")

            def photos_and_actions():
                with held(gate, is_photo, "halfway"), download(port, photo, ana) as response:
                    assert gate.reached.wait(TIMEOUT), "the download never reached S3"
                    start = response.read(1000)
                    assert response.status == 200 and start == PHOTO[:1000], "the photo waited for its last byte"
                    assert response.headers["ETag"].startswith("W/"), "a client could resume from unchecked bytes"
                    pool.submit(save, "during").result(TIMEOUT)
                    assert pool.submit(saved).result(TIMEOUT) == ["during", "first"]
                    gate.release.set()
                    assert start + response.read() == PHOTO
                print("a query and a save answered during a download", flush=True)

            def damaged_photo():
                gate.edit_body = lambda path, body: body[:-1] + bytes([body[-1] ^ 1]) if is_photo(path) else body
                try:
                    with download(port, photo, ana) as response:
                        try:
                            received = response.read()
                        except IncompleteRead as cut:
                            received = cut.partial
                        assert len(received) < len(PHOTO), "a damaged photo arrived as a complete response"
                finally:
                    gate.edit_body = None
                with download(port, photo, ana) as response:
                    assert response.read() == PHOTO
                print("a damaged photo ended as an incomplete response", flush=True)

            def access_during_download():
                with held(gate, is_photo, "halfway"), download(port, photo, ana) as response:
                    assert gate.reached.wait(TIMEOUT)
                    with download(port, photo, bea) as refused:
                        assert refused.status == 404, refused.status
                    app.runtime_call(port, HOST, ana, "files_delete", {"fileId": photo})
                    with download(port, photo, ana) as gone:
                        assert gone.status == 404, gone.status
                    gate.release.set()
                    assert response.read() == PHOTO
                print("a deleted photo is refused while an earlier download ends", flush=True)

            def checks_overlap():
                time.sleep(WINDOW + .2)
                offset = len(gate.observe())
                with held(gate, lambda path: urlsplit(path).path.endswith("/installation/head"), "before"):
                    query = pool.submit(saved)
                    assert gate.reached.wait(TIMEOUT), "no installation check"
                    installation.wait(
                        lambda: {path_of(e).split("/")[-2] for e in gate.observe()[offset:]
                                 if e["method"] == "GET" and is_app_head(e["path"])} >= {"data", "identity"},
                        "the app checks waited for the installation check", 5)
                    assert not query.done(), "a query answered before its installation check"
                query.result(TIMEOUT)
                print("the installation and app checks overlap", flush=True)

            def slow_heads():
                time.sleep(WINDOW + .2)
                with held(gate, is_app_head, "before"):
                    started = time.monotonic()
                    refused = refusal(saved)
                    waited = time.monotonic() - started
                assert refused and refused.startswith("HTTP 503"), refused
                assert waited < 1.5 * HEAD_TIMEOUT, f"the request waited for two head timeouts: {waited:.1f} s"
                installation.wait(lambda: refusal(saved) is None, "the app did not recover from the slow heads")
                print(f"slow heads failed the request in {waited:.1f} s", flush=True)

            def save_after_a_pause():
                time.sleep(LEASE + .5)
                offset = len(gate.observe())
                save("later")
                writes = [path_of(e) for e in gate.observe()[offset:]
                          if e["method"] == "PUT" and f"/{APP}/data/" in e["path"]]
                assert len(writes) == 1 and writes[0].endswith("/head"), writes
                assert saved() == ["during", "first", "later"]
                print("a save after a pause wrote one app head", flush=True)

            photos_and_actions()
            damaged_photo()
            access_during_download()
            checks_overlap()
            slow_heads()
            save_after_a_pause()


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
