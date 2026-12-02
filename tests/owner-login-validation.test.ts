import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const ownerLogin = readFileSync(new URL("../kernel-rs/konae/src/owners/login.html", import.meta.url), "utf8");

function section(start: string, end: string) {
  const from = ownerLogin.indexOf(start);
  const to = ownerLogin.indexOf(end, from);
  expect(from).toBeGreaterThanOrEqual(0);
  expect(to).toBeGreaterThan(from);
  return ownerLogin.slice(from, to);
}

test("same-tab verification keeps signup state but validates the new password", async () => {
  const password = { value: "x" };
  const hintMessages: string[] = [];
  const requests: Array<{ path: string; body: Record<string, string> }> = [];
  let currentView = "#auth";
  const answerForm = {
    id: "answer",
    querySelector(selector: string) {
      return selector.includes("email") ? null : password;
    },
    onsubmit: undefined as ((event: { preventDefault(): void; currentTarget: unknown }) => Promise<void>) | undefined,
  };
  const context = {
    signup: true,
    emailVerificationRequired: true,
    linkPurpose: null as string | null,
    linkToken: null as string | null,
    location: { hash: "#verification=verify-token", pathname: "/_konae/owner/login", search: "" },
    history: { replaceState() {} },
    URLSearchParams,
    window: {},
    document: { querySelector() { return null; } },
    show(view: string) { currentView = view; },
    $: (selector: string) => selector === "#answer"
      ? answerForm
      : { closest: () => ({ firstChild: { textContent: "" } }) },
    invalid(_input: unknown, message: string) { hintMessages.push(message); },
    busy() {},
    async post(path: string, body: Record<string, string>) {
      requests.push({ path, body });
      return { status: 200, body: {} };
    },
    async session() { return { signedIn: true }; },
    async signedIn() {},
    FormData: class {
      constructor(_form: unknown) {}
      get(name: string) { return name === "password" ? password.value : null; }
    },
  };

  runInNewContext([
    section("function openAccountLinkFromFragment(){", "window.addEventListener('hashchange',openAccountLinkFromFragment);"),
    section("function validate(", "$('#mode').onclick="),
    section("$('#answer').onsubmit=", "$('#new-link').onclick="),
  ].join("\n"), context);

  expect(runInNewContext("openAccountLinkFromFragment()", context)).toBe(true);
  expect(context.signup).toBe(true);
  expect(currentView).toBe("#answer");
  const signupAuthForm = {
    id: "auth",
    querySelector(selector: string) { return selector.includes("email") ? null : password; },
  };
  expect(runInNewContext("validate(signupAuthForm, false, false)", { ...context, signupAuthForm })).toBe(true);

  await answerForm.onsubmit!({ preventDefault() {}, currentTarget: answerForm });
  expect(hintMessages).toEqual(["Use at least 8 characters."]);
  expect(currentView).toBe("#answer");
  expect(requests).toEqual([]);

  password.value = "valid-test-password";
  await answerForm.onsubmit!({ preventDefault() {}, currentTarget: answerForm });
  expect(requests).toEqual([{ path: "/_konae/owner/verify", body: { token: "verify-token", password: "valid-test-password" } }]);
});

test("optional-verification signup still requires a password", () => {
  const messages: string[] = [];
  const signupForm = {
    id: "auth",
    querySelector(selector: string) { return selector.includes("email") ? null : { value: "x" }; },
  };
  const context = { signup: true, emailVerificationRequired: false, invalid(_input: unknown, message: string) { messages.push(message); } };
  runInNewContext(section("function validate(", "$('#mode').onclick="), context);

  expect(runInNewContext("validate(signupForm, false, false)", { ...context, signupForm })).toBe(false);
  expect(messages).toEqual(["Use at least 8 characters."]);
});

test("owner sign-in uses the validated editor URL and new owners start at the project list", () => {
  const location = { origin: "https://editor.example.test" };
  const context = { URL, location, consent: false, returnTo: "/app/notes?tab=files#file", editor: true };
  runInNewContext([
    section("function editorReturnUrl(", "let shownWhat="),
    "const editorReturn=editorReturnUrl(returnTo);",
    section("function signInDestination(", "async function signedIn("),
  ].join("\n"), context);
  expect(runInNewContext("signInDestination('login')", context)).toBe("https://editor.example.test/app/notes?tab=files#file");
  expect(runInNewContext("signInDestination('signup')", context)).toBe("/");
  expect(runInNewContext("signInDestination('verified')", context)).toBe("/");
  expect(runInNewContext("editorReturnUrl('/_konae/owner/login')", context)).toBeNull();
});

test("the token summary keeps the submitted permissions and shows the server's expiry", async () => {
  const scopeChoice = { value: "read" };
  const duration = { value: "604800" };
  const serverExpiry = 3_600_000;
  const fields = new Map<string, { textContent: string }>();
  const field = (selector: string) => {
    if (!fields.has(selector)) fields.set(selector, { textContent: "" });
    return fields.get(selector);
  };
  const context = {
    $: (selector: string) => {
      switch (selector) {
        case "input[name=reach]:checked": return { value: "all" };
        case "input[name=scopes]:checked": return scopeChoice;
        case "#ttl": return duration;
        case "#token": return { classList: { remove() {} }, dataset: {} };
        case "#copy": return { dataset: {}, focus() {} };
        case "#copy-command": return { dataset: {} };
        case "#token-result": return { scrollIntoView() {} };
        default: return field(selector);
      }
    },
    lastToken: "",
    tokenId: "",
    copied: true,
    shownWhat: "",
    busy() {},
    fail(_selector: string, error: unknown) { throw error; },
    async tool(name: string, request: unknown) {
      expect(name).toBe("token_create");
      expect(request).toEqual({ scopes: ["read"], projectIds: [], ttlSeconds: 604800 });
      scopeChoice.value = "read,write,publish";
      duration.value = "2592000";
      return { token: "fixture-token", tokenId: "fixture-id", expiresAt: serverExpiry };
    },
    describe(scopes: string[], projects: string[], expiresAt: number) {
      return [scopes.join(","), projects.length, expiresAt].join(" ");
    },
    claudeLine() { return "fixture command"; },
    async refreshTokens() {},
  };
  runInNewContext(section("async function create(){", "$('#token').onclick="), context);
  await runInNewContext("create()", context);
  expect(fields.get("#token-summary")?.textContent).toBe(`read 0 ${serverExpiry}`);
});
