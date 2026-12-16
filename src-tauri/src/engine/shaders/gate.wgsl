// Empyrean Gate pattern compute shader.
//
// One invocation per pixel. idx = spoke * pixels_per_spoke + i, where i = 0 is the
// OUTER end of the spoke (strings are fed from the outside) and the last pixel is at
// the inner radius. The whole layer stack + triggered effects are evaluated from
// scratch every frame; there is no state between frames on the GPU.
//
// Struct layouts must match `layers.rs` / `engine/mod.rs` exactly.

struct Globals {
    spokes: u32,
    pixels: u32,
    layer_count: u32,
    effect_count: u32,
    time: f32,
    dt: f32,
    master: f32,
    inner_over_outer: f32,
    tilt_x: f32,
    tilt_y: f32,
    shake: f32,
    yaw: f32,
    dab_count: u32,
    video_width: u32,
    video_height: u32,
    video_active: u32,
    transition_split: u32,
    transition_active: u32,
    transition_progress: f32,
    // 0..1 fade-in of the Video layer's contribution (engine-side ramp,
    // already smoothstepped). Video never pops on: see layer_opacity().
    video_mix: f32,
    dj_link_visual_active: u32,
    dj_fade_position: f32,
    dj_fade_activity: f32,
    dj_looping: f32,
    // Game mode (plans/game-mode.md): the world crossfades over the scene.
    game_active: u32,
    game_mix: f32,
    game_theta: u32,
    game_rings: u32,
    game_alpha: f32,   // 0..1 from the previous sim generation to the current
    game_beat: f32,    // beat envelope for the brightness pulse
    game_style: u32,   // 0 polar grid; 1 planar raster (DOOM); 2 raster, mirrored;
                       // 3 Bad Apple wrapped around the hole; 4 Bad Apple flat
    game_turn: f32,    // raster: radians of the screen's "down" direction
    rotation: f32,
    // Master hue pull ("warm colors now"): target hue in turns, strength
    // 0..1 (0 = off), and the loose-mask amount 0..1. See hue_pull().
    hue_target: f32,
    hue_amount: f32,
    hue_loose: f32,
    // Patch-only (raw touches, binding 10); declared so both copies of the
    // shared uniform stay the same size.
    touch_count: u32,
    image_mask: u32,  // bit k: media cell k holds a Still image (patch only)
    game_mask: u32,   // raster game masks the scene instead of replacing it
    _pad_touch2: u32,
}

struct AudioU {
    level: f32,
    bass: f32,
    mid: f32,
    treble: f32,
    onset: f32,
    beat_phase: f32,
    bpm: f32,
    bpm_conf: f32, // 0..1 confidence in bpm; gate beat-driven motion on it
    // Smoothed (~0.25 s) twins: bass / bass_att > 1 means "hitting right now".
    bass_att: f32,
    mid_att: f32,
    treble_att: f32,
    _pad2: f32,
}

struct Layer {
    kind: u32,
    blend: u32,
    audio_source: u32,
    _pad: u32,
    opacity: f32,
    phase: f32,
    scale: f32,
    audio_amount: f32,
    hue: f32,
    hue_range: f32,
    saturation: f32,
    brightness: f32,
    tilt_amount: f32,
    param_a: f32,
    param_b: f32,
    param_c: f32,
    param_d: f32,
    // Whole-number part of `phase` for the kinds that index a hash by it; those
    // read `phase` as the fraction alone. Zero everywhere else. See
    // `LayerCfg::split_phase`.
    phase_epoch: u32,
    _pad2b: f32,
    _pad2c: f32,
}

struct Effect {
    kind: u32,
    size: f32,
    age: f32,
    duration: f32,
    angle: f32,
    radius: f32,
    intensity: f32,
    hue: f32,
    saturation: f32,
    brightness: f32,
    rotation: f32,  // shapes: the figure's own spin, independent of `angle`
    grow: f32,      // shapes: scale drift over the life, -1 .. 1
    edge: f32,      // shapes: outline thickness, 0 (hairline) .. 1 (fat)
    fill: f32,      // shapes: interior brightness, 0 (outline only) .. 1 (solid)
    source: u32,    // 0 = a client; else the emitting patch node (see abi.rs)
}

struct Dab {
    kind: u32,
    age: f32,     // 0..1 of the pen's lifetime
    angle: f32,
    radius: f32,
    hue: f32,
    size: f32,
    intensity: f32,
    dir: f32,     // stroke motion direction, for directional pens
    saturation: f32,
    brightness: f32,
    _pad0: f32,
    _pad1: f32,
}

@group(0) @binding(0) var<uniform> G: Globals;
@group(0) @binding(1) var<uniform> AUDIO: array<AudioU, 4>;
@group(0) @binding(2) var<storage, read> LAYERS: array<Layer>;
@group(0) @binding(3) var<storage, read> FX: array<Effect>;
@group(0) @binding(4) var<storage, read_write> OUT: array<u32>;
@group(0) @binding(5) var<storage, read> DABS: array<Dab>;
// Per-source raw audio shapes: 256 waveform samples then 64 spectrum bins, per
// source, flattened. See `wave_at` / `spec_at`.
@group(0) @binding(6) var<storage, read> SCOPE: array<f32>;
// Latest browser-decoded video frame, packed RGBA8 (one u32 per texel).
@group(0) @binding(7) var<storage, read> VIDEO: array<u32>;
// Game grid: two packed-RGB snapshots (previous then current sim generation),
// game_theta × game_rings cells each, row-major with ring 0 at the hole.
// Colors are baked CPU-side — the shader never knows species or palettes.
@group(0) @binding(9) var<storage, read> GAME: array<u32>;

const WAVE_N: u32 = 256u;
const SPEC_N: u32 = 64u;
const SCOPE_STRIDE: u32 = WAVE_N + SPEC_N;

/// Waveform sample at t in [0,1) (oldest -> newest), roughly -1..1.
fn wave_at(src: u32, t: f32) -> f32 {
    let i = u32(fract(t) * f32(WAVE_N)) % WAVE_N;
    return SCOPE[src * SCOPE_STRIDE + i];
}

/// Normalized log-spaced spectrum bin (0 = lowest freq), 0..1.
fn spec_at(src: u32, i: u32) -> f32 {
    return SCOPE[src * SCOPE_STRIDE + WAVE_N + min(i, SPEC_N - 1u)];
}

fn video_texel(x: u32, y: u32) -> vec4f {
    let ix = min(x, G.video_width - 1u);
    let iy = min(y, G.video_height - 1u);
    return unpack4x8unorm(VIDEO[iy * G.video_width + ix]);
}

/// Bilinear sampling of the small live texture. UV origin matches HTML canvas:
/// top-left, with both axes in [0,1].
fn video_at(uv: vec2f) -> vec4f {
    if G.video_active == 0u || G.video_width == 0u || G.video_height == 0u
        || any(uv < vec2f(0.0)) || any(uv > vec2f(1.0)) {
        return vec4f(0.0);
    }
    let p = uv * vec2f(f32(G.video_width - 1u), f32(G.video_height - 1u));
    let p0 = vec2u(floor(p));
    let p1 = min(p0 + vec2u(1u), vec2u(G.video_width - 1u, G.video_height - 1u));
    let f = fract(p);
    let a = mix(video_texel(p0.x, p0.y), video_texel(p1.x, p0.y), f.x);
    let b = mix(video_texel(p0.x, p1.y), video_texel(p1.x, p1.y), f.x);
    return mix(a, b, f.y);
}

const PI: f32 = 3.14159265359;
const TAU: f32 = 6.28318530718;

// ---------------------------------------------------------------------------
// Simplex noise (3D) — Ashima Arts / Stefan Gustavson, ported to WGSL.
// ---------------------------------------------------------------------------

fn mod289v3(x: vec3f) -> vec3f { return x - floor(x * (1.0 / 289.0)) * 289.0; }
fn mod289v4(x: vec4f) -> vec4f { return x - floor(x * (1.0 / 289.0)) * 289.0; }
fn permute4(x: vec4f) -> vec4f { return mod289v4(((x * 34.0) + 1.0) * x); }
fn taylor_inv_sqrt4(r: vec4f) -> vec4f { return 1.79284291400159 - 0.85373472095314 * r; }

fn snoise3(v: vec3f) -> f32 {
    let C = vec2f(1.0 / 6.0, 1.0 / 3.0);
    let D = vec4f(0.0, 0.5, 1.0, 2.0);

    var i = floor(v + dot(v, C.yyy));
    let x0 = v - i + dot(i, C.xxx);

    let g = step(x0.yzx, x0.xyz);
    let l = 1.0 - g;
    let i1 = min(g.xyz, l.zxy);
    let i2 = max(g.xyz, l.zxy);

    let x1 = x0 - i1 + C.xxx;
    let x2 = x0 - i2 + C.yyy;
    let x3 = x0 - D.yyy;

    i = mod289v3(i);
    let p = permute4(permute4(permute4(
        i.z + vec4f(0.0, i1.z, i2.z, 1.0))
        + i.y + vec4f(0.0, i1.y, i2.y, 1.0))
        + i.x + vec4f(0.0, i1.x, i2.x, 1.0));

    let n_ = 0.142857142857; // 1/7
    let ns = n_ * D.wyz - D.xzx;

    let j = p - 49.0 * floor(p * ns.z * ns.z);

    let x_ = floor(j * ns.z);
    let y_ = floor(j - 7.0 * x_);

    let x = x_ * ns.x + ns.yyyy;
    let y = y_ * ns.x + ns.yyyy;
    let h = 1.0 - abs(x) - abs(y);

    let b0 = vec4f(x.xy, y.xy);
    let b1 = vec4f(x.zw, y.zw);

    let s0 = floor(b0) * 2.0 + 1.0;
    let s1 = floor(b1) * 2.0 + 1.0;
    let sh = -step(h, vec4f(0.0));

    let a0 = b0.xzyw + s0.xzyw * sh.xxyy;
    let a1 = b1.xzyw + s1.xzyw * sh.zzww;

    var p0 = vec3f(a0.xy, h.x);
    var p1 = vec3f(a0.zw, h.y);
    var p2 = vec3f(a1.xy, h.z);
    var p3 = vec3f(a1.zw, h.w);

    let norm = taylor_inv_sqrt4(vec4f(dot(p0, p0), dot(p1, p1), dot(p2, p2), dot(p3, p3)));
    p0 = p0 * norm.x;
    p1 = p1 * norm.y;
    p2 = p2 * norm.z;
    p3 = p3 * norm.w;

    var m = max(0.6 - vec4f(dot(x0, x0), dot(x1, x1), dot(x2, x2), dot(x3, x3)), vec4f(0.0));
    m = m * m;
    return 42.0 * dot(m * m, vec4f(dot(p0, x0), dot(p1, x1), dot(p2, x2), dot(p3, x3)));
}

