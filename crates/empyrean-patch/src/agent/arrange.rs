//! A left-to-right layout of a patch by its wires, for hosts with no editor
//! of their own (the gate, where an agent's new patch must open somewhere
//! sensible). The editor's Arrange button uses dagre (patch-web
//! `editor/arrange.ts`), which lays out better; this is the plain layered
//! version: a node's column is the longest wire path into it, and each
//! column is ordered by where its sources sit.

use crate::PatchDoc;
use std::collections::HashMap;

/// What a node is assumed to measure (the editor's `DEFAULT_SIZE`).
const NODE_W: f32 = 180.0;
const NODE_H: f32 = 110.0;
/// Space between nodes in one column, and between columns.
const NODE_GAP: f32 = 36.0;
const RANK_GAP: f32 = 90.0;
/// The arranged graph starts this far from the canvas origin.
const MARGIN: f32 = 40.0;

/// `doc` with every node placed. Deterministic: the same graph in the same
/// document order always lands the same way.
pub fn arranged(doc: &PatchDoc) -> PatchDoc {
    let index: HashMap<&str, usize> = doc.nodes.iter().enumerate().map(|(i, n)| (n.id.as_str(), i)).collect();
    let mut wires: Vec<(usize, usize)> = doc
        .edges
        .iter()
        .filter_map(|e| Some((*index.get(e.from.node.as_str())?, *index.get(e.to.node.as_str())?)))
        .filter(|(a, b)| a != b)
        .collect();
    wires.sort_unstable();
    wires.dedup();

    // Longest path, relaxed at most once per node, so a cycle (feedback)
    // cannot keep pushing nodes right.
    let mut rank = vec![0usize; doc.nodes.len()];
    for _ in 0..doc.nodes.len() {
        let mut moved = false;
        for &(a, b) in &wires {
            if rank[b] < rank[a] + 1 && rank[a] + 1 < doc.nodes.len() {
                rank[b] = rank[a] + 1;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }

    // Each column in document order, then by the mean row of its sources.
    let columns = rank.iter().copied().max().map_or(0, |m| m + 1);
    let mut row = vec![0f32; doc.nodes.len()];
    let mut by_column: Vec<Vec<usize>> = vec![Vec::new(); columns];
    for (i, &r) in rank.iter().enumerate() {
        by_column[r].push(i);
    }
    for column in &mut by_column {
        let keys: Vec<f32> = column
            .iter()
            .enumerate()
            .map(|(k, &i)| {
                let sources: Vec<f32> = wires.iter().filter(|&&(_, b)| b == i).map(|&(a, _)| row[a]).collect();
                if sources.is_empty() { k as f32 } else { sources.iter().sum::<f32>() / sources.len() as f32 }
            })
            .collect();
        let mut order: Vec<usize> = (0..column.len()).collect();
        order.sort_by(|&x, &y| keys[x].total_cmp(&keys[y]).then(x.cmp(&y)));
        *column = order.iter().map(|&k| column[k]).collect();
        for (k, &i) in column.iter().enumerate() {
            row[i] = k as f32;
        }
    }

    // Columns centred on the tallest.
    let tallest = by_column.iter().map(Vec::len).max().unwrap_or(0) as f32;
    let mut next = doc.clone();
    for (c, column) in by_column.iter().enumerate() {
        let offset = (tallest - column.len() as f32) * (NODE_H + NODE_GAP) / 2.0;
        for (k, &i) in column.iter().enumerate() {
            next.nodes[i].pos = [
                (MARGIN + c as f32 * (NODE_W + RANK_GAP)).round(),
                (MARGIN + offset + k as f32 * (NODE_H + NODE_GAP)).round(),
            ];
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_go_left_of_what_they_feed() {
        let doc: PatchDoc = serde_json::from_value(serde_json::json!({
            "nodes": [
                { "id": "out", "kind": "output" },
                { "id": "mix", "kind": "blend" },
                { "id": "a", "kind": "rainbow" },
                { "id": "b", "kind": "sparkle" },
            ],
            "edges": [
                { "from": { "node": "a", "port": "out" }, "to": { "node": "mix", "port": "base" } },
                { "from": { "node": "b", "port": "out" }, "to": { "node": "mix", "port": "over" } },
                { "from": { "node": "mix", "port": "out" }, "to": { "node": "out", "port": "in" } },
            ],
        }))
        .unwrap();
        let next = arranged(&doc);
        let x = |id: &str| next.nodes.iter().find(|n| n.id == id).unwrap().pos[0];
        assert!(x("a") < x("mix") && x("mix") < x("out"));
        assert_eq!(x("a"), x("b"));
        assert_eq!(arranged(&doc).nodes[0].pos, next.nodes[0].pos);
    }
}
