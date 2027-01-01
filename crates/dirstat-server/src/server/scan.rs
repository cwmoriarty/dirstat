use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use dirstat_scan::db::{Database, DbError};
use dirstat_scan::models::{ScanOptions, ScanSnapshot, SnapshotSummary};
use dirstat_scan::platform::{strip_extended_win_path, to_extended_win_path};
use dirstat_scan::product::ProductKind;
use dirstat_scan::scanner::{ScanError, Scanner};
use dirstat_scan::tree_json::{
    DEFAULT_INITIAL_TREE_DEPTH, LARGE_TREE_NODE_THRESHOLD, MAX_CHILDREN_PER_DIR,
    write_snapshot_json_with_depth,
};
use dirstat_scan::volumes::lexical_clean;
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use tokio_stream::StreamExt as _;

use crate::alerts;
use crate::media;
use crate::watcher::FsWatcher;

use super::middleware::api_error;
use super::{AppState, MAX_BODY_LIMIT};

pub(super) struct ScanLaunchGuard(Arc<AtomicBool>);

impl ScanLaunchGuard {
    pub(super) fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(Arc::clone(flag)))
    }
}

impl Drop for ScanLaunchGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_scan_task(
    db: Arc<Database>,
    scanner: Arc<Scanner>,
    watcher: Option<Arc<FsWatcher>>,
    active_scan_root: Arc<Mutex<Option<PathBuf>>>,
    last_scan_save_error: Arc<Mutex<Option<String>>>,
    allowed_media_roots: Arc<RwLock<media::AllowedMediaRootsCache>>,
    launch_guard: ScanLaunchGuard,
    target_path: PathBuf,
    opts_override: Option<ScanOptions>,
    scheduled: bool,
    allow_local_webhooks: bool,
    product: ProductKind,
) -> Result<ScanSnapshot, String> {
    struct ActiveRootGuard {
        active_scan_root: Arc<Mutex<Option<PathBuf>>>,
        allowed_media_roots: Arc<RwLock<media::AllowedMediaRootsCache>>,
    }
    impl Drop for ActiveRootGuard {
        fn drop(&mut self) {
            *self
                .active_scan_root
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            media::invalidate_allowed_media_roots_cache(&self.allowed_media_roots);
        }
    }
    *last_scan_save_error
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    *active_scan_root.lock().unwrap_or_else(|e| e.into_inner()) = Some(target_path.clone());
    media::invalidate_allowed_media_roots_cache(&allowed_media_roots);
    let active_root_guard = ActiveRootGuard {
        active_scan_root,
        allowed_media_roots: Arc::clone(&allowed_media_roots),
    };
    let settings = {
        let db_c = Arc::clone(&db);
        tokio::task::spawn_blocking(move || db_c.get_settings())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };

    let clean_str = lexical_clean(&target_path).to_string_lossy().into_owned();
    let prev_snap: Option<SnapshotSummary> = {
        let db_c = Arc::clone(&db);
        let root_str = clean_str.clone();
        tokio::task::spawn_blocking(move || db_c.latest_snapshot_for_root(&root_str))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    };

    let mut opts = opts_override.unwrap_or_else(|| ScanOptions {
        skip_snapshots: settings.skip_snapshots,
        one_filesystem: settings.one_filesystem,
        scan_dsm_internals: settings.scan_dsm_internals,
        stale_access_days: settings.stale_access_days,
        exclude_patterns: settings.exclude_patterns.clone(),
        estimated_bytes: 0,
        product,
    });
    opts.product = product;

    if opts.estimated_bytes == 0
        && let Some(ref prev) = prev_snap
    {
        opts.estimated_bytes = prev.total_bytes;
    }

    let retention_days = settings.retention_days;
    let max_snapshots = settings.max_snapshots;
    let alert_cfg = settings.alerts.clone();
    let db_hook = Arc::clone(&db);
    let sc_clone = Arc::clone(&scanner);
    let path_clone = target_path.clone();
    let save_err_hook = Arc::clone(&last_scan_save_error);

    let res = tokio::task::spawn_blocking(move || {
        sc_clone.scan_path_with_hook(&path_clone, opts, |snapshot| {
            match db_hook.save_snapshot(snapshot) {
                Ok(saved_id) => {
                    snapshot.id = saved_id;
                    if (retention_days > 0 || max_snapshots > 0)
                        && let Err(err) = db_hook.prune_retention(retention_days, max_snapshots)
                    {
                        eprintln!("[Scan] Warning: snapshot retention prune failed: {err}");
                    }
                }
                Err(err) => {
                    let msg = format!("Failed to save scan snapshot: {err}");
                    eprintln!("[Scan] ERROR: {msg}");
                    *save_err_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                }
            }
        })
    })
    .await
    .map_err(|e| e.to_string())?;

    // Release active scan guards immediately now that scanner.latest_result and DB are updated.
    drop(active_root_guard);
    drop(launch_guard);

    match res {
        Ok(snapshot) => {
            if let Some(save_err) = last_scan_save_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return Err(save_err);
            }
            if let Some(w) = watcher {
                let watch_root = PathBuf::from(&snapshot.root_path);
                let total_dirs = snapshot.total_dirs;
                tokio::task::spawn_blocking(move || {
                    w.watch_path_if_within_limit(&watch_root, total_dirs);
                });
            }
            if scheduled && !alert_cfg.webhook_url.trim().is_empty() {
                let alert_snapshot = snapshot.clone();
                tokio::spawn(async move {
                    match alerts::evaluate_and_send_with_local_policy(
                        &alert_cfg,
                        &alert_snapshot,
                        prev_snap.as_ref(),
                        allow_local_webhooks,
                    )
                    .await
                    {
                        Ok(true) => {
                            eprintln!(
                                "[Alerts] Threshold alert delivered for {}",
                                alert_snapshot.root_path
                            );
                        }
                        Ok(false) => {}
                        Err(err) => {
                            eprintln!(
                                "[Alerts] Webhook delivery failed for {}: {err}",
                                alert_snapshot.root_path
                            );
                        }
                    }
                });
            }
            Ok(snapshot)
        }
        Err(ScanError::Cancelled) => Err("Scan cancelled".to_string()),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Deserialize)]
