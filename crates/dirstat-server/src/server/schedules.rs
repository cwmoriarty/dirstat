use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::Local;
use dirstat_scan::db::DbError;
use dirstat_scan::models::{AppSettings, DedupeMode, ScanSchedule};
use dirstat_scan::volumes::lexical_clean;
use serde::Deserialize;
use serde_json::json;

use crate::alerts;
use crate::media;
use crate::scheduler::{TriggerError, compute_next_run};

use super::middleware::api_error;
use super::scan::validate_scan_root_containment;
use super::{AppState, MAX_BODY_LIMIT};

pub(super) async fn handle_schedules_list(State(state): State<Arc<AppState>>) -> Response {
    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || db.list_schedules()).await {
        Ok(Ok(schedules)) => axum::Json(json!({
            "success": true,
            "schedules": schedules,
        }))
        .into_response(),
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_schedules_save(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    save_schedule_inner(state, None, body).await
}

pub(super) async fn handle_schedules_update(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Response {
    save_schedule_inner(state, Some(id), body).await
}

pub(super) fn default_schedule_frequency() -> String {
    "daily".to_string()
}

pub(super) fn default_schedule_hour() -> i32 {
    3
}

#[derive(Deserialize)]
pub(super) struct SaveScheduleRequest {
    #[serde(default)]
    id: String,
    path: String,
    #[serde(default = "default_schedule_frequency")]
    frequency: String,
    #[serde(default = "default_schedule_hour")]
    hour: i32,
    #[serde(default)]
    minute: i32,
    #[serde(default)]
    weekday: i32,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    auto_dedupe_mode: Option<DedupeMode>,
    #[serde(default)]
    dedupe_alert_gb: Option<f64>,
}

pub(super) async fn save_schedule_inner(
    state: Arc<AppState>,
    path_id: Option<String>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_LIMIT {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let Ok(req) = serde_json::from_slice::<SaveScheduleRequest>(&body) else {
        return api_error(StatusCode::BAD_REQUEST, "Invalid schedule payload");
    };
    let alert_gb = match req.dedupe_alert_gb {
        Some(v) if !v.is_finite() => {
            return api_error(StatusCode::BAD_REQUEST, "dedupe_alert_gb must be finite");
        }
        Some(v) => v.max(0.0),
        None => 0.0,
    };

    let sched_id = match path_id {
        Some(id) if !id.is_empty() => id,
        _ => req.id,
    };

    let trimmed = req.path.trim();
    if trimmed.is_empty() || !Path::new(trimmed).is_absolute() {
        return api_error(StatusCode::BAD_REQUEST, "Schedule path must be absolute");
    }
    if let Err((status, msg)) =
        validate_scan_root_containment(Path::new(trimmed), &state.base_scan_roots, true)
    {
        return api_error(status, msg);
    }
    let clean = lexical_clean(Path::new(trimmed));
    match std::fs::metadata(&clean) {
        Ok(meta) if meta.is_dir() => {}
        _ => {
            return api_error(
                StatusCode::BAD_REQUEST,
                format!("Directory does not exist: {}", clean.display()),
            );
        }
    }

    let frequency = if matches!(req.frequency.as_str(), "hourly" | "daily" | "weekly") {
        req.frequency
    } else {
        "daily".to_string()
    };
    let hour = if (0..=23).contains(&req.hour) {
        req.hour
    } else {
        3
    };
    let minute = if (0..=59).contains(&req.minute) {
        req.minute
    } else {
        0
    };
    let weekday = if (0..=6).contains(&req.weekday) {
        req.weekday
    } else {
        0
    };

    let mut sched = ScanSchedule {
        id: sched_id,
        path: clean.to_string_lossy().into_owned(),
        frequency,
        hour,
        minute,
        weekday,
        enabled: req.enabled,
        auto_dedupe_mode: req.auto_dedupe_mode,
        dedupe_alert_gb: alert_gb,
        ..Default::default()
    };
    sched.next_run_at = if sched.enabled {
        Some(compute_next_run(&sched, Local::now()).to_rfc3339())
    } else {
        None
    };

    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || {
        if !sched.id.is_empty()
            && let Ok(existing) = db.get_schedule(&sched.id)
        {
            sched.created_at = existing.created_at;
            sched.last_run_at = existing.last_run_at;
            sched.last_status = existing.last_status;
            sched.last_error = existing.last_error;
            sched.last_dedupe_groups = existing.last_dedupe_groups;
            sched.last_dedupe_reclaimable_bytes = existing.last_dedupe_reclaimable_bytes;
            sched.last_dedupe_at = existing.last_dedupe_at;
            sched.last_dedupe_note = existing.last_dedupe_note;
        }
        db.save_schedule(&mut sched)?;
        Ok::<ScanSchedule, DbError>(sched)
    })
    .await
    {
        Ok(Ok(saved)) => {
            media::invalidate_allowed_media_roots(&state);
            axum::Json(json!({
                "success": true,
                "schedule": saved,
            }))
            .into_response()
        }
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_schedules_delete(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if id.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "Invalid schedule ID");
    }
    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || db.delete_schedule(&id)).await {
        Ok(Ok(())) => {
            media::invalidate_allowed_media_roots(&state);
            axum::Json(json!({
                "success": true,
                "message": "Schedule deleted",
            }))
            .into_response()
        }
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_schedules_run(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if id.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "Invalid schedule ID");
    }
    if state.scanner.is_active() || state.scheduler.is_running() {
        return api_error(
            StatusCode::CONFLICT,
            "A scan or scheduled job is already in progress",
        );
    }
    match state.scheduler.trigger_now(&id).await {
        Ok(()) => axum::Json(json!({
            "success": true,
            "message": "Scheduled scan triggered",
        }))
        .into_response(),
        Err(TriggerError::AlreadyRunning) => api_error(
            StatusCode::CONFLICT,
            "A scan or scheduled job is already in progress",
        ),
        Err(TriggerError::NotFound(e)) => api_error(StatusCode::NOT_FOUND, e),
        Err(TriggerError::Internal(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub(super) async fn handle_settings_get(State(state): State<Arc<AppState>>) -> Response {
    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || db.get_settings()).await {
        Ok(Ok(settings)) => axum::Json(settings).into_response(),
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_settings_save(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let Ok(mut incoming) = serde_json::from_slice::<AppSettings>(&body) else {
        return api_error(StatusCode::BAD_REQUEST, "Invalid settings payload");
    };
    if incoming.min_rect_size < 1 {
        incoming.min_rect_size = 1;
    }
    if incoming.theme != "dark" && incoming.theme != "light" {
        incoming.theme = "dark".to_string();
    }
    if incoming.treemap_shading != "cushion" && incoming.treemap_shading != "flat" {
        incoming.treemap_shading = "cushion".to_string();
    }
    if !matches!(
        incoming.treemap_color_by.as_str(),
        "extension" | "folder" | "depth" | "class"
    ) {
        incoming.treemap_color_by = "extension".to_string();
    }

    let mut clean_excludes = Vec::with_capacity(incoming.exclude_patterns.len());
    let mut seen = HashSet::new();
    for raw in incoming.exclude_patterns {
        let p = raw.trim().to_string();
        if p.is_empty() || !seen.insert(p.clone()) {
            continue;
        }
        clean_excludes.push(p);
        if clean_excludes.len() >= 100 {
            break;
        }
    }
    incoming.exclude_patterns = clean_excludes;

    match alerts::validate_webhook_url(&incoming.alerts.webhook_url) {
        Ok(clean) => incoming.alerts.webhook_url = clean,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, e),
    }
    incoming.alerts.volume_percent_threshold =
        incoming.alerts.volume_percent_threshold.clamp(0, 100);
    if incoming.alerts.growth_gb_threshold < 0 {
        incoming.alerts.growth_gb_threshold = 0;
    }

    let db = Arc::clone(&state.db);
    let to_save = incoming.clone();
    match tokio::task::spawn_blocking(move || db.save_settings(&to_save)).await {
        Ok(Ok(())) => axum::Json(json!({
            "success": true,
            "settings": incoming,
        }))
        .into_response(),
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct AlertsTestRequest {
    webhook_url: String,
}

pub(super) async fn handle_alerts_test(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_LIMIT {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let req: AlertsTestRequest = serde_json::from_slice(&body).unwrap_or_default();
    let mut target = req.webhook_url.trim().to_string();
    if target.is_empty() {
        let db = Arc::clone(&state.db);
        target = tokio::task::spawn_blocking(move || db.get_settings())
            .await
            .ok()
            .and_then(Result::ok)
            .map(|s| s.alerts.webhook_url)
            .unwrap_or_default();
    }

    match alerts::send_test_with_local_policy(&target, state.allow_local_webhooks, state.product)
        .await
    {
        Ok(()) => axum::Json(json!({
            "success": true,
            "message": "Test notification delivered",
        }))
        .into_response(),
        Err(e) => api_error(StatusCode::BAD_REQUEST, e),
    }
}
