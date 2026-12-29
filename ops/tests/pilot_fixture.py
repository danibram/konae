"""Prepare and check the synthetic installations used by the writer pilot."""
import base64
from collections import Counter
from contextlib import closing
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import sqlite3
import struct
import sys
from urllib.error import HTTPError
from urllib.request import Request, urlopen

smoke = Path(__file__).resolve().parents[2] / "tests/smoke"
sys.path.insert(0, str(smoke))
try:
    from support.rustfs import traffic_meter
    year = runpy.run_path(str(smoke / "recovery-year.py"))
finally:
    sys.path.pop(0)
installation = year["installation"]


DRAFT = "<main>Unpublished edit</main>"


def save_draft(port, cookie, html, revision):
    def rpc(name, args):
        return installation.rpc(port, name, args, cookie)

    document = dict(id="draft", slug="draft", name="Draft", manifest={"version": 1, "visibility": "public"},
                    files={"index.html": html}, directories=[], updatedAt=1)
    raw = json.dumps(document).encode()
    upload = rpc("transfer_begin", {"projectId": "draft", "size": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
    transfer = {"transferId": upload["transferId"]}
    assert len(raw) <= upload["chunkBytes"]
    rpc("transfer_write", dict(transfer, offset=0, data=base64.b64encode(raw).decode()))
    rpc("transfer_complete", transfer)
    rpc("project_sources_save", dict(transfer, projectId="draft", expectedRevision=revision))
    read = rpc("project_sources_read", {"projectId": "draft"})
    assert read["revision"] == revision + 1
    download = {"transferId": read["transfer"]["transferId"]}
    data = rpc("transfer_read", dict(download, offset=0))
    assert json.loads(base64.b64decode(data["data"]))["files"]["index.html"] == html
    rpc("transfer_cancel", download)
    rpc("transfer_cancel", transfer)
    return read["revision"]


def edit_restored_draft(binary, env, dest):
    with installation.server(binary, dict(env, KONAE_DATA_DIR=str(dest))) as (port, _):
        cookie, can = year["owner_session"](port, env)
        assert can["write"]
        inspected = installation.rpc(port, "project_inspect", {"projectId": "draft"}, cookie)
        assert inspected["deployment"] is None and inspected["sourcesRevision"] == 1
        return save_draft(port, cookie, "<main>Edited after restore</main>", 1)


def small_profile(binary, live, env):
    year["fixture"](live)
    model = year["Model"]()
    if binary.name == "konae":
        app = live / "apps/probe"
        for name in ["public-a", "public-b"]:
            copy = live / "apps" / name
            shutil.copytree(app, copy)
            config = json.loads((copy / "konae.json").read_bytes())
            config.update(id=name, slug=name, modules={})
            (copy / "konae.json").write_text(json.dumps(config))
            (copy / "app/actions.json").unlink()
        with installation.server(binary.with_name("kernel"), env):
            pass
    with installation.server(binary, env) as (port, _):
        if binary.name == "konae":
            cookie, can = year["owner_session"](port, env, signup=True)
            assert can["write"]
            installation.rpc(port, "project_create", {"projectId": "draft", "name": "Draft"}, cookie)
            assert installation.rpc(port, "project_inspect", {"projectId": "draft"}, cookie)["deployment"] is None
            save_draft(port, cookie, DRAFT, 0)
            model.published.update(["probe", "public-a", "public-b"])
            model.projects.update(model.published | {"draft"})
            year["check_projects"](port, cookie, model)
        for email in year["MEMBERS"][:2]:
            model.users[email], cookie = year["account"](port, email, "signup")
            year["check_rows"](port, cookie, email, model)
    year["import_version"](binary.with_name("kernel"), env, live, model, 1)
    return model


def session(port, app, role):
    host = app["hostname"]
    _, headers = installation.request(port, "/_konae/auth/login", {
        "email": role + "@copy.test", "password": "copy-restore-password-2026"},
        {"Host": host, "Sec-Fetch-Site": "same-origin"})
    return {"Host": host, "Cookie": headers["Set-Cookie"].split(";")[0]}


def invoke(port, headers, action, inputs):
    call = {"name": "actions_invoke", "arguments": {"name": action, "input": inputs}}
    envelope = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": call}
    result = installation.request(port, "/_konae/mcp", envelope, headers)[0]["result"]
    assert not result["isError"], result["content"]
    return result["structuredContent"]["result"]


def six_access(binary, env, root, profile):
    apps = json.loads((profile / "apps.json").read_bytes())
    files = json.loads((profile / "expected.json").read_bytes())
    assert len(apps) == 6 and len(files) == 255
    with installation.server(binary, dict(env, KONAE_DATA_DIR=str(root))) as (port, _):
        _, headers = installation.request(port, "/_konae/owner/login", {
            "email": "owner@copy.test", "password": "copy-restore-password-2026"})
        owner = headers["Set-Cookie"].split(";")[0]
        assert installation.rpc(port, "session_inspect", {}, owner)["can"]["read"]
        for i, app in enumerate(apps):
            project = installation.rpc(port, "project_inspect", {"projectId": app["projectId"]}, owner)
            assert project["deployment"]["hostname"] == app["hostname"]
            file = next(f for f in reversed(files) if f["app"] == app["id"])
            url = f"http://127.0.0.1:{port}/_konae/files/{file['id']}"
            user = session(port, app, "writer")
            assert invoke(port, user, "notes.list", {}) == [{"id": 1, "title": f"Synthetic {i}"}]
            with urlopen(Request(url, headers=user), timeout=20) as response:
                assert hashlib.sha256(response.read()).hexdigest() == file["sha256"]
            other = session(port, app, "reader")
            assert invoke(port, other, "notes.list", {}) == []
            try:
                with urlopen(Request(url, headers=other), timeout=20):
                    raise AssertionError("Second user read a private file")
            except HTTPError as error:
                assert error.code == 404


def sqlite_hash(path):
    def field(value):
        if value is None:
            return b"n"
        if isinstance(value, int):
            return b"i" + struct.pack(">q", value)
        if isinstance(value, float):
            return b"f" + struct.pack(">d", value)
        if isinstance(value, str):
            return b"t" + value.encode()
        return b"b" + value

    def row_hash(row):
        h = hashlib.sha256()
        for value in map(field, row):
            h.update(struct.pack(">Q", len(value)))
            h.update(value)
        return h.digest()

    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("BEGIN")
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        schema = db.execute("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name").fetchall()
        tables = {}
        for kind, name, _, _ in schema:
            if kind == "table":
                quoted = '"' + name.replace('"', '""') + '"'
                rows = sorted(map(row_hash, db.execute("SELECT * FROM " + quoted)))
                tables[name] = len(rows), hashlib.sha256(b"".join(rows)).digest()
        return schema, db.execute("PRAGMA user_version").fetchone(), tables


def exclusion(rel, root):
    root_files = {
        "kernel.lock": "installation lock", "mail-key": "operator custody", "files-store.json": "live backend",
        "transfers": "transfer scratch", ".copy-health": "copy health", ".copy-state.json": "copy cache",
        ".copy-staging": "staging", ".copy-objects": "copy cache", ".copy-operations": "completed operation scratch", "google.sqlite": "OAuth flows",
    }
    if rel.parts[0] in root_files:
        return root_files[rel.parts[0]]
    if rel.name.endswith((".sqlite-wal", ".sqlite-shm", ".sqlite-journal")):
        database = rel.with_name(rel.name.rsplit("-", 1)[0])
        if (root / database).is_file():
            return "SQLite journal or shared memory"


def inventory(root, source=False, omitted=None):
    files = {}
    # A read-only SQLite connection can create a WAL companion after enumeration.
    for p in sorted(root.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(root)
        reason = exclusion(rel, root) if source else None
        if reason:
            if omitted is not None:
                omitted[reason] += 1
            continue
        if p.suffix == ".sqlite":
            files[rel] = sqlite_hash(p)
        else:
            with p.open("rb") as f:
                files[rel] = hashlib.file_digest(f, "sha256").digest()
    return files


def historical_indexes(root):
    return {p.relative_to(root): json.dumps(json.loads(p.read_bytes()), sort_keys=True, allow_nan=False)
            for p in root.glob("apps/*/data/files/index.json")}


def check_six_files(live, profile, oracle):
    assets = json.loads((profile / "expected.json").read_bytes())
    expected = {(a["app"], a["id"]): a for a in assets}
    assert len(expected) == len(assets) == 255
    assert len({app for app, _ in expected}) == 6
    indexed = set()
    blobs = {}
    for index in live.glob("apps/*/data/files/index.json"):
        app = index.parents[2].name
        for item in json.loads(index.read_bytes()):
            key = app, item["id"]
            record = expected[key]
            blob = index.parent / (item["id"] + ".blob")
            assert key not in indexed and item["visibility"] == "private" and item["ownerId"]
            assert blob.stat().st_size == item["size"] == record["size"]
            indexed.add(key)
            blobs[blob.relative_to(live)] = bytes.fromhex(record["sha256"])
    assert indexed == expected.keys()
    assert {p: digest for p, digest in oracle.items() if p.suffix == ".blob"} == blobs
    return dict(privateFiles=len(assets), privateBytes=sum(a["size"] for a in assets))


def compare_image(oracle, image, indexes):
    observed = inventory(image)
    expected = dict(oracle)
    reencoded = 0
    if indexes:
        # af1a897 serialized its kept entries again, including whitespace and object key order.
        if historical_indexes(image) != indexes:
            raise AssertionError("Historical file index entries differ from the source")
        for path in indexes:
            if expected[path] != observed[path]:
                reencoded += 1
                expected[path] = observed[path]
    result = compare(expected, observed)
    result["reencodedIndexes"] = reencoded
    return result


def compare(expected, actual):
    missing = expected.keys() - actual.keys()
    extra = actual.keys() - expected.keys()
    different = [p for p in expected.keys() & actual.keys() if expected[p] != actual[p]]
    if missing or extra or different:
        raise AssertionError(f"Cut mismatch: missing {sorted(missing)}, extra {sorted(extra)}, changed {different}")
    tables = [v[2] for p, v in actual.items() if p.suffix == ".sqlite"]
    return dict(paths=len(actual), sqlite=len(tables), tables=sum(map(len, tables)),
                rows=sum(n for t in tables for n, _ in t.values()))


def check_access(binary, clean, dest, profile, model):
    if model is None:
        six_access(binary, clean, dest, profile)
        return {"apps": 6, "ownerCatalogChecks": 6, "rowPermissionChecks": 12,
                "fileReadsAllowed": 6, "fileReadsDenied": 6}
    counts = Counter()
    year["verify"](binary, clean, dest, model, set(), counts)
    if binary.name == "konae":
        draft = dest / "apps/draft"
        assert (draft / "app/index.html").read_text() == DRAFT
        assert not (draft / "dist").exists() and not list(draft.glob("data/*.sqlite"))
    else:
        assert not any((dest / p).exists() for p in ("owners.sqlite", "mcp.sqlite"))
    return dict(counts)
