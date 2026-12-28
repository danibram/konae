import { cp, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { expect, test, type Page, type Request } from "playwright/test";
import { sdkContract } from "../../src/sdk/contract";
import { McpClient, McpError } from "../../src/mcp/client";
import { askFixture, connectProposalFixture, createProject, createProjectFromList, fromMore, openSettings, isFullSourceRead, logoutOwner, mcpClientFor, openExplorer, openFile, providerReply, publish, readSavedSources, saveFixtureSources, seedRetainedBinary, showSection, signInApp, signupOwner, sourceReadRequest, waitForKernelSave, writeTypedPreview } from "./helpers";
import { publishProject, readRelease } from "../../src/deployments/release";

const runCommand = promisify(execFile);
test.beforeEach(async ({ page }) => {
  const client = `198.51.100.${1 + Math.floor(Math.random() * 254)}`;
  const response = await signupOwner(page, client, `owner-${crypto.randomUUID()}@example.test`);
  expect(response.ok).toBe(true);
});

test("platform pages require an owner session and return to the requested page after sign-in", async ({ page }) => {
  const email = `owner-${crypto.randomUUID()}@example.test`;
  const password = "Owner-test-password-2026";
  const client = `203.0.113.${1 + Math.floor(Math.random() * 254)}`;
  const signup = await signupOwner(page, client, email, password);
  expect(signup.ok).toBe(true);
  const projectPath = await createProject(page, `Return here ${Date.now()}`);
  await logoutOwner(page);

  for (const path of ["/", projectPath]) {
    await page.goto(path);
    await expect(page).toHaveURL(/\/_konae\/owner\/login\?returnTo=/);
    await expect(page.getByRole("heading", { name: "Owner sign-in" })).toBeVisible();
    await expect(page.getByRole("navigation", { name: "Workspace sections" })).toHaveCount(0);
  }

  await page.goto(projectPath);
  const signIn = page.locator("form#auth");
  await signIn.getByLabel("Email").fill(email);
  await signIn.getByLabel("Password").fill(password);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`${projectPath}$`));
  await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
});

test("editor shortcuts keep Preview and Describe reachable on wide and compact screens", async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 900 });
  await createProject(page, "Keyboard workspace");
  await page.locator("#describe-rail-fold").click();
  await expect(page.locator("#describe-rail-open")).toBeFocused();
  await page.keyboard.press("Control+j");
  await expect(page.locator("#agent-composer")).toBeFocused();

  await page.setViewportSize({ width: 800, height: 900 });
  const sections = page.getByRole("navigation", { name: "Workspace sections" });
  await expect(sections.getByRole("tab", { name: "Preview", exact: true })).toBeVisible();
  await sections.getByRole("tab", { name: "Preview", exact: true }).focus();
  await page.keyboard.press("Control+b");
  await expect(page.locator("#explorer-new-file")).toBeFocused();
  await page.keyboard.press("Control+b");
  await expect(page.getByRole("button", { name: "File list", exact: true })).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("Control+u");
  await expect(sections.getByRole("tab", { name: "Preview", exact: true })).toBeFocused();
  await page.keyboard.press("Control+j");
  await expect(sections.getByRole("tab", { name: "Describe", exact: true })).toBeFocused();
  await page.keyboard.press("Control+j");
  await expect(sections.getByRole("tab", { name: "Preview", exact: true })).toBeFocused();
});

test.describe("Code on a phone", () => {
  test.use({ viewport: { width: 320, height: 640 }, hasTouch: true, isMobile: true });

  test("switch files, run the draft and resume each selection", async ({ page }) => {
    await createProject(page, "File navigation");
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    const section = (name: string) => page.getByRole("navigation", { name: "Workspace sections" }).getByRole("tab", { name, exact: true });
    const list = button("File list");
    const search = page.getByRole("searchbox", { name: "Find file" });
    const app = page.getByLabel("app.js code editor");
    const frame = page.frameLocator('iframe[title="Mini-app preview"]');
    const position = () => app.evaluate((node: HTMLTextAreaElement) => [node.selectionStart, node.selectionEnd, node.selectionDirection, node.scrollTop, node.scrollLeft] as const);
    await section("Files").tap();
    const lines = Array.from({ length: 70 }, (_, i) => `const row${i} = "${"x".repeat(120)}";`);
    const source = [...lines, 'document.body.innerHTML = "<input placeholder=Note>";'].join("\n");
    await app.fill(source);
    await app.evaluate((node: HTMLTextAreaElement) => {
      const start = node.value.indexOf("row29") + 49;
      node.setSelectionRange(start, start + 5, "backward");
      node.scrollTop = 570;
      node.scrollLeft = 390;
    });
    const saved = await position();
    expect(saved.slice(-2)).toEqual([570, 390]);
    await list.tap();
    await expect(app).toBeHidden();
    await button("New file").tap();
    const path = "src/components/very-long-folder-name-with-shared-helpers/message.ts";
    await page.getByLabel("File path").fill(path);
    await button("Create").tap();
    const message = page.getByLabel(path + " code editor");
    await message.fill("export const label = ");
    await button('""').tap();
    await page.keyboard.insertText("Note");
    await expect(message).toHaveValue('export const label = "Note"');
    await button("Close keyboard").tap();
    await expect(message).not.toBeFocused();
    await expect(page.locator(".group-actions:visible")).toHaveCount(1);
    await expect(page.locator(".group-tabs:visible")).toHaveJSProperty("scrollWidth", 320);
    await list.tap();
    await search.fill("missing");
    await expect(page.getByText("No matching files")).toBeVisible();
    await search.fill("APP.JS");
    await button("app.js").tap();
    await expect(app).toHaveValue(source);
    await expect.poll(position).toEqual(saved);
    await expect(page.locator(".line-numbers")).toHaveJSProperty("scrollTop", 570);
    await button("Run").tap();
    await frame.getByPlaceholder("Note").fill("keep this");
    await section("Files").tap();
    await expect.poll(position).toEqual(saved);
    await page.setViewportSize({ width: 760, height: 360 });
    await section("Preview").tap();
    await expect(frame.getByPlaceholder("Note")).toHaveValue("keep this");
    await page.setViewportSize({ width: 320, height: 640 });
    await section("Files").tap();
    await expect.poll(position).toEqual(saved);
    await page.locator(".resume-source").tap();
    await expect(app).toBeFocused();
    await page.keyboard.insertText("hello");
    const [start, end] = saved;
    await expect(app).toHaveValue(source.slice(0, start) + "hello" + source.slice(end));
    await page.setViewportSize({ width: 740, height: 198 });
    await expect.poll(() => app.evaluate(node => node.clientHeight)).toBeGreaterThan(90);
    await expect(page.locator(".line-numbers .current")).toBeInViewport();
    await page.setViewportSize({ width: 915, height: 71 });
    await expect(button("Close keyboard")).toBeInViewport();
    await expect.poll(() => app.evaluate(node => node.clientHeight)).toBeGreaterThan(60);
    await expect(page.locator(".line-numbers .current")).toBeInViewport();
    await page.setViewportSize({ width: 320, height: 640 });
    await list.tap();
    await search.fill("helpers/mess");
    await button(path).tap();
    await expect(message).toHaveValue('export const label = "Note"');
    await expect(message).toHaveJSProperty("selectionStart", 'export const label = "Note'.length);
    await list.tap();
    await button("Rename selected path").tap();
    await page.getByLabel("New path for " + path).fill("src/label.ts");
    await button("Rename").tap();
    await button("Done").tap();
    const renamed = page.getByLabel("src/label.ts code editor");
    await expect(renamed).toHaveValue('export const label = "Note"');
    await expect(renamed).toHaveJSProperty("selectionStart", 'export const label = "Note'.length);
    await expect(page.locator("body")).toHaveJSProperty("scrollWidth", 320);
  });
});


async function installProposalFixture(page: Page) {
  let scenario: "discard" | "apply" | "asset-discard" | "asset-discard-applied" | "asset-apply" | "blocked" | "unbounded" | "drift" | "build-fail" | "preview-behind" = "discard";
  let step = 0;
  const html = "<main><h1>PROPOSAL PREVIEW</h1><p id='proposal-actor'></p><p id='proposal-rows'></p><p id='proposal-files'></p></main>";
  const assetHtml = (useApplied: boolean) => `<link rel='stylesheet' href='/theme.css'><link rel='stylesheet' href='/print.css' media='print'><link rel='stylesheet' href='/disabled.css' media='screen' disabled><main><h1>PROPOSAL PREVIEW</h1><p id='stylesheet-probe' class='asset-stylesheet-probe'>Stylesheet proof</p><p id='media-default-probe'>Default screen style</p><p class='media-print-probe'>Print only</p><p class='media-disabled-probe'>Initially disabled</p><img id='asset-image' alt='Candidate public asset' width='48' height='48' src='/${useApplied ? "applied.png?version=alternate" : "candidate.png?version=candidate"}#proposal'><p id='proposal-actor'></p><p id='proposal-rows'></p><p id='proposal-files'></p></main>`;
  const proposalScript = (mutate: boolean) => `
const rows = await miniapp.actions.call('tasks.list');
document.querySelector('#proposal-rows').textContent = rows.map(row => row.title).join(', ');
const session = await miniapp.auth.session();
document.querySelector('#proposal-actor').textContent = session.name;
const files = await miniapp.files.list();
document.querySelector('#proposal-files').textContent = files.map(file => file.name).join(', ');
${mutate ? "await miniapp.actions.call('tasks.create', { title: 'Scratch row' }); if (files[0]) await miniapp.files.delete(files[0].id);" : ""}
`;
  const invalidActions = JSON.stringify({ version: 1, actions: {
    "tasks.update": { kind: "mutation", access: "anonymous", statement: "UPDATE tasks SET done=1 WHERE id=1", bindings: [], notify: { to: "owner", changes: ["missing"], subject: "Changed", body: "{changes}" } },
    "tasks.list": { kind: "query", access: "anonymous", statement: "SELECT missing FROM tasks LIMIT 5", bindings: [] } } });
  await page.route("https://api.anthropic.com/**", async (route) => {
    if (route.request().method() === "OPTIONS") {
      await route.fulfill({ status: 204, headers: { "access-control-allow-origin": route.request().headers().origin ?? "*", "access-control-allow-methods": "POST,OPTIONS", "access-control-allow-headers": "*" } });
      return;
    }
    let tool: { name: string; input: Record<string, unknown> } | undefined;
    if (scenario === "blocked" || scenario === "unbounded") {
      const actions = scenario === "unbounded" ? JSON.stringify({ version: 1, actions: {
        "tasks.list": { kind: "query", access: "anonymous", statement: "SELECT id, title FROM tasks ORDER BY id DESC", bindings: [] },
      } }) : invalidActions;
      if (step === 0) tool = { name: "write", input: { path: "/workspace/actions.json", content: actions } };
      else if (step === 1) tool = { name: "validate_capsule", input: {} };
    } else if (step === 0) {
      const path = scenario === "preview-behind" ? "/workspace/schema.sql" : "/workspace/index.html";
      const content = scenario === "preview-behind" ? `
CREATE TABLE IF NOT EXISTS tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  done INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  due_at INTEGER
);
` : scenario === "asset-discard" || scenario === "asset-discard-applied" || scenario === "asset-apply" ? assetHtml(scenario === "asset-discard-applied") : html;
      tool = { name: "write", input: { path, content } };
    } else if (step === 1) {
      tool = { name: "write", input: { path: "/workspace/app.js", content: scenario === "discard" || scenario === "apply" || scenario === "asset-discard" || scenario === "asset-discard-applied" || scenario === "asset-apply" ? proposalScript(scenario === "discard" || scenario === "asset-discard" || scenario === "asset-discard-applied") : scenario === "build-fail" ? "const = ;" : "document.documentElement.dataset.proposal = 'ready';" } };
    } else if (step === 2) {
      tool = { name: "validate_capsule", input: {} };
    }
    step += 1;
    if (!tool) step = 0;
    const origin = route.request().headers().origin ?? "*";
    await route.fulfill({
      status: 200,
      contentType: "text/event-stream",
      headers: { "access-control-allow-origin": origin, "access-control-allow-headers": "*", "access-control-expose-headers": "*", "cache-control": "no-cache" },
      body: providerReply(tool) });
  });
  return { setScenario(value: typeof scenario) { scenario = value; } };
}

async function installModuleSetFixture(page: Page, input: object = { module: "seo", on: true, options: { canonical: "path" }, expected: { on: false, canonical: null, image: null } }) {
  let step = 0;
  await page.route("https://api.anthropic.com/**", async (route) => {
    if (route.request().method() === "OPTIONS") {
      await route.fulfill({ status: 204, headers: { "access-control-allow-origin": route.request().headers().origin ?? "*", "access-control-allow-methods": "POST,OPTIONS", "access-control-allow-headers": "*" } });
      return;
    }
    const response = step++ === 0
      ? providerReply({ name: "module_set", input }) : providerReply(undefined, "I read the module state after the change.");
    await route.fulfill({
      status: 200,
      contentType: "text/event-stream",
      headers: { "access-control-allow-origin": route.request().headers().origin ?? "*", "access-control-allow-headers": "*", "access-control-expose-headers": "*", "cache-control": "no-cache" },
      body: response });
  });
}

async function installActionsUpgradeFixture(page: Page) {
  let step = 0;
  const actions = JSON.stringify({ version: 1, actions: {
    "hello.read": { kind: "query", access: "anonymous", statement: "SELECT 1 AS value LIMIT 1", bindings: [] } } });
  await page.route("https://api.anthropic.com/**", async (route) => {
    if (route.request().method() === "OPTIONS") {
      await route.fulfill({ status: 204, headers: { "access-control-allow-origin": route.request().headers().origin ?? "*", "access-control-allow-methods": "POST,OPTIONS", "access-control-allow-headers": "*" } });
      return;
    }
    const tools = [
      { name: "write", input: { path: "/workspace/actions.json", content: actions } },
      { name: "validate_capsule", input: {} },
      { name: "module_set", input: { module: "actions", on: true, expected: { on: false } } },
      { name: "write", input: { path: "/workspace/actions.json", content: actions } }, { name: "validate_capsule", input: {} }];
    const tool = tools[step++];
    const origin = route.request().headers().origin ?? "*";
    await route.fulfill({
      status: 200,
      contentType: "text/event-stream",
      headers: { "access-control-allow-origin": origin, "access-control-allow-headers": "*", "access-control-expose-headers": "*", "cache-control": "no-cache" },
      body: providerReply(tool, "I read the module state after the change.") });
  });
}

test("workspace count follows Kernel projects across the component gallery", async ({ page }) => {
  for (const name of ["Count one", "Count two", "Count three"]) await createProject(page, name);
  await page.goto("/");
  const projects = page.locator(".account-sidebar nav a[href='/']").first();
  await expect(projects).toHaveText("Projects 3");
  const drafts = page.getByRole("region", { name: "Drafts" });
  await expect(drafts.getByRole("listitem")).toHaveCount(3);
  await expect(drafts.locator(".app-status-address")).toHaveCount(0);
  await page.goto("/design-system");
  await expect(page.locator(".account-sidebar nav a[href='/']").first()).toHaveText("Projects 3");
  await page.goto("/usage");
  await expect(page.locator(".account-sidebar nav a[href='/']").first()).toHaveText("Projects 3");
  await expect(page.locator(".account-content").getByRole("heading", { name: "Usage", exact: true })).toBeVisible();
});

test("MCP consent uses the owner workspace colors in both color schemes", async ({ page }) => {
  const { resource } = await (await page.request.get("/.well-known/oauth-protected-resource")).json();
  const redirect = "http://127.0.0.1:9999/callback";
  const registration = await page.request.post("/oauth/register", {
    data: { client_name: "Test agent", redirect_uris: [redirect] },
  });
  expect(registration.ok()).toBe(true);
  const challenge = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(crypto.randomUUID()));
  const query = new URLSearchParams({
    client_id: (await registration.json()).client_id, redirect_uri: redirect, resource,
    response_type: "code", scope: "read write", code_challenge_method: "S256",
    code_challenge: Buffer.from(challenge).toString("base64url"), state: crypto.randomUUID(),
  });
  for (const colorScheme of ["dark", "light"] as const) {
    await page.emulateMedia({ colorScheme });
    await page.goto("/");
    await page.getByRole("button", { name: "New project" }).click();
    const dialog = page.getByRole("dialog", { name: "New project" });
    const accent = await dialog.getByRole("button", { name: "Create", exact: true }).evaluate(el => getComputedStyle(el).backgroundColor);
    const canvas = await page.locator(".project-list").evaluate(el => getComputedStyle(el).backgroundColor);
    const surface = await dialog.evaluate(el => getComputedStyle(el).backgroundColor);
    await page.goto("/oauth/authorize?" + query);
    await expect(page.locator("html")).toHaveCSS("background-color", canvas);
    await expect(page.getByRole("button", { name: "Allow access" })).toHaveCSS("background-color", accent);
    await expect(page.getByRole("link", { name: "Cancel" })).toHaveCSS("background-color", surface);
  }
});

