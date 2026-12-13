//! "Why are the lights dark?": what stands between the rendered show and the
//! rig, measured where it matters.
//!
//! The preview is taken BEFORE the output fade, gamma and every sACN gate, so
//! an on-screen array that looks lit proves nothing about the wire. This module
//! keeps what the panel needs and nothing else did:
//!
//! - a wire-side meter: max and mean channel level of the frames handed to the
//!   sACN sender (after the output-on fade, before gamma), 10 Hz, 30 s history;
//! - every output gate's state and when it last changed (`since_secs`), tracked
//!   independently of any journal so "off for 14 min" still answers after the
//!   30 s journal has rolled over;
//! - gate flips, sACN error episodes and sACN rivals written to the Report
//!   recorder's timeline, which doubles as the cause journal
//!   (`report::EVENT_WINDOW_SECS`). A flip carries the operator who caused it
//!   when an action on the timeline explains it.
//!
//! `status.light_path` carries the small "now" block in every status;
//! `light_report` (admin) adds the history and the journal.

use crate::protocol::SacnPeer;
use crate::report::{Recorder, TimelineEvent};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// Meter and gate sampling rate: 10 Hz.
const SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
/// How far back `light_report` looks: history and journal alike.
pub const HISTORY_SECS: f32 = 30.0;
const HISTORY_LEN: usize = 300; // HISTORY_SECS at 10 Hz
/// An operator action this recent explains a gate flip that matches it.
const ATTRIBUTION_SECS: f32 = 3.0;
/// An sACN error episode ends only after this long without the error: a
/// failing destination that is only sent to now and then (discovery) must
/// not journal a recovery between attempts.
const ERROR_CLEAR_SECS: f32 = 5.0;
/// Timeline kinds left out of `light_report`'s journal: play input (it cannot
/// darken the rig and would bury the rest), and the operator kinds whose
/// effect a gate flip already reports, with the operator's name on it.
const JOURNAL_SKIP: &[&str] = &[
    "paint",
    "effect",
    "game_input",
    "game_key",
    "sacn",
    "test_mode",
    "game_mode",
];

/// Channel level of a frame, 0..1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Level {
    /// The brightest channel.
    pub max: f32,
    /// The average over every channel of the frame.
    pub mean: f32,
}

/// Measure one wire frame (RGB bytes).
pub fn frame_level(wire: &[u8]) -> Level {
    if wire.is_empty() {
        return Level::default();
    }
    let max = wire.iter().copied().max().unwrap_or(0);
    let sum: u64 = wire.iter().map(|&b| u64::from(b)).sum();
    Level {
        max: f32::from(max) / 255.0,
        mean: (sum as f64 / (wire.len() as f64 * 255.0)) as f32,
    }
}

/// The engine's per-sample accumulator: every frame sent in a 100 ms window
/// folds into one sample (the brightest max, the average mean).
#[derive(Debug, Default)]
pub struct WireMeter {
    max: f32,
    mean_sum: f64,
    frames: u32,
    last: Level,
}

impl WireMeter {
    /// A frame went on the wire.
    pub fn frame(&mut self, level: Level) {
        self.max = self.max.max(level.max);
        self.mean_sum += f64::from(level.mean);
        self.frames += 1;
        self.last = level;
    }

    /// Close the window. Not sending reads 0: nothing reached the rig. Sending
    /// with no frame this window (a low output rate cap) repeats the last
    /// frame, which receivers are still holding.
    pub fn take(&mut self, sending: bool) -> Level {
        let level = if !sending {
            Level::default()
        } else if self.frames == 0 {
            self.last
        } else {
            Level {
                max: self.max,
                mean: (self.mean_sum / f64::from(self.frames)) as f32,
            }
        };
        let last = if sending { self.last } else { Level::default() };
        *self = Self {
            last,
            ..Self::default()
        };
        level
    }
}

