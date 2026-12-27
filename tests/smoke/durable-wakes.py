"""Crash durable wake producers and cron slot claims against disposable MinIO.

Run through tests/smoke/with-minio.py. The script publishes one synthetic app,
then kills the Kernel at the app-head PUT before or after its S3 confirmation.
All application effects are checked through normal app actions/download routes;
the durable deadline and receipt rows are read back from their owning stores.
"""
import argparse
import json
import os
import shutil
import signal
import sqlite3
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.error import HTTPError

from support import app as smoke
from support import installation
from support.s3 import S3Gate

APP = "durable_wakes"
OWNER_HOST = "app.localhost"
OWNER_EMAIL = "owner@durable-wakes.test"
MEMBER_EMAIL = "member@durable-wakes.test"


def rows(db_path, sql, params=()):
    if not db_path.exists():
        return []
    try:
        with sqlite3.connect(db_path.as_uri() + "?mode=ro", uri=True, timeout=5) as db:
            db.execute("PRAGMA busy_timeout=5000")
            return db.execute(sql, params).fetchall()
    except sqlite3.OperationalError as error:
        if "no such table" in str(error):
            return []
        raise


def app_db(root):
    return root / "apps" / APP / "data" / "database.sqlite"


def wake_rows(root, resource):
    return rows(root / "konae.sqlite",
                "SELECT next_wake_ms FROM installation_app_wakes WHERE resource=? AND app_id=?",
                (resource, APP))


def health(port):
    return installation.request(port, "/_konae/health")[0]


def wait_for_copy_idle(port):
    installation.wait(
        lambda: (targets := health(port)["copies"]["targets"])
        and all(not target["inProgress"] for target in targets),
        "startup copy did not become idle",
    )


def rpc(port, name, arguments, cookie=None, *, owner=False, host=None):
    return smoke.call(port, OWNER_HOST if owner else (host or OWNER_HOST), name,
                         arguments, cookie, owner=owner)


def read_action(port, name, cookie=None, *, host=None):
    return rpc(port, "actions_invoke", {"name": name, "input": {}}, cookie, host=host)


def published_payload():
    payload = smoke.published_build(False)
    actions = {
        "notices.create": {
            "kind": "mutation", "access": "authenticated",
            "bindings": [
                {"source": "input", "key": "id", "type": "string", "maxLength": 80},
                {"source": "actor", "field": "id"},
            ],
            "statement": "INSERT INTO notices(id, owner_id) VALUES (?1, ?2)",
            "notify": {"to": "owner", "subject": "wake {input.id}", "body": "durable notice {input.id}"},
        },
        "notices.read": {
            "kind": "query", "access": "authenticated",
            "bindings": [{"source": "actor", "field": "id"}],
            "statement": "SELECT id FROM notices WHERE owner_id=?1 ORDER BY id LIMIT 20",
        },
        "invoices.create": {
            "kind": "mutation", "access": "authenticated",
            "bindings": [
                {"source": "input", "key": "id", "type": "string", "maxLength": 80},
                {"source": "actor", "field": "id"},
            ],
            "statement": "INSERT INTO invoices(id, owner_id, total) VALUES (?1, ?2, 17)",
        },
        "invoices.issue": {
            "kind": "mutation", "access": "authenticated",
            "bindings": [
                {"source": "input", "key": "id", "type": "string", "maxLength": 80},
                {"source": "actor", "field": "id"},
            ],
            "statement": "UPDATE invoices SET issued=1 WHERE id=?1 AND owner_id=?2",
            "guard": "Invoice is unavailable.",
            "issue": {"key": "id", "download": "invoices.read", "snapshot": ["id", "total"],
                      "template": "#text(issue.id)\n#text(str(issue.total))", "resources": {},
                      "typstVersion": "0.14.2"},
        },
        "invoices.read": {
            "kind": "query", "access": "authenticated",
            "bindings": [
                {"source": "input", "key": "issueKey", "type": "string", "maxLength": 80},
                {"source": "actor", "field": "id"},
            ],
            "statement": "SELECT id FROM invoices WHERE id=?1 AND owner_id=?2 LIMIT 1",
        },
        "invoices.list": {
            "kind": "query", "access": "authenticated",
            "bindings": [{"source": "actor", "field": "id"}],
            "statement": "SELECT id, issued FROM invoices WHERE owner_id=?1 ORDER BY id LIMIT 20",
        },
        "photos.accept": {
            "kind": "mutation", "access": "anonymous",
            "bindings": [{"source": "input", "key": "versionId", "type": "string", "maxLength": 100}],
            "statement": "INSERT INTO photos(version_id) VALUES (?1)",
        },
        "photos.read": {
            "kind": "query", "access": "authenticated",
            "bindings": [],
            "statement": "SELECT version_id FROM photos ORDER BY version_id LIMIT 20",
        },
        "cron.ran": {
            "kind": "mutation", "access": "scheduled",
            "bindings": [{"source": "input", "key": "slot", "type": "number"}],
            "statement": "INSERT INTO cron_runs(slot) VALUES (?1) ON CONFLICT(slot) DO UPDATE SET slot=excluded.slot",
        },
        "cron.list": {
            "kind": "query", "access": "authenticated", "bindings": [],
            "statement": "SELECT slot FROM cron_runs ORDER BY slot LIMIT 20",
        },
        "cron.enabled": {
            "kind": "query", "access": "scheduled", "bindings": [],
            "statement": "SELECT COALESCE(MAX(enabled),0) AS enabled FROM cron_control LIMIT 1",
        },
        "cron.enable": {
            "kind": "mutation", "access": "anonymous", "bindings": [],
            "statement": "INSERT INTO cron_control(enabled) VALUES (1)",
        },
        "cron.status": {
            "kind": "query", "access": "authenticated",
            "bindings": [],
            "statement": "SELECT COALESCE(MAX(enabled),0) AS enabled FROM cron_control LIMIT 1",
        },
    }
    manifest = {"version": 1, "functions": {
        "cronWorker": {"entry": "functions/cron.js", "mount": "/", "methods": ["POST"],
                       "access": "scheduled", "actions": ["cron.enabled", "cron.ran"]},
    }}
    crons = {"version": 1, "crons": {"tick": {"cron": "* * * * *", "function": "cronWorker"}}}
    bundle = (
        'export async function handle(request, context) {'
        ' const enabled = await context.actions.call("cron.enabled", {});'
        ' if (!enabled[0] || enabled[0].enabled !== 1) return new Response("disabled", {status: 200});'
        ' const slot = Math.floor(Number(new URL(request.url).searchParams.get("scheduledAt")) / 60000);'
        ' await context.actions.call("cron.ran", {slot});'
        ' return new Response("ok", {status: 200});'
        '}'
    )
    project = payload["project"]
    project["id"] = APP
    project["slug"] = "durable-wakes"
    project["files"]["schema.sql"] = (
        "CREATE TABLE IF NOT EXISTS notices(id TEXT PRIMARY KEY, owner_id TEXT NOT NULL);"
        "CREATE TABLE IF NOT EXISTS invoices(id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, total INTEGER NOT NULL, issued INTEGER NOT NULL DEFAULT 0);"
        "CREATE TABLE IF NOT EXISTS photos(version_id TEXT NOT NULL);"
        "CREATE TABLE IF NOT EXISTS cron_runs(slot INTEGER NOT NULL UNIQUE);"
        "CREATE TABLE IF NOT EXISTS cron_control(enabled INTEGER NOT NULL);"
    )
    project["files"]["actions.json"] = json.dumps({"version": 1, "actions": actions})
    project["files"]["file-intake.json"] = json.dumps({
        "version": 1, "sources": [{"id": "camera", "version": 1,
                                     "replay": "delivery-key-or-current-path-sha256"}],
        "consumers": [{"id": "record", "source": "camera", "action": "photos.accept", "input": {}}],
    })
    project["files"]["functions.json"] = json.dumps(manifest)
    project["files"]["crons.json"] = json.dumps(crons)
    project["files"]["functions/cron.js"] = bundle
    payload["serverArtifact"] = {
        "version": 1, "abi": "konae-functions/1", "manifest": {
            "version": 1, "crons": crons["crons"], "functions": {
                "cronWorker": manifest["functions"]["cronWorker"],
            },
        }, "bundles": {"cronWorker": bundle},
    }
    payload["initialSignupPolicy"] = smoke.OPEN_SIGNUP
    payload["initialModules"] = {name: {"on": True} for name in
                                 ("actions", "auth", "documents", "file-intake", "functions")}
    return payload


