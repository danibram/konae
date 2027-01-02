import { devices, expect, test, type Page } from "playwright/test";
import { createProject, mcpClientFor, openSettings, showSection, signInApp, signupOwner, confirmProjectCreation, expectSavedSources, saveFixtureSources } from "./helpers";

test.beforeEach(async ({ page }) => {
  const client = `198.51.100.${1 + Math.floor(Math.random() * 254)}`;
  expect((await signupOwner(page, client, `owner-${crypto.randomUUID()}@example.test`)).ok).toBe(true);
});

async function deployDialog(page: Page) {
  await page.getByRole("banner").getByRole("button", { name: /^Deploy( changes)?$/ }).click();
  return page.getByRole("dialog");
}

async function liveAccounts(page: Page) {
  const client = await mcpClientFor(page);
  const projectId = new URL(page.url()).pathname.split("/").at(-1);
  const result = await client.call<{ modules: { auth: { state: Record<string, unknown> } } }>("modules_read", { projectId });
  return result.modules.auth.state;
}

test("a private family app tests two identities and publishes with passkeys only", async ({ page }) => {
  await createProject(page, "Family notes", "notes");
  await showSection(page, "Preview");
  const actor = page.getByRole("combobox", { name: "Test as", exact: true });
  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await actor.selectOption("alice");
  await preview.getByPlaceholder("Keep a thought…").fill("Alice only");
  await preview.getByRole("button", { name: "Save", exact: true }).click();
  await expect(preview.getByText("Alice only")).toBeVisible();
  await actor.selectOption("bob");
  await expect(preview.getByText("No notes yet. Start with one thought.")).toBeVisible();
  await expect(preview.getByText("Alice only")).toHaveCount(0);

  const dialog = await deployDialog(page);
  await expect(dialog.getByLabel("Who can create an app account")).toHaveValue("invitation");
  await dialog.getByLabel("How people sign in").selectOption("personal");
  await expect(dialog.getByLabel("Who can create an app account")).toHaveCount(0);
  await expect(dialog).toContainText("Only people you invite can enter");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  await expect(dialog).toContainText("Nobody can enter yet.");
  await expect(dialog.getByRole("button", { name: "Create my account and enter" })).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Invite yourself" })).toHaveCount(0);
  expect(await liveAccounts(page)).toMatchObject({ on: true, signupPolicy: { mode: "invitation" }, signInMethods: ["passkey"] });
  await dialog.getByRole("button", { name: "Manage users" }).click();
  await expect(page.getByRole("banner").locator(".app-status-access")).toHaveText("Private");
  const users = page.getByRole("region", { name: "App users" });
  await expect(users.getByText("No app accounts yet.", { exact: false })).toBeVisible();
  await users.getByRole("button", { name: "Create user", exact: true }).click();
  await dialog.getByLabel("Display name").fill("Family guest");
  await dialog.getByRole("button", { name: "Create user and register passkey" }).click();
  await expect(dialog.locator("svg").filter({ hasText: "Scan to register a passkey" })).toHaveCount(1);
  await expect(users.getByRole("row", { name: /Family guest/ })).toContainText("Pending");
  await dialog.getByRole("button", { name: "Done" }).click();
  await users.getByRole("button", { name: "Create user", exact: true }).click();
  await dialog.getByLabel("Display name").fill("Second guest");
  await dialog.getByRole("button", { name: "Create user and register passkey" }).click();
  await expect(users.getByRole("row", { name: /Second guest/ })).toContainText("Waiting for passkey");
  await dialog.getByRole("button", { name: "Cancel link" }).click();
  await expect(dialog.getByText("Link cancelled.")).toBeVisible();
  await expect(dialog.getByRole("link", { name: /Create passkey on/ })).toHaveCount(0);
  const client = await mcpClientFor(page);
  const result = await client.call<{ users: { name: string; enrollmentExpiresAt: number | null }[] }>("app_users_list", { projectId: new URL(page.url()).pathname.split("/").at(-1) });
  expect(result.users).toHaveLength(2);
  expect(result.users.find((u) => u.name === "Family guest")?.enrollmentExpiresAt).toBeGreaterThan(Date.now() / 1000);
  expect(result.users.find((u) => u.name === "Second guest")?.enrollmentExpiresAt).toBeNull();
});

