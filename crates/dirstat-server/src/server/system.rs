use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use dirstat_scan::models::{ScanSnapshot, now_unix_secs, unix_to_rfc3339};
use dirstat_scan::platform::{
    RealPlatform, has_macos_full_disk_access, is_path_in_allowed_roots,
    is_windows_link_reparse_point, normalize_macos_firmlink_path, open_full_disk_access_settings,
    open_in_terminal, pick_folder_native, quick_look_file, reveal_in_file_manager_safe,
    strip_extended_win_path, to_extended_win_path,
};
use dirstat_scan::remediate::{CollectorAction, remediate_collector_paths};
use dirstat_scan::tree::{NodeId, ScanTree, join_display_path};
use dirstat_scan::tree_json::{MAX_CHILDREN_PER_DIR, write_subtree_json};
use dirstat_scan::volumes::{discover_volumes, lexical_clean};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::{AuthManager, MIN_PASSWORD_LEN, client_ip_from_request};

use super::dedupe::collect_pools;
use super::middleware::{api_error, is_desktop_authenticated};
use super::scan::{
    load_latest_snapshot, load_snapshot_by_id, stream_blocking_writer,
    stream_optional_blocking_writer,
};
use super::{AppState, MAX_BODY_LIMIT};

pub(super) async fn handle_api_not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "API endpoint not found")
}

pub(super) async fn handle_health(State(state): State<Arc<AppState>>) -> Response {
    axum::Json(json!({
        "status": "healthy",
        "app": state.product.profile().name,
        "product": state.product.as_id(),
        "version": state.version,
        "timestamp": now_unix_secs(),
    }))
    .into_response()
}

pub(super) async fn handle_product(State(state): State<Arc<AppState>>) -> Response {
    let mut profile = state.product.profile();
    profile.supports_video_dedupe = cfg!(feature = "video-dedupe") && profile.supports_video_dedupe;
    profile.daemon_features = state.daemon_features;
    profile.initial_path = state
        .initial_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    profile.full_disk_access = has_macos_full_disk_access();
    axum::Json(profile).into_response()
}

