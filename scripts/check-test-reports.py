"""Require one successful Bun run for every test file in the checkout."""
from pathlib import Path
import subprocess
import sys
import xml.etree.ElementTree as ET


def check(directory):
    expected = set(subprocess.check_output([
        "git", "ls-files", "--cached", "--others", "--exclude-standard", "-z",
        "*.test.ts", "*.test.tsx", "*.test.js", "*.test.jsx", "*.spec.ts", "*.spec.tsx", "*.spec.js", "*.spec.jsx",
    ], text=True).strip("\0").split("\0"))
    owners = {}
    total = 0
    for report in sorted(directory.glob("*.xml")):
        result = ET.parse(report).getroot()
        count = int(result.attrib["tests"])
        if not count or any(int(result.get(key, 0)) for key in ("skipped", "failures", "errors")):
            raise SystemExit(f"{report.stem} has missing, skipped or failed tests. Check its Bun output.")
        for suite in result.findall("testsuite"):
            file = suite.attrib["file"]
            if file in owners:
                raise SystemExit(f"{file} ran twice in {owners[file]} and {report.stem}")
            owners[file] = report.stem
        total += count
    missing = expected - owners.keys()
    if missing:
        raise SystemExit("Missing test files: " + ", ".join(sorted(missing)))
    print(f"test:all passed {total} tests across {len(owners)} files with 0 skips.")


if __name__ == "__main__":
    check(Path(sys.argv[1]))