pub(super) struct StartScanRequest {
    #[serde(default)]
    path: String,
    skip_snapshots: Option<bool>,
    one_filesystem: Option<bool>,
    scan_dsm_internals: Option<bool>,
    stale_access_days: Option<u32>,
}

pub(super) fn validate_scan_root_containment(
    path: &Path,
    base_scan_roots: &[PathBuf],
    allow_missing_inside_base: bool,
) -> Result<(), (StatusCode, String)> {
    if base_scan_roots.is_empty() {
        return Ok(());
    }
    if !path.is_absolute() {
        return Err((StatusCode::BAD_REQUEST, "Path must be absolute".to_string()));
    }
    let canon_bases: Vec<PathBuf> = base_scan_roots
        .iter()
        .filter_map(|p| std::fs::canonicalize(to_extended_win_path(p)).ok())
        .map(|p| strip_extended_win_path(&p))
        .collect();
    if canon_bases.is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside allowed scan roots".to_string(),
        ));
    }

    match std::fs::canonicalize(to_extended_win_path(path)) {
        Ok(canon) => {
            let canon = strip_extended_win_path(&canon);
            if canon_bases.iter().any(|b| canon.starts_with(b)) {
                Ok(())
            } else {
                Err((
                    StatusCode::FORBIDDEN,
                    "Path is outside allowed scan roots".to_string(),
                ))
            }
        }
        Err(err) if allow_missing_inside_base && err.kind() == std::io::ErrorKind::NotFound => {
            let lex = strip_extended_win_path(&lexical_clean(path));
            let lex_bases: Vec<PathBuf> = base_scan_roots
                .iter()
                .filter(|p| p.is_absolute())
                .map(|p| strip_extended_win_path(&lexical_clean(p)))
                .collect();
            let lex_inside = canon_bases
                .iter()
                .chain(lex_bases.iter())
                .any(|b| lex.starts_with(b));
            if !lex_inside {
                return Err((
                    StatusCode::FORBIDDEN,
                    "Path is outside allowed scan roots".to_string(),
                ));
            }
            // Also check for any symlink ancestor escaping base_scan_roots.
            // Combine Windows drive `Prefix` + `RootDir` before calling `symlink_metadata`.
            let mut prefix = PathBuf::new();
            for comp in path.components() {
                match comp {
                    Component::Prefix(p) => {
                        prefix.push(p.as_os_str());
                        continue;
                    }
                    Component::RootDir => {
                        prefix.push(comp.as_os_str());
                        continue;
                    }
                    Component::CurDir => continue,
                    Component::ParentDir => {
                        prefix.pop();
                        continue;
                    }
                    Component::Normal(seg) => {
                        prefix.push(seg);
                    }
                }
                match std::fs::symlink_metadata(to_extended_win_path(&prefix)) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        let Ok(canon_prefix) = std::fs::canonicalize(to_extended_win_path(&prefix))
                        else {
                            return Err((
                                StatusCode::FORBIDDEN,
                                "Path is outside allowed scan roots".to_string(),
                            ));
                        };
                        let canon_prefix = strip_extended_win_path(&canon_prefix);
                        if !canon_bases.iter().any(|b| canon_prefix.starts_with(b)) {
                            return Err((
                                StatusCode::FORBIDDEN,
                                "Path is outside allowed scan roots".to_string(),
                            ));
                        }
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(_) => {
                        return Err((
                            StatusCode::FORBIDDEN,
                            "Path is outside allowed scan roots".to_string(),
                        ));
                    }
                }
            }
            Ok(())
        }
        Err(_) => Err((
            StatusCode::FORBIDDEN,
            "Path is outside allowed scan roots".to_string(),
        )),
    }
}