pub(super) async fn handle_browse(State(state): State<Arc<AppState>>) -> Response {
    let product = state.product;
    match tokio::task::spawn_blocking(move || pick_folder_native(product)).await {
        Ok(Ok(Some(path))) => {
            axum::Json(json!({ "success": true, "path": path.to_string_lossy() })).into_response()
        }
        Ok(Ok(None)) => axum::Json(json!({ "success": true, "cancelled": true })).into_response(),
        Ok(Err(e)) => api_error(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_open_fda(State(state): State<Arc<AppState>>) -> Response {
    let product = state.product;
    match tokio::task::spawn_blocking(move || open_full_disk_access_settings(product)).await {
        Ok(Ok(())) => axum::Json(json!({ "success": true })).into_response(),
        Ok(Err(e)) => api_error(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct SubtreeQuery {
    pub path: Option<String>,
    pub snapshot_id: Option<String>,
    pub depth: Option<usize>,
    pub max_children: Option<usize>,
}

pub(super) async fn handle_tree_subtree(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SubtreeQuery>,
) -> Response {
    let snap = if let Some(ref id) = q.snapshot_id
        && !id.is_empty()
    {
        load_snapshot_by_id(&state, id).await
    } else {
        load_latest_snapshot(&state).await
    };
    let Some(snap) = snap else {
        return api_error(StatusCode::NOT_FOUND, "No scan result available");
    };
    let target_path = q.path.unwrap_or_else(|| snap.root_path.clone());
    let depth = q.depth.unwrap_or(5).clamp(1, 32);
    let max_children = q
        .max_children
        .unwrap_or(MAX_CHILDREN_PER_DIR)
        .clamp(1, MAX_CHILDREN_PER_DIR);

    stream_optional_blocking_writer(
        "application/json; charset=utf-8",
        "Path not found in scan snapshot",
        move |writer| write_subtree_json(writer, &snap, &target_path, max_children, Some(depth)),
    )
    .await
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct FilesQuery {
    pub snapshot_id: Option<String>,
    pub q: Option<String>,
    pub ext: Option<String>,
    pub min_bytes: Option<u64>,
    pub min_age_days: Option<u64>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Serialize)]
struct FileListItem {
    name: String,
    path: String,
    is_dir: bool,
    size: u64,
    allocated: u64,
    mtime: i64,
    ext: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    is_recycle: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    is_syno_meta: bool,
}

#[derive(Serialize)]
struct FilesPageResponse {
    snapshot_id: String,
    total_matches: usize,
    total_bytes: u64,
    has_more: bool,
    items: Vec<FileListItem>,
}

#[derive(Clone, Copy)]
enum FilesSort {
    Size,
    Allocated,
    Mtime,
    Name,
    Ext,
}

fn cmp_str_ci(a: &str, b: &str) -> std::cmp::Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
        .then_with(|| a.cmp(b))
}

fn display_path_for_node(tree: &ScanTree, root_path: &str, id: NodeId) -> String {
    let mut chain = Vec::new();
    let mut cur = id;
    while let Some(node) = tree.get(cur) {
        if cur == tree.root_id() || node.parent().is_none() {
            break;
        }
        chain.push(cur);
        cur = node.parent().expect("checked above");
    }
    let mut path = root_path.to_string();
    for nid in chain.into_iter().rev() {
        let name = tree.name_lossy(nid);
        path = join_display_path(&path, &name);
    }
    path
}

fn query_snapshot_files(snap: &ScanSnapshot, q: &FilesQuery) -> FilesPageResponse {
    let limit = q.limit.unwrap_or(200).clamp(1, 2000);
    let offset = q.offset.unwrap_or(0);
    let min_bytes = q.min_bytes.unwrap_or(0);
    let min_age_days = q.min_age_days.unwrap_or(0);
    let cutoff_sec = if min_age_days > 0 {
        let secs = i64::try_from(min_age_days)
            .unwrap_or(i64::MAX / 86_400)
            .saturating_mul(86_400);
        Some(now_unix_secs().saturating_sub(secs))
    } else {
        None
    };

    let q_lower =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
    let q_has_sep = q_lower
        .as_deref()
        .is_some_and(|s| s.contains('/') || s.contains('\\'));

    let ext_filter = q
        .ext
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            let lower = raw.to_lowercase();
            if lower.starts_with('.') || lower == "[no extension]" {
                lower
            } else {
                format!(".{lower}")
            }
        });

    let sort_key = match q.sort.as_deref().unwrap_or("size") {
        "allocated" => FilesSort::Allocated,
        "mtime" => FilesSort::Mtime,
        "name" => FilesSort::Name,
        "ext" => FilesSort::Ext,
        _ => FilesSort::Size,
    };
    let asc = match q.dir.as_deref() {
        Some(d) if d.eq_ignore_ascii_case("asc") => true,
        Some(d) if d.eq_ignore_ascii_case("desc") => false,
        _ => matches!(sort_key, FilesSort::Name | FilesSort::Ext),
    };

    let tree = &snap.tree;
    if tree.is_empty() {
        return FilesPageResponse {
            snapshot_id: snap.id.clone(),
            total_matches: 0,
            total_bytes: 0,
            has_more: false,
            items: Vec::new(),
        };
    }

    let mut matched: Vec<NodeId> = Vec::new();
    let mut total_bytes: u64 = 0;

    if let Some(ref needle) = q_lower {
        let sep = if snap.root_path.contains('\\') && !snap.root_path.starts_with('/') {
            '\\'
        } else {
            '/'
        };
        let normalized_needle = if q_has_sep {
            if sep == '\\' {
                needle.replace('/', "\\")
            } else {
                needle.replace('\\', "/")
            }
        } else {
            needle.clone()
        };
        let mut stack = vec![(tree.root_id(), snap.root_path.to_lowercase())];
        while let Some((dir_id, dir_lower)) = stack.pop() {
            let dir_matches = !q_has_sep && dir_lower.contains(normalized_needle.as_str());
            for &cid in tree.children(dir_id) {
                let node = tree.node(cid);
                if node.is_dir() {
                    let child_name_lower = tree.name_lossy(cid).to_lowercase();
                    let child_dir_lower = join_display_path(&dir_lower, &child_name_lower);
                    stack.push((cid, child_dir_lower));
                    continue;
                }
                if node.size < min_bytes {
                    continue;
                }
                if let Some(cutoff) = cutoff_sec
                    && (node.mtime <= 0 || node.mtime > cutoff)
                {
                    continue;
                }
                if let Some(ref want_ext) = ext_filter
                    && tree.ext(cid) != *want_ext
                {
                    continue;
                }
                let text_hit = if dir_matches {
                    true
                } else {
                    let name_lower = tree.name_lossy(cid).to_lowercase();
                    if name_lower.contains(normalized_needle.as_str()) {
                        true
                    } else if q_has_sep {
                        let full = if dir_lower.ends_with('/') || dir_lower.ends_with('\\') {
                            format!("{dir_lower}{name_lower}")
                        } else {
                            format!("{dir_lower}{sep}{name_lower}")
                        };
                        full.contains(normalized_needle.as_str())
                    } else {
                        false
                    }
                };
                if text_hit {
                    matched.push(cid);
                    total_bytes = total_bytes.saturating_add(node.size);
                }
            }
        }
    } else {
        for idx in 0..tree.len() {
            let id = NodeId(idx as u32);
            let node = tree.node(id);
            if node.is_dir() {
                continue;
            }
            if node.size < min_bytes {
                continue;
            }
            if let Some(cutoff) = cutoff_sec
                && (node.mtime <= 0 || node.mtime > cutoff)
            {
                continue;
            }
            if let Some(ref want_ext) = ext_filter
                && tree.ext(id) != *want_ext
            {
                continue;
            }
            matched.push(id);
            total_bytes = total_bytes.saturating_add(node.size);
        }
    }

    let total_matches = matched.len();
    let start = offset.min(total_matches);
    let end = start.saturating_add(limit).min(total_matches);

    if start < end {
        let cmp = |&a: &NodeId, &b: &NodeId| {
            let na = tree.node(a);
            let nb = tree.node(b);
            let ord = match sort_key {
                FilesSort::Size => na.size.cmp(&nb.size),
                FilesSort::Allocated => na.allocated.cmp(&nb.allocated),
                FilesSort::Mtime => na.mtime.cmp(&nb.mtime),
                FilesSort::Name => cmp_str_ci(&tree.name_lossy(a), &tree.name_lossy(b)),
                FilesSort::Ext => tree
                    .ext(a)
                    .cmp(&tree.ext(b))
                    .then_with(|| cmp_str_ci(&tree.name_lossy(a), &tree.name_lossy(b))),
            };
            let directed = if asc { ord } else { ord.reverse() };
            directed.then_with(|| a.0.cmp(&b.0))
        };
        if end < total_matches {
            matched.select_nth_unstable_by(end, cmp);
        }
        matched[..end].sort_unstable_by(cmp);
    }

    let items = matched[start..end]
        .iter()
        .map(|&id| {
            let node = tree.node(id);
            FileListItem {
                name: tree.name_lossy(id).into_owned(),
                path: display_path_for_node(tree, &snap.root_path, id),
                is_dir: false,
                size: node.size,
                allocated: node.allocated,
                mtime: node.mtime,
                ext: tree.ext(id),
                is_recycle: node.is_recycle(),
                is_syno_meta: node.is_syno_meta(),
            }
        })
        .collect();

    FilesPageResponse {
        snapshot_id: snap.id.clone(),
        total_matches,
        total_bytes,
        has_more: end < total_matches,
        items,
    }
}

pub(super) async fn handle_files_list(
    State(state): State<Arc<AppState>>,
    Query(q): Query<FilesQuery>,
) -> Response {
    let snap = if let Some(ref id) = q.snapshot_id
        && !id.is_empty()
    {
        load_snapshot_by_id(&state, id).await
    } else {
        load_latest_snapshot(&state).await
    };
    let Some(snap) = snap else {
        return api_error(StatusCode::NOT_FOUND, "No scan result available");
    };
    match tokio::task::spawn_blocking(move || query_snapshot_files(&snap, &q)).await {
        Ok(page) => axum::Json(page).into_response(),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
pub(super) struct RevealRequest {
    path: String,
}

pub(super) fn resolve_reveal_target(
    raw: &str,
    allowed_roots: &[PathBuf],
) -> Result<(PathBuf, bool), (StatusCode, String)> {
    if allowed_roots.is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside scanned roots".to_string(),
        ));
    }
    let clean = strip_extended_win_path(&lexical_clean(Path::new(raw)));

    if let (Some(parent), Some(file_name)) = (clean.parent(), clean.file_name()) {
        let canon_parent = strip_extended_win_path(
            &std::fs::canonicalize(to_extended_win_path(parent))
                .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?,
        );
        let safe_entry = canon_parent.join(file_name);
        let meta = std::fs::symlink_metadata(to_extended_win_path(&safe_entry))
            .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?;
        let is_link =
            meta.file_type().is_symlink() || is_windows_link_reparse_point(&safe_entry, &meta);

        if is_path_in_allowed_roots(&canon_parent, allowed_roots) {
            if is_link {
                // Safe in-scope leaf symlink: highlight the symlink inside `canon_parent`
                // without following it outside allowed roots.
                return Ok((normalize_macos_firmlink_path(&safe_entry), true));
            }
            let canon = strip_extended_win_path(
                &std::fs::canonicalize(to_extended_win_path(&safe_entry))
                    .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?,
            );
            if !is_path_in_allowed_roots(&canon, allowed_roots) {
                return Err((
                    StatusCode::FORBIDDEN,
                    "Path is outside scanned roots".to_string(),
                ));
            }
            return Ok((normalize_macos_firmlink_path(&canon), false));
        }

        // Parent is outside allowed roots; still allow revealing an exact non-symlink allowed root
        // (e.g. revealing `/Users/alice` when allowed_roots contains `/Users/alice`).
        if is_link {
            return Err((
                StatusCode::FORBIDDEN,
                "Path is outside scanned roots".to_string(),
            ));
        }
        let canon = strip_extended_win_path(
            &std::fs::canonicalize(to_extended_win_path(&safe_entry))
                .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?,
        );
        if !is_path_in_allowed_roots(&canon, allowed_roots) {
            return Err((
                StatusCode::FORBIDDEN,
                "Path is outside scanned roots".to_string(),
            ));
        }
        return Ok((normalize_macos_firmlink_path(&canon), false));
    }

    // Filesystem root (e.g. `/` or `C:\`).
    let meta = std::fs::symlink_metadata(to_extended_win_path(&clean))
        .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?;
    if meta.file_type().is_symlink() || is_windows_link_reparse_point(&clean, &meta) {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside scanned roots".to_string(),
        ));
    }
    let canon = strip_extended_win_path(
        &std::fs::canonicalize(to_extended_win_path(&clean))
            .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?,
    );
    if !is_path_in_allowed_roots(&canon, allowed_roots) {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside scanned roots".to_string(),
        ));
    }
    Ok((normalize_macos_firmlink_path(&canon), false))
}

