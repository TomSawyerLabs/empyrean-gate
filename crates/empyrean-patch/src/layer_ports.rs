//! WGSL bodies of the four generators ported last from the layer stack
//! (`gate.wgsl`'s `layer_color`, cases 20–23): Entheos weave, BRC map, BRC
//! plan and Golden rose. They are long, so they live here as text with
//! `$param` placeholders rather than inline in `codegen`; `codegen` swaps each
//! placeholder for the node's param slot. `$speed` is the integrated phase, as
//! every rate param is.
//!
//! Ported as written, with the layer's audio couplings left out: a patch wires
//! audio into Brightness instead (the stack converter does).

/// The kinds this module holds a body for.
pub const KINDS: [&str; 4] = ["entheos_weave", "brc_map", "brc_plan", "golden_rose"];

/// The body of `kind` with `$param` placeholders, or `None` for any other kind.
pub fn body(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "entheos_weave" => ENTHEOS_WEAVE,
        "brc_map" => BRC_MAP,
        "brc_plan" => BRC_PLAN,
        "golden_rose" => GOLDEN_ROSE,
        _ => return None,
    })
}

/// Six coloured orbs, an enclosing ring and a six-point central sigil from the
/// camp mark. The silhouette stays still; only light moves through it.
const ENTHEOS_WEAVE: &str = r#"    let u = 1.0 - c.r01; // inner edge -> outer edge
    let rotation = $rotate * TAU;
    let a = c.theta + rotation;
    let sector_width = TAU / 6.0;
    let sector = floor(fract(a / TAU + 1.0 + 1.0 / 12.0) * 6.0);
    let local_angle = abs(((a + sector_width * 0.5 + TAU) % sector_width) - sector_width * 0.5);
    let sector_hue = $hue + (sector / 6.0) * $hue_range;
    let color = hsv2rgb(sector_hue, $saturation, 1.0);
    let line_width = 0.009 + $outline * 0.018;
    let slow_breath = 0.92 + 0.08 * sin($speed * 0.12 + sector * 0.72);
    let ring_d = abs(u - 0.955);
    let outer_ring = exp(-(ring_d * ring_d) / (line_width * line_width));
    // Six circular jewels: a polar ellipse around each 60-degree axis.
    let orb_radius = u - 0.79;
    let orb_metric = (local_angle * local_angle) / 0.09 + (orb_radius * orb_radius) / 0.0052;
    let orb_fill = exp(-orb_metric * 2.1);
    let orb_shell = exp(-pow((sqrt(orb_metric) - 0.88) / 0.16, 2.0));
    let orb_halo = exp(-orb_metric * 0.72) * $glow * 0.2;
    // Six separated blades; the angular gap stays black between blades on
    // the sparse physical spokes.
    let blade_inner = 0.08;
    let blade_tip = 0.62 + $reach * 0.16;
    let blade_t = clamp((u - blade_inner) / (blade_tip - blade_inner), 0.0, 1.0);
    let blade_half_width = mix(0.40, 0.045, blade_t);
    let blade_body = step(local_angle, blade_half_width) * step(blade_inner, u) * step(u, blade_tip);
    let angular_edge_d = abs(local_angle - blade_half_width);
    let blade_side_edge = exp(-pow(angular_edge_d / (0.018 + line_width * 0.62), 2.0))
        * step(blade_inner, u) * step(u, blade_tip);
    let blade_tip_edge = exp(-pow((u - blade_tip) / line_width, 2.0))
        * step(local_angle, blade_half_width + 0.055);
    let star_edge = max(blade_side_edge, blade_tip_edge);
    let flowing_fill = (0.48 + 0.16 * sin(u * 19.0 - $speed * 0.10 + sector)) * blade_body;
    let white = vec3f(1.0, 0.97, 0.88);
    let rgb = color * (flowing_fill + orb_fill * slow_breath + orb_halo)
        + white * (star_edge + orb_shell * 0.82 + outer_ring * 0.9);
    let v = clamp(flowing_fill + star_edge + orb_fill + orb_shell + outer_ring + orb_halo, 0.0, 1.0);
    return vec4f(rgb * $brightness, v);"#;

