import { beforeAll, expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chromium, type Browser, type Page } from "playwright";
import { renderMarkdown } from "../examples/site/render.js";
import { readSite } from "../scripts/docs-site";
import { parseServerActionSource } from "../src/kernel/actions";
import { sqlStatementTokens } from "../src/lib/sql-tokens";
import { renderCapsuleDocument } from "../src/lib/static-artifact.js";
import { galleryTemplate } from "../src/lib/templates/gallery";
import { sdkContract } from "../src/sdk/contract";
import { account, appFetch, buildKernel, release, startKernel, type Deployment, type Kernel } from "./kernel-harness";

beforeAll(buildKernel, 300_000);

async function publishGallery({ owner }: Kernel) {
  type Gallery = { id: string; files: typeof galleryTemplate.files; manifest: { visibility: string } };
  const project = await owner.call<Gallery>("project_create", { name: "Gallery", template: "gallery" });
  const { files, manifest } = project;
  expect(files["actions.json"]).toBe(galleryTemplate.files["actions.json"]);
  const remove = parseServerActionSource(files["actions.json"]).actions["photos.remove"];
  expect(remove).toMatchObject({ kind: "mutation", access: "authenticated" });
  expect(remove.guard).toBeTruthy();
  expect(remove.bindings[0]).toEqual({ source: "actor", field: "id" });
  const statements = sqlStatementTokens(remove.statement);
  expect(statements).toHaveLength(1);
  expect(statements[0][0]).toMatchObject({ kind: "word", text: "DELETE" });

  const html = renderCapsuleDocument({
    body: files["index.html"], script: files["app.js"], styles: files["styles.css"],
    runtime: await Bun.file("src/mcp/runtime.js").text(),
  });
  const payload = {
    project, visibility: manifest.visibility, initialSignupPolicy: { mode: "open" },
    artifact: { version: 1, entrypoint: "index.html", files: { "index.html": html } },
  };
  await expect(release(owner, {
    ...payload, initialModules: { auth: { on: true }, files: { on: false }, actions: { on: true } },
  }, project.id)).rejects.toMatchObject({ refusal: { code: "module.off", message: expect.stringContaining("Module files is off") } });
  const { receipt } = await release(owner, payload, project.id);
  expect(await owner.call("project_inspect", { projectId: project.id })).toMatchObject({ deployment: { url: receipt.url } });
  return { receipt, guard: remove.guard };
}

async function openGallery(browser: Browser, kernel: Kernel, app: Deployment, email: string) {
  const page = await browser.newPage();
  page.setDefaultTimeout(8000);
  const [name, value] = (await account(kernel, app.hostname, "signup", email)).split("=");
  await page.context().addCookies([{ name, value, url: app.url }]);
  await page.goto(app.url);
  await page.locator("#count").waitFor();
  return page;
}

async function checkFileUrlExample({ owner }: Kernel, page: Page, path: string) {
  const files = sdkContract.modules.find((module) => module.name === "files")!;
  const example = files.calls.find((call) => call.name === "url")!.examples[0].code;
  const guide = await owner.call<{ examples: string[] }>("platform_guide", { topic: "sdk" });
  expect(guide.examples).toContain(example);
  const reference = (await readSite()).pages.find((entry) => entry.source === "sdk.md")!;
  expect(renderMarkdown(reference.markdown)).toContain(example);
  const src = await page.evaluate(`(async () => {
    const [photo] = await miniapp.actions.call("photos.list");
    const image = new Image();
    ${example}
    return image.getAttribute("src");
  })()`);
  expect(src).toBe(path);
  expect(await page.getByAltText("Dawn").getAttribute("src")).toBe(src);
}

function recordActions(page: Page) {
  const names: string[] = [];
  page.on("request", (request) => {
    if (!request.url().endsWith("/_konae/mcp")) return;
    const { params } = request.postDataJSON();
    if (params?.name === "actions_invoke") names.push(params.arguments.name);
  });
  return names;
}

test("published Gallery renders the documented file URL and lets only the uploader remove the photo", async () => {
  const data = await mkdtemp(join(tmpdir(), "konae-gallery-"));
  const kernel = await startKernel({ data, port: 27600 + Math.floor(Math.random() * 200), setupKey: "gallery-setup-secret", ownerEmail: "gallery@owner.test" });
  let browser: Browser | undefined;
  try {
    const { receipt, guard } = await publishGallery(kernel);
    browser = await chromium.launch({ executablePath: process.env.KONAE_TEST_CHROMIUM });
    const ana = await openGallery(browser, kernel, receipt, "ana@example.test");
    const buffer = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64");
    await ana.getByLabel("Title").fill("Dawn");
    await ana.getByLabel("Image").setInputFiles({ name: "dawn.png", mimeType: "image/png", buffer });
    await ana.getByRole("button", { name: "Add to the gallery" }).click();
    const remove = ana.getByRole("button", { name: "Remove" });
    const fileId = await remove.getAttribute("data-remove");
    expect(fileId).toBeTruthy();

    const bruno = await openGallery(browser, kernel, receipt, "bruno@example.test");
    const path = `/_konae/files/${fileId}`;
    await checkFileUrlExample(kernel, bruno, path);
    expect(await bruno.getByRole("button", { name: "Remove" }).count()).toBe(0);
    const refused = recordActions(bruno);
    const id = JSON.stringify(fileId);
    expect(await bruno.evaluate(`miniapp.actions.call("photos.remove", { fileId: ${id} }).catch(error => error.message)`)).toBe(guard);
    expect(refused).toEqual(["photos.remove"]);
    expect(await bruno.evaluate('miniapp.actions.call("photos.list")')).toMatchObject([{ file_id: fileId, title: "Dawn" }]);
    expect(await bruno.evaluate(`miniapp.files.delete(${id}).catch(error => error.message)`)).toBe("Only the person who uploaded this file may change or delete it.");
    const image = await appFetch(kernel, receipt.hostname, path);
    expect(image.headers.get("content-type")).toBe("image/png");
    expect(Buffer.from(await image.arrayBuffer())).toEqual(buffer);

    const accepted = recordActions(ana);
    await remove.click();
    await ana.getByText("No images yet.").waitFor();
    expect(accepted).toEqual(["photos.remove", "photos.list"]);
    expect(await bruno.evaluate('miniapp.actions.call("photos.list")')).toEqual([]);
    expect((await appFetch(kernel, receipt.hostname, path)).status).toBe(404);
  } finally {
    await browser?.close();
    await kernel.stop();
    await rm(data, { recursive: true, force: true });
  }
}, 60_000);
