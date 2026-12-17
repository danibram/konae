"""Run six independent deployments on a shared set of Linux CPUs."""

import argparse
import hashlib
import json
import os
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack, closing, contextmanager
from dataclasses import asdict, dataclass
from pathlib import Path
from types import SimpleNamespace
from urllib.error import HTTPError

sys.path.insert(0, "/src/spikes/functions-performance/concurrency")
import run

OUT = Path("/results")
BINS = Path("/bench")
KERNEL = BINS / "kernel"
K6 = Path("/probe/k6")
APPS = 6
ACCOUNTS = 48
CLIENTS = 4
RATE = 3600


@dataclass(frozen=True)
class QueueLimits:
    admissions: int = 8
    threads: int | None = None
    instances: int | None = None

    def workers(self, slots):
        return self.instances if self.instances is not None else APPS * slots


def config(ref, root, slots, instances, limits=QueueLimits()):
    args = SimpleNamespace(
        preparer=BINS / "konae-functions-prepare",
        runner=BINS / "konae-functions-runner-wasm",
        linux_workers=True,
        instances=instances,
        admissions=limits.admissions,
    )
    env = run.kernel_env(ref, root, args, slots, False)
    if limits.threads is not None:
        env["TOKIO_WORKER_THREADS"] = str(limits.threads)
    return env, int(env["KONAE_KERNEL_PORT"])


def seed_app(ref, root, port, host, folder, i):
    ref.HOST = host
    tokens = []
    for j in range(ACCOUNTS):
        payload = json.dumps(
            {"email": f"bench-{j}@example.test", "password": "synthetic fixture password"}
        ).encode()
        body, headers = ref.local_request(
            port,
            "/_konae/auth/signup",
            payload,
            {"Content-Type": "application/json", "X-Forwarded-For": f"198.19.{i}.{j + 1}"},
        )
        tokens.append(
            (json.loads(body)["result"]["user"]["userId"], headers["Set-Cookie"].split(";", 1)[0])
        )
    assert len({t[0] for t in tokens}) == ACCOUNTS
    nxt = root / f"next{i}"
    (nxt / "files").mkdir(parents=True)
    databases = folder / "data"
    with sqlite3.connect(databases / "database.sqlite") as db:
        db.execute("pragma journal_mode=WAL")
        db.executemany(
            "insert into records values(?,?,?)",
            (
                (actor, f"seed-{n:04d}", f"app{i}-{j:02d}-{n:04d}-" + "a" * 96)
                for j, actor in enumerate(["public", *[t[0] for t in tokens]])
                for n in range(256)
            ),
        )
    db.close()
    for name in ["database.sqlite", "identity.sqlite"]:
        with sqlite3.connect(databases / name) as src, sqlite3.connect(nxt / name) as dst:
            src.backup(dst)
        src.close()
        dst.close()
    return {"host": host, "sessions": [t[1] for t in tokens], "folder": str(folder)}


def seed(ref, root):
    hosts = {ref.HOST: ref.app_folder(root, "shared")}
    for i in range(1, APPS):
        slug = f"neighbor-{i}"
        hosts[slug + ".localhost"] = run.create_neighbor(ref, root, slug)
    (root / "cache").mkdir(mode=0o700)
    env, port = config(ref, root, 1, 6)
    with ref.server([str(KERNEL)], env, root / "seed.log", port, "/_konae/health"):
        apps = [
            seed_app(ref, root, port, host, folder, i)
            for i, (host, folder) in enumerate(hosts.items())
        ]
    ref.HOST = apps[0]["host"]
    (root / "apps.json").write_text(json.dumps(apps))
    return apps


def check(ref, apps, servers):
    for i, app in enumerate(apps):
        headers = {"Host": app["host"], "Origin": "http://" + app["host"]}
        port = servers[i][0]
        try:
            ref.local_request(port, "/api/records/member", headers=headers)
            raise RuntimeError("member allowed without session")
        except HTTPError as err:
            if err.code != 401:
                raise
        for scope, j in [("public", 0), ("member", 1)]:
            if j:
                headers["Cookie"] = app["sessions"][0]
            raw, _ = ref.local_request(port, f"/api/records/{scope}", headers=headers)
            expected = [
                {"id": f"seed-{n:04d}", "value": f"app{i}-{j:02d}-{n:04d}-" + "a" * 96}
                for n in range(20)
            ]
            assert raw == json.dumps(expected, separators=(",", ":")).encode(), (app["host"], scope)


