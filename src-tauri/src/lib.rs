//! Empyrean Gate backend. The frame-generation engine, audio analysis, sACN output,
//! and web/WS server all run here, independent of any UI. The Tauri window is an
//! optional shell (skipped in `--headless` mode) whose webview is just another
//! WebSocket client of the local server.

pub mod addressing;
pub mod agent;
pub mod audio;
pub mod autostart;
pub mod badapple;
pub mod badapple_convert;
pub mod badapple_source;
pub mod config;
pub mod diagnostics;
pub mod discovery;
pub mod engine;
pub mod firewall;
pub mod doom;
pub mod game;
pub mod geometry;
pub mod guardrails;
pub mod layers;
pub mod lightpath;
pub mod logging;
pub mod media;
pub mod patch;
pub mod peer;
pub mod display;
pub mod power;
pub mod prolink_analysis;
pub mod prolink_db;
pub mod prolink_sim;
pub mod protocol;
pub mod proxied_server;
pub mod public;
pub mod pixlite_api;
pub mod public_server;
pub mod report;
pub mod rhythm;
pub mod sacn;
pub mod sacnwatch;
pub mod server;
pub mod session;
pub mod speech;
pub mod startup;
pub mod state;
pub mod taskbar;
pub mod testmode;
/// Windows-only: suppress the OS's touch feedback visuals on our windows.
#[cfg(target_os = "windows")]
pub mod touch;
pub mod updater;
pub mod videocache;
pub mod webview2;
pub mod windowstate;

use state::SharedState;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub struct Backend {
    pub state: Arc<SharedState>,
}

/// The exact executable a process runs from: its size and modification time.
///
/// Two launches of the same file match, and so does a promoted launcher copy
/// of it, because `std::fs::copy` (CopyFileExW) carries the source's mtime
/// across. A rebuilt binary does not match, even at the same version number, so
/// a dev build still takes over a running one. Hashing the file would be exact
/// but costs real time on a ~100 MB exe at every launch; this is free.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BuildIdentity {
    pub size: u64,
    pub mtime_ms: u64,
}

impl BuildIdentity {
    pub fn current() -> Option<Self> {
        let meta = std::env::current_exe().ok()?.metadata().ok()?;
        let mtime_ms = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as u64;
        Some(Self { size: meta.len(), mtime_ms })
    }
}

/// What the instance already holding our port says about itself.
struct RunningInstance {
    version: String,
    /// Absent on instances older than this field.
    exe: Option<BuildIdentity>,
    headless: bool,
}

/// Ask the instance holding the port who it is. `None` if it is too old to say
/// (pre-0.5.2), not an Empyrean Gate at all, or not answering.
fn running_instance(port: u16) -> Option<RunningInstance> {
    let mut resp = handover_agent()
        .get(format!("http://127.0.0.1:{port}/version"))
        .call()
        .ok()?;
    let body: serde_json::Value = resp.body_mut().read_json().ok()?;
    Some(RunningInstance {
        version: body["version"].as_str()?.to_owned(),
        exe: serde_json::from_value(body["exe"].clone()).ok(),
        headless: body["headless"].as_bool().unwrap_or(false),
    })
}

fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// What a fresh launch should do about an instance already on its port.
#[derive(Debug, PartialEq, Eq)]
enum LaunchDecision {
    /// Take over: the two-phase handover, then the old process exits.
    TakeOver,
    /// Leave the running one alone: bring its window forward and exit. The
    /// string is the log line saying why.
    Yield(String),
}

/// Pure, for tests. `ours` is this binary; `headless` is this launch's mode.
fn decide_launch(
    running: Option<&RunningInstance>,
    ours_version: &str,
    ours_exe: Option<BuildIdentity>,
    headless: bool,
) -> LaunchDecision {
    // Unknown (pre-0.5.2 or unreachable): take over, as every build always has.
    let Some(running) = running else {
        return LaunchDecision::TakeOver;
    };
    if let (Some(theirs), Some(mine)) = (parse_version(&running.version), parse_version(ours_version))
        && theirs > mine
    {
        // Taking over from a newer build is a downgrade, and if a show is
        // running it happens on the wire.
        return LaunchDecision::Yield(format!(
            "v{} is already running and this binary is v{ours_version}; \
             refusing to take over — that would downgrade a running show",
            running.version
        ));
    }
    let same_build = running.version == ours_version && running.exe.is_some() && running.exe == ours_exe;
    // A windowed launch over a headless instance of the same build still takes
    // over: the operator asked for a window, and a headless process has none
    // to bring forward.
    if same_build && !(running.headless && !headless) {
        return LaunchDecision::Yield(format!(
            "this exact build (v{ours_version}) is already running; \
             a second launch must not restart the show"
        ));
    }
    LaunchDecision::TakeOver
}

