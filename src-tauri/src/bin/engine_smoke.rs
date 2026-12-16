//! Headless Vulkan engine smoke test and repeatable performance harness.
//!
//! With no arguments this remains a quick correctness smoke test. `--suite` runs
//! the regression matrix up to 500k pixels; `--json` emits machine-readable output.

use anyhow::{Context, Result, bail};
use empyrean_gate_lib::config::AppConfig;
use empyrean_gate_lib::engine::{AudioUniform, Engine, FrameInputs, Globals, SCOPE_FLOATS};
use empyrean_gate_lib::layers::{
    GpuDab, GpuEffect, LayerCfg, LayerKind, MAX_AUDIO_SOURCES, MAX_DABS, MAX_EFFECTS, MAX_LAYERS,
};
use empyrean_gate_lib::patch;
use serde::Serialize;
use std::time::Instant;

const MAX_BENCH_PIXELS: u32 = 500_000;
const BENCH_VIDEO_DIMENSION: u32 = 96;

#[derive(Debug, Clone, PartialEq)]
struct Options {
    warmup_frames: u32,
    measured_frames: u32,
    fps_budget: f64,
    json: bool,
    suite: bool,
    patch: bool,
    seams: bool,
    stacks: bool,
    pixels: u32,
    layers: usize,
    effects: usize,
    dabs: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            warmup_frames: 30,
            measured_frames: 120,
            fps_budget: 60.0,
            json: false,
            suite: false,
            patch: false,
            seams: false,
            stacks: false,
            pixels: 24_192,
            layers: AppConfig::default().layers.len(),
            effects: 0,
            dabs: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Scenario {
    name: String,
    pixels: u32,
    layers: usize,
    effects: usize,
    dabs: usize,
    video_only: bool,
}

#[derive(Debug, Serialize)]
struct Report {
    schema_version: u32,
    app_version: &'static str,
    revision: String,
    gpu: String,
    os: &'static str,
    arch: &'static str,
    warmup_frames: u32,
    measured_frames: u32,
    fps_budget: f64,
    budget_ms: f64,
    results: Vec<ScenarioResult>,
}

#[derive(Debug, Serialize)]
struct ScenarioResult {
    name: String,
    pixels: u32,
    spokes: u32,
    pixels_per_spoke: u32,
    layers: usize,
    effects: usize,
    dabs: usize,
    samples: usize,
    mean_ms: f64,
    min_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    stddev_ms: f64,
    throughput_fps: f64,
    missed_budget_frames: usize,
    missed_budget_percent: f64,
    checksum: String,
    nonzero_bytes: usize,
}

#[derive(Debug, PartialEq)]
struct TimingStats {
    mean: f64,
    min: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    max: f64,
    stddev: f64,
    missed: usize,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ENGINE BENCH FAILED: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Ok(());
    }
    let options = parse_options(&args)?;
    let scenarios = scenarios(&options)?;

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let first_pixels = scenarios
        .first()
        .context("benchmark has no scenarios")?
        .pixels;
    let engine = std::panic::catch_unwind(|| Engine::new(first_pixels)).unwrap_or_else(|p| {
        let msg = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "unknown panic".into());
        Err(anyhow::anyhow!(
            "No Vulkan adapter (GPU init panicked: {msg})"
        ))
    });
    let mut engine = engine.context("engine initialization")?;
    if !options.json {
        println!("adapter: {}", engine.gpu_name);
    }

    if options.patch {
        return run_patch_demo(&mut engine, &options);
    }
    if options.stacks {
        return stack_patch_check(&mut engine, options.pixels);
    }
    // The plain smoke run checks seams too; `--seams` checks only them.
    if options.seams || args.is_empty() {
        seam_check(&mut engine, options.pixels)?;
        if options.seams {
            return Ok(());
        }
    }

    let mut results = Vec::with_capacity(scenarios.len());
    for scenario in scenarios {
        engine.ensure_capacity(scenario.pixels);
        if !options.json {
            println!(
                "running {}: {} px, {} layers, {} effects, {} dabs ({} warmup + {} measured)",
                scenario.name,
                scenario.pixels,
                scenario.layers,
                scenario.effects,
                scenario.dabs,
                options.warmup_frames,
                options.measured_frames
            );
        }
        results.push(run_scenario(&mut engine, &options, scenario)?);
    }

    let report = Report {
        schema_version: 1,
        app_version: env!("CARGO_PKG_VERSION"),
        revision: revision(),
        gpu: engine.gpu_name.clone(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        warmup_frames: options.warmup_frames,
        measured_frames: options.measured_frames,
        fps_budget: options.fps_budget,
        budget_ms: 1000.0 / options.fps_budget,
        results,
    };
    if options.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report);
    }
    Ok(())
}

fn run_scenario(
    engine: &mut Engine,
    options: &Options,
    scenario: Scenario,
) -> Result<ScenarioResult> {
    let (spokes, pixels_per_spoke) = geometry_for(scenario.pixels);
    let mut inputs = make_inputs(&scenario, spokes, pixels_per_spoke);
    for frame in 0..options.warmup_frames {
        advance_inputs(&mut inputs, frame);
        engine
            .render(&inputs)
            .with_context(|| format!("{} warmup frame {frame}", scenario.name))?;
    }

    let mut samples = Vec::with_capacity(options.measured_frames as usize);
    let mut checksum = 0u64;
    let mut nonzero_bytes = 0usize;
    for frame in 0..options.measured_frames {
        advance_inputs(&mut inputs, options.warmup_frames + frame);
        let started = Instant::now();
        let rgb = engine
            .render(&inputs)
            .with_context(|| format!("{} measured frame {frame}", scenario.name))?;
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
        if frame + 1 == options.measured_frames
            && let Some(rgb) = rgb
        {
            for &byte in rgb {
                checksum = checksum.wrapping_mul(31).wrapping_add(byte as u64);
                nonzero_bytes += usize::from(byte != 0);
            }
        }
    }
    if nonzero_bytes == 0 {
        bail!("{} produced an entirely black final frame", scenario.name);
    }

    let budget_ms = 1000.0 / options.fps_budget;
    let stats = timing_stats(&samples, budget_ms);
    Ok(ScenarioResult {
        name: scenario.name,
        pixels: scenario.pixels,
        spokes,
        pixels_per_spoke,
        layers: scenario.layers,
        effects: scenario.effects,
        dabs: scenario.dabs,
        samples: samples.len(),
        mean_ms: stats.mean,
        min_ms: stats.min,
        p50_ms: stats.p50,
        p95_ms: stats.p95,
        p99_ms: stats.p99,
        max_ms: stats.max,
        stddev_ms: stats.stddev,
        throughput_fps: 1000.0 / stats.mean,
        missed_budget_frames: stats.missed,
        missed_budget_percent: stats.missed as f64 * 100.0 / samples.len() as f64,
        checksum: format!("{checksum:#018x}"),
        nonzero_bytes,
    })
}