fn fbm3(p: vec3f, octaves: u32) -> f32 {
    var value = 0.0;
    var amplitude = 0.5;
    var q = p;
    for (var o = 0u; o < octaves; o++) {
        value += amplitude * snoise3(q);
        q = q * 2.02;
        amplitude *= 0.5;
    }
    return value;
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// A beat hit: rises over the first `attack` of the beat, then decays as
/// `exp(-decay * t)` from its peak. Zero at both ends of the beat, so the beat
/// wrap is continuous; a hit that jumps from dark to full in one frame is a hard
/// cut, and any jitter in the beat clock turns it into a flicker
/// (plans/beat-phase-lock.md). An attack of ~5% of a beat is two frames at
/// 128 BPM: still a hit.
fn beat_hit(phase: f32, attack: f32, decay: f32) -> f32 {
    return smoothstep(0.0, attack, phase) * exp(-decay * max(phase - attack, 0.0));
}

fn hsv2rgb(h: f32, s: f32, v: f32) -> vec3f {
    let hh = fract(h) * 6.0;
    let c = v * s;
    let x = c * (1.0 - abs(fract(hh * 0.5) * 2.0 - 1.0) * 1.0);
    // Piecewise via smooth select
    var rgb: vec3f;
    let i = u32(hh) % 6u;
    switch i {
        case 0u: { rgb = vec3f(c, x, 0.0); }
        case 1u: { rgb = vec3f(x, c, 0.0); }
        case 2u: { rgb = vec3f(0.0, c, x); }
        case 3u: { rgb = vec3f(0.0, x, c); }
        case 4u: { rgb = vec3f(x, 0.0, c); }
        default: { rgb = vec3f(c, 0.0, x); }
    }
    return rgb + vec3f(v - c);
}

fn rgb2hsv(c: vec3f) -> vec3f {
    let mx = max(c.r, max(c.g, c.b));
    let mn = min(c.r, min(c.g, c.b));
    let d = mx - mn;
    var h = 0.0;
    if d > 0.0 {
        if mx == c.r {
            h = (c.g - c.b) / d;
        } else if mx == c.g {
            h = (c.b - c.r) / d + 2.0;
        } else {
            h = (c.r - c.g) / d + 4.0;
        }
        h = fract(h / 6.0 + 1.0);
    }
    let s = select(0.0, d / mx, mx > 0.0);
    return vec3f(h, s, mx);
}

// Master hue pull, applied to the final composite so it catches every source:
// layers, transitions, touch effects, dabs, DJ overlays, game cells, patches.
// Strict (hue_loose 0): every saturated pixel's hue lands amount-of-the-way at
// the target — value and saturation are untouched, so patterns keep shape.
// Loose (hue_loose up to 1): the pull fades out for hues far from the target
// in proportion to the amount, so complements survive as flourishes. Whites
// and grays are never tinted.
fn hue_pull(rgb: vec3f) -> vec3f {
    if G.hue_amount <= 0.0 {
        return rgb;
    }
    let hsv = rgb2hsv(rgb);
    // Signed distance to the target around the wheel, in [-0.5, 0.5).
    let d = fract(hsv.x - G.hue_target + 0.5) - 0.5;
    let keep = G.hue_loose * smoothstep(0.12, 0.38, abs(d));
    let w = G.hue_amount * (1.0 - keep) * min(hsv.y * 4.0, 1.0);
    return hsv2rgb(hsv.x - d * w, hsv.y, hsv.z);
}

fn wang_hash(seed: u32) -> u32 {
    var s = seed;
    s = (s ^ 61u) ^ (s >> 16u);
    s = s * 9u;
    s = s ^ (s >> 4u);
    s = s * 0x27d4eb2du;
    s = s ^ (s >> 15u);
    return s;
}

fn hash01(seed: u32) -> f32 {
    return f32(wang_hash(seed)) / 4294967295.0;
}

/// Shortest angular distance, in radians.
fn ang_dist(a: f32, b: f32) -> f32 {
    let d = (a - b) % TAU;
    return abs(((d + 3.0 * PI) % TAU) - PI);
}

// ---------------------------------------------------------------------------
// Per-pixel context
// ---------------------------------------------------------------------------

struct Ctx {
    spoke: u32,
    i: u32,
    theta: f32,   // spoke angle, radians
    r01: f32,     // 0 = OUTER end of spoke, 1 = inner end (string order)
    rn: f32,      // radius normalized: inner/outer .. 1.0 (physical, 1 = outer edge)
    pos: vec2f,   // cartesian, outer edge at |pos| = 1
}

/// One meteor epoch. Callers also render the previous epoch's fading tail so an
/// epoch boundary never replaces the whole random field in a single frame.
fn meteor_event(L: Layer, ctx: Ctx, epoch: u32, progress: f32) -> vec4f {
    let alive = step(
        1.0 - (0.1 + L.param_a * 0.5),
        hash01(ctx.spoke * 31337u + epoch * 269u)
    );
    // `>= 0.5` matches the walk's floor() grid (LayerKind::discrete_params).
    let dir_r = select(ctx.r01, 1.0 - ctx.r01, L.param_c >= 0.5);
    let head = progress * 1.3;
    let d = head - dir_r;
    let tail = 0.08 + L.param_b * 0.15;
    let v = alive * exp(-d / tail) * step(0.0, d) * step(dir_r, head);
    let hue = L.hue + hash01(ctx.spoke * 911u + epoch) * L.hue_range;
    return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness), v);
}

// ---------------------------------------------------------------------------
// Layers. Each returns premultiplied-ish (rgb, alpha) to be blended.
// ---------------------------------------------------------------------------

