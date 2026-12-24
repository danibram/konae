"""Open and restore the bucket of an earlier release, on its disk and on an empty one."""
import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path

from support import app, assertions, fixtures, installation
from support.fixtures import HOST

PRIVATE = b"kept across layouts"


def keys(prefix=""):
    listed = subprocess.run(["mc", "ls", "--recursive", "--json", f"lab/konae-test/{prefix}"],
                            check=True, capture_output=True, text=True).stdout
    return {json.loads(line)["key"] for line in listed.splitlines()}


def scenario(previous, candidate, root):
    first = root / "first"
    first.mkdir()
    env = fixtures.storage(first, os.environ["KONAE_TEST_S3_ENDPOINT"])
    env.update(KONAE_COPY_SECRET="synthetic secret for layout upgrades", KONAE_COPY_INTERVAL_SECONDS="2",
               KONAE_STORAGE_PUBLISHED_BUILDS="*")
    rows = []

    def add(port, session, file, key):
        app.runtime_call(port, HOST, session, "entries.add", {"key": key, "fileId": file, "body": key})
        rows.append({"idempotency_key": key, "body": key, "file_id": file})
        rows.sort(key=lambda row: row["idempotency_key"])
        assert assertions.entries(port, session) == rows

    def opened(port):
        session = app.app_login(port, HOST, app.ACCOUNTS[0])[1]
        assert assertions.entries(port, session) == rows
        assert app.app_request(port, HOST, f"/_konae/files/{file}", cookie=session)[0] == PRIVATE
        return session

    with installation.server(previous, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
        fixtures.seed_two_apps(port, fixtures.create_owner(port))
        session = app.app_account(port, HOST, app.ACCOUNTS[0])[1]
        file = app.upload_private(port, HOST, session, "kept.txt", PRIVATE)
        file = file if isinstance(file, str) else file["id"]
        add(port, session, file, "previous")

        def copy():
            target = next(t for t in installation.targets(port) if t["kind"] == "s3")
            return target["lastCopyId"] if not target["inProgress"] else None
        point = installation.wait(copy, "no copy", 60)
        point = installation.wait(lambda: (lambda now: now if now and now != point else None)(copy()), "no second copy", 60)
    before = keys()
    assert before and not any(key.startswith(("apps/", "installation/")) for key in before), before

    del env["KONAE_COPY_INTERVAL_SECONDS"]
    command = root / "command"
    command.mkdir()
    for bootstrap in ({"KONAE_STORAGE_BOOTSTRAP": "1"}, {}):
        code = subprocess.run([candidate, "owner-code-create"], capture_output=True, text=True, timeout=60,
                              env=dict(env, KONAE_DATA_DIR=str(command), **bootstrap))
        assert bool(code.returncode) == bool(bootstrap), (code.stdout, code.stderr[-2000:])
        assert not keys("installation/"), "An owner command started a second installation"
    with installation.server(candidate, env) as (port, _):
        add(port, opened(port), file, "candidate")
    for disk in ("second", "third"):
        folder = root / disk
        folder.mkdir()
        env["KONAE_DATA_DIR"] = str(folder)
        if disk == "third":
            restored = subprocess.run(
                [candidate, "restore", "--from", "s3://konae-test/copies/", "--copy", point],
                env=env, capture_output=True, text=True, timeout=90)
            assert restored.returncode == 0, restored.stderr[-3000:]
            # A copy has no builds, so a restored app waits until the operator rebuilds it.
            build = root / "build.json"
            build.write_text(json.dumps(fixtures.published(fixtures.APPS[0], 0)))

            def rebuilt():
                done = subprocess.run([candidate, "rebuild", "--app", fixtures.APPS[0], "--input", str(build)],
                                      env=env, capture_output=True, text=True, timeout=60)
                assert not done.returncode or "already has a writer" in done.stderr, done.stderr[-2000:]
                return not done.returncode
            installation.wait(rebuilt, "the lease of the restore did not run out", 60)
            rows[:] = [row for row in rows if row["body"] == "previous"]
        with installation.server(candidate, env) as (port, _):
            add(port, opened(port), file, f"{disk} disk")
        assert json.loads((folder / ".s3-storage-enrollment").read_text())["version"] == 1
    mixed = {key for key in keys() if key.startswith(("apps/", "installation/"))}
    assert not mixed, f"A bucket of the earlier layout received keys of the new one: {sorted(mixed)[:5]}"
    refused = subprocess.run([candidate], env=dict(env, KONAE_DATA_DIR=str(root / "fourth"), KONAE_STORAGE_BOOTSTRAP="1"),
                             capture_output=True, text=True, timeout=60)
    assert refused.returncode and "already holds an installation" in refused.stderr, refused.stderr[-2000:]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        scenario(args.previous.resolve(strict=True), args.candidate.resolve(strict=True), Path(tmp))
