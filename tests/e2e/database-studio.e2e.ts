import { expect, test } from "playwright/test";
import { readFile } from "node:fs/promises";
import { askFixture, connectProposalFixture, createProject, mcpClientFor, providerReply, publish, showSection, signupOwner } from "./helpers";

test("the SQLite editor keeps grid filters, queries and edits in the selected database", async ({ page }) => {
  const signup = await signupOwner(page, "198.51.100.96", `db-${crypto.randomUUID()}@example.test`);
  expect(signup.ok).toBe(true);
  const path = await createProject(page, "Database studio");
  await showSection(page, "Data");
  const studio = page.getByRole("region", {name: "Database panel"});
  const tab = (name: string) => studio.getByRole("tab", {name, exact:true}).click();
  const click = (name: string) => studio.getByRole("button", {name, exact:true}).click();
  const grid = studio.getByRole("region", {name: "tasks table editor"});
  const insert = async (title: string) => {
    await click("Insert row");
    const dialog = studio.getByRole("dialog");
    await dialog.getByRole("textbox", {name: /^title/}).fill(title);
    await dialog.getByRole("textbox", {name: /^created_at/}).fill("100");
    await dialog.getByRole("button", {name:"Insert row"}).click();
    await expect(grid.getByText(title, {exact:true})).toBeVisible();
  };
  const stage = async (before: string, after: string) => {
    await click(before);
    const cell = grid.getByRole("textbox", {name:"Edit title"});
    await cell.fill(after);
    await cell.press("Enter");
    await expect(grid.getByText(after, {exact:true})).toBeVisible();
  };

  await insert("Preview");
  await insert("Other");
  await stage("Preview", "Preview only");
  await stage("Other", "50% off");
  await click("Save changes");
  await expect(grid.getByText("Preview only")).toBeVisible();
  await click("Filter");
  await grid.getByLabel("Filter value").fill("%");
  await click("Apply");
  await expect(grid.getByText("1 matching row")).toBeVisible();
  await click("Open in SQL");
  await click("Run query");
  await expect(studio.getByRole("cell", {name:"50% off"})).toBeVisible();
  await click("Export rows");
  const downloaded = page.waitForEvent("download");
  await studio.getByRole("menuitem", {name:"Results as JSON"}).click();
  const rows = JSON.parse(await readFile(await (await downloaded).path(), "utf8"));
  expect(rows).toEqual([{id:2,title:"50% off",done:0,created_at:100}]);
  await click("Export rows");
  const csv = page.waitForEvent("download");
  await studio.getByRole("menuitem", {name:"Results as CSV"}).click();
  expect((await csv).suggestedFilename()).toBe("query.csv");
  expect(await readFile(await (await csv).path(), "utf8")).toBe('"id","title","done","created_at"\r\n"2","50% off","0","100"\r\n');
  await click("New query");
  await tab("Query 1");
  await tab("Schema");
  await expect(studio.getByText("Foreign keys · 0")).toBeVisible();
  await tab("SQL");
  await expect(studio.getByRole("cell", {name:"50% off"})).toBeVisible();
  await tab("Rows");
  await expect(grid.getByText("1 matching row")).toBeVisible();
  await click("Clear filter");
  await expect(grid.getByText("Preview only")).toBeVisible();

  await publish(page);
  await showSection(page, "Data");
  const live = studio.getByRole("radio", {name:"Live app"});
  await live.click();
  await insert("Published");
  await click("Filter");
  await grid.getByLabel("Filter value").fill("Live only");
  await click("Apply");
  await expect(grid.getByText("No rows match this filter.")).toBeVisible();
  await click("Clear filter");
  await stage("Published", "Live only");
  await click("Save to live app");
  await expect(grid.getByText("Live only")).toBeVisible();
  await studio.getByRole("radio", {name:/Test rows/}).click();
  await stage("Preview only", "Unsaved");
  await live.click();
  await click("Discard edits");
  await expect(grid.getByText("Live only")).toBeVisible();
  await expect(grid.getByText("Unsaved")).toHaveCount(0);
  await tab("SQL");
  await expect(studio.getByRole("tab", {name:"History 0"})).toBeVisible();
  await click("Run query");
  await expect(studio.getByRole("cell", {name:"Live only"})).toBeVisible();
  const editor = studio.getByRole("textbox", {name:"SQL statement"});
  await editor.click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText("UPDATE tasks SET title='Not saved' WHERE id=1;");
  await click("Run query");
  await expect(studio.getByRole("dialog")).toContainText("This changes the live app.");
  await click("Cancel");
  await tab("Rows");
  await expect(grid.getByText("Live only")).toBeVisible();

  const client = await mcpClientFor(page);
  const {can} = await client.call<{can: {read:boolean;write:boolean}}>("session_inspect");
  expect(can.read && can.write).toBe(true);
  const projectId = path.split("/").pop();
  const read = () => client.call<{rows: unknown[]}>("database_execute", {
    projectId, operation:"query", input:{sql:"SELECT title FROM tasks WHERE rowid = 1 LIMIT 1"},
  });
  expect((await read()).rows).toEqual([{title:"Live only"}]);
  await client.call("database_execute", {projectId, operation:"update-cell", input:{
    tableName:"tasks", edits:[{rowId:1, columnName:"title", expected:"Live only", value:"Corrected"}],
  }});
  expect((await read()).rows).toEqual([{title:"Corrected"}]);
  await click("Refresh");
  await expect(grid.getByText("Corrected")).toBeVisible();
});

