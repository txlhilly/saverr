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
    fn basic_header_parsing() {
        // "admin:s3cret" -> YWRtaW46czNjcmV0
        assert!(credentials_match("Basic YWRtaW46czNjcmV0", "admin", "s3cret"));
        assert!(!credentials_match("Basic YWRtaW46czNjcmV0", "admin", "wrong"));
        assert!(!credentials_match("Basic YWRtaW46czNjcmV0", "root", "s3cret"));
        assert!(!credentials_match("Bearer abc", "admin", "s3cret"));
        assert!(!credentials_match("Basic !!!notbase64", "admin", "s3cret"));
    }
}
