"""Start with a due installation snapshot and check that maintenance still rotates it."""
import os
import sys
import tempfile
from pathlib import Path

from support import app, fixtures, installation
from support.s3 import S3Gate


def main(binary):
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp), gate.endpoint)
        with installation.server(binary, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
            owner = fixtures.create_owner(port)
            segments = 0
            offset = len(gate.observe())
            for index in range(150):
                name = f"probe{index:05}"
                app.call(port, fixtures.APP_HOST, "project_create", {
                    "projectId": name, "name": name, "slug": name,
                    "manifest": {"version": 1, "visibility": "public"},
                }, owner, owner=True)
                events = gate.observe()
                for event in events[offset:]:
                    if event["method"] != "PUT":
                        continue
                    if "/installation/snapshots/" in event["path"]:
                        segments = 0
                    if "/installation/segments/" in event["path"]:
                        segments += 1
                offset = len(events)
                if segments >= 128:
                    break
            assert segments >= 128, "Did not reach the installation snapshot threshold"

        offset = len(gate.observe())

        def rotated():
            return any(e["method"] == "PUT" and "/installation/snapshots/" in e["path"]
                       for e in gate.observe()[offset:])

        with installation.server(binary, env):
            assert not rotated(), "Opening the catalog forced a snapshot before readiness"
            installation.wait(rotated, "The maintenance worker did not rotate the snapshot", 15)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
