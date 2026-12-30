//! Single-user web authentication. Only the setup and session endpoints
//! are public. Plex credentials are independent of the Saverr account.
use std::collections::VecDeque;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use ring::pbkdf2;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use subtle::ConstantTimeEq;

use crate::api::AppState;
use crate::config::{private_file, AppConfig};

const SESSION_SECS: u64 = 12 * 60 * 60;
const COOKIE: &str = "saverr_session";
const ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

#[derive(Serialize, Deserialize)]
struct Account {
    username: String,
    salt: [u8; 16],
    hash: [u8; 32],
    local_bypass: RwLock<bool>,
}

impl Account {
    fn new(username: String, password: &str, local_bypass: bool) -> Self {
        let salt = *Uuid::new_v4().as_bytes();
        let mut hash = [0; 32];
        pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, ROUNDS, &salt, password.as_bytes(), &mut hash);
        Self { username, salt, hash, local_bypass: RwLock::new(local_bypass) }
    }

    fn matches(&self, username: &str, password: &str) -> bool {
        pbkdf2::verify(pbkdf2::PBKDF2_HMAC_SHA256, ROUNDS, &self.salt,
                       password.as_bytes(), &self.hash).is_ok() && username == self.username
    }
}

// External credentials stay in Docker. Only the owner's preference is saved.
#[derive(Serialize, Deserialize)]
struct ExternalAccess {
    username: String,
    local_bypass: bool,
}

fn save_private(path: &std::path::Path, data: &[u8], create_only: bool) -> anyhow::Result<()> {
    let tmp = path.with_file_name(format!(".auth-{}.tmp", Uuid::new_v4()));
    let mut file = private_file(&tmp, true)?;
    let saved = (|| -> anyhow::Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        if create_only {
            crate::storage::publish(&tmp, path)?;
        } else {
            std::fs::rename(&tmp, path)?;
        }
        Ok(())
    })();
    if saved.is_err() { let _ = std::fs::remove_file(tmp); }
    saved
}

struct Session {
    token: String,
    issued: Instant,
}

pub struct Auth {
    account: OnceLock<Account>,
    external: bool,
    sessions: Mutex<VecDeque<Session>>,
    attempts: Mutex<VecDeque<(IpAddr, Instant)>>,
    worker: Arc<tokio::sync::Semaphore>,
}

impl Auth {
    pub fn load(cfg: &mut AppConfig) -> anyhow::Result<Self> {
        let path = cfg.config_dir.join("auth.json");
        let account = OnceLock::new();
        let external = cfg.ui_user.is_some();
        if let (Some(user), Some(pass)) = (cfg.ui_user.take(), cfg.ui_pass.take()) {
            let pref = cfg.config_dir.join("external-access.json");
            let bypass = if pref.try_exists()? {
                let saved: ExternalAccess = serde_json::from_reader(private_file(&pref, false)?)?;
                saved.username == user && saved.local_bypass
            } else { false };
            account.get_or_init(|| Account::new(user, &pass, bypass));
        } else if path.try_exists()? {
            // A damaged auth file must never reopen initial registration.
            let saved: Account = serde_json::from_reader(private_file(&path, false)?)?;
            account.get_or_init(|| saved);
        }
        Ok(Self {
            account, external, sessions: Mutex::default(), attempts: Mutex::default(),
            worker: Arc::new(tokio::sync::Semaphore::new(1)),
        })
    }

    pub fn configured(&self) -> bool { self.account.get().is_some() }

    pub fn source(&self) -> &'static str {
        if self.external { "Docker credentials" }
        else if self.configured() { "Saved Saverr account" }
        else { "Setup required" }
    }

    pub fn mode(&self) -> &'static str {
        match self.account.get() {
            None => "setup required",
            Some(_) if self.local_bypass() => "local bypass enabled",
            Some(_) => "required",
        }
    }

    pub fn local_bypass(&self) -> bool {
        self.account.get().is_some_and(|a| *a.local_bypass.read().unwrap())
    }

    fn bypass(&self, peer: IpAddr, headers: &HeaderMap) -> bool {
        self.local_bypass() && direct_local(peer, headers)
    }

    fn signed_in(&self, headers: &HeaderMap) -> bool {
        let Some(token) = cookie(headers) else { return false };
        self.sessions.lock().unwrap().iter().any(|s| {
            s.issued.elapsed().as_secs() < SESSION_SECS && bool::from(s.token.as_bytes().ct_eq(token.as_bytes()))
        })
    }

    fn allow_attempt(&self, ip: IpAddr) -> bool {
        let mut attempts = self.attempts.lock().unwrap();
        attempts.retain(|(_, t)| t.elapsed() < Duration::from_secs(60));
        if attempts.len() >= 60 || attempts.iter().filter(|(addr, _)| *addr == ip).count() >= 10 {
            return false;
        }
        attempts.push_back((ip, Instant::now()));
        true
    }
}

