//! Graph → WGSL transpiler. Field nodes stay SYMBOLIC: each becomes a WGSL
//! function over the per-pixel `Ctx`, composed by direct calls, so a whole
//! patch still renders in one compute dispatch with zero per-frame GPU state
//! (the TiXL model — see plans/node-graph.md). The exception is a texture the
//! patch renders itself (Render to texture, Blur, Trails): each owns a region
//! of the grid buffer (binding 11) and fills it in grid passes, entry points
//! the host dispatches before `main` (`Program::grid_passes`;
//! plans/xy-grid.md). A patch without one stays a single dispatch.
//!
//! Scalar/Event nodes run on the CPU (patch/eval.rs). Every value crossing the
//! CPU→GPU boundary gets a slot in the parameter slab (binding 8): each Number
//! param of every GPU node, plus each Scalar wire adapted into a field input.
//! Param edits and scalar wiring therefore never recompile the shader — only
//! topology and Select params do (Selects are baked as constants).
//!
//! Identifier safety: generated code references only mangled names (`n<i>_f`)
//! and `P[<n>]`. User strings never reach WGSL — a node named `active` (a WGSL
//! reserved word that once killed the engine thread) cannot hurt us.

use super::code;
use super::registry;
use super::validate::{self, Validated};
use super::{NodeInst, PatchDoc, Shape};
use std::collections::HashMap;
use std::fmt::Write as _;

/// Capacity of the GPU parameter slab (f32 slots). 256 nodes × ~8 params fits.
pub const MAX_SLAB_FLOATS: usize = 2048;

/// Mini-preview cell cap: bounds the preview dispatch (spokes × pixels × N
/// invocations) and the batch bandwidth. Patches past the cap preview their
/// first N field nodes in graph order.
pub const MAX_PREVIEW_NODES: usize = 32;
/// Radial samples per spoke in a mini-preview cell. The polar math is fully
/// normalized (`r01 = i / (pixels - 1)`), so a shorter spoke renders the same
/// pattern — 16 samples is plenty for a thumbnail under ~120 px.
pub const MINI_PIXELS: u32 = 16;
/// Scalar-meter cap for the same reason (each is only 8 bytes per batch, but
/// the meta list and the UI both want a bound).
pub const MAX_PREVIEW_SCALARS: usize = 64;
/// Debug nodes shown at every LED (`Program::full_cells`): each is a whole
/// frame's work, so a patch gets this many; the rest show as minis.
pub const MAX_FULL_TAPS: usize = 4;

/// The runtime library every generated shader starts with: bindings, the
/// per-pixel `Ctx`, noise/colour helpers, and the effect/dab renderers.
pub const PATCH_LIB_WGSL: &str = include_str!("../shaders/patch_lib.wgsl");

/// Everything the engine + evaluator need to run one compiled patch.
#[derive(Debug, Clone)]
pub struct Program {
    pub wgsl: String,
    pub slab_len: usize,
    pub slots: Vec<SlabSlot>,
    /// CPU (Scalar/Event) node indices in dependency order.
    pub cpu_order: Vec<usize>,
    /// (to_node, to_port) → (from_node, from_port), for CPU-side input lookup.
    pub wires: HashMap<(usize, String), (usize, String)>,
    /// Companion module for per-node mini previews: same node functions and
    /// parameter slab, but the entry point renders `preview_cells[slot]`'s
    /// output into `OUT[slot * spokes * pixels + pix]`. Never empty: the
    /// Output always has a cell.
    pub preview_wgsl: String,
    /// What each preview cell slot renders.
    pub preview_cells: Vec<PreviewCell>,
    /// CPU node scalar outputs (doc node index, port) for amplitude meters.
    pub preview_scalars: Vec<(usize, String)>,
    /// A third module for the Debug nodes whose Resolution is Every LED: the
    /// preview's entry point over `full_cells`, run with the main pass's
    /// globals (every LED) instead of the preview's, into its own buffer.
    /// Those taps keep their mini cell too, for a host without this pass.
    /// Empty when there are none.
    pub full_wgsl: String,
    pub full_cells: Vec<PreviewCell>,
    /// Where each GPU Code node's body sits in `wgsl` (and `preview_wgsl`,
    /// which shares the node functions), so a shader error can point at the
    /// user's own lines (see [`Program::relocate_error`]).
    pub code_lines: Vec<CodeLines>,
    /// Still image nodes and their media cell (1..=MAX_PATCH_IMAGES), in
    /// document order; the host uploads each node's image to its cell.
    pub images: Vec<(usize, u32)>,
    /// Entry points to dispatch, in order, before `main` (and, on a host
    /// that renders previews with their own buffers, before the preview
    /// `main`): each fills part of a texture the patch renders itself. Empty
    /// for a patch without one, which stays a single dispatch.
    pub grid_passes: Vec<GridPass>,
    /// Bytes of the grid buffer (binding 11) the passes use; 0 without any.
    /// Hosts bind at least one cell and clear it when the program changes.
    pub grid_bytes: usize,
    /// The document this program was generated from, with every sub-patch
    /// inlined: every node index above refers to it.
    pub doc: PatchDoc,
    /// Live param changes addressed to a sub-patch node, mapped to the
    /// inlined node (see `flatten::Flat::aliases`).
    pub aliases: HashMap<(String, String), (String, String)>,
}

/// One f32 in the parameter slab, filled by the evaluator every frame.
#[derive(Debug, Clone)]
pub struct SlabSlot {
    pub slot: usize,
    /// The GPU node this value feeds.
    pub node: usize,
    /// `Some(param)`: a Number param — knob value is the unwired fallback.
    /// `None`: a Scalar wire adapted into a shaped field input (`wired` is set).
    pub param: Option<String>,
    /// Upstream CPU node + output port when a wire overrides the knob.
    pub wired: Option<(usize, String)>,
    /// Integrate the value over time (× master speed) into a phase.
    pub integrate: bool,
}

/// One grid pass: an entry point of both `wgsl` and `preview_wgsl`, run with
/// one invocation per cell (`cells.div_ceil(256)` workgroups).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridPass {
    pub entry: String,
    pub cells: u32,
}

/// A texture the patch renders: its node, the first GRID cell of its
/// regions, its size a side, and how many regions it takes (Blur's scratch,
/// Trails' last frame follow the first).
#[derive(Debug, Clone, Copy)]
struct GridAlloc {
    node: usize,
    base: u32,
    res: u32,
}

impl GridAlloc {
    /// The cell after the first region (Blur's scratch, Trails' last frame).
    fn second(&self) -> u32 {
        self.base + crate::abi::GRID_REGION_CELLS as u32
    }
    fn cells(&self) -> u32 {
        self.res * self.res
    }
}

/// The GRID regions a node's rendered texture takes; 0 for anything else.
/// A Code node that renders a Texture keeps its last frame, as Trails does.
fn grid_regions(node: &NodeInst) -> u32 {
    match node.kind.as_str() {
        "render_texture" => 1,
        "texture_blur" | "texture_trails" => 2,
        _ if node.code().is_some_and(|d| d.texture_output().is_some()) => 2,
        _ => 0,
    }
}

/// A rendered texture's cells a side. A Code node keeps its size on the
/// Texture output port, since its params are its knobs (an input named
/// `resolution` is a knob, not this); the built-in kinds have a
/// `resolution` Select. Never more than a region holds.
fn grid_res(node: &NodeInst) -> u32 {
    let res = match node.code().and_then(|d| d.texture_output()) {
        Some(out) => out.resolution,
        None => registry::grid_resolution(node.params.get("resolution").copied().unwrap_or(0.0).max(0.0) as u32),
    };
    res.clamp(1, crate::abi::GRID_SIZE as u32)
}

/// One mini-preview cell: a node's principal output (`port` None: its `out`,
/// or what a stream/texture source would draw), or one more field output of
/// a Code node, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewCell {
    pub node: usize,
    pub port: Option<String>,
}

impl Program {
    /// The node id of each `full_cells` slot (the mini is `node:<id>`, as
    /// its mini cell's).
    pub fn full_keys(&self) -> Vec<String> {
        self.full_cells.iter().map(|c| self.doc.nodes[c.node].id.clone()).collect()
    }

    /// The key of each preview cell, in slot order: the node id, or
    /// `"<id>:<port>"` for a Code node's extra outputs. Hosts prefix it with
    /// `node:` to name the mini.
    pub fn preview_keys(&self) -> Vec<String> {
        self.preview_cells
            .iter()
            .map(|c| {
                let id = &self.doc.nodes[c.node].id;
                match &c.port {
                    Some(p) => format!("{id}:{p}"),
                    None => id.clone(),
                }
            })
            .collect()
    }
}

/// Where a GPU Code node's body landed in the generated module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeLines {
    /// Doc node index (into `Program::doc`).
    pub node: usize,
    /// 1-based line of `wgsl` holding the body's first line.
    pub first: usize,
    /// Lines in the body.
    pub count: usize,
}

impl Program {
    /// For a 1-based line of `wgsl`, the Code node whose body holds it and
    /// the 1-based line within that body.
    pub fn code_line(&self, line: usize) -> Option<(usize, usize)> {
        self.code_lines
            .iter()
            .find(|c| line >= c.first && line < c.first + c.count)
            .map(|c| (c.node, line - c.first + 1))
    }

    /// `msg` with every `wgsl:L:C` location (naga's and WebGPU's habit) that
    /// falls inside a Code node's body rewritten as `Code node "<name>" line
    /// N:C`, so the error reads against what the user typed. Locations
    /// elsewhere in the module are left alone.
    pub fn relocate_error(&self, msg: &str) -> String {
        const KEY: &str = "wgsl:";
        let mut out = String::with_capacity(msg.len());
        let mut rest = msg;
        while let Some(at) = rest.find(KEY) {
            out.push_str(&rest[..at]);
            let after = &rest[at + KEY.len()..];
            let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
            let l = digits(after);
            let (line, col, consumed) = match (l > 0, after[l..].strip_prefix(':')) {
                (true, Some(tail)) => {
                    let c = digits(tail);
                    if c > 0 {
                        (after[..l].parse::<usize>().ok(), tail[..c].parse::<usize>().ok(), l + 1 + c)
                    } else {
                        (None, None, 0)
                    }
                }
                _ => (None, None, 0),
            };
            match (line, col, consumed) {
                (Some(line), Some(col), consumed) if consumed > 0 => {
                    if let Some((node, body_line)) = self.code_line(line) {
                        let n = &self.doc.nodes[node];
                        let name = if n.name.is_empty() { n.id.as_str() } else { n.name.as_str() };
                        let _ = write!(out, "Code node \"{name}\" line {body_line}:{col}");
                    } else {
                        out.push_str(&rest[at..at + KEY.len() + consumed]);
                    }
                    rest = &after[consumed..];
                }
                _ => {
                    out.push_str(KEY);
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }
}

/// How a node's principal output thumbnails. Field nodes render their own
/// function. The stream and texture sources have no function (their
/// consumers read the buffers directly), so they preview as their default
/// consumer would draw them with every knob at 1: the strokes with their own
/// pens, the effects this chain carries, the texture mapped straight onto the
/// ring. The cell shows what the node hands on before any downstream knobs.
/// The Output hands nothing on: its cell is the frame the gate shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewStyle {
    Color,
    Gray,
    Points,
    Effects,
    Texture,
    Final,
}

fn preview_style(node: &NodeInst) -> Option<PreviewStyle> {
    match node.kind.as_str() {
        "output" => return Some(PreviewStyle::Final),
        "touch_dabs" => return Some(PreviewStyle::Points),
        "effects_in" | "event_effect" => return Some(PreviewStyle::Effects),
        "video_in" | "image_in" | "clip" | "bad_apple" => return Some(PreviewStyle::Texture),
        _ => {}
    }
    if grid_regions(node) > 0 {
        return Some(PreviewStyle::Texture);
    }
    // A Code node previews its principal output; built-ins their `out`.
    let shape = match node.code() {
        Some(def) => def.principal().map(|p| p.shape),
        None => node.output_shape("out"),
    };
    match shape {
        Some(s) if s.is_color_field() => Some(PreviewStyle::Color),
        Some(s) if s.is_grey_field() => Some(PreviewStyle::Gray),
        _ => None,
    }
}

/// Whether this node gets a mini-preview cell. A Debug node gets one when
/// it is fed something a ring can show (see `debug_feeds`), which takes the
/// wires to know.
pub fn previewable(node: &NodeInst) -> bool {
    preview_style(node).is_some()
}

/// How a wire of `shape` thumbnails in a Debug node's ring; `None` for the
/// ones it meters instead (Scalar, Event).
fn tap_style(shape: Shape) -> Option<PreviewStyle> {
    match shape {
        s if s.is_color_field() => Some(PreviewStyle::Color),
        s if s.is_grey_field() => Some(PreviewStyle::Gray),
        Shape::Points => Some(PreviewStyle::Points),
        Shape::Effects => Some(PreviewStyle::Effects),
        Shape::Texture => Some(PreviewStyle::Texture),
        _ => None,
    }
}

/// Every wired Debug node, in document order, with the shape it is fed.
fn debug_feeds(doc: &PatchDoc, wires: &HashMap<(usize, String), (usize, String)>) -> Vec<(usize, Shape)> {
    doc.nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.kind == registry::DEBUG_KIND)
        .filter_map(|(i, _)| {
            let (from, port) = wires.get(&(i, "in".to_string()))?;
            Some((i, doc.nodes[*from].output_shape(port)?))
        })
        .collect()
}

/// A Debug node the gate's Live tab shows (its `live` Select is "Editor and
/// Live"): its id in the flattened document (the key its mini goes by) and
/// the shape it is fed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTap {
    pub id: String,
    /// The node's name, or "Debug" when it has none.
    pub label: String,
    pub shape: Shape,
}

/// The Debug nodes of a compiled program that ask to be shown on Live, in
/// document order. Unwired ones show nothing, so they are left out.
pub fn live_taps(prog: &Program) -> Vec<LiveTap> {
    debug_feeds(&prog.doc, &prog.wires)
        .into_iter()
        .filter(|&(i, _)| prog.doc.nodes[i].param(registry::DEBUG_LIVE).round() >= 1.0)
        .map(|(i, shape)| {
            let n = &prog.doc.nodes[i];
            LiveTap {
                id: n.id.clone(),
                label: if n.name.is_empty() { "Debug".to_string() } else { n.name.clone() },
                shape,
            }
        })
        .collect()
}

/// Node kinds that read raw touch. A patch containing any of them owns the
/// touch surface: hosts send it raw touches instead of applying a tap or pen
/// tool (see crate::touch).
pub const TOUCH_KINDS: &[&str] = &["touch", "touch_mask", "touch_glow"];

/// Whether `doc` reads raw touch (and so owns the touch surface).
pub fn uses_touch(doc: &PatchDoc) -> bool {
    doc.nodes.iter().any(|n| TOUCH_KINDS.contains(&n.kind.as_str()))
}

/// Whether `doc` reads the host's live video (a Video in node, or a Code
/// body that samples it), so a host knows whether to upload frames.
pub fn uses_video(doc: &PatchDoc) -> bool {
    doc.nodes.iter().any(|n| {
        n.kind == "video_in" || n.code.as_ref().is_some_and(|c| c.body.contains("video_at"))
    })
}

/// The media cells the host fills with the Bad Apple!! frame each time it
/// changes (`bad_apple` nodes), so a host knows whether to decode frames.
pub fn bad_apple_cells(prog: &Program) -> Vec<u32> {
    prog.images
        .iter()
        .filter(|(n, _)| prog.doc.nodes[*n].kind == "bad_apple")
        .map(|&(_, slot)| slot)
        .collect()
}

/// Validate + transpile a patch. The single entry point the server (activation
/// check) and the engine (pipeline build) both use.
pub fn compile(doc: &PatchDoc) -> Result<Program, String> {
    // Sub-patches are inlined first; everything below sees plain nodes, and
    // the evaluator holds the same flattened document (`Program::doc`).
    let flat = crate::flatten::flatten(doc)?;
    let validated =
        validate::validate(&flat.doc).map_err(|errs| validate::errors_to_string(&errs))?;
    let mut prog = compile_validated(&flat.doc, &validated)?;
    prog.doc = flat.doc;
    prog.aliases = flat.aliases;
    Ok(prog)
}

