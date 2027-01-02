"""Run k6 against disposable Kernel containers on a Linux benchmark host."""
import argparse
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import sqlite3
import statistics
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
CASES = [(method, f"/api/{prefix}{target}")
         for target in ("plain", "data") for method in ("GET", "POST") for prefix in ("", "me/")]


def command(*args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True, **kwargs).stdout.strip()


class Kernel:
    def __init__(self, folder, port):
        self.folder = folder
        self.port = port
        self.host = f"fnbench.localhost:{port}"
        self.database = folder / "apps/app_fnbench/data/database.sqlite"
        self.cookies = []

    def request(self, method, path, body=None, cookie=None, expected=200):
        client = http.client.HTTPConnection("127.0.0.1", self.port, timeout=15)
        headers = {"Host": self.host, "Origin": "http://" + self.host, "Accept": "application/json",
                   "Content-Type": "application/json", "X-Forwarded-For": "10.2." + ".".join(map(str, secrets.token_bytes(2)))}
        if cookie:
            headers["Cookie"] = cookie
        if body and "id" in body:
            headers["Idempotency-Key"] = body["id"]
        try:
            client.request(method, path, json.dumps(body) if body else None, headers)
            reply = client.getresponse()
            payload = reply.read()
            if reply.status != expected:
                raise RuntimeError(f"{path} returned {reply.status}, expected {expected}")
            return reply.getheaders(), json.loads(payload)
        finally:
            client.close()

    def seed(self, accounts):
        for target in ("plain", "data"):
            self.request("GET", "/api/me/" + target, expected=401)
        self.scopes = []
        for index in range(accounts):
            headers, response = self.request("POST", "/_konae/auth/signup", {
                "email": f"member{index}@bench.example.test", "password": secrets.token_hex(16) + "Q4!"})
            cookie = next(value.split(";", 1)[0] for name, value in headers
                          if name.lower() == "set-cookie" and "session" in value.split("=", 1)[0])
            self.scopes.append(response["result"]["user"]["userId"])
            self.cookies.append(cookie)
            self.seed_rows("/api/me/data", index, 2, cookie)
        self.seed_rows("/api/data", "public", 10, None)
        with contextlib.closing(self.connect()) as db:
            seeds = set(db.execute("SELECT scope, id, value FROM records"))
            expected = {(scope, f"seed-{i}-{row}", "v" * 200)
                        for i, scope in enumerate(self.scopes) for row in range(2)}
            expected.update(("public", f"seed-public-{i}", "v" * 200) for i in range(10))
            if seeds != expected:
                raise RuntimeError("The fixture did not store the expected rows")
        if len(set(self.scopes + ["public"])) != accounts + 1:
            raise RuntimeError("Account seeds share a scope")

    def seed_rows(self, path, scope, count, cookie):
        for i in range(count):
            key = f"seed-{scope}-{i}"
            _, reply = self.request("POST", path, {"id": key, "value": "v" * 200}, cookie)
            if reply != {"ok": True, "id": key}:
                raise RuntimeError("Unexpected seed reply")

    def connect(self):
        return sqlite3.connect(self.database.as_uri() + "?mode=ro", uri=True)

    def measure(self, case, run, vus, seconds):
        method, path = case
        scopes = self.scopes if "/me/" in path else ["public"]
        writes = path.endswith("/data") and method == "POST"
        if writes:
            with contextlib.closing(self.connect()) as db:
                before = db.execute("SELECT count(*) FROM records").fetchone()[0]
        config = self.folder.parent / "config.json"
        config.write_text(json.dumps(dict(host=self.host, port=self.port, cookies=self.cookies,
                                          method=method, path=path, run=run, vus=vus, seconds=seconds)))
        result = json.loads(command("k6", "run", "--quiet", "--no-color", str(HERE / "load.js"),
                                    env={"PATH": os.environ["PATH"], "K6_NO_USAGE_REPORT": "true", "CONFIG": str(config)}))
        count = result["correct"]
        if not (count > 0 and result["requests"] == result["iterations"] == count and not result["dropped"]):
            raise RuntimeError(f"Invalid {case} run {run}: {result}")
        if not seconds and count != 16:
            raise RuntimeError(f"Incomplete smoke run {run}")
        if writes:
            with contextlib.closing(self.connect()) as db:
                after = db.execute("SELECT count(*) FROM records").fetchone()[0]
                written = set(db.execute("SELECT scope, id, value FROM records WHERE id GLOB ?", (f"write-{run}-*",)))
            expected = {(scopes[i % len(scopes)], f"write-{run}-{i}", "v" * 200) for i in range(count)}
            if written != expected or after - before != count:
                raise RuntimeError(f"Wrong committed rows for {case} run {run}")
        return {**result, "rps": count * 1000 / result["elapsed_ms"]}