def publish(port, owner):
    rpc(port, "project_create", {"projectId": APP, "name": "Durable wake drill", "slug": "durable-wakes"}, owner, owner=True)
    payload = json.dumps(published_payload()).encode()
    transfer = smoke.upload(port, OWNER_HOST, owner, payload, APP)
    try:
        observed = rpc(port, "project_inspect", {"projectId": APP}, owner, owner=True)
        plan = smoke.call(port, OWNER_HOST, "release_plan", {
            "transferId": transfer, "observedSourcesRevision": observed["sourcesRevision"],
        }, owner, owner=True)
        return smoke.call(port, OWNER_HOST, "release_apply", {"planId": plan["planId"]},
                             owner, owner=True)["hostname"]
    finally:
        smoke.call(port, OWNER_HOST, "transfer_cancel", {"transferId": transfer}, owner, owner=True)


def gate_commit(gate, stage, root, sql, value):
    # The lease claim also writes the head. Wait for the local transaction to commit.
    def committed(path):
        return (path.split("?")[0].endswith(f"/apps/{APP}/data/head")
                and not gate.reached.is_set() and bool(rows(app_db(root), sql, (value,))))
    gate.arm(committed, stage)


def crash_live_request(gate, port, process, pool, at, invoke, root, resource, log_path, sql, value):
    event_start = len(gate.observe())
    gate_commit(gate, at, root, sql, value)
    request = pool.submit(invoke)
    if not gate.reached.wait(20):
        if request.done():
            raise AssertionError(f"request finished before the app-head gate: {request.result()!r}")
        raise AssertionError(f"did not observe app-head PUT for {resource}; see {log_path}")
    request_done_at_gate = request.done()
    if request_done_at_gate:
        raise AssertionError(f"{resource} request had already completed when the correlated app-head gate fired")
    wake_snapshot = wake_rows(root, resource)
    observed = gate.observe()[event_start:]
    app_segments = [(e["method"], e["path"], e.get("status")) for e in observed
                    if e["method"] == "PUT" and f"/apps/{APP}/data/segments/" in e["path"]]
    app_heads = [(e["method"], e["path"], e.get("status"), e.get("response_dropped")) for e in observed
                 if e["method"] == "PUT" and e["path"].split("?")[0].endswith(f"/apps/{APP}/data/head")]
    if not app_heads:
        raise AssertionError(f"uncorrelated {resource} cut: appSegments={app_segments}, appHeads={app_heads}")
    process.send_signal(signal.SIGKILL)
    process.wait(timeout=10)
    gate.abort()
    try:
        request.result(timeout=10)
    except (OSError, EOFError, HTTPError):
        pass
    finally:
        gate.open()
    return {"wakeReadbackAtAppHead": wake_snapshot,
            "requestDoneAtGate": request_done_at_gate,
            "appSegmentPutsBeforeHead": app_segments,
            "appHeadPuts": app_heads,
            "events": [(e["method"], e["path"], e.get("status"), e.get("response_dropped"))
                       for e in observed if e["method"] in ("PUT", "GET") and
                       (f"/apps/{APP}/data/segments/" in e["path"] or f"/apps/{APP}/data/head" in e["path"] or
                        e.get("response_dropped"))]}


