import { describe, expect, test } from "bun:test";
import { McpError } from "../mcp/client";
import { listTitles, missingNeeds, moduleRefusal, neededBy } from "./module-needs";

describe("what a feature needs", () => {
  test("lists what is off in the order the Kernel accepts it", () => {
    expect(missingNeeds("ocr", {})).toEqual(["auth", "files"]);
    expect(missingNeeds("ocr", { auth: { on: true } })).toEqual(["files"]);
    expect(missingNeeds("ocr", { auth: { on: true }, files: { on: true } })).toEqual([]);
    expect(missingNeeds("documents", { auth: { on: true } })).toEqual(["actions"]);
  });

  test("lists the features that keep another one on", () => {
    expect(neededBy("files", { ocr: { on: true } })).toEqual(["ocr"]);
    expect(neededBy("files", { ocr: { on: false } })).toEqual([]);
  });

  test("says which feature is off by its title and where to turn it on", () => {
    expect(moduleRefusal(new McpError("Module http is off. Turn it on with module_set."))).toBe("Incoming routes is off. Turn it on in Settings > Features.");
    expect(moduleRefusal(new McpError("Module auth is off."))).toContain("Settings > Access > Users");
    expect(moduleRefusal(new McpError("Another refusal."))).toBeNull();
  });

  test("names features by their titles", () => {
    expect(listTitles(["auth"])).toBe("App accounts");
    expect(listTitles(["auth", "files"])).toBe("App accounts and File storage");
  });
});
