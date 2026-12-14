//! Built-in starter patches, embedded in the binary and served read-only via
//! `GET /patch/presets`. The editor instantiates a COPY (blank id) into the
//! user's patch store — presets themselves are immutable templates, so they
//! update with the app and never fight user edits.

use super::PatchDoc;
use std::sync::OnceLock;

const SOURCES: &[&str] = &[
    include_str!("presets/beat-pulse.json"),
    include_str!("presets/lava-breathing.json"),
    include_str!("presets/rainbow-sparkle.json"),
    include_str!("presets/event-horizon.json"),
    include_str!("presets/ember-canvas.json"),
    include_str!("presets/root-current.json"),
    include_str!("presets/deep-space-pulse.json"),
    include_str!("presets/dj-crunch-sparkles.json"),
    include_str!("presets/dj-cue-strike.json"),
    include_str!("presets/dj-loop-tunnel.json"),
    include_str!("presets/dj-link-spiral-performance.json"),
    include_str!("presets/dj-stereo-master-flow.json"),
    include_str!("presets/scope.json"),
    include_str!("presets/finger-paint.json"),
    include_str!("presets/video-kaleido.json"),
    include_str!("presets/touch-ripples.json"),
    include_str!("presets/step-and-sample.json"),
    include_str!("presets/code-ripple-warp.json"),
    include_str!("presets/noise-garden.json"),
];

/// The scene studies: layer stacks, shared with the UI (`src/scenes.ts`),
/// each converted into a preset by [`crate::stack::to_patch`].
const SCENES: &str = include_str!("scenes.json");

/// One scene study as `scenes.json` holds it (the UI's `ScenePreset`).
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    pub id: String,
    pub name: String,
    pub description: String,
    pub master_speed: f32,
    pub walk_speed: f32,
    pub walk_depth: f32,
    pub layers: Vec<crate::layers::LayerCfg>,
}

impl Scene {
    /// The stack a scene loads: its layers with the walk on, as the UI's
    /// `stackFromScene` sets it up.
    pub fn stack(&self) -> crate::stack::Stack {
        crate::stack::Stack {
            name: self.name.clone(),
            layers: self.layers.clone(),
            master_speed: self.master_speed,
            walk_enabled: true,
            walk_layers: false,
            walk_min_layers: 1,
            walk_speed: self.walk_speed,
            walk_depth: self.walk_depth,
        }
    }

    /// The scene as a preset patch.
    pub fn preset(&self) -> crate::stack::Converted {
        let mut converted = crate::stack::to_patch(&self.stack());
        converted.doc.id = format!("builtin-scene-{}", self.id);
        converted.doc.description = self.description.clone();
        converted
    }
}

/// The scene studies, in the UI's order.
pub fn scenes() -> &'static [Scene] {
    static CACHE: OnceLock<Vec<Scene>> = OnceLock::new();
    CACHE.get_or_init(|| serde_json::from_str(SCENES).expect("scenes.json parses"))
}