pub(super) fn resolve_terminal_dir(
    raw: &str,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, (StatusCode, String)> {
    if allowed_roots.is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside scanned roots".to_string(),
        ));
    }
    let clean = strip_extended_win_path(&lexical_clean(Path::new(raw)));
    let meta = std::fs::symlink_metadata(to_extended_win_path(&clean))
        .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?;
    if meta.file_type().is_symlink() || is_windows_link_reparse_point(&clean, &meta) {
        return Err((
            StatusCode::FORBIDDEN,
            "Refusing to open terminal on symlink".to_string(),
        ));
    }
    let canon = strip_extended_win_path(
        &std::fs::canonicalize(to_extended_win_path(&clean))
            .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?,
    );
    if !is_path_in_allowed_roots(&canon, allowed_roots) {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside scanned roots".to_string(),
        ));
    }
    let dir = if canon.is_dir() {
        canon
    } else {
        let parent = canon.parent().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Cannot resolve parent directory".to_string(),
            )
        })?;
        let canon_parent = strip_extended_win_path(
            &std::fs::canonicalize(to_extended_win_path(parent)).map_err(|_| {
                (
                    StatusCode::NOT_FOUND,
                    "Parent directory not found".to_string(),
                )
            })?,
        );
        if !is_path_in_allowed_roots(&canon_parent, allowed_roots) {
            return Err((
                StatusCode::FORBIDDEN,
                "Path is outside scanned roots".to_string(),
            ));
        }
        canon_parent
    };
    Ok(normalize_macos_firmlink_path(&dir))
}

