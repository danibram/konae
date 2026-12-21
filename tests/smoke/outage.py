"""Throwaway: production-shaped S3 outage between an upgrade and a rollback."""
import json, os, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from support import app, assertions, fixtures, installation
from support.s3 import S3Gate

HOST = fixtures.HOST
SECONDS = 90


def bodies(port, session):
    return sorted(row["body"] for row in assertions.entries(port, session))


def main(old, during, report):
    acked, unsure = [], []
    out = {"during": Path(during).as_posix(), "phases": []}
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        env = fixtures.storage(Path(tmp), gate.endpoint)
        env.update(KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0")
        with installation.server(old, dict(env, KONAE_STORAGE_BOOTSTRAP="1")) as (port, _):
            owner = fixtures.create_owner(port)
            fixtures.seed_two_apps(port, owner)
            _, session = app.app_account(port, HOST, app.ACCOUNTS[0])
            private = app.upload_private(port, HOST, session, "test.txt", b"private")

            def write(port, key):
                try:
                    app.runtime_call(port, HOST, session, "entries.add", {"key": key, "body": key, "fileId": private})
                    acked.append(key)
                    return "saved"
                except Exception as error:
                    unsure.append(key)
                    return str(error)[:90] or type(error).__name__
            assert write(port, "old") == "saved"

        def check(port):
            found = bodies(port, session)
            assert len(found) == len(set(found)), found
            assert set(acked) <= set(found) <= set(acked + unsure), (found, acked, unsure)
            assert app.app_request(port, HOST, "/_konae/files/" + private, cookie=session)[0] == b"private"

        def sign_in(port):
            return app.app_login(port, HOST, app.ACCOUNTS[0])[1]

        try:
            for kind in ("slow", "refused"):
                with installation.server(during, env) as (port, proc):
                    session = sign_in(port)
                    check(port)
                    assert write(port, kind + "-before") == "saved"
                    phase = {"kind": kind, "calls": [], "health": []}
                    out["phases"].append(phase)
                    started = time.monotonic()
                    if kind == "slow":
                        gate.delay = 40
                    else:
                        gate.arm(lambda p: True, "unavailable", method=None)
                    n = 0
                    while time.monotonic() - started < SECONDS:
                        at = time.monotonic()
                        result = write(port, f"{kind}-{n}")
                        phase["calls"].append([round(at - started, 1), round(time.monotonic() - at, 1), result])
                        at = time.monotonic()
                        try:
                            assert installation.request(port, "/_konae/health")[0]["ok"]
                            state = "ok"
                        except Exception as error:
                            state = str(error)[:40]
                        phase["health"].append([round(time.monotonic() - at, 2), state])
                        n += 1
                        time.sleep(5)
                    gate.delay = 0
                    gate.open()
                    restored = time.monotonic()
                    phase["recoveredAfter"] = None
                    while time.monotonic() - restored < 60:
                        try:
                            session = sign_in(port)
                            check(port)
                            if write(port, f"{kind}-after-{round((time.monotonic() - restored) * 10)}") == "saved":
                                phase["recoveredAfter"] = round(time.monotonic() - restored, 1)
                                break
                        except AssertionError as error:
                            phase["lastError"] = str(error)[:200]
                            if "HTTP" not in str(error):
                                raise
                        except Exception as error:
                            phase["lastError"] = str(error)[:200]
                        time.sleep(1)
                    assert proc.poll() is None
                    assert phase["recoveredAfter"] is not None, phase
                    check(port)
                with installation.server(old, env) as (port, _):
                    session = sign_in(port)
                    check(port)
                    assert write(port, kind + "-rollback") == "saved"
            crash = installation.server(during, env)
            with crash as (port, proc):
                session = sign_in(port)
                assert write(port, "crash") == "saved"
                proc.kill()
                proc.wait()
            with installation.server(old, env) as (port, _):
                session = sign_in(port)
                check(port)
                assert write(port, "crash-rollback") == "saved"
            out["ok"] = True
        finally:
            out.update(saved=len(acked), unconfirmed=len(unsure))
            Path(report).write_text(json.dumps(out, indent=1))
            print(json.dumps(out))


main(*sys.argv[1:])
