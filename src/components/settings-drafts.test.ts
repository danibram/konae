import { describe, expect, test } from "bun:test";
import { draftedSections, readSettingsDraft, setSettingsDraft } from "./settings-drafts";

describe("unsaved settings", () => {
  test("stay with their app and section until they are saved or discarded", () => {
    setSettingsDraft("app_one", "features", "files", { fileAccess: "app-users" });
    setSettingsDraft("app_one", "general", "name", "Book club");
    setSettingsDraft("app_two", "general", "name", "Choir");
    expect(draftedSections("app_one")).toBe("features general");
    expect(readSettingsDraft<string>("app_two", "general", "name")).toBe("Choir");

    setSettingsDraft("app_one", "features", "files", undefined);
    expect(draftedSections("app_one")).toBe("general");
    setSettingsDraft("app_one", "general", "name", undefined);
    setSettingsDraft("app_two", "general", "name", undefined);
    expect(draftedSections("app_one")).toBe("");
  });
});
