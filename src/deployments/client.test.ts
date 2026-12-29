import { afterEach, describe, expect, test } from "bun:test";
import { verifyAppUser, sendAppUserVerification, HostedDatabaseClient, enableAccountMethod, createAppInvitations, deployProject, listAppUsers, managePasskey, resendAppInvitation } from "./client";
import { checksum, decodeBase64, encodeBase64 } from "../mcp/client";
import { starterProject } from "../lib/starter";

const originalFetch = globalThis.fetch;

afterEach(() => { globalThis.fetch = originalFetch; });

const noChange = { statements: [], losses: [], confirmation: null };
const askNever = async () => { throw Error("asked about a change that loses nothing"); };

describe("a schema change that loses data", () => {
  const artifact = { version: 1 as const, entrypoint: "index.html", files: { "index.html": "<main>Test</main>" } };
  const dropping = { statements: ["DROP TABLE \"notes\""], losses: [{ table: "notes", column: null, sentence: "Drops table notes and its 2 rows." }], confirmation: "c".repeat(64) };

  test("is asked about, and its confirmation goes to release_apply", async () => {
    const calls = fakeKernel((name, args) => name === "transfer_begin" ? { transferId: "t", size: args.size, sha256: args.sha256, chunkBytes: 1 << 20 } : name === "release_plan" ? { planId: "p", schema: dropping } : {});
    const asked: unknown[] = [];
    await deployProject(starterProject, "public", artifact, async (change) => { asked.push(change); return true; });
    expect(asked).toEqual([dropping]);
    expect(calls.find((call) => call.name === "release_apply")?.args).toEqual({ planId: "p", confirmSchema: "c".repeat(64) });
  });

  test("declining a data transformation reports its rows without applying it", async () => {
    const change = { statements: [], losses: [], confirmation: "c".repeat(64), transformations: [{ id: "trim-notes", definitionSha256: "d".repeat(64), before: "before", after: "after", statements: ["UPDATE notes SET body=trim(body)"], maxRows: 10, affectedRows: 2, baselineSkipped: false }] };
    const calls = fakeKernel((name, args) => name === "transfer_begin" ? { transferId: "t", size: args.size, sha256: args.sha256, chunkBytes: 1 << 20 } : name === "release_plan" ? { planId: "p", schema: change } : {});
    await expect(deployProject(starterProject, "public", artifact, async () => false)).rejects.toThrow("Nothing was published. Transition trim-notes would change 2 rows, with a limit of 10.");
    expect(calls.map((call) => call.name)).not.toContain("release_apply");
    expect(calls.at(-1)?.name).toBe("transfer_cancel");
  });

  test("publishes nothing when the owner keeps the data", async () => {
    const calls = fakeKernel((name, args) => name === "transfer_begin" ? { transferId: "t", size: args.size, sha256: args.sha256, chunkBytes: 1 << 20 } : name === "release_plan" ? { planId: "p", schema: dropping } : {});
    await expect(deployProject(starterProject, "public", artifact, async () => false)).rejects.toThrow("Nothing was published. Drops table notes and its 2 rows.");
    expect(calls.map((call) => call.name)).not.toContain("release_apply");
    expect(calls.at(-1)?.name).toBe("transfer_cancel");
  });
});

describe("deployment transfer cleanup", () => {
  for (const failedTool of ["release_plan", "release_apply"]) {
    test(`cancels its upload after ${failedTool} fails`, async () => {
      const calls: string[] = [];
      const cancelled: string[] = [];
      globalThis.fetch = (async (_input, init) => {
        const request = JSON.parse(String(init?.body));
        if (request.method.startsWith("notifications/")) return new Response(null, { status: 202 });
        if (request.method === "initialize") return Response.json({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } });
        const { name, arguments: args } = request.params;
        calls.push(name);
        let result: unknown;
        if (name === failedTool) result = { isError: true, content: [{ type: "text", text: `${name} refused` }] };
        else {
          let value: unknown = {};
          if (name === "transfer_begin") value = { transferId: `publish-upload-${calls.filter((call) => call === "transfer_begin").length}`, size: args.size, sha256: args.sha256, chunkBytes: 65_536 };
          if (name === "release_plan") value = { planId: "publish-plan", projectId: starterProject.id, schema: noChange };
          if (name === "release_read") value = { planId: args.planId, projectId: args.projectId, receipt: null, sourcesRevision: null };
          if (name === "transfer_cancel") cancelled.push(args.transferId);
          result = { structuredContent: { result: value }, content: [], isError: false };
        }
        return Response.json({ jsonrpc: "2.0", id: request.id, result });
      }) as typeof fetch;
      await expect(deployProject(starterProject, "public", { version: 1, entrypoint: "index.html", files: { "index.html": "<main>Test</main>" } }, askNever)).rejects.toThrow(`${failedTool} refused`);
      expect(calls.at(-1)).toBe("transfer_cancel");
      expect(cancelled).toEqual(["publish-upload-1", "publish-upload-2"]);
      if (failedTool === "release_plan") expect(calls).not.toContain("release_apply");
    });
  }
});

