use std::collections::HashMap;
use std::path::Path;

use crate::models::{BloatCategory, BloatEntry, BloatReport};
use crate::product::ProductKind;
use crate::tree::{NodeId, ScanTree};

const MAX_BLOAT_PATHS_PER_CATEGORY: usize = 32;

pub fn reclaim_safety_for_category(category: BloatCategory) -> &'static str {
    match category {
        BloatCategory::DeveloperData | BloatCategory::PackageCaches | BloatCategory::RecycleBin => {
            "safe"
        }
        BloatCategory::SystemCaches
        | BloatCategory::Docker
        | BloatCategory::Snapshots
        | BloatCategory::SynologyDrive
        | BloatCategory::SynoMetadata => "inspect_only",
    }
}

fn normalize_bloat_path(full_path: &Path) -> String {
    let raw = full_path.to_string_lossy();
    let stripped = crate::platform::strip_extended_win_path_str(&raw);
    let mut norm = stripped.replace('\\', "/").to_ascii_lowercase();
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    if let Some(rest) = norm.strip_prefix("/system/volumes/data") {
        if rest.is_empty() {
            return "/".to_string();
        }
        if rest.starts_with('/') {
            return rest.to_string();
        }
    }
    norm
}

pub fn is_traversable_system_cache_root(product: ProductKind, full_path: &Path) -> bool {
    let norm = normalize_bloat_path(full_path);
    match product {
        ProductKind::FinderStat => norm.ends_with("/library/caches") || norm.ends_with("/.cache"),
        ProductKind::LinDirStat => norm == "/var/cache" || norm.ends_with("/.cache"),
        ProductKind::DirStat | ProductKind::SynDirStat => false,
    }
}

fn is_common_dev_cache_dir(dir_name: &str, case_insensitive: bool) -> bool {
    const NAMES: &[&str] = &[
        "node_modules",
        ".pytest_cache",
        "__pycache__",
        ".mypy_cache",
        ".ruff_cache",
    ];
    NAMES.iter().any(|&want| {
        if case_insensitive {
            dir_name.eq_ignore_ascii_case(want)
        } else {
            dir_name == want
        }
    })
}

fn is_common_unix_package_cache_path(norm: &str) -> bool {
    norm.ends_with("/.cargo/registry")
        || norm.ends_with("/.cargo/git")
        || norm.ends_with("/.gradle/caches")
        || norm.ends_with("/.gradle/wrapper/dists")
        || norm.ends_with("/.m2/repository")
        || norm.ends_with("/.npm")
        || norm.ends_with("/.pnpm-store")
        || norm.ends_with("/.yarn/cache")
        || norm.ends_with("/go/pkg/mod")
        || norm.ends_with("/.cache/pip")
        || norm.ends_with("/.cache/uv")
        || norm.ends_with("/.cache/yarn")
        || norm.ends_with("/.cache/go-build")
        || norm.ends_with("/.cache/ms-playwright")
        || norm.ends_with("/.cache/pnpm")
}

fn dir_has_direct_child(
    tree: &ScanTree,
    dir_id: NodeId,
    names: &[&str],
    case_insensitive: bool,
) -> bool {
    for &cid in tree.children(dir_id) {
        let cname = tree.name_lossy(cid);
        if names.iter().any(|&want| {
            if case_insensitive {
                cname.eq_ignore_ascii_case(want)
            } else {
                cname.as_ref() == want
            }
        }) {
            return true;
        }
    }
    false
}

