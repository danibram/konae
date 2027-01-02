import json
import socket
import sqlite3
import subprocess
import tempfile
import time
import urllib.request
from contextlib import closing, contextmanager

# A publication can wait 90 seconds while the Kernel prepares its Functions.
REQUEST_SECONDS = 100


def wait(check, reason, seconds=30):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = check()
        if result:
            return result
        time.sleep(.025)
    raise AssertionError(reason)


def request(port, path, body=None, headers=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data,
                                 headers={"Content-Type": "application/json", **(headers or {})})
    with urllib.request.urlopen(req, timeout=REQUEST_SECONDS) as response:
        return json.load(response), response.headers


@contextmanager
def server(binary, env, *, log_path=None, listener=None):
    descriptors = ()
    if listener is None:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
    else:
        port = listener.getsockname()[1]
        descriptors = (listener.fileno(),)
        env = dict(env, KONAE_LISTEN_FD=str(listener.fileno()))
    with (log_path.open("w+b") if log_path else tempfile.TemporaryFile()) as log:
        cpus = env.get("KONAE_TEST_SERVER_CPUS")
        command = ["taskset", "-c", cpus, binary] if cpus else [binary]
        proc = subprocess.Popen(command, env=dict(env, KONAE_KERNEL_PORT=str(port)),
                                stdout=log, stderr=log, pass_fds=descriptors)
        def ready():
            if proc.poll() is not None:
                log.seek(0)
                raise AssertionError(log.read().decode())
            try:
                return request(port, "/_konae/health")[0]["ok"]
            except OSError:
                return False
        try:
            wait(ready, "server did not start")
            yield port, proc
        except Exception as failure:
            log.seek(0)
            detail = log.read().decode(errors="replace").strip()
            if detail and detail not in str(failure):
                failure.add_note(f"Server output on port {port}:\n{detail[-6000:]}")
            raise
        finally:
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise


def stop_during_s3_request(port, proc, gate):
    def listener_closed():
        with socket.socket() as sock:
            return sock.connect_ex(("127.0.0.1", port)) != 0

    try:
        assert gate.reached.wait(15), "S3 did not receive the reservation"
        proc.terminate()
        wait(listener_closed, "the server kept accepting connections", 10)
    finally:
        gate.open()
    assert proc.wait(timeout=10) == 0


def rpc(port, name, args, owner=None):
    path, headers = ("/mcp", {"Cookie": owner}) if owner else ("/_konae/mcp", {"Host": "probe.localhost"})
    result = request(port, path, {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                  "params": {"name": name, "arguments": args}}, headers)[0]["result"]
    assert not result["isError"], result["content"]
    return result["structuredContent"]["result"]


def fixture(live):
    app = live / "apps/probe"
    for directory in ("app", "dist"):
        (app / directory).mkdir(parents=True)
    (app / "konae.json").write_text(json.dumps(dict(id="probe", name="Probe", slug="probe", visibility="public",
        signupPolicy={"mode": "open", "allowlist": []}, signInMethods=["password"], kernel="1", manifest={"version": 1},
        modules={"actions": {"on": True}})))
    (app / "app/schema.sql").write_text("CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY);")
    actions = {"notes.add": {"kind": "mutation", "access": "anonymous", "bindings": [],
                             "statement": "INSERT INTO notes(id) VALUES(NULL)", "signal": {"name": "note.added"}},
               "notes.count": {"kind": "query", "access": "anonymous", "bindings": [],
                               "statement": "SELECT COUNT(*) AS n FROM notes LIMIT 1"}}
    (app / "app/actions.json").write_text(json.dumps({"version": 1, "actions": actions}))
    (app / "dist/index.html").write_text("<main>Probe</main>")
    (app / "app/sample.bin").write_bytes(bytes(range(256)) * 2048)


def setting(root):
    return dict(KONAE_DATA_DIR=str(root), KONAE_BIND="127.0.0.1", KONAE_HOST_SUFFIX="localhost",
                KONAE_PUBLIC_ORIGIN="http://localhost", KONAE_SETUP_KEY="synthetic-setup-for-common-cut",
                KONAE_MAIL_TRANSPORT="development", KONAE_COPY_INTERVAL_SECONDS="3600")


def targets(port):
    return request(port, "/_konae/health")[0]["copies"]["targets"]


def complete(port):
    reports = targets(port)
    for report in reports:
        assert not report["lastError"], report["lastError"]
    return reports if all(r["lastCopyId"] and not r["inProgress"] for r in reports) else None


def number(database, sql):
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
        return conn.execute(sql).fetchone()[0]


def app_count(port):
    return rpc(port, "actions_invoke", {"name": "notes.count", "input": {}})[0]["n"]
