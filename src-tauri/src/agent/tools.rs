//! The tools a gate agent works with: the shared patch tools (definitions
//! from `empyrean_patch::agent::tools`, so they read the same as in the
//! playground and the command line), run here on the gate's patch library
//! and engine, plus the gate's own: `list_patches`, `open_patch` and
//! `put_on_air`. `share_link` is the playground's, not offered here.
//!
//! Everything a tool touches goes through `Host`, so the tools are tested on
//! a library in a temp folder with no engine.

use super::model::BoxFuture;
use crate::patch::PatchDoc;
use crate::patch::store::PatchSummary;
use empyrean_patch::agent::{arrange, flash, guide, media, ops, stats, tools as shared};
use serde_json::{Value, json};

/// One frame of what the gate shows.
pub struct Frame {
    /// Seconds after the first frame.
    pub t: f32,
    pub rgb: Vec<u8>,
}

/// What the tools need from the gate.
pub trait Host: Send + Sync {
    fn patches(&self) -> Vec<PatchSummary>;
    fn load(&self, id: &str) -> Result<PatchDoc, String>;
    /// Store `doc` in the library (an empty id gets one). When it is the
    /// patch on air the gate rebuilds it live; resolves with the build's
    /// error, if it failed.
    fn save<'a>(&'a self, doc: &'a mut PatchDoc) -> BoxFuture<'a, Result<Option<String>, String>>;
    fn on_air(&self) -> Option<String>;
    /// Put a stored patch on air; resolves once the engine has built it
    /// (or with why it could not).
    fn put_on_air<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Spokes, pixels per spoke, inner radius over outer.
    fn geometry(&self) -> (usize, usize, f32);
    /// `frames` frames of the output, `interval` seconds apart, the first
    /// after `warmup` seconds.
    fn capture(&self, frames: usize, interval: f32, warmup: f32) -> BoxFuture<'_, Result<Vec<Frame>, String>>;
    /// Build `doc` on the Ready bus and run it there, off-air, for
    /// `seconds`: every frame it rendered, or why it did not build or run.
    fn audition<'a>(&'a self, doc: &'a PatchDoc, seconds: f32) -> BoxFuture<'a, Result<Vec<Frame>, String>>;
}

/// How long a patch runs off-air before it may go on: long enough to see
/// it flash, short enough to keep the crew waiting no more than a moment.
pub const AUDITION_SECS: f32 = 1.5;

/// A tool's answer, as `tool_result` content.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub content: Vec<Value>,
    pub is_error: bool,
}

fn text(value: impl Into<TextOrJson>) -> Output {
    let text = match value.into() {
        TextOrJson::Text(s) => s,
        TextOrJson::Json(v) => serde_json::to_string_pretty(&v).unwrap_or_default(),
    };
    Output { content: vec![json!({ "type": "text", "text": text })], is_error: false }
}

fn error(message: impl Into<String>) -> Output {
    Output { content: vec![json!({ "type": "text", "text": message.into() })], is_error: true }
}

enum TextOrJson {
    Text(String),
    Json(Value),
}
impl From<String> for TextOrJson {
    fn from(s: String) -> Self {
        TextOrJson::Text(s)
    }
}
impl From<&str> for TextOrJson {
    fn from(s: &str) -> Self {
        TextOrJson::Text(s.into())
    }
}
impl From<Value> for TextOrJson {
    fn from(v: Value) -> Self {
        TextOrJson::Json(v)
    }
}

/// How an agent reaches the tools on the gate (the guide's "How you reach
/// the tools").
const ACCESS: &str = "You are the gate's own agent, working for the crew running it, during a show or setting one \
up. Your tools work on the gate's patch library and on what the gate shows. The patch on air is what is on the gate \
right now: a change to it shows within a second or two (it rebuilds live, keeping its timers), so make each change \
deliberately. `list_patches` lists the library (which one is on air); `open_patch` opens one to work on; \
`put_on_air` puts the open patch on the gate. `snapshot` looks at what the gate shows, so it shows your patch only \
once it is on air. There is no playground here: do not offer links; `share_link` and Submit are not available.";

