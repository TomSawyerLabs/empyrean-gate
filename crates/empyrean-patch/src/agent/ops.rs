//! Small edits to a patch, for an agent that should not have to resend the
//! whole document to turn one knob: a list of operations applied in order to
//! a copy. Each operation checks what it refers to and fails with a message
//! that says which one failed and why; whether the result can run is
//! [`crate::validate`]'s, as for any document.
//!
//! Operations arrive as JSON (from a tool call), so they are read from
//! [`Value`]s here rather than through serde: an agent's mistake gets a
//! message about that operation, not a deserializer's.

use crate::code::CodeDef;
use crate::{Edge, ExposedParam, NodeInst, PatchDoc, PortRef};
use serde_json::{Map, Value};

/// Every operation, in the order the tool's description lists them.
pub const OP_NAMES: [&str; 11] = [
    "add_node",
    "remove_node",
    "set_layers",
    "set_params",
    "set_code",
    "rename_node",
    "connect",
    "disconnect",
    "set_info",
    "expose",
    "unexpose",
];

/// `doc` with `ops` (a JSON list of operations) applied; `doc` is not
/// changed. Fails with `op <n> (<name>): <reason>` on the first operation
/// that cannot apply. Laying the graph out is the host's (see
/// [`super::arrange`]).
pub fn apply_ops(doc: &PatchDoc, ops: &Value) -> Result<PatchDoc, String> {
    let ops = ops.as_array().ok_or("ops must be a list of operations")?;
    let mut next = doc.clone();
    let mut added = 0;
    for (i, op) in ops.iter().enumerate() {
        apply_one(&mut next, op, &mut added).map_err(|e| {
            let name = match op.get("op") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "?".into(),
            };
            format!("op {i} ({name}): {e}")
        })?;
    }
    Ok(next)
}

/// A port as `{ node, port }` or as the string `"node.port"`.
fn port(v: Option<&Value>, what: &str) -> Result<PortRef, String> {
    match v {
        Some(Value::String(s)) => match s.rfind('.') {
            Some(dot) if dot > 0 && dot < s.len() - 1 => Ok(PortRef {
                node: s[..dot].into(),
                port: s[dot + 1..].into(),
            }),
            _ => Err(format!("{what} \"{s}\" is not \"node.port\"")),
        },
        Some(Value::Object(o)) => match (o.get("node"), o.get("port")) {
            (Some(Value::String(node)), Some(Value::String(port))) => Ok(PortRef {
                node: node.clone(),
                port: port.clone(),
            }),
            _ => Err(format!("{what} must be \"node.port\" or {{ node, port }}")),
        },
        _ => Err(format!("{what} must be \"node.port\" or {{ node, port }}")),
    }
}

fn node_index(doc: &PatchDoc, id: &str) -> Result<usize, String> {
    doc.nodes.iter().position(|n| n.id == id).ok_or_else(|| {
        let ids: Vec<&str> = doc.nodes.iter().map(|n| n.id.as_str()).collect();
        let ids = if ids.is_empty() { "none".to_string() } else { ids.join(", ") };
        format!("no node \"{id}\" (nodes: {ids})")
    })
}

/// A string field: absent is `None`; anything but a string is an error.
fn string<'a>(o: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match o.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

/// A string field the operation needs.
fn required<'a>(o: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    string(o, key)?.ok_or_else(|| format!("needs {key}"))
}

/// A layer count as the core takes it: a whole number from 1 to 8.
fn layers(v: &Value) -> Result<u32, String> {
    match v.as_f64() {
        Some(n) if n.fract() == 0.0 && (1.0..=crate::registry::MAX_LAYERS as f64).contains(&n) => Ok(n as u32),
        _ => Err("layers must be a whole number from 1 to 8".into()),
    }
}

fn free_id(doc: &PatchDoc) -> String {
    (doc.nodes.len() + 1..)
        .map(|k| format!("n{k}"))
        .find(|id| doc.nodes.iter().all(|n| &n.id != id))
        .expect("an unused id")
}

/// Where a new node goes when no position is given: a column right of
/// everything, one row further down per node added in the same edit.
fn placement(doc: &PatchDoc, added: usize) -> [f32; 2] {
    if doc.nodes.is_empty() {
        return [40.0, 40.0];
    }
    let right = doc.nodes.iter().map(|n| n.pos[0]).fold(f32::MIN, f32::max);
    let top = doc.nodes.iter().map(|n| n.pos[1]).fold(f32::MAX, f32::min);
    [right + 260.0, top + added as f32 * 140.0]
}