test("the owner workspace keeps the Projects theme when opening a Neutral app", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto("/");
  await expect(page.getByRole("button", { name: "New project" })).toBeVisible();
  const home = await page.locator(".project-list").evaluate(el => {
    const style = getComputedStyle(el);
    return { canvas: style.backgroundColor, font: style.fontFamily, accent: style.getPropertyValue("--ds-accent") };
  });
  const surface = await page.locator(".owner-nav").evaluate(el => getComputedStyle(el).backgroundColor);
  expect(home.font).toContain("DM Sans");
  const path = await createProjectFromList(page, "Garden");
  const editor = page.locator(".workshop");
  await expect(editor).toHaveCSS("background-color", home.canvas);
  await expect(editor).toHaveCSS("font-family", home.font);
  await expect(page.locator(".topbar")).toHaveCSS("background-color", surface);
  await expect(page.locator(".deploy-button")).toHaveCSS("--ds-accent", home.accent);
  const preview = page.frameLocator('iframe[title="Mini-app preview"]').locator("html");
  await expect(preview).toHaveCSS("font-family", /Geist/);
  let resumeSession!: () => void;
  const session = new Promise<void>(resolve => { resumeSession = resolve; });
  await page.route("**/_konae/owner/session", async route => {
    await session;
    await route.continue();
  });
  await page.goto(path, { waitUntil: "domcontentloaded" });
  await expect(page.locator('.workshop[aria-busy="true"]')).toHaveCSS("background-color", home.canvas);
  resumeSession();
  await showSection(page, "Data");
  await expect(page.locator(".database-studio")).toHaveCSS("background-color", home.canvas);
  await openSettings(page, "Rules");
  await expect(page.locator(".access-card").first()).toHaveCSS("background-color", surface);
  await fromMore(page, "Start over from the example…");
  await expect(page.getByRole("dialog")).toHaveCSS("background-color", surface);
  await page.keyboard.press("Escape");
  await page.emulateMedia({ colorScheme: "light" });
  const light = await editor.evaluate(el => getComputedStyle(el).backgroundColor);
  expect(light).not.toBe(home.canvas);
  await page.getByRole("link", { name: "Konae, projects" }).click();
  await expect(page.locator(".project-list")).toHaveCSS("background-color", light);
});

test("Refugio stays in the app and the owner can change a suggested project icon", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "New project" }).click();
  const dialog = page.getByRole("dialog", { name: "New project" });
  await dialog.getByRole("textbox", { name: "Project name", exact: true }).fill("Café del barrio");
  const icon = dialog.getByRole("button", { name: "Choose project icon" });
  await expect(icon.locator("svg")).toHaveAttribute("data-motif", "Coffee");
  await icon.click();
  await dialog.getByRole("button", { name: "Radio", exact: true }).click();
  await expect(icon.locator("svg")).toHaveAttribute("data-motif", "Radio");
  await dialog.getByRole("radio", { name: "Refugio" }).check();
  await dialog.getByText("Start from a template instead").click();
  await dialog.getByRole("radio", { name: /^Shared list/ }).check();
  await dialog.getByRole("button", { name: "Create", exact: true }).click();
  await expect(page.locator(".project-crumb-current [data-motif]")).toHaveAttribute("data-motif", "Radio");
  const id = new URL(page.url()).pathname.split("/").pop()!;
  const saved = await readSavedSources(page, id);
  expect(saved.files["styles.css"]).toContain("/* Konae design: refugio");
  await page.goto("/");
  const picker = page.getByRole("button", { name: "Choose icon for Café del barrio" });
  await expect(picker.locator("svg")).toHaveAttribute("data-motif", "Radio");
  await picker.click();
  await page.getByRole("button", { name: "Match the title" }).click();
  await page.reload();
  await expect(picker.locator("svg")).toHaveAttribute("data-motif", "Coffee");
  expect((await readSavedSources(page, id)).revision).toBe(saved.revision);
});

test("the editor keeps the project, status and deploy action on one line", async ({ page }) => {
  await createProject(page, "Photos from our last trip across the mountains");
  const header = page.getByRole("banner");
  const project = header.locator(".project-crumb-current");
  for (const width of [1150, 901, 900, 600, 390, 320]) {
    await page.setViewportSize({ width, height: 740 });
    await expect(header.getByText("Draft", { exact: true })).toBeVisible();
    await expect.poll(() => header.evaluate(el => {
      const boxes = [".project-crumb-current", ".app-status-state", ".deploy-button", ".more-button"]
        .map(selector => el.querySelector(selector)!.getBoundingClientRect());
      const center = boxes[0].y + boxes[0].height / 2;
      return boxes.every((box, i) => box.width > 0 && box.top < center && box.bottom > center
        && box.right <= innerWidth && (i === 0 || box.left >= boxes[i - 1].right));
    })).toBe(true);
  }
  await project.click();
  await expect(page.getByRole("menuitem", { name: "All projects" })).toBeInViewport();
  await page.keyboard.press("Escape");
  await publish(page);
  await expect(header.getByText("Published", { exact: true })).toBeInViewport();
  await expect(header.getByRole("button", { name: "Deploy changes" })).toBeInViewport();
  await expect(header.getByRole("button", { name: "More", exact: true })).toBeInViewport();
});

test("mobile component gallery opens deep links and jumps between sections", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 740 });
  await page.goto("/design-system?variant=neutral#fields");
  const jump = page.getByRole("combobox", { name: "Jump to section" });
  await expect(jump).toBeVisible();
  await expect(page.locator("#fields-title")).toBeInViewport();
  await jump.selectOption("app-design");
  await expect(page).toHaveURL(/#app-design$/);
  await expect(page.locator("#app-design-title")).toBeInViewport();
  await expect(page.getByRole("radio", { name: "Refugio", exact: true }).last()).toBeInViewport();
  const content = page.locator(".ds-workspace");
  expect(await content.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
});

test("the project list and component gallery open when the browser denies storage", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, "localStorage", { get() { throw new DOMException("Storage denied", "SecurityError"); } });
  });
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Projects", exact: true })).toBeVisible();
  await page.goto("/design-system");
  const variants = page.getByRole("radiogroup", { name: "Design system variant" });
  await expect(variants.getByRole("radio", { name: "Refugio" })).toHaveAttribute("aria-checked", "true");
  await variants.getByRole("radio", { name: "Neutral" }).click();
  await expect(page.locator(".ds-workspace")).toHaveCSS("font-family", /Geist/);
});

for (const entry of ["first visit", "return from editor"] as const) test(`the project list preserves Describe when creation inspection fails on ${entry}`, async ({ page }) => {
  if (entry === "return from editor") {
    await createProject(page, "Project to return from");
    await page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "Projects" }).click();
  } else {
    await page.goto("/");
  }
  const session = await (await page.request.get("/_konae/owner/session")).json();
  const description = "Keep this description when the first inspection is unavailable.";
  let projectId: string | undefined;
  let writes = 0;
  let blockedInspection = false;
  await page.route("**/mcp", async (route) => {
    const { name, arguments: args } = route.request().postDataJSON()?.params ?? {};
    if (name === "project_create") { writes++; projectId = args.projectId; }
    if (name === "project_inspect" && projectId && args.projectId === projectId && !blockedInspection) {
      blockedInspection = true;
      return route.fulfill({ status: 503, json: { error: "Inspection unavailable." } });
    }
    return route.continue();
  });
  await page.getByRole("button", { name: "New project" }).click();
  await page.getByRole("textbox", { name: "What should it do?" }).fill(description);
  await page.getByRole("textbox", { name: "Project name", exact: true }).fill("Observed draft");
  await page.getByRole("button", { name: /^Create/ }).click();
  await expect(page.getByText(/The project inspection did not confirm the created project/)).toBeVisible();
  await expect(page).toHaveURL(/\/$/);
  expect(projectId).toBeTruthy();
  const key = `konae:owner:${encodeURIComponent(session.ownerId)}:describe-draft:${projectId}`;
  expect(await page.evaluate((key) => localStorage.getItem(key), key)).toBe(description);
  await page.reload();
  await page.getByRole("link", { name: "Observed draft", exact: true }).click();
  await showSection(page, "Describe");
  await expect(page.getByRole("textbox", { name: "Message to agent" })).toHaveValue(description);
  expect(writes).toBe(1);
});

test("long Preview diagnostics leave room for the app on a phone", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await createProject(page, "Preview diagnostics");
  await showSection(page, "Preview");
  const iframe = page.locator('iframe[title="Mini-app preview"]');
  const body = page.frameLocator('iframe[title="Mini-app preview"]').locator("body");
  await expect.poll(() => body.evaluate((element) => {
    const preview = element.ownerDocument.defaultView;
    return preview !== null && "miniapp" in preview;
  })).toBe(true);
  const message = "A long diagnostic from the app. ".repeat(120);
  await body.evaluate((element, text) => {
    element.ownerDocument.defaultView?.dispatchEvent(new ErrorEvent("error", { message: text }));
  }, message);
  const diagnostics = page.getByRole("region", { name: "Preview problems", exact: true });
  await expect(diagnostics).toBeVisible();
  await expect(diagnostics.getByRole("button", { name: "Rerun" })).toBeVisible();
  await expect.poll(async () => (await diagnostics.boundingBox())?.height).toBeLessThan(205);
  await expect.poll(async () => (await iframe.boundingBox())?.height).toBeGreaterThan(300);
  const details = diagnostics.getByRole("region", { name: "Problem details" });
  await expect(details).toBeVisible();
  await details.focus();
  await page.keyboard.press("End");
  await expect.poll(() => details.evaluate((node) => node.scrollTop)).toBeGreaterThan(0);
});

test("a failed Preview build leaves the mobile workspace usable", async ({ page }) => {
  await createProject(page, "Preview build error");
  await expect(page.locator('iframe[title="Mini-app preview"]')).toBeVisible();
  const editor = await openFile(page, "app.js");
  await editor.fill(Array.from({ length: 5 }, (_, index) => `import "./${"missing".repeat(36)}-${index}.js";`).join("\n"));
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const failure = page.getByRole("region", { name: "Preview build" });
  await expect(failure).toContainText("Showing the previous preview");
  await expect(failure.getByRole("link")).toHaveCount(0);
  await page.setViewportSize({ width: 390, height: 844 });
  await showSection(page, "Preview");
  await failure.getByText("Build details").click();
  const details = failure.getByRole("region", { name: "Build details" });
  await expect(details).toContainText("missing");
  await expect.poll(async () => (await page.locator('iframe[title="Mini-app preview"]').boundingBox())?.height).toBeGreaterThan(300);
  await details.focus();
  await page.keyboard.press("End");
  await expect.poll(() => details.evaluate((node) => node.scrollTop)).toBeGreaterThan(0);
  await expect(page.locator("body")).toHaveJSProperty("scrollWidth", 390);
});

test("project cards distinguish an undated release, a saved edit and a revert without downloading sources", async ({ page }) => {
  await page.goto("/");
  const client = await mcpClientFor(page);
  expect(await client.call("session_inspect")).toMatchObject({ can: { read: true, write: true, publish: true } });
  const id = `external-${crypto.randomUUID()}`;
  const project = { id, name: "Published notes", slug: "published-notes", manifest: { version: 1, visibility: "public" } };
  const files = { "index.html": "<main>Published</main>" };
  const artifact = { version: 1, entrypoint: "index.html", files };
  const { plan } = await publishProject(client, {
    project, prepare: () => ({ sources: { files }, visibility: "public", artifact, observedSourcesRevision: 0 }), confirm: async () => true,
  });
  const published = await readRelease(client, plan);
  expect(published).not.toBeNull();
  const downloads: string[] = [];
  page.on("request", (request) => { if (isFullSourceRead(request.postData() ?? "")) downloads.push(request.url()); });
  const card = page.locator(`[data-project-id="${id}"]`);
  const changes = card.getByText("Changes not deployed");
  await page.reload();
  await expect(card).toContainText("Published");
  await expect(card).not.toContainText("Edited");
  await expect(changes).toHaveCount(0);

  let revision = published!.sourcesRevision;
  for (const html of ["<main>Edited</main>", files["index.html"]]) {
    const draft = { ...project, files: { "index.html": html }, directories: [], updatedAt: Date.now() };
    const upload = await client.upload(new TextEncoder().encode(JSON.stringify(draft)), id);
    await client.call("project_sources_save", { projectId: id, transferId: upload.transferId, expectedRevision: revision });
    await client.cancel(upload.transferId);
    const saved = await readSavedSources(page, id);
    expect(saved.files).toEqual(draft.files);
    revision = saved.revision;
    await page.reload();
    await expect(card).toContainText("Edited just now");
    await expect(changes).toHaveCount(html === files["index.html"] ? 0 : 1);
  }
  expect(downloads).toEqual([]);
});

test("a browser build failure stays in Preview when the app is published through MCP", async ({ page }, testInfo) => {
  await page.goto("/");
  const client = await mcpClientFor(page);
  const session = await client.call<{ can: { publish: boolean } }>("session_inspect");
  expect(session.can.publish).toBe(true);
  const id = `external-${crypto.randomUUID()}`;
  const project = { id, name: "Field notes", slug: "field-notes", manifest: { version: 1, visibility: "public" } };
  const sources = { files: { "index.html": "<main></main>", "app.js": 'import "react";' } };
  const artifact = { version: 1, entrypoint: "index.html", files: { "index.html": "<main>Published from a folder</main>" } };
  const { plan } = await publishProject(client, {
    project, prepare: () => ({ sources, visibility: "public", artifact, observedSourcesRevision: 0 }), confirm: async () => true,
  });
  const published = await readRelease<{ url: string }>(client, plan);
  expect(published).not.toBeNull();
  await page.goto(`/app/${id}`);
  const failure = page.getByRole("region", { name: "Preview build" });
  await expect(failure).toContainText("The published app is unchanged");
  await expect(failure).toContainText("packages this preview needs");
  await expect(failure.getByRole("link", { name: "Open published app" })).toHaveAttribute("href", published!.receipt.url);
  await page.screenshot({ path: testInfo.outputPath("published-preview.png") });
  await expect(page.locator('iframe[title="Mini-app preview"]')).toHaveCount(0);
  const details = failure.getByText(/react is not in package.json/);
  await expect(details).toBeHidden();
  await failure.getByText("Build details").click();
  await expect(details).toBeVisible();

  for (const section of ["Data", "Settings", "Uploads"] as const) {
    await showSection(page, section);
    await expect(failure).toBeHidden();
    await expect(page.getByRole("region", { name: "Workspace notices" })).toBeHidden();
  }
  await (await openFile(page, "app.js")).fill('document.body.textContent = "Preview restored";');
  await failure.getByRole("button", { name: "Retry preview" }).click();
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').locator("body")).toHaveText("Preview restored");
  await expect(failure).toHaveCount(0);
});

test("Preview runs the local module an HTML page names when there is no app.js", async ({ page }) => {
  await page.goto("/");
  const projectId = `static-${crypto.randomUUID()}`;
  const project = {
    id: projectId, name: "Explicit script", slug: projectId, manifest: { version: 1, visibility: "public" },
    directories: [], updatedAt: Date.now(),
    files: {
      "index.html": '<!doctype html><main>Before script</main><script type="module" data-note=" src=ignore" src="./start.js"></script>',
      "start.js": 'import { heading } from "./lib/heading.js"; document.querySelector("main").textContent = heading;',
      "lib/heading.js": 'export const heading = "Local module ran";' } };
  const cookie = (await page.context().cookies()).map(({ name, value }) => `${name}=${value}`).join("; ");
  const client = new McpClient(new URL("/mcp", page.url()).href, {
    fetch: (input, init) => fetch(input, {...init, headers: {...Object.fromEntries(new Headers(init?.headers)), cookie } }) });
  await client.call("project_create", { projectId, name: project.name, slug: project.slug, manifest: project.manifest });
  const upload = await client.upload(new TextEncoder().encode(JSON.stringify(project)), projectId);
  try {
    await client.call("project_sources_save", { projectId, transferId: upload.transferId, expectedRevision: 0 });
  } finally {
    await client.cancel(upload.transferId);
  }
  await page.goto(`/app/${projectId}`);
  const frame = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(frame.getByRole("main")).toHaveText("Local module ran");
  await expect(page.getByRole("region", { name: "Preview build" })).toHaveCount(0);
});

