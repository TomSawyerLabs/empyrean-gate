//! The classic layer stack as a patch.
//!
//! [`to_patch`] turns a stack (its layers and the motion settings saved with
//! it) into a [`PatchDoc`] that looks the same: one generator per layer, all
//! composited by a Blend (chained past eight layers) into the Output. It is
//! how scene studies, saved stacks and old configs cross over to patches, so
//! it outlives the stack's own render path.
//!
//! What carries over, and how (`gate.wgsl`'s `layer_color` against the
//! generator bodies in `codegen`):
//!
//! - Each kind's `param_a..d` land on the generator's own knobs, rescaled
//!   where the node works in other units (Spiral arms 1..12, Wedges slices,
//!   Radial waves' base frequency folded into Scale, and so on).
//! - A rate the layer integrates (`LayerCfg::phase_rate`) becomes the node's
//!   Speed; the stack's master speed is multiplied into every speed.
//! - A layer's `audio_amount` coupling becomes wiring: Audio → Map range →
//!   Math (× or + the knob) → the param the layer's shader scaled. Each one is
//!   linear in one band, so this is exact. A coupling too small to change a
//!   pixel is left out.
//! - The autopilot: every walked param becomes an exposed knob with a drift
//!   matching the layer's wander radius (× the stack's walk depth), the
//!   stack's walk speed becomes [`PatchDoc::walk_speed`], and "walk layers"
//!   becomes an Autopilot node on the Blend opacities.
//! - What has no equivalent is listed in [`Converted::notes`] rather than
//!   dropped silently: tilt, a walked direction switch (a Select cannot
//!   drift), switched-off layers, the Video layer's tint and audio.

use crate::layers::{BlendMode, LayerCfg, LayerKind};
use crate::{Edge, ExposedParam, NodeInst, PatchDoc, PortRef};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A layer stack and the motion settings saved with it: the fields of a saved
/// stack (or a scene study) that shape the picture. Deserializes from a saved
/// stack's JSON as it is; the fields it does not use are ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Stack {
    pub name: String,
    pub layers: Vec<LayerCfg>,
    pub master_speed: f32,
    pub walk_enabled: bool,
    pub walk_layers: bool,
    pub walk_min_layers: u32,
    pub walk_speed: f32,
    pub walk_depth: f32,
}

impl Default for Stack {
    /// As a saved stack defaults.
    fn default() -> Self {
        Self {
            name: String::new(),
            layers: Vec::new(),
            master_speed: 1.0,
            walk_enabled: false,
            walk_layers: false,
            walk_min_layers: 1,
            walk_speed: 1.0,
            walk_depth: 1.0,
        }
    }
}

/// A converted stack: the patch, and what did not carry over.
#[derive(Debug, Clone)]
pub struct Converted {
    pub doc: PatchDoc,
    /// One line per thing the patch cannot do as the stack did, for the log
    /// and the operator. Empty when the conversion is complete.
    pub notes: Vec<String>,
}

/// Layers one Blend composites; more chain into a second Blend.
const BLEND_LAYERS: usize = 8;
/// Seconds an Autopilot output takes to fade. The stack eased layers in and
/// out exponentially with a four-second time constant (most of the way in
/// about eight).
const AUTOPILOT_FADE: f32 = 8.0;
/// The stack's layer walk flipped once per walk period: 45 s at walk speed 1.
const AUTOPILOT_PERIOD: f32 = 45.0;
/// The OU walk's drift on a Number knob moves it by `0.15 × range × drift`
/// per unit offset (`drift::DriftKnob`).
const DRIFT_SPAN: f32 = 0.15;

/// Convert a stack to a patch.
pub fn to_patch(stack: &Stack) -> Converted {
    let mut b = Build::new(stack);
    b.run();
    Converted { doc: b.doc, notes: b.notes }
}

/// An audio band a layer couples to.
#[derive(Clone, Copy)]
enum Band {
    Level,
    Bass,
    Mid,
    Treble,
    Onset,
}

impl Band {
    fn port(self) -> &'static str {
        match self {
            Band::Level => "level",
            Band::Bass => "bass",
            Band::Mid => "mid",
            Band::Treble => "treble",
            Band::Onset => "onset",
        }
    }
}

/// How a coupled param combines its knob with the band: `knob × f(band)` or
/// `knob + f(band)`, where f runs linearly from `lo` (band 0) to `hi` (band 1).
#[derive(Clone, Copy)]
enum Couple {
    Mul { lo: f32, hi: f32, band: Band },
    Add { lo: f32, hi: f32, band: Band },
}

/// How the stack's walk moved a param, in the node's units.
#[derive(Clone, Copy)]
enum Walk {
    /// Not walked.
    No,
    /// A rate, scaled by `exp(0.45 × offset × amount)`: drift = the amount.
    Rate,
    /// Moved by `offset × radius`.
    By(f32),
}

/// One knob of a generator: its value in the node's units, how the walk moved
/// it, its audio coupling, and whether it shows on the Control surface.
struct Knob {
    param: &'static str,
    value: f32,
    walk: Walk,
    couple: Option<Couple>,
    expose: bool,
}

fn knob(param: &'static str, value: f32) -> Knob {
    Knob { param, value, walk: Walk::No, couple: None, expose: false }
}

impl Knob {
    /// Shown on the Control surface, and walked by `walk`.
    fn live(mut self, walk: Walk) -> Self {
        self.walk = walk;
        self.expose = true;
        self
    }
    fn couple(mut self, couple: Couple) -> Self {
        self.couple = Some(couple);
        self
    }
}

struct Build<'a> {
    stack: &'a Stack,
    doc: PatchDoc,
    notes: Vec<String>,
    /// The Audio node reading each source, once made.
    audio: BTreeMap<u32, String>,
    /// Rows used in each layout column.
    rows: [usize; 4],
}

