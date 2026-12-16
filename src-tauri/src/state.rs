//! Shared state between the frame-generation thread (primary), the audio threads,
//! the WebSocket server, and the Tauri shell. Everything is lock-light: the frame
//! loop takes short locks to snapshot inputs and never blocks on clients.

use crate::config::AppConfig;
use crate::layers::{EffectCfg, EffectKind, MAX_AUDIO_SOURCES};
use crate::protocol::{ProDjLinkDebugEntry, ProDjLinkTrackInfo, RuntimeStatus, ServerMsg};
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

pub use empyrean_patch::eval::{
    DJ_EVENT_COUNT, DJ_EVENT_CUE, DJ_EVENT_CUE_RELEASE, DJ_EVENT_FILL, DJ_EVENT_JUMP,
    DJ_EVENT_LOOP_END, DJ_EVENT_LOOP_START, DJ_EVENT_LOOP_WRAP, DJ_EVENT_OFF_AIR, DJ_EVENT_ON_AIR,
    DJ_EVENT_PHRASE, DJ_EVENT_PLAY,
};

/// Monotonic PRO DJ LINK event counters consumed by patch runtimes. Counters
/// preserve short deck events until the next render frame instead of relying on
/// a one-frame boolean pulse from the network thread.
#[derive(Debug, Clone, Copy, Default)]
pub struct DjLinkPatchEvents {
    pub seq: [u64; DJ_EVENT_COUNT],
    pub last_player: u8,
}

impl DjLinkPatchEvents {
    pub fn record(&mut self, event: usize, player: u8) {
        self.seq[event] = self.seq[event].wrapping_add(1);
        self.last_player = player;
    }
}

/// Per-source audio features, written by an analysis chain, read by the frame loop.
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioFeatures {
    pub active: bool,
    /// See `audio::HEALTH_*` — surfaces "waiting for device" states to the UI.
    pub health: u8,
    pub level: f32,
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    /// Smoothed (~0.25 s) twins of the bands, MilkDrop-style: `bass / bass_att`
    /// is per-band punch; `bass_att` is the groove.
    pub bass_att: f32,
    pub mid_att: f32,
    pub treble_att: f32,
    /// Decaying onset pulse (1.0 at each detected onset).
    pub onset: f32,
    /// 0..1 phase within the current beat.
    pub beat_phase: f32,
    pub bpm: f32,
    /// 0..1 confidence in `bpm` (see BeatTracker::confidence).
    pub bpm_conf: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DOOM's controls (plans/doom.md): the starter can claim them, a second
    /// connection is refused, a release or disconnect frees them, the next key
    /// claims them, and ending the game clears everything.
    #[test]
    fn doom_controls_belong_to_one_connection_at_a_time() {
        use crate::game::{GameController, GameKey, GameKind};
        let state = SharedState::new(AppConfig::default());
        let starter = GameController {
            conn_id: 1,
            client_id: "phone-a".into(),
        };
        state
            .set_game_mode(Some(GameKind::Doom), Some(4), Some(starter.clone()))
            .unwrap();
        {
            let g = state.game.lock();
            assert_eq!(g.active, Some(GameKind::Doom));
            assert_eq!(g.species, 4);
            assert_eq!(g.controller.as_ref(), Some(&starter));
        }
        assert!(state.game_key(1, "phone-a", GameKey::Fire, true).is_ok());
        assert!(state.game_key(2, "phone-b", GameKey::Fire, true).is_err());
        assert_eq!(state.game.lock().keys.len(), 1, "a refused key is not queued");

        // Releasing (page left) or disconnecting frees them for the next key.
        state.game_controller_left(1);
        assert!(state.game.lock().controller.is_none());
        assert!(state.game_key(2, "phone-b", GameKey::Up, true).is_ok());
        assert_eq!(
            state.game.lock().controller.as_ref().map(|c| c.conn_id),
            Some(2)
        );
        // A stranger's disconnect changes nothing.
        state.game_controller_left(9);
        assert_eq!(
            state.game.lock().controller.as_ref().map(|c| c.conn_id),
            Some(2)
        );

        // Starting without a claim leaves them free (the Games tab demo path).
        state.set_game_mode(None, None, None).unwrap();
        state
            .set_game_mode(Some(GameKind::Doom), None, None)
            .unwrap();
        assert!(state.game.lock().controller.is_none());

        state.end_game("the player left");
        let g = state.game.lock();
        assert_eq!(g.active, None);
        assert!(g.controller.is_none());
        assert_eq!(g.ended.as_ref().map(|(r, _)| r.as_str()), Some("the player left"));
    }

    #[test]
    fn video_frames_are_bounded_and_owned_by_one_connection() {
        let state = SharedState::new(AppConfig::default());
        state.start_video(
            7,
            "ipad",
            "clip".into(),
            "https://example.com/clip.mp4".into(),
        );
        let rgba = vec![42u8; 4 * 3 * 4];

        assert!(!state.push_video_frame(8, 4, 3, &rgba), "wrong connection");
        assert!(!state.push_video_frame(7, 0, 3, &[]), "zero width");
        assert!(
            !state.push_video_frame(7, 4, 3, &rgba[..rgba.len() - 1]),
            "bad payload size"
        );
        assert!(state.push_video_frame(7, 4, 3, &rgba));

        {
            let video = state.video.lock();
            assert!(video.active);
            assert_eq!((video.width, video.height), (4, 3));
            assert_eq!(video.frames, 1);
            assert_eq!(video.rgba, rgba);
        }

        state.stop_video(Some(8));
        assert!(
            state.video.lock().active,
            "a stale connection cannot stop the owner"
        );
        state.stop_video(Some(7));
        assert!(!state.video.lock().active);
        assert!(state.video.lock().rgba.is_empty());
    }

    #[test]
    fn oversized_paint_batches_keep_only_the_newest_bounded_points() {
        let state = SharedState::new(AppConfig::default());
        let points: Vec<_> = (0..crate::layers::MAX_DABS + 100)
            .map(|index| crate::layers::DabPoint {
                angle: index as f32,
                radius: 0.5,
                dir: 0.0,
            })
            .collect();

        state.paint(
            crate::layers::PenKind::Glow,
            &points,
            0.0,
            1.0,
            1.0,
            0.1,
            1.0,
        );

        let dabs = state.dabs.lock();
        assert_eq!(dabs.len(), crate::layers::MAX_DABS);
        assert_eq!(dabs[0].dab.angle, 100.0);
    }

    #[test]
    fn live_inputs_are_placed_in_the_rotated_composition_space() {
        let state = SharedState::new(AppConfig::default());
        state.rotation.lock().angle = 0.75;

        state.paint(
            crate::layers::PenKind::Comet,
            &[crate::layers::DabPoint {
                angle: 1.25,
                radius: 0.5,
                dir: 0.25,
            }],
            0.0,
            1.0,
            1.0,
            0.1,
            1.0,
        );
        let dab = &state.dabs.lock()[0];
        assert_eq!(dab.dab.angle, 0.5);
        assert_eq!(dab.dab.dir, -0.5);

        state.trigger_effect(EffectCfg {
            kind: EffectKind::Heart,
            angle: 1.25,
            rotation: 0.25,
            ..Default::default()
        });
        let effects = state.effects.lock();
        assert_eq!(effects[0].cfg.angle, 0.5);
        assert_eq!(effects[0].cfg.rotation, -0.5);
    }

    #[test]
    fn patch_effects_remain_composition_relative() {
        let state = SharedState::new(AppConfig::default());
        state.rotation.lock().angle = 0.75;
        state.trigger_effect_from_patch(
            EffectCfg {
                kind: EffectKind::Heart,
                angle: 1.25,
                rotation: 0.25,
                ..Default::default()
            },
            9,
        );

        let effects = state.effects.lock();
        assert_eq!(effects[0].cfg.angle, 1.25);
        assert_eq!(effects[0].cfg.rotation, 0.25);
    }

    #[test]
    fn dj_link_effects_preserve_fixed_colors_and_default_to_deck_colors() {
        let state = SharedState::new(AppConfig::default());
        state.trigger_dj_link_effects(
            &[
                EffectCfg {
                    hue: 0.35,
                    saturation: 0.72,
                    brightness: 0.81,
                    ..Default::default()
                },
                EffectCfg::default(),
            ],
            1,
        );

        let effects = state.effects.lock();
        assert_eq!(effects[0].cfg.hue, 0.35);
        assert_eq!(effects[0].cfg.saturation, 0.72);
        assert_eq!(effects[0].cfg.brightness, 0.81);
        assert_eq!(effects[1].cfg.hue, 0.58);
    }
}

