use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::{Database, JournalEntry};
use crate::platform::{
    is_cloud_placeholder_meta, is_path_strictly_in_allowed_roots, is_windows_link_reparse_point,
    strip_extended_win_path, to_extended_win_path,
};
use crate::volumes::lexical_clean;

use super::recycle::move_to_recycle;
use super::{
    LIVE_MUTATION_LOCK, check_protected_root_target, clear_readonly_if_windows,
    clear_readonly_recursive_if_windows, is_dsm_forbidden_path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectorAction {
    #[default]
    Trash,
    Delete,
}

impl CollectorAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trash => "trash",
            Self::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectorItemResult {
    pub path: String,
    pub bytes: u64,
    #[serde(default)]
    pub freed_bytes: u64,
    pub succeeded: bool,
    #[serde(default)]
    pub skipped: bool,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectorOutcome {
    pub action: CollectorAction,
    pub dry_run: bool,
    pub succeeded: usize,
    pub failed: usize,
    pub freed_bytes: u64,
    pub results: Vec<CollectorItemResult>,
}

/// Computes local bytes that will be freed without opening or hydrating offline cloud placeholders.
/// Cloud placeholders report `0 B` local freed bytes.
fn dir_or_file_local_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(to_extended_win_path(path)) else {
        return 0;
    };
    if meta.file_type().is_symlink() || is_windows_link_reparse_point(path, &meta) {
        return 0;
    }
    if meta.is_file() {
        return if is_cloud_placeholder_meta(&meta) {
            0
        } else {
            meta.len()
        };
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(to_extended_win_path(&dir)) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in rd.flatten() {
            let p = dir.join(entry.file_name());
            let Ok(m) = fs::symlink_metadata(to_extended_win_path(&p)) else {
                continue;
            };
            if m.file_type().is_symlink() || is_windows_link_reparse_point(&p, &m) {
                continue;
            }
            if m.is_file() {
                if !is_cloud_placeholder_meta(&m) {
                    total = total.saturating_add(m.len());
                }
            } else if m.is_dir() {
                subdirs.push(p);
            }
        }
        stack.extend(subdirs);
    }
    total
}

/// Validates and executes a Collector Tray batch (`Trash` -> OS Trash on macOS/Linux/Windows or
/// Synology `#recycle` on SynDirStat; `Delete` -> direct removal).
/// Per-item validation errors (missing path, symlink, out-of-scope, protected, duplicate, overlap)
/// are recorded inside `outcome.results` rather than aborting unrelated valid items in the batch.
pub fn remediate_collector_paths(
    paths: &[PathBuf],
    action: CollectorAction,
    dry_run: bool,
    product: crate::product::ProductKind,
    db: &Database,
    allowed_roots: &[PathBuf],
) -> Result<CollectorOutcome, String> {
    if paths.is_empty() {
        return Err("collector path list is empty".to_string());
    }
    if allowed_roots.is_empty() {
        return Err("no scanned roots available for collector validation".to_string());
    }

    let _live_guard = if !dry_run {
        Some(LIVE_MUTATION_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
    } else {
        None
    };

    let canon_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter_map(|r| {
            fs::canonicalize(to_extended_win_path(r))
                .ok()
                .map(|p| strip_extended_win_path(&p))
                .or_else(|| Some(strip_extended_win_path(&lexical_clean(r))))
        })
        .collect();

    let mut outcome = CollectorOutcome {
        action,
        dry_run,
        succeeded: 0,
        failed: 0,
        freed_bytes: 0,
        results: Vec::with_capacity(paths.len()),
    };

    let mut record_validation_failure = |path_display: String, err: String| {
        outcome.failed += 1;
        outcome.results.push(CollectorItemResult {
            path: path_display,
            bytes: 0,
            freed_bytes: 0,
            succeeded: false,
            skipped: true,
            status: "skipped".to_string(),
            dest_path: None,
            error: Some(err),
        });
    };

    let mut validated: Vec<(PathBuf, bool, u64)> = Vec::with_capacity(paths.len());
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(paths.len());

    for raw in paths {
        let raw_display = strip_extended_win_path(raw).to_string_lossy().into_owned();
        if raw.as_os_str().is_empty() || !raw.is_absolute() {
            record_validation_failure(
                raw_display,
                format!("invalid collector path: {}", raw.display()),
            );
            continue;
        }
        let clean = strip_extended_win_path(&lexical_clean(raw));
        let clean_str = clean.to_string_lossy().into_owned();
        if is_dsm_forbidden_path(&clean_str) {
            record_validation_failure(
                clean_str,
                format!(
                    "refusing protected DSM system/snapshot path: {}",
                    clean.display()
                ),
            );
            continue;
        }
        if let Err(err) = check_protected_root_target(&clean, "", action.as_str()) {
            record_validation_failure(clean_str, err);
            continue;
        }
        if clean == Path::new("/") || clean.parent().is_none() {
            record_validation_failure(
                clean_str,
                format!("refusing to remediate root path: {}", clean.display()),
            );
            continue;
        }
        let meta = match fs::symlink_metadata(to_extended_win_path(&clean)) {
            Ok(m) => m,
            Err(e) => {
                record_validation_failure(
                    clean_str,
                    format!("unable to stat {}: {e}", clean.display()),
                );
                continue;
            }
        };
        if meta.file_type().is_symlink() || is_windows_link_reparse_point(&clean, &meta) {
            record_validation_failure(
                clean_str,
                format!("refusing to remediate symlink: {}", clean.display()),
            );
            continue;
        }
        let Some(parent) = clean.parent() else {
            record_validation_failure(
                clean_str,
                format!("refusing to remediate root path: {}", clean.display()),
            );
            continue;
        };
        let canon_parent = match fs::canonicalize(to_extended_win_path(parent)) {
            Ok(p) => strip_extended_win_path(&p),
            Err(e) => {
                record_validation_failure(
                    clean_str,
                    format!("unable to resolve parent of {}: {e}", clean.display()),
                );
                continue;
            }
        };
        let Some(fname) = clean.file_name() else {
            record_validation_failure(clean_str, format!("invalid file name: {}", clean.display()));
            continue;
        };
        let resolved = strip_extended_win_path(&canon_parent.join(fname));
        let resolved_str = resolved.to_string_lossy().into_owned();

        if let Err(err) = check_protected_root_target(&resolved, "", action.as_str()) {
            record_validation_failure(resolved_str, err);
            continue;
        }
        if is_dsm_forbidden_path(&resolved_str) {
            record_validation_failure(
                resolved_str,
                format!(
                    "refusing protected DSM system/snapshot path: {}",
                    resolved.display()
                ),
            );
            continue;
        }

        // Must be strictly inside one of the scanned allowed roots (never the root itself),
        // handling macOS `/System/Volumes/Data/...` firmlink equivalence.
        if !is_path_strictly_in_allowed_roots(&resolved, allowed_roots) {
            record_validation_failure(
                clean_str,
                format!(
                    "path {} is outside allowed scan roots or is a scan root itself",
                    clean.display()
                ),
            );
            continue;
        }

        if !seen.insert(resolved.clone()) {
            record_validation_failure(
                resolved_str,
                format!("duplicate collector path: {}", resolved.display()),
            );
            continue;
        }

        let size = dir_or_file_local_size(&resolved);
        validated.push((resolved, meta.is_dir(), size));
    }

    // Reject parent/child overlaps inside the same collector batch without aborting unrelated items.
    let mut overlap_errors: Vec<Option<String>> = vec![None; validated.len()];
    for i in 0..validated.len() {
        for j in (i + 1)..validated.len() {
            let a = &validated[i].0;
            let b = &validated[j].0;
            if a.starts_with(b) || b.starts_with(a) {
                let msg = format!(
                    "overlapping collector paths: {} and {}",
                    a.display(),
                    b.display()
                );
                if overlap_errors[i].is_none() {
                    overlap_errors[i] = Some(msg.clone());
                }
                if overlap_errors[j].is_none() {
                    overlap_errors[j] = Some(msg);
                }
            }
        }
    }

    let mut executable: Vec<(PathBuf, bool, u64)> = Vec::with_capacity(validated.len());
    for ((path, is_dir, size), overlap_err) in validated.into_iter().zip(overlap_errors) {
        if let Some(err) = overlap_err {
            record_validation_failure(
                strip_extended_win_path(&path)
                    .to_string_lossy()
                    .into_owned(),
                err,
            );
        } else {
            executable.push((path, is_dir, size));
        }
    }

    for (path, is_dir, bytes) in executable {
        let display_path = strip_extended_win_path(&path);
        let path_str = display_path.to_string_lossy().into_owned();
        if dry_run {
            let _ = db.append_journal(&JournalEntry {
                id: None,
                created_at: String::new(),
                action: format!("collector_{}", action.as_str()),
                dry_run: true,
                group_id: "collector".to_string(),
                keeper_path: String::new(),
                target_path: path_str.clone(),
                dest_path: None,
                logical_bytes: bytes,
                physical_freed_bytes: bytes,
                status: "dry_run".to_string(),
                error: None,
            });
            outcome.succeeded += 1;
            outcome.freed_bytes = outcome.freed_bytes.saturating_add(bytes);
            outcome.results.push(CollectorItemResult {
                path: path_str,
                bytes,
                freed_bytes: bytes,
                succeeded: true,
                skipped: false,
                status: "dry_run".to_string(),
                dest_path: None,
                error: None,
            });
            continue;
        }

        let exec_res: Result<Option<String>, String> = match (action, product) {
            (CollectorAction::Trash, crate::product::ProductKind::SynDirStat) => {
                let matching_root = canon_roots
                    .iter()
                    .find(|root| path.starts_with(root) && path != **root)
                    .map(|r| r.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "/".to_string());
                move_to_recycle(&path, &path, &matching_root, false, is_dir).map(|dest| {
                    Some(
                        strip_extended_win_path(&dest)
                            .to_string_lossy()
                            .into_owned(),
                    )
                })
            }
            (CollectorAction::Trash, _) => trash::delete(&display_path)
                .map(|()| Some(product.profile().trash_label))
                .map_err(|e| {
                    format!(
                        "failed to move {} to {}: {e}",
                        display_path.display(),
                        product.profile().trash_label
                    )
                }),
            (CollectorAction::Delete, _) => {
                let res = if is_dir {
                    clear_readonly_recursive_if_windows(&path);
                    fs::remove_dir_all(to_extended_win_path(&path))
                } else {
                    clear_readonly_if_windows(&path);
                    fs::remove_file(to_extended_win_path(&path))
                };
                res.map(|()| None)
                    .map_err(|e| format!("failed to delete {}: {e}", display_path.display()))
            }
        };

        match exec_res {
            Ok(dest_path) => {
                let _ = db.invalidate_path_prefix(&path_str);
                let _ = db.append_journal(&JournalEntry {
                    id: None,
                    created_at: String::new(),
                    action: format!("collector_{}", action.as_str()),
                    dry_run: false,
                    group_id: "collector".to_string(),
                    keeper_path: String::new(),
                    target_path: path_str.clone(),
                    dest_path: dest_path.clone(),
                    logical_bytes: bytes,
                    physical_freed_bytes: bytes,
                    status: "ok".to_string(),
                    error: None,
                });
                outcome.succeeded += 1;
                outcome.freed_bytes = outcome.freed_bytes.saturating_add(bytes);
                outcome.results.push(CollectorItemResult {
                    path: path_str,
                    bytes,
                    freed_bytes: bytes,
                    succeeded: true,
                    skipped: false,
                    status: "ok".to_string(),
                    dest_path,
                    error: None,
                });
            }
            Err(err) => {
                let _ = db.append_journal(&JournalEntry {
                    id: None,
                    created_at: String::new(),
                    action: format!("collector_{}", action.as_str()),
                    dry_run: false,
                    group_id: "collector".to_string(),
                    keeper_path: String::new(),
                    target_path: path_str.clone(),
                    dest_path: None,
                    logical_bytes: bytes,
                    physical_freed_bytes: 0,
                    status: "error".to_string(),
                    error: Some(err.clone()),
                });
                outcome.failed += 1;
                outcome.results.push(CollectorItemResult {
                    path: path_str,
                    bytes,
                    freed_bytes: 0,
                    succeeded: false,
                    skipped: false,
                    status: "error".to_string(),
                    dest_path: None,
                    error: Some(err),
                });
            }
        }
    }

    Ok(outcome)
}