/// A demo node-graph: noise + spinning radial waves blended with bass-driven
/// opacity, an LFO on the noise threshold, colorized gradient underneath.
/// End-to-end proof that codegen → pipeline → slab → dispatch works on a real
/// Vulkan device.
fn patch_demo_doc() -> patch::PatchDoc {
    use patch::{Edge, NodeInst, PortRef};
    let node = |id: &str, kind: &str| NodeInst {
        id: id.into(),
        kind: kind.into(),
        ..Default::default()
    };
    let edge = |fnode: &str, fport: &str, tnode: &str, tport: &str| Edge {
        from: PortRef { node: fnode.into(), port: fport.into() },
        to: PortRef { node: tnode.into(), port: tport.into() },
    };
    patch::PatchDoc {
        name: "Smoke demo".into(),
        nodes: vec![
            node("aud", "audio"),
            node("lfo", "lfo"),
            node("ramp", "gradient"),
            node("tint", "colorize"),
            node("noise", "noise_field"),
            node("waves", "radial_waves"),
            node("spin", "transform"),
            node("mix", "blend"),
            node("mix2", "blend"),
            // Raw touch: one synthetic finger is fed below, so the TOUCH
            // uniform (binding 10) is read on the real pipeline.
            node("glow", "touch_glow"),
            node("mix3", "blend"),
            // A Still image carrying its own picture (media cell 1).
            node("img", "image_in"),
            node("pic", "texture_sample"),
            node("mix4", "blend"),
            // Round 4: a coordinate through a palette, last frame fed back
            // through the spinning Transform, and a Clip (media cell 2) whose
            // sheet is the same solid picture.
            node("co", "coordinate"),
            node("pal", "palette"),
            node("fb", "feedback"),
            node("fbspin", "transform"),
            node("mix5", "blend"),
            node("mix6", "blend"),
            node("clip", "clip"),
            node("frame", "texture_sample"),
            node("mix7", "blend"),
            // Round 5: the waves rendered to a texture (grid passes before
            // main, binding 11), blurred, trailed and sampled back.
            node("rt", "render_texture"),
            node("blur", "texture_blur"),
            node("trails", "texture_trails"),
            node("grid", "texture_sample"),
            node("mix8", "blend"),
            node("out", "output"),
            // Last, so the shown shader's node indices hold: a Debug tap
            // at Full detail on what reaches the Output.
            NodeInst {
                params: [("detail".to_string(), 1.0)].into(),
                ..node("tap", "debug")
            },
        ],
        edges: vec![
            edge("lfo", "out", "noise", "threshold"),
            edge("ramp", "out", "tint", "in"),
            edge("tint", "out", "mix2", "base"),
            edge("noise", "out", "mix", "base"),
            edge("waves", "out", "spin", "in"),
            edge("spin", "out", "mix", "over"),
            edge("aud", "bass", "mix", "opacity"),
            edge("mix", "out", "mix2", "over"),
            edge("mix2", "out", "mix3", "base"),
            edge("glow", "out", "mix3", "over"),
            edge("mix3", "out", "mix4", "base"),
            edge("img", "tex", "pic", "tex"),
            edge("pic", "out", "mix4", "over"),
            edge("co", "out", "pal", "in"),
            edge("fb", "out", "fbspin", "in"),
            edge("fbspin", "out", "mix5", "base"),
            edge("mix4", "out", "mix5", "over"),
            edge("mix5", "out", "mix6", "base"),
            edge("pal", "out", "mix6", "over"),
            edge("clip", "tex", "frame", "tex"),
            edge("mix6", "out", "mix7", "base"),
            edge("frame", "out", "mix7", "over"),
            edge("waves", "out", "rt", "in"),
            edge("rt", "tex", "blur", "tex"),
            edge("blur", "tex", "trails", "tex"),
            edge("trails", "tex", "grid", "tex"),
            edge("mix7", "out", "mix8", "base"),
            edge("grid", "out", "mix8", "over"),
            edge("mix8", "out", "out", "in"),
            edge("mix8", "out", "tap", "in"),
        ],
        ..Default::default()
    }
}

/// A small solid-color PNG as a data URL, for the demo's Still image.
fn demo_image() -> String {
    use base64::Engine as _;
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 120, 0, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode demo image");
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    )
}

