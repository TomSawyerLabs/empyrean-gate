//! Where the Bad Apple!! video comes from (plans/bad-apple.md, phase 2).
//!
//! The Gate fetches it itself at runtime, through the media resolver (yt-dlp
//! for provider pages, the same public-IP and redirect checks as every other
//! fetch), or takes an MP4 uploaded from the card. Either way the file is kept
//! as `source.mp4`: converted once into the frame pack the array shows
//! (`badapple_convert`), and served as-is to the phone that starts it, which
//! plays its audio (`/media/file/bad-apple-audio`).
//!
//! One job at a time, reported in `Status::bad_apple.job`; a failure stays on
//! the card (`job_error`) until the next attempt. With nothing stored and
//! `auto_download` on, the Gate fetches the configured source at startup and
//! keeps retrying while it has none, because venue internet comes and goes.

use crate::media::MediaResolver;
use crate::protocol::{BadAppleJob, BadAppleJobStage};
use crate::state::SharedState;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The id the audio is served under, beside the video cache's entries.
pub const AUDIO_MEDIA_ID: &str = "bad-apple-audio";
/// A source file bigger than this is not Bad Apple at any sensible quality.
pub const MAX_SOURCE_BYTES: u64 = 1024 * 1024 * 1024;
const RETRY: Duration = Duration::from_secs(10 * 60);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

pub fn source_path(dir: &Path) -> PathBuf {
    dir.join("source.mp4")
}

fn incoming_path(dir: &Path) -> PathBuf {
    dir.join("source.mp4.part")
}

/// Put the library's state into the status now (the frame loop also copies
/// it, on its own schedule) and tell every client.
pub fn publish(state: &SharedState) {
    let (video, error, audio, job, job_error) = {
        let library = state.bad_apple.lock();
        (library.video(), library.error.clone(), library.audio, library.job.clone(), library.job_error.clone())
    };
    {
        let mut status = state.status.lock();
        let ba = &mut status.bad_apple;
        ba.video = video;
        ba.error = error;
        ba.audio = audio;
        ba.job = job;
        ba.job_error = job_error;
    }
    state.broadcast_state();
}

/// The stored source, for the audio route.
pub fn audio_file() -> Option<(PathBuf, String)> {
    let path = source_path(&crate::badapple::data_dir());
    path.is_file().then(|| (path, "audio/mp4".to_string()))
}

/// Claim the one job slot, or say why not.
fn begin(state: &SharedState, stage: BadAppleJobStage) -> Result<(), String> {
    let mut library = state.bad_apple.lock();
    if let Some(job) = &library.job {
        return Err(format!("Bad Apple!! is busy ({}).", job.stage.describe()));
    }
    library.cancel.store(false, Ordering::Relaxed);
    library.job = Some(BadAppleJob { stage, fraction: 0.0 });
    library.job_error = None;
    drop(library);
    publish(state);
    Ok(())
}

/// Report progress, at most a few times a second.
struct Progress<'a> {
    state: &'a SharedState,
    last: Option<Instant>,
}

impl Progress<'_> {
    fn set(&mut self, stage: BadAppleJobStage, fraction: f32) {
        if self.last.is_some_and(|at| at.elapsed() < PROGRESS_EVERY) {
            return;
        }
        self.last = Some(Instant::now());
        self.state.bad_apple.lock().job = Some(BadAppleJob { stage, fraction });
        publish(self.state);
    }
}

fn finish(state: &SharedState, result: Result<(), String>) {
    {
        let mut library = state.bad_apple.lock();
        library.job = None;
        if let Err(e) = &result {
            log::error!("bad apple: {e}");
            library.job_error = Some(e.clone());
        }
    }
    let incoming = incoming_path(&crate::badapple::data_dir());
    if result.is_err() && incoming.exists() {
        if let Err(e) = std::fs::remove_file(&incoming) {
            log::warn!("bad apple: could not remove {}: {e}", incoming.display());
        }
    }
    publish(state);
}

