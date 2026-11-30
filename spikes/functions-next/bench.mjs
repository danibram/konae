import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import http from "node:http";
import { join } from "node:path";
import { performance } from "node:perf_hooks";

const [root, sessionsArg, profile = "reference"] = process.argv.slice(2);
const sessions = Number(sessionsArg);
const fixture = JSON.parse(readFileSync(join(root, "fixture.json")));
const workload = fixture.workload;
const plan = workload.profiles[profile];
const origin = `http://${fixture.host}`;
const agent = new http.Agent({ keepAlive: true, maxSockets: 24 });
const sizes = workload.fileSizes;
const uploads = new Map(sizes.map((size) => {
  const bytes = Buffer.alloc(size, createHash("sha256").update(`functions-reference:${size}`).digest());
  return [size, { bytes, sha256: createHash("sha256").update(bytes).digest("hex") }];
}));
const records = new Map(["public", ...fixture.tokens.map((token) => token.actor)].map((scope) => [
  scope, Array.from({ length: workload.rowsPerRead }, (_, index) => {
    const number = String(index).padStart(4, "0");
    return { id: `seed-${number}`, value: `value-${number}-${scope.slice(0, 4)}-` + "a".repeat(workload.valuePadding) };
  }),
]));
const cases = [];
for (const concurrency of plan.recordConcurrency) {
  for (const mode of ["read", "write"]) {
    for (const scope of ["public", "member"]) {
      if (!plan.captureTraces || (mode === "read" && scope === "public")) {
        cases.push({ mode, scope, concurrency, requests: plan.recordRequests });
      }
    }
  }
}
for (const size of sizes) {
  for (const concurrency of plan.fileConcurrency ?? []) {
    cases.push({ mode: "upload", scope: "member", concurrency, size, requests: plan.fileRequests });
    for (const scope of ["public", "member"]) {
      cases.push({ mode: "ingress", scope, concurrency, size, requests: plan.fileRequests });
    }
  }
}
for (const concurrency of plan.fileConcurrency ?? []) {
  cases.push({ mode: "upload-refused", scope: "public", concurrency, requests: 64 });
}
if (plan.triplets) cases.push({ mode: "read-triplet", scope: "member", concurrency: 1, requests: plan.triplets });
const datasets = Object.fromEntries(["konae", "next"].map((name) => [name, {
  port: fixture[name], name, writes: [], files: [], results: [], serial: 0,
}]));

function request(side, actor, method, path, body, headers = {}) {
  const payload = body === undefined ? null : Buffer.isBuffer(body) ? body : Buffer.from(JSON.stringify(body));
  const client = ++side.serial;
  return new Promise((resolve, reject) => {
    const req = http.request({
      host: "127.0.0.1", port: side.port, agent, method, path,
      headers: {
        Host: fixture.host, Origin: origin, "Sec-Fetch-Site": "same-origin", Accept: "application/json",
        "X-Forwarded-For": `198.18.${(client >> 8) & 255}.${client & 255}`,
        ...(actor ? { Cookie: actor.cookie } : {}),
        ...(payload ? { "Content-Length": payload.length, "Content-Type": "application/json" } : {}),
        ...headers,
      },
      timeout: 20_000,
    }, (res) => {
      const parts = [];
      res.on("data", (part) => parts.push(part));
      res.on("error", reject);
      res.on("end", () => {
        const text = Buffer.concat(parts).toString("utf8");
        try {
          resolve({ status: res.statusCode, body: JSON.parse(text),
            traceId: res.headers.traceparent?.split("-")[1] });
        }
        catch { reject(new Error(`${side.name} ${method} ${path}: HTTP ${res.statusCode} ${text.slice(0, 200)}`)); }
      });
    });
    req.on("error", reject);
    req.on("timeout", () => req.destroy(new Error(`${side.name} ${method} ${path} timed out`)));
    req.end(payload);
  });
}