/// Knob values: finite numbers by name.
fn params(v: Option<&Value>) -> Result<Vec<(String, Option<f32>)>, String> {
    let Some(Value::Object(o)) = v else {
        return Err("needs params".into());
    };
    o.iter()
        .map(|(k, v)| match v {
            Value::Null => Ok((k.clone(), None)),
            Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Ok((k.clone(), n.as_f64().map(|x| x as f32))),
            _ => Err(format!("param \"{k}\" must be a finite number or null")),
        })
        .collect()
}

/// A layered kind's names that end in a number past `count` (`over3`,
/// `opacity3` with two layers left): its only names ending in a number are
/// its layer copies.
fn past_layer(name: &str, count: u32) -> bool {
    let digits = name.bytes().rev().take_while(u8::is_ascii_digit).count();
    let (stem, k) = name.split_at(name.len() - digits);
    digits > 0
        && !stem.is_empty()
        && stem.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_')
        && k.parse::<u64>().is_ok_and(|k| k > count as u64)
}

fn apply_one(doc: &mut PatchDoc, op: &Value, added: &mut usize) -> Result<(), String> {
    let o = op.as_object().ok_or_else(unknown)?;
    match o.get("op").and_then(Value::as_str).unwrap_or("") {
        "add_node" => {
            let kind = string(o, "kind")?.filter(|k| !k.is_empty()).ok_or("needs a kind")?;
            let id = match string(o, "id")? {
                Some(id) => id.to_string(),
                None => free_id(doc),
            };
            if doc.nodes.iter().any(|n| n.id == id) {
                return Err(format!("a node \"{id}\" already exists"));
            }
            let mut node = NodeInst {
                id,
                kind: kind.into(),
                name: string(o, "name")?.unwrap_or("").into(),
                ..Default::default()
            };
            if o.contains_key("params") {
                for (k, v) in params(o.get("params"))? {
                    if let Some(v) = v {
                        node.params.insert(k, v);
                    }
                }
            }
            node.pos = match o.get("pos") {
                None | Some(Value::Null) => {
                    let at = placement(doc, *added);
                    *added += 1;
                    at
                }
                Some(v) => match v.as_array().map(|a| a.iter().map(Value::as_f64).collect::<Vec<_>>()) {
                    Some(xy) if xy.len() == 2 && xy.iter().all(Option::is_some) => {
                        [xy[0].unwrap() as f32, xy[1].unwrap() as f32]
                    }
                    _ => return Err("pos must be [x, y]".into()),
                },
            };
            if let Some(code) = o.get("code").filter(|v| !v.is_null()) {
                let code: CodeDef =
                    serde_json::from_value(code.clone()).map_err(|e| format!("code is not a Code node's code: {e}"))?;
                node.code = Some(Box::new(code));
            }
            if let Some(sub) = o.get("sub").filter(|v| !v.is_null()) {
                let sub: PatchDoc = serde_json::from_value(sub.clone()).map_err(|e| format!("sub is not a patch: {e}"))?;
                node.sub = Some(Box::new(sub));
            }
            if let Some(n) = o.get("layers").filter(|v| !v.is_null()) {
                node.layers = layers(n)?;
            }
            doc.nodes.push(node);
        }
        "set_layers" => {
            let i = node_index(doc, required(o, "node")?)?;
            let count = layers(o.get("layers").unwrap_or(&Value::Null))?;
            let id = doc.nodes[i].id.clone();
            doc.edges.retain(|e| !(e.to.node == id && past_layer(&e.to.port, count)));
            doc.nodes[i].params.retain(|k, _| !past_layer(k, count));
            doc.exposed.retain(|x| !(x.node == id && past_layer(&x.param, count)));
            doc.nodes[i].layers = if count > 1 { count } else { 0 };
        }
        "remove_node" => {
            let id = required(o, "node")?.to_string();
            node_index(doc, &id)?;
            doc.nodes.retain(|n| n.id != id);
            doc.edges.retain(|e| e.from.node != id && e.to.node != id);
            doc.exposed.retain(|x| x.node != id);
        }
        "set_params" => {
            let i = node_index(doc, required(o, "node")?)?;
            for (k, v) in params(o.get("params"))? {
                match v {
                    Some(v) => {
                        doc.nodes[i].params.insert(k, v);
                    }
                    None => {
                        doc.nodes[i].params.remove(&k);
                    }
                }
            }
        }
        "set_code" => {
            let i = node_index(doc, required(o, "node")?)?;
            let n = &mut doc.nodes[i];
            let Some(code) = n.code.as_deref() else {
                return Err(format!("\"{}\" is a {} node, not a Code node", n.id, n.kind));
            };
            let Some(Value::Object(change)) = o.get("code") else {
                return Err("needs code".into());
            };
            let mut merged = serde_json::to_value(code).expect("code serializes");
            for (k, v) in change {
                merged[k] = v.clone();
            }
            let code: CodeDef = serde_json::from_value(merged).map_err(|e| format!("code: {e}"))?;
            n.code = Some(Box::new(code));
        }
        "rename_node" => {
            let i = node_index(doc, required(o, "node")?)?;
            doc.nodes[i].name = string(o, "name")?.unwrap_or("").into();
        }
        "connect" => {
            let from = port(o.get("from"), "from")?;
            let to = port(o.get("to"), "to")?;
            node_index(doc, &from.node)?;
            node_index(doc, &to.node)?;
            // An input takes one wire: a new one replaces what was there.
            doc.edges.retain(|e| !(e.to.node == to.node && e.to.port == to.port));
            doc.edges.push(Edge { from, to });
        }
        "disconnect" => {
            let to = port(o.get("to"), "to")?;
            let from = match o.get("from") {
                None | Some(Value::Null) => None,
                v => Some(port(v, "from")?),
            };
            let before = doc.edges.len();
            doc.edges.retain(|e| {
                !(e.to.node == to.node
                    && e.to.port == to.port
                    && from.as_ref().is_none_or(|f| e.from.node == f.node && e.from.port == f.port))
            });
            if doc.edges.len() == before {
                return Err(format!("nothing is wired into {}.{}", to.node, to.port));
            }
        }
        "set_info" => {
            if let Some(name) = string(o, "name")? {
                doc.name = name.into();
            }
            if let Some(description) = string(o, "description")? {
                doc.description = description.into();
            }
        }
        "expose" => {
            let node = required(o, "node")?.to_string();
            let param = required(o, "param")?.to_string();
            node_index(doc, &node)?;
            let drift = match o.get("drift") {
                None | Some(Value::Null) => 0.0,
                Some(v) => v.as_f64().ok_or("drift is 0..1")?,
            };
            if !(0.0..=1.0).contains(&drift) {
                return Err("drift is 0..1".into());
            }
            let label = string(o, "label")?.unwrap_or(&param).to_string();
            doc.exposed.retain(|x| !(x.node == node && x.param == param));
            doc.exposed.push(ExposedParam {
                node,
                param,
                label,
                drift: drift as f32,
            });
        }
        "unexpose" => {
            let node = required(o, "node")?;
            let param = required(o, "param")?;
            doc.exposed.retain(|x| !(x.node == node && x.param == param));
        }
        _ => return Err(unknown()),
    }
    Ok(())
}

