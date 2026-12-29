import { beforeAll, test, expect } from "bun:test";
import { chromium, type Page, type Route } from "playwright";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { Database } from "bun:sqlite";
import type { Transfer } from "../src/mcp/client";
import type { PackageManifest } from "../src/lib/portable-package";
import { dataEntries } from "../src/lib/app-folder";
import { readTar } from "../src/lib/tar";
import {
  type Kernel,
  account,
  buildKernel,
  appFetch,
  freshClient,
  kernelBinary,
  password,
  release,
  runtime,
  startKernel,
} from "./kernel-harness";

beforeAll(buildKernel, 300_000);

async function openAppUsers(editor: Page) {
  await editor.getByRole("banner").getByRole("button", { name: "More" }).click();
  await editor.getByRole("menuitem", { name: "Settings", exact: true }).click();
  await editor.getByRole("navigation", { name: "Settings sections" }).getByRole("button", { name: "Users" }).click();
}

function copyTargets() {
  const endpoint = process.env.KONAE_TEST_S3_ENDPOINT;
  const bucket = process.env.KONAE_TEST_S3_BUCKET;
  const access = process.env.KONAE_TEST_S3_ACCESS_KEY;
  const secret = process.env.KONAE_TEST_S3_SECRET_KEY;
  if (!endpoint) return;
  if (new URL(endpoint).hostname !== "127.0.0.1" || !bucket || !access || !secret)
    throw Error("Use a disposable loopback S3 bucket.");
  return {
    KONAE_S3_ENDPOINT: endpoint,
    KONAE_S3_BUCKET: bucket,
    KONAE_S3_ACCESS_KEY: access,
    KONAE_S3_SECRET_KEY: secret,
    KONAE_COPY_S3: "1",
    KONAE_COPY_SECRET: "passkey disposable copy secret for restore tests",
  };
}

function useLegacySchema(data: string, id: string) {
  const db = new Database(join(data, "apps", id, "data", "identity.sqlite"));
  try {
    db.exec(`PRAGMA foreign_keys=OFF;
      BEGIN IMMEDIATE;
      DROP TABLE passkey_challenges;
      DROP TABLE passkey_links;
      DROP TABLE passkey_audit;
      DROP TABLE passkeys;
      CREATE TABLE legacy_users(
        id TEXT PRIMARY KEY, email TEXT NOT NULL UNIQUE COLLATE NOCASE, password_hash TEXT NOT NULL,
        created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'active', verified_at INTEGER);
      INSERT INTO legacy_users SELECT id,email,password_hash,created_at,state,verified_at FROM app_users;
      DROP TABLE app_users;
      ALTER TABLE legacy_users RENAME TO app_users;
      COMMIT;`);
  } finally {
    db.close();
  }
}

async function nextCopy(url: string, count: number) {
  const after = Date.now();
  for (let attempt = 0; attempt < 200; attempt++) {
    const health = await (await fetch(url + "/_konae/health")).json();
    const targets = health.copies.targets;
    if (
      targets.length === count &&
      targets.every(
        (t: { lastAttemptAt: number; lastSuccessAt: number; lastCopyId: string }) =>
          t.lastAttemptAt > after && t.lastSuccessAt >= t.lastAttemptAt && t.lastCopyId === targets[0].lastCopyId,
      )
    ) {
      if (typeof targets[0].lastCopyId === "string") return targets[0].lastCopyId;
    }
    await Bun.sleep(100);
  }
  throw Error("No copy completed after enrollment.");
}