test("CSV includes the whole sorted table or all matching pages from any page", async ({ page }) => {
  const signup = await signupOwner(page, "198.51.100.97", `csv-${crypto.randomUUID()}@example.test`);
  expect(signup.ok).toBe(true);
  await createProject(page, "CSV export");
  await showSection(page, "Data");
  const panel = page.getByRole("region", {name: "Database panel"});
  const click = (name: string) => panel.getByRole("button", {name, exact:true}).click();
  const download = async (label: string) => {
    await click("Export rows");
    const file = page.waitForEvent("download");
    await panel.getByRole("menuitem", {name:label}).click();
    return (await readFile(await (await file).path(), "utf8")).trimEnd().split("\r\n");
  };
  await panel.getByRole("tab", {name:"SQL",exact:true}).click();
  await panel.getByRole("textbox", {name:"SQL statement"}).click();
  await page.keyboard.press("ControlOrMeta+a");
  const values = Array.from({length:52}, (_, i) => `('Match ${i+1}', 100)`);
  await page.keyboard.insertText(`INSERT INTO tasks(title,created_at) VALUES ${values.join(",")}, ('Skip', 100);`);
  await click("Run query");
  await expect(panel.getByText("Query executed")).toBeVisible();
  await panel.getByRole("tab", {name:"Rows",exact:true}).click();
  const grid = panel.getByRole("region", {name: "tasks table editor"});
  await expect(grid.getByText("53 rows")).toBeVisible();
  expect(await download("Table as CSV")).toHaveLength(54);
  await click("Filter");
  await grid.getByLabel("Filter value").fill("Match");
  await click("Apply");
  await expect(grid.getByText("52 matching rows")).toBeVisible();
  const id = grid.getByRole("columnheader", {name:/id.*INTEGER/i});
  await id.getByRole("button").click();
  await expect(id).toHaveAttribute("aria-sort","ascending");
  await id.getByRole("button").click();
  await expect(id).toHaveAttribute("aria-sort","descending");
  await click("Next page");
  await expect(grid.getByText("Match 1",{exact:true})).toBeVisible();
  expect(await download("Page as CSV")).toHaveLength(3);
  const csv = await download("Filtered rows as CSV");
  expect(csv).toEqual(['"id","title","done","created_at"', ...values.map((_, i) => `"${52-i}","Match ${52-i}","0","100"`)]);
});