/// Tree-aware Space Radar classifier using O(deg) in-memory `ScanTree` sibling/child
/// checks (zero extra disk syscalls) to match context-dependent developer build outputs
/// safely without false positives.
pub fn classify_space_category_in_tree(
    product: ProductKind,
    tree: &ScanTree,
    id: NodeId,
    parent_id: Option<NodeId>,
    dir_name: &str,
    full_path: &Path,
) -> Option<BloatCategory> {
    if let Some(cat) = classify_space_category(product, dir_name, full_path) {
        return Some(cat);
    }
    if product == ProductKind::SynDirStat {
        return None;
    }

    let ci = product == ProductKind::DirStat;
    let name_eq = |want: &str| {
        if ci {
            dir_name.eq_ignore_ascii_case(want)
        } else {
            dir_name == want
        }
    };

    if name_eq("target") {
        let has_cargo_parent =
            parent_id.is_some_and(|p| dir_has_direct_child(tree, p, &["Cargo.toml"], ci));
        let has_cargo_marker =
            dir_has_direct_child(tree, id, &["CACHEDIR.TAG", ".rustc_info.json"], ci);
        if has_cargo_parent || has_cargo_marker {
            return Some(BloatCategory::DeveloperData);
        }
        return None;
    }

    if name_eq(".venv") || name_eq("venv") {
        if dir_has_direct_child(tree, id, &["pyvenv.cfg"], ci) {
            return Some(BloatCategory::DeveloperData);
        }
        return None;
    }

    if name_eq(".next")
        || name_eq(".nuxt")
        || name_eq(".turbo")
        || name_eq(".vite")
        || name_eq(".parcel-cache")
    {
        if parent_id.is_some_and(|p| dir_has_direct_child(tree, p, &["package.json"], ci)) {
            return Some(BloatCategory::DeveloperData);
        }
        return None;
    }

    if name_eq("Pods") {
        if parent_id.is_some_and(|p| dir_has_direct_child(tree, p, &["Podfile"], ci)) {
            return Some(BloatCategory::DeveloperData);
        }
        return None;
    }

    if name_eq("build") || name_eq(".dart_tool") {
        if parent_id.is_some_and(|p| {
            dir_has_direct_child(
                tree,
                p,
                &["pubspec.yaml", "build.gradle", "build.gradle.kts"],
                ci,
            )
        }) {
            return Some(BloatCategory::DeveloperData);
        }
        return None;
    }

    None
}

