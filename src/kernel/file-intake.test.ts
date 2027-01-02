import { describe, expect, test } from "bun:test";
import cases from "../../kernel-rs/kernel/src/file-intake-cases.json";
import initSqlJs from "sql.js";
import { createCapsuleValidator } from "../agent/gate";
import { parseFileIntake } from "./file-intake";
import ftpsCases from "../../kernel-rs/kernel/src/ftps-cases.json";
import { validateFtpsDeclaration } from "./ftps";

function intakeSource(item: { value?: unknown; raw?: string; paddedBytes?: number }) {
  const raw = item.raw ?? JSON.stringify(item.value);
  return raw.padEnd(item.paddedBytes ?? raw.length);
}

describe("file intake declaration shared cases", () => {
  for (const item of cases) {
    test(item.case, () => {
      if (item.valid) expect(() => parseFileIntake(intakeSource(item))).not.toThrow();
      else expect(() => parseFileIntake(intakeSource(item))).toThrow("message" in item ? item.message : undefined);
    });
  }
});

test("the Validation Gate uses the shared declaration cases", async () => {
  const gate = createCapsuleValidator(() => initSqlJs());
  for (const item of cases) {
    const result = await gate.validate({
      "index.html": "<!doctype html><title>Intake</title>",
      "schema.sql": "CREATE TABLE IF NOT EXISTS arrivals(id INTEGER PRIMARY KEY);",
      "files.json": JSON.stringify({ version: 1, destinations: { nas: { upload: "nas.folder", read: "nas.folder", retain: true } } }),
      "actions.json": JSON.stringify({ version: 1, actions: {
        "nas.folder": { kind: "query", access: "authenticated", statement: "SELECT ?1 AS folder LIMIT 1", bindings: [{ source: "actor", field: "id" }] },
        "nas.record": { kind: "mutation", access: "scheduled", statement: "INSERT INTO arrivals DEFAULT VALUES", bindings: [] },
      } }),
      "functions/read.ts": "export function handle() { return new Response(); }",
      "functions.json": JSON.stringify({
        version: 1, functions: { parse: { entry: "functions/read.ts", access: "scheduled" } },
      }),
      "file-intake.json": intakeSource(item),
    }, { state: "absent" }, { modules: { auth: { on: true }, files: { on: true }, actions: { on: true }, functions: { on: true }, "file-intake": { on: true } } });
    expect(result.errors.some((error) => error.message.includes("file-intake.json") || error.message.includes("File intake")), item.case).toBe(!item.valid);
    if ("message" in item) expect(result.errors.map(({ message }) => message)).toContain(item.message);
  }
});

test("the Validation Gate refuses action effects on a File intake consumer", async () => {
  const gate = createCapsuleValidator(() => initSqlJs());
  const result = await gate.validate({
    "index.html": "<!doctype html><title>Intake</title>",
    "schema.sql": "CREATE TABLE IF NOT EXISTS received (id TEXT PRIMARY KEY);",
    "actions.json": JSON.stringify({ version: 1, actions: {
      "files.record": {
        kind: "mutation", access: "anonymous", statement: "DELETE FROM received WHERE id = ?1",
        bindings: [{ source: "input", key: "versionId", type: "string" }], guard: "No file received.",
      },
    } }),
    "file-intake.json": JSON.stringify({
      version: 1, sources: [{ id: "camera", version: 1 }],
      consumers: [{ id: "index", source: "camera", action: "files.record" }],
    }) }, { state: "absent" }, { modules: { actions: { on: true }, "file-intake": { on: true } } });
  expect(result.errors.map(({ message }) => message)).toContain(
    "File intake consumer index action cannot declare guard, issue, notify or signal.");
});

test("the Validation Gate admits OCR for a device Intake Function and refuses it as a cron target", async () => {
  const gate = createCapsuleValidator(() => initSqlJs());
  const files = {
    "index.html": "<!doctype html><title>Intake</title>",
    "schema.sql": "",
    "actions.json": JSON.stringify({ version: 1, actions: {} }),
    "functions/read.ts": "export function handle() { return new Response(); }",
    "functions.json": JSON.stringify({
      version: 1, functions: { read: { entry: "functions/read.ts", access: "scheduled", operations: ["ocr.scan"] } },
    }),
    "file-intake.json": JSON.stringify({
      version: 1, sources: [], consumers: [{ id: "read", source: "ftps:scanner", function: "read" }],
    }), "ftp.json": JSON.stringify({ version: 1, destinations: { scanner: { kind: "device" } } }) };
  const facts = { modules: { actions: { on: true }, functions: { on: true }, ocr: { on: true }, "file-intake": { on: true } } };
  const withoutRows = { state: "absent" } as const;
  expect((await gate.validate(files, withoutRows, facts)).errors).toEqual([]);
  const wrongDestination = await gate.validate({
...files, "ftp.json": JSON.stringify({ version: 1, destinations: { other: { kind: "device" } } }) }, withoutRows, facts);
  expect(wrongDestination.errors.map((error) => error.message)).toContain(
    "File intake consumer read must name an FTPS device destination. Check scanner.");
  const missingFunction = await gate.validate({
...files, "functions.json": JSON.stringify({ version: 1, functions: {} }) }, withoutRows, facts);
  expect(missingFunction.errors.map((error) => error.message)).toContain(
    "File intake consumer read must name a Function with access scheduled in functions.json. Check read.");
  const cron = await gate.validate({
...files, "crons.json": JSON.stringify({ version: 1, crons: { nightly: { cron: "0 0 * * *", function: "read" } } }) }, withoutRows, facts);
  expect(cron.errors[0]).toMatchObject({
    code: "cron.target-invalid", message: "Cron nightly cannot invoke Function read because it declares Intake operations." });
});

