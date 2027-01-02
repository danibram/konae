"""Count what a scheduled copy moves when nothing, or one row, changed, and what an upload reads.

An installation that an earlier release began keeps its copies in the bucket. A
new one keeps restore points there."""
import argparse
import json
import os
import subprocess
import tempfile
import time
from collections import Counter
from pathlib import Path
from urllib.parse import urlsplit

from support import app, fixtures, installation
from support.fixtures import HOST
from support.s3 import S3Gate

KINDS = ("segments", "snapshots", "app-cuts", "app-data", "sources")


def moved(events, bucket):
    result = Counter()
    for event in events:
        path = urlsplit(event["path"])
        key = path.path.removeprefix(f"/{bucket}/")
        store = "copy" if key.startswith("copies/") else "history"
        kind = next((kind for kind in KINDS if f"/{kind}/" in key), "head" if key.endswith("/head") else "other")
        if not key.strip("/") or "list-type" in path.query:
            store, kind = "bucket", "list"
        result[f"{event['method']} {store} {kind}"] += 1
        result[f"{event['method']} {store}"] += 1
    return result


def trial(binary, previous, gate, root):
    env = fixtures.storage(root / "live", gate.endpoint)
    bucket = env["KONAE_STORAGE_S3_BUCKET"]
    env["KONAE_COPY_SECRET"] = "synthetic secret for unchanged copies"
    env["KONAE_APP_IDLE_SECONDS"] = "0"
    copies = root / "copies"
    kept = "s3" if previous else "points"
    settings = {"KONAE_COPY_INTERVAL_SECONDS": "2", "KONAE_COPY_DIR": str(copies)}
    report = {}
    with installation.server(previous or binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
        owner = fixtures.create_owner(port)
        fixtures.seed_apps(port, owner, fixtures.APPS)
        user, session = app.app_account(port, HOST, app.ACCOUNTS[0])
        file = app.upload_private(port, HOST, session, "seed.txt", b"seed")
        file = file if isinstance(file, str) else file["id"]

    def add(port, key):
        app.runtime_call(port, HOST, session, "entries.add", {"key": key, "fileId": file, "body": key})

    def copy(port, previous):
        def finished():
            targets = {target["kind"]: target for target in installation.targets(port)}
            assert set(targets) == {"directory", kept}, targets
            points = {kind: target["lastCopyId"] for kind, target in targets.items()}
            fresh = all(points[kind] and points[kind] != previous.get(kind) for kind in points)
            return points if fresh and not any(t["inProgress"] for t in targets.values()) else None
        offset = len(gate.observe())
        points = installation.wait(finished, "no new copy", 60)
        return points, moved(gate.observe()[offset:], bucket)

    earlier = {}
    if previous:
        with installation.server(previous, dict(env, **settings)) as (port, _):
            earlier, _ = copy(port, {})
    with installation.server(binary, dict(env, **settings)) as (port, _):
        session = app.app_login(port, HOST, app.ACCOUNTS[0])[1]
        point, report["first"] = copy(port, earlier)
        time.sleep(3)
        point, _ = copy(port, point)
        point, report["unchanged"] = copy(port, point)
        offset = len(gate.observe())
        add(port, "after-the-first-copy")
        final, _ = copy(port, point)
        final, _ = copy(port, final)
        report["row"] = moved(gate.observe()[offset:], bucket)
    with installation.server(binary, dict(env, **settings)) as (port, _):
        final, report["restarted"] = copy(port, final)
        add(port, "opens-the-app")
        # Files stored by an early release have no digest in the index.
        index = next(path for path in (root / "live/apps").glob("*/data/files/index.json") if file in path.read_text())
        index.write_text(json.dumps([{k: v for k, v in entry.items() if k != "sha256"}
                                     for entry in json.loads(index.read_text())]))
        offset = len(gate.observe())
        app.upload_private(port, HOST, session, "second.txt", b"second")
        read = [event["path"] for event in gate.observe()[offset:] if event["method"] == "GET" and file in event["path"]]
        assert not read, f"An upload read an earlier file again: {read}"
        final, _ = copy(port, final)
        final, _ = copy(port, final)

    print(json.dumps(report))
    for phase in ("unchanged", "restarted"):
        counts = report[phase]
        again = {name: count for name, count in counts.items()
                 if name.endswith(KINDS) and ("history" in name or "copy" in name)}
        assert not again, f"The {phase} copy moved unchanged objects: {again}"
    assert report["row"]["PUT copy app-data"] == report["row"]["GET history app-data"] == 0, "A row moved the app files"

    objects = root / "live/.copy-objects"
    damaged = max(objects.iterdir(), key=lambda path: path.stat().st_size)
    damaged.write_bytes(damaged.read_bytes()[:-1] + b"\0")
    outdated = min(objects.iterdir(), key=lambda path: path.stat().st_size)
    outdated.rename(outdated.with_name(outdated.name.split("-")[0] + "-" + b'"rewritten"'.hex()))
    report_file, = (path for path in (root / "live/.copy-health").glob("s3*.json" if previous else "directory*.json") if "restore" not in path.name)
    with installation.server(binary, dict(env, **settings)) as (port, _):
        final, repaired = copy(port, final)
    assert sum(repaired[f"GET history {kind}"] for kind in KINDS) == 1, "Only the damaged object is downloaded"
    stored = json.loads(report_file.read_text())
    stored["lastFullCheckAt"] -= 8 * 24 * 60 * 60 * 1000
    report_file.write_text(json.dumps(stored))
    with installation.server(binary, dict(env, **settings)) as (port, _):
        final, weekly = copy(port, final)
    assert weekly["GET history app-data"], "The weekly check read no stored file"
    assert weekly["GET copy app-data"] or not previous, "The weekly check read no copied file"
    assert not weekly["PUT copy app-data"], "The weekly check uploaded files again"
    drill = dict(env, **settings, KONAE_DATA_DIR=str(root / "drill"), KONAE_STORAGE_S3_BUCKET="konae-restore-drill")
    subprocess.run(["mc", "mb", "--quiet", "lab/konae-restore-drill"], check=True, capture_output=True)
    remote = f"s3://{bucket}/copies/"
    points = [(binary, copies, point["directory"])]
    if previous:
        points += [(binary, remote, final["s3"]), (binary, copies, earlier["directory"]),
                   (binary, remote, earlier["s3"]), (previous, copies, final["directory"]),
                   (previous, remote, final["s3"])]
    for reader, source, selected in points:
        result = subprocess.run([reader, "restore", "--verify-only", "--copy", selected, "--from", source],
                                env=drill, capture_output=True, text=True, timeout=90)
        assert result.returncode == 0, result.stderr[-2000:]
        assert json.loads(result.stdout.splitlines()[-1])["verified"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--previous", type=Path, help="release that makes the first copies")
    args = parser.parse_args()
    previous = args.previous and args.previous.resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        (Path(tmp) / "live").mkdir()
        trial(args.binary.resolve(strict=True), previous, gate, Path(tmp))
