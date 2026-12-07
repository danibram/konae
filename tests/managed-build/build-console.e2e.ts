import { afterAll, beforeAll, expect, test } from "bun:test";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium, type Browser, type Page } from "playwright";
import { expect as browserExpect } from "playwright/test";

const consoleOrigin = "http://console.test";
const fixturePath = fileURLToPath(new URL("./build-console.fixture.tsx", import.meta.url));
let browser: Browser;
let assets: Map<string, Blob>;

beforeAll(async () => {
  const fixture = await Bun.build({
    entrypoints: [fixturePath], target: "browser", naming: "[name].[ext]",
    define: { "process.env.NODE_ENV": JSON.stringify("production") },
  });
  assets = new Map(fixture.outputs.map((output) => [output.path.split("/").at(-1) ?? "", output]));
  expect(assets.has("build-console.fixture.js")).toBe(true);
  expect(assets.has("build-console.fixture.css")).toBe(true);
  browser = await chromium.launch({ channel: "chrome" });
}, 30_000);

afterAll(async () => {
  await browser?.close();
});

async function withConsole(run: (page: Page) => Promise<void>, width = 1100) {
  const page = await browser.newPage({ viewport: { width, height: 820 } });
  try {
    await page.route(`${consoleOrigin}/**`, async (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path === "/") {
        await route.fulfill({
          contentType: "text/html",
          body: '<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="/build-console.fixture.css"><div id="root"></div><script type="module" src="/build-console.fixture.js"></script>',
        });
        return;
      }
      const asset = assets.get(path.slice(1));
      if (asset) await route.fulfill({ contentType: asset.type, body: await asset.text() });
      else await route.fulfill({ status: 404 });
    });
    await page.goto(consoleOrigin);
    await page.getByRole("button", { name: "Open console" }).click();
    await run(page);
  } finally {
    await page.close();
  }
}

function update(page: Page, name: string) {
  return page.evaluate((event) => window.dispatchEvent(new Event(`console:${event}`)), name);
}

function select(page: Page, buildId: string) {
  return page.getByRole("complementary", { name: "Build history" }).getByRole("button", { name: new RegExp(buildId) }).click();
}

function actions(page: Page) {
  return browserExpect(page.locator("output"));
}

async function screenshot(page: Page, name: string) {
  const directory = process.env.KONAE_BUILD_CONSOLE_EVIDENCE;
  if (directory) await page.screenshot({ path: join(directory, name + ".png") });
}

test("traps keyboard focus, fits a narrow viewport and restores focus on Escape", async () => {
  await withConsole(async (page) => {
    const dialog = page.getByRole("dialog", { name: "Build console" });
    const close = dialog.getByRole("button", { name: "Close Build console" });
    await browserExpect(close).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await browserExpect(dialog.getByRole("button", { name: "Propose dependency changes" })).toBeFocused();
    await page.keyboard.press("Tab");
    await browserExpect(close).toBeFocused();
    await page.keyboard.press("Tab");
    await browserExpect(dialog.getByRole("button", { name: "Build", exact: true })).toBeFocused();
    await page.keyboard.press("Enter");
    await dialog.getByRole("button", { name: "Cancel build" }).click();
    await actions(page).toHaveText('[["build"],["cancel","build-current"]]');
    const dialogFits = await dialog.evaluate((node) => {
      const rect = node.getBoundingClientRect();
      const fieldsFit = [...node.querySelectorAll("input, select, form button")].every((field) => {
        const bounds = field.getBoundingClientRect();
        return bounds.left >= rect.left && bounds.right <= rect.right;
      });
      return rect.left >= 0 && rect.right <= innerWidth && node.scrollWidth <= node.clientWidth && fieldsFit;
    });
    expect(dialogFits).toBe(true);
    await close.focus();
    await screenshot(page, "02-narrow");
    await page.keyboard.press("Escape");
    await browserExpect(dialog).toHaveCount(0);
    await browserExpect(page.getByRole("button", { name: "Open console" })).toBeFocused();
  }, 320);
}, 30_000);

