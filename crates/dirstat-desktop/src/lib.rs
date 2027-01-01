#[cfg(any(all(feature = "desktop", target_os = "linux"), test))]
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
#[cfg(any(feature = "desktop", test))]
use std::sync::mpsc;
#[cfg(any(feature = "desktop", test))]
use std::time::Duration;

use dirstat_scan::platform::strip_extended_win_path;
use dirstat_scan::product::ProductKind;
use dirstat_server::{ServerConfig, reset_password, shutdown_signal, start_server};
#[cfg(any(feature = "desktop", test))]
use serde::{Deserialize, Serialize};

#[cfg(any(feature = "desktop", test))]
const DEFAULT_WIN_WIDTH: u32 = 1200;
#[cfg(any(feature = "desktop", test))]
const DEFAULT_WIN_HEIGHT: u32 = 780;
#[cfg(any(feature = "desktop", test))]
const MIN_WIN_WIDTH: u32 = 860;
#[cfg(any(feature = "desktop", test))]
const MIN_WIN_HEIGHT: u32 = 560;
#[cfg(feature = "desktop")]
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopCli {
    pub serve: bool,
    pub browser: bool,
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub initial_path: Option<PathBuf>,
    pub reset_password: bool,
}

#[cfg(any(feature = "desktop", test))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WindowGeometry {
    width: u32,
    height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    y: Option<i32>,
    #[serde(default)]
    maximized: bool,
}

#[cfg(any(feature = "desktop", test))]
impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            width: DEFAULT_WIN_WIDTH,
            height: DEFAULT_WIN_HEIGHT,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

#[cfg(any(feature = "desktop", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MonitorRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

/// Normalizes an optional CLI path into an absolute directory suitable for `initial_path`.
/// Files resolve to their parent directory; relative paths resolve against `current_dir`.
pub fn resolve_initial_path(raw: Option<PathBuf>) -> Option<PathBuf> {
    let p = raw?;
    if p.as_os_str().is_empty() {
        return None;
    }
    let abs = if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|cwd| cwd.join(&p)).unwrap_or(p)
    };
    let clean = strip_extended_win_path(&abs);
    if clean.is_file() {
        clean.parent().map(Path::to_path_buf)
    } else {
        Some(clean)
    }
}

