import { beforeAll, expect, test } from "bun:test";
import { chromium, type Page } from "playwright";
import { Database } from "bun:sqlite";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { appFetch, buildKernel, password, release, startKernel, type Kernel } from "./kernel-harness";

beforeAll(buildKernel, 300_000);

const files = { "index.html": "<!doctype html><title>Workspace</title><main>Workspace</main>", "notes.html": "<!doctype html><title>Notes</title><main>Notes</main>" };
const appPage = /<main>(Workspace|Notes)<\/main>/;
type User = { userId: string; email: string | null; state: string; passkeys: unknown[] };

async function withApp(name: string, access: { visibility: "public" | "private"; signInMethods: string[]; mode: string }, run: (app: Awaited<ReturnType<typeof publish>>) => Promise<void>) {
  const data = await mkdtemp(join(tmpdir(), `konae-${name}-`));
  const kernel = await startKernel({ data, port: 25500 + Math.floor(Math.random() * 400), setupKey: `${name}-setup-secret-value`, ownerEmail: `${name}@owner.test` });
  try {
    await run(await publish(kernel, data, name, access));
  } finally {
    await kernel.stop();
    await rm(data, { recursive: true, force: true });
  }
}

async function publish(kernel: Kernel, data: string, projectId: string, access: { visibility: "public" | "private"; signInMethods: string[]; mode: string }) {
  const { owner } = kernel;
  await owner.call("project_create", { projectId, name: "Workspace" });
  const deploy = async (visibility: "public" | "private", first = false) => (await release(owner, {
    project: { id: projectId, name: "Workspace", slug: projectId, manifest: { version: 1, visibility }, files },
    visibility, ...(first ? {
      initialModules: { auth: { on: true } }, initialSignupPolicy: { mode: access.mode },
      ...(access.signInMethods.includes("passkey") ? { initialSignInMethods: access.signInMethods } : {}),
    } : {}),
    artifact: { version: 1, entrypoint: "index.html", files },
  }, projectId)).receipt;
  const address = new URL((await deploy(access.visibility, true)).url);
  type Auth = { state: { signupPolicy: { mode: string } }; current: { visibility: string } };
  const auth = async () => (await owner.call<{ modules: { auth: Auth } }>("modules_read", { projectId })).modules.auth;
  return {
    kernel, owner, data, projectId, address, deploy, auth,
    set: async (options: object) => owner.call("module_set", { projectId, module: "auth", expected: (await auth()).state, options }),
    users: async () => (await owner.call<{ users: User[] }>("app_users_list", { projectId })).users,
    invite: async (email: string) => (await owner.call<{ results: { status: string; acceptUrl?: string }[] }>("app_invitations_create", {
      projectId, emails: [email], idempotencyKey: `invite-${crypto.randomUUID()}`,
    })).results[0],
    page: async (route = "/", cookie = "") => (await appFetch(kernel, address.host, route, { headers: { cookie } })).text(),
  };
}

async function withDevice(run: (page: Page) => Promise<void>) {
  const browser = await chromium.launch({ executablePath: process.env.KONAE_TEST_CHROMIUM });
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("WebAuthn.enable");
    await cdp.send("WebAuthn.addVirtualAuthenticator", { options: {
      protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true,
    } });
    await run(page);
  } finally {
    await browser.close();
  }
}

test.each([["password", "passkey"], ["passkey"]])("an emailed invitation creates an account with a passkey: %s %s", async (...signInMethods) => {
  await withApp("invited", { visibility: "private", signInMethods, mode: "invitation" }, (app) => withDevice(async (page) => {
    const invited = await app.invite("ana@example.test");
    expect(invited).toMatchObject({ status: "invited" });
    await page.goto(invited.acceptUrl!);
    await page.getByRole("button", { name: "Accept with a passkey" }).waitFor();
    expect(await page.getByRole("button", { name: "Accept and enter" }).count()).toBe(signInMethods.includes("password") ? 1 : 0);
    await page.getByRole("button", { name: "Accept with a passkey" }).click();
    await page.getByText("Workspace", { exact: true }).waitFor();
    const [ana] = await app.users();
    expect(ana).toMatchObject({ email: "ana@example.test", state: "active" });
    expect(ana.passkeys).toHaveLength(1);

    await page.goto(invited.acceptUrl!);
    await page.getByText(/expired|already/i).first().waitFor();
    await page.context().clearCookies();
    await page.goto(app.address.href);
    await page.getByRole("button", { name: "Sign in with a passkey" }).click();
    await page.getByText("Workspace", { exact: true }).waitFor();

    const link = (await app.invite("bea@example.test")).acceptUrl!;
    const token = new URLSearchParams(new URL(link).hash.slice(1)).get("invitation")!;
    const start = () => appFetch(app.kernel, app.address.host, "/_konae/passkeys", {
      method: "POST", headers: { origin: app.address.origin }, body: JSON.stringify({ purpose: "invite", token }),
    });
    expect((await start()).status).toBe(200);
    const bea = (await app.users()).find((user) => user.email === "bea@example.test")!;
    await app.owner.call("app_user_suspend", { projectId: app.projectId, userId: bea.userId });
    expect((await start()).status).toBe(403);
    await page.context().clearCookies();
    await page.goto(link);
    expect(await page.getByRole("button", { name: "Accept with a passkey" }).isVisible()).toBe(false);
    expect((await app.users()).find((user) => user.userId === bea.userId)).toMatchObject({ state: "suspended", passkeys: [] });
  }));
}, 60_000);

