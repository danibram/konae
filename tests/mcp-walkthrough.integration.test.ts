import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { McpClient, encodeBase64, type Transfer } from "../src/mcp/client";
import { signRoute } from "../src/lib/route-signature";
import { provideLocalAppDependencies } from "./local-app-deps";
import { Recorder, callTool, cli, renderDocument, startKernel, type KernelProcess, type ToolAnswer } from "./mcp-walkthrough";


const repo = path.resolve(import.meta.dir, "..");
const docPath = path.join(repo, "docs/mcp-walkthrough.md");
const base = Number(process.env.KONAE_WALKTHROUGH_PORT) || 19300 + Math.floor(Math.random() * 300) * 3;
const ports = { a: base, b: base + 1, dev: base + 2 };
const setupKey = "walkthrough-installation-key";
const setupKeyB = "walkthrough-second-installation-key";
const password = "walkthrough-agent-password";
const memberPassword = "walkthrough-member-password";
const secret = "walkthrough-orders-secret-0123";
const utcDay = () => new Date().toISOString().slice(0, 10);
const today = utcDay();

const APP_FILES: Record<string, string> = {
  "index.html": `<main>
  <h1>Orders</h1>
  <p><a href="about">About this app</a></p>
  <button id="claim">Claim the oldest open order</button>
  <ul id="orders"></ul>
</main>
`,
  "pages/about.html": `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>About Orders</title><link rel="stylesheet" href="styles.css"></head>
<body><main><h1>About</h1><p>Orders arrive from the shop's webhook. Members claim them.</p><p><a href="./index.html">Back</a></p></main></body>
</html>
`,
  "styles.css": "body { font: 16px system-ui; max-width: 48rem; margin: 3rem auto; padding: 1rem; }\n",
  "app.js": `const list = document.querySelector("#orders");
const user = await miniapp.auth.session();
if (user.role === "anonymous") await miniapp.auth.signIn();
async function show() {
  const orders = await miniapp.actions.call("orders.list");
  list.replaceChildren(...orders.map((order) =>
    Object.assign(document.createElement("li"), { textContent: \`\${order.external_id}: \${order.total} (\${order.status})\` })));
}
document.querySelector("#claim").addEventListener("click", async () => {
  const [open] = (await miniapp.actions.call("orders.list")).filter((order) => order.status === "open");
  if (!open) return;
  try { await miniapp.actions.call("orders.claim", { order: open.id }); } catch (error) { alert(error.message); }
  await show();
});
await show();
`,
  "schema.sql": `CREATE TABLE IF NOT EXISTS orders(
  id INTEGER PRIMARY KEY,
  external_id TEXT NOT NULL UNIQUE,
  total REAL NOT NULL,
  status TEXT NOT NULL DEFAULT 'open',
  claimed_by TEXT
);
`,
  "actions.json": JSON.stringify({
    version: 1,
    actions: {
      "orders.receive": {
        kind: "mutation", access: "anonymous",
        http: { method: "POST", path: "/hooks/orders", signature: { header: "X-Signature", secret: "orders_webhook" } },
        statement: "INSERT INTO orders (external_id, total) VALUES (?1, ?2) ON CONFLICT (external_id) DO NOTHING",
        bindings: [{ source: "input", key: "id", type: "string", maxLength: 64 }, { source: "input", key: "total", type: "number" }],
        signal: { name: "order.received", properties: ["id"] },
      },
      "orders.feed": {
        kind: "query", access: "anonymous",
        http: { method: "GET", path: "/api/orders", callers: ["key"] },
        statement: "SELECT id, external_id, total, status FROM orders WHERE (?1 IS NULL OR id > ?1) ORDER BY id LIMIT 100",
        bindings: [{ source: "input", key: "after", type: "number", nullable: true }],
      },
      "orders.list": {
        kind: "query", access: "authenticated",
        statement: "SELECT id, external_id, total, status FROM orders ORDER BY id LIMIT 50",
        bindings: [],
      },
      "orders.claim": {
        kind: "mutation", access: "authenticated",
        guard: "This order is already claimed.",
        statement: "UPDATE orders SET status = 'claimed', claimed_by = ?2 WHERE id = ?1 AND status = 'open'",
        bindings: [{ source: "input", key: "order", type: "number" }, { source: "actor", field: "id" }],
        signal: { name: "order.claimed", properties: ["order", "actor"] } } } }, null, 2) + "\n" };

