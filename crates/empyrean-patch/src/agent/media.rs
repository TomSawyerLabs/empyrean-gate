//! Pictures (Still image and Clip media) run to hundreds of KB of data URL,
//! so an agent reading a patch gets a placeholder instead; when it sends the
//! patch back unchanged, the picture is put back from the patch it read.

use crate::PatchDoc;
use std::collections::HashMap;

/// What a left-out picture reads as: this, then its length.
pub const KEPT: &str = "kept:";

/// `doc` with every picture replaced by `kept:<n> bytes`, sub-patches
/// included.
pub fn without_media(doc: &PatchDoc) -> PatchDoc {
    let mut doc = doc.clone();
    for n in &mut doc.nodes {
        if let Some(media) = &n.media {
            n.media = Some(format!("{KEPT}{} bytes", media.len()));
        }
        if let Some(sub) = &n.sub {
            n.sub = Some(Box::new(without_media(sub)));
        }
    }
    doc
}

/// `doc` with the pictures [`without_media`] left out put back, from the
/// nodes of the same id in `open` (the patch the agent read). A placeholder
/// with nothing to restore is dropped.
pub fn restore_media(doc: &PatchDoc, open: Option<&PatchDoc>) -> PatchDoc {
    let had: HashMap<&str, &crate::NodeInst> = open
        .map(|o| o.nodes.iter().map(|n| (n.id.as_str(), n)).collect())
        .unwrap_or_default();
    let mut doc = doc.clone();
    for n in &mut doc.nodes {
        let before = had.get(n.id.as_str());
        if n.media.as_deref().is_some_and(|m| m.starts_with(KEPT)) {
            n.media = before.and_then(|b| b.media.clone());
        }
        if let Some(sub) = &n.sub {
            n.sub = Some(Box::new(restore_media(sub, before.and_then(|b| b.sub.as_deref()))));
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeInst;

    #[test]
    fn pictures_are_left_out_and_put_back() {
        let media = format!("data:image/png;base64,{}", "A".repeat(1000));
        let open = PatchDoc {
            nodes: vec![
                NodeInst { id: "img".into(), kind: "image_in".into(), media: Some(media.clone()), ..Default::default() },
                NodeInst { id: "gone".into(), kind: "image_in".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        let read = without_media(&open);
        assert_eq!(read.nodes[0].media.as_deref(), Some("kept:1022 bytes"));
        let mut sent = read.clone();
        sent.nodes[1].media = Some("kept:5 bytes".into());
        let back = restore_media(&sent, Some(&open));
        assert_eq!(back.nodes[0].media.as_deref(), Some(media.as_str()));
        assert_eq!(back.nodes[1].media, None);
    }
}
