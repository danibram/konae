"""Rehearse a pinned pair and require live probes before and after a supervised handoff."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import tempfile
import time

verify = runpy.run_path(str(Path(__file__).with_name("verify-deployment.py")))["verify"]


def require(condition, stage):
    if not condition:
        raise RuntimeError(stage)


def validate(evidence, config):
    previous, candidate = config["previous"], config["candidate"]
    require(evidence["architecture"] == config["architecture"], "architecture")
    upgrade = evidence["upgrade"]
    steps = upgrade["steps"]
    require(upgrade["ok"] is True and len(steps) == 3, "upgrade")
    for count, (step, phase, image) in enumerate(zip(
            steps, ("baseline", "candidate", "rollback"), (previous, candidate, previous)), 1):
        require(step["phase"] == phase and step["image"] == image and step["ok"] is True
                and step["verification"]["ok"] is True and step["confirmed"] == count, phase)
        if phase == "candidate":
            require(step.get("restartPreserved") is True, "candidate restart lost session or lacks proof")
        if count > 1:
            require(step.get("sessionPreserved") is True, f"{phase} requires sign-in, schedule maintenance")
    digest = evidence["candidateBinarySha256"]
    require(re.fullmatch("[a-f0-9]{64}", digest), "candidate binary")
    traffic = evidence["traffic"]
    require(traffic["ok"] is True and traffic["binarySha256"] == digest
            and len(traffic["cycles"]) == 30 and traffic["p95Ms"] < 3000
            and [c["queuedWrite"] for c in traffic["cycles"]] ==
            [f"handoff-{i:03}" for i in range(30)], "handoff")
    runs = evidence["capacity"]
    require(len({r["runId"] for r in runs}) == len(runs), "repeated capacity report")
    for scale in (1, 100, 1000):
        group = [r for r in runs if r["restart"]["additionalDormantApps"] == scale]
        require(len(group) >= 5, "capacity repetitions")
        for run in group:
            idle = run["neighborIdle"]
            require(run["binarySha256"] == digest and run["ok"] is True
                    and run["functionalOk"] is True and not run["budgetFailures"]
                    and run.get("generatorDelayed") is False
                    and run["delayMs"] == 30 and run["confirmedAfterRestart"] > 0
                    and run["installationProbe"]["readCompletedDuringHold"] is True
                    and run["restart"]["dormantRequests"] == run["restart"]["historyGets"] == 0
                    and idle["count"] >= 500 and 0 < idle["p95Ms"] < 10, "capacity")
            for label in ("writers1", "writers8", "files"):
                neighbor = run[label]["neighbor"]
                require(neighbor["count"] >= 500 and 0 < neighbor["p95Ms"] < idle["p95Ms"] * 1.2, label)


def save(path, data):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as out:
        json.dump(data, out)
        out.flush()
        os.fsync(out.fileno())
    os.replace(out.name, path)


def command(config, name, *args):
    argv = config["commands"][name]
    require(isinstance(argv, list) and argv and all(isinstance(a, str) for a in argv), name)
    proc = subprocess.run([*argv, *args], stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE if name == "running" else subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, timeout=21600 if name == "rehearse" else 600)
    if name == "rehearse" and proc.returncode == 3:
        raise RuntimeError("The image transition requires sign-in. Schedule maintenance before upgrading.")
    require(proc.returncode == 0, name)
    if name == "running":
        return proc.stdout.decode().strip()


def operate(action, config, state):
    fingerprint = hashlib.sha256(json.dumps(config, sort_keys=True).encode()).hexdigest()
    previous, candidate = config["previous"], config["candidate"]
    require(previous != candidate and all(re.fullmatch(r"[^\s@]+@sha256:[0-9a-f]{64}", image)
                                        for image in (previous, candidate)), "image digests")
    require(config["architecture"] in ("amd64", "arm64"), "architecture")
    record = json.loads(state.read_text()) if state.exists() else {}
    if action == "status":
        return {"ok": True, "matches": record.get("config") == fingerprint,
                "phase": record.get("phase", "new"), "runningMatchesTarget":
                command(config, "running") == record.get("target")}
    reverse = action == "rollback"
    source, target = (candidate, previous) if reverse else (previous, candidate)

    def running(image):
        require(command(config, "running") == image, "running image")

    def probe():
        result = verify(config["probes"])
        require(result["ok"], "deployment probes")
        return [r["ms"] for r in result["checks"]]

    if not reverse:
        running(source)
    if action in ("apply", "rollback"):
        require(record.get("config") == fingerprint, "configuration changed")
        allowed = ("activating", "observing", "applied", "reverting", "checkingRollback") if reverse else ("rehearsed",)
        require(record.get("phase") in allowed, "rehearsal required")
        if not reverse:
            require(0 <= time.time() - record["verified"] < 86400, "expired rehearsal")
    if action == "rehearse":
        save(state, {"phase": "rehearsing", "config": fingerprint})
    if reverse:
        actual = command(config, "running")
        if actual == "stopped":
            command(config, "quiescent", source, target)
            source = actual
        elif actual == target and record["phase"] in ("reverting", "checkingRollback"):
            source = target
        else:
            require(actual == source, "unexpected rollback source")
    command(config, "preflight", source, target, config["architecture"])
    baseline = [] if reverse else probe()
    if action == "check":
        return {"ok": True, "baselineMs": baseline}
    if action == "rehearse":
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "evidence.json"
            command(config, "rehearse", previous, candidate, config["architecture"], str(path))
            evidence = path.read_bytes()
            validate(json.loads(evidence), config)
        running(previous)
        record = {"config": fingerprint, "phase": "rehearsed", "target": previous,
                  "verified": time.time(), "evidenceSha256": hashlib.sha256(evidence).hexdigest()}
    else:
        running(source)
        record.update(phase="reverting" if reverse else "activating", target=target, baselineMs=baseline)
        save(state, record)
        if source != target:
            command(config, action, source, target)
        running(target)
        record["phase"] = "checkingRollback" if reverse else "observing"
        save(state, record)
        record["afterMs"] = probe()
        command(config, "observe", target, "300")
        running(target)
        record["finalMs"] = probe()
        record["phase"] = "rolledBack" if reverse else "applied"
    save(state, record)
    return {"ok": True, **record}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["check", "rehearse", "apply", "rollback", "status"])
    parser.add_argument("config", type=Path)
    parser.add_argument("state", type=Path)
    args = parser.parse_args()
    try:
        with args.state.with_name(args.state.name + ".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = operate(args.action, json.loads(args.config.read_text()), args.state)
    except Exception as error:
        result = {"ok": False, "error": str(error) if type(error) is RuntimeError else type(error).__name__}
    print(json.dumps(result))
    raise SystemExit(0 if result["ok"] else 1)
