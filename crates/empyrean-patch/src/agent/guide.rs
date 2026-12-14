//! The guide to making patterns, written for an AI agent (and readable by a
//! person): what the gate is, the document format, the wire shapes, the
//! workflow, the Code node, and a reference for every node type. Generated
//! from the patch core itself (registry, shapes, Code reference, limits), so
//! it describes exactly the build it ships with.

use crate::code::{MAX_CODE_BYTES, MAX_CODE_PORTS};
use crate::reference::{FieldRef, Reference};
use crate::registry::{self, Group, NodeType, ParamDef, ParamKind, When};
use crate::{MAX_PATCH_EDGES, MAX_PATCH_NODES, PATCH_FORMAT, Shape};
use serde::Deserialize;

/// What changes from one host to the next.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct GuideOptions {
    /// How the reader reaches the tools, in one paragraph of markdown (the
    /// playground: WebMCP and `window.empyrean`; the CLI: its MCP server).
    pub access: Option<String>,
    /// Where the playground is, for links.
    pub playground: Option<String>,
    /// Leave out the node reference (for a short overview).
    pub brief: bool,
}

/// One line about a node type: what an agent needs to pick one.
pub fn node_summary(t: &NodeType) -> serde_json::Value {
    let ports = |ports: &[registry::PortDef]| {
        ports
            .iter()
            .map(|p| format!("{}:{}", p.name, shape_id(p.shape)))
            .collect::<Vec<_>>()
    };
    serde_json::json!({
        "kind": t.id,
        "label": t.label,
        "category": t.category.id(),
        "group": t.group.id(),
        "description": t.description,
        "inputs": ports(t.inputs),
        "outputs": ports(t.outputs),
        "params": t.params.iter().map(|p| p.name).collect::<Vec<_>>(),
    })
}

fn shape_id(s: Shape) -> String {
    match serde_json::to_value(s) {
        Ok(serde_json::Value::String(id)) => id,
        _ => unreachable!("a shape serializes as its id"),
    }
}

/// Shader lib functions a body must not call (`finish` writes the frame
/// buffer) or has no use for (the noise's own internals).
const INTERNAL_HELPERS: &[&str] = &["finish", "mod289v3", "mod289v4", "permute4", "taylor_inv_sqrt4"];

/// The first sentence of a doc comment (they run to paragraphs).
fn first_sentence(doc: &str) -> String {
    let doc = doc.trim();
    let chars: Vec<(usize, char)> = doc.char_indices().collect();
    let end = chars.iter().enumerate().skip(1).find_map(|(k, &(i, c))| {
        let next = chars.get(k + 1).map(|&(_, n)| n);
        (matches!(c, '.' | '!' | '?') && next.is_none_or(char::is_whitespace)).then_some(i + c.len_utf8())
    });
    doc[..end.unwrap_or(doc.len())].split_whitespace().collect::<Vec<_>>().join(" ")
}

fn range(p: &ParamDef) -> String {
    match p.kind {
        ParamKind::Select(options) => options
            .iter()
            .enumerate()
            .map(|(i, label)| format!("{i} = {label}"))
            .collect::<Vec<_>>()
            .join(", "),
        ParamKind::Number => format!("{} … {}", p.min, p.max),
    }
}

/// "(only when `mode` is Walk)": which modes of `t` a port or param belongs to.
fn mode_note(t: &NodeType, when: Option<When>) -> String {
    let Some(w) = when else {
        return String::new();
    };
    let options: &[&str] = match t.params.iter().find(|q| q.name == w.param).map(|q| q.kind) {
        Some(ParamKind::Select(options)) => options,
        _ => &[],
    };
    let names: Vec<String> = w
        .values
        .iter()
        .map(|&v| options.get(v as usize).map_or_else(|| v.to_string(), |s| s.to_string()))
        .collect();
    format!("(only when `{}` is {})", w.param, names.join(" or "))
}

