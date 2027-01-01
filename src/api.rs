//! JSON API used by the web UI, plus static file serving.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::{AppConfig, Logger, SettingsStore};
use crate::download::DownloadManager;
use crate::recovery::{DownloadRequest, Pending, State as RecoveryState};
use crate::plex::{MediaType, PlexServer, PlexTv, VERSION};

#[derive(Clone)]
pub struct AppState {
    pub auth: Arc<crate::auth::Auth>,
    pub cfg: Arc<AppConfig>,
    pub settings: Arc<SettingsStore>,
    pub downloads: Arc<DownloadManager>,
    pub tv: Arc<PlexTv>,
    pub logger: Arc<Logger>,
    pub pending_pin: Arc<tokio::sync::Mutex<Option<(i64, String, std::time::Instant)>>>,
}

impl AppState {
    fn server(&self) -> Result<PlexServer, ApiError> {
        PlexServer::from_settings(&self.settings.get()).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))
    }
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
    fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

/// Failures talking to Plex are reported as 502 so the UI can show "check settings / server".
fn upstream(st: &AppState, e: anyhow::Error) -> ApiError {
    // The full chain (with OS-level detail such as "connection refused") goes to the log only; the UI
    // gets the short message, so the app cannot be used as a port scanner through its error text.
    st.logger.error(&format!("{e:#}"));
    ApiError::new(StatusCode::BAD_GATEWAY, format!("{e}"))
}

type ApiResult<T> = Result<Json<T>, ApiError>;

// ---------------------------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------------------------

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/settings", get(get_settings).post(save_settings))
        .route("/auth/pin", post(pin_create))
        .route("/auth/pin/check", post(pin_check))
        .route("/auth/token", post(save_token))
        .route("/auth/local-access", post(crate::auth::change_access))
        .route("/servers", get(list_servers))
        .route("/servers/select", post(select_server))
        .route("/servers/test", post(test_server))
        .route("/search", get(search))
        .route("/children", get(children))
        .route("/thumb", get(thumb))
        .route("/download", post(start_download))
        .route("/download/status", get(download_status))
        .route("/download/pause", post(download_pause))
        .route("/download/resume", post(download_resume))
        .route("/download/recover", post(recover_download))
        .route("/download/cancel", post(download_cancel))
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), crate::auth::require_access))
        .route("/auth/session", get(crate::auth::session))
        .route("/auth/setup", post(crate::auth::setup))
        .route("/auth/login", post(crate::auth::login))
        .route("/auth/logout", post(crate::auth::logout));

    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .nest("/api", api)
        .fallback(static_file)
        .layer(axum::middleware::from_fn_with_state(state.clone(), crate::auth::request_guard))
        .layer(axum::middleware::from_fn_with_state(state.auth.clone(), crate::auth::log_attempt))
        .layer(axum::middleware::from_fn(crate::auth::security_headers))
        .with_state(state)
}

// ---------------------------------------------------------------------------------------------
// Status & settings
// ---------------------------------------------------------------------------------------------

const NOT_CONFIGURED: &str = "Settings are not fully configured.\nPlease click the gear icon before searching.";

async fn status(State(st): State<AppState>) -> Json<Value> {
    let s = st.settings.get();
    Json(json!({
        "version": VERSION,
        "configured": s.is_configured(),
        "message": if s.is_configured() { "" } else { NOT_CONFIGURED },
    }))
}

