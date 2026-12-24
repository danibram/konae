"""Send the same tasks to Konae and to other servers, one server at a time, and record cost per correct reply."""
import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

RESULTS = Path("/results")
TICK = os.sysconf("SC_CLK_TCK")
TASKS = ["hello", "get-anonymous", "get-authenticated", "post-anonymous", "post-authenticated",
         "wide", "steps", "compute", "order", "unauthorized", "mixed"]
WITHOUT_ROWS = {"hello", "compute", "order"}
OTHERS = {
    "next": ["node", "/next/node_modules/next/dist/bin/next", "start", "--hostname", "127.0.0.1", "--port", "{port}"],
    "node": ["node", "/servers/node.mjs"],
    "bun": ["bun", "/servers/bun.mjs"],
    "deno": ["deno", "run", "--quiet", "--allow-all", "/servers/deno.mjs"],
    "workerd": ["/servers/node_modules/.bin/workerd", "serve", "/servers/workerd.capnp", "--socket-addr=http=127.0.0.1:{port}"],
}
# The production image starts the Kernel as this user with these three capabilities.
KERNEL_USER = ["setpriv", "--reuid=10001", "--regid=10001", "--clear-groups", "--bounding-set=-all,+setuid,+setgid,+kill",
               "--inh-caps=+setuid,+setgid,+kill", "--ambient-caps=+setuid,+setgid,+kill", "--"]


def unused_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def call(port, host, path, body=None, headers=None):
    request = Request(f"http://127.0.0.1:{port}{path}", data=body, headers={"Host": host, "Origin": f"http://{host}", **(headers or {})})
    with urlopen(request, timeout=20) as response:
        return response.read(), response.headers


@contextmanager
def process(command, env, log, port, host, path, cwd="/"):
    with open(log, "wb") as sink:
        child = subprocess.Popen(["taskset", "-c", "0-5", *command], env=env, cwd=cwd, stdout=sink, stderr=sink)
        try:
            deadline = time.monotonic() + 120
            while True:
                try:
                    call(port, host, path)
                    break
                except HTTPError as error:
                    if error.code != 503:
                        break
                except OSError:
                    pass
                if child.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError(f"{command} did not start:\n{Path(log).read_text()[-4000:]}")
                time.sleep(0.1)
            yield child
        finally:
            child.terminate()
            try:
                child.wait(10)
            except subprocess.TimeoutExpired:
                child.kill()


def kernel(root, args, side):
    """Start a Kernel for `runner[-realm][+NAME=value...]`. The pairs compare two settings, or two binaries with KERNEL=path."""
    name, *pairs = side.split("+")
    runner, _, realm = name.partition("-")
    variant = dict(pair.split("=", 1) for pair in pairs)
    binary = variant.pop("KERNEL", args.kernel)
    port = unused_port()
    env = {"PATH": os.environ["PATH"], "KONAE_DATA_DIR": str(root / "kernel"), "KONAE_BIND": "127.0.0.1",
           "KONAE_KERNEL_PORT": str(port), "KONAE_PUBLIC_ORIGIN": "http://localhost", "KONAE_HOST_SUFFIX": "localhost",
           "KONAE_TRUSTED_PROXIES": "127.0.0.1", "KONAE_ACCOUNT_VERIFICATION": "local", "KONAE_MAIL_TRANSPORT": "development",
           "KONAE_FUNCTIONS_RUNNER": f"/bench/konae-functions-runner-{runner}", "KONAE_FUNCTIONS_RUNNER_KIND": runner,
           "KONAE_FUNCTIONS_UID": "10002", "KONAE_FUNCTIONS_GID": "10002", "KONAE_FUNCTIONS_APP_SLOTS": str(args.slots),
           "KONAE_FUNCTIONS_INSTANCES": str(max(8, args.slots * args.apps)), **dict(pair.split("=", 1) for pair in args.kernel_env)}
    if runner == "wasm":
        env |= {"KONAE_FUNCTIONS_PREPARER": "/bench/konae-functions-prepare", "KONAE_FUNCTIONS_WASM_CACHE": str(root / "cache")}
    if realm:
        env["KONAE_FUNCTIONS_V8_REALM"] = realm
    # deno_core needs a delegated cgroup in production. This compares CPU, so it runs without that policy.
    env["KONAE_FUNCTIONS_DEVELOPMENT"] = "1" if runner == "deno" else "0"
    log = root / f"{re.sub('[^A-Za-z0-9.+=-]', '_', side)}.log"
    return process([*KERNEL_USER, binary], env | variant, log, port, "localhost", "/_konae/health"), port


