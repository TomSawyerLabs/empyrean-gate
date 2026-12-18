# Live patches only, AI patch agents, and an unattended show that evolves

## Goal

Cameron, 2026-12-13: "we have too many concepts for playing things on the gate.
there are patches, videos, scenes... should all just be live patches. also, we
need a way to be faster about changing patches on the fly, and with AI's help.
ideally, we directly include an API key and audio input that we can quickly use
to tell one (or more) agents to fix/change/make patches. also need to keep the
'no one touches it for a little, still does something interesting
(non-repeating, evolving, dynamic)'."

Three parts, one plan:

- **A. One concept.** Everything the gate shows is a live patch.
- **B. Unattended evolution.** Any patch keeps moving on its own, and an idle
  show moves between patches without repeating.
- **C. AI patch agents.** Speak (or type) to one or more agents that fix,
  change or make patches, live.

This revives `plans/one-look-model.md` (2026-09-12, never started) and replaces
its step order; its target model and "things not to do" still hold except
where this plan says otherwise.

## Environment

- Repo `~/git/Personal Projects/Empyrean`, `TomSawyerLabs/empyrean-gate`,
  **public**. Last release v0.19.0. Backend Rust (`src-tauri/`), patch core
  `crates/empyrean-patch/` (registry, codegen, eval, validate, presets,
  Convert to Code), UI React (`src/`, editor in `packages/patch-web/`).
- Things that put pictures on the gate today: layer stack (`layers.rs`,
  24 kinds incl. the Video layer), saved stacks / scene studies
  (`src/scenes.ts` `SCENE_PRESETS`, `src/ambientScenes.ts`), patches, Ready
  bus, show playlists (cues of `SavedStack` snapshots), media playlists
  (`PlaylistEntry`, videos), performance recordings, games, DOOM, autopilot
  (layer-only walk).
- Already there that this builds on: seamless patch swap (compile off-thread,
  swap between frames), Fork & edit live, `patch_error` status, Code node,
  `video_in` / still / Clip nodes, Random node (Walk, Smooth modes), mini
  thumbnails, exposed params, follower mirrors a `PatchDoc`.
- Claude API has **no audio input** (checked the Messages API reference
  2026-12-13: content blocks are text, image, document, tool blocks). Speech
  to text is ours to do. Images *are* accepted, so an agent can look at the
  ring.
- No official Rust SDK: the backend calls the Messages API over raw HTTP with
  the `reqwest` it already has.
- **An agent tool layer already exists** in TypeScript:
  `packages/patch-web/src/agent/` (`createPatchApi(host)`: guide, node types,
  presets, get/set/validate, `edit(ops)`, `snapshot`, `link`; `patchTools`
  as JSON-Schema tool definitions), served to the browser's agent over
  WebMCP in the playground and over stdio MCP by the `empyrean-patch` CLI.
  The gate app's own UI does not host it.

## Decisions already made (don't re-ask)

- From `one-look-model.md`, still binding: show-level controls stay outside
  the patch (master brightness/speed/hue, floor input, beat taps, DJ LINK
  bindings, sACN output); TAKE stays a CPU crossfade of two finished frames;
  the layer stack path is removed only after a full show has run on patches;
  scene studies come from the converter, not a second source.
- 2026-12-13: the word is **patch** everywhere (UI and code). "Look", "scene",
  "stack" go away. (Answers one-look-model open question 1.)
- The API key lives in machine-local config on the Gate machine (Settings →
  Access → AI), like the join token: never compiled in (the repo and its
  releases are public), never mirrored to a follower, never in any client's
  state snapshot.
- 2026-12-13 (answers to the open questions): order as listed (drift and the
  converter first); on-air target is per request and a user setting, default
  straight to air, with tests that nothing swaps in until it has compiled and
  warmed up; games and DOOM stay modes over the patch; AI curator yes, off by
  default, capped.
- 2026-12-13: voice is a 🎤 button on the text field, transcribed on the
  Gate machine like T3 Code does (transcribe.cpp); Win+H was too awkward.
  An experimental API is acceptable.
