//! `Host` on the running gate: the patch library on disk, the engine's
//! active patch, and the frames it puts out.

use super::model::BoxFuture;
use super::tools::{Frame, Host};
use crate::patch::{self, PatchDoc, store::PatchSummary};
use crate::protocol::ServerMsg;
use crate::state::{Audition, SharedState};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How long a build may take before the agent is told it did not land.
const BUILD_WAIT: Duration = Duration::from_secs(20);

static AUDITION_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static AUDITION_SEQ: AtomicU64 = AtomicU64::new(1);

/// Takes an audition off the Ready bus when its run ends, however it ends.
struct ClearAudition<'a> {
    state: &'a SharedState,
    seq: u64,
}

impl Drop for ClearAudition<'_> {
    fn drop(&mut self) {
        let mut audition = self.state.audition.lock();
        if audition.as_ref().is_some_and(|a| a.seq == self.seq) {
            *audition = None;
        }
    }
}

pub struct GateHost {
    pub state: Arc<SharedState>,
    /// Who the timeline credits ("Agent 1").
    pub name: String,
}

impl GateHost {
    /// Wait for the engine to finish building `id` at `epoch` or later.
    pub(crate) async fn landed(&self, id: &str, epoch: u32) -> Result<Option<String>, String> {
        let start = Instant::now();
        loop {
            if let Some((built, at, error)) = self.state.patch_landed.lock().as_ref()
                && built == id
                && *at >= epoch
            {
                return Ok(error.clone());
            }
            if self.state.config.read().active_patch.as_deref() != Some(id) {
                return Err("something else went on air while it built".into());
            }
            if start.elapsed() > BUILD_WAIT {
                return Err(format!("the engine did not finish building it within {}s", BUILD_WAIT.as_secs()));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub(crate) fn library_changed(&self) {
        let _ = self.state.events.send(ServerMsg::Patches {
            patches: patch::store::list(&patch::store::patches_dir()),
        });
    }
}

impl Host for GateHost {
    fn patches(&self) -> Vec<PatchSummary> {
        patch::store::list(&patch::store::patches_dir())
    }

    fn load(&self, id: &str) -> Result<PatchDoc, String> {
        patch::store::load(&patch::store::patches_dir(), id)
    }

    fn save<'a>(&'a self, doc: &'a mut PatchDoc) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            let dir = patch::store::patches_dir();
            patch::store::save(&dir, doc)?;
            let relinked = patch::store::propagate_links(&dir, doc);
            let active = self.state.config.read().active_patch.clone();
            let live = active.filter(|a| *a == doc.id || relinked.iter().any(|r| r == a));
            let built = match live {
                Some(live) => {
                    let epoch = self.state.patch_epoch.fetch_add(1, Ordering::SeqCst) + 1;
                    self.landed(&live, epoch).await?
                }
                None => None,
            };
            self.library_changed();
            Ok(built)
        })
    }

    fn on_air(&self) -> Option<String> {
        self.state.config.read().active_patch.clone()
    }

    fn put_on_air<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // The same check as an operator's activation: it must compile.
            let doc = self.load(id)?;
            patch::codegen::compile(&doc)?;
            let before = self.on_air();
            if before.as_deref() == Some(id) {
                return Ok(());
            }
            self.state
                .recorder
                .event("patch_activate", &self.name, serde_json::json!({ "id": id }));
            // A recording replays it going on air.
            crate::server::record_performance(
                &self.state,
                &crate::protocol::ClientMsg::PatchActivate { id: Some(id.to_string()) },
                true,
            );
            let epoch = self.state.patch_epoch.load(Ordering::SeqCst);
            // An older build of this same patch must not answer for this one.
            *self.state.patch_landed.lock() = None;
            self.state.request_render_transition();
            self.state.update_config(|c| c.active_patch = Some(id.to_string()));
            // A patch that cannot build never replaces what plays: the
            // engine keeps it and points the config back at it.
            match self.landed(id, epoch).await? {
                None => Ok(()),
                Some(error) => Err(format!("it did not build, so it is not on air: {error}")),
            }
        })
    }

    fn geometry(&self) -> (usize, usize, f32) {
        let g = &self.state.config.read().geometry;
        (
            g.spokes as usize,
            g.pixels_per_spoke as usize,
            g.inner_radius_ft / g.outer_radius_ft.max(0.001),
        )
    }

    fn audition<'a>(&'a self, doc: &'a PatchDoc, seconds: f32) -> BoxFuture<'a, Result<Vec<Frame>, String>> {
        Box::pin(async move {
            // One candidate on the Ready bus at a time, whichever agent asks.
            let _turn = AUDITION_TURN.lock().await;
            let seq = AUDITION_SEQ.fetch_add(1, Ordering::SeqCst);
            // Subscribing is what makes the engine publish frames.
            let mut rx = self.state.preview.subscribe();
            *self.state.audition.lock() = Some(Audition { seq, doc: Arc::new(doc.clone()) });
            // However this ends, the Ready bus goes back to the operator.
            let _clear = ClearAudition { state: &self.state, seq };

            let start = Instant::now();
            loop {
                if let Some((done, error)) = self.state.audition_landed.lock().as_ref()
                    && *done == seq
                {
                    match error {
                        Some(error) => return Err(error.clone()),
                        None => break,
                    }
                }
                if start.elapsed() > BUILD_WAIT {
                    return Err(format!("it did not finish building within {}s", BUILD_WAIT.as_secs()));
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            let mut out: Vec<Frame> = Vec::new();
            let mut first: Option<Instant> = None;
            loop {
                let frame = match tokio::time::timeout(Duration::from_secs(3), rx.recv()).await {
                    Err(_) => return Err("the Ready bus is not putting out frames (is it paused?)".into()),
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(e)) => return Err(format!("no frames: {e}")),
                    Ok(Ok(f)) => f,
                };
                if frame.ready_audition != seq {
                    continue;
                }
                let at = *first.get_or_insert_with(Instant::now);
                let t = at.elapsed().as_secs_f32();
                if t > seconds {
                    break;
                }
                out.push(Frame { t, rgb: frame.ready_rgb.clone() });
            }
            Ok(out)
        })
    }

    fn capture(&self, frames: usize, interval: f32, warmup: f32) -> BoxFuture<'_, Result<Vec<Frame>, String>> {
        Box::pin(async move {
            // Subscribing is what makes the engine publish frames.
            let mut rx = self.state.preview.subscribe();
            tokio::time::sleep(Duration::from_secs_f32(warmup)).await;
            let start = Instant::now();
            let mut out = Vec::with_capacity(frames);
            for n in 0..frames {
                let due = start + Duration::from_secs_f32(interval * n as f32);
                tokio::time::sleep_until(due.into()).await;
                // The newest frame: skip what queued while we slept.
                let frame = loop {
                    match tokio::time::timeout(Duration::from_secs(3), rx.recv()).await {
                        Err(_) => return Err("the engine is not putting out frames".into()),
                        Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                        Ok(Err(e)) => return Err(format!("no frames: {e}")),
                        Ok(Ok(f)) if rx.is_empty() => break f,
                        Ok(Ok(_)) => continue,
                    }
                };
                out.push(Frame { t: start.elapsed().as_secs_f32(), rgb: frame.rgb.clone() });
            }
            if let Some(first) = out.first().map(|f| f.t) {
                for f in &mut out {
                    f.t -= first;
                }
            }
            Ok(out)
        })
    }
}
