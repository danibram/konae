"""Activate a trusted Vite build in a stable KONAE_EDITOR_DIR. Reinstall an old build to revert."""
import argparse
import fcntl
import hashlib
from html.parser import HTMLParser
import os
from pathlib import Path
import tempfile


class Resources(HTMLParser):
    def __init__(self):
        super().__init__()
        self.paths = set()

    def handle_starttag(self, tag, attrs):
        if tag in ("link", "script"):
            path = dict(attrs).get("src" if tag == "script" else "href")
            if path:
                self.paths.add(path)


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
    assets = {}
    for item in source.rglob("*"):
        if item.is_symlink():
            raise ValueError("symlink in editor build")
        if item.is_file():
            name = item.relative_to(source).as_posix()
            if name.startswith("assets/"):
                assets[name] = item.read_bytes()
            elif name not in ("index.html", "favicon.svg"):
                raise ValueError(f"unversioned editor resource {name}")
    index = (source / "index.html").read_bytes()
    if b'"/favicon.svg"' in index:
        icon = (source / "favicon.svg").read_bytes()
        name = f"assets/favicon-{hashlib.sha256(icon).hexdigest()}.svg"
        assets[name] = icon
        index = index.replace(b'"/favicon.svg"', f'"/{name}"'.encode())
    resources = Resources()
    resources.feed(index.decode())
    if not resources.paths or not resources.paths <= {"/" + name for name in assets}:
        raise ValueError("missing or unversioned index resource")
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
