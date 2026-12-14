//! Agent sessions: the crew's requests, each to an agent working on one
//! patch, run in the background and shown on every operator screen
//! (`ServerMsg::Agents`).
//!
//! The policy lives here, around the tools:
//! - A session works on one patch at a time, and two sessions never share
//!   one (`Agents::claims`).
//! - An agent never overwrites a patch it did not make. Its first change to
//!   one forks it; when that patch is on air, the fork takes its place
//!   without a crossfade, carrying on from its timers (Fork & edit live). The
//!   crew's patch stays in the library, and Undo puts it back.
//! - Undo takes back everything one request changed on air.
//! - Each request has a cost cap, and all of them together a nightly one.
//!
//! The off-air check before a change reaches air is the toolbox's
//! (`tools::Toolbox`, through `Host::audition`).

use super::anthropic::AnthropicMessages;
use super::gate::GateHost;
use super::model::{BoxFuture, Effort};
use super::run::{Conversation, Ending, Progress, run};
use super::tools::{Frame, Host, Toolbox, definitions, gate_guide};
use crate::patch::{self, PatchDoc, store::PatchSummary};
use crate::protocol::{ClientMsg, ServerMsg};
use crate::state::SharedState;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// Lines of transcript a session keeps for the panel.
const TRANSCRIPT: usize = 60;
/// Least time between two updates of one session's streamed words to the
/// clients.
const BROADCAST_EVERY: Duration = Duration::from_millis(150);

static SYSTEM: LazyLock<String> = LazyLock::new(gate_guide);
static TOOLS: LazyLock<Vec<Value>> = LazyLock::new(definitions);

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Line {
    /// The person who asked, or the agent.
    pub who: String,
    pub text: String,
    /// Unix milliseconds.
    pub at_ms: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Target {
    pub id: String,
    pub name: String,
}

/// One session as the operator screens see it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AgentInfo {
    pub id: u32,
    pub name: String,
    /// The patch it has open.
    pub target: Option<Target>,
    pub busy: bool,
    /// What it is doing now ("thinking", "running edit_patch", "stopping").
    pub doing: String,
    /// What it is saying, or how its last request ended.
    pub last: String,
    pub spent_usd: f64,
    pub can_undo: bool,
    pub transcript: Vec<Line>,
}

/// One change on air, and how to take it back.
#[derive(Debug, Clone)]
enum UndoStep {
    /// Put this patch back on air (`None`: the layer stack).
    OnAir(Option<String>),
    /// Store this version of a patch again (it rebuilds live when on air).
    Restore(Box<PatchDoc>),
}

/// What one request changed on air.
struct Changes {
    steps: Vec<UndoStep>,
    /// What was on air when it finished: Undo refuses once that changed.
    air_after: Option<String>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// The night a moment belongs to: nights run noon to noon, local time.
fn night_of(now: chrono::NaiveDateTime) -> chrono::NaiveDate {
    (now - chrono::Duration::hours(12)).date()
}

/// The tools' host for one session: the gate, plus the policy above.
pub struct SessionHost {
    gate: GateHost,
    session: u32,
    /// Patches this session made (it may change them in place).
    made: Mutex<HashSet<String>>,
    /// What the running request changed on air, in order.
    steps: Mutex<Vec<UndoStep>>,
}

impl SessionHost {
    fn new(gate: GateHost, session: u32) -> Self {
        Self { gate, session, made: Mutex::new(HashSet::new()), steps: Mutex::new(Vec::new()) }
    }

    fn agents(&self) -> &Agents {
        &self.gate.state.agents
    }

    fn free(&self, id: &str) -> Result<(), String> {
        match self.agents().claims.lock().get(id) {
            Some(other) if *other != self.session => {
                Err(format!("Agent {other} is working on that patch: ask it, or close it first"))
            }
            _ => Ok(()),
        }
    }

    /// Hold `id`, and let go of what this session held before.
    fn claim(&self, id: &str) -> Result<(), String> {
        let mut claims = self.agents().claims.lock();
        if let Some(other) = claims.get(id).filter(|s| **s != self.session) {
            return Err(format!("Agent {other} is working on that patch: ask it, or close it first"));
        }
        claims.retain(|_, s| *s != self.session);
        claims.insert(id.to_string(), self.session);
        Ok(())
    }