/// Layout columns: audio, couplings, generators, Blends and the Output.
const COL_X: [f32; 4] = [0.0, 260.0, 560.0, 860.0];
const ROW_Y: f32 = 150.0;

impl<'a> Build<'a> {
    fn new(stack: &'a Stack) -> Self {
        let walk_speed = if stack.walk_enabled {
            finite(stack.walk_speed, 1.0).clamp(0.05, 20.0)
        } else {
            1.0
        };
        Self {
            stack,
            doc: PatchDoc {
                name: stack.name.clone(),
                walk_speed,
                ..PatchDoc::default()
            },
            notes: Vec::new(),
            audio: BTreeMap::new(),
            rows: [0; 4],
        }
    }

    /// How far the walk moves this stack's layer `l`: its walk amount × the
    /// stack's walk depth, as the engine scales it; 0 with the walk off.
    fn walk_amount(&self, l: &LayerCfg) -> f32 {
        if !self.stack.walk_enabled {
            return 0.0;
        }
        (finite(l.walk_amount, 0.0) * finite(self.stack.walk_depth, 1.0)).clamp(0.0, 3.0)
    }

    fn add_node(&mut self, id: String, kind: &str, col: usize) -> String {
        let row = self.rows[col];
        self.rows[col] += 1;
        self.doc.nodes.push(NodeInst {
            id: id.clone(),
            kind: kind.into(),
            pos: [COL_X[col], row as f32 * ROW_Y],
            ..NodeInst::default()
        });
        id
    }

    fn node_mut(&mut self, id: &str) -> &mut NodeInst {
        self.doc.nodes.iter_mut().find(|n| n.id == id).expect("node just made")
    }

    fn set(&mut self, id: &str, param: &str, value: f32) {
        self.node_mut(id).params.insert(param.into(), value);
    }

    fn wire(&mut self, from: &str, from_port: &str, to: &str, to_port: &str) {
        self.doc.edges.push(Edge {
            from: PortRef { node: from.into(), port: from_port.into() },
            to: PortRef { node: to.into(), port: to_port.into() },
        });
    }

    fn expose(&mut self, node: &str, param: &str, label: String, drift: f32) {
        self.doc.exposed.push(ExposedParam {
            node: node.into(),
            param: param.into(),
            label,
            drift,
            ..ExposedParam::default()
        });
    }

    /// The Audio node reading `source`, made on first use.
    fn audio(&mut self, source: u32) -> String {
        let source = source.min(crate::abi::MAX_AUDIO_SOURCES as u32 - 1);
        if let Some(id) = self.audio.get(&source) {
            return id.clone();
        }
        let id = self.add_node(format!("audio{}", source + 1), "audio", 0);
        self.set(&id, "source", source as f32);
        self.audio.insert(source, id.clone());
        id
    }

    fn run(&mut self) {
        let stack = self.stack;
        // Each layer's picture, and its blend mode and opacity.
        let mut pictures: Vec<(String, &LayerCfg, String)> = Vec::new();
        for (k, l) in stack.layers.iter().enumerate() {
            let name = layer_name(l, k);
            if !l.enabled {
                self.notes.push(format!("{name}: switched off in the stack, so left out"));
                continue;
            }
            if let Some(id) = self.layer(k, l, &name) {
                pictures.push((id, l, name));
            }
        }

        let pilot = if stack.walk_enabled && stack.walk_layers && pictures.len() >= 2 {
            let id = self.add_node("autopilot".into(), crate::registry::AUTOPILOT_KIND, 1);
            let count = pictures.len().min(crate::registry::AUTOPILOT_OUTPUTS);
            if pictures.len() > count {
                self.notes.push(format!(
                    "the layer walk brings only the first {count} layers in and out (the Autopilot has {count} outputs)"
                ));
            }
            self.set(&id, "count", count as f32);
            self.set(&id, "min_on", stack.walk_min_layers.min(count as u32) as f32);
            self.set(&id, "period", AUTOPILOT_PERIOD);
            self.set(&id, "fade", AUTOPILOT_FADE);
            Some((id, count))
        } else {
            None
        };

        // Blends of up to eight layers, each over the last; the first over
        // black, as the stack starts.
        let mut below: Option<String> = None;
        for (chunk_index, chunk) in pictures.chunks(BLEND_LAYERS).enumerate() {
            let mix = self.add_node(
                if chunk_index == 0 { "mix".into() } else { format!("mix{}", chunk_index + 1) },
                "blend",
                3,
            );
            self.node_mut(&mix).layers = chunk.len() as u32;
            if let Some(prev) = &below {
                self.wire(prev, "out", &mix, "base");
            }
            for (j, (picture, l, name)) in chunk.iter().enumerate() {
                let k = chunk_index * BLEND_LAYERS + j;
                let slot = j as u32 + 1;
                let over = crate::registry::layer_name("over", slot);
                let mode = crate::registry::layer_name("mode", slot);
                let opacity = crate::registry::layer_name("opacity", slot);
                self.wire(picture, "out", &mix, &over);
                self.set(&mix, &mode, blend_index(l.blend) as f32);
                let value = finite(l.opacity, 1.0).clamp(0.0, 1.0);
                match &pilot {
                    Some((pilot, count)) if k < *count => {
                        // Opacity × the Autopilot's output for this layer.
                        let gate = self.add_node(format!("{picture}_on"), "scalar_math", 2);
                        self.set(&gate, "op", 2.0);
                        self.set(&gate, "b", value);
                        self.wire(pilot, &format!("out{}", k + 1), &gate, "a");
                        self.wire(&gate, "out", &mix, &opacity);
                        self.expose(&gate, "b", format!("{name} opacity"), 0.0);
                    }
                    _ => {
                        self.set(&mix, &opacity, value);
                        self.expose(&mix, &opacity, format!("{name} opacity"), 0.0);
                    }
                }
            }
            below = Some(mix);
        }

        let out = self.add_node("out".into(), "output", 3);
        if let Some(top) = below {
            self.wire(&top, "out", &out, "in");
        }
    }

