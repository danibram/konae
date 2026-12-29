"""Publish a synthetic app over HTTP and check its account, row and file rules."""
import argparse
import hashlib
import json
import os
import signal
import sqlite3
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from concurrent.futures import TimeoutError as FutureTimeout
from contextlib import closing, contextmanager
from functools import partial
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import unquote, urlsplit

from support import installation
from support.app import (
    ACCOUNTS,
    ACTIVE_ATTACHMENT,
    APP_ID,
    RELEASE_MARKER,
    SEED_ATTACHMENT,
    SETUP_KEY,
    add_entry,
    app_account,
    app_login,
    app_request,
    call,
    conditional_put,
    delete_lab_object,
    durability_settings,
    last_confirmed_pointer,
    owner_cookie,
    publish,
    published_build,
    read_entries,
    reserve_port,
    runtime_call,
    start_after_takeover,
    terminate,
    upload_private,
    upload_private_from_browser,
)
from support.installation import server
from support.s3 import S3Gate


def check_app_state(port, host, files, expected_keys):
    _, first_cookie = app_login(port, host, ACCOUNTS[0])
    _, second_cookie = app_login(port, host, ACCOUNTS[1])
    rows = runtime_call(port, host, first_cookie, "entries.mine", {})
    second_rows = runtime_call(port, host, second_cookie, "entries.mine", {})
    assert {row["idempotency_key"] for row in rows} == set(expected_keys), rows
    assert second_rows == [], second_rows
    for file_id, contents in files:
        own_file, _ = app_request(port, host, f"/_konae/files/{file_id}", cookie=first_cookie)
        assert own_file == contents
        try:
            app_request(port, host, f"/_konae/files/{file_id}", cookie=second_cookie)
        except HTTPError as error:
            assert error.code == 404, error.code
        else:
            raise AssertionError("A different app account read a private file.")
    page, _ = app_request(port, host, "/")
    assert RELEASE_MARKER.encode() in page, "The published app revision did not recover."
    return first_cookie, second_cookie


def verify_read_checks(gate, read, expected):
    start = len(gate.observe())
    assert read() == expected
    calls = [event["path"] for event in gate.observe()[start:] if event["method"] == "GET"]
    assert calls == [], calls


def assert_reason(log, expected, context):
    log.flush()
    log.seek(0)
    detail = log.read().decode(errors="replace")
    lower = detail.lower()
    assert any(word.lower() in lower for word in expected), (
        f"{context} refused traffic without an expected recovery reason. "
        f"Expected one of {expected}; log tail: {detail[-1200:]}"
    )


def assert_app_refuses(binary, env, root, host, expected_reason, *, wait_for_lease=False):
    deadline = time.monotonic() + 90
    while True:
        port = reserve_port()
        process_env = dict(env, KONAE_DATA_DIR=str(root), KONAE_KERNEL_PORT=str(port))
        with tempfile.TemporaryFile() as log:
            process = subprocess.Popen([str(binary)], env=process_env, stdout=log, stderr=log)
            try:
                for _ in range(150):
                    if process.poll() is not None:
                        log.seek(0)
                        detail = log.read().decode(errors="replace")
                        if wait_for_lease and "already has a writer" in detail:
                            assert time.monotonic() < deadline, detail
                            time.sleep(0.25)
                            break
                        assert_reason(log, expected_reason, "App recovery")
                        return
                    try:
                        app_request(port, host, "/")
                        raise AssertionError("An app with unavailable recovery state served HTTP 200.")
                    except HTTPError as error:
                        assert error.code >= 400, error.code
                        assert_reason(log, expected_reason, "App recovery")
                        return
                    except OSError:
                        time.sleep(0.1)
                else:
                    raise AssertionError("The Kernel did not refuse app traffic with unavailable recovery state.")
            finally:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=10)


