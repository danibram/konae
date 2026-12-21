"""Exercise irreversible loss on synthetic data inside with-minio.py."""
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile
import uuid
from urllib.error import HTTPError

from support import app, fixtures, installation
from support.disk_risk import BLOCKED, EMAIL, HOST, add, denied, suspend, upload, verify
from support.s3 import S3Gate

command = runpy.run_path(str(Path(__file__).with_name("disk-async.py")))["command"]


def write(port, cookie, name):
    blob = upload(port, cookie, name)
    add(port, cookie, name, blob)
    return blob


def second_process(binary, env):
    result = subprocess.run([binary], env=dict(env, KONAE_KERNEL_PORT="0"), capture_output=True,
                            timeout=10, text=True)
    assert result.returncode and "Another Kernel" in result.stderr, result.stderr


def drill(binary, root, gate):
    primary = root / "primary"
    env = fixtures.storage(primary, gate.endpoint)
    env.update(KONAE_STORAGE_MODE="disk-async", KONAE_STORAGE_SYNC_SECONDS="3600")
    repository = command(binary, env, "storage-migrate", "init")
    with installation.server(binary, env) as (port, _):
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner, private_beta=True)
        revoked, _ = app.app_account(port, fixtures.HOST, BLOCKED)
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
    ledger = root / "independent" / "copies-v3" / uuid.uuid4().hex
    keys = dict(KONAE_COPY_SECRET="lab-synthetic-revocation-secret-outside-primary",
                KONAE_COPY_V3_SECRET="lab-synthetic-external-replica-key-independent")
    protected = dict(env, **keys, KONAE_COPY_V3_DIR=str(ledger))
    with installation.server(binary, protected) as (port, proc):
        second_process(binary, env)
        print("same volume rejected second Kernel")
        with installation.server(binary, other) as (sibling, _):
            left = verify(port, uid, saved)
            right = verify(sibling, uid, saved)
            a = dict(saved, collision=write(port, left, "collision"))
            b = dict(saved, collision=write(sibling, right, "collision"))
            assert a["collision"] != b["collision"]
            verify(port, uid, a)
            verify(sibling, uid, b)
            print("negative control: cloned volumes accepted conflicting file IDs for one primary key")
        proc.send_signal(signal.SIGSTOP)
        try:
            second_process(binary, env)
        finally:
            proc.send_signal(signal.SIGCONT)
        suspend(port, owner, revoked)
        denied(port)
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
    reviewed = dict(cold, **keys, KONAE_DATA_DIR=str(root / "reviewed"))
    command(binary, reviewed, "storage-migrate", "restore", repository, point["id"])
    record, = [p for p in (ledger / "revocations").glob("*.json") if p.name != "started.json"]
    signed = record.read_bytes()
    record.write_bytes(b"damaged")
    command(binary, reviewed, "reconcile", "--from", ledger, refused=True)
    assert (root / "reviewed/recovery-hold.json").exists()
    record.write_bytes(signed)
    command(binary, reviewed, "reconcile", "--from", ledger)
    with installation.server(binary, reviewed) as (port, _):
        denied(port)
        verify(port, uid, saved)
    print("independent revocation record rejected damage and preserved suspension before reopening")
    command(binary, cold, "reconcile", "--without-record")
    with installation.server(binary, cold) as (port, _):
        cookie = verify(port, uid, saved)
        for name in set(a) - set(saved):
            try:
                app.app_request(port, HOST, "/_konae/files/" + a[name], cookie=cookie)
            except HTTPError as exc:
                assert exc.code in (403, 404)
            else:
                raise AssertionError("Unexpected unreplicated file")
        print("S3-only recovery retained", len(saved), "of", len(a), "rows and private files")
        assert app.app_login(port, fixtures.HOST, BLOCKED)[0] == revoked
        print("negative control: clearing the hold without review revived an unsent suspension")


if __name__ == "__main__":
    assert os.environ["KONAE_TEST_S3_BUCKET"] == "konae-test"
    with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as proxy:
        drill(Path(sys.argv[1]).resolve(), Path(work), proxy)