pub(super) async fn handle_scan(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if body.len() > MAX_BODY_LIMIT {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let Ok(req) = serde_json::from_slice::<StartScanRequest>(&body) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Invalid request: 'path' is required",
        );
    };
    let trimmed = req.path.trim();
    if trimmed.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Invalid request: 'path' is required",
        );
    }

    let raw_path = Path::new(trimmed);
    if !raw_path.is_absolute() {
        return api_error(StatusCode::BAD_REQUEST, "Path must be absolute");
    }
    if let Err((status, msg)) =
        validate_scan_root_containment(raw_path, &state.base_scan_roots, true)
    {
        return api_error(status, msg);
    }
    let clean_path = lexical_clean(raw_path);
    match std::fs::metadata(&clean_path) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                format!("Target path is not a directory: {}", clean_path.display()),
            );
        }
        Err(_) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                format!(
                    "Target path does not exist or is inaccessible: {}",
                    clean_path.display()
                ),
            );
        }
    }

    if state.scanner.is_active() {
        return api_error(StatusCode::CONFLICT, "A scan is already in progress");
    }
    let Some(launch_guard) = ScanLaunchGuard::try_acquire(&state.scan_launch_active) else {
        return api_error(StatusCode::CONFLICT, "A scan is already in progress");
    };

    let opts_override = if req.skip_snapshots.is_some()
        || req.one_filesystem.is_some()
        || req.scan_dsm_internals.is_some()
        || req.stale_access_days.is_some()
    {
        let db = Arc::clone(&state.db);
        let settings = tokio::task::spawn_blocking(move || db.get_settings())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        Some(ScanOptions {
            skip_snapshots: req.skip_snapshots.unwrap_or(settings.skip_snapshots),
            one_filesystem: req.one_filesystem.unwrap_or(settings.one_filesystem),
            scan_dsm_internals: req
                .scan_dsm_internals
                .unwrap_or(settings.scan_dsm_internals),
            stale_access_days: req.stale_access_days.unwrap_or(settings.stale_access_days),
            exclude_patterns: settings.exclude_patterns,
            estimated_bytes: 0,
            product: state.product,
        })
    } else {
        None
    };

    let clean_display = clean_path.to_string_lossy().into_owned();
    let db = Arc::clone(&state.db);
    let scanner = Arc::clone(&state.scanner);
    let watcher = state.watcher.clone();
    let active_scan_root = Arc::clone(&state.active_scan_root);
    let last_scan_save_error = Arc::clone(&state.last_scan_save_error);
    let allowed_media_roots = Arc::clone(&state.allowed_media_roots);
    let allow_local_webhooks = state.allow_local_webhooks;
    let product = state.product;
    tokio::spawn(async move {
        let _ = execute_scan_task(
            db,
            scanner,
            watcher,
            active_scan_root,
            last_scan_save_error,
            allowed_media_roots,
            launch_guard,
            clean_path,
            opts_override,
            false,
            allow_local_webhooks,
            product,
        )
        .await;
    });

    axum::Json(json!({
        "success": true,
        "message": format!("Scan initiated for {clean_display}"),
        "status": state.scanner.status(),
    }))
    .into_response()
}

pub(super) async fn handle_scan_cancel(State(state): State<Arc<AppState>>) -> Response {
    state.scanner.cancel();
    axum::Json(json!({
        "success": true,
        "message": "Scan cancellation requested",
    }))
    .into_response()
}