fn compile_validated(doc: &PatchDoc, validated: &Validated) -> Result<Program, String> {
    let output = validated
        .output
        .ok_or_else(|| "patch has no Output node".to_string())?;

    for n in &doc.nodes {
        // A Note is text on the canvas and a Debug node only a mini: nothing
        // to run.
        if n.kind == registry::NOTE_KIND || n.kind == registry::DEBUG_KIND {
            continue;
        }
        if !n.is_cpu() && !n.is_gpu() {
            return Err(format!(
                "node kind \"{}\" is not renderable yet (planned for a later step)",
                n.kind
            ));
        }
    }

    let index: HashMap<&str, usize> = doc
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut wires: HashMap<(usize, String), (usize, String)> = HashMap::new();
    for e in &doc.edges {
        wires.insert(
            (index[e.to.node.as_str()], e.to.port.clone()),
            (index[e.from.node.as_str()], e.from.port.clone()),
        );
    }

    let cpu_order: Vec<usize> = validated
        .order
        .iter()
        .copied()
        .filter(|i| doc.nodes[*i].is_cpu())
        .collect();
    let gpu_order: Vec<usize> = validated
        .order
        .iter()
        .copied()
        .filter(|i| doc.nodes[*i].is_gpu())
        .collect();

    // -- Slab allocation ----------------------------------------------------
    let mut slots: Vec<SlabSlot> = Vec::new();
    // (node, param-or-port name) → slot index, for expression generation.
    let mut slot_of: HashMap<(usize, String), usize> = HashMap::new();
    for &i in &gpu_order {
        let node = &doc.nodes[i];
        for (name, knob) in node.knobs() {
            let slot = slots.len();
            slots.push(SlabSlot {
                slot,
                node: i,
                param: Some(name.clone()),
                wired: wires.get(&(i, name.clone())).cloned(),
                integrate: knob.integrate,
            });
            slot_of.insert((i, name), slot);
        }
        // Scalar wires adapted into shaped field inputs (e.g. LFO → Colorize.in).
        for (name, shape) in node.shaped_inputs() {
            if !shape.is_grey_field() {
                continue;
            }
            if let Some((from, port)) = wires.get(&(i, name.clone()))
                && doc.nodes[*from].is_cpu()
            {
                let slot = slots.len();
                slots.push(SlabSlot {
                    slot,
                    node: i,
                    param: None,
                    wired: Some((*from, port.clone())),
                    integrate: false,
                });
                slot_of.insert((i, name), slot);
            }
        }
    }
    if slots.len() > MAX_SLAB_FLOATS {
        return Err(format!(
            "patch needs {} parameter slots (limit {MAX_SLAB_FLOATS})",
            slots.len()
        ));
    }

    // -- Code generation ----------------------------------------------------
    // Still image and Clip nodes own media cells 1.. in document order.
    let images: Vec<(usize, u32)> = doc
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| validate::owns_media_cell(&n.kind))
        .zip(1u32..)
        .map(|((i, _), slot)| (i, slot))
        .collect();
    // Rendered textures take GRID regions in graph order, so each pass runs
    // after the ones it reads.
    let mut grids: Vec<GridAlloc> = Vec::new();
    let mut regions = 0u32;
    for &i in &gpu_order {
        let node = &doc.nodes[i];
        let n = grid_regions(node);
        if n == 0 {
            continue;
        }
        grids.push(GridAlloc {
            node: i,
            base: regions * crate::abi::GRID_REGION_CELLS as u32,
            res: grid_res(node),
        });
        regions += n;
    }
    if regions as usize > crate::abi::MAX_GRID_REGIONS {
        return Err(format!(
            "patch renders too many textures ({regions} of {} grid regions; Blur and Trails take two)",
            crate::abi::MAX_GRID_REGIONS
        ));
    }
    let g = Gen {
        doc,
        images: &images,
        grids: &grids,
        wires: &wires,
        slot_of: &slot_of,
        symbolic: false,
    };
    let mut code = String::new();
    code.push_str(PATCH_LIB_WGSL);
    code.push_str("\n// ---- generated from the patch graph ----\n");
    let mut code_lines = Vec::new();
    for &i in &gpu_order {
        if i == output {
            continue;
        }
        if doc.nodes[i].kind == code::KIND {
            code_lines.push(g.code_fn(&mut code, i)?);
        } else {
            g.node_fn(&mut code, i)?;
        }
    }
    // Fork before the entry point: the preview module reuses the same node
    // functions (and therefore the same parameter-slab layout) with a per-node
    // thumbnail main instead of the composited one.
    let mut preview_code = code.clone();
    let mut full_code = code.clone();
    let grid_passes = g.grid_fns(&mut code, false);
    g.grid_fns(&mut preview_code, true);
    g.grid_fns(&mut full_code, true);
    g.main_fn(&mut code, output)?;

    // The Output first, so the cap never drops the patch's result; then the
    // Debug nodes, so it never drops a tap someone placed to watch; then field
    // nodes and the stream/texture sources in graph order, then the Event
    // effects (CPU nodes whose effects stream previews like Triggered effects
    // does).
    // A Code node previews every field output: its principal one as the
    // node's cell, the others by port name.
    let output_cell = previewable(&doc.nodes[output]).then_some(PreviewCell { node: output, port: None });
    let taps: Vec<(usize, Shape)> = debug_feeds(doc, &wires);
    let tap_cells = taps
        .iter()
        .filter(|(_, shape)| tap_style(*shape).is_some())
        .map(|&(i, _)| PreviewCell { node: i, port: None });
    let node_cells = gpu_order
        .iter()
        .copied()
        .filter(|&i| i != output)
        .chain(
            cpu_order
                .iter()
                .copied()
                .filter(|&i| doc.nodes[i].kind == "event_effect"),
        )
        .filter(|&i| previewable(&doc.nodes[i]))
        .flat_map(|i| {
            let node = &doc.nodes[i];
            let mut cells = vec![PreviewCell { node: i, port: None }];
            if let Some(def) = node.code() {
                let principal = def.principal().map(|p| p.name.clone());
                cells.extend(
                    def.outputs
                        .iter()
                        .filter(|p| p.shape.is_field())
                        .filter(|p| Some(&p.name) != principal.as_ref())
                        .map(|p| PreviewCell {
                            node: i,
                            port: Some(p.name.clone()),
                        }),
                );
            }
            cells
        });
    let preview_cells: Vec<PreviewCell> =
        output_cell.into_iter().chain(tap_cells).chain(node_cells).take(MAX_PREVIEW_NODES).collect();
    let preview_wgsl = if preview_cells.is_empty() {
        String::new()
    } else {
        g.preview_main_fn(&mut preview_code, &preview_cells)?;
        preview_code
    };
    let full_cells: Vec<PreviewCell> = taps
        .iter()
        .filter(|&&(i, shape)| {
            tap_style(shape).is_some() && doc.nodes[i].param(registry::DEBUG_DETAIL).round() >= 1.0
        })
        .map(|&(i, _)| PreviewCell { node: i, port: None })
        .take(MAX_FULL_TAPS)
        .collect();
    let full_wgsl = if full_cells.is_empty() {
        String::new()
    } else {
        g.preview_main_fn(&mut full_code, &full_cells)?;
        full_code
    };
    // A Debug node fed a Scalar or an Event meters its own `in` (which
    // `eval::Runtime::scalar_value` reads through the wire), ahead of the
    // rest for the same reason as its cell.
    let tap_meters = taps
        .iter()
        .filter(|(_, shape)| matches!(shape, Shape::Scalar | Shape::Event))
        .map(|&(i, _)| (i, "in".to_string()));
    let preview_scalars: Vec<(usize, String)> = tap_meters
        .chain(cpu_order.iter().copied().flat_map(|i| {
            // Events meter too: the runtime reports a fire count for them.
            doc.nodes[i]
                .outputs()
                .into_iter()
                .filter(|(_, shape)| matches!(shape, Shape::Scalar | Shape::Event))
                .map(move |(name, _)| (i, name))
        }))
        // Then a CPU Code node's live values (`script::Script::probe_keys`),
        // after every real meter, so they never crowd one out.
        .chain(cpu_order.iter().copied().flat_map(|i| {
            let n = &doc.nodes[i];
            n.code()
                .filter(|_| n.is_cpu())
                .and_then(|def| crate::script::compile(def).ok())
                .map(|s| s.probe_keys().map(|k| (i, k.to_string())).collect::<Vec<_>>())
                .unwrap_or_default()
        }))
        .take(MAX_PREVIEW_SCALARS)
        .collect();

    Ok(Program {
        wgsl: code,
        slab_len: slots.len().max(1),
        slots,
        cpu_order,
        wires,
        preview_wgsl,
        preview_cells,
        preview_scalars,
        full_wgsl,
        full_cells,
        code_lines,
        images,
        grid_passes,
        grid_bytes: regions as usize * crate::abi::GRID_REGION_CELLS * crate::abi::GRID_CELL_BYTES,
        doc: PatchDoc::default(),
        aliases: HashMap::new(),
    })
}

struct Gen<'a> {
    doc: &'a PatchDoc,
    images: &'a [(usize, u32)],
    grids: &'a [GridAlloc],
    wires: &'a HashMap<(usize, String), (usize, String)>,
    slot_of: &'a HashMap<(usize, String), usize>,
    /// "Convert to Code" mode: knob refs are the knob's (port) name, field
    /// inputs the port's name (`name_at(ctx)` when sampled elsewhere), so a
    /// node's body reads as a Code node body. See `convert`.
    symbolic: bool,
}

/// A built-in GPU node's body as a Code node body would write it: knobs and
/// inputs by port name (see `Gen::symbolic`), one `return` at the end.
pub fn builtin_body(doc: &PatchDoc, node: usize) -> Result<String, String> {
    let wires = HashMap::new();
    let slot_of = HashMap::new();
    let g = Gen {
        doc,
        images: &[],
        grids: &[],
        wires: &wires,
        slot_of: &slot_of,
        symbolic: true,
    };
    g.body_of(node)
}