fn node_reference(t: &NodeType) -> String {
    let mut lines = vec![format!("### `{}` — {}", t.id, t.label), String::new()];
    if !t.description.is_empty() {
        lines.push(t.description.into());
        lines.push(String::new());
    }
    for (title, ports) in [("Inputs:", t.inputs), ("Outputs:", t.outputs)] {
        if ports.is_empty() {
            continue;
        }
        lines.push(title.into());
        for p in ports {
            let about = if p.description.is_empty() { String::new() } else { format!(" — {}", p.description) };
            let line = format!("- `{}` ({}){about} {}", p.name, shape_id(p.shape), mode_note(t, p.when));
            lines.push(line.trim_end().into());
        }
        lines.push(String::new());
    }
    if !t.params.is_empty() {
        lines.push("| Param | Range | Default | |".into());
        lines.push("| --- | --- | --- | --- |".into());
        for p in t.params {
            let notes = [
                p.description.to_string(),
                if matches!(p.kind, ParamKind::Select(_)) { "(select; not wirable)".into() } else { String::new() },
                if p.integrate { "(a rate: integrated over time)".into() } else { String::new() },
                mode_note(t, p.when),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            lines.push(format!(
                "| `{}` | {} | {} | {} |",
                p.name,
                range(p),
                p.default,
                notes.replace('|', "\\|")
            ));
        }
        lines.push(String::new());
    }
    lines.join("\n")
}

/// The patch document example, laid out as a person would.
const EXAMPLE: &str = r#"{
  "format": 5,
  "id": "",
  "name": "Slow rainbow",
  "description": "A rainbow that turns slowly, brighter on the beat.",
  "nodes": [
    { "id": "aud", "kind": "audio", "name": "", "params": {}, "pos": [0, 0] },
    {
      "id": "bow",
      "kind": "rainbow",
      "name": "",
      "params": { "speed": 0.2, "turns": 1 },
      "pos": [0, 0]
    },
    { "id": "out", "kind": "output", "name": "", "params": {}, "pos": [0, 0] }
  ],
  "edges": [
    { "from": { "node": "aud", "port": "level" }, "to": { "node": "bow", "port": "brightness" } },
    { "from": { "node": "bow", "port": "out" }, "to": { "node": "out", "port": "in" } }
  ],
  "exposed": [{ "node": "bow", "param": "turns", "label": "Turns" }]
}"#;

/// A Code node example.
const CODE_EXAMPLE: &str = r#"{
  "id": "swirl",
  "kind": "code",
  "name": "Swirl",
  "params": { "twist": 1 },
  "pos": [0, 0],
  "code": {
    "inputs": [{ "name": "twist", "shape": "scalar", "min": 0, "max": 4, "default": 1 }],
    "outputs": [{ "name": "out", "shape": "field_color", "min": 0, "max": 1, "default": 0 }],
    "body": "let hue = fract(c.theta / TAU + c.r01 * twist + G.time * 0.05);\nout = vec4f(hsv2rgb(hue, 0.9, 1.0), 1.0);"
  }
}"#;