pub(super) fn resolve_quicklook_target(
    raw: &str,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, (StatusCode, String)> {
    if allowed_roots.is_empty() {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside scanned roots".to_string(),
        ));
    }
    let clean = strip_extended_win_path(&lexical_clean(Path::new(raw)));
    let meta = std::fs::symlink_metadata(to_extended_win_path(&clean))
        .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?;
    if meta.file_type().is_symlink() || is_windows_link_reparse_point(&clean, &meta) {
        return Err((
            StatusCode::FORBIDDEN,
            "Refusing to preview symlink".to_string(),
        ));
    }
    if !meta.is_file() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Quick Look requires a regular file".to_string(),
        ));
    }
    let canon = strip_extended_win_path(
        &std::fs::canonicalize(to_extended_win_path(&clean))
            .map_err(|_| (StatusCode::NOT_FOUND, "Path not found".to_string()))?,
    );
    if !is_path_in_allowed_roots(&canon, allowed_roots) {
        return Err((
            StatusCode::FORBIDDEN,
            "Path is outside scanned roots".to_string(),
        ));
    }
    Ok(normalize_macos_firmlink_path(&canon))
}

pub(super) async fn handle_reveal(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Response {
    let body = match axum::body::to_bytes(req.into_body(), 16 * 1024).await {
        Ok(b) => b,
        Err(_) => return api_error(StatusCode::BAD_REQUEST, "Invalid reveal request"),
    };
    let parsed: RevealRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, format!("Invalid JSON: {e}")),
    };
    let raw = parsed.path.trim();
    if raw.is_empty() || raw.contains('\0') || !Path::new(raw).is_absolute() {
        return api_error(StatusCode::BAD_REQUEST, "Invalid absolute path");
    }
    if !state.product.profile().can_reveal_in_os {
        return api_error(
            StatusCode::NOT_IMPLEMENTED,
            "Reveal in file manager is not supported on this product",
        );
    }

    let state_bg = Arc::clone(&state);
    let raw_owned = raw.to_string();
    let res = tokio::task::spawn_blocking(move || {
        let allowed_roots = collect_allowed_ui_action_roots(&state_bg);
        let (target, allow_leaf_symlink) = resolve_reveal_target(&raw_owned, &allowed_roots)?;
        reveal_in_file_manager_safe(state_bg.product, &target, allow_leaf_symlink)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    })
    .await;

    match res {
        Ok(Ok(())) => axum::Json(json!({ "success": true })).into_response(),
        Ok(Err((status, msg))) => api_error(status, msg),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_open_terminal(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Response {
    if !state.product.profile().can_open_terminal {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Open in terminal is not supported on this product",
        );
    }
    let body = match axum::body::to_bytes(req.into_body(), 16 * 1024).await {
        Ok(b) => b,
        Err(_) => return api_error(StatusCode::BAD_REQUEST, "Invalid terminal request"),
    };
    let parsed: RevealRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, format!("Invalid JSON: {e}")),
    };
    let raw = parsed.path.trim();
    if raw.is_empty() || raw.contains('\0') || !Path::new(raw).is_absolute() {
        return api_error(StatusCode::BAD_REQUEST, "Invalid absolute path");
    }

    let state_bg = Arc::clone(&state);
    let raw_owned = raw.to_string();
    let res = tokio::task::spawn_blocking(move || {
        let allowed_roots = collect_allowed_ui_action_roots(&state_bg);
        let dir = resolve_terminal_dir(&raw_owned, &allowed_roots)?;
        open_in_terminal(state_bg.product, &dir).map_err(|e| {
            let status = match e.kind() {
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::InvalidInput => {
                    StatusCode::BAD_REQUEST
                }
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (status, e.to_string())
        })
    })
    .await;

    match res {
        Ok(Ok(())) => axum::Json(json!({ "success": true })).into_response(),
        Ok(Err((status, msg))) => api_error(status, msg),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_quick_look(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Response {
    if !state.product.profile().can_quick_look {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Quick Look is not supported on this product",
        );
    }
    let body = match axum::body::to_bytes(req.into_body(), 16 * 1024).await {
        Ok(b) => b,
        Err(_) => return api_error(StatusCode::BAD_REQUEST, "Invalid Quick Look request"),
    };
    let parsed: RevealRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, format!("Invalid JSON: {e}")),
    };
    let raw = parsed.path.trim();
    if raw.is_empty() || raw.contains('\0') || !Path::new(raw).is_absolute() {
        return api_error(StatusCode::BAD_REQUEST, "Invalid absolute path");
    }

    let state_bg = Arc::clone(&state);
    let raw_owned = raw.to_string();
    let res = tokio::task::spawn_blocking(move || {
        let allowed_roots = collect_allowed_action_roots(&state_bg);
        let target = resolve_quicklook_target(&raw_owned, &allowed_roots)?;
        quick_look_file(state_bg.product, &target).map_err(map_quicklook_io_error)
    })
    .await;

    match res {
        Ok(Ok(())) => axum::Json(json!({ "success": true })).into_response(),
        Ok(Err((status, msg))) => api_error(status, msg),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) fn map_quicklook_io_error(e: std::io::Error) -> (StatusCode, String) {
    let status = match e.kind() {
        std::io::ErrorKind::Unsupported => StatusCode::CONFLICT,
        std::io::ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
        std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, e.to_string())
}

#[derive(Deserialize)]
pub(super) struct CollectorRemediateRequest {
    paths: Vec<String>,
    #[serde(default)]
    action: CollectorAction,
    #[serde(default = "default_true")]
    dry_run: bool,
}

pub(super) fn default_true() -> bool {
    true
}

fn is_unc_like_path(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.starts_with(r"\\") || s.starts_with("//")
}

pub(super) fn collect_allowed_action_roots(state: &AppState) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    let mut push_active_or_configured = |p: &Path| {
        if p.as_os_str().is_empty() {
            return;
        }
        let lex = strip_extended_win_path(&lexical_clean(p));
        let resolved = std::fs::canonicalize(to_extended_win_path(p))
            .map(|c| strip_extended_win_path(&c))
            .unwrap_or(lex);
        if seen.insert(resolved.clone()) {
            roots.push(resolved);
        }
    };

    for r in &state.base_scan_roots {
        push_active_or_configured(r);
    }
    if let Some(ref r) = *state
        .active_scan_root
        .lock()
        .unwrap_or_else(|e| e.into_inner())
    {
        push_active_or_configured(r);
    }
    if let Some(latest) = state.scanner.latest_result() {
        push_active_or_configured(Path::new(&latest.root_path));
    }

    // Deduplicate historical snapshot roots and skip unreachable/nonexistent paths so stale
    // network shares or deleted drives never stall `/api/reveal` or `/api/collector/remediate`.
    if let Ok(snaps) = state.db.list_snapshots(100) {
        let mut seen_raw: HashSet<String> = HashSet::new();
        for s in snaps {
            if s.root_path.is_empty() || !seen_raw.insert(s.root_path.clone()) {
                continue;
            }
            let p = PathBuf::from(&s.root_path);
            let lex = strip_extended_win_path(&lexical_clean(&p));
            if seen.contains(&lex) || is_unc_like_path(&lex) {
                continue;
            }
            if std::fs::symlink_metadata(to_extended_win_path(&lex)).is_err() {
                continue;
            }
            if let Ok(canon) = std::fs::canonicalize(to_extended_win_path(&lex)) {
                let canon = strip_extended_win_path(&canon);
                if seen.insert(canon.clone()) {
                    roots.push(canon);
                }
            }
        }
    }
    roots
}

