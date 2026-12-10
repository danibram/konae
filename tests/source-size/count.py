import json
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path, PurePosixPath

BASE = "108e0b5e0d1a2a90318322d5a371d15dc507caf6"
COUNTER = Path(__file__).parent / "target/debug/konae-source-size"
SOURCE_TYPES = {
    ".bash", ".c", ".cjs", ".conf", ".css", ".go", ".h", ".html", ".js", ".json", ".jsx", ".mjs",
    ".mts", ".py", ".rs", ".service", ".sh", ".sql", ".template", ".toml", ".ts", ".tsx", ".tsv", ".wit",
    ".yaml", ".yml",
}
EXCLUDED_PATHS = {"vendor", "target", "node_modules", "dist", "fixtures", "test-fixtures", "test", "tests"}
EXCLUDED_ROOTS = {"spikes", "docs", "tests", ".bb", ".claude", ".codex", ".cursor", ".github", ".worktrees"}
GENERATED = {
    "examples/site/pages/es/index.html",
    "examples/site/styles.css",
    "kernel-rs/kernel/src/modules.json",
    "kernel-rs/konae/src/project-templates.json",
    "kernel-rs/konae/src/sdk-guide.json",
    "src/lib/node-compat-providers.js",
    "src/runtime/sqlite/sql-wasm.mjs",
}
VALIDATION_ONLY = {
    "examples/product-fit/smoke.ts",
    "examples/replay-support.ts",
    "kernel-rs/backup/block-measure.py",
    "kernel-rs/kernel/examples/block-format.rs",
    "kernel-rs/kernel/src/copies/pilot.rs",
    "kernel-rs/kernel/src/sqlite_bench.rs",
    "scripts/durable-browser-smoke.mjs",
    "scripts/durable-provider-smoke.mjs",
    "scripts/test-exported-functions-compose.sh",
    "src/kernel/refusal-cases.ts",
}
SHARED_FIXTURES = {"kernel-rs/kernel/src/build-identity-case.json"}

def is_source(name):
    path = PurePosixPath(name)
    if path.parts[0] in EXCLUDED_ROOTS or EXCLUDED_PATHS.intersection(path.parts[:-1]):
        return False
    if name.startswith(("examples/probes/", "kernel-rs/functions-runner-wasm/measure/")):
        return False
    if name in VALIDATION_ONLY | SHARED_FIXTURES or (name.startswith("examples/showcase/") and path.name in {"replay.ts", "replay-all.ts"}):
        return False
    if path.name == "package-lock.json" or (path.suffix == ".py" and path.name.startswith("test_")):
        return False
    if name in GENERATED or re.search(r"(^tests[.]rs$|_tests[.]rs$|[-_]cases[.]json$|[.](?:test|spec|integration|e2e|generated|min)[.])", path.name):
        return False
    if path.name.startswith(("playwright.", ".mcp.")):
        return False
    return path.name.startswith("Dockerfile") or path.suffix in SOURCE_TYPES

def git(*args):
    return subprocess.check_output(["git", *args])

def read_sources(ref):
    blobs = []
    for line in git("ls-tree", "-r", "-z", ref).decode().split("\0"):
        if not line:
            continue
        header, name = line.split("\t", 1)
        mode, kind, oid = header.split()
        if kind == "blob" and mode != "120000" and is_source(name):
            blobs.append((name, oid))
    data = git_batch(oid for _, oid in blobs)
    return dict(zip((name for name, _ in blobs), data, strict=True))

def git_batch(oids):
    output = subprocess.run(
        ["git", "cat-file", "--batch"],
        input="".join(oid + "\n" for oid in oids).encode(),
        check=True, stdout=subprocess.PIPE,
    ).stdout
    offset = 0
    while offset < len(output):
        header_end = output.index(b"\n", offset)
        size = int(output[offset:header_end].split()[-1])
        start = header_end + 1
        yield output[start : start + size]
        offset = start + size + 1

def measure(ref):
    sources = read_sources(ref)
    rust = {
        name: contents for name, contents in sources.items() if name.endswith(".rs")
    }
    rust_lines = subprocess.run(
        [COUNTER], input=b"".join(str(len(contents)).encode() + b"\n" + contents for contents in rust.values()),
        check=True, stdout=subprocess.PIPE,
    ).stdout.splitlines()
    rust_counts = dict(zip(rust.keys(), map(int, rust_lines), strict=True))
    files = {}
    groups = Counter()
    for name, contents in sources.items():
        parts = name.split("/")
        group = "/".join(parts[:2]) if parts[0] == "kernel-rs" else parts[0] if len(parts) > 1 else "(root)"
        lines = rust_counts[name] if name in rust_counts else sum(bool(line.strip()) for line in contents.splitlines())
        files[name] = lines
        groups[group] += lines
    return {"ref": git("rev-parse", ref).decode().strip(), "total": sum(files.values()), "groups": dict(groups), "files": files}

base, head = measure(BASE), measure(sys.argv[1] if len(sys.argv) > 1 else "HEAD")
print(json.dumps({
    "base": base,
    "head": head,
    "reduction": base["total"] - head["total"],
    "target": base["total"] // 2,
}, indent=2))