fn layer_color(L: Layer, ctx: Ctx) -> vec4f {
    let A = AUDIO[L.audio_source];
    // Audio-scaled amplitudes follow mix(1.0, floor + band_gain, aud):
    // audio_amount buys reactivity, never baseline brightness. At aud=0 a
    // layer reaches its full nominal brightness; the quiet-room dim floor
    // only appears to the extent the layer opted into audio.
    let aud = L.audio_amount;
    let tilt = vec2f(G.tilt_x, G.tilt_y) * L.tilt_amount;

    switch L.kind {
        // Solid
        case 0u: {
            let v = L.brightness * (1.0 + aud * (A.level - 0.5));
            return vec4f(hsv2rgb(L.hue, L.saturation, max(v, 0.0)), 1.0);
        }
        // GradientRadial — hue sweeps along radius; tilt shifts the gradient center
        case 1u: {
            let t = ctx.rn + dot(ctx.pos, tilt) + L.phase * 0.1;
            let hue = L.hue + t * L.hue_range;
            let v = L.brightness * (1.0 + aud * A.bass);
            return vec4f(hsv2rgb(hue, L.saturation, max(v, 0.0)), 1.0);
        }
        // NoiseField — fBm brightness field, hue wanders with the noise
        case 2u: {
            let p = vec3f(ctx.pos * (2.0 * L.scale) + tilt, L.phase * 0.3);
            let n = fbm3(p, 4u);
            let cut = L.param_a; // threshold
            let v = smoothstep(cut - 0.3, cut + 0.5, n + aud * A.bass * 0.6);
            let hue = L.hue + n * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness), v);
        }
        // NoiseColor — three offset simplex fields drive R/G/B independently
        case 3u: {
            let s = 2.0 * L.scale;
            let z = L.phase * 0.25;
            let p = vec3f(ctx.pos * s + tilt, z);
            let boost = 1.0 + aud * (A.level * 1.2 - 0.3);
            let r = 0.5 + 0.5 * snoise3(p);
            let g = 0.5 + 0.5 * snoise3(p + vec3f(31.4, 47.2, 12.9));
            let b = 0.5 + 0.5 * snoise3(p + vec3f(-17.7, 8.3, 91.1));
            // Rotate the noise RGB toward the layer hue
            let base = hsv2rgb(L.hue, L.saturation, 1.0);
            let c = mix(vec3f(r, g, b), vec3f(r, g, b) * base, 0.6);
            return vec4f(c * L.brightness * boost, 1.0);
        }
        // RadialWaves — stack of harmonically related ring waves
        case 4u: {
            let base_freq = 2.0 + L.param_a * 10.0;
            let harmonics = 1u + u32(L.param_b * 6.0);
            var v = 0.0;
            var norm = 0.0;
            for (var h = 1u; h <= harmonics; h++) {
                let fh = f32(h);
                let w = 1.0 / fh;
                v += w * sin((ctx.rn * base_freq * fh * L.scale) * TAU - L.phase * (1.0 + 0.2 * fh));
                norm += w;
            }
            v = v / norm * 0.5 + 0.5;
            v = pow(v, 2.0);
            let amp = L.brightness * mix(1.0, 0.4 + A.bass * 1.4, aud);
            let hue = L.hue + (ctx.rn - 0.5) * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * amp), v);
        }
        // Spiral — rotating arms, twist increases toward center
        case 5u: {
            let arms = max(1.0, floor(L.param_a * 12.0));
            let twist = (L.param_b * 8.0 - 4.0) * L.scale;
            let v0 = sin(arms * ctx.theta + twist * ctx.rn * TAU - L.phase + G.yaw * L.tilt_amount);
            let sharp = 1.0 + L.param_c * 8.0;
            let v = pow(max(v0, 0.0), sharp);
            let amp = L.brightness * mix(1.0, 0.5 + A.mid, aud);
            let hue = L.hue + ctx.rn * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * amp), v);
        }
        // Plasma — sum of sines in polar + cartesian space
        case 6u: {
            let s = 3.0 * L.scale;
            let t = L.phase;
            var v = sin(ctx.pos.x * s + t);
            v += sin((ctx.pos.y * s + t) * 0.7);
            v += sin((ctx.pos.x + ctx.pos.y) * s * 0.6 + t * 1.3);
            v += sin(ctx.rn * s * 2.0 - t);
            v = v * 0.25 + 0.5;
            let hue = L.hue + v * L.hue_range + aud * A.mid * 0.1;
            return vec4f(hsv2rgb(hue, L.saturation, L.brightness * v), 1.0);
        }
        // SpokeChase — per-spoke comets running along the radius
        case 7u: {
            let h = hash01(ctx.spoke * 7919u);
            // Travel rate — direction (param_b), param_a and audio level — is
            // integrated into L.phase by LayerCfg::phase_rate (src/layers.rs).
            // Multiplying it in here instead would make every rate change jump
            // the comets by phase * delta.
            let head = fract(h + L.phase);
            let d = fract(ctx.r01 - head);
            let tail_len = 0.05 + L.param_c * 0.4;
            let v = exp(-d / tail_len) * step(0.0, d);
            let hue = L.hue + h * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness), v);
        }
        // Sparkle — hash twinkles; density rides the treble
        case 8u: {
            let idx = ctx.spoke * G.pixels + ctx.i;
            // Re-roll rate (param_b) is integrated into L.phase — see phase_rate.
            // The clock arrives pre-split: whole twinkles in phase_epoch, the
            // fraction of the current one in phase. See split_phase.
            let cell = L.phase_epoch;
            let f = L.phase;
            let rnd0 = hash01(idx * 2654435761u + cell * 40503u);
            let rnd1 = hash01(idx * 2654435761u + (cell + 1u) * 40503u);
            let density = L.param_a * mix(1.0, 0.3 + A.treble * 1.5, aud);
            let lit0 = step(1.0 - density * 0.2, rnd0);
            let lit1 = step(1.0 - density * 0.2, rnd1);
            let v0 = lit0 * (1.0 - f) * (1.0 - f);
            let v1 = lit1 * f * f;
            let v = max(v0, v1);
            let hue = L.hue + mix(rnd0, rnd1, f) * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness), v);
        }
        // BeatRings — a ring expands outward (or inward) on every beat
        case 9u: {
            let A2 = AUDIO[L.audio_source];
            // `>= 0.5` matches the walk's floor() grid (LayerKind::discrete_params).
            let dir = select(1.0 - ctx.r01, ctx.r01, L.param_b >= 0.5);
            let width = 0.02 + L.param_a * 0.3;
            let front = A2.beat_phase;
            let d = abs(dir - front);
            // Bloom in over the first few percent of the beat and fade out over
            // the last fifth, so the ring is dark on both sides of the wrap: a
            // phase that lands on the wrong side of it can't pop a full-bright
            // ring for a frame (plans/beat-phase-lock.md).
            let life = smoothstep(0.0, 0.06, front) * (1.0 - smoothstep(0.8, 1.0, front));
            let v = exp(-(d * d) / (width * width)) * (1.0 - front * 0.5) * life;
            let strength = mix(1.0, A2.onset * 0.7 + 0.5, aud);
            let hue = L.hue + front * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness * strength), v);
        }
        // Breathe — multiplicative envelope, beat-synced when audio_amount is high
        case 10u: {
            let A2 = AUDIO[L.audio_source];
            let free = 0.5 + 0.5 * sin(L.phase);
            // Swells over the first 8% of the beat instead of jumping from
            // the trough to full in one frame, then the same linear ebb.
            let beat = mix(0.3, 1.0 - A2.beat_phase * 0.7, smoothstep(0.0, 0.08, A2.beat_phase));
            let env = mix(free, beat, aud);
            let floor_v = L.param_a; // how deep the breath dips
            let v = mix(floor_v, 1.0, env) * L.brightness;
            return vec4f(vec3f(v), 1.0);
        }
        // Rainbow — hue wheel around the circle, drifting; hue_range adds radial sweep
        case 11u: {
            let turns = max(1.0, floor(L.param_a * 4.0 + 0.5));
            let hue = L.hue + (ctx.theta / TAU) * turns + ctx.rn * L.hue_range + L.phase * 0.03;
            let v = L.brightness * mix(1.0, 0.8 + A.level * 0.6, aud);
            return vec4f(hsv2rgb(hue, L.saturation, max(v, 0.0)), 1.0);
        }
        // Wedges — rotating pie slices; onset flashes the dark slices up
        case 12u: {
            let n = 2.0 + floor(L.param_a * 14.0);
            let soft = 0.05 + L.param_c * 0.3;
            let w = fract((ctx.theta / TAU + L.phase * 0.03) * n + ctx.rn * L.param_b);
            let d = abs(w - 0.5) * 2.0;
            var v = smoothstep(0.5 - soft, 0.5 + soft, d);
            v = max(v, aud * A.onset);
            let hue = L.hue + step(0.5, w) * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness), v);
        }
        // Interference — two orbiting wave sources, moiré
        case 13u: {
            let orbit = 0.45 + L.param_b * 0.3;
            let p1 = orbit * vec2f(cos(L.phase * 0.31), sin(L.phase * 0.31));
            let p2 = -orbit * vec2f(cos(L.phase * 0.23), sin(L.phase * 0.23));
            let freq = (4.0 + L.param_a * 20.0) * L.scale;
            var v = sin(distance(ctx.pos, p1) * freq * TAU - L.phase)
                + sin(distance(ctx.pos, p2) * freq * TAU + L.phase * 0.8);
            v = v * 0.25 + 0.5;
            v = pow(v, 1.0 + L.param_c * 4.0);
            let amp = L.brightness * mix(1.0, 0.6 + A.mid * 0.8, aud);
            let hue = L.hue + v * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * amp), v);
        }
        // Fire — noise flames climbing inward from the outer rim
        case 14u: {
            let A2 = AUDIO[L.audio_source];
            // Flame coordinate: 0 at the rim, growing inward; noise scrolls inward.
            let stretch = 2.0 + L.param_b * 4.0;
            let p = vec3f(
                cos(ctx.theta) * 3.0 * L.scale,
                sin(ctx.theta) * 3.0 * L.scale,
                0.0
            ) + vec3f(0.0, 0.0, ctx.r01 * stretch - L.phase);
            let n = fbm3(p, 4u) * 0.5 + 0.5;
            let reach = 0.4 + L.param_a * 0.6 + aud * A2.bass * 0.35;
            var heat = (1.0 - ctx.r01 / max(reach, 0.05)) * 1.3 - n * 0.9;
            heat = clamp(heat, 0.0, 1.0);
            let hue = L.hue + heat * 0.12; // default red base -> yellow tips
            let sat = clamp(1.3 - heat * 0.7, 0.0, 1.0) * L.saturation;
            let v = pow(heat, 1.4) * L.brightness;
            return vec4f(hsv2rgb(hue, sat, v), heat);
        }
        // Meteors — random radial shooting stars with trails
        case 15u: {
            // Launch rate (param_b) is integrated into L.phase — see phase_rate.
            // Phase arrives pre-split (see split_phase), so the per-spoke offset
            // is the only thing that can carry into the epoch here.
            let h0 = hash01(ctx.spoke * 4099u);
            let t = L.phase + h0 * 7.0;
            let epoch = L.phase_epoch + u32(t);
            let t_ep = fract(t);
            let current = meteor_event(L, ctx, epoch, t_ep);
            var previous = vec4f(0.0);
            if epoch > 0u {
                previous = meteor_event(L, ctx, epoch - 1u, t_ep + 1.0);
            }
            return vec4f(current.rgb + previous.rgb, clamp(current.a + previous.a, 0.0, 1.0));
        }
        // Warp — starfield streaming outward with streaks
        case 16u: {
            let cells = 6.0 + L.param_a * 20.0;
            let u = ctx.r01 * cells + hash01(ctx.spoke * 7919u) * 13.0;
            // Flow rate (param_b, audio level) is integrated into L.phase — see
            // phase_rate. r01 grows inward, so +phase streams outward. Phase
            // arrives pre-split, so only `u` can carry into the cell index.
            let flow = u + L.phase;
            let cell = L.phase_epoch + u32(flow);
            let f = fract(flow);
            let threshold = 1.0 - (0.15 + L.param_a * 0.2);
            let star0 = step(threshold, hash01(cell * 6151u + ctx.spoke * 389u));
            let star1 = step(threshold, hash01((cell + 1u) * 6151u + ctx.spoke * 389u));
            let streak = max(star0 * (1.0 - f) * (1.0 - f), star1 * f * f);
            // Stars brighten toward the rim (perspective).
            let persp = 0.35 + (1.0 - ctx.r01) * 0.65;
            let v = streak * persp;
            let hue = L.hue + hash01(cell * 127u) * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation * 0.6, v * L.brightness), v);
        }
        // Waveform — the raw PCM bent into a ring: a circular oscilloscope.
        // pa = base ring radius, pb = displacement depth, pc = line thickness.
        case 17u: {
            let t = fract(ctx.theta / TAU + L.phase * 0.03);
            let w = wave_at(L.audio_source, t);
            let depth = (0.08 + L.param_b * 0.3) * (1.0 + aud * A.level);
            let ring_r = mix(0.35, 0.95, L.param_a) + w * depth;
            let d = abs(ctx.rn - ring_r);
            let width = 0.012 + L.param_c * 0.06;
            let v = exp(-(d * d) / (width * width));
            let hue = L.hue + w * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness), v);
        }
        // Spectrum — spoke-per-bin circular analyzer. Bars grow from the chosen
        // end of the spokes (pb: outer/inner); pa = bar length gain.
        case 18u: {
            let t = fract(ctx.theta / TAU + L.phase * 0.02);
            let e = spec_at(L.audio_source, u32(t * f32(SPEC_N)));
            let extent = clamp(e * (0.35 + L.param_a * 0.9), 0.0, 1.0);
            // Position along the spoke measured from the bar's root end.
            // `>= 0.5` matches the walk's floor() grid (LayerKind::discrete_params).
            let pos = select(ctx.r01, 1.0 - ctx.r01, L.param_b >= 0.5);
            let v = smoothstep(extent, extent - 0.2, pos) * (0.35 + e * 0.65);
            let hue = L.hue + t * L.hue_range;
            return vec4f(hsv2rgb(hue, L.saturation, v * L.brightness), v);
        }
        // Video — square-cropped browser video mapped across the radial array.
        // pa = zoom, pb = kaleidoscope segments, pc = contrast, pd = rotation.
        case 19u: {
            if G.video_active == 0u {
                return vec4f(0.0);
            }
            var p = ctx.pos;
            let rotation = (L.param_d - 0.5) * TAU + L.phase * 0.08;
            let cr = cos(rotation);
            let sr = sin(rotation);
            p = vec2f(p.x * cr - p.y * sr, p.x * sr + p.y * cr);

            let mirrors = u32(floor(clamp(L.param_b, 0.0, 1.0) * 10.0 + 0.5));
            if mirrors >= 2u {
                let sector = TAU / f32(mirrors);
                let a = abs(((atan2(p.y, p.x) + sector * 0.5) % sector) - sector * 0.5);
                p = length(p) * vec2f(cos(a), sin(a));
            }

            // Bass gently pumps the crop and onsets add a short punch. This is
            // deliberately restrained so ambient material breathes instead of
            // turning the source into a strobe at full response.
            let transient = max(A.onset, max(A.bass - A.bass_att, 0.0) * 2.0);
            let audio_zoom = 1.0 + aud * (A.bass * 0.08 + transient * 0.12);
            let zoom = mix(0.5, 1.5, clamp(L.param_a, 0.0, 1.0)) * max(L.scale, 0.05) * audio_zoom;
            let uv = vec2f(0.5 + p.x / (2.0 * zoom), 0.5 - p.y / (2.0 * zoom));
            let sample = video_at(uv);
            if sample.a == 0.0 {
                return sample;
            }
            let lum = dot(sample.rgb, vec3f(0.2126, 0.7152, 0.0722));
            let saturated = mix(vec3f(lum), sample.rgb, clamp(L.saturation, 0.0, 2.0));
            let tinted = hsv2rgb(L.hue, 0.85, lum);
            var rgb = mix(tinted, saturated, clamp(L.hue_range, 0.0, 1.0));
            let contrast = mix(0.5, 2.5, clamp(L.param_c, 0.0, 1.0)) + aud * transient * 0.3;
            rgb = clamp((rgb - vec3f(0.5)) * contrast + vec3f(0.5), vec3f(0.0), vec3f(1.0));
            rgb *= L.brightness * (1.0 + aud * (A.level * 0.25 + A.bass * 0.35 + transient * 0.55));
            return vec4f(rgb, sample.a);
        }
        // EntheosWeave — vector-derived geometry from the camp mark: six
        // colored outer orbs, an enclosing ring, and a six-point central sigil.
        // The silhouette stays locked; only light moves through it.
        // pa = outline width, pb = star reach, pc = orb glow, pd = rotation.
        case 20u: {
            let u = 1.0 - ctx.r01; // inner edge -> outer edge
            let rotation = (L.param_d - 0.5) * TAU;
            let a = ctx.theta + rotation;
            let sector_width = TAU / 6.0;
            let sector = floor(fract(a / TAU + 1.0 + 1.0 / 12.0) * 6.0);
            let local_angle = abs(((a + sector_width * 0.5 + TAU) % sector_width)
                - sector_width * 0.5);
            let hue = L.hue + (sector / 6.0) * L.hue_range;
            let color = hsv2rgb(hue, L.saturation, 1.0);
            let line_width = 0.009 + L.param_a * 0.018;
            let slow_breath = 0.92 + 0.08 * sin(L.phase * 0.12 + sector * 0.72);

            let ring_d = abs(u - 0.955);
            let outer_ring = exp(-(ring_d * ring_d) / (line_width * line_width));

            // Six circular jewels: a polar ellipse around each 60-degree axis,
            // with an independent, very slow luminous breath.
            let orb_angle = local_angle;
            let orb_radius = u - 0.79;
            let orb_metric = (orb_angle * orb_angle) / 0.09
                + (orb_radius * orb_radius) / 0.0052;
            let orb_fill = exp(-orb_metric * 2.1);
            let orb_shell = exp(-pow((sqrt(orb_metric) - 0.88) / 0.16, 2.0));
            let orb_halo = exp(-orb_metric * 0.72) * L.param_c * 0.2;

            // Six individually separated blades, copied from the vector mark's
            // construction rather than described only by a polar outline. The
            // angular gap is deliberately broad enough to remain black between
            // blades on the sparse physical spokes.
            let blade_inner = 0.08;
            let blade_tip = 0.62 + L.param_b * 0.16;
            let blade_t = clamp((u - blade_inner) / (blade_tip - blade_inner), 0.0, 1.0);
            let blade_half_width = mix(0.40, 0.045, blade_t);
            let blade_body = step(local_angle, blade_half_width)
                * step(blade_inner, u) * step(u, blade_tip);
            let angular_edge_d = abs(local_angle - blade_half_width);
            let blade_side_edge = exp(-pow(angular_edge_d / (0.018 + line_width * 0.62), 2.0))
                * step(blade_inner, u) * step(u, blade_tip);
            let blade_tip_edge = exp(-pow((u - blade_tip) / line_width, 2.0))
                * step(local_angle, blade_half_width + 0.055);
            let star_edge = max(blade_side_edge, blade_tip_edge);
            let flowing_fill = (0.48 + 0.16 * sin(u * 19.0 - L.phase * 0.10 + sector))
                * blade_body;

            let white = vec3f(1.0, 0.97, 0.88);
            let rgb = color * (flowing_fill + orb_fill * slow_breath + orb_halo)
                + white * (star_edge + orb_shell * 0.82 + outer_ring * 0.9);
            let v = clamp(flowing_fill + star_edge + orb_fill + orb_shell + outer_ring + orb_halo, 0.0, 1.0);
            let calm_audio = 1.0 + aud * (A.level * 0.10 + A.bass * 0.08);
            return vec4f(rgb * L.brightness * calm_audio, v);
        }
        // BrcMap — a deliberately exaggerated LED schematic. Concentric
        // streets and clock avenues are several physical pixels wide, so they
        // survive the Gate's coarse angular and radial sampling.
        // pa = street width, pb = block fill, pc = clock roads, pd = rotation.
        case 21u: {
            let u = 1.0 - ctx.r01; // inner edge -> outer edge
            let rotation = (L.param_d - 0.5) * TAU;
            let a = ctx.theta - rotation;
            // Shader angle PI is displayed at the top of the Gate preview.
            let open_wedge = step(PI / 3.0, ang_dist(a, PI));
            let city = step(0.19, u) * step(u, 0.73) * open_wedge;

            // Eleven named streets, Esplanade through Kundalini. The width is
            // expressed within one street cell so adjacent lanes remain dark.
            let street_coord = (u - 0.19) * 10.0 / 0.54;
            let street_cell = fract(street_coord);
            let street_distance = min(street_cell, 1.0 - street_cell);
            // Roughly two physical radial pixels per road at the default Gate
            // geometry, with six-to-eight dark pixels between named streets.
            let street_width = 0.055 + L.param_a * 0.065;
            let streets = (1.0 - smoothstep(street_width, street_width + 0.035, street_distance)) * city;

            // One avenue every clock-hour. At real spoke density a broad
            // angular footprint is essential, but these remain secondary to
            // the named street rings so the city does not become a starburst.
            let avenue_distance = abs(sin(a * 6.0));
            let avenue_width = 0.055 + L.param_c * 0.17;
            let avenues = (1.0 - smoothstep(avenue_width, avenue_width + 0.13, avenue_distance)) * city;

            let block_index = floor(max(street_coord, 0.0));
            let clock_index = floor(fract((a + PI) / TAU) * 12.0);
            let alternate = fract((block_index + clock_index) * 0.5);
            let block_color = mix(vec3f(0.015, 0.19, 0.42), vec3f(0.02, 0.48, 0.82), alternate);
            let blocks = block_color * L.brightness * (0.09 + L.param_b * 0.18) * city;
            let street_index = floor(street_coord + 0.5);
            let street_alternate = fract(street_index * 0.5);
            let street_color = mix(vec3f(0.30, 0.85, 0.95), vec3f(1.0, 0.89, 0.58), street_alternate);
            let road = street_color * L.brightness * streets
                + vec3f(0.56, 0.89, 0.96) * L.brightness * 0.66 * avenues;

            // Regular pentagonal trash-fence perimeter, with one vertex at
            // 12:00. Its angular radius changes continuously along each edge,
            // so it reads as the published BRC outline rather than a circle.
            let fence_sector = TAU / 5.0;
            let fence_half = fence_sector * 0.5;
            let fence_local = abs(((a - PI + TAU + fence_half) % fence_sector) - fence_half);
            let fence_radius = 0.81 / cos(fence_half - fence_local);
            let fence_d = abs(ctx.rn - fence_radius);
            let fence = exp(-pow(fence_d / 0.012, 2.0));

            // The open-playa cross is the second major orientation cue in the
            // 2026 plan. It stays much dimmer than the named street rings.
            let axis_distance = abs(sin(a * 2.0));
            let axes = (1.0 - smoothstep(0.018, 0.060, axis_distance))
                * step(0.035, u) * step(u, 0.73);
            let man_d = abs(u - 0.075);
            let man = exp(-(man_d * man_d) / 0.0012);
            let temple_a = exp(-pow(ang_dist(a, PI) / 0.16, 2.0));
            let temple_r = exp(-pow((u - 0.155) / 0.032, 2.0));
            let temple = temple_a * temple_r;
            let pulse = 0.90 + 0.10 * sin(L.phase * 0.18);
            let landmarks = vec3f(1.0, 0.24, 0.06) * man * pulse
                + vec3f(0.15, 0.88, 1.0) * temple * pulse
                + vec3f(1.0, 0.16, 0.05) * fence * 0.92
                + vec3f(0.62, 0.90, 0.96) * axes * 0.32;

            // Entheos camp: a compact location dot at 9:15. Its inner edge is
            // tangent to Esplanade, so the marker never drifts into open playa.
            let entheos_angle = -13.0 * PI / 24.0;
            let esplanade_rn = mix(G.inner_over_outer, 1.0, 0.19);
            let marker_radius = 0.050;
            let marker_origin = (esplanade_rn + marker_radius)
                * vec2f(cos(entheos_angle + rotation), sin(entheos_angle + rotation));
            let marker_d = distance(ctx.pos, marker_origin);
            let marker = 1.0 - smoothstep(marker_radius * 0.76, marker_radius, marker_d);
            let marker_core = 1.0 - smoothstep(
                marker_radius * 0.34,
                marker_radius * 0.60,
                marker_d,
            );
            let marker_knockout = 1.0 - smoothstep(
                marker_radius * 1.02,
                marker_radius * 1.30,
                marker_d,
            );
            let entheos_marker = vec3f(1.0, 0.015, 0.48) * marker * 1.85
                + vec3f(1.0, 0.98, 0.78) * marker_core * 2.25;

            // Barely moving playa dust: broad, low-contrast haze rather than
            // cartographic motion. Roads and landmarks stay rigid.
        let dust_n = fbm3(vec3f(ctx.pos * 1.35, L.phase * 0.012), 3u) * 0.5 + 0.5;
            let dust = pow(clamp(dust_n, 0.0, 1.0), 3.2)
                * (0.025 + 0.012 * sin(L.phase * 0.055));
            let dust_rgb = vec3f(0.55, 0.23, 0.07) * dust;
            let rgb = (blocks + road + landmarks) * (1.0 - marker_knockout * 0.96)
                + entheos_marker + dust_rgb;
            let alpha = clamp(city * (0.18 + L.param_b * 0.34) + max(streets, avenues)
                + fence + axes * 0.36 + man + temple + marker + dust, 0.0, 1.0);
            return vec4f(rgb, alpha);
        }
        // BrcPlan — literal LED-negative trace of the published 2026 plan.
        // Blocks are continuous blue fields; named and quarter-hour streets
        // are explicit luminous strokes laid over them, never empty gaps.
        case 22u: {
            let u = 1.0 - ctx.r01;
            let rotation = (L.param_d - 0.5) * TAU;
            let a = ctx.theta - rotation;
            let open_wedge = step(PI / 3.0, ang_dist(a, PI));
            let city = step(0.19, u) * step(u, 0.73) * open_wedge;

            // Eleven concentric named streets with narrow, continuous light.
            let street_coord = (u - 0.19) * 10.0 / 0.54;
            let street_cell = fract(street_coord);
            let street_distance = min(street_cell, 1.0 - street_cell);
            let street_width = 0.026 + L.param_a * 0.026;
            let streets = (1.0 - smoothstep(street_width, street_width + 0.026, street_distance)) * city;

            // Quarter-hour spokes: 48 divisions around the complete clock,
            // restricted to the actual 2:00–10:00 city horseshoe.
            let quarter_distance = abs(sin(a * 24.0));
            let quarter_width = 0.030 + L.param_c * 0.040;
            let quarters = (1.0 - smoothstep(quarter_width, quarter_width + 0.055, quarter_distance)) * city;
            let half_distance = abs(sin(a * 12.0));
            let half_hours = (1.0 - smoothstep(0.035, 0.095, half_distance)) * city;

            // Solid blocks first, then ivory/cyan road ink. A tiny phase term
            // changes luminance only; all plan geometry remains stationary.
            let block_breath = 0.96 + 0.04 * sin(L.phase * 0.055);
            let blocks = vec3f(0.015, 0.31, 0.68) * L.brightness
                * (0.31 + L.param_b * 0.25) * city * block_breath;
            let street_ink = vec3f(0.93, 0.98, 0.92) * streets * L.brightness;
            let quarter_ink = vec3f(0.40, 0.88, 0.98) * quarters * L.brightness * 0.84;
            let major_ink = vec3f(1.0, 0.89, 0.58) * half_hours * L.brightness * 0.72;

            // Pentagonal perimeter with the 12:00 vertex at the top.
            let fence_sector = TAU / 5.0;
            let fence_half = fence_sector * 0.5;
            let fence_local = abs(((a - PI + TAU + fence_half) % fence_sector) - fence_half);
            let fence_radius = 0.81 / cos(fence_half - fence_local);
            let fence = exp(-pow((ctx.rn - fence_radius) / 0.010, 2.0));

            // Open-playa cross, Man, Temple, and Center Camp at 6:00.
            let axes = (1.0 - smoothstep(0.014, 0.047, abs(sin(a * 2.0))))
                * step(0.035, u) * step(u, 0.73);
            let man = exp(-pow((u - 0.075) / 0.030, 2.0));
            let temple = exp(-pow(ang_dist(a, PI) / 0.12, 2.0))
                * exp(-pow((u - 0.155) / 0.026, 2.0));
            let center_camp = exp(-pow(ang_dist(a, 0.0) / 0.17, 2.0))
                * exp(-pow((u - 0.225) / 0.030, 2.0));

            // Small, bright Entheos dot whose inner edge touches Esplanade.
            let entheos_angle = -13.0 * PI / 24.0;
            let esplanade_rn = mix(G.inner_over_outer, 1.0, 0.19);
            let marker_radius = 0.050;
            let marker_origin = (esplanade_rn + marker_radius)
                * vec2f(cos(entheos_angle + rotation), sin(entheos_angle + rotation));
            let marker_d = distance(ctx.pos, marker_origin);
            let marker = 1.0 - smoothstep(marker_radius * 0.76, marker_radius, marker_d);
            let marker_core = 1.0 - smoothstep(
                marker_radius * 0.34,
                marker_radius * 0.60,
                marker_d,
            );
            let marker_knockout = 1.0 - smoothstep(
                marker_radius * 1.02,
                marker_radius * 1.30,
                marker_d,
            );

            let plan = blocks + street_ink + quarter_ink + major_ink
                + vec3f(0.58, 0.91, 0.98) * axes * 0.42
                + vec3f(1.0, 0.20, 0.05) * fence
                + vec3f(1.0, 0.42, 0.06) * man
                + vec3f(0.18, 0.94, 1.0) * (temple + center_camp);
            let entheos_marker = vec3f(1.0, 0.015, 0.48) * marker * 1.88
                + vec3f(1.0, 0.98, 0.78) * marker_core * 2.28;
            let dust_n = fbm3(vec3f(ctx.pos * 1.5, L.phase * 0.008), 2u) * 0.5 + 0.5;
            let dust = pow(clamp(dust_n, 0.0, 1.0), 4.0) * 0.014;
            let rgb = plan * (1.0 - marker_knockout * 0.96) + entheos_marker
                + vec3f(0.32, 0.16, 0.05) * dust;
            let alpha = clamp(city * (0.42 + L.param_b * 0.36) + streets + quarters
                + half_hours + fence + axes * 0.42 + man + temple + center_camp
                + marker + dust, 0.0, 1.0);
            return vec4f(rgb, alpha);
        }
        // GoldenRose — two classic constructions chosen for a radial array:
        //   polar rose:       r = cos(kθ), odd k ∈ {3, 5, 7, 9}
        //   Vogel sunflower:  rₙ ∝ √n, θₙ = n·π(3-√5)
        // The display's missing center is a monotone radial remap; angular
        // relationships and the exact golden angle remain unchanged.
        // pa = odd petal family, pb = curve width, pc = seed count, pd = glow.
        case 23u: {
            let u = 1.0 - ctx.r01; // inner edge -> outer edge
            let petals = 3.0 + 2.0 * floor(clamp(L.param_a, 0.0, 0.9999) * 4.0);
            let rose_rotation = L.phase * 0.026;
            let rose_angle = ctx.theta + rose_rotation;
            let rose_wave = cos(petals * rose_angle);
            let rose_target = 0.065 + 0.88 * max(rose_wave, 0.0);
            // The physical array samples this continuous curve only at LED
            // centres.  Keep a mathematically exact bright boundary, then add
            // a low, translucent interior wash so the petals remain legible
            // from a distance instead of reading as unrelated dashes.
            let curve_width = 0.018 + L.param_b * 0.040;
            let rose_d = abs(u - rose_target);
            let rose = exp(-(rose_d * rose_d) / (curve_width * curve_width))
                * step(0.0, rose_wave);
            let petal_fill = smoothstep(0.018, 0.075, rose_target - u)
                * step(0.0, rose_wave)
                * smoothstep(0.0, 0.16, rose_wave);
            let petal_vein = exp(-pow(ang_dist(petals * rose_angle, 0.0) / 0.16, 2.0))
                * smoothstep(0.08, 0.82, u)
                * step(0.0, rose_wave);

            // A subtle conjugate trace turns the single line into optical ink,
            // while remaining the same polar equation at a nearby scale.
            let echo_target = 0.065 + 0.84 * max(rose_wave, 0.0);
            let echo_d = abs(u - echo_target);
            let rose_echo = exp(-(echo_d * echo_d) / pow(curve_width * 0.62, 2.0))
                * step(0.0, rose_wave) * 0.24;

            let golden_angle = PI * (3.0 - sqrt(5.0));
            let seed_count = 24.0 + floor(clamp(L.param_c, 0.0, 1.0) * 40.0);
            let point_width = 0.010 + L.param_d * 0.010;
            let arc_width = 0.027 + L.param_d * 0.020;
            var seeds = 0.0;
            var seed_rgb = vec3f(0.0);
            for (var index = 0u; index < 64u; index++) {
                let n = f32(index) + 0.5;
                let seed_enabled = 1.0 - step(seed_count, n);
                let seed_r = 0.055 + 0.89 * sqrt(n / seed_count);
                let seed_angle = n * golden_angle - L.phase * 0.017;
                let radial_d = (u - seed_r) / point_width;
                let angular_d = ang_dist(ctx.theta, seed_angle) * max(seed_r, 0.16) / arc_width;
                let point = exp(-(radial_d * radial_d + angular_d * angular_d) * 1.6) * seed_enabled;
                let point_pulse = 0.82 + 0.18 * sin(L.phase * 0.11 + n * golden_angle);
                let point_hue = L.hue + fract(n * 0.61803398875) * L.hue_range;
                seed_rgb += hsv2rgb(point_hue, L.saturation, point * point_pulse);
                seeds = max(seeds, point);
            }

            // The inverse golden ratio is a quiet reference circle, not a
            // decorative arbitrary ring: 1/φ = (√5−1)/2.
            let inv_phi = (sqrt(5.0) - 1.0) * 0.5;
            let phi_ring = exp(-pow((u - inv_phi) / 0.008, 2.0)) * 0.12;
            let rose_hue = L.hue + fract(rose_angle / TAU + 1.0) * L.hue_range;
            let fill_rgb = hsv2rgb(rose_hue, L.saturation * 0.76, petal_fill * 0.19);
            let rose_rgb = hsv2rgb(rose_hue, L.saturation * 0.46, rose + rose_echo);
            let ink = vec3f(1.0, 0.96, 0.82) * rose * 0.82
                + vec3f(1.0, 0.72, 0.24) * petal_vein * 0.38;
            let ring_rgb = vec3f(0.24, 0.70, 0.88) * phi_ring;
            let calm_audio = 1.0 + aud * A.level * 0.08;
            let rgb = (fill_rgb + rose_rgb + ink + seed_rgb * 0.68 + ring_rgb)
                * L.brightness * calm_audio;
            let alpha = clamp(rose + rose_echo + petal_fill * 0.24
                + petal_vein + seeds + phi_ring, 0.0, 1.0);
            return vec4f(rgb, alpha);
        }
        default: {
            return vec4f(0.0);
        }
    }
}