for (const source of ["Test rows", "Live app"]) {
  const live = source === "Live app";
  test(`the model receives only selected cells from ${source}`, async ({page}) => {
    const signup = await signupOwner(page, live ? "198.51.100.99" : "198.51.100.98", `private-${crypto.randomUUID()}@example.test`);
    expect(signup.ok).toBe(true);
    await createProject(page, "Private query review");
    if (live) await publish(page);
    await showSection(page, "Data");
    const panel = page.getByRole("region", {name: "Database panel"});
    if (live) await panel.getByRole("radio", {name:"Live app"}).click();
    await panel.getByRole("tab", {name:"SQL",exact:true}).click();
    await panel.getByRole("textbox", {name:"SQL statement"}).click();
    await page.keyboard.press("ControlOrMeta+a");
    await page.keyboard.insertText("INSERT INTO tasks(title,created_at) VALUES ('Private task', 985121), ('Shared task', 985122);");
    await panel.getByRole("button", {name:"Run query"}).click();
    if (live) await panel.getByRole("button", {name:"Run statement",exact:true}).click();
    await expect(panel.getByText("Query executed")).toBeVisible();
    await panel.getByRole("tab", {name:"Rows",exact:true}).click();
    await expect(panel.getByText("Private task", {exact:true})).toBeVisible();

    const requests: string[] = [];
    await page.route("https://api.anthropic.com/**", async route => {
      const headers = { "access-control-allow-origin": route.request().headers().origin ?? "*",
        "access-control-allow-methods":"POST,OPTIONS", "access-control-allow-headers":"*" };
      if (route.request().method() === "OPTIONS") return route.fulfill({ status:204, headers });
      requests.push(route.request().postData() ?? "");
      const input = {sql:"SELECT title, created_at FROM tasks ORDER BY id LIMIT 2"};
      const tool = live ? {name:"database_execute",input:{operation:"query",input}} : {name:"preview_query",input};
      const body = requests.length % 2 ? providerReply(tool) : providerReply(undefined, `Finished request ${requests.length}.`);
      await route.fulfill({status:200, headers, contentType:"text/event-stream", body});
    });
    await connectProposalFixture(page);
    const review = page.getByRole("dialog", {name:"Private query results"});
    const query = async () => {
      await askFixture(page, `Inspect ${source}.`);
      await page.getByRole("dialog", {name:"Allow the agent to do this?"}).getByRole("button", {name:"Allow",exact:true}).click();
      await expect(review).toContainText(source);
      await expect(review.getByText("Private task", {exact:true})).toBeVisible();
      await expect(review.getByText("Shared task", {exact:true})).toBeVisible();
      await expect(review.getByRole("button", {name:"Review selection"})).toBeDisabled();
    };
    await query();
    await review.getByRole("checkbox", {name:"All columns"}).check();
    await page.keyboard.press("Escape");
    await expect(page.getByText("Finished request 2.", {exact:true})).toBeVisible();
    expect(requests[1]).not.toContain("Shared task");
    await query();
    await review.getByRole("checkbox", {name:"Row 2"}).check();
    await review.getByRole("checkbox", {name:"Column title"}).check();
    await review.getByRole("button", {name:"Review selection"}).click();
    const confirm = page.getByRole("dialog", {name:"Review selection"});
    await expect(confirm).toContainText("Shared task");
    await expect(confirm).not.toContainText("Private task");
    await expect(confirm).not.toContainText("985122");
    expect(requests).toHaveLength(3);
    await confirm.getByRole("button", {name:"Share with model"}).click();
    await expect(page.getByText("Finished request 4.", {exact:true})).toBeVisible();
    expect(requests[3]).toContain("Shared task");
    for (const request of requests) {
      expect(request).not.toContain("Private task");
      expect(request).not.toContain("985121");
      expect(request).not.toContain("985122");
    }
  });
}