@contextmanager
def serve(ref, root, apps, name, slots=1, instances=APPS, kernel=KERNEL, limits=QueueLimits()):
    with ExitStack() as stack:
        servers = []
        if name == "next":
            for i in range(len(apps)):
                port = ref.unused_port()
                env = dict(os.environ, BENCH_NEXT_DATA=str(root / f"next{i}"))
                cmd = [
                    "taskset",
                    "-c",
                    "0-5",
                    "node",
                    "node_modules/next/dist/bin/next",
                    "start",
                    "--hostname",
                    "127.0.0.1",
                    "--port",
                    str(port),
                ]
                p = stack.enter_context(
                    ref.server(
                        cmd, env, root / f"next{i}.log", port, "/api/records/public", "/next"
                    )
                )
                servers.append((port, p))
        else:
            env, port = config(ref, root, slots, instances, limits)
            use_mimalloc = name in ("mimalloc", "mimalloc180")
            if use_mimalloc:
                env["LD_PRELOAD"] = "/probe/libmimalloc.so.2"
            p = stack.enter_context(
                ref.server(
                    ["taskset", "-c", "0-5", str(kernel)],
                    env,
                    root / (name + ".log"),
                    port,
                    "/_konae/health",
                )
            )
            if use_mimalloc:
                maps = Path(f"/proc/{p.pid}/maps").read_text()
                if env["LD_PRELOAD"] not in maps:
                    raise RuntimeError("The Kernel did not load mimalloc.")
            servers = [(port, p)] * len(apps)
        check(ref, apps, servers)
        yield servers
        assert all(p.poll() is None for _, p in servers)


