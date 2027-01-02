import { expect, test } from "bun:test";
import { hashForPlace, placeFromHash } from "./editor-place";

test("a tab or a Settings section survives the trip through the address", () => {
  expect(placeFromHash(hashForPlace("settings", "users"))).toEqual({ panel: "settings", section: "users" });
  expect(placeFromHash("#settings/sign-in")).toEqual({ panel: "settings", section: "users" });
  expect(placeFromHash(hashForPlace("data", "general"))).toEqual({ panel: "data" });
});

test("Preview and an unknown address add nothing", () => {
  expect(hashForPlace("preview", "general")).toBe("");
  expect(placeFromHash("#nothing")).toBeNull();
  expect(placeFromHash("#settings/nothing")).toEqual({ panel: "settings" });
});
