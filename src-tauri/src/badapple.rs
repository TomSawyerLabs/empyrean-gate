//! Bad Apple!! on the Gate (plans/bad-apple.md): the shadow-art music video,
//! shown across the array as a takeover mode (`GameKind::BadApple`) and as a
//! patch texture node (`bad_apple`).
//!
//! The footage is not ours to ship (the repo is public), so the Gate fetches
//! it at runtime or is given a file (`badapple_source`) and converts it
//! (`badapple_convert`) into a **frame pack** — every frame at 256×192 grey,
//! each frame raw-deflated on its own so any one of them decodes alone (a DJ
//! can scrub). This module parses and stores that pack, decides which frame
//! is showing (a CDJ playing the track on DJ LINK, the phone that started it,
//! or the operator's own start), and is the `GameSim` arm that turns the
//! frame into the raster the shader maps.
//!
//! Pack layout, little-endian:
//!
//! ```text
//! 0   8  magic "EGBAPPL1"
//! 8   2  width  (= WIDTH)
//! 10  2  height (= HEIGHT)
//! 12  4  frames per second × 1000
//! 16  4  frame count
//! 20  2  title length in bytes, then the UTF-8 title
//! ..     (count + 1) × u32 offsets into the data section, the first 0
//! ..     data: each frame's raw-deflate stream of WIDTH × HEIGHT grey bytes
//! ```

use crate::protocol::ProDjLinkTrackInfo;
use crate::rhythm::PioneerDevice;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Frame size: 4:3, and exactly the width of a patch media cell so the node
/// letterboxes without resampling.
pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 192;
pub const PIXELS: usize = WIDTH * HEIGHT;
const MAGIC: &[u8; 8] = b"EGBAPPL1";
const HEADER_BYTES: usize = 22;
/// Ten minutes at 30 fps: the PV is 3:39 (6,572 frames at 30 fps).
pub const MAX_FRAMES: u32 = 18_000;
/// Largest pack the upload accepts. The PV packs to roughly 10–20 MB.
pub const MAX_PACK_BYTES: usize = 128 * 1024 * 1024;
const MAX_TITLE_BYTES: usize = 200;

/// A deck that played the track and stopped keeps the picture (paused on
/// its frame) this long before the takeover lets go.
pub const DJ_HOLD_SECS: f32 = 8.0;

const _: () = assert!(
    PIXELS <= crate::doom::WIDTH * crate::doom::HEIGHT,
    "the GAME buffer is sized for DOOM's frame; a Bad Apple frame must fit in it"
);
const _: () = assert!(WIDTH == empyrean_patch::abi::IMAGE_SIZE);

/// An imported video, frames still compressed. Shared (`Arc`) between the
/// engine and status; immutable once built.
pub struct Pack {
    pub title: String,
    pub fps_milli: u32,
    offsets: Vec<u32>,
    data: Vec<u8>,
    /// Size of the whole pack file, for status.
    pub bytes: u64,
}

