from concurrent.futures import ThreadPoolExecutor, wait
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
SERIAL_HEAD_CHECKS = 3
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


def dns_server_with_txt(texts):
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
def download(port, photo, cookie, method="GET", **conditions):
    headers = {"Host": HOST, "Cookie": cookie, **{name.replace("_", "-"): value for name, value in conditions.items()}}
    connection = HTTPConnection("127.0.0.1", port, timeout=TIMEOUT)
    try:
        connection.request(method, f"/_konae/files/{photo}", headers=headers)
        yield connection.getresponse()
    finally:
        connection.close()


def main(binary):
    texts = []
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp) / "state", gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_APP_IDLE_SECONDS="0",
                   KONAE_STORAGE_LEASE_SECONDS=str(LEASE), KONAE_STORAGE_REVALIDATE_SECONDS=str(WINDOW),
                   KONAE_DNS_RESOLVER=dns_server_with_txt(texts))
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
                with held(gate, is_photo, "before"):
                    unopened = pool.submit(app.app_request, port, HOST, f"/_konae/files/{photo}", cookie=ana)
                    assert gate.reached.wait(TIMEOUT), "the download never reached S3"
                    assert pool.submit(saved).result(TIMEOUT) == ["during", "first"]
                assert unopened.result(TIMEOUT)[0] == PHOTO
                print("a query and a save answered during a download", flush=True)

            def photo_conditions():
                size = len(PHOTO)
                with download(port, photo, ana) as whole:
                    tag = whole.headers["ETag"]
                    assert whole.read() == PHOTO
                strong = tag.removeprefix("W/")
                for method, conditions, status, length in (
                    ("GET", {"If_None_Match": tag}, 304, None),
                    ("GET", {"If_None_Match": tag, "Range": "bytes=0-9"}, 304, None),
                    ("GET", {"If_None_Match": tag, "Range": f"bytes={size}-"}, 304, None),
                    ("GET", {"Range": "bytes=1000-"}, 206, size - 1000),
                    ("GET", {"Range": "bytes=1000-", "If_Range": tag}, 200, size),
                    ("GET", {"Range": "bytes=1000-", "If_Range": strong}, 200, size),
                    ("HEAD", {}, 200, size),
                    ("HEAD", {"Range": "bytes=0-9"}, 200, size),
                    ("HEAD", {"Range": f"bytes={size}-"}, 200, size),
                ):
                    with download(port, photo, ana, method, **conditions) as answer:
                        seen = answer.status, answer.headers["ETag"]
                        assert seen == (status, tag), (method, conditions, seen)
                        if length is not None:
                            assert int(answer.headers["Content-Length"]) == length, (method, conditions)
                            assert method == "HEAD" or answer.read() == PHOTO[size - length:], conditions
                with download(port, photo, ana, Range=f"bytes={size}-") as beyond:
                    assert beyond.status == 416, beyond.status
                print("every answer for one photo carries one ETag", flush=True)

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
                    with download(port, photo, ana, Range="bytes=0-9") as partial:
                        assert partial.status == 503, partial.status
                finally:
                    gate.edit_body = None
                with download(port, photo, ana) as response:
                    assert response.read() == PHOTO
                print("a damaged photo ended as an incomplete response", flush=True)

            def cut_photo():
                offset = len(gate.observe())
                gate.cut_next = is_photo
                with download(port, photo, ana) as response:
                    assert response.read() == PHOTO, "a photo that S3 cut arrived damaged"
                whole, rest = [event for event in gate.observe()[offset:] if is_photo(event["path"])]
                headers = {name.lower(): value for name, value in rest["headers"].items()}
                assert headers["range"] == f"bytes={whole['cut_at']}-{len(PHOTO) - 1}", headers
                assert headers["if-match"], "the rest could come from another photo"
                print("a photo that S3 cut halfway arrived whole", flush=True)

            def status_of(file, cookie):
                with download(port, file, cookie) as response:
                    return response.status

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
                late = app.upload_private(port, HOST, ana, "late.bin", PHOTO)
                with held(gate, lambda path: urlsplit(path).path.endswith("/" + late), "before"):
                    unopened = pool.submit(status_of, late, ana)
                    assert gate.reached.wait(TIMEOUT), "the download never reached S3"
                    app.runtime_call(port, HOST, ana, "files_delete", {"fileId": late})
                assert unopened.result(TIMEOUT) == 404
                print("a photo deleted before S3 opened it is refused", flush=True)
                pending = app.upload_private(port, HOST, bea, "pending.bin", PHOTO)
                opened, answered = threading.Event(), threading.Event()

                def answer_later(path, body):
                    if urlsplit(path).path.endswith("/" + pending):
                        opened.set()
                        answered.wait(TIMEOUT)
                    return body

                gate.edit_body = answer_later
                try:
                    unopened = pool.submit(status_of, pending, bea)
                    assert opened.wait(TIMEOUT), "the download never reached S3"
                    with held(gate, lambda path: urlsplit(path).path.endswith("/data/head"), "before", method="PUT"):
                        deletion = pool.submit(app.runtime_call, port, HOST, bea, "files_delete", {"fileId": pending})
                        assert gate.reached.wait(TIMEOUT), "the deletion never reached S3"
                        answered.set()
                        assert not wait([unopened], timeout=.5).done, "a download answered from an unconfirmed deletion"
                    deletion.result(TIMEOUT)
                    assert unopened.result(TIMEOUT) == 404
                finally:
                    answered.set()
                    gate.edit_body = None
                print("a download waits until S3 confirms a deletion", flush=True)

            def is_installation_head(path):
                return urlsplit(path).path.endswith("/installation/head")

            def installation_check_expired():
                answered = [e["finished"] for e in gate.observe() if is_installation_head(e["path"]) and "finished" in e]
                return time.monotonic() - max(answered) > WINDOW + .2

            def checks_overlap(host):
                time.sleep(WINDOW + .2)
                installation.wait(installation_check_expired, "background checks kept the installation fresh")
                offset = len(gate.observe())
                with held(gate, is_installation_head, "before"):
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

            def lost_early_checks():
                time.sleep(WINDOW + .2)
                lost = set()

                def first_check(path):
                    return is_app_head(path) and path not in lost and not lost.add(path)

                with held(gate, first_check, "before"):
                    started = time.monotonic()
                    assert saved() == ["during", "first"]
                    waited = time.monotonic() - started
                assert len(lost) >= 2, lost
                assert waited < .5 * HEAD_TIMEOUT, f"a lost early check held the request for {waited:.1f} s"
                print(f"a request answered in {waited:.1f} s after S3 lost the early checks", flush=True)

            def slow_heads():
                time.sleep(WINDOW + .2)
                with held(gate, is_app_head, "before"):
                    started = time.monotonic()
                    refused = refusal(saved)
                    waited = time.monotonic() - started
                assert refused and refused.startswith("HTTP 503"), refused
                assert waited < (SERIAL_HEAD_CHECKS + .5) * HEAD_TIMEOUT, f"the early check lengthened an outage to {waited:.1f} s"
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
            photo_conditions()
            cut_photo()
            damaged_photo()
            access_during_download()
            checks_overlap(HOST)
            claim_domain()
            checks_overlap(DOMAIN)
            lost_early_checks()
            slow_heads()
            save_after_a_pause()


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
