use std::path::PathBuf;
use std::process::Command;

use dirstat_core::product::ProductKind;
use dirstat_server::{ServerConfig, reset_password, shutdown_signal, start_server};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopCli {
    pub serve: bool,
    pub browser: bool,
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub reset_password: bool,
}

/// Opens a URL in the OS default web browser (best-effort).
pub fn open_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("failed to launch browser via open: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("failed to launch browser via xdg-open: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map_err(|e| format!("failed to launch browser via start: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = url;
        Err("opening browser is not supported on this platform".to_string())
    }
}

/// Runs a desktop-capable dirstat app (`FinderStat` or `LinDirStat`) in either:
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

        let bound = start_server(ServerConfig {
            product,
            host: cli.host.clone(),
            port: cli.port,
            data_dir: cli.data_dir,
            web_dir: cli.web_dir,
            launch_token: None,
            allow_unauth_localhost: true,
        })
        .await?;

        let display_host = if cli.host == "0.0.0.0" {
            "127.0.0.1"
        } else {
            cli.host.as_str()
        };
        let url = format!("http://{display_host}:{}/", bound.addr.port());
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
fn run_desktop_window(product: ProductKind, cli: DesktopCli) -> Result<(), String> {
    use std::sync::mpsc;

    use dirstat_server::generate_launch_token;

    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoop};
    use tao::window::WindowBuilder;
    use wry::WebViewBuilder;

    let profile = product.profile();
    let launch_token = generate_launch_token()?;

    let (ready_tx, ready_rx) =
        mpsc::channel::<Result<(u16, tokio::sync::oneshot::Sender<()>), String>>();
    let server_cfg = ServerConfig {
        product,
        host: "127.0.0.1".to_string(),
        port: 0,
        data_dir: cli.data_dir,
        web_dir: cli.web_dir,
        launch_token: Some(launch_token.clone()),
        allow_unauth_localhost: false,
    };

    let server_thread = std::thread::Builder::new()
        .name("dirstat-server".to_string())
        .spawn(move || {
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
    let start_url = format!("{origin_prefix}/?launch_token={launch_token}");

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title(&profile.name)
        .with_inner_size(LogicalSize::new(1280.0, 840.0))
        .with_min_inner_size(LogicalSize::new(960.0, 640.0))
        .build(&event_loop)
        .map_err(|e| format!("failed to create native window: {e}"))?;

    let allowed_origin = origin_prefix.clone();
    let builder = WebViewBuilder::new()
        .with_url(&start_url)
        .with_navigation_handler(move |uri: String| {
            if uri == "about:blank" || uri.starts_with(&allowed_origin) {
                true
            } else {
                if uri.starts_with("https://") || uri.starts_with("http://") {
                    let _ = open_in_browser(&uri);
                }
                false
            }
        });

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    ))]
    let _webview = builder
        .build(&window)
        .map_err(|e| format!("failed to build native webview: {e}"))?;

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    let _webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or_else(|| "native GTK window missing default container".to_string())?;
        builder
            .build_gtk(vbox)
            .map_err(|e| format!("failed to build GTK webview: {e}"))?
    };

    let mut shutdown_tx = Some(shutdown_tx);
    let mut server_thread = Some(server_thread);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if let Some(tx) = shutdown_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(handle) = server_thread.take() {
                    let _ = handle.join();
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                if let Some(tx) = shutdown_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(handle) = server_thread.take() {
                    let _ = handle.join();
                }
            }
            _ => {}
        }
    });
}
