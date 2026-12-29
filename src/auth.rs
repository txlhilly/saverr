//! Optional HTTP Basic auth for the web UI (enabled by SAVERR_USER + SAVERR_PASSWORD),
//! plus baseline security headers.

use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use subtle::ConstantTimeEq;

use crate::api::AppState;

fn credentials_match(header_value: &str, user: &str, pass: &str) -> bool {
    let Some(b64) = header_value.strip_prefix("Basic ") else { return false };
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else { return false };
    let Ok(text) = String::from_utf8(raw) else { return false };
    let Some((u, p)) = text.split_once(':') else { return false };
    // Evaluate both comparisons so timing does not reveal which one failed.
    let u_ok = u.as_bytes().ct_eq(user.as_bytes());
    let p_ok = p.as_bytes().ct_eq(pass.as_bytes());
    (u_ok & p_ok).into()
}

pub async fn basic_auth(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let open = req.uri().path() == "/healthz";
    let authorised = match (&st.cfg.ui_user, &st.cfg.ui_pass) {
        (Some(u), Some(p)) => {
            open || req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(|v| credentials_match(v, u, p))
                .unwrap_or(false)
        }
        _ => true,
    };
    if !authorised {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"Saverr\", charset=\"UTF-8\"")],
            "Authentication required",
        )
            .into_response();
    }
    next.run(req).await
}

/// Header the web UI sends on every state-changing request. A web page on another site cannot add a
/// custom header without a CORS pre-flight, which this server never allows, so this blocks CSRF.
pub const CSRF_HEADER: &str = "x-saverr-request";

/// Host names that cannot be an attacker's DNS-rebinding domain: IP addresses, `localhost`, single-label
/// names (`optiplex`) and the usual private-network suffixes.
fn host_is_local(host_header: &str) -> bool {
    let h = host_header.trim().to_ascii_lowercase();
    let name = if let Some(rest) = h.strip_prefix('[') {
        return rest.contains(']'); // IPv6 literal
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
    if name.parse::<std::net::Ipv4Addr>().is_ok() || name == "localhost" || !name.contains('.') {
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

/// Defences for a UI that may run without a login:
/// - DNS rebinding: without a login, only accept Host headers that are not an attacker-style domain.
/// - CSRF: every POST must carry our custom header, and an Origin header (if any) must match Host.
pub async fn request_guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if st.cfg.ui_user.is_none() && !host_is_local(&host) {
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

pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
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
    fn basic_header_parsing() {
        // "admin:s3cret" -> YWRtaW46czNjcmV0
        assert!(credentials_match("Basic YWRtaW46czNjcmV0", "admin", "s3cret"));
        assert!(!credentials_match("Basic YWRtaW46czNjcmV0", "admin", "wrong"));
        assert!(!credentials_match("Basic YWRtaW46czNjcmV0", "root", "s3cret"));
        assert!(!credentials_match("Bearer abc", "admin", "s3cret"));
        assert!(!credentials_match("Basic !!!notbase64", "admin", "s3cret"));
    }
}
