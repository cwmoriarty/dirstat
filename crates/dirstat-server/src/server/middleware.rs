use std::io::Write as _;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures_util::stream;
use http_body_util::BodyExt;
use serde_json::json;

use super::AppState;

pub(crate) fn api_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        axum::Json(json!({
            "success": false,
            "error": msg.into(),
        })),
    )
        .into_response()
}

pub(super) async fn security_headers_middleware(req: Request<Body>, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; connect-src 'self'; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'self'",
        ),
    );
    resp
}

pub(super) async fn csrf_middleware(req: Request<Body>, next: Next) -> Response {
    let method = req.method();
    if matches!(
        *method,
        Method::POST | Method::PUT | Method::DELETE | Method::PATCH
    ) && !same_origin(req.headers())
    {
        return api_error(StatusCode::FORBIDDEN, "Cross-origin request rejected");
    }
    next.run(req).await
}

pub(super) fn dev_cors_enabled() -> bool {
    std::env::var("SYNDIRSTAT_DEV_CORS").ok().as_deref() == Some("1")
}

pub(super) fn same_origin(headers: &HeaderMap) -> bool {
    same_origin_with_dev_cors(headers, dev_cors_enabled())
}

pub(super) fn same_origin_with_dev_cors(headers: &HeaderMap, allow_dev_cors: bool) -> bool {
    if let Some(sec_fetch) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && !matches!(sec_fetch.trim(), "same-origin" | "none")
    {
        return false;
    }

    let req_host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|h| normalize_host_match(h, allow_dev_cors))
        .unwrap_or_default();

    if let Some(origin_hdr) = headers.get(header::ORIGIN) {
        let Ok(origin_str) = origin_hdr.to_str() else {
            return false;
        };
        let Some(origin_host) = extract_url_host(origin_str) else {
            return false;
        };
        return !req_host.is_empty()
            && normalize_host_match(&origin_host, allow_dev_cors) == req_host;
    }

    if let Some(referer_hdr) = headers.get(header::REFERER) {
        let Ok(ref_str) = referer_hdr.to_str() else {
            return false;
        };
        let Some(ref_host) = extract_url_host(ref_str) else {
            return false;
        };
        return !req_host.is_empty() && normalize_host_match(&ref_host, allow_dev_cors) == req_host;
    }

    true
}

pub(super) fn extract_url_host(raw: &str) -> Option<String> {
    let (_, after_scheme) = raw.split_once("://")?;
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    if hostport.is_empty() {
        return None;
    }
    Some(hostport.to_string())
}

pub(super) fn normalize_host_match(hostport: &str, strip_port: bool) -> String {
    if strip_port {
        host_only(hostport)
    } else {
        hostport.trim().to_ascii_lowercase()
    }
}

pub(super) fn host_only(hostport: &str) -> String {
    let trimmed = hostport.trim();
    if trimmed.starts_with('[')
        && let Some(end) = trimmed.find(']')
    {
        return trimmed[1..end].to_ascii_lowercase();
    }
    if let Some((host, port)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return host.to_ascii_lowercase();
    }
    trimmed.to_ascii_lowercase()
}

const DESKTOP_COOKIE_NAME: &str = "dirstat_desktop_session";

pub(super) fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
    }
    None
}

pub(super) fn has_valid_desktop_cookie(headers: &HeaderMap, expected: &str) -> bool {
    use subtle::ConstantTimeEq;
    let Some(raw) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == DESKTOP_COOKIE_NAME
            && bool::from(v.trim().as_bytes().ct_eq(expected.as_bytes()))
        {
            return true;
        }
    }
    false
}

pub(super) async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    use subtle::ConstantTimeEq;

    let path = req.uri().path();
    if let (Some(expected_tok), Some(expected_cookie)) = (
        state.launch_token.as_deref(),
        state.desktop_session_cookie.as_deref(),
    ) {
        if *req.method() == Method::GET
            && path == "/"
            && let Some(query) = req.uri().query()
            && let Some(supplied) = extract_query_param(query, "launch_token")
        {
            if bool::from(supplied.as_bytes().ct_eq(expected_tok.as_bytes())) {
                let cookie_val = format!(
                    "{DESKTOP_COOKIE_NAME}={expected_cookie}; Path=/; HttpOnly; SameSite=Strict"
                );
                let mut resp = StatusCode::FOUND.into_response();
                resp.headers_mut()
                    .insert(header::LOCATION, HeaderValue::from_static("/"));
                if let Ok(hdr) = HeaderValue::from_str(&cookie_val) {
                    resp.headers_mut().insert(header::SET_COOKIE, hdr);
                }
                return resp;
            }
            return api_error(StatusCode::UNAUTHORIZED, "invalid_launch_token");
        }

        if path.starts_with("/api/")
            && path != "/api/health"
            && !has_valid_desktop_cookie(req.headers(), expected_cookie)
        {
            return api_error(StatusCode::UNAUTHORIZED, "desktop_auth_required");
        }
    }

    if !state.auth.allow(path, req.headers()) {
        return api_error(StatusCode::UNAUTHORIZED, "auth_required");
    }
    next.run(req).await
}

pub(super) async fn gzip_middleware(req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let wants_gzip = *req.method() != Method::HEAD
        && path != "/api/scan/events"
        && path != "/api/duplicates/events"
        && !path.starts_with("/api/media/")
        && path != "/api/media"
        && req
            .headers()
            .get(header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));

    let resp = next.run(req).await;
    if !wants_gzip {
        return resp;
    }

    let status = resp.status();
    if status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED
        || status == StatusCode::PARTIAL_CONTENT
    {
        return resp;
    }

    let headers = resp.headers();
    if headers.contains_key(header::CONTENT_ENCODING) || headers.contains_key(header::CONTENT_RANGE)
    {
        return resp;
    }
    if let Some(ct) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("text/event-stream")
            || lower.starts_with("image/png")
            || lower.starts_with("image/jpeg")
            || lower.starts_with("image/webp")
        {
            return resp;
        }
    }

    let (mut parts, body) = resp.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts
        .headers
        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));

    let encoder = GzEncoder::new(Vec::new(), Compression::fast());
    let compressed_stream = stream::unfold(
        (body, Some(encoder), false),
        |(mut body, mut enc_opt, done)| async move {
            if done {
                return None;
            }
            loop {
                match body.frame().await {
                    Some(Ok(frame)) => {
                        if let Some(data) = frame.data_ref()
                            && !data.is_empty()
                            && let Some(enc) = enc_opt.as_mut()
                        {
                            if let Err(err) = enc.write_all(data) {
                                return Some((Err(err), (body, enc_opt, true)));
                            }
                            if let Err(err) = enc.flush() {
                                return Some((Err(err), (body, enc_opt, true)));
                            }
                            let chunk = std::mem::take(enc.get_mut());
                            if !chunk.is_empty() {
                                return Some((Ok(Bytes::from(chunk)), (body, enc_opt, false)));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        return Some((
                            Err(std::io::Error::other(err.to_string())),
                            (body, enc_opt, true),
                        ));
                    }
                    None => {
                        let enc = enc_opt.take()?;
                        return match enc.finish() {
                            Ok(tail) => Some((Ok(Bytes::from(tail)), (body, None, true))),
                            Err(err) => Some((Err(err), (body, None, true))),
                        };
                    }
                }
            }
        },
    );

    Response::from_parts(parts, Body::from_stream(compressed_stream))
}
