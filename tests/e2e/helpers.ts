import { expect, type Page } from "playwright/test";
import { McpClient, type Transfer } from "../../src/mcp/client.ts";

export const templates = { tasks: "Shared list", notes: "Private notes" } as const;

export async function signupOwner(page: Page, client: string, email: string, password = "Owner-test-password-2026") {
  const response = await page.request.post("/_konae/owner/signup", {
    headers: { "x-forwarded-for": client }, data: { email, password, setupKey: "local-development-key" },
  });
  return { ok: response.ok(), status: response.status() };
}

export async function logoutOwner(page: Page) {
  await page.request.post("/_konae/owner/logout");
  await page.context().clearCookies();
}

export function sourceReadRequest(body: string): { projectId?: string; requestId?: string; cancelRequestId?: string; metadataOnly?: boolean } | undefined {
  try {
    const request = JSON.parse(body);
    return request.params?.name === "project_sources_read" ? request.params.arguments : undefined;
  } catch { return undefined; }
}

export function isFullSourceRead(body: string): boolean {
  const args = sourceReadRequest(body);
  return Boolean(args?.projectId && args.requestId && !args.cancelRequestId && args.metadataOnly !== true);
}

export async function signInApp(page: Page) {
  await expect(page.getByRole("heading", { name: "Sign in", exact: true })).toBeVisible();
  await page.getByLabel("Email").fill(`app-${crypto.randomUUID()}@example.test`);
  await page.getByLabel("Password").fill("App-test-password-2026");
  await page.getByRole("button", { name: "Create account", exact: true }).click();
}

export async function createProjectFromList(page: Page, name: string, template: keyof typeof templates = "tasks") {
  await page.getByRole("button", { name: "New project" }).click();
  await page.getByRole("textbox", { name: "Project name", exact: true }).fill(name);
  await page.getByText("Start from a template instead", { exact: true }).click();
  await page.getByRole("radio", { name: new RegExp(`^${templates[template]}`) }).check();
  const saved = page.waitForResponse((response) => {
    const body = response.request().postData() ?? "";
    return new URL(response.url()).pathname === "/mcp" && response.ok()
      && (body.includes('"project_sources_save"') || (body.includes('"project_create"') && body.includes('"sourcesTransferId"')));
  });
  await page.getByRole("button", { name: /^Create/ }).click();
  await expect(page).toHaveURL(/\/app\/[^/]+$/);
  await expect(page.getByRole("banner").locator(".project-crumb-current").getByText(name, { exact: true })).toBeVisible();
  await saved;
  await expect(page.getByRole("banner").getByText("Saving")).toHaveCount(0);
  await expect(page.getByRole("banner").getByText("Not saved")).toHaveCount(0);
  return new URL(page.url()).pathname;
}

export async function createProject(page: Page, name: string, template: keyof typeof templates = "tasks") {
  await page.goto("/");
  return createProjectFromList(page, name, template);
}

export async function mcpClientFor(page: Page) {
  const cookie = (await page.context().cookies()).map(({ name, value }) => `${name}=${value}`).join("; ");
  return new McpClient(new URL("/mcp", page.url()).href, {
    fetch: (input, init) => fetch(input, { ...init, headers: { ...Object.fromEntries(new Headers(init?.headers)), cookie } }),
  });
}

