import http from "node:http";
import { createWriteStream } from "node:fs";
import { once } from "node:events";
import { performance } from "node:perf_hooks";
import { setTimeout as sleep } from "node:timers/promises";
import { isDeepStrictEqual } from "node:util";

const [port, seconds, file, ...hosts] = process.argv.slice(2);
const agent = new http.Agent({ keepAlive: true, maxSockets: 64 });
const expected = hosts.map((_, app) => Array.from({ length: 20 }, (_, i) => ({
  id: "seed-" + String(i).padStart(4, "0"),
  value: "app-" + app + "-" + i + "-" + "a".repeat(96),
})));
const addresses = hosts.map(() => 0);
const completed = hosts.map(() => 0);
const failed = hosts.map(() => 0);
const output = createWriteStream(file);
output.write("app,start_us,delay_us,http_us,status\n");
let start;

function request(app, due, record = true) {
  const host = hosts[app];
  const address = addresses[app]++ % 1024;
  const sent = performance.now();
  return new Promise(resolve => {
    let finished = false;
    function done(status, at = performance.now()) {
      if (finished) return;
      finished = true;
      if (record) {
        const us = ms => Math.round(ms * 1000);
        output.write([app, us(sent - start), due === null ? 0 : us(Math.max(0, sent - due)),
          us(at - sent), status].join(",") + "\n");
        if (status === "ok") completed[app]++;
        else failed[app]++;
      }
      resolve(status);
    }
    const req = http.request({
      host: "127.0.0.1", port, agent, path: "/api/records/public",
      headers: { Host: host, Origin: "http://" + host,
        "X-Forwarded-For": "198.18." + (app * 4 + (address >> 8)) + "." + (address & 255) },
    }, res => {
      let body = "";
      res.setEncoding("utf8").on("data", chunk => body += chunk).on("error", () => done("body_error"));
      res.on("end", () => {
        const at = performance.now();
        try {
          const value = JSON.parse(body);
          if (res.statusCode === 200) {
            done(isDeepStrictEqual(value, expected[app]) ? "ok" : "bad_rows", at);
          } else {
            const code = String(value?.code || "").replace(/[^a-zA-Z0-9._-]/g, "");
            done(res.statusCode + "_" + code, at);
          }
        } catch { done("invalid_" + res.statusCode, at); }
      });
    });
    req.on("error", () => done("network_error")).setTimeout(10000, () => {
      done("timeout");
      req.destroy();
    });
    req.end();
  });
}

async function workload(duration, record) {
  const end = start + duration;
  async function continuous(i) {
    while (performance.now() < end) await request(i, null, record);
  }
  async function periodic(i, offset, interval, size) {
    const active = new Set();
    for (let due = start + offset; due < end; due += interval) {
      while (performance.now() < due) await sleep(Math.max(1, due - performance.now()));
      for (let n = 0; n < size; n++) {
        const task = request(i, due, record);
        active.add(task);
        task.then(() => active.delete(task));
      }
    }
    await Promise.all(active);
  }
  await Promise.all(hosts.flatMap((_, i) => {
    if (i < 2) return Array.from({ length: 4 }, () => continuous(i));
    if (i < 4) return [periodic(i, 10 + (i - 2) * 80, 160, 4)];
    return [periodic(i, 4 + (i - 4) * 25, 100, 1)];
  }));
}

for (const i of hosts.keys()) {
  const status = await request(i, null, false);
  if (status !== "ok") throw new Error("App " + i + " returned " + status);
}
start = performance.now();
await workload(5000, false);
console.log("ready");
await once(process.stdin, "data");
process.stdin.destroy();
start = performance.now();
const timer = setInterval(() => {
  console.log(JSON.stringify({ elapsed: performance.now() - start, completed, failed }));
}, 15000);
await workload(Number(seconds) * 1000, true);
clearInterval(timer);
const duration = performance.now() - start;
agent.destroy();
output.end();
await once(output, "finish");
console.log(JSON.stringify({ duration, completed, failed }));
