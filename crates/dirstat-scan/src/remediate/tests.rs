use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use super::*;
use crate::models::{DedupeGroupKind, DuplicateGroup, DuplicateItem};
use crate::platform::{ExtentSummary, MockPlatform};

fn make_item(path: &str, size: u64, mtime: i64, in_recycle: bool) -> DuplicateItem {
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    DuplicateItem {
        path: path.to_string(),
        name,
        size,
        allocated: size,
        mtime,
        dev: 1,
        ino: 1,
        shared_extents: false,
        in_recycle,
        is_keeper: false,
        locked_keeper: false,
        ..Default::default()
    }
}

fn make_group(id: &str, kind: DedupeGroupKind, items: Vec<DuplicateItem>) -> DuplicateGroup {
    let size = items.first().map(|i| i.size).unwrap_or(0);
    DuplicateGroup {
        id: id.to_string(),
        kind,
        hash: "deadbeef".to_string(),
        size,
        reclaimable_bytes: size.saturating_mul(items.len().saturating_sub(1) as u64),
        physical_reclaimable_bytes: size.saturating_mul(items.len().saturating_sub(1) as u64),
        already_reflinked: false,
        items,
        ..Default::default()
    }
}

#[test]
fn priority_tuple_prefers_preferred_root_clean_name_and_live_over_recycle() {
    let mut report = DuplicateReport {
        groups: vec![make_group(
            "g1",
            DedupeGroupKind::File,
            vec![
                make_item("/volume1/photo/#recycle/IMG_1.jpg", 1024, 10, true),
                make_item("/volume1/Downloads/IMG_1 (1).jpg", 1024, 100, false),
                make_item("/volume1/photo/IMG_1.jpg", 1024, 200, false),
            ],
        )],
        ..Default::default()
    };

    let policy = KeepPolicy {
        preferred_roots: vec!["/volume1/photo".to_string()],
        protected_roots: Vec::new(),
        time_pref: TimePref::Oldest,
        prefer_clean_paths: true,
    };
    apply_keep_policy(&mut report, &policy);

    let items = &report.groups[0].items;
    assert_eq!(items[0].path, "/volume1/photo/IMG_1.jpg");
    assert!(items[0].is_keeper);
    assert_eq!(items[1].path, "/volume1/Downloads/IMG_1 (1).jpg");
    assert!(!items[1].is_keeper);
    assert_eq!(items[2].path, "/volume1/photo/#recycle/IMG_1.jpg");
    assert!(!items[2].is_keeper);
}

#[test]
fn prefix_matching_is_component_aware() {
    let mut report = DuplicateReport {
        groups: vec![make_group(
            "g1",
            DedupeGroupKind::File,
            vec![
                make_item("/volume1/photos2/a.jpg", 1024, 10, false),
                make_item("/volume1/photo/a.jpg", 1024, 200, false),
            ],
        )],
        ..Default::default()
    };

    let policy = KeepPolicy {
        preferred_roots: vec!["/volume1/photo".to_string()],
        protected_roots: vec!["/volume1/photo".to_string()],
        time_pref: TimePref::Oldest,
        prefer_clean_paths: true,
    };
    apply_keep_policy(&mut report, &policy);

    let items = &report.groups[0].items;
    assert_eq!(items[0].path, "/volume1/photo/a.jpg");
    assert!(items[0].is_keeper);
    assert!(items[0].locked_keeper);
    assert_eq!(items[1].path, "/volume1/photos2/a.jpg");
    assert!(!items[1].is_keeper);
    assert!(!items[1].locked_keeper);
}

#[test]
fn protected_roots_locks_all_and_all_recycle_retains_one_keeper() {
    let mut report = DuplicateReport {
        groups: vec![
            make_group(
                "all_protected",
                DedupeGroupKind::File,
                vec![
                    make_item("/volume1/Masters/b.raw", 2048, 200, false),
                    make_item("/volume1/Masters/a.raw", 2048, 100, false),
                ],
            ),
            make_group(
                "all_recycle",
                DedupeGroupKind::File,
                vec![
                    make_item("/volume1/share/#recycle/sub/b.jpg", 2048, 200, true),
                    make_item("/volume1/share/#recycle/a.jpg", 2048, 100, true),
                ],
            ),
        ],
        ..Default::default()
    };

    let policy = KeepPolicy {
        preferred_roots: Vec::new(),
        protected_roots: vec!["/volume1/Masters".to_string()],
        time_pref: TimePref::Oldest,
        prefer_clean_paths: true,
    };
    apply_keep_policy(&mut report, &policy);

    let protected_items = &report.groups[0].items;
    assert!(protected_items.iter().all(|i| i.locked_keeper));
    assert_eq!(protected_items.iter().filter(|i| i.is_keeper).count(), 1);
    let removable_targets = protected_items
        .iter()
        .filter(|i| !i.is_keeper && !i.locked_keeper)
        .count();
    assert_eq!(removable_targets, 0);

    let recycle_items = &report.groups[1].items;
    assert_eq!(recycle_items.iter().filter(|i| i.is_keeper).count(), 1);
    assert_eq!(recycle_items[0].path, "/volume1/share/#recycle/a.jpg");
}

#[test]
fn keep_policy_respects_time_pref_newest_and_clean_path_toggle() {
    let mut report = DuplicateReport {
        groups: vec![make_group(
            "g-time",
            DedupeGroupKind::File,
            vec![
                make_item("/data/a/doc copy.pdf", 1024, 100, false),
                make_item("/data/z/doc.pdf", 1024, 100, false),
                make_item("/data/m/doc_newest.pdf", 1024, 300, false),
            ],
        )],
        ..Default::default()
    };

    apply_keep_policy(
        &mut report,
        &KeepPolicy {
            time_pref: TimePref::Newest,
            prefer_clean_paths: true,
            ..Default::default()
        },
    );
    assert_eq!(report.groups[0].items[0].path, "/data/m/doc_newest.pdf");

    apply_keep_policy(
        &mut report,
        &KeepPolicy {
            time_pref: TimePref::Oldest,
            prefer_clean_paths: true,
            ..Default::default()
        },
    );
    // Same mtime=100: clean "doc.pdf" beats noisy "doc copy.pdf".
    assert_eq!(report.groups[0].items[0].path, "/data/z/doc.pdf");

    apply_keep_policy(
        &mut report,
        &KeepPolicy {
            time_pref: TimePref::Oldest,
            prefer_clean_paths: false,
            ..Default::default()
        },
    );
    // With prefer_clean_paths = false, falls straight to lexicographic path.
    assert_eq!(report.groups[0].items[0].path, "/data/a/doc copy.pdf");
}