fn settings_json(st: &AppState) -> Value {
    let s = st.settings.get();
    json!({
        "name": s.name,
        "server": s.server,
        "ssl": s.ssl,
        "allow_insecure": s.accept_invalid_certs(),
        "logging": s.logging,
        "auto_resume": s.auto_resume,
        "credential_source": st.auth.source(),
        "login_enabled": st.auth.configured(),
        "local_bypass": st.auth.local_bypass(),
        "has_user_token": !s.user_token.is_empty(),
        "has_server_token": !s.server_token.is_empty(),
        "configured": s.is_configured(),
        "download_dir": st.cfg.download_dir.to_string_lossy(),
        // Where each media type is really saved (full paths, always set), and the built-in defaults.
        "paths": {
            "movie": download_base(&st.cfg.download_dir, &s, MediaType::Movie).to_string_lossy(),
            "show": download_base(&st.cfg.download_dir, &s, MediaType::Show).to_string_lossy(),
            "artist": download_base(&st.cfg.download_dir, &s, MediaType::Artist).to_string_lossy(),
        },
        "defaults": {
            "movie": st.cfg.download_dir.join(default_dir(MediaType::Movie)).to_string_lossy(),
            "show": st.cfg.download_dir.join(default_dir(MediaType::Show)).to_string_lossy(),
            "artist": st.cfg.download_dir.join(default_dir(MediaType::Artist)).to_string_lossy(),
        },
        "version": VERSION,
    })
}

fn default_dir(mt: MediaType) -> &'static str {
    match mt {
        MediaType::Movie => crate::config::DEFAULT_MOVIE_DIR,
        MediaType::Show => crate::config::DEFAULT_SHOW_DIR,
        MediaType::Artist => crate::config::DEFAULT_ARTIST_DIR,
    }
}

/// The subfolder (relative to the download root) that is really used for a media type.
/// Stored `""` means "default name"; stored `"."` means the root itself.
fn effective_rel(s: &crate::config::Settings, mt: MediaType) -> String {
    let stored = match mt {
        MediaType::Movie => &s.movie_path,
        MediaType::Show => &s.show_path,
        MediaType::Artist => &s.artist_path,
    };
    match stored.as_str() {
        "" => default_dir(mt).to_string(),
        "." => String::new(),
        other => other.to_string(),
    }
}

/// Where a given media type is saved (final folder).
fn download_base(root: &std::path::Path, s: &crate::config::Settings, mt: MediaType) -> std::path::PathBuf {
    let rel = effective_rel(s, mt);
    if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    }
}

/// In-progress files for a final folder live under `<root>/incomplete/<same subfolder>`.
fn incomplete_for(root: &std::path::Path, base: &std::path::Path) -> std::path::PathBuf {
    let rel = base.strip_prefix(root).unwrap_or(std::path::Path::new(""));
    root.join(crate::config::INCOMPLETE_DIR).join(rel)
}

/// Create a folder if needed and make sure Saverr can really write into it. Runs as the container's
/// non-root user, so anything created is owned by that user. A folder that already exists but belongs to
/// someone else (for example root, because Docker created it for a bind mount) is reported here, before a
/// download is started, instead of failing when the finished file is moved into place.
async fn make_dir(path: &std::path::Path) -> Result<(), String> {
    let who = crate::config::run_as().map(|u| format!(" (Saverr runs as user {u})")).unwrap_or_default();
    let dir = crate::config::blocking(|| crate::storage::Dir::open(path, true)).map_err(|e| {
        format!(
            "Could not create {}: {e}{who}. Make the parent folder writable by that user, e.g. on the host: sudo chown -R {} <your downloads folder>.",
            path.display(),
            crate::config::run_as().unwrap_or_else(|| "UID:GID".into())
        )
    })?;
    let probe = dir.path.join(format!(".saverr-write-test-{}", uuid::Uuid::new_v4()));
    let wrote = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&probe).await;
    if wrote.is_ok() {
        let _ = tokio::fs::remove_file(&probe).await;
    }
    wrote.map(|_| ()).map_err(|e| {
        format!(
            "Saverr cannot write to {}: {e}{who}. The folder is probably owned by root or another user; \
             on the host run: sudo chown -R {} <your downloads folder>/{} (or set PUID and PGID in .env to its owner).",
            path.display(),
            crate::config::run_as().unwrap_or_else(|| "UID:GID".into()),
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        )
    })
}

