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

_(none yet — see Open questions)_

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

## Progress

- [x] Inventory Settings panels and dark/dim causes
- [ ] Decisions (Open questions)
- [ ] A: sub-sections + hash routes
- [ ] A: moves to Control / Test
- [ ] A: simplifications
- [ ] B: wire meter + `light_path` status (Rust, tests)
- [ ] B: cause journal
- [ ] B: panel + topbar button, mock backend data, layout gate
- [ ] README / screenshots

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