test("a private account enrolls once and returns to a private page by discoverable passkey", async () => {
  const scratch = await mkdtemp(join(tmpdir(), "konae-passkey-"));
  const data = join(scratch, "live");
  const directory = join(scratch, "copies");
  const s3 = copyTargets();
  const kernel = await startKernel({
    data,
    port: 23400 + Math.floor(Math.random() * 500),
    env: {
      KONAE_COPY_INTERVAL_SECONDS: "1",
      KONAE_COPY_DIR: directory,
      ...s3,
      ...(process.env.KONAE_EDITOR_DIR ? { KONAE_EDITOR_DIR: process.env.KONAE_EDITOR_DIR } : {}),
    },
    setupKey: "test-passkey-owner-setup",
    ownerEmail: "owner@keys.test",
  });
  try {
    const projectId = "personal_keys";
    const { owner } = kernel;
    await owner.call("project_create", { projectId, name: "Personal" });
    const files = {
      "index.html": "<!doctype html><main>Private notes</main>",
      "notes.html": "<!doctype html><main>My notes</main>",
    };
    const actions = {
      version: 1,
      actions: {
        "notes.add": {
          kind: "mutation",
          access: "authenticated",
          statement: "INSERT INTO notes(owner_id, body) VALUES(?1, 'private text')",
          bindings: [{ source: "actor", field: "id" }],
        },
        "notes.mine": {
          kind: "query",
          access: "authenticated",
          statement: "SELECT body FROM notes WHERE owner_id=?1 LIMIT 10",
          bindings: [{ source: "actor", field: "id" }],
        },
      },
    };
    const releaseInput = {
      project: {
        id: projectId,
        name: "Personal",
        slug: "personal",
        manifest: { version: 1, visibility: "private" },
        files: {
          ...files,
          "actions.json": JSON.stringify(actions),
          "schema.sql": "CREATE TABLE IF NOT EXISTS notes(owner_id TEXT NOT NULL,body TEXT NOT NULL);",
        },
      },
      visibility: "private",
      initialModules: { files: { on: true } },
      initialSignInMethods: ["passkey"],
      initialSignupPolicy: { mode: "invitation" },
      artifact: { version: 1, entrypoint: "index.html", files },
    };
    const { receipt } = await release(owner, releaseInput, projectId);
    const setMethod = async (client: Kernel["owner"], method: "password" | "passkey") => {
      const read = async () =>
        (await client.call<{ modules: { auth: { state: { signInMethods: string[] } } } }>("modules_read", { projectId }))
          .modules.auth.state;
      await client.call("module_set", {
        projectId, module: "auth", expected: await read(), options: { signInMethods: [method] },
      });
      expect((await read()).signInMethods).toEqual([method]);
    };
    expect(await owner.call("modules_read", { projectId })).toMatchObject({
      modules: { auth: { state: { signInMethods: ["passkey"] } } },
    });
    await setMethod(owner, "password");
    useLegacySchema(data, projectId);
    const legacyCopy = await nextCopy(kernel.url, s3 ? 2 : 1);
    await kernel.stop();
    await kernel.start();
    await setMethod(owner, "passkey");
    const manage = async (action: string, target: string, key = "", proof = "") => {
      const response = await fetch(kernel.url + "/_konae/owner/passkeys", {
        method: "POST",
        headers: { cookie: kernel.ownerCookie, "content-type": "application/json", origin: kernel.url },
        body: JSON.stringify({ projectId, action, target, key, password: proof, confirm: target }),
      });
      if (!response.ok) throw Error(await response.text());
      const result: unknown = await response.json();
      if (!result || typeof result !== "object" || !("userId" in result) || typeof result.userId !== "string")
        throw Error("Missing account ID");
      const url = "url" in result && typeof result.url === "string" ? result.url : "";
      if (action !== "revoke" && !url) throw Error("Missing enrollment URL");
      return { userId: result.userId, url };
    };
    const users = async (client = owner) =>
      (
        await client.call<{
          users: {
            userId: string;
            email: string | null;
            state: string;
            credentials: { id: string; revoked: number | null }[];
          }[];
        }>("app_users_list", { projectId })
      ).users;
    const snapshot = async () => {
      const { manifest, downloads, folder } = await owner.call<{
        manifest: PackageManifest;
        downloads: Record<string, Transfer>;
        folder: Transfer;
      }>("project_export", { projectId });
      const components = new Map<string, Uint8Array>();
      const entries = readTar(await owner.download(folder));
      for (const { name } of manifest.contents) {
        const bytes = await owner.download(downloads[name]);
        components.set(name, bytes);
        entries.push(...dataEntries(name, bytes));
      }
      for (const item of [folder, ...Object.values(downloads)]) await owner.cancel(item.transferId);
      return { manifest, components, entries };
    };
    expect(await users()).toEqual([]);
    const beforeEnrollment = await snapshot();
    expect(beforeEnrollment.components.has("identity")).toBe(true);
    let link = await manage("enroll", "Dani");
    expect(await users()).toMatchObject([{ userId: link.userId, email: null, state: "pending" }]);
    for (const route of ["login", "signup", "verify", "reset", "recover", "accept", "google/start"]) {
      const response = await appFetch(kernel, receipt.hostname, "/_konae/auth/" + route, {
        method: "POST",
        body: JSON.stringify({ email: "visitor@keys.test", password, token: "invalid" }),
      });
      expect(response.ok).toBe(false);
    }
    const wrongOrigin = await appFetch(kernel, new URL(receipt.url).host, "/_konae/passkeys", {
      method: "POST",
      headers: { origin: "http://other.localhost" },
      body: JSON.stringify({ purpose: "login" }),
    });
    expect(wrongOrigin.status).toBe(403);
    const grant = await owner.call<{ token: string }>("token_create", {
      scopes: ["manage_users"],
      projectIds: [projectId],
      ttlSeconds: 300,
    });
    const delegated = await fetch(kernel.url + "/_konae/owner/passkeys", {
      method: "POST",
      headers: {
        cookie: kernel.ownerCookie,
        authorization: `Bearer ${grant.token}`,
        origin: kernel.url,
        "content-type": "application/json",
      },
      body: JSON.stringify({ projectId, action: "enroll", target: "Agent" }),
    });
    expect(delegated.status).toBe(403);
    await expect(owner.call("app_user_enter", { projectId, userId: link.userId })).rejects.toThrow();
    expect(await kernel.mailbox()).toHaveLength(0);
    const browser = await chromium.launch({ executablePath: process.env.KONAE_TEST_CHROMIUM });
    try {
      const editor = process.env.KONAE_EDITOR_DIR ? await browser.newPage() : undefined;
      if (editor) {
        editor.setDefaultTimeout(8000);
        const [name, value] = kernel.ownerCookie.split("=");
        await editor.context().addCookies([{ name, value, url: kernel.url }]);
        await editor.goto(kernel.url + "/app/" + projectId);
        await openAppUsers(editor);
        await editor.getByRole("row", { name: /Dani/ }).getByRole("button", { name: "Passkeys" }).click();
        await editor.getByRole("button", { name: "Replace enrollment link" }).click();
        const href = await editor.getByRole("link", { name: /Create passkey on/ }).getAttribute("href");
        if (!href || !href.startsWith(new URL(receipt.url).origin + "/_konae/passkeys#enroll="))
          throw Error("Missing enrollment URL");
        expect(href === link.url).toBe(false);
        link = { userId: link.userId, url: href };
        await editor.getByRole("button", { name: "Done", exact: true }).click();
      }
      const page = await browser.newPage();
      page.setDefaultTimeout(5000);
      const cdp = await page.context().newCDPSession(page);
      await cdp.send("WebAuthn.enable");
      const device = () =>
        cdp.send("WebAuthn.addVirtualAuthenticator", {
          options: {
            protocol: "ctap2",
            transport: "internal",
            hasResidentKey: true,
            hasUserVerification: true,
            isUserVerified: true,
            automaticPresenceSimulation: true,
            defaultBackupEligibility: true,
            defaultBackupState: true,
          },
        });
      const first = await device();
      let address = new URL(receipt.url);
      const session = async () => {
        const cookie = (await page.context().cookies(address.href)).find((c) => c.name.endsWith("app_session"));
        return cookie && runtime(kernel, address.hostname, cookie.name + "=" + cookie.value);
      };
      const click = async (name: string, expected: string) => {
        await page.setExtraHTTPHeaders({ "x-forwarded-for": freshClient() });
        await page.getByRole("button", { name }).click();
        await page.getByText(expected, { exact: true }).or(page.locator("[role=alert]:not(:empty)")).first().waitFor();
        const error = await page.locator("[role=alert]").allTextContents();
        if (error[0]) throw Error(error[0]);
      };
      await page.goto(link.url);
      expect(await session()).toBeUndefined();
      await click("Create passkey", "Private notes");
      expect(await (await session())?.call("auth_session", {})).toMatchObject({ userId: link.userId, name: "Dani" });
      await page.goto(link.url);
      await page.getByRole("button").click();
      await page.locator("[role=alert]:not(:empty)").waitFor();
      await (await session())?.call("auth_logout", {});
      const notes = new URL("/notes.html", receipt.url).href;
      await page.goto(notes);
      async function forward(route: Route) {
        const headers = await route.request().allHeaders();
        return appFetch(kernel, address.host, "/_konae/passkeys", {
          method: "POST",
          headers,
          body: route.request().postData(),
        });
      }
      async function reply(route: Route, response: Response) {
        await route.fulfill({
          status: response.status,
          headers: Object.fromEntries(response.headers),
          body: await response.text(),
        });
      }
      let races: number[] = [];
      await page.route("**/_konae/passkeys", async (route) => {
        if (!route.request().postDataJSON().credential) return route.continue();
        const responses = await Promise.all([forward(route), forward(route)]);
        races = responses.map((response) => response.status).sort();
        await reply(route, responses.find((response) => response.ok) ?? responses[0]);
      });
      await click("Sign in with a passkey", "My notes");
      await page.unroute("**/_konae/passkeys");
      expect(races).toEqual([200, 403]);
      expect(page.url()).toBe(notes);
      expect((await cdp.send("WebAuthn.getCredentials", first)).credentials[0].isResidentCredential).toBe(true);
      const [user] = await users();
      expect(user.credentials).toHaveLength(1);
      let second = first;
      await page.goto(new URL("/_konae/passkeys", address).href);
      await page.route("**/_konae/passkeys", async (route) => {
        const body = route.request().postDataJSON();
        if (body.purpose !== "add" || !body.credential) return route.continue();
        const response = await forward(route);
        await cdp.send("WebAuthn.removeVirtualAuthenticator", first);
        second = await device();
        await reply(route, response);
      });
      await click("Add another passkey", "Private notes");
      await page.unroute("**/_konae/passkeys");
      expect((await users())[0].credentials).toHaveLength(2);
      await expect(manage("reset", link.userId)).rejects.toThrow();
      await manage("revoke", link.userId, user.credentials[0].id);
      await page.reload();
      await page.getByRole("button", { name: "Sign in with a passkey" }).waitFor();
      await click("Sign in with a passkey", "Private notes");
      async function recover() {
        if (!editor) return manage("reset", link.userId, "", password);
        await editor.reload();
        await openAppUsers(editor);
        await editor.getByRole("row", { name: /Dani/ }).getByRole("button", { name: "Passkeys" }).click();
        await editor.getByText("Reset access", { exact: true }).click();
        await editor.getByLabel("Enter the account ID").fill(link.userId);
        await editor.getByLabel("Your Konae password").fill(password);
        await editor.getByRole("button", { name: "Revoke all and issue link" }).click();
        const href = await editor.getByRole("link", { name: /Create passkey on/ }).getAttribute("href");
        if (!href || href === link.url) throw Error("Expected a new recovery link");
        await editor.close();
        const [account] = await users();
        expect(account.credentials.every((key) => key.revoked !== null)).toBe(true);
        return { url: href, userId: account.userId };
      }
      const recovery = await recover();
      expect(recovery.userId).toBe(link.userId);
      await cdp.send("WebAuthn.removeVirtualAuthenticator", second);
      let current = await device();
      await page.goto(recovery.url);
      await click("Create passkey", "Private notes");
      expect(await (await session())?.call("auth_session", {})).toMatchObject({ userId: link.userId });
      const writer = await session();
      if (!writer) throw Error("Expected an app session");
      await writer.call("actions_invoke", { name: "notes.add", input: {} });
      const upload = await writer.upload(new TextEncoder().encode("private attachment"));
      const { id: fileId } = await writer.call<{ id: string }>("files_upload", {
        transferId: upload.transferId,
        name: "private.txt",
        type: "text/plain",
      });
      await writer.cancel(upload.transferId);
      const other = await manage("enroll", "Dani");
      expect(other.userId).not.toEqual(link.userId);
      const begin = await appFetch(kernel, address.host, "/_konae/passkeys", {
        method: "POST",
        headers: { origin: address.origin },
        body: JSON.stringify({ purpose: "login" }),
      });
      expect(begin.ok).toBe(true);
      const exported = await snapshot();
      const { entries } = exported;
      expect(exported.manifest.signInMethods).toEqual(["passkey"]);
      async function withPackage(
        id: string,
        source: typeof exported,
        use: (pkg: { manifest: PackageManifest; components: Record<string, string> }) => Promise<void>,
        client = owner,
      ) {
        const uploads: Record<string, string> = {};
        try {
          for (const { name } of source.manifest.contents) {
            const bytes = source.components.get(name);
            if (!bytes) throw Error("Missing export component");
            uploads[name] = (await client.upload(bytes, id, name)).transferId;
          }
          await use({ manifest: source.manifest, components: uploads });
        } finally {
          for (const transferId of Object.values(uploads)) await client.cancel(transferId);
        }
      }
      const imported = "moved_keys";
      await owner.call("project_create", { projectId: imported, name: "Moved" });
      await withPackage(imported, exported, async (initialPackage) => {
        await release(
          owner,
          {
            project: { ...releaseInput.project, id: imported, slug: "moved" },
            artifact: releaseInput.artifact,
            visibility: "private",
            initialPackage,
          },
          imported,
        );
        expect(await owner.call("modules_read", { projectId: imported })).toMatchObject({
          modules: { auth: { state: { signInMethods: ["passkey"], signupPolicy: { mode: "invitation" } } } },
        });
        expect(await owner.call("app_users_list", { projectId: imported })).toMatchObject({
          users: expect.arrayContaining([
            expect.objectContaining({ userId: link.userId, state: "active", email: null }),
          ]),
        });
      });
      const cookie = (await page.context().cookies(address.href)).find((c) => c.name.endsWith("app_session"));
      if (!cookie) throw Error("Missing session before hostname change");
      const moved = await owner.call<{ hostname: string; url: string }>("hostname_set", { projectId, name: "new-notes" });
      expect(moved.hostname).toBe("new-notes.localhost");
      const stale = runtime(kernel, moved.hostname, cookie.name + "=" + cookie.value);
      await expect(stale.call("auth_session", {})).rejects.toMatchObject({ status: 401 });
      await expect(stale.call("actions_invoke", { name: "notes.mine", input: {} })).rejects.toMatchObject({ status: 401 });
      const locked = await appFetch(kernel, new URL(moved.url).host, "/notes.html", {
        headers: { authorization: `Bearer ${cookie.value}` },
      });
      expect(await locked.text()).toContain("Sign in with a passkey");
      expect(await owner.call("hostname_set", { projectId, name: address.hostname.split(".")[0] }))
        .toMatchObject({ hostname: address.hostname });
      const copy = await nextCopy(kernel.url, s3 ? 2 : 1);
      const lost = (await users()).find((u) => u.userId === link.userId)?.credentials.find((k) => k.revoked === null);
      if (!lost) throw Error("Expected an active credential before restore");
      const expectBlocked = async () => {
        await page.goto(notes);
        await page.setExtraHTTPHeaders({ "x-forwarded-for": freshClient() });
        await page.getByRole("button", { name: "Sign in with a passkey" }).click();
        await page.locator("[role=alert]:not(:empty)").waitFor();
        expect(await page.getByText("My notes", { exact: true }).count()).toBe(0);
      };
      const expectRestrictions = async (client: Kernel["owner"]) => {
        const restored = (await users(client)).find((u) => u.userId === link.userId);
        expect(restored?.state).toBe("suspended");
        expect(restored?.credentials.find((k) => k.id === lost.id)?.revoked).toBeNumber();
      };
      await manage("revoke", link.userId, lost.id);
      await expectBlocked();
      await owner.call("app_user_suspend", { projectId, userId: link.userId });
      expect((await users()).find((u) => u.userId === link.userId)?.state).toBe("suspended");
      await expect(manage("reset", link.userId, "", password)).rejects.toThrow();
      await withPackage(projectId, beforeEnrollment, async (pkg) => {
        expect(await owner.call("project_import", { projectId, replace: "data", package: pkg }))
          .toMatchObject({ imported: true });
        expect(await users()).toEqual([]);
      });
      await kernel.stop();
      await kernel.start();
      await withPackage(projectId, exported, async (pkg) => {
        const apply = (manifest: PackageManifest) =>
          owner.call("project_import", { projectId, replace: "data", package: { ...pkg, manifest } });
        await expect(apply({ ...pkg.manifest, signInMethods: ["password"] })).rejects.toThrow("same sign-in method");
        await expect(apply({ ...pkg.manifest, path: { enabled: true, acceptSharedOrigin: true } }))
          .rejects.toThrow("Passkeys require an isolated app hostname.");
        expect(await apply(pkg.manifest)).toMatchObject({ imported: true });
        await expectRestrictions(owner);
      });
      await kernel.stop();
      await kernel.start();
      await expectBlocked();
      await expectRestrictions(owner);
      await kernel.stop();
      const restore = async (root: string, source: string, copyId: string) => {
        const child = Bun.spawn([kernelBinary, "restore", "--from", source, "--copy", copyId], {
          env: { ...kernel.env, KONAE_DATA_DIR: root },
          stdout: "ignore",
          stderr: "pipe",
        });
        const error = await new Response(child.stderr).text();
        if ((await child.exited) !== 0) throw Error(error);
      };
      const legacy = join(scratch, "legacy");
      await restore(legacy, directory, legacyCopy);
      const old = new Database(join(legacy, "apps", projectId, "data", "identity.sqlite"), { readonly: true });
      try {
        expect(old.query("SELECT name FROM sqlite_master WHERE name='passkeys'").get()).toBeNull();
      } finally {
        old.close();
      }
      const upgraded = await startKernel({
        data: legacy, port: Number(new URL(kernel.url).port), setupKey: "test-passkey-owner-setup",
        ownerEmail: "owner@keys.test", signIn: true,
      });
      try {
        await setMethod(upgraded.owner, "passkey");
        expect(await users(upgraded.owner)).toEqual([]);
        await withPackage(projectId, exported, async (pkg) => {
          expect(await upgraded.owner.call("project_import", { projectId, replace: "data", package: pkg }))
            .toMatchObject({ imported: true });
          await expectRestrictions(upgraded.owner);
        }, upgraded.owner);
        await expectBlocked();
      } finally {
        await upgraded.stop();
      }
      const sources = [directory];
      if (s3) sources.push("s3://" + s3.KONAE_S3_BUCKET + "/copies/");
      for (const [index, source] of sources.entries()) {
        const root = join(scratch, "restore-" + index);
        await restore(root, source, copy);
        const db = new Database(join(root, "apps", projectId, "data", "identity.sqlite"), { readonly: true });
        try {
          expect(db.query("SELECT revoked IS NOT NULL AS gone FROM passkeys WHERE id=?").get(lost.id)).toEqual({
            gone: 1,
          });
          expect(db.query("SELECT state FROM app_users WHERE id=?").get(link.userId)).toEqual({ state: "suspended" });
        } finally {
          db.close();
        }
      }
      const binary = join(dirname(kernelBinary), "kernel");
      for (const suffix of ["localhost", "other.localhost"]) {
        const root = join(data, "portable", suffix);
        const folder = join(root, "apps", projectId);
        for (const entry of entries) {
          const file = join(folder, entry.path);
          await mkdir(dirname(file), { recursive: true });
          await writeFile(file, entry.contents);
        }
        const identity = new Database(join(folder, "data", "identity.sqlite"), { readonly: true });
        try {
          for (const table of ["app_sessions", "passkey_links", "passkey_challenges"]) {
            expect(identity.query("SELECT COUNT(*) AS n FROM " + table).get()).toEqual({ n: 0 });
          }
          expect(identity.query("SELECT COUNT(*) AS n FROM passkeys WHERE revoked IS NOT NULL").get()).toEqual({
            n: 2,
          });
        } finally {
          identity.close();
        }
        const env = {
          ...Object.fromEntries(
            Object.entries(kernel.env).filter(
              ([name]) => !name.startsWith("KONAE_COPY_") && !name.startsWith("KONAE_S3_"),
            ),
          ),
          KONAE_DATA_DIR: root,
          KONAE_HOST_SUFFIX: suffix,
        };
        const command = async (...args: string[]) => {
          const result = Bun.spawn([binary, ...args], { env, stdout: "pipe", stderr: "pipe" });
          const [code, out, err] = await Promise.all([
            result.exited,
            new Response(result.stdout).text(),
            new Response(result.stderr).text(),
          ]);
          if (code !== 0) throw Error(err);
          const value: unknown = JSON.parse(out);
          if (!value || typeof value !== "object" || !("url" in value) || typeof value.url !== "string")
            throw Error("Expected an enrollment link.");
          return { url: value.url };
        };

        let server: ReturnType<typeof Bun.spawn> | undefined;
        let output: Promise<string> | undefined;
        const stop = async () => {
          if (server) {
            server.kill();
            await server.exited;
            server = undefined;
            expect(await output).not.toContain("Not serving apps/");
          }
        };
        const start = async () => {
          server = Bun.spawn([binary], { env, stdout: "ignore", stderr: "pipe" });
          output = new Response(server.stderr).text();
          for (let i = 0; i < 100; i++) {
            if (
              await fetch(kernel.url + "/_konae/health").then(
                (r) => r.ok,
                () => false,
              )
            )
              return;
            await Bun.sleep(100);
          }
          throw Error("Standalone Kernel did not start");
        };
        try {
          await start();
          await stop();
          const local = await command("passkey", "enroll", "Local");
          expect(local.url).toContain("/_konae/passkeys#enroll=");
          await expect(command("enter", "dani@keys.test")).rejects.toThrow();
          address = new URL(local.url);
          await start();
          await page.goto(new URL("/notes.html", address).href);
          await page.getByRole("button", { name: "Sign in with a passkey" }).waitFor();
          if (suffix === "localhost") await click("Sign in with a passkey", "My notes");
          else {
            expect(address.hostname).not.toBe(receipt.hostname);
            const challenge = await appFetch(kernel, address.host, "/_konae/passkeys", {
              method: "POST",
              headers: { origin: address.origin },
              body: JSON.stringify({ purpose: "login" }),
            });
            expect((await challenge.json()).options.rpId).toBe(address.hostname);
            await stop();
            const reset = await command("passkey", "reset", link.userId);
            await start();
            await page.goto(reset.url);
            await click("Create passkey", "Private notes");
          }
          const moved = await session();
          if (!moved) throw Error("Missing session after transfer");
          expect(await moved.call("auth_session", {})).toMatchObject({ userId: link.userId });
          expect(await moved.call("actions_invoke", { name: "notes.mine", input: {} })).toEqual([
            { body: "private text" },
          ]);
          expect(
            new TextDecoder().decode(await moved.download(await moved.call<Transfer>("files_read", { fileId }))),
          ).toBe("private attachment");
          await cdp.send("WebAuthn.removeVirtualAuthenticator", current);
          current = await device();
          await page.goto(local.url);
          await click("Create passkey", "Private notes");
          const outsider = await session();
          if (!outsider) throw Error("Missing second account session");
          expect(await outsider.call("actions_invoke", { name: "notes.mine", input: {} })).toEqual([]);
          await expect(outsider.call("files_read", { fileId })).rejects.toThrow();
        } finally {
          await stop();
        }
      }
    } finally {
      await browser.close();
    }
  } finally {
    await kernel.stop();
    await rm(scratch, { recursive: true, force: true });
  }
}, 120000);

