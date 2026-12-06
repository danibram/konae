"""Verify an existing private file through the app and through both S3 keys."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from urllib.error import HTTPError

smoke = runpy.run_path(str(Path(__file__).with_name("app-recovery.py")))
binary = Path(sys.argv[1]).resolve(strict=True)
app = smoke["APP_ID"]
payload = b"private synthetic document"


def mc(*args, data=None, check=True):
    return subprocess.run(["mc", *args], input=data, capture_output=True, check=check)


with tempfile.TemporaryDirectory(prefix="konae-place-") as directory:
    env = smoke["cut"]["setting"](Path(directory))
    env.update(KONAE_SETUP_KEY=smoke["SETUP_KEY"], PATH=os.environ["PATH"], RUST_MIN_STACK=os.getenv("RUST_MIN_STACK", "16777216"))
    for key in ["ENDPOINT", "BUCKET", "ACCESS_KEY", "SECRET_KEY"]:
        env["KONAE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]
    with smoke["server"](binary, env) as (port, _):
        host, _ = smoke["publish"](port, smoke["owner_cookie"](port))
        _, cookie = smoke["app_account"](port, host, smoke["ACCOUNTS"][0])
        _, other = smoke["app_account"](port, host, smoke["ACCOUNTS"][1])
        file_id = smoke["upload_private"](port, host, cookie, "Informe.pdf", payload)
        entry = {"id": file_id, "folder": "patient/42/log/7", "name": "informe.pdf"}
        catalog = json.dumps({"version": 1, "deployments": {app: [entry]}}).encode()
        digest = hashlib.sha256(catalog).hexdigest()
        prefix = "lab/" + env["KONAE_S3_BUCKET"] + "/"
        mc("pipe", prefix + ".konae/files/layouts/" + digest + ".json", data=catalog)
        env["KONAE_S3_FILE_LAYOUT"] = digest
        subprocess.run([binary, "files-place", "stage", app], env=env, check=True)
    subprocess.run([binary, "files-place", "apply", app], env=env, check=True)
    with smoke["server"](binary, env) as (port, _):
        _, cookie = smoke["app_login"](port, host, smoke["ACCOUNTS"][0])
        _, other = smoke["app_login"](port, host, smoke["ACCOUNTS"][1])
        listed = smoke["runtime_call"](port, host, cookie, "files_list", {})
        assert any(row["id"] == file_id and row["folder"] == entry["folder"] for row in listed)
        subprocess.run([binary, "files-place", "retire", app], env=env, check=True)
        assert mc("stat", prefix + app + "/" + file_id, check=False).returncode != 0
        assert mc("cat", prefix + app + "/" + entry["folder"] + "/" + entry["name"]).stdout == payload
        route = "/_konae/files/" + file_id
        body, _ = smoke["app_request"](port, host, route, cookie=cookie)
        assert body == payload
        try:
            smoke["app_request"](port, host, route, cookie=other)
        except HTTPError as error:
            assert error.code in (403, 404), error.code
        else:
            raise AssertionError("Another app user could read the private file.")