/// Raw audio shapes shipped to the GPU each frame: the recent waveform (a ring
/// oscilloscope's worth) and the log-spaced spectrum. Written by capture threads.
pub struct ScopeData {
    pub wave: [f32; 256],
    pub spectrum: [f32; crate::audio::analysis::SPECTRUM_BINS],
}

impl Default for ScopeData {
    fn default() -> Self {
        Self {
            wave: [0.0; 256],
            spectrum: [0.0; crate::audio::analysis::SPECTRUM_BINS],
        }
    }
}

/// Control inputs from remote phones (IMU) — a small global "control bus".
#[derive(Debug, Clone, Copy, Default)]
pub struct ControlInputs {
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    /// Decays over time; spiked by phone shakes.
    pub shake: f32,
}

/// Phones take turns on the control bus: the front of the line drives the
/// Phone IMU node, the rest wait. A phone is in line while it sends motion
/// (30 Hz from Settings); it drops out after `IMU_IDLE` without a message or
/// on disconnect. While someone waits, the holder's turn is limited, shorter
/// the longer the line (`turn_limit`), and an expired holder goes to the back.
/// Arbitration is lazy: evaluated on each motion message and on disconnect.
#[derive(Default)]
pub struct ImuTurns {
    /// Front first; `.0` holds the controls.
    line: Vec<ImuPhone>,
    turn_started: Option<Instant>,
}

struct ImuPhone {
    conn_id: u64,
    client_id: String,
    last_seen: Instant,
}

/// Without a motion message for this long, a phone leaves the line.
pub const IMU_IDLE: Duration = Duration::from_secs(3);
/// The shortest turn while others wait, however long the line.
pub const IMU_MIN_TURN: Duration = Duration::from_secs(20);
/// The longest turn while someone waits.
pub const IMU_MAX_TURN: Duration = Duration::from_secs(120);
/// What a new phone should expect to wait, which sets the turn length:
/// `TARGET_WAIT / waiting`, clamped.
pub const IMU_TARGET_WAIT: Duration = Duration::from_secs(90);

impl ImuTurns {
    /// A motion message from `conn_id`. Returns `(holds, changed)`: whether this
    /// phone's values should reach the control bus, and whether the holder or
    /// the line changed (so status should be re-broadcast).
    pub fn arrive(&mut self, conn_id: u64, client_id: &str, now: Instant) -> (bool, bool) {
        let before = self.ids();
        if let Some(p) = self.line.iter_mut().find(|p| p.conn_id == conn_id) {
            p.last_seen = now;
        } else {
            self.line.push(ImuPhone { conn_id, client_id: client_id.to_owned(), last_seen: now });
        }
        self.settle(now);
        let holds = self.line.first().is_some_and(|p| p.conn_id == conn_id);
        (holds, self.ids() != before)
    }

    /// A connection went away. Returns whether the holder or the line changed.
    pub fn left(&mut self, conn_id: u64, now: Instant) -> bool {
        let before = self.ids();
        self.line.retain(|p| p.conn_id != conn_id);
        self.settle(now);
        self.ids() != before
    }

    /// Drop idle phones, then rotate an expired holder to the back.
    fn settle(&mut self, now: Instant) {
        let head = self.line.first().map(|p| p.conn_id);
        self.line.retain(|p| now.duration_since(p.last_seen) <= IMU_IDLE);
        if self.line.first().map(|p| p.conn_id) != head {
            self.turn_started = self.line.first().map(|_| now);
        }
        if self.line.is_empty() {
            self.turn_started = None;
            return;
        }
        let started = *self.turn_started.get_or_insert(now);
        if let Some(limit) = self.turn_limit() {
            if now.duration_since(started) >= limit {
                let holder = self.line.remove(0);
                self.line.push(holder);
                self.turn_started = Some(now);
            }
        }
    }

    /// How long a turn lasts while others wait; `None` with nobody waiting.
    pub fn turn_limit(&self) -> Option<Duration> {
        let waiting = self.line.len().saturating_sub(1) as u32;
        if waiting == 0 {
            return None;
        }
        Some((IMU_TARGET_WAIT / waiting).clamp(IMU_MIN_TURN, IMU_MAX_TURN))
    }

    /// What status carries.
    pub fn info(&self, now: Instant) -> crate::protocol::ImuTurnInfo {
        let seconds_left = match (self.turn_limit(), self.turn_started) {
            (Some(limit), Some(started)) => {
                Some(limit.saturating_sub(now.duration_since(started)).as_secs_f32())
            }
            _ => None,
        };
        crate::protocol::ImuTurnInfo {
            holder: self.line.first().map(|p| p.client_id.clone()),
            waiting: self.line.iter().skip(1).map(|p| p.client_id.clone()).collect(),
            seconds_left,
        }
    }

    fn ids(&self) -> Vec<u64> {
        self.line.iter().map(|p| p.conn_id).collect()
    }
}

#[cfg(test)]
mod imu_turn_tests {
    use super::*;

    fn t(secs: f32) -> Instant {
        // A fixed origin far enough back that subtracting is always valid.
        Instant::now() - Duration::from_secs(10_000) + Duration::from_secs_f32(secs)
    }

    #[test]
    fn one_phone_holds_without_a_limit() {
        let mut q = ImuTurns::default();
        assert_eq!(q.arrive(1, "a", t(0.0)), (true, true));
        assert_eq!(q.arrive(1, "a", t(500.0)), (true, false), "no limit alone");
        assert_eq!(q.turn_limit(), None);
        assert_eq!(q.info(t(500.0)).holder.as_deref(), Some("a"));
    }

    #[test]
    fn a_second_phone_waits_and_the_turn_shrinks_with_the_line() {
        let mut q = ImuTurns::default();
        q.arrive(1, "a", t(0.0));
        assert_eq!(q.arrive(2, "b", t(1.0)), (false, true));
        assert_eq!(q.turn_limit(), Some(Duration::from_secs(90)));
        q.arrive(3, "c", t(1.0));
        assert_eq!(q.turn_limit(), Some(Duration::from_secs(45)));
        for (i, id) in [(4, "d"), (5, "e"), (6, "f"), (7, "g")] {
            q.arrive(i, id, t(1.0));
        }
        assert_eq!(q.turn_limit(), Some(IMU_MIN_TURN), "the floor");
        let info = q.info(t(2.0));
        assert_eq!(info.holder.as_deref(), Some("a"));
        assert_eq!(info.waiting.len(), 6);
        assert!((info.seconds_left.unwrap() - 18.0).abs() < 0.01);
    }

    #[test]
    fn an_expired_holder_goes_to_the_back_and_the_next_takes_over() {
        let mut q = ImuTurns::default();
        q.arrive(1, "a", t(0.0));
        q.arrive(2, "b", t(0.0));
        // 90 s turns with one waiter. Keep both alive meanwhile.
        for s in 1..90 {
            q.arrive(1, "a", t(s as f32));
            q.arrive(2, "b", t(s as f32));
        }
        assert_eq!(q.arrive(1, "a", t(89.5)), (true, false));
        let (holds, changed) = q.arrive(1, "a", t(90.0));
        assert!(!holds && changed, "a's turn is over");
        assert_eq!(q.arrive(2, "b", t(90.1)), (true, false));
        assert_eq!(q.info(t(90.1)).waiting, vec!["a".to_string()]);
    }

    #[test]
    fn idle_and_departed_phones_leave_the_line() {
        let mut q = ImuTurns::default();
        q.arrive(1, "a", t(0.0));
        q.arrive(2, "b", t(0.0));
        // a stops sending; b's next message after IMU_IDLE finds it gone.
        assert_eq!(q.arrive(2, "b", t(3.5)), (true, true));
        assert_eq!(q.info(t(3.5)).holder.as_deref(), Some("b"));
        assert_eq!(q.turn_limit(), None);
        assert!(q.left(2, t(4.0)));
        assert_eq!(q.info(t(4.0)).holder, None);
        assert!(!q.left(2, t(4.0)), "nothing to change");
    }
}

