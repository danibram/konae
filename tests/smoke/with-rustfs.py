"""Run a test command against its own loopback RustFS process and empty bucket."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from support.rustfs import RustFS


def isolate_load_generator():
    if not sys.platform.startswith("linux"):
        return None
    cpus = sorted(os.sched_getaffinity(0))
    if len(cpus) < 4:
        return None
    # Keep both threads of a physical core together when SMT is enabled.
    def siblings(cpu):
        path = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
        return path.read_text().strip() if path.is_file() else str(cpu)

    groups = {}
    for cpu in cpus:
        groups.setdefault(siblings(cpu), []).append(cpu)
    if len(groups) < 2:
        return None
    server = set()
    for core in list(groups.values())[:-1]:
        server.update(core)
        if len(server) >= 2:
            break
    if len(server) < 2 or len(cpus) - len(server) < 2:
        return None
    os.sched_setaffinity(0, set(cpus) - server)
    return ",".join(map(str, sorted(server)))


def main(command):
    server_cpus = None
    if command[:1] == ["--isolate-cpus"]:
        command = command[1:]
        server_cpus = isolate_load_generator()
    if not command:
        raise SystemExit("Pass a test command. Install rustfs and mc on PATH.")
    with tempfile.TemporaryDirectory(prefix="recovery-rustfs-") as tmp:
        if server_cpus:
            available = set(os.sched_getaffinity(0))
            reader = max(available)
            os.sched_setaffinity(0, available - {reader})
        with RustFS(tmp, os.environ).running("konae-test") as env:
            if server_cpus:
                env["KONAE_TEST_SERVER_CPUS"] = server_cpus
                env["KONAE_TEST_READER_CPU"] = str(reader)
            return subprocess.run(command, env=env).returncode


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
