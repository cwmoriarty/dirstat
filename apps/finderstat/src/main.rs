use std::path::PathBuf;

use clap::Parser;
use dirstat_desktop::{DesktopCli, run_app};
use dirstat_scan::product::ProductKind;

#[derive(Debug, Parser)]
#[command(
    name = "finderstat",
    version = env!("CARGO_PKG_VERSION"),
    about = "FinderStat desktop storage analyzer and deduplication suite for macOS"
)]
struct Cli {
    #[arg(
        long,
        conflicts_with = "browser",
        help = "Run in HTTP server mode without opening a desktop window"
    )]
    serve: bool,

    #[arg(
        long,
        conflicts_with = "serve",
        help = "Run in HTTP server mode and open the UI in the default browser"
    )]
    browser: bool,

    #[arg(
        long,
        default_value = "127.0.0.1",
        help = "HTTP host binding for --serve/--browser"
    )]
    host: String,

    #[arg(
        long,
        default_value_t = 8742,
        help = "HTTP listening port for --serve/--browser"
    )]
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

    #[arg(value_name = "PATH", help = "Optional folder path to scan on startup")]
    path: Option<PathBuf>,
}

fn resolve_data_dir(explicit: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if let Some(home_dir) = home {
        return home_dir.join("Library/Application Support/FinderStat");
    }
    PathBuf::from(".finderstat")
}

/// Filters out macOS LaunchServices `-psn_*` process serial number arguments when launched from Finder.
fn filtered_args<I, S>(args: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    args.into_iter()
        .map(Into::into)
        .enumerate()
        .filter(|(idx, arg)| *idx == 0 || !arg.starts_with("-psn_"))
        .map(|(_, arg)| arg)
        .collect()
}

fn main() {
    let args = filtered_args(std::env::args());
    let cli = Cli::parse_from(args);
    let data_dir = resolve_data_dir(cli.data_dir, std::env::var_os("HOME").map(PathBuf::from));

    let initial_path = dirstat_desktop::resolve_initial_path(cli.path);

    if let Err(err) = run_app(
        ProductKind::FinderStat,
        DesktopCli {
            serve: cli.serve,
            browser: cli.browser,
            host: cli.host,
            port: cli.port,
            data_dir,
            web_dir: cli.web_dir,
            initial_path,
            reset_password: cli.reset_password,
        },
    ) {
        eprintln!("[FinderStat] FATAL: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_filters_macos_launch_services_psn_arg() {
        let args = filtered_args(["finderstat", "-psn_0_123456", "--serve", "--port", "9090"]);
        let cli = Cli::parse_from(args);
        assert!(cli.serve);
        assert_eq!(cli.port, 9090);
        assert_eq!(cli.host, "127.0.0.1");
        assert!(cli.path.is_none());
    }

    #[test]
    fn cli_accepts_positional_path_and_rejects_serve_plus_browser() {
        let cli = Cli::parse_from(["finderstat", "/Users/alice/Downloads"]);
        assert_eq!(cli.path, Some(PathBuf::from("/Users/alice/Downloads")));
        assert!(Cli::try_parse_from(["finderstat", "--serve", "--browser"]).is_err());
    }

    #[test]
    fn resolve_data_dir_uses_macos_application_support() {
        assert_eq!(
            resolve_data_dir(None, Some(PathBuf::from("/Users/alice"))),
            PathBuf::from("/Users/alice/Library/Application Support/FinderStat")
        );
        assert_eq!(
            resolve_data_dir(
                Some(PathBuf::from("/tmp/fs")),
                Some(PathBuf::from("/Users/alice"))
            ),
            PathBuf::from("/tmp/fs")
        );
    }
}
