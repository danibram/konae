"""Invalidate dependency builds on feature changes but ignore release version bumps."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tomllib

root = Path(sys.argv[1])
packages = tomllib.loads((root / "Cargo.lock").read_text())["package"]
local = {p["name"] for p in packages if "source" not in p}
inputs = {"dependencies": [p for p in packages if "source" in p]}
paths = subprocess.check_output(["git", "ls-files", "kernel-rs/Cargo.toml", "kernel-rs/**/Cargo.toml"], text=True)
for path in map(Path, paths.splitlines()):
    manifest = tomllib.loads(path.read_text())
    if path == root / "Cargo.toml" or manifest.get("package", {}).get("name") in local:
        manifest.get("workspace", {}).get("package", {}).pop("version", None)
        inputs[str(path)] = manifest
patch = root / "wasmtime-open-file.patch"
if patch.exists():
    inputs["patch"] = patch.read_text()
print("hash=" + hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest())
print("local=" + " ".join(sorted(local)))