/// Allowed roots for read-only desktop UI actions (`/api/reveal` and `/api/terminal`).
/// Never used for destructive remediation. When `base_scan_roots` is empty, unions discovered
/// volume mount paths (and their shares / non-root share parents) so right-clicking Volume Cards
/// before the first scan succeeds instead of returning 403.
pub(super) fn collect_allowed_ui_action_roots(state: &AppState) -> Vec<PathBuf> {
    let mut roots = collect_allowed_action_roots(state);
    if !state.base_scan_roots.is_empty() {
        return roots;
    }

    let mut seen: HashSet<PathBuf> = roots.iter().cloned().collect();
    let mut push_discovered = |p: &Path| {
        if p.as_os_str().is_empty() || !p.is_absolute() {
            return;
        }
        let lex = strip_extended_win_path(&lexical_clean(p));
        if is_unc_like_path(&lex) {
            return;
        }
        let resolved = std::fs::canonicalize(to_extended_win_path(&lex))
            .map(|c| strip_extended_win_path(&c))
            .unwrap_or(lex);
        if seen.insert(resolved.clone()) {
            roots.push(resolved);
        }
    };

    for vol in discover_volumes(&RealPlatform) {
        push_discovered(Path::new(&vol.mount_path));
        for share in &vol.shares {
            let sp = Path::new(&share.path);
            push_discovered(sp);
            if let Some(parent) = sp.parent()
                && parent.parent().is_some()
            {
                push_discovered(parent);
            }
        }
    }
    roots
}