describe("FTPS declaration shared cases", () => {
  for (const item of ftpsCases) {
    test(item.case, () => {
      if (item.valid) expect(() => validateFtpsDeclaration(item.value)).not.toThrow();
      else expect(() => validateFtpsDeclaration(item.value)).toThrow(item.error);
    });
  }
});

test("the Validation Gate requires auth and files only for member destinations", async () => {
  const gate = createCapsuleValidator(() => initSqlJs());
  const files = { "index.html": "<!doctype html><title>FTPS</title>", "schema.sql": "", "ftp.json": JSON.stringify({ version: 1, destinations: { photos: { kind: "member" } } }) };
  const off = await gate.validate(files, { state: "absent" }, { modules: { auth: { on: true }, files: { on: false } } });
  expect(off.errors[0]?.message).toContain("Module files is off.");
  const authOff = await gate.validate(files, { state: "absent" }, { modules: { auth: { on: false }, files: { on: true } } });
  expect(authOff.errors[0]?.message).toContain("Module files requires auth, which is off.");
  const device = await gate.validate({ ...files, "ftp.json": JSON.stringify({ version: 1, destinations: { meters: { kind: "device", folder: "readings" } } }) }, { state: "absent" }, { modules: { auth: { on: false }, files: { on: false }, actions: { on: false }, "file-intake": { on: false } } });
  expect(device.errors.some((error) => error.message.includes("Module files is off.") || error.message.includes("Module auth is off."))).toBe(false);
});

test("the Validation Gate applies every shared FTPS refusal", async () => {
  const gate = createCapsuleValidator(() => initSqlJs());
  for (const item of ftpsCases) {
    const result = await gate.validate({
      "index.html": "<!doctype html><title>FTPS</title>",
      "schema.sql": "", "ftp.json": intakeSource(item) }, { state: "absent" }, { modules: { auth: { on: true }, files: { on: true } } });
    const refusal = result.errors.find((error) => error.code === "ftps.invalid");
    if (item.valid) expect(refusal, item.case).toBeUndefined();
    else expect(refusal, item.case).toMatchObject({ code: item.code, message: item.error });
  }
});

test("FTPS defaults to TLS and preserves explicit transport policies", () => {
  const parsed = validateFtpsDeclaration({ version: 1, destinations: {
    existing: { kind: "device" }, legacy: { kind: "device", transport: "plain-allowed" } } });
  expect(parsed.destinations.existing.transport).toBe("tls-required");
  expect(parsed.destinations.legacy.transport).toBe("plain-allowed");
});

test("Files events require retention and a scheduled mutation", async () => {
  const gate = createCapsuleValidator(() => initSqlJs());
  for (const [retain, access, reason] of [
    [false, "scheduled", "a retained Files destination"],
    [true, "authenticated", "a scheduled Files action"],
  ] as const) {
    const result = await gate.validate({
      "index.html": "<!doctype html><title>Inbox</title>",
      "schema.sql": "CREATE TABLE IF NOT EXISTS arrivals(id INTEGER PRIMARY KEY);",
      "files.json": JSON.stringify({ version: 1, destinations: { nas: { upload: "nas.folder", read: "nas.folder", retain } } }),
      "actions.json": JSON.stringify({ version: 1, actions: {
        "nas.folder": { kind: "query", access: "authenticated", statement: "SELECT ?1 AS folder LIMIT 1", bindings: [{ source: "actor", field: "id" }] },
        "nas.record": { kind: "mutation", access, statement: "INSERT INTO arrivals DEFAULT VALUES", bindings: [] },
      } }),
      "file-intake.json": JSON.stringify({ version: 1, sources: [], consumers: [{ id: "inbox", source: "files:nas", action: "nas.record" }] }),
    }, { state: "absent" }, { modules: { auth: { on: true }, files: { on: true }, actions: { on: true }, "file-intake": { on: true } } });
    expect(result.errors.map(error => error.message)).toContain(`File intake consumer inbox requires ${reason}.`);
  }
});

test("Files processors can submit Markdown but cannot run a mutation themselves", async () => {
  const gate = createCapsuleValidator(() => initSqlJs());
  for (const actions of [[], ["nas.record"]]) {
    const result = await gate.validate({
      "index.html": "<!doctype html><title>Inbox</title>",
      "schema.sql": "CREATE TABLE IF NOT EXISTS arrivals(id INTEGER PRIMARY KEY);",
      "files.json": JSON.stringify({ version: 1, destinations: { nas: { upload: "nas.folder", read: "nas.folder", retain: true } } }),
      "actions.json": JSON.stringify({ version: 1, actions: {
        "nas.folder": { kind: "query", access: "authenticated", statement: "SELECT ?1 AS folder LIMIT 1", bindings: [{ source: "actor", field: "id" }] },
        "nas.record": { kind: "mutation", access: "scheduled", statement: "INSERT INTO arrivals DEFAULT VALUES", bindings: [] },
      } }),
      "functions/read.ts": "export function handle() { return Response.json({markdown:'sample',fields:{}}); }",
      "functions.json": JSON.stringify({ version: 1, functions: { read: {
        entry: "functions/read.ts", access: "scheduled", actions, operations: ["ocr.scan"],
      } } }),
      "file-intake.json": JSON.stringify({ version: 1, sources: [], consumers: [
        { id: "inbox", source: "files:nas", function: "read", publish: ["nas.record"] },
      ] }),
    }, { state: "absent" }, { modules: { auth: { on: true }, files: { on: true }, actions: { on: true },
      functions: { on: true }, ocr: { on: true }, "file-intake": { on: true } } });
    if (actions.length) expect(result.errors.map(error => error.message)).toContain("File intake consumer inbox may only compute a result with optional ocr.scan.");
    else expect(result.errors).toEqual([]);
  }
});
