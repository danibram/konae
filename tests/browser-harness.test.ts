import { expect, test } from "bun:test";
import { testPages } from "./browser-harness";

test("the second Chromium process still responds after garbage collection", async () => {
  const first = testPages();
  try {
    const page = await first.newPage();
    await page.context().addCookies([{ name: "owner", value: "first", url: "http://localhost" }]);
  } finally {
    await first.close();
  }

  const second = testPages();
  try {
    const page = await second.newPage();
    Bun.gc(true);
    await page.setContent("<main>Ready</main>");
    expect(await page.locator("main").textContent()).toBe("Ready");
    expect(await page.context().cookies()).toEqual([]);
  } finally {
    await second.close();
  }
});