pub(super) async fn handle_collector_remediate(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Response {
    let body = match axum::body::to_bytes(req.into_body(), MAX_BODY_LIMIT).await {
        Ok(b) => b,
        Err(_) => return api_error(StatusCode::BAD_REQUEST, "Invalid collector request"),
    };
    let parsed: CollectorRemediateRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return api_error(StatusCode::BAD_REQUEST, format!("Invalid JSON: {e}")),
    };
    if parsed.paths.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "No paths provided");
    }
    if parsed.paths.iter().any(|p| p.contains('\0')) {
        return api_error(StatusCode::BAD_REQUEST, "Invalid NUL byte in path");
    }

    let state_bg = Arc::clone(&state);
    let paths: Vec<PathBuf> = parsed.paths.into_iter().map(PathBuf::from).collect();
    let action = parsed.action;
    let dry_run = parsed.dry_run;
    let res = tokio::task::spawn_blocking(move || {
        let allowed_roots = collect_allowed_action_roots(&state_bg);
        remediate_collector_paths(
            &paths,
            action,
            dry_run,
            state_bg.product,
            &state_bg.db,
            &allowed_roots,
        )
    })
    .await;

    match res {
        Ok(Ok(outcome)) => axum::Json(outcome).into_response(),
        Ok(Err(msg)) => api_error(StatusCode::BAD_REQUEST, msg),
        Err(e) => api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(super) async fn handle_auth_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let enabled = state.auth.enabled();
    let desktop_authed = is_desktop_authenticated(&state, &headers);
    let authenticated = !enabled || desktop_authed || state.auth.is_authenticated(&headers);
    axum::Json(json!({
        "enabled": enabled,
        "authenticated": authenticated,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub(super) struct LoginRequest {
    #[serde(default)]
    password: String,
}

pub(super) async fn handle_auth_login(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Response {
    if !state.auth.enabled() {
        return axum::Json(json!({ "success": true })).into_response();
    }
    let ip = client_ip_from_request(&req);
    let req_headers = req.headers().clone();

    // Reserve an attempt slot BEFORE reading body / running PBKDF2 so concurrent requests
    // cannot race past MAX_FAILURES or saturate blocking threads.
    let Some(attempt) = state.auth.begin_attempt(&ip) else {
        return api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many attempts. Try again in a minute.",
        );
    };

    let body = match axum::body::to_bytes(req.into_body(), 4096).await {
        Ok(b) => b,
        Err(_) => return api_error(StatusCode::BAD_REQUEST, "Invalid request"),
    };
    let parsed: LoginRequest = serde_json::from_slice(&body).unwrap_or(LoginRequest {
        password: String::new(),
    });

    let valid = state
        .auth
        .verify_async(parsed.password)
        .await
        .unwrap_or(false);
    if !valid {
        attempt.record_failure();
        tokio::time::sleep(Duration::from_millis(300)).await;
        return api_error(StatusCode::UNAUTHORIZED, "Incorrect password");
    }

    attempt.clear_failures();
    let mut resp = axum::Json(json!({ "success": true })).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        state.auth.issue_cookie_header_for_headers(&req_headers),
    );
    resp
}

pub(super) async fn handle_auth_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let auth = Arc::clone(&state.auth);
    if let Err(e) = tokio::task::spawn_blocking(move || auth.revoke_sessions()).await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let mut resp = axum::Json(json!({ "success": true })).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        AuthManager::clear_cookie_header_for_headers(&headers),
    );
    resp
}

#[derive(Deserialize)]
pub(super) struct PasswordRequest {
    #[serde(default)]
    current_password: String,
    #[serde(default)]
    new_password: String,
}

pub(super) async fn handle_auth_password(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Response {
    let ip = client_ip_from_request(&req);
    let headers = req.headers().clone();
    let body = match axum::body::to_bytes(req.into_body(), 4096).await {
        Ok(b) => b,
        Err(_) => return api_error(StatusCode::BAD_REQUEST, "Invalid request"),
    };
    let Ok(parsed) = serde_json::from_slice::<PasswordRequest>(&body) else {
        return api_error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    if state.auth.enabled() {
        let Some(attempt) = state.auth.begin_attempt(&ip) else {
            return api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many attempts. Try again in a minute.",
            );
        };
        let authenticated = state.auth.is_authenticated(&headers);
        let current_ok = if authenticated {
            state
                .auth
                .verify_async(parsed.current_password.clone())
                .await
                .unwrap_or(false)
        } else {
            false
        };
        if !current_ok {
            attempt.record_failure();
            tokio::time::sleep(Duration::from_millis(300)).await;
            return api_error(StatusCode::UNAUTHORIZED, "Current password is incorrect");
        }
        attempt.clear_failures();
    }

    if !parsed.new_password.is_empty() && parsed.new_password.chars().count() < MIN_PASSWORD_LEN {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Password must be at least 6 characters",
        );
    }

    if let Err(err) = state
        .auth
        .set_password_async(parsed.new_password.clone())
        .await
    {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, err);
    }

    let enabled = !parsed.new_password.is_empty();
    let mut resp = axum::Json(json!({
        "success": true,
        "enabled": enabled,
    }))
    .into_response();
    let cookie_hdr = if enabled {
        state.auth.issue_cookie_header_for_headers(&headers)
    } else {
        AuthManager::clear_cookie_header_for_headers(&headers)
    };
    resp.headers_mut().insert(header::SET_COOKIE, cookie_hdr);
    resp
}

