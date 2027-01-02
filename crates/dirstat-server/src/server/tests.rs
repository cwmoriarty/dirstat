use std::fs;
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use dirstat_scan::db::Database;
use dirstat_scan::platform::RealPlatform;
use dirstat_scan::product::ProductKind;
use dirstat_scan::scanner::Scanner;
use flate2::read::GzDecoder;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::middleware::same_origin_with_dev_cors;
use super::remediate::apply_remediation_outcome_to_report;
use super::{AppState, build_router};
use dirstat_scan::models::{DedupeGroupKind, DuplicateReport, ScanOptions, ScanSnapshot};
use dirstat_scan::remediate::{RemediationAction, RemediationOutcome};

fn test_app() -> (TempDir, Arc<AppState>, Router) {
    let dir = TempDir::new().expect("create temp dir");
    let db_dir = dir.path().join("db");
    fs::create_dir_all(&db_dir).expect("create db dir");
    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).expect("init db"));
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::new(db, scanner, env!("CARGO_PKG_VERSION"));
    let router = build_router(Arc::clone(&state));
    (dir, state, router)
}

async fn send(router: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let resp = router.clone().oneshot(req).await.expect("oneshot request");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes()
        .to_vec();
    (status, headers, bytes)
}

async fn send_json(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    cookie: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "localhost:8742");
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let req = if let Some(val) = body {
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(val.to_string()))
            .expect("build request")
    } else {
        builder.body(Body::empty()).expect("build request")
    };
    let (status, headers, bytes) = send(router, req).await;
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, parsed)
}

