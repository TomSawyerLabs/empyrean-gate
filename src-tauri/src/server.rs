//! HTTP + WebSocket server: serves the built web UI (embedded in the binary) and the
//! control protocol used by every client — the Tauri webview, LAN browsers, phones.
//!
//! Also hosts:
//! - `/qr.svg?data=...` — QR rendering for the connect dialog.
//! - `POST /bad-apple/upload`, `/download`, `/cancel`, `/remove` (loopback
//!   only) — the Bad Apple!! video the Gate fetches or is given, and converts
//!   (plans/bad-apple.md); its audio is `/media/file/bad-apple-audio`.
//! - `POST /handover` (loopback only) — lets a freshly-started backend take over:
//!   this instance stops its sACN output, hands back config + layer phases, and
//!   exits shortly after, so the successor can continue with visual continuity.
//!
//! Access control: clients identify with a persistent id. Revoked ids are refused
//! and kicked live. With `server.require_token` on, unknown ids must present the
//! join token (from the QR); loopback clients are always allowed.
//!
//! The frame loop never blocks on this server: frames arrive over a broadcast
//! channel and slow clients simply lag (dropped preview frames), never
//! back-pressuring the engine.

use crate::audio::RemoteChains;
use crate::config::ClientRecord;
use crate::media::{MediaResolver, ResolveRequest};
use crate::patch;
use crate::protocol::{
    BrowserAudioStream, ClientMsg, HandoverGrant, MINI_PREVIEW_MAGIC, MiniScalarRef, PREVIEW_MAGIC,
    READY_PREVIEW_MAGIC, ServerMsg, VIDEO_FRAME_MAGIC,
};
use crate::state::{MiniBatch, MiniKind, PreviewFrame, SharedState};
use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
use tower_http::cors::{Any, CorsLayer};

#[derive(rust_embed::Embed)]
#[folder = "../dist"]
pub(crate) struct Assets;

#[derive(Clone)]
struct Ctx {
    state: Arc<SharedState>,
    remote: RemoteChains,
    media: Arc<MediaResolver>,
    brc_http: reqwest::Client,
    /// For the site's submission queue (`/patch/submissions*`).
    site_http: reqwest::Client,
}

pub fn spawn(state: Arc<SharedState>, remote: RemoteChains) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("server".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(serve(state, remote));
        })
        .expect("spawn server thread")
}

async fn serve(state: Arc<SharedState>, remote: RemoteChains) {
    let (bind, port) = {
        let cfg = state.config.read();
        (cfg.server.bind.clone(), cfg.server.port)
    };
    let media = MediaResolver::new().expect("media resolver HTTP client");
    let brc_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("BRC API HTTP client");
    let site_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .expect("site HTTP client");
    let cache_media = media.clone();
    let ctx = Ctx {
        state: state.clone(),
        remote,
        media,
        brc_http,
        site_http,
    };
    let app = Router::new()
        .route("/health", get(health))
        .route("/ws", get(ws_upgrade))
        .route("/qr.svg", get(qr_svg))
        .route("/handover/state", get(handover_state))
        .route("/handover", post(handover))
        // Streamed to disk and capped by `badapple_source::MAX_SOURCE_BYTES`.
        .route(
            "/bad-apple/upload",
            post(bad_apple_upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/bad-apple/download", post(bad_apple_download))
        .route("/bad-apple/cancel", post(bad_apple_cancel))
        .route("/bad-apple/remove", post(bad_apple_remove))
        .route("/media/resolve", post(resolve_media))
        .route("/media/stream/{id}", get(stream_media))
        .route("/brc/event", post(brc_events))
        .route("/brc/camp", post(brc_camps))
        .route("/brc/camp/{uid}", post(brc_camp))
        .route("/patch/registry", get(patch_registry))
        .route("/patch/presets", get(patch_presets))
        .route("/patch/code-reference", get(patch_code_reference))
        .route("/patch/convert-to-code", post(patch_convert_to_code))
        .route("/patch/migrate", post(patch_migrate))
        .route("/patch/submissions", get(patch_submissions))
        .route("/patch/submissions/record", get(patch_submission_record))
        .route("/patch/submissions/decide", post(patch_submission_decide))
        .route("/media/file/{id}", get(serve_media_file))
        .route("/version", get(running_version))
        .route("/focus", post(focus_window))
        .route("/close-grace/resume", post(close_grace_resume))
        .route("/close-grace/exit", post(close_grace_exit))
        .route("/reports", get(list_reports))
        .route("/reports/{id}/{file}", get(serve_report_file))
        .route("/diagnostics/recent", post(recent_diagnostics))
        .fallback(get(serve_asset))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods([axum::http::Method::GET, axum::http::Method::POST])
                .allow_headers([header::CONTENT_TYPE, header::RANGE]),
        );
    // The same routes for a reverse proxy on this machine (`proxied_port`):
    // every request is re-addressed to the client the proxy names, so no one
    // arriving through it is the loopback operator.
    let behind_proxy = app
        .clone()
        .layer(axum::middleware::from_fn(crate::proxied_server::readdress))
        .with_state(ctx.clone());
    let app = app
        .layer(axum::middleware::from_fn_with_state(
            ctx.clone(),
            refuse_proxied_requests,
        ))
        .with_state(ctx);

    let addr = format!("{bind}:{port}");
    // Retry until shutdown: after a takeover the previous instance may need a
    // moment to exit. Giving up would leave the renderer/output alive but the
    // operator UI permanently unreachable.
    let mut attempt = 0u32;
    let listener = loop {
        match tokio::net::TcpListener::bind(&addr).await {
            Ok(listener) => break listener,
            Err(e) => {
                attempt = attempt.saturating_add(1);
                if attempt == 1 || attempt.is_power_of_two() {
                    log::error!("cannot bind web server on {addr}: {e}; retrying");
                }
                if state.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                tokio::time::sleep(if attempt < 40 {
                    Duration::from_millis(250)
                } else {
                    Duration::from_secs(1)
                })
                .await;
            }
        }
    };
    state.server_bound.store(true, Ordering::SeqCst);
    // Only the process that owns the control port may mutate the shared media
    // cache/config. During hot takeover the old and new binaries overlap briefly.
    tokio::spawn(crate::badapple_source::auto_fetch(state.clone(), cache_media.clone()));
    tokio::spawn(crate::videocache::run(state.clone(), cache_media));
    // The public floor: a second listener, started and stopped by its config
    // (Settings → Public floor) without a restart.
    tokio::spawn(crate::public_server::supervise(state.clone()));
    tokio::spawn(crate::proxied_server::serve(state.clone(), behind_proxy));
    log::info!("web UI + control server on http://{addr}");
    let shutdown_state = state.clone();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        while !shutdown_state.shutdown.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    if let Err(e) = server.await {
        log::error!("web server error: {e}");
    }
}

async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// Headers a reverse proxy adds when it forwards a request. Their presence
/// means the TCP peer is the proxy, not the client — and on this listener the
/// TCP peer being loopback is what makes a connection the operator.
const PROXY_HEADERS: [&str; 4] = ["x-forwarded-for", "cf-connecting-ip", "x-real-ip", "forwarded"];

/// True when the request came through a reverse proxy. Checked by name only:
/// a proxy that strips these would also be one that hides the client from the
/// per-IP caps, and that is a deployment to fix, not to tolerate.
pub(crate) fn is_proxied(headers: &HeaderMap) -> bool {
    PROXY_HEADERS.iter().any(|h| headers.contains_key(*h))
}

/// The operator listener must never sit behind a proxy (see
/// `ServerConfig::refuse_proxied`). A proxied request is answered with the
/// fix instead of being served as the operator.
async fn refuse_proxied_requests(
    State(ctx): State<Ctx>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if is_proxied(req.headers()) && ctx.state.config.read().server.refuse_proxied {
        let public_port = ctx.state.config.read().public.port;
        return (
            StatusCode::FORBIDDEN,
            format!(
                "This port is the operator console and treats proxied connections as untrusted.                  Point the reverse proxy at the public listener (port {public_port},                  Settings → Public floor) instead."
            ),
        )
            .into_response();
    }
    next.run(req).await
}

// ---------------------------------------------------------------------------
// Browser-decodable media proxy
// ---------------------------------------------------------------------------

fn client_authorized(state: &SharedState, addr: SocketAddr, client_id: &str, token: &str) -> bool {
    let cfg = state.config.read();
    if cfg.clients.iter().any(|c| c.id == client_id && c.revoked) {
        return false;
    }
    if addr.ip().is_loopback() || !cfg.server.require_token {
        return true;
    }
    cfg.clients.iter().any(|c| c.id == client_id)
        || (!token.is_empty() && guest_token_ok(&cfg.server, token))
}

/// Any token that admits a guest: the everyday join token, the long-term
/// staff (poster) token, or the admin token (which admits and promotes).
fn guest_token_ok(server: &crate::config::ServerConfig, token: &str) -> bool {
    !token.is_empty()
        && (token == server.join_token
            || (!server.staff_token.is_empty() && token == server.staff_token)
            || token == server.admin_token)
}

fn media_authorized(state: &SharedState, addr: SocketAddr, req: &ResolveRequest) -> bool {
    client_authorized(state, addr, &req.client_id, &req.token)
}

#[derive(Default, serde::Deserialize)]
struct MediaAccessQuery {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    token: String,
}

#[derive(serde::Deserialize)]
struct DiagnosticsRequest {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    token: String,
}

#[derive(serde::Deserialize)]
struct BrcApiRequest {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    token: String,
}

fn configured_brc_api_key() -> Option<String> {
    if let Ok(key) = std::env::var("BRC_API_KEY") {
        let key = key.trim().to_owned();
        if !key.is_empty() {
            return Some(key);
        }
    }
    let path = crate::config::config_path().with_file_name("brc-api-key");
    std::fs::read_to_string(path)
        .ok()
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
}

async fn brc_events(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::Json(req): axum::Json<BrcApiRequest>,
) -> Response {
    brc_api(
        &ctx,
        addr,
        req,
        "https://api.burningman.org/api/event?year=2026",
    )
    .await
}

async fn brc_camps(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::Json(req): axum::Json<BrcApiRequest>,
) -> Response {
    brc_api(
        &ctx,
        addr,
        req,
        "https://api.burningman.org/api/camp?year=2026",
    )
    .await
}

async fn brc_camp(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(uid): Path<String>,
    axum::Json(req): axum::Json<BrcApiRequest>,
) -> Response {
    if uid.is_empty() || uid.len() > 64 || !uid.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return (StatusCode::BAD_REQUEST, "invalid camp id").into_response();
    }
    brc_api(
        &ctx,
        addr,
        req,
        &format!("https://api.burningman.org/api/camp/{uid}"),
    )
    .await
}

async fn brc_api(ctx: &Ctx, addr: SocketAddr, req: BrcApiRequest, url: &str) -> Response {
    if !client_authorized(&ctx.state, addr, &req.client_id, &req.token) {
        return (StatusCode::FORBIDDEN, "BRC API access denied").into_response();
    }
    let api_key = if req.api_key.trim().is_empty() {
        configured_brc_api_key()
    } else {
        Some(req.api_key.trim().to_owned())
    };
    let Some(api_key) = api_key.filter(|key| key.len() <= 512) else {
        return (
            StatusCode::BAD_REQUEST,
            "Burning Man API key is not configured",
        )
            .into_response();
    };
    let upstream = match ctx
        .brc_http
        .get(url)
        .header("X-API-Key", api_key)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("Burning Man API could not be reached: {error}"),
            )
                .into_response();
        }
    };
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if upstream.content_length().unwrap_or(0) > 16 * 1024 * 1024 {
        return (
            StatusCode::BAD_GATEWAY,
            "Burning Man API response was too large",
        )
            .into_response();
    }
    match upstream.bytes().await {
        Ok(bytes) if bytes.len() <= 16 * 1024 * 1024 => Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Ok(_) => (
            StatusCode::BAD_GATEWAY,
            "Burning Man API response was too large",
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            format!("Burning Man API response failed: {error}"),
        )
            .into_response(),
    }
}

fn diagnostics_authorized(
    state: &SharedState,
    addr: SocketAddr,
    client_id: &str,
    token: &str,
) -> bool {
    let cfg = state.config.read();
    if cfg
        .clients
        .iter()
        .any(|client| client.id == client_id && client.revoked)
    {
        return false;
    }
    addr.ip().is_loopback() || guest_token_ok(&cfg.server, token)
}

async fn recent_diagnostics(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::Json(req): axum::Json<DiagnosticsRequest>,
) -> Response {
    if !diagnostics_authorized(&ctx.state, addr, &req.client_id, &req.token) {
        return (StatusCode::FORBIDDEN, "diagnostics access denied").into_response();
    }
    let (join_token, admin_token) = {
        let cfg = ctx.state.config.read();
        (
            cfg.server.join_token.clone(),
            cfg.server.admin_token.clone(),
        )
    };
    match crate::diagnostics::recent_text(&[&join_token, &admin_token, &req.token]) {
        Ok(text) => Response::builder()
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=empyrean-gate-diagnostics.txt",
            )
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(text))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not read diagnostics: {error}"),
        )
            .into_response(),
    }
}

/// The Games tab's Bad Apple import (plans/bad-apple.md): a frame pack the
/// browser built. Loopback only, like starting a game: what the array shows
/// is the Gate machine's call. Validated in full before it replaces anything.
#[derive(serde::Deserialize)]
struct BadAppleUploadQuery {
    #[serde(default)]
    title: String,
}

/// An MP4 from the card: stored, then converted on the Gate (progress in
/// the status). 202 once it is received.
async fn bad_apple_upload(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Query(query): Query<BadAppleUploadQuery>,
    body: axum::body::Body,
) -> Response {
    if !addr.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "Bad Apple!! is managed on the Gate machine.").into_response();
    }
    match crate::badapple_source::upload(ctx.state.clone(), query.title, body).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

/// Fetch the configured source now (the same job the startup fetch runs).
async fn bad_apple_download(State(ctx): State<Ctx>, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Response {
    if !addr.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "Bad Apple!! is managed on the Gate machine.").into_response();
    }
    let url = ctx.state.config.read().bad_apple.source_url.clone();
    match crate::badapple_source::start_download(ctx.state.clone(), ctx.media.clone(), url) {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => (StatusCode::CONFLICT, e).into_response(),
    }
}

async fn bad_apple_cancel(State(ctx): State<Ctx>, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Response {
    if !addr.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "Bad Apple!! is managed on the Gate machine.").into_response();
    }
    crate::badapple_source::cancel(&ctx.state);
    StatusCode::NO_CONTENT.into_response()
}

/// Remove the video, and stop the Gate fetching it again by itself.
async fn bad_apple_remove(State(ctx): State<Ctx>, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Response {
    if !addr.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "Bad Apple!! is managed on the Gate machine.").into_response();
    }
    match crate::badapple_source::remove(&ctx.state) {
        Ok(()) => {
            ctx.state.update_config(|cfg| cfg.bad_apple.auto_download = false);
            crate::badapple_source::publish(&ctx.state);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => (StatusCode::CONFLICT, e).into_response(),
    }
}

async fn resolve_media(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::Json(req): axum::Json<ResolveRequest>,
) -> Response {
    if !media_authorized(&ctx.state, addr, &req) {
        return (StatusCode::FORBIDDEN, "media access denied").into_response();
    }
    match ctx.media.resolve(&req.url).await {
        Ok(resolved) => axum::Json(resolved).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, format!("{e:#}")).into_response(),
    }
}