test("renders both pipes as text, reports a gap and follows only when enabled", async () => {
  await withConsole(async (page) => {
    const log = page.getByRole("region", { name: "Build log" });
    const follow = page.getByRole("checkbox", { name: "Follow output" });
    await browserExpect(log).toContainText("stdout");
    await browserExpect(log).toContainText("stderr");
    await browserExpect(log).toContainText("Events 1 to 5 are no longer available.");
    await browserExpect(log).toContainText('<img src=x onerror="window.outputExecuted=true">\\u001b[31m\\u202e');
    await browserExpect(log.locator("img")).toHaveCount(0);
    const distance = () => log.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop);
    await browserExpect.poll(distance).toBeLessThan(2);
    await screenshot(page, "01-running");
    await update(page, "append");
    await browserExpect(log).toContainText("Event 32");
    await browserExpect.poll(distance).toBeLessThan(2);
    await log.focus();
    await page.keyboard.press("Home");
    await browserExpect(follow).not.toBeChecked();
    await update(page, "append");
    await browserExpect(log.locator("li").last()).toContainText("Event 32 continued by event 33");
    await browserExpect.poll(() => log.evaluate((node) => node.scrollTop)).toBe(0);
    await follow.check();
    await browserExpect.poll(distance).toBeLessThan(2);
    await update(page, "error");
    await browserExpect(page.getByRole("alert")).toHaveText("Connection lost.");
    await page.getByRole("button", { name: "Reconnect" }).click();
    await actions(page).toHaveText('[["reconnect"]]');
    await page.emulateMedia({ colorScheme: "dark" });
    await screenshot(page, "06-dark");
  });
}, 30_000);

test("browses archived pages, then returns to the live output", async () => {
  await withConsole(async (page) => {
    const log = page.getByRole("region", { name: "Build log" });
    await page.getByRole("button", { name: "Browse output from start" }).click();
    await browserExpect(log).toContainText("Compiler startup");
    await browserExpect(log).toContainText("Events 1 to 5 are no longer available.");
    await page.getByRole("button", { name: "Next log page" }).click();
    await browserExpect(log).toContainText("Compiler finished");
    await browserExpect(page.getByRole("button", { name: "Next log page" })).toBeDisabled();
    await update(page, "append");
    await browserExpect(log).toContainText("Compiler finished");
    await page.getByRole("button", { name: "Previous log page" }).click();
    await browserExpect(log).toContainText("Compiler startup");
    await page.getByRole("button", { name: "Back to live output" }).click();
    await browserExpect(log).toContainText("Event 32");
    await actions(page).toHaveText('[["log","build-current",0],["log","build-current",15],["log","build-current",0]]');
  });
}, 30_000);

test("binds a diagnostic to its build snapshot and preserves the selected build on a late terminal", async () => {
  await withConsole(async (page) => {
    await select(page, "build-failed");
    const trigger = page.getByRole("button", { name: "View source functions/ping.ts:42:7" });
    await trigger.click();
    await browserExpect(page.getByRole("status").filter({ hasText: "Reading source snapshot" })).toBeVisible();
    await browserExpect(page.getByRole("heading", { name: "functions/ping.ts:42:7" })).toBeFocused();
    await select(page, "build-older");
    await trigger.click();
    const source = page.getByRole("region", { name: "Source file" });
    await browserExpect(source.locator("mark")).toContainText("export const build-older");
    expect(await source.evaluate((node) => node.scrollTop)).toBeGreaterThan(0);
    await update(page, "release-source");
    await actions(page).toHaveText('[["source","build-failed","functions/ping.ts"],["source","build-older","functions/ping.ts"],["source returned","build-failed"]]');
    await browserExpect(source).not.toContainText("export const build-failed");
    await screenshot(page, "03-diagnostic");
    await page.getByRole("button", { name: "Close source" }).click();
    await browserExpect(trigger).toBeFocused();
    await select(page, "build-current");
    await update(page, "late-terminal");
    await browserExpect(page.getByRole("region", { name: "Selected build" })).toContainText("build-current");
    await page.getByRole("button", { name: "Cancel build" }).click();
    await actions(page).toContainText('["cancel","build-current"]');
    await select(page, "build-older");
    await browserExpect(page.getByText("This build belongs to an earlier candidate.")).toBeVisible();
    await browserExpect(page.getByRole("button", { name: "Review", exact: true })).toBeDisabled();
  });
}, 30_000);