test("uploads added through the app appear in the editor file list", async ({ page }) => {
  await createProject(page, "Preview files");
  await showSection(page, "Preview");
  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await preview.locator('input[type="file"]').setInputFiles({ name: "elena furia.png", mimeType: "image/png", buffer: Buffer.from("fake-png-bytes") });
  await expect(preview.getByRole("img", { name: "elena furia.png" })).toBeVisible();
  await expect(preview.getByText("Alice", { exact: true })).toBeVisible();
  await showSection(page, "Uploads");
  const uploads = page.getByRole("region", { name: "Uploads", exact: true });
  await expect(uploads.getByText("elena furia.png", { exact: true })).toBeVisible();
});

test("a Gate-approved proposal previews before Apply and isolates discarded rows", async ({ page }) => {
  const projectPath = await createProject(page, "Proposal preview", "tasks");
  const projectId = projectPath.split("/").at(-1)!;
  const retainedAsset = await seedRetainedBinary(page, projectId);
  await page.reload();
  await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
  await showSection(page, "Preview");
  let preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await preview.locator("#task-input").fill("Saved row");
  await preview.getByRole("button", { name: "Add task" }).click();
  await expect(preview.getByText("Saved row", { exact: true })).toBeVisible();
  await preview.locator('input[type="file"]').setInputFiles({ name: "proposal-proof.png", mimeType: "image/png", buffer: Buffer.from("preview-image-bytes") });
  await expect(preview.getByText("Alice", { exact: true })).toBeVisible();
  await expect(preview.getByRole("img", { name: "proposal-proof.png" })).toBeVisible();

  const fixture = await installProposalFixture(page);
  await connectProposalFixture(page);
  fixture.setScenario("discard");
  await askFixture(page, "Discard this preview proposal after checking it.");
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible({ timeout: 30_000 });
  let proposalFrame = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(proposalFrame.locator("#proposal-rows")).toHaveText("Saved row");
  await expect(proposalFrame.locator("#proposal-actor")).toHaveText("Alice");
  await expect(proposalFrame.locator("#proposal-files")).toHaveText("proposal-proof.png");
  await showSection(page, "Describe");
  await expect(page.getByText("Validated. Sources, schema, preview rows and actions hold.")).toBeVisible({ timeout: 30_000 });
  await expect(page.getByRole("button", { name: "Apply", exact: true })).toBeEnabled();
  await showSection(page, "Preview");
  await page.screenshot({ path: "/tmp/konae-u3-proposal/proposal-before-apply.png" });

  const original = await openFile(page, "index.html");
  expect(await original.inputValue()).not.toContain("PROPOSAL PREVIEW");
  await showSection(page, "Preview");
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible();
  await showSection(page, "Describe");
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await showSection(page, "Preview");
  preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(preview.getByText("Saved row", { exact: true })).toBeVisible();
  await expect(preview.getByText("Alice", { exact: true })).toBeVisible();
  await expect(preview.getByRole("img", { name: "proposal-proof.png" })).toBeVisible();

  fixture.setScenario("apply");
  await showSection(page, "Describe");
  await askFixture(page, "Show the checked proposal and apply it.");
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible({ timeout: 30_000 });
  proposalFrame = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(proposalFrame.locator("#proposal-rows")).toHaveText("Saved row");
  await expect(proposalFrame.locator("#proposal-actor")).toHaveText("Alice");
  await expect(proposalFrame.locator("#proposal-files")).toHaveText("proposal-proof.png");
  await expect(page.getByText("Validated. Sources, schema, preview rows and actions hold.")).toBeVisible({ timeout: 30_000 });
  await page.getByRole("button", { name: "Apply", exact: true }).click();
  await showSection(page, "Preview");
  proposalFrame = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(proposalFrame.getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible();
  await expect(proposalFrame.locator("#proposal-rows")).toHaveText("Saved row");
  await expect(proposalFrame.locator("#proposal-actor")).toHaveText("Alice");
  await expect(proposalFrame.locator("#proposal-files")).toHaveText("proposal-proof.png");
  await openFile(page, "index.html");
  expect(await page.getByLabel("index.html code editor").inputValue()).toContain("PROPOSAL PREVIEW");
  await waitForKernelSave(page);
  const savedSources = await readSavedSources(page, projectId);
  expect(savedSources.files["public/retained.png"]).toBe(retainedAsset);
  expect(savedSources.encodings?.["public/retained.png"]).toBe("base64");

  fixture.setScenario("blocked");
  await showSection(page, "Describe");
  await askFixture(page, "Give me two invalid row-reading actions.");
  await expect(page.getByText("Check code: notify.column-unknown")).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText("Try this. Name columns of the table the statement changes, in notify \"changes\" and \"to\".")).toBeVisible();
  await expect(page.getByText("3 more problems need fixing.")).toBeVisible();
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "BLOCKED PROPOSAL" })).toHaveCount(0);
  await page.getByRole("button", { name: "Discard", exact: true }).click();

  fixture.setScenario("preview-behind");
  await showSection(page, "Describe");
  await askFixture(page, "Show the schema change and explain what the preview could not check.");
  await expect(page.getByText("Validated. Sources, schema and actions hold. The preview rows were not checked.", { exact: true })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText(/The preview's test database is behind schema\.sql/)).toBeVisible();
  await expect(page.getByText("Its table tasks has no due_at.", { exact: true })).toBeVisible();
  await expect(page.getByText(/try the change on konae dev or a published Deployment\./i)).toBeVisible();
  await page.getByRole("button", { name: "Discard", exact: true }).click();

  fixture.setScenario("build-fail");
  await showSection(page, "Describe");
  await askFixture(page, "Try an invalid script so preview preparation fails.");
  const applyButton = page.locator(".agent-proposal").getByRole("button", { name: "Apply", exact: true });
  await expect(applyButton).toBeDisabled({ timeout: 30_000 });
  await expect(page.getByText(/The proposal preview could not be prepared\./)).toBeVisible({ timeout: 30_000 });
  await page.getByRole("button", { name: "Discard", exact: true }).click();
});

async function previewProposal(page: Page) {
  const projectPath = await createProject(page, "Stale proposal");
  const projectId = projectPath.split("/").at(-1)!;
  const before = await readSavedSources(page, projectId);
  const fixture = await installProposalFixture(page);
  await connectProposalFixture(page);
  fixture.setScenario("drift");
  await askFixture(page, "Change the heading and script.");
  const apply = page.locator(".agent-proposal").getByRole("button", { name: "Apply", exact: true });
  await expect(apply).toBeEnabled({ timeout: 30_000 });
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible();

  async function saveManualEdit(editor: Page) {
    const styles = await openFile(editor, "styles.css");
    const manual = `${before.files["styles.css"]}\nbody { color: navy; }`;
    const confirmation = editor.waitForResponse(response => {
      if (!response.url().endsWith("/mcp") || response.request().method() !== "POST") return false;
      const call = response.request().postDataJSON()?.params;
      return call?.name === "project_sources_save" && call.arguments.projectId === projectId;
    });
    await styles.fill(manual);
    await expect(styles).toHaveValue(manual);
    expect((await confirmation).ok()).toBe(true);
    const saved = await readSavedSources(editor, projectId);
    expect(saved.revision).toBe(before.revision + 1);
    expect(saved.files).toEqual({ ...before.files, "styles.css": manual });
    return saved;
  }
  return { apply, projectPath, projectId, before, saveManualEdit };
}

async function holdRevisionAndRecordSaves(page: Page) {
  const saves: Request[] = [];
  await page.route("**/mcp", route => {
    const call = route.request().postDataJSON()?.params;
    if (call?.name === "project_inspect") return route.abort();
    if (call?.name === "project_sources_save") saves.push(route.request());
    return route.continue();
  });
  return saves;
}

test("a manual edit in the same tab withdraws a stale proposal", async ({ page }) => {
  const { apply, saveManualEdit } = await previewProposal(page);
  const saved = await saveManualEdit(page);
  await showSection(page, "Describe");
  await expect(apply).toHaveCount(0);
  await expect(await openFile(page, "styles.css")).toHaveValue(saved.files["styles.css"]);
});

test("a stale proposal cannot overwrite a manual edit saved in another tab", async ({ page, context }) => {
  const { apply, projectPath, projectId, before, saveManualEdit } = await previewProposal(page);
  const other = await context.newPage();
  await other.goto(projectPath);
  await expect(other.getByRole("tab", { name: "Files", exact: true })).toBeVisible();

  const saves = await holdRevisionAndRecordSaves(page);
  const saved = await saveManualEdit(other);
  await other.close();

  await apply.click();
  await expect(page.getByText(/changed in another tab or through another tool/)).toBeVisible();
  expect(saves).toHaveLength(1);
  expect(saves[0].postDataJSON().params.arguments.expectedRevision).toBe(before.revision);
  const response = await saves[0].response();
  expect(await response?.json()).toMatchObject({
    result: { isError: true, content: [{ text: expect.stringMatching(/^Source revision conflict/) }] },
  });
  expect(await readSavedSources(page, projectId)).toEqual(saved);
  await page.close();

  const reopened = await context.newPage();
  await reopened.goto(projectPath);
  await expect(reopened.getByRole("tab", { name: "Files", exact: true })).toBeVisible();
  await expect(await openFile(reopened, "styles.css")).toHaveValue(saved.files["styles.css"]);
  await expect(await openFile(reopened, "index.html")).toHaveValue(before.files["index.html"]);
  expect(await readSavedSources(reopened, projectId)).toEqual(saved);
});

test("the Gate and Kernel refuse a query without LIMIT with the same code and words", async ({ page }, testInfo) => {
  const projectPath = await createProject(page, "Unbounded query refusal");
  const projectId = projectPath.split("/").at(-1)!;
  const source = await readSavedSources(page, projectId);
  const program = JSON.parse(source.files["actions.json"]);
  program.actions = { "tasks.list": {
    kind: "query", access: "anonymous", statement: "SELECT id, title FROM tasks ORDER BY id DESC", bindings: [] } };
  const invalid = JSON.stringify(program);
  const message = "Action tasks.list reads rows and has no LIMIT. Add a LIMIT. A total (count, sum, avg, min or max) with no GROUP BY does not need one.";

  const fixture = await installProposalFixture(page);
  await connectProposalFixture(page);
  fixture.setScenario("unbounded");
  await askFixture(page, "Test the refusal for a row-reading query without LIMIT.");
  await expect(page.getByText("Check code: query.limit-missing", { exact: true })).toBeVisible();
  await expect(page.locator(".agent-proposal-detail").filter({ hasText: message })).toBeVisible();
  await expect(page.getByRole("button", { name: "Apply", exact: true })).toBeDisabled();
  await page.screenshot({ path: testInfo.outputPath("gate-limit-refused.png"), fullPage: true });
  await page.getByRole("button", { name: "Discard", exact: true }).click();

  const cookies = await page.context().cookies();
  const cookie = cookies.map(({ name, value }) => `${name}=${value}`).join("; ");
  const client = new McpClient(new URL("/mcp", page.url()).href, {
    fetch: (input, init) => fetch(input, {...init, headers: {...Object.fromEntries(new Headers(init?.headers)), cookie } }) });
  const session = await client.call<{ can: { publish: boolean } }>("session_inspect");
  expect(session.can.publish).toBe(true);
  const inspected = await client.call<{ project: { id: string; name: string; slug: string; manifest: Record<string, unknown> }; sourcesRevision: number }>("project_inspect", { projectId });
  const artifact = { version: 1, entrypoint: "index.html", files: {
    "index.html": '<main>Query refusal test</main><script src="app.js"></script>', "app.js": "document.body.dataset.ready = 'yes';" } };
  let refused: unknown;
  try {
    await publishProject(client, {
      project: inspected.project,
      prepare: () => ({
        sources: { files: { ...source.files, "actions.json": invalid } },
        visibility: "public", artifact, observedSourcesRevision: inspected.sourcesRevision }), confirm: async () => false });
  } catch (error) { refused = error; }
  expect(refused).toBeInstanceOf(McpError);
  expect((refused as McpError).message).toBe(message);
  expect((refused as McpError).refusal).toMatchObject({ code: "query.limit-missing", message });
  expect((await client.call<{ deployment: unknown }>("project_inspect", { projectId })).deployment).toBeNull();
  await testInfo.attach("kernel-limit-refusal", { body: JSON.stringify((refused as McpError).refusal, null, 2), contentType: "application/json" });
});

test("staging Durable KonaeAgent sends its Gate-approved proposal to the editor Preview iframe", async ({ page }) => {
  const projectPath = await createProject(page, "Durable staging preview", "tasks");
  const fixture = await installProposalFixture(page);
  await page.goto(`${projectPath}?agent=durable-local`);
  await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
  await connectProposalFixture(page);
  fixture.setScenario("drift");
  await askFixture(page, "Prepare a checked preview proposal.");

  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(preview.getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText("Validated. Sources, schema, preview rows and actions hold.")).toBeVisible({ timeout: 30_000 });
  await expect(page.locator(".agent-proposal").getByRole("button", { name: "Apply", exact: true })).toBeEnabled();
  await expect(preview.locator("html")).toHaveAttribute("data-proposal", "ready");
  await expect(page.getByRole("button", { name: "Apply", exact: true })).toHaveCount(1);
});