async fn stream_media(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    Query(access): Query<MediaAccessQuery>,
    headers: HeaderMap,
) -> Response {
    if !client_authorized(&ctx.state, addr, &access.client_id, &access.token) {
        return (StatusCode::FORBIDDEN, "media access denied").into_response();
    }
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let upstream = match ctx.media.stream(&id, range).await {
        Ok(response) => response,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("media stream error: {e:#}"),
            )
                .into_response();
        }
    };
    let status = upstream.status();
    let mut builder = Response::builder().status(status);
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::CACHE_CONTROL,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(value) = upstream.headers().get(&name) {
            builder = builder.header(name, value);
        }
    }
    builder
        .body(Body::from_stream(upstream.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Serve a playlist entry's media from disk: the cached download for URL entries
/// or the file itself for local ones. Single-range requests are honored — the
/// browser <video> element requires them for seeking.
async fn serve_media_file(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    Query(access): Query<MediaAccessQuery>,
    headers: HeaderMap,
) -> Response {
    if !client_authorized(&ctx.state, addr, &access.client_id, &access.token) {
        return (StatusCode::FORBIDDEN, "media access denied").into_response();
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    serve_media_file_ranged(ctx, id, range).await
}

async fn serve_media_file_ranged_entry(
    ctx: &Ctx,
    id: &str,
) -> Option<(std::path::PathBuf, String)> {
    if let Some(hit) = crate::videocache::cached_file(id) {
        return Some(hit);
    }
    // Bad Apple!!'s source, played as audio by the phone that starts it.
    if id == crate::badapple_source::AUDIO_MEDIA_ID {
        return crate::badapple_source::audio_file();
    }
    // Local-file entries stream straight from their configured path.
    let cfg = ctx.state.config.read();
    let entry = cfg.video.playlist.iter().find(|e| e.id == id)?;
    if entry.kind != crate::config::PlaylistKind::LocalFile {
        return None;
    }
    let path = std::path::PathBuf::from(&entry.source);
    path.is_file().then(|| {
        let content_type = match path.extension().and_then(|e| e.to_str()) {
            Some("webm") => "video/webm",
            Some("ogv") => "video/ogg",
            Some("mov") => "video/quicktime",
            _ => "video/mp4",
        };
        (path, content_type.to_string())
    })
}

async fn serve_media_file_ranged(ctx: Ctx, id: String, range: Option<String>) -> Response {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Some((path, content_type)) = serve_media_file_ranged_entry(&ctx, &id).await else {
        return (StatusCode::NOT_FOUND, "not cached or not a local file").into_response();
    };
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return (StatusCode::NOT_FOUND, "media file unreadable").into_response();
    };
    let total = match file.metadata().await {
        Ok(m) => m.len(),
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "stat failed").into_response(),
    };

    let (start, end) = match range.as_deref().and_then(|r| parse_range(r, total)) {
        Some(r) => r,
        None if range.is_some() => {
            return (StatusCode::RANGE_NOT_SATISFIABLE, "bad range").into_response();
        }
        None => (0, total.saturating_sub(1)),
    };
    let len = end - start + 1;
    if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "seek failed").into_response();
    }
    let mut data = vec![0u8; len as usize];
    if file.read_exact(&mut data).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response();
    }

    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len);
    if range.is_some() {
        builder = builder.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        );
    }
    builder
        .body(Body::from(data))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn parse_range(range: &str, total: u64) -> Option<(u64, u64)> {
    let spec = range.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        // Suffix range: last N bytes.
        let n: u64 = end_s.parse().ok()?;
        let start = total.saturating_sub(n);
        return (total > 0).then_some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    let end = if end_s.is_empty() {
        total.checked_sub(1)?
    } else {
        end_s.parse::<u64>().ok()?.min(total.saturating_sub(1))
    };
    (start <= end && start < total).then_some((start, end))
}

// ---------------------------------------------------------------------------
// Static assets, QR, handover
// ---------------------------------------------------------------------------

/// What version is running here. Deliberately tiny and unauthenticated: a
/// starting instance asks this BEFORE deciding whether to take the port, and it
/// must work even when the running instance is a different (older or newer)
/// build. Absent on instances older than v0.5.2, which the caller treats as
/// "unknown".
/// Who is holding the port, for a second launch deciding whether to take over.
/// `exe` identifies the exact build (see `crate::BuildIdentity`); `headless`
/// says whether there is a window a focus request could bring forward.
async fn running_version(State(ctx): State<Ctx>) -> Response {
    axum::Json(serde_json::json!({
        "version": crate::updater::effective_version(),
        "exe": crate::BuildIdentity::current(),
        "headless": ctx.state.headless.load(Ordering::SeqCst),
    }))
    .into_response()
}

/// Bring the running instance's window forward. Called by a second launch that
/// refused to take over, so double-clicking a stale shortcut surfaces the app
/// the operator already has rather than appearing to do nothing.
async fn focus_window(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !addr.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "focus is local-only").into_response();
    }
    ctx.state.focus_requested.store(true, Ordering::SeqCst);
    StatusCode::NO_CONTENT.into_response()
}

/// The "restart the show?" grace window (restart.html, served from here so it
/// needs no Tauri API) reporting its decision. Loopback-only, like /focus; the
/// Tauri layer polls `close_grace_action` and acts on the main thread.
async fn close_grace_resume(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !addr.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "local-only").into_response();
    }
    ctx.state.close_grace_action.store(1, Ordering::SeqCst);
    StatusCode::NO_CONTENT.into_response()
}

async fn close_grace_exit(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    if !addr.ip().is_loopback() {
        return (StatusCode::FORBIDDEN, "local-only").into_response();
    }
    ctx.state.close_grace_action.store(2, Ordering::SeqCst);
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------
// Feedback report bundles
// ---------------------------------------------------------------------------

/// Newest first. The UI lists these so a bundle can be pulled off the Gate
/// machine from any device instead of someone walking over with a USB stick.
async fn list_reports() -> Response {
    axum::Json(crate::report::list()).into_response()
}

/// Serve one file out of a bundle. Both path segments are validated: `id` must
/// look like an id we generated, and `file` must be one of the fixed names —
/// this endpoint is reachable by every LAN client.
async fn serve_report_file(Path((id, file)): Path<(String, String)>) -> Response {
    let content_type = match file.as_str() {
        "report.json" | "info.json" => "application/json",
        "frames.bin" => "application/octet-stream",
        "contact-sheet.png" => "image/png",
        _ => return (StatusCode::NOT_FOUND, "no such report file").into_response(),
    };
    if !crate::report::valid_id(&id) {
        return (StatusCode::BAD_REQUEST, "bad report id").into_response();
    }
    match tokio::fs::read(crate::report::reports_dir().join(&id).join(&file)).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, content_type)], bytes).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "no such report").into_response(),
    }
}

async fn serve_asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path).or_else(|| Assets::get("index.html")) {
        Some(file) => {
            let mime = mime_for(path);
            ([(header::CONTENT_TYPE, mime)], file.data).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            "UI assets not built into this binary. Run `bun run build` before `cargo build`, \
             or use the desktop app / vite dev server.",
        )
            .into_response(),
    }
}

pub(crate) fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" | "map" => "application/json",
        "wasm" => "application/wasm",
        "woff2" => "font/woff2",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

#[derive(serde::Deserialize)]
struct QrQuery {
    data: String,
}

async fn qr_svg(Query(q): Query<QrQuery>) -> Response {
    match qrcode::QrCode::new(q.data.as_bytes()) {
        Ok(code) => {
            let svg = code
                .render::<qrcode::render::svg::Color>()
                .min_dimensions(280, 280)
                .quiet_zone(true)
                .build();
            ([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, format!("QR error: {e}")).into_response(),
    }
}

/// Two-phase takeover, phase 1 (side-effect-free): a starting successor fetches the
/// running state early so it can fully prepare (adopt config, build its sACN plan,
/// fill its render pipeline) while THIS instance keeps sending.
async fn handover_state(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !handover_authorized(&ctx.state, addr, &headers) {
        return (StatusCode::FORBIDDEN, "handover authorization failed").into_response();
    }
    log::info!("handover state requested — a successor instance is preparing");
    let grant = HandoverGrant {
        config: ctx.state.config.read().clone(),
        layer_phases: ctx.state.layer_phases.lock().clone(),
        sacn_sequence: Some(ctx.state.sacn_sequence.load(Ordering::Relaxed)),
        backup_transmitting: ctx.state.peer_transmitting.load(Ordering::SeqCst),
    };
    axum::Json(grant).into_response()
}

/// Phase 2 (commit): stop sACN NOW — and wait for the engine loop to ACK that it
/// skipped a send, so the wire provably never has two sources — then hand back
/// fresh layer phases (drift correction for the successor) and exit shortly.
fn handover_authorized(state: &SharedState, addr: SocketAddr, headers: &HeaderMap) -> bool {
    if !addr.ip().is_loopback() {
        return false;
    }
    let supplied = headers
        .get("x-empyrean-handover")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let expected = state.config.read().server.join_token.clone();
    !expected.is_empty() && supplied == expected
}

async fn handover(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !handover_authorized(&ctx.state, addr, &headers) {
        return (StatusCode::FORBIDDEN, "handover authorization failed").into_response();
    }
    let state = ctx.state.clone();
    log::info!("handover commit — stopping sACN output");
    let t0 = Instant::now();
    state.leaving.store(true, Ordering::SeqCst);
    // Wait for the engine's quiesce ack (~1 frame period; cap in case the engine
    // thread is down, e.g. GPU error — then it wasn't sending anyway).
    while !state.sacn_quiesced.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_millis(150) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    log::info!(
        "sACN quiesced in {:.1} ms",
        t0.elapsed().as_secs_f32() * 1000.0
    );

    let grant = HandoverGrant {
        config: state.config.read().clone(),
        layer_phases: state.layer_phases.lock().clone(),
        // Read after the quiesce ack above, so this is provably the last sequence
        // number this instance will ever send.
        sacn_sequence: Some(state.sacn_sequence.load(Ordering::Relaxed)),
        backup_transmitting: state.peer_transmitting.load(Ordering::SeqCst),
    };

    // Exit from a plain thread, not the tokio runtime: setting `shutdown` tears the
    // runtime down (graceful server exit), which would cancel a tokio task before
    // it ever reached `process::exit` — leaving a zombie process.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        log::info!("handover complete; this instance is exiting");
        state.shutdown.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        std::process::exit(0);
    });

    axum::Json(grant).into_response()
}

/// The node-type palette for the patch editor — generated from the Rust
/// registry so the frontend can never drift from what codegen understands.
async fn patch_registry() -> Response {
    axum::Json(patch::registry::palette_json()).into_response()
}

/// What a Code node body may use, read off the shader lib and the
/// interpreter (`empyrean_patch::reference`): the editor's completion.
async fn patch_code_reference() -> Response {
    axum::Json(patch::reference::code_reference_json()).into_response()
}

#[derive(serde::Deserialize)]
struct ConvertToCodeBody {
    patch: patch::PatchDoc,
    node: String,
}

/// "Convert to Code": the node of the given patch becomes a Code node with
/// the same wires and a body that reproduces it (`empyrean_patch::convert`).
/// Pure: nothing is stored; the editor saves the result as an edit.
async fn patch_convert_to_code(axum::Json(body): axum::Json<ConvertToCodeBody>) -> Response {
    let mut doc = body.patch;
    patch::migrate::migrate(&mut doc);
    match patch::convert::convert(&mut doc, &body.node) {
        Ok(()) => axum::Json(doc).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

/// Built-in starter patches (immutable templates; the editor copies them).
async fn patch_presets() -> Response {
    axum::Json(patch::presets::presets()).into_response()
}

/// Upgrade a patch document to the current format without storing it (the
/// editor's Import uses it so it opens exactly what will be saved). Pure; no
/// state is touched.
async fn patch_migrate(axum::Json(mut doc): axum::Json<patch::PatchDoc>) -> Response {
    patch::migrate::migrate(&mut doc);
    axum::Json(doc).into_response()
}

// ---------------------------------------------------------------------------
// The playground's submissions (empyreangate.org)
// ---------------------------------------------------------------------------

/// One call to the site's admin API with the configured token. Loopback
/// only, like every patch edit, and through this backend rather than the
/// browser so the token stays in the config file on this machine. Returns
/// the site's status and body, or a ready-made refusal.
async fn site_request(
    ctx: &Ctx,
    addr: SocketAddr,
    method: reqwest::Method,
    path: &str,
    query: &[(&str, &str)],
    body: Option<serde_json::Value>,
) -> Result<(StatusCode, String), Response> {
    if !addr.ip().is_loopback() {
        return Err((
            StatusCode::FORBIDDEN,
            "submissions are reviewed on the Gate machine only",
        )
            .into_response());
    }
    let (base, token) = {
        let cfg = ctx.state.config.read();
        (
            cfg.submissions.site_url.trim_end_matches('/').to_string(),
            cfg.submissions.token.clone(),
        )
    };
    if base.is_empty() || token.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "No site token — set it under Settings → Submissions.",
        )
            .into_response());
    }
    let mut url = url::Url::parse(&format!("{base}{path}")).map_err(|e| {
        (StatusCode::SERVICE_UNAVAILABLE, format!("The site URL is not a URL: {e}")).into_response()
    })?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let mut req = ctx.site_http.request(method, url).bearer_auth(token);
    if let Some(body) = body {
        req = req
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    match req.send().await {
        Ok(res) => {
            let status = StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            Ok((status, res.text().await.unwrap_or_default()))
        }
        Err(e) => Err((StatusCode::BAD_GATEWAY, format!("Could not reach {base}: {e}")).into_response()),
    }
}

fn site_json(status: StatusCode, text: String) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], text).into_response()
}

/// The queue, newest first: the site's `GET /api/submissions`.
async fn patch_submissions(State(ctx): State<Ctx>, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Response {
    match site_request(&ctx, addr, reqwest::Method::GET, "/api/submissions", &[], None).await {
        Ok((status, text)) => site_json(status, text),
        Err(refusal) => refusal,
    }
}

#[derive(serde::Deserialize)]
struct SubmissionKey {
    key: String,
}

/// One submission, its patch upgraded to the current format, credited to
/// the sender and stripped of the sender's id, ready for the editor to open
/// as a new patch in this library.
async fn patch_submission_record(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Query(q): Query<SubmissionKey>,
) -> Response {
    let (status, text) =
        match site_request(&ctx, addr, reqwest::Method::GET, "/api/submissions", &[("key", &q.key)], None).await {
            Ok(v) => v,
            Err(refusal) => return refusal,
        };
    if !status.is_success() {
        return site_json(status, text);
    }
    let mut answer: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::BAD_GATEWAY, format!("The site's answer was not JSON: {e}")).into_response();
        }
    };
    let Some(submission) = answer.get_mut("submission").filter(|s| s.is_object()) else {
        return (StatusCode::BAD_GATEWAY, "The site's answer was not a submission.").into_response();
    };
    let raw_patch = submission.get_mut("patch").map(serde_json::Value::take).unwrap_or_default();
    let mut doc: patch::PatchDoc = match serde_json::from_value(raw_patch) {
        Ok(d) => d,
        Err(e) => {
            return (StatusCode::BAD_GATEWAY, format!("That submission's patch cannot be read: {e}")).into_response();
        }
    };
    patch::migrate::migrate(&mut doc);
    doc.id.clear();
    if doc.credit.is_empty() {
        doc.credit = submission.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
    }
    axum::Json(serde_json::json!({ "submission": submission, "patch": doc })).into_response()
}

/// Mark one used or declined: the site's `POST /api/submissions/decide`.
async fn patch_submission_decide(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    match site_request(&ctx, addr, reqwest::Method::POST, "/api/submissions/decide", &[], Some(body)).await {
        Ok((status, text)) => site_json(status, text),
        Err(refusal) => refusal,
    }
}

// ---------------------------------------------------------------------------
// WebSocket clients
// ---------------------------------------------------------------------------

async fn ws_upgrade(
    State(ctx): State<Ctx>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.max_message_size(4 * 1024 * 1024)
        .max_frame_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| client_task(ctx, socket, addr))
}

