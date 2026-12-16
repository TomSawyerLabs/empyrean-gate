//! The GPU engine and the frame-generation loop — the primary feature of this app.
//! Runs on a dedicated OS thread, fully independent of any UI.
//!
//! wgpu locked to the Vulkan backend, deliberately: no fallbacks, just a clear error
//! surfaced to every client when Vulkan is unavailable.
//!
//! Readback uses two staging buffers in ping-pong: while the GPU computes frame N,
//! the CPU maps and distributes frame N-1 (sACN + preview). One frame of latency,
//! zero pipeline stalls.

use crate::layers::{
    GpuDab, GpuEffect, GpuLayer, MAX_AUDIO_SOURCES, MAX_DABS, MAX_EFFECTS, MAX_LAYERS,
};
use crate::protocol::{MAX_VIDEO_DIMENSION, ScheduledShowStatus, ServerMsg};
use crate::sacn::SacnSender;
use crate::state::{PreviewFrame, SharedState};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

mod frame_timing;
pub mod minis;
mod patch_build;
mod phase_lock;

// The live video frame lives in media cell 0 (Still images follow it), so it
// must fit in one cell.
const _: () = assert!(MAX_VIDEO_DIMENSION as usize <= empyrean_patch::abi::IMAGE_SIZE);

/// A scene may use every operator-visible layer slot; a true crossfade needs room
/// for one complete outgoing stack and one complete incoming stack at once.
const MAX_RENDER_LAYERS: usize = MAX_LAYERS * 2;

// The uniform records shared by `gate.wgsl` and the patch shader live with
// the patch runtime so its browser build packs exactly the same bytes.
pub use empyrean_patch::abi::{AudioUniform, Globals};

/// Floats per source in the scope storage buffer (256 waveform + 64 spectrum).
pub const SCOPE_FLOATS: usize = 256 + crate::audio::analysis::SPECTRUM_BINS;

#[derive(Clone)]
pub struct FrameInputs {
    pub globals: Globals,
    pub audio: [AudioUniform; MAX_AUDIO_SOURCES],
    pub layers: Vec<GpuLayer>,
    pub effects: Vec<GpuEffect>,
    pub dabs: Vec<GpuDab>,
    /// Raw touches for the patch shader's touch nodes (binding 10).
    pub touches: Vec<empyrean_patch::abi::GpuTouch>,
    /// Per-source waveform + spectrum, flattened (see `SCOPE_FLOATS`).
    pub scope: Vec<f32>,
    /// Present only when a newer browser-decoded frame needs uploading.
    pub video_upload: Option<Vec<u8>>,
    /// The patch parameter slab (see `patch::eval`). `Some` renders with the
    /// compiled patch pipeline instead of the layer stack — the transition
    /// bridge from plans/node-graph.md.
    pub patch_params: Option<Vec<f32>>,
    /// Game grid upload: previous-tick then current-tick packed RGB cells,
    /// concatenated. Present only when the grid changed (tick or injection).
    pub game_cells: Option<Vec<u32>>,
}

#[derive(Clone)]
struct RenderBusSnapshot {
    inputs: FrameInputs,
    /// Phase delta per second for each packed layer in `inputs.layers`.
    layer_phase_rates: Vec<f32>,
    patch_runtime: Option<crate::patch::eval::Runtime>,
    patch_shader: Option<std::sync::Arc<PatchShader>>,
    /// The patch's decoded Still images (media cell, RGBA), shared, so the
    /// crossfade bus can upload them into its own buffers.
    patch_images: std::sync::Arc<Vec<(u32, Vec<u8>)>>,
    master_speed: f32,
}

pub struct Engine {
    /// Unique per engine (see [`PatchCompiler`]).
    id: u64,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    /// gate.wgsl's `game_over`: game mode over a patch on air, which has no
    /// game in its own shader. Runs after the patch whenever a game is on.
    game_over: wgpu::ComputePipeline,
    /// Compiled from a patch's generated WGSL; used instead of `pipeline`
    /// whenever the frame carries `patch_params`.
    patch: Option<PatchPipelines>,
    bind_group_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    /// The patch pipelines' own layout: the patch's bindings (no layer stack
    /// or game grid) plus GRID, so the shared layout stays at the 8 storage
    /// buffers a stage may have.
    patch_layout: wgpu::BindGroupLayout,
    patch_bind_group: wgpu::BindGroup,
    /// The patch's rendered textures (binding 11), sized per patch.
    grid_buf: wgpu::Buffer,
    globals_buf: wgpu::Buffer,
    audio_buf: wgpu::Buffer,
    layers_buf: wgpu::Buffer,
    effects_buf: wgpu::Buffer,
    dabs_buf: wgpu::Buffer,
    scope_buf: wgpu::Buffer,
    video_buf: wgpu::Buffer,
    params_buf: wgpu::Buffer,
    game_buf: wgpu::Buffer,
    touch_buf: wgpu::Buffer,
    out_buf: wgpu::Buffer,
    staging: [wgpu::Buffer; 2],
    /// Submission index of the copy targeting each staging buffer.
    staging_submission: [Option<wgpu::SubmissionIndex>; 2],
    npix: u32,
    frame: u64,
    pub gpu_name: String,
    readback: Vec<u8>,
    /// Made on the first [`Engine::render_taps`], resized as it needs.
    taps: Option<TapBuffers>,
}

/// A compiled patch as an engine runs it: the module, and the grid passes
/// to dispatch before its `main` (see `codegen::Program::grid_passes`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PatchShader {
    pub wgsl: String,
    pub grid_passes: Vec<crate::patch::codegen::GridPass>,
    pub grid_bytes: usize,
    /// The Debug nodes at Full detail (`Program::full_wgsl`), run after
    /// `main` by [`Engine::render_taps`]; empty without any, and always for
    /// the main module.
    pub taps: String,
}

impl PatchShader {
    /// The program's main module.
    pub fn main(prog: &crate::patch::codegen::Program) -> Self {
        Self {
            wgsl: prog.wgsl.clone(),
            grid_passes: prog.grid_passes.clone(),
            grid_bytes: prog.grid_bytes,
            taps: String::new(),
        }
    }

    /// Its preview module, which has the same grid passes, with its Full
    /// detail Debug taps.
    pub fn preview(prog: &crate::patch::codegen::Program) -> Self {
        Self {
            wgsl: prog.preview_wgsl.clone(),
            grid_passes: prog.grid_passes.clone(),
            grid_bytes: prog.grid_bytes,
            taps: prog.full_wgsl.clone(),
        }
    }
}

/// An installed patch: its grid passes (pipeline, cells), then `main`, and
/// the Full detail taps' pipeline when it has one.
#[derive(Clone)]
struct PatchPipelines {
    grids: Vec<(wgpu::ComputePipeline, u32)>,
    main: wgpu::ComputePipeline,
    taps: Option<wgpu::ComputePipeline>,
}

/// What [`Engine::render_taps`] renders into: its own globals (the show's
/// pixel count, not a mini's) and output, read back one call behind like
/// the frame's.
struct TapBuffers {
    globals: wgpu::Buffer,
    out: wgpu::Buffer,
    staging: [wgpu::Buffer; 2],
    staging_submission: [Option<wgpu::SubmissionIndex>; 2],
    bind_group: wgpu::BindGroup,
    /// Pixels across every cell.
    npix: u32,
    calls: u64,
    readback: Vec<u8>,
}

/// Engines are told apart by id: each has its own device, and a pipeline
/// built on one cannot run on another.
static NEXT_ENGINE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// What building patch pipelines for one engine takes, on any thread: its
/// device and patch layout. The engine keeps rendering meanwhile; the result
/// goes to [`Engine::install_patch`]. Cheap to clone.
#[derive(Clone)]
pub struct PatchCompiler {
    engine: u64,
    device: wgpu::Device,
    layout: wgpu::BindGroupLayout,
}

/// A patch's pipelines, built by a [`PatchCompiler`] for its engine and not
/// yet running there. Cloning shares the pipelines.
#[derive(Clone)]
pub struct BuiltPatch {
    engine: u64,
    pipelines: PatchPipelines,
    grid_bytes: usize,
}

impl PatchCompiler {
    /// Compile `shader`'s module and one pipeline per entry point (grid
    /// passes, then `main`). Slow (the driver compiles); the engine this is
    /// for is not touched.
    pub fn build(&self, shader: &PatchShader) -> Result<BuiltPatch> {
        let entries: Vec<&str> = shader
            .grid_passes
            .iter()
            .map(|p| p.entry.as_str())
            .chain(["main"])
            .collect();
        let mut pipelines =
            Engine::build_pipelines(&self.device, &self.layout, "patch", &shader.wgsl, &entries)?;
        let main = pipelines.pop().expect("main is the last entry");
        let grids = pipelines
            .into_iter()
            .zip(&shader.grid_passes)
            .map(|(pipeline, pass)| (pipeline, pass.cells))
            .collect();
        // Only its `main`: the textures are the ones `main`'s grid passes
        // just rendered, not rendered again.
        let taps = if shader.taps.is_empty() {
            None
        } else {
            Some(Engine::build_pipeline(
                &self.device,
                &self.layout,
                "patch debug taps",
                &shader.taps,
            )?)
        };
        Ok(BuiltPatch {
            engine: self.engine,
            pipelines: PatchPipelines { grids, main, taps },
            grid_bytes: shader.grid_bytes,
        })
    }
}

fn shader_source() -> String {
    #[cfg(feature = "shader-hot-reload")]
    {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/engine/shaders/gate.wgsl");
        if let Ok(src) = std::fs::read_to_string(path) {
            return src;
        }
    }
    include_str!("shaders/gate.wgsl").to_string()
}

impl Engine {
    pub fn new(npix: u32) -> Result<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        // Validation/debug layers only on request: the SDK validation layer has been
        // seen to crash inside vkCreateDevice on some drivers (Intel UHD + SDK 1.4.304).
        // Set EMPYREAN_GPU_DEBUG=1 to opt in when debugging GPU issues.
        desc.flags = if std::env::var("EMPYREAN_GPU_DEBUG").is_ok_and(|v| v == "1") {
            wgpu::InstanceFlags::debugging()
        } else {
            wgpu::InstanceFlags::empty()
        };
        let instance = wgpu::Instance::new(desc);

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .context(
            "No Vulkan adapter found. This app requires a working Vulkan driver (no fallback \
             renderer, by design). Install or update your GPU driver and verify with `vulkaninfo`.",
        )?;

        let info = adapter.get_info();
        let gpu_name = format!("{} ({:?})", info.name, info.backend);
        log::info!("using adapter: {gpu_name}");

        log::debug!("requesting device");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("empyrean"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        }))
        .context("Vulkan device creation failed")?;
        log::debug!("device created; allocating buffers");

        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let audio_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("audio"),
            size: (std::mem::size_of::<AudioUniform>() * MAX_AUDIO_SOURCES) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layers_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layers"),
            size: (std::mem::size_of::<GpuLayer>() * MAX_RENDER_LAYERS) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let effects_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("effects"),
            size: (std::mem::size_of::<GpuEffect>() * MAX_EFFECTS) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dabs_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dabs"),
            size: (std::mem::size_of::<GpuDab>() * MAX_DABS) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let scope_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scope"),
            size: (SCOPE_FLOATS * MAX_AUDIO_SOURCES * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let video_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video-rgba"),
            // Cell 0: the live video frame (≤ MAX_VIDEO_DIMENSION²); cells
            // 1..: patch Still images (see empyrean_patch::abi).
            size: empyrean_patch::abi::MEDIA_BUFFER_BYTES as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patch-params"),
            size: (crate::patch::codegen::MAX_SLAB_FLOATS * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Two packed-RGB grid snapshots (previous + current sim tick), sized for
        // the maximum grid so a geometry change never needs a realloc.
        let touch_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("touches"),
            size: (std::mem::size_of::<empyrean_patch::abi::GpuTouch>()
                * empyrean_patch::touch::MAX_TOUCHES) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let game_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("game-cells"),
            size: (GAME_BUFFER_U32S * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (out_buf, staging) = Self::make_pixel_buffers(&device, npix);
        let grid_buf = Self::make_grid_buffer(&device, 0);

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gate"),
            entries: &[
                uniform_entry(0),
                uniform_entry(1),
                storage_entry(2, true),
                storage_entry(3, true),
                storage_entry(4, false),
                storage_entry(5, true),
                storage_entry(6, true),
                storage_entry(7, true),
                storage_entry(8, true),
                storage_entry(9, true),
                // Touches are a uniform: storage buffers are at the
                // default per-stage limit of 8 already.
                uniform_entry(10),
            ],
        });
        let patch_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patch"),
            entries: &[
                uniform_entry(0),
                uniform_entry(1),
                storage_entry(3, true),
                storage_entry(4, false),
                storage_entry(5, true),
                storage_entry(6, true),
                storage_entry(7, true),
                storage_entry(8, true),
                uniform_entry(10),
                storage_entry(11, false),
            ],
        });

        let [pipeline, game_over] = Self::make_pipelines(&device, &bind_group_layout)?;
        let mut engine = Self {
            id: NEXT_ENGINE_ID.fetch_add(1, Ordering::Relaxed),
            bind_group: Self::make_bind_group(
                &device,
                &bind_group_layout,
                &globals_buf,
                &audio_buf,
                &layers_buf,
                &effects_buf,
                &out_buf,
                &dabs_buf,
                &scope_buf,
                &video_buf,
                &params_buf,
                &game_buf,
                &touch_buf,
            ),
            pipeline,
            game_over,
            patch: None,
            patch_bind_group: Self::make_patch_bind_group(
                &device,
                &patch_layout,
                [
                    &globals_buf,
                    &audio_buf,
                    &effects_buf,
                    &out_buf,
                    &dabs_buf,
                    &scope_buf,
                    &video_buf,
                    &params_buf,
                    &touch_buf,
                    &grid_buf,
                ],
            ),
            device,
            queue,
            bind_group_layout,
            patch_layout,
            grid_buf,
            globals_buf,
            audio_buf,
            layers_buf,
            effects_buf,
            dabs_buf,
            scope_buf,
            video_buf,
            params_buf,
            game_buf,
            touch_buf,
            out_buf,
            staging,
            staging_submission: [None, None],
            npix,
            frame: 0,
            gpu_name,
            readback: Vec::new(),
            taps: None,
        };
        engine.readback = vec![0u8; (npix * 3) as usize];
        Ok(engine)
    }

    /// gate.wgsl's entry points: `main`, then `game_over`.
    fn make_pipelines(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
    ) -> Result<[wgpu::ComputePipeline; 2]> {
        let pipelines =
            Self::build_pipelines(device, bgl, "gate", &shader_source(), &["main", "game_over"])?;
        Ok(pipelines.try_into().expect("one pipeline per entry point"))
    }

    fn build_pipeline(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        label: &str,
        source: &str,
    ) -> Result<wgpu::ComputePipeline> {
        let mut pipelines = Self::build_pipelines(device, bgl, label, source, &["main"])?;
        Ok(pipelines.remove(0))
    }

    /// One pipeline per entry point of one module, in `entries` order.
    fn build_pipelines(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        label: &str,
        source: &str,
        entries: &[&str],
    ) -> Result<Vec<wgpu::ComputePipeline>> {
        // Error scope instead of wgpu's default panic-on-validation-error: a broken
        // shader (live editing with hot-reload, or a generated patch) must surface
        // as a UI error, not kill the engine thread.
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &[Some(bgl)],
            immediate_size: 0,
        });
        let pipelines = entries
            .iter()
            .map(|entry| {
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(label),
                    layout: Some(&layout),
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    cache: None,
                })
            })
            .collect();
        if let Some(err) = pollster::block_on(scope.pop()) {
            anyhow::bail!("shader/pipeline validation failed: {err}");
        }
        Ok(pipelines)
    }

    /// Rebuild the pipeline from the (possibly edited) shader source. Dev feature.
    pub fn reload_shader(&mut self) -> Result<()> {
        [self.pipeline, self.game_over] =
            Self::make_pipelines(&self.device, &self.bind_group_layout)?;
        log::info!("shader reloaded");
        Ok(())
    }

    /// Upload a patch's decoded Still images into their media cells and return
    /// the mask of loaded cells (for `Globals::image_mask`).
    pub fn set_patch_images(&mut self, images: &[(u32, Vec<u8>)]) -> u32 {
        images
            .iter()
            .fold(0, |mask, (slot, rgba)| mask | self.set_media_cell(*slot, rgba))
    }

    /// Upload one media cell (`IMAGE_SIZE`² RGBA); returns its bit for
    /// `Globals::image_mask`, or 0 when the slot or size is wrong.
    pub fn set_media_cell(&mut self, slot: u32, rgba: &[u8]) -> u32 {
        use empyrean_patch::abi::{IMAGE_SIZE, MEDIA_CELLS};
        let cell = IMAGE_SIZE * IMAGE_SIZE * 4;
        let slot = slot as usize;
        if slot == 0 || slot >= MEDIA_CELLS || rgba.len() != cell {
            return 0;
        }
        self.queue
            .write_buffer(&self.video_buf, (slot * cell) as u64, rgba);
        1 << slot
    }

    /// Build (synchronously) and install (or clear) the patch pipelines for
    /// generated WGSL. Failure leaves the previous patch untouched, so a bad
    /// edit keeps the last good patch rendering — same contract as
    /// hot-reload. The frame loop builds on another thread instead
    /// ([`Engine::patch_compiler`]) so the show never waits on a compile.
    pub fn set_patch_shader(&mut self, shader: Option<&PatchShader>) -> Result<()> {
        let Some(shader) = shader else {
            self.patch = None;
            return Ok(());
        };
        let built = self.patch_compiler().build(shader)?;
        self.install_patch(built)
    }

    /// Unique per engine: tells which one a pipeline was built for.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// A handle for building this engine's patch pipelines on another thread.
    pub fn patch_compiler(&self) -> PatchCompiler {
        PatchCompiler {
            engine: self.id,
            device: self.device.clone(),
            layout: self.patch_layout.clone(),
        }
    }

    /// Run `built` from the next frame on, with a cleared grid buffer sized
    /// for it. Refused (nothing changes) if it was built for another engine.
    pub fn install_patch(&mut self, built: BuiltPatch) -> Result<()> {
        anyhow::ensure!(
            built.engine == self.id,
            "patch pipelines built for engine {}, not this one ({})",
            built.engine,
            self.id
        );
        self.patch = Some(built.pipelines);
        // A new program starts from clear textures (Trails' last frame too).
        self.grid_buf = Self::make_grid_buffer(&self.device, built.grid_bytes);
        self.rebuild_patch_bind_group();
        Ok(())
    }

    /// A zeroed grid buffer of `bytes`, at least one cell (a binding may not
    /// be empty).
    fn make_grid_buffer(device: &wgpu::Device, bytes: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grid"),
            size: bytes.max(empyrean_patch::abi::GRID_CELL_BYTES) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        })
    }

    fn make_patch_bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        [globals, audio, effects, out, dabs, scope, video, params, touches, grid]: [&wgpu::Buffer; 10],
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("patch"),
            layout,
            entries: &[
                bind(0, globals),
                bind(1, audio),
                bind(3, effects),
                bind(4, out),
                bind(5, dabs),
                bind(6, scope),
                bind(7, video),
                bind(8, params),
                bind(10, touches),
                bind(11, grid),
            ],
        })
    }

    fn rebuild_patch_bind_group(&mut self) {
        self.patch_bind_group = Self::make_patch_bind_group(
            &self.device,
            &self.patch_layout,
            [
                &self.globals_buf,
                &self.audio_buf,
                &self.effects_buf,
                &self.out_buf,
                &self.dabs_buf,
                &self.scope_buf,
                &self.video_buf,
                &self.params_buf,
                &self.touch_buf,
                &self.grid_buf,
            ],
        );
        // The taps read the same textures.
        if let Some(taps) = &self.taps {
            let bind_group = self.tap_bind_group(&taps.globals, &taps.out);
            self.taps.as_mut().expect("checked above").bind_group = bind_group;
        }
    }

    fn make_pixel_buffers(device: &wgpu::Device, npix: u32) -> (wgpu::Buffer, [wgpu::Buffer; 2]) {
        let size = (npix as u64) * 4;
        let out = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("out"),
            // Three frames: a patch's `finish` keeps frame N-1 in the second
            // third for its Feedback node (patch_lib.wgsl), and gate.wgsl's
            // `game_over` writes a game over the patch into the last third.
            // Readback copies the first, or the last when `game_over` ran.
            size: size * 3,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging = std::array::from_fn(|i| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(if i == 0 { "staging-0" } else { "staging-1" }),
                size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        (out, staging)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        audio: &wgpu::Buffer,
        layers: &wgpu::Buffer,
        effects: &wgpu::Buffer,
        out: &wgpu::Buffer,
        dabs: &wgpu::Buffer,
        scope: &wgpu::Buffer,
        video: &wgpu::Buffer,
        params: &wgpu::Buffer,
        game: &wgpu::Buffer,
        touches: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gate"),
            layout,
            entries: &[
                bind(0, globals),
                bind(1, audio),
                bind(2, layers),
                bind(3, effects),
                bind(4, out),
                bind(5, dabs),
                bind(6, scope),
                bind(7, video),
                bind(8, params),
                bind(9, game),
                bind(10, touches),
            ],
        })
    }

    /// Resize pixel buffers when the configured geometry changes.
    pub fn ensure_capacity(&mut self, npix: u32) {
        if npix == self.npix {
            return;
        }
        let (out, staging) = Self::make_pixel_buffers(&self.device, npix);
        self.out_buf = out;
        self.staging = staging;
        self.staging_submission = [None, None];
        self.npix = npix;
        self.frame = 0;
        self.readback = vec![0u8; (npix * 3) as usize];
        self.bind_group = Self::make_bind_group(
            &self.device,
            &self.bind_group_layout,
            &self.globals_buf,
            &self.audio_buf,
            &self.layers_buf,
            &self.effects_buf,
            &self.out_buf,
            &self.dabs_buf,
            &self.scope_buf,
            &self.video_buf,
            &self.params_buf,
            &self.game_buf,
            &self.touch_buf,
        );
        self.rebuild_patch_bind_group();
    }

    /// Submit compute for this frame, then read back the PREVIOUS frame (ping-pong).
    /// Returns the previous frame's RGB bytes, or None on the very first frame.
    pub fn render(&mut self, inputs: &FrameInputs) -> Result<Option<&[u8]>> {
        let write_slot = (self.frame % 2) as usize;
        let read_slot = ((self.frame + 1) % 2) as usize;

        self.queue
            .write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&inputs.globals));
        self.queue
            .write_buffer(&self.audio_buf, 0, bytemuck::cast_slice(&inputs.audio));
        if !inputs.layers.is_empty() {
            self.queue
                .write_buffer(&self.layers_buf, 0, bytemuck::cast_slice(&inputs.layers));
        }
        if !inputs.effects.is_empty() {
            self.queue
                .write_buffer(&self.effects_buf, 0, bytemuck::cast_slice(&inputs.effects));
        }
        if !inputs.dabs.is_empty() {
            self.queue
                .write_buffer(&self.dabs_buf, 0, bytemuck::cast_slice(&inputs.dabs));
        }
        if !inputs.touches.is_empty() {
            self.queue
                .write_buffer(&self.touch_buf, 0, bytemuck::cast_slice(&inputs.touches));
        }
        self.queue
            .write_buffer(&self.scope_buf, 0, bytemuck::cast_slice(&inputs.scope));
        if let Some(rgba) = inputs.video_upload.as_ref()
            && !rgba.is_empty()
        {
            self.queue.write_buffer(&self.video_buf, 0, rgba);
        }
        if let Some(cells) = inputs.game_cells.as_ref()
            && !cells.is_empty()
        {
            self.queue
                .write_buffer(&self.game_buf, 0, bytemuck::cast_slice(cells));
        }
        let patch = match (&inputs.patch_params, &self.patch) {
            (Some(params), Some(patch)) => {
                if !params.is_empty() {
                    self.queue
                        .write_buffer(&self.params_buf, 0, bytemuck::cast_slice(params));
                }
                Some(patch)
            }
            _ => None,
        };

        // A game crossfading over a patch: the patch has no game in its own
        // shader, so `game_over` composites it after the patch's pass.
        let game_over = patch.is_some() && inputs.globals.game_active != 0;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("gate"),
                timestamp_writes: None,
            });
            match patch {
                Some(patch) => {
                    pass.set_bind_group(0, &self.patch_bind_group, &[]);
                    // The rendered textures first, in graph order: each
                    // dispatch sees the writes of the ones before it.
                    for (pipeline, cells) in &patch.grids {
                        pass.set_pipeline(pipeline);
                        pass.dispatch_workgroups(cells.div_ceil(256), 1, 1);
                    }
                    pass.set_pipeline(&patch.main);
                }
                None => {
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_pipeline(&self.pipeline);
                }
            }
            pass.dispatch_workgroups(self.npix.div_ceil(256), 1, 1);
            if game_over {
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_pipeline(&self.game_over);
                pass.dispatch_workgroups(self.npix.div_ceil(256), 1, 1);
            }
        }
        let frame_offset = if game_over { 2 * (self.npix as u64) * 4 } else { 0 };
        encoder.copy_buffer_to_buffer(
            &self.out_buf,
            frame_offset,
            &self.staging[write_slot],
            0,
            (self.npix as u64) * 4,
        );
        let submission = self.queue.submit([encoder.finish()]);
        self.staging_submission[write_slot] = Some(submission);
        self.frame += 1;

        // Read back the previous frame — its copy was submitted a full frame ago, so
        // the wait below is effectively free.
        let Some(prev_submission) = self.staging_submission[read_slot].take() else {
            return Ok(None);
        };
        read_back(
            &self.device,
            &self.staging[read_slot],
            prev_submission,
            &mut self.readback,
        )?;
        Ok(Some(&self.readback))
    }

    /// Run the installed patch's Full detail Debug taps (`PatchShader::taps`,
    /// `cells` of them) with `globals`, the show's own pixel count rather
    /// than a mini's. Call it after [`Engine::render`]: queued behind that
    /// frame, the taps read the textures its grid passes just rendered.
    /// Like `render`, it returns the previous call's cells (RGB, `spokes ×
    /// pixels` each, in slot order), or `None` on the first call, after the
    /// size changes, or without taps.
    pub fn render_taps(&mut self, globals: &Globals, cells: u32) -> Result<Option<&[u8]>> {
        let Some(pipeline) = self.patch.as_ref().and_then(|p| p.taps.clone()) else {
            self.taps = None;
            return Ok(None);
        };
        let npix = globals.spokes * globals.pixels * cells;
        if npix == 0 {
            return Ok(None);
        }
        if self.taps.as_ref().is_none_or(|t| t.npix != npix) {
            self.taps = Some(self.make_tap_buffers(npix));
        }
        let taps = self.taps.as_mut().expect("made above");
        let write_slot = (taps.calls % 2) as usize;
        let read_slot = 1 - write_slot;
        self.queue
            .write_buffer(&taps.globals, 0, bytemuck::bytes_of(globals));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("debug taps"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("debug taps"),
                timestamp_writes: None,
            });
            pass.set_bind_group(0, &taps.bind_group, &[]);
            pass.set_pipeline(&pipeline);
            pass.dispatch_workgroups(npix.div_ceil(256), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&taps.out, 0, &taps.staging[write_slot], 0, (npix as u64) * 4);
        taps.staging_submission[write_slot] = Some(self.queue.submit([encoder.finish()]));
        taps.calls += 1;
        let Some(prev_submission) = taps.staging_submission[read_slot].take() else {
            return Ok(None);
        };
        read_back(
            &self.device,
            &taps.staging[read_slot],
            prev_submission,
            &mut taps.readback,
        )?;
        Ok(Some(&taps.readback))
    }

    /// Buffers for `npix` pixels of Full detail taps, bound with this
    /// engine's patch inputs.
    fn make_tap_buffers(&self, npix: u32) -> TapBuffers {
        let size = (npix as u64) * 4;
        let globals = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tap globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let out = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tap out"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging = std::array::from_fn(|i| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(if i == 0 { "tap staging-0" } else { "tap staging-1" }),
                size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let bind_group = self.tap_bind_group(&globals, &out);
        TapBuffers {
            globals,
            out,
            staging,
            staging_submission: [None, None],
            bind_group,
            npix,
            calls: 0,
            readback: vec![0u8; (npix * 3) as usize],
        }
    }

    /// The patch bindings with the taps' own globals and output.
    fn tap_bind_group(&self, globals: &wgpu::Buffer, out: &wgpu::Buffer) -> wgpu::BindGroup {
        Self::make_patch_bind_group(
            &self.device,
            &self.patch_layout,
            [
                globals,
                &self.audio_buf,
                &self.effects_buf,
                out,
                &self.dabs_buf,
                &self.scope_buf,
                &self.video_buf,
                &self.params_buf,
                &self.touch_buf,
                &self.grid_buf,
            ],
        )
    }
}