test("public image bytes stay with each proposal through Discard and Apply", async ({ page }) => {
  await page.addInitScript(() => {
    const active = new Set<string>();
    (window as typeof window & { __konaeObjectUrls?: Set<string> }).__konaeObjectUrls = active;
    const create = URL.createObjectURL.bind(URL);
    const revoke = URL.revokeObjectURL.bind(URL);
    URL.createObjectURL = (value: Blob | MediaSource) => { const url = create(value); active.add(url); return url; };
    URL.revokeObjectURL = (url: string) => { active.delete(url); revoke(url); };
  });
  const projectPath = await createProject(page, "Proposal public assets", "tasks");
  const projectId = projectPath.split("/").at(-1)!;
  const retainedAsset = await seedRetainedBinary(page, projectId);
  await page.reload();
  await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
  await showSection(page, "Preview");
  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  const appliedImage = preview.locator("#asset-image");
  await expect.poll(() => appliedImage.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(4);
  await expect.poll(() => preview.locator("#stylesheet-probe").evaluate((node) => getComputedStyle(node).color)).toBe("rgb(16, 32, 48)");
  expect(await preview.locator("#stylesheet-probe").evaluate((node) => getComputedStyle(node).backgroundImage)).toContain("data:image/png;base64,");
  const screenMedia = await preview.locator("#media-default-probe").evaluate((node) => {
    const defaultStyle = getComputedStyle(node);
    const printStyle = getComputedStyle(document.querySelector(".media-print-probe")!);
    const disabledStyle = getComputedStyle(document.querySelector(".media-disabled-probe")!);
    const disabledSheet = [...document.styleSheets].find((sheet) => (sheet.ownerNode as HTMLStyleElement).dataset.konaeMedia !== undefined);
    return { defaultColor: defaultStyle.color, printColor: printStyle.color, defaultBackground: defaultStyle.backgroundColor, disabledBackground: disabledStyle.backgroundColor, disabled: disabledSheet?.disabled, disabledMedia: (disabledSheet?.ownerNode as HTMLStyleElement | undefined)?.media, printMedia: [...document.querySelectorAll("style")].find((style) => style.media === "print")?.media };
  });
  expect(screenMedia.printColor).toBe(screenMedia.defaultColor);
  expect(screenMedia.disabledBackground).toBe(screenMedia.defaultBackground);
  expect(screenMedia.disabled).toBe(true);
  expect(screenMedia.disabledMedia).toBe("screen");
  expect(screenMedia.printMedia).toBe("print");
  const appliedDataUrl = await appliedImage.getAttribute("src");
  expect(appliedDataUrl).toContain("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+");

  await preview.locator("#task-input").fill("Saved row");
  await preview.getByRole("button", { name: "Add task" }).click();
  await expect(preview.getByText("Saved row", { exact: true })).toBeVisible();
  await preview.locator('input[type="file"]').setInputFiles({ name: "proposal-proof.png", mimeType: "image/png", buffer: Buffer.from("preview-image-bytes") });
  await expect(preview.getByText("Alice", { exact: true })).toBeVisible();
  await expect(preview.getByRole("img", { name: "proposal-proof.png" })).toBeVisible();

  const fixture = await installProposalFixture(page);
  await connectProposalFixture(page);
  const storageBefore = await page.evaluate(() => JSON.stringify(Object.entries(localStorage).sort(([a], [b]) => a.localeCompare(b))));
  const objectUrlsIn = async () => {
    const frame = page.frames().find((candidate) => candidate.parentFrame() !== null);
    return frame?.evaluate(() => (window as typeof window & { __konaeObjectUrls?: Set<string> }).__konaeObjectUrls?.size ?? 0) ?? 0;
  };

  for (let iteration = 0; iteration < 3; iteration += 1) {
    const useAlternateImage = iteration % 2 === 1;
    fixture.setScenario(useAlternateImage ? "asset-discard-applied" : "asset-discard");
    await showSection(page, "Describe");
    await askFixture(page, `Preview the candidate image ${iteration + 1}.`);
    await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible({ timeout: 30_000 });
    const candidate = page.frameLocator('iframe[title="Mini-app preview"]').locator("#asset-image");
    await expect.poll(() => candidate.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(4);
    await expect.poll(() => page.frameLocator('iframe[title="Mini-app preview"]').locator("#stylesheet-probe").evaluate((node) => getComputedStyle(node).color)).toBe("rgb(16, 32, 48)");
    const candidateMedia = await page.frameLocator('iframe[title="Mini-app preview"]').locator("#media-default-probe").evaluate((node) => {
      const defaultStyle = getComputedStyle(node);
      return { defaultColor: defaultStyle.color, printColor: getComputedStyle(document.querySelector(".media-print-probe")!).color };
    });
    expect(candidateMedia.printColor).toBe(candidateMedia.defaultColor);
    const candidateDataUrl = await candidate.getAttribute("src");
    expect(candidateDataUrl).toContain("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+");
    const candidateBytesUrl = candidateDataUrl?.split("#", 1)[0];
    const appliedBytesUrl = appliedDataUrl?.split("#", 1)[0];
    if (useAlternateImage) expect(candidateBytesUrl).toBe(appliedBytesUrl);
    else expect(candidateBytesUrl).not.toBe(appliedBytesUrl);
    await candidate.scrollIntoViewIfNeeded();
    await page.waitForTimeout(100);
    await page.screenshot({ path: "/tmp/konae-u1b2-assets-luna/proposal-public-image.png" });
    const candidateFrame = page.frames().find((frame) => frame.parentFrame() !== null);
    expect(await candidateFrame?.evaluate(() => [...document.images].map((image) => image.src))).toContain(await candidate.getAttribute("src"));
    expect(await objectUrlsIn()).toBe(0);
    await showSection(page, "Describe");
    await page.getByRole("button", { name: "Discard", exact: true }).click();
    await showSection(page, "Preview");
    await expect.poll(() => preview.locator("#asset-image").evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(4);
    await expect(preview.locator("#asset-image")).toHaveAttribute("src", appliedDataUrl!);
    await expect.poll(() => preview.locator("#stylesheet-probe").evaluate((node) => getComputedStyle(node).color)).toBe("rgb(16, 32, 48)");
    await expect(preview.getByText("Saved row", { exact: true })).toBeVisible();
    await expect(preview.getByText("Alice", { exact: true })).toBeVisible();
    await expect(preview.getByRole("img", { name: "proposal-proof.png" })).toBeVisible();
    expect(await objectUrlsIn()).toBe(0);
    expect(await page.evaluate(() => JSON.stringify(Object.entries(localStorage).sort(([a], [b]) => a.localeCompare(b))))).toBe(storageBefore);
  }

  fixture.setScenario("asset-apply");
  await showSection(page, "Describe");
  await askFixture(page, "Show the candidate public image and apply it.");
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "PROPOSAL PREVIEW" })).toBeVisible({ timeout: 30_000 });
  const candidate = page.frameLocator('iframe[title="Mini-app preview"]').locator("#asset-image");
  await expect.poll(() => candidate.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(4);
  await expect.poll(() => page.frameLocator('iframe[title="Mini-app preview"]').locator("#stylesheet-probe").evaluate((node) => getComputedStyle(node).color)).toBe("rgb(16, 32, 48)");
  expect(await candidate.getAttribute("src")).not.toBe(appliedDataUrl);
  await page.getByRole("button", { name: "Apply", exact: true }).click();
  await showSection(page, "Preview");
  await expect.poll(() => preview.locator("#asset-image").evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(4);
  expect(await preview.locator("#asset-image").getAttribute("src")).toBe(await candidate.getAttribute("src"));
  await expect(preview.getByText("Saved row", { exact: true })).toBeVisible();
  await expect(preview.getByText("Alice", { exact: true })).toBeVisible();
  await expect(preview.locator("#proposal-files")).toHaveText("proposal-proof.png");
  expect(await objectUrlsIn()).toBe(0);
  await waitForKernelSave(page);
  const savedSources = await readSavedSources(page, projectId);
  expect(savedSources.files["public/retained.png"]).toBe(retainedAsset);
  expect(savedSources.files["public/applied.png"]).toBeDefined();
  expect(savedSources.files["public/candidate.png"]).toBeDefined();
  expect(savedSources.encodings?.["public/applied.png"]).toBe("base64");
  expect(savedSources.encodings?.["public/candidate.png"]).toBe("base64");
});

test("manual action edits leave the running preview unchanged until Run", async ({ page }) => {
  await createProject(page, "Run applies action edits", "tasks");
  await page.reload();
  await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
  await showSection(page, "Preview");
  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await preview.locator("html").evaluate((root) => { root.setAttribute("data-mount-probe", "same-document"); });
  await preview.locator("#task-input").fill("Before edit");
  await preview.getByRole("button", { name: "Add task" }).click();
  await expect(preview.getByText("Before edit", { exact: true })).toBeVisible();

  const actions = await openFile(page, "actions.json");
  const original = await actions.inputValue();
  expect(original).toContain('"tasks.list"');
  await actions.fill(original.replace('"tasks.list": {', '"tasks.pending": {'));
  await showSection(page, "Preview");
  await expect(preview.locator("html")).toHaveAttribute("data-mount-probe", "same-document");
  await expect(preview.getByText("Before edit", { exact: true })).toBeVisible();
  await preview.locator("#task-input").fill("Still using the checked preview");
  await preview.getByRole("button", { name: "Add task" }).click();
  await expect(preview.getByText("Still using the checked preview", { exact: true })).toBeVisible();

  await showSection(page, "Files");
  await page.getByRole("button", { name: "Check", exact: true }).click();
  await expect(page.locator(".preview-problems")).toContainText("Server action not declared.", { timeout: 30_000 });
});

test("a stale contact email save shows the current value", async ({ page, context, browser }) => {
  const email = `owner-${crypto.randomUUID()}@example.test`;
  const password = "Owner-test-password-2026";
  const client = `192.0.2.${1 + Math.floor(Math.random() * 254)}`;
  const signup = await signupOwner(page, client, email, password);
  expect(signup.ok).toBe(true);
  const projectPath = await createProject(page, `Email conflict ${Date.now()}`);
  await publish(page);
  const settings = await openSettings(page, "General");
  await expect(settings.getByLabel("Email", { exact: true })).toHaveValue(email);

  const secondContext = await browser.newContext({ baseURL: new URL(page.url()).origin });
  try {
    const second = await secondContext.newPage();
    await second.goto(projectPath);
    const signIn = second.locator("form#auth");
    await signIn.getByLabel("Email").fill(email);
    await signIn.getByLabel("Password").fill(password);
    await second.getByRole("button", { name: "Sign in", exact: true }).click();
    await expect(second).toHaveURL(new RegExp(`${projectPath}$`));
    const otherSettings = await openSettings(second, "General");
    await otherSettings.getByLabel("Email", { exact: true }).fill("second@example.test");
    await otherSettings.getByRole("button", { name: "Change email", exact: true }).click();
    await expect(otherSettings.getByRole("status").filter({ hasText: "Saved." })).toBeVisible();
  } finally {
    await secondContext.close();
  }

  await settings.getByLabel("Email", { exact: true }).fill("first@example.test");
  await settings.getByRole("button", { name: "Change email", exact: true }).click();
  await expect(settings.getByRole("alert")).toContainText("The setting changed since you read it.");
  await expect(settings.getByLabel("Email", { exact: true })).toHaveValue("second@example.test");
});

test("settings use the observed contact email and maintenance state after a write", async ({ page }) => {
  await createProject(page, "Settings observation");
  await publish(page);
  let settings = await openSettings(page, "Users");
  const calls: string[] = [];
  let blockedMaintenanceRead = false;
  await page.route("**/mcp", async (route) => {
    const request = route.request().postDataJSON();
    const tool = request?.params?.name;
    if (typeof tool !== "string") return route.continue();
    calls.push(tool);
    if (tool === "maintenance_read" && calls.includes("maintenance_set") && !blockedMaintenanceRead) {
      blockedMaintenanceRead = true;
      return route.fulfill({ status: 503, json: { error: "Could not read the maintenance fixture." } });
    }
    if (tool !== "contact_email_read" || !calls.includes("contact_email_set")) return route.continue();
    const response = await route.fetch();
    const packet = await response.json();
    packet.result.structuredContent.result.contactEmail = "other@example.test";
    await route.fulfill({ response, json: packet });
  });
  settings = await openSettings(page, "General");
  await settings.getByLabel("Email", { exact: true }).fill("Changed@example.test");
  await settings.getByRole("button", { name: "Change email", exact: true }).click();
  await expect(settings.getByRole("alert")).toContainText("The contact email does not show the change yet.");
  await expect(settings.getByText("Saved.", { exact: true })).toHaveCount(0);
  await expect(settings.getByLabel("Email", { exact: true })).toHaveValue("other@example.test");
  expect(calls.filter((tool) => tool.startsWith("contact_email")).slice(-2)).toEqual(["contact_email_set", "contact_email_read"]);

  settings = await openSettings(page, "General");
  await settings.getByRole("button", { name: "Put in maintenance", exact: true }).click();
  await expect(settings.getByRole("region", { name: "Maintenance", exact: true }).getByRole("alert")).toContainText("Could not read the maintenance fixture.");
  await settings.getByRole("button", { name: "Retry loading", exact: true }).click();
  await expect(settings.getByText("In maintenance", { exact: true })).toBeVisible();
  expect(calls.filter((tool) => tool.startsWith("maintenance")).slice(-3)).toEqual(["maintenance_set", "maintenance_read", "maintenance_read"]);
});

test("a generated address move retries the inspection without writing twice", async ({ page }) => {
  await page.setViewportSize({ width: 1300, height: 900 });
  await createProject(page, "Observed address");
  await publish(page);
  const settings = await openSettings(page, "Addresses");
  const generated = settings.getByRole("region", { name: "Generated address", exact: true });
  await expect(generated).toBeVisible();
  const calls: string[] = [];
  let blockedInspection = false;
  await page.route("**/mcp", async (route) => {
    const tool = route.request().postDataJSON()?.params?.name;
    if (tool !== "hostname_set" && tool !== "project_inspect") return route.continue();
    calls.push(tool);
    if (tool === "project_inspect" && calls.includes("hostname_set") && !blockedInspection) {
      blockedInspection = true;
      return route.fulfill({ status: 503, json: { error: "Could not read the address fixture." } });
    }
    return route.continue();
  });
  await generated.getByLabel("Name", { exact: true }).fill("observed-address-move");
  await generated.getByRole("button", { name: "Change address", exact: true }).click();
  await generated.getByRole("button", { name: "Move address", exact: true }).click();
  await expect(generated.getByRole("alert")).toContainText("Could not read the address fixture.");
  await expect(generated.getByRole("button", { name: "Change address", exact: true })).toBeDisabled();
  await generated.getByRole("button", { name: "Retry loading", exact: true }).click();
  await expect(generated.getByRole("status")).toContainText("This app now answers at");
  await expect(generated.getByRole("link")).toHaveAttribute("href", /\/\/observed-address-move\./);
  expect(calls.slice(calls.indexOf("hostname_set"))).toEqual(["hostname_set", "project_inspect", "project_inspect"]);
});

test("mobile domain settings persist claims, explain TXT checks and confirm changes", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.setViewportSize({ width: 320, height: 740 });
  await page.emulateMedia({ colorScheme: "dark" });
  const projectPath = await createProject(page, "Mobile domain review");
  let settings = await openSettings(page, "Addresses");
  await expect(settings.getByText("No address yet", { exact: true })).toBeVisible();
  await publish(page);
  settings = await openSettings(page, "Addresses");
  await settings.getByLabel("Domain", { exact: true }).fill("https://notes.example.test/path");
  await settings.getByRole("button", { name: "Add domain", exact: true }).click();
  await expect(settings.getByLabel("Domain", { exact: true })).toHaveAttribute("aria-invalid", "true");
  await expect(settings.getByText("Enter only the hostname, without https:// or a path.", { exact: true })).toBeVisible();
  await expect(settings.getByRole("button", { name: "Reload domain settings", exact: true })).toHaveCount(0);
  await settings.getByLabel("Domain", { exact: true }).fill("notes.example.test");
  await settings.getByRole("button", { name: "Add domain", exact: true }).click();
  await expect(settings.getByText("Waiting for TXT", { exact: true })).toBeVisible();
  await expect(settings.getByText("_konae.notes.example.test", { exact: true })).toBeVisible();
  await expect(settings.getByRole("button", { name: "Copy TXT value", exact: true })).toBeVisible();
  await settings.getByRole("button", { name: "Copy TXT name", exact: true }).click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe("_konae.notes.example.test");
  const token = await settings.locator(".domain-record code").nth(1).textContent();
  await settings.getByRole("button", { name: "Copy TXT value", exact: true }).click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(token);
  await expect(settings.getByText("Not checked", { exact: true })).toBeVisible();
  await settings.getByRole("button", { name: "Check TXT record", exact: true }).click();
  await expect(settings.getByText("Ownership is still pending.", { exact: false })).toBeVisible();
  await page.goto(projectPath);
  settings = await openSettings(page, "Addresses");
  await expect(settings.getByLabel("Domain", { exact: true })).toHaveValue("notes.example.test");
  await settings.getByLabel("Domain", { exact: true }).fill("new-notes.example.test");
  await settings.getByRole("button", { name: "Change domain", exact: true }).click();
  await expect(settings.getByRole("region", { name: "Confirm domain change", exact: true })).toContainText("even if the new TXT is still pending");
  await settings.getByRole("button", { name: "Cancel change", exact: true }).click();
  await expect(settings.getByText("_konae.notes.example.test", { exact: true })).toBeVisible();
  await settings.getByRole("button", { name: "Change domain", exact: true }).click();
  await settings.getByRole("button", { name: "Replace domain", exact: true }).click();
  await expect(settings.getByText("_konae.new-notes.example.test", { exact: true })).toBeVisible();
  await settings.getByRole("button", { name: "Remove domain", exact: true }).click();
  await settings.getByRole("button", { name: "Confirm removal", exact: true }).click();
  await expect(settings.getByText("No custom domain", { exact: true })).toBeVisible();
  await page.setViewportSize({ width: 390, height: 844 });
  await page.emulateMedia({ colorScheme: "light" });
  const bounds = await settings.boundingBox();
  expect(bounds?.width).toBeLessThanOrEqual(390);
});

test("Features lists every optional module, saves in place and reads back after reload", async ({ page }) => {
  const projectPath = await createProject(page, "Module settings");
  const projectId = projectPath.split("/").at(-1)!;
  await seedRetainedBinary(page, projectId);
  await page.reload();
  let settings = await openSettings(page, "Features");
  const optional = sdkContract.modules.filter((module) => module.switch && module.settings === "features").map((module) => module.name);
  await expect(settings.locator(".feature-key")).toHaveText(optional);
  await expect(settings.getByRole("switch")).toHaveCount(0);
  await publish(page);
  settings = await openSettings(page, "Features");
  const files = settings.locator("#feature-files");
  const access = files.getByLabel("Who can open uploaded files", { exact: true });
  await access.selectOption("app-users");
  await files.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(files.getByText("Saved. The live app uses it now.", { exact: true })).toBeVisible();
  await expect(access).toHaveValue("app-users");
  await access.selectOption("");
  await files.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(files.getByText("Saved. The live app uses it now.", { exact: true })).toBeVisible();
  await expect(access).toHaveValue("");
  const seo = settings.locator("#feature-seo");
  const canonical = seo.getByLabel("Canonical address", { exact: true });
  await seo.getByText("Options", { exact: true }).click();
  await expect(canonical.locator("option")).toContainText(["Custom domain", "Generated hostname", "Path address"]);
  await canonical.selectOption("path");
  const image = seo.getByLabel("Card image", { exact: true });
  await expect(image.locator("option")).toContainText(["retained.png"]);
  await image.selectOption("retained.png");
  const cardImage = await page.request.get(new URL(`/p/${projectId}/retained.png`, page.url()).href);
  expect(cardImage.ok()).toBe(true);
  await seo.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(seo.getByText("Saved. What the live app does now is below.", { exact: true })).toBeVisible();
  await seo.getByRole("switch", { name: "Search listing", exact: true }).click();
  await expect(seo.getByText("Search listing is on in the live app.", { exact: true })).toBeVisible();
  await page.reload();
  settings = await openSettings(page, "Features");
  await expect(settings.getByRole("switch", { name: "Search listing", exact: true })).toHaveAttribute("aria-checked", "true");
  await expect(settings.getByLabel("Canonical address", { exact: true })).toHaveValue("path");
  await expect(settings.getByLabel("Card image", { exact: true })).toHaveValue("retained.png");
});

test("Settings keeps a draft, turns on what a feature needs and renames the app", async ({ page }) => {
  await createProject(page, "Draft settings", "notes");
  await publish(page);
  let settings = await openSettings(page, "Features");
  const files = settings.locator("#feature-files");
  await files.getByText("Options", { exact: true }).click();
  const access = files.getByLabel("Who can open uploaded files", { exact: true });
  await access.selectOption("app-users");
  await page.keyboard.press("Escape");
  await showSection(page, "Data");
  await showSection(page, "Settings");
  await openSettings(page, "General");
  await openSettings(page, "Features");
  await expect(access).toHaveValue("app-users");
  await files.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(access).toHaveValue("");

  const fileSwitch = files.getByRole("switch", { name: "File storage", exact: true });
  await expect(fileSwitch).toHaveAttribute("aria-checked", "false");
  const ocr = settings.locator("#feature-ocr");
  await expect(ocr.getByRole("switch")).toBeDisabled();
  await ocr.getByRole("button", { name: "Turn on with File storage", exact: true }).click();
  await expect(ocr.getByRole("switch")).toHaveAttribute("aria-checked", "true");
  await expect(fileSwitch).toBeDisabled();
  await expect(files.getByText("OCR needs it, so it stays on.", { exact: true })).toBeVisible();

  settings = await openSettings(page, "General");
  await settings.getByLabel("Name", { exact: true }).fill("Renamed settings");
  await settings.getByRole("button", { name: "Rename", exact: true }).click();
  await expect(settings.getByText("The live app is still called Draft settings until you deploy.", { exact: false })).toBeVisible();
  await publish(page);
  await page.reload();
  settings = await openSettings(page, "General");
  await expect(settings.getByLabel("Name", { exact: true })).toHaveValue("Renamed settings");
  await expect(settings.getByText("is still called", { exact: false })).toHaveCount(0);
});

test("the build agent confirms module changes and reads them back", async ({ page }) => {
  const projectPath = await createProject(page, "Agent module settings");
  await publish(page);
  await installModuleSetFixture(page);
  await connectProposalFixture(page);
  const calls: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname !== "/mcp") return;
    try {
      const body = request.postDataJSON();
      if (body.method === "tools/call") calls.push(body.params.name);
    } catch { }
  });
  await askFixture(page, "Turn on seo and use the path address.");
  const confirm = page.getByRole("dialog", { name: "Allow the agent to do this?" });
  await expect(confirm.getByText("The agent will turn on Search listing (seo) and set Canonical address to Path address.", { exact: true })).toBeVisible({ timeout: 30_000 });
  await confirm.getByRole("button", { name: "Allow", exact: true }).click();
  await expect(page.getByText("I read the module state after the change.", { exact: true })).toBeVisible({ timeout: 30_000 });
  expect(calls).toContain("module_set");
  expect(calls.lastIndexOf("modules_read")).toBeGreaterThan(calls.indexOf("module_set"));
  const cookie = (await page.context().cookies()).map(({ name, value }) => `${name}=${value}`).join("; ");
  const client = new McpClient(new URL("/mcp", page.url()).href, { fetch: (input, init) => fetch(input, { ...init, headers: { ...Object.fromEntries(new Headers(init?.headers)), cookie } }) });
  const readback = await client.call<{ modules: { seo: { state: { on: boolean; canonical: string } } } }>("modules_read", { projectId: projectPath.split("/").at(-1) });
  expect(readback.modules.seo.state).toMatchObject({ on: true, canonical: "path" });

  const secondPath = await createProject(page, "Declined module change");
  await publish(page);
  await installModuleSetFixture(page);
  await askFixture(page, "Turn on seo and use the path address.");
  const declined = page.getByRole("dialog", { name: "Allow the agent to do this?" });
  await expect(declined).toBeVisible({ timeout: 30_000 });
  await declined.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(page.getByText("I read the module state after the change.", { exact: true }).last()).toBeVisible({ timeout: 30_000 });
  const current = await client.call<{ modules: { seo: { state: { on: boolean } } } }>("modules_read", { projectId: secondPath.split("/").at(-1) });
  expect(current.modules.seo.state.on).toBe(false);

  const authPath = await createProject(page, "Agent auth settings");
  await publish(page);
  await installModuleSetFixture(page, { module: "auth", on: true, options: { signupPolicy: { mode: "allowlist", allowlist: ["@example.test"] } } });
  await askFixture(page, "Set signup to the example.test allowlist.");
  const authConfirm = page.getByRole("dialog", { name: "Allow the agent to do this?" });
  await expect(authConfirm.getByText("The agent will turn on App accounts (auth) and set Who can create an account to Allowlist (@example.test).", { exact: true })).toBeVisible({ timeout: 30_000 });
  await authConfirm.getByRole("button", { name: "Allow", exact: true }).click();
  await expect(page.getByText("I read the module state after the change.", { exact: true }).last()).toBeVisible({ timeout: 30_000 });
  const authReadback = await client.call<{ modules: { auth: { state: { on: boolean; signupPolicy: { mode: string; allowlist: string[] } } } } }>("modules_read", { projectId: authPath.split("/").at(-1) });
  expect(authReadback.modules.auth.state).toMatchObject({ on: true, signupPolicy: { mode: "allowlist", allowlist: ["@example.test"] } });
});