/// The guide, as markdown.
pub fn agent_guide(options: &GuideOptions) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut add = |lines: &[&str]| out.extend(lines.iter().map(|s| s.to_string()));

    add(&[
        "# Making patterns for the Empyrean Gate",
        "",
        "The Empyrean Gate is a ring of light hung over a dance floor: 64 spokes of 378 LEDs each \
         (24,192 lights), arranged radially between an inner and an outer ring. A *pattern* is a \
         **patch**: a graph of nodes whose wires carry numbers, events and whole fields of color, ending \
         in one Output node whose input is the picture on the gate. The gate compiles a patch into a \
         single GPU shader that runs once per LED every frame; the playground runs the very same \
         compiler and shader in the browser, so a patch looks there as it will on the gate.",
        "",
    ]);
    if let Some(access) = &options.access {
        add(&["## How you reach the tools", "", access, ""]);
    }

    add(&[
        "## Workflow",
        "",
        "1. Read this guide; skim the node types (`list_node_types`) and the presets (`list_presets`).",
        "2. Start from a preset close to the idea (`open_preset`, or `get_preset` to read one), or write a patch from scratch.",
        "3. Apply it (`set_patch`, or small changes to the open patch with `edit_patch`). A patch without the open patch's \
         `id` opens as a new one; one with it (from `get_patch`) replaces it. A patch that does not validate is *not* \
         applied; the errors say why.",
        "4. Look at it (`snapshot`: several frames over time, as pictures and numbers). Patterns move: look at more than one frame.",
        "5. Refine, look again. Name it and describe it (`edit_patch` with `set_info`).",
        "6. Hand it over: a link (`share_link`) opens it in anyone's playground. Sending it to the crew is the person's",
        "   decision: they press **Submit** in the playground themselves. Never try to submit on their behalf.",
        "",
        "The person may be editing the same patch in the editor while you work; `get_patch` before an edit if time has passed.",
        "Every change you make is one undo step in their editor.",
        "",
    ]);

    let format_line = format!("- `format`: {PATCH_FORMAT} (current). Older documents are upgraded on the way in.");
    let limits_line = format!("- Limits: at most {MAX_PATCH_NODES} nodes and {MAX_PATCH_EDGES} edges.");
    add(&[
        "## The patch document",
        "",
        "A patch is JSON (the same file the gate saves and opens). Minimal example:",
        "",
        "```json",
        EXAMPLE,
        "```",
        "",
        &format_line,
        "- `id`: leave empty for a new patch; the store assigns one.",
        "- `nodes[]`: `id` (unique in the patch, short: `bow`, `n3`), `kind` (a node type), `name` (a label, may be empty), \
         `params` (knob values by param name; missing ones take the default), `pos` (canvas position; \
         all `[0, 0]` or `arrange: true` lays the graph out for you), `collapsed: true` to show it minimized \
         in the editor (looks only), and on a Blend `layers` (1..8, default 1): layer k > 1 adds the input \
         `over{k}`, the select `mode{k}` and the knob `opacity{k}`, each applied in turn on top of the layers \
         below. Stack several pictures in one Blend rather than chaining Blends.",
        "- `edges[]`: `{ from: { node, port }, to: { node, port } }`, from an output port to an input port. \
         An input takes one wire.",
        "- `exposed[]`: knobs promoted to the gate's Control surface (phones on the dance floor can play them). \
         An exposed number knob can also `drift` (0..1): while nobody plays it, the gate's autopilot walks it \
         slowly around its set value (a rate never stalls or reverses; a whole-number param steps), so the \
         patch keeps evolving for hours. Give a patch meant to run unattended two to four drifting knobs, \
         and an `autopilot` node on its Blend layer opacities to bring layers in and out one at a time.",
        "- A Still image or Clip node carries its picture in `media` (a data URL); a Sub-patch node its document in `sub`; \
         a Code node its ports and body in `code`.",
        &limits_line,
        "",
        "**Every Number param is also an input port of the same name** (shape `scalar`): wire a scalar into it and the \
         wire drives it; unwired, the knob value is used. Select params (a list of options, by index) are not wirable. \
         Params marked *a rate* are speeds: the gate integrates them over time, so changing one never makes the picture jump.",
        "",
        "A patch has one `output` node (at most one; without it nothing shows), and the picture is what reaches its `in`.",
        "",
        "A `debug` node is for people looking inside a patch: wire any output into its `in` and the editor shows that \
         wire live, large. It changes nothing on the gate and costs nothing there, so a patch may keep them; its \
         `live` select (1) also shows it on the gate's Live tab during a show.",
        "",
        "**Blocks.** A patch used as a Sub-patch can take and hand on more than a picture: each `patch_in` node inside \
         it is an input port of the Sub-patch, and each `patch_out` an output port, named by that node's `id` (its \
         `name` is only the label). Their `shape` select (0 colour field, 1 grey field, 2 number, 3 event, 4 colour \
         LEDs, 5 grey LEDs) sets what the port carries. Inside, wire from a `patch_in`'s `out` and into a \
         `patch_out`'s `in`; outside, wire to and from the Sub-patch's ports by those ids. An unwired `patch_in` hands \
         on its `default` (number or grey), black or no events, so the patch also runs on its own. A block with \
         `patch_out`s needs no `output`.",
        "",
    ]);

    add(&["## Wire shapes", ""]);
    for s in Shape::ALL {
        let line = format!("- **`{}`** ({}): {}", shape_id(s), s.label(), s.description());
        add(&[&line]);
    }
    add(&[
        "",
        "A wire connects ports of the same shape, plus two automatic adapters: `scalar` → `field_scalar` (a constant \
         field) and `field_scalar` → `field_color` (grayscale). An `any` port (a `debug` node's `in`) takes every wire.",
        "",
        "**Two domains.** Fields live on the *plane* (`field_*`: defined at every position, so Transform can move them) \
         or on the *LEDs* (`led_*`: defined only at the gate's physical LEDs, such as `random_field`, or a Code node \
         that reads `c.spoke` or `c.i`). A node fed LED data hands on LED data, and a field input takes either. The one \
         exception is an input that reads its source at other positions: Transform's `in`, `render_texture`'s `in`, a \
         Code node's input whose `x_at` the body calls, or any field input of a Code node that renders a texture. LED \
         data can't go there; put a `resample` node in between, which turns it into a plane \
         picture (the nearest LED, or a blend of the four around).",
        "",
    ]);

    add(&[
        "## Inputs the gate provides",
        "",
        "Music drives most patterns. On the gate, `audio` follows the sound system and `dj_link` the DJ's decks \
         (Pioneer PRO DJ LINK). In the playground (and in `snapshot`) a simulated DJ set stands in for both: two \
         decks at 122 BPM mixing a crate of tracks, with rekordbox phrases (intro, up, chorus, down, outro, verse, \
         bridge), fill-ins, loops, hot-cue jumps and crossfades, every `dj_link` output and event moving as the gate \
         would read them, and a synthetic groove on `audio` that follows the set (a breakdown drops the kick; the \
         visitor's microphone can replace it). Off the gate's network `dj_link.active` is 0 and the rest reads 0 \
         (`mix` holds 0.5): fall back to `audio` there. `dj_link.bass` / `mid` / `treble` are rekordbox's 3-band \
         analysis of the sounding track at its playhead (not the mixer's EQ); a gate with no audio interface feeds \
         them to `audio`'s bands too. Taps and strokes on the gate's \
         touch screens arrive through `effects_in` / `touch_dabs` (render them with `render_effects` / `render_points` \
         and blend them over the picture, as most presets do, so people can play with the pattern).",
        "",
    ]);

    let code = crate::reference::reference();
    let ports_line = format!(
        "- Port names: letters, digits and `_`, starting with a letter, no `__`, not ending in `_at`. At most \
         {MAX_CODE_PORTS} ports each way; the body at most {MAX_CODE_BYTES} bytes."
    );
    add(&[
        "## The Code node",
        "",
        "When no node does what you want, write it: a `code` node declares its own ports and a body in **WGSL**.",
        "",
        "```json",
        CODE_EXAMPLE,
        "```",
        "",
        "- **Two tiers, chosen by the ports.** With a field output it runs on the GPU once per LED: every output must be \
         a field, and no input may be an event. With one `texture` output it runs on the GPU once per texture cell \
         (below). With only scalar and event ports it runs on the CPU once per frame. Anything else is refused.",
        "- **Assign outputs, don't return them:** `out = …;`. Outputs start at zero; unassigned ones stay so.",
        "- A scalar input is a knob as well (its `min`/`max`/`default`; its value in the node's `params`).",
        &ports_line,
        "- Errors (parse, shader compile) are reported against your body's own lines: `validate_patch`, or `set_patch`'s `runtimeError`.",
        "",
        "**GPU tier** (a field output): the body is pasted into a WGSL function for one LED. `c` is this LED (`Ctx`, \
         below). A field input `x` is the upstream field at this LED (`f32` for `field_scalar`, `vec4f` for \
         `field_color`); `x_at(ctx)` samples it anywhere else (warps, offsets, blurs), which LED data can't feed. \
         A body that reads `c.spoke` or `c.i` keys on the physical LED, so its outputs are LED data; key on \
         `led_cell(c)` (the nearest LED to the position) instead to stay on the plane. A `field_color` output is a \
         `vec4f`: RGB plus coverage in `.a` (how much it covers what is under it when blended). `G` (globals) and \
         `AUDIO[0]` (the music: `level`, `bass`, `mid`, `treble`, `onset`, `beat_phase`, `bpm`) are readable; \
         `return` is not allowed.",
        "",
        "**Texture output** (one `texture` output, nothing beside it): the body renders a square picture, run once \
         per cell, 128 × 128 unless the port says `resolution: 64` or `256` (cells a side: a cellular automaton's \
         cells are these, and 256 costs four times the runs of 128). `c` is the cell's centre (`c.pos`, `c.rn`, \
         `c.theta`, `c.r01`; `c.spoke` and `c.i` are refused), the output is the cell's RGBA, and `out_at(uv)` \
         (bilinear) and `out_cell(dx, dy)` (a neighbouring cell, exactly) read the texture as it was last frame, \
         transparent at first and outside: cellular automata, \
         reaction-diffusion, feedback (`out` stands for the output's name). Field inputs are read at the cells, so \
         LED data needs a `resample` first; a `texture` input `x` is its colour at the cell, `x_at(uv)` anywhere. \
         `pos_uv(c.pos)` is the cell's uv. Show it through `texture_sample` (or `texture_blur`, `texture_trails`).",
        "",
        "**CPU tier** (scalar/event ports only): a WGSL subset, interpreted: `let`/`var`, assignment, `if`/`else`, \
         `for`/`while`/`loop`, `break`/`continue`/`return`; values are `f32` or `bool` only (no vectors, no \
         `const`, `fn`, `struct` or `switch`). An event input reads true on the frame it fires; set an event output \
         true to fire it. `dt` is seconds since the last frame, `state.<name>` keeps a number across frames. Every \
         loop is bounded (10,000 steps a frame), so a body can never hang the gate.",
        "",
    ]);
    for line in code_lines(&code) {
        add(&[&line]);
    }

    add(&[
        "## Making it look good on the gate",
        "",
        "- The ring is seen from below, in the dark, at a distance: bold shapes, motion and contrast read; fine detail \
         smaller than a few LEDs does not. The spokes are far apart at the outer edge and close at the inner.",
        "- Leave some dark. A ring that is fully lit all the time flattens the room.",
        "- Let the music move it (audio level, bass, onsets, the beat phase) rather than only time.",
        "- Keep effects and strokes blended on top, so dancers can still play the gate.",
        "",
    ]);

    if let Some(playground) = &options.playground {
        let line = format!(
            "A link opens a patch in anyone's playground: `{playground}#patch=<data>`, where `<data>` is the \
             patch JSON percent-encoded (`encodeURIComponent`), or `z` followed by the JSON deflate-raw compressed and \
             base64url-encoded (shorter; what `share_link` makes). The patch opens as a new entry in the visitor's own \
             library; nothing is sent anywhere."
        );
        add(&["## Links", "", &line, ""]);
    }

    if !options.brief {
        add(&["## Node reference", ""]);
        for group in Group::ALL {
            let types: Vec<&NodeType> = registry::TYPES.iter().filter(|t| t.group == group).collect();
            if types.is_empty() {
                continue;
            }
            let title = format!("## {}", group.label());
            let blurb = format!("{}.", group.blurb());
            add(&[&title, "", &blurb, ""]);
            for t in types {
                let reference = node_reference(t);
                add(&[&reference]);
            }
        }
    }

    let text = out.join("\n");
    // Collapse runs of blank lines, as the sections above leave some.
    let mut collapsed = String::with_capacity(text.len());
    let mut newlines = 0;
    for c in text.chars() {
        if c == '\n' {
            newlines += 1;
            if newlines > 2 {
                continue;
            }
        } else {
            newlines = 0;
        }
        collapsed.push(c);
    }
    format!("{}\n", collapsed.trim_end())
}

