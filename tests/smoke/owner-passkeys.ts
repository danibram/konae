import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chromium } from "playwright";
import { kernelBinary, password, release, startKernel } from "../kernel-harness";

const email = "owner@passkeys.test";
const port = 20200 + Math.floor(Math.random() * 200);
const origin = `http://localhost:${port}`;

function storageEnv(): Record<string, string> {
  const endpoint = process.env.KONAE_TEST_S3_ENDPOINT;
  if (!endpoint) return {};
  assert.equal(new URL(endpoint).hostname, "127.0.0.1");
  const env: Record<string, string> = {
    RUST_MIN_STACK: "16777216",
    KONAE_STORAGE_BOOTSTRAP: "1",
    KONAE_STORAGE_SECRET: "disposable owner passkey test storage secret",
    KONAE_S3_PATH_STYLE: "1",
  };
  for (const key of ["ENDPOINT", "BUCKET", "ACCESS_KEY", "SECRET_KEY"]) {
    const value = process.env["KONAE_TEST_S3_" + key];
    assert.ok(value);
    env["KONAE_STORAGE_S3_" + key] = env["KONAE_S3_" + key] = value;
  }
  return env;
}

const storage = storageEnv();
const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
const data = await mkdtemp(join(tmpdir(), "konae-passkey-"));
const kernel = await startKernel({
  port,
  data,
  setupKey: "local-development-key",
  ownerEmail: email,
  env: { ...storage, KONAE_PUBLIC_ORIGIN: `http://localhost:${port + 1}`, KONAE_EDITOR_PORT: String(port) },
});
try {
  const second = await fetch(kernel.url + "/_konae/owner/signup", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ email: "second@passkeys.test", password, setupKey: kernel.env.KONAE_SETUP_KEY }),
  });
  assert.equal(second.status, 200);
  const page = await browser.newPage();
  page.setDefaultTimeout(20000);
  page.on("pageerror", (e) => console.error(e.message));
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
  await kernel.owner.call("project_create", { projectId: "demo_app", name: "Published" });
  await kernel.owner.call("project_create", { projectId: "draft_app", name: "Draft" });
  await release(
    kernel.owner,
    {
      project: {
        id: "demo_app",
        name: "Published",
        slug: "published",
        manifest: { version: 1, visibility: "public" },
        files: {
          "schema.sql": "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY);",
          "actions.json": '{"version":1,"actions":{}}',
        },
      },
      visibility: "public",
      artifact: { version: 1, entrypoint: "index.html", files: { "index.html": "<main>Notes</main>" } },
    },
    "demo_app",
  );
  await page.goto(origin + "/_konae/owner/login");
  const post = (action: string, extra = {}) =>
    page.request.post(origin + "/_konae/owner/account-passkeys", {
      data: { action },
      headers: { origin, ...extra },
    });
  const clickAndWait = async (selector: string, action: string) => {
    const reply = page.waitForResponse(
      (r) => r.url().endsWith("/account-passkeys") && r.request().postDataJSON().action === action,
    );
    await page.locator(selector).click();
    return reply;
  };
  await page.fill("#auth input[name=email]", email);
  await page.fill("#auth input[name=password]", password);
  await page.click("#auth-submit");
  await page.locator("#first-owner").waitFor();
  assert.equal((await post("dashboard")).status(), 403);
  await page.click("#add-key");
  await page.fill("#key-name", "Test laptop");
  await page.fill("#key-password", "incorrect-password");
  assert.equal((await clickAndWait("#key-save", "register")).status(), 401);
  await page.fill("#key-password", password);
  const added = await clickAndWait("#key-save", "save");
  assert.equal(added.status(), 200, await added.text());
  const { id } = await added.json();
  await page.getByText("Passkey added.", { exact: true }).waitFor();
  assert.equal(await page.isVisible("#installation"), true);
  assert.equal(await page.isVisible("#first-owner"), false);
  const secondCookie = second.headers.get("set-cookie")!.split(";")[0];
  const otherOwner = await fetch(origin + "/_konae/owner/account-passkeys", {
    method: "POST",
    headers: { origin, cookie: secondCookie, "content-type": "application/json" },
    body: JSON.stringify({ action: "list" }),
  });
  assert.deepEqual(await otherOwner.json(), { keys: [], firstKeyGrantsDashboard: false });
  assert.equal((await post("list", { origin: "https://another.test" })).status(), 403);
  assert.equal((await post("list", { authorization: "Bearer bogus" })).status(), 403);
  await page.click("#logout");
  await page.locator("#passkey-login").waitFor();
  const login = await clickAndWait("#passkey-login", "verify");
  assert.equal(login.status(), 200, await login.text());
  const replay = await page.request.post(login.url(), {
    headers: { origin },
    data: login.request().postDataJSON(),
  });
  assert.equal(replay.status(), 403);
  await page.locator("#passkeys li").waitFor();
  async function operator(action: "grant" | "revoke") {
    await kernel.stop();
    const cmd = Bun.spawnSync([kernelBinary, "owner-dashboard-" + action, email, id], { env: kernel.env });
    assert.equal(cmd.exitCode, 0, cmd.stderr.toString());
    await kernel.start();
    await page.reload();
    await page.locator("#passkeys li").waitFor();
  }
  const summary = await clickAndWait("#show-counts", "verify");
  assert.deepEqual(await summary.json(), { owners: 2, projects: 2, deployments: 1, databases: 1 });
  await page.locator("#counts").waitFor();
  assert.deepEqual(await page.locator("#counts dd").allTextContents(), ["2", "2", "1", "1"]);
  if (process.env.PASSKEY_PREVIEW) await page.screenshot({ path: process.env.PASSKEY_PREVIEW });
  await page.setViewportSize({ width: 360, height: 800 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  if (storage.KONAE_STORAGE_BOOTSTRAP) {
    await kernel.stop();
    delete kernel.env.KONAE_STORAGE_BOOTSTRAP;
    await kernel.start();
    await page.reload();
    await page.locator("#installation").waitFor();
  } else {
    await operator("revoke");
    assert.equal((await post("dashboard")).status(), 403);
    await operator("grant");
    assert.equal(await page.isVisible("#installation"), true);
  }
  await page.click("#passkeys button");
  await page.fill("#key-password", password);
  const removed = await clickAndWait("#key-save", "remove");
  assert.equal(removed.status(), 200);
  assert.deepEqual(await (await post("list")).json(), { keys: [], firstKeyGrantsDashboard: false });
  await page.click("#logout");
  assert.equal((await clickAndWait("#passkey-login", "verify")).status(), 403);
  const health = await fetch(kernel.url + "/_konae/health", { signal: AbortSignal.timeout(5000) });
  assert.equal((await health.json()).ok, true);
  await kernel.stop();
  const db = new Database(join(data, "konae.sqlite"), { readwrite: true, create: false });
  try {
    assert.deepEqual(
      db.query("SELECT tool FROM audit WHERE ok=1 AND tool IN ('owner_passkey_add','installation_counts','owner_passkey_remove') ORDER BY id").values(),
      [["owner_passkey_add"], ["installation_counts"], ["owner_passkey_remove"]],
    );
  } finally {
    db.close();
  }
  console.log("Owner passkey and installation counts smoke test passed.");
} finally {
  await browser.close();
  await kernel.stop();
  await rm(data, { recursive: true, force: true });
}