/// Effective opacity of a layer. The Video layer (kind 19) is scaled by the
/// engine's start-up ramp so a freshly started source fades in instead of
/// popping; opacity 0 is the identity for every blend mode, which is why the
/// fade rides opacity rather than the sampled colour.
fn layer_opacity(L: Layer) -> f32 {
    return select(L.opacity, L.opacity * clamp(G.video_mix, 0.0, 1.0), L.kind == 19u);
}

fn apply_blend(acc: vec3f, c: vec4f, opacity: f32, mode: u32) -> vec3f {
    let a = clamp(c.a * opacity, 0.0, 1.0);
    let rgb = c.rgb * opacity;
    switch mode {
        case 0u: { return acc + rgb; }                                    // Add
        case 1u: { return acc * mix(vec3f(1.0), c.rgb, opacity); }        // Multiply
        case 2u: { return 1.0 - (1.0 - acc) * (1.0 - clamp(rgb, vec3f(0.0), vec3f(1.0))); } // Screen
        case 3u: { return mix(acc, c.rgb, a); }                           // AlphaOver
        case 4u: { return max(acc, rgb); }                                // Max
        default: { return acc; }
    }
}

// ---------------------------------------------------------------------------
// Shape stamps
//
// The figure effects (star, heart, …) are drawn from exact signed distance
// fields — Inigo Quilez's, ported — rather than polar radius functions. An exact
// Euclidean distance gives the outline a constant width the whole way round; a
// radial `rn - R(theta)` proxy fattens the rim wherever the edge runs steeply in
// r, which on a star is most of it.
//
// Three GLSL-isms do not survive the port: `vec2 - float` does not broadcast in
// WGSL, `%` truncates instead of flooring (hence `fmod_pos`), and iq writes
// `atan(x, y)` for what WGSL spells `atan2(x, y)`.
// ---------------------------------------------------------------------------

