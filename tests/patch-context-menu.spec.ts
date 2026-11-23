// Right-click on the canvas (asked for 2026-11-23: "right click options on
// graph nodes like duplicate"): a node offers Duplicate, Minimize, Disconnect
// wires and Delete; empty canvas offers Arrange and Fit. Each pick is one undo
// step, and the browser's own menu never shows over the graph.

import { expect, test, type Page } from "@playwright/test";

async function newPatch(page: Page) {
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.goto("/#patch");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  await page.getByRole("button", { name: "＋ New" }).click();
  await expect(page.locator(".react-flow__node")).toHaveCount(2);
}

const nodes = (page: Page) => page.locator(".react-flow__node");
const menu = (page: Page) => page.getByRole("menu");
const item = (page: Page, name: string) => menu(page).getByRole("menuitem", { name });
const source = (page: Page) => page.locator('.react-flow__node[data-id="n1"] .pnode-head');

test("a node's menu duplicates, minimizes, disconnects and deletes it", async ({ page }) => {
  await newPatch(page);
  await source(page).click({ button: "right" });
  await expect(menu(page)).toBeVisible();
  // The right-clicked node is the selection the menu acts on.
  await expect(page.locator('.react-flow__node[data-id="n1"]')).toHaveClass(/selected/);

  await item(page, "Duplicate").click();
  await expect(menu(page)).toHaveCount(0);
  await expect(nodes(page)).toHaveCount(3);

  await source(page).click({ button: "right" });
  await item(page, "Minimize").click();
  await source(page).click({ button: "right" });
  await expect(item(page, "Expand")).toBeVisible();
  await item(page, "Expand").click();

  await expect(page.locator(".react-flow__edge")).toHaveCount(1);
  await source(page).click({ button: "right" });
  await item(page, "Disconnect wires").click();
  await expect(page.locator(".react-flow__edge")).toHaveCount(0);
  await page.getByRole("button", { name: "↶ Undo" }).click();
  await expect(page.locator(".react-flow__edge")).toHaveCount(1);

  await source(page).click({ button: "right" });
  await item(page, "Delete").click();
  await expect(nodes(page)).toHaveCount(2);
  await expect(page.locator('.react-flow__node[data-id="n1"]')).toHaveCount(0);
  await page.getByRole("button", { name: "↶ Undo" }).click();
  await expect(nodes(page)).toHaveCount(3);
});

test("the Output can't be duplicated or deleted from its menu", async ({ page }) => {
  await newPatch(page);
  await page.locator(".react-flow__node", { hasText: "Output" }).locator(".pnode-head").click({ button: "right" });
  await expect(item(page, "Duplicate")).toBeDisabled();
  await expect(item(page, "Delete")).toBeDisabled();
  await page.keyboard.press("Escape");
  await expect(menu(page)).toHaveCount(0);
});

test("empty canvas offers Arrange, and a press elsewhere closes the menu", async ({ page }) => {
  await newPatch(page);
  await page.locator(".palette-item", { hasText: "Noise" }).click();
  await page.locator(".palette-item", { hasText: "Noise" }).click();
  await expect(nodes(page)).toHaveCount(4);
  const pane = page.locator(".react-flow__pane");
  const box = (await pane.boundingBox())!;
  // Low on the canvas, clear of the zoom controls and the globals card.
  const corner = { x: box.x + box.width / 2, y: box.y + box.height - 20 };
  const spots = () =>
    nodes(page).evaluateAll((els) => els.map((el) => (el as HTMLElement).style.transform).sort().join("|"));
  const before = await spots();

  await page.mouse.click(corner.x, corner.y, { button: "right" });
  await expect(item(page, "Arrange graph")).toBeVisible();
  // It stays on the canvas even when opened at its edge.
  const m = (await menu(page).boundingBox())!;
  expect(m.y + m.height).toBeLessThanOrEqual(box.y + box.height);
  await page.mouse.click(box.x + box.width / 2, box.y + 30);
  await expect(menu(page)).toHaveCount(0);

  await page.mouse.click(corner.x, corner.y, { button: "right" });
  await item(page, "Arrange graph").click();
  await page.waitForTimeout(500);
  expect(await spots()).not.toBe(before);
});
