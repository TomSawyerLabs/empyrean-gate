# Settings reorganisation and "Why are the lights dark?"

## Goal

1. Settings is one ~7,000 px scroll of 13 panels (Layers alone is ~2,400 px). Break it into
   sections, trim what an operator has to read, and move what isn't a setting to the tab it
   belongs on.
2. One button that answers "why are my lights off?" and "why did they just go off?" with a
   single sentence naming the cause, who/what did it and when, and a one-tap fix where there
   is one.

## Environment

- UI: `src/Settings.tsx` (2,387 lines, all panels in one file), tabs in `src/App.tsx`.
- Mock backend: `bun scripts/mock-backend.ts <port>`; layout gate `bun run test:layout`
  (`tests/layout.spec.ts` covers the settings tab).
- Measured panel heights at 1400 px wide (mock data): Layers 2371, sACN output 1007,
  Public floor 935, Clients 653, Redundancy 459, Updates 319, Audio 267, This device 253,
  Geometry 246, Lighting clock 169, Diagnostics 171, Submissions 170, BRC dots 74 (closed).

## Decisions already made

Answered 2026-12-12:

- Sections Rig / Sound / Access / System, as proposed. **Get a Neon review** of the result
  (`public-facing-review` skill).
- Layers editor → Control. Debug panels → Test, **and rename Test → "Diagnose"** (hash
  `#test` keeps working as an alias).
- "Why dark?" as proposed: computed verdict + chain + 30 s strip, topbar button. Settings
  first, then this (backend part runs in parallel in a delegate).
- Simplifications as proposed (Advanced disclosures, Redundancy role choice, Public floor
  collapse).

### Backend contract for "Why dark?" (delegate builds it)

- `status.light_path` (small, every status): `sending`, `holds{startup, follower,
  split_brain, close_grace, leaving, silent_stop}`, `effective_master`,
  `master_drop_latched`, `audio_follow`, `output_fade`, `level{max, mean}` (wire-side),
  `since_secs{<gate>: secs}` for each gate's last change.
- Admin request `light_report` → reply with `now` (as above), `history` (10 Hz, 30 s,
  `{ago_ms, max, mean, sending}`) and `journal` (30 s, `{ago_ms, kind, detail, client?}`).

## Proposal A: Settings

Sub-sections as segmented chips at the top of Settings, each with its own hash
(`#settings/rig`, …) so a bookmark, a pop-out window or a "Fix it" link can land on one.

- **Rig**: sACN output, Geometry, Redundancy.
- **Sound**: Audio sources, Lighting clock, DJ LINK live tracks.
- **Access**: Clients and join tokens, Public floor, Submissions.
- **System**: Updates, This device, Diagnostics (logs).

Moves to other tabs:

- **Layers → Control.** It edits the live show, not a setting. Control already has the Layers
  faders; the full editor becomes "Edit all" there. (Three layer editors already exist:
  Settings, LayerQuickEdit on Live/Control, ReadyLayerEditor.)
- **DJ LINK live inspector, BRC event-dot debug log, recent-diagnostics download → Test.**
  Test already holds "Other sACN sources" and "Controllers on the network"; it is the
  troubleshooting tab. (Option: rename Test to "Diagnose".)

Simplifications:

- **sACN output**: keep Enable, interface, multicast/unicast and controllers visible. Source
  name, discovery, sync universe, start universe, pixels/universe, universes/spoke,
  strings/controller, gamma and priority go behind an "Advanced" disclosure, with the
  universe-map sentence kept as its summary. The three explanatory paragraphs shrink to one
  line each, details in a popover.
- **Redundancy**: one segmented "This machine is: Standalone / Show machine / Spare", showing
  only that role's fields.
- **Public floor**: when the listener is off, show only the switch and one line.
- **Clients**: tokens row first, device list second; the two load-shedding numbers move under
  an "Advanced" disclosure.

## Proposal B: "Why dark?"

One button (topbar, every tab, also in show mode) opening a panel that answers both
questions. No wizard: the answer is computed, not asked.

**The verdict.** First line names the first broken link in the chain, e.g. "Dark because sACN
output is off — turned off by Layout test 4 s ago. [Turn on]". If everything is fine: "Sending
60 fps to 192 universes; output level 34%."

**The chain** (each row ok / dim / dark, with "since N s"):

1. Engine: GPU up, frames rendering.
2. Output switch on.
3. Holds: startup hold, following a leader, split brain, close grace, handover.
4. Wire: packets per second > 0, socket/send errors, controllers with no address.
5. Rig: another sACN source winning or merging.
6. Content: test mode, game, patch on air, master brightness after slew, DJ LINK
   master-drop blackout, audio-follow dimming, layers all off/zero/silent.
7. Measured: actual wire output level.

**"Just went off".** A 30 s strip of measured wire output level with event markers; the
event nearest the drop is named in the verdict.

**Backend work** (most causes are invisible to the UI today; findings below):

- A wire-side output meter (max and mean channel level per frame, after `output_env`,
  before gamma) beside `send_frame` in `engine/mod.rs`, kept as ~30 s of 10 Hz history.
- One `light_path` block in status: each gate's state and `since` timestamp, including the
  ones not exposed now (`sacn_hold`, `close_grace`, `leaving`, `sacn_silent_stop`, effective
  master, master-drop latch, audio-follow multiplier, walk state).
