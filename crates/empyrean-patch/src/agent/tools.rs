//! The agent API's tools as definitions: names, titles, descriptions and
//! JSON-Schema inputs an agent reads. Every host offers the ones it can run
//! under these names: the playground over WebMCP and the command line over
//! MCP (patch-web `agent/tools.ts`, which reads them from the wasm build),
//! and the gate to its own agents. So a tool means the same thing wherever
//! an agent meets it.

use super::ops::OP_NAMES;
use crate::registry::Group;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize)]
pub struct ToolDef {
    pub name: &'static str,
    pub title: &'static str,
    pub description: String,
    /// JSON Schema of the input (always an object).
    pub input_schema: Value,
    /// Changes nothing.
    pub read_only: bool,
}

/// Said of every tool that applies a patch.
pub const APPLY_NOTE: &str = "A patch that does not validate is not applied: the result lists the errors. ok:false \
     with a runtimeError means it was applied but could not render (e.g. a Code node's shader error). The change is \
     one undo step in the person's editor.";

fn patch_schema() -> Value {
    json!({
        "type": "object",
        "description": "A patch document: { format, id, name, description, nodes: [{ id, kind, name, params, pos }], \
            edges: [{ from: { node, port }, to: { node, port } }], exposed: [] }. See get_guide.",
    })
}

fn port_schema() -> Value {
    json!({
        "description": "A port: \"node.port\" or { node, port }.",
        "anyOf": [
            { "type": "string" },
            {
                "type": "object",
                "properties": { "node": { "type": "string" }, "port": { "type": "string" } },
                "required": ["node", "port"],
            },
        ],
    })
}

/// The `edit_patch` operations' schema.
pub fn ops_schema() -> Value {
    json!({
        "type": "array",
        "description": "Operations, applied in order: \
            add_node { kind, id?, name?, params?, code?, sub?, layers?, pos? }; \
            remove_node { node }; \
            set_layers { node, layers } (a Blend's layer count, 1..8; fewer drops the top layers and their wires); \
            set_params { node, params: { name: number | null } } (null = back to the default); \
            set_code { node, code: { inputs?, outputs?, body? } } (Code nodes); \
            rename_node { node, name }; \
            connect { from, to } (replaces what was wired into `to`); \
            disconnect { to, from? }; \
            set_info { name?, description? } (the patch's own); \
            expose { node, param, label?, drift? } (drift 0..1: how far a number knob wanders on its own while \
            nobody plays it) / unexpose { node, param }.",
        "items": {
            "type": "object",
            "required": ["op"],
            "properties": {
                "op": { "enum": OP_NAMES },
                "node": { "type": "string", "description": "A node's id in the patch." },
                "id": { "type": "string" },
                "kind": { "type": "string" },
                "name": { "type": "string" },
                "description": { "type": "string" },
                "params": { "type": "object", "additionalProperties": { "type": ["number", "null"] } },
                "code": { "type": "object" },
                "sub": { "type": "object" },
                "layers": { "type": "integer", "minimum": 1, "maximum": 8 },
                "pos": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                "from": port_schema(),
                "to": port_schema(),
                "param": { "type": "string" },
                "label": { "type": "string" },
                "drift": { "type": "number", "minimum": 0, "maximum": 1 },
            },
        },
    })
}

fn tool(name: &'static str, title: &'static str, description: String, input_schema: Value, read_only: bool) -> ToolDef {
    ToolDef { name, title, description, input_schema, read_only }
}

