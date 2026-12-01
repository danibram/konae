"""Exercise Go and TypeScript functions through one development Kernel."""

import argparse
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import math
import os
from pathlib import Path
import shlex
import shutil
import socket
import statistics
import subprocess
import sys
import time
import uuid

from prepare import SPIKE, TOOLS, digest, go_marker, trace

APP = "go-spike"
HOST = f"{APP}.localhost"
PASSWORD = "local-spike-passphrase"
LANGUAGES = ("go", "ts")


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def fixture(root):
    folder = root / "apps" / APP
    sources = folder / "app"
    server = folder / "server"
    functions = sources / "functions"
    for directory in (functions, server, folder / "dist"):
        directory.mkdir(parents=True, exist_ok=False)
    write_json(folder / "konae.json", {
        "id": APP, "name": "Go spike", "slug": APP, "visibility": "public",
        "signupPolicy": {"mode": "open", "allowlist": []}, "signInMethods": ["password"],
        "kernel": "0.12.1", "manifest": {"version": 1},
        "modules": {name: {"on": True} for name in ("auth", "actions", "functions")},
    })
    (folder / "dist/index.html").write_text("<!doctype html><title>Go spike</title>")
    for name in ("actions.json", "schema.sql"):
        shutil.copyfile(SPIKE / "fixtures" / name, sources / name)
    shutil.copyfile(SPIKE / "fixtures/orders.ts", functions / "ts.ts")
    (functions / "go.js").write_bytes(go_marker())
    shutil.copyfile(functions / "go.js", server / "go.mjs")
    subprocess.run([
        TOOLS / "node_modules/.bin/esbuild", functions / "ts.ts",
        "--bundle", "--format=esm", "--target=es2022", f"--outfile={server / 'ts.mjs'}",
    ], check=True)
    manifest = {"version": 1, "functions": {
        language: {
            "entry": f"functions/{'go.js' if language == 'go' else 'ts.ts'}",
            "mount": f"/api/{language}", "methods": ["GET", "POST"],
            "access": "authenticated", "actions": ["orders.create", "orders.read", "orders.update"],
        }
        for language in LANGUAGES
    }}
    write_json(sources / "functions.json", manifest)
    write_json(server / "manifest.json", {
        "version": 1, "abi": "konae-functions/1", "manifest": manifest,
        "hashes": {language: digest((server / f"{language}.mjs").read_bytes()) for language in LANGUAGES},
    })


def wrapper(path, command, environment):
    quote = shlex.quote
    prefix = "\n".join(f"export {key}={quote(str(value))}" for key, value in environment.items())
    path.write_text(f"#!/bin/sh\n{prefix}\nexec {shlex.join(map(str, command))} \"$@\"\n")
    path.chmod(0o700)
    return path