test("the agent enables Data and actions after the Gate blocks a static app proposal", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "New project" }).click();
  const name = "Static action proposal";
  await page.getByRole("textbox", { name: "What should it do?", exact: true }).fill("A static page with a greeting.");
  await page.getByRole("textbox", { name: "Project name", exact: true }).fill(name);
  await page.getByRole("radio", { name: /No template/ }).check();
  const projectSaved = page.waitForResponse((response) => {
    const body = response.request().postData() ?? "";
    return new URL(response.url()).pathname === "/mcp" && response.ok()
      && (body.includes('"project_sources_save"') || (body.includes('"project_create"') && body.includes('"sourcesTransferId"')));
  });
  await page.getByRole("button", { name: /^Create/ }).click();
  await expect(page).toHaveURL(/\/app\/[^/]+$/);
  await projectSaved;
  const projectId = new URL(page.url()).pathname.split("/").at(-1)!;
  const files = await openExplorer(page);
  for (const file of ["actions.json", "schema.sql"]) {
    await files.getByRole("button", { name: file, exact: true }).click();
    await files.getByRole("button", { name: "Delete selected path" }).click();
    const deletion = page.getByRole("dialog", { name: "Delete this file?" });
    await deletion.getByRole("button", { name: "Delete", exact: true }).click();
  }
  await openFile(page, "app.js").then((editor) => editor.fill("document.documentElement.dataset.static = 'ready';"));
  await waitForKernelSave(page);
  await publish(page);
  const settings = await openSettings(page, "Features");
  const actionsSwitch = settings.getByRole("switch", { name: "Data and actions", exact: true });
  if (await actionsSwitch.getAttribute("aria-checked") === "true") await actionsSwitch.click();
  await connectProposalFixture(page);
  await installActionsUpgradeFixture(page);
  const calls: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname !== "/mcp") return;
    try {
      const body = request.postDataJSON();
      if (body.method === "tools/call") calls.push(body.params.name);
    } catch { }
  });
  await askFixture(page, "Add a Server Action that answers one row.");
  await expect(page.locator(".agent-proposal")).toContainText("Module actions is off.", { timeout: 30_000 });
  await expect(page.locator(".agent-proposal")).toContainText("Check code: module.off");
  const confirm = page.getByRole("dialog", { name: "Allow the agent to do this?" });
  await expect(confirm.getByText("The agent will turn on Data and actions (actions).", { exact: true })).toBeVisible({ timeout: 30_000 });
  await confirm.getByRole("button", { name: "Allow", exact: true }).click();
  await expect(page.locator(".agent-proposal").getByRole("button", { name: "Apply", exact: true })).toBeEnabled({ timeout: 30_000 });
  expect(calls).toContain("module_set");
  expect(calls.lastIndexOf("modules_read")).toBeGreaterThan(calls.indexOf("module_set"));
  await page.locator(".agent-proposal").getByRole("button", { name: "Apply", exact: true }).click();
  await expect(page.getByLabel("actions.json code editor")).toContainText("hello.read", { timeout: 30_000 });
  await publish(page);
});

test("the CLI-published Konae home opens in the editor without an actions file", async ({ page }) => {
  await page.goto("/");
  const folder = await mkdtemp(path.join(tmpdir(), "konae-home-editor-"));
  try {
    await runCommand("bun", ["run", "scripts/konae.ts", "init", "--dir", folder, "--name", "Konae home"]);
    const localSettings = JSON.parse(await readFile(path.join(folder, "konae.json"), "utf8"));
    await rm(path.join(folder, "app"), { recursive: true, force: true });
    await cp(path.resolve("examples/site"), path.join(folder, "app"), { recursive: true });
    for (const docs of ["actions.json", "schema.sql", "seed.sql", "shell.js", "pages/docs", "pages/docs.html", "public/docs", "public/llms.txt", "node_modules"]) await rm(path.join(folder, "app", docs), { recursive: true, force: true });
    const settingsPath = path.join(folder, "konae.json");
    localSettings.visibility = "public";
    localSettings.modules = { seo: { on: true, canonical: "path", image: null } };
    localSettings.manifest = { version: 1, visibility: "public", routing: "pages" };
    await writeFile(settingsPath, JSON.stringify(localSettings, null, 2));
    const cookie = (await page.context().cookies()).map(({ name, value }) => `${name}=${value}`).join("; ");
    const client = new McpClient(new URL("/mcp", page.url()).href, { fetch: (input, init) => fetch(input, { ...init, headers: { ...Object.fromEntries(new Headers(init?.headers)), cookie } }) });
    const { token } = await client.call<{ token: string }>("token_create", { scopes: ["read", "write", "publish"], ttlSeconds: 600 });
    await runCommand("bun", ["run", "scripts/konae.ts", "publish", "--dir", folder, "--url", new URL(page.url()).origin], { env: { ...process.env, KONAE_MCP_TOKEN: token } });
    await page.goto(`/app/${localSettings.id}`);
    await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
    const deployButton = page.getByRole("banner").getByRole("button", { name: /^Deploy changes$/ });
    await expect(deployButton).toBeEnabled();
    await deployButton.click();
    const dialog = page.getByRole("dialog");
    await expect(dialog.getByRole("button", { name: "Deploy again", exact: true })).toBeEnabled();
  } finally {
    await rm(folder, { recursive: true, force: true });
  }
}, 90_000);

test("an editor publish keeps the SDK when a published module uses bracket access", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "New project" }).click();
  await page.getByRole("textbox", { name: "Project name", exact: true }).fill("Published auth browser call");
  await page.getByText("Start from a template instead", { exact: true }).click();
  await page.getByRole("radio", { name: /No template/ }).check();
  await page.getByRole("button", { name: /^Create/ }).click();
  await expect(page).toHaveURL(/\/app\/[^/]+$/);
  await waitForKernelSave(page);
  const projectId = new URL(page.url()).pathname.split("/").at(-1)!;
  const cookie = (await page.context().cookies()).map(({ name, value }) => `${name}=${value}`).join("; ");
  const client = new McpClient(new URL("/mcp", page.url()).href, { fetch: (input, init) => fetch(input, { ...init, headers: { ...Object.fromEntries(new Headers(init?.headers)), cookie } }) });
  const sourceRead = await client.call<{ revision: number; transfer: Transfer }>("project_sources_read", { projectId });
  const source = JSON.parse(new TextDecoder().decode(await client.download(sourceRead.transfer))) as { files: Record<string, string>; manifest: Record<string, unknown>; modules?: Record<string, { on: boolean }>; [key: string]: unknown };
  source.files = { "index.html": '<!doctype html><html><head><title>Static browser call</title></head><body><main>Ready</main><script type="module" src="/app.js"></script></body></html>', "app.js": "document.body.dataset.ready = 'yes';" };
  source.manifest = { ...source.manifest, visibility: "public" };
  source.modules = { auth: { on: false }, actions: { on: false }, files: { on: false }, http: { on: false }, calls: { on: false } };
  const sourceTransfer = await client.upload(new TextEncoder().encode(JSON.stringify(source)), projectId);
  await client.call("project_sources_save", { projectId, transferId: sourceTransfer.transferId, expectedRevision: sourceRead.revision });
  await client.cancel(sourceRead.transfer.transferId);
  await page.reload();
  await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
  await publish(page);
  const settings = await openSettings(page, "Features");
  await expect(settings.getByRole("switch", { name: "Incoming routes", exact: true })).toHaveAttribute("aria-checked", "false");
  await expect(settings.getByRole("switch", { name: "Outgoing calls", exact: true })).toHaveAttribute("aria-checked", "false");
  const signIn = await openSettings(page, "Users");
  const authSwitch = signIn.getByRole("switch", { name: "App accounts", exact: true });
  if (await authSwitch.getAttribute("aria-checked") !== "true") {
    await authSwitch.click();
    await expect(signIn.getByText("App accounts are on in the live app.", { exact: true })).toBeVisible();
  }
  await openFile(page, "app.js").then((editor) => editor.fill('window["miniapp"].auth.session().catch(() => {});'));
  await waitForKernelSave(page);
  const url = await publish(page);
  const pageResponse = await page.request.get(url);
  expect(pageResponse.ok()).toBe(true);
  expect(await pageResponse.text()).toContain("runtime.js");
}, 90_000);

test("a published action works when the page destructures the SDK", async ({ page, context }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "New project" }).click();
  await page.getByRole("textbox", { name: "Project name", exact: true }).fill("Destructured action SDK");
  await page.getByText("Start from a template instead", { exact: true }).click();
  await page.getByRole("radio", { name: /No template/ }).check();
  await page.getByRole("button", { name: /^Create/ }).click();
  await expect(page).toHaveURL(/\/app\/[^/]+$/);
  await waitForKernelSave(page);
  const projectId = new URL(page.url()).pathname.split("/").at(-1)!;
  const cookie = (await page.context().cookies()).map(({ name, value }) => `${name}=${value}`).join("; ");
  const client = new McpClient(new URL("/mcp", page.url()).href, { fetch: (input, init) => fetch(input, { ...init, headers: { ...Object.fromEntries(new Headers(init?.headers)), cookie } }) });
  const sourceRead = await client.call<{ revision: number; transfer: Transfer }>("project_sources_read", { projectId });
  const source = JSON.parse(new TextDecoder().decode(await client.download(sourceRead.transfer))) as { files: Record<string, string>; manifest: Record<string, unknown>; [key: string]: unknown };
  source.files = {
    "index.html": '<!doctype html><html><head><title>Destructured action</title></head><body><main id="answer">Loading</main><script type="module" src="/app.js"></script></body></html>',
    "app.js": 'const { actions } = window.miniapp; actions.call("notes.list").then((rows) => { document.querySelector("#answer").textContent = rows[0].value; });',
    "actions.json": JSON.stringify({ version: 1, actions: { "notes.list": { kind: "query", access: "anonymous", statement: "SELECT 'rows arrived' AS value LIMIT 1", bindings: [] } } }),
  };
  source.manifest = { ...source.manifest, visibility: "public" };
  const sourceTransfer = await client.upload(new TextEncoder().encode(JSON.stringify(source)), projectId);
  await client.call("project_sources_save", { projectId, transferId: sourceTransfer.transferId, expectedRevision: sourceRead.revision });
  await client.cancel(sourceRead.transfer.transferId);
  await page.reload();
  await expect(page.getByRole("navigation", { name: "Workspace sections" })).toBeVisible();
  const url = await publish(page);
  const app = await context.newPage();
  await app.goto(url);
  await expect(app.locator("#answer")).toHaveText("rows arrived", { timeout: 15_000 });
}, 90_000);