async function begin(side, actor, size, sha256) {
  if (side.name === "next") {
    return request(side, actor, "POST", "/api/uploads/begin", { size, sha256 });
  }
  return request(side, actor, "POST", "/_konae/mcp", {
    jsonrpc: "2.0", id: 1, method: "tools/call",
    params: { name: "transfer_begin", arguments: {
      size, sha256, name: "benchmark.bin", type: "application/octet-stream", visibility: "private",
    } },
  });
}

function denied(result) {
  return result.status === 401 || result.status === 403 ||
    (result.status === 200 && (Boolean(result.body.error) || result.body.result?.isError === true));
}

async function read(side, scope, actor, concurrency) {
  const result = await request(side, scope === "member" ? actor : null, "GET", `/api/records/${scope}`);
  if (concurrency === 24 && result.status === 503 && result.body.code === "queue_full") return "queue_full";
  assert.equal(result.status, 200, JSON.stringify(result));
  assert.deepEqual(result.body, records.get(scope === "member" ? actor.actor : "public"));
  return result.traceId;
}

async function perform(side, item, index, writeId) {
  const actor = fixture.tokens[index % fixture.tokens.length];
  if (item.mode === "read") {
    return read(side, item.scope, actor, item.concurrency);
  }
  if (item.mode === "read-triplet") {
    await Promise.all(Array.from({ length: 3 }, () => read(side, item.scope, actor, item.concurrency)));
    return;
  }
  if (item.mode === "write") {
    const id = writeId ?? randomUUID();
    const input = { id, value: "value-" + "a".repeat(workload.valuePadding) };
    const result = await request(side, item.scope === "member" ? actor : null, "POST",
      `/api/records/${item.scope}`, input, { "Idempotency-Key": id });
    if (item.concurrency === 24 && result.status === 503 && result.body.code === "queue_full") return "queue_full";
    assert.equal(result.status, 201, JSON.stringify(result));
    assert.equal(result.body.id, id);
    side.writes.push([item.scope === "member" ? actor.actor : "public", id, input.value]);
    return;
  }
  if (item.mode === "upload-refused") {
    const result = await begin(side, null, sizes[0], uploads.get(sizes[0]).sha256);
    assert.ok(denied(result), JSON.stringify(result));
    return;
  }
  const { bytes, sha256 } = uploads.get(item.size);
  if (item.mode === "ingress") {
    const result = await request(side, item.scope === "member" ? actor : null, "POST", `/api/ingress/${item.scope}`,
      bytes, { "Content-Type": "application/octet-stream" });
    assert.equal(result.status, 200, JSON.stringify(result));
    assert.deepEqual(result.body, { size: bytes.length, sha256 });
    return;
  }
  const begun = await begin(side, actor, bytes.length, sha256);
  assert.equal(begun.status, 200, JSON.stringify(begun));
  const uploadUrl = side.name === "konae" ? begun.body.result?.structuredContent?.result?.uploadUrl : begun.body.uploadUrl;
  assert.ok(uploadUrl?.startsWith("/"), JSON.stringify(begun));
  const result = await request(side, actor, "PUT", uploadUrl, bytes, { "Content-Type": "application/octet-stream" });
  assert.equal(result.status, 200, JSON.stringify(result));
  const stored = side.name === "konae" ? result.body.result : result.body;
  assert.ok(typeof stored?.id === "string" && stored.id, JSON.stringify(result));
  assert.equal(stored.size, bytes.length);
  side.files.push([stored.id, bytes.length, sha256]);
}

