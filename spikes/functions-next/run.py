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


def write_json(path, value):
    path.write_text(json.dumps(value) + "\n")


def app_folder(root):
    source = root / "source"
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
                         "statement": f"SELECT id,value FROM records WHERE scope={owner} AND id LIKE 'seed-%' ORDER BY id LIMIT 20"}
        actions[write] = {"kind": "mutation", "access": access,
                          "statement": f"INSERT INTO records(scope,id,value) VALUES({owner},?{at},?{at+1})",
                          "bindings": [*bind_actor, {"source": "input", "key": "id", "type": "string", "maxLength": 36},
                                       {"source": "input", "key": "value", "type": "string", "maxLength": 256}]}
        (functions / f"{scope}.js").write_text(
            f'import {{ records }} from "./records.js";\nexport const handle = records("{scope}");\n'
        )
        declarations[scope] = {"entry": f"functions/{scope}.js", "mount": f"/api/records/{scope}",
                               "methods": ["GET", "POST"], "access": access, "actions": [read, write]}
    write_json(app / "actions.json", {"version": 1, "actions": actions})
    write_json(app / "functions.json", {"version": 1, "functions": declarations})
    exported = root / "kernel/apps" / settings["id"]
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
    for index in range(48):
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
            (scope, f"seed-{n:04d}", f"value-{n:04d}-{scope[:4]}-" + "a" * 96)
            for scope in scopes for n in range(256)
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kernel", type=Path, required=True)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--preparer", type=Path, required=True)
    parser.add_argument("--next-build", type=Path, required=True,
                        help="Directory with the built Next.js fixture and node_modules")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--sessions", type=int, default=5)
    parser.add_argument("--profile", choices=("default", "tuned"), default="default")
    args = parser.parse_args()
    if args.sessions < 1:
        parser.error("Run at least one session")
    env = {key: value for key, value in os.environ.items() if not key.startswith(("KONAE_", "AWS_", "NEXT_", "BENCH_"))}
    with tempfile.TemporaryDirectory(prefix="konae-next-bench-") as directory:
        root = Path(directory)
        app = app_folder(root)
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
        if args.profile == "tuned":
            kernel_env.update(KONAE_FUNCTIONS_APP_SLOTS="4", KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION="32")
        with server([str(args.kernel.resolve())], kernel_env, root / "kernel.log", kernel_port, "/_konae/health"):
            tokens = seed(kernel_port, app, next_data)
            write_json(root / "fixture.json", {"konae": kernel_port, "next": next_port, "tokens": tokens, "host": HOST})
            next_env = dict(env, BENCH_NEXT_DATA=str(next_data), NEXT_TELEMETRY_DISABLED="1")
            command = ["node", "node_modules/next/dist/bin/next", "start", "--hostname", "127.0.0.1", "--port", str(next_port)]
            with server(command, next_env, root / "next.log", next_port, "/api/records/public", args.next_build):
                subprocess.run(["node", str(HERE / "bench.mjs"), str(root), str(args.sessions), args.profile], check=True)
            counts = verify(root, app, next_data)
            report = json.loads((root / "report.json").read_text())
            report.update(verified=counts, platform=platform.platform(), cores=os.cpu_count(),
                          kernelCommit=subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, cwd=ROOT).strip())
            args.out.parent.mkdir(parents=True, exist_ok=True)
            write_json(args.out, report)
            print(json.dumps({"verified": counts, "output": str(args.out)}, indent=2), flush=True)


if __name__ == "__main__":
    main()