const r = new Recorder();
let root = "";
let a: KernelProcess;
let b: KernelProcess | undefined;
const s: Record<string, any> = {};
const app = () => path.join(root, "orders");
const shownPort: Record<number, number> = {};

function shownCommand(args: string[], env: Record<string, string> = {}) {
  return [...Object.entries(env).map(([key, value]) => `${key}=${value}`), "bun run konae --", ...args].join(" ");
}

async function run(args: string[], env: Record<string, string> = {}, shownEnv = env) {
  const result = await cli(args, env);
  r.add("sh", shownCommand(args, shownEnv));
  const output = ["build", "publish"].includes(args[0])
    ? result.output.trim().split(/\r?\n/).filter((line) => line.trim()).at(-1) : result.output || "(no output)";
  r.add("text", output || "(no output)");
  return result;
}

function answerBlock(answer: ToolAnswer, pick?: (value: any) => unknown) {
  return answer.result !== undefined ? { result: pick ? pick(answer.result) : answer.result } : answer;
}

async function tool(name: string, args: object = {}, options: { token?: string; kernel?: KernelProcess; pick?: (value: any) => unknown } = {}): Promise<ToolAnswer> {
  const kernel = options.kernel ?? a;
  const answer = await callTool(`${kernel.url}/mcp`, { authorization: `Bearer ${options.token ?? s.token}` }, name, args);
  r.json({ name, arguments: args });
  r.json(answerBlock(answer, options.pick));
  return answer;
}

async function runtimeTool(hostname: string, cookie: string | undefined, name: string, args: object = {}, kernel = a) {
  const answer = await callTool(`${kernel.url}/_konae/mcp`, { host: hostname, ...(cookie ? { cookie } : {}) }, name, args);
  r.json({ name, arguments: args });
  r.json(answerBlock(answer));
  return answer;
}

async function http(method: string, kernel: { url: string; port: number }, route: string, init: { host?: string; headers?: Record<string, string>; shownHeaders?: Record<string, string>; body?: string } = {}) {
  const response = await fetch(`${kernel.url}${route}`, { method, headers: { ...(init.host ? { host: init.host } : {}), ...init.headers }, body: init.body, redirect: "manual" });
  const shownUrl = `http://${init.host ?? "localhost"}:${shownPort[kernel.port]}${route}`;
  const headers = Object.entries(init.shownHeaders ?? init.headers ?? {}).map(([key, value]) => ` -H '${key}: ${value}'`).join("");
  r.add("sh", `curl -i${method === "GET" ? "" : ` -X ${method}`} '${shownUrl}'${headers}${init.body ? ` --data '${init.body}'` : ""}`);
  const type = response.headers.get("content-type") ?? "";
  const text = await response.text();
  const lines = [`HTTP ${response.status}`];
  for (const header of ["location", "content-type", "retry-after"]) if (response.headers.get(header)) lines.push(`${header}: ${response.headers.get(header)}`);
  if (type.includes("json")) lines.push("", text);
  r.add("text", lines.join("\n"));
  return { response, text };
}

beforeAll(async () => {
  const build = Bun.spawn(["cargo", "build", "--offline", "--manifest-path", path.join(repo, "kernel-rs/Cargo.toml")], { stdout: "ignore", stderr: "inherit" });
  expect(await build.exited).toBe(0);
  root = await mkdtemp(path.join(tmpdir(), "konae-walkthrough-"));
  await mkdir(app());
  a = await startKernel(ports.a, path.join(root, "kernel-a"), setupKey);
  Object.assign(shownPort, { [ports.a]: 4173, [ports.b]: 4174, [ports.dev]: 8796 });
  r.name(root, "/tmp");
  for (const [port, shown] of Object.entries(shownPort)) {
    r.name(`http://127.0.0.1:${port}`, `http://localhost:${shown}`);
    r.name(`127.0.0.1:${port}`, `localhost:${shown}`);
    r.name(`localhost:${port}`, `localhost:${shown}`);
  }
  r.name(today, "<today>");
}, 300_000);

afterAll(async () => {
  for (const kernel of [a, b]) if (kernel) { kernel.child.kill(); await kernel.child.exited; }
  if (root) await rm(root, { recursive: true, force: true });
});

