"""Install identical test probes in two temporary copies of the Kernel."""

import hashlib
import json
import os
import shutil
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def git(*args):
    return subprocess.check_output(["git", "-C", REPO, *args], text=True).strip()


def tree(ref):
    return git("rev-parse", "--verify", "--end-of-options", ref + "^{tree}")


def install(src):
    for target, probe in [("actions/program_cache.rs", "cache"), ("actions/search.rs", "search")]:
        path = src / target
        text = path.read_text()
        anchor = "\nmod tests {\n"
        if text.count(anchor) != 1:
            raise ValueError(f"Missing unique tests module in {target}")
        path.write_text(text.replace(anchor, anchor + (HERE / f"{probe}.rs").read_text()))
    for target, probe in [("lib.rs", "samples"), ("server/mod.rs", "transfers")]:
        with (src / target).open("a") as out:
            out.write("\n" + (HERE / f"{probe}.rs").read_text())


def fingerprint(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def control_sources(src):
    controls = {"sqlite": (src / "sqlite_bench.rs").read_text()}
    for path, name in [
        ("actions/program_cache.rs", "bench_starter_parse_and_cache_hit"),
        ("files/index.rs", "bench_file_index_lookup_at_capacity"),
    ]:
        text = (src / path).read_text()
        start = text.index("fn " + name + "(")
        controls[name] = text[start : text.index("\n    }", start)]
    return controls


def build(work, revision, side):
    checkout = work / side
    checkout.mkdir()
    with (work / "source.tar").open("wb") as stream:
        subprocess.run(["git", "-C", REPO, "archive", revision], stdout=stream, check=True)
    subprocess.run(["tar", "-xf", work / "source.tar", "-C", checkout], check=True)
    rust = checkout / "kernel-rs"
    src = rust / "kernel/src"
    if side == "candidate" and control_sources(src) != control_sources(work / "base/kernel-rs/kernel/src"):
        raise ValueError("The two revisions have different benchmark controls")
    install(src)
    # Cargo can reuse a test executable across copies with identical package metadata.
    env = dict(os.environ, CARGO_TARGET_DIR=str(checkout / "target"))
    result = subprocess.run(
        [
            "cargo",
            "test",
            "--release",
            "--locked",
            "--no-run",
            "--message-format=json-render-diagnostics",
            "-p",
            "kernel",
            "--lib",
        ],
        cwd=rust,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        check=True,
    )
    (binary,) = [
        item["executable"]
        for item in map(json.loads, result.stdout.splitlines())
        if item.get("executable") and item["target"]["name"] == "kernel"
    ]
    shutil.copy2(binary, work / (side + ".bin"))