/// The guide, as the gate's agents read it.
pub fn gate_guide() -> String {
    guide::agent_guide(&guide::GuideOptions { access: Some(ACCESS.into()), playground: None, brief: false })
}

fn gate_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "list_patches",
            "description": "The gate's patch library: id, name, description, node count and node kinds of each, \
                and which one is on air and which one you have open.",
            "input_schema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "open_patch",
            "description": "Open a patch from the library to work on, by id (from list_patches) or exact name. \
                get_patch then reads it and edit_patch changes it. Opening it does not put it on air.",
            "input_schema": {
                "type": "object",
                "properties": { "id": { "type": "string" }, "name": { "type": "string" } },
            },
        }),
        json!({
            "name": "put_on_air",
            "description": "Put the open patch on the gate, through the gate's crossfade. It must build; when it \
                does not, the result says why and what was on air stays on air.",
            "input_schema": { "type": "object", "properties": {} },
        }),
    ]
}

/// The tools the gate offers, in the API's shape.
pub fn definitions() -> Vec<Value> {
    shared::tools()
        .into_iter()
        .filter(|t| t.name != "share_link")
        .map(|t| {
            let description = if t.name == "snapshot" {
                format!("{} On the gate this looks at what is on air (restart is ignored: the show runs on).", t.description)
            } else {
                t.description.replace(" The change is one undo step in the person's editor.", "")
            };
            json!({ "name": t.name, "description": description, "input_schema": t.input_schema })
        })
        .chain(gate_tools())
        .collect()
}

/// One agent's tools and the patch it has open.
pub struct Toolbox<H: Host> {
    pub host: H,
    open: Option<PatchDoc>,
}

fn num(input: &Value, key: &str) -> Option<f64> {
    input.get(key).and_then(Value::as_f64).filter(|v| v.is_finite())
}

fn as_patch(v: &Value) -> Result<PatchDoc, String> {
    let v = match v {
        Value::String(s) => serde_json::from_str(s).map_err(|e| format!("patch is not JSON: {e}"))?,
        other => other.clone(),
    };
    if !v.is_object() {
        return Err("patch must be a patch document (an object)".into());
    }
    serde_json::from_value(v).map_err(|e| format!("not a patch: {e}"))
}

impl<H: Host> Toolbox<H> {
    pub fn new(host: H) -> Self {
        Self { host, open: None }
    }

    /// The patch open in this toolbox.
    pub fn open(&self) -> Option<&PatchDoc> {
        self.open.as_ref()
    }

    /// Open a patch without a tool call (a new session starts on the patch
    /// on air).
    pub fn set_open(&mut self, doc: PatchDoc) {
        self.open = Some(doc);
    }

    /// Run one tool. A failure is an error result the agent can read and
    /// act on, never a panic or a dropped call.
    pub async fn call(&mut self, name: &str, input: &Value) -> Output {
        match self.dispatch(name, input).await {
            Ok(out) => out,
            Err(message) => error(message),
        }
    }

