"""Implement the operator preparer protocol for the spike fixture."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
import time

SPIKE = Path(__file__).resolve().parent
WASM = SPIKE.parent.parent / "kernel-rs/functions-runner-wasm"
STARLING = "0.21.0:b45eb4dda2fed0eaecd4e5581fb26a99e642d001dbf82f3698aba27564a78ea1"
ABI = "konae-functions-wasm/1"
TOOLS = Path(os.environ.get("KONAE_STARLING_TOOLS", "/tmp/konae-starling-tools"))
NODE = os.environ.get("KONAE_NODE", "/opt/homebrew/bin/node")
GO_INPUTS = [
    SPIKE / "build-go.sh",
    SPIKE / "preview1.wat",
    *sorted(p for p in (SPIKE / "guest").rglob("*") if p.is_file()),
    WASM / "guest/starling.wit",
]


def digest(data):
    return sha256(data).hexdigest()


def fingerprint(paths):
    return digest("".join(digest(path.read_bytes()) for path in paths).encode())


def go_marker():
    return (
        f"// Go spike source SHA-256: {fingerprint(GO_INPUTS)}\n"
        "export function handle() { throw new Error('Requires the Go spike preparer'); }\n"
    ).encode()


def trace(**record):
    if path := os.environ.get("KONAE_GO_SPIKE_TRACE"):
        with open(path, "a") as log:
            log.write(json.dumps(record) + "\n")


def prepare(input_path, output):
    source = input_path.read_bytes()
    is_go = source == go_marker()
    if source.startswith(b"// Go spike source SHA-256: ") and not is_go:
        return {"status": "bundle_contract", "diagnostic": "Go spike source digest did not match"}
    start = time.monotonic()
    env = os.environ.copy()
    env["PATH"] = f"{Path(NODE).parent}:{TOOLS}/node_modules/.bin:/usr/bin:/bin"
    if is_go:
        command = [str(SPIKE / "build-go.sh"), str(output)]
    else:
        env["KONAE_STARLING_TOOLS"] = str(TOOLS)
        env["KONAE_STARLING_PYTHON"] = sys.executable
        command = [NODE, str(WASM / "measure/starling-component.mjs"),
                   str(input_path), str(output), STARLING]
    try:
        result = subprocess.run(command, env=env, capture_output=True, timeout=85)
    except subprocess.TimeoutExpired:
        trace(stage="portable", input=input_path.name, error="preparation exceeded 85 seconds")
        return {"status": "build_limit"}
    if result.returncode:
        diagnostic = result.stderr.decode(errors="replace")[-4096:]
        trace(stage="portable", input=input_path.name, error=diagnostic)
        return {"status": "bundle_contract" if result.returncode == 65 else "init_failed",
                "diagnostic": diagnostic}
    component = output.read_bytes()
    trace(stage="portable", input=input_path.name, bytes=len(component),
          ms=(time.monotonic() - start) * 1000)
    return {"status": "ok", "manifest": {
        "abi": ABI, "inputSha256": digest(source), "componentSha256": digest(component),
    }}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("identity")
    build = commands.add_parser("prepare")
    build.add_argument("--input", type=Path, required=True)
    build.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "identity":
        builders = [Path(__file__), *GO_INPUTS, WASM / "measure/starling-component.mjs",
                    WASM / "measure/starling-wat.py", *sorted((WASM / "guest").glob("*.js"))]
        reply = {
            "abi": ABI,
            "engineSha256": STARLING.split(":")[1],
            "builderFingerprint": fingerprint(builders),
        }
    else:
        reply = prepare(args.input, args.output)
    print(json.dumps(reply))


if __name__ == "__main__":
    main()