- A cause journal: extend the Report recorder's timeline (22 s, operator messages only) to
  the events it misses (stack activate, Ready take, patch activate, scheduler advance, peer
  hold on/off, GPU reset, master-drop trigger and release, sACN peer appearing), and stream
  the last 30 s to admin clients.

## Findings / gotchas

- `src/whyDark.ts` beside `src/WhyDark.tsx` breaks `tsc` on Windows (TS1261: names
  differing only in case); the logic module is `lightDiagnosis.ts`.
- The diagnosis reads `status.sacn_enabled`, not `config.output.enabled`: the mock's
  scenarios (and a client holding stale config) only agree with status.
- A global `.ok` class colours text green; state classes on the panel are `is-<state>`.

- All sACN hard gates meet in one line: `engine/mod.rs` `sending = cfg.output.enabled &&
  !sacn_hold && !peer_hold && !close_grace && !leaving`. The peer pulse already computes
  "sending" (`server.rs`) but sends it only to peer links.
- The preview stream is **before** `output_env`, gamma and the sACN gates: the on-screen
  preview can look lit while the wire is dark. Only `sacn_pps` or a new wire meter is proof.
- `status.master_brightness` is pre-slew and excludes the DJ LINK master-drop (targets 0.015)
  and audio-follow (floor 0.18) multipliers; Report snapshots record the product, live status
  doesn't.
- The Report timeline records operator messages only; ActivateStack, TakeReady,
  PatchActivate, scheduler advances, peer/hold transitions, GPU resets and sACN contention
  are not on it. The master-drop trigger is only in the DJ LINK debug log, and its release
  nowhere.
- No continuous controller reachability check exists; `sacn_error` is overwritten each frame.
- Backend built (35f5a38). The engine samples the chain at 10 Hz after each frame
  (`state.light`); the meter reads the frames actually sent, so a window with no send while
  sending (a low rate cap) repeats the last frame, and not sending reads 0.
- Gate flips are attributed by looking back 3 s on the timeline for an operator action
  that sets that gate (`lightpath::explains`): `sacn`/`config.output_enabled` → output,
  `test_mode`, `game_mode`, `patch_activate`; `sending` inherits output's operator. So the
  journal omits those operator kinds (and play input), the `gate` entry carries the name.
- `holds.silent_stop` is an engine-held state (stopped silently, not yet sending again),
  not the raw `sacn_silent_stop` one-shot, which is consumed on the next sending edge.
- sACN errors flicker per frame (discovery only fails when due), so they journal as
  episodes: start, and recovery after 5 s clear. sACN rivals journal on appear / gone /
  start winning / start merging / stop contending; "gone" lands `PEER_TIMEOUT` late.
- `layers_live` counts the layers dispatched to the GPU; it means nothing while a patch is
  on air. `effective_master` and friends read 0 until the engine's first sample (GPU down).
- Fork + activate (`PatchFork`) does not write a `patch_activate` timeline entry, so a
  fork going on air flips `patch_active` (only if none was on air) without a name.
- End-to-end on the real backend (port 9540, unicast to 127.0.0.1): output on → sending
  with level max 0.98 / mean 0.21; off → both gates journaled with the probe's name,
  `since_secs` for `output_enabled` and `sending`.

## Progress

- [x] Inventory Settings panels and dark/dim causes
- [x] Decisions (Open questions)
- [x] A: sub-sections + hash routes (`src/settings/`, `#settings/<section>`, last section remembered)
- [x] A: moves — layer stack editor to Control (`#control/layers`), debug panels to Diagnose (`#test` aliases it)
- [x] A: simplifications (sACN Advanced, Redundancy role, Public floor collapse, Clients Advanced)
- [x] A: Neon review applied; layout gate + behavior specs green; committed 8f5b413
  (Neon items not taken: Diagnose section chips, Clients guardrail `<select>` → chips,
  phone toggle-row wrapping, Audio-source × wrap — pre-existing, out of scope)
- [x] B: wire meter + `light_path` status (Rust, tests): `src-tauri/src/lightpath.rs`,
  35f5a38; client types, `useGate().requestLightReport()` and mock scenarios
  (`MOCK_DARK`, `POST /mock/dark`) 446c0f5
- [x] B: cause journal (Report timeline, events kept 32 s; kinds in
  `docs/report-bundle.md` and on `LightJournalEntry` in `src/types.ts`), 35f5a38
- [x] B: panel + topbar button (`src/WhyDark.tsx`), reasoning in `src/lightDiagnosis.ts`
  (unit-tested), `tests/why-dark.spec.ts`, layout gate case
- [x] B: Neon review applied (d613c12; not taken: reordering the chain — its order is the
  cause priority —, collapsing OK rows on phones, went-dim lines)
- [x] README (Why are the lights dark?)
- [x] `docs/*.png` regenerated, pushed

## Open questions

1. Settings sections as above (Rig / Sound / Access / System)? Recommend yes.
2. Move the full Layers editor to Control? Recommend yes.
3. Move DJ LINK inspector, BRC debug log and log download to Test, and rename Test to
   "Diagnose"? Recommend move yes, rename no.
4. "Why dark?" as computed verdict + chain + 30 s strip (backend meter and journal), button in
   the topbar? Recommend yes; build A first, then B.

## Things not to do

- Don't trust the preview to say the lights are on.
- No `title=` tooltips, no native `<select>` for small sets.
