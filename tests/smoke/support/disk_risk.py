from urllib.error import HTTPError

from support import app, fixtures

HOST = fixtures.SLEEPER
EMAIL = app.ACCOUNTS[1]
BLOCKED = "revoked@recovery.test"


def contents(name):
    return (name + "-private").encode() * 4096


def upload(port, cookie, name, *, pending=None):
    transfer = app.upload(port, HOST, cookie, contents(name))
    try:
        return app.runtime_call(port, HOST, cookie, "files_upload", {
            "transferId": transfer, "name": name + ".txt", "type": "text/plain", "visibility": "private",
        })["id"]
    finally:
        if pending is None:
            app.runtime_call(port, HOST, cookie, "transfer_cancel", {"transferId": transfer})
        else:
            pending.append(transfer)


def add(port, cookie, name, file_id):
    app.runtime_call(port, HOST, cookie, "entries.add", {"key": name, "body": name, "fileId": file_id})


def suspend(port, owner, user):
    app.call(port, fixtures.APP_HOST, "app_user_suspend", {
        "projectId": fixtures.APPS[0], "userId": user}, owner, owner=True)


def denied(port, email=BLOCKED, codes=(401, 403)):
    try:
        app.app_login(port, fixtures.HOST, email)
    except HTTPError as exc:
        assert exc.code in codes, exc.code
        return
    raise AssertionError("Unexpected account access")


def verify(port, user, expected, files=None, *, clinic=False):
    uid, cookie = app.app_login(port, HOST, EMAIL)
    assert user == uid
    if clinic:
        for index, name in enumerate(expected, 1):
            row, = app.call(port, HOST, "actions_invoke", {
                "name": "patients.get", "input": {"id": index}}, cookie)
            assert row["id"] == index and row["name"] == name
    else:
        rows = app.runtime_call(port, HOST, cookie, "entries.mine", {})
        assert rows == [{"idempotency_key": name, "body": name, "file_id": blob}
                        for name, blob in sorted(expected.items())], rows
    for name, blob in (files if files is not None else expected).items():
        url = "/_konae/files/" + blob
        assert app.app_request(port, HOST, url, cookie=cookie)[0] == contents(name)
        try:
            assert app.app_request(port, HOST, url)[0] != contents(name)
        except HTTPError as exc:
            assert exc.code in (401, 403, 404)
    return cookie
