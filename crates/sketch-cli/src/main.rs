//! `sketchctl`: pure-Rust command-line interface and stdio MCP entrypoint for `sketch-control-panel`.

mod doctor;
mod render;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use crossterm::style::Color;
use sketch_core::{
    CapabilityPatch, DaemonSnapshot, IpcClient, IpcRequest, ResolveApprovalParams,
    SessionCapabilities, VoiceConfigPatch, VoiceStatus,
};
use sketch_daemon::{DaemonCore, bind_ipc_listener, cleanup_socket_file, serve_ipc_loop};
use sketch_mcp::{Clients, InstallOptions};
use tokio::process::Command as TokioCommand;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

use crate::render::{bool_badge, format_remaining, lease_badge, paint};

#[derive(Debug, Parser)]
#[command(
    name = "sketchctl",
    version,
    about = "Permission-gated Wayland computer use, AT-SPI inspection, virtual camera, and neural voice for niri",
    subcommand_required = true,
    arg_required_else_help = true
)]
struct Cli {
    /// Daemon Unix socket path.
    #[arg(long, global = true, env = "SKETCH_SOCKET", value_name = "PATH")]
    socket: Option<PathBuf>,

    /// When to color terminal output.
    #[arg(long, global = true, value_enum, default_value_t = ColorChoice::Auto)]
    color: ColorChoice,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ColorChoice {
    Auto,
    Always,
    Never,
}

impl ColorChoice {
    fn enabled(self) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Show session lease, capability switches, voice queue, and virtual camera status.
    Status {
        /// Print full daemon snapshot as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check Wayland, niri IPC, daemon socket, AT-SPI2 bus, v4l2loopback, and voice tools.
    Doctor {
        /// Print diagnostic report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Start an active computer-use session.
    Start {
        /// Lease duration in minutes (0 = unlimited).
        #[arg(long, default_value_t = 15)]
        minutes: u64,
        /// Disable screen capture (`capture_screen`).
        #[arg(long)]
        no_capture: bool,
        /// Disable AT-SPI accessibility (`atspi_tree`, `atspi_action`).
        #[arg(long)]
        no_atspi: bool,
        /// Disable pointer, keyboard, and window input synthesis.
        #[arg(long)]
        no_input: bool,
        /// Enable streaming to the `v4l2loopback` virtual camera.
        #[arg(long)]
        virtual_cam: bool,
        /// Pin session to a specific `niri` window ID.
        #[arg(long, conflicts_with = "pin_focused", value_name = "ID")]
        pin_window: Option<u64>,
        /// Pin session to the currently focused `niri` window.
        #[arg(long)]
        pin_focused: bool,
        /// Print updated daemon snapshot as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Pause the active session (freezes input/capture and displays the paused camera slate).
    Pause {
        #[arg(long)]
        json: bool,
    },
    /// Resume a paused session.
    Resume {
        #[arg(long)]
        json: bool,
    },
    /// Immediately stop the session and revoke permissions.
    Stop {
        #[arg(long)]
        json: bool,
    },
    /// Toggle an individual capability live (`capture`, `atspi`, `input`, `vcam`, or `voice`).
    Toggle {
        target: ToggleTarget,
        #[arg(default_value = "toggle")]
        state: SwitchMode,
        #[arg(long)]
        json: bool,
    },
    /// Pin or unpin the active session to a single `niri` window.
    Pin {
        /// Window ID from `sketchctl windows`.
        #[arg(conflicts_with_all = ["focused", "clear"])]
        window_id: Option<u64>,
        /// Pin to the currently focused `niri` window.
        #[arg(long, conflicts_with = "clear")]
        focused: bool,
        /// Clear window pinning and allow all non-protected windows.
        #[arg(long)]
        clear: bool,
        #[arg(long)]
        json: bool,
    },
    /// List open `niri` windows with their IDs and logical bounds.
    Windows {
        #[arg(long)]
        json: bool,
    },
    /// List Wayland outputs reported by `niri`.
    Outputs {
        #[arg(long)]
        json: bool,
    },
    /// Approve a pending `request_computer_use` prompt.
    Approve {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        minutes: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// Deny a pending `request_computer_use` prompt.
    Deny {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Speak text aloud via the tuned neural TTS queue.
    Speak {
        text: String,
        /// Interrupt current speech and clear queued utterances first.
        #[arg(long)]
        interrupt: bool,
    },
    /// Mute, unmute, or toggle neural voice playback.
    Mute {
        #[arg(default_value = "toggle")]
        mode: SwitchMode,
    },
    /// Launch or focus the control panel and its layer-shell agent pill.
    Gui {
        /// Keep the Control Center hidden in the tray until opened or requested.
        #[arg(long)]
        minimized: bool,
    },
    /// Run the IPC daemon in the foreground without GTK windows.
    Headless,
    /// Serve MCP over stdio or register `sketchctl mcp` with coding agents.
    Mcp {
        #[command(subcommand)]
        sub: Option<McpCommand>,
    },
    /// Print shell completion script for bash, fish, or zsh.
    Completions { shell: Shell },
}

#[derive(Debug, Subcommand)]
enum McpCommand {
    /// Serve MCP on standard input and output.
    Serve,
    /// Register `sketch-control-panel` with Claude Code, Codex, and Antigravity.
    Install {
        #[arg(long, value_enum, default_value_t = Clients::All)]
        client: Clients,
        /// Explicit executable path to record in agent configurations.
        #[arg(long, value_name = "PATH")]
        command: Option<PathBuf>,
        /// Check whether registrations are current and exit non-zero if changes are needed.
        #[arg(long, alias = "dry-run")]
        check: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ToggleTarget {
    Capture,
    Atspi,
    Input,
    Vcam,
    Voice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SwitchMode {
    On,
    Off,
    Toggle,
}

impl SwitchMode {
    fn resolve(self, current: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Toggle => !current,
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();

    let cli = Cli::parse();
    let color = cli.color.enabled();
    let socket_path = cli
        .socket
        .unwrap_or_else(sketch_core::env::default_socket_path);

    match cli.command {
        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            clap_complete::generate(shell, &mut cmd, "sketchctl", &mut std::io::stdout());
            Ok(())
        }
        Commands::Doctor { json } => {
            let report = doctor::run_doctor(&socket_path).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", doctor::render_doctor(&report, color));
            }
            if !report.healthy {
                std::process::exit(1);
            }
            Ok(())
        }
        Commands::Windows { json } => {
            let snap = sketch_wayland::niri::query_state(std::process::id() as i32).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap.windows)?);
            } else {
                print!("{}", render::windows_table(&snap.windows, color));
            }
            Ok(())
        }
        Commands::Outputs { json } => {
            let snap = sketch_wayland::niri::query_state(std::process::id() as i32).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap.outputs)?);
            } else {
                print!("{}", render::outputs_table(&snap.outputs, color));
            }
            Ok(())
        }
        Commands::Gui { minimized } => launch_or_focus_gui(&socket_path, minimized, color).await,
        Commands::Headless => {
            let listener = bind_ipc_listener(&socket_path).await?;
            let core = DaemonCore::new(None);
            eprintln!(
                "sketchctl headless daemon listening on {}",
                socket_path.display()
            );
            tokio::select! {
                () = serve_ipc_loop(listener, Arc::clone(&core)) => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            core.shutdown().await;
            cleanup_socket_file(&socket_path);
            Ok(())
        }
        Commands::Mcp { sub } => match sub.unwrap_or(McpCommand::Serve) {
            McpCommand::Serve => sketch_mcp::serve_stdio(Some(&socket_path)).await,
            McpCommand::Install {
                client,
                command,
                check,
            } => {
                let cmd_path = match command {
                    Some(p) => p,
                    None => sketch_mcp::default_command()?,
                };
                let report = sketch_mcp::install(&InstallOptions {
                    command: cmd_path,
                    clients: client,
                    dry_run: check,
                })
                .await?;
                for c in &report.changes {
                    println!("{c}");
                }
                for n in &report.notes {
                    println!("{n}");
                }
                if check && !report.changes.is_empty() {
                    std::process::exit(1);
                }
                Ok(())
            }
        },
        rpc_cmd => {
            let client = ensure_client(&socket_path).await?;
            run_daemon_command(&client, rpc_cmd, color).await
        }
    }
}

async fn launch_or_focus_gui(
    socket_path: &Path,
    minimized: bool,
    color: bool,
) -> anyhow::Result<()> {
    let client = IpcClient::new(socket_path.to_owned());
    if client.is_alive().await {
        if !minimized {
            let _ = client.send(&IpcRequest::OpenDashboard).await;
            println!(
                "{} focused Control Center ({})",
                paint("ok:", Color::Green, color),
                socket_path.display()
            );
        } else {
            println!(
                "{} daemon already running ({})",
                paint("ok:", Color::Green, color),
                socket_path.display()
            );
        }
        return Ok(());
    }

    let gui_bin = sketch_core::env::find_gui_binary()
        .context("cannot locate `sketch-control-panel` next to `sketchctl` or on PATH")?;
    spawn_gui_detached(&gui_bin, socket_path, minimized)?;

    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if client.is_alive().await {
            println!(
                "{} started {} ({})",
                paint("ok:", Color::Green, color),
                gui_bin
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("sketch-control-panel"),
                socket_path.display()
            );
            return Ok(());
        }
    }
    bail!(
        "spawned {}, but {} did not become ready within 4s",
        gui_bin.display(),
        socket_path.display()
    )
}

fn spawn_gui_detached(gui_bin: &Path, socket_path: &Path, minimized: bool) -> anyhow::Result<()> {
    let env = sketch_core::env::discover_desktop_env();
    let mut cmd = TokioCommand::new(gui_bin);
    cmd.arg("--socket")
        .arg(socket_path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if minimized {
        cmd.arg("--minimized");
    }
    if let Some(wl) = env.wayland_display {
        cmd.env("WAYLAND_DISPLAY", wl);
    }
    if let Some(niri) = env.niri_socket {
        cmd.env("NIRI_SOCKET", niri);
    }
    let _child = cmd
        .spawn()
        .with_context(|| format!("cannot spawn {}", gui_bin.display()))?;
    Ok(())
}

async fn ensure_client(socket_path: &Path) -> anyhow::Result<IpcClient> {
    let client = IpcClient::new(socket_path.to_owned());
    if client.is_alive().await {
        return Ok(client);
    }
    if let Some(gui_bin) = sketch_core::env::find_gui_binary()
        && sketch_core::env::discover_desktop_env()
            .wayland_display
            .is_some()
        && spawn_gui_detached(&gui_bin, socket_path, true).is_ok()
    {
        for _ in 0..35 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if client.is_alive().await {
                return Ok(client);
            }
        }
    }
    bail!(
        "daemon is not running at {}; start it with `sketchctl gui --minimized`",
        socket_path.display()
    )
}

async fn focused_window_id() -> anyhow::Result<u64> {
    let state = sketch_wayland::niri::query_state(std::process::id() as i32).await?;
    let win = state
        .focused_window
        .filter(|w| !w.is_protected_window)
        .context("no eligible focused window in niri")?;
    Ok(win.id)
}

fn print_snap_or_line(snap: &DaemonSnapshot, json: bool, line: String) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(snap)?);
    } else {
        println!("{line}");
    }
    Ok(())
}

