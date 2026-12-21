"""Throwaway: time a page load after the installation lease has run out."""
import json, os, statistics as st, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from support import app, fixtures, installation
from support.s3 import S3Gate

name, binary, delay = sys.argv[1], sys.argv[2], float(sys.argv[3])
with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
    env = fixtures.storage(Path(tmp), gate.endpoint)
    env.update(KONAE_STORAGE_LEASE_SECONDS="60", KONAE_APP_IDLE_SECONDS="0", KONAE_STORAGE_BOOTSTRAP="1")
    with installation.server(binary, env) as (port, _):
        owner = fixtures.create_owner(port)
        fixtures.seed_two_apps(port, owner)
        _, session = app.app_account(port, fixtures.HOST, app.ACCOUNTS[0])
        gate.delay = delay

        def get(_):
            at = time.monotonic()
            body = app.app_request(port, fixtures.HOST, "/", cookie=session)[0]
            assert b"<main>" in body
            return (time.monotonic() - at) * 1000

        def load(label):
            calls = len(gate.observe())
            pages, each = [], []
            for _ in range(5):
                at = time.monotonic()
                with ThreadPoolExecutor(6) as pool:
                    each += list(pool.map(get, range(30)))
                pages.append((time.monotonic() - at) * 1000)
                time.sleep(1)
            print(f"RESULT {name} {label}: 30 requests {st.median(pages):.0f} ms [{min(pages):.0f}-{max(pages):.0f}], "
                  f"one request p50 {st.median(each):.1f} ms max {max(each):.0f}, S3 calls {len(gate.observe()) - calls}", flush=True)
        load("just after a write")
        time.sleep(70)
        load("70 s without a write")