pub struct ActiveEffect {
    pub cfg: EffectCfg,
    pub born: Instant,
    /// 0 = a client's; else the emitting patch node's `effect_source`.
    pub source: u32,
}

/// Whole-composition rotation; shared with the browser playground.
pub use empyrean_patch::effects::Spin as RotationState;

pub struct ActiveDab {
    pub dab: empyrean_patch::effects::Dab,
    pub born: Instant,
}

pub struct ActivePerformanceRecording {
    pub id: String,
    pub name: String,
    pub started: Instant,
    pub initial_stack: crate::config::SavedStack,
    pub initial_patch: Option<String>,
    pub events: Vec<crate::config::PerformanceEvent>,
}

/// One frame as produced by the engine: raw perceptual RGB (no LED gamma).
pub struct PreviewFrame {
    pub frame_number: u64,
    pub spokes: u32,
    pub pixels_per_spoke: u32,
    pub rgb: Vec<u8>,
    /// Independently rendered off-air look. Empty until a Ready scene is loaded.
    pub ready_rgb: Vec<u8>,
    /// The audition (`Audition::seq`) `ready_rgb` shows; 0 when it is the
    /// operator's Ready look.
    pub ready_audition: u64,
}

/// A patch on the Ready bus for an agent's off-air check.
#[derive(Clone)]
pub struct Audition {
    /// Distinguishes one candidate from the next (never 0).
    pub seq: u64,
    pub doc: Arc<crate::patch::PatchDoc>,
}

/// Which half of the show a mini-preview batch describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiniKind {
    /// One cell per rendered layer of the Program stack, keyed by config index.
    Layers,
    /// One cell per field node of the active patch, keyed by slot order.
    Patch,
}

/// One batch of per-layer / per-patch-node solo renders from the mini bus.
/// Cells are tiny ring frames (spokes × pixels RGB); scalars are the CPU
/// node outputs of the active patch, for amplitude meters.
pub struct MiniBatch {
    pub batch: u64,
    pub kind: MiniKind,
    pub spokes: u32,
    pub pixels: u32,
    /// (id, rgb). Layers: id = config layer index. Patch: index into `patch_nodes`.
    pub cells: Vec<(u16, Vec<u8>)>,
    /// (index into `patch_scalars`, value). Empty for `Layers` batches.
    pub scalars: Vec<(u16, f32)>,
    /// Pixels along a spoke in `detail`'s cells: the show's own.
    pub detail_pixels: u32,
    /// The Debug nodes at Full detail: (index into `patch_nodes`, rgb of
    /// spokes × `detail_pixels`). Each stands in for its own mini cell. Each
    /// client gets them averaged down to what it can draw (`encode_minis`).
    pub detail: Vec<(u16, Vec<u8>)>,
    /// Bumped whenever the meta below changes; client tasks re-announce on change.
    pub meta_epoch: u64,
    /// Patch node ids in cell-slot order (empty when no patch is active).
    pub patch_nodes: Arc<Vec<String>>,
    /// (node id, output port) in scalar-slot order.
    pub patch_scalars: Arc<Vec<(String, String)>>,
}

/// What the roster knows about one device beyond its config record.
#[derive(Default, Clone, Copy)]
pub struct ClientActivity {
    /// Position in connection order (1 = first to connect this run); 0 = never
    /// connected this run.
    pub connect_seq: u64,
    /// Last show-changing message: when, and what kind ("tap", "draw", …).
    pub last_input: Option<(Instant, &'static str)>,
}

/// Rations concurrent preview streams (the bandwidth-heavy part of a client) to
/// `max` slots; everyone else waits FIFO. Control traffic is never gated.
#[derive(Default)]
pub struct PreviewGate {
    pub active: Vec<u64>,
    pub waiting: Vec<u64>,
}

impl PreviewGate {
    /// Register interest; returns true if immediately active.
    pub fn request(&mut self, conn: u64, max: usize) -> bool {
        if self.active.contains(&conn) {
            return true;
        }
        if !self.waiting.contains(&conn) {
            self.waiting.push(conn);
        }
        self.promote(max);
        self.active.contains(&conn)
    }

    pub fn release(&mut self, conn: u64, max: usize) {
        self.active.retain(|c| *c != conn);
        self.waiting.retain(|c| *c != conn);
        self.promote(max);
    }

    /// True when this connection holds a slot; promotes waiters as slots free up.
    pub fn is_active(&mut self, conn: u64, max: usize) -> bool {
        self.promote(max);
        self.active.contains(&conn)
    }

    /// 1-based queue position, if waiting.
    pub fn position(&self, conn: u64) -> Option<u32> {
        self.waiting
            .iter()
            .position(|c| *c == conn)
            .map(|p| p as u32 + 1)
    }

