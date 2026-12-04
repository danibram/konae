import { expect, test } from "bun:test";
import initSqlJs from "sql.js";
import cases from "../../kernel-rs/kernel/src/search-cases.json";
import { createCapsuleValidator } from "./gate";
import { generateActionContract, programFromContract } from "../lib/action-contract";

const sql = initSqlJs();
const gate = createCapsuleValidator(() => sql);

for (const fixture of cases) test(`Gate search parity: ${fixture.name}`, async () => {
  const result = await gate.validate({
    "schema.sql": fixture.schema,
    "actions.json": JSON.stringify({ version: 1, actions: { "notes.search": fixture.action } }),
  });
  if ("code" in fixture) {
    expect(result.errors[0]).toMatchObject({ code: fixture.code, message: fixture.message });
  } else {
    expect(result.ok).toBe(true);
    expect(result.warnings?.some((warning) => warning.message.includes("does not run full-text searches"))).toBe(true);
  }
});

test("the Action Contract carries the search declaration and input type", () => {
  const { action, schema } = cases[0];
  const { contract } = generateActionContract({
    actionsSource: JSON.stringify({ version: 1, actions: { "notes.search": action } }),
    schemaSource: schema,
  });
  expect(contract.actions[0].inputs).toEqual([{ key: "terms", type: "string", required: true, nullable: false, maxLength: 10_000 }]);
  expect(programFromContract(contract).actions["notes.search"].search).toEqual(action.search);
});

for (const virtual of ["fts5(body)", "rtree(id, lower, upper)"]) {
  test(`Gate refuses app DDL for ${virtual}`, async () => {
    const result = await gate.validate({ "schema.sql": `CREATE VIRTUAL TABLE unmanaged USING ${virtual};` });
    expect(result.errors[0]).toMatchObject({
      code: "schema.statement-refused",
      message: "schema.sql may only create tables and indexes, but it contains CREATE VIRTUAL.",
    });
  });
}