fn run_patch_demo(engine: &mut Engine, options: &Options) -> Result<()> {
    let mut doc = patch_demo_doc();
    for id in ["img", "clip"] {
        if let Some(n) = doc.nodes.iter_mut().find(|n| n.id == id) {
            n.media = Some(demo_image());
        }
    }
    let prog = patch::codegen::compile(&doc).map_err(|e| anyhow::anyhow!(e))?;
    anyhow::ensure!(prog.grid_passes.len() == 5, "render, blur ×2, trails ×2");
    let shader = empyrean_gate_lib::engine::PatchShader::main(&prog);
    engine
        .set_patch_shader(Some(&shader))
        .context("patch pipeline build")?;
    let images: Vec<(u32, Vec<u8>)> = prog
        .images
        .iter()
        .map(|&(n, slot)| {
            let rgba = patch::media::decode(prog.doc.nodes[n].media.as_deref().unwrap_or(""))
                .map_err(|e| anyhow::anyhow!(e))?;
            Ok((slot, rgba))
        })
        .collect::<Result<_>>()?;
    let image_mask = engine.set_patch_images(&images);
    anyhow::ensure!(image_mask == 0b110, "demo image and clip load into cells 1 and 2");
    let preview = empyrean_gate_lib::engine::PatchShader::preview(&prog);
    anyhow::ensure!(prog.full_keys() == ["tap"], "the Debug tap is at Full detail");
    let mut rt = patch::eval::Runtime::new(prog);

    let pixels = 24_192;
    let (spokes, pixels_per_spoke) = geometry_for(pixels);
    engine.ensure_capacity(pixels);
    let scenario = Scenario {
        name: "patch-demo".into(),
        pixels,
        layers: 0,
        effects: 0,
        dabs: 0,
        video_only: false,
    };
    let mut inputs = make_inputs(&scenario, spokes, pixels_per_spoke);
    inputs.touches = vec![empyrean_patch::abi::GpuTouch {
        angle: 1.0,
        radius: 0.6,
        age: 0.5,
        released: -1.0,
        hue: 0.6,
        saturation: 0.9,
        brightness: 1.0,
        ..Default::default()
    }];
    inputs.globals.touch_count = 1;
    inputs.globals.image_mask = image_mask;

    let mut nonzero = 0usize;
    let mut checksum = 0u64;
    for frame in 0..(options.warmup_frames + options.measured_frames) {
        advance_inputs(&mut inputs, frame);
        let slab = rt.eval(&patch::eval::EvalInputs {
            dt: 1.0 / 60.0,
            master_speed: 1.0,
            master_brightness: 1.0,
            master_hue: 0.0,
            master_hue_amount: 0.0,
            audio: &inputs.audio,
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            shake: 0.0,
            effect_seq: 0,
            dj_link: patch::eval::DjLinkInputs::default(),
            touch: &empyrean_patch::touch::NO_TOUCH,
            drift: Default::default(),
        });
        inputs.patch_params = Some(slab.to_vec());
        if let Some(rgb) = engine
            .render(&inputs)
            .with_context(|| format!("patch demo frame {frame}"))?
        {
            nonzero = rgb.iter().filter(|byte| **byte != 0).count();
            checksum = rgb
                .iter()
                .fold(0u64, |acc, byte| acc.wrapping_mul(31).wrapping_add(*byte as u64));
        }
    }
    if nonzero == 0 {
        bail!("patch demo rendered an entirely black final frame");
    }
    println!("patch demo OK: {nonzero} nonzero bytes, checksum {checksum:#018x}");
    debug_taps_demo(&preview, &images, &inputs, spokes, pixels_per_spoke)?;

    // The frame loop's way: build the pipelines on another thread while this
    // one keeps rendering the installed patch, then swap between frames.
    let compiler = engine.patch_compiler();
    let started = Instant::now();
    let build = std::thread::spawn(move || compiler.build(&shader));
    let mut frames_meanwhile = 0u32;
    let mut worst_ms = 0f64;
    while !build.is_finished() {
        let frame = Instant::now();
        engine.render(&inputs).context("frame during a background build")?;
        worst_ms = worst_ms.max(frame.elapsed().as_secs_f64() * 1000.0);
        frames_meanwhile += 1;
    }
    let build_ms = started.elapsed().as_secs_f64() * 1000.0;
    let built = build
        .join()
        .map_err(|_| anyhow::anyhow!("background build panicked"))?
        .context("background patch pipeline build")?;
    engine.install_patch(built).context("install the background build")?;
    let rgb = engine.render(&inputs)?;
    anyhow::ensure!(
        rgb.is_none_or(|rgb| rgb.iter().any(|byte| *byte != 0)),
        "black frame after the background build was installed"
    );
    println!(
        "background build OK: {build_ms:.1} ms, {frames_meanwhile} frames rendered meanwhile \
         (worst {worst_ms:.2} ms)"
    );
    game_over_patch_check(engine, &inputs)?;
    bad_apple_mapping_check(engine, &inputs)
}

/// A game (DOOM's raster here) covers a patch on air the way it covers the
/// layer stack: fully faded in, every LED is the game's — pure green inside
/// the frame, black outside it — and nothing of the patch shows.
fn game_over_patch_check(engine: &mut Engine, inputs: &FrameInputs) -> Result<()> {
    const GREEN: u32 = 0x00ff00;
    let (width, height) = (320u32, 200u32);
    let mut inputs = inputs.clone();
    inputs.game_cells = Some(vec![GREEN; (width * height) as usize]);
    inputs.globals.game_active = 1;
    inputs.globals.game_mix = 1.0;
    inputs.globals.game_theta = width;
    inputs.globals.game_rings = height;
    inputs.globals.game_style = 1;
    let mut last = None;
    // Ping-pong readback: the second render returns the first game frame.
    for frame in 0..2 {
        last = engine
            .render(&inputs)
            .with_context(|| format!("game over patch frame {frame}"))?
            .map(<[u8]>::to_vec);
        inputs.game_cells = None;
    }
    let rgb = last.context("no frame read back")?;
    let leaked = rgb.chunks_exact(3).filter(|p| p[0] != 0 || p[2] != 0).count();
    let green = rgb.chunks_exact(3).filter(|p| p[1] > 200).count();
    anyhow::ensure!(
        leaked == 0,
        "{leaked} LEDs show the patch through a fully faded-in game"
    );
    anyhow::ensure!(green > 0, "the game frame never reached the LEDs over a patch");
    println!("game over patch OK: {green} LEDs show the game frame");
    Ok(())
}