    fn promote(&mut self, max: usize) {
        while self.active.len() < max && !self.waiting.is_empty() {
            let next = self.waiting.remove(0);
            self.active.push(next);
        }
        // A lowered cap sheds the newest active first.
        while self.active.len() > max {
            if let Some(demoted) = self.active.pop() {
                self.waiting.insert(0, demoted);
            }
        }
    }
}

/// Latest browser-decoded video frame. Only the newest frame is retained: video
/// input is a real-time control signal, so network jitter drops frames instead of
/// building latency.
pub struct VideoInput {
    pub active: bool,
    pub owner_conn_id: u64,
    pub owner_id: String,
    pub title: String,
    pub source_url: String,
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
    pub revision: u64,
    pub frames: u64,
    pub fps: f32,
    last_frame: Option<Instant>,
}

impl Default for VideoInput {
    fn default() -> Self {
        Self {
            active: false,
            owner_conn_id: 0,
            owner_id: String::new(),
            title: String::new(),
            source_url: String::new(),
            width: 0,
            height: 0,
            rgba: Vec::new(),
            revision: 0,
            frames: 0,
            fps: 0.0,
            last_frame: None,
        }
    }
}

pub struct SharedState {
    pub config: RwLock<AppConfig>,
    /// Serializes mutate -> snapshot -> durable save -> broadcast. Without this,
    /// concurrent clients can race on config.json.tmp/.bak and an older snapshot
    /// can overwrite a newer one after the config lock has been released.
    config_save: Mutex<()>,
    /// Bumped on every config change; threads compare to notice reconfiguration.
    pub config_epoch: AtomicU32,
    /// Bumped when any patch file changes (save/delete), so the engine rebuilds
    /// the active patch's pipeline even though the config didn't change.
    pub patch_epoch: AtomicU32,
    /// A fork put on air in place of the patch it copies, as (fork id, source
    /// id): the engine hands the fork the source's running timers and phases
    /// when it installs it, so the swap does not show (plans/now-playing-patch.md).
    pub patch_fork: Mutex<Option<(String, String)>>,
    /// The last patch build the engine finished for air, as (patch id, the
    /// `patch_epoch` it was built at, its error): an agent that saved or
    /// activated a patch waits on this to learn whether it built.
    pub patch_landed: Mutex<Option<(String, u32, Option<String>)>>,
    /// An agent's candidate patch for the Ready bus, checked off-air before
    /// it may go on (see `agent::gate`). While set, the Ready bus renders
    /// it in place of the operator's Ready look, which comes back after.
    pub audition: Mutex<Option<Audition>>,
    /// How the engine's build of an audition went: (its `seq`, the error).
    pub audition_landed: Mutex<Option<(u64, Option<String>)>>,
    /// The crew's AI agent sessions (`agent::session`).
    pub agents: crate::agent::session::Agents,
    /// Speech to text for the agents' mic (`speech`).
    pub speech: crate::speech::Speech,
    /// Explicit renderer changes bump this so the engine can snapshot the
    /// outgoing bus before applying the new layer stack or patch.
    pub render_transition_epoch: AtomicU64,
    /// Bumped only by Program/Ready takes, so the render loop can exchange the
    /// actual GPU engines and animation state rather than merely reload a look.
    pub ready_take_epoch: AtomicU64,
    /// Seconds the next render transition must take at least (f32 bits): a
    /// Guided device's scene change never cuts (plans/guardrail-modes.md).
    pub transition_min_secs: AtomicU32,
    /// The rate limit of whoever last wrote each control
    /// (plans/guardrail-modes.md); the engine slews toward the config by it.
    pub control_rates: Mutex<crate::guardrails::ControlRates>,
    /// Live exposed-param changes queued for the active patch runtime — applied
    /// by the engine loop with NO pipeline rebuild (that's the point).
    pub patch_params: Mutex<Vec<(String, String, f32)>>,
    /// Monotonic count of triggered effects; the patch Tap node edge-detects it.
    pub effect_seq: AtomicU64,
    /// PRO DJ LINK transport events ask the renderer to bypass its normal
    /// one-frame GPU readback pipeline once. Kept separate from `effect_seq` so
    /// a busy touch surface does not double-dispatch every ordinary effect.
    pub low_latency_render_seq: AtomicU64,
    pub effects: Mutex<Vec<ActiveEffect>>,
    /// Persistent whole-composition rotation. Rotate-pad pulses add angular
    /// velocity; the render loop integrates it and applies smooth drag.
    pub rotation: Mutex<RotationState>,
    pub dabs: Mutex<Vec<ActiveDab>>,
    /// Raw touches from every client (see `empyrean_patch::touch`), clocked by
    /// `started`.
    pub touches: Mutex<empyrean_patch::touch::Touches>,
    pub audio: [Mutex<AudioFeatures>; MAX_AUDIO_SOURCES],
    pub scope: [Mutex<ScopeData>; MAX_AUDIO_SOURCES],
    pub midi_clock: Mutex<crate::rhythm::MidiClockState>,
    pub pioneer_clock: Mutex<crate::rhythm::PioneerClockState>,
    pub pioneer_patch_events: Mutex<DjLinkPatchEvents>,
    pub pioneer_phrase_key: Mutex<Option<(u8, u32, u16, bool)>>,
    pub pioneer_debug: Mutex<VecDeque<ProDjLinkDebugEntry>>,
    pub pioneer_debug_seq: AtomicU64,
    pub pioneer_tracks: Mutex<HashMap<u8, ProDjLinkTrackInfo>>,
    pub control: Mutex<ControlInputs>,
    /// Which phone's motion reaches `control`, and who waits (see `ImuTurns`).
    pub imu_turns: Mutex<ImuTurns>,
    /// Hardware commissioning mode. Deliberately NOT in `AppConfig`: it must not
    /// be able to survive a restart into a show. Always starts disarmed.
    pub test: Mutex<crate::testmode::TestState>,
    /// Game mode control surface (see `game::GameControl`). Same rule as test
    /// mode: not in `AppConfig`, always starts inactive.
    pub game: Mutex<crate::game::GameControl>,
    /// Result of the last controller scan, kept so a client that connects after
    /// a scan can still see it.
    pub last_discovery: Mutex<Option<crate::discovery::DiscoveryResult>>,
    /// One scan at a time — a second request while one is in flight is answered
    /// from the running scan rather than putting more probes on the wire.
    pub discovery_running: AtomicBool,
    /// Held by whoever is probing the controller-discovery ports (a manual scan
    /// or the address resolver), so two probers never share them.
    pub probe_lock: Mutex<()>,
    /// Every PixLite found and the universes it listens to (see `addressing`).
    pub addresses: RwLock<crate::addressing::ControllerBook>,
    /// Bumped when where sACN should go changes; the engine re-plans.
    pub address_epoch: AtomicU64,
    pub status: Mutex<RuntimeStatus>,
    pub shutdown: AtomicBool,
    /// Per-layer animation phases, owned by the engine loop but shared so a
    /// handover can transplant them into a successor instance.
    pub layer_phases: Mutex<Vec<f64>>,
    /// Set after writing transplanted phases into `layer_phases`; the engine loop
    /// swaps it false and adopts them.
    pub phases_transplanted: AtomicBool,
    /// sACN gated off while a takeover from an older instance is in progress
    /// (this instance must not send before the old one has stopped).
    pub sacn_hold: AtomicBool,
    /// Set after the HTTP/WS listener owns the configured port. A successor whose
    /// handover response was lost keeps sACN held until this proves the old
    /// process has actually released its server.
    pub server_bound: AtomicBool,
    /// Set once this instance has granted a handover: stop sACN immediately and
    /// shut down shortly after.
    pub leaving: AtomicBool,
    /// Engine ack that it observed `leaving` and skipped a send — after this, no
    /// more packets will ever leave this instance (the commit reply waits on it).
    pub sacn_quiesced: AtomicBool,
    /// Engine ack that it has sent (or deliberately skipped) E1.31 stream
    /// termination on shutdown. Process exit waits briefly on this, otherwise the
    /// terminate packets never make it out of the socket.
    pub sacn_terminated: AtomicBool,
    /// The sACN sequence number last put on the wire, published for the handover
    /// grant so a successor can continue the stream instead of restarting it.
    pub sacn_sequence: AtomicU8,
    /// A grant's sequence number, waiting for the engine to hand it to the sender
    /// (the engine owns the `SacnSender`). Mirrors `phases_transplanted`.
    pub sacn_resume_pending: AtomicBool,
    pub sacn_resume_sequence: AtomicU8,
    /// Output suppressed because this instance is FOLLOWING a leader over the
    /// network (see `peer`). Separate from `sacn_hold` on purpose: the takeover
    /// machinery clears that one when the control port binds, and a follower
    /// must stay quiet regardless. Cleared only by a backup takeover.
    pub peer_hold: AtomicBool,
    /// One-shot: skip the E1.31 terminate on the next sending→stopped edge.
    /// Used when the shared-CID stream continues on ANOTHER machine (a backup
    /// yielding to its returned leader, or a split-brain retreat) — a terminate
    /// here would end the stream under the instance still driving it.
    pub sacn_silent_stop: AtomicBool,
    /// Millis-since-start when sacnwatch last heard OUR OWN CID from a
    /// non-local IP (0 = never): someone else on the network is transmitting
    /// our identity. For the leader this means its backup is covering an
    /// outage; for a backup it means the leader is alive on the wire. The
    /// split-brain guards on both ends read this.
    pub own_cid_heard_ms: AtomicU64,
    /// The IP transmitting our CID, for the split-brain banner.
    pub own_cid_heard_from: Mutex<String>,
    /// This instance is currently transmitting AS A BACKUP (its leader is
    /// lost). Written by the peer task; read by the handover grant so a
    /// self-update of the backup mid-failover hands the transmission on.
    pub peer_transmitting: AtomicBool,
    /// Leader side: connection serial of the granted backup peer (0 = none).
    /// One backup at a time — a second `PeerFollow{backup:true}` is refused
    /// while this is claimed.
    pub peer_backup_conn: AtomicU64,
    /// Total frames rendered; the takeover waits for its adopted config to have
    /// flowed through the render+readback pipeline before committing.
    pub frames_rendered: AtomicU64,
    /// Set by the UI/auto-check to ask the updater thread to act.
    pub update_check_requested: AtomicBool,
    pub update_install_requested: AtomicBool,
    /// Whether this instance runs headless (the updater passes it to a successor).
    pub headless: AtomicBool,
    /// Per-playlist-entry cache state, written by the videocache task.
    pub video_cache: Mutex<HashMap<String, crate::videocache::VideoCacheStatus>>,
    /// Preview-stream slot rationing (see `PreviewGate`).
    pub preview_gate: Mutex<PreviewGate>,
    /// Currently-connected WS clients: connection serial -> client id.
    pub connected_clients: Mutex<HashMap<u64, String>>,
    /// Public-floor sessions and blocklists (see `public.rs`). Public
    /// connections are never in `connected_clients` or `config.clients`.
    pub public: Mutex<crate::public::Registry>,
    /// The public listener is bound and accepting.
    pub public_listening: AtomicBool,
    /// Why it is not, when it should be.
    pub public_error: Mutex<String>,
    pub conn_seq: AtomicU64,
    /// JSON events fanned out to every connected client.
    pub events: broadcast::Sender<ServerMsg>,
    /// Full-resolution frames; each client task decimates/throttles for itself.
    pub preview: broadcast::Sender<Arc<PreviewFrame>>,
    /// Per-layer / per-patch-node mini previews (see `MiniBatch`). Rendered only
    /// while `mini_watchers` is non-zero — thumbnails cost GPU + bandwidth.
    pub minis: broadcast::Sender<Arc<MiniBatch>>,
    /// Connections currently subscribed to mini previews.
    pub mini_watchers: AtomicU64,
    pub video: Mutex<VideoInput>,
    /// The imported Bad Apple!! video (plans/bad-apple.md), loaded at start
    /// by `badapple::spawn_load` and replaced by an import.
    pub bad_apple: Mutex<crate::badapple::Library>,
    /// A second launch asked us to come forward (POST /focus) instead of taking
    /// the port from us; the Tauri layer polls this and focuses the window.
    pub focus_requested: AtomicBool,
    /// We took the port from an instance that was not newer than us — i.e. an
    /// update put us here. Licenses promoting over a launcher we were not told
    /// about, for updates started by binaries older than v0.5.2.
    pub took_over_older: AtomicBool,
    /// Display-topology changes seen this run (see `display.rs`); the status
    /// blob carries the recent ones and a flapping verdict.
    pub display_events: Mutex<Vec<crate::display::DisplayEvent>>,
    /// Times the frame loop bailed out for a GPU re-init (a render error —
    /// a driver reset is the usual cause), and when the last one was.
    pub gpu_resets: AtomicU32,
    pub gpu_reset_at: Mutex<Option<Instant>>,
    /// Per-monitor link health (native vs offered mode), refreshed by the
    /// display watcher on start, on every hot-plug, and once a minute.
    pub display_links: Mutex<Vec<crate::display::LinkInfo>>,
    /// Display-driver resets: (last hour << 32) | last day, from the event log.
    pub tdr_counts: AtomicU64,
    /// Set once the operator has confirmed closing a live show; the next window
    /// close request is then allowed through instead of being refused again.
    pub close_confirmed: AtomicBool,
    /// A UI is mounted and listening for the close-confirmation event. The guard
    /// is DISARMED until this is true, so a webview that failed to load can never
    /// leave the app unclosable.
    pub close_guard_ready: AtomicBool,
    /// Millis-since-start of the last refused close, for the "ask twice and it
    /// goes through" escape hatch.
    pub last_close_attempt_ms: AtomicU64,
    /// Per-client liveness for the roster: connection order and the last
    /// input each device sent (kind + when). Keyed by client id, so it
    /// survives reconnects; pruned when a device is forgotten.
    pub client_activity: Mutex<HashMap<String, ClientActivity>>,
    /// Monotonic connection counter behind `ClientActivity::connect_seq`.
    pub client_connect_seq: AtomicU64,
    /// The last window closed on a live show. Output is held dark (E1.31
    /// termination went out, as the close dialog promised) while a small
    /// "restart the show?" window stays up for a grace period; the engine keeps
    /// rendering underneath so a resume is a fade-up, not a relaunch.
    pub close_grace: AtomicBool,
    /// What the grace prompt decided: 0 nothing yet, 1 resume, 2 exit now.
    /// Written by the loopback HTTP routes, polled by the Tauri layer.
    pub close_grace_action: AtomicU8,
    /// Always-on rolling capture of operator input + engine state, so the Report
    /// button can freeze the last seconds of a visual complaint.
    pub recorder: crate::report::Recorder,
    /// The output chain and wire meter behind "Why are the lights dark?"
    /// (`status.light_path`, `light_report`).
    pub light: crate::lightpath::LightMonitor,
    /// Explicit long-form capture. Unlike the rolling feedback recorder this is
    /// unbounded by time and stores only replayable control metadata.
    pub performance_recording: Mutex<Option<ActivePerformanceRecording>>,
    pub started: Instant,
}

impl SharedState {
    pub fn new(config: AppConfig) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let (preview, _) = broadcast::channel(4);
        let (minis, _) = broadcast::channel(4);
        Arc::new(Self {
            config: RwLock::new(config),
            config_save: Mutex::new(()),
            config_epoch: AtomicU32::new(0),
            patch_epoch: AtomicU32::new(0),
            patch_fork: Mutex::new(None),
            patch_landed: Mutex::new(None),
            audition: Mutex::new(None),
            audition_landed: Mutex::new(None),
            agents: Default::default(),
            speech: Default::default(),
            render_transition_epoch: AtomicU64::new(0),
            ready_take_epoch: AtomicU64::new(0),
            transition_min_secs: AtomicU32::new(0),
            control_rates: Mutex::new(Default::default()),
            patch_params: Mutex::new(Vec::new()),
            effect_seq: AtomicU64::new(0),
            low_latency_render_seq: AtomicU64::new(0),
            effects: Mutex::new(Vec::new()),
            rotation: Mutex::new(RotationState::default()),
            dabs: Mutex::new(Vec::new()),
            touches: Mutex::new(empyrean_patch::touch::Touches::new()),
            audio: Default::default(),
            scope: Default::default(),
            midi_clock: Mutex::new(crate::rhythm::MidiClockState::default()),
            pioneer_clock: Mutex::new(crate::rhythm::PioneerClockState::default()),
            pioneer_patch_events: Mutex::new(DjLinkPatchEvents::default()),
            pioneer_phrase_key: Mutex::new(None),
            pioneer_debug: Mutex::new(VecDeque::new()),
            pioneer_debug_seq: AtomicU64::new(1),
            pioneer_tracks: Mutex::new(HashMap::new()),
            control: Mutex::new(ControlInputs::default()),
            imu_turns: Mutex::new(ImuTurns::default()),
            test: Mutex::new(crate::testmode::TestState::default()),
            game: Mutex::new(crate::game::GameControl::default()),
            last_discovery: Mutex::new(None),
            discovery_running: AtomicBool::new(false),
            probe_lock: Mutex::new(()),
            addresses: RwLock::new(crate::addressing::ControllerBook::load(
                &crate::addressing::cache_path(),
            )),
            address_epoch: AtomicU64::new(0),
            status: Mutex::new(RuntimeStatus::default()),
            shutdown: AtomicBool::new(false),
            layer_phases: Mutex::new(Vec::new()),
            phases_transplanted: AtomicBool::new(false),
            sacn_hold: AtomicBool::new(false),
            server_bound: AtomicBool::new(false),
            leaving: AtomicBool::new(false),
            sacn_quiesced: AtomicBool::new(false),
            sacn_terminated: AtomicBool::new(false),
            sacn_sequence: AtomicU8::new(0),
            sacn_resume_pending: AtomicBool::new(false),
            sacn_resume_sequence: AtomicU8::new(0),
            peer_hold: AtomicBool::new(false),
            sacn_silent_stop: AtomicBool::new(false),
            own_cid_heard_ms: AtomicU64::new(0),
            own_cid_heard_from: Mutex::new(String::new()),
            peer_transmitting: AtomicBool::new(false),
            peer_backup_conn: AtomicU64::new(0),
            frames_rendered: AtomicU64::new(0),
            update_check_requested: AtomicBool::new(false),
            update_install_requested: AtomicBool::new(false),
            headless: AtomicBool::new(false),
            video_cache: Mutex::new(HashMap::new()),
            preview_gate: Mutex::new(PreviewGate::default()),
            connected_clients: Mutex::new(HashMap::new()),
            public: Mutex::new(crate::public::Registry::default()),
            public_listening: AtomicBool::new(false),
            public_error: Mutex::new(String::new()),
            conn_seq: AtomicU64::new(1),
            events,
            preview,
            minis,
            mini_watchers: AtomicU64::new(0),
            video: Mutex::new(VideoInput::default()),
            bad_apple: Mutex::new(crate::badapple::Library::default()),
            focus_requested: AtomicBool::new(false),
            took_over_older: AtomicBool::new(false),
            display_events: Mutex::new(Vec::new()),
            gpu_resets: AtomicU32::new(0),
            gpu_reset_at: Mutex::new(None),
            display_links: Mutex::new(Vec::new()),
            tdr_counts: AtomicU64::new(0),
            close_confirmed: AtomicBool::new(false),
            close_guard_ready: AtomicBool::new(false),
            last_close_attempt_ms: AtomicU64::new(0),
            close_grace: AtomicBool::new(false),
            close_grace_action: AtomicU8::new(0),
            client_activity: Mutex::new(HashMap::new()),
            client_connect_seq: AtomicU64::new(0),
            recorder: crate::report::Recorder::new(),
            light: crate::lightpath::LightMonitor::new(),
            performance_recording: Mutex::new(None),
            started: Instant::now(),
        })
    }

