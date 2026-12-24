// What Konae's Kernel does before and after a Function, written by hand for the other servers:
// the session check, the SQL, and an idempotency receipt in the same transaction as the write.
import { createHash } from "node:crypto";
import { join } from "node:path";
import { records, tasks } from "./handlers.mjs";

const refuse = (status, error) => Response.json({ error }, { status });

export function createApi(open, base) {
  const db = open(join(base, "database.sqlite"));
  // The Kernel uses NORMAL as well when it runs without object storage.
  db.exec(`PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;
    CREATE TABLE IF NOT EXISTS receipts (scope TEXT, key TEXT, fingerprint TEXT, PRIMARY KEY(scope,key));`);
  const identity = open(join(base, "identity.sqlite"));
  const session = identity.prepare(`SELECT u.id, s.expires_at FROM app_sessions s
    JOIN app_users u ON u.id=s.user_id AND u.state='active' WHERE s.token_hash=?`);
  const select = (limit) => db.prepare(`SELECT id,value FROM records WHERE scope=? AND id >= 'seed-' AND id < 'seed.' ORDER BY id LIMIT ${limit}`);
  const read = select(20), wide = select(200);
  const count = db.prepare("SELECT count(*) AS total FROM records WHERE scope='public' AND id >= 'seed-' AND id < 'seed.' LIMIT 1");
  const last = db.prepare("SELECT id FROM records WHERE scope='public' AND id >= 'seed-' AND id < 'seed.' ORDER BY id DESC LIMIT 1");
  const insert = db.prepare("INSERT INTO records(scope,id,value) VALUES(?,?,?)");
  const receipt = db.prepare("SELECT fingerprint FROM receipts WHERE scope=? AND key=?");
  const save = db.prepare("INSERT INTO receipts VALUES(?,?,?)");
  const handlers = { public: records("public"), member: records("member") };
  const other = tasks();
  const queries = { "public.wide": () => wide.all("public"), "public.read": () => read.all("public"),
    "public.count": () => count.all(), "public.last": () => last.all() };

  function actorFor(request) {
    const token = request.headers.get("cookie")?.split("; ").find((entry) => entry.startsWith("konae_app_session="))?.slice(18);
    if (!token) return null;
    const user = session.get(createHash("sha256").update(token).digest("hex"));
    return user && user.expires_at > Date.now() / 1000 ? user.id : null;
  }

  return async function api(request) {
    const { pathname } = new URL(request.url);
    const scope = pathname.startsWith("/api/records/") ? pathname.slice(13) : null;
    if (!scope) return other(request, { actions: { call: async (name) => queries[name]() } });
    const actor = scope === "member" ? actorFor(request) : null;
    if (scope === "member" && !actor) return refuse(401, "authentication-required");
    const owner = actor ?? "public";
    if (request.method === "GET") return handlers[scope](request, { actions: { call: async () => read.all(owner) } });

    const key = request.headers.get("idempotency-key");
    if (!key || !/^[\x21-\x7e]{1,128}$/.test(key)) return refuse(400, "idempotency-key-required");
    const bytes = await request.text();
    const fingerprint = createHash("sha256").update(request.url).update(bytes).digest("hex");
    const writes = [];
    const response = await handlers[scope](new Request(request.url, { method: "POST", headers: request.headers, body: bytes }),
      { actions: { call: async (_name, input) => { writes.push(input); } } });
    if (response.status >= 400) return response;
    db.exec("BEGIN IMMEDIATE");
    try {
      const existing = receipt.get(owner, key);
      if (existing) {
        db.exec("ROLLBACK");
        return refuse(409, existing.fingerprint === fingerprint ? "idempotency_replay" : "idempotency_conflict");
      }
      for (const { id, value } of writes) insert.run(owner, id, value);
      save.run(owner, key, fingerprint);
      db.exec("COMMIT");
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
    return response;
  };
}
