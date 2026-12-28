"""Publish many changed files and count how many S3 stores at once."""
import json
import os
from pathlib import Path
import sys
import tempfile

from support import app, fixtures, installation
from support.s3 import S3Gate

APP = fixtures.APPS[0]
LIMIT = 8


def publish(port, owner, files, **first):
    payload = fixtures.published(APP, 0)
    payload["project"]["files"].update(files)
    payload["artifact"]["files"].update(files)
    payload.update(first)

    def tool(name, **arguments):
        return app.call(port, fixtures.APP_HOST, name, arguments, owner, owner=True)

    transfer = app.upload(port, fixtures.APP_HOST, owner, json.dumps(payload).encode(), APP)
    observed = tool("project_inspect", projectId=APP)["sourcesRevision"]
    plan = tool("release_plan", transferId=transfer, observedSourcesRevision=observed)
    tool("release_apply", planId=plan["planId"])
    for name, body in files.items():
        assert app.app_request(port, fixtures.HOST, "/" + name)[0].decode() == body


def overlapping(events):
    edges = sorted([(event["started"], 1) for event in events] + [(event["finished"], -1) for event in events])
    running = most = 0
    for _, step in edges:
        running += step
        most = max(most, running)
    return most


def main(binary, root, gate):
    env = dict(fixtures.storage(root, gate.endpoint), KONAE_STORAGE_BOOTSTRAP="1")

    def writes(folder, start):
        return [event for event in gate.observe()[start:]
                if event["method"] == "PUT" and f"/apps/{APP}/data/{folder}/" in event["path"]]

    with installation.server(binary, env) as (port, _):
        owner = fixtures.create_owner(port)
        app.call(port, fixtures.APP_HOST, "project_create",
                 {"projectId": APP, "name": "Together", "slug": APP.replace("_", "-")}, owner, owner=True)
        files = {f"part-{number}.css": f"/* first {number} */" for number in range(24)}
        publish(port, owner, files, initialSignupPolicy=app.OPEN_SIGNUP,
                initialModules={name: {"on": True} for name in ("actions", "auth", "files")})

        start = len(gate.observe())
        gate.delay = .05
        files = {name: f"/* second {name} */" for name in files}
        publish(port, owner, files)
        gate.delay = 0
        for folder in ("sources", "app-data"):
            stored = writes(folder, start)
            assert len(stored) >= len(files), f"{folder} stored {len(stored)} files"
            assert 1 < overlapping(stored) <= LIMIT, f"{folder} stored {overlapping(stored)} files at once"

        start = len(gate.observe())
        files["part-0.css"] = "/* one change */"
        publish(port, owner, files)
        changed = {folder: len(writes(folder, start)) for folder in ("sources", "app-data")}
        assert max(changed.values()) < 6, f"A release with one change stored {changed}"
    print(f"Stored changed files together, up to {LIMIT} at once, and one change on its own: {changed}.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        main(Path(sys.argv[1]).resolve(strict=True), Path(tmp), gate)
