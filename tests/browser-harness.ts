import type { Browser, BrowserType } from "playwright";

type Driver = {
  playwright: { chromium: BrowserType };
  stop(): Promise<void>;
};

export function testPages() {
  let driver: Driver | undefined;
  let browser: Browser | undefined;
  let launch: Promise<Browser> | undefined;

  async function launchChromium() {
    // Bun 1.3.11 can close the second Chromium DevTools pipe during garbage collection.
    // Give each launch its own Playwright driver process.
    const { oop } = require("playwright-core/lib/coreBundle");
    const instance: Driver = await oop.start();
    driver = instance;
    browser = await instance.playwright.chromium.launch({ executablePath: process.env.KONAE_TEST_CHROMIUM });
    return browser;
  }

  return {
    async newPage() {
      launch ??= launchChromium();
      const instance = await launch;
      return instance.newPage();
    },
    async close() {
      try {
        await browser?.close();
      } finally {
        await driver?.stop();
      }
    },
  };
}
