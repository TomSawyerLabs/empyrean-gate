//! Rekordbox ANLZ song-structure parsing used by the PRO DJ LINK runtime.
//!
//! PSSI is exported by rekordbox 6+ when phrase analysis is enabled. Players
//! expose the tag through dbserver's generic ANLZ request, so parsing happens
//! once on track load rather than in the render loop.

use crate::protocol::{ProDjLinkActivePhrase, ProDjLinkPhraseAnalysis, ProDjLinkPhraseInfo};

const BASE_MASK: [u8; 19] = [
    0xcb, 0xe1, 0xee, 0xfa, 0xe5, 0xee, 0xad, 0xee, 0xe9, 0xd2, 0xe9, 0xeb, 0xe1, 0xe9, 0xf3, 0xe8,
    0xe9, 0xf4, 0xe1,
];
const BODY_HEADER_SIZE: usize = 0x0c;
const ENTRY_SIZE: usize = 24;

fn u16be(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn u32be(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn phrase_kind(mood: &str, raw: u16) -> &'static str {
    match (mood, raw) {
        ("high", 1) | ("mid", 1) | ("low", 1) => "intro",
        ("high", 2) => "up",
        ("high", 3) => "down",
        ("high", 5) => "chorus",
        ("high", 6) => "outro",
        ("mid", 2) => "verse1",
        ("mid", 3) => "verse2",
        ("mid", 4) => "verse3",
        ("mid", 5) => "verse4",
        ("mid", 6) => "verse5",
        ("mid", 7) => "verse6",
        ("low", 2) => "verse1a",
        ("low", 3) => "verse1b",
        ("low", 4) => "verse1c",
        ("low", 5) => "verse2a",
        ("low", 6) => "verse2b",
        ("low", 7) => "verse2c",
        ("mid" | "low", 8) => "bridge",
        ("mid" | "low", 9) => "chorus",
        ("mid" | "low", 10) => "outro",
        _ => "default",
    }
}

fn bank_name(raw: u8) -> &'static str {
    match raw {
        0 => "default",
        1 => "cool",
        2 => "natural",
        3 => "hot",
        4 => "subtle",
        5 => "warm",
        6 => "vivid",
        7 => "club1",
        8 => "club2",
        _ => "unknown",
    }
}

/// Parse a complete PSSI section (including its ANLZ section header) or a
/// bare PSSI body. Unknown phrase kinds are preserved through `raw_kind`.
pub fn parse_pssi_tag(tag: &[u8]) -> Option<ProDjLinkPhraseAnalysis> {
    let body = if tag.starts_with(b"PSSI") {
        let header_len = u32be(tag, 4)? as usize;
        let tag_len = u32be(tag, 8)? as usize;
        if header_len < 12 || tag_len < header_len || tag_len > tag.len() {
            return None;
        }
        &tag[header_len..tag_len]
    } else {
        tag
    };
    if body.len() < BODY_HEADER_SIZE {
        return None;
    }
    let count = (body.len() - BODY_HEADER_SIZE) / ENTRY_SIZE;
    let clear: Vec<u8> = body
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ BASE_MASK[index % BASE_MASK.len()].wrapping_add(count as u8))
        .collect();
    // Some rekordbox generations leave the entry-size word inconsistent;
    // the section length is authoritative and already bounds every entry.
    let mood = match u16be(&clear, 4)? {
        1 => "high",
        2 => "mid",
        3 => "low",
        _ => return None,
    };
    let end_beat = u32::from(u16be(&clear, 6)?);
    let bank = bank_name(*clear.get(10)?).to_owned();
    let mut phrases = Vec::with_capacity(count);
    for index in 0..count {
        let base = BODY_HEADER_SIZE + index * ENTRY_SIZE;
        let raw_kind = u16be(&clear, base + 4)?;
        let fill_in = *clear.get(base + 0x14)? != 0;
        phrases.push(ProDjLinkPhraseInfo {
            phrase_number: u16be(&clear, base)?,
            start_beat: u32::from(u16be(&clear, base + 2)?),
            end_beat: 0,
            start_ms: 0,
            end_ms: 0,
            kind: phrase_kind(mood, raw_kind).to_owned(),
            raw_kind,
            fill_in,
            fill_in_beat: fill_in.then(|| u32::from(u16be(&clear, base + 0x16).unwrap_or(0))),
        });
    }
    for index in 0..phrases.len() {
        phrases[index].end_beat = phrases
            .get(index + 1)
            .map_or(end_beat, |next| next.start_beat.saturating_sub(1));
    }
    Some(ProDjLinkPhraseAnalysis {
        mood: mood.to_owned(),
        bank,
        end_beat,
        phrases,
    })
}