    /// Make layer `k`'s generator (and whatever feeds it); returns the node
    /// whose `out` is the layer's picture.
    fn layer(&mut self, k: usize, l: &LayerCfg, name: &str) -> Option<String> {
        let a = self.walk_amount(l);
        let ms = finite(self.stack.master_speed, 1.0).max(0.0);
        let speed = finite(l.speed, 1.0) * ms;
        let scale = finite(l.scale, 1.0);
        let aud = finite(l.audio_amount, 0.0).clamp(0.0, 1.0);
        let bright = finite(l.brightness, 1.0);
        // The walk keeps param_a..c in 0..1, and the stack runs walked.
        let pa = finite(l.param_a, 0.5).clamp(0.0, 1.0);
        let pb = finite(l.param_b, 0.5).clamp(0.0, 1.0);
        let pc = finite(l.param_c, 0.5).clamp(0.0, 1.0);
        let pd = finite(l.param_d, 0.5);
        let hue = finite(l.hue, 0.0).rem_euclid(1.0);
        let hue_range = finite(l.hue_range, 0.0);

        if l.tilt_amount != 0.0 {
            self.notes.push(format!("{name}: tilt has no patch equivalent yet, so it is left out"));
        }
        // The walk's per-param radius (`walked_layer` in the engine), in the
        // layer's units.
        let r_ab = 0.2 * a;
        let speed_knob = knob("speed", speed).live(Walk::Rate);
        // Sparkle, Meteors and Warp hash their phase into cells, and the
        // stack holds a negative phase at 0 for them (`split_phase`): still.
        let epoch_speed = knob("speed", speed.max(0.0)).live(Walk::Rate);
        let scale_knob = knob("scale", scale).live(Walk::By(0.4 * a * scale));
        let hue_knob = knob("hue", hue).live(Walk::By(0.12 * a));
        let hue_range_knob = knob("hue_range", hue_range).live(Walk::By(0.08 * a));
        let sat_knob = knob("saturation", finite(l.saturation, 0.9));
        let bright_knob = |factor: f32, couple: Option<Couple>| {
            let k = knob("brightness", bright * factor).live(Walk::By(0.25 * a * bright * factor));
            match couple {
                Some(c) => k.couple(c),
                None => k,
            }
        };
        let mul = |lo: f32, hi: f32, band: Band| Some(Couple::Mul { lo, hi, band });
        // A direction switch at 0.5 that the walk could reach (its offsets
        // stop at ±2.5) flipped now and then; a Select cannot drift.
        let walked_dir = |value: f32, name: &str, notes: &mut Vec<String>| {
            if (value - 0.5).abs() < 2.5 * r_ab {
                notes.push(format!("{name}: the walk no longer flips its direction (a Select cannot drift)"));
            }
        };

        let (kind, knobs): (&str, Vec<Knob>) = match l.kind {
            LayerKind::Solid => (
                "solid",
                vec![hue_knob, sat_knob, bright_knob(1.0, mul(1.0 - 0.5 * aud, 1.0 + 0.5 * aud, Band::Level))],
            ),
            // Hue = hue + (rn + phase·0.1)·range: Rainbow with no wheel,
            // whose hue runs with phase·0.03.
            LayerKind::GradientRadial => (
                "rainbow",
                vec![
                    knob("turns", 0.0),
                    knob("speed", speed * hue_range * 0.1 / 0.03).live(Walk::Rate),
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, mul(1.0, 1.0 + aud, Band::Bass)),
                ],
            ),
            LayerKind::NoiseField => (
                "noise_field",
                vec![
                    scale_knob,
                    speed_knob,
                    knob("threshold", pa)
                        .live(Walk::By(r_ab))
                        .couple(Couple::Add { lo: 0.0, hi: -0.6 * aud, band: Band::Bass }),
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, None),
                ],
            ),
            LayerKind::NoiseColor => (
                "noise_color",
                vec![
                    scale_knob,
                    speed_knob,
                    hue_knob,
                    sat_knob,
                    bright_knob(1.0, mul(1.0 - 0.3 * aud, 1.0 + 0.9 * aud, Band::Level)),
                ],
            ),
            // Base frequency 2 + 10a folds into Scale (the node's is 6);
            // its pow(v, 2) is Sharpness ⅓.
            LayerKind::RadialWaves => {
                let fold = (2.0 + 10.0 * pa) / 6.0;
                let scale_r = ((0.4 * a * scale * fold).powi(2) + (r_ab * 10.0 / 6.0 * scale).powi(2)).sqrt();
                (
                    "radial_waves",
                    vec![
                        knob("waves", 1.0 + (pb * 6.0).floor()).live(Walk::By(r_ab * 6.0)),
                        knob("scale", scale * fold).live(Walk::By(scale_r)),
                        speed_knob,
                        knob("sharpness", 1.0 / 3.0),
                        hue_knob,
                        hue_range_knob,
                        sat_knob,
                        bright_knob(1.0, mul(1.0 - 0.6 * aud, 1.0 + 0.8 * aud, Band::Bass)),
                    ],
                )
            }
            LayerKind::Spiral => {
                let twist = (pb * 8.0 - 4.0) * scale;
                let twist_r = ((r_ab * 8.0 * scale).powi(2) + (0.4 * a * twist).powi(2)).sqrt();
                (
                    "spiral",
                    vec![
                        knob("arms", (pa * 12.0).floor().max(1.0)).live(Walk::By(r_ab * 12.0)),
                        knob("twist", twist).live(Walk::By(twist_r)),
                        speed_knob,
                        knob("sharpness", pc).live(Walk::By(r_ab)),
                        hue_knob,
                        hue_range_knob,
                        sat_knob,
                        bright_knob(1.0, mul(1.0 - 0.5 * aud, 1.0 + 0.5 * aud, Band::Mid)),
                    ],
                )
            }
            LayerKind::Plasma => (
                "plasma",
                vec![
                    scale_knob,
                    speed_knob,
                    hue_knob.couple(Couple::Add { lo: 0.0, hi: 0.1 * aud, band: Band::Mid }),
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, None),
                ],
            ),
            // Travel rate (0.2 + 1.5a + 0.8·aud·level)·speed, ×0.2 in the body.
            LayerKind::SpokeChase => {
                walked_dir(pb, name, &mut self.notes);
                let base = 0.2 + 1.5 * pa;
                // A negative speed runs the comets the other way.
                let inward = (pb >= 0.5) != (speed < 0.0);
                (
                    "spoke_chase",
                    vec![
                        knob("speed", speed.abs())
                            .live(Walk::Rate)
                            .couple(Couple::Mul { lo: base, hi: base + 0.8 * aud, band: Band::Level }),
                        knob("direction", if inward { 1.0 } else { 0.0 }),
                        knob("tail", 0.05 + pc * 0.4).live(Walk::By(r_ab * 0.4)),
                        hue_knob,
                        hue_range_knob,
                        sat_knob,
                        bright_knob(1.0, None),
                    ],
                )
            }
            LayerKind::Sparkle => (
                "sparkle",
                vec![
                    knob("density", pa)
                        .live(Walk::By(r_ab))
                        .couple(Couple::Mul { lo: 1.0 - 0.7 * aud, hi: 1.0 + 0.8 * aud, band: Band::Treble }),
                    knob("twinkle", pb).live(Walk::By(r_ab)),
                    epoch_speed,
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, None),
                ],
            ),
            LayerKind::BeatRings => {
                walked_dir(pb, name, &mut self.notes);
                let id = self.generator(k, "beat_rings", name);
                let src = self.audio(l.audio_source);
                self.wire(&src, "beat_phase", &id, "front");
                self.set(&id, "ends", 1.0);
                return Some(self.knobs(
                    &id,
                    name,
                    l.audio_source,
                    a,
                    vec![
                        knob("width", 0.02 + pa * 0.3).live(Walk::By(r_ab * 0.3)),
                        knob("direction", if pb >= 0.5 { 1.0 } else { 0.0 }),
                        hue_knob,
                        hue_range_knob,
                        sat_knob,
                        bright_knob(1.0, mul(1.0 - 0.5 * aud, 1.0 + 0.2 * aud, Band::Onset)),
                    ],
                ));
            }
            LayerKind::Breathe => {
                let id = self.generator(k, "breathe", name);
                if aud > 0.0 {
                    let src = self.audio(l.audio_source);
                    self.wire(&src, "beat_phase", &id, "beat_phase");
                }
                return Some(self.knobs(
                    &id,
                    name,
                    l.audio_source,
                    a,
                    vec![
                        speed_knob,
                        knob("floor", pa).live(Walk::By(r_ab)),
                        knob("beat", aud),
                        bright_knob(1.0, None),
                    ],
                ));
            }
            LayerKind::Rainbow => (
                "rainbow",
                vec![
                    knob("turns", (pa * 4.0 + 0.5).floor().max(1.0)).live(Walk::By(r_ab * 4.0)),
                    speed_knob,
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, mul(1.0 - 0.2 * aud, 1.0 + 0.4 * aud, Band::Level)),
                ],
            ),
            LayerKind::Wedges => {
                let id = self.generator(k, "wedges", name);
                // Flash = audio_amount × onset, with no knob of its own.
                if aud > 0.0 {
                    let src = self.audio(l.audio_source);
                    let m = self.add_node(format!("{id}_flash"), "map_range", 1);
                    self.set(&m, "out_min", 0.0);
                    self.set(&m, "out_max", aud);
                    self.wire(&src, Band::Onset.port(), &m, "in");
                    self.wire(&m, "out", &id, "flash");
                }
                return Some(self.knobs(
                    &id,
                    name,
                    l.audio_source,
                    a,
                    vec![
                        knob("slices", 2.0 + (pa * 14.0).floor()).live(Walk::By(r_ab * 14.0)),
                        knob("softness", 0.05 + pc * 0.3).live(Walk::By(r_ab * 0.3)),
                        knob("twist", pb).live(Walk::By(r_ab)),
                        speed_knob,
                        hue_knob,
                        hue_range_knob,
                        sat_knob,
                        bright_knob(1.0, None),
                    ],
                ));
            }
            // The node draws at 0.6 of Brightness; the layer at full.
            LayerKind::Interference => (
                "interference",
                vec![
                    knob("frequency", pa).live(Walk::By(r_ab)),
                    knob("orbit", pb).live(Walk::By(r_ab)),
                    knob("sharpness", pc).live(Walk::By(r_ab)),
                    scale_knob,
                    speed_knob,
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0 / 0.6, mul(1.0 - 0.4 * aud, 1.0 + 0.4 * aud, Band::Mid)),
                ],
            ),
            // Reach 0.4 + 0.6a + 0.35·aud·bass = the node's 0.4 + 0.6·reach.
            LayerKind::Fire => (
                "fire",
                vec![
                    knob("reach", pa)
                        .live(Walk::By(r_ab))
                        .couple(Couple::Add { lo: 0.0, hi: 0.35 * aud / 0.6, band: Band::Bass }),
                    knob("stretch", pb).live(Walk::By(r_ab)),
                    scale_knob,
                    speed_knob,
                    hue_knob,
                    sat_knob,
                    bright_knob(1.0, None),
                ],
            ),
            LayerKind::Meteors => {
                walked_dir(pc, name, &mut self.notes);
                (
                    "meteors",
                    vec![
                        knob("density", pa).live(Walk::By(r_ab)),
                        knob("tail", pb).live(Walk::By(r_ab)),
                        knob("direction", if pc >= 0.5 { 1.0 } else { 0.0 }),
                        epoch_speed,
                        hue_knob,
                        hue_range_knob,
                        sat_knob,
                        bright_knob(1.0, None),
                    ],
                )
            }
            // Flow rate (0.5 + 2b)·(1 + aud·level).
            LayerKind::Warp => (
                "warp",
                vec![
                    knob("density", pa).live(Walk::By(r_ab)),
                    knob("speed", (speed * (0.5 + 2.0 * pb)).max(0.0))
                        .live(Walk::Rate)
                        .couple(Couple::Mul { lo: 1.0, hi: 1.0 + aud, band: Band::Level }),
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, None),
                ],
            ),
            // Depth (0.08 + 0.3b)·(1 + aud·level) = the node's 0.08 + 0.3·depth.
            LayerKind::Waveform => (
                "waveform",
                vec![
                    knob("source", l.audio_source.min(3) as f32),
                    knob("ring", pa).live(Walk::By(r_ab)),
                    knob("depth", pb)
                        .live(Walk::By(r_ab))
                        .couple(Couple::Add { lo: 0.0, hi: (0.08 + 0.3 * pb) * aud / 0.3, band: Band::Level }),
                    knob("thickness", pc).live(Walk::By(r_ab)),
                    knob("drift", speed).live(Walk::Rate),
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, None),
                ],
            ),
            LayerKind::Spectrum => {
                walked_dir(pb, name, &mut self.notes);
                (
                    "spectrum",
                    vec![
                        knob("source", l.audio_source.min(3) as f32),
                        knob("length", pa).live(Walk::By(r_ab)),
                        knob("from", if pb >= 0.5 { 1.0 } else { 0.0 }),
                        knob("drift", speed).live(Walk::Rate),
                        hue_knob,
                        hue_range_knob,
                        sat_knob,
                        bright_knob(1.0, None),
                    ],
                )
            }
            LayerKind::Video => return Some(self.video(k, l, name, speed, a)),
            LayerKind::EntheosWeave => (
                "entheos_weave",
                vec![
                    knob("outline", pa).live(Walk::By(r_ab)),
                    knob("reach", pb).live(Walk::By(r_ab)),
                    knob("glow", pc).live(Walk::By(r_ab)),
                    knob("rotate", pd - 0.5),
                    speed_knob,
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, mul(1.0, 1.0 + 0.1 * aud, Band::Level)),
                ],
            ),
            LayerKind::BrcMap => (
                "brc_map",
                vec![
                    knob("street", pa).live(Walk::By(r_ab)),
                    knob("blocks", pb).live(Walk::By(r_ab)),
                    knob("avenues", pc).live(Walk::By(r_ab)),
                    knob("rotate", pd - 0.5),
                    speed_knob,
                    bright_knob(1.0, None),
                ],
            ),
            LayerKind::BrcPlan => (
                "brc_plan",
                vec![
                    knob("street", pa).live(Walk::By(r_ab)),
                    knob("blocks", pb).live(Walk::By(r_ab)),
                    knob("quarters", pc).live(Walk::By(r_ab)),
                    knob("rotate", pd - 0.5),
                    speed_knob,
                    bright_knob(1.0, None),
                ],
            ),
            LayerKind::GoldenRose => (
                "golden_rose",
                vec![
                    knob("petals", 3.0 + 2.0 * (pa.min(0.9999) * 4.0).floor()).live(Walk::By(r_ab * 8.0)),
                    knob("width", pb).live(Walk::By(r_ab)),
                    knob("seeds", 24.0 + (pc * 40.0).floor()).live(Walk::By(r_ab * 40.0)),
                    knob("glow", finite(l.param_d, 0.5).clamp(0.0, 1.0)),
                    speed_knob,
                    hue_knob,
                    hue_range_knob,
                    sat_knob,
                    bright_knob(1.0, mul(1.0, 1.0 + 0.08 * aud, Band::Level)),
                ],
            ),
        };
        let id = self.generator(k, kind, name);
        Some(self.knobs(&id, name, l.audio_source, a, knobs))
    }

    fn generator(&mut self, k: usize, kind: &str, name: &str) -> String {
        let id = self.add_node(format!("layer{}", k + 1), kind, 2);
        self.node_mut(&id).name = name.into();
        id
    }

    /// Set, couple, expose and drift a generator's knobs; returns `id`.
    fn knobs(&mut self, id: &str, name: &str, source: u32, walk: f32, knobs: Vec<Knob>) -> String {
        let kind = self.node_mut(id).kind.clone();
        let def = crate::registry::lookup(&kind).expect("a registered generator");
        for kn in knobs {
            let Some(p) = def.params.iter().find(|p| p.name == kn.param) else {
                debug_assert!(false, "{kind} has no param {}", kn.param);
                continue;
            };
            let range = (p.max - p.min).max(f32::EPSILON);
            let label = format!("{name} {}", p.label.to_lowercase());
            let drift = match kn.walk {
                Walk::No => 0.0,
                Walk::Rate => walk,
                Walk::By(r) => r.abs() / (DRIFT_SPAN * range),
            };
            // A coupling that cannot move the param by a code value is noise.
            let coupled = kn.couple.filter(|c| {
                let (lo, hi, scaled_by_knob) = match *c {
                    Couple::Mul { lo, hi, .. } => (lo, hi, true),
                    Couple::Add { lo, hi, .. } => (lo, hi, false),
                };
                let swing = (hi - lo).abs() * if scaled_by_knob { kn.value.abs() } else { 1.0 };
                swing > 0.002 * range
            });
            match coupled {
                None => {
                    let value = match kn.couple {
                        // Uncoupled, a coupling's band-0 term still applies.
                        Some(Couple::Mul { lo, .. }) => kn.value * lo,
                        Some(Couple::Add { lo, .. }) => kn.value + lo,
                        None => kn.value,
                    };
                    let value = self.in_range(&label, value, p.min, p.max, p.rounded);
                    self.set(id, kn.param, value);
                    if kn.expose {
                        self.expose(id, kn.param, label, drift.min(1.0));
                    }
                }
                Some(c) => {
                    // Audio band → Map range (lo..hi) → Math (× or + the
                    // knob) → the param. The knob is the Math's B.
                    let (op, lo, hi, band) = match c {
                        Couple::Mul { lo, hi, band } => (2.0, lo, hi, band),
                        Couple::Add { lo, hi, band } => (0.0, lo, hi, band),
                    };
                    let src = self.audio(source);
                    let m = self.add_node(format!("{id}_{}_audio", kn.param), "map_range", 1);
                    self.set(&m, "out_min", lo);
                    self.set(&m, "out_max", hi);
                    self.wire(&src, band.port(), &m, "in");
                    let x = self.add_node(format!("{id}_{}", kn.param), "scalar_math", 1);
                    self.set(&x, "op", op);
                    let value = self.in_range(&label, kn.value, -8.0, 8.0, false);
                    self.set(&x, "b", value);
                    self.wire(&m, "out", &x, "a");
                    self.wire(&x, "out", id, kn.param);
                    if kn.expose {
                        // B's range is -8..8; drift there moves it the same
                        // distance the knob's own drift would have.
                        let drift = match kn.walk {
                            Walk::No => 0.0,
                            Walk::Rate => 0.45 * walk * kn.value.abs() / (DRIFT_SPAN * 16.0),
                            Walk::By(r) => r.abs() / (DRIFT_SPAN * 16.0),
                        };
                        self.expose(&x, "b", label, drift.min(1.0));
                    }
                }
            }
        }
        id.to_string()
    }

    /// `value` held to the knob's range (rounded where the knob is), with a
    /// note when that changes it visibly.
    fn in_range(&mut self, label: &str, value: f32, min: f32, max: f32, rounded: bool) -> f32 {
        let held = if rounded { value.round() } else { value }.clamp(min, max);
        if (held - value).abs() > 0.01 * (max - min) {
            self.notes.push(format!("{label}: {value} is outside the knob's {min}..{max}, so it is {held}"));
        }
        held
    }

    /// The Video layer: Video in → Texture sample (zoom, rotation, mirrors,
    /// saturation, brightness) → Color adjust (contrast); the rotation turns
    /// with Speed through a Time node.
    fn video(&mut self, k: usize, l: &LayerCfg, name: &str, speed: f32, a: f32) -> String {
        let pa = finite(l.param_a, 0.5).clamp(0.0, 1.0);
        let pb = finite(l.param_b, 0.5).clamp(0.0, 1.0);
        let pc = finite(l.param_c, 0.5).clamp(0.0, 1.0);
        let pd = finite(l.param_d, 0.5);
        let src = self.add_node(format!("layer{}_video", k + 1), "video_in", 1);
        let sample = self.generator(k, "texture_sample", name);
        self.wire(&src, "tex", &sample, "tex");
        let zoom = (0.5 + pa) * finite(l.scale, 1.0).max(0.05);
        self.set(&sample, "zoom", zoom);
        self.set(&sample, "kaleido", (pb * 10.0 + 0.5).floor());
        self.set(&sample, "saturation", finite(l.saturation, 1.0).clamp(0.0, 2.0));
        self.set(&sample, "brightness", finite(l.brightness, 1.0));
        self.expose(&sample, "brightness", format!("{name} brightness"), (0.25 * a * l.brightness / (DRIFT_SPAN * 2.0)).min(1.0));
        let rotate = pd - 0.5;
        if speed != 0.0 {
            // rotation = (d − ½)·τ + phase·0.08 rad: a Time at 0.08/τ turns
            // per second of phase, offset by the fixed turn.
            let clock = self.add_node(format!("layer{}_spin", k + 1), "time", 1);
            self.set(&clock, "rate", speed * 0.08 / std::f32::consts::TAU);
            let offset = self.add_node(format!("layer{}_turn", k + 1), "scalar_math", 1);
            self.set(&offset, "op", 0.0);
            self.set(&offset, "b", rotate);
            self.wire(&clock, "out", &offset, "a");
            self.wire(&offset, "out", &sample, "rotate");
        } else {
            self.set(&sample, "rotate", rotate);
        }
        let grade = self.add_node(format!("layer{}_contrast", k + 1), "color_adjust", 2);
        self.set(&grade, "contrast", 0.5 + 2.0 * pc);
        self.wire(&sample, "out", &grade, "in");
        if l.hue_range < 0.999 {
            self.notes.push(format!("{name}: the Video layer's tint toward its hue is left out"));
        }
        if l.audio_amount > 0.0 {
            self.notes.push(format!("{name}: the Video layer's audio pump is left out"));
        }
        grade
    }
}