@contextmanager
def running(root, kernel, runner):
    cache = root / "cache"
    cache.mkdir()
    scratch = root / "tmp"
    scratch.mkdir()
    trace_file = root / "prepare.jsonl"
    tool_settings = (
        "HOME", "GOCACHE", "GOMODCACHE", "KONAE_GO", "KONAE_COMPONENTIZE_GO",
        "KONAE_JCO", "KONAE_NODE", "KONAE_STARLING_TOOLS",
    )
    inherited = {key: os.environ[key] for key in tool_settings if key in os.environ}
    helper = wrapper(root / "preparer", [sys.executable, SPIKE / "prepare.py"], {
        **inherited, "TMPDIR": scratch, "KONAE_GO_SPIKE_TRACE": trace_file,
    })
    launcher = wrapper(root / "runner", [sys.executable, "-B", Path(__file__).resolve(), "runner", runner],
                       {"KONAE_GO_SPIKE_TRACE": trace_file})
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    env = {
        "KONAE_DATA_DIR": str(root), "KONAE_KERNEL_PORT": str(port),
        "KONAE_BIND": "127.0.0.1", "KONAE_HOST_SUFFIX": "localhost",
        "KONAE_PUBLIC_ORIGIN": f"http://localhost:{port}", "KONAE_EXECUTION_MODE": "test",
        "KONAE_MAIL_TRANSPORT": "development", "KONAE_ACCOUNT_VERIFICATION": "local",
        "KONAE_FUNCTIONS_DEVELOPMENT": "1", "KONAE_FUNCTIONS_RUNNER_KIND": "wasm",
        "KONAE_FUNCTIONS_RUNNER": str(launcher), "KONAE_FUNCTIONS_PREPARER": str(helper),
        "KONAE_FUNCTIONS_WASM_CACHE": str(cache), "KONAE_FUNCTIONS_TIMEOUT_MS": "1500",
        "KONAE_FUNCTIONS_IDLE_MS": "2000", "KONAE_FUNCTIONS_APP_SLOTS": "1",
    }
    with (root / "kernel.log").open("w") as log:
        process = subprocess.Popen([kernel], env=env, stdout=log, stderr=subprocess.STDOUT)
        try:
            end = time.monotonic() + 360
            while time.monotonic() < end and process.poll() is None:
                try:
                    if request(port, "GET", "/_konae/health")[0] == 200:
                        break
                except OSError:
                    time.sleep(0.05)
            else:
                raise RuntimeError("Kernel did not start")
            yield port, process.pid
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=10)


def request(port, method, path, cookie=None, value=None, key=None):
    headers = {"Host": HOST}
    if cookie:
        headers["Cookie"] = cookie
    if value is not None:
        headers["Content-Type"] = "application/json"
    if key:
        headers["Idempotency-Key"] = key
    connection = HTTPConnection("127.0.0.1", port, timeout=35)
    start = time.monotonic()
    try:
        connection.request(method, path, json.dumps(value) if value is not None else None, headers)
        response = connection.getresponse()
        raw = response.read()
        elapsed = (time.monotonic() - start) * 1000
        try:
            body = json.loads(raw)
        except ValueError:
            body = raw.decode(errors="replace")
        return response.status, body, elapsed, response.getheader("Set-Cookie")
    finally:
        connection.close()


def user(port, name, operation="signup"):
    status, body, _, cookie = request(port, "POST", f"/_konae/auth/{operation}",
                                      value={"email": f"{name}@example.test", "password": PASSWORD})
    assert (status, bool(cookie)) == (200, True), (status, body)
    return cookie.split(";")[0]


def check(port, language, method, cookie, expected, suffix="", value=None, show=True):
    path = f"/api/{language}{suffix}"
    key = str(uuid.uuid4()) if method == "POST" else None
    status, body, elapsed, _ = request(port, method, path, cookie, value, key)
    if show:
        print(json.dumps({"request": f"{method} {path}", "sent": value,
                          "status": status, "body": body, "ms": round(elapsed, 3)}), flush=True)
    assert expected == (status, body), (method, path, expected, status, body)
    return elapsed


def workers(parent):
    process_list = subprocess.check_output(["/bin/ps", "-axo", "pid=,ppid=,rss=,command="], text=True)
    children = []
    for line in process_list.splitlines():
        pid, ppid, rss, command = line.split(maxsplit=3)
        if int(ppid) == parent and "--function-worker" in command:
            children.append((int(pid), int(rss)))
    return children


def wait_idle(pid):
    end = time.monotonic() + 10
    while workers(pid):
        assert time.monotonic() < end, "Worker did not retire"
        time.sleep(0.05)


def row(quantity, order_id=1):
    return 200, [{"id": order_id, "quantity": quantity}]