/// Wait for `submission` (the copy into `buf`), then unpack `buf`'s packed
/// pixels into `rgb`, 3 bytes each.
fn read_back(
    device: &wgpu::Device,
    buf: &wgpu::Buffer,
    submission: wgpu::SubmissionIndex,
    rgb: &mut [u8],
) -> Result<()> {
    let slice = buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        })
        .context("device poll failed")?;
    rx.recv()
        .context("map_async callback dropped")?
        .context("staging buffer map failed")?;
    {
        let data = slice.get_mapped_range();
        let words: &[u32] = bytemuck::cast_slice(&data);
        for (px, w) in words.iter().enumerate() {
            let o = px * 3;
            rgb[o] = (*w & 0xff) as u8;
            rgb[o + 1] = ((*w >> 8) & 0xff) as u8;
            rgb[o + 2] = ((*w >> 16) & 0xff) as u8;
        }
    }
    buf.unmap();
    Ok(())
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn bind(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}

// ---------------------------------------------------------------------------
// Autopilot: slow mean-reverting random walk over layer parameters
// ---------------------------------------------------------------------------

const WALK_PARAMS: usize = 8; // speed, scale, hue, hue_range, brightness, pa, pb, pc

#[derive(Clone, Default)]
struct LayerWalk {
    offsets: [f32; WALK_PARAMS],
    /// One slot per walked param (a/b/c); only the kind's discrete ones are used.
    discrete: [DiscreteWalk; 3],
}

/// Hysteresis state for one shader-quantized param (`LayerKind::discrete_params`).
#[derive(Clone, Copy)]
struct DiscreteWalk {
    /// Cell the shader is currently being shown. NaN until the first frame seeds it.
    held: f32,
    /// Cell of the operator's own slider, so a deliberate edit can be told apart
    /// from the walk wandering.
    base: f32,
    /// Candidate cell serving out its dwell, and how long it has waited.
    pending: f32,
    pending_secs: f32,
}

impl Default for DiscreteWalk {
    fn default() -> Self {
        Self {
            held: f32::NAN,
            base: f32::NAN,
            pending: f32::NAN,
            pending_secs: 0.0,
        }
    }
}

/// How far past a cell boundary the walk must go before the step counts, as a
/// fraction of one cell, and how long it must stay there.
const DISCRETE_MARGIN: f32 = 0.25;
const DISCRETE_DWELL: f32 = 2.0;

/// Step a shader-quantized param the way a person would: hold the current cell,
/// and move only once the walk has committed to a neighbour. Without this the
/// walk dithers across the boundary at frame rate and the layer strobes between
/// two versions of itself — the "very jumpy at times" spiral.
fn walked_discrete(
    d: &mut DiscreteWalk,
    base: f32,
    walked: f32,
    spec: &crate::layers::DiscreteParam,
    dt: f32,
) -> f32 {
    let base_cell = (base * spec.steps + spec.bias).floor();
    if d.held.is_nan() || base_cell != d.base {
        // First frame, or the operator moved the slider — follow them at once.
        d.base = base_cell;
        d.held = base_cell;
        d.pending = f32::NAN;
        d.pending_secs = 0.0;
    }

    // Where the walked value sits on the shader's grid, in cell units.
    let x = walked * spec.steps + spec.bias;
    let want = x.floor();
    if want == d.held {
        d.pending = f32::NAN;
        d.pending_secs = 0.0;
    } else {
        // How far past the boundary we crossed, as a fraction of a cell.
        let over = if want > d.held {
            x - (d.held + 1.0)
        } else {
            d.held - x
        };
        if over < DISCRETE_MARGIN {
            d.pending = f32::NAN;
            d.pending_secs = 0.0;
        } else {
            if d.pending != want {
                d.pending = want;
                d.pending_secs = 0.0;
            }
            d.pending_secs += dt;
            if d.pending_secs >= DISCRETE_DWELL {
                d.held = want;
                d.pending = f32::NAN;
                d.pending_secs = 0.0;
            }
        }
    }

    // Emit the middle of the held cell so the shader lands on it unambiguously.
    ((d.held + 0.5 - spec.bias) / spec.steps).clamp(0.0, 1.0)
}

struct WalkRng(u64);

