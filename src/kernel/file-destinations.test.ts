import { expect, test } from "bun:test";
import initSqlJs from "sql.js";
import fixtures from "../../kernel-rs/kernel/src/file-destinations-cases.json";
import { createCapsuleValidator } from "../agent/gate";

const gate = createCapsuleValidator(() => initSqlJs());
for (const fixture of fixtures.cases) {
  test(fixture.case, async () => {
    const result = await gate.validate({
      "index.html": "<!doctype html><title>Files destinations</title>",
      "schema.sql": "CREATE TABLE IF NOT EXISTS file_access(patient_id TEXT, member_id TEXT, may_upload INTEGER, may_read INTEGER);",
      "files.json": JSON.stringify(fixture.value),
      "actions.json": JSON.stringify(fixtures.program),
    }, { state: "absent" }, { modules: { files: { on: true }, actions: { on: true }, auth: { on: true } } });
    if (fixture.error) {
      expect(result.errors).toContainEqual(expect.objectContaining({ code: fixture.code, message: fixture.error }));
    } else {
      expect(result.errors).toEqual([]);
    }
  });
}
