"""Throwaway: time the offline steps in both directions and the cost of each sync interval."""
import json, os, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from support import app, fixtures, installation
from support.s3 import S3Gate

new, old, delay = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), float(sys.argv[3])
FILES, SIZE = 271, 1_000_000
R = lambda *a: print(f"RESULT delay {delay}:", *a, flush=True)

with tempfile.TemporaryDirectory() as work, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
    root = Path(work); (root / "authority").mkdir()
    origin = fixtures.storage(root / "old", gate.endpoint)
    origin.update(KONAE_STORAGE_AUTHORITY_DIR=str(root / "authority"), KONAE_FILES_QUOTA_BYTES="2000000000",
                  KONAE_FILE_MAX_BYTES="12000000", KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0", KONAE_TEST_SERVER_CPUS="0,1")
    env = dict(origin, KONAE_DATA_DIR=str(root / "disk"), KONAE_STORAGE_MODE="disk-async", KONAE_STORAGE_S3_SCOPE="all", KONAE_STORAGE_SYNC_SECONDS="60")

    def step(name, settings, *args):
        gate.events.clear(); at = time.monotonic()
        out = subprocess.run(["taskset", "-c", "0,1", new, *args], env=settings, capture_output=True, text=True, timeout=1200)
        assert out.returncode == 0, (name, out.stderr[-2500:], out.stdout[-800:])
        took = time.monotonic() - at; R(f"{name} {took:.1f} s, {len(gate.events)} S3 calls"); return took

    ids = {}
    def check(port):
        _, cookie = app.app_login(port, fixtures.HOST, app.ACCOUNTS[0])
        for name in list(ids)[::30]:
            got = app.app_request(port, fixtures.HOST, "/_konae/files/" + ids[name][0], cookie=cookie)[0]
            assert got == ids[name][1], name
        return cookie

    with installation.server(old, dict(origin, KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_PUBLISHED_BUILDS="*")) as (port, _):
        owner = fixtures.create_owner(port); fixtures.seed_two_apps(port, owner)
        _, cookie = app.app_account(port, fixtures.HOST, app.ACCOUNTS[0])
        for i in range(FILES):
            body = os.urandom(SIZE); name = f"f{i}.txt"
            transfer = app.upload(port, fixtures.HOST, cookie, body)
            file = app.runtime_call(port, fixtures.HOST, cookie, "files_upload", {"transferId": transfer, "name": name, "type": "text/plain", "visibility": "private"})
            app.runtime_call(port, fixtures.HOST, cookie, "transfer_cancel", {"transferId": transfer})
            ids[name] = (file["id"], body)
            gate.events.clear()
        check(port)
    gate.delay = delay
    total = step("to-disk", origin, "storage-migrate", "to-disk", root / "disk", "all")
    total += step("activate", env, "storage-migrate", "activate")
    at = time.monotonic()
    with installation.server(new, env) as (port, _):
        started = time.monotonic() - at; check(port)
    R(f"start on disk {started:.1f} s; forward stop {total + started:.1f} s; disk used {subprocess.check_output(['du','-sm',root/'disk'],text=True).split()[0]} MB")

    tick = os.sysconf("SC_CLK_TCK"); n = 0
    for seconds in (60, 10, 5):
        with installation.server(new, env | {"KONAE_STORAGE_SYNC_SECONDS": str(seconds)}) as (port, proc):
            cookie = check(port); time.sleep(15)
            pid = subprocess.run(["pgrep", "-P", str(proc.pid)], capture_output=True, text=True).stdout.split() or [proc.pid]
            cpu = lambda: sum(sum(map(int, Path(f"/proc/{p}/stat").read_text().rsplit(")", 1)[1].split()[11:13])) for p in {str(proc.pid), *map(str, pid)} if Path(f"/proc/{p}/stat").exists()) / tick
            gate.events.clear(); c0, t0, slow = cpu(), time.monotonic(), []
            while time.monotonic() - t0 < 75:
                n += 1; at = time.monotonic()
                app.runtime_call(port, fixtures.HOST, cookie, "entries.add", {"key": f"k{n}", "fileId": ids["f0.txt"][0], "body": "row"})
                slow.append((time.monotonic() - at) * 1000); time.sleep(2)
            took = time.monotonic() - t0; sent = sum(len(e["body"]) for e in gate.events if e["method"] == "PUT"); slow.sort()
            R(f"sync every {seconds} s: CPU {100 * (cpu() - c0) / took:.1f}% of one core, {len(gate.events)} S3 calls and {sent / 1e6:.2f} MB sent in {took:.0f} s, write p50 {slow[len(slow)//2]:.0f} ms max {slow[-1]:.0f} ms, health {json.dumps(installation.request(port, '/_konae/health')[0].get('diskReplica'))[:300]}")

    back = step("stage-s3", env, "storage-migrate", "stage-s3", root / "reverse")
    subprocess.run(["mc", "mb", "lab/konae-return"], check=True, capture_output=True)
    home = dict(origin, KONAE_STORAGE_S3_BUCKET="konae-return", KONAE_DATA_DIR=str(root / "reverse"))
    back += step("to-s3", home | {"KONAE_STORAGE_BOOTSTRAP": "1", "KONAE_STORAGE_PUBLISHED_BUILDS": "*"}, "storage-migrate", "to-s3")
    time.sleep(61); at = time.monotonic()
    with installation.server(old, home | {"KONAE_DATA_DIR": str(root / "cold")}) as (port, _):
        started = time.monotonic() - at; check(port)
    R(f"start old version {started:.1f} s; return stop {back + 60 + started:.1f} s including a 60 s lease")