    /// The first change to a patch this session did not make: store the
    /// change as a fork, and when the original is on air put the fork in
    /// its place.
    async fn fork(&self, doc: &mut PatchDoc) -> Result<Option<String>, String> {
        let source = doc.id.clone();
        let state = &self.gate.state;
        *doc = patch::store::fork(&patch::store::patches_dir(), doc)?;
        self.made.lock().insert(doc.id.clone());
        self.claim(&doc.id)?;
        self.gate.library_changed();
        if self.gate.on_air().as_deref() != Some(source.as_str()) {
            return Ok(None);
        }
        let id = doc.id.clone();
        state.recorder.event("patch_activate", &self.gate.name, json!({ "id": id, "fork_of": source }));
        crate::server::record_performance(state, &ClientMsg::PatchActivate { id: Some(id.clone()) }, true);
        let epoch = state.patch_epoch.load(Ordering::SeqCst);
        *state.patch_landed.lock() = None;
        *state.patch_fork.lock() = Some((id.clone(), source.clone()));
        state.update_config(|c| c.active_patch = Some(id.clone()));
        self.steps.lock().push(UndoStep::OnAir(Some(source)));
        self.gate.landed(&id, epoch).await
    }
}

impl Host for SessionHost {
    fn patches(&self) -> Vec<PatchSummary> {
        self.gate.patches()
    }

    fn load(&self, id: &str) -> Result<PatchDoc, String> {
        self.free(id)?;
        let doc = self.gate.load(id)?;
        self.claim(id)?;
        Ok(doc)
    }

    fn save<'a>(&'a self, doc: &'a mut PatchDoc) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            if doc.id.is_empty() {
                let built = self.gate.save(doc).await?;
                self.made.lock().insert(doc.id.clone());
                self.claim(&doc.id)?;
                return Ok(built);
            }
            self.free(&doc.id)?;
            if !self.made.lock().contains(&doc.id) {
                return self.fork(doc).await;
            }
            if self.gate.on_air().as_deref() == Some(doc.id.as_str()) {
                let before = self.gate.load(&doc.id)?;
                self.steps.lock().push(UndoStep::Restore(Box::new(before)));
            }
            self.claim(&doc.id)?;
            self.gate.save(doc).await
        })
    }

    fn on_air(&self) -> Option<String> {
        self.gate.on_air()
    }

    fn put_on_air<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.free(id)?;
            let before = self.gate.on_air();
            if before.as_deref() == Some(id) {
                return Ok(());
            }
            self.gate.put_on_air(id).await?;
            self.steps.lock().push(UndoStep::OnAir(before));
            Ok(())
        })
    }

    fn geometry(&self) -> (usize, usize, f32) {
        self.gate.geometry()
    }

    fn capture(&self, frames: usize, interval: f32, warmup: f32) -> BoxFuture<'_, Result<Vec<Frame>, String>> {
        self.gate.capture(frames, interval, warmup)
    }

    fn audition<'a>(&'a self, doc: &'a PatchDoc, seconds: f32) -> BoxFuture<'a, Result<Vec<Frame>, String>> {
        self.gate.audition(doc, seconds)
    }
}

struct Work {
    toolbox: Toolbox<SessionHost>,
    conversation: Conversation,
    /// Per request, what it changed on air (the last is undone first).
    undo: Vec<Changes>,
}

pub struct Session {
    id: u32,
    info: Mutex<AgentInfo>,
    cancel: AtomicBool,
    work: Arc<tokio::sync::Mutex<Work>>,
    last_broadcast: Mutex<Instant>,
}

#[derive(Default)]
struct Night {
    night: Option<chrono::NaiveDate>,
    spent: f64,
}

/// Every session, the patches they hold, and tonight's spend.
#[derive(Default)]
pub struct Agents {
    sessions: Mutex<Vec<Arc<Session>>>,
    next: AtomicU32,
    /// Patch id → the session working on it.
    claims: Mutex<HashMap<String, u32>>,
    night: Mutex<Night>,
    /// Whether a key is stored (read from disk once, then kept in step).
    key_set: Mutex<Option<bool>>,
}

