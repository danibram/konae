import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";

async function runtime(params: string) {
  const source = await readFile(new URL("./runtime.js", import.meta.url), "utf8");
  const meta = { getAttribute: () => params };
  const document = { querySelector: () => meta };
  const window: Record<string, any> = {};
  new Function("window", "location", "document", source)(window, { pathname: "/p/demo/post" }, document);
  return window.miniapp;
}

test("page URLs reject browser-normalized cross-origin paths", async () => {
  const miniapp = await runtime("{}");
  for (const path of ["/\\evil.example/x", "/\tevil.example/x", "/\nevil.example/x"]) {
    expect(() => miniapp.page.url(path)).toThrow("An app page path must start with one slash.");
  }
  expect(miniapp.page.url("/posts/hello")).toBe("/p/demo/posts/hello");
});

test("page params always return an object", async () => {
  expect(await runtime("null").then((miniapp) => miniapp.page.params)).toEqual({});
  expect(await runtime("[]").then((miniapp) => miniapp.page.params)).toEqual({});
  expect(await runtime('{"slug":"hello"}').then((miniapp) => miniapp.page.params)).toEqual({ slug: "hello" });
});

test.each([
  ["signup", "UnknownError"], ["signup", "NotReadableError"], ["login", "UnknownError"], ["signup", "NotAllowedError"],
])("passkey %s stops before verification on %s", async (purpose, name) => {
  const source = await readFile(new URL("./runtime.js", import.meta.url), "utf8");
  const window: Record<string, any> = {};
  const requests: string[] = [];
  const request = async (path: string) => {
    requests.push(path);
    return Response.json({ purpose, options: {} });
  };
  const cause = new DOMException("Device prompt failed.", name);
  const fail = async () => { throw cause; };
  const credential = { parseCreationOptionsFromJSON: () => ({}), parseRequestOptionsFromJSON: () => ({}) };
  new Function("window", "location", "document", "navigator", "PublicKeyCredential", "fetch", source)(
    window, { pathname: "/" }, {}, { credentials: { create: fail, get: fail } }, credential, request,
  );
  const auth = window.miniapp.auth;
  const result = purpose === "signup" ? auth.signUpWithPasskey({ name: "Ana" }) : auth.signInWithPasskey();
  const expected = name === "NotAllowedError" ? { code: "passkey.unconfirmed", message: "No passkey confirmed. Try again." } : { code: "passkey.device" };
  await expect(result).rejects.toMatchObject({ ...expected, cause });
  expect(requests).toEqual(["/_konae/passkeys"]);
});

test.each(["parse", "null", "encode"])("passkey signup handles a %s failure before verification", async (phase) => {
  const source = await readFile(new URL("./runtime.js", import.meta.url), "utf8");
  const window: Record<string, any> = {};
  let calls = 0;
  const request = async () => {
    calls++;
    return Response.json({ purpose: "signup", options: {} });
  };
  const create = async () => phase === "null" ? null : { toJSON() { throw Error("encoding failed"); } };
  const credential = { parseCreationOptionsFromJSON() {
    if (phase === "parse") throw Error("invalid options");
    return {};
  } };
  new Function("window", "location", "document", "navigator", "PublicKeyCredential", "fetch", source)(
    window, { pathname: "/" }, {}, { credentials: { create } }, credential, request,
  );
  await expect(window.miniapp.auth.signUpWithPasskey({ name: "Ana" })).rejects.toMatchObject({ code: "passkey.device" });
  expect(calls).toBe(1);
});

async function signInFrom(address: string, act: (auth: Record<string, any>) => unknown = (auth) => auth.signIn(), signedIn = false) {
  const source = await readFile(new URL("./runtime.js", import.meta.url), "utf8");
  const opened: string[] = [];
  const answer = globalThis.fetch;
  globalThis.fetch = (async (_: string, init: RequestInit) => {
    const { id, method } = JSON.parse(String(init.body));
    if (!signedIn) return Response.json({ error: "Sign in to use Konae MCP." }, { status: 401 });
    if (method === "notifications/initialized") return new Response(null, { status: 202 });
    return Response.json({ jsonrpc: "2.0", id, result: { structuredContent: { result: { userId: "ana", name: "Ana", role: "member" } } } });
  }) as unknown as typeof fetch;
  try {
    const window: Record<string, any> = {};
    const { pathname, search, hash } = new URL(address, "http://app.test");
    new Function("window", "location", "document", "history", source)(window, { pathname, search, hash, assign: (url: string) => opened.push(url) }, {}, { replaceState() {} });
    await act(window.miniapp.auth);
  } finally { globalThis.fetch = answer; }
  expect(opened).toHaveLength(1);
  const { pathname, searchParams, hash } = new URL(opened[0], "http://app.test");
  return [pathname, searchParams.get("returnTo"), ...(hash ? [hash] : [])];
}

test("signing in opens the login page and names the page to return to, when a private app answers 401", async () => {
  expect(await signInFrom("/p/demo/")).toEqual(["/p/demo/_konae/login", "/"]);
  expect(await signInFrom("/p/demo/note.html?id=12#end")).toEqual(["/p/demo/_konae/login", "/note.html?id=12", "#end"]);
  expect(await signInFrom("/note.html", (auth) => auth.signIn({ returnTo: "/orders.html" }))).toEqual(["/_konae/login", "/orders.html"]);
  expect(await signInFrom("/note.html?id=12#key=private", (auth) => auth.signInWithGoogle())).toEqual(["/_konae/auth/google/start", "/note.html?id=12"]);
  expect(await signInFrom("/#/notes/12", (auth) => auth.signInWithGoogle())).toEqual(["/_konae/auth/google/start", "/#/notes/12"]);
});

test("an access screen of the app returns to the page the person wanted, and never puts a link token in a query", async () => {
  const screen = "/auth/sign-in.html?returnTo=%2Fnote.html%3Fid%3D12";
  await expect(signInFrom(screen, (auth) => auth.continueToApp())).rejects.toThrow("Sign in before continuing to the app.");
  expect(await signInFrom(screen, (auth) => auth.continueToApp(), true)).toEqual(["/_konae/login", "/note.html?id=12"]);
  expect(await signInFrom(`${screen}#end`, (auth) => auth.continueToApp(), true)).toEqual(["/_konae/login", "/note.html?id=12", "#end"]);
  expect(await signInFrom(screen, (auth) => auth.signInWithGoogle())).toEqual(["/_konae/auth/google/start", "/note.html?id=12"]);
  expect(await signInFrom(screen)).toEqual(["/_konae/login", screen]);
  expect(await signInFrom("/auth/sign-in.html", (auth) => auth.signIn({ returnTo: "/orders.html?n=1" }))).toEqual(["/_konae/login", "/auth/sign-in.html?returnTo=%2Forders.html%3Fn%3D1"]);
  expect(await signInFrom("/auth/invitation.html#invitation=secret")).toEqual(["/_konae/login", "/"]);
  expect(await signInFrom("/auth/invitation.html#invitation=secret", (auth) => auth.continueToApp(), true)).toEqual(["/_konae/login", "/"]);
  expect(await signInFrom("/join.html#invitation=the-apps-own-code")).toEqual(["/_konae/login", "/join.html", "#invitation=the-apps-own-code"]);
});