/// Floor-based modulo — GLSL `mod`, which WGSL's `%` is not.
fn fmod_pos(x: f32, y: f32) -> f32 { return x - y * floor(x / y); }

fn rot2(p: vec2f, a: f32) -> vec2f {
    let c = cos(a);
    let s = sin(a);
    return vec2f(c * p.x + s * p.y, c * p.y - s * p.x);
}

/// Regular `n`-pointed star of outer radius `r`. `m` in (2, n) sets how deep the
/// notches cut: 3 is the classic five-point star.
fn sd_star(p_in: vec2f, r: f32, n: f32, m: f32) -> f32 {
    let an = PI / n;
    let en = PI / m;
    let acs = vec2f(cos(an), sin(an));
    let ecs = vec2f(cos(en), sin(en));
    let bn = fmod_pos(atan2(p_in.x, p_in.y), 2.0 * an) - an;
    var p = length(p_in) * vec2f(cos(bn), abs(sin(bn)));
    p -= r * acs;
    p += ecs * clamp(-dot(p, ecs), 0.0, r * acs.y / ecs.y);
    return length(p) * sign(p.x);
}

/// The classic polar heart, as a radius about the notch between the lobes. In
/// heart units the curve is 4.64 tall and 4.48 wide, the tip is 4.0 below the
/// notch and the figure's middle is 1.68 below it.
///
/// iq also has an exact heart SDF, and it was the first thing tried here. Its
/// cleft is only 9% of the figure's height, which on 64 spokes under a 0.11-wide
/// rim glow is not a cleft at all — it rendered as a disc. This curve's notch
/// goes all the way to the origin, which is the one feature that makes a heart
/// read as a heart. Every ray from the notch crosses the boundary exactly once,
/// so `length - r(angle)` is a sound inside/outside test.
fn heart_r(a: f32) -> f32 {
    let s = sin(a);
    return 2.0 - 2.0 * s + s * sqrt(abs(cos(a))) / (s + 1.4);
}

