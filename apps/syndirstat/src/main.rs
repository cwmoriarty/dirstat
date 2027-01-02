use std::path::{Path, PathBuf};

use clap::Parser;
use dirstat_scan::product::ProductKind;
use dirstat_server::{ServerConfig, reset_password_for_product, shutdown_signal, start_server};

#[derive(Debug, Parser)]
#[command(
    name = "syndirstat",
    version = env!("CARGO_PKG_VERSION"),
    about = "SynDirStat storage analysis and deduplication server for Synology NAS"
)]
struct Cli {
    #[arg(long, default_value = "0.0.0.0", help = "HTTP host binding")]
    host: String,

    #[arg(long, default_value_t = 8742, help = "HTTP listening port")]
    port: u16,

    #[arg(
        long = "data-dir",
        help = "Path to persistent data directory (for SQLite DB)"
    )]
    data_dir: Option<PathBuf>,

    #[arg(
        long = "web-dir",
        help = "Optional path to static Web UI dist directory"
    )]
    web_dir: Option<PathBuf>,

    #[arg(
        long = "reset-password",
        help = "Clear any stored web access password and exit"
    )]
    reset_password: bool,
}

fn resolve_data_dir(
    explicit: Option<PathBuf>,
    home: Option<PathBuf>,
    syno_exists: bool,
) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if syno_exists {
        return PathBuf::from("/var/packages/syn-dirstat/var");
    }
    if let Some(home_dir) = home {
        return home_dir.join(".syndirstat");
    }
    PathBuf::from(".syndirstat")
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let version = env!("CARGO_PKG_VERSION");
    let data_dir = resolve_data_dir(
        cli.data_dir,
        std::env::var_os("HOME").map(PathBuf::from),
        Path::new("/var/packages/syn-dirstat").is_dir(),
    );

    if cli.reset_password {
        if let Err(err) = reset_password_for_product(&data_dir, ProductKind::SynDirStat) {
            eprintln!("[SynDirStat] FATAL: Failed to reset password: {err}");
            std::process::exit(1);
        }
        eprintln!(
            "[SynDirStat] Access password cleared in {}.",
            data_dir.display()
        );
        return;
    }

    eprintln!("[SynDirStat] Starting syndirstat v{version}...");
    eprintln!("[SynDirStat] Data directory: {}", data_dir.display());

    let bound = match start_server(ServerConfig {
        product: ProductKind::SynDirStat,
        host: cli.host,
        port: cli.port,
        data_dir,
        web_dir: cli.web_dir,
        initial_path: None,
        launch_token: None,
        allow_unauth_localhost: true,
        daemon_features: true,
    })
    .await
    {
        Ok(b) => b,
        Err(err) => {
            eprintln!("[SynDirStat] FATAL: {err}");
            std::process::exit(1);
        }
    };

    eprintln!(
        "[SynDirStat] HTTP server listening on http://{}/",
        bound.addr
    );

    shutdown_signal().await;
    eprintln!("[SynDirStat] Shutdown signal received, stopping gracefully...");
    let _ = bound.shutdown_tx.send(());
    match bound.handle.await {
        Ok(Ok(())) => eprintln!("[SynDirStat] Cleanly stopped."),
        Ok(Err(err)) => {
            eprintln!("[SynDirStat] Server error: {err}");
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("[SynDirStat] Server task panicked: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_defaults_match_synology_dsm_expectations() {
        let cli = Cli::parse_from(["syndirstat"]);
        assert_eq!(cli.host, "0.0.0.0");
        assert_eq!(cli.port, 8742);
        assert!(!cli.reset_password);
        assert!(cli.data_dir.is_none());
        assert!(cli.web_dir.is_none());
    }

    #[test]
    fn resolve_data_dir_prefers_explicit_then_synology_then_home() {
        assert_eq!(
            resolve_data_dir(
                Some(PathBuf::from("/custom")),
                Some(PathBuf::from("/home/u")),
                true
            ),
            PathBuf::from("/custom")
        );
        assert_eq!(
            resolve_data_dir(None, Some(PathBuf::from("/home/u")), true),
            PathBuf::from("/var/packages/syn-dirstat/var")
        );
        assert_eq!(
            resolve_data_dir(None, Some(PathBuf::from("/home/u")), false),
            PathBuf::from("/home/u/.syndirstat")
        );
    }
}