/// The layer's name, or its kind and place when it has none.
fn layer_name(l: &LayerCfg, k: usize) -> String {
    let name = l.name.trim();
    if name.is_empty() {
        format!("Layer {}", k + 1)
    } else {
        name.to_string()
    }
}

/// Blend's mode index for a stack blend mode (the same order as the GPU's).
fn blend_index(mode: BlendMode) -> u32 {
    mode.gpu_id()
}

fn finite(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{AudioUniform, MAX_AUDIO_SOURCES};
    use crate::eval::{DjLinkInputs, EvalInputs, Runtime};

    fn layer(kind: LayerKind) -> LayerCfg {
        LayerCfg { kind, name: format!("{kind:?}"), ..LayerCfg::default() }
    }

    fn walked(layers: Vec<LayerCfg>) -> Stack {
        Stack { name: "Test".into(), layers, walk_enabled: true, ..Stack::default() }
    }

    fn exposed<'d>(doc: &'d PatchDoc, label: &str) -> &'d ExposedParam {
        doc.exposed.iter().find(|x| x.label == label).unwrap_or_else(|| {
            panic!("no knob {label:?} in {:?}", doc.exposed.iter().map(|x| &x.label).collect::<Vec<_>>())
        })
    }

    fn node<'d>(doc: &'d PatchDoc, id: &str) -> &'d NodeInst {
        doc.nodes.iter().find(|n| n.id == id).unwrap_or_else(|| panic!("no node {id}"))
    }

    /// One frame with `audio` on every source; the value of `id`'s `port`.
    fn eval_value(doc: &PatchDoc, audio: AudioUniform, id: &str, port: &str) -> f32 {
        let mut rt = Runtime::new(crate::codegen::compile(doc).expect("compiles"));
        let sources = [audio; MAX_AUDIO_SOURCES];
        let inp = EvalInputs {
            dt: 1.0 / 60.0,
            master_speed: 1.0,
            master_brightness: 1.0,
            master_hue: 0.0,
            master_hue_amount: 0.0,
            audio: &sources,
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            shake: 0.0,
            effect_seq: 0,
            dj_link: DjLinkInputs::default(),
            touch: &crate::touch::NO_TOUCH,
            drift: Default::default(),
        };
        rt.eval(&inp);
        let i = rt.doc().nodes.iter().position(|n| n.id == id).expect("node");
        rt.scalar_value(i, port)
    }

    /// Every layer kind converts into a patch that validates and compiles
    /// into a shader naga accepts, with audio, the walk and the layer walk on.
    #[test]
    fn every_layer_kind_converts_validates_and_compiles() {
        let layers: Vec<LayerCfg> =
            LayerKind::ALL.iter().map(|&kind| LayerCfg { audio_amount: 0.6, ..layer(kind) }).collect();
        let stack = Stack { walk_layers: true, walk_min_layers: 2, ..walked(layers) };
        let Converted { doc, notes } = to_patch(&stack);
        crate::validate::validate(&doc).unwrap_or_else(|e| panic!("{e:?}"));
        let prog = crate::codegen::compile(&doc).expect("compiles");
        let module = naga::front::wgsl::parse_str(&prog.wgsl).unwrap_or_else(|e| panic!("parse: {e}"));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default())
            .validate(&module)
            .expect("validates");
        // 24 layers: three Blends of eight, each over the last.
        assert_eq!(node(&doc, "mix").layers, 8);
        assert!(doc.edges.iter().any(|e| e.from.node == "mix2" && e.to.node == "mix3" && e.to.port == "base"));
        // Every exposed knob drifts within 0..1.
        assert!(doc.exposed.iter().all(|x| (0.0..=1.0).contains(&x.drift)), "{:?}", doc.exposed);
        assert!(notes.iter().any(|n| n.contains("first 8 layers")), "{notes:?}");
    }

    /// A stack's composite order, modes and opacities land on one Blend,
    /// whose base stays unwired: the stack starts from black.
    #[test]
    fn layers_composite_in_order_on_one_blend() {
        let a = LayerCfg { blend: BlendMode::AlphaOver, ..layer(LayerKind::NoiseColor) };
        let b = LayerCfg { blend: BlendMode::Screen, opacity: 0.7, ..layer(LayerKind::Sparkle) };
        let doc = to_patch(&walked(vec![a, b])).doc;
        let mix = node(&doc, "mix");
        assert_eq!(mix.layers, 2);
        assert_eq!(mix.params["mode"], 3.0);
        assert_eq!(mix.params["mode2"], 2.0);
        assert_eq!(mix.params["opacity2"], 0.7);
        assert!(!doc.edges.iter().any(|e| e.to.node == "mix" && e.to.port == "base"));
        let into = |port: &str| doc.edges.iter().find(|e| e.to.node == "mix" && e.to.port == port).unwrap();
        assert_eq!(into("over").from.node, "layer1");
        assert_eq!(into("over2").from.node, "layer2");
        assert_eq!(exposed(&doc, "Sparkle opacity").param, "opacity2");
    }

    /// Kind params land in the node's own units.
    #[test]
    fn kind_params_are_rescaled_to_the_nodes_units() {
        let s = LayerCfg { param_a: 0.5, param_b: 0.75, scale: 2.0, ..layer(LayerKind::Spiral) };
        let w = LayerCfg { param_a: 0.4, param_b: 0.5, ..layer(LayerKind::RadialWaves) };
        let r = LayerCfg { param_a: 0.6, param_c: 1.0, ..layer(LayerKind::GoldenRose) };
        let doc = to_patch(&walked(vec![s, w, r])).doc;
        let p = |id: &str, k: &str| node(&doc, id).params[k];
        assert_eq!(p("layer1", "arms"), 6.0);
        assert_eq!(p("layer1", "twist"), 4.0, "(8b − 4) × scale, held to 4");
        assert_eq!(p("layer2", "waves"), 4.0);
        assert!((p("layer2", "scale") - 1.0).abs() < 1e-6, "(2 + 10a)/6");
        assert_eq!(p("layer3", "petals"), 7.0);
        assert_eq!(p("layer3", "seeds"), 64.0);
    }

    /// Radial waves' brightness follows the bass exactly as the layer's
    /// `mix(1, 0.4 + 1.4·bass, aud)` did, through Audio → Map range → Math.
    #[test]
    fn audio_couplings_reproduce_the_layer_exactly() {
        let w = LayerCfg { brightness: 0.8, audio_amount: 0.5, walk_amount: 0.25, ..layer(LayerKind::RadialWaves) };
        let doc = to_patch(&walked(vec![w])).doc;
        for bass in [0.0, 0.3, 1.0] {
            let audio = AudioUniform { bass, ..AudioUniform::default() };
            let got = eval_value(&doc, audio, "layer1_brightness", "out");
            let want = 0.8 * (1.0 + 0.5 * (0.4 + 1.4 * bass - 1.0));
            assert!((got - want).abs() < 1e-5, "bass {bass}: {got} vs {want}");
        }
        // The knob is the brightness itself, and it drifts.
        let knob = exposed(&doc, "RadialWaves brightness");
        assert_eq!((knob.node.as_str(), knob.param.as_str()), ("layer1_brightness", "b"));
        assert!(knob.drift > 0.0);
    }

    /// A coupling too small to change a pixel is left out; with no audio at
    /// all, no Audio node is made.
    #[test]
    fn negligible_couplings_leave_no_wiring() {
        let quiet = LayerCfg { audio_amount: 0.0, ..layer(LayerKind::Solid) };
        let doc = to_patch(&walked(vec![quiet])).doc;
        assert!(doc.nodes.iter().all(|n| n.kind != "audio" && n.kind != "map_range"));
        assert_eq!(node(&doc, "layer1").params["brightness"], 1.0);
    }

    /// Walked params drift by the layer's radius in the node's units, the
    /// stack's walk depth scales them, and its walk speed is the patch's.
    #[test]
    fn the_walk_becomes_drift_and_walk_speed() {
        let l = LayerCfg { walk_amount: 0.25, audio_amount: 0.0, ..layer(LayerKind::Plasma) };
        let stack = Stack { walk_depth: 0.5, walk_speed: 0.2, ..walked(vec![l]) };
        let doc = to_patch(&stack).doc;
        assert_eq!(doc.walk_speed, 0.2);
        let a = 0.25 * 0.5;
        // Hue: ±0.12 × amount on a 0..1 knob.
        assert!((exposed(&doc, "Plasma hue").drift - 0.12 * a / 0.15).abs() < 1e-6);
        // Speed is a rate: its drift is the amount itself.
        assert!((exposed(&doc, "Plasma speed").drift - a).abs() < 1e-6);
        // Walk off: knobs exposed, nothing drifts, the patch walks at 1.
        let off = to_patch(&Stack { walk_enabled: false, ..stack }).doc;
        assert!(off.exposed.iter().all(|x| x.drift == 0.0));
        assert_eq!(off.walk_speed, 1.0);
    }

    /// The stack's master speed folds into every speed.
    #[test]
    fn master_speed_folds_into_speeds() {
        let l = LayerCfg { speed: 0.5, ..layer(LayerKind::Plasma) };
        let doc = to_patch(&Stack { master_speed: 0.4, ..walked(vec![l]) }).doc;
        assert!((node(&doc, "layer1").params["speed"] - 0.2).abs() < 1e-6);
    }

    /// "Walk layers" becomes an Autopilot gating each layer's opacity.
    #[test]
    fn the_layer_walk_becomes_an_autopilot() {
        let layers = vec![layer(LayerKind::Plasma), layer(LayerKind::Sparkle), layer(LayerKind::Fire)];
        let doc = to_patch(&Stack { walk_layers: true, walk_min_layers: 2, ..walked(layers) }).doc;
        let pilot = node(&doc, "autopilot");
        assert_eq!(pilot.params["count"], 3.0);
        assert_eq!(pilot.params["min_on"], 2.0);
        for (k, port) in ["opacity", "opacity2", "opacity3"].iter().enumerate() {
            let gate = doc.edges.iter().find(|e| e.to.node == "mix" && e.to.port == *port).unwrap();
            assert!(doc.edges.iter().any(|e| e.from.node == "autopilot"
                && e.from.port == format!("out{}", k + 1)
                && e.to.node == gate.from.node));
        }
    }

    /// What a patch cannot do is reported, not silently dropped.
    #[test]
    fn what_does_not_carry_over_is_noted() {
        let off = LayerCfg { enabled: false, ..layer(LayerKind::Plasma) };
        let tilted = LayerCfg { tilt_amount: 0.5, ..layer(LayerKind::GradientRadial) };
        let Converted { doc, notes } = to_patch(&walked(vec![off, tilted]));
        let generators = doc.nodes.iter().filter(|n| n.id.strip_prefix("layer").is_some_and(|k| k.parse::<u32>().is_ok()));
        assert_eq!(generators.map(|n| n.id.as_str()).collect::<Vec<_>>(), ["layer2"]);
        assert!(notes.iter().any(|n| n.contains("Plasma") && n.contains("switched off")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("tilt")), "{notes:?}");
    }

    /// A saved stack's JSON reads as a Stack as it is.
    #[test]
    fn a_saved_stack_deserializes() {
        let s: Stack = serde_json::from_value(serde_json::json!({
            "id": "x", "name": "Saved", "master_brightness": 1.0, "master_speed": 0.5,
            "walk_enabled": true, "walk_speed": 0.3, "walk_depth": 0.4,
            "dj_link_effects": {},
            "layers": [{ "kind": "spiral", "name": "S", "blend": "screen" }]
        }))
        .unwrap();
        assert_eq!((s.master_speed, s.walk_speed, s.layers.len()), (0.5, 0.3, 1));
        assert_eq!(s.layers[0].blend, BlendMode::Screen);
    }
}
