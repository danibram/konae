import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { expectedOutcome } from "../kernel/refusal-cases";
import { checkModuleChange, checkModuleRequirements, moduleCheckOrder, type ModuleCheck } from "./module-state";

type ModuleCase = { case: string; error: string | null; code?: string } & (
  | ModuleCheck
  | { rule: "requirements"; modules: Record<string, { on: boolean }> }
  | { rule: "release-order"; order: string[] }
);

const cases: ModuleCase[] = JSON.parse(readFileSync(new URL("../../kernel-rs/kernel/src/module-cases.json", import.meta.url), "utf8"));

test("the release order matches the Kernel's shared case", () => {
  const orders = cases.filter(item => item.rule === "release-order").map(item => item.order);
  expect(orders).toEqual([moduleCheckOrder]);
});

for (const item of cases) {
  if (item.rule === "release-order") continue;
  test(`module-cases.json: ${item.case}`, () => {
    const outcome = item.rule === "requirements" ? checkModuleRequirements(item.modules) : checkModuleChange(item);
    expect(outcome).toEqual(expectedOutcome(item));
  });
}

test("a misspelled rule in a success case cannot pass silently", () => {
  const input = JSON.parse('{"rule":"requries","module":"http","required":"actions","requiredState":{"on":true}}');
  expect(() => checkModuleChange(input)).toThrow("Unknown module rule requries.");
});