test("the owner makes a live app private and public without a release", async () => {
  await withApp("curtain", { visibility: "public", signInMethods: ["password"], mode: "open" }, async (app) => {
    expect(await app.page("/notes.html")).toContain("<main>Notes</main>");
    await app.set({ visibility: "private" });
    expect(await app.auth()).toMatchObject({ state: { signupPolicy: { mode: "invitation" } }, current: { visibility: "private" } });
    for (const route of ["/", "/notes.html"]) {
      const shown = await app.page(route);
      expect(shown).toContain("Sign in");
      expect(shown).not.toMatch(appPage);
    }

    expect(await app.deploy("public")).toMatchObject({ manifest: { visibility: "private" } });
    expect(await app.page()).not.toMatch(appPage);
    await app.kernel.stop();
    await app.kernel.start();
    expect(await app.page()).not.toMatch(appPage);

    await app.set({ visibility: "public" });
    expect(await app.page("/notes.html")).toContain("<main>Notes</main>");
    expect(await app.auth()).toMatchObject({ state: { signupPolicy: { mode: "invitation" } }, current: { visibility: "public" } });
  });
}, 60_000);

test("password and passkey both return to the page the person asked for", async () => {
  await withApp("return", { visibility: "private", signInMethods: ["password", "passkey"], mode: "open" }, async (app) => {
    const wanted = new URL("/notes.html?id=12#end", app.address).href;
    await withDevice(async (page) => {
      const byPassword = async (button: string) => {
        await page.getByLabel("Email", { exact: true }).fill("ana@example.test");
        await page.getByLabel("Password", { exact: true }).fill(password);
        await page.getByRole("button", { name: button, exact: true }).click();
      };
      const landed = async () => {
        await page.getByText("Notes", { exact: true }).waitFor();
        expect(page.url()).toBe(wanted);
        await page.context().clearCookies();
      };
      await page.goto(wanted);
      await byPassword("Create account");
      await landed();
      await page.goto(new URL(`/_konae/login?returnTo=${encodeURIComponent("/notes.html?id=12#end")}`, app.address).href);
      await byPassword("Sign in");
      await landed();

      await app.set({ signupPolicy: { mode: "open", allowlist: [], passkeys: true } });
      await page.goto(wanted);
      await page.reload();
      await page.getByText("New here? Create an account without email").click();
      await page.getByLabel("Your name").fill("Bea");
      await page.getByRole("button", { name: "Create account with a passkey" }).click();
      await landed();
      await page.goto(wanted);
      await page.reload();
      await page.getByRole("button", { name: "Sign in with a passkey" }).click();
      await landed();
    });
  });
}, 60_000);

test("an import and a restored backup never open a private app", async () => {
  await withApp("carried", { visibility: "public", signInMethods: ["password"], mode: "open" }, async (app) => {
    const { owner, projectId } = app;
    const importPublic = async () => {
      const upload = await owner.upload(new TextEncoder().encode(JSON.stringify({
        project: { id: projectId, name: "Workspace", slug: projectId, manifest: { version: 1, visibility: "public" }, files },
        visibility: "public", artifact: { version: 1, entrypoint: "index.html", files },
      })), projectId);
      return (await owner.call<{ backup: { id: string } }>("project_import", { projectId, replace: "sources", transferId: upload.transferId })).backup.id;
    };
    const restore = (backupId: string) => owner.call("database_execute", { projectId, operation: "restore-backup", input: { backupId } });
    const withAccounts = await importPublic();
    await owner.call("module_set", { projectId, module: "auth", on: false, expected: (await app.auth()).state });
    const withoutAccounts = await importPublic();
    expect(await app.page()).toMatch(appPage);

    await owner.call("module_set", { projectId, module: "auth", on: true, options: { visibility: "private" }, expected: (await app.auth()).state });
    expect(await app.page()).not.toMatch(appPage);
    await importPublic();
    expect(await app.page()).not.toMatch(appPage);
    await restore(withAccounts);
    expect(await app.page()).not.toMatch(appPage);
    await expect(restore(withoutAccounts)).rejects.toThrow("nobody could sign in");
    expect(await app.auth()).toMatchObject({ state: { on: true, signupPolicy: { mode: "invitation" } }, current: { visibility: "private" } });
    expect(await app.page()).not.toMatch(appPage);
  });
}, 60_000);

test("opening the app renews a session that is a day old", async () => {
  await withApp("renewal", { visibility: "private", signInMethods: ["password"], mode: "open" }, async (app) => {
    const signup = await appFetch(app.kernel, app.address.host, "/_konae/auth/signup", {
      method: "POST", headers: { origin: app.address.origin }, body: JSON.stringify({ email: "ana@example.test", password }),
    });
    expect(signup.status).toBe(200);
    const cookie = signup.headers.get("set-cookie")!.split(";")[0];
    const day = 86_400;
    const sessions = <T>(use: (db: Database) => T) => {
      const db = new Database(join(app.data, "apps", app.projectId, "data", "identity.sqlite"));
      try { return use(db); } finally { db.close(); }
    };
    const setEnd = async (days: number) => {
      await app.kernel.stop();
      sessions((db) => db.run("UPDATE app_sessions SET expires_at = ?", [Math.floor(Date.now() / 1000) + days * day]));
      await app.kernel.start();
    };
    await setEnd(1);
    expect(await app.page("/", cookie)).toContain("<main>Workspace</main>");
    await Bun.sleep(500);
    await app.kernel.stop();
    const { expires_at } = sessions((db) => db.query("SELECT expires_at FROM app_sessions").get()) as { expires_at: number };
    expect(expires_at).toBeGreaterThan(Date.now() / 1000 + 6 * day);
    await app.kernel.start();
    await setEnd(-1);
    expect(await app.page("/", cookie)).not.toMatch(appPage);
  });
}, 60_000);