    async fn dispatch(&mut self, name: &str, input: &Value) -> Result<Output, String> {
        let str_of = |key: &str| input.get(key).and_then(Value::as_str);
        Ok(match name {
            "get_guide" => text(if input["brief"] == true {
                guide::agent_guide(&guide::GuideOptions { access: Some(ACCESS.into()), playground: None, brief: true })
            } else {
                gate_guide()
            }),
            "list_node_types" => {
                let filter = str_of("group").or_else(|| str_of("category"));
                let all: Vec<Value> = empyrean_patch::registry::TYPES
                    .iter()
                    .map(guide::node_summary)
                    .filter(|s| filter.is_none_or(|f| s["group"] == f || s["category"] == f))
                    .collect();
                text(Value::Array(all))
            }
            "describe_node_types" => {
                let kinds = input["kinds"].as_array().ok_or("kinds must be a list of node kinds")?;
                let palette = empyrean_patch::registry::palette_json();
                let all = palette.as_array().cloned().unwrap_or_default();
                let mut out = Vec::new();
                for k in kinds {
                    let k = k.as_str().unwrap_or_default();
                    let t = all.iter().find(|t| t["id"] == k).ok_or_else(|| format!("no node type \"{k}\""))?;
                    out.push(t.clone());
                }
                text(Value::Array(out))
            }
            "list_presets" => text(Value::Array(
                empyrean_patch::presets::presets()
                    .iter()
                    .map(|p| json!({ "name": p.name, "description": p.description, "nodes": p.nodes.len() }))
                    .collect(),
            )),
            "get_preset" => text(serde_json::to_value(preset(str_of("name").unwrap_or_default())?).unwrap_or_default()),
            "open_preset" => {
                let mut doc = preset(str_of("name").unwrap_or_default())?;
                doc.id.clear();
                self.apply(doc, true, false).await?
            }
            "get_patch" => match &self.open {
                None => text("No patch is open. Open one (open_patch, open_preset) or set one (set_patch)."),
                Some(doc) => {
                    let doc = if input["include_media"] == true { doc.clone() } else { media::without_media(doc) };
                    text(serde_json::to_value(doc).unwrap_or_default())
                }
            },
            "validate_patch" => {
                let mut doc = as_patch(&input["patch"])?;
                empyrean_patch::migrate::migrate(&mut doc);
                text(json!(empyrean_patch::validate::check(&doc)))
            }
            "set_patch" => {
                let doc = as_patch(&input["patch"])?;
                let same = !doc.id.is_empty() && self.open.as_ref().is_some_and(|o| o.id == doc.id);
                let as_new = input["as_new"] == true || !same;
                self.apply(doc, as_new, input["arrange"] == true).await?
            }
            "edit_patch" => {
                let open = self.open.as_ref().ok_or("No patch is open. Open one (open_patch, open_preset) or set one (set_patch).")?;
                let next = ops::apply_ops(open, &input["ops"])?;
                self.apply(next, false, input["arrange"] == true).await?
            }
            "snapshot" => self.snapshot(input).await?,
            "list_patches" => {
                let on_air = self.host.on_air();
                let open = self.open.as_ref().map(|d| d.id.clone());
                let list: Vec<Value> = self
                    .host
                    .patches()
                    .into_iter()
                    .map(|p| {
                        let mut v = json!({
                            "id": p.id, "name": p.name, "description": p.description,
                            "nodes": p.nodes, "kinds": p.kinds,
                        });
                        if on_air.as_deref() == Some(p.id.as_str()) {
                            v["on_air"] = json!(true);
                        }
                        if open.as_deref() == Some(p.id.as_str()) {
                            v["open"] = json!(true);
                        }
                        v
                    })
                    .collect();
                text(Value::Array(list))
            }
            "open_patch" => {
                let id = match (str_of("id"), str_of("name")) {
                    (Some(id), _) if !id.is_empty() => id.to_string(),
                    (_, Some(name)) => {
                        let all = self.host.patches();
                        let hit = all.iter().find(|p| p.name.eq_ignore_ascii_case(name)).ok_or_else(|| {
                            format!("no patch named \"{name}\" (list_patches lists them)")
                        })?;
                        hit.id.clone()
                    }
                    _ => return Err("give the patch's id or name".into()),
                };
                let doc = self.host.load(&id)?;
                let out = json!({ "id": doc.id, "name": doc.name, "nodes": doc.nodes.len(),
                    "on_air": self.host.on_air().as_deref() == Some(doc.id.as_str()) });
                self.open = Some(doc);
                text(out)
            }
            "put_on_air" => {
                let open = self.open.as_ref().ok_or("No patch is open: open or make one first.")?;
                let id = open.id.clone();
                if self.host.on_air().as_deref() != Some(id.as_str()) {
                    self.checked(open).await?;
                    self.host.put_on_air(&id).await?;
                }
                text(json!({ "ok": true, "on_air": id }))
            }
            other => return Err(format!("no tool \"{other}\"")),
        })
    }

