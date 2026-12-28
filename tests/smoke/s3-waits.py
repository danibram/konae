"""Count and overlap the S3 requests that a person waits for in an app with S3 heads."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection, IncompleteRead
import os
from pathlib import Path
import socket
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

from support import app, fixtures, installation
from support.s3 import S3Gate

APP = "s3_waits"
HOST = "s3-waits.localhost"
DOMAIN = "waits.example.org"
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


def txt_record(texts):
    """Answers every DNS query with one TXT record, and returns the server's address."""
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("127.0.0.1", 0))

    def answer():
        while True:
            query, client = server.recvfrom(512)
            text = texts[-1].encode() if texts else b"none"
            record = b"\xc0\x0c\0\x10\0\x01\0\0\0\0" + (len(text) + 1).to_bytes(2, "big") + bytes([len(text)]) + text
            server.sendto(query[:2] + b"\x81\x80\0\x01\0\x01\0\0\0\0" + query[12:] + record, client)

    threading.Thread(target=answer, daemon=True).start()
    return "127.0.0.1:%d" % server.getsockname()[1]


@contextmanager
def download(port, photo, cookie, **conditions):
    headers = {"Host": HOST, "Cookie": cookie, **{name.replace("_", "-"): value for name, value in conditions.items()}}
    connection = HTTPConnection("127.0.0.1", port, timeout=TIMEOUT)
    try:
        connection.request("GET", f"/_konae/files/{photo}", headers=headers)
        yield connection.getresponse()
    finally:
        connection.close()


def main(binary):
    texts = []
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp) / "state", gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_APP_IDLE_SECONDS="0",
                   KONAE_STORAGE_LEASE_SECONDS=str(LEASE), KONAE_STORAGE_REVALIDATE_SECONDS=str(WINDOW),
                   KONAE_DNS_RESOLVER=txt_record(texts))
        with installation.server(binary, env) as (port, _), ThreadPoolExecutor(4) as pool:
            owner = fixtures.create_owner(port)
            fixtures.seed_apps(port, owner, [APP])
            _, ana = app.app_account(port, HOST, app.ACCOUNTS[0])
            _, bea = app.app_account(port, HOST, app.ACCOUNTS[1])

            def save(key):
                app.runtime_call(port, HOST, ana, "entries.add", {"key": key, "fileId": "none", "body": key})

            def saved(host=HOST):
                return [row["idempotency_key"] for row in app.runtime_call(port, host, ana, "entries.mine", {})]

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
                    tag = response.headers["ETag"]
                    assert tag.startswith("W/"), "a client could resume from unchecked bytes"
                    pool.submit(save, "during").result(TIMEOUT)
                    assert pool.submit(saved).result(TIMEOUT) == ["during", "first"]
                    gate.release.set()
                    assert start + response.read() == PHOTO
                with download(port, photo, ana, If_None_Match=tag) as known:
                    assert (known.status, known.headers["ETag"]) == (304, tag), (known.status, known.headers["ETag"])
                with download(port, photo, ana, Range="bytes=1000-") as part:
                    assert part.status == 206 and part.read() == PHOTO[1000:]
                    checked = part.headers["ETag"]
                for held_tag, status in ((tag, 200), (checked, 206)):
                    with download(port, photo, ana, Range="bytes=1000-", If_Range=held_tag) as resumed:
                        assert resumed.status == status, (held_tag, resumed.status)
                print("a query and a save answered during a download", flush=True)

            def damaged_photo():
                gate.edit_body = lambda path, body: body[:-1] + bytes([body[-1] ^ 1]) if is_photo(path) else body
                try:
                    with download(port, photo, ana) as response:
                        assert response.status == 200, response.status
                        try:
                            response.read()
                        except IncompleteRead as cut:
                            assert len(cut.partial) < len(PHOTO)
                        else:
                            raise AssertionError("a damaged photo arrived as a complete response")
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

            def checks_overlap(host):
                time.sleep(WINDOW + .2)
                offset = len(gate.observe())
                with held(gate, lambda path: urlsplit(path).path.endswith("/installation/head"), "before"):
                    query = pool.submit(saved, host)
                    assert gate.reached.wait(TIMEOUT), "no installation check"
                    installation.wait(
                        lambda: {path_of(e).split("/")[-2] for e in gate.observe()[offset:]
                                 if e["method"] == "GET" and is_app_head(e["path"])} >= {"data", "identity"},
                        "the app checks waited for the installation check", 5)
                    assert not query.done(), "a query answered before its installation check"
                query.result(TIMEOUT)
                print(f"the installation and app checks overlap on {host}", flush=True)

            def claim_domain():
                def claim():
                    return app.call(port, fixtures.APP_HOST, "domain_set", {"projectId": APP, "hostname": DOMAIN},
                                    owner, owner=True)
                texts.append(claim()["record"]["value"])
                claimed = claim()
                assert claimed["status"] == "active", claimed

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
            checks_overlap(HOST)
            claim_domain()
            checks_overlap(DOMAIN)
            slow_heads()
            save_after_a_pause()


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
