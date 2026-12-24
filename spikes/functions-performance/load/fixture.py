"""Write and export the Konae apps that the load test serves. Runs while the image is built."""
import json
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
# A range that the primary key answers. LIKE would scan the rows of earlier writes.
SEEDED = "id >= 'seed-' AND id < 'seed.'"


def read(scope_sql, bindings, limit):
    return {"kind": "query", "bindings": bindings,
            "statement": f"SELECT id,value FROM records WHERE scope={scope_sql} AND {SEEDED} ORDER BY id LIMIT {limit}"}


def write(scope_sql, bindings):
    n = len(bindings)
    return {"kind": "mutation", "statement": f"INSERT INTO records(scope,id,value) VALUES({scope_sql},?{n + 1},?{n + 2})",
            "bindings": [*bindings, {"source": "input", "key": "id", "type": "string", "maxLength": 36},
                         {"source": "input", "key": "value", "type": "string", "maxLength": 256}]}


ACTOR = [{"source": "actor", "field": "id"}]
ACTIONS = {
    "public.read": read("'public'", [], 20),
    "public.wide": read("'public'", [], 200),
    "public.count": {"kind": "query", "bindings": [], "statement": f"SELECT count(*) AS total FROM records WHERE scope='public' AND {SEEDED} LIMIT 1"},
    "public.last": {"kind": "query", "bindings": [], "statement": f"SELECT id FROM records WHERE scope='public' AND {SEEDED} ORDER BY id DESC LIMIT 1"},
    "public.write": write("'public'", []),
    "member.read": read("?1", ACTOR, 20),
    "member.write": write("?1", ACTOR),
}
FUNCTIONS = {
    "public": ("/api/records/public", ["GET", "POST"], ["public.read", "public.write"]),
    "member": ("/api/records/member", ["GET", "POST"], ["member.read", "member.write"]),
    "hello": ("/api/hello", ["GET"], []),
    "compute": ("/api/compute", ["GET"], []),
    "order": ("/api/order", ["POST"], []),
    "wide": ("/api/wide", ["GET"], ["public.wide"]),
    "steps": ("/api/steps", ["GET"], ["public.read", "public.count", "public.last"]),
}


def access(name):
    return "authenticated" if name.startswith("member") else "anonymous"


def main(repo, out, count, hono):
    konae = ["bun", str(Path(repo) / "scripts/konae.ts")]
    for i in range(count):
        source = Path(out) / f"source{i}"
        subprocess.run([*konae, "init", "--dir", str(source), "--name", f"Load {i}"], check=True)
        settings = json.loads((source / "konae.json").read_text())
        settings.update(slug=f"load-{i}", visibility="public", signupPolicy={"mode": "open", "allowlist": []},
                        modules={name: {"on": True} for name in ("auth", "actions", "functions")})
        (source / "konae.json").write_text(json.dumps(settings))
        app = source / "app"
        (app / "functions").mkdir()
        shutil.copy(HERE / "app/schema.sql", app / "schema.sql")
        shutil.copy(HERE / "app/handlers.mjs", app / "functions/handlers.js")
        shutil.copy(HERE / "app/konae.js", app / "functions/api.js")
        (app / "package.json").write_text(json.dumps({"private": True, "dependencies": {"hono": "4.13.19"}}))
        shutil.copytree(hono, app / "node_modules/hono")
        (app / "actions.json").write_text(json.dumps({"version": 1, "actions": {
            name: {**action, "access": access(name)} for name, action in ACTIONS.items()}}))
        (app / "functions.json").write_text(json.dumps({"version": 1, "functions": {
            name: {"entry": "functions/api.js", "mount": mount, "methods": methods, "access": access(name), "actions": actions}
            for name, (mount, methods, actions) in FUNCTIONS.items()}}))
        target = Path(out) / "apps" / settings["id"]
        subprocess.run([*konae, "export", "--dir", str(source), "--out", str(target)], check=True)
        shutil.rmtree(source)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4])