/// Ask the instance holding the port to bring its window forward. Best effort:
/// older instances have no such endpoint.
fn focus_running_instance(port: u16) {
    let _ = handover_agent()
        .post(format!("http://127.0.0.1:{port}/focus"))
        .send_empty();
}

/// Start every backend subsystem. UI-independent; returns immediately.
///
/// If another instance is already running on our port, take over from it: warm the
/// GPU engine first (sACN gated), ask the old instance to stop and hand back its
/// running state (config + layer phases), then start sending — the structure sees
/// at most a few frames of hold, and patterns continue without a visual jump.
/// The exceptions are an instance NEWER than us, or this exact build already
/// running: we bring its window forward and exit (see `decide_launch`).
pub fn start_backend(headless: bool) -> Backend {
    let cfg = config::load();
    let port = cfg.server.port;
    let handover_token = cfg.server.join_token.clone();
    let lan_server = cfg.server.bind != "127.0.0.1";
    let takeover = port_in_use(port);
    // A second launch either takes over or gets out of the way: focus the
    // running window and exit. Decided before any subsystem starts (and before
    // launch-at-login is re-pointed at this exe), so a launch that yields leaves
    // nothing behind. plans/single-instance.md has the history.
    if takeover {
        let running = running_instance(port);
        if let LaunchDecision::Yield(why) = decide_launch(
            running.as_ref(),
            &updater::effective_version(),
            BuildIdentity::current(),
            headless,
        ) {
            log::warn!("{why} (port {port}). Focusing the running instance and exiting.");
            focus_running_instance(port);
            std::process::exit(0);
        }
    }
    // Re-register at every launch so the Run key follows the current exe across
    // self-update binary swaps.
    autostart::sync(cfg.autostart);
    let state = SharedState::new(cfg);
    // Before the server can answer /version: a later launch reads it to decide
    // whether there is a window to bring forward.
    state.headless.store(headless, Ordering::SeqCst);
    // No instance may transmit until it either owns the control port or has
    // completed an authenticated handover from the process that does.
    state.sacn_hold.store(true, Ordering::SeqCst);
    // A follower is additionally silent until it either takes over as backup
    // or stops following. Held from the very first engine frame — the peer
    // task (spawned below) owns this flag from then on.
    {
        let cfg = state.config.read();
        if cfg.peer.leader_addr().is_some() {
            state.peer_hold.store(true, Ordering::SeqCst);
        } else if cfg.peer.allow_backup {
            let mut st = state.status.lock();
            st.peer.role = "leader".into();
            st.peer.detail = "Waiting for a backup to connect.".into();
        }
    }
    {
        let mut st = state.status.lock();
        st.interfaces = list_interfaces();
        st.version = updater::effective_version();
        st.firewall_pending = lan_server && firewall::rule_missing(port);
        let diagnostics = diagnostics::status();
        st.diagnostics_path = diagnostics.path;
        st.diagnostics_active = diagnostics.active;
        st.diagnostics_error = diagnostics.error;
    }
    let mut handover_committed = !takeover;
    if takeover {
        log::info!("port {port} is busy — attempting takeover of the running instance");
        state.sacn_hold.store(true, Ordering::SeqCst);
        // Remember that we displaced someone older: that is the signal that an
        // update put us here, and it is what licenses promoting over a launcher
        // we were never told about (see `updater::promote_over_discovered_launchers`).
        state.took_over_older.store(true, Ordering::SeqCst);
    }
    let remote_chains = audio::spawn(state.clone());
    rhythm::spawn(state.clone());
    engine::spawn(state.clone());
    badapple::spawn_load(state.clone());
    power::spawn(state.clone());
    display::spawn(state.clone());
    // Read-only listener; safe to start before the takeover dance, and useful
    // during it — the instance we are displacing is a peer on our own universes
    // and gets filtered out by CID like any other copy of us.
    sacnwatch::spawn(state.clone());
    // Keeps MAC-addressed controllers' IPs current (read-only probes).
    addressing::spawn(state.clone());

    if takeover {
        // Two-phase takeover. Phase 1 (old instance keeps sending): fetch its
        // running state and fully prepare — adopt config (sACN plan, buffers) and
        // phases, then let a few frames flow through the render+readback pipeline
        // so we could send *immediately*. Phase 2: commit — the old instance
        // quiesces (acked), returns fresh phases (drift correction), and exits;
        // we ungate sACN and the very next engine tick sends. Wire gap ≈ 1-2
        // frame periods.
        wait_for_engine(&state, std::time::Duration::from_secs(8));
        let t0 = std::time::Instant::now();
        let prepared = match fetch_handover_state(port, &handover_token) {
            Ok(grant) => {
                log::info!("takeover phase 1: adopted running state; warming pipeline");
                *state.layer_phases.lock() = grant.layer_phases;
                state.phases_transplanted.store(true, Ordering::SeqCst);
                // The old process still owns config.json and its .tmp/.bak names.
                // Adopt in memory only; it has already persisted this snapshot.
                *state.config.write() = grant.config;
                state.bump_config();
                wait_frames(&state, 3, std::time::Duration::from_secs(2));
                true
            }
            Err(e) => {
                log::warn!("old instance has no prepare endpoint ({e}); single-phase takeover");
                false
            }
        };
        match commit_handover(port, &handover_token) {
            Ok(grant) => {
                *state.layer_phases.lock() = grant.layer_phases;
                state.phases_transplanted.store(true, Ordering::SeqCst);
                if !prepared {
                    *state.config.write() = grant.config;
                    state.bump_config();
                }
                // Only the COMMIT grant's sequence number is authoritative: it is
                // read after the old instance acked its final send, whereas the
                // phase-1 value goes stale while that instance keeps transmitting
                // through our warm-up. Set before `sacn_hold` is lifted below, and
                // consumed by the engine immediately before its first send.
                if let Some(seq) = grant.sacn_sequence {
                    state.sacn_resume_sequence.store(seq, Ordering::SeqCst);
                    state.sacn_resume_pending.store(true, Ordering::SeqCst);
                }
                // The predecessor was covering a lost leader as the BACKUP
                // transmitter. Continue that too (a self-update mid-failover
                // must not go dark); the peer task reads this at startup and
                // keeps `peer_hold` released until the leader reclaims.
                if grant.backup_transmitting && state.config.read().peer.leader_addr().is_some() {
                    log::info!("predecessor was transmitting as a backup; continuing that role");
                    state.peer_transmitting.store(true, Ordering::SeqCst);
                    state.peer_hold.store(false, Ordering::SeqCst);
                }
                log::info!(
                    "takeover committed in {:.0} ms total; resuming sACN",
                    t0.elapsed().as_secs_f32() * 1000.0
                );
                handover_committed = true;
            }
            Err(e) => {
                log::warn!("takeover commit failed ({e}); waiting for the old process to let go");
                // The old process may simply be slow to exit. If it is still
                // holding the port AND answering after that, it is alive and
                // refused us (or never got the message): it keeps the show, we
                // get out of the way. Lingering here — window open, a second
                // engine rendering its own copy of the show — is how a show
                // machine ended up with four gate windows. Only a holder that
                // has stopped answering altogether is waited out, since nothing
                // else will ever replace it.
                if !wait_for_port_release(port, TAKEOVER_COMMIT_GRACE)
                    && running_instance(port).is_some()
                {
                    log::warn!(
                        "the instance on port {port} is still running and answering after \
                         a failed takeover; focusing it and exiting rather than lingering \
                         as a second instance"
                    );
                    focus_running_instance(port);
                    std::process::exit(0);
                }
                log::warn!(
                    "holding sACN until the old process releases the control port"
                );
            }
        }
        if handover_committed {
            state.sacn_hold.store(false, Ordering::SeqCst);
        }
    }

    server::spawn(state.clone(), remote_chains);
    peer::spawn(state.clone());
    if state.sacn_hold.load(Ordering::SeqCst) {
        let recovery = state.clone();
        std::thread::Builder::new()
            .name("control-port-gate".into())
            .spawn(move || {
                // Phase 1: owning the control port proves any old local
                // process has released it.
                while !recovery.server_bound.load(Ordering::SeqCst) {
                    if recovery.shutdown.load(Ordering::Relaxed)
                        || !recovery.sacn_hold.load(Ordering::SeqCst)
                    {
                        return; // shutdown, or a handover path cleared the hold
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                // Phase 2, leaders that allow a backup only: after an outage
                // the backup may be transmitting our CID right now. Never
                // fight it — hold until the wire has been silent for a
                // moment (sacnwatch needs a beat to join and listen), or
                // until the reclaim over the peer link clears the hold for
                // us. Unicast-only rigs hear nothing either way; for them
                // this is a fixed short grace window for the backup to
                // connect and be reclaimed.
                if recovery.config.read().peer.allow_backup {
                    let grace = std::time::Instant::now();
                    let mut announced = false;
                    while !recovery.shutdown.load(Ordering::Relaxed) {
                        if !recovery.sacn_hold.load(Ordering::SeqCst) {
                            return; // the reclaim handshake finished the job
                        }
                        let heard = recovery.own_cid_heard_within(2_000);
                        if !heard && grace.elapsed() >= std::time::Duration::from_millis(2_500) {
                            break;
                        }
                        if heard && !announced {
                            announced = true;
                            let from = recovery.own_cid_heard_from.lock().clone();
                            log::info!(
                                "our sACN identity is live on the wire from {from} — \
                                 holding output until the backup is reclaimed"
                            );
                            let mut st = recovery.status.lock();
                            st.peer.role = "leader".into();
                            st.peer.detail =
                                format!("Backup at {from} is transmitting — waiting to reclaim.");
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    if recovery.shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                }
                log::info!("control port acquired; enabling configured sACN output");
                recovery.sacn_hold.store(false, Ordering::SeqCst);
            })
            .expect("spawn takeover recovery thread");
    }
    updater::spawn(state.clone());
    Backend { state }
}

/// How long a failed takeover waits for the old process to exit on its own
/// before deciding it is alive and leaving it be.
const TAKEOVER_COMMIT_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// True once nothing is listening on `port` any more; false if it is still
/// taken when `timeout` runs out.
fn wait_for_port_release(port: u16, timeout: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if !port_in_use(port) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    !port_in_use(port)
}

fn port_in_use(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_millis(300),
    )
    .is_ok()
}

fn wait_for_engine(state: &SharedState, timeout: std::time::Duration) {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        {
            let st = state.status.lock();
            if !st.gpu_name.is_empty() || st.gpu_error.is_some() {
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    log::warn!("engine warm-up timed out; proceeding with takeover anyway");
}

fn handover_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(5)))
        .build()
        .into()
}

fn fetch_handover_state(port: u16, token: &str) -> anyhow::Result<protocol::HandoverGrant> {
    let mut resp = handover_agent()
        .get(format!("http://127.0.0.1:{port}/handover/state"))
        .header("X-Empyrean-Handover", token)
        .call()?;
    Ok(resp.body_mut().read_json::<protocol::HandoverGrant>()?)
}

fn commit_handover(port: u16, token: &str) -> anyhow::Result<protocol::HandoverGrant> {
    let mut resp = handover_agent()
        .post(format!("http://127.0.0.1:{port}/handover"))
        .header("X-Empyrean-Handover", token)
        .send_empty()?;
    Ok(resp.body_mut().read_json::<protocol::HandoverGrant>()?)
}

/// Wait until the engine has rendered `n` more frames (pipeline warm with the
/// adopted config) or the timeout passes.
fn wait_frames(state: &SharedState, n: u64, timeout: std::time::Duration) {
    let start = std::time::Instant::now();
    let base = state.frames_rendered.load(Ordering::Relaxed);
    while state.frames_rendered.load(Ordering::Relaxed) < base + n && start.elapsed() < timeout {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Give the engine a moment to put E1.31 stream-termination packets on the wire
/// before the process goes away. Without this, `run` returns straight into process
/// teardown and the rig is left holding its last frame until the receivers time out.
fn await_sacn_terminate(state: &SharedState) {
    let start = std::time::Instant::now();
    while !state.sacn_terminated.load(Ordering::SeqCst)
        && start.elapsed() < std::time::Duration::from_millis(500)
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Local IPv4 interfaces as "name — ip" for the sACN interface picker.
fn list_interfaces() -> Vec<String> {
    match local_ip_address::list_afinet_netifas() {
        Ok(ifas) => ifas
            .into_iter()
            .filter(|(_, ip)| ip.is_ipv4() && !ip.is_loopback())
            .map(|(name, ip)| format!("{name} — {ip}"))
            .collect(),
        Err(e) => {
            log::warn!("cannot enumerate network interfaces: {e}");
            Vec::new()
        }
    }
}

/// The port the local web/WS server listens on — the webview client asks for this.
#[tauri::command]
fn backend_info(state: tauri::State<'_, Backend>) -> serde_json::Value {
    let cfg = state.state.config.read();
    serde_json::json!({ "wsPort": cfg.server.port })
}

/// Park until Ctrl+C or a shutdown (e.g. a successor took over), then let sACN
/// close its streams cleanly rather than leaving the rig on its last frame.
fn park_until_shutdown(state: &SharedState) {
    while !state.shutdown.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    await_sacn_terminate(state);
}

/// Where to send someone whose desktop window could not be created. Loopback,
/// not the LAN address: this is read off the screen of the machine it names.
#[cfg(windows)]
fn web_ui_url(state: &SharedState) -> String {
    format!("http://localhost:{}", state.config.read().server.port)
}

pub fn run(headless: bool, promote_to: Option<std::path::PathBuf>) {
    logging::init();
    // Before any window exists: keeps ONE taskbar button across self-updates,
    // which otherwise run from a new file each time and get a new button.
    taskbar::set_app_identity();
    log::info!(
        "Empyrean Gate v{} starting from {}",
        updater::CURRENT_VERSION,
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "<unknown>".into())
    );
    let diagnostics = diagnostics::init();
    if diagnostics.active {
        log::info!("persistent diagnostics: {}", diagnostics.path);
    } else {
        log::warn!(
            "persistent diagnostics unavailable at {}: {}",
            diagnostics.path,
            diagnostics.error
        );
    }
    let backend = start_backend(headless);
    let state = backend.state.clone();
    state.headless.store(headless, Ordering::SeqCst);

    // A self-update spawned us from a versioned sibling; take the launcher's
    // place now that the takeover is done and the old process has let go of it.
    // Off the startup path — the copy retries for a few seconds.
    match promote_to {
        Some(target) => {
            std::thread::spawn(move || updater::promote_over(&target));
        }
        // Updated *from* a binary too old to tell us where it lives (pre-0.5.2).
        // Work it out instead, so escaping an old version never needs a manual
        // install. Gated on having displaced an older instance — see the guard's
        // docs for why that is the safe condition.
        None if state.took_over_older.load(Ordering::SeqCst) => {
            std::thread::spawn(updater::promote_over_discovered_launchers);
        }
        None => {}
    }

    // Refresh the shortcut before updater cleanup removes an older versioned
    // executable that a previous launch may have targeted.
    let launch_at_startup = state.config.read().windows.launch_at_startup;
    startup::reconcile(launch_at_startup, headless).publish(&mut state.status.lock());
    if let Err(error) = startup::refresh_start_menu_shortcut() {
        log::warn!("could not refresh the existing Start-menu shortcut: {error:#}");
    }
    updater::cleanup_old_binaries();
    state.broadcast_state();

    if headless {
        log::info!("headless mode: no desktop window; web UI only");
        park_until_shutdown(&state);
        return;
    }

    // Windows 11 ships the WebView2 runtime; Windows 10 often does not, and a
    // portable exe has no installer to bootstrap it (see `webview2`). Asking
    // first turns a silent "no window ever appears" into a dialog that offers to
    // fix it — and when it cannot be fixed we carry on WITHOUT a window rather
    // than exiting, because the backend is the app: sACN and the web UI are
    // already up by this line, so the show does not care.
    #[cfg(windows)]
    if !webview2::ensure_runtime(&web_ui_url(&state)) {
        log::warn!("no desktop window; continuing headless with the web UI only");
        // So a self-update spawns its successor headless too — this machine
        // still will not be able to draw a window on the next launch.
        state.headless.store(true, Ordering::SeqCst);
        park_until_shutdown(&state);
        return;
    }

    // Survives the plugin's own exit-time write, which comes from a cache an
    // RDP session pollutes and our periodic guard cannot reach.
    let local_geometry = windowstate::LocalGeometry::new();
    let geometry_for_guard = local_geometry.clone();

    tauri::Builder::default()
        .manage(backend)
        // Persists per-label window geometry (position/size/maximized) across
        // restarts — and across versions, since the state file lives in the app
        // config dir. Combined with stable aux labels, a self-update handover
        // brings every window back where it was.
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .invoke_handler(tauri::generate_handler![
            backend_info,
            open_aux,
            confirm_close,
            cancel_close,
            set_close_guard_ready
        ])
        .setup(move |app| {
            use tauri::Manager;
            // The show display is a touch screen: kill the OS contact visuals on
            // every window (again shortly after, once WebView2 has created the
            // child HWNDs that touch input actually lands on).
            harden_touch_visuals(app.handle());
            // And the shell's own many-finger gestures, which minimize the
            // fullscreen app mid-show (asked for in plans/empyrean-gate.md's
            // "Windows shell gestures" section, since approved).
            #[cfg(target_os = "windows")]
            touch::disable_shell_touch_gestures();
            let touch_handle = app.handle().clone();
            std::thread::spawn(move || {
                for _ in 0..4 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let handle = touch_handle.clone();
                    let _ = touch_handle.run_on_main_thread(move || harden_touch_visuals(&handle));
                }
            });
            // Recreate the aux windows that were open last run (their geometry is
            // restored by the window-state plugin via their stable labels).
            let aux: Vec<String> = {
                let backend = app.state::<Backend>();
                let cfg = backend.state.config.read();
                cfg.windows.aux_open.clone()
            };
            for tab in aux {
                if let Err(e) = open_aux_window(app.handle(), &tab) {
                    log::warn!("could not restore '{tab}' window: {e}");
                }
            }
            // The handover exit path is process::exit, which skips graceful window
            // teardown — save window state periodically so at most ~5 s of window
            // moves can be lost.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                use tauri_plugin_window_state::{AppHandleExt, StateFlags};
                let mut skipping = false;
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    // An RDP session takes over the console and re-lays-out the
                    // window into its own virtual display — different size, DPI
                    // and no fullscreen. Saving that would overwrite the show
                    // geometry, so the gate display comes back windowed once the
                    // remote visit ends. Leave the last local layout on disk.
                    if session::is_remote() {
                        if !skipping {
                            skipping = true;
                            log::info!(
                                "remote session attached — holding window geometry, not saving"
                            );
                            // Disk still holds the show's layout at this instant;
                            // keep a copy to put back if we exit while remote.
                            geometry_for_guard.capture(&handle);
                        }
                        continue;
                    }
                    if skipping {
                        skipping = false;
                        log::info!("remote session gone — resuming window geometry saves");
                    }
                    let _ = handle.save_window_state(StateFlags::all());
                }
            });
            // A second launch that refused to take our port asks us to come
            // forward (POST /focus) — so a stale shortcut surfaces this window
            // instead of appearing to do nothing.
            let focus_handle = app.handle().clone();
            let focus_state = app.state::<Backend>().state.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    if focus_state.focus_requested.swap(false, Ordering::SeqCst) {
                        let handle = focus_handle.clone();
                        let _ = focus_handle.run_on_main_thread(move || {
                            if let Some(window) = handle.get_webview_window("main") {
                                let _ = window.unminimize();
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        });
                    }
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // A user closing an aux window removes it from the restore list;
            // process teardown fires Destroyed (not CloseRequested), so app exit
            // keeps the list intact.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                use tauri::Manager;
                if let Some(tab) = window.label().strip_prefix("aux-") {
                    let tab = tab.to_string();
                    let backend = window.app_handle().state::<Backend>();
                    backend.state.update_config(|c| {
                        c.windows.aux_open.retain(|t| *t != tab);
                    });
                }
                if window.label() == CLOSE_GRACE_LABEL {
                    // The grace prompt's own X means "stop now".
                    let backend = window.app_handle().state::<Backend>();
                    backend.state.close_grace_action.store(2, Ordering::SeqCst);
                    return;
                }
                // Only the LAST window can take the show down with it: closing
                // an extra window — main or aux — while others stay open is
                // never asked about. The process (and the engine) lives on
                // until every window is gone.
                let app_windows = window
                    .app_handle()
                    .webview_windows()
                    .into_keys()
                    .filter(|label| label != CLOSE_GRACE_LABEL)
                    .count();
                if app_windows > 1 {
                    return;
                }
                // Closing the last window kills the show: the engine stops, the
                // rig goes dark, and on a touch display the X is a few pixels
                // from the controls. While sACN is actually transmitting, the
                // close is refused and handed to the UI to confirm.
                //
                // FAIL-OPEN, deliberately. The close is only ever refused when a
                // UI has told us it is mounted and listening (`close_guard_ready`,
                // re-armed on every page load). A guard that can leave an operator
                // unable to close the app — because the webview did not load, or
                // the build has no guard in it — is worse than the accident it
                // prevents. Two rapid attempts also force it through, so there is
                // always a way out without Task Manager.
                use tauri::Emitter;
                let backend = window.app_handle().state::<Backend>();
                let armed = backend.state.close_guard_ready();
                let insisting = backend.state.close_attempted_recently();
                if backend.state.output_live()
                    && !backend.state.close_confirmed()
                    && armed
                    && !insisting
                {
                    api.prevent_close();
                    if let Err(e) = window.emit("close-requested", ()) {
                        log::warn!("close confirmation could not reach the UI ({e}); closing");
                        backend.state.confirm_close();
                        let _ = window.close();
                    }
                } else if backend.state.output_live() && !armed {
                    log::info!("closing with sACN live: no UI is listening to confirm");
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(move |app, event| {
            // The last window closed on a live show (the user, not app.exit()):
            // hold the exit for a grace period behind a small "restart the
            // show?" window. The wire goes dark at once — the dialog promised
            // that — but the engine keeps rendering, so a resume is a fade-up
            // and a relaunch is never needed.
            if let tauri::RunEvent::ExitRequested { code: None, api, .. } = &event {
                use tauri::Manager;
                let state = app.state::<Backend>().state.clone();
                let show_was_live = state.output_live();
                let already = state.close_grace.load(Ordering::SeqCst);
                if show_was_live && !already {
                    api.prevent_exit();
                    begin_close_grace(app.clone(), state);
                    return;
                }
            }
            // The window-state plugin has just persisted its cache from its own
            // Exit handler — and tauri runs plugin handlers before this callback
            // — so this is the last word on what lands on disk.
            if matches!(event, tauri::RunEvent::Exit) && session::is_remote() {
                local_geometry.restore(app);
            }
        });

    state.shutdown.store(true, Ordering::SeqCst);
    await_sacn_terminate(&state);
}

/// Suppress the OS's touch feedback visuals on every window we own. Idempotent,
/// and called repeatedly at startup because the child HWNDs that WebView2 hosts
/// its content in (where touch input lands) appear after the window does.
#[cfg(target_os = "windows")]
fn harden_touch_visuals(app: &tauri::AppHandle) {
    use tauri::Manager;
    for window in app.webview_windows().values() {
        if let Ok(hwnd) = window.hwnd() {
            touch::disable_feedback_visuals(hwnd.0 as isize);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn harden_touch_visuals(_app: &tauri::AppHandle) {}

/// The UI's close-confirmation dialog is mounted and listening. Until this is
/// called the guard stays disarmed, so a webview that fails to load can never
/// leave the app unclosable. Re-armed on every page load, and dropped again on
/// unload so a reloading webview doesn't leave a stale arm behind.
#[tauri::command]
fn set_close_guard_ready(ready: bool, state: tauri::State<'_, Backend>) {
    state.state.set_close_guard_ready(ready);
}

/// The operator confirmed closing a live show: let the next close through and
/// ask for it. Goes through the normal close path so the engine still sends
/// E1.31 stream termination rather than leaving the rig on its last look.
/// Closes every window: the guard only ever fires from the last one.
#[tauri::command]
fn confirm_close(app: tauri::AppHandle, state: tauri::State<'_, Backend>) {
    use tauri::Manager;
    state.state.confirm_close();
    for (_, window) in app.webview_windows() {
        let _ = window.close();
    }
}

/// Label of the "restart the show?" window that follows the last close.
const CLOSE_GRACE_LABEL: &str = "close-grace";
/// How long that window stays up before the process exits for good.
const CLOSE_GRACE_SECS: u64 = 30;

/// The last window closed on a live show. Hold the wire dark, put up the grace
/// window (served by our own HTTP server, so it needs no Tauri API), and wait
/// for it to decide: resume brings the main window back and lets output fade
/// up again; exit — or the timer — ends the process the ordinary way.
fn begin_close_grace(app: tauri::AppHandle, state: Arc<SharedState>) {
    use tauri::Manager;
    state.close_grace.store(true, Ordering::SeqCst);
    state.close_grace_action.store(0, Ordering::SeqCst);
    let port = state.config.read().server.port;
    let url = format!("http://127.0.0.1:{port}/restart.html?secs={CLOSE_GRACE_SECS}");
    let built = tauri::WebviewWindowBuilder::new(
        &app,
        CLOSE_GRACE_LABEL,
        tauri::WebviewUrl::External(url.parse().expect("loopback url")),
    )
    .title("Empyrean Gate — show stopped")
    .inner_size(560.0, 320.0)
    .resizable(false)
    .always_on_top(true)
    .center()
    .zoom_hotkeys_enabled(false)
    .background_color(tauri::window::Color(0x0A, 0x08, 0x14, 0xFF))
    .build();
    if let Err(error) = built {
        // No prompt possible: behave exactly as before this existed.
        log::warn!("could not open the restart prompt ({error}); exiting");
        app.exit(0);
        return;
    }
    log::info!(
        "last window closed on a live show: output held dark, restart prompt up for {CLOSE_GRACE_SECS}s"
    );
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(CLOSE_GRACE_SECS);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let action = state.close_grace_action.swap(0, Ordering::SeqCst);
            if action == 1 {
                log::info!("restart prompt: resuming the show");
                // Re-arm the guard for the next accidental tap; the wire fades
                // back up on the engine's usual output-on ramp.
                state.cancel_close();
                state.close_grace.store(false, Ordering::SeqCst);
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || {
                    let main_cfg = handle.config().app.windows.first().cloned();
                    match main_cfg.map(|cfg| {
                        tauri::WebviewWindowBuilder::from_config(&handle, &cfg)
                            .and_then(|builder| builder.build())
                    }) {
                        Some(Ok(_)) => harden_touch_visuals(&handle),
                        Some(Err(error)) => log::error!("could not reopen the main window: {error}"),
                        None => log::error!("no main window configured to reopen"),
                    }
                    if let Some(prompt) = handle.get_webview_window(CLOSE_GRACE_LABEL) {
                        let _ = prompt.close();
                    }
                });
                return;
            }
            if action == 2 || std::time::Instant::now() >= deadline {
                log::info!("restart prompt: exiting for good");
                // Exit with a code so the ExitRequested handler lets it through.
                app.exit(0);
                return;
            }
        }
    });
}

/// They changed their mind — re-arm the guard for the next accidental tap.
#[tauri::command]
fn cancel_close(state: tauri::State<'_, Backend>) {
    state.state.cancel_close();
}

/// Create (or focus) the popped-out window for a tab, with a stable label so the
/// window-state plugin can restore its geometry. Records it for restore-on-start.
///
/// This command must remain async. Tauri documents a Windows WebView2 deadlock
/// when `WebviewWindowBuilder` is called from a synchronous command.
const AUX_TABS: &[&str] = &[
    "live", "ready", "media", "patch", "replay", "control", "games", "diagnose", "settings",
    // Diagnose's old name: pop-outs recorded before the rename still restore.
    "test",
];

fn valid_aux_tab(tab: &str) -> bool {
    AUX_TABS.contains(&tab)
}

#[tauri::command]
async fn open_aux(
    app: tauri::AppHandle,
    tab: String,
    state: tauri::State<'_, Backend>,
) -> Result<(), String> {
    use tauri::Manager;
    if !valid_aux_tab(&tab) {
        let error = format!("'{tab}' is not a valid Empyrean Gate tab");
        log::warn!("refused aux-window request: {error}");
        return Err(error);
    }
    let label = format!("aux-{tab}");
    if let Some(existing) = app.get_webview_window(&label) {
        existing
            .set_focus()
            .map_err(|error| format!("could not focus '{label}': {error}"))?;
        log::info!("focused existing aux window '{label}'");
        return Ok(());
    }
    log::info!("opening aux window '{label}'");
    if let Err(error) = open_aux_window(&app, &tab) {
        let detail = format!("could not create '{label}': {error}");
        log::error!("{detail}");
        return Err(detail);
    }
    state.state.update_config(|c| {
        if !c.windows.aux_open.contains(&tab) {
            c.windows.aux_open.push(tab.clone());
        }
    });
    Ok(())
}

fn open_aux_window(app: &tauri::AppHandle, tab: &str) -> tauri::Result<()> {
    let label = format!("aux-{tab}");
    // The hash is applied by an init script (a fragment inside WebviewUrl::App
    // paths does not survive URL conversion reliably).
    let builder =
        tauri::WebviewWindowBuilder::new(app, &label, tauri::WebviewUrl::App("index.html".into()))
            .title(format!("Empyrean Gate — {tab}"))
            .inner_size(900.0, 900.0)
            .zoom_hotkeys_enabled(false)
            // A webview paints white until the document's own background
            // applies — a bright flash against a dark app, and a permanently
            // white window if the page never loads at all.
            .background_color(tauri::window::Color(0x0A, 0x08, 0x14, 0xFF))
            .initialization_script(format!("if (!location.hash) location.hash = '#{tab}';"));
    // Do not set `additional_browser_args` here or on the configured main
    // window. WebView2 environments sharing one data directory must agree on
    // their environment options; overriding the arguments is a known trigger
    // for HRESULT 0x8007139F when a second webview is created. Wry supplies its
    // own safe defaults, and CSS handles overscroll for this app.
    builder.build()?;
    harden_touch_visuals(app);
    log::info!("opened aux window '{label}'");
    Ok(())
}

#[cfg(test)]
mod aux_window_tests {
    use super::{AUX_TABS, valid_aux_tab};

    #[test]
    fn only_known_tabs_can_become_window_labels() {
        for tab in AUX_TABS {
            assert!(valid_aux_tab(tab));
        }
        assert!(!valid_aux_tab(""));
        assert!(!valid_aux_tab("../settings"));
        assert!(!valid_aux_tab("live-2"));
    }
}

#[cfg(test)]
mod launch_decision_tests {
    use super::{BuildIdentity, LaunchDecision, RunningInstance, decide_launch};

    fn running(version: &str, exe: Option<BuildIdentity>, headless: bool) -> RunningInstance {
        RunningInstance { version: version.into(), exe, headless }
    }

    const BUILD: BuildIdentity = BuildIdentity { size: 100, mtime_ms: 5 };
    const REBUILT: BuildIdentity = BuildIdentity { size: 101, mtime_ms: 9 };

    fn yields(d: LaunchDecision) -> bool {
        matches!(d, LaunchDecision::Yield(_))
    }

    #[test]
    fn same_build_relaunch_yields_instead_of_restarting_the_show() {
        let r = running("0.18.0", Some(BUILD), false);
        assert!(yields(decide_launch(Some(&r), "0.18.0", Some(BUILD), false)));
        // A headless launch over a windowed one of the same build also yields.
        assert!(yields(decide_launch(Some(&r), "0.18.0", Some(BUILD), true)));
    }

    #[test]
    fn windowed_launch_takes_over_a_headless_instance_of_the_same_build() {
        let r = running("0.18.0", Some(BUILD), true);
        assert_eq!(decide_launch(Some(&r), "0.18.0", Some(BUILD), false), LaunchDecision::TakeOver);
        assert!(yields(decide_launch(Some(&r), "0.18.0", Some(BUILD), true)));
    }

    #[test]
    fn a_rebuilt_binary_at_the_same_version_still_takes_over() {
        let r = running("0.18.0", Some(BUILD), false);
        assert_eq!(decide_launch(Some(&r), "0.18.0", Some(REBUILT), false), LaunchDecision::TakeOver);
    }

    #[test]
    fn newer_running_instance_is_never_displaced() {
        let r = running("0.19.0", Some(REBUILT), true);
        assert!(yields(decide_launch(Some(&r), "0.18.0", Some(BUILD), false)));
    }

    #[test]
    fn older_or_unknown_instances_are_taken_over() {
        let older = running("0.17.0", None, false);
        assert_eq!(decide_launch(Some(&older), "0.18.0", Some(BUILD), false), LaunchDecision::TakeOver);
        // Same version but too old to report its build: can't prove it's us.
        let unidentified = running("0.18.0", None, false);
        assert_eq!(
            decide_launch(Some(&unidentified), "0.18.0", Some(BUILD), false),
            LaunchDecision::TakeOver
        );
        // Neither can a launch that can't read its own exe.
        let r = running("0.18.0", Some(BUILD), false);
        assert_eq!(decide_launch(Some(&r), "0.18.0", None, false), LaunchDecision::TakeOver);
        assert_eq!(decide_launch(None, "0.18.0", Some(BUILD), false), LaunchDecision::TakeOver);
    }
}