pub(super) async fn handle_scan_status(State(state): State<Arc<AppState>>) -> Response {
    let mut status = state.scanner.status();
    if state.scan_launch_active.load(Ordering::Acquire) {
        status.active = true;
    } else if !status.active
        && status.error.is_empty()
        && let Some(save_err) = state
            .last_scan_save_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    {
        status.error = save_err;
    }
    axum::Json(status).into_response()
}

pub(super) async fn handle_scan_events(
    State(state): State<Arc<AppState>>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let mut initial_status = state.scanner.status();
    if !initial_status.active
        && initial_status.error.is_empty()
        && let Some(save_err) = state
            .last_scan_save_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    {
        initial_status.error = save_err;
    }
    let rx = state.scanner.subscribe();
    let shutdown_rx = state.shutdown_rx.clone();
    let save_err_slot = Arc::clone(&state.last_scan_save_error);

    let events = stream::unfold(
        (Some(initial_status), rx, shutdown_rx, save_err_slot),
        |(mut initial, mut rx, mut shutdown, save_err_slot)| async move {
            if *shutdown.borrow() {
                return None;
            }
            if let Some(first) = initial.take() {
                return Some((
                    Ok(sse_json_event(&first)),
                    (None, rx, shutdown, save_err_slot),
                ));
            }
            loop {
                tokio::select! {
                    biased;
                    res = shutdown.changed() => {
                        if res.is_err() || *shutdown.borrow() {
                            return None;
                        }
                    }
                    item = rx.recv() => {
                        match item {
                            Ok(mut progress) => {
                                if !progress.active
                                    && progress.error.is_empty()
                                    && let Some(save_err) = save_err_slot
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .clone()
                                {
                                    progress.error = save_err;
                                }
                                return Some((
                                    Ok(sse_json_event(&progress)),
                                    (None, rx, shutdown, save_err_slot),
                                ));
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                }
            }
        },
    );

    Sse::new(events).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(25))
            .text("keepalive"),
    )
}

pub(super) fn sse_json_event<T: serde::Serialize>(val: &T) -> Event {
    let json = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string());
    Event::default().data(json)
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct TreeQuery {
    pub max_children: Option<usize>,
    pub max_depth: Option<usize>,
}

pub(super) fn resolve_max_children(q: &TreeQuery) -> usize {
    match q.max_children {
        Some(0) | None => MAX_CHILDREN_PER_DIR,
        Some(n) => n,
    }
}

pub(super) fn snapshot_etag(id: &str, max_children: usize, max_depth: Option<usize>) -> String {
    match max_depth {
        Some(depth) => format!("W/\"{id}-{max_children}-{depth}\""),
        None => format!("W/\"{id}-{max_children}-auto\""),
    }
}

pub(super) fn matches_etag(
    headers: &HeaderMap,
    id: &str,
    max_children: usize,
    max_depth: Option<usize>,
) -> bool {
    if id.is_empty() {
        return false;
    }
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let needle = match max_depth {
        Some(depth) => format!("\"{id}-{max_children}-{depth}\""),
        None => format!("\"{id}-{max_children}-auto\""),
    };
    raw.trim() == "*" || raw.contains(&needle)
}

pub(super) fn not_modified_response(
    id: &str,
    max_children: usize,
    max_depth: Option<usize>,
) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    if let Ok(val) = HeaderValue::from_str(&snapshot_etag(id, max_children, max_depth)) {
        resp.headers_mut().insert(header::ETAG, val);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

const STREAM_CHUNK_SIZE: usize = 64 * 1024;
const STREAM_CHANNEL_CAPACITY: usize = 8;

pub(super) struct BlockingChannelWriter {
    tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
}

impl BlockingChannelWriter {
    fn new(tx: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(STREAM_CHUNK_SIZE),
        }
    }

    fn send_chunk(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.buf, Vec::with_capacity(STREAM_CHUNK_SIZE));
        self.tx
            .blocking_send(Ok(Bytes::from(chunk)))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client disconnected"))
    }
}