/// Bad Apple's raster styles (plans/bad-apple.md): a white disc in the middle
/// of the picture is swallowed by the hole when the picture is flat (style 4)
/// and lands on the inner LEDs when it wraps around the hole (style 3).
fn bad_apple_mapping_check(engine: &mut Engine, inputs: &FrameInputs) -> Result<()> {
    use empyrean_gate_lib::badapple::{HEIGHT, WIDTH};
    let (w, h) = (2.0 * 4.0 / 3.0, 2.0);
    let middle: Vec<u32> = (0..WIDTH * HEIGHT)
        .map(|i| {
            let x = ((i % WIDTH) as f32 + 0.5) / WIDTH as f32 - 0.5;
            let y = ((i / WIDTH) as f32 + 0.5) / HEIGHT as f32 - 0.5;
            if (x * w).hypot(y * h) < 0.25 { 0xff_ffff } else { 0 }
        })
        .collect();
    let mut lit = [0usize; 2];
    for (n, style) in [(0, 3u32), (1, 4u32)] {
        let mut inputs = inputs.clone();
        inputs.globals.game_active = 1;
        inputs.globals.game_mix = 1.0;
        inputs.globals.game_theta = WIDTH as u32;
        inputs.globals.game_rings = HEIGHT as u32;
        inputs.globals.game_style = style;
        inputs.game_cells = Some(middle.clone());
        let mut last = None;
        for frame in 0..2 {
            last = engine
                .render(&inputs)
                .with_context(|| format!("bad apple style {style} frame {frame}"))?
                .map(<[u8]>::to_vec);
            inputs.game_cells = None;
        }
        let rgb = last.context("no frame read back")?;
        lit[n] = rgb.chunks_exact(3).filter(|p| p[0] > 200).count();
    }
    anyhow::ensure!(lit[0] > 0, "wrapped Bad Apple: the middle of the picture lit nothing");
    anyhow::ensure!(lit[1] == 0, "flat Bad Apple: {} LEDs lit inside the hole's shadow", lit[1]);
    println!("bad apple mapping OK: the picture's middle lights {} LEDs wrapped, none flat", lit[0]);

    // As a mask (a deck playing it): the scene shows through the picture's
    // light and nowhere else.
    let mut render = |game_mask: u32| -> Result<Vec<u8>> {
        let mut inputs = inputs.clone();
        inputs.globals.game_active = 1;
        inputs.globals.game_mix = 1.0;
        inputs.globals.game_theta = WIDTH as u32;
        inputs.globals.game_rings = HEIGHT as u32;
        inputs.globals.game_style = 3;
        inputs.globals.game_mask = game_mask;
        inputs.game_cells = Some(middle.clone());
        let mut last = None;
        for _ in 0..2 {
            last = engine.render(&inputs).context("bad apple mask")?.map(<[u8]>::to_vec);
            inputs.game_cells = None;
        }
        last.context("no frame read back")
    };
    let picture = render(0)?;
    let masked = render(1)?;
    let leds = |rgb: &[u8]| rgb.chunks_exact(3).map(|p| p.to_vec()).collect::<Vec<_>>();
    let (picture, masked) = (leds(&picture), leds(&masked));
    let through = masked.iter().filter(|p| p.iter().any(|&c| c > 8)).count();
    let leaked = picture
        .iter()
        .zip(&masked)
        .filter(|(pic, out)| pic[0] < 8 && out.iter().any(|&c| c > 8))
        .count();
    anyhow::ensure!(through > 0, "Bad Apple mask: no scene showed through the picture");
    anyhow::ensure!(leaked == 0, "Bad Apple mask: {leaked} LEDs lit where the picture is black");
    println!("bad apple mask OK: the scene shows on {through} LEDs, none in the shadows");
    Ok(())
}

/// The thumbnail bus's way with a Debug tap at Full detail: its own engine
/// renders the preview module at a mini's pixel count, then the taps at the
/// show's, reading the textures that frame rendered.
fn debug_taps_demo(
    preview: &empyrean_gate_lib::engine::PatchShader,
    images: &[(u32, Vec<u8>)],
    inputs: &FrameInputs,
    spokes: u32,
    pixels: u32,
) -> Result<()> {
    let mini = patch::codegen::MINI_PIXELS;
    let mut bus = Engine::new(spokes * mini).context("thumbnail engine")?;
    bus.set_patch_shader(Some(preview))
        .context("preview pipelines with the taps")?;
    bus.set_patch_images(images);
    let mut minis = inputs.clone();
    minis.globals.pixels = mini;
    let mut cell = None;
    for frame in 0..3 {
        bus.render(&minis)
            .with_context(|| format!("thumbnail frame {frame}"))?;
        if let Some(rgb) = bus
            .render_taps(&inputs.globals, 1)
            .with_context(|| format!("debug taps frame {frame}"))?
        {
            cell = Some(rgb.to_vec());
        }
    }
    let cell = cell.context("the taps never read back")?;
    anyhow::ensure!(
        cell.len() == (spokes * pixels * 3) as usize,
        "a Full detail cell is the whole frame"
    );
    // Finer than a mini: more different LEDs along a spoke than a mini has
    // samples.
    let mut along: Vec<&[u8]> = cell[..(pixels * 3) as usize].chunks(3).collect();
    along.dedup();
    anyhow::ensure!(
        along.len() > mini as usize,
        "only {} different LEDs along spoke 0",
        along.len()
    );
    println!(
        "debug taps OK: {} bytes, {} different LEDs along spoke 0",
        cell.len(),
        along.len()
    );
    Ok(())
}

fn scenarios(options: &Options) -> Result<Vec<Scenario>> {
    if options.suite {
        if options.pixels != Options::default().pixels
            || options.layers != Options::default().layers
            || options.effects != 0
            || options.dabs != 0
        {
            bail!("--suite cannot be combined with --pixels/--layers/--effects/--dabs");
        }
        Ok(vec![
            Scenario {
                name: "installed-default".into(),
                pixels: 24_192,
                layers: 4,
                effects: 0,
                dabs: 0,
                video_only: false,
            },
            Scenario {
                name: "installed-heavy".into(),
                pixels: 24_192,
                layers: LayerKind::ALL.len(),
                effects: 16,
                dabs: 128,
                video_only: false,
            },
            Scenario {
                name: "headroom-70k-heavy".into(),
                pixels: 70_000,
                layers: LayerKind::ALL.len(),
                effects: 16,
                dabs: 128,
                video_only: false,
            },
            Scenario {
                name: "video-only".into(),
                pixels: 24_192,
                layers: 1,
                effects: 0,
                dabs: 0,
                video_only: true,
            },
        ])
    } else {
        validate_workload(
            options.pixels,
            options.layers,
            options.effects,
            options.dabs,
        )?;
        Ok(vec![Scenario {
            name: "custom".into(),
            pixels: options.pixels,
            layers: options.layers,
            effects: options.effects,
            dabs: options.dabs,
            video_only: false,
        }])
    }
}

