import { expect, test } from "bun:test";
import { sameJson } from "./same-json";

test("objects are equal whatever order their keys come in, and arrays keep theirs", () => {
  expect(sameJson({ mode: "invitation", allowlist: [] }, { allowlist: [], mode: "invitation" })).toBe(true);
  expect(sameJson({ mode: "open", allowlist: [] }, { allowlist: [], mode: "closed" })).toBe(false);
  expect(sameJson(["a", "b"], ["b", "a"])).toBe(false);
  expect(sameJson({ a: undefined }, { b: undefined })).toBe(false);
  expect(sameJson([], {})).toBe(false);
});