export async function seedRetainedBinary(page: Page, projectId: string) {
  const client = await mcpClientFor(page);
  const inspected = await client.call<{ sourcesRevision: number }>("project_inspect", { projectId });
  const saved = await client.call<{ revision: number; transfer: Transfer }>("project_sources_read", { projectId });
  const source = JSON.parse(new TextDecoder().decode(await client.download(saved.transfer))) as { files: Record<string, string>; encodings?: Record<string, "base64"> };
  const asset = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/pWQAAAAASUVORK5CYII=";
  source.files["public/retained.png"] = asset;
  source.files["public/applied.png"] = "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+AAAAEklEQVR4nGO4I6fxHxkzkC4AAIMIIhELyVVQAAAAAElFTkSuQmCC";
  source.files["public/candidate.png"] = "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+AAAAEklEQVR4nGMQCbjzHxkzkC4AAKv4I/ELTj/5AAAAAElFTkSuQmCC";
  source.files["public/theme.css"] = '.asset-stylesheet-probe { color: rgb(16, 32, 48); background-image: url("./applied.png?from=theme#background"); }';
  source.files["public/print.css"] = '.media-print-probe { color: rgb(16, 32, 48); }';
  source.files["public/disabled.css"] = '.media-disabled-probe { background-color: rgb(16, 32, 48); }';
  source.files["index.html"] += '<link rel="stylesheet" href="/theme.css"><link rel="stylesheet" href="/print.css" media="print"><link rel="stylesheet" href="/disabled.css" media="screen" disabled><p id="stylesheet-probe" class="asset-stylesheet-probe">Stylesheet proof</p><p id="media-default-probe">Default screen style</p><p class="media-print-probe">Print only</p><p class="media-disabled-probe">Initially disabled</p><img id="asset-image" alt="Applied public asset" width="48" height="48" src="/applied.png?version=applied#preview">';
  source.encodings = { ...source.encodings, "public/retained.png": "base64", "public/applied.png": "base64", "public/candidate.png": "base64" };
  const transfer = await client.upload(new TextEncoder().encode(JSON.stringify(source)), projectId);
  await client.call("project_sources_save", { projectId, transferId: transfer.transferId, expectedRevision: inspected.sourcesRevision });
  return asset;
}

export async function readSavedSources(page: Page, projectId: string) {
  const client = await mcpClientFor(page);
  const saved = await client.call<{ revision: number; transfer: Transfer }>("project_sources_read", { projectId });
  const document = JSON.parse(new TextDecoder().decode(await client.download(saved.transfer))) as { files: Record<string, string>; encodings?: Record<string, "base64"> };
  return { ...document, revision: saved.revision };
}

export async function saveFixtureSources(page: Page, projectId: string, revision: number, source: { files: Record<string, string>; encodings?: Record<string, "base64"> }) {
  const client = await mcpClientFor(page);
  const transfer = await client.upload(new TextEncoder().encode(JSON.stringify(source)), projectId);
  await client.call("project_sources_save", { projectId, transferId: transfer.transferId, expectedRevision: revision });
}

export async function waitForKernelSave(page: Page) {
  await page.waitForTimeout(1_000);
  await expect(page.getByRole("banner").getByText("Saving")).toHaveCount(0, { timeout: 30_000 });
  await expect(page.getByRole("banner").getByText("Not saved")).toHaveCount(0);
}

export async function showSection(page: Page, name: "Preview" | "Describe" | "Settings" | "Files" | "Data" | "Uploads") {
  const navigation = page.getByRole("navigation", { name: "Workspace sections" });
  await expect(navigation).toBeVisible({ timeout: 30_000 });
  const tab = navigation.getByRole("tab", { name, exact: true });
  if (await tab.isVisible()) {
    await tab.click();
    await expect(tab).toHaveAttribute("aria-selected", "true");
    return;
  }
  if (name === "Describe") {
    const open = page.getByRole("button", { name: "Open Describe", exact: true });
    if (await open.isVisible()) await open.click();
    return;
  }
  throw new Error(`The ${name} section is not available.`);
}

export function providerEvent(type: string, data: unknown) {
  return `event: ${type}\ndata: ${JSON.stringify(data)}\n\n`;
}

export function providerReply(tool?: { name: string; input: Record<string, unknown> }, text = "The checked change is ready.") {
  const contentBlock = tool
    ? { type: "tool_use", id: `toolu_${crypto.randomUUID()}`, name: tool.name, input: {} }
    : { type: "text", text: "" };
  return [
    providerEvent("message_start", { type: "message_start", message: { id: `msg_${crypto.randomUUID()}`, type: "message", role: "assistant", model: "claude-3-5-sonnet-latest", content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 1, output_tokens: 1 } } }),
    providerEvent("content_block_start", { type: "content_block_start", index: 0, content_block: contentBlock }),
    providerEvent("content_block_delta", tool
      ? { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify(tool.input) } }
      : { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } }),
    providerEvent("content_block_stop", { type: "content_block_stop", index: 0 }),
    providerEvent("message_delta", { type: "message_delta", delta: { stop_reason: tool ? "tool_use" : "end_turn", stop_sequence: null }, usage: { output_tokens: 1 } }),
    providerEvent("message_stop", { type: "message_stop" }),
  ].join("");
}