async fn run_daemon_command(client: &IpcClient, cmd: Commands, color: bool) -> anyhow::Result<()> {
    let call_snap = |req: IpcRequest| async move {
        client
            .call::<DaemonSnapshot>(&req)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))
    };

    match cmd {
        Commands::Status { json } => {
            let snap = call_snap(IpcRequest::GetSnapshot).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                print!("{}", render::status_report(&snap, color));
            }
        }
        Commands::Start {
            minutes,
            no_capture,
            no_atspi,
            no_input,
            virtual_cam,
            pin_window,
            pin_focused,
            json,
        } => {
            let pinned_window_id = if pin_focused {
                Some(focused_window_id().await?)
            } else {
                pin_window
            };
            let dur = (minutes > 0).then_some(minutes * 60);
            let snap = call_snap(IpcRequest::StartSession {
                duration_secs: dur,
                capabilities: SessionCapabilities {
                    allow_capture: !no_capture,
                    allow_atspi: !no_atspi,
                    allow_input: !no_input,
                    allow_virtual_camera: virtual_cam,
                    pinned_window_id,
                },
                reason: Some("sketchctl start".into()),
            })
            .await?;
            let rem = format_remaining(&snap.lease, snap.remaining_seconds);
            let pin_note = match pinned_window_id {
                Some(id) => format!(", pinned to window #{id}"),
                None => String::new(),
            };
            print_snap_or_line(
                &snap,
                json,
                format!(
                    "Session {} ({rem}{pin_note})",
                    lease_badge(&snap.lease, color)
                ),
            )?;
        }
        Commands::Pause { json } => {
            let snap = call_snap(IpcRequest::PauseSession).await?;
            let rem = format_remaining(&snap.lease, snap.remaining_seconds);
            print_snap_or_line(
                &snap,
                json,
                format!("Session {} ({rem})", lease_badge(&snap.lease, color)),
            )?;
        }
        Commands::Resume { json } => {
            let snap = call_snap(IpcRequest::ResumeSession).await?;
            let rem = format_remaining(&snap.lease, snap.remaining_seconds);
            print_snap_or_line(
                &snap,
                json,
                format!("Session {} ({rem})", lease_badge(&snap.lease, color)),
            )?;
        }
        Commands::Stop { json } => {
            let snap = call_snap(IpcRequest::StopSession).await?;
            print_snap_or_line(
                &snap,
                json,
                format!("Session {}", lease_badge(&snap.lease, color)),
            )?;
        }
        Commands::Toggle {
            target,
            state,
            json,
        } => {
            let cur = call_snap(IpcRequest::GetSnapshot).await?;
            if target == ToggleTarget::Voice {
                let voice_enabled = state.resolve(!cur.voice.muted);
                let _: VoiceStatus = client
                    .call(&IpcRequest::UpdateVoiceConfig {
                        patch: VoiceConfigPatch {
                            muted: Some(!voice_enabled),
                            ..Default::default()
                        },
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?;
                let snap = call_snap(IpcRequest::GetSnapshot).await?;
                return print_snap_or_line(
                    &snap,
                    json,
                    format!("voice: {}", bool_badge(!snap.voice.muted, color)),
                );
            }

            let Some(caps) = cur.lease.capabilities() else {
                bail!("no active or paused session; start one first with `sketchctl start`");
            };
            let (label, patch, next_val) = match target {
                ToggleTarget::Capture => {
                    let next = state.resolve(caps.allow_capture);
                    (
                        "screen capture",
                        CapabilityPatch {
                            allow_capture: Some(next),
                            ..Default::default()
                        },
                        next,
                    )
                }
                ToggleTarget::Atspi => {
                    let next = state.resolve(caps.allow_atspi);
                    (
                        "at-spi tree",
                        CapabilityPatch {
                            allow_atspi: Some(next),
                            ..Default::default()
                        },
                        next,
                    )
                }
                ToggleTarget::Input => {
                    let next = state.resolve(caps.allow_input);
                    (
                        "input synthesis",
                        CapabilityPatch {
                            allow_input: Some(next),
                            ..Default::default()
                        },
                        next,
                    )
                }
                ToggleTarget::Vcam => {
                    let next = state.resolve(caps.allow_virtual_camera);
                    (
                        "virtual camera",
                        CapabilityPatch {
                            allow_virtual_camera: Some(next),
                            ..Default::default()
                        },
                        next,
                    )
                }
                ToggleTarget::Voice => bail!("handled above"),
            };
            let snap = call_snap(IpcRequest::UpdateCapabilities { patch }).await?;
            print_snap_or_line(
                &snap,
                json,
                format!("{label}: {}", bool_badge(next_val, color)),
            )?;
        }
        Commands::Pin {
            window_id,
            focused,
            clear,
            json,
        } => {
            let target = if clear {
                None
            } else if focused {
                Some(focused_window_id().await?)
            } else if let Some(id) = window_id {
                Some(id)
            } else {
                bail!("specify `<WINDOW_ID>`, `--focused`, or `--clear`");
            };
            let snap = call_snap(IpcRequest::UpdateCapabilities {
                patch: CapabilityPatch {
                    update_pinned_window: true,
                    pinned_window_id: target,
                    ..Default::default()
                },
            })
            .await?;
            let desc = match target {
                Some(id) => format!("Pinned session to window #{id}"),
                None => "Cleared window pin (all non-protected windows allowed)".into(),
            };
            print_snap_or_line(&snap, json, desc)?;
        }
        Commands::Approve { id, minutes, json } => {
            let snap = call_snap(IpcRequest::ResolveApproval(ResolveApprovalParams {
                id,
                approved: true,
                duration_secs: minutes.map(|m| m * 60),
                capabilities: None,
                note: None,
            }))
            .await?;
            let rem = format_remaining(&snap.lease, snap.remaining_seconds);
            print_snap_or_line(
                &snap,
                json,
                format!(
                    "Approved request: session {} ({rem})",
                    lease_badge(&snap.lease, color)
                ),
            )?;
        }
        Commands::Deny { id, note, json } => {
            let snap = call_snap(IpcRequest::ResolveApproval(ResolveApprovalParams {
                id,
                approved: false,
                duration_secs: None,
                capabilities: None,
                note,
            }))
            .await?;
            print_snap_or_line(&snap, json, "Denied pending approval request.".into())?;
        }
        Commands::Speak { text, interrupt } => {
            let st: VoiceStatus = client
                .call(&IpcRequest::Speak { text, interrupt })
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            if st.muted {
                println!(
                    "{} utterance recorded while muted",
                    paint("muted:", Color::Yellow, color)
                );
            } else {
                println!(
                    "{} queued speech ({}, queue depth {})",
                    paint("ok:", Color::Green, color),
                    st.config.voice,
                    st.queue_depth
                );
            }
        }
        Commands::Mute { mode } => {
            let cur: VoiceStatus = client
                .call(&IpcRequest::VoiceStatus)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            let next_muted = mode.resolve(cur.muted);
            let st: VoiceStatus = client
                .call(&IpcRequest::UpdateVoiceConfig {
                    patch: VoiceConfigPatch {
                        muted: Some(next_muted),
                        ..Default::default()
                    },
                })
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            let label = if st.muted {
                paint("muted", Color::Yellow, color)
            } else {
                paint("unmuted", Color::Green, color)
            };
            println!("Voice {label}");
        }
        Commands::Doctor { .. }
        | Commands::Windows { .. }
        | Commands::Outputs { .. }
        | Commands::Gui { .. }
        | Commands::Headless
        | Commands::Mcp { .. }
        | Commands::Completions { .. } => bail!("unexpected command in daemon RPC handler"),
    }
    Ok(())
}