/// Create the default download folder, the hidden incomplete folder and every mapped folder.
pub async fn ensure_download_dirs(root: &std::path::Path, s: &crate::config::Settings) -> Result<(), String> {
    make_dir(root).await?;
    make_dir(&root.join(crate::config::INCOMPLETE_DIR)).await?;
    for mt in [MediaType::Movie, MediaType::Show, MediaType::Artist] {
        make_dir(&download_base(root, s, mt)).await?;
    }
    Ok(())
}

async fn get_settings(State(st): State<AppState>) -> Json<Value> {
    Json(settings_json(&st))
}

#[derive(Deserialize)]
struct SettingsUpdate {
    name: Option<String>,
    /// `host:port`. A leading http:// or https:// is accepted and sets the SSL flag.
    server: Option<String>,
    server_token: Option<String>,
    ssl: Option<bool>,
    /// Accept self-signed / mismatched certificates (only meaningful with `ssl`).
    allow_insecure: Option<bool>,
    logging: Option<bool>,
    auto_resume: Option<bool>,
    /// Per-media-type download folders (inside the download root). Blank restores the default.
    movie_path: Option<String>,
    show_path: Option<String>,
    artist_path: Option<String>,
}

/// Validate an optional folder field against the download root and return what to store:
/// blank -> `""` (use this media type's default), the download root itself -> `"."`,
/// anything else -> the validated subfolder.
fn check_folder(root: &std::path::Path, v: &Option<String>, label: &str) -> Result<Option<String>, ApiError> {
    match v {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(Some(String::new())),
        Some(s) => {
            let rel = crate::util::normalize_subdir(root, s).map_err(|e| ApiError::bad(format!("{label}: {e}")))?;
            Ok(Some(if rel.is_empty() { ".".to_string() } else { rel }))
        }
    }
}

/// Accepts "http://host:32400/", "host", "host:32400" and returns ("host:32400", Some(is_https)).
fn normalize_server(input: &str) -> Result<(String, Option<bool>), ApiError> {
    let s = input.trim();
    let (rest, https) = if let Some(r) = s.strip_prefix("https://") {
        (r, Some(true))
    } else if let Some(r) = s.strip_prefix("http://") {
        (r, Some(false))
    } else {
        (s, None)
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return Ok((String::new(), https));
    }
    let valid = rest
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']' | b'_'));
    if !valid {
        return Err(ApiError::bad("Server must look like host:port, for example 192.168.1.10:32400"));
    }
    let with_port = if rest.rsplit_once(':').map(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty()).unwrap_or(false) {
        rest.to_string()
    } else if rest.starts_with('[') && rest.ends_with(']') || !rest.contains(':') {
        format!("{rest}:32400")
    } else {
        rest.to_string()
    };
    Ok((with_port, https))
}

#[derive(Debug)]
struct MissingToken;
impl std::fmt::Display for MissingToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Enter the access token for the new server (or pick it from the server list).")
    }
}
impl std::error::Error for MissingToken {}