fn private_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
    }
}

fn direct_local(ip: IpAddr, headers: &HeaderMap) -> bool {
    private_ip(ip)
        && headers.get(header::HOST).and_then(|v| v.to_str().ok()).is_some_and(host_is_local)
        && !headers.keys().any(|key| matches!(key.as_str(), "forwarded" | "via" | "x-real-ip")
                               || key.as_str().starts_with("x-forwarded-"))
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::COOKIE)?.to_str().ok()?.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == COOKIE).then_some(value)
    })
}

fn session_response(headers: &HeaderMap, token: &str, age: u64) -> Response {
    let secure = if headers.get(header::ORIGIN).and_then(|s| s.to_str().ok())
        .is_some_and(|s| s.starts_with("https://")) { "; Secure" } else { "" };
    let value = format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}");
    ([(header::SET_COOKIE, value)], Json(json!({"ok":true}))).into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

pub async fn require_access(State(st): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
                            req: Request, next: Next) -> Response {
    if st.auth.bypass(peer.ip(), req.headers()) || st.auth.signed_in(req.headers()) {
        next.run(req).await
    } else {
        error(StatusCode::UNAUTHORIZED, "Sign in to Saverr.")
    }
}

pub async fn session(State(st): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Json<serde_json::Value> {
    let setup = !st.auth.configured();
    let local = st.auth.bypass(peer.ip(), &headers);
    let signed_in = st.auth.signed_in(&headers);
    Json(json!({"setup":setup, "can_setup":setup && direct_local(peer.ip(), &headers),
                "local":local, "signed_in":signed_in}))
}

#[derive(Deserialize)]
pub struct Credentials {
    username: String,
    password: String,
    #[serde(default)]
    local_bypass: bool,
}

pub async fn setup(State(st): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
                   headers: HeaderMap, Json(input): Json<Credentials>) -> Response {
    if !direct_local(peer.ip(), &headers) {
        return error(StatusCode::FORBIDDEN, "Complete setup directly from the local network.");
    }
    authenticate(st, peer.ip(), headers, input, true).await
}

pub async fn login(State(st): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
                   headers: HeaderMap, Json(input): Json<Credentials>) -> Response {
    authenticate(st, peer.ip(), headers, input, false).await
}

async fn authenticate(st: AppState, ip: IpAddr, headers: HeaderMap, input: Credentials, create: bool) -> Response {
    let auth = st.auth;
    let user = input.username.trim().to_owned();
    if user.is_empty() || user.len() > 128 || input.password.is_empty() || input.password.len() > 1024 {
        return error(StatusCode::BAD_REQUEST, "Enter a username and password within the length limits.");
    }
    if create && input.password.chars().count() < 12 {
        return error(StatusCode::BAD_REQUEST, "Use at least 12 characters for your password.");
    }
    let Ok(permit) = auth.worker.clone().try_acquire_owned() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "Another sign-in is in progress. Try again shortly.");
    };
    if auth.configured() == create {
        return error(StatusCode::CONFLICT, "Account setup has changed. Refresh this page.");
    }
    if !auth.allow_attempt(ip) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Try again in one minute.");
    }
    let store = auth.clone();
    let dir = st.cfg.config_dir.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        let _permit = permit;
        if let Some(account) = store.account.get() {
            return Ok(account.matches(&user, &input.password));
        }
        anyhow::ensure!(create, "Account not configured");
        let account = Account::new(user, &input.password, input.local_bypass);
        save_private(&dir.join("auth.json"), &serde_json::to_vec(&account)?, true)?;
        store.account.get_or_init(|| account);
        log_local_access(ip, input.local_bypass, store.source(), "setup");
        Ok(true)
    }).await;
    match result {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return error(StatusCode::UNAUTHORIZED, "Incorrect username or password."),
        other => {
            tracing::error!("Saverr sign-in failed: {other:?}");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "Could not save or verify the account. Check the server log.");
        }
    }
    let token = Uuid::new_v4().simple().to_string();
    let mut sessions = auth.sessions.lock().unwrap();
    sessions.retain(|s| s.issued.elapsed().as_secs() < SESSION_SECS && Some(s.token.as_str()) != cookie(&headers));
    if sessions.len() >= 32 { sessions.pop_front(); }
    sessions.push_back(Session { token: token.clone(), issued: Instant::now() });
    session_response(&headers, &token, SESSION_SECS)
}