@contextlib.contextmanager
def serve(engine, image, app, folder, port):
    target = folder / "apps/app_fnbench"
    shutil.copytree(app, target)
    shutil.chown(target, 10001, 10001)
    for entry in target.rglob("*"):
        shutil.chown(entry, 10001, 10001)
    kernel = Kernel(folder, port)
    container = command(engine, "run", "-d", "--network", "host", "-v", f"{folder}:/kernel:Z",
                        "-e", "KONAE_BIND=127.0.0.1", "-e", f"KONAE_KERNEL_PORT={port}",
                        "-e", "KONAE_DATA_DIR=/kernel", "-e", f"KONAE_PUBLIC_ORIGIN=http://localhost:{port}",
                        "-e", "KONAE_HOST_SUFFIX=localhost", "-e", "KONAE_MAIL_TRANSPORT=development",
                        "-e", "KONAE_TRUSTED_PROXIES=127.0.0.1", image)
    try:
        until = time.monotonic() + 600
        while time.monotonic() < until:
            if command(engine, "inspect", "--format", "{{.State.Running}}", container) != "true":
                raise RuntimeError(f"{image} stopped during startup")
            logs = subprocess.run([engine, "logs", container], text=True, capture_output=True, check=True)
            output = logs.stdout + logs.stderr
            if " at http://" + kernel.host in output and f"Kernel listening on {port}" in output:
                kernel.request("GET", "/_konae/health")
                break
            time.sleep(0.5)
        else:
            raise RuntimeError(f"{image} did not serve the benchmark app")
        kernel.image_id = command(engine, "inspect", "--format", "{{.Image}}", container)
        yield kernel
    finally:
        command(engine, "rm", "-f", container)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("images", nargs="+")
    parser.add_argument("--engine", choices=["docker", "podman"], default="docker")
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--port", type=int, default=18787)
    args = parser.parse_args()
    if len(args.images) > 2 or not 1024 <= args.port <= 65534:
        parser.error("Use one or two Kernel images and an unprivileged port below 65535")
    if os.geteuid() != 0:
        parser.error("Run inside a disposable Linux VM as root to set the Kernel volume owner")
    if args.fixture.is_symlink() or any(f.is_symlink() or f.name in (".konae", "data") for f in args.fixture.rglob("*")):
        parser.error("Use a fresh export without data, local settings or links")
    for source in (HERE / "app").rglob("*"):
        if source.is_file() and source.read_bytes() != (args.fixture / source.relative_to(HERE)).read_bytes():
            parser.error("The fixture does not match the benchmark sources")
    settings = json.loads((args.fixture / "konae.json").read_text())
    manifest = (args.fixture / "server/manifest.json").read_bytes()
    if (settings.get("id") != "app_fnbench" or settings.get("slug") != "fnbench"
            or settings.get("visibility") != "public" or set(settings.get("modules", {})) != {"auth", "actions", "functions"}
            or json.loads(manifest)["manifest"] != json.loads((HERE / "app/functions.json").read_text())):
        parser.error("Expected the exported Functions bench fixture")
    rounds, vus, seconds, warm, accounts = (1, 2, 0, 0, 4) if args.smoke else (8, 8, 5, 2, 512)
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        kernels = [stack.enter_context(serve(args.engine, image, args.fixture, Path(tmp) / str(i), args.port + i))
                   for i, image in enumerate(args.images)]
        for kernel in kernels:
            kernel.seed(accounts)
        report = {"profile": "smoke" if args.smoke else "http-unpinned", "images": args.images,
                  "server_manifest_sha256": hashlib.sha256(manifest).hexdigest(),
                  "image_ids": [k.image_id for k in kernels], "k6": command("k6", "version"), "vus": vus, "seconds": seconds,
                  "accounts": accounts, "rounds": rounds, "warmup_seconds": warm, "cases": {}}
        for index, case in enumerate(CASES):
            samples = [[] for _ in kernels]
            for r in range(rounds):
                order = list(range(len(kernels)))
                if r % 2:
                    order.reverse()
                for i in order:
                    run = f"{index}-{r}"
                    kernels[i].measure(case, run + "w", vus, warm)
                    samples[i].append(kernels[i].measure(case, run, vus, seconds))
            entry = {"samples": samples, "median_rps": [statistics.median(s["rps"] for s in group) for group in samples]}
            if len(kernels) == 2:
                entry["paired_ratio"] = statistics.median(b["rps"] / a["rps"] for a, b in zip(*samples))
            report["cases"][" ".join(case)] = entry
        print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
