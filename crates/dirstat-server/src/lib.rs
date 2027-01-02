pub mod alerts;
pub mod auth;
pub mod media;
pub mod scheduler;
pub mod server;
pub mod watcher;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use dirstat_scan::db::Database;
use dirstat_scan::platform::RealPlatform;
use dirstat_scan::product::ProductKind;
use dirstat_scan::scanner::Scanner;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::auth::AuthManager;
use crate::server::{AppState, ServerStateOptions, build_router};
use crate::watcher::FsWatcher;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub product: ProductKind,
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub initial_path: Option<PathBuf>,
    pub launch_token: Option<String>,
    pub allow_unauth_localhost: bool,
    pub daemon_features: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            product: ProductKind::SynDirStat,
            host: "127.0.0.1".to_string(),
            port: 8742,
            data_dir: PathBuf::from(".dirstat"),
            web_dir: None,
            initial_path: None,
            launch_token: None,
            allow_unauth_localhost: true,
            daemon_features: false,
        }
    }
}

pub struct BoundServer {
    pub addr: SocketAddr,
    pub initial_theme: String,
    pub shutdown_tx: oneshot::Sender<()>,
    pub handle: JoinHandle<Result<(), String>>,
}

/// Generates a cryptographically random 256-bit hex token for desktop loopback sessions.
pub fn generate_launch_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("failed to generate launch token: {e}"))?;
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Clears any stored web access password and rotates the session signing secret.
/// Checks `dirstat.db` and `syndirstat.db` so desktop and NAS installs both reset cleanly.
pub fn reset_password(data_dir: &Path) -> Result<(), String> {
    let modern = data_dir.join("dirstat.db");
    let legacy = data_dir.join("syndirstat.db");
    let product = if modern.exists() && !legacy.exists() {
        ProductKind::FinderStat
    } else if legacy.exists() {
        ProductKind::SynDirStat
    } else {
        ProductKind::FinderStat
    };
    reset_password_for_product(data_dir, product)
}

/// Clears any stored web access password for the database associated with `product`.
pub fn reset_password_for_product(data_dir: &Path, product: ProductKind) -> Result<(), String> {
    let db = Arc::new(
        Database::open_for_product(data_dir, product)
            .map_err(|e| format!("failed to open database at {}: {e}", data_dir.display()))?,
    );
    let auth = AuthManager::new(Some(db));
    auth.set_password("")
}

/// Resolves on Ctrl+C or Unix SIGTERM for clean server shutdown.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// Starts the shared `dirstat-server` Axum HTTP + SSE + Media server bound to `cfg.host:cfg.port`.
pub async fn start_server(cfg: ServerConfig) -> Result<BoundServer, String> {
    let db = Arc::new(
        Database::open_for_product(&cfg.data_dir, cfg.product).map_err(|e| {
            format!(
                "failed to initialize database at {}: {e}",
                cfg.data_dir.display()
            )
        })?,
    );
    let initial_theme = {
        let db_theme = Arc::clone(&db);
        tokio::task::spawn_blocking(move || {
            db_theme
                .get_settings()
                .ok()
                .map(|s| s.theme)
                .filter(|t| t == "light" || t == "dark")
                .unwrap_or_else(|| "dark".to_string())
        })
        .await
        .unwrap_or_else(|_| "dark".to_string())
    };
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));

    // Bind BEFORE spawning watchers/schedulers so port errors fail fast and we know the bound port
    // (needed for port-scoped desktop session cookie names).
    let bind_host = cfg
        .host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let listener = TcpListener::bind((bind_host, cfg.port))
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                format!(
                    "Port {} is already in use; pass --port <other> to choose a different port",
                    cfg.port
                )
            } else {
                format!("failed to bind {}:{}: {e}", cfg.host, cfg.port)
            }
        })?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to query local_addr: {e}"))?;

    // Only run background filesystem watcher and cron scheduler in daemon / --serve mode.
    let watcher = if cfg.daemon_features {
        Some(FsWatcher::start(Arc::clone(&db)))
    } else {
        None
    };

    // Register initial snapshot watches asynchronously AFTER binding so startup never blocks.
    if let Some(ref w) = watcher {
        let w_init = Arc::clone(w);
        let db_init = Arc::clone(&db);
        tokio::task::spawn_blocking(move || {
            if let Ok(recent) = db_init.list_snapshots(8) {
                for snap in recent {
                    w_init.watch_path_if_within_limit(Path::new(&snap.root_path), snap.total_dirs);
                }
            }
        });
    }

    let version = env!("CARGO_PKG_VERSION").to_string();

    let state = AppState::from_server_options(
        Arc::clone(&db),
        Arc::clone(&scanner),
        watcher,
        ServerStateOptions {
            web_dir: cfg.web_dir,
            product: cfg.product,
            launch_token: cfg.launch_token,
            daemon_features: cfg.daemon_features,
            allow_unauth_localhost: cfg.allow_unauth_localhost,
            initial_path: cfg.initial_path,
            bound_port: local_addr.port(),
            version,
        },
    );

    if cfg.daemon_features {
        state.start_scheduler(state.shutdown_rx.clone());
    }

    let app = build_router(Arc::clone(&state));

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let scanner_for_shutdown = Arc::clone(&scanner);
    let state_for_shutdown = Arc::clone(&state);

    let handle = tokio::spawn(async move {
        let res = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
            let _ = state_for_shutdown.shutdown_tx.send(true);
            scanner_for_shutdown.cancel();
            state_for_shutdown
                .dedupe_cancel
                .store(true, Ordering::Release);
        })
        .await;
        res.map_err(|e| format!("server exited with error: {e}"))
    });

    Ok(BoundServer {
        addr: local_addr,
        initial_theme,
        shutdown_tx,
        handle,
    })
}