@contextmanager
def restore_published_app(binary, env, root, host, rebuild_input):
    app = root / "apps" / APP_ID
    pending = app / ".konae" / "rebuild-pending.json"
    with start_after_takeover(binary, env, root) as (port, _):
        assert pending.is_file(), "Fresh recovery did not mark the published build as missing."
        assert not (app / "dist").exists() and not (app / "server").exists()
        try:
            app_request(port, host, "/")
        except HTTPError as error:
            assert error.code == 404, error.code
        else:
            raise AssertionError("The recovered app served a page before rebuilding.")

    def rebuild():
        result = subprocess.run([str(binary), "rebuild", "--app", APP_ID, "--input", str(rebuild_input)],
                                env=dict(env, KONAE_DATA_DIR=str(root)), capture_output=True,
                                text=True, timeout=30)
        if result.returncode == 0:
            assert json.loads(result.stdout)["rebuilt"] is True
            return True
        assert "Durable database already has a writer." in result.stderr, result.stderr
        return False

    installation.wait(rebuild, "The old writer lease did not expire before rebuilding.", 90)
    with start_after_takeover(binary, env, root, log_path=root.with_suffix(".log")) as (port, process):
        assert not pending.exists(), "Restart lost the rebuilt publication."
        yield port, process


def expect_fenced(root, label, operation):
    try:
        operation()
    except Exception as error:
        http_error = error if isinstance(error, HTTPError) else error.__cause__
        detail = error.read().decode(errors="replace") if isinstance(error, HTTPError) else str(error)
        if isinstance(http_error, HTTPError) and http_error.code == 503:
            payload = json.loads(detail.removeprefix("HTTP 503: "))
            if "incident" in payload:
                reference = payload["incident"]
                assert len(reference) == 12 and all(c in "0123456789abcdef" for c in reference)
                prefix = f"Konae availability incident {reference}: "
                lines = root.with_suffix(".log").read_text(errors="replace").splitlines()
                matches = [line.removeprefix(prefix) for line in lines if line.startswith(prefix)]
                assert len(matches) == 1, f"{label} had no unique private incident {reference}"
                detail = matches[0]
        detail = detail.lower()
        reasons = ("lease", "epoch", "fencing", "durable state")
        if isinstance(http_error, HTTPError) and http_error.code == 503:
            reasons += (f"app {APP_ID} cannot verify database {APP_ID}.",
                        f"app {APP_ID} has no confirmed available s3 database.",
                        "the result is unknown. check whether your changes were saved before trying again.")
        assert any(reason in detail for reason in reasons), (
            f"{label} failed without a fencing reason: {detail}"
        )
        return
    raise AssertionError(f"Expected fencing, but the operation succeeded: {label}.")


def check_protected_admission(port, host, owner):
    try:
        app_account(port, host, "blocked@example.test")
    except HTTPError as error:
        detail = error.read().decode(errors="replace")
        assert error.code == 409 and "publish the matching app cut" in detail, detail
    else:
        raise AssertionError("The protected app accepted a new account outside the app cut.")

    if owner is None:
        return
    scope = {"projectId": APP_ID}
    before = call(port, "localhost", "secrets_list", scope, owner, owner=True)
    try:
        call(port, "localhost", "secret_set", {
            **scope, "name": "blocked_secret", "value": "synthetic-secret-for-admission",
        }, owner, owner=True)
    except AssertionError as error:
        assert "publish the matching app cut" in str(error), error
    else:
        raise AssertionError("The owner changed a signing secret outside the app cut.")
    after = call(port, "localhost", "secrets_list", scope, owner, owner=True)
    assert before == after, after


def check_installation_copy(port, copy_root):
    def copy_has_confirmed_row():
        report, = installation.targets(port)
        if report["lastError"] == "the snapshot failed: The copy exceeded its staging pause.":
            # A scheduled cut can spend its pause budget while the fixture writes files.
            # The next cut must still include the confirmed row.
            return False
        assert not report["lastError"], report["lastError"]
        if report["inProgress"] or not report["lastCopyId"]:
            return False
        copy = copy_root / report["lastCopyId"]
        database = copy / "apps" / APP_ID / "data" / "database.sqlite"
        return database.is_file() and installation.number(
            database, "SELECT COUNT(*) FROM entries WHERE idempotency_key='confirmed-before-cut'",
        ) == 1

    installation.wait(copy_has_confirmed_row, "Installation copy did not include the confirmed app row")