/// Everything that keeps sACN off the wire besides the output switch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Holds {
    /// Taking over from an older instance (`sacn_hold`): we must not send
    /// before it has stopped.
    pub startup: bool,
    /// Following a leader over the network (`peer_hold`).
    pub follower: bool,
    /// A backup transmission yielded because our CID reappeared on the wire.
    pub split_brain: bool,
    /// The last window closed on a live show; dark until resumed.
    pub close_grace: bool,
    /// Handed over to a successor instance; this one never sends again.
    pub leaving: bool,
    /// Output stopped without E1.31 termination because a peer carries the
    /// same stream on (a backup yielding to its leader). Cleared on sending.
    pub silent_stop: bool,
}

/// `status.light_path`: the output chain as the engine saw it last sample.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LightPath {
    /// sACN is going out: output on and no hold. The engine's own predicate.
    pub sending: bool,
    pub holds: Holds,
    /// The master the GPU multiplied by: guardrail-slewed fader (or a show
    /// crossfade's), times the DJ LINK master-drop and audio-follow factors.
    pub effective_master: f32,
    /// The DJ LINK master-drop blackout is latched (targets 0.015).
    pub master_drop_latched: bool,
    /// Audio-follow brightness multiplier (1 = not dimming; floor 0.18).
    pub audio_follow: f32,
    /// Output-on fade, 0..1 (wire only; the preview never fades).
    pub output_fade: f32,
    /// Layers actually reaching the frame: enabled, visible, not walked off.
    pub layers_live: u32,
    /// The layer walk is moving layers in and out of the mix.
    pub walk_active: bool,
    /// Wire level of the last sample (0 when not sending).
    pub level: Level,
    /// Seconds since each gate last changed: `sending`, `output_enabled`,
    /// each hold, `master_drop_latched`, `test_mode`, `game`, `patch_active`.
    /// A gate that has not changed since startup is absent.
    pub since_secs: BTreeMap<String, f32>,
}

/// One sample's worth of what the engine knows. `path.level` and
/// `path.since_secs` are filled in by the monitor.
#[derive(Debug, Clone, Default)]
pub struct Observation {
    pub path: LightPath,
    pub output_enabled: bool,
    pub test_mode: bool,
    pub game: bool,
    pub patch_active: bool,
    /// The sACN sender's bind/send error, if any.
    pub sacn_error: Option<String>,
}

