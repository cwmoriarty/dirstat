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
use dirstat_scan::models::{ScanOptions, ScanPhase, ScanProgress, ScanSnapshot, SnapshotSummary};
use dirstat_scan::platform::{
    PlatformOps, RealPlatform, normalize_macos_firmlink_path, strip_extended_win_path,
    to_extended_win_path,
};
use dirstat_scan::product::ProductKind;
use dirstat_scan::scanner::{ScanError, ScanEstimate, Scanner};
use dirstat_scan::tree_json::{
    DEFAULT_INITIAL_TREE_DEPTH, LARGE_TREE_NODE_THRESHOLD, MAX_CHILDREN_PER_DIR,
    write_snapshot_json_with_depth,
};
use dirstat_scan::volumes::{get_volume_capacity, is_mount_root, lexical_clean};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use tokio_stream::StreamExt as _;

use crate::alerts;
use crate::media;
use crate::watcher::FsWatcher;

use super::middleware::api_error;
use super::{AppState, MAX_BODY_LIMIT};

fn normalized_estimate_path(p: &Path) -> PathBuf {
    normalize_macos_firmlink_path(&strip_extended_win_path(&lexical_clean(p)))
}

fn paths_equal_os(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn paths_match_for_estimate(a: &Path, b: &Path) -> bool {
    let na = normalized_estimate_path(a);
    let nb = normalized_estimate_path(b);
    if paths_equal_os(&na, &nb) {
        return true;
    }
    let ca = std::fs::canonicalize(to_extended_win_path(&na))
        .ok()
        .map(|p| normalize_macos_firmlink_path(&strip_extended_win_path(&p)));
    let cb = std::fs::canonicalize(to_extended_win_path(&nb))
        .ok()
        .map(|p| normalize_macos_firmlink_path(&strip_extended_win_path(&p)));
    if let (Some(ca), Some(cb)) = (ca.as_ref(), cb.as_ref())
        && paths_equal_os(ca, cb)
    {
        return true;
    }
    if let Some(ca) = ca.as_ref()
        && paths_equal_os(ca, &nb)
    {
        return true;
    }
    if let Some(cb) = cb.as_ref()
        && paths_equal_os(&na, cb)
    {
        return true;
    }
    false
}

fn lookup_snapshot_for_path(db: &Database, path: &Path) -> Option<SnapshotSummary> {
    let clean = strip_extended_win_path(&lexical_clean(path));
    let clean_str = clean.to_string_lossy().into_owned();
    if let Ok(Some(snap)) = db.latest_snapshot_for_root(&clean_str) {
        return Some(snap);
    }
    let norm = normalize_macos_firmlink_path(&clean);
    if norm != clean {
        let norm_str = norm.to_string_lossy().into_owned();
        if let Ok(Some(snap)) = db.latest_snapshot_for_root(&norm_str) {
            return Some(snap);
        }
    }
    if let Ok(canon) = std::fs::canonicalize(to_extended_win_path(&clean)) {
        let canon = strip_extended_win_path(&canon);
        if canon != clean && canon != norm {
            let canon_str = canon.to_string_lossy().into_owned();
            if let Ok(Some(snap)) = db.latest_snapshot_for_root(&canon_str) {
                return Some(snap);
            }
            let canon_norm = normalize_macos_firmlink_path(&canon);
            if canon_norm != canon && canon_norm != clean && canon_norm != norm {
                let canon_norm_str = canon_norm.to_string_lossy().into_owned();
                if let Ok(Some(snap)) = db.latest_snapshot_for_root(&canon_norm_str) {
                    return Some(snap);
                }
            }
        }
    }
    None
}

/// Computes a 4-tier priority `ScanEstimate` for `target_path`:
/// 1. Exact previous snapshot for `target_path` (`"previous_scan"`).
/// 2. Volume used capacity when `target_path` is a mount root (`"volume_used"`).
/// 3. Matching entry in an ancestor snapshot's `top_children` up to 3 levels (`"parent_snapshot"`).
/// 4. Subfolder fallback with `estimated_bytes = 0` and `volume_used_bytes` for volume-share context.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn compute_scan_estimate(db: &Database, target_path: &Path) -> ScanEstimate {
    compute_scan_estimate_with_platform(db, target_path, None, &RealPlatform)
}

