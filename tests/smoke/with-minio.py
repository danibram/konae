"""Run a test command against its own loopback MinIO process and empty bucket."""
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
from urllib.request import urlopen

from support.installation import wait


def isolate_load_generator():
    if not sys.platform.startswith("linux"):
        return None
    cpus = sorted(os.sched_getaffinity(0))
    if len(cpus) < 4:
        return None
    # Keep both threads of a physical core together when SMT is enabled.
    def siblings(cpu):
        path = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
        return path.read_text().strip() if path.is_file() else str(cpu)

    groups = {}
    for cpu in cpus:
        groups.setdefault(siblings(cpu), []).append(cpu)
    if len(groups) < 2:
        return None
    server = set()
    for core in list(groups.values())[:-1]:
        server.update(core)
        if len(server) >= 2:
            break
    if len(server) < 2 or len(cpus) - len(server) < 2:
        return None
    os.sched_setaffinity(0, set(cpus) - server)
    return ",".join(map(str, sorted(server)))


def main(command):
    server_cpus = None
    if command[:1] == ["--isolate-cpus"]:
        command = command[1:]
        server_cpus = isolate_load_generator()
    if not command:
        raise SystemExit("Pass a test command. Install minio and mc on PATH.")
    with tempfile.TemporaryDirectory(prefix="recovery-minio-") as tmp:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            address = f"127.0.0.1:{sock.getsockname()[1]}"
        endpoint = "http://" + address
        access, secret = secrets.token_hex(16), secrets.token_hex(24)
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(("KONAE_", "AWS_", "MINIO_", "MC_"))}
        env.update(MINIO_ROOT_USER=access, MINIO_ROOT_PASSWORD=secret, MC_CONFIG_DIR=tmp + "/mc",
                   MINIO_BROWSER="off", MINIO_UPDATE="off", MC_HOST_lab=f"http://{access}:{secret}@{address}",
                   AWS_EC2_METADATA_DISABLED="true")
        if server_cpus:
            available = set(os.sched_getaffinity(0))
            reader = max(available)
            os.sched_setaffinity(0, available - {reader})
        server = subprocess.Popen(["minio", "server", "--address", address, tmp + "/objects"], env=env,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            def ready():
                if server.poll() is not None:
                    raise RuntimeError("MinIO exited during startup")
                try:
                    with urlopen(endpoint + "/minio/health/ready", timeout=1) as response:
                        return response.status == 200
                except OSError:
                    return False

            wait(ready, "MinIO did not start", 30)
            subprocess.run(["mc", "mb", "lab/konae-test"], env=env, check=True, capture_output=True)
            env.update(KONAE_TEST_S3_BUCKET="konae-test", KONAE_TEST_S3_ENDPOINT=endpoint,
                       KONAE_TEST_S3_ACCESS_KEY=access, KONAE_TEST_S3_SECRET_KEY=secret)
            if server_cpus:
                env["KONAE_TEST_SERVER_CPUS"] = server_cpus
                env["KONAE_TEST_READER_CPU"] = str(reader)
            return subprocess.run(command, env=env).returncode
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
