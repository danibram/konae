"""Start one private RustFS server per test store."""
from contextlib import contextmanager
import os
from pathlib import Path
import secrets
import socket
import subprocess
from unittest.mock import patch
from urllib.parse import urlsplit
from urllib.request import urlopen

from .installation import wait
from .s3 import S3Meter


def ready(endpoint):
    try:
        with urlopen(endpoint + "/health/ready", timeout=1) as response:
            return response.status == 200
    except OSError:
        return False


class RustFS:
    def __init__(self, root, env):
        self.root = Path(root)
        self.access, self.secret = secrets.token_hex(16), secrets.token_hex(24)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            self.address = f"127.0.0.1:{sock.getsockname()[1]}"
        self.endpoint = "http://" + self.address
        self.env = {k: v for k, v in env.items()
                    if not k.startswith(("KONAE_", "AWS_", "RUSTFS_", "MINIO_", "MC_"))}
        self.env.update(MC_CONFIG_DIR=str(self.root / "mc"), AWS_EC2_METADATA_DISABLED="true",
                        MC_HOST_lab=f"http://{self.access}:{self.secret}@{self.address}")

    @contextmanager
    def running(self, bucket):
        volume = self.root / "objects"
        volume.mkdir(parents=True)
        env = dict(self.env, RUSTFS_ACCESS_KEY=self.access, RUSTFS_SECRET_KEY=self.secret,
                   RUSTFS_CONSOLE_ENABLE="false", RUSTFS_OBS_LOG_DIRECTORY=str(self.root / "logs"))
        server = subprocess.Popen(["rustfs", "server", "--address", self.address, volume],
                                  env=env, stdout=subprocess.DEVNULL)
        try:
            def started():
                if server.poll() is not None:
                    raise RuntimeError(f"RustFS exited during startup with status {server.returncode}")
                return ready(self.endpoint)

            wait(started, "RustFS did not start")
            subprocess.run(["mc", "mb", "lab/" + bucket], env=self.env, check=True, stdout=subprocess.DEVNULL)
            yield dict(self.env, KONAE_TEST_S3_BUCKET=bucket, KONAE_TEST_S3_ENDPOINT=self.endpoint,
                       KONAE_TEST_S3_ACCESS_KEY=self.access, KONAE_TEST_S3_SECRET_KEY=self.secret)
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


@contextmanager
def traffic_meter():
    endpoint = urlsplit(os.environ["KONAE_TEST_S3_ENDPOINT"])
    alias = urlsplit(os.environ["MC_HOST_lab"])
    if (endpoint.scheme != "http" or endpoint.hostname != "127.0.0.1" or not endpoint.port
            or (alias.scheme, alias.hostname, alias.port) != (endpoint.scheme, endpoint.hostname, endpoint.port)):
        raise ValueError("Traffic observation requires a disposable loopback RustFS server")
    with S3Meter(endpoint.geturl()) as meter:
        address = urlsplit(meter.endpoint).netloc
        with patch.dict(os.environ, KONAE_TEST_S3_ENDPOINT=meter.endpoint,
                        MC_HOST_lab=f"http://{alias.username}:{alias.password}@{address}"):
            yield meter