#[test]
fn enforces_keeper_dsm_and_confirm_permanent_invariants() {
    let tmp = TempDir::new().unwrap();
    let keeper = tmp.path().join("keeper.bin");
    let target = tmp.path().join("target.bin");
    fs::write(&keeper, b"same-content").unwrap();
    fs::write(&target, b"same-content").unwrap();
    let platform = MockPlatform::default();

    // dry_run defaults to true in JSON when omitted.
    let parsed: RemediationRequest = serde_json::from_str(r#"{"operations": []}"#).unwrap();
    assert!(parsed.dry_run);

    // target_paths includes keeper_path -> Err
    let self_target_req = RemediationRequest {
        action: RemediationAction::Recycle,
        dry_run: true,
        confirm_permanent: false,
        create_recycle_if_missing: true,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g1".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![format!("{}/./keeper.bin", tmp.path().display())],
        }],
        product: Default::default(),
        mode: Default::default(),
    };
    assert!(plan_remediation(&self_target_req, &platform).is_err());
    assert!(execute_remediation(&self_target_req, &platform, None).is_err());

    // Missing keeper -> Err
    let missing_keeper_req = RemediationRequest {
        action: RemediationAction::Recycle,
        dry_run: true,
        confirm_permanent: false,
        create_recycle_if_missing: true,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g1".to_string(),
            keeper_path: tmp
                .path()
                .join("missing.bin")
                .to_string_lossy()
                .into_owned(),
            target_paths: vec![target.to_string_lossy().into_owned()],
        }],
        product: Default::default(),
        mode: Default::default(),
    };
    assert!(plan_remediation(&missing_keeper_req, &platform).is_err());
    assert!(execute_remediation(&missing_keeper_req, &platform, None).is_err());

    // DSM forbidden paths -> Err
    for forbidden in [
        "/volume1/@docker/overlay/f.bin",
        "/volume1/@synologydrive/db/f.bin",
        "/volume1/@appstore/pkg/f.bin",
        "/volume1/share/#snapshot/GMT/f.bin",
    ] {
        let dsm_req = RemediationRequest {
            action: RemediationAction::Delete,
            dry_run: true,
            confirm_permanent: true,
            create_recycle_if_missing: false,
            scan_root: "/volume1".to_string(),
            operations: vec![RemediationOp {
                group_id: "g1".to_string(),
                keeper_path: keeper.to_string_lossy().into_owned(),
                target_paths: vec![forbidden.to_string()],
            }],
            product: Default::default(),
            mode: Default::default(),
        };
        assert!(plan_remediation(&dsm_req, &platform).is_err());
        assert!(execute_remediation(&dsm_req, &platform, None).is_err());
    }

    // Delete with confirm_permanent = false -> Err on execute, warning on plan
    let unconfirmed_del = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: false,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g1".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![target.to_string_lossy().into_owned()],
        }],
        product: Default::default(),
        mode: Default::default(),
    };
    let plan = plan_remediation(&unconfirmed_del, &platform).unwrap();
    assert!(!plan.warnings.is_empty());
    assert!(execute_remediation(&unconfirmed_del, &platform, None).is_err());
}

#[test]
fn dry_run_records_journal_entries_without_mutating_disk() {
    let tmp = TempDir::new().unwrap();
    let db_dir = tmp.path().join("db");
    let db = Database::new_unchecked_for_test(&db_dir).unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let keeper = data_dir.join("keeper.bin");
    let target = data_dir.join("dup.bin");
    fs::write(&keeper, vec![42u8; 4096]).unwrap();
    fs::write(&target, vec![42u8; 4096]).unwrap();

    let platform = MockPlatform::default().with_extent(
        &target,
        ExtentSummary {
            first_lba: 100,
            physical_non_shared: 3000,
            shared_bytes: 1096,
            extent_digest: None,
        },
    );

    let req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: true,
        confirm_permanent: true,
        create_recycle_if_missing: false,
        scan_root: data_dir.to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-dry".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![target.to_string_lossy().into_owned()],
        }],
        product: Default::default(),
        mode: Default::default(),
    };

    let outcome = execute_remediation(&req, &platform, Some(&db)).unwrap();
    assert!(outcome.dry_run);
    assert_eq!(outcome.succeeded, 1);
    assert_eq!(outcome.failed, 0);
    assert_eq!(outcome.apparent_bytes, 4096);
    assert_eq!(outcome.physical_freed_bytes, 3000);
    assert!(target.exists(), "dry_run must not delete target");
    assert!(keeper.exists(), "dry_run must not touch keeper");

    let journal = db.list_journal(10).unwrap();
    assert_eq!(journal.len(), 1);
    assert!(journal[0].dry_run);
    assert_eq!(journal[0].status, "dry_run");
    assert_eq!(journal[0].action, "delete");
    assert_eq!(journal[0].logical_bytes, 4096);
    assert_eq!(journal[0].physical_freed_bytes, 3000);
}

#[test]
fn recycle_collision_suffixes_preserve_all_files_within_same_second() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let keeper = root.join("keep/report.pdf");
    let sub = root.join("sub");
    let recycle_sub = root.join("#recycle/sub");
    fs::create_dir_all(keeper.parent().unwrap()).unwrap();
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&recycle_sub).unwrap();

    fs::write(&keeper, b"pdf-payload-v1").unwrap();
    // Existing file already in #recycle/sub/report.pdf
    fs::write(recycle_sub.join("report.pdf"), b"already-recycled").unwrap();

    let target1 = sub.join("report.pdf");
    fs::write(&target1, b"pdf-payload-v1").unwrap();

    let platform = MockPlatform::default();
    let req1 = RemediationRequest {
        action: RemediationAction::Recycle,
        dry_run: false,
        confirm_permanent: false,
        create_recycle_if_missing: true,
        scan_root: root.to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g1".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![target1.to_string_lossy().into_owned()],
        }],
        product: Default::default(),
        mode: Default::default(),
    };
    let out1 = execute_remediation(&req1, &platform, None).unwrap();
    assert_eq!(out1.succeeded, 1);
    let dest1 = PathBuf::from(out1.results[0].dest_path.as_ref().unwrap());
    assert_ne!(dest1, recycle_sub.join("report.pdf"));

    // Recreate same relative file and recycle again in the same second.
    fs::write(&target1, b"pdf-payload-v1").unwrap();
    let out2 = execute_remediation(&req1, &platform, None).unwrap();
    assert_eq!(out2.succeeded, 1);
    let dest2 = PathBuf::from(out2.results[0].dest_path.as_ref().unwrap());
    assert_ne!(dest2, dest1);
    assert_ne!(dest2, recycle_sub.join("report.pdf"));

    assert_eq!(
        fs::read(recycle_sub.join("report.pdf")).unwrap(),
        b"already-recycled"
    );
    assert_eq!(fs::read(&dest1).unwrap(), b"pdf-payload-v1");
    assert_eq!(fs::read(&dest2).unwrap(), b"pdf-payload-v1");
}