impl Agents {
    pub fn infos(&self) -> Vec<AgentInfo> {
        self.sessions.lock().iter().map(|s| s.info.lock().clone()).collect()
    }

    fn find(&self, id: u32) -> Result<Arc<Session>, String> {
        self.sessions
            .lock()
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| format!("There is no Agent {id}."))
    }

    fn spent_at(&self, now: chrono::NaiveDateTime) -> f64 {
        let mut night = self.night.lock();
        let tonight = night_of(now);
        if night.night != Some(tonight) {
            *night = Night { night: Some(tonight), spent: 0.0 };
        }
        night.spent
    }

    /// What the agents have spent tonight.
    pub fn spent_tonight(&self) -> f64 {
        self.spent_at(chrono::Local::now().naive_local())
    }

    fn add_spend(&self, usd: f64) {
        self.spent_tonight();
        self.night.lock().spent += usd;
    }

    pub fn key_set(&self) -> bool {
        *self
            .key_set
            .lock()
            .get_or_insert_with(|| super::key::load(&super::key::dir()).ok().flatten().is_some())
    }

}

/// The agents' state for the screens, voice included.
pub fn message(state: &SharedState) -> ServerMsg {
    let agents = &state.agents;
    ServerMsg::Agents {
        sessions: agents.infos(),
        key_set: agents.key_set(),
        spent_tonight_usd: agents.spent_tonight(),
        speech: state.speech.status(),
    }
}

fn broadcast(state: &SharedState) {
    let _ = state.events.send(message(state));
}

fn push_line(info: &mut AgentInfo, who: &str, text: &str) {
    info.transcript.push(Line { who: who.into(), text: text.into(), at_ms: now_ms() });
    let over = info.transcript.len().saturating_sub(TRANSCRIPT);
    info.transcript.drain(..over);
}

fn ending_text(ending: &Ending, reply: &str) -> String {
    match ending {
        Ending::Done => reply.to_string(),
        Ending::Stopped => "Stopped.".into(),
        Ending::Capped => "Stopped: it reached the cost cap.".into(),
        Ending::TooLong => "Stopped: it took too many steps.".into(),
        Ending::Declined { category: Some(c) } => format!("It declined that ({c})."),
        Ending::Declined { category: None } => "It declined that.".into(),
        Ending::CutOff => "It ran out of room mid-step; nothing from that step was applied.".into(),
        Ending::Failed(message) => format!("Failed: {message}"),
    }
}

/// Store or remove the Claude API key (the caller checks it is loopback).
pub fn set_key(state: &SharedState, key: Option<&str>) -> Result<(), String> {
    super::key::store(&super::key::dir(), key)?;
    *state.agents.key_set.lock() = Some(key.is_some_and(|k| !k.trim().is_empty()));
    broadcast(state);
    Ok(())
}

fn new_session(state: &Arc<SharedState>) -> Arc<Session> {
    let id = state.agents.next.fetch_add(1, Ordering::SeqCst) + 1;
    let name = format!("Agent {id}");
    let host = SessionHost::new(GateHost { state: state.clone(), name: name.clone() }, id);
    let session = Arc::new(Session {
        id,
        info: Mutex::new(AgentInfo {
            id,
            name,
            target: None,
            busy: false,
            doing: String::new(),
            last: String::new(),
            spent_usd: 0.0,
            can_undo: false,
            transcript: Vec::new(),
        }),
        cancel: AtomicBool::new(false),
        work: Arc::new(tokio::sync::Mutex::new(Work {
            toolbox: Toolbox::new(host),
            conversation: Conversation::default(),
            undo: Vec::new(),
        })),
        last_broadcast: Mutex::new(Instant::now()),
    });
    state.agents.sessions.lock().push(session.clone());
    session
}

/// What the agent is told about the gate with each request.
fn context<H: Host>(toolbox: &Toolbox<H>) -> String {
    let air = toolbox.host.on_air();
    match (air, toolbox.open()) {
        (Some(air), Some(open)) if air == open.id => format!("[On air, and open: \"{}\" ({air}).]", open.name),
        (air, open) => format!(
            "[On air: {}. Open: {}.]",
            air.map_or_else(|| "the layer stack (no patch)".into(), |a| format!("patch {a}")),
            open.map_or_else(|| "nothing".into(), |o| format!("\"{}\" ({})", o.name, o.id)),
        ),
    }
}