test("files module cannot be turned off while the app has an uploaded file", async ({ page, context }) => {
  const projectPath = await createProject(page, "Files module in use");
  const publishedUrl = await publish(page, { signup: "open" });
  let settings = await openSettings(page, "Features");
  await expect(settings.getByRole("switch", { name: "File storage", exact: true })).toHaveAttribute("aria-checked", "true");

  const app = await context.newPage();
  await app.goto(publishedUrl);
  await app.goto(new URL("/_konae/login", publishedUrl).href);
  await signInApp(app);
  await expect(app.getByRole("heading", { name: "Tiny Tasks", exact: true })).toBeVisible();
  const uploaded = await app.evaluate(async () => {
    const sdk = (window as unknown as { miniapp: { files: { upload(file: File): Promise<{ id: string }> } } }).miniapp;
    return sdk.files.upload(new File(["module in use"], "module-in-use.txt", { type: "text/plain" }));
  });
  expect(uploaded.id).toBeTruthy();

  await page.goto(projectPath);
  settings = await openSettings(page, "Features");
  await settings.getByRole("switch", { name: "File storage", exact: true }).click();
  await expect(settings.getByRole("alert")).toHaveText("The published app uses uploads or already holds uploaded files. Whoever uploaded a file deletes it in the app. Once no files are left and no page uses uploads, deploy and turn it off.");
});

test("browser builds, republishes, backs up and exports a persistent app", async ({ page, context }, testInfo) => {
  await createProject(page, `Browser tasks ${Date.now()}`);
  const explorer = await openExplorer(page);
  await page.getByRole("button", { name: "File list", exact: true }).click();
  await expect(explorer).toBeHidden();
  await page.keyboard.press("Control+b");
  await expect(explorer).toBeVisible();
  await explorer.getByRole("button", { name: "New file" }).click();
  await page.getByLabel("File path").fill("src/label.js");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await page.getByLabel("src/label.js code editor").fill("export const label = 'Compiled in the browser';");
  await expect(explorer).toBeVisible();
  await explorer.getByRole("button", { name: "action-contract.md" }).click();
  const contract = page.getByLabel("action-contract.md, generated, read only");
  await expect(contract).toHaveValue(/^# Action Contract for Browser tasks/);
  await expect(contract).toHaveAttribute("readonly", "");
  await expect(page.getByText("Generated from actions.json and schema.sql, so it cannot be edited here.")).toBeVisible();
  await expect(explorer.getByRole("button", { name: "Delete selected path" })).toBeDisabled();
  await explorer.getByRole("button", { name: "app.js" }).click();
  const editor = page.getByLabel("app.js code editor");
  await expect(explorer).toBeVisible();
  const source = await editor.inputValue();
  await editor.fill(`import { label } from './src/label.js';\n${source.replace("Nothing here yet. Anyone with this link sees the same list.", "' + label + '")}`);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(preview.getByText("Compiled in the browser")).toBeVisible();
  await waitForKernelSave(page);
  await page.reload();
  await expect(preview.getByText("Compiled in the browser")).toBeVisible();
  const url = await publish(page, { signup: "open" });
  const app = await context.newPage();
  await app.goto(url);
  await expect(app.getByText("Compiled in the browser")).toBeVisible();
  await app.getByPlaceholder(/Add one small thing/).fill("Survives a new release");
  await app.getByRole("button", { name: "Add task" }).click();
  await expect(app.getByText("Survives a new release")).toBeVisible();
  await app.goto(new URL("/_konae/login", url!).href);
  await signInApp(app);
  await expect(app.getByText("Survives a new release")).toBeVisible();
  const attachment = await app.evaluate(async () => {
    const sdk = (window as unknown as { miniapp: { files: { upload(file: File): Promise<{ id: string }> } } }).miniapp;
    const stored = await sdk.files.upload(new File(['<script>document.body.dataset.executed="yes"</script>'], "untrusted.html", { type: "text/html" }));
    const response = await fetch(`/_konae/files/${stored.id}`);
    return { status: response.status, disposition: response.headers.get("content-disposition"), sniffing: response.headers.get("x-content-type-options") };
  });
  expect(attachment).toEqual({ status: 200, disposition: "attachment", sniffing: "nosniff" });
  expect(await publish(page)).toBe(url);
  await app.reload();
  await expect(app.getByText("Survives a new release")).toBeVisible();

  await showSection(page, "Data");
  await expect(page.getByRole("radio", { name: "Live app", exact: true })).toBeChecked();
  await page.getByRole("tablist", { name: "Database views" }).getByRole("tab", { name: "Backups" }).click();
  await page.getByRole("button", { name: "Create backup" }).click();
  await expect(page.getByRole("status")).toContainText("Backup created");
  await app.getByPlaceholder(/Add one small thing/).fill("Added after backup");
  await app.getByRole("button", { name: "Add task" }).click();
  await expect(app.getByText("Added after backup")).toBeVisible();
  await page.getByRole("listitem").filter({ hasText: "Manual backup" }).getByRole("button", { name: "Restore", exact: true }).click();
  await page.getByRole("button", { name: "Confirm restore" }).click();
  await expect(page.getByRole("status")).toContainText("Backup restored");
  await app.reload();
  await expect(app.getByText("Survives a new release")).toBeVisible();
  await expect(app.getByText("Added after backup")).toHaveCount(0);

  const downloadEvent = page.waitForEvent("download");
  await fromMore(page, "Export");
  await expect(page.getByRole("dialog")).toContainText("private rows and uploaded files");
  await page.getByRole("button", { name: "Download app folder" }).click();
  const download = await downloadEvent;
  expect(download.suggestedFilename()).toMatch(/\.tar$/);
  await download.saveAs(testInfo.outputPath("app-folder.tar"));
  await app.screenshot({ path: testInfo.outputPath("published-app.png"), fullPage: true });
});

test("the editor reloads sources published from an app folder", async ({ page, baseURL }, testInfo) => {
  const projectId = (await createProject(page, `Folder publish ${Date.now()}`)).split("/").pop()!;
  await publish(page);
  const token = await page.evaluate(async (projectId) => {
    const rpc = async (method: string, params: object) => (await (await fetch("/mcp", {
      method: "POST",
      headers: { "content-type": "application/json", accept: "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25" },
      body: JSON.stringify({ jsonrpc: "2.0", id: crypto.randomUUID(), method, params }) })).json()).result;
    await rpc("initialize", { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "e2e", version: "0" } });
    return (await rpc("tools/call", { name: "token_create", arguments: { scopes: ["read", "write", "publish"], projectIds: [projectId], ttlSeconds: 600 } })).structuredContent.result.token as string;
  }, projectId);
  const folder = new McpClient(new URL("/mcp", baseURL).href, { token });
  const saved = await folder.call<{ revision: number; transfer: Transfer }>("project_sources_read", { projectId });
  const project = JSON.parse(new TextDecoder().decode(await folder.download(saved.transfer)));
  project.files["actions.json"] = project.files["actions.json"].replace("LIMIT 100", "LIMIT 50");
  project.files["app.js"] = "window.folderRelease = true;";
  const artifact = { version: 1, entrypoint: "index.html", files: { "index.html": "<p>Published from a folder</p>" } };
  await publishProject(folder, {
    project,
    prepare: () => ({ sources: project, visibility: "public", artifact, observedSourcesRevision: saved.revision }), confirm: async () => true });

  const dialog = page.getByRole("dialog", { name: /^Deploy / });
  const app = await openFile(page, "app.js");
  await expect(app).toHaveValue("window.folderRelease = true;", { timeout: 15_000 });
  await page.getByRole("banner").getByRole("button", { name: "Deploy changes", exact: true }).click();
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText(/The editor holds other files/)).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("editor-after-folder-publish.png"), fullPage: true });
});

test("a direct reload compiles the selected TypeScript project before its first preview", async ({ page }, testInfo) => {
  const projectPath = await createProject(page, `Direct TypeScript load ${Date.now()}`, "tasks");
  await writeTypedPreview(page, "Compiled on direct reload");

  await page.goto(projectPath);
  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await expect(preview.getByRole("heading", { name: "Compiled on direct reload" })).toBeVisible();
  await page.screenshot({ path: testInfo.outputPath("direct-typescript-reload.png"), fullPage: true });
  await page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "Projects" }).click();
  const projectCard = page.locator(`a.project-card-link[href="${projectPath}"]`);
  await expect(projectCard).toBeVisible();
  await projectCard.click();
  await expect(preview.getByRole("heading", { name: "Compiled on direct reload" })).toBeVisible();
});

test("switching between cached TypeScript projects compiles each selected source", async ({ page }) => {
  const firstPath = await createProject(page, `Typed first ${Date.now()}`, "tasks");
  await writeTypedPreview(page, "First cached app");
  await page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "Projects" }).click();
  const secondPath = await createProjectFromList(page, `Typed second ${Date.now()}`, "tasks");
  await writeTypedPreview(page, "Second cached app");

  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  await page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "Projects" }).click();
  await page.locator(`a.project-card-link[href="${secondPath}"]`).click();
  await expect(preview.getByRole("heading", { name: "Second cached app" })).toBeVisible();
  await page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "Projects" }).click();
  await page.locator(`a.project-card-link[href="${firstPath}"]`).click();
  await expect(preview.getByRole("heading", { name: "First cached app" })).toBeVisible();
  await page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "Projects" }).click();
  await page.locator(`a.project-card-link[href="${secondPath}"]`).click();
  await expect(preview.getByRole("heading", { name: "Second cached app" })).toBeVisible();
  await (await openFile(page, "app.js")).fill('import "./missing-after-switch.js";');
  await waitForKernelSave(page);
  const projects = page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "Projects" });
  await projects.click();
  await page.locator(`a.project-card-link[href="${firstPath}"]`).click();
  await expect(preview.getByRole("heading", { name: "First cached app" })).toBeVisible();
  await projects.click();
  await page.locator(`a.project-card-link[href="${secondPath}"]`).click();
  const failure = page.getByRole("region", { name: "Preview build" });
  await expect(failure.getByText("Preview unavailable")).toBeVisible();
  await expect(page.locator('iframe[title="Mini-app preview"]')).toHaveCount(0);
  await failure.getByText("Build details").click();
  await expect(failure.getByText(/missing-after-switch.js/)).toBeVisible();
});

test("Try again compiles sources after a project load fails", async ({ page }) => {
  const projectPath = await createProject(page, `Retry TypeScript ${Date.now()}`, "tasks");
  const projectId = projectPath.slice("/app/".length);
  await writeTypedPreview(page, "Retry succeeded");
  let refuseReadsUntilError = true;
  const refusedRequestIds: string[] = [];
  await page.route("**/mcp", async (route) => {
    const body = route.request().postData() ?? "";
    const sourceRead = sourceReadRequest(body);
    if (refuseReadsUntilError && isFullSourceRead(body) && sourceRead?.projectId === projectId) {
      refusedRequestIds.push(sourceRead.requestId!);
      await route.abort();
      return;
    }
    await route.continue();
  });
  await page.reload();
  await expect(page.getByRole("heading", { name: "Could not open this project" })).toBeVisible();
  refuseReadsUntilError = false;
  expect(refusedRequestIds.length).toBeGreaterThan(0);
  await page.unroute("**/mcp");
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "Retry succeeded" })).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`${projectPath}#code$`));
});

test("a delayed Try again response cannot select a project after leaving it", async ({ page }) => {
  const projectPath = await createProject(page, `Abandoned retry ${Date.now()}`, "tasks");
  const projectId = projectPath.slice("/app/".length);
  await writeTypedPreview(page, "Retry after leaving");
  await page.addInitScript(() => {
    const state = window as typeof window & { __holdNextSourceRead?: boolean; __sourceReadHeld?: Promise<void>; __releaseSourceRead?: () => void };
    const isFullSourceRead = (body: string) => {
      try {
        const request = JSON.parse(body);
        const args = request.params?.name === "project_sources_read" ? request.params.arguments : undefined;
        return Boolean(args?.projectId && args.requestId && !args.cancelRequestId && args.metadataOnly !== true);
      } catch { return false; }
    };
    let signalHeld!: () => void;
    state.__sourceReadHeld = new Promise<void>((resolve) => { signalHeld = resolve; });
    let releaseHeld!: () => void;
    const original = window.fetch.bind(window);
    window.fetch = async (input, init) => {
      const body = typeof init?.body === "string" ? init.body : "";
      const response = await original(input, init);
      if (state.__holdNextSourceRead && isFullSourceRead(body)) {
        state.__holdNextSourceRead = false;
        signalHeld();
        await new Promise<void>((resolve) => { releaseHeld = resolve; });
      }
      return response;
    };
    state.__releaseSourceRead = () => releaseHeld?.();
  });
  let refuseReadsUntilError = true;
  const refusedRequestIds: string[] = [];
  await page.route("**/mcp", async (route) => {
    const body = route.request().postData() ?? "";
    const sourceRead = sourceReadRequest(body);
    if (refuseReadsUntilError && isFullSourceRead(body) && sourceRead?.projectId === projectId) {
      refusedRequestIds.push(sourceRead.requestId!);
      await route.abort();
      return;
    }
    await route.continue();
  });
  await page.reload();
  await expect(page.getByRole("heading", { name: "Could not open this project" })).toBeVisible();
  refuseReadsUntilError = false;
  expect(refusedRequestIds.length).toBeGreaterThan(0);
  await page.unroute("**/mcp");
  await page.evaluate(() => { (window as typeof window & { __holdNextSourceRead?: boolean }).__holdNextSourceRead = true; });
  await page.getByRole("button", { name: "Try again" }).click();
  await page.evaluate(async () => { await (window as typeof window & { __sourceReadHeld?: Promise<void> }).__sourceReadHeld; });
  await page.goBack();
  await page.goBack();
  await expect(page.getByRole("heading", { name: "Projects" })).toBeVisible();
  await page.evaluate(() => (window as typeof window & { __releaseSourceRead?: () => void }).__releaseSourceRead?.());
  await expect(page.getByRole("heading", { name: "Projects" })).toBeVisible();
  await page.locator(`a.project-card-link[href="${projectPath}"]`).click();
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "Retry after leaving" })).toBeVisible();
});