/// Rhombus with both half-diagonals `r`.
fn sd_diamond(p: vec2f, r: f32) -> f32 {
    return (abs(p.x) + abs(p.y) - r) * 0.70710678;
}

/// Equilateral triangle of circumradius `r`, point up. (iq's parameter is half
/// the side length; converted here so every shape below is sized the same way.)
fn sd_triangle(p_in: vec2f, r: f32) -> f32 {
    let k = sqrt(3.0);
    let h = r * 0.86602540;
    var p = vec2f(abs(p_in.x) - h, p_in.y + h / k);
    if p.x + k * p.y > 0.0 {
        p = vec2f(p.x - k * p.y, -k * p.x - p.y) / 2.0;
    }
    p.x -= clamp(p.x, -2.0 * h, 0.0);
    return -length(p) * sign(p.y);
}

/// Crescent: a disc of radius `ra` with a disc of radius `rb`, offset by `d`,
/// taken out of it. Opens toward +x.
fn sd_moon(p_in: vec2f, d: f32, ra: f32, rb: f32) -> f32 {
    let p = vec2f(p_in.x, abs(p_in.y));
    let a = (ra * ra - rb * rb + d * d) / (2.0 * d);
    let b = sqrt(max(ra * ra - a * a, 0.0));
    if d * (p.x * b - p.y * a) > d * d * max(b - p.y, 0.0) {
        return length(p - vec2f(a, b));
    }
    return max(length(p) - ra, -(length(p - vec2f(d, 0.0)) - rb));
}

/// Isosceles trapezoid: half-widths `r1` at the bottom and `r2` at the top,
/// half-height `he`, centred on the origin (iq).
fn sd_trapezoid(p_in: vec2f, r1: f32, r2: f32, he: f32) -> f32 {
    let k1 = vec2f(r2, he);
    let k2 = vec2f(r2 - r1, 2.0 * he);
    let p = vec2f(abs(p_in.x), p_in.y);
    let ca = vec2f(p.x - min(p.x, select(r2, r1, p.y < 0.0)), abs(p.y) - he);
    let cb = p - k1 + k2 * clamp(dot(k1 - p, k2) / dot(k2, k2), 0.0, 1.0);
    let s = select(1.0, -1.0, cb.x < 0.0 && ca.y < 0.0);
    return s * sqrt(min(dot(ca, ca), dot(cb, cb)));
}

/// Axis-aligned box of half-size `b`, centred on the origin (iq).
fn sd_box(p: vec2f, b: vec2f) -> f32 {
    let d = abs(p) - b;
    return length(max(d, vec2f(0.0))) + min(max(d.x, d.y), 0.0);
}

/// The traffic cone's two reflective bands, as a mask over the figure's local
/// `y` in units of its radius: tape at 0.01..0.17 and 0.37..0.53 up the body.
fn cone_bands(y: f32) -> f32 {
    let a = 1.0 - smoothstep(0.08, 0.11, abs(y - 0.09));
    let b = 1.0 - smoothstep(0.08, 0.11, abs(y - 0.45));
    return max(a, b);
}

/// World radius of a shape stamped at `size` 1 — the Live size slider's default.
/// Shapes have to be generous: 64 spokes is 5.6 degrees of arc, so a small figure
/// is just a blob.
const SHAPE_UNIT: f32 = 0.38;

/// Arrival envelope for a stamp: snaps to full size in the first fifth with a
/// small overshoot. A figure that eased in over its whole life never reads as one
/// thing. Any drift after that is the trigger's `grow`, not ours.
fn shape_scale(t: f32) -> f32 {
    let g = clamp(t / 0.18, 0.0, 1.0);
    let settle = 1.0 - pow(1.0 - g, 3.0);
    let overshoot = sin(PI * g) * 0.12;
    return settle + overshoot;
}

/// A stamp's local frame: the point relative to where the figure was tapped, with
/// the figure's own rotation undone, plus the radius it should be right now.
struct Stamp {
    p: vec2f,
    r: f32,
}

fn stamp_frame(E: Effect, ctx: Ctx, t: f32, spin: f32) -> Stamp {
    let origin = E.radius * vec2f(cos(E.angle), sin(E.angle));
    var s: Stamp;
    s.p = rot2(ctx.pos - origin, E.rotation + spin);
    // Arrive, then hold / grow / shrink as the trigger asked. Floored rather than
    // clamped at zero: a `grow` of -1 closes the figure to a point exactly as it
    // ends, and the crescent's construction divides by its own offset.
    let drift = max(1.0 + E.grow * t, 0.0);
    s.r = max(SHAPE_UNIT * clamp(E.size, 0.1, 4.0) * shape_scale(t) * drift, 1e-3);
    return s;
}

/// Turn a signed distance into brightness: a bright rim of width `rim` on the
/// outline, plus a dimmer interior. Rim-first is deliberate — the array is a ring
/// with a 32% hole, so a stamp's middle is missing whatever we do, and a fill
/// bright enough to carry the figure on its own would swamp the layer stack the
/// effect is supposed to sit on top of.
/// Outline + interior for a figure, given its signed distance, the two
/// legibility controls, and where on the array this pixel sits.
///
/// The array samples anisotropically and the anisotropy is not constant. Along a
/// spoke the spacing is 0.0018 of the outer radius; across spokes it is
/// `rn * TAU / spokes` — 0.031 at the hole, 0.098 at the rim, so 17x to 54x
/// coarser than radial and varying by 3.1x with radius. There is therefore no
/// single width that is right everywhere, which is what the fixed 0.11 used to
/// be: too fine to draw near the rim (it broke into dashes) and needlessly fat
/// near the hole (it filled in a star's notches).
///
/// So `edge` no longer names an absolute width. 0 is the *local* resolution
/// limit — the finest continuous line this radius can carry — and 1 is the old
/// fat outline. The floor moves with the pixel, so one setting is right at both
/// ends of the spoke.
///
/// The remaining win, not done here, is projecting the footprint onto the edge
/// normal so that edges running radially get the fine 0.0018 treatment instead
/// of the tangential worst case. That needs the SDF gradient, i.e. two more
/// evaluations per pixel, which needs the arms restructured around a
/// `shape_sd(kind, ...)` dispatcher. `fwidth` cannot help: it is fragment-only,
/// and our tangential neighbour is a different spoke 378 elements away anyway.
fn shape_stamp(sd: f32, radius: f32, edge: f32, fill: f32, rn: f32) -> f32 {
    // Tangential sample spacing at this pixel. 0.7 of it is about the narrowest
    // Gaussian that still lands on every spoke it crosses.
    let pitch = max(rn, 0.05) * TAU / max(f32(G.spokes), 1.0);
    let thin = 0.7 * pitch;
    // The old ceiling, and never below `thin` — a small stamp must not be told
    // to draw an outline fatter than itself.
    let fat = max(min(0.14 * radius, 0.11), thin);
    let w = mix(thin, fat, clamp(edge, 0.0, 1.0));
    let rim = exp(-(sd * sd) / (w * w));
    let interior = clamp(-sd / w, 0.0, 1.0);
    return rim + interior * clamp(fill, 0.0, 1.0);
}

/// Brightness envelope for a stamp: full while it is being read, then away. The
/// motion effects' `(1-t)^2` starts decaying immediately, which is right for a
/// wavefront and wrong for a figure.
fn shape_hold(t: f32) -> f32 {
    return 1.0 - smoothstep(0.45, 1.0, t);
}

// ---------------------------------------------------------------------------
// Triggered effects (transient, additive on top of the layer stack)
// ---------------------------------------------------------------------------