test("opens verified artifacts on the destination and approves only the selected dependency proposal", async () => {
  await withConsole(async (page) => {
    await page.context().route("http://review.test/capsule", (route) => route.fulfill({ body: "Destination review" }));
    await select(page, "build-verified");
    const selected = page.getByRole("region", { name: "Selected build" });
    await browserExpect(selected.getByText("d".repeat(64))).toBeVisible();
    const link = page.getByRole("link", { name: "Open page and Functions in a new tab" });
    await update(page, "unsafe-url");
    const invalidUrl = page.getByRole("alert").filter({ hasText: "The destination review URL is invalid." });
    await browserExpect(invalidUrl).toBeVisible();
    await browserExpect(link).toHaveCount(0);
    await update(page, "same-origin-url");
    await browserExpect(invalidUrl).toBeVisible();
    await browserExpect(link).toHaveCount(0);
    await selected.getByRole("button", { name: "Review" }).click();
    await browserExpect(link).toHaveAttribute("rel", "noopener noreferrer");
    await browserExpect(link).toHaveAttribute("target", "_blank");
    await screenshot(page, "04-review");
    await link.focus();
    const destination = page.context().waitForEvent("page");
    await page.keyboard.press("Enter");
    const tab = await destination;
    await browserExpect(tab).toHaveURL("http://review.test/capsule");
    expect(await tab.evaluate(() => window.opener)).toBeNull();
    await tab.close();
    await actions(page).toHaveText('[["review","build-verified"],["visit","build-verified"]]');

    const form = page.getByRole("form", { name: "Edit dependencies" });
    await form.getByLabel("Dependency root").selectOption("app/build");
    await form.getByLabel("Public npm package").fill("@scope/paint");
    await form.getByLabel("Exact version").fill("^2.0.0");
    await form.getByRole("button", { name: "Propose dependency changes" }).click();
    expect(await form.getByLabel("Exact version").evaluate((input) => input instanceof HTMLInputElement && input.validity.patternMismatch)).toBe(true);
    await form.getByLabel("Exact version").fill("2.0.0");
    await form.getByRole("button", { name: "Propose dependency changes" }).click();
    await actions(page).toContainText('["edit",{"root":"app/build","package":"@scope/paint","version":"2.0.0"}]');

    await select(page, "dependency-edit");
    await browserExpect(link).toHaveCount(0);
    await browserExpect(page.getByText("Waiting for dependency changes.")).toBeVisible();
    await browserExpect(page.getByRole("button", { name: "Approve dependency changes" })).toHaveCount(0);
    await update(page, "dependency-diff");
    const changes = page.getByRole("region", { name: "Dependency changes" });
    await changes.getByText("build/package.json", { exact: true }).click();
    await changes.getByText("build/package-lock.json", { exact: true }).click();
    for (const path of ["build/package.json", "build/package-lock.json"]) {
      const diff = changes.getByRole("region", { name: `Changes to ${path}` });
      await browserExpect(diff.locator(".build-console-removed")).toContainText("1.0.0");
      await browserExpect(diff.locator(".build-console-added")).toContainText("2.0.0");
    }
    await changes.scrollIntoViewIfNeeded();
    await screenshot(page, "05-dependencies");
    await changes.getByRole("button", { name: "Approve dependency changes" }).click();
    await actions(page).toContainText('["approve","dependency-edit"]');
    await update(page, "permissions");
    await browserExpect(form).toHaveCount(0);
    await browserExpect(changes.getByRole("button", { name: "Approve dependency changes" })).toBeDisabled();
    const lastSummary = changes.getByText("build/package.json", { exact: true });
    await lastSummary.click();
    await browserExpect(changes.getByRole("region", { name: "Changes to build/package.json" })).toHaveCount(0);
    const close = page.getByRole("button", { name: "Close Build console" });
    await close.focus();
    await page.keyboard.press("Shift+Tab");
    await browserExpect(changes.locator("summary").filter({ hasText: "build/package.json" })).toBeFocused();
    await page.keyboard.press("Tab");
    await browserExpect(close).toBeFocused();
    await select(page, "build-current");
    await browserExpect(page.getByRole("button", { name: "Build", exact: true })).toBeDisabled();
    await browserExpect(page.getByRole("button", { name: "Cancel build" })).toBeDisabled();
  });
}, 30_000);