def start_notice_case(binary, env, root, gate, host, member_cookie, phase, evidence):
    marker = f"notice-{phase}"
    crash_log = root.parent / f"notice-{phase}-crash.log"
    restart_log = root.parent / f"notice-{phase}-restart.log"
    with ThreadPoolExecutor(max_workers=1) as pool:
        with installation.server(binary, env, log_path=crash_log) as (port, process):
            member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
            crash_events = crash_live_request(
                gate, port, process, pool, phase,
                lambda: rpc(port, "actions_invoke", {"name": "notices.create", "input": {"id": marker}}, member_cookie, host=host),
                root, "notices", crash_log, "SELECT 1 FROM notices WHERE id=?", marker)
    with installation.server(binary, env, log_path=restart_log) as (port, _):
        # The Kernel can rotate a deployment cookie while recovering app identity.
        # Log in over the same public route used by the synthetic app client.
        member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
        if phase == "before":
            installation.wait(lambda: not wake_rows(root, "notices"), "abandoned notice wake was not retired")
            visible = read_action(port, "notices.read", member_cookie, host=host)
            assert not any(row["id"] == marker for row in visible), visible
            assert not any(marker in line for line in (root / "mailbox.jsonl").read_text().splitlines()) if (root / "mailbox.jsonl").exists() else True
        else:
            installation.wait(lambda: not wake_rows(root, "notices") and
                        rows(app_db(root), "SELECT state FROM __konae_notify_intents WHERE id=(SELECT id FROM __konae_notify_intents ORDER BY created_at DESC LIMIT 1)") == [("handed_off",)],
                        "committed notice did not hand off and retire its wake")
            visible = read_action(port, "notices.read", member_cookie, host=host)
            assert [row["id"] for row in visible].count(marker) == 1, visible
            mailbox = (root / "mailbox.jsonl").read_text().splitlines()
            assert sum(marker in line for line in mailbox) == 1, mailbox
        evidence.append({"case": f"notices-{phase}", "rowReadback": visible,
                         "wakeAfterRestart": wake_rows(root, "notices"), "appHeadEvents": crash_events,
                         "crashLog": str(crash_log), "restartLog": str(restart_log),
                         "mailMarkerCount": sum(marker in line for line in (root / "mailbox.jsonl").read_text().splitlines())
                         if (root / "mailbox.jsonl").exists() else 0})


def start_document_case(binary, env, root, gate, host, member_cookie, phase, evidence):
    invoice = f"invoice-{phase}"
    crash_log = root.parent / f"documents-{phase}-crash.log"
    restart_log = root.parent / f"documents-{phase}-restart.log"
    with ThreadPoolExecutor(max_workers=1) as pool:
        with installation.server(binary, env, log_path=crash_log) as (port, process):
            member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
            crash_events = crash_live_request(
                gate, port, process, pool, phase,
                lambda: rpc(port, "actions_invoke", {"name": "invoices.issue", "input": {"id": invoice}}, member_cookie, host=host),
                root, "documents", crash_log, "SELECT 1 FROM invoices WHERE id=? AND issued=1", invoice)
    with installation.server(binary, env, log_path=restart_log) as (port, _):
        member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
        if phase == "before":
            installation.wait(lambda: not wake_rows(root, "documents"), "abandoned Documents wake was not retired")
            assert rows(app_db(root), "SELECT state FROM __konae_documents WHERE issue_key=?", (invoice,)) == []
            assert next(item for item in read_action(port, "invoices.list", member_cookie, host=host) if item["id"] == invoice)["issued"] == 0
        else:
            installation.wait(lambda: rows(app_db(root), "SELECT state FROM __konae_documents WHERE issue_key=?", (invoice,)) == [("ready",)],
                        "committed Document did not render")
            assert not wake_rows(root, "documents"), wake_rows(root, "documents")
            assert next(item for item in read_action(port, "invoices.list", member_cookie, host=host) if item["id"] == invoice)["issued"] == 1
            body, headers = smoke.app_request(port, host, f"/_konae/documents/{invoice}", cookie=member_cookie)
            assert headers.get_content_type() == "application/pdf" and body.startswith(b"%PDF-"), headers
        evidence.append({"case": f"documents-{phase}",
                         "document": rows(app_db(root), "SELECT state FROM __konae_documents WHERE issue_key=?", (invoice,)),
                         "businessReadback": [x for x in read_action(port, "invoices.list", member_cookie, host=host) if x["id"] == invoice],
                         "wakeAfterRestart": wake_rows(root, "documents"), "appHeadEvents": crash_events,
                         "crashLog": str(crash_log), "restartLog": str(restart_log)})


