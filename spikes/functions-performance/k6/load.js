import http from "k6/http";
import exec from "k6/execution";
import { Counter } from "k6/metrics";

const config = JSON.parse(open(__ENV.CONFIG));
const { host, port, cookies, method, path, run, vus, seconds } = config;
const member = path.startsWith("/api/me/");
const data = path.endsWith("/data");
const correct = new Counter("correct");
const value = "v".repeat(200);

export const options = {
  vus, ...(seconds ? { duration: seconds + "s" } : { iterations: 16 }), gracefulStop: "5s", maxRedirects: 0,
  summaryTrendStats: ["med", "p(99)"],
};

function valid(body, id, account) {
  if (!data) return body === (method === "GET" ? '{"ok":true}' : '{"ok":true,"length":200}');
  if (method === "POST") return body === JSON.stringify({ ok: true, id });
  const result = JSON.parse(body);
  const scope = member ? account : "public";
  return result.ok === true && result.rows.length === (member ? 2 : 10) &&
    result.rows.every((row, i) => row.id === "seed-" + scope + "-" + i && row.value === value);
}

export default function () {
  const n = exec.scenario.iterationInTest;
  const account = n % cookies.length;
  const address = n % 8000;
  const id = "write-" + run + "-" + n;
  const headers = {
    Host: host, Origin: "http://" + host, Accept: "application/json",
    "X-Forwarded-For": "10.1." + (Math.floor(address / 256) % 256) + "." + (address % 256),
  };
  if (member) headers.Cookie = cookies[account];
  let body = null;
  if (method === "POST") {
    headers["Content-Type"] = "application/json";
    if (data) headers["Idempotency-Key"] = id;
    body = JSON.stringify({ id, value });
  }
  const response = http.request(method, "http://127.0.0.1:" + port + path, body, { headers, timeout: "5s" });
  correct.add(Number(response.status === 200 && valid(response.body, id, account)));
}

export function handleSummary({ metrics, state }) {
  const count = key => metrics[key]?.values.count || 0;
  return { stdout: JSON.stringify({
    requests: count("http_reqs"), iterations: count("iterations"), correct: count("correct"),
    dropped: count("dropped_iterations"), elapsed_ms: state.testRunDurationMs,
    median_ms: metrics.http_req_duration.values.med, p99_ms: metrics.http_req_duration.values["p(99)"],
  }) };
}
