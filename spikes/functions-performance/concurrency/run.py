"""Measure Konae worker contention with the shared functions-reference/v1 app."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import resource
import sqlite3
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
RUST = ROOT / "kernel-rs"
REV = "a72833edb0f769dd1946e7cf0af97038896f532d"


def fixture(root, source=None):
    for name in ("run.py", "records.mjs", "workload.json", "schema.sql"):
        src = f"{REV}:spikes/functions-next/{name}"
        data = (source / name).read_bytes() if source else subprocess.check_output(["git", "show", src], cwd=ROOT)
        (root / name).write_bytes(data)
    spec = importlib.util.spec_from_file_location("reference", root / "run.py")
    ref = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ref)
    ref.ROOT = ROOT
    return ref


def configure_hono(root, router):
    if router == "trie":
        return
    path = root / "records.mjs"
    source = path.read_text()
    constructor = "new Hono({ router: new TrieRouter() })"
    export_handler = "  return (request"
    if source.count(constructor) != 2 or source.count(export_handler) != 2:
        raise ValueError("Expected the records and ingress handlers in the reference fixture.")
    source = source.replace('import { TrieRouter } from "hono/router/trie-router";', '')
    source = source.replace(constructor, "new Hono()")
    if router == "ready":
        source = source.replace(export_handler, '  app.router.match("GET", "/");\n' + export_handler)
    path.write_text(source)


def capture(app, batches):
    samples = [s for b in batches for s in b["samples"] if not s.get("refused")]
    path = app / ".konae/function-traces.jsonl"
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        lines = path.read_text().rpartition("\n")[0].splitlines() if path.exists() else []
        records = {r["traceId"]: r for r in map(json.loads, lines)}
        if all(s["traceId"] in records for s in samples):
            for sample in samples:
                trace = records[sample["traceId"]]
                assert not trace["truncated"] and trace["outcome"] == "ok", trace
                sample["phases"] = {p["name"]: p["durationUs"] for p in trace["spans"]}
            return
        time.sleep(.1)
    raise RuntimeError(f"Only {len(records)} traces for {len(samples)} successes")


def create_neighbor(ref, root, slug):
    source = root / slug
    app_id = ref.app_source(source, "shared")
    path = source / "konae.json"
    ref.write_json(path, dict(json.loads(path.read_text()), slug=slug))
    exported = root / "kernel/apps" / app_id
    subprocess.run(["bun", str(ROOT / "scripts/konae.ts"), "export", "--dir", str(source),
                    "--out", str(exported)], check=True)
    return exported


def worker_snapshot(pid):
    workers = []
    for path in Path("/proc").glob("[0-9]*/status"):
        try:
            status = dict(line.split(":", 1) for line in path.read_text().splitlines() if ":" in line)
        except (ProcessLookupError, FileNotFoundError):
            continue
        if int(status["PPid"]) == pid and "VmRSS" in status:
            uid, gid = (int(status[key].split()[1]) for key in ("Uid", "Gid"))
            if (uid, gid) != (10002, 10002):
                raise RuntimeError(f"Unexpected worker UID/GID {uid}/{gid}")
            workers.append(int(status["VmRSS"].split()[0]))
    if not workers:
        raise RuntimeError("The Kernel has no live Linux workers after the run.")
    return dict(uid=uid, gid=gid, rssKiB=workers)


def kernel_env(ref, root, args, slots, traces):
    port = ref.unused_port()
    env = {k: v for k, v in os.environ.items() if not k.startswith(("KONAE_", "AWS_"))}
    env.update(KONAE_DATA_DIR=str(root / "kernel"), KONAE_BIND="127.0.0.1",
               KONAE_KERNEL_PORT=str(port), KONAE_PUBLIC_ORIGIN="http://localhost",
               KONAE_HOST_SUFFIX="localhost", KONAE_TRUSTED_PROXIES="127.0.0.1",
               KONAE_FUNCTIONS_RUNNER=str(args.runner.resolve()),
               KONAE_FUNCTIONS_PREPARER=str(args.preparer.resolve()),
               KONAE_FUNCTIONS_WASM_CACHE=str(root / "cache"), KONAE_FUNCTIONS_RUNNER_KIND="wasm",
               KONAE_FUNCTIONS_DEVELOPMENT="1", KONAE_ACCOUNT_VERIFICATION="local",
               KONAE_MAIL_TRANSPORT="development", KONAE_FUNCTIONS_APP_SLOTS=str(slots),
               KONAE_FUNCTIONS_INSTANCES=str(args.instances), KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION=str(args.admissions))
    if args.linux_workers:
        env.update(KONAE_FUNCTIONS_DEVELOPMENT="0", KONAE_FUNCTIONS_UID="10002", KONAE_FUNCTIONS_GID="10002")
    if traces:
        env["KONAE_EXECUTION_MODE"] = "test"
    return env


def trial(ref, root, app, args, slots, traces, turn, neighbors):
    env = kernel_env(ref, root, args, slots, traces)
    port = int(env["KONAE_KERNEL_PORT"])
    db = app / "data/database.sqlite"
    if neighbors:
        for folder in (app, *neighbors.values()):
            path = folder / ".konae/function-traces.jsonl"
            if path.exists():
                path.rename(path.with_suffix(f".{turn}.jsonl"))
    with ref.server([str(args.kernel.resolve())], env, root / "kernel.log", port, "/_konae/health") as kernel:
        if turn == 0:
            with sqlite3.connect(db) as conn:
                conn.execute("PRAGMA journal_mode=WAL")
                conn.executemany("INSERT INTO records VALUES (?,?,?)", [
                    (scope, f"seed-{n:04d}", f"value-{n:04d}-{scope[:4]}-" + "a" * 96)
                    for scope in ["public", *map(str, range(48))] for n in range(256)])
        count = "pressure" if args.pressure else "80" if traces else str(args.count)
        result = json.loads(subprocess.check_output(
            ["node", str(HERE / "load.mjs"), str(port), count, ref.HOST, *neighbors]))
        workers = worker_snapshot(kernel.pid) if args.linux_workers else None
        if neighbors and traces:
            capture(app, [b for b in result["batches"] if b["name"] in ("prime", "burst", "sustained")])
            for host, app_b in neighbors.items():
                capture(app_b, [b for b in result["batches"] if b.get("neighbor") == host])
        elif traces:
            capture(app, result["batches"])
        with sqlite3.connect(db) as conn:
            saved = dict(conn.execute("SELECT id,value FROM records WHERE scope='public' AND id NOT LIKE 'seed-%'"))
            assert all(saved.get(key) == key for key in result["writes"])
    return dict(slots=slots, traces=traces, batches=result["batches"], verifiedWrites=len(result["writes"]),
                workers=workers)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--linux-workers", action="store_true", help="Use the production Wasm policy and check the worker identity.")
    parser.add_argument("--fixture", type=Path, help="Read the reference files from a Docker build context.")
    parser.add_argument("--kernel", type=Path, default=RUST / "target/release/kernel")
    parser.add_argument("--runner", type=Path, default=RUST / "functions-runner-wasm/target/release/konae-functions-runner-wasm")
    parser.add_argument("--preparer", type=Path, default=RUST / "functions-prepare/target/release/konae-functions-prepare")
    parser.add_argument("--hono-router", choices=["trie", "lazy", "ready"], default="trie",
                        help="Use TrieRouter or let Hono select a router on first request or at module load.")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--soak", type=int, help="Run the Docker multi-app workload for this many seconds.")
    parser.add_argument("--instances", type=int, default=8, help="Global limit on Linux workers.")
    parser.add_argument("--apps", type=int, choices=[6, 8], default=6)
    parser.add_argument("--count", type=int, default=320)
    parser.add_argument("--neighbors", action="store_true", help="Alternate bursts on A with two reads on B.")
    parser.add_argument("--pressure", action="store_true", help="Send waves of 24 reads, then run two apps concurrently.")
    parser.add_argument("--admissions", type=int, default=8, help="Max requests admitted per Deployment.")
    parser.add_argument("--crowded", action="store_true", help="Run the comparison with seven neighbors and two slots per app.")
    parser.add_argument("--compare", type=Path, help="Compare a second Kernel in ABBA order.")
    parser.add_argument("--label", default="grace", help="Name of the comparison variant.")
    args = parser.parse_args()
    if not 1 <= args.instances <= 4096:
        parser.error("--instances must be between 1 and 4096.")
    if args.soak is not None and (args.soak < 1 or not args.linux_workers or args.compare or args.neighbors or args.pressure):
        parser.error("--soak needs a positive duration and --linux-workers without another profile.")
    if args.pressure and (args.neighbors or args.crowded or args.compare):
        parser.error("--pressure is a separate profile.")
    if args.crowded:
        if not args.compare:
            parser.error("--crowded needs --compare")
        args.neighbors = True
    if args.compare and not args.neighbors:
        parser.error("--compare needs --neighbors")
    if args.rounds < 1 or args.count < 8:
        parser.error("Use at least one round and eight requests per batch.")
    report = dict(honoRouter=args.hono_router, nofile=resource.getrlimit(resource.RLIMIT_NOFILE)[0], platform=platform.platform(),
                  linuxWorkers=args.linux_workers, kernelUid=os.geteuid(), cpus=os.cpu_count(),
                  admissions=args.admissions, pressure=args.pressure, instances=args.instances,
                  node=subprocess.check_output(["node", "-v"], text=True).strip(),
                  sha256={p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                          for p in (args.kernel, args.runner, args.preparer)}, trials=[])
    with tempfile.TemporaryDirectory(prefix="konae-concurrency-") as tmp:
        root = Path(tmp)
        ref = fixture(root, args.fixture)
        configure_hono(root, args.hono_router)
        app = ref.app_folder(root, "shared")
        (root / "cache").mkdir(mode=0o700)
        if args.soak:
            import soak
            folders = {ref.HOST: app}
            for i in range(1, args.apps):
                slug = f"neighbor-{i}"
                folders[slug + ".localhost"] = create_neighbor(ref, root, slug)
            report.update(soak.measure(args, ref, root, kernel_env(ref, root, args, 2, False), folders, worker_snapshot))
            args.output.write_text(json.dumps(report) + "\n")
            return
        neighbors = {}
        if args.neighbors or args.pressure:
            for i in range(7 if args.crowded else 1):
                slug = "neighbor" if not i else f"neighbor-{i}"
                neighbors[slug + ".localhost"] = create_neighbor(ref, root, slug)
        report["neighbors"] = len(neighbors)
        if args.compare:
            base = args.kernel
            report["candidate"] = hashlib.sha256(args.compare.read_bytes()).hexdigest()
            for binary in (base, args.compare, args.compare, base):
                args.kernel = binary
                print(f"Testing {binary}", flush=True)
                result = trial(ref, root, app, args, 2 if args.crowded else 8, True, len(report["trials"]), neighbors)
                result["variant"] = "base" if binary == base else args.label
                report["trials"].append(result)
                args.output.write_text(json.dumps(report) + "\n")
            return
        slots = [2, 4, 8]
        rounds = args.rounds if args.pressure else 1 if neighbors else args.rounds + 1
        for turn in range(rounds):
            for n in slots:
                traces = args.neighbors or turn == args.rounds
                print(f"Round {turn + 1}, slots {n}, traces {traces}", flush=True)
                result = trial(ref, root, app, args, n, traces, len(report["trials"]), neighbors)
                report["trials"].append(result)
                args.output.write_text(json.dumps(report) + "\n")
            slots = slots[1:] + slots[:1]


if __name__ == "__main__":
    main()
