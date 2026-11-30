"""Run the synthetic comparison with release-built Konae binaries and Next.js."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
from contextlib import contextmanager
from urllib.error import HTTPError
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
HOST = "functions-next.localhost"
CASES = {"public": "anonymous", "member": "authenticated"}
WORKLOAD = json.loads((HERE / "workload.json").read_text())


def write_json(path, value):
    path.write_text(json.dumps(value) + "\n")


def app_source(source, layout):
    cli = ["bun", str(ROOT / "scripts/konae.ts")]
    subprocess.run([*cli, "init", "--dir", str(source), "--name", "Functions and Next"], check=True)
    settings_path = source / "konae.json"
    settings = json.loads(settings_path.read_text())
    signup = {"mode": "open", "allowlist": []}
    settings.update(slug="functions-next", visibility="public", signupPolicy=signup,
                    modules={"auth": {"on": True}, "actions": {"on": True},
                             "functions": {"on": True}, "files": {"on": True}})
    write_json(settings_path, settings)
    app = source / "app"
    (app / "index.html").write_text("""<!doctype html>
<html lang="en"><meta charset="utf-8"><title>Functions reference</title>
<main><h1>Functions reference</h1>
<p>The benchmark driver signs in synthetic users and checks the API responses.</p>
<p><a href="api/records/public">Public records</a></p></main>
<script type="module" src="./app.js"></script></html>
""")
    (app / "app.js").write_text("export {};\n")
    functions = app / "functions"
    functions.mkdir()
    shutil.copyfile(HERE / "schema.sql", app / "schema.sql")
    shutil.copyfile(HERE / "records.mjs", functions / "records.js")
    write_json(app / "package.json", {"private": True, "dependencies": {"hono": "4.13.13"}})
    subprocess.run(["npm", "install", "--no-audit", "--no-fund"], cwd=app, check=True)

    actions = {}
    declarations = {}
    for scope, access in CASES.items():
        requires_actor = scope == "member"
        owner = "?1" if requires_actor else "'public'"
        bind_actor = [{"source": "actor", "field": "id"}] if requires_actor else []
        at = len(bind_actor) + 1
        read, write = f"{scope}.read", f"{scope}.write"
        actions[read] = {"kind": "query", "access": access, "bindings": bind_actor,
                         "statement": f"SELECT id,value FROM records WHERE scope={owner} AND id LIKE 'seed-%' ORDER BY id LIMIT {WORKLOAD['rowsPerRead']}"}
        actions[write] = {"kind": "mutation", "access": access,
                          "statement": f"INSERT INTO records(scope,id,value) VALUES({owner},?{at},?{at+1})",
                          "bindings": [*bind_actor, {"source": "input", "key": "id", "type": "string", "maxLength": 36},
                                       {"source": "input", "key": "value", "type": "string", "maxLength": 256}]}
        (functions / f"{scope}.js").write_text(
            f'import {{ records }} from "./records.js";\nexport const handle = records("{scope}");\n'
        )
        declarations[scope] = {"entry": f"functions/{scope}.js", "mount": f"/api/records/{scope}",
                               "methods": ["GET", "POST"], "access": access, "actions": [read, write]}
        receive = f"receive-{scope}"
        (functions / f"{receive}.js").write_text(
            f'import {{ ingress }} from "./records.js";\nexport const handle = ingress("{scope}");\n'
        )
        declarations[receive] = {"entry": f"functions/{receive}.js", "mount": f"/api/ingress/{scope}",
                                 "methods": ["POST"], "access": access, "actions": []}
    if layout == "shared":
        routes = ",\n".join(f'  ["{rule["mount"]}", handle{index}]'
                             for index, rule in enumerate(declarations.values()))
        imports = "\n".join(f'import {{ handle as handle{index} }} from "./{name}.js";'
                              for index, name in enumerate(declarations))
        (functions / "shared.js").write_text(imports + f"""