pub fn active_phrase(
    analysis: &ProDjLinkPhraseAnalysis,
    beat_number: u64,
    beat_phase: f32,
) -> Option<ProDjLinkActivePhrase> {
    let beat = u32::try_from(beat_number).ok()?;
    let phrase = analysis
        .phrases
        .iter()
        .find(|phrase| beat >= phrase.start_beat && beat <= phrase.end_beat)?;
    let length = phrase
        .end_beat
        .saturating_sub(phrase.start_beat)
        .saturating_add(1)
        .max(1) as f32;
    let elapsed = beat.saturating_sub(phrase.start_beat) as f32 + beat_phase.clamp(0.0, 0.999_999);
    Some(ProDjLinkActivePhrase {
        phrase_number: phrase.phrase_number,
        kind: phrase.kind.clone(),
        mood: analysis.mood.clone(),
        bank: analysis.bank.clone(),
        start_beat: phrase.start_beat,
        end_beat: phrase.end_beat,
        progress: (elapsed / length).clamp(0.0, 1.0),
        beats_remaining: (length - elapsed).max(0.0),
        fill_in_active: phrase
            .fill_in_beat
            .is_some_and(|fill_beat| beat >= fill_beat),
    })
}

/// Where a track's band data came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandSource {
    /// PWV7, rekordbox's 3-band detail waveform (the CDJ-3000's display).
    ThreeBand,
    /// PWV5, the colour detail waveform: its red/green/blue bits read as a
    /// rough low/mid/high split.
    Colour,
}

impl BandSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::ThreeBand => "3-band (PWV7)",
            Self::Colour => "colour (PWV5)",
        }
    }
}

/// Detail waveforms carry 150 entries per second of track time.
pub const DETAIL_ENTRIES_PER_SECOND: f64 = 150.0;

/// Low/mid/high over a whole track at 150 entries per second, each band
/// normalized to its own loud end (98th percentile) so it reads 0..1 the way
/// the gate's audio bands do, plus the track's onsets, found once at load.
#[derive(Debug, Clone)]
pub struct TrackBands {
    pub source: BandSource,
    /// `[low, mid, high]`, 0..255.
    pub entries: Vec<[u8; 3]>,
    /// Track times of onsets, ascending.
    pub onsets_ms: Vec<u32>,
}

/// How long an onset pulse takes to fall to 1/e, and the shortest gap
/// between two, as the audio onset detector has them.
const ONSET_DECAY_MS: f64 = 150.0;
const ONSET_MIN_GAP_MS: f64 = 120.0;

impl TrackBands {
    /// Build from raw `[low, mid, high]` heights in any per-band scale.
    pub fn from_raw(source: BandSource, raw: &[[u16; 3]]) -> Option<Self> {
        if raw.is_empty() {
            return None;
        }
        let mut loud = [0u16; 3];
        for (band, loud) in loud.iter_mut().enumerate() {
            let mut values: Vec<u16> = raw
                .iter()
                .map(|entry| entry[band])
                .filter(|&value| value > 0)
                .collect();
            if values.is_empty() {
                continue;
            }
            let rank = (values.len() - 1) * 98 / 100;
            *loud = *values.select_nth_unstable(rank).1;
        }
        if loud.iter().all(|&value| value == 0) {
            return None;
        }
        let entries: Vec<[u8; 3]> = raw
            .iter()
            .map(|entry| {
                std::array::from_fn(|band| {
                    if loud[band] == 0 {
                        0
                    } else {
                        (u32::from(entry[band]) * 255 / u32::from(loud[band])).min(255) as u8
                    }
                })
            })
            .collect();
        let onsets_ms = find_onsets(&entries);
        Some(Self {
            source,
            entries,
            onsets_ms,
        })
    }

    pub fn duration_ms(&self) -> f64 {
        self.entries.len() as f64 * 1000.0 / DETAIL_ENTRIES_PER_SECOND
    }