def recovery_drill(binary, env, lab_root, source_root, host, file_id, published_revision,
                   function_writes, owner):
    if "KONAE_TEST_S3_ENDPOINT" not in env:
        raise AssertionError("The recovery drill needs tests/smoke/with-rustfs.py.")
    gate = S3Gate(env["KONAE_TEST_S3_ENDPOINT"]).start()
    write = partial(add_entry, function_writes=function_writes)
    read = partial(read_entries, function_reads=function_writes)
    durable = durability_settings(env, endpoint=gate.endpoint)
    lab_root.mkdir()
    rebuild_input = lab_root / "published-build.json"
    rebuild_input.write_text(json.dumps(published_build(function_writes)))
    initial = dict(durable, KONAE_DATA_DIR=str(source_root), KONAE_DURABILITY_BOOTSTRAP="1")
    files = [(file_id, SEED_ATTACHMENT)]
    with tempfile.TemporaryDirectory(prefix="konae-protected-copy-") as copy_root, server(
        binary, dict(initial, KONAE_COPY_DIR=copy_root, KONAE_COPY_INTERVAL_SECONDS="2"),
    ) as (port, first_process):
        check_protected_admission(port, host, owner if binary.name == "konae" else None)
        first_cookie, second_cookie = check_app_state(port, host, files, {"entry-once"})
        upload_start = len(gate.observe())
        active_file = upload_private_from_browser(
            port, host, first_cookie, second_cookie, "active.txt", ACTIVE_ATTACHMENT,
        )
        seed_digest = hashlib.sha256(SEED_ATTACHMENT).hexdigest()
        upload_events = gate.observe()[upload_start:]
        assert not any(
            urlsplit(event["path"]).path.endswith(f"/app-data/{seed_digest}")
            for event in upload_events
        ), "A new upload transferred a file already in the confirmed recovery point."
        if env.get("KONAE_S3_BUCKET"):
            local_files = source_root / "apps" / APP_ID / "data" / "files"
            assert not (local_files / f"{active_file}.blob").exists()
            assert not list(local_files.glob(f".{active_file}.blob.upload-*"))
        files.append((active_file, ACTIVE_ATTACHMENT))
        discarded = upload_private(port, host, first_cookie, "discarded.txt", b"discarded before recovery")
        deleted = runtime_call(port, host, first_cookie, "files_delete", {"fileId": discarded})
        assert deleted["deleted"] is True, deleted
        initial_event = len(gate.observe())
        confirmed_entry = {
            "key": "confirmed-before-cut", "fileId": active_file, "body": "confirmed before crash",
        }
        write(port, host, first_cookie, confirmed_entry)
        confirmed = ["entry-once", "confirmed-before-cut"]
        write_events = gate.observe()[initial_event:]
        pointer = last_confirmed_pointer(write_events)
        if function_writes:
            head = urlsplit(pointer).path
            assert any(
                event["method"] == "PUT" and urlsplit(event["path"]).path == head
                and "if-match" in {name.lower() for name in event["headers"]}
                and event.get("status", 0) in range(200, 300)
                for event in write_events
            ), "The Function did not confirm the write against the previous S3 head."
            replay_start = len(gate.observe())
            write(port, host, first_cookie, confirmed_entry, replay=True)
            replay_objects = [(event["method"], urlsplit(event["path"]).path)
                              for event in gate.observe()[replay_start:]]
            assert replay_objects.count(("GET", head)) <= 1, replay_objects
            assert not any("/segments/" in path for _, path in replay_objects), replay_objects
        check_installation_copy(port, Path(copy_root))
        expected_rows = runtime_call(port, host, first_cookie, "entries.mine", {})
        verify_read_checks(gate, lambda: read(port, host, first_cookie), expected_rows)

        before_start = len(gate.observe())
        gate.arm(pointer, "before", require_other_put=True)
        failure = []

        def blocked_action():
            try:
                write(port, host, first_cookie, {
                    "key": "not-confirmed-before-pointer", "fileId": file_id, "body": "must not publish",
                })
            except Exception as error:
                failure.append(error)
            else:
                failure.append(AssertionError("A write answered before the S3 pointer CAS."))

        thread = threading.Thread(target=blocked_action, daemon=True)
        thread.start()
        assert gate.reached.wait(30), "The next conditional pointer PUT did not reach the S3 gate."
        observed = gate.observe()[before_start:]
        assert any(event["method"] == "PUT" and event["path"] != pointer
                   and event.get("status", 0) in range(200, 300) for event in observed), observed
        database = source_root / "apps" / APP_ID / "data" / "database.sqlite"
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
            assert conn.execute("SELECT body FROM entries WHERE idempotency_key=?",
                                ("not-confirmed-before-pointer",)).fetchone() == ("must not publish",)
        with ThreadPoolExecutor(max_workers=1) as executor:
            pending = executor.submit(read, port, host, first_cookie)
            try:
                pending.result(timeout=0.25)
                raise AssertionError("A read exposed rows while their CAS was held.")
            except FutureTimeout:
                pass
            finally:
                terminate(first_process)
                gate.abort()
            try:
                pending.result(timeout=10)
            except OSError:
                pass
            else:
                raise AssertionError("The interrupted read returned rows.")
        thread.join(timeout=10)
        assert not thread.is_alive(), "The interrupted HTTP request did not finish."
        assert failure and not isinstance(failure[0], AssertionError), failure
        gate.open()

    if env.get("KONAE_S3_BUCKET"):
        for indexed_id, _ in files:
            delete_lab_object(env, f"{APP_ID}/{indexed_id}")
    recovered_root = lab_root / "recovered-before-pointer"
    with restore_published_app(binary, durable, recovered_root, host, rebuild_input) as (port, replacement):
        cookie, _ = check_app_state(port, host, files, set(confirmed))
        try:
            app_request(port, host, f"/_konae/files/{discarded}", cookie=cookie)
        except HTTPError as error:
            assert error.code == 404, error.code
        else:
            raise AssertionError("Recovery brought a deleted file back.")
        rows = read(port, host, cookie)
        assert "not-confirmed-before-pointer" not in {row["idempotency_key"] for row in rows}
        confirmed_file = next(row["file_id"] for row in rows
                              if row["idempotency_key"] == "confirmed-before-cut")
        assert confirmed_file == active_file, rows
        assert_app_refuses(binary, dict(env), source_root, host,
                           ("s3-enrolled", "durability configuration"))

        gate.arm(pointer, "after", require_other_put=True)
        lost_response = []

        def published_without_response():
            try:
                write(port, host, cookie, {
                    "key": "published-response-lost", "fileId": file_id, "body": "retry is idempotent",
                })
            except Exception as error:
                lost_response.append(error)
            else:
                lost_response.append(AssertionError("The test did not cut the HTTP response."))

        thread = threading.Thread(target=published_without_response, daemon=True)
        thread.start()
        assert gate.reached.wait(30), "RustFS did not confirm the conditional pointer PUT."
        terminate(replacement)
        gate.abort()
        thread.join(timeout=10)
        assert not thread.is_alive(), "The lost HTTP response did not finish."
        assert lost_response and not isinstance(lost_response[0], AssertionError), lost_response
        gate.open()
    final_root = lab_root / "recovered-after-pointer"
    final_start = len(gate.observe())
    with restore_published_app(binary, durable, final_root, host, rebuild_input) as (port, final_process):
        old_cookie, _ = check_app_state(port, host, files, set(confirmed) | {"published-response-lost"})
        write(port, host, old_cookie, {
            "key": "published-response-lost", "fileId": file_id, "body": "retry is idempotent",
        }, replay=True)
        rows = runtime_call(port, host, old_cookie, "entries.mine", {})
        assert sum(row["idempotency_key"] == "published-response-lost" for row in rows) == 1
        os.kill(final_process.pid, signal.SIGSTOP)
        try:
            takeover_root = lab_root / "paused-writer-takeover"
            with restore_published_app(binary, durable, takeover_root, host, rebuild_input) as (takeover_port, _takeover):
                takeover_cookie, _ = check_app_state(
                    takeover_port, host, files, set(confirmed) | {"published-response-lost"}
                )
                write(takeover_port, host, takeover_cookie, {
                    "key": "takeover-writer", "fileId": file_id, "body": "new lease owner",
                })
                os.kill(final_process.pid, signal.SIGCONT)
                time.sleep(0.3)
                assert final_process.poll() is None, "The resumed old writer exited before fencing checks."
                expect_fenced(final_root, "write by the old writer after takeover", lambda: write(port, host, old_cookie, {
                    "key": "stale-writer-write", "fileId": file_id, "body": "must be refused",
                }))
                expect_fenced(final_root, "read by the old writer after takeover", lambda: read(port, host, old_cookie))
                rows = runtime_call(takeover_port, host, takeover_cookie, "entries.mine", {})
                keys = {row["idempotency_key"] for row in rows}
                assert "stale-writer-write" not in keys, rows
                assert "takeover-writer" in keys, rows
                start = len(gate.observe())
                pointer_path = urlsplit(pointer).path
                # A fresh lease can skip a head GET. Each commit still needs a conditional PUT.
                gate.arm(lambda path: urlsplit(path).path == pointer_path, "unavailable", method="PUT")
                try:
                    expect_fenced(takeover_root, "commit by the new writer during an S3 outage", lambda: write(takeover_port, host, takeover_cookie, {
                        "key": "s3-failure-write", "fileId": file_id, "body": "must fail during outage",
                    }))
                finally:
                    gate.open()
                assert any(event.get("status") == 503 and conditional_put(event)
                           and urlsplit(event["path"]).path == pointer_path for event in gate.observe()[start:])
                expect_fenced(takeover_root, "read by the new writer after S3 recovered",
                              lambda: read(takeover_port, host, takeover_cookie))
                fetched = [event for event in gate.observe()[final_start:]
                           if event["method"] == "GET" and event.get("status", 0) in range(200, 300)]
        finally:
            if final_process.poll() is None:
                os.kill(final_process.pid, signal.SIGCONT)
                terminate(final_process)

    dependency_gets = [event for event in fetched
                       if urlsplit(event["path"]).path != urlsplit(pointer).path]
    assert dependency_gets, "Recovery did not fetch an immutable S3 dependency."
    missing_path = dependency_gets[-1]["path"]

    parsed = urlsplit(missing_path)
    prefix = "/" + env["KONAE_TEST_S3_BUCKET"] + "/"
    assert parsed.path.startswith(prefix), missing_path
    missing_key = unquote(parsed.path[len(prefix):])
    delete_lab_object(env, missing_key)
    missing_start = len(gate.observe())
    assert_app_refuses(binary, durable, lab_root / "missing-reference", host,
                       ("nosuchkey", "not found", "missing", "manifest", "segment", "snapshot",
                        "dependency", "checksum"), wait_for_lease=True)
    assert any(event["method"] == "GET" and event.get("status") == 404
               and urlsplit(event["path"]).path == parsed.path
               for event in gate.observe()[missing_start:]), "Recovery did not check the deleted dependency."

    unavailable = reserve_port()
    unavailable_env = durability_settings(env, endpoint=f"http://127.0.0.1:{unavailable}")
    assert_app_refuses(binary, unavailable_env, lab_root / "s3-unavailable", host,
                       ("connection refused", "failed to connect", "connect error", "timed out",
                        "dispatch failure", "request timeout", "service unavailable"))
    gate.close()
    print(json.dumps({
        "phase": "app-recovery", "confirmed": len(confirmed),
        "writePath": "function" if function_writes else "action",
        "publishedRevision": published_revision, "publishedMarker": RELEASE_MARKER,
        "publishedBuildRebuilt": True,
        "unconfirmedBeforePointerExcluded": True, "commitAfterPointerRecovered": True,
        "retryIdempotent": True, "privateFileBytesAndPermissionsRecovered": True,
        "confirmedRowInInstallationCopy": True, "outsideCutWritesRefused": True,
        "fileStore": "s3" if env.get("KONAE_S3_BUCKET") else "local",
        "staleDiskRefused": True, "pausedWriterReadFenced": True,
        "pausedWriterWriteFenced": True, "missingReferenceRefused": True,
        "readPath": "function" if function_writes else "action",
        "freshReadSkippedHeadGet": True, "pendingWalReadBlocked": True,
        "conditionalHeadPutRefused": True, "readerFencedAfterFailedCommit": True,
        "s3UnavailableRefused": True,
    }), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path,
                        help="Kernel binary to run for the app")
    parser.add_argument("--publisher", type=Path,
                        help="Konae binary used to publish the synthetic app")
    parser.add_argument("--recovery", action="store_true",
                        help="Run the app-level S3 crash and replacement drill")
    parser.add_argument("--s3-files", action="store_true",
                        help="Delete live S3 file objects after the crash and recover them from the cut")
    parser.add_argument("--functions-runner", type=Path,
                        help="Write through a Function with a local runner")
    parser.add_argument("--functions-preparer", type=Path,
                        help="Use a Wasm runner with this local component preparer")
    parser.add_argument("--starling-tools", type=Path,
                        help="Directory containing the Wasm preparation tools")
    args = parser.parse_args()
    if args.functions_preparer and not args.functions_runner:
        parser.error("--functions-preparer requires --functions-runner")
    with tempfile.TemporaryDirectory(prefix="konae-app-recovery-") as root:
        env = installation.setting(Path(root))
        env.update(KONAE_SETUP_KEY=SETUP_KEY, KONAE_COPY_INTERVAL_SECONDS="3600")
        env.update({key: value for key, value in os.environ.items()
                    if key.startswith(("KONAE_TEST_S3_", "MC_"))})
        if args.s3_files:
            if not args.recovery or "KONAE_TEST_S3_ENDPOINT" not in env:
                parser.error("--s3-files requires --recovery under with-rustfs.py")
            env.update({f"KONAE_S3_{key}": env[f"KONAE_TEST_S3_{key}"]
                        for key in ("BUCKET", "ENDPOINT", "ACCESS_KEY", "SECRET_KEY")})
            env["KONAE_S3_PATH_STYLE"] = "1"
        function_writes = args.functions_runner is not None
        write = partial(add_entry, function_writes=function_writes)
        if args.functions_runner:
            env.update(KONAE_FUNCTIONS_RUNNER=str(args.functions_runner.resolve(strict=True)),
                       KONAE_FUNCTIONS_RUNNER_KIND="wasm" if args.functions_preparer else "deno",
                       KONAE_FUNCTIONS_DEVELOPMENT="1", KONAE_FUNCTIONS_TIMEOUT_MS="10000")
        if args.functions_preparer:
            cache = Path(root) / "wasm-cache"
            cache.mkdir(mode=0o700)
            env["PATH"] = os.environ["PATH"]
            env["KONAE_FUNCTIONS_PREPARER"] = str(args.functions_preparer.resolve(strict=True))
            env["KONAE_FUNCTIONS_WASM_CACHE"] = str(cache)
        if args.starling_tools:
            env["KONAE_STARLING_TOOLS"] = str(args.starling_tools.resolve(strict=True))
        publisher = args.publisher or args.binary.with_name("konae")
        with server(publisher, env) as (port, _process):
            owner = owner_cookie(port)
            host, inspected = publish(port, owner, function_writes)
            _, first_cookie = app_account(port, host, ACCOUNTS[0])
            _, second_cookie = app_account(port, host, ACCOUNTS[1])
            file_id = upload_private(port, host, first_cookie, "private.txt", SEED_ATTACHMENT)
            write(port, host, first_cookie, {
                "key": "entry-once", "fileId": file_id, "body": "owned by Ana",
            })
            write(port, host, first_cookie, {
                "key": "entry-once", "fileId": file_id, "body": "owned by Ana",
            }, replay=True)
            first_rows = runtime_call(port, host, first_cookie, "entries.mine", {})
            second_rows = runtime_call(port, host, second_cookie, "entries.mine", {})
            assert len(first_rows) == 1 and first_rows[0]["file_id"] == file_id, first_rows
            assert second_rows == [], second_rows
            if function_writes:
                assert read_entries(port, host, first_cookie, function_reads=True) == first_rows
                assert read_entries(port, host, second_cookie, function_reads=True) == []
            body, _ = app_request(port, host, f"/_konae/files/{file_id}", cookie=first_cookie)
            assert body == SEED_ATTACHMENT
            try:
                app_request(port, host, f"/_konae/files/{file_id}", cookie=second_cookie)
            except HTTPError as error:
                assert error.code == 404, error.code
            else:
                raise AssertionError("A different app account read a private file.")
            page, _ = app_request(port, host, "/")
            assert RELEASE_MARKER.encode() in page
            print(json.dumps({
                "phase": "http-prevalidation", "appId": APP_ID,
                "writePath": "function" if function_writes else "action",
                "publishedRevision": inspected["revision"],
                "accounts": len(ACCOUNTS), "idempotentRows": len(first_rows),
                "secondAccountRows": len(second_rows), "privateReadDenied": True,
                "publishedCodeServed": True,
            }), flush=True)
        if args.recovery:
            recovery_drill(args.binary, env, Path(root) / "lab", Path(root), host, file_id,
                           inspected["revision"], function_writes, owner)


if __name__ == "__main__":
    main()
