"""Rehearse a Konae upgrade and rollback in an empty with-minio.py laboratory."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import tempfile
import time
from urllib.error import HTTPError

HERE = Path(__file__).resolve().parent
restart = runpy.run_path(str(HERE / "durable-restart.py"))
app, cut, fixture = (restart[key] for key in ("app", "cut", "fixture"))
HOST, OTHER = restart["HOST"], restart["SLEEPER"]
install = runpy.run_path(str(HERE.parents[1] / "ops/install-editor.py"))["install"]
verification = runpy.run_path(str(HERE.parents[1] / "ops/verify-deployment.py"))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def editor_build(work, version):
    root = work / version
    (root / "assets").mkdir(parents=True)
    (root / "assets" / f"{version}.js").write_text(version)
    (root / "index.html").write_text(f'<script src="/assets/{version}.js"></script>')
    inventory = {p.relative_to(root).as_posix(): sha(p.read_bytes()) for p in root.rglob("*") if p.is_file()}
    (root / "editor-sha256.json").write_text(json.dumps(inventory))
    return root


def switch_editor(work, port, proc):
    active = work / "editor"
    for version in ("next", "previous"):
        digest = install(work / version, active)
        def get(path):
            return app["app_request"](port, fixture["APP_HOST"], path)[0]
        assert sha(get("/")) == digest
        for tab in ("previous", "next"):
            assert get(f"/assets/{tab}.js") == tab.encode()
        assert proc.poll() is None
        restart["assert_page"](port)
    (work / "next/assets/previous.js").write_bytes(b"changed")
    try:
        install(work / "next", active)
    except ValueError:
        assert sha(get("/")) == digest
    else:
        raise AssertionError("an old asset was overwritten")


def probes(port, pages):
    base = f"http://127.0.0.1:{port}"
    return [{"name": "process", "url": base + "/_konae/health", "kind": "health"}] + [
        {"name": host, "url": base + "/", "host": host, "kind": "page", "sha256": digest}
        for host, digest in pages.items()]


def scenario(args, work, report):
    data = work / "data"
    data.mkdir()
    editor_build(work, "next")
    install(editor_build(work, "previous"), work / "editor")
    env = dict(os.environ, **cut["setting"](data))
    env.update(KONAE_DOMAIN="localhost", KONAE_PUBLIC_ORIGIN="http://app.localhost",
               KONAE_STORAGE_SECRET="synthetic durable startup fixture key",
               KONAE_SETUP_KEY=app["SETUP_KEY"], KONAE_STORAGE_LEASE_SECONDS="15",
               KONAE_EDITOR_DIR=str(work / "editor"), RUST_MIN_STACK="16777216")
    for key in ("ENDPOINT", "BUCKET", "ACCESS_KEY", "SECRET_KEY"):
        env["KONAE_STORAGE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]
    if not env["KONAE_STORAGE_S3_ENDPOINT"].startswith("http://127.0.0.1:"):
        raise ValueError("use with-minio.py")
    rows = []
    steps = [("baseline", args.previous), ("candidate", args.candidate), ("rollback", args.previous)]
    for phase, binary in steps:
        result = {"phase": phase, "ok": False}
        if args.image:
            result["image"] = os.environ["CANDIDATE_IMAGE" if phase == "candidate" else "PREVIOUS_IMAGE"]
        else:
            result["sha256"] = sha(binary.read_bytes())
        report["steps"].append(result)
        boot = dict(env, KONAE_STORAGE_BOOTSTRAP="1") if not rows else env
        start = time.monotonic()
        with cut["server"](binary, boot) as (port, proc):
            result["startupMs"] = round((time.monotonic() - start) * 1000)
            if not rows:
                _, headers = cut["request"](port, "/_konae/owner/signup", {
                    "email": app["OWNER_EMAIL"], "password": app["OWNER_PASSWORD"],
                    "setupKey": app["SETUP_KEY"]}, {"Host": fixture["APP_HOST"]})
                owner = headers["Set-Cookie"].split(";")[0]
                assert app["call"](port, fixture["APP_HOST"], "session_inspect", {}, owner, owner=True)["can"]["publish"]
                fixture["seed_two_apps"](port, owner)
                pages = {}
                for host in (HOST, OTHER):
                    body = app["app_request"](port, host, "/")[0]
                    assert host.split(".")[0].replace("-", "_").encode() in body
                    pages[host] = sha(body)
                for email in app["ACCOUNTS"]:
                    app["app_account"](port, HOST, email)
            session, second = [app["app_login"](port, HOST, email)[1] for email in app["ACCOUNTS"]]
            os.environ["UPGRADE_TEST_COOKIE"] = session
            checks = probes(port, pages)
            checks.append({"kind": "query", "name": "confirmed rows", "host": HOST,
                           "url": f"http://127.0.0.1:{port}/_konae/mcp", "action": "entries.mine",
                           "cookieEnv": "UPGRADE_TEST_COOKIE", "expected": rows})
            result["verification"] = verification["verify"](checks)
            assert result["verification"]["ok"], result["verification"]
            if phase == "candidate" and not args.image:
                switch_editor(work, port, proc)
            if not rows:
                private = app["upload_private"](port, HOST, session, "test.txt", b"private")
            assert app["app_request"](port, HOST, "/_konae/files/" + private, cookie=session)[0] == b"private"
            try:
                app["app_request"](port, HOST, "/_konae/files/" + private, cookie=second)
            except HTTPError as error:
                assert error.code in (403, 404)
            else:
                raise AssertionError("a second account read a private file")
            change = {"key": phase, "body": phase, "fileId": private}
            for _ in range(2):
                app["runtime_call"](port, HOST, session, "entries.add", change)
            rows.append({"idempotency_key": phase, "body": phase, "file_id": private})
            assert restart["entries"](port, session) == rows
            assert restart["entries"](port, second) == []
            result["confirmed"] = len(rows)
            stop = time.monotonic()
        result["shutdownMs"] = round((time.monotonic() - stop) * 1000)
        result["ok"] = True
    if not args.image:
        dist = data / "apps/startup_idle_alpha/dist"
        dist.rename(work / "withheld")
        with cut["server"](args.previous, env) as (port, _):
            negative = verification["diagnose"](probes(port, pages))
            assert [r["ok"] for r in negative["checks"]] == [True, False, True], negative
            report["missingBuildDetected"] = True
    report["ok"] = True


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without Python optimization")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--image", action="store_true")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    args.previous, args.candidate = args.previous.resolve(strict=True), args.candidate.resolve(strict=True)
    report = {"ok": False, "steps": []}
    try:
        with tempfile.TemporaryDirectory() as tmp:
            scenario(args, Path(tmp), report)
    finally:
        args.report.write_text(json.dumps(report, indent=2) + "\n")