impl std::io::Write for BlockingChannelWriter {
    fn write(&mut self, mut src: &[u8]) -> std::io::Result<usize> {
        let total = src.len();
        while !src.is_empty() {
            let space = STREAM_CHUNK_SIZE.saturating_sub(self.buf.len());
            if space == 0 {
                self.send_chunk()?;
                continue;
            }
            let take = src.len().min(space);
            self.buf.extend_from_slice(&src[..take]);
            src = &src[take..];
            if self.buf.len() >= STREAM_CHUNK_SIZE {
                self.send_chunk()?;
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.send_chunk()
    }
}

pub(super) fn stream_blocking_writer<F>(
    content_type: &'static str,
    extra_headers: Vec<(header::HeaderName, HeaderValue)>,
    writer_fn: F,
) -> Response
where
    F: FnOnce(&mut BlockingChannelWriter) -> std::io::Result<()> + Send + 'static,
{
    let (tx, rx) =
        tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(STREAM_CHANNEL_CAPACITY);
    tokio::task::spawn_blocking(move || {
        let mut writer = BlockingChannelWriter::new(tx.clone());
        let res = writer_fn(&mut writer).and_then(|()| writer.flush());
        if let Err(err) = res
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            let _ = tx.blocking_send(Err(err));
        }
    });

    let body_stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    for (name, value) in extra_headers {
        resp.headers_mut().insert(name, value);
    }
    resp
}

pub(super) async fn stream_optional_blocking_writer<F>(
    content_type: &'static str,
    not_found_msg: &'static str,
    writer_fn: F,
) -> Response
where
    F: FnOnce(&mut BlockingChannelWriter) -> std::io::Result<bool> + Send + 'static,
{
    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(STREAM_CHANNEL_CAPACITY);
    tokio::task::spawn_blocking(move || {
        let mut writer = BlockingChannelWriter::new(tx.clone());
        let res = match writer_fn(&mut writer) {
            Ok(true) => writer.flush(),
            Ok(false) => Ok(()),
            Err(err) => Err(err),
        };
        if let Err(err) = res
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            let _ = tx.blocking_send(Err(err));
        }
    });

    match rx.recv().await {
        Some(Ok(first_chunk)) => {
            let tail = stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            });
            let body_stream = stream::once(async move { Ok(first_chunk) }).chain(tail);
            let mut resp = Response::new(Body::from_stream(body_stream));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            resp
        }
        Some(Err(err)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        None => api_error(StatusCode::NOT_FOUND, not_found_msg),
    }
}

pub(super) fn write_snapshot_response(
    snap: ScanSnapshot,
    max_children: usize,
    requested_depth: Option<usize>,
) -> Response {
    let mut extra_headers = Vec::new();
    if !snap.id.is_empty()
        && let Ok(val) =
            HeaderValue::from_str(&snapshot_etag(&snap.id, max_children, requested_depth))
    {
        extra_headers.push((header::ETAG, val));
        extra_headers.push((header::CACHE_CONTROL, HeaderValue::from_static("no-cache")));
    }
    stream_blocking_writer(
        "application/json; charset=utf-8",
        extra_headers,
        move |writer| {
            let effective_depth = requested_depth.or_else(|| {
                if snap.tree.len() > LARGE_TREE_NODE_THRESHOLD {
                    Some(DEFAULT_INITIAL_TREE_DEPTH)
                } else {
                    None
                }
            });
            write_snapshot_json_with_depth(writer, &snap, max_children, true, effective_depth)
        },
    )
}

pub(super) async fn load_latest_snapshot(state: &AppState) -> Option<ScanSnapshot> {
    if let Some(snap) = state.scanner.latest_result() {
        return Some(snap);
    }
    let db = Arc::clone(&state.db);
    let loaded = tokio::task::spawn_blocking(move || {
        let summaries = db.list_snapshots(1).ok()?;
        let first = summaries.into_iter().next()?;
        db.get_snapshot(&first.id).ok()
    })
    .await
    .ok()
    .flatten()?;
    state.scanner.cache_latest_result(loaded.clone());
    Some(loaded)
}

pub(super) async fn load_snapshot_by_id(state: &AppState, id: &str) -> Option<ScanSnapshot> {
    if let Some(snap) = state.scanner.latest_result().filter(|s| s.id == id) {
        return Some(snap);
    }
    let db = Arc::clone(&state.db);
    let id_clone = id.to_string();
    tokio::task::spawn_blocking(move || db.get_snapshot(&id_clone))
        .await
        .ok()
        .and_then(Result::ok)
}

