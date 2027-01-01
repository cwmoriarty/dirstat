#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;

use clap::Parser;
use dirstat_desktop::{DesktopCli, run_app};
use dirstat_scan::product::ProductKind;

#[derive(Debug, Parser)]
#[command(
    name = "dirstat",
    version = env!("CARGO_PKG_VERSION"),
    about = "DirStat desktop storage analyzer and duplicate cleaner for Windows 10/11"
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

    #[arg(long, help = "Store data beside the executable (zero registry writes)")]
    portable: bool,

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
    portable: bool,
    exe_dir: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if let Some(ref dir) = exe_dir
        && (portable || dir.join("portable.txt").exists())
    {
        return dir.join("dirstat-data");
    }
    if let Some(base) = local_app_data {
        return base.join("DirStat");
    }
    PathBuf::from(".dirstat")
}

#[cfg(windows)]
fn attach_parent_console_if_cli() {
    let has_cli_args = std::env::args_os().skip(1).any(|arg| {
        let s = arg.to_string_lossy();
        s.starts_with('-')
    });
    if has_cli_args {
        // SAFETY: Best-effort attachment to the parent terminal console (no-op if launched from Explorer).
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(
                windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
    }
}

fn main() {
    #[cfg(windows)]
    attach_parent_console_if_cli();

    let cli = Cli::parse();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));
    let data_dir = resolve_data_dir(
        cli.data_dir,
        cli.portable,
        exe_dir,
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
    );
    let initial_path = dirstat_desktop::resolve_initial_path(cli.path);

    if let Err(err) = run_app(
        ProductKind::DirStat,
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
        eprintln!("[DirStat] FATAL: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_data_dir_respects_explicit_portable_and_localappdata() {
        assert_eq!(
            resolve_data_dir(
                Some(PathBuf::from("D:/data")),
                false,
                Some(PathBuf::from("C:/Tools/DirStat")),
                Some(PathBuf::from("C:/Users/a/AppData/Local"))
            ),
            PathBuf::from("D:/data")
        );
        assert_eq!(
            resolve_data_dir(
                None,
                true,
                Some(PathBuf::from("C:/Tools/DirStat")),
                Some(PathBuf::from("C:/Users/a/AppData/Local"))
            ),
            PathBuf::from("C:/Tools/DirStat/dirstat-data")
        );
        assert_eq!(
            resolve_data_dir(
                None,
                false,
                None,
                Some(PathBuf::from("C:/Users/a/AppData/Local"))
            ),
            PathBuf::from("C:/Users/a/AppData/Local/DirStat")
        );
    }

    #[test]
    fn cli_accepts_positional_path_and_rejects_serve_plus_browser() {
        let cli = Cli::parse_from(["dirstat", r"C:\Users\alice\Downloads"]);
        assert_eq!(cli.path, Some(PathBuf::from(r"C:\Users\alice\Downloads")));
        assert!(Cli::try_parse_from(["dirstat", "--serve", "--browser"]).is_err());
    }
}