impl std::fmt::Debug for Pack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pack")
            .field("title", &self.title)
            .field("fps_milli", &self.fps_milli)
            .field("frames", &self.frames())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl Pack {
    /// Parse a pack and decode every frame once: a broken pack is refused at
    /// import, never discovered mid-show.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_PACK_BYTES {
            return Err(format!(
                "the frame pack is {} MB; the limit is {} MB",
                bytes.len() / (1024 * 1024),
                MAX_PACK_BYTES / (1024 * 1024)
            ));
        }
        if bytes.len() < HEADER_BYTES || &bytes[..8] != MAGIC {
            return Err("not a Bad Apple frame pack".into());
        }
        let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let (width, height) = (u16_at(8) as usize, u16_at(10) as usize);
        if (width, height) != (WIDTH, HEIGHT) {
            return Err(format!("frames are {width}×{height}; expected {WIDTH}×{HEIGHT}"));
        }
        let fps_milli = u32_at(12);
        if !(1_000..=120_000).contains(&fps_milli) {
            return Err(format!("{} fps is not a video frame rate", fps_milli as f32 / 1000.0));
        }
        let frames = u32_at(16);
        if frames == 0 || frames > MAX_FRAMES {
            return Err(format!("{frames} frames (1 to {MAX_FRAMES} accepted)"));
        }
        let title_len = u16_at(20) as usize;
        if title_len > MAX_TITLE_BYTES {
            return Err("the title is too long".into());
        }
        let offsets_at = HEADER_BYTES + title_len;
        let data_at = offsets_at + (frames as usize + 1) * 4;
        if bytes.len() < data_at {
            return Err("the frame pack is truncated".into());
        }
        let title = std::str::from_utf8(&bytes[HEADER_BYTES..offsets_at])
            .map_err(|_| "the title is not UTF-8".to_string())?
            .trim()
            .to_string();
        let offsets: Vec<u32> = (0..=frames as usize)
            .map(|i| u32_at(offsets_at + i * 4))
            .collect();
        let data = bytes[data_at..].to_vec();
        if offsets[0] != 0
            || offsets.windows(2).any(|w| w[1] <= w[0])
            || *offsets.last().unwrap() as usize != data.len()
        {
            return Err("the frame index does not match the frame data".into());
        }
        let pack = Self {
            title,
            fps_milli,
            offsets,
            data,
            bytes: bytes.len() as u64,
        };
        let mut grey = vec![0u8; PIXELS];
        for i in 0..pack.frames() {
            pack.frame(i, &mut grey).map_err(|e| format!("frame {}: {e}", i + 1))?;
        }
        Ok(pack)
    }

    pub fn frames(&self) -> usize {
        self.offsets.len() - 1
    }

    pub fn fps(&self) -> f64 {
        f64::from(self.fps_milli) / 1000.0
    }

    pub fn duration_secs(&self) -> f64 {
        self.frames() as f64 / self.fps()
    }

    /// The frame showing `ms` into the video, `None` before its start or
    /// past its end.
    pub fn frame_at_ms(&self, ms: f64) -> Option<usize> {
        if ms < 0.0 {
            return None;
        }
        let i = (ms * self.fps() / 1000.0).floor() as usize;
        (i < self.frames()).then_some(i)
    }

    /// Decode frame `i` into `out` (`PIXELS` grey bytes, top row first).
    pub fn frame(&self, i: usize, out: &mut [u8]) -> Result<(), String> {
        let (from, to) = (self.offsets[i] as usize, self.offsets[i + 1] as usize);
        let n = miniz_oxide::inflate::decompress_slice_iter_to_slice(
            out,
            std::iter::once(&self.data[from..to]),
            false,
            true,
        )
        .map_err(|status| format!("does not inflate ({status:?})"))?;
        if n != PIXELS {
            return Err(format!("{n} pixels; expected {PIXELS}"));
        }
        Ok(())
    }
}