/// Every shared tool, in the order hosts list them. A host offers
/// `snapshot` only where something renders and `share_link` only where
/// there is a playground to link to.
pub fn tools() -> Vec<ToolDef> {
    let groups: Vec<&str> = Group::ALL.iter().map(|g| g.id()).collect();
    vec![
        tool(
            "get_guide",
            "Read the guide",
            "How to make patterns for the Empyrean Gate (a 64-spoke ring of 24,192 LEDs): the patch format, wire \
             shapes, workflow, the Code node, and a reference for every node type. Read this first. `brief` leaves \
             out the node reference."
                .into(),
            json!({ "type": "object", "properties": { "brief": { "type": "boolean" } } }),
            true,
        ),
        tool(
            "list_node_types",
            "List node types",
            format!(
                "Every node type in brief: kind, label, palette group, category, what it does, its ports (name:shape) \
                 and param names. Optionally only one palette group ({}) or one category (input, scalar, generator, \
                 field, combine, texture, code, sink).",
                groups.join(", ")
            ),
            json!({ "type": "object", "properties": { "group": { "type": "string" }, "category": { "type": "string" } } }),
            true,
        ),
        tool(
            "describe_node_types",
            "Describe node types",
            "Full definitions of the given node kinds: ports, params with ranges and defaults, descriptions.".into(),
            json!({
                "type": "object",
                "properties": { "kinds": { "type": "array", "items": { "type": "string" } } },
                "required": ["kinds"],
            }),
            true,
        ),
        tool(
            "list_presets",
            "List presets",
            "The built-in patches (good starting points): name, description, node count.".into(),
            json!({ "type": "object", "properties": {} }),
            true,
        ),
        tool(
            "get_preset",
            "Read a preset",
            "A built-in patch's document, to learn from or start from.".into(),
            json!({ "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] }),
            true,
        ),
        tool(
            "open_preset",
            "Open a preset",
            "Open a copy of a built-in patch as a new patch, and run it.".into(),
            json!({ "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] }),
            false,
        ),
        tool(
            "get_patch",
            "Read the open patch",
            "The patch open right now. Pictures (Still image / Clip media) are left out as `kept:<n> bytes` unless \
             include_media; send them back unchanged and they are kept."
                .into(),
            json!({ "type": "object", "properties": { "include_media": { "type": "boolean" } } }),
            true,
        ),
        tool(
            "validate_patch",
            "Validate a patch",
            "Check a patch document without applying it: [] when it can run, else the reasons.".into(),
            json!({ "type": "object", "properties": { "patch": patch_schema() }, "required": ["patch"] }),
            true,
        ),
        tool(
            "set_patch",
            "Set the patch",
            format!(
                "Apply a patch document and run it. It replaces the open patch when it has the open patch's id (read \
                 it with get_patch, change it, send it back); otherwise it opens as a new patch in the library, so the \
                 person's work is never overwritten. as_new forces a new patch. arrange lays the graph out (also done \
                 when every pos is [0, 0] or missing). {APPLY_NOTE}"
            ),
            json!({
                "type": "object",
                "properties": { "patch": patch_schema(), "as_new": { "type": "boolean" }, "arrange": { "type": "boolean" } },
                "required": ["patch"],
            }),
            false,
        ),
        tool(
            "edit_patch",
            "Edit the open patch",
            format!("Change the open patch with small operations instead of resending it. {APPLY_NOTE}"),
            json!({
                "type": "object",
                "properties": { "ops": ops_schema(), "arrange": { "type": "boolean" } },
                "required": ["ops"],
            }),
            false,
        ),
        tool(
            "snapshot",
            "Look at the patch",
            "Pictures of the running patch over patch time, with numbers per frame (share lit, brightness, main \
             colors, brightness by ring band and by sector). frames 1–16 (default 4), interval seconds between them \
             (default 0.5), warmup seconds before the first, restart to start the patch afresh (repeatable \
             results), size px per frame (default 384), sheet false for one picture per frame."
                .into(),
            json!({
                "type": "object",
                "properties": {
                    "frames": { "type": "integer", "minimum": 1, "maximum": 16 },
                    "interval": { "type": "number", "minimum": 0 },
                    "warmup": { "type": "number", "minimum": 0 },
                    "restart": { "type": "boolean" },
                    "size": { "type": "integer", "minimum": 64, "maximum": 1024 },
                    "sheet": { "type": "boolean" },
                },
            }),
            true,
        ),
        tool(
            "share_link",
            "Make a link",
            "A link that opens the open patch (or the given one) in anyone's playground, as a new patch in their \
             own library. Give it to the person; nothing is sent anywhere."
                .into(),
            json!({ "type": "object", "properties": { "patch": patch_schema() } }),
            true,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_an_object_schema_and_a_real_description() {
        let tools = tools();
        let mut names: Vec<&str> = tools.iter().map(|t| t.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), tools.len(), "tool names are unique");
        for t in &tools {
            assert!(t.description.len() > 20, "{}", t.name);
            assert_eq!(t.input_schema["type"], "object", "{}", t.name);
        }
    }
}
