use std::collections::HashMap;
use std::path::Path;

use crate::models::{BloatCategory, BloatEntry, BloatReport};
use crate::product::ProductKind;

const MAX_BLOAT_PATHS_PER_CATEGORY: usize = 32;

pub fn classify_space_category(
    product: ProductKind,
    dir_name: &str,
    full_path: &Path,
) -> Option<BloatCategory> {
    match product {
        ProductKind::SynDirStat => classify_bloat_dir(dir_name),
        ProductKind::LinDirStat => {
            let path_str = full_path.to_string_lossy();
            if dir_name == "Trash"
                || dir_name.starts_with(".Trash-")
                || path_str.contains("/.local/share/Trash")
            {
                return Some(BloatCategory::RecycleBin);
            }
            if dir_name == "docker"
                || dir_name == "podman"
                || dir_name == "containerd"
                || path_str.contains("/var/lib/docker")
                || path_str.contains("/var/lib/containers")
            {
                return Some(BloatCategory::Docker);
            }
            if dir_name == ".snapshots" || dir_name == "timeshift" {
                return Some(BloatCategory::Snapshots);
            }
            if dir_name == ".cache"
                || dir_name == "cache"
                || dir_name == "journal"
                || path_str.starts_with("/var/cache")
                || path_str.starts_with("/var/log/journal")
            {
                return Some(BloatCategory::SystemCaches);
            }
            if dir_name == "flatpak" || dir_name == "snap" || dir_name == "node_modules" {
                return Some(BloatCategory::PackageCaches);
            }
            None
        }
        ProductKind::FinderStat => {
            let path_str = full_path.to_string_lossy();
            if dir_name == ".Trash" || dir_name == ".Trashes" {
                return Some(BloatCategory::RecycleBin);
            }
            if dir_name == "DerivedData"
                || dir_name == "CoreSimulator"
                || dir_name == "iOS DeviceSupport"
                || (dir_name == "Archives" && path_str.contains("/Xcode/"))
            {
                return Some(BloatCategory::DeveloperData);
            }
            if dir_name == "Caches" && path_str.contains("/Library/") {
                return Some(BloatCategory::SystemCaches);
            }
            if dir_name == "com.docker.docker"
                || dir_name == ".orbstack"
                || dir_name == ".colima"
                || dir_name == "docker"
            {
                return Some(BloatCategory::Docker);
            }
            if dir_name == "Homebrew"
                || dir_name == "node_modules"
                || (dir_name == "Caches" && path_str.contains("Homebrew"))
            {
                return Some(BloatCategory::PackageCaches);
            }
            if dir_name == ".MobileBackups" || dir_name == ".MobileBackups.trash" {
                return Some(BloatCategory::Snapshots);
            }
            None
        }
        ProductKind::DirStat => {
            let lower = dir_name.to_ascii_lowercase();
            let path_lower = full_path.to_string_lossy().to_ascii_lowercase();
            if lower == "$recycle.bin" || lower == "recycler" {
                return Some(BloatCategory::RecycleBin);
            }
            if lower == "temp"
                || lower == "tmp"
                || lower == "cache"
                || lower == "caches"
                || lower == "crashdumps"
                || path_lower.contains("\\appdata\\local\\temp")
            {
                return Some(BloatCategory::SystemCaches);
            }
            if lower == "node_modules"
                || lower == ".cargo"
                || lower == ".nuget"
                || lower == "deriveddata"
                || (lower == "target" && path_lower.contains("\\src\\"))
            {
                return Some(BloatCategory::DeveloperData);
            }
            if lower == "docker" || lower == "dockerdesktopwsl" || lower == "wsl" {
                return Some(BloatCategory::Docker);
            }
            if lower == "windows.old"
                || lower == "softwaredistribution"
                || lower == "installer"
                || lower == "pip"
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

pub fn is_dsm_system_or_bloat_dir(name: &str) -> bool {
    name.starts_with('@') || name == "#recycle" || name == "#snapshot"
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
}