def run_intake(binary, env, root, gate, phase):
    staged = root.parent / f"{phase}.bin"
    staged.write_bytes(f"synthetic file-intake payload {phase}\n".encode())
    log = root.parent / f"intake-{phase}.log"
    child_env = dict(env, KONAE_EXECUTION_MODE="test")
    command = [str(binary), "test", "intake", "camera", "--path", f"{phase}.bin", "--file", str(staged), "--app", APP]
    event_start = len(gate.observe())
    gate_commit(gate, phase, root, "SELECT 1 FROM __konae_intake_versions WHERE path=?", f"{phase}.bin")
    with log.open("w+b") as output:
        process = subprocess.Popen(command, env=child_env, stdout=output, stderr=subprocess.STDOUT)
        if not gate.reached.wait(30):
            if process.poll() is not None:
                output.flush(); output.seek(0)
                raise AssertionError(f"test intake exited before app-head gate: {output.read().decode(errors='replace')}")
            process.kill(); process.wait(timeout=10); gate.open()
            raise AssertionError(f"File intake did not reach app-head gate; command={' '.join(command)}; log={log}")
        if process.poll() is not None:
            gate.open()
            raise AssertionError(f"File intake command exited before the correlated app-head gate: {process.returncode}; log={log}")
        wake_snapshot = wake_rows(root, "file-intake")
        versions_at_head = rows(app_db(root),
                                "SELECT id,path FROM __konae_intake_versions WHERE path=?",
                                (f"{phase}.bin",))
        jobs_at_head = rows(app_db(root),
                             "SELECT state,attempts FROM __konae_intake_jobs WHERE version_id IN "
                             "(SELECT id FROM __konae_intake_versions WHERE path=?)",
                             (f"{phase}.bin",))
        observed = gate.observe()[event_start:]
        app_segments = [(e["method"], e["path"], e.get("status")) for e in observed
                        if e["method"] == "PUT" and f"/apps/{APP}/data/segments/" in e["path"]]
        app_heads = [(e["method"], e["path"], e.get("status"), e.get("response_dropped")) for e in observed
                     if e["method"] == "PUT" and e["path"].split("?")[0].endswith(f"/apps/{APP}/data/head")]
        if not app_heads or len(versions_at_head) != 1 or jobs_at_head != [("pending", 0)]:
            process.send_signal(signal.SIGKILL); process.wait(timeout=10); gate.abort(); gate.open()
            raise AssertionError(f"uncorrelated File intake cut: appSegments={app_segments}, appHeads={app_heads}")
        process.send_signal(signal.SIGKILL)
        process.wait(timeout=10)
        gate.abort()
        gate.open()
        output.flush(); output.seek(0)
        text = output.read().decode(errors="replace")
    events = {"wakeReadbackAtAppHead": wake_snapshot,
              "versionsAtAppHead": versions_at_head,
              "jobsAtAppHead": jobs_at_head,
              "requestDoneAtGate": False,
              "appSegmentPutsBeforeHead": app_segments,
              "appHeadPuts": app_heads,
              "events": [(e["method"], e["path"], e.get("status"), e.get("response_dropped"))
                         for e in observed if e["method"] in ("PUT", "GET") and
                         (f"/apps/{APP}/data/segments/" in e["path"] or f"/apps/{APP}/data/head" in e["path"] or
                          e.get("response_dropped"))]}
    return command, text, events


def start_intake_case(binary, kernel_binary, env, root, gate, host, member_cookie, phase, evidence,
                      baseline_versions):
    command, log, crash_events = run_intake(kernel_binary, env, root, gate, phase)
    log_path = root.parent / f"intake-restart-{phase}.log"
    with installation.server(binary, env, log_path=log_path) as (port, _):
        member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
        recovery_error = None
        if phase == "before":
            installation.wait(lambda: not wake_rows(root, "file-intake"), "abandoned File intake wake was not retired")
        else:
            try:
                installation.wait(lambda: len(rows(app_db(root), "SELECT id FROM __konae_intake_versions WHERE path=?",
                                                (f"{phase}.bin",))) == 1 and
                            not wake_rows(root, "file-intake"),
                            "committed File intake job did not run and retire its wake")
            except AssertionError as error:
                recovery_error = str(error)
        versions = rows(app_db(root), "SELECT id,path FROM __konae_intake_versions WHERE path=?", (f"{phase}.bin",))
        jobs = rows(app_db(root), "SELECT state,attempts FROM __konae_intake_jobs WHERE version_id IN (SELECT id FROM __konae_intake_versions WHERE path=?)",
                    (f"{phase}.bin",))
        readback = read_action(port, "photos.read", member_cookie, host=host)
        wakes = wake_rows(root, "file-intake")
        evidence.append({"case": f"file-intake-{phase}", "command": command, "killedLog": log,
                         "versions": versions, "jobs": jobs, "consumerReadback": readback,
                         "wakeAfterRestart": wakes, "recoveryError": recovery_error,
                         "appHeadEvents": crash_events})
        if phase == "before":
            visible = {row["version_id"] for row in readback}
            assert not versions and visible == baseline_versions, (versions, readback)
        else:
            assert recovery_error is None and len(versions) == 1 and not wakes, {
                "recoveryError": recovery_error, "versions": versions, "jobs": jobs,
                "consumerReadback": readback, "wakeAfterRestart": wakes}
            visible = {row["version_id"] for row in readback}
            assert jobs == [("done", 1)] and visible == baseline_versions | {versions[0][0]}, (jobs, readback)


