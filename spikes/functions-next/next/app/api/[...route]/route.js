import { createHash, randomUUID } from "node:crypto";
import { open, rename, rm } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { records } from "../../../records.mjs";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

const handlers = { public: records("public"), member: records("member") };
const limit = 2 * 1024 * 1024;
const fileError = (status, error) => Response.json({ error }, { status });
let storage;

function store() {
  if (storage) return storage;
  const base = process.env.BENCH_NEXT_DATA;
  const db = new DatabaseSync(join(base, "database.sqlite"));
  db.exec(`
    PRAGMA journal_mode=WAL;
    PRAGMA synchronous=FULL;
    CREATE TABLE IF NOT EXISTS receipts (scope TEXT, key TEXT, fingerprint TEXT, PRIMARY KEY(scope,key));
    CREATE TABLE IF NOT EXISTS uploads (
      id TEXT PRIMARY KEY, actor TEXT NOT NULL, size INTEGER NOT NULL, sha TEXT NOT NULL, stored INTEGER NOT NULL
    );
  `);
  const identity = new DatabaseSync(join(base, "identity.sqlite"), { readOnly: true });
  storage = {
    db,
    directory: join(base, "files"),
    session: identity.prepare(`
      SELECT u.id, u.email, s.entered_by, s.expires_at
      FROM account_meta m
      LEFT JOIN app_sessions s ON s.token_hash = ?
      LEFT JOIN app_users u ON u.id=s.user_id AND u.state='active'
      WHERE m.key='verification' AND m.value='local'
    `),
    read: db.prepare("SELECT id,value FROM records WHERE scope=? AND id LIKE 'seed-%' ORDER BY id LIMIT 20"),
    insert: db.prepare("INSERT INTO records(scope,id,value) VALUES(?,?,?)"),
    receipt: db.prepare("SELECT fingerprint FROM receipts WHERE scope=? AND key=?"),
    save: db.prepare("INSERT INTO receipts VALUES(?,?,?)"),
    reserve: db.prepare("INSERT INTO uploads VALUES(?,?,?,?,0)"),
    upload: db.prepare("SELECT * FROM uploads WHERE id=? AND actor=?"),
    complete: db.prepare("UPDATE uploads SET stored=1 WHERE id=?"),
    remove: db.prepare("DELETE FROM uploads WHERE id=? AND stored=0"),
  };
  return storage;
}

function actorFor(request, data) {
  const token = request.headers.get("cookie")?.split("; ").find((entry) => entry.startsWith("konae_app_session="))?.slice(18);
  if (!token) return null;
  const user = data.session.get(createHash("sha256").update(token).digest("hex"));
  return user?.id && user.expires_at > Date.now() / 1000 ? user.id : null;
}

async function record(request, data, scope, actor) {
  if (scope === "member" && !actor) return fileError(401, "authentication-required");
  const owner = scope === "member" ? actor : "public";
  const prefix = scope === "member" ? actor : "anonymous";
  const actions = {
    call: async (name, input) => name.endsWith(".read")
      ? data.read.all(owner)
      : data.insert.run(owner, input.id, input.value),
  };
  if (request.method === "GET") return handlers[scope](request, { actions });
  const key = request.headers.get("idempotency-key");
  if (!key || !/^[\x21-\x7e]{1,128}$/.test(key)) return fileError(400, "idempotency-key-required");
  const bytes = await request.text();
  const fingerprint = createHash("sha256").update(request.url).update(bytes).digest("hex");
  const existing = data.receipt.get(prefix, key);
  if (existing) return fileError(409, existing.fingerprint === fingerprint ? "idempotency_replay" : "idempotency_conflict");

  // Consume and validate the HTTP body before holding the SQLite writer.
  const commits = [];
  const response = await handlers[scope](new Request(request.url, {
    method: "POST", headers: request.headers, body: bytes,
  }), { actions: { call: async (_name, input) => commits.push(input) } });
  if (response.status >= 400) return response;
  data.db.exec("BEGIN IMMEDIATE");
  try {
    const raced = data.receipt.get(prefix, key);
    if (raced) {
      data.db.exec("ROLLBACK");
      return fileError(409, raced.fingerprint === fingerprint ? "idempotency_replay" : "idempotency_conflict");
    }
    const [input] = commits;
    data.insert.run(owner, input.id, input.value);
    data.save.run(prefix, key, fingerprint);
    data.db.exec("COMMIT");
    return response;
  } catch (error) {
    data.db.exec("ROLLBACK");
    throw error;
  }
}

async function storeFile(request, data, reservation) {
  const id = reservation.id;
  const temporary = join(data.directory, `.${id}.upload`);
  const destination = join(data.directory, `${id}.blob`);
  const digest = createHash("sha256");
  let size = 0;
  let published = false;
  const file = await open(temporary, "wx", 0o600);
  try {
    try {
      for await (const chunk of request.body) {
        size += chunk.byteLength;
        if (size > reservation.size) return fileError(413, "file-too-large");
        digest.update(chunk);
        await file.writeFile(chunk);
      }
      if (size !== reservation.size || digest.digest("hex") !== reservation.sha) {
        return fileError(400, "upload-mismatch");
      }
      await file.sync();
    } finally {
      await file.close();
    }
    await rename(temporary, destination);
    const directory = await open(data.directory);
    try { await directory.sync(); } finally { await directory.close(); }
    data.complete.run(id);
    published = true;
    return Response.json({ id, size }, { status: 200 });
  } finally {
    if (!published) {
      await rm(temporary, { force: true });
      await rm(destination, { force: true });
      data.remove.run(id);
    }
  }
}

function reserve(data, actor, size, sha) {
  if (!Number.isSafeInteger(size) || size < 1 || size > limit || !/^[a-f0-9]{64}$/.test(sha)) {
    return null;
  }
  const id = randomUUID();
  data.reserve.run(id, actor, size, sha);
  return { id, size, sha };
}

async function route(request) {
  const data = store();
  const actor = actorFor(request, data);
  const [, , resource, scope] = new URL(request.url).pathname.split("/");
  if (resource === "records" && Object.hasOwn(handlers, scope)) return record(request, data, scope, actor);
  if (resource === "uploads" && scope === "public" && request.method === "PUT") {
    const reservation = reserve(data, "public", Number(request.headers.get("content-length")), request.headers.get("x-bench-sha256"));
    return reservation ? storeFile(request, data, reservation) : fileError(400, "invalid-upload");
  }
  if (resource !== "uploads") return fileError(404, "not-found");
  if (!actor) return fileError(401, "authentication-required");
  if (request.method === "POST" && scope === "begin") {
    const { size, sha256 } = await request.json();
    const reservation = reserve(data, actor, size, sha256);
    return reservation ? Response.json({ uploadUrl: `/api/uploads/${reservation.id}` }) : fileError(400, "invalid-upload");
  }
  if (request.method === "PUT") {
    const reservation = data.upload.get(scope, actor);
    if (!reservation) return fileError(404, "not-found");
    if (reservation.stored) return Response.json({ id: reservation.id, size: reservation.size });
    return storeFile(request, data, reservation);
  }
  return fileError(404, "not-found");
}

export const GET = route;
export const POST = route;
export const PUT = route;