async fn save_settings(State(st): State<AppState>, Json(u): Json<SettingsUpdate>) -> ApiResult<Value> {
    let server = match &u.server {
        Some(s) => Some(normalize_server(s)?),
        None => None,
    };
    let root = &st.cfg.download_dir;
    let movie_path = check_folder(root, &u.movie_path, "Movies folder")?;
    let show_path = check_folder(root, &u.show_path, "TV Shows folder")?;
    let artist_path = check_folder(root, &u.artist_path, "Artists folder")?;
    // Create the folders now so a typo or a read-only mount is reported while the user is looking at it.
    let mut preview = st.settings.get();
    if let Some(p) = &movie_path {
        preview.movie_path = p.clone();
    }
    if let Some(p) = &show_path {
        preview.show_path = p.clone();
    }
    if let Some(p) = &artist_path {
        preview.artist_path = p.clone();
    }
    // Only the folders being changed are checked, so one unusable folder never blocks unrelated settings.
    for (mt, changed) in [
        (MediaType::Movie, movie_path.is_some()),
        (MediaType::Show, show_path.is_some()),
        (MediaType::Artist, artist_path.is_some()),
    ] {
        if changed {
            make_dir(&download_base(root, &preview, mt)).await.map_err(ApiError::bad)?;
        }
    }
    st.settings
        .try_update(|s| {
            if let Some(p) = &movie_path {
                s.movie_path = p.clone();
            }
            if let Some(p) = &show_path {
                s.show_path = p.clone();
            }
            if let Some(p) = &artist_path {
                s.artist_path = p.clone();
            }
            if let Some(n) = &u.name {
                s.name = n.trim().to_string();
            }
            if let Some((host, https)) = &server {
                if !host.eq_ignore_ascii_case(&s.server) {
                    if u.server_token.as_deref().unwrap_or("").trim().is_empty() {
                        return Err(MissingToken.into());
                    }
                    s.allow_insecure = Some(false);
                    s.machine_id.clear();
                    if u.name.is_none() { s.name.clear(); }
                }
                s.server = host.clone();
                if u.ssl.is_none() {
                    if let Some(h) = https {
                        s.ssl = *h;
                    }
                }
                if s.name.is_empty() {
                    s.name = host.clone();
                }
            }
            if let Some(t) = &u.server_token {
                if !t.trim().is_empty() {
                    s.server_token = t.trim().to_string();
                }
            }
            if let Some(v) = u.ssl {
                s.ssl = v;
            }
            if let Some(v) = u.allow_insecure {
                s.allow_insecure = Some(v);
            }
            if let Some(v) = u.logging {
                s.logging = v;
            }
            if let Some(v) = u.auto_resume {
                s.auto_resume = v;
            }
            Ok(())
        })
        .map_err(|e| if e.is::<MissingToken>() { ApiError::bad(e.to_string()) } else { upstream_internal(&st, e) })?;
    Ok(Json(settings_json(&st)))
}

fn upstream_internal(st: &AppState, e: anyhow::Error) -> ApiError {
    st.logger.error(&format!("{e:#}"));
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("Error saving settings: {e:#}"))
}

// ---------------------------------------------------------------------------------------------
// plex.tv sign-in & server selection
// ---------------------------------------------------------------------------------------------

async fn pin_create(State(st): State<AppState>) -> ApiResult<Value> {
    let client_id = st.settings.get().client_id;
    let pin = st.tv.create_pin(&client_id).await.map_err(|e| upstream(&st, e))?;
    *st.pending_pin.lock().await = Some((pin.id, pin.code.clone(), std::time::Instant::now()));
    Ok(Json(json!({ "id": pin.id, "code": pin.code, "auth_url": pin.auth_url })))
}

#[derive(Deserialize)]
struct PinCheck {
    id: i64,
    code: String,
}

async fn pin_check(State(st): State<AppState>, Json(q): Json<PinCheck>) -> ApiResult<Value> {
    // Serialize polls so an approved PIN is consumed exactly once.
    let mut pending = st.pending_pin.lock().await;
    if !pending.as_ref().is_some_and(|(id, code, created)| {
        *id == q.id && *code == q.code && created.elapsed().as_secs() < 300
    }) {
        return Err(ApiError::bad("Unknown or expired sign-in code. Start again."));
    }
    let client_id = st.settings.get().client_id;
    match st.tv.check_pin(&client_id, q.id, &q.code).await {
        Ok(Some(token)) => {
            let user = st.tv.username(&client_id, &token).await.unwrap_or_default();
            st.settings.update(|s| s.user_token = token).map_err(|e| upstream_internal(&st, e))?;
            *pending = None;
            Ok(Json(json!({ "linked": true, "user": user })))
        }
        Ok(None) => Ok(Json(json!({ "linked": false }))),
        Err(e) => Err(upstream(&st, e)),
    }
}

#[derive(Deserialize)]
struct TokenBody {
    token: String,
}