/// Convert the file waiting in `source.mp4.part` and, if it converts,
/// install it and its pack together. Blocking: run off the async runtime.
fn convert_incoming(state: &SharedState, title: &str) -> Result<(), String> {
    let dir = crate::badapple::data_dir();
    let incoming = incoming_path(&dir);
    let cancel = state.bad_apple.lock().cancel.clone();
    let mut progress = Progress { state, last: None };
    let started = Instant::now();
    let bytes = crate::badapple_convert::convert(
        &incoming,
        title,
        &mut |f| progress.set(BadAppleJobStage::Converting, f),
        &cancel,
    )?;
    let pack = crate::badapple::store(&dir, &bytes)?;
    std::fs::rename(&incoming, source_path(&dir))
        .map_err(|e| format!("install {}: {e}", source_path(&dir).display()))?;
    log::info!(
        "bad apple: converted \"{title}\" in {:.1} s ({} frames)",
        started.elapsed().as_secs_f32(),
        pack.frames()
    );
    let mut library = state.bad_apple.lock();
    library.pack = Some(Arc::new(pack));
    library.error = None;
    library.audio = true;
    Ok(())
}

/// Fetch `url` (a provider page or a direct MP4) and convert it. Returns once
/// the job has started.
pub fn start_download(state: Arc<SharedState>, resolver: Arc<MediaResolver>, url: String) -> Result<(), String> {
    if url.trim().is_empty() {
        return Err("No source link is set for Bad Apple!!.".into());
    }
    begin(&state, BadAppleJobStage::Downloading)?;
    tokio::spawn(async move {
        let result = download(&state, &resolver, url.trim()).await;
        let result = match result {
            Ok(title) => {
                let converting = state.clone();
                tokio::task::spawn_blocking(move || convert_incoming(&converting, &title))
                    .await
                    .unwrap_or_else(|e| Err(format!("the conversion task failed: {e}")))
            }
            Err(e) => Err(e),
        };
        finish(&state, result);
    });
    Ok(())
}

async fn download(state: &SharedState, resolver: &MediaResolver, url: &str) -> Result<String, String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let cancel = state.bad_apple.lock().cancel.clone();
    let cancelled = || cancel.load(Ordering::Relaxed) || state.shutdown.load(Ordering::Relaxed);
    // Finding the video (yt-dlp) takes a while; Cancel shouldn't wait for it.
    // Dropping the resolve kills yt-dlp (kill_on_drop).
    let resolved = tokio::select! {
        resolved = resolver.resolve(url) => resolved.map_err(|e| format!("Could not find the video at {url}: {e:#}"))?,
        () = async {
            while !cancelled() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => return Err("Cancelled.".into()),
    };
    log::info!("bad apple: downloading \"{}\" ({})", resolved.title, resolved.resolved_by);
    let session = resolved.playback_url.rsplit('/').next().unwrap_or_default();
    let response = resolver
        .stream(session, None)
        .await
        .map_err(|e| format!("The download did not start: {e:#}"))?;
    let total = response.content_length().unwrap_or(0);
    if total > MAX_SOURCE_BYTES {
        return Err(format!("The video is {} MB; Bad Apple!! should be far smaller.", total / 1_000_000));
    }
    let dir = crate::badapple::data_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("create {}: {e}", dir.display()))?;
    let incoming = incoming_path(&dir);
    let mut file = tokio::fs::File::create(&incoming)
        .await
        .map_err(|e| format!("create {}: {e}", incoming.display()))?;
    let mut progress = Progress { state, last: None };
    let mut stream = response.bytes_stream();
    let mut bytes = 0u64;
    while let Some(chunk) = stream.next().await {
        if cancelled() {
            return Err("Cancelled.".into());
        }
        let chunk = chunk.map_err(|e| format!("The download broke off: {e}"))?;
        bytes += chunk.len() as u64;
        if bytes > MAX_SOURCE_BYTES {
            return Err("The download is over 1 GB; Bad Apple!! should be far smaller.".into());
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("write {}: {e}", incoming.display()))?;
        if total > 0 {
            progress.set(BadAppleJobStage::Downloading, bytes as f32 / total as f32);
        }
    }
    file.sync_all()
        .await
        .map_err(|e| format!("write {}: {e}", incoming.display()))?;
    log::info!("bad apple: downloaded {bytes} bytes");
    Ok(resolved.title)
}