/// Black Rock City as an exaggerated LED schematic: street rings and clock
/// avenues several pixels wide, so they survive the coarse sampling.
const BRC_MAP: &str = r#"    let u = 1.0 - c.r01; // inner edge -> outer edge
    let rotation = $rotate * TAU;
    let a = c.theta - rotation;
    // Shader angle PI is displayed at the top of the Gate preview.
    let open_wedge = step(PI / 3.0, ang_dist(a, PI));
    let city = step(0.19, u) * step(u, 0.73) * open_wedge;
    // Eleven named streets, Esplanade through Kundalini.
    let street_coord = (u - 0.19) * 10.0 / 0.54;
    let street_cell = fract(street_coord);
    let street_distance = min(street_cell, 1.0 - street_cell);
    let street_width = 0.055 + $street * 0.065;
    let streets = (1.0 - smoothstep(street_width, street_width + 0.035, street_distance)) * city;
    // One avenue every clock-hour.
    let avenue_distance = abs(sin(a * 6.0));
    let avenue_width = 0.055 + $avenues * 0.17;
    let avenue_lines = (1.0 - smoothstep(avenue_width, avenue_width + 0.13, avenue_distance)) * city;
    let block_index = floor(max(street_coord, 0.0));
    let clock_index = floor(fract((a + PI) / TAU) * 12.0);
    let alternate = fract((block_index + clock_index) * 0.5);
    let block_color = mix(vec3f(0.015, 0.19, 0.42), vec3f(0.02, 0.48, 0.82), alternate);
    let block_rgb = block_color * $brightness * (0.09 + $blocks * 0.18) * city;
    let street_index = floor(street_coord + 0.5);
    let street_alternate = fract(street_index * 0.5);
    let street_color = mix(vec3f(0.30, 0.85, 0.95), vec3f(1.0, 0.89, 0.58), street_alternate);
    let road = street_color * $brightness * streets + vec3f(0.56, 0.89, 0.96) * $brightness * 0.66 * avenue_lines;
    // Pentagonal trash fence, one vertex at 12:00.
    let fence_sector = TAU / 5.0;
    let fence_half = fence_sector * 0.5;
    let fence_local = abs(((a - PI + TAU + fence_half) % fence_sector) - fence_half);
    let fence_radius = 0.81 / cos(fence_half - fence_local);
    let fence_d = abs(c.rn - fence_radius);
    let fence = exp(-pow(fence_d / 0.012, 2.0));
    // The open-playa cross, the Man and the Temple.
    let axis_distance = abs(sin(a * 2.0));
    let axes = (1.0 - smoothstep(0.018, 0.060, axis_distance)) * step(0.035, u) * step(u, 0.73);
    let man_d = abs(u - 0.075);
    let man = exp(-(man_d * man_d) / 0.0012);
    let temple_a = exp(-pow(ang_dist(a, PI) / 0.16, 2.0));
    let temple_r = exp(-pow((u - 0.155) / 0.032, 2.0));
    let temple = temple_a * temple_r;
    let pulse = 0.90 + 0.10 * sin($speed * 0.18);
    let landmarks = vec3f(1.0, 0.24, 0.06) * man * pulse
        + vec3f(0.15, 0.88, 1.0) * temple * pulse
        + vec3f(1.0, 0.16, 0.05) * fence * 0.92
        + vec3f(0.62, 0.90, 0.96) * axes * 0.32;
    // The Entheos camp at 9:15, its inner edge tangent to Esplanade.
    let entheos_angle = -13.0 * PI / 24.0;
    let esplanade_rn = mix(G.inner_over_outer, 1.0, 0.19);
    let marker_radius = 0.050;
    let marker_origin = (esplanade_rn + marker_radius)
        * vec2f(cos(entheos_angle + rotation), sin(entheos_angle + rotation));
    let marker_d = distance(c.pos, marker_origin);
    let marker = 1.0 - smoothstep(marker_radius * 0.76, marker_radius, marker_d);
    let marker_core = 1.0 - smoothstep(marker_radius * 0.34, marker_radius * 0.60, marker_d);
    let marker_knockout = 1.0 - smoothstep(marker_radius * 1.02, marker_radius * 1.30, marker_d);
    let entheos_marker = vec3f(1.0, 0.015, 0.48) * marker * 1.85 + vec3f(1.0, 0.98, 0.78) * marker_core * 2.25;
    // Barely moving playa dust.
    let dust_n = fbm3(vec3f(c.pos * 1.35, $speed * 0.012), 3u) * 0.5 + 0.5;
    let dust = pow(clamp(dust_n, 0.0, 1.0), 3.2) * (0.025 + 0.012 * sin($speed * 0.055));
    let dust_rgb = vec3f(0.55, 0.23, 0.07) * dust;
    let rgb = (block_rgb + road + landmarks) * (1.0 - marker_knockout * 0.96) + entheos_marker + dust_rgb;
    let alpha = clamp(city * (0.18 + $blocks * 0.34) + max(streets, avenue_lines)
        + fence + axes * 0.36 + man + temple + marker + dust, 0.0, 1.0);
    return vec4f(rgb, alpha);"#;