async function proveRules(side) {
  const actor = fixture.tokens[0];
  const id = randomUUID();
  const input = { id, value: "idempotency probe" };
  const path = "/api/records/member";
  assert.equal((await request(side, null, "GET", path)).status, 401);
  assert.equal((await request(side, null, "POST", path, input, { "Idempotency-Key": id })).status, 401);
  assert.equal((await request(side, null, "POST", "/api/ingress/member", Buffer.from("test"))).status, 401);
  const original = await request(side, actor, "POST", path, input, { "Idempotency-Key": id });
  assert.equal(original.status, 201, JSON.stringify(original));
  for (const [body, expected] of [[input, "idempotency_replay"], [{ ...input, value: "other" }, "idempotency_conflict"]]) {
    const result = await request(side, actor, "POST", path, body, { "Idempotency-Key": id });
    assert.equal(result.status, 409, JSON.stringify(result));
    assert.equal(result.body.code ?? result.body.error, expected);
  }
  side.probe = [actor.actor, id, input.value];
}

async function batch(side, item, round, caseIndex) {
  const samples = [];
  const rejected = [];
  const traces = [];
  let errors = 0;
  let firstError;
  const writeIds = item.mode === "write" ? Array.from({ length: item.requests }, (_, index) => {
    const hex = createHash("sha256").update(`${workload.id}:${round}:${caseIndex}:${index}`).digest("hex");
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4${hex.slice(13, 16)}-8${hex.slice(17, 20)}-${hex.slice(20, 32)}`;
  }) : [];
  const cpu = process.cpuUsage();
  const start = performance.now();
  let cursor = 0;
  await Promise.all(Array.from({ length: item.concurrency }, async () => {
    for (let index = cursor++; index < item.requests; index = cursor++) {
      const before = performance.now();
      try {
        const outcome = await perform(side, item, index + round * 13, writeIds[index]);
        const target = outcome === "queue_full" ? rejected : samples;
        const elapsed = Number((performance.now() - before).toFixed(3));
        target.push(elapsed);
        if (plan.captureTraces && side.name === "konae" && target === samples) {
          assert.match(outcome, /^[a-f0-9]{32}$/);
          traces.push({ traceId: outcome, elapsed });
        }
      } catch (error) {
        errors++;
        firstError ??= error.message;
      }
    }
  }));
  const wallMs = performance.now() - start;
  const used = process.cpuUsage(cpu);
  side.results.push({ ...item, round, samples, rejected, errors, firstError, wallMs,
    clientCpuMs: (used.user + used.system) / 1000, ...(traces.length ? { traces } : {}) });
  if (errors) throw new Error(`${side.name} ${JSON.stringify(item)}: ${errors} errors, first: ${firstError}`);
}

try {
  for (const side of Object.values(datasets)) {
    await proveRules(side);
    for (const scope of ["public", "member"]) {
      for (const mode of ["read", "write"]) {
        for (let index = 0; index < 6; index++) await perform(side, { mode, scope }, index);
      }
    }
    if (plan.fileConcurrency) {
      await perform(side, { mode: "upload", size: sizes[0] }, 0);
      await perform(side, { mode: "upload-refused" }, 0);
      for (const scope of ["public", "member"]) {
        await perform(side, { mode: "ingress", scope, size: sizes[0] }, 0);
      }
    }
    if (plan.warmReads) {
      await Promise.all(Array.from({ length: plan.warmReads }, () => read(side, "public", null, 1)));
    }
  }
  for (let round = 0; round < sessions; round++) {
    for (const [index, item] of cases.entries()) {
      const order = (round + index) % 2 === 0 ? ["konae", "next"] : ["next", "konae"];
      for (const name of order) {
        await batch(datasets[name], item, round, index);
      }
    }
    console.log(`Completed paired round ${round + 1}/${sessions}`);
  }
  const named = (callback) => Object.fromEntries(Object.values(datasets).map((side) => [side.name, callback(side)]));
  writeFileSync(join(root, "report.json"), JSON.stringify({ node: process.version,
    scenario: workload.id, sessions, profile, results: named((side) => side.results) }));
  writeFileSync(join(root, "verify.json"), JSON.stringify(named(({ writes, files, probe }) => ({ writes, files, probe }))));
} finally {
  agent.destroy();
}
