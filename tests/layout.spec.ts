// The layout gate.
//
// CSS has no compile-time notion of "this doesn't fit", and the failure mode is
// nasty on a show surface: a control slides a few pixels past the edge, the whole
// app grows a scrollbar, and now a touch drag scrolls the page instead of drawing.
// This is the closest thing to a compile error we can get — it fails the build.
//
// Two rules, checked on every tab at every viewport in the matrix:
//
//   1. Nothing extends horizontally past the viewport, ever. Not the document,
//      not any individual element.
//   2. Nothing is silently clipped: a box that hides its overflow must be big
//      enough for what is inside it.
//
// Vertical scrolling is NOT a failure by itself — Settings is an explicitly
// scrolling surface, and so is Live below the 700px mobile breakpoint. See
// MUST_FIT_VERTICALLY.
//
// Anything deliberately parked offscreen must say so with `data-layout-exempt`.

import { expect, test } from "@playwright/test";

/**
 * Viewports that matter, not a survey. Each one is a real deployment.
 *
 * `mobile` marks the app's own <=700px breakpoint, where Live deliberately
 * becomes a scrolling column (canvas on top, control cards stacked below) and
 * the topbar sheds everything but Report and the corner-menu button — the tabs
 * and the rest of the actions move inside that menu. There, vertical scrolling
 * is the design, so only the horizontal rule applies.
 */
const VIEWPORTS = [
  { name: "show-display-1080p", width: 1920, height: 1080, mobile: false },
  { name: "desktop-default", width: 1400, height: 900, mobile: false },
  { name: "window-minimum", width: 900, height: 600, mobile: false },
  { name: "aux-window-square", width: 900, height: 900, mobile: false },
  { name: "ultrawide", width: 2560, height: 1080, mobile: false },
  { name: "ipad-landscape", width: 1180, height: 820, mobile: false },
  { name: "ipad-portrait", width: 820, height: 1180, mobile: false },
  { name: "phone-portrait", width: 390, height: 844, mobile: true },
];

// A tab with a sub-route (#settings/rig, #control/layers) is checked as its own page.
const TABS = [
  "live",
  "media",
  "control",
  "control/layers",
  "games",
  "diagnose",
  "settings/rig",
  "settings/sound",
  "settings/access",
  "settings/system",
] as const;

/// Tabs required to fit on screen with no scrolling at all.
///
/// Live is the performance surface: a scrollbar there means a touch drag scrolls
/// the page instead of playing the array, which is the bug that prompted this
/// gate in the first place. The aspect-adaptive layout keeps the whole surface
/// inside the window at every viewport here; where a control column runs out of
/// height it scrolls itself, which is a nested scroller and not the document.
const MUST_FIT_VERTICALLY = new Set<string>(["live"]);

interface Overflow {
  axis: "horizontal" | "vertical";
  element: string;
  detail: string;
}

