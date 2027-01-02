"""Observe the pilot process, its staging tree and the disposable S3 server."""
from contextlib import contextmanager
import ctypes
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
from threading import Event, Thread
import time


def tree_bytes(root):
    total = 0
    for base, _, names in os.walk(root):
        for name in names:
            try:
                total += os.stat(os.path.join(base, name)).st_size
            except FileNotFoundError:
                pass
    return total


def fd_counter():
    lib = ctypes.CDLL("/usr/lib/libproc.dylib")
    # Darwin's PROC_PIDLISTFDS returns an array of eight-byte proc_fdinfo records.
    def count(pid):
        capacity = lib.proc_pidinfo(pid, 1, 0, None, 0)
        if capacity <= 0:
            return 0
        buf = ctypes.create_string_buffer(capacity + 1024)
        return lib.proc_pidinfo(pid, 1, 0, buf, len(buf)) // 8
    return count


@contextmanager
def observed_server(binary, env, request, result, ready_event=None):
    root = Path(env["KONAE_DATA_DIR"])
    wals = [db.with_suffix(".sqlite-wal") for db in root.rglob("*.sqlite")]
    fds = fd_counter()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    stop = Event()
    result.update(samples=0, walBytes=0, stagingBytes=0, descriptors=0, cuts=[])
    with tempfile.TemporaryFile() as log:
        process = subprocess.Popen([binary], env=dict(env, KONAE_KERNEL_PORT=str(port)), stdout=log, stderr=log)

        def observe():
            while not stop.is_set():
                wal = 0
                for path in wals:
                    try:
                        wal += path.stat().st_size
                    except FileNotFoundError:
                        pass
                result["walBytes"] = max(result["walBytes"], wal)
                result["stagingBytes"] = max(result["stagingBytes"], tree_bytes(root / ".copy-staging"))
                result["descriptors"] = max(result["descriptors"], fds(process.pid))
                result["samples"] += 1
                stop.wait(.1)

        watcher = Thread(target=observe)
        watcher.start()
        try:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    log.seek(0)
                    raise RuntimeError(log.read().decode()[-1200:])
                if ready_event is not None:
                    if ready_event.wait(.025):
                        break
                    continue
                try:
                    if request(port, "/_konae/health")[0]["ok"]:
                        break
                except OSError:
                    pass
                time.sleep(.025)
            else:
                raise TimeoutError("Pilot service did not start")
            yield port
        finally:
            stop.set()
            watcher.join()
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=15)
            log.seek(0)
            pattern = rb"admitted writers after (\d+) ms \(drain (\d+) ms, (\d+) databases, (\d+) open readers"
            output = log.read()
            result["cuts"] = [dict(zip(("pauseMs", "drainMs", "images", "readers"), map(int, match)))
                              for match in re.findall(pattern, output)]
            result["preparation"] = [dict(files=int(files), bytes=int(size), ms=int(elapsed))
                                     for files, size, elapsed in re.findall(
                                         rb"Copy prepared (\d+) remote files \((\d+) bytes\) in (\d+) ms", output)]
            result["rejectedCuts"] = [dict(pauseMs=int(pause), drainMs=int(drain))
                                      for pause, drain in re.findall(
                                          rb"Copy released writers after (\d+) ms \(drain (\d+) ms\)\. The file index changed", output)]
            result["materializeMs"] = [int(ms) for ms in re.findall(
                rb"Copy materialized the pinned database and file views in (\d+) ms", output)]
