"""Run under with-rustfs.py. Clinic mode reads only the two source declarations."""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.error import HTTPError

from support import app, fixtures, installation
from support.s3 import S3Gate


def command(binary, env, *args, refused=False):
    result = subprocess.run([binary, *args], env=env, capture_output=True, timeout=100, text=True)
    assert (result.returncode != 0) == refused, (args, result.stderr[-1900:], result.stdout[-800:])
    return result.stdout.strip()


def clinic_build(source):
    files = {key: (source / key).read_text() for key in ("schema.sql", "actions.json")}
    fixture = app.published_build

    def build(functions):
        payload = fixture(functions)
        payload["project"]["files"].update(files)
        return payload

    app.published_build = build
    return json.loads(files["actions.json"])["actions"]


def run(binary, previous, clinic, duration):
    assert os.environ["KONAE_TEST_S3_BUCKET"] == "konae-test"
    actions = clinic_build(clinic) if clinic else None
    host = fixtures.SLEEPER
    email = app.ACCOUNTS[1]
    expected = {}
    blocked = "suspended@recovery.test"
    late = "during-review@recovery.test"

    def deny_login(port, recipient, codes):
        try:
            app.app_login(port, fixtures.HOST, recipient)
        except HTTPError as exc:
            assert exc.code in codes, exc.code
        else:
            raise AssertionError("Unexpected account access")

    def invoke(port, cookie, action_name, **params):
        return app.call(port, host, "actions_invoke", {"name": action_name, "input": params}, cookie)

    def write(port, cookie, name):
        transfer = app.upload(port, host, cookie, name.encode())
        try:
            blob = app.runtime_call(port, host, cookie, "files_upload", {
                "transferId": transfer, "name": name + ".txt", "type": "text/plain", "visibility": "private",
            })["id"]
        finally:
            app.runtime_call(port, host, cookie, "transfer_cancel", {"transferId": transfer})
        if actions:
            if not expected:
                invoke(port, cookie, "profiles.join", display="TEST")
            fields = {b["key"]: "test" for b in actions["patients.create"]["bindings"] if b["source"] == "input"}
            fields.update(name=name, defaultContact="1", birthdate="1980-01-01", birthdateYear="1980")
            invoke(port, cookie, "patients.create", **fields)
        else:
            invoke(port, cookie, "entries.add", key=name, fileId=blob, body=name)
        expected[name] = blob

    def verify(port):
        try:
            user, cookie = app.app_login(port, host, email)
        except HTTPError as error:
            raise AssertionError(error.read().decode()[:900]) from error
        assert user == uid
        assert fixtures.APPS[1].encode() in app.app_request(port, host, "/", cookie=cookie)[0]
        if actions:
            me, = invoke(port, cookie, "profiles.me")
            assert me["display"] == "TEST"
            for index, name in enumerate(expected, 1):
                row, = invoke(port, cookie, "patients.get", id=index)
                assert row["name"] == name and row["id"] == index
        else:
            assert {row["body"]: row["file_id"] for row in invoke(port, cookie, "entries.mine")} == expected
        for name, blob in expected.items():
            path = "/_konae/files/" + blob
            assert app.app_request(port, host, path, cookie=cookie)[0] == name.encode()
            try:
                payload, _ = app.app_request(port, host, path)
                assert payload != name.encode()
            except HTTPError as exc:
                assert exc.code in (401, 403, 404)
        assert app.app_login(port, fixtures.HOST, app.ACCOUNTS[0])[0] == other
        return cookie

    with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        root = Path(work)
        origin = fixtures.storage(root / "old", gate.endpoint)
        authority = root / "authority"
        authority.mkdir()
        origin["KONAE_STORAGE_AUTHORITY_DIR"] = str(authority)
        disk = root / "disk"
        env = dict(origin, KONAE_DATA_DIR=str(disk), KONAE_STORAGE_MODE="disk-async",
                   KONAE_STORAGE_S3_SCOPE="all", KONAE_STORAGE_SYNC_SECONDS="2")
        with installation.server(previous, dict(origin, KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_PUBLISHED_BUILDS="*")) as (port, _):
            owner = fixtures.create_owner(port)
            fixtures.seed_two_apps(port, owner, private_beta=True)
            suspended, _ = app.app_account(port, fixtures.HOST, blocked)
            next_user, _ = app.app_account(port, fixtures.HOST, late)
            other, _ = app.app_account(port, fixtures.HOST, app.ACCOUNTS[0])
            uid, session = app.app_account(port, host, email)
            write(port, session, "before")
            verify(port)
            command(binary, origin, "storage-migrate", "to-disk", disk, "all", refused=True)
        print("synchronous seed verified")
        (root / "old/apps" / fixtures.APPS[1] / "dist").rename(root / "withheld")
        gate.arm(lambda p: True, "unavailable", method=None)
        command(binary, origin, "storage-migrate", "to-disk", disk, "all", refused=True)
        assert not (disk / "konae.sqlite").exists()
        gate.open()
        command(binary, origin, "storage-migrate", "to-disk", disk, "all")
        gate.arm(lambda p: True, "unavailable", method=None)
        command(binary, env, "storage-migrate", "activate", refused=True)
        assert (disk / ".restore-disk-pending").exists()
        gate.open()
        command(binary, env, "storage-migrate", "activate")
        first = json.loads(command(binary, env, "storage-migrate", "status"))
        assert first["state"] == "confirmed"
        command(binary, dict(env, KONAE_STORAGE_S3_SCOPE="assets"), "storage-migrate", "status", refused=True)
        gate.arm(lambda p: True, "unavailable", method=None)
        start = time.monotonic()
        cutoff = len(gate.observe())
        with installation.server(binary, env) as (port, proc):
            app.call(port, fixtures.APP_HOST, "app_user_suspend", {
                "projectId": fixtures.APPS[0], "userId": suspended}, owner, owner=True)
            users = app.call(port, fixtures.APP_HOST, "app_users_list", {
                "projectId": fixtures.APPS[0], "state": "suspended"}, owner, owner=True)
            assert [v["userId"] for v in users["users"]] == [suspended]
            deny_login(port, blocked, (401, 403))
            project = fixtures.APPS[1]
            def owner_call(name, **params):
                return app.call(port, fixtures.APP_HOST, name, {"projectId": project, **params}, owner, owner=True)
            version = owner_call("project_inspect")["sourcesRevision"]
            draft = {"format": "delta", "metadata": {
                "name": "Private saved draft", "slug": project.replace("_", "-"), "directories": [],
                "manifest": {"version": 1, "visibility": "private"}, "updatedAt": int(time.time() * 1000)},
                "files": {"draft-only.txt": "unpublished change"}, "removedPaths": []}
            transfer = app.upload(port, fixtures.APP_HOST, owner, json.dumps(draft).encode(), project)
            owner_call("project_sources_save", transferId=transfer, expectedRevision=version)
            assert owner_call("project_inspect")["sourcesRevision"] == version + 1
            app.call(port, fixtures.APP_HOST, "transfer_cancel", {"transferId": transfer}, owner, owner=True)
            write(port, verify(port), "offline")
            verify(port)
            proc.kill()
            proc.wait()
        print("offline write verified, killed kernel")
        with installation.server(binary, env) as (port, _):
            write(port, verify(port), "restart")
            verify(port)

            def status():
                return json.loads(command(binary, env, "storage-migrate", "status"))

            installation.wait(lambda: status()["state"] == "retrying", "expected a failed replica attempt", 60)
            print("offline restart verified")
            deny_login(port, blocked, (401, 403))
            while time.monotonic() - start < duration:
                time.sleep(max(0, min(20, duration - (time.monotonic() - start))))
                write(port, verify(port), f"cut-{len(expected)}")
            verify(port)
            attempts = gate.observe()[cutoff:]
            assert attempts and all(e.get("status") == 503 for e in attempts)
            assert all("disk-v1" in e["path"] for e in attempts)
            print("outage seconds", round(time.monotonic() - start, 1), "failed calls", len(attempts))
            last = int(time.time() * 1000)
            gate.open()
            installation.wait(lambda: status()["state"] == "confirmed" and status()["point"]["cutAt"] >= last, "replica did not recover", 100)
            report = status()
            verify(port)
        print("replication caught up", report["point"]["files"])
        older = dict(env, KONAE_DATA_DIR=str(root / "older"))
        command(binary, older, "storage-migrate", "restore", first["repository"], first["point"]["id"])
        with installation.server(binary, older) as (port, _):
            deny_login(port, app.ACCOUNTS[0], (503,))
        gate.arm(lambda path: "/collectors/" in path, "after")
        with installation.server(binary, env) as (port, proc):
            app.call(port, fixtures.APP_HOST, "app_user_suspend", {
                "projectId": fixtures.APPS[0], "userId": next_user}, owner, owner=True)
            deny_login(port, late, (401, 403))

            def listener_closed():
                with socket.socket() as sock:
                    return sock.connect_ex(("127.0.0.1", port)) != 0

            try:
                assert gate.reached.wait(15), "S3 did not receive the collector reservation"
                proc.terminate()
                installation.wait(listener_closed, "the server kept accepting connections", 10)
            finally:
                gate.open()
            assert proc.wait(timeout=10) == 0
        command(binary, older, "reconcile", "--without-record", refused=True)
        command(binary, older, "reconcile", "--from", authority, "--reviewed-access")
        with installation.server(binary, older) as (port, _):
            deny_login(port, blocked, (401, 403))
            deny_login(port, late, (401, 403))
            assert app.app_login(port, fixtures.HOST, app.ACCOUNTS[0])[0] == other
        print("pre-suspension point held, replayed both suspensions including one during review")
        restored = dict(env, KONAE_DATA_DIR=str(root / "restored"))
        command(binary, restored, "storage-migrate", "restore", report["repository"], report["point"]["id"])
        assert (root / "restored/recovery-hold.json").exists()
        assert (root / "restored/apps" / project / "app/draft-only.txt").read_text() == "unpublished change"
        command(binary, restored, "reconcile", "--from", authority, "--reviewed-access")
        with installation.server(binary, restored) as (port, _):
            verify(port)
        print("remote restore verified")
        reverse = root / "reverse"
        command(binary, env, "storage-migrate", "stage-s3", reverse, refused=True)
        command(binary, restored, "storage-migrate", "stage-s3", reverse)
        subprocess.run(["mc", "mb", "lab/konae-return"], check=True, capture_output=True)
        back = dict(origin, KONAE_STORAGE_S3_BUCKET="konae-return", KONAE_DATA_DIR=str(reverse))
        boot = dict(back, KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_PUBLISHED_BUILDS="*")
        command(binary, dict(boot, KONAE_STORAGE_S3_BUCKET="konae-test"), "storage-migrate", "to-s3", refused=True)
        command(binary, boot, "storage-migrate", "to-s3")
        time.sleep(int(back["KONAE_STORAGE_LEASE_SECONDS"]) + 1)
        with installation.server(previous, dict(back, KONAE_DATA_DIR=str(root / "cold"))) as (port, _):
            verify(port)
            deny_login(port, blocked, (401, 403))
            deny_login(port, late, (401, 403))
        assert (root / "cold/apps" / project / "app/draft-only.txt").read_text() == "unpublished change"
        print("reverse migration verified on original binary", len(expected), "rows and private files")
        target = f"lab/konae-test/disk-v1/all/{report['repository']}/points/{report['point']['id']}"
        subprocess.run(["mc", "pipe", target], input=b"broken manifest", capture_output=True, check=True)
        damaged = dict(env, KONAE_DATA_DIR=str(root / "damaged"))
        command(binary, damaged, "storage-migrate", "restore", report["repository"], report["point"]["id"], refused=True)
        assert not (root / "damaged/konae.sqlite").exists()
        assert not (root / "damaged/.disk-async.json").exists()
        print("damaged point refused without activating an older point")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--clinic-source", type=Path)
    parser.add_argument("--outage", type=int, default=5)
    args = parser.parse_args()
    run(args.binary.resolve(), (args.previous or args.binary).resolve(), args.clinic_source, args.outage)