#[derive(Deserialize)]
pub struct AccessChange {
    password: String,
    local_bypass: bool,
}

fn log_local_access(ip: IpAddr, enabled: bool, source: &'static str, via: &'static str) {
    tracing::info!(action = "local_bypass", ip = %ip.to_canonical(), enabled, source, via, "local sign-in preference");
}

pub async fn change_access(State(st): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
                           headers: HeaderMap, Json(change): Json<AccessChange>) -> Response {
    if change.password.is_empty() || change.password.len() > 1024 {
        return error(StatusCode::BAD_REQUEST, "Enter your current Saverr password.");
    }
    let auth = st.auth.clone();
    let Ok(permit) = auth.worker.clone().try_acquire_owned() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "Another account request is in progress. Try again shortly.");
    };
    if !auth.allow_attempt(peer.ip()) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Too many attempts. Try again in one minute.");
    }
    let dir = st.cfg.config_dir.clone();
    let enabled = change.local_bypass;
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        let _permit = permit;
        let Some(account) = auth.account.get() else { return Ok(false) };
        if !account.matches(&account.username, &change.password) { return Ok(false); }
        let (name, data) = if auth.external {
            ("external-access.json", serde_json::to_vec(&ExternalAccess {
                username: account.username.clone(), local_bypass: enabled,
            })?)
        } else {
            let mut updated = serde_json::to_value(account)?;
            updated["local_bypass"] = json!(enabled);
            ("auth.json", serde_json::to_vec(&updated)?)
        };
        save_private(&dir.join(name), &data, false)?;
        let mut current = account.local_bypass.write().unwrap();
        if *current != enabled {
            *current = enabled;
            log_local_access(peer.ip(), enabled, auth.source(), "settings");
        }
        Ok(true)
    }).await;
    match result {
        Ok(Ok(true)) => session(State(st), ConnectInfo(peer), headers).await.into_response(),
        Ok(Ok(false)) => error(StatusCode::FORBIDDEN, "Incorrect Saverr password."),
        other => {
            tracing::error!("Access change failed: {other:?}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "Could not save local access. Check the server log.")
        }
    }
}

pub async fn logout(State(st): State<AppState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie(&headers) {
        let mut sessions = st.auth.sessions.lock().unwrap();
        if let Some(index) = sessions.iter().position(|s| bool::from(s.token.as_bytes().ct_eq(token.as_bytes()))) {
            let session = sessions.remove(index).unwrap();
            drop(sessions);
            if session.issued.elapsed().as_secs() < SESSION_SECS {
                tracing::info!(action = "logout", ip = %peer.ip().to_canonical(), source = st.auth.source(), "signed out");
            }
        }
    }
    session_response(&headers, "", 0)
}

/// Header the web UI sends on every state-changing request. A web page on another site cannot add a
/// custom header without a CORS pre-flight, which this server never allows, so this blocks CSRF.
pub const CSRF_HEADER: &str = "x-saverr-request";

