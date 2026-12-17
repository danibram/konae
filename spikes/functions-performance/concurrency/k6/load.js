import http from "k6/http";
import exec from "k6/execution";
import { Counter, Trend } from "k6/metrics";
import { SharedArray } from "k6/data";

const apps = JSON.parse(open(__ENV.APPS_FILE));
const ports = JSON.parse(__ENV.PORTS);
const seconds = Number(__ENV.SECONDS_RUN);
const rate = Number(__ENV.RATE);
const clients = Number(__ENV.CLIENTS);
const valid = new Counter("valid");
const invalid = new Counter("invalid");
const wrong = new Counter("wrong_data");
const scenarios = {};
const thresholds = { invalid: ["count==0"], wrong_data: ["count==0"], valid: ["count>0"] };
const rows = new SharedArray("expected", () =>
  apps.flatMap((app, i) =>
    Array.from({ length: 49 }, (_, j) =>
      JSON.stringify(
        Array.from({ length: 20 }, (_, n) => ({
          id: "seed-" + String(n).padStart(4, "0"),
          value:
            "app" +
            i +
            "-" +
            String(j).padStart(2, "0") +
            "-" +
            String(n).padStart(4, "0") +
            "-" +
            "a".repeat(96),
        })),
      ),
    ),
  ),
);
function split(tag) {
  thresholds["http_req_duration{" + tag + "}"] = ["p(95)>=0"];
  thresholds["valid{" + tag + "}"] = ["count>0"];
  thresholds["invalid{" + tag + "}"] = ["count==0"];
}
for (let i = 0; i < apps.length; i++) {
  const background = __ENV.MIXED === "1" && i >= 2;
  const fixedVUs = __ENV.BENCH_RATE_CHECK === "1" ? 96 : __ENV.SHARING === "1" ? 64 : 0;
  scenarios["app" + i] = {
    ...(rate || background
      ? {
          executor: "constant-arrival-rate",
          rate: background ? 100 : rate / apps.length,
          timeUnit: "1s",
          preAllocatedVUs: background ? 16 : fixedVUs || 16,
          maxVUs: background ? 16 : fixedVUs || 32,
        }
      : { executor: "constant-vus", vus: clients }),
    duration: seconds + "s",
    gracefulStop: "5s",
  };
  split("app:" + i);
}
for (const scope of ["public", "member"]) split("scope:" + scope);
for (let w = 0; w < Math.ceil(seconds / 30); w++) split("window:" + w);
for (const status of [0, 401, 403, 429, 500, 502, 503, 504])
  thresholds["invalid{code:" + status + "}"] = ["count==0"];
export const options = {
  scenarios,
  thresholds,
  summaryTrendStats: ["avg", "med", "p(95)", "p(99)", "max"],
  systemTags: ["method", "name", "scenario", "status", "expected_response"],
};
const profile = __ENV.WORKER_PHASES;
const stages = {
  drop: [
    "total", "linear", "scan", "restore", "table_scan", "table_zero",
    "accessible", "resident", "image", "scans", "regions", "table_scans", "table_regions",
  ],
  reply: [
    "decode", "parse", "resume", "stringify", "hono", "headers", "type",
    "encode", "finish", "validate", "buffer", "chunk",
  ],
  entry: [
    "entry", "decode", "adapter", "dispatch_parse", "request", "headers", "url",
    "method", "context", "clients", "handler", "action",
  ],
  trace: [
    "command", "load", "store", "instantiate", "input", "before_action",
    "exchange", "after_action", "finish", "output", "reply", "drop",
  ],
};
const phases = stages[profile]?.map((key) => new Trend("worker_" + key));
const cpuHeader = profile === "entry" || profile === "reply" ? "X-Entry-Ns" : "X-Worker-Cpu-Ns";
const samples = phases && new Counter("worker_samples");

function recordCpu(header) {
  const values = header?.split(",");
  if (values?.length !== phases.length || values.some((v) => !/^\d+$/.test(v))) return;
  values.forEach((value, i) => phases[i].add(Number(value) / 1000));
  samples.add(1);
}

let shown = false;
export default function () {
  const scenario = exec.scenario;
  const i = Number(scenario.name.slice(3));
  const n = scenario.iterationInTest;
  const app = apps[i];
  const j = n % 5 === 4 ? (Math.floor(n / 5) % 48) + 1 : 0;
  const scope = j ? "member" : "public";
  const window = Math.min(
    Math.floor((Date.now() - scenario.startTime) / 30000),
    Math.ceil(seconds / 30) - 1,
  );
  const tags = { app: String(i), scope, window: String(window), name: "records " + scope };
  const headers = {
    Host: app.host,
    Origin: "http://" + app.host,
    Accept: "application/json",
    "Sec-Fetch-Site": "same-origin",
    "X-Forwarded-For": "198.18." + (i * 8 + ((n >> 8) % 8)) + "." + (n % 256),
  };
  if (j) headers.Cookie = app.sessions[j - 1];
  const res = http.get("http://127.0.0.1:" + ports[i] + "/api/records/" + scope, {
    tags,
    headers,
    timeout: "5s",
    redirects: 0,
  });
  const mismatch = res.status === 200 && res.body !== rows[i * 49 + j];
  const ok = res.status === 200 && !mismatch;
  if (phases && ok) recordCpu(res.headers[cpuHeader]);
  valid.add(ok ? 1 : 0, tags);
  invalid.add(ok ? 0 : 1, { ...tags, code: String(res.status) });
  wrong.add(mismatch ? 1 : 0);
  if (!ok && !shown) {
    shown = true;
    console.error(i, scope, res.status, String(res.body).slice(0, 120));
  }
}
export function handleSummary(data) {
  return { [__ENV.REPORT]: JSON.stringify(data.metrics) };
}
