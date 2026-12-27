"""Rehearse a Konae upgrade and rollback in an empty with-minio.py laboratory."""
import argparse
import hashlib
import json
import os
import runpy
import tempfile
import time
from pathlib import Path
from urllib.error import HTTPError

from support import app, assertions, fixtures, installation
from support.history import cli

HERE = Path(__file__).resolve().parent
HOST, OTHER = fixtures.HOST, fixtures.SLEEPER
# The Kernel before 0.29.0 saved this spelling, and a newer one still reads it.
CLOSED, CLOSED_HOST = "startup_idle_closed", "startup-idle-closed.localhost"
DELETED = "startup_idle_deleted"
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
            return app.app_request(port, fixtures.APP_HOST, path)[0]
        assert sha(get("/")) == digest
        for tab in ("previous", "next"):
            assert get(f"/assets/{tab}.js") == tab.encode()
        assert proc.poll() is None
        assertions.assert_page(port)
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


def next_point(port, previous=None):
    def fresh():
        reports = installation.complete(port) or []
        return next((r["lastCopyId"] for r in reports
                     if r["kind"] == "points" and r["lastCopyId"] != previous), None)
    return installation.wait(fresh, "no new restore point", 60)


def delete_written_app(port, owner):
    fixtures.seed_apps(port, owner, [DELETED])
    host = DELETED.replace("_", "-") + ".localhost"
    session = app.app_account(port, host, app.ACCOUNTS[0])[1]
    app.runtime_call(port, host, session, "entries.add", {"key": "last", "body": "last", "fileId": "last"})
    app.call(port, fixtures.APP_HOST, "project_delete",
             {"projectId": DELETED, "name": "Idle startup fixture 1"}, owner, owner=True)


def scenario(args, work, report):
    data = work / "data"
    data.mkdir()
    editor_build(work, "next")
    install(editor_build(work, "previous"), work / "editor")
    env = fixtures.storage(data, os.environ["KONAE_TEST_S3_ENDPOINT"])
    env["KONAE_EDITOR_DIR"] = str(work / "editor")
    if args.image:
        env.update(KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0")
        report.update(leaseSeconds=60, idleSeconds=0)
    rows = []
    restore_before_rollback = False
    steps = [("baseline", args.previous), ("candidate", args.candidate), ("rollback", args.previous)]
    for phase, binary in steps:
        result = {"phase": phase, "ok": False}
        if args.image:
            result["image"] = os.environ["CANDIDATE_IMAGE" if phase == "candidate" else "PREVIOUS_IMAGE"]
        else:
            result["sha256"] = sha(binary.read_bytes())
        report["steps"].append(result)
        boot = dict(env, KONAE_STORAGE_BOOTSTRAP="1") if not rows else env
        swept = None
        if phase == "rollback" and restore_before_rollback:
            boot = dict(env, KONAE_COPY_INTERVAL_SECONDS="2", KONAE_STORAGE_SWEEP_SECONDS="2")
            ledger = data / ".points"
            if ledger.exists():
                ledger.rename(work / "candidate-points")
            swept = ledger / "condemned" / f"{DELETED}.json"
        start = time.monotonic()
        with installation.server(binary, boot) as (port, proc):
            result["startupMs"] = round((time.monotonic() - start) * 1000)
            if not rows:
                owner = fixtures.create_owner(port)
                fixtures.seed_two_apps(port, owner)
                fixtures.seed_apps(port, owner, [CLOSED], signup={"mode": "closed", "allowlist": []})
                pages = {}
                for host in (HOST, OTHER, CLOSED_HOST):
                    body = app.app_request(port, host, "/")[0]
                    assert host.split(".")[0].replace("-", "_").encode() in body
                    pages[host] = sha(body)
                for email in app.ACCOUNTS:
                    app.app_account(port, HOST, email)
                reply, _ = installation.request(port, "/_konae/mcp", {
                    "jsonrpc": "2.0", "id": 1, "method": "initialize"}, {"Host": HOST})
                version = reply["result"]["serverInfo"]["version"]
                result["version"] = version
                restore_before_rollback = args.previous != args.candidate and (version.startswith("0.30.") or version == "0.31.0")
            if rows:
                try:
                    preserved = assertions.entries(port, session)
                except AssertionError as error:
                    if "authentication-required" not in str(error):
                        raise
                    result["sessionPreserved"] = False
                else:
                    assert preserved == rows
                    result["sessionPreserved"] = True
            session, second = [app.app_login(port, HOST, email)[1] for email in app.ACCOUNTS]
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
                private = app.upload_private(port, HOST, session, "test.txt", b"private")
            assert app.app_request(port, HOST, "/_konae/files/" + private, cookie=session)[0] == b"private"
            try:
                app.app_request(port, HOST, "/_konae/files/" + private, cookie=second)
            except HTTPError as error:
                assert error.code in (403, 404)
            else:
                raise AssertionError("a second account read a private file")
            change = {"key": phase, "body": phase, "fileId": private}
            for _ in range(2):
                app.runtime_call(port, HOST, session, "entries.add", change)
            rows.append({"idempotency_key": phase, "body": phase, "file_id": private})
            assert assertions.entries(port, session) == rows
            assert assertions.entries(port, second) == []
            result["confirmed"] = len(rows)
            if phase == "candidate":
                if restore_before_rollback:
                    delete_written_app(port, owner)
                # A new copy of the closed app, so the rollback opens one the candidate wrote.
                app.call(port, fixtures.APP_HOST, "module_set",
                         {"projectId": CLOSED, "module": "calls", "on": True}, owner, owner=True)
            if swept is not None:
                def swept_after_rollback():
                    return installation.complete(port) and swept.exists()
                installation.wait(swept_after_rollback, "rollback never swept the deleted app", 60)
                result["sweptDeletedApp"] = True
            stop = time.monotonic()
        result["shutdownMs"] = round((time.monotonic() - stop) * 1000)
        if phase == "candidate":
            result["restartPreserved"] = False
            restart = dict(env, KONAE_COPY_INTERVAL_SECONDS="2") if restore_before_rollback else env
            with installation.server(binary, restart) as (port, _):
                assert assertions.entries(port, session) == rows
                assert assertions.entries(port, second) == []
                assert app.app_request(port, HOST, "/_konae/files/" + private, cookie=session)[0] == b"private"
                result["restartPreserved"] = True
                if restore_before_rollback:
                    point = next_point(port, next_point(port))
            if restore_before_rollback:
                cli(binary, env, "restore", "--verify-only", "--copy", point)
                cli(binary, env, "restore", "--copy", point)
                result["rollbackPoint"] = point
        result["ok"] = True
    report["requiresSignIn"] = [step["phase"] for step in report["steps"]
                                if step.get("sessionPreserved") is False]
    if not args.image:
        dist = data / "apps/startup_idle_alpha/dist"
        if dist.exists():
            dist.rename(work / "withheld")
        with installation.server(args.previous, env) as (port, _):
            # From 0.30 on, a new installation serves a missing build from the bucket.
            enrollment = json.loads((data / ".s3-storage-enrollment").read_text())
            served = enrollment["version"] >= 2
            diagnosis = verification["diagnose"](probes(port, pages))
            assert [r["ok"] for r in diagnosis["checks"]] == [True, served, True, True], diagnosis
            report["missingBuild"] = "served from the bucket" if served else "detected"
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