/// Manual alternative to the PIN flow: paste an existing account token.
async fn save_token(State(st): State<AppState>, Json(b): Json<TokenBody>) -> ApiResult<Value> {
    let token = b.token.trim().to_string();
    if token.is_empty() {
        return Err(ApiError::bad("Enter a token"));
    }
    let client_id = st.settings.get().client_id;
    let user = st.tv.username(&client_id, &token).await.map_err(|e| upstream(&st, e))?;
    let mut pending = st.pending_pin.lock().await;
    st.settings.update(|s| s.user_token = token).map_err(|e| upstream_internal(&st, e))?;
    *pending = None;
    Ok(Json(json!({ "user": user })))
}

fn require_user_token(st: &AppState) -> Result<(String, String), ApiError> {
    let s = st.settings.get();
    if s.user_token.is_empty() {
        return Err(ApiError::bad("Not signed in to Plex. Link your account first."));
    }
    Ok((s.client_id, s.user_token))
}

async fn list_servers(State(st): State<AppState>) -> ApiResult<Value> {
    let (client_id, token) = require_user_token(&st)?;
    let servers = st.tv.servers(&client_id, &token).await.map_err(|e| upstream(&st, e))?;
    // Access tokens stay on the server.
    let out: Vec<Value> = servers
        .iter()
        .map(|s| json!({ "id": s.id, "name": s.name, "owned": s.owned, "connections": s.connections }))
        .collect();
    Ok(Json(json!({ "servers": out })))
}

#[derive(Deserialize)]
struct SelectServer {
    id: String,
    connection: crate::plex::Connection,
}

async fn select_server(State(st): State<AppState>, Json(b): Json<SelectServer>) -> ApiResult<Value> {
    let (client_id, token) = require_user_token(&st)?;
    let servers = st.tv.servers(&client_id, &token).await.map_err(|e| upstream(&st, e))?;
    // Plex can reorder connections between listing and saving. Only persist
    // values from the fresh Plex response, never the browser's copy.
    let stale = || ApiError::new(StatusCode::CONFLICT,
        "The selected Plex server or connection changed. Click List Servers and select it again.");
    let mut matches = servers.iter().filter(|s| s.id == b.id);
    let server = matches.next().ok_or_else(stale)?;
    if matches.next().is_some() {
        return Err(stale());
    }
    let conn = server.connections.iter().find(|c| *c == &b.connection).ok_or_else(stale)?;
    let ssl = conn.protocol == "https";
    // HTTPS uses plex.tv's `*.plex.direct` name, which has a valid certificate, so verification stays on.
    // Plain HTTP connects to the address directly (no DNS lookup needed).
    let host = if ssl && !conn.host.is_empty() {
        conn.host.clone()
    } else if conn.address.contains(':') && !conn.address.starts_with('[') {
        format!("[{}]:{}", conn.address, conn.port) // IPv6 literal
    } else {
        format!("{}:{}", conn.address, conn.port)
    };
    if server.access_token.is_empty() {
        return Err(ApiError::bad("plex.tv did not return an access token for this server."));
    }
    let (name, access) = (server.name.clone(), server.access_token.clone());
    st.settings
        .update(|s| {
            s.name = name;
            s.server = host;
            s.machine_id = server.id.clone();
            s.server_token = access;
            s.ssl = ssl;
            s.allow_insecure = Some(false);
        })
        .map_err(|e| upstream_internal(&st, e))?;
    Ok(Json(settings_json(&st)))
}

async fn test_server(State(st): State<AppState>) -> ApiResult<Value> {
    let server = st.server()?;
    let info = server.identity().await.map_err(|e| upstream(&st, e))?;
    Ok(Json(json!({ "ok": true, "server": info })))
}

// ---------------------------------------------------------------------------------------------
// Browsing
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(rename = "type")]
    kind: MediaType,
    q: String,
}

