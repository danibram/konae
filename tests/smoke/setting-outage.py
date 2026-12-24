"""Refuse settings changes, or interrupt S3 while they publish, and check that the app keeps serving without a restart."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import sys
import tempfile
import time
from urllib.error import HTTPError

from support import app, fixtures, installation
from support.s3 import S3Gate

ALPHA, BETA = fixtures.APPS


def main(binary, label):
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp), gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0",
                   KONAE_STORAGE_REVALIDATE_SECONDS="1")
        with installation.server(binary, env) as (port, server):
            owner = fixtures.create_owner(port)
            fixtures.seed_two_apps(port, owner, private_beta=True)
            _, session = app.app_account(port, fixtures.SLEEPER, app.ACCOUNTS[1])

            def tool(name, /, **arguments):
                named = {"projectId": BETA, **arguments}
                return app.call(port, fixtures.APP_HOST, name,
                                {key: value for key, value in named.items() if value is not None}, owner, owner=True)

            def host():
                return tool("project_inspect")["deployment"]["hostname"] if label == "hostname" else fixtures.SLEEPER

            def serves():
                try:
                    app.runtime_call(port, host(), session, "entries.mine", {})
                    return "<main>" in page()
                except (HTTPError, AssertionError, OSError):
                    return False

            def sibling():
                return app.app_request(port, fixtures.HOST, "/")[0] != b""

            def path_serves(name):
                try:
                    app.app_request(port, "localhost", f"/p/{name}/")
                    return True
                except HTTPError as error:
                    return error.code != 404

            def release(marker):
                build = app.published_build(False)
                page = f"<!doctype html><main>{marker}</main>"
                build["project"].update(id=BETA, slug=BETA.replace("_", "-"),
                                        manifest={"version": 1, "visibility": "private"})
                build["project"]["files"]["index.html"] = build["artifact"]["files"]["index.html"] = page
                build["visibility"] = "private"
                transfer = app.upload(port, fixtures.APP_HOST, owner, json.dumps(build).encode(), BETA)
                try:
                    observed = tool("project_inspect")
                    plan = tool("release_plan", projectId=None, transferId=transfer, observedSourcesRevision=observed["sourcesRevision"])
                    return tool("release_apply", projectId=None, planId=plan["planId"])
                finally:
                    tool("transfer_cancel", projectId=None, transferId=transfer)

            def module_on(name):
                modules = tool("modules_read")["modules"]
                found = modules[name] if isinstance(modules, dict) else next(m for m in modules if m.get("module", m.get("name")) == name)
                return found.get("state", found)["on"]

            def replaced_folders():
                return set(Path(tmp).glob(f".s3-app-quarantine/{BETA}-*/konae.json"))

            def page():
                return app.app_request(port, host(), "/", cookie=session)[0].decode()

            if label == "refused":
                app.call(port, fixtures.APP_HOST, "path_set", {"projectId": ALPHA, "enabled": True, "name": "taken",
                         "acceptSharedOrigin": True}, owner, owner=True)
                refusals = [("path_set", dict(enabled=True, name="taken", acceptSharedOrigin=True)),
                            ("path_set", dict(enabled=True, name="unaccepted")),
                            ("path_set", dict(enabled=True, name="Not A Name", acceptSharedOrigin=True)),
                            ("domain_set", dict(hostname="notes.localhost")),
                            ("hostname_set", dict(name=ALPHA.replace("_", "-")))]
                for name, arguments in refusals:
                    try:
                        tool(name, **arguments)
                    except AssertionError as error:
                        assert "503" not in str(error), error
                    else:
                        raise AssertionError(f"{name} accepted {arguments}")
                    assert serves(), f"{name} {arguments} closed the app"
                time.sleep(8)
                assert serves() and sibling()
                tool("path_set", enabled=True, name="fresh", acceptSharedOrigin=True)
                assert path_serves("fresh") and serves()
                print("refused changes left the app open", flush=True)
                return

            def toggled(number):
                return number in (1, 2, 4)

            changes = {
                "path": (lambda n: tool("path_set", enabled=True, name=f"name-{n}", acceptSharedOrigin=True),
                         lambda n: tool("path_read")["name"] == f"name-{n}",
                         lambda n: path_serves(f"name-{n}")),
                "maintenance": (lambda n: tool("maintenance_set", on=toggled(n)),
                                lambda n: tool("maintenance_read")["maintenance"] == toggled(n), None),
                "module": (lambda n: tool("module_set", module="seo", on=toggled(n)),
                           lambda n: module_on("seo") == toggled(n), None),
                "hostname": (lambda n: tool("hostname_set", name=f"moved-{n}"),
                             lambda n: host() == f"moved-{n}.localhost", None),
                "contact": (lambda n: tool("contact_email_set", email=f"owner-{n}@recovery.test"),
                            lambda n: tool("project_inspect")["deployment"]["contactEmail"] == f"owner-{n}@recovery.test",
                            None),
                "release": (lambda n: release(f"release {n}"), lambda n: f"release {n}" in page(), None),
            }
            change, applied, visible = changes[label]
            start = len(gate.observe())
            change(0)
            head = f"/apps/{BETA}/data/head"
            assert any(head in event["path"] and event["method"] == "PUT" for event in gate.observe()[start:])
            assert applied(0)
            for number, outage in enumerate(("rejected", "rejected", "lost reply", "unknown result"), 1):
                folders = replaced_folders()
                gate.arm(lambda path: head in path, "unavailable" if outage == "rejected" else "after")
                with ThreadPoolExecutor(1) as pool:
                    pending = pool.submit(change, number)
                    if outage != "rejected":
                        assert gate.reached.wait(30)
                        gate.abort()
                    if outage == "unknown result":
                        gate.method = None
                    elif outage == "lost reply":
                        time.sleep(2)
                        gate.open()
                    try:
                        pending.result()
                        accepted = True
                    except (AssertionError, OSError):
                        accepted = False
                gate.open()
                begun = time.monotonic()
                assert sibling()

                def resumed():
                    try:
                        applied(number)
                        return label == "maintenance" and tool("maintenance_read")["maintenance"] or serves()
                    except (AssertionError, OSError):
                        return False
                installation.wait(resumed, f"{label} needs a restart", 45)
                seconds = round(time.monotonic() - begun, 1)
                now = applied(number)
                assert now or not accepted, f"{label} was acknowledged and then lost"
                if visible:
                    assert visible(number) == now, f"{label} is served differently from its record"
                if not now:
                    assert replaced_folders() == folders, "the unchanged app was reinstalled"
                print(label, outage, "accepted" if accepted else "refused",
                      "applied" if now else "previous kept", "resumed in", seconds, "seconds", flush=True)
                if number > 1:
                    change(number)
                    assert applied(number)
                assert server.poll() is None
            if label == "maintenance":
                tool("maintenance_set", on=False)
            assert serves()


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(), sys.argv[2])