/// The Code node's reference: `c`, `G`, `AUDIO[0]`, the constants and the
/// helpers, from the shader lib and the interpreter.
fn code_lines(code: &Reference) -> Vec<String> {
    let fields = |name: Option<&str>| -> Vec<&FieldRef> {
        code.structs
            .iter()
            .find(|s| Some(s.name.as_str()) == name)
            .map(|s| s.fields.iter().filter(|f| !f.name.starts_with('_')).collect())
            .unwrap_or_default()
    };
    let field_line = |prefix: &str, f: &FieldRef| {
        let doc = if f.doc.is_empty() { String::new() } else { format!(" — {}", f.doc) };
        format!("- `{prefix}{}`: {}{doc}", f.name, f.r#type)
    };
    let mut out = Vec::new();
    let ctx = fields(Some("Ctx"));
    if !ctx.is_empty() {
        out.push("`c: Ctx`, this LED:".into());
        out.push(String::new());
        out.extend(ctx.iter().map(|f| field_line("c.", f)));
        out.push(String::new());
    }
    let globals = fields(code.globals.iter().find(|g| g.name == "G").map(|g| g.r#type.as_str()));
    if !globals.is_empty() {
        out.push("`G`, the frame's globals (read-only; many are the engine's own bookkeeping):".into());
        out.push(String::new());
        out.extend(globals.iter().map(|f| field_line("G.", f)));
        out.push(String::new());
    }
    let audio = fields(Some("AudioU"));
    if !audio.is_empty() {
        out.push("`AUDIO[0]`, the first audio source (in the playground, the groove or the microphone):".into());
        out.push(String::new());
        out.extend(audio.iter().map(|f| field_line("AUDIO[0].", f)));
        out.push(String::new());
    }
    let consts: Vec<String> = code
        .globals
        .iter()
        .filter(|g| g.name == "PI" || g.name == "TAU")
        .map(|g| format!("`{}`", g.name))
        .collect();
    if !consts.is_empty() {
        out.push(format!("Constants: {}.", consts.join(", ")));
        out.push(String::new());
    }
    let fn_line = |f: &crate::reference::FnRef| {
        let doc = if f.doc.is_empty() { String::new() } else { format!(" — {}", first_sentence(&f.doc)) };
        format!("- `{}`{doc}", f.signature)
    };
    let helpers: Vec<String> =
        code.helpers.iter().filter(|f| !INTERNAL_HELPERS.contains(&f.name.as_str())).map(fn_line).collect();
    if !helpers.is_empty() {
        out.push("Helper functions (GPU tier):".into());
        out.push(String::new());
        out.extend(helpers);
        out.push(String::new());
    }
    if !code.cpu_builtins.is_empty() {
        out.push("Builtins on the CPU tier:".into());
        out.push(String::new());
        out.extend(code.cpu_builtins.iter().map(fn_line));
        out.push(String::new());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_every_node_type_and_shape() {
        let guide = agent_guide(&GuideOptions {
            playground: Some("https://example.org/playground".into()),
            ..Default::default()
        });
        for t in registry::TYPES {
            assert!(guide.contains(&format!("### `{}`", t.id)), "{}", t.id);
        }
        for s in Shape::ALL {
            assert!(guide.contains(&format!("**`{}`**", shape_id(s))));
        }
        assert!(guide.contains("## The Code node"));
        assert!(guide.contains("`c.theta`"));
        assert!(guide.contains("hsv2rgb"));
        assert!(!guide.contains("`finish("));
        assert!(guide.contains("#patch="));
        assert!(!guide.contains("\n\n\n"));
        // f32 knob ranges read as written, not as their f64 widening.
        assert!(!guide.contains("000000"), "a range or default printed with f32 noise");
    }

    #[test]
    fn its_examples_are_patches_the_core_accepts() {
        let mut doc: crate::PatchDoc = serde_json::from_str(EXAMPLE).unwrap();
        crate::migrate::migrate(&mut doc);
        crate::codegen::compile(&doc).unwrap();
        let code: crate::NodeInst = serde_json::from_str(CODE_EXAMPLE).unwrap();
        doc.nodes = vec![code, doc.nodes.pop().unwrap()];
        doc.edges = vec![crate::Edge {
            from: crate::PortRef { node: "swirl".into(), port: "out".into() },
            to: crate::PortRef { node: "out".into(), port: "in".into() },
        }];
        doc.exposed.clear();
        crate::codegen::compile(&doc).unwrap();
    }

    #[test]
    fn brief_leaves_the_node_reference_out() {
        let guide = agent_guide(&GuideOptions { brief: true, ..Default::default() });
        assert!(!guide.contains("## Node reference"));
    }

    #[test]
    fn first_sentences() {
        assert_eq!(first_sentence("  Mix a and b.\n More here. "), "Mix a and b.");
        assert_eq!(first_sentence("v1.5 is a version. Yes."), "v1.5 is a version.");
        assert_eq!(first_sentence("No end"), "No end");
    }
}