describe("the MCP walkthrough", () => {
  test("1. an Agent Credential from an invitation code", async () => {
    r.step("operator");
    const first = await cli(["login", "--dir", path.join(root, "operator"), "--url", a.url], { KONAE_EMAIL: "operator@walkthrough.test", KONAE_PASSWORD: password, KONAE_SETUP_KEY: setupKey });
    expect(first.code).toBe(0);
    a.child.kill();
    await a.child.exited;
    const issued = Bun.spawnSync([path.join(repo, "kernel-rs/target/debug/konae"), "owner-code-create", "--note", "Walkthrough agent"], { env: { PATH: process.env.PATH ?? "", KONAE_DATA_DIR: a.data } });
    expect(issued.exitCode, issued.stderr.toString()).toBe(0);
    a = await startKernel(a.port, a.data, setupKey);
    const printed = issued.stdout.toString().trim();
    s.code = printed.match(/shown once: (\S+)/)![1];
    r.name(s.code, "<invitation code>");
    r.name(printed.match(/ID: (\S+)/)![1], "<code id>");
    r.name(printed.match(/Expires: (.+)/)![1], "<expiry>");
    r.add("sh", "konae owner-code-create --note 'Walkthrough agent'");
    r.add("text", printed);

    r.step("login");
    const login = await run(["login", "--dir", app(), "--url", a.url, "--manage-users", "--export-data"], { KONAE_EMAIL: "agent@walkthrough.test", KONAE_PASSWORD: password, KONAE_INVITATION_CODE: s.code });
    expect(login.code).toBe(0);
    s.token = JSON.parse(await readFile(path.join(app(), ".konae/credentials.json"), "utf8")).token;

    r.step("session");
    const session = await tool("session_inspect");
    r.name((session.result as any).ownerId, "<owner id>");
    expect((session.result as any).scopes).toEqual(["read", "write", "publish", "manage_users", "export_data"]);
    expect((session.result as any).can).toEqual({
      read: true,
      write: true,
      publish: true,
      manage_users: true,
      export_data: true,
      createTokens: false,
      projectBuild: true, projectBuildCancel: true, projectBuildRead: true, projectBuildReview: true, projectDependenciesEdit: true });
  }, 60_000);

  test("2. platform_describe and platform_guide", async () => {
    r.step("describe");
    const described = await tool("platform_describe");
    expect((described.result as any).guideTopics).toEqual(["rules", "pieces", "design", "credentials", "development", "actions", "sdk", "publishing", "users", "portability", "refusals"]);
    expect((described.result as any).yardstick).toContain("take it to another machine");
    const rules = await callTool(`${a.url}/mcp`, { authorization: `Bearer ${s.token}` }, "platform_guide", { topic: "rules" });
    expect((rules.result as any).readBack.map.release_apply).toBe("release_read");
    expect((rules.result as any).firstRun.mcp).toHaveLength(3);
    const design = await callTool(`${a.url}/mcp`, { authorization: `Bearer ${s.token}` }, "platform_guide", { topic: "design" });
    const choices = (design.result as { choices: { designSystem: string }[] }).choices;
    expect(choices.map((choice) => choice.designSystem).slice(0, 2)).toEqual(["neutral", "refugio"]);
    r.step("guide");
    await tool("platform_guide", { topic: "credentials" });
  });

  test("3. an OAuth credential for a throwaway client", async () => {
    r.step("oauth-register");
    const registration = await http("POST", a, "/oauth/register", { headers: { "content-type": "application/json" }, body: JSON.stringify({ client_name: "Walkthrough agent", redirect_uris: ["https://agent.example/callback"] }) });
    const client = JSON.parse(registration.text);
    r.name(client.client_id, "<client id>");
    const verifier = "walkthrough-verifier-0123456789-0123456789-0123456789";
    const challenge = Buffer.from(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier)))).toString("base64url");
    r.name(challenge, "<code challenge>");
    const args = { client_id: client.client_id, redirect_uri: "https://agent.example/callback", response_type: "code", code_challenge_method: "S256", code_challenge: challenge, scope: "read write publish manage_users", resource: `${a.url}/mcp`, state: "walkthrough" };

    r.step("oauth-authorize");
    await http("GET", a, `/oauth/authorize?${new URLSearchParams(args)}`);
    const signIn = await fetch(`${a.url}/_konae/owner/login`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ email: "agent@walkthrough.test", password }) });
    const cookie = signIn.headers.get("set-cookie")!.split(";")[0];
    r.name(cookie.split("=")[1], "<owner session>");
    const page = await (await fetch(`${a.url}/oauth/authorize?${new URLSearchParams(args)}`, { headers: { cookie } })).text();
    const csrf = page.match(/name=csrf value="([^"]+)"/)![1];
    r.name(csrf, "<csrf>");
    const consent = page.match(/<h1>.*?<\/dl>/)![0]
      .replace(/<\/dt>/g, ": ").replace(/<small>/g, "\n").replace(/<\/code><span>/g, "</code>: ")
      .replace(/<\/(h1|p|div|li|small)>/g, "\n").replace(/<[^>]+>/g, "").replace(/ +\n/g, "\n").replace(/\n+/g, "\n");
    r.add("text", consent.trim());
    const approved = await fetch(`${a.url}/oauth/authorize`, { method: "POST", redirect: "manual", headers: { cookie, "content-type": "application/x-www-form-urlencoded" }, body: new URLSearchParams({ ...args, csrf }) });
    const back = new URL(approved.headers.get("location")!);
    r.name(back.searchParams.get("code"), "<authorization code>");
    r.add("sh", "curl -i -X POST 'http://localhost:4173/oauth/authorize' -H 'cookie: konae_owner_session=<owner session>' --data '<the same parameters>&csrf=<csrf>'");
    r.add("text", `HTTP ${approved.status}\nlocation: ${approved.headers.get("location")}`);

    r.step("oauth-token");
    const exchanged = await http("POST", a, "/oauth/token", { headers: { "content-type": "application/x-www-form-urlencoded" }, body: new URLSearchParams({ grant_type: "authorization_code", client_id: client.client_id, redirect_uri: args.redirect_uri, code: back.searchParams.get("code")!, resource: args.resource, code_verifier: verifier }).toString() });
    s.oauth = JSON.parse(exchanged.text).access_token;
    const session = await tool("session_inspect", {}, { token: s.oauth });
    expect((session.result as any).scopes).toEqual(["read", "write", "publish", "manage_users"]);

    r.step("oauth-scope");
    const refused = await http("GET", a, `/oauth/authorize?${new URLSearchParams({ ...args, scope: "read export_data" })}`, { headers: { cookie }, shownHeaders: { cookie: "konae_owner_session=<owner session>" } });
    expect(JSON.parse(refused.text).error_description).toBe("Invalid scope. Request one or more of read, write, publish and manage_users, separated by spaces. Only a client that redirects to this machine, such as konae login --browser --export-data, may ask for export_data.");
  }, 60_000);

  test("4. init", async () => {
    r.step("init");
    const config = async () => JSON.parse(await readFile(path.join(app(), "konae.json"), "utf8"));
    const init = await cli(["init", "--dir", app(), "--name", "Orders"]);
    expect(init.code).toBe(0);
    s.projectId = (await config()).id;
    r.name(s.projectId, "<project id>");
    r.add("sh", shownCommand(["init", "--dir", app(), "--name", "Orders"]));
    r.add("text", init.output);
    r.add("sh", "cat /tmp/orders/konae.json");
    r.add("json", JSON.stringify(await config(), null, 2));
    r.add("sh", "ls /tmp/orders /tmp/orders/app");
    r.add("text", [...(await readdir(app())).filter((name) => !name.startsWith(".") && name !== "node_modules").sort(), "", ...(await readdir(path.join(app(), "app"))).sort()].join("\n"));
    await provideLocalAppDependencies(app());
  }, 60_000);

  test("5. dev", async () => {
    r.step("dev");
    const child = Bun.spawn([process.execPath, path.join(repo, "scripts/konae.ts"), "dev", "--dir", app(), "--port", String(ports.dev)], {
      cwd: repo, env: Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("KONAE_"))) as Record<string, string>, stdout: "pipe", stderr: "ignore",
    });
    try {
      const reader = child.stdout.getReader();
      let printed = "";
      const deadline = Date.now() + 240_000;
      while (!/http:\/\/\S+\.localhost:\d+/.test(printed) && Date.now() < deadline) {
        const { value, done } = await reader.read();
        if (done) break;
        printed += new TextDecoder().decode(value);
      }
      const url = printed.match(/http:\/\/(\S+\.localhost):\d+/)!;
      r.add("sh", shownCommand(["dev", "--dir", app(), "--port", "8796"]));
      r.add("text", printed.trim().split("\n").filter((line) => line.includes(".localhost:")).join("\n"));
      const { response } = await http("GET", { url: `http://127.0.0.1:${ports.dev}`, port: ports.dev }, "/", { host: url[1] });
      expect(response.status).toBe(200);
      reader.releaseLock();
    } finally {
      child.kill();
      await child.exited;
    }
  }, 300_000);

  test("6. the app's files, and its Action Contract", async () => {
    r.step("files");
    for (const [name, text] of Object.entries(APP_FILES)) {
      await mkdir(path.dirname(path.join(app(), "app", name)), { recursive: true });
      await writeFile(path.join(app(), "app", name), text);
      r.add("sh", `cat /tmp/orders/app/${name}`);
      r.add(path.extname(name).slice(1), text);
    }
    r.step("contract");
    expect((await run(["contract", "--dir", app()])).code).toBe(0);
  });

  test("7. a signing secret, then publish with the policy konae.json names", async () => {
    const settingsPath = path.join(app(), "konae.json");
    const settings = JSON.parse(await readFile(settingsPath, "utf8"));
    settings.modules.http = { on: true };
    await writeFile(settingsPath, `${JSON.stringify(settings, null, 2)}\n`);
    r.step("http-module");
    r.add("json", JSON.stringify({ modules: { http: settings.modules.http } }, null, 2));
    r.step("publish-refused");
    expect((await run(["build", "--dir", app()])).code).toBe(0);
    const refused = await cli(["publish", "--dir", app()]);
    expect(refused.code).toBe(1);
    const refusal = "Action orders.receive signs with the secret orders_webhook, which is not set for this project. Set it with secret_set before publishing.";
    expect(refused.output.split(/\r?\n/).at(-1)).toBe(refusal);
    r.add("sh", shownCommand(["publish", "--dir", app()]));
    r.add("text", refusal);

    r.step("secret");
    await tool("secret_set", { projectId: s.projectId, name: "orders_webhook", value: secret });

    r.step("publish");
    expect((await run(["publish", "--dir", app()])).code).toBe(0);
    const receipt = JSON.parse(await readFile(path.join(app(), ".konae/published.json"), "utf8"));
    Object.assign(s, { deploymentId: receipt.id, hostname: receipt.hostname });
    expect(receipt.hostname).toBe("orders.localhost");
    const policy = await tool("project_inspect", { projectId: s.deploymentId }, { pick: (value) => value.deployment.signupPolicy });
    expect((policy.result as any).deployment.signupPolicy.mode).toBe("invitation");
    await http("GET", a, "/about", { host: s.hostname });
  }, 120_000);

  test("8. invite a member through MCP", async () => {
    r.step("invite-refused");
    const publisher = await run(["login", "--dir", path.join(root, "publisher"), "--url", a.url], { KONAE_EMAIL: "agent@walkthrough.test", KONAE_PASSWORD: password });
    expect(publisher.code).toBe(0);
    const publishOnly = JSON.parse(await readFile(path.join(root, "publisher/.konae/credentials.json"), "utf8")).token;
    const refused = await tool("app_invitations_create", { projectId: s.deploymentId, emails: ["member@walkthrough.test"], idempotencyKey: "walkthrough-invite-1" }, { token: publishOnly });
    expect(refused.error).toBe("Unknown tool or insufficient permission. app_invitations_create needs a credential with manage_users. Run konae login --browser --manage-users --url <installation URL> --dir <folder>, or use a token from token_create that includes it.");

    r.step("invite");
    await tool("mail_status", {}, { pick: (value) => ({ transport: value.transport, sending: value.sending }) });
    const invited = await tool("app_invitations_create", { projectId: s.deploymentId, emails: ["member@walkthrough.test"], idempotencyKey: "walkthrough-invite-1" });
    r.name((invited.result as any).results[0].invitationId, "<invitation id>");

    r.step("accept");
    let message: any;
    for (let attempt = 0; attempt < 50 && !message; attempt++) {
      const lines = (await readFile(path.join(a.data, "mailbox.jsonl"), "utf8").catch(() => "")).split("\n");
      message = lines.flatMap((line) => { try { return [JSON.parse(line)]; } catch { return []; } }).findLast((entry: any) => entry.to === "member@walkthrough.test");
      if (!message) await Bun.sleep(100);
    }
    const token = new URL(message.link).hash.replace("#invitation=", "");
    r.name(token, "<invitation token>");
    r.name(a.data, "/tmp/kernel-a");
    r.add("sh", "tail -n 1 /tmp/kernel-a/mailbox.jsonl");
    r.add("json", JSON.stringify(message));
    await http("POST", a, "/_konae/auth/invitation", { host: s.hostname, headers: { "content-type": "application/json" }, body: JSON.stringify({ token }) });
    const accepted = await http("POST", a, "/_konae/auth/accept", { host: s.hostname, headers: { "content-type": "application/json" }, body: JSON.stringify({ token, password: memberPassword }) });
    expect(accepted.response.status).toBe(200);
    s.cookie = accepted.response.headers.get("set-cookie")!.split(";")[0];
    s.session = s.cookie.split("=")[1];
    r.name(s.session, "<app session>");
    r.name(JSON.parse(accepted.text).result.user.userId, "<member id>");
    r.add("text", `set-cookie: ${s.cookie}; ...`);
  }, 60_000);

  test("9. the member's calls: the second page, a signed route, a guarded mutation and a private file", async () => {
    r.step("runtime");
    await runtimeTool(s.hostname, s.cookie, "auth_session");
    await runtimeTool(s.hostname, s.cookie, "actions_invoke", { name: "orders.list" });
    const shownCookie = { cookie: "konae_app_session=<app session>" };
    expect((await http("GET", a, "/about", { host: s.hostname, headers: { cookie: s.cookie }, shownHeaders: shownCookie })).response.status).toBe(200);
    expect((await http("GET", a, "/missing", { host: s.hostname, headers: { cookie: s.cookie }, shownHeaders: shownCookie })).response.status).toBe(404);

    r.step("signed-route");
    const body = JSON.stringify({ id: "A-1", total: 12 });
    const signature = await signRoute(secret, { method: "POST", path: "/hooks/orders", body }, Math.floor(Date.now() / 1000), "walkthrough-nonce-1");
    r.name(signature.match(/v1=([0-9a-f]+)/)![1], "<hmac>");
    expect((await http("POST", a, "/hooks/orders", { host: s.hostname, headers: { "content-type": "application/json", "x-signature": signature }, body })).response.status).toBe(200);
    expect((await http("POST", a, "/hooks/orders", { host: s.hostname, headers: { "content-type": "application/json", "x-signature": signature }, body })).response.status).toBe(409);
    expect((await http("POST", a, "/hooks/orders", { host: s.hostname, headers: { "content-type": "application/json" }, body })).response.status).toBe(401);

    r.step("guard");
    await runtimeTool(s.hostname, s.cookie, "actions_invoke", { name: "orders.claim", input: { order: 1 } });
    const again = await runtimeTool(s.hostname, s.cookie, "actions_invoke", { name: "orders.claim", input: { order: 1 } });
    expect(again.refused).toBe("This order is already claimed.");

    r.step("file");
    const beforeFiles = await tool("modules_read", { projectId: s.deploymentId }, { pick: (value) => ({ files: value.modules.files }) });
    await tool("module_set", { projectId: s.deploymentId, module: "files", on: true, expected: (beforeFiles.result as any).modules.files.state });
    await tool("modules_read", { projectId: s.deploymentId }, { pick: (value) => ({ files: value.modules.files }) });
    const bytes = new TextEncoder().encode("Invoice A-1: 12.00\n");
    const sha256 = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
    const begun = await runtimeTool(s.hostname, s.cookie, "transfer_begin", { size: bytes.length, sha256 });
    const transferId = (begun.result as any).transferId;
    r.name(transferId, "<transfer id>");
    await runtimeTool(s.hostname, s.cookie, "transfer_write", { transferId, offset: 0, data: encodeBase64(bytes) });
    await runtimeTool(s.hostname, s.cookie, "transfer_complete", { transferId });
    const stored = await runtimeTool(s.hostname, s.cookie, "files_upload", { transferId, name: "invoice-a1.txt", type: "text/plain" });
    s.fileId = (stored.result as any).id;
    r.name(s.fileId, "<file id>");
    expect((await http("GET", a, `/_konae/files/${s.fileId}`, { host: s.hostname, headers: { cookie: s.cookie }, shownHeaders: shownCookie })).response.status).toBe(200);
    expect((await http("GET", a, `/_konae/files/${s.fileId}`, { host: s.hostname })).response.status).toBe(401);
  }, 60_000);

  test("10. an API key for the feed route", async () => {
    r.step("key");
    const created = await tool("api_keys_create", { projectId: s.deploymentId, name: "Accounting export", actions: ["orders.feed"], files: [] });
    s.key = (created.result as any).key;
    r.name((created.result as any).keyId, "<key id>");
    expect((await http("GET", a, "/api/orders", { host: s.hostname, headers: { authorization: `Bearer ${s.key}` }, shownHeaders: { authorization: "Bearer <api key>" } })).response.status).toBe(200);
    expect((await http("GET", a, "/api/orders", { host: s.hostname })).response.status).toBe(401);
    expect((await http("GET", a, `/_konae/files/${s.fileId}`, { host: s.hostname, headers: { authorization: `Bearer ${s.key}` }, shownHeaders: { authorization: "Bearer <api key>" } })).response.status).toBe(404);
  }, 60_000);

  test("11. conform", async () => {
    r.step("conform");
    const result = await cli(["conform", "--url", `http://${s.hostname}:${ports.a}`, "--contract", path.join(app(), "action-contract.json"), "--token", s.session, "--key", s.key, "--secret", `orders_webhook=${secret}`]);
    r.add("sh", shownCommand(["conform", "--url", `http://${s.hostname}:${ports.a}`, "--contract", "/tmp/orders/action-contract.json", "--token", "<app session>", "--key", "<api key>", "--secret", "orders_webhook=<secret>"]));
    r.add("text", result.output);
    expect(result.code).toBe(0);
  }, 120_000);

  test("12. Usage and Signals", async () => {
    r.step("usage");
    const readDay = utcDay();
    r.name(readDay, "<today>");
    await tool("usage_summary", { projectId: s.deploymentId, from: today, to: readDay }, { pick: (value) => ({ from: value.usage.from, to: value.usage.to, totals: value.usage.totals }) });
    r.step("signals");
    const signals = await tool("signals_read", { projectId: s.deploymentId });
    const generated = (signals.result as any).signals.find((signal: any) => signal.name === "order.received" && signal.properties.id !== "A-1");
    r.name(generated?.properties.id, "<conform order>");
  }, 60_000);

  test("13. export the package, import it on a second Kernel", async () => {
    r.step("export-refused");
    const refused = await tool("project_export", { projectId: s.deploymentId }, { token: s.oauth });
    expect(refused.error).toBe("Unknown tool or insufficient permission. project_export needs a credential with export_data. Run konae login --browser --export-data --url <installation URL> --dir <folder>, or use a token from token_create that includes it.");

    r.step("export");
    const exported = await tool("project_export", { projectId: s.deploymentId }, {
      pick: (value: { folder: Transfer }) => ({...value, folder: {...value.folder, size: "<folder size in bytes>" } }) });
    const result = exported.result as { manifest: any; downloads: Record<string, Transfer>; folder: Transfer };
    r.name(result.manifest.packageId, "<package id>");
    r.name(result.folder.transferId, "<folder download>");
    r.name(result.folder.sha256, "<folder sha256>");
    r.name(result.manifest.artifactVersion, "<artifact version>");
    for (const [name, transfer] of Object.entries(result.downloads)) r.name(transfer.transferId, `<${name} download>`);
    const first = await callTool(`${a.url}/mcp`, { authorization: `Bearer ${s.token}` }, "transfer_read", { transferId: result.downloads.identity.transferId, offset: 0 });
    r.json({ name: "transfer_read", arguments: { transferId: result.downloads.identity.transferId, offset: 0 } });
    r.json({ result: { ...(first.result as object), data: `<base64 of the first ${(first.result as any).nextOffset} bytes>` } });
    const source = new McpClient(`${a.url}/mcp`, { token: s.token });
    const components: Record<string, Uint8Array> = {};
    for (const [name, transfer] of Object.entries(result.downloads)) components[name] = await source.download(transfer);
    const folder = await source.download(result.folder);
    expect(folder.byteLength).toBeGreaterThan(0);

    r.step("second-kernel");
    b = await startKernel(ports.b, path.join(root, "kernel-b"), setupKeyB);
    const destination = path.join(root, "orders-b");
    expect((await run(["login", "--dir", destination, "--url", b.url, "--manage-users"], { KONAE_EMAIL: "agent@walkthrough.test", KONAE_PASSWORD: password, KONAE_SETUP_KEY: setupKeyB })).code).toBe(0);
    s.tokenB = JSON.parse(await readFile(path.join(destination, ".konae/credentials.json"), "utf8")).token;
    const manifest = { version: 1, visibility: "private" };
    await tool("project_create", { projectId: s.projectId, name: "Orders", slug: "orders", manifest }, { token: s.tokenB, kernel: b, pick: (value) => ({ id: value.id, name: value.name, slug: value.slug }) });
    await tool("secret_set", { projectId: s.projectId, name: "orders_webhook", value: secret }, { token: s.tokenB, kernel: b });

    r.step("import-upload");
    const client = new McpClient(`${b.url}/mcp`, { token: s.tokenB });
    const uploads: Record<string, string> = {};
    for (const [name, bytes] of Object.entries(components)) {
      if (name !== "database") {
        uploads[name] = (await client.upload(bytes, s.projectId, name)).transferId;
        r.name(uploads[name], `<${name} upload>`);
        continue;
      }
      const sha256 = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
      const begun = await tool("transfer_begin", { size: bytes.length, sha256, projectId: s.projectId, component: name }, { token: s.tokenB, kernel: b });
      uploads[name] = (begun.result as any).transferId;
      r.name(uploads[name], `<${name} upload>`);
      const chunkBytes = (begun.result as any).chunkBytes as number;
      for (let offset = 0; offset < bytes.length; offset += chunkBytes) {
        const written = await client.call<object>("transfer_write", { transferId: uploads[name], offset, data: encodeBase64(bytes.subarray(offset, offset + chunkBytes)) });
        if (offset === 0) {
          r.json({ name: "transfer_write", arguments: { transferId: uploads[name], offset: 0, data: `<base64 of up to ${chunkBytes} bytes from offset 0>` } });
          r.json({ result: written });
        }
      }
      await tool("transfer_complete", { transferId: uploads[name] }, { token: s.tokenB, kernel: b });
    }
    expect(Object.keys(uploads).sort()).toEqual(["database", "files", "identity", "usage"]);

    r.step("import-release");
    expect((await run(["build", "--dir", app()])).code).toBe(0);
    const dist = path.join(app(), "dist");
    const builtFiles: Record<string, string> = {};
    for (const name of await readdir(dist, { recursive: true })) {
      if ((await stat(path.join(dist, name))).isFile()) builtFiles[name.split(path.sep).join("/")] = await readFile(path.join(dist, name), "utf8");
    }
    const artifact = { version: 1, entrypoint: "index.html", files: builtFiles };
    const payload = { project: { id: s.projectId, name: "Orders", slug: "orders", manifest, files: APP_FILES }, visibility: "private", artifact, initialPackage: { manifest: result.manifest, components: uploads } };
    r.add("json", JSON.stringify({ ...payload, project: { ...payload.project, files: "<path: text of every source file>" }, artifact: "<version 1, entrypoint index.html, and the text of every file in dist/>", initialPackage: { manifest: "<the manifest project_export returned>", components: uploads } }, null, 2));
    const release = await client.upload(new TextEncoder().encode(JSON.stringify(payload)), s.projectId);
    r.name(release.transferId, "<release upload>");
    const plan = await tool("release_plan", { transferId: release.transferId, observedSourcesRevision: 0 }, { token: s.tokenB, kernel: b });
    r.name((plan.result as any).planId, "<plan id>");
    const applied = await tool("release_apply", { planId: (plan.result as any).planId }, { token: s.tokenB, kernel: b, pick: (value) => ({ id: value.id, hostname: value.hostname, url: value.url, signupPolicy: value.signupPolicy }) });
    Object.assign(s, { deploymentB: (applied.result as any).id, hostnameB: (applied.result as any).hostname });
    expect(s.hostnameB).toBe("orders.localhost");
    for (const id of [...Object.values(uploads), release.transferId]) await client.cancel(id).catch(() => {});

    r.step("import-check");
    const signIn = await http("POST", b, "/_konae/auth/login", { host: s.hostnameB, headers: { "content-type": "application/json" }, body: JSON.stringify({ email: "member@walkthrough.test", password: memberPassword }) });
    expect(signIn.response.status).toBe(200);
    const cookie = signIn.response.headers.get("set-cookie")!.split(";")[0];
    r.name(cookie.split("=")[1], "<destination app session>");
    const listed = await runtimeTool(s.hostnameB, cookie, "actions_invoke", { name: "orders.list" }, b);
    expect((listed.result as any[]).map((row) => row.external_id)).toContain("A-1");
    const keys = await tool("api_keys_list", { projectId: s.deploymentB }, { token: s.tokenB, kernel: b });
    expect((keys.result as any).keys[0].revokedReason).toBe("import");
  }, 180_000);

  test("docs/mcp-walkthrough.md shows what this run recorded", async () => {
    const document = await readFile(docPath, "utf8");
    const rendered = renderDocument(document, r);
    if (process.env.KONAE_WALKTHROUGH_WRITE) await writeFile(docPath, rendered);
    else expect(rendered, "Run with KONAE_WALKTHROUGH_WRITE=1 to record the new answers, then review the diff.").toBe(document);
  });
});