async fn search(State(st): State<AppState>, Query(q): Query<SearchQuery>) -> ApiResult<Value> {
    let server = st.server()?;
    let items = server.search(q.kind, &q.q).await.map_err(|e| {
        if e.to_string().starts_with("Enter something") {
            ApiError::bad(e.to_string())
        } else {
            upstream(&st, e)
        }
    })?;
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
struct IdQuery {
    id: String,
}

/// Seasons/albums of a show/artist, or episodes/tracks of a season/album.
async fn children(State(st): State<AppState>, Query(q): Query<IdQuery>) -> ApiResult<Value> {
    if !crate::util::is_valid_id(&q.id) {
        return Err(ApiError::bad("invalid item id"));
    }
    let server = st.server()?;
    let items = server.children(&q.id).await.map_err(|e| upstream(&st, e))?;
    Ok(Json(json!({ "items": items })))
}

async fn thumb(State(st): State<AppState>, Query(q): Query<IdQuery>) -> Result<Response, ApiError> {
    if !crate::util::is_valid_id(&q.id) {
        return Err(ApiError::bad("invalid item id"));
    }
    let server = st.server()?;
    let resp = server.thumb(&q.id).await.map_err(|e| ApiError::new(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    let ctype = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.starts_with("image/"))
        .unwrap_or("image/jpeg")
        .to_string();
    Ok((
        [(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "private, max-age=3600".to_string())],
        Body::from_stream(resp.bytes_stream()),
    )
        .into_response())
}

// ---------------------------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------------------------

async fn start_download(State(st): State<AppState>, Json(r): Json<DownloadRequest>) -> ApiResult<Value> {
    begin_download(&st, r, None).await
}

async fn begin_download(st: &AppState, r: DownloadRequest, pending: Option<&Pending>) -> ApiResult<Value> {
    if !crate::util::is_valid_id(&r.id) {
        return Err(ApiError::bad("invalid item id"));
    }
    let settings = st.settings.get();
    let server = PlexServer::from_settings(&settings).map_err(|e| ApiError::bad(e.to_string()))?;
    let root = &st.cfg.download_dir;
    let base = download_base(root, &settings, r.media_type);
    if let Some(p) = pending {
        if p.source != server.source_id() || p.base != base {
            return Err(ApiError::bad("Restore the original Plex server and download folder before resuming."));
        }
    }
    let incomplete = incomplete_for(root, &base);
    for dir in [&base, &incomplete] {
        if let Err(msg) = make_dir(dir).await {
            st.logger.error(&msg);
            return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, msg));
        }
    }
    let plan_server = server.clone();
    let (mt, scope, id) = (r.media_type, r.scope, r.id.clone());
    st.downloads
        .start(r, pending.map(|p| p.ticket.as_str()), settings.auto_resume, server, base, incomplete,
               async move { plan_server.plan(mt, scope, &id).await })
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(json!({ "started": true })))
}

pub async fn recover_at_startup(st: &AppState) {
    if !st.settings.get().auto_resume || !st.auth.configured() { return; }
    let Some(p) = st.downloads.recovery.get() else { return };
    if !matches!(p.state, RecoveryState::Interrupted | RecoveryState::Failed) { return; }
    match begin_download(st, p.request.clone(), Some(&p)).await {
        Ok(_) => tracing::info!("automatically resuming incomplete download"),
        Err(e) => st.logger.error(&format!("Could not automatically resume download: {}", e.message)),
    }
}

