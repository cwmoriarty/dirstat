use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware as axum_mw;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use dirstat_scan::db::Database;
use dirstat_scan::models::{DedupeMode, DedupeProgress, DuplicateReport};
use dirstat_scan::product::ProductKind;
use dirstat_scan::scanner::Scanner;
use dirstat_scan::volumes::lexical_clean;
use tokio::sync::{Semaphore, broadcast, watch};

use crate::alerts;
use crate::auth::AuthManager;
use crate::media;
use crate::scheduler::{ScheduledRunOutcome, Scheduler};
use crate::watcher::FsWatcher;

mod dedupe;
mod middleware;
mod remediate;
mod scan;
mod schedules;
mod system;
#[cfg(test)]
mod tests;

pub(crate) use middleware::api_error;

mod embedded_web {
    include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));
}

const MAX_BODY_LIMIT: usize = 1 << 20;

pub(crate) struct ServerStateOptions {
    pub web_dir: Option<PathBuf>,
    pub product: ProductKind,
    pub launch_token: Option<String>,
    pub daemon_features: bool,
    pub allow_unauth_localhost: bool,
    pub initial_path: Option<PathBuf>,
    pub bound_port: u16,
    pub version: String,
}

pub struct AppState {
    pub db: Arc<Database>,
    pub scanner: Arc<Scanner>,
    pub auth: Arc<AuthManager>,
    pub scheduler: Arc<Scheduler>,
    pub watcher: Option<Arc<FsWatcher>>,
    pub web_dir: Option<PathBuf>,
    pub base_scan_roots: Vec<PathBuf>,
    pub active_scan_root: Arc<Mutex<Option<PathBuf>>>,
    pub scan_launch_active: Arc<AtomicBool>,
    pub last_scan_save_error: Arc<Mutex<Option<String>>>,
    pub allowed_media_roots: Arc<RwLock<media::AllowedMediaRootsCache>>,
    pub image_decode_semaphore: Arc<Semaphore>,
    pub allow_local_webhooks: bool,
    pub allow_unauth_localhost: bool,
    pub product: ProductKind,
    pub daemon_features: bool,
    pub initial_path: Option<PathBuf>,
    pub launch_token: Option<String>,
    pub launch_token_redeemed: Arc<AtomicBool>,
    pub desktop_session_cookie: Option<String>,
    pub desktop_cookie_name: String,
    pub version: String,
    pub shutdown_tx: watch::Sender<bool>,
    pub shutdown_rx: watch::Receiver<bool>,
    pub dedupe_active: Arc<AtomicBool>,
    pub dedupe_cancel: Arc<AtomicBool>,
    pub dedupe_progress: Arc<Mutex<DedupeProgress>>,
    pub dedupe_tx: broadcast::Sender<DedupeProgress>,
    pub latest_dedupe: Arc<Mutex<Option<DuplicateReport>>>,
    pub latest_dedupe_by_mode: Arc<Mutex<HashMap<DedupeMode, DuplicateReport>>>,
}

fn parse_env_scan_roots() -> Vec<PathBuf> {
    parse_scan_roots_from_values(
        std::env::var_os("DIRSTAT_SCAN_ROOTS").as_deref(),
        std::env::var_os("SYNDIRSTAT_SCAN_ROOTS").as_deref(),
    )
}

pub(super) fn parse_scan_roots_from_values(
    dirstat_val: Option<&std::ffi::OsStr>,
    legacy_val: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let Some(raw) = dirstat_val.filter(|v| !v.is_empty()).or(legacy_val) else {
        return Vec::new();
    };
    parse_scan_roots_os(raw)
}

fn parse_scan_roots_os(raw: &std::ffi::OsStr) -> Vec<PathBuf> {
    std::env::split_paths(raw)
        .filter(|p| p.is_absolute())
        .map(|p| lexical_clean(&p))
        .collect()
}

impl AppState {
    #[cfg(test)]
    pub fn new(db: Arc<Database>, scanner: Arc<Scanner>, version: impl Into<String>) -> Arc<Self> {
        Self::with_options(db, scanner, None, None, version)
    }