/// The stored video as the app holds it (`SharedState::bad_apple`), and the
/// download/upload/conversion job (`badapple_source`).
#[derive(Default)]
pub struct Library {
    pub pack: Option<Arc<Pack>>,
    /// The file is there but would not load.
    pub error: Option<String>,
    /// The loader has looked (so "no pack" means none is stored).
    pub loaded: bool,
    /// `source.mp4` is stored, to play as audio.
    pub audio: bool,
    pub job: Option<crate::protocol::BadAppleJob>,
    pub job_error: Option<String>,
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl Library {
    pub fn video(&self) -> Option<crate::protocol::BadAppleVideo> {
        self.pack.as_ref().map(|p| crate::protocol::BadAppleVideo {
            title: p.title.clone(),
            frames: p.frames() as u32,
            fps: p.fps() as f32,
            duration_secs: p.duration_secs() as f32,
            bytes: p.bytes,
        })
    }
}

/// Load the imported video off the frame loop's thread (decoding every frame
/// once takes a second or two) and broadcast the result.
pub fn spawn_load(state: Arc<crate::state::SharedState>) {
    let spawned = std::thread::Builder::new()
        .name("bad-apple-load".into())
        .spawn(move || {
            let loaded = load(&data_dir());
            let audio = crate::badapple_source::source_path(&data_dir()).is_file();
            {
                let mut library = state.bad_apple.lock();
                library.loaded = true;
                library.audio = audio;
                match loaded {
                    Ok(pack) => {
                        if let Some(p) = &pack {
                            log::info!("bad apple: loaded \"{}\" ({} frames)", p.title, p.frames());
                        }
                        library.pack = pack.map(Arc::new);
                        library.error = None;
                    }
                    Err(e) => {
                        log::error!("bad apple: {e}");
                        library.error = Some(e);
                    }
                }
            }
            crate::badapple_source::publish(&state);
        });
    if let Err(e) = spawned {
        log::error!("bad apple: could not start the loader thread: {e}");
    }
}

/// `<config dir>/EmpyreanGate/bad-apple/`.
pub fn data_dir() -> PathBuf {
    crate::config::config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("bad-apple")
}

fn pack_path(dir: &Path) -> PathBuf {
    dir.join("frames.pack")
}

/// The imported pack, if there is one. A file that is there but broken is an
/// error (logged by the caller), not "nothing imported".
pub fn load(dir: &Path) -> Result<Option<Pack>, String> {
    let path = pack_path(dir);
    match std::fs::read(&path) {
        Ok(bytes) => Pack::parse(&bytes)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// Validate an uploaded pack and install it (atomically) as the video.
pub fn store(dir: &Path, bytes: &[u8]) -> Result<Pack, String> {
    let pack = Pack::parse(bytes)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = pack_path(dir);
    let tmp = dir.join("frames.pack.part");
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("install {}: {e}", path.display()))?;
    log::info!(
        "bad apple: imported \"{}\" ({} frames at {} fps, {} bytes) to {}",
        pack.title,
        pack.frames(),
        pack.fps(),
        bytes.len(),
        path.display()
    );
    Ok(pack)
}

/// Remove the imported video.
pub fn remove(dir: &Path) -> Result<(), String> {
    let path = pack_path(dir);
    match std::fs::remove_file(&path) {
        Ok(()) => {
            log::info!("bad apple: removed {}", path.display());
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
    }
}

/// "Bad Apple!!", "Bad Apple!! feat. nomico", "bad_apple (PV edit)": any
/// title whose letters and digits contain "badapple".
pub fn is_bad_apple_title(title: &str) -> bool {
    let squashed: String = title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    squashed.contains("badapple")
}

/// Bad Apple!! (feat. nomico), the PV's audio, is 138 BPM.
pub const ORIGINAL_BPM: f64 = 138.0;
/// A deck's track this much longer or shorter than the video is another
/// version of the song (a remix, an extended mix), not the one the PV cuts to.
pub const VERSION_TOLERANCE_SECS: f64 = 10.0;
/// The phone that started it reports a few times a second; this long without
/// a report and it is gone (the video runs on by itself from there).
pub const LISTENER_STALE_SECS: f32 = 2.0;

/// A deck the video follows, this frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DeckLock {
    pub deck: u8,
    /// Where the deck is in its track.
    pub playhead_ms: f64,
    pub playing: bool,
    /// The track's length and tempo from its rekordbox metadata (0 unknown).
    pub track_secs: u32,
    pub bpm: f64,
}

impl DeckLock {
    /// Another version of the song: its length is not the video's (and its
    /// tempo is known, to match the video to it).
    pub fn other_version(&self, video_secs: f64) -> bool {
        self.track_secs > 0
            && self.bpm > 0.0
            && (f64::from(self.track_secs) - video_secs).abs() > VERSION_TOLERANCE_SECS
    }

    /// The video position this deck stands for. The PV's own version follows
    /// the playhead; any other loops the video, its beats on the track's.
    pub fn video_ms(&self, offset_ms: f64, video_secs: f64) -> f64 {
        let at = self.playhead_ms + offset_ms;
        if self.other_version(video_secs) {
            (at * self.bpm / ORIGINAL_BPM).rem_euclid(video_secs * 1000.0)
        } else {
            at
        }
    }
}

/// Where the phone that started it is in the audio it plays (already less
/// its output latency), when that was heard.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListenerReport {
    pub position_ms: f64,
    pub playing: bool,
    pub at: Instant,
}

impl ListenerReport {
    pub fn position_at(&self, now: Instant) -> f64 {
        if self.playing {
            self.position_ms + now.saturating_duration_since(self.at).as_secs_f64() * 1000.0
        } else {
            self.position_ms
        }
    }

    pub fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at).as_secs_f32() < LISTENER_STALE_SECS
    }
}

/// Picks the deck Bad Apple follows. A deck qualifies while its loaded track
/// is titled Bad Apple and it is playing, or stopped for less than
/// `DJ_HOLD_SECS` (a pause holds the frame instead of dropping the show).
/// Among several: on-air first, then the tempo master, then the one already
/// followed, then the lowest number.
#[derive(Default)]
pub struct DjFollow {
    last_playing: HashMap<u8, Instant>,
    current: Option<u8>,
}

impl DjFollow {
    pub fn pick(
        &mut self,
        devices: &[PioneerDevice],
        tracks: &HashMap<u8, ProDjLinkTrackInfo>,
        now: Instant,
    ) -> Option<DeckLock> {
        let mut best: Option<((bool, bool, bool, std::cmp::Reverse<u8>), DeckLock)> = None;
        let mut seen = Vec::with_capacity(devices.len());
        for device in devices {
            let track = tracks.get(&device.number);
            let titled = track.is_some_and(|t| !t.loading && is_bad_apple_title(&t.title));
            if !titled {
                continue;
            }
            seen.push(device.number);
            if device.playing {
                self.last_playing.insert(device.number, now);
            }
            let held = self
                .last_playing
                .get(&device.number)
                .is_some_and(|at| now.saturating_duration_since(*at).as_secs_f32() < DJ_HOLD_SECS);
            if !(device.playing || held) {
                continue;
            }
            let Some((playhead_ms, _)) = crate::rhythm::deck_playhead(device, track) else {
                continue;
            };
            let rank = (
                device.on_air,
                device.tempo_master,
                self.current == Some(device.number),
                std::cmp::Reverse(device.number),
            );
            let lock = DeckLock {
                deck: device.number,
                playhead_ms,
                playing: device.playing,
                track_secs: track.map_or(0, |t| t.duration_seconds),
                bpm: track.map_or(0.0, |t| t.bpm),
            };
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, lock));
            }
        }
        // A deck that loaded something else (or left) starts over.
        self.last_playing.retain(|deck, _| seen.contains(deck));
        self.current = best.as_ref().map(|(_, lock)| lock.deck);
        best.map(|(_, lock)| lock)
    }
}