test("returning to Projects cancels allocated source reads before their responses arrive", async ({ page }) => {
  const projectPath = await createProject(page, `Reload transfer probe ${Date.now()}`, "tasks");
  const allocatedTransfers: string[] = [];
  let completedCancels = 0;
  const heldRequestIds: string[] = [];
  const canceledReads = new Set<string>();
  const cancelSeen = new Set<string>();
  let holdNext = false;
  let signalReady: () => void = () => {};
  let releaseResponse: () => void = () => {};
  await page.route("**/mcp", async (route) => {
    const body = route.request().postData() ?? "";
    if (body.includes('"cancelRequestId"')) {
      cancelSeen.add(String(body.match(/"cancelRequestId":"([^"]+)"/)?.[1]));
      const response = await route.fetch();
      const canceled = heldRequestIds.find((id) => body.includes(`"cancelRequestId":"${id}"`));
      if (canceled) canceledReads.add(canceled);
      completedCancels = canceledReads.size;
      await route.fulfill({ response }).catch(() => {});
      return;
    }
    if (holdNext && body.includes('"project_sources_read"') && !body.includes('"metadataOnly":true')) {
      const response = await route.fetch();
      const responseText = await response.text();
      const result = JSON.parse(responseText).result.structuredContent.result;
      const requestId = String(body.match(/"requestId":"([^"]+)"/)?.[1]);
      // In development StrictMode mounts the editor twice and its first read is canceled at once. Hold only the read the open editor still wants.
      if (!holdNext || cancelSeen.has(requestId) || !result.transfer) { await route.fulfill({ response }).catch(() => {}); return; }
      holdNext = false;
      heldRequestIds.push(requestId);
      expect(result.transfer.transferId).toBeTruthy();
      allocatedTransfers.push(result.transfer.transferId);
      signalReady();
      await new Promise<void>((resolve) => { releaseResponse = resolve; });
      await route.fulfill({ response }).catch(() => {});
      return;
    }
    await route.continue();
  });
  for (let attempt = 0; attempt < 9; attempt += 1) {
    const ready = new Promise<void>((resolve) => { signalReady = resolve; });
    holdNext = true;
    await page.goto("/");
    await page.locator(`a.project-card-link[href="${projectPath}"]`).click();
    await ready;
    if (attempt === 0) {
      await expect(page.getByRole("heading", { name: "Opening project" })).toBeVisible();
      await page.getByRole("button", { name: "Back to Projects" }).click();
    } else {
      await page.goto("/");
    }
    await expect(page.getByRole("heading", { name: "Projects" })).toBeVisible();
    await expect.poll(() => canceledReads.has(heldRequestIds[attempt])).toBe(true);
    releaseResponse();
  }
  await page.unroute("**/mcp");
  expect(allocatedTransfers).toHaveLength(9);
  expect(completedCancels).toBeGreaterThanOrEqual(9);
  await page.goto(projectPath);
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').getByRole("heading", { name: "Tiny Tasks" })).toBeVisible();
});

test("the editor reloads clean sources and keeps a dirty draft when another tab saves", async ({ page }, testInfo) => {
  const projectId = (await createProject(page, `Source conflict ${Date.now()}`, "tasks")).split("/").pop()!;
  await publish(page);
  const token = await page.evaluate(async (projectId) => {
    const rpc = async (method: string, params: object) => (await (await fetch("/mcp", {
      method: "POST",
      headers: { "content-type": "application/json", accept: "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25" },
      body: JSON.stringify({ jsonrpc: "2.0", id: crypto.randomUUID(), method, params }) })).json()).result;
    await rpc("initialize", { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "e2e", version: "0" } });
    return (await rpc("tools/call", { name: "token_create", arguments: { scopes: ["read", "write"], projectIds: [projectId], ttlSeconds: 600 } })).structuredContent.result.token as string;
  }, projectId);
  const outside = new McpClient(new URL("/mcp", page.url()).href, { token });
  const saved = await outside.call<{ revision: number; transfer: Transfer }>("project_sources_read", { projectId });
  const project = JSON.parse(new TextDecoder().decode(await outside.download(saved.transfer)));
  const app = await openFile(page, "app.js");
  await expect(app).toBeVisible();

  const saveOutside = async (filesToChange: Record<string, string>, revision: number) => {
    const files = { ...project.files, ...filesToChange };
    const upload = await outside.upload(new TextEncoder().encode(JSON.stringify({ ...project, files, updatedAt: Date.now() })), projectId);
    try { return await outside.call<{ revision: number }>("project_sources_save", { projectId, transferId: upload.transferId, expectedRevision: revision }); }
    finally { await outside.cancel(upload.transferId); }
  };

  const remoteFiles = (value: string) => ({
    "app.js": 'import { remoteLabel } from "./remote.ts"; document.body.dataset.remoteLabel = remoteLabel;',
    "remote.ts": `export const remoteLabel: string = "${value}";`,
  });
  const revision = (await saveOutside(remoteFiles("clean TypeScript reload"), saved.revision)).revision;
  await expect(app).toHaveValue(remoteFiles("clean TypeScript reload")["app.js"], { timeout: 15_000 });
  await expect(page.frameLocator('iframe[title="Mini-app preview"]').locator("body")).toHaveAttribute("data-remote-label", "clean TypeScript reload", { timeout: 15_000 });
  const holdNextInspection = () => {
    let releaseInspection!: () => void;
    let inspectionPending!: () => void;
    const release = new Promise<void>((resolve) => { releaseInspection = resolve; });
    const held = new Promise<void>((resolve) => { inspectionPending = resolve; });
    let waitForRead = true;
    let holdInspection = true;
    const route = page.route("**/mcp", async (requestRoute) => {
      const body = requestRoute.request().postData() ?? "";
      if (body.includes('"project_sources_read"')) {
        waitForRead = false;
        await requestRoute.continue();
        return;
      }
      if (!waitForRead && holdInspection && body.includes('"project_inspect"')) {
        holdInspection = false;
        const response = await requestRoute.fetch();
        inspectionPending();
        await release;
        await requestRoute.fulfill({ response });
        return;
      }
      await requestRoute.continue();
    });
    return { held, release: releaseInspection, route };
  };
  let automatic = holdNextInspection();
  const newer = saveOutside(remoteFiles("newer TypeScript source"), revision);
  await newer;
  await automatic.held;
  await app.fill("window.localDraft = 'keep this';");
  automatic.release();
  await expect(app).toHaveValue("window.localDraft = 'keep this';");
  await expect(page.getByText(/changed in another tab or through another tool/)).toBeVisible();
  await page.screenshot({ path: testInfo.outputPath("dirty-source-conflict.png"), fullPage: true });

  await page.unroute("**/mcp");
  const explicit = holdNextInspection();
  await page.getByRole("button", { name: "Load the saved version" }).click();
  await explicit.held;
  await app.fill("window.explicitDraft = 'keep this too';");
  explicit.release();
  await expect(app).toHaveValue("window.explicitDraft = 'keep this too';");
  await expect(page.getByText(/changed in another tab or through another tool/)).toBeVisible();
  await page.unroute("**/mcp");
  await page.getByRole("button", { name: "Load the saved version" }).click();
  await expect(app).toHaveValue(remoteFiles("newer TypeScript source")["app.js"]);
});

test("the editor keeps edits made while a release response is pending", async ({ page }) => {
  await createProject(page, `Publish draft ${Date.now()}`, "tasks");
  await publish(page);
  const editor = await openFile(page, "app.js");
  await editor.fill("window.releaseSource = true;");
  await waitForKernelSave(page);

  let releaseResponseReady!: () => void;
  let releaseResponse!: () => void;
  const responseReady = new Promise<void>((resolve) => { releaseResponseReady = resolve; });
  const held = new Promise<void>((resolve) => { releaseResponse = resolve; });
  let holdApply = true;
  let sourceSavesWhileHeld = 0;
  page.on("request", (request) => {
    const body = request.postData() ?? "";
    if (body.includes('"project_sources_save"')) sourceSavesWhileHeld++;
  });
  await page.route("**/mcp", async (route) => {
    const body = route.request().postData() ?? "";
    if (holdApply && body.includes('"release_apply"')) {
      holdApply = false;
      releaseResponseReady();
      await held;
      await route.continue();
      return;
    }
    await route.continue();
  });

  await page.getByRole("banner").getByRole("button", { name: "Deploy changes", exact: true }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Deploy changes", exact: true }).click();
  await responseReady;
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: /^Deploy / })).toBeVisible();
  await editor.fill("window.draftDuringPublish = true;", { force: true });
  await page.waitForTimeout(800);
  expect(sourceSavesWhileHeld).toBe(0);
  releaseResponse();
  await expect(editor).toHaveValue("window.draftDuringPublish = true;");
  await expect(page.locator("a.published-url")).toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page.unroute("**/mcp");
  await waitForKernelSave(page);
});

test("Back returns to the previous tab and section of the same app", async ({ page }) => {
  const projectPath = await createProject(page, `Back ${Date.now()}`, "tasks");
  const tabs = page.getByRole("tablist", { name: "Sections" });
  await tabs.getByRole("tab", { name: "Data", exact: true }).click();
  await tabs.getByRole("tab", { name: "Settings", exact: true }).click();
  await page.locator(".settings-nav").getByRole("button", { name: "Users", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`${projectPath}#settings/users$`));
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${projectPath}#settings/general$`));
  await page.goBack();
  await expect(tabs.getByRole("tab", { name: "Data", exact: true })).toHaveAttribute("aria-selected", "true");
  await page.goBack();
  await expect(tabs.getByRole("tab", { name: "Preview", exact: true })).toHaveAttribute("aria-selected", "true");
  await expect(page).toHaveURL(new RegExp(`${projectPath}$`));
});

test("a draft open in two tabs takes the other tab's change and refuses to save over it", async ({ page }) => {
  await createProject(page, `Two tabs ${Date.now()}`, "tasks");
  const other = await page.context().newPage();
  await other.goto(page.url());
  await expect(other.getByRole("tab", { name: "Files", exact: true })).toBeVisible({ timeout: 30_000 });
  const theirs = await openFile(other, "app.js");
  await theirs.fill("window.fromOther = 1;");
  await expect(other.getByText("Saving", { exact: true })).toHaveCount(0);
  await page.bringToFront();
  const mine = await openFile(page, "app.js");
  await expect(mine).toHaveValue("window.fromOther = 1;", { timeout: 15_000 });

  await page.route("**/mcp", (route) => (route.request().postData() ?? "").includes('"project_inspect"') ? route.abort() : route.continue());
  await theirs.fill("window.fromOther = 2;");
  await expect(other.getByText("Saving", { exact: true })).toHaveCount(0);
  await mine.fill("window.mine = 1;");
  await expect(page.getByText(/changed in another tab or through another tool/)).toBeVisible();
  await expect(page.getByRole("button", { name: "Retry save" })).toHaveCount(0);
  await page.unroute("**/mcp");
  await page.getByRole("button", { name: "Load the saved version" }).click();
  await expect(mine).toHaveValue("window.fromOther = 2;");
  await other.close();
});

test("an edit made without an answer from Konae is saved once it answers", async ({ page, context }) => {
  const id = (await createProject(page, `No answer ${Date.now()}`, "tasks")).split("/").at(-1)!;
  const editor = await openFile(page, "app.js");
  await context.setOffline(true);
  await editor.fill("window.kept = 1;");
  await expect(page.getByText("Not saved. No answer from Konae, trying again.")).toBeVisible();
  const asks = () => page.evaluate(() => { const leave = new Event("beforeunload", { cancelable: true }); window.dispatchEvent(leave); return leave.defaultPrevented; });
  expect(await asks()).toBe(true);
  await context.setOffline(false);
  await expect.poll(async () => (await readSavedSources(page, id)).files["app.js"], { timeout: 20_000 }).toBe("window.kept = 1;");
  await expect(page.getByText(/^Not saved/)).toHaveCount(0);
  expect(await asks()).toBe(false);
});

test("a double click creates one project, and a click outside keeps a description", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "New project" }).dblclick();
  const dialog = page.getByRole("dialog", { name: "New project" });
  const name = `Double ${Date.now()}`;
  await dialog.getByRole("textbox", { name: "Project name", exact: true }).fill(name);
  await dialog.getByRole("textbox", { name: "What should it do?", exact: true }).fill("A list for two.");
  await page.mouse.click(10, 300);
  await expect(dialog.getByRole("textbox", { name: "What should it do?", exact: true })).toHaveValue("A list for two.");
  await dialog.getByRole("button", { name: /^Create/ }).dblclick();
  await expect(page.getByRole("banner").locator(".project-crumb-current").getByText(name, { exact: true })).toBeVisible({ timeout: 30_000 });
});

test("the deploy dialog names actions the page calls once actions.json is gone, and creates it again", async ({ page }) => {
  await createProject(page, `Missing actions ${Date.now()}`, "tasks");
  await showSection(page, "Files");
  const explorer = await openExplorer(page);
  await explorer.getByRole("button", { name: /^actions\.json/ }).click();
  await page.getByRole("button", { name: "Delete selected path" }).click();
  await page.getByRole("button", { name: "Delete", exact: true }).click();
  await page.getByRole("banner").getByRole("button", { name: "Deploy", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: /^Deploy / });
  await expect(dialog.getByText(/The page calls .*, and actions\.json does not declare them\./)).toBeVisible();
  await dialog.getByRole("button", { name: "Open actions.json" }).click();
  await expect(page.getByRole("textbox", { name: /actions\.json/ })).toHaveValue('{"version":1,"actions":{}}');
});

test("another app opens without the first one's conflict, and Back returns to its Settings section", async ({ page }) => {
  const second = `Second ${Date.now()}`;
  await createProject(page, second, "tasks");
  const first = `First ${Date.now()}`;
  const firstPath = await createProject(page, first, "tasks");
  const mine = await openFile(page, "app.js");
  const id = firstPath.split("/").at(-1)!;
  const saved = await readSavedSources(page, id);
  await page.route("**/mcp", (route) => (route.request().postData() ?? "").includes('"project_inspect"') ? route.abort() : route.continue());
  await saveFixtureSources(page, id, saved.revision, { ...saved, files: { ...saved.files, "app.js": "window.theirs = 1;" } });
  await mine.fill("window.mine = 1;");
  const conflict = page.getByText(/changed in another tab or through another tool/);
  await expect(conflict).toBeVisible();
  await page.unroute("**/mcp");
  await openSettings(page, "Users");
  await expect(page).toHaveURL(new RegExp(`${firstPath}#settings/users$`));

  await page.getByRole("banner").locator(".project-crumb-current").click();
  await page.getByRole("menuitem", { name: new RegExp(second) }).click();
  await expect(page.getByRole("banner").locator(".project-crumb-current").getByText(second, { exact: true })).toBeVisible();
  await expect(conflict).toHaveCount(0);
  await expect(page.getByRole("banner").getByText("Not saved")).toHaveCount(0);
  await page.goBack();
  await expect(page.getByRole("banner").locator(".project-crumb-current").getByText(first, { exact: true })).toBeVisible();
  await expect(page.getByRole("region", { name: "Settings", exact: true }).getByRole("heading", { level: 2, name: "Users", exact: true })).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`${firstPath}#settings/users$`));
  await expect(conflict).toBeVisible();
});

test("the source poll sends an expired owner session back to sign-in", async ({ page }) => {
  const projectPath = await createProject(page, `Expired owner ${Date.now()}`, "tasks");
  await publish(page);
  await logoutOwner(page);
  await expect(page).toHaveURL(/\/_konae\/owner\/login\?returnTo=/);
  const signIn = new URL(page.url());
  expect(signIn.searchParams.get("returnTo")).toBe(projectPath);
  await expect(page.getByRole("heading", { name: "Owner sign-in" })).toBeVisible();
});

