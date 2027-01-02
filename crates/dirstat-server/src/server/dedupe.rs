use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use dirstat_dedupe::dedupe::find_exact_duplicates;
use dirstat_dedupe::image_dedupe::find_image_duplicates;
#[cfg(feature = "video-dedupe")]
use dirstat_dedupe::video_dedupe::find_video_duplicates;
use dirstat_scan::db::Database;
use dirstat_scan::models::{
    DedupeMode, DedupeProgress, DuplicateReport, ExactDedupeParams, HashAlgo, ImageDedupeParams,
    ScanSnapshot, VideoDedupeParams, now_rfc3339,
};
use dirstat_scan::platform::{PlatformOps, PoolInfo, RealPlatform};
use dirstat_scan::product::ProductKind;
use dirstat_scan::remediate::{KeepPolicy, apply_keep_policy};
use dirstat_scan::volumes::discover_volumes;
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;

use crate::alerts;
use crate::media;
use crate::scheduler::ScheduledRunOutcome;

use super::middleware::api_error;
use super::scan::{load_latest_snapshot, load_snapshot_by_id, sse_json_event};
use super::{AppState, MAX_BODY_LIMIT};

pub(super) fn collect_pools(root_path: &str) -> Vec<PoolInfo> {
    let mut pools = Vec::new();
    let mut seen_ids = HashSet::new();

    let mut push_path = |p: &Path| {
        #[cfg(unix)]
        let dev = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(p).map(|m| m.dev()).unwrap_or(0)
        };
        #[cfg(not(unix))]
        let dev = 0u64;

        let pool = RealPlatform.pool_for_dev(dev, p);
        if seen_ids.insert(pool.id) {
            pools.push(pool);
        }
    };

    push_path(Path::new(root_path));
    for vol in discover_volumes(&RealPlatform) {
        push_path(Path::new(&vol.mount_path));
    }
    pools
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct DuplicatesRequest {
    #[serde(alias = "scan_id")]
    snapshot_id: Option<String>,
    #[serde(alias = "path")]
    scope_path: Option<String>,
    #[serde(alias = "min_size_bytes")]
    min_size: Option<u64>,
    hash_algo: Option<HashAlgo>,
    ignore_eadir: Option<bool>,
    include_recycle: Option<bool>,
    detect_shared_extents: Option<bool>,
    xattr_cache: Option<bool>,
    keep_policy: Option<KeepPolicy>,
    mode: DedupeMode,
    image_params: Option<ImageDedupeParams>,
    video_params: Option<VideoDedupeParams>,
}

pub(super) async fn handle_duplicates(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if body.len() > MAX_BODY_LIMIT {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let req: DuplicatesRequest = if body.is_empty() {
        DuplicatesRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return api_error(StatusCode::BAD_REQUEST, format!("Invalid request: {e}")),
        }
    };

    let snapshot = if let Some(ref id) = req.snapshot_id
        && !id.is_empty()
    {
        load_snapshot_by_id(&state, id).await
    } else {
        load_latest_snapshot(&state).await
    };

    let Some(snap) = snapshot else {
        return api_error(
            StatusCode::NOT_FOUND,
            "No scan snapshot available for duplicate analysis",
        );
    };

    if state
        .dedupe_active
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return api_error(
            StatusCode::CONFLICT,
            "A duplicate scan is already in progress",
        );
    }

    let _active_guard = DedupeActiveGuard(Arc::clone(&state.dedupe_active));
    state.dedupe_cancel.store(false, Ordering::Release);

    let policy = req.keep_policy.clone().unwrap_or_default();
    let tier_params = build_manual_dedupe_params(req);

    let res = run_dedupe_task(
        Arc::clone(&state.db),
        Arc::clone(&state.dedupe_cancel),
        Arc::clone(&state.dedupe_progress),
        state.dedupe_tx.clone(),
        Arc::clone(&state.latest_dedupe),
        Arc::clone(&state.latest_dedupe_by_mode),
        Arc::clone(&state.allowed_media_roots),
        snap,
        tier_params,
        policy,
    )
    .await;

    match res {
        Ok(report) => axum::Json(report).into_response(),
        Err((status, err)) => api_error(status, err),
    }
}