async fn wait_for_scan_done(router: &Router, cookie: Option<&str>, prev_id: Option<&str>) {
    for _ in 0..200 {
        let (status, _, body) =
            send_json(router, Method::GET, "/api/scan/status", None, cookie).await;
        if status == StatusCode::OK
            && body["active"] == false
            && body["has_result"] == true
            && prev_id.is_none_or(|p| body["snapshot_id"].as_str() != Some(p))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for scan completion");
}

#[tokio::test]
async fn csrf_rejects_cross_origin_mutating_requests() {
    let (_dir, _state, router) = test_app();

    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/scan")
        .header(header::HOST, "localhost:8742")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"path":"/tmp"}"#))
        .unwrap();
    let (status, _, _) = send(&router, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let req_ref = Request::builder()
        .method(Method::POST)
        .uri("/api/scan")
        .header(header::HOST, "localhost:8742")
        .header(header::REFERER, "https://evil.example/attack.html")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"path":"/tmp"}"#))
        .unwrap();
    let (status_ref, _, _) = send(&router, req_ref).await;
    assert_eq!(status_ref, StatusCode::FORBIDDEN);

    // Strict host:port matching rejects port mismatches by default.
    let req_port_mismatch = Request::builder()
        .method(Method::POST)
        .uri("/api/scan")
        .header(header::HOST, "localhost:8742")
        .header(header::ORIGIN, "http://localhost:5173")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"path":"relative/invalid"}"#))
        .unwrap();
    let (status_mismatch, _, _) = send(&router, req_port_mismatch).await;
    assert_eq!(status_mismatch, StatusCode::FORBIDDEN);

    // Exact host:port match passes CSRF and reaches handler validation.
    let req_same_origin = Request::builder()
        .method(Method::POST)
        .uri("/api/scan")
        .header(header::HOST, "localhost:8742")
        .header(header::ORIGIN, "http://localhost:8742")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"path":"relative/invalid"}"#))
        .unwrap();
    let (status_same, _, _) = send(&router, req_same_origin).await;
    assert_eq!(status_same, StatusCode::BAD_REQUEST);

    // Dev CORS opt-in allows port mismatch on same hostname.
    let mut dev_headers = axum::http::HeaderMap::new();
    dev_headers.insert(header::HOST, "localhost:8742".parse().unwrap());
    dev_headers.insert(header::ORIGIN, "http://localhost:5173".parse().unwrap());
    assert!(!same_origin_with_dev_cors(&dev_headers, false));
    assert!(same_origin_with_dev_cors(&dev_headers, true));

    // Sec-Fetch-Site: same-site is rejected; same-origin and none are accepted.
    let req_same_site = Request::builder()
        .method(Method::POST)
        .uri("/api/scan")
        .header(header::HOST, "localhost:8742")
        .header("sec-fetch-site", "same-site")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"path":"relative/invalid"}"#))
        .unwrap();
    let (status_same_site, _, _) = send(&router, req_same_site).await;
    assert_eq!(status_same_site, StatusCode::FORBIDDEN);

    let req_sf_same_origin = Request::builder()
        .method(Method::POST)
        .uri("/api/scan")
        .header(header::HOST, "localhost:8742")
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"path":"relative/invalid"}"#))
        .unwrap();
    let (status_sf_ok, _, _) = send(&router, req_sf_same_origin).await;
    assert_eq!(status_sf_ok, StatusCode::BAD_REQUEST);

    let req_sf_none = Request::builder()
        .method(Method::POST)
        .uri("/api/scan")
        .header(header::HOST, "localhost:8742")
        .header("sec-fetch-site", "none")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"path":"relative/invalid"}"#))
        .unwrap();
    let (status_sf_none, _, _) = send(&router, req_sf_none).await;
    assert_eq!(status_sf_none, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn auth_flow_lock_login_and_unlock() {
    let (_dir, _state, router) = test_app();

    let (st, _, body) = send_json(&router, Method::GET, "/api/auth/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["authenticated"], true);

    let (st, headers, body) = send_json(
        &router,
        Method::POST,
        "/api/auth/password",
        Some(json!({ "current_password": "", "new_password": "secret123" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["enabled"], true);
    let set_cookie = headers
        .get(header::SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("sds_session="));
    assert!(set_cookie.contains("HttpOnly"));

    let (st, _, body) = send_json(&router, Method::GET, "/api/volumes", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "auth_required");

    let (st, _, _) = send_json(&router, Method::GET, "/api/health", None, None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/auth/login",
        Some(json!({ "password": "wrong-password" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, headers, _) = send_json(
        &router,
        Method::POST,
        "/api/auth/login",
        Some(json!({ "password": "secret123" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cookie_header = headers
        .get(header::SET_COOKIE)
        .expect("login cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let (st, _, body) = send_json(
        &router,
        Method::GET,
        "/api/volumes",
        None,
        Some(&cookie_header),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(body["volumes"].is_array());

    let (st, _, body) = send_json(
        &router,
        Method::POST,
        "/api/auth/password",
        Some(json!({ "current_password": "secret123", "new_password": "" })),
        Some(&cookie_header),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["enabled"], false);

    let (st, _, _) = send_json(&router, Method::GET, "/api/volumes", None, None).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn scan_etag_bloat_history_compare_and_gzip() {
    let (dir, _state, router) = test_app();
    let target = dir.path().join("nas_root");
    fs::create_dir_all(target.join("media")).unwrap();
    fs::create_dir_all(target.join("#recycle")).unwrap();
    fs::create_dir_all(target.join("@eaDir")).unwrap();
    fs::write(target.join("media/video.mkv"), vec![1u8; 4096]).unwrap();
    fs::write(target.join("#recycle/old.bin"), vec![2u8; 2048]).unwrap();
    fs::write(target.join("@eaDir/thumb.jpg"), vec![3u8; 512]).unwrap();

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": target })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let (st, headers, latest1) =
        send_json(&router, Method::GET, "/api/scan/latest", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let snap1_id = latest1["id"].as_str().unwrap().to_string();
    let etag = headers
        .get(header::ETAG)
        .expect("ETag header")
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(etag, format!("W/\"{snap1_id}-2000-auto\""));

    let req_304 = Request::builder()
        .method(Method::GET)
        .uri("/api/scan/latest")
        .header(header::HOST, "localhost:8742")
        .header(header::IF_NONE_MATCH, etag.as_str())
        .body(Body::empty())
        .unwrap();
    let (st_304, _, _) = send(&router, req_304).await;
    assert_eq!(st_304, StatusCode::NOT_MODIFIED);

    let req_gz = Request::builder()
        .method(Method::GET)
        .uri("/api/scan/latest")
        .header(header::HOST, "localhost:8742")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap();
    let (st_gz, hdr_gz, body_gz) = send(&router, req_gz).await;
    assert_eq!(st_gz, StatusCode::OK);
    assert_eq!(hdr_gz.get(header::CONTENT_ENCODING).unwrap(), "gzip");
    let mut decoded = String::new();
    GzDecoder::new(body_gz.as_slice())
        .read_to_string(&mut decoded)
        .expect("valid gzip payload");
    let decoded_json: Value = serde_json::from_str(&decoded).expect("valid json inside gzip");
    assert_eq!(decoded_json["id"], snap1_id);

    let (st, _, bloat) = send_json(&router, Method::GET, "/api/bloat", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bloat["snapshot_id"], snap1_id);
    assert!(bloat["pools"].as_array().is_some_and(|p| !p.is_empty()));
    assert!(
        bloat["bloat_report"]["entries"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
    );

    fs::write(target.join("media/new_file.dat"), vec![9u8; 8192]).unwrap();
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": target })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, Some(&snap1_id)).await;

    let (st, _, latest2) = send_json(&router, Method::GET, "/api/scan/latest", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let snap2_id = latest2["id"].as_str().unwrap().to_string();
    assert_ne!(snap1_id, snap2_id);

    let (st, _, diff) = send_json(
        &router,
        Method::POST,
        "/api/history/compare",
        Some(json!({ "base_id": snap1_id, "target_id": snap2_id })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(diff["created_count"].as_u64().unwrap() >= 1);

    let req_csv = Request::builder()
        .method(Method::GET)
        .uri("/api/export?format=csv")
        .header(header::HOST, "localhost:8742")
        .body(Body::empty())
        .unwrap();
    let (st_csv, hdr_csv, body_csv) = send(&router, req_csv).await;
    assert_eq!(st_csv, StatusCode::OK);
    assert!(
        hdr_csv
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    let csv_str = String::from_utf8(body_csv).unwrap();
    assert!(
        csv_str.starts_with("Path,Name,Type,Size_Bytes,Allocated_Bytes,Files,Folders,Modified")
    );
}

#[tokio::test]
async fn milestone_1_dedupe_rank_remediate_and_journal_cycle() {
    let (dir, _state, router) = test_app();
    let root = dir.path().join("share");
    let dir_a = root.join("alpha");
    let dir_b = root.join("beta");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    let payload = vec![0x5Au8; 70 * 1024];
    let file_a = dir_a.join("dup.bin");
    let file_b = dir_b.join("dup.bin");
    fs::write(&file_a, &payload).unwrap();
    fs::write(&file_b, &payload).unwrap();
    // Distinct sibling files keep alpha/beta from collapsing into a whole-folder duplicate group.
    fs::write(dir_a.join("unique_a.txt"), b"only in alpha").unwrap();
    fs::write(dir_b.join("unique_b.txt"), b"only in beta").unwrap();

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let (st, _, report) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({ "min_size": 1024 })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(report["groups_count"], 1);

    let (st, _, ranked) = send_json(
        &router,
        Method::POST,
        "/api/duplicates/rank",
        Some(json!({ "preferred_roots": [dir_b.to_string_lossy()] })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let group = &ranked["groups"][0];
    let group_id = group["id"].as_str().unwrap().to_string();
    let items = group["items"].as_array().unwrap();
    let keeper = items
        .iter()
        .find(|it| it["is_keeper"] == true)
        .expect("keeper item");
    assert_eq!(keeper["path"], file_b.to_string_lossy().as_ref());

    let (st, _, plan) = send_json(
        &router,
        Method::POST,
        "/api/remediate/plan",
        Some(json!({
            "action": "recycle",
            "create_recycle_if_missing": true,
            "scan_root": root,
            "operations": [{
                "group_id": group_id,
                "keeper_path": file_b,
                "target_paths": [file_a]
            }]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(plan["eligible_count"], 1);

    let (st, _, dry_outcome) = send_json(
        &router,
        Method::POST,
        "/api/remediate/execute",
        Some(json!({
            "action": "recycle",
            "dry_run": true,
            "create_recycle_if_missing": true,
            "scan_root": root,
            "operations": [{
                "group_id": group_id,
                "keeper_path": file_b,
                "target_paths": [file_a]
            }]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dry_outcome["dry_run"], true);
    assert!(file_a.exists(), "dry_run must not move target file");

    let (st, _, real_outcome) = send_json(
        &router,
        Method::POST,
        "/api/remediate/execute",
        Some(json!({
            "action": "recycle",
            "dry_run": false,
            "create_recycle_if_missing": true,
            "scan_root": root,
            "operations": [{
                "group_id": group_id,
                "keeper_path": file_b,
                "target_paths": [file_a]
            }]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(real_outcome["dry_run"], false);
    assert_eq!(real_outcome["succeeded"], 1);
    assert!(
        !file_a.exists(),
        "recycled target should be moved to #recycle"
    );
    assert!(file_b.exists(), "keeper must remain untouched");

    let (st, _, journal) =
        send_json(&router, Method::GET, "/api/remediate/journal", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let entries = journal["entries"].as_array().unwrap();
    assert!(entries.len() >= 2);

    // Re-ranking after live recycle must NOT resurrect the recycled target.
    let (st, _, ranked_after) = send_json(
        &router,
        Method::POST,
        "/api/duplicates/rank",
        Some(json!({ "preferred_roots": [dir_b.to_string_lossy()] })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ranked_after["groups_count"], 0);
    assert!(ranked_after["groups"].as_array().unwrap().is_empty());
    assert_eq!(ranked_after["reclaimable_bytes"], 0);
    assert_eq!(ranked_after["duplicate_files_count"], 0);
}

#[tokio::test]
async fn explicit_snapshot_id_prefers_in_memory_latest_result_over_sqlite() {
    use dirstat_scan::models::BloatReport;
    use dirstat_scan::tree::ScanTree;

    let (dir, state, router) = test_app();
    let root = dir.path().join("inmem_root");
    fs::create_dir_all(&root).unwrap();
    let payload = vec![0x3Cu8; 70 * 1024];
    fs::write(root.join("a.bin"), &payload).unwrap();
    fs::write(root.join("b.bin"), &payload).unwrap();

    let snap = state
        .scanner
        .scan_path(&root, ScanOptions::default())
        .unwrap();
    let snap_id = snap.id.clone();

    // Save an empty-tree stub under the SAME snapshot ID in SQLite while keeping the full
    // lossless ScanTree in `state.scanner.latest_result()`.
    let sqlite_stub = ScanSnapshot {
        id: snap_id.clone(),
        created_at: snap.created_at.clone(),
        volume_path: snap.volume_path.clone(),
        root_path: snap.root_path.clone(),
        total_bytes: 0,
        total_allocated: 0,
        total_files: 0,
        total_dirs: 0,
        duration_secs: 0.0,
        recycle_bytes: 0,
        syno_meta_bytes: 0,
        hardlink_saved_bytes: 0,
        cloud_only_files: 0,
        cloud_only_bytes: 0,
        inaccessible_dirs: 0,
        access_errors: Vec::new(),
        extensions: Vec::new(),
        volume_info: None,
        btrfs_info: None,
        bloat_report: BloatReport::default(),
        tree: Arc::new(ScanTree::default()),
    };
    state.db.save_snapshot(&sqlite_stub).unwrap();
    state.scanner.set_latest_result(snap);

    let (st, _, dedupe) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({ "snapshot_id": snap_id, "min_size": 1024 })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        dedupe["groups_count"], 1,
        "handle_duplicates with explicit snapshot_id must use in-memory latest_result"
    );

    let (st, _, hist) = send_json(
        &router,
        Method::GET,
        &format!("/api/history/{snap_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist["total_files"], 2);

    let (st, _, bloat) = send_json(
        &router,
        Method::GET,
        &format!("/api/bloat?snapshot_id={snap_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bloat["snapshot_id"], snap_id);

    let (st_csv, _, body_csv) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/export?id={snap_id}&format=csv"))
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_csv, StatusCode::OK);
    let csv_text = String::from_utf8(body_csv).unwrap();
    assert!(csv_text.contains("a.bin"));
    assert!(csv_text.contains("b.bin"));
}

#[test]
fn apply_remediation_outcome_updates_hardlink_and_reflink_report_state() {
    use dirstat_scan::models::{DuplicateGroup, DuplicateItem};
    use dirstat_scan::remediate::ItemOutcome;

    let mk_item = |path: &str, is_keeper: bool| DuplicateItem {
        path: path.to_string(),
        name: path.rsplit('/').next().unwrap_or(path).to_string(),
        size: 1000,
        allocated: 1000,
        mtime: 100,
        dev: 1,
        ino: 1,
        shared_extents: false,
        in_recycle: false,
        is_keeper,
        locked_keeper: false,
        ..Default::default()
    };

    let mut report = DuplicateReport {
        groups_count: 1,
        file_groups_count: 1,
        duplicate_files_count: 2,
        reclaimable_bytes: 2000,
        physical_reclaimable_bytes: 2000,
        groups: vec![DuplicateGroup {
            id: "g1".to_string(),
            kind: DedupeGroupKind::File,
            hash: "h".to_string(),
            size: 1000,
            reclaimable_bytes: 2000,
            physical_reclaimable_bytes: 2000,
            already_reflinked: false,
            items: vec![
                mk_item("/vol/k.bin", true),
                mk_item("/vol/t1.bin", false),
                mk_item("/vol/t2.bin", false),
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    // Partial reflink: marks keeper + t1 shared, reduces physical_reclaimable_bytes to 1000.
    let partial_reflink = RemediationOutcome {
        dry_run: false,
        succeeded: 1,
        failed: 0,
        apparent_bytes: 1000,
        physical_freed_bytes: 1000,
        results: vec![ItemOutcome {
            group_id: "g1".to_string(),
            keeper_path: "/vol/k.bin".to_string(),
            target_path: "/vol/t1.bin".to_string(),
            dest_path: None,
            succeeded: true,
            skipped: false,
            apparent_bytes: 1000,
            physical_freed_bytes: 1000,
            error: None,
        }],
    };
    apply_remediation_outcome_to_report(&mut report, RemediationAction::Reflink, &partial_reflink);
    assert!(!report.groups[0].already_reflinked);
    assert!(report.groups[0].items[0].shared_extents);
    assert!(report.groups[0].items[1].shared_extents);
    assert!(!report.groups[0].items[2].shared_extents);
    assert_eq!(report.physical_reclaimable_bytes, 1000);

    // Hardlink t2 into keeper: removes t2, leaves 2 items [k, t1] which are both shared -> 0 physical.
    let hardlink_t2 = RemediationOutcome {
        dry_run: false,
        succeeded: 1,
        failed: 0,
        apparent_bytes: 1000,
        physical_freed_bytes: 1000,
        results: vec![ItemOutcome {
            group_id: "g1".to_string(),
            keeper_path: "/vol/k.bin".to_string(),
            target_path: "/vol/t2.bin".to_string(),
            dest_path: None,
            succeeded: true,
            skipped: false,
            apparent_bytes: 1000,
            physical_freed_bytes: 1000,
            error: None,
        }],
    };
    apply_remediation_outcome_to_report(&mut report, RemediationAction::Hardlink, &hardlink_t2);
    assert_eq!(report.groups[0].items.len(), 2);
    assert_eq!(report.duplicate_files_count, 1);
    assert_eq!(report.reclaimable_bytes, 1000);
    assert_eq!(report.physical_reclaimable_bytes, 0);
}

#[tokio::test]
async fn alerts_test_posts_slack_discord_json_to_mock_listener() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let webhook_url = format!("http://{addr}/webhook");

    // Loopback webhook must be blocked by default.
    let default_state = AppState::with_options_and_config(
        Arc::clone(&db),
        Arc::clone(&scanner),
        None,
        None,
        Vec::new(),
        false,
        env!("CARGO_PKG_VERSION"),
    );
    let default_router = build_router(default_state);
    let (st_blocked, _, err_blocked) = send_json(
        &default_router,
        Method::POST,
        "/api/alerts/test",
        Some(json!({ "webhook_url": webhook_url })),
        None,
    )
    .await;
    assert_eq!(st_blocked, StatusCode::BAD_REQUEST);
    assert!(
        err_blocked["error"]
            .as_str()
            .is_some_and(|s| s.contains("blocked"))
    );

    let local_allowed_state = AppState::with_options_and_config(
        db,
        scanner,
        None,
        None,
        Vec::new(),
        true,
        env!("CARGO_PKG_VERSION"),
    );
    let router = build_router(local_allowed_state);

    let server_task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let mut total = 0usize;
        loop {
            let n = sock.read(&mut buf[total..]).await.unwrap();
            if n == 0 {
                break;
            }
            total += n;
            if let Some(pos) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr = std::str::from_utf8(&buf[..pos]).unwrap_or("");
                let content_len = hdr
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                let body_start = pos + 4;
                if total >= body_start + content_len {
                    let body = String::from_utf8_lossy(&buf[body_start..body_start + content_len])
                        .into_owned();
                    sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await
                        .unwrap();
                    return body;
                }
            }
        }
        String::new()
    });

    let webhook_url = format!("http://{addr}/webhook");
    let (st, _, body) = send_json(
        &router,
        Method::POST,
        "/api/alerts/test",
        Some(json!({ "webhook_url": webhook_url })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["success"], true);

    let received = server_task.await.unwrap();
    let payload: Value = serde_json::from_str(&received).expect("valid webhook json");
    assert_eq!(payload["event"], "test");
    assert_eq!(payload["app"], "SynDirStat");
    assert!(payload["text"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(payload["content"].as_str().is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn web_dir_serves_spa_and_api_fallback_returns_json_404() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    let web_dir = dir.path().join("web");
    fs::create_dir_all(&db_dir).unwrap();
    fs::create_dir_all(web_dir.join("assets")).unwrap();
    fs::write(
        web_dir.join("index.html"),
        "<html><body>SynDirStat</body></html>",
    )
    .unwrap();
    fs::write(web_dir.join("assets/app.js"), "console.log('ok');").unwrap();

    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::with_options(db, scanner, None, Some(web_dir), env!("CARGO_PKG_VERSION"));
    let router = build_router(state);

    let (st, hdr, body) = send(
        &router,
        Request::builder()
            .uri("/duplicates")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        hdr.get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(String::from_utf8_lossy(&body).contains("SynDirStat"));

    let (st_js, hdr_js, _) = send(
        &router,
        Request::builder()
            .uri("/assets/app.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_js, StatusCode::OK);
    assert!(
        hdr_js
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("immutable")
    );

    let (st_api, _, body_api) =
        send_json(&router, Method::GET, "/api/does_not_exist", None, None).await;
    assert_eq!(st_api, StatusCode::NOT_FOUND);
    assert_eq!(body_api["error"], "API endpoint not found");
}

#[tokio::test]
async fn schedules_settings_history_prune_and_sse_smoke() {
    let (dir, _state, router) = test_app();
    let scan_dir = dir.path().join("sched_target");
    fs::create_dir_all(&scan_dir).unwrap();
    fs::write(scan_dir.join("data.bin"), vec![7u8; 512]).unwrap();

    // Settings validation + save.
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/settings",
        Some(json!({ "alerts": { "webhook_url": "ftp://bad" } })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, saved_settings) = send_json(
        &router,
        Method::POST,
        "/api/settings",
        Some(json!({
            "theme": "light",
            "exclude_patterns": ["  *.tmp  ", "*.tmp", "node_modules"],
            "alerts": { "webhook_url": "https://example.com/hook", "volume_percent_threshold": 150 }
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved_settings["settings"]["theme"], "light");
    assert_eq!(
        saved_settings["settings"]["exclude_patterns"],
        json!(["*.tmp", "node_modules"])
    );
    assert_eq!(
        saved_settings["settings"]["alerts"]["volume_percent_threshold"],
        100
    );

    let (st, _, got_settings) = send_json(&router, Method::GET, "/api/settings", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got_settings["theme"], "light");

    // Schedules CRUD + run.
    let (st, _, created_sched) = send_json(
        &router,
        Method::POST,
        "/api/schedules",
        Some(json!({ "path": scan_dir, "frequency": "daily", "hour": 4, "minute": 15, "enabled": true })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sched_id = created_sched["schedule"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(created_sched["schedule"]["next_run_at"].is_string());

    let (st, _, list_sched) = send_json(&router, Method::GET, "/api/schedules", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_sched["schedules"].as_array().unwrap().len(), 1);

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        &format!("/api/schedules/{sched_id}/run"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let (st, _, hist) = send_json(&router, Method::GET, "/api/history", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let snap_id = hist["snapshots"][0]["id"].as_str().unwrap().to_string();

    let (st, headers, _) = send_json(
        &router,
        Method::GET,
        &format!("/api/history/{snap_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let etag = headers
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let (st_304, _, _) = send(
        &router,
        Request::builder()
            .uri(format!("/api/history/{snap_id}"))
            .header(header::HOST, "localhost:8742")
            .header(header::IF_NONE_MATCH, etag)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_304, StatusCode::NOT_MODIFIED);

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/history/prune",
        Some(json!({ "retention_days": 0, "max_snapshots": 0 })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, _) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/history/{snap_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, _) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/schedules/{sched_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Dedupe rank 404 when no report cached, cancel endpoint, and SSE initial event.
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/duplicates/rank",
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, _) = send_json(&router, Method::POST, "/api/duplicates/cancel", None, None).await;
    assert_eq!(st, StatusCode::OK);

    let sse_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/duplicates/events")
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(sse_resp.headers().get(header::CONTENT_ENCODING).is_none());
    let first_frame = sse_resp
        .into_body()
        .frame()
        .await
        .expect("initial SSE frame")
        .expect("valid frame");
    let text = String::from_utf8_lossy(first_frame.data_ref().unwrap());
    assert!(text.contains("data:"));
}

#[tokio::test]
async fn embedded_web_dist_serves_index_and_accepts_class_color_mode() {
    let (_dir, _state, router) = test_app();

    if !super::embedded_web::EMBEDDED_ASSETS.is_empty() {
        let (st, hdr, body) = send(
            &router,
            Request::builder().uri("/").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(
            hdr.get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("DirStat") || html.contains("SynDirStat"));
        assert!(html.contains("<div id=\"root\">"));
    }

    let (st, _, saved) = send_json(
        &router,
        Method::POST,
        "/api/settings",
        Some(json!({ "treemap_color_by": "class" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(saved["settings"]["treemap_color_by"], "class");
}

fn url_encode_query_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn test_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn png_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&test_crc32(&crc_input).to_be_bytes());
    out
}

fn make_test_png(width: u32, height: u32) -> Vec<u8> {
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let mut png = Vec::from(b"\x89PNG\r\n\x1a\n".as_slice());
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // RGB
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));

    let mut raw_rows = Vec::with_capacity((width as usize * 3 + 1) * height as usize);
    for y in 0..height {
        raw_rows.push(0); // filter none
        let fy = y as f32 / height.max(1) as f32;
        for x in 0..width {
            let fx = x as f32 / width.max(1) as f32;
            let (r, g, b) = if fy < 0.45 {
                let dx = fx - 0.72;
                let dy = fy - 0.20;
                if dx * dx + dy * dy < 0.008 {
                    (255, 242, 160)
                } else {
                    (
                        (70.0 + 70.0 * fx) as u8,
                        (130.0 + 60.0 * (1.0 - fy)) as u8,
                        (210.0 + 35.0 * (1.0 - fy)) as u8,
                    )
                }
            } else if fy < 0.65 {
                let ridge = 0.45 + 0.14 * ((fx * 9.0).sin() * 0.5 + 0.5);
                if fy < ridge {
                    (115, 160, 215)
                } else {
                    (62, 74, 88)
                }
            } else if (0.15..0.32).contains(&fx) && (0.68..0.88).contains(&fy) {
                (175, 55, 45)
            } else {
                (
                    (45.0 + 30.0 * fx) as u8,
                    (125.0 + 40.0 * (1.0 - fy)) as u8,
                    48,
                )
            };
            raw_rows.extend_from_slice(&[r, g, b]);
        }
    }
    let mut enc = ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&raw_rows).unwrap();
    let idat = enc.finish().unwrap();
    png.extend_from_slice(&png_chunk(b"IDAT", &idat));
    png.extend_from_slice(&png_chunk(b"IEND", &[]));
    png
}

fn make_stored_zip(entry_name: &str, data: &[u8]) -> Vec<u8> {
    let crc = test_crc32(data);
    let size = data.len() as u32;
    let name_bytes = entry_name.as_bytes();
    let name_len = name_bytes.len() as u16;

    let mut out = Vec::new();
    // Local file header
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
    out.extend_from_slice(&0u16.to_le_bytes()); // time
    out.extend_from_slice(&0u16.to_le_bytes()); // date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(data);

    let cd_offset = out.len() as u32;
    // Central directory header
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version made by
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
    out.extend_from_slice(&0u16.to_le_bytes()); // time
    out.extend_from_slice(&0u16.to_le_bytes()); // date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out.extend_from_slice(&0u16.to_le_bytes()); // disk start
    out.extend_from_slice(&0u16.to_le_bytes()); // int attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // ext attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    out.extend_from_slice(name_bytes);

    let cd_size = (out.len() as u32) - cd_offset;
    // End of central directory
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[tokio::test]
async fn multi_mode_duplicates_supports_exact_image_video_and_archive() {
    let (dir, _state, router) = test_app();
    let root = dir.path().join("multi_tier");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();

    // Exact duplicates
    let exact_bytes = vec![0x42u8; 4096];
    fs::write(root.join("a/exact_a.bin"), &exact_bytes).unwrap();
    fs::write(root.join("b/exact_b.bin"), &exact_bytes).unwrap();

    // Image duplicates (different resolutions, identical visual content)
    let png_hi = make_test_png(128, 64);
    let png_lo = make_test_png(96, 48);
    fs::write(root.join("a/photo.png"), &png_hi).unwrap();
    fs::write(root.join("b/photo_small.png"), &png_lo).unwrap();

    // Archive + unpacked file duplicate
    let archived_payload = vec![0x7Au8; 2048];
    let zip_bytes = make_stored_zip("docs/manual.bin", &archived_payload);
    fs::write(root.join("a/bundle.zip"), &zip_bytes).unwrap();
    fs::write(root.join("b/manual.bin"), &archived_payload).unwrap();

    // Dummy video files so video mode exercises scan+dispatch cleanly even without ffmpeg
    fs::write(root.join("a/clip.mp4"), vec![0u8; 2048]).unwrap();
    fs::write(root.join("b/clip2.mp4"), vec![0u8; 2048]).unwrap();

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    // 1. Exact mode
    let (st, _, exact_rep) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({ "mode": "exact", "min_size": 1024 })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(exact_rep["mode"], "exact");
    assert!(exact_rep["groups_count"].as_u64().unwrap() >= 1);

    // 2. Image mode
    let (st, _, img_rep) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({
            "mode": "image",
            "image_params": { "hash_type": "p_hash", "similarity_pct": 90.0 }
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(img_rep["mode"], "image");
    assert_eq!(img_rep["groups_count"], 1);
    assert_eq!(img_rep["groups"][0]["kind"], "image");

    // 3. Removed archive mode is rejected cleanly
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({
            "mode": "archive",
            "min_size": 1024
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Video mode (enabled only when compiled with video-dedupe feature)
    let (st, _, vid_rep) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({
            "mode": "video",
            "video_params": { "hwaccel": "none", "min_size": 512 }
        })),
        None,
    )
    .await;
    if cfg!(feature = "video-dedupe") {
        assert_eq!(st, StatusCode::OK);
        assert_eq!(vid_rep["mode"], "video");
    } else {
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    }
}

#[tokio::test]
async fn media_capabilities_image_preview_and_path_confinement() {
    let (dir, _state, router) = test_app();
    let root = dir.path().join("media_root");
    let outside = dir.path().join("outside_secret");
    fs::create_dir_all(root.join("photos")).unwrap();
    fs::create_dir_all(root.join("@eaDir")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let png_bytes = make_test_png(200, 100);
    let img_path = root.join("photos/sample.png");
    fs::write(&img_path, &png_bytes).unwrap();

    let corrupt_jpg = root.join("photos/corrupt.jpg");
    let corrupt_bytes = b"\xFF\xD8\xFF\xE0not_a_real_jpeg_stream";
    fs::write(&corrupt_jpg, corrupt_bytes).unwrap();

    let txt_path = root.join("photos/notes.txt");
    fs::write(&txt_path, b"not an image").unwrap();

    let eadir_img = root.join("@eaDir/thumb.jpg");
    fs::write(&eadir_img, &png_bytes).unwrap();

    let secret_png = outside.join("secret.png");
    fs::write(&secret_png, &png_bytes).unwrap();

    #[cfg(unix)]
    let symlink_escape = {
        let link = root.join("photos/escape.png");
        std::os::unix::fs::symlink(&secret_png, &link).unwrap();
        link
    };

    // Scan root so it becomes an authorized snapshot root.
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    // Capabilities endpoint
    let (st, _, caps) =
        send_json(&router, Method::GET, "/api/media/capabilities", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(caps["ffmpeg_available"].is_boolean());
    assert!(caps["hwaccels"].is_array());
    assert!(caps["vaapi"].is_boolean());
    assert!(caps["qsv"].is_boolean());

    // Resized PNG preview (200x100 with max_dim=64 -> 64x32)
    let img_uri = format!(
        "/api/media/image?path={}&max_dim=64",
        url_encode_query_value(&img_path.to_string_lossy())
    );
    let (st, hdr, body) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&img_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdr.get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(
        hdr.get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=300"
    );
    assert_eq!(hdr.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(&body[..8], b"\x89PNG\r\n\x1a\n");
    let out_w = u32::from_be_bytes([body[16], body[17], body[18], body[19]]);
    let out_h = u32::from_be_bytes([body[20], body[21], body[22], body[23]]);
    assert_eq!((out_w, out_h), (64, 32));

    // raw=1 returns original bytes verbatim
    let raw_uri = format!(
        "/api/media/image?path={}&raw=1",
        url_encode_query_value(&img_path.to_string_lossy())
    );
    let (st_raw, _, body_raw) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&raw_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_raw, StatusCode::OK);
    assert_eq!(body_raw, png_bytes);

    // Corrupt JPEG returns 422 Unprocessable Entity by default (without raw=1)
    let corrupt_uri = format!(
        "/api/media/image?path={}",
        url_encode_query_value(&corrupt_jpg.to_string_lossy())
    );
    let (st_corrupt, _, _) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&corrupt_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_corrupt, StatusCode::UNPROCESSABLE_ENTITY);

    // Corrupt JPEG with raw=1 still serves the raw bytes
    let corrupt_raw_uri = format!(
        "/api/media/image?path={}&raw=1",
        url_encode_query_value(&corrupt_jpg.to_string_lossy())
    );
    let (st_corrupt_raw, hdr_corrupt, body_corrupt) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&corrupt_raw_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_corrupt_raw, StatusCode::OK);
    assert_eq!(hdr_corrupt.get(header::CONTENT_TYPE).unwrap(), "image/jpeg");
    assert_eq!(body_corrupt, corrupt_bytes);

    // Reject path traversal & outside files
    #[cfg(windows)]
    let system_outside = r"C:\Windows\win.ini".to_string();
    #[cfg(not(windows))]
    let system_outside = "/etc/passwd".to_string();

    for bad in [
        system_outside,
        format!("{}/../../etc/passwd", root.display()),
        secret_png.to_string_lossy().into_owned(),
        eadir_img.to_string_lossy().into_owned(),
        root.join("photos").to_string_lossy().into_owned(),
    ] {
        let uri = format!("/api/media/image?path={}", url_encode_query_value(&bad));
        let (st_bad, _, _) = send(
            &router,
            Request::builder()
                .uri(&uri)
                .header(header::HOST, "localhost:8742")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st_bad, StatusCode::FORBIDDEN, "must reject {bad}");
    }

    #[cfg(unix)]
    {
        let uri = format!(
            "/api/media/image?path={}",
            url_encode_query_value(&symlink_escape.to_string_lossy())
        );
        let (st_sym, _, _) = send(
            &router,
            Request::builder()
                .uri(&uri)
                .header(header::HOST, "localhost:8742")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st_sym, StatusCode::FORBIDDEN);
    }

    // Reject .txt non-image file
    let txt_uri = format!(
        "/api/media/image?path={}",
        url_encode_query_value(&txt_path.to_string_lossy())
    );
    let (st_txt, _, _) = send(
        &router,
        Request::builder()
            .uri(&txt_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_txt, StatusCode::BAD_REQUEST);

    // Auth enforcement when password is enabled
    let (st_pw, hdr_pw, _) = send_json(
        &router,
        Method::POST,
        "/api/auth/password",
        Some(json!({ "current_password": "", "new_password": "secret123" })),
        None,
    )
    .await;
    assert_eq!(st_pw, StatusCode::OK);
    let cookie = hdr_pw
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let (st_unauth, _, _) =
        send_json(&router, Method::GET, "/api/media/capabilities", None, None).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    let (st_unauth_img, _, _) = send(
        &router,
        Request::builder()
            .uri(&img_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_unauth_img, StatusCode::UNAUTHORIZED);

    let (st_auth_img, _, _) = send(
        &router,
        Request::builder()
            .uri(&img_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_auth_img, StatusCode::OK);
}

#[tokio::test]
async fn media_video_range_streaming_and_gzip_skip() {
    let (dir, _state, router) = test_app();
    let root = dir.path().join("video_root");
    fs::create_dir_all(&root).unwrap();

    let payload: Vec<u8> = (0u8..=255).cycle().take(1024).collect();
    let video_path = root.join("sample.mp4");
    fs::write(&video_path, &payload).unwrap();

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let video_uri = format!(
        "/api/media/video?path={}",
        url_encode_query_value(&video_path.to_string_lossy())
    );

    // Full 200 OK (with Accept-Encoding: gzip -> must NOT compress /api/media/*)
    let (st_full, hdr_full, body_full) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&video_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_full, StatusCode::OK);
    assert_eq!(hdr_full.get(header::CONTENT_TYPE).unwrap(), "video/mp4");
    assert_eq!(hdr_full.get(header::ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(hdr_full.get(header::CONTENT_LENGTH).unwrap(), "1024");
    assert!(hdr_full.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(body_full, payload);

    // HEAD request skips gzip and preserves Content-Length
    let (st_head, hdr_head, body_head) = send(
        &router,
        Request::builder()
            .method(Method::HEAD)
            .uri(&video_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_head, StatusCode::OK);
    assert!(hdr_head.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(hdr_head.get(header::CONTENT_LENGTH).unwrap(), "1024");
    assert!(body_head.is_empty());

    // Range: bytes=0-15 -> 206 Partial Content
    let (st_part, hdr_part, body_part) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&video_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::RANGE, "bytes=0-15")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_part, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        hdr_part.get(header::CONTENT_RANGE).unwrap(),
        "bytes 0-15/1024"
    );
    assert_eq!(hdr_part.get(header::ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(hdr_part.get(header::CONTENT_LENGTH).unwrap(), "16");
    assert_eq!(
        hdr_part.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert!(hdr_part.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(body_part, &payload[0..16]);

    // Range: bytes=-10 -> last 10 bytes
    let (st_suf, hdr_suf, body_suf) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&video_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::RANGE, "bytes=-10")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_suf, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        hdr_suf.get(header::CONTENT_RANGE).unwrap(),
        "bytes 1014-1023/1024"
    );
    assert_eq!(body_suf, &payload[1014..1024]);

    // Unsatisfiable range -> 416
    let (st_416, hdr_416, _) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&video_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::RANGE, "bytes=999999-")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_416, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(hdr_416.get(header::CONTENT_RANGE).unwrap(), "bytes */1024");

    // Reject path traversal on video endpoint
    #[cfg(windows)]
    let outside_sys = r"C:\Windows\win.ini";
    #[cfg(not(windows))]
    let outside_sys = "/etc/passwd";
    let (st_trav, _, _) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(format!(
                "/api/media/video?path={}",
                url_encode_query_value(outside_sys)
            ))
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_trav, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn scan_roots_env_enforces_containment_across_endpoints() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    let allowed_root = dir.path().join("allowed");
    let outside_root = dir.path().join("outside");
    fs::create_dir_all(&db_dir).unwrap();
    fs::create_dir_all(&allowed_root).unwrap();
    fs::create_dir_all(&outside_root).unwrap();

    let png = make_test_png(32, 32);
    let inside_png = allowed_root.join("ok.png");
    let outside_png = outside_root.join("secret.png");
    let keeper_ok = allowed_root.join("k.bin");
    let outside_target = outside_root.join("t.bin");
    fs::write(&inside_png, &png).unwrap();
    fs::write(&outside_png, &png).unwrap();
    fs::write(&keeper_ok, vec![1u8; 256]).unwrap();
    fs::write(&outside_target, vec![1u8; 256]).unwrap();

    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));

    // Pre-populate DB with an outside snapshot and schedule to ensure media.rs never promotes them.
    let outside_snap = scanner
        .scan_path(&outside_root, ScanOptions::default())
        .unwrap();
    db.save_snapshot(&outside_snap).unwrap();
    let mut outside_sched = dirstat_scan::models::ScanSchedule {
        path: outside_root.to_string_lossy().into_owned(),
        frequency: "daily".into(),
        hour: 3,
        minute: 0,
        weekday: 0,
        enabled: true,
        ..Default::default()
    };
    db.save_schedule(&mut outside_sched).unwrap();

    let state = AppState::with_options_and_config(
        db,
        scanner,
        None,
        None,
        vec![allowed_root.clone()],
        false,
        env!("CARGO_PKG_VERSION"),
    );
    let router = build_router(state);

    // /api/scan rejects outside root
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": outside_root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // /api/schedules rejects outside root
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/schedules",
        Some(json!({ "path": outside_root, "frequency": "daily" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // /api/remediate/plan rejects outside scan_root and outside target_paths
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/remediate/plan",
        Some(json!({
            "action": "recycle",
            "scan_root": outside_root,
            "operations": [{
                "group_id": "g1",
                "keeper_path": keeper_ok,
                "target_paths": [outside_target]
            }]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/remediate/plan",
        Some(json!({
            "action": "recycle",
            "scan_root": allowed_root,
            "operations": [{
                "group_id": "g1",
                "keeper_path": keeper_ok,
                "target_paths": [outside_target]
            }]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // /api/remediate/execute rejects outside target_paths
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/remediate/execute",
        Some(json!({
            "action": "recycle",
            "dry_run": true,
            "scan_root": allowed_root,
            "operations": [{
                "group_id": "g1",
                "keeper_path": keeper_ok,
                "target_paths": [outside_target]
            }]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // /api/media/image must NOT promote outside DB snapshot/schedule root
    let out_uri = format!(
        "/api/media/image?path={}",
        url_encode_query_value(&outside_png.to_string_lossy())
    );
    let (st_out_media, _, _) = send(
        &router,
        Request::builder()
            .uri(&out_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_out_media, StatusCode::FORBIDDEN);

    // Allowed root works for both /api/scan and /api/media/image
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": allowed_root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let in_uri = format!(
        "/api/media/image?path={}",
        url_encode_query_value(&inside_png.to_string_lossy())
    );
    let (st_in_media, _, _) = send(
        &router,
        Request::builder()
            .uri(&in_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_in_media, StatusCode::OK);
}

#[tokio::test]
async fn csv_export_escapes_formula_injection_and_logout_revokes_cookie() {
    let (dir, _state, router) = test_app();
    let root = dir.path().join("csv_root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("=cmd.txt"), b"x").unwrap();

    // Direct write_csv_field coverage
    let mut buf = Vec::new();
    super::system::write_csv_field(&mut buf, "=SUM(A1)").unwrap();
    assert_eq!(String::from_utf8(buf).unwrap(), "\"'=SUM(A1)\"");
    for prefix in ["+1", "-2", "@foo", "\tbar", "\rbaz"] {
        let mut b = Vec::new();
        super::system::write_csv_field(&mut b, prefix).unwrap();
        let s = String::from_utf8(b).unwrap();
        assert!(s.starts_with("\"'"), "must prefix-quote {prefix}: {s}");
    }

    // End-to-end /api/export?format=csv escaping
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let (st_csv, _, body_csv) = send(
        &router,
        Request::builder()
            .uri("/api/export?format=csv")
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_csv, StatusCode::OK);
    let csv_text = String::from_utf8(body_csv).unwrap();
    assert!(csv_text.contains("\"'=cmd.txt\""));

    // Auth logout revokes existing cookie server-side
    let (st, hdr, _) = send_json(
        &router,
        Method::POST,
        "/api/auth/password",
        Some(json!({ "current_password": "", "new_password": "secret123" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cookie = hdr
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let (st_ok, _, _) = send_json(&router, Method::GET, "/api/volumes", None, Some(&cookie)).await;
    assert_eq!(st_ok, StatusCode::OK);

    let (st_logout, _, _) = send_json(
        &router,
        Method::POST,
        "/api/auth/logout",
        None,
        Some(&cookie),
    )
    .await;
    assert_eq!(st_logout, StatusCode::OK);

    let (st_revoked, _, _) =
        send_json(&router, Method::GET, "/api/volumes", None, Some(&cookie)).await;
    assert_eq!(st_revoked, StatusCode::UNAUTHORIZED);
}

#[test]
fn apply_remediation_outcome_computes_image_video_reclaimable_bytes_and_counts() {
    use dirstat_scan::models::{DuplicateGroup, DuplicateItem};
    use dirstat_scan::remediate::ItemOutcome;

    let mk = |path: &str, size: u64, is_keeper: bool| DuplicateItem {
        path: path.to_string(),
        name: path.rsplit('/').next().unwrap_or(path).to_string(),
        size,
        allocated: size,
        mtime: 100,
        dev: 1,
        ino: 1,
        is_keeper,
        ..Default::default()
    };

    let mut report = DuplicateReport {
        groups_count: 2,
        file_groups_count: 2,
        duplicate_files_count: 4,
        reclaimable_bytes: 10_500,
        physical_reclaimable_bytes: 10_500,
        groups: vec![
            DuplicateGroup {
                id: "img1".to_string(),
                kind: DedupeGroupKind::Image,
                size: 5000,
                reclaimable_bytes: 3500,
                physical_reclaimable_bytes: 3500,
                items: vec![
                    mk("/vol/img_keep.png", 5000, true),
                    mk("/vol/img_a.png", 2000, false),
                    mk("/vol/img_b.png", 1500, false),
                ],
                ..Default::default()
            },
            DuplicateGroup {
                id: "vid1".to_string(),
                kind: DedupeGroupKind::Video,
                size: 10_000,
                reclaimable_bytes: 7000,
                physical_reclaimable_bytes: 7000,
                items: vec![
                    mk("/vol/vid_keep.mp4", 10_000, true),
                    mk("/vol/vid_a.mp4", 4000, false),
                    mk("/vol/vid_b.mp4", 3000, false),
                ],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let outcome = RemediationOutcome {
        dry_run: false,
        succeeded: 1,
        failed: 0,
        apparent_bytes: 2000,
        physical_freed_bytes: 2000,
        results: vec![ItemOutcome {
            group_id: "img1".to_string(),
            keeper_path: "/vol/img_keep.png".to_string(),
            target_path: "/vol/img_a.png".to_string(),
            dest_path: Some("/vol/#recycle/img_a.png".to_string()),
            succeeded: true,
            skipped: false,
            apparent_bytes: 2000,
            physical_freed_bytes: 2000,
            error: None,
        }],
    };

    apply_remediation_outcome_to_report(&mut report, RemediationAction::Recycle, &outcome);
    assert_eq!(report.groups[0].reclaimable_bytes, 1500);
    assert_eq!(report.groups[1].reclaimable_bytes, 7000);
    assert_eq!(report.file_groups_count, 2);
    assert_eq!(report.folder_groups_count, 0);
    assert_eq!(report.reclaimable_bytes, 8500);
}

#[cfg(unix)]
#[tokio::test]
async fn media_dangling_symlink_and_static_fallback_escape_return_forbidden() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    let web_dir = dir.path().join("web");
    let scan_root = dir.path().join("scan");
    let outside_dir = dir.path().join("outside");
    fs::create_dir_all(&db_dir).unwrap();
    fs::create_dir_all(&web_dir).unwrap();
    fs::create_dir_all(&scan_root).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    fs::write(web_dir.join("index.html"), "<html>ok</html>").unwrap();
    let secret_txt = outside_dir.join("secret.txt");
    fs::write(&secret_txt, "top-secret").unwrap();
    std::os::unix::fs::symlink(&secret_txt, web_dir.join("escape.txt")).unwrap();

    let existing_out_png = outside_dir.join("exists.png");
    fs::write(&existing_out_png, make_test_png(16, 16)).unwrap();
    let missing_out_png = outside_dir.join("does_not_exist.png");
    let link_existing = scan_root.join("link_existing.png");
    let link_dangling = scan_root.join("link_dangling.png");
    std::os::unix::fs::symlink(&existing_out_png, &link_existing).unwrap();
    std::os::unix::fs::symlink(&missing_out_png, &link_dangling).unwrap();

    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::with_options(db, scanner, None, Some(web_dir), env!("CARGO_PKG_VERSION"));
    let router = build_router(state);

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": scan_root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    // Static fallback symlink escape is rejected with 403
    let (st_static, _, body_static) = send(
        &router,
        Request::builder()
            .uri("/escape.txt")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_static, StatusCode::FORBIDDEN);
    assert!(!String::from_utf8_lossy(&body_static).contains("top-secret"));

    // Both existing and dangling symlink escapes return uniform 403 Forbidden
    for p in [link_existing, link_dangling] {
        let uri = format!(
            "/api/media/image?path={}",
            url_encode_query_value(&p.to_string_lossy())
        );
        let (st_media, _, _) = send(
            &router,
            Request::builder()
                .uri(&uri)
                .header(header::HOST, "localhost:8742")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st_media, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn media_storyboard_serves_cached_jpeg_and_rejects_traversal_and_symlinks() {
    use dirstat_scan::models::VideoStoryboard;

    let (dir, state, router) = test_app();
    let root = dir.path().join("storyboard_root");
    fs::create_dir_all(&root).unwrap();

    let cached_mp4 = root.join("cached.mp4");
    fs::write(&cached_mp4, b"synthetic-mp4-container-bytes").unwrap();
    let corrupt_mp4 = root.join("corrupt.mp4");
    fs::write(&corrupt_mp4, b"not-a-valid-mp4-stream").unwrap();

    #[cfg(unix)]
    let intra_symlink = {
        let link = root.join("link_inside.mp4");
        std::os::unix::fs::symlink(&cached_mp4, &link).unwrap();
        link
    };

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let meta = fs::metadata(&cached_mp4).unwrap();
    let mtime_ns: i128 = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            i128::from(meta.mtime()) * 1_000_000_000
                + i128::from(meta.mtime_nsec().clamp(0, 999_999_999))
        }
        #[cfg(not(unix))]
        {
            let secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i128)
                .unwrap_or(0);
            secs * 1_000_000_000
        }
    };
    let canon_cached =
        dirstat_scan::platform::strip_extended_win_path(&fs::canonicalize(&cached_mp4).unwrap());
    let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
    state
        .db
        .put_cached_video_storyboard(
            &canon_cached.to_string_lossy(),
            mtime_ns,
            meta.len(),
            &VideoStoryboard {
                frames: 5,
                duration_ms: 12_345,
                jpeg_bytes: fake_jpeg.clone(),
            },
        )
        .unwrap();

    let cached_uri = format!(
        "/api/media/video/storyboard?path={}&frames=5",
        url_encode_query_value(&cached_mp4.to_string_lossy())
    );
    let (st_ok, hdr_ok, body_ok) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&cached_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(hdr_ok.get(header::CONTENT_TYPE).unwrap(), "image/jpeg");
    assert_eq!(hdr_ok.get("x-storyboard-frames").unwrap(), "5");
    assert_eq!(hdr_ok.get("x-storyboard-duration-ms").unwrap(), "12345");
    assert_eq!(
        hdr_ok.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert!(hdr_ok.get(header::CONTENT_ENCODING).is_none());
    assert_eq!(body_ok, fake_jpeg);

    // `frames=0` normalizes to default `5` before clamping to `3..=8`, matching `generate_video_storyboard`.
    let zero_frames_uri = format!(
        "/api/media/video/storyboard?path={}&frames=0",
        url_encode_query_value(&cached_mp4.to_string_lossy())
    );
    let (st_zero, hdr_zero, body_zero) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&zero_frames_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_zero, StatusCode::OK);
    assert_eq!(hdr_zero.get("x-storyboard-frames").unwrap(), "5");
    assert_eq!(body_zero, fake_jpeg);

    // Traversal outside scan root is rejected with 403 Forbidden.
    let trav_uri = format!(
        "/api/media/video/storyboard?path={}",
        url_encode_query_value(&format!("{}/../../etc/passwd", root.display()))
    );
    let (st_trav, _, _) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&trav_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_trav, StatusCode::FORBIDDEN);

    // Symlink inside scan root pointing to another file is rejected (403) by O_NOFOLLOW / confinement.
    #[cfg(unix)]
    {
        for base in ["/api/media/video/storyboard", "/api/media/video"] {
            let sym_uri = format!(
                "{base}?path={}",
                url_encode_query_value(&intra_symlink.to_string_lossy())
            );
            let (st_sym, _, _) = send(
                &router,
                Request::builder()
                    .method(Method::GET)
                    .uri(&sym_uri)
                    .header(header::HOST, "localhost:8742")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(
                st_sym,
                StatusCode::FORBIDDEN,
                "must reject symlink on {base}"
            );
        }
    }

    // Uncached corrupt .mp4 (or missing ffmpeg) returns 422 Unprocessable Entity.
    let corrupt_uri = format!(
        "/api/media/video/storyboard?path={}",
        url_encode_query_value(&corrupt_mp4.to_string_lossy())
    );
    let (st_corrupt, _, _) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&corrupt_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    #[cfg(feature = "video-dedupe")]
    assert_eq!(st_corrupt, StatusCode::UNPROCESSABLE_ENTITY);
    #[cfg(not(feature = "video-dedupe"))]
    assert_eq!(st_corrupt, StatusCode::NOT_IMPLEMENTED);

    // Auth enforcement when password is enabled.
    let (st_pw, hdr_pw, _) = send_json(
        &router,
        Method::POST,
        "/api/auth/password",
        Some(json!({ "current_password": "", "new_password": "secret123" })),
        None,
    )
    .await;
    assert_eq!(st_pw, StatusCode::OK);
    let cookie = hdr_pw
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let (st_unauth, _, _) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&cached_uri)
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    let (st_auth, _, body_auth) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(&cached_uri)
            .header(header::HOST, "localhost:8742")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_auth, StatusCode::OK);
    assert_eq!(body_auth, fake_jpeg);
}

#[tokio::test]
async fn streaming_snapshot_and_export_deliver_valid_gzip_and_plain_json_and_csv() {
    let (dir, _state, router) = test_app();
    let root = dir.path().join("stream_root");
    fs::create_dir_all(root.join("sub")).unwrap();
    // Create enough files so JSON and CSV payloads exceed 64 KiB and exercise multi-chunk streaming.
    for i in 0..600 {
        fs::write(
            root.join("sub")
                .join(format!("streaming_payload_sample_file_{i:04}.txt")),
            b"hello",
        )
        .unwrap();
    }

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let (st_latest, hdr_latest, body_latest) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri("/api/scan/latest")
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_latest, StatusCode::OK);
    assert!(body_latest.len() > 64 * 1024);
    assert_eq!(
        hdr_latest.get(header::CONTENT_TYPE).unwrap(),
        "application/json; charset=utf-8"
    );
    let etag = hdr_latest
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let latest_json: Value = serde_json::from_slice(&body_latest).expect("valid plain latest JSON");
    let snap_id = latest_json["id"].as_str().unwrap().to_string();
    assert_eq!(
        latest_json["root"]["children"][0]["children"]
            .as_array()
            .unwrap()
            .len(),
        600
    );

    let (st_latest_gz, hdr_latest_gz, body_latest_gz) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri("/api/scan/latest")
            .header(header::HOST, "localhost:8742")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_latest_gz, StatusCode::OK);
    assert_eq!(hdr_latest_gz.get(header::CONTENT_ENCODING).unwrap(), "gzip");
    let mut latest_gz_str = String::new();
    GzDecoder::new(body_latest_gz.as_slice())
        .read_to_string(&mut latest_gz_str)
        .expect("valid gzip on /api/scan/latest");
    let latest_gz_json: Value = serde_json::from_str(&latest_gz_str).unwrap();
    assert_eq!(latest_gz_json["id"], snap_id);

    // History item streaming + 304 preservation.
    let (st_hist_gz, hdr_hist_gz, body_hist_gz) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/history/{snap_id}"))
            .header(header::HOST, "localhost:8742")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_hist_gz, StatusCode::OK);
    assert_eq!(hdr_hist_gz.get(header::CONTENT_ENCODING).unwrap(), "gzip");
    let mut hist_gz_str = String::new();
    GzDecoder::new(body_hist_gz.as_slice())
        .read_to_string(&mut hist_gz_str)
        .expect("valid gzip on /api/history/{id}");
    let hist_gz_json: Value = serde_json::from_str(&hist_gz_str).unwrap();
    assert_eq!(hist_gz_json["id"], snap_id);

    let (st_304, _, _) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/history/{snap_id}"))
            .header(header::HOST, "localhost:8742")
            .header(header::IF_NONE_MATCH, etag.as_str())
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_304, StatusCode::NOT_MODIFIED);

    // /api/export?format=json plain & gzip.
    let (st_exp_json, hdr_exp_json, body_exp_json) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri("/api/export?format=json")
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_exp_json, StatusCode::OK);
    assert!(body_exp_json.len() > 64 * 1024);
    assert_eq!(
        hdr_exp_json.get(header::CONTENT_TYPE).unwrap(),
        "application/json; charset=utf-8"
    );
    assert!(
        hdr_exp_json
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .contains(".json\"")
    );
    let exp_json: Value = serde_json::from_slice(&body_exp_json).expect("valid exported JSON");
    assert_eq!(exp_json["id"], snap_id);

    let (st_exp_json_gz, hdr_exp_json_gz, body_exp_json_gz) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri("/api/export?format=json")
            .header(header::HOST, "localhost:8742")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_exp_json_gz, StatusCode::OK);
    assert_eq!(
        hdr_exp_json_gz.get(header::CONTENT_ENCODING).unwrap(),
        "gzip"
    );
    let mut exp_json_gz_str = String::new();
    GzDecoder::new(body_exp_json_gz.as_slice())
        .read_to_string(&mut exp_json_gz_str)
        .expect("valid gzip on /api/export?format=json");
    let exp_json_gz: Value = serde_json::from_str(&exp_json_gz_str).unwrap();
    assert_eq!(exp_json_gz["id"], snap_id);

    // /api/export?format=csv plain & gzip.
    let (st_exp_csv, hdr_exp_csv, body_exp_csv) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri("/api/export?format=csv")
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_exp_csv, StatusCode::OK);
    assert!(body_exp_csv.len() > 64 * 1024);
    assert_eq!(
        hdr_exp_csv.get(header::CONTENT_TYPE).unwrap(),
        "text/csv; charset=utf-8"
    );
    assert!(
        hdr_exp_csv
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .contains(".csv\"")
    );
    let csv_plain = String::from_utf8(body_exp_csv).unwrap();
    assert!(
        csv_plain.starts_with("Path,Name,Type,Size_Bytes,Allocated_Bytes,Files,Folders,Modified\n")
    );
    assert_eq!(csv_plain.lines().count(), 603);

    let (st_exp_csv_gz, hdr_exp_csv_gz, body_exp_csv_gz) = send(
        &router,
        Request::builder()
            .method(Method::GET)
            .uri("/api/export?format=csv")
            .header(header::HOST, "localhost:8742")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_exp_csv_gz, StatusCode::OK);
    assert_eq!(
        hdr_exp_csv_gz.get(header::CONTENT_ENCODING).unwrap(),
        "gzip"
    );
    let mut csv_gz_str = String::new();
    GzDecoder::new(body_exp_csv_gz.as_slice())
        .read_to_string(&mut csv_gz_str)
        .expect("valid gzip on /api/export?format=csv");
    assert_eq!(csv_gz_str, csv_plain);
}

#[tokio::test]
async fn scheduled_scan_runs_auto_dedupe_persists_metrics_and_fires_digest_webhook() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::with_options_and_config(
        db,
        scanner,
        None,
        None,
        Vec::new(),
        true,
        env!("CARGO_PKG_VERSION"),
    );
    let router = build_router(Arc::clone(&state));

    let scan_root = dir.path().join("dup_media");
    fs::create_dir_all(&scan_root).unwrap();
    let dup_payload = vec![0x5Au8; 70 * 1024];
    fs::write(scan_root.join("alpha.bin"), &dup_payload).unwrap();
    fs::write(scan_root.join("beta.bin"), &dup_payload).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = listener.local_addr().unwrap();
    let hook_url = format!("http://{hook_addr}/hook");
    let (tx_hook, mut rx_hook) = tokio::sync::mpsc::channel::<Value>(4);
    let hook_srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let tx = tx_hook.clone();
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(4096);
                let mut tmp = [0u8; 1024];
                let mut header_end: Option<usize> = None;
                let mut content_len: usize = 0;
                loop {
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if header_end.is_none()
                                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let end = pos + 4;
                                header_end = Some(end);
                                let hdrs = String::from_utf8_lossy(&buf[..end]);
                                for line in hdrs.lines() {
                                    if let Some((k, v)) = line.split_once(':')
                                        && k.trim().eq_ignore_ascii_case("content-length")
                                    {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            if let Some(end) = header_end
                                && buf.len() >= end + content_len
                            {
                                if let Ok(val) =
                                    serde_json::from_slice::<Value>(&buf[end..end + content_len])
                                {
                                    let _ = tx.send(val).await;
                                }
                                break;
                            }
                        }
                    }
                }
                let _ = sock
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let (st_set, _, _) = send_json(
        &router,
        Method::POST,
        "/api/settings",
        Some(json!({
            "alerts": {
                "webhook_url": hook_url,
                "volume_percent_threshold": 0,
                "growth_gb_threshold": 0
            }
        })),
        None,
    )
    .await;
    assert_eq!(st_set, StatusCode::OK);

    let (st_sched, _, created_sched) = send_json(
        &router,
        Method::POST,
        "/api/schedules",
        Some(json!({
            "path": scan_root,
            "frequency": "daily",
            "hour": 3,
            "minute": 0,
            "enabled": true,
            "auto_dedupe_mode": "exact",
            "dedupe_alert_gb": 0.00001
        })),
        None,
    )
    .await;
    assert_eq!(st_sched, StatusCode::OK);
    let sched_id = created_sched["schedule"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st_run, _, _) = send_json(
        &router,
        Method::POST,
        &format!("/api/schedules/{sched_id}/run"),
        None,
        None,
    )
    .await;
    assert_eq!(st_run, StatusCode::OK);

    let mut completed_sched: Option<Value> = None;
    for _ in 0..200 {
        let (st_list, _, list_body) =
            send_json(&router, Method::GET, "/api/schedules", None, None).await;
        assert_eq!(st_list, StatusCode::OK);
        let sched_obj = list_body["schedules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"].as_str() == Some(sched_id.as_str()))
            .cloned();
        if let Some(s) = sched_obj
            && s["last_status"].as_str() == Some("ok")
        {
            completed_sched = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let sched_done = completed_sched.expect("scheduled scan + dedupe should reach last_status=ok");
    assert_eq!(sched_done["last_status"], "ok");
    assert_eq!(sched_done["last_dedupe_groups"], 1);
    assert!(
        sched_done["last_dedupe_reclaimable_bytes"]
            .as_u64()
            .is_some_and(|b| b > 0)
    );
    assert!(
        sched_done["last_dedupe_at"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    let digest_payload = tokio::time::timeout(Duration::from_secs(3), rx_hook.recv())
        .await
        .expect("webhook digest should arrive")
        .expect("webhook channel should yield payload");
    assert_eq!(digest_payload["event"], "scheduled_dedupe_digest");
    assert_eq!(digest_payload["mode"], "exact");
    assert_eq!(digest_payload["groups_count"], 1);
    assert!(
        digest_payload["physical_reclaimable_bytes"]
            .as_u64()
            .is_some_and(|b| b > 0)
    );
    assert!(
        digest_payload["text"]
            .as_str()
            .is_some_and(|t| !t.is_empty())
    );

    // Updating schedule settings preserves existing last_dedupe_* metrics.
    let (st_upd, _, updated_sched) = send_json(
        &router,
        Method::PUT,
        &format!("/api/schedules/{sched_id}"),
        Some(json!({
            "path": scan_root,
            "frequency": "daily",
            "hour": 5,
            "minute": 30,
            "enabled": true,
            "auto_dedupe_mode": "exact",
            "dedupe_alert_gb": 0.00001
        })),
        None,
    )
    .await;
    assert_eq!(st_upd, StatusCode::OK);
    assert_eq!(updated_sched["schedule"]["last_dedupe_groups"], 1);
    assert_eq!(
        updated_sched["schedule"]["last_dedupe_reclaimable_bytes"],
        sched_done["last_dedupe_reclaimable_bytes"]
    );

    hook_srv.abort();
}

#[tokio::test]
async fn scheduled_dedupe_skips_cleanly_when_manual_dedupe_is_active() {
    use std::sync::atomic::Ordering;

    let (dir, state, router) = test_app();
    let scan_root = dir.path().join("busy_dedupe");
    fs::create_dir_all(&scan_root).unwrap();
    let dup_payload = vec![0x33u8; 70 * 1024];
    fs::write(scan_root.join("one.bin"), &dup_payload).unwrap();
    fs::write(scan_root.join("two.bin"), &dup_payload).unwrap();

    let (st_sched, _, created_sched) = send_json(
        &router,
        Method::POST,
        "/api/schedules",
        Some(json!({
            "path": scan_root,
            "frequency": "daily",
            "hour": 3,
            "minute": 0,
            "enabled": true,
            "auto_dedupe_mode": "exact",
            "dedupe_alert_gb": 0.0
        })),
        None,
    )
    .await;
    assert_eq!(st_sched, StatusCode::OK);
    let sched_id = created_sched["schedule"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    state.dedupe_active.store(true, Ordering::Release);
    let (st_run, _, _) = send_json(
        &router,
        Method::POST,
        &format!("/api/schedules/{sched_id}/run"),
        None,
        None,
    )
    .await;
    assert_eq!(st_run, StatusCode::OK);

    let mut completed_sched: Option<Value> = None;
    for _ in 0..200 {
        let (st_list, _, list_body) =
            send_json(&router, Method::GET, "/api/schedules", None, None).await;
        assert_eq!(st_list, StatusCode::OK);
        let sched_obj = list_body["schedules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"].as_str() == Some(sched_id.as_str()))
            .cloned();
        if let Some(s) = sched_obj
            && s["last_status"].as_str() == Some("ok")
        {
            completed_sched = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    state.dedupe_active.store(false, Ordering::Release);

    let sched_done = completed_sched.expect("scheduled scan should finish with last_status=ok");
    assert_eq!(sched_done["last_status"], "ok");
    assert_eq!(
        sched_done["last_dedupe_note"],
        "Skipped: manual dedupe active"
    );
    assert!(sched_done.get("last_dedupe_groups").is_none());
    assert!(sched_done.get("last_dedupe_reclaimable_bytes").is_none());
}

#[tokio::test]
async fn product_endpoint_returns_configured_brand_profile() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::new_unchecked_for_test(dir.path()).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::with_full_config(
        db,
        scanner,
        None,
        None,
        Vec::new(),
        false,
        ProductKind::FinderStat,
        None,
        true,
        "4.0.0",
    );
    let router = build_router(state);
    let (st, _, body) = send_json(&router, Method::GET, "/api/product", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["id"], "finderstat");
    assert_eq!(body["name"], "FinderStat");
    assert_eq!(body["can_reveal_in_os"], true);
    assert_eq!(body["trash_label"], "Trash");
}

#[tokio::test]
async fn desktop_launch_token_protects_api_and_exchanges_for_httponly_cookie() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::new_unchecked_for_test(dir.path()).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let token = "deadbeefcafebabe0123456789abcdef".to_string();
    let state = AppState::with_full_config(
        db,
        scanner,
        None,
        None,
        Vec::new(),
        false,
        ProductKind::FinderStat,
        Some(token.clone()),
        true,
        "4.0.0",
    );
    let router = build_router(state);

    // Unauthenticated API call MUST return 401
    let (st_unauth, _, _) = send_json(&router, Method::GET, "/api/product", None, None).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    // Wrong token MUST return 401
    let (st_bad, _, _) = send_json(
        &router,
        Method::GET,
        "/?launch_token=wrongtoken",
        None,
        None,
    )
    .await;
    assert_eq!(st_bad, StatusCode::UNAUTHORIZED);

    // Valid launch_token exchanges for HttpOnly SameSite=Strict cookie + 302 redirect to /
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/?launch_token={token}"))
        .body(Body::empty())
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(resp.headers().get(header::LOCATION).unwrap(), "/");
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie_pair = set_cookie.split(';').next().unwrap();

    // Subsequent API call with desktop session cookie succeeds
    let (st_ok, _, body_ok) = send_json(
        &router,
        Method::GET,
        "/api/product",
        None,
        Some(cookie_pair),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(body_ok["id"], "finderstat");
}

#[tokio::test]
async fn reveal_endpoint_rejects_traversal_symlinks_and_out_of_scope_paths() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    let root = dir.path().join("allowed");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&db_dir).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let inside_file = root.join("notes.txt");
    std::fs::write(&inside_file, b"hello").unwrap();
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, b"secret").unwrap();
    #[cfg(unix)]
    let link = root.join("escape");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    #[cfg(unix)]
    let dir_link = root.join("escape_dir");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &dir_link).unwrap();
    #[cfg(unix)]
    let outside_link = outside.join("link_in");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&inside_file, &outside_link).unwrap();

    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::with_full_config(
        db,
        scanner,
        None,
        None,
        vec![root.clone()],
        false,
        ProductKind::FinderStat,
        None,
        true,
        "4.0.0",
    );
    let router = build_router(Arc::clone(&state));

    // Out-of-scope file -> 403
    let (st_out, _, _) = send_json(
        &router,
        Method::POST,
        "/api/reveal",
        Some(json!({ "path": secret.to_string_lossy() })),
        None,
    )
    .await;
    assert_eq!(st_out, StatusCode::FORBIDDEN);

    // Traversal through a directory symlink -> 403, and symlink living outside scope -> 403.
    // Meanwhile, an in-scope leaf symlink resolves safely WITHOUT following the target.
    #[cfg(unix)]
    {
        let escaped_via_dir = dir_link.join("secret.txt");
        let (st_dir_esc, _, _) = send_json(
            &router,
            Method::POST,
            "/api/reveal",
            Some(json!({ "path": escaped_via_dir.to_string_lossy() })),
            None,
        )
        .await;
        assert_eq!(st_dir_esc, StatusCode::FORBIDDEN);

        let (st_out_link, _, _) = send_json(
            &router,
            Method::POST,
            "/api/reveal",
            Some(json!({ "path": outside_link.to_string_lossy() })),
            None,
        )
        .await;
        assert_eq!(st_out_link, StatusCode::FORBIDDEN);

        let allowed = super::system::collect_allowed_ui_action_roots(&state);
        let (target, allow_leaf_symlink) =
            super::system::resolve_reveal_target(&link.to_string_lossy(), &allowed)
                .expect("in-scope leaf symlink should resolve safely");
        assert!(allow_leaf_symlink);
        assert_eq!(target.file_name(), link.file_name());
        assert_ne!(
            target.file_name(),
            secret.file_name(),
            "leaf symlink must not be dereferenced to out-of-scope target"
        );
    }

    // Exact allowed root itself resolves cleanly without leaf-symlink mode.
    let allowed = super::system::collect_allowed_ui_action_roots(&state);
    let (_root_target, root_is_link) =
        super::system::resolve_reveal_target(&root.to_string_lossy(), &allowed)
            .expect("exact allowed root should resolve");
    assert!(!root_is_link);

    // Relative path -> 400
    let (st_rel, _, _) = send_json(
        &router,
        Method::POST,
        "/api/reveal",
        Some(json!({ "path": "../etc/passwd" })),
        None,
    )
    .await;
    assert_eq!(st_rel, StatusCode::BAD_REQUEST);

    // Pre-scan volume reveal fallback: when base_scan_roots is empty and no scans exist yet,
    // collect_allowed_ui_action_roots includes discovered volumes while remediation roots stay empty.
    let empty_db = Arc::new(Database::new_unchecked_for_test(&dir.path().join("db2")).unwrap());
    let empty_state = AppState::with_full_config(
        empty_db,
        Arc::new(Scanner::new(Arc::new(RealPlatform))),
        None,
        None,
        Vec::new(),
        false,
        ProductKind::FinderStat,
        None,
        false,
        "4.0.0",
    );
    assert!(
        super::system::collect_allowed_action_roots(&empty_state).is_empty(),
        "remediation roots must stay empty before any scan"
    );
    let ui_roots = super::system::collect_allowed_ui_action_roots(&empty_state);
    assert!(
        !ui_roots.is_empty(),
        "UI action roots must include discovered volumes before first scan"
    );
}

#[tokio::test]
async fn collector_remediate_endpoint_dry_run_and_live_validation() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&db_dir).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("junk.bin");
    std::fs::write(&target, vec![7u8; 2048]).unwrap();

    let db = Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::with_full_config(
        db,
        scanner,
        None,
        None,
        vec![root.clone()],
        false,
        ProductKind::FinderStat,
        None,
        true,
        "4.0.0",
    );
    let router = build_router(state);

    // Dry run keeps file intact
    let (st_dry, _, body_dry) = send_json(
        &router,
        Method::POST,
        "/api/collector/remediate",
        Some(json!({
            "paths": [target.to_string_lossy()],
            "action": "delete",
            "dry_run": true
        })),
        None,
    )
    .await;
    assert_eq!(st_dry, StatusCode::OK);
    assert_eq!(body_dry["succeeded"], 1);
    assert_eq!(body_dry["freed_bytes"], 2048);
    assert!(target.exists());

    // Live delete removes file
    let (st_live, _, body_live) = send_json(
        &router,
        Method::POST,
        "/api/collector/remediate",
        Some(json!({
            "paths": [target.to_string_lossy()],
            "action": "delete",
            "dry_run": false
        })),
        None,
    )
    .await;
    assert_eq!(st_live, StatusCode::OK);
    assert_eq!(body_live["succeeded"], 1);
    assert!(!target.exists());
}

#[tokio::test]
async fn sse_streams_terminate_cleanly_on_graceful_shutdown() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    fs::create_dir_all(&db_dir).unwrap();

    let bound = crate::start_server(crate::ServerConfig {
        product: ProductKind::FinderStat,
        host: "127.0.0.1".to_string(),
        port: 0,
        data_dir: db_dir,
        web_dir: None,
        initial_path: None,
        launch_token: None,
        allow_unauth_localhost: true,
        daemon_features: false,
    })
    .await
    .expect("start_server should bind ephemeral port");

    let mut scan_sse = tokio::net::TcpStream::connect(bound.addr).await.unwrap();
    scan_sse
        .write_all(
            format!(
                "GET /api/scan/events HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\n\r\n",
                bound.addr
            )
            .as_bytes(),
        )
        .await
        .unwrap();

    let mut dedupe_sse = tokio::net::TcpStream::connect(bound.addr).await.unwrap();
    dedupe_sse
        .write_all(
            format!(
                "GET /api/duplicates/events HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\n\r\n",
                bound.addr
            )
            .as_bytes(),
        )
        .await
        .unwrap();

    // Confirm both SSE streams have delivered their initial event and are actively open.
    let mut buf1 = [0u8; 1024];
    let n1 = tokio::time::timeout(Duration::from_secs(2), scan_sse.read(&mut buf1))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&buf1[..n1]).contains("200 OK"));

    let mut buf2 = [0u8; 1024];
    let n2 = tokio::time::timeout(Duration::from_secs(2), dedupe_sse.read(&mut buf2))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&buf2[..n2]).contains("200 OK"));

    // Trigger graceful shutdown while both SSE clients are still connected; must exit rapidly.
    let start = std::time::Instant::now();
    let _ = bound.shutdown_tx.send(());
    let join_res = tokio::time::timeout(Duration::from_secs(1), bound.handle)
        .await
        .expect("server must not deadlock on open SSE streams");
    join_res.unwrap().unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "shutdown with open SSE streams took {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn etag_includes_max_depth_and_tree_subtree_clamps_max_children_zero() {
    let (dir, _state, router) = test_app();
    let root = dir.path().join("depth_root");
    fs::create_dir_all(root.join("a/b/c")).unwrap();
    fs::write(root.join("a/b/c/deep.bin"), vec![1u8; 1024]).unwrap();
    for i in 0..5 {
        fs::write(root.join(format!("f{i}.txt")), vec![2u8; 64]).unwrap();
    }

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let (st2, hdr2, body2) = send_json(
        &router,
        Method::GET,
        "/api/scan/latest?max_depth=2",
        None,
        None,
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    let snap_id = body2["id"].as_str().unwrap().to_string();
    let etag2 = hdr2
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(etag2, format!("W/\"{snap_id}-2000-2\""));

    // Sending max_depth=2 ETag to max_depth=10 must NOT return 304.
    let (st10, hdr10, _) = send(
        &router,
        Request::builder()
            .uri("/api/scan/latest?max_depth=10")
            .header(header::HOST, "localhost:8742")
            .header(header::IF_NONE_MATCH, etag2.as_str())
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st10, StatusCode::OK);
    assert_eq!(
        hdr10.get(header::ETAG).unwrap().to_str().unwrap(),
        format!("W/\"{snap_id}-2000-10\"")
    );

    // Matching max_depth=2 ETag still returns 304 Not Modified.
    let (st_304, _, _) = send(
        &router,
        Request::builder()
            .uri("/api/scan/latest?max_depth=2")
            .header(header::HOST, "localhost:8742")
            .header(header::IF_NONE_MATCH, etag2.as_str())
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_304, StatusCode::NOT_MODIFIED);

    // /api/tree?max_children=0 must clamp to 1 (1 real child + 1 aggregate), never unbounded.
    let (st_tree, _, tree_body) =
        send_json(&router, Method::GET, "/api/tree?max_children=0", None, None).await;
    assert_eq!(st_tree, StatusCode::OK);
    let children = tree_body["children"].as_array().unwrap();
    assert_eq!(children.len(), 2, "clamped to 1 child + 1 aggregate");
    assert_eq!(children[1]["is_aggregate"], true);

    // Missing path in /api/tree returns 404.
    let (st_missing, _, _) = send_json(
        &router,
        Method::GET,
        "/api/tree?path=/definitely/not/in/tree",
        None,
        None,
    )
    .await;
    assert_eq!(st_missing, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn desktop_launch_token_is_single_use_port_scoped_and_does_not_trigger_login_screen() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::new_unchecked_for_test(dir.path()).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let token = "0123456789abcdef0123456789abcdef".to_string();
    let state = AppState::from_server_options(
        db,
        scanner,
        None,
        super::ServerStateOptions {
            web_dir: None,
            product: ProductKind::FinderStat,
            launch_token: Some(token.clone()),
            daemon_features: false,
            allow_unauth_localhost: false,
            initial_path: Some(dir.path().to_path_buf()),
            bound_port: 43210,
            version: "4.0.0".to_string(),
        },
    );
    // Simulate a password previously configured in --serve mode.
    state.auth.set_password("serve-secret-123").unwrap();
    let router = build_router(Arc::clone(&state));

    // First redemption succeeds with port-scoped cookie name.
    let resp1 = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/?launch_token={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::FOUND);
    let set_cookie = resp1
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        set_cookie.starts_with("dirstat_desktop_session_43210="),
        "desktop cookie must include bound port: {set_cookie}"
    );
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    // Replay of the same launch_token MUST fail with 401.
    let (st_replay, _, _) = send_json(
        &router,
        Method::GET,
        &format!("/?launch_token={token}"),
        None,
        None,
    )
    .await;
    assert_eq!(st_replay, StatusCode::UNAUTHORIZED);

    // Desktop session cookie authenticates /api/auth/status AND /api/volumes even with a serve password set.
    let (st_auth, _, auth_body) = send_json(
        &router,
        Method::GET,
        "/api/auth/status",
        None,
        Some(&cookie_pair),
    )
    .await;
    assert_eq!(st_auth, StatusCode::OK);
    assert_eq!(auth_body["authenticated"], true);

    let (st_prod, _, prod_body) = send_json(
        &router,
        Method::GET,
        "/api/product",
        None,
        Some(&cookie_pair),
    )
    .await;
    assert_eq!(st_prod, StatusCode::OK);
    assert_eq!(
        prod_body["initial_path"].as_str(),
        Some(dir.path().to_string_lossy().as_ref())
    );
    #[cfg(target_os = "macos")]
    assert!(prod_body["full_disk_access"].is_boolean());
}

#[tokio::test]
async fn reverse_proxy_csrf_forwarded_host_and_secure_cookies() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    let (_dir, state, router) = test_app();
    state.auth.set_password("secret123").unwrap();

    // Loopback reverse proxy with matching X-Forwarded-Host + X-Forwarded-Proto: https succeeds & gets Secure cookie.
    let mut req_proxy = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::HOST, "127.0.0.1:8742")
        .header("x-forwarded-host", "nas.home.arpa")
        .header("x-forwarded-proto", "https")
        .header(header::ORIGIN, "https://nas.home.arpa")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"password":"secret123"}"#))
        .unwrap();
    req_proxy.extensions_mut().insert(ConnectInfo::<SocketAddr>(
        "127.0.0.1:54321".parse().unwrap(),
    ));
    let (st_ok, hdr_ok, _) = send(&router, req_proxy).await;
    assert_eq!(st_ok, StatusCode::OK);
    let set_cookie = hdr_ok.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(
        set_cookie.contains("; Secure"),
        "X-Forwarded-Proto: https must emit Secure cookie: {set_cookie}"
    );

    // Non-loopback peer spoofing X-Forwarded-Host MUST be rejected with 403.
    let mut req_spoof = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::HOST, "192.168.1.10:8742")
        .header("x-forwarded-host", "evil.example")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"password":"secret123"}"#))
        .unwrap();
    req_spoof.extensions_mut().insert(ConnectInfo::<SocketAddr>(
        "192.168.1.99:54321".parse().unwrap(),
    ));
    let (st_spoof, _, _) = send(&router, req_spoof).await;
    assert_eq!(st_spoof, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn concurrent_login_attempts_enforce_lockout_and_scan_launch_is_serialized() {
    use std::sync::atomic::Ordering;

    let (dir, state, router) = test_app();
    state.auth.set_password("secret123").unwrap();

    // Fire 14 concurrent bad logins from the same IP; at most 8 may return 401, rest must be 429.
    let mut handles = Vec::new();
    for _ in 0..14 {
        let r = router.clone();
        handles.push(tokio::spawn(async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri("/api/auth/login")
                .header(header::HOST, "localhost:8742")
                .header("x-real-ip", "203.0.113.7")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"password":"wrong"}"#))
                .unwrap();
            let (st, _, _) = send(&r, req).await;
            st
        }));
    }
    let mut unauthorized = 0usize;
    let mut too_many = 0usize;
    for h in handles {
        match h.await.unwrap() {
            StatusCode::UNAUTHORIZED => unauthorized += 1,
            StatusCode::TOO_MANY_REQUESTS => too_many += 1,
            other => panic!("unexpected status: {other}"),
        }
    }
    assert!(
        unauthorized <= 8,
        "at most 8 concurrent attempts may pass lockout (got {unauthorized})"
    );
    assert!(
        too_many >= 6,
        "excess concurrent attempts must get 429 (got {too_many})"
    );

    // Disable password and verify atomic scan_launch_active rejects concurrent POST /api/scan with 409.
    state.auth.set_password("").unwrap();
    let scan_dir = dir.path().join("ser_scan");
    fs::create_dir_all(&scan_dir).unwrap();
    state.scan_launch_active.store(true, Ordering::Release);
    let (st_conflict, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": scan_dir })),
        None,
    )
    .await;
    assert_eq!(st_conflict, StatusCode::CONFLICT);
    let (st_status, _, status_body) =
        send_json(&router, Method::GET, "/api/scan/status", None, None).await;
    assert_eq!(st_status, StatusCode::OK);
    assert_eq!(status_body["active"], true);
    state.scan_launch_active.store(false, Ordering::Release);
}

#[tokio::test]
async fn export_uses_product_id_filename_and_rank_keeps_modes_isolated() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(Database::new_unchecked_for_test(dir.path()).unwrap());
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
    let state = AppState::with_full_config(
        db,
        scanner,
        None,
        None,
        Vec::new(),
        false,
        ProductKind::FinderStat,
        None,
        false,
        "4.0.0",
    );
    let router = build_router(state);

    let root = dir.path().join("multi_rank");
    fs::create_dir_all(root.join("dir_a")).unwrap();
    fs::create_dir_all(root.join("dir_b")).unwrap();
    let payload = vec![0x61u8; 4096];
    fs::write(root.join("dir_a/dup.bin"), &payload).unwrap();
    fs::write(root.join("dir_b/dup.bin"), &payload).unwrap();
    fs::write(root.join("dir_a/only_a.txt"), b"a").unwrap();
    fs::write(root.join("dir_b/only_b.txt"), b"b").unwrap();

    let png_a = make_test_png(128, 64);
    let png_b = make_test_png(96, 48);
    fs::write(root.join("dir_a/pic.png"), &png_a).unwrap();
    fs::write(root.join("dir_b/pic_sm.png"), &png_b).unwrap();

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    // Export filename must use `finderstat_` instead of hardcoded `syndirstat_`.
    let (st_exp, hdr_exp, _) = send(
        &router,
        Request::builder()
            .uri("/api/export?format=csv")
            .header(header::HOST, "localhost:8742")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_exp, StatusCode::OK);
    let cd = hdr_exp
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        cd.contains("filename=\"finderstat_"),
        "export filename should use product id: {cd}"
    );

    // Run exact dedupe, then image dedupe.
    let (st_ex, _, _) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({ "mode": "exact", "min_size": 1024 })),
        None,
    )
    .await;
    assert_eq!(st_ex, StatusCode::OK);

    let (st_im, _, _) = send_json(
        &router,
        Method::POST,
        "/api/duplicates",
        Some(json!({
            "mode": "image",
            "image_params": { "hash_type": "p_hash", "similarity_pct": 90.0 }
        })),
        None,
    )
    .await;
    assert_eq!(st_im, StatusCode::OK);

    // Ranking exact mode must return exact report without clobbering image report.
    let (st_rank_ex, _, ranked_ex) = send_json(
        &router,
        Method::POST,
        "/api/duplicates/rank",
        Some(json!({
            "mode": "exact",
            "preferred_roots": [root.join("dir_b").to_string_lossy()]
        })),
        None,
    )
    .await;
    assert_eq!(st_rank_ex, StatusCode::OK);
    assert_eq!(ranked_ex["mode"], "exact");
    assert_eq!(ranked_ex["groups_count"], 1);

    let (st_rank_im, _, ranked_im) = send_json(
        &router,
        Method::POST,
        "/api/duplicates/rank",
        Some(json!({
            "mode": "image",
            "preferred_roots": [root.join("dir_b").to_string_lossy()]
        })),
        None,
    )
    .await;
    assert_eq!(st_rank_im, StatusCode::OK);
    assert_eq!(ranked_im["mode"], "image");
    assert_eq!(ranked_im["groups_count"], 1);
}

#[tokio::test]
async fn start_server_formats_addr_in_use_and_supports_ipv6_bind() {
    let dir = TempDir::new().unwrap();
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let occupied_port = occupied.local_addr().unwrap().port();

    let err = crate::start_server(crate::ServerConfig {
        product: ProductKind::FinderStat,
        host: "127.0.0.1".to_string(),
        port: occupied_port,
        data_dir: dir.path().join("db1"),
        ..Default::default()
    })
    .await
    .err()
    .expect("binding occupied port must fail");
    assert!(
        err.contains("already in use") && err.contains("--port"),
        "expected actionable AddrInUse error, got: {err}"
    );
    drop(occupied);

    // IPv6 loopback bind test (skipped only if host has IPv6 disabled).
    if TcpListener::bind("::1:0").await.is_ok() || TcpListener::bind(("::1", 0)).await.is_ok() {
        let bound = crate::start_server(crate::ServerConfig {
            product: ProductKind::FinderStat,
            host: "::1".to_string(),
            port: 0,
            data_dir: dir.path().join("db_v6"),
            ..Default::default()
        })
        .await
        .expect("IPv6 ::1 binding should succeed");
        assert!(bound.addr.is_ipv6());
        let _ = bound.shutdown_tx.send(());
        bound.handle.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn scan_save_error_surfaces_in_status_and_sse_and_csv_preserves_windows_paths() {
    use dirstat_scan::models::BloatReport;

    let (_dir, state, router) = test_app();

    // Verify last_scan_save_error surfaces through both /api/scan/status and /api/scan/events.
    *state
        .last_scan_save_error
        .lock()
        .unwrap_or_else(|e| e.into_inner()) =
        Some("Failed to save scan snapshot: disk full".into());

    let (st, _, status_body) =
        send_json(&router, Method::GET, "/api/scan/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        status_body["error"],
        "Failed to save scan snapshot: disk full"
    );

    let sse_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/scan/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let frame = sse_resp
        .into_body()
        .frame()
        .await
        .expect("initial SSE frame")
        .expect("valid frame");
    let sse_text = String::from_utf8_lossy(frame.data_ref().unwrap());
    assert!(sse_text.contains("Failed to save scan snapshot: disk full"));

    // Verify write_csv_export preserves Windows backslash paths via join_display_path.
    let raw_json = r#"{"name":"alice","is_dir":true,"size":42,"allocated":42,"mtime":0,"files":1,"dirs":0,"children":[{"name":"report.pdf","is_dir":false,"size":42,"allocated":42,"mtime":0}]}"#;
    let mut gz_enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz_enc, raw_json.as_bytes()).unwrap();
    let gz_bytes = gz_enc.finish().unwrap();
    let parsed_tree = dirstat_scan::tree_json::read_tree_gzip(gz_bytes.as_slice()).unwrap();

    let win_snap = ScanSnapshot {
        id: "win-1".into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        volume_path: r"C:\".into(),
        root_path: r"C:\Users\alice".into(),
        total_bytes: 42,
        total_allocated: 42,
        total_files: 1,
        total_dirs: 0,
        duration_secs: 0.1,
        recycle_bytes: 0,
        syno_meta_bytes: 0,
        hardlink_saved_bytes: 0,
        cloud_only_files: 0,
        cloud_only_bytes: 0,
        inaccessible_dirs: 0,
        access_errors: Vec::new(),
        extensions: Vec::new(),
        volume_info: None,
        btrfs_info: None,
        bloat_report: BloatReport::default(),
        tree: Arc::new(parsed_tree),
    };
    let mut csv_buf = Vec::new();
    super::system::write_csv_export(&mut csv_buf, &win_snap).unwrap();
    let csv_out = String::from_utf8(csv_buf).unwrap();
    assert!(
        csv_out.contains(r"C:\Users\alice\report.pdf"),
        "CSV export must preserve Windows backslashes: {csv_out}"
    );
}

#[test]
fn scan_estimate_follows_four_tier_priority_cascade() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    let parent = dir.path().join("parent");
    let child = parent.join("media");
    fs::create_dir_all(&db_dir).unwrap();
    fs::create_dir_all(&child).unwrap();
    fs::write(child.join("movie.mkv"), vec![0x11u8; 8192]).unwrap();
    fs::write(parent.join("other.bin"), vec![0x22u8; 1024]).unwrap();

    let db = Database::new_unchecked_for_test(&db_dir).unwrap();
    let scanner = Scanner::new(Arc::new(RealPlatform));

    // Tier 4: Subfolder with no prior snapshots -> indeterminate estimate + volume_used_bytes context.
    let est_t4 = super::scan::compute_scan_estimate(&db, &child);
    assert_eq!(est_t4.estimated_bytes, 0);
    assert_eq!(est_t4.estimated_allocated, 0);
    assert_eq!(est_t4.estimate_source, None);
    assert!(
        est_t4.volume_used_bytes > 0,
        "subfolder fallback should still report volume_used_bytes"
    );

    // Tier 2: Mount root with no prior snapshot -> volume_used.
    #[cfg(unix)]
    {
        let mount_path = std::path::Path::new("/");
        let est_t2 = super::scan::compute_scan_estimate(&db, mount_path);
        assert_eq!(est_t2.estimate_source, Some("volume_used"));
        assert!(est_t2.estimated_bytes > 0);
        assert!(est_t2.estimated_allocated > 0);
        assert_eq!(est_t2.volume_used_bytes, est_t2.estimated_bytes);
    }

    // Tier 3: Parent snapshot top_children seeds child subfolder estimate.
    let parent_snap = scanner.scan_path(&parent, ScanOptions::default()).unwrap();
    db.save_snapshot(&parent_snap).unwrap();
    let est_t3 = super::scan::compute_scan_estimate(&db, &child);
    assert_eq!(est_t3.estimate_source, Some("parent_snapshot"));
    assert_eq!(est_t3.estimated_bytes, 8192);
    assert!(est_t3.estimated_allocated > 0);

    // Tier 1: Exact previous snapshot for child takes top priority over parent_snapshot.
    fs::write(child.join("extra.bin"), vec![0x33u8; 4096]).unwrap();
    let child_snap = scanner.scan_path(&child, ScanOptions::default()).unwrap();
    db.save_snapshot(&child_snap).unwrap();
    let est_t1 = super::scan::compute_scan_estimate(&db, &child);
    assert_eq!(est_t1.estimate_source, Some("previous_scan"));
    assert_eq!(est_t1.estimated_bytes, child_snap.total_bytes);
    assert_eq!(est_t1.estimated_allocated, child_snap.total_allocated);
}

#[tokio::test]
async fn scan_launch_race_reports_active_scanning_in_status_post_and_sse() {
    use std::sync::atomic::Ordering;

    let (dir, state, router) = test_app();
    let target = dir.path().join("race_root");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("a.bin"), vec![1u8; 256]).unwrap();

    // Simulate the launch window where scan_launch_active is true before scanner sets active=true.
    state.scan_launch_active.store(true, Ordering::Release);
    *state.active_scan_root.lock().unwrap() = Some(target.clone());

    let (st, _, status_body) =
        send_json(&router, Method::GET, "/api/scan/status", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_body["active"], true);
    assert_eq!(status_body["phase"], "scanning");
    assert_eq!(status_body["root_path"], target.to_string_lossy().as_ref());

    let sse_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/scan/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let frame = sse_resp
        .into_body()
        .frame()
        .await
        .expect("initial SSE frame")
        .expect("valid frame");
    let sse_text = String::from_utf8_lossy(frame.data_ref().unwrap());
    assert!(
        sse_text.contains("\"active\":true"),
        "SSE frame: {sse_text}"
    );
    assert!(
        sse_text.contains("\"phase\":\"scanning\""),
        "SSE frame: {sse_text}"
    );

    // Clear simulated launch lock and verify POST /api/scan returns active=true + phase="scanning".
    state.scan_launch_active.store(false, Ordering::Release);
    *state.active_scan_root.lock().unwrap() = None;
    let (st_post, _, post_body) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": target })),
        None,
    )
    .await;
    assert_eq!(st_post, StatusCode::OK);
    assert_eq!(post_body["status"]["active"], true);
    assert_eq!(post_body["status"]["phase"], "scanning");
    wait_for_scan_done(&router, None, None).await;
}

#[tokio::test]
async fn terminal_and_quicklook_endpoints_enforce_capabilities_scope_and_errors() {
    let dir = TempDir::new().unwrap();
    let db_dir = dir.path().join("db");
    let root = dir.path().join("allowed");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&db_dir).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let file_in = root.join("doc.txt");
    fs::write(&file_in, b"doc").unwrap();
    let file_out = outside.join("secret.txt");
    fs::write(&file_out, b"secret").unwrap();
    #[cfg(unix)]
    let link_in = root.join("sym.txt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&file_out, &link_in).unwrap();

    // SynDirStat rejects both /api/terminal and /api/quicklook with 400.
    let (_d_syn, _st_syn, syn_router) = test_app();
    let (st_t_syn, _, _) = send_json(
        &syn_router,
        Method::POST,
        "/api/terminal",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st_t_syn, StatusCode::BAD_REQUEST);
    let (st_q_syn, _, _) = send_json(
        &syn_router,
        Method::POST,
        "/api/quicklook",
        Some(json!({ "path": file_in })),
        None,
    )
    .await;
    assert_eq!(st_q_syn, StatusCode::BAD_REQUEST);

    // LinDirStat / DirStat reject /api/quicklook with 400.
    let lin_state = AppState::with_full_config(
        Arc::new(Database::new_unchecked_for_test(&dir.path().join("db_lin")).unwrap()),
        Arc::new(Scanner::new(Arc::new(RealPlatform))),
        None,
        None,
        vec![root.clone()],
        false,
        ProductKind::LinDirStat,
        None,
        false,
        "4.0.0",
    );
    let lin_router = build_router(lin_state);
    let (st_q_lin, _, _) = send_json(
        &lin_router,
        Method::POST,
        "/api/quicklook",
        Some(json!({ "path": file_in })),
        None,
    )
    .await;
    assert_eq!(st_q_lin, StatusCode::BAD_REQUEST);

    // FinderStat enforces scope, symlinks, file-to-parent for terminal, and regular-file for quicklook.
    let mac_state = AppState::with_full_config(
        Arc::new(Database::new_unchecked_for_test(&db_dir).unwrap()),
        Arc::new(Scanner::new(Arc::new(RealPlatform))),
        None,
        None,
        vec![root.clone()],
        false,
        ProductKind::FinderStat,
        None,
        false,
        "4.0.0",
    );
    let mac_router = build_router(Arc::clone(&mac_state));

    let (st_t_out, _, _) = send_json(
        &mac_router,
        Method::POST,
        "/api/terminal",
        Some(json!({ "path": file_out })),
        None,
    )
    .await;
    assert_eq!(st_t_out, StatusCode::FORBIDDEN);

    let (st_q_out, _, _) = send_json(
        &mac_router,
        Method::POST,
        "/api/quicklook",
        Some(json!({ "path": file_out })),
        None,
    )
    .await;
    assert_eq!(st_q_out, StatusCode::FORBIDDEN);

    let (st_q_dir, _, _) = send_json(
        &mac_router,
        Method::POST,
        "/api/quicklook",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st_q_dir, StatusCode::BAD_REQUEST);

    #[cfg(unix)]
    {
        let (st_t_sym, _, _) = send_json(
            &mac_router,
            Method::POST,
            "/api/terminal",
            Some(json!({ "path": link_in })),
            None,
        )
        .await;
        assert_eq!(st_t_sym, StatusCode::FORBIDDEN);

        let (st_q_sym, _, _) = send_json(
            &mac_router,
            Method::POST,
            "/api/quicklook",
            Some(json!({ "path": link_in })),
            None,
        )
        .await;
        assert_eq!(st_q_sym, StatusCode::FORBIDDEN);
    }

    // Helper checks without spawning OS GUI processes during tests.
    let allowed = super::system::collect_allowed_ui_action_roots(&mac_state);
    let resolved_dir = super::system::resolve_terminal_dir(&file_in.to_string_lossy(), &allowed)
        .expect("file path should resolve to parent dir");
    assert_eq!(
        resolved_dir,
        dirstat_scan::platform::normalize_macos_firmlink_path(&fs::canonicalize(&root).unwrap())
    );

    let resolved_ql = super::system::resolve_quicklook_target(&file_in.to_string_lossy(), &allowed)
        .expect("in-scope regular file should resolve for quicklook");
    assert_eq!(
        resolved_ql,
        dirstat_scan::platform::normalize_macos_firmlink_path(&fs::canonicalize(&file_in).unwrap())
    );

    let (cloud_status, cloud_msg) = super::system::map_quicklook_io_error(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Cloud-only file cannot be previewed without downloading",
    ));
    assert_eq!(cloud_status, StatusCode::CONFLICT);
    assert!(cloud_msg.contains("Cloud-only"));
}

#[tokio::test]
async fn start_server_uses_product_db_naming_initial_theme_and_reset_password() {
    let dir = TempDir::new().unwrap();

    // Fresh desktop install creates dirstat.db (not syndirstat.db) and reads default dark theme.
    let desktop_dir = dir.path().join("desktop_fresh");
    let bound = crate::start_server(crate::ServerConfig {
        product: ProductKind::FinderStat,
        host: "127.0.0.1".to_string(),
        port: 0,
        data_dir: desktop_dir.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(bound.initial_theme, "dark");
    assert!(desktop_dir.join("dirstat.db").exists());
    assert!(!desktop_dir.join("syndirstat.db").exists());
    let _ = bound.shutdown_tx.send(());
    bound.handle.await.unwrap().unwrap();

    // Saving light theme + setting a password persists in dirstat.db; reset_password clears it.
    {
        let db =
            Arc::new(Database::open_for_product(&desktop_dir, ProductKind::FinderStat).unwrap());
        let mut settings = db.get_settings().unwrap();
        settings.theme = "light".to_string();
        db.save_settings(&settings).unwrap();
        let auth = crate::auth::AuthManager::new(Some(Arc::clone(&db)));
        auth.set_password("secret123").unwrap();
        assert!(auth.enabled());
    }
    crate::reset_password(&desktop_dir).unwrap();
    assert!(!desktop_dir.join("syndirstat.db").exists());
    {
        let db =
            Arc::new(Database::open_for_product(&desktop_dir, ProductKind::FinderStat).unwrap());
        let auth = crate::auth::AuthManager::new(Some(db));
        assert!(
            !auth.enabled(),
            "reset_password must clear dirstat.db password"
        );
    }
    let bound_light = crate::start_server(crate::ServerConfig {
        product: ProductKind::FinderStat,
        host: "127.0.0.1".to_string(),
        port: 0,
        data_dir: desktop_dir.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(bound_light.initial_theme, "light");
    let _ = bound_light.shutdown_tx.send(());
    bound_light.handle.await.unwrap().unwrap();

    // Existing legacy syndirstat.db is opened in-place by desktop products without creating dirstat.db.
    let legacy_dir = dir.path().join("desktop_legacy");
    {
        let db =
            Arc::new(Database::open_for_product(&legacy_dir, ProductKind::SynDirStat).unwrap());
        let auth = crate::auth::AuthManager::new(Some(db));
        auth.set_password("legacy123").unwrap();
    }
    let bound_legacy = crate::start_server(crate::ServerConfig {
        product: ProductKind::FinderStat,
        host: "127.0.0.1".to_string(),
        port: 0,
        data_dir: legacy_dir.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(legacy_dir.join("syndirstat.db").exists());
    assert!(!legacy_dir.join("dirstat.db").exists());
    let _ = bound_legacy.shutdown_tx.send(());
    bound_legacy.handle.await.unwrap().unwrap();

    crate::reset_password(&legacy_dir).unwrap();
    let db_leg =
        Arc::new(Database::open_for_product(&legacy_dir, ProductKind::SynDirStat).unwrap());
    assert!(!crate::auth::AuthManager::new(Some(db_leg)).enabled());
}

#[tokio::test]
async fn env_fallbacks_and_gzip_streaming_large_payload() {
    use std::ffi::OsStr;

    assert!(super::middleware::dev_cors_from_values(Some("1"), None));
    assert!(super::middleware::dev_cors_from_values(None, Some("1")));
    assert!(super::middleware::dev_cors_from_values(Some(""), Some("1")));
    assert!(!super::middleware::dev_cors_from_values(
        Some("0"),
        Some("1")
    ));

    let root_a = std::env::temp_dir();
    let roots = super::parse_scan_roots_from_values(Some(root_a.as_os_str()), None);
    assert_eq!(roots.len(), 1);
    let fallback_roots =
        super::parse_scan_roots_from_values(Some(OsStr::new("")), Some(root_a.as_os_str()));
    assert_eq!(fallback_roots.len(), 1);

    // Stream a large snapshot (>128 KiB JSON) through gzip_middleware and confirm clean decompression.
    let (dir, _state, router) = test_app();
    let big_root = dir.path().join("big_gzip");
    fs::create_dir_all(&big_root).unwrap();
    for i in 0..800 {
        fs::write(
            big_root.join(format!("payload_entry_long_filename_{i:04}.dat")),
            b"x",
        )
        .unwrap();
    }
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": big_root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let req_gz = Request::builder()
        .method(Method::GET)
        .uri("/api/scan/latest?max_children=2000")
        .header(header::HOST, "localhost:8742")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap();
    let (st_gz, hdr_gz, body_gz) = send(&router, req_gz).await;
    assert_eq!(st_gz, StatusCode::OK);
    assert_eq!(hdr_gz.get(header::CONTENT_ENCODING).unwrap(), "gzip");
    let mut decoded = String::new();
    GzDecoder::new(body_gz.as_slice())
        .read_to_string(&mut decoded)
        .expect("gzipped large stream must decompress cleanly");
    assert!(
        decoded.len() > 80_000,
        "expected large JSON payload, got {} bytes",
        decoded.len()
    );
    let parsed: Value = serde_json::from_str(&decoded).expect("valid JSON");
    assert_eq!(parsed["total_files"], 800);
}

#[tokio::test]
async fn files_endpoint_returns_deep_files_with_filtering_sorting_and_pagination() {
    let (dir, _state, router) = test_app();

    // No snapshot yet -> 404
    let (st_empty, _, _) = send_json(&router, Method::GET, "/api/files", None, None).await;
    assert_eq!(st_empty, StatusCode::NOT_FOUND);

    let root = dir.path().join("deep_files_root");
    let deep_dir = root.join("d1/d2/d3/d4/d5/d6/d7/d8");
    fs::create_dir_all(&deep_dir).unwrap();
    fs::write(deep_dir.join("deep_hog.mkv"), vec![1u8; 20_000]).unwrap();
    fs::write(root.join("alpha.txt"), vec![2u8; 1_000]).unwrap();
    fs::write(root.join("mid.mkv"), vec![3u8; 5_000]).unwrap();
    fs::write(root.join("README"), vec![4u8; 500]).unwrap();

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/scan",
        Some(json!({ "path": root })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    wait_for_scan_done(&router, None, None).await;

    let (st, _, latest) = send_json(&router, Method::GET, "/api/scan/latest", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let snap_id = latest["id"].as_str().unwrap().to_string();

    // Default query returns all 4 files sorted by size desc, including depth-9 deep_hog.mkv.
    let (st, _, page) = send_json(
        &router,
        Method::GET,
        &format!("/api/files?snapshot_id={snap_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(page["total_matches"], 4);
    assert_eq!(page["total_bytes"], 26_500);
    assert_eq!(page["has_more"], false);
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["name"], "deep_hog.mkv");
    assert_eq!(items[0]["size"], 20_000);
    assert!(
        items[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("d7/d8/deep_hog.mkv")
            || items[0]["path"]
                .as_str()
                .unwrap()
                .ends_with(r"d7\d8\deep_hog.mkv")
    );

    // Extension filter (without leading dot) + min_bytes filter
    let (st, _, mkv) = send_json(
        &router,
        Method::GET,
        &format!("/api/files?snapshot_id={snap_id}&ext=mkv&min_bytes=10000"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mkv["total_matches"], 1);
    assert_eq!(mkv["total_bytes"], 20_000);
    assert_eq!(mkv["items"][0]["name"], "deep_hog.mkv");

    // Cross-separator path query finds deep file
    let (st, _, by_path) = send_json(
        &router,
        Method::GET,
        &format!("/api/files?snapshot_id={snap_id}&q=d8/deep_hog"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_path["total_matches"], 1);
    assert_eq!(by_path["items"][0]["name"], "deep_hog.mkv");

    // Pagination + ascending name sort
    let (st, _, p1) = send_json(
        &router,
        Method::GET,
        &format!("/api/files?snapshot_id={snap_id}&sort=name&dir=asc&limit=2&offset=0"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p1["has_more"], true);
    assert_eq!(p1["items"][0]["name"], "alpha.txt");
    assert_eq!(p1["items"][1]["name"], "deep_hog.mkv");

    let (st, _, p2) = send_json(
        &router,
        Method::GET,
        &format!("/api/files?snapshot_id={snap_id}&sort=name&dir=asc&limit=2&offset=2"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p2["has_more"], false);
    assert_eq!(p2["items"][0]["name"], "mid.mkv");
    assert_eq!(p2["items"][1]["name"], "README");
}
