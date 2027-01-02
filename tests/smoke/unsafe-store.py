"""Refuse S3 stores that accept a conditional write they had to reject."""
from contextlib import contextmanager
from hashlib import md5
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Lock, Thread
import time
from urllib.parse import parse_qs, unquote, urlsplit
from xml.sax.saxutils import escape

from support import app, fixtures, installation

BUCKET = "konae-test"
REFUSAL = "accepted a conditional write that it had to reject"


@contextmanager
def s3_store(conditions):
    objects, lock, writing = {}, Lock(), set()

    class Store(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        disable_nagle_algorithm = True

        def log_message(self, *_):
            pass

        def answer(self, status, body=b"", **headers):
            self.send_response(status)
            for name, value in headers.items():
                self.send_header(name.replace("_", "-"), value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)

        def key(self):
            return unquote(urlsplit(self.path).path).removeprefix(f"/{BUCKET}").removeprefix("/")

        def allows(self, key):
            current = objects.get(key)
            etag = f'"{md5(current).hexdigest()}"' if current is not None else None
            wanted = self.headers.get("If-Match")
            replaces = wanted is None or wanted == etag or conditions == "create-only"
            return replaces and (self.headers.get("If-None-Match") is None or etag is None)

        def put_alone(self, key, body):
            with lock:
                overlaps = key in writing
                writing.add(key)
            if overlaps:
                return self.answer(429, b"<Error><Code>TooManyRequests</Code></Error>")
            try:
                time.sleep(.02)
                allowed = self.allows(key)
                if allowed:
                    objects[key] = body
            finally:
                writing.discard(key)
            self.answer_put(allowed, body)

        def answer_put(self, allowed, body):
            if allowed:
                self.answer(200, ETag=f'"{md5(body).hexdigest()}"')
            else:
                self.answer(412, b"<Error><Code>PreconditionFailed</Code></Error>")

        def do_PUT(self):
            key, body = self.key(), self.rfile.read(int(self.headers.get("Content-Length", "0")))
            if conditions in ("throttled", "create-only"):
                return self.put_alone(key, body)
            if conditions == "enforced":
                with lock:
                    allowed = self.allows(key)
                    if allowed:
                        objects[key] = body
            else:
                allowed = conditions == "ignored" or self.allows(key)
                if allowed:
                    time.sleep(.05 if conditions == "raced" else 0)
                    objects[key] = body
            self.answer_put(allowed, body)

        def do_GET(self):
            key = self.key()
            if not key:
                return self.list_objects()
            body = objects.get(key)
            if body is None:
                return self.answer(404, b"<Error><Code>NoSuchKey</Code></Error>")
            etag = f'"{md5(body).hexdigest()}"'
            wanted = self.headers.get("Range")
            if wanted is None:
                return self.answer(200, body, ETag=etag)
            first, last = wanted.removeprefix("bytes=").split("-")
            part = body[int(first):int(last or len(body)) + 1]
            self.answer(206, part, ETag=etag, Content_Range=f"bytes {first}-{int(first) + len(part) - 1}/{len(body)}")

        do_HEAD = do_GET

        def do_DELETE(self):
            objects.pop(self.key(), None)
            self.answer(204)

        def list_objects(self):
            prefix = parse_qs(urlsplit(self.path).query).get("prefix", [""])[0]
            found = {key: len(body) for key, body in sorted(objects.items()) if key.startswith(prefix)}
            contents = "".join(f"<Contents><Key>{escape(key)}</Key><LastModified>2026-01-01T00:00:00.000Z</LastModified>"
                               f"<Size>{size}</Size></Contents>" for key, size in found.items())
            self.answer(200, (f"<ListBucketResult><KeyCount>{len(found)}</KeyCount><IsTruncated>false</IsTruncated>"
                              f"{contents}</ListBucketResult>").encode(), Content_Type="application/xml")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Store)
    Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield f"http://127.0.0.1:{server.server_port}", objects
    finally:
        server.shutdown()
        server.server_close()


def files(root):
    return sorted(str(path.relative_to(root)) for path in root.rglob("*") if path.is_file())


def refused(binary, env, *command):
    try:
        done = subprocess.run([binary, *command], env=dict(env, KONAE_KERNEL_PORT="0"),
                              capture_output=True, text=True, timeout=10)
    except subprocess.TimeoutExpired as running:
        raise AssertionError(f"Konae kept running on an unsafe store: {running.stderr}") from None
    assert done.returncode != 0 and REFUSAL in done.stderr, (done.returncode, done.stdout, done.stderr)


def main(binary, tmp):
    root = tmp / "home"
    root.mkdir()
    disk = {name: value for name, value in fixtures.storage(root, "http://127.0.0.1:1").items()
            if not name.startswith("KONAE_STORAGE_")}
    with installation.server(binary, disk) as (port, _):
        owner = fixtures.create_owner(port)
    before = files(root)
    for conditions in ("ignored", "raced", "create-only"):
        with s3_store(conditions) as (endpoint, objects):
            env = dict(fixtures.storage(root, endpoint), KONAE_STORAGE_BOOTSTRAP="1")
            refused(binary, env)
            refused(binary, env, "files-migrate", "--to", "s3")
            legacy = app.durability_settings(disk, bootstrap=True, endpoint=endpoint)
            refused(binary, legacy)
            refused(binary, {name: value for name, value in legacy.items() if name != "KONAE_DURABILITY_BOOTSTRAP"},
                    "storage-convert")
            assert not objects, f"The refused store kept {sorted(objects)}."
        assert files(root) == before, f"The refusal changed the installation: {set(files(root)) ^ set(before)}"
        print(f"Refused a store whose conditions are {conditions} and changed nothing.")
    with installation.server(binary, disk) as (port, _):
        assert app.call(port, fixtures.APP_HOST, "session_inspect", {}, owner, owner=True)["can"]["publish"]
    print("The installation still opens on disk.")
    for conditions in ("enforced", "throttled"):
        fresh = tmp / conditions
        fresh.mkdir()
        with s3_store(conditions) as (endpoint, objects):
            env = dict(fixtures.storage(fresh, endpoint), KONAE_STORAGE_BOOTSTRAP="1")
            with installation.server(binary, env) as (port, _):
                fixtures.create_owner(port)
            assert "installation/head" in objects and not [key for key in objects if "/condition-probes/" in key]
        print(f"Started on a store whose conditions are {conditions}.")


if __name__ == "__main__":
    os.environ.update(KONAE_TEST_S3_BUCKET=BUCKET, KONAE_TEST_S3_ACCESS_KEY="synthetic", KONAE_TEST_S3_SECRET_KEY="synthetic")
    with tempfile.TemporaryDirectory() as tmp:
        main(str(Path(sys.argv[1]).resolve(strict=True)), Path(tmp))