/// What a deck playing the track puts on the array (plans/bad-apple.md,
/// decision 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Look {
    /// The show goes on through the picture's light; the silhouettes are
    /// black (invert swaps them). An element of the VJ's show.
    #[default]
    Mask,
    /// The video itself, in place of the show.
    Video,
}

/// How the takeover maps the picture onto the ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mapping {
    /// The picture is pushed outward around the hole, so the middle of the
    /// frame (where the silhouettes are) lands on the inner LEDs instead of
    /// in the hole.
    #[default]
    Wrap,
    /// The plain picture, centred; the hole hides its middle.
    Flat,
}

/// What drives the frame this render frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Clock {
    /// A deck playing (or holding) the track.
    Deck(DeckLock),
    /// The phone that started it, playing the audio.
    Listener(ListenerReport),
    /// The video's own rate: the operator's start, or after the phone went
    /// quiet (from where it was).
    Free,
}

/// Everything the sim needs from the engine each frame.
pub struct Drive {
    pub pack: Option<Arc<Pack>>,
    pub clock: Clock,
    pub offset_ms: f64,
    /// Hue in turns; negative is white.
    pub hue: f32,
    pub invert: bool,
    pub mapping: Mapping,
}

/// The `GameSim` arm: decodes the frame the clock says and packs it as RGB.
pub struct BadAppleSim {
    started: Instant,
    pack: Option<Arc<Pack>>,
    clock: Clock,
    offset_ms: f64,
    /// Frame on the raster now (`None`: black, before the start / past the end).
    shown: Option<usize>,
    /// What the raster was last packed with, to repack only on change.
    packed_key: Option<(Option<usize>, u32, bool, usize)>,
    grey: Vec<u8>,
    rgb: Vec<u32>,
    lut: [u32; 256],
    lut_key: (u32, bool),
    mapping: Mapping,
    turn: f32,
    dirty: bool,
    error: Option<String>,
}

impl Default for BadAppleSim {
    fn default() -> Self {
        Self::new()
    }
}

