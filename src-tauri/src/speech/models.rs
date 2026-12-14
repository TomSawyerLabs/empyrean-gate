//! The speech model files: which ones (pinned to a revision and a hash, the
//! ones T3 Code ships), where they live (`speech-models/` next to
//! `config.json`), and fetching them from Hugging Face on first use.

use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub struct ModelFile {
    pub repo: &'static str,
    pub revision: &'static str,
    pub filename: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

impl ModelFile {
    fn url(&self) -> String {
        format!("https://huggingface.co/{}/resolve/{}/{}", self.repo, self.revision, self.filename)
    }

    pub fn path(&self, dir: &Path) -> PathBuf {
        dir.join(self.filename)
    }
}

/// Parakeet Unified English 0.6B: T3 Code's default for English dictation
/// (about 2 s of CPU per 30 s of speech). CC-BY-4.0.
pub const ASR: ModelFile = ModelFile {
    repo: "handy-computer/parakeet-unified-en-0.6b-gguf",
    revision: "7e948f21b7bdbac698d3318db9d350f1096f3b6c",
    filename: "parakeet-unified-en-0.6b-Q8_0.gguf",
    size: 731_357_568,
    sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
};

/// Silero VAD, to find where in a clip someone spoke. MIT.
pub const VAD: ModelFile = ModelFile {
    repo: "handy-computer/silero-vad-v6.2-gguf",
    revision: "97bbd75179f535e4708bccdf61e9278b8b60dfc7",
    filename: "silero-vad-v6.2-F32.gguf",
    size: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};

pub const ALL: [&ModelFile; 2] = [&VAD, &ASR];

pub fn dir() -> PathBuf {
    crate::config::config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("speech-models")
}

pub fn total_size() -> u64 {
    ALL.iter().map(|m| m.size).sum()
}

/// A file counts as present at its full size: it is only ever renamed into
/// place after its hash checked out.
fn present(m: &ModelFile, dir: &Path) -> bool {
    std::fs::metadata(m.path(dir)).is_ok_and(|md| md.len() == m.size)
}

pub fn all_present(dir: &Path) -> bool {
    ALL.iter().all(|m| present(m, dir))
}

/// Fetch every file not yet here. `progress(done, total)` counts bytes over
/// all of them.
pub async fn fetch_all(dir: &Path, progress: &(dyn Fn(u64, u64) + Send + Sync)) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    let total = total_size();
    let mut done = 0;
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    for m in ALL {
        if !present(m, dir) {
            fetch(&client, m, dir, done, total, progress).await?;
        }
        done += m.size;
        progress(done, total);
    }
    Ok(())
}

async fn fetch(
    client: &reqwest::Client,
    m: &ModelFile,
    dir: &Path,
    before: u64,
    total: u64,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
) -> Result<(), String> {
    let response = client
        .get(m.url())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("could not download {}: {e}", m.filename))?;
    let part = dir.join(format!("{}.part", m.filename));
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|e| format!("could not write {}: {e}", part.display()))?;
    let mut hash = Sha256::new();
    let mut got = 0u64;
    let mut last_report = 0u64;
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| format!("the download of {} broke off: {e}", m.filename))?;
        hash.update(&chunk);
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk)
            .await
            .map_err(|e| format!("could not write {}: {e}", part.display()))?;
        got += chunk.len() as u64;
        // About every 1% of the whole, so the screens are not flooded.
        if got - last_report > total / 100 {
            last_report = got;
            progress(before + got, total);
        }
    }
    tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| e.to_string())?;
    drop(file);
    let digest = format!("{:x}", hash.finalize());
    if got != m.size || digest != m.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{} did not match what it should be ({got} bytes, sha256 {digest}); nothing was kept",
            m.filename
        ));
    }
    std::fs::rename(&part, m.path(dir)).map_err(|e| format!("could not keep {}: {e}", m.filename))
}