pub fn classify_space_category(
    product: ProductKind,
    dir_name: &str,
    full_path: &Path,
) -> Option<BloatCategory> {
    match product {
        ProductKind::SynDirStat => classify_bloat_dir(dir_name),
        ProductKind::LinDirStat => {
            if is_common_dev_cache_dir(dir_name, false) {
                return Some(BloatCategory::DeveloperData);
            }
            let norm = normalize_bloat_path(full_path);
            if norm.ends_with("/.local/share/trash")
                || dir_name.starts_with(".Trash-")
                || norm == "/.trash"
            {
                return Some(BloatCategory::RecycleBin);
            }
            if norm == "/var/lib/docker"
                || norm == "/var/lib/containers"
                || norm == "/var/lib/containerd"
                || norm.ends_with("/.local/share/containers")
                || norm.ends_with("/.docker")
            {
                return Some(BloatCategory::Docker);
            }
            if dir_name == ".snapshots"
                || norm == "/timeshift"
                || norm.ends_with("/timeshift/snapshots")
            {
                return Some(BloatCategory::Snapshots);
            }
            if is_common_unix_package_cache_path(&norm)
                || norm == "/var/cache/apt"
                || norm == "/var/cache/pacman"
                || norm == "/var/cache/dnf"
                || norm == "/var/cache/yum"
                || norm == "/var/cache/zypper"
                || norm == "/var/cache/apk"
                || norm == "/var/lib/snapd/cache"
            {
                return Some(BloatCategory::PackageCaches);
            }
            if norm == "/var/cache" || norm == "/var/log/journal" || norm.ends_with("/.cache") {
                return Some(BloatCategory::SystemCaches);
            }
            None
        }
        ProductKind::FinderStat => {
            if is_common_dev_cache_dir(dir_name, false) {
                return Some(BloatCategory::DeveloperData);
            }
            let norm = normalize_bloat_path(full_path);
            if dir_name == ".Trash" || dir_name == ".Trashes" {
                return Some(BloatCategory::RecycleBin);
            }
            if norm.ends_with("/library/developer/xcode/deriveddata")
                || norm.ends_with("/library/developer/coresimulator")
                || norm.ends_with("/library/developer/coresimulator/caches")
                || norm.ends_with("/library/developer/xcode/ios devicesupport")
                || norm.ends_with("/library/developer/xcode/watchos devicesupport")
                || norm.ends_with("/library/developer/xcode/tvos devicesupport")
                || norm.ends_with("/library/developer/xcode/visionos devicesupport")
                || norm.ends_with("/library/developer/xcode/macos devicesupport")
                || norm.ends_with("/library/developer/xcode/archives")
                || norm.ends_with("/library/developer/xcode/userdata/previews")
                || norm.ends_with("/library/developer/xcode/products")
                || norm.ends_with("/library/developer/xcode/documentationcache")
            {
                return Some(BloatCategory::DeveloperData);
            }
            if is_common_unix_package_cache_path(&norm)
                || norm.ends_with("/library/caches/homebrew")
                || norm.ends_with("/library/pnpm/store")
                || norm.ends_with("/library/caches/yarn")
                || norm.ends_with("/library/caches/pip")
                || norm.ends_with("/library/caches/uv")
                || norm.ends_with("/library/caches/cocoapods")
                || norm.ends_with("/library/caches/go-build")
                || norm.ends_with("/library/caches/ms-playwright")
            {
                return Some(BloatCategory::PackageCaches);
            }
            if norm.ends_with("/library/caches") || norm.ends_with("/.cache") {
                return Some(BloatCategory::SystemCaches);
            }
            if norm.ends_with("/library/containers/com.docker.docker")
                || norm.ends_with("/library/group containers/huaq24hbr6.dev.orbstack")
                || norm.ends_with("/library/group containers/group.com.docker")
                || norm.ends_with("/.orbstack")
                || norm.ends_with("/.colima")
                || norm.ends_with("/.lima")
                || norm.ends_with("/.rd")
                || norm.ends_with("/library/application support/rancher-desktop")
                || norm.ends_with("/.local/share/containers")
                || norm.ends_with("/.docker")
            {
                return Some(BloatCategory::Docker);
            }
            if dir_name == ".MobileBackups"
                || dir_name == ".MobileBackups.trash"
                || dir_name == ".timemachine"
            {
                return Some(BloatCategory::Snapshots);
            }
            None
        }
        ProductKind::DirStat => {
            if is_common_dev_cache_dir(dir_name, true) {
                return Some(BloatCategory::DeveloperData);
            }
            let norm = normalize_bloat_path(full_path);
            if norm.ends_with("/$recycle.bin") || norm.ends_with("/recycler") {
                return Some(BloatCategory::RecycleBin);
            }
            if norm.ends_with("/appdata/local/temp")
                || norm.ends_with("/windows/temp")
                || norm.ends_with("/appdata/local/crashdumps")
                || norm.ends_with("/appdata/local/microsoft/windows/inetcache")
            {
                return Some(BloatCategory::SystemCaches);
            }
            if norm.ends_with("/appdata/local/docker")
                || norm.ends_with("/programdata/docker")
                || norm.ends_with("/programdata/dockerdesktop")
                || dir_name.eq_ignore_ascii_case("dockerdesktopwsl")
            {
                return Some(BloatCategory::Docker);
            }
            if norm.ends_with("/.cargo/registry")
                || norm.ends_with("/.cargo/git")
                || norm.ends_with("/.gradle/caches")
                || norm.ends_with("/.gradle/wrapper/dists")
                || norm.ends_with("/.m2/repository")
                || norm.ends_with("/go/pkg/mod")
                || norm.ends_with("/appdata/local/npm-cache")
                || norm.ends_with("/appdata/roaming/npm-cache")
                || norm.ends_with("/appdata/local/pnpm/store")
                || norm.ends_with("/appdata/local/yarn/cache")
                || norm.ends_with("/appdata/local/uv/cache")
                || norm.ends_with("/appdata/local/go-build")
                || norm.ends_with("/appdata/local/nuget/v3-cache")
                || norm.ends_with("/appdata/local/ms-playwright")
                || norm.ends_with("/appdata/local/pip/cache")
                || norm.ends_with("/windows/softwaredistribution/download")
                || norm.ends_with("/windows.old")
            {
                return Some(BloatCategory::PackageCaches);
            }
            None
        }
    }
}

