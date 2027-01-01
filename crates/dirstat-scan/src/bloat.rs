use std::collections::HashMap;
use std::path::Path;

use crate::models::{BloatCategory, BloatEntry, BloatReport};
use crate::product::ProductKind;

const MAX_BLOAT_PATHS_PER_CATEGORY: usize = 32;

fn normalize_bloat_path(full_path: &Path) -> String {
    let raw = full_path.to_string_lossy();
    let stripped = crate::platform::strip_extended_win_path_str(&raw);
    let mut norm = stripped.replace('\\', "/").to_ascii_lowercase();
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    norm
}

pub fn classify_space_category(
    product: ProductKind,
    dir_name: &str,
    full_path: &Path,
) -> Option<BloatCategory> {
    match product {
        ProductKind::SynDirStat => classify_bloat_dir(dir_name),
        ProductKind::LinDirStat => {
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
            if norm == "/var/cache" || norm == "/var/log/journal" || norm.ends_with("/.cache") {
                return Some(BloatCategory::SystemCaches);
            }
            if norm == "/var/lib/flatpak"
                || norm.ends_with("/.local/share/flatpak")
                || norm == "/var/lib/snapd"
                || norm == "/var/lib/snapd/cache"
                || norm == "/var/cache/apt"
                || norm == "/var/cache/pacman"
                || dir_name == "node_modules"
            {
                return Some(BloatCategory::PackageCaches);
            }
            None
        }
        ProductKind::FinderStat => {
            let norm = normalize_bloat_path(full_path);
            if dir_name == ".Trash" || dir_name == ".Trashes" {
                return Some(BloatCategory::RecycleBin);
            }
            if norm.ends_with("/library/developer/xcode/deriveddata")
                || norm.ends_with("/library/developer/coresimulator")
                || norm.ends_with("/library/developer/xcode/ios devicesupport")
                || norm.ends_with("/library/developer/xcode/watchos devicesupport")
                || norm.ends_with("/library/developer/xcode/archives")
            {
                return Some(BloatCategory::DeveloperData);
            }
            if norm.ends_with("/library/caches/homebrew")
                || norm == "/opt/homebrew"
                || norm == "/usr/local/homebrew"
                || dir_name == "node_modules"
                || norm.ends_with("/.cargo/registry")
            {
                return Some(BloatCategory::PackageCaches);
            }
            if norm.ends_with("/library/caches") {
                return Some(BloatCategory::SystemCaches);
            }
            if norm.ends_with("/library/containers/com.docker.docker")
                || dir_name == "com.docker.docker"
                || norm.ends_with("/.orbstack")
                || norm.ends_with("/.colima")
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
            if dir_name.eq_ignore_ascii_case("node_modules")
                || norm.ends_with("/.cargo")
                || norm.ends_with("/.nuget")
                || norm.ends_with("/.gradle")
                || norm.ends_with("/.m2")
            {
                return Some(BloatCategory::DeveloperData);
            }
            if norm.ends_with("/appdata/local/docker")
                || norm.ends_with("/programdata/docker")
                || norm.ends_with("/programdata/dockerdesktop")
                || dir_name.eq_ignore_ascii_case("dockerdesktopwsl")
            {
                return Some(BloatCategory::Docker);
            }
            if norm.ends_with("/windows.old")
                || norm.ends_with("/windows/softwaredistribution")
                || norm.ends_with("/windows/installer")
                || norm.ends_with("/appdata/local/pip/cache")
                || norm.ends_with("/appdata/local/npm-cache")
            {
                return Some(BloatCategory::PackageCaches);
            }
            None
        }
    }
}

pub fn classify_bloat_dir(name: &str) -> Option<BloatCategory> {
    match name {
        "@synologydrive" => Some(BloatCategory::SynologyDrive),
        "#recycle" => Some(BloatCategory::RecycleBin),
        "@eaDir" | "@syno_ea" => Some(BloatCategory::SynoMetadata),
        "@docker" => Some(BloatCategory::Docker),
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
            | "@synologydrive"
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
        assert!(!is_known_dsm_internal_dir("@types"));
        assert!(!is_known_dsm_internal_dir("@babel"));
    }
}
