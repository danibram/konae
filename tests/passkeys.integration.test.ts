import { test, expect } from "bun:test";
import { chromium, type Route } from "playwright";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { Database } from "bun:sqlite";
import type { Transfer } from "../src/mcp/client";
import type { PackageManifest } from "../src/lib/portable-package";
import { dataEntries } from "../src/lib/app-folder";
import { readTar } from "../src/lib/tar";
import {
  account,
  appFetch,
  freshClient,
  kernelBinary,
  password,
  release,
  runtime,
  startKernel,
} from "./kernel-harness";

test("a private account enrolls once and returns to a private page by discoverable passkey", async () => {
  const data = await mkdtemp(join(tmpdir(), "konae-passkey-"));
  const kernel = await startKernel({
    data,
    port: 23400 + Math.floor(Math.random() * 500),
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
    const { receipt } = await release(
      owner,
      {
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
        initialSignupPolicy: { mode: "closed" },
        artifact: { version: 1, entrypoint: "index.html", files },
      },
      projectId,
    );
    const manage = async (action: string, target: string, key = "", proof = "") => {
      const response = await fetch(kernel.url + "/_konae/owner/passkeys", {
        method: "POST",
        headers: { cookie: kernel.ownerCookie, "content-type": "application/json", origin: kernel.url },
        body: JSON.stringify({ projectId, action, target, key, password: proof, confirm: target }),
      });
      if (!response.ok) throw Error(await response.text());
      const result = await response.json();
      return { userId: String(result.userId), url: String(result.url) };
    };
    const users = async () =>
      (
        await owner.call<{
          users: {
            userId: string;
            email: string | null;
            state: string;
            credentials: { id: string; revoked: number | null }[];
          }[];
        }>("app_users_list", { projectId })
      ).users;
    const link = await manage("enroll", "Dani");
    expect(await users()).toMatchObject([{ userId: link.userId, email: null, state: "pending" }]);
    for (const route of ["login", "signup", "verify", "reset", "recover", "accept"]) {
      const response = await appFetch(kernel, receipt.hostname, "/_konae/auth/" + route, {
        method: "POST",
        body: JSON.stringify({ email: "visitor@keys.test", password, token: "invalid" }),
      });
      expect(response.ok).toBe(false);
    }
    await expect(owner.call("app_user_enter", { projectId, userId: link.userId })).rejects.toThrow();
    await expect(
      owner.call("app_invitations_create", {
        projectId,
        emails: ["visitor@keys.test"],
        idempotencyKey: "invite-visitor",
      }),
    ).rejects.toThrow();
    expect(await kernel.mailbox()).toHaveLength(0);
    const browser = await chromium.launch({ executablePath: process.env.KONAE_TEST_CHROMIUM });
    try {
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
      const recovery = await manage("reset", link.userId, "", password);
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
      const exported = await owner.call<{
        manifest: PackageManifest;
        downloads: Record<string, Transfer>;
        folder: Transfer;
      }>("project_export", { projectId });
      expect(exported.manifest.signInMethods).toEqual(["passkey"]);
      const entries = readTar(await owner.download(exported.folder));
      for (const { name } of exported.manifest.contents)
        entries.push(...dataEntries(name, await owner.download(exported.downloads[name])));
      for (const item of [exported.folder, ...Object.values(exported.downloads)]) await owner.cancel(item.transferId);
      await owner.call("app_user_suspend", { projectId, userId: link.userId });
      expect((await users()).find((u) => u.userId === link.userId)?.state).toBe("suspended");
      await expect(manage("reset", link.userId, "", password)).rejects.toThrow();
      await kernel.stop();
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
        const env = { ...kernel.env, KONAE_DATA_DIR: root, KONAE_HOST_SUFFIX: suffix };
        const command = async (...args: string[]) => {
          const result = Bun.spawn([binary, ...args], { env, stdout: "pipe", stderr: "pipe" });
          const [code, out, err] = await Promise.all([
            result.exited,
            new Response(result.stdout).text(),
            new Response(result.stderr).text(),
          ]);
          if (code !== 0) throw Error(err);
          return JSON.parse(out);
        };

        let server: ReturnType<typeof Bun.spawn> | undefined;
        const stop = async () => {
          if (server) {
            server.kill();
            await server.exited;
            server = undefined;
          }
        };
        const start = async () => {
          server = Bun.spawn([binary], { env, stdout: "ignore", stderr: "inherit" });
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
    await rm(data, { recursive: true, force: true });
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
    const publish = async (id: string, mode: string) => {
      await owner.call("project_create", { projectId: id, name: id });
      const files = { "index.html": "<!doctype html><main>Legacy app</main>" };
      return (
        await release(
          owner,
          {
            project: { id, name: id, slug: id, manifest: { version: 1, visibility: "private" }, files },
            visibility: "private",
            initialSignupPolicy: { mode },
            artifact: { version: 1, entrypoint: "index.html", files },
          },
          id,
        )
      ).receipt;
    };
    const legacy = await publish("legacy", "open");
    const empty = await publish("empty", "closed");
    const concurrent = await publish("concurrent", "closed");
    const email = "existing@keys.test";
    const cookie = await account(kernel, legacy.hostname, "signup", email);
    const before = await runtime(kernel, legacy.hostname, cookie).call<{ userId: string }>("auth_session", {});
    const read = async (projectId: string) =>
      (await owner.call<{ modules: { auth: { state: { signInMethods: string[] } } } }>("modules_read", { projectId }))
        .modules.auth.state;
    const change = async (projectId: string, options: object) =>
      owner.call("module_set", { projectId, module: "auth", expected: await read(projectId), options });
    const keys = { signInMethods: ["passkey"], signupPolicy: { mode: "closed", allowlist: [] } };
    await kernel.stop();
    for (const id of [legacy.id, empty.id]) {
      const db = new Database(join(data, "apps", id, "data", "identity.sqlite"));
      try {
        db.exec(`PRAGMA foreign_keys=OFF;
        DROP TABLE passkey_challenges;
        DROP TABLE passkey_links;
        DROP TABLE passkey_audit;
        DROP TABLE passkeys;
        CREATE TABLE legacy_users(id TEXT PRIMARY KEY,email TEXT NOT NULL UNIQUE COLLATE NOCASE,password_hash TEXT NOT NULL,created_at INTEGER NOT NULL,state TEXT NOT NULL DEFAULT 'active',verified_at INTEGER);
        INSERT INTO legacy_users SELECT id,email,password_hash,created_at,state,verified_at FROM app_users;
        DROP TABLE app_users;
        ALTER TABLE legacy_users RENAME TO app_users;`);
      } finally {
        db.close();
      }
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
    await expect(change(legacy.id, keys)).rejects.toThrow("without accounts");
    expect((await read(legacy.id)).signInMethods).toEqual(["password"]);
    await change(empty.id, keys);
    expect((await read(empty.id)).signInMethods).toEqual(["passkey"]);
    await expect(change(empty.id, { signupPolicy: { mode: "open", allowlist: [] } })).rejects.toThrow("signup closed");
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
    const results = await Promise.allSettled([
      change(concurrent.id, keys),
      owner.call("app_invitations_create", {
        projectId: concurrent.id,
        idempotencyKey: "concurrent-invite",
        emails: ["first@keys.test"],
      }),
    ]);
    expect(results.filter((result) => result.status === "fulfilled")).toHaveLength(1);
    expect((await read(concurrent.id)).signInMethods).toEqual(
      results[0].status === "fulfilled" ? ["passkey"] : ["password"],
    );
  } finally {
    await kernel.stop();
    await rm(data, { recursive: true, force: true });
  }
}, 60000);
