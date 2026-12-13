# CDJ + Gate hardware test

Use the rekordbox playlist `Derek Plaslaiko Gate Test` on `GATEUSB`.

## Cue map

The letters have the same semantic role on each annotated track:

- A: START
- B: DROP / early jump test
- C: BREAK / late jump test
- D: OUTRO
- Memory loop: `16-BEAT LOOP`

| Playlist track | A | B | C | D | Saved loop |
| --- | ---: | ---: | ---: | ---: | ---: |
| 005 — The Rolling Stones — Sympathy For The Devil | 00:00 | 00:49 | 04:49 | 05:56 | 00:49 |
| 007 — Broadcast — Illumination | 00:00 | 01:03 | 02:29 | 03:05 | 03:05 |
| 008 — Gilb'R & DJ Sotofett — Cham | 00:00 | 00:46 | 09:24 | 11:35 | 11:35 |

All four Hot Cues are quantized and use rekordbox's distinct cue colors. Each
saved loop is 16 beats and carries the comment `16-BEAT LOOP`.

## Test sequence

1. Start the Gate server and client on the laptops.
2. Put the CDJ and Gate laptop on the same wired network.
3. In Gate Settings, choose `Pioneer PRO DJ LINK (global)` and leave the player
   selector on the tempo master/automatic option.
4. Load each annotated track from the USB. Confirm that the CDJ shows A-D and
   the saved memory loop.
5. Start playback and confirm Gate shows the player, LINK source, BPM, and a
   stable beat-driven visual clock.
6. Trigger A, B, C, and D in a nonsequential order. Gate should remain locked to
   the beat after every jump without freezing or falling back to audio.
7. Recall the `16-BEAT LOOP`, let it repeat several times, then exit it. Gate
   should stay phase-stable through loop entry, repetition, and exit.
8. Change pitch/tempo. Gate's reported BPM should follow smoothly.
9. If a second player is available, move tempo master between players and verify
   a clean master handoff. Otherwise change the configured player between Auto
   and the detected deck.
10. Disconnect and reconnect the LINK network once. Verify Gate reports the
    outage, uses its configured fallback, and reacquires the deck.
11. Track info over dbserver (reframed requests, never yet seen on hardware):
    Settings -> Sound shows each deck's title and artist, and the diagnostics
    log's `metadata` entry lists the grid, phrases, and waveforms. The deck view
    lists hot cues A-D as HOT 1-4 with their comments and colours, and the
    memory loop (not "No cues returned").
12. Bands: unplug or mute the audio interface with LINK selected. The
    diagnostics `metadata` entry reads `bands: 3-band (PWV7)` (needs rekordbox
    6.7+ analysis on the USB; older analysis reads `colour (PWV5)`), and the
    bass layer pulses on kicks.
13. Timing on a CDJ-3000: the Sound deck line reads `precise timing`, and
    stays locked through a hot cue jump and a pitch change. An older player
    reads `beat grid timing`.

## Expected scope

Gate consumes PRO DJ LINK player discovery, tempo-master status, BPM, beat
position, beat count, and the CDJ-3000 absolute playhead, and fetches each
track's title, cues, beat grid, phrases, and waveforms (including rekordbox's
3-band waveform) over dbserver. Steps 11-13 check that fetch on real players;
see `plans/link-three-band.md`. Hot cue comments are shown but are not named
show events: a jump or loop is still a timing continuity test.
