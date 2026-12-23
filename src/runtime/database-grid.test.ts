import { expect, test } from "bun:test";
import { MiniAppRuntimeHost } from "./host";
import { csvRows, gridQuery, insertProblem, type BrowseOptions } from "./database-grid";

async function openGrid() {
  const host = new MiniAppRuntimeHost("grid", 'CREATE TABLE IF NOT EXISTS "order" (id INTEGER PRIMARY KEY, "book title" TEXT, n INTEGER)', "", {
    storage: { getItem: () => null, setItem: () => {}, removeItem: () => {} },
  });
  for (const [n, title] of ["skip", "Jo's 10%", "Joe's 5%", null].entries()) {
    await host.insertRow("order", { "book title": title, n });
  }
  return host;
}

test("filters and generated SQL agree on counts, sorting, literal text and pagination", async () => {
  const db = await openGrid();
  try {
    const options: BrowseOptions = {
      filter: {column:"book title", operator:"contains", value:"'S "},
      page: 1, pageSize: 1, sortColumn: "n", sortDirection: "DESC",
    };
    const filtered = await db.browseTable("order", options);
    expect(filtered.totalRows).toBe(2);
    expect(filtered.rows.map(row => row.rowId)).toEqual([2]);
    expect((await db.runSql(gridQuery("order", options).sql)).rows).toEqual(filtered.rows.map(row => row.values));
    for (const [operator, value, count] of [["contains", "%", 2], ["isNull", "", 1], ["notNull", "", 3], ["=", "", 0]] as const) {
      expect((await db.browseTable("order", {filter: {column:"book title", operator, value}})).totalRows).toBe(count);
    }
    expect((await db.browseTable("order", { filter: {column:"n", operator:">=", value:"2"} })).totalRows).toBe(2);
    await expect(db.browseTable("order", { filter: {column:"other", operator:"=", value:"2"} })).rejects.toThrow("Unknown column.");
  } finally { await db.dispose(); }
});

test("a stale cell cancels the entire save and an empty string stays distinct from NULL", async () => {
  const db = await openGrid();
  try {
    const edits = [
      {rowId:1, columnName:"book title", expected:"skip", value:null},
      {rowId:4, columnName:"book title", expected:null, value:""},
    ];
    await expect(db.updateCells("order", [edits[0], {...edits[1], expected:"stale"}])).rejects.toThrow("The row changed");
    expect((await db.browseTable("order")).rows[0].values["book title"]).toBe("skip");
    await db.updateCells("order", edits);
    const result = await db.browseTable("order");
    expect(result.rows[0].values["book title"]).toBeNull();
    expect(result.rows[3].values["book title"]).toBe("");
  } finally { await db.dispose(); }
});

test("CSV preserves column order, quotes and line breaks and escapes formula text", () => {
  const columns = ["name", "value"];
  const first = csvRows(columns, [{value: null, name: 'One, "two"\nthree'}, {name:"", value:-42}]);
  const next = csvRows(columns, [{name:" =1+1", value:"café"}], false);
  expect(first + next).toBe('"name","value"\r\n"One, ""two""\nthree",\r\n"","-42"\r\n"\' =1+1","café"\r\n');
});

test("test row queries return the applied preview rows and reject writes", async () => {
  const db = await openGrid();
  try {
    await expect(db.queryTestRows('DELETE FROM "order"')).rejects.toThrow("SELECT");
    await expect(db.queryTestRows('SELECT n FROM "order" LIMIT 1; DELETE FROM "order"')).rejects.toThrow();
    expect(await db.queryTestRows('SELECT n FROM "order" ORDER BY n LIMIT 2')).toEqual({rows:[{n:0},{n:1}]});
  } finally { await db.dispose(); }
});

test("the insert form names what is missing and refuses text in a number column", () => {
  const column = (name: string, type: string, more = {}) => ({ name, type, notNull: true, primaryKey: false, defaultValue: null, ...more });
  const columns = [column("id", "INTEGER", { primaryKey: true }), column("title", "TEXT"), column("created_at", "INTEGER"), column("state", "TEXT", { defaultValue: "'new'" })];
  expect(insertProblem(columns, {})).toBe("Fill in title, created_at.");
  expect(insertProblem(columns, { title: "Hi", created_at: "yesterday" })).toBe("created_at takes a number.");
  expect(insertProblem(columns, { title: "Hi", created_at: "1797982052889" })).toBe("");
});
