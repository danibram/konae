"""Measure both image binaries on a disposable Linux worker after the image round trip."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent


def measure(work, name, test, binary, *args):
    path = work / (name + ".json")
    subprocess.run([sys.executable, HERE / "with-minio.py", sys.executable, HERE / test,
                    binary, *args, "--report", path], check=True)
    return json.loads(path.read_text())


def qualify(work, upgrade, architecture):
    images = [step["image"] for step in upgrade["steps"][:2]]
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
              "capacity": [], "baseline": []}
    for size in (1, 100, 1000):
        for index in range(5):
            for role in (list(binaries) if index % 2 == 0 else list(reversed(binaries))):
                run = measure(work, f"{role}-{size}-{index}", "operating-capacity.py", binaries[role],
                              "--dormant", str(size), "--samples", "500")
                result["capacity" if role == "candidate" else "baseline"].append(run)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("upgrade", type=Path)
    parser.add_argument("architecture", choices=["amd64", "arm64"])
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        report = qualify(Path(tmp), json.loads(args.upgrade.read_text()), args.architecture)
        args.report.write_text(json.dumps(report, indent=2) + "\n")