/// Opens a URL or local file path in the OS default web browser (best-effort).
///
/// - On Windows, calls Win32 `ShellExecuteW` directly (never `cmd /C start`) to prevent shell
///   metacharacter injection.
/// - On Unix, detaches stdio and reaps the child process on a tiny waiter thread so no `<defunct>`
///   zombies accumulate.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        spawn_and_reap("/usr/bin/open", &[url])
            .or_else(|_| spawn_and_reap("open", &[url]))
            .map_err(|e| format!("failed to launch browser via open: {e}"))
    }

    #[cfg(target_os = "linux")]
    {
        spawn_and_reap("xdg-open", &[url])
            .map_err(|e| format!("failed to launch browser via xdg-open: {e}"))
    }

    #[cfg(target_os = "windows")]
    {
        open_in_browser_windows(url)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = url;
        Err("opening browser is not supported on this platform".to_string())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn spawn_and_reap(program: &str, args: &[&str]) -> std::io::Result<()> {
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let _ = std::thread::Builder::new()
        .name("browser-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[cfg(target_os = "windows")]
fn open_in_browser_windows(url: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    if url.contains('\0') {
        return Err("invalid URL containing NUL byte".to_string());
    }
    let open_verb: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
    // SAFETY: `open_verb` and `target` are valid NUL-terminated UTF-16 strings.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            open_verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result as isize) > 32 {
        Ok(())
    } else {
        Err(format!(
            "ShellExecuteW failed with code {}",
            result as isize
        ))
    }
}

#[cfg(any(all(feature = "desktop", target_os = "linux"), test))]
fn has_linux_display(display: Option<&OsStr>, wayland: Option<&OsStr>) -> bool {
    display.is_some_and(|v| !v.is_empty()) || wayland.is_some_and(|v| !v.is_empty())
}

#[cfg(any(feature = "desktop", test))]
fn is_allowed_navigation_uri(uri: &str, allowed_origin: &str, allowed_blob: &str) -> bool {
    if uri == "about:blank" || uri == allowed_origin || uri.starts_with(allowed_blob) {
        return true;
    }
    if let Some(rest) = uri.strip_prefix(allowed_origin) {
        return rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#');
    }
    false
}

#[cfg(any(feature = "desktop", test))]
fn deduplicate_download_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .filter(|e| !e.is_empty());

    for idx in 1..=9999u32 {
        let name = match &ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

#[cfg(any(feature = "desktop", test))]
fn resolve_dropped_directory(paths: &[PathBuf]) -> Option<PathBuf> {
    for raw in paths {
        let clean = strip_extended_win_path(raw);
        if clean.is_dir() {
            return Some(clean);
        }
        if clean.is_file()
            && let Some(parent) = clean.parent()
        {
            return Some(parent.to_path_buf());
        }
    }
    None
}

#[cfg(any(feature = "desktop", test))]
fn build_drop_path_script(dir: &Path) -> String {
    let dir_str = dir.to_string_lossy();
    let json_path = serde_json::to_string(dir_str.as_ref()).unwrap_or_else(|_| "\"\"".to_string());
    let safe_json = json_path
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!(
        "window.dispatchEvent(new CustomEvent('dirstat:drop-path', {{ detail: {safe_json} }}));"
    )
}

#[cfg(any(feature = "desktop", test))]
fn load_window_geometry(data_dir: &Path) -> WindowGeometry {
    let path = data_dir.join("window.json");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<WindowGeometry>(&raw).ok())
        .unwrap_or_default()
}

#[cfg(any(feature = "desktop", test))]
fn save_window_geometry(data_dir: &Path, geom: &WindowGeometry) {
    let _ = std::fs::create_dir_all(data_dir);
    let path = data_dir.join("window.json");
    let tmp = data_dir.join("window.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(geom) {
        if std::fs::write(&tmp, &json).is_ok() {
            if std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::write(&path, &json);
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::write(&path, &json);
        }
    }
}

#[cfg(any(feature = "desktop", test))]
fn clamp_window_geometry(
    geom: &WindowGeometry,
    monitors: &[MonitorRect],
    primary: Option<MonitorRect>,
) -> WindowGeometry {
    let target_monitor = if let (Some(x), Some(y)) = (geom.x, geom.y) {
        monitors
            .iter()
            .copied()
            .find(|m| {
                let right = m.x.saturating_add(m.width as i32);
                let bottom = m.y.saturating_add(m.height as i32);
                x >= m.x && x < right && y >= m.y && y < bottom
            })
            .or(primary)
            .or_else(|| monitors.first().copied())
    } else {
        primary.or_else(|| monitors.first().copied())
    };

    let mut width = geom.width.max(MIN_WIN_WIDTH);
    let mut height = geom.height.max(MIN_WIN_HEIGHT);
    let mut x = geom.x;
    let mut y = geom.y;

    if let Some(mon) = target_monitor {
        if mon.width > 0 {
            let max_w = mon.width.max(MIN_WIN_WIDTH);
            width = width.min(max_w);
        }
        if mon.height > 0 {
            let max_h = mon.height.max(MIN_WIN_HEIGHT);
            height = height.min(max_h);
        }
        if let (Some(px), Some(py)) = (x, y) {
            let max_x = mon.x.saturating_add(mon.width.saturating_sub(width) as i32);
            let max_y = mon
                .y
                .saturating_add(mon.height.saturating_sub(height) as i32);
            x = Some(px.clamp(mon.x, max_x.max(mon.x)));
            y = Some(py.clamp(mon.y, max_y.max(mon.y)));
        }
    }

    WindowGeometry {
        width,
        height,
        x,
        y,
        maximized: geom.maximized,
    }
}

#[cfg(any(feature = "desktop", test))]
struct SignalOnDrop(mpsc::Sender<()>);
#[cfg(any(feature = "desktop", test))]
impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[cfg(any(feature = "desktop", test))]
fn join_thread_with_timeout(
    handle: std::thread::JoinHandle<()>,
    done_rx: &mpsc::Receiver<()>,
    timeout: Duration,
) -> bool {
    if done_rx.recv_timeout(timeout).is_ok() {
        let _ = handle.join();
        true
    } else {
        false
    }
}

/// Runs a desktop-capable dirstat app (`FinderStat`, `LinDirStat`, or `DirStat`) in either:
/// - Browser/server mode (`--serve`, `--browser`, or compiled without `desktop` feature)
/// - Native OS WebView window mode (`tao` + `wry` wrapping loopback `dirstat-server` with a 256-bit launch token)
pub fn run_app(product: ProductKind, cli: DesktopCli) -> Result<(), String> {
    let profile = product.profile();

    if cli.reset_password {
        reset_password(&cli.data_dir)?;
        eprintln!(
            "[{}] Access password cleared in {}.",
            profile.name,
            cli.data_dir.display()
        );
        return Ok(());
    }

    if cli.serve || cli.browser || !cfg!(feature = "desktop") {
        return run_server_mode(product, cli);
    }

    #[cfg(feature = "desktop")]
    {
        run_desktop_window(product, cli)
    }

    #[cfg(not(feature = "desktop"))]
    {
        run_server_mode(product, cli)
    }
}

fn run_server_mode(product: ProductKind, cli: DesktopCli) -> Result<(), String> {
    let profile = product.profile();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to start async runtime: {e}"))?;

    rt.block_on(async move {
        eprintln!(
            "[{}] Starting browser mode v{}...",
            profile.name, profile.version
        );
        eprintln!(
            "[{}] Data directory: {}",
            profile.name,
            cli.data_dir.display()
        );

        let base_cfg = ServerConfig {
            product,
            host: cli.host.clone(),
            port: cli.port,
            data_dir: cli.data_dir,
            web_dir: cli.web_dir,
            initial_path: cli.initial_path,
            launch_token: None,
            allow_unauth_localhost: true,
            daemon_features: true,
        };

        let bound = match start_server(base_cfg.clone()).await {
            Ok(b) => b,
            Err(err)
                if cli.browser
                    && cli.port == profile.default_port
                    && err.contains("already in use") =>
            {
                eprintln!(
                    "[{}] Port {} is already in use; retrying with an ephemeral port...",
                    profile.name, cli.port
                );
                let mut fallback_cfg = base_cfg;
                fallback_cfg.port = 0;
                start_server(fallback_cfg).await?
            }
            Err(err) => return Err(err),
        };

        let display_host = if cli.host == "0.0.0.0" {
            "127.0.0.1"
        } else if cli.host == "::" {
            "::1"
        } else {
            cli.host.as_str()
        };
        let url_host = if display_host.contains(':') && !display_host.starts_with('[') {
            format!("[{display_host}]")
        } else {
            display_host.to_string()
        };
        let url = format!("http://{url_host}:{}/", bound.addr.port());
        eprintln!("[{}] Listening on http://{}/", profile.name, bound.addr);

        if cli.browser
            && let Err(err) = open_in_browser(&url)
        {
            eprintln!(
                "[{}] Warning: could not open browser automatically: {err}",
                profile.name
            );
            eprintln!("[{}] Open {url} in your browser.", profile.name);
        }

        shutdown_signal().await;
        eprintln!("[{}] Shutdown signal received, stopping...", profile.name);
        let _ = bound.shutdown_tx.send(());
        match bound.handle.await {
            Ok(Ok(())) => {
                eprintln!("[{}] Cleanly stopped.", profile.name);
                Ok(())
            }
            Ok(Err(e)) => Err(e),
            Err(e) => Err(format!("server task failed: {e}")),
        }
    })
}

#[cfg(feature = "desktop")]
#[derive(Debug)]
enum DesktopUserEvent {
    DropPath(PathBuf),
}

#[cfg(feature = "desktop")]
fn monitor_to_logical_rect(mon: &tao::monitor::MonitorHandle) -> MonitorRect {
    let scale = mon.scale_factor().max(0.1);
    let pos = mon.position();
    let size = mon.size();
    MonitorRect {
        x: (f64::from(pos.x) / scale).round() as i32,
        y: (f64::from(pos.y) / scale).round() as i32,
        width: (f64::from(size.width) / scale).round().max(0.0) as u32,
        height: (f64::from(size.height) / scale).round().max(0.0) as u32,
    }
}

#[cfg(all(feature = "desktop", target_os = "windows"))]
fn apply_windows_dark_titlebar(window: &tao::window::Window) {
    use tao::platform::windows::WindowExtWindows;
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;

    const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: u32 = 19;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;

    let hwnd = window.hwnd() as windows_sys::Win32::Foundation::HWND;
    let enabled: i32 = 1;
    let size = std::mem::size_of::<i32>() as u32;
    // SAFETY: `hwnd` is a valid HWND owned by `window`, and `enabled` is a 4-byte Win32 BOOL.
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&enabled as *const i32).cast(),
            size,
        )
    };
    if hr < 0 {
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1,
                (&enabled as *const i32).cast(),
                size,
            )
        };
    }
}

