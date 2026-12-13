# Now playing: find the patch on air, fork it, edit it live

## Goal

From anywhere in the UI, see what is on air, jump straight to it in the editor,
and with one click make a copy of it that goes on air in its place, so edits to
the copy are live while the original stays untouched.

## Decisions (user, 2026-12-12)

- The chip **always** shows what is playing: patch, layer stack or game.
- **Fork & edit live** puts the fork on air right away.

## What existed before (2026-12-12)

- `PatchChip` (`src/App.tsx`) named the patch on air and rendered **nothing** otherwise.
  In the user's photo the layer stack was on air (five layers on Live), so there was no chip at all.
- A tap only switched tabs. The editor reopened the live patch only when nothing was
  open, so with another patch open the tap did nothing.
- Only built-ins could be copied ("Make a copy to edit").

## Built

1. `src/NowPlaying.tsx`: `NowPlayingChip` replaces `PatchChip` in the top bar and the
   narrow ☰ menu. ◆ patch / ▤ layers (show cue, saved stack or scene name, else layer
   count) / 🎮 game. Patch → card (`QuickPopover`): **Open in editor**, **⑂ Fork & edit
   live** (Gate machine only). Layers: a label. Game: opens Games.
   `stackName` / `canEditPatches` moved here (Ready and Patch use them).
2. `App.tsx`: `patchRequest {id, n}` → `Patch request` → editor `initialLocation` on
   mount, `editorRef.navigate` after. A `patch_forked` reply (sent only to the asker)
   opens the copy.
3. Backend: `ClientMsg::PatchFork { id, activate }` → `ServerMsg::PatchForked { patch, source }`
   (`server.rs fork_patch`, `patch::store::fork`: fresh id, "<name> (fork)", "(fork 2)"…;
   built-ins too). On-air fork: no crossfade, `SharedState::patch_fork` tells the engine
   to `adopt_state` from the source runtime (node id + kind match, so all of it). Other
   forks with `activate` crossfade like an activation. Performance recording logs it as
   a `PatchActivate` of the fork.
4. Editor toolbar **⑂ Fork** (Patch.tsx): forks the open patch, live if it is on air.
5. Mock backend `patch_fork`; `tests/now-playing.spec.ts`; store unit test.

## Findings / gotchas

- What the photo showed was the **layer stack**, not a patch. Forking *that* into an
  editable patch needs the Classic Stack converter (`plans/one-look-model.md` step 3,
  not built). The chip names the stack; it offers no fork for it.
- Another thread (settings / "why are the lights dark?") was editing App.tsx, Ready.tsx,
  server.rs, protocol.rs, engine/mod.rs, state.rs at the same time: this work was
  verified in a throwaway worktree and committed by hunk.
- That thread journals `patch_activate` via `state.recorder.event(...)`. Once it lands,
  `fork_patch` with `activate` should journal the same way, so "why are the lights
  dark?" names who put a fork on air.
- Port 9561 was another thread's mock backend: run Playwright with `CI=1` (no server
  reuse) on a port checked free.

## Progress

- [x] Survey; proposal approved
- [x] Chip, fork protocol + engine adoption, editor Fork, tests, README
- [ ] Journal fork activation once the recorder API is committed (see findings)
- [ ] Try on the gate: fork the patch on air and watch for any jump