def benchmark(port, pid, alice, runs):
    for index, language in enumerate(LANGUAGES):
        if index:
            time.sleep(10.1)
        wait_idle(pid)
        first = check(port, language, "GET", alice, row(7))
        [(first_pid, first_rss)] = workers(pid)
        get = []
        post = []
        for _ in range(runs):
            get.append(check(port, language, "GET", alice, row(7), show=False))
            post.append(check(port, language, "POST", alice, row(7),
                              value={"id": 1, "quantity": 7}, show=False))
        [(last_pid, last_rss)] = workers(pid)
        assert first_pid == last_pid, (first_pid, last_pid)
        percentiles = lambda values: [statistics.median(values), sorted(values)[math.ceil(.95 * len(values)) - 1]]
        print(json.dumps({
            "language": language, "runs": runs, "first_ms": first,
            "get_p50_p95_ms": percentiles(get), "post_p50_p95_ms": percentiles(post),
            "rss_first_kib": first_rss, "rss_last_kib": last_rss, "worker": first_pid,
        }), flush=True)


def verify(port, pid, runs):
    alice = user(port, "alice")
    bob = user(port, "bob")
    check(port, "go", "POST", alice, row(2), "/create", {"id": 1, "quantity": 2})
    check(port, "ts", "POST", bob, row(4, 2), "/create", {"id": 2, "quantity": 4})
    for language in LANGUAGES:
        check(port, language, "GET", None, (401, {
            "code": "authentication-required", "error": "authentication-required",
        }))
        check(port, language, "GET", alice, row(2))
        check(port, language, "GET", bob, row(4, 2))
        check(port, language, "POST", bob, (403, {
            "code": "function.action-refused", "error": "Only the order owner can change it.",
        }), value={"id": 1, "quantity": 999})
        check(port, language, "POST", alice, (400, {"error": "invalid_input"}),
              value={"id": 1, "quantity": 0})
    for language in LANGUAGES:
        other = "ts" if language == "go" else "go"
        check(port, language, "POST", alice, row(7), value={"id": 1, "quantity": 7})
        check(port, other, "GET", alice, row(7))
        before = workers(pid)
        check(port, language, "POST", alice, (504, {
            "code": "deadline_exceeded", "error": "The function exceeded its execution budget.",
        }), "/spin", {"id": 1, "quantity": 999})
        check(port, other, "GET", alice, row(7))
        after = workers(pid)
        print(json.dumps({"language": language, "worker_before_timeout": [child[0] for child in before],
                          "worker_after_timeout": [child[0] for child in after]}), flush=True)
    benchmark(port, pid, alice, runs)


def main():
    if sys.argv[1:2] == ["runner"]:
        _, _, binary, *args = sys.argv
        if args[:1] == ["--compile-component"]:
            start = time.monotonic()
            result = subprocess.run([binary, *args])
            if result.returncode == 0:
                output = Path(args[1])
                source = next(output.parent.glob("*.mjs"))
                trace(stage="native", input=source.name, bytes=output.stat().st_size,
                      ms=(time.monotonic() - start) * 1000)
            sys.exit(result.returncode)
        os.execv(binary, [binary, *args])
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("kernel", type=Path)
    parser.add_argument("runner", type=Path)
    parser.add_argument("--runs", type=int, default=30)
    args = parser.parse_args()
    if not 1 <= args.runs <= 50:
        parser.error("--runs must be between 1 and 50 to stay inside the request rate limit")
    root = args.root.resolve()
    root.mkdir(mode=0o700)
    kernel, runner = args.kernel.resolve(), args.runner.resolve()
    fixture(root)
    with running(root, kernel, runner) as (port, pid):
        verify(port, pid, args.runs)
    moved = root / "destination"
    (moved / "apps").mkdir(parents=True)
    shutil.copytree(root / "apps" / APP, moved / "apps" / APP)
    with running(moved, kernel, runner) as (port, _):
        alice = user(port, "alice", "login")
        bob = user(port, "bob", "login")
        check(port, "go", "GET", alice, row(7))
        check(port, "go", "GET", bob, row(4, 2))


if __name__ == "__main__":
    main()
