#!/usr/bin/env python3
"""Compare one Wasm component per Function with one shared by the HTTP fixture."""

import argparse
from contextlib import closing
import http.client
import json
import os
from pathlib import Path
import platform
import runpy
import sqlite3
import statistics
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
fixture = runpy.run_path(str(ROOT / "spikes/functions-next/run.py"))
HOST = fixture["HOST"]
CLI = ["bun", str(ROOT / "scripts/konae.ts")]


def write_json(path, value):
    path.write_text(json.dumps(value) + "\n")


def handler(index, count):
    return f"""
async (request, context) => {{
  const before = [globalThis.probe ?? null, Array.prototype.probe ?? null];
  globalThis.probe = Array.prototype.probe = {index};
  if (request.method === 'POST') {{
    const {{delta}} = await request.json();
    await context.actions.call('c{index}.bump', {{delta}});
  }}
  const cross = new URL(request.url).searchParams.has('cross');
  const rows = await context.actions.call(cross ? 'c{(index + 1) % count}.read' : 'c{index}.read', {{}});
  return Response.json({{route: {index}, before, value: rows[0].value}});
}}
""".strip()


def make_app(root, layout, count):
    source = root / "source"
    subprocess.run([*CLI, "init", "--dir", str(source), "--name", "Shared component fixture"],
                   cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
    settings_file = source / "konae.json"
    settings = json.loads(settings_file.read_text())
    settings.update(slug=HOST.split(".")[0], visibility="public",
                    signupPolicy={"mode": "open", "allowlist": []},
                    modules={name: {"on": True} for name in ("auth", "actions", "functions")})
    write_json(settings_file, settings)
    app = source / "app"
    functions_dir = app / "functions"
    functions_dir.mkdir()
    entries = {}
    actions = {}
    for index in range(count):
        access = "authenticated" if index % 2 else "anonymous"
        mount = f"/api/f{index}"
        entries[f"f{index}"] = {
            "entry": "functions/shared.js" if layout == "shared" else f"functions/f{index}.js",
            "mount": mount, "methods": ["GET", "POST"], "access": access,
            "actions": [f"c{index}.read", f"c{index}.bump"],
        }
        actions[f"c{index}.read"] = {"kind": "query", "access": access, "bindings": [],
                                    "statement": f"SELECT value FROM counters WHERE id = {index} LIMIT 1"}
        actions[f"c{index}.bump"] = {"kind": "mutation", "access": access,
                                    "bindings": [{"source": "input", "key": "delta", "type": "number"}],
                                    "statement": f"UPDATE counters SET value = value + ?1 WHERE id = {index}"}
        if layout == "separate":
            (functions_dir / f"f{index}.js").write_text("export const handle = " + handler(index, count) + ";\n")
    if layout == "shared":
        routes = ",\n".join(f"['/api/f{index}', {handler(index, count)}]" for index in range(count))
        (functions_dir / "shared.js").write_text(f"""
const routes = new Map([
{routes}
]);
export async function handle(request, context) {{
  const route = routes.get(new URL(request.url).pathname);
  return route ? route(request, context) : new Response('Unknown route', {{status: 404}});
}}
""".lstrip())
    (app / "schema.sql").write_text("CREATE TABLE IF NOT EXISTS counters (id INTEGER PRIMARY KEY, value INTEGER NOT NULL);\n")
    write_json(app / "actions.json", {"version": 1, "actions": actions})
    write_json(app / "functions.json", {"version": 1, "functions": entries})
    exported = root / "kernel/apps" / settings["id"]
    subprocess.run([*CLI, "export", "--dir", str(source), "--out", str(exported)],
                   cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
    hashes = json.loads((exported / "server/manifest.json").read_text())["hashes"]
    assert len(hashes) == count, hashes
    distinct = len(set(hashes.values()))
    assert distinct == (1 if layout == "shared" else count), hashes
    return exported, distinct


def request(connection, path, body=None, cookie=None):
    headers = {"Host": HOST, "Origin": f"http://{HOST}"}
    if cookie:
        headers["Cookie"] = cookie
    if body is not None:
        headers["Content-Type"] = "application/json"
        headers["Idempotency-Key"] = os.urandom(12).hex()
    start = time.perf_counter_ns()
    connection.request("GET" if body is None else "POST", path, body, headers)
    response = connection.getresponse()
    result = response.read()
    elapsed = (time.perf_counter_ns() - start) / 1_000_000
    return response.status, json.loads(result), elapsed


def exercise(port, count, cookie, values, iterations):
    results = {"firstGetMs": [], "getMs": [], "postMs": [], "verified": 0}
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=12)) as connection:
        status, _, _ = request(connection, "/api/f1")
        assert status == 401, status
        results["verified"] += 1
        for index in range(count):
            status, body, elapsed = request(connection, f"/api/f{index}", cookie=cookie if index % 2 else None)
            assert (status, body) == (200, {"route": index, "before": [None, None], "value": values[index]}), body
            results["firstGetMs"].append(elapsed)
            results["verified"] += 1
        for index in range(count):
            status, body, _ = request(connection, f"/api/f{index}?cross=1", cookie=cookie)
            assert status == 403 and body["code"] == "function.action-not-allowed", (status, body)
            results["verified"] += 1
        for iteration in range(iterations):
            index = iteration % count
            route = f"/api/f{index}"
            actor = cookie if index % 2 else None
            status, body, elapsed = request(connection, route, cookie=actor)
            assert (status, body) == (200, {"route": index, "before": [None, None], "value": values[index]}), body
            results["getMs"].append(elapsed)
            status, body, elapsed = request(connection, route, body=b'{"delta":1}', cookie=actor)
            values[index] += 1
            assert (status, body) == (200, {"route": index, "before": [None, None], "value": values[index]}), body
            results["postMs"].append(elapsed)
            results["verified"] += 2
    return results


