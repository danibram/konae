"""Check the real app routes before and after a rollout. Print no response bodies."""
import argparse
import hashlib
from http.client import HTTPConnection, HTTPSConnection
import json
import os
from pathlib import Path
import time
from urllib.parse import urlsplit


def fetch(url, host=None, cookie=None, payload=None):
    target = urlsplit(url)
    local = target.hostname in ("localhost", "127.0.0.1", "::1")
    if target.scheme != "https" and not (local and target.scheme == "http"):
        raise ValueError("use HTTPS outside loopback")
    if not target.hostname or target.username is not None or target.fragment or (host and not local):
        raise ValueError("invalid probe URL or host override")
    client = (HTTPSConnection if target.scheme == "https" else HTTPConnection)(
        target.hostname, target.port, timeout=10)
    headers = {"Cache-Control": "no-cache", "Accept-Encoding": "identity"}
    if host:
        headers["Host"] = host
    if cookie:
        headers["Cookie"] = cookie
    if payload is not None:
        headers["Content-Type"] = "application/json"
    try:
        path = (target.path or "/") + ("?" + target.query if target.query else "")
        client.request("GET" if payload is None else "POST", path,
                       None if payload is None else json.dumps(payload), headers)
        response = client.getresponse()
        if response.status != 200:
            raise RuntimeError(f"HTTP {response.status}")
        body = response.read(8 * 1024 * 1024 + 1)
        if len(body) > 8 * 1024 * 1024:
            raise RuntimeError("response exceeds 8 MiB")
        return body
    finally:
        client.close()


def check(probe):
    url = probe["url"]
    host = probe.get("host")
    cookie = os.environ[probe["cookieEnv"]] if "cookieEnv" in probe else None
    if cookie is not None and not cookie.strip():
        raise ValueError("empty session")
    kind = probe["kind"]
    if kind == "health":
        if json.loads(fetch(url, host))["ok"] is not True:
            raise RuntimeError("installation unavailable")
    elif kind == "page":
        body = fetch(url, host, cookie)
        if not body or hashlib.sha256(body).hexdigest() != probe["sha256"]:
            raise RuntimeError("unexpected page revision")
    elif kind == "query" and cookie:
        payload = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "actions_invoke", "arguments": {
                       "name": probe["action"], "input": probe.get("input", {})}}}
        reply = json.loads(fetch(url, host, cookie, payload))
        result = reply["result"]
        if "error" in reply or result.get("isError") or result["structuredContent"]["result"] != probe["expected"]:
            raise RuntimeError("unexpected query result")
    else:
        raise ValueError("invalid probe")


def verify(probes):
    if not isinstance(probes, list) or not all(isinstance(p, dict) for p in probes):
        raise ValueError("expected a list of probes")
    kinds = {p["kind"] for p in probes}
    if not {"health", "page", "query"} <= kinds:
        raise ValueError("require installation health, a published page and an authenticated query")
    return diagnose(probes)


def diagnose(probes):
    results = []
    for probe in probes:
        start = time.monotonic()
        result = {"name": probe["name"], "ok": False}
        try:
            check(probe)
            result["ok"] = True
        except RuntimeError as error:
            result["error"] = str(error)
        except Exception as error:
            result["error"] = type(error).__name__
        result["ms"] = round((time.monotonic() - start) * 1000)
        results.append(result)
    return {"ok": all(item["ok"] for item in results), "checks": results}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    try:
        report = verify(json.loads(parser.parse_args().config.read_text()))
    except Exception as error:
        report = {"ok": False, "error": type(error).__name__}
    print(json.dumps(report))
    raise SystemExit(0 if report["ok"] else 1)
