"""Compare Functions in a Kernel image and in the last release, on a synthetic Hono app on native Linux."""
from contextlib import ExitStack, contextmanager
from http.client import HTTPConnection
from pathlib import Path
from statistics import median
import argparse
import json
import os
import platform
import subprocess
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
HOST = "functions-performance.localhost"
IDLE_MS = 700
PATHS = ("/api/first", "/api/second")


def run(*command, **kwargs):
    subprocess.run(command, check=True, **kwargs)


def output(*command):
    return subprocess.check_output(command, text=True).strip()


def write_json(path, value):
    path.write_text(json.dumps(value) + "\n")


def export_app(directory):
    directory.mkdir()
    source = directory / "source"
    run("bun", str(ROOT / "scripts/konae.ts"), "init", "--dir", str(source),
        "--name", "Functions performance")
    settings_path = source / "konae.json"
    settings = json.loads(settings_path.read_text())
    signup = {"mode": "open", "allowlist": []}
    settings.update(slug="functions-performance", visibility="private", signupPolicy=signup,
                    modules={"auth": {"on": True, "signupPolicy": signup},
                             "actions": {"on": True}, "functions": {"on": True}})
    write_json(settings_path, settings)
    app = source / "app"
    functions = app / "functions"
    functions.mkdir()
    (app / "schema.sql").write_text("CREATE TABLE IF NOT EXISTS counter(id INTEGER PRIMARY KEY, n INTEGER NOT NULL);\n")
    write_json(app / "actions.json", {"version": 1, "actions": {
        "counter.read": {"kind": "query", "access": "authenticated", "bindings": [],
                         "statement": "SELECT n FROM counter WHERE id=1 LIMIT 1"},
        "counter.add": {"kind": "mutation", "access": "authenticated", "bindings": [],
                        "statement": "INSERT INTO counter VALUES (1,1) ON CONFLICT(id) DO UPDATE SET n=n+1"},
    }})
    declarations = {}
    for mount in PATHS:
        name = mount.rsplit("/", 1)[1]
        declarations[name] = {"entry": f"functions/{name}.js", "mount": mount,
                              "access": "authenticated", "methods": ["GET", "POST"],
                              "actions": ["counter.read", "counter.add"]}
        (functions / f"{name}.js").write_text(f"""
import {{ Hono }} from "hono";
import {{ TrieRouter }} from "hono/router/trie-router";

const app = new Hono({{ router: new TrieRouter() }});
for (let i = 0; i < 30; i++) app.get("{mount}/fixed/" + i, (c) => c.json({{ i }}));
app.get("{mount}/:id", (c) => c.json({{ id: c.req.param("id") }}));
app.on(["GET", "POST"], "{mount}", async (c) => {{
    if (c.req.method === "POST") {{
        await c.req.json();
        await c.env.actions.call("counter.add", {{}});
    }}
    const rows = await c.env.actions.call("counter.read", {{}});
    return c.json({{ path: "{mount}", n: rows[0]?.n ?? 0 }});
}});
export function handle(request, context) {{ return app.fetch(request, context); }}
""")
    write_json(app / "functions.json", {"version": 1, "functions": declarations})
    write_json(app / "package.json", {"private": True, "dependencies": {"hono": "4.13.13"}})
    run("npm", "install", "--no-audit", "--no-fund", cwd=app)
    folders = directory / "apps"
    folders.mkdir()
    exported = folders / settings["id"]
    run("bun", str(ROOT / "scripts/konae.ts"), "export", "--dir", str(source), "--out", str(exported))
    return folders


class Client:
    def __init__(self, port):
        self.connection = HTTPConnection("127.0.0.1", port, timeout=10)
        self.cookie = ""
        self.n = 0
        payload = {"email": "functions@example.test", "password": "synthetic benchmark password"}
        _, response = self.request("POST", "/_konae/auth/signup", payload)
        self.cookie = response.getheader("Set-Cookie").split(";", 1)[0]

    def request(self, method, path, payload=None):
        headers = {"Host": HOST, "Origin": f"http://{HOST}", "Cookie": self.cookie}
        if payload is not None:
            headers.update({"Content-Type": "application/json", "Idempotency-Key": uuid.uuid4().hex})
        start = time.perf_counter_ns()
        self.connection.request(method, path, json.dumps(payload) if payload is not None else None, headers)
        response = self.connection.getresponse()
        body = response.read()
        elapsed = (time.perf_counter_ns() - start) / 1e6
        assert response.status == 200, (path, response.status, body)
        return elapsed, response if path.startswith("/_konae/") else json.loads(body)

    def counter(self, method, path):
        if method == "POST":
            self.n += 1
        elapsed, body = self.request(method, path, {} if method == "POST" else None)
        assert body == {"path": path, "n": self.n}, body
        return round(elapsed, 3)