/// Ask an agent: `session` continues one, `None` starts a new one on the
/// patch on air. Returns the session's id; the work runs in the background
/// and reports through `ServerMsg::Agents`.
pub fn ask(state: &Arc<SharedState>, session: Option<u32>, text: &str, who: &str) -> Result<u32, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Say what to change.".into());
    }
    let key = super::key::load(&super::key::dir())?
        .ok_or("There is no Claude API key on this gate: set one in Settings → Access → AI.")?;
    let ai = state.config.read().ai.clone();
    let left = f64::from(ai.night_cap_usd) - state.agents.spent_tonight();
    if left <= 0.0 {
        return Err(format!("Tonight's AI budget (${:.2}) is spent.", ai.night_cap_usd));
    }
    let max_usd = f64::from(ai.request_cap_usd).min(left);
    let model = AnthropicMessages::new(key, ai.model)?;

    let session = match session {
        Some(id) => state.agents.find(id)?,
        None => new_session(state),
    };
    {
        let mut info = session.info.lock();
        if info.busy {
            return Err(format!("{} is still working: Stop it, or wait.", info.name));
        }
        info.busy = true;
        info.doing = "thinking".into();
        info.last.clear();
        push_line(&mut info, who, text);
    }
    session.cancel.store(false, Ordering::SeqCst);
    state.recorder.event("agent_ask", who, json!({ "agent": session.id, "text": text }));
    broadcast(state);

    let id = session.id;
    let state = state.clone();
    let prompt = format!("{who} says: {text}");
    tokio::spawn(async move {
        let mut work = session.work.lock().await;
        let Work { toolbox, conversation, undo } = &mut *work;
        // A new session starts on the patch on air.
        if conversation.messages.is_empty()
            && toolbox.open().is_none()
            && let Some(air) = toolbox.host.on_air()
            && let Ok(doc) = toolbox.host.load(&air)
        {
            toolbox.set_open(doc);
        }
        let words = format!("{}\n\n{prompt}", context(toolbox));
        let on = |p: Progress| {
            // Streamed words are throttled; a step (a tool starting or
            // ending, a note) always shows, however quickly the next follows.
            let step = !matches!(p, Progress::Text(_));
            {
                let mut info = session.info.lock();
                match p {
                    Progress::Text(t) => {
                        if info.doing != "writing" {
                            info.last.clear();
                        }
                        info.doing = "writing".into();
                        info.last.push_str(&t);
                    }
                    Progress::Note(n) => {
                        info.doing = "thinking".into();
                        info.last = n;
                    }
                    Progress::Tool(name) => info.doing = format!("running {name}"),
                    Progress::ToolDone { .. } => info.doing = "thinking".into(),
                }
            }
            let due = {
                let mut last = session.last_broadcast.lock();
                let due = step || last.elapsed() >= BROADCAST_EVERY;
                if due {
                    *last = Instant::now();
                }
                due
            };
            if due {
                broadcast(&state);
            }
        };
        toolbox.host.steps.lock().clear();
        let outcome = run(
            &model,
            &SYSTEM,
            &TOOLS,
            toolbox,
            conversation,
            &words,
            Effort::Medium,
            max_usd,
            &session.cancel,
            &on,
        )
        .await;
        let steps = std::mem::take(&mut *toolbox.host.steps.lock());
        if !steps.is_empty() {
            undo.push(Changes { steps, air_after: toolbox.host.on_air() });
        }
        let usd = outcome.usage.usd();
        state.agents.add_spend(usd);
        let target = toolbox.open().map(|d| Target { id: d.id.clone(), name: d.name.clone() });
        let can_undo = !undo.is_empty();
        drop(work);
        let name = {
            let mut info = session.info.lock();
            info.busy = false;
            info.doing.clear();
            info.spent_usd += usd;
            info.last = ending_text(&outcome.ending, &outcome.reply);
            info.target = target;
            info.can_undo = can_undo;
            let (name, last) = (info.name.clone(), info.last.clone());
            push_line(&mut info, &name, &last);
            name
        };
        log::info!("{name}: {:?} (${usd:.4})", outcome.ending);
        state.recorder.event("agent_done", &name, json!({ "agent": id, "usd": usd }));
        broadcast(&state);
    });
    Ok(id)
}