def benchmark(args, count):
    with tempfile.TemporaryDirectory(prefix="konae-shared-component-") as directory:
        root = Path(directory)
        layouts = {}
        for layout in ("separate", "shared"):
            case = root / layout
            app, distinct = make_app(case, layout, count)
            cache = case / "cache"
            cache.mkdir(mode=0o700)
            port = fixture["unused_port"]()
            env = {key: value for key, value in os.environ.items() if not key.startswith(("KONAE_", "AWS_"))}
            env.update(KONAE_DATA_DIR=str(case / "kernel"), KONAE_BIND="127.0.0.1",
                       KONAE_KERNEL_PORT=str(port), KONAE_PUBLIC_ORIGIN="http://localhost",
                       KONAE_HOST_SUFFIX="localhost", KONAE_FUNCTIONS_RUNNER=str(args.runner.resolve()),
                       KONAE_FUNCTIONS_PREPARER=str(args.preparer.resolve()), KONAE_FUNCTIONS_WASM_CACHE=str(cache),
                       KONAE_FUNCTIONS_RUNNER_KIND="wasm", KONAE_FUNCTIONS_DEVELOPMENT="1",
                       KONAE_ACCOUNT_VERIFICATION="local", KONAE_MAIL_TRANSPORT="development")
            layouts[layout] = dict(port=port, env=env, cache=cache, database=app / "data/database.sqlite",
                                   log=case / "kernel.log", cookie=None, values=[0] * count, distinct=distinct, rounds=[])
        for session in range(args.sessions):
            order = tuple(layouts)
            if session % 2:
                order = order[::-1]
            for layout in order:
                case = layouts[layout]
                start = time.perf_counter_ns()
                with fixture["server"]([str(args.kernel.resolve())], case["env"], case["log"],
                                       case["port"], "/_konae/health"):
                    ready_ms = (time.perf_counter_ns() - start) / 1_000_000
                    if case["cookie"] is None:
                        with sqlite3.connect(case["database"]) as db:
                            db.executemany("INSERT INTO counters VALUES (?,0)", [(index,) for index in range(count)])
                        _, headers = fixture["local_request"](case["port"], "/_konae/auth/signup",
                            b'{"email":"bench@example.test","password":"synthetic fixture password"}',
                            {"Content-Type": "application/json"})
                        case["cookie"] = headers["Set-Cookie"].split(";", 1)[0]
                    result = exercise(case["port"], count, case["cookie"], case["values"], args.iterations)
                    result["bootToReadyMs"] = ready_ms
                with sqlite3.connect(case["database"]) as db:
                    assert [row[0] for row in db.execute("SELECT value FROM counters ORDER BY id")] == case["values"]
                case["rounds"].append(result)
                print(f'{count} Functions, {layout}, session {session + 1}, {result["verified"]} verified', flush=True)
        report = {}
        for layout, case in layouts.items():
            native = tuple(case["cache"].rglob("*.cwasm"))
            assert len(native) == case["distinct"], (layout, native)
            rounds = case["rounds"]
            report[layout] = dict(nativeObjects=len(native), nativeBytes=sum(path.stat().st_size for path in native),
                                  distinctBundles=case["distinct"], rounds=rounds,
                                  medianOfRoundGetP50Ms=statistics.median(statistics.median(row["getMs"]) for row in rounds),
                                  medianOfRoundPostP50Ms=statistics.median(statistics.median(row["postMs"]) for row in rounds))
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("kernel", "preparer", "runner", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--functions", type=int, nargs="+", default=[3])
    parser.add_argument("--sessions", type=int, default=5)
    parser.add_argument("--iterations", type=int, default=15)
    args = parser.parse_args()
    if any(count < 2 or count > 30 for count in args.functions) or args.sessions < 1 or args.iterations < 1:
        parser.error("Use 2 to 30 Functions and at least one session and iteration.")
    report = {"platform": platform.platform(), "cases": {}}
    for count in args.functions:
        report["cases"][count] = benchmark(args, count)
        write_json(args.out, report)


if __name__ == "__main__":
    main()