pub(crate) struct PreviewSub {
    pub(crate) min_interval: Duration,
    pub(crate) decimate: u32,
    pub(crate) include_ready: bool,
    pub(crate) last_sent: Instant,
    /// Program frames sent but not yet acked by the client. A ready-bus frame
    /// rides along with its program frame and is not counted separately.
    pub(crate) in_flight: u32,
    /// True once this connection has acked at least one frame. Clients running
    /// a bundle that predates PreviewAck never set it and stream exactly as
    /// before (wall-clock throttle only).
    pub(crate) acking: bool,
    pub(crate) last_ack: Instant,
}

/// Unacked program frames a remote client may have in flight. Small enough to
/// bound buffered latency to a few frame intervals even when venue WiFi is
/// queueing heavily; large enough that a healthy RTT never limits frame rate.
pub(crate) const PREVIEW_MAX_IN_FLIGHT: u32 = 3;
/// If acks stop this long (mid-reload, wedged tab), fall back to unthrottled
/// streaming rather than freezing the preview forever.
pub(crate) const PREVIEW_ACK_STALL: Duration = Duration::from_secs(3);

/// Per-connection mini-preview subscription. No slot rationing and no ack
/// flow: batches are small (a few KB at ≤10 Hz), throttled by `min_interval`,
/// and always describe the newest state, so a lagging client just skips.
struct MiniSub {
    min_interval: Duration,
    /// Samples along a spoke for Full detail cells (0: none).
    detail: u32,
    last_sent: Instant,
    /// Last `meta_epoch` announced to this client (None = never).
    announced: Option<u64>,
}

/// Leader-side state for a connection that upgraded itself to a peer backend
/// (a follower/backup instance) via `ClientMsg::PeerFollow`. Lives in the
/// connection's task — a peer that drops takes its role with it.
#[derive(Default)]
struct PeerConn {
    is_peer: bool,
    /// The backup role was granted: `peer.allow_backup` is on and this
    /// connection holds the (single) backup slot.
    backup: bool,
    version: String,
    armed: bool,
    /// The peer reports it is transmitting our CID (it covered an outage).
    transmitting: bool,
    /// Last message from the peer, for the status line.
    last_heard: Option<Instant>,
    reclaim: Reclaim,
}

/// The leader's half of the network reclaim handshake — the two-phase local
/// takeover, run over the peer's WebSocket, with the roles reversed: the
/// BACKUP has the live state and the returned leader asks for it back.
#[derive(Default, Clone, Copy, PartialEq)]
enum Reclaim {
    #[default]
    Idle,
    /// Sent `PeerReclaim{commit:false}`; the backup keeps transmitting while
    /// we adopt its state and warm our pipeline.
    AwaitingState(Instant),
    /// Sent `PeerReclaim{commit:true}`; awaiting the final, authoritative
    /// sequence number.
    AwaitingCommit(Instant),
}

impl Reclaim {
    fn started(&self) -> Option<Instant> {
        match self {
            Reclaim::Idle => None,
            Reclaim::AwaitingState(t) | Reclaim::AwaitingCommit(t) => Some(*t),
        }
    }
}

/// How stale a reclaim exchange may go before it is abandoned (the backup will
/// re-report `transmitting` and the handshake restarts).
const RECLAIM_TIMEOUT: Duration = Duration::from_secs(5);
/// Leader → peer heartbeat cadence. At 60 fps output this bounds a takeover's
/// sequence baseline to ~15 frames stale — well inside the sender's forward
/// jump margin of 32.
const PEER_PULSE_INTERVAL: Duration = Duration::from_millis(250);

/// Reflect the leader's side of the peer link into `status.peer` (mirrored to
/// every client of this instance at the next status tick).
fn publish_leader_peer(state: &SharedState, peer: &PeerConn, connected: bool, name: &str) {
    let mut status = state.status.lock();
    let p = &mut status.peer;
    p.role = "leader".into();
    p.connected = connected;
    p.armed = connected && peer.backup && peer.armed;
    p.transmitting = false; // leader-side view; the backup's own status says so
    p.peer_name = name.to_string();
    p.peer_version = peer.version.clone();
    p.last_seen_ms = peer
        .last_heard
        .map(|t| t.elapsed().as_secs_f32() * 1000.0)
        .unwrap_or(-1.0);
    p.detail = if !connected {
        "Backup disconnected.".into()
    } else if peer.transmitting {
        "Backup is transmitting — reclaiming the show.".into()
    } else if p.armed {
        "Backup connected and armed.".into()
    } else if peer.backup {
        "Backup connected; waiting for it to arm.".into()
    } else {
        "Follower connected (not a backup).".into()
    };
}

impl PreviewSub {
    /// Whether the flow-control gate allows sending the next frame now.
    /// The wall-clock fps throttle is checked separately by the caller.
    pub(crate) fn ack_gate_open(&self, is_local: bool, now: Instant) -> bool {
        if is_local || !self.acking || self.in_flight < PREVIEW_MAX_IN_FLIGHT {
            return true;
        }
        now.duration_since(self.last_ack) >= PREVIEW_ACK_STALL
    }

    pub(crate) fn note_ack(&mut self, now: Instant) {
        // Cap before decrementing so a client that resumes acking after a stall
        // (during which in_flight kept growing) recovers immediately.
        self.in_flight = self.in_flight.min(PREVIEW_MAX_IN_FLIGHT).saturating_sub(1);
        self.acking = true;
        self.last_ack = now;
    }
}