def seed(root, args):
    """Create the accounts through the Kernel, add the rows and copy both databases for the other servers."""
    folders = sorted(Path("/fixture/apps").iterdir())[:args.apps]
    (root / "cache").mkdir(mode=0o700)
    for folder in folders:
        shutil.copytree(folder, root / "kernel/apps" / folder.name)
    os.chmod(root, 0o755)
    subprocess.run(["chown", "-R", "10001:10001", str(root / "kernel"), str(root / "cache")], check=True)
    apps = []
    # This runner starts without preparing a component for each function.
    running, port = kernel(root, args, "v8" if Path("/bench/konae-functions-runner-v8").exists() else "wasm")
    started = time.monotonic()
    with running:
        for i, folder in enumerate(folders):
            host = json.loads((folder / "konae.json").read_text())["slug"] + ".localhost"
            def account(j):
                payload = json.dumps({"email": f"bench-{j}@example.test", "password": "synthetic fixture password"}).encode()
                body, headers = call(port, host, "/_konae/auth/signup", payload,
                                     {"Content-Type": "application/json", "X-Forwarded-For": f"198.{18 + i % 2}.{i}.{j + 1}"})
                return json.loads(body)["result"]["user"]["userId"], headers["Set-Cookie"].split(";", 1)[0]
            with ThreadPoolExecutor(6) as pool:
                accounts = list(pool.map(account, range(args.accounts)))
            data = root / "kernel/apps" / folder.name / "data"
            with sqlite3.connect(data / "database.sqlite") as db:
                db.executemany("INSERT INTO records VALUES(?,?,?)", (
                    (scope, f"seed-{n:04d}", f"app{i}-{j:03d}-{n:04d}-" + "a" * 96)
                    for j, scope in enumerate(["public", *(actor for actor, _ in accounts)]) for n in range(32 if j else 256)))
            db.close()
            copy = root / f"copy{i}"
            copy.mkdir()
            for name in ("database.sqlite", "identity.sqlite"):
                with sqlite3.connect(data / name) as source, sqlite3.connect(copy / name) as target:
                    source.backup(target)
                source.close(), target.close()
            apps.append({"host": host, "sessions": [cookie for _, cookie in accounts], "data": str(data), "copy": str(copy)})
    (root / "apps.json").write_text(json.dumps(apps))
    print(f"{args.accounts} accounts in each of {len(apps)} apps took {time.monotonic() - started:.0f} s", flush=True)
    return apps


@contextmanager
def serve(root, args, apps, side):
    if side.startswith("konae-"):
        running, port = kernel(root, args, side.removeprefix("konae-"))
        with running as child:
            yield [port] * len(apps), [child.pid], [Path(app["data"]) for app in apps]
        return
    children, ports = [], []
    try:
        for i, app in enumerate(apps):
            port = unused_port()
            command = [part.format(port=port) for part in OTHERS[side]]
            env = {**os.environ, "BENCH_DATA": app["copy"], "PORT": str(port), "NODE_ENV": "production", "NEXT_TELEMETRY_DISABLED": "1"}
            running = process(command, env, root / f"{side}{i}.log", port, app["host"], "/api/hello", "/next" if side == "next" else "/servers")
            children.append((running, running.__enter__()))
            ports.append(port)
        yield ports, [child.pid for _, child in children], [Path(app["copy"]) for app in apps]
    finally:
        for running, _ in children:
            running.__exit__(None, None, None)


def tree(roots):
    parents = {}
    for stat in Path("/proc").glob("[0-9]*/stat"):
        try:
            fields = stat.read_text().rsplit(") ", 1)[1].split()
        except OSError:
            continue
        parents[int(stat.parent.name)] = (int(fields[1]), sum(map(int, fields[11:13])), sum(map(int, fields[13:15])))
    members = set(roots)
    while True:
        more = {pid for pid, (parent, *_) in parents.items() if parent in members} - members
        if not more:
            return {pid: parents[pid] for pid in members if pid in parents}
        members |= more