export async function connectProposalFixture(page: Page, fixtureKey = "fixture-key-unused") {
  await showSection(page, "Describe");
  await page.getByRole("button", { name: /Connect a model/ }).click();
  const dialog = page.getByRole("dialog", { name: "Connect a model" });
  await dialog.getByLabel("Anthropic API key").fill(fixtureKey);
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  await expect(dialog).toHaveCount(0);
}

export async function askFixture(page: Page, prompt: string) {
  await page.getByRole("textbox", { name: "Message to agent" }).fill(prompt);
  await page.getByRole("button", { name: "Send", exact: true }).click();
}

export async function fromMore(page: Page, item: "Export" | "Settings" | "Start over from the example…") {
  await page.getByRole("banner").getByRole("button", { name: "More" }).click();
  await page.getByRole("menuitem", { name: item, exact: true }).click();
}

type SettingsPlace = "General" | "Rules" | "Sign-in" | "Users" | "Addresses" | "Features" | "Connections" | "Move the app";

export async function openSettings(page: Page, place: SettingsPlace) {
  await fromMore(page, "Settings");
  const settings = page.getByRole("region", { name: "Settings", exact: true });
  await expect(settings).toBeVisible();
  const entry = settings.getByRole("navigation", { name: "Settings sections" }).getByRole("button", { name: place });
  if (await entry.isVisible()) await entry.click();
  else await settings.getByRole("combobox", { name: "Settings section", exact: true }).selectOption({ label: place });
  await expect(settings.getByRole("heading", { level: 2, name: place, exact: true })).toBeVisible();
  return settings.locator(".settings-body:not([hidden])");
}

export async function openExplorer(page: Page) {
  await showSection(page, "Files");
  const explorer = page.getByRole("navigation", { name: "Project files" });
  if (!(await explorer.isVisible())) await page.getByRole("button", { name: "File list", exact: true }).click();
  await expect(explorer).toBeVisible();
  return explorer;
}

export async function openFile(page: Page, filePath: string) {
  await showSection(page, "Files");
  const picker = page.getByLabel("Open file");
  if (await picker.isVisible()) {
    await picker.selectOption(filePath);
  } else {
    const explorer = page.getByRole("navigation", { name: "Project files" });
    if (!(await explorer.isVisible())) await page.getByRole("button", { name: "File list", exact: true }).click();
    await explorer.getByRole("button", { name: filePath, exact: true }).click();
  }
  return page.getByLabel(`${filePath} code editor`);
}

export async function writeTypedPreview(page: Page, message: string) {
  const explorer = await openExplorer(page);
  await explorer.getByRole("button", { name: "New file" }).click();
  await page.getByLabel("File path").fill("src/greeting.ts");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await page.getByLabel("src/greeting.ts code editor").fill(`export const greeting: string = ${JSON.stringify(message)};`);
  await explorer.getByRole("button", { name: "app.js" }).click();
  await page.getByLabel("app.js code editor").fill('import { greeting } from "./src/greeting.ts"; document.body.innerHTML = `<h1>${greeting}</h1>`;');
  await waitForKernelSave(page);
}

export async function publish(page: Page, options: { signup?: "open" } = {}) {
  await page.getByRole("banner").getByRole("button", { name: /^Deploy( changes)?$/ }).click();
  const visibility = page.getByRole("radiogroup", { name: "Deployment visibility" });
  if (await visibility.count()) await visibility.getByText("Public", { exact: true }).click();
  if (options.signup) await page.getByRole("dialog").getByLabel("Who can create an app account").selectOption(options.signup);
  await page.getByRole("dialog").getByRole("button", { name: /^Deploy (public|changes|again)$/ }).click();
  const link = page.locator("a.published-url");
  await expect(link).toBeVisible({ timeout: 30_000 });
  const url = await link.getAttribute("href");
  await page.getByRole("button", { name: "Done", exact: true }).click();
  return url!;
}