pub(super) async fn handle_volumes() -> Response {
    let volumes = tokio::task::spawn_blocking(|| discover_volumes(&RealPlatform))
        .await
        .unwrap_or_default();
    axum::Json(json!({
        "success": true,
        "volumes": volumes,
    }))
    .into_response()
}

#[allow(clippy::too_many_arguments)]
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct ExportQuery {
    id: String,
    format: String,
}

pub(super) async fn handle_export(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ExportQuery>,
) -> Response {
    let format = if q.format.is_empty() {
        "json".to_string()
    } else {
        q.format.to_ascii_lowercase()
    };

    let snapshot = if !q.id.is_empty() {
        load_snapshot_by_id(&state, &q.id).await
    } else {
        load_latest_snapshot(&state).await
    };

    let Some(snapshot) = snapshot else {
        return api_error(StatusCode::NOT_FOUND, "Snapshot not found for export");
    };

    let raw_base = Path::new(&snapshot.root_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".to_string());
    let mut base_name = sanitize_filename_component(&raw_base);
    if base_name.is_empty() || base_name == "_" {
        base_name = "root".to_string();
    }
    let filename = format!("{}_{base_name}_{}", state.product.as_id(), now_unix_secs());

    if format == "csv" {
        let mut extra_headers = Vec::new();
        if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}.csv\"")) {
            extra_headers.push((header::CONTENT_DISPOSITION, cd));
        }
        return stream_blocking_writer("text/csv; charset=utf-8", extra_headers, move |writer| {
            write_csv_export(writer, &snapshot)
        });
    }

    let mut extra_headers = Vec::new();
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}.json\"")) {
        extra_headers.push((header::CONTENT_DISPOSITION, cd));
    }
    stream_blocking_writer(
        "application/json; charset=utf-8",
        extra_headers,
        move |writer| dirstat_scan::tree_json::write_snapshot_json(writer, &snapshot, 0, true),
    )
}