async function overflows(
  page: import("@playwright/test").Page,
  requireVerticalFit: boolean,
): Promise<Overflow[]> {
  return page.evaluate((requireVerticalFit) => {
    const problems: Overflow[] = [];
    const root = document.documentElement;
    const vw = root.clientWidth;
    const vh = root.clientHeight;
    const SLACK = 1; // sub-pixel rounding at fractional device pixel ratios

    const describe = (el: Element): string => {
      const id = el.id ? `#${el.id}` : "";
      const cls =
        typeof el.className === "string" && el.className
          ? `.${el.className.trim().split(/\s+/).join(".")}`
          : "";
      return `${el.tagName.toLowerCase()}${id}${cls}`;
    };

    if (root.scrollWidth > vw + SLACK) {
      problems.push({
        axis: "horizontal",
        element: "document",
        detail: `scrollWidth ${root.scrollWidth} > viewport ${vw}`,
      });
    }
    if (requireVerticalFit && root.scrollHeight > vh + SLACK) {
      problems.push({
        axis: "vertical",
        element: "document",
        detail: `scrollHeight ${root.scrollHeight} > viewport ${vh}`,
      });
    }

    // Deliberately off-screen (`data-layout-exempt`) or a screen-reader-only box
    // (the standard 1px clipped `.visually-hidden` pattern, which by definition
    // "clips its content"). React Aria's VisuallyHidden (around a Switch's or
    // Checkbox's input) is the same box, styled inline rather than by class.
    const exempt = (el: Element) =>
      !!el.closest('[data-layout-exempt], .visually-hidden, [style*="clip-path: inset(50%)"]');

    /// True when the element lives inside a scroll region other than <main> — a
    /// Live control column, a modal's scroll area. Content there is reachable by
    /// scrolling *that* region, so it is not clipped and not our business.
    /// <main> is excluded from that reasoning on purpose: it is the page, and a
    /// scrollbar on it is exactly the symptom this gate exists to catch.
    const inNestedScroller = (el: Element): boolean => {
      for (let n: Element | null = el; n && n !== document.body; n = n.parentElement) {
        const s = getComputedStyle(n);
        if (/auto|scroll/.test(`${s.overflowX} ${s.overflowY}`)) return n.tagName !== "MAIN";
      }
      return false;
    };

    for (const el of Array.from(document.body.querySelectorAll("*"))) {
      if (exempt(el)) continue;
      const style = getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden") continue;
      const rect = el.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) continue;
      if (rect.right > vw + SLACK) {
        problems.push({
          axis: "horizontal",
          element: describe(el),
          detail: `right edge ${Math.round(rect.right)} past viewport width ${vw}`,
        });
      }
      if (rect.left < -SLACK) {
        problems.push({
          axis: "horizontal",
          element: describe(el),
          detail: `left edge ${Math.round(rect.left)} before viewport origin`,
        });
      }
    }

    // On a view that must fit, <main> having anything to scroll IS the bug:
    // the array view has been squeezed and a touch drag now scrolls the page.
    const main = document.querySelector("main");
    if (requireVerticalFit && main && main.scrollHeight > main.clientHeight + SLACK) {
      problems.push({
        axis: "vertical",
        element: "main",
        detail: `content ${main.scrollHeight} taller than box ${main.clientHeight}`,
      });
    }

    // Boxes that don't fit their own content. Not flagged: replaced elements,
    // whose scrollWidth/scrollHeight describe internal rendering rather than
    // layout (a range input reports a 9px "content" in a 4px box); text that
    // declares `text-overflow: ellipsis`, which is truncation on purpose; and
    // anything inside a nested scroll region, which is reachable by scrolling.
    const REPLACED = new Set(["INPUT", "SELECT", "TEXTAREA", "CANVAS", "IMG", "SVG", "VIDEO", "IFRAME"]);
    for (const el of Array.from(document.body.querySelectorAll("*"))) {
      if (exempt(el)) continue;
      if (REPLACED.has(el.tagName)) continue;
      const style = getComputedStyle(el);
      if (style.textOverflow === "ellipsis") continue;
      if (inNestedScroller(el)) continue;
      // Only a box that HIDES its overflow actually loses content. `visible`
      // spills (ugly, but caught by the viewport rules if it matters) and
      // `auto`/`scroll` is reachable.
      const clipsX = /hidden|clip/.test(style.overflowX);
      const clipsY = /hidden|clip/.test(style.overflowY);
      if (clipsX && el.scrollWidth > el.clientWidth + SLACK) {
        problems.push({
          axis: "horizontal",
          element: describe(el),
          detail: `content ${el.scrollWidth} wider than box ${el.clientWidth}`,
        });
      }
      if (requireVerticalFit && clipsY && el.scrollHeight > el.clientHeight + SLACK) {
        problems.push({
          axis: "vertical",
          element: describe(el),
          detail: `content ${el.scrollHeight} taller than box ${el.clientHeight}`,
        });
      }
    }

    // Deduplicate: one overflowing child usually reports through its ancestors.
    const seen = new Set<string>();
    return problems.filter((p) => {
      const key = `${p.axis}|${p.element}|${p.detail}`;
      if (seen.has(key)) return false;
      seen.add(key);
      return true;
    });
  }, requireVerticalFit);
}