pub(super) struct DedupeActiveGuard(Arc<AtomicBool>);
impl Drop for DedupeActiveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) enum DedupeTierParams {
    Exact(ExactDedupeParams),
    Image(ImageDedupeParams),
    Video(VideoDedupeParams),
}

pub(super) fn build_manual_dedupe_params(req: DuplicatesRequest) -> DedupeTierParams {
    match req.mode {
        DedupeMode::Exact => {
            let defaults = ExactDedupeParams::default();
            DedupeTierParams::Exact(ExactDedupeParams {
                scope_path: req.scope_path,
                min_size: req.min_size.unwrap_or(defaults.min_size),
                hash_algo: req.hash_algo.unwrap_or(defaults.hash_algo),
                ignore_eadir: req.ignore_eadir.unwrap_or(defaults.ignore_eadir),
                include_recycle: req.include_recycle.unwrap_or(defaults.include_recycle),
                detect_shared_extents: req
                    .detect_shared_extents
                    .unwrap_or(defaults.detect_shared_extents),
                xattr_cache: req.xattr_cache.unwrap_or(defaults.xattr_cache),
            })
        }
        DedupeMode::Image => {
            let had_sub = req.image_params.is_some();
            let mut params = req.image_params.unwrap_or_default();
            if params.scope_path.is_none() {
                params.scope_path = req.scope_path;
            }
            if !had_sub {
                if let Some(ms) = req.min_size {
                    params.min_size = ms;
                }
                if let Some(ig) = req.ignore_eadir {
                    params.ignore_eadir = ig;
                }
                if let Some(ir) = req.include_recycle {
                    params.include_recycle = ir;
                }
            } else if params.min_size == 0
                && let Some(ms) = req.min_size
            {
                params.min_size = ms;
            }
            DedupeTierParams::Image(params)
        }
        DedupeMode::Video => {
            let had_sub = req.video_params.is_some();
            let mut params = req.video_params.unwrap_or_default();
            if params.scope_path.is_none() {
                params.scope_path = req.scope_path;
            }
            if !had_sub {
                if let Some(ms) = req.min_size {
                    params.min_size = ms;
                }
                if let Some(ig) = req.ignore_eadir {
                    params.ignore_eadir = ig;
                }
                if let Some(ir) = req.include_recycle {
                    params.include_recycle = ir;
                }
            } else if params.min_size == 0
                && let Some(ms) = req.min_size
            {
                params.min_size = ms;
            }
            DedupeTierParams::Video(params)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_dedupe_task(
    db: Arc<Database>,
    cancel: Arc<AtomicBool>,
    dedupe_progress: Arc<Mutex<DedupeProgress>>,
    dedupe_tx: broadcast::Sender<DedupeProgress>,
    latest_dedupe: Arc<Mutex<Option<DuplicateReport>>>,
    latest_dedupe_by_mode: Arc<Mutex<HashMap<DedupeMode, DuplicateReport>>>,
    allowed_media_roots: Arc<RwLock<media::AllowedMediaRootsCache>>,
    snap: ScanSnapshot,
    tier_params: DedupeTierParams,
    policy: KeepPolicy,
) -> Result<DuplicateReport, (StatusCode, String)> {
    let progress_for_task = Arc::clone(&dedupe_progress);
    let tx_for_task = dedupe_tx.clone();
    let res = tokio::task::spawn_blocking(move || {
        let on_progress = |prog: DedupeProgress| {
            *progress_for_task.lock().unwrap_or_else(|e| e.into_inner()) = prog.clone();
            let _ = tx_for_task.send(prog);
        };
        let mut report = match tier_params {
            DedupeTierParams::Exact(params) => find_exact_duplicates(
                &cancel,
                &snap,
                &params,
                Some(&db),
                &RealPlatform,
                on_progress,
            ),
            DedupeTierParams::Image(params) => find_image_duplicates(
                &cancel,
                &snap,
                &params,
                Some(&db),
                &RealPlatform,
                on_progress,
            ),
            #[cfg(feature = "video-dedupe")]
            DedupeTierParams::Video(params) => find_video_duplicates(
                &cancel,
                &snap,
                &params,
                Some(&db),
                &RealPlatform,
                on_progress,
            ),
            #[cfg(not(feature = "video-dedupe"))]
            DedupeTierParams::Video(_params) => Err(
                "Video deduplication is not enabled in this build (SynDirStat only)".to_string(),
            ),
        }?;
        apply_keep_policy(&mut report, &policy);
        Ok::<DuplicateReport, String>(report)
    })
    .await;

    let report = match res {
        Ok(Ok(r)) => r,
        Ok(Err(err)) => {
            let err_prog = DedupeProgress {
                stage: "error".to_string(),
                active: false,
                error: err.clone(),
                ..Default::default()
            };
            *dedupe_progress.lock().unwrap_or_else(|e| e.into_inner()) = err_prog.clone();
            let _ = dedupe_tx.send(err_prog);
            return Err((StatusCode::INTERNAL_SERVER_ERROR, err));
        }
        Err(err) => return Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string())),
    };

    latest_dedupe_by_mode
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(report.mode, report.clone());
    *latest_dedupe.lock().unwrap_or_else(|e| e.into_inner()) = Some(report.clone());
    media::invalidate_allowed_media_roots_cache(&allowed_media_roots);
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_scheduled_dedupe(
    db: Arc<Database>,
    allowed_media_roots: Arc<RwLock<media::AllowedMediaRootsCache>>,
    dedupe_active: Arc<AtomicBool>,
    dedupe_cancel: Arc<AtomicBool>,
    dedupe_progress: Arc<Mutex<DedupeProgress>>,
    dedupe_tx: broadcast::Sender<DedupeProgress>,
    latest_dedupe: Arc<Mutex<Option<DuplicateReport>>>,
    latest_dedupe_by_mode: Arc<Mutex<HashMap<DedupeMode, DuplicateReport>>>,
    snapshot: ScanSnapshot,
    mode: DedupeMode,
    dedupe_alert_gb: f64,
    allow_local_webhooks: bool,
    product: ProductKind,
) -> ScheduledRunOutcome {
    if dedupe_active
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return ScheduledRunOutcome {
            dedupe_groups: None,
            dedupe_reclaimable_bytes: None,
            dedupe_at: None,
            dedupe_note: "Skipped: manual dedupe active".to_string(),
        };
    }

    let _active_guard = DedupeActiveGuard(dedupe_active);
    dedupe_cancel.store(false, Ordering::Release);

    let tier_params = match mode {
        DedupeMode::Exact => DedupeTierParams::Exact(ExactDedupeParams::default()),
        DedupeMode::Image => DedupeTierParams::Image(ImageDedupeParams {
            min_size: 64 * 1024,
            ..Default::default()
        }),
        DedupeMode::Video => DedupeTierParams::Video(VideoDedupeParams {
            min_size: 1024 * 1024,
            ..Default::default()
        }),
    };

    let root_path = snapshot.root_path.clone();
    let bloat_total_bytes = snapshot
        .bloat_report
        .entries
        .iter()
        .fold(0u64, |acc, entry| acc.saturating_add(entry.allocated_bytes));

    let report = match run_dedupe_task(
        Arc::clone(&db),
        dedupe_cancel,
        dedupe_progress,
        dedupe_tx,
        latest_dedupe,
        latest_dedupe_by_mode,
        allowed_media_roots,
        snapshot,
        tier_params,
        KeepPolicy::default(),
    )
    .await
    {
        Ok(r) => r,
        Err((_, err)) => {
            return ScheduledRunOutcome {
                dedupe_groups: None,
                dedupe_reclaimable_bytes: None,
                dedupe_at: None,
                dedupe_note: err,
            };
        }
    };

    let settings = {
        let db_c = Arc::clone(&db);
        tokio::task::spawn_blocking(move || db_c.get_settings())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };
    let webhook_url = settings.alerts.webhook_url.trim().to_string();
    if !webhook_url.is_empty() && dedupe_alert_gb.is_finite() && dedupe_alert_gb > 0.0 {
        let threshold_bytes_f64 = dedupe_alert_gb * 1_073_741_824.0;
        let threshold_bytes = if threshold_bytes_f64 >= u64::MAX as f64 {
            u64::MAX
        } else {
            threshold_bytes_f64.max(0.0) as u64
        };
        if report.physical_reclaimable_bytes > 0
            && report.physical_reclaimable_bytes >= threshold_bytes
            && let Err(err) = alerts::send_dedupe_digest_with_local_policy(
                &webhook_url,
                &root_path,
                mode,
                report.groups_count,
                report.physical_reclaimable_bytes,
                bloat_total_bytes,
                allow_local_webhooks,
                product,
            )
            .await
        {
            eprintln!("[Alerts] Scheduled dedupe digest delivery failed for {root_path}: {err}");
        }
    }

    ScheduledRunOutcome {
        dedupe_groups: Some(report.groups_count as u64),
        dedupe_reclaimable_bytes: Some(report.physical_reclaimable_bytes),
        dedupe_at: Some(now_rfc3339()),
        dedupe_note: report.warnings.join("; "),
    }
}

pub(super) async fn handle_duplicates_events(
    State(state): State<Arc<AppState>>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let current = state
        .dedupe_progress
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let rx = state.dedupe_tx.subscribe();
    let shutdown_rx = state.shutdown_rx.clone();

    let events = stream::unfold(
        (Some(current), rx, shutdown_rx),
        |(mut initial, mut rx, mut shutdown)| async move {
            if *shutdown.borrow() {
                return None;
            }
            if let Some(first) = initial.take() {
                return Some((Ok(sse_json_event(&first)), (None, rx, shutdown)));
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
                            Ok(progress) => {
                                return Some((Ok(sse_json_event(&progress)), (None, rx, shutdown)));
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

pub(super) async fn handle_duplicates_cancel(State(state): State<Arc<AppState>>) -> Response {
    state.dedupe_cancel.store(true, Ordering::Release);
    axum::Json(json!({
        "success": true,
        "message": "Duplicate scan cancellation requested",
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RankRequest {
    Wrapped {
        #[serde(default)]
        mode: Option<DedupeMode>,
        policy: KeepPolicy,
    },
    Flat {
        #[serde(default)]
        mode: Option<DedupeMode>,
        #[serde(flatten)]
        policy: KeepPolicy,
    },
}

pub(super) async fn handle_duplicates_rank(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_LIMIT {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let (requested_mode, policy) = if body.is_empty() {
        (None, KeepPolicy::default())
    } else {
        match serde_json::from_slice::<RankRequest>(&body) {
            Ok(RankRequest::Wrapped { mode, policy }) | Ok(RankRequest::Flat { mode, policy }) => {
                (mode, policy)
            }
            Err(e) => {
                return api_error(StatusCode::BAD_REQUEST, format!("Invalid keep policy: {e}"));
            }
        }
    };

    let report_opt = match requested_mode {
        Some(mode) => state
            .latest_dedupe_by_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&mode)
            .cloned(),
        None => state
            .latest_dedupe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    };

    let Some(mut report) = report_opt else {
        return api_error(StatusCode::NOT_FOUND, "No duplicate report available yet");
    };

    let ranked = match tokio::task::spawn_blocking(move || {
        apply_keep_policy(&mut report, &policy);
        report
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    state
        .latest_dedupe_by_mode
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ranked.mode, ranked.clone());
    {
        let mut latest = state
            .latest_dedupe
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if requested_mode.is_none() || latest.as_ref().is_none_or(|r| r.mode == ranked.mode) {
            *latest = Some(ranked.clone());
        }
    }
    axum::Json(ranked).into_response()
}