impl Gen<'_> {
    /// What a texture input samples: the live video (cell 0) for Video in,
    /// the upstream Still image's own media cell, or the current frame of the
    /// upstream Clip's sheet.
    fn texture_sample_expr(&self, node: usize) -> String {
        if self.symbolic {
            return "tex_at(uv)".to_string();
        }
        match self.upstream(node, "tex") {
            Some((from, _)) => self.texture_source_expr(*from),
            None => "video_at(uv)".to_string(),
        }
    }

    /// The RGBA a texture source node holds at `uv`: the live video frame,
    /// the Still image's own media cell, or the current frame of the Clip's
    /// sheet. Anything else reads as the live video.
    fn texture_source_expr(&self, from: usize) -> String {
        if let Some(g) = self.grids.iter().find(|g| g.node == from) {
            return format!("grid_at({}u, {}u, uv)", g.base, g.res);
        }
        let slot = self
            .images
            .iter()
            .find(|(i, _)| *i == from)
            .map(|(_, s)| *s)
            .unwrap_or(0);
        match self.doc.nodes[from].kind.as_str() {
            // The host writes the current frame into the node's cell.
            "image_in" | "bad_apple" => format!("image_at({slot}u, uv)"),
            "clip" => {
                let grid = [4u32, 8, 2][self.select(from, "grid").min(2) as usize];
                format!(
                    "clip_at({slot}u, uv, clip_frame({phase}, {frames}, {mode}u, {scrub}), {grid}u)",
                    phase = self.p(from, "fps"),
                    frames = self.p(from, "frames"),
                    mode = self.select(from, "mode"),
                    scrub = self.p(from, "scrub"),
                )
            }
            _ => "video_at(uv)".to_string(),
        }
    }

    /// The effect sources a stream wired into `node.port` carries, walking
    /// back through chained Event effects: 0 for Triggered effects (clients),
    /// each Event effect's `effect_source`. Sorted, unique.
    fn effect_sources(&self, node: usize, port: &str) -> Vec<u32> {
        self.effect_sources_from(self.upstream(node, port).map(|(from, _)| *from))
    }

    /// `effect_sources` for a chain whose head is `head` itself.
    fn effect_sources_from(&self, head: Option<usize>) -> Vec<u32> {
        let mut out = Vec::new();
        let mut at = head;
        // A chain is acyclic (validated) and at most every node long.
        for _ in 0..=self.doc.nodes.len() {
            let Some(i) = at else { break };
            match self.doc.nodes[i].kind.as_str() {
                "effects_in" => {
                    out.push(0);
                    break;
                }
                "event_effect" => {
                    out.push(crate::effects::effect_source(&self.doc.nodes[i].id));
                    at = self.upstream(i, "in").map(|(from, _)| *from);
                }
                _ => break,
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// `P[..]` reference for a knob (Number param, or a Code node's Scalar
    /// input) of a GPU node.
    fn p(&self, node: usize, param: &str) -> String {
        if self.symbolic {
            return crate::convert::port_name(param);
        }
        let slot = self
            .slot_of
            .get(&(node, param.to_string()))
            .copied()
            .expect("param slot allocated");
        format!("P[{slot}u]")
    }

    /// The function that evaluates `from`'s `port`, for a field consumer.
    /// Built-ins have one output, `n{from}_f`; a Code node has one accessor
    /// per declared output.
    fn field_fn(&self, from: usize, port: &str) -> String {
        if self.doc.nodes[from].code().is_some() {
            format!("n{from}_o_{port}")
        } else {
            format!("n{from}_f")
        }
    }

    /// Baked value of a Select param (a compile-time constant).
    fn select(&self, node: usize, param: &str) -> u32 {
        let def = self.doc.nodes[node].param_def(param).expect("select param");
        (self.doc.nodes[node].param(param).round()).clamp(def.min, def.max) as u32
    }

    /// Whether anything is wired into `port` of `node`. Read off the
    /// document, so it holds in symbolic mode too (Convert to Code keeps
    /// the wires).
    fn wired(&self, node: usize, port: &str) -> bool {
        let id = &self.doc.nodes[node].id;
        self.doc.edges.iter().any(|e| e.to.node == *id && e.to.port == port)
    }

    fn upstream(&self, node: usize, port: &str) -> Option<&(usize, String)> {
        self.wires.get(&(node, port.to_string()))
    }

    /// In symbolic mode, a field input by its port name: its value here, or
    /// its `_at` form sampled at `ctx`.
    fn symbolic_input(&self, port: &str, ctx: &str) -> String {
        let name = crate::convert::port_name(port);
        if ctx == "c" { name } else { format!("{name}_at({ctx})") }
    }

    /// Expression for a Field<color> input port, sampling at `ctx`.
    fn color_input(&self, node: usize, port: &str, ctx: &str) -> String {
        if self.symbolic {
            return self.symbolic_input(port, ctx);
        }
        match self.upstream(node, port) {
            None => "vec4f(0.0)".into(),
            Some((from, from_port)) => {
                let f = self.field_fn(*from, from_port);
                match self.doc.nodes[*from].output_shape(from_port) {
                    Some(s) if s.is_color_field() => format!("{f}({ctx})"),
                    Some(s) if s.is_grey_field() => format!("gray({f}({ctx}))"),
                    _ => "vec4f(0.0)".into(),
                }
            }
        }
    }

    /// Expression for a Field<f32> input port, sampling at `ctx`.
    fn scalar_field_input(&self, node: usize, port: &str, ctx: &str) -> String {
        if self.symbolic {
            return self.symbolic_input(port, ctx);
        }
        match self.upstream(node, port) {
            None => "0.0".into(),
            Some((from, from_port)) => {
                if self.doc.nodes[*from].is_cpu() {
                    // Scalar → uniform-field adapter: the slab slot allocated
                    // for this wire.
                    let slot = self.slot_of.get(&(node, port.to_string())).copied();
                    match slot {
                        Some(s) => format!("P[{s}u]"),
                        None => "0.0".into(),
                    }
                } else {
                    format!("{}({ctx})", self.field_fn(*from, from_port))
                }
            }
        }
    }

    /// A Code node: its body inside a function that binds every port by
    /// name (see `code`). Scalar inputs read the slab; field inputs are
    /// sampled at `c` and also offered as `<name>_at(ctx)` for resampling;
    /// outputs are `var`s zeroed first and gathered into a record, read
    /// through one accessor per port (`n{i}_o_<port>`) and `n{i}_f` for the
    /// principal one. Returns where the body's lines landed.
    fn code_fn(&self, code: &mut String, i: usize) -> Result<CodeLines, String> {
        let node = &self.doc.nodes[i];
        let def = node.code().ok_or("Code node without code")?;
        // A Texture output is one cell's RGBA.
        let rgba = |s: Shape| s.is_color_field() || s == Shape::Texture;
        let ty = |s: Shape| if rgba(s) { "vec4f" } else { "f32" };
        let zero = |s: Shape| if rgba(s) { "vec4f(0.0)" } else { "0.0" };
        let texture = def.texture_output().map(|p| p.name.as_str());
        let fields: Vec<&str> = def
            .inputs
            .iter()
            .filter(|p| p.shape != Shape::Scalar)
            .map(|p| p.name.as_str())
            .collect();
        let effects: Vec<&str> = def
            .inputs
            .iter()
            .filter(|p| p.shape == Shape::Effects)
            .map(|p| p.name.as_str())
            .collect();

        writeln!(code, "\nstruct N{i}Out {{").unwrap();
        for p in &def.outputs {
            writeln!(code, "    {}: {},", p.name, ty(p.shape)).unwrap();
        }
        code.push_str("}\n");
        for p in def.inputs.iter().filter(|p| p.shape != Shape::Scalar) {
            let name = &p.name;
            match p.shape {
                // A Points input: the live dabs, `name_at(k)` and `name_count`.
                Shape::Points => writeln!(
                    code,
                    "fn n{i}_in_{name}(k: u32) -> Dab {{\n    var d: Dab;\n    if k < G.dab_count {{\n        d = DABS[k];\n    }}\n    return d;\n}}"
                )
                .unwrap(),
                // An Effects input: the live effects, `name_at(k)`, and
                // `name_on(k)` for the ones this wire carries.
                Shape::Effects => {
                    let sources = self.effect_sources(i, name);
                    let wanted = if sources.is_empty() {
                        "false".to_string()
                    } else {
                        sources.iter().map(|s| format!("E.source == {s}u")).collect::<Vec<_>>().join(" || ")
                    };
                    writeln!(
                        code,
                        "fn n{i}_in_{name}(k: u32) -> Effect {{\n    var e: Effect;\n    if k < G.effect_count {{\n        e = FX[k];\n    }}\n    return e;\n}}\n\
                         fn n{i}_on_{name}(k: u32) -> bool {{\n    if k >= G.effect_count {{\n        return false;\n    }}\n    let E = FX[k];\n    return {wanted};\n}}"
                    )
                    .unwrap();
                }
                // A Texture input: `name_at(uv)` samples the source wired in.
                Shape::Texture => {
                    let expr = match self.upstream(i, name) {
                        Some((from, _)) => self.texture_source_expr(*from),
                        None => "vec4f(0.0)".to_string(),
                    };
                    writeln!(code, "fn n{i}_in_{name}(uv: vec2f) -> vec4f {{\n    let _unused = uv.x;\n    return {expr};\n}}").unwrap();
                }
                _ => {
                    let expr = match p.shape {
                        s if s.is_color_field() => self.color_input(i, name, "c"),
                        _ => self.scalar_field_input(i, name, "c"),
                    };
                    writeln!(
                        code,
                        "fn n{i}_in_{name}(c: Ctx) -> {ty} {{\n    let _unused = c.rn;\n    return {expr};\n}}",
                        ty = ty(p.shape),
                    )
                    .unwrap();
                }
            }
        }
        // A body that renders a Texture reads that texture's last frame:
        // `<out>_at(uv)` bilinear, `<out>_cell(dx, dy)` a neighbour of the
        // cell being rendered (set by its grid pass), transparent outside.
        if texture.is_some() {
            let g = self.grids.iter().find(|g| g.node == i).ok_or("texture Code node without a grid")?;
            let (last, res) = (g.second(), g.res);
            writeln!(
                code,
                "var<private> n{i}_k: u32;\n\
                 fn n{i}_last(uv: vec2f) -> vec4f {{\n    return grid_at({last}u, {res}u, uv);\n}}\n\
                 fn n{i}_cell(dx: i32, dy: i32) -> vec4f {{\n\
                 \x20   let x = i32(n{i}_k % {res}u) + dx;\n\
                 \x20   let y = i32(n{i}_k / {res}u) + dy;\n\
                 \x20   if x < 0 || y < 0 || x >= {res} || y >= {res} {{\n\
                 \x20       return vec4f(0.0);\n\
                 \x20   }}\n\
                 \x20   return GRID[{last}u + u32(y) * {res}u + u32(x)];\n\
                 }}"
            )
            .unwrap();
        }
        writeln!(code, "fn n{i}_all(c: Ctx) -> N{i}Out {{").unwrap();
        writeln!(code, "    let _unused = c.rn;").unwrap();
        for p in &def.outputs {
            writeln!(code, "    var {}: {} = {};", p.name, ty(p.shape), zero(p.shape)).unwrap();
        }
        for p in &def.inputs {
            let name = &p.name;
            match p.shape {
                Shape::Scalar => writeln!(code, "    let {name} = {};", self.p(i, name)).unwrap(),
                Shape::Points => {
                    let count = if self.upstream(i, name).is_some() { "G.dab_count" } else { "0u" };
                    writeln!(code, "    let {name}_count: u32 = {count};").unwrap();
                }
                Shape::Effects => {
                    let count = if self.effect_sources(i, name).is_empty() { "0u" } else { "G.effect_count" };
                    writeln!(code, "    let {name}_count: u32 = {count};").unwrap();
                }
                Shape::Texture => writeln!(
                    code,
                    "    let {name} = n{i}_in_{name}(vec2f(0.5 + c.pos.x * 0.5, 0.5 - c.pos.y * 0.5));"
                )
                .unwrap(),
                _ => writeln!(code, "    let {name} = n{i}_in_{name}(c);").unwrap(),
            }
        }
        let record = format!(
            "N{i}Out({})",
            def.outputs.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
        );
        code.push_str("    {\n");
        let first = code.matches('\n').count() + 1;
        let count = def.body.split('\n').count();
        code.push_str(&code::rewrite_body(&def.body, i, &fields, &effects, texture, &record));
        code.push_str("\n    }\n");
        let record = def
            .outputs
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(code, "    return N{i}Out({record});\n}}").unwrap();
        for p in &def.outputs {
            writeln!(
                code,
                "fn n{i}_o_{name}(c: Ctx) -> {ty} {{\n    return n{i}_all(c).{name};\n}}",
                name = p.name,
                ty = ty(p.shape),
            )
            .unwrap();
        }
        let principal = def.principal().ok_or("Code node without outputs")?;
        writeln!(
            code,
            "fn n{i}_f(c: Ctx) -> {ty} {{\n    return n{i}_all(c).{name};\n}}",
            name = principal.name,
            ty = ty(principal.shape),
        )
        .unwrap();
        Ok(CodeLines {
            node: i,
            first,
            count,
        })
    }

    fn node_fn(&self, code: &mut String, i: usize) -> Result<(), String> {
        let kind = self.doc.nodes[i].kind.as_str();
        let body = self.body_of(i)?;
        if body.is_empty() {
            // A stream/texture source: no function of its own.
            return Ok(());
        }
        let ret = match self.doc.nodes[i].output_shape("out") {
            Some(s) if s.is_grey_field() => "f32",
            _ => "vec4f",
        };
        // Transform/texture_sample rename their ctx arg (they derive a
        // transformed copy).
        let arg = if matches!(kind, "transform" | "texture_sample" | "resample") {
            "c0"
        } else {
            "c"
        };
        writeln!(code, "\nfn n{i}_f({arg}: Ctx) -> {ret} {{").unwrap();
        // A node with no ctx-dependent body (e.g. solid) leaves `c` unused;
        // keep naga quiet about it.
        writeln!(code, "    let _unused = {arg}.rn;").unwrap();
        writeln!(code, "{body}").unwrap();
        code.push_str("}\n");
        Ok(())
    }

    /// The WGSL body of a built-in GPU node (the statements inside its
    /// `n<i>_f`), or an empty string for the stream/texture sources, which
    /// have no function of their own.
    fn body_of(&self, i: usize) -> Result<String, String> {
        let kind = self.doc.nodes[i].kind.as_str();
        let body = match kind {
            "solid" => format!(
                "    return vec4f(hsv2rgb({h}, {s}, max({b}, 0.0)), 1.0);",
                h = self.p(i, "hue"),
                s = self.p(i, "saturation"),
                b = self.p(i, "brightness"),
            ),
            "gradient" => {
                // r01 runs outer→inner, so "inner"/"outer" map through 1-r01.
                let t = match self.select(i, "along") {
                    0 => "1.0 - c.r01".to_string(),
                    _ => "fract(c.theta / TAU)".to_string(),
                };
                format!(
                    "    let t = {t};\n    return mix({inner}, {outer}, t);",
                    inner = self.p(i, "inner"),
                    outer = self.p(i, "outer"),
                )
            }
            "noise_field" => format!(
                "    let p = vec3f(c.pos * (2.0 * {scale}), {phase} * 0.3);\n\
                 \x20   let n = fbm3(p, 4u);\n\
                 \x20   let cut = {cut};\n\
                 \x20   let v = smoothstep(cut - 0.3, cut + 0.5, n);\n\
                 \x20   let hue = {h} + n * {hr};\n\
                 \x20   return vec4f(hsv2rgb(hue, {s}, v * {b}), v);",
                scale = self.p(i, "scale"),
                phase = self.p(i, "speed"),
                cut = self.p(i, "threshold"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                s = self.p(i, "saturation"),
                b = self.p(i, "brightness"),
            ),
            "perlin_noise" => format!(
                "    let p = vec3f(c.pos * {scale}, {phase});\n\
                 \x20   let v = perlin_fbm(p, {harmonics}, {roughness}, {spacing}, {style}u, u32(max({seed}, 0.0)) * 7919u);\n\
                 \x20   return clamp(0.5 + (v - 0.5) * {contrast}, 0.0, 1.0);",
                scale = self.p(i, "scale"),
                phase = self.p(i, "speed"),
                harmonics = self.p(i, "harmonics"),
                roughness = self.p(i, "roughness"),
                spacing = self.p(i, "spacing"),
                style = self.select(i, "style"),
                seed = self.p(i, "seed"),
                contrast = self.p(i, "contrast"),
            ),
            "random_field" => {
                // The physical LED, spoke or ring: Transform does not move it.
                let cell = match self.select(i, "grain") {
                    1 => "wang_hash(c.spoke + 0x6a09e667u)",
                    2 => "wang_hash(c.i + 0xbb67ae85u)",
                    _ => "wang_hash(c.spoke * 65599u + c.i)",
                };
                format!(
                    "    let roll = u32(max(floor({rate}), 0.0));\n\
                     \x20   let s = wang_hash((u32(max({seed}, 0.0)) * 2654435761u) ^ roll);\n\
                     \x20   return hash01({cell} ^ s);",
                    rate = self.p(i, "rate"),
                    seed = self.p(i, "seed"),
                )
            }
            "radial_waves" => format!(
                "    let harmonics = u32(clamp({waves}, 1.0, 8.0));\n\
                 \x20   var v = 0.0;\n\
                 \x20   var norm = 0.0;\n\
                 \x20   for (var h = 1u; h <= harmonics; h++) {{\n\
                 \x20       let fh = f32(h);\n\
                 \x20       let w = 1.0 / fh;\n\
                 \x20       v += w * sin((c.rn * 6.0 * fh * {scale}) * TAU - {phase} * (1.0 + 0.2 * fh));\n\
                 \x20       norm += w;\n\
                 \x20   }}\n\
                 \x20   v = pow(clamp(v / norm * 0.5 + 0.5, 0.0, 1.0), 1.0 + 3.0 * {sharp});\n\
                 \x20   let hue = {h} + (c.rn - 0.5) * {hr};\n\
                 \x20   return vec4f(hsv2rgb(hue, {s}, v * {b}), v);",
                waves = self.p(i, "waves"),
                scale = self.p(i, "scale"),
                phase = self.p(i, "speed"),
                sharp = self.p(i, "sharpness"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                s = self.p(i, "saturation"),
                b = self.p(i, "brightness"),
            ),
            "spiral" => format!(
                "    let arms = max(1.0, floor({arms} + 0.5));\n\
                 \x20   let v0 = sin(arms * c.theta + {twist} * c.rn * TAU - {phase});\n\
                 \x20   let v = pow(max(v0, 0.0), 1.0 + 8.0 * {sharp});\n\
                 \x20   let hue = {h} + c.rn * {hr_or_zero};\n\
                 \x20   return vec4f(hsv2rgb(hue, {s}, v * {b}), v);",
                arms = self.p(i, "arms"),
                twist = self.p(i, "twist"),
                phase = self.p(i, "speed"),
                sharp = self.p(i, "sharpness"),
                h = self.p(i, "hue"),
                hr_or_zero = self.p(i, "hue_range"),
                s = self.p(i, "saturation"),
                b = self.p(i, "brightness"),
            ),
            "transform" => {
                let mirror = if self.select(i, "mirror") == 1 {
                    "1.0"
                } else {
                    "0.0"
                };
                format!(
                    "    let c = ctx_transform(c0, ({rot} + {spin}) * TAU, {zoom}, {kal}, {mirror});\n\
                     \x20   return {input};",
                    rot = self.p(i, "rotate"),
                    spin = self.p(i, "spin"),
                    zoom = self.p(i, "zoom"),
                    kal = self.p(i, "kaleido"),
                    input = self.color_input(i, "in", "c"),
                )
            }
            // A Sub-patch's inlet or outlet with a field shape: `in`
            // passes through to `out`; unwired, a grey one is its Default
            // and a colour one black.
            "patch_in" | "patch_out" => {
                let grey = self.doc.nodes[i].boundary_shape().is_some_and(Shape::is_grey_field);
                let value = if !grey {
                    self.color_input(i, "in", "c")
                } else if self.wired(i, "in") {
                    self.scalar_field_input(i, "in", "c")
                } else {
                    self.p(i, "default")
                };
                format!("    return {value};")
            }
            "resample" => {
                // The input at one LED's own context: exact for LED data.
                let at = |spoke: &str, px: &str| self.color_input(i, "in", &format!("led_ctx({spoke}, {px})"));
                if self.select(i, "mode") == 0 {
                    format!(
                        "    let p = led_coord(c0);\n\
                         \x20   if p.y < -0.5 || p.y > f32(G.pixels) - 0.5 {{\n\
                         \x20       return vec4f(0.0);\n\
                         \x20   }}\n\
                         \x20   let k = led_cell(c0);\n\
                         \x20   return {near};",
                        near = at("k.x", "k.y"),
                    )
                } else {
                    format!(
                        "    let p = led_coord(c0);\n\
                         \x20   let last = f32(max(G.pixels, 1u) - 1u);\n\
                         \x20   if p.y < -0.5 || p.y > last + 0.5 {{\n\
                         \x20       return vec4f(0.0);\n\
                         \x20   }}\n\
                         \x20   let s0 = u32(p.x) % max(G.spokes, 1u);\n\
                         \x20   let s1 = (s0 + 1u) % max(G.spokes, 1u);\n\
                         \x20   let y = clamp(p.y, 0.0, last);\n\
                         \x20   let i0 = u32(y);\n\
                         \x20   let i1 = min(i0 + 1u, u32(last));\n\
                         \x20   let fy = y - f32(i0);\n\
                         \x20   let a = mix({a0}, {a1}, fy);\n\
                         \x20   let b = mix({b0}, {b1}, fy);\n\
                         \x20   return mix(a, b, fract(p.x));",
                        a0 = at("s0", "i0"),
                        a1 = at("s0", "i1"),
                        b0 = at("s1", "i0"),
                        b1 = at("s1", "i1"),
                    )
                }
            }
            "colorize" => format!(
                "    let v = {input};\n\
                 \x20   return vec4f(hsv2rgb({h} + v * {hr}, {s}, max(v, 0.0) * {b}), clamp(v, 0.0, 1.0));",
                input = self.scalar_field_input(i, "in", "c"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                s = self.p(i, "saturation"),
                b = self.p(i, "brightness"),
            ),
            "blend" => {
                let mode = self.select(i, "mode");
                let first = format!(
                    "    let base = {base};\n\
                     \x20   let over = {over};\n\
                     \x20   let op = clamp({op}, 0.0, 1.0);\n\
                     \x20   let over_a = clamp(over.a * op, 0.0, 1.0);\n",
                    base = self.color_input(i, "base", "c"),
                    over = self.color_input(i, "over", "c"),
                    op = self.p(i, "opacity"),
                );
                let composite = format!(
                    "vec4f(apply_blend(base.rgb, over, op, {mode}u), over_a + base.a * (1.0 - over_a))"
                );
                // Layers 2.. composite onto the result in order; an unwired
                // one is left out (a Multiply layer of nothing would
                // blacken everything under it).
                let layers: Vec<u32> = (2..=self.doc.nodes[i].layer_count())
                    .filter(|&k| self.wired(i, &registry::layer_name("over", k)))
                    .collect();
                if layers.is_empty() {
                    format!("{first}    return {composite};")
                } else {
                    let mut body = format!("{first}    var acc = {composite};\n");
                    for k in layers {
                        let name = |n: &str| registry::layer_name(n, k);
                        body.push_str(&format!(
                            "    let over{k} = {over};\n\
                             \x20   let op{k} = clamp({op}, 0.0, 1.0);\n\
                             \x20   let over{k}_a = clamp(over{k}.a * op{k}, 0.0, 1.0);\n\
                             \x20   acc = vec4f(apply_blend(acc.rgb, over{k}, op{k}, {mode}u), over{k}_a + acc.a * (1.0 - over{k}_a));\n",
                            over = self.color_input(i, &name("over"), "c"),
                            op = self.p(i, &name("opacity")),
                            mode = self.select(i, &name("mode")),
                        ));
                    }
                    body.push_str("    return acc;");
                    body
                }
            }
            // -- ported layer-stack generators (gate.wgsl bodies, audio
            // couplings replaced by wireable params) ------------------------
            "noise_color" => format!(
                "    let s = 2.0 * {scale};\n\
                 \x20   let p = vec3f(c.pos * s, {phase} * 0.25);\n\
                 \x20   let r = 0.5 + 0.5 * snoise3(p);\n\
                 \x20   let g = 0.5 + 0.5 * snoise3(p + vec3f(31.4, 47.2, 12.9));\n\
                 \x20   let b = 0.5 + 0.5 * snoise3(p + vec3f(-17.7, 8.3, 91.1));\n\
                 \x20   let base = hsv2rgb({h}, {sat}, 1.0);\n\
                 \x20   let col = mix(vec3f(r, g, b), vec3f(r, g, b) * base, 0.6);\n\
                 \x20   return vec4f(col * {bright}, 1.0);",
                scale = self.p(i, "scale"),
                phase = self.p(i, "speed"),
                h = self.p(i, "hue"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "plasma" => format!(
                "    let s = 3.0 * {scale};\n\
                 \x20   let t = {phase};\n\
                 \x20   var v = sin(c.pos.x * s + t);\n\
                 \x20   v += sin((c.pos.y * s + t) * 0.7);\n\
                 \x20   v += sin((c.pos.x + c.pos.y) * s * 0.6 + t * 1.3);\n\
                 \x20   v += sin(c.rn * s * 2.0 - t);\n\
                 \x20   v = v * 0.25 + 0.5;\n\
                 \x20   let hue = {h} + v * {hr};\n\
                 \x20   return vec4f(hsv2rgb(hue, {sat}, {bright} * v), 1.0);",
                scale = self.p(i, "scale"),
                phase = self.p(i, "speed"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "spoke_chase" => {
                let dir = if self.select(i, "direction") == 1 {
                    "-1.0"
                } else {
                    "1.0"
                };
                format!(
                    "    let h = hash01(led_cell(c).x * 7919u);\n\
                     \x20   let head = fract(h + {phase} * 0.2 * {dir});\n\
                     \x20   let d = fract(c.r01 - head);\n\
                     \x20   let v = exp(-d / {tail}) * step(0.0, d);\n\
                     \x20   let hue = {hh} + h * {hr};\n\
                     \x20   return vec4f(hsv2rgb(hue, {sat}, v * {bright}), v);",
                    phase = self.p(i, "speed"),
                    tail = self.p(i, "tail"),
                    hh = self.p(i, "hue"),
                    hr = self.p(i, "hue_range"),
                    sat = self.p(i, "saturation"),
                    bright = self.p(i, "brightness"),
                )
            }
            "touch_mask" => format!(
                "    return touch_mask(c, {radius}, {soft}, {fade}, {grow}, {trail}) * {intensity};",
                radius = self.p(i, "radius"),
                soft = self.p(i, "soft"),
                fade = self.p(i, "fade"),
                grow = self.p(i, "grow"),
                trail = self.p(i, "trail"),
                intensity = self.p(i, "intensity"),
            ),
            "touch_glow" => format!(
                "    let g = touch_glow(c, {radius}, {soft}, {fade}, {grow}, {trail});
                     return vec4f(g.rgb * {intensity}, g.a);",
                radius = self.p(i, "radius"),
                soft = self.p(i, "soft"),
                fade = self.p(i, "fade"),
                grow = self.p(i, "grow"),
                trail = self.p(i, "trail"),
                intensity = self.p(i, "intensity"),
            ),
            // The last twinkle's glints fade out as the next one's fade in
            // (gate.wgsl's Sparkle layer), so no LED pops on.
            "sparkle" => format!(
                "    let led = led_cell(c);\n\
                 \x20   let idx = led.x * G.pixels + led.y;\n\
                 \x20   let tw_rate = 4.0 + {twinkle} * 20.0;\n\
                 \x20   let clock = max({phase} * tw_rate, 0.0);\n\
                 \x20   let cell = u32(clock);\n\
                 \x20   let f = fract(clock);\n\
                 \x20   let rnd0 = hash01(idx * 2654435761u + cell * 40503u);\n\
                 \x20   let rnd1 = hash01(idx * 2654435761u + (cell + 1u) * 40503u);\n\
                 \x20   let lit0 = step(1.0 - {density} * 0.2, rnd0);\n\
                 \x20   let lit1 = step(1.0 - {density} * 0.2, rnd1);\n\
                 \x20   let v = max(lit0 * (1.0 - f) * (1.0 - f), lit1 * f * f);\n\
                 \x20   let hue = {h} + mix(rnd0, rnd1, f) * {hr};\n\
                 \x20   return vec4f(hsv2rgb(hue, {sat}, v * {bright}), v);",
                twinkle = self.p(i, "twinkle"),
                phase = self.p(i, "speed"),
                density = self.p(i, "density"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "beat_rings" => {
                let dir = if self.select(i, "direction") == 1 {
                    "c.r01"
                } else {
                    "1.0 - c.r01"
                };
                // Ends = fade blooms the ring in at the start of its run and
                // fades it out at the end, so a Front driven by a wrapping beat
                // phase is dark on both sides of the wrap
                // (plans/beat-phase-lock.md).
                let life = if self.select(i, "ends") == 1 {
                    "smoothstep(0.0, 0.06, front) * (1.0 - smoothstep(0.8, 1.0, front))"
                } else {
                    "1.0"
                };
                format!(
                    "    let front = clamp({front}, 0.0, 1.0);\n\
                     \x20   let d = abs(({dir}) - front);\n\
                     \x20   let w = {width};\n\
                     \x20   let v = exp(-(d * d) / (w * w)) * (1.0 - front * 0.5) * ({life});\n\
                     \x20   let hue = {h} + front * {hr};\n\
                     \x20   return vec4f(hsv2rgb(hue, {sat}, v * {bright}), v);",
                    front = self.p(i, "front"),
                    width = self.p(i, "width"),
                    h = self.p(i, "hue"),
                    hr = self.p(i, "hue_range"),
                    sat = self.p(i, "saturation"),
                    bright = self.p(i, "brightness"),
                )
            }
            // On the beat it swells over the first 8% and ebbs to 30%, as
            // gate.wgsl's Breathe layer does, rather than jumping to full.
            "breathe" => format!(
                "    let free = 0.5 + 0.5 * sin({phase});\n\
                 \x20   let bp = clamp({beat_phase}, 0.0, 1.0);\n\
                 \x20   let pulse = mix(0.3, 1.0 - bp * 0.7, smoothstep(0.0, 0.08, bp));\n\
                 \x20   let env = mix(free, pulse, clamp({beat}, 0.0, 1.0));\n\
                 \x20   let v = mix({floor_v}, 1.0, env) * {bright};\n\
                 \x20   return vec4f(vec3f(v), 1.0);",
                phase = self.p(i, "speed"),
                beat = self.p(i, "beat"),
                beat_phase = self.p(i, "beat_phase"),
                floor_v = self.p(i, "floor"),
                bright = self.p(i, "brightness"),
            ),
            "rainbow" => format!(
                "    let turns = max(0.0, floor({turns} + 0.5));\n\
                 \x20   let hue = {h} + (c.theta / TAU) * turns + c.rn * {hr} + {phase} * 0.03;\n\
                 \x20   return vec4f(hsv2rgb(hue, {sat}, max({bright}, 0.0)), 1.0);",
                turns = self.p(i, "turns"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                phase = self.p(i, "speed"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "wedges" => format!(
                "    let n = max(2.0, floor({slices} + 0.5));\n\
                 \x20   let w = fract((c.theta / TAU + {phase} * 0.03) * n + c.rn * {twist});\n\
                 \x20   let d = abs(w - 0.5) * 2.0;\n\
                 \x20   var v = smoothstep(0.5 - {soft}, 0.5 + {soft}, d);\n\
                 \x20   v = max(v, clamp({flash}, 0.0, 1.0));\n\
                 \x20   let hue = {h} + step(0.5, w) * {hr};\n\
                 \x20   return vec4f(hsv2rgb(hue, {sat}, v * {bright}), v);",
                slices = self.p(i, "slices"),
                phase = self.p(i, "speed"),
                twist = self.p(i, "twist"),
                soft = self.p(i, "softness"),
                flash = self.p(i, "flash"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "interference" => format!(
                "    let orbit = 0.45 + {orbit} * 0.3;\n\
                 \x20   let p1 = orbit * vec2f(cos({phase} * 0.31), sin({phase} * 0.31));\n\
                 \x20   let p2 = -orbit * vec2f(cos({phase} * 0.23), sin({phase} * 0.23));\n\
                 \x20   let freq = (4.0 + {frequency} * 20.0) * {scale};\n\
                 \x20   var v = sin(distance(c.pos, p1) * freq * TAU - {phase})\n\
                 \x20       + sin(distance(c.pos, p2) * freq * TAU + {phase} * 0.8);\n\
                 \x20   v = v * 0.25 + 0.5;\n\
                 \x20   v = pow(v, 1.0 + {sharp} * 4.0);\n\
                 \x20   let hue = {h} + v * {hr};\n\
                 \x20   return vec4f(hsv2rgb(hue, {sat}, v * {bright} * 0.6), v);",
                orbit = self.p(i, "orbit"),
                phase = self.p(i, "speed"),
                frequency = self.p(i, "frequency"),
                scale = self.p(i, "scale"),
                sharp = self.p(i, "sharpness"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "fire" => format!(
                "    let stretch = 2.0 + {stretch} * 4.0;\n\
                 \x20   let p = vec3f(cos(c.theta) * 3.0 * {scale}, sin(c.theta) * 3.0 * {scale}, 0.0)\n\
                 \x20       + vec3f(0.0, 0.0, c.r01 * stretch - {phase});\n\
                 \x20   let n = fbm3(p, 4u) * 0.5 + 0.5;\n\
                 \x20   let reach = 0.4 + {reach} * 0.6;\n\
                 \x20   var heat = (1.0 - c.r01 / max(reach, 0.05)) * 1.3 - n * 0.9;\n\
                 \x20   heat = clamp(heat, 0.0, 1.0);\n\
                 \x20   let hue = {h} + heat * 0.12;\n\
                 \x20   let sat2 = clamp(1.3 - heat * 0.7, 0.0, 1.0) * {sat};\n\
                 \x20   let v = pow(heat, 1.4) * {bright};\n\
                 \x20   return vec4f(hsv2rgb(hue, sat2, v), heat);",
                stretch = self.p(i, "stretch"),
                scale = self.p(i, "scale"),
                phase = self.p(i, "speed"),
                reach = self.p(i, "reach"),
                h = self.p(i, "hue"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "cosmic_drift" => format!(
                "    // A handful of wide, coherent travellers reads as depth on 64 spokes;\n\
                 \x20   // independent per-pixel stars only read as glitter at this sampling density.\n\
                 \x20   let dir = vec2f(cos(c.theta), sin(c.theta));\n\
                 \x20   let z = c.r01 * (2.2 + {depth} * 2.8) - {phase} * 0.045;\n\
                 \x20   let bend = snoise3(vec3f(dir * 1.15, z * 0.32));\n\
                 \x20   let q = vec3f(dir * (1.25 + bend * 0.16), z);\n\
                 \x20   let cloud = 0.5 + 0.5 * fbm3(q * (0.72 + {depth} * 0.46) + vec3f(0.0, 0.0, {phase} * 0.012), 3u);\n\
                 \x20   let filament_n = snoise3(q * 1.55 + vec3f(8.7, -3.1, {phase} * 0.018));\n\
                 \x20   let filament = pow(clamp(1.0 - abs(filament_n) * 1.7, 0.0, 1.0), 3.0);\n\
                 \x20   var travellers = 0.0;\n\
                 \x20   var traveller_hue = 0.0;\n\
                 \x20   for (var k = 0u; k < 6u; k++) {{\n\
                 \x20       let seed = hash01(k * 1619u + 47u);\n\
                 \x20       let cycle = fract(seed + {phase} * (0.016 + hash01(k * 3571u) * 0.012));\n\
                 \x20       let head = 1.08 - cycle * 1.30;\n\
                 \x20       let behind = c.r01 - head;\n\
                 \x20       let lane = seed * TAU + bend * 0.12 + sin(z * 0.42 + seed * TAU) * 0.035;\n\
                 \x20       let da = ang_dist(c.theta, lane);\n\
                 \x20       let aw = 0.085 + cycle * 0.075;\n\
                 \x20       let across = exp(-(da * da) / (aw * aw));\n\
                 \x20       let tail = exp(-max(behind, 0.0) / (0.055 + {trail} * 0.20));\n\
                 \x20       let body = step(0.0, behind) * step(behind, 0.42) * tail;\n\
                 \x20       let head_glow = exp(-(behind * behind) / 0.0018);\n\
                 \x20       let star = across * max(body * 0.46, head_glow);\n\
                 \x20       if star > travellers {{ traveller_hue = hash01(k * 811u); }}\n\
                 \x20       travellers = max(travellers, star);\n\
                 \x20   }}\n\
                 \x20   let base_hue = {h} + cloud * {hr} * 0.72;\n\
                 \x20   let base_v = (0.060 + cloud * cloud * 0.27 + filament * 0.23) * {bright};\n\
                 \x20   let base = hsv2rgb(base_hue, {sat}, base_v);\n\
                 \x20   let star = hsv2rgb({h} + {hr} * (0.35 + traveller_hue * 0.65), {sat} * 0.28, travellers * {bright} * (1.20 + {pulse} * 0.38));\n\
                 \x20   return vec4f(base + star, 1.0);",
                depth = self.p(i, "depth"),
                phase = self.p(i, "speed"),
                trail = self.p(i, "trail"),
                pulse = self.p(i, "pulse"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "earth_current" => format!(
                "    // Three broad canopy layers drift at different rates. Their low spatial\n\
                 \x20   // frequencies survive the Gate's 64 angular samples as leafy masses.\n\
                 \x20   let t = {phase} * 0.075;\n\
                 \x20   let base_p = c.pos * (0.78 + {scale} * 0.58);\n\
                 \x20   let gust = vec2f(t * 0.24 + sin(t * 0.61) * 0.10, sin(t * 0.47) * 0.13);\n\
                 \x20   let bend_a = snoise3(vec3f(base_p * 0.58, t * 0.38));\n\
                 \x20   let bend_b = snoise3(vec3f(base_p.yx * 0.54 + vec2f(12.7, -4.8), t * 0.31));\n\
                 \x20   let bend = vec2f(bend_a, bend_b) * (0.10 + {warp} * 0.34);\n\
                 \x20   let q1 = base_p + bend + gust;\n\
                 \x20   let q2 = base_p * 1.31 - bend * 0.72 + gust * 0.63 + vec2f(7.4, -3.2);\n\
                 \x20   let q3 = base_p * 1.82 + bend * 0.46 + gust * 0.38 + vec2f(-5.1, 9.6);\n\
                 \x20   let broad = 0.5 + 0.5 * fbm3(vec3f(q1 * 0.62, t * 0.16), 3u);\n\
                 \x20   let n1 = 0.5 + 0.5 * snoise3(vec3f(q1 * 1.34, t * 0.29));\n\
                 \x20   let n2 = 0.5 + 0.5 * snoise3(vec3f(q2 * 1.58, t * 0.23));\n\
                 \x20   let n3 = 0.5 + 0.5 * snoise3(vec3f(q3 * 1.76, t * 0.19));\n\
                 \x20   let cover = clamp({width}, 0.0, 1.0);\n\
                 \x20   let leaf1 = smoothstep(0.62 - cover * 0.10, 0.78 - cover * 0.05, n1 + broad * 0.11);\n\
                 \x20   let leaf2 = smoothstep(0.66 - cover * 0.09, 0.81 - cover * 0.04, n2 + broad * 0.08);\n\
                 \x20   let leaf3 = smoothstep(0.72 - cover * 0.07, 0.86 - cover * 0.03, n3 + broad * 0.05);\n\
                 \x20   let cluster = smoothstep(0.42, 0.66, broad);\n\
                 \x20   let deep = hsv2rgb({root_hue}, {sat} * 0.92, cluster * (0.030 + broad * 0.080) * {bright});\n\
                 \x20   let forest = hsv2rgb({leaf_hue} + 0.055, {sat} * 0.94, leaf1 * (0.10 + broad * 0.24) * {bright});\n\
                 \x20   let fern = hsv2rgb({leaf_hue} - 0.030, {sat} * 0.86, leaf2 * (0.10 + n2 * 0.32) * {bright});\n\
                 \x20   let sun = hsv2rgb({leaf_hue} - 0.105, {sat} * 0.66, leaf3 * (0.12 + n3 * 0.38 + {pulse} * 0.10) * {bright});\n\
                 \x20   let canopy = max(cluster * 0.42, max(leaf1, max(leaf2, leaf3)));\n\
                 \x20   return vec4f((deep + forest + fern + sun) * smoothstep(0.03, 0.34, canopy), 1.0);",
                phase = self.p(i, "speed"),
                scale = self.p(i, "scale"),
                warp = self.p(i, "warp"),
                width = self.p(i, "width"),
                pulse = self.p(i, "pulse"),
                root_hue = self.p(i, "root_hue"),
                leaf_hue = self.p(i, "leaf_hue"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "meteors" => {
                let dir = if self.select(i, "direction") == 1 {
                    "1.0 - c.r01"
                } else {
                    "c.r01"
                };
                // The last launch's tail keeps fading under the next one
                // (gate.wgsl's Meteors layer), so a launch never wipes it.
                format!(
                    "    let rate = 0.15 + {tail} * 1.2;\n\
                     \x20   let spoke = led_cell(c).x;\n\
                     \x20   let h0 = hash01(spoke * 4099u);\n\
                     \x20   let t = max({phase} * rate + h0 * 7.0, 0.0);\n\
                     \x20   let epoch = u32(t);\n\
                     \x20   let t_ep = fract(t);\n\
                     \x20   let dir_r = {dir};\n\
                     \x20   let tail_len = 0.08 + {tail} * 0.15;\n\
                     \x20   var rgb = vec3f(0.0);\n\
                     \x20   var a = 0.0;\n\
                     \x20   for (var k = 0u; k < 2u; k++) {{\n\
                     \x20       if k > epoch {{ break; }}\n\
                     \x20       let e = epoch - k;\n\
                     \x20       let alive = step(1.0 - (0.1 + {density} * 0.5), hash01(spoke * 31337u + e * 269u));\n\
                     \x20       let head = (t_ep + f32(k)) * 1.3;\n\
                     \x20       let d = head - dir_r;\n\
                     \x20       let v = alive * exp(-d / tail_len) * step(0.0, d) * step(dir_r, head);\n\
                     \x20       let hue = {hh} + hash01(spoke * 911u + e) * {hr};\n\
                     \x20       rgb += hsv2rgb(hue, {sat}, v * {bright});\n\
                     \x20       a += v;\n\
                     \x20   }}\n\
                     \x20   return vec4f(rgb, clamp(a, 0.0, 1.0));",
                    tail = self.p(i, "tail"),
                    phase = self.p(i, "speed"),
                    density = self.p(i, "density"),
                    dir = dir,
                    hh = self.p(i, "hue"),
                    hr = self.p(i, "hue_range"),
                    sat = self.p(i, "saturation"),
                    bright = self.p(i, "brightness"),
                )
            }
            "warp" => format!(
                "    let cells = 6.0 + {density} * 20.0;\n\
                 \x20   let spoke = led_cell(c).x;\n\
                 \x20   let u = c.r01 * cells + hash01(spoke * 7919u) * 13.0;\n\
                 \x20   let flow = u + {phase};\n\
                 \x20   let cell = u32(flow);\n\
                 \x20   let f = fract(flow);\n\
                 \x20   let threshold = 1.0 - (0.15 + {density} * 0.2);\n\
                 \x20   let star0 = step(threshold, hash01(cell * 6151u + spoke * 389u));\n\
                 \x20   let star1 = step(threshold, hash01((cell + 1u) * 6151u + spoke * 389u));\n\
                 \x20   let streak = max(star0 * (1.0 - f) * (1.0 - f), star1 * f * f);\n\
                 \x20   let persp = 0.35 + (1.0 - c.r01) * 0.65;\n\
                 \x20   let v = streak * persp;\n\
                 \x20   let hue = {h} + hash01(cell * 127u) * {hr};\n\
                 \x20   return vec4f(hsv2rgb(hue, {sat} * 0.6, v * {bright}), v);",
                density = self.p(i, "density"),
                phase = self.p(i, "speed"),
                h = self.p(i, "hue"),
                hr = self.p(i, "hue_range"),
                sat = self.p(i, "saturation"),
                bright = self.p(i, "brightness"),
            ),
            "waveform" => {
                let src = self.select(i, "source");
                format!(
                    "    let t = fract(c.theta / TAU + {phase} * 0.03);\n\
                     \x20   let w = wave_at({src}u, t);\n\
                     \x20   let depth = 0.08 + {depth} * 0.3;\n\
                     \x20   let ring_r = mix(0.35, 0.95, {ring}) + w * depth;\n\
                     \x20   let d = abs(c.rn - ring_r);\n\
                     \x20   let width = 0.012 + {thick} * 0.06;\n\
                     \x20   let v = exp(-(d * d) / (width * width));\n\
                     \x20   let hue = {h} + w * {hr};\n\
                     \x20   return vec4f(hsv2rgb(hue, {sat}, v * {bright}), v);",
                    phase = self.p(i, "drift"),
                    src = src,
                    depth = self.p(i, "depth"),
                    ring = self.p(i, "ring"),
                    thick = self.p(i, "thickness"),
                    h = self.p(i, "hue"),
                    hr = self.p(i, "hue_range"),
                    sat = self.p(i, "saturation"),
                    bright = self.p(i, "brightness"),
                )
            }
            // The last four ported layers: long bodies with `$param`
            // placeholders (see `layer_ports`).
            k if crate::layer_ports::body(k).is_some() => {
                let mut body = crate::layer_ports::body(k).unwrap_or_default().to_string();
                let def = registry::lookup(k).ok_or_else(|| format!("unknown kind {k}"))?;
                let mut names: Vec<&str> = def.params.iter().map(|p| p.name).collect();
                // Longest first, so `$hue` never eats the start of `$hue_range`.
                names.sort_by_key(|n| std::cmp::Reverse(n.len()));
                for name in names {
                    body = body.replace(&format!("${name}"), &self.p(i, name));
                }
                body
            }
            "spectrum" => {
                let src = self.select(i, "source");
                let pos = if self.select(i, "from") == 1 {
                    "1.0 - c.r01"
                } else {
                    "c.r01"
                };
                format!(
                    "    let t = fract(c.theta / TAU + {phase} * 0.02);\n\
                     \x20   let e = spec_at({src}u, u32(t * f32(SPEC_N)));\n\
                     \x20   let extent = clamp(e * (0.35 + {len} * 0.9), 0.0, 1.0);\n\
                     \x20   let pos = {pos};\n\
                     \x20   let v = smoothstep(extent, extent - 0.2, pos) * (0.35 + e * 0.65);\n\
                     \x20   let hue = {h} + t * {hr};\n\
                     \x20   return vec4f(hsv2rgb(hue, {sat}, v * {bright}), v);",
                    phase = self.p(i, "drift"),
                    src = src,
                    len = self.p(i, "length"),
                    pos = pos,
                    h = self.p(i, "hue"),
                    hr = self.p(i, "hue_range"),
                    sat = self.p(i, "saturation"),
                    bright = self.p(i, "brightness"),
                )
            }
            // No function of its own: it marks the live-draw dab stream as a
            // Points source for Render points (which reads DABS directly).
            "touch_dabs" => return Ok(String::new()),
            // Marker for the live triggered-effect stream. Render effects reads
            // the bounded FX buffer directly.
            "effects_in" => return Ok(String::new()),
            // Likewise: marks the live video frame as a Texture source.
            "video_in" => return Ok(String::new()),
            // Still images use that same browser-decoded RGBA texture, but a
            // separate source node makes the patch's media contract explicit.
            "image_in" => return Ok(String::new()),
            // A Clip is a Still image whose sheet holds frames; sampled by
            // Texture sample through `clip_at`.
            "clip" => return Ok(String::new()),
            // A cell the host refreshes with the Bad Apple frame.
            "bad_apple" => return Ok(String::new()),
            // Rendered in grid passes (`grid_fns`); read through `grid_at`.
            "render_texture" | "texture_blur" | "texture_trails" => return Ok(String::new()),
            "coordinate" => {
                let which = match self.select(i, "which") {
                    // rn runs inner_over_outer..1; after a Transform it is the
                    // transformed radius, which is what a field should see.
                    0 => "clamp((c.rn - G.inner_over_outer) / max(1.0 - G.inner_over_outer, 0.001), 0.0, 1.0)",
                    1 => "fract(c.theta / TAU + 1.0)",
                    2 => "c.pos.x * 0.5 + 0.5",
                    3 => "c.pos.y * 0.5 + 0.5",
                    // The spoke the angle falls in, counted as the entry points
                    // count `c.spoke`: the same at every LED, and it follows a
                    // Transform.
                    4 => "floor(fract(c.theta / TAU + 1.0) * f32(G.spokes)) / f32(max(G.spokes, 1u))",
                    _ => "c.r01",
                };
                let wrap = if self.select(i, "wrap") == 1 { "fract(t)" } else { "t" };
                format!(
                    "    let t = ({which}) * {scale} + {offset};\n\
                     \x20   return {wrap};",
                    scale = self.p(i, "scale"),
                    offset = self.p(i, "offset"),
                )
            }
            "feedback" => format!(
                "    let fb = feedback_at(c) * clamp({decay}, 0.0, 1.0);\n\
                 \x20   return vec4f(fb, clamp(max(fb.r, max(fb.g, fb.b)), 0.0, 1.0));",
                decay = self.p(i, "decay"),
            ),
            "field_math" => {
                let op = match self.select(i, "op") {
                    0 => "a + b",
                    1 => "a - b",
                    2 => "a * b",
                    3 => "min(a, b)",
                    4 => "max(a, b)",
                    5 => "abs(a - b)",
                    6 => "select(0.0, 1.0, a > b)",
                    7 => "smoothstep(b - 0.1, b + 0.1, a)",
                    8 => "1.0 - a",
                    _ => "pow(max(a, 0.0), b)",
                };
                format!(
                    "    let a = {a};\n\
                     \x20   let b = {b};\n\
                     \x20   return ({op}) * {gain} + {offset};",
                    a = self.scalar_field_input(i, "a", "c"),
                    b = self.scalar_field_input(i, "b", "c"),
                    gain = self.p(i, "gain"),
                    offset = self.p(i, "offset"),
                )
            }
            "luminance" => {
                let measure = match self.select(i, "measure") {
                    0 => "dot(s.rgb, vec3f(0.2126, 0.7152, 0.0722))",
                    1 => "max(s.r, max(s.g, s.b))",
                    _ => "s.a",
                };
                format!(
                    "    let s = {input};\n\
                     \x20   return {measure};",
                    input = self.color_input(i, "in", "c"),
                )
            }
            "color_adjust" => {
                let invert = if self.select(i, "invert") == 1 { "1.0 - rgb" } else { "rgb" };
                format!(
                    "    let s = {input};\n\
                     \x20   let hsv = rgb2hsv(max(s.rgb, vec3f(0.0)));\n\
                     \x20   var rgb = hsv2rgb(hsv.x + {hue}, clamp(hsv.y * {sat}, 0.0, 1.0), hsv.z * max({bright}, 0.0));\n\
                     \x20   rgb = (rgb - vec3f(0.5)) * max({contrast}, 0.0) + vec3f(0.5);\n\
                     \x20   rgb = clamp(rgb, vec3f(0.0), vec3f(4.0));\n\
                     \x20   return vec4f({invert}, s.a);",
                    input = self.color_input(i, "in", "c"),
                    hue = self.p(i, "hue"),
                    sat = self.p(i, "saturation"),
                    bright = self.p(i, "brightness"),
                    contrast = self.p(i, "contrast"),
                )
            }
            "palette" => format!(
                "    let v = {input};\n\
                 \x20   let col = cosine_palette(v * {cycles} + {offset}, {which}u) * max({bright}, 0.0);\n\
                 \x20   return vec4f(col, clamp(v, 0.0, 1.0));",
                input = self.scalar_field_input(i, "in", "c"),
                cycles = self.p(i, "cycles"),
                offset = self.p(i, "offset"),
                which = self.select(i, "palette"),
                bright = self.p(i, "brightness"),
            ),
            "texture_sample" => {
                if !self.symbolic && self.upstream(i, "tex").is_none() {
                    "    return vec4f(0.0);".to_string()
                } else {
                    format!(
                        "    let c = ctx_transform(c0, {rot} * TAU, {zoom}, {kal}, 0.0);
                             let uv = vec2f(0.5 + c.pos.x * 0.5, 0.5 - c.pos.y * 0.5);
                             let s = {sample};
                             if s.a == 0.0 {{
                                 return s;
                             }}
                             let lum = dot(s.rgb, vec3f(0.2126, 0.7152, 0.0722));
                             let col = mix(vec3f(lum), s.rgb, clamp({sat}, 0.0, 2.0)) * {bright};
                             return vec4f(col, s.a);",
                        rot = self.p(i, "rotate"),
                        zoom = self.p(i, "zoom"),
                        kal = self.p(i, "kaleido"),
                        sat = self.p(i, "saturation"),
                        bright = self.p(i, "brightness"),
                        sample = self.texture_sample_expr(i),
                    )
                }
            }
            "render_points" => {
                if self.symbolic {
                    // The Points port idiom of a Code node (see `code_fn`).
                    let pen = self.select(i, "pen");
                    let override_kind = if pen == 0 { String::new() } else { format!("        D.kind = {}u;\n", pen - 1) };
                    format!(
                        "    var acc = vec3f(0.0);\n\
                         \x20   for (var d = 0u; d < points_count; d++) {{\n\
                         \x20       var D = points_at(d);\n\
                         {override_kind}\
                         \x20       D.size = D.size * size;\n\
                         \x20       D.intensity = D.intensity * intensity;\n\
                         \x20       acc += dab_color(D, c, d);\n\
                         \x20   }}\n\
                         \x20   return vec4f(acc, clamp(max(acc.r, max(acc.g, acc.b)), 0.0, 1.0));"
                    )
                } else if self.upstream(i, "points").is_none() {
                    "    return vec4f(0.0);".to_string()
                } else {
                    // Pen 0 = "as drawn" (keep each dab's own kind); size and
                    // intensity act as multipliers either way.
                    let pen = self.select(i, "pen");
                    let override_kind = if pen == 0 {
                        String::new()
                    } else {
                        format!("        D.kind = {}u;\n", pen - 1)
                    };
                    format!(
                        "    var acc = vec3f(0.0);\n\
                         \x20   for (var d = 0u; d < G.dab_count; d++) {{\n\
                         \x20       var D = DABS[d];\n\
                         {override_kind}\
                         \x20       D.size = D.size * {size};\n\
                         \x20       D.intensity = D.intensity * {intensity};\n\
                         \x20       acc += dab_color(D, c, d);\n\
                         \x20   }}\n\
                         \x20   return vec4f(acc, clamp(max(acc.r, max(acc.g, acc.b)), 0.0, 1.0));",
                        size = self.p(i, "size"),
                        intensity = self.p(i, "intensity"),
                    )
                }
            }
            "render_effects" => {
                let sources = self.effect_sources(i, "effects");
                if self.symbolic {
                    // The Effects port idiom of a Code node (see `code_fn`).
                    "    var acc = vec3f(0.0);\n\
                     \x20   for (var e = 0u; e < effects_count; e++) {\n\
                     \x20       if !effects_on(e) {\n\
                     \x20           continue;\n\
                     \x20       }\n\
                     \x20       var E = effects_at(e);\n\
                     \x20       E.size = E.size * size;\n\
                     \x20       E.intensity = E.intensity * intensity;\n\
                     \x20       acc += effect_color(E, c);\n\
                     \x20   }\n\
                     \x20   return vec4f(acc, clamp(max(acc.r, max(acc.g, acc.b)), 0.0, 1.0));"
                        .to_string()
                } else if sources.is_empty() {
                    "    return vec4f(0.0);".to_string()
                } else {
                    let wanted = sources
                        .iter()
                        .map(|s| format!("E.source == {s}u"))
                        .collect::<Vec<_>>()
                        .join(" || ");
                    format!(
                        "    var acc = vec3f(0.0);\n\
                         \x20   for (var e = 0u; e < G.effect_count; e++) {{\n\
                         \x20       var E = FX[e];\n\
                         \x20       if !({wanted}) {{\n\
                         \x20           continue;\n\
                         \x20       }}\n\
                         \x20       E.size = E.size * {size};\n\
                         \x20       E.intensity = E.intensity * {intensity};\n\
                         \x20       acc += effect_color(E, c);\n\
                         \x20   }}\n\
                         \x20   return vec4f(acc, clamp(max(acc.r, max(acc.g, acc.b)), 0.0, 1.0));",
                        size = self.p(i, "size"),
                        intensity = self.p(i, "intensity"),
                    )
                }
            }
            other => return Err(format!("no GPU codegen for node kind \"{other}\"")),
        };
        Ok(body)
    }

    fn main_fn(&self, code: &mut String, output: usize) -> Result<(), String> {
        let root = self.color_input(output, "in", "ctx");
        let master = self.p(output, "master");
        write!(
            code,
            "\n@compute @workgroup_size(256)\n\
             fn main(@builtin(global_invocation_id) gid: vec3u) {{\n\
             \x20   let idx = gid.x;\n\
             \x20   let total = G.spokes * G.pixels;\n\
             \x20   if idx >= total {{\n\
             \x20       return;\n\
             \x20   }}\n\
             \x20   let spoke = idx / G.pixels;\n\
             \x20   let i = idx % G.pixels;\n\
             \x20   let ctx = led_ctx(spoke, i);\n\
             \x20   let root = {root};\n\
             \x20   finish(ctx, idx, root.rgb * {master});\n\
             }}\n",
        )
        .unwrap();
        Ok(())
    }
}

impl Gen<'_> {
    /// The grid passes, appended to `code` in graph order: one or two entry
    /// points per rendered texture, one invocation per cell. In the preview
    /// module they set PREVIEW, as its `main` does.
    fn grid_fns(&self, code: &mut String, preview: bool) -> Vec<GridPass> {
        let mut passes = Vec::new();
        for g in self.grids {
            let i = g.node;
            let (base, res, cells) = (g.base, g.res, g.cells());
            let src = match self.upstream(i, "tex") {
                Some((from, _)) => self.texture_source_expr(*from),
                None => "vec4f(0.0)".to_string(),
            };
            let bodies: Vec<String> = match self.doc.nodes[i].kind.as_str() {
                "render_texture" => vec![format!(
                    "    let c = plane_ctx(uv_pos(grid_uv(k, {res}u)));\n\
                     \x20   grid_put({base}u + k, {input});",
                    input = self.color_input(i, "in", "c"),
                )],
                // Separable Gaussian, 33 taps a pass: the source along x into
                // the scratch region, then that along y into its own.
                "texture_blur" => {
                    let blur = |dir: &str, sample: &str, to: u32| {
                        format!(
                            "    let uv0 = grid_uv(k, {res}u);\n\
                             \x20   let r = max({radius}, 0.0) * 0.5;\n\
                             \x20   var acc = vec4f(0.0);\n\
                             \x20   var wsum = 0.0;\n\
                             \x20   for (var t = -16; t <= 16; t++) {{\n\
                             \x20       let s = f32(t) / 16.0;\n\
                             \x20       let w = exp(-4.5 * s * s);\n\
                             \x20       let uv = uv0 + {dir} * (s * r);\n\
                             \x20       acc += w * {sample};\n\
                             \x20       wsum += w;\n\
                             \x20   }}\n\
                             \x20   grid_put({to}u + k, acc / wsum);",
                            radius = self.p(i, "radius"),
                        )
                    };
                    vec![
                        blur("vec2f(1.0, 0.0)", &src, g.second()),
                        blur("vec2f(0.0, 1.0)", &format!("grid_at({}u, {res}u, uv)", g.second()), base),
                    ]
                }
                // Last frame (the second region), moved and faded, under the
                // new picture; then this frame becomes the last.
                "texture_trails" => vec![
                    format!(
                        "    let uv = grid_uv(k, {res}u);\n\
                         \x20   let p = uv_pos(uv);\n\
                         \x20   let dt = G.dt;\n\
                         \x20   let keep = exp2(-dt / max({fade}, 0.001));\n\
                         \x20   let a = -{spin} * TAU * dt;\n\
                         \x20   let q = (p - vec2f({dx}, {dy}) * dt) / pow(max({zoom}, 0.01), dt);\n\
                         \x20   let back = vec2f(q.x * cos(a) - q.y * sin(a), q.x * sin(a) + q.y * cos(a));\n\
                         \x20   let old = grid_at({last}u, {res}u, vec2f(0.5 + back.x * 0.5, 0.5 - back.y * 0.5)) * keep;\n\
                         \x20   let fresh = {src};\n\
                         \x20   var v = max(old, fresh);\n\
                         \x20   switch {mode}u {{\n\
                         \x20       case 1u: {{ v = min(old + fresh, vec4f(16.0)); }}\n\
                         \x20       case 2u: {{ v = vec4f(mix(old.rgb, fresh.rgb, fresh.a), fresh.a + old.a * (1.0 - fresh.a)); }}\n\
                         \x20       default: {{}}\n\
                         \x20   }}\n\
                         \x20   grid_put({base}u + k, v);",
                        fade = self.p(i, "fade"),
                        spin = self.p(i, "spin"),
                        dx = self.p(i, "drift_x"),
                        dy = self.p(i, "drift_y"),
                        zoom = self.p(i, "zoom"),
                        last = g.second(),
                        mode = self.select(i, "mode"),
                    ),
                    format!("    GRID[{last}u + k] = GRID[{base}u + k];", last = g.second()),
                ],
                // A Code node's body, once per cell; then this frame becomes
                // the last, which the body reads as `<out>_at` / `<out>_cell`.
                "code" => {
                    let def = self.doc.nodes[i].code().expect("a Code node has code");
                    let out = &def.texture_output().expect("grid_regions: a texture output").name;
                    vec![
                        format!(
                            "    n{i}_k = k;\n\
                             \x20   let c = plane_ctx(uv_pos(grid_uv(k, {res}u)));\n\
                             \x20   grid_put({base}u + k, n{i}_all(c).{out});"
                        ),
                        format!("    GRID[{last}u + k] = GRID[{base}u + k];", last = g.second()),
                    ]
                }
                _ => unreachable!("grid_regions names the grid kinds"),
            };
            for (n, body) in bodies.iter().enumerate() {
                let entry = format!("grid_{i}_{n}");
                let flag = if preview { "    PREVIEW = true;\n" } else { "" };
                write!(
                    code,
                    "\n@compute @workgroup_size(256)\n\
                     fn {entry}(@builtin(global_invocation_id) gid: vec3u) {{\n\
                     \x20   let k = gid.x;\n\
                     \x20   if k >= {cells}u {{\n\
                     \x20       return;\n\
                     \x20   }}\n\
                     {flag}{body}\n\
                     }}\n",
                )
                .unwrap();
                passes.push(GridPass { entry, cells });
            }
        }
        passes
    }
}

impl Gen<'_> {
    /// The mini-preview entry point: one thumbnail per previewable node (see
    /// [`preview_style`]). Invocation space is `spokes * pixels * slots`; each
    /// slot renders its node's output alone — no master and nothing it does
    /// not carry itself, so the cell shows exactly what that node hands
    /// downstream. The Output's cell is the exception: `finish()`'s picture,
    /// its Master, hue pull and the crew's master brightness included (but,
    /// as in every cell, Feedback reads black).
    fn preview_main_fn(&self, code: &mut String, cells: &[PreviewCell]) -> Result<(), String> {
        let mut cases = String::new();
        // Each `n{i}_pv` once, though a source may have its own cell and a
        // Debug node's too.
        let mut streams: Vec<usize> = Vec::new();
        let mut stream = |code: &mut String, i: usize, style: PreviewStyle| {
            if !streams.contains(&i) {
                streams.push(i);
                self.preview_stream_fn(code, i, style);
            }
            format!("n{i}_pv(ctx)")
        };
        for (slot, cell) in cells.iter().enumerate() {
            let i = cell.node;
            let node = &self.doc.nodes[i];
            // A Debug node shows its source's output as it is.
            if node.kind == registry::DEBUG_KIND {
                let Some((from, port)) = self.upstream(i, "in") else {
                    return Err("an unwired Debug node has no preview".into());
                };
                let f = self.field_fn(*from, port);
                let expr = match self.doc.nodes[*from].output_shape(port).and_then(tap_style) {
                    Some(PreviewStyle::Color) => format!("{f}(ctx).rgb"),
                    Some(PreviewStyle::Gray) => format!("vec3f(clamp({f}(ctx), 0.0, 1.0))"),
                    Some(style) => stream(code, *from, style),
                    None => return Err("a Debug node fed a Scalar or an Event meters it instead".into()),
                };
                let _ = writeln!(cases, "        case {slot}u: {{ acc = {expr}; }}");
                continue;
            }
            // A Code node's extra output: its own accessor and shape.
            let style = match &cell.port {
                Some(port) => match node.output_shape(port) {
                    Some(s) if s.is_color_field() => Some(PreviewStyle::Color),
                    Some(s) if s.is_grey_field() => Some(PreviewStyle::Gray),
                    _ => None,
                },
                None => preview_style(node),
            };
            let f = match &cell.port {
                Some(port) => format!("n{i}_o_{port}"),
                None => format!("n{i}_f"),
            };
            let expr = match style {
                Some(PreviewStyle::Color) => format!("{f}(ctx).rgb"),
                Some(PreviewStyle::Gray) => format!("vec3f(clamp({f}(ctx), 0.0, 1.0))"),
                Some(PreviewStyle::Final) => format!(
                    "hue_pull(({root}).rgb * {master}) * G.master",
                    root = self.color_input(i, "in", "ctx"),
                    master = self.p(i, "master"),
                ),
                Some(style) => stream(code, i, style),
                None => return Err(format!("node kind \"{}\" is not previewable", node.kind)),
            };
            let _ = writeln!(cases, "        case {slot}u: {{ acc = {expr}; }}");
        }
        write!(
            code,
            "\n@compute @workgroup_size(256)\n\
             fn main(@builtin(global_invocation_id) gid: vec3u) {{\n\
             \x20   let idx = gid.x;\n\
             \x20   let total = G.spokes * G.pixels;\n\
             \x20   if idx >= total * {slots}u {{\n\
             \x20       return;\n\
             \x20   }}\n\
             \x20   PREVIEW = true;\n\
             \x20   let slot = idx / total;\n\
             \x20   let pix = idx % total;\n\
             \x20   let spoke = pix / G.pixels;\n\
             \x20   let i = pix % G.pixels;\n\
             \x20   let ctx = led_ctx(spoke, i);\n\
             \x20   var acc = vec3f(0.0);\n\
             \x20   switch slot {{\n\
             {cases}\
             \x20       default: {{}}\n\
             \x20   }}\n\
             \x20   let knee = vec3f(0.8);\n\
             \x20   let over = max(acc - knee, vec3f(0.0));\n\
             \x20   acc = min(acc, knee) + over / (1.0 + over * 2.5);\n\
             \x20   acc = clamp(acc, vec3f(0.0), vec3f(1.0));\n\
             \x20   let r = u32(acc.r * 255.0 + 0.5);\n\
             \x20   let g = u32(acc.g * 255.0 + 0.5);\n\
             \x20   let b = u32(acc.b * 255.0 + 0.5);\n\
             \x20   OUT[idx] = r | (g << 8u) | (b << 16u);\n\
             }}\n",
            slots = cells.len(),
        )
        .unwrap();
        Ok(())
    }
}

impl Gen<'_> {
    /// `n{i}_pv`, the preview-only renderer for a stream or texture source:
    /// what Render points / Render effects / Texture sample would draw from it
    /// with every knob at its neutral value.
    fn preview_stream_fn(&self, code: &mut String, i: usize, style: PreviewStyle) {
        let body = match style {
            PreviewStyle::Points => "    var acc = vec3f(0.0);\n\
                 \x20   for (var d = 0u; d < G.dab_count; d++) {\n\
                 \x20       let D = DABS[d];\n\
                 \x20       acc += dab_color(D, c, d);\n\
                 \x20   }\n\
                 \x20   return acc;"
                .to_string(),
            PreviewStyle::Effects => {
                // Its own chain: Triggered effects is source 0; an Event effect
                // carries its own fires plus whatever is chained into `in`.
                let wanted = self
                    .effect_sources_from(Some(i))
                    .iter()
                    .map(|s| format!("E.source == {s}u"))
                    .collect::<Vec<_>>()
                    .join(" || ");
                format!(
                    "    var acc = vec3f(0.0);\n\
                     \x20   for (var e = 0u; e < G.effect_count; e++) {{\n\
                     \x20       let E = FX[e];\n\
                     \x20       if !({wanted}) {{\n\
                     \x20           continue;\n\
                     \x20       }}\n\
                     \x20       acc += effect_color(E, c);\n\
                     \x20   }}\n\
                     \x20   return acc;"
                )
            }
            PreviewStyle::Texture => format!(
                "    let uv = vec2f(0.5 + c.pos.x * 0.5, 0.5 - c.pos.y * 0.5);\n\
                 \x20   let s = {sample};\n\
                 \x20   return select(vec3f(0.0), s.rgb, s.a > 0.0);",
                sample = self.texture_source_expr(i),
            ),
            PreviewStyle::Color | PreviewStyle::Gray | PreviewStyle::Final => {
                unreachable!("field nodes and the Output have their own expression")
            }
        };
        writeln!(code, "\nfn n{i}_pv(c: Ctx) -> vec3f {{").unwrap();
        writeln!(code, "{body}").unwrap();
        code.push_str("}\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Edge, NodeInst, PortRef};

    fn node(id: &str, kind: &str) -> NodeInst {
        NodeInst {
            id: id.into(),
            kind: kind.into(),
            ..Default::default()
        }
    }

    fn edge(fnode: &str, fport: &str, tnode: &str, tport: &str) -> Edge {
        Edge {
            from: PortRef {
                node: fnode.into(),
                port: fport.into(),
            },
            to: PortRef {
                node: tnode.into(),
                port: tport.into(),
            },
        }
    }

    /// A demo patch touching every supported GPU kind and both adapters,
    /// with audio + LFO wired across the CPU→GPU boundary.
    pub(crate) fn demo_doc() -> PatchDoc {
        PatchDoc {
            name: "Demo".into(),
            nodes: vec![
                node("noise", "noise_field"),
                node("waves", "radial_waves"),
                node("spin", "transform"),
                node("mix", "blend"),
                node("out", "output"),
                node("aud", "audio"),
                node("lfo", "lfo"),
                node("ramp", "gradient"),
                node("tint", "colorize"),
                node("mix2", "blend"),
                node("sol", "solid"),
                node("spir", "spiral"),
                node("env", "envelope"),
                node("sm", "smooth"),
                node("math", "scalar_math"),
            ],
            edges: vec![
                edge("noise", "out", "mix", "base"),
                edge("waves", "out", "spin", "in"),
                edge("spin", "out", "mix", "over"),
                // Audio bass drives the blend opacity (CPU → slab).
                edge("aud", "bass", "mix", "opacity"),
                // LFO drives the noise threshold.
                edge("lfo", "out", "noise", "threshold"),
                // Field<f32> gradient through colorize, and the grayscale
                // adapter: spiral (color) + gradient (scalar) both into blends.
                edge("ramp", "out", "tint", "in"),
                edge("tint", "out", "mix2", "base"),
                edge("mix", "out", "mix2", "over"),
                edge("mix2", "out", "out", "in"),
                // Event chain: beat → envelope → smooth → math (CPU only).
                edge("aud", "beat", "env", "trigger"),
                edge("env", "out", "sm", "in"),
                edge("sm", "out", "math", "a"),
                // Extra generators to cover codegen paths.
                edge("sol", "out", "spir", "in"), // (spiral has no shaped input) — removed below
            ],
            ..Default::default()
        }
    }

    fn valid_demo() -> PatchDoc {
        let mut d = demo_doc();
        // spiral has no shaped input; drop the bogus edge used to keep the
        // node list obvious above.
        d.edges.retain(|e| e.to.node != "spir");
        d
    }

    #[test]
    fn demo_patch_compiles() {
        let prog = compile(&valid_demo()).expect("compiles");
        assert!(prog.wgsl.contains("fn main"));
        assert!(prog.slab_len >= 8);
        // Blend mode default 0 is baked as a literal.
        assert!(prog.wgsl.contains("0u)"), "select params bake as constants");
        // The audio→opacity wire produced a slot pointing at the audio node.
        let aud_idx = 5; // position of "aud" in demo nodes
        assert!(
            prog.slots.iter().any(|s| s
                .wired
                .as_ref()
                .is_some_and(|(n, p)| *n == aud_idx && p == "bass")),
            "wired slab slot for audio bass"
        );
        // Integrated params (speed/spin) are flagged.
        assert!(prog.slots.iter().any(|s| s.integrate));
        // CPU order excludes GPU nodes and is topo-consistent (env after aud).
        let names: Vec<String> = prog
            .cpu_order
            .iter()
            .map(|i| valid_demo().nodes[*i].id.clone())
            .collect();
        let env = names.iter().position(|n| n == "env").unwrap();
        let aud = names.iter().position(|n| n == "aud").unwrap();
        assert!(aud < env, "audio before the envelope it triggers: {names:?}");
    }

    #[test]
    fn generated_wgsl_validates_with_naga() {
        let prog = compile(&valid_demo()).expect("compiles");
        let module = naga::front::wgsl::parse_str(&prog.wgsl)
            .unwrap_or_else(|e| panic!("generated WGSL failed to parse: {}\n{}", e, prog.wgsl));
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("generated WGSL failed validation: {e:?}"));
    }

    #[test]
    fn preview_module_validates_and_lists_field_nodes() {
        let doc = valid_demo();
        let prog = compile(&doc).expect("compiles");
        // The Output first, then every previewable node (and only those) in
        // graph order.
        assert_eq!(doc.nodes[prog.preview_cells[0].node].kind, "output");
        assert!(prog.preview_cells.len() > 1);
        for cell in &prog.preview_cells {
            let i = cell.node;
            let kind = &doc.nodes[i].kind;
            assert!(previewable(&doc.nodes[i]), "cell for non-previewable node {kind}");
        }
        // CPU scalar outputs become meters — the audio node's bands among them.
        assert!(
            prog.preview_scalars
                .iter()
                .any(|(node, port)| doc.nodes[*node].kind == "audio" && *port == "bass"),
            "audio bass meter missing: {:?}",
            prog.preview_scalars
        );
        // The companion module is real WGSL with its own main.
        let module = naga::front::wgsl::parse_str(&prog.preview_wgsl)
            .unwrap_or_else(|e| panic!("preview WGSL failed to parse: {e}\n{}", prog.preview_wgsl));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .expect("preview WGSL validates");
    }

    /// The stream and texture sources get cells too, each drawn by its
    /// default consumer: strokes with their pens, an effects chain's own
    /// sources, the texture straight onto the ring.
    #[test]
    fn stream_and_texture_sources_get_preview_cells() {
        let doc = PatchDoc {
            nodes: vec![
                node("t", "touch_dabs"),
                node("clients", "effects_in"),
                node("ev", "event_effect"),
                node("v", "video_in"),
                node("img", "image_in"),
                node("clip", "clip"),
                node("bg", "solid"),
                node("o", "output"),
            ],
            edges: vec![
                edge("clients", "effects", "ev", "in"),
                edge("bg", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&doc).expect("compiles");
        let cells: Vec<&str> = prog
            .preview_cells
            .iter()
            .map(|c| doc.nodes[c.node].id.as_str())
            .collect();
        for id in ["t", "clients", "ev", "v", "img", "clip", "bg"] {
            assert!(cells.contains(&id), "no cell for {id}: {cells:?}");
        }
        assert_eq!(cells[0], "o", "the Output's cell comes first");
        let w = &prog.preview_wgsl;
        assert!(w.contains("dab_color(D, c, d)"), "strokes draw their dabs");
        assert!(w.contains("E.source == 0u"), "Triggered effects draws source 0");
        let own = crate::effects::effect_source("ev");
        assert!(
            w.contains(&format!("E.source == 0u || E.source == {own}u"))
                || w.contains(&format!("E.source == {own}u || E.source == 0u")),
            "the Event effect draws its chain and itself"
        );
        assert!(w.contains("video_at(uv)"), "Video in samples the live frame");
        assert!(w.contains("image_at(1u, uv)"), "Still image samples its own cell");
        assert!(w.contains("clip_at(2u, uv"), "Clip samples its sheet");
        validates(w);
    }

    /// The Output's cell is the frame the gate shows (its Master, hue pull,
    /// the crew's master), and it comes first, so a patch with more field
    /// nodes than the cap still has it.
    #[test]
    fn output_cell_is_the_final_frame_and_survives_the_cap() {
        let mut nodes: Vec<NodeInst> = (0..MAX_PREVIEW_NODES + 4)
            .map(|k| node(&format!("s{k}"), "solid"))
            .collect();
        nodes.push(node("o", "output"));
        let doc = PatchDoc {
            nodes,
            edges: vec![edge("s0", "out", "o", "in")],
            ..Default::default()
        };
        let prog = compile(&doc).expect("compiles");
        assert_eq!(prog.preview_cells.len(), MAX_PREVIEW_NODES);
        assert_eq!(prog.preview_keys()[0], "o");
        let o = doc.nodes.len() - 1;
        let master = prog
            .slots
            .iter()
            .find(|s| s.node == o && s.param.as_deref() == Some("master"))
            .expect("the Output's Master is in the slab")
            .slot;
        let w = &prog.preview_wgsl;
        assert!(
            w.contains(&format!("case 0u: {{ acc = hue_pull((n0_f(ctx)).rgb * P[{master}u]) * G.master; }}")),
            "{w}"
        );
        validates(w);
    }

    /// A patch's Debug nodes, last in the document so every other node keeps
    /// its index: a colour field, a grey field, a Scalar, an Event, an
    /// Effects stream that also has a cell of its own, a texture, and one
    /// unwired.
    fn tapped() -> PatchDoc {
        PatchDoc {
            nodes: vec![
                node("bg", "solid"),
                node("grey", "perlin_noise"),
                node("lfo", "lfo"),
                node("beat", "tap"),
                node("clients", "effects_in"),
                node("v", "video_in"),
                node("o", "output"),
                node("d_color", "debug"),
                node("d_grey", "debug"),
                node("d_lfo", "debug"),
                node("d_beat", "debug"),
                node("d_fx", "debug"),
                node("d_video", "debug"),
                node("d_idle", "debug"),
            ],
            edges: vec![
                edge("bg", "out", "o", "in"),
                edge("bg", "out", "d_color", "in"),
                edge("grey", "out", "d_grey", "in"),
                edge("lfo", "out", "d_lfo", "in"),
                edge("beat", "tap", "d_beat", "in"),
                edge("clients", "effects", "d_fx", "in"),
                edge("v", "tex", "d_video", "in"),
            ],
            ..Default::default()
        }
    }

    /// A Debug node shows what it is fed: rings for pictures, streams and
    /// textures (first, ahead of every node's own), meters on its own `in`
    /// for a Scalar or an Event (first too). The preview module validates
    /// with a stream source drawn by two cells.
    #[test]
    fn debug_nodes_preview_what_they_are_fed() {
        let doc = tapped();
        let prog = compile(&doc).expect("compiles");
        let id = |i: usize| doc.nodes[i].id.as_str();
        let cells: Vec<&str> = prog.preview_cells.iter().map(|c| id(c.node)).collect();
        assert_eq!(cells[..5], ["o", "d_color", "d_grey", "d_fx", "d_video"], "the Output, then the taps: {cells:?}");
        assert!(cells.contains(&"clients"), "the stream keeps its own cell");
        assert!(!cells.contains(&"d_lfo") && !cells.contains(&"d_beat") && !cells.contains(&"d_idle"));
        let meters: Vec<(&str, &str)> =
            prog.preview_scalars.iter().map(|(i, p)| (id(*i), p.as_str())).collect();
        assert_eq!(meters[..2], [("d_lfo", "in"), ("d_beat", "in")], "{meters:?}");
        assert_eq!(prog.preview_keys()[1], "d_color");
        assert_eq!(prog.preview_wgsl.matches("fn n4_pv(").count(), 1, "one renderer per stream");
        validates(&prog.preview_wgsl);
    }

    /// A Debug node costs the show nothing: the patch's own shader is the
    /// same with or without them.
    #[test]
    fn debug_nodes_leave_the_shown_shader_alone() {
        let with = tapped();
        let mut without = with.clone();
        without.nodes.retain(|n| n.kind != registry::DEBUG_KIND);
        without.edges.retain(|e| !e.to.node.starts_with("d_"));
        assert_eq!(compile(&with).unwrap().wgsl, compile(&without).unwrap().wgsl);
    }

    /// Resolution "Every LED": a third module over just those taps (pictures,
    /// streams and textures; a number or an event meters as before), which
    /// still have their mini cell for a host without it; at most
    /// MAX_FULL_TAPS. The shown shader stays the same.
    #[test]
    fn every_led_taps_get_a_module_of_their_own() {
        let mut doc = tapped();
        for id in ["d_grey", "d_fx", "d_lfo"] {
            doc.nodes.iter_mut().find(|n| n.id == id).unwrap().params.insert(registry::DEBUG_DETAIL.into(), 1.0);
        }
        let prog = compile(&doc).expect("compiles");
        assert_eq!(prog.full_keys(), ["d_grey", "d_fx"]);
        let minis = prog.preview_keys();
        assert!(minis.contains(&"d_grey".to_string()) && minis.contains(&"d_fx".to_string()));
        validates(&prog.full_wgsl);
        assert_eq!(prog.wgsl, compile(&tapped()).unwrap().wgsl);

        let mut many = tapped();
        for k in 0..MAX_FULL_TAPS + 2 {
            let mut d = node(&format!("full{k}"), "debug");
            d.params.insert(registry::DEBUG_DETAIL.into(), 1.0);
            many.nodes.push(d);
            many.edges.push(edge("bg", "out", &format!("full{k}"), "in"));
        }
        assert_eq!(compile(&many).unwrap().full_cells.len(), MAX_FULL_TAPS);
        assert!(compile(&tapped()).unwrap().full_wgsl.is_empty());
    }

    /// The preview cap never drops a Debug node, however many nodes the
    /// patch has: it follows the Output's cell.
    #[test]
    fn debug_cells_come_before_the_cap() {
        let mut doc = PatchDoc {
            nodes: (0..MAX_PREVIEW_NODES + 8).map(|k| node(&format!("s{k}"), "solid")).collect(),
            ..Default::default()
        };
        doc.nodes.push(node("o", "output"));
        doc.nodes.push(node("d", "debug"));
        doc.edges.push(edge("s0", "out", "o", "in"));
        doc.edges.push(edge(&format!("s{}", MAX_PREVIEW_NODES + 7), "out", "d", "in"));
        let prog = compile(&doc).expect("compiles");
        assert_eq!(prog.preview_cells.len(), MAX_PREVIEW_NODES);
        assert_eq!(prog.preview_keys()[..2], ["o", "d"], "only the Output comes before it");
    }

    /// Live shows the wired Debug nodes whose Show on Live says so, by name.
    #[test]
    fn live_taps_are_the_flagged_wired_debug_nodes() {
        let mut doc = tapped();
        for (id, name) in [("d_grey", "Noise"), ("d_beat", ""), ("d_idle", "Nothing")] {
            let n = doc.nodes.iter_mut().find(|n| n.id == id).unwrap();
            n.params.insert(registry::DEBUG_LIVE.into(), 1.0);
            n.name = name.into();
        }
        let taps = live_taps(&compile(&doc).unwrap());
        assert_eq!(
            taps,
            [
                LiveTap { id: "d_grey".into(), label: "Noise".into(), shape: Shape::FieldScalar },
                LiveTap { id: "d_beat".into(), label: "Debug".into(), shape: Shape::Event },
            ]
        );
    }

    /// A Bad Apple!! node owns a media cell like a Still image (the host
    /// writes the frame into it), samples it the same way, and carries no
    /// picture of its own.
    #[test]
    fn bad_apple_owns_a_cell_the_host_fills() {
        let mut img = node("img", "image_in");
        img.media = Some("data:image/png;base64,AAAA".into());
        let d = PatchDoc {
            nodes: vec![
                img,
                node("ba", "bad_apple"),
                node("ts", "texture_sample"),
                node("o", "output"),
            ],
            edges: vec![edge("ba", "tex", "ts", "tex"), edge("ts", "out", "o", "in")],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        validates(&prog.wgsl);
        validates(&prog.preview_wgsl);
        assert_eq!(prog.images, vec![(0, 1), (1, 2)]);
        assert_eq!(bad_apple_cells(&prog), vec![2]);
        assert!(prog.wgsl.contains("image_at(2u, uv)"), "{}", prog.wgsl);

        let mut carrying = d.clone();
        carrying.nodes[1].media = Some("data:image/png;base64,AAAA".into());
        assert!(compile(&carrying).is_err(), "a Bad Apple node carries no picture");
    }

    /// The round-4 field nodes, chained, make one shader naga accepts, and
    /// Clip / Feedback reach the helpers they rely on.
    #[test]
    fn field_nodes_clip_and_feedback_validate() {
        let mut clip = node("clip", "clip");
        clip.media = Some("data:image/png;base64,AAAA".into());
        clip.params.insert("grid".into(), 1.0);
        clip.params.insert("mode".into(), 1.0);
        let mut math = node("fm", "field_math");
        math.params.insert("op".into(), 7.0);
        let d = PatchDoc {
            nodes: vec![
                node("co", "coordinate"),
                node("lfo", "lfo"),
                math,
                node("pal", "palette"),
                node("adj", "color_adjust"),
                node("lum", "luminance"),
                node("fb", "feedback"),
                node("spin", "transform"),
                node("mix", "blend"),
                clip,
                node("ts", "texture_sample"),
                node("mix2", "blend"),
                node("o", "output"),
            ],
            edges: vec![
                edge("co", "out", "fm", "a"),
                edge("lfo", "out", "fm", "b"),
                edge("fm", "out", "pal", "in"),
                edge("pal", "out", "adj", "in"),
                edge("adj", "out", "lum", "in"),
                edge("fb", "out", "spin", "in"),
                edge("spin", "out", "mix", "base"),
                edge("lum", "out", "mix", "over"),
                edge("clip", "tex", "ts", "tex"),
                edge("mix", "out", "mix2", "base"),
                edge("ts", "out", "mix2", "over"),
                edge("mix2", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        validates(&prog.wgsl);
        validates(&prog.preview_wgsl);
        assert_eq!(prog.images, vec![(9, 1)], "the clip owns media cell 1");
        assert!(prog.wgsl.contains("clip_at(1u, uv, clip_frame("), "{}", prog.wgsl);
        assert!(prog.wgsl.contains(", 1u, "), "ping-pong mode is baked in");
        assert!(prog.wgsl.contains("), 8u)"), "an 8×8 sheet");
        assert!(prog.wgsl.contains("feedback_at(c)"));
        assert!(prog.wgsl.contains("smoothstep(b - 0.1, b + 0.1, a)"));
        assert!(prog.preview_wgsl.contains("PREVIEW = true;"));
        // The clip's fps is integrated into a frame phase.
        assert!(prog.slots.iter().any(|s| s.node == 9 && s.param.as_deref() == Some("fps") && s.integrate));
    }

    /// A registry kind that neither kind list knows compiles to "not
    /// renderable yet"; every palette entry must be live.
    #[test]
    fn every_registry_kind_compiles() {
        for ty in registry::TYPES {
            if ty.id == "output" {
                continue;
            }
            let mut n = node("n", ty.id);
            if ty.id == code::KIND {
                // A Code node is nothing without its definition.
                n.code = Some(Box::new(code_def(&[], &[("out", Shape::FieldColor)], "out = vec4f(c.r01);")));
            }
            let doc = PatchDoc {
                nodes: vec![n, node("o", "output")],
                ..Default::default()
            };
            compile(&doc).unwrap_or_else(|e| panic!("{}: {e}", ty.id));
        }
    }

    /// Field-shaped Patch in / Patch out compile to pass-throughs: a grey
    /// inlet fed a Number (the uniform adapter), an unwired grey one (its
    /// Default), a colour outlet fed LED data. Main and preview validate.
    #[test]
    fn field_boundaries_compile_and_validate() {
        let mut fed = node("fed", "patch_in");
        fed.params.insert("shape".into(), 1.0);
        let mut idle = node("idle", "patch_in");
        idle.params.insert("shape".into(), 1.0);
        idle.params.insert("default".into(), 0.5);
        let mut leds = node("leds", "patch_out");
        leds.params.insert("shape".into(), 4.0);
        let doc = PatchDoc {
            nodes: vec![
                node("sl", "slider"),
                fed,
                idle,
                node("math", "field_math"),
                node("snow", "random_field"),
                node("tint", "colorize"),
                leds,
                node("mix", "blend"),
                node("o", "output"),
            ],
            edges: vec![
                edge("sl", "out", "fed", "in"),
                edge("fed", "out", "math", "a"),
                edge("idle", "out", "math", "b"),
                edge("snow", "out", "tint", "in"),
                edge("tint", "out", "leds", "in"),
                edge("math", "out", "mix", "base"),
                edge("leds", "out", "mix", "over"),
                edge("mix", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&doc).unwrap();
        validate_wgsl("boundaries", &prog.wgsl);
        validate_wgsl("boundaries preview", &prog.preview_wgsl);
        let v = validate::validate(&doc).unwrap();
        let at = |id: &str| doc.nodes.iter().position(|n| n.id == id).unwrap();
        assert!(v.led[at("leds")] && v.led[at("mix")], "LED data passes through");
        assert!(!v.led[at("fed")]);
    }

    /// Whether WGSL text keys on the physical LED (`c.spoke`, `ctx.i` …).
    fn keys_on_leds(text: &str) -> bool {
        ["c.", "ctx."].iter().any(|v| {
            text.match_indices(v).any(|(at, _)| {
                let before = text[..at].chars().next_back();
                let rest = &text[at + v.len()..];
                let word: String = rest.chars().take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_').collect();
                !before.is_some_and(|b| b.is_ascii_alphanumeric() || b == '_' || b == '.')
                    && (word == "spoke" || word == "i")
            })
        })
    }

    /// Only kinds that declare LED data may key on the physical LED: every
    /// other built-in is a plane field, so Transform moves all of it. The
    /// shader lib reads LED identity only where it builds an LED's context.
    #[test]
    fn only_led_kinds_key_on_the_physical_led() {
        assert!(keys_on_leds("hash01(c.spoke * 3u)") && keys_on_leds("let x = ctx.i;"));
        assert!(!keys_on_leds("c.pos + c.r01 + abc.i + c.id"));
        for ty in registry::TYPES {
            if !registry::is_gpu_kind(ty.id) || ty.id == "output" {
                continue;
            }
            let led = ty.outputs.iter().any(|p| p.shape.is_led());
            let doc = PatchDoc {
                nodes: vec![node("n", ty.id)],
                ..Default::default()
            };
            let body = builtin_body(&doc, 0).unwrap_or_default();
            assert_eq!(keys_on_leds(&body), led, "{}: {body}", ty.id);
        }
        let lib = PATCH_LIB_WGSL;
        let start = lib.find("fn led_ctx(").unwrap();
        // The function's closing brace: the first at the start of a line
        // (CRLF or LF, as the checkout has it).
        let end = start + lib[start..].find("\n}").unwrap();
        let outside: String = format!("{}{}", &lib[..start], &lib[end..])
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!keys_on_leds(&outside), "the shader lib keys on the LED outside led_ctx");
    }

    /// LED data through Resample, both modes, into a Transform: valid WGSL
    /// in the main and preview modules, each mode reading the input at LED
    /// contexts (one for Nearest, four for Smooth).
    #[test]
    fn resample_compiles_and_validates() {
        for (mode, reads) in [(0.0, 1), (1.0, 4)] {
            let mut rs = node("rs", registry::RESAMPLE_KIND);
            rs.params.insert("mode".into(), mode);
            let doc = PatchDoc {
                nodes: vec![
                    node("snow", "random_field"),
                    node("tint", "colorize"),
                    rs,
                    node("t", "transform"),
                    node("o", "output"),
                ],
                edges: vec![
                    edge("snow", "out", "tint", "in"),
                    edge("tint", "out", "rs", "in"),
                    edge("rs", "out", "t", "in"),
                    edge("t", "out", "o", "in"),
                ],
                ..Default::default()
            };
            let prog = compile(&doc).unwrap();
            validate_wgsl(&format!("resample mode {mode}"), &prog.wgsl);
            validate_wgsl(&format!("resample mode {mode} preview"), &prog.preview_wgsl);
            assert_eq!(prog.wgsl.matches("(led_ctx(").count(), reads, "{}", prog.wgsl);
        }
    }

    fn code_def(inputs: &[(&str, Shape)], outputs: &[(&str, Shape)], body: &str) -> code::CodeDef {
        let port = |(name, shape): &(&str, Shape)| code::CodePort {
            name: name.to_string(),
            shape: *shape,
            min: 0.0,
            max: 2.0,
            default: 1.0,
            ..Default::default()
        };
        code::CodeDef {
            inputs: inputs.iter().map(port).collect(),
            outputs: outputs.iter().map(port).collect(),
            body: body.to_string(),
        }
    }

    fn validate_wgsl(label: &str, wgsl: &str) {
        let module = naga::front::wgsl::parse_str(wgsl)
            .unwrap_or_else(|e| panic!("{label} failed to parse: {e}\n{wgsl}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{label} failed validation: {e:?}\n{wgsl}"));
    }

    /// A GPU Code node: scalar inputs from the slab (one wired from a CPU
    /// node), a colour and a grey field input (the latter from a CPU node,
    /// through the uniform-field adapter), `_at` resampling, two outputs
    /// read by two consumers, a thumbnail, and body lines on record.
    #[test]
    fn gpu_code_node_compiles_and_validates() {
        let mut c = node("c", code::KIND);
        c.code = Some(Box::new(code_def(
            &[
                ("gain", Shape::Scalar),
                ("spin", Shape::Scalar),
                ("img", Shape::FieldColor),
                ("mask", Shape::FieldScalar),
            ],
            &[("out", Shape::FieldColor), ("edge", Shape::FieldScalar)],
            "// resample the image a quarter turn on, scaled by the grey input\n\
             let turned = img_at(ctx_transform(c, spin * TAU, 1.0, 0.0, 0.0));\n\
             out = vec4f(turned.rgb * gain * mask, 1.0);\n\
             edge = step(0.5, c.r01) * mask_at(c);",
        )));
        let doc = PatchDoc {
            nodes: vec![
                node("lfo", "lfo"),
                node("noise", "noise_color"),
                c,
                node("tint", "colorize"),
                node("mix", "blend"),
                node("o", "output"),
            ],
            edges: vec![
                edge("lfo", "out", "c", "spin"),
                edge("lfo", "out", "c", "mask"),
                edge("noise", "out", "c", "img"),
                edge("c", "out", "mix", "base"),
                edge("c", "edge", "tint", "in"),
                edge("tint", "out", "mix", "over"),
                edge("mix", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&doc).unwrap_or_else(|e| panic!("{e}"));
        validate_wgsl("main", &prog.wgsl);
        validate_wgsl("preview", &prog.preview_wgsl);
        assert!(prog.wgsl.contains("fn n2_in_img(c: Ctx) -> vec4f"));
        assert!(prog.wgsl.contains("n2_in_img(ctx_transform("), "img_at was rewritten");
        assert!(prog.wgsl.contains("n2_o_edge(ctx)") || prog.wgsl.contains("n2_o_edge(c)"), "Colorize reads the edge port");
        assert!(prog.wgsl.contains("n2_f("), "Blend reads the principal output");
        // Both scalar inputs are knobs in the slab; spin is wired.
        let gain = prog.slots.iter().find(|s| s.node == 2 && s.param.as_deref() == Some("gain")).unwrap();
        assert!(gain.wired.is_none());
        let spin = prog.slots.iter().find(|s| s.node == 2 && s.param.as_deref() == Some("spin")).unwrap();
        assert_eq!(spin.wired, Some((0, "out".to_string())));
        // The grey field input wired from the LFO got an adapter slot.
        assert!(prog.slots.iter().any(|s| s.node == 2 && s.param.is_none() && s.wired.is_some()));
        // The node's cell is its principal output; `edge` gets a cell of its own.
        let keys = prog.preview_keys();
        assert!(keys.contains(&"c".to_string()), "{keys:?}");
        assert!(keys.contains(&"c:edge".to_string()), "{keys:?}");
        assert!(prog.preview_wgsl.contains("n2_o_edge(ctx)"), "the extra cell renders the port");
        // Body lines are on record and resolve back to the body.
        let lines = &prog.code_lines;
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].node, lines[0].count), (2, 4));
        let wgsl_lines: Vec<&str> = prog.wgsl.lines().collect();
        assert!(wgsl_lines[lines[0].first - 1].starts_with("// resample"), "{}", wgsl_lines[lines[0].first - 1]);
        assert_eq!(prog.code_line(lines[0].first + 2), Some((2, 3)));
        assert_eq!(prog.code_line(lines[0].first + 4), None);
        let msg = format!("error: no such thing\n ┌─ wgsl:{}:12\n │ and wgsl:3:1 elsewhere", lines[0].first + 1);
        let moved = prog.relocate_error(&msg);
        assert!(moved.contains("Code node \"c\" line 2:12"), "{moved}");
        assert!(moved.contains("wgsl:3:1"), "{moved}");
    }

    /// A CPU Code node sits in the evaluator order, meters its outputs, and
    /// its scalar output reaches the shader like any CPU node's would.
    #[test]
    fn cpu_code_node_is_a_cpu_node() {
        let mut c = node("c", code::KIND);
        c.code = Some(Box::new(code_def(
            &[("beat", Shape::Event), ("level", Shape::Scalar)],
            &[("out", Shape::Scalar), ("tick", Shape::Event)],
            "if beat { state.n += 1.0; } out = level * state.n; tick = beat;",
        )));
        let doc = PatchDoc {
            nodes: vec![node("aud", "audio"), c, node("sol", "solid"), node("o", "output")],
            edges: vec![
                edge("aud", "beat", "c", "beat"),
                edge("aud", "bass", "c", "level"),
                edge("c", "out", "sol", "brightness"),
                edge("sol", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&doc).unwrap_or_else(|e| panic!("{e}"));
        validate_wgsl("main", &prog.wgsl);
        assert_eq!(prog.cpu_order, vec![0, 1]);
        assert!(prog.code_lines.is_empty());
        assert!(prog.preview_scalars.contains(&(1, "out".to_string())));
        assert!(prog.preview_scalars.contains(&(1, "tick".to_string())));
        assert!(!prog.preview_cells.iter().any(|c| c.node == 1));
        let slot = prog.slots.iter().find(|s| s.node == 2 && s.param.as_deref() == Some("brightness")).unwrap();
        assert_eq!(slot.wired, Some((1, "out".to_string())));
    }

    /// Bad Code nodes are refused with a message naming the node.
    #[test]
    fn broken_code_nodes_are_refused() {
        let refuse = |def: code::CodeDef, what: &str| {
            let mut c = node("c", code::KIND);
            c.code = Some(Box::new(def));
            let doc = PatchDoc {
                nodes: vec![c, node("o", "output")],
                ..Default::default()
            };
            let err = compile(&doc).expect_err(what);
            assert!(err.contains("Code node \"c\""), "{what}: {err}");
            err
        };
        let e = refuse(code_def(&[], &[("out", Shape::Scalar)], "out = ;"), "syntax");
        assert!(e.contains("line 1:7"), "{e}");
        refuse(code_def(&[("let", Shape::Scalar)], &[("out", Shape::Scalar)], ""), "keyword port");
        refuse(code_def(&[], &[], ""), "no outputs");
        refuse(code_def(&[("img", Shape::FieldColor)], &[("out", Shape::Scalar)], ""), "field into cpu");
        // No definition at all, and a definition on the wrong kind.
        let doc = PatchDoc {
            nodes: vec![node("c", code::KIND), node("o", "output")],
            ..Default::default()
        };
        assert!(compile(&doc).unwrap_err().contains("no code"));
        let mut s = node("s", "solid");
        s.code = Some(Box::new(code_def(&[], &[("out", Shape::Scalar)], "")));
        let doc = PatchDoc {
            nodes: vec![s, node("o", "output")],
            ..Default::default()
        };
        assert!(compile(&doc).unwrap_err().contains("only Code nodes"));
    }

    #[test]
    fn every_generator_kind_compiles_into_one_validated_shader() {
        use crate::registry::{Category, TYPES};
        // One node of every Generator kind, folded through a blend chain.
        let gens: Vec<&str> = TYPES
            .iter()
            .filter(|t| t.category == Category::Generator)
            .map(|t| t.id)
            .collect();
        assert!(
            gens.len() >= 17,
            "expected full generator parity, got {}",
            gens.len()
        );

        let mut d = PatchDoc::default();
        let mut prev: Option<String> = None;
        for (k, kind) in gens.iter().enumerate() {
            let gid = format!("g{k}");
            d.nodes.push(node(&gid, kind));
            prev = Some(match prev {
                None => gid,
                Some(prev_id) => {
                    let bid = format!("b{k}");
                    d.nodes.push(node(&bid, "blend"));
                    d.edges.push(edge(&prev_id, "out", &bid, "base"));
                    d.edges.push(edge(&gid, "out", &bid, "over"));
                    bid
                }
            });
        }
        d.nodes.push(node("o", "output"));
        d.edges.push(edge(&prev.unwrap(), "out", "o", "in"));

        let prog = compile(&d).expect("all generators compile");
        let module = naga::front::wgsl::parse_str(&prog.wgsl)
            .unwrap_or_else(|e| panic!("parse: {e}\n{}", prog.wgsl));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .expect("full-parity shader validates");
    }

    /// A Blend with layers composites each wired one onto the result, with
    /// its own mode and opacity; an unwired layer is left out.
    #[test]
    fn blend_layers_fold_in_order() {
        let mut mix = node("mix", "blend");
        mix.layers = 3;
        mix.params.insert("mode3".into(), 2.0);
        let d = PatchDoc {
            nodes: vec![
                node("a", "plasma"),
                node("b", "fire"),
                node("c", "spiral"),
                node("lfo", "lfo"),
                mix,
                node("o", "output"),
            ],
            edges: vec![
                edge("a", "out", "mix", "base"),
                edge("b", "out", "mix", "over"),
                edge("c", "out", "mix", "over3"),
                edge("lfo", "out", "mix", "opacity3"),
                edge("mix", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&d).expect("a layered blend compiles");
        let module = naga::front::wgsl::parse_str(&prog.wgsl)
            .unwrap_or_else(|e| panic!("parse: {e}\n{}", prog.wgsl));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .expect("layered blend validates");
        // Layer 3 is there in screen mode, layer 2 (unwired) is not.
        assert!(prog.wgsl.contains("acc = vec4f(apply_blend(acc.rgb, over3, op3, 2u)"), "{}", prog.wgsl);
        assert!(!prog.wgsl.contains("over2"), "{}", prog.wgsl);
        // Every layer's opacity is a knob in the slab; layer 3's is wired.
        let mix = d.nodes.iter().position(|n| n.id == "mix").unwrap();
        let knobs: Vec<(&str, bool)> = prog
            .slots
            .iter()
            .filter(|s| s.node == mix)
            .filter_map(|s| s.param.as_deref().map(|p| (p, s.wired.is_some())))
            .collect();
        assert_eq!(knobs, [("opacity", false), ("opacity2", false), ("opacity3", true)]);

        // One layer: the body is the two-input Blend it always was.
        let mut one = d.clone();
        one.nodes[mix].layers = 1;
        one.edges.retain(|e| e.to.port != "over3" && e.to.port != "opacity3");
        let body = builtin_body(&one, mix).unwrap();
        assert!(body.ends_with("return vec4f(apply_blend(base.rgb, over, op, 0u), over_a + base.a * (1.0 - over_a));"), "{body}");
    }

    /// Each Still image node samples its own media cell; Video in samples the
    /// live video (cell 0).
    #[test]
    fn still_images_get_their_own_slots() {
        let d = PatchDoc {
            nodes: vec![
                node("a", "image_in"),
                node("b", "image_in"),
                node("v", "video_in"),
                node("ta", "texture_sample"),
                node("tb", "texture_sample"),
                node("tv", "texture_sample"),
                node("m1", "blend"),
                node("m2", "blend"),
                node("o", "output"),
            ],
            edges: vec![
                edge("a", "tex", "ta", "tex"),
                edge("b", "tex", "tb", "tex"),
                edge("v", "tex", "tv", "tex"),
                edge("ta", "out", "m1", "base"),
                edge("tb", "out", "m1", "over"),
                edge("m1", "out", "m2", "base"),
                edge("tv", "out", "m2", "over"),
                edge("m2", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        assert_eq!(prog.images, vec![(0, 1), (1, 2)]);
        assert!(prog.wgsl.contains("image_at(1u, uv)"));
        assert!(prog.wgsl.contains("image_at(2u, uv)"));
        assert!(prog.wgsl.contains("video_at(uv)"));
        validates(&prog.wgsl);
    }

    #[test]
    fn image_limits_are_validated() {
        let mut d = PatchDoc {
            nodes: (0..crate::MAX_PATCH_IMAGES + 1)
                .map(|k| node(&format!("i{k}"), "image_in"))
                .chain([node("o", "output")])
                .collect(),
            ..Default::default()
        };
        assert!(compile(&d).unwrap_err().contains("at most"));
        d.nodes.truncate(1);
        d.nodes.push(node("o", "output"));
        d.nodes[0].media = Some("https://example.com/x.png".into());
        assert!(compile(&d).unwrap_err().contains("data:image"));
        d.nodes[0].media = Some("data:image/png;base64,AAAA".into());
        compile(&d).expect("a data URL is fine");
    }

    #[test]
    fn uses_video_sees_video_in_and_code_that_samples_it() {
        let mut d = PatchDoc {
            nodes: vec![node("v", "video_in"), node("o", "output")],
            ..Default::default()
        };
        assert!(uses_video(&d));
        d.nodes[0] = node("s", "solid");
        assert!(!uses_video(&d));
    }

    #[test]
    fn video_texture_chain_compiles_and_validates() {
        let d = PatchDoc {
            nodes: vec![
                node("v", "video_in"),
                node("ts", "texture_sample"),
                node("o", "output"),
            ],
            edges: vec![edge("v", "tex", "ts", "tex"), edge("ts", "out", "o", "in")],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        assert!(
            prog.wgsl.contains("video_at"),
            "samples the live video frame"
        );
        let module = naga::front::wgsl::parse_str(&prog.wgsl)
            .unwrap_or_else(|e| panic!("parse: {e}\n{}", prog.wgsl));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .expect("validates");
    }

    fn validates(wgsl: &str) {
        let module =
            naga::front::wgsl::parse_str(wgsl).unwrap_or_else(|e| panic!("parse: {e}
{wgsl}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .expect("validates");
    }

    /// Nothing reaches the output unless it is wired (plans/explicit-output.md):
    /// the epilogue composites no effects and no dabs of its own.
    #[test]
    fn the_output_adds_nothing_that_is_not_wired() {
        let d = PatchDoc {
            nodes: vec![node("n", "noise_field"), node("o", "output")],
            edges: vec![edge("n", "out", "o", "in")],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        assert!(prog.wgsl.contains("finish(ctx, idx, root.rgb * P["));
        let main = prog.wgsl.split("fn main(").nth(1).unwrap();
        assert!(!main.contains("FX[") && !main.contains("DABS["));
        validates(&prog.wgsl);
    }

    #[test]
    fn render_points_draws_the_wired_strokes() {
        let d = PatchDoc {
            nodes: vec![
                node("touch", "touch_dabs"),
                node("rp", "render_points"),
                node("o", "output"),
            ],
            edges: vec![
                edge("touch", "points", "rp", "points"),
                edge("rp", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        assert!(prog.wgsl.contains("dab_color(D, c, d)"));
        validates(&prog.wgsl);
    }

    /// A Render effects node draws exactly the sources its chain names:
    /// Triggered effects (clients, source 0) and each chained Event effect.
    #[test]
    fn render_effects_draws_the_sources_its_chain_names() {
        let d = PatchDoc {
            nodes: vec![
                node("clients", "effects_in"),
                node("a", "event_effect"),
                node("b", "event_effect"),
                node("lone", "event_effect"),
                node("render", "render_effects"),
                node("o", "output"),
            ],
            edges: vec![
                edge("clients", "effects", "a", "in"),
                edge("a", "effects", "b", "in"),
                edge("b", "effects", "render", "effects"),
                edge("render", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        let src = |id: &str| crate::effects::effect_source(id);
        assert!(prog.wgsl.contains("E.source == 0u"), "clients at the head");
        assert!(prog.wgsl.contains(&format!("E.source == {}u", src("a"))));
        assert!(prog.wgsl.contains(&format!("E.source == {}u", src("b"))));
        assert!(
            !prog.wgsl.contains(&format!("E.source == {}u", src("lone"))),
            "an unwired Event effect is drawn nowhere"
        );
        validates(&prog.wgsl);

        // Without the head, client effects are not drawn.
        let mut no_clients = d.clone();
        no_clients.edges.retain(|e| e.from.node != "clients");
        let prog = compile(&no_clients).expect("compiles");
        assert!(!prog.wgsl.contains("E.source == 0u"));
    }

    #[test]
    fn output_node_is_required() {
        let d = PatchDoc {
            nodes: vec![node("n", "noise_field")],
            ..Default::default()
        };
        let err = compile(&d).unwrap_err();
        assert!(err.contains("no Output node"), "{err}");
    }

    #[test]
    fn unwired_output_still_compiles_to_black() {
        let d = PatchDoc {
            nodes: vec![node("o", "output")],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        assert!(prog.wgsl.contains("vec4f(0.0)"));
    }

    #[test]
    fn scalar_into_field_input_uses_the_adapter_slot() {
        let d = PatchDoc {
            nodes: vec![
                node("lfo", "lfo"),
                node("tint", "colorize"),
                node("o", "output"),
            ],
            edges: vec![
                edge("lfo", "out", "tint", "in"),
                edge("tint", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&d).expect("compiles");
        let slot = prog
            .slots
            .iter()
            .find(|s| s.param.is_none())
            .expect("adapter slot exists");
        assert_eq!(slot.wired.as_ref().unwrap().1, "out");
    }

    /// Render to texture, Blur and Trails (and Blur of the video): grid
    /// passes in graph order, two each for Blur and Trails, regions counted
    /// into `grid_bytes`; both modules validate.
    #[test]
    fn rendered_textures_compile_into_grid_passes() {
        let mut big = node("r", "render_texture");
        big.params.insert("resolution".into(), 1.0);
        let mut trails = node("tr", "texture_trails");
        trails.params.insert("mode".into(), 2.0);
        let doc = PatchDoc {
            nodes: vec![
                node("p", "plasma"),
                big,
                node("b", "texture_blur"),
                trails,
                node("ts", "texture_sample"),
                node("v", "video_in"),
                node("vb", "texture_blur"),
                node("ts2", "texture_sample"),
                node("mix", "blend"),
                node("o", "output"),
            ],
            edges: vec![
                edge("p", "out", "r", "in"),
                edge("r", "tex", "b", "tex"),
                edge("b", "tex", "tr", "tex"),
                edge("tr", "tex", "ts", "tex"),
                edge("v", "tex", "vb", "tex"),
                edge("vb", "tex", "ts2", "tex"),
                edge("ts", "out", "mix", "base"),
                edge("ts2", "out", "mix", "over"),
                edge("mix", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&doc).unwrap();
        validate_wgsl("grids", &prog.wgsl);
        validate_wgsl("grids preview", &prog.preview_wgsl);
        let at = |id: &str| doc.nodes.iter().position(|n| n.id == id).unwrap();
        let entries: Vec<&str> = prog.grid_passes.iter().map(|p| p.entry.as_str()).collect();
        assert_eq!(entries.len(), 7, "{entries:?}");
        // Graph order: each pass after the passes it reads.
        let pos = |e: String| entries.iter().position(|x| *x == e).unwrap();
        let (r, b, tr) = (at("r"), at("b"), at("tr"));
        assert!(pos(format!("grid_{r}_0")) < pos(format!("grid_{b}_0")));
        assert!(pos(format!("grid_{b}_0")) < pos(format!("grid_{b}_1")));
        assert!(pos(format!("grid_{b}_1")) < pos(format!("grid_{tr}_0")));
        let cells = |e: String| prog.grid_passes[pos(e)].cells;
        assert_eq!(cells(format!("grid_{r}_0")), 256 * 256);
        assert_eq!(cells(format!("grid_{b}_0")), 128 * 128);
        let region = crate::abi::GRID_REGION_CELLS * crate::abi::GRID_CELL_BYTES;
        assert_eq!(prog.grid_bytes, 7 * region);
        // The preview module carries the same passes, flagged as previews.
        for e in &entries {
            assert!(prog.preview_wgsl.contains(&format!("fn {e}(")), "{e}");
        }
        assert!(prog.preview_cells.iter().any(|c| c.node == at("tr")), "Trails gets a thumbnail");
    }

    /// A Code node that renders a Texture: a Life-like automaton reading its
    /// own last frame by cell and by uv, seeded from a field and a video
    /// texture, then blurred and sampled onto the disc. One pass for the
    /// body, one keeping the last frame; valid WGSL in both modules.
    #[test]
    fn a_code_node_renders_a_texture_cell_by_cell() {
        let mut life = node("life", code::KIND);
        life.code = Some(Box::new(code_def(
            &[("seed", Shape::FieldColor), ("cam", Shape::Texture), ("rate", Shape::Scalar)],
            &[("out", Shape::Texture)],
            "var n = 0.0;\n\
             for (var dy = -1; dy <= 1; dy++) {\n\
             \x20   for (var dx = -1; dx <= 1; dx++) {\n\
             \x20       if dx != 0 || dy != 0 { n += out_cell(dx, dy).a; }\n\
             \x20   }\n\
             }\n\
             let alive = out_cell(0, 0).a > 0.5;\n\
             let next = select(f32(n == 3.0), f32(n == 2.0 || n == 3.0), alive);\n\
             let fresh = max(next, step(0.98, seed.r * rate));\n\
             let glow = out_at(pos_uv(c.pos * 0.99)).rgb * 0.9 + cam_at(pos_uv(c.pos)).rgb * 0.1;\n\
             out = vec4f(max(glow, vec3f(fresh)), fresh);",
        )));
        let doc = PatchDoc {
            nodes: vec![
                node("noise", "noise_field"),
                node("v", "video_in"),
                life,
                node("b", "texture_blur"),
                node("ts", "texture_sample"),
                node("o", "output"),
            ],
            edges: vec![
                edge("noise", "out", "life", "seed"),
                edge("v", "tex", "life", "cam"),
                edge("life", "out", "b", "tex"),
                edge("b", "tex", "ts", "tex"),
                edge("ts", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let prog = compile(&doc).unwrap();
        validate_wgsl("code texture", &prog.wgsl);
        validate_wgsl("code texture preview", &prog.preview_wgsl);
        let at = |id: &str| doc.nodes.iter().position(|n| n.id == id).unwrap();
        let (l, b) = (at("life"), at("b"));
        let entries: Vec<&str> = prog.grid_passes.iter().map(|p| p.entry.as_str()).collect();
        assert_eq!(
            entries,
            [format!("grid_{l}_0"), format!("grid_{l}_1"), format!("grid_{b}_0"), format!("grid_{b}_1")]
        );
        assert_eq!(prog.grid_passes[0].cells, 128 * 128);
        // Blur samples the Code node's region; the body reads the second.
        let region = crate::abi::GRID_REGION_CELLS;
        assert!(prog.wgsl.contains(&format!("grid_at({region}u, 128u, uv)")), "the last frame");
        assert!(prog.wgsl.contains("grid_at(0u, 128u, uv"), "Blur reads the Code node's texture");
        assert!(prog.preview_cells.iter().any(|c| c.node == l), "the Code node gets a thumbnail");
    }

    /// A Code node's texture is the size its output port says, and a knob
    /// that happens to be named `resolution` has nothing to do with it.
    #[test]
    fn a_code_node_texture_is_the_size_its_port_says() {
        for res in code::TEXTURE_RESOLUTIONS {
            let mut def = code_def(&[("resolution", Shape::Scalar)], &[("out", Shape::Texture)], "out = out_cell(1, 0);");
            def.outputs[0].resolution = res;
            let mut n = node("n", code::KIND);
            n.code = Some(Box::new(def));
            n.params.insert("resolution".into(), 2.0);
            let doc = PatchDoc {
                nodes: vec![n, node("ts", "texture_sample"), node("o", "output")],
                edges: vec![edge("n", "out", "ts", "tex"), edge("ts", "out", "o", "in")],
                ..Default::default()
            };
            let prog = compile(&doc).unwrap();
            validate_wgsl(&format!("code texture {res}"), &prog.wgsl);
            assert!(prog.grid_passes.iter().all(|p| p.cells == res * res), "{res}: {:?}", prog.grid_passes);
            let region = crate::abi::GRID_REGION_CELLS;
            assert!(prog.wgsl.contains(&format!("grid_at({region}u, {res}u, uv)")), "{res}: the last frame");
            assert!(prog.wgsl.contains(&format!("n0_k % {res}u")), "{res}: a neighbour cell");
            assert!(prog.wgsl.contains(&format!("grid_at(0u, {res}u, uv")), "{res}: Texture sample reads it");
        }
    }

    /// A patch of plain fields stays one dispatch.
    #[test]
    fn a_patch_without_rendered_textures_has_no_grid_pass() {
        let doc = PatchDoc {
            nodes: vec![node("p", "plasma"), node("o", "output")],
            edges: vec![edge("p", "out", "o", "in")],
            ..Default::default()
        };
        let prog = compile(&doc).unwrap();
        assert!(prog.grid_passes.is_empty());
        assert_eq!(prog.grid_bytes, 0);
    }

    #[test]
    fn too_many_rendered_textures_are_refused() {
        let mut nodes = vec![node("p", "plasma"), node("r", "render_texture")];
        let mut edges = vec![edge("p", "out", "r", "in")];
        let mut from = "r".to_string();
        for k in 0..8 {
            let id = format!("b{k}");
            nodes.push(node(&id, "texture_blur"));
            edges.push(edge(&from, "tex", &id, "tex"));
            from = id;
        }
        nodes.extend([node("ts", "texture_sample"), node("o", "output")]);
        edges.extend([edge(&from, "tex", "ts", "tex"), edge("ts", "out", "o", "in")]);
        let doc = PatchDoc {
            nodes,
            edges,
            ..Default::default()
        };
        let err = compile(&doc).unwrap_err();
        assert!(err.contains("too many textures"), "{err}");
    }

    /// Render to texture renders at grid cells, so LED data must be
    /// resampled first, as into a Transform.
    #[test]
    fn led_data_into_render_to_texture_needs_a_resample() {
        let mut leds = node("leds", "patch_in");
        leds.params.insert("shape".into(), 4.0);
        let doc = PatchDoc {
            nodes: vec![
                leds,
                node("r", "render_texture"),
                node("ts", "texture_sample"),
                node("o", "output"),
            ],
            edges: vec![
                edge("leds", "out", "r", "in"),
                edge("r", "tex", "ts", "tex"),
                edge("ts", "out", "o", "in"),
            ],
            ..Default::default()
        };
        let errs = validate::validate(&doc).unwrap_err();
        assert!(
            matches!(errs[..], [validate::PatchError::LedSampled { .. }]),
            "{errs:?}"
        );
    }
}