for (const viewport of VIEWPORTS) {
  test.describe(`${viewport.name} (${viewport.width}x${viewport.height})`, () => {
    test.use({ viewport: { width: viewport.width, height: viewport.height } });

    for (const tab of TABS) {
      test(`${tab} tab fits`, async ({ page }) => {
        await page.goto(`/#${tab}`);
        // Wait for the backend state to land: until it does, half the controls
        // (which are the things that overflow) have not rendered.
        await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
        await page.waitForTimeout(250);

        const problems = await overflows(
          page,
          MUST_FIT_VERTICALLY.has(tab) && !viewport.mobile,
        );
        expect(
          problems,
          `Clipped or overflowing regions on the ${tab} tab at ${viewport.width}x${viewport.height}:\n` +
            problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
        ).toEqual([]);
      });
    }

    // The public floor page (public.html) is its own entry: no tabs, one
    // screen, and it must never scroll — a drag has to play the array. Checked
    // with the tools that make it tallest (a game running, a key unlocked).
    test("public floor page fits", async ({ page }) => {
      const clientId = `layout-public-${viewport.name}`;
      await page.addInitScript((id) => localStorage.setItem("empyrean-public-id", id), clientId);
      await page.request.post(`/mock/public?client=${clientId}`, {
        data: { unlocked: ["Camp Mock"], perks: ["big_brush", "strobe"] },
      });
      await page.goto("/public.html");
      await expect(page.locator('.public-app[data-connected="yes"]')).toBeAttached();
      await page.waitForTimeout(250);
      const problems = await overflows(page, true);
      expect(
        problems,
        `Clipped or overflowing regions on the public page at ${viewport.width}x${viewport.height}:\n` +
          problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
      ).toEqual([]);
    });

    for (const game of [
      { active: "radial_tetris", summary: "Ringfall · Dot falling · 3 rings", species: 6 },
      { active: "spacewar", summary: "color 2 leads with 3 kills · 1 fell into the star", species: 8 },
    ]) {
      test(`public floor page fits with ${game.active} running`, async ({ page }) => {
        const clientId = `layout-public-game-${game.active}-${viewport.name}`;
        await page.addInitScript((id) => localStorage.setItem("empyrean-public-id", id), clientId);
        await page.request.post(`/mock/public?client=${clientId}`, {
          data: {
            game: { ...game, effects_overlay: false, from_floor: false, blocked_by_show: null },
          },
        });
        await page.goto("/public.html");
        await expect(page.locator('.public-app[data-connected="yes"]')).toBeAttached();
        await page.waitForTimeout(250);
        const problems = await overflows(page, true);
        expect(
          problems,
          `Clipped or overflowing regions on the public page (${game.active}) at ${viewport.width}x${viewport.height}:\n` +
            problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
        ).toEqual([]);
      });
    }

    // The banner that appears when another sACN source is driving our universes.
    // It is the tallest thing that can push into <main> uninvited, on every tab
    // and in show mode, so Live still has to fit underneath it.
    test("live tab fits with the sACN contention banner", async ({ page }) => {
      // Address the patch to this page alone: the gate runs fully parallel
      // against one mock backend, and a global override would leak a banner
      // into whichever other case happened to be connecting.
      const clientId = `layout-${viewport.name}`;
      await page.addInitScript(
        (id) => localStorage.setItem("empyrean-client-id", id),
        clientId,
      );
      await page.request.post(`/mock/status?client=${clientId}`, {
        data: {
          sacn_priority: 100,
          sacn_watched_universes: 24,
          sacn_peers: [
            {
              cid: "1b2f4c6e-0000-4000-8000-00000000beef",
              source_name: "FOH Console",
              from_ip: "10.255.0.31",
              universes: [1, 2, 3, 4],
              announced: [1, 2, 3, 4, 5, 6],
              overlapping: [1, 2, 3, 4],
              priority: 150,
              our_priority: 100,
              packets_per_sec: 1320,
              preview_only: false,
              wins: true,
              ties: false,
            },
            {
              cid: "1b2f4c6e-0000-4000-8000-00000000cafe",
              source_name: "Capture rig",
              from_ip: "10.255.0.44",
              universes: [3],
              announced: [],
              overlapping: [3],
              priority: 100,
              our_priority: 100,
              packets_per_sec: 44,
              preview_only: false,
              wins: false,
              ties: true,
            },
          ],
        },
      });
      await page.goto("/#live");
      await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
      await expect(page.locator(".sacn-peer-banner")).toBeVisible();
      await page.waitForTimeout(250);

      const problems = await overflows(page, MUST_FIT_VERTICALLY.has("live") && !viewport.mobile);
      expect(
        problems,
        `Clipped or overflowing regions with the contention banner at ${viewport.width}x${viewport.height}:\n` +
          problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
      ).toEqual([]);
    });

    // The "Why dark?" panel at its fullest: a verdict with a fix, the cause of
    // the drop, the strip, the whole chain and the event list.
    test("why dark panel fits", async ({ page }) => {
      const clientId = `layout-why-dark-${viewport.name}`;
      await page.addInitScript(
        (id) => localStorage.setItem("empyrean-client-id", id),
        clientId,
      );
      await page.request.post(`/mock/dark?client=${clientId}`, { data: { scenario: "output_off" } });
      await page.goto("/#live");
      await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
      await page.locator(".why-dark-btn").click();
      await expect(page.locator(".why-dark-drop")).toBeVisible();
      await page.waitForTimeout(250);

      const problems = await overflows(page, false);
      expect(
        problems,
        `Clipped or overflowing regions in the Why dark? panel at ${viewport.width}x${viewport.height}:\n` +
          problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
      ).toEqual([]);
    });

    // The Agents drawer with a busy agent's long reply, an idle one and a
    // transcript open.
    test("agents drawer fits", async ({ page }) => {
      await page.goto("/#live");
      await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
      await page.locator(".agents-chip").click();
      await expect(page.locator(".agents-drawer")).toBeVisible();
      await page.locator(".agents-drawer details summary").first().click();
      await page.waitForTimeout(250);

      const problems = await overflows(page, false);
      expect(
        problems,
        `Clipped or overflowing regions in the Agents drawer at ${viewport.width}x${viewport.height}:\n` +
          problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
      ).toEqual([]);
    });

    // The Diagnose tab's "Where sACN goes" list with every box state, the longest
    // notes and errors, shared and unrouted universes, a pin and ignored entries.
    test("diagnose tab fits with controller routing", async ({ page }) => {
      const clientId = `layout-routing-${viewport.name}`;
      await page.addInitScript(
        (id) => localStorage.setItem("empyrean-client-id", id),
        clientId,
      );
      const box = (n: number, state: string, extra: Record<string, unknown> = {}) => ({
        mac: `00:1D:2E:00:00:${(16 + n).toString(16).toUpperCase()}`,
        ip: `10.255.0.${170 + n}`,
        model: "PixLite E4-S Mk3",
        nickname: `Spokes ${n * 4}-${n * 4 + 3}`,
        firmware: "1.4.2",
        state,
        data_source: "sACN",
        universes: `${n * 24 + 1}–${n * 24 + 3}, ${n * 24 + 7}–${n * 24 + 9}, ${n * 24 + 13}–${n * 24 + 15}, ${n * 24 + 19}–${n * 24 + 21}`,
        universe_count: 12,
        spokes: `${n * 4}–${n * 4 + 3}`,
        ports: [],
        seen_secs_ago: 12,
        error: null,
        notes: [],
        ...extra,
      });
      await page.request.post(`/mock/status?client=${clientId}`, {
        data: {
          controller_routing: {
            unicast: true,
            boxes: [
              box(0, "live"),
              box(1, "stale", { seen_secs_ago: 86400 }),
              box(2, "live", { notes: ["Port 3 is set to 300 pixels; spokes have 378."] }),
              box(3, "unreadable", {
                mac: null,
                universes: "",
                universe_count: 0,
                spokes: "",
                error:
                  "password protected: Empyrean has no password to read its settings with (pin its spokes with an IP in Settings instead)",
              }),
              box(4, "not-sacn", {
                data_source: "Art-Net",
                notes: ["Takes its pixel data from Art-Net, not sACN, so it ignores Empyrean."],
              }),
            ],
            spokes: [],
            unrouted: "73–75, 79–81, 85–87, 91–93",
            unrouted_count: 12,
            shared: [{ universes: "1–3", boxes: ["Spokes 0-3 (10.255.0.170)", "Spokes 4-7 (10.255.0.171)"] }],
            pins: [{ index: 5, ip: "10.255.0.101", answering: false }],
            ignored_entries: ["00:1D:2E:00:00:99", "pixlite-6"],
            sweep_note:
              "Pick the lighting network's interface in Settings so Empyrean can also look for controllers address by address, without multicast.",
          },
        },
      });
      await page.goto("/#diagnose");
      await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
      await expect(page.getByText("Where sACN goes")).toBeVisible();
      await page.waitForTimeout(250);

      const problems = await overflows(page, false);
      expect(
        problems,
        `Clipped or overflowing regions with controller routing at ${viewport.width}x${viewport.height}:\n` +
          problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
      ).toEqual([]);
    });

    // Game mode's two stateful layouts: the banner with its ▶ Play join path
    // (on every tab — Live is the tightest), and the Games tab's active play
    // surface (how-to text, join line, color chips).
    for (const [tab, active] of [["live", "spokewar"], ["games", "spokewar"], ["games", "spacewar"]] as const) {
      test(`${tab} tab fits while ${active} runs`, async ({ page }) => {
        const clientId = `layout-game-${tab}-${active}-${viewport.name}`;
        await page.addInitScript(
          (id) => localStorage.setItem("empyrean-client-id", id),
          clientId,
        );
        await page.request.post(`/mock/status?client=${clientId}`, {
          data: {
            game: {
              active,
              summary: `${active} · 5 colors · 12 min`,
              species: 5,
              effects_overlay: false,
              blocked_by_show: null,
            },
          },
        });
        await page.goto(`/#${tab}`);
        await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
        await expect(page.locator(".game-banner")).toBeVisible();
        if (tab === "games") {
          await expect(page.locator(".games-join")).toBeVisible();
        }
        if (active === "spacewar") {
          await expect(page.getByRole("group", { name: "Game controls" })).toBeVisible();
        }
        await page.waitForTimeout(250);

        const problems = await overflows(
          page,
          MUST_FIT_VERTICALLY.has(tab) && !viewport.mobile,
        );
        expect(
          problems,
          `Clipped or overflowing regions on the ${tab} tab with a game running at ${viewport.width}x${viewport.height}:\n` +
            problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
        ).toEqual([]);
      });
    }

    // The secret DOOM page (plans/doom.md): the start screen, and the
    // controller with its HUD, pad and preview while DOOM runs. It scrolls on
    // a phone like Games does; what must never happen is a clipped pad.
    for (const running of [false, true]) {
      test(`doom page fits ${running ? "while DOOM runs" : "before start"}`, async ({ page }) => {
        const clientId = `layout-doom-${running}-${viewport.name}`;
        await page.addInitScript(
          (id) => localStorage.setItem("empyrean-client-id", id),
          clientId,
        );
        if (running) {
          await page.request.post(`/mock/status?client=${clientId}`, {
            data: {
              game: {
                active: "doom",
                summary: "DOOM · E1M1 · 100 % · 0 kills · 1 min",
                species: 3,
                effects_overlay: false,
                blocked_by_show: null,
                doom: {
                  health: 100,
                  armor: 0,
                  ammo: 50,
                  max_ammo: 200,
                  weapon: "Pistol",
                  kills: 0,
                  total_kills: 23,
                  map: "E1M1",
                  playing: true,
                  menu: false,
                  idle_secs: 0,
                  frames: 120,
                  controller_id: clientId,
                  controller: "Dusty Badger",
                  turn: 0,
                  mirror: false,
                },
                ended: null,
              },
            },
          });
        }
        await page.goto("/#doom");
        await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
        await expect(page.locator(running ? ".doom-pad" : ".doom-start")).toBeVisible();
        await page.waitForTimeout(250);

        const problems = await overflows(page, false);
        expect(
          problems,
          `Clipped or overflowing regions on the DOOM page (${running ? "running" : "start"}) at ${viewport.width}x${viewport.height}:\n` +
            problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
        ).toEqual([]);
      });
    }

    test("the corner menu fits", async ({ page }) => {
      test.skip(!viewport.mobile, "the corner menu only exists below the 700px breakpoint");
      await page.goto("/#live");
      await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
      await page.locator(".topbar-menu-toggle").click();
      await expect(page.locator(".topbar-menu")).toBeVisible();
      await page.waitForTimeout(250);

      const problems = await overflows(page, false);
      expect(
        problems,
        `Clipped or overflowing regions with the corner menu open at ${viewport.width}x${viewport.height}:\n` +
          problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
      ).toEqual([]);
    });

    test("show mode fits", async ({ page }) => {
      // A PWA on a phone is already fullscreen, so the toggle earns nothing
      // there — it is in the corner menu for parity, not because it is needed.
      test.skip(viewport.mobile, "show mode is not worth a case below the 700px breakpoint");
      await page.goto("/#live");
      await expect(page.locator('.app[data-connected="yes"]')).toBeAttached();
      await page.getByRole("button", { name: /Show mode/ }).click();
      await expect(page.locator(".show-exit")).toBeVisible();
      await page.waitForTimeout(250);

      const problems = await overflows(page, MUST_FIT_VERTICALLY.has("live"));
      expect(
        problems,
        `Clipped or overflowing regions in show mode at ${viewport.width}x${viewport.height}:\n` +
          problems.map((p) => `  [${p.axis}] ${p.element} — ${p.detail}`).join("\n"),
      ).toEqual([]);
    });
  });
}