function fakeKernel(answer: (name: string, args: Record<string, unknown>) => unknown = () => ({})) {
  const calls: { name: string; args: Record<string, unknown> }[] = [];
  globalThis.fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    const request = JSON.parse(String(init?.body));
    if (request.method.startsWith("notifications/")) return new Response(null, { status: 202 });
    if (request.method === "initialize") return Response.json({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } });
    const { name, arguments: args } = request.params;
    calls.push({ name, args });
    return Response.json({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result: answer(name, args) }, content: [], isError: false } });
  }) as typeof fetch;
  return calls;
}

test("the first passkey link belongs to the account created with the requested email", async () => {
  const email = "sam@example.test";
  const link = { userId: "member", enrollmentId: "first", url: "https://app.example.test/_konae/passkeys#enroll=first", expiresAt: 123 };
  const user = { ...link, state: "pending", email: null as string | null, passkeys: [] };
  fakeKernel(() => ({ users: [user], nextCursor: null }));
  const mcp = globalThis.fetch;
  globalThis.fetch = (async (input, init) => {
    if (input !== "/_konae/owner/passkeys") return mcp(input, init);
    expect(JSON.parse(String(init?.body))).toEqual({ projectId: "project", action: "enroll", target: "Sam", email });
    return Response.json(link);
  }) as typeof fetch;
  await expect(managePasskey("project", "enroll", "Sam", { email })).rejects.toThrow("Could not confirm");
  user.email = email;
  expect(await managePasskey("project", "enroll", "Sam", { email })).toMatchObject({ url: link.url, user: { email } });
});

test("a superseded passkey reset link stays hidden even while the account is pending", async () => {
  const calls = fakeKernel(() => ({
    users: [{ userId: "member", state: "pending", enrollmentId: "newer" }], nextCursor: null,
  }));
  const mcp = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) =>
    input === "/_konae/owner/passkeys"
      ? Response.json({ userId: "member", enrollmentId: "older", url: "https://app.example.test/#enroll=old" })
      : mcp(input, init)) as typeof fetch;
  await expect(managePasskey("project", "reset", "member")).rejects.toThrow("Could not confirm");
  expect(calls).toEqual([{ name: "app_users_list", args: { projectId: "project", userId: "member" } }]);
});

test("adding passkeys keeps the other methods and signup policy", async () => {
  let state = { on: true, signInMethods: ["password", "google"], signupPolicy: { mode: "invitation" } };
  const calls = fakeKernel((name, args) => {
    if (name === "module_set") {
      expect(args.expected).toEqual(state);
      state = { ...state, ...args.options as object };
    }
    return { modules: { auth: { state } } };
  });
  await enableAccountMethod("app", "passkey");
  expect(state.signInMethods).toEqual(["password", "google", "passkey"]);
  await enableAccountMethod("app", "passkey");
  expect(calls.filter(c => c.name === "module_set")).toHaveLength(1);
  expect(state.signupPolicy.mode).toBe("invitation");
});