impl BadAppleSim {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            pack: None,
            clock: Clock::Free,
            offset_ms: 0.0,
            shown: None,
            packed_key: None,
            grey: vec![0; PIXELS],
            rgb: vec![0; PIXELS],
            lut: [0; 256],
            lut_key: (u32::MAX, false),
            mapping: Mapping::Wrap,
            turn: 0.0,
            dirty: true,
            error: None,
        }
    }

    pub fn drive(&mut self, drive: &Drive) {
        if let (Some(old), Some(new)) = (&self.pack, &drive.pack)
            && !Arc::ptr_eq(old, new)
        {
            // A fresh import while showing: start its free clock over.
            self.started = Instant::now();
        }
        if drive.clock == Clock::Free && self.clock != Clock::Free {
            // Going free (the phone went quiet): carry on from here.
            let at = std::time::Duration::from_secs_f64(self.position_ms().max(0.0) / 1000.0);
            let now = Instant::now();
            self.started = now.checked_sub(at).unwrap_or(now);
        }
        self.pack = drive.pack.clone();
        self.clock = drive.clock;
        self.offset_ms = drive.offset_ms;
        self.mapping = drive.mapping;
        let key = (drive.hue.to_bits(), drive.invert);
        if key != self.lut_key {
            self.lut_key = key;
            self.lut = tint_lut(drive.hue, drive.invert);
            self.packed_key = None;
        }
    }

    /// Where the video is, ms, by the current clock.
    pub fn position_ms(&self) -> f64 {
        match self.clock {
            Clock::Deck(lock) => match &self.pack {
                Some(pack) => lock.video_ms(self.offset_ms, pack.duration_secs()),
                None => lock.playhead_ms + self.offset_ms,
            },
            Clock::Listener(report) => report.position_at(Instant::now()),
            Clock::Free => self.started.elapsed().as_secs_f64() * 1000.0,
        }
    }

    pub fn tick(&mut self) {
        let Some(pack) = self.pack.clone() else {
            self.shown = None;
            return;
        };
        self.shown = pack.frame_at_ms(self.position_ms());
        let key = (self.shown, self.lut_key.0, self.lut_key.1, Arc::as_ptr(&pack) as usize);
        if self.packed_key == Some(key) {
            return;
        }
        self.packed_key = Some(key);
        match self.shown {
            Some(i) => {
                if let Err(e) = pack.frame(i, &mut self.grey) {
                    // Parse decoded every frame once, so this is memory gone
                    // bad; end the takeover rather than show garbage.
                    self.error = Some(format!("frame {} would not decode: {e}", i + 1));
                    return;
                }
                for (rgb, &g) in self.rgb.iter_mut().zip(&self.grey) {
                    *rgb = self.lut[g as usize];
                }
            }
            None => self.rgb.fill(self.lut[0]),
        }
        self.dirty = true;
    }

    pub fn pack_cells(&self) -> Vec<u32> {
        self.rgb.clone()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn face(&mut self, angle: f32) {
        self.turn = angle.rem_euclid(std::f32::consts::TAU);
    }

    pub fn turn(&self) -> f32 {
        self.turn
    }

    /// Shader raster style: 3 wraps around the hole, 4 is flat.
    pub fn style(&self) -> u32 {
        match self.mapping {
            Mapping::Wrap => 3,
            Mapping::Flat => 4,
        }
    }

    /// A start ends with the video; a deck's never does (it lets go when the
    /// deck stops, in the engine).
    pub fn expired(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(e.clone());
        }
        let Some(pack) = &self.pack else {
            return Some("no Bad Apple video is imported".into());
        };
        match self.clock {
            Clock::Free | Clock::Listener(_) if self.position_ms() >= pack.duration_secs() * 1000.0 => {
                Some("the video ended".into())
            }
            _ => None,
        }
    }

    pub fn status(&self) -> crate::protocol::BadApplePlaying {
        let frames = self.pack.as_ref().map_or(0, |p| p.frames() as u32);
        crate::protocol::BadApplePlaying {
            frame: self.shown.map_or(0, |i| i as u32 + 1),
            frames,
            position_secs: (self.position_ms() / 1000.0) as f32,
            deck: match self.clock {
                Clock::Deck(lock) => Some(lock.deck),
                _ => None,
            },
            paused: match self.clock {
                Clock::Deck(lock) => !lock.playing,
                Clock::Listener(report) => !report.playing,
                Clock::Free => false,
            },
            listener: matches!(self.clock, Clock::Listener(_)),
            other_version: match (self.clock, &self.pack) {
                (Clock::Deck(lock), Some(pack)) => lock.other_version(pack.duration_secs()),
                _ => false,
            },
        }
    }

    pub fn detail(&self) -> String {
        let at = self.position_ms() / 1000.0;
        let at = format!("{}:{:02}", (at.max(0.0) / 60.0) as u32, at.max(0.0) as u32 % 60);
        match self.clock {
            Clock::Deck(lock) if !lock.playing => format!("deck {} paused at {at}", lock.deck),
            Clock::Deck(lock) => format!("following deck {} · {at}", lock.deck),
            Clock::Listener(report) if !report.playing => format!("paused on the phone at {at}"),
            Clock::Listener(_) => format!("with the phone's audio · {at}"),
            Clock::Free => format!("{at}"),
        }
    }
}

/// Grey → packed RGB (`r | g<<8 | b<<16`): white, or the hue at full
/// saturation; inverted on request.
fn tint_lut(hue: f32, invert: bool) -> [u32; 256] {
    let mut lut = [0u32; 256];
    for (g, slot) in lut.iter_mut().enumerate() {
        let v = if invert { 255 - g } else { g } as f32 / 255.0;
        *slot = if hue < 0.0 {
            let c = (v * 255.0 + 0.5) as u32;
            c | (c << 8) | (c << 16)
        } else {
            crate::game::hsv_to_packed_rgb(hue, 1.0, v)
        };
    }
    lut
}

/// The current frame for patch nodes: a 256² RGBA media cell with the 4:3
/// picture in the middle rows and transparent bars above and below (Texture
/// sample shows outside-the-picture as transparent).
pub fn media_cell(grey: &[u8], out: &mut Vec<u8>) {
    let size = empyrean_patch::abi::IMAGE_SIZE;
    out.clear();
    out.resize(size * size * 4, 0);
    let top = (size - HEIGHT) / 2;
    for (y, row) in grey.chunks_exact(WIDTH).enumerate() {
        let base = ((top + y) * size) * 4;
        for (x, &g) in row.iter().enumerate() {
            let at = base + x * 4;
            out[at..at + 4].copy_from_slice(&[g, g, g, 255]);
        }
    }
}

