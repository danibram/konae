"""Recognize release metadata without relying on a PR title or branch name."""
import json
import re
import subprocess
import sys
import tomllib


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def version_only(base, head):
    paths = set(git("diff", "--no-renames", "--name-only", "-z", base, head).rstrip("\0").split("\0"))
    if paths - {"CHANGELOG.md"} != {"package.json", "kernel-rs/Cargo.toml", "kernel-rs/Cargo.lock"}:
        return False

    if git("diff", "--summary", base, head):
        return False

    def files(path):
        return [git("show", f"{rev}:{path}") for rev in (base, head)]

    old, new = files("package.json")
    before, after = (json.loads(text)["version"] for text in (old, new))
    if before == after or not re.fullmatch(r"[0-9]+[.][0-9]+[.][0-9]+", after):
        return False
    if old.replace(f'"version": "{before}"', f'"version": "{after}"', 1) != new:
        return False

    old, new = files("kernel-rs/Cargo.toml")
    if tomllib.loads(old)["workspace"]["package"]["version"] != before:
        return False
    if old.replace(f'version = "{before}"', f'version = "{after}"', 1) != new:
        return False

    lock, updated = files("kernel-rs/Cargo.lock")
    for package in tomllib.loads(lock)["package"]:
        if "source" not in package and package["version"] == before:
            prefix = f'name = "{package["name"]}"\nversion = '
            lock = lock.replace(f'{prefix}"{before}"', f'{prefix}"{after}"', 1)
    return lock == updated


if __name__ == "__main__":
    if version_only(sys.argv[1], "HEAD"):
        print("version_only=true")
