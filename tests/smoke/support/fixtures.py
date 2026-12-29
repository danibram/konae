import json
import os
from urllib.parse import urlsplit

from support import app, installation

APPS = ("startup_idle_alpha", "startup_idle_beta")
APP_HOST = "app.localhost"
HOST = "startup-idle-alpha.localhost"
SLEEPER = "startup-idle-beta.localhost"


def storage(root, endpoint):
    if not endpoint.startswith("http://127.0.0.1:"):
        raise ValueError("use with-rustfs.py")
    env = dict(os.environ, **installation.setting(root))
    env.update(KONAE_DOMAIN="localhost", KONAE_PUBLIC_ORIGIN="http://app.localhost",
               KONAE_STORAGE_SECRET="synthetic durable startup fixture key",
               KONAE_SETUP_KEY=app.SETUP_KEY, KONAE_STORAGE_LEASE_SECONDS="15",
               KONAE_STORAGE_S3_ENDPOINT=endpoint, RUST_MIN_STACK="16777216")
    for key in ("BUCKET", "ACCESS_KEY", "SECRET_KEY"):
        env["KONAE_STORAGE_S3_" + key] = os.environ["KONAE_TEST_S3_" + key]
    return env


def create_owner(port):
    _, headers = installation.request(port, "/_konae/owner/signup", {
        "email": app.OWNER_EMAIL, "password": app.OWNER_PASSWORD,
        "setupKey": app.SETUP_KEY}, {"Host": APP_HOST})
    owner = headers["Set-Cookie"].split(";")[0]
    assert app.call(port, APP_HOST, "session_inspect", {}, owner, owner=True)["can"]["publish"]
    return owner


def app_head_gets(events):
    found = []
    for event in events:
        path = urlsplit(event["path"]).path
        parts = path.strip("/").split("/")
        if event["method"] == "GET" and len(parts) >= 4 and parts[-4] == "apps" and parts[-3] in APPS and parts[-1] == "head":
            found.append({"app": parts[-3], "method": event["method"], "path": event["path"],
                          "status": event.get("status")})
    return found


def seed_two_apps(port, owner, *, css=False, private_beta=False, unused=0):
    seed_apps(port, owner, APPS, css=css, private_beta=private_beta, unused=unused)


def published(app_id, index, visibility="public"):
    payload = app.published_build(False)
    payload["visibility"] = payload["project"]["manifest"]["visibility"] = visibility
    payload["project"].update(id=app_id, name=f"Idle startup fixture {index + 1}", slug=app_id.replace("_", "-"))
    page = f"<!doctype html><main>{app_id}</main>"
    payload["project"]["files"]["index.html"] = payload["artifact"]["files"]["index.html"] = page
    return payload


def seed_apps(port, owner, apps, *, css=False, private_beta=False, unused=0, record_attempts=False, signup=None,
              create=True, extra_actions=None):
    for index, app_id in enumerate(apps):
        visibility = "private" if private_beta and index == 1 else "public"
        payload = published(app_id, index, visibility)
        if create:
            app.call(port, APP_HOST, "project_create", {
                "projectId": app_id, "name": payload["project"]["name"], "slug": payload["project"]["slug"],
                "manifest": {"version": 1, "visibility": visibility},
            }, owner, owner=True)
        if record_attempts:
            files = payload["project"]["files"]
            files["schema.sql"] = app.SCHEMA.replace(
                "idempotency_key TEXT PRIMARY KEY", "attempt INTEGER PRIMARY KEY, idempotency_key TEXT NOT NULL")
            document = json.loads(files["actions.json"])
            actions = document["actions"]
            actions["entries.add"]["statement"] = "INSERT INTO entries VALUES (NULL, ?1, ?2, ?3, ?4)"
            actions["entries.page"]["statement"] = (
                "SELECT idempotency_key, file_id, body, COUNT(*) AS attempts FROM entries "
                "WHERE owner_id=?1 AND idempotency_key>?2 GROUP BY idempotency_key ORDER BY idempotency_key LIMIT 50")
            files["actions.json"] = json.dumps(document)
        if extra_actions:
            document = json.loads(payload["project"]["files"]["actions.json"])
            document["actions"].update(extra_actions)
            payload["project"]["files"]["actions.json"] = json.dumps(document)
        payload["initialSignupPolicy"] = signup or app.OPEN_SIGNUP if visibility == "public" else {
            "mode": "allowlist", "allowlist": [app.ACCOUNTS[1]]}
        if index == 0:
            payload["artifact"]["files"].update({f"unused-{i}.css": f"/* {i} */" for i in range(unused)})
        if css:
            payload["artifact"]["files"]["site.css"] = f"/* {app_id} */"
        payload["initialModules"] = {"actions": {"on": True}, "auth": {"on": True},
                                     "files": {"on": True}}
        transfer = app.upload(port, APP_HOST, owner, json.dumps(payload).encode(), app_id)
        try:
            inspected = app.call(port, APP_HOST, "project_inspect", {"projectId": app_id},
                                       owner, owner=True)
            plan = app.call(port, APP_HOST, "release_plan", {
                "transferId": transfer, "observedSourcesRevision": inspected["sourcesRevision"],
            }, owner, owner=True)
            app.call(port, APP_HOST, "release_apply", {"planId": plan["planId"]}, owner, owner=True)
        finally:
            app.call(port, APP_HOST, "transfer_cancel", {"transferId": transfer}, owner, owner=True)