    /// `[low, mid, high]` 0..1 at a track time, averaged over about 20 ms.
    /// None past either end of the track.
    pub fn at(&self, ms: f64) -> Option<[f32; 3]> {
        if !(0.0..self.duration_ms()).contains(&ms) {
            return None;
        }
        let center = (ms * DETAIL_ENTRIES_PER_SECOND / 1000.0) as usize;
        let start = center.saturating_sub(1);
        let end = (center + 2).min(self.entries.len());
        let mut sum = [0f32; 3];
        for entry in &self.entries[start..end] {
            for band in 0..3 {
                sum[band] += f32::from(entry[band]);
            }
        }
        let n = (end - start) as f32 * 255.0;
        Some(sum.map(|value| value / n))
    }

    /// The onset pulse at a track time: 1.0 at an onset, decaying as the
    /// audio onset does.
    pub fn onset_at(&self, ms: f64) -> f32 {
        let after = self
            .onsets_ms
            .partition_point(|&onset| f64::from(onset) <= ms);
        let Some(&last) = after.checked_sub(1).and_then(|i| self.onsets_ms.get(i)) else {
            return 0.0;
        };
        (-(ms - f64::from(last)) / ONSET_DECAY_MS).exp() as f32
    }
}

/// Onsets as rises in the band sum above its local average: a weighted
/// positive flux against the last ~20 ms, kept where it clears 1.5× the
/// surrounding half-second's mean flux and is a local peak.
fn find_onsets(entries: &[[u8; 3]]) -> Vec<u32> {
    const WEIGHTS: [f32; 3] = [0.5, 0.3, 0.2];
    let energy: Vec<f32> = entries
        .iter()
        .map(|entry| {
            (0..3)
                .map(|band| WEIGHTS[band] * f32::from(entry[band]) / 255.0)
                .sum()
        })
        .collect();
    let flux: Vec<f32> = (0..energy.len())
        .map(|i| {
            let previous = energy[i.saturating_sub(3)..i]
                .iter()
                .copied()
                .fold(0.0, f32::max);
            (energy[i] - previous).max(0.0)
        })
        .collect();
    let half = (DETAIL_ENTRIES_PER_SECOND / 4.0) as usize;
    let peak = (DETAIL_ENTRIES_PER_SECOND * 0.05) as usize;
    let mut prefix = vec![0f64; flux.len() + 1];
    for (i, value) in flux.iter().enumerate() {
        prefix[i + 1] = prefix[i] + f64::from(*value);
    }
    let mut onsets = Vec::new();
    let mut last_ms = f64::NEG_INFINITY;
    for i in 0..flux.len() {
        let start = i.saturating_sub(half);
        let end = (i + half + 1).min(flux.len());
        let mean = ((prefix[end] - prefix[start]) / (end - start) as f64) as f32;
        if flux[i] < mean * 1.5 + 0.04 {
            continue;
        }
        let window = &flux[i.saturating_sub(peak)..(i + peak + 1).min(flux.len())];
        if window.iter().any(|&other| other > flux[i]) {
            continue;
        }
        let ms = i as f64 * 1000.0 / DETAIL_ENTRIES_PER_SECOND;
        if ms - last_ms >= ONSET_MIN_GAP_MS {
            onsets.push(ms.round() as u32);
            last_ms = ms;
        }
    }
    onsets
}

/// The entries of an ANLZ detail tag as dbserver returns it. The tag may
/// arrive with its section header (fourcc, header length, ...) somewhere
/// near the start; without one, beat-link's observed 28-byte lead applies.
fn anlz_detail_entries<'a>(blob: &'a [u8], fourcc: &[u8; 4], entry_size: usize) -> Option<&'a [u8]> {
    const DBSERVER_LEAD: usize = 28;
    let found = blob
        .windows(4)
        .take(64)
        .position(|window| window == fourcc);
    let body = match found {
        Some(at) => {
            let header_len = u32be(blob, at + 4)? as usize;
            let declared_size = u32be(blob, at + 0x0c)? as usize;
            let declared_count = u32be(blob, at + 0x10)? as usize;
            if header_len < 0x14 || declared_size != entry_size {
                return None;
            }
            let start = at.checked_add(header_len)?;
            let body = blob.get(start..)?;
            let available = body.len() / entry_size;
            &body[..declared_count.min(available) * entry_size]
        }
        None => {
            let body = blob.get(DBSERVER_LEAD..)?;
            &body[..body.len() / entry_size * entry_size]
        }
    };
    (!body.is_empty()).then_some(body)
}

/// PWV7, the 3-band detail waveform: three bytes per entry, mid, high, low.
pub fn parse_three_band_detail(blob: &[u8]) -> Option<TrackBands> {
    let body = anlz_detail_entries(blob, b"PWV7", 3)?;
    let raw: Vec<[u16; 3]> = body
        .chunks_exact(3)
        .map(|entry| [entry[2], entry[0], entry[1]].map(u16::from))
        .collect();
    TrackBands::from_raw(BandSource::ThreeBand, &raw)
}