pub fn classify_bloat_dir(name: &str) -> Option<BloatCategory> {
    match name {
        "@synologydrive" | "@cloudstation" => Some(BloatCategory::SynologyDrive),
        "#recycle" => Some(BloatCategory::RecycleBin),
        "@eaDir" | "@syno_ea" => Some(BloatCategory::SynoMetadata),
        "@docker" | "@ContainerManager" => Some(BloatCategory::Docker),
        "#snapshot" | "@sharesnap" => Some(BloatCategory::Snapshots),
        _ => None,
    }
}

pub fn is_known_dsm_internal_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "@eadir"
            | "@syno_ea"
            | "@docker"
            | "@containermanager"
            | "@synologydrive"
            | "@cloudstation"
            | "@appstore"
            | "@appdata"
            | "@database"
            | "@sharesnap"
            | "@tmp"
            | "@activebackup"
            | "@iscsi"
    )
}

pub fn is_dsm_system_or_bloat_dir(name: &str) -> bool {
    is_known_dsm_internal_dir(name) || name == "#recycle" || name == "#snapshot"
}

#[derive(Debug, Default)]
struct CategoryAcc {
    logical_bytes: u64,
    allocated_bytes: u64,
    file_count: u64,
    paths: Vec<(u64, u64, String)>,
}

#[derive(Debug, Default)]
pub(crate) struct BloatAccumulator {
    categories: HashMap<BloatCategory, CategoryAcc>,
}

impl BloatAccumulator {
    pub fn record_dir_root(
        &mut self,
        cat: BloatCategory,
        path: String,
        logical: u64,
        allocated: u64,
        files: u64,
    ) {
        let entry = self.categories.entry(cat).or_default();
        entry.logical_bytes = entry.logical_bytes.saturating_add(logical);
        entry.allocated_bytes = entry.allocated_bytes.saturating_add(allocated);
        entry.file_count = entry.file_count.saturating_add(files);
        entry.paths.push((allocated, logical, path));
    }

