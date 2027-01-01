use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use dirstat_scan::models::{DedupeGroupKind, DuplicateReport};
use dirstat_scan::platform::RealPlatform;
use dirstat_scan::remediate::{
    RemediationAction, RemediationOutcome, RemediationRequest, execute_remediation,
    plan_remediation,
};
use serde::Deserialize;
use serde_json::json;

use super::middleware::api_error;
use super::scan::{load_latest_snapshot, validate_scan_root_containment};
use super::{AppState, MAX_BODY_LIMIT};

pub(super) fn validate_remediation_scan_roots(
    req: &RemediationRequest,
    base_scan_roots: &[PathBuf],
) -> Result<(), (StatusCode, String)> {
    if base_scan_roots.is_empty() {
        return Ok(());
    }
    if req.scan_root.trim().is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            "scan_root must be within allowed scan roots".to_string(),
        ));
    }
    validate_scan_root_containment(Path::new(req.scan_root.trim()), base_scan_roots, false)?;
    for op in &req.operations {
        let keeper_raw = op.keeper_path.trim();
        let keeper_disk = if Path::new(keeper_raw).exists() {
            keeper_raw
        } else if let Some((container, _)) = keeper_raw.split_once("::") {
            container.trim()
        } else {
            keeper_raw
        };
        validate_scan_root_containment(Path::new(keeper_disk), base_scan_roots, false)?;
        for target in &op.target_paths {
            validate_scan_root_containment(Path::new(target.trim()), base_scan_roots, false)?;
        }
    }
    Ok(())
}

pub(super) async fn default_scan_root(state: &AppState) -> String {
    if let Some(snap) = load_latest_snapshot(state).await {
        return snap.root_path;
    }
    if let Some(root) = state
        .latest_dedupe
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|r| r.root_path.clone())
        .filter(|s| !s.is_empty())
    {
        return root;
    }
    state
        .latest_dedupe_by_mode
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .find(|r| !r.root_path.is_empty())
        .map(|r| r.root_path.clone())
        .unwrap_or_default()
}