impl WalkRng {
    fn new() -> Self {
        Self(0x853c_49e6_748f_ea9b ^ std::process::id() as u64)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Roughly N(0,1) (sum of uniforms), plenty for drift noise.
    fn gaussian(&mut self) -> f32 {
        let mut acc = 0.0f32;
        for _ in 0..3 {
            acc += (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32;
        }
        (acc - 1.5) * 1.6
    }
}

/// Ornstein-Uhlenbeck step: offsets drift smoothly, mean-revert to 0 (i.e. to the
/// slider positions), with stationary std ≈ 1. `tau` is the evolution time scale.
fn walk_step(walk: &mut LayerWalk, rng: &mut WalkRng, dt: f32, tau: f32) {
    let k = (dt / tau).min(0.5);
    for o in walk.offsets.iter_mut() {
        *o += -*o * k + rng.gaussian() * (2.0 * k).sqrt();
        *o = o.clamp(-2.5, 2.5);
    }
}

/// A seed for a patch's drift that differs from run to run and from one
/// activation to the next.
fn fresh_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    nanos ^ (u64::from(std::process::id()) << 32)
}

/// `"HH:MM"` local wall-clock time, or `None` if it doesn't parse — a typo in the
/// config disables the reset rather than firing it at midnight.
fn parse_hhmm(s: &str) -> Option<chrono::NaiveTime> {
    let (h, m) = s.split_once(':')?;
    chrono::NaiveTime::from_hms_opt(h.trim().parse().ok()?, m.trim().parse().ok()?, 0)
}

/// Wander around the authored speed without cancelling it or flipping direction.
/// Slow ambient layers previously used an additive offset large enough to stall;
/// exponential scaling keeps the same sign and a useful fraction of base motion.
fn walked_speed(base: f32, offset: f32, amount: f32) -> f32 {
    if base == 0.0 {
        return 0.0;
    }
    let exponent = (offset * 0.45 * amount).clamp(-1.0, 1.0);
    base * exponent.exp()
}

/// Apply a layer's walk offsets around its configured values. The user's slider
/// value is the center; `walk_amount` scales the wander radius per parameter.
fn walked_layer(
    l: &crate::layers::LayerCfg,
    w: &mut LayerWalk,
    dt: f32,
) -> crate::layers::LayerCfg {
    let a = l.walk_amount;
    let mut out = l.clone();
    out.speed = walked_speed(l.speed, w.offsets[0], a);
    out.scale = (l.scale * (1.0 + w.offsets[1] * 0.4 * a)).clamp(0.05, 6.0);
    out.hue = l.hue + w.offsets[2] * 0.12 * a; // hue wraps in the shader
    out.hue_range = (l.hue_range + w.offsets[3] * 0.08 * a).clamp(0.0, 1.0);
    out.brightness = (l.brightness * (1.0 + w.offsets[4] * 0.25 * a)).clamp(0.0, 2.0);
    out.param_a = (l.param_a + w.offsets[5] * 0.2 * a).clamp(0.0, 1.0);
    out.param_b = (l.param_b + w.offsets[6] * 0.2 * a).clamp(0.0, 1.0);
    out.param_c = (l.param_c + w.offsets[7] * 0.2 * a).clamp(0.0, 1.0);
    // Params the shader will floor() must step, not dither.
    for spec in l.kind.discrete_params() {
        let (base, walked) = match spec.index {
            0 => (l.param_a, out.param_a),
            1 => (l.param_b, out.param_b),
            _ => (l.param_c, out.param_c),
        };
        let v = walked_discrete(&mut w.discrete[spec.index], base, walked, spec, dt);
        match spec.index {
            0 => out.param_a = v,
            1 => out.param_b = v,
            _ => out.param_c = v,
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Frame loop
// ---------------------------------------------------------------------------

pub fn spawn(state: Arc<SharedState>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("engine".into())
        .spawn(move || engine_thread(state))
        .expect("spawn engine thread")
}

/// Windows coarsens the sleep granularity to ~15.6 ms whenever no foreground app
/// requests better — alt-tabbing away from our window visibly dropped the real
/// frame rate. Pin the system timer to 1 ms for the life of the process so the
/// frame loop paces identically focused, background, and headless.
#[cfg(windows)]
fn raise_timer_resolution() {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
fn raise_timer_resolution() {}

fn engine_thread(state: Arc<SharedState>) {
    raise_timer_resolution();
    // Every init after the first is a recovery (a GPU reset or a failed
    // init retried), and goes into the cause journal.
    let mut first_init = true;
    while !state.shutdown.load(Ordering::Relaxed) {
        let npix = state.config.read().geometry.pixel_count() as u32;
        // catch_unwind: wgpu panics (rather than erroring) on some init failures,
        // e.g. no backend implemented for the platform. A panic here must surface
        // as a clear error to the UI, not silently kill the engine thread.
        let engine = std::panic::catch_unwind(|| Engine::new(npix)).unwrap_or_else(|p| {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            Err(anyhow::anyhow!("GPU init panicked: {msg}"))
        });
        match engine {
            Ok(mut engine) => {
                state.status.lock().gpu_error = None;
                state.status.lock().gpu_name = engine.gpu_name.clone();
                if !first_init {
                    state
                        .recorder
                        .system("gpu_ready", serde_json::json!({ "gpu": engine.gpu_name }));
                }
                first_init = false;
                run_frames(&state, &mut engine);
            }
            Err(e) => {
                let msg = format!("{e:#}");
                log::error!("engine init failed: {msg}");
                first_init = false;
                // Retried every 5 s: journal the failure once, not each retry.
                let repeated = state.status.lock().gpu_error.as_deref() == Some(msg.as_str());
                if !repeated {
                    state
                        .recorder
                        .system("gpu_error", serde_json::json!({ "error": msg }));
                }
                state.status.lock().gpu_error = Some(msg.clone());
                let _ = state.events.send(ServerMsg::Error { message: msg });
                // Clear error + retry periodically; a driver install may fix it live.
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
    // Backstop for the paths that leave `run_frames` early (GPU re-init, init
    // failure): nothing more will be sent, so exit must not wait on us.
    state.sacn_terminated.store(true, Ordering::SeqCst);
}

#[cfg(feature = "shader-hot-reload")]
fn spawn_shader_watcher(flag: Arc<std::sync::atomic::AtomicBool>) -> Option<impl Sized> {
    use notify::Watcher;
    let dir = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src/engine/shaders"));
    if !dir.exists() {
        return None;
    }
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            flag.store(true, Ordering::Relaxed);
        }
    })
    .ok()?;
    watcher
        .watch(dir, notify::RecursiveMode::NonRecursive)
        .ok()?;
    log::info!("shader hot-reload watching {}", dir.display());
    Some(watcher)
}

/// Convert the detector/manual base beat to the musical clock consumed by lights.
/// The beat count supplies the missing parity needed for a true half-time phase.
fn effective_beat_phase(
    base_phase: f32,
    base_beat_count: u64,
    beat_time: crate::config::BeatTime,
) -> f32 {
    match beat_time {
        crate::config::BeatTime::Half => (base_beat_count % 2) as f32 * 0.5 + base_phase * 0.5,
        crate::config::BeatTime::Normal => base_phase,
        crate::config::BeatTime::Double => (base_phase * 2.0).fract(),
    }
}

/// Patch visuals should remain connected across short gaps in the beat stream.
/// A player status entry is retained only while the deck is still present, so
/// it is a safer connection signal than the stricter clock interpolation
/// timeout. The latter intentionally expires after a few missed beat packets.
fn pioneer_visual_signal_active(
    selected: bool,
    clock_usable: bool,
    visual_active: bool,
    has_devices: bool,
) -> bool {
    selected && (clock_usable || visual_active || has_devices)
}

/// PRO DJ LINK owns musical timing, not the configured audio interface's
/// amplitude. Keep real master audio when it is healthy; rekordbox waveform
/// energy is only a graceful fallback for LINK-only installations.
fn hybrid_audio_level(
    audio_active: bool,
    audio_level: f32,
    pioneer_selected: bool,
    link_usable: bool,
    link_energy: f32,
) -> f32 {
    if pioneer_selected && link_usable && !audio_active {
        link_energy
    } else {
        audio_level
    }
}

/// Bands, their attenuated twins and the onset for one audio source, under
/// the same rule as `hybrid_audio_level`: a live interface keeps its own;
/// rekordbox's bands from the LINK stand in only when that source is not live
/// and the sounding deck's track has a 3-band (or colour) analysis.
fn hybrid_bands(
    audio: &crate::state::AudioFeatures,
    pioneer_selected: bool,
    link_usable: bool,
    link: &crate::rhythm::LinkSound,
    link_att: [f32; 3],
) -> ([f32; 3], [f32; 3], f32) {
    if pioneer_selected
        && link_usable
        && !audio.active
        && let Some(bands) = link.bands
    {
        (bands, link_att, link.onset)
    } else {
        (
            [audio.bass, audio.mid, audio.treble],
            [audio.bass_att, audio.mid_att, audio.treble_att],
            audio.onset,
        )
    }
}

/// Detects only a sustained, dramatic collapse in master audio energy. The
/// reference follows rises quickly and falls slowly, so ordinary groove dynamics
/// do not look like a fader cut. Once latched, darkness holds until sound returns.
struct MasterDropDetector {
    reference: f32,
    candidate_secs: f32,
    healthy_secs: f32,
    cooldown_secs: f32,
    armed: bool,
    latched: bool,
    brightness: f32,
}

impl Default for MasterDropDetector {
    fn default() -> Self {
        Self {
            reference: 0.0,
            candidate_secs: 0.0,
            healthy_secs: 0.0,
            cooldown_secs: 0.0,
            armed: false,
            latched: false,
            brightness: 1.0,
        }
    }
}

impl MasterDropDetector {
    fn step(&mut self, level: f32, enabled: bool, dt: f32) -> (f32, bool) {
        let dt = dt.clamp(0.0, 0.1);
        let level = level.clamp(0.0, 2.0);
        if !enabled {
            self.reference = level;
            self.candidate_secs = 0.0;
            self.healthy_secs = 0.0;
            self.cooldown_secs = 0.0;
            self.armed = false;
            self.latched = false;
            self.brightness += (1.0 - self.brightness) * (1.0 - (-dt / 0.35).exp());
            return (self.brightness, false);
        }

        self.cooldown_secs = (self.cooldown_secs - dt).max(0.0);
        let reference_tau = if level > self.reference { 0.12 } else { 4.0 };
        self.reference += (level - self.reference) * (1.0 - (-dt / reference_tau).exp());

        // Do not arm from one transient peak. Require a real run of healthy
        // master audio, and require it again after every cut before another cut
        // can fire. This keeps kick/snare gaps and compressor pumping from
        // repeatedly blacking out the structure.
        let healthy = level > 0.28 && level > self.reference * 0.55;
        if healthy {
            self.healthy_secs += dt;
            if self.healthy_secs >= 1.5 && self.cooldown_secs == 0.0 {
                self.armed = true;
            }
        } else {
            self.healthy_secs = 0.0;
        }

        let large_drop = self.armed
            && self.cooldown_secs == 0.0
            && self.reference > 0.35
            && self.reference - level > 0.40
            && level < self.reference * 0.12;
        if large_drop && !self.latched {
            self.candidate_secs += dt;
        } else {
            self.candidate_secs = 0.0;
        }

        let triggered = !self.latched && self.candidate_secs >= 0.30;
        if triggered {
            self.latched = true;
            self.armed = false;
            self.healthy_secs = 0.0;
            self.cooldown_secs = 4.0;
        }
        if self.latched && level > (self.reference * 0.48).max(0.16) {
            self.latched = false;
            self.candidate_secs = 0.0;
        }

        let target = if self.latched { 0.015 } else { 1.0 };
        let tau = if self.latched { 0.085 } else { 0.48 };
        self.brightness += (target - self.brightness) * (1.0 - (-dt / tau).exp());
        (self.brightness, triggered)
    }
}

/// A deliberately gentle whole-gate loudness follower. Its curve reaches near
/// full brightness well before the analyzer reaches 1.0, while retaining a
/// useful low-end range for breakdowns and fader-down moments.
struct AudioBrightnessFollower {
    brightness: f32,
}

impl Default for AudioBrightnessFollower {
    fn default() -> Self {
        Self { brightness: 1.0 }
    }
}

impl AudioBrightnessFollower {
    fn target(levels: &[f32]) -> f32 {
        if levels.is_empty() {
            return 1.0;
        }

        // A normalized softmax is effectively a smooth maximum: a strong main
        // feed wins, but enabling a second copy of it cannot add brightness.
        let peak = levels.iter().copied().fold(0.0f32, f32::max);
        let mut weighted_level = 0.0;
        let mut weights = 0.0;
        for level in levels.iter().copied() {
            let level = level.clamp(0.0, 1.0);
            let weight = ((level - peak) * 8.0).exp();
            weighted_level += level * weight;
            weights += weight;
        }
        let level = weighted_level / weights.max(f32::EPSILON);

        // Smoothstep suppresses analyzer noise near silence; sqrt biases the
        // useful middle upward so normal program material stays usually bright.
        let x = ((level - 0.04) / 0.48).clamp(0.0, 1.0);
        let shaped = (x * x * (3.0 - 2.0 * x)).sqrt();
        0.18 + 0.82 * shaped
    }

    fn step(&mut self, levels: &[f32], dt: f32) -> f32 {
        let target = Self::target(levels);
        let dt = dt.clamp(0.0, 0.1);
        let tau = if target > self.brightness { 0.18 } else { 1.4 };
        self.brightness += (target - self.brightness) * (1.0 - (-dt / tau).exp());
        self.brightness
    }
}

fn stack_from_config(cfg: &crate::config::AppConfig) -> crate::config::SavedStack {
    crate::config::SavedStack {
        id: "live-stack".into(),
        name: "Current look".into(),
        layers: cfg.layers.clone(),
        master_brightness: cfg.render.master_brightness,
        master_speed: cfg.render.master_speed,
        walk_enabled: cfg.render.walk_enabled,
        walk_layers: cfg.render.walk_layers,
        walk_min_layers: cfg.render.walk_min_layers,
        walk_speed: cfg.render.walk_speed,
        walk_depth: cfg.render.walk_depth,
        dj_link_effects: cfg.rhythm.pro_dj_link_effects.clone(),
    }
}

fn apply_stack_to_config(cfg: &mut crate::config::AppConfig, stack: &crate::config::SavedStack) {
    cfg.layers = stack.layers.clone();
    cfg.render.master_brightness = stack.master_brightness;
    cfg.render.master_speed = stack.master_speed;
    cfg.render.walk_enabled = stack.walk_enabled;
    cfg.render.walk_layers = stack.walk_layers;
    cfg.render.walk_min_layers = stack.walk_min_layers;
    cfg.render.walk_speed = stack.walk_speed;
    cfg.render.walk_depth = stack.walk_depth;
    cfg.rhythm.pro_dj_link_effects = stack.dj_link_effects.clone();
}

fn eased_crossfade(outgoing: &[u8], incoming: &[u8], progress: f32, out: &mut Vec<u8>) {
    let p = progress.clamp(0.0, 1.0);
    let mix = p * p * (3.0 - 2.0 * p);
    out.clear();
    out.reserve(incoming.len());
    for (&a, &b) in outgoing.iter().zip(incoming) {
        out.push(
            (a as f32 + (b as f32 - a as f32) * mix)
                .round()
                .clamp(0.0, 255.0) as u8,
        );
    }
}

fn replay_performance_action(state: &Arc<SharedState>, action: &crate::config::PerformanceAction) {
    use crate::config::PerformanceAction as A;
    match action {
        A::SetLook { stack, patch } => {
            let stack = stack.clone();
            let patch = patch.clone();
            state.request_render_transition();
            state.update_config(move |c| {
                c.active_patch = patch;
                apply_stack_to_config(c, &stack);
            });
        }
        A::AddLayer { layer } => {
            let layer = layer.clone();
            state.update_config(move |c| {
                if c.layers.len() < MAX_LAYERS {
                    c.layers.push(layer);
                }
            });
        }
        A::UpdateLayer { index, layer } => {
            let (index, layer) = (*index, layer.clone());
            state.update_config(move |c| {
                if let Some(slot) = c.layers.get_mut(index) {
                    *slot = layer;
                }
            });
        }
        A::RemoveLayer { index } => {
            let index = *index;
            state.update_config(move |c| {
                if index < c.layers.len() {
                    c.layers.remove(index);
                }
            });
        }
        A::MoveLayer { from, to } => {
            let (from, to) = (*from, *to);
            state.update_config(move |c| {
                if from < c.layers.len() && to < c.layers.len() {
                    let layer = c.layers.remove(from);
                    c.layers.insert(to, layer);
                }
            });
        }
        A::SetMaster {
            brightness,
            speed,
            floor,
        } => {
            let (brightness, speed, floor) = (*brightness, *speed, *floor);
            state.update_config(move |c| {
                if let Some(v) = brightness {
                    c.render.master_brightness = v.clamp(0.0, 1.0);
                }
                if let Some(v) = speed {
                    c.render.master_speed = v.clamp(0.0, 8.0);
                }
                if let Some(v) = floor {
                    c.render.floor_level = v.clamp(0.0, 1.0);
                }
            });
        }
        A::SetMasterHue {
            enabled,
            hue,
            amount,
            loose,
        } => {
            let (enabled, hue, amount, loose) = (*enabled, *hue, *amount, *loose);
            state.update_config(move |c| {
                if let Some(v) = enabled {
                    c.render.master_hue_enabled = v;
                }
                if let Some(v) = hue {
                    c.render.master_hue = v.rem_euclid(1.0);
                }
                if let Some(v) = amount {
                    c.render.master_hue_amount = v.clamp(0.0, 1.0);
                }
                if let Some(v) = loose {
                    c.render.master_hue_loose = v.clamp(0.0, 1.0);
                }
            });
        }
        A::TriggerEffect { effect } => state.trigger_effect(effect.clone()),
        A::Paint {
            pen,
            points,
            hue,
            saturation,
            brightness,
            size,
            intensity,
        } => {
            state.paint(
                *pen,
                points,
                *hue,
                *saturation,
                *brightness,
                *size,
                *intensity,
            );
        }
        A::PatchActivate { id } => {
            let id = id.clone();
            state.request_render_transition();
            state.update_config(move |c| c.active_patch = id);
        }
        A::PatchParam { node, param, value } => {
            state
                .patch_params
                .lock()
                .push((node.clone(), param.clone(), *value));
        }
    }
}
/// Keep scene blend math intact by arranging complete outgoing and incoming stacks.
/// The shader composes each side independently and mixes only their finished colors.
fn transition_layers(
    outgoing: Option<&crate::config::SavedStack>,
    incoming: &crate::config::SavedStack,
) -> (Vec<crate::layers::LayerCfg>, usize) {
    let mut layers = Vec::with_capacity(MAX_RENDER_LAYERS);
    let split = outgoing.map_or(0, |stack| {
        layers.extend(stack.layers.iter().take(MAX_LAYERS).cloned());
        stack.layers.len().min(MAX_LAYERS)
    });
    layers.extend(incoming.layers.iter().take(MAX_LAYERS).cloned());
    (layers, split)
}

#[cfg(test)]
mod beat_time_tests {
    use super::{
        AudioBrightnessFollower, MasterDropDetector, apply_stack_to_config, effective_beat_phase,
        hybrid_audio_level, hybrid_bands, pioneer_visual_signal_active, stack_from_config,
        transition_layers, walked_speed,
    };
    use crate::config::{AppConfig, BeatTime, SavedStack};
    use crate::layers::MAX_LAYERS;

    #[test]
    fn half_time_spans_two_base_beats() {
        assert_eq!(effective_beat_phase(0.25, 0, BeatTime::Half), 0.125);
        assert_eq!(effective_beat_phase(0.25, 1, BeatTime::Half), 0.625);
        assert_eq!(effective_beat_phase(0.25, 2, BeatTime::Half), 0.125);
    }

    #[test]
    fn double_time_wraps_halfway_through_a_base_beat() {
        assert_eq!(effective_beat_phase(0.25, 0, BeatTime::Double), 0.5);
        assert_eq!(effective_beat_phase(0.75, 0, BeatTime::Double), 0.5);
    }

    #[test]
    fn pioneer_patch_signal_survives_a_short_beat_packet_gap() {
        assert!(pioneer_visual_signal_active(true, false, false, true));
        assert!(pioneer_visual_signal_active(true, false, true, false));
        assert!(!pioneer_visual_signal_active(true, false, false, false));
        assert!(!pioneer_visual_signal_active(false, true, true, true));
    }

    #[test]
    fn link_timing_preserves_live_master_audio_and_falls_back_when_absent() {
        assert_eq!(
            hybrid_audio_level(true, 0.83, true, true, 0.21),
            0.83,
            "a healthy interface is the amplitude source in LINK mode"
        );
        assert_eq!(
            hybrid_audio_level(false, 0.0, true, true, 0.21),
            0.21,
            "LINK waveform energy keeps interface-free rigs alive"
        );
        assert_eq!(
            hybrid_audio_level(true, 0.83, false, false, 0.21),
            0.83,
            "ordinary audio mode is unchanged"
        );
    }

    #[test]
    fn link_bands_stand_in_only_for_a_silent_source_in_link_mode() {
        let live = crate::state::AudioFeatures {
            active: true,
            bass: 0.9,
            treble: 0.1,
            bass_att: 0.8,
            onset: 0.5,
            ..Default::default()
        };
        let silent = crate::state::AudioFeatures::default();
        let link = crate::rhythm::LinkSound {
            level: 0.6,
            bands: Some([0.2, 0.4, 0.7]),
            onset: 1.0,
        };
        let att = [0.25, 0.35, 0.6];
        assert_eq!(
            hybrid_bands(&live, true, true, &link, att),
            ([0.9, 0.0, 0.1], [0.8, 0.0, 0.0], 0.5),
            "a healthy interface keeps its own bands in LINK mode"
        );
        assert_eq!(
            hybrid_bands(&silent, true, true, &link, att),
            ([0.2, 0.4, 0.7], att, 1.0),
            "rekordbox's bands fill in without an interface"
        );
        assert_eq!(
            hybrid_bands(&silent, false, true, &link, att).0,
            [0.0; 3],
            "only in LINK mode"
        );
        let no_bands = crate::rhythm::LinkSound {
            bands: None,
            ..link
        };
        assert_eq!(hybrid_bands(&silent, true, true, &no_bands, att).0, [0.0; 3]);
    }

    #[test]
    fn master_drop_requires_a_large_sustained_collapse_and_recovers() {
        let mut detector = MasterDropDetector::default();
        for _ in 0..120 {
            detector.step(0.8, true, 1.0 / 60.0);
        }
        // A single quiet frame is normal musical dynamics, not a blackout.
        assert!(!detector.step(0.02, true, 1.0 / 60.0).1);
        detector.step(0.8, true, 1.0 / 60.0);

        // Even a fairly long musical gap should not count as a fader cut.
        for _ in 0..12 {
            assert!(!detector.step(0.01, true, 1.0 / 60.0).1);
        }
        detector.step(0.8, true, 1.0 / 60.0);

        let mut triggered = false;
        let mut brightness = 1.0;
        for _ in 0..48 {
            let result = detector.step(0.01, true, 1.0 / 60.0);
            brightness = result.0;
            triggered |= result.1;
        }
        assert!(triggered);
        assert!(brightness < 0.05, "brightness={brightness}");

        for _ in 0..90 {
            brightness = detector.step(0.8, true, 1.0 / 60.0).0;
        }
        assert!(brightness > 0.9, "brightness={brightness}");

        // Recovery has to be sustained before the detector can arm again.
        for _ in 0..12 {
            assert!(!detector.step(0.01, true, 1.0 / 60.0).1);
        }
    }

    #[test]
    fn audio_brightness_follower_is_bright_but_tracks_sustained_quiet() {
        assert_eq!(AudioBrightnessFollower::target(&[]), 1.0);
        assert!(AudioBrightnessFollower::target(&[0.5]) > 0.98);
        assert!(AudioBrightnessFollower::target(&[0.3]) > 0.75);
        assert!(AudioBrightnessFollower::target(&[0.05]) < 0.25);

        // Duplicate sources cannot inflate the response above one source.
        let one = AudioBrightnessFollower::target(&[0.32]);
        let duplicate = AudioBrightnessFollower::target(&[0.32, 0.32]);
        assert!((one - duplicate).abs() < 1e-6);
        // A quiet redundant feed barely drags down the live main feed.
        assert!(AudioBrightnessFollower::target(&[0.45, 0.03]) > 0.95);

        let mut follower = AudioBrightnessFollower::default();
        for _ in 0..180 {
            follower.step(&[0.02], 1.0 / 60.0);
        }
        assert!(
            follower.brightness < 0.3,
            "brightness={}",
            follower.brightness
        );
        for _ in 0..60 {
            follower.step(&[0.6], 1.0 / 60.0);
        }
        assert!(
            follower.brightness > 0.98,
            "brightness={}",
            follower.brightness
        );
    }

    #[test]
    fn transition_keeps_each_scenes_layer_opacity_intact() {
        let mut outgoing = SavedStack::default();
        outgoing.layers = AppConfig::default().layers;
        outgoing.layers[0].opacity = 0.73;
        let mut incoming = outgoing.clone();
        incoming.layers[0].opacity = 0.41;

        let (layers, split) = transition_layers(Some(&outgoing), &incoming);

        assert_eq!(split, outgoing.layers.len());
        assert_eq!(layers[0].opacity, 0.73);
        assert_eq!(layers[split].opacity, 0.41);
    }

    #[test]
    fn transition_has_capacity_for_two_complete_maximum_scenes() {
        let layer = AppConfig::default().layers[0].clone();
        let outgoing = SavedStack {
            layers: vec![layer.clone(); MAX_LAYERS],
            ..Default::default()
        };
        let incoming = SavedStack {
            layers: vec![layer; MAX_LAYERS],
            ..Default::default()
        };

        let (layers, split) = transition_layers(Some(&outgoing), &incoming);

        assert_eq!(split, MAX_LAYERS);
        assert_eq!(layers.len(), MAX_LAYERS * 2);
    }

    #[test]
    fn scheduled_stack_round_trips_through_live_config() {
        let mut cfg = AppConfig::default();
        let mut stack = stack_from_config(&cfg);
        stack.master_brightness = 0.64;
        stack.master_speed = 0.42;
        stack.walk_enabled = true;
        stack.walk_depth = 2.25;
        stack.layers[0].opacity = 0.37;
        stack.dj_link_effects.loop_wrap[0].kind = crate::layers::EffectKind::Moon;

        apply_stack_to_config(&mut cfg, &stack);
        let mirrored = stack_from_config(&cfg);

        assert_eq!(mirrored.master_brightness, stack.master_brightness);
        assert_eq!(mirrored.master_speed, stack.master_speed);
        assert_eq!(mirrored.walk_enabled, stack.walk_enabled);
        assert_eq!(mirrored.walk_depth, stack.walk_depth);
        assert_eq!(mirrored.layers[0].opacity, stack.layers[0].opacity);
        assert_eq!(
            mirrored.dj_link_effects.loop_wrap[0].kind,
            crate::layers::EffectKind::Moon,
        );
    }

    #[test]
    fn speed_walk_preserves_motion_and_direction() {
        let slow_forward = walked_speed(0.03, -2.5, 3.0);
        let slow_reverse = walked_speed(-0.03, -2.5, 3.0);

        assert!(slow_forward >= 0.03 / std::f32::consts::E);
        assert!(slow_reverse <= -0.03 / std::f32::consts::E);
        assert_eq!(walked_speed(0.0, 2.5, 3.0), 0.0);
    }

    #[test]
    fn wire_fade_up_is_eased_and_reaches_both_endpoints() {
        let frame = [0u8, 128, 255];
        let mut out = Vec::new();
        super::scale_frame(&frame, 0.0, &mut out);
        assert_eq!(out, vec![0, 0, 0]);
        super::scale_frame(&frame, 1.0, &mut out);
        assert_eq!(out, frame);
        super::scale_frame(&frame, 0.5, &mut out);
        assert_eq!(out, vec![0, 64, 128]);
        // Smoothstepped, not linear: a quarter of the way in is well under a
        // quarter of the brightness.
        super::scale_frame(&frame, 0.25, &mut out);
        assert_eq!(out[2], 40); // 255 * smoothstep(0.25) = 255 * 0.15625
    }

    #[test]
    fn renderer_handoff_is_eased_and_reaches_both_endpoints() {
        let outgoing = [0, 20, 255];
        let incoming = [200, 220, 5];
        let mut out = Vec::new();
        super::eased_crossfade(&outgoing, &incoming, 0.0, &mut out);
        assert_eq!(out, outgoing);
        super::eased_crossfade(&outgoing, &incoming, 0.5, &mut out);
        assert_eq!(out, vec![100, 120, 130]);
        super::eased_crossfade(&outgoing, &incoming, 1.0, &mut out);
        assert_eq!(out, incoming);
    }
}

/// A patch's Bad Apple node cells on one engine, and the frame they hold.
#[derive(Default)]
struct BadAppleCells {
    cells: Vec<u32>,
    /// (engine id, pack, frame) last written, so an unchanged frame costs
    /// nothing and a new engine or pack is written afresh.
    written: Option<(u64, usize, usize)>,
}

impl BadAppleCells {
    fn new(prog: &empyrean_patch::codegen::Program) -> Self {
        Self {
            cells: empyrean_patch::codegen::bad_apple_cells(prog),
            written: None,
        }
    }

    fn bits(&self) -> u32 {
        self.cells.iter().fold(0, |m, &slot| m | (1 << slot))
    }

    /// Write `frame` into the cells if it is not there already; the mask
    /// bits of the cells holding a frame (none without one: transparent).
    fn upload(
        &mut self,
        engine: &mut Engine,
        frame: Option<(&Arc<crate::badapple::Pack>, usize)>,
        grey: &mut [u8],
        rgba: &mut Vec<u8>,
    ) -> u32 {
        let Some((pack, index)) = frame.filter(|_| !self.cells.is_empty()) else {
            return 0;
        };
        let key = (engine.id(), Arc::as_ptr(pack) as usize, index);
        if self.written != Some(key) {
            if let Err(e) = pack.frame(index, grey) {
                log::warn!("bad apple: frame {} for a patch node: {e}", index + 1);
                return 0;
            }
            crate::badapple::media_cell(grey, rgba);
            for &slot in &self.cells {
                engine.set_media_cell(slot, rgba);
            }
            self.written = Some(key);
        }
        self.bits()
    }
}

/// Seconds for the scene ↔ game-world crossfade on enter/exit.
const GAME_FADE_SECS: f32 = 2.0;

/// The GAME storage buffer holds either two polar grids (previous + current
/// generation) or one DOOM frame, whichever is larger.
const GAME_BUFFER_U32S: usize = {
    let grids = crate::game::GRID_MAX_THETA * crate::game::GRID_RINGS * 2;
    let raster = crate::doom::WIDTH * crate::doom::HEIGHT;
    if grids > raster { grids } else { raster }
};

/// How long "the game ended by itself" stays in status for the page that
/// started it to show.
const GAME_ENDED_SECS: f32 = 12.0;

// Nothing automatic turns on instantly (plans/no-hard-cuts.md): every on/off
// the show makes by itself rides one of these short envelopes instead of
// hard-cutting. How fast an operator's own changes land is up to their
// device's guardrail level (plans/guardrail-modes.md, `crate::guardrails`):
// layer toggles, the masters and the layer sliders slew at the rate of
// whoever last wrote them.

/// Seconds for the show ↔ test-frame crossfade on arm/disarm. Short enough not
/// to slow commissioning, long enough that the rig never snaps.
const TEST_FADE_SECS: f32 = 0.75;
/// Seconds for a layer toggle to fade on the Ready bus preview. Program
/// toggles fade at the toggling device's guardrail rate instead.
const LAYER_TOGGLE_SECS: f32 = 1.0;
/// Seconds for the rig to fade up from black when sACN output turns on.
/// Turning output OFF stays instant: termination packets are the point.
const OUTPUT_ON_SECS: f32 = 1.0;
/// Seconds for a freshly started Video source to fade into the mix. Stopping
/// is instant: the frame data is cleared the moment the source goes away.
const VIDEO_FADE_SECS: f32 = 1.0;

// Sustained-underperformance warning (plans/show-feedback-2026-09.md E11).
/// Render load (share of the second spent rendering) that counts as unhealthy.
const LOAD_WARN_PCT: u32 = 85;
/// Frames delivered under this fraction of the target rate count as starved.
const LOAD_WARN_FPS_RATIO: f32 = 0.85;
/// Unhealthy seconds in a row before the warning trips.
const LOAD_WARN_SECS: u32 = 8;
/// Late frames in one second that make it an unhealthy second: a few visible
/// hitches a second is a stutter even when the average load is low.
const LOAD_WARN_LATE_PER_SEC: u32 = 3;
/// A frame this many intervals long gets its breakdown logged…
const SLOW_FRAME_LOG_RATIO: f32 = 2.0;
/// …at most this often.
const SLOW_FRAME_LOG_EVERY: Duration = Duration::from_secs(10);

/// Scale a frame of perceptual RGB bytes by an eased 0..1 mix (smoothstep is
/// applied here so callers track a plain linear envelope). Used to fade the
/// wire up from black without touching the previewed frame.
fn scale_frame(rgb: &[u8], linear: f32, out: &mut Vec<u8>) {
    let p = linear.clamp(0.0, 1.0);
    let mix = p * p * (3.0 - 2.0 * p);
    out.clear();
    out.reserve(rgb.len());
    out.extend(rgb.iter().map(|&b| (b as f32 * mix + 0.5) as u8));
}

/// The engine-local side of game mode: the simulation plus the two packed
/// grid snapshots the shader interpolates between. Owned by the frame loop
/// (like `patch_rt`); `SharedState::game` is only the control surface.
struct GameRuntime {
    kind: crate::game::GameKind,
    sim: crate::game::GameSim,
    prev: Vec<u32>,
    next: Vec<u32>,
    last_tick: Instant,
    /// Current generation interval in seconds (follows the beat when confident).
    interval: f32,
    /// Grid changed (tick / injection / creation) — upload this frame.
    dirty: bool,
}

/// Preserve the steady-state ping-pong renderer, but let an asynchronous
/// transport event pay for one extra dispatch to receive the frame it just
/// changed instead of the previous one.
fn render_with_urgency<'a>(
    engine: &'a mut Engine,
    inputs: &FrameInputs,
    urgent: bool,
) -> anyhow::Result<Option<&'a [u8]>> {
    if urgent {
        let _ = engine.render(inputs)?;
    }
    engine.render(inputs)
}

impl GameRuntime {
    fn new(kind: crate::game::GameKind, theta: usize, species: u8, seed: u64, time: f32) -> Self {
        let sim = crate::game::GameSim::new(kind, theta, crate::game::GRID_RINGS, species, seed);
        let cells = sim.pack_cells(time);
        Self {
            kind,
            sim,
            prev: cells.clone(),
            next: cells,
            last_tick: Instant::now(),
            interval: 0.35,
            dirty: true,
        }
    }
}

fn run_frames(state: &Arc<SharedState>, engine: &mut Engine) {
    let mut sacn = match SacnSender::new() {
        Ok(s) => Some(s),
        Err(e) => {
            log::error!("sACN socket unavailable: {e}");
            state.status.lock().sacn_error = Some(format!("sACN socket unavailable: {e}"));
            None
        }
    };

    let mut epoch = u32::MAX;
    let mut address_epoch = u64::MAX;
    let mut output_cfg_key = String::new();
    // Phases live in SharedState so a handover can transplant them; the engine
    // loop is their only writer.
    let mut layer_phases: Vec<f64> = state.layer_phases.lock().clone();
    let mut layer_walks: Vec<LayerWalk> = Vec::new();
    let mut walk_rng = WalkRng::new();
    let mut last_frame = Instant::now();
    // Accumulator schedule: `next_sacn += interval` (not `= now`) so the sACN rate
    // never beats against the render tick — that aliasing showed up in sACNView as
    // an unsteady frame rate.
    let mut next_sacn = Instant::now();
    // Edge-detects output going off, which is when the stream gets terminated.
    let mut was_sending = false;
    // Wire-side meter and the light-path sample clock (`lightpath.rs`).
    let mut wire_meter = crate::lightpath::WireMeter::default();
    // Output stopped silently (a peer carries the stream on) and has not
    // resumed: the light path reports it as a hold.
    let mut silent_stopped = false;
    let mut last_status = Instant::now();
    let mut fps_ema = 0.0f32;
    let mut frame_ms_ema = 0.0f32;
    let mut frame_number: u64 = 0;
    let mut low_latency_render_seq = state.low_latency_render_seq.load(Ordering::Acquire);
    let mut video_revision: u64 = u64::MAX;
    // Linear 0..1 ramp for the Video layer's fade-in (VIDEO_FADE_SECS).
    let mut video_env = 0.0f32;
    // A second independent render bus keeps the outgoing renderer alive during
    // arbitrary layer/patch handoffs. It owns its own GPU buffers/pipeline and
    // patch evaluator; the CPU only mixes the two completed RGB frames.
    let mut outgoing_engine = match Engine::new(engine.npix) {
        Ok(bus) => Some(bus),
        Err(error) => {
            log::warn!(
                "second render bus unavailable; handoffs use held-frame fallback: {error:#}"
            );
            None
        }
    };
    // Ready is a persistent off-air renderer. Unlike the transition renderer it
    // exists before a take, so selecting a scene never has to touch Program in
    // order to produce an honest preview.
    let mut ready_engine = match Engine::new(engine.npix) {
        Ok(bus) => Some(bus),
        Err(error) => {
            log::warn!("ready render bus unavailable: {error:#}");
            None
        }
    };
    // Per-layer / per-patch-node thumbnails on a fourth, low-resolution bus.
    // Idle (no dispatches, no traffic) until a client subscribes.
    let mut mini_bus = minis::MiniBus::new(64 * minis::MINI_PIXELS);
    let mut ready_key = String::new();
    let mut ready_phases = Vec::<f64>::new();
    let mut ready_walks = Vec::<LayerWalk>::new();
    let mut ready_targets = Vec::<bool>::new();
    let mut ready_env = Vec::<f32>::new();
    let mut ready_enable_env = Vec::<f32>::new();
    let mut ready_walk_rng = WalkRng::new();
    let mut ready_next_flip = Instant::now();
    let mut ready_rgb = Vec::<u8>::new();
    let mut handoff_epoch = state.render_transition_epoch.load(Ordering::Relaxed);
    let mut ready_take_epoch = state.ready_take_epoch.load(Ordering::Relaxed);
    let mut handoff_started: Option<Instant> = None;
    let mut handoff_from = Vec::<u8>::new();
    let mut handoff_rgb = Vec::<u8>::new();
    let mut last_normal_rgb = Vec::<u8>::new();
    let mut last_render_bus: Option<RenderBusSnapshot> = None;
    let mut outgoing_render_bus: Option<RenderBusSnapshot> = None;
    let mut handoff_active = false;
    let mut handoff_progress = 0.0f32;

    // The show clock belongs to the backend, not a browser. `current_stack` and
    // `transition_from` are render-only snapshots; the durable selection/index
    // lives in AppConfig and is advanced below.
    let mut show_key = String::new();
    let mut scene_started = Instant::now();
    let mut current_stack: Option<crate::config::SavedStack> = None;
    let mut transition_from: Option<crate::config::SavedStack> = None;
    let mut advance_requested = false;
    let mut performance_event_index = 0usize;

    // Per-second buckets for the UI history bars (frames rendered / packets sent).
    let mut sec_start = Instant::now();
    let mut frames_this_sec: u32 = 0;
    let mut pkts_this_sec: u32 = 0;
    // Load, late frames and the slowest frame's stage breakdown.
    let mut timing = frame_timing::FrameTiming::default();
    let mut last_slow_log: Option<Instant> = None;
    // Consecutive unhealthy one-second buckets; the warning trips at
    // LOAD_WARN_SECS and clears on the first healthy one.
    let mut unhealthy_secs: u32 = 0;
    let mut load_warning = false;
    let mut fps_hist: std::collections::VecDeque<u32> = std::collections::VecDeque::new();
    let mut pps_hist: std::collections::VecDeque<u32> = std::collections::VecDeque::new();
    const HIST_LEN: usize = frame_timing::HIST_LEN;

    // Gray-code layer walk: at most one layer's on/off state changes per step, and
    // never fewer than `walk_min_layers` stay on. Fades via an opacity envelope so
    // entrances/exits are gentle.
    let mut layer_target: Vec<bool> = Vec::new();
    let mut layer_env: Vec<f32> = Vec::new();
    let mut next_flip = Instant::now();

    // Daily phase reset (`RenderConfig::phase_reset_at`): the wall clock is only
    // consulted once a second, and `primed` distinguishes a run that started
    // before today's reset hour from one that started after it.
    let mut next_phase_reset_check = Instant::now();
    let mut phase_reset_day: Option<chrono::NaiveDate> = None;
    let mut phase_reset_primed = false;

    // The active node-graph patch, compiled: (patch id, patch epoch) keys the
    // rebuild. See plans/node-graph.md.
    let mut patch_rt: Option<crate::patch::eval::Runtime> = None;
    // Its Debug nodes that Live shows (status `patch_taps`), while it runs.
    let mut patch_taps: Vec<crate::protocol::PatchTapInfo> = Vec::new();
    let mut patch_key: Option<(String, u32)> = None;
    let mut patch_shader: Option<std::sync::Arc<PatchShader>> = None;
    // The active patch's Still images, decoded, and which cells hold one.
    let mut patch_images: std::sync::Arc<Vec<(u32, Vec<u8>)>> = Default::default();
    let mut patch_image_mask: u32 = 0;
    let mut live_patch_id: Option<String> = None;
    // Companion preview program for the mini bus (per-node thumbnails).
    let mut patch_preview: Option<minis::PatchPreviewInfo> = None;
    // Patches build on their own thread (patch_build.rs): what is on air
    // keeps playing until the new one is ready (plans/seamless-patch-swap.md).
    let patch_builder = patch_build::PatchBuilder::new();
    let mut patch_building = false;
    // The engine `patch_shader` is installed on (a Take swaps engines).
    let mut patch_engine = 0u64;
    // The handoff bus's pipelines for `patch_shader`, built along with it, so
    // a crossfade away from this patch starts without a compile.
    let mut outgoing_standby: Option<(Arc<PatchShader>, BuiltPatch)> = None;
    // An agent's candidate auditioned on the Ready bus (`SharedState::audition`):
    // its own builder, so it never queues behind (or displaces) Program's.
    let audition_builder = patch_build::PatchBuilder::new();
    let mut audition_seq = 0u64;
    let mut audition_rt: Option<crate::patch::eval::Runtime> = None;
    let mut audition_installed = false;
    let mut audition_mask = 0u32;
    // Bad Apple nodes (plans/bad-apple.md): the media cells the on-air patch
    // and the auditioned candidate want the frame in, and what each engine
    // was last given.
    let mut patch_bad_apple = BadAppleCells::default();
    let mut audition_bad_apple = BadAppleCells::default();
    let mut bad_apple_grey = vec![0u8; crate::badapple::PIXELS];
    let mut bad_apple_rgba: Vec<u8> = Vec::new();

    // Hardware test mode: a CPU-generated frame that replaces the rendered one
    // on its way to sACN and the preview. See `testmode.rs`. Arm/disarm is a
    // crossfade, not a cut — the show keeps rendering underneath anyway, so
    // `test_mix` ramps between the two completed frames (plans/no-hard-cuts.md).
    let mut test_rgb: Vec<u8> = Vec::new();
    let mut test_mix = 0.0f32;
    let mut test_fade_rgb: Vec<u8> = Vec::new();

    // plans/no-hard-cuts.md: enable-toggle envelopes. Layers fade in/out of the
    // mix and the wire fades up from black when output turns on (`wire_rgb` is
    // its scratch buffer). plans/guardrail-modes.md: the masters and layer
    // sliders slew at the rate of whoever last wrote them (`control_rates`);
    // `None` until the first frame, which starts on the config.
    let mut layer_enable_env: Vec<f32> = Vec::new();
    let mut layer_slews: Vec<crate::guardrails::LayerSlew> = Vec::new();
    let mut control_rates = crate::guardrails::ControlRates::default();
    let mut master_env: Option<f32> = None;
    let mut speed_env: Option<f32> = None;
    let mut hue_env = 0.0f32;
    let mut floor_env: Option<f32> = None;
    // Seconds the current manual handoff takes: the manual transition time,
    // or longer when a Guided device asked for the change.
    let mut handoff_secs = 0.0f32;
    let mut output_env = 0.0f32;
    let mut wire_rgb: Vec<u8> = Vec::new();

    // Game mode (plans/game-mode.md): the loop owns the simulation, sampled
    // against the control surface each frame. `game_fade` ramps the scene ↔
    // game crossfade; the sim stays alive until fully faded out so stopping a
    // game is a fade, not a cut. Not transplanted on handover — a self-update
    // mid-game reseeds the world, which for a continuous ecosystem is fine.
    let mut game_rt: Option<GameRuntime> = None;
    let mut game_fade = 0.0f32;
    // Whether a game was wanted last frame: a start during the fade-out of a
    // stopped or ended game is a new game, not the old one resumed.
    let mut game_was_desired = false;
    let mut game_prev_beat = 0.0f32;
    // Bad Apple (plans/bad-apple.md): which deck the video follows.
    let mut bad_apple_follow = crate::badapple::DjFollow::default();

    // Beat taps and the operator beat pulse follow the lighting-time clock, which
    // can run at half/normal/double the detector's inferred tempo. Each audio
    // source's wrapped phase is unwrapped into a continuous beat total (a
    // backwards straddle counts back down rather than as an extra beat), and a
    // per-source follower turns whichever clock is selected into a phase that
    // never steps backwards (plans/beat-phase-lock.md).
    let mut raw_beat_unwrap = [phase_lock::PhaseUnwrap::default(); MAX_AUDIO_SOURCES];
    let mut beat_locks = [phase_lock::PhaseLock::default(); MAX_AUDIO_SOURCES];
    let mut manual_beat_phase = 0.0f32;
    let mut manual_beat_count = 0u64;
    let mut prev_beat_phase = [0.0f32; MAX_AUDIO_SOURCES];
    let mut last_beat_time = None;
    let mut last_timing_signature: Option<(u8, u32)> = None;
    let mut tap_angle: f32 = 0.0;
    let mut tap_beat_count: u64 = 0;
    let mut tap_spin_walk = LayerWalk::default();
    let mut dj_fade_position = 0.5f32;
    let mut dj_fade_activity = 0.0f32;
    let mut link_band_att = [0.0f32; 3];
    let mut master_drop = MasterDropDetector::default();
    let mut audio_brightness = AudioBrightnessFollower::default();

    #[cfg(feature = "shader-hot-reload")]
    let shader_dirty = Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(feature = "shader-hot-reload")]
    let _watcher = spawn_shader_watcher(shader_dirty.clone());

    while !state.shutdown.load(Ordering::Relaxed) {
        #[cfg(feature = "shader-hot-reload")]
        if shader_dirty.swap(false, Ordering::Relaxed) {
            if let Err(e) = engine.reload_shader() {
                let msg = format!("shader reload failed: {e:#}");
                log::error!("{msg}");
                let _ = state.events.send(ServerMsg::Error { message: msg });
            }
            if let Some(ready) = ready_engine.as_mut() {
                let _ = ready.reload_shader();
            }
        }

        // Reconfigure buffers + the sACN plan only when geometry/output change —
        // NOT on every config epoch bump (sliders would reset sequence numbers).
        let before_handoff = state.render_transition_epoch.load(Ordering::Relaxed);
        let before_ready_take = state.ready_take_epoch.load(Ordering::Relaxed);
        let mut cfg = state.config.read().clone();
        let requested_handoff = state.render_transition_epoch.load(Ordering::Relaxed);
        let requested_ready_take = state.ready_take_epoch.load(Ordering::Relaxed);
        if requested_handoff != before_handoff || requested_ready_take != before_ready_take {
            // An update crossed the first snapshot. Re-read after its write lock
            // released so an epoch can never be paired with the previous config.
            cfg = state.config.read().clone();
        }
        // The active node-graph patch: which one should run, and whether its
        // build has landed. A crossfade asked for while a patch builds waits
        // for it, so it starts from what is on air and fades to the new patch
        // rather than to more of the old one.
        let patch_epoch = state.patch_epoch.load(Ordering::Relaxed);
        let wanted = cfg.active_patch.clone().map(|id| (id, patch_epoch));
        let landed = patch_builder.try_take().filter(|done| {
            patch_building && patch_key == wanted && wanted.as_ref() == Some(&done.key)
        });
        if landed.is_some() {
            patch_building = false;
        }
        let patch_settling = wanted.is_some() && (wanted != patch_key || patch_building);
        if requested_handoff != handoff_epoch && !patch_settling {
            handoff_epoch = requested_handoff;
            handoff_secs = cfg.render.manual_transition_secs.max(f32::from_bits(
                state.transition_min_secs.load(Ordering::Relaxed),
            ));
            if handoff_secs > 0.001 && !last_normal_rgb.is_empty() {
                handoff_from.clone_from(&last_normal_rgb);
                handoff_started = Some(Instant::now());
                handoff_active = true;
                handoff_progress = 0.0;
                outgoing_render_bus = last_render_bus.take();
                if let Some(bus) = outgoing_render_bus.as_mut() {
                    let video = state.video.lock();
                    if video.active && !video.rgba.is_empty() {
                        bus.inputs.video_upload = Some(video.rgba.clone());
                    }
                }
                let mut setup_failed = false;
                if let (Some(bus), Some(outgoing)) =
                    (outgoing_render_bus.as_ref(), outgoing_engine.as_mut())
                {
                    outgoing.ensure_capacity(cfg.geometry.pixel_count() as u32);
                    // The standby built with the outgoing patch, when it is
                    // the one; otherwise (it was still building) compile now.
                    let installed = match (bus.patch_shader.as_deref(), outgoing_standby.as_ref()) {
                        (Some(shader), Some((built_for, built))) if **built_for == *shader => {
                            outgoing.install_patch(built.clone())
                        }
                        (shader, _) => outgoing.set_patch_shader(shader),
                    };
                    if let Err(error) = installed {
                        log::warn!("outgoing patch bus could not compile: {error:#}");
                        setup_failed = true;
                    } else {
                        // Same Still images, in the outgoing engine's own buffer.
                        outgoing.set_patch_images(&bus.patch_images);
                        // Prime ping-pong readback so the first mixed frame can
                        // use moving output rather than a one-tick-old hold.
                        let _ = outgoing.render(&bus.inputs);
                    }
                }
                if setup_failed {
                    outgoing_render_bus = None;
                }
            } else {
                handoff_started = None;
                handoff_active = false;
                handoff_progress = 1.0;
                outgoing_render_bus = None;
            }
        }
        if requested_ready_take != ready_take_epoch {
            ready_take_epoch = requested_ready_take;
            if audition_installed && let Some(ready) = ready_engine.as_mut() {
                // The crew took Ready: the candidate leaves the bus before it
                // becomes Program's.
                let _ = ready.set_patch_shader(None);
                audition_installed = false;
                audition_rt = None;
                *state.audition_landed.lock() =
                    Some((audition_seq, Some("the crew took Ready while it was checked".into())));
            }
            if let Some(ready) = ready_engine.as_mut() {
                // Exchange the actual renderers and their animation state. The
                // scene seen on Bus B therefore arrives on Program at the same
                // phase instead of being reconstructed at Take time.
                std::mem::swap(engine, ready);
                std::mem::swap(&mut layer_phases, &mut ready_phases);
                std::mem::swap(&mut layer_walks, &mut ready_walks);
                std::mem::swap(&mut layer_target, &mut ready_targets);
                std::mem::swap(&mut layer_env, &mut ready_env);
                std::mem::swap(&mut layer_enable_env, &mut ready_enable_env);
                std::mem::swap(&mut walk_rng, &mut ready_walk_rng);
                std::mem::swap(&mut next_flip, &mut ready_next_flip);
                ready_key = cfg
                    .ready_stack
                    .as_ref()
                    .and_then(|stack| serde_json::to_string(stack).ok())
                    .unwrap_or_default();
            }
        }
        let current_epoch = state.epoch();
        // A controller found, moved or re-read re-plans the sender just like a
        // config change does (see `addressing`).
        let current_address_epoch = state.address_epoch.load(Ordering::SeqCst);
        if current_epoch != epoch || current_address_epoch != address_epoch {
            epoch = current_epoch;
            address_epoch = current_address_epoch;
            let key = format!(
                "{}#{current_address_epoch}",
                serde_json::to_string(&(&cfg.geometry, &cfg.output)).unwrap_or_default()
            );
            if key != output_cfg_key {
                output_cfg_key = key;
                engine.ensure_capacity(cfg.geometry.pixel_count() as u32);
                if let Some(outgoing) = outgoing_engine.as_mut() {
                    outgoing.ensure_capacity(cfg.geometry.pixel_count() as u32);
                }
                if let Some(ready) = ready_engine.as_mut() {
                    ready.ensure_capacity(cfg.geometry.pixel_count() as u32);
                }
                if let Some(s) = sacn.as_mut() {
                    let routes = crate::addressing::plan_routes(
                        &cfg.geometry,
                        &cfg.output,
                        &state.addresses.read(),
                        crate::addressing::unix_now(),
                    );
                    s.configure(&cfg.geometry, &cfg.output, &routes);
                    let mut st = state.status.lock();
                    st.sacn_universes = s.universe_count();
                    st.sacn_error = s.error_message();
                }
            }
        }
        // Build (or drop) the active node-graph patch when it changes: a
        // different id, or a patch-file edit (patch_epoch bump). Until the
        // build lands, what is on air keeps playing. A bad live edit keeps
        // the last good pipeline for that same patch on screen.
        if wanted != patch_key {
            patch_key = wanted.clone();
            match &wanted {
                None => {
                    patch_building = false;
                    patch_rt = None;
                    patch_shader = None;
                    live_patch_id = None;
                    patch_preview = None;
                    outgoing_standby = None;
                    let _ = engine.set_patch_shader(None);
                    state.status.lock().patch_error = None;
                }
                Some(key) => {
                    // A topology rebuild invalidates queued values from the old
                    // Runtime. New values will be delivered on following frames.
                    state.patch_params.lock().clear();
                    let running = patch_shader
                        .clone()
                        .filter(|_| patch_engine == engine.id())
                        .zip(patch_preview.as_ref().map(|p| p.shader.clone()));
                    patch_builder.request(patch_build::Request {
                        key: key.clone(),
                        program: engine.patch_compiler(),
                        minis: mini_bus.patch_compiler(),
                        outgoing: outgoing_engine.as_ref().map(Engine::patch_compiler),
                        running,
                        doc: None,
                    });
                    patch_building = true;
                }
            }
        }
        if let Some(patch_build::Done {
            key: (id, built_epoch),
            result,
        }) = landed
        {
            let retain_last_good = live_patch_id.as_deref() == Some(id.as_str());
            // A fork of the patch on air taking its place: same nodes, so it
            // carries on from the source's timers and phases.
            let forked_from_live = {
                let mut fork = state.patch_fork.lock();
                let hit = fork.as_ref().is_some_and(|(new, source)| {
                    *new == id && live_patch_id.as_deref() == Some(source.as_str())
                });
                if fork.as_ref().is_some_and(|(new, _)| *new == id) {
                    *fork = None;
                }
                hit
            };
            match result {
                Ok(ready) => 'install: {
                    let minis_built;
                    if let Some(pipelines) = ready.pipelines {
                        if let Err(error) = engine.install_patch(pipelines.program) {
                            // A Take swapped the program bus while this built:
                            // build again, for the bus on air now.
                            log::info!("patch built for another bus ({error:#}); rebuilding");
                            patch_key = None;
                            break 'install;
                        }
                        patch_engine = engine.id();
                        minis_built = pipelines.minis;
                        outgoing_standby = pipelines
                            .outgoing
                            .map(|built| (ready.shader.clone(), built));
                    } else {
                        // Same shaders: the thumbnail bus's pipelines carry
                        // over (it may not have installed them yet).
                        minis_built = patch_preview.as_ref().and_then(|p| p.prebuilt.clone());
                    }
                    patch_image_mask = engine.set_patch_images(&ready.images);
                    patch_bad_apple = BadAppleCells::new(&ready.prog);
                    patch_images = Arc::new(ready.images);
                    // `prog.doc` is the patch with sub-patches inlined: what
                    // every node index below refers to.
                    let prog = ready.prog;
                    let node_ids = prog.preview_keys();
                    patch_preview = Some(minis::PatchPreviewInfo {
                        key: format!("{id}:{built_epoch}"),
                        shader: ready.preview,
                        prebuilt: minis_built,
                        detail_slots: prog
                            .full_keys()
                            .iter()
                            .map(|key| node_ids.iter().position(|n| n == key).map(|i| i as u16))
                            .collect(),
                        node_ids,
                        scalar_refs: prog
                            .preview_scalars
                            .iter()
                            .map(|(n, port)| (prog.doc.nodes[*n].id.clone(), port.to_string()))
                            .collect(),
                        scalar_nodes: prog.preview_scalars.clone(),
                    });
                    patch_shader = Some(ready.shader);
                    patch_taps = crate::patch::codegen::live_taps(&prog)
                        .into_iter()
                        .map(|t| crate::protocol::PatchTapInfo {
                            id: t.id,
                            label: t.label,
                            shape: t.shape,
                        })
                        .collect();
                    let mut rt = crate::patch::eval::Runtime::new(prog);
                    // Re-saving the patch on air (a knob turn, a new node)
                    // must not restart its timers and phases: the rebuilt
                    // runtime inherits them. So does a fork replacing it.
                    if (retain_last_good || forked_from_live) && let Some(old) = patch_rt.as_ref() {
                        rt.adopt_state(old);
                    } else {
                        // A patch put on air anew wanders a new way, so an
                        // idle show coming back to it does not repeat itself.
                        rt.reseed_walks(fresh_seed());
                    }
                    patch_rt = Some(rt);
                    *state.patch_landed.lock() = Some((id.clone(), built_epoch, None));
                    live_patch_id = Some(id);
                    state.status.lock().patch_error = None;
                }
                Err(message) => {
                    log::error!("{message}");
                    let _ = state.events.send(ServerMsg::Error {
                        message: message.clone(),
                    });
                    // Whatever is on air stays on air: an edit of it keeps its
                    // last good pipeline, and a new patch that cannot build
                    // never replaces the one playing (or the stack). The
                    // config goes back to what plays, so every screen agrees.
                    *state.patch_landed.lock() = Some((id.clone(), built_epoch, Some(message.clone())));
                    state.status.lock().patch_error = Some(message);
                    if !retain_last_good {
                        let playing = live_patch_id.clone();
                        state.update_config(move |c| {
                            if c.active_patch.as_deref() == Some(id.as_str()) {
                                c.active_patch = playing;
                            }
                        });
                    }
                }
            }
        }

        // An agent's candidate on the Ready bus: build it there, then render
        // it off-air in place of the operator's Ready look until the
        // audition ends (agent::gate).
        let wanted_audition = state.audition.lock().as_ref().map(|a| (a.seq, a.doc.clone()));
        match wanted_audition {
            Some((seq, doc)) if seq != audition_seq => {
                audition_seq = seq;
                audition_rt = None;
                match ready_engine.as_ref() {
                    Some(ready) => audition_builder.request(patch_build::Request {
                        key: (String::new(), seq as u32),
                        program: ready.patch_compiler(),
                        minis: None,
                        outgoing: None,
                        running: None,
                        doc: Some(doc),
                    }),
                    None => {
                        *state.audition_landed.lock() = Some((seq, Some("the Ready bus is not running".into())));
                    }
                }
            }
            None if audition_seq != 0 => {
                audition_seq = 0;
                audition_rt = None;
                if audition_installed {
                    if let Some(ready) = ready_engine.as_mut() {
                        let _ = ready.set_patch_shader(None);
                    }
                    audition_installed = false;
                    // The operator's Ready look starts over on its own bus.
                    ready_key.clear();
                }
            }
            _ => {}
        }
        if let Some(done) = audition_builder.try_take()
            && audition_seq != 0
            && done.key.1 == audition_seq as u32
        {
            let error = match (done.result, ready_engine.as_mut()) {
                (Err(message), _) => Some(message),
                (Ok(_), None) => Some("the Ready bus is not running".into()),
                (Ok(built), Some(ready)) => match built.pipelines {
                    None => Some("the candidate built no pipelines".into()),
                    Some(pipelines) => match ready.install_patch(pipelines.program) {
                        Err(error) => Some(format!("{error:#}")),
                        Ok(()) => {
                            audition_installed = true;
                            audition_mask = ready.set_patch_images(&built.images);
                            audition_bad_apple = BadAppleCells::new(&built.prog);
                            let mut rt = crate::patch::eval::Runtime::new(built.prog);
                            rt.reseed_walks(fresh_seed());
                            audition_rt = Some(rt);
                            None
                        }
                    },
                },
            };
            *state.audition_landed.lock() = Some((audition_seq, error));
        }

        if state.phases_transplanted.swap(false, Ordering::SeqCst) {
            layer_phases = state.layer_phases.lock().clone();
        }
        // Pace the loop.
        let target_dt = Duration::from_secs_f32(1.0 / cfg.render.fps.clamp(1.0, 240.0));
        let elapsed = last_frame.elapsed();
        if elapsed < target_dt {
            let remaining = target_dt - elapsed;
            if remaining > Duration::from_millis(2) {
                std::thread::sleep(remaining - Duration::from_millis(2));
            }
            while last_frame.elapsed() < target_dt {
                std::hint::spin_loop();
            }
        }
        let now = Instant::now();
        // `elapsed` (before the wait) is everything the loop did since the
        // previous frame began; `now - last_frame` is when this one began.
        timing.frame_started(elapsed, now - last_frame, target_dt);
        let dt = (now - last_frame).as_secs_f32();
        last_frame = now;

        // Hardware test mode. Sampled once per frame so the substitution below
        // and the status published to every client describe the same frame.
        // Auto-exit is enforced here: it is the only place guaranteed to keep
        // running whether or not a client is connected.
        let (test_active, test_cfg, test_t, test_status, test_expired) = {
            let mut test = state.test.lock();
            let expired = test.expired();
            if expired {
                test.active = false;
                log::info!("test mode auto-exit after {} s", test.cfg.auto_exit_secs);
            }
            let status = crate::protocol::TestModeStatus {
                active: test.active,
                summary: crate::testmode::summary(
                    &test.cfg,
                    cfg.geometry.pixels_per_spoke,
                    test.elapsed(),
                ),
                expires_secs: test.remaining(),
                config: test.cfg.clone(),
                blocked_by_show: cfg.running_show().map(|p| p.name.clone()),
            };
            (
                test.active,
                test.cfg.clone(),
                test.elapsed(),
                status,
                expired,
            )
        };
        if test_expired {
            state.broadcast_state();
        }
        // Linear ramp; `eased_crossfade` applies the smoothstep. Auto-exit
        // lands here too, so even a forgotten rig fades back to the show.
        test_mix = (test_mix + if test_active { dt } else { -dt } / TEST_FADE_SECS).clamp(0.0, 1.0);

        // Resolve the active timed show and build a temporary layer stack. During
        // a transition the shader composes both scenes independently, then mixes
        // their completed colors. After the fade, incoming animation phases are
        // shifted down so finishing a transition never causes a motion jump.
        let scheduled = cfg.running_show().map(|p| {
            let index = (cfg.show_scheduler.current_index as usize).min(p.entries.len() - 1);
            (p, index, &p.entries[index])
        });
        let mut show_status = ScheduledShowStatus::default();
        let mut render_layers = cfg.layers.clone();
        let mut render_master_brightness = cfg.render.master_brightness;
        let mut render_master_speed = cfg.render.master_speed;
        let mut render_walk_enabled = cfg.render.walk_enabled;
        let mut render_walk_layers = cfg.render.walk_layers;
        let mut render_walk_min_layers = cfg.render.walk_min_layers;
        let mut render_walk_speed = cfg.render.walk_speed;
        let mut render_walk_depth = cfg.render.walk_depth;
        let mut render_transition_split = 0usize;
        let mut render_transition_active = false;
        let mut render_transition_progress = 0.0f32;

        if let Some((playlist, index, entry)) = scheduled {
            // Timing edits should take effect without restarting the current cue;
            // identity/index changes are the actual transition boundary.
            let key = format!("{}:{index}:{}", playlist.id, entry.id);
            let scene_changed = key != show_key;
            if scene_changed {
                let previous = current_stack
                    .take()
                    .unwrap_or_else(|| stack_from_config(&cfg));
                transition_from = Some(previous);
                let target_stack = entry
                    .performance
                    .as_ref()
                    .map(|performance| performance.initial_stack.clone())
                    .unwrap_or_else(|| entry.stack.clone());
                current_stack = Some(target_stack);
                show_key = key;
                scene_started = now;
                state.recorder.system(
                    "show_advance",
                    serde_json::json!({
                        "show": playlist.name,
                        "index": index,
                        "entry": entry.name,
                        "transition_secs": entry.transition_secs,
                    }),
                );
                advance_requested = false;
                performance_event_index = 0;

                // Make the scheduled target the actual live config too. Controllers
                // now show (and edit) the scene that the renderer is using instead
                // of a stale stack left over from before the journey started.
                let target = entry.stack.clone();
                let performance = entry.performance.clone();
                state.update_config(move |c| {
                    let stack = performance
                        .as_ref()
                        .map(|item| &item.initial_stack)
                        .unwrap_or(&target);
                    apply_stack_to_config(c, stack);
                    if let Some(performance) = performance {
                        c.active_patch = performance.initial_patch;
                    }
                });
            } else {
                // Config edits made while a cue is running are edits to that cue's
                // effective live stack. The embedded playlist snapshot stays intact.
                current_stack = Some(stack_from_config(&cfg));
            }

            let target = current_stack.as_ref().expect("scheduled stack");
            render_master_speed = target.master_speed;
            render_walk_enabled = target.walk_enabled;
            render_walk_layers = target.walk_layers;
            render_walk_min_layers = target.walk_min_layers;
            render_walk_speed = target.walk_speed;
            render_walk_depth = target.walk_depth;

            let elapsed = scene_started.elapsed().as_secs_f32();
            if let Some(performance) = &entry.performance {
                while let Some(event) = performance.events.get(performance_event_index) {
                    if event.at_secs > elapsed {
                        break;
                    }
                    replay_performance_action(state, &event.action);
                    performance_event_index += 1;
                }
            }
            let transition_secs = entry.transition_secs.clamp(0.0, 300.0);
            let linear = if transition_secs <= 0.001 {
                1.0
            } else {
                (elapsed / transition_secs).clamp(0.0, 1.0)
            };
            let fade = linear * linear * (3.0 - 2.0 * linear);
            render_master_brightness =
                transition_from
                    .as_ref()
                    .map_or(target.master_brightness, |previous| {
                        previous.master_brightness
                            + (target.master_brightness - previous.master_brightness) * fade
                    });

            if linear >= 1.0 && transition_from.is_some() {
                let old_len = transition_from
                    .as_ref()
                    .map_or(0, |s| s.layers.len().min(MAX_LAYERS));
                for i in 0..target.layers.len().min(MAX_LAYERS) {
                    if old_len + i < layer_phases.len() {
                        layer_phases[i] = layer_phases[old_len + i];
                        layer_walks[i] = layer_walks[old_len + i].clone();
                        layer_target[i] = layer_target[old_len + i];
                        layer_env[i] = layer_env[old_len + i];
                    }
                    if old_len + i < layer_enable_env.len() {
                        layer_enable_env[i] = layer_enable_env[old_len + i];
                    }
                }
                transition_from = None;
            }

            (render_layers, render_transition_split) =
                transition_layers(transition_from.as_ref(), target);
            render_transition_active = transition_from.is_some();
            render_transition_progress = fade;

            let duration = entry
                .performance
                .as_ref()
                .map(|performance| performance.duration_secs)
                .unwrap_or(entry.duration_secs)
                .clamp(0.1, 86_400.0);
            show_status = ScheduledShowStatus {
                enabled: true,
                playlist_id: playlist.id.clone(),
                playlist_name: playlist.name.clone(),
                scene_name: entry.name.clone(),
                index: index as u32,
                total: playlist.entries.len() as u32,
                remaining_secs: (duration - elapsed).max(0.0),
                transition_progress: if linear < 1.0 { fade } else { 0.0 },
            };

            if elapsed >= duration && !advance_requested {
                advance_requested = true;
                let playlist_id = playlist.id.clone();
                let is_last = index + 1 >= playlist.entries.len();
                let repeat = playlist.repeat;
                let hold = target.clone();
                state.update_config(move |c| {
                    if is_last && !repeat {
                        c.layers = hold.layers;
                        c.render.master_brightness = hold.master_brightness;
                        c.render.master_speed = hold.master_speed;
                        c.render.walk_enabled = hold.walk_enabled;
                        c.render.walk_layers = hold.walk_layers;
                        c.render.walk_min_layers = hold.walk_min_layers;
                        c.render.walk_speed = hold.walk_speed;
                        c.render.walk_depth = hold.walk_depth;
                        c.show_scheduler.enabled = false;
                    } else if c.show_scheduler.active_playlist_id == playlist_id {
                        c.show_scheduler.current_index = if is_last { 0 } else { index as u32 + 1 };
                    }
                });
                // A repeating one-cue performance leaves current_index at zero;
                // clear the key so its event timeline starts again.
                if is_last && repeat {
                    show_key.clear();
                }
            }
        } else {
            show_key.clear();
            current_stack = None;
            transition_from = None;
            advance_requested = false;
            performance_event_index = 0;
        }

        // Guardrail rates: copy when a write moved them. A structural layer
        // edit, a scene transition or a Ready take snaps the layer slews (a
        // reorder is not a slider move).
        {
            let rates = state.control_rates.lock();
            if rates.version != control_rates.version {
                if rates.structure != control_rates.structure {
                    layer_slews.iter_mut().for_each(crate::guardrails::LayerSlew::snap);
                }
                control_rates = rates.clone();
            }
        }
        if render_transition_active {
            layer_slews.iter_mut().for_each(crate::guardrails::LayerSlew::snap);
        }
        layer_slews.resize(render_layers.len(), Default::default());
        {
            use crate::guardrails::{Control as C, slew};
            let speed = slew(
                speed_env.unwrap_or(render_master_speed),
                render_master_speed,
                control_rates.master(C::MasterSpeed),
                dt,
                false,
            );
            speed_env = Some(speed);
            render_master_speed = speed;
        }

        layer_phases.resize(render_layers.len(), 0.0);
        layer_walks.resize(render_layers.len(), LayerWalk::default());
        layer_target.resize(render_layers.len(), true);
        layer_env.resize(render_layers.len(), 1.0);
        // New slots from a scene transition are the incoming stack — the shader
        // already crossfades those, so they enter at full envelope. Any other
        // growth is an added layer (or first boot): start at zero and slide on.
        layer_enable_env.resize(
            render_layers.len(),
            if render_transition_active { 1.0 } else { 0.0 },
        );

        if let Some(bpm) = cfg.render.manual_bpm {
            let next = manual_beat_phase + dt * bpm.clamp(10.0, 400.0) / 60.0;
            manual_beat_count = manual_beat_count.wrapping_add(next.floor() as u64);
            manual_beat_phase = next.fract();
        }

        // Gather audio energy first. Timing is selected separately below so an
        // authoritative external clock can drive every layer without replacing
        // any layer's level/bands/waveform source.
        let audio_inputs: [crate::state::AudioFeatures; MAX_AUDIO_SOURCES] =
            std::array::from_fn(|i| *state.audio[i].lock());
        let brightness_levels: Vec<f32> = cfg
            .audio
            .sources
            .iter()
            .zip(audio_inputs.iter())
            .filter(|(source, features)| source.brightness_follows_audio && features.active)
            .map(|(_, features)| features.level)
            .collect();
        let audio_follow_brightness = audio_brightness.step(&brightness_levels, dt);
        let raw_beat_total: [f64; MAX_AUDIO_SOURCES] = std::array::from_fn(|i| {
            let a = &audio_inputs[i];
            if a.bpm <= 0.0 {
                raw_beat_unwrap[i].reset();
                0.0
            } else {
                raw_beat_unwrap[i].push(a.beat_phase)
            }
        });
        let clock_now = Instant::now();
        let clock_latency = cfg.rhythm.latency_ms.clamp(-500.0, 500.0);
        let midi_clock = state.midi_clock.lock().snapshot(clock_now, clock_latency);
        let (
            pioneer_clock,
            pioneer_label,
            pioneer_error,
            pioneer_devices,
            pioneer_network_devices,
            pioneer_visual,
        ) = {
            let link = state.pioneer_clock.lock();
            (
                link.snapshot(clock_now, clock_latency),
                link.player_label(),
                link.listen_error().to_owned(),
                link.devices(clock_now),
                link.network_devices(clock_now),
                link.visual_snapshot(clock_now),
            )
        };
        let midi_selected = cfg.rhythm.source == crate::config::RhythmSource::MidiClock;
        let pioneer_selected = cfg.rhythm.source == crate::config::RhythmSource::ProDjLink;
        let link_visual_active = pioneer_visual_signal_active(
            pioneer_selected,
            pioneer_clock.usable,
            pioneer_visual.active,
            !pioneer_devices.is_empty(),
        );
        let link_sound = if link_visual_active {
            let tracked = crate::rhythm::pioneer_sound(
                &pioneer_devices,
                &state.pioneer_tracks.lock(),
                pioneer_visual.player,
                pioneer_clock.beat_phase,
                clock_latency,
            );
            if tracked.level > 0.0 || !pioneer_devices.is_empty() {
                tracked
            } else {
                // Beat-only LINK implementations have neither player status nor
                // waveform metadata. The usable clock is still an honest proof
                // of playback, so do not make their visuals look disconnected.
                crate::rhythm::LinkSound {
                    level: crate::rhythm::pioneer_transport_energy(pioneer_clock.beat_phase),
                    ..Default::default()
                }
            }
        } else {
            crate::rhythm::LinkSound::default()
        };
        let link_energy = link_sound.level;
        let link_bands = link_sound.bands.unwrap_or_default();
        // The bands' ~0.25 s "attenuated" twins, as the audio path keeps them.
        let att_k = 1.0 - (-dt / 0.25).exp();
        for (att, band) in link_band_att.iter_mut().zip(link_bands) {
            *att += (band - *att) * att_k;
        }
        let dj_visual_active = link_visual_active;
        let dj_fade_target = match (pioneer_visual.deck_1_on_air, pioneer_visual.deck_2_on_air) {
            (true, false) => 0.0,
            (false, true) => 1.0,
            // Both decks on-air represents the middle of a blend. If neither
            // flag is available, keep the last visual position stationary.
            (true, true) => 0.5,
            (false, false) => dj_fade_position,
        };
        // The on-air flags are discrete, so ease their transitions into a moving
        // additive ribbon. Activity follows motion and then decays; it never
        // controls the base composition's brightness.
        let previous_dj_fade_position = dj_fade_position;
        dj_fade_position += (dj_fade_target - dj_fade_position) * (dt / 0.9).min(1.0);
        let dj_fade_motion = ((dj_fade_position - previous_dj_fade_position) / dt.max(0.001))
            .abs()
            .clamp(0.0, 1.0);
        dj_fade_activity = (dj_fade_activity * (-dt / 0.55).exp()).max(dj_fade_motion);
        let external_selected = midi_selected || pioneer_selected;
        let external_clock = if pioneer_selected {
            pioneer_clock
        } else {
            midi_clock
        };
        let fallback_index =
            (cfg.rhythm.fallback_audio_source as usize).min(MAX_AUDIO_SOURCES.saturating_sub(1));
        let master_audio = &audio_inputs[fallback_index];
        let master_level = hybrid_audio_level(
            master_audio.active,
            master_audio.level,
            pioneer_selected,
            external_clock.usable,
            link_energy,
        );
        let (master_drop_brightness, master_drop_triggered) =
            master_drop.step(master_level, pioneer_selected && external_clock.usable, dt);
        if master_drop_triggered {
            // A short inward edge makes the cut legible before the global envelope
            // reaches near-black. The envelope itself is applied to every output.
            state.trigger_effect(crate::layers::EffectCfg {
                kind: crate::layers::EffectKind::Collapse,
                intensity: 1.35,
                size: 1.4,
                radius: 0.5,
                hue: -1.0,
                duration: 0.45,
                ..Default::default()
            });
            state.push_pioneer_debug(
                "visual",
                0,
                "large master-audio drop → collapse + blackout",
                std::collections::BTreeMap::from([
                    ("event".into(), "master audio drop".into()),
                    (
                        "effects".into(),
                        "collapse + global brightness envelope".into(),
                    ),
                    ("audio_source".into(), fallback_index.to_string()),
                    ("level".into(), format!("{master_level:.4}")),
                    ("target_brightness".into(), "0.015".into()),
                ]),
            );
        }

        // Which clock drives the lights, and whether it (or the beat-time
        // division) just changed: a switch is a deliberate discontinuity, so
        // the phase lock snaps and beat events skip the frame.
        let timing_signature = if cfg.render.manual_bpm.is_some() {
            (1, 0)
        } else if external_selected && external_clock.usable {
            (2, 0)
        } else if external_selected && cfg.rhythm.fallback_to_audio {
            (3, fallback_index as u32)
        } else if external_selected {
            (4, 0)
        } else {
            (0, 0)
        };
        let beat_time_changed = last_beat_time != Some(cfg.render.beat_time)
            || last_timing_signature != Some(timing_signature);
        last_beat_time = Some(cfg.render.beat_time);
        last_timing_signature = Some(timing_signature);

        let mut audio = [AudioUniform::default(); MAX_AUDIO_SOURCES];
        for (i, a) in audio_inputs.iter().enumerate() {
            // The selected source's beat position as a continuous total.
            let (source_total, base_bpm) = match cfg.render.manual_bpm {
                Some(bpm) => (
                    manual_beat_count as f64 + f64::from(manual_beat_phase),
                    bpm.clamp(10.0, 400.0),
                ),
                None if external_selected && external_clock.usable => (
                    external_clock.beat_count as f64 + f64::from(external_clock.beat_phase),
                    external_clock.bpm,
                ),
                None if external_selected && cfg.rhythm.fallback_to_audio => (
                    raw_beat_total[fallback_index],
                    audio_inputs[fallback_index].bpm,
                ),
                None if external_selected => (0.0, 0.0),
                None => (raw_beat_total[i], a.bpm),
            };
            // Half-time needs the beat parity, so it locks across two beats.
            let quantum = if cfg.render.beat_time == crate::config::BeatTime::Half {
                2.0
            } else {
                1.0
            };
            let locked_total =
                beat_locks[i].step(source_total, base_bpm, dt, quantum, beat_time_changed);
            let (base_phase, base_count) = phase_lock::split_total(locked_total);
            let ([bass, mid, treble], [bass_att, mid_att, treble_att], onset) = hybrid_bands(
                a,
                pioneer_selected,
                external_clock.usable,
                &link_sound,
                link_band_att,
            );
            audio[i] = AudioUniform {
                // LINK supplies phase/BPM below, but a configured interface
                // remains the amplitude source. Fall back to analyzed-track
                // energy only when that audio source is not live.
                level: hybrid_audio_level(
                    a.active,
                    a.level,
                    pioneer_selected,
                    external_clock.usable,
                    link_energy,
                ),
                bass,
                mid,
                treble,
                onset,
                beat_phase: effective_beat_phase(base_phase, base_count, cfg.render.beat_time),
                bpm: base_bpm * cfg.render.beat_time.multiplier(),
                // Manual and transport clocks are authoritative. In particular,
                // DJ LINK must not depend on an unrelated audio input's confidence.
                bpm_conf: if cfg.render.manual_bpm.is_some()
                    || (external_selected && external_clock.usable)
                {
                    1.0
                } else if external_selected && cfg.rhythm.fallback_to_audio {
                    audio_inputs[fallback_index].bpm_conf
                } else {
                    a.bpm_conf
                },
                bass_att,
                mid_att,
                treble_att,
                _pad2: 0.0,
            };
        }

        // Waveform + spectrum arrays for the GPU (see Waveform/Spectrum layers).
        let mut scope_data = vec![0.0f32; SCOPE_FLOATS * MAX_AUDIO_SOURCES];
        for (i, s) in state.scope.iter().enumerate() {
            let s = s.lock();
            let base = i * SCOPE_FLOATS;
            scope_data[base..base + 256].copy_from_slice(&s.wave);
            scope_data[base + 256..base + SCOPE_FLOATS].copy_from_slice(&s.spectrum);
        }
        let control = *state.control.lock();
        let walk_tau = 45.0 / render_walk_speed.clamp(0.05, 20.0);

        // Beat taps: on each detected beat (phase wrap) of the chosen source, fire
        // a burst at a point orbiting the ring — the automated spiral-tap.
        let bt = &cfg.beat_taps;
        for (i, a) in audio.iter().enumerate() {
            let wrapped = !beat_time_changed && a.beat_phase < prev_beat_phase[i] - 0.5;
            prev_beat_phase[i] = a.beat_phase;
            // Unconfident beats are noise: no beat events (UI pulse), no beat taps.
            let confident = a.bpm_conf >= 0.35;
            if wrapped && a.bpm > 0.0 && confident && i < cfg.audio.sources.len() {
                let _ = state.events.send(crate::protocol::ServerMsg::Beat {
                    source: i as u32,
                    bpm: a.bpm,
                });
            }
            if !bt.enabled
                || i != bt.audio_source as usize
                || !wrapped
                || a.bpm <= 0.0
                || !confident
            {
                continue;
            }
            tap_beat_count += 1;
            // Optional slow drift of the spin rate (reuses the OU walk noise), so
            // the spiral tightens and loosens over minutes.
            let spin = if bt.vary {
                walk_step(&mut tap_spin_walk, &mut walk_rng, 60.0 / a.bpm, walk_tau);
                bt.spin * (tap_spin_walk.offsets[0] * 0.6).exp()
            } else {
                bt.spin
            };
            tap_angle =
                (tap_angle + spin * std::f32::consts::TAU).rem_euclid(std::f32::consts::TAU);
            if tap_beat_count.is_multiple_of(bt.every.max(1) as u64) {
                state.trigger_effect(crate::layers::EffectCfg {
                    kind: crate::layers::EffectKind::Burst,
                    angle: tap_angle,
                    radius: bt.radius.clamp(0.0, 1.0),
                    intensity: bt.intensity.clamp(0.0, 2.0),
                    size: 1.0,
                    hue: bt.hue,
                    duration: 0.0,
                    ..Default::default()
                });
            }

            // DJ LINK always contributes restrained musical structure from its
            // authoritative master clock. This cannot depend on local input level:
            // in headphone-only sets the default Mac microphone measures the room,
            // not the DJ master mix. All of these transients remain additive.
            if pioneer_selected && cfg.active_patch.is_none() && !pioneer_visual.looping {
                let phrase_angle = if (tap_beat_count / 8).is_multiple_of(2) {
                    -std::f32::consts::FRAC_PI_2
                } else {
                    std::f32::consts::FRAC_PI_2
                };
                let clock_effect = |kind, angle, intensity, size, radius, hue, duration| {
                    state.trigger_effect(crate::layers::EffectCfg {
                        kind,
                        angle,
                        intensity,
                        size,
                        radius,
                        hue,
                        saturation: 0.85,
                        brightness: 1.0,
                        duration,
                        ..Default::default()
                    });
                };
                if tap_beat_count.is_multiple_of(4) {
                    clock_effect(
                        crate::layers::EffectKind::Swoosh,
                        phrase_angle,
                        0.38,
                        1.5,
                        0.82,
                        0.52,
                        0.9,
                    );
                }
                if tap_beat_count.is_multiple_of(8) {
                    clock_effect(
                        crate::layers::EffectKind::Burst,
                        -phrase_angle,
                        0.82,
                        1.2,
                        0.9,
                        0.88,
                        1.15,
                    );
                }
                if tap_beat_count.is_multiple_of(16) {
                    clock_effect(
                        crate::layers::EffectKind::Collapse,
                        0.0,
                        0.68,
                        1.15,
                        0.5,
                        0.72,
                        1.35,
                    );
                }
                if tap_beat_count.is_multiple_of(32) {
                    clock_effect(
                        crate::layers::EffectKind::Strobe,
                        0.0,
                        0.25,
                        1.0,
                        0.5,
                        -1.0,
                        0.16,
                    );
                }
            }
        }

        // Autopilot: evolve walk offsets (~minutes time scale) and render the
        // walked parameter values; the config itself is never modified.

        // Gray-code walk across which layers play: flip exactly one layer per step
        // among the user-enabled pool, keeping at least `walk_min_layers` on.
        let walk_layers_on = render_walk_enabled && render_walk_layers;
        let render_layer_limit = if render_transition_active {
            MAX_RENDER_LAYERS
        } else {
            MAX_LAYERS
        };
        if walk_layers_on && now >= next_flip {
            next_flip = now + Duration::from_secs_f32(walk_tau);
            let eligible: Vec<usize> = render_layers
                .iter()
                .enumerate()
                .take(render_layer_limit)
                .filter(|(_, l)| l.enabled)
                .map(|(i, _)| i)
                .collect();
            let min_on = (render_walk_min_layers as usize).min(eligible.len());
            let on_count = eligible.iter().filter(|i| layer_target[**i]).count();
            if !eligible.is_empty() {
                for _ in 0..8 {
                    let pick = eligible[(walk_rng.next_u64() % eligible.len() as u64) as usize];
                    if layer_target[pick] {
                        if on_count > min_on {
                            layer_target[pick] = false;
                            break;
                        }
                    } else {
                        layer_target[pick] = true;
                        break;
                    }
                }
            }
        }

        // Phase hygiene: zero every layer's accumulated phase once a day, at an
        // hour when the array cannot be seen. Kinds that can wrap or split their
        // phase don't need this; the noise-driven ones have no other cure. See
        // `RenderConfig::phase_reset_at` and `plans/walk-phase-jitter.md`
        // (finished; in git history).
        if now >= next_phase_reset_check {
            next_phase_reset_check = now + Duration::from_secs(1);
            if let Some(at) = cfg.render.phase_reset_at.as_deref().and_then(parse_hhmm) {
                let local = chrono::Local::now();
                let today = local.date_naive();
                let due = local.time() >= at;
                if !phase_reset_primed {
                    phase_reset_primed = true;
                    // A run that started after the hour has nothing to reset.
                    if due {
                        phase_reset_day = Some(today);
                    }
                } else if due && phase_reset_day != Some(today) && !render_transition_active {
                    // Skipped during a crossfade, which juggles phases between
                    // layer slots; the next tick is a second away.
                    layer_phases.iter_mut().for_each(|p| *p = 0.0);
                    phase_reset_day = Some(today);
                    log::info!(
                        "phase reset at {}: zeroed {} layer phases",
                        local.format("%H:%M:%S"),
                        layer_phases.len()
                    );
                }
            }
        }

        // Feedback capture (10 Hz): the config on disk is NOT what is rendering
        // once autopilot, the layer walk and scene transitions are in play, so the
        // recorder wants the effective parameters, collected only on the frames it
        // actually samples.
        let recording = state.recorder.sample_due();
        let mut effective_layers: Vec<crate::layers::LayerCfg> = Vec::new();

        let mut layers = Vec::with_capacity(render_layers.len().min(render_layer_limit));
        let mut bus_layer_phase_rates = Vec::with_capacity(render_layer_limit);
        // Config layer index behind each packed GPU slot (None for a
        // transition's outgoing copies) — the mini bus labels its solo
        // thumbnails with this, since disabled/walked-out layers are skipped
        // here and GPU slot order therefore drifts from config order.
        let mut layer_slot_cfg: Vec<Option<usize>> = Vec::with_capacity(render_layer_limit);
        // Layers switched off, for the mini bus only: the chip you are about
        // to tap shows what it would add. Raw sliders, no walk, no fade.
        let mut offair_layers: Vec<(usize, GpuLayer)> = Vec::new();
        let mut gpu_transition_split = 0u32;
        for (i, l) in render_layers.iter().take(render_layer_limit).enumerate() {
            // Guardrails: the sliders slew at their writer's rate. Mid
            // transition the crossfade carries the change instead.
            let slewed;
            let l = if render_transition_active {
                l
            } else {
                slewed = layer_slews[i].step(l, dt, |c| control_rates.layer(i, c));
                &slewed
            };
            // Envelope eases layers in/out of the mix over a few seconds.
            let target = if walk_layers_on {
                layer_target[i]
            } else {
                true
            };
            let goal = if target { 1.0 } else { 0.0 };
            layer_env[i] += (goal - layer_env[i]) * (dt / 4.0).min(1.0);
            // The enable toggle rides its own envelope, at the toggler's rate
            // (1 s in Guided and Standard, a cut in Expert), so switching a
            // layer on (or adding one) need not pop it into the frame.
            layer_enable_env[i] = crate::guardrails::slew(
                layer_enable_env[i],
                if l.enabled { 1.0 } else { 0.0 },
                control_rates.layer(i, crate::guardrails::Control::LayerEnable),
                dt,
                false,
            );
            let level = audio[(l.audio_source as usize).min(MAX_AUDIO_SOURCES - 1)].level;
            if !l.enabled && layer_enable_env[i] <= 0.0 {
                // Fully faded out and off: skip the GPU, but keep the phase
                // moving so its off-air thumbnail animates (and it arrives
                // mid-motion when switched on, not at a frozen frame).
                layer_phases[i] +=
                    (l.phase_rate(level) * l.speed * render_master_speed * dt) as f64;
                if let Some(p) = l.phase_period() {
                    layer_phases[i] = layer_phases[i].rem_euclid(p);
                }
                let cfg_index = if render_transition_active {
                    i.checked_sub(render_transition_split)
                } else {
                    Some(i)
                };
                if let Some(cfg_index) = cfg_index {
                    let (gpu_phase, gpu_epoch) = l.split_phase(layer_phases[i]);
                    offair_layers.push((cfg_index, l.to_gpu(gpu_phase, gpu_epoch)));
                }
                continue;
            }
            let e = layer_enable_env[i];
            let enable_fade = e * e * (3.0 - 2.0 * e);
            if layer_env[i] * enable_fade < 0.005 {
                // Fully faded out by the walk — keep its phase moving, skip the GPU.
                layer_phases[i] +=
                    (l.phase_rate(level) * l.speed * render_master_speed * dt) as f64;
                if let Some(p) = l.phase_period() {
                    layer_phases[i] = layer_phases[i].rem_euclid(p);
                }
                continue;
            }
            let mut l = if render_walk_enabled && l.walk_amount > 0.0 {
                walk_step(&mut layer_walks[i], &mut walk_rng, dt, walk_tau);
                // Global depth scales how far every layer wanders from its sliders.
                let mut scaled = l.clone();
                scaled.walk_amount = (l.walk_amount * render_walk_depth).clamp(0.0, 3.0);
                walked_layer(&scaled, &mut layer_walks[i], dt)
            } else {
                l.clone()
            };
            l.opacity *= layer_env[i] * enable_fade;
            layer_phases[i] += (l.phase_rate(level) * l.speed * render_master_speed * dt) as f64;
            if let Some(p) = l.phase_period() {
                layer_phases[i] = layer_phases[i].rem_euclid(p);
            }
            if recording {
                effective_layers.push(l.clone());
            }
            if l.is_invisible() {
                // On, but adding nothing (opacity 0, or black under an
                // additive blend): keep it off the program dispatch. Its
                // thumbnail rides the off-air sweep so the chip still has one.
                let cfg_index = if render_transition_active {
                    i.checked_sub(render_transition_split)
                } else {
                    Some(i)
                };
                if let Some(cfg_index) = cfg_index {
                    let (gpu_phase, gpu_epoch) = l.split_phase(layer_phases[i]);
                    offair_layers.push((cfg_index, l.to_gpu(gpu_phase, gpu_epoch)));
                }
                continue;
            }
            if render_transition_active && i < render_transition_split {
                gpu_transition_split += 1;
            }
            let (gpu_phase, gpu_epoch) = l.split_phase(layer_phases[i]);
            layers.push(l.to_gpu(gpu_phase, gpu_epoch));
            bus_layer_phase_rates.push(l.speed * render_master_speed);
            layer_slot_cfg.push(if render_transition_active {
                i.checked_sub(render_transition_split)
            } else {
                Some(i)
            });
        }
        *state.layer_phases.lock() = layer_phases.clone();
        // Layers reaching the frame (transition copies included); the light
        // path's "all layers off" check.
        let layers_live = layers.len() as u32;

        // Game mode: sample the control surface, keep the local simulation in
        // step with it, and drive the crossfade. Ticks follow the beat when
        // the tracker is confident, else a fixed cadence; the shader
        // interpolates between generations so nothing strobes.
        let (
            manual_game,
            manual_species,
            game_overlay,
            game_from_floor,
            game_inputs,
            game_commands,
            game_keys,
            game_controller,
            game_mirror,
            game_ended_recently,
        ) = {
            let mut g = state.game.lock();
            (
                g.active,
                g.species,
                g.effects_overlay,
                g.from_floor,
                std::mem::take(&mut g.inputs),
                std::mem::take(&mut g.commands),
                std::mem::take(&mut g.keys),
                g.controller.clone(),
                g.mirror,
                g.ended
                    .as_ref()
                    .filter(|(_, at)| at.elapsed().as_secs_f32() < GAME_ENDED_SECS)
                    .map(|(reason, _)| reason.clone()),
            )
        };
        // A playlist game cue enters here rather than through `set_game_mode`:
        // the manual path is refused while a show runs, so the cue is the only
        // writer during one and the two can never fight over the mode.
        let cue_game = cfg.running_show().and_then(|p| {
            let index = (cfg.show_scheduler.current_index as usize).min(p.entries.len() - 1);
            p.entries[index].game
        });
        // Bad Apple takes over while a deck plays the track (unless the
        // operator stopped it, or another game was started by hand). It
        // follows that deck's playhead, so it is also the clock for a manual
        // start and for patch nodes while the deck plays.
        let bad_apple_pack = state.bad_apple.lock().pack.clone();
        let bad_apple_lock =
            bad_apple_follow.pick(&pioneer_devices, &state.pioneer_tracks.lock(), Instant::now());
        // Under no deck, the phone that started it is the clock while it
        // keeps reporting the audio it plays.
        let bad_apple_listener = {
            let g = state.game.lock();
            (g.active == Some(crate::game::GameKind::BadApple) && g.controller.is_some())
                .then_some(g.bad_apple_report)
                .flatten()
                .filter(|report| report.fresh(Instant::now()))
        };
        let bad_apple_clock = match (bad_apple_lock, bad_apple_listener) {
            (Some(lock), _) if cfg.bad_apple.follow_dj_link => crate::badapple::Clock::Deck(lock),
            (_, Some(report)) => crate::badapple::Clock::Listener(report),
            _ => crate::badapple::Clock::Free,
        };
        // A deck makes it an element of the show: a mask, unless set to the
        // video itself.
        let bad_apple_mask = matches!(bad_apple_clock, crate::badapple::Clock::Deck(_))
            && cfg.bad_apple.deck_look == crate::badapple::Look::Mask;
        let bad_apple_dismissed = {
            let mut g = state.game.lock();
            if bad_apple_lock.is_none() {
                g.bad_apple_dismissed = false;
            }
            g.bad_apple_dismissed
        };
        let deck_game = (cfg.bad_apple.follow_dj_link
            && bad_apple_pack.is_some()
            && bad_apple_lock.is_some()
            && !bad_apple_dismissed
            && manual_game.is_none_or(|kind| kind == crate::game::GameKind::BadApple))
        .then_some(crate::game::GameKind::BadApple);
        state.game.lock().bad_apple_from_deck = deck_game.is_some();
        let game_desired = manual_game.or(deck_game).or(cue_game.map(|c| c.game));
        // The cue's species wins while it drives; each sim clamps to its own
        // valid range.
        let game_species = cue_game.map(|c| c.species).unwrap_or(manual_species);
        let game_now = state.started.elapsed().as_secs_f32();
        if let Some(kind) = game_desired {
            let theta = (cfg.geometry.spokes as usize).clamp(8, crate::game::GRID_MAX_THETA);
            // A raster sim's θ is its frame width, not a spoke count; only
            // the grid games follow the geometry. A start during a fade-out
            // gets a fresh sim: the fading one may have ended itself (Bad
            // Apple's video is past its end) and would end again at once.
            let stale = !game_was_desired
                || game_rt.as_ref().is_none_or(|rt| {
                    rt.kind != kind || (rt.sim.raster().is_none() && rt.sim.theta() != theta)
                });
            if stale {
                // Seeded from the wall clock so every game session's soup is
                // different; determinism within a session is what matters.
                let seed = state.started.elapsed().as_nanos() as u64 | 1;
                game_rt = Some(GameRuntime::new(kind, theta, game_species, seed, game_now));
            }
        }
        game_was_desired = game_desired.is_some();
        game_fade = if game_desired.is_some() {
            (game_fade + dt / GAME_FADE_SECS).min(1.0)
        } else {
            (game_fade - dt / GAME_FADE_SECS).max(0.0)
        };
        if game_desired.is_none() && game_fade <= 0.0 {
            game_rt = None;
        }
        let mut game_alpha = 1.0f32;
        let mut game_cells: Option<Vec<u32>> = None;
        let mut game_style = 0u32;
        let mut game_turn = 0.0f32;
        let mut game_self_ended: Option<String> = None;
        let (game_theta, game_rings) = if let Some(rt) = game_rt.as_mut() {
            rt.sim.set_species(game_species);
            if let Some(sim) = rt.sim.bad_apple_mut() {
                sim.drive(&crate::badapple::Drive {
                    pack: bad_apple_pack.clone(),
                    clock: bad_apple_clock,
                    offset_ms: f64::from(cfg.bad_apple.offset_ms),
                    // A mask is plain grey: the show supplies the colour.
                    hue: if bad_apple_mask { -1.0 } else { cfg.bad_apple.hue },
                    invert: cfg.bad_apple.invert,
                    mapping: cfg.bad_apple.mapping,
                });
            }
            let raster = rt.sim.raster();
            if raster.is_some() {
                // DOOM: who holds the controls (name resolved for the HUD),
                // the player's mirror choice, and this frame's held keys.
                let name = game_controller.as_ref().map(|c| {
                    cfg.clients
                        .iter()
                        .find(|k| k.id == c.client_id)
                        .map(|k| k.name.clone())
                        .unwrap_or_else(|| c.client_id.clone())
                });
                rt.sim.set_controller(
                    game_controller.as_ref().map(|c| c.client_id.as_str()),
                    name.as_deref(),
                );
                rt.sim.set_mirror(game_mirror);
                for (key, down) in &game_keys {
                    rt.sim.key(*key, *down);
                }
            }
            // Player injections: polar (angle, 0..1 disc radius) → cell
            // coordinates. Cells cover the strip only; a tap in the hole
            // clamps to the innermost ring.
            let inner = (cfg.geometry.inner_radius_ft / cfg.geometry.outer_radius_ft.max(0.001))
                .clamp(0.0, 0.99);
            for input in &game_inputs {
                let it = (input.angle.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU
                    * rt.sim.theta() as f32) as i32;
                let t = ((input.radius - inner) / (1.0 - inner)).clamp(0.0, 1.0);
                let ir = (t * (rt.sim.radial() as f32 - 1.0)).round() as i32;
                rt.sim.inject(it, ir, 1.5, 3.0, input.species);
            }
            for (command, species) in &game_commands {
                rt.sim.command(*command, *species);
            }
            if (!game_inputs.is_empty() || !game_commands.is_empty()) && raster.is_none() {
                // Repack "next" so the blob blends in over the rest of this
                // generation instead of waiting a beat to exist. (A raster
                // sim's taps only turn the screen; its frames come from the
                // child, below.)
                rt.next = rt.sim.pack_cells(game_now);
                rt.dirty = true;
            }
            // Grid games step on the beat; particle sims (cadence = Some) run
            // a fixed fast step so motion is smooth regardless of the music.
            let fixed = rt.sim.cadence();
            let bpm_ok = fixed.is_none() && audio[0].bpm_conf > 0.3 && audio[0].bpm > 20.0;
            rt.interval = match fixed {
                Some(secs) => secs,
                None if bpm_ok => (60.0 / audio[0].bpm).clamp(0.12, 0.75),
                None => 0.35,
            };
            let beat_wrapped = audio[0].beat_phase < game_prev_beat - 0.5;
            // Sims that keep time with the music on their own fixed step
            // (Echo) hear each confident beat.
            if beat_wrapped && audio[0].bpm_conf > 0.3 && audio[0].bpm > 20.0 {
                rt.sim.beat();
            }
            let since_tick = rt.last_tick.elapsed().as_secs_f32();
            // On-beat when locked (with a free-run backstop if beats stall);
            // the half-interval guard swallows double-fires around the wrap.
            let tick_now = if bpm_ok {
                (beat_wrapped && since_tick > rt.interval * 0.5) || since_tick > rt.interval * 1.75
            } else {
                since_tick >= rt.interval
            };
            if tick_now {
                rt.sim.tick();
                rt.sim.watchdog();
                if raster.is_some() {
                    // A new frame from the child, or nothing to upload.
                    if rt.sim.take_dirty() {
                        rt.next = rt.sim.pack_cells(game_now);
                        rt.dirty = true;
                    }
                } else {
                    std::mem::swap(&mut rt.prev, &mut rt.next);
                    rt.next = rt.sim.pack_cells(game_now);
                    rt.dirty = true;
                }
                rt.last_tick = Instant::now();
            }
            game_alpha =
                (rt.last_tick.elapsed().as_secs_f32() / rt.interval.max(0.01)).clamp(0.0, 1.0);
            if let Some((w, h)) = raster {
                game_style = rt.sim.raster_style();
                game_turn = rt.sim.orientation().0;
                if std::mem::take(&mut rt.dirty) {
                    game_cells = Some(rt.next.clone());
                }
                // Only the game that is still wanted can end itself; once it
                // is fading out the verdict has already been acted on.
                if game_desired == Some(rt.kind) {
                    game_self_ended = rt.sim.expired();
                }
                (w as u32, h as u32)
            } else {
                if std::mem::take(&mut rt.dirty) {
                    let mut cells = rt.prev.clone();
                    cells.extend_from_slice(&rt.next);
                    game_cells = Some(cells);
                }
                (rt.sim.theta() as u32, rt.sim.radial() as u32)
            }
        } else {
            (0, 0)
        };
        if let Some(reason) = game_self_ended {
            state.end_game(&reason);
        }
        game_prev_beat = audio[0].beat_phase;
        // Smoothstepped here so the shader mix stays a plain lerp.
        let game_mix = game_fade * game_fade * (3.0 - 2.0 * game_fade);
        // The game replaces the scene, so triggered effects and drawing fade
        // out with the same crossfade the world fades in on (and back in as
        // it leaves) — unless the operator's overlay toggle keeps them on top.
        // Once the world is fully on they are dropped outright; state still
        // ages out below so nothing piles up for the moment the game ends.
        // A mask keeps the show, so it keeps the show's effects too.
        let game_masks = bad_apple_mask && game_rt.as_ref().is_some_and(|rt| rt.kind == crate::game::GameKind::BadApple);
        let game_gain = if game_overlay || game_masks { 1.0 } else { 1.0 - game_mix };
        let game_suppress = game_gain <= 0.0;
        // The floor-input level is the operator's volume knob on the play
        // surface: every tap, stroke and pad from every client is scaled by
        // it, at the rate of the device that last moved it.
        let floor_goal = cfg.render.floor_level.clamp(0.0, 1.0);
        let floor = crate::guardrails::slew(
            floor_env.unwrap_or(floor_goal),
            floor_goal,
            control_rates.master(crate::guardrails::Control::FloorLevel),
            dt,
            false,
        );
        floor_env = Some(floor);
        let overlay_gain = game_gain * floor;

        // Capture the urgency marker before the effect snapshot. The receiver
        // publishes it only after inserting the effects; this ordering ensures
        // we never consume an urgent request with a frame that narrowly missed
        // the corresponding effect.
        let requested_low_latency = state.low_latency_render_seq.load(Ordering::Acquire);
        let dabs: Vec<GpuDab> = {
            let mut dabs = state.dabs.lock();
            dabs.retain(|d| d.born.elapsed().as_secs_f32() < d.dab.kind.lifetime());
            dabs.iter()
                .take(MAX_DABS)
                .map(|d| d.dab.to_gpu(d.born.elapsed().as_secs_f32(), overlay_gain))
                .collect()
        };
        let dabs = if game_suppress { Vec::new() } else { dabs };

        let (video_width, video_height, video_active, video_upload) = {
            let v = state.video.lock();
            let upload = if v.revision != video_revision {
                video_revision = v.revision;
                Some(v.rgba.clone())
            } else {
                None
            };
            (
                v.width as u32,
                v.height as u32,
                v.active && v.width > 0 && v.height > 0,
                upload,
            )
        };
        // A new source fades in over VIDEO_FADE_SECS. Stop resets the ramp
        // immediately: the texture is gone, so there is nothing to fade out.
        video_env = if video_active {
            (video_env + dt / VIDEO_FADE_SECS).min(1.0)
        } else {
            0.0
        };

        // Control-rate evaluation of the active patch: scalar/event nodes run on
        // the CPU and their results fill the GPU parameter slab. Exposed-param
        // plays queued by clients apply here, recompile-free.
        let pioneer_phrase_phase = pioneer_devices
            .iter()
            .find(|device| device.number == pioneer_visual.player && device.phase_available)
            .map_or(external_clock.beat_phase, |device| device.beat_phase);
        let active_phrase = state
            .pioneer_tracks
            .lock()
            .get(&pioneer_visual.player)
            .and_then(|track| {
                track.phrase_analysis.as_ref().and_then(|analysis| {
                    crate::prolink_analysis::active_phrase(
                        analysis,
                        pioneer_visual.beat_number,
                        pioneer_phrase_phase,
                    )
                    .map(|phrase| (track.rekordbox_id, phrase))
                })
            });
        let phrase_key = active_phrase.as_ref().map(|(track_id, phrase)| {
            (
                pioneer_visual.player,
                *track_id,
                phrase.phrase_number,
                phrase.fill_in_active,
            )
        });
        let phrase_transition = {
            let mut previous = state.pioneer_phrase_key.lock();
            let transition = match (*previous, phrase_key) {
                (Some((player, track, phrase, _fill)), Some(current))
                    if (player, track, phrase) != (current.0, current.1, current.2) =>
                {
                    Some((crate::state::DJ_EVENT_PHRASE, current.0))
                }
                (Some((_, _, _, false)), Some(current)) if current.3 => {
                    Some((crate::state::DJ_EVENT_FILL, current.0))
                }
                (None, Some(current)) => Some((crate::state::DJ_EVENT_PHRASE, current.0)),
                _ => None,
            };
            *previous = phrase_key;
            transition
        };
        if let Some((event, player)) = phrase_transition {
            state.pioneer_patch_events.lock().record(event, player);
            if cfg.active_patch.is_none() {
                state.trigger_dj_link_effects(cfg.rhythm.pro_dj_link_effects.event(event), player);
            }
            if let Some((_, phrase)) = &active_phrase {
                state.push_pioneer_debug(
                    "phrase",
                    player,
                    if event == crate::state::DJ_EVENT_FILL {
                        format!("{} fill-in", phrase.kind)
                    } else {
                        format!("phrase {} · {}", phrase.phrase_number, phrase.kind)
                    },
                    std::collections::BTreeMap::from([
                        ("kind".into(), phrase.kind.clone()),
                        ("mood".into(), phrase.mood.clone()),
                        ("bank".into(), phrase.bank.clone()),
                        ("start_beat".into(), phrase.start_beat.to_string()),
                        ("end_beat".into(), phrase.end_beat.to_string()),
                    ]),
                );
            }
        }
        let dj_events = *state.pioneer_patch_events.lock();
        let deck_side = |player| match player {
            1 => -1.0,
            2 => 1.0,
            _ => 0.0,
        };
        let dj_link = crate::patch::eval::DjLinkInputs {
            active: f32::from(link_visual_active),
            energy: link_energy,
            deck: f32::from(pioneer_visual.player),
            deck_side: deck_side(pioneer_visual.player),
            event_deck: f32::from(dj_events.last_player),
            event_side: deck_side(dj_events.last_player),
            playing: f32::from(pioneer_visual.playing),
            on_air: f32::from(pioneer_visual.on_air),
            deck_1_on_air: f32::from(pioneer_visual.deck_1_on_air),
            deck_2_on_air: f32::from(pioneer_visual.deck_2_on_air),
            looping: f32::from(pioneer_visual.looping),
            mix: dj_fade_position,
            mix_activity: dj_fade_activity,
            beat_in_bar: f32::from(pioneer_visual.beat_in_bar),
            phrase_active: f32::from(active_phrase.is_some()),
            phrase_kind: active_phrase.as_ref().map_or(0.0, |(_, phrase)| {
                crate::prolink_analysis::phrase_kind_code(&phrase.kind)
            }),
            phrase_progress: active_phrase
                .as_ref()
                .map_or(0.0, |(_, phrase)| phrase.progress),
            phrase_fill: active_phrase
                .as_ref()
                .map_or(0.0, |(_, phrase)| f32::from(phrase.fill_in_active)),
            bass: link_bands[0],
            mid: link_bands[1],
            treble: link_bands[2],
            event_seq: dj_events.seq,
        };
        // Raw touches: the evaluator's view uses this frame's rotation (the
        // same one effects are placed with); the GPU records are packed after
        // the rotation steps, below.
        let touch_clock = state.started.elapsed().as_secs_f32();
        let touch_view = {
            let mut touches = state.touches.lock();
            touches.expire(touch_clock);
            touches.view(touch_clock, state.rotation.lock().angle)
        };
        // The crew's autopilot drives the drifting knobs of a patch the way
        // it drives the layer walk (crossfade-effective, like the masters).
        let patch_drift = crate::patch::eval::DriftInputs {
            enabled: render_walk_enabled,
            depth: render_walk_depth,
            tau: crate::patch::drift::DEFAULT_TAU / render_walk_speed.clamp(0.05, 20.0),
        };
        let patch_inputs = crate::patch::eval::EvalInputs {
            dt,
            // The scene scheduler's crossfade-effective speed, so patch
            // phases follow show transitions exactly like layer phases.
            master_speed: render_master_speed,
            // What the crew set (crossfade-effective), before the
            // smoothing envelope the composition applies.
            master_brightness: render_master_brightness,
            master_hue: cfg.render.master_hue,
            master_hue_amount: if cfg.render.master_hue_enabled {
                cfg.render.master_hue_amount
            } else {
                0.0
            },
            audio: &audio,
            yaw: control.yaw,
            pitch: control.pitch,
            roll: control.roll,
            shake: control.shake,
            effect_seq: state.effect_seq.load(Ordering::Relaxed),
            dj_link,
            touch: &touch_view,
            drift: patch_drift,
        };
        let patch_params = patch_rt.as_mut().map(|rt| {
            for (node, param, value) in state.patch_params.lock().drain(..) {
                rt.set_param(&node, &param, value);
            }
            let params = rt.eval(&patch_inputs).to_vec();
            for (effect, source) in rt.take_emitted_effects() {
                state.trigger_effect_from_patch(effect, source);
            }
            params
        });
        // The audition hears and sees what Program does, off-air: effects it
        // fires stay off the gate.
        let audition_params = audition_rt.as_mut().map(|rt| {
            let params = rt.eval(&patch_inputs).to_vec();
            drop(rt.take_emitted_effects());
            params
        });

        // Snapshot after patch evaluation so an Event effect is present in the
        // same low-latency frame as the DJ LINK event that emitted it.
        let effects: Vec<GpuEffect> = {
            let mut fx = state.effects.lock();
            fx.retain(|e| e.born.elapsed().as_secs_f32() < e.cfg.lifetime());
            fx.iter()
                .map(|e| e.cfg.to_gpu(e.born.elapsed().as_secs_f32(), overlay_gain, e.source))
                .collect()
        };
        let effects = if game_suppress { Vec::new() } else { effects };

        let rotation_angle = {
            state.rotation.lock().step(dt)
        };
        let touches = if game_suppress {
            Vec::new()
        } else {
            state.touches.lock().gpu(touch_clock, rotation_angle)
        };

        // Master brightness (Blackout, the master fader) moves at the rate of
        // the device that set it: a quick fade from a Guided device, the next
        // frame from Standard or Expert (plans/guardrail-modes.md). Automatic
        // changes fade elsewhere: scene transitions crossfade
        // `render_master_brightness`, and first light after launch rides the
        // sACN output-on fade.
        let master = crate::guardrails::slew(
            master_env.unwrap_or(render_master_brightness),
            render_master_brightness,
            control_rates.master(crate::guardrails::Control::MasterBrightness),
            dt,
            false,
        );
        master_env = Some(master);
        // Same treatment for the master hue toggle/amount: the whole-composite
        // colour shift glides in rather than snapping.
        let hue_goal = if cfg.render.master_hue_enabled {
            cfg.render.master_hue_amount.clamp(0.0, 1.0)
        } else {
            0.0
        };
        hue_env = crate::guardrails::slew(
            hue_env,
            hue_goal,
            control_rates.master(crate::guardrails::Control::MasterHueAmount),
            dt,
            false,
        );

        // Bad Apple nodes show the deck's frame while one plays the track
        // (the takeover's clock) or the phone's while it plays the audio,
        // else loop the video at its own rate.
        let bad_apple_node_frame = bad_apple_pack.as_ref().and_then(|pack| {
            let ms = match bad_apple_clock {
                crate::badapple::Clock::Deck(lock) => {
                    lock.video_ms(f64::from(cfg.bad_apple.offset_ms), pack.duration_secs())
                }
                crate::badapple::Clock::Listener(report) => report.position_at(Instant::now()),
                crate::badapple::Clock::Free => {
                    (state.started.elapsed().as_secs_f64() * 1000.0)
                        % (pack.duration_secs() * 1000.0)
                }
            };
            pack.frame_at_ms(ms).map(|i| (pack, i))
        });
        let patch_bad_apple_mask = patch_bad_apple.upload(
            engine,
            bad_apple_node_frame,
            &mut bad_apple_grey,
            &mut bad_apple_rgba,
        );
        if audition_installed && let Some(ready) = ready_engine.as_mut() {
            audition_mask = (audition_mask & !audition_bad_apple.bits())
                | audition_bad_apple.upload(
                    ready,
                    bad_apple_node_frame,
                    &mut bad_apple_grey,
                    &mut bad_apple_rgba,
                );
        }

        let inputs = FrameInputs {
            globals: Globals {
                spokes: cfg.geometry.spokes,
                pixels: cfg.geometry.pixels_per_spoke,
                layer_count: layers.len() as u32,
                effect_count: effects.len() as u32,
                time: state.started.elapsed().as_secs_f32(),
                dt,
                master: master * master_drop_brightness * audio_follow_brightness,
                inner_over_outer: (cfg.geometry.inner_radius_ft
                    / cfg.geometry.outer_radius_ft.max(0.001))
                .clamp(0.0, 1.0),
                tilt_x: control.roll,
                tilt_y: control.pitch,
                shake: control.shake,
                yaw: control.yaw,
                dab_count: dabs.len() as u32,
                touch_count: touches.len() as u32,
                image_mask: if patch_rt.is_some() {
                    patch_image_mask | patch_bad_apple_mask
                } else {
                    0
                },
                game_mask: u32::from(game_masks),
                _pad_touch: 0,
                video_width,
                video_height,
                video_active: u32::from(video_active),
                transition_split: gpu_transition_split,
                transition_active: u32::from(render_transition_active),
                transition_progress: render_transition_progress,
                video_mix: video_env * video_env * (3.0 - 2.0 * video_env),
                dj_link_visual_active: u32::from(dj_visual_active),
                dj_fade_position,
                dj_fade_activity,
                dj_looping: if pioneer_visual.looping { 1.0 } else { 0.0 },
                game_active: u32::from(game_fade > 0.0 && game_theta > 0),
                game_mix,
                game_theta,
                game_rings,
                game_alpha,
                game_beat: (-audio[0].beat_phase * 6.0).exp() * audio[0].bpm_conf,
                game_style,
                game_turn,
                rotation: rotation_angle,
                hue_target: cfg.render.master_hue.rem_euclid(1.0),
                hue_amount: hue_env,
                hue_loose: cfg.render.master_hue_loose.clamp(0.0, 1.0),
            },
            audio,
            layers,
            effects,
            dabs,
            touches,
            scope: scope_data,
            video_upload,
            patch_params,
            game_cells,
        };

        // Render the prepared scene on its own GPU bus. It shares live global
        // inputs (audio, controls, effects and video) but owns its layer phases,
        // so it keeps moving while off air and does not perturb Program.
        timing.prep(now);
        let ready_started = Instant::now();
        // Which audition `ready_rgb` holds this frame (0: the operator's Ready look).
        let mut ready_rgb_audition = 0u64;
        if cfg.render.ready_bus_paused {
            // Load shedding: the prepared scene is not rendered at all; its
            // preview shows nothing until unpaused. Phases keep their values.
            ready_rgb.clear();
        } else if let (Some(params), Some(ready)) = (audition_params, ready_engine.as_mut()) {
            // An agent's candidate: Program's inputs, the patch's own params,
            // no layers, no game, no transition.
            let mut audition_inputs = inputs.clone();
            audition_inputs.layers.clear();
            audition_inputs.globals.layer_count = 0;
            audition_inputs.globals.transition_split = 0;
            audition_inputs.globals.transition_active = 0;
            audition_inputs.globals.transition_progress = 0.0;
            audition_inputs.globals.image_mask = audition_mask;
            audition_inputs.patch_params = Some(params);
            audition_inputs.game_cells = None;
            audition_inputs.globals.game_active = 0;
            audition_inputs.globals.game_mix = 0.0;
            match ready.render(&audition_inputs) {
                Ok(Some(rgb)) => {
                    ready_rgb.clear();
                    ready_rgb.extend_from_slice(rgb);
                    ready_rgb_audition = audition_seq;
                }
                Ok(None) => {}
                Err(error) => {
                    log::warn!("ready render bus failed: {error:#}");
                    ready_engine = None;
                    ready_rgb.clear();
                    audition_rt = None;
                    *state.audition_landed.lock() =
                        Some((audition_seq, Some(format!("the Ready bus failed: {error:#}"))));
                }
            }
        } else if let (Some(stack), Some(ready)) =
            (cfg.ready_stack.as_ref(), ready_engine.as_mut())
        {
            let key = serde_json::to_string(stack).unwrap_or_default();
            if key != ready_key {
                ready_key = key;
                ready_phases.resize(stack.layers.len().min(MAX_LAYERS), 0.0);
                ready_phases.fill(0.0);
                ready_walks.resize(ready_phases.len(), LayerWalk::default());
                ready_walks.fill(LayerWalk::default());
                ready_targets.resize(ready_phases.len(), true);
                ready_targets.fill(true);
                ready_env.resize(ready_phases.len(), 1.0);
                ready_env.fill(1.0);
                ready_next_flip = now;
            }
            ready_phases.resize(stack.layers.len().min(MAX_LAYERS), 0.0);
            ready_walks.resize(ready_phases.len(), LayerWalk::default());
            ready_targets.resize(ready_phases.len(), true);
            ready_env.resize(ready_phases.len(), 1.0);
            // Not reset with the key: an enable toggle changes the key, and
            // the toggle is exactly what this envelope smooths. New slots
            // start dark and fade in, as on Program.
            ready_enable_env.resize(ready_phases.len(), 0.0);
            let ready_walk_tau = 45.0 / stack.walk_speed.clamp(0.05, 20.0);
            if stack.walk_enabled && stack.walk_layers && now >= ready_next_flip {
                ready_next_flip = now + Duration::from_secs_f32(ready_walk_tau);
                let eligible: Vec<usize> = stack
                    .layers
                    .iter()
                    .take(MAX_LAYERS)
                    .enumerate()
                    .filter(|(_, layer)| layer.enabled)
                    .map(|(index, _)| index)
                    .collect();
                let min_on = (stack.walk_min_layers as usize).min(eligible.len());
                let on_count = eligible
                    .iter()
                    .filter(|index| ready_targets[**index])
                    .count();
                for _ in 0..8 {
                    if eligible.is_empty() {
                        break;
                    }
                    let pick =
                        eligible[(ready_walk_rng.next_u64() % eligible.len() as u64) as usize];
                    if ready_targets[pick] && on_count > min_on {
                        ready_targets[pick] = false;
                        break;
                    }
                    if !ready_targets[pick] {
                        ready_targets[pick] = true;
                        break;
                    }
                }
            }
            let mut ready_layers = Vec::with_capacity(ready_phases.len());
            for (index, layer) in stack.layers.iter().take(MAX_LAYERS).enumerate() {
                let level = audio[(layer.audio_source as usize).min(MAX_AUDIO_SOURCES - 1)].level;
                let target = !stack.walk_enabled || !stack.walk_layers || ready_targets[index];
                let goal = if target { 1.0 } else { 0.0 };
                ready_env[index] += (goal - ready_env[index]) * (dt / 4.0).min(1.0);
                // Same enable envelope as Program, so the off-air preview
                // never pops a layer in either (plans/no-hard-cuts.md).
                ready_enable_env[index] = (ready_enable_env[index]
                    + if layer.enabled { dt } else { -dt } / LAYER_TOGGLE_SECS)
                    .clamp(0.0, 1.0);
                if !layer.enabled && ready_enable_env[index] <= 0.0 {
                    continue;
                }
                let e = ready_enable_env[index];
                let enable_fade = e * e * (3.0 - 2.0 * e);
                if ready_env[index] * enable_fade < 0.005 {
                    ready_phases[index] +=
                        (layer.phase_rate(level) * layer.speed * stack.master_speed * dt) as f64;
                    if let Some(period) = layer.phase_period() {
                        ready_phases[index] = ready_phases[index].rem_euclid(period);
                    }
                    continue;
                }
                let mut layer = if stack.walk_enabled && layer.walk_amount > 0.0 {
                    walk_step(
                        &mut ready_walks[index],
                        &mut ready_walk_rng,
                        dt,
                        ready_walk_tau,
                    );
                    let mut scaled = layer.clone();
                    scaled.walk_amount = (layer.walk_amount * stack.walk_depth).clamp(0.0, 3.0);
                    walked_layer(&scaled, &mut ready_walks[index], dt)
                } else {
                    layer.clone()
                };
                layer.opacity *= ready_env[index] * enable_fade;
                ready_phases[index] +=
                    (layer.phase_rate(level) * layer.speed * stack.master_speed * dt) as f64;
                if let Some(period) = layer.phase_period() {
                    ready_phases[index] = ready_phases[index].rem_euclid(period);
                }
                if layer.is_invisible() {
                    continue;
                }
                let (phase, phase_epoch) = layer.split_phase(ready_phases[index]);
                ready_layers.push(layer.to_gpu(phase, phase_epoch));
            }
            let mut ready_inputs = inputs.clone();
            ready_inputs.layers = ready_layers;
            ready_inputs.globals.layer_count = ready_inputs.layers.len() as u32;
            ready_inputs.globals.transition_split = 0;
            ready_inputs.globals.transition_active = 0;
            ready_inputs.globals.transition_progress = 0.0;
            ready_inputs.globals.master = stack.master_brightness;
            // A prepared scene is a layer-stack scene. Program-only patch/game
            // state must not leak into its preview.
            ready_inputs.patch_params = None;
            ready_inputs.game_cells = None;
            ready_inputs.globals.game_active = 0;
            ready_inputs.globals.game_mix = 0.0;
            ready_inputs.globals.game_theta = 0;
            ready_inputs.globals.game_rings = 0;
            ready_inputs.globals.game_style = 0;
            ready_inputs.globals.game_mask = 0;
            match ready.render(&ready_inputs) {
                Ok(Some(rgb)) => {
                    ready_rgb.clear();
                    ready_rgb.extend_from_slice(rgb);
                }
                Ok(None) => {}
                Err(error) => {
                    log::warn!("ready render bus failed: {error:#}");
                    ready_engine = None;
                    ready_rgb.clear();
                }
            }
        } else if cfg.ready_stack.is_none() {
            ready_key.clear();
            ready_rgb.clear();
        }

        timing.ready(ready_started);

        // Mini previews: solo thumbnails of each contribution (idle without
        // subscribers). Reads the packed GPU layers out of `inputs`.
        let minis_started = Instant::now();
        mini_bus.tick(
            state,
            &inputs,
            &layer_slot_cfg,
            &offair_layers,
            patch_preview.as_ref(),
            patch_rt.as_ref(),
        );
        timing.minis(minis_started);

        // Read before the vectors move into FrameInputs; the recorder reports
        // what this frame actually had live, not what survives to the next one.
        let (effects_active, dabs_active) = (inputs.effects.len(), inputs.dabs.len());

        let mut outgoing_bus_failed = false;
        let outgoing_rgb = if handoff_active {
            match (outgoing_render_bus.as_mut(), outgoing_engine.as_mut()) {
                (Some(bus), Some(outgoing)) => {
                    // Global live inputs keep flowing to both buses, while the
                    // outgoing bus retains its own layer topology and patch state.
                    let layer_count = bus.inputs.globals.layer_count;
                    let transition_split = bus.inputs.globals.transition_split;
                    let transition_active = bus.inputs.globals.transition_active;
                    let transition_progress = bus.inputs.globals.transition_progress;
                    let master = bus.inputs.globals.master;
                    bus.inputs.globals = inputs.globals;
                    bus.inputs.globals.layer_count = layer_count;
                    bus.inputs.globals.transition_split = transition_split;
                    bus.inputs.globals.transition_active = transition_active;
                    bus.inputs.globals.transition_progress = transition_progress;
                    bus.inputs.globals.master = master;
                    bus.inputs.audio = inputs.audio;
                    bus.inputs.effects.clone_from(&inputs.effects);
                    bus.inputs.dabs.clone_from(&inputs.dabs);
                    // Touch belongs to what is on air; the off-air bus never
                    // reacts to it (its patch's touch nodes see no fingers).
                    bus.inputs.touches.clear();
                    bus.inputs.globals.touch_count = 0;
                    bus.inputs.scope.clone_from(&inputs.scope);
                    bus.inputs.video_upload.clone_from(&inputs.video_upload);
                    for (layer, rate) in bus.inputs.layers.iter_mut().zip(&bus.layer_phase_rates) {
                        layer.phase += rate * dt;
                    }
                    bus.inputs.patch_params = bus.patch_runtime.as_mut().map(|runtime| {
                        runtime
                            .eval(&crate::patch::eval::EvalInputs {
                                dt,
                                master_speed: bus.master_speed,
                                master_brightness: bus.inputs.globals.master,
                                master_hue: cfg.render.master_hue,
                                master_hue_amount: if cfg.render.master_hue_enabled {
                                    cfg.render.master_hue_amount
                                } else {
                                    0.0
                                },
                                audio: &audio,
                                yaw: control.yaw,
                                pitch: control.pitch,
                                roll: control.roll,
                                shake: control.shake,
                                effect_seq: state.effect_seq.load(Ordering::Relaxed),
                                dj_link,
                                touch: &empyrean_patch::touch::NO_TOUCH,
                                drift: patch_drift,
                            })
                            .to_vec()
                    });
                    match outgoing.render(&bus.inputs) {
                        Ok(Some(rgb)) => Some(rgb.to_vec()),
                        Ok(None) => None,
                        Err(error) => {
                            log::warn!("outgoing render bus failed: {error:#}");
                            outgoing_bus_failed = true;
                            None
                        }
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        if outgoing_bus_failed {
            outgoing_render_bus = None;
        }

        last_render_bus = Some(RenderBusSnapshot {
            inputs: inputs.clone(),
            layer_phase_rates: bus_layer_phase_rates,
            patch_runtime: patch_rt.clone(),
            patch_shader: patch_shader.clone(),
            patch_images: patch_images.clone(),
            master_speed: render_master_speed,
        });

        let t0 = Instant::now();
        let urgent = requested_low_latency != low_latency_render_seq;
        // On an urgent tick the first dispatch writes the new effect while
        // returning N-1; the second immediately reads that new frame back. The
        // next regular tick receives the duplicate second dispatch, so the
        // output stream stays continuous. This cost is paid only on a PRO DJ
        // LINK event, not on every frame.
        let rgb = match render_with_urgency(engine, &inputs, urgent) {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("render failed: {e:#}");
                log::error!("{msg}");
                let _ = state.events.send(ServerMsg::Error { message: msg });
                // Counted for the status blob: a driver reset (a display
                // hot-plug, a bad cable) is the usual way to land here.
                state.gpu_resets.fetch_add(1, Ordering::Relaxed);
                *state.gpu_reset_at.lock() = Some(Instant::now());
                state
                    .recorder
                    .system("gpu_reset", serde_json::json!({ "error": format!("{e:#}") }));
                return; // drop back to engine_thread for re-init
            }
        };
        low_latency_render_seq = requested_low_latency;
        let frame_ms = t0.elapsed().as_secs_f32() * 1000.0;
        timing.program(frame_ms);

        if let Some(rendered_rgb) = rgb {
            let normal_rgb: &[u8] = if let Some(started) = handoff_started {
                let duration = handoff_secs.clamp(0.0, 30.0);
                let linear = if duration <= 0.001 {
                    1.0
                } else {
                    (started.elapsed().as_secs_f32() / duration).clamp(0.0, 1.0)
                };
                handoff_progress = linear;
                let moving_outgoing = outgoing_rgb
                    .as_deref()
                    .filter(|rgb| rgb.len() == rendered_rgb.len());
                let outgoing = moving_outgoing.unwrap_or(&handoff_from);
                if outgoing.len() == rendered_rgb.len() && linear < 1.0 {
                    eased_crossfade(outgoing, rendered_rgb, linear, &mut handoff_rgb);
                    &handoff_rgb
                } else {
                    handoff_started = None;
                    handoff_active = false;
                    outgoing_render_bus = None;
                    rendered_rgb
                }
            } else {
                rendered_rgb
            };
            last_normal_rgb.clear();
            last_normal_rgb.extend_from_slice(normal_rgb);

            // Hardware test mode replaces the whole frame — for sACN AND for the
            // preview, so the on-screen array shows exactly what the rig should
            // be showing. That comparison is half of what makes a test useful.
            // The engine keeps rendering underneath (it costs ~2 ms and keeps
            // the loop, the show clock and the readback pipeline undisturbed),
            // its output is simply discarded while armed. Arm and disarm ride
            // `test_mix`, a brief crossfade between the two completed frames —
            // once settled, the frame is exactly the test pattern, so it stays
            // usable as hardware evidence.
            let rgb: &[u8] = if test_mix > 0.0 {
                crate::testmode::render_into(
                    &test_cfg,
                    &cfg.geometry,
                    &cfg.output,
                    test_t,
                    &mut test_rgb,
                );
                if test_mix >= 1.0 || test_rgb.len() != normal_rgb.len() {
                    &test_rgb
                } else {
                    eased_crossfade(normal_rgb, &test_rgb, test_mix, &mut test_fade_rgb);
                    &test_fade_rgb
                }
            } else {
                normal_rgb
            };

            frame_number += 1;
            frames_this_sec += 1;

            state.frames_rendered.fetch_add(1, Ordering::Relaxed);

            // sACN first: the wire is the primary output. Held while a takeover
            // is pending (we must not send before the old instance stops) and
            // stopped for good once we've granted a handover to a successor.
            let leaving = state.leaving.load(Ordering::SeqCst);
            if leaving {
                // Ack: the commit reply to our successor waits on this — after it,
                // no more packets ever leave this instance.
                state.sacn_quiesced.store(true, Ordering::SeqCst);
            }
            // `close_grace` is the last window having closed on a live show:
            // dark on the wire (termination goes out below, exactly as the
            // close dialog promised) but still rendering, so "restart the
            // show" from the grace prompt is a fade-up, not a relaunch.
            let sacn_allowed = !state.sacn_hold.load(Ordering::Relaxed)
                && !state.peer_hold.load(Ordering::Relaxed)
                && !state.close_grace.load(Ordering::Relaxed)
                && !leaving;
            let sending = cfg.output.enabled && sacn_allowed;
            if !sending && was_sending && !leaving {
                // Output was just switched off: close the stream with E1.31
                // termination packets so receivers release the universes now,
                // rather than holding the last frame through their 2.5 s
                // source-loss timeout. Never on `leaving` — the successor
                // instance carries the same CID's stream onward — and never on
                // a silent stop, where the same CID's stream continues on a
                // PEER machine (a backup yielding to its returned leader) and
                // a terminate here would end it under them.
                if state.sacn_silent_stop.swap(false, Ordering::SeqCst) {
                    silent_stopped = true;
                    if let Some(s) = sacn.as_mut() {
                        s.mark_stream_yielded();
                    }
                } else if let Some(s) = sacn.as_mut() {
                    s.send_terminate();
                }
            }
            // Output turning ON fades the rig up from black instead of slamming
            // it to the current frame. Only on the wire — the preview keeps
            // showing the show, exactly as it does while output is off.
            if sending && !was_sending {
                output_env = 0.0;
            }
            if sending {
                output_env = (output_env + dt / OUTPUT_ON_SECS).min(1.0);
                silent_stopped = false;
            }
            was_sending = sending;
            if sending && let Some(s) = sacn.as_mut() {
                let cap = cfg.output.fps.clamp(1.0, 120.0);
                let send = if cfg.output.sync_to_render && cap >= cfg.render.fps {
                    // Cap doesn't bind: one sACN frame per rendered frame, always.
                    true
                } else if now >= next_sacn {
                    // Accumulator schedule: steady cap rate, no aliasing against
                    // the render tick.
                    let interval = Duration::from_secs_f32(1.0 / cap);
                    next_sacn = (next_sacn + interval).max(now - interval);
                    true
                } else {
                    false
                };
                if send {
                    // Adopt a handover's sequence numbering here rather than when
                    // the grant lands: immediately before the send is the only
                    // point that cannot race a re-plan or the hold being lifted.
                    if state.sacn_resume_pending.swap(false, Ordering::SeqCst) {
                        s.resume_after(state.sacn_resume_sequence.load(Ordering::SeqCst));
                        // Continuing a predecessor's stream mid-show — the rig
                        // is already lit, so a fade-up here would be a dip.
                        output_env = 1.0;
                    }
                    let wire: &[u8] = if output_env < 1.0 {
                        scale_frame(rgb, output_env, &mut wire_rgb);
                        &wire_rgb
                    } else {
                        rgb
                    };
                    // Measured after the output fade, before gamma (applied
                    // per channel inside the sender): what the rig was asked
                    // to show.
                    wire_meter.frame(crate::lightpath::frame_level(wire));
                    pkts_this_sec += s.send_frame(wire) as u32;
                    // Published for the handover grant: a successor continues this
                    // numbering instead of restarting it (see HandoverGrant).
                    state.sacn_sequence.store(s.sequence(), Ordering::Relaxed);
                }
            }

            // Preview fan-out (subscribers decimate/throttle for themselves).
            if state.preview.receiver_count() > 0 {
                let _ = state.preview.send(Arc::new(PreviewFrame {
                    frame_number,
                    spokes: cfg.geometry.spokes,
                    pixels_per_spoke: cfg.geometry.pixels_per_spoke,
                    rgb: rgb.to_vec(),
                    ready_rgb: ready_rgb.clone(),
                    ready_audition: ready_rgb_audition,
                }));
            }

            // Feedback capture. `rgb` is frame N-1 (readback is one frame behind
            // the dispatch), so the stored pixels trail the layer parameters
            // recorded alongside them by a single frame — far finer than the
            // 100 ms sampling period, but worth knowing when reading a bundle.
            if recording {
                let audio = state
                    .audio
                    .iter()
                    .zip(cfg.audio.sources.iter())
                    .map(|(features, src)| {
                        let f = *features.lock();
                        crate::report::AudioSnapshot {
                            id: src.id.clone(),
                            active: f.active,
                            level: f.level,
                            bass: f.bass,
                            mid: f.mid,
                            treble: f.treble,
                            onset: f.onset,
                            bpm: f.bpm,
                            bpm_confidence: f.bpm_conf,
                            beat_phase: f.beat_phase,
                        }
                    })
                    .collect();
                state.recorder.record(
                    crate::report::Snapshot {
                        t: 0.0, // stamped by the recorder
                        fps: fps_ema,
                        // Effective values, not the configured ones: a master drop
                        // or a scene transition overrides both, and the whole point
                        // of a report is what was actually rendering.
                        master_brightness: render_master_brightness
                            * master_drop_brightness
                            * audio_follow_brightness,
                        master_speed: render_master_speed,
                        effects_active,
                        dabs_active,
                        control: crate::report::ControlSnapshot {
                            yaw: control.yaw,
                            pitch: control.pitch,
                            roll: control.roll,
                            shake: control.shake,
                        },
                        audio,
                        layers: effective_layers,
                    },
                    rgb,
                    cfg.geometry.spokes,
                    cfg.geometry.pixels_per_spoke,
                );
            }
        }

        // "Why are the lights dark?": sample the output chain at 10 Hz. After
        // the frame, so `was_sending` is this frame's verdict.
        if state.light.sample_due(now) {
            let level = wire_meter.take(was_sending);
            // Read apart: a status guard held across the literal below would
            // be locked twice.
            let (split_brain, status_sacn_error) = {
                let st = state.status.lock();
                (st.peer.split_brain, st.sacn_error.clone())
            };
            let observation = crate::lightpath::Observation {
                path: crate::lightpath::LightPath {
                    sending: was_sending,
                    holds: crate::lightpath::Holds {
                        startup: state.sacn_hold.load(Ordering::Relaxed),
                        follower: state.peer_hold.load(Ordering::Relaxed),
                        split_brain,
                        close_grace: state.close_grace.load(Ordering::Relaxed),
                        leaving: state.leaving.load(Ordering::Relaxed),
                        silent_stop: silent_stopped,
                    },
                    // The product the GPU multiplies by, as Report snapshots
                    // record it.
                    effective_master: master * master_drop_brightness * audio_follow_brightness,
                    master_drop_latched: master_drop.latched,
                    audio_follow: audio_follow_brightness,
                    output_fade: if was_sending { output_env } else { 0.0 },
                    layers_live,
                    walk_active: walk_layers_on,
                    ..Default::default()
                },
                output_enabled: cfg.output.enabled,
                test_mode: test_active,
                game: game_desired.is_some(),
                patch_active: patch_rt.is_some(),
                sacn_error: match sacn.as_ref() {
                    Some(s) => s.error_message(),
                    None => status_sacn_error,
                },
            };
            state.light.observe(now, observation, level, &state.recorder);
        }

        // Close out per-second history buckets.
        if sec_start.elapsed() >= Duration::from_secs(1) {
            sec_start += Duration::from_secs(1);
            let second = timing.close_second();
            let load_pct = second.load_pct;
            let target_fps = cfg.render.fps.clamp(1.0, 240.0);
            let budget_ms = 1000.0 / target_fps;
            if let Some(worst) = second.worst.filter(|w| {
                w.interval_ms > budget_ms * SLOW_FRAME_LOG_RATIO
                    && last_slow_log.is_none_or(|at| at.elapsed() >= SLOW_FRAME_LOG_EVERY)
            }) {
                last_slow_log = Some(Instant::now());
                log::info!(
                    "slow frame: {} ({} late this second)",
                    frame_timing::describe(&worst, budget_ms),
                    second.late
                );
            }
            let starved = (frames_this_sec as f32) < target_fps * LOAD_WARN_FPS_RATIO;
            let stuttering = second.late >= LOAD_WARN_LATE_PER_SEC;
            if load_pct >= LOAD_WARN_PCT || starved || stuttering {
                unhealthy_secs = unhealthy_secs.saturating_add(1);
            } else {
                unhealthy_secs = 0;
            }
            let warn_now = unhealthy_secs >= LOAD_WARN_SECS;
            if warn_now != load_warning {
                load_warning = warn_now;
                if warn_now {
                    log::warn!(
                        "render load sustained: {load_pct}% of budget, {frames_this_sec} fps \
                         against a {target_fps:.0} fps target, {} late frames, for {unhealthy_secs}s",
                        second.late
                    );
                } else {
                    log::info!("render load back within budget");
                }
            }
            fps_hist.push_back(frames_this_sec);
            pps_hist.push_back(pkts_this_sec);
            frames_this_sec = 0;
            pkts_this_sec = 0;
            while fps_hist.len() > HIST_LEN {
                fps_hist.pop_front();
            }
            while pps_hist.len() > HIST_LEN {
                pps_hist.pop_front();
            }
        }

        // Status at ~2 Hz.
        fps_ema = fps_ema * 0.9 + (1.0 / dt.max(1e-6)) * 0.1;
        frame_ms_ema = frame_ms_ema * 0.9 + frame_ms * 0.1;
        if last_status.elapsed() > Duration::from_millis(500) {
            last_status = Instant::now();
            let status = {
                let mut st = state.status.lock();
                st.engine_fps = fps_ema;
                st.frame_time_ms = frame_ms_ema;
                st.sacn_enabled = cfg.output.enabled;
                // Last full-second bucket: steady, unlike a fractional-window ratio.
                st.sacn_pps = pps_hist.back().copied().unwrap_or(0);
                if let Some(sender) = sacn.as_ref() {
                    st.sacn_error = sender.error_message();
                }
                st.fps_history = fps_hist.iter().copied().collect();
                st.pps_history = pps_hist.iter().copied().collect();
                st.load_history = timing.load_hist.iter().copied().collect();
                st.late_history = timing.late_hist.iter().copied().collect();
                st.worst_frame_history = timing.worst_hist.iter().copied().collect();
                st.frame_budget_ms = 1000.0 / cfg.render.fps.clamp(1.0, 240.0);
                st.slowest_frame = timing.slowest();
                st.load_warning = load_warning;
                {
                    let (events, flapping) =
                        crate::display::summarize(&state.display_events.lock(), Instant::now());
                    st.display_events = events;
                    st.display_flapping = flapping;
                    st.gpu_resets = state.gpu_resets.load(Ordering::Relaxed);
                    st.gpu_reset_secs_ago = state
                        .gpu_reset_at
                        .lock()
                        .map(|at| at.elapsed().as_secs_f32());
                    st.display_links =
                        state.display_links.lock().iter().map(|l| l.to_info()).collect();
                    let tdr = state.tdr_counts.load(Ordering::Relaxed);
                    st.tdr_last_hour = (tdr >> 32) as u32;
                    st.tdr_last_day = tdr as u32;
                }
                st.master_brightness = render_master_brightness;
                st.master_speed = render_master_speed;
                st.light_path = state.light.now();
                st.render_transition_active = handoff_active;
                st.render_transition_progress = handoff_progress;
                st.patch_active = patch_rt.is_some();
                st.patch_touch = patch_rt
                    .as_ref()
                    .is_some_and(|rt| crate::patch::codegen::uses_touch(rt.doc()));
                if patch_rt.is_some() {
                    if st.patch_taps != patch_taps {
                        st.patch_taps.clone_from(&patch_taps);
                    }
                } else {
                    st.patch_taps.clear();
                }
                st.show = show_status.clone();
                let recording = state.performance_recording.lock();
                st.performance_recording = recording.is_some();
                st.performance_recording_name = recording
                    .as_ref()
                    .map(|r| r.name.clone())
                    .unwrap_or_default();
                st.performance_recording_secs = recording
                    .as_ref()
                    .map(|r| r.started.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                st.test = test_status.clone();
                st.game = crate::protocol::GameModeStatus {
                    active: game_desired,
                    summary: match (game_desired, state.game.lock().started) {
                        (Some(kind), _) if deck_game == Some(kind) => format!(
                            "{} · {}",
                            kind.label(),
                            game_rt
                                .as_ref()
                                .and_then(|runtime| runtime.sim.detail())
                                .unwrap_or_default()
                        ),
                        (Some(kind), Some(started)) => format!(
                            "{} · {} · {} min",
                            kind.label(),
                            game_rt
                                .as_ref()
                                .and_then(|runtime| runtime.sim.detail())
                                .unwrap_or_else(|| format!("{} species", game_species)),
                            started.elapsed().as_secs() / 60
                        ),
                        // A playlist cue is driving; there is no manual start time.
                        (Some(kind), None) => {
                            format!(
                                "{} · {} · scheduled",
                                kind.label(),
                                game_rt
                                    .as_ref()
                                    .and_then(|runtime| runtime.sim.detail())
                                    .unwrap_or_else(|| format!("{} species", game_species))
                            )
                        }
                        _ => String::new(),
                    },
                    species: game_species,
                    effects_overlay: game_overlay,
                    from_floor: game_from_floor,
                    blocked_by_show: cfg.running_show().map(|p| p.name.clone()),
                    doom: game_rt.as_ref().and_then(|rt| rt.sim.doom_status()),
                    ended: game_ended_recently.clone(),
                };
                st.bad_apple = {
                    let library = state.bad_apple.lock();
                    crate::protocol::BadAppleStatus {
                        video: library.video(),
                        error: library.error.clone(),
                        deck: bad_apple_lock.map(|lock| lock.deck),
                        dismissed: bad_apple_dismissed,
                        playing: game_rt
                            .as_ref()
                            .filter(|rt| game_desired == Some(rt.kind))
                            .and_then(|rt| rt.sim.bad_apple_status()),
                        audio: library.audio,
                        job: library.job.clone(),
                        job_error: library.job_error.clone(),
                    }
                };
                st.discovery_running = state
                    .discovery_running
                    .load(std::sync::atomic::Ordering::Relaxed);
                let pioneer_tracks = state.pioneer_tracks.lock();
                st.pro_dj_link_devices = pioneer_devices
                    .iter()
                    .map(|device| (device, crate::rhythm::deck_playhead(device, pioneer_tracks.get(&device.number))))
                    .map(|(device, playhead)| crate::protocol::ProDjLinkDeviceInfo {
                        number: device.number,
                        name: device.name.clone(),
                        tempo_master: device.tempo_master,
                        playing: device.playing,
                        cued: device.cued,
                        on_air: device.on_air,
                        looping: device.looping,
                        beat_number: device.beat_number,
                        phrase: pioneer_tracks
                            .get(&device.number)
                            .and_then(|track| track.phrase_analysis.as_ref())
                            .and_then(|analysis| {
                                crate::prolink_analysis::active_phrase(
                                    analysis,
                                    device.beat_number,
                                    device.beat_phase,
                                )
                            }),
                        playhead_ms: playhead.map_or(device.playhead_ms, |(ms, _)| ms.max(0.0) as u32),
                        playhead_source: playhead
                            .map_or("", |(_, source)| source.label())
                            .into(),
                        track_length_secs: device.track_length_secs,
                        pitch_percent: device.pitch_percent,
                        track_bpm: device.track_bpm,
                        effective_bpm: device.effective_bpm,
                        phase_available: device.phase_available,
                        beat_phase: device.beat_phase,
                        bar_phase: device.bar_phase,
                        beat_elapsed_secs: device.beat_elapsed_secs,
                        beat_remaining_secs: device.beat_remaining_secs,
                        bar_elapsed_secs: device.bar_elapsed_secs,
                        bar_remaining_secs: device.bar_remaining_secs,
                        next_beat_ms: device.next_beat_ms,
                        second_beat_ms: device.second_beat_ms,
                        next_bar_ms: device.next_bar_ms,
                        fourth_beat_ms: device.fourth_beat_ms,
                        second_bar_ms: device.second_bar_ms,
                        eighth_beat_ms: device.eighth_beat_ms,
                        synced: device.synced,
                        beat_in_bar: device.beat_in_bar,
                        play_state: device.play_state,
                        status_flags: device.status_flags,
                        beats_until_cue: device.beats_until_cue,
                    })
                    .collect();
                st.pro_dj_link_network_devices = pioneer_network_devices
                    .iter()
                    .map(|device| crate::protocol::ProDjLinkNetworkDeviceInfo {
                        number: device.number,
                        name: device.name.clone(),
                        kind: device.kind.clone(),
                        ip: device.ip.to_string(),
                        mac: device.mac.clone(),
                    })
                    .collect();
                st.pro_dj_link_debug = state.pioneer_debug.lock().iter().cloned().collect();
                st.pro_dj_link_tracks = pioneer_tracks.values().cloned().collect();
                st.pro_dj_link_tracks.sort_by_key(|track| track.deck);
                st.video = {
                    let v = state.video.lock();
                    let owner_name = cfg
                        .clients
                        .iter()
                        .find(|c| c.id == v.owner_id)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| v.owner_id.clone());
                    crate::protocol::VideoSourceStatus {
                        active: v.active && v.width > 0 && v.height > 0,
                        owner_id: v.owner_id.clone(),
                        owner_name,
                        title: v.title.clone(),
                        source_url: v.source_url.clone(),
                        width: v.width,
                        height: v.height,
                        fps: v.fps,
                        frames: v.frames,
                    }
                };
                st.video_cache = {
                    let mut list: Vec<_> = state.video_cache.lock().values().cloned().collect();
                    list.sort_by(|a, b| a.id.cmp(&b.id));
                    list
                };
                st.public = state.public.lock().status(
                    &cfg.public,
                    state.public_listening.load(std::sync::atomic::Ordering::Relaxed),
                    &state.public_error.lock(),
                    Instant::now(),
                );
                st.client_list = {
                    let connected = state.connected_clients.lock();
                    let activity = state.client_activity.lock();
                    let gate = state.preview_gate.lock();
                    let now = Instant::now();
                    // Connection order among the devices connected right now,
                    // so the roster reads first-come first-listed.
                    let mut live: Vec<(u64, &str)> = connected
                        .values()
                        .map(|id| {
                            (
                                activity.get(id).map_or(0, |a| a.connect_seq),
                                id.as_str(),
                            )
                        })
                        .collect();
                    live.sort();
                    live.dedup_by(|a, b| a.1 == b.1);
                    cfg.clients
                        .iter()
                        .map(|c| {
                            let conns: Vec<u64> = connected
                                .iter()
                                .filter(|(_, id)| **id == c.id)
                                .map(|(conn, _)| *conn)
                                .collect();
                            let is_connected = !conns.is_empty();
                            let viewing = conns.iter().any(|conn| gate.active.contains(conn));
                            let queued = conns
                                .iter()
                                .filter_map(|conn| gate.position(*conn))
                                .min()
                                .unwrap_or(0);
                            let act = activity.get(&c.id).copied().unwrap_or_default();
                            let (last_input, last_input_secs) = act
                                .last_input
                                .map(|(at, kind)| {
                                    (
                                        Some(kind.to_owned()),
                                        Some(now.saturating_duration_since(at).as_secs_f32()),
                                    )
                                })
                                .unwrap_or((None, None));
                            crate::protocol::ClientInfo {
                                id: c.id.clone(),
                                name: c.name.clone(),
                                guardrail: c.guardrail.clone(),
                                connected: is_connected,
                                revoked: c.revoked,
                                admin: c.admin,
                                order: if is_connected {
                                    live.iter()
                                        .position(|(_, id)| *id == c.id)
                                        .map_or(0, |p| p as u32 + 1)
                                } else {
                                    0
                                },
                                viewing,
                                queued,
                                last_input,
                                last_input_secs,
                            }
                        })
                        .collect()
                };
                // Status BPM fields report the TRUE musical tempo everywhere.
                // The Half/Double beat-time modifier changes how visuals divide
                // the beat — it lives in the phase (see `effective_beat_phase`
                // on the GPU uniforms above), never in the reported number.
                st.rhythm = if let Some(bpm) = cfg.render.manual_bpm {
                    crate::protocol::RhythmStatus {
                        active: true,
                        source: "manual".into(),
                        detail: "manual override".into(),
                        bpm,
                        beat_phase: audio[0].beat_phase,
                        running: true,
                        ..Default::default()
                    }
                } else if external_selected && external_clock.usable {
                    crate::protocol::RhythmStatus {
                        active: true,
                        source: if pioneer_selected {
                            "pro_dj_link".into()
                        } else {
                            "midi_clock".into()
                        },
                        detail: if pioneer_selected {
                            pioneer_label.clone()
                        } else {
                            cfg.rhythm.midi_port.clone().unwrap_or_default()
                        },
                        bpm: external_clock.bpm,
                        beat_phase: audio[0].beat_phase,
                        running: external_clock.running,
                        age_ms: external_clock.age_ms,
                        ..Default::default()
                    }
                } else if external_selected && cfg.rhythm.fallback_to_audio {
                    let fallback = &audio_inputs[fallback_index];
                    let id = cfg
                        .audio
                        .sources
                        .get(fallback_index)
                        .map(|s| s.id.as_str())
                        .unwrap_or("missing");
                    crate::protocol::RhythmStatus {
                        active: fallback.active && fallback.bpm > 0.0,
                        using_fallback: true,
                        source: "audio".into(),
                        detail: format!(
                            "{} unavailable; following {id}",
                            if pioneer_selected {
                                "PRO DJ LINK"
                            } else {
                                "MIDI"
                            }
                        ),
                        bpm: fallback.bpm,
                        beat_phase: audio[0].beat_phase,
                        running: fallback.active,
                        age_ms: external_clock.age_ms,
                    }
                } else if external_selected {
                    let detail = if pioneer_selected && !pioneer_error.is_empty() {
                        pioneer_error.clone()
                    } else if pioneer_selected {
                        "waiting for PRO DJ LINK beat packets".into()
                    } else if cfg.rhythm.midi_port.is_none() {
                        "select a MIDI input".into()
                    } else if !external_clock.running && external_clock.bpm > 0.0 {
                        "MIDI transport stopped".into()
                    } else if external_clock.bpm > 0.0 {
                        "MIDI clock timed out".into()
                    } else {
                        format!(
                            "waiting for {}",
                            cfg.rhythm.midi_port.as_deref().unwrap_or("MIDI clock")
                        )
                    };
                    crate::protocol::RhythmStatus {
                        source: if pioneer_selected {
                            "pro_dj_link".into()
                        } else {
                            "midi_clock".into()
                        },
                        detail,
                        running: external_clock.running,
                        age_ms: external_clock.age_ms,
                        ..Default::default()
                    }
                } else {
                    let display = audio_inputs
                        .iter()
                        .enumerate()
                        .find(|(i, a)| *i < cfg.audio.sources.len() && a.active && a.bpm > 0.0)
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    let id = cfg
                        .audio
                        .sources
                        .get(display)
                        .map(|s| s.id.as_str())
                        .unwrap_or("none");
                    crate::protocol::RhythmStatus {
                        active: audio_inputs[display].active && audio_inputs[display].bpm > 0.0,
                        source: "layer_audio".into(),
                        detail: format!("per-layer audio; showing {id}"),
                        bpm: audio_inputs[display].bpm,
                        beat_phase: audio[display].beat_phase,
                        running: audio_inputs[display].active,
                        ..Default::default()
                    }
                };
                st.audio = state
                    .audio
                    .iter()
                    .zip(cfg.audio.sources.iter())
                    .enumerate()
                    .map(|(i, (slot, src))| {
                        let a = slot.lock();
                        crate::protocol::AudioSourceStatus {
                            id: src.id.clone(),
                            active: a.active,
                            detail: match a.health {
                                crate::audio::HEALTH_WAITING => "waiting for device".into(),
                                _ => String::new(),
                            },
                            level: a.level,
                            bass: a.bass,
                            mid: a.mid,
                            treble: a.treble,
                            // The uniform's bpm runs at the beat-time display
                            // rate; undo the exact 0.5/1/2 factor so the panel
                            // shows the tempo of the music.
                            bpm: audio[i].bpm / cfg.render.beat_time.multiplier(),
                            bpm_confidence: audio[i].bpm_conf,
                            beat_phase: audio[i].beat_phase,
                        }
                    })
                    .collect();
                st.clone()
            };
            let _ = state.events.send(ServerMsg::Status { status });
        }

        // Decay the shake control input.
        state.control.lock().shake *= (-dt / 0.3).exp();
    }

    // Shutdown (app exit). Close the stream so the rig goes dark deliberately
    // instead of freezing on the last frame — but not after a handover, where the
    // successor is already driving the same CID.
    if !state.leaving.load(Ordering::SeqCst)
        && let Some(s) = sacn.as_mut()
    {
        s.send_terminate();
    }
    state.sacn_terminated.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::{DiscreteParam, LayerCfg, LayerKind};
    use chrono::NaiveTime;

    /// The layer shader has no other automated check — this is what catches a
    /// typo in `gate.wgsl` without a GPU.
    #[test]
    fn gate_wgsl_validates_with_naga() {
        let src = shader_source();
        let module = naga::front::wgsl::parse_str(&src)
            .unwrap_or_else(|e| panic!("gate.wgsl failed to parse: {e}"));
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("gate.wgsl failed validation: {e:?}"));
    }

    /// Spiral's arm count: `floor(param_a * 12)`.
    const ARMS: DiscreteParam = DiscreteParam {
        index: 0,
        steps: 12.0,
        bias: 0.0,
    };

    fn arms_of(v: f32) -> f32 {
        (v * ARMS.steps).floor()
    }

    #[test]
    fn discrete_walk_ignores_dithering_across_a_boundary() {
        // param_a = 0.51 sits 0.12 of a cell above the 6-arm boundary, which is
        // well inside the walk's wander radius — the case from the field report.
        let mut d = DiscreteWalk::default();
        let mut jitter = 0.0f32;
        for _ in 0..600 {
            jitter = -jitter;
            let walked = 0.51 + jitter * 0.015;
            let v = walked_discrete(&mut d, 0.51, walked, &ARMS, 1.0 / 60.0);
            assert_eq!(arms_of(v), 6.0, "walked {walked} escaped the held cell");
            jitter = if jitter == 0.0 { 1.0 } else { jitter };
        }
    }

    #[test]
    fn discrete_walk_steps_once_the_excursion_is_committed() {
        let mut d = DiscreteWalk::default();
        assert_eq!(
            arms_of(walked_discrete(&mut d, 0.51, 0.51, &ARMS, 0.0)),
            6.0
        );

        // A clear excursion into the 5-arm cell, but not yet held long enough.
        for _ in 0..60 {
            let v = walked_discrete(&mut d, 0.51, 0.44, &ARMS, 1.0 / 60.0);
            assert_eq!(arms_of(v), 6.0, "stepped before serving the dwell");
        }
        // Past the dwell it commits.
        for _ in 0..120 {
            walked_discrete(&mut d, 0.51, 0.44, &ARMS, 1.0 / 60.0);
        }
        let v = walked_discrete(&mut d, 0.51, 0.44, &ARMS, 1.0 / 60.0);
        assert_eq!(
            arms_of(v),
            5.0,
            "never stepped despite a sustained excursion"
        );
    }

    #[test]
    fn discrete_walk_follows_the_operator_without_waiting() {
        let mut d = DiscreteWalk::default();
        walked_discrete(&mut d, 0.51, 0.51, &ARMS, 1.0 / 60.0);
        // Operator drags the slider to 3 arms: no dwell, it lands this frame.
        let v = walked_discrete(&mut d, 0.29, 0.29, &ARMS, 1.0 / 60.0);
        assert_eq!(arms_of(v), 3.0);
    }

    #[test]
    fn discrete_walk_round_mode_lands_on_the_intended_cell() {
        // Video mirrors: floor(param_b * 10 + 0.5) — boundaries offset by half a cell.
        let spec = DiscreteParam {
            index: 1,
            steps: 10.0,
            bias: 0.5,
        };
        for base in [0.0, 0.21, 0.5, 0.77, 1.0] {
            let mut d = DiscreteWalk::default();
            let v = walked_discrete(&mut d, base, base, &spec, 0.0);
            assert_eq!(
                (v * 10.0 + 0.5).floor(),
                (base * 10.0 + 0.5).floor(),
                "base {base} did not round-trip"
            );
        }
    }

    fn layer(kind: LayerKind) -> LayerCfg {
        LayerCfg {
            kind,
            audio_amount: 0.0,
            ..Default::default()
        }
    }

    #[test]
    fn phase_rate_reproduces_the_shader_expressions() {
        // SpokeChase at the defaults: (0.2 + 0.5*1.5) * 0.2, running outward.
        let mut l = layer(LayerKind::SpokeChase);
        l.param_b = 0.25; // dir = +1
        assert!((l.phase_rate(0.0) - 0.19).abs() < 1e-6);
        l.param_b = 0.75; // dir = -1
        assert!((l.phase_rate(0.0) + 0.19).abs() < 1e-6);

        // Audio speeds the comets up rather than teleporting them.
        l.param_b = 0.25;
        l.audio_amount = 1.0;
        assert!(l.phase_rate(1.0) > l.phase_rate(0.0));

        assert!((layer(LayerKind::Sparkle).phase_rate(0.0) - 14.0).abs() < 1e-6);
        assert!((layer(LayerKind::Meteors).phase_rate(0.0) - 0.75).abs() < 1e-6);
        assert!((layer(LayerKind::Warp).phase_rate(0.0) - 1.5).abs() < 1e-6);
        // Everything else integrates plain time.
        assert_eq!(layer(LayerKind::Fire).phase_rate(1.0), 1.0);
        assert_eq!(layer(LayerKind::Spiral).phase_rate(1.0), 1.0);
    }

    #[test]
    fn split_phase_keeps_full_resolution_at_long_uptime() {
        // A week of Sparkle at its fastest: 24/s for 7 days.
        let l = layer(LayerKind::Sparkle);
        let phase = 24.0 * 7.0 * 86_400.0 + 0.375;
        let (frac, epoch) = l.split_phase(phase);
        assert_eq!(epoch, 14_515_200);
        assert_eq!(frac, 0.375, "the fraction must survive exactly");

        // Every frame of motion still lands, which is the whole point. A frame
        // at 60 fps advances this layer by 0.4.
        let step = 24.0 / 60.0;
        let split: Vec<f64> = (0..5)
            .map(|i| {
                let (f, e) = l.split_phase(phase + step * i as f64);
                e as f64 + f as f64
            })
            .collect();
        for pair in split.windows(2) {
            assert!(
                (pair[1] - pair[0] - step).abs() < 1e-6,
                "split lost a frame of motion: {pair:?}"
            );
        }

        // Handed over as a bare f32 it would not: at this magnitude the gap
        // between representable f32s is 1.0, so most frames round to no motion
        // at all and the rest jump by a whole twinkle.
        let bare: Vec<f32> = (0..5).map(|i| (phase + step * i as f64) as f32).collect();
        assert!(
            bare.windows(2).any(|p| p[0] == p[1]),
            "expected the unsplit f32 to swallow a frame: {bare:?}"
        );

        // Kinds that read phase as an angle are handed it untouched.
        let (p, e) = layer(LayerKind::Fire).split_phase(1234.5);
        assert_eq!((p, e), (1234.5, 0));

        // A layer running backwards clamps, as the shaders' max(t, 0) did.
        assert_eq!(l.split_phase(-5.25), (0.0, 0));
    }

    #[test]
    fn phase_periods_are_whole_turns_for_every_multiplier() {
        // Each claimed period must turn every phase multiplier in that kind's
        // shader body into a whole number of turns, or the wrap is visible.
        use std::f64::consts::TAU;
        let whole = |period: f64, mult: f64| {
            let turns = period * mult / TAU;
            (turns - turns.round()).abs() < 1e-9
        };
        let check = |kind: LayerKind, mults: &[f64]| {
            let p = layer(kind)
                .phase_period()
                .expect("kind should claim a period");
            for m in mults {
                assert!(whole(p, *m), "{kind:?}: multiplier {m} is not whole at {p}");
            }
        };
        // case 5, case 6, case 13, case 19 — see gate.wgsl.
        check(LayerKind::Spiral, &[1.0]);
        check(LayerKind::Plasma, &[1.0, 0.7, 1.3]);
        check(LayerKind::Interference, &[0.31, 0.23, 1.0, 0.8]);
        check(LayerKind::Video, &[0.08]);
        // case 4 — harmonics 1..=7 give multipliers 1 + 0.2*h.
        let radial: Vec<f64> = (1..=7).map(|h| 1.0 + 0.2 * h as f64).collect();
        check(LayerKind::RadialWaves, &radial);
        // case 7 is fract(), not a turn: period 1.
        assert_eq!(layer(LayerKind::SpokeChase).phase_period(), Some(1.0));

        // The hash-indexed kinds must NOT claim one — wrapping re-rolls them.
        for kind in LayerKind::ALL {
            if kind.phase_uses_epoch() {
                assert_eq!(layer(kind).phase_period(), None, "{kind:?}");
            }
        }
    }

    #[test]
    fn phase_reset_time_parses_or_disables_itself() {
        assert_eq!(parse_hhmm("12:00"), NaiveTime::from_hms_opt(12, 0, 0));
        assert_eq!(parse_hhmm("09:30"), NaiveTime::from_hms_opt(9, 30, 0));
        assert_eq!(parse_hhmm("0:05"), NaiveTime::from_hms_opt(0, 5, 0));
        // A typo disables the reset rather than firing it at midnight.
        assert_eq!(parse_hhmm("noon"), None);
        assert_eq!(parse_hhmm("25:00"), None);
        assert_eq!(parse_hhmm("12:60"), None);
        assert_eq!(parse_hhmm(""), None);
        // The shipped default is inside the daylight window the Gate is invisible in.
        let at = parse_hhmm(
            crate::config::RenderConfig::default()
                .phase_reset_at
                .as_deref()
                .expect("a default reset time"),
        )
        .expect("the default must parse");
        assert!(at >= NaiveTime::from_hms_opt(9, 0, 0).unwrap());
        assert!(at <= NaiveTime::from_hms_opt(17, 0, 0).unwrap());
    }
}