/// Builds a pack a frame at a time, compressing as it goes (a whole video of
/// raw frames would be hundreds of megabytes).
#[derive(Default)]
pub struct PackBuilder {
    blobs: Vec<Arc<[u8]>>,
}

impl PackBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.blobs.len()
    }

    /// Append one WIDTH × HEIGHT grey frame (not checked here: `Pack::parse`
    /// refuses a pack with a frame of any other size).
    pub fn push(&mut self, grey: &[u8]) {
        self.blobs.push(miniz_oxide::deflate::compress_to_vec(grey, 6).into());
    }

    /// Show the last frame again (a frame the video's encoder dropped). Black
    /// when there is none yet.
    pub fn repeat_last(&mut self) {
        match self.blobs.last() {
            Some(last) => self.blobs.push(last.clone()),
            None => self.push(&[0; PIXELS]),
        }
    }

    pub fn finish(self, title: &str, fps_milli: u32) -> Vec<u8> {
        let mut cut = title.len().min(MAX_TITLE_BYTES);
        while !title.is_char_boundary(cut) {
            cut -= 1;
        }
        let title = &title[..cut];
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(WIDTH as u16).to_le_bytes());
        out.extend_from_slice(&(HEIGHT as u16).to_le_bytes());
        out.extend_from_slice(&fps_milli.to_le_bytes());
        out.extend_from_slice(&(self.blobs.len() as u32).to_le_bytes());
        out.extend_from_slice(&(title.len() as u16).to_le_bytes());
        out.extend_from_slice(title.as_bytes());
        let mut at = 0u32;
        out.extend_from_slice(&at.to_le_bytes());
        for blob in &self.blobs {
            at += blob.len() as u32;
            out.extend_from_slice(&at.to_le_bytes());
        }
        for blob in &self.blobs {
            out.extend_from_slice(blob);
        }
        out
    }
}