const routes = new Map([
{routes}
]);
export function handle(request, context) {{
  const route = routes.get(new URL(request.url).pathname);
  return route ? route(request, context) : new Response("Unknown route", {{ status: 404 }});
}}
""")
        for rule in declarations.values():
            rule["entry"] = "functions/shared.js"
    write_json(app / "actions.json", {"version": 1, "actions": actions})
    write_json(app / "functions.json", {"version": 1, "functions": declarations})
    return settings["id"]


def app_folder(root, layout="separate"):
    source = root / "source"
    app_id = app_source(source, layout)
    cli = ["bun", str(ROOT / "scripts/konae.ts")]
    exported = root / "kernel/apps" / app_id
    subprocess.run([*cli, "export", "--dir", str(source), "--out", str(exported)], check=True)
    return exported


def unused_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def local_request(port, path, body=None, headers=None):
    request = Request(f"http://127.0.0.1:{port}{path}", data=body,
                      headers={"Host": HOST, "Origin": f"http://{HOST}", **(headers or {})})
    with urlopen(request, timeout=45) as response:
        return response.read(), response.headers


@contextmanager
def server(command, env, log_path, port, readiness, cwd=None):
    with log_path.open("w+") as log:
        process = subprocess.Popen(command, cwd=cwd, env=env, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 240
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError(f"{command[0]} exited before it was ready")
                try:
                    local_request(port, readiness)
                    break
                except HTTPError as error:
                    if error.code != 503:
                        raise
                except OSError:
                    pass
                time.sleep(.2)
            else:
                raise RuntimeError(f"{command[0]} did not become ready")
            yield process
        except Exception:
            log.flush()
            log.seek(0)
            print(log.read()[-7000:], flush=True)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


def seed(port, app, next_data):
    tokens = []
    for index in range(WORKLOAD["accounts"]):
        payload = json.dumps({"email": f"bench-{index}@example.test", "password": "synthetic fixture password"}).encode()
        body, headers = local_request(port, "/_konae/auth/signup", payload, {
            "Content-Type": "application/json", "X-Forwarded-For": f"192.0.2.{index+1}",
        })
        tokens.append({"actor": json.loads(body)["result"]["user"]["userId"],
                       "cookie": headers["Set-Cookie"].split(";", 1)[0]})
    databases = app / "data"
    next_data.mkdir()
    (next_data / "files").mkdir()
    with sqlite3.connect(databases / "database.sqlite") as db:
        db.execute("PRAGMA journal_mode=WAL")
        scopes = ["public", *(token["actor"] for token in tokens)]
        db.executemany("INSERT INTO records VALUES (?,?,?)", [
            (scope, f"seed-{n:04d}", f"value-{n:04d}-{scope[:4]}-" + "a" * WORKLOAD["valuePadding"])
            for scope in scopes for n in range(WORKLOAD["rowsPerScope"])
        ])
    for filename in ("database.sqlite", "identity.sqlite"):
        with sqlite3.connect(databases / filename) as source, sqlite3.connect(next_data / filename) as destination:
            source.backup(destination)
    return tokens


def verify(root, app, next_data):
    expected = json.loads((root / "verify.json").read_text())
    counts = {}
    for server_name, base in (("konae", app / "data"), ("next", next_data)):
        with sqlite3.connect(base / "database.sqlite") as db:
            records = db.execute("SELECT scope,id,value FROM records WHERE id NOT LIKE 'seed-%'").fetchall()
        saved = {(scope, record_id, value) for scope, record_id, value in records}
        writes = {tuple(item) for item in expected[server_name]["writes"]}
        assert saved == writes | {tuple(expected[server_name]["probe"])}, (server_name, len(saved), len(writes))
        files = expected[server_name]["files"]
        for file_id, size, digest in files:
            data = (base / "files" / f"{file_id}.blob").read_bytes()
            assert len(data) == size and hashlib.sha256(data).hexdigest() == digest, file_id
        # Untimed warmups also create files. The test verifies all timed uploads by id.
        counts[server_name] = {"rows": len(saved), "files": len(files)}
    return counts


def trace_phases(report, app):
    samples = report["results"]["konae"][0]["traces"]
    expected = {sample["traceId"] for sample in samples}
    path = app / ".konae/function-traces.jsonl"
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        records = {}
        if path.exists():
            for line in path.read_text().rpartition("\n")[0].splitlines():
                entry = json.loads(line)
                if entry["traceId"] in expected:
                    records[entry["traceId"]] = entry
        if set(records) == expected:
            break
        time.sleep(.05)
    else:
        raise RuntimeError(f"Captured {len(records)} of {len(expected)} expected Function traces")

    required = {"konae.function.worker_wait", "konae.function.blocking_wait",
                "konae.function.statement_wait", "konae.function.action_lock_wait",
                "konae.function.sqlite_open", "konae.sqlite"}
    for trace in records.values():
        assert not trace["truncated"] and required <= {span["name"] for span in trace["spans"]}, trace
    return [dict(sample, spans=records[sample["traceId"]]["spans"]) for sample in samples]


def prepare_next(build):
    shutil.copytree(HERE / "next", build, ignore=shutil.ignore_patterns("node_modules", ".next"))
    shutil.copyfile(HERE / "records.mjs", build / "records.mjs")
    subprocess.run(["npm", "ci", "--no-audit", "--no-fund"], cwd=build, check=True)
    subprocess.run(["npm", "run", "build"], cwd=build, check=True,
                   env={**os.environ, "NEXT_TELEMETRY_DISABLED": "1"})
    return build


def reprepare_changed_entry(root, app, command, env, port, cache, before):
    source = root / "source"
    entry = source / "app/functions/public.js"
    entry.write_text(entry.read_text() + "\nglobalThis.konaeReferenceRevision = 2;\n")
    subprocess.run(["bun", str(ROOT / "scripts/konae.ts"), "build", "--dir", str(source)], check=True)
    shutil.copytree(source / "server", app / "server", dirs_exist_ok=True)
    start = time.monotonic()
    with server(command, env, root / "reprepared.log", port, "/_konae/health"):
        ready_ms = (time.monotonic() - start) * 1000
        body, _ = local_request(port, "/api/records/public")
        assert len(json.loads(body)) == WORKLOAD["rowsPerRead"]
        after = set(cache.rglob("*.cwasm"))
        assert len(after - before) == 1 and before <= after
    return {"bootToReadyMs": round(ready_ms, 3), "newNativeObjects": len(after - before)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kernel", type=Path)
    parser.add_argument("--runner", type=Path)
    parser.add_argument("--preparer", type=Path)
    parser.add_argument("--next-build", type=Path,
                        help="Reuse a built Next.js fixture from the same source")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--emit-app", type=Path, help="Write the editable Konae fixture and exit")
    parser.add_argument("--layout", choices=("separate", "shared"), default="separate")
    parser.add_argument("--worker-slots", type=int, help="Override the worker slots without changing the workload")
    parser.add_argument("--reprepare", action="store_true",
                        help="Change one entry and time restart with a populated native cache")
    parser.add_argument("--sessions", type=int)
    parser.add_argument("--profile", choices=tuple(WORKLOAD["profiles"]), default="reference")
    args = parser.parse_args()
    if args.emit_app:
        app_source(args.emit_app.resolve(), args.layout)
        return
    if not all((args.kernel, args.runner, args.preparer, args.out)):
        parser.error("Supply the Kernel, runner, preparer and output path.")
    profile = WORKLOAD["profiles"][args.profile]
    traces = profile.get("captureTraces", False)
    args.sessions = args.sessions if args.sessions is not None else 1 if traces or args.profile == "smoke" else 5
    if args.sessions < 1:
        parser.error("Run at least one session")
    if args.worker_slots is not None and args.worker_slots < 1:
        parser.error("Use at least one worker slot.")
    if traces and args.sessions != 1:
        parser.error("The trace profile uses one session to fit in the local trace ring.")
    env = {key: value for key, value in os.environ.items() if not key.startswith(("KONAE_", "AWS_", "NEXT_", "BENCH_"))}
    with tempfile.TemporaryDirectory(prefix="konae-next-bench-") as directory:
        root = Path(directory)
        next_build = args.next_build.resolve() if args.next_build else prepare_next(root / "next")
        if (next_build / "records.mjs").read_bytes() != (HERE / "records.mjs").read_bytes():
            raise RuntimeError("The Next.js build must use the same records.mjs as the Konae fixture")
        app = app_folder(root, args.layout)
        next_data = root / "next-data"
        cache = root / "wasm-cache"
        cache.mkdir(mode=0o700)
        kernel_port, next_port = unused_port(), unused_port()
        kernel_env = dict(env, KONAE_DATA_DIR=str(root / "kernel"), KONAE_BIND="127.0.0.1",
                          KONAE_KERNEL_PORT=str(kernel_port), KONAE_PUBLIC_ORIGIN="http://localhost",
                          KONAE_HOST_SUFFIX="localhost", KONAE_TRUSTED_PROXIES="127.0.0.1",
                          KONAE_FUNCTIONS_RUNNER=str(args.runner.resolve()),
                          KONAE_FUNCTIONS_PREPARER=str(args.preparer.resolve()),
                          KONAE_FUNCTIONS_WASM_CACHE=str(cache), KONAE_FUNCTIONS_RUNNER_KIND="wasm",
                          KONAE_FUNCTIONS_DEVELOPMENT="1", KONAE_ACCOUNT_VERIFICATION="local",
                          KONAE_FILES_QUOTA_BYTES=str(2 * 1024**3),
                          KONAE_MAIL_TRANSPORT="development")
        worker_slots = args.worker_slots or profile.get("slots")
        if worker_slots is not None:
            kernel_env["KONAE_FUNCTIONS_APP_SLOTS"] = str(worker_slots)
        if "admissions" in profile:
            kernel_env["KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION"] = str(profile["admissions"])
        if traces:
            kernel_env["KONAE_EXECUTION_MODE"] = "test"
        command = [str(args.kernel.resolve())]
        load_started = os.getloadavg()
        boot_started = time.monotonic()
        with server(command, kernel_env, root / "kernel.log", kernel_port, "/_konae/health"):
            boot_ms = (time.monotonic() - boot_started) * 1000
            tokens = seed(kernel_port, app, next_data)
            write_json(root / "fixture.json", {"konae": kernel_port, "next": next_port, "tokens": tokens,
                                                "host": HOST, "workload": WORKLOAD})
            next_env = dict(env, BENCH_NEXT_DATA=str(next_data), NEXT_TELEMETRY_DISABLED="1")
            next_command = ["node", "node_modules/next/dist/bin/next", "start", "--hostname", "127.0.0.1", "--port", str(next_port)]
            with server(next_command, next_env, root / "next.log", next_port, "/api/records/public", next_build):
                subprocess.run(["node", str(HERE / "bench.mjs"), str(root), str(args.sessions), args.profile], check=True)
            counts = verify(root, app, next_data)
            report = json.loads((root / "report.json").read_text())
            if traces:
                report["tracePhases"] = trace_phases(report, app)
            manifest = json.loads((app / "server/manifest.json").read_text())
            native = set(cache.rglob("*.cwasm"))
            distinct_bundles = len(set(manifest["hashes"].values()))
            assert distinct_bundles == (1 if args.layout == "shared" else len(manifest["hashes"])) == len(native)
            report.update(verified=counts, platform=platform.platform(), cores=os.cpu_count(),
                          layout=args.layout, bootToReadyMs=round(boot_ms, 3),
                          workerSlots=worker_slots, admissions=profile.get("admissions"),
                          nativeObjects=len(native), nativeBytes=sum(path.stat().st_size for path in native),
                          loadStart=load_started, loadEnd=os.getloadavg(),
                          binaries={name: hashlib.sha256(getattr(args, name).read_bytes()).hexdigest()
                                    for name in ("kernel", "runner", "preparer")},
                          nextVersion=json.loads((next_build / "package.json").read_text())["dependencies"]["next"],
                          checkoutCommit=subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, cwd=ROOT).strip())
        if args.reprepare:
            report["changedEntry"] = reprepare_changed_entry(root, app, command, kernel_env, kernel_port, cache, native)
        args.out.parent.mkdir(parents=True, exist_ok=True)
        write_json(args.out, report)
        print(json.dumps({"verified": counts, "output": str(args.out)}, indent=2), flush=True)


if __name__ == "__main__":
    main()