    pub fn finish(self, stale_bytes: u64, stale_files: u64, stale_access_days: u32) -> BloatReport {
        let mut entries = Vec::with_capacity(self.categories.len());
        for (category, mut acc) in self.categories {
            acc.paths.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            acc.paths.truncate(MAX_BLOAT_PATHS_PER_CATEGORY);
            let paths = acc.paths.into_iter().map(|(_, _, p)| p).collect();
            entries.push(BloatEntry {
                category,
                logical_bytes: acc.logical_bytes,
                allocated_bytes: acc.allocated_bytes,
                file_count: acc.file_count,
                paths,
                reclaim_safety: reclaim_safety_for_category(category).to_string(),
            });
        }
        entries.sort_by(|a, b| {
            b.allocated_bytes
                .cmp(&a.allocated_bytes)
                .then_with(|| b.logical_bytes.cmp(&a.logical_bytes))
                .then_with(|| a.category.cmp(&b.category))
        });

        BloatReport {
            entries,
            stale_bytes,
            stale_files,
            stale_access_days,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_all_five_bloat_categories() {
        assert_eq!(
            classify_bloat_dir("@synologydrive"),
            Some(BloatCategory::SynologyDrive)
        );
        assert_eq!(
            classify_bloat_dir("#recycle"),
            Some(BloatCategory::RecycleBin)
        );
        assert_eq!(
            classify_bloat_dir("@eaDir"),
            Some(BloatCategory::SynoMetadata)
        );
        assert_eq!(
            classify_bloat_dir("@syno_ea"),
            Some(BloatCategory::SynoMetadata)
        );
        assert_eq!(classify_bloat_dir("@docker"), Some(BloatCategory::Docker));
        assert_eq!(
            classify_bloat_dir("#snapshot"),
            Some(BloatCategory::Snapshots)
        );
        assert_eq!(
            classify_bloat_dir("@sharesnap"),
            Some(BloatCategory::Snapshots)
        );
        assert_eq!(classify_bloat_dir("photos"), None);
    }

    #[test]
    fn identifies_dsm_system_and_bloat_dirs() {
        assert!(is_dsm_system_or_bloat_dir("@appstore"));
        assert!(is_dsm_system_or_bloat_dir("@synologydrive"));
        assert!(is_dsm_system_or_bloat_dir("#recycle"));
        assert!(is_dsm_system_or_bloat_dir("#snapshot"));
        assert!(!is_dsm_system_or_bloat_dir("media"));
    }

    #[test]
    fn bloat_classifies_macos_linux_and_synology_categories() {
        assert_eq!(
            classify_space_category(
                ProductKind::SynDirStat,
                "@eaDir",
                Path::new("/volume1/photos/@eaDir")
            ),
            Some(BloatCategory::SynoMetadata)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::LinDirStat,
                "Trash",
                Path::new("/home/u/.local/share/Trash")
            ),
            Some(BloatCategory::RecycleBin)
        );
        assert_eq!(
            classify_space_category(ProductKind::LinDirStat, "cache", Path::new("/var/cache")),
            Some(BloatCategory::SystemCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::LinDirStat,
                "docker",
                Path::new("/var/lib/docker")
            ),
            Some(BloatCategory::Docker)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                ".Trash",
                Path::new("/Users/u/.Trash")
            ),
            Some(BloatCategory::RecycleBin)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "Caches",
                Path::new("/Users/u/Library/Caches")
            ),
            Some(BloatCategory::SystemCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "DerivedData",
                Path::new("/Users/u/Library/Developer/Xcode/DerivedData")
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "Documents",
                Path::new("/Users/u/Documents")
            ),
            None
        );
    }

    #[test]
    fn bloat_avoids_false_positives_on_user_directories_and_matches_windows_anchored_paths() {
        // User directories must never be misclassified as bloat.
        for (prod, name, path) in [
            (
                ProductKind::LinDirStat,
                "journal",
                "/home/u/Documents/journal",
            ),
            (ProductKind::LinDirStat, "cache", "/home/u/work/src/cache"),
            (ProductKind::LinDirStat, "Trash", "/home/u/Music/Trash"),
            (ProductKind::LinDirStat, "snap", "/home/u/snap"),
            (ProductKind::LinDirStat, "docker", "/home/u/repos/docker"),
            (ProductKind::FinderStat, "docker", "/Users/u/code/docker"),
            (
                ProductKind::FinderStat,
                "DerivedData",
                "/Users/u/work/DerivedData",
            ),
            (ProductKind::DirStat, "temp", r"C:\Projects\app\temp"),
            (ProductKind::DirStat, "cache", r"C:\Projects\app\src\cache"),
            (ProductKind::DirStat, "docker", r"C:\Users\u\repos\docker"),
        ] {
            assert_eq!(
                classify_space_category(prod, name, Path::new(path)),
                None,
                "unexpected bloat classification for {path}"
            );
        }

        // Anchored Linux/macOS/Windows paths must classify accurately.
        assert_eq!(
            classify_space_category(
                ProductKind::LinDirStat,
                "journal",
                Path::new("/var/log/journal")
            ),
            Some(BloatCategory::SystemCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::LinDirStat,
                ".cache",
                Path::new("/home/u/.cache")
            ),
            Some(BloatCategory::SystemCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::DirStat,
                "Temp",
                Path::new(r"C:\Users\u\AppData\Local\Temp")
            ),
            Some(BloatCategory::SystemCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::DirStat,
                "$Recycle.Bin",
                Path::new(r"C:\$Recycle.Bin")
            ),
            Some(BloatCategory::RecycleBin)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::DirStat,
                "Windows.old",
                Path::new(r"C:\Windows.old")
            ),
            Some(BloatCategory::PackageCaches)
        );

        // Known DSM internals must NOT match npm @types packages.
        assert!(is_known_dsm_internal_dir("@eaDir"));
        assert!(is_known_dsm_internal_dir("@docker"));
        assert!(is_known_dsm_internal_dir("@cloudstation"));
        assert!(is_known_dsm_internal_dir("@ContainerManager"));
        assert!(!is_known_dsm_internal_dir("@types"));
        assert!(!is_known_dsm_internal_dir("@babel"));
    }

    #[test]
    fn space_radar_p0_rules_dangerous_removals_firmlinks_and_reclaim_safety() {
        // Dangerous paths MUST NOT be classified as reclaimable bloat.
        for (prod, name, path) in [
            (ProductKind::FinderStat, "homebrew", "/opt/homebrew"),
            (ProductKind::FinderStat, "homebrew", "/usr/local/homebrew"),
            (ProductKind::FinderStat, ".cargo", "/Users/u/.cargo"),
            (ProductKind::FinderStat, ".gradle", "/Users/u/.gradle"),
            (ProductKind::FinderStat, ".m2", "/Users/u/.m2"),
            (
                ProductKind::FinderStat,
                "com.docker.docker",
                "/Users/u/work/com.docker.docker",
            ),
            (ProductKind::LinDirStat, "flatpak", "/var/lib/flatpak"),
            (
                ProductKind::LinDirStat,
                "flatpak",
                "/home/u/.local/share/flatpak",
            ),
            (ProductKind::LinDirStat, "snapd", "/var/lib/snapd"),
            (ProductKind::DirStat, "Installer", r"C:\Windows\Installer"),
            (ProductKind::DirStat, ".cargo", r"C:\Users\u\.cargo"),
            (ProductKind::DirStat, ".gradle", r"C:\Users\u\.gradle"),
            (ProductKind::DirStat, ".m2", r"C:\Users\u\.m2"),
            (
                ProductKind::DirStat,
                "SoftwareDistribution",
                r"C:\Windows\SoftwareDistribution",
            ),
        ] {
            assert_eq!(
                classify_space_category(prod, name, Path::new(path)),
                None,
                "dangerous path should not be classified: {path}"
            );
        }

        // macOS /System/Volumes/Data firmlink prefix stripping + expanded Xcode/Docker/PackageCaches.
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "Homebrew",
                Path::new("/System/Volumes/Data/Users/u/Library/Caches/Homebrew")
            ),
            Some(BloatCategory::PackageCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "com.docker.docker",
                Path::new("/System/Volumes/Data/Users/u/Library/Containers/com.docker.docker")
            ),
            Some(BloatCategory::Docker)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "HUAQ24HBR6.dev.orbstack",
                Path::new("/Users/u/Library/Group Containers/HUAQ24HBR6.dev.orbstack")
            ),
            Some(BloatCategory::Docker)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "visionOS DeviceSupport",
                Path::new("/Users/u/Library/Developer/Xcode/visionOS DeviceSupport")
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::FinderStat,
                "Previews",
                Path::new("/Users/u/Library/Developer/Xcode/UserData/Previews")
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::LinDirStat,
                "node_modules",
                Path::new("/home/u/app/node_modules")
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category(ProductKind::LinDirStat, "dnf", Path::new("/var/cache/dnf")),
            Some(BloatCategory::PackageCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::DirStat,
                "Download",
                Path::new(r"C:\Windows\SoftwareDistribution\Download")
            ),
            Some(BloatCategory::PackageCaches)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::SynDirStat,
                "@cloudstation",
                Path::new("/volume1/@cloudstation")
            ),
            Some(BloatCategory::SynologyDrive)
        );
        assert_eq!(
            classify_space_category(
                ProductKind::SynDirStat,
                "@ContainerManager",
                Path::new("/volume1/@ContainerManager")
            ),
            Some(BloatCategory::Docker)
        );

        assert_eq!(
            reclaim_safety_for_category(BloatCategory::DeveloperData),
            "safe"
        );
        assert_eq!(
            reclaim_safety_for_category(BloatCategory::PackageCaches),
            "safe"
        );
        assert_eq!(
            reclaim_safety_for_category(BloatCategory::RecycleBin),
            "safe"
        );
        assert_eq!(
            reclaim_safety_for_category(BloatCategory::SystemCaches),
            "inspect_only"
        );
        assert_eq!(
            reclaim_safety_for_category(BloatCategory::Docker),
            "inspect_only"
        );
        assert_eq!(
            reclaim_safety_for_category(BloatCategory::Snapshots),
            "inspect_only"
        );
        assert_eq!(
            reclaim_safety_for_category(BloatCategory::SynologyDrive),
            "inspect_only"
        );
        assert_eq!(
            reclaim_safety_for_category(BloatCategory::SynoMetadata),
            "inspect_only"
        );
    }

    #[test]
    fn classify_space_category_in_tree_verifies_project_markers() {
        use crate::tree::{ArenaNode, ScanTreeBuilder};

        let mut b = ScanTreeBuilder::default();
        let push = |b: &mut ScanTreeBuilder, parent: NodeId, name: &str, is_dir: bool| -> NodeId {
            let id = NodeId(b.nodes.len() as u32);
            let (off, len) = b.push_name(name.as_bytes());
            b.nodes.push(ArenaNode::new(
                is_dir,
                0,
                0,
                0,
                0,
                0,
                u16::MAX,
                off,
                len,
                parent,
                false,
                false,
                false,
                false,
            ));
            id
        };

        let root = push(&mut b, NodeId::NONE, "work", true);
        let rust_proj = push(&mut b, root, "rust_proj", true);
        let _cargo_toml = push(&mut b, rust_proj, "Cargo.toml", false);
        let rust_target = push(&mut b, rust_proj, "target", true);

        let plain_dir = push(&mut b, root, "plain", true);
        let plain_target = push(&mut b, plain_dir, "target", true);
        let plain_build = push(&mut b, plain_dir, "build", true);
        let plain_venv = push(&mut b, plain_dir, ".venv", true);

        let py_proj = push(&mut b, root, "py_proj", true);
        let py_venv = push(&mut b, py_proj, ".venv", true);
        let _pyvenv_cfg = push(&mut b, py_venv, "pyvenv.cfg", false);

        let web_proj = push(&mut b, root, "web", true);
        let _pkg_json = push(&mut b, web_proj, "package.json", false);
        let next_dir = push(&mut b, web_proj, ".next", true);

        let ios_proj = push(&mut b, root, "ios", true);
        let _podfile = push(&mut b, ios_proj, "Podfile", false);
        let pods_dir = push(&mut b, ios_proj, "Pods", true);

        let flutter_proj = push(&mut b, root, "flutter", true);
        let _pubspec = push(&mut b, flutter_proj, "pubspec.yaml", false);
        let flutter_build = push(&mut b, flutter_proj, "build", true);

        let tree = b.finish();

        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::FinderStat,
                &tree,
                rust_target,
                Some(rust_proj),
                "target",
                Path::new("/work/rust_proj/target"),
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::FinderStat,
                &tree,
                plain_target,
                Some(plain_dir),
                "target",
                Path::new("/work/plain/target"),
            ),
            None
        );
        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::FinderStat,
                &tree,
                plain_build,
                Some(plain_dir),
                "build",
                Path::new("/work/plain/build"),
            ),
            None
        );
        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::FinderStat,
                &tree,
                plain_venv,
                Some(plain_dir),
                ".venv",
                Path::new("/work/plain/.venv"),
            ),
            None
        );
        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::FinderStat,
                &tree,
                py_venv,
                Some(py_proj),
                ".venv",
                Path::new("/work/py_proj/.venv"),
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::LinDirStat,
                &tree,
                next_dir,
                Some(web_proj),
                ".next",
                Path::new("/work/web/.next"),
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::FinderStat,
                &tree,
                pods_dir,
                Some(ios_proj),
                "Pods",
                Path::new("/work/ios/Pods"),
            ),
            Some(BloatCategory::DeveloperData)
        );
        assert_eq!(
            classify_space_category_in_tree(
                ProductKind::DirStat,
                &tree,
                flutter_build,
                Some(flutter_proj),
                "build",
                Path::new(r"C:\work\flutter\build"),
            ),
            Some(BloatCategory::DeveloperData)
        );
    }
}
