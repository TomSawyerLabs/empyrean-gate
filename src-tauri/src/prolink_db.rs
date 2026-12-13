//! dbserver requests framed the way players answer them.
//!
//! Every request's first argument is the RMST word: the requesting player,
//! the menu the request targets, the media slot and the track type, one byte
//! each. Every number is a 4-byte field. Menu requests answer with a count
//! (MENU_AVAILABLE) and need a RENDER_MENU_REQ to send their items. Sources:
//! djl-analysis.deepsymmetry.org (track_metadata) and beat-link's Client,
//! MetadataFinder, BeatGridFinder and WaveformFinder. The prodjlink-rs
//! helpers omit the RMST and shrink small numbers to one or two bytes, so
//! Gate frames its own requests and uses the library only for the
//! connection and message encoding.

use prodjlink_rs::dbserver::client::Client;
use prodjlink_rs::dbserver::field::Field;
use prodjlink_rs::dbserver::message::{Message, MessageType};

/// RMST menu bytes.
const MENU_MAIN: u8 = 1;
const MENU_DATA: u8 = 8;
/// RMST track type for rekordbox-analysed tracks.
const TRACK_REKORDBOX: u8 = 1;
/// Items per RENDER_MENU_REQ, as beat-link asks.
const RENDER_BATCH: u32 = 64;
/// MENU_AVAILABLE's count when there is nothing to render.
const NO_RESULTS: u32 = 0xffff_ffff;

/// ANLZ tags and files, as the request encodes them: the four characters
/// byte-reversed into a big-endian word ("PWV7" -> 0x37565750).
pub const TAG_SONG_STRUCTURE: u32 = 0x4953_5350; // PSSI
pub const TAG_COLOUR_DETAIL: u32 = 0x3556_5750; // PWV5
pub const TAG_THREE_BAND_DETAIL: u32 = 0x3756_5750; // PWV7
pub const FILE_EXT: u32 = 0x0054_5845; // EXT
pub const FILE_2EX: u32 = 0x0058_4532; // 2EX

fn word(value: u32) -> Field {
    Field::number_with_size(value, 4)
}

/// The RMST word for `player` asking about `slot` through `menu`.
pub fn rmst(player: u8, menu: u8, slot: u8) -> Field {
    word(
        u32::from(player) << 24
            | u32::from(menu) << 16
            | u32::from(slot) << 8
            | u32::from(TRACK_REKORDBOX),
    )
}

/// One track's requests, from the Gate's query identity.
#[derive(Debug, Clone, Copy)]
pub struct TrackQuery {
    pub player: u8,
    pub slot: u8,
    pub rekordbox_id: u32,
}

impl TrackQuery {
    pub fn metadata_args(&self) -> Vec<Field> {
        vec![rmst(self.player, MENU_MAIN, self.slot), word(self.rekordbox_id)]
    }

    pub fn render_args(&self, offset: u32, limit: u32, total: u32) -> Vec<Field> {
        vec![
            rmst(self.player, MENU_MAIN, self.slot),
            word(offset),
            word(limit),
            word(0),
            word(total),
            word(0),
        ]
    }

    pub fn beat_grid_args(&self) -> Vec<Field> {
        vec![rmst(self.player, MENU_DATA, self.slot), word(self.rekordbox_id)]
    }

    /// The Nexus-era cue list, for players without CUE_LIST_EXT.
    pub fn cue_list_args(&self) -> Vec<Field> {
        vec![rmst(self.player, MENU_DATA, self.slot), word(self.rekordbox_id)]
    }

    pub fn cue_list_ext_args(&self) -> Vec<Field> {
        vec![
            rmst(self.player, MENU_DATA, self.slot),
            word(self.rekordbox_id),
            word(0),
        ]
    }

    pub fn waveform_preview_args(&self) -> Vec<Field> {
        vec![
            rmst(self.player, MENU_DATA, self.slot),
            word(1),
            word(self.rekordbox_id),
            word(0),
        ]
    }

