import { expect, test } from "@playwright/test";

test("Ringfall exposes complete touch controls and sends immediate commands", async ({ page }) => {
  const clientId = `ringfall-${Date.now()}`;
  const sent: string[] = [];
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: {
      game: {
        active: "radial_tetris",
        summary: "Ringfall · Dot falling · Domino next · 3 rings",
        species: 6,
        effects_overlay: false,
        from_floor: false,
        blocked_by_show: null,
      },
    },
  });

  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });

  const card = page.locator(".games-card", { hasText: "Ringfall" });
  await expect(card).toHaveClass(/active/);
  await expect(card.getByRole("button", { name: "Stop" })).toBeVisible();
  await expect(page.getByText("Frequent gap fillers")).toBeVisible();

  const controls = page.getByRole("group", { name: "Ringfall controls" });
  await expect(controls.getByRole("button")).toHaveCount(5);

  const canvas = page.locator(".ringfall-canvas-wrap canvas");
  const box = await canvas.boundingBox();
  expect(box).not.toBeNull();
  await page.mouse.click(box!.x + box!.width * 0.85, box!.y + box!.height * 0.5);
  await controls.getByRole("button", { name: /Hard drop/ }).click();
  await expect.poll(() => sent.some((message) => message.includes('"game_input"'))).toBe(true);
  await expect.poll(() => sent.some((message) => message.includes('"hard_drop"'))).toBe(true);
  const aimIndex = sent.findIndex((message) => message.includes('"game_input"'));
  const dropIndex = sent.findIndex((message) => message.includes('"hard_drop"'));
  expect(aimIndex).toBeLessThan(dropIndex);

  await controls.getByRole("button", { name: /Rotate piece/ }).click();
  await expect.poll(() => sent.some((message) =>
    message.includes('"game_command"') && message.includes('"rotate_clockwise"'),
  )).toBe(true);

  for (const button of await controls.getByRole("button").all()) {
    const box = await button.boundingBox();
    expect(box?.height).toBeGreaterThanOrEqual(48);
  }
});

test("the Games tab keeps hidden games under a key-holders label, startable by the operator", async ({ page }) => {
  const sent: string[] = [];
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });

  const card = page.locator(".games-card.hidden-game", { hasText: "Perimeter" });
  await expect(card).toBeVisible();
  await expect(card.locator(".games-hidden-badge")).toContainText("key holders");
  await expect(page.locator(".games-hidden-label")).toContainText("Secret keys");
  // Open games come first, then the hidden ones; the DOOM easter egg's card
  // (plans/doom.md) and Bad Apple's (plans/bad-apple.md) trail them all.
  await expect(page.locator(".games-card.hidden-game")).toHaveCount(2);
  await expect(page.locator(".games-card.hidden-game").last()).toContainText("Gathering");
  await expect(page.locator(".games-card").nth(-2)).toContainText("DOOM");
  await expect(page.locator(".games-card").last()).toContainText("Bad Apple!!");
  await expect(page.locator(".games-card.hidden-game", { hasText: "Gathering" }).locator(".games-hidden-badge")).toContainText("key holders");
  await card.getByRole("button", { name: "Start" }).click();
  await expect.poll(() => sent.some((m) => m.includes('"set_game_mode"') && m.includes('"perimeter"'))).toBe(true);
  // And it opens with its own truck count.
  await expect.poll(() => sent.some((m) => m.includes('"set_game_config"') && m.includes('"species":5'))).toBe(true);
});

test("Ringfall keyboard controls map to move, rotate, and drop commands", async ({ page }) => {
  const clientId = `ringfall-keys-${Date.now()}`;
  const sent: string[] = [];
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: { game: { active: "radial_tetris", summary: "Ringfall", species: 4, effects_overlay: false, from_floor: false, blocked_by_show: null } },
  });
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });

  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("Space");
  await expect.poll(() => sent.filter((message) => message.includes('"game_command"')).length).toBeGreaterThanOrEqual(3);
  expect(sent.some((message) => message.includes('"move_counter_clockwise"'))).toBe(true);
  expect(sent.some((message) => message.includes('"rotate_clockwise"'))).toBe(true);
  expect(sent.some((message) => message.includes('"hard_drop"'))).toBe(true);
});

// The classic-games set (plans/classic-games.md).

test("the five classics each have an open card that starts with its own count", async ({ page }) => {
  const sent: string[] = [];
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  for (const name of ["Rimfire", "Echo", "Spacewar", "Trails", "Rally"]) {
    const card = page.locator(".games-card:not(.hidden-game)", { hasText: name });
    await expect(card, name).toBeVisible();
    await expect(card.getByRole("button", { name: "Start" })).toBeVisible();
  }
  await page.locator(".games-card", { hasText: "Rimfire" }).getByRole("button", { name: "Start" }).click();
  await expect.poll(() => sent.some((m) => m.includes('"set_game_mode"') && m.includes('"rimfire"'))).toBe(true);
  await expect.poll(() => sent.some((m) => m.includes('"set_game_config"') && m.includes('"species":4'))).toBe(true);
});