def seed_intake_schema(binary, kernel_binary, env, root, host):
    """Create intake schema and drain its seed job before either crash boundary."""
    staged = root.parent / "intake-seed.bin"
    staged.write_bytes(b"durable File intake schema seed\n")
    command = [str(kernel_binary), "test", "intake", "camera", "--path", "seed.bin",
               "--file", str(staged), "--app", APP]
    result = subprocess.run(command, env=dict(env, KONAE_EXECUTION_MODE="test"),
                            capture_output=True, text=True, check=True, timeout=60)
    accepted = json.loads(result.stdout)
    version_id = accepted.get("version_id", accepted.get("versionId"))
    assert isinstance(version_id, str) and version_id, accepted
    with installation.server(binary, env) as (port, _):
        member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
        installation.wait(lambda: rows(app_db(root),
                                 "SELECT state,attempts FROM __konae_intake_jobs WHERE version_id=?",
                                 (version_id,)) == [("done", 1)] and not wake_rows(root, "file-intake"),
                    "File intake schema seed did not finish before the crash cases")
        readback = read_action(port, "photos.read", member_cookie, host=host)
        assert {"version_id": version_id} in readback, readback
    return {"case": "file-intake-seed", "command": command,
            "version": rows(app_db(root), "SELECT id,path FROM __konae_intake_versions WHERE id=?",
                             (version_id,)),
            "job": rows(app_db(root), "SELECT state,attempts FROM __konae_intake_jobs WHERE version_id=?",
                         (version_id,)),
            "consumerReadback": readback, "wakeAfterRestart": wake_rows(root, "file-intake")}