test("cold start upgrades legacy identity stores and fences changes against email enrollment", async () => {
  const data = await mkdtemp(join(tmpdir(), "konae-legacy-auth-"));
  const kernel = await startKernel({
    data,
    port: 23900 + Math.floor(Math.random() * 400),
    setupKey: "legacy-test-setup-secret",
    ownerEmail: "legacy@owner.test",
  });
  try {
    const { owner } = kernel;
    const publish = async (id: string, mode: string, visibility = "private") => {
      await owner.call("project_create", { projectId: id, name: id });
      const files = { "index.html": "<!doctype html><main>Legacy app</main>" };
      return (
        await release(
          owner,
          {
            project: { id, name: id, slug: id, manifest: { version: 1, visibility }, files },
            visibility,
            initialSignupPolicy: { mode },
            artifact: { version: 1, entrypoint: "index.html", files },
          },
          id,
        )
      ).receipt;
    };
    const legacy = await publish("legacy", "open");
    const empty = await publish("empty", "invitation");
    const concurrent = await publish("concurrent", "invitation");
    const publicApp = await publish("publickeys", "invitation", "public");
    const email = "existing@keys.test";
    const cookie = await account(kernel, legacy.hostname, "signup", email);
    const before = await runtime(kernel, legacy.hostname, cookie).call<{ userId: string }>("auth_session", {});
    const read = async (projectId: string) =>
      (await owner.call<{ modules: { auth: { state: { signInMethods: string[] } } } }>("modules_read", { projectId }))
        .modules.auth.state;
    const change = async (projectId: string, options: object) =>
      owner.call("module_set", { projectId, module: "auth", expected: await read(projectId), options });
    const keys = { signInMethods: ["passkey"], signupPolicy: { mode: "invitation", allowlist: [] } };
    await kernel.stop();
    for (const id of [legacy.id, empty.id]) {
      useLegacySchema(data, id);
    }
    await kernel.start();
    expect(await runtime(kernel, legacy.hostname, cookie).call("auth_session", {})).toMatchObject({
      userId: before.userId,
      name: email,
    });
    const loggedIn = await account(kernel, legacy.hostname, "login", email);
    expect(await runtime(kernel, legacy.hostname, loggedIn).call("auth_session", {})).toMatchObject({
      userId: before.userId,
    });
    await expect(change(legacy.id, keys)).rejects.toThrow("Keep email and password enabled");
    expect((await read(legacy.id)).signInMethods).toEqual(["password"]);
    await change(publicApp.id, keys);
    expect((await read(publicApp.id)).signInMethods).toEqual(["passkey"]);
    const host = new URL(publicApp.url).host;
    expect(await (await appFetch(kernel, host, "/")).text()).toContain("Legacy app");
    expect(await (await appFetch(kernel, host, "/_konae/login")).text()).toContain("Sign in with a passkey");
    await change(empty.id, keys);
    expect((await read(empty.id)).signInMethods).toEqual(["passkey"]);
    const saveDraft = async (visibility: string, expectedRevision: number) => {
      const draft = {
        id: empty.id, name: empty.id, slug: empty.id, manifest: { version: 1, visibility },
        files: { "index.html": "<main>Draft</main>" }, directories: [], updatedAt: Date.now(),
      };
      const upload = await owner.upload(new TextEncoder().encode(JSON.stringify(draft)), empty.id);
      try {
        return await owner.call("project_sources_save", {
          projectId: empty.id, transferId: upload.transferId, expectedRevision,
        });
      } finally {
        await owner.cancel(upload.transferId);
      }
    };
    expect(await saveDraft("public", 1)).toMatchObject({ revision: 2 });
    await kernel.stop();
    await kernel.start();
    expect(await (await appFetch(kernel, new URL(empty.url).host, "/")).text()).toContain("Sign in with a passkey");
    const saved = await owner.call<{ transfer: Transfer }>("project_sources_read", { projectId: empty.id });
    try {
      expect(JSON.parse(new TextDecoder().decode(await owner.download(saved.transfer)))).toMatchObject({
        manifest: { visibility: "public" },
      });
    } finally {
      await owner.cancel(saved.transfer.transferId);
    }
    expect(await saveDraft("private", 2)).toMatchObject({ revision: 3 });
    await expect(change(empty.id, { signupPolicy: { mode: "open", allowlist: [] } })).rejects.toThrow("set signup to invitation");
    expect((await read(empty.id)).signInMethods).toEqual(["passkey"]);
    const enroll = await fetch(kernel.url + "/_konae/owner/passkeys", {
      method: "POST",
      headers: { origin: kernel.url, cookie: kernel.ownerCookie, "content-type": "application/json" },
      body: JSON.stringify({ projectId: empty.id, action: "enroll", target: "Cold start" }),
    });
    expect(enroll.status).toBe(200);
    expect(await owner.call("app_users_list", { projectId: empty.id })).toMatchObject({
      users: [{ displayName: "Cold start", state: "pending", email: null }],
    });
    const invite = async (projectId: string) => {
      const { results } = await owner.call<{ results: { status: string; acceptUrl: string }[] }>("app_invitations_create", {
        projectId, idempotencyKey: "first-invite", emails: ["first@keys.test"],
      });
      expect(results[0].status).toBe("invited");
      const url = new URL(results[0].acceptUrl);
      return (await appFetch(kernel, url.host, url.pathname)).text();
    };
    const invited = await publish("invited", "invitation");
    expect(await invite(invited.id)).toContain("Accept and enter");
    await expect(change(invited.id, keys)).rejects.toThrow("Keep email and password enabled");
    expect(await invite(empty.id)).toContain("Accept with a passkey");

    const [changed, invitation] = await Promise.allSettled([change(concurrent.id, keys), invite(concurrent.id)]);
    if (invitation.status === "rejected") throw invitation.reason;
    const passkeysOnly = changed.status === "fulfilled";
    if (!passkeysOnly) expect(String(changed.reason)).toContain("Keep email and password enabled");
    expect((await read(concurrent.id)).signInMethods).toEqual(passkeysOnly ? ["passkey"] : ["password"]);
    expect(invitation.value.includes("Accept with a passkey")).toBe(passkeysOnly);
    expect(invitation.value.includes("Accept and enter")).toBe(!passkeysOnly);
  } finally {
    await kernel.stop();
    await rm(data, { recursive: true, force: true });
  }
}, 60000);

