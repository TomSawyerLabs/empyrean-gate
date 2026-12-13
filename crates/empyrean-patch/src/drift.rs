//! Drift: exposed knobs that wander on their own, so a patch nobody touches
//! keeps evolving for hours without repeating (`ExposedParam::drift`,
//! plans/live-patches-and-ai.md part B).
//!
//! Each drifting knob carries an Ornstein-Uhlenbeck offset: it moves
//! smoothly, is pulled back toward 0 (the knob's set value), and has a
//! stationary spread of about 1. How the offset bends the value depends on
//! the knob:
//!
//! - a rate (`integrate`) is scaled by `exp(offset)`, so a drifting speed
//!   never stalls or reverses;
//! - any other number moves by a share of its range;
//! - a whole-number param (`ParamDef::rounded`) holds its value and steps to
//!   a neighbour only once the walk has gone a quarter step past the
//!   boundary and stayed there for two seconds, so the node never flickers
//!   between two versions of itself.
//!
//! The crew's walk switch, depth and speed (`DriftInputs`) act on every
//! drifting knob at once. A knob's own setting is never written: the
//! document keeps the set value, and a play on the knob moves the centre the
//! drift wanders around.

/// The crew's autopilot controls, as the runtime sees them.
#[derive(Debug, Clone, Copy)]
pub struct DriftInputs {
    /// Off: every knob sits at its set value (offsets are kept, not reset).
    pub enabled: bool,
    /// Multiplies every knob's `drift` (how far knobs wander).
    pub depth: f32,
    /// Seconds over which an offset decorrelates (how fast knobs wander).
    pub tau: f32,
}

impl Default for DriftInputs {
    /// Off, at the gate's default depth and pace.
    fn default() -> Self {
        Self {
            enabled: false,
            depth: 1.0,
            tau: DEFAULT_TAU,
        }
    }
}

/// The time scale at the crew's default walk speed (the layer stack's own).
pub const DEFAULT_TAU: f32 = 45.0;
/// Spread of a non-rate knob at drift 1 and depth 1, as a share of its range.
const SPAN: f32 = 0.15;
/// Spread of a rate's exponent at drift 1 and depth 1.
const RATE_SPAN: f32 = 0.45;
/// How far past a boundary a whole-number knob must go (in steps), and for
/// how long, before it moves to the next value.
const STEP_MARGIN: f32 = 0.25;
const STEP_DWELL: f32 = 2.0;

/// One drifting knob of a running patch.
#[derive(Debug, Clone)]
pub(crate) struct DriftKnob {
    /// Index of the node in the (flattened) document.
    pub node: usize,
    pub param: String,
    /// The node's id, for carrying the state across an edit.
    pub node_id: String,
    amount: f32,
    min: f32,
    max: f32,
    integrate: bool,
    rounded: bool,
    offset: f32,
    rng: u64,
    /// Whole-number knobs: the value shown, the set value's step (to tell
    /// a play from the walk), and a candidate serving out its dwell.
    held: f32,
    base_step: f32,
    pending: f32,
    pending_secs: f32,
    /// The value this frame; NaN while drift is off.
    pub value: f32,
}