def align_after_minute():
    now = time.time()
    target = (int(now // 60) + 1) * 60 + 2.0
    time.sleep(max(0.0, target - now))
    return int(time.time() // 60)


def align_before_minute():
    now = time.time()
    target = (int(now // 60) + 1) * 60 - 3.0
    time.sleep(max(0.0, target - now))
    return int(target // 60) + 1


def cron_slot_rows(root, slot=None):
    if slot is not None:
        return rows(root / "apps" / APP / "data" / "usage.sqlite",
                    "SELECT slot FROM schedule_state WHERE action='cron:tick' AND slot=?", (slot,))
    return rows(root / "apps" / APP / "data" / "usage.sqlite",
                "SELECT slot FROM schedule_state WHERE action='cron:tick'")


def cron_claim_state(root):
    return rows(root / "apps" / APP / "data" / "usage.sqlite",
                "SELECT slot,completed FROM schedule_state WHERE action='cron:tick'")


def cron_run_count(root):
    return rows(root / "apps" / APP / "data" / "usage.sqlite",
                "SELECT count(*) FROM scheduled_runs WHERE action='cron:tick'")[0][0]


def wait_for_installation_lease(env):
    # A killed S3 writer retains its lease until the configured TTL expires.
    # Wait for expiry instead of retrying with relaxed fencing or another writer.
    seconds = int(env["KONAE_STORAGE_LEASE_SECONDS"]) + 2
    time.sleep(seconds)
    return seconds


def rebuild_recovered_app(kernel_binary, env, root, source_builder, bun):
    """Use the documented published-source rebuild path when recovery omits artifacts."""
    source_dir = Path(tempfile.mkdtemp(prefix="durable-wakes-published-", dir=root.parent)) / "app"
    extracted = subprocess.run(
        [str(kernel_binary), "rebuild", "--app", APP, "--sources-out", str(source_dir)],
        env=env, capture_output=True, text=True, timeout=60)
    if extracted.returncode:
        raise AssertionError(f"published-source extraction failed: {extracted.stderr.strip()}")
    pending = root / "apps" / APP / ".konae" / "rebuild-pending.json"
    result = {"sourcesOut": str(source_dir), "extract": extracted.stdout.strip()}
    if not pending.exists():
        result["rebuilt"] = False
        return result
    build = subprocess.run(
        [str(bun), "run", "konae", "--", "build", "--dir", str(source_dir)],
        cwd=source_builder, env=env, capture_output=True, text=True, timeout=120)
    if build.returncode:
        raise AssertionError(f"standard published-source build failed: {build.stderr.strip()}")
    install = subprocess.run(
        [str(kernel_binary), "rebuild", "--app", APP, "--folder", str(source_dir)],
        env=env, capture_output=True, text=True, timeout=60)
    if install.returncode:
        raise AssertionError(f"published build install failed: {install.stderr.strip()}")
    if pending.exists() or not (root / "apps" / APP / "dist" / "index.html").is_file():
        raise AssertionError("supported rebuild did not install the published app build")
    result.update(rebuilt=True, build=build.stdout.strip(), install=install.stdout.strip())
    return result


def start_cron_cases(binary, kernel_binary, env, root, gate, host, member_cookie, evidence, failures,
                     source_builder, bun):
    usage = root / "apps" / APP / "data" / "usage.sqlite"
    with installation.server(binary, env, log_path=root.parent / "cron-enable.log") as (port, _):
        rpc(port, "actions_invoke", {"name": "cron.enable", "input": {}}, host=host)
        member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
        status = rpc(port, "actions_invoke", {"name": "cron.status", "input": {}},
                     member_cookie, host=host)
        assert status == [{"enabled": 1}], status
    # Lock the live usage database shortly before the next UTC minute. Starting
    # the Kernel after taking this lock would let boot materialization replace
    # the locked inode and would not exercise the cron claim transaction.
    before_log = root.parent / "cron-before-claim.log"
    with installation.server(binary, env, log_path=before_log) as (port, process):
        wait_for_copy_idle(port)
        # Materialize the app before locking its usage database; a lazy open
        # after the lock could replace the inode under test.
        member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
        assert rpc(port, "actions_invoke", {"name": "cron.status", "input": {}},
                   member_cookie, host=host) == [{"enabled": 1}]
        slot_before = align_before_minute()
        with sqlite3.connect(usage, timeout=5) as blocker:
            blocker.execute("BEGIN IMMEDIATE")
            time.sleep(max(0.0, slot_before * 60 + 4 - time.time()))
            claimed_before = cron_slot_rows(root, slot_before)
            process.send_signal(signal.SIGKILL); process.wait(timeout=10)
            blocker.rollback()
    lease_wait = wait_for_installation_lease(env)
    same_slot = int(time.time() // 60)
    with installation.server(binary, env, log_path=root.parent / "cron-before-retry.log") as (port, _):
        wait_for_copy_idle(port)
        expected_slot = same_slot
        installation.wait(lambda: rows(app_db(root), "SELECT slot FROM cron_runs WHERE slot=?", (expected_slot,)) == [(expected_slot,)],
                    "cron did not run once after a kill before claim")
        actual = rows(app_db(root), "SELECT slot FROM cron_runs WHERE slot=?", (expected_slot,))
        build_retained = not (root / "apps" / APP / ".konae" / "rebuild-pending.json").exists() and \
            (root / "apps" / APP / "dist" / "index.html").is_file()
        evidence.append({"case": "cron-before-claim", "slotAtRestart": same_slot,
                         "claimBeforeKill": claimed_before, "businessRows": actual,
                         "usageClaimAfterRestart": cron_slot_rows(root),
                         "writerLeaseWaitSeconds": lease_wait,
                         "buildRetainedAfterRecovery": build_retained})
        if same_slot != int(time.time() // 60):
            failures.append("cron-before-claim crossed the UTC minute before restart read-back")

    def crash_claimed_slot(stage):
        align_after_minute()
        slot = int(time.time() // 60)
        event_start = len(gate.observe())
        gate_commit(gate, stage, root, "SELECT 1 FROM cron_runs WHERE slot=?", slot)
        label = f"cron-{stage}-head"
        with installation.server(binary, env, log_path=root.parent / f"{label}-crash.log") as (port, process):
            wait_for_copy_idle(port)
            member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
            if not gate.reached.wait(35):
                if process.poll() is None:
                    process.send_signal(signal.SIGKILL); process.wait(timeout=10)
                gate.open()
                raise AssertionError(f"cron did not reach the {stage} correlated app-head gate")
            if process.poll() is not None:
                gate.open()
                raise AssertionError(f"cron process exited before the {stage} app-head gate")
            observed = gate.observe()[event_start:]
            app_segments = [(e["method"], e["path"], e.get("status")) for e in observed
                            if e["method"] == "PUT" and f"/apps/{APP}/data/segments/" in e["path"]]
            app_heads = [(e["method"], e["path"], e.get("status"), e.get("response_dropped")) for e in observed
                         if e["method"] == "PUT" and e["path"].split("?")[0].endswith(f"/apps/{APP}/data/head")]
            if not app_heads:
                process.send_signal(signal.SIGKILL); process.wait(timeout=10); gate.abort(); gate.open()
                raise AssertionError(f"uncorrelated cron cut: appSegments={app_segments}, appHeads={app_heads}")
            claim_at_gate = cron_claim_state(root)
            rows_at_gate = rows(app_db(root), "SELECT slot FROM cron_runs WHERE slot=?", (slot,))
            scheduled_runs_before = cron_run_count(root)
            request_pending_at_gate = process.poll() is None
            assert request_pending_at_gate, "cron process exited while its app-head PUT was gated"
            assert claim_at_gate == [(slot, 0)], f"expected incomplete claim for slot {slot}: {claim_at_gate}"
            assert rows_at_gate == [(slot,)], f"cron app transaction was not committed at the gate: {rows_at_gate}"
            process.send_signal(signal.SIGKILL); process.wait(timeout=10)
            gate.abort(); gate.open()
            if stage == "after":
                deadline = time.monotonic() + 3
                while time.monotonic() < deadline and not any(
                        e.get("response_dropped") for e in gate.observe()[event_start:]):
                    time.sleep(0.01)
            observed = gate.observe()[event_start:]
            app_heads = [(e["method"], e["path"], e.get("status"), e.get("response_dropped")) for e in observed
                         if e["method"] == "PUT" and e["path"].split("?")[0].endswith(f"/apps/{APP}/data/head")]
            if stage == "after":
                assert any(event[2:] == (200, True) for event in app_heads), app_heads
            else:
                assert any(event[2] is None for event in app_heads), app_heads
        lease_wait = wait_for_installation_lease(env)
        restart_log = root.parent / f"{label}-restart.log"
        with installation.server(binary, env, log_path=restart_log) as (port, _):
            wait_for_copy_idle(port)
            member_cookie = smoke.app_login(port, host, MEMBER_EMAIL)[1]
            expected = [(slot,)]
            installation.wait(lambda: rows(app_db(root), "SELECT slot FROM cron_runs WHERE slot=?", (slot,)) == expected
                        and cron_claim_state(root) == [(slot, 1)]
                        and cron_run_count(root) == scheduled_runs_before + 1,
                        f"cron slot {slot} was not replayed and finalized once")
            time.sleep(2)
            after_rows = rows(app_db(root), "SELECT slot FROM cron_runs WHERE slot=?", (slot,))
            route_rows = rpc(port, "actions_invoke", {"name": "cron.list", "input": {}},
                             member_cookie, host=host)
            after_usage_count = cron_run_count(root)
            build_retained = not (root / "apps" / APP / ".konae" / "rebuild-pending.json").exists() and \
                (root / "apps" / APP / "dist" / "index.html").is_file()
            evidence.append({"case": label, "slot": slot, "stage": stage,
                             "slotStateAtGate": claim_at_gate, "appRowsAtGate": rows_at_gate,
                             "scheduledRunsBefore": scheduled_runs_before,
                             "appRowsAfterRestart": after_rows, "routeRowsAfterRestart": route_rows,
                             "slotStateAfterRestart": cron_claim_state(root),
                             "scheduledRunsAfterRestart": after_usage_count,
                             "sameUtcMinute": int(time.time() // 60) == slot,
                             "requestPendingAtGate": request_pending_at_gate,
                             "writerLeaseWaitSeconds": lease_wait,
                             "buildRetainedAfterRecovery": build_retained,
                             "appSegmentPutsBeforeHead": app_segments, "appHeadPuts": app_heads,
                             "crashLog": str(root.parent / f"{label}-crash.log"),
                             "restartLog": str(restart_log)})
            expected_route = [{"slot": value[0]} for value in rows(app_db(root), "SELECT slot FROM cron_runs ORDER BY slot")]
            if after_rows != expected or route_rows != expected_route or after_usage_count != scheduled_runs_before + 1:
                failures.append(f"cron slot {slot} did not recover exactly once: rows={after_rows}, route={route_rows}, usage={after_usage_count}")
            if int(time.time() // 60) != slot:
                failures.append(f"cron slot {slot} recovery crossed the UTC minute")

    crash_claimed_slot("before")
    crash_claimed_slot("after")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path, help="Kernel service executable")
    parser.add_argument("--kernel-cli", required=True, type=Path, help="same build's Kernel operator executable")
    parser.add_argument("--functions-runner", required=True, type=Path, help="Konae Deno or Wasm functions runner")
    parser.add_argument("--functions-preparer", type=Path,
                        help="Use a Wasm runner with this local component preparer")
    parser.add_argument("--starling-tools", type=Path,
                        help="Directory containing the Wasm preparation tools")
    parser.add_argument("--source-builder", type=Path,
                        help="Konae source checkout used by the supported rebuild command")
    parser.add_argument("--bun", type=Path,
                        help="Bun executable used by the standard app builder")
    parser.add_argument("--typst", type=Path, default=Path("/opt/homebrew/bin/typst"))
    parser.add_argument("--evidence", type=Path, required=True, help="JSONL evidence output")
    parser.add_argument("--case", action="append", choices=(
        "notices-before", "notices-after", "documents-before", "documents-after",
        "file-intake-before", "file-intake-after", "cron"),
        help="Run selected crash case(s); each invocation has one synthetic app.")
    args = parser.parse_args()
    binary, kernel_binary = args.binary.resolve(strict=True), args.kernel_cli.resolve(strict=True)
    runner, typst = args.functions_runner.resolve(strict=True), args.typst.resolve(strict=True)
    preparer = args.functions_preparer.resolve(strict=True) if args.functions_preparer else None
    starling_tools = args.starling_tools.resolve(strict=True) if args.starling_tools else None
    source_builder = args.source_builder.resolve(strict=True) if args.source_builder else None
    bun = args.bun.resolve(strict=True) if args.bun else None
    if preparer and not starling_tools:
        parser.error("--functions-preparer requires --starling-tools")
    evidence, failures = [], []
    selected = set(args.case or ("notices-before", "notices-after", "documents-before",
                                 "documents-after", "file-intake-before", "file-intake-after", "cron"))
    if "cron" in selected and (not source_builder or not bun):
        parser.error("cron recovery requires --source-builder and --bun for the supported rebuild path")
    args.evidence.parent.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix="konae-durable-wakes-", dir=args.evidence.parent))
    def persist():
        args.evidence.write_text("".join(json.dumps(item, sort_keys=True) + "\n" for item in evidence))
    def run_case(gate, label, callback):
        start = len(gate.observe())
        try:
            callback()
        except Exception as error:
            failures.append(f"{label}: {type(error).__name__}: {error}")
            evidence.append({"case": label, "error": f"{type(error).__name__}: {error}",
                             "gateEvents": [(e["method"], e["path"], e.get("status"), e.get("response_dropped"))
                                            for e in gate.observe()[start:] if e["method"] in ("PUT", "GET") and
                                            ("/apps/durable_wakes/data/head" in e["path"] or
                                             f"/apps/{APP}/data/head" in e["path"] or
                                             f"/apps/{APP}/data/segments/" in e["path"] or
                                             ("/installation/head" in e["path"] and e["method"] == "PUT") or
                                             e.get("response_dropped"))],
                             "runDirectory": str(directory)})
        persist()
    with S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        root = directory / "live"
        env = dict(installation.setting(root), KONAE_DOMAIN="localhost",
                   KONAE_PUBLIC_ORIGIN=f"http://{OWNER_HOST}",
                   KONAE_SETUP_KEY=smoke.SETUP_KEY,
                   KONAE_STORAGE_SECRET="durable wake failure fixture secret 123456",
                   KONAE_STORAGE_S3_ENDPOINT=gate.endpoint,
                   KONAE_STORAGE_LEASE_SECONDS="15", KONAE_STORAGE_REVALIDATE_SECONDS="1",
                   KONAE_MAIL_TRANSPORT="development", KONAE_MAIL_WORKER_INTERVAL_MS="50",
                   KONAE_DOCUMENTS_TYPST_BIN=str(typst), KONAE_FUNCTIONS_RUNNER=str(runner),
                   KONAE_FUNCTIONS_RUNNER_KIND="wasm" if preparer else "deno",
                   KONAE_FUNCTIONS_DEVELOPMENT="1",
                   KONAE_FUNCTIONS_TIMEOUT_MS="15000", KONAE_SCHEDULE_MIN_SECONDS="1",
                   TOKIO_WORKER_THREADS="4", RUST_MIN_STACK="16777216")
        if preparer:
            cache = directory / "wasm-cache"
            cache.mkdir(mode=0o700)
            env.update(KONAE_FUNCTIONS_PREPARER=str(preparer),
                       KONAE_FUNCTIONS_WASM_CACHE=str(cache), PATH=os.environ["PATH"])
        if starling_tools:
            env["KONAE_STARLING_TOOLS"] = str(starling_tools)
        for key in ("BUCKET", "ACCESS_KEY", "SECRET_KEY"):
            env["KONAE_STORAGE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]
        env["KONAE_STORAGE_BOOTSTRAP"] = "1"
        with installation.server(binary, env) as (port, _):
            owner = smoke.owner_cookie(port)
            host = publish(port, owner)
            _, member_cookie = smoke.app_account(port, host, MEMBER_EMAIL)
            for invoice in ("invoice-before", "invoice-after"):
                rpc(port, "actions_invoke", {"name": "invoices.create", "input": {"id": invoice}}, member_cookie, host=host)
            wait_for_copy_idle(port)
        env.pop("KONAE_STORAGE_BOOTSTRAP", None)
        with sqlite3.connect(root / "konae.sqlite") as db:
            assert db.execute("SELECT COUNT(*) FROM installation_app_wake_migrations").fetchone()[0] == 4
        # Exercise the documented recovery path with no prior local build to
        # retain. This is an isolated app tree in the temporary MinIO fixture.
        shutil.rmtree(root / "apps" / APP)
        rebuild = rebuild_recovered_app(kernel_binary, env, root, source_builder, bun)
        assert rebuild["rebuilt"], rebuild
        with installation.server(binary, env, log_path=root.parent / "cron-build-recovery.log") as (port, _):
            wait_for_copy_idle(port)
            _, recovered_member = smoke.app_login(port, host, MEMBER_EMAIL)
            invoices = rpc(port, "actions_invoke", {"name": "invoices.list", "input": {}},
                           recovered_member, host=host)
            assert {row["id"] for row in invoices} == {"invoice-before", "invoice-after"}, invoices
        evidence.append({"case": "cron-supported-build-recovery", "supportedRebuild": rebuild,
                         "login": "ok", "invoiceRows": invoices,
                         "rebuildPending": (root / "apps" / APP / ".konae" / "rebuild-pending.json").exists()})
        persist()
        if "file-intake-before" in selected or "file-intake-after" in selected:
            intake_seed = seed_intake_schema(binary, kernel_binary, env, root, host)
            baseline_versions = {row["version_id"] for row in intake_seed["consumerReadback"]}
            evidence.append(intake_seed)
            persist()
        else:
            baseline_versions = set()
        cases = {
            "notices": start_notice_case,
            "documents": start_document_case,
            "file-intake": start_intake_case,
        }
        for resource, function in cases.items():
            for phase in ("before", "after"):
                label = f"{resource}-{phase}"
                if label not in selected:
                    continue
                if resource == "notices":
                    callback = lambda phase=phase: function(binary, env, root, gate, host, member_cookie, phase, evidence)
                elif resource == "documents":
                    callback = lambda phase=phase: function(binary, env, root, gate, host, member_cookie, phase, evidence)
                else:
                    callback = lambda phase=phase: function(binary, kernel_binary, env, root, gate, host, member_cookie, phase, evidence, baseline_versions)
                run_case(gate, label, callback)
        if "cron" in selected:
            run_case(gate, "cron", lambda: start_cron_cases(
                binary, kernel_binary, env, root, gate, host, member_cookie, evidence, failures,
                source_builder, bun))
        # Existing route and Call crash coverage remains owned by durable-catalog.py.
        evidence.append({"reuse": "tests/smoke/durable-catalog.py", "executedByThisScript": False})
    persist()
    for item in evidence:
        print(json.dumps(item, sort_keys=True), flush=True)
    print(json.dumps({"failures": failures, "evidence": str(args.evidence)}, sort_keys=True), flush=True)
    if failures:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