/// The built-in presets: the authored ones, then the scene studies.
pub fn presets() -> &'static [PatchDoc] {
    static CACHE: OnceLock<Vec<PatchDoc>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let authored = SOURCES.iter().map(|s| {
            let mut doc: PatchDoc = serde_json::from_str(s).expect("built-in preset parses");
            // The files are kept current (see the test below); this only
            // guards against one that slipped through.
            crate::migrate::migrate(&mut doc);
            doc
        });
        authored.chain(scenes().iter().map(|s| s.preset().doc)).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The preset files themselves are at the current format, so what the
    /// editor shows is what is on disk. `EMPYREAN_UPDATE_PRESETS=1 cargo test
    /// presets` rewrites stale ones through the migration.
    #[test]
    fn preset_files_are_at_the_current_format() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/presets");
        let update = std::env::var_os("EMPYREAN_UPDATE_PRESETS").is_some();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let mut doc: PatchDoc = serde_json::from_str(&text).unwrap();
            if crate::migrate::migrate(&mut doc) {
                assert!(update, "{} is format < {}; rerun with EMPYREAN_UPDATE_PRESETS=1", path.display(), crate::PATCH_FORMAT);
                std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap() + "
").unwrap();
            }
        }
    }
    use crate::abi::AudioUniform;
    use crate::abi::MAX_AUDIO_SOURCES;
    use crate::codegen;
    use crate::eval::{DjLinkInputs, EvalInputs, Runtime};

    /// Every shipped preset must parse, compile, and be activatable — a preset
    /// that errors in a fresh install would be the worst first impression.
    #[test]
    fn all_presets_compile_and_render() {
        let all = presets();
        assert_eq!(all.len(), SOURCES.len() + scenes().len());
        for doc in all {
            assert!(!doc.name.is_empty());
            assert!(doc.id.starts_with("builtin-"), "{} id", doc.name);
            assert!(
                !doc.description.is_empty(),
                "{} needs a description",
                doc.name
            );
            assert!(
                !doc.exposed.is_empty(),
                "{} should expose play knobs",
                doc.name
            );
            // Compiling alone is not enough: it leaves out a node it does not
            // know, so a preset naming a kind that does not exist still runs,
            // with that part of the picture missing.
            if let Err(errors) = crate::validate::validate(doc) {
                let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                panic!("preset \"{}\" does not validate: {errors:?}", doc.name);
            }
            let program = codegen::compile(doc)
                .unwrap_or_else(|e| panic!("preset \"{}\" fails to compile: {e}", doc.name));
            let module = naga::front::wgsl::parse_str(&program.wgsl)
                .unwrap_or_else(|e| panic!("preset \"{}\" emits invalid WGSL: {e}", doc.name));
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("preset \"{}\" fails WGSL validation: {e}", doc.name));
        }
    }

    /// Every scene study converts, with only the notes a patch cannot help
    /// (none about a value it had to change), and keeps its id unique.
    #[test]
    fn scene_studies_convert_to_presets() {
        let mut ids = std::collections::HashSet::new();
        for scene in scenes() {
            let converted = scene.preset();
            for note in &converted.notes {
                println!("{}: {note}", scene.name);
            }
            assert!(
                !converted.notes.iter().any(|n| n.contains("outside the knob")),
                "{}: {:?}",
                scene.name,
                converted.notes
            );
            assert!(ids.insert(converted.doc.id.clone()), "duplicate id {}", converted.doc.id);
        }
        assert!(scenes().len() >= 19);
    }

    /// Every file in presets/ is a built-in. One left out of `SOURCES` is
    /// never shipped and nothing else notices: dj-stereo-master-flow.json sat
    /// there unlisted, and broken, for two months.
    #[test]
    fn every_preset_file_is_listed() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/presets");
        let mut files = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(SOURCES.contains(&text.as_str()), "{} is not in SOURCES", path.display());
            files += 1;
        }
        assert_eq!(files, SOURCES.len());
    }

    #[test]
    fn preset_ids_are_unique() {
        let all = presets();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a.id, b.id);
            }
        }
    }

    #[test]
    fn link_performance_preserves_the_loop_tunnel_design() {
        let all = presets();
        let loop_tunnel = all
            .iter()
            .find(|doc| doc.id == "builtin-dj-loop-tunnel")
            .expect("DJ Loop Tunnel preset");
        let performance = all
            .iter()
            .find(|doc| doc.id == "builtin-dj-link-spiral-performance")
            .expect("DJ LINK Spiral Performance preset");

        for node_id in ["wrap_env", "tunnel", "ring", "handoff"] {
            let original = loop_tunnel
                .nodes
                .iter()
                .find(|node| node.id == node_id)
                .expect("original design node");
            let preserved = performance
                .nodes
                .iter()
                .find(|node| node.id == node_id)
                .expect("preserved design node");
            assert_eq!(preserved.kind, original.kind, "{node_id} node kind");
            assert_eq!(preserved.params, original.params, "{node_id} parameters");
        }
    }

    #[test]
    fn link_performance_tracks_link_energy_immediately_and_bpm_proportionally() {
        let doc = presets()
            .iter()
            .find(|doc| doc.id == "builtin-dj-link-spiral-performance")
            .expect("DJ LINK Spiral Performance preset")
            .clone();
        let program = codegen::compile(&doc).expect("performance preset compiles");
        let master_slot = program
            .slots
            .iter()
            .find(|slot| {
                doc.nodes[slot.node].id == "out" && slot.param.as_deref() == Some("master")
            })
            .expect("wired output master")
            .slot;
        let speed_slot = program
            .slots
            .iter()
            .find(|slot| {
                doc.nodes[slot.node].id == "tunnel" && slot.param.as_deref() == Some("speed")
            })
            .expect("wired tunnel speed")
            .slot;
        let mut runtime = Runtime::new(program);
        let mut silent_audio = [AudioUniform::default(); MAX_AUDIO_SOURCES];
        silent_audio[0].bpm = 60.0;
        let mut quiet_audio = silent_audio;
        quiet_audio[0].level = 0.2;
        quiet_audio[0].bpm = 60.0;
        let mut loud_audio = quiet_audio;
        loud_audio[0].level = 0.9;
        loud_audio[0].bpm = 120.0;
        let mut inputs = EvalInputs {
            dt: 0.1,
            master_speed: 1.0,
            master_brightness: 1.0,
            master_hue: 0.0,
            master_hue_amount: 0.0,
            audio: &silent_audio,
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            shake: 0.0,
            effect_seq: 0,
            dj_link: DjLinkInputs { active: 1.0, ..Default::default() },
            touch: &crate::touch::NO_TOUCH,
            drift: Default::default(),
        };
        let connected_silent = runtime.eval(&inputs).to_vec();
        assert!(
            (connected_silent[master_slot] - 0.53).abs() < 1e-4,
            "LINK alone must keep the performance clearly visible"
        );

        inputs.audio = &quiet_audio;
        inputs.dj_link.energy = 0.2;
        let first = runtime.eval(&inputs).to_vec();
        assert!((first[master_slot] - 0.624).abs() < 1e-4);
        let slow_phase_step = first[speed_slot] - connected_silent[speed_slot];

        inputs.audio = &loud_audio;
        inputs.dj_link.energy = 0.9;
        let second = runtime.eval(&inputs).to_vec();
        assert!((second[master_slot] - 0.953).abs() < 1e-4);
        let fast_phase_step = second[speed_slot] - first[speed_slot];
        assert!(
            (fast_phase_step / slow_phase_step - 2.0).abs() < 1e-3,
            "60 BPM step {slow_phase_step}, 120 BPM step {fast_phase_step}"
        );
    }
}
