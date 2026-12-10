import { expect, test } from "bun:test";
import { checkActionSql, checkSchemaSql } from "./sql-policy";

test("preserves action names with lone surrogates and JavaScript replacement characters", () => {
  const name = "lists.\ud800.$&";
  expect(checkActionSql(name, "query", "UPDATE tasks SET done=1")).toEqual({
    code: "query.start",
    message: `Action ${name} is a query, so it must start with SELECT.`,
  });
});

test("preserves the original Unicode in schema refusals", () => {
  const name = "\ue000\ue001" + "55296" + "\ud800";
  expect(checkSchemaSql(`CREATE ${name}`)).toBe(
    `schema.sql may only create tables and indexes, but it contains CREATE ${name}.`,
  );
});
