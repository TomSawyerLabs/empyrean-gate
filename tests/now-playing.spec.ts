// The top bar's now-playing chip (plans/now-playing-patch.md): it always says
// what is on air, opens the patch on air in the editor even when another one
// is open there, and forks it: the copy goes on air in its place and opens.

import { expect, test, type Page } from "@playwright/test";

const chip = (page: Page) => page.locator(".topbar > .now-chip");

/** Open a copy of the mock's built-in, put it on air, and go back to Live. */
async function patchOnAir(page: Page) {
  await page.goto("/#patch");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  await page.locator(".patch-browser .browser-item", { hasText: "Mock Noise" }).click();
  await page.locator(".patch-lock-chip").click();
  await page.getByRole("button", { name: "Make a copy to edit" }).click();
  const activate = page.getByRole("button", { name: "▶ Activate" });
  await expect(activate).toBeEnabled({ timeout: 5_000 });
  await activate.click();
  await expect(page.getByRole("button", { name: "■ Deactivate" })).toBeVisible();
}

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 1400, height: 900 });
});

test("with the layer stack on air, the chip names the layers", async ({ page }) => {
  await page.goto("/#live");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  await expect(chip(page)).toHaveClass(/layers/);
  await expect(chip(page)).toContainText("Layers");
  // Nothing to open or fork: a label, not a button.
  await expect(page.locator(".topbar > button.now-chip")).toHaveCount(0);
});

test("the chip opens the patch on air, even with another one open", async ({ page }) => {
  await patchOnAir(page);
  await page.locator(".topbar nav button", { hasText: "Live" }).click();
  await expect(chip(page)).toContainText("Patch");
  await expect(chip(page)).toContainText("Mock Noise");

  // Somewhere else in the editor first.
  await page.locator(".topbar nav button", { hasText: "Patch" }).click();
  await page.getByRole("button", { name: "＋ New" }).click();
  await expect(page.getByLabel("Patch name")).not.toHaveValue("Mock Noise");

  await chip(page).click();
  const card = page.locator(".now-card");
  await card.getByRole("button", { name: "Open in editor" }).click();
  await expect(card).toHaveCount(0);
  await expect(page.getByLabel("Patch name")).toHaveValue("Mock Noise");
  await expect(page.getByRole("button", { name: "■ Deactivate" })).toBeVisible();
});

test("fork & edit live puts a copy on air and opens it", async ({ page }) => {
  await patchOnAir(page);
  await page.locator(".topbar nav button", { hasText: "Live" }).click();

  await chip(page).click();
  await page.locator(".now-card").getByRole("button", { name: /Fork & edit live/ }).click();

  await expect(page).toHaveURL(/#patch$/);
  await expect(page.getByLabel("Patch name")).toHaveValue("Mock Noise (fork)");
  await expect(page.getByRole("button", { name: "■ Deactivate" })).toBeVisible();
  await expect(chip(page)).toContainText("Mock Noise (fork)");

  // The editor's own Fork does the same for the patch on air.
  await page.getByRole("button", { name: /^Fork: put a copy on air/ }).click();
  await expect(page.getByLabel("Patch name")).toHaveValue("Mock Noise (fork 2)");
  await expect(chip(page)).toContainText("Mock Noise (fork 2)");
});
