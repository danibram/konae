"""Alternate two packaged Kernels, both on StarlingMonkey, on one machine."""
from contextlib import ExitStack
from pathlib import Path
from statistics import median
import json, os, platform, subprocess, sys, tempfile, time
import linux

SIDES = ("base", "cow")
SESSIONS, SAMPLES = 8, 60


def mapped(container):
    """Count writable private mappings of the native component in the workers."""
    counts = []
    for pid in linux.workers(container):
        maps = subprocess.run(["sudo", "cat", f"/proc/{pid}/maps"], capture_output=True, text=True).stdout
        counts.append(sum(".cwasm" in line and line.split()[1].startswith("rw") for line in maps.splitlines()))
    return max(counts, default=0)


def rss(container):
    total = 0
    for pid in linux.workers(container):
        for line in subprocess.run(["sudo", "cat", f"/proc/{pid}/smaps_rollup"], capture_output=True, text=True).stdout.splitlines():
            if line.startswith("Pss:"):
                total += int(line.split()[1])
    return total


with tempfile.TemporaryDirectory(prefix="konae-ab-") as scratch:
    root = Path(scratch); os.chmod(root, 0o755)
    runs = {side: [] for side in SIDES}; extra = {side: [] for side in SIDES}
    with ExitStack() as stack:
        kernels = {side: stack.enter_context(linux.kernel(f"measure-{side}", "wasm", linux.export_app(root / side))) for side in SIDES}
        for session in range(SESSIONS):
            for side in SIDES if session % 2 == 0 else SIDES[::-1]:
                container, client = kernels[side]
                for path in linux.PATHS: client.counter("GET", path)
                extra[side].append({"writableComponentMaps": mapped(container), "workerPssKb": rss(container)})
                runs[side].append(linux.measure(container, client, SAMPLES))
    summary = {}
    for case in ("get", "post", "alternating", "cold"):
        for path in runs["base"][0][case]:
            per = {side: [median(run[case][path]) for run in runs[side]] for side in SIDES}
            summary[f"{case}:{path}"] = {side: {"median": round(median(v), 3), "min": min(v), "max": max(v)} for side, v in per.items()}
    report = {"kernel": platform.release(), "arch": platform.machine(), "summary": summary, "extra": extra, "sessions": runs}
    Path(sys.argv[1]).write_text(json.dumps(report))
    print(json.dumps({key: report[key] for key in ("kernel", "arch", "summary", "extra")}, indent=1))