#[cfg(feature = "desktop")]
fn run_desktop_window(product: ProductKind, cli: DesktopCli) -> Result<(), String> {
    use std::sync::{Arc, Mutex};

    use dirstat_server::generate_launch_token;
    use tao::dpi::{LogicalPosition, LogicalSize};
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::window::WindowBuilder;
    use wry::{DragDropEvent, NewWindowResponse, WebContext, WebViewBuilder};

    #[cfg(target_os = "linux")]
    {
        if !has_linux_display(
            std::env::var_os("DISPLAY").as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        ) {
            return Err(
                "No graphical display detected (DISPLAY/WAYLAND_DISPLAY unset). Run with --serve or --browser instead."
                    .to_string(),
            );
        }
    }

    let profile = product.profile();
    let launch_token = generate_launch_token()?;
    let data_dir = cli.data_dir.clone();
    let webview_data_dir = data_dir.join("webview2");
    let _ = std::fs::create_dir_all(&webview_data_dir);

    let (ready_tx, ready_rx) =
        mpsc::channel::<Result<(u16, tokio::sync::oneshot::Sender<()>), String>>();
    let (done_tx, done_rx) = mpsc::channel::<()>();

    let server_cfg = ServerConfig {
        product,
        host: "127.0.0.1".to_string(),
        port: 0,
        data_dir: cli.data_dir,
        web_dir: cli.web_dir,
        initial_path: cli.initial_path,
        launch_token: Some(launch_token.clone()),
        allow_unauth_localhost: false,
        daemon_features: false,
    };

    let server_thread = std::thread::Builder::new()
        .name("dirstat-server".to_string())
        .spawn(move || {
            let _done_signal = SignalOnDrop(done_tx);
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("failed to create Tokio runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                match start_server(server_cfg).await {
                    Ok(bound) => {
                        let port = bound.addr.port();
                        if ready_tx.send(Ok((port, bound.shutdown_tx))).is_err() {
                            return;
                        }
                        let _ = bound.handle.await;
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            });
        })
        .map_err(|e| format!("failed to spawn server thread: {e}"))?;

    let (port, shutdown_tx) = ready_rx
        .recv()
        .map_err(|_| "embedded server thread terminated before binding".to_string())??;

    let origin_prefix = format!("http://127.0.0.1:{port}");
    let blob_prefix = format!("blob:{origin_prefix}/");
    let start_url = format!("{origin_prefix}/?launch_token={launch_token}");

    let event_loop = EventLoopBuilder::<DesktopUserEvent>::with_user_event().build();
    let event_proxy = event_loop.create_proxy();

    #[cfg(target_os = "macos")]
    let _macos_menu = install_macos_menu_bar(&profile.name);

    let monitors: Vec<MonitorRect> = event_loop
        .available_monitors()
        .map(|m| monitor_to_logical_rect(&m))
        .collect();
    let primary_monitor = event_loop
        .primary_monitor()
        .map(|m| monitor_to_logical_rect(&m));
    let initial_geom =
        clamp_window_geometry(&load_window_geometry(&data_dir), &monitors, primary_monitor);

    let mut win_builder = WindowBuilder::new()
        .with_title(&profile.name)
        .with_inner_size(LogicalSize::new(
            f64::from(initial_geom.width),
            f64::from(initial_geom.height),
        ))
        .with_min_inner_size(LogicalSize::new(
            f64::from(MIN_WIN_WIDTH),
            f64::from(MIN_WIN_HEIGHT),
        ))
        .with_maximized(initial_geom.maximized);
    if let (Some(x), Some(y)) = (initial_geom.x, initial_geom.y) {
        win_builder = win_builder.with_position(LogicalPosition::new(f64::from(x), f64::from(y)));
    }

    let window = win_builder
        .build(&event_loop)
        .map_err(|e| format!("failed to create native window: {e}"))?;

    #[cfg(target_os = "windows")]
    apply_windows_dark_titlebar(&window);

    let allowed_origin = origin_prefix.clone();
    let allowed_blob = blob_prefix.clone();
    let last_download_dest: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let dest_for_start = Arc::clone(&last_download_dest);
    let dest_for_done = Arc::clone(&last_download_dest);

    let mut web_context = WebContext::new(Some(webview_data_dir));
    let builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&start_url)
        .with_background_color((20, 20, 21, 255))
        .with_clipboard(true)
        .with_hotkeys_zoom(true)
        .with_drag_drop_handler(move |event| {
            if let DragDropEvent::Drop { paths, .. } = event
                && let Some(dir) = resolve_dropped_directory(&paths)
            {
                let _ = event_proxy.send_event(DesktopUserEvent::DropPath(dir));
                return true;
            }
            false
        })
        .with_navigation_handler(move |uri: String| {
            if is_allowed_navigation_uri(&uri, &allowed_origin, &allowed_blob) {
                true
            } else {
                if uri.starts_with("https://") || uri.starts_with("http://") {
                    let _ = open_in_browser(&uri);
                }
                false
            }
        })
        .with_new_window_req_handler(move |uri: String, _| {
            if uri.starts_with("https://") || uri.starts_with("http://") {
                let _ = open_in_browser(&uri);
            }
            NewWindowResponse::Deny
        })
        .with_download_started_handler(move |_uri: String, dest: &mut PathBuf| {
            *dest = deduplicate_download_path(dest);
            if let Ok(mut guard) = dest_for_start.lock() {
                *guard = Some(dest.clone());
            }
            true
        })
        .with_download_completed_handler(
            move |_uri: String, saved_path: Option<PathBuf>, ok: bool| {
                if !ok {
                    return;
                }
                let path =
                    saved_path.or_else(|| dest_for_done.lock().ok().and_then(|mut g| g.take()));
                if let Some(path) = path
                    && path.exists()
                {
                    let ext = path
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase());
                    if ext.as_deref() == Some("html") {
                        let _ = open_in_browser(&path.to_string_lossy());
                    } else {
                        let _ = dirstat_scan::platform::reveal_in_file_manager(product, &path);
                    }
                }
            },
        );

    #[cfg(target_os = "windows")]
    let webview = match builder.build(&window) {
        Ok(wv) => wv,
        Err(err) => {
            eprintln!(
                "[{}] Native WebView2 unavailable ({err}); falling back to default browser...",
                profile.name
            );
            drop(window);
            drop(web_context);
            drop(event_loop);

            if let Err(open_err) = open_in_browser(&start_url) {
                eprintln!(
                    "[{}] Warning: could not open browser automatically: {open_err}",
                    profile.name
                );
                eprintln!("[{}] Open {start_url} in your browser.", profile.name);
            }
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(shutdown_signal());
            }
            let _ = shutdown_tx.send(());
            let _ = join_thread_with_timeout(server_thread, &done_rx, SHUTDOWN_JOIN_TIMEOUT);
            return Ok(());
        }
    };

    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
    let webview = builder
        .build(&window)
        .map_err(|e| format!("failed to build native webview: {e}"))?;

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or_else(|| "native GTK window missing default container".to_string())?;
        builder
            .build_gtk(vbox)
            .map_err(|e| format!("failed to build GTK webview: {e}"))?
    };

    let mut webview = Some(webview);
    let mut web_context = Some(web_context);
    let mut shutdown_tx = Some(shutdown_tx);
    let mut server_thread = Some(server_thread);
    let mut last_normal_geom = initial_geom;
    let mut geom_saved = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(DesktopUserEvent::DropPath(dir)) => {
                if let Some(ref wv) = webview {
                    let js = build_drop_path_script(&dir);
                    let _ = wv.evaluate_script(&js);
                }
            }
            Event::Reopen { .. } => {
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if !window.is_maximized() {
                    let scale = window.scale_factor().max(0.1);
                    let w = (f64::from(size.width) / scale).round() as u32;
                    let h = (f64::from(size.height) / scale).round() as u32;
                    if w >= MIN_WIN_WIDTH && h >= MIN_WIN_HEIGHT {
                        last_normal_geom.width = w;
                        last_normal_geom.height = h;
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Moved(pos),
                ..
            } => {
                if !window.is_maximized() {
                    let scale = window.scale_factor().max(0.1);
                    last_normal_geom.x = Some((f64::from(pos.x) / scale).round() as i32);
                    last_normal_geom.y = Some((f64::from(pos.y) / scale).round() as i32);
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if !geom_saved {
                    let mut final_geom = last_normal_geom.clone();
                    final_geom.maximized = window.is_maximized();
                    if !final_geom.maximized {
                        let scale = window.scale_factor().max(0.1);
                        let sz = window.inner_size();
                        let w = (f64::from(sz.width) / scale).round() as u32;
                        let h = (f64::from(sz.height) / scale).round() as u32;
                        if w >= MIN_WIN_WIDTH && h >= MIN_WIN_HEIGHT {
                            final_geom.width = w;
                            final_geom.height = h;
                        }
                        if let Ok(pos) = window.outer_position() {
                            final_geom.x = Some((f64::from(pos.x) / scale).round() as i32);
                            final_geom.y = Some((f64::from(pos.y) / scale).round() as i32);
                        }
                    }
                    save_window_geometry(&data_dir, &final_geom);
                    geom_saved = true;
                }
                // Drop WebView FIRST so open SSE EventSource connections close immediately.
                let _ = webview.take();
                let _ = web_context.take();
                if let Some(tx) = shutdown_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(handle) = server_thread.take() {
                    let _ = join_thread_with_timeout(handle, &done_rx, SHUTDOWN_JOIN_TIMEOUT);
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                let _ = webview.take();
                let _ = web_context.take();
                if let Some(tx) = shutdown_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(handle) = server_thread.take() {
                    let _ = join_thread_with_timeout(handle, &done_rx, SHUTDOWN_JOIN_TIMEOUT);
                }
            }
            _ => {}
        }
    });
}

