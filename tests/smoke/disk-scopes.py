"""Check the exact contents of partial repositories using a loopback MinIO."""
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile

from support import app, fixtures, installation
from support.s3 import S3Gate

command = runpy.run_path(str(Path(__file__).with_name("disk-async.py")))["command"]


def flags(binary, env, *args, refused=False):
    return command(binary, env, "storage-migrate", *args, refused=refused)


def exercise(binary, root, scope, gate):
    volume = root / scope
    env = fixtures.storage(volume, gate.endpoint)
    env.update(KONAE_STORAGE_MODE="disk-async", KONAE_STORAGE_S3_SCOPE=scope)
    flags(binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1"), "init", refused=True)
    flags(binary, dict(env, KONAE_STORAGE_SECRET=""), "init", refused=True)
    flags(binary, dict(env, KONAE_STORAGE_S3_SCOPE="invalid"), "init", refused=True)
    gate.arm(lambda p: True, "before", method=None)
    repo = flags(binary, env, "init")
    with installation.server(binary, env) as (port, _):
        assert gate.reached.wait(15)
        fixtures.seed_two_apps(port, fixtures.create_owner(port), private_beta=True)
        _, session = app.app_account(port, fixtures.SLEEPER, app.ACCOUNTS[1])
        blob = app.upload_private(port, fixtures.SLEEPER, session, "test.txt", b"private")
        assert app.app_request(port, fixtures.SLEEPER, "/_konae/files/" + blob, cookie=session)[0] == b"private"
        assert installation.request(port, "/_konae/health")[0]["diskReplica"]["scope"] == scope
        flags(binary, env, "sync", refused=True)
        gate.open()
    flags(binary, env, "sync")
    report = json.loads(flags(binary, env, "status"))
    point = report["point"]["id"]
    assert point in json.loads(flags(binary, env, "points", repo))
    manifest = json.loads(flags(binary, env, "inspect", repo, point))
    paths = {f["path"] for f in manifest["files"]}
    extracted = root / ("extract-" + scope)
    flags(binary, env, "extract", repo, point, extracted)
    actual = {f.relative_to(extracted).as_posix() for f in extracted.rglob("*") if f.is_file()}
    assert actual == paths | {".restore-extracted-files"}
    prefix = "apps/" + fixtures.APPS[1] + "/"
    if scope == "assets":
        assert paths == {prefix + "data/files/index.json", prefix + "data/files/" + blob + ".blob",
                         *(f"apps/{a}/dist/index.html" for a in fixtures.APPS)}
        assert (extracted / prefix / "data/files" / (blob + ".blob")).read_bytes() == b"private"
    else:
        assert {"konae.sqlite", prefix + "data/database.sqlite", prefix + "data/identity.sqlite"} <= paths
        assert all(p.endswith(".sqlite") for p in paths)
    print(scope, "isolated, verified", len(paths), "files")
    other = dict(env, KONAE_DATA_DIR=str(root / ("other-" + scope)))
    flags(binary, other, "restore", repo, point, refused=True)
    flags(binary, dict(other, KONAE_STORAGE_S3_SCOPE="all"), "restore", repo, point, refused=True)
    flags(binary, dict(env, KONAE_STORAGE_SECRET="wrong-secret-that-is-long-enough-123"), "status", refused=True)
    assert not (Path(other["KONAE_DATA_DIR"]) / "konae.sqlite").exists()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as proxy:
        for scope in ("assets", "databases"):
            exercise(Path(sys.argv[1]).resolve(), Path(work), scope, proxy)