#[test]
fn cross_device_exdev_skips_target_without_failing_valid_ops() {
    let tmp = TempDir::new().unwrap();
    let db = Database::new_unchecked_for_test(&tmp.path().join("db")).unwrap();
    let keeper = tmp.path().join("keeper.bin");
    let same_fs = tmp.path().join("same.bin");
    let cross_fs = tmp.path().join("cross.bin");
    fs::write(&keeper, vec![7u8; 8192]).unwrap();
    fs::write(&same_fs, vec![7u8; 8192]).unwrap();
    fs::write(&cross_fs, vec![7u8; 8192]).unwrap();

    let platform = MockPlatform::default();
    let req = RemediationRequest {
        action: RemediationAction::Reflink,
        dry_run: false,
        confirm_permanent: false,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-exdev".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![
                cross_fs.to_string_lossy().into_owned(),
                same_fs.to_string_lossy().into_owned(),
            ],
        }],
        product: Default::default(),
        mode: Default::default(),
    };

    let dev_fn = |p: &Path, _meta: &fs::Metadata| -> u64 { if p == cross_fs { 99 } else { 1 } };

    let plan = plan_remediation_with_dev(&req, &platform, &dev_fn).unwrap();
    assert_eq!(plan.eligible_count, 1);
    assert_eq!(plan.items.len(), 2);
    assert!(!plan.items[0].eligible);
    assert_eq!(plan.items[0].physical_freed_bytes, 0);
    assert!(plan.items[0].reason.as_deref().unwrap().contains("EXDEV"));
    assert!(plan.items[1].eligible);
    assert_eq!(plan.items[1].physical_freed_bytes, 8192);

    let outcome = execute_remediation_with_dev(&req, &platform, Some(&db), &dev_fn).unwrap();
    assert_eq!(outcome.succeeded, 1);
    assert_eq!(outcome.failed, 0);
    assert!(outcome.results[0].skipped);
    assert!(!outcome.results[0].succeeded);
    assert_eq!(outcome.results[0].physical_freed_bytes, 0);
    assert!(outcome.results[1].succeeded);
    assert!(!outcome.results[1].skipped);
    assert_eq!(platform.recorded_reflinks().len(), 1);
    assert_eq!(platform.recorded_reflinks()[0].1, same_fs);

    let journal = db.list_journal(10).unwrap();
    assert_eq!(journal.len(), 2);
    assert_eq!(journal[0].status, "succeeded");
    assert_eq!(journal[1].status, "skipped");
}

#[test]
fn folder_reflink_and_hardlink_preserve_trees_and_dedupe_per_file() {
    let tmp = TempDir::new().unwrap();
    let dir_a = tmp.path().join("dirA");
    let dir_b = tmp.path().join("dirB");
    let dir_c = tmp.path().join("dirC");
    for dir in [&dir_a, &dir_b, &dir_c] {
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("@eaDir")).unwrap();
        fs::write(dir.join("sub/f.bin"), vec![9u8; 4096]).unwrap();
        fs::write(dir.join("@eaDir/thumb.jpg"), b"thumb").unwrap();
    }

    let platform = MockPlatform::default();
    let reflink_req = RemediationRequest {
        action: RemediationAction::Reflink,
        dry_run: false,
        confirm_permanent: false,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "folder-g".to_string(),
            keeper_path: dir_a.to_string_lossy().into_owned(),
            target_paths: vec![dir_b.to_string_lossy().into_owned()],
        }],
        product: Default::default(),
        mode: Default::default(),
    };
    let reflink_out = execute_remediation(&reflink_req, &platform, None).unwrap();
    assert_eq!(reflink_out.succeeded, 1);
    assert_eq!(reflink_out.failed, 0);
    assert!(dir_a.join("sub/f.bin").exists());
    assert!(dir_b.join("sub/f.bin").exists());
    let calls = platform.recorded_reflinks();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, dir_a.join("sub/f.bin"));
    assert_eq!(calls[0].1, dir_b.join("sub/f.bin"));
    assert_eq!(calls[0].2, 4096);

    let hardlink_req = RemediationRequest {
        action: RemediationAction::Hardlink,
        dry_run: false,
        confirm_permanent: false,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "folder-hl".to_string(),
            keeper_path: dir_a.to_string_lossy().into_owned(),
            target_paths: vec![dir_c.to_string_lossy().into_owned()],
        }],
        product: Default::default(),
        mode: Default::default(),
    };
    let hl_out = execute_remediation(&hardlink_req, &platform, None).unwrap();
    assert_eq!(hl_out.succeeded, 1);
    assert!(dir_c.join("sub/f.bin").exists());
    assert!(dir_c.join("@eaDir/thumb.jpg").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a_ino = fs::metadata(dir_a.join("sub/f.bin")).unwrap().ino();
        let c_ino = fs::metadata(dir_c.join("sub/f.bin")).unwrap().ino();
        assert_eq!(a_ino, c_ino);
    }
}

#[test]
fn fiemap_pinned_bytes_and_already_reflinked_accounting() {
    let tmp = TempDir::new().unwrap();
    let keeper = tmp.path().join("keeper.bin");
    let reflinked = tmp.path().join("reflinked.bin");
    let partial = tmp.path().join("partial.bin");
    fs::write(&keeper, vec![3u8; 4096]).unwrap();
    fs::write(&reflinked, vec![3u8; 4096]).unwrap();
    fs::write(&partial, vec![3u8; 4096]).unwrap();

    let digest = Some([0xAA; 16]);
    let platform = MockPlatform::default()
        .with_extent(
            &keeper,
            ExtentSummary {
                first_lba: 100,
                physical_non_shared: 0,
                shared_bytes: 4096,
                extent_digest: digest,
            },
        )
        .with_extent(
            &reflinked,
            ExtentSummary {
                first_lba: 100,
                physical_non_shared: 0,
                shared_bytes: 4096,
                extent_digest: digest,
            },
        )
        .with_extent(
            &partial,
            ExtentSummary {
                first_lba: 200,
                physical_non_shared: 2048,
                shared_bytes: 2048,
                extent_digest: Some([0xBB; 16]),
            },
        );

    let req = RemediationRequest {
        action: RemediationAction::Reflink,
        dry_run: true,
        confirm_permanent: false,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-ext".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![
                reflinked.to_string_lossy().into_owned(),
                partial.to_string_lossy().into_owned(),
            ],
        }],
        product: Default::default(),
        mode: Default::default(),
    };

    let plan = plan_remediation(&req, &platform).unwrap();
    assert_eq!(plan.eligible_count, 1);
    assert!(!plan.items[0].eligible);
    assert_eq!(plan.items[0].physical_freed_bytes, 0);
    assert_eq!(plan.items[0].pinned_bytes, 4096);
    assert!(plan.items[1].eligible);
    assert_eq!(plan.items[1].physical_freed_bytes, 2048);
    assert_eq!(plan.items[1].pinned_bytes, 2048);
}

#[test]
fn resolves_dsm_share_recycle_roots_correctly() {
    let loc = resolve_recycle_location(
        Path::new("/volume1/photo/2024/IMG_1.jpg"),
        Path::new("/volume1/Masters/IMG_1.jpg"),
        "/volume1",
    )
    .unwrap();
    assert!(loc.is_dsm_share);
    assert_eq!(loc.recycle_root, PathBuf::from("/volume1/photo/#recycle"));
    assert_eq!(loc.rel_path, PathBuf::from("2024/IMG_1.jpg"));
}

