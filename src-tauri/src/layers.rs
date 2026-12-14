//! Layer and effect definitions: the serde-facing config types edited by the UI,
//! and their packed `#[repr(C)]` GPU counterparts uploaded every frame.

// The layer, effect and dab types are shared with the patch runtime (and its
// browser build), so they live in `empyrean-patch`; the tests below check
// them against this crate's own shader, `engine/shaders/gate.wgsl`.
pub use empyrean_patch::abi::{GpuDab, GpuEffect, MAX_AUDIO_SOURCES, MAX_DABS, MAX_EFFECTS};
pub use empyrean_patch::effects::{DabPoint, EffectCfg, EffectKind, PenKind};
pub use empyrean_patch::layers::{
    BlendMode, DiscreteParam, GpuLayer, LayerCfg, LayerKind, MAX_LAYERS,
};

#[cfg(test)]
mod patch_transient_abi_tests {
    use super::*;

    // Stable ids, shape membership and serde names are tested with the types
    // in `empyrean-patch`; what needs this crate is the gate.wgsl side.

    /// A kind with no shader arm is a silent no-op on the rig — the switch just
    /// falls through to `default`. Catch it here instead of at the show.
    #[test]
    fn every_effect_kind_has_a_shader_case() {
        for (name, src) in [
            ("gate", include_str!("engine/shaders/gate.wgsl")),
            ("patch", crate::patch::codegen::PATCH_LIB_WGSL),
        ] {
            let after = src
                .split_once("fn effect_color(")
                .unwrap_or_else(|| panic!("effect_color missing from {name} shader"))
                .1;
            let body = after.split_once("\nfn ").map_or(after, |(head, _)| head);
            for kind in EffectKind::ALL {
                let arm = format!("case {}u:", kind.gpu_id());
                assert!(
                    body.contains(&arm),
                    "{kind:?} has no `{arm}` arm in {name} effect_color"
                );
            }
        }
    }


}

#[cfg(test)]
mod tests {
    use super::{BlendMode, GpuDab, GpuEffect, LayerCfg, LayerKind};

    /// Opacity 0 is invisible under every blend; brightness 0 only where
    /// black is the identity, and only for kinds that scale by brightness.
    #[test]
    fn invisible_layers_are_only_true_no_ops() {
        let base = LayerCfg::default();
        assert!(!base.is_invisible());
        for blend in [
            BlendMode::Add,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::AlphaOver,
            BlendMode::Max,
        ] {
            let clear = LayerCfg { opacity: 0.0, blend, ..base.clone() };
            assert!(clear.is_invisible(), "opacity 0 under {blend:?}");
            let black = LayerCfg { brightness: 0.0, blend, ..base.clone() };
            let identity = matches!(blend, BlendMode::Add | BlendMode::Screen | BlendMode::Max);
            assert_eq!(black.is_invisible(), identity, "brightness 0 under {blend:?}");
        }
        for kind in [LayerKind::Video, LayerKind::BrcMap, LayerKind::BrcPlan] {
            let black = LayerCfg { brightness: 0.0, kind, ..base.clone() };
            assert!(!black.is_invisible(), "{kind:?} draws unscaled ink");
        }
    }

    /// `GpuEffect` and `GpuDab` are bytemuck'd straight into storage buffers
    /// read by TWO shaders — `gate.wgsl` and `patch_lib.wgsl`, which carry
    /// independent copies of the struct. A field added to one and not the other
    /// silently misreads every subsequent field rather than failing to compile,
    /// so the size is pinned here and both copies must move together.
    /// 56 = 14 f32: the 12 originals plus `edge` and `fill`.
    #[test]
    fn patch_transient_abi_keeps_full_color_records() {
        assert_eq!(std::mem::size_of::<GpuEffect>(), 60);
        assert_eq!(std::mem::size_of::<GpuDab>(), 48);

        // Both shader copies declare the two shape controls, in the same order.
        for shader in [
            include_str!("engine/shaders/gate.wgsl"),
            crate::patch::codegen::PATCH_LIB_WGSL,
        ] {
            let effect = shader
                .split_once("struct Effect {")
                .expect("Effect struct")
                .1
                .split_once('}')
                .expect("Effect struct end")
                .0;
            let rotation = effect.find("rotation:").expect("rotation");
            let grow = effect.find("grow:").expect("grow");
            let edge = effect.find("edge:").expect("edge field missing");
            let fill = effect.find("fill:").expect("fill field missing");
            assert!(rotation < grow && grow < edge && edge < fill, "field order");
        }

        let patch_shader = crate::patch::codegen::PATCH_LIB_WGSL;
        assert!(patch_shader.contains("col = hsv2rgb(E.hue, E.saturation, E.brightness);"));
        assert!(patch_shader.contains("col = hsv2rgb(D.hue, D.saturation, D.brightness);"));
    }
}

#[cfg(test)]
mod discrete_param_tests {
    use super::LayerKind;

    const WALKED: [&str; 3] = ["param_a", "param_b", "param_c"];

    /// `layer_color`'s arm for each kind, plus the helpers an arm calls with its
    /// `Layer` (Meteors draws through `meteor_event`).
    fn shader_arms() -> Vec<(LayerKind, String)> {
        let src = include_str!("engine/shaders/gate.wgsl");
        let section = |start: &str, end: &str| {
            let from = src.find(start).unwrap_or_else(|| panic!("{start} missing"));
            let to = from + src[from..].find(end).unwrap_or_else(|| panic!("{end} missing"));
            &src[from..to]
        };
        let body = section("fn layer_color(", "fn layer_opacity(");
        let meteor = section("fn meteor_event(", "fn layer_color(");
        LayerKind::ALL
            .iter()
            .map(|&kind| {
                let arm = format!("case {}u:", kind.gpu_id());
                let start = body
                    .find(&arm)
                    .unwrap_or_else(|| panic!("{kind:?} has no `{arm}` arm in layer_color"));
                let rest = &body[start + arm.len()..];
                let end = rest.find("\n        case ").unwrap_or(rest.len());
                let mut text = rest[..end].to_owned();
                if kind == LayerKind::Meteors {
                    text.push_str(meteor);
                }
                (kind, text)
            })
            .collect()
    }

    /// The walk dithers params continuously; a shader that floors or thresholds
    /// one strobes between two versions of the layer unless the walk steps that
    /// param deliberately. This is how the Cathedral Pulse beat ring flipped
    /// between expanding and contracting (Direction sat on 0.5 and was walked).
    #[test]
    fn every_quantized_walked_param_is_stepped() {
        for (kind, text) in shader_arms() {
            let listed: Vec<usize> = kind.discrete_params().iter().map(|d| d.index).collect();
            for line in text.lines() {
                for (index, name) in WALKED.iter().enumerate() {
                    let p = format!("L.{name}");
                    if !line.contains(&p) {
                        continue;
                    }
                    assert!(
                        !line.contains(&format!("{p} > ")) && !line.contains(&format!("{p} < ")),
                        "{kind:?}: compare walked params with `>=` so 0.5 lands in the \
                         same cell as the walk's floor() grid: {line}"
                    );
                    let quantized = line.contains("floor(")
                        || line.contains("u32(")
                        || line.contains(&format!("{p} >= "));
                    assert!(
                        !quantized || listed.contains(&index),
                        "{kind:?} quantizes {name} but LayerKind::discrete_params doesn't \
                         step it, so a walk strobes it: {line}"
                    );
                }
            }
        }
    }
}
