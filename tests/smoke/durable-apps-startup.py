"""Compare real startup app-head reads before and after lazy durable app opens.

Run through tests/smoke/with-minio.py with the 53111a7b Konae binary and the
phase 3 Konae binary. The same local volume and MinIO bucket are reused for
the baseline, migration/backfill startup, and post-migration startup.
"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import runpy
import sqlite3
import time
from urllib.parse import urlsplit
from urllib.error import HTTPError

smoke = runpy.run_path(str(Path(__file__).with_name("app-recovery.py")))
cut = smoke["cut"]
RESOURCES = ("calls", "notices", "documents", "file-intake")
APPS = ("startup_idle_alpha", "startup_idle_beta")
APP_HOST = "app.localhost"


def sql_rows(path, query, args=()):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        return db.execute(query, args).fetchall()


def app_head_gets(events):
    found = []
    for event in events:
        path = urlsplit(event["path"]).path
        parts = path.strip("/").split("/")
        if event["method"] == "GET" and len(parts) >= 2 and parts[-1] == "head" and parts[-2] in APPS:
            found.append({"app": parts[-2], "method": event["method"], "path": event["path"],
                          "status": event.get("status")})
    return found


def recovery_lines(path):
    terms = ("recover", "recovery", "recovered", "head")
    return [line for line in path.read_text(errors="replace").splitlines()
            if any(term in line.lower() for term in terms)]


def seed_two_apps(port, owner, *, css=False, private_beta=False, unused=0):
    seed_apps(port, owner, APPS, css=css, private_beta=private_beta, unused=unused)


def seed_apps(port, owner, apps, *, css=False, private_beta=False, unused=0):
    for index, app_id in enumerate(apps):
        visibility = "private" if private_beta and index == 1 else "public"
        name = f"Idle startup fixture {index + 1}"
        slug = app_id.replace("_", "-")
        smoke["call"](port, APP_HOST, "project_create", {
            "projectId": app_id, "name": name, "slug": slug,
            "manifest": {"version": 1, "visibility": visibility},
        }, owner, owner=True)
        payload = smoke["published_build"](False)
        payload["visibility"] = visibility
        payload["project"]["manifest"]["visibility"] = visibility
        payload["project"].update(id=app_id, name=name, slug=slug)
        payload["project"]["files"]["index.html"] = f"<!doctype html><main>{app_id}</main>"
        payload["artifact"]["files"]["index.html"] = payload["project"]["files"]["index.html"]
        if index == 0:
            payload["artifact"]["files"].update({f"unused-{i}.css": f"/* {i} */" for i in range(unused)})
        if css:
            payload["artifact"]["files"]["site.css"] = f"/* {app_id} */"
        payload["initialModules"] = {"actions": {"on": True}, "auth": {"on": True},
                                     "files": {"on": True}}
        transfer = smoke["upload"](port, APP_HOST, owner, json.dumps(payload).encode(), app_id)
        try:
            inspected = smoke["call"](port, APP_HOST, "project_inspect", {"projectId": app_id},
                                       owner, owner=True)
            plan = smoke["call"](port, APP_HOST, "release_plan", {
                "transferId": transfer, "observedSourcesRevision": inspected["sourcesRevision"],
            }, owner, owner=True)
            smoke["call"](port, APP_HOST, "release_apply", {"planId": plan["planId"]}, owner, owner=True)
        finally:
            smoke["call"](port, APP_HOST, "transfer_cancel", {"transferId": transfer}, owner, owner=True)


def start_and_observe(binary, env, gate, log_path, label):
    start = len(gate.observe())
    with cut["server"](binary, env, log_path=log_path) as (_port, _proc):
        # Include asynchronous startup workers, while keeping the measured
        # process free of HTTP requests that could open an app.
        time.sleep(1.0)
    events = gate.observe()[start:]
    heads = app_head_gets(events)
    lines = recovery_lines(log_path)
    return {
        "label": label,
        "binary": str(binary),
        "app_head_get_count": len(heads),
        "app_head_gets": heads,
        "recovery_log_line_count": len(lines),
        "recovery_log_lines": lines,
        "log_file": str(log_path),
        "s3_event_count": len(events),
    }


def wait_for_migrations(catalog):
    required = set(RESOURCES)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        try:
            rows = set(row[0] for row in sql_rows(
                catalog, "SELECT resource FROM installation_app_wake_migrations"))
            if required <= rows:
                return sorted(rows)
        except sqlite3.OperationalError as error:
            if "no such table" not in str(error):
                raise
        time.sleep(0.1)
    rows = sql_rows(catalog, "SELECT resource FROM installation_app_wake_migrations")
    raise AssertionError(f"App wake migrations did not finish: {rows!r}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path, help="Konae binary built at 53111a7b")
    parser.add_argument("phase3", type=Path, help="Konae binary built from this worktree")
    parser.add_argument("--output-dir", type=Path, required=True)
    args = parser.parse_args()
    baseline, phase3 = args.baseline.resolve(strict=True), args.phase3.resolve(strict=True)
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=True)
    live = out / "live-volume"
    live.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, **cut["setting"](live))
    env.update(
        KONAE_DOMAIN="localhost", KONAE_PUBLIC_ORIGIN="http://app.localhost",
        KONAE_STORAGE_SECRET="synthetic durable startup fixture key",
        KONAE_SETUP_KEY=smoke["SETUP_KEY"], KONAE_STORAGE_REVALIDATE_SECONDS="1",
        KONAE_STORAGE_LEASE_SECONDS="15", TOKIO_WORKER_THREADS="4", RUST_MIN_STACK="16777216",
    )
    env["KONAE_STORAGE_S3_ENDPOINT"] = os.environ["KONAE_TEST_S3_ENDPOINT"]
    for key in ("BUCKET", "ACCESS_KEY", "SECRET_KEY"):
        env["KONAE_STORAGE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]

    result = {
        "baseline_revision": "53111a7b4de338752d21c67ff9609c923f9ecb50",
        "fixture_apps": list(APPS),
        "due_work": False,
        "app_requests_during_measurements": 0,
        "idle_close_seconds": int(env.get("KONAE_APP_IDLE_SECONDS", "60")),
        "disk_eviction_enabled": False,
        "measurements": [],
    }
    with smoke["S3Gate"](env["KONAE_STORAGE_S3_ENDPOINT"]) as gate:
        env["KONAE_STORAGE_S3_ENDPOINT"] = gate.endpoint
        bootstrap_env = dict(env, KONAE_STORAGE_BOOTSTRAP="1")
        with cut["server"](baseline, bootstrap_env, log_path=out / "bootstrap.log") as (port, _proc):
            try:
                _, headers = cut["request"](port, "/_konae/owner/signup", {
                    "email": smoke["OWNER_EMAIL"], "password": smoke["OWNER_PASSWORD"],
                    "setupKey": smoke["SETUP_KEY"],
                }, {"Host": APP_HOST})
            except HTTPError as error:
                raise AssertionError(f"Owner signup returned HTTP {error.code}: {error.read().decode(errors='replace')}") from error
            owner = headers["Set-Cookie"].split(";")[0]
            seed_two_apps(port, owner)
        result["measurements"].append(start_and_observe(
            baseline, env, gate, out / "baseline-53111a7b.log", "baseline-53111a7b"))

        result["measurements"].append(start_and_observe(
            phase3, env, gate, out / "phase3-migration-startup.log", "phase3-migration-startup"))
        result["migration_markers"] = wait_for_migrations(live / "konae.sqlite")
        result["measurements"].append(start_and_observe(
            phase3, env, gate, out / "phase3-post-migration.log", "phase3-post-migration"))

        # Copying reads remote app heads. A GET alone does not establish
        # that SQLite was opened or a writer acquired.
        copy_env = dict(env, KONAE_COPY_INTERVAL_SECONDS="2")
        copy_log = out / "phase3-dormant-copy.log"
        copy_start = len(gate.observe())
        with cut["server"](phase3, copy_env, log_path=copy_log):
            cut["wait"](lambda: copy_log.exists() and "sent to the s3 target" in copy_log.read_text(errors="replace"),
                        "legacy copy did not complete from dormant apps", seconds=30)
        copy_events = gate.observe()[copy_start:]
        copy_heads = app_head_gets(copy_events)
        copy_lines = copy_log.read_text(errors="replace").splitlines()
        copy_errors = [line for line in copy_lines if "to the s3 target failed" in line]
        result["copy_compatibility"] = {
            "app_head_get_count": len(copy_heads),
            "app_head_gets": copy_heads,
            "success_lines": [line for line in copy_lines if "sent to the s3 target" in line],
            "failure_lines": copy_errors,
            "log_file": str(copy_log),
        }

    baseline_count = result["measurements"][0]["app_head_get_count"]
    post_migration_count = result["measurements"][2]["app_head_get_count"]
    result["assertions"] = {
        "baseline_has_app_head_gets": baseline_count > 0,
        "phase3_post_migration_has_zero_app_head_gets": post_migration_count == 0,
        "migrations_marked": set(RESOURCES) <= set(result["migration_markers"]),
        "dormant_copy_completed": bool(result["copy_compatibility"]["success_lines"])
            and not result["copy_compatibility"]["failure_lines"],
        "dormant_copy_read_app_heads": result["copy_compatibility"]["app_head_get_count"] > 0,
    }
    result["passed"] = all(result["assertions"].values())
    summary = out / "summary.json"
    summary.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    print(json.dumps(result, indent=2, sort_keys=True), flush=True)
    if not result["passed"]:
        raise SystemExit(f"Startup comparison failed; details saved to {summary}")


if __name__ == "__main__":
    main()
