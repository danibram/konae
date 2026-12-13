"""Reopen an enrolled publication with no local dist folder or upload cache."""
import os
import sys
import tempfile
from pathlib import Path
from urllib.error import HTTPError

from support import app, assertions, fixtures, installation
from support.fixtures import HOST as host
from support.s3 import S3Gate

alpha = "startup_idle_alpha"


def main(binary, root, gate):
    env = fixtures.storage(root, gate.endpoint)
    with installation.server(binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1",
                                   KONAE_STORAGE_PUBLISHED_BUILDS="*")) as (port, _):
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner, css=True, private_beta=True, unused=100)
        _, session = app.app_account(port, host, app.ACCOUNTS[0])
        private = app.upload_private(port, host, session, "test.txt", b"private")
        page, page_headers = app.app_request(port, host, "/")
        css, headers = app.app_request(port, host, "/site.css")
        assert css == b"/* startup_idle_alpha */"
    dist = root / "apps" / alpha / "dist"
    dist.rename(root / "withheld")
    start = len(gate.observe())
    with installation.server(binary, env) as (port, _):
        assert len([e for e in gate.observe()[start:] if "/sources/" in e["path"]]) <= 1
        offset = len(gate.observe())
        actual, response = app.app_request(port, host, "/site.css")
        events = gate.observe()[offset:]
        assert actual == css
        for key in ("ETag", "Cache-Control", "Content-Type", "Content-Security-Policy"):
            assert response.get(key) == headers.get(key), key
        assert not dist.exists(), "A CSS request materialized the build"
        assert not fixtures.app_head_gets(events)
        assert not any("/app-data/" in e["path"] or "/app-cuts/" in e["path"] or private in e["path"] for e in events)
        assert sum("/sources/" in e["path"] for e in events) == 2, events
        manifest = next(e["path"] for e in events if "/sources/" in e["path"])
        offset = len(gate.observe())
        body, head = app.app_request(port, host, "/site.css", method="HEAD")
        assert not body and int(head["Content-Length"]) == len(css)
        try:
            app.app_request(port, host, "/site.css", extra_headers={"If-None-Match": headers["ETag"]})
        except HTTPError as error:
            assert error.code == 304 and error.headers["ETag"] == headers["ETag"]
        else:
            raise AssertionError("ETag did not match")
        assert [e["path"] for e in gate.observe()[offset:] if "/sources/" in e["path"]] == [manifest, manifest]
        offset = len(gate.observe())
        actual, response = app.app_request(port, host, "/", extra_headers={"Sec-Fetch-Dest": "document"})
        assert actual == page
        for key in ("ETag", "Cache-Control", "Content-Type", "Content-Security-Policy"):
            assert response.get(key) == page_headers.get(key), key
        events = gate.observe()[offset:]
        assert not dist.exists() and not fixtures.app_head_gets(events)
        assert sum("/sources/" in e["path"] for e in events) == 2, events
        assert not any(private in e["path"] for e in events)
        assert not list((root / "apps" / alpha / "data/files").glob("*.blob"))
        assert app.app_request(port, host, "/_konae/files/" + private, cookie=session)[0] == b"private"
        assert (dist / "index.html").read_bytes() == (root / "withheld/index.html").read_bytes()
        assert len(list(dist.glob("unused-*.css"))) == 100
        try:
            denied = app.app_request(port, fixtures.SLEEPER, "/site.css")[0]
        except HTTPError as error:
            assert error.code in (401, 403, 404)
        else:
            assert b"/* startup_idle_beta */" not in denied and b"Sign in" in denied
        usage = root / "apps" / alpha / "data/usage.sqlite"
        query = "SELECT sum(count) FROM usage_daily WHERE kind='page_view' AND name='index.html'"
        installation.wait(lambda: installation.number(usage, query) == 1, "missing deferred page view", 10)
    folder = dist.stat().st_ino
    previous = set((root / ".s3-app-quarantine").glob(alpha + "-*"))
    for _ in range(3):
        with installation.server(binary, dict(env, KONAE_STORAGE_CACHE_BYTES="0")) as (port, _):
            assertions.assert_signed_out(port, host, session)
            _, session = app.app_login(port, host, app.ACCOUNTS[0])
            assert assertions.entries(port, session) == []
        assert dist.stat().st_ino == folder
        assert set((root / ".s3-app-quarantine").glob(alpha + "-*")) == previous
    print("Served HTML and CSS on demand and kept the build across three uncached SQLite restarts.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        main(Path(sys.argv[1]).resolve(strict=True), Path(tmp), gate)