    pub fn waveform_detail_args(&self) -> Vec<Field> {
        vec![
            rmst(self.player, MENU_MAIN, self.slot),
            word(self.rekordbox_id),
            word(0),
        ]
    }

    pub fn anlz_tag_args(&self, tag: u32, file: u32) -> Vec<Field> {
        vec![
            rmst(self.player, MENU_MAIN, self.slot),
            word(self.rekordbox_id),
            word(tag),
            word(file),
        ]
    }

    /// The track's metadata menu items (title, artist, ...).
    pub async fn metadata(&self, client: &mut Client) -> Result<Vec<Message>, String> {
        let available = client
            .simple_request(MessageType::MetadataReq, self.metadata_args())
            .await
            .map_err(|error| error.to_string())?;
        if available.kind != MessageType::MenuAvailable {
            return Err(format!("metadata request answered {:?}", available.kind));
        }
        let total = available
            .args
            .get(1)
            .and_then(|count| count.as_number().ok())
            .ok_or("metadata count missing")?;
        if total == NO_RESULTS || total == 0 {
            return Err("no metadata for this track".into());
        }
        let mut items = Vec::new();
        let mut offset = 0;
        while offset < total {
            let limit = (total - offset).min(RENDER_BATCH);
            let batch = client
                .menu_request(
                    MessageType::RenderMenuReq,
                    self.render_args(offset, limit, total),
                )
                .await
                .map_err(|error| error.to_string())?;
            items.extend(batch.into_iter().filter(|m| m.kind == MessageType::MenuItem));
            offset += limit;
        }
        Ok(items)
    }

    /// A data request's binary payload (argument 3), if the player has it.
    pub async fn blob(
        &self,
        client: &mut Client,
        kind: MessageType,
        args: Vec<Field>,
    ) -> Option<bytes::Bytes> {
        let response = client.simple_request(kind, args).await.ok()?;
        if response.kind == MessageType::Unavailable {
            return None;
        }
        response
            .args
            .get(3)
            .and_then(|field| field.as_binary().ok())
            .filter(|bytes| !bytes.is_empty())
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(args: &[Field]) -> Vec<(u32, usize)> {
        args.iter()
            .map(|field| match field {
                Field::Number { value, size } => (*value, *size as usize),
                other => panic!("not a number: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn requests_lead_with_the_rmst_word_and_use_four_byte_numbers() {
        let query = TrackQuery {
            player: 5,
            slot: 3,
            rekordbox_id: 42,
        };
        // Player 5, main menu, USB, rekordbox.
        assert_eq!(numbers(&query.metadata_args()), vec![(0x0501_0301, 4), (42, 4)]);
        assert_eq!(numbers(&query.beat_grid_args()), vec![(0x0508_0301, 4), (42, 4)]);
        assert_eq!(
            numbers(&query.waveform_preview_args()),
            vec![(0x0508_0301, 4), (1, 4), (42, 4), (0, 4)]
        );
        assert_eq!(
            numbers(&query.anlz_tag_args(TAG_THREE_BAND_DETAIL, FILE_2EX)),
            vec![(0x0501_0301, 4), (42, 4), (0x3756_5750, 4), (0x0058_4532, 4)]
        );
        assert_eq!(
            numbers(&query.render_args(0, 12, 12)),
            vec![(0x0501_0301, 4), (0, 4), (12, 4), (0, 4), (12, 4), (0, 4)]
        );
    }

    #[test]
    fn anlz_codes_are_the_reversed_characters() {
        let code = |s: &[u8; 4]| u32::from_le_bytes(*s);
        assert_eq!(TAG_SONG_STRUCTURE, code(b"PSSI"));
        assert_eq!(TAG_COLOUR_DETAIL, code(b"PWV5"));
        assert_eq!(TAG_THREE_BAND_DETAIL, code(b"PWV7"));
        assert_eq!(FILE_EXT, code(b"EXT\0"));
        assert_eq!(FILE_2EX, code(b"2EX\0"));
    }
}