    /// Apply `doc` (see `set_patch`): fill it in as the loaders do, put its
    /// pictures back, lay it out if asked, upgrade and check it, then store
    /// it. Nothing changes when it does not check out.
    async fn apply(&mut self, doc: PatchDoc, as_new: bool, arrange_it: bool) -> Result<Output, String> {
        let mut next = media::restore_media(&doc, self.open.as_ref());
        if arrange_it || next.nodes.iter().all(|n| n.pos == [0.0, 0.0]) {
            next = arrange::arranged(&next);
        }
        empyrean_patch::migrate::migrate(&mut next);
        let errors = empyrean_patch::validate::check(&next);
        if !errors.is_empty() {
            return Ok(text(json!({ "ok": false, "errors": errors, "runtimeError": null, "id": null })));
        }
        if as_new {
            next.id.clear();
        } else if let Some(open) = &self.open {
            next.id = open.id.clone();
        }
        // A change to the patch on air shows at once: it runs off-air first.
        if !next.id.is_empty()
            && self.host.on_air().as_deref() == Some(next.id.as_str())
            && let Err(why) = self.checked(&next).await
        {
            return Ok(text(json!({ "ok": false, "errors": [why], "runtimeError": null, "id": null })));
        }
        let runtime_error = self.host.save(&mut next).await?;
        let id = next.id.clone();
        self.open = Some(next);
        Ok(text(json!({
            "ok": runtime_error.is_none(),
            "errors": [],
            "runtimeError": runtime_error,
            "id": id,
        })))
    }

    /// Run `doc` off-air and check it is safe to show: it builds, it renders,
    /// and it does not flash too fast (`flash::check`).
    async fn checked(&self, doc: &PatchDoc) -> Result<(), String> {
        let frames = self
            .host
            .audition(doc, AUDITION_SECS)
            .await
            .map_err(|e| format!("it did not run off-air, so it did not go on: {e}"))?;
        if frames.len() < 10 {
            return Err(format!(
                "only {} frames came back from the off-air run, too few to check it; nothing changed",
                frames.len()
            ));
        }
        let refs: Vec<(f32, &[u8])> = frames.iter().map(|f| (f.t, f.rgb.as_slice())).collect();
        let report = flash::check(&refs);
        if report.ok { Ok(()) } else { Err(format!("not put on: {}", report.reason())) }
    }

    async fn snapshot(&self, input: &Value) -> Result<Output, String> {
        let frames = num(input, "frames").unwrap_or(4.0).clamp(1.0, 16.0) as usize;
        let interval = num(input, "interval").unwrap_or(0.5).clamp(0.0, 10.0) as f32;
        let warmup = num(input, "warmup").unwrap_or(0.0).clamp(0.0, 10.0) as f32;
        let size = num(input, "size").unwrap_or(384.0).clamp(64.0, 1024.0) as usize;
        let sheet = input["sheet"] != false;
        let (spokes, pixels, inner) = self.host.geometry();
        let on_air = self.host.on_air();
        // The open patch off air is looked at on the Ready bus.
        let off_air = self.open.as_ref().filter(|o| on_air.as_deref() != Some(o.id.as_str()));
        let shots = match off_air {
            Some(doc) => {
                let run = warmup + interval * (frames - 1) as f32 + 0.05;
                let all = self.host.audition(doc, run).await?;
                pick(all, frames, interval, warmup)
            }
            None => self.host.capture(frames, interval, warmup).await?,
        };
        if shots.is_empty() {
            return Err("no frames came from the engine".into());
        }
        let numbers: Vec<Value> = shots
            .iter()
            .map(|f| json!({ "t": (f.t * 100.0).round() / 100.0, "stats": stats::frame_stats(&f.rgb, spokes, pixels) }))
            .collect();
        let rgbs: Vec<&[u8]> = shots.iter().map(|f| f.rgb.as_slice()).collect();
        let cols = (shots.len() as f64).sqrt().ceil() as usize;
        let pictures: Vec<Vec<u8>> = if sheet && shots.len() > 1 {
            let (img, width) = crate::report::ring_sheet(&rgbs, spokes, pixels, inner, size, cols);
            vec![crate::report::png_bytes(&img, width).map_err(|e| e.to_string())?]
        } else {
            rgbs.iter()
                .map(|rgb| {
                    let (img, width) = crate::report::ring_sheet(&[rgb], spokes, pixels, inner, size, 1);
                    crate::report::png_bytes(&img, width).map_err(|e| e.to_string())
                })
                .collect::<Result<_, _>>()?
        };
        let times = shots.iter().map(|f| format!("t={:.2}s", f.t)).collect::<Vec<_>>().join(", ");
        let layout = if sheet && shots.len() > 1 {
            format!("One picture of {} frames ({times}), {cols} per row, left to right then down.", shots.len())
        } else if shots.len() > 1 {
            format!("{} pictures, one per frame ({times}).", shots.len())
        } else {
            format!("One frame ({times}).")
        };
        let what = match (&on_air, &self.open) {
            (_, Some(_)) if off_air.is_some() => "the open patch, run off-air on the Ready bus".to_string(),
            (Some(_), Some(_)) => "the open patch, on air".to_string(),
            (Some(air), None) => format!("the patch on air ({air})"),
            (None, _) => "the gate's output (no patch is on air)".to_string(),
        };
        let summary = json!({
            "showing": what,
            "layout": format!("{layout} Laid out as the gate's own operator preview draws it (spoke 0 at the bottom, \
                counter-clockwise); each picture {size} px square."),
            "frames": numbers,
        });
        use base64::Engine as _;
        let mut content = vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&summary).unwrap_or_default() })];
        content.extend(pictures.into_iter().map(|png| {
            json!({ "type": "image", "source": {
                "type": "base64", "media_type": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode(png),
            } })
        }));
        Ok(Output { content, is_error: false })
    }
}

