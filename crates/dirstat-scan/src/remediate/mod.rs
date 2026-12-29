use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::models::{
    DedupeGroupKind, DedupeMode, DuplicateReport, JournalEntry, now_rfc3339, now_unix_secs,
};
use crate::platform::{ExtentSummary, PlatformOps};
use crate::volumes::lexical_clean;

pub(super) const HASH_BUF_SIZE: usize = 131_072;
pub(super) static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimePref {
    #[default]
    Oldest,
    Newest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeepPolicy {
    pub preferred_roots: Vec<String>,
    pub protected_roots: Vec<String>,
    pub time_pref: TimePref,
    pub prefer_clean_paths: bool,
}

impl Default for KeepPolicy {
    fn default() -> Self {
        Self {
            preferred_roots: Vec::new(),
            protected_roots: Vec::new(),
            time_pref: TimePref::Oldest,
            prefer_clean_paths: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemediationAction {
    #[default]
    Recycle,
    Reflink,
    Hardlink,
    Delete,
}

impl RemediationAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recycle => "recycle",
            Self::Reflink => "reflink",
            Self::Hardlink => "hardlink",
            Self::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemediationOp {
    pub group_id: String,
    pub keeper_path: String,
    pub target_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemediationRequest {
    pub action: RemediationAction,
    #[serde(default = "default_true")]
    pub dry_run: bool,
    pub confirm_permanent: bool,
    pub create_recycle_if_missing: bool,
    pub scan_root: String,
    #[serde(default)]
    pub product: crate::product::ProductKind,
    pub operations: Vec<RemediationOp>,
}

impl Default for RemediationRequest {
    fn default() -> Self {
        Self {
            action: RemediationAction::Recycle,
            dry_run: true,
            confirm_permanent: false,
            create_recycle_if_missing: false,
            scan_root: String::new(),
            product: crate::product::ProductKind::SynDirStat,
            operations: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedItem {
    pub group_id: String,
    pub keeper_path: String,
    pub target_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_path: Option<String>,
    pub eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub apparent_bytes: u64,
    pub physical_freed_bytes: u64,
    pub pinned_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemediationPlan {
    pub action: RemediationAction,
    pub apparent_bytes: u64,
    pub physical_freed_bytes: u64,
    pub pinned_bytes: u64,
    pub eligible_count: usize,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub items: Vec<PlannedItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemOutcome {
    pub group_id: String,
    pub keeper_path: String,
    pub target_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_path: Option<String>,
    pub succeeded: bool,
    pub skipped: bool,
    pub apparent_bytes: u64,
    pub physical_freed_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemediationOutcome {
    pub dry_run: bool,
    pub succeeded: usize,
    pub failed: usize,
    pub apparent_bytes: u64,
    pub physical_freed_bytes: u64,
    #[serde(default)]
    pub results: Vec<ItemOutcome>,
}

#[derive(Debug, Clone)]
struct RankKey {
    not_corrupt: bool,
    is_recycled: bool,
    intact: bool,
    is_protected: bool,
    preferred_rank: usize,
    duration_ms: u64,
    pixel_area: u64,
    bitrate: u32,
    lossless: bool,
    exif_fields: u16,
    effective_time: i64,
    mtime: i64,
    noisy: bool,
    depth: usize,
    name_len: usize,
    path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaRankKind {
    None,
    Image,
    Video,
}

/// Applies deterministic `KeepPolicy` ranking across every duplicate group in `report`.
pub fn apply_keep_policy(report: &mut DuplicateReport, policy: &KeepPolicy) {
    let preferred_roots = clean_roots(&policy.preferred_roots);
    let protected_roots = clean_roots(&policy.protected_roots);

    for group in &mut report.groups {
        if group.items.is_empty() {
            continue;
        }
        let media_kind = if group.mode == DedupeMode::Video || group.kind == DedupeGroupKind::Video
        {
            MediaRankKind::Video
        } else if group.mode == DedupeMode::Image || group.kind == DedupeGroupKind::Image {
            MediaRankKind::Image
        } else {
            MediaRankKind::None
        };

        let mut ranked: Vec<(crate::models::DuplicateItem, RankKey)> = group
            .items
            .drain(..)
            .map(|mut item| {
                let clean_path = lexical_clean(Path::new(&item.path));
                let is_protected = path_matches_any(&clean_path, &protected_roots).is_some();
                item.locked_keeper = is_protected;

                let is_recycled = item.in_recycle || has_recycle_component(&clean_path);
                let intact = check_item_intact(&item, &clean_path, group.kind, item.size);
                let preferred_rank =
                    path_matches_any(&clean_path, &preferred_roots).unwrap_or(usize::MAX);
                let file_name = if item.name.is_empty() {
                    clean_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    item.name.clone()
                };
                let duration_ms = item.duration_ms.unwrap_or_else(|| {
                    item.duration_secs
                        .filter(|s| s.is_finite() && *s > 0.0)
                        .map(|s| (s * 1000.0).round() as u64)
                        .unwrap_or(0)
                });
                let pixel_area = u64::from(item.width.unwrap_or(0))
                    .saturating_mul(u64::from(item.height.unwrap_or(0)));
                let bitrate = item.bitrate.or(item.bitrate_kbps).unwrap_or(0);
                let key = RankKey {
                    not_corrupt: !item.corrupt,
                    is_recycled,
                    intact,
                    is_protected,
                    preferred_rank,
                    duration_ms,
                    pixel_area,
                    bitrate,
                    lossless: item.lossless,
                    exif_fields: item.exif_fields,
                    effective_time: item.exif_timestamp.unwrap_or(item.mtime),
                    mtime: item.mtime,
                    noisy: is_noisy_filename(&file_name),
                    depth: clean_path.components().count(),
                    name_len: file_name.len(),
                    path: item.path.clone(),
                };
                (item, key)
            })
            .collect();

        ranked.sort_by(|(_, a), (_, b)| compare_rank_keys(a, b, policy, media_kind));

        group.items = ranked
            .into_iter()
            .enumerate()
            .map(|(idx, (mut item, _))| {
                item.is_keeper = idx == 0;
                item
            })
            .collect();

        if media_kind != MediaRankKind::None && !group.items.is_empty() {
            let group_sim_is_100 = group
                .similarity_pct
                .is_some_and(|s| (s - 100.0).abs() <= f32::EPSILON);
            group.items[0].similarity_pct = Some(100.0);
            for item in group.items.iter_mut().skip(1) {
                let stale_hundred = item.similarity_pct == Some(100.0) && !group_sim_is_100;
                if item.similarity_pct.is_none() || stale_hundred {
                    item.similarity_pct = group.similarity_pct;
                }
            }
            group.size = group.items[0].size;
            group.reclaimable_bytes = group.items.iter().skip(1).map(|i| i.size).sum();
            group.physical_reclaimable_bytes = if group.already_reflinked {
                0
            } else {
                group
                    .items
                    .iter()
                    .skip(1)
                    .map(|i| i.physical_non_shared.unwrap_or(i.size).min(i.size))
                    .sum()
            };
        } else if !group.items.is_empty() {
            let has_item_phys = group.items.iter().any(|i| i.physical_non_shared.is_some());
            if has_item_phys {
                group.physical_reclaimable_bytes = if group.already_reflinked {
                    0
                } else {
                    group
                        .items
                        .iter()
                        .skip(1)
                        .map(|i| i.physical_non_shared.unwrap_or(i.size).min(i.size))
                        .sum()
                };
            }
        }
    }

    if matches!(report.mode, DedupeMode::Image | DedupeMode::Video) && !report.groups.is_empty() {
        report.reclaimable_bytes = report.groups.iter().map(|g| g.reclaimable_bytes).sum();
        report.physical_reclaimable_bytes = report
            .groups
            .iter()
            .map(|g| g.physical_reclaimable_bytes)
            .sum();
    } else if report.mode == DedupeMode::Exact
        && !report.groups.is_empty()
        && report
            .groups
            .iter()
            .all(|g| g.kind == DedupeGroupKind::File)
        && report
            .groups
            .iter()
            .any(|g| g.items.iter().any(|i| i.physical_non_shared.is_some()))
    {
        report.physical_reclaimable_bytes = report
            .groups
            .iter()
            .map(|g| g.physical_reclaimable_bytes)
            .sum();
    }
}

fn compare_rank_keys(
    a: &RankKey,
    b: &RankKey,
    policy: &KeepPolicy,
    media_kind: MediaRankKind,
) -> std::cmp::Ordering {
    let base = b
        .not_corrupt
        .cmp(&a.not_corrupt)
        .then_with(|| a.is_recycled.cmp(&b.is_recycled))
        .then_with(|| b.intact.cmp(&a.intact))
        .then_with(|| b.is_protected.cmp(&a.is_protected))
        .then_with(|| a.preferred_rank.cmp(&b.preferred_rank));

    let time_ord = match policy.time_pref {
        TimePref::Oldest => a.mtime.cmp(&b.mtime),
        TimePref::Newest => b.mtime.cmp(&a.mtime),
    };

    let base = match media_kind {
        MediaRankKind::Video => base
            .then_with(|| b.duration_ms.cmp(&a.duration_ms))
            .then_with(|| b.pixel_area.cmp(&a.pixel_area))
            .then_with(|| b.bitrate.cmp(&a.bitrate))
            .then(time_ord),
        MediaRankKind::Image => {
            let media_time_ord = match policy.time_pref {
                TimePref::Oldest => a.effective_time.cmp(&b.effective_time),
                TimePref::Newest => b.effective_time.cmp(&a.effective_time),
            };
            base.then_with(|| b.pixel_area.cmp(&a.pixel_area))
                .then_with(|| b.lossless.cmp(&a.lossless))
                .then_with(|| b.exif_fields.cmp(&a.exif_fields))
                .then(media_time_ord)
        }
        MediaRankKind::None => base.then(time_ord),
    };

    if policy.prefer_clean_paths {
        base.then_with(|| a.noisy.cmp(&b.noisy))
            .then_with(|| a.depth.cmp(&b.depth))
            .then_with(|| a.name_len.cmp(&b.name_len))
            .then_with(|| a.path.cmp(&b.path))
    } else {
        base.then_with(|| a.path.cmp(&b.path))
    }
}

fn clean_roots(roots: &[String]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|r| !r.trim().is_empty())
        .map(|r| lexical_clean(Path::new(r)))
        .collect()
}

fn path_matches_any(clean_path: &Path, roots: &[PathBuf]) -> Option<usize> {
    roots.iter().position(|root| clean_path.starts_with(root))
}

fn has_recycle_component(path: &Path) -> bool {
    path.components().any(|comp| match comp {
        Component::Normal(name) => name == OsStr::new("#recycle"),
        _ => false,
    })
}

fn check_item_intact(
    item: &crate::models::DuplicateItem,
    clean_path: &Path,
    kind: DedupeGroupKind,
    expected_size: u64,
) -> bool {
    if item.corrupt {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(clean_path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    match kind {
        DedupeGroupKind::File | DedupeGroupKind::Image | DedupeGroupKind::Video => {
            meta.is_file() && meta.len() == expected_size
        }
        DedupeGroupKind::Folder => meta.is_dir(),
    }
}

fn is_noisy_filename(name: &str) -> bool {
    if name.ends_with('~') {
        return true;
    }
    if let Some(stem) = Path::new(name).file_stem()
        && stem.to_string_lossy().ends_with('~')
    {
        return true;
    }
    if contains_paren_digits(name.as_bytes()) {
        return true;
    }
    contains_word_copy(name.as_bytes())
}

fn contains_paren_digits(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b')' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn contains_word_copy(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    for i in 0..=bytes.len() - 4 {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"copy") {
            let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_alphanumeric();
            if prev_ok && next_ok {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_volume_dir_name(name: &[u8]) -> bool {
    let lower: Vec<u8> = name.iter().map(u8::to_ascii_lowercase).collect();
    let Some(rest) = lower.strip_prefix(b"volume") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    if rest.iter().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(r) = rest
        .strip_prefix(b"usb")
        .or_else(|| rest.strip_prefix(b"sata"))
    {
        return !r.is_empty() && r.iter().all(|b| b.is_ascii_digit());
    }
    false
}

fn path_has_forbidden_dsm_components(path: &Path) -> bool {
    let comps: Vec<Component<'_>> = path.components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        let Component::Normal(os_name) = comp else {
            continue;
        };
        let lower = os_name.to_string_lossy().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "@docker"
                | "@synologydrive"
                | "@appstore"
                | "@appdata"
                | "@database"
                | "@activebackup"
                | "@iscsi"
                | "@sharesnap"
                | "#snapshot"
        ) {
            return true;
        }
        if idx >= 1
            && matches!(comps[idx - 1], Component::RootDir)
            && is_volume_dir_name(lower.as_bytes())
            && let Some(Component::Normal(next_os)) = comps.get(idx + 1)
            && next_os.to_string_lossy().starts_with('@')
        {
            return true;
        }
    }
    false
}

fn is_dsm_forbidden_path(raw: &str) -> bool {
    let path = Path::new(raw);
    let clean = lexical_clean(path);
    path_has_forbidden_dsm_components(path) || path_has_forbidden_dsm_components(&clean)
}

fn is_eadir_os(name: &OsStr) -> bool {
    name == OsStr::new("@eaDir") || name == OsStr::new("@syno_ea")
}

#[cfg(unix)]
pub(super) fn meta_dev(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.dev()
}

#[cfg(not(unix))]
pub(super) fn meta_dev(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(unix)]
pub(super) fn meta_ino(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
pub(super) fn meta_ino(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(unix)]
pub(super) fn meta_nlink(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.nlink()
}

#[cfg(not(unix))]
pub(super) fn meta_nlink(_meta: &fs::Metadata) -> u64 {
    2
}

#[cfg(unix)]
pub(super) fn meta_mtime(meta: &fs::Metadata) -> (i64, u32) {
    use std::os::unix::fs::MetadataExt;
    (meta.mtime(), meta.mtime_nsec().clamp(0, 999_999_999) as u32)
}

#[cfg(not(unix))]
pub(super) fn meta_mtime(meta: &fs::Metadata) -> (i64, u32) {
    use std::time::UNIX_EPOCH;
    let secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    (secs, 0)
}

#[cfg(target_os = "macos")]
fn is_macos_system_root_symlink(path: &Path) -> bool {
    matches!(path.to_str(), Some("/tmp" | "/var" | "/etc"))
}

#[cfg(not(target_os = "macos"))]
fn is_macos_system_root_symlink(_path: &Path) -> bool {
    false
}

pub(super) fn has_symlink_ancestor(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let mut cur = PathBuf::new();
    for comp in parent.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                cur.pop();
            }
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() && !is_macos_system_root_symlink(&cur) {
                            return true;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }
    false
}

fn check_protected_root_target(
    clean_target: &Path,
    scan_root: &str,
    verb: &str,
) -> Result<(), String> {
    let comps: Vec<Component<'_>> = clean_target.components().collect();
    if clean_target == Path::new("/")
        || (comps.len() <= 1 && matches!(comps.first(), Some(Component::RootDir)))
    {
        return Err(format!(
            "refusing to {verb} filesystem root: {}",
            clean_target.display()
        ));
    }
    if comps.len() == 2
        && matches!(comps[0], Component::RootDir)
        && let Component::Normal(vol) = comps[1]
        && is_volume_dir_name(vol.to_string_lossy().as_bytes())
    {
        return Err(format!(
            "refusing to {verb} volume root: {}",
            clean_target.display()
        ));
    }
    if comps.len() == 3
        && matches!(comps[0], Component::RootDir)
        && let Component::Normal(vol) = comps[1]
        && is_volume_dir_name(vol.to_string_lossy().as_bytes())
    {
        return Err(format!(
            "refusing to {verb} DSM shared folder root: {}",
            clean_target.display()
        ));
    }
    if !scan_root.trim().is_empty() {
        let clean_root = lexical_clean(Path::new(scan_root));
        if clean_target == clean_root {
            return Err(format!(
                "refusing to {verb} scan root itself: {}",
                clean_target.display()
            ));
        }
        if let (Ok(ct), Ok(cr)) = (
            fs::canonicalize(clean_target),
            fs::canonicalize(&clean_root),
        ) && ct == cr
        {
            return Err(format!(
                "refusing to {verb} scan root itself: {}",
                clean_target.display()
            ));
        }
    }
    Ok(())
}

struct ValidatedKeeper {
    clean_path: PathBuf,
    canonical_path: PathBuf,
    meta: fs::Metadata,
    virtual_entry: Option<(String, u64)>,
}

impl ValidatedKeeper {
    fn is_virtual(&self) -> bool {
        self.virtual_entry.is_some()
    }
}

/// Validates request-level invariants shared by `plan_remediation` and `execute_remediation`.
fn validate_request_operations(req: &RemediationRequest) -> Result<Vec<ValidatedKeeper>, String> {
    let mut keepers = Vec::with_capacity(req.operations.len());
    for op in &req.operations {
        if op.keeper_path.trim().is_empty() {
            return Err(format!("group {} has empty keeper_path", op.group_id));
        }
        if is_dsm_forbidden_path(&op.keeper_path) {
            return Err(format!(
                "refusing protected DSM system/snapshot keeper path: {}",
                op.keeper_path
            ));
        }
        let clean_keeper = lexical_clean(Path::new(&op.keeper_path));
        match fs::symlink_metadata(&clean_keeper) {
            Ok(keeper_meta) => {
                if has_symlink_ancestor(&clean_keeper) {
                    return Err(format!(
                        "refusing keeper path with symlinked ancestor directory: {}",
                        clean_keeper.display()
                    ));
                }
                if keeper_meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing symlink keeper path: {}",
                        clean_keeper.display()
                    ));
                }
                if !keeper_meta.is_file() && !keeper_meta.is_dir() {
                    return Err(format!(
                        "keeper path is neither regular file nor directory: {}",
                        clean_keeper.display()
                    ));
                }
                let canonical_path =
                    fs::canonicalize(&clean_keeper).unwrap_or_else(|_| clean_keeper.clone());
                keepers.push(ValidatedKeeper {
                    clean_path: clean_keeper,
                    canonical_path,
                    meta: keeper_meta,
                    virtual_entry: None,
                });
            }
            Err(orig_err) => {
                return Err(format!(
                    "keeper path unavailable ({}): {orig_err}",
                    clean_keeper.display()
                ));
            }
        }
    }

    let mut seen_targets = HashSet::new();
    for (op, op_keeper) in req.operations.iter().zip(keepers.iter()) {
        for target in &op.target_paths {
            if target.trim().is_empty() {
                return Err(format!("group {} contains empty target path", op.group_id));
            }
            if target.contains("::") && fs::symlink_metadata(Path::new(target)).is_err() {
                return Err(format!(
                    "cannot directly remediate virtual archive entry: {target}"
                ));
            }
            if is_dsm_forbidden_path(target) {
                return Err(format!(
                    "refusing protected DSM system/snapshot target path: {target}"
                ));
            }
            let clean_target = lexical_clean(Path::new(target));
            if has_symlink_ancestor(&clean_target) {
                return Err(format!(
                    "refusing target path with symlinked ancestor directory: {}",
                    clean_target.display()
                ));
            }
            if req.action == RemediationAction::Delete {
                check_protected_root_target(&clean_target, &req.scan_root, "delete")?;
            }
            let canon_target =
                fs::canonicalize(&clean_target).unwrap_or_else(|_| clean_target.clone());
            if !seen_targets.insert(canon_target.clone()) {
                return Err(format!(
                    "duplicate target path across operations: {}",
                    clean_target.display()
                ));
            }
            for keeper in &keepers {
                let canon_keeper = &keeper.canonical_path;
                if canon_target == *canon_keeper {
                    return Err(format!(
                        "target_paths must not include keeper_path ({})",
                        keeper.clean_path.display()
                    ));
                }
                if canon_keeper.starts_with(&canon_target) {
                    return Err(format!(
                        "target path {} is an ancestor of keeper_path {}",
                        clean_target.display(),
                        keeper.clean_path.display()
                    ));
                }
                if canon_target.starts_with(canon_keeper) {
                    return Err(format!(
                        "target path {} is nested inside keeper_path {}",
                        clean_target.display(),
                        keeper.clean_path.display()
                    ));
                }
            }
            if matches!(
                req.action,
                RemediationAction::Delete | RemediationAction::Recycle
            ) && !op_keeper.is_virtual()
                && let Ok(t_meta) = fs::symlink_metadata(&clean_target)
                && !t_meta.file_type().is_symlink()
                && !t_meta.is_dir()
            {
                let same_ino = meta_dev(&op_keeper.meta) == meta_dev(&t_meta)
                    && meta_ino(&op_keeper.meta) == meta_ino(&t_meta)
                    && meta_ino(&op_keeper.meta) != 0;
                if same_ino && (meta_nlink(&t_meta) <= 1 || meta_nlink(&op_keeper.meta) <= 1) {
                    return Err(format!(
                        "refusing to {}: target {} shares sole inode (nlink <= 1) with keeper {}",
                        req.action.as_str(),
                        clean_target.display(),
                        op_keeper.clean_path.display()
                    ));
                }
            }
        }
    }

    Ok(keepers)
}

#[derive(Debug)]
pub(super) struct RecycleTargetLocation {
    recycle_root: PathBuf,
    rel_path: PathBuf,
    is_dsm_share: bool,
}

pub(super) fn resolve_recycle_location(
    clean_target: &Path,
    clean_keeper: &Path,
    scan_root: &str,
) -> Result<RecycleTargetLocation, String> {
    let comps: Vec<Component<'_>> = clean_target.components().collect();
    if comps.len() >= 3
        && matches!(comps[0], Component::RootDir)
        && let Component::Normal(vol) = comps[1]
        && is_volume_dir_name(vol.to_string_lossy().as_bytes())
        && let Component::Normal(share) = comps[2]
    {
        if comps.len() == 3 {
            return Err(format!(
                "refusing to recycle DSM shared folder root: {}",
                clean_target.display()
            ));
        }
        let mut recycle_root = PathBuf::from("/");
        recycle_root.push(vol);
        recycle_root.push(share);
        recycle_root.push("#recycle");

        let mut rel_path = PathBuf::new();
        for comp in &comps[3..] {
            rel_path.push(comp.as_os_str());
        }
        return Ok(RecycleTargetLocation {
            recycle_root,
            rel_path,
            is_dsm_share: true,
        });
    }

    if !scan_root.trim().is_empty() {
        let clean_root = lexical_clean(Path::new(scan_root));
        if clean_target == clean_root {
            return Err(format!(
                "refusing to recycle scan root itself: {}",
                clean_target.display()
            ));
        }
        if let Ok(rel) = clean_target.strip_prefix(&clean_root)
            && !rel.as_os_str().is_empty()
        {
            return Ok(RecycleTargetLocation {
                recycle_root: clean_root.join("#recycle"),
                rel_path: rel.to_path_buf(),
                is_dsm_share: false,
            });
        }
    }

    if let Some(ancestor) = common_ancestor(clean_keeper, clean_target)
        && ancestor != Path::new("/")
        && let Ok(rel) = clean_target.strip_prefix(&ancestor)
        && !rel.as_os_str().is_empty()
    {
        return Ok(RecycleTargetLocation {
            recycle_root: ancestor.join("#recycle"),
            rel_path: rel.to_path_buf(),
            is_dsm_share: false,
        });
    }

    let parent = clean_target.parent().ok_or_else(|| {
        format!(
            "cannot resolve recycle directory for {}",
            clean_target.display()
        )
    })?;
    let name = clean_target.file_name().ok_or_else(|| {
        format!(
            "cannot resolve file name for recycle target {}",
            clean_target.display()
        )
    })?;
    Ok(RecycleTargetLocation {
        recycle_root: parent.join("#recycle"),
        rel_path: PathBuf::from(name),
        is_dsm_share: false,
    })
}

fn common_ancestor(a: &Path, b: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut matched = false;
    for (ca, cb) in a.components().zip(b.components()) {
        if ca == cb {
            out.push(ca.as_os_str());
            matched = true;
        } else {
            break;
        }
    }
    matched.then_some(out)
}

pub(super) fn resolve_collision_free_dest(
    recycle_root: &Path,
    rel_path: &Path,
    reserved: &HashSet<PathBuf>,
) -> PathBuf {
    let base = recycle_root.join(rel_path);
    if fs::symlink_metadata(&base).is_err() && !reserved.contains(&base) {
        return base;
    }

    let ts = now_unix_secs();
    let parent = base.parent().unwrap_or(recycle_root);
    let file_name = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "item".to_string());

    let ts_candidate = parent.join(format!("{file_name}.{ts}"));
    if fs::symlink_metadata(&ts_candidate).is_err() && !reserved.contains(&ts_candidate) {
        return ts_candidate;
    }

    let mut idx = 1u64;
    loop {
        let candidate = parent.join(format!("{file_name}.{ts}.{idx}"));
        if fs::symlink_metadata(&candidate).is_err() && !reserved.contains(&candidate) {
            return candidate;
        }
        idx += 1;
    }
}

pub(super) fn collect_dir_user_files(
    root: &Path,
) -> Result<BTreeMap<PathBuf, fs::Metadata>, String> {
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|e| format!("failed to read directory {}: {e}", dir.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|e| format!("failed to iterate directory {}: {e}", dir.display()))?;
            let path = entry.path();
            let name = entry.file_name();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "directory contains symlink {}: refusing unsafe folder remediation",
                    path.display()
                ));
            }
            if meta.is_dir() {
                if is_eadir_os(&name) {
                    continue;
                }
                stack.push(path);
            } else if meta.is_file() {
                let rel = path.strip_prefix(root).map_err(|e| {
                    format!(
                        "failed to compute relative path for {}: {e}",
                        path.display()
                    )
                })?;
                files.insert(rel.to_path_buf(), meta);
            } else {
                return Err(format!(
                    "directory contains non-regular entry {}: refusing unsafe folder remediation",
                    path.display()
                ));
            }
        }
    }
    Ok(files)
}

fn inspect_extents_or_fallback(
    platform: &dyn PlatformOps,
    path: &Path,
    logical_size: u64,
) -> ExtentSummary {
    platform
        .inspect_extents(path, logical_size)
        .unwrap_or(ExtentSummary {
            first_lba: 0,
            physical_non_shared: logical_size,
            shared_bytes: 0,
            extent_digest: None,
        })
}

struct TargetEvaluation {
    dest_path: Option<String>,
    eligible: bool,
    is_skip: bool,
    reason: Option<String>,
    warning: Option<String>,
    apparent_bytes: u64,
    physical_freed_bytes: u64,
    pinned_bytes: u64,
    is_dir: bool,
}

#[allow(clippy::too_many_arguments)]
fn is_cross_filesystem(
    action: RemediationAction,
    platform: &dyn PlatformOps,
    k_dev: u64,
    k_path: &Path,
    t_dev: u64,
    t_path: &Path,
) -> bool {
    if action == RemediationAction::Reflink {
        platform.pool_for_dev(k_dev, k_path).id != platform.pool_for_dev(t_dev, t_path).id
    } else {
        k_dev != t_dev
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_target<F>(
    req: &RemediationRequest,
    platform: &dyn PlatformOps,
    clean_keeper: &Path,
    keeper_meta: &fs::Metadata,
    virtual_entry: Option<&(String, u64)>,
    clean_target: &Path,
    reserved_dests: &mut HashSet<PathBuf>,
    dev_of: &F,
) -> TargetEvaluation
where
    F: Fn(&Path, &fs::Metadata) -> u64,
{
    let keeper_is_virtual = virtual_entry.is_some();
    let target_meta = match fs::symlink_metadata(clean_target) {
        Ok(m) => m,
        Err(e) => {
            return TargetEvaluation {
                dest_path: None,
                eligible: false,
                is_skip: false,
                reason: Some(format!("target missing or unreadable: {e}")),
                warning: None,
                apparent_bytes: 0,
                physical_freed_bytes: 0,
                pinned_bytes: 0,
                is_dir: !keeper_is_virtual && keeper_meta.is_dir(),
            };
        }
    };

    if target_meta.file_type().is_symlink() {
        return TargetEvaluation {
            dest_path: None,
            eligible: false,
            is_skip: false,
            reason: Some("refusing to remediate symlink target".to_string()),
            warning: None,
            apparent_bytes: 0,
            physical_freed_bytes: 0,
            pinned_bytes: 0,
            is_dir: false,
        };
    }

    let keeper_is_dir = !keeper_is_virtual && keeper_meta.is_dir();
    if keeper_is_dir != target_meta.is_dir() {
        return TargetEvaluation {
            dest_path: None,
            eligible: false,
            is_skip: false,
            reason: Some("keeper and target type mismatch (file vs directory)".to_string()),
            warning: None,
            apparent_bytes: 0,
            physical_freed_bytes: 0,
            pinned_bytes: 0,
            is_dir: target_meta.is_dir(),
        };
    }

    let is_dir = target_meta.is_dir();

    // Compute logical size + FIEMAP breakdown first so even skipped items report accurate apparent_bytes.
    let (
        apparent_bytes,
        raw_non_shared,
        raw_pinned,
        already_hardlinked,
        already_reflinked,
        cross_dev,
        mismatch_err,
    ) = if !is_dir {
        let t_size = target_meta.len();
        if let Some((_, entry_size)) = virtual_entry {
            if t_size != *entry_size {
                (
                    t_size,
                    0,
                    0,
                    false,
                    false,
                    false,
                    Some(format!(
                        "target size ({t_size}) differs from virtual archive keeper entry ({entry_size})"
                    )),
                )
            } else {
                let t_ext = inspect_extents_or_fallback(platform, clean_target, t_size);
                let non_shared = t_ext.physical_non_shared.min(t_size);
                let pinned = t_ext.shared_bytes.min(t_size);
                (t_size, non_shared, pinned, false, false, false, None)
            }
        } else if t_size != keeper_meta.len() {
            (
                t_size,
                0,
                0,
                false,
                false,
                false,
                Some("target size differs from keeper".to_string()),
            )
        } else {
            let k_dev = dev_of(clean_keeper, keeper_meta);
            let t_dev = dev_of(clean_target, &target_meta);
            let same_dev = k_dev == t_dev;
            let cross_dev = is_cross_filesystem(
                req.action,
                platform,
                k_dev,
                clean_keeper,
                t_dev,
                clean_target,
            );
            let same_ino = same_dev
                && meta_ino(keeper_meta) == meta_ino(&target_meta)
                && meta_ino(keeper_meta) != 0;
            let sole_keeper_err = if same_ino
                && matches!(
                    req.action,
                    RemediationAction::Delete | RemediationAction::Recycle
                )
                && (meta_nlink(&target_meta) <= 1 || meta_nlink(keeper_meta) <= 1)
            {
                Some(format!(
                    "refusing to {}: target shares sole inode (nlink <= 1) with keeper",
                    req.action.as_str()
                ))
            } else {
                None
            };
            let t_ext = inspect_extents_or_fallback(platform, clean_target, t_size);
            let non_shared = if same_ino {
                0
            } else {
                t_ext.physical_non_shared.min(t_size)
            };
            let pinned = t_ext.shared_bytes.min(t_size);
            let already_reflinked = if req.action == RemediationAction::Reflink && t_size > 0 {
                let k_ext = inspect_extents_or_fallback(platform, clean_keeper, keeper_meta.len());
                k_ext.extent_digest.is_some()
                    && k_ext.extent_digest == t_ext.extent_digest
                    && t_ext.shared_bytes >= t_size
            } else {
                false
            };
            (
                t_size,
                non_shared,
                pinned,
                same_ino,
                already_reflinked,
                cross_dev,
                sole_keeper_err,
            )
        }
    } else {
        let keeper_files = match collect_dir_user_files(clean_keeper) {
            Ok(f) => f,
            Err(e) => {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: false,
                    reason: Some(e),
                    warning: None,
                    apparent_bytes: 0,
                    physical_freed_bytes: 0,
                    pinned_bytes: 0,
                    is_dir: true,
                };
            }
        };
        let target_files = match collect_dir_user_files(clean_target) {
            Ok(f) => f,
            Err(e) => {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: false,
                    reason: Some(e),
                    warning: None,
                    apparent_bytes: 0,
                    physical_freed_bytes: 0,
                    pinned_bytes: 0,
                    is_dir: true,
                };
            }
        };

        let mut total_size = 0u64;
        let mut total_non_shared = 0u64;
        let mut total_pinned = 0u64;
        let mut all_same_ino = !target_files.is_empty();
        let mut all_reflinked = !target_files.is_empty();
        let mut saw_non_zero = false;
        let k_root_dev = dev_of(clean_keeper, keeper_meta);
        let t_root_dev = dev_of(clean_target, &target_meta);
        let mut cross_dev = is_cross_filesystem(
            req.action,
            platform,
            k_root_dev,
            clean_keeper,
            t_root_dev,
            clean_target,
        );
        let mut err_msg: Option<String> = if keeper_files.len() != target_files.len() {
            Some("folder file count differs from keeper".to_string())
        } else {
            None
        };

        for (rel, t_meta) in &target_files {
            let t_size = t_meta.len();
            total_size = total_size.saturating_add(t_size);
            let Some(k_meta) = keeper_files.get(rel) else {
                if err_msg.is_none() {
                    err_msg = Some(format!("folder file {} missing from keeper", rel.display()));
                }
                continue;
            };
            if k_meta.len() != t_size {
                if err_msg.is_none() {
                    err_msg = Some(format!(
                        "folder file {} size differs from keeper",
                        rel.display()
                    ));
                }
                continue;
            }
            let k_file = clean_keeper.join(rel);
            let t_file = clean_target.join(rel);
            let k_dev = dev_of(&k_file, k_meta);
            let t_dev = dev_of(&t_file, t_meta);
            if is_cross_filesystem(req.action, platform, k_dev, &k_file, t_dev, &t_file) {
                cross_dev = true;
            }
            let same_ino =
                k_dev == t_dev && meta_ino(k_meta) == meta_ino(t_meta) && meta_ino(k_meta) != 0;
            if !same_ino {
                all_same_ino = false;
            }
            let t_ext = inspect_extents_or_fallback(platform, &t_file, t_size);
            if !same_ino {
                total_non_shared =
                    total_non_shared.saturating_add(t_ext.physical_non_shared.min(t_size));
            }
            total_pinned = total_pinned.saturating_add(t_ext.shared_bytes.min(t_size));

            if t_size > 0 {
                saw_non_zero = true;
                if req.action == RemediationAction::Reflink {
                    let k_ext = inspect_extents_or_fallback(platform, &k_file, k_meta.len());
                    if k_ext.extent_digest.is_none()
                        || k_ext.extent_digest != t_ext.extent_digest
                        || t_ext.shared_bytes < t_size
                    {
                        all_reflinked = false;
                    }
                } else {
                    all_reflinked = false;
                }
            }
        }
        if !saw_non_zero {
            all_reflinked = false;
        }
        (
            total_size,
            total_non_shared,
            total_pinned,
            all_same_ino,
            all_reflinked,
            cross_dev,
            err_msg,
        )
    };

    if let Some(err) = mismatch_err {
        return TargetEvaluation {
            dest_path: None,
            eligible: false,
            is_skip: false,
            reason: Some(err),
            warning: None,
            apparent_bytes,
            physical_freed_bytes: 0,
            pinned_bytes: raw_pinned,
            is_dir,
        };
    }

    match req.action {
        RemediationAction::Recycle => {
            if has_recycle_component(clean_target) {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some("target is already in #recycle".to_string()),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            if req.product != crate::product::ProductKind::SynDirStat {
                let trash_label = req.product.profile().trash_label;
                let warning = if raw_pinned > 0 {
                    Some(format!(
                        "{} shares {} bytes with snapshots/versions; those blocks stay pinned until snapshots expire",
                        clean_target.display(),
                        raw_pinned
                    ))
                } else {
                    None
                };
                return TargetEvaluation {
                    dest_path: Some(trash_label),
                    eligible: true,
                    is_skip: false,
                    reason: None,
                    warning,
                    apparent_bytes,
                    physical_freed_bytes: raw_non_shared,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            let loc = match resolve_recycle_location(clean_target, clean_keeper, &req.scan_root) {
                Ok(l) => l,
                Err(e) => {
                    return TargetEvaluation {
                        dest_path: None,
                        eligible: false,
                        is_skip: false,
                        reason: Some(e),
                        warning: None,
                        apparent_bytes,
                        physical_freed_bytes: 0,
                        pinned_bytes: raw_pinned,
                        is_dir,
                    };
                }
            };
            match check_real_dir_if_exists(&loc.recycle_root) {
                Err(msg) => {
                    return TargetEvaluation {
                        dest_path: None,
                        eligible: false,
                        is_skip: false,
                        reason: Some(msg),
                        warning: None,
                        apparent_bytes,
                        physical_freed_bytes: 0,
                        pinned_bytes: raw_pinned,
                        is_dir,
                    };
                }
                Ok(exists) if loc.is_dsm_share && !exists && !req.create_recycle_if_missing => {
                    let msg = format!(
                        "DSM Recycle Bin not enabled at {} (enable Recycle Bin in DSM Control Panel or set create_recycle_if_missing)",
                        loc.recycle_root.display()
                    );
                    return TargetEvaluation {
                        dest_path: None,
                        eligible: false,
                        is_skip: true,
                        reason: Some(msg.clone()),
                        warning: Some(msg),
                        apparent_bytes,
                        physical_freed_bytes: 0,
                        pinned_bytes: raw_pinned,
                        is_dir,
                    };
                }
                Ok(_) => {}
            }
            let dest =
                resolve_collision_free_dest(&loc.recycle_root, &loc.rel_path, reserved_dests);
            reserved_dests.insert(dest.clone());
            let warning = if raw_pinned > 0 {
                Some(format!(
                    "{} shares {} bytes with snapshots/versions; those blocks stay pinned until snapshots expire",
                    clean_target.display(),
                    raw_pinned
                ))
            } else {
                None
            };
            TargetEvaluation {
                dest_path: Some(dest.to_string_lossy().into_owned()),
                eligible: true,
                is_skip: false,
                reason: None,
                warning,
                apparent_bytes,
                physical_freed_bytes: raw_non_shared,
                pinned_bytes: raw_pinned,
                is_dir,
            }
        }
        RemediationAction::Delete => {
            let warning = if raw_pinned > 0 {
                Some(format!(
                    "{} shares {} bytes with snapshots/versions; those blocks stay pinned until snapshots expire",
                    clean_target.display(),
                    raw_pinned
                ))
            } else {
                None
            };
            TargetEvaluation {
                dest_path: None,
                eligible: true,
                is_skip: false,
                reason: None,
                warning,
                apparent_bytes,
                physical_freed_bytes: raw_non_shared,
                pinned_bytes: raw_pinned,
                is_dir,
            }
        }
        RemediationAction::Hardlink => {
            if keeper_is_virtual {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some(
                        "cannot hardlink against virtual archive entry keeper".to_string(),
                    ),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            if cross_dev {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some("cross-filesystem target (EXDEV)".to_string()),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            if already_hardlinked {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some("already hardlinked to keeper".to_string()),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            TargetEvaluation {
                dest_path: None,
                eligible: true,
                is_skip: false,
                reason: None,
                warning: None,
                apparent_bytes,
                physical_freed_bytes: raw_non_shared,
                pinned_bytes: raw_pinned,
                is_dir,
            }
        }
        RemediationAction::Reflink => {
            if keeper_is_virtual {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some("cannot reflink against virtual archive entry keeper".to_string()),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            if cross_dev {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some("cross-filesystem target (EXDEV)".to_string()),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            if already_hardlinked {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some("already hardlinked to keeper".to_string()),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            if already_reflinked {
                return TargetEvaluation {
                    dest_path: None,
                    eligible: false,
                    is_skip: true,
                    reason: Some("already reflinked".to_string()),
                    warning: None,
                    apparent_bytes,
                    physical_freed_bytes: 0,
                    pinned_bytes: raw_pinned,
                    is_dir,
                };
            }
            TargetEvaluation {
                dest_path: None,
                eligible: true,
                is_skip: false,
                reason: None,
                warning: None,
                apparent_bytes,
                physical_freed_bytes: raw_non_shared,
                pinned_bytes: raw_pinned,
                is_dir,
            }
        }
    }
}

/// Computes a dry-run remediation plan with `FIEMAP` True Space Freed accounting.
pub fn plan_remediation(
    req: &RemediationRequest,
    platform: &dyn PlatformOps,
) -> Result<RemediationPlan, String> {
    plan_remediation_with_dev(req, platform, &|_, meta| meta_dev(meta))
}

fn plan_remediation_with_dev<F>(
    req: &RemediationRequest,
    platform: &dyn PlatformOps,
    dev_of: &F,
) -> Result<RemediationPlan, String>
where
    F: Fn(&Path, &fs::Metadata) -> u64,
{
    let keepers = validate_request_operations(req)?;

    let mut plan = RemediationPlan {
        action: req.action,
        apparent_bytes: 0,
        physical_freed_bytes: 0,
        pinned_bytes: 0,
        eligible_count: 0,
        warnings: Vec::new(),
        items: Vec::new(),
    };
    let mut seen_warnings = HashSet::new();

    if req.action == RemediationAction::Delete && !req.confirm_permanent {
        let msg = "Permanent delete is irreversible; confirm_permanent = true is required before execution.".to_string();
        seen_warnings.insert(msg.clone());
        plan.warnings.push(msg);
    }

    let mut reserved_dests = HashSet::new();

    for (op, keeper) in req.operations.iter().zip(keepers.iter()) {
        for raw_target in &op.target_paths {
            let clean_target = lexical_clean(Path::new(raw_target));
            let eval = evaluate_target(
                req,
                platform,
                &keeper.clean_path,
                &keeper.meta,
                keeper.virtual_entry.as_ref(),
                &clean_target,
                &mut reserved_dests,
                dev_of,
            );
            if let Some(w) = eval.warning
                && seen_warnings.insert(w.clone())
            {
                plan.warnings.push(w);
            }
            if eval.eligible {
                plan.eligible_count += 1;
                plan.apparent_bytes = plan.apparent_bytes.saturating_add(eval.apparent_bytes);
                plan.physical_freed_bytes = plan
                    .physical_freed_bytes
                    .saturating_add(eval.physical_freed_bytes);
                plan.pinned_bytes = plan.pinned_bytes.saturating_add(eval.pinned_bytes);
            }
            plan.items.push(PlannedItem {
                group_id: op.group_id.clone(),
                keeper_path: op.keeper_path.clone(),
                target_path: raw_target.clone(),
                dest_path: eval.dest_path,
                eligible: eval.eligible,
                reason: eval.reason,
                apparent_bytes: eval.apparent_bytes,
                physical_freed_bytes: eval.physical_freed_bytes,
                pinned_bytes: eval.pinned_bytes,
            });
        }
    }

    Ok(plan)
}

/// Executes (or simulates when `dry_run = true`) a remediation request and appends journal rows.
pub fn execute_remediation(
    req: &RemediationRequest,
    platform: &dyn PlatformOps,
    db: Option<&Database>,
) -> Result<RemediationOutcome, String> {
    execute_remediation_with_dev(req, platform, db, &|_, meta| meta_dev(meta))
}

fn execute_remediation_with_dev<F>(
    req: &RemediationRequest,
    platform: &dyn PlatformOps,
    db: Option<&Database>,
    dev_of: &F,
) -> Result<RemediationOutcome, String>
where
    F: Fn(&Path, &fs::Metadata) -> u64,
{
    if req.action == RemediationAction::Delete && !req.confirm_permanent {
        return Err("permanent delete requires confirm_permanent = true".to_string());
    }

    let keepers = validate_request_operations(req)?;

    // Upfront DSM #recycle pre-check before mutating anything on disk.
    if req.action == RemediationAction::Recycle && !req.dry_run && !req.create_recycle_if_missing {
        for (op, keeper) in req.operations.iter().zip(keepers.iter()) {
            for raw_target in &op.target_paths {
                let clean_target = lexical_clean(Path::new(raw_target));
                if has_recycle_component(&clean_target) {
                    continue;
                }
                if let Ok(loc) =
                    resolve_recycle_location(&clean_target, &keeper.clean_path, &req.scan_root)
                    && loc.is_dsm_share
                    && !check_real_dir_if_exists(&loc.recycle_root)?
                {
                    return Err(format!(
                        "DSM Recycle Bin not enabled at {} (enable Recycle Bin in DSM Control Panel or set create_recycle_if_missing = true)",
                        loc.recycle_root.display()
                    ));
                }
            }
        }
    }

    let mut outcome = RemediationOutcome {
        dry_run: req.dry_run,
        succeeded: 0,
        failed: 0,
        apparent_bytes: 0,
        physical_freed_bytes: 0,
        results: Vec::new(),
    };
    let mut dry_reserved_dests = HashSet::new();

    for (op, keeper) in req.operations.iter().zip(keepers.iter()) {
        for raw_target in &op.target_paths {
            let clean_target = lexical_clean(Path::new(raw_target));
            let eval = evaluate_target(
                req,
                platform,
                &keeper.clean_path,
                &keeper.meta,
                keeper.virtual_entry.as_ref(),
                &clean_target,
                &mut dry_reserved_dests,
                dev_of,
            );

            if req.dry_run {
                let (succeeded, skipped, status, error, freed) = if eval.eligible {
                    outcome.succeeded += 1;
                    outcome.apparent_bytes =
                        outcome.apparent_bytes.saturating_add(eval.apparent_bytes);
                    outcome.physical_freed_bytes = outcome
                        .physical_freed_bytes
                        .saturating_add(eval.physical_freed_bytes);
                    (true, false, "dry_run", None, eval.physical_freed_bytes)
                } else {
                    (false, true, "skipped", eval.reason.clone(), 0)
                };

                record_journal(
                    db,
                    req.action,
                    true,
                    &op.group_id,
                    &op.keeper_path,
                    raw_target,
                    eval.dest_path.as_deref(),
                    eval.apparent_bytes,
                    freed,
                    status,
                    error.as_deref(),
                )?;

                outcome.results.push(ItemOutcome {
                    group_id: op.group_id.clone(),
                    keeper_path: op.keeper_path.clone(),
                    target_path: raw_target.clone(),
                    dest_path: eval.dest_path,
                    succeeded,
                    skipped,
                    apparent_bytes: eval.apparent_bytes,
                    physical_freed_bytes: freed,
                    error,
                });
                continue;
            }

            // Live execution path (`!req.dry_run`).
            if !eval.eligible {
                let status = if eval.is_skip { "skipped" } else { "failed" };
                if !eval.is_skip {
                    outcome.failed += 1;
                }
                record_journal(
                    db,
                    req.action,
                    false,
                    &op.group_id,
                    &op.keeper_path,
                    raw_target,
                    None,
                    eval.apparent_bytes,
                    0,
                    status,
                    eval.reason.as_deref(),
                )?;
                outcome.results.push(ItemOutcome {
                    group_id: op.group_id.clone(),
                    keeper_path: op.keeper_path.clone(),
                    target_path: raw_target.clone(),
                    dest_path: None,
                    succeeded: false,
                    skipped: eval.is_skip,
                    apparent_bytes: eval.apparent_bytes,
                    physical_freed_bytes: 0,
                    error: eval.reason,
                });
                continue;
            }

            let exec_res = execute_single_item(
                req,
                platform,
                &keeper.clean_path,
                keeper.virtual_entry.as_ref(),
                &clean_target,
                eval.is_dir,
            );

            match exec_res {
                Ok(dest_path) => {
                    outcome.succeeded += 1;
                    outcome.apparent_bytes =
                        outcome.apparent_bytes.saturating_add(eval.apparent_bytes);
                    outcome.physical_freed_bytes = outcome
                        .physical_freed_bytes
                        .saturating_add(eval.physical_freed_bytes);
                    record_journal(
                        db,
                        req.action,
                        false,
                        &op.group_id,
                        &op.keeper_path,
                        raw_target,
                        dest_path.as_deref(),
                        eval.apparent_bytes,
                        eval.physical_freed_bytes,
                        "succeeded",
                        None,
                    )?;
                    outcome.results.push(ItemOutcome {
                        group_id: op.group_id.clone(),
                        keeper_path: op.keeper_path.clone(),
                        target_path: raw_target.clone(),
                        dest_path,
                        succeeded: true,
                        skipped: false,
                        apparent_bytes: eval.apparent_bytes,
                        physical_freed_bytes: eval.physical_freed_bytes,
                        error: None,
                    });
                }
                Err(err) => {
                    outcome.failed += 1;
                    record_journal(
                        db,
                        req.action,
                        false,
                        &op.group_id,
                        &op.keeper_path,
                        raw_target,
                        None,
                        eval.apparent_bytes,
                        0,
                        "failed",
                        Some(&err),
                    )?;
                    outcome.results.push(ItemOutcome {
                        group_id: op.group_id.clone(),
                        keeper_path: op.keeper_path.clone(),
                        target_path: raw_target.clone(),
                        dest_path: None,
                        succeeded: false,
                        skipped: false,
                        apparent_bytes: eval.apparent_bytes,
                        physical_freed_bytes: 0,
                        error: Some(err),
                    });
                }
            }
        }
    }

    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
fn record_journal(
    db: Option<&Database>,
    action: RemediationAction,
    dry_run: bool,
    group_id: &str,
    keeper_path: &str,
    target_path: &str,
    dest_path: Option<&str>,
    logical_bytes: u64,
    physical_freed_bytes: u64,
    status: &str,
    error: Option<&str>,
) -> Result<(), String> {
    let Some(db) = db else {
        return Ok(());
    };
    let entry = JournalEntry {
        id: None,
        created_at: now_rfc3339(),
        action: action.as_str().to_string(),
        dry_run,
        group_id: group_id.to_string(),
        keeper_path: keeper_path.to_string(),
        target_path: target_path.to_string(),
        dest_path: dest_path.map(str::to_string),
        logical_bytes,
        physical_freed_bytes,
        status: status.to_string(),
        error: error.map(str::to_string),
    };
    db.append_journal(&entry)
        .map(|_| ())
        .map_err(|e| format!("failed to write remediation journal: {e}"))
}

pub(super) fn blake3_file(path: &Path) -> io::Result<blake3::Hash> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_BUF_SIZE];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

fn verify_file_pair_matches(keeper_file: &Path, target_file: &Path) -> Result<u64, String> {
    let k_meta = fs::symlink_metadata(keeper_file).map_err(|e| {
        format!(
            "keeper file unavailable before mutation ({}): {e}",
            keeper_file.display()
        )
    })?;
    if k_meta.file_type().is_symlink() || !k_meta.is_file() {
        return Err(format!(
            "keeper is not a regular file: {}",
            keeper_file.display()
        ));
    }
    let t_meta = fs::symlink_metadata(target_file).map_err(|e| {
        format!(
            "target file unavailable before mutation ({}): {e}",
            target_file.display()
        )
    })?;
    if t_meta.file_type().is_symlink() || !t_meta.is_file() {
        return Err(format!(
            "target is not a regular file: {}",
            target_file.display()
        ));
    }
    if k_meta.len() != t_meta.len() {
        return Err(format!(
            "size mismatch right before mutation ({} vs {})",
            keeper_file.display(),
            target_file.display()
        ));
    }
    let same_inode = meta_dev(&k_meta) == meta_dev(&t_meta)
        && meta_ino(&k_meta) == meta_ino(&t_meta)
        && meta_ino(&k_meta) != 0;
    if !same_inode {
        let k_hash = blake3_file(keeper_file)
            .map_err(|e| format!("failed reading keeper {}: {e}", keeper_file.display()))?;
        let t_hash = blake3_file(target_file)
            .map_err(|e| format!("failed reading target {}: {e}", target_file.display()))?;
        if k_hash != t_hash {
            return Err(format!(
                "content mismatch right before mutation ({} vs {})",
                keeper_file.display(),
                target_file.display()
            ));
        }
    }
    Ok(t_meta.len())
}

fn verify_folder_pair_matches(
    keeper_dir: &Path,
    target_dir: &Path,
    require_exact_cardinality: bool,
) -> Result<Vec<(PathBuf, u64)>, String> {
    let k_meta = fs::symlink_metadata(keeper_dir).map_err(|e| {
        format!(
            "keeper folder unavailable before mutation ({}): {e}",
            keeper_dir.display()
        )
    })?;
    if k_meta.file_type().is_symlink() || !k_meta.is_dir() {
        return Err(format!(
            "keeper is not a directory: {}",
            keeper_dir.display()
        ));
    }
    let t_meta = fs::symlink_metadata(target_dir).map_err(|e| {
        format!(
            "target folder unavailable before mutation ({}): {e}",
            target_dir.display()
        )
    })?;
    if t_meta.file_type().is_symlink() || !t_meta.is_dir() {
        return Err(format!(
            "target is not a directory: {}",
            target_dir.display()
        ));
    }

    let keeper_files = collect_dir_user_files(keeper_dir)?;
    let target_files = collect_dir_user_files(target_dir)?;
    if require_exact_cardinality && keeper_files.len() != target_files.len() {
        return Err("folder file count changed before mutation".to_string());
    }

    let mut pairs = Vec::with_capacity(target_files.len());
    for rel in target_files.keys() {
        if !keeper_files.contains_key(rel) {
            return Err(format!(
                "target file {} missing from keeper folder {}",
                rel.display(),
                keeper_dir.display()
            ));
        }
        let len = verify_file_pair_matches(&keeper_dir.join(rel), &target_dir.join(rel))?;
        pairs.push((rel.clone(), len));
    }
    Ok(pairs)
}

fn verify_virtual_keeper_and_target(
    _keeper_container: &Path,
    _entry_name: &str,
    _target_file: &Path,
) -> Result<(), String> {
    Err("virtual archive entry remediation is not supported".to_string())
}

fn execute_single_item(
    req: &RemediationRequest,
    platform: &dyn PlatformOps,
    clean_keeper: &Path,
    virtual_entry: Option<&(String, u64)>,
    clean_target: &Path,
    is_dir: bool,
) -> Result<Option<String>, String> {
    let keeper_is_virtual = virtual_entry.is_some();
    if has_symlink_ancestor(clean_keeper) {
        return Err(format!(
            "refusing keeper path with symlinked ancestor directory: {}",
            clean_keeper.display()
        ));
    }
    if has_symlink_ancestor(clean_target) {
        return Err(format!(
            "refusing target path with symlinked ancestor directory: {}",
            clean_target.display()
        ));
    }
    if req.action == RemediationAction::Delete {
        check_protected_root_target(clean_target, &req.scan_root, "delete")?;
    }
    if !is_dir {
        let len = if let Some((entry_name, _)) = virtual_entry {
            match req.action {
                RemediationAction::Hardlink => {
                    return Err("cannot hardlink against virtual archive entry keeper".to_string());
                }
                RemediationAction::Reflink => {
                    return Err("cannot reflink against virtual archive entry keeper".to_string());
                }
                RemediationAction::Delete | RemediationAction::Recycle => {
                    verify_virtual_keeper_and_target(clean_keeper, entry_name, clean_target)?;
                    0
                }
            }
        } else {
            let l = verify_file_pair_matches(clean_keeper, clean_target)?;
            if matches!(
                req.action,
                RemediationAction::Delete | RemediationAction::Recycle
            ) {
                let k_meta = fs::symlink_metadata(clean_keeper)
                    .map_err(|e| format!("failed to stat {}: {e}", clean_keeper.display()))?;
                let t_meta = fs::symlink_metadata(clean_target)
                    .map_err(|e| format!("failed to stat {}: {e}", clean_target.display()))?;
                let same_ino = meta_dev(&k_meta) == meta_dev(&t_meta)
                    && meta_ino(&k_meta) == meta_ino(&t_meta)
                    && meta_ino(&k_meta) != 0;
                if same_ino && (meta_nlink(&t_meta) <= 1 || meta_nlink(&k_meta) <= 1) {
                    return Err(format!(
                        "refusing to {}: target {} shares sole inode (nlink <= 1) with keeper {}",
                        req.action.as_str(),
                        clean_target.display(),
                        clean_keeper.display()
                    ));
                }
            }
            l
        };
        match req.action {
            RemediationAction::Recycle => {
                if req.product != crate::product::ProductKind::SynDirStat {
                    trash::delete(clean_target).map_err(|e| {
                        format!(
                            "failed to move {} to {}: {e}",
                            clean_target.display(),
                            req.product.profile().trash_label
                        )
                    })?;
                    Ok(Some(req.product.profile().trash_label))
                } else {
                    let dest = move_to_recycle(
                        clean_keeper,
                        clean_target,
                        &req.scan_root,
                        req.create_recycle_if_missing,
                        false,
                    )?;
                    Ok(Some(dest.to_string_lossy().into_owned()))
                }
            }
            RemediationAction::Delete => {
                fs::remove_file(clean_target)
                    .map_err(|e| format!("failed to remove {}: {e}", clean_target.display()))?;
                Ok(None)
            }
            RemediationAction::Hardlink => {
                if keeper_is_virtual {
                    return Err("cannot hardlink against virtual archive entry keeper".to_string());
                }
                atomic_replace_hardlink(clean_keeper, clean_target)?;
                Ok(None)
            }
            RemediationAction::Reflink => {
                if keeper_is_virtual {
                    return Err("cannot reflink against virtual archive entry keeper".to_string());
                }
                if len > 0 {
                    platform
                        .dedupe_extents(clean_keeper, clean_target, len)
                        .map_err(|e| {
                            format!(
                                "reflink failed ({} -> {}): {e}",
                                clean_keeper.display(),
                                clean_target.display()
                            )
                        })?;
                }
                Ok(None)
            }
        }
    } else {
        let require_exact = matches!(
            req.action,
            RemediationAction::Reflink | RemediationAction::Hardlink
        );
        let pairs = verify_folder_pair_matches(clean_keeper, clean_target, require_exact)?;
        match req.action {
            RemediationAction::Recycle => {
                if req.product != crate::product::ProductKind::SynDirStat {
                    trash::delete(clean_target).map_err(|e| {
                        format!(
                            "failed to move folder {} to {}: {e}",
                            clean_target.display(),
                            req.product.profile().trash_label
                        )
                    })?;
                    Ok(Some(req.product.profile().trash_label))
                } else {
                    let dest = move_to_recycle(
                        clean_keeper,
                        clean_target,
                        &req.scan_root,
                        req.create_recycle_if_missing,
                        true,
                    )?;
                    Ok(Some(dest.to_string_lossy().into_owned()))
                }
            }
            RemediationAction::Delete => {
                fs::remove_dir_all(clean_target).map_err(|e| {
                    format!("failed to remove folder {}: {e}", clean_target.display())
                })?;
                Ok(None)
            }
            RemediationAction::Hardlink => {
                for (rel, _) in pairs {
                    let k_file = clean_keeper.join(&rel);
                    let t_file = clean_target.join(&rel);
                    let k_meta = fs::symlink_metadata(&k_file)
                        .map_err(|e| format!("failed to stat {}: {e}", k_file.display()))?;
                    let t_meta = fs::symlink_metadata(&t_file)
                        .map_err(|e| format!("failed to stat {}: {e}", t_file.display()))?;
                    if meta_dev(&k_meta) == meta_dev(&t_meta)
                        && meta_ino(&k_meta) == meta_ino(&t_meta)
                        && meta_ino(&k_meta) != 0
                    {
                        continue;
                    }
                    atomic_replace_hardlink(&k_file, &t_file)?;
                }
                Ok(None)
            }
            RemediationAction::Reflink => {
                for (rel, len) in pairs {
                    if len == 0 {
                        continue;
                    }
                    let k_file = clean_keeper.join(&rel);
                    let t_file = clean_target.join(&rel);
                    platform
                        .dedupe_extents(&k_file, &t_file, len)
                        .map_err(|e| {
                            format!(
                                "folder reflink failed ({} -> {}): {e}",
                                k_file.display(),
                                t_file.display()
                            )
                        })?;
                }
                Ok(None)
            }
        }
    }
}

fn atomic_replace_hardlink(keeper_file: &Path, target_file: &Path) -> Result<(), String> {
    let parent = target_file
        .parent()
        .ok_or_else(|| format!("target has no parent directory: {}", target_file.display()))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".syndirstat-hl-{}-{seq}.tmp", std::process::id()));

    fs::hard_link(keeper_file, &tmp_path).map_err(|e| {
        format!(
            "failed to create hardlink {} -> {}: {e}",
            keeper_file.display(),
            tmp_path.display()
        )
    })?;

    if let Err(e) = fs::rename(&tmp_path, target_file) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to replace {} with hardlink: {e}",
            target_file.display()
        ));
    }
    Ok(())
}

mod collector;
mod recycle;
#[cfg(test)]
mod tests;

pub use collector::{
    CollectorAction, CollectorItemResult, CollectorOutcome, remediate_collector_paths,
};
use recycle::{check_real_dir_if_exists, move_to_recycle};
#[cfg(test)]
use recycle::{copy_verify_remove_dir, copy_verify_remove_dir_with_hook};