fn unknown() -> String {
    format!("unknown op (one of: {})", OP_NAMES.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc() -> PatchDoc {
        serde_json::from_value(json!({
            "format": 5,
            "id": "p1",
            "name": "Test",
            "nodes": [
                { "id": "bow", "kind": "rainbow", "params": { "speed": 0.5 }, "pos": [0, 0] },
                { "id": "out", "kind": "output", "pos": [300, 0] },
            ],
            "edges": [{ "from": { "node": "bow", "port": "out" }, "to": { "node": "out", "port": "in" } }],
            "exposed": [{ "node": "bow", "param": "speed", "label": "Speed" }],
        }))
        .unwrap()
    }

    fn apply(ops: Value) -> Result<PatchDoc, String> {
        apply_ops(&doc(), &ops)
    }

    #[test]
    fn errors_name_the_operation_and_what_was_wrong() {
        let err = |ops| apply(ops).unwrap_err();
        assert_eq!(
            err(json!([{ "op": "set_params", "node": "nope", "params": {} }])),
            "op 0 (set_params): no node \"nope\" (nodes: bow, out)"
        );
        assert_eq!(
            err(json!([{ "op": "connect", "from": "bow", "to": "out.in" }])),
            "op 0 (connect): from \"bow\" is not \"node.port\""
        );
        assert!(err(json!([{ "op": "fly" }])).starts_with("op 0 (fly): unknown op"));
        assert!(err(json!([{ "op": "set_code", "node": "bow", "code": { "body": "" } }])).contains("not a Code node"));
        assert_eq!(err(json!({ "op": "set_info" })), "ops must be a list of operations");
    }

    #[test]
    fn adds_a_node_and_wires_it_in_replacing_what_fed_that_input() {
        let next = apply(json!([
            { "op": "add_node", "kind": "sparkle", "id": "spark" },
            { "op": "add_node", "kind": "blend" },
            { "op": "connect", "from": "bow.out", "to": { "node": "n4", "port": "base" } },
            { "op": "connect", "from": "spark.out", "to": "n4.over" },
            { "op": "connect", "from": "n4.out", "to": "out.in" },
        ]))
        .unwrap();
        let ids: Vec<&str> = next.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["bow", "out", "spark", "n4"]);
        let into_out: Vec<&Edge> = next.edges.iter().filter(|e| e.to.node == "out").collect();
        assert_eq!(into_out.len(), 1);
        assert_eq!(into_out[0].from.node, "n4");
        // Placed right of the graph, one below the other.
        assert!(next.nodes[2].pos[0] > 300.0);
        assert!(next.nodes[3].pos[1] > next.nodes[2].pos[1]);
    }

    #[test]
    fn a_blends_layers_added_with_it_and_fewer_drops_the_top_ones() {
        let next = apply(json!([
            { "op": "add_node", "kind": "blend", "id": "mix", "layers": 3, "params": { "opacity3": 0.5, "opacity": 0.2 } },
            { "op": "connect", "from": "bow.out", "to": "mix.over3" },
            { "op": "expose", "node": "mix", "param": "opacity3" },
            { "op": "set_layers", "node": "mix", "layers": 2 },
        ]))
        .unwrap();
        let mix = next.nodes.iter().find(|n| n.id == "mix").unwrap();
        assert_eq!(mix.layers, 2);
        assert_eq!(mix.params.keys().collect::<Vec<_>>(), ["opacity"]);
        assert!(!next.edges.iter().any(|e| e.to.node == "mix"));
        assert!(!next.exposed.iter().any(|x| x.node == "mix"));
        let one = apply_ops(&next, &json!([{ "op": "set_layers", "node": "mix", "layers": 1 }])).unwrap();
        assert_eq!(one.nodes.iter().find(|n| n.id == "mix").unwrap().layers, 0);
        assert!(
            apply_ops(&next, &json!([{ "op": "set_layers", "node": "mix", "layers": 9 }]))
                .unwrap_err()
                .contains("1 to 8")
        );
    }

    #[test]
    fn set_params_null_returns_a_knob_to_its_default() {
        let next = apply(json!([{ "op": "set_params", "node": "bow", "params": { "speed": null, "turns": 3 } }])).unwrap();
        assert_eq!(next.nodes[0].params.len(), 1);
        assert_eq!(next.nodes[0].params["turns"], 3.0);
    }

    #[test]
    fn remove_node_takes_its_wires_and_exposed_knobs() {
        let next = apply(json!([{ "op": "remove_node", "node": "bow" }])).unwrap();
        assert!(next.edges.is_empty() && next.exposed.is_empty());
    }

    #[test]
    fn expose_drifts_within_0_to_1_and_the_rest() {
        let next = apply(json!([
            { "op": "disconnect", "to": "out.in" },
            { "op": "set_info", "name": "Renamed", "description": "About" },
            { "op": "unexpose", "node": "bow", "param": "speed" },
            { "op": "expose", "node": "bow", "param": "turns", "drift": 0.5 },
        ]))
        .unwrap();
        assert!(next.edges.is_empty());
        assert_eq!((next.name.as_str(), next.description.as_str()), ("Renamed", "About"));
        assert_eq!(next.exposed.len(), 1);
        assert_eq!((next.exposed[0].label.as_str(), next.exposed[0].drift), ("turns", 0.5));
        assert!(apply(json!([{ "op": "expose", "node": "bow", "param": "speed", "drift": 2 }])).unwrap_err().contains("0..1"));
        assert!(
            apply_ops(&next, &json!([{ "op": "disconnect", "to": "out.in" }]))
                .unwrap_err()
                .contains("nothing is wired into out.in")
        );
    }

    #[test]
    fn set_code_merges_into_the_code_nodes_own() {
        let code = crate::code::CodeDef::default();
        let next = apply(json!([
            { "op": "add_node", "kind": "code", "id": "c", "code": serde_json::to_value(&code).unwrap() },
            { "op": "set_code", "node": "c", "code": { "body": "out = vec4f(1.0);" } },
        ]))
        .unwrap();
        let c = next.nodes.iter().find(|n| n.id == "c").unwrap().code.as_deref().unwrap();
        assert_eq!(c.body, "out = vec4f(1.0);");
        assert_eq!(c.outputs.len(), code.outputs.len());
    }
}