- 2026-12-14: agent changes are checked off-air on the Ready bus before
  they reach Program (pulled forward from step 5): built, rendered, and
  flash-checked there, then put on air. Chosen over "check on air and undo
  fast" (a flashing patch would show for a second) and over shipping
  without the guard.

- 2026-12-14: Claude, not Codex, for the agents. When the Gate machine is
  online the user says so, and the API key goes onto it over
  `ssh empyreangate` into `anthropic-key` beside its `config.json`.
- 2026-12-16: the console's HTTPS name is **app.empyreangate.org**, with
  split DNS: at the venue a local override points it at the show machine,
  where Caddy gets its certificate over DNS-01 through Cloudflare; from
  outside it needs basic access controls and limits (user's words). Built
  as a third, proxy-only console port (`server.proxied_port`, 9522), so the
  operator port keeps refusing proxies.
- 2026-12-16: Cloudflare Access for app.empyreangate.org uses the same Crew
  list as dev.empyreangate.org for now; the user wants to open it up later.
  The ops change got a yes.

## Target model

**A patch is the only playable thing.** Every surface that puts something on
the rig holds a patch: Program, Ready, a show-list entry, a recording's
opening, the follower.

| Today | Becomes |
|---|---|
| Layer stack, saved stacks | A patch (generators → Blend → Output), made by the converter |
| Scene studies, ambient scenes | Built-in preset patches, generated by the converter at build |
| Video layer, media playlist | `video_in` / Clip nodes inside a patch; Media stays the place videos are added (an asset library), not a way of playing |
| Show playlist cues | A **show list**: patches with dwell + transition |
| Autopilot (layer walk) | Drift on exposed knobs + the `autopilot` node (part B) |
| Performance recording | Opening patch + timed knob/edit/effect events |
| Games, DOOM | Unchanged: modes that play over the patch (decided 2026-12-13) |

## B. Unattended evolution

1. **Drift on every exposed knob.** An exposed knob gets an optional drift
   range and time scale; the engine runs the existing OU walk on it (with
   discrete dwell on quantized params and rate integration, as autopilot
   does today). Any patch, including one an agent just wrote, evolves with
   no wiring. The show-level walk depth/speed multiply in, as now.
2. **An `autopilot` node** for patches that want it wired: N gray-code
   on/off targets with `min_on` and `period`, faded, for bringing Blend
   layers in and out. (A wired walk is Random in Walk or Smooth mode.)
3. **Idle rotation.** After N minutes with no operator input (setting), the
   show moves through a pool of patches tagged *ambient*: shuffle bag with
   a no-recent window, so the order never repeats; each entry gets fresh
   drift seeds; seamless crossfades. Any operator touch pauses it. This is
   the show list in shuffle mode, not a new concept.
4. **AI curator (opt-in, capped).** In idle rotation, every so often an agent
   makes a variation of a pool patch on Ready, it must build, pass the
   guards (C.6) and a "not dark, not stuck" frame check, then joins the
   rotation for the night. Off by default; a dollar cap per night.

## C. AI patch agents

### C.1 Shape

- An **agent session** = one request thread with one target: the patch on air
  (it works on a fork, Fork & edit live), a named patch, or a new patch on
  Ready. Several sessions can run at once, each with its own target; two
  sessions can't hold the same target.
- The loop runs **in the backend** (backend-is-the-app): a manual tool-use
  loop over the Messages API, because every tool is an in-process call on
  live patch state and the operator needs to see and cancel each step.
  Managed Agents was considered: its hosted sandbox gives nothing here, and
  every tool call would be a round trip back to the gate.
- Seam: `trait AgentModel` (send messages + tools, stream back) with one
  backend, `AnthropicMessages` (`claude-opus-5-5`, adaptive thinking, effort
  `low` for knob tweaks and `medium` for building, streaming, prompt cache
  on the system prompt + node reference, server-side refusal fallback on).

### C.2 Tools: one tool layer, three hosts

The existing agent API is the tool set. To keep one source of truth while
the loop runs in Rust, move its logic that isn't host-specific (the edit
ops, the guide text) into `crates/empyrean-patch` (`agent` module) and have
the TypeScript API call it through the wasm build, as it already does for
validation. Then the playground (WebMCP), the CLI (MCP) and the gate backend
offer the same tools with the same names, schemas and descriptions.

