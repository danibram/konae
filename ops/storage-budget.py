"""Measure the installation volume off the request path and check operator budgets."""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import stat


def category(path):
    top = path.parts[0]
    if top == ".s3-sqlite-cache-v1":
        return "closedSQLite"
    if "quarantine" in top or top.startswith(".historical-app-restore-"):
        return "quarantine"
    if "backups" in path.parts or top.startswith("copies"):
        return "copies"
    if path.name.endswith(("-wal", "-shm", "-journal")):
        return "journals"
    if path.name.endswith(".sqlite"):
        return "sqlite"
    if top == "apps" and len(path.parts) > 2 and path.parts[2] in ("dist", "server"):
        return "builds"
    if top.startswith(".") or top == "transfers":
        return "work"
    return "other"


def measure(root):
    device = root.stat().st_dev
    stack, seen, sizes = [root], set(), Counter()
    apps, databases = Counter(), Counter()
    skipped = 0
    while stack:
        directory = stack.pop()
        try:
            with os.scandir(directory) as entries:
                for entry in entries:
                    try:
                        info = entry.stat(follow_symlinks=False)
                    except FileNotFoundError:
                        skipped += 1
                        continue
                    if info.st_dev != device:
                        skipped += 1
                    elif stat.S_ISDIR(info.st_mode):
                        stack.append(Path(entry.path))
                    elif stat.S_ISREG(info.st_mode) and info.st_ino not in seen:
                        seen.add(info.st_ino)
                        relative = Path(entry.path).relative_to(root)
                        kind = category(relative)
                        allocated = info.st_blocks * 512
                        sizes[kind] += allocated
                        if len(relative.parts) > 2 and relative.parts[0] == "apps":
                            app = relative.parts[1]
                            apps[app] += allocated
                            if kind in ("sqlite", "journals"):
                                databases[app] += allocated
        except FileNotFoundError:
            skipped += 1
    volume = os.statvfs(root)
    return {"bytes": dict(sizes), "freeBytes": volume.f_bavail * volume.f_frsize,
            "freeInodes": volume.f_favail, "skipped": skipped,
            "maxAppBytes": max(apps.values(), default=0),
            "maxAppSQLiteBytes": max(databases.values(), default=0)}


def evaluate(report, limits):
    if not isinstance(limits, dict) or not limits:
        raise ValueError("specify at least one budget")
    failures = []
    for key, threshold in limits.items():
        if type(threshold) is not int or threshold < 0:
            raise ValueError("budgets must be non-negative integers")
        if key in ("freeBytes", "freeInodes"):
            failed = report[key] < threshold
        elif key in ("maxAppBytes", "maxAppSQLiteBytes"):
            failed = report[key] > threshold
        elif key in ("closedSQLite", "quarantine", "copies", "journals", "sqlite", "builds", "work", "other"):
            failed = report["bytes"].get(key, 0) > threshold
        else:
            raise ValueError("unknown budget")
        if failed:
            failures.append(key)
    return failures


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("limits", type=Path)
    args = parser.parse_args()
    report = measure(args.root.resolve(strict=True))
    report["failed"] = evaluate(report, json.loads(args.limits.read_text()))
    print(json.dumps(report, sort_keys=True))
    raise SystemExit(1 if report["failed"] or report["skipped"] else 0)