async fn client_task(ctx: Ctx, socket: WebSocket, addr: SocketAddr) {
    let state = ctx.state.clone();
    let mut events_rx = state.events.subscribe();
    let mut preview_rx = state.preview.subscribe();
    let mut minis_rx = state.minis.subscribe();
    let (mut tx, mut rx) = socket.split();

    let conn_id = state.conn_seq.fetch_add(1, Ordering::SeqCst);
    state.status.lock().clients += 1;
    let mut client_id = String::new();
    let mut authenticated = false;
    // This connection's last-announced access level; `Some` once hello landed.
    let mut last_admin: Option<bool> = None;
    let mut preview: Option<PreviewSub> = None;
    let mut minis: Option<MiniSub> = None;
    let mut announced_meta = (0u32, 0u32, 0u32);
    let mut queued_notified: Option<u32> = None;
    let mut peer = PeerConn::default();
    let mut pulse = tokio::time::interval(PEER_PULSE_INTERVAL);
    pulse.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pulse_seq: u64 = 0;
    // Loopback clients (the desktop window, aux windows, local browsers) are
    // exempt from preview-slot rationing: their frames never cross the NIC.
    let is_local = addr.ip().is_loopback();
    let max_preview =
        |state: &SharedState| state.config.read().server.max_preview_clients.max(1) as usize;
    // Load shedding: the operator's ceiling on remote preview rate, read live
    // so lowering it takes effect on subscriptions already streaming.
    let preview_floor = |state: &SharedState| {
        Duration::from_secs_f32(1.0 / state.config.read().server.preview_fps_cap.clamp(1, 60) as f32)
    };

    loop {
        tokio::select! {
            msg = rx.next() => {
                let Some(Ok(msg)) = msg else { break };
                match msg {
                    Message::Text(text) => {
                        match serde_json::from_str::<ClientMsg>(&text) {
                            Ok(m) => {
                                let is_hello = matches!(&m, ClientMsg::Hello { .. });
                                if !authenticated && !is_hello {
                                    let _ = deny(&mut tx, "Authenticate with hello before sending controls.").await;
                                    break;
                                }
                                if authenticated && is_hello {
                                    let _ = deny(&mut tx, "This connection is already authenticated.").await;
                                    break;
                                }
                                let mut reset_meta = false;
                                let is_peer_msg = matches!(
                                    &m,
                                    ClientMsg::PeerFollow { .. }
                                        | ClientMsg::PeerStatus { .. }
                                        | ClientMsg::PeerGrant { .. }
                                );
                                if is_peer_msg {
                                    if handle_peer_msg(&ctx, m, &mut peer, conn_id, &client_id, &mut tx).await.is_err() {
                                        break;
                                    }
                                } else if handle_msg(&ctx, m, &mut client_id, conn_id, addr, &mut preview, &mut minis, &mut reset_meta, &mut tx).await.is_err() {
                                    break;
                                }
                                if is_hello {
                                    authenticated = true;
                                    let admin = client_is_admin(&state, addr, &client_id);
                                    let hello = redact_for_remote(ServerMsg::State {
                                        config: Box::new(state.config.read().clone()),
                                        status: state.status.lock().clone(),
                                    }, is_local, admin, &client_id);
                                    if send_json(&mut tx, &hello).await.is_err() {
                                        break;
                                    }
                                    last_admin = Some(admin);
                                    if send_json(&mut tx, &ServerMsg::Role { admin }).await.is_err() {
                                        break;
                                    }
                                }
                                if reset_meta {
                                    announced_meta = (0, 0, 0);
                                }
                            }
                            Err(e) => {
                                let _ = send_json(&mut tx, &ServerMsg::Error {
                                    message: format!("bad message: {e}"),
                                }).await;
                            }
                        }
                    }
                    Message::Binary(bytes) => {
                        if authenticated {
                            handle_video_frame(&state, conn_id, &bytes);
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            ev = events_rx.recv() => {
                if !authenticated { continue; }
                // Live revocation: kicked within one event tick (status @2 Hz).
                if !client_id.is_empty() && is_revoked(&state, &client_id) {
                    let _ = send_json(&mut tx, &ServerMsg::Denied {
                        reason: "Access revoked by the operator.".into(),
                    }).await;
                    break;
                }
                // Live role changes (Clients-panel grant/withdraw, admin QR
                // scanned on another connection of the same device) reach the
                // UI on the same tick cadence as revocation.
                let admin = client_is_admin(&state, addr, &client_id);
                if last_admin.is_some_and(|prev| prev != admin) {
                    if send_json(&mut tx, &ServerMsg::Role { admin }).await.is_err() { break; }
                }
                if last_admin.is_some() { last_admin = Some(admin); }
                // Queue position updates for clients waiting on a preview slot.
                if preview.is_some() && !is_local {
                    let pos = state.preview_gate.lock().position(conn_id);
                    if pos != queued_notified {
                        queued_notified = pos;
                        let msg = ServerMsg::PreviewQueue { position: pos.unwrap_or(0) };
                        if send_json(&mut tx, &msg).await.is_err() { break; }
                    }
                }
                match ev {
                    Ok(ev) => {
                        let ev = redact_for_remote(ev, is_local, admin, &client_id);
                        if send_json(&mut tx, &ev).await.is_err() { break; }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
            frame = preview_rx.recv() => {
                if !authenticated { continue; }
                let frame = match frame {
                    Ok(f) => f,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                };
                let Some(sub) = preview.as_mut() else { continue };
                // Bandwidth rationing: only slot holders stream frames (loopback
                // clients are always allowed — no NIC involved).
                if !is_local {
                    let max = max_preview(&state);
                    if !state.preview_gate.lock().is_active(conn_id, max) { continue; }
                }
                let interval = if is_local { sub.min_interval } else { sub.min_interval.max(preview_floor(&state)) };
                if sub.last_sent.elapsed() < interval { continue; }
                // Latency gate: never let a slow link queue more than a few
                // frames. Skipping is free — the next broadcast frame is newer.
                if !sub.ack_gate_open(is_local, Instant::now()) { continue; }
                sub.last_sent = Instant::now();
                sub.in_flight = sub.in_flight.saturating_add(1);
                let meta = (frame.spokes, frame.pixels_per_spoke, sub.decimate);
                if meta != announced_meta {
                    announced_meta = meta;
                    let (outer, inner) = {
                        let g = &state.config.read().geometry;
                        (g.outer_radius_ft, g.inner_radius_ft)
                    };
                    let m = ServerMsg::PreviewMeta {
                        spokes: frame.spokes,
                        pixels: decimated_count(frame.pixels_per_spoke, sub.decimate),
                        decimate: sub.decimate,
                        outer_radius_ft: outer,
                        inner_radius_ft: inner,
                    };
                    if send_json(&mut tx, &m).await.is_err() { break; }
                }
                let bytes = encode_preview(&frame, sub.decimate);
                if tx.send(Message::Binary(bytes.into())).await.is_err() { break; }
                if sub.include_ready && !frame.ready_rgb.is_empty() {
                    let bytes = encode_preview_rgb(&frame, &frame.ready_rgb, sub.decimate, READY_PREVIEW_MAGIC);
                    if tx.send(Message::Binary(bytes.into())).await.is_err() { break; }
                }
            }
            _ = pulse.tick(), if peer.is_peer => {
                // Abandon a reclaim the backup never answered; it will
                // re-report `transmitting` and the handshake restarts.
                if peer.reclaim.started().is_some_and(|t| t.elapsed() > RECLAIM_TIMEOUT) {
                    log::warn!("peer reclaim timed out; will retry on the backup's next report");
                    peer.reclaim = Reclaim::Idle;
                }
                pulse_seq += 1;
                let transmitting = {
                    let cfg = state.config.read();
                    cfg.output.enabled
                        && !state.sacn_hold.load(Ordering::SeqCst)
                        && !state.peer_hold.load(Ordering::SeqCst)
                        && !state.leaving.load(Ordering::SeqCst)
                };
                let msg = ServerMsg::PeerPulse {
                    seq: pulse_seq,
                    sacn_sequence: state.sacn_sequence.load(Ordering::Relaxed),
                    transmitting,
                    layer_phases: state.layer_phases.lock().clone(),
                };
                if send_json(&mut tx, &msg).await.is_err() { break; }
                publish_leader_peer(&state, &peer, true, &client_name(&state, &client_id));
            }
            batch = minis_rx.recv() => {
                if !authenticated { continue; }
                let batch = match batch {
                    Ok(b) => b,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                };
                let Some(sub) = minis.as_mut() else { continue };
                if sub.announced != Some(batch.meta_epoch) {
                    sub.announced = Some(batch.meta_epoch);
                    let m = ServerMsg::MiniPreviewMeta {
                        spokes: batch.spokes,
                        pixels: batch.pixels,
                        patch_nodes: batch.patch_nodes.as_ref().clone(),
                        patch_scalars: batch
                            .patch_scalars
                            .iter()
                            .map(|(node, port)| MiniScalarRef {
                                node: node.clone(),
                                port: port.clone(),
                            })
                            .collect(),
                    };
                    if send_json(&mut tx, &m).await.is_err() { break; }
                }
                // Mode-flip clear batches (both lists empty) skip the throttle,
                // or a stale layer thumbnail could outlive a patch activation.
                let empty = batch.cells.is_empty() && batch.scalars.is_empty();
                if !empty && sub.last_sent.elapsed() < sub.min_interval { continue; }
                sub.last_sent = Instant::now();
                let bytes = encode_minis(&batch, sub.detail);
                if tx.send(Message::Binary(bytes.into())).await.is_err() { break; }
            }
        }
    }

    if minis.is_some() {
        state.mini_watchers.fetch_sub(1, Ordering::Relaxed);
    }

    if peer.is_peer {
        // Free the single backup slot if this connection held it, and surface
        // the loss — a leader whose backup vanished should say so.
        let _ =
            state
                .peer_backup_conn
                .compare_exchange(conn_id, 0, Ordering::SeqCst, Ordering::SeqCst);
        publish_leader_peer(&state, &peer, false, &client_name(&state, &client_id));
        log::info!(
            "peer backend disconnected ({}{})",
            client_name(&state, &client_id),
            if peer.backup {
                ", held the backup slot"
            } else {
                ""
            }
        );
    }

    {
        let max = max_preview(&state);
        state.preview_gate.lock().release(conn_id, max);
    }
    state.connected_clients.lock().remove(&conn_id);
    state.game_controller_left(conn_id);
    state.imu_left(conn_id);
    state.release_touches(conn_id);
    if state.stop_video(Some(conn_id)) {
        deactivate_video_audio(&ctx);
    }
    state.status.lock().clients -= 1;
}

/// Wait until the engine has rendered `n` more frames (the adopted config has
/// traversed render + readback) or the timeout passes. Async twin of
/// `lib.rs::wait_frames`, for use on the server runtime during a reclaim.
async fn wait_frames_async(state: &SharedState, n: u64, timeout: Duration) {
    let base = state.frames_rendered.load(Ordering::Relaxed);
    let start = Instant::now();
    while state.frames_rendered.load(Ordering::Relaxed) < base + n && start.elapsed() < timeout {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Peer-backend messages (`PeerFollow` / `PeerStatus` / `PeerGrant`) — handled
/// apart from `handle_msg` on purpose: the peer role is an explicit upgrade
/// with its own gates, never something a UI connection drifts into.
async fn handle_peer_msg(
    ctx: &Ctx,
    msg: ClientMsg,
    peer: &mut PeerConn,
    conn_id: u64,
    client_id: &str,
    tx: &mut WsSink,
) -> Result<(), ()> {
    let state = &ctx.state;
    peer.last_heard = Some(Instant::now());
    match msg {
        ClientMsg::PeerFollow { backup, version } => {
            let allow = state.config.read().peer.allow_backup;
            // One backup at a time: the slot is a connection serial, freed on
            // disconnect. Re-announcing on the same connection is idempotent.
            let granted = backup
                && allow
                && (state
                    .peer_backup_conn
                    .compare_exchange(0, conn_id, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                    || state.peer_backup_conn.load(Ordering::SeqCst) == conn_id);
            peer.is_peer = true;
            peer.backup = granted;
            peer.version = version;
            log::info!(
                "peer backend connected: {} v{} ({})",
                client_name(state, client_id),
                peer.version,
                match (backup, granted) {
                    (true, true) => "backup role granted",
                    (true, false) if !allow => "backup refused — not allowed in Settings",
                    (true, false) => "backup refused — another backup holds the slot",
                    (false, _) => "follower only",
                }
            );
            if backup && !granted {
                let reason = if allow {
                    "Another backup already holds the slot on this leader."
                } else {
                    "This leader does not allow a backup — enable it in Settings → Redundancy."
                };
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: reason.into(),
                    },
                )
                .await;
            }
            let welcome = ServerMsg::PeerWelcome {
                backup: granted,
                version: crate::updater::effective_version(),
            };
            if send_json(tx, &welcome).await.is_err() {
                return Err(());
            }
            publish_leader_peer(state, peer, true, &client_name(state, client_id));
        }
        ClientMsg::PeerStatus {
            armed,
            transmitting,
        } => {
            if !peer.is_peer {
                return Ok(()); // status before the upgrade: ignore quietly
            }
            peer.armed = armed;
            peer.transmitting = transmitting;
            // The reclaim trigger: we are back up but holding sACN (the
            // startup gate saw our CID on the wire, or is still in its grace
            // window), and our granted backup says it is the one transmitting.
            // Ask for the show back — the network mirror of a local takeover.
            if peer.backup
                && transmitting
                && state.sacn_hold.load(Ordering::SeqCst)
                && !state.leaving.load(Ordering::SeqCst)
                && peer.reclaim == Reclaim::Idle
            {
                log::info!("backup is transmitting; starting the two-phase reclaim");
                if send_json(tx, &ServerMsg::PeerReclaim { commit: false })
                    .await
                    .is_err()
                {
                    return Err(());
                }
                peer.reclaim = Reclaim::AwaitingState(Instant::now());
            }
            publish_leader_peer(state, peer, true, &client_name(state, client_id));
        }
        ClientMsg::PeerGrant { grant, commit } => {
            if !peer.is_peer || !peer.backup {
                return Ok(()); // a grant we never asked for changes nothing
            }
            match (peer.reclaim, commit) {
                (Reclaim::AwaitingState(t0), false) => {
                    // Phase 1: adopt the backup's running show (it keeps
                    // transmitting), warm our pipeline, then ask it to stop.
                    let HandoverGrant {
                        config,
                        layer_phases,
                        ..
                    } = *grant;
                    state.update_config(move |c| {
                        crate::config::adopt_show_config(c, config);
                    });
                    *state.layer_phases.lock() = layer_phases;
                    state.phases_transplanted.store(true, Ordering::SeqCst);
                    wait_frames_async(state, 3, Duration::from_secs(2)).await;
                    if send_json(tx, &ServerMsg::PeerReclaim { commit: true })
                        .await
                        .is_err()
                    {
                        return Err(());
                    }
                    peer.reclaim = Reclaim::AwaitingCommit(t0);
                }
                (Reclaim::AwaitingCommit(t0), true) => {
                    // Phase 2: the backup has quiesced (silently — no stream
                    // termination; this CID's stream is ours again). Its
                    // sequence number is authoritative the same way a local
                    // commit grant's is: read after its final send.
                    *state.layer_phases.lock() = grant.layer_phases;
                    state.phases_transplanted.store(true, Ordering::SeqCst);
                    if let Some(seq) = grant.sacn_sequence {
                        state.sacn_resume_sequence.store(seq, Ordering::SeqCst);
                        state.sacn_resume_pending.store(true, Ordering::SeqCst);
                    }
                    state.sacn_hold.store(false, Ordering::SeqCst);
                    peer.transmitting = false;
                    peer.reclaim = Reclaim::Idle;
                    log::info!(
                        "reclaimed the show from the backup in {:.0} ms; resuming sACN",
                        t0.elapsed().as_secs_f32() * 1000.0
                    );
                }
                _ => {
                    log::warn!("unexpected peer grant (commit={commit}); ignoring");
                }
            }
            publish_leader_peer(state, peer, true, &client_name(state, client_id));
        }
        _ => unreachable!("only peer messages are routed here"),
    }
    Ok(())
}

fn handle_video_frame(state: &SharedState, conn_id: u64, bytes: &[u8]) {
    if bytes.len() < 12 {
        return;
    }
    let magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    if magic != VIDEO_FRAME_MAGIC {
        return;
    }
    let width = u16::from_le_bytes(bytes[8..10].try_into().unwrap());
    let height = u16::from_le_bytes(bytes[10..12].try_into().unwrap());
    let _ = state.push_video_frame(conn_id, width, height, &bytes[12..]);
}

fn deactivate_video_audio(ctx: &Ctx) {
    let chains = ctx.remote.lock();
    for (key, chain) in chains.iter() {
        if matches!(key, crate::audio::BrowserAudioKey::Video) {
            chain.lock().deactivate(&ctx.state);
        }
    }
}

/// Whether this connection may drive the show (config, scenes, layers, masters,
/// test mode, updates). Loopback always may; a remote client needs the admin
/// flag on its record — earned by joining with the admin token, or granted from
/// the Clients panel.
/// A scene or stack swap replaces every layer and the masters: the layer
/// slews snap, and the masters go back to the automatic (Standard) rates, so a
/// slow per-slider limit doesn't drag the new scene's brightness in behind the
/// crossfade.
fn note_scene_change(state: &SharedState) {
    use crate::guardrails::{Control as C, GuardrailCfg};
    let mut rates = state.control_rates.lock();
    rates.restructure();
    let automatic = GuardrailCfg::default();
    rates.note_master(C::MasterBrightness, &automatic);
    rates.note_master(C::MasterSpeed, &automatic);
}

/// The guardrails a change from `client_id` carries (plans/guardrail-modes.md).
/// Unknown devices get the default level.
fn sender_guardrail(state: &SharedState, client_id: &str) -> crate::guardrails::GuardrailCfg {
    state
        .config
        .read()
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .map(|c| c.guardrail.clone())
        .unwrap_or_default()
}

/// Note what a full-config write changed in the controls a guardrail limits,
/// and clamp those changes to the sender's ranges.
fn note_config_write(
    state: &SharedState,
    old: &crate::config::AppConfig,
    new: &mut crate::config::AppConfig,
    by: &crate::guardrails::GuardrailCfg,
) {
    use crate::guardrails::Control as C;
    let mut rates = state.control_rates.lock();
    let (o, n) = (&old.render, &mut new.render);
    if o.master_brightness != n.master_brightness {
        rates.note_master(C::MasterBrightness, by);
    }
    if o.master_speed != n.master_speed {
        n.master_speed = by.clamp(C::MasterSpeed, n.master_speed);
        rates.note_master(C::MasterSpeed, by);
    }
    if o.floor_level != n.floor_level {
        rates.note_master(C::FloorLevel, by);
    }
    if o.master_hue_amount != n.master_hue_amount || o.master_hue_enabled != n.master_hue_enabled {
        rates.note_master(C::MasterHueAmount, by);
    }
    if let Some(((dlo, dhi), (slo, shi))) = by.walk_range() {
        if o.walk_depth != n.walk_depth {
            n.walk_depth = n.walk_depth.clamp(dlo, dhi);
        }
        if o.walk_speed != n.walk_speed {
            n.walk_speed = n.walk_speed.clamp(slo, shi);
        }
    }
    let same_shape = old.layers.len() == new.layers.len()
        && old.layers.iter().zip(&new.layers).all(|(a, b)| a.kind == b.kind);
    if same_shape {
        for (i, (a, b)) in old.layers.iter().zip(new.layers.iter_mut()).enumerate() {
            crate::guardrails::note_layer_edit(&mut rates, i, a, b, by);
        }
    } else {
        rates.restructure();
        for l in &mut new.layers {
            for c in crate::guardrails::LAYER_FIELDS {
                c.set(l, by.clamp(c, c.get(l)));
            }
        }
    }
}

fn client_is_admin(state: &SharedState, addr: SocketAddr, client_id: &str) -> bool {
    if addr.ip().is_loopback() {
        return true;
    }
    !client_id.is_empty()
        && state
            .config
            .read()
            .clients
            .iter()
            .any(|c| c.id == client_id && c.admin)
}

/// The show-control half of the protocol. Everything not listed here is a play
/// surface (drawing, effects, game input, patch params, previews, telemetry)
/// and stays open to every authenticated client. Messages with their own
/// stricter loopback-only gates (client administration, patch editing, game
/// mode) are not listed either — their handlers refuse remotes outright.
fn requires_admin(msg: &ClientMsg) -> bool {
    use ClientMsg as M;
    match msg {
        M::SetConfig { .. }
        | M::SetMaster { .. }
        | M::SetMasterHue { .. }
        // Kicking a misbehaving phone (and letting it back) is live show
        // control, not client administration: any admin may do it from the
        // roster. Token rotation, admin grants and forgetting stay loopback-only.
        | M::RevokeClient { .. }
        | M::UnrevokeClient { .. }
        | M::BlockPublic { .. }
        | M::UnblockPublic { .. }
        | M::ActivateStack { .. }
        | M::PrepareStack { .. }
        | M::TakeReady { .. }
        | M::PerformanceRecordStart { .. }
        | M::PerformanceRecordStop { .. }
        | M::PerformancePlay { .. }
        | M::SetSacnEnabled { .. }
        | M::AddLayer { .. }
        | M::UpdateLayer { .. }
        | M::RemoveLayer { .. }
        | M::MoveLayer { .. }
        | M::StartVideo { .. }
        | M::SetTestMode { .. }
        | M::SetTestConfig { .. }
        | M::DiscoverControllers
        | M::AuthorizeFirewall
        | M::InstallUpdate
        | M::SetLaunchAtStartup { .. }
        | M::AgentAsk { .. }
        | M::AgentStop { .. }
        | M::AgentUndo { .. }
        | M::AgentClose { .. }
        | M::AgentList
        | M::SpeechPrepare
        | M::Transcribe { .. }
        | M::LightReport => true,
        // Stopping your own video is cleanup; force-stopping someone else's is
        // an operator action.
        M::StopVideo { force } => *force,
        _ => false,
    }
}

fn is_revoked(state: &SharedState, client_id: &str) -> bool {
    state
        .config
        .read()
        .clients
        .iter()
        .any(|c| c.id == client_id && c.revoked)
}

pub(crate) fn decimated_count(pixels: u32, decimate: u32) -> u32 {
    let d = decimate.max(1);
    pixels.div_ceil(d)
}

pub(crate) fn encode_preview(frame: &PreviewFrame, decimate: u32) -> Vec<u8> {
    encode_preview_rgb(frame, &frame.rgb, decimate, PREVIEW_MAGIC)
}

fn encode_preview_rgb(frame: &PreviewFrame, rgb: &[u8], decimate: u32, magic: u32) -> Vec<u8> {
    let d = decimate.max(1);
    let out_pixels = decimated_count(frame.pixels_per_spoke, d);
    let mut bytes = Vec::with_capacity(12 + (frame.spokes * out_pixels * 3) as usize);
    bytes.extend_from_slice(&magic.to_le_bytes());
    bytes.extend_from_slice(&(frame.frame_number as u32).to_le_bytes());
    bytes.extend_from_slice(&(frame.spokes as u16).to_le_bytes());
    bytes.extend_from_slice(&(out_pixels as u16).to_le_bytes());
    if d == 1 {
        bytes.extend_from_slice(rgb);
    } else {
        for spoke in 0..frame.spokes {
            let base = (spoke * frame.pixels_per_spoke) as usize;
            for i in (0..frame.pixels_per_spoke as usize).step_by(d as usize) {
                let o = (base + i) * 3;
                bytes.extend_from_slice(&rgb[o..o + 3]);
            }
        }
    }
    bytes
}

/// One MINI_PREVIEW_MAGIC message: header, ring cells, scalar meters, and
/// the Full detail cells averaged to `detail` samples a spoke (none for 0).
/// Layout documented at the magic's definition in `protocol.rs`.
fn encode_minis(batch: &MiniBatch, detail: u32) -> Vec<u8> {
    let cell_len = (batch.spokes * batch.pixels * 3) as usize;
    let mut bytes =
        Vec::with_capacity(20 + batch.cells.len() * (4 + cell_len) + batch.scalars.len() * 8);
    bytes.extend_from_slice(&MINI_PREVIEW_MAGIC.to_le_bytes());
    bytes.extend_from_slice(&(batch.batch as u32).to_le_bytes());
    bytes.extend_from_slice(&(batch.spokes as u16).to_le_bytes());
    bytes.extend_from_slice(&(batch.pixels as u16).to_le_bytes());
    bytes.push(match batch.kind {
        MiniKind::Layers => 0,
        MiniKind::Patch => 1,
    });
    bytes.push(0);
    bytes.extend_from_slice(&(batch.cells.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&(batch.scalars.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    for (id, rgb) in &batch.cells {
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&rgb[..cell_len.min(rgb.len())]);
        if rgb.len() < cell_len {
            // Geometry changed mid-sweep; keep the framing intact.
            bytes.resize(bytes.len() + cell_len - rgb.len(), 0);
        }
    }
    for (id, value) in &batch.scalars {
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    if detail > 0 && !batch.detail.is_empty() {
        let from = batch.detail_pixels.max(1);
        let to = detail.min(from);
        bytes.extend_from_slice(&(to as u16).to_le_bytes());
        bytes.extend_from_slice(&(batch.detail.len() as u16).to_le_bytes());
        for (id, rgb) in &batch.detail {
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            fit_spokes(&mut bytes, rgb, batch.spokes as usize, from as usize, to as usize);
        }
    }
    bytes
}

/// Append `rgb` (`spokes` × `from` pixels) with each spoke averaged down to
/// `to` pixels in even runs, as the clients' own `fitCell` does. A short
/// cell (geometry changed mid-render) reads as black past its end.
fn fit_spokes(bytes: &mut Vec<u8>, rgb: &[u8], spokes: usize, from: usize, to: usize) {
    let at = |i: usize| rgb.get(i).copied().unwrap_or(0) as u32;
    for s in 0..spokes {
        for j in 0..to {
            let a = j * from / to;
            let b = ((j + 1) * from / to).max(a + 1);
            for ch in 0..3 {
                let sum: u32 = (a..b).map(|i| at((s * from + i) * 3 + ch)).sum();
                let n = (b - a) as u32;
                bytes.push(((sum + n / 2) / n) as u8);
            }
        }
    }
}

/// What a connection's state snapshots may carry. Every `State`/`Status` a
/// remote connection receives — the hello greeting and each broadcast —
/// passes through here.
///
/// - The admin token travels only to loopback clients, so a guest can never
///   lift the admin QR out of its own config.
/// - Guests (remote, not admin) additionally lose the join/staff tokens, the
///   Wi-Fi password, and every *other* device's record and id. Client ids are
///   the bearer credential a device joins with: handing a guest the roster's
///   ids would let it hello as an admin's id and become one. Admins keep the
///   ids because Block/Unblock from the roster needs them.
fn redact_for_remote(mut ev: ServerMsg, is_local: bool, admin: bool, own_id: &str) -> ServerMsg {
    if is_local {
        return ev;
    }
    match &mut ev {
        ServerMsg::State { config, status } => {
            config.server.admin_token.clear();
            config.submissions.token.clear();
            if !admin {
                config.server.join_token.clear();
                config.server.staff_token.clear();
                config.server.wifi_password.clear();
                config.peer.follow_token.clear();
                for key in &mut config.public.keys {
                    key.secret.clear();
                }
                config.clients.retain(|c| c.id == own_id);
                redact_client_list(&mut status.client_list, own_id);
            }
        }
        ServerMsg::Status { status } if !admin => {
            redact_client_list(&mut status.client_list, own_id);
        }
        _ => {}
    }
    ev
}

/// Keep the roster readable (names, activity) but strip every id that is not
/// the recipient's own.
fn redact_client_list(list: &mut [crate::protocol::ClientInfo], own_id: &str) {
    for c in list.iter_mut() {
        if c.id != own_id {
            c.id.clear();
        }
    }
}

pub(crate) type WsSink = futures_util::stream::SplitSink<WebSocket, Message>;

pub(crate) async fn send_json(tx: &mut WsSink, msg: &ServerMsg) -> Result<(), axum::Error> {
    let text = serde_json::to_string(msg).expect("serialize ServerMsg");
    tx.send(Message::Text(text.into())).await
}

/// Refuse a patch mutation from a non-loopback client. Unlike [`deny`], the
/// connection stays up — the client keeps its play/preview surfaces.
async fn patch_edit_denied(tx: &mut WsSink) -> Result<(), ()> {
    let _ = send_json(
        tx,
        &ServerMsg::Error {
            message: "Patch editing is only available on the Gate machine.".into(),
        },
    )
    .await;
    Ok(())
}

async fn deny(tx: &mut WsSink, reason: &str) -> Result<(), ()> {
    let _ = send_json(
        tx,
        &ServerMsg::Denied {
            reason: reason.into(),
        },
    )
    .await;
    Err(())
}

async fn require_local_operator(tx: &mut WsSink, addr: SocketAddr, action: &str) -> bool {
    if addr.ip().is_loopback() {
        return true;
    }
    let _ = send_json(
        tx,
        &ServerMsg::Error {
            message: format!("{action} must be performed on the Gate machine."),
        },
    )
    .await;
    false
}

/// Friendly device name for the timeline; falls back to the raw id.
fn client_name(state: &SharedState, client_id: &str) -> String {
    if client_id.is_empty() {
        return "unknown".into();
    }
    state
        .config
        .read()
        .clients
        .iter()
        .find(|c| c.id == client_id)
        .map(|c| c.name.clone())
        .unwrap_or_else(|| client_id.to_owned())
}

/// Map an incoming message onto a feedback-timeline entry. Messages that cannot
/// change the look of the array (hello, state queries, preview subscriptions,
/// client admin) deliberately produce nothing.
fn record_timeline(state: &SharedState, msg: &ClientMsg, client_id: &str) {
    use serde_json::json;
    let name = || client_name(state, client_id);
    let rec = &state.recorder;
    // The roster's "last input" per device — same message set as the timeline.
    let roster_kind: Option<&'static str> = match msg {
        ClientMsg::TriggerEffect { .. } => Some("tap"),
        ClientMsg::Paint { .. } | ClientMsg::Touch { .. } => Some("draw"),
        ClientMsg::SetMaster { .. } | ClientMsg::SetMasterHue { .. } => Some("master"),
        ClientMsg::SetSacnEnabled { .. } => Some("output"),
        ClientMsg::AddLayer { .. }
        | ClientMsg::UpdateLayer { .. }
        | ClientMsg::RemoveLayer { .. }
        | ClientMsg::MoveLayer { .. } => Some("layer"),
        ClientMsg::SetConfig { .. }
        | ClientMsg::ActivateStack { .. }
        | ClientMsg::PrepareStack { .. }
        | ClientMsg::TakeReady { .. } => Some("scene"),
        ClientMsg::StartVideo { .. } | ClientMsg::StopVideo { .. } => Some("video"),
        ClientMsg::SetGameMode { .. } | ClientMsg::GameCommand { .. } => Some("game"),
        ClientMsg::GameInput { .. } | ClientMsg::GameKey { .. } | ClientMsg::GameRelease => {
            Some("play")
        }
        ClientMsg::SetTestMode { .. } | ClientMsg::SetTestConfig { .. } => Some("test"),
        ClientMsg::PatchParam { .. } => Some("knob"),
        _ => None,
    };
    if let Some(kind) = roster_kind {
        state.note_client_input(client_id, kind);
    }
    match msg {
        ClientMsg::TriggerEffect { effect } => rec.event(
            "effect",
            &name(),
            json!({
                "kind": effect.kind,
                "angle": effect.angle,
                "radius": effect.radius,
                "hue": effect.hue,
                "size": effect.size,
            }),
        ),
        ClientMsg::Paint {
            pen,
            points,
            hue,
            size,
            ..
        } => {
            let pen = serde_json::to_value(pen)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            rec.paint_event(&name(), &pen, points.len() as u64, *hue, *size);
        }
        ClientMsg::SetMaster {
            brightness,
            speed,
            floor,
            ..
        } => rec.event(
            "master",
            &name(),
            json!({ "brightness": brightness, "speed": speed, "floor": floor }),
        ),
        ClientMsg::SetMasterHue {
            enabled,
            hue,
            amount,
            loose,
        } => rec.event(
            "master_hue",
            &name(),
            json!({ "enabled": enabled, "hue": hue, "amount": amount, "loose": loose }),
        ),
        ClientMsg::SetSacnEnabled { enabled } => {
            rec.event("sacn", &name(), json!({ "enabled": enabled }))
        }
        ClientMsg::AddLayer { layer } => rec.event(
            "layer",
            &name(),
            json!({ "op": "add", "name": layer.name, "kind": layer.kind }),
        ),
        ClientMsg::UpdateLayer { index, layer } => rec.event(
            "layer",
            &name(),
            json!({ "op": "update", "index": index, "name": layer.name, "kind": layer.kind }),
        ),
        ClientMsg::RemoveLayer { index } => {
            rec.event("layer", &name(), json!({ "op": "remove", "index": index }))
        }
        ClientMsg::MoveLayer { from, to } => rec.event(
            "layer",
            &name(),
            json!({ "op": "move", "from": from, "to": to }),
        ),
        // A full-config write is the Settings page saving; the effective values
        // are captured by the 10 Hz snapshots either way.
        ClientMsg::SetConfig { config } => rec.event(
            "config",
            &name(),
            json!({
                "master_brightness": config.render.master_brightness,
                "master_speed": config.render.master_speed,
                "layers": config.layers.len(),
                "walk_enabled": config.render.walk_enabled,
                // Saving Settings can switch sACN output; the light path's
                // journal names who did it (`lightpath::explains`).
                "output_enabled": config.output.enabled,
            }),
        ),
        // Scene and patch changes replace the look wholesale: the "Why are the
        // lights dark?" journal needs them as much as a report does.
        ClientMsg::ActivateStack { stack } => rec.event(
            "stack",
            &name(),
            json!({
                "op": "activate",
                "id": stack.id,
                "name": stack.name,
                "layers": stack.layers.len(),
                "master_brightness": stack.master_brightness,
            }),
        ),
        ClientMsg::TakeReady { ready_id } => {
            rec.event("take_ready", &name(), json!({ "ready_id": ready_id }))
        }
        ClientMsg::StartVideo { title, source_url } => rec.event(
            "video",
            &name(),
            json!({ "op": "start", "title": title, "source_url": source_url }),
        ),
        ClientMsg::StopVideo { force } => {
            rec.event("video", &name(), json!({ "op": "stop", "force": force }))
        }
        // Game mode replaces the whole look of the array, so mode changes and
        // player injections belong on the timeline — a report captured during a
        // game should say plainly that the array was a game world.
        ClientMsg::SetGameMode { game, .. } => rec.event("game_mode", &name(), json!({ "game": game })),
        ClientMsg::GameInput { species, points } => rec.event(
            "game_input",
            &name(),
            json!({ "species": species, "points": points.len() }),
        ),
        ClientMsg::GameCommand { command, species } => rec.event(
            "game_command",
            &name(),
            serde_json::json!({ "command": command, "species": species }),
        ),
        ClientMsg::GameKey { key, down } => rec.event(
            "game_key",
            &name(),
            serde_json::json!({ "key": key, "down": down }),
        ),
        // Test mode replaces every pixel on the rig, so both the arming and the
        // pattern changes belong on the timeline — a report captured during
        // commissioning should say plainly that the array was under test.
        ClientMsg::SetTestMode { active } => {
            rec.event("test_mode", &name(), json!({ "active": active }))
        }
        ClientMsg::SetTestConfig { test } => rec.event(
            "test_pattern",
            &name(),
            json!({
                "pattern": test.pattern,
                "brightness": test.brightness,
                "index": test.index,
                "from_inner": test.from_inner,
                "spoke_select": test.spoke_select,
            }),
        ),
        // Continuous signals (phone IMU, audio) are NOT timeline entries: at tens
        // of packets a second they would bury the discrete actions. They ride
        // along in the 10 Hz snapshots instead.
        _ => {}
    }
}

fn stack_snapshot(
    cfg: &crate::config::AppConfig,
    id: String,
    name: String,
) -> crate::config::SavedStack {
    crate::config::SavedStack {
        id,
        name,
        layers: cfg.layers.clone(),
        master_brightness: cfg.render.master_brightness,
        master_speed: cfg.render.master_speed,
        walk_enabled: cfg.render.walk_enabled,
        walk_layers: cfg.render.walk_layers,
        walk_min_layers: cfg.render.walk_min_layers,
        walk_speed: cfg.render.walk_speed,
        walk_depth: cfg.render.walk_depth,
        dj_link_effects: cfg.rhythm.pro_dj_link_effects.clone(),
    }
}

/// Record replayable control metadata while an explicit performance capture is armed.
/// Continuous audio/video pixels are intentionally absent.
/// Play an EXPOSED param of the ACTIVE patch — the phone-facing play surface,
/// shared by the operator listener and the public floor. Strictly limited to
/// params the patch author exposed; clamps to the registry's range; persists
/// without a patch-epoch bump (the live value goes through the runtime queue,
/// no pipeline rebuild).
pub(crate) fn apply_patch_param(
    state: &SharedState,
    node: String,
    param: String,
    value: f32,
) -> Result<(), String> {
    let active = state.config.read().active_patch.clone();
    let Some(id) = active else {
        return Err("no active patch".into());
    };
    let dir = patch::store::patches_dir();
    let mut doc = patch::store::load(&dir, &id)?;
    if !doc
        .exposed
        .iter()
        .any(|x| x.node == node && x.param == param)
    {
        return Err(format!("param {node}.{param} is not exposed"));
    }
    // Held to the knob's range, a Code node's declared inputs included.
    let clamped = doc
        .nodes
        .iter()
        .find(|n| n.id == node)
        .filter(|n| patch::eval::has_param(n, &param))
        .map(|n| patch::eval::sanitize(n, &param, value))
        .unwrap_or(value);
    if let Some(n) = doc.nodes.iter_mut().find(|n| n.id == node) {
        n.params.insert(param.clone(), clamped);
    }
    if let Err(e) = patch::store::save(&dir, &mut doc) {
        log::warn!("persisting patch param: {e}");
    }
    state
        .patch_params
        .lock()
        .push((node.clone(), param.clone(), clamped));
    let _ = state.events.send(ServerMsg::PatchParamChanged {
        node,
        param,
        value: clamped,
    });
    Ok(())
}

/// `PatchFork`: copy a saved patch or a built-in, and with `activate` put the
/// copy on air. A fork of the patch on air replaces it without a crossfade
/// and inherits its running state (`SharedState::patch_fork`), so nothing on
/// the array moves; any other fork crossfades in like an activation.
fn fork_patch(state: &SharedState, id: &str, activate: bool) -> Result<patch::PatchDoc, String> {
    let dir = patch::store::patches_dir();
    let source = patch::store::load(&dir, id).or_else(|e| {
        patch::presets::presets()
            .into_iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or(e)
    })?;
    if activate {
        // Refuse before saving, as activation would.
        patch::codegen::compile(&source)?;
    }
    let fork = patch::store::fork(&dir, &source)?;
    if activate {
        let on_air = state.config.read().active_patch.as_deref() == Some(id);
        if on_air {
            *state.patch_fork.lock() = Some((fork.id.clone(), id.to_string()));
        } else {
            state.request_render_transition();
        }
        let new_id = fork.id.clone();
        state.update_config(move |c| c.active_patch = Some(new_id));
    }
    Ok(fork)
}

pub(crate) fn record_performance(state: &SharedState, msg: &ClientMsg, is_loopback: bool) {
    use crate::config::{PerformanceAction as A, PerformanceEvent};
    let patch_for_config = matches!(msg, ClientMsg::SetConfig { .. })
        .then(|| state.config.read().active_patch.clone())
        .flatten();
    let mut recording = state.performance_recording.lock();
    let Some(active) = recording.as_mut() else {
        return;
    };
    let action = match msg {
        ClientMsg::SetMaster {
            brightness,
            speed,
            floor,
            ..
        } => A::SetMaster {
            brightness: *brightness,
            speed: *speed,
            floor: *floor,
        },
        ClientMsg::SetMasterHue {
            enabled,
            hue,
            amount,
            loose,
        } => A::SetMasterHue {
            enabled: *enabled,
            hue: *hue,
            amount: *amount,
            loose: *loose,
        },
        ClientMsg::ActivateStack { stack } => A::SetLook {
            stack: stack.clone(),
            patch: None,
        },
        ClientMsg::SetConfig { config } => A::SetLook {
            stack: stack_snapshot(config, "recorded-look".into(), "Recorded look".into()),
            patch: patch_for_config,
        },
        ClientMsg::AddLayer { layer } => A::AddLayer {
            layer: layer.clone(),
        },
        ClientMsg::UpdateLayer { index, layer } => A::UpdateLayer {
            index: *index,
            layer: layer.clone(),
        },
        ClientMsg::RemoveLayer { index } => A::RemoveLayer { index: *index },
        ClientMsg::MoveLayer { from, to } => A::MoveLayer {
            from: *from,
            to: *to,
        },
        ClientMsg::TriggerEffect { effect } => A::TriggerEffect {
            effect: effect.clone(),
        },
        ClientMsg::Paint {
            pen,
            points,
            hue,
            saturation,
            brightness,
            size,
            intensity,
        } => A::Paint {
            pen: *pen,
            points: points.clone(),
            hue: *hue,
            saturation: *saturation,
            brightness: *brightness,
            size: *size,
            intensity: *intensity,
        },
        ClientMsg::PatchActivate { id } if is_loopback => A::PatchActivate { id: id.clone() },
        ClientMsg::PatchParam { node, param, value } => A::PatchParam {
            node: node.clone(),
            param: param.clone(),
            value: *value,
        },
        _ => return,
    };
    active.events.push(PerformanceEvent {
        at_secs: active.started.elapsed().as_secs_f32(),
        action,
    });
}

#[allow(clippy::too_many_arguments)]
async fn handle_msg(
    ctx: &Ctx,
    msg: ClientMsg,
    client_id: &mut String,
    conn_id: u64,
    addr: SocketAddr,
    preview: &mut Option<PreviewSub>,
    minis: &mut Option<MiniSub>,
    reset_meta: &mut bool,
    tx: &mut WsSink,
) -> Result<(), ()> {
    let state = &ctx.state;
    // Guests keep their play surfaces; show control needs an admin connection.
    // Checked before the capture hooks below so a refused action never lands in
    // the timeline or in a performance recording.
    if requires_admin(&msg) && !client_is_admin(state, addr, client_id) {
        let _ = send_json(
            tx,
            &ServerMsg::Error {
                message: "This control needs an admin connection — scan the Admin QR from the Gate machine.".into(),
            },
        )
        .await;
        return Ok(());
    }
    // Feedback capture: every operator action that can change what the array
    // does, logged in one place so new message kinds can't quietly go unrecorded.
    record_timeline(state, &msg, client_id);
    record_performance(state, &msg, addr.ip().is_loopback());
    match msg {
        ClientMsg::Hello {
            name,
            client_id: id,
            token,
            ..
        } => {
            if id.is_empty()
                || id.len() > 128
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return deny(tx, "Invalid client identity.").await;
            }
            let is_local = addr.ip().is_loopback();
            let (known, revoked, token_ok, admin_join, client_capacity_reached) = {
                let cfg = state.config.read();
                let rec = cfg.clients.iter().find(|c| c.id == id);
                let admin_join =
                    !cfg.server.admin_token.is_empty() && token == cfg.server.admin_token;
                (
                    rec.is_some(),
                    rec.is_some_and(|r| r.revoked),
                    guest_token_ok(&cfg.server, &token) || admin_join,
                    admin_join,
                    cfg.clients.len() >= crate::config::MAX_CLIENT_RECORDS,
                )
            };
            if revoked {
                return deny(tx, "Access revoked by the operator.").await;
            }
            if state.config.read().server.require_token && !is_local && !known && !token_ok {
                return deny(
                    tx,
                    "This system requires a join token — scan the Connect QR code in the app.",
                )
                .await;
            }
            if !known && client_capacity_reached {
                return deny(
                    tx,
                    "The remembered-client list is full; forget an old device on the Gate machine.",
                )
                .await;
            }
            if !id.is_empty() {
                state.connected_clients.lock().insert(conn_id, id.clone());
                state.note_client_connected(&id);
                if !known {
                    let display_name = if name.is_empty() {
                        format!("device-{}", &id[id.len().saturating_sub(4)..])
                    } else {
                        name.chars().take(80).collect()
                    };
                    state.update_config(|c| {
                        c.clients.push(ClientRecord {
                            id: id.clone(),
                            name: display_name,
                            revoked: false,
                            admin: admin_join || is_local,
                            guardrail: Default::default(),
                        });
                    });
                } else if admin_join {
                    // A known guest re-scanning the admin QR is a grant, not a
                    // repeat join. (Joining with the guest token never demotes —
                    // that stays an explicit Clients-panel action.)
                    state.update_config(|c| {
                        if let Some(r) = c.clients.iter_mut().find(|r| r.id == id) {
                            r.admin = true;
                        }
                    });
                }
            }
            *client_id = id;
        }
        ClientMsg::Unlock { .. } => {
            let _ = send_json(
                tx,
                &ServerMsg::Error {
                    message: "Keys unlock perks on the public floor; this connection already has the full surface.".into(),
                },
            )
            .await;
        }
        ClientMsg::BlockPublic { id } => {
            let kicked = state.public.lock().block(&id);
            log::info!(
                "public player {id} blocked by {} ({kicked} connection(s) kicked)",
                client_name(state, client_id)
            );
        }
        ClientMsg::UnblockPublic { id } => {
            state.public.lock().unblock(&id);
        }
        ClientMsg::SetClientGuardrail { id, guardrail } => {
            let target = match id {
                Some(other) if other != *client_id => {
                    if !require_local_operator(tx, addr, "Client administration").await {
                        return Ok(());
                    }
                    other
                }
                _ => client_id.to_string(),
            };
            if !target.is_empty() {
                state.update_config(|c| {
                    if let Some(r) = c.clients.iter_mut().find(|r| r.id == target) {
                        r.guardrail = guardrail;
                    }
                });
            }
        }
        ClientMsg::SetClientName { name } => {
            let id = client_id.clone();
            if !id.is_empty() && !name.is_empty() {
                let name: String = name.chars().take(80).collect();
                state.update_config(|c| {
                    if let Some(r) = c.clients.iter_mut().find(|r| r.id == id) {
                        r.name = name;
                    }
                });
            }
        }
        ClientMsg::RenameClient { id, name } => {
            if !require_local_operator(tx, addr, "Client administration").await {
                return Ok(());
            }
            let name: String = name.chars().take(80).collect();
            state.update_config(|c| {
                if let Some(r) = c.clients.iter_mut().find(|r| r.id == id) {
                    r.name = name;
                }
            });
        }
        ClientMsg::RevokeClient { id } => {
            state.update_config(|c| {
                if let Some(r) = c.clients.iter_mut().find(|r| r.id == id) {
                    r.revoked = true;
                }
            });
        }
        ClientMsg::UnrevokeClient { id } => {
            state.update_config(|c| {
                if let Some(r) = c.clients.iter_mut().find(|r| r.id == id) {
                    r.revoked = false;
                }
            });
        }
        ClientMsg::ForgetClient { id } => {
            if !require_local_operator(tx, addr, "Client administration").await {
                return Ok(());
            }
            state.update_config(|c| {
                c.clients.retain(|r| r.id != id);
            });
            state.client_activity.lock().remove(&id);
        }
        ClientMsg::RotateJoinToken => {
            if !require_local_operator(tx, addr, "Join-token rotation").await {
                return Ok(());
            }
            state.update_config(|c| {
                c.server.join_token = crate::config::generate_token();
            });
        }
        ClientMsg::RotateAdminToken => {
            if !require_local_operator(tx, addr, "Admin-token rotation").await {
                return Ok(());
            }
            state.update_config(|c| {
                c.server.admin_token = crate::config::generate_token();
            });
        }
        ClientMsg::RotateStaffToken => {
            if !require_local_operator(tx, addr, "Staff-token rotation").await {
                return Ok(());
            }
            state.update_config(|c| {
                c.server.staff_token = crate::config::generate_token();
            });
        }
        ClientMsg::SetClientAdmin { id, admin } => {
            if !require_local_operator(tx, addr, "Client administration").await {
                return Ok(());
            }
            state.update_config(|c| {
                if let Some(r) = c.clients.iter_mut().find(|r| r.id == id) {
                    r.admin = admin;
                }
            });
        }
        ClientMsg::SetRequireToken { require } => {
            if !require_local_operator(tx, addr, "Access-policy changes").await {
                return Ok(());
            }
            state.update_config(|c| {
                c.server.require_token = require;
            });
        }
        ClientMsg::GetState => {
            state.broadcast_state();
            // Replay the last controller scan to this client only, so reopening
            // the Test tab (or reloading a phone) keeps the table populated
            // without putting another round of probes on the network.
            // Cloned out of the lock first: the guard is not Send and this task
            // must stay Send across the await below.
            let cached = state.last_discovery.lock().clone();
            if let Some(result) = cached {
                let _ = send_json(
                    tx,
                    &ServerMsg::Discovery {
                        result: Box::new(result),
                    },
                )
                .await;
            }
        }
        ClientMsg::SetConfig { config } => {
            if let Err(e) = config.validate() {
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: format!("Settings rejected: {e}"),
                    },
                )
                .await;
                return Ok(());
            }
            let guard = sender_guardrail(state, client_id);
            let port_changed = addr.ip().is_loopback() && {
                let cur = state.config.read();
                cur.server.port != config.server.port || cur.server.bind != config.server.bind
            };
            state.update_config(|c| {
                // Client management, tokens, and the active patch are edited
                // via their dedicated messages; don't let a stale full-config
                // write clobber them.
                let clients = c.clients.clone();
                let join_token = c.server.join_token.clone();
                let admin_token = c.server.admin_token.clone();
                let require_token = c.server.require_token;
                let active_patch = c.active_patch.clone();
                let launch_at_startup = c.windows.launch_at_startup;
                let submissions_token = c.submissions.token.clone();
                let mut incoming = *config;
                note_config_write(state, c, &mut incoming, &guard);
                // Key redemption counters are the server's; a Settings page
                // holding a stale copy must not reset them.
                crate::public::preserve_key_uses(&c.public, &mut incoming.public);
                *c = incoming;
                c.clients = clients;
                c.server.join_token = join_token;
                c.server.admin_token = admin_token;
                c.server.require_token = require_token;
                c.active_patch = active_patch;
                c.windows.launch_at_startup = launch_at_startup;
                // The site token is typed on the Gate machine; a remote
                // Settings page only ever holds the blanked copy.
                if !addr.ip().is_loopback() {
                    c.submissions.token = submissions_token;
                }
            });
            if port_changed {
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: "Server bind/port changes take effect on restart".into(),
                    },
                )
                .await;
            }
        }
        ClientMsg::SetMaster {
            brightness,
            speed,
            floor,
            instant,
        } => {
            use crate::guardrails::{Control as C, GuardrailCfg, Level};
            let sender = sender_guardrail(state, client_id);
            // Show buttons cut at every level; the device's ranges still hold.
            let guard = if instant {
                GuardrailCfg { level: Level::Expert, ..Default::default() }
            } else {
                sender.clone()
            };
            {
                let mut rates = state.control_rates.lock();
                for (set, control) in [
                    (brightness.is_some(), C::MasterBrightness),
                    (speed.is_some(), C::MasterSpeed),
                    (floor.is_some(), C::FloorLevel),
                ] {
                    if set {
                        rates.note_master(control, &guard);
                    }
                }
            }
            state.update_config(|c| {
                if let Some(b) = brightness {
                    c.render.master_brightness = b.clamp(0.0, 1.0);
                }
                if let Some(s) = speed {
                    c.render.master_speed = sender.clamp(C::MasterSpeed, s.clamp(0.0, 8.0));
                }
                if let Some(f) = floor {
                    c.render.floor_level = f.clamp(0.0, 1.0);
                }
            });
        }
        ClientMsg::SetMasterHue {
            enabled,
            hue,
            amount,
            loose,
        } => {
            if enabled.is_some() || amount.is_some() {
                let guard = sender_guardrail(state, client_id);
                state
                    .control_rates
                    .lock()
                    .note_master(crate::guardrails::Control::MasterHueAmount, &guard);
            }
            state.update_config(|c| {
                if let Some(e) = enabled {
                    c.render.master_hue_enabled = e;
                }
                if let Some(h) = hue {
                    c.render.master_hue = h.rem_euclid(1.0);
                }
                if let Some(a) = amount {
                    c.render.master_hue_amount = a.clamp(0.0, 1.0);
                }
                if let Some(l) = loose {
                    c.render.master_hue_loose = l.clamp(0.0, 1.0);
                }
            });
        }
        ClientMsg::ActivateStack { stack } => {
            let guard = sender_guardrail(state, client_id);
            note_scene_change(state);
            state.request_render_transition_min(guard.min_transition_secs());
            state.update_config(|c| {
                c.active_patch = None;
                c.show_scheduler.enabled = false;
                c.layers = stack.layers;
                c.render.master_brightness = stack.master_brightness;
                c.render.master_speed = stack.master_speed;
                c.render.walk_enabled = stack.walk_enabled;
                c.render.walk_layers = stack.walk_layers;
                c.render.walk_min_layers = stack.walk_min_layers;
                c.render.walk_speed = stack.walk_speed;
                c.render.walk_depth = stack.walk_depth;
                c.rhythm.pro_dj_link_effects = stack.dj_link_effects;
            });
        }
        ClientMsg::PrepareStack { stack } => {
            state.update_config(|c| c.ready_stack = Some(stack));
        }
        ClientMsg::TakeReady { ready_id } => {
            let current_ready = state
                .config
                .read()
                .ready_stack
                .as_ref()
                .map(|stack| stack.id.clone());
            let guard = sender_guardrail(state, client_id);
            if current_ready.as_deref() != Some(ready_id.as_str()) {
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: "Ready changed before the take. Check Bus B and try again.".into(),
                    },
                )
                .await;
                return Ok(());
            }
            state.update_config(|c| {
                let old_program = stack_snapshot(
                    c,
                    format!("ready-program-{}", uuid::Uuid::new_v4().simple()),
                    "Previous program".into(),
                );
                let Some(next) = c.ready_stack.take() else {
                    return;
                };
                c.active_patch = None;
                c.show_scheduler.enabled = false;
                c.layers = next.layers;
                c.render.master_brightness = next.master_brightness;
                c.render.master_speed = next.master_speed;
                c.render.walk_enabled = next.walk_enabled;
                c.render.walk_layers = next.walk_layers;
                c.render.walk_min_layers = next.walk_min_layers;
                c.render.walk_speed = next.walk_speed;
                c.render.walk_depth = next.walk_depth;
                c.rhythm.pro_dj_link_effects = next.dj_link_effects;
                c.ready_stack = Some(old_program);
                note_scene_change(state);
                // Publish the epochs while the config write lock is still held:
                // the render loop can observe neither half of the swap alone.
                state.request_ready_take();
                state.request_render_transition_min(guard.min_transition_secs());
            });
        }
        ClientMsg::PerformanceRecordStart { name } => {
            if !require_local_operator(tx, addr, "Performance recording").await {
                return Ok(());
            }
            let cfg = state.config.read();
            let id = format!(
                "performance-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            );
            let recording_name: String = if name.trim().is_empty() {
                "Untitled performance".into()
            } else {
                name.trim().chars().take(80).collect()
            };
            *state.performance_recording.lock() = Some(crate::state::ActivePerformanceRecording {
                id: id.clone(),
                name: recording_name.clone(),
                started: std::time::Instant::now(),
                initial_stack: stack_snapshot(&cfg, format!("{id}-initial"), "Opening look".into()),
                initial_patch: cfg.active_patch.clone(),
                events: Vec::new(),
            });
            drop(cfg);
            let mut status = state.status.lock();
            status.performance_recording = true;
            status.performance_recording_name = recording_name;
            status.performance_recording_secs = 0.0;
            drop(status);
            state.broadcast_state();
        }
        ClientMsg::PerformanceRecordStop { name } => {
            if !require_local_operator(tx, addr, "Performance recording").await {
                return Ok(());
            }
            let finished = state.performance_recording.lock().take();
            {
                let mut status = state.status.lock();
                status.performance_recording = false;
                status.performance_recording_name.clear();
                status.performance_recording_secs = 0.0;
            }
            if let Some(mut active) = finished {
                if !name.trim().is_empty() {
                    active.name = name.trim().chars().take(80).collect();
                }
                let duration_secs = active.started.elapsed().as_secs_f32().max(0.1);
                state.update_config(|config| {
                    config
                        .saved_performances
                        .push(crate::config::SavedPerformance {
                            id: active.id,
                            name: active.name,
                            initial_stack: active.initial_stack,
                            initial_patch: active.initial_patch,
                            duration_secs,
                            events: active.events,
                        });
                });
            } else {
                state.broadcast_state();
            }
        }
        ClientMsg::PerformancePlay { id } => {
            let performance = state
                .config
                .read()
                .saved_performances
                .iter()
                .find(|item| item.id == id)
                .cloned();
            let Some(performance) = performance else {
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: "Saved performance not found".into(),
                    },
                )
                .await;
                return Ok(());
            };
            let cue_id = format!(
                "performance-cue-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            );
            let playlist = crate::config::SavedPlaylist {
                id: crate::config::PERFORMANCE_SCENE_PLAYLIST_ID.into(),
                name: format!("Now playing · {}", performance.name),
                entries: vec![crate::config::ShowPlaylistEntry {
                    id: cue_id,
                    name: performance.name.clone(),
                    stack: performance.initial_stack.clone(),
                    duration_secs: performance.duration_secs,
                    transition_secs: 0.0,
                    game: None,
                    performance: Some(performance.clone()),
                }],
                repeat: false,
            };
            state.request_render_transition();
            state.update_config(move |config| {
                config
                    .saved_playlists
                    .retain(|item| item.id != crate::config::PERFORMANCE_SCENE_PLAYLIST_ID);
                config.saved_playlists.push(playlist);
                config.active_patch = performance.initial_patch;
                config.show_scheduler.enabled = true;
                config.show_scheduler.active_playlist_id =
                    crate::config::PERFORMANCE_SCENE_PLAYLIST_ID.into();
                config.show_scheduler.current_index = 0;
            });
        }
        ClientMsg::SetSacnEnabled { enabled } => {
            state.update_config(|c| c.output.enabled = enabled);
        }
        ClientMsg::AddLayer { mut layer } => {
            let guard = sender_guardrail(state, client_id);
            state.update_config(|c| {
                if c.layers.len() < crate::layers::MAX_LAYERS {
                    for f in crate::guardrails::LAYER_FIELDS {
                        let v = guard.clamp(f, f.get(&layer));                        f.set(&mut layer, v);
                    }
                    // It fades in at the adder's toggle rate.
                    state.control_rates.lock().note_layer(
                        c.layers.len(),
                        crate::guardrails::Control::LayerEnable,
                        &guard,
                    );
                    c.layers.push(layer);
                }
            });
        }
        ClientMsg::UpdateLayer { index, mut layer } => {
            let guard = sender_guardrail(state, client_id);
            state.update_config(|c| {
                if let Some(slot) = c.layers.get_mut(index) {
                    crate::guardrails::note_layer_edit(
                        &mut state.control_rates.lock(),
                        index,
                        slot,
                        &mut layer,
                        &guard,
                    );
                    *slot = layer;
                }
            });
        }
        ClientMsg::RemoveLayer { index } => {
            state.update_config(|c| {
                if index < c.layers.len() {
                    c.layers.remove(index);
                    state.control_rates.lock().restructure();
                }
            });
        }
        ClientMsg::MoveLayer { from, to } => {
            state.update_config(|c| {
                if from < c.layers.len() && to < c.layers.len() {
                    let l = c.layers.remove(from);
                    c.layers.insert(to, l);
                    state.control_rates.lock().restructure();
                }
            });
        }
        ClientMsg::PatchList => {
            let msg = ServerMsg::Patches {
                patches: patch::store::list(&patch::store::patches_dir()),
            };
            let _ = send_json(tx, &msg).await;
        }
        ClientMsg::PatchGet { id } => {
            let msg = match patch::store::load(&patch::store::patches_dir(), &id) {
                Ok(doc) => ServerMsg::Patch {
                    patch: Box::new(doc),
                },
                Err(e) => ServerMsg::Error { message: e },
            };
            let _ = send_json(tx, &msg).await;
        }
        ClientMsg::PatchSave { patch: doc } => {
            if !addr.ip().is_loopback() {
                return patch_edit_denied(tx).await;
            }
            let dir = patch::store::patches_dir();
            let mut doc = *doc;
            // Saving never gates on graph validity — a half-wired patch mid-edit
            // is legitimate state to persist. Activation is where validity bites.
            match patch::store::save(&dir, &mut doc) {
                Ok(_) => {
                    // Patches that link this one as a Sub-patch follow it.
                    let relinked = patch::store::propagate_links(&dir, &doc);
                    // Only the active patch needs an engine rebuild. Saving a
                    // different draft must not interrupt the live renderer.
                    let active = state.config.read().active_patch.clone();
                    if active.as_deref().is_some_and(|a| a == doc.id || relinked.iter().any(|r| r == a)) {
                        state.patch_epoch.fetch_add(1, Ordering::SeqCst);
                    }
                    // Echo (the editor learns an assigned id), then refresh
                    // everyone's palette.
                    let _ = send_json(
                        tx,
                        &ServerMsg::Patch {
                            patch: Box::new(doc),
                        },
                    )
                    .await;
                    let _ = state.events.send(ServerMsg::Patches {
                        patches: patch::store::list(&dir),
                    });
                }
                Err(e) => {
                    let _ = send_json(tx, &ServerMsg::Error { message: e }).await;
                }
            }
        }
        ClientMsg::PatchDelete { id } => {
            if !addr.ip().is_loopback() {
                return patch_edit_denied(tx).await;
            }
            let dir = patch::store::patches_dir();
            match patch::store::delete(&dir, &id) {
                Ok(()) => {
                    if state.config.read().active_patch.as_deref() == Some(id.as_str()) {
                        state.request_render_transition();
                        state.update_config(|c| c.active_patch = None);
                    }
                    let _ = state.events.send(ServerMsg::Patches {
                        patches: patch::store::list(&dir),
                    });
                }
                Err(e) => {
                    let _ = send_json(tx, &ServerMsg::Error { message: e }).await;
                }
            }
        }
        ClientMsg::PatchActivate { id } => {
            if !addr.ip().is_loopback() {
                return patch_edit_denied(tx).await;
            }
            // The full codegen check (validation + renderable node kinds +
            // Output node), so activation can never leave the engine unable to
            // build what the config points at.
            let refusal = match &id {
                None => None,
                Some(id) => match patch::store::load(&patch::store::patches_dir(), id) {
                    Err(e) => Some(e),
                    Ok(doc) => patch::codegen::compile(&doc).err(),
                },
            };
            match refusal {
                Some(message) => {
                    let _ = send_json(tx, &ServerMsg::Error { message }).await;
                }
                None => {
                    // On the timeline only once accepted (the loopback and
                    // compile checks above), unlike most entries: the "Why are
                    // the lights dark?" journal names who put it on air.
                    state.recorder.event(
                        "patch_activate",
                        &client_name(state, client_id),
                        serde_json::json!({ "id": id }),
                    );
                    state.request_render_transition();
                    state.update_config(|c| c.active_patch = id);
                }
            }
        }
        ClientMsg::PatchFork { id, activate } => {
            if !addr.ip().is_loopback() {
                return patch_edit_denied(tx).await;
            }
            match fork_patch(state, &id, activate) {
                Ok(fork) => {
                    if activate {
                        // A recording replays the fork going on air.
                        record_performance(
                            state,
                            &ClientMsg::PatchActivate {
                                id: Some(fork.id.clone()),
                            },
                            true,
                        );
                    }
                    let _ = send_json(
                        tx,
                        &ServerMsg::PatchForked {
                            patch: Box::new(fork),
                            source: id,
                        },
                    )
                    .await;
                    let _ = state.events.send(ServerMsg::Patches {
                        patches: patch::store::list(&patch::store::patches_dir()),
                    });
                }
                Err(message) => {
                    let _ = send_json(tx, &ServerMsg::Error { message }).await;
                }
            }
        }
        ClientMsg::AgentAsk { session, text } => {
            let who = if client_id.is_empty() {
                "the Gate machine".to_string()
            } else {
                client_name(state, client_id)
            };
            if let Err(message) = crate::agent::session::ask(state, session, &text, &who) {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::AgentStop { session } => {
            if let Err(message) = crate::agent::session::stop(state, session) {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::AgentUndo { session } => {
            if let Err(message) = crate::agent::session::undo(state, session) {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::AgentClose { session } => {
            if let Err(message) = crate::agent::session::close(state, session) {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::AgentList => {
            let _ = send_json(tx, &crate::agent::session::message(state)).await;
        }
        ClientMsg::SpeechPrepare => crate::speech::Speech::prepare(state),
        ClientMsg::Transcribe { id, pcm } => {
            let result = match (state.speech.engine(), crate::speech::decode_clip(&pcm)) {
                (_, Err(e)) => Err(e),
                (None, Ok(_)) => {
                    crate::speech::Speech::prepare(state);
                    Err("Voice is still getting ready on the Gate machine; try again in a moment.".to_string())
                }
                (Some(engine), Ok(samples)) => tokio::task::spawn_blocking(move || engine.transcribe(&samples))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r),
            };
            let (text, error) = match result {
                Ok(text) => (Some(text), None),
                Err(e) => (None, Some(e)),
            };
            let _ = send_json(tx, &ServerMsg::Transcript { id, text, error }).await;
        }
        ClientMsg::SetAiKey { key } => {
            if !require_local_operator(tx, addr, "Setting the Claude API key").await {
                return Ok(());
            }
            if let Err(message) = crate::agent::session::set_key(state, key.as_deref()) {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::PatchParam { node, param, value } => {
            if let Err(message) = apply_patch_param(state, node, param, value) {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::SetGameMode { game, species, claim } => {
            // Same trust model as patch editing: starting/stopping a game
            // replaces the whole look of the array — the Gate machine's call.
            // Except DOOM (plans/doom.md): the secret page is its gate, so
            // any client may start it, and any client may stop it while it
            // is the running game.
            let doom = game == Some(crate::game::GameKind::Doom)
                || (game.is_none() && state.game.lock().active == Some(crate::game::GameKind::Doom));
            // Bad Apple!! too (plans/bad-apple.md): its secret page starts
            // it, the phone plays the audio, and only that phone may stop it.
            let bad_apple = game == Some(crate::game::GameKind::BadApple);
            let bad_apple_stop =
                game.is_none() && state.game.lock().active == Some(crate::game::GameKind::BadApple);
            if !addr.ip().is_loopback() && bad_apple_stop {
                if let Err(message) = state.stop_bad_apple_listener(conn_id) {
                    let _ = send_json(tx, &ServerMsg::Error { message }).await;
                }
            } else if !addr.ip().is_loopback() && !doom && !bad_apple {
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: "Game control is only available on the Gate machine.".into(),
                    },
                )
                .await;
            } else {
                let starter = (claim && (doom || bad_apple)).then(|| crate::game::GameController {
                    conn_id,
                    client_id: client_id.clone(),
                });
                if let Err(message) = state.set_game_mode(game, species, starter) {
                    let _ = send_json(tx, &ServerMsg::Error { message }).await;
                }
            }
        }
        ClientMsg::GameRelease => {
            state.game_controller_left(conn_id);
        }
        ClientMsg::BadAppleClock { position_ms, playing } => {
            state.bad_apple_listener_report(conn_id, position_ms, playing);
        }
        ClientMsg::SetGameConfig {
            species,
            effects_overlay,
            mirror,
        } => {
            // `mirror` is the player's own view of DOOM; the rest is show
            // control and stays with the Gate machine.
            let admin_fields = species.is_some() || effects_overlay.is_some();
            if !addr.ip().is_loopback() && admin_fields {
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: "Game control is only available on the Gate machine.".into(),
                    },
                )
                .await;
            } else {
                state.set_game_config(species, effects_overlay, mirror);
            }
        }
        ClientMsg::GameKey { key, down } => {
            // Only a refused press is worth a toast; a refused release is the
            // tail of a press that was already refused.
            if let Err(message) = state.game_key(conn_id, client_id, key, down)
                && down
            {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::GameInput { species, points } => {
            state.game_input(species, &points);
        }
        ClientMsg::GameCommand { command, species } => {
            state.game_command(command, species);
        }
        ClientMsg::SetTestMode { active } => {
            if let Err(message) = state.set_test_mode(active) {
                let _ = send_json(tx, &ServerMsg::Error { message }).await;
            }
        }
        ClientMsg::SetTestConfig { test } => {
            state.set_test_config(test);
        }
        ClientMsg::DiscoverControllers => {
            // Read-only, but it does spend a few seconds on blocking sockets, so
            // it runs off the async runtime. One scan at a time: a second Scan
            // tap (or a second device) joins the running one rather than putting
            // another round of probes on a show network.
            if state.discovery_running.swap(true, Ordering::SeqCst) {
                let _ = send_json(
                    tx,
                    &ServerMsg::Error {
                        message: "A controller scan is already running.".into(),
                    },
                )
                .await;
            } else {
                let state2 = state.clone();
                state2.broadcast_state(); // light up the "scanning…" state now
                let handle = tokio::runtime::Handle::current();
                tokio::task::spawn_blocking(move || {
                    let cfg = state2.config.read().clone();
                    // Waits out a background resolver probe (≤ 1.5 s) rather than
                    // sharing the discovery ports with it.
                    let mut result = {
                        let _ports = state2.probe_lock.lock();
                        crate::discovery::scan(&cfg, std::time::Duration::from_secs(3))
                    };
                    // Read every box it heard, so the result says what each one
                    // listens to, and reconcile against the rig.
                    crate::addressing::record_scan(&state2, &mut result, &handle);
                    log::info!(
                        "controller scan: {} found, {} missing, {} other sACN source(s)",
                        result.found.len(),
                        result.missing.len(),
                        result.other_sources.len()
                    );
                    *state2.last_discovery.lock() = Some(result.clone());
                    state2.discovery_running.store(false, Ordering::SeqCst);
                    let _ = state2.events.send(ServerMsg::Discovery {
                        result: Box::new(result),
                    });
                    state2.broadcast_state();
                });
            }
        }
        ClientMsg::AuthorizeFirewall => {
            if !require_local_operator(tx, addr, "Firewall authorization").await {
                return Ok(());
            }
            // Elevation blocks on the UAC dialog; run it off the async path.
            let state2 = state.clone();
            tokio::task::spawn_blocking(move || {
                let port = state2.config.read().server.port;
                match crate::firewall::authorize(port) {
                    Ok(()) => {
                        state2.status.lock().firewall_pending = false;
                        log::info!("firewall rule created for port {port}");
                    }
                    Err(e) => {
                        log::warn!("firewall authorization failed: {e:#}");
                        let _ = state2.events.send(ServerMsg::Error {
                            message: format!("Firewall authorization failed: {e}"),
                        });
                    }
                }
                state2.broadcast_state();
            });
        }
        ClientMsg::Report {
            description,
            seconds,
        } => {
            // Writing the bundle touches the disk (and renders a contact sheet);
            // keep it off the async runtime's worker threads.
            let state2 = state.clone();
            let who = client_name(state, client_id);
            tokio::task::spawn_blocking(move || {
                match crate::report::write_bundle(&state2, &description, seconds, &who) {
                    Ok(info) => {
                        let _ = state2.events.send(ServerMsg::ReportSaved { report: info });
                    }
                    Err(e) => {
                        log::warn!("could not write feedback report: {e:#}");
                        let _ = state2.events.send(ServerMsg::Error {
                            message: format!("Could not save the report: {e}"),
                        });
                    }
                }
            });
        }
        ClientMsg::LightReport => {
            let report = state.light.report(&state.recorder);
            let _ = send_json(
                tx,
                &ServerMsg::LightReport {
                    report: Box::new(report),
                },
            )
            .await;
        }
        ClientMsg::CheckUpdate => {
            state.update_check_requested.store(true, Ordering::SeqCst);
        }
        ClientMsg::InstallUpdate => {
            if require_local_operator(tx, addr, "Updates").await {
                state.update_install_requested.store(true, Ordering::SeqCst);
            }
        }
        ClientMsg::SetLaunchAtStartup { enabled } => {
            let state2 = state.clone();
            tokio::task::spawn_blocking(move || {
                let headless = state2.headless.load(Ordering::SeqCst);
                let outcome = crate::startup::reconcile(enabled, headless);
                let applied = outcome.succeeded && outcome.enabled == enabled;
                outcome.publish(&mut state2.status.lock());
                if applied {
                    state2.update_config(|c| c.windows.launch_at_startup = enabled);
                } else {
                    state2.broadcast_state();
                }
            });
        }
        ClientMsg::TriggerEffect { effect } => {
            state.trigger_effect(effect);
        }
        ClientMsg::Paint {
            pen,
            points,
            hue,
            saturation,
            brightness,
            size,
            intensity,
        } => {
            state.paint(pen, &points, hue, saturation, brightness, size, intensity);
        }
        ClientMsg::Touch { points, color } => {
            state.touch(conn_id, &points, color, None);
        }
        ClientMsg::SubscribePreview {
            fps,
            decimate,
            include_ready,
        } => {
            *preview = Some(PreviewSub {
                min_interval: Duration::from_secs_f32(1.0 / fps.clamp(1.0, 60.0)),
                decimate: decimate.clamp(1, 64),
                include_ready,
                last_sent: Instant::now() - Duration::from_secs(1),
                in_flight: 0,
                acking: false,
                last_ack: Instant::now(),
            });
            // Loopback clients bypass slot rationing (no NIC traffic).
            if !addr.ip().is_loopback() {
                let max = state.config.read().server.max_preview_clients.max(1) as usize;
                let active = state.preview_gate.lock().request(conn_id, max);
                if !active {
                    let position = state.preview_gate.lock().position(conn_id).unwrap_or(0);
                    let _ = send_json(tx, &ServerMsg::PreviewQueue { position }).await;
                }
            }
            // Force a fresh PreviewMeta: the client may be a newly-mounted canvas
            // that never saw the one sent earlier on this connection.
            *reset_meta = true;
        }
        ClientMsg::PreviewAck { frame: _ } => {
            if let Some(sub) = preview.as_mut() {
                sub.note_ack(Instant::now());
            }
        }
        ClientMsg::SubscribeMiniPreviews { fps, detail } => {
            if minis.is_none() {
                state.mini_watchers.fetch_add(1, Ordering::Relaxed);
            }
            *minis = Some(MiniSub {
                min_interval: Duration::from_secs_f32(1.0 / fps.clamp(1.0, 30.0)),
                detail,
                last_sent: Instant::now() - Duration::from_secs(1),
                announced: None,
            });
        }
        ClientMsg::UnsubscribeMiniPreviews => {
            if minis.take().is_some() {
                state.mini_watchers.fetch_sub(1, Ordering::Relaxed);
            }
        }
        ClientMsg::UnsubscribePreview => {
            *preview = None;
            let max = state.config.read().server.max_preview_clients.max(1) as usize;
            state.preview_gate.lock().release(conn_id, max);
        }
        ClientMsg::StartVideo { title, source_url } => {
            if !client_id.is_empty() {
                deactivate_video_audio(ctx);
                state.start_video(conn_id, client_id, title, source_url);
            }
        }
        ClientMsg::StopVideo { force } => {
            if !client_id.is_empty() && state.stop_video(if force { None } else { Some(conn_id) }) {
                deactivate_video_audio(ctx);
            }
        }
        ClientMsg::AudioFrame {
            stream,
            level,
            bass,
            mid,
            treble,
            flux,
        } => {
            // A soundtrack is authoritative only while this connection owns the
            // live video. Microphone packets retain their client-id routing.
            if stream == BrowserAudioStream::Video {
                let video = state.video.lock();
                if !video.active || video.owner_conn_id != conn_id {
                    return Ok(());
                }
            }
            let chains = ctx.remote.lock();
            for (key, chain) in chains.iter() {
                if key.matches(stream, client_id) {
                    chain
                        .lock()
                        .feed_remote(state, level, bass, mid, treble, flux);
                }
            }
        }
        ClientMsg::Imu {
            yaw,
            pitch,
            roll,
            shake,
        } => {
            // Phones take turns on the control bus (state::ImuTurns).
            state.imu_input(conn_id, client_id, yaw, pitch, roll, shake);
        }
        // Routed to `handle_peer_msg` by the connection loop before this
        // dispatch is ever reached (the peer role has its own gates).
        ClientMsg::PeerFollow { .. }
        | ClientMsg::PeerStatus { .. }
        | ClientMsg::PeerGrant { .. } => {}
    }
    Ok(())
}

#[cfg(test)]
mod diagnostics_tests {
    use super::*;
    use crate::config::{AppConfig, ClientRecord};

    fn remote() -> SocketAddr {
        "192.0.2.10:1234".parse().unwrap()
    }

    #[test]
    fn diagnostics_require_the_join_token_remotely() {
        let mut config = AppConfig::default();
        config.server.join_token = "show-secret".into();
        config.clients.push(ClientRecord {
            id: "operator".into(),
            name: "Operator".into(),
            revoked: false,
            admin: false,
            guardrail: Default::default(),
        });
        let state = SharedState::new(config);

        assert!(!diagnostics_authorized(&state, remote(), "unknown", ""));
        assert!(!diagnostics_authorized(&state, remote(), "operator", ""));
        assert!(diagnostics_authorized(
            &state,
            remote(),
            "unknown",
            "show-secret"
        ));
    }

    #[test]
    fn revoked_clients_cannot_download_diagnostics() {
        let mut config = AppConfig::default();
        config.server.join_token = "show-secret".into();
        config.clients.push(ClientRecord {
            id: "revoked".into(),
            name: "Revoked".into(),
            revoked: true,
            admin: false,
            guardrail: Default::default(),
        });
        let state = SharedState::new(config);
        assert!(!diagnostics_authorized(
            &state,
            remote(),
            "revoked",
            "show-secret"
        ));
    }

    #[test]
    fn loopback_diagnostics_do_not_require_a_token() {
        let state = SharedState::new(AppConfig::default());
        let loopback = "127.0.0.1:1234".parse().unwrap();
        assert!(diagnostics_authorized(&state, loopback, "", ""));
    }

    #[test]
    fn admin_token_also_authorizes_diagnostics_and_media() {
        let mut config = AppConfig::default();
        config.server.join_token = "show-secret".into();
        config.server.admin_token = "operator-secret".into();
        let state = SharedState::new(config);
        assert!(diagnostics_authorized(
            &state,
            remote(),
            "unknown",
            "operator-secret"
        ));
        assert!(client_authorized(
            &state,
            remote(),
            "unknown",
            "operator-secret"
        ));
    }

    #[test]
    fn show_control_needs_admin_but_play_surfaces_do_not() {
        assert!(requires_admin(&ClientMsg::SetSacnEnabled {
            enabled: false
        }));
        assert!(requires_admin(&ClientMsg::SetMaster {
            brightness: Some(0.0),
            speed: None,
            floor: None,
            instant: false,
        }));
        assert!(requires_admin(&ClientMsg::SetTestMode { active: true }));
        assert!(requires_admin(&ClientMsg::StopVideo { force: true }));
        assert!(!requires_admin(&ClientMsg::StopVideo { force: false }));
        assert!(!requires_admin(&ClientMsg::GetState));
        assert!(!requires_admin(&ClientMsg::GameCommand {
            command: crate::game::GameCommand::HardDrop,
            species: 0,
        }));
        assert!(!requires_admin(&ClientMsg::PatchParam {
            node: "n".into(),
            param: "p".into(),
            value: 0.5,
        }));
    }

    #[test]
    fn admin_flag_gates_remote_connections_only() {
        let mut config = AppConfig::default();
        config.clients.push(ClientRecord {
            id: "crew".into(),
            name: "Crew".into(),
            revoked: false,
            admin: true,
            guardrail: Default::default(),
        });
        config.clients.push(ClientRecord {
            id: "guest".into(),
            name: "Guest".into(),
            revoked: false,
            admin: false,
            guardrail: Default::default(),
        });
        let state = SharedState::new(config);
        let loopback: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        assert!(client_is_admin(&state, loopback, ""));
        assert!(client_is_admin(&state, remote(), "crew"));
        assert!(!client_is_admin(&state, remote(), "guest"));
        assert!(!client_is_admin(&state, remote(), ""));
    }

    fn redaction_fixture() -> ServerMsg {
        let mut config = AppConfig::default();
        config.server.admin_token = "operator-secret".into();
        config.server.join_token = "join-secret".into();
        config.server.staff_token = "staff-secret".into();
        config.server.wifi_password = "hunter2".into();
        config.public.keys.push(crate::config::UnlockKey {
            id: "camp".into(),
            secret: "FIREFLY".into(),
            enabled: true,
            ..Default::default()
        });
        config.clients = vec![
            ClientRecord { id: "crew".into(), name: "Crew".into(), revoked: false, admin: true, guardrail: Default::default() },
            ClientRecord { id: "guest".into(), name: "Guest".into(), revoked: false, admin: false, guardrail: Default::default() },
        ];
        let mut status = crate::protocol::RuntimeStatus::default();
        for id in ["crew", "guest"] {
            status.client_list.push(crate::protocol::ClientInfo {
                id: id.into(),
                name: id.into(),
                guardrail: Default::default(),
                connected: true,
                revoked: false,
                admin: id == "crew",
                order: 1,
                viewing: true,
                queued: 0,
                last_input: None,
                last_input_secs: None,
            });
        }
        ServerMsg::State { config: Box::new(config), status }
    }

    #[test]
    fn remote_state_snapshots_never_carry_the_admin_token() {
        let msg = redaction_fixture();
        let ServerMsg::State { config, .. } = redact_for_remote(msg.clone(), false, true, "crew") else {
            panic!("redaction changed the message kind");
        };
        assert!(config.server.admin_token.is_empty());
        assert!(config.submissions.token.is_empty());
        // A remote admin keeps everything else: the roster needs the ids.
        assert_eq!(config.server.join_token, "join-secret");
        assert_eq!(config.clients.len(), 2);
        let ServerMsg::State { config, .. } = redact_for_remote(msg, true, true, "") else {
            panic!("redaction changed the message kind");
        };
        assert_eq!(config.server.admin_token, "operator-secret");
    }

    #[test]
    fn guests_get_no_tokens_and_no_other_devices_ids() {
        let msg = redaction_fixture();
        let ServerMsg::State { config, status } = redact_for_remote(msg, false, false, "guest") else {
            panic!("redaction changed the message kind");
        };
        assert!(config.server.admin_token.is_empty());
        assert!(config.server.join_token.is_empty());
        assert!(config.server.staff_token.is_empty());
        assert!(config.server.wifi_password.is_empty());
        assert!(config.public.keys.iter().all(|k| k.secret.is_empty()));
        // Only the guest's own record survives — ids are bearer credentials.
        assert_eq!(config.clients.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["guest"]);
        // The roster stays readable (names, activity) but carries no other id.
        assert_eq!(status.client_list.len(), 2);
        assert_eq!(status.client_list[0].name, "crew");
        assert!(status.client_list[0].id.is_empty());
        assert_eq!(status.client_list[1].id, "guest");
    }

    #[test]
    fn guest_status_broadcasts_are_redacted_too() {
        let ServerMsg::State { status, .. } = redaction_fixture() else { unreachable!() };
        let ServerMsg::Status { status } =
            redact_for_remote(ServerMsg::Status { status }, false, false, "guest")
        else {
            panic!("redaction changed the message kind");
        };
        assert!(status.client_list[0].id.is_empty());
        assert_eq!(status.client_list[1].id, "guest");
    }

    #[test]
    fn proxied_requests_are_recognised_by_any_forwarding_header() {
        let mut headers = HeaderMap::new();
        assert!(!is_proxied(&headers));
        headers.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
        assert!(is_proxied(&headers));
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", "203.0.113.9".parse().unwrap());
        assert!(is_proxied(&headers));
        let mut headers = HeaderMap::new();
        headers.insert("forwarded", "for=203.0.113.9".parse().unwrap());
        assert!(is_proxied(&headers));
    }

    #[test]
    fn program_and_ready_previews_use_distinct_compatible_packets() {
        let frame = PreviewFrame {
            frame_number: 7,
            spokes: 2,
            pixels_per_spoke: 3,
            rgb: (0..18).collect(),
            ready_rgb: (20..38).collect(),
            ready_audition: 0,
        };
        let program = encode_preview(&frame, 2);
        let ready = encode_preview_rgb(&frame, &frame.ready_rgb, 2, READY_PREVIEW_MAGIC);

        assert_eq!(
            u32::from_le_bytes(program[0..4].try_into().unwrap()),
            PREVIEW_MAGIC
        );
        assert_eq!(
            u32::from_le_bytes(ready[0..4].try_into().unwrap()),
            READY_PREVIEW_MAGIC
        );
        assert_eq!(
            &program[4..12],
            &ready[4..12],
            "bus packets share frame geometry"
        );
        assert_eq!(u16::from_le_bytes(program[10..12].try_into().unwrap()), 2);
        assert_ne!(&program[12..], &ready[12..]);
    }

    /// A patch batch of 2 spokes: one 2-pixel mini cell (slot 0) and a
    /// Full detail cell for slot 1 at 6 pixels, its LEDs counting up.
    fn detail_batch() -> MiniBatch {
        MiniBatch {
            batch: 3,
            kind: MiniKind::Patch,
            spokes: 2,
            pixels: 2,
            cells: vec![(0, vec![9; 12])],
            scalars: vec![(0, 0.5)],
            detail_pixels: 6,
            detail: vec![(1, (0..36).map(|i| (i / 3 * 10) as u8).collect())],
            meta_epoch: 1,
            patch_nodes: Arc::new(vec!["out".into(), "tap".into()]),
            patch_scalars: Arc::new(vec![("lfo".into(), "out".into())]),
        }
    }

    #[test]
    fn full_detail_cells_come_averaged_to_what_the_client_asked_for() {
        let batch = detail_batch();
        // Header 20, one cell 4 + 12, one scalar 8: the tail starts at 44.
        let tail = 20 + 16 + 8;
        let bytes = encode_minis(&batch, 3);
        assert_eq!(u16::from_le_bytes(bytes[tail..tail + 2].try_into().unwrap()), 3);
        assert_eq!(u16::from_le_bytes(bytes[tail + 2..tail + 4].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(bytes[tail + 4..tail + 6].try_into().unwrap()), 1);
        // Each spoke's 6 LEDs (0, 10, …, 50 and 60, …, 110) in pairs.
        let cell = &bytes[tail + 8..];
        assert_eq!(cell.len(), 2 * 3 * 3);
        let reds: Vec<u8> = cell.iter().step_by(3).copied().collect();
        assert_eq!(reds, [5, 25, 45, 65, 85, 105]);
    }

    #[test]
    fn full_detail_is_never_finer_than_the_show_nor_sent_unasked() {
        let batch = detail_batch();
        let tail = 20 + 16 + 8;
        let full = encode_minis(&batch, 1000);
        assert_eq!(u16::from_le_bytes(full[tail..tail + 2].try_into().unwrap()), 6);
        assert_eq!(&full[tail + 8..], &batch.detail[0].1[..]);
        assert_eq!(encode_minis(&batch, 0).len(), tail, "no tail for a client that asked for none");
    }

    #[test]
    fn preview_ack_gate_bounds_in_flight_frames() {
        let now = Instant::now();
        let mut sub = PreviewSub {
            min_interval: Duration::ZERO,
            decimate: 1,
            include_ready: false,
            last_sent: now,
            in_flight: 0,
            acking: false,
            last_ack: now,
        };

        // Pre-ack clients (old bundles) are never gated, however far behind.
        sub.in_flight = 100;
        assert!(sub.ack_gate_open(false, now));

        // Once acking, the gate closes at the in-flight cap and re-opens on ack.
        sub.note_ack(now);
        assert_eq!(sub.in_flight, PREVIEW_MAX_IN_FLIGHT - 1);
        assert!(sub.ack_gate_open(false, now));
        sub.in_flight = PREVIEW_MAX_IN_FLIGHT;
        assert!(!sub.ack_gate_open(false, now));
        sub.note_ack(now);
        assert!(sub.ack_gate_open(false, now));

        // Loopback clients bypass the gate; a stalled acker falls back to
        // unthrottled streaming instead of freezing.
        sub.in_flight = PREVIEW_MAX_IN_FLIGHT;
        assert!(sub.ack_gate_open(true, now));
        assert!(sub.ack_gate_open(false, now + PREVIEW_ACK_STALL));
    }
}