test.each(["public", "private"] as const)("%s apps keep existing permissions when adding passkeys and support users without email", async visibility => {
  const data = await mkdtemp(join(tmpdir(), "konae-mixed-keys-"));
  const kernel = await startKernel({
    data, port: 24500 + Math.floor(Math.random() * 400),
    setupKey: "mixed-test-setup-secret", ownerEmail: "mixed@owner.test",
    env: process.env.KONAE_EDITOR_DIR ? { KONAE_EDITOR_DIR: process.env.KONAE_EDITOR_DIR } : {},
  });
  const browser = await chromium.launch({ executablePath: process.env.KONAE_TEST_CHROMIUM });
  try {
    const { owner } = kernel;
    const projectId = "mixedkeys";
    await owner.call("project_create", { projectId, name: "Mixed" });
    const files = { "index.html": '<!doctype html><main>Workspace</main><a href="/_konae/login">Sign in</a>' };
    const sources = {
      ...files,
      "schema.sql": "CREATE TABLE IF NOT EXISTS editors(user_id TEXT PRIMARY KEY);",
      "actions.json": JSON.stringify({ version: 1, actions: {
        "editor.access": {
          kind: "query", access: "authenticated", statement: "SELECT user_id FROM editors WHERE user_id=?1 LIMIT 1",
          bindings: [{ source: "actor", field: "id" }],
        },
      } }),
    };
    const { receipt } = await release(owner, {
      project: { id: projectId, name: "Mixed", slug: projectId, manifest: { version: 1, visibility }, files: sources },
      visibility, initialSignupPolicy: { mode: "open" },
      artifact: { version: 1, entrypoint: "index.html", files },
    }, projectId);
    const email = "existing@keys.test";
    const address = new URL(receipt.url);
    const cookie = await account(kernel, receipt.hostname, "signup", email);
    const other = await account(kernel, receipt.hostname, "signup", "other@keys.test");
    const me = runtime(kernel, address.host, cookie);
    const { userId } = await me.call<{ userId: string }>("auth_session", {});
    await owner.call("database_execute", {
      projectId, operation: "sql", input: { sql: `INSERT INTO editors(user_id) VALUES('${userId}')` },
    });
    const access = (client: typeof me) => client.call("actions_invoke", { name: "editor.access", input: {} });
    expect(await access(me)).toEqual([{ user_id: userId }]);
    type User = { userId: string; displayName?: string; email: string | null; state: string; credentials: { id: string; revoked: number | null }[] };
    const users = async () => (await owner.call<{ users: User[] }>("app_users_list", { projectId })).users;
    const methods = async () => (await owner.call<{ modules: { auth: { state: { signInMethods: string[] } } } }>("modules_read", { projectId })).modules.auth.state;
    const set = async (signInMethods: string[]) => owner.call("module_set", {
      projectId, module: "auth", expected: await methods(), options: { signInMethods },
    });
    const mode = visibility === "public" ? "invitation" : "open";
    if (mode === "invitation") {
      await owner.call("module_set", {
        projectId, module: "auth", expected: await methods(), options: { signupPolicy: { mode, allowlist: [] } },
      });
      expect(await methods()).toMatchObject({ signupPolicy: { mode } });
    }
    const manage = async (action: string, target: string, key?: string) => {
      const response = await fetch(kernel.url + "/_konae/owner/passkeys", {
        method: "POST", headers: { origin: kernel.url, cookie: kernel.ownerCookie, "content-type": "application/json" },
        body: JSON.stringify({ projectId, action, target, key, password, confirm: target }),
      });
      if (!response.ok) throw Error(await response.text());
      return await response.json() as { url: string };
    };
    const editor = process.env.KONAE_EDITOR_DIR ? await browser.newPage() : undefined;
    const readLink = async () => {
      if (!editor) throw Error("Editor missing");
      const link = await editor.getByRole("link", { name: /Create passkey on/ }).getAttribute("href");
      if (!link) throw Error("Missing link");
      await editor.getByRole("button", { name: "Done", exact: true }).click();
      return link;
    };
    let add: string;
    if (editor) {
      editor.setDefaultTimeout(9000);
      const [name, value] = kernel.ownerCookie.split("=");
      await editor.context().addCookies([{ name, value, url: kernel.url }]);
      await editor.goto(kernel.url + "/app/" + projectId);
      await openAppUsers(editor);
      await editor.getByRole("button", { name: "Manage passkeys for " + email }).click();
      await editor.getByRole("button", { name: "Add passkey" }).click();
      add = await readLink();
    } else {
      await set(["password", "passkey"]);
      add = (await manage("add", userId)).url;
    }
    expect(await methods()).toMatchObject({ signInMethods: ["password", "passkey"], signupPolicy: { mode } });
    expect(await me.call("auth_session", {})).toMatchObject({ userId, name: email });
    await expect(manage("reset", userId)).rejects.toThrow("email recovery");
    const start = (as: string) => appFetch(kernel, address.host, "/_konae/passkeys", {
      method: "POST", headers: { origin: address.origin, cookie: as },
      body: JSON.stringify({ purpose: "register", token: new URLSearchParams(new URL(add).hash.slice(1)).get("add") }),
    });
    expect((await start("")).status).toBe(403);
    expect((await start(other)).status).toBe(403);
    const entered = await owner.call<{ url: string }>("app_user_enter", { projectId, userId });
    const entry = await appFetch(kernel, address.host, "/_konae/enter", {
      method: "POST", headers: { origin: address.origin }, body: JSON.stringify({ token: new URL(entered.url).hash.slice(7) }),
    });
    expect(entry.status).toBe(200);
    expect((await start(entry.headers.get("set-cookie")!.split(";")[0])).status).toBe(403);
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("WebAuthn.enable");
    const device = () => cdp.send("WebAuthn.addVirtualAuthenticator", { options: {
      protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true,
      isUserVerified: true, automaticPresenceSimulation: true,
    } });
    const first = await device();
    if (visibility === "private") {
      const [name, value] = cookie.split("=");
      await page.context().addCookies([{ name, value, url: address.href }]);
    }
    const confirm = async (button: string) => {
      await page.getByRole("button", { name: button, exact: true }).click();
      await page.getByText("Workspace", { exact: true }).waitFor();
      const session = (await page.context().cookies(address.href)).find(item => item.name.endsWith("app_session"))!;
      return runtime(kernel, address.host, session.name + "=" + session.value);
    };
    await page.goto(add);
    if (visibility === "public") {
      const signIn = page.getByRole("button", { name: "Sign in", exact: true });
      await signIn.waitFor();
      expect(await page.getByRole("button", { name: "Add passkey" }).isVisible()).toBe(false);
      expect(await page.getByRole("link", { name: "Sign in to the app" }).getAttribute("href")).toBe("/_konae/login");
      await page.getByLabel("Email").fill("other@keys.test");
      await page.getByLabel("Password", { exact: true }).fill(password);
      await signIn.click();
      await page.getByText(/different account/).waitFor();
      await page.getByLabel("Email").fill(email);
      await page.getByLabel("Password", { exact: true }).fill(password);
      await signIn.click();
    }
    const firstSession = await confirm("Add passkey");
    expect(await firstSession.call("auth_session", {})).toMatchObject({ userId, name: email });
    expect((await start(cookie)).status).toBe(403);
    await page.goto(add);
    await page.getByText(/link is no longer available/).waitFor();
    expect(await page.getByRole("button", { name: "Add passkey" }).isVisible()).toBe(false);
    await firstSession.call("auth_logout", {});
    await page.goto(address.href);
    if (visibility === "public") {
      await page.getByText("Workspace", { exact: true }).waitFor();
      await expect(access(runtime(kernel, address.host))).rejects.toThrow("authentication-required");
      await page.getByRole("link", { name: "Sign in" }).click();
    }
    expect(await page.locator('input[name="email"]').count()).toBe(1);
    const byKey = await confirm("Sign in with a passkey");
    expect(await byKey.call("auth_session", {})).toMatchObject({ userId });
    expect(await access(byKey)).toEqual([{ user_id: userId }]);
    const byPassword = await account(kernel, receipt.hostname, "login", email);
    expect(await access(runtime(kernel, address.host, byPassword))).toEqual([{ user_id: userId }]);
    expect(await access(runtime(kernel, address.host, other))).toEqual([]);
    await expect(set(["passkey"])).rejects.toThrow("Keep email and password enabled");
    const credential = (await users()).find(item => item.userId === userId)!.credentials[0];
    await expect(set(["password"])).rejects.toThrow("Keep passkeys enabled");
    await manage("revoke", userId, credential.id);
    expect((await users()).find(item => item.userId === userId)!.credentials[0].revoked).toBeTruthy();
    await set(["password"]);
    await kernel.stop();
    await kernel.start();
    expect((await methods()).signInMethods).toEqual(["password"]);
    const passwordCookie = await account(kernel, receipt.hostname, "login", email);
    expect(await runtime(kernel, address.host, passwordCookie).call("auth_session", {})).toMatchObject({ userId });
    await cdp.send("WebAuthn.removeVirtualAuthenticator", first);
    await device();
    let link: string;
    if (editor) {
      await editor.getByRole("button", { name: "Create user", exact: true }).click();
      await editor.getByLabel("Display name").fill("Personal");
      await editor.getByRole("button", { name: "Create user and register passkey" }).click();
      link = await readLink();
      await editor.getByRole("button", { name: "Create user", exact: true }).click();
      const dialog = editor.getByRole("dialog", { name: "Create user" });
      await dialog.getByLabel("Display name").fill("Invited");
      await dialog.getByLabel("Email (optional)").fill("invite@keys.test");
      await dialog.getByRole("button", { name: "Send invitation", exact: true }).click();
      await dialog.getByRole("button", { name: "Done", exact: true }).click();
      expect(await users()).toContainEqual(expect.objectContaining({ displayName: "Invited", email: "invite@keys.test", state: "pending" }));
    } else {
      await set(["password", "passkey"]);
      link = (await manage("enroll", "Personal")).url;
    }
    if (visibility === "public") {
      const customer = "other@keys.test";
      const post = (route: string, data: object, as = "") => appFetch(kernel, address.host, "/_konae/" + route, {
        method: "POST", headers: { origin: address.origin, cookie: as }, body: JSON.stringify(data),
      });
      expect((await post("passkeys", { purpose: "register", password }, other)).status).toBe(403);
      expect((await post("auth/recover", { email: customer })).status).toBe(202);
      let token: string | undefined;
      for (let attempt = 0; attempt < 50 && !token; attempt++) {
        await Bun.sleep(100);
        const mail = (await kernel.mailbox()).find(item => item.to === customer);
        if (mail) token = new URL(mail.link).hash.split("=")[1];
      }
      expect(token).toBeTruthy();
      expect((await post("auth/reset", { password, token })).status).toBe(200);
      const verified = await account(kernel, receipt.hostname, "login", customer);
      const current = (await users()).find(item => item.email === customer)!;
      const support = await owner.call<{ url: string }>("app_user_enter", { projectId, userId: current.userId });
      const entered = await post("enter", { token: new URL(support.url).hash.slice(7) });
      const supportCookie = entered.headers.get("set-cookie")!.split(";")[0];
      expect((await post("passkeys", { purpose: "register", password }, supportCookie)).status).toBe(403);
      expect((await post("passkeys", { purpose: "register", password: "incorrect" }, verified)).status).toBe(403);
      const [cookieName, cookieValue] = verified.split("=");
      await page.context().addCookies([{ name: cookieName, value: cookieValue, url: address.href }]);
      await page.goto(address.origin + "/_konae/passkeys");
      await page.getByLabel("Confirm your password").fill(password);
      const self = await confirm("Add passkey");
      expect(await self.call("auth_session", {})).toMatchObject({ userId: current.userId, name: customer });
      expect(await access(self)).toEqual([]);
      const registered = (await users()).find(item => item.email === customer)!.credentials[0];
      expect(registered.revoked).toBeNull();
      expect((await post("passkeys", { purpose: "remove", key: registered.id }, verified)).status).toBe(200);
      expect((await users()).find(item => item.email === customer)!.credentials[0].revoked).toBeTruthy();
    }
    await page.goto(link);
    const personal = await confirm("Create passkey");
    const created = (await users()).find(item => item.displayName === "Personal")!;
    expect(created.email).toBeNull();
    expect(await personal.call("auth_session", {})).toMatchObject({ userId: created.userId, name: "Personal" });
    await expect(owner.call("app_user_enter", { projectId, userId: created.userId })).rejects.toThrow();
    await expect(set(["password"])).rejects.toThrow("Keep passkeys enabled");
    await kernel.stop();
    await kernel.start();
    expect(await methods()).toMatchObject({ signInMethods: ["password", "passkey"] });
    expect(await personal.call("auth_session", {})).toMatchObject({ userId: created.userId });
    const exported = await owner.call<{ manifest: PackageManifest; downloads: Record<string, Transfer>; folder: Transfer }>("project_export", { projectId });
    expect(exported.manifest.signInMethods).toEqual(["password", "passkey"]);
    expect(exported.manifest.visibility).toBe(visibility);
    const moved = "mixedcopy";
    await owner.call("project_create", { projectId: moved, name: "Moved" });
    const components: Record<string, string> = {};
    try {
      for (const { name } of exported.manifest.contents) {
        const bytes = await owner.download(exported.downloads[name]);
        components[name] = (await owner.upload(bytes, moved, name)).transferId;
      }
      const { receipt: movedReceipt } = await release(owner, {
        project: { id: moved, name: "Moved", slug: moved, manifest: { version: 1, visibility }, files: sources },
        visibility, initialPackage: { manifest: exported.manifest, components },
        artifact: { version: 1, entrypoint: "index.html", files },
      }, moved);
      const copy = await owner.call<{ users: User[] }>("app_users_list", { projectId: moved });
      expect(copy.users.find(item => item.userId === created.userId)).toMatchObject({ email: null, displayName: "Personal", state: "active" });
      expect(copy.users.find(item => item.userId === userId)?.credentials[0].revoked).toBeTruthy();
      const movedCookie = await account(kernel, movedReceipt.hostname, "login", email);
      expect(await access(runtime(kernel, movedReceipt.hostname, movedCookie))).toEqual([{ user_id: userId }]);
      if (editor) expect(copy.users.find(item => item.email === "invite@keys.test")?.displayName).toBe("Invited");
    } finally {
      for (const transfer of [exported.folder, ...Object.values(exported.downloads)]) await owner.cancel(transfer.transferId);
      for (const transfer of Object.values(components)) await owner.cancel(transfer);
    }
  } finally {
    await browser.close();
    await kernel.stop();
    await rm(data, { recursive: true, force: true });
  }
}, 90000);

