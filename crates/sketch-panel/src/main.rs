//! `sketch-control-panel`: the iced control panel (hosting the daemon core and
//! tray) and, with `--pill`, the layer-shell agent pill it spawns.

mod app;
mod appearance;
mod metrics;
mod pen;
mod pill;
mod sheets;
mod sources;
mod tray;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::Parser;
use sketch_core::{IpcClient, IpcRequest};
use sketch_daemon::{DaemonCore, bind_ipc_listener, cleanup_socket_file, serve_ipc_loop};
use tokio::sync::mpsc;

#[derive(Debug, Parser)]
#[command(
    name = "sketch-control-panel",
    version,
    about = "Control panel and layer-shell agent pill for sketch-control-panel"
)]
struct GuiArgs {
    /// Override the daemon Unix socket path.
    #[arg(long, env = "SKETCH_SOCKET")]
    socket: Option<PathBuf>,

    /// Start in the tray without opening the panel window.
    #[arg(long)]
    minimized: bool,

    /// Run only the agent pill (spawned by the panel).
    #[arg(long, hide = true)]
    pill: bool,

    /// Run inside a nested `niri` workspace with the given session identifier.
    #[arg(long, env = "SKETCH_NESTED_WORKSPACE_ID", hide = true)]
    nested_workspace: Option<String>,
}

fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let args = GuiArgs::parse();
    let socket_path = args
        .socket
        .unwrap_or_else(sketch_core::env::default_socket_path);

    let desktop_env = sketch_core::env::discover_desktop_env();
    if std::env::var_os("WAYLAND_DISPLAY").is_none()
        && let Some(ref wl) = desktop_env.wayland_display
    {
        // SAFETY: still single-threaded here; nothing else reads the environment yet.
        unsafe {
            std::env::set_var("WAYLAND_DISPLAY", wl);
        }
    }

    if args.pill {
        return pill::run(socket_path);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("sketch-daemon")
        .build()?;

    let already_running = rt.block_on(async {
        let client = IpcClient::new(socket_path.clone());
        if client.is_alive().await {
            if !args.minimized {
                let _ = client.send(&IpcRequest::OpenDashboard).await;
            }
            true
        } else {
            false
        }
    });
    if already_running {
        return Ok(());
    }

    let (ui_tx, ui_rx) = mpsc::unbounded_channel();
    let nested_ws = args
        .nested_workspace
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let nested_ws_for_core = nested_ws.clone();
    let core = rt.block_on(async {
        let listener = bind_ipc_listener(&socket_path).await?;
        let core = DaemonCore::new_for_workspace(Some(ui_tx), nested_ws_for_core);
        core.close_orphaned_workspaces().await;
        let ipc_core = Arc::clone(&core);
        tokio::spawn(async move { serve_ipc_loop(listener, ipc_core).await });
        let sig_core = Arc::clone(&core);
        let sig_sock = socket_path.clone();
        tokio::spawn(async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let sigterm_fut = async {
                match sigterm.as_mut() {
                    Some(s) => {
                        let _ = s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                () = sigterm_fut => {}
            }
            sig_core.shutdown().await;
            cleanup_socket_file(&sig_sock);
            std::process::exit(0);
        });
        Ok::<_, anyhow::Error>(core)
    })?;
    let shutdown_core = Arc::clone(&core);
    let shutdown_sock = socket_path.clone();
    let guard = rt.enter();

    let boot = Mutex::new(Some(app::Boot {
        core,
        ui_rx,
        socket_path,
        minimized: args.minimized,
        nested_workspace: nested_ws,
    }));

    let mut daemon = iced::daemon(
        move || match boot.lock().ok().and_then(|mut g| g.take()) {
            Some(b) => app::Panel::boot(b),
            None => {
                tracing::error!("panel booted twice");
                std::process::exit(1)
            }
        },
        app::Panel::update,
        app::Panel::view,
    )
    .title(app::Panel::title)
    .subscription(app::Panel::subscription)
    .theme(app::Panel::theme)
    .antialiasing(true)
    .default_font(pen::LETTER);
    for f in pen::FONT_BYTES {
        daemon = daemon.font(f);
    }
    let result = daemon.run();
    drop(guard);
    rt.block_on(shutdown_core.shutdown());
    cleanup_socket_file(&shutdown_sock);
    drop(rt);
    result.map_err(|e| anyhow::anyhow!("panel: {e}"))
}
