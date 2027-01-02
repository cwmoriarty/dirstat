use serde::{Deserialize, Serialize};

use crate::models::BloatCategory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductKind {
    #[default]
    SynDirStat,
    LinDirStat,
    FinderStat,
    DirStat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloatCategorySpec {
    pub category: BloatCategory,
    pub label: String,
    pub filter: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductProfile {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub version: String,
    pub radar_title: String,
    pub trash_label: String,
    pub reveal_label: String,
    pub can_reveal_in_os: bool,
    #[serde(default)]
    pub can_quick_look: bool,
    #[serde(default)]
    pub can_open_terminal: bool,
    pub supports_desktop_window: bool,
    #[serde(default)]
    pub supports_video_dedupe: bool,
    #[serde(default)]
    pub supports_reflink: bool,
    #[serde(default)]
    pub daemon_features: bool,
    pub default_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_disk_access: Option<bool>,
    pub bloat_categories: Vec<BloatCategorySpec>,
}

impl ProductKind {
    pub fn as_id(self) -> &'static str {
        match self {
            Self::SynDirStat => "syndirstat",
            Self::LinDirStat => "lindirstat",
            Self::FinderStat => "finderstat",
            Self::DirStat => "dirstat",
        }
    }

    pub fn profile(self) -> ProductProfile {
        let version = env!("CARGO_PKG_VERSION").to_string();
        match self {
            Self::SynDirStat => ProductProfile {
                id: "syndirstat".to_string(),
                name: "SynDirStat".to_string(),
                platform: "synology".to_string(),
                version,
                radar_title: "DSM Bloat Radar".to_string(),
                trash_label: "#recycle".to_string(),
                reveal_label: "Copy Path".to_string(),
                can_reveal_in_os: false,
                can_quick_look: false,
                can_open_terminal: false,
                supports_desktop_window: false,
                supports_video_dedupe: true,
                supports_reflink: true,
                daemon_features: true,
                default_port: 8742,
                initial_path: None,
                full_disk_access: None,
                bloat_categories: vec![
                    BloatCategorySpec {
                        category: BloatCategory::SynologyDrive,
                        label: "@synologydrive".to_string(),
                        filter: "@synologydrive".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::RecycleBin,
                        label: "#recycle".to_string(),
                        filter: "#recycle".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::SynoMetadata,
                        label: "@eaDir".to_string(),
                        filter: "@eaDir".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::Docker,
                        label: "@docker".to_string(),
                        filter: "@docker".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::Snapshots,
                        label: "#snapshot".to_string(),
                        filter: "#snapshot".to_string(),
                    },
                ],
            },
            Self::LinDirStat => ProductProfile {
                id: "lindirstat".to_string(),
                name: "LinDirStat".to_string(),
                platform: "linux".to_string(),
                version,
                radar_title: "Linux Space Radar".to_string(),
                trash_label: "Trash".to_string(),
                reveal_label: "Open in File Manager".to_string(),
                can_reveal_in_os: true,
                can_quick_look: false,
                can_open_terminal: true,
                supports_desktop_window: true,
                supports_video_dedupe: false,
                supports_reflink: true,
                daemon_features: false,
                default_port: 8742,
                initial_path: None,
                full_disk_access: None,
                bloat_categories: vec![
                    BloatCategorySpec {
                        category: BloatCategory::RecycleBin,
                        label: "Trash".to_string(),
                        filter: "Trash".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::SystemCaches,
                        label: "Caches".to_string(),
                        filter: "cache".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::DeveloperData,
                        label: "Developer & Build".to_string(),
                        filter: "node_modules".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::Docker,
                        label: "Containers".to_string(),
                        filter: "docker".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::PackageCaches,
                        label: "Package Caches".to_string(),
                        filter: "cache".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::Snapshots,
                        label: "Snapshots".to_string(),
                        filter: ".snapshots".to_string(),
                    },
                ],
            },
            Self::FinderStat => ProductProfile {
                id: "finderstat".to_string(),
                name: "FinderStat".to_string(),
                platform: "macos".to_string(),
                version,
                radar_title: "macOS Space Radar".to_string(),
                trash_label: "Trash".to_string(),
                reveal_label: "Reveal in Finder".to_string(),
                can_reveal_in_os: true,
                can_quick_look: true,
                can_open_terminal: true,
                supports_desktop_window: true,
                supports_video_dedupe: false,
                supports_reflink: false,
                daemon_features: false,
                default_port: 8742,
                initial_path: None,
                full_disk_access: None,
                bloat_categories: vec![
                    BloatCategorySpec {
                        category: BloatCategory::RecycleBin,
                        label: ".Trash".to_string(),
                        filter: ".Trash".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::SystemCaches,
                        label: "Library/Caches".to_string(),
                        filter: "Caches".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::DeveloperData,
                        label: "Developer & Build".to_string(),
                        filter: "DerivedData".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::Docker,
                        label: "Containers".to_string(),
                        filter: "docker".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::PackageCaches,
                        label: "Package Caches".to_string(),
                        filter: "Homebrew".to_string(),
                    },
                ],
            },
            Self::DirStat => ProductProfile {
                id: "dirstat".to_string(),
                name: "DirStat".to_string(),
                platform: "windows".to_string(),
                version,
                radar_title: "Windows Space Radar".to_string(),
                trash_label: "Recycle Bin".to_string(),
                reveal_label: "Show in Explorer".to_string(),
                can_reveal_in_os: true,
                can_quick_look: false,
                can_open_terminal: true,
                supports_desktop_window: true,
                supports_video_dedupe: false,
                supports_reflink: false,
                daemon_features: false,
                default_port: 8742,
                initial_path: None,
                full_disk_access: None,
                bloat_categories: vec![
                    BloatCategorySpec {
                        category: BloatCategory::RecycleBin,
                        label: "$Recycle.Bin".to_string(),
                        filter: "$Recycle.Bin".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::SystemCaches,
                        label: "Temp / Caches".to_string(),
                        filter: "Temp".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::DeveloperData,
                        label: "Dev / Build".to_string(),
                        filter: "node_modules".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::Docker,
                        label: "Containers / WSL".to_string(),
                        filter: "Docker".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::PackageCaches,
                        label: "Packages / Old".to_string(),
                        filter: "Windows.old".to_string(),
                    },
                ],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_profiles_distinguish_all_four_products() {
        let syn = ProductKind::SynDirStat.profile();
        let lin = ProductKind::LinDirStat.profile();
        let mac = ProductKind::FinderStat.profile();
        let win = ProductKind::DirStat.profile();

        assert_eq!(syn.id, "syndirstat");
        assert_eq!(syn.trash_label, "#recycle");
        assert!(syn.daemon_features);
        assert!(syn.supports_video_dedupe);
        assert!(syn.supports_reflink);
        assert!(!syn.can_quick_look);
        assert!(!syn.can_open_terminal);

        assert_eq!(lin.id, "lindirstat");
        assert_eq!(lin.trash_label, "Trash");
        assert!(lin.supports_reflink);
        assert!(!lin.daemon_features);
        assert!(!lin.can_quick_look);
        assert!(lin.can_open_terminal);
        assert!(
            lin.bloat_categories
                .iter()
                .any(|c| c.category == BloatCategory::DeveloperData)
        );

        assert_eq!(mac.id, "finderstat");
        assert_eq!(mac.reveal_label, "Reveal in Finder");
        assert!(!mac.supports_reflink);
        assert!(!mac.daemon_features);
        assert!(mac.can_quick_look);
        assert!(mac.can_open_terminal);
        assert_eq!(
            mac.bloat_categories
                .iter()
                .find(|c| c.category == BloatCategory::DeveloperData)
                .map(|c| c.label.as_str()),
            Some("Developer & Build")
        );
        assert_eq!(
            mac.bloat_categories
                .iter()
                .find(|c| c.category == BloatCategory::PackageCaches)
                .map(|c| c.label.as_str()),
            Some("Package Caches")
        );

        assert_eq!(win.id, "dirstat");
        assert_eq!(win.platform, "windows");
        assert_eq!(win.trash_label, "Recycle Bin");
        assert_eq!(win.reveal_label, "Show in Explorer");
        assert!(!win.supports_reflink);
        assert!(!win.daemon_features);
        assert!(!win.can_quick_look);
        assert!(win.can_open_terminal);

        for p in [&syn, &lin, &mac, &win] {
            assert_eq!(p.initial_path, None);
            assert_eq!(p.full_disk_access, None);
            let serialized = serde_json::to_string(p).unwrap();
            assert!(!serialized.contains("initial_path"));
            assert!(!serialized.contains("full_disk_access"));
        }
    }
}
