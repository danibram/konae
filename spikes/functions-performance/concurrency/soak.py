"""Measure sustained contention in the production Linux Wasm worker pool."""
import csv
import json
from pathlib import Path
import sqlite3
import subprocess
import time


def usage(folder):
    return sqlite3.connect(f"file:{folder}/data/usage.sqlite?mode=ro", uri=True, timeout=1)


def collect(folders, cursors, writer):
    for i, folder in enumerate(folders):
        with usage(folder) as db:
            rows = db.execute("""SELECT id,at,cold,queue_us,initialization_us,execution_us,outcome
                FROM function_latency WHERE id > ? ORDER BY id""", (cursors[i],)).fetchall()
        db.close()
        if rows:
            writer.writerows((i, *row) for row in rows)
            cursors[i] = rows[-1][0]


def resources(pid, elapsed):
    proc = Path("/proc")
    rss = []
    kernel = 0
    for status in proc.glob("[0-9]*/status"):
        try:
            values = dict(line.split(":", 1) for line in status.read_text().splitlines() if ":" in line)
        except (FileNotFoundError, ProcessLookupError):
            continue
        if status.parent.name == str(pid):
            kernel = int(values["VmRSS"].split()[0])
        if int(values["PPid"]) == pid and "VmRSS" in values and int(values["Uid"].split()[1]) == 10002:
            rss.append(int(values["VmRSS"].split()[0]))
    cpu = dict(line.split() for line in Path("/sys/fs/cgroup/cpu.stat").read_text().splitlines())
    return dict(seconds=round(elapsed, 3), kernelKiB=kernel, workersKiB=sum(rss),
                live=len(rss), cpuUs=int(cpu["usage_usec"]))


def measure(args, ref, root, env, folders, worker_snapshot):
    port = int(env["KONAE_KERNEL_PORT"])
    log = root / "kernel.log"
    timings = args.output.with_suffix(".usage.csv")
    samples = args.output.with_suffix(".http.csv")
    history = []
    with ref.server([str(args.kernel.resolve())], env, log, port, "/_konae/health") as kernel:
        for i, folder in enumerate(folders.values()):
            with sqlite3.connect(folder / "data/database.sqlite") as db:
                db.execute("PRAGMA journal_mode=WAL")
                db.executemany("INSERT INTO records VALUES (?,?,?)", (
                    (scope, f"seed-{n:04d}", f"app-{i}-{n}-" + "a" * 96)
                    for scope in ["public", *map(str, range(48))] for n in range(256)))
            db.close()
        cmd = ["node", str(Path(__file__).with_suffix(".mjs")), str(port), str(args.soak),
               str(samples), *folders]
        with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as client, \
                timings.open("w") as file:
            if client.stdout.readline().strip() != "ready":
                raise RuntimeError("Warmup failed")
            time.sleep(3)
            cursors = []
            for folder in folders.values():
                with usage(folder) as db:
                    cursors.append(db.execute("SELECT max(id) FROM function_latency").fetchone()[0])
                db.close()
            writer = csv.writer(file, lineterminator="\n")
            writer.writerow(["app", "id", "at_ms", "cold", "queue_us", "init_us", "execution_us", "outcome"])
            history.append(resources(kernel.pid, 0))
            started = time.monotonic()
            print(f"Starting {args.label} with {len(folders)} apps for {args.soak}s", flush=True)
            client.stdin.write("go\n")
            client.stdin.flush()
            while client.poll() is None:
                try:
                    client.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    collect(folders.values(), cursors, writer)
                    history.append(resources(kernel.pid, time.monotonic() - started))
                    if len(history) % 15 == 0:
                        print(f"{history[-1]['seconds']}s, Usage ids {cursors}", flush=True)
            history.append(resources(kernel.pid, time.monotonic() - started))
            progress = [json.loads(line) for line in client.stdout]
            if client.returncode or not progress or "duration" not in progress[-1]:
                raise RuntimeError("Load client failed")
            time.sleep(3)
            collect(folders.values(), cursors, writer)
            workers = worker_snapshot(kernel.pid)
    messages = log.read_text(errors="replace").splitlines()
    return dict(variant=args.label, seconds=args.soak, apps=len(folders), slots=2, workers=workers,
                resources=history, client=progress, cronWarnings=sum("next cron deadline" in x for x in messages),
                logLines=len(messages))