/// Take an uploaded MP4 (streamed to disk, never held whole) and convert it.
pub async fn upload(
    state: Arc<SharedState>,
    title: String,
    body: axum::body::Body,
) -> Result<(), String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    begin(&state, BadAppleJobStage::Receiving)?;
    let received = async {
        let dir = crate::badapple::data_dir();
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("create {}: {e}", dir.display()))?;
        let incoming = incoming_path(&dir);
        let mut file = tokio::fs::File::create(&incoming)
            .await
            .map_err(|e| format!("create {}: {e}", incoming.display()))?;
        let mut stream = body.into_data_stream();
        let mut bytes = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("The upload broke off: {e}"))?;
            bytes += chunk.len() as u64;
            if bytes > MAX_SOURCE_BYTES {
                return Err("The file is over 1 GB; Bad Apple!! should be far smaller.".to_string());
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("write {}: {e}", incoming.display()))?;
        }
        file.sync_all()
            .await
            .map_err(|e| format!("write {}: {e}", incoming.display()))?;
        log::info!("bad apple: received \"{title}\" ({bytes} bytes)");
        Ok(())
    }
    .await;
    if let Err(e) = received {
        finish(&state, Err(e.clone()));
        return Err(e);
    }
    let converting = state.clone();
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || convert_incoming(&converting, &title))
            .await
            .unwrap_or_else(|e| Err(format!("the conversion task failed: {e}")));
        finish(&state, result);
    });
    Ok(())
}

/// Stop the running job between chunks or frames.
pub fn cancel(state: &SharedState) {
    state.bad_apple.lock().cancel.store(true, Ordering::Relaxed);
}

/// Remove the pack and the source.
pub fn remove(state: &SharedState) -> Result<(), String> {
    let dir = crate::badapple::data_dir();
    if state.bad_apple.lock().job.is_some() {
        return Err("Bad Apple!! is busy; cancel it first.".into());
    }
    crate::badapple::remove(&dir)?;
    let source = source_path(&dir);
    match std::fs::remove_file(&source) {
        Ok(()) => log::info!("bad apple: removed {}", source.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("remove {}: {e}", source.display())),
    }
    let mut library = state.bad_apple.lock();
    library.pack = None;
    library.error = None;
    library.audio = false;
    library.job_error = None;
    Ok(())
}

/// With nothing stored, fetch the configured source; retry while there is
/// still nothing (venue internet comes and goes).
pub async fn auto_fetch(state: Arc<SharedState>, resolver: Arc<MediaResolver>) {
    loop {
        let wanted = {
            let library = state.bad_apple.lock();
            let cfg = state.config.read();
            library.loaded
                && library.pack.is_none()
                && library.error.is_none()
                && library.job.is_none()
                && cfg.bad_apple.auto_download
                && !cfg.bad_apple.source_url.trim().is_empty()
        };
        if wanted {
            let url = state.config.read().bad_apple.source_url.clone();
            log::info!("bad apple: nothing stored; fetching {url}");
            if let Err(e) = start_download(state.clone(), resolver.clone(), url) {
                log::warn!("bad apple: {e}");
            }
        }
        if state.shutdown.load(Ordering::Relaxed) {
            return;
        }
        // Soon after startup (the loader may not have finished), then rarely.
        let loaded = state.bad_apple.lock().loaded;
        tokio::time::sleep(if loaded { RETRY } else { Duration::from_secs(2) }).await;
    }
}