fn make_inputs(scenario: &Scenario, spokes: u32, pixels: u32) -> FrameInputs {
    let cfg = AppConfig::default();
    let mut layers: Vec<_> = if scenario.video_only {
        vec![LayerCfg {
            kind: LayerKind::Video,
            hue_range: 1.0,
            param_a: 1.0,
            param_b: 0.0,
            param_c: 0.5,
            param_d: 0.5,
            ..Default::default()
        }
        .to_gpu(0.0, 0)]
    } else {
        cfg.layers.iter().map(|layer| layer.to_gpu(0.0, 0)).collect()
    };
    while layers.len() < scenario.layers {
        let kind = LayerKind::ALL[layers.len() % LayerKind::ALL.len()];
        layers.push(
            LayerCfg {
                kind,
                ..Default::default()
            }
            .to_gpu(0.0, 0),
        );
    }
    layers.truncate(scenario.layers);
    let has_video = layers
        .iter()
        .any(|layer| layer.kind == LayerKind::Video.gpu_id());

    let effects: Vec<GpuEffect> = (0..scenario.effects)
        .map(|i| GpuEffect {
            kind: (i % 4) as u32,
            age: 0.2,
            duration: 1.5,
            angle: i as f32 * 0.37,
            radius: 0.25 + (i % 4) as f32 * 0.2,
            intensity: 1.0,
            hue: (i as f32 * 0.11) % 1.0,
            ..Default::default()
        })
        .collect();
    let dabs: Vec<GpuDab> = (0..scenario.dabs)
        .map(|i| GpuDab {
            kind: (i % 7) as u32,
            age: (i % 10) as f32 / 20.0,
            angle: i as f32 * 0.19,
            radius: 0.15 + (i % 17) as f32 / 22.0,
            hue: (i as f32 * 0.07) % 1.0,
            size: 0.12,
            intensity: 1.0,
            dir: i as f32 * 0.13,
            saturation: 0.85,
            brightness: 1.0,
            ..Default::default()
        })
        .collect();
    let mut scope = vec![0.0; SCOPE_FLOATS * MAX_AUDIO_SOURCES];
    for (i, value) in scope.iter_mut().enumerate() {
        *value = (i as f32 * 0.071).sin() * 0.7;
    }
    let mut audio = [AudioUniform::default(); MAX_AUDIO_SOURCES];
    for (i, slot) in audio.iter_mut().enumerate() {
        *slot = AudioUniform {
            level: 0.6,
            bass: 0.7,
            mid: 0.4,
            treble: 0.5,
            onset: 0.8,
            beat_phase: 0.3,
            bpm: 128.0 + i as f32,
            bass_att: 0.5,
            mid_att: 0.4,
            treble_att: 0.4,
            ..Default::default()
        };
    }
    FrameInputs {
        globals: Globals {
            spokes,
            pixels,
            layer_count: layers.len() as u32,
            effect_count: effects.len() as u32,
            dt: 1.0 / 60.0,
            master: 1.0,
            inner_over_outer: {
                let g = empyrean_gate_lib::config::GeometryConfig::default();
                g.inner_radius_ft / g.outer_radius_ft
            },
            dab_count: dabs.len() as u32,
            video_width: if has_video { BENCH_VIDEO_DIMENSION } else { 0 },
            video_height: if has_video { BENCH_VIDEO_DIMENSION } else { 0 },
            video_active: u32::from(has_video),
            ..Default::default()
        },
        audio,
        layers,
        effects,
        dabs,
        touches: Vec::new(),
        scope,
        video_upload: has_video.then(benchmark_video_frame),
        patch_params: None,
        game_cells: None,
    }
}

fn benchmark_video_frame() -> Vec<u8> {
    let mut rgba = Vec::with_capacity((BENCH_VIDEO_DIMENSION * BENCH_VIDEO_DIMENSION * 4) as usize);
    for y in 0..BENCH_VIDEO_DIMENSION {
        for x in 0..BENCH_VIDEO_DIMENSION {
            rgba.extend_from_slice(&[
                (x * 255 / (BENCH_VIDEO_DIMENSION - 1)) as u8,
                (y * 255 / (BENCH_VIDEO_DIMENSION - 1)) as u8,
                ((x ^ y) * 255 / (BENCH_VIDEO_DIMENSION - 1)) as u8,
                255,
            ]);
        }
    }
    rgba
}

/// One frame of beat at 128 BPM and 60 fps: the step a layer sees between two
/// consecutive frames.
const SEAM_STEP: f32 = 128.0 / 60.0 / 60.0;

/// Probes (by printed name) whose jump on the beat *is* the look, with the
/// reason. Everything else must change no more a frame either side of the beat
/// wrap than a frame either side of mid-beat (plans/beat-phase-lock.md). Empty
/// on purpose: a beat hit can rise over a couple of frames (`beat_hit` in
/// gate.wgsl) and still land as a hit.
const SEAM_ATTACKS: &[(&str, &str)] = &[];

/// Render each layer kind alone, one frame either side of the beat wrap and,
/// as a control, one frame either side of mid-beat. A layer whose wrap step is
/// far bigger than its ordinary per-frame motion pops on every beat, and any
/// jitter in the beat clock near the wrap turns that pop into a flicker.
fn seam_check(engine: &mut Engine, pixels: u32) -> Result<()> {
    engine.ensure_capacity(pixels);
    let (spokes, pixels_per_spoke) = geometry_for(pixels);
    let base = make_inputs(
        &Scenario {
            name: "seam".into(),
            pixels,
            layers: 1,
            effects: 0,
            dabs: 0,
            video_only: false,
        },
        spokes,
        pixels_per_spoke,
    );
    let mut failures = Vec::new();
    println!("beat-wrap seams (mean |delta| per channel, 0-255; wrap vs mid-beat):");
    // Each layer kind alone, then the DJ Link overlay over an empty stack.
    let probes = LayerKind::ALL
        .into_iter()
        .filter(|&kind| kind != LayerKind::Video) // needs a live frame; no beat
        .map(Some)
        .chain([None]);
    for kind in probes {
        let mut inputs = base.clone();
        let name = match kind {
            Some(kind) => {
                inputs.layers = vec![
                    LayerCfg {
                        kind,
                        ..Default::default()
                    }
                    .to_gpu(0.3, 0),
                ];
                inputs.globals.layer_count = 1;
                format!("{kind:?}")
            }
            None => {
                inputs.layers.clear();
                inputs.globals.layer_count = 0;
                inputs.globals.dj_link_visual_active = 1;
                "DJ Link overlay".to_owned()
            }
        };
        let mut probe = |phase: f32| -> Result<Vec<u8>> {
            for audio in &mut inputs.audio {
                audio.beat_phase = phase.rem_euclid(1.0);
                audio.bpm_conf = 1.0;
            }
            // The output is read back a frame late; render until it settles.
            let mut last = None;
            for _ in 0..4 {
                if let Some(rgb) = engine.render(&inputs)? {
                    last = Some(rgb.to_vec());
                }
            }
            last.context("engine produced no frame")
        };
        let half = SEAM_STEP * 0.5;
        let wrap = mean_abs_diff(&probe(1.0 - half)?, &probe(half)?);
        let mid = mean_abs_diff(&probe(0.5 - half)?, &probe(0.5 + half)?);
        let seam = wrap > mid * 4.0 + 1.0;
        let allowed = SEAM_ATTACKS.iter().find(|(k, _)| *k == name);
        let verdict = match (seam, allowed) {
            (false, None) => "ok".to_owned(),
            (true, Some((_, why))) => format!("attack, allowed: {why}"),
            (true, None) => {
                failures.push(format!(
                    "{name} jumps at the beat wrap ({wrap:.2} vs {mid:.2} mid-beat)"
                ));
                "SEAM".to_owned()
            }
            (false, Some(_)) => {
                failures.push(format!(
                    "{name} is listed in SEAM_ATTACKS but no longer jumps at the wrap"
                ));
                "stale allowlist entry".to_owned()
            }
        };
        println!("  {name:<16} wrap {wrap:6.2}  mid {mid:6.2}  {verdict}");
    }
    if !failures.is_empty() {
        bail!("beat-wrap seam check failed:\n  {}", failures.join("\n  "));
    }
    println!("beat-wrap seams OK");
    Ok(())
}