test("Spacewar's buttons act for the chosen color, by touch and by keyboard", async ({ page }) => {
  const clientId = `spacewar-${Date.now()}`;
  const sent: string[] = [];
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: { game: { active: "spacewar", summary: "no kills yet · 0 fell into the star", species: 4, effects_overlay: false, from_floor: false, blocked_by_show: null } },
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });

  await expect(page.locator(".games-chip")).toHaveCount(4);
  await page.locator(".games-chip").nth(2).click();
  const controls = page.getByRole("group", { name: "Game controls" });
  await expect(controls.getByRole("button")).toHaveCount(2);
  await controls.getByRole("button", { name: "Fire" }).click();
  await expect.poll(() => sent.some((m) => m.includes('"game_command"') && m.includes('"fire"') && m.includes('"species":2'))).toBe(true);
  // One press is one torpedo: the touch-down sends it, the click doesn't again.
  expect(sent.filter((m) => m.includes('"fire"')).length).toBe(1);
  await page.locator("body").click({ position: { x: 5, y: 5 } });
  await page.keyboard.press("h");
  await expect.poll(() => sent.some((m) => m.includes('"hyperspace"') && m.includes('"species":2'))).toBe(true);
  for (const button of await controls.getByRole("button").all()) {
    expect((await button.boundingBox())?.height).toBeGreaterThanOrEqual(48);
  }
});

test("Echo is played by tapping wedges: no chips, its own join line", async ({ page }) => {
  const clientId = `echo-${Date.now()}`;
  const sent: string[] = [];
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: { game: { active: "echo", summary: "your turn — 0 of 3 · pattern 3 · best 5", species: 4, effects_overlay: false, from_floor: false, blocked_by_show: null } },
  });
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });

  await expect(page.locator(".games-chip")).toHaveCount(0);
  await expect(page.locator(".games-join")).toContainText("tap the wedges back in order");
  await expect(page.getByRole("group", { name: "Game controls" })).toHaveCount(0);
  const canvas = page.locator(".games-canvas-wrap canvas");
  const box = (await canvas.boundingBox())!;
  await page.mouse.click(box.x + box.width * 0.8, box.y + box.height * 0.3);
  await expect.poll(() => sent.some((m) => m.includes('"game_input"'))).toBe(true);
});

// Bad Apple!! (plans/bad-apple.md): its own card, Gate machine only.

test("Bad Apple's card says what the decks are doing, starts it, and sets how it looks", async ({ page }) => {
  const clientId = `bad-apple-${Date.now()}`;
  const sent: string[] = [];
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: {
      bad_apple: {
        video: { title: "Bad Apple!! PV", frames: 6572, fps: 30, duration_secs: 219.07, bytes: 14_200_000 },
        error: null,
        deck: 2,
        dismissed: true,
        playing: null,
        audio: true,
        job: null,
        job_error: null,
      },
    },
  });
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });

  const card = page.locator(".games-card-bad-apple");
  await expect(card).toContainText("Bad Apple!! PV");
  await expect(card).toContainText("6,572 frames at 30 fps");
  await expect(card).toContainText("Stopped while deck 2 plays it · it follows decks again once no deck is on the track");

  await card.getByRole("button", { name: "Start" }).click();
  await expect.poll(() => sent.some((m) => m.includes('"set_game_mode"') && m.includes('"bad_apple"'))).toBe(true);

  await card.getByRole("radio", { name: "Flat" }).click();
  await expect.poll(() => sent.some((m) => m.includes('"set_config"') && m.includes('"mapping":"flat"'))).toBe(true);
  await card.getByRole("radio", { name: "Amber" }).click();
  await expect.poll(() => sent.some((m) => m.includes('"set_config"') && m.includes('"hue":0.08'))).toBe(true);
  // React Aria keeps the switch's input visually hidden: press its label.
  await card.getByText("Follow CDJs", { exact: true }).click();
  await expect(card.getByRole("switch", { name: "Follow CDJs" })).not.toBeChecked();
  await expect.poll(() => sent.some((m) => m.includes('"set_config"') && m.includes('"follow_dj_link":false'))).toBe(true);

  // Removing asks inline first.
  await card.getByRole("button", { name: "Remove" }).click();
  await expect(card).toContainText("Remove the video?");
  await card.getByRole("button", { name: "Keep" }).click();
  await expect(card).not.toContainText("Remove the video?");
});

test("Bad Apple can't start with nothing imported", async ({ page }) => {
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  const card = page.locator(".games-card-bad-apple");
  await expect(card).toContainText("No video yet");
  await expect(card.getByRole("button", { name: "Start" })).toBeDisabled();
});

