"""Run each durable wake crash case in an independent disposable RustFS bucket."""
import argparse
import json
from pathlib import Path
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--kernel-cli", required=True, type=Path)
    parser.add_argument("--functions-runner", required=True, type=Path)
    parser.add_argument("--functions-preparer", required=True, type=Path)
    parser.add_argument("--source-builder", required=True, type=Path)
    parser.add_argument("--bun", required=True, type=Path)
    parser.add_argument("--typst", type=Path, default=Path("/opt/homebrew/bin/typst"))
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    cases = ("notices-before", "notices-after", "documents-before", "documents-after",
             "file-intake-before", "file-intake-after", "cron")
    results = []
    for case in cases:
        evidence = output / f"{case}.jsonl"
        log = output / f"{case}.log"
        command = [sys.executable, "tests/smoke/with-rustfs.py", sys.executable,
                   "tests/smoke/durable-wakes.py", "--binary", str(args.binary.resolve()),
                   "--kernel-cli", str(args.kernel_cli.resolve()), "--functions-runner",
                   str(args.functions_runner.resolve()), "--functions-preparer",
                   str(args.functions_preparer.resolve()), "--typst", str(args.typst.resolve()),
                   "--source-builder", str(args.source_builder.resolve()), "--bun", str(args.bun.resolve()),
                   "--evidence", str(evidence), "--case", case]
        with log.open("wb") as stream:
            status = subprocess.run(command, stdout=stream, stderr=subprocess.STDOUT)
        results.append({"case": case, "exitCode": status.returncode,
                        "command": command, "evidence": str(evidence), "log": str(log)})
        print(json.dumps(results[-1], sort_keys=True), flush=True)
    (output / "matrix.json").write_text("".join(json.dumps(item, sort_keys=True) + "\n" for item in results))
    return 1 if any(item["exitCode"] for item in results) else 0


if __name__ == "__main__":
    raise SystemExit(main())