describe("first publish signup policy", () => {
  const artifact = { version: 1 as const, entrypoint: "index.html", files: { "index.html": "<main>Test</main>" } };

  async function uploaded(initialSignupPolicy?: { mode: "invitation"; allowlist: string[] }, passkeys = false) {
    let payload: Record<string, unknown> = {};
    fakeKernel((name, args) => {
      if (name === "transfer_begin") return { transferId: "t", size: args.size, sha256: args.sha256, chunkBytes: 1 << 20 };
      if (name === "transfer_write") payload = JSON.parse(new TextDecoder().decode(decodeBase64(String(args.data))));
      if (name === "release_plan") return { planId: "p", schema: noChange };
      return {};
    });
    await deployProject(starterProject, "private", artifact, askNever, initialSignupPolicy, undefined, passkeys ? { auth: { on: true, signInMethods: ["passkey"] } } : undefined);
    return payload;
  }

  test("sends the passkey method on first publish", async () => {
    expect(await uploaded({ mode: "invitation", allowlist: [] }, true)).toMatchObject({
      visibility: "private", initialSignupPolicy: { mode: "invitation" }, initialSignInMethods: ["passkey"],
    });
  });

  test("sends the chosen policy next to the visibility", async () => {
    expect(await uploaded({ mode: "invitation", allowlist: [] })).toMatchObject({ visibility: "private", initialSignupPolicy: { mode: "invitation", allowlist: [] } });
  });

  test("sends no policy when none is given, as a republish must", async () => {
    expect(await uploaded()).not.toHaveProperty("initialSignupPolicy");
  });

  test("sends the project's module state with the first release", async () => {
    const project = { ...starterProject, modules: { seo: { on: true, canonical: "path", image: null } } };
    let payload: Record<string, unknown> = {};
    fakeKernel((name, args) => {
      if (name === "transfer_begin") return { transferId: "t", size: args.size, sha256: args.sha256, chunkBytes: 1 << 20 };
      if (name === "transfer_write") payload = JSON.parse(new TextDecoder().decode(decodeBase64(String(args.data))));
      if (name === "release_plan") return { planId: "p", schema: noChange };
      return {};
    });
    await deployProject(project, "private", artifact, askNever, undefined, undefined, project.modules);
    expect(payload.initialModules).toMatchObject({ seo: { on: true, canonical: "path", image: null } });
  });

  test("does not send portable module state with a later release", async () => {
    const project = { ...starterProject, modules: { seo: { on: true, canonical: "path", image: null } } };
    let payload: Record<string, unknown> = {};
    fakeKernel((name, args) => {
      if (name === "transfer_begin") return { transferId: "t", size: args.size, sha256: args.sha256, chunkBytes: 1 << 20 };
      if (name === "transfer_write") payload = JSON.parse(new TextDecoder().decode(decodeBase64(String(args.data))));
      if (name === "release_plan") return { planId: "p", schema: noChange };
      return {};
    });
    await deployProject(project, "private", artifact, askNever, undefined, undefined, undefined);
    expect(payload).not.toHaveProperty("initialModules");
  });
});

describe("app users and invitations", () => {
  test("owner verification checks the user and the current password link before sharing it", async () => {
    const user = { userId: "u", email: "ana@example.com", state: "active", ownerVerifiedAt: 123, verified: true, needsPassword: true, setupId: "id" };
    const calls = fakeKernel((name) => name === "app_users_list" ? { users: [user] } : { setupUrl: "https://app.test/#setup=abc", setupId: "id", expiresAt: 900 });
    const verify = () => verifyAppUser("p", user.userId, user.email);
    expect(await verify()).toEqual({ url: "https://app.test/#setup=abc", expiresAt: 900, setupId: "id" });
    expect(calls).toEqual([
      { name: "app_user_verify", args: { projectId: "p", userId: user.userId, email: user.email } },
      { name: "app_users_list", args: { projectId: "p", userId: user.userId } },
    ]);
    user.setupId = "changed";
    await expect(verify()).rejects.toThrow("replace the password link");
    user.needsPassword = false;
    expect(await verify()).toBeUndefined();
    user.state = "suspended";
    await expect(verify()).rejects.toThrow("Could not confirm");
  });

  test("checks the verification link against the selected account before showing it", async () => {
    const user = { userId: "user-2", email: "ana@example.com", verified: false, verificationId: "current" };
    const calls = fakeKernel((name) => name === "app_users_list" ? { users: [user] } : { verificationId: "current", delivery: "queued" });
    const send = () => sendAppUserVerification("deploy/a", user.userId, user.email);
    expect(await send()).toMatchObject({ verified: false, delivery: "queued" });
    expect(calls).toEqual([
      { name: "app_user_send_verification", args: { projectId: "deploy/a", userId: user.userId, email: user.email } },
      { name: "app_users_list", args: { projectId: "deploy/a", userId: user.userId } },
    ]);
    user.verificationId = "replaced";
    await expect(send()).rejects.toThrow("Could not confirm");
    user.verified = true;
    expect(await send()).toEqual({ verified: true });
  });

  test("passes the deployment, the page and the idempotency key to the Kernel tools", async () => {
    const calls = fakeKernel((name) => name === "app_users_list" ? { users: [], nextCursor: null } : { results: [] });
    await listAppUsers("deploy/a", { limit: 25, cursor: "b@example.com", state: "suspended" });
    await createAppInvitations("deploy/a", ["ana@example.com"], "invite-key-1");
    await resendAppInvitation("deploy/a", "inv_1", "resend-key-1");
    expect(calls).toEqual([
      { name: "app_users_list", args: { projectId: "deploy/a", limit: 25, cursor: "b@example.com", state: "suspended" } },
      { name: "app_invitations_create", args: { projectId: "deploy/a", emails: ["ana@example.com"], idempotencyKey: "invite-key-1" } },
      { name: "app_invitation_resend", args: { projectId: "deploy/a", invitationId: "inv_1", idempotencyKey: "resend-key-1" } }]);
  });
});