def cpu_us(before, after, roots):
    """Live processes, plus the children that a root process already reaped."""
    root = child = 0
    for pid, (_, own, reaped) in after.items():
        _, own0, reaped0 = before.get(pid, (0, 0, 0))
        used = (own - own0) * 1e6 / TICK
        if pid in roots:
            root += used
            child += (reaped - reaped0) * 1e6 / TICK
        else:
            child += used
    return root, child


def memory_kib(pids):
    total = 0
    for pid in pids:
        try:
            for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
                if line.startswith("Pss:"):
                    total += int(line.split()[1])
        except OSError:
            pass
    return total


def written(folders):
    totals = []
    for folder in folders:
        with sqlite3.connect(f"file:{folder / 'database.sqlite'}?mode=ro", uri=True, timeout=10) as db:
            totals.append(db.execute("SELECT count(*) FROM records WHERE id NOT LIKE 'seed-%'").fetchone()[0])
        db.close()
    return totals


class Quiet:
    """Tells whether other programs of the host slow these CPUs down. Under load a virtual CPU charges the wait to the process."""

    def __init__(self, patience):
        self.pool, self.patience, self.best = ProcessPoolExecutor(6), patience, None
        self.best = min(self.slowness() for _ in range(20))

    def slowness(self):
        """How long the six CPUs of the servers take for a fixed piece of work, against the best time seen."""
        took = sum(self.pool.map(fixed_work, range(6))) / 6
        self.best = min(self.best or took, took)
        return took / self.best

    def wait(self):
        deadline = time.monotonic() + self.patience
        while (now := self.slowness()) > 1.2 and time.monotonic() < deadline:
            time.sleep(0.2)
        return now


def fixed_work(cpu):
    os.sched_setaffinity(0, {cpu})
    started = time.perf_counter()
    for _ in range(60):
        hashlib.sha256(ZEROS).digest()
    return time.perf_counter() - started


ZEROS = bytes(1 << 20)


def first_reply(port, host):
    started = time.perf_counter()
    call(port, host, "/api/hello")
    return round((time.perf_counter() - started) * 1000, 1)