    /// True when the rig is actually being driven — the test for "is a show
    /// live" that gates destructive actions (closing the window, stopping
    /// output). Deliberately the transmitting state rather than "is the engine
    /// running": an app open with output off is not a show.
    pub fn output_live(&self) -> bool {
        self.config.read().output.enabled && !self.leaving.load(Ordering::SeqCst)
    }

    /// Arm or disarm hardware test mode.
    ///
    /// Arming is refused while the show scheduler is driving a playlist —
    /// commissioning patterns are open to every device on the LAN, and a phone
    /// must not be able to replace a running show with a single test pixel.
    /// Stopping the show first is a deliberate, separate action.
    ///
    /// This never touches `output.enabled` in either direction: whether the rig
    /// is being transmitted to is the operator's standing decision, not
    /// something a test should quietly change under them.
    pub fn set_test_mode(&self, active: bool) -> Result<(), String> {
        if active && let Some(playlist) = self.config.read().running_show() {
            return Err(format!(
                "\"{}\" is running on the show scheduler. Stop the show before entering test mode.",
                playlist.name
            ));
        }
        {
            let mut test = self.test.lock();
            if test.active == active {
                return Ok(());
            }
            test.active = active;
            // Patterns are a function of time since arming, so every session
            // starts at a known phase instead of mid-blink.
            test.started = Instant::now();
        }
        log::info!("test mode {}", if active { "ARMED" } else { "disarmed" });
        self.broadcast_state();
        Ok(())
    }