#[test]
fn intact_item_outranks_missing_or_size_changed_item_and_blocks_corrupt_mutation() {
    let tmp = TempDir::new().unwrap();
    let intact = tmp.path().join("intact.bin");
    let wrong_size = tmp.path().join("wrong_size.bin");
    let missing = tmp.path().join("missing.bin");
    fs::write(&intact, vec![1u8; 2048]).unwrap();
    fs::write(&wrong_size, vec![1u8; 1024]).unwrap();

    let mut report = DuplicateReport {
        groups: vec![make_group(
            "g-intact",
            DedupeGroupKind::File,
            vec![
                make_item(&missing.to_string_lossy(), 2048, 10, false),
                make_item(&wrong_size.to_string_lossy(), 2048, 20, false),
                make_item(&intact.to_string_lossy(), 2048, 300, false),
            ],
        )],
        ..Default::default()
    };
    apply_keep_policy(&mut report, &KeepPolicy::default());
    assert_eq!(report.groups[0].items[0].path, intact.to_string_lossy());
    assert!(report.groups[0].items[0].is_keeper);

    // Same-size content mismatch caught by pre-mutation blake3 check.
    let modified_target = tmp.path().join("modified.bin");
    fs::write(&modified_target, vec![2u8; 2048]).unwrap();
    let req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: true,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-mismatch".to_string(),
            keeper_path: intact.to_string_lossy().into_owned(),
            target_paths: vec![modified_target.to_string_lossy().into_owned()],
        }],
        product: Default::default(),
        mode: Default::default(),
    };
    let db = Database::new_unchecked_for_test(&tmp.path().join("db")).unwrap();
    let out = execute_remediation(&req, &MockPlatform::default(), Some(&db)).unwrap();
    assert_eq!(out.succeeded, 0);
    assert_eq!(out.failed, 1);
    assert!(
        modified_target.exists(),
        "mismatched target must NOT be deleted"
    );
    let journal = db.list_journal(5).unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].status, "failed");
}

#[test]
fn journal_write_failure_logs_warning_and_preserves_outcome() {
    let tmp = TempDir::new().unwrap();
    let db = Database::new_unchecked_for_test(&tmp.path().join("db")).unwrap();
    let conn = rusqlite::Connection::open(db.db_path()).unwrap();
    conn.execute("DROP TABLE remediation_journal", []).unwrap();
    drop(conn);

    let keeper = tmp.path().join("keeper.bin");
    let target1 = tmp.path().join("target1.bin");
    let target2 = tmp.path().join("target2.bin");
    fs::write(&keeper, b"same-bytes").unwrap();
    fs::write(&target1, b"same-bytes").unwrap();
    fs::write(&target2, b"same-bytes").unwrap();

    let platform = MockPlatform::default();
    let dry_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: true,
        confirm_permanent: true,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-jfail-dry".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![target1.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let dry_out = execute_remediation(&dry_req, &platform, Some(&db)).unwrap();
    assert_eq!(dry_out.succeeded, 1);
    assert!(target1.exists());

    let live_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: true,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-jfail-live".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![
                target1.to_string_lossy().into_owned(),
                target2.to_string_lossy().into_owned(),
            ],
        }],
        ..Default::default()
    };
    let live_out = execute_remediation(&live_req, &platform, Some(&db)).unwrap();
    assert_eq!(live_out.succeeded, 2);
    assert_eq!(live_out.failed, 0);
    assert!(!target1.exists());
    assert!(!target2.exists());
}

#[test]
fn btrfs_subvolume_reflink_allowed_across_distinct_devs_on_same_pool_while_hardlink_rejected() {
    use crate::platform::PoolInfo;

    let tmp = TempDir::new().unwrap();
    let keeper = tmp.path().join("photo/IMG_1.jpg");
    let target = tmp.path().join("backup/IMG_1.jpg");
    fs::create_dir_all(keeper.parent().unwrap()).unwrap();
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&keeper, vec![7u8; 8192]).unwrap();
    fs::write(&target, vec![7u8; 8192]).unwrap();

    let platform = MockPlatform::default()
        .with_pool(
            10,
            PoolInfo {
                id: 777,
                mount_path: "/volume1/photo".to_string(),
                fs_type: "btrfs".to_string(),
                is_rotational: false,
            },
        )
        .with_pool(
            20,
            PoolInfo {
                id: 777,
                mount_path: "/volume1/backup".to_string(),
                fs_type: "btrfs".to_string(),
                is_rotational: false,
            },
        );
    let dev_fn = |p: &Path, _meta: &fs::Metadata| -> u64 {
        if p.starts_with(tmp.path().join("photo")) {
            10
        } else {
            20
        }
    };

    let op = RemediationOp {
        group_id: "g-subvol".to_string(),
        keeper_path: keeper.to_string_lossy().into_owned(),
        target_paths: vec![target.to_string_lossy().into_owned()],
    };

    let hl_req = RemediationRequest {
        action: RemediationAction::Hardlink,
        dry_run: true,
        confirm_permanent: false,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![op.clone()],
        product: Default::default(),
        mode: Default::default(),
    };
    let hl_plan = plan_remediation_with_dev(&hl_req, &platform, &dev_fn).unwrap();
    assert_eq!(hl_plan.eligible_count, 0);
    assert!(!hl_plan.items[0].eligible);
    assert!(
        hl_plan.items[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("EXDEV")
    );

    let rl_req = RemediationRequest {
        action: RemediationAction::Reflink,
        dry_run: false,
        confirm_permanent: false,
        create_recycle_if_missing: false,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![op],
        product: Default::default(),
        mode: Default::default(),
    };
    let rl_plan = plan_remediation_with_dev(&rl_req, &platform, &dev_fn).unwrap();
    assert_eq!(rl_plan.eligible_count, 1);
    assert!(rl_plan.items[0].eligible);
    assert_eq!(rl_plan.items[0].physical_freed_bytes, 8192);

    let rl_out = execute_remediation_with_dev(&rl_req, &platform, None, &dev_fn).unwrap();
    assert_eq!(rl_out.succeeded, 1);
    assert_eq!(rl_out.failed, 0);
    assert_eq!(platform.recorded_reflinks().len(), 1);
}