/// Build a pack from whole frames (tests, and the smoke binary).
pub fn encode_pack(title: &str, fps_milli: u32, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut pack = PackBuilder::new();
    for frame in frames {
        pack.push(frame);
    }
    pack.finish(title, fps_milli)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn frames(n: usize) -> Vec<Vec<u8>> {
        (0..n)
            .map(|i| {
                let mut f = vec![0u8; PIXELS];
                // A white bar that moves one column per frame.
                for y in 0..HEIGHT {
                    f[y * WIDTH + i % WIDTH] = 255;
                }
                f
            })
            .collect()
    }

    #[test]
    fn a_pack_round_trips_and_decodes_every_frame() {
        let bytes = encode_pack("Bad Apple!!", 30_000, &frames(5));
        let pack = Pack::parse(&bytes).unwrap();
        assert_eq!(pack.title, "Bad Apple!!");
        assert_eq!(pack.frames(), 5);
        assert_eq!(pack.fps(), 30.0);
        let mut grey = vec![0; PIXELS];
        pack.frame(3, &mut grey).unwrap();
        assert_eq!(grey[3], 255);
        assert_eq!(grey[2], 0);
        assert_eq!(grey[WIDTH + 3], 255);
    }

    #[test]
    fn broken_packs_are_refused() {
        let good = encode_pack("x", 30_000, &frames(3));
        assert!(Pack::parse(b"not a pack at all, no").is_err());
        assert!(Pack::parse(&good[..good.len() - 1]).is_err(), "truncated data");
        let mut wrong_size = good.clone();
        wrong_size[8] = 128;
        assert!(Pack::parse(&wrong_size).unwrap_err().contains("expected 256×192"));
        let mut corrupt = good.clone();
        let n = corrupt.len();
        corrupt[n - 3] ^= 0xff;
        corrupt[n - 2] ^= 0xff;
        assert!(Pack::parse(&corrupt).is_err(), "a frame that does not inflate");
        let short = encode_pack("x", 30_000, &[vec![0u8; PIXELS - 1]]);
        assert!(Pack::parse(&short).unwrap_err().contains("pixels"));
    }

    #[test]
    fn frames_follow_the_clock_and_end_with_the_video() {
        let pack = Pack::parse(&encode_pack("x", 30_000, &frames(30))).unwrap();
        assert_eq!(pack.frame_at_ms(-1.0), None);
        assert_eq!(pack.frame_at_ms(0.0), Some(0));
        assert_eq!(pack.frame_at_ms(34.0), Some(1));
        assert_eq!(pack.frame_at_ms(999.0), Some(29));
        assert_eq!(pack.frame_at_ms(1000.0), None);
    }

    #[test]
    fn titles_match_loosely() {
        assert!(is_bad_apple_title("Bad Apple!!"));
        assert!(is_bad_apple_title("Bad Apple!! feat. nomico"));
        assert!(is_bad_apple_title("bad_apple (PV edit)"));
        assert!(is_bad_apple_title("BAD APPLE"));
        assert!(!is_bad_apple_title("Bad Applause"));
        assert!(!is_bad_apple_title(""));
    }

    fn deck(number: u8, playing: bool, on_air: bool, ms: f64) -> PioneerDevice {
        PioneerDevice {
            number,
            playing,
            on_air,
            precise_playhead_ms: Some(ms),
            ..Default::default()
        }
    }

    fn track(title: &str) -> ProDjLinkTrackInfo {
        ProDjLinkTrackInfo {
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_follower_picks_the_deck_playing_the_track() {
        let mut follow = DjFollow::default();
        let now = Instant::now();
        let tracks = HashMap::from([(1, track("Strobe")), (2, track("Bad Apple!!"))]);
        let devices = [deck(1, true, true, 5_000.0), deck(2, true, false, 12_000.0)];
        let lock = follow.pick(&devices, &tracks, now).unwrap();
        assert_eq!((lock.deck, lock.playhead_ms, lock.playing), (2, 12_000.0, true));

        // Two decks on it: the one on air wins.
        let tracks = HashMap::from([(1, track("Bad Apple!!")), (2, track("Bad Apple!!"))]);
        assert_eq!(follow.pick(&devices, &tracks, now).unwrap().deck, 1);

        // Nobody playing it, and nobody ever did: nothing.
        let mut fresh = DjFollow::default();
        let idle = [deck(2, false, true, 0.0)];
        assert_eq!(fresh.pick(&idle, &tracks, now), None);
    }

    #[test]
    fn a_pause_holds_the_frame_then_lets_go() {
        let mut follow = DjFollow::default();
        let t0 = Instant::now();
        let tracks = HashMap::from([(3, track("Bad Apple!!"))]);
        assert!(follow.pick(&[deck(3, true, true, 1_000.0)], &tracks, t0).is_some());
        let paused = [deck(3, false, true, 1_200.0)];
        let held = follow
            .pick(&paused, &tracks, t0 + Duration::from_secs(2))
            .unwrap();
        assert!(!held.playing);
        assert_eq!(held.playhead_ms, 1_200.0);
        let late = t0 + Duration::from_secs_f32(DJ_HOLD_SECS + 0.5);
        assert_eq!(follow.pick(&paused, &tracks, late), None);
        // A different track on that deck forgets it ever played.
        let other = HashMap::from([(3, track("Something else"))]);
        assert_eq!(follow.pick(&[deck(3, true, true, 0.0)], &other, late), None);
        assert!(follow.last_playing.is_empty());
    }

    fn drive(pack: &Arc<Pack>, clock: Clock) -> Drive {
        Drive {
            pack: Some(pack.clone()),
            clock,
            offset_ms: 0.0,
            hue: -1.0,
            invert: false,
            mapping: Mapping::Wrap,
        }
    }

    #[test]
    fn the_sim_shows_the_decks_frame_tinted() {
        let pack = Arc::new(Pack::parse(&encode_pack("x", 30_000, &frames(60))).unwrap());
        let mut sim = BadAppleSim::new();
        let lock = DeckLock { deck: 2, playhead_ms: 1_000.0, playing: true, ..Default::default() };
        sim.drive(&drive(&pack, Clock::Deck(lock)));
        sim.tick();
        assert!(sim.take_dirty());
        let rgb = sim.pack_cells();
        assert_eq!(rgb[30], 0xff_ffff, "frame 30's bar is white");
        assert_eq!(rgb[29], 0);
        assert_eq!(sim.status().frame, 31);
        assert_eq!(sim.status().deck, Some(2));
        // Same frame again: nothing to upload.
        sim.tick();
        assert!(!sim.take_dirty());
        // A red tint, inverted.
        let mut d = drive(&pack, Clock::Deck(lock));
        d.hue = 0.0;
        d.invert = true;
        sim.drive(&d);
        sim.tick();
        assert!(sim.take_dirty());
        let rgb = sim.pack_cells();
        assert_eq!(rgb[30], 0, "inverted: the bar is dark");
        assert_eq!(rgb[29], 0xff, "inverted: the rest is red");
        // A deck never ends the takeover, even past the video.
        let past = DeckLock { playhead_ms: 10_000.0, ..lock };
        sim.drive(&drive(&pack, Clock::Deck(past)));
        sim.tick();
        assert_eq!(sim.expired(), None);
        assert_eq!(sim.status().frame, 0);
    }

    #[test]
    fn the_operators_start_ends_with_the_video() {
        let pack = Arc::new(Pack::parse(&encode_pack("x", 30_000, &frames(3))).unwrap());
        let mut sim = BadAppleSim::new();
        sim.drive(&drive(&pack, Clock::Free));
        assert_eq!(sim.expired(), None);
        sim.started = Instant::now() - Duration::from_millis(200);
        assert_eq!(sim.expired().as_deref(), Some("the video ended"));
        let mut empty = BadAppleSim::new();
        empty.drive(&Drive { pack: None, ..drive(&pack, Clock::Free) });
        assert!(empty.expired().unwrap().contains("no Bad Apple video"));
    }

    #[test]
    fn another_version_loops_on_its_beats() {
        // The PV's own length (within 10 s): the playhead, plus the offset.
        let own = DeckLock { playhead_ms: 60_000.0, track_secs: 225, bpm: 138.0, ..Default::default() };
        assert!(!own.other_version(219.0));
        assert_eq!(own.video_ms(500.0, 219.0), 60_500.0);
        // A 6-minute 170 BPM remix: the video runs 170/138 as fast, looped.
        let remix = DeckLock { playhead_ms: 200_000.0, track_secs: 360, bpm: 170.0, ..Default::default() };
        assert!(remix.other_version(219.0));
        let expected = (200_000.0 * 170.0 / 138.0) % 219_000.0;
        assert!((remix.video_ms(0.0, 219.0) - expected).abs() < 1e-6);
        // No metadata: nothing to match tempo to, so the playhead.
        let unknown = DeckLock { playhead_ms: 1_000.0, ..Default::default() };
        assert!(!unknown.other_version(219.0));
    }

    #[test]
    fn the_phone_is_the_clock_then_the_video_runs_on() {
        let pack = Arc::new(Pack::parse(&encode_pack("x", 30_000, &frames(300))).unwrap());
        let mut sim = BadAppleSim::new();
        let heard = Instant::now() - Duration::from_millis(100);
        let report = ListenerReport { position_ms: 5_000.0, playing: true, at: heard };
        sim.drive(&drive(&pack, Clock::Listener(report)));
        let at = sim.position_ms();
        assert!((5_100.0..5_200.0).contains(&at), "extrapolated from the report: {at}");
        assert!(sim.status().listener);
        // Paused on the phone: the picture holds.
        let paused = ListenerReport { playing: false, ..report };
        sim.drive(&drive(&pack, Clock::Listener(paused)));
        assert_eq!(sim.position_ms(), 5_000.0);
        assert!(sim.status().paused);
        // The phone goes quiet: the video carries on from where it was.
        sim.drive(&drive(&pack, Clock::Free));
        let on = sim.position_ms();
        assert!((5_000.0..5_100.0).contains(&on), "carried on from 5 s: {on}");
        assert!(report.fresh(Instant::now()));
        assert!(!ListenerReport { at: Instant::now() - Duration::from_secs(3), ..report }.fresh(Instant::now()));
        // Past the end of the audio, the phone's run ends with the video.
        let done = ListenerReport { position_ms: 10_500.0, playing: true, at: Instant::now() };
        sim.drive(&drive(&pack, Clock::Listener(done)));
        assert_eq!(sim.expired().as_deref(), Some("the video ended"));
    }

    #[test]
    fn the_media_cell_letterboxes_the_picture() {
        let mut grey = vec![0u8; PIXELS];
        grey[0] = 200;
        let mut cell = Vec::new();
        media_cell(&grey, &mut cell);
        let size = empyrean_patch::abi::IMAGE_SIZE;
        assert_eq!(cell.len(), size * size * 4);
        assert_eq!(&cell[..4], &[0, 0, 0, 0], "the bar above is transparent");
        let first = 32 * size * 4;
        assert_eq!(&cell[first..first + 4], &[200, 200, 200, 255]);
    }

    #[test]
    fn store_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("egba-test-{}", std::process::id()));
        let _ = remove(&dir);
        assert!(load(&dir).unwrap().is_none());
        let bytes = encode_pack("Bad Apple!!", 30_000, &frames(2));
        store(&dir, &bytes).unwrap();
        assert_eq!(load(&dir).unwrap().unwrap().frames(), 2);
        assert!(store(&dir, b"garbage").is_err());
        assert_eq!(load(&dir).unwrap().unwrap().frames(), 2, "a refused upload keeps the old one");
        remove(&dir).unwrap();
        assert!(load(&dir).unwrap().is_none());
        let _ = std::fs::remove_dir(&dir);
    }
}