@contextmanager
def kernel(image, folders):
    container = output(
        "docker", "run", "-d", "--cgroupns", "private", "-p", "127.0.0.1::8787",
        "--cap-add", "SETUID", "--cap-add", "SETGID", "--cap-add", "KILL",
        "-v", f"{folders}:/kernel/apps", "-e", f"KONAE_FUNCTIONS_IDLE_MS={IDLE_MS}",
        "-e", "KONAE_HOST_SUFFIX=localhost", "-e", "KONAE_PUBLIC_ORIGIN=http://localhost", image,
    )
    try:
        port = int(output("docker", "port", container, "8787").rsplit(":", 1)[1])
        deadline = time.monotonic() + 240
        while time.monotonic() < deadline:
            connection = HTTPConnection("127.0.0.1", port, timeout=1)
            try:
                connection.request("GET", "/_konae/health")
                if connection.getresponse().status == 200:
                    break
            except OSError:
                pass
            finally:
                connection.close()
            if output("docker", "inspect", "-f", "{{.State.Running}}", container) == "false":
                raise RuntimeError(f"{image} exited during startup")
            time.sleep(0.5)
        else:
            raise RuntimeError(f"{image} failed to start")
        client = Client(port)
        try:
            yield container, client
        finally:
            client.connection.close()
    except Exception:
        subprocess.run(["docker", "logs", container], check=False)
        raise
    finally:
        subprocess.run(["docker", "rm", "-fv", container], check=False, stdout=subprocess.DEVNULL)


def workers(container):
    processes = output("docker", "top", container, "-eo", "pid,args")
    return {line.split(maxsplit=1)[0] for line in processes.splitlines()
            if "--function-worker" in line}


def measure(container, client, samples):
    # Prime both components and the HTTP connection before taking warm samples.
    for path in PATHS:
        client.counter("GET", path)
    results = {}
    for case, method, paths in (("get", "GET", PATHS[:1]), ("post", "POST", PATHS[:1]),
                                ("alternating", "GET", PATHS)):
        series = {path: [] for path in paths}
        for index in range(samples):
            path = paths[index % len(paths)]
            series[path].append(client.counter(method, path))
            time.sleep(.11)
        results[case] = series
    results["cold"] = {path: [] for path in PATHS}
    for path in PATHS * 5:
        deadline = time.monotonic() + 5
        while workers(container):
            if time.monotonic() >= deadline:
                raise RuntimeError("An idle worker did not retire")
            time.sleep(.1)
        results["cold"][path].append(client.counter("GET", path))
        assert workers(container), "The cold request did not start a worker"
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--previous", required=True, help="Kernel image of the last release")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--sessions", type=int, default=5)
    parser.add_argument("--samples", type=int, default=40)
    args = parser.parse_args()
    if platform.system() != "Linux" or args.sessions < 1 or args.samples < 2:
        parser.error("Run on native Linux with at least one session and two samples")
    with tempfile.TemporaryDirectory(prefix="konae-functions-perf-") as scratch:
        root = Path(scratch)
        os.chmod(root, 0o755)
        images = {"candidate": args.image, "previous": args.previous}
        runs = {side: [] for side in images}
        with ExitStack() as stack:
            kernels = {side: stack.enter_context(kernel(image, export_app(root / side)))
                       for side, image in images.items()}
            for session in range(args.sessions):
                for side in (images if session % 2 == 0 else reversed(images)):
                    runs[side].append(measure(*kernels[side], args.samples))

    ratios = {}
    for case in ("get", "post", "alternating"):
        for path in runs["candidate"][0][case]:
            centers = {side: median(median(run[case][path]) for run in runs[side]) for side in runs}
            ratios[f"{case}:{path}"] = round(centers["candidate"] / centers["previous"], 3)
    cold_max = max(sample for run in runs["candidate"] for series in run["cold"].values() for sample in series)
    report = {"kernel": platform.release(), "arch": platform.machine(), "images": images,
              "git": output("git", "-C", str(ROOT), "rev-parse", "HEAD"),
              "toPrevious": ratios, "coldMaxMs": cold_max, "sessions": runs}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    write_json(args.out, report)
    print({key: value for key, value in report.items() if key != "sessions"})
    assert max(ratios.values()) <= 1.5 and cold_max < 250, "ADR-0017 latency guard failed"


if __name__ == "__main__":
    main()