/// Frames (at 60 fps) at which a stack and its patch are compared: just up,
/// a few seconds in, and after their phases have run a while.
const STACK_CHECK_FRAMES: [u32; 3] = [30, 240, 900];

/// Mean per-channel difference (0-255) a converted stack may show against the
/// layer stack at any checked frame: half a code value. The first run
/// (plans/live-patches-and-ai.md, step 2f) measured 0.09 at worst, Entheos'
/// bass term, which the converter leaves out.
const STACK_TOLERANCE: f64 = 0.5;

/// Every scene study and the default stack, rendered through the layer stack
/// and as the patch `stack::to_patch` makes of it, from the same inputs. The
/// walk is off on both sides (it is random), so what is compared is each
/// layer at its sliders, its phase, and its audio couplings.
fn stack_patch_check(engine: &mut Engine, pixels: u32) -> Result<()> {
    use empyrean_patch::stack::{Stack, to_patch};
    engine.ensure_capacity(pixels);
    let (spokes, pixels_per_spoke) = geometry_for(pixels);
    let cfg = AppConfig::default();
    let default_stack = Stack {
        name: "Default stack".into(),
        layers: cfg.layers.clone(),
        master_speed: cfg.render.master_speed,
        walk_enabled: cfg.render.walk_enabled,
        walk_layers: cfg.render.walk_layers,
        walk_min_layers: cfg.render.walk_min_layers,
        walk_speed: cfg.render.walk_speed,
        walk_depth: cfg.render.walk_depth,
    };
    let stacks = std::iter::once(default_stack)
        .chain(empyrean_patch::presets::scenes().iter().map(|s| s.stack()));

    println!(
        "stack vs patch (mean |delta| per channel, 0-255, at frames {STACK_CHECK_FRAMES:?}):"
    );
    let mut failures = Vec::new();
    for mut stack in stacks {
        // The walk wanders at random; the layer walk fades layers in and out.
        stack.walk_layers = false;
        let mut doc = to_patch(&stack).doc;
        doc.name = stack.name.clone();
        let base = make_inputs(
            &Scenario {
                name: stack.name.clone(),
                pixels,
                layers: 0,
                effects: 0,
                dabs: 0,
                video_only: false,
            },
            spokes,
            pixels_per_spoke,
        );
        let has_video = stack
            .layers
            .iter()
            .any(|l| l.enabled && l.kind == LayerKind::Video);
        let mut base = base;
        if has_video {
            base.globals.video_width = BENCH_VIDEO_DIMENSION;
            base.globals.video_height = BENCH_VIDEO_DIMENSION;
            base.globals.video_active = 1;
        }

        let stack_frames = render_stack_frames(engine, &stack, &base, has_video)?;
        let patch_frames = render_patch_frames(engine, &doc, &base, has_video)?;
        let diffs: Vec<f64> = stack_frames
            .iter()
            .zip(&patch_frames)
            .map(|(a, b)| mean_abs_diff(a, b))
            .collect();
        let worst = diffs.iter().copied().fold(0.0, f64::max);
        let verdict = if worst <= STACK_TOLERANCE {
            "ok"
        } else {
            failures.push(format!("{} differs by {worst:.2}", stack.name));
            "DIFFERS"
        };
        let shown: Vec<String> = diffs.iter().map(|d| format!("{d:6.2}")).collect();
        // A black frame on both sides would compare equal: show the levels.
        let level = |frames: &[Vec<u8>]| {
            frames.iter().map(|f| mean_abs_diff(f, &vec![0; f.len()])).sum::<f64>()
                / frames.len().max(1) as f64
        };
        println!(
            "  {:<32} {}  (levels {:5.1} / {:5.1})  {verdict}",
            stack.name,
            shown.join(" "),
            level(&stack_frames),
            level(&patch_frames)
        );
    }
    engine
        .set_patch_shader(None)
        .context("clear the patch pipeline")?;
    if !failures.is_empty() {
        bail!(
            "stack vs patch check failed (tolerance {STACK_TOLERANCE}):\n  {}",
            failures.join("\n  ")
        );
    }
    println!("stack vs patch OK");
    Ok(())
}

/// The frames `STACK_CHECK_FRAMES` picks out, keeping the time, beat and
/// video the same for both renders.
fn advance_check_inputs(inputs: &mut FrameInputs, frame: u32, has_video: bool) {
    let time = frame as f32 / 60.0;
    inputs.globals.time = time;
    inputs.video_upload = (has_video && frame == 0).then(benchmark_video_frame);
    for (i, audio) in inputs.audio.iter_mut().enumerate() {
        audio.beat_phase = (time * audio.bpm / 60.0 + i as f32 * 0.17).fract();
    }
}

/// Read the frame back: the output lags a frame, so render once more.
fn settled_frame(engine: &mut Engine, inputs: &FrameInputs) -> Result<Vec<u8>> {
    let mut last = None;
    for _ in 0..2 {
        if let Some(rgb) = engine.render(inputs)? {
            last = Some(rgb.to_vec());
        }
    }
    last.context("engine produced no frame")
}

