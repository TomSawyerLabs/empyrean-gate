// "Why dark?" against the mock backend's dark scenarios (scripts/mock-backend.ts):
// the top-bar button, the verdict, the "went dark" cause, and a one-tap fix.

import { expect, test, type Page } from "@playwright/test";

async function openAs(page: Page, scenario: string) {
  const clientId = `why-dark-${scenario}-${test.info().project.name}`;
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  const set = await page.request.post(`/mock/dark?client=${clientId}`, { data: { scenario } });
  expect(set.ok()).toBe(true);
  const sent: string[] = [];
  page.on("websocket", (socket) =>
    socket.on("framesent", (frame) => {
      if (typeof frame.payload === "string") sent.push(frame.payload);
    }),
  );
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.goto("/#live");
  await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
  return sent;
}

test("output turned off: the verdict, who did it, and the fix", async ({ page }) => {
  const sent = await openAs(page, "output_off");
  const button = page.locator(".why-dark-btn");
  await expect(button).toHaveClass(/is-dark/);
  await button.click();

  const dialog = page.getByRole("dialog", { name: "Why are the lights dark?" });
  await expect(dialog.locator(".why-dark-verdict")).toContainText("sACN output is off");
  await expect(dialog.locator(".why-dark-drop")).toContainText("Layout test turned sACN output off");
  await expect(dialog.locator(".why-dark-events li.cause")).toContainText("Layout test");

  await dialog.locator(".why-dark-verdict").getByRole("button", { name: "Turn output on" }).click();
  await expect
    .poll(() => sent.some((f) => f.includes('"type":"set_sacn_enabled"') && f.includes('"enabled":true')))
    .toBe(true);
});

test("a follower is on standby, not dark", async ({ page }) => {
  await openAs(page, "follower");
  await expect(page.locator(".why-dark-btn")).toHaveClass(/is-standby/);
  await page.locator(".why-dark-btn").click();
  await expect(page.locator(".why-dark-verdict")).toContainText("the leader is the one transmitting");
});

test("a lit rig says so and Escape closes the panel", async ({ page }) => {
  await openAs(page, "lit");
  await page.locator(".why-dark-btn").click();
  await expect(page.locator(".why-dark-verdict")).toContainText("Lit:");
  await page.keyboard.press("Escape");
  await expect(page.locator(".why-dark-modal")).toHaveCount(0);
});