/// Stop a session's request: it answers what it left open, and stops.
pub fn stop(state: &SharedState, id: u32) -> Result<(), String> {
    let session = state.agents.find(id)?;
    if !session.info.lock().busy {
        return Ok(());
    }
    session.cancel.store(true, Ordering::SeqCst);
    session.info.lock().doing = "stopping".into();
    broadcast(state);
    Ok(())
}

/// Take back everything a session's last request changed on air. Refused
/// while it works, and once something else went on air since.
pub fn undo(state: &Arc<SharedState>, id: u32) -> Result<(), String> {
    let session = state.agents.find(id)?;
    let mut work = session
        .work
        .clone()
        .try_lock_owned()
        .map_err(|_| "It is still working: Stop it first.".to_string())?;
    let changes = work.undo.last().ok_or("There is nothing to undo.")?;
    if state.config.read().active_patch != changes.air_after {
        return Err("Something else went on air since, so undo it by hand.".into());
    }
    let changes = work.undo.pop().expect("checked above");
    let can_undo = !work.undo.is_empty();
    {
        let mut info = session.info.lock();
        info.busy = true;
        info.doing = "undoing".into();
    }
    broadcast(state);
    let state = state.clone();
    tokio::spawn(async move {
        let name = session.info.lock().name.clone();
        let gate = GateHost { state: state.clone(), name: name.clone() };
        let mut failed = None;
        for step in changes.steps.into_iter().rev() {
            let done = match step {
                UndoStep::Restore(mut doc) => gate.save(&mut doc).await.map(|_| ()),
                UndoStep::OnAir(Some(id)) => gate.put_on_air(&id).await,
                UndoStep::OnAir(None) => {
                    state.recorder.event("patch_activate", &name, json!({ "id": null }));
                    crate::server::record_performance(&state, &ClientMsg::PatchActivate { id: None }, true);
                    state.request_render_transition();
                    state.update_config(|c| c.active_patch = None);
                    Ok(())
                }
            };
            if let Err(e) = done {
                failed = Some(e);
                break;
            }
        }
        drop(work);
        {
            let mut info = session.info.lock();
            info.busy = false;
            info.doing.clear();
            info.can_undo = can_undo;
            info.last = match failed {
                None => "Undone.".to_string(),
                Some(e) => format!("Undo stopped part way: {e}"),
            };
            let line = info.last.clone();
            push_line(&mut info, &name, &line);
        }
        broadcast(&state);
    });
    Ok(())
}

/// End a session: it stops, and lets go of its patch.
pub fn close(state: &SharedState, id: u32) -> Result<(), String> {
    let session = state.agents.find(id)?;
    session.cancel.store(true, Ordering::SeqCst);
    state.agents.sessions.lock().retain(|s| s.id != id);
    state.agents.claims.lock().retain(|_, s| *s != id);
    broadcast(state);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(d: u32, h: u32) -> chrono::NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(h, 0, 0).unwrap()
    }

    #[test]
    fn a_night_runs_noon_to_noon() {
        assert_eq!(night_of(at(14, 20)), night_of(at(15, 3)));
        assert_ne!(night_of(at(14, 11)), night_of(at(14, 13)));
    }

    #[test]
    fn spend_starts_over_each_night() {
        let agents = Agents::default();
        assert_eq!(agents.spent_at(at(14, 20)), 0.0);
        agents.night.lock().spent += 3.5;
        assert_eq!(agents.spent_at(at(15, 2)), 3.5);
        assert_eq!(agents.spent_at(at(15, 13)), 0.0);
    }

    #[test]
    fn the_transcript_keeps_its_tail() {
        let mut info = AgentInfo {
            id: 1,
            name: "Agent 1".into(),
            target: None,
            busy: false,
            doing: String::new(),
            last: String::new(),
            spent_usd: 0.0,
            can_undo: false,
            transcript: Vec::new(),
        };
        for i in 0..TRANSCRIPT + 5 {
            push_line(&mut info, "Cam", &i.to_string());
        }
        assert_eq!(info.transcript.len(), TRANSCRIPT);
        assert_eq!(info.transcript[0].text, "5");
    }
}