#[test]
fn validate_request_rejects_target_inside_keeper_duplicate_targets_and_cross_op_overlaps() {
    let tmp = TempDir::new().unwrap();
    let keeper_dir = tmp.path().join("keeper_dir");
    let nested_target = keeper_dir.join("nested.bin");
    let other_dir = tmp.path().join("other_dir");
    let other_file = other_dir.join("dup.bin");
    let third_file = tmp.path().join("third.bin");
    fs::create_dir_all(&keeper_dir).unwrap();
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(&nested_target, b"abc").unwrap();
    fs::write(&other_file, b"abc").unwrap();
    fs::write(&third_file, b"abc").unwrap();

    let platform = MockPlatform::default();

    // 1. Target nested inside keeper folder.
    let nested_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: true,
        confirm_permanent: true,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-nested".to_string(),
            keeper_path: keeper_dir.to_string_lossy().into_owned(),
            target_paths: vec![nested_target.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let err = plan_remediation(&nested_req, &platform).unwrap_err();
    assert!(err.contains("nested inside keeper_path"), "got: {err}");

    // 2. Duplicate target paths across operations.
    let dup_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: true,
        confirm_permanent: true,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![
            RemediationOp {
                group_id: "g-1".to_string(),
                keeper_path: nested_target.to_string_lossy().into_owned(),
                target_paths: vec![third_file.to_string_lossy().into_owned()],
            },
            RemediationOp {
                group_id: "g-2".to_string(),
                keeper_path: other_file.to_string_lossy().into_owned(),
                target_paths: vec![third_file.to_string_lossy().into_owned()],
            },
        ],
        ..Default::default()
    };
    let err = plan_remediation(&dup_req, &platform).unwrap_err();
    assert!(err.contains("duplicate target path"), "got: {err}");

    // 3. Op A target is an ancestor of Op B keeper.
    let cross_ancestor_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: true,
        confirm_permanent: true,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![
            RemediationOp {
                group_id: "g-a".to_string(),
                keeper_path: third_file.to_string_lossy().into_owned(),
                target_paths: vec![other_dir.to_string_lossy().into_owned()],
            },
            RemediationOp {
                group_id: "g-b".to_string(),
                keeper_path: other_file.to_string_lossy().into_owned(),
                target_paths: vec![nested_target.to_string_lossy().into_owned()],
            },
        ],
        ..Default::default()
    };
    let err = plan_remediation(&cross_ancestor_req, &platform).unwrap_err();
    assert!(err.contains("ancestor of keeper_path"), "got: {err}");

    // 4. Op A target is nested inside Op B keeper.
    let cross_nested_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: true,
        confirm_permanent: true,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![
            RemediationOp {
                group_id: "g-a".to_string(),
                keeper_path: third_file.to_string_lossy().into_owned(),
                target_paths: vec![nested_target.to_string_lossy().into_owned()],
            },
            RemediationOp {
                group_id: "g-b".to_string(),
                keeper_path: keeper_dir.to_string_lossy().into_owned(),
                target_paths: vec![other_file.to_string_lossy().into_owned()],
            },
        ],
        ..Default::default()
    };
    let err = plan_remediation(&cross_nested_req, &platform).unwrap_err();
    assert!(err.contains("nested inside keeper_path"), "got: {err}");
}