/// The published 2026 plan traced literally: continuous blue blocks with
/// luminous street strokes laid over them, never empty gaps.
const BRC_PLAN: &str = r#"    let u = 1.0 - c.r01;
    let rotation = $rotate * TAU;
    let a = c.theta - rotation;
    let open_wedge = step(PI / 3.0, ang_dist(a, PI));
    let city = step(0.19, u) * step(u, 0.73) * open_wedge;
    // Eleven concentric named streets.
    let street_coord = (u - 0.19) * 10.0 / 0.54;
    let street_cell = fract(street_coord);
    let street_distance = min(street_cell, 1.0 - street_cell);
    let street_width = 0.026 + $street * 0.026;
    let streets = (1.0 - smoothstep(street_width, street_width + 0.026, street_distance)) * city;
    // Quarter-hour streets, restricted to the 2:00–10:00 horseshoe.
    let quarter_distance = abs(sin(a * 24.0));
    let quarter_width = 0.030 + $quarters * 0.040;
    let quarter_lines = (1.0 - smoothstep(quarter_width, quarter_width + 0.055, quarter_distance)) * city;
    let half_distance = abs(sin(a * 12.0));
    let half_hours = (1.0 - smoothstep(0.035, 0.095, half_distance)) * city;
    // Solid blocks, then road ink; the phase changes luminance only.
    let block_breath = 0.96 + 0.04 * sin($speed * 0.055);
    let block_rgb = vec3f(0.015, 0.31, 0.68) * $brightness * (0.31 + $blocks * 0.25) * city * block_breath;
    let street_ink = vec3f(0.93, 0.98, 0.92) * streets * $brightness;
    let quarter_ink = vec3f(0.40, 0.88, 0.98) * quarter_lines * $brightness * 0.84;
    let major_ink = vec3f(1.0, 0.89, 0.58) * half_hours * $brightness * 0.72;
    // Pentagonal perimeter with the 12:00 vertex at the top.
    let fence_sector = TAU / 5.0;
    let fence_half = fence_sector * 0.5;
    let fence_local = abs(((a - PI + TAU + fence_half) % fence_sector) - fence_half);
    let fence_radius = 0.81 / cos(fence_half - fence_local);
    let fence = exp(-pow((c.rn - fence_radius) / 0.010, 2.0));
    // Open-playa cross, Man, Temple, and Center Camp at 6:00.
    let axes = (1.0 - smoothstep(0.014, 0.047, abs(sin(a * 2.0)))) * step(0.035, u) * step(u, 0.73);
    let man = exp(-pow((u - 0.075) / 0.030, 2.0));
    let temple = exp(-pow(ang_dist(a, PI) / 0.12, 2.0)) * exp(-pow((u - 0.155) / 0.026, 2.0));
    let center_camp = exp(-pow(ang_dist(a, 0.0) / 0.17, 2.0)) * exp(-pow((u - 0.225) / 0.030, 2.0));
    // The Entheos camp dot, its inner edge touching Esplanade.
    let entheos_angle = -13.0 * PI / 24.0;
    let esplanade_rn = mix(G.inner_over_outer, 1.0, 0.19);
    let marker_radius = 0.050;
    let marker_origin = (esplanade_rn + marker_radius)
        * vec2f(cos(entheos_angle + rotation), sin(entheos_angle + rotation));
    let marker_d = distance(c.pos, marker_origin);
    let marker = 1.0 - smoothstep(marker_radius * 0.76, marker_radius, marker_d);
    let marker_core = 1.0 - smoothstep(marker_radius * 0.34, marker_radius * 0.60, marker_d);
    let marker_knockout = 1.0 - smoothstep(marker_radius * 1.02, marker_radius * 1.30, marker_d);
    let plan = block_rgb + street_ink + quarter_ink + major_ink
        + vec3f(0.58, 0.91, 0.98) * axes * 0.42
        + vec3f(1.0, 0.20, 0.05) * fence
        + vec3f(1.0, 0.42, 0.06) * man
        + vec3f(0.18, 0.94, 1.0) * (temple + center_camp);
    let entheos_marker = vec3f(1.0, 0.015, 0.48) * marker * 1.88 + vec3f(1.0, 0.98, 0.78) * marker_core * 2.28;
    let dust_n = fbm3(vec3f(c.pos * 1.5, $speed * 0.008), 2u) * 0.5 + 0.5;
    let dust = pow(clamp(dust_n, 0.0, 1.0), 4.0) * 0.014;
    let rgb = plan * (1.0 - marker_knockout * 0.96) + entheos_marker + vec3f(0.32, 0.16, 0.05) * dust;
    let alpha = clamp(city * (0.42 + $blocks * 0.36) + streets + quarter_lines
        + half_hours + fence + axes * 0.42 + man + temple + center_camp
        + marker + dust, 0.0, 1.0);
    return vec4f(rgb, alpha);"#;