pub(super) async fn handle_scan_latest(
    State(state): State<Arc<AppState>>,
    Query(q): Query<TreeQuery>,
    headers: HeaderMap,
) -> Response {
    let max_children = resolve_max_children(&q);

    if let Some(snap) = state.scanner.latest_result() {
        if matches_etag(&headers, &snap.id, max_children, q.max_depth) {
            return not_modified_response(&snap.id, max_children, q.max_depth);
        }
        return write_snapshot_response(snap, max_children, q.max_depth);
    }

    let db = Arc::clone(&state.db);
    let latest_id = tokio::task::spawn_blocking(move || {
        db.list_snapshots(1)
            .ok()
            .and_then(|mut s| s.drain(..).next().map(|x| x.id))
    })
    .await
    .ok()
    .flatten();

    let Some(id) = latest_id else {
        return api_error(StatusCode::NOT_FOUND, "No scan result available yet");
    };

    if matches_etag(&headers, &id, max_children, q.max_depth) {
        return not_modified_response(&id, max_children, q.max_depth);
    }

    let db = Arc::clone(&state.db);
    let loaded = tokio::task::spawn_blocking(move || db.get_snapshot(&id))
        .await
        .ok()
        .and_then(Result::ok);

    let Some(snap) = loaded else {
        return api_error(StatusCode::NOT_FOUND, "No scan result available yet");
    };
    state.scanner.cache_latest_result(snap.clone());
    write_snapshot_response(snap, max_children, q.max_depth)
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct HistoryListQuery {
    limit: Option<usize>,
}

pub(super) async fn handle_history_list(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HistoryListQuery>,
) -> Response {
    let limit = q.limit.filter(|&l| l > 0 && l <= 500).unwrap_or(100);
    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || db.list_snapshots(limit)).await {
        Ok(Ok(snapshots)) => axum::Json(json!({
            "success": true,
            "snapshots": snapshots,
        }))
        .into_response(),
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_history_item_get(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TreeQuery>,
    headers: HeaderMap,
) -> Response {
    if id.is_empty() || id == "compare" || id == "prune" {
        return api_error(StatusCode::BAD_REQUEST, "Invalid snapshot ID");
    }
    let max_children = resolve_max_children(&q);
    if matches_etag(&headers, &id, max_children, q.max_depth) {
        return not_modified_response(&id, max_children, q.max_depth);
    }

    if let Some(snap) = state.scanner.latest_result().filter(|s| s.id == id) {
        return write_snapshot_response(snap, max_children, q.max_depth);
    }

    let db = Arc::clone(&state.db);
    let id_clone = id.clone();
    match tokio::task::spawn_blocking(move || db.get_snapshot(&id_clone)).await {
        Ok(Ok(snap)) => write_snapshot_response(snap, max_children, q.max_depth),
        Ok(Err(DbError::NotFound(msg))) => api_error(StatusCode::NOT_FOUND, msg),
        Ok(Err(e)) => api_error(StatusCode::NOT_FOUND, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_history_item_delete(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if id.is_empty() || id == "compare" || id == "prune" {
        return api_error(StatusCode::BAD_REQUEST, "Invalid snapshot ID");
    }
    let db = Arc::clone(&state.db);
    let id_clone = id.clone();
    match tokio::task::spawn_blocking(move || db.delete_snapshot(&id_clone)).await {
        Ok(Ok(())) => {
            state.scanner.forget_latest_if_id(&id);
            media::invalidate_allowed_media_roots(&state);
            axum::Json(json!({
                "success": true,
                "message": "Snapshot deleted",
            }))
            .into_response()
        }
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
pub(super) struct CompareRequest {
    #[serde(default)]
    base_id: String,
    #[serde(default)]
    target_id: String,
}

pub(super) async fn handle_history_compare(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let Ok(req) = serde_json::from_slice::<CompareRequest>(&body) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Both 'base_id' and 'target_id' are required",
        );
    };
    if req.base_id.is_empty() || req.target_id.is_empty() {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Both 'base_id' and 'target_id' are required",
        );
    }

    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || db.compare_snapshots(&req.base_id, &req.target_id))
        .await
    {
        Ok(Ok(diff)) => axum::Json(diff).into_response(),
        Ok(Err(DbError::NotFound(msg))) => api_error(StatusCode::NOT_FOUND, msg),
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct PruneRequest {
    retention_days: Option<i32>,
    max_snapshots: Option<i32>,
}

pub(super) async fn handle_history_prune(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let req: PruneRequest = serde_json::from_slice(&body).unwrap_or_default();
    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || {
        let settings = db.get_settings()?;
        let days = req.retention_days.unwrap_or(settings.retention_days);
        let count = req.max_snapshots.unwrap_or(settings.max_snapshots);
        db.prune_retention(days, count)
    })
    .await
    {
        Ok(Ok(deleted)) => {
            if deleted > 0 {
                media::invalidate_allowed_media_roots(&state);
            }
            axum::Json(json!({
                "success": true,
                "deleted": deleted,
            }))
            .into_response()
        }
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