fn effect_color(E: Effect, ctx: Ctx) -> vec3f {
    let t = clamp(E.age / max(E.duration, 0.001), 0.0, 1.0);
    let fade = (1.0 - t) * (1.0 - t);
    var col: vec3f;
    if E.hue < 0.0 {
        col = vec3f(1.0);
    } else {
        col = hsv2rgb(E.hue, E.saturation, E.brightness);
    }

    switch E.kind {
        // Burst — circular shockwave expanding from a point
        case 0u: {
            let origin = E.radius * vec2f(cos(E.angle), sin(E.angle));
            let d = distance(ctx.pos, origin);
            let front = t * 2.2; // wavefront reaches the far side of the array
            let width = (0.06 + t * 0.12) * E.size;
            let ring = exp(-((d - front) * (d - front)) / (width * width));
            return col * ring * fade * E.intensity * 2.0;
        }
        // Strobe — whole array flash
        case 1u: {
            return col * fade * E.intensity;
        }
        // Swoosh — a bright arm sweeping one revolution
        case 2u: {
            let sweep = E.angle + t * TAU;
            let d = ang_dist(ctx.theta, sweep);
            let width = 0.25;
            let v = exp(-(d * d) / (width * width));
            return col * v * fade * E.intensity * 1.5;
        }
        // Collapse — wave from the outer edge collapsing to the center
        case 3u: {
            let front = 1.0 - t * 1.1;
            let d = abs(ctx.rn - front);
            let v = exp(-(d * d) / 0.003);
            return col * v * fade * E.intensity * 1.8;
        }
        // Bloom — an iris opening from the center out, petalled, with a wake
        case 4u: {
            let s = max(E.size, 0.2);
            let front = t * 1.15;
            let d = ctx.rn - front;
            let w = 0.09 * s;
            let ring = exp(-(d * d) / (w * w));
            // Only behind the front, or the wake lights the whole array.
            let behind = front - ctx.rn;
            let wake = select(0.0, exp(-behind / (0.32 * s)) * 0.4, behind > 0.0);
            let petals = 0.7 + 0.3 * cos(6.0 * (ctx.theta - E.angle));
            return col * (ring + wake) * petals * fade * E.intensity * 1.7;
        }
        // Pinwheel — spiral arms whipping up to speed, then gone
        case 5u: {
            let spin = E.angle + TAU * 1.75 * t * t;
            let sharp = clamp(8.0 / max(E.size, 0.25), 1.0, 40.0);
            let arm = pow(max(cos(5.0 * (ctx.theta - spin) + ctx.rn * 3.0), 0.0), sharp);
            return col * arm * fade * E.intensity * 1.7;
        }
        // Twinkle — glitter storm swelling across the whole array
        case 6u: {
            // Rise and fall, so the storm arrives rather than starting at full tilt.
            let swell = sin(PI * clamp(t * 1.1, 0.0, 1.0));
            let seed = u32(abs(E.angle) * 1024.0);
            let idx = ctx.spoke * G.pixels + ctx.i;
            let cell = u32(t * 26.0);
            let rnd = hash01(idx * 2654435761u + cell * 40503u + seed * 7919u);
            // Glitter, not a wash: even at the top of the size range barely a
            // third of the array is alight at the peak of the swell.
            let density = clamp(0.07 * E.size, 0.02, 0.35) * swell;
            let lit = step(1.0 - density, rnd);
            let vary = 0.55 + 0.45 * hash01(idx * 97u + cell * 26699u + seed);
            return col * lit * vary * swell * E.intensity * 1.8;
        }
        // Wipe — a straight bar crossing the disc, lit wake behind it
        case 7u: {
            let s = max(E.size, 0.2);
            let dir = vec2f(cos(E.angle), sin(E.angle));
            let along = dot(ctx.pos, dir);
            let front = mix(-1.2, 1.2, t);
            let w = 0.09 * s;
            let bar = exp(-((along - front) * (along - front)) / (w * w));
            let behind = front - along;
            let wake = select(
                0.0,
                (1.0 - clamp(behind / (0.5 * s), 0.0, 1.0)) * 0.45,
                behind > 0.0
            );
            return col * (bar + wake) * fade * E.intensity * 1.6;
        }
        // Star — turning slowly on its own axis
        case 8u: {
            let s = stamp_frame(E, ctx, t, t * 0.5);
            let sd = sd_star(s.p, s.r, 5.0, 3.0);
            return col * shape_stamp(sd, s.r, E.edge, E.fill, ctx.rn) * shape_hold(t) * E.intensity * 1.5;
        }
        // Heart — beats twice while it fades
        case 9u: {
            let s = stamp_frame(E, ctx, t, 0.0);
            let beat = 1.0 + 0.07 * sin(TAU * 2.0 * t) * (1.0 - t);
            // Heart units -> world, so the figure's half-height is `s.r`; the
            // curve is measured from the notch, which sits 1.68 above the middle.
            let unit = s.r * beat / 2.32;
            let q = s.p - vec2f(0.0, 1.68 * unit);
            let sd = length(q) - heart_r(atan2(q.y, q.x)) * unit;
            return col * shape_stamp(sd, s.r, E.edge, E.fill, ctx.rn) * shape_hold(t) * E.intensity * 1.5;
        }
        // Flower — a circle that unfolds into six petals as it lands
        case 10u: {
            let s = stamp_frame(E, ctx, t, t * 0.4);
            let open = smoothstep(0.0, 0.35, t);
            let lobe = pow(abs(cos(3.0 * atan2(s.p.y, s.p.x))), 0.6);
            // The one shape with no closed-form SDF; its edges are smooth enough
            // in r that the radial proxy does not show.
            let sd = length(s.p) - s.r * mix(1.0, 0.5 + 0.5 * lobe, open);
            return col * shape_stamp(sd, s.r, E.edge, E.fill, ctx.rn) * shape_hold(t) * E.intensity * 1.5;
        }
        // Diamond
        case 11u: {
            let s = stamp_frame(E, ctx, t, 0.0);
            return col * shape_stamp(sd_diamond(s.p, s.r), s.r, E.edge, E.fill, ctx.rn)
                * shape_hold(t) * E.intensity * 1.5;
        }
        // Triangle
        case 12u: {
            let s = stamp_frame(E, ctx, t, 0.0);
            return col * shape_stamp(sd_triangle(s.p, s.r), s.r, E.edge, E.fill, ctx.rn)
                * shape_hold(t) * E.intensity * 1.5;
        }
        // Moon — crescent, tilted to read the way the glyph does
        case 13u: {
            let s = stamp_frame(E, ctx, t, 0.35);
            let sd = sd_moon(s.p, 0.41 * s.r, s.r, 0.98 * s.r);
            return col * shape_stamp(sd, s.r, E.edge, E.fill, ctx.rn) * shape_hold(t) * E.intensity * 1.5;
        }
        // Ring — a clean center-origin radial front without a bloom wake
        case 14u: {
            let front = t * 1.12;
            let width = (0.035 + t * 0.045) * max(E.size, 0.2);
            let d = ctx.rn - front;
            let ring = exp(-(d * d) / (width * width));
            return col * ring * fade * E.intensity * 2.0;
        }
        // Rotate is handled as persistent CPU-side angular velocity. This arm
        // preserves the dense/stable GPU effect ABI if one is ever packed.
        case 15u: {
            return vec3f(0.0);
        }
        // Traffic cone (plans/hidden-modes.md) — a tapered body on a base
        // plate, two white bands, and always orange: the picked color is
        // ignored because a cone is orange, which is the whole joke. The tip
        // points toward the rim so it reads the same from every side of the
        // floor, and that puts the bands and the slanted sides along the
        // array's fine (radial) axis.
        case 16u: {
            let s = stamp_frame(E, ctx, t, E.angle - PI * 0.5);
            let body = sd_trapezoid(s.p - vec2f(0.0, 0.20 * s.r), 0.42 * s.r, 0.10 * s.r, 0.65 * s.r);
            let plate = sd_box(s.p - vec2f(0.0, -0.60 * s.r), vec2f(0.72 * s.r, 0.14 * s.r));
            let sd = min(body, plate);
            let orange = hsv2rgb(0.07, 0.95, 1.0);
            let inside = clamp(-body / (0.08 * s.r), 0.0, 1.0);
            let tape = cone_bands(s.p.y / s.r) * inside * 0.85;
            return (orange * shape_stamp(sd, s.r, E.edge, E.fill, ctx.rn) + vec3f(1.0) * tape)
                * shape_hold(t) * E.intensity * 1.5;
        }
        default: {
            return vec3f(0.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Live-draw dabs (collaborative strokes from any client)
// ---------------------------------------------------------------------------

fn dab_color(D: Dab, ctx: Ctx, dab_index: u32) -> vec3f {
    let fade = (1.0 - D.age) * (1.0 - D.age);
    let origin = D.radius * vec2f(cos(D.angle), sin(D.angle));
    let d = distance(ctx.pos, origin);
    var col: vec3f;
    if D.hue < 0.0 {
        col = vec3f(1.0);
    } else {
        col = hsv2rgb(D.hue, D.saturation, D.brightness);
    }

    switch D.kind {
        // Glow — soft blob that swells slightly as it fades
        case 0u: {
            let s = D.size * (1.0 + D.age * 0.5);
            let v = exp(-(d * d) / (s * s * 0.5));
            return col * v * fade * D.intensity;
        }
        // Ripple — a small ring expanding from the dab
        case 1u: {
            let front = D.age * D.size * 4.0;
            let w = D.size * 0.25 + 0.01;
            let v = exp(-((d - front) * (d - front)) / (w * w));
            return col * v * fade * D.intensity * 1.2;
        }
        // Sparkle — glitter spray inside the dab footprint
        case 2u: {
            let s = D.size * 1.5;
            let inside = exp(-(d * d) / (s * s * 0.5));
            let idx = ctx.spoke * G.pixels + ctx.i;
            let cell = u32(D.age * 24.0);
            let rnd = hash01(idx * 2654435761u + dab_index * 97u + cell * 40503u);
            let lit = step(0.86, rnd);
            return col * inside * lit * fade * D.intensity * 1.6;
        }
        // Comet — teardrop streak elongated along the stroke's motion direction
        case 3u: {
            let dirv = vec2f(cos(D.dir), sin(D.dir));
            let off = ctx.pos - origin;
            let along = dot(off, dirv);          // + ahead of motion, - behind
            let across = off.x * dirv.y - off.y * dirv.x;
            let w = D.size * 0.35 + 0.01;
            let tail = D.size * 3.0;
            // Sharp nose, long exponential tail behind the motion.
            let head = select(exp(along / tail * 6.0), exp(-along / (w * 2.0)), along > 0.0);
            let v = exp(-(across * across) / (w * w)) * head;
            return col * v * fade * D.intensity * 1.6;
        }
        // Ring — a full hoop around the array at the dab's radius
        case 4u: {
            let w = D.size * 0.3 + 0.01;
            let v = exp(-((ctx.rn - D.radius) * (ctx.rn - D.radius)) / (w * w));
            return col * v * fade * D.intensity;
        }
        // Beam — the whole spoke ray at the dab's angle
        case 5u: {
            let a = ang_dist(ctx.theta, D.angle);
            let w = D.size * 0.6 + 0.02;
            let v = exp(-(a * a) / (w * w));
            return col * v * fade * D.intensity * 1.4;
        }
        // Ember — glitter drifting inward toward the center as it fades
        case 6u: {
            let drift = D.radius * (1.0 - D.age * 0.5);
            let center = drift * vec2f(cos(D.angle), sin(D.angle));
            let dd = distance(ctx.pos, center);
            let s = D.size * 1.2;
            let inside = exp(-(dd * dd) / (s * s * 0.5));
            let idx = ctx.spoke * G.pixels + ctx.i;
            let cell = u32(D.age * 14.0);
            let rnd = hash01(idx * 2654435761u + dab_index * 131u + cell * 40503u);
            let lit = step(0.8, rnd);
            return col * inside * lit * fade * D.intensity * 1.5;
        }
        default: {
            return vec3f(0.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Game mode
// ---------------------------------------------------------------------------

fn game_unpack(v: u32) -> vec3f {
    return vec3f(
        f32(v & 0xffu),
        f32((v >> 8u) & 0xffu),
        f32((v >> 16u) & 0xffu),
    ) / 255.0;
}

// Raster games (DOOM, plans/doom.md): the frame is a plane the disc looks at.
// Shown at 4:3 as DOOM's 320×200 is meant to be, RASTER_WIDTH disc units
// wide, its centre lifted RASTER_LIFT along screen-up so the crosshair clears
// the hole — the hole swallows the status bar and the gun instead (the phone
// is the HUD). Screen-down points at game_turn ("face me"); style 2 mirrors.
const RASTER_WIDTH: f32 = 2.0;
const RASTER_LIFT: f32 = 0.43;
const RASTER_TAPS: u32 = 8u;
// Bad Apple (plans/bad-apple.md): the 4:3 picture's height spans the
// diameter, so every LED is lit and only the sides are cropped. Style 3 then
// pushes the picture outward around the hole, its centre landing on the
// innermost LEDs, because the silhouettes live in the middle of the frame;
// style 4 is the plain picture, the hole hiding its middle.
const BAD_APPLE_HEIGHT: f32 = 2.0;

// Style 3's warp: a point on the disc to the picture plane, the ring from the
// hole to the rim opened up to the whole unit disc.
fn wrap_hole(p: vec2f) -> vec2f {
    let r = length(p);
    if r < 1e-5 {
        return vec2f(0.0);
    }
    let inner = G.inner_over_outer;
    let ri = clamp((r - inner) / max(1.0 - inner, 1e-3), 0.0, 1.0);
    return p / r * ri;
}

fn raster_texel(x: i32, y: i32) -> vec3f {
    if x < 0 || y < 0 || x >= i32(G.game_theta) || y >= i32(G.game_rings) {
        return vec3f(0.0);
    }
    return game_unpack(GAME[u32(y) * G.game_theta + u32(x)]);
}

// Bilinear, uv 0..1 with row 0 at the top; outside the frame is black.
fn raster_sample(uv: vec2f) -> vec3f {
    if uv.x < 0.0 || uv.y < 0.0 || uv.x >= 1.0 || uv.y >= 1.0 {
        return vec3f(0.0);
    }
    let p = uv * vec2f(f32(G.game_theta), f32(G.game_rings)) - vec2f(0.5);
    let p0 = floor(p);
    let f = p - p0;
    let x0 = i32(p0.x);
    let y0 = i32(p0.y);
    let a = mix(raster_texel(x0, y0), raster_texel(x0 + 1, y0), f.x);
    let b = mix(raster_texel(x0, y0 + 1), raster_texel(x0 + 1, y0 + 1), f.x);
    return mix(a, b, f.y);
}

fn raster_color(ctx: Ctx) -> vec3f {
    let down = vec2f(cos(G.game_turn), sin(G.game_turn));
    let up = -down;
    var right = vec2f(up.y, -up.x);
    if G.game_style == 2u {
        right = -right;
    }
    let bad_apple = G.game_style >= 3u;
    let h = select(RASTER_WIDTH * 0.75, BAD_APPLE_HEIGHT, bad_apple);
    let w = select(RASTER_WIDTH, BAD_APPLE_HEIGHT * 4.0 / 3.0, bad_apple);
    let lift = select(RASTER_LIFT, 0.0, bad_apple);
    // Each LED stands in for one spoke's share of the circumference at its
    // radius; the strip is ~19× finer radially, so a box filter along the
    // tangent is what keeps a 320-px frame from sparkling on 64 spokes.
    let foot = ctx.rn * TAU / f32(G.spokes);
    let tangent = vec2f(-sin(ctx.theta), cos(ctx.theta));
    var acc = vec3f(0.0);
    for (var k = 0u; k < RASTER_TAPS; k++) {
        let off = ((f32(k) + 0.5) / f32(RASTER_TAPS) - 0.5) * foot;
        var p = ctx.pos + tangent * off;
        if G.game_style == 3u {
            p = wrap_hole(p);
        }
        let uv = vec2f(dot(p, right) / w + 0.5, 0.5 - (dot(p, up) - lift) / h);
        acc += raster_sample(uv);
    }
    return acc / f32(RASTER_TAPS);
}

// The game world: a dumb lookup into the CPU simulation's cell grid,
// interpolating between the previous and current generation so fronts glide
// instead of strobing, with a gentle beat pulse on top.
fn game_color(ctx: Ctx) -> vec3f {
    if G.game_style != 0u {
        return raster_color(ctx);
    }
    let it = ctx.spoke * G.game_theta / G.spokes;
    // Ring 0 is at the hole; r01 is 0 at the OUTER end of the spoke.
    let t = 1.0 - ctx.r01;
    let ir = min(u32(t * f32(G.game_rings)), G.game_rings - 1u);
    let cell = ir * G.game_theta + it;
    let n = G.game_theta * G.game_rings;
    let a = game_unpack(GAME[cell]);
    let b = game_unpack(GAME[n + cell]);
    var c = mix(a, b, smoothstep(0.0, 1.0, clamp(G.game_alpha, 0.0, 1.0)));
    // Dim toward radial cell edges so the grid reads as tiles rather than an
    // unbroken smear. (θ edges are the physical gaps between spokes already.)
    let fr = fract(t * f32(G.game_rings));
    let edge = smoothstep(0.0, 0.18, fr) * smoothstep(1.0, 0.82, fr);
    c *= 0.75 + 0.25 * edge;
    return c * (1.0 + 0.18 * G.game_beat);
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

// Where LED `idx` sits: its spoke and place on it, in the rotated frame.
fn gate_ctx(idx: u32) -> Ctx {
    let spoke = idx / G.pixels;
    let i = idx % G.pixels;
    let theta = f32(spoke) / f32(G.spokes) * TAU - G.rotation;
    let r01 = f32(i) / f32(max(G.pixels - 1u, 1u));
    let rn = mix(1.0, G.inner_over_outer, r01);
    var ctx: Ctx;
    ctx.spoke = u32(fract(theta / TAU + 1.0) * f32(G.spokes)) % G.spokes;
    ctx.i = i;
    ctx.theta = theta;
    ctx.r01 = r01;
    ctx.rn = rn;
    ctx.pos = rn * vec2f(cos(theta), sin(theta));
    return ctx;
}

// The output stage every frame ends with: hue pull, master, a gentle soft
// clip (linear below 0.8, compressed knee above, hard cap at 1), packed RGB.
fn gate_finish(rgb: vec3f) -> u32 {
    var acc = hue_pull(rgb);
    acc = acc * G.master;
    let knee = vec3f(0.8);
    let over = max(acc - knee, vec3f(0.0));
    acc = min(acc, knee) + over / (1.0 + over * 2.5);
    acc = clamp(acc, vec3f(0.0), vec3f(1.0));

    let r = u32(acc.r * 255.0 + 0.5);
    let g = u32(acc.g * 255.0 + 0.5);
    let b = u32(acc.b * 255.0 + 0.5);
    return r | (g << 8u) | (b << 16u);
}

@compute @workgroup_size(256)
fn main(@builtin(global_invocation_id) gid: vec3u) {
    let idx = gid.x;
    let total = G.spokes * G.pixels;
    if idx >= total {
        return;
    }
    let ctx = gate_ctx(idx);

    var acc = vec3f(0.0);
    if G.transition_active != 0u {
        var outgoing = vec3f(0.0);
        var incoming = vec3f(0.0);
        for (var l = 0u; l < G.layer_count; l++) {
            let L = LAYERS[l];
            let c = layer_color(L, ctx);
            if l < G.transition_split {
                outgoing = apply_blend(outgoing, c, layer_opacity(L), L.blend);
            } else {
                incoming = apply_blend(incoming, c, layer_opacity(L), L.blend);
            }
        }
        acc = mix(outgoing, incoming, clamp(G.transition_progress, 0.0, 1.0));
    } else {
        for (var l = 0u; l < G.layer_count; l++) {
            let L = LAYERS[l];
            let c = layer_color(L, ctx);
            acc = apply_blend(acc, c, layer_opacity(L), L.blend);
        }
    }

    if G.dj_link_visual_active != 0u {
        // Master-clock geometry remains expressive even when the DJ is
        // monitoring entirely in headphones and no audio energy reaches Gate.
        // A four-lobed fan snaps outward on each beat and slowly rotates.
        let master_hit = beat_hit(AUDIO[0].beat_phase, 0.05, 11.0);
        let master_fan = pow(max(0.0, cos(ctx.theta * 4.0 - G.time * 0.32)), 10.0);
        let master_ring = 0.45 + 0.55 * cos(TAU * (ctx.rn * 1.35 - AUDIO[0].beat_phase));
        let master_col = hsv2rgb(fract(0.52 + G.time * 0.006 + ctx.rn * 0.08), 0.78, 1.0);
        acc += master_col * master_hit * master_fan * max(master_ring, 0.0) * 0.26;

        // A deck handoff is an additive ribbon travelling across the Gate. It
        // deliberately never masks or scales the composition underneath it.
        if G.dj_fade_activity > 0.005 {
            let fade_y = mix(-0.92, 0.92, clamp(G.dj_fade_position, 0.0, 1.0));
            let width = 0.10 + 0.10 * G.dj_fade_activity;
            let ribbon = exp(-pow(ctx.pos.y - fade_y, 2.0) / (width * width));
            let shimmer = 0.65 + 0.35 * sin(TAU * (ctx.rn * 1.8 - AUDIO[0].beat_phase));
            let ribbon_col = hsv2rgb(mix(0.58, 0.08, G.dj_fade_position), 0.82, 1.0);
            acc += ribbon_col * ribbon * shimmer * G.dj_fade_activity * 0.75;
        }

        // Loops add concentric, beat-locked bands. Loop entry, wrap, and exit
        // also fire stronger transient effects in the link receiver.
        if G.dj_looping > 0.5 {
            let loop_wave = 0.5 + 0.5 * cos(TAU * (AUDIO[0].beat_phase - ctx.rn * 1.5));
            let loop_col = hsv2rgb(0.78, 0.72, 1.0);
            acc += loop_col * loop_wave * 0.24;
        }
    }

    // Game mode: the world crossfades over the scene (layers + DJ overlays).
    // Effects and dabs stay on top when the operator's overlay toggle is on;
    // when it isn't, the engine fades their intensity out with the same
    // crossfade and drops them once the world is fully on.
    if G.game_active != 0u {
        let game = game_color(ctx);
        // A mask (Bad Apple!! under a deck): the scene shows through the
        // picture's light. The raster is grey then, so any channel is it.
        let over = select(game, acc * game.g, G.game_mask != 0u);
        acc = mix(acc, over, clamp(G.game_mix, 0.0, 1.0));
    }

    for (var e = 0u; e < G.effect_count; e++) {
        // Effects a patch node fired belong to that patch's wiring only.
        if FX[e].source == 0u {
            acc += effect_color(FX[e], ctx);
        }
    }

    for (var d = 0u; d < G.dab_count; d++) {
        acc += dab_color(DABS[d], ctx, d);
    }

    OUT[idx] = gate_finish(acc);
}

// Game mode over a patch on air. The patch's own `main` (patch_lib.wgsl) has
// no game in it, so the engine runs this after it: the patch's finished frame
// (OUT's first third) crossfades to the game's, written to OUT's last third,
// which is what the engine reads back. The first two thirds stay the patch's
// alone, so its Feedback never picks up the game. At full mix the LEDs match
// the layer stack's game exactly; mid-fade the game passes through the output
// stage on its own instead of blended with the scene first.
@compute @workgroup_size(256)
fn game_over(@builtin(global_invocation_id) gid: vec3u) {
    let idx = gid.x;
    let total = G.spokes * G.pixels;
    if idx >= total {
        return;
    }
    let scene = unpack4x8unorm(OUT[idx]).rgb;
    let raw = game_color(gate_ctx(idx));
    var game = unpack4x8unorm(gate_finish(raw)).rgb;
    if G.game_mask != 0u {
        game = scene * raw.g;
    }
    let rgb = mix(scene, game, clamp(G.game_mix, 0.0, 1.0));
    let r = u32(rgb.r * 255.0 + 0.5);
    let g = u32(rgb.g * 255.0 + 0.5);
    let b = u32(rgb.b * 255.0 + 0.5);
    OUT[2u * total + idx] = r | (g << 8u) | (b << 16u);
}