test("a public app accepts visitors while customers need an invitation and can add passkeys", async ({ page, context }) => {
  await createProject(page, "Customer notes", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByRole("radio", { name: /^Public/ }).check();
  await expect(dialog.getByLabel("How people sign in").locator('option[value="personal"]')).toHaveCount(0);
  await dialog.getByLabel("Who can create an app account").selectOption("invitation");
  await dialog.getByLabel("How people sign in").selectOption("optional");
  await dialog.getByRole("button", { name: "Deploy public", exact: true }).click();
  await expect(dialog).toContainText("New app accounts: Invitation only.");
  await expect(dialog.getByRole("button", { name: "Copy address" })).toBeVisible();
  expect(await liveAccounts(page)).toMatchObject({ on: true, signupPolicy: { mode: "invitation" }, signInMethods: ["password", "passkey"] });
  const url = await dialog.locator("a.published-url").getAttribute("href");
  const visitor = await context.newPage();
  await visitor.goto(url!);
  await expect(visitor.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await dialog.getByRole("button", { name: "Invite people" }).click();
  await expect(page.getByRole("region", { name: "App users" }).getByLabel("Email addresses")).toBeFocused();
  const signIn = await openSettings(page, "Users");
  await expect(signIn.getByLabel("Who can create an app account")).toHaveValue("invitation");
  const passkeys = signIn.getByRole("switch", { name: "Passkeys", exact: true });
  await passkeys.click();
  await expect(passkeys).toHaveAttribute("aria-checked", "false");
  expect(await liveAccounts(page)).toMatchObject({ signupPolicy: { mode: "invitation" }, signInMethods: ["password"] });
  await passkeys.click();
  await expect(passkeys).toHaveAttribute("aria-checked", "true");
  expect(await liveAccounts(page)).toMatchObject({ signupPolicy: { mode: "invitation" }, signInMethods: ["password", "passkey"] });
  await signIn.getByLabel("Who can create an app account").selectOption("allowlist");
  await signIn.getByLabel("Allowed emails and domains").fill("Ana@Example.com, ana@example.com\n@Example.org");
  await signIn.getByRole("button", { name: "Save changes" }).click();
  await expect(signIn.getByText("Saved. The live app uses it now.")).toBeVisible();
  expect(await liveAccounts(page)).toMatchObject({ signupPolicy: { mode: "allowlist", allowlist: ["ana@example.com", "@example.org"] } });
  await openSettings(page, "Rules");
  const access = page.getByRole("combobox", { name: "Who can open the app", exact: true });
  const status = page.getByRole("banner").locator(".app-status-access");
  await access.selectOption("private");
  await expect(page.getByText("The app is private now.")).toBeVisible();
  await expect(status).toHaveText("Private");
  await visitor.reload();
  await expect(visitor.getByRole("heading", { name: "Sign in", exact: true })).toBeVisible();
  await expectSavedSources(page, { manifest: { visibility: "private" } });
  await deployDialog(page);
  await expect(dialog).toContainText("Private");
  await page.keyboard.press("Escape");
  await access.selectOption("public");
  await dialog.getByRole("button", { name: "Make it public", exact: true }).click();
  await expect(page.getByText("The app is public now.")).toBeVisible();
  await visitor.reload();
  await expect(visitor.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
});

test("a public page without sign-in deploys without enabling app accounts", async ({ page }) => {
  await page.goto("/");
  const client = await mcpClientFor(page);
  const projectId = `hours-${crypto.randomUUID()}`;
  const project = {
    id: projectId, name: "Hours", slug: projectId, manifest: { version: 1, visibility: "public" } as const,
    directories: [], updatedAt: Date.now(), files: { "index.html": "<main>Open daily</main>" },
  };
  await client.call("project_create", { projectId, name: project.name, slug: project.slug, manifest: project.manifest });
  await saveFixtureSources(page, { ...project, revision: 0 });
  await page.goto(`/app/${projectId}`);
  const dialog = await deployDialog(page);
  await expect(dialog.getByLabel("Who can create an app account")).toHaveCount(0);
  await expect(dialog.getByLabel("How people sign in")).toHaveCount(0);
  await dialog.getByRole("button", { name: "Deploy public", exact: true }).click();
  await expect(dialog).toContainText("App accounts are off.");
  expect(await liveAccounts(page)).toMatchObject({ on: false });
  await dialog.getByRole("button", { name: "Done" }).click();
  let unreadable = true;
  await page.route("**/mcp", async (route) => {
    if (unreadable && route.request().postData()?.includes('"modules_read"')) {
      await route.fulfill({ status: 503, body: "Temporary failure reading accounts." });
    } else await route.continue();
  });
  await deployDialog(page);
  await expect(dialog.getByRole("button", { name: /^Deploy (changes|again)$/ })).toBeDisabled();
  const retry = dialog.getByRole("button", { name: "Check again" });
  await expect(retry).toBeVisible();
  unreadable = false;
  await retry.click();
  await expect(dialog.getByRole("button", { name: /^Deploy (changes|again)$/ })).toBeEnabled();
  await expect(dialog).toContainText("App accounts are off.");
});

test("the first account in a public form only sees messages after the owner grants inbox access", async ({ page, context }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "Public form", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText(/Anyone can send a message.*inbox/);
  await confirmProjectCreation(page);
  await deployDialog(page);
  await dialog.getByRole("button", { name: "Deploy public", exact: true }).click();
  const url = await dialog.locator("a.published-url").getAttribute("href");
  const visitor = await context.newPage();
  await visitor.goto(url!);
  await visitor.getByLabel("Your name").fill("Visitor");
  await visitor.getByLabel("Your email").fill("visitor@example.test");
  await visitor.getByLabel("Message").fill("Where is the meeting?");
  await visitor.getByRole("button", { name: "Send", exact: true }).click();
  await expect(visitor.getByText("Sent. Thank you.")).toBeVisible();
  const client = await mcpClientFor(page);
  const projectId = new URL(page.url()).pathname.split("/").at(-1);
  const invited = await client.call<{ results: { acceptUrl: string }[] }>("app_invitations_create", { projectId, emails: ["staff@example.test"], idempotencyKey: "invite-form-staff" });
  await visitor.goto(invited.results[0].acceptUrl);
  await visitor.getByLabel(/Choose a password/).fill("App-test-password-2026");
  await visitor.getByRole("button", { name: "Accept and enter", exact: true }).click();
  await expect(visitor.locator("#identity")).not.toBeEmpty();
  await expect(visitor.locator("#inbox")).toBeHidden();
  await dialog.getByRole("button", { name: "Choose who reads the inbox" }).click();
  await page.getByRole("button", { name: "Give inbox access" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Give inbox access" }).click();
  await expect(page.getByText(/Inbox access confirmed/)).toBeVisible();
  await visitor.reload();
  await expect(visitor.locator("#inbox")).toContainText("Where is the meeting?");
  await page.getByRole("button", { name: "Remove inbox access" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Remove inbox access" }).click();
  await expect(page.getByText(/Inbox access removed/)).toBeVisible();
  await visitor.reload();
  await expect(visitor.locator("#identity")).not.toBeEmpty();
  await expect(visitor.locator("#inbox")).toBeHidden();
});

test("Users keeps accounts, invitations and signup together across settings changes", async ({ page }) => {
  await createProject(page, "Unified settings", "notes");
  const users = await openSettings(page, "Users");
  await expect(users.getByRole("group", { name: "First deploy" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Settings sections" }).getByRole("button", { name: "Sign-in" })).toHaveCount(0);
  await users.getByRole("button", { name: "Deploy", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Who can create an app account").selectOption("invitation");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  await dialog.getByRole("button", { name: "Invite people", exact: true }).click();
  await expect(users.getByRole("group", { name: "App accounts", exact: true })).toBeVisible();
  await expect(users.getByRole("group", { name: "Invitations", exact: true }).getByLabel("Email addresses")).toBeVisible();
  await users.getByRole("button", { name: "Signup and sign-in" }).click();
  const signup = users.getByRole("group", { name: "Signup and sign-in" });
  await signup.getByLabel("Who can create an app account").selectOption("allowlist");
  await signup.getByLabel("Allowed emails and domains").fill("@example.test");
  await openSettings(page, "Rules");
  await openSettings(page, "Users");
  await expect(signup.getByLabel("Allowed emails and domains")).toHaveValue("@example.test");
  await signup.getByRole("button", { name: "Save changes" }).click();
  await expect(signup.getByText("Saved. The live app uses it now.")).toBeVisible();
  expect(await liveAccounts(page)).toMatchObject({ signupPolicy: { mode: "allowlist", allowlist: ["@example.test"] } });
});

test("the owner lets people create an account with only a passkey", async ({ page, context }) => {
  await createProject(page, "Open notes", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByRole("radio", { name: /^Public/ }).check();
  await dialog.getByLabel("Who can create an app account").selectOption("open");
  await dialog.getByRole("button", { name: "Deploy public", exact: true }).click();
  const url = (await dialog.locator("a.published-url").getAttribute("href"))!;
  await dialog.getByRole("button", { name: "Done" }).click();
  const signIn = await openSettings(page, "Users");
  const option = signIn.getByRole("switch", { name: "Let people create an account with only a passkey" });
  await expect(option).toHaveAttribute("aria-checked", "false");
  await option.click();
  await signIn.getByRole("button", { name: "Save changes" }).click();
  await expect(signIn.getByText("Saved. The live app uses it now.")).toBeVisible();
  const open = { mode: "open", allowlist: [], passkeys: true };
  expect(await liveAccounts(page)).toMatchObject({ signupPolicy: open, signInMethods: ["password", "passkey"] });
  await page.screenshot({ path: test.info().outputPath("settings.png"), fullPage: true });

  const visitor = await context.newPage();
  await virtualPasskey(visitor);
  await visitor.goto(new URL("/_konae/login", url).href);
  await visitor.getByText("New here? Create an account without email").click();
  await visitor.screenshot({ path: test.info().outputPath("mixed.png"), fullPage: true });

  await signIn.getByRole("switch", { name: "Passkeys", exact: true }).click();
  await expect(option).toHaveAttribute("aria-checked", "false");
  expect((await liveAccounts(page)).signupPolicy).toEqual({ mode: "open", allowlist: [] });
  await option.click();
  await signIn.getByRole("button", { name: "Save changes" }).click();
  await expect(option).toHaveAttribute("aria-checked", "true");
  await expect(signIn.getByRole("switch", { name: "Passkeys", exact: true })).toHaveAttribute("aria-checked", "true");
  await signIn.getByLabel("Who can create an app account").selectOption("invitation");
  await signIn.getByRole("button", { name: "Use passkeys only" }).click();
  await expect(signIn.getByText("Passkeys are now the only way to sign in.")).toBeVisible();
  expect(await liveAccounts(page)).toMatchObject({ signupPolicy: open, signInMethods: ["passkey"] });
  await expect(signIn.getByLabel("Who can create an app account")).toHaveValue("open");
  await expect(signIn.getByRole("button", { name: "Save changes" })).toHaveCount(0);
  await page.screenshot({ path: test.info().outputPath("settings-only.png"), fullPage: true });

  await visitor.reload();
  await visitor.screenshot({ path: test.info().outputPath("only.png"), fullPage: true });
  await visitor.getByLabel("Your name").fill("Ana");
  await visitor.getByRole("button", { name: "Create account with a passkey" }).click();
  await expect(visitor.getByPlaceholder("Keep a thought…")).toBeVisible();
  await signIn.getByRole("button", { name: "Refresh app accounts" }).click();
  await expect(signIn.getByRole("row", { name: /Ana/ })).toContainText("Active");
  await expect(signIn.getByRole("button", { name: "Use email and password" })).toBeDisabled();

  const again = await deployDialog(page);
  await expect(again).toContainText("Anyone can create an account with a name and a passkey");
  await expect(again.getByRole("button", { name: /^Deploy (again|changes)$/ })).toBeEnabled();
});

test("the owner creates a separate app account from the first deployment receipt", async ({ page, context }) => {
  await createProject(page, "Personal notes", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByLabel("How people sign in").selectOption("personal");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  await expect(dialog).toContainText("Nobody can enter yet.");
  await dialog.getByLabel("Display name").fill("Alex");
  const opened = context.waitForEvent("page");
  await dialog.getByRole("button", { name: "Create my account and enter" }).click();
  const app = await opened;
  await virtualPasskey(app);
  await expect(app.getByRole("button", { name: "Create passkey" })).toBeVisible();
  expect(await app.evaluate(() => window.opener === null)).toBe(true);
  await app.getByRole("button", { name: "Create passkey" }).click();
  await expect(app.getByPlaceholder("Keep a thought…")).toBeVisible();
  await page.bringToFront();
  await expect(dialog.getByRole("button", { name: "Create my account and enter" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Manage users" }).click();
  const account = page.getByRole("row", { name: /Alex/ });
  await expect(account).toContainText("Active");
  await expect(account).not.toContainText("Email not verified");
  await expect(account.getByText("Open as")).toHaveCount(0);
  await account.getByRole("button", { name: "Passkeys" }).click();
  const reset = page.getByRole("dialog", { name: "Manage passkeys" });
  await reset.getByText("Reset access", { exact: true }).click();
  await expect(reset).toContainText("take over this account");
  const userId = await account.locator(".access-user-id").innerText();
  await reset.getByLabel("Your Konae password").fill("Owner-test-password-2026");
  const issue = reset.getByRole("button", { name: "Revoke all and issue link" });
  await expect(issue).toBeDisabled();
  await reset.getByLabel("Enter the account ID").fill(userId);
  await issue.click();
  await expect(issue).toHaveCount(0);
  await expect(page.getByRole("link", { name: /Create passkey on/ })).toBeVisible();
  await app.reload();
  await expect(app.getByRole("button", { name: "Sign in with a passkey" })).toBeVisible();
  await page.getByRole("button", { name: "Cancel link" }).click();
  await expect(page.getByText("Link cancelled.")).toBeVisible();
});

test("an emailed member of a passkeys-only app can recover the same account", async ({ page, context }) => {
  const path = await createProject(page, "Invited notes", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByLabel("How people sign in").selectOption("personal");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  await expect(dialog.getByRole("button", { name: "Manage users" })).toBeVisible();

  const client = await mcpClientFor(page);
  const projectId = path.split("/").at(-1);
  const email = "invited@example.test";
  const { results } = await client.call<{ results: { acceptUrl: string }[] }>("app_invitations_create", {
    projectId, emails: [email], idempotencyKey: "invite-member",
  });
  const account = async () => {
    const { users } = await client.call<{ users: { userId: string; state: string; verified: boolean; passkeys: { id: string }[] }[] }>("app_users_list", { projectId });
    expect(users).toHaveLength(1);
    return users[0];
  };
  const invited = await account();
  expect(invited).toMatchObject({ state: "pending", verified: false });
  await dialog.getByRole("button", { name: "Manage users" }).click();
  const manage = page.getByRole("button", { name: "Manage passkeys for " + email });
  const keys = page.getByRole("dialog", { name: "Manage passkeys" });
  await manage.click();
  await expect(keys.getByRole("button", { name: "Create first passkey" })).toBeVisible();
  await expect(keys.getByText("Reset access")).toHaveCount(0);
  await keys.getByRole("button", { name: "Close", exact: true }).click();

  const app = await context.newPage();
  await virtualPasskey(app);
  await app.goto(results[0].acceptUrl);
  await app.getByRole("button", { name: "Accept with a passkey" }).click();
  await app.getByPlaceholder("Keep a thought…").fill("My original note");
  await app.getByRole("button", { name: "Save", exact: true }).click();
  await expect(app.getByText("My original note")).toBeVisible();
  const before = await account();
  expect(before).toMatchObject({ userId: invited.userId, state: "active", verified: true });
  await page.reload();
  await expect(manage).toBeVisible();
  await expect(page.getByRole("button", { name: "Open the app as " + email })).toHaveCount(0);
  await manage.click();
  await keys.getByText("Reset access", { exact: true }).click();
  await expect(keys).toContainText("take over this account");
  const issue = keys.getByRole("button", { name: "Revoke all and issue link" });
  await keys.getByLabel("Enter the account ID").fill("wrong-account");
  await keys.getByLabel("Your Konae password").fill("Owner-test-password-2026");
  await expect(issue).toBeDisabled();
  await keys.getByLabel("Enter the account ID").fill(invited.userId);
  await issue.click();
  const link = keys.getByRole("link", { name: /Create passkey on/ });
  await expect(link).toBeVisible();
  const firstLink = await link.getAttribute("href");
  expect(await account()).toMatchObject({ userId: invited.userId, state: "pending", verified: true, passkeys: [] });
  await keys.getByRole("button", { name: "Done" }).click();
  await manage.click();
  await expect(keys.getByText("Reset access", { exact: true })).toBeVisible();
  await expect(keys.getByRole("button", { name: "Add passkey" })).toHaveCount(0);
  await keys.getByText("Reset access", { exact: true }).click();
  await keys.getByLabel("Enter the account ID").fill(invited.userId);
  await keys.getByLabel("Your Konae password").fill("Owner-test-password-2026");
  await issue.click();
  await expect(link).toBeVisible();
  const replacement = await link.getAttribute("href");
  expect(replacement).not.toBe(firstLink);
  await app.reload();
  await expect(app.getByRole("button", { name: "Sign in with a passkey" })).toBeVisible();
  await app.goto(replacement!);
  await app.getByRole("button", { name: "Create passkey" }).click();
  await expect(app.getByText("My original note")).toBeVisible();
  const after = await account();
  expect(after).toMatchObject({ userId: invited.userId, state: "active" });
  expect(after.passkeys).toHaveLength(1);
  expect(after.passkeys[0].id).not.toBe(before.passkeys[0].id);
});

test("cancelling the first enrollment leaves a pending account with a way back in", async ({ page, context }) => {
  await createProject(page, "Pending notes", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByLabel("How people sign in").selectOption("personal");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  await dialog.getByLabel("Display name").fill("Sam");
  const opened = context.waitForEvent("page");
  await dialog.getByRole("button", { name: "Create my account and enter" }).click();
  await expect(dialog.getByRole("button", { name: "Cancel link" })).toBeVisible();
  await (await opened).close();
  await dialog.getByRole("button", { name: "Cancel link" }).click();
  await expect(dialog).toContainText("No active accounts yet.");
  await dialog.getByRole("button", { name: "Manage users" }).click();
  const row = page.getByRole("row", { name: /Sam/ });
  await expect(row).toContainText("No active link");
  await row.getByRole("button", { name: "Passkeys" }).click();
  await page.getByRole("button", { name: "Create first passkey" }).click();
  await expect(row).toContainText("Waiting for passkey");
  await expect(page.getByRole("link", { name: /Create passkey on/ })).toBeVisible();
});

test("a verified domain needs a separate decision to move passkey sign-in", async ({ page }) => {
  await createProject(page, "Two addresses", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByLabel("How people sign in").selectOption("personal");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  await expect(dialog).toContainText("Nobody can enter yet.");
  await dialog.getByRole("button", { name: "Done" }).click();
  let selected = "generated";
  const calls: string[] = [];
  await page.route("**/mcp", async (route) => {
    const { name, arguments: args } = route.request().postDataJSON().params ?? {};
    if (name !== "domain_read" && name !== "domain_set") return route.continue();
    calls.push(name);
    if (name === "domain_set") selected = args.passkeyHost;
    const url = "https://family.example.org";
    const generatedUrl = "https://family.apps.example.test";
    const result = {
      deploymentId: args.projectId, hostname: "family.example.org", status: "active", url, generatedUrl,
      record: { name: "_konae.family.example.org", value: "proof" },
      passkeyHost: selected, passkeyOrigin: selected === "generated" ? generatedUrl : url,
    };
    await route.fulfill({ json: { jsonrpc: "2.0", id: route.request().postDataJSON().id,
      result: { structuredContent: { result }, content: [] } } });
  });
  const addresses = await openSettings(page, "Addresses");
  await addresses.getByRole("button", { name: "Use custom domain for passkeys" }).click();
  await expect(addresses).toContainText("Only passkeys registered there will work.");
  expect(selected).toBe("generated");
  await addresses.getByRole("button", { name: "Move passkey sign-in" }).click();
  await expect(addresses).toContainText("Passkey sign-in now uses https://family.example.org");
  await expect(addresses.getByRole("button", { name: "Remove domain" })).toBeDisabled();
  expect(calls.slice(-2)).toEqual(["domain_set", "domain_read"]);
});

test("the owner can send verification and see the same account after the customer confirms", async ({ page, context }) => {
  await createProject(page, "Email confirmation", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByRole("radio", { name: /^Public/ }).check();
  await dialog.getByLabel("Who can create an app account").selectOption("open");
  await dialog.getByRole("button", { name: "Deploy public", exact: true }).click();
  const url = await dialog.locator("a.published-url").getAttribute("href");
  const visitor = await context.newPage();
  await visitor.goto(url!);
  await visitor.getByRole("button", { name: "Sign in", exact: true }).click();
  await signInApp(visitor);
  await expect(visitor).toHaveURL(url!);
  await dialog.getByRole("button", { name: "Manage users" }).click();
  const accounts = page.getByRole("group", { name: "App accounts", exact: true });
  const row = accounts.getByRole("row", { name: /@example.test/ });
  await expect(row).toContainText("Email not verified");
  const id = await row.locator(".access-user-id").innerText();
  await row.getByRole("button", { name: /Send verification/ }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Create link" }).click();
  const link = accounts.locator(".access-copy code");
  await expect(link).toContainText("#recovery=");
  await visitor.goto(await link.innerText());
  await visitor.getByLabel("New password").fill("Updated-app-password-2026");
  await visitor.getByRole("button", { name: "Confirm" }).click();
  await expect(visitor).toHaveURL(url!);
  await accounts.getByRole("button", { name: "Refresh app accounts" }).click();
  await expect(row).toContainText("Email verified");
  await expect(row).toContainText(id);
  await expect(row.getByRole("button", { name: /Send verification/ })).toHaveCount(0);
});

test("resending an invitation shows the new link in a development mailbox", async ({ page }) => {
  await createProject(page, "Invited users", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByLabel("Who can create an app account").selectOption("invitation");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  await dialog.getByRole("button", { name: "Invite people", exact: true }).click();
  const users = page.getByRole("region", { name: "App users" });
  const email = "invited@example.test";
  await users.getByLabel("Email addresses").fill(email);
  await users.getByRole("button", { name: "Send invitation", exact: true }).click();
  const accounts = users.getByRole("group", { name: "App accounts", exact: true });
  await expect(accounts).toContainText("Invitation pending");
  await expect(accounts.getByRole("button", { name: /Send verification/ })).toHaveCount(0);
  await users.getByRole("button", { name: `Resend invitation to ${email}` }).click();
  const invitations = users.getByRole("group", { name: "Invitations", exact: true });
  await expect(invitations.locator(".access-copy code")).toContainText("#invitation=");
  await expect(invitations).toContainText("No email left this server");
  await expect(invitations.getByRole("list", { name: "Invitation results" })).toHaveCount(0);
  await invitations.getByRole("button", { name: `Revoke invitation to ${email}` }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Revoke invitation", exact: true }).click();
  await expect(invitations).toContainText("Revoked");
  await expect(invitations).not.toContainText("#invitation=");
});

test("the owner verifies a user in the existing accounts list before the user chooses a password", async ({ page, context }) => {
  await createProject(page, "Owner approval", "notes");
  const dialog = await deployDialog(page);
  await dialog.getByLabel("Who can create an app account").selectOption("invitation");
  await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
  const url = await dialog.locator("a.published-url").getAttribute("href");
  await dialog.getByRole("button", { name: "Invite people", exact: true }).click();
  const email = "approved@example.test";
  await page.getByLabel("Email addresses").fill(email);
  await page.getByRole("button", { name: "Send invitation", exact: true }).click();
  const accounts = page.getByRole("group", { name: "App accounts", exact: true });
  const row = accounts.getByRole("row", { name: /approved@example.test/ });
  await expect(row).toContainText("Invitation pending");
  await row.getByRole("button", { name: `Verify user ${email}` }).click();
  await page.getByRole("dialog", { name: "Verify this user now?" }).getByRole("button", { name: "Verify user", exact: true }).click();
  await expect(row).toContainText("Verified by owner");
  await expect(row).toContainText("Active");
  await expect(page.getByRole("group", { name: "Invitations", exact: true })).not.toContainText("#invitation=");
  const link = accounts.locator(".access-copy code");
  await expect(link).toContainText("#setup=");
  const app = await context.newPage();
  await app.goto(await link.innerText());
  await app.getByLabel("New password").fill("My-first-app-password");
  await app.getByRole("button", { name: "Confirm" }).click();
  await expect(app).toHaveURL(url!);
  await accounts.getByRole("button", { name: "Refresh app accounts" }).click();
  await expect(row).not.toContainText("Needs a password");
  await expect(row).toContainText("Verified by owner");
});

async function virtualPasskey(page: Page) {
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", { options: {
    protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true,
    isUserVerified: true, automaticPresenceSimulation: true,
  } });
}

for (const flow of ["name only", "name and email", "approved invitation", "pending invitation"] as const) {
  test(`a signed-out phone registers the first passkey for ${flow}`, async ({ page, browser }) => {
    const path = await createProject(page, "Phone notes", "notes");
    const dialog = await deployDialog(page);
    const enableOnCreate = flow === "name and email";
    if (!enableOnCreate) await dialog.getByLabel("How people sign in").selectOption("optional");
    await dialog.getByRole("button", { name: "Deploy private", exact: true }).click();
    await dialog.getByRole("button", { name: "Invite people", exact: true }).click();

    const email = flow === "name only" ? null : "member@example.test";
    const owner = await mcpClientFor(page);
    const projectId = path.split("/").at(-1);
    const account = async () => {
      const { users } = await owner.call<{ users: { userId: string; email: string | null; state: string; emailVerified: boolean; passkeys: unknown[] }[] }>("app_users_list", { projectId });
      expect(users).toHaveLength(1);
      return users[0];
    };
    let originalId: string | undefined;
    if (flow === "pending invitation" || flow === "approved invitation") {
      await page.getByLabel("Email addresses").fill(email!);
      await page.getByRole("button", { name: "Send invitation", exact: true }).click();
      const row = page.getByRole("group", { name: "App accounts", exact: true }).getByRole("row", { name: /member@example.test/ });
      await expect(row).toContainText("Invitation pending");
      originalId = (await account()).userId;
      if (flow === "approved invitation") {
        await row.getByRole("button", { name: /Verify user/ }).click();
        await page.getByRole("dialog").getByRole("button", { name: "Verify user", exact: true }).click();
        await expect(row).toContainText("Verified by owner");
      }
      await row.getByRole("button", { name: /Manage passkeys/ }).click();
      await page.getByRole("button", { name: "Create first passkey" }).click();
    } else {
      await page.getByRole("button", { name: "Create user", exact: true }).click();
      await dialog.getByLabel("Display name").fill("Alex");
      if (email) await dialog.getByLabel("Email (optional)").fill(email);
      await dialog.getByRole("button", { name: enableOnCreate ? "Turn on passkeys and create user" : "Create user and register passkey" }).click();
    }
    await expect(dialog.locator("svg").filter({ hasText: "Scan to register a passkey" })).toBeVisible();
    const link = await dialog.getByRole("link", { name: /Create passkey on/ }).getAttribute("href");
    expect(new URL(link!).hash.startsWith("#enroll=")).toBe(true);
    const before = await account();
    expect(before).toMatchObject({ email, state: "pending", passkeys: [] });
    if (originalId) expect(before.userId).toBe(originalId);
    if (email) {
      const row = page.getByRole("group", { name: "App accounts", exact: true }).getByRole("row", { name: /member@example.test/ });
      await expect(row).toContainText("Waiting for passkey");
      await expect(row.getByRole("button", { name: /Send verification/ })).toHaveCount(0);
      await expect(page.locator(".access-copy code").filter({hasText: /#(setup|invitation)=/})).toHaveCount(0);
    }

    const phone = await browser.newContext({ ...devices["Pixel 7"] });
    try {
      const app = await phone.newPage();
      await virtualPasskey(app);
      expect(await phone.cookies()).toHaveLength(0);
      await app.goto(link!);
      await expect(app.getByRole("textbox")).toHaveCount(0);
      const create = app.getByRole("button", { name: "Create passkey" });
      const accent = await dialog.evaluate(el => getComputedStyle(el).getPropertyValue("--ds-accent"));
      await expect(create).toHaveCSS("--ds-accent", accent);
      await expect(create).toHaveCSS("font-family", /DM Sans/);
      await expect(app.getByRole("heading", { level: 1 })).toHaveCSS("font-family", /Bricolage Grotesque/);
      await create.tap();
      await expect(app.getByPlaceholder("Keep a thought…")).toBeVisible();
      const currentUser = () => app.evaluate<string>("miniapp.auth.session().then(user => user.userId)");
      expect(await currentUser()).toBe(before.userId);
      const after = await account();
      expect(after).toMatchObject({ userId: before.userId, email, state: "active", emailVerified: false });
      expect(after.passkeys).toHaveLength(1);
      await page.bringToFront();
      await expect(dialog).toContainText("Passkey registered.");
      await app.bringToFront();
      await app.evaluate("miniapp.auth.signOut()");
      await app.reload();
      await app.getByRole("button", { name: "Sign in with a passkey" }).tap();
      await expect(app.getByPlaceholder("Keep a thought…")).toBeVisible();
      expect(await currentUser()).toBe(before.userId);
      await app.goto(link!);
      await app.getByRole("button", { name: "Create passkey" }).tap();
      await expect(app.getByRole("alert")).toContainText(/link/i);
      expect((await account()).passkeys).toHaveLength(1);
      await app.goto(new URL("/_konae/passkeys", link!).href);
      await expect(app.getByRole("heading", { name: email ?? "Alex" })).toBeVisible();
      await expect(app.getByRole("button", { name: "Remove passkey" })).toHaveCount(0);
    } finally {
      await phone.close();
    }
  });
}