#[test]
fn media_keep_policy_prefers_intact_resolution_lossless_exif_and_timestamp() {
    let mut corrupt_huge = make_item("/photos/corrupt_4k.jpg", 5000, 100, false);
    corrupt_huge.width = Some(3840);
    corrupt_huge.height = Some(2160);
    corrupt_huge.lossless = true;
    corrupt_huge.exif_fields = 50;
    corrupt_huge.corrupt = true;
    corrupt_huge.defect_reason = Some("truncated JPEG (missing EOI)".to_string());

    let mut lossy_1080 = make_item("/photos/lossy.jpg", 2000, 100, false);
    lossy_1080.width = Some(1920);
    lossy_1080.height = Some(1080);
    lossy_1080.lossless = false;
    lossy_1080.exif_fields = 20;

    let mut lossless_1080_poor_exif = make_item("/photos/lossless_b.png", 3000, 100, false);
    lossless_1080_poor_exif.width = Some(1920);
    lossless_1080_poor_exif.height = Some(1080);
    lossless_1080_poor_exif.lossless = true;
    lossless_1080_poor_exif.exif_fields = 4;

    let mut lossless_1080_rich_exif = make_item("/photos/lossless_a.png", 3200, 200, false);
    lossless_1080_rich_exif.width = Some(1920);
    lossless_1080_rich_exif.height = Some(1080);
    lossless_1080_rich_exif.lossless = true;
    lossless_1080_rich_exif.exif_fields = 12;
    lossless_1080_rich_exif.exif_timestamp = Some(50);

    let mut group = make_group(
        "img-1",
        DedupeGroupKind::Image,
        vec![
            corrupt_huge,
            lossy_1080,
            lossless_1080_poor_exif,
            lossless_1080_rich_exif,
        ],
    );
    group.mode = DedupeMode::Image;
    let mut report = DuplicateReport {
        mode: DedupeMode::Image,
        groups: vec![group],
        ..Default::default()
    };

    apply_keep_policy(&mut report, &KeepPolicy::default());
    let order: Vec<&str> = report.groups[0]
        .items
        .iter()
        .map(|i| i.path.as_str())
        .collect();
    assert_eq!(
        order,
        vec![
            "/photos/lossless_a.png",
            "/photos/lossless_b.png",
            "/photos/lossy.jpg",
            "/photos/corrupt_4k.jpg",
        ]
    );
    assert!(report.groups[0].items[0].is_keeper);
    assert!(!report.groups[0].items[3].is_keeper);
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_ancestor_sole_keeper_recycle_symlink_and_delete_roots() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let real_dir = tmp.path().join("real_dir");
    fs::create_dir_all(&real_dir).unwrap();
    let sole_keeper = real_dir.join("sole.bin");
    fs::write(&sole_keeper, b"precious sole copy").unwrap();

    let sym_dir = tmp.path().join("sym_dir");
    symlink(&real_dir, &sym_dir).unwrap();
    let aliased_target = sym_dir.join("sole.bin");

    let platform = MockPlatform::default();
    let sym_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: true,
        scan_root: tmp.path().to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-sym".to_string(),
            keeper_path: sole_keeper.to_string_lossy().into_owned(),
            target_paths: vec![aliased_target.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    assert!(plan_remediation(&sym_req, &platform).is_err());
    assert!(execute_remediation(&sym_req, &platform, None).is_err());
    assert!(sole_keeper.exists());

    // Symlinked #recycle directory must be rejected.
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    let scan_dir = tmp.path().join("scan");
    fs::create_dir_all(&scan_dir).unwrap();
    let k2 = scan_dir.join("k.bin");
    let t2 = scan_dir.join("t.bin");
    fs::write(&k2, b"same").unwrap();
    fs::write(&t2, b"same").unwrap();
    symlink(&outside_dir, scan_dir.join("#recycle")).unwrap();

    let recycle_sym_req = RemediationRequest {
        action: RemediationAction::Recycle,
        dry_run: false,
        scan_root: scan_dir.to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-rec-sym".to_string(),
            keeper_path: k2.to_string_lossy().into_owned(),
            target_paths: vec![t2.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let out = execute_remediation(&recycle_sym_req, &platform, None).unwrap();
    assert_eq!(out.succeeded, 0);
    assert_eq!(out.failed, 1);
    assert!(t2.exists());

    // Delete on /, /volume*, DSM share roots, and scan_root itself must be rejected.
    for protected_root in [
        "/".to_string(),
        "/volume1".to_string(),
        "/volume1/share".to_string(),
        scan_dir.to_string_lossy().into_owned(),
    ] {
        let root_del = RemediationRequest {
            action: RemediationAction::Delete,
            dry_run: true,
            confirm_permanent: true,
            scan_root: scan_dir.to_string_lossy().into_owned(),
            operations: vec![RemediationOp {
                group_id: "g-root".to_string(),
                keeper_path: k2.to_string_lossy().into_owned(),
                target_paths: vec![protected_root],
            }],
            ..Default::default()
        };
        assert!(plan_remediation(&root_del, &platform).is_err());
    }

    // Case-insensitive DSM forbidden check.
    assert!(is_dsm_forbidden_path("/volume1/@ActiveBackup/x"));
    assert!(is_dsm_forbidden_path("/volume1/@activebackup/x"));
    assert!(is_dsm_forbidden_path("/volume1/@DOCKER/x"));
    assert!(is_dsm_forbidden_path("/volume1/share/#SNAPSHOT/x"));
}

#[test]
fn apply_keep_policy_reranking_normalizes_similarity_size_and_reclaimable_bytes() {
    let mut old_keeper = make_item("/photos/other/big.jpg", 5000, 100, false);
    old_keeper.width = Some(1920);
    old_keeper.height = Some(1080);
    old_keeper.is_keeper = true;
    old_keeper.similarity_pct = Some(100.0);

    let mut preferred_new = make_item("/photos/preferred/med.jpg", 2000, 200, false);
    preferred_new.width = Some(1920);
    preferred_new.height = Some(1080);
    preferred_new.is_keeper = false;
    preferred_new.similarity_pct = Some(91.5);

    let mut third = make_item("/photos/other/small.jpg", 1500, 300, false);
    third.width = Some(1280);
    third.height = Some(720);
    third.is_keeper = false;
    third.similarity_pct = Some(88.0);

    let mut group = make_group(
        "img-rerank",
        DedupeGroupKind::Image,
        vec![old_keeper, preferred_new, third],
    );
    group.mode = DedupeMode::Image;
    group.similarity_pct = Some(91.5);

    let mut report = DuplicateReport {
        mode: DedupeMode::Image,
        groups: vec![group],
        ..Default::default()
    };

    let policy = KeepPolicy {
        preferred_roots: vec!["/photos/preferred".to_string()],
        ..Default::default()
    };
    apply_keep_policy(&mut report, &policy);

    let g = &report.groups[0];
    assert_eq!(g.items[0].path, "/photos/preferred/med.jpg");
    assert!(g.items[0].is_keeper);
    assert_eq!(g.items[0].similarity_pct, Some(100.0));

    assert_eq!(g.items[1].path, "/photos/other/big.jpg");
    assert!(!g.items[1].is_keeper);
    assert_eq!(g.items[1].similarity_pct, Some(91.5));

    assert_eq!(g.items[2].path, "/photos/other/small.jpg");
    assert!(!g.items[2].is_keeper);
    assert_eq!(g.items[2].similarity_pct, Some(88.0));

    assert_eq!(g.size, 2000);
    assert_eq!(g.reclaimable_bytes, 5000 + 1500);
    assert_eq!(report.reclaimable_bytes, 6500);
}

#[test]
fn copy_verify_remove_dir_aborts_if_new_file_appears_mid_copy() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src_folder");
    let dest = dir.path().join("recycle_dest/src_folder");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(src.join("a.bin"), b"initial-content").unwrap();

    let injected_file = src.join("late_arrival.bin");
    let err = copy_verify_remove_dir_with_hook(&src, &dest, || {
        fs::write(&injected_file, b"new-data").map_err(|e| e.to_string())
    })
    .unwrap_err();

    assert!(
        err.contains("changed") || err.contains("modified") || err.contains("aborted"),
        "unexpected error message: {err}"
    );
    assert!(src.exists(), "source folder must NOT be deleted on abort");
    assert!(src.join("a.bin").exists(), "initial file must remain");
    assert!(injected_file.exists(), "mid-copy file must remain");
    assert!(
        !dest.exists(),
        "incomplete recycle destination must not exist"
    );

    // When no files change mid-copy, copy_verify_remove_dir succeeds and moves the tree.
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("sub/nested.bin"), b"nested-data").unwrap();
    copy_verify_remove_dir(&src, &dest).unwrap();
    assert!(
        !src.exists(),
        "source folder must be removed after clean move"
    );
    assert_eq!(fs::read(dest.join("a.bin")).unwrap(), b"initial-content");
    assert_eq!(
        fs::read(dest.join("late_arrival.bin")).unwrap(),
        b"new-data"
    );
    assert_eq!(
        fs::read(dest.join("sub/nested.bin")).unwrap(),
        b"nested-data"
    );
}

#[test]
fn apply_keep_policy_recomputes_physical_reclaimable_bytes_when_keeper_swaps() {
    let mut item_big = DuplicateItem::new(
        "/vol/archive/photo_big.jpg".to_string(),
        "photo_big.jpg".to_string(),
        20_000_000,
        20_000_000,
        100,
        1,
        10,
        false,
    );
    item_big.width = Some(4000);
    item_big.height = Some(3000);
    item_big.physical_non_shared = Some(20_000_000);
    item_big.is_keeper = true;

    let mut item_small = DuplicateItem::new(
        "/vol/preferred/photo_small.jpg".to_string(),
        "photo_small.jpg".to_string(),
        5_000_000,
        5_000_000,
        200,
        1,
        11,
        false,
    );
    item_small.width = Some(1920);
    item_small.height = Some(1080);
    item_small.physical_non_shared = Some(2_000_000); // partially shared on Btrfs
    item_small.is_keeper = false;

    let mut report = DuplicateReport {
        mode: DedupeMode::Image,
        reclaimable_bytes: 5_000_000,
        physical_reclaimable_bytes: 2_000_000,
        groups: vec![DuplicateGroup {
            id: "image:p_hash:abc".to_string(),
            kind: DedupeGroupKind::Image,
            hash: "abc".to_string(),
            size: 20_000_000,
            reclaimable_bytes: 5_000_000,
            physical_reclaimable_bytes: 2_000_000,
            already_reflinked: false,
            items: vec![item_big, item_small],
            mode: DedupeMode::Image,
            similarity_pct: Some(98.0),
            clip_offset_secs: None,
        }],
        ..Default::default()
    };

    // Prefer /vol/preferred -> swaps keeper to photo_small (5 MB), making photo_big (20 MB) reclaimable!
    let policy = KeepPolicy {
        preferred_roots: vec!["/vol/preferred".to_string()],
        ..Default::default()
    };
    apply_keep_policy(&mut report, &policy);

    assert_eq!(
        report.groups[0].items[0].path,
        "/vol/preferred/photo_small.jpg"
    );
    assert_eq!(report.groups[0].reclaimable_bytes, 20_000_000);
    assert_eq!(report.groups[0].physical_reclaimable_bytes, 20_000_000);
    assert_eq!(report.reclaimable_bytes, 20_000_000);
    assert_eq!(report.physical_reclaimable_bytes, 20_000_000);
}

#[test]
fn collector_remediation_rejects_overlaps_symlinks_roots_and_supports_dry_run_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let db_dir = dir.path().join("db");
    let root = dir.path().join("scan_root");
    let sub = root.join("folder");
    fs::create_dir_all(&db_dir).unwrap();
    fs::create_dir_all(&sub).unwrap();
    let file_a = root.join("a.bin");
    let file_b = sub.join("b.bin");
    fs::write(&file_a, vec![1u8; 4096]).unwrap();
    fs::write(&file_b, vec![2u8; 2048]).unwrap();
    #[cfg(unix)]
    let link = root.join("link.bin");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&file_a, &link).unwrap();

    let db = Database::new_unchecked_for_test(&db_dir).unwrap();
    let allowed = vec![root.clone()];

    // Empty batch and empty allowed_roots still return Err
    assert!(
        remediate_collector_paths(
            &[],
            CollectorAction::Delete,
            true,
            crate::product::ProductKind::FinderStat,
            &db,
            &allowed,
        )
        .is_err()
    );
    assert!(
        remediate_collector_paths(
            std::slice::from_ref(&file_a),
            CollectorAction::Delete,
            true,
            crate::product::ProductKind::FinderStat,
            &db,
            &[],
        )
        .is_err()
    );

    // Reject root itself as a per-item failure inside outcome.results
    let root_out = remediate_collector_paths(
        std::slice::from_ref(&root),
        CollectorAction::Delete,
        true,
        crate::product::ProductKind::FinderStat,
        &db,
        &allowed,
    )
    .unwrap();
    assert_eq!(root_out.succeeded, 0);
    assert_eq!(root_out.failed, 1);
    assert!(root_out.results[0].skipped);
    assert!(!root_out.results[0].succeeded);
    assert!(root_out.results[0].error.is_some());

    // Reject overlapping parent + child without deleting either
    let overlap_out = remediate_collector_paths(
        &[sub.clone(), file_b.clone()],
        CollectorAction::Delete,
        true,
        crate::product::ProductKind::FinderStat,
        &db,
        &allowed,
    )
    .unwrap();
    assert_eq!(overlap_out.succeeded, 0);
    assert_eq!(overlap_out.failed, 2);
    assert!(
        overlap_out
            .results
            .iter()
            .all(|r| !r.succeeded && r.skipped)
    );

    // Reject symlink as per-item failure
    #[cfg(unix)]
    {
        let sym_out = remediate_collector_paths(
            std::slice::from_ref(&link),
            CollectorAction::Delete,
            true,
            crate::product::ProductKind::FinderStat,
            &db,
            &allowed,
        )
        .unwrap();
        assert_eq!(sym_out.succeeded, 0);
        assert_eq!(sym_out.failed, 1);
        assert!(sym_out.results[0].skipped);
        assert!(!sym_out.results[0].succeeded);
    }

    // Mixed batch: missing + symlink + valid file proceeds on valid file and records per-item failures
    let missing = root.join("does_not_exist.bin");
    let mixed = remediate_collector_paths(
        &[missing, file_b.clone()],
        CollectorAction::Delete,
        false,
        crate::product::ProductKind::FinderStat,
        &db,
        &allowed,
    )
    .unwrap();
    assert_eq!(mixed.succeeded, 1);
    assert_eq!(mixed.failed, 1);
    assert_eq!(mixed.freed_bytes, 2048);
    assert!(!file_b.exists());
    assert!(
        mixed
            .results
            .iter()
            .any(|r| !r.succeeded && r.skipped && r.freed_bytes == 0)
    );
    assert!(
        mixed
            .results
            .iter()
            .any(|r| r.succeeded && !r.skipped && r.freed_bytes == 2048)
    );

    // Dry-run succeeds without deleting file_a
    let dry = remediate_collector_paths(
        std::slice::from_ref(&file_a),
        CollectorAction::Delete,
        true,
        crate::product::ProductKind::FinderStat,
        &db,
        &allowed,
    )
    .unwrap();
    assert_eq!(dry.succeeded, 1);
    assert_eq!(dry.freed_bytes, 4096);
    assert_eq!(dry.results[0].freed_bytes, 4096);
    assert!(!dry.results[0].skipped);
    assert!(file_a.exists());

    // Live delete removes file_a and records journal entry
    let live = remediate_collector_paths(
        std::slice::from_ref(&file_a),
        CollectorAction::Delete,
        false,
        crate::product::ProductKind::FinderStat,
        &db,
        &allowed,
    )
    .unwrap();
    assert_eq!(live.succeeded, 1);
    assert_eq!(live.results[0].freed_bytes, 4096);
    assert!(!file_a.exists());
    assert!(!db.list_journal(10).unwrap().is_empty());
}

