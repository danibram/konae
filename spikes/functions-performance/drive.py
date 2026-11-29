#!/usr/bin/env python3
"""Sequential HTTP driver that stamps each sample with CLOCK_UPTIME_RAW so it joins the Kernel and worker timing files."""
import argparse
import json
import time
import uuid
from http.client import HTTPConnection

CLOCK = time.CLOCK_UPTIME_RAW


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--host", required=True)
    p.add_argument("--cookie")
    p.add_argument("--mode", choices=["read", "write", "alt", "get"], required=True)
    p.add_argument("--paths", nargs="+", required=True)
    p.add_argument("--warmup", type=int, default=20)
    p.add_argument("--runs", type=int, default=200)
    p.add_argument("--spacing-ms", type=float, default=110)
    p.add_argument("--fresh-connection", action="store_true")
    p.add_argument("--output", required=True)
    a = p.parse_args()
    cookie = None
    if a.cookie:
        fields = open(a.cookie).read().splitlines()[-1].split("\t")
        cookie = fields[-2] + "=" + fields[-1]
    conn = None
    samples = []
    for i in range(a.warmup + a.runs):
        path = a.paths[i % len(a.paths)]
        headers = {"Host": f"{a.host}:{a.port}", "Accept": "application/json"}
        if cookie:
            headers["Cookie"] = cookie
        body = None
        method = "GET"
        if a.mode == "write":
            method = "POST"
            headers["Content-Type"] = "application/json"
            headers["Idempotency-Key"] = uuid.uuid4().hex
            body = json.dumps({"archived": bool(i % 2)}, separators=(",", ":"))
        if conn is None or conn.sock is None or a.fresh_connection:
            if conn is not None:
                conn.close()
            conn = HTTPConnection("127.0.0.1", a.port, timeout=30)
        t0 = time.clock_gettime_ns(CLOCK)
        conn.request(method, path, body, headers)
        r = conn.getresponse()
        raw = r.read()
        t1 = time.clock_gettime_ns(CLOCK)
        ok = r.status == 200
        if ok and a.mode == "read":
            ok = isinstance(json.loads(raw).get("id"), int)
        samples.append({"i": i, "warm": i >= a.warmup, "path": path, "status": r.status, "ok": ok, "bytes": len(raw), "pass": r.getheader("x-konae-pass"), "t0": t0, "t1": t1, "ms": (t1 - t0) / 1e6})
        if not ok:
            print("error", i, r.status, raw[:200])
        time.sleep(a.spacing_ms / 1000)
    json.dump({"args": vars(a) | {"cookie": bool(a.cookie)}, "samples": samples}, open(a.output, "w"))
    warm = sorted(s["ms"] for s in samples if s["warm"])
    print(a.mode, "n", len(warm), "p50 %.2f p95 %.2f errors %d" % (warm[len(warm) // 2], warm[int(len(warm) * .95)], sum(not s["ok"] for s in samples)))


if __name__ == "__main__":
    main()
