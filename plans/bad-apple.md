# Bad Apple!! on the Gate — "yes, it runs Bad Apple"

## Goal

The "it runs Bad Apple" meme on the 64-spoke array: the Bad Apple!! shadow-art
PV (2009, Anira; Touhou / Alstroemeria Records), black and white, across the
whole array.

- **Takeover mode**: a `GameKind` like DOOM: crossfades over the show, effects
  suppressed, banner, admin Stop.
- **Patch node**: a texture source mixable in any patch.
- **Timing**: when a CDJ plays a track titled "Bad Apple", the video follows
  that deck's DJ LINK playhead; an operator can also start it by hand
  (free-running at the video's own rate).

Cameron (2026-12-14): "We need a 'bad apple' visualization"; chose import (not
embed), both forms, DJ LINK + manual.

## Environment / context

- Repo `~/git/Personal Projects/Empyrean`, branch `master`, started at
  `838b4e2`. Origin `TomSawyerLabs/empyrean-gate` (**public**).
- Game mode: `src-tauri/src/game/mod.rs` (GameKind / GameSim enum dispatch),
  engine loop `engine/mod.rs` ≈3490–3660, raster path built for DOOM
  (`GameSim::raster()`, GAME buffer, `raster_color` in `gate.wgsl`).
- DJ LINK: `rhythm::deck_playhead(device, track)`, `state.pioneer_tracks`
  (title per deck), `pioneer_devices` snapshot in the frame loop.
- Patch media cells: `abi::IMAGE_SIZE` 256², cell 0 live video, 1..=4 Still
  image / Clip (`validate::owns_media_cell`), `Engine::set_patch_images`.
- Checks: `bun run typecheck`, `bun run test:unit`, `cargo check --all-targets`
  and `cargo test --lib` in `src-tauri/` (and the patch crate's tests).

## Decisions already made (don't re-ask)

1. **The footage is imported on the Gate machine, never committed.** The PV
   isn't freely licensed and the repo is public.
2. **Both a takeover mode and a patch node.**
3. **DJ LINK sync plus manual start.**
4. *(Superseded by phase 2, decision 8.)* **The browser decodes, the Gate stores** (agent's call, matching Video
   intake): WebCodecs `VideoDecoder` + the `mp4box` demuxer decode every frame
   exactly and faster than real time; `<video>` seeking is too slow (each seek
   decodes from the keyframe) and playback capture drops frames. MP4 only (the
   media resolver already prefers MP4); anything else is refused, loudly.
5. **Frame pack**: 256×192 (4:3, fills a patch media cell's width), grey
   quantized to 16 levels, each frame raw-deflated on its own
   (`CompressionStream('deflate-raw')`) so any frame decodes alone (DJ
   scrubbing). Stored at `<config dir>/EmpyreanGate/bad-apple/frames.pack`,
   uploaded over a loopback-only HTTP POST (game control is the Gate
   machine's already).
6. **Mapping**: the hole would swallow the middle of the picture, where the
   silhouettes are, so the takeover pushes the picture outward around the
   hole ("wrap") by default; "flat" (planar, centred) is the alternative.
   Taps turn the picture ("face me"), as DOOM's do.

## Phase 2 (2026-12-16): runtime download, secret page, synced audio, deck element

Cameron: "go for the runtime download and conversion. have a secret queue,
ideally plays the audio on the device that started it, synced. if the DJ deck
plays it, it's an element somehow... either a mask of other content when it's
playing... or just an fixed video somehow is up to the VJ? or different
versions of the track? idk..."

### Decisions (agent's calls, reported; the deck ones are settings)

7. **The Gate downloads it itself**, through the media resolver (`yt-dlp`),
   from a configurable source URL (default the well-known YouTube upload,
   whose muxed format 18 is 480×360 H.264 + AAC, 7.8 MiB). One file: the Gate
   converts its video and serves the same file to phones as the audio
   (`/media/file/bad-apple-audio`, ranged). In the background at startup when
   nothing is stored (retrying every 10 min; `auto_download`, which Remove
   turns off), and on demand from the card. No ffmpeg needed.
8. **The Gate converts** (replaces decision 4): a `VideoSource` seam with one
   backend, Windows Media Foundation (Source Reader, hardware transforms on,
   NV12 out, so the Y plane is the luma). Uploaded files go through the same
   path, so the browser decoder and `mp4box` go. Other OSes get a clear
   error until a backend lands (ffmpeg would be the natural one).
9. **"Secret queue" = a secret cue**, like DOOM's: `/#badapple`, or type
   "badapple" anywhere. Any client may start it there (and stop it while it is
   the running game), as with DOOM. The starting device plays the audio and is
   the clock: it reports its audio position (minus output latency) a few
   times a second and the array follows it like a deck. If it goes quiet the
   video runs on free from where it was; a deck playing the track wins.
10. **A deck makes it an element.** Look setting: **Mask the show** (default
    for decks: the show plays through the light, silhouettes black; invert
    swaps) or **Replace the show**. Versions: when the deck's track length is
    within 10 s of the video's, it follows the playhead (+ offset); any other
    version (remix, extended) loops the video beat-matched,
    `(playhead + offset) × track BPM / 138`.

### Phase 2 steps

- [x] 8 `VideoSource` seam + Media Foundation backend + converter tests
      (synthetic clip fixture, generated, not footage)
- [x] 9 Sources: stored audio, upload goes to the Gate's converter, yt-dlp
      download with progress in status, startup fetch
- [x] 10 Listener clock: socket message, precedence deck > listener > free
- [x] 11 Deck element: mask look in the shader, version detection, BPM loop
- [x] 12 Secret page `/#badapple` + typed code; card updates; drop
      `badAppleImport.ts`'s decoder and `mp4box`
- [x] 13 Docs, e2e (real download, conversion, phone-style audio sync)

## Plan

1. Pack format + loader + player clock (`src-tauri/src/badapple.rs`), tests.
2. `GameKind::BadApple` raster sim; shader styles for wrap/flat.
3. DJ LINK follow: title match, deck choice, offset, hold-on-pause.
4. Loopback upload route; status fields.
5. Patch node `bad_apple` (owns a media cell; engine uploads the frame).
6. UI: Games tab card (import, play/stop, follow toggle, offset, mapping).
7. README + this plan.

## Findings / gotchas

- The GAME buffer is sized for DOOM's 320×200; Bad Apple's 256×192 fits
  (const-asserted in `badapple.rs`).
- Patch media cells belong to each engine (program, Ready/audition,
  handoff, thumbnails). The frame is written to the program engine and to an
  auditioned candidate on Ready; the handoff bus and thumbnail bus show the
  node transparent (it has no picture in the patch file to copy).
- Stop while a deck drives the takeover sets `bad_apple_dismissed`; it clears
  when no deck is on the track, so the next play brings it back.
- `cargo run --bin engine-smoke -- --patch` checks both raster styles on the
  GPU: the picture's middle lights ~6k LEDs wrapped and none flat.
- mp4box 2.6: the codec description (avcC/hvcC/vpcC/av1C) is written with
  `new MultiBufferStream()` + `box.write(stream)`, then the 8-byte box
  header sliced off. `DataStream` doesn't type-check there.
- Playwright's bundled Chromium has no H.264 decoder; an import test needs
  `channel: "chrome"`. Headless `msedge` exits at launch on noook ("Target
  page, context or browser has been closed"). Test clip: ffmpeg `-vf format=nv12 -c:v
  h264_qsv` (QSV `hwupload` fails with "Could not create the texture").
- Starting a game during the fade-out of one that just ended reused the
  fading sim (same kind, so not "stale"); Bad Apple's was past its end and
  ended at once ("game mode: Bad Apple!! ended — the video ended" one second
  after "started"). A start after a frame with no game now builds a fresh
  sim. Rebuilding on `expired()` instead loops forever: a wall-clock sim
  crosses its end between frames, so every frame rebuilt it.
- The mock backend's `set_config` echo dropped the client's `/mock/status`
  patch, so the card fell back to "No video imported" after one setting.
- Media Foundation hands out one more frame than the clip holds unless
  timestamps are rebased to the first frame (the H.264 reorder delay shifts
  them all by one frame).
- ffmpeg `drawbox` evaluates `t` once, not per frame: the moving-bar fixture
  needs `overlay=x=t*100`.
- `winget install yt-dlp` fails in user scope from an elevated shell;
  `--scope machine` works.
- The mask needs a flag the shader can read: `game_mask` took the old
  `_pad_touch1` uniform slot (same layout, both the engine and patch ABI).
- The secret page silenced itself right after Play: the "run ended" check
  saw `game.active` still unset before the Gate's next status. It now waits
  until it has seen the run on.
- Cancel waited out yt-dlp's ~12 s resolve; the resolve now races the cancel
  flag (dropping it kills yt-dlp, `kill_on_drop`).
- Real run (debug build, noook): startup fetch of the YouTube upload, 8.2 MB,
  converted in 73 s to 6572 frames (12.9 MB pack); headless Chrome on
  `/#badapple` drove it with `listener: true`, the Gate's frame within a
  report of the page's audio.

## Progress

- [x] 1 pack + clock
- [x] 2 takeover
- [x] 3 DJ LINK
- [x] 4 upload + status
- [x] 5 patch node (f828047)
- [x] 6 UI
- [x] 7 docs (README bullet)
- [x] e2e: a real 90-frame H.264 clip imported through the card in headless
  Chrome against a real headless backend; the stored pack's bar sits at
  column 80 in frame 45 as encoded; Start, end by itself, restart, Stop
- [x] Copy reviewed by Gemini 4 Neon
- [x] Phase 2: steps 8–13 (download, convert, secret page, listener clock,
  deck element)
- [x] Phase 2 copy reviewed by Gemini 4 Neon (applied: download wording
  throughout, "Replace the show", "Uploading", the guest page's lines and
  error, the offset hint's direction; declined: "offset ignored for other
  versions", which is wrong, and renaming Shape)

## Things not to do

- Don't commit the footage or any frames derived from it.