test("public notes authenticate users and isolate private rows", async ({ page, context }, testInfo) => {
  await createProject(page, `Personal notes ${Date.now()}`, "notes");
  const preview = page.frameLocator('iframe[title="Mini-app preview"]');
  const composer = preview.getByPlaceholder("Keep a thought…");
  await expect(async () => {
    if (!(await composer.isVisible())) await preview.getByRole("button", { name: "Sign in", exact: true }).click({ timeout: 2_000 });
    await expect(composer).toBeVisible({ timeout: 2_000 });
  }).toPass({ timeout: 20_000 });
  await preview.getByPlaceholder("Keep a thought…").fill("Alice preview note");
  await preview.getByRole("button", { name: "Save", exact: true }).click();
  await expect(preview.getByText("Alice preview note")).toBeVisible();
  await openSettings(page, "Rules");
  await expect(page.getByText("A signed-in person can run it. The list stops at 100 rows.")).toBeVisible();
  await showSection(page, "Preview");
  await page.getByLabel("Test as").selectOption("bob");
  await expect(preview.getByText("No notes yet. Start with one thought.")).toBeVisible();
  await expect(preview.getByText("Alice preview note")).toHaveCount(0);
  await page.getByLabel("Test as").selectOption("alice");
  await expect(preview.getByText("Alice preview note")).toBeVisible();
  const url = await publish(page, { signup: "open" });
  const app = await context.newPage();
  await app.goto(url);
  await expect(app.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await app.getByRole("button", { name: "Sign in", exact: true }).click();
  await app.getByLabel("Email").fill("alice@example.test");
  await app.getByLabel("Password").fill("Local-test-password-943");
  await app.getByRole("button", { name: "Create account", exact: true }).click();
  await expect(app.getByPlaceholder("Keep a thought…")).toBeVisible();
  await app.getByPlaceholder("Keep a thought…").fill("Alice published note");
  await app.getByRole("button", { name: "Save", exact: true }).click();
  await expect(app.getByText("Alice published note")).toBeVisible();
  await app.getByRole("button", { name: "Sign out", exact: true }).click();
  await app.getByRole("button", { name: "Sign in", exact: true }).click();
  await app.getByLabel("Email").fill("bob@example.test");
  await app.getByLabel("Password").fill("Local-test-password-943");
  await app.getByRole("button", { name: "Create account", exact: true }).click();
  await expect(app.getByText("No notes yet. Start with one thought.")).toBeVisible();
  await expect(app.getByText("Alice published note")).toHaveCount(0);
  await app.getByRole("button", { name: "Sign out", exact: true }).click();
  await app.getByRole("button", { name: "Sign in", exact: true }).click();
  await app.getByLabel("Email").fill("alice@example.test");
  await app.getByLabel("Password").fill("Local-test-password-943");
  await app.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(app.getByText("Alice published note")).toBeVisible();
  await app.reload();
  await expect(app.getByText("Alice published note")).toBeVisible();
  await app.screenshot({ path: testInfo.outputPath("authenticated-notes.png"), fullPage: true });
  const downloadEvent = page.waitForEvent("download");
  await fromMore(page, "Export");
  await expect(page.getByRole("dialog")).toContainText("private rows and uploaded files");
  await page.getByRole("button", { name: "Download app folder" }).click();
  const download = await downloadEvent;
  await download.saveAs(testInfo.outputPath("notes-app-folder.tar"));
});

async function invitationLink(to: string) {
  const mailbox = path.join(process.env.KONAE_E2E_DATA_DIR!, "mailbox.jsonl");
  let link: string | undefined;
  await expect(async () => {
    const lines = (await readFile(mailbox, "utf8").catch(() => "")).trim().split("\n").filter(Boolean);
    link = lines.map((line) => JSON.parse(line)).find((message) => message.purpose === "invitation" && message.to === to)?.link;
    expect(link).toBeTruthy();
  }).toPass({ timeout: 15_000 });
  return link!;
}

test("a private Invitation only app admits the person the owner invites from Settings", async ({ page, context }, testInfo) => {
  const name = `Invited notes ${Date.now()}`;
  await createProject(page, name, "notes");
  await page.getByRole("button", { name: "Deploy", exact: true }).click();
  await page.getByRole("radiogroup", { name: "Deployment visibility" }).getByText("Private", { exact: true }).click();
  await expect(page.getByRole("radio", { name: /^Private/ })).toBeChecked();
  const signup = page.getByLabel("Who can create an app account");
  await expect(signup).toHaveValue("invitation");
  await expect(page.getByText("Only people you invite by email can create an app account", { exact: false })).toBeVisible();
  await page.getByRole("button", { name: "Deploy private", exact: true }).click();
  const link = page.locator("a.published-url");
  await expect(link).toBeVisible({ timeout: 30_000 });
  const url = (await link.getAttribute("href"))!;
  await expect(page.getByText("New app accounts: Invitation only.")).toBeVisible();
  await page.getByRole("button", { name: "Invite people", exact: true }).click();
  const app = await context.newPage();
  await app.goto(url);
  await expect(app.getByRole("heading", { name: "Sign in", exact: true })).toBeVisible();
  await expect(app.getByRole("button", { name: "Create account" })).toHaveCount(0);

  const users = page.getByRole("region", { name: "App users" });
  const invitee = `guest-${crypto.randomUUID()}@example.test`;
  await users.getByLabel("Email addresses").fill(invitee);
  await users.getByRole("button", { name: "Send invitation", exact: true }).click();
  await expect(users.getByRole("list", { name: "Invitation results" })).toContainText("Send this link to the person yourself");
  const invitations = users.getByRole("group", { name: "Invitations" });
  const row = invitations.getByRole("row").filter({ hasText: invitee });
  await expect(row).toContainText("Pending");
  await expect(row).toContainText("In the mailbox file");
  await expect(row).toContainText(/Expires /);
  await expect(users.getByRole("group", { name: "App accounts" }).getByRole("row").filter({ hasText: invitee })).toContainText("Pending");

  await app.goto(await invitationLink(invitee));
  await expect(app.getByRole("heading", { name: `Join ${name}` })).toBeVisible();
  await app.getByLabel("Choose a password").fill("Invited-password-2026");
  await app.getByRole("button", { name: "Accept and enter" }).click();
  await expect(app.getByPlaceholder("Keep a thought…")).toBeVisible();
  await app.getByRole("button", { name: "Sign out", exact: true }).click();
  await app.goto(new URL("/_konae/login", url).href);
  await app.getByLabel("Email").fill(invitee);
  await app.getByLabel("Password").fill("Invited-password-2026");
  await app.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(app.getByPlaceholder("Keep a thought…")).toBeVisible();

  await invitations.getByRole("button", { name: "Refresh invitations" }).click();
  await expect(row).toContainText("Accepted");
  await expect(row.getByRole("button", { name: /Resend/ })).toHaveCount(0);
  await expect(users.getByRole("group", { name: "App accounts" }).getByRole("row").filter({ hasText: invitee })).toContainText("Active");

  await page.setViewportSize({ width: 1280, height: 2000 });
  await page.evaluate(() => window.scrollTo(0, 0));
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme });
    await page.screenshot({ path: testInfo.outputPath(`users-${scheme}.png`), animations: "disabled" });
  }

  await page.emulateMedia({ colorScheme: "light" });
  await openSettings(page, "Connections");
  const integrations = page.getByRole("region", { name: "Integrations" });
  await integrations.getByLabel("Secret name").fill("orders_webhook");
  await integrations.getByLabel("Secret value").fill("a-long-enough-secret-2026");
  await integrations.getByRole("button", { name: "Save secret" }).click();
  await expect(integrations.getByRole("list", { name: "Secrets" })).toContainText("orders_webhook");
  await expect(integrations).not.toContainText("a-long-enough-secret-2026");
  await expect(integrations.getByLabel("Secret value")).toHaveValue("");
  await expect(integrations.getByLabel("Secret name")).toHaveValue("");
  const features = await openSettings(page, "Features");
  await features.getByRole("switch", { name: "File storage", exact: true }).click();
  await expect(features.getByRole("switch", { name: "File storage", exact: true })).toHaveAttribute("aria-checked", "true");
  await openSettings(page, "Connections");
  await integrations.getByLabel("Key name").fill("Nightly backup");
  await integrations.getByLabel("Private files").check();
  await integrations.getByRole("button", { name: "Create API key" }).click();
  const reveal = page.getByRole("dialog", { name: "Copy this API key now" });
  await expect(reveal.locator("code").first()).toHaveText(/^lbk_/);
  await expect(reveal).toContainText(`${url.replace(/\/$/, "")}/_konae/files/`);
  await reveal.getByRole("button", { name: "I copied the key" }).click();
  await expect(integrations.getByRole("list", { name: "Live API keys" })).toContainText("Nightly backup");
  await expect(integrations.getByRole("list", { name: "Live API keys" })).toContainText("Bearer $KONAE_API_KEY");
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme });
    await page.screenshot({ path: testInfo.outputPath(`integrations-${scheme}.png`), animations: "disabled" });
  }
});

test("a person who writes code adds a page, a public file and a signed route, and the editor says what refused the publish", async ({ page }) => {
  await createProject(page, `Pages and routes ${Date.now()}`);
  const explorer = await openExplorer(page);
  for (const [file, contents] of [
    ["pages/about.html", '<main id=app><h1>About us</h1><img src="/logo.svg" alt="Logo"></main>'],
    ["public/logo.svg", '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>'],
    ["404.html", "<main id=app><h1>Nothing at this address</h1></main>"],
  ] as const) {
    await explorer.getByRole("button", { name: "New file" }).click();
    await page.getByLabel("File path").fill(file);
    await page.getByRole("button", { name: "Create", exact: true }).click();
    await page.getByLabel(`${file} code editor`).fill(contents);
  }

  const actions = await openFile(page, "actions.json");
  const program = JSON.parse(await actions.inputValue());
  program.actions["tasks.toggle"].guard = "That task is gone.";
  program.actions["orders.receive"] = {
    kind: "mutation", access: "anonymous", statement: "INSERT INTO tasks (title, done, created_at) VALUES (?1, 0, ?2)",
    bindings: [{ source: "input", key: "title", type: "string", maxLength: 200 }, { source: "kernel", field: "now" }],
    http: { method: "POST", path: "/hooks/orders", signature: { header: "X-Signature", secret: "orders_webhook" } } };
  await actions.fill(JSON.stringify(program, null, 2));
  await page.getByText("What each action does", { exact: true }).click();
  await expect(page.getByText("Receive. Only its route, POST /hooks/orders, runs it, for a signed request or an API key.")).toBeVisible();
  await expect(page.getByText('Mark a row done. Anyone can run it. When no row changes it refuses with "That task is gone".')).toBeVisible();
  await waitForKernelSave(page);

  await page.getByRole("button", { name: "Deploy", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: /^Deploy / });
  await expect(dialog).toContainText("Action orders.receive signs with the secret orders_webhook, which is not set for this project.");
  await expect(dialog.getByRole("button", { name: "Deploy public", exact: true })).toBeDisabled();
  await dialog.getByRole("button", { name: "Open Connections" }).click();
  await expect(page.getByText("orders.receive uses it. Publishing is refused until it is set.")).toBeVisible();
  await page.getByRole("button", { name: "Set", exact: true }).click();
  await page.getByLabel("Secret value").fill("whsec-0123456789abcdef");
  await page.getByRole("button", { name: "Save secret" }).click();
  await expect(page.getByText(/^orders\.receive uses it\. Updated /)).toBeVisible();

  const url = await publish(page);
  const about = await page.request.get(`${url}/about`);
  expect(about.status()).toBe(200);
  expect(await about.text()).toContain("About us");
  const logo = await page.request.get(`${url}/logo.svg`);
  expect(logo.headers()["content-type"]).toContain("image/svg+xml");
  const missing = await page.request.get(`${url}/tasks/3`);
  expect(missing.status()).toBe(404);
  expect(await missing.text()).toContain("Nothing at this address");
});

test("usage counts signed-in accounts as people, never a visitor, and shows what each app stores", async ({ page, browser }, testInfo) => {
  const name = `Usage people ${Date.now()}`;
  await createProject(page, name);
  const url = await publish(page, { signup: "open" });
  const addTask = async (app: Page, text: string) => {
    await app.getByPlaceholder(/Add one small thing/).fill(text);
    await app.getByRole("button", { name: "Add task" }).click();
    await expect(app.getByText(text)).toBeVisible();
  };
  const anonymous = await browser.newContext();
  const visitor = await anonymous.newPage();
  await visitor.goto(url);
  await addTask(visitor, "From a visitor");
  await anonymous.close();
  for (const tasks of [3, 1]) {
    const context = await browser.newContext();
    const person = await context.newPage();
    await person.goto(new URL("/_konae/login", url).href);
    await signInApp(person);
    for (let index = 0; index < tasks; index += 1) await addTask(person, `Task ${tasks}-${index}`);
    await context.close();
  }

  await page.goto("/usage");
  await expect(page.getByRole("heading", { name: "All apps" })).toBeVisible();
  const row = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: new RegExp(name) }) });
  await expect(row.locator('td[data-label="Active accounts"]')).toHaveText("2");
  await expect(row.locator('td[data-label="Storage"]')).toHaveText(/KiB|MiB/);
  await page.getByRole("region", { name: "All apps" }).screenshot({ path: testInfo.outputPath("usage-overview-light.png") });

  await row.getByRole("link", { name: `View usage for ${name}` }).click();
  const people = page.getByRole("region", { name: "People" });
  await expect(people.locator(".ui-stats")).toContainText("Active accounts2");
  const ranked = people.getByRole("figure").filter({ hasText: "Actions by account" });
  await expect(ranked.locator("tbody tr")).toHaveCount(2);
  const counts = (await ranked.locator("tbody .ui-barlist-value").allTextContents()).map(Number);
  expect(counts[0]).toBeGreaterThan(counts[1]);
  await expect(people.locator(".ui-stats")).toContainText(`Actions${counts[0] + counts[1]}`);
  await expect(ranked.getByText(/@example\.test/).first()).toBeVisible();
  await people.getByRole("radio", { name: "App opens" }).click();
  await expect(people.getByRole("figure").filter({ hasText: "App opens by account" })).toBeVisible();
  const storage = page.getByRole("region", { name: "Storage" });
  await expect(storage.getByRole("rowheader", { name: /^Database/ })).toBeVisible();
  await expect(storage.getByRole("rowheader", { name: /^Published pages/ })).toBeVisible();
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme });
    await people.screenshot({ path: testInfo.outputPath(`usage-people-${scheme}.png`), animations: "disabled" });
    await storage.screenshot({ path: testInfo.outputPath(`usage-storage-${scheme}.png`), animations: "disabled" });
  }
});

test("candidate tests catch handled save failures, run current files and discard their rows", async ({page}) => {
  await page.goto("/");
  const result = await page.evaluate(async () => {
    const testModule = "/src/agent/preview-test.ts";
    const hostModule = "/src/runtime/host.ts";
    const starterModule = "/src/lib/starter.ts";
    const [{runPreviewTest}, {MiniAppRuntimeHost}, {cloneStarter}] = await Promise.all([import(testModule), import(hostModule), import(starterModule)]);
    const project = cloneStarter();
    project.id = `candidate-test-${crypto.randomUUID()}`;
    project.files = {
      "index.html": '<form id="form"><input id="name"><input id="email"><button id="save">Guardar</button></form><p id="status"></p>',
      "styles.css": "body{margin:0}*{box-sizing:border-box}",
      "app.js": `document.querySelector('#form').addEventListener('submit',async e=>{e.preventDefault();try{await miniapp.actions.call('clients.create',{name:document.querySelector('#name').value,email:document.querySelector('#email').value||null});document.querySelector('#status').textContent='Guardado';}catch(error){document.querySelector('#status').textContent=error.message;}});`,
      "schema.sql": "CREATE TABLE IF NOT EXISTS clients(id INTEGER PRIMARY KEY,owner_id TEXT,name TEXT,email TEXT NOT NULL);",
      "actions.json": JSON.stringify({version:1,actions:{
        "clients.create": {kind:"mutation",access:"authenticated",statement:"INSERT INTO clients(owner_id,name,email) VALUES(?1,?2,COALESCE(?3,''))",bindings:[{source:"actor",field:"id"},{source:"input",key:"name",type:"string"},{source:"input",key:"email",type:"string"}]},
        "clients.list": {kind:"query",access:"authenticated",statement:"SELECT id,name,email FROM clients WHERE owner_id=?1 LIMIT 10",bindings:[{source:"actor",field:"id"}]},
      }}) };
    const host = new MiniAppRuntimeHost(project.id,project.files["schema.sql"],project.files["actions.json"]);
    const test = {actor:"alice",width:320,steps:[{op:"fill",selector:"#name",value:"Solo nombre"},{op:"fill",selector:"#email",value:""},{op:"click",selector:"#save"},{op:"text",selector:"#status",contains:"Guardado"},{op:"action",name:"clients.list"}]};
    try {
      const broken = await runPreviewTest(project,host,test);
      const actions = JSON.parse(project.files["actions.json"]);
      actions.actions["clients.create"].bindings[2].nullable = true;
      project.files["actions.json"] = JSON.stringify(actions);
      const fixed = await runPreviewTest(project,host,test);
      const scripted: typeof project = { ...project, files: {
        ...project.files,
        "index.html": '<!doctype html>' + project.files["index.html"] + '<script src="./start.js"></script>',
        "start.js": project.files["app.js"].replace("document.querySelector", "if (!window.miniapp) throw Error('SDK unavailable'); document.querySelector"),
      } };
      delete scripted.files["app.js"];
      const explicitEntry = await runPreviewTest(scripted,host,test);
      const startup = await runPreviewTest({...project,files:{...project.files,"app.js":'throw new Error("candidate startup failure")'}},host,{steps:[]});
      const guest = await runPreviewTest(project,host,{actor:"guest",steps:[{op:"action",name:"clients.list",expectedError:"authentication-required"}]});
      host.setPreviewActor("alice");
      const unchanged = await host.handle("actions.invoke",{name:"clients.list"});
      return {broken,fixed,explicitEntry,startup,guest,unchanged,appliedErrors:host.previewErrors(),frames:document.querySelectorAll('iframe[aria-hidden="true"]').length};
    } finally { await host.dispose(true); }
  });
  expect(result.broken.ok).toBe(false);
  expect(result.broken.actions[0].error).toContain("email");
  expect(result.fixed.ok).toBe(true);
  expect(result.explicitEntry.ok, JSON.stringify(result.explicitEntry)).toBe(true);
  expect(result.fixed.steps.at(-1).result).toEqual([{id:1,name:"Solo nombre",email:""}]);
  expect(result.fixed.revision).not.toBe(result.broken.revision);
  expect(result.startup.errors[0].message).toContain("candidate startup failure");
  expect(result.startup.ok).toBe(false);
  expect(result.guest.ok).toBe(true);
  expect(result.unchanged).toEqual([]);
  expect(result.appliedErrors).toEqual([]);
  expect(result.frames).toBe(0);
});

test("the search settings save selected columns in the app sources", async ({ page }) => {
  const projectPath = await createProject(page, "Search settings", "notes");
  const projectId = projectPath.split("/").pop()!;
  let settings = await openSettings(page, "Features");
  await settings.getByRole("button", { name: "Choose searchable columns" }).click();
  await settings.getByRole("checkbox", { name: "title", exact: true }).check();
  await settings.getByRole("button", { name: "Save search indexes" }).click();
  await expect.poll(async () => (await readSavedSources(page, projectId)).files["search.json"]).toBeDefined();
  const saved = await readSavedSources(page, projectId);
  expect(JSON.parse(saved.files["search.json"])).toEqual({ version: 1, indexes: { notes: { table: "notes", key: "id", columns: ["title"] } } });
  await page.reload();
  await publish(page);
  settings = await openSettings(page, "Features");
  await expect(settings.getByRole("switch", { name: "Search app data", exact: true })).toBeChecked();
});