/// From a run's every frame, the ones nearest `warmup + n * interval`.
fn pick(all: Vec<Frame>, frames: usize, interval: f32, warmup: f32) -> Vec<Frame> {
    let mut out = Vec::with_capacity(frames);
    let mut all = all.into_iter().peekable();
    for n in 0..frames {
        let due = warmup + interval * n as f32;
        let mut best = None;
        while let Some(f) = all.next_if(|f| f.t <= due + 1e-3) {
            best = Some(f);
        }
        if let Some(f) = best.or_else(|| all.next()) {
            out.push(Frame { t: f.t - warmup, rgb: f.rgb });
        }
    }
    out
}

fn preset(name: &str) -> Result<PatchDoc, String> {
    let all = empyrean_patch::presets::presets();
    all.iter().find(|p| p.name.eq_ignore_ascii_case(name)).cloned().ok_or_else(|| {
        format!("no preset \"{name}\" (presets: {})", all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::path::PathBuf;

    /// A library in a temp folder; "on air" is a field; frames are a solid color.
    pub struct TempHost {
        pub dir: PathBuf,
        pub on_air: Mutex<Option<String>>,
        /// What an audition does: frames of this gray level over time
        /// (default steady), or this error.
        pub audition: Mutex<Result<fn(f32) -> u8, String>>,
        pub auditions: Mutex<usize>,
    }

    impl TempHost {
        pub fn new() -> Self {
            Self {
                dir: std::env::temp_dir().join(format!("empyrean-agent-{}", uuid::Uuid::new_v4())),
                on_air: Mutex::new(None),
                audition: Mutex::new(Ok(|_| 200)),
                auditions: Mutex::new(0),
            }
        }
    }

    impl Drop for TempHost {
        fn drop(&mut self) {
            for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
            let _ = std::fs::remove_dir(&self.dir);
        }
    }

    impl Host for TempHost {
        fn patches(&self) -> Vec<PatchSummary> {
            crate::patch::store::list(&self.dir)
        }
        fn load(&self, id: &str) -> Result<PatchDoc, String> {
            crate::patch::store::load(&self.dir, id)
        }
        fn save<'a>(&'a self, doc: &'a mut PatchDoc) -> BoxFuture<'a, Result<Option<String>, String>> {
            Box::pin(async move { crate::patch::store::save(&self.dir, doc).map(|_| None) })
        }
        fn on_air(&self) -> Option<String> {
            self.on_air.lock().clone()
        }
        fn put_on_air<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let doc = self.load(id)?;
                crate::patch::codegen::compile(&doc)?;
                *self.on_air.lock() = Some(id.to_string());
                Ok(())
            })
        }
        fn geometry(&self) -> (usize, usize, f32) {
            (8, 16, 0.3)
        }
        fn audition<'a>(&'a self, doc: &'a PatchDoc, seconds: f32) -> BoxFuture<'a, Result<Vec<Frame>, String>> {
            Box::pin(async move {
                *self.auditions.lock() += 1;
                crate::patch::codegen::compile(doc)?;
                let level = self.audition.lock().clone()?;
                let n = (seconds * 60.0) as usize;
                Ok((0..n)
                    .map(|i| {
                        let t = i as f32 / 60.0;
                        Frame { t, rgb: [level(t); 3].repeat(8 * 16) }
                    })
                    .collect())
            })
        }
        fn capture(&self, frames: usize, interval: f32, _warmup: f32) -> BoxFuture<'_, Result<Vec<Frame>, String>> {
            Box::pin(async move {
                Ok((0..frames).map(|i| Frame { t: i as f32 * interval, rgb: [255u8, 0, 0].repeat(8 * 16) }).collect())
            })
        }
    }

    fn result(out: &Output) -> Value {
        assert!(!out.is_error, "{out:?}");
        serde_json::from_str(out.content[0]["text"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn open_a_preset_edit_it_and_put_it_on_air() {
        let mut tools = Toolbox::new(TempHost::new());
        let name = empyrean_patch::presets::presets()[0].name.clone();
        let opened = result(&tools.call("open_preset", &json!({ "name": name })).await);
        assert_eq!(opened["ok"], true, "{opened}");
        let id = opened["id"].as_str().unwrap().to_string();
        assert!(!id.is_empty());
        assert_eq!(tools.host.patches().len(), 1, "it is in the library");

        let edited = result(&tools.call("edit_patch", &json!({ "ops": [{ "op": "set_info", "name": "Agent's" }] })).await);
        assert_eq!(edited["id"], id.as_str(), "an edit keeps the patch's id");
        assert_eq!(tools.host.load(&id).unwrap().name, "Agent's");

        let aired = result(&tools.call("put_on_air", &json!({})).await);
        assert_eq!(aired["on_air"], id.as_str());
        let listed = result(&tools.call("list_patches", &json!({})).await);
        assert_eq!(listed[0]["on_air"], true);
        assert_eq!(listed[0]["open"], true);
    }

    #[tokio::test]
    async fn a_patch_that_does_not_check_out_changes_nothing() {
        let mut tools = Toolbox::new(TempHost::new());
        let bad = json!({ "name": "Bad", "nodes": [{ "id": "a", "kind": "no_such_kind" }], "edges": [] });
        let out = result(&tools.call("set_patch", &json!({ "patch": bad })).await);
        assert_eq!(out["ok"], false);
        assert!(!out["errors"].as_array().unwrap().is_empty());
        assert!(tools.host.patches().is_empty());
        assert!(tools.open().is_none());
    }

    #[tokio::test]
    async fn a_patch_from_elsewhere_opens_as_new_never_over_the_open_one() {
        let mut tools = Toolbox::new(TempHost::new());
        let name = empyrean_patch::presets::presets()[0].name.clone();
        let first = result(&tools.call("open_preset", &json!({ "name": name })).await);
        let mut other = empyrean_patch::presets::presets()[0].clone();
        other.id = "someone-elses".into();
        let second = result(&tools.call("set_patch", &json!({ "patch": other })).await);
        assert_ne!(first["id"], second["id"]);
        assert_eq!(tools.host.patches().len(), 2);
    }

    #[tokio::test]
    async fn mistakes_come_back_as_errors_the_agent_can_read() {
        let mut tools = Toolbox::new(TempHost::new());
        let out = tools.call("edit_patch", &json!({ "ops": [] })).await;
        assert!(out.is_error);
        assert!(out.content[0]["text"].as_str().unwrap().contains("No patch is open"));
        assert!(tools.call("no_such_tool", &json!({})).await.is_error);
        assert!(tools.call("get_preset", &json!({ "name": "nope" })).await.is_error);
    }

    #[tokio::test]
    async fn a_snapshot_is_numbers_and_one_png() {
        let tools = Toolbox::new(TempHost::new());
        let out = tools.snapshot(&json!({ "frames": 3, "size": 64 })).await.unwrap();
        let summary: Value = serde_json::from_str(out.content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(summary["frames"].as_array().unwrap().len(), 3);
        assert_eq!(summary["frames"][0]["stats"]["colors"][0]["name"], "red");
        assert_eq!(out.content.len(), 2, "one contact sheet");
        assert_eq!(out.content[1]["source"]["media_type"], "image/png");
    }

    /// Open a preset, put it on air (one audition), and return its id.
    async fn on_air(tools: &mut Toolbox<TempHost>) -> String {
        let name = empyrean_patch::presets::presets()[0].name.clone();
        let id = result(&tools.call("open_preset", &json!({ "name": name })).await)["id"].as_str().unwrap().to_string();
        result(&tools.call("put_on_air", &json!({})).await);
        id
    }

    #[tokio::test]
    async fn a_flashing_change_never_reaches_the_patch_on_air() {
        let mut tools = Toolbox::new(TempHost::new());
        let id = on_air(&mut tools).await;
        *tools.host.audition.lock() = Ok(|t| if (t * 10.0).fract() < 0.5 { 255 } else { 0 });
        let out = result(&tools.call("edit_patch", &json!({ "ops": [{ "op": "set_info", "name": "Strobe" }] })).await);
        assert_eq!(out["ok"], false);
        assert!(out["errors"][0].as_str().unwrap().contains("flashes too fast"), "{out}");
        assert_ne!(tools.host.load(&id).unwrap().name, "Strobe", "the library copy is untouched");
    }

    #[tokio::test]
    async fn a_change_that_does_not_run_off_air_never_reaches_air() {
        let mut tools = Toolbox::new(TempHost::new());
        let id = on_air(&mut tools).await;
        *tools.host.audition.lock() = Err("patch pipeline failed: boom".into());
        let out = result(&tools.call("edit_patch", &json!({ "ops": [{ "op": "set_info", "name": "Broken" }] })).await);
        assert_eq!(out["ok"], false);
        assert!(out["errors"][0].as_str().unwrap().contains("boom"));
        assert_ne!(tools.host.load(&id).unwrap().name, "Broken");

        // Nor does a new patch that fails off-air go on.
        let name = empyrean_patch::presets::presets()[1].name.clone();
        result(&tools.call("open_preset", &json!({ "name": name })).await);
        assert!(tools.call("put_on_air", &json!({})).await.is_error);
        assert_eq!(tools.host.on_air().as_deref(), Some(id.as_str()));
    }

    #[tokio::test]
    async fn only_what_goes_on_air_is_auditioned() {
        let mut tools = Toolbox::new(TempHost::new());
        let name = empyrean_patch::presets::presets()[0].name.clone();
        result(&tools.call("open_preset", &json!({ "name": name })).await);
        result(&tools.call("edit_patch", &json!({ "ops": [{ "op": "set_info", "name": "Off air" }] })).await);
        assert_eq!(*tools.host.auditions.lock(), 0, "library edits run nothing");
        result(&tools.call("put_on_air", &json!({})).await);
        result(&tools.call("edit_patch", &json!({ "ops": [{ "op": "set_info", "name": "On air" }] })).await);
        assert_eq!(*tools.host.auditions.lock(), 2);
    }

    #[test]
    fn picking_frames_takes_the_nearest_before_each_time() {
        let all: Vec<Frame> = (0..60).map(|i| Frame { t: i as f32 / 60.0, rgb: vec![] }).collect();
        let picked = pick(all, 3, 0.25, 0.1);
        let times: Vec<f32> = picked.iter().map(|f| (f.t * 100.0).round() / 100.0).collect();
        assert_eq!(times, [0.0, 0.25, 0.5]);
    }

    #[test]
    fn the_gate_offers_every_shared_tool_but_the_link() {
        let defs = definitions();
        let names: Vec<&str> = defs.iter().map(|d| d["name"].as_str().unwrap()).collect();
        assert!(!names.contains(&"share_link"));
        for name in ["get_guide", "edit_patch", "snapshot", "list_patches", "open_patch", "put_on_air"] {
            assert!(names.contains(&name), "{name}");
        }
        assert!(defs.iter().all(|d| d["input_schema"]["type"] == "object"));
        assert!(gate_guide().contains("gate's own agent"));
    }
}
