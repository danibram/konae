"""Stop an isolated Linux VM at the requested write boundary."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import http.client
import os
import runpy
import signal
from pathlib import Path
import socket
import subprocess
import tempfile
import time

from support import app, fixtures, installation
from support.disk_risk import BLOCKED, EMAIL, HOST, add, denied, suspend, upload, verify


@contextmanager
def machine(args, disk, step, mode=None, mirror=None, controller=None):
    with socket.socket() as sock, tempfile.TemporaryFile() as log:
        sock.bind(("127.0.0.1", 0))
        sock.listen()
        port = sock.getsockname()[1]
        mode = mode or ("new" if step == 0 else "resume")
        command = [args.boot, args.kernel, args.initramfs, disk, mode, str(sock.fileno())]
        if mirror:
            command.append(mirror)
        def launch(*descriptors):
            return subprocess.Popen(command, stdin=subprocess.PIPE, stdout=log, stderr=log,
                                    pass_fds=(sock.fileno(), *descriptors))

        proc = controller.start(disk, launch) if controller else launch()

        def ready():
            if proc.poll() is not None:
                raise RuntimeError("VM stopped")
            try:
                return installation.request(port, "/_konae/health")[0]["ok"]
            except (OSError, http.client.HTTPException):
                return False

        def stop():
            if proc.poll() is None:
                proc.stdin.write(b"stop")
                proc.stdin.flush()
                try:
                    proc.wait(10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise

        try:
            installation.wait(ready, "VM startup failed")
            if mode in ("before", "after"):
                def paused():
                    return f"KONAE_POWER_CUT {mode} commit".encode() in os.pread(log.fileno(), 1024 * 1024, 0)
                yield port, paused
            else:
                yield port
            acknowledged = time.monotonic()
            stop()
            assert proc.returncode == 0
            log.seek(0)
            console = log.read().decode(errors="replace")
            assert "panicked" not in console
            assert not step or "recovery complete" in console.lower(), console[-1400:]
            if mode == "mirror":
                assert "[UU]" in console
            if mode == "survivor":
                assert "[_U]" in console
            print(mode, step, "stop completed in", round(1000 * (time.monotonic() - acknowledged)),
                  "ms", "journal replay verified" if step else "fresh disk", flush=True)
        except Exception:
            stop()
            log.seek(0)
            print(log.read().decode(errors="replace")[-2000:])
            raise


class Attachment:
    """Model the provider outside the guest with one host and one approved image."""

    def __init__(self, path, disk):
        self.path = path
        self.proc = None
        with path.open("x") as record:
            record.write(self.identity(disk))

    @staticmethod
    def identity(disk):
        st = disk.stat()
        return f"{st.st_dev}/{st.st_ino}"

    def start(self, disk, launch):
        with self.path.open("r+") as grant:
            fcntl.flock(grant, fcntl.LOCK_EX | fcntl.LOCK_NB)
            if grant.read() != self.identity(disk):
                raise PermissionError("Unapproved disk")
            self.proc = launch(grant.fileno())
            return self.proc


def handoff(args, work):
    disk, clone = work / "live.raw", work / "clone.raw"
    with disk.open("xb") as file:
        file.truncate(512 * 1024 * 1024)
    controller = Attachment(work / "provider", disk)
    with machine(args, disk, 0, controller=controller) as port:
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner, private_beta=True)
        uid, cookie = app.app_account(port, HOST, EMAIL)
        saved = {"first": upload(port, cookie, "first")}
        add(port, cookie, "first", saved["first"])
    subprocess.run(["cp", "-c", disk, clone], check=True)
    try:
        with machine(args, clone, 1, controller=controller):
            raise AssertionError("clone accepted")
    except PermissionError as error:
        assert str(error) == "Unapproved disk"
    print("unapproved clone rejected even while original was stopped")
    with machine(args, disk, 1, controller=controller) as port:
        cookie = verify(port, uid, saved)
        proc = controller.proc
        proc.send_signal(signal.SIGSTOP)
        try:
            assert os.WIFSTOPPED(os.waitpid(proc.pid, os.WUNTRACED)[1])
            try:
                with machine(args, disk, 2, controller=controller):
                    raise AssertionError("second attachment accepted")
            except BlockingIOError:
                print("second attachment rejected while first VM controller unresponsive")
        finally:
            proc.send_signal(signal.SIGCONT)
        saved["after"] = upload(port, cookie, "after")
        add(port, cookie, "after", saved["after"])
    with machine(args, disk, 2, controller=controller) as port:
        cookie = verify(port, uid, saved)
        saved["replacement"] = upload(port, cookie, "replacement")
        add(port, cookie, "replacement", saved["replacement"])
        verify(port, uid, saved)
        print("replacement read both prior writes and added its own on the approved volume")


def load_cut(args, disk):
    with disk.open("xb") as file:
        file.truncate(512 * 1024 * 1024)
    with machine(args, disk, 0) as port:
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner, private_beta=True)
        uid, cookie = app.app_account(port, HOST, EMAIL)
        blob = upload(port, cookie, "shared")
    expected = {}
    files = {"shared": blob}
    timings = []
    for step, phase in enumerate(("before", "after")):
        target = f"power-cut-{phase}"
        batch = [f"{phase}-{i:02}" for i in range(16)]
        with ThreadPoolExecutor(max_workers=8) as clients:
            with machine(args, disk, 1 + step*2, phase) as (port, paused):
                cookie = verify(port, uid, expected, files)
                files[target] = upload(port, cookie, target)
                proposed = {**dict.fromkeys(batch, blob), target: files[target]}

                def send(name):
                    start = time.monotonic()
                    add(port, cookie, name, proposed[name])
                    return (time.monotonic() - start) * 1000

                completed = list(clients.map(send, batch[:10]))
                timings.extend(completed)
                expected.update(dict.fromkeys(batch[:10], blob))
                pending = {target: clients.submit(send, target)}
                installation.wait(paused, "no commit boundary reached, build with kernel/testing", 15)
                for name in batch[10:]:
                    pending[name] = clients.submit(send, name)
                installation.wait(lambda: all(f.running() for f in pending.values()),
                                  "clients did not overlap the interrupted transaction", 4)
                time.sleep(.025)
                assert not pending[target].done()
        for name, result in pending.items():
            try:
                timings.append(result.result())
                expected[name] = proposed[name]
            except (OSError, http.client.HTTPException):
                pass
        with machine(args, disk, 2 + step*2) as port:
            actual, cookie = app.app_login(port, HOST, EMAIL)
            assert actual == uid
            rows = app.runtime_call(port, HOST, cookie, "entries.mine", {})
            seen = {row["idempotency_key"]: row["file_id"] for row in rows}
            assert len(seen) == len(rows) and expected.items() <= seen.items()
            assert seen.keys() <= expected.keys() | pending.keys()
            accepted = {**expected, **proposed}
            assert all(row["body"] == row["idempotency_key"] and row["file_id"] == accepted[row["idempotency_key"]]
                       for row in rows)
            assert (target in seen) == (phase == "after")
            print(phase, "commit: acknowledged", len(expected), "found", len(rows),
                  "interrupted row present", target in seen, flush=True)
            verify(port, uid, seen, files)
            for name in pending:
                add(port, cookie, name, proposed[name])
                expected[name] = proposed[name]
            verify(port, uid, expected, files)
            print("verified private attachment before and after retry", phase)
    print("verified", len(expected), "distinct keys after retries. Completed external requests",
          len(timings), "max ms", round(max(timings), 1))


def drill(args, disk):
    with disk.open("xb") as file:
        file.truncate(512 * 1024 * 1024)
    with machine(args, disk, 0) as port:
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner, private_beta=True)
    with machine(args, disk, 1) as port:
        for project in fixtures.APPS:
            app.call(port, fixtures.APP_HOST, "project_inspect", {"projectId": project}, owner, owner=True)
        revoked, _ = app.app_account(port, fixtures.HOST, BLOCKED)
        uid, _ = app.app_account(port, HOST, EMAIL)
    expected, files = {}, {}
    with machine(args, disk, 2) as port:
        assert app.app_login(port, fixtures.HOST, BLOCKED)[0] == revoked
        verify(port, uid, expected)
        suspend(port, owner, revoked)
    for i in range(args.rounds):
        name = f"receipt-{i}"
        with machine(args, disk, 3 + 2*i) as port:
            denied(port)
            cookie = verify(port, uid, expected)
            pending = []
            files[name] = upload(port, cookie, name, pending=pending)
        with machine(args, disk, 4 + 2*i) as port:
            cookie = verify(port, uid, expected, files)
            app.runtime_call(port, HOST, cookie, "transfer_cancel", {"transferId": pending.pop()})
            add(port, cookie, name, files[name])
        expected[name] = files[name]
    with machine(args, disk, 3 + 2*args.rounds) as port:
        denied(port)
        verify(port, uid, expected)
        installation.wait(lambda: installation.request(port, "/_konae/health")[0]["diskReplica"]["state"] == "retrying",
                          "missing S3 failure", 60)
        print("confirmed after restart", len(expected), "rows and private files, suspension enforced, S3 offline")


def loss(args, work):
    first, second = work / "one.raw", work / "two.raw"
    for path in (first, second):
        with path.open("xb") as file:
            file.truncate(512 * 1024 * 1024)
    expected = {}
    if args.clinic_source:
        clinic = runpy.run_path(str(Path(__file__).with_name("disk-async.py")))["clinic_build"](args.clinic_source)
        fields = {b["key"]: "test" for b in clinic["patients.create"]["bindings"] if b["source"] == "input"}
        fields.update(defaultContact="1", birthdate="1980-01-01", birthdateYear="1980")
    with machine(args, first, 0, "mirror", second) as port:
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner, private_beta=True)
        revoked, _ = app.app_account(port, fixtures.HOST, BLOCKED)
        uid, cookie = app.app_account(port, HOST, EMAIL)
        suspend(port, owner, revoked)
        denied(port)
        if args.clinic_source:
            app.call(port, HOST, "actions_invoke", {"name": "profiles.join", "input": {"display": "TEST"}}, cookie)
        for i in range(args.rounds):
            name = f"mirror-{i}"
            expected[name] = upload(port, cookie, name)
            if args.clinic_source:
                app.call(port, HOST, "actions_invoke", {
                    "name": "patients.create", "input": dict(fields, name=name)}, cookie)
            else:
                add(port, cookie, name, expected[name])
    first.unlink()
    with machine(args, second, 1, "survivor") as port:
        denied(port)
        verify(port, uid, expected, clinic=bool(args.clinic_source))
        if args.clinic_source:
            print("clinic patients.get verified all synthetic IDs and names")
        print("recovered from second member only", len(expected), "rows and private files, suspension enforced")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for arg in ("boot", "kernel", "initramfs"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--rounds", default=4, type=int, choices=range(1, 21))
    experiment = parser.add_mutually_exclusive_group()
    experiment.add_argument("--mirror", action="store_true")
    experiment.add_argument("--handoff", action="store_true")
    experiment.add_argument("--under-load", action="store_true")
    parser.add_argument("--clinic-source", type=Path)
    args = parser.parse_args()
    if args.clinic_source and not args.mirror:
        parser.error("--clinic-source requires --mirror")
    with tempfile.TemporaryDirectory() as work:
        if args.under_load:
            load_cut(args, Path(work) / "volume.raw")
        elif args.handoff:
            handoff(args, Path(work))
        elif args.mirror:
            loss(args, Path(work))
        else:
            drill(args, Path(work) / "volume.raw")