/// PWV5, the colour detail waveform: a big-endian u16 per entry with red in
/// bits 15–13, green 12–10, blue 9–7 and height 6–2. Each colour's share of
/// the height stands in for its band.
pub fn parse_colour_detail(blob: &[u8]) -> Option<TrackBands> {
    let body = anlz_detail_entries(blob, b"PWV5", 2)?;
    let raw: Vec<[u16; 3]> = body
        .chunks_exact(2)
        .map(|entry| {
            let bits = u16::from_be_bytes([entry[0], entry[1]]);
            let height = (bits >> 2) & 0x1f;
            let colour = [(bits >> 13) & 7, (bits >> 10) & 7, (bits >> 7) & 7];
            colour.map(|c| c * height)
        })
        .collect();
    TrackBands::from_raw(BandSource::Colour, &raw)
}

/// A PWV7 section as rekordbox writes it, for the simulator and tests:
/// `[low, mid, high]` entries, stored mid, high, low.
pub fn build_three_band_detail(entries: &[[u8; 3]]) -> Vec<u8> {
    let header_len = 0x18u32;
    let tag_len = header_len + entries.len() as u32 * 3;
    let mut tag = Vec::with_capacity(tag_len as usize);
    tag.extend_from_slice(b"PWV7");
    tag.extend_from_slice(&header_len.to_be_bytes());
    tag.extend_from_slice(&tag_len.to_be_bytes());
    tag.extend_from_slice(&3u32.to_be_bytes());
    tag.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    tag.extend_from_slice(&[0x00, 0x96, 0x00, 0x00]);
    for [low, mid, high] in entries {
        tag.extend_from_slice(&[*mid, *high, *low]);
    }
    tag
}