pub(super) fn compute_scan_estimate_with_platform(
    db: &Database,
    target_path: &Path,
    prev_snap_hint: Option<&SnapshotSummary>,
    platform: &dyn PlatformOps,
) -> ScanEstimate {
    let clean_target = strip_extended_win_path(&lexical_clean(target_path));
    let vol_cap = get_volume_capacity(&clean_target, platform);
    let volume_used_bytes = vol_cap.used_bytes;

    // Tier 1: Exact previous snapshot for this root.
    let prev_owned;
    let prev_ref = match prev_snap_hint {
        Some(prev) => Some(prev),
        None => {
            prev_owned = lookup_snapshot_for_path(db, &clean_target);
            prev_owned.as_ref()
        }
    };
    if let Some(prev) = prev_ref
        && (prev.total_bytes > 0 || prev.total_allocated > 0)
    {
        return ScanEstimate {
            estimated_bytes: prev.total_bytes,
            estimated_allocated: prev.total_allocated,
            estimate_source: Some("previous_scan"),
            volume_used_bytes,
        };
    }

    // Tier 2: Mount root check (/, /System/Volumes/Data, /volumeN, /Volumes/*, C:\, D:\).
    let canon_target = std::fs::canonicalize(to_extended_win_path(&clean_target))
        .ok()
        .map(|p| strip_extended_win_path(&p));
    let target_is_mount = is_mount_root(&clean_target, platform)
        || canon_target
            .as_ref()
            .is_some_and(|c| is_mount_root(c, platform));
    if target_is_mount && vol_cap.used_bytes > 0 {
        let non_purgeable = vol_cap.used_bytes.saturating_sub(vol_cap.purgeable_bytes);
        let estimated_allocated = if non_purgeable > 0 {
            non_purgeable
        } else {
            vol_cap.used_bytes
        };
        return ScanEstimate {
            estimated_bytes: vol_cap.used_bytes,
            estimated_allocated,
            estimate_source: Some("volume_used"),
            volume_used_bytes: vol_cap.used_bytes,
        };
    }

    // Tier 3: Ancestor snapshot top_children (up to 3 levels up).
    let mut ancestor = clean_target.parent();
    for _ in 0..3 {
        let Some(anc) = ancestor else {
            break;
        };
        #[allow(unused_mut)]
        let mut candidates = vec![anc.to_path_buf()];
        #[cfg(target_os = "macos")]
        {
            if anc == Path::new("/") {
                candidates.push(PathBuf::from("/System/Volumes/Data"));
            } else if let Ok(rel) = anc.strip_prefix("/")
                && !rel.as_os_str().is_empty()
                && !anc.starts_with("/System/Volumes/Data")
            {
                candidates.push(Path::new("/System/Volumes/Data").join(rel));
            }
        }
        for cand_anc in candidates {
            if let Some(summary) = lookup_snapshot_for_path(db, &cand_anc) {
                for child in &summary.top_children {
                    if child.size == 0 && child.allocated == 0 {
                        continue;
                    }
                    let child_path = Path::new(&summary.root_path).join(&child.name);
                    if paths_match_for_estimate(&child_path, &clean_target) {
                        return ScanEstimate {
                            estimated_bytes: child.size,
                            estimated_allocated: child.allocated,
                            estimate_source: Some("parent_snapshot"),
                            volume_used_bytes,
                        };
                    }
                }
            }
        }
        ancestor = anc.parent();
    }

    // Tier 4: Subfolder context fallback — indeterminate progress with live volume share context.
    ScanEstimate {
        estimated_bytes: 0,
        estimated_allocated: 0,
        estimate_source: None,
        volume_used_bytes,
    }
}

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

    let (prev_snap, estimate): (Option<SnapshotSummary>, ScanEstimate) = {
        let db_c = Arc::clone(&db);
        let path_c = target_path.clone();
        tokio::task::spawn_blocking(move || {
            let prev = lookup_snapshot_for_path(&db_c, &path_c);
            let est =
                compute_scan_estimate_with_platform(&db_c, &path_c, prev.as_ref(), &RealPlatform);
            (prev, est)
        })
        .await
        .unwrap_or_else(|_| (None, ScanEstimate::default()))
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

    if opts.estimated_bytes == 0 && estimate.estimated_bytes > 0 {
        opts.estimated_bytes = estimate.estimated_bytes;
    }

    let retention_days = settings.retention_days;
    let max_snapshots = settings.max_snapshots;
    let alert_cfg = settings.alerts.clone();
    let db_hook = Arc::clone(&db);
    let sc_clone = Arc::clone(&scanner);
    let path_clone = target_path.clone();
    let save_err_hook = Arc::clone(&last_scan_save_error);

    let res = tokio::task::spawn_blocking(move || {
        sc_clone.scan_path_with_estimate_and_hook(&path_clone, opts, estimate, |snapshot| {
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
                        product,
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

    let initial_status = effective_scan_status(&state, Some(&clean_display));
    axum::Json(json!({
        "success": true,
        "message": format!("Scan initiated for {clean_display}"),
        "status": initial_status,
    }))
    .into_response()
}

fn effective_scan_status(state: &AppState, pending_root: Option<&str>) -> ScanProgress {
    let mut status = state.scanner.status();
    if state.scan_launch_active.load(Ordering::Acquire) {
        if !status.active {
            status.active = true;
            status.phase = ScanPhase::Scanning;
            status.error.clear();
            status.scanned_files = 0;
            status.scanned_dirs = 0;
            status.scanned_bytes = 0;
            status.scanned_allocated = 0;
            status.elapsed_seconds = 0.0;
            status.scan_rate = 0;
            status.live_entries.clear();
            if let Some(root) = pending_root {
                status.root_path = root.to_string();
                status.current_path = root.to_string();
            } else if let Some(ref active_root) = *state
                .active_scan_root
                .lock()
                .unwrap_or_else(|e| e.into_inner())
            {
                let s = active_root.to_string_lossy().into_owned();
                status.root_path = s.clone();
                status.current_path = s;
            }
        } else if status.phase == ScanPhase::Idle {
            status.phase = ScanPhase::Scanning;
        }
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
    status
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
    axum::Json(effective_scan_status(&state, None)).into_response()
}

pub(super) async fn handle_scan_events(
    State(state): State<Arc<AppState>>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = state.scanner.subscribe();
    let initial_status = effective_scan_status(&state, None);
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