pub(super) fn sanitize_filename_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_underscore = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    out
}

pub(super) fn write_csv_export<W: std::io::Write>(
    out: &mut W,
    snap: &ScanSnapshot,
) -> std::io::Result<()> {
    out.write_all(b"Path,Name,Type,Size_Bytes,Allocated_Bytes,Files,Folders,Modified\n")?;
    if snap.tree.is_empty() {
        return Ok(());
    }

    let mut stack = vec![(snap.tree.root_id(), snap.root_path.clone())];
    while let Some((id, path)) = stack.pop() {
        let node = snap.tree.node(id);
        let name = snap.tree.name_lossy(id);
        let node_type = if node.is_dir() {
            "Directory".to_string()
        } else {
            snap.tree.ext(id)
        };
        let counts = snap.tree.dir_counts(id);
        let modified = unix_to_rfc3339(node.mtime);

        write_csv_field(out, &path)?;
        out.write_all(b",")?;
        write_csv_field(out, &name)?;
        out.write_all(b",")?;
        write_csv_field(out, &node_type)?;
        write!(
            out,
            ",{},{},{},{},",
            node.size, node.allocated, counts.files, counts.dirs
        )?;
        write_csv_field(out, &modified)?;
        out.write_all(b"\n")?;

        let children = snap.tree.children(id);
        for &cid in children.iter().rev() {
            let child_name = snap.tree.name_lossy(cid);
            let child_path = join_display_path(&path, &child_name);
            stack.push((cid, child_path));
        }
    }
    Ok(())
}

pub(super) fn write_csv_field<W: std::io::Write>(out: &mut W, field: &str) -> std::io::Result<()> {
    let needs_formula_prefix = field
        .as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r'));
    if needs_formula_prefix || field.contains([',', '"', '\n', '\r']) {
        out.write_all(b"\"")?;
        if needs_formula_prefix {
            out.write_all(b"'")?;
        }
        for b in field.bytes() {
            if b == b'"' {
                out.write_all(b"\"\"")?;
            } else {
                out.write_all(&[b])?;
            }
        }
        out.write_all(b"\"")?;
    } else {
        out.write_all(field.as_bytes())?;
    }
    Ok(())
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct BloatQuery {
    snapshot_id: Option<String>,
}

pub(super) async fn handle_bloat(
    State(state): State<Arc<AppState>>,
    Query(q): Query<BloatQuery>,
) -> Response {
    let snapshot = if let Some(ref id) = q.snapshot_id
        && !id.is_empty()
    {
        load_snapshot_by_id(&state, id).await
    } else {
        load_latest_snapshot(&state).await
    };

    let Some(snap) = snapshot else {
        return api_error(
            StatusCode::NOT_FOUND,
            "No scan snapshot available for bloat report",
        );
    };

    let root_path_for_pools = snap.root_path.clone();
    let pools = tokio::task::spawn_blocking(move || collect_pools(&root_path_for_pools))
        .await
        .unwrap_or_default();

    axum::Json(json!({
        "snapshot_id": snap.id,
        "root_path": snap.root_path,
        "created_at": snap.created_at,
        "bloat_report": snap.bloat_report,
        "pools": pools,
    }))
    .into_response()
}