pub fn phrase_kind_code(kind: &str) -> f32 {
    match kind {
        "intro" => 1.0,
        "up" => 2.0,
        "down" => 3.0,
        "chorus" => 4.0,
        "outro" => 5.0,
        kind if kind.starts_with("verse") => 6.0,
        "bridge" => 7.0,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
    }

    #[test]
    fn parses_obfuscated_high_mood_phrases() {
        let count = 3usize;
        let mut clear = vec![0u8; BODY_HEADER_SIZE + count * ENTRY_SIZE];
        clear[0..4].copy_from_slice(&(ENTRY_SIZE as u32).to_be_bytes());
        put_u16(&mut clear, 4, 1);
        put_u16(&mut clear, 6, 97);
        clear[10] = 7;
        for (index, (beat, kind)) in [(1, 1), (33, 2), (65, 5)].into_iter().enumerate() {
            let base = BODY_HEADER_SIZE + index * ENTRY_SIZE;
            put_u16(&mut clear, base, index as u16 + 1);
            put_u16(&mut clear, base + 2, beat);
            put_u16(&mut clear, base + 4, kind);
        }
        let body: Vec<u8> = clear
            .iter()
            .enumerate()
            .map(|(index, byte)| {
                byte ^ BASE_MASK[index % BASE_MASK.len()].wrapping_add(count as u8)
            })
            .collect();
        let parsed = parse_pssi_tag(&body).expect("PSSI");
        assert_eq!(parsed.mood, "high");
        assert_eq!(parsed.bank, "club1");
        assert_eq!(parsed.phrases[1].kind, "up");
        assert_eq!(parsed.phrases[1].end_beat, 64);
        assert_eq!(parsed.phrases[2].kind, "chorus");
        assert_eq!(parsed.phrases[2].end_beat, 97);
    }

    #[test]
    fn resolves_live_phrase_and_progress_from_deck_beat() {
        let analysis = ProDjLinkPhraseAnalysis {
            mood: "high".into(),
            bank: "club1".into(),
            end_beat: 64,
            phrases: vec![ProDjLinkPhraseInfo {
                phrase_number: 2,
                start_beat: 33,
                end_beat: 64,
                kind: "up".into(),
                fill_in: true,
                fill_in_beat: Some(61),
                ..Default::default()
            }],
        };
        let phrase = active_phrase(&analysis, 49, 0.0).expect("active phrase");
        assert_eq!(phrase.kind, "up");
        assert!((phrase.progress - 0.5).abs() < f32::EPSILON);
        assert!(!phrase.fill_in_active);
        assert!(active_phrase(&analysis, 61, 0.0).unwrap().fill_in_active);
    }

    /// Two seconds at 150 entries/s: a kick every half second (a strong low
    /// that decays), steady mids, quiet highs. Raw scales differ per band,
    /// as rekordbox's do.
    fn kick_pattern() -> Vec<[u8; 3]> {
        (0..300)
            .map(|i| {
                let into_beat = (i % 75) as f32 / 75.0;
                let kick = (-into_beat * 12.0).exp();
                [(40.0 + 200.0 * kick) as u8, 90, 12]
            })
            .collect()
    }

    #[test]
    fn three_band_detail_reads_low_mid_high_in_wire_order() {
        let tag = build_three_band_detail(&kick_pattern());
        // As a tag, and as dbserver's blob with a lead in front of it.
        let mut blob = vec![0u8; 4];
        blob.extend_from_slice(&tag);
        for bytes in [&tag, &blob] {
            let bands = parse_three_band_detail(bytes).expect("PWV7");
            assert_eq!(bands.source, BandSource::ThreeBand);
            assert_eq!(bands.entries.len(), 300);
            assert!((bands.duration_ms() - 2000.0).abs() < 1e-6);
            // On a kick: low near full; between kicks low falls, mid holds.
            let on = bands.at(1.0).unwrap();
            let off = bands.at(400.0).unwrap();
            assert!(on[0] > 0.9, "low on the kick: {on:?}");
            assert!(off[0] < 0.4, "low between kicks: {off:?}");
            assert!((on[1] - 1.0).abs() < 0.01 && (off[1] - 1.0).abs() < 0.01);
            assert!(bands.at(2000.0).is_none() && bands.at(-1.0).is_none());
        }
    }

    #[test]
    fn three_band_without_a_header_uses_dbserver_lead() {
        let entries = kick_pattern();
        let mut blob = vec![0u8; 28];
        for [low, mid, high] in &entries {
            blob.extend_from_slice(&[*mid, *high, *low]);
        }
        let bands = parse_three_band_detail(&blob).expect("bare PWV7 body");
        assert_eq!(bands.entries.len(), entries.len());
        assert!(bands.at(1.0).unwrap()[0] > 0.9);
    }

    #[test]
    fn onsets_land_on_the_kicks() {
        let bands = parse_three_band_detail(&build_three_band_detail(&kick_pattern())).unwrap();
        let kicks: Vec<u32> = bands.onsets_ms.iter().copied().filter(|&ms| ms > 100).collect();
        assert_eq!(kicks, vec![500, 1000, 1500], "{:?}", bands.onsets_ms);
        assert!((bands.onset_at(1000.0) - 1.0).abs() < 1e-6);
        assert!(bands.onset_at(1150.0) < 0.4);
    }

    #[test]
    fn colour_detail_splits_height_by_colour() {
        // Red-heavy (bass) then blue-heavy (treble) halves.
        let mut tag = Vec::new();
        tag.extend_from_slice(b"PWV5");
        tag.extend_from_slice(&0x18u32.to_be_bytes());
        tag.extend_from_slice(&(0x18u32 + 300 * 2).to_be_bytes());
        tag.extend_from_slice(&2u32.to_be_bytes());
        tag.extend_from_slice(&300u32.to_be_bytes());
        tag.extend_from_slice(&[0x00, 0x96, 0x03, 0x05]);
        for i in 0..300u16 {
            let (r, g, b) = if i < 150 { (7, 2, 1) } else { (1, 2, 7) };
            let bits: u16 = (r << 13) | (g << 10) | (b << 7) | (31 << 2);
            tag.extend_from_slice(&bits.to_be_bytes());
        }
        let bands = parse_colour_detail(&tag).expect("PWV5");
        assert_eq!(bands.source, BandSource::Colour);
        let first = bands.at(500.0).unwrap();
        let second = bands.at(1500.0).unwrap();
        assert!(first[0] > first[2] && second[2] > second[0]);
    }

    #[test]
    fn silent_or_malformed_band_tags_are_none() {
        assert!(parse_three_band_detail(&build_three_band_detail(&[[0, 0, 0]; 30])).is_none());
        assert!(parse_three_band_detail(&[]).is_none());
        let mut wrong_size = build_three_band_detail(&kick_pattern());
        wrong_size[0x0f] = 2;
        assert!(parse_three_band_detail(&wrong_size).is_none());
    }
}