impl Observation {
    /// Order matters: `output_enabled` is looked at before `sending`, which
    /// inherits its operator.
    fn gates(&self) -> [(&'static str, bool); 12] {
        let h = self.path.holds;
        [
            ("output_enabled", self.output_enabled),
            ("sending", self.path.sending),
            ("startup", h.startup),
            ("follower", h.follower),
            ("split_brain", h.split_brain),
            ("close_grace", h.close_grace),
            ("leaving", h.leaving),
            ("silent_stop", h.silent_stop),
            ("master_drop_latched", self.path.master_drop_latched),
            ("test_mode", self.test_mode),
            ("game", self.game),
            ("patch_active", self.patch_active),
        ]
    }
}

/// `light_report`'s reply.
#[derive(Debug, Clone, Serialize)]
pub struct LightReport {
    pub now: LightPath,
    /// 10 Hz wire level, last 30 s, oldest first.
    pub history: Vec<HistoryPoint>,
    /// Cause journal, last 30 s, oldest first.
    pub journal: Vec<JournalEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryPoint {
    pub ago_ms: u32,
    pub max: f32,
    pub mean: f32,
    pub sending: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct JournalEntry {
    pub ago_ms: u32,
    pub kind: String,
    pub detail: serde_json::Value,
    /// The device whose action it was; absent for system events.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}

struct Sample {
    at: Instant,
    level: Level,
    sending: bool,
}

struct Gate {
    on: bool,
    changed: Option<Instant>,
}

#[derive(Default)]
struct ErrorEpisode {
    error: Option<String>,
    clear_since: Option<Instant>,
}

impl ErrorEpisode {
    /// Feed the current error. Returns `Some(Some(e))` when an episode starts
    /// and `Some(None)` when one ends (the error absent for `ERROR_CLEAR_SECS`).
    fn step(&mut self, now: Instant, error: Option<&str>) -> Option<Option<String>> {
        match (error, self.error.is_some()) {
            (Some(e), false) => {
                self.error = Some(e.to_owned());
                self.clear_since = None;
                Some(Some(e.to_owned()))
            }
            (Some(_), true) => {
                self.clear_since = None;
                None
            }
            (None, true) => {
                let since = *self.clear_since.get_or_insert(now);
                if now.duration_since(since).as_secs_f32() >= ERROR_CLEAR_SECS {
                    self.error = None;
                    self.clear_since = None;
                    Some(None)
                } else {
                    None
                }
            }
            (None, false) => None,
        }
    }
}

#[derive(Default)]
struct Inner {
    history: VecDeque<Sample>,
    gates: BTreeMap<&'static str, Gate>,
    path: LightPath,
    sacn_error: ErrorEpisode,
    next_sample: Option<Instant>,
}

impl Inner {
    fn since_secs(&self, now: Instant) -> BTreeMap<String, f32> {
        self.gates
            .iter()
            .filter_map(|(name, g)| {
                g.changed
                    .map(|at| ((*name).to_owned(), now.saturating_duration_since(at).as_secs_f32()))
            })
            .collect()
    }
}

/// A gate that flipped this sample, for the journal.
struct Flip {
    gate: &'static str,
    on: bool,
    client: Option<String>,
}

/// Shared between the engine (writer, 10 Hz), status and `light_report`.
#[derive(Default)]
pub struct LightMonitor {
    inner: Mutex<Inner>,
}

impl LightMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// True at most 10 times a second; the engine asks every frame.
    pub fn sample_due(&self, now: Instant) -> bool {
        let mut inner = self.inner.lock();
        let next = inner.next_sample.get_or_insert(now);
        if now < *next {
            return false;
        }
        let interval = SAMPLE_INTERVAL;
        *next += interval;
        // After a stall the schedule restarts from now rather than bursting
        // to catch up.
        if *next <= now {
            *next = now + interval;
        }
        true
    }

    /// Record one sample: the meter reading, every gate, and the journal
    /// entries for whatever changed since the last one.
    pub fn observe(&self, now: Instant, mut obs: Observation, level: Level, recorder: &Recorder) {
        obs.path.level = level;
        let gates = obs.gates();
        let mut flips = Vec::new();
        let sacn_error_change;
        {
            let mut inner = self.inner.lock();
            inner.history.push_back(Sample {
                at: now,
                level,
                sending: obs.path.sending,
            });
            while inner.history.len() > HISTORY_LEN {
                inner.history.pop_front();
            }
            for (gate, on) in gates {
                let g = inner.gates.entry(gate).or_insert(Gate { on, changed: None });
                if g.on != on {
                    g.on = on;
                    g.changed = Some(now);
                    flips.push(Flip {
                        gate,
                        on,
                        client: None,
                    });
                }
            }
            sacn_error_change = inner.sacn_error.step(now, obs.sacn_error.as_deref());
            obs.path.since_secs = inner.since_secs(now);
            inner.path = obs.path;
        }
        // Journal outside the lock: attribution reads the recorder.
        let mut output_client = None;
        for flip in &mut flips {
            flip.client = if flip.gate == "sending" {
                output_client.clone()
            } else {
                recorder
                    .find_recent(ATTRIBUTION_SECS, |e| explains(e, flip.gate, flip.on))
                    .map(|e| e.client)
            };
            if flip.gate == "output_enabled" {
                output_client.clone_from(&flip.client);
            }
            recorder.event(
                "gate",
                flip.client.as_deref().unwrap_or(""),
                json!({ "gate": flip.gate, "on": flip.on }),
            );
        }
        match sacn_error_change {
            Some(Some(error)) => recorder.system("sacn_error", json!({ "error": error })),
            Some(None) => recorder.system("sacn_error", json!({ "error": null, "recovered": true })),
            None => {}
        }
    }

    /// The light path as of the last sample, `since_secs` aged to now.
    pub fn now(&self) -> LightPath {
        let inner = self.inner.lock();
        let mut path = inner.path.clone();
        path.since_secs = inner.since_secs(Instant::now());
        path
    }

    pub fn report(&self, recorder: &Recorder) -> LightReport {
        let now = Instant::now();
        let (now_path, history) = {
            let inner = self.inner.lock();
            let mut path = inner.path.clone();
            path.since_secs = inner.since_secs(now);
            let history = inner
                .history
                .iter()
                .filter(|s| now.saturating_duration_since(s.at).as_secs_f32() <= HISTORY_SECS)
                .map(|s| HistoryPoint {
                    ago_ms: ms(now.saturating_duration_since(s.at).as_secs_f32()),
                    max: s.level.max,
                    mean: s.level.mean,
                    sending: s.sending,
                })
                .collect();
            (path, history)
        };
        let (t_now, events) = recorder.recent_events(HISTORY_SECS);
        LightReport {
            now: now_path,
            history,
            journal: journal(t_now, events),
        }
    }
}

fn ms(secs: f32) -> u32 {
    (secs.max(0.0) * 1000.0).round() as u32
}

fn journal(t_now: f32, events: Vec<TimelineEvent>) -> Vec<JournalEntry> {
    events
        .into_iter()
        .filter(|e| !JOURNAL_SKIP.contains(&e.kind.as_str()))
        .map(|e| JournalEntry {
            ago_ms: ms(t_now - e.t),
            kind: e.kind,
            detail: e.detail,
            client: (!e.client.is_empty()).then_some(e.client),
        })
        .collect()
}

/// Does operator action `e` explain `gate` turning `on`? Only actions that
/// set that gate directly count; a flip nothing explains stays unattributed.
fn explains(e: &TimelineEvent, gate: &str, on: bool) -> bool {
    if e.client.is_empty() {
        return false;
    }
    match (gate, e.kind.as_str()) {
        ("output_enabled", "sacn") => e.detail["enabled"] == on,
        ("output_enabled", "config") => e.detail["output_enabled"] == on,
        ("test_mode", "test_mode") => e.detail["active"] == on,
        ("game", "game_mode") => e.detail["game"].is_null() != on,
        ("patch_active", "patch_activate") => e.detail["id"].is_null() != on,
        _ => false,
    }
}

/// Journal what changed among the other sACN sources on the wire: one
/// appearing or going, and one starting or stopping to win or merge with us.
pub fn journal_sacn_peers(recorder: &Recorder, before: &[SacnPeer], after: &[SacnPeer]) {
    for detail in sacn_peer_changes(before, after) {
        recorder.system("sacn_peer", detail);
    }
}

fn sacn_peer_changes(before: &[SacnPeer], after: &[SacnPeer]) -> Vec<serde_json::Value> {
    fn standing(p: &SacnPeer) -> &'static str {
        if p.wins {
            "wins"
        } else if p.ties {
            "merges"
        } else {
            "present"
        }
    }
    let detail = |p: &SacnPeer, change: &str| {
        json!({
            "change": change,
            "standing": standing(p),
            "cid": p.cid,
            "name": p.source_name,
            "ip": p.from_ip,
            "priority": p.priority,
            "our_priority": p.our_priority,
            "overlapping": p.overlapping.len(),
            "preview_only": p.preview_only,
        })
    };
    let mut out = Vec::new();
    for p in after {
        match before.iter().find(|b| b.cid == p.cid) {
            None => out.push(detail(p, "appeared")),
            Some(b) if standing(b) != standing(p) => out.push(detail(
                p,
                match standing(p) {
                    "wins" => "started_winning",
                    "merges" => "started_merging",
                    _ => "stopped_contending",
                },
            )),
            Some(_) => {}
        }
    }
    for b in before {
        if !after.iter().any(|p| p.cid == b.cid) {
            out.push(detail(b, "gone"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn lit() -> Observation {
        Observation {
            path: LightPath {
                sending: true,
                effective_master: 1.0,
                audio_follow: 1.0,
                output_fade: 1.0,
                ..LightPath::default()
            },
            output_enabled: true,
            ..Observation::default()
        }
    }

    #[test]
    fn frame_level_reads_max_and_mean() {
        assert_eq!(frame_level(&[]), Level::default());
        let l = frame_level(&[0, 255, 0, 255]);
        assert_eq!(l.max, 1.0);
        assert!((l.mean - 0.5).abs() < 1e-6);
        let dim = frame_level(&[51; 30]);
        assert!((dim.max - 0.2).abs() < 1e-6 && (dim.mean - 0.2).abs() < 1e-6);
    }

    #[test]
    fn wire_meter_folds_a_window_and_reads_zero_when_not_sending() {
        let mut m = WireMeter::default();
        m.frame(Level { max: 0.4, mean: 0.1 });
        m.frame(Level { max: 0.8, mean: 0.3 });
        let w = m.take(true);
        assert_eq!(w.max, 0.8);
        assert!((w.mean - 0.2).abs() < 1e-6);
        // A window with no send (a low rate cap) holds the last frame.
        assert_eq!(m.take(true), Level { max: 0.8, mean: 0.3 });
        // Not sending is dark, and forgets the last frame.
        m.frame(Level { max: 0.5, mean: 0.5 });
        assert_eq!(m.take(false), Level::default());
        assert_eq!(m.take(true), Level::default());
    }

    #[test]
    fn sampling_is_paced_at_ten_hertz() {
        let mon = LightMonitor::new();
        let t0 = Instant::now();
        assert!(mon.sample_due(t0));
        assert!(!mon.sample_due(at(t0, 50)));
        assert!(mon.sample_due(at(t0, 100)));
        // A stall does not burst-catch-up.
        assert!(mon.sample_due(at(t0, 2000)));
        assert!(!mon.sample_due(at(t0, 2050)));
    }

    #[test]
    fn since_tracks_only_real_changes() {
        let mon = LightMonitor::new();
        let rec = Recorder::new();
        let t0 = Instant::now();
        mon.observe(t0, lit(), Level { max: 1.0, mean: 0.5 }, &rec);
        // First sight of a gate is not a change.
        assert!(mon.inner.lock().since_secs(t0).is_empty());
        assert!(rec.recent_events(30.0).1.is_empty());

        let mut off = lit();
        off.output_enabled = false;
        off.path.sending = false;
        mon.observe(at(t0, 1000), off.clone(), Level::default(), &rec);
        mon.observe(at(t0, 1100), off, Level::default(), &rec);
        let since = mon.inner.lock().since_secs(at(t0, 4000));
        assert_eq!(since.len(), 2, "{since:?}");
        assert!((since["sending"] - 3.0).abs() < 1e-3);
        assert!((since["output_enabled"] - 3.0).abs() < 1e-3);

        let gates: Vec<_> = rec.recent_events(30.0).1.into_iter().map(|e| e.detail).collect();
        assert_eq!(
            gates,
            [
                json!({"gate": "output_enabled", "on": false}),
                json!({"gate": "sending", "on": false}),
            ]
        );
        assert_eq!(mon.inner.lock().history.len(), 3);
    }

    #[test]
    fn a_flip_names_the_operator_whose_action_explains_it() {
        let mon = LightMonitor::new();
        let rec = Recorder::new();
        let t0 = Instant::now();
        mon.observe(t0, lit(), Level::default(), &rec);
        rec.event("sacn", "Layout test", json!({"enabled": false}));
        let mut off = lit();
        off.output_enabled = false;
        off.path.sending = false;
        off.path.holds.startup = true; // nobody's action
        mon.observe(at(t0, 100), off, Level::default(), &rec);

        let report = mon.report(&rec);
        let gate = |name: &str| {
            report
                .journal
                .iter()
                .find(|e| e.kind == "gate" && e.detail["gate"] == name)
                .unwrap_or_else(|| panic!("{name} journaled"))
                .clone()
        };
        assert_eq!(gate("output_enabled").client.as_deref(), Some("Layout test"));
        assert_eq!(gate("sending").client.as_deref(), Some("Layout test"));
        assert_eq!(gate("startup").client, None);
        // The operator's own entry is superseded by the gate flip.
        assert!(report.journal.iter().all(|e| e.kind != "sacn"));
        // A stale or contrary action explains nothing.
        let stale = TimelineEvent {
            t: 0.0,
            kind: "sacn".into(),
            client: "x".into(),
            detail: json!({"enabled": true}),
        };
        assert!(!explains(&stale, "output_enabled", false));
        assert!(explains(&stale, "output_enabled", true));
    }

    #[test]
    fn report_history_is_oldest_first_and_bounded() {
        let mon = LightMonitor::new();
        let rec = Recorder::new();
        let t0 = Instant::now() - Duration::from_secs(40);
        for i in 0..400u64 {
            mon.observe(at(t0, i * 100), lit(), Level { max: 0.5, mean: 0.25 }, &rec);
        }
        let report = mon.report(&rec);
        assert!(report.history.len() <= HISTORY_LEN);
        assert!(!report.history.is_empty());
        assert!(report.history.windows(2).all(|w| w[0].ago_ms >= w[1].ago_ms));
        assert!(report.history.iter().all(|p| p.ago_ms <= 30_000));
        assert!(report.now.sending);
    }

    #[test]
    fn sacn_errors_journal_an_episode_not_every_frame() {
        let mut ep = ErrorEpisode::default();
        let t0 = Instant::now();
        assert_eq!(ep.step(t0, Some("send to 10.0.0.9 failed")), Some(Some("send to 10.0.0.9 failed".into())));
        assert_eq!(ep.step(at(t0, 100), Some("send to 10.0.0.8 failed")), None);
        // Flickering (discovery only fails when due) is one episode.
        assert_eq!(ep.step(at(t0, 200), None), None);
        assert_eq!(ep.step(at(t0, 300), Some("again")), None);
        assert_eq!(ep.step(at(t0, 400), None), None);
        assert_eq!(ep.step(at(t0, 5300), None), None);
        assert_eq!(ep.step(at(t0, 5400), None), Some(None));
        assert_eq!(ep.step(at(t0, 5500), None), None);
    }

    fn peer(cid: &str, wins: bool, ties: bool) -> SacnPeer {
        SacnPeer {
            cid: cid.into(),
            source_name: format!("desk {cid}"),
            from_ip: "10.0.0.5".into(),
            universes: vec![1],
            announced: vec![1],
            overlapping: vec![1],
            priority: Some(120),
            our_priority: 100,
            packets_per_sec: 40,
            preview_only: false,
            wins,
            ties,
        }
    }

    #[test]
    fn sacn_peer_changes_name_what_changed() {
        let changes = |a: &[SacnPeer], b: &[SacnPeer]| -> Vec<String> {
            sacn_peer_changes(a, b)
                .into_iter()
                .map(|d| format!("{} {}", d["cid"].as_str().unwrap(), d["change"].as_str().unwrap()))
                .collect()
        };
        assert_eq!(changes(&[], &[peer("a", false, false)]), ["a appeared"]);
        assert_eq!(changes(&[peer("a", false, false)], &[peer("a", false, false)]), Vec::<String>::new());
        assert_eq!(changes(&[peer("a", false, false)], &[peer("a", true, false)]), ["a started_winning"]);
        assert_eq!(changes(&[peer("a", true, false)], &[peer("a", false, true)]), ["a started_merging"]);
        assert_eq!(changes(&[peer("a", false, true)], &[peer("a", false, false)]), ["a stopped_contending"]);
        assert_eq!(changes(&[peer("a", true, false)], &[]), ["a gone"]);
    }
}
