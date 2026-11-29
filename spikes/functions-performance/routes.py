#!/usr/bin/env python3
"""Hit every route the Kaminando functions declare once and record status and body."""
import json
import sys
import uuid
from http.client import HTTPConnection

port, output = int(sys.argv[1]), sys.argv[2]
fields = open("/private/tmp/konae-fn-measure-run/cookie.txt").read().splitlines()[-1].split("\t")
cookie = fields[-2] + "=" + fields[-1]
P, D, F, PR = "/api/clinic/patients", "/api/clinic/dashboard", "/api/clinic/files", "/api/clinic/profile"
FILE = "ded6906b-62a5-4d67-b1ff-63e5b02ec4ec"
routes = [
    ("POST", P, {}), ("POST", P + "/", {}),
    ("POST", P + "/4/save", {}),
    ("POST", P + "/4/archive", {}),
    ("POST", P + "/999999/delete", None),
    ("POST", P + "/4/sessions", {}),
    ("GET", P, None), ("GET", P + "/", None), ("GET", P + "?archived=1&limit=5", None),
    ("GET", P + "/metadata", None),
    ("GET", P + "/4", None),
    ("POST", P + "/4/notes", {}),
    ("POST", P + "/4/photo", {}),
    ("GET", P + "/4/logs/16", None),
    ("GET", P + "/4/logs", None),
    ("POST", P + "/4/logs/16/content", {}),
    ("GET", P + "/4/forms", None),
    ("GET", P + "/75/forms/yexpva7wp8dk", None),
    ("POST", P + "/4/forms", {}),
    ("POST", P + "/75/forms/yexpva7wp8dk/save", {}),
    ("POST", P + "/999999/forms/nonexistent/delete", None),
    ("GET", P + "/4/files", None),
    ("GET", P + "/4/logs/16/files", None),
    ("GET", P + "/4/unknown", None),
    ("GET", D + "/recent", None),
    ("GET", D + "?month=2023-04", None), ("GET", D + "/?month=2023-04", None), ("GET", D, None),
    ("GET", D + "/unknown", None),
    ("GET", PR, None), ("GET", PR + "/", None),
    ("POST", PR + "/join", {}),
    ("POST", PR + "/rename", {}),
    ("GET", F + "/" + FILE, None),
    ("POST", F + "/record", {}),
    ("POST", F + "/nonexistent-file/trash", None),
    ("POST", F + "/nonexistent-file/forget", None),
    ("GET", F + "/trash/mine", None),
    ("GET", F + "/a/b/c", None),
    ("POST", P + "/4/archive", {"archived": False}), ("GET", P + "/4", None),
    ("POST", P + "/4/archive", {"archived": True}), ("GET", P + "/4", None),
]
out = []
conn = HTTPConnection("127.0.0.1", port, timeout=30)
for method, path, body in routes:
    headers = {"Host": f"kamynando2.localhost:{port}", "Accept": "application/json", "Cookie": cookie}
    data = None
    if method == "POST":
        headers["Idempotency-Key"] = uuid.uuid4().hex
        headers["Content-Type"] = "application/json"
        data = json.dumps(body) if body is not None else ""
    conn.request(method, path, data, headers)
    r = conn.getresponse()
    raw = r.read().decode("utf-8", "replace")
    out.append({"method": method, "path": path, "status": r.status, "body": raw})
    print(r.status, method, path, raw[:90].replace("\n", " "))
json.dump(out, open(output, "w"), indent=1)
