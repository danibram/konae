"""Compare two sets of Actions log-ID files, each with a jobids file of ID and job name."""
import argparse
from collections import Counter
from pathlib import Path
import re
import shlex
import sys


def commands(body, output):
    for line in re.sub(r"\\\n\s*", " ", body).splitlines():
        line = line.strip()
        if "--no-run" in line:
            continue
        if line.startswith("python3 scripts/ci-wasm.py "):
            flags = re.search(r"^Wasm test flags (.+)$", output, re.M)
            yield "wasm " + (flags[1] if flags else "missing flags")
        elif "linux-cargo.sh test " in line:
            yield line.replace("kernel-rs/functions-runner-wasm/linux-cargo.sh test --release --locked -- ", "wasm ")
        elif line.startswith(("python3 tests/smoke/", "python3 ops/tests/", "bash tests/smoke/",
                              "scripts/test-exported-functions-compose.sh", "python3 spikes/functions-performance/",
                              "cargo test ", "scripts/ci-test.sh ", "setpriv ", "run_tests ")):
            if "install-rustfs.sh" in line:
                continue
            line = re.split(r" \| tee | > \"\$cglog\"| \|\| diagnose", line)[0]
            line = re.sub(r"^run_tests \d+ ", "run_tests ", line)
            line = re.sub(r"scripts/ci-test.sh (\w+) \d+", r"libtest \1", line)
            for suite, target in [("kernel", "kernel --lib"), ("backup", "konae-backup --features s3 --lib"),
                                  ("durable_sqlite", "konae-backup --features s3 --test durable_sqlite")]:
                line = re.sub(r"cargo test --release --locked (?:--manifest-path kernel-rs/Cargo.toml )?-p " + target,
                              "libtest " + suite, line)
            yield shlex.join(arg for arg in shlex.split(line) if arg != "--" or "libtest " not in line)
        elif line.startswith(("for change ", "for profile ", "for operation ", 'if [[ "$YEAR"', 'if [[ "$profile"',
                              "dormant=", "samples=", "cycles=", "files=", "length=", "export PREVIOUS_IMAGE=",
                              "CANDIDATE_IMAGE=", "tag=$(gh release", "digest=$(docker buildx")):
            yield line


def records(job, log):
    arch = re.search(r"\b(amd64|arm64)\b", job)
    platform = arch[1] if arch else "amd64"
    log = re.sub(r"^\S+Z |\x1b\[[\d;]*m", "", log, flags=re.M)
    image = re.search(r"^Image: (ubuntu-\S+)", log, re.M)
    if image:
        platform += " " + image[1]
    result = Counter()
    for group in re.split(r"^##\[group\]Run ", log, flags=re.M)[1:]:
        header, _, output = group.partition("##[endgroup]")
        body, shell, metadata = header.partition("\nshell: ")
        if not shell:
            continue
        calls = list(commands(body.partition("\n")[2], output))
        if not calls:
            continue
        env = sorted(re.findall(r"^  ((?!(?:TEST_BINARY|GH_TOKEN):)[A-Z][A-Z_0-9]*: .*)$", metadata, re.M))
        scope = " ".join([platform, *env])
        wasm = calls[0].startswith("wasm ")
        if not wasm:
            for call in calls:
                result[f"command {call} | {scope}"] += 1
        context = " | ".join([*calls, scope])
        for name, status in re.findall(r"^test (\S+) \.\.\. (.*)$", output, re.M):
            state = "ignored" if status.startswith("ignored") else "executed"
            result[f"{state} {name} | {context}"] += 1
        for count in re.findall(r"^running (\d+) tests?$", output, re.M):
            if wasm:
                result[f"selected | {context}"] += int(count)
            else:
                result[f"selected {count} | {context}"] += 1
        for count in re.findall(r"^Ran (\d+) tests? in ", output, re.M):
            result[f"python {count} | {context}"] += 1
        for passed, failed, ignored, measured in re.findall(
                r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured;", output, re.M):
            for state, count in zip(("passed", "failed", "ignored", "measured"), (passed, failed, ignored, measured)):
                result[f"{state} | {context}"] += int(count)
    return result


def read(directory):
    result = Counter()
    for entry in (directory / "jobids").read_text().splitlines():
        identifier, name = entry.split(maxsplit=1)
        result.update(records(name, (directory / f"log-{identifier}").read_text(encoding="utf-8-sig")))
    if not result:
        sys.exit(f"No tests or drills found in {directory}")
    return result


def diff(old, new):
    for sign, changes in [("-", old - new), ("+", new - old)]:
        for record, count in sorted(changes.items()):
            yield f"{sign} {count}x {record}"


def check():
    log = """##[group]Run tests
cargo test --release --locked -p kernel --lib -- --ignored
python3 tests/smoke/live-restore.py konae --s3
shell: bash
env:
  RUST_TEST_THREADS: 2
##[endgroup]
running 2 tests
test one ... ok
test two ... ok
"""
    before = records("recovery", log)
    for change, replacement, expected in [
        ("test two ... ok", "", "executed two"),
        ("running 2 tests", "running 1 test", "selected 2"),
        ("python3 tests/smoke/live-restore.py konae --s3", "", "command python3 tests/smoke/live-restore.py"),
        ("--ignored", "", "command libtest kernel --ignored"),
        ("  RUST_TEST_THREADS: 2", "", "RUST_TEST_THREADS: 2"),
    ]:
        after = records("recovery", log.replace(change, replacement))
        if not any(line.startswith("-") and expected in line for line in diff(before, after)):
            sys.exit(f"Missed change to {change}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old", type=Path)
    parser.add_argument("new", type=Path)
    args = parser.parse_args()
    check()
    changes = list(diff(read(args.old), read(args.new)))
    for change in changes:
        print(change)
    sys.exit(bool(changes))