pub(super) async fn handle_remediate_plan(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_LIMIT {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let Ok(mut req) = serde_json::from_slice::<RemediationRequest>(&body) else {
        return api_error(StatusCode::BAD_REQUEST, "Invalid remediation plan request");
    };
    req.dry_run = true;
    req.product = state.product;
    if req.scan_root.trim().is_empty() {
        req.scan_root = default_scan_root(&state).await;
    }
    if let Err((status, msg)) = validate_remediation_scan_roots(&req, &state.base_scan_roots) {
        return api_error(status, msg);
    }

    match tokio::task::spawn_blocking(move || plan_remediation(&req, &RealPlatform)).await {
        Ok(Ok(plan)) => axum::Json(plan).into_response(),
        Ok(Err(e)) => api_error(StatusCode::BAD_REQUEST, e),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) fn apply_remediation_outcome_to_report(
    report: &mut DuplicateReport,
    action: RemediationAction,
    outcome: &RemediationOutcome,
) {
    let succeeded_results: Vec<_> = outcome.results.iter().filter(|r| r.succeeded).collect();
    if succeeded_results.is_empty() {
        return;
    }

    let mut freed_by_group: HashMap<&str, u64> = HashMap::new();
    for r in &succeeded_results {
        *freed_by_group.entry(r.group_id.as_str()).or_insert(0) += r.physical_freed_bytes;
    }

    match action {
        RemediationAction::Recycle | RemediationAction::Delete | RemediationAction::Hardlink => {
            let succeeded_targets: HashSet<&str> = succeeded_results
                .iter()
                .map(|r| r.target_path.as_str())
                .collect();
            report.groups.retain_mut(|group| {
                group
                    .items
                    .retain(|item| !succeeded_targets.contains(item.path.as_str()));
                if group.items.len() < 2 {
                    return false;
                }
                if !group.items.iter().any(|i| i.is_keeper) {
                    group.items[0].is_keeper = true;
                }
                group.reclaimable_bytes =
                    if matches!(group.kind, DedupeGroupKind::Image | DedupeGroupKind::Video) {
                        if let Some(keeper) = group.items.iter().find(|i| i.is_keeper) {
                            group.size = keeper.size;
                        }
                        group
                            .items
                            .iter()
                            .filter(|i| !i.is_keeper)
                            .map(|i| i.size)
                            .fold(0u64, u64::saturating_add)
                    } else {
                        group
                            .size
                            .saturating_mul(group.items.len().saturating_sub(1) as u64)
                    };
                let freed = freed_by_group.get(group.id.as_str()).copied().unwrap_or(0);
                group.physical_reclaimable_bytes = if group.already_reflinked {
                    0
                } else {
                    group
                        .physical_reclaimable_bytes
                        .saturating_sub(freed)
                        .min(group.reclaimable_bytes)
                };
                true
            });
        }
        RemediationAction::Reflink => {
            for group in &mut report.groups {
                let group_keepers: HashSet<&str> = succeeded_results
                    .iter()
                    .filter(|r| r.group_id == group.id)
                    .map(|r| r.keeper_path.as_str())
                    .collect();
                let group_targets: HashSet<&str> = succeeded_results
                    .iter()
                    .filter(|r| r.group_id == group.id)
                    .map(|r| r.target_path.as_str())
                    .collect();
                if group_keepers.is_empty() && group_targets.is_empty() {
                    continue;
                }
                for item in &mut group.items {
                    if group_targets.contains(item.path.as_str())
                        || group_keepers.contains(item.path.as_str())
                    {
                        item.shared_extents = true;
                    }
                }
                if group.items.iter().all(|i| i.shared_extents) {
                    group.already_reflinked = true;
                    group.physical_reclaimable_bytes = 0;
                } else if !group.already_reflinked {
                    let freed = freed_by_group.get(group.id.as_str()).copied().unwrap_or(0);
                    group.physical_reclaimable_bytes =
                        group.physical_reclaimable_bytes.saturating_sub(freed);
                }
            }
        }
    }

    report.groups_count = report.groups.len();
    report.folder_groups_count = report
        .groups
        .iter()
        .filter(|g| g.kind == DedupeGroupKind::Folder)
        .count();
    report.file_groups_count = report
        .groups
        .iter()
        .filter(|g| g.kind != DedupeGroupKind::Folder)
        .count();
    report.duplicate_files_count = report
        .groups
        .iter()
        .map(|g| g.items.len().saturating_sub(1))
        .sum();
    report.reclaimable_bytes = report.groups.iter().map(|g| g.reclaimable_bytes).sum();
    report.physical_reclaimable_bytes = report
        .groups
        .iter()
        .map(|g| g.physical_reclaimable_bytes)
        .sum();
}

pub(super) async fn handle_remediate_execute(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_LIMIT {
        return api_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large");
    }
    let Ok(mut req) = serde_json::from_slice::<RemediationRequest>(&body) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Invalid remediation execute request",
        );
    };
    req.product = state.product;
    if req.scan_root.trim().is_empty() {
        req.scan_root = default_scan_root(&state).await;
    }
    if let Err((status, msg)) = validate_remediation_scan_roots(&req, &state.base_scan_roots) {
        return api_error(status, msg);
    }

    let action = req.action;
    let mode = req.mode;
    let db = Arc::clone(&state.db);
    let outcome = tokio::task::spawn_blocking(move || {
        let outcome = execute_remediation(&req, &RealPlatform, Some(&db))?;
        if !outcome.dry_run {
            for item in &outcome.results {
                if item.succeeded {
                    let _ = db.invalidate_path_prefix(&item.target_path);
                    if let Some(ref dest) = item.dest_path {
                        let _ = db.invalidate_path_prefix(dest);
                    }
                }
            }
        }
        Ok::<_, String>(outcome)
    })
    .await;

    match outcome {
        Ok(Ok(out)) => {
            if !out.dry_run && out.succeeded > 0 {
                let affected_groups: HashSet<&str> = out
                    .results
                    .iter()
                    .filter(|r| r.succeeded)
                    .map(|r| r.group_id.as_str())
                    .collect();
                {
                    let mut by_mode = state
                        .latest_dedupe_by_mode
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(report) = by_mode.get_mut(&mode) {
                        apply_remediation_outcome_to_report(report, action, &out);
                    } else {
                        for report in by_mode.values_mut() {
                            if report
                                .groups
                                .iter()
                                .any(|g| affected_groups.contains(g.id.as_str()))
                            {
                                apply_remediation_outcome_to_report(report, action, &out);
                            }
                        }
                    }
                }
                {
                    let mut guard = state
                        .latest_dedupe
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(ref mut report) = *guard
                        && (report.mode == mode
                            || report
                                .groups
                                .iter()
                                .any(|g| affected_groups.contains(g.id.as_str())))
                    {
                        apply_remediation_outcome_to_report(report, action, &out);
                    }
                }
            }
            axum::Json(out).into_response()
        }
        Ok(Err(e)) => api_error(StatusCode::BAD_REQUEST, e),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct JournalQuery {
    limit: Option<usize>,
}

pub(super) async fn handle_remediate_journal(
    State(state): State<Arc<AppState>>,
    Query(q): Query<JournalQuery>,
) -> Response {
    let limit = q.limit.filter(|&l| l > 0 && l <= 1000).unwrap_or(100);
    let db = Arc::clone(&state.db);
    match tokio::task::spawn_blocking(move || db.list_journal(limit)).await {
        Ok(Ok(entries)) => axum::Json(json!({ "entries": entries })).into_response(),
        Ok(Err(e)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
