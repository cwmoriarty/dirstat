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
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::auth::AuthManager;
use crate::server::{AppState, build_router};
use crate::watcher::FsWatcher;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub product: ProductKind,
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub launch_token: Option<String>,
    pub allow_unauth_localhost: bool,
    pub daemon_features: bool,
}

pub struct BoundServer {
    pub addr: SocketAddr,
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
pub fn reset_password(data_dir: &Path) -> Result<(), String> {
    let db = Arc::new(
        Database::new(data_dir)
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
    let db = Arc::new(Database::new(&cfg.data_dir).map_err(|e| {
        format!(
            "failed to initialize database at {}: {e}",
            cfg.data_dir.display()
        )
    })?);
    let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));

    // Only run background filesystem watcher and cron scheduler in daemon / --serve mode.
    let watcher = if cfg.daemon_features {
        let w = FsWatcher::start(Arc::clone(&db));
        if let Ok(recent) = db.list_snapshots(8) {
            for snap in recent {
                w.watch_path(Path::new(&snap.root_path));
            }
        }
        Some(w)
    } else {
        None
    };

    let version = env!("CARGO_PKG_VERSION").to_string();

    let state = AppState::with_product_desktop_and_daemon(
        Arc::clone(&db),
        Arc::clone(&scanner),
        watcher,
        cfg.web_dir,
        cfg.product,
        cfg.launch_token,
        cfg.daemon_features,
        version,
    );

    let (sched_tx, sched_rx) = watch::channel(false);
    if cfg.daemon_features {
        state.start_scheduler(sched_rx);
    }

    let app = build_router(Arc::clone(&state));
    let bind_addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| format!("failed to bind {bind_addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to query local_addr: {e}"))?;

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
            let _ = sched_tx.send(true);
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
        shutdown_tx,
        handle,
    })
}
