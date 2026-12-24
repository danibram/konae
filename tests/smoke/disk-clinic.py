"""Optional local UI drill with a prebuilt clinic, a Functions runner and preparer, and synthetic data."""
import base64
import json
import os
from pathlib import Path
from urllib.error import HTTPError
import subprocess
import sys
import tempfile

from support import app, fixtures, installation
from support.s3 import S3Gate


def publish(port, owner, folder):
    project, host = fixtures.APPS[1], fixtures.APP_HOST
    meta = {"projectId": project, "name": "Clinic drill", "slug": project.replace("_", "-"),
            "manifest": {"version": 1, "visibility": "private", "routing": "spa"}}
    app.call(port, host, "project_create", meta, owner, owner=True)
    files = {path: (folder / "app" / path).read_text() for path in [
        "index.html", "actions.json", "schema.sql", "functions.json", "functions/clinic.ts", "functions/data.ts"]}
    dist = {p.relative_to(folder / "dist").as_posix(): base64.b64encode(p.read_bytes()).decode()
            for p in (folder / "dist").rglob("*") if p.is_file() and not p.is_symlink()}
    manifest = json.loads((folder / "server/manifest.json").read_text())
    server = {k: manifest[k] for k in ("version", "abi", "manifest")}
    server["bundles"] = {"clinic": (folder / "server/clinic.mjs").read_text()}
    build = {
        "project": {"id": project, "name": meta["name"], "slug": meta["slug"], "manifest": meta["manifest"], "files": files},
        "visibility": "private", "artifact": {"version": 1, "entrypoint": "index.html", "files": dist,
                                             "encodings": {p: "base64" for p in dist}},
        "serverArtifact": server,
        "initialSignupPolicy": {"mode": "allowlist", "allowlist": [app.ACCOUNTS[1]]},
        "initialModules": {m: {"on": True} for m in ("actions", "functions", "auth", "files")},
    }
    transfer = app.upload(port, host, owner, json.dumps(build).encode(), project)
    seen = app.call(port, host, "project_inspect", {"projectId": project}, owner, owner=True)
    plan = app.call(port, host, "release_plan", {
        "transferId": transfer, "observedSourcesRevision": seen["sourcesRevision"]}, owner, owner=True)
    app.call(port, host, "release_apply", {"planId": plan["planId"]}, owner, owner=True)
    app.call(port, host, "project_inspect", {"projectId": project}, owner, owner=True)
    app.call(port, host, "transfer_cancel", {"transferId": transfer}, owner, owner=True)


def check(port):
    host = fixtures.SLEEPER
    _, cookie = app.app_login(port, host, app.ACCOUNTS[1])
    try:
        raw = app.app_request(port, host, "/api/clinic/directory/start?limit=20", cookie=cookie)[0]
    except HTTPError as error:
        raise AssertionError(error.read().decode()[:900]) from error
    assert json.loads(raw)["patients"]
    subprocess.run(["node", str(Path(__file__).with_suffix(".cjs")), f"http://{host}:{port}"],
                   input=json.dumps([app.ACCOUNTS[1], app.PASSWORD]), text=True, check=True, timeout=45)


def run(binary, folder, runner, preparer):
    with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        authority = Path(work) / "authority"
        authority.mkdir()
        cache = Path(work) / "wasm-cache"
        cache.mkdir(mode=0o700)
        env = fixtures.storage(Path(work) / "volume", gate.endpoint)
        env["KONAE_STORAGE_AUTHORITY_DIR"] = str(authority)
        env.update(KONAE_STORAGE_MODE="disk-async", KONAE_FUNCTIONS_RUNNER=str(runner),
                   KONAE_FUNCTIONS_PREPARER=str(preparer), KONAE_FUNCTIONS_WASM_CACHE=str(cache),
                   KONAE_FUNCTIONS_DEVELOPMENT="1",
                   KONAE_FUNCTIONS_TIMEOUT_MS="15000")
        gate.arm(lambda p: True, "unavailable", method=None)
        subprocess.run([binary, "storage-migrate", "init"], env=env, check=True)
        with installation.server(binary, env) as (port, proc):
            publish(port, fixtures.create_owner(port), folder)
            _, cookie = app.app_account(port, fixtures.SLEEPER, app.ACCOUNTS[1])
            actions = json.loads((folder / "app/actions.json").read_text())["actions"]
            fields = {b["key"]: "test" for b in actions["patients.create"]["bindings"] if b["source"] == "input"}
            fields.update(name="SyntheticClinic", defaultContact="1", birthdate="1980-01-01", birthdateYear="1980")
            for name, params in [("profiles.join", {"display": "TEST"}), ("patients.create", fields)]:
                app.call(port, fixtures.SLEEPER, "actions_invoke", {"name": name, "input": params}, cookie)
            check(port)
            proc.kill()
            proc.wait()
        with installation.server(binary, env) as (port, _):
            check(port)
            assert any(e.get("status") == 503 for e in gate.observe())
        gate.open()


if __name__ == "__main__":
    run(*[Path(p).resolve() for p in sys.argv[1:]])
