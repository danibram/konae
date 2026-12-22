import { describe, expect, test } from "bun:test";
import { listTitles, missingNeeds, neededBy } from "./module-needs";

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

  test("names features by their titles", () => {
    expect(listTitles(["auth"])).toBe("App accounts");
    expect(listTitles(["auth", "files"])).toBe("App accounts and File storage");
  });
});
