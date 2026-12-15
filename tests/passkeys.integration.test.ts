import { test, expect } from "bun:test";
import { chromium } from "playwright";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { appFetch, password, release, runtime, startKernel } from "./kernel-harness";

test("a private account enrolls once and returns to a private page by discoverable passkey", async () => {
  const data = await mkdtemp(join(tmpdir(), "konae-passkey-"));
  const kernel = await startKernel({ data, port: 23400 + Math.floor(Math.random() * 500), setupKey: "test-passkey-owner-setup", ownerEmail: "owner@keys.test" });
  try {
    const projectId = "personal_keys";
    const { owner } = kernel;
    await owner.call("project_create", { projectId, name: "Personal" });
    const files = { "index.html": "<!doctype html><main>Private notes</main>", "notes.html": "<!doctype html><main>My notes</main>" };
    const { receipt } = await release(owner, {
      project: { id: projectId, name: "Personal", slug: "personal", manifest: { version: 1, visibility: "private" }, files },
      visibility: "private", initialSignInMethods: ["passkey"], initialSignupPolicy: { mode: "closed" },
      artifact: { version: 1, entrypoint: "index.html", files },
    }, projectId);
    const manage = async (action: string, target: string, key = "", proof = "") => {
      const response = await fetch(kernel.url + "/_konae/owner/passkeys", {
        method: "POST", headers: { cookie: kernel.ownerCookie, "content-type": "application/json", origin: kernel.url },
        body: JSON.stringify({ projectId, action, target, key, password: proof, confirm: target }),
      });
      if (!response.ok) throw Error(await response.text());
      const result = await response.json();
      return { userId: String(result.userId), url: String(result.url) };
    };
    const users = async () => (await owner.call<{ users: { userId: string; email: string | null; state: string; credentials: { id: string; revoked: number | null }[] }[] }>("app_users_list", {projectId})).users;
    const link = await manage("enroll", "Dani");
    expect(await users()).toMatchObject([{userId: link.userId, email: null, state: "pending"}]);
    for (const route of ["login","signup","verify","reset","recover","accept"]) {
      const response = await appFetch(kernel,receipt.hostname,"/_konae/auth/"+route,{ method: "POST",body: JSON.stringify({email:"visitor@keys.test",password,token:"invalid"})});
      expect(response.ok).toBe(false);
    }
    await expect(owner.call("app_user_enter",{projectId,userId:link.userId})).rejects.toThrow();
    await expect(owner.call("app_invitations_create",{projectId,emails:["visitor@keys.test"],idempotencyKey:"invite-visitor"})).rejects.toThrow();
    expect(await kernel.mailbox()).toHaveLength(0);
    const browser = await chromium.launch({executablePath: process.env.KONAE_TEST_CHROMIUM});
    try {
      const page = await browser.newPage();
      page.setDefaultTimeout(5000);
      const cdp = await page.context().newCDPSession(page);
      await cdp.send("WebAuthn.enable");
      const device = () => cdp.send("WebAuthn.addVirtualAuthenticator",{options:{protocol:"ctap2",transport:"internal",hasResidentKey:true,hasUserVerification:true,isUserVerified:true,automaticPresenceSimulation:true,defaultBackupEligibility:true,defaultBackupState:true}});
      const first = await device();
      const session = async () => {
        const cookie = (await page.context().cookies(receipt.url)).find(c => c.name.endsWith("app_session"));
        return cookie && runtime(kernel, receipt.hostname, cookie.name + "=" + cookie.value);
      };
      const click = async (name:string, expected:string) => {
        await page.getByRole("button",{name}).click();
        await page.getByText(expected,{exact:true}).or(page.locator("[role=alert]:not(:empty)")).first().waitFor();
        const error = await page.locator("[role=alert]").allTextContents();
        if (error[0]) throw Error(error[0]);
      };
      await page.goto(link.url);
      expect(await session()).toBeUndefined();
      await click("Create passkey","Private notes");
      expect(await (await session())?.call("auth_session",{})).toMatchObject({userId:link.userId,name:"Dani"});
      await page.goto(link.url);
      await page.getByRole("button").click();
      await page.locator("[role=alert]:not(:empty)").waitFor();
      await (await session())?.call("auth_logout",{});
      const notes = new URL("/notes.html",receipt.url).href;
      await page.goto(notes);
      await click("Sign in with a passkey","My notes");
      expect(page.url()).toBe(notes);
      expect((await cdp.send("WebAuthn.getCredentials",first)).credentials[0].isResidentCredential).toBe(true);
      const [user] = await users();
      expect(user.credentials).toHaveLength(1);
      await expect(manage("reset",link.userId)).rejects.toThrow();
      await manage("revoke",link.userId,user.credentials[0].id);
      await page.reload();
      await page.getByRole("button",{name:"Sign in with a passkey"}).waitFor();
      const recovery = await manage("reset",link.userId,"",password);
      expect(recovery.userId).toBe(link.userId);
      await cdp.send("WebAuthn.removeVirtualAuthenticator",first);
      await device();
      await page.goto(recovery.url);
      await click("Create passkey","Private notes");
      expect(await (await session())?.call("auth_session",{})).toMatchObject({userId:link.userId});
      await owner.call("app_user_suspend",{projectId,userId:link.userId});
      expect((await users())[0].state).toBe("suspended");
      await expect(manage("reset",link.userId,"",password)).rejects.toThrow();
    } finally { await browser.close(); }
  } finally { await kernel.stop(); await rm(data,{recursive:true,force:true}); }
}, 60000);