/// A polar rose r = cos(kθ), k odd, over a Vogel sunflower (rₙ ∝ √n,
/// θₙ = n·π(3−√5)). The missing centre is a monotone radial remap; angles
/// and the golden angle are exact.
const GOLDEN_ROSE: &str = r#"    let u = 1.0 - c.r01; // inner edge -> outer edge
    // 3, 5, 7 or 9 petals: odd roses keep one petal per lobe.
    let petal_count = 3.0 + 2.0 * clamp(floor(($petals - 3.0) * 0.5 + 0.5), 0.0, 3.0);
    let rose_angle = c.theta + $speed * 0.026;
    let rose_wave = cos(petal_count * rose_angle);
    let rose_target = 0.065 + 0.88 * max(rose_wave, 0.0);
    // An exact bright boundary plus a low interior wash, so the petals read
    // from a distance rather than as dashes.
    let curve_width = 0.018 + $width * 0.040;
    let rose_d = abs(u - rose_target);
    let rose = exp(-(rose_d * rose_d) / (curve_width * curve_width)) * step(0.0, rose_wave);
    let petal_fill = smoothstep(0.018, 0.075, rose_target - u) * step(0.0, rose_wave) * smoothstep(0.0, 0.16, rose_wave);
    let petal_vein = exp(-pow(ang_dist(petal_count * rose_angle, 0.0) / 0.16, 2.0)) * smoothstep(0.08, 0.82, u) * step(0.0, rose_wave);
    // A faint conjugate trace of the same equation at a nearby scale.
    let echo_target = 0.065 + 0.84 * max(rose_wave, 0.0);
    let echo_d = abs(u - echo_target);
    let rose_echo = exp(-(echo_d * echo_d) / pow(curve_width * 0.62, 2.0)) * step(0.0, rose_wave) * 0.24;
    let golden_angle = PI * (3.0 - sqrt(5.0));
    let seed_count = clamp(floor($seeds + 0.5), 24.0, 64.0);
    let point_width = 0.010 + $glow * 0.010;
    let arc_width = 0.027 + $glow * 0.020;
    var seed_light = 0.0;
    var seed_rgb = vec3f(0.0);
    for (var index = 0u; index < 64u; index++) {
        let n = f32(index) + 0.5;
        let seed_enabled = 1.0 - step(seed_count, n);
        let seed_r = 0.055 + 0.89 * sqrt(n / seed_count);
        let seed_angle = n * golden_angle - $speed * 0.017;
        let radial_d = (u - seed_r) / point_width;
        let angular_d = ang_dist(c.theta, seed_angle) * max(seed_r, 0.16) / arc_width;
        let point = exp(-(radial_d * radial_d + angular_d * angular_d) * 1.6) * seed_enabled;
        let point_pulse = 0.82 + 0.18 * sin($speed * 0.11 + n * golden_angle);
        let point_hue = $hue + fract(n * 0.61803398875) * $hue_range;
        seed_rgb += hsv2rgb(point_hue, $saturation, point * point_pulse);
        seed_light = max(seed_light, point);
    }
    // A quiet reference circle at 1/φ = (√5−1)/2.
    let inv_phi = (sqrt(5.0) - 1.0) * 0.5;
    let phi_ring = exp(-pow((u - inv_phi) / 0.008, 2.0)) * 0.12;
    let rose_hue = $hue + fract(rose_angle / TAU + 1.0) * $hue_range;
    let fill_rgb = hsv2rgb(rose_hue, $saturation * 0.76, petal_fill * 0.19);
    let rose_rgb = hsv2rgb(rose_hue, $saturation * 0.46, rose + rose_echo);
    let ink = vec3f(1.0, 0.96, 0.82) * rose * 0.82 + vec3f(1.0, 0.72, 0.24) * petal_vein * 0.38;
    let ring_rgb = vec3f(0.24, 0.70, 0.88) * phi_ring;
    let rgb = (fill_rgb + rose_rgb + ink + seed_rgb * 0.68 + ring_rgb) * $brightness;
    let alpha = clamp(rose + rose_echo + petal_fill * 0.24 + petal_vein + seed_light + phi_ring, 0.0, 1.0);
    return vec4f(rgb, alpha);"#;
