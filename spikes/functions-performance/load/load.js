// One k6 run sends one task to every app with a fixed number of clients per app, and checks each reply.
import http from "k6/http";
import exec from "k6/execution";
import { Counter, Trend } from "k6/metrics";

const apps = JSON.parse(open(__ENV.APPS_FILE));
const ports = JSON.parse(__ENV.PORTS);
const task = __ENV.TASK;
const rate = Number(__ENV.RATE || 0);
const clients = Number(__ENV.CLIENTS);
const correct = new Counter("correct");
const refused = new Counter("refused");
const failed = new Counter("failed");
const created = new Counter("created");
// Latency of correct replies only. Refusals are fast and would flatter the percentiles.
const okTime = new Trend("ok_time", true);

export const options = {
  discardResponseBodies: false,
  summaryTrendStats: ["med", "p(95)", "p(99)", "max"],
  scenarios: Object.fromEntries(apps.map((_, i) => ["app" + i, {
    ...(rate
      ? { executor: "constant-arrival-rate", rate: rate / apps.length, timeUnit: "1s", preAllocatedVUs: 64, maxVUs: 64 }
      : { executor: "constant-vus", vus: clients }),
    duration: __ENV.SECONDS + "s",
    gracefulStop: "5s",
  }])),
  thresholds: {
    ...Object.fromEntries(apps.map((_, i) => ["created{app:" + i + "}", ["count>=0"]])),
  },
  systemTags: ["status"],
};

const rowsOf = (app, account, count) => JSON.stringify(Array.from({ length: count }, (_, n) => ({
  id: "seed-" + String(n).padStart(4, "0"),
  value: `app${app}-${String(account).padStart(3, "0")}-${String(n).padStart(4, "0")}-` + "a".repeat(96),
})));
// Every VU keeps the replies it has already built.
const known = {};
const rows = (app, account, count) => (known[`${app}/${account}/${count}`] ??= rowsOf(app, account, count));

const lines = Array.from({ length: 60 }, (_, n) => ({
  sku: "ABCDEFG"[n % 7] + "01-" + n, quantity: (n % 5) + 1, cents: 100 + n * 7, note: "line " + n + " ".repeat(60),
}));
const order = JSON.stringify({ currency: "EUR", lines });
const orderTotal = lines.reduce((total, line) => total + line.quantity * line.cents, 0);
const orderReply = (() => {
  const groups = new Map();
  for (const { sku, quantity, cents } of lines) {
    const group = groups.get(sku.slice(0, 3)) ?? { family: sku.slice(0, 3), quantity: 0, cents: 0 };
    group.quantity += quantity;
    group.cents += quantity * cents;
    groups.set(group.family, group);
  }
  return JSON.stringify({ currency: "EUR", families: [...groups.values()].sort((a, b) => b.cents - a.cents), cents: orderTotal });
})();

const uuid = () => "xxxxxxxx-xxxx-4xxx-8xxx-xxxxxxxxxxxx".replace(/x/g, () => Math.floor(Math.random() * 16).toString(16));
const read = (i, account) => ({ path: "/api/records/" + (account ? "member" : "public"), account, reply: rows(i, account, 20) });
const write = (_i, account) => {
  const id = uuid();
  return { path: "/api/records/" + (account ? "member" : "public"), account, body: JSON.stringify({ id, value: "v".repeat(96) }),
    key: id, status: 201, reply: JSON.stringify({ id }) };
};
const account = (n, i) => (n % apps[i].sessions.length) + 1;
const requests = {
  hello: () => ({ path: "/api/hello", reply: '{"message":"Hello"}' }),
  "get-anonymous": (i) => read(i, 0),
  "get-authenticated": (i, n) => read(i, account(n, i)),
  "post-anonymous": (i) => write(i, 0),
  "post-authenticated": (i, n) => write(i, account(n, i)),
  wide: (i) => ({ path: "/api/wide", reply: rows(i, 0, 200) }),
  steps: () => ({ path: "/api/steps", reply: '{"first":"seed-0000","last":"seed-0255","total":256}' }),
  compute: () => ({ path: "/api/compute", reply: __ENV.COMPUTE_REPLY }),
  order: () => ({ path: "/api/order", body: order, reply: orderReply }),
  unauthorized: () => ({ path: "/api/records/member", status: 401 }),
  // Eight reads for every two writes, half of each with a session.
  mixed: (i, n) => (n % 10 < 8 ? read : write)(i, n % 2 ? account(n, i) : 0),
};
const next = requests[task];

let reported = false;
export default function () {
  const { name, iterationInTest: n } = exec.scenario;
  const i = Number(name.slice(3));
  const app = apps[i];
  const { path, account: session, body, key, status = 200, reply } = next(i, n);
  const headers = {
    Host: app.host, Origin: "http://" + app.host, Accept: "application/json", "Sec-Fetch-Site": "same-origin",
    // One address per request keeps the per-client limits of the Kernel out of the measurement.
    "X-Forwarded-For": `198.18.${(n >> 8) % 256}.${n % 256}`,
  };
  if (session) headers.Cookie = app.sessions[session - 1];
  if (body) headers["Content-Type"] = "application/json";
  if (key) headers["Idempotency-Key"] = key;
  const res = http.request(body ? "POST" : "GET", `http://127.0.0.1:${ports[i]}${path}`, body, { headers, timeout: "10s", redirects: 0, tags: { app: String(i) } });
  const ok = res.status === status && (reply === undefined || res.body === reply);
  if (ok) {
    correct.add(1);
    okTime.add(res.timings.duration);
    if (status === 201) created.add(1, { app: String(i) });
    return;
  }
  (res.status === 503 || res.status === 429 ? refused : failed).add(1);
  if (!reported && exec.vu.idInTest === 1) {
    reported = true;
    console.error(task, i, res.status, String(res.body).slice(0, 200));
  }
}
export function handleSummary(data) {
  return { [__ENV.REPORT]: JSON.stringify(data.metrics) };
}