def trial(root, args, apps, side, task, seconds, served, label):
    ports, roots, folders = served
    report = RESULTS / "trial.json"
    env = {**os.environ, "K6_NO_USAGE_REPORT": "true", "GOMAXPROCS": "3", "APPS_FILE": str(root / "apps.json"), "PORTS": json.dumps(ports),
           "TASK": task, "CLIENTS": str(args.clients), "RATE": str(args.rate), "SECONDS": str(seconds), "REPORT": str(report),
           "COMPUTE_REPLY": args.compute_reply}
    rows = written(folders) if task.startswith("post") or task == "mixed" else None
    before = tree(roots)
    client = os.times()
    subprocess.run(["taskset", "-c", "6-8", "/usr/bin/k6", "run", "--quiet", "/bench-src/load.js"], env=env, check=True)
    used = os.times()
    after = tree(roots)
    metrics = json.loads(report.read_text())
    report.unlink()
    count = lambda name: int(metrics.get(name, {}).get("values", {}).get("count", 0))
    correct = count("correct")
    if not correct:
        path = "/api/records/public" if "anonymous" in task else "/api/hello"
        try:
            answer = call(ports[0], apps[0]["host"], path)[0]
        except HTTPError as error:
            answer = f"{error.code} {error.read()[:400]}"
        log = max(root.glob("*.log"), key=lambda path: path.stat().st_mtime).read_text()[-2000:]
        raise RuntimeError(f"{label}: no correct reply. GET {path} answers {answer}\n{log}")
    root_us, child_us = cpu_us(before, after, roots)
    row = {"side": side, "task": task, "apps": len(apps), "clients": args.clients, "rate": args.rate, "seconds": seconds,
           "correct": correct, "refused": count("refused"), "failed": count("failed"), "dropped": count("dropped_iterations"),
           "rps": round(correct / seconds, 1), **{key: round(metrics["ok_time"]["values"][name], 3) for key, name in
                                                  (("p50", "med"), ("p95", "p(95)"), ("p99", "p(99)"))},
           "cpu_us": round((root_us + child_us) / max(correct, 1), 1), "root_us": round(root_us / max(correct, 1), 1),
           "workers_us": round(child_us / max(correct, 1), 1), "pss_mib": round(memory_kib(after) / 1024, 1),
           "k6_cpus": round((used.children_user + used.children_system - client.children_user - client.children_system) / seconds, 2),
           "load": os.getloadavg()[0]}
    if rows is not None:
        # Every 201 must be a row, and no other row may appear.
        expected = [int(metrics[f"created{{app:{i}}}"]["values"]["count"]) for i in range(len(apps))]
        added = [now - then for now, then in zip(written(folders), rows)]
        if added != expected:
            raise RuntimeError(f"{label}: replies promised {expected} rows and the databases hold {added}")
        row["rows"] = sum(added)
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sides", default="next,konae-wasm", help="next, node, bun, deno, workerd, konae-wasm, konae-deno, konae-v8 or konae-v8-frozen, separated by commas. A Konae side takes +NAME=value pairs, and +KERNEL=path picks another binary.")
    parser.add_argument("--tasks", default=",".join(TASKS))
    parser.add_argument("--apps", type=int, default=6)
    parser.add_argument("--clients", type=int, default=4, help="Concurrent clients per app.")
    parser.add_argument("--rate", type=int, default=0, help="Send this many requests per second instead of a fixed number of clients.")
    parser.add_argument("--accounts", type=int, default=160, help="Accounts per app. The Kernel limits the requests of each one.")
    parser.add_argument("--slots", type=int, default=2, help="Konae workers per app.")
    parser.add_argument("--seconds", type=int, default=4)
    parser.add_argument("--warm", type=int, default=2)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--patience", type=float, default=5, help="Seconds to wait for a quiet host before each trial.")
    parser.add_argument("--attempts", type=int, default=2, help="Repeat a trial that other programs of the host slowed down.")
    parser.add_argument("--kernel", default="/bench/kernel")
    parser.add_argument("--kernel-env", action="append", default=[], metavar="NAME=VALUE")
    args = parser.parse_args()
    if not set(range(9)) <= os.sched_getaffinity(0):
        parser.error("Expose CPUs 0 to 8 to Docker: six for the server and three for k6.")
    sides, tasks = args.sides.split(","), args.tasks.split(",")
    RESULTS.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as folder, open(RESULTS / "runs.jsonl", "a") as out:
        root = Path(folder)
        apps = seed(root, args)
        quiet = Quiet(args.patience)
        args.compute_reply = subprocess.check_output(["node", "/bench-src/compute.mjs"], text=True)
        for turn in range(args.rounds):
            # Rotate the order so that no server always runs first.
            for side in sides[turn % len(sides):] + sides[:turn % len(sides)]:
                started = time.monotonic()
                with serve(root, args, apps, side) as served:
                    ready = time.monotonic() - started
                    first = [first_reply(port, app["host"]) for port, app in zip(served[0], apps)]
                    print(f"{side:15} ready in {ready:.2f} s, first replies {', '.join(f'{ms:.0f}' for ms in first)} ms, "
                          f"then {memory_kib(tree(served[1])) / 1024:.0f} MiB for {len(apps)} apps", flush=True)
                    out.write(json.dumps({"side": side, "start": True, "turn": turn, "ready_s": round(ready, 3), "first_ms": first,
                                          "idle_pss_mib": round(memory_kib(tree(served[1])) / 1024, 1)}) + "\n")
                    for task in tasks:
                        if side == "workerd" and task not in WITHOUT_ROWS:
                            continue
                        if args.warm:
                            trial(root, args, apps, side, task, args.warm, served, "warm")
                        for _ in range(args.attempts):
                            slowness = quiet.wait()
                            row = trial(root, args, apps, side, task, args.seconds, served, f"{side}-{task}-{turn}")
                            slowness = max(slowness, quiet.slowness())
                            if slowness <= 1.2:
                                break
                        row.update(turn=turn, ready_s=round(ready, 2), slowness=round(slowness, 2))
                        out.write(json.dumps(row) + "\n")
                        out.flush()
                        print("{side:15} {task:18} {rps:8.0f} rps  p50 {p50:6.2f}  p95 {p95:6.2f}  p99 {p99:7.2f} ms  "
                              "cpu {cpu_us:6.0f} us ({root_us:.0f}+{workers_us:.0f})  pss {pss_mib:6.0f} MiB  bad {failed}/{refused}  "
                              "k6 {k6_cpus}  host {slowness}".format(**row), flush=True)


if __name__ == "__main__":
    main()
