"""Stop a scheduled v3 copy while S3 holds a writer or collector reservation."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import uuid

from support import installation
from support.s3 import S3Gate


def exercise(binary, group):
    with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        live = Path(work) / "live"
        installation.fixture(live)
        repo = uuid.uuid4().hex
        env = dict(os.environ, **installation.setting(live), KONAE_COPY_V3_S3=repo,
                   KONAE_COPY_SECRET="synthetic-key-for-copy-shutdown-test",
                   KONAE_COPY_S3_ENDPOINT=gate.endpoint, KONAE_COPY_S3_PATH_STYLE="1")
        for key in ("ACCESS_KEY", "SECRET_KEY", "BUCKET"):
            env["KONAE_COPY_S3_" + key] = env["KONAE_TEST_S3_" + key]
        gate.arm(lambda path: f"/{group}/" in path, "after")
        with installation.server(binary, env) as (port, proc):
            installation.stop_during_s3_request(port, proc, gate)

        source = f"konae-test/copies-v3/{repo}/"
        listing = subprocess.check_output(["mc", "ls", "--recursive", "--json", "lab/" + source])
        keys = [json.loads(line)["key"] for line in listing.splitlines()]
        reservations = [key for key in keys if {"users", "collectors"}.intersection(key.split("/"))]
        assert not reservations, reservations
        point, = [key.removeprefix("points/") for key in keys if key.startswith("points/")]
        restored = Path(work) / "restored"
        subprocess.run([binary, "restore", "--from", "s3://" + source, "--copy", point],
                       env=dict(env, KONAE_DATA_DIR=str(restored)), check=True, timeout=60)
        sample = "apps/probe/app/sample.bin"
        assert (restored / sample).read_bytes() == (live / sample).read_bytes()
        print(f"Shutdown during {group} released all reservations and restored the scheduled copy")


if __name__ == "__main__":
    assert os.environ["KONAE_TEST_S3_BUCKET"] == "konae-test"
    for group in ("users", "collectors"):
        exercise(Path(sys.argv[1]).resolve(), group)
