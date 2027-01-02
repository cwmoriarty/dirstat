use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures_util::stream;
use http_body_util::BodyExt;
use serde_json::json;

use crate::auth::is_forwarded_https;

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

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

pub(super) async fn csrf_middleware(req: Request<Body>, next: Next) -> Response {
    let method = req.method();
    let is_loopback_peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(addr)| is_loopback_ip(addr.ip()));
    if matches!(
        *method,
        Method::POST | Method::PUT | Method::DELETE | Method::PATCH
    ) && !same_origin_with_options(req.headers(), dev_cors_enabled(), is_loopback_peer)
    {
        return api_error(StatusCode::FORBIDDEN, "Cross-origin request rejected");
    }
    next.run(req).await
}

pub(super) fn dev_cors_enabled() -> bool {
    dev_cors_from_values(
        std::env::var("DIRSTAT_DEV_CORS").ok().as_deref(),
        std::env::var("SYNDIRSTAT_DEV_CORS").ok().as_deref(),
    )
}

pub(super) fn dev_cors_from_values(dirstat_val: Option<&str>, legacy_val: Option<&str>) -> bool {
    dirstat_val.filter(|v| !v.is_empty()).or(legacy_val) == Some("1")
}

#[allow(dead_code)]
pub(super) fn same_origin(headers: &HeaderMap) -> bool {
    same_origin_with_options(headers, dev_cors_enabled(), false)
}

#[allow(dead_code)]
pub(super) fn same_origin_with_dev_cors(headers: &HeaderMap, allow_dev_cors: bool) -> bool {
    same_origin_with_options(headers, allow_dev_cors, false)
}

pub(super) fn same_origin_with_options(
    headers: &HeaderMap,
    allow_dev_cors: bool,
    trust_forwarded_host: bool,
) -> bool {
    if let Some(sec_fetch) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && !matches!(sec_fetch.trim(), "same-origin" | "none")
    {
        return false;
    }

    let mut allowed_hosts = Vec::with_capacity(2);
    if let Some(h) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        let norm = normalize_host_match(h, allow_dev_cors);
        if !norm.is_empty() {
            allowed_hosts.push(norm);
        }
    }
    if trust_forwarded_host
        && let Some(xfh) = headers
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.split(',').next())
    {
        let norm = normalize_host_match(xfh, allow_dev_cors);
        if !norm.is_empty() {
            allowed_hosts.push(norm);
        }
    }

    let host_matches = |candidate: &str, scheme: &str| -> bool {
        let cand_norm = normalize_host_match(candidate, allow_dev_cors);
        let cand_no_default = strip_default_port(&cand_norm, scheme);
        allowed_hosts.iter().any(|allowed| {
            *allowed == cand_norm || strip_default_port(allowed, scheme) == cand_no_default
        })
    };

    if let Some(origin_hdr) = headers.get(header::ORIGIN) {
        let Ok(origin_str) = origin_hdr.to_str() else {
            return false;
        };
        let Some((scheme, origin_host)) = extract_url_scheme_and_host(origin_str) else {
            return false;
        };
        return !allowed_hosts.is_empty() && host_matches(&origin_host, &scheme);
    }

    if let Some(referer_hdr) = headers.get(header::REFERER) {
        let Ok(ref_str) = referer_hdr.to_str() else {
            return false;
        };
        let Some((scheme, ref_host)) = extract_url_scheme_and_host(ref_str) else {
            return false;
        };
        return !allowed_hosts.is_empty() && host_matches(&ref_host, &scheme);
    }

    true
}

fn extract_url_scheme_and_host(raw: &str) -> Option<(String, String)> {
    let (scheme, after_scheme) = raw.split_once("://")?;
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    if hostport.is_empty() {
        return None;
    }
    Some((scheme.to_ascii_lowercase(), hostport.to_string()))
}

fn strip_default_port<'a>(hostport: &'a str, scheme: &str) -> &'a str {
    match scheme {
        "https" => hostport.strip_suffix(":443").unwrap_or(hostport),
        "http" => hostport.strip_suffix(":80").unwrap_or(hostport),
        _ => hostport,
    }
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

pub(super) fn has_valid_desktop_cookie(
    headers: &HeaderMap,
    cookie_name: &str,
    expected: &str,
) -> bool {
    use subtle::ConstantTimeEq;
    for raw in headers.get_all(header::COOKIE) {
        let Ok(s) = raw.to_str() else {
            continue;
        };
        for part in s.split(';') {
            if let Some((k, v)) = part.trim().split_once('=')
                && k.trim() == cookie_name
                && bool::from(v.trim().as_bytes().ct_eq(expected.as_bytes()))
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_desktop_authenticated(state: &AppState, headers: &HeaderMap) -> bool {
    state
        .desktop_session_cookie
        .as_deref()
        .is_some_and(|expected| {
            has_valid_desktop_cookie(headers, &state.desktop_cookie_name, expected)
        })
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
            if !bool::from(supplied.as_bytes().ct_eq(expected_tok.as_bytes())) {
                return api_error(StatusCode::UNAUTHORIZED, "invalid_launch_token");
            }
            if state
                .launch_token_redeemed
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return api_error(StatusCode::UNAUTHORIZED, "launch_token_already_redeemed");
            }
            let secure_attr = if is_forwarded_https(req.headers()) {
                "; Secure"
            } else {
                ""
            };
            let cookie_val = format!(
                "{}={expected_cookie}; Path=/; HttpOnly; SameSite=Strict{secure_attr}",
                state.desktop_cookie_name
            );
            let mut resp = StatusCode::FOUND.into_response();
            resp.headers_mut()
                .insert(header::LOCATION, HeaderValue::from_static("/"));
            if let Ok(hdr) = HeaderValue::from_str(&cookie_val) {
                resp.headers_mut().insert(header::SET_COOKIE, hdr);
            }
            return resp;
        }

        if path.starts_with("/api/") && path != "/api/health" {
            if !has_valid_desktop_cookie(req.headers(), &state.desktop_cookie_name, expected_cookie)
            {
                return api_error(StatusCode::UNAUTHORIZED, "desktop_auth_required");
            }
            // Desktop session cookie authenticates this desktop window directly without
            // locking it behind a password previously configured in --serve mode.
            return next.run(req).await;
        }
        return next.run(req).await;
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

    const GZIP_FLUSH_THRESHOLD: usize = 64 * 1024;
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
                            if enc.get_ref().len() >= GZIP_FLUSH_THRESHOLD {
                                let chunk = std::mem::take(enc.get_mut());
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
