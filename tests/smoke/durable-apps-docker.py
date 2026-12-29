"""Run the durable app regressions against disposable RustFS. Requires Docker and Cargo."""
from pathlib import Path
import os
import secrets
import subprocess
import sys

from support.installation import wait
from support.rustfs import ready

ROOT = Path(__file__).resolve().parents[2]
RUSTFS = "rustfs/rustfs@sha256:ed9210d6411d77ffceb70d94b964a3cb7d225983368bc25bebe01e995293dcc2"
AWS_CLI = "amazon/aws-cli:2.39.5"
KERNEL = ["-p", "kernel", "--lib"]
BACKUP = ["-p", "konae-backup", "--features", "s3", "--test", "durable_sqlite"]
CASES = [
    (BACKUP, "cache::verified_cache_rustfs", True),
    (BACKUP, "close_releases_only_the_owned_app_head_and_confirms_a_lost_response", True),
    (BACKUP, "close_cannot_release_a_replaced_or_unconfirmed_app_head", True),
    (KERNEL, "app_recovery::auxiliary::tests::auxiliary_heads_override_old_cut_images_and_confirm_recovery_invalidations", True),
    (KERNEL, "copies::cut::tests::common_cut_rustfs_reuses_an_id_with_and_without_bucket_versions", True),
    (KERNEL, "copies::cut::tests::confirmed_app_histories_pin_four_heads_without_local_sqlite_or_sibling_pause", True),
    (KERNEL, "copies::tests::integrity::interrupted_split_publication_retries_without_signing_a_partial_installation_point", True),
    (KERNEL, "copies::tests::integrity::v3_split_streams_restore_required_apps_from_s3_when_the_combined_point_is_lost", False),
]


def main():
    access, secret = secrets.token_hex(16), secrets.token_hex(24)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("KONAE_", "MC_", "RUSTFS_", "MINIO_", "AWS_"))}
    env.update(RUST_MIN_STACK="16777216", AWS_EC2_METADATA_DISABLED="true")
    container = subprocess.check_output([
        "docker", "run", "--rm", "-d", "-p", "127.0.0.1::9000",
        "-e", "RUSTFS_ACCESS_KEY", "-e", "RUSTFS_SECRET_KEY", RUSTFS,
    ], env=dict(env, RUSTFS_ACCESS_KEY=access, RUSTFS_SECRET_KEY=secret), text=True).strip()
    try:
        address = subprocess.check_output(["docker", "port", container, "9000/tcp"], text=True).strip()
        if not address.startswith("127.0.0.1:") or not address.split(":")[1].isdigit():
            raise RuntimeError("Expected a loopback-only RustFS port.")
        endpoint = "http://" + address
        wait(lambda: ready(endpoint), "RustFS did not become ready on loopback", 45)
        env.update(KONAE_TEST_S3_ENDPOINT=endpoint, KONAE_TEST_S3_ACCESS_KEY=access,
                   KONAE_TEST_S3_SECRET_KEY=secret)
        client = dict(env, AWS_ACCESS_KEY_ID=access, AWS_SECRET_ACCESS_KEY=secret)
        failures = []
        for target, name, ignored in CASES:
            bucket = "konae-test-" + secrets.token_hex(8)
            subprocess.run(["docker", "run", "--rm", "--network", "container:" + container,
                            "-e", "AWS_ACCESS_KEY_ID", "-e", "AWS_SECRET_ACCESS_KEY", AWS_CLI,
                            "--endpoint-url", "http://127.0.0.1:9000", "--region", "us-east-1",
                            "s3", "mb", "s3://" + bucket], env=client, check=True)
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