test.each([["password", "passkey"], ["passkey"]])("a visitor creates an account with only a passkey while the app allows it: %s %s", async (...signInMethods) => {
  const data = await mkdtemp(join(tmpdir(), "konae-passkey-signup-"));
  const kernel = await startKernel({
    data, port: 25000 + Math.floor(Math.random() * 400),
    setupKey: "passkey-signup-setup-secret", ownerEmail: "signup@owner.test",
  });
  const browser = await chromium.launch({ executablePath: process.env.KONAE_TEST_CHROMIUM });
  try {
    const { owner } = kernel;
    const projectId = "openkeys";
    await owner.call("project_create", { projectId, name: "Open" });
    const files = { "index.html": '<!doctype html><main>Workspace</main><a href="/_konae/login">Sign in</a>' };
    const { receipt } = await release(owner, {
      project: { id: projectId, name: "Open", slug: projectId, manifest: { version: 1, visibility: "public" }, files },
      visibility: "public", initialModules: { auth: { on: true } }, initialSignupPolicy: { mode: "open" },
      artifact: { version: 1, entrypoint: "index.html", files },
    }, projectId);
    const address = new URL(receipt.url);
    type User = { userId: string; displayName?: string; email: string | null; state: string };
    const users = async () => (await owner.call<{ users: User[] }>("app_users_list", { projectId })).users;
    const auth = async () => (await owner.call<{ modules: { auth: { state: object } } }>("modules_read", { projectId })).modules.auth.state;
    const set = async (options: object) => owner.call("module_set", { projectId, module: "auth", expected: await auth(), options });
    const post = (body: object, cookie = "") => appFetch(kernel, address.host, "/_konae/passkeys", {
      method: "POST", headers: { origin: address.origin, cookie }, body: JSON.stringify(body),
    });
    const open = { mode: "open", allowlist: [], passkeys: true };
    const closed = { mode: "invitation", allowlist: [] };

    await expect(set({ signupPolicy: open })).rejects.toThrow("Turn on passkeys and set signup to open");
    await set({ signInMethods: ["password", "passkey"] });
    expect((await post({ purpose: "signup", name: "Early" })).status).toBe(403);
    await set({ signInMethods, signupPolicy: open });
    expect(await auth()).toMatchObject({ signInMethods, signupPolicy: open });
    await expect(set({ signInMethods: ["password"] })).rejects.toThrow("Turn on passkeys and set signup to open");
    for (const name of ["", "   ", "x".repeat(101), "a\nb"]) expect((await post({ purpose: "signup", name })).status).toBe(400);
    expect(await users()).toEqual([]);

    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("WebAuthn.enable");
    const { authenticatorId } = await cdp.send("WebAuthn.addVirtualAuthenticator", { options: {
      protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true,
      isUserVerified: true, automaticPresenceSimulation: true,
    } });
    const session = async () => {
      await page.getByText("Workspace", { exact: true }).waitFor();
      const cookie = (await page.context().cookies(address.href)).find(item => item.name.endsWith("app_session"))!;
      return runtime(kernel, address.host, cookie.name + "=" + cookie.value);
    };
    const signUp = async (name: string) => {
      await page.goto(address.origin + "/_konae/login");
      if (signInMethods.includes("password")) await page.getByText("New here? Create an account without email").click();
      await page.getByLabel("Your name").fill(name);
      await page.getByRole("button", { name: "Create account with a passkey" }).click();
    };
    await page.goto(address.origin + "/_konae/login");
    expect(await page.locator('input[name="email"]').count()).toBe(signInMethods.includes("password") ? 1 : 0);
    await signUp("Ana");
    const created = await session();
    const [ana] = await users();
    expect(ana).toMatchObject({ displayName: "Ana", email: null, state: "active" });
    expect(await created.call("auth_session", {})).toMatchObject({ userId: ana.userId, name: "Ana", role: "member" });
    await created.call("auth_logout", {});
    await page.goto(address.origin + "/_konae/login");
    await page.getByRole("button", { name: "Sign in with a passkey" }).click();
    const returning = await session();
    expect(await returning.call("auth_session", {})).toMatchObject({ userId: ana.userId });
    await returning.call("auth_logout", {});

    await cdp.send("WebAuthn.clearCredentials", { authenticatorId });
    await page.route("**/_konae/passkeys", async (route: Route) => {
      if (route.request().postDataJSON()?.credential) await set({ signupPolicy: closed });
      await route.continue();
    });
    await signUp("Late");
    await page.getByText("This app does not let people create an account with only a passkey.").waitFor();
    await page.unroute("**/_konae/passkeys");
    expect(await users()).toHaveLength(1);
    expect((await post({ purpose: "signup", name: "Forged" })).status).toBe(403);
    await page.goto(address.origin + "/_konae/login");
    expect(await page.locator("#passkey-signup").count()).toBe(0);
    expect(await page.getByText("New here? Create an account without email").count()).toBe(0);

    await set({ signupPolicy: open });
    const started = await post({ purpose: "signup", name: "Swap" });
    expect(started.status).toBe(200);
    const challenge = started.headers.get("set-cookie")!.split(";")[0];
    const { options } = await started.json() as { options: { challenge: string } };
    const clientDataJSON = Buffer.from(JSON.stringify({ type: "webauthn.create", challenge: options.challenge, origin: address.origin })).toString("base64url");
    for (const purpose of ["register", "login"]) {
      const forged = { id: "a", rawId: "a", type: "public-key", response: { clientDataJSON } };
      expect((await post({ purpose, credential: forged }, challenge)).status).toBe(403);
    }
    expect(await users()).toHaveLength(1);

    const exported = await owner.call<{ manifest: PackageManifest; downloads: Record<string, Transfer>; folder: Transfer }>("project_export", { projectId });
    for (const transfer of [exported.folder, ...Object.values(exported.downloads)]) await owner.cancel(transfer.transferId);
    expect(exported.manifest).toMatchObject({ signInMethods, signupPolicy: open });
    await kernel.stop();
    await kernel.start();
    expect(await auth()).toMatchObject({ signInMethods, signupPolicy: open });
  } finally {
    await browser.close();
    await kernel.stop();
    await rm(data, { recursive: true, force: true });
  }
}, 60000);
