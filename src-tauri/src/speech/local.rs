//! `Transcriber` on transcribe.cpp (github.com/handy-computer/transcribe.cpp),
//! on the CPU so the show keeps the GPU. Silero finds the speech in a clip
//! first: a clip with none is "", and the silence around the words is cut.

use super::Transcriber;
use super::models::{ASR, VAD};
use std::path::Path;
use transcribe_cpp::{Backend, Model, ModelOptions, RunOptions, SessionOptions, VadOptions};

pub struct TranscribeCpp {
    asr: Model,
    vad: Model,
    threads: i32,
}

fn cpu(path: &Path) -> Result<Model, String> {
    let mut options = ModelOptions::default();
    options.backend = Backend::Cpu;
    Model::load_with(path, &options).map_err(|e| format!("could not load {}: {e}", path.display()))
}

impl TranscribeCpp {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let vad = cpu(&VAD.path(dir))?;
        let info = vad.vad_info().map_err(|e| e.to_string())?;
        if info.sample_rate != super::SAMPLE_RATE as i32 {
            return Err(format!("the VAD model expects {} Hz audio", info.sample_rate));
        }
        let asr = cpu(&ASR.path(dir))?;
        // Half the cores, at most four: the show's own threads come first.
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        let threads = (cores / 2).clamp(1, 4) as i32;
        Ok(Self { asr, vad, threads })
    }
}

impl Transcriber for TranscribeCpp {
    fn transcribe(&self, pcm: &[f32]) -> Result<String, String> {
        let mut vad = self.vad.vad_session().map_err(|e| e.to_string())?;
        let found = vad.run(pcm, &VadOptions::default()).map_err(|e| e.to_string())?;
        let (Some(first), Some(last)) = (found.segments.first(), found.segments.last()) else {
            return Ok(String::new());
        };
        // From the first word to the last, pauses between them kept.
        let start = (first.start_sample.max(0) as usize).min(pcm.len());
        let end = (last.end_sample.max(0) as usize).clamp(start, pcm.len());
        let mut options = SessionOptions::default();
        options.n_threads = self.threads;
        let mut session = self.asr.session_with(&options).map_err(|e| e.to_string())?;
        let transcript = session.run(&pcm[start..end], &RunOptions::default()).map_err(|e| e.to_string())?;
        Ok(transcript.text.trim().to_string())
    }
}
