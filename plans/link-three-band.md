# Bass, mid, treble over PRO DJ LINK, with precise playheads

## Goal

Cameron (2026-12-12): "Yes, build it. And get the precise timing information."

Give a gate with no audio interface bass, mid and treble (and onsets) from
the decks themselves: rekordbox's 3-band waveform (the CDJ-3000 display),
read at a precise playhead. Also expose them on the patch `dj_link` node.

## Decisions already made

- Source of truth is rekordbox's analysis, not live sound: mixer EQ, filters,
  FX and faders are invisible. Accepted (told Cameron).
- Order of preference per track: PWV7 3-band detail (.2EX) → PWV5 colour
  detail (.EXT, colour bits as a rough low/mid/high split) → no bands (the
  existing monochrome energy only).
- Playhead: CDJ-3000 absolute-position packets (0x0b, every 30 ms, interpolated
  at the pitch) when fresh; otherwise the beat grid's time for the deck's beat
  plus the beat phase from beat packets; otherwise `(beat-1) × 60/bpm`.
- Bands feed each layer's bass/mid/treble/att/onset only where LINK already
  feeds `level`: LINK selected, clock usable, that audio source not live
  (`hybrid_audio_level`). A healthy interface stays authoritative.
- Band data is kept full-rate in an `Arc`, skipped from serialization, so the
  2 Hz status stream doesn't grow.

## Wire facts (sources: djl-analysis.deepsymmetry.org anlz.html and beats.html, beat-link WaveformFinder/Message/WaveformDetail)

- ANLZ_TAG_REQ 0x2c04 args: RMST, rekordbox id, tag, file. Tag/file are the
  four-character code byte-reversed as a number: PWV7 = 0x37565750, PWV5 =
  0x35565750, file 2EX = 0x00584532, EXT = 0x00545845.
- PWV7: header 0x18; len_entry_bytes (3) at 0x0c, len_entries at 0x10; entries
  at 0x18; 3 bytes per entry in the order **mid, high, low**; 150 entries/s.
  beat-link draws low×0.4, mid×0.3, high×0.06 — raw ranges differ a lot per
  band, so normalize per band per track.
- PWV5: header 0x18; 2 bytes/entry big-endian; red bits 15–13, green 12–10,
  blue 9–7, height 6–2; 150 entries/s. The docs don't name the bands per
  colour: treat red/green/blue as low/mid/high (rekordbox's RGB convention),
  an approximation only.
- Over dbserver, beat-link skips 28 leading bytes for colour/3-band tag
  bodies; Gate's PSSI path sees the tag with its fourcc. Parse by finding the
  fourcc and using its len_header; fall back to the 28-byte skip.
- Absolute position 0x0b (port 50001), length 0x3c: track length s u32 @0x24,
  playhead ms u32 @0x28, pitch % ×100 i32 @0x2c, effective BPM ×10 u32
  @0x38 (0xffffffff unknown). Sent every 30 ms while a track is loaded,
  playing or paused. No play flag: playing comes from status.

## Findings / gotchas

- Gate read the 0x0b BPM as a u16 at 0x30 (and the simulator wrote it there,
  in a 0x32-byte packet). Real layout is u32 at 0x38 in 0x3c bytes. Fixed in
  both.
- The old energy lookup assumed beat 1 is at 0 ms; the grid's first beat is
  usually not.
- Gate's whole dbserver fetch (metadata, grid, waveforms, PSSI) was framed by
  prodjlink-rs, which never sends the RMST first argument, sends metadata as a
  menu request without the RENDER_MENU_REQ follow-up, and shrinks numbers to
  1-2 bytes (`Field::number`). beat-link and the djl-analysis docs: RMST =
  player<<24 | menu<<16 | slot<<8 | track type (1), every number a 4-byte
  field; metadata = MENU_AVAILABLE (count at arg 1) then RENDER_MENU_REQ
  `[RMST, offset, limit, 0, total, 0]`. Never validated on hardware (README
  "Not yet"), so real decks most likely returned nothing. Gate now frames its
  own requests (`src-tauri/src/prolink_db.rs`).
- Cue lists went through `CueList::from_menu_items` though real players
  answer with a CUE_LIST_EXT blob (arg 3; entries in ms; beat-link
  `CueList.parseNxs2Entries`). Fixed 2026-12-13: Gate parses the blob with
  prodjlink-rs `parse_nxs2_entries` (same layout as beat-link) and falls back
  to CUE_LIST_REQ's 36-byte Nexus list (half-frames). Memory point colours
  come from the 8-colour id at 0x22, hot cues from the embedded RGB or code.
- `TrackBands` normalizes each band to its own 98th percentile per track
  (rekordbox's raw band ranges differ: beat-link scales low x0.4, mid x0.3,
  high x0.06), and finds onsets once at load (weighted positive flux > 1.5x
  the local half-second mean, local peak, >= 120 ms apart; pulse decays with
  150 ms like the audio onset).

## Steps

1. [x] rhythm.rs: 0x0b parse fix, per-deck precise anchor + packet beat
   number; `deck_playhead_ms`.
2. [x] prolink_analysis.rs: parse PWV7/PWV5 → `TrackBands` (normalized,
   onsets precomputed); unit tests.
3. [x] rhythm.rs fetch: request PWV7 then PWV5; debug fields. Plus
   correctly framed dbserver requests for everything (prolink_db.rs).
4. [x] `pioneer_sound` replaces `pioneer_energy` (level + bands + onset).
5. [x] engine: bands into AudioUniform on the LINK fallback; `dj_link` node
   inputs.
6. [x] Patch crate/wasm/patch-web: `bass`, `mid`, `treble` on `dj_link`;
   web simulator supplies them; guide/docs.
7. [x] Desktop simulator: real 0x0b layout at 30 ms; 3-band data for its
   tracks.
8. [x] README; cargo check/test; patch-web tests; commit; push.
9. [x] Settings → Sound deck line shows the playhead source ("precise
   timing" / "beat grid timing").

## Open questions

1. Real-hardware check, at the next session with decks: the reframed
   dbserver requests (title shows in Settings → Sound and the diagnostics
   log's `metadata` entry), the `bands` field reading "3-band (PWV7)" (needs
   rekordbox 6.7+/7 analysis on the USB), and "precise timing" on a CDJ-3000.
   Added as steps 11-13 of plans/cdj-gate-hardware-test.md (2026-12-13);
   open until run on real decks.
