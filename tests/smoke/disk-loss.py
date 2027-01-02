"""Exercise irreversible loss on synthetic data inside with-rustfs.py."""
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile
import sqlite3
from urllib.error import HTTPError

from support import app, fixtures, installation
from support.disk_risk import BLOCKED, EMAIL, HOST, add, denied, suspend, upload, verify
from support.s3 import S3Gate

command = runpy.run_path(str(Path(__file__).with_name("disk-async.py")))["command"]


def write(port, cookie, name):
    blob = upload(port, cookie, name)
    add(port, cookie, name, blob)
    return blob


def second_process(binary, env, reason="Another Kernel"):
    result = subprocess.run([binary], env=dict(env, KONAE_KERNEL_PORT="0"), capture_output=True,
                            timeout=10, text=True)
    assert result.returncode and reason in result.stderr, result.stderr


def drill(binary, root, gate):
    primary = root / "primary"
    env = fixtures.storage(primary, gate.endpoint)
    authority = root / "authority"
    authority.mkdir()
    env["KONAE_STORAGE_AUTHORITY_DIR"] = str(authority)
    env.update(KONAE_STORAGE_VOLUME_ID="volume-a", KONAE_STORAGE_MODE="disk-async", KONAE_STORAGE_SYNC_SECONDS="3600")
    repository = command(binary, env, "storage-migrate", "init")
    with installation.server(binary, env) as (port, _):
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner, private_beta=True)
        revoked, session = app.app_account(port, fixtures.HOST, BLOCKED)
        created = app.call(port, fixtures.APP_HOST, "app_invitations_create", {
            "projectId": fixtures.APPS[0], "emails": ["pending@recovery.test"],
            "idempotencyKey": "invitation-before-cut"}, owner, owner=True)
        invitation = created["results"][0]["invitationId"]
        uid, cookie = app.app_account(port, HOST, EMAIL)
        saved = {"confirmed": write(port, cookie, "confirmed")}
        verify(port, uid, saved)
    command(binary, env, "storage-migrate", "sync")
    point = json.loads(command(binary, env, "storage-migrate", "status"))["point"]
    gate.arm(lambda p: True, "unavailable", method=None)
    cutoff = len(gate.observe())
    clone = root / "clone"
    shutil.copytree(primary, clone)
    other = dict(env, KONAE_DATA_DIR=str(clone))
    assert (clone / ".disk-async.json").read_bytes() == (primary / ".disk-async.json").read_bytes()
    second_process(binary, dict(env, KONAE_STORAGE_VOLUME_ID="volume-b"), "does not match enrollment")
    second_process(binary, other, "does not match enrollment")
    with installation.server(binary, env) as (port, proc):
        second_process(binary, env)
        second_process(binary, other, "writer authority")
        left = verify(port, uid, saved)
        a = dict(saved, collision=write(port, left, "collision"))
        verify(port, uid, a)
        print("rejected clone with and without original, blocked second writer on the same volume")
        proc.send_signal(signal.SIGSTOP)
        try:
            assert os.WIFSTOPPED(os.waitpid(proc.pid, os.WUNTRACED)[1])
            second_process(binary, env)
            second_process(binary, other, "writer authority")
        finally:
            proc.send_signal(signal.SIGCONT)
        assert app.runtime_call(port, fixtures.HOST, session, "entries.mine", {}) == []
        suspend(port, owner, revoked)
        denied(port)
        try:
            app.runtime_call(port, fixtures.HOST, session, "entries.mine", {})
        except AssertionError as error:
            assert any(word in str(error).lower() for word in ("401", "sign in", "auth", "signed in")), error
        else:
            raise AssertionError("A suspended user's session still reads rows")
        result = app.call(port, fixtures.APP_HOST, "app_invitation_revoke", {
            "projectId": fixtures.APPS[0], "invitationId": invitation}, owner, owner=True)
        assert result["status"] == "revoked"
        print("denied existing session, login and revoked the outstanding invitation")
        for i in range(3):
            name = f"unsent-{i}"
            a[name] = write(port, left, name)
        verify(port, uid, a)
        health = installation.request(port, "/_konae/health")[0]["diskReplica"]
        assert health["lastCutAgeSeconds"] is not None
        print("primary verified", len(a), "rows; seconds since replicated cut", health["lastCutAgeSeconds"])
        proc.kill()
        proc.wait()
    attempts = gate.observe()[cutoff:]
    assert attempts and all(item.get("status") == 503 for item in attempts)
    with installation.server(binary, env) as (port, _):
        verify(port, uid, a)
        denied(port)
    print("replacement on original volume recovered every write and suspension without S3")
    shutil.rmtree(clone)
    shutil.rmtree(primary)
    restored = root / "fresh"
    cold = dict(env, KONAE_DATA_DIR=str(restored))
    command(binary, cold, "storage-migrate", "restore", repository, point["id"], refused=True)
    assert not (restored / "konae.sqlite").exists()
    gate.open()
    command(binary, cold, "storage-migrate", "restore", repository, point["id"])
    assert (restored / "recovery-hold.json").exists()
    assert json.loads((restored / ".disk-async.json").read_text())["repository"] != repository
    with installation.server(binary, cold) as (port, _):
        denied(port, BLOCKED, (503,))
        denied(port, app.ACCOUNTS[0], (503,))
    print("empty disk stayed closed until S3 returned, then entered maintenance")
    rival = dict(env, KONAE_DATA_DIR=str(root / "rival"))
    command(binary, rival, "storage-migrate", "restore", repository, point["id"])
    command(binary, cold, "reconcile", "--without-record", refused=True)
    command(binary, cold, "reconcile", "--from", authority, refused=True)
    foreign = root / "foreign-authority"
    foreign.mkdir()
    other = dict(env, KONAE_STORAGE_AUTHORITY_DIR=str(foreign), KONAE_DATA_DIR=str(root / "foreign"))
    command(binary, other, "storage-migrate", "init")
    def promote(target, path=authority, refused=True):
        command(binary, target, "reconcile", "--from", path, "--reviewed-access", refused=refused)
    promote(cold, foreign)
    promote(dict(cold, KONAE_STORAGE_AUTHORITY_DIR=str(foreign)), foreign)
    with sqlite3.connect(authority / "authority.sqlite") as db:
        seq, body = db.execute("SELECT seq,body FROM revocations ORDER BY seq DESC LIMIT 1").fetchone()
        assert seq >= 2
        db.execute("DELETE FROM revocations WHERE seq=?", (seq,))
        db.commit()
        promote(cold)
        db.execute("INSERT INTO revocations VALUES (?,?)", (seq, b"damaged"))
        db.commit()
        promote(cold)
        assert (restored / "recovery-hold.json").is_file()
        db.execute("UPDATE revocations SET body=? WHERE seq=?", (body, seq))
        db.commit()
    print("maintenance held for absent, foreign, truncated and damaged records")
    promote(cold, refused=False)
    promote(rival)
    print("rejected takeover from a second staged restore")
    with installation.server(binary, cold) as (port, _):
        denied(port)
        cookie = verify(port, uid, saved)
        for name in set(a) - set(saved):
            try:
                app.app_request(port, HOST, "/_konae/files/" + a[name], cookie=cookie)
            except HTTPError as exc:
                assert exc.code in (403, 404)
            else:
                raise AssertionError("Unexpected unreplicated file")
        print("S3-only recovery retained", len(saved), "of", len(a), "rows and private files")
    with sqlite3.connect(restored / "apps" / fixtures.APPS[0] / "data/identity.sqlite") as db:
        assert db.execute("SELECT state,token_hash FROM app_invitations WHERE id=?", (invitation,)).fetchone() == ("revoked", None)
    print("restored suspension and invitation revocation from independent authority")


if __name__ == "__main__":
    assert os.environ["KONAE_TEST_S3_BUCKET"] == "konae-test"
    with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as proxy:
        drill(Path(sys.argv[1]).resolve(), Path(work), proxy)
