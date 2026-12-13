"""Activate a trusted Vite build in a stable KONAE_EDITOR_DIR. Reinstall an old build to revert."""
import argparse
import fcntl
import hashlib
import json
from html.parser import HTMLParser
import os
from pathlib import Path
import tempfile


class Resources(HTMLParser):
    def __init__(self):
        super().__init__()
        self.paths = set()
        self.scripts = set()

    def handle_starttag(self, tag, attrs):
        if tag in ("link", "script"):
            path = dict(attrs).get("src" if tag == "script" else "href")
            if path:
                self.paths.add(path)
                if tag == "script":
                    self.scripts.add(path)


def replace(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as file:
        tmp = Path(file.name)
        try:
            file.write(data)
            file.flush()
            os.fchmod(file.fileno(), 0o644)
            os.fsync(file.fileno())
            os.replace(tmp, path)
        finally:
            tmp.unlink(missing_ok=True)


def install(source, destination):
    source = source.resolve(strict=True)
    destination = destination.resolve()
    if source == destination or source in destination.parents or destination in source.parents:
        raise ValueError("use separate build and serving directories")
    files = {}
    for item in source.rglob("*"):
        if item.is_symlink():
            raise ValueError("symlink in editor build")
        if not item.is_file():
            continue
        name = item.relative_to(source).as_posix()
        if name == "editor-sha256.json":
            continue
        if not name.startswith("assets/") and name not in ("index.html", "favicon.svg"):
            raise ValueError(f"unversioned editor resource {name}")
        files[name] = item.read_bytes()
    expected = json.loads((source / "editor-sha256.json").read_bytes())
    actual = {name: hashlib.sha256(data).hexdigest() for name, data in files.items()}
    if expected != actual:
        raise ValueError("editor files differ from the build inventory")
    index = files.pop("index.html")
    icon = files.pop("favicon.svg", None)
    assets = files
    if b'"/favicon.svg"' in index:
        if not icon:
            raise ValueError("missing editor favicon")
        name = f"assets/favicon-{hashlib.sha256(icon).hexdigest()}.svg"
        assets[name] = icon
        index = index.replace(b'"/favicon.svg"', f'"/{name}"'.encode())
    resources = Resources()
    resources.feed(index.decode())
    if not resources.scripts or not resources.paths <= {"/" + name for name in assets}:
        raise ValueError("missing or unversioned index resource")
    if any(not assets[path[1:]] for path in resources.scripts):
        raise ValueError("empty editor script")
    destination.mkdir(parents=True, exist_ok=True)
    with (destination.parent / f".{destination.name}.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        for name, data in assets.items():
            path = destination / name
            if path.resolve() != path or (path.exists() and path.read_bytes() != data):
                raise ValueError(f"immutable resource conflict at {name}")
        for name, data in assets.items():
            if not (destination / name).exists():
                replace(destination / name, data)
        replace(destination / "index.html", index)
    return hashlib.sha256(index).hexdigest()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", type=Path)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    print(install(args.build, args.directory))