impl DriftKnob {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        node: usize,
        node_id: &str,
        param: &str,
        amount: f32,
        (min, max): (f32, f32),
        integrate: bool,
        rounded: bool,
        seed: u64,
    ) -> Self {
        Self {
            node,
            param: param.to_string(),
            node_id: node_id.to_string(),
            amount: amount.clamp(0.0, 1.0),
            min,
            max,
            integrate,
            rounded,
            offset: 0.0,
            rng: knob_seed(node_id, param, seed),
            held: f32::NAN,
            base_step: f32::NAN,
            pending: f32::NAN,
            pending_secs: 0.0,
            value: f32::NAN,
        }
    }

    /// Start this knob's walk where `old` (the same knob before an edit) is.
    pub fn adopt(&mut self, old: &DriftKnob) {
        self.offset = old.offset;
        self.rng = old.rng;
        self.held = old.held;
        self.base_step = old.base_step;
        self.pending = old.pending;
        self.pending_secs = old.pending_secs;
    }

    /// A fresh, different walk (a patch put on air anew).
    pub fn reseed(&mut self, seed: u64) {
        self.rng = knob_seed(&self.node_id, &self.param, seed);
    }

    /// Advance one frame around the set value `base`.
    pub fn step(&mut self, base: f32, inputs: &DriftInputs, dt: f32) {
        if !inputs.enabled || !base.is_finite() {
            self.value = f32::NAN;
            return;
        }
        let tau = if inputs.tau.is_finite() { inputs.tau.max(0.5) } else { DEFAULT_TAU };
        let k = (dt / tau).min(0.5);
        self.offset += -self.offset * k + self.gaussian() * (2.0 * k).sqrt();
        self.offset = self.offset.clamp(-2.5, 2.5);
        let depth = if inputs.depth.is_finite() { inputs.depth.clamp(0.0, 4.0) } else { 1.0 };
        let a = self.amount * depth;
        let walked = if self.integrate {
            base * (self.offset * RATE_SPAN * a).clamp(-1.0, 1.0).exp()
        } else {
            base + self.offset * SPAN * (self.max - self.min) * a
        }
        .clamp(self.min, self.max);
        self.value = if self.rounded && !self.integrate {
            self.stepped(base, walked, dt)
        } else {
            walked
        };
    }

    fn stepped(&mut self, base: f32, walked: f32, dt: f32) -> f32 {
        let base_step = base.round();
        if self.held.is_nan() || base_step != self.base_step {
            // First frame, or someone played the knob: follow them at once.
            self.base_step = base_step;
            self.held = base_step;
            self.pending = f32::NAN;
            self.pending_secs = 0.0;
        }
        let want = walked.round();
        let past = if want > self.held {
            walked - (self.held + 0.5)
        } else {
            (self.held - 0.5) - walked
        };
        if want == self.held || past < STEP_MARGIN {
            self.pending = f32::NAN;
            self.pending_secs = 0.0;
        } else {
            if self.pending != want {
                self.pending = want;
                self.pending_secs = 0.0;
            }
            self.pending_secs += dt;
            if self.pending_secs >= STEP_DWELL {
                // One step at a time, even after a big excursion.
                self.held += (want - self.held).signum();
                self.pending = f32::NAN;
                self.pending_secs = 0.0;
            }
        }
        self.held.clamp(self.min, self.max)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    /// Roughly N(0, 1) (a sum of three uniforms), plenty for drift.
    fn gaussian(&mut self) -> f32 {
        let mut acc = 0.0f32;
        for _ in 0..3 {
            acc += (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32;
        }
        (acc - 1.5) * 1.6
    }
}

/// FNV-1a of "node.param" mixed with `seed`, never zero (xorshift's one
/// stuck state).
fn knob_seed(node_id: &str, param: &str, seed: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in node_id.bytes().chain(std::iter::once(b'.')).chain(param.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let h = h ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if h == 0 { 0x853c_49e6_748f_ea9b } else { h }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: DriftInputs = DriftInputs { enabled: true, depth: 1.0, tau: 5.0 };

    fn run(knob: &mut DriftKnob, base: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|_| {
                knob.step(base, &ON, 1.0 / 60.0);
                knob.value
            })
            .collect()
    }

    #[test]
    fn a_rate_wanders_but_never_stalls_or_reverses() {
        let mut k = DriftKnob::new(0, "n", "speed", 1.0, (-4.0, 4.0), true, false, 0);
        let v = run(&mut k, 0.3, 20_000);
        let e = std::f32::consts::E;
        assert!(v.iter().all(|x| *x > 0.3 / e - 1e-4 && *x < 0.3 * e + 1e-4));
        let hi = v.iter().cloned().fold(f32::MIN, f32::max);
        let lo = v.iter().cloned().fold(f32::MAX, f32::min);
        assert!(hi - lo > 0.1, "{lo}..{hi}");
        let mut still = DriftKnob::new(0, "n", "speed", 1.0, (-4.0, 4.0), true, false, 0);
        assert!(run(&mut still, 0.0, 600).iter().all(|x| *x == 0.0), "a stopped rate stays stopped");
    }

    #[test]
    fn a_number_wanders_around_its_set_value_within_range() {
        let mut k = DriftKnob::new(0, "n", "v", 1.0, (0.0, 1.0), false, false, 0);
        let v = run(&mut k, 0.5, 60_000);
        assert!(v.iter().all(|x| (0.0..=1.0).contains(x)));
        let mean = v.iter().sum::<f32>() / v.len() as f32;
        assert!((mean - 0.5).abs() < 0.08, "{mean}");
        // At the gate's own pace a frame's move is a fraction of a percent.
        let paced = DriftInputs { tau: DEFAULT_TAU, ..ON };
        let mut slow = DriftKnob::new(0, "n", "v", 1.0, (0.0, 1.0), false, false, 0);
        let mut last = 0.5;
        for _ in 0..60_000 {
            slow.step(0.5, &paced, 1.0 / 60.0);
            assert!((slow.value - last).abs() < 0.01, "{last} -> {}", slow.value);
            last = slow.value;
        }
        let mut none = DriftKnob::new(0, "n", "v", 0.0, (0.0, 1.0), false, false, 0);
        assert!(run(&mut none, 0.5, 600).iter().all(|x| *x == 0.5), "drift 0 stays put");
    }

    #[test]
    fn a_whole_number_steps_one_at_a_time_and_rarely() {
        let mut k = DriftKnob::new(0, "n", "arms", 1.0, (1.0, 12.0), false, true, 0);
        let v = run(&mut k, 5.0, 60 * 600);
        assert!(v.iter().all(|x| x.fract() == 0.0), "always a whole number");
        let changes: Vec<f32> = v.windows(2).filter(|w| w[0] != w[1]).map(|w| (w[1] - w[0]).abs()).collect();
        assert!(!changes.is_empty(), "it does move");
        assert!(changes.iter().all(|d| *d == 1.0), "one step at a time");
        // Every change waits out the dwell: at most one per two seconds.
        assert!(changes.len() <= 600 / 2, "{}", changes.len());
    }

    #[test]
    fn a_whole_number_follows_a_play_at_once() {
        let mut k = DriftKnob::new(0, "n", "arms", 1.0, (1.0, 12.0), false, true, 0);
        run(&mut k, 5.0, 600);
        k.step(9.0, &ON, 1.0 / 60.0);
        assert_eq!(k.value, 9.0);
    }

    #[test]
    fn off_means_the_set_value_and_seeds_change_the_walk() {
        let mut k = DriftKnob::new(0, "n", "v", 1.0, (0.0, 1.0), false, false, 0);
        k.step(0.5, &DriftInputs::default(), 1.0 / 60.0);
        assert!(k.value.is_nan(), "no override while off");
        let a = run(&mut DriftKnob::new(0, "n", "v", 1.0, (0.0, 1.0), false, false, 0), 0.5, 600);
        let b = run(&mut DriftKnob::new(0, "n", "v", 1.0, (0.0, 1.0), false, false, 0), 0.5, 600);
        assert_eq!(a, b, "the same knob and seed walk the same way");
        let mut c = DriftKnob::new(0, "n", "v", 1.0, (0.0, 1.0), false, false, 0);
        c.reseed(7);
        assert_ne!(run(&mut c, 0.5, 600), a);
    }
}
