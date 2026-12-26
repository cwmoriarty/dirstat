use serde::{Deserialize, Serialize};

use crate::models::BloatCategory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductKind {
    #[default]
    SynDirStat,
    LinDirStat,
    FinderStat,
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
    pub supports_desktop_window: bool,
    pub default_port: u16,
    pub bloat_categories: Vec<BloatCategorySpec>,
}

impl ProductKind {
    pub fn as_id(self) -> &'static str {
        match self {
            Self::SynDirStat => "syndirstat",
            Self::LinDirStat => "lindirstat",
            Self::FinderStat => "finderstat",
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
                supports_desktop_window: false,
                default_port: 8742,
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
                supports_desktop_window: true,
                default_port: 8742,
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
                        category: BloatCategory::Docker,
                        label: "Containers".to_string(),
                        filter: "docker".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::PackageCaches,
                        label: "Packages".to_string(),
                        filter: "flatpak".to_string(),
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
                supports_desktop_window: true,
                default_port: 8742,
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
                        label: "Xcode / Dev".to_string(),
                        filter: "DerivedData".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::Docker,
                        label: "Containers".to_string(),
                        filter: "docker".to_string(),
                    },
                    BloatCategorySpec {
                        category: BloatCategory::PackageCaches,
                        label: "Homebrew / Packages".to_string(),
                        filter: "Homebrew".to_string(),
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
    fn product_profiles_distinguish_syndirstat_lindirstat_and_finderstat() {
        let syn = ProductKind::SynDirStat.profile();
        let lin = ProductKind::LinDirStat.profile();
        let mac = ProductKind::FinderStat.profile();

        assert_eq!(syn.id, "syndirstat");
        assert_eq!(syn.name, "SynDirStat");
        assert_eq!(syn.trash_label, "#recycle");
        assert!(!syn.can_reveal_in_os);
        assert!(!syn.supports_desktop_window);
        assert!(syn.bloat_categories.iter().any(|c| c.label == "@eaDir"));

        assert_eq!(lin.id, "lindirstat");
        assert_eq!(lin.name, "LinDirStat");
        assert_eq!(lin.trash_label, "Trash");
        assert!(lin.can_reveal_in_os);
        assert!(lin.supports_desktop_window);
        assert_eq!(lin.reveal_label, "Open in File Manager");
        assert!(
            lin.bloat_categories
                .iter()
                .any(|c| c.category == BloatCategory::SystemCaches)
        );

        assert_eq!(mac.id, "finderstat");
        assert_eq!(mac.name, "FinderStat");
        assert_eq!(mac.trash_label, "Trash");
        assert!(mac.can_reveal_in_os);
        assert!(mac.supports_desktop_window);
        assert_eq!(mac.reveal_label, "Reveal in Finder");
        assert!(
            mac.bloat_categories
                .iter()
                .any(|c| c.category == BloatCategory::DeveloperData)
        );
    }
}
