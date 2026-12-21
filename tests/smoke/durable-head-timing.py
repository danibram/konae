"""Hold two successful S3 renewals at the proxy and verify the writer's diagnostics."""
import os
from pathlib import Path
import sys
import tempfile
import time
from urllib.parse import urlsplit

from support import fixtures, installation
from support.s3 import S3Gate


def main(binary):
    with tempfile.TemporaryDirectory() as tmp, S3Gate(os.environ["KONAE_TEST_S3_ENDPOINT"]) as gate:
        root = Path(tmp)
        log = root / "server.log"
        env = fixtures.storage(root / "state", gate.endpoint)
        env.update(KONAE_STORAGE_BOOTSTRAP="1", KONAE_STORAGE_LEASE_SECONDS="15")

        def installation_head(path):
            return urlsplit(path).path.endswith("/installation/head")

        def reports():
            return [line for line in log.read_text().splitlines()
                    if line.startswith("S3 database head method=PUT ")]

        with installation.server(binary, env, log_path=log) as (port, _):
            for delay, timeout in [(1.8, "false"), (3.3, "true")]:
                offset = len(gate.observe())
                gate.arm(installation_head, "after")
                try:
                    assert gate.reached.wait(25), "no installation renewal"
                    time.sleep(delay)
                    if timeout == "true":
                        gate.abort()
                        installation.wait(
                            lambda: any(e.get("response_dropped") for e in gate.observe()[offset:]),
                            "proxy did not drop the stale response", 3)
                finally:
                    gate.open()
                line = installation.wait(
                    lambda: next((s for s in reports() if "timeout=" + timeout in s), None),
                    "missing head timing", 8)
                fields = dict(pair.split("=", 1) for pair in line.split()[3:])
                assert fields["limit_ms"] == "3000" and fields["dispatches"] == "1"
                assert not any(key in line for key in ("Authorization", "/installation", "http:", "signature"))
                if timeout == "false":
                    assert fields["last_status"] == "200" and fields["last_request_id"] != "-"
                else:
                    assert fields["last_status"] == fields["last_request_id"] == "-"
                print(line, flush=True)
            installation.wait(lambda: "recovered its S3 writer lease renewal" in log.read_text(),
                              "writer did not recover", 15)
            assert installation.request(port, "/_konae/health")[0]["ok"]


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