/// The layer stack as the frame loop renders it with the walk off: each
/// enabled layer at its sliders, phase integrated as `engine/mod.rs` does.
fn render_stack_frames(
    engine: &mut Engine,
    stack: &empyrean_patch::stack::Stack,
    base: &FrameInputs,
    has_video: bool,
) -> Result<Vec<Vec<u8>>> {
    engine
        .set_patch_shader(None)
        .context("clear the patch pipeline")?;
    let mut inputs = base.clone();
    let layers: Vec<LayerCfg> = stack
        .layers
        .iter()
        .filter(|l| l.enabled)
        .map(|l| walk_centre(stack, l))
        .collect();
    let mut phases = vec![0f64; layers.len()];
    let dt = 1.0 / 60.0;
    let last = *STACK_CHECK_FRAMES.last().unwrap();
    let mut frames = Vec::new();
    for frame in 0..=last {
        advance_check_inputs(&mut inputs, frame, has_video);
        inputs.layers.clear();
        for (l, phase) in layers.iter().zip(&mut phases) {
            let level = inputs.audio[(l.audio_source as usize).min(MAX_AUDIO_SOURCES - 1)].level;
            *phase += (l.phase_rate(level) * l.speed * stack.master_speed * dt) as f64;
            if let Some(p) = l.phase_period() {
                *phase = phase.rem_euclid(p);
            }
            if l.is_invisible() {
                continue;
            }
            let (gpu_phase, epoch) = l.split_phase(*phase);
            inputs.layers.push(l.to_gpu(gpu_phase, epoch));
        }
        inputs.globals.layer_count = inputs.layers.len() as u32;
        if STACK_CHECK_FRAMES.contains(&frame) {
            frames.push(settled_frame(engine, &inputs)?);
        } else {
            engine.render(&inputs)?;
        }
    }
    Ok(frames)
}

/// A layer as the walk renders it at the centre of its wander: the walk's
/// clamps (`walked_layer` in `engine/mod.rs`) with every offset at zero. On
/// air these hold whenever the walk is on, so a slider saved outside its range
/// (Original Gate's harmonic rings) shows clamped, and the converter clamps
/// it the same way.
fn walk_centre(stack: &empyrean_patch::stack::Stack, l: &LayerCfg) -> LayerCfg {
    let mut out = l.clone();
    if stack.walk_enabled && l.walk_amount * stack.walk_depth > 0.0 {
        out.scale = l.scale.clamp(0.05, 6.0);
        out.hue_range = l.hue_range.clamp(0.0, 1.0);
        out.brightness = l.brightness.clamp(0.0, 2.0);
        out.param_a = l.param_a.clamp(0.0, 1.0);
        out.param_b = l.param_b.clamp(0.0, 1.0);
        out.param_c = l.param_c.clamp(0.0, 1.0);
    }
    out
}

/// The converted patch, evaluated with drift off (knobs at their set values).
fn render_patch_frames(
    engine: &mut Engine,
    doc: &patch::PatchDoc,
    base: &FrameInputs,
    has_video: bool,
) -> Result<Vec<Vec<u8>>> {
    let prog = patch::codegen::compile(doc)
        .map_err(|e| anyhow::anyhow!("{}: {e}", doc.name))?;
    let shader = empyrean_gate_lib::engine::PatchShader::main(&prog);
    engine
        .set_patch_shader(Some(&shader))
        .with_context(|| format!("{}: patch pipeline build", doc.name))?;
    let mut rt = patch::eval::Runtime::new(prog);
    let mut inputs = base.clone();
    inputs.layers.clear();
    inputs.globals.layer_count = 0;
    let last = *STACK_CHECK_FRAMES.last().unwrap();
    let mut frames = Vec::new();
    for frame in 0..=last {
        advance_check_inputs(&mut inputs, frame, has_video);
        let slab = rt.eval(&patch::eval::EvalInputs {
            dt: 1.0 / 60.0,
            master_speed: 1.0,
            master_brightness: 1.0,
            master_hue: 0.0,
            master_hue_amount: 0.0,
            audio: &inputs.audio,
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            shake: 0.0,
            effect_seq: 0,
            dj_link: patch::eval::DjLinkInputs::default(),
            touch: &empyrean_patch::touch::NO_TOUCH,
            drift: Default::default(),
        });
        inputs.patch_params = Some(slab.to_vec());
        if STACK_CHECK_FRAMES.contains(&frame) {
            frames.push(settled_frame(engine, &inputs)?);
        } else {
            engine.render(&inputs)?;
        }
    }
    Ok(frames)
}

fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    let total: u64 = a.iter().zip(b).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
    total as f64 / a.len().max(1) as f64
}

fn advance_inputs(inputs: &mut FrameInputs, frame: u32) {
    // A live source uploads only on a new browser frame. Seed the GPU on the first
    // warmup frame, then benchmark steady-state sampling rather than PCIe traffic.
    if frame > 0 {
        inputs.video_upload = None;
    }
    let time = frame as f32 / 60.0;
    inputs.globals.time = time;
    for (i, layer) in inputs.layers.iter_mut().enumerate() {
        layer.phase = time * (0.7 + i as f32 * 0.03);
    }
    for effect in &mut inputs.effects {
        effect.age = (effect.age + 1.0 / 60.0) % effect.duration.max(0.001);
    }
    for dab in &mut inputs.dabs {
        dab.age = (dab.age + 1.0 / 120.0) % 0.95;
    }
    for (i, audio) in inputs.audio.iter_mut().enumerate() {
        audio.beat_phase = (time * audio.bpm / 60.0 + i as f32 * 0.17).fract();
    }
}

fn geometry_for(total_pixels: u32) -> (u32, u32) {
    let max_spokes = total_pixels.min(64);
    let spokes = (1..=max_spokes)
        .rev()
        .find(|candidate| total_pixels.is_multiple_of(*candidate))
        .unwrap_or(1);
    (spokes, total_pixels / spokes)
}

fn timing_stats(samples: &[f64], budget_ms: f64) -> TimingStats {
    assert!(!samples.is_empty());
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    let variance = sorted.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / sorted.len() as f64;
    TimingStats {
        mean,
        min: sorted[0],
        p50: percentile(&sorted, 0.50),
        p95: percentile(&sorted, 0.95),
        p99: percentile(&sorted, 0.99),
        max: *sorted.last().unwrap(),
        stddev: variance.sqrt(),
        missed: sorted.iter().filter(|&&v| v > budget_ms).count(),
    }
}

fn percentile(sorted: &[f64], percentile: f64) -> f64 {
    let index = ((sorted.len() - 1) as f64 * percentile).round() as usize;
    sorted[index]
}