#[derive(Deserialize)]
struct RecoveryChoice {
    ticket: String,
    action: RecoveryAction,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum RecoveryAction { Resume, Cancel }

async fn recover_download(State(st): State<AppState>, Json(choice): Json<RecoveryChoice>) -> ApiResult<Value> {
    let mut pending = st.downloads.recovery.get().filter(|p| p.ticket == choice.ticket)
        .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "The pending download changed. Refresh the page."))?;
    match choice.action {
        RecoveryAction::Resume => {
            let response = begin_download(&st, pending.request.clone(), Some(&pending)).await?;
            st.logger.download_action("Resume", &pending.file);
            Ok(response)
        }
        RecoveryAction::Cancel => {
            // Legacy records have no relative path or part key. Reconstruct them
            // only when Plex identifies one matching item in the original plan.
            if pending.relative_file.is_none() || pending.part_key.is_none() {
                let server = st.server()?;
                let r = &pending.request;
                if pending.source != server.source_id() || !crate::util::is_valid_id(&r.id) {
                    return Err(ApiError::bad("Restore the original Plex server to verify this older download."));
                }
                let plan = server.plan(r.media_type, r.scope, &r.id).await.map_err(|e| upstream(&st, e))?;
                let mut matches = plan.files.iter().filter(|f| f.size == pending.size &&
                    (r.scope == crate::plex::Scope::Item ||
                        f.rel_path.file_name() == Some(std::ffi::OsStr::new(&pending.file))));
                let file = matches.next().filter(|_| matches.next().is_none())
                    .ok_or_else(|| ApiError::bad("Cannot uniquely identify this older partial file. Nothing removed."))?;
                pending.relative_file = Some(if r.scope == crate::plex::Scope::Item {
                    std::path::PathBuf::from(&pending.file)
                } else { file.rel_path.clone() });
                pending.part_key = Some(file.part_key.clone());
            }
            st.downloads.cancel_pending(&pending, &st.cfg.download_dir)
                .map_err(|e| ApiError::new(StatusCode::CONFLICT, e.to_string()))?;
            st.logger.download_action("Cancel", &pending.file);
            Ok(Json(json!({ "cancelled": true })))
        }
    }
}

async fn download_status(State(st): State<AppState>) -> Json<Value> {
    let snapshot = st.downloads.snapshot();
    let mut status = serde_json::to_value(&snapshot).unwrap_or(Value::Null);
    if !snapshot.active {
        if let Some(p) = st.downloads.recovery.get() {
            status["recovery"] = json!({
                "ticket": p.ticket, "title": p.title, "file": p.file, "size": p.size, "state": p.state,
            });
        }
    }
    Json(status)
}

async fn download_pause(State(st): State<AppState>) -> ApiResult<Value> {
    st.downloads.pause().map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(json!({ "ok": true })))
}

async fn download_resume(State(st): State<AppState>) -> ApiResult<Value> {
    st.downloads.resume().map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(json!({ "ok": true })))
}

async fn download_cancel(State(st): State<AppState>) -> ApiResult<Value> {
    st.downloads.cancel().map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------------------------------------
// Static files (embedded in the binary)
// ---------------------------------------------------------------------------------------------

#[derive(RustEmbed)]
#[folder = "static/"]
struct Assets;

async fn static_file(uri: Uri, headers: axum::http::HeaderMap) -> Response {
    let path = match uri.path().trim_start_matches('/') {
        "" => "index.html",
        p => p,
    };
    match Assets::get(path) {
        Some(file) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            // Revalidate on every load: a 304 is cheap, and a new release is never hidden by a stale cache.
            let etag = format!("\"{}\"", file.metadata.sha256_hash().iter().take(8).map(|b| format!("{b:02x}")).collect::<String>());
            if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
                return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag), (header::CACHE_CONTROL, "no-cache".to_string())])
                    .into_response();
            }
            let body = match file.data {
                std::borrow::Cow::Borrowed(b) => axum::body::Body::from(axum::body::Bytes::from_static(b)),
                std::borrow::Cow::Owned(v) => axum::body::Body::from(v),
            };
            (
                [
                    (header::CONTENT_TYPE, mime.as_ref().to_string()),
                    (header::CACHE_CONTROL, "no-cache".to_string()),
                    (header::ETAG, etag),
                ],
                body,
            )
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_normalisation() {
        assert_eq!(normalize_server("192.168.1.5").unwrap(), ("192.168.1.5:32400".into(), None));
        assert_eq!(normalize_server("plex.lan:32400").unwrap(), ("plex.lan:32400".into(), None));
        assert_eq!(normalize_server("https://plex.lan:443/").unwrap(), ("plex.lan:443".into(), Some(true)));
        assert_eq!(normalize_server("http://10.0.0.2:32400").unwrap(), ("10.0.0.2:32400".into(), Some(false)));
        assert!(normalize_server("evil.com/path?x=1").is_err());
        assert!(normalize_server("a b").is_err());
    }
}