/// Host names that cannot be an attacker's DNS-rebinding domain: IP addresses, `localhost`, single-label
/// names (`optiplex`) and the usual private-network suffixes.
fn host_is_local(host_header: &str) -> bool {
    let h = host_header.trim().to_ascii_lowercase();
    let name = if let Some(rest) = h.strip_prefix('[') {
        return rest.split_once(']').is_some_and(|(addr, _)| {
            addr.parse::<std::net::Ipv6Addr>().is_ok_and(|ip| private_ip(ip.into()))
        });
    } else {
        match h.rsplit_once(':') {
            Some((n, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => n.to_string(),
            _ => h.clone(),
        }
    };
    let name = name.trim_end_matches('.');
    if name.is_empty() {
        return false;
    }
    if let Ok(ip) = name.parse::<std::net::Ipv4Addr>() {
        return private_ip(ip.into());
    }
    if !name.contains('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return true;
    }
    ["local", "lan", "home", "internal", "localdomain", "home.arpa"]
        .iter()
        .any(|suffix| name.ends_with(&format!(".{suffix}")))
}

/// `Origin: http://host:port` must point at this same host.
fn origin_matches_host(origin: &str, host: &str) -> bool {
    let rest = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://"));
    rest.is_some_and(|r| r.trim_end_matches('/').eq_ignore_ascii_case(host.trim()))
}

fn forbidden(msg: &'static str) -> Response {
    (StatusCode::FORBIDDEN, msg).into_response()
}

/// Setup requires a local Host. After setup, custom hosts must sign in.
/// - CSRF: every POST must carry our custom header, and an Origin header (if any) must match Host.
pub async fn request_guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if !st.auth.configured() && req.uri().path() != "/healthz" && !host_is_local(&host) {
        return forbidden(
            "Blocked: unexpected Host header. Open Saverr by IP address or local name, \
             or set SAVERR_USER and SAVERR_PASSWORD to use a custom domain.",
        );
    }
    if !matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD) {
        if req.headers().get(CSRF_HEADER).is_none() {
            return forbidden("Blocked: missing request header.");
        }
        if let Some(origin) = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            if !origin_matches_host(origin, &host) {
                return forbidden("Blocked: cross-site request.");
            }
        }
    }
    next.run(req).await
}

// Run outside request_guard so blocked requests and JSON rejections are counted too.
pub async fn log_attempt(State(auth): State<Arc<Auth>>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
                         req: Request, next: Next) -> Response {
    let action = match (req.method().as_str(), req.uri().path()) {
        ("POST", "/api/auth/login") => "login",
        ("POST", "/api/auth/setup") => "setup",
        _ => return next.run(req).await,
    };
    let response = next.run(req).await;
    let ip = peer.ip().to_canonical();
    let status = response.status().as_u16();
    let source = auth.source();
    if response.status().is_success() {
        tracing::info!(action, %ip, source, status, outcome = "success", "authentication attempt");
    } else {
        tracing::warn!(action, %ip, source, status, outcome = "failure", "authentication attempt");
    }
    response
}

pub async fn security_headers(req: Request, next: Next) -> Response {
    let private = req.uri().path().starts_with("/api/");
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    if private { h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store")); }
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' data:; script-src 'self'; style-src 'self'; \
             connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_allowlist() {
        for ok in ["192.168.1.5:9393", "localhost:9393", "optiplex", "optiplex:9393", "nas.local:9393", "saverr.lan",
                   "[::1]:9393", "10.0.0.2", "plex.home.arpa", "NAS.LOCAL."] {
            assert!(host_is_local(ok), "{ok} should be allowed");
        }
        for bad in ["evil.com", "evil.com:9393", "192.168.1.5.evil.com", "a.b.c", "", "x.local.evil.com", ":9393"] {
            assert!(!host_is_local(bad), "{bad} should be blocked");
        }
    }

    #[test]
    fn origin_must_match_host() {
        assert!(origin_matches_host("http://192.168.1.5:9393", "192.168.1.5:9393"));
        assert!(origin_matches_host("https://Saverr.lan", "saverr.lan"));
        assert!(!origin_matches_host("http://evil.com", "192.168.1.5:9393"));
        assert!(!origin_matches_host("null", "192.168.1.5:9393"));
        assert!(!origin_matches_host("http://192.168.1.5:9393.evil.com", "192.168.1.5:9393"));
    }

    #[test]
    fn local_access_needs_direct_private_peer_and_local_host() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("nas.local:9393"));
        let lan = "192.168.1.12".parse().unwrap();
        assert!(direct_local(lan, &headers));
        assert!(!direct_local("203.0.113.5".parse().unwrap(), &headers));
        headers.insert("x-forwarded-for", HeaderValue::from_static("127.0.0.1"));
        assert!(!direct_local(lan, &headers));
        assert!(!direct_local("203.0.113.5".parse().unwrap(), &headers));
        assert!(!host_is_local("203.0.113.5:9393"));
    }
}