fn parse_options(args: &[String]) -> Result<Options> {
    let mut options = Options::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => options.json = true,
            "--suite" => options.suite = true,
            "--patch" => options.patch = true,
            "--seams" => options.seams = true,
            "--stacks" => options.stacks = true,
            "--warmup" => options.warmup_frames = parse_next(args, &mut i, "--warmup")?,
            "--frames" => options.measured_frames = parse_next(args, &mut i, "--frames")?,
            "--fps-budget" => options.fps_budget = parse_next(args, &mut i, "--fps-budget")?,
            "--pixels" => options.pixels = parse_next(args, &mut i, "--pixels")?,
            "--layers" => options.layers = parse_next(args, &mut i, "--layers")?,
            "--effects" => options.effects = parse_next(args, &mut i, "--effects")?,
            "--dabs" => options.dabs = parse_next(args, &mut i, "--dabs")?,
            unknown => bail!("unknown argument `{unknown}` (try --help)"),
        }
        i += 1;
    }
    if options.warmup_frames == 0 {
        bail!("--warmup must be at least 1 so the ping-pong pipeline is primed");
    }
    if options.measured_frames == 0 {
        bail!("--frames must be at least 1");
    }
    if !options.fps_budget.is_finite() || options.fps_budget <= 0.0 {
        bail!("--fps-budget must be a positive finite number");
    }
    Ok(options)
}

fn revision() -> String {
    if let Ok(value) = std::env::var("EMPYREAN_BENCH_REVISION") {
        return value;
    }
    std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn parse_next<T: std::str::FromStr>(args: &[String], index: &mut usize, flag: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    *index += 1;
    let value = args
        .get(*index)
        .with_context(|| format!("{flag} requires a value"))?;
    value
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid value for {flag}: `{value}` ({e})"))
}

fn validate_workload(pixels: u32, layers: usize, effects: usize, dabs: usize) -> Result<()> {
    if !(1..=MAX_BENCH_PIXELS).contains(&pixels) {
        bail!("--pixels must be between 1 and {MAX_BENCH_PIXELS}");
    }
    if layers == 0 || layers > MAX_LAYERS {
        bail!("--layers must be between 1 and {MAX_LAYERS}");
    }
    if effects > MAX_EFFECTS {
        bail!("--effects must be at most {MAX_EFFECTS}");
    }
    if dabs > MAX_DABS {
        bail!("--dabs must be at most {MAX_DABS}");
    }
    Ok(())
}

fn print_report(report: &Report) {
    println!(
        "\nengine benchmark (budget {:.2} ms @ {:.1} fps)",
        report.budget_ms, report.fps_budget
    );
    println!(
        "scenario                 pixels layers fx dabs   mean    p50    p95    p99    max  misses"
    );
    for result in &report.results {
        println!(
            "{:<24} {:>6} {:>6} {:>2} {:>4} {:>6.2} {:>6.2} {:>6.2} {:>6.2} {:>6.2} {:>4}/{:<4}",
            result.name,
            result.pixels,
            result.layers,
            result.effects,
            result.dabs,
            result.mean_ms,
            result.p50_ms,
            result.p95_ms,
            result.p99_ms,
            result.max_ms,
            result.missed_budget_frames,
            result.samples
        );
    }
    println!("engine benchmark OK");
}

fn print_help() {
    println!(
        "Engine correctness smoke test and GPU benchmark.\n\n\
Usage: engine-smoke [OPTIONS]\n\n\
  --suite              Run 24,192-pixel installed and 70k headroom scenarios\n\
  --patch              Render the node-graph patch demo (codegen end-to-end)\n\
  --seams              Only check every layer for a jump at the beat wrap\n\
                       (the plain no-argument run checks it too)\n\
  --stacks             Render every scene study and the default stack as\n\
                       layers and as the patch each converts to, and diff\n\
  --pixels N           Total pixels for a custom scenario (max 500000)\n\
  --layers N           Active layers (1..24)\n\
  --effects N          Concurrent effects (0..32)\n\
  --dabs N             Concurrent drawing dabs (0..512)\n\
  --warmup N           Unmeasured warmup frames (default 30)\n\
  --frames N           Measured frames (default 120)\n\
  --fps-budget N       Deadline used for missed-frame telemetry (default 60)\n\
  --json               Print a versioned JSON report\n\
  -h, --help           Print this help\n\n\
Examples:\n\
  engine-smoke\n\
  engine-smoke --pixels 70000 --layers 20 --effects 16 --dabs 128\n\
  engine-smoke --suite --warmup 120 --frames 600 --json"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_custom_workload() {
        let parsed = parse_options(&args(&[
            "--pixels",
            "70000",
            "--layers",
            "19",
            "--effects",
            "16",
            "--dabs",
            "128",
            "--warmup",
            "10",
            "--frames",
            "20",
            "--fps-budget",
            "120",
            "--json",
        ]))
        .unwrap();
        assert_eq!(parsed.pixels, 70_000);
        assert_eq!(parsed.layers, 19);
        assert_eq!(parsed.effects, 16);
        assert_eq!(parsed.dabs, 128);
        assert_eq!(parsed.warmup_frames, 10);
        assert_eq!(parsed.measured_frames, 20);
        assert_eq!(parsed.fps_budget, 120.0);
        assert!(parsed.json);
    }

    #[test]
    fn caps_pixel_workloads_at_500k() {
        let options = parse_options(&args(&["--pixels", "500001"])).unwrap();
        assert!(scenarios(&options).is_err());
    }

    #[test]
    fn heavy_suite_exercises_the_video_layer() {
        let options = Options {
            suite: true,
            ..Default::default()
        };
        let heavy = scenarios(&options).unwrap().remove(1);
        assert_eq!(heavy.layers, LayerKind::ALL.len());

        let inputs = make_inputs(&heavy, 64, 378);
        assert_eq!(inputs.globals.video_active, 1);
        assert_eq!(inputs.globals.video_width, BENCH_VIDEO_DIMENSION);
        assert_eq!(inputs.video_upload.unwrap().len(), 96 * 96 * 4);
    }

    #[test]
    fn rejects_unprimed_measurement() {
        assert!(parse_options(&args(&["--warmup", "0"])).is_err());
    }

    #[test]
    fn geometry_preserves_exact_pixel_count() {
        for pixels in [24_192, 70_000, 500_000] {
            let (spokes, pixels_per_spoke) = geometry_for(pixels);
            assert!(spokes <= 64);
            assert_eq!(spokes * pixels_per_spoke, pixels);
        }
    }

    #[test]
    fn statistics_report_percentiles_and_deadlines() {
        let stats = timing_stats(&[1.0, 2.0, 3.0, 4.0, 20.0], 4.0);
        assert_eq!(stats.min, 1.0);
        assert_eq!(stats.p50, 3.0);
        assert_eq!(stats.p95, 20.0);
        assert_eq!(stats.p99, 20.0);
        assert_eq!(stats.max, 20.0);
        assert_eq!(stats.missed, 1);
    }
}