    /// Replace the live test parameters. Does not arm test mode — the tab's
    /// controls stay usable (and shared between devices) while disarmed.
    pub fn set_test_config(&self, cfg: crate::testmode::TestConfig) {
        {
            let mut test = self.test.lock();
            // Restart the clock when the auto-exit budget changes, so raising it
            // does not leave a deadline that already passed.
            if test.cfg.auto_exit_secs != cfg.auto_exit_secs {
                test.started = Instant::now();
            }
            test.cfg = cfg;
        }
        self.broadcast_state();
    }

    /// Start or stop a game (see plans/game-mode.md). Mirrors `set_test_mode`:
    /// starting is refused while the show scheduler is running a playlist —
    /// stopping the show first is a deliberate, separate action. (A future
    /// playlist *game cue* enters through the scheduler itself, not here, so
    /// this guard only ever applies to the manual path.) Never touches
    /// `output.enabled`. Stopping is always allowed; the engine crossfades out.
    ///
    /// `species` is the knob to start with (the Games tab's and the DOOM
    /// page's own start value); `starter` is the connection that gets DOOM's
    /// controls from the first frame (plans/doom.md).
    pub fn set_game_mode(
        &self,
        game: Option<crate::game::GameKind>,
        species: Option<u8>,
        starter: Option<crate::game::GameController>,
    ) -> Result<(), String> {
        if game == Some(crate::game::GameKind::BadApple) && self.bad_apple.lock().pack.is_none() {
            return Err("Bad Apple!! isn't on this Gate yet. It downloads by itself, or an operator can import it on the Games tab.".into());
        }
        if game.is_none() {
            // Stop while a deck has Bad Apple on the array: that takeover is
            // not `active`, so the stop dismisses it until the decks move on.
            let mut g = self.game.lock();
            if g.bad_apple_from_deck {
                g.bad_apple_dismissed = true;
                log::info!("game mode: Bad Apple (following a deck) dismissed");
            }
        }
        self.apply_game_mode(game, false, species, starter)
    }

    /// A key holder on the public floor starting their hidden game
    /// (plans/hidden-modes.md). Only games with a floor perk; the listener
    /// has checked the session holds it. Opens with the game's own color
    /// count, since the floor cannot send `set_game_config`. A game the
    /// operator already started is left as the operator's.
    pub fn start_floor_game(&self, kind: crate::game::GameKind) -> Result<(), String> {
        if kind.floor_perk().is_none() {
            return Err(format!("{} is started from the Gate machine.", kind.label()));
        }
        self.apply_game_mode(Some(kind), true, Some(kind.floor_species()), None)
    }

    /// The running game, if it was started from the public floor.
    pub fn floor_game(&self) -> Option<crate::game::GameKind> {
        let g = self.game.lock();
        g.active.filter(|_| g.from_floor)
    }

    /// The floor ending the game it started. An operator-started game is not
    /// the floor's to stop.
    pub fn stop_floor_game(&self) -> Result<(), String> {
        {
            let g = self.game.lock();
            if g.active.is_none() {
                return Ok(());
            }
            if !g.from_floor {
                return Err("This game was started from the Gate machine; only the operator can stop it.".into());
            }
        }
        self.apply_game_mode(None, false, None, None)
    }

    /// Stop a floor-started game that has had no input for `idle`. Called
    /// from the public listener's supervisor tick; returns what was stopped.
    /// Operator-started games never expire.
    pub fn expire_floor_game(&self, idle: std::time::Duration) -> Option<crate::game::GameKind> {
        let expired = {
            let g = self.game.lock();
            match (g.active, g.from_floor, g.last_input) {
                (Some(kind), true, Some(last)) if last.elapsed() >= idle => Some(kind),
                _ => None,
            }
        };
        if let Some(kind) = expired {
            log::info!(
                "game mode: {} (started from the public floor) stopped after {} s without input",
                kind.label(),
                idle.as_secs()
            );
            let _ = self.apply_game_mode(None, false, None, None);
        }
        expired
    }

    /// DOOM (plans/doom.md) is the exception to the show guard: it starts from
    /// its secret page over a running playlist — the engine gives the manual
    /// game precedence and the cue resumes when it ends.
    fn apply_game_mode(
        &self,
        game: Option<crate::game::GameKind>,
        from_floor: bool,
        species: Option<u8>,
        starter: Option<crate::game::GameController>,
    ) -> Result<(), String> {
        if game.is_some_and(|k| k.is_listed())
            && let Some(playlist) = self.config.read().running_show()
        {
            return Err(format!(
                "\"{}\" is running on the show scheduler. Stop the show before starting a game.",
                playlist.name
            ));
        }
        {
            let mut g = self.game.lock();
            if let Some(s) = species {
                g.species = s.clamp(1, 8);
            }
            if g.active == game {
                return Ok(());
            }
            let now = Instant::now();
            g.active = game;
            g.started = game.map(|_| now);
            g.from_floor = from_floor && game.is_some();
            g.last_input = game.map(|_| now);
            g.inputs.clear();
            g.commands.clear();
            g.keys.clear();
            g.controller = starter.filter(|_| game.is_some());
            g.bad_apple_report = None;
            g.mirror = false;
            g.ended = None;
        }
        match game {
            Some(kind) if from_floor => log::info!("game mode: {} started from the public floor", kind.label()),
            Some(kind) => log::info!("game mode: {} started", kind.label()),
            None => log::info!("game mode: stopped"),
        }
        self.broadcast_state();
        Ok(())
    }

    /// Live game parameters. Accepted while inactive too, so the Games tab's
    /// controls can be set up before anything reaches the array.
    pub fn set_game_config(
        &self,
        species: Option<u8>,
        effects_overlay: Option<bool>,
        mirror: Option<bool>,
    ) {
        {
            let mut g = self.game.lock();
            if let Some(s) = species {
                // The union of every game's knob range; each sim clamps to its
                // own (rps 3–5, life/spokewar 2–8, DOOM skill 1–5), and the UI
                // slider carries the per-game bounds.
                g.species = s.clamp(1, 8);
            }
            if let Some(o) = effects_overlay {
                g.effects_overlay = o;
            }
            if let Some(m) = mirror {
                g.mirror = m;
            }
        }
        self.broadcast_state();
    }

    /// A held key for DOOM from `conn_id`. The first connection to press one
    /// holds the controls until it disconnects (`game_controller_left`);
    /// anyone else is refused, so a second phone cannot wrestle the player.
    pub fn game_key(
        &self,
        conn_id: u64,
        client_id: &str,
        key: crate::game::GameKey,
        down: bool,
    ) -> Result<(), String> {
        let mut g = self.game.lock();
        match &g.controller {
            Some(c) if c.conn_id != conn_id => {
                return Err("Someone else has the DOOM controls right now.".into());
            }
            Some(_) => {}
            None => {
                g.controller = Some(crate::game::GameController {
                    conn_id,
                    client_id: client_id.to_owned(),
                });
            }
        }
        if g.keys.len() >= crate::game::MAX_QUEUED_INPUTS {
            g.keys.remove(0);
        }
        g.keys.push((key, down));
        g.last_input = Some(Instant::now());
        Ok(())
    }

