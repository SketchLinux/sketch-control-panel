//! `sketch-control-panel`: the iced control panel (hosting the daemon core and
//! tray) and, with `--pill`, the layer-shell agent pill it spawns.

mod app;
mod appearance;
mod metrics;
mod nixedit;
mod pen;
mod pill;
mod sheets;
mod sources;
mod tray;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::Parser;
use sketch_core::{IpcClient, IpcRequest};
use sketch_daemon::{DaemonCore, bind_ipc_listener, serve_ipc_loop};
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
    let core = rt.block_on(async {
        let listener = bind_ipc_listener(&socket_path).await?;
        let core = DaemonCore::new(Some(ui_tx));
        let ipc_core = Arc::clone(&core);
        tokio::spawn(async move { serve_ipc_loop(listener, ipc_core).await });
        Ok::<_, anyhow::Error>(core)
    })?;
    let guard = rt.enter();

    let boot = Mutex::new(Some(app::Boot {
        core,
        ui_rx,
        socket_path,
        minimized: args.minimized,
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
    drop(rt);
    result.map_err(|e| anyhow::anyhow!("panel: {e}"))
}
