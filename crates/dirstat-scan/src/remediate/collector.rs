use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::{Database, JournalEntry};
use crate::volumes::lexical_clean;

use super::recycle::move_to_recycle;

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
    pub succeeded: bool,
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

fn dir_or_file_logical_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(m) = fs::symlink_metadata(&p) else {
                continue;
            };
            if m.file_type().is_symlink() {
                continue;
            }
            if m.is_file() {
                total = total.saturating_add(m.len());
            } else if m.is_dir() {
                stack.push(p);
            }
        }
    }
    total
}

/// Validates and executes a Collector Tray batch (`Trash` -> OS Trash on macOS/Linux or
/// Synology `#recycle` on SynDirStat; `Delete` -> direct removal), rejecting symlinks,
/// root directories, out-of-scope paths, duplicates, and parent/child overlaps.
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

    let canon_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter_map(|r| fs::canonicalize(r).ok().or_else(|| Some(lexical_clean(r))))
        .collect();

    let mut validated: Vec<(PathBuf, bool, u64)> = Vec::with_capacity(paths.len());
    let mut seen: HashSet<PathBuf> = HashSet::with_capacity(paths.len());

    for raw in paths {
        if raw.as_os_str().is_empty() || !raw.is_absolute() {
            return Err(format!("invalid collector path: {}", raw.display()));
        }
        let clean = lexical_clean(raw);
        let is_win_root = {
            let low = clean
                .to_string_lossy()
                .replace('/', "\\")
                .to_ascii_lowercase();
            let trimmed = low.trim_end_matches('\\');
            (trimmed.len() == 2 && trimmed.as_bytes()[1] == b':')
                || matches!(
                    trimmed,
                    "c:\\windows"
                        | "c:\\users"
                        | "c:\\program files"
                        | "c:\\program files (x86)"
                        | "c:\\programdata"
                )
        };
        let is_system_root = is_win_root
            || matches!(
                clean.to_str(),
                Some(
                    "/" | "/Users"
                        | "/home"
                        | "/System"
                        | "/usr"
                        | "/etc"
                        | "/var"
                        | "/Library"
                        | "/Applications"
                        | "/bin"
                        | "/sbin"
                        | "/lib"
                        | "/boot"
                        | "/root"
                        | "/proc"
                        | "/sys"
                        | "/dev"
                )
            )
            || (clean.parent() == Some(Path::new("/"))
                && clean
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("volume")));
        if clean == Path::new("/") || clean.parent().is_none() || is_system_root {
            return Err(format!(
                "refusing to remediate root path: {}",
                clean.display()
            ));
        }
        let meta = fs::symlink_metadata(&clean)
            .map_err(|e| format!("unable to stat {}: {e}", clean.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to remediate symlink: {}",
                clean.display()
            ));
        }
        let parent = clean
            .parent()
            .ok_or_else(|| format!("refusing to remediate root path: {}", clean.display()))?;
        let canon_parent = fs::canonicalize(parent)
            .map_err(|e| format!("unable to resolve parent of {}: {e}", clean.display()))?;
        let fname = clean
            .file_name()
            .ok_or_else(|| format!("invalid file name: {}", clean.display()))?;
        let resolved = canon_parent.join(fname);

        // Must be strictly inside one of the scanned allowed roots (never the root itself).
        let strictly_inside = canon_roots
            .iter()
            .any(|root| resolved.starts_with(root) && resolved != *root);
        if !strictly_inside {
            return Err(format!(
                "path {} is outside allowed scan roots or is a scan root itself",
                clean.display()
            ));
        }

        if !seen.insert(resolved.clone()) {
            return Err(format!("duplicate collector path: {}", resolved.display()));
        }

        let size = dir_or_file_logical_size(&resolved);
        validated.push((resolved, meta.is_dir(), size));
    }

    // Reject parent/child overlaps inside the same collector batch.
    for i in 0..validated.len() {
        for j in (i + 1)..validated.len() {
            let a = &validated[i].0;
            let b = &validated[j].0;
            if a.starts_with(b) || b.starts_with(a) {
                return Err(format!(
                    "overlapping collector paths: {} and {}",
                    a.display(),
                    b.display()
                ));
            }
        }
    }

    let mut outcome = CollectorOutcome {
        action,
        dry_run,
        succeeded: 0,
        failed: 0,
        freed_bytes: 0,
        results: Vec::with_capacity(validated.len()),
    };

    for (path, is_dir, bytes) in validated {
        let path_str = path.to_string_lossy().into_owned();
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
                succeeded: true,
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
                move_to_recycle(&path, &path, &matching_root, true, is_dir)
                    .map(|dest| Some(dest.to_string_lossy().into_owned()))
            }
            (CollectorAction::Trash, _) => trash::delete(&path)
                .map(|()| Some(product.profile().trash_label))
                .map_err(|e| {
                    format!(
                        "failed to move {} to {}: {e}",
                        path.display(),
                        product.profile().trash_label
                    )
                }),
            (CollectorAction::Delete, _) => {
                let res = if is_dir {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
                res.map(|()| None)
                    .map_err(|e| format!("failed to delete {}: {e}", path.display()))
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
                    succeeded: true,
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
                    succeeded: false,
                    status: "error".to_string(),
                    dest_path: None,
                    error: Some(err),
                });
            }
        }
    }

    Ok(outcome)
}