    /// A phone's motion frame. Only the phone at the front of the line drives
    /// the control bus; everyone sending is kept in line (see `ImuTurns`), and
    /// a change of holder or line goes out in status so phones can show their
    /// place and buzz when it is their turn.
    pub fn imu_input(&self, conn_id: u64, client_id: &str, yaw: f32, pitch: f32, roll: f32, shake: f32) {
        let now = Instant::now();
        let (holds, changed) = self.imu_turns.lock().arrive(conn_id, client_id, now);
        if holds {
            let mut c = self.control.lock();
            c.yaw = yaw;
            c.pitch = pitch;
            c.roll = roll;
            c.shake = (c.shake + shake).min(3.0);
        }
        if changed {
            self.publish_imu_turns(now);
        }
    }

    /// Connection teardown for the motion line.
    pub fn imu_left(&self, conn_id: u64) {
        let now = Instant::now();
        if self.imu_turns.lock().left(conn_id, now) {
            self.publish_imu_turns(now);
        }
    }

    fn publish_imu_turns(&self, now: Instant) {
        let info = self.imu_turns.lock().info(now);
        self.status.lock().imu_turns = info;
        self.broadcast_state();
    }

    /// Connection teardown: a departing controller frees the controls. The
    /// engine lifts its held keys and starts the leave clock when it sees the
    /// change on its next frame.
    /// The phone that started Bad Apple!! reporting where its audio is.
    /// Anyone else's report is ignored.
    pub fn bad_apple_listener_report(&self, conn_id: u64, position_ms: f64, playing: bool) {
        let mut g = self.game.lock();
        let starter = g.controller.as_ref().is_some_and(|c| c.conn_id == conn_id);
        if g.active == Some(crate::game::GameKind::BadApple) && starter && position_ms.is_finite() {
            g.bad_apple_report = Some(crate::badapple::ListenerReport {
                position_ms,
                playing,
                at: Instant::now(),
            });
        }
    }

    /// A guest stopping Bad Apple!!: only the run they started (an operator's,
    /// or a deck's, is not theirs to stop).
    pub fn stop_bad_apple_listener(&self, conn_id: u64) -> Result<(), String> {
        {
            let g = self.game.lock();
            let theirs = g.active == Some(crate::game::GameKind::BadApple)
                && g.controller.as_ref().is_some_and(|c| c.conn_id == conn_id);
            if !theirs {
                return Err("Only the phone that started Bad Apple!! can stop it.".into());
            }
        }
        self.apply_game_mode(None, false, None, None)
    }

    pub fn game_controller_left(&self, conn_id: u64) {
        let mut g = self.game.lock();
        if g.controller.as_ref().is_some_and(|c| c.conn_id == conn_id) {
            g.controller = None;
        }
    }

    /// The running game ended itself (DOOM's child exited, nobody was
    /// playing). Stops the game like `set_game_mode(None)` and keeps the
    /// reason in status for a few seconds.
    pub fn end_game(&self, reason: &str) {
        let active = {
            let mut g = self.game.lock();
            let active = g.active;
            g.active = None;
            g.started = None;
            g.controller = None;
            g.keys.clear();
            g.ended = Some((reason.to_owned(), Instant::now()));
            active
        };
        if let Some(kind) = active {
            log::info!("game mode: {} ended — {reason}", kind.label());
        }
        self.broadcast_state();
    }

    /// Queue player injections for the running game. Collaborative like
    /// `paint`: inputs from all clients merge, oldest dropped under flood.
    /// No active-game check here: a playlist game cue runs without touching
    /// `active`, and the engine drains this queue every frame regardless — an
    /// input with no game to land in simply evaporates.
    pub fn game_input(&self, species: u8, points: &[crate::layers::DabPoint]) {
        let mut g = self.game.lock();
        g.last_input = Some(Instant::now());
        for p in points {
            if g.inputs.len() >= crate::game::MAX_QUEUED_INPUTS {
                g.inputs.remove(0);
            }
            g.inputs.push(crate::game::QueuedInput {
                angle: p.angle,
                radius: p.radius.clamp(0.0, 1.0),
                species,
            });
        }
    }

    /// Queue a named game action. Unlike the old hidden tap-quadrant scheme,
    /// controls say exactly what the engine will do. Commands are bounded by
    /// the same flood limit as point inputs.
    pub fn game_command(&self, command: crate::game::GameCommand, species: u8) {
        let mut game = self.game.lock();
        game.last_input = Some(Instant::now());
        if game.commands.len() >= crate::game::MAX_QUEUED_INPUTS {
            game.commands.remove(0);
        }
        game.commands.push((command, species));
    }

    /// One-shot: the operator has confirmed a close, so the next CloseRequested
    /// passes through. Cleared if they change their mind and keep working.
    pub fn confirm_close(&self) {
        self.close_confirmed.store(true, Ordering::SeqCst);
    }

    pub fn close_confirmed(&self) -> bool {
        self.close_confirmed.load(Ordering::SeqCst)
    }

    pub fn cancel_close(&self) {
        self.close_confirmed.store(false, Ordering::SeqCst);
    }

    pub fn set_close_guard_ready(&self, ready: bool) {
        self.close_guard_ready.store(ready, Ordering::SeqCst);
    }

    pub fn close_guard_ready(&self) -> bool {
        self.close_guard_ready.load(Ordering::SeqCst)
    }

    /// A device just completed its hello: stamp its place in connection order.
    pub fn note_client_connected(&self, client_id: &str) {
        let seq = self.client_connect_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut map = self.client_activity.lock();
        let entry = map.entry(client_id.to_owned()).or_default();
        entry.connect_seq = seq;
    }

    /// A device sent something that changes the show (a tap, a stroke, a
    /// fader move). Continuous streams (IMU, audio features) are deliberately
    /// not inputs here, same as the report timeline.
    pub fn note_client_input(&self, client_id: &str, kind: &'static str) {
        if client_id.is_empty() {
            return;
        }
        let mut map = self.client_activity.lock();
        let entry = map.entry(client_id.to_owned()).or_default();
        entry.last_input = Some((Instant::now(), kind));
    }

    /// True when a close was already refused moments ago — the operator is
    /// pressing X again, so let it through. Costs one accidental double-tap
    /// versus the possibility of an app that cannot be closed at all.
    pub fn close_attempted_recently(&self) -> bool {
        const WINDOW_MS: u64 = 5_000;
        let now = self.started.elapsed().as_millis() as u64;
        let previous = self.last_close_attempt_ms.swap(now, Ordering::SeqCst);
        previous != 0 && now.saturating_sub(previous) < WINDOW_MS
    }

