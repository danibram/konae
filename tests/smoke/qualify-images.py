"""Measure both image binaries on a disposable Linux worker after the image round trip."""
import argparse
import hashlib
import json
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
LOADS = ("writers1", "writers8", "files")
LATENCY_LIMIT = 1.2


def measure(work, name, test, binary, *args):
    path = work / (name + ".json")
    placement = ["--isolate-cpus"] if test == "operating-capacity.py" else []
    proc = subprocess.run([sys.executable, HERE / "with-minio.py", *placement, sys.executable, HERE / test,
                           binary, *args, "--report", path])
    report = json.loads(path.read_text()) if path.exists() else {}
    if proc.returncode:
        report.update(ok=False, exitCode=proc.returncode)
    if "ok" not in report:
        raise RuntimeError(f"No verdict for {name}")
    return report


def compare_latency(candidate, reference):
    """Block a load only when its median passes 1.2 times the idle latency and is 10 % worse than the reference.

    The reference is one fixed release. Compared with the previous release, small losses would add up unseen."""
    verdict = {}
    for label in LOADS:
        new, old = (median(run["neighborP95Ratio"][label] for run in runs) for runs in (candidate, reference))
        verdict[label] = {"candidate": new, "reference": old, "change": round(new / old - 1, 3),
                          "blocked": new >= LATENCY_LIMIT and new >= 1.1 * old}
    return verdict


def valid_run(run):
    return run.get("functionalOk") and not run.get("generatorDelayed") and "exitCode" not in run


def latency_settled(report):
    """Three ratios below the limit keep the median of five below it for that load."""
    runs = report["capacity"]
    return (len(runs) >= 3 and all(map(valid_run, runs))
            and sum(1 for run in report["baseline"] if valid_run(run)) >= 3
            and all(sum(run["neighborP95Ratio"][label] < LATENCY_LIMIT for run in runs) >= 3
                    for label in LOADS))


def release_failures(report):
    failures = [] if report["traffic"]["ok"] else ["the traffic check failed"]
    valid = {role: [run for run in report[role] if valid_run(run)]
             for role in ("capacity", "baseline")}
    if len(valid["capacity"]) < len(report["capacity"]):
        failures.append("a capacity run failed or its load generator was late")
    if any("neighborIdle" in run["budgetFailures"] for run in valid["capacity"]):
        failures.append("the idle latency reached 10 ms")
    if len(valid["capacity"]) < 3 or len(valid["baseline"]) < 3:
        return [*failures, "too few valid runs to compare"]
    report["latency"] = compare_latency(valid["capacity"], valid["baseline"])
    return failures + [f"{label} is {row['change']:.1%} worse than the reference"
                       for label, row in report["latency"].items() if row["blocked"]]


def qualify(work, upgrade, architecture, release=False, reference=None):
    if not release and upgrade.get("requiresSignIn"):
        return {"architecture": architecture, "upgrade": upgrade, "maintenanceRequired": True}
    images = [step["image"] for step in upgrade["steps"][:2]]
    images[0] = reference or images[0]
    binaries = {}
    for role, image in zip(("baseline", "candidate"), images):
        actual = subprocess.check_output(["docker", "image", "inspect", "--format", "{{.Architecture}}", image])
        if actual.decode().strip() != architecture:
            raise ValueError("unexpected image architecture")
        container = subprocess.check_output(["docker", "create", image], text=True).strip()
        try:
            binaries[role] = work / role
            subprocess.run(["docker", "cp", f"{container}:/usr/local/bin/konae", binaries[role]], check=True)
        finally:
            subprocess.run(["docker", "rm", "-v", container], check=True)
    with binaries["candidate"].open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    result = {"candidateBinarySha256": digest, "architecture": architecture, "upgrade": upgrade,
              "traffic": measure(work, "traffic", "traffic-restart.py", binaries["candidate"], "--cycles", "30"),
              "capacity": [], "baseline": [], "inconclusive": []}
    for size in ((1,) if release else (1, 100, 1000)):
        for index in range(5):
            for role in (list(binaries) if index % 2 == 0 else list(reversed(binaries))):
                for attempt in range(2):
                    run = measure(work, f"{role}-{size}-{index}-{attempt}", "operating-capacity.py",
                                  binaries[role], "--dormant", str(size), "--samples", "500")
                    if not run.get("generatorDelayed") or attempt or not run.get("functionalOk"):
                        break
                    result["inconclusive"].append({"role": role, "run": run})
                result["capacity" if role == "candidate" else "baseline"].append(run)
            if release and index < 4 and latency_settled(result):
                print(f"Each load has three ratios below {LATENCY_LIMIT} after {index + 1} pairs.")
                break
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("upgrade", type=Path)
    parser.add_argument("architecture", choices=["amd64", "arm64"])
    parser.add_argument("report", type=Path)
    parser.add_argument("--release", action="store_true", help="gate the image pair on the small scale before tagging")
    parser.add_argument("--reference", help="image whose latency the candidate is compared with")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        report = qualify(Path(tmp), json.loads(args.upgrade.read_text()), args.architecture, args.release, args.reference)
        failures = release_failures(report) if args.release else []
        args.report.write_text(json.dumps(report, indent=2) + "\n")
        if report.get("maintenanceRequired"):
            print("Schedule maintenance. Sign-in required on " + ", ".join(report["upgrade"]["requiresSignIn"]),
                  file=sys.stderr)
            raise SystemExit(3)
        for label, row in report.get("latency", {}).items():
            print(f"{label}: {row['candidate']:.3f} against {row['reference']:.3f} in the reference, {row['change']:+.1%}")
        if failures:
            raise SystemExit("The candidate failed qualification: " + "; ".join(failures) + ".")
        if not args.release and (not report["traffic"]["ok"] or any(not run["ok"] for run in report["capacity"])):
            raise SystemExit("The candidate failed qualification. Check the traffic and capacity reports.")