- Existing: guide, node types, presets, get / set / validate, `edit(ops)`,
  `snapshot` (on the gate: the engine's own renderer, not WebGPU).
- Gate-only additions: `list_patches`, `build` (off-air, with the swap's
  errors), `put_on_air` / `put_on_ready` under the policy in C.5, and a
  drift op (expose a knob with a drift amount).

### C.3 Talking to it

- **A text field with a 🎤 button** in the Agents panel on every operator
  surface (Gate machine, iPad, phone with admin). Tap to talk, tap again
  (or silence) to stop; the words land in the field to read, fix and send.
  The field stays a real text input, so OS dictation (Win+H, the iOS
  keyboard mic) also works.
- Done the way T3 Code does it (`~/git/t3code`, `apps/web/src/speech`,
  `apps/server/src/speech`): the browser captures 16 kHz mono Float32 PCM
  (`getUserMedia` + an AudioWorklet) and streams it over the WS to the
  backend, which transcribes locally with **transcribe.cpp**
  (github.com/handy-computer/transcribe.cpp, MIT, ggml; official Rust
  binding `transcribe-cpp`; Vulkan, CUDA and CPU backends), with Silero VAD
  to drop silence. T3 Code's default model is Parakeet Unified English 0.6B
  (GGUF from huggingface.co/handy-computer), downloaded on first use.
- Seam: `trait Transcriber` with that one backend. On-device, so it works
  when the venue's internet is poor and no audio leaves the machine.
- GPU: start on the CPU backend so the show keeps the GPU; try Vulkan only
  if CPU is too slow, watching the hitch meter.

### C.4 The panel

- One **Agents** panel (a drawer on Patch and on Live, not a new tab): a row
  per session with target, status (listening / thinking / editing / building /
  on air), the last thing it said, **Undo its change**, **Stop**.
- Saying "agent two, …" or tapping a row targets a session; otherwise a new
  request goes to the session on the patch on air.

### C.5 On-air policy

- Where a change lands is per request ("put it on ready", "go live") and a
  user setting; the default is **straight to air** for the patch on air,
  through the seamless swap, on a fork, with one-tap undo to the version
  before. New patches default to **Ready**, and "put it on" takes them.
- Nothing swaps in until it has **compiled and warmed up** on every bus
  (pipelines created, first frames rendered off-air). Tests: a patch that
  fails to build, and one still warming, never reaches Program; the old
  patch keeps playing.
- Every agent change is an ordinary patch edit: in undo history, logged in
  the session transcript, credited to the agent.

### C.6 Guards (enforced by the backend, not the prompt)

- No flashing over 3 Hz across a large area (photosensitive-seizure line):
  checked on the built patch's frames before it goes on air; refused with
  the reason given back to the agent.
- Agents can't touch show-level controls, sACN, settings or other sessions'
  targets.
- A patch that fails to build never goes on air (already true of the swap).
- Cost: per-session and per-night caps shown in the panel.

## Plan / steps (each shippable and show-safe)

1. [x] **Drift on exposed knobs + an `autopilot` node** (B.1, B.2).
       Move the OU / dwell / gray-code code from the engine into the patch
       runtime. (Random's Walk / Smooth modes already cover a wired walk.)
2. [x] **Stack → patch converter** (`crates/empyrean-patch`): layers + scene
       masters → PatchDoc; pixel-diff every scene study and the default stack
       both ways in engine-smoke. Scene studies become generated presets.
       Port the four missing generators (EntheosWeave, BrcMap, BrcPlan,
       GoldenRose) and Video-layer parity.
       Sub-steps (2026-12-13):
       - [x] 2a. Layer types (`LayerKind`, `BlendMode`, `LayerCfg`,
         `GpuLayer`, the phase/walk helpers) move into the crate
         (`empyrean_patch::layers`); `src-tauri/src/layers.rs` re-exports
         them, as it already does for effects. The converter must outlive
         the stack path (old configs convert on load), and the playground
         gets the scene presets too.
       - [x] 2b. Generator fixes so a ported layer looks like the layer:
         Spiral gets `hue_range` (default 0.15, today's constant); Sparkle
         and Warp fade the next twinkle/star in (the layer does; the node
         pops it on); Meteors draws the previous epoch's tail (the layer
         does); Breathe gets `beat` + `beat_phase` (the layer's beat
         envelope). `PatchDoc.walk_speed` (default 1) scales the crew's walk
         speed for one patch, because scene studies walk at 0.04–0.4.
       - [x] 2c. Port EntheosWeave, BrcMap, BrcPlan, GoldenRose as nodes;
         check Video against `video_in` → `texture_sample`.
       - [x] 2d. `empyrean_patch::stack::to_patch(&Stack) -> PatchDoc`:
         generators → one Blend (layers ≤ 8, chained past 8, base unwired =
         black, as the stack starts) → Output. Mapping rules in Findings.
       - [x] 2e. Scene studies: `src/scenes.ts` data moves to one JSON file
         in the crate (expanded `LayerCfg`s), read by the UI as before and
         converted to presets by the crate at load. One source.
       - [x] 2f. engine-smoke renders every scene study and the default
         stack both ways and reports a per-scene difference; tolerance set
         from the first run.
3. [ ] **(current)** **Agents, typed** (C.1, C.2, C.4, C.5, C.6): key in Settings → Access →
       AI, sessions, tools, panel.
       Sub-steps (2026-12-14):
       - [x] 3a. `empyrean_patch::agent`: the edit ops
         (`PatchOp`, `apply_ops`), hiding and restoring media, node
         summaries, the guide, and the shared tool definitions (name, title,
         description, input schema, read-only). The palette groups' labels
         and blurbs move into the crate (TS `GROUPS` checked against them
         by a test). wasm exports; the TS `applyOps`, `agentGuide` and
         `patchTools` call them, and the TS tests keep passing. Arranging
         stays with the host: dagre in the browser, a small layered layout
         in the crate for the gate.
       - [x] 3b. Gate backend `agent` module (`src-tauri/src/agent/`): the
         key in its own file next to the config (`agent::key`), so it is
         never in a snapshot, a follower's adopted show or a report bundle;
         `trait AgentModel` + `AnthropicMessages` (raw HTTP over the
         existing `reqwest`, streaming SSE, adaptive thinking with progress
         notes, effort, cache on the system prompt plus automatic caching,
         server-side refusal fallback); the manual tool loop (`run`); the
         shared tools on the patch library through `trait Host`, plus
         `list_patches`, `open_patch` and `put_on_air` (`build` dropped:
         `set_patch`/`edit_patch` already return the build's error);
         `snapshot` from the engine's own output frames. Frame numbers
         (`agent::stats`) and the gate's full patch check
         (`validate::check`) moved into the crate for both hosts.
       - [x] 3c. The audition: the Ready bus can render a
         patch. An agent's candidate is built for the Ready device (its own
         builder, the document passed in, not read from the library),
         rendered there for about 1.5 s, and checked for flashing
         (`empyrean_patch::agent::flash`: over 3 flashes a second on over a
         quarter of the LEDs). Only a candidate that builds, runs and passes
         is saved and put on air; the Program swap itself stays the
         off-thread build that installs between frames. The audition borrows
         the Ready bus without touching the operator's Ready content (it
         comes back when the audition ends). Config `ready_patch` (an
         operator's library patch on Ready) plugs into the same bus in
         step 5. A failed Program build keeps what is on air (today a new
         patch that fails drops to the stack). Tests: a candidate that
         fails to build, flashes, or is still building never reaches the
         library or Program.
       - [x] 3e. Sessions and policy: the `ai` settings (model, caps;
         machine-local, kept by `adopt_show_config`) and a WS way to start a
         request; one target per session, two sessions never share one;
         the patch on air is changed through a fork (Fork & edit live), so
         the crew's patch stays in the library and Undo puts it back;
         per-request and per-night caps; the transcript, credited to the
         agent.
       - [x] 3d. The Agents drawer on Patch and Live (rows: target, status,
         last line, Undo, Stop) and the key field in Settings → Access → AI
         (write-only). Admin clients may ask; the agent edits in the
         backend, so loopback-only patch editing stays as it is.
       Ready holds a stack until step 5, so until then a new patch lands in
       the library and "put it on" takes it to air.
4. [x] **Voice** (C.3): 🎤 button, PCM over WS, transcribe.cpp + Silero VAD
       on the Gate machine; checked on the Gate machine and an iPhone in a
       loud room.
5. [ ] **(current)** **Everything holds a patch**: Ready, show list (replaces show
       playlists), recordings, idle rotation (B.3). Old configs convert on load.
6. [ ] **Operator parity**: node on/off with the layer toggle envelope; Live
       chips and Control faders from a patch's Blend layers and exposed knobs.
7. [ ] **AI curator** (B.4).
8. [ ] **Flag day** (remove the stack path, layer UI,
       `SCENE_PRESETS`, media-playlist playback) after a full show on patches.


## Findings / gotchas

- Agent `snapshot` on the gate looks at the output (the preview broadcast),
  so it shows a patch only once it is on air. Fine while the default is
  straight to air; an off-air look needs the Ready bus (step 5).
- A Program build that fails now keeps what plays, for every caller (the
  Patch tab's activate too): the engine leaves the running pipeline in
  place and points `active_patch` back at it (it used to drop a new patch
  it could not build and show the stack).
- The audition (3c) is tested through `Host` with a fake; the engine side
  (Ready bus rendering a candidate, `ready_audition` frames) has not run on
  a GPU yet. First real run: 3e, from the WS, on the Gate machine.
- An agent never overwrites a patch it did not make: its first change to
  any crew patch (on air or not) is stored as a fork, and a fork of the
  patch on air goes on through `patch_fork` (no crossfade; `adopt_state`
  matches nodes by id and kind, so an edited fork keeps what it can).
- Undo refuses once something else went on air after the request; Stop
  now also cuts a model turn in flight (that turn's spend is not counted,
  as its usage never arrives).
- The session policy (forks, claims, undo) has no automated test: it
  needs `SharedState` and the real patches dir. Covered by the first live
  run on the Gate machine.

- First live run (2026-12-14, headless debug backend on noook, Intel UHD
  GPU, throwaway config): "a slow, calm blue spiral" from nothing went
  through set_patch → put_on_air (off-air check passed on the GPU) →
  snapshot in 24 s for $0.31. A second agent's "a little faster" on that
  patch forked it onto air in its place, and Undo put the original back
  ($0.08). The Gate machine itself is still to do, with its own key.
- The session's 150 ms broadcast throttle hid quick tool steps (a
  put_on_air never showed); now only streamed words are throttled.
- A WS client's hello needs a `client_id`, or the server denies it.
- Voice: browsers open the mic only in a secure context (HTTPS or
  localhost). Admin phones reach the gate over plain http://10.255.x.x,
  so there the 🎤 shows a note and the keyboard's own dictation mic does
  the job; the 🎤 works on the Gate machine, and on phones through the
  console's HTTPS name (app.empyreangate.org, below).
- The proxied console port re-addresses each request to the client the
  proxy names, so every loopback check in `server.rs` sees a phone. Checked
  live on noook (debug build, 2026-12-16): /health with no proxy header 403,
  with `X-Forwarded-For: 10.255.4.20` 204, with `X-Forwarded-For:
  127.0.0.1` 403; over its WS the join token gives `role admin=false`, the
  admin token `admin=true`, and neither gets the admin token in its config;
  the operator port still 403s a proxied request and gives loopback the
  operator.
- Voice measured on noook (debug build, CPU): the 731 MB model downloaded
  in 109 s, loaded in under 1 s, and a 5 s TTS clip ("Make the spiral
  slower, and more blue at the edges.") came back word for word in 1.5 s.
- transcribe-cpp builds its C++ from source: about 13 min on the first
  debug build here, cached after (CI's rust-cache keeps it).

- The Messages API takes images but no audio (2026-12-13), hence local STT.
- The repo is public, so a compiled-in key would ship in every release.
- Drift lives in the patch crate, so the playground (`Sim`, on by default,
  `setDrift` in wasm) and the gate run the same walk. The engine's layer
  walk keeps its own copy until the flag day removes the stack.
- Drift on a Sub-patch's inner exposed knobs is not carried by flattening;
  expose the Sub-patch node's knob with a drift in the outer patch instead.
- Selects are baked into the shader as constants, so drift applies to
  Number knobs only; a Select change is a rebuild.
- Random already has Walk and Smooth modes (Brownian with pull-back,
  Perlin over time), so a separate `walk` node would duplicate it; step 1
  adds drift on exposed knobs and an `autopilot` node only.
- Windows STT APIs (2026-12-13): `Windows.Media.SpeechRecognition` needs
  MSIX package identity ("Unpackaged apps cannot use these APIs"), and this
  app is an unpackaged self-updating exe; `Microsoft.Windows.AI.Speech` is
  experimental (Windows App SDK experimental, 24H2+, CPU or NPU) and
  Windows-only; Edge's on-device Web Speech is Canary/Dev behind a flag.
  transcribe.cpp covers every device from one place, so it wins.
- Stack → patch mapping (2026-12-13, from `gate.wgsl` `layer_color` vs
  `codegen.rs` bodies):
  - Scene masters fold in: `master_speed` × every speed, `walk_depth` ×
    every drift, `walk_speed` → `PatchDoc.walk_speed`. Master brightness
    stays show-level (scenes all use 1). Tilt (`tilt_amount`) has no node
    input and is dropped (scenes don't use it).
  - A layer's `audio_amount` couplings become `audio` → Map range wires
    into the param the shader scales (they are all linear in one band,
    e.g. Radial waves brightness = B·(1−0.6a) + 1.4a·B·bass). Rates the
    layer integrates (`phase_rate`) become the node's Speed.
  - Rescaled params: Radial waves' base frequency folds into Scale
    (`scale·(2+10a)/6`), its `pow(v,2)` is Sharpness ⅓; Spiral arms
    `max(1,⌊12a⌋)`, twist `(8b−4)·scale`; Wedges slices `2+⌊14a⌋`;
    Rainbow turns `max(1,⌊4a+½⌋)`; Interference brightness ÷0.6 (the node
    has a fixed 0.6); Gradient radial → Rainbow with Turns 0 and Speed
    `speed·hue_range·0.1/0.03`; Waveform depth and Fire reach take their
    audio term in node units.
  - The walk clamps `param_a..c` to 0..1, so the converter does too
    (Original Gate's radial waves author 3 and 4). The engine-smoke check
    therefore renders the stack at the walk's centre (its clamps, zero
    offsets): with the walk off the raw 3 and 4 differed by 16.7 code
    values against the patch; clamped, 0.00.
  - `engine-smoke --stacks`, first run (Intel UHD, walk off, frames 30,
    240 and 900, mean |delta| per channel 0-255): 0.00 for the default
    stack and 17 scenes, Golden Rose 0.01, Entheos 0.09 (the bass term the
    converter leaves out). Tolerance 0.5. Not part of the plain smoke run
    (≈36k frames).
  - Walked params become exposed knobs with drift = the layer's walk
    radius ÷ (0.15 × knob range) × walk_amount × walk_depth, capped at 1.
  - `walk_layers` → an Autopilot node (Count = enabled layers ≤ 8, Min on,
    Period 45 s) through Map range into each Blend opacity.
- Win+H (Windows voice typing) needs the online speech recognition privacy
  setting and internet; it stays available through the text field, not as
  the main path.

## Progress

- [x] 2026-12-13: plan written; `one-look-model.md` marked superseded.
- [x] 2026-12-13: step 1a, drift on exposed knobs: `ExposedParam::drift`,
      `ParamDef::rounded`, `crates/empyrean-patch/src/drift.rs`, runtime +
      engine wiring (the crew's walk switch/speed/depth), editor chips, the
      agent `expose` op and guide, README. Crate, backend (443) and editor
      (231) tests pass.
- [x] 2026-12-13: step 1b, the `autopilot` node (CPU, `Group::Motion`):
      Count 2..8 gray-code outputs, Min on, Period scaled by the walk speed,
      Fade; flips only on `step` while the walk is off; `reseed_walks`
      reseeds it with the drift. Icon, thumbnail, README, guide. Crate (185),
      backend (443) and editor (232) tests pass.
- [x] 2026-12-13: 2a–2d: layer types in the crate (`f6d1279`), per-patch
      `walk_speed` (`dae9ca4`), generator fades and knobs (`5c6dba3`), the
      last four generators (`e813c13`), `stack::to_patch` with 10 tests
      (every kind validates and compiles; couplings exact in eval).
- [x] 2026-12-13: 2e, scene studies as one JSON source read by the UI and
      converted to built-in presets (`c28d1c7`), reversible speeds
      (`5d495d4`); 2f, `engine-smoke --stacks`: every scene and the default
      stack within 0.09 of a code value of its patch.
- [x] 2026-12-14: 3a, `empyrean_patch::agent` (ops, media, guide, tools,
      arrange) with wasm exports; patch-web's agent API calls them and its
      `guide.ts` is gone. The crate's guide matched the TS one byte for byte
      except knob ranges, which now print as written (`0.1`, not
      `0.10000000149011612`). Crate (212), patch-web (226) and root (243)
      tests pass.
- [x] 2026-12-14: 3b, frame numbers in the crate (`6e99f40`); the gate's
      `agent` module with 22 tests (stream assembly, the loop's stop/cap/
      decline/rewind rules, the tools on a temp library). Backend (465),
      crate (215), patch-web (223) and root (240) tests pass.
- [x] 2026-12-14: 3c, the flash guard (`agent::flash`, 5 tests) and the
      audition on the Ready bus; edits to the patch on air and
      `put_on_air` run off-air and are flash-checked first; `snapshot` of
      an off-air patch looks at it there. Backend (469) and crate (220)
      tests pass.
- [x] 2026-12-14: 3e, sessions (`agent::session`): the WS messages
      (`agent_ask/stop/undo/close/list`, loopback `set_ai_key`), the `ai`
      config (machine-local; $2 a request, $20 a night by default), Fork &
      edit live, claims, Undo, caps, transcript. Backend (473) and root
      (240) tests pass.
- [x] 2026-12-14: 3d, the Agents chip in the top bar (kept on phones, icon
      only) and its drawer (who to ask, the request, each agent's status,
      reply, transcript, Stop, Undo, Close); Settings → Access → AI (key,
      write-only on the Gate machine; caps). React Aria fields. Layout gate
      covers the drawer on all 8 viewports.

- [x] 2026-12-16: the proxied console port (`proxied_server.rs`, 3 tests)
      and Settings → Access → Console URL, which the Admin QR uses;
      `docs/public-deploy.md` "The console over HTTPS". Backend (488) tests
      pass.

## app.empyreangate.org (infra; each step needs the user's yes)

1. [x] ops: `app.empyreangate.org` on the `empyreangate` tunnel →
   `http://127.0.0.1:9522`, with Cloudflare Access (the Crew list) and
   `acme-challenge: caddy on empyreangate` so sync leaves Caddy's TXT alone.
   Committed on ops branch `empyreangate-app` (worktree
   `~/.t3/worktrees/ops/empyreangate-app`), dry-run: 3 to create, 0 to
   update or delete. Applied 2026-12-18 as ops `44b57eea` (Cloudflare run
   50276686922): `/health` now answers 302 to the Access login.
2. [ ] The user creates an account-owned Cloudflare token for the show
   machine's Caddy: Zone → DNS → Edit, zone empyreangate.org only.
3. [ ] Show machine (offline until the user says so), over
   `ssh empyreangate`: Caddy with the caddy-dns/cloudflare module as a
   Windows service, the Caddyfile from `docs/public-deploy.md`, the token
   in its service environment, inbound TCP 443 on the Private profile.
4. [ ] The user, at the venue: the local DNS override for
   app.empyreangate.org → the show machine's LAN address.
5. [ ] Settings → Access → Console URL `https://app.empyreangate.org` on
   the Gate; check the 🎤 from a phone on the venue Wi-Fi and from outside.

## Open questions

None open.

## Things not to do

- Don't compile the API key into the binary or send it to any client.
- Don't let an agent change show-level controls or bypass the build/guard
  path to air.
- Don't use an always-on mic for commands.
- Don't send audio to a cloud speech service; transcription stays on the Gate machine.
- Don't remove the stack path before a full show has run on patches.
- Don't add a new tab for agents; it's a drawer.