def latency_summary(rows):
    cols = list(zip(*rows))
    return dict(
        rows=len(rows),
        cold=sum(cols[4]),
        queue_p95_us=sorted(cols[1])[(95 * len(rows) - 1) // 100],
        **{
            key: statistics.median(col)
            for key, col in zip(["total_us", "queue_us", "init_us", "execution_us"], cols)
        },
    )


def sample(folders):
    results = []
    for app, folder in enumerate(folders):
        path = folder / "data/usage.sqlite"
        with sqlite3.connect(f"file:{path}?mode=ro", uri=True) as db:
            rows = db.execute("""SELECT total_us,queue_us,initialization_us,execution_us,cold,outcome FROM function_latency
                ORDER BY id DESC LIMIT 5000""").fetchall()
        db.close()
        if not rows:
            raise RuntimeError(f"No Usage samples for app {app}")
        groups = {}
        for row in rows:
            groups.setdefault(row[5], []).append(row)
        outcomes = {key: latency_summary(group) for key, group in sorted(groups.items())}
        results.append(dict(app=app, outcomes=outcomes, **latency_summary(rows)))
    return results


def resources(pids, client, start):
    server = mem = cli = 0
    workers = []
    for f in Path("/proc").glob("[0-9]*/stat"):
        try:
            v = f.read_text().rsplit(") ", 1)[1].split()
        except (FileNotFoundError, ProcessLookupError):
            continue
        pid = int(f.parent.name)
        ticks = sum(map(int, v[11:15]))
        if pid == client:
            cli = ticks
        if pid in pids or int(v[1]) in pids:
            server += ticks
            mem += int(v[21]) * os.sysconf("SC_PAGE_SIZE")
            if pid not in pids:
                workers.append(pid)
    return {
        "t": round(time.monotonic() - start, 3),
        "server": server,
        "client": cli,
        "rss": mem,
        "workers": workers,
    }


def counts(apps):
    result = []
    for app in apps:
        db = Path(app["folder"]) / "data/usage.sqlite"
        if not db.exists():
            result.append(0)
            continue
        with closing(sqlite3.connect(db.resolve().as_uri() + "?mode=ro", uri=True, timeout=1)) as conn:
            table = conn.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='usage_daily'").fetchone()
            query = "SELECT coalesce(sum(count),0) FROM usage_daily WHERE kind='function'"
            result.append(conn.execute(query).fetchone()[0] if table else 0)
    return result


def wait_counts(apps, previous, summary, checks=0, timeout=8):
    data = json.loads(summary.read_text())
    sent = [
        sum(data[f"{k}{{app:{i}}}"]["values"]["count"] for k in ("valid", "invalid"))
        for i in range(len(apps))
    ]
    if sum(sent) != data["http_reqs"]["values"]["count"] or len(previous) != len(sent):
        raise RuntimeError("The per-app counters do not cover the HTTP requests")
    expected = [n + checks + inc for n, inc in zip(previous, sent)]
    start = time.monotonic()
    while True:
        actual = counts(apps)
        if expected == actual:
            return dict(counts=actual, wait_s=time.monotonic() - start)
        if any(a > e for a, e in zip(actual, expected)) or time.monotonic() - start >= timeout:
            raise RuntimeError(f"Usage totals differ for {summary.stem}. Expected {expected}, observed {actual}")
        time.sleep(0.05)


def trial(root, servers, name, label, seconds, rate=0, mixed=False, expected_workers=None, usage_check=None):
    pids = {p.pid for _, p in servers}
    report = OUT / (label + ".json")
    clients = 0 if rate else CLIENTS
    env = dict(
        os.environ,
        K6_NO_USAGE_REPORT="true",
        GOMAXPROCS="3",
        PORTS=json.dumps([port for port, _ in servers]),
        SECONDS_RUN=str(seconds),
        RATE=str(rate),
        CLIENTS=str(clients),
        REPORT=str(report),
        MIXED="1" if mixed else "0",
        APPS_FILE=str(root / "apps.json"),
    )
    print("start", label, time.ctime(), flush=True)
    start = time.monotonic()
    samples = []
    with subprocess.Popen(
        ["taskset", "-c", "6-8", str(K6), "run", "--quiet", "/probe/load.js"], env=env
    ) as proc:
        while proc.poll() is None:
            samples.append(resources(pids, proc.pid, start))
            if len(samples) % 15 == 0:
                print(label, samples[-1], flush=True)
            try:
                proc.wait(timeout=1)
            except subprocess.TimeoutExpired:
                pass
    if name != "next":
        if os.environ.get("BENCH_USAGE_BARRIER") == "1":
            counter = process_cpu(servers[0][1].pid)
            (OUT / (label + ".exit-cpu")).write_text(json.dumps(counter))
        print(run.worker_snapshot(servers[0][1].pid))
    (OUT / (label + ".stats")).write_text(
        json.dumps(
            {
                "name": name,
                "label": label,
                "duration": seconds,
                "rate": rate,
                "clients": clients,
                "expected_workers": expected_workers,
                "hz": os.sysconf("SC_CLK_TCK"),
                "samples": samples,
                "exit": proc.returncode,
            }
        )
    )
    if name != "next" and not label.endswith("warm"):
        if usage_check is None:
            time.sleep(3)
        else:
            apps, warm = usage_check
            final = wait_counts(apps, warm["counts"], report)
            (OUT / (label + ".drain")).write_text(json.dumps([warm, final]))
        folders = [Path(app["folder"]) for app in json.loads((root / "apps.json").read_text())]
        (OUT / (label + ".usage")).write_text(json.dumps(sample(folders)))
    if proc.returncode not in (0, 99):
        raise RuntimeError(f"{label} failed with code {proc.returncode}")
    metrics = json.loads(report.read_text())
    for k in ["valid", "invalid", "wrong_data", "http_req_duration", "dropped_iterations"]:
        print(label, k, metrics.get(k, {}).get("values"), flush=True)


def process_cpu(server):
    sample = {}
    for stat in Path("/proc").glob("[0-9]*/stat"):
        pid = int(stat.parent.name)
        try:
            fields = stat.read_text().rsplit(") ", 1)[1].split()
        except (FileNotFoundError, ProcessLookupError):
            continue
        if pid == server or int(fields[1]) == server:
            sample[pid] = {
                "role": "kernel" if pid == server else "worker",
                "user": int(fields[11]),
                "system": int(fields[12]),
                "minor": int(fields[7]),
            }
    return sample


def context_switches(processes):
    counters = {}
    for pid, proc in processes.items():
        for task in Path(f"/proc/{pid}/task").iterdir():
            try:
                lines = (task / "status").read_text().splitlines()
                status = dict(line.split(":", 1) for line in lines if ":" in line)
                started = (task / "stat").read_text().rsplit(") ", 1)[1].split()[19]
            except (FileNotFoundError, ProcessLookupError):
                continue
            counters[f"{task.name}/{started}"] = [
                proc["role"], int(status["voluntary_ctxt_switches"]), int(status["nonvoluntary_ctxt_switches"])
            ]
    return counters


def linux_counters(pid, processes):
    # The Kernel reads other files besides worker pipes. Count all of its read and write calls.
    io = {}
    try:
        for line in Path(f"/proc/{pid}/io").read_text().splitlines():
            key, value = line.split(":")
            if key in ("syscr", "syscw"):
                io[key] = int(value)
        threads = {}
        for worker, data in processes.items():
            if data["role"] == "worker":
                for task in Path(f"/proc/{worker}/task").iterdir():
                    fields = (task / "schedstat").read_text().split()
                    threads[task.name] = list(map(int, fields[:3]))
        switches = context_switches(processes)
    except OSError:
        return None
    return {"io": io, "threads": threads, "switches": switches}


def pin_workers(processes, count):
    workers = sorted(pid for pid, proc in processes.items() if proc["role"] == "worker")
    if len(workers) != count:
        raise RuntimeError(f"Expected {count} warm workers, found {len(workers)}")
    plan = {pid: i % 6 for i, pid in enumerate(workers)}
    # Only the helper switches to the worker UID. The Kernel keeps all six CPUs.
    helper = os.fork()
    if helper == 0:
        try:
            os.setgid(10002)
            os.setuid(10002)
            for pid, cpu in plan.items():
                for thread in Path(f"/proc/{pid}/task").iterdir():
                    os.sched_setaffinity(int(thread.name), {cpu})
        except OSError as exc:
            print(exc, file=sys.stderr, flush=True)
            os._exit(1)
        os._exit(0)
    if os.waitpid(helper, 0)[1]:
        raise RuntimeError("Could not pin the worker threads")
    verify_pins(plan)
    return plan


def verify_pins(plan):
    for pid, cpu in plan.items():
        for thread in Path(f"/proc/{pid}/task").iterdir():
            if os.sched_getaffinity(int(thread.name)) != {cpu}:
                raise RuntimeError(f"Worker {pid} left CPU {cpu}")


def read_trial(ref, root, apps, label, seconds, kernel=KERNEL, slots=1, *, rate=0, name=None, pin=False, limits=QueueLimits()):
    name = name or ("next" if label == "next180" else label)
    workers = limits.workers(slots)
    verify_usage = name != "next" and os.environ.get("BENCH_USAGE_BARRIER") == "1"
    if verify_usage:
        start_counts = counts(apps)
    with serve(ref, root, apps, name, slots, workers, kernel, limits) as servers:
        trial(root, servers, name, label + "warm", 5)
        if verify_usage:
            # check() calls three Functions per app before the warmup.
            warm = wait_counts(apps, start_counts, OUT / (label + "warm.json"), checks=3)
        pid = servers[0][1].pid
        before = process_cpu(pid) if name != "next" else None
        plan = pin_workers(before, workers) if pin and before else None
        first = linux_counters(pid, before) if before else None
        trial(
            root, servers, name, label, seconds, rate=rate,
            expected_workers=workers if before is not None else None,
            usage_check=(apps, warm) if verify_usage else None,
        )
        if before is not None:
            after = process_cpu(pid)
            (OUT / (label + ".cpu")).write_text(json.dumps([before, after]))
            last = linux_counters(pid, after)
            if plan:
                verify_pins(plan)
                (OUT / (label + ".pins")).write_text(json.dumps(plan))
            if first and last:
                (OUT / (label + ".linux")).write_text(json.dumps([first, last]))


def reads(ref, root, apps, compare_workers=False, pin=False):
    runs = {"next180": 1, "konae180": 1}
    if compare_workers:
        runs["twelve180"] = 2
        if os.environ.get("BENCH_MIMALLOC") == "1":
            runs["mimalloc180"] = 2
    (OUT / "runs.json").write_text(json.dumps(list(runs)))
    for label, slots in runs.items():
        read_trial(ref, root, apps, label, 180, slots=slots, pin=pin)


def target_reads(ref, root, apps, rate, slots=2, pin=False, limits=QueueLimits()):
    settings = dict(asdict(limits), slots=slots, instances=limits.workers(slots), pin=pin)
    (OUT / "queue.json").write_text(json.dumps(settings))
    kernel = "mimalloc" if os.environ.get("BENCH_MIMALLOC") == "1" else "konae"
    names = ["next", kernel]
    (OUT / "runs.json").write_text(json.dumps([f"{name}{rate}" for name in names]))
    for name in names:
        read_trial(ref, root, apps, f"{name}{rate}", 30, slots=slots, rate=rate, name=name, pin=pin, limits=limits)


def declarations(root):
    labels = []
    for prefix, seconds in [("", 25), ("wide", 15)]:
        folder = root / (prefix or "standard")
        folder.mkdir(mode=0o700)
        ref = run.fixture(folder, Path("/fixture"))
        if prefix:
            ref.app_source = with_extra_routes(ref)
        apps = seed(ref, folder)
        candidate = BINS / "candidate"
        for suffix, binary in [
            ("Ref1", KERNEL),
            ("Arc1", candidate),
            ("Arc2", candidate),
            ("Ref2", KERNEL),
        ]:
            label = prefix + suffix if prefix else suffix.lower()
            labels.append(label)
            read_trial(ref, folder, apps, label, seconds, binary)
    (OUT / "runs.json").write_text(json.dumps(labels))


def with_extra_routes(ref):
    source = ref.app_source

    def build(folder, layout):
        app = source(folder, layout)
        path = folder / "app/functions.json"
        manifest = json.loads(path.read_text())
        rules = manifest["functions"]
        assert len(rules) == 4
        for i in range(28):
            rules[f"aux{i:02}"] = dict(rules["public"], mount=f"/api/aux{i:02}")
        ref.write_json(path, manifest)
        return app

    return build


def sharing(ref, root, apps):
    candidate = BINS / "candidate"
    for path in [
        KERNEL,
        candidate,
        K6,
        BINS / "konae-functions-prepare",
        BINS / "konae-functions-runner-wasm",
    ]:
        print(path.name, hashlib.sha256(path.read_bytes()).hexdigest())
    runs = [
        ("base1", KERNEL, 2, 8, 0, False),
        ("rotate1", candidate, 2, 8, 0, False),
        ("rotate2", candidate, 2, 8, 0, False),
        ("base2", KERNEL, 2, 8, 0, False),
        ("rot3600", candidate, 2, 8, RATE, False),
        ("base3600", KERNEL, 2, 8, RATE, False),
        ("mixBase", KERNEL, 2, 8, 0, True),
        ("mixRot", candidate, 2, 8, 0, True),
        ("mixOne", KERNEL, 1, 8, 0, True),
        ("one", KERNEL, 1, 8, 0, False),
        ("twelve", KERNEL, 2, 12, 0, False),
        ("eight", KERNEL, 2, 8, 0, False),
        ("twelve3600", KERNEL, 2, 12, RATE, False),
    ]
    (OUT / "runs.json").write_text(json.dumps([job[0] for job in runs]))
    for label, kernel, slots, instances, rate, mixed in runs:
        with serve(ref, root, apps, label, slots, instances, kernel) as servers:
            trial(root, servers, label, label + "warm", 5, mixed=mixed)
            trial(root, servers, label, label, 30, rate, mixed)


def main(root, smoke, rate_check, compare, read_only, compare_declarations, worker_phases=None, target_rps=None, pin=False, target_slots=2, limits=QueueLimits()):
    if not set(range(9)).issubset(os.sched_getaffinity(0)):
        raise SystemExit(
            "Expose CPUs 0 through 8 to Docker for six server CPUs and three client CPUs."
        )
    if (compare or compare_declarations) and not os.access(BINS / "candidate", os.X_OK):
        raise SystemExit("Set BENCH_BINARIES to a directory with both kernel and candidate.")
    if compare_declarations:
        return declarations(root)
    ref = run.fixture(root, Path("/fixture"))
    apps = seed(ref, root)
    os.environ["SHARING"] = "1" if compare else "0"
    os.environ["BENCH_RATE_CHECK"] = "1" if rate_check or target_rps else "0"
    if worker_phases:
        os.environ["WORKER_PHASES"] = worker_phases
        (OUT / "runs.json").write_text(json.dumps([worker_phases]))
        return read_trial(ref, root, apps, worker_phases, 30)
    if target_rps:
        return target_reads(ref, root, apps, target_rps, target_slots, pin, limits)
    if read_only:
        return reads(ref, root, apps, compare_workers=read_only == "workers", pin=pin)
    if compare:
        return sharing(ref, root, apps)
    warm, full, fixed = (3, 5, 5) if smoke else (10, 180, 60)
    if rate_check:
        warm, full, fixed = 5, 5, 30
    with serve(ref, root, apps, "next") as nxt, serve(ref, root, apps, "konae") as konae:
        for name, servers in [("next", nxt), ("konae", konae)]:
            trial(root, servers, name, name + "warm", warm)
            time.sleep(3)
            trial(root, servers, name, name + "180", full)
        trial(root, konae, "konae", "konae3600", fixed, RATE)
        trial(root, nxt, "next", "next3600", fixed, RATE)
    with serve(ref, root, apps, "default", 2, 8) as default:
        trial(root, default, "default", "defaultwarm", warm)
        trial(root, default, "default", "default60", 5 if rate_check else fixed)
        trial(root, default, "default", "default3600", fixed, RATE)
    print(
        {
            file.name: hashlib.sha256(file.read_bytes()).hexdigest()
            for file in [
                KERNEL,
                K6,
                BINS / "konae-functions-prepare",
                BINS / "konae-functions-runner-wasm",
            ]
        }
    )


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    mode = cli.add_mutually_exclusive_group()
    mode.add_argument("--smoke", action="store_true", help="Run each load for five seconds.")
    mode.add_argument(
        "--rate-check",
        action="store_true",
        help="Use 96 preallocated clients per app at the fixed rate for 30 seconds.",
    )
    mode.add_argument(
        "--sharing", action="store_true", help="Compare two kernels under equal and uneven load."
    )
    mode.add_argument(
        "--worker-counts",
        dest="reads",
        action="store_const",
        const="workers",
        help="Run Next.js, then Konae with one and two workers per app for three minutes each.",
    )
    mode.add_argument(
        "--reads",
        action="store_const",
        const="standard",
        help="Run Next.js and Konae for three minutes each and measure Kernel and worker CPU separately.",
    )
    mode.add_argument(
        "--declarations",
        action="store_true",
        help="Compare two kernels with four and 32 declared Functions per app.",
    )
    mode.add_argument(
        "--entry-phases",
        dest="worker_phases",
        action="store_const",
        const="entry",
        help="Profile the generated bindings and JavaScript up to the first action.",
    )
    mode.add_argument(
        "--reply-phases",
        dest="worker_phases",
        action="store_const",
        const="reply",
        help="Profile the worker from the action reply to the first response chunk.",
    )
    mode.add_argument(
        "--worker-phases",
        action="store_const",
        const="trace",
        help="Profile one action and one response chunk with the instrumented Linux worker.",
    )
    mode.add_argument(
        "--target-rps",
        type=int,
        help="Send a fixed number of reads per second to Next.js and then Konae for 30 seconds each.",
    )
    cli.add_argument(
        "--pin-workers", action="store_true",
        help="After warmup, assign each worker to one of the six server CPUs in PID order.",
    )
    cli.add_argument(
        "--target-slots", type=int, choices=[1, 2],
        help="Workers per app for --target-rps. Defaults to two.",
    )
    cli.add_argument("--target-admissions", type=int, help="In-flight requests per app, including running workers. Default 8.")
    cli.add_argument("--target-instances", type=int, help="Total workers across the six apps. Default six times --target-slots.")
    cli.add_argument("--target-threads", type=int, help="Tokio runtime threads in the Kernel. Default set by Tokio.")
    args = cli.parse_args()
    if args.pin_workers and not (args.reads or args.target_rps):
        cli.error("--pin-workers requires --reads, --worker-counts or --target-rps")
    for option in ("slots", "admissions", "instances", "threads"):
        if getattr(args, "target_" + option) is not None and not args.target_rps:
            cli.error(f"--target-{option} requires --target-rps")
    slots = args.target_slots or 2
    limits = QueueLimits(
        args.target_admissions if args.target_admissions is not None else 8,
        args.target_threads,
        args.target_instances,
    )
    if not slots <= limits.admissions <= 4096:
        cli.error("--target-admissions must allow each app to fill its slots and cannot exceed 4096")
    if not APPS <= limits.workers(slots) <= APPS * slots:
        cli.error(f"--target-instances must be between {APPS} and {APPS * slots}")
    if limits.threads is not None and not 1 <= limits.threads <= 6:
        cli.error("--target-threads must be between 1 and the six server CPUs")
    if args.target_rps is not None and (args.target_rps <= 0 or args.target_rps % APPS):
        cli.error(f"--target-rps must be a positive multiple of {APPS}")
    with tempfile.TemporaryDirectory() as work:
        main(
            Path(work), args.smoke, args.rate_check, args.sharing,
            args.reads, args.declarations, args.worker_phases, args.target_rps, args.pin_workers, slots, limits,
        )