#[test]
fn perceptual_image_and_video_recycle_and_delete_allow_different_sizes_while_exact_rejects() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let keeper_img = root.join("keeper.png");
    let target_img_rec = root.join("small_copy.jpg");
    let target_img_del = root.join("tiny_copy.jpg");
    let keeper_vid = root.join("master.mkv");
    let target_vid_del = root.join("reencode.mp4");

    fs::write(&keeper_img, vec![1u8; 8192]).unwrap();
    fs::write(&target_img_rec, vec![2u8; 2048]).unwrap();
    fs::write(&target_img_del, vec![3u8; 1024]).unwrap();
    fs::write(&keeper_vid, vec![4u8; 16384]).unwrap();
    fs::write(&target_vid_del, vec![5u8; 4096]).unwrap();

    let platform = MockPlatform::default();

    // Exact mode MUST still reject size mismatch.
    let exact_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: true,
        scan_root: root.to_string_lossy().into_owned(),
        mode: DedupeMode::Exact,
        operations: vec![RemediationOp {
            group_id: "g-exact".to_string(),
            keeper_path: keeper_img.to_string_lossy().into_owned(),
            target_paths: vec![target_img_del.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let exact_plan = plan_remediation(&exact_req, &platform).unwrap();
    assert!(!exact_plan.items[0].eligible);
    assert!(
        exact_plan.items[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("size differs")
    );

    // Image mode Hardlink/Reflink MUST still reject size mismatch.
    let img_hl_req = RemediationRequest {
        action: RemediationAction::Hardlink,
        dry_run: true,
        scan_root: root.to_string_lossy().into_owned(),
        mode: DedupeMode::Image,
        operations: vec![RemediationOp {
            group_id: "g-imghl".to_string(),
            keeper_path: keeper_img.to_string_lossy().into_owned(),
            target_paths: vec![target_img_del.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let img_hl_plan = plan_remediation(&img_hl_req, &platform).unwrap();
    assert!(!img_hl_plan.items[0].eligible);

    // Image mode Recycle succeeds with different sizes!
    let img_recycle_req = RemediationRequest {
        action: RemediationAction::Recycle,
        dry_run: false,
        create_recycle_if_missing: true,
        scan_root: root.to_string_lossy().into_owned(),
        product: crate::product::ProductKind::SynDirStat,
        mode: DedupeMode::Image,
        operations: vec![RemediationOp {
            group_id: "g-img-rec".to_string(),
            keeper_path: keeper_img.to_string_lossy().into_owned(),
            target_paths: vec![target_img_rec.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let img_rec_out = execute_remediation(&img_recycle_req, &platform, None).unwrap();
    assert_eq!(img_rec_out.succeeded, 1);
    assert_eq!(img_rec_out.failed, 0);
    assert!(!target_img_rec.exists());
    assert!(keeper_img.exists());

    // Image mode Delete succeeds with different sizes!
    let img_del_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: true,
        scan_root: root.to_string_lossy().into_owned(),
        mode: DedupeMode::Image,
        operations: vec![RemediationOp {
            group_id: "g-img-del".to_string(),
            keeper_path: keeper_img.to_string_lossy().into_owned(),
            target_paths: vec![target_img_del.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let img_del_out = execute_remediation(&img_del_req, &platform, None).unwrap();
    assert_eq!(img_del_out.succeeded, 1);
    assert!(!target_img_del.exists());

    // Video mode Delete succeeds with different sizes!
    let vid_del_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: true,
        scan_root: root.to_string_lossy().into_owned(),
        mode: DedupeMode::Video,
        operations: vec![RemediationOp {
            group_id: "g-vid-del".to_string(),
            keeper_path: keeper_vid.to_string_lossy().into_owned(),
            target_paths: vec![target_vid_del.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let vid_del_out = execute_remediation(&vid_del_req, &platform, None).unwrap();
    assert_eq!(vid_del_out.succeeded, 1);
    assert!(!target_vid_del.exists());
}

#[test]
fn protected_root_guards_block_os_home_windows_and_synology_paths_for_all_actions() {
    for dangerous in [
        "/",
        "/System",
        "/Library",
        "/Applications",
        "/Users",
        "/Volumes",
        "/private/var",
        "/etc",
        "/usr",
        "/var",
        "/home",
        "/root",
        "/System/Volumes/Data",
        "/System/Volumes/Data/Users",
        "/volume1",
        "/volume1/media",
        r"C:\",
        r"D:\",
        r"E:\Windows",
        r"C:\Program Files",
        r"C:\Program Files (x86)",
        r"D:\ProgramData",
        r"C:\Users",
        r"D:\Users\alice",
        r"C:\System Volume Information",
    ] {
        for verb in ["recycle", "delete", "hardlink", "reflink"] {
            assert!(
                check_protected_root_target(Path::new(dangerous), "", verb).is_err(),
                "expected {dangerous} to be blocked for {verb}"
            );
        }
    }

    if let Some(home) = std::env::var_os("HOME") {
        let home_path = PathBuf::from(home);
        assert!(
            check_protected_root_target(&home_path, "", "recycle").is_err(),
            "user HOME must always be protected"
        );
    }
}

#[test]
fn photos_library_items_are_locked_and_blocked_from_remediation_and_collector() {
    let tmp = TempDir::new().unwrap();
    let photos_orig = tmp
        .path()
        .join("Pictures/Photos Library.photoslibrary/originals/0/IMG_0001.JPG");
    let outside_copy = tmp.path().join("Pictures/Exports/IMG_0001.JPG");
    fs::create_dir_all(photos_orig.parent().unwrap()).unwrap();
    fs::create_dir_all(outside_copy.parent().unwrap()).unwrap();
    fs::write(&photos_orig, b"same-photo-bytes").unwrap();
    fs::write(&outside_copy, b"same-photo-bytes").unwrap();

    assert!(is_inside_photos_library(&photos_orig));
    assert!(!is_inside_photos_library(&outside_copy));
    assert!(
        check_protected_root_target(&photos_orig, "", "recycle")
            .unwrap_err()
            .contains("apple-photos-dedupe")
    );

    let mut report = DuplicateReport {
        mode: DedupeMode::Exact,
        groups: vec![DuplicateGroup {
            id: "g1".to_string(),
            kind: DedupeGroupKind::File,
            hash: "h1".to_string(),
            size: 16,
            items: vec![
                DuplicateItem::new(
                    outside_copy.to_string_lossy().into_owned(),
                    "IMG_0001.JPG".to_string(),
                    16,
                    16,
                    100,
                    1,
                    1,
                    false,
                ),
                DuplicateItem::new(
                    photos_orig.to_string_lossy().into_owned(),
                    "IMG_0001.JPG".to_string(),
                    16,
                    16,
                    200,
                    1,
                    2,
                    false,
                ),
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    apply_keep_policy(&mut report, &KeepPolicy::default());
    let photos_item = report.groups[0]
        .items
        .iter()
        .find(|i| i.path.contains(".photoslibrary"))
        .unwrap();
    assert!(photos_item.locked_keeper);
    assert!(photos_item.is_keeper);

    let db = Database::new_unchecked_for_test(&tmp.path().join("db")).unwrap();
    let outcome = remediate_collector_paths(
        std::slice::from_ref(&photos_orig),
        CollectorAction::Trash,
        true,
        crate::product::ProductKind::FinderStat,
        &db,
        &[tmp.path().to_path_buf()],
    )
    .unwrap();
    assert_eq!(outcome.succeeded, 0);
    assert_eq!(outcome.failed, 1);
    assert!(
        outcome.results[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("apple-photos-dedupe")
    );
}

#[cfg(unix)]
#[test]
fn ostree_symlink_above_scan_root_is_allowed_while_symlink_inside_scan_root_is_rejected() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    // Simulate OSTree /var/home + /home -> /var/home
    let var_home = tmp.path().join("var_home/alice/photos");
    fs::create_dir_all(&var_home).unwrap();
    let home_link = tmp.path().join("home_link");
    symlink(tmp.path().join("var_home"), &home_link).unwrap();

    let scan_root_via_link = home_link.join("alice/photos");
    let keeper = scan_root_via_link.join("keeper.jpg");
    let target = scan_root_via_link.join("dup.jpg");
    fs::write(&keeper, b"photo-bytes").unwrap();
    fs::write(&target, b"photo-bytes").unwrap();

    let platform = MockPlatform::default();
    let req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: false,
        confirm_permanent: true,
        scan_root: scan_root_via_link.to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-ostree".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![target.to_string_lossy().into_owned()],
        }],
        ..Default::default()
    };
    let out = execute_remediation(&req, &platform, None).unwrap();
    assert_eq!(out.succeeded, 1);
    assert!(!target.exists());
    assert!(keeper.exists());

    // Symlink INSIDE scan_root must still be rejected!
    let real_sub = var_home.join("real_sub");
    fs::create_dir_all(&real_sub).unwrap();
    let inner_file = real_sub.join("f.jpg");
    fs::write(&inner_file, b"photo-bytes").unwrap();
    let sym_sub = var_home.join("sym_sub");
    symlink(&real_sub, &sym_sub).unwrap();
    let bad_req = RemediationRequest {
        action: RemediationAction::Delete,
        dry_run: true,
        confirm_permanent: true,
        scan_root: scan_root_via_link.to_string_lossy().into_owned(),
        operations: vec![RemediationOp {
            group_id: "g-inner-sym".to_string(),
            keeper_path: keeper.to_string_lossy().into_owned(),
            target_paths: vec![
                scan_root_via_link
                    .join("sym_sub/f.jpg")
                    .to_string_lossy()
                    .into_owned(),
            ],
        }],
        ..Default::default()
    };
    assert!(plan_remediation(&bad_req, &platform).is_err());
}
