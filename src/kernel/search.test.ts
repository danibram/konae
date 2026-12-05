import { expect, test } from "bun:test";
import { createCapsuleValidator } from "../agent/gate";
import { MiniAppRuntimeHost, loadSqlJs } from "../runtime/host";
import { parseSearch, previewSearchSource } from "./search-index";
import { parseServerActionSource } from "./actions";

const schema = "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, actor TEXT NOT NULL, title TEXT NOT NULL)";
const search = JSON.stringify({ version: 1, indexes: { notes: { table: "notes", key: "id", columns: ["title"] } } });
const actions = JSON.stringify({ version: 1, actions: {
  "notes.find": {
    kind: "query", access: "authenticated",
    statement: "SELECT notes.id FROM notes JOIN __konae_fts_notes ON __konae_fts_notes.rowid=notes.id WHERE __konae_fts_notes MATCH ?1 AND notes.actor=?2 LIMIT 20",
    bindings: [{ source: "input", key: "q", type: "string", maxLength: 160 }, { source: "actor", field: "id" }],
  },
  "notes.replace": {
    kind: "mutation", access: "authenticated", statement: "REPLACE INTO notes VALUES(1,?1,'Otro')",
    bindings: [{ source: "actor", field: "id" }],
  },
} });

test("the Gate and preview use FTS5 and keep matches correct across REPLACE and exports", async () => {
  const files = { "index.html": "<!doctype html><title>Notes</title>", "schema.sql": schema, "actions.json": actions, "search.json": search };
  const gate = createCapsuleValidator(loadSqlJs);
  const modules = { actions: { on: true }, auth: { on: true }, search: { on: true } };
  const valid = await gate.validate(files, { state: "absent" }, { modules });
  expect(valid.errors).toEqual([]);
  const off = await gate.validate(files, { state: "absent" }, { modules: { ...modules, search: { on: false } } });
  expect(off.errors.map((error) => error.code)).toContain("module.off");
  const invalid = await gate.validate({ ...files, "search.json": search.replace('"title"', '"missing"') }, { state: "absent" }, { modules });
  expect(invalid.errors.map((error) => [error.code, error.message])).toContainEqual(["search.invalid", "Search index notes names missing column notes.missing."]);

  const values = new Map<string, string>();
  const host = new MiniAppRuntimeHost("search-test", schema, actions, {
    search, storage: { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value); }, removeItem: (key) => { values.delete(key); } },
  });
  const call = (name: string, input: object = {}) => host.handle("actions.invoke", { name, input });
  try {
    await host.runSql("INSERT INTO notes VALUES (1, 'alice_search-test', 'Canción'), (2, 'bob_search-test', 'Canción')");
    host.setPreviewActor("alice");
    expect(await call("notes.find", { q: "cancion" })).toEqual([{ id: 1 }]);
    await call("notes.replace");
    expect(await call("notes.find", { q: "cancion" })).toEqual([]);
    expect(await call("notes.find", { q: "otro" })).toEqual([{ id: 1 }]);
    host.setPreviewActor("bob");
    expect(await call("notes.find", { q: "cancion" })).toEqual([{ id: 2 }]);
    const SQL = await loadSqlJs();
    const exported = new SQL.Database(await host.exportDatabase());
    expect(exported.exec("SELECT name FROM sqlite_schema WHERE name GLOB '__konae_fts_*'")).toEqual([]);
    exported.close();
  } finally {
    await host.dispose(true);
  }
});

test("search declaration refusals match the Kernel", async () => {
  const { default: cases } = await import("../../kernel-rs/kernel/src/search-index-cases.json");
  const gate = createCapsuleValidator(loadSqlJs);
  for (const item of cases) {
    const result = await gate.validate({
      "index.html": "<!doctype html><title>Notes</title>",
      "schema.sql": item.schema,
      "actions.json": '{"version":1,"actions":{}}',
      "search.json": JSON.stringify(item.search),
    }, { state: "absent" }, { modules: { actions: { on: true }, search: { on: true } } });
    expect(result.errors.map(({ code, message }) => [code, message])).toEqual([[item.code, item.error]]);
  }
});

test("an explicit off state keeps the preview from installing declared indexes", async () => {
  const values = new Map<string, string>();
  const host = new MiniAppRuntimeHost("search-off", schema, actions, {
    search: previewSearchSource({ files: { "search.json": search }, modules: { search: { on: false } } }),
    storage: { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value); }, removeItem: (key) => { values.delete(key); } },
  });
  try {
    host.setPreviewActor("alice");
    await expect(host.handle("actions.invoke", { name: "notes.find", input: { q: "cancion" } })).rejects.toThrow("no such table: __konae_fts_notes");
  } finally {
    await host.dispose(true);
  }
});

test("restoring rows that cannot support the applied search index keeps the current preview", async () => {
  const values = new Map<string, string>();
  const host = new MiniAppRuntimeHost("search-restore", "CREATE TABLE IF NOT EXISTS old(id INTEGER PRIMARY KEY)", actions, {
    storage: { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value); }, removeItem: (key) => { values.delete(key); } },
  });
  try {
    const backup = await host.createDatabaseBackup();
    await host.setSchema(schema, search);
    await host.runSql("INSERT INTO notes VALUES(1, 'alice_search-restore', 'Canción')");
    await expect(host.restoreDatabaseBackup(backup.id)).rejects.toThrow("Search index notes needs notes.id");
    host.setPreviewActor("alice");
    expect(await host.handle("actions.invoke", { name: "notes.find", input: { q: "cancion" } })).toEqual([{ id: 1 }]);
  } finally {
    await host.dispose(true);
  }
});

test("an index-like value in an action remains ordinary text", () => {
  const ordinary = { kind: "mutation", access: "anonymous", statement: "UPDATE notes SET title='__konae_fts_notes'", bindings: [] };
  expect(parseServerActionSource(JSON.stringify({ version: 1, actions: { "notes.rename": ordinary } })).actions["notes.rename"].statement).toBe(ordinary.statement);
  expect(parseSearch(search.replace('"version":1', '"version":0,"version":1')).size).toBe(1);
});