#[cfg(all(feature = "desktop", target_os = "macos"))]
fn install_macos_menu_bar(app_name: &str) -> Option<muda::Menu> {
    use muda::{Menu, PredefinedMenuItem, Submenu};

    let menu = Menu::new();

    let app_menu = Submenu::new(app_name, true);
    let _ = app_menu.append_items(&[
        &PredefinedMenuItem::about(None, None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::services(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::hide(None),
        &PredefinedMenuItem::hide_others(None),
        &PredefinedMenuItem::show_all(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::quit(None),
    ]);

    let edit_menu = Submenu::new("Edit", true);
    let _ = edit_menu.append_items(&[
        &PredefinedMenuItem::undo(None),
        &PredefinedMenuItem::redo(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::cut(None),
        &PredefinedMenuItem::copy(None),
        &PredefinedMenuItem::paste(None),
        &PredefinedMenuItem::select_all(None),
    ]);

    let window_menu = Submenu::new("Window", true);
    let _ = window_menu.append_items(&[
        &PredefinedMenuItem::minimize(None),
        &PredefinedMenuItem::maximize(None),
        &PredefinedMenuItem::fullscreen(None),
        &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::close_window(None),
    ]);

    let _ = menu.append_items(&[&app_menu, &edit_menu, &window_menu]);
    menu.init_for_nsapp();
    Some(menu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_navigation_uri_rejects_prefix_spoofing() {
        let origin = "http://127.0.0.1:8742";
        let blob = "blob:http://127.0.0.1:8742/";

        assert!(is_allowed_navigation_uri("about:blank", origin, blob));
        assert!(is_allowed_navigation_uri(origin, origin, blob));
        assert!(is_allowed_navigation_uri(
            "http://127.0.0.1:8742/",
            origin,
            blob
        ));
        assert!(is_allowed_navigation_uri(
            "http://127.0.0.1:8742/duplicates?tab=1",
            origin,
            blob
        ));
        assert!(is_allowed_navigation_uri(
            "http://127.0.0.1:8742?launch_token=abc",
            origin,
            blob
        ));
        assert!(is_allowed_navigation_uri(
            "blob:http://127.0.0.1:8742/1234",
            origin,
            blob
        ));

        assert!(!is_allowed_navigation_uri(
            "http://127.0.0.1:8742.evil.com/",
            origin,
            blob
        ));
        assert!(!is_allowed_navigation_uri(
            "http://127.0.0.1:87420/",
            origin,
            blob
        ));
        assert!(!is_allowed_navigation_uri(
            "https://example.com/",
            origin,
            blob
        ));
    }

    #[test]
    fn deduplicate_download_path_increments_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("report.html");
        assert_eq!(deduplicate_download_path(&base), base);

        std::fs::write(&base, b"1").unwrap();
        let first_dup = dir.path().join("report (1).html");
        assert_eq!(deduplicate_download_path(&base), first_dup);

        std::fs::write(&first_dup, b"2").unwrap();
        let second_dup = dir.path().join("report (2).html");
        assert_eq!(deduplicate_download_path(&base), second_dup);

        let no_ext = dir.path().join("export");
        std::fs::write(&no_ext, b"x").unwrap();
        assert_eq!(
            deduplicate_download_path(&no_ext),
            dir.path().join("export (1)")
        );
    }

    #[test]
    fn resolve_dropped_directory_handles_dir_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("photos");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("img.png");
        std::fs::write(&file, b"png").unwrap();

        assert_eq!(
            resolve_dropped_directory(std::slice::from_ref(&sub)),
            Some(sub.clone())
        );
        assert_eq!(resolve_dropped_directory(&[file]), Some(sub));
        assert_eq!(
            resolve_dropped_directory(&[dir.path().join("missing")]),
            None
        );
    }

    #[test]
    fn build_drop_path_script_json_escapes_special_characters() {
        let js = build_drop_path_script(Path::new("/tmp/a'b\"c\\d\u{2028}e"));
        assert!(js.starts_with("window.dispatchEvent(new CustomEvent('dirstat:drop-path'"));
        assert!(!js.contains('\u{2028}'));
        assert!(js.contains("\\u2028"));
        assert!(js.contains("\\\""));
    }

    #[test]
    fn clamp_window_geometry_clamps_bounds_and_roundtrips_json() {
        let primary = MonitorRect {
            x: 0,
            y: 0,
            width: 1440,
            height: 900,
        };
        let too_small_offscreen = WindowGeometry {
            width: 200,
            height: 100,
            x: Some(-5000),
            y: Some(9999),
            maximized: false,
        };
        let clamped = clamp_window_geometry(&too_small_offscreen, &[primary], Some(primary));
        assert_eq!(clamped.width, MIN_WIN_WIDTH);
        assert_eq!(clamped.height, MIN_WIN_HEIGHT);
        assert_eq!(clamped.x, Some(0));
        assert_eq!(clamped.y, Some((900 - MIN_WIN_HEIGHT) as i32));

        let dir = tempfile::tempdir().unwrap();
        save_window_geometry(dir.path(), &clamped);
        assert_eq!(load_window_geometry(dir.path()), clamped);
    }

    #[test]
    fn linux_display_check_requires_display_or_wayland() {
        assert!(!has_linux_display(None, None));
        assert!(!has_linux_display(
            Some(OsStr::new("")),
            Some(OsStr::new(""))
        ));
        assert!(has_linux_display(Some(OsStr::new(":0")), None));
        assert!(has_linux_display(None, Some(OsStr::new("wayland-0"))));
    }

    #[test]
    fn join_thread_with_timeout_returns_fast_and_bounds_stalled_threads() {
        let (tx, rx) = mpsc::channel();
        let fast = std::thread::spawn(move || {
            let _sig = SignalOnDrop(tx);
        });
        assert!(join_thread_with_timeout(fast, &rx, Duration::from_secs(2)));

        let (tx_slow, rx_slow) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let slow = std::thread::spawn(move || {
            let _sig = SignalOnDrop(tx_slow);
            let _ = release_rx.recv();
        });
        let start = std::time::Instant::now();
        assert!(!join_thread_with_timeout(
            slow,
            &rx_slow,
            Duration::from_millis(40)
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
        let _ = release_tx.send(());
    }
}
