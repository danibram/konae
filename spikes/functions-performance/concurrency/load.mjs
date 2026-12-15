import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import http from "node:http";
import { performance } from "node:perf_hooks";

const [port, count, primary, ...neighbors] = process.argv.slice(2);
const agent = new http.Agent({ keepAlive: true, maxSockets: 32 });
const expected = Array.from({ length: 20 }, (_, i) => {
  const num = String(i).padStart(4, "0");
  return { id: `seed-${num}`, value: `value-${num}-publ-` + "a".repeat(96) };
});
let serial = 0;
const writes = [];

async function request(write, host = primary) {
  const id = write ? randomUUID() : null;
  const payload = write ? JSON.stringify({ id, value: id }) : null;
  const address = ++serial;
  const start = performance.now();
  return new Promise((resolve, reject) => {
    const req = http.request({
      host: "127.0.0.1", port, agent, method: write ? "POST" : "GET",
      path: "/api/records/public",
      headers: {
        Host: host, Origin: "http://" + host, Accept: "application/json",
        "X-Forwarded-For": `198.18.${address >> 8}.${address & 255}`,
        ...(write ? { "Idempotency-Key": id, "Content-Type": "application/json",
          "Content-Length": Buffer.byteLength(payload) } : {}),
      },
    }, (res) => {
      let body = "";
      res.setEncoding("utf8").on("data", chunk => body += chunk).on("error", reject);
      res.on("end", () => {
        const elapsed = performance.now() - start;
        if (res.statusCode === 503 && JSON.parse(body).code === "queue_full") {
          resolve({ write, elapsed, refused: true });
          return;
        }
        assert.equal(res.statusCode, write ? 201 : 200, body);
        assert.deepEqual(JSON.parse(body), write ? { id } : host === primary ? expected : []);
        if (write) writes.push(id);
        resolve({ write, elapsed, traceId: res.headers.traceparent?.split("-")[1] });
      });
    });
    req.on("error", reject).setTimeout(20000, () => req.destroy(new Error("timeout")));
    req.end(payload);
  });
}

async function batch(name, n, clients, writeEvery = 0) {
  let index = 0;
  const samples = [];
  const start = performance.now();
  await Promise.all(Array.from({ length: clients }, async () => {
    while (index < n) {
      const i = index++;
      samples.push(await request(writeEvery > 0 && i % writeEvery === 0));
    }
  }));
  return { name, samples, ms: performance.now() - start };
}

async function alternate() {
  const batches = [await batch("prime", 8, 8)];
  const ping = async (name, neighbor) => {
    const sample = await request(false, neighbor);
    batches.push({ name, neighbor, samples: [sample], ms: sample.elapsed });
  };
  for (const host of neighbors) await ping("primeB", host);
  for (let i = 0; i < 20; i++) {
    batches.push(await batch("burst", 8, 8));
    for (const host of neighbors) {
      await ping("after", host);
      await ping("repeat", host);
    }
  }
  if (neighbors.length === 7) {
    batches.push(await batch("sustained", 320, 8));
    for (const host of neighbors) await ping("afterSustained", host);
  }
  return batches;
}

async function pressure() {
  const warmup = await batch("warmup", 32, 8);
  const waves = { name: "wave24", samples: [], ms: 0 };
  for (let i = 0; i < 20; i++) {
    const wave = await batch("wave", 24, 24);
    waves.samples.push(...wave.samples);
    waves.ms += wave.ms;
  }
  const adjacent = neighbors[0];
  const prime = await request(false, adjacent);
  const busy = { name: "busy", samples: [] };
  const quiet = { name: "quiet", samples: [] };
  const start = performance.now();
  let running = true;
  const clients = Array.from({ length: 8 }, async () => {
    while (running) busy.samples.push(await request(false));
  });
  for (let i = 0; i < 160; i++) quiet.samples.push(await request(false, adjacent));
  running = false;
  quiet.ms = performance.now() - start;
  await Promise.all(clients);
  busy.ms = performance.now() - start;
  return [warmup, waves, { name: "primeB", samples: [prime], ms: prime.elapsed }, busy, quiet];
}

const batches = count === "pressure" ? await pressure() : neighbors.length ? await alternate() : [
  await batch("first", 8, 8),
  await batch("warmup", 32, 8),
  await batch("read", +count, 8),
  await batch("mixed", +count, 8, 4),
  await batch("write", +count, 8, 1),
  await batch("serial", +count, 1),
];
agent.destroy();
console.log(JSON.stringify({ batches, writes }));
