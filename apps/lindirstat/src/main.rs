use std::path::PathBuf;

use clap::Parser;
use dirstat_desktop::{DesktopCli, run_app};
use dirstat_scan::product::ProductKind;

#[derive(Debug, Parser)]
#[command(
    name = "lindirstat",
    version = env!("CARGO_PKG_VERSION"),
    about = "LinDirStat desktop storage analyzer and deduplication suite for Linux"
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

fn resolve_data_dir(
    explicit: Option<PathBuf>,
    xdg_data_home: Option<PathBuf>,
    home: Option<PathBuf>,
) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if let Some(xdg) = xdg_data_home
        && !xdg.as_os_str().is_empty()
    {
        return xdg.join("lindirstat");
    }
    if let Some(home_dir) = home {
        return home_dir.join(".local/share/lindirstat");
    }
    PathBuf::from(".lindirstat")
}

#[cfg(target_os = "linux")]
fn configure_linux_webkit_env() {
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let has_nvidia = std::path::Path::new("/proc/driver/nvidia/version").exists()
            || std::path::Path::new("/sys/module/nvidia").exists();
        if on_wayland || has_nvidia {
            // SAFETY: Called on the very first line of `main()` before spawning any threads.
            unsafe {
                std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
            }
        }
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    configure_linux_webkit_env();

    let cli = Cli::parse();
    let data_dir = resolve_data_dir(
        cli.data_dir,
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    );
    let initial_path = dirstat_desktop::resolve_initial_path(cli.path);

    if let Err(err) = run_app(
        ProductKind::LinDirStat,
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
        eprintln!("[LinDirStat] FATAL: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_serve_and_browser_flags() {
        let cli = Cli::parse_from([
            "lindirstat",
            "--serve",
            "--host",
            "0.0.0.0",
            "--port",
            "9000",
        ]);
        assert!(cli.serve);
        assert!(!cli.browser);
        assert_eq!(cli.host, "0.0.0.0");
        assert_eq!(cli.port, 9000);

        let cli_browser = Cli::parse_from(["lindirstat", "--browser"]);
        assert!(!cli_browser.serve);
        assert!(cli_browser.browser);
        assert_eq!(cli_browser.host, "127.0.0.1");
        assert_eq!(cli_browser.port, 8742);

        let cli_path = Cli::parse_from(["lindirstat", "/home/alice/Videos"]);
        assert_eq!(cli_path.path, Some(PathBuf::from("/home/alice/Videos")));
        assert!(Cli::try_parse_from(["lindirstat", "--serve", "--browser"]).is_err());
    }

    #[test]
    fn resolve_data_dir_respects_xdg_and_home() {
        assert_eq!(
            resolve_data_dir(
                None,
                Some(PathBuf::from("/data/xdg")),
                Some(PathBuf::from("/home/u"))
            ),
            PathBuf::from("/data/xdg/lindirstat")
        );
        assert_eq!(
            resolve_data_dir(None, None, Some(PathBuf::from("/home/u"))),
            PathBuf::from("/home/u/.local/share/lindirstat")
        );
    }
}