test("Bad Apple shows how far the Gate is with fetching it, and can stop", async ({ page }) => {
  const clientId = `bad-apple-job-${Date.now()}`;
  const sent: string[] = [];
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  await page.route("**/bad-apple/cancel", (route) => {
    sent.push("cancel");
    return route.fulfill({ status: 204 });
  });
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: {
      bad_apple: {
        video: null,
        error: null,
        deck: null,
        dismissed: false,
        playing: null,
        audio: false,
        job: { stage: "converting", fraction: 0.4 },
        job_error: null,
      },
    },
  });
  await page.goto("/#games");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  const card = page.locator(".games-card-bad-apple");
  await expect(card.getByRole("progressbar")).toContainText("Converting · 40%");
  await card.getByRole("button", { name: "Cancel" }).click();
  await expect.poll(() => sent.includes("cancel")).toBe(true);
});

// The secret page: anyone may start it, and their phone plays the song.

test("typing the secret code anywhere lands on the Bad Apple page", async ({ page }) => {
  await page.goto("/#live");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  await page.keyboard.type("badapple");
  await expect.poll(() => page.evaluate(() => location.hash)).toBe("#badapple");
  await expect(page.getByRole("heading", { name: "Bad Apple!!" })).toBeVisible();
  // Nothing on this Gate yet: nothing to play.
  await expect(page.getByText("Bad Apple!! isn't on this Gate right now.")).toBeVisible();
  await expect(page.getByRole("button", { name: "▶ Play" })).toBeDisabled();
});

test("Play on the secret page starts Bad Apple and the phone's audio drives it", async ({ page }) => {
  const clientId = `bad-apple-secret-${Date.now()}`;
  const sent: string[] = [];
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  page.on("websocket", (socket) => socket.on("framesent", (frame) => {
    if (typeof frame.payload === "string") sent.push(frame.payload);
  }));
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: {
      bad_apple: {
        video: { title: "Bad Apple!! PV", frames: 6572, fps: 30, duration_secs: 219.07, bytes: 14_200_000 },
        error: null,
        deck: null,
        dismissed: false,
        playing: null,
        audio: true,
        job: null,
        job_error: null,
      },
    },
  });
  await page.goto("/#badapple");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  await expect(page.getByText("Your phone plays the song; the array follows it.")).toBeVisible();
  await page.getByRole("button", { name: "▶ Play" }).click();

  const start = () => sent.find((m) => m.includes('"set_game_mode"') && m.includes('"bad_apple"'));
  await expect.poll(start).toBeTruthy();
  expect(JSON.parse(start()!)).toMatchObject({ claim: true });
  await expect.poll(() => sent.filter((m) => m.includes('"bad_apple_clock"')).length).toBeGreaterThan(1);
  const report = JSON.parse(sent.filter((m) => m.includes('"bad_apple_clock"')).at(-1)!);
  expect(report.playing).toBe(true);
  expect(report.position_ms).toBeGreaterThanOrEqual(0);

  // The Gate says it's on: the array shows, and the song keeps going.
  const game = (active: string | null) => ({
    active,
    summary: active ? "Bad Apple!! · 0:01 of 3:39" : "",
    species: 5,
    effects_overlay: false,
    from_floor: false,
    blocked_by_show: null,
  });
  await page.request.post(`/mock/status?client=${clientId}`, { data: { game: game("bad_apple") } });
  await expect(page.locator(".bad-apple-page canvas")).toBeVisible();
  await expect(page.getByRole("button", { name: "■ Stop" })).toBeVisible();

  // Stop gives the array back.
  await page.getByRole("button", { name: "■ Stop" }).click();
  await expect.poll(() => sent.some((m) => m.includes('"set_game_mode"') && m.includes('"game":null'))).toBe(true);
});

test("the secret page goes quiet when the run it started ends", async ({ page }) => {
  const clientId = `bad-apple-end-${Date.now()}`;
  await page.addInitScript((id) => localStorage.setItem("empyrean-client-id", id), clientId);
  const game = (active: string | null) => ({
    active,
    summary: "",
    species: 5,
    effects_overlay: false,
    from_floor: false,
    blocked_by_show: null,
  });
  await page.request.post(`/mock/status?client=${clientId}`, {
    data: {
      bad_apple: {
        video: { title: "Bad Apple!! PV", frames: 6572, fps: 30, duration_secs: 219.07, bytes: 14_200_000 },
        error: null,
        deck: null,
        dismissed: false,
        playing: null,
        audio: true,
        job: null,
        job_error: null,
      },
    },
  });
  await page.goto("/#badapple");
  await page.locator('.app[data-connected="yes"]').waitFor({ state: "attached" });
  await page.getByRole("button", { name: "▶ Play" }).click();
  await expect(page.getByRole("button", { name: "■ Stop" })).toBeVisible();
  await page.request.post(`/mock/status?client=${clientId}`, { data: { game: game("bad_apple") } });
  await expect(page.locator(".bad-apple-page canvas")).toBeVisible();
  // The operator stopped it (or the video ended).
  await page.request.post(`/mock/status?client=${clientId}`, { data: { game: game(null) } });
  await expect(page.getByRole("button", { name: "▶ Play" })).toBeEnabled();
});