    pub fn with_options(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        watcher: Option<Arc<FsWatcher>>,
        web_dir: Option<PathBuf>,
        version: impl Into<String>,
    ) -> Arc<Self> {
        Self::with_options_and_config(
            db,
            scanner,
            watcher,
            web_dir,
            parse_env_scan_roots(),
            alerts::allow_local_webhooks_from_env(),
            version,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_product_desktop_and_daemon(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        watcher: Option<Arc<FsWatcher>>,
        web_dir: Option<PathBuf>,
        product: ProductKind,
        launch_token: Option<String>,
        daemon_features: bool,
        version: impl Into<String>,
    ) -> Arc<Self> {
        Self::with_full_config(
            db,
            scanner,
            watcher,
            web_dir,
            parse_env_scan_roots(),
            alerts::allow_local_webhooks_from_env(),
            product,
            launch_token,
            daemon_features,
            version,
        )
    }

    pub fn with_product_and_desktop_token(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        watcher: Option<Arc<FsWatcher>>,
        web_dir: Option<PathBuf>,
        product: ProductKind,
        launch_token: Option<String>,
        version: impl Into<String>,
    ) -> Arc<Self> {
        let daemon_features = launch_token.is_none();
        Self::with_full_config(
            db,
            scanner,
            watcher,
            web_dir,
            parse_env_scan_roots(),
            alerts::allow_local_webhooks_from_env(),
            product,
            launch_token,
            daemon_features,
            version,
        )
    }

    pub fn with_options_and_config(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        watcher: Option<Arc<FsWatcher>>,
        web_dir: Option<PathBuf>,
        base_scan_roots: Vec<PathBuf>,
        allow_local_webhooks: bool,
        version: impl Into<String>,
    ) -> Arc<Self> {
        Self::with_full_config(
            db,
            scanner,
            watcher,
            web_dir,
            base_scan_roots,
            allow_local_webhooks,
            ProductKind::SynDirStat,
            None,
            true,
            version,
        )
    }

    pub(crate) fn from_server_options(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        watcher: Option<Arc<FsWatcher>>,
        opts: ServerStateOptions,
    ) -> Arc<Self> {
        Self::build_state(
            db,
            scanner,
            watcher,
            opts.web_dir,
            parse_env_scan_roots(),
            alerts::allow_local_webhooks_from_env(),
            opts.allow_unauth_localhost,
            opts.product,
            opts.launch_token,
            opts.daemon_features,
            opts.initial_path,
            opts.bound_port,
            opts.version,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_full_config(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        watcher: Option<Arc<FsWatcher>>,
        web_dir: Option<PathBuf>,
        base_scan_roots: Vec<PathBuf>,
        allow_local_webhooks: bool,
        product: ProductKind,
        launch_token: Option<String>,
        daemon_features: bool,
        version: impl Into<String>,
    ) -> Arc<Self> {
        let allow_unauth_localhost = launch_token.is_none();
        Self::build_state(
            db,
            scanner,
            watcher,
            web_dir,
            base_scan_roots,
            allow_local_webhooks,
            allow_unauth_localhost,
            product,
            launch_token,
            daemon_features,
            None,
            0,
            version.into(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_state(
        db: Arc<Database>,
        scanner: Arc<Scanner>,
        watcher: Option<Arc<FsWatcher>>,
        web_dir: Option<PathBuf>,
        base_scan_roots: Vec<PathBuf>,
        allow_local_webhooks: bool,
        allow_unauth_localhost: bool,
        product: ProductKind,
        launch_token: Option<String>,
        daemon_features: bool,
        initial_path: Option<PathBuf>,
        bound_port: u16,
        version: String,
    ) -> Arc<Self> {
        let desktop_session_cookie = launch_token.as_ref().map(|tok| {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(tok.as_bytes());
            let mut hex = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            hex
        });
        let desktop_cookie_name = format!("dirstat_desktop_session_{bound_port}");
        let auth = Arc::new(AuthManager::new(Some(Arc::clone(&db))));
        let db_for_sched = Arc::clone(&db);
        let scanner_for_sched = Arc::clone(&scanner);
        let watcher_for_sched = watcher.clone();
        let active_scan_root = Arc::new(Mutex::new(None));
        let active_root_for_sched = Arc::clone(&active_scan_root);
        let scan_launch_active = Arc::new(AtomicBool::new(false));
        let scan_launch_for_sched = Arc::clone(&scan_launch_active);
        let last_scan_save_error = Arc::new(Mutex::new(None));
        let save_err_for_sched = Arc::clone(&last_scan_save_error);
        let allowed_media_roots = Arc::new(RwLock::new(media::AllowedMediaRootsCache::default()));
        let media_roots_for_sched = Arc::clone(&allowed_media_roots);
        let dedupe_active = Arc::new(AtomicBool::new(false));
        let dedupe_cancel = Arc::new(AtomicBool::new(false));
        let dedupe_progress = Arc::new(Mutex::new(DedupeProgress::default()));
        let (dedupe_tx, _) = broadcast::channel(64);
        let latest_dedupe = Arc::new(Mutex::new(None));
        let latest_dedupe_by_mode = Arc::new(Mutex::new(HashMap::new()));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let da_for_sched = Arc::clone(&dedupe_active);
        let dc_for_sched = Arc::clone(&dedupe_cancel);
        let dp_for_sched = Arc::clone(&dedupe_progress);
        let dtx_for_sched = dedupe_tx.clone();
        let ld_for_sched = Arc::clone(&latest_dedupe);
        let ldm_for_sched = Arc::clone(&latest_dedupe_by_mode);

        let scheduler = Scheduler::new(
            Arc::clone(&db),
            Arc::clone(&scanner),
            Arc::new(move |sched| {
                let db_c = Arc::clone(&db_for_sched);
                let sc_c = Arc::clone(&scanner_for_sched);
                let wt_c = watcher_for_sched.clone();
                let ar_c = Arc::clone(&active_root_for_sched);
                let sl_c = Arc::clone(&scan_launch_for_sched);
                let se_c = Arc::clone(&save_err_for_sched);
                let mr_c = Arc::clone(&media_roots_for_sched);
                let da_c = Arc::clone(&da_for_sched);
                let dc_c = Arc::clone(&dc_for_sched);
                let dp_c = Arc::clone(&dp_for_sched);
                let dtx_c = dtx_for_sched.clone();
                let ld_c = Arc::clone(&ld_for_sched);
                let ldm_c = Arc::clone(&ldm_for_sched);
                Box::pin(async move {
                    let Some(launch_guard) = scan::ScanLaunchGuard::try_acquire(&sl_c) else {
                        return Err("A scan is already in progress".to_string());
                    };
                    let snapshot = scan::execute_scan_task(
                        Arc::clone(&db_c),
                        sc_c,
                        wt_c,
                        ar_c,
                        se_c,
                        Arc::clone(&mr_c),
                        launch_guard,
                        PathBuf::from(&sched.path),
                        None,
                        true,
                        allow_local_webhooks,
                        product,
                    )
                    .await?;
                    if let Some(mode) = sched.auto_dedupe_mode {
                        let outcome = dedupe::run_scheduled_dedupe(
                            db_c,
                            mr_c,
                            da_c,
                            dc_c,
                            dp_c,
                            dtx_c,
                            ld_c,
                            ldm_c,
                            snapshot,
                            mode,
                            sched.dedupe_alert_gb,
                            allow_local_webhooks,
                            product,
                        )
                        .await;
                        Ok(outcome)
                    } else {
                        Ok(ScheduledRunOutcome::default())
                    }
                })
            }),
        );
        Arc::new(Self {
            db,
            scanner,
            auth,
            scheduler,
            watcher,
            web_dir,
            base_scan_roots,
            active_scan_root,
            scan_launch_active,
            last_scan_save_error,
            allowed_media_roots,
            image_decode_semaphore: Arc::new(Semaphore::new(2)),
            allow_local_webhooks,
            allow_unauth_localhost,
            product,
            daemon_features,
            initial_path,
            launch_token,
            launch_token_redeemed: Arc::new(AtomicBool::new(false)),
            desktop_session_cookie,
            desktop_cookie_name,
            version,
            shutdown_tx,
            shutdown_rx,
            dedupe_active,
            dedupe_cancel,
            dedupe_progress,
            dedupe_tx,
            latest_dedupe,
            latest_dedupe_by_mode,
        })
    }

    pub fn start_scheduler(&self, shutdown: watch::Receiver<bool>) {
        self.scheduler.start(shutdown);
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let api_router = Router::new()
        .route("/api/health", get(system::handle_health))
        .route("/api/product", get(system::handle_product))
        .route("/api/reveal", post(system::handle_reveal))
        .route("/api/terminal", post(system::handle_open_terminal))
        .route("/api/quicklook", post(system::handle_quick_look))
        .route("/api/browse", post(system::handle_browse))
        .route("/api/open-fda", post(system::handle_open_fda))
        .route("/api/tree", get(system::handle_tree_subtree))
        .route("/api/files", get(system::handle_files_list))
        .route(
            "/api/collector/remediate",
            post(system::handle_collector_remediate),
        )
        .route("/api/auth/status", get(system::handle_auth_status))
        .route("/api/auth/login", post(system::handle_auth_login))
        .route("/api/auth/logout", post(system::handle_auth_logout))
        .route("/api/auth/password", post(system::handle_auth_password))
        .route("/api/volumes", get(system::handle_volumes))
        .route("/api/scan", post(scan::handle_scan))
        .route("/api/scan/cancel", post(scan::handle_scan_cancel))
        .route("/api/scan/status", get(scan::handle_scan_status))
        .route("/api/scan/events", get(scan::handle_scan_events))
        .route("/api/scan/latest", get(scan::handle_scan_latest))
        .route("/api/history", get(scan::handle_history_list))
        .route("/api/history/compare", post(scan::handle_history_compare))
        .route("/api/history/prune", post(scan::handle_history_prune))
        .route(
            "/api/history/{id}",
            get(scan::handle_history_item_get).delete(scan::handle_history_item_delete),
        )
        .route(
            "/api/schedules",
            get(schedules::handle_schedules_list).post(schedules::handle_schedules_save),
        )
        .route(
            "/api/schedules/{id}",
            put(schedules::handle_schedules_update).delete(schedules::handle_schedules_delete),
        )
        .route(
            "/api/schedules/{id}/run",
            post(schedules::handle_schedules_run),
        )
        .route(
            "/api/settings",
            get(schedules::handle_settings_get)
                .post(schedules::handle_settings_save)
                .put(schedules::handle_settings_save),
        )
        .route("/api/alerts/test", post(schedules::handle_alerts_test))
        .route("/api/export", get(system::handle_export))
        .route("/api/bloat", get(system::handle_bloat))
        .route("/api/duplicates", post(dedupe::handle_duplicates))
        .route(
            "/api/duplicates/events",
            get(dedupe::handle_duplicates_events),
        )
        .route(
            "/api/duplicates/cancel",
            post(dedupe::handle_duplicates_cancel),
        )
        .route("/api/duplicates/rank", post(dedupe::handle_duplicates_rank))
        .route(
            "/api/media/capabilities",
            get(media::handle_media_capabilities),
        )
        .route("/api/media/image", get(media::handle_media_image))
        .route("/api/media/video", get(media::handle_media_video))
        .route(
            "/api/media/video/storyboard",
            get(media::handle_media_video_storyboard),
        )
        .route(
            "/api/remediate/plan",
            post(remediate::handle_remediate_plan),
        )
        .route(
            "/api/remediate/execute",
            post(remediate::handle_remediate_execute),
        )
        .route(
            "/api/remediate/journal",
            get(remediate::handle_remediate_journal),
        )
        .route(
            "/api/{*rest}",
            axum::routing::any(system::handle_api_not_found),
        )
        .route("/api", axum::routing::any(system::handle_api_not_found));

    api_router
        .fallback(handle_static_fallback)
        .with_state(Arc::clone(&state))
        .layer(axum_mw::from_fn_with_state(
            Arc::clone(&state),
            middleware::auth_middleware,
        ))
        .layer(axum_mw::from_fn(middleware::csrf_middleware))
        .layer(axum_mw::from_fn(middleware::gzip_middleware))
        .layer(axum_mw::from_fn(middleware::security_headers_middleware))
}

async fn handle_static_fallback(
    State(state): State<Arc<AppState>>,
    uri: axum::http::Uri,
) -> Response {
    let raw_path = uri.path();
    if raw_path.starts_with("/api/") || raw_path == "/api" {
        return system::handle_api_not_found().await;
    }

    let rel_path = sanitize_static_rel_path(raw_path);

    if let Some(ref web_dir) = state.web_dir {
        let Ok(canon_web_dir) = std::fs::canonicalize(web_dir) else {
            return (StatusCode::NOT_FOUND, "Not Found").into_response();
        };
        if let Some(ref rel) = rel_path
            && !rel.is_empty()
            && *rel != "index.html"
        {
            let disk_path = web_dir.join(rel);
            if std::fs::symlink_metadata(&disk_path).is_ok() {
                let Ok(canon_disk) = std::fs::canonicalize(&disk_path) else {
                    return (StatusCode::FORBIDDEN, "Forbidden").into_response();
                };
                if !canon_disk.starts_with(&canon_web_dir) {
                    return (StatusCode::FORBIDDEN, "Forbidden").into_response();
                }
                if canon_disk.is_file()
                    && let Ok(bytes) = tokio::fs::read(&canon_disk).await
                {
                    return static_asset_response(rel, bytes);
                }
            }
        }
        let index_path = web_dir.join("index.html");
        if let Ok(canon_index) = std::fs::canonicalize(&index_path)
            && canon_index.starts_with(&canon_web_dir)
            && canon_index.is_file()
            && let Ok(bytes) = tokio::fs::read(&canon_index).await
        {
            return html_index_response(bytes);
        }
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }

    if let Some(ref rel) = rel_path
        && !rel.is_empty()
        && *rel != "index.html"
        && let Some((_, bytes)) = embedded_web::EMBEDDED_ASSETS
            .iter()
            .find(|(name, _)| *name == rel.as_str())
    {
        return static_asset_response(rel, (*bytes).to_vec());
    }

    if let Some((_, bytes)) = embedded_web::EMBEDDED_ASSETS
        .iter()
        .find(|(name, _)| *name == "index.html")
    {
        return html_index_response((*bytes).to_vec());
    }

    (StatusCode::NOT_FOUND, "Web UI assets not bundled").into_response()
}

fn sanitize_static_rel_path(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for comp in Path::new(raw.trim_start_matches('/')).components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

fn static_asset_response(rel_path: &str, bytes: Vec<u8>) -> Response {
    let mime = mime_for_path(rel_path);
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    if rel_path.starts_with("assets/") {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    resp
}

fn html_index_response(bytes: Vec<u8>) -> Response {
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

fn mime_for_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
