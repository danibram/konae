"""Run the traffic drill on an ephemeral Actions VM with systemd, Podman and Caddy."""
from contextlib import contextmanager
import os
from pathlib import Path
import runpy
import socket
import subprocess
import uuid

from support import installation


def loopback_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def run(*args):
    return subprocess.check_output(args, text=True, timeout=30).strip()


@contextmanager
def stack(root, env, report):
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.geteuid() != 0:
        raise RuntimeError("Run this drill only on the disposable Linux workflow runner")
    name = "konae-test-" + uuid.uuid4().hex
    unit = Path("/run/systemd/system") / name
    service, listener = unit.with_suffix(".service"), unit.with_suffix(".socket")
    backend, port = loopback_port(), loopback_port()
    assert backend != port
    editor = runpy.run_path(str(Path(__file__).parents[1] / "upgrade.py"))
    editor["editor_build"](root, "next")
    editor["install"](editor["editor_build"](root, "previous"), root / "editor")
    data = root / "data"
    data.mkdir()
    os.chown(data, 10001, 10001)
    env.update(KONAE_DATA_DIR="/data", KONAE_EDITOR_DIR="/editor", KONAE_LISTEN_FD="3",
               KONAE_KERNEL_PORT=str(backend), KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0",
               KONAE_TRUSTED_PROXIES="127.0.0.1")
    settings = root / "settings"
    values = "".join(f"{key}={value}\n" for key, value in env.items()
                     if (key.startswith("KONAE_") and not key.startswith("KONAE_TEST_")) or key == "RUST_MIN_STACK")
    settings.write_text(values + "KONAE_STORAGE_BOOTSTRAP=1\n")
    config = root / "Caddyfile"
    config.write_text(f"""{{
    admin off
    auto_https off
}}
http://:{port} {{
    bind 127.0.0.1
    reverse_proxy 127.0.0.1:{backend} {{
        transport http {{
            keepalive off
        }}
    }}
}}
""")
    listener.write_text(f"""[Socket]
ListenStream=127.0.0.1:{backend}
Accept=no
Backlog=128
Service={service.name}
""")
    service.write_text(f"""[Unit]
Requires={listener.name}
After={listener.name}
StartLimitIntervalSec=10
StartLimitBurst=15
[Service]
Sockets={listener.name}
KillMode=mixed
TimeoutStopSec=15
ExecStart=/usr/bin/podman run --name={name} --rm --pull=never --runtime=crun --network=host --user=10001:10001 --security-opt=no-new-privileges --preserve-fds=1 --env-file={settings} -v {data}:/data -v {root}/editor:/editor:ro localhost/konae-drill:local /konae
""")
    seen = set()

    @contextmanager
    def server(bootstrap=False):
        run("systemctl", "start", service.name)
        assert installation.request(backend, "/_konae/health")[0]["ok"]
        identity = run("podman", "inspect", "--format", "{{.Id}}", name)
        assert identity and identity not in seen
        seen.add(identity)
        report["containers"] = len(seen)
        if bootstrap:
            settings.write_text(values)
        yield
        run("systemctl", "stop", service.name)

    def listening():
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=1):
                return True
        except OSError:
            return False

    proxy = subprocess.Popen(["caddy", "run", "--config", config])
    try:
        installation.wait(listening, "Caddy did not start")
        run("systemctl", "daemon-reload")
        run("systemctl", "start", listener.name)
        def exercise_editor():
            editor["switch_editor"](root, port, proxy)
            assert run("podman", "inspect", "--format", "{{.Id}}", name) in seen
            report["editorRoundTrip"] = True
        yield port, server, exercise_editor
    except Exception:
        subprocess.run(["journalctl", "--no-pager", "-n", "30", "-u", service.name])
        raise
    finally:
        proxy.terminate()
        proxy.wait(timeout=10)
        subprocess.run(["systemctl", "stop", listener.name, service.name])
        listener.unlink()
        service.unlink()
        run("systemctl", "daemon-reload")
