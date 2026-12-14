//! Speech to text for the Agents mic (plans/live-patches-and-ai.md, C.3):
//! an admin's words, recorded in the browser as 16 kHz mono PCM, turned
//! into text here on the Gate machine, so no audio leaves it and it works
//! on a venue's poor internet.
//!
//! - `Transcriber`: the seam; `local::TranscribeCpp` is its one backend
//!   (transcribe.cpp on the CPU, with Silero to drop silence).
//! - `models`: the model files, downloaded on first use and checked.
//! - `Speech`: the service the server calls, which gets the models ready
//!   once and then transcribes one clip at a time.

pub mod local;
pub mod models;

use crate::state::SharedState;
use parking_lot::Mutex;
use serde::Serialize;
use std::sync::Arc;

/// The sample rate every clip arrives at.
pub const SAMPLE_RATE: usize = 16_000;
/// The longest clip taken (one request, not a speech).
pub const MAX_SECONDS: usize = 60;

pub trait Transcriber: Send + Sync {
    /// 16 kHz mono samples in [-1, 1] to text; empty when nobody spoke.
    fn transcribe(&self, pcm: &[f32]) -> Result<String, String>;
}

/// Where voice stands, as every admin screen sees it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SpeechStatus {
    /// The model files are not on this machine yet.
    NotDownloaded,
    /// Fetching the model files (`done` of `total` bytes).
    Downloading { done: u64, total: u64 },
    /// On disk, not loaded (it loads on the first use).
    Downloaded,
    Loading,
    Ready,
    Failed { message: String },
}

#[derive(Default)]
pub struct Speech {
    status: Mutex<Option<SpeechStatus>>,
    engine: Mutex<Option<Arc<dyn Transcriber>>>,
}

impl Speech {
    pub fn status(&self) -> SpeechStatus {
        self.status
            .lock()
            .get_or_insert_with(|| {
                if models::all_present(&models::dir()) {
                    SpeechStatus::Downloaded
                } else {
                    SpeechStatus::NotDownloaded
                }
            })
            .clone()
    }

    fn set(&self, state: &SharedState, status: SpeechStatus) {
        *self.status.lock() = Some(status);
        let _ = state.events.send(crate::agent::session::message(state));
    }

    /// The transcriber, once it is loaded.
    pub fn engine(&self) -> Option<Arc<dyn Transcriber>> {
        self.engine.lock().clone()
    }

    /// Download and load the models, once; a call while that runs, or after
    /// it is done, does nothing. A failure can be retried.
    pub fn prepare(state: &Arc<SharedState>) {
        let speech = &state.speech;
        match speech.status() {
            SpeechStatus::Downloading { .. } | SpeechStatus::Loading | SpeechStatus::Ready => return,
            _ => {}
        }
        speech.set(state, SpeechStatus::Downloading { done: 0, total: models::total_size() });
        let state = state.clone();
        tokio::spawn(async move {
            let dir = models::dir();
            let progress = |done, total| {
                *state.speech.status.lock() = Some(SpeechStatus::Downloading { done, total });
                let _ = state.events.send(crate::agent::session::message(&state));
            };
            if let Err(message) = models::fetch_all(&dir, &progress).await {
                log::warn!("speech: {message}");
                state.speech.set(&state, SpeechStatus::Failed { message });
                return;
            }
            state.speech.set(&state, SpeechStatus::Loading);
            let loaded = tokio::task::spawn_blocking(move || local::TranscribeCpp::load(&dir))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
            match loaded {
                Ok(engine) => {
                    *state.speech.engine.lock() = Some(Arc::new(engine));
                    state.speech.set(&state, SpeechStatus::Ready);
                    log::info!("speech: ready");
                }
                Err(message) => {
                    log::warn!("speech: {message}");
                    state.speech.set(&state, SpeechStatus::Failed { message });
                }
            }
        });
    }
}

/// A clip as the browser sends it: base64 of 16 kHz mono 16-bit
/// little-endian samples.
pub fn decode_clip(b64: &str) -> Result<Vec<f32>, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("the recording did not arrive whole: {e}"))?;
    if bytes.len() % 2 != 0 {
        return Err("the recording did not arrive whole".into());
    }
    if bytes.len() / 2 > SAMPLE_RATE * MAX_SECONDS {
        return Err(format!("the recording is longer than {MAX_SECONDS} s"));
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    #[test]
    fn a_clip_decodes_to_samples() {
        let samples: [i16; 3] = [0, 16384, -32768];
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        assert_eq!(decode_clip(&b64).unwrap(), vec![0.0, 0.5, -1.0]);
    }

    #[test]
    fn a_broken_or_long_clip_is_refused() {
        let b64 = base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3]);
        assert!(decode_clip(&b64).is_err());
        let long = vec![0u8; (SAMPLE_RATE * MAX_SECONDS + 1) * 2];
        let b64 = base64::engine::general_purpose::STANDARD.encode(long);
        assert!(decode_clip(&b64).is_err());
    }
}
