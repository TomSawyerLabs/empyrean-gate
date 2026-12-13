# Now playing: find the patch on air, fork it, edit it live

## Goal

From anywhere in the UI, see which patch is on air, jump straight to it in the
editor, and with one click make a copy of it that goes on air in its place, so
edits to the copy are live while the original stays untouched.

## What exists (2026-12-12)

- **◆ chip** in the top bar (`PatchChip`, `src/App.tsx`): names the patch on air,
  red "fallback" if it failed to build. Admins can tap it to switch to the Patch tab.
  - Renders nothing when no patch is on air (layer stack, scene, game), so it is
    invisible most of the time and easy to miss when it does appear.
  - On a narrow window it moves into the ☰ menu (`styles.css` ~4690).
  - Tapping it only switches tabs. The editor reopens the live patch only when
    nothing is open; if the Patch tab already shows another patch, the tap does nothing.
- **Patch tab** (`PatchEditor.tsx`): ▶ Activate / ■ Deactivate, status dot that
  says when some other patch is on air (`elsewhere`).
- **Copying**: only built-ins have "Make a copy to edit" (`forkBuiltin`). Your own
  patches have no copy / fork / save-as; Import and playground submissions use
  `open(doc, asNew)` internally.
- **Control tab** `PatchParamsPanel`: "Patch — <name>" with the exposed knobs.
- Activation (`PatchActivate`, `server.rs`) validates, then crossfades
  (`request_render_transition`).

## Proposal (awaiting a yes)

1. **◆ chip → Now playing**: tapping it opens a small inline popover (no new page):
   patch name, **Open in editor** (always lands on the on-air patch, even when the
   Patch tab has another one open) and **Fork & edit live**.
2. **Fork** in the editor toolbar for any saved patch (and the existing built-in copy
   path reuses it): saves "<name> (fork)" with a new id and opens it.
3. **Fork & edit live**: fork, then activate the fork. The graph is identical, so the
   swap should carry timers and phases rather than crossfade (check
   `plans/seamless-patch-swap.md` adoption) so nothing visibly jumps.

## Open questions

1. When no patch is on air, should the chip still show what is playing (scene,
   game, layer stack) with a way to start a patch from it? Recommendation: yes,
   label only ("Layers", scene name, game name); no fork for those.
2. Fork & edit live: put the fork on air immediately (recommended), or open it and
   wait for ▶ Activate?

## Progress

- [x] Survey what exists
- [ ] Approval of the proposal
- [ ] Implement 1–3, tests, README
