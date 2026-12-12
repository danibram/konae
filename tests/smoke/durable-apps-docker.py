"""Run the durable app regressions against disposable MinIO. Requires Docker and Cargo."""
from pathlib import Path
import os
import secrets
import subprocess
import sys
import time
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[2]
# Same server and client releases as the recovery workflow.
MINIO = "minio/minio:RELEASE.2025-09-07T16-13-09Z"
MC = "minio/mc:RELEASE.2025-08-13T08-35-41Z"
KERNEL = ["-p", "kernel", "--lib"]
BACKUP = ["-p", "konae-backup", "--features", "s3", "--test", "durable_sqlite"]
CASES = [
    (BACKUP, "cache::verified_cache_minio", True),
    (BACKUP, "close_releases_only_the_owned_app_head_and_confirms_a_lost_response", True),
    (BACKUP, "close_cannot_release_a_replaced_or_unconfirmed_app_head", True),
    (KERNEL, "app_recovery::auxiliary::tests::auxiliary_heads_override_old_cut_images_and_confirm_recovery_invalidations", True),
    (KERNEL, "copies::cut::tests::confirmed_app_histories_pin_four_heads_without_local_sqlite_or_sibling_pause", True),
    (KERNEL, "copies::tests::integrity::interrupted_split_publication_retries_without_signing_a_partial_installation_point", True),
    (KERNEL, "copies::tests::integrity::v3_split_streams_restore_required_apps_from_s3_when_the_combined_point_is_lost", False),
]


def ready(endpoint):
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        try:
            with urlopen(endpoint + "/minio/health/ready", timeout=1) as response:
                if response.status == 200:
                    return
        except OSError:
            pass
        time.sleep(0.2)
    raise RuntimeError("MinIO did not become ready on loopback.")


def main():
    access, secret = secrets.token_hex(16), secrets.token_hex(24)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("KONAE_", "MC_", "MINIO_", "AWS_"))}
    env.update(MINIO_ROOT_USER=access, MINIO_ROOT_PASSWORD=secret, MINIO_BROWSER="off",
               RUST_MIN_STACK="16777216", AWS_EC2_METADATA_DISABLED="true")
    container = subprocess.check_output([
        "docker", "run", "--rm", "-d", "-p", "127.0.0.1::9000",
        "-e", "MINIO_ROOT_USER", "-e", "MINIO_ROOT_PASSWORD", "-e", "MINIO_BROWSER",
        MINIO, "server", "/data",
    ], env=env, text=True).strip()
    try:
        address = subprocess.check_output(["docker", "port", container, "9000/tcp"], text=True).strip()
        if not address.startswith("127.0.0.1:") or not address.split(":")[1].isdigit():
            raise RuntimeError("Expected a loopback-only MinIO port.")
        endpoint = "http://" + address
        ready(endpoint)
        env.update(KONAE_TEST_S3_ENDPOINT=endpoint, KONAE_TEST_S3_ACCESS_KEY=access,
                   KONAE_TEST_S3_SECRET_KEY=secret, MC_HOST_lab=f"http://{access}:{secret}@127.0.0.1:9000")
        failures = []
        for target, name, ignored in CASES:
            bucket = "konae-test-" + secrets.token_hex(8)
            subprocess.run(["docker", "run", "--rm", "--network", "container:" + container,
                            "-e", "MC_HOST_lab", MC, "mb", "lab/" + bucket], env=env, check=True)
            print(f"Testing {name}", flush=True)
            args = ["cargo", "test", "--locked", *target, "--", "--exact", name, "--test-threads=1"]
            if ignored:
                args.append("--ignored")
            result = subprocess.run(args, cwd=ROOT / "kernel-rs", env=dict(env, KONAE_TEST_S3_BUCKET=bucket),
                                    stdout=subprocess.PIPE, text=True)
            print(result.stdout, flush=True)
            if result.returncode or "test result: ok. 1 passed;" not in result.stdout:
                failures.append(name)
        if failures:
            raise SystemExit("Failed or missing tests: " + ", ".join(failures))
    finally:
        subprocess.run(["docker", "rm", "-f", container], check=True)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)