    pub fn bump_config(&self) {
        self.config_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Record that OUR OWN CID was just heard on the wire from `from_ip` — a
    /// machine that is not us transmitting our sACN identity (see sacnwatch).
    pub fn note_own_cid_heard(&self, from_ip: &str) {
        // max(1): 0 is the "never" sentinel and a sighting in the first
        // millisecond of uptime must not read as one.
        let now = (self.started.elapsed().as_millis() as u64).max(1);
        self.own_cid_heard_ms.store(now, Ordering::SeqCst);
        let mut from = self.own_cid_heard_from.lock();
        if *from != from_ip {
            *from = from_ip.to_string();
        }
    }

    /// True when our own CID was heard from another machine within the last
    /// `within_ms` milliseconds — i.e. the shared identity is live on the wire
    /// right now, and transmitting ourselves would be a split brain.
    pub fn own_cid_heard_within(&self, within_ms: u64) -> bool {
        let at = self.own_cid_heard_ms.load(Ordering::SeqCst);
        at != 0 && (self.started.elapsed().as_millis() as u64).saturating_sub(at) <= within_ms
    }

    pub fn request_render_transition(&self) {
        self.request_render_transition_min(0.0);
    }

    /// A render transition that takes at least `min_secs`, whatever the
    /// manual transition time says.
    pub fn request_render_transition_min(&self, min_secs: f32) {
        self.transition_min_secs
            .store(min_secs.max(0.0).to_bits(), Ordering::SeqCst);
        self.render_transition_epoch.fetch_add(1, Ordering::SeqCst);
    }

    pub fn request_ready_take(&self) {
        self.ready_take_epoch.fetch_add(1, Ordering::SeqCst);
    }

    pub fn epoch(&self) -> u32 {
        self.config_epoch.load(Ordering::SeqCst)
    }

    pub fn push_pioneer_debug(
        &self,
        category: impl Into<String>,
        device: u8,
        summary: impl Into<String>,
        fields: BTreeMap<String, String>,
    ) {
        let entry = ProDjLinkDebugEntry {
            sequence: self.pioneer_debug_seq.fetch_add(1, Ordering::Relaxed),
            elapsed_ms: self.started.elapsed().as_millis() as u64,
            category: category.into(),
            device,
            summary: summary.into(),
            fields,
        };
        {
            let mut debug = self.pioneer_debug.lock();
            debug.push_back(entry.clone());
            while debug.len() > 400 {
                debug.pop_front();
            }
        }
        let _ = self.events.send(ServerMsg::ProDjLinkDebug { entry });
    }

    /// Mutate the config, persist it, and notify all clients with fresh state.
    pub fn update_config(&self, f: impl FnOnce(&mut AppConfig)) {
        let _save = self.config_save.lock();
        let snapshot = {
            let mut cfg = self.config.write();
            f(&mut cfg);
            cfg.clone()
        };
        let save_error = crate::config::save(&snapshot).err();
        if let Some(error) = &save_error {
            log::error!("failed to save config: {error}");
        }
        self.status.lock().config_error = save_error;
        self.bump_config();
        self.broadcast_state();
    }

    pub fn broadcast_state(&self) {
        let config = Box::new(self.config.read().clone());
        let status = self.status.lock().clone();
        let _ = self.events.send(ServerMsg::State { config, status });
    }

    /// Apply raw touches from `source` (a connection; public-floor sources are
    /// namespaced by the caller). `max_live` caps how many fingers this source
    /// may hold at once: extra touchdowns are ignored.
    pub fn touch(
        &self,
        source: u64,
        points: &[empyrean_patch::touch::TouchInput],
        color: empyrean_patch::touch::TouchColor,
        max_live: Option<usize>,
    ) {
        use empyrean_patch::touch::TouchPhase;
        let now = self.started.elapsed().as_secs_f32();
        let mut touches = self.touches.lock();
        for p in points {
            if p.phase == TouchPhase::Down
                && max_live.is_some_and(|max| touches.live_count(source) >= max)
            {
                continue;
            }
            touches.apply(source, now, *p, color);
        }
    }

    /// Lift every finger a disconnected source still holds.
    pub fn release_touches(&self, source: u64) {
        let now = self.started.elapsed().as_secs_f32();
        self.touches.lock().release_source(source, now);
    }

    /// Add live-draw dabs; the oldest are evicted when the buffer is full so a
    /// crowd drawing at once degrades gracefully instead of erroring.
    pub fn paint(
        &self,
        kind: crate::layers::PenKind,
        points: &[crate::layers::DabPoint],
        hue: f32,
        saturation: f32,
        brightness: f32,
        size: f32,
        intensity: f32,
    ) {
        // The shader samples the whole composition at `physical angle - rotation`.
        // Pointer coordinates arrive in physical/display space, so store them in
        // that same composition space. Otherwise a dab lands one global rotation
        // away from the finger. Directional pens need the identical basis change.
        let rotation = self.rotation.lock().angle;
        let mut dabs = self.dabs.lock();
        // Retain only the newest bounded batch and evict old dabs once. Repeated
        // Vec::remove(0) made a single oversized paint packet quadratic work on
        // the engine machine.
        let points = &points[points.len().saturating_sub(crate::layers::MAX_DABS)..];
        let overflow = dabs
            .len()
            .saturating_add(points.len())
            .saturating_sub(crate::layers::MAX_DABS);
        if overflow > 0 {
            let remove = overflow.min(dabs.len());
            dabs.drain(..remove);
        }
        for p in points {
            dabs.push(ActiveDab {
                dab: empyrean_patch::effects::Dab::new(
                    kind, *p, rotation, hue, saturation, brightness, size, intensity,
                ),
                born: Instant::now(),
            });
        }
    }

    pub fn trigger_effect(&self, mut cfg: EffectCfg) {
        self.effect_seq.fetch_add(1, Ordering::Relaxed);
        if cfg.kind != EffectKind::Rotate {
            // Client and automation positions name physical points on the gate;
            // the renderer consumes composition-space coordinates. Undo the
            // current whole-gate rotation so taps and stamps initially appear
            // exactly where they were aimed. Shapes also undo it from their own
            // orientation, keeping (for example) a tapped heart upright.
            let rotation = self.rotation.lock().angle;
            cfg.angle -= rotation;
            cfg.rotation -= rotation;
        }
        self.queue_effect(cfg, 0);
    }

    /// Queue an effect emitted by a patch node (`source` is its
    /// `effect_source`) without advancing the Tap input sequence (otherwise
    /// Tap → Event effect would self-trigger forever). It shows only where the
    /// patch wires that node's stream into a Render effects.
    pub fn trigger_effect_from_patch(&self, cfg: EffectCfg, source: u32) {
        self.queue_effect(cfg, source);
    }

    fn queue_effect(&self, cfg: EffectCfg, source: u32) {
        if cfg.kind == EffectKind::Rotate {
            self.rotation.lock().impulse(&cfg);
            return;
        }
        let mut effects = self.effects.lock();
        // Cap active effects; drop the oldest if the floor is spamming taps.
        if effects.len() >= crate::layers::MAX_EFFECTS {
            effects.remove(0);
        }
        effects.push(ActiveEffect {
            cfg,
            born: Instant::now(),
            source,
        });
    }

    /// Fire classic Layers/Scene DJ reactions, localizing each configured
    /// template to the deck that produced the event.
    pub fn trigger_dj_link_effects(&self, effects: &[EffectCfg], player: u8) {
        let angle = match player {
            1 => -std::f32::consts::FRAC_PI_2,
            2 => std::f32::consts::FRAC_PI_2,
            _ => f32::from(player.saturating_sub(1)) * std::f32::consts::FRAC_PI_2,
        };
        let hue = if player == 1 { 0.58 } else { 0.08 };
        for template in effects {
            let mut effect = template.clone();
            effect.angle = angle;
            if effect.hue < 0.0 {
                effect.hue = hue;
            }
            self.trigger_effect(effect);
        }
    }

    pub fn start_video(&self, conn_id: u64, owner_id: &str, title: String, source_url: String) {
        let mut v = self.video.lock();
        v.active = true;
        v.owner_conn_id = conn_id;
        v.owner_id = owner_id.to_owned();
        v.title = title.chars().take(160).collect();
        v.source_url = source_url.chars().take(2048).collect();
        v.width = 0;
        v.height = 0;
        v.rgba.clear();
        v.frames = 0;
        v.fps = 0.0;
        v.last_frame = None;
        v.revision = v.revision.wrapping_add(1);
    }

    /// Stop the current source, returning whether this caller actually owned (or
    /// force-stopped) it. The return value lets the server clear soundtrack data
    /// without a stale disconnect blanking the new owner's beat source.
    pub fn stop_video(&self, conn_id: Option<u64>) -> bool {
        let mut v = self.video.lock();
        if conn_id.is_some_and(|id| id != v.owner_conn_id) {
            return false;
        }
        v.active = false;
        v.owner_conn_id = 0;
        v.width = 0;
        v.height = 0;
        v.rgba.clear();
        v.fps = 0.0;
        v.last_frame = None;
        v.revision = v.revision.wrapping_add(1);
        true
    }

    pub fn push_video_frame(&self, conn_id: u64, width: u16, height: u16, rgba: &[u8]) -> bool {
        let expected = width as usize * height as usize * 4;
        if width == 0
            || height == 0
            || width > crate::protocol::MAX_VIDEO_DIMENSION
            || height > crate::protocol::MAX_VIDEO_DIMENSION
            || rgba.len() != expected
        {
            return false;
        }
        let mut v = self.video.lock();
        if !v.active || v.owner_conn_id != conn_id {
            return false;
        }
        let now = Instant::now();
        if let Some(last) = v.last_frame {
            let instant_fps = 1.0 / now.duration_since(last).as_secs_f32().max(0.001);
            v.fps = if v.fps == 0.0 {
                instant_fps
            } else {
                v.fps * 0.85 + instant_fps * 0.15
            };
        }
        v.last_frame = Some(now);
        v.width = width;
        v.height = height;
        v.rgba.clear();
        v.rgba.extend_from_slice(rgba);
        v.frames += 1;
        v.revision = v.revision.wrapping_add(1);
        true
    }
}
