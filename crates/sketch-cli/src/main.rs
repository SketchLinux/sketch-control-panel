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
    BrowserProfileMode, CapabilityPatch, ClientHarness, ConverseRequest, DaemonSnapshot, IpcClient,
    IpcRequest, ListenRequest, ListenResponse, NestedWorkspaceInfo, NestedWorkspaceSpec,
    ResolveApprovalParams, SessionCapabilities, SessionTargetMode, VoiceConfigPatch, VoiceStatus,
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
    /// Start an active computer-use session on the host desktop or in a new nested `niri` workspace.
    Start {
        /// Lease duration in minutes (0 = unlimited).
        #[arg(long, default_value_t = 15)]
        minutes: u64,
        /// Launch an nested `niri` workspace instead of granting host desktop control.
        #[arg(long, conflicts_with_all = ["pin_window", "pin_focused"])]
        nested: bool,
        /// Optional human-readable label for `--nested` (for example `agent-1` or `browser-check`).
        #[arg(long, value_name = "LABEL")]
        label: Option<String>,
        /// Initial logical window size `WxH` for `--nested` (defaults to `1280x800`).
        #[arg(long, value_name = "WxH", value_parser = parse_dimensions)]
        size: Option<[u32; 2]>,
        /// Named persistent browser profile for `--nested` (defaults to ephemeral per-workspace profile).
        #[arg(long, value_name = "NAME")]
        profile: Option<String>,
        /// Disable PipeWire / PulseAudio socket passthrough inside `--nested`.
        #[arg(long)]
        no_audio: bool,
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
        /// Enable PipeWire microphone listening (`listen` / `converse` with speech recognition).
        #[arg(long)]
        mic: bool,
        /// Mark session as running inside a harness native Live Voice call (suppresses duplicate local TTS).
        #[arg(long)]
        live_mode: bool,
        /// Pin session to a specific `niri` window ID.
        #[arg(long, conflicts_with = "pin_focused", value_name = "ID")]
        pin_window: Option<u64>,
        /// Pin session to the currently focused `niri` window.
        #[arg(long)]
        pin_focused: bool,
        /// Print updated daemon snapshot (or nested workspace metadata) as JSON.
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
    /// Toggle an individual capability live (`capture`, `atspi`, `input`, `vcam`, `mic`, `voice`, or `live`).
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
    /// Manage concurrent nested `niri` workspaces (`list`, `env`, `exec`, `pause`, `resume`, `stop`).
    Nested {
        #[command(subcommand)]
        sub: NestedCommand,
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
    /// Approve a pending `request_computer_use` prompt (optionally overriding target to `--nested` or `--host`).
    Approve {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        minutes: Option<u64>,
        /// Approve inside a newly spawned nested `niri` workspace.
        #[arg(long, conflicts_with = "host")]
        nested: bool,
        /// Approve on the live host Wayland desktop.
        #[arg(long, conflicts_with = "nested")]
        host: bool,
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
    /// Record one spoken utterance via PipeWire + VAD and transcribe it (locally by default).
    Listen {
        /// Maximum seconds to wait for speech onset (2..=60).
        #[arg(long)]
        timeout_secs: Option<u32>,
        /// Maximum utterance duration in seconds (5..=180).
        #[arg(long)]
        max_duration_secs: Option<u32>,
        /// Trailing silence duration in milliseconds that ends capture (300..=4000).
        #[arg(long)]
        silence_ms: Option<u32>,
        /// Optional language hint (such as `en`).
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Speak a prompt aloud (waiting for playback) and immediately listen for the operator's spoken reply.
    Converse {
        /// Prompt spoken before opening the microphone.
        prompt: String,
        /// Interrupt queued speech before speaking `prompt`.
        #[arg(long)]
        interrupt: bool,
        /// Maximum seconds to wait for speech onset (2..=60).
        #[arg(long)]
        timeout_secs: Option<u32>,
        /// Maximum utterance duration in seconds (5..=180).
        #[arg(long)]
        max_duration_secs: Option<u32>,
        /// Trailing silence duration in milliseconds that ends capture (300..=4000).
        #[arg(long)]
        silence_ms: Option<u32>,
        /// Optional language hint (such as `en`).
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        json: bool,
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
        /// Coding harness specialization when serving MCP over stdio.
        #[arg(long, value_enum, default_value_t = HarnessChoice::Generic)]
        client: HarnessChoice,
        #[command(subcommand)]
        sub: Option<McpCommand>,
    },
    /// Print shell completion script for bash, fish, or zsh.
    Completions { shell: Shell },
}

#[derive(Debug, Subcommand)]
enum McpCommand {
    /// Serve MCP on standard input and output.
    Serve {
        /// Coding harness specialization (`generic`, `claude`, `codex`, `pi`, `antigravity`).
        #[arg(long, value_enum)]
        client: Option<HarnessChoice>,
    },
    /// Register `sketch-control-panel` with Claude Code, Codex, Pi, and Antigravity.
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

#[derive(Debug, Subcommand)]
enum NestedCommand {
    /// List running nested `niri` workspaces.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Print `export KEY=VALUE` shell lines for a nested workspace (`eval "$(sketchctl nested env)"`).
    Env {
        /// Nested workspace ID (defaults to the sole running nested workspace).
        #[arg(long)]
        id: Option<String>,
    },
    /// Execute a command with the Wayland, D-Bus and browser-profile environment of a nested workspace.
    Exec {
        /// Nested workspace ID (defaults to the sole running nested workspace).
        #[arg(long)]
        id: Option<String>,
        /// Command and arguments to execute inside the nested workspace.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Pause a running nested workspace's lease.
    Pause {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Resume a paused nested workspace's lease.
    Resume {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Stop and tear down one nested workspace (or `--all`).
    Stop {
        #[arg(conflicts_with = "all")]
        id: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum HarnessChoice {
    Generic,
    Claude,
    Codex,
    Pi,
    Antigravity,
}

impl HarnessChoice {
    fn into_core(self) -> ClientHarness {
        match self {
            Self::Generic => ClientHarness::Generic,
            Self::Claude => ClientHarness::Claude,
            Self::Codex => ClientHarness::Codex,
            Self::Pi => ClientHarness::Pi,
            Self::Antigravity => ClientHarness::Antigravity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ToggleTarget {
    Capture,
    Atspi,
    Input,
    Vcam,
    Mic,
    Voice,
    Live,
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
            core.close_orphaned_workspaces().await;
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
        Commands::Mcp { client, sub } => match sub {
            None => {
                sketch_mcp::serve_stdio_for_harness(Some(&socket_path), client.into_core()).await
            }
            Some(McpCommand::Serve { client: sub_client }) => {
                let harness = sub_client.unwrap_or(client).into_core();
                sketch_mcp::serve_stdio_for_harness(Some(&socket_path), harness).await
            }
            Some(McpCommand::Install {
                client,
                command,
                check,
            }) => {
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
            nested,
            label,
            size,
            profile,
            no_audio,
            no_capture,
            no_atspi,
            no_input,
            virtual_cam,
            mic,
            live_mode,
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
            let capabilities = SessionCapabilities {
                allow_capture: !no_capture,
                allow_atspi: !no_atspi,
                allow_input: !no_input,
                allow_virtual_camera: virtual_cam,
                allow_microphone: mic,
                live_mode,
                pinned_window_id,
            };
            if nested {
                let browser_profile = match profile {
                    Some(name) if !name.trim().is_empty() => BrowserProfileMode::Named {
                        name: name.trim().to_owned(),
                    },
                    _ => BrowserProfileMode::Ephemeral,
                };
                let ws: NestedWorkspaceInfo = client
                    .call(&IpcRequest::StartNestedWorkspace {
                        duration_secs: dur,
                        capabilities,
                        reason: Some("sketchctl start --nested".into()),
                        spec: NestedWorkspaceSpec {
                            label,
                            size,
                            enable_audio: Some(!no_audio),
                            browser_profile,
                        },
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&ws)?);
                } else {
                    println!(
                        "{} started nested workspace {} (pid {}, WAYLAND_DISPLAY={}, run apps with `sketchctl nested exec --id {} -- <cmd>`)",
                        paint("ok:", Color::Green, color),
                        paint(&ws.session_id, Color::Cyan, color),
                        ws.compositor_pid,
                        ws.wayland_display,
                        ws.session_id
                    );
                }
                return Ok(());
            }

            let snap = call_snap(IpcRequest::StartSession {
                duration_secs: dur,
                capabilities,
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
            if target == ToggleTarget::Live {
                let next = state.resolve(cur.voice.live_mode);
                let _: VoiceStatus = client
                    .call(&IpcRequest::SetLiveMode { enabled: next })
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?;
                if cur.lease.capabilities().is_some() {
                    let _ = call_snap(IpcRequest::UpdateCapabilities {
                        patch: CapabilityPatch {
                            live_mode: Some(next),
                            ..Default::default()
                        },
                    })
                    .await;
                }
                let snap = call_snap(IpcRequest::GetSnapshot).await?;
                return print_snap_or_line(
                    &snap,
                    json,
                    format!(
                        "harness live mode: {}",
                        bool_badge(snap.voice.live_mode, color)
                    ),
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
                ToggleTarget::Mic => {
                    let next = state.resolve(caps.allow_microphone);
                    (
                        "microphone stt",
                        CapabilityPatch {
                            allow_microphone: Some(next),
                            ..Default::default()
                        },
                        next,
                    )
                }
                ToggleTarget::Voice | ToggleTarget::Live => bail!("handled above"),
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
        Commands::Nested { sub } => run_nested_command(client, sub, color).await?,
        Commands::Approve {
            id,
            minutes,
            nested,
            host,
            json,
        } => {
            let target = if nested {
                Some(SessionTargetMode::Nested)
            } else if host {
                Some(SessionTargetMode::Host)
            } else {
                None
            };
            let snap = call_snap(IpcRequest::ResolveApproval(ResolveApprovalParams {
                id,
                approved: true,
                target,
                duration_secs: minutes.map(|m| m * 60),
                capabilities: None,
                note: None,
            }))
            .await?;
            let msg = if nested && let Some(ws) = snap.nested_workspaces.last() {
                format!(
                    "Approved in nested workspace {} (pid {})",
                    paint(&ws.session_id, Color::Cyan, color),
                    ws.compositor_pid
                )
            } else {
                let rem = format_remaining(&snap.lease, snap.remaining_seconds);
                format!(
                    "Approved request: session {} ({rem})",
                    lease_badge(&snap.lease, color)
                )
            };
            print_snap_or_line(&snap, json, msg)?;
        }
        Commands::Deny { id, note, json } => {
            let snap = call_snap(IpcRequest::ResolveApproval(ResolveApprovalParams {
                id,
                approved: false,
                target: None,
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
            if st.live_mode {
                println!(
                    "{} session is in harness Live Voice mode; local TTS suppressed",
                    paint("live:", Color::Cyan, color)
                );
            } else if st.muted {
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
        Commands::Listen {
            timeout_secs,
            max_duration_secs,
            silence_ms,
            language,
            json,
        } => {
            let out: ListenResponse = client
                .call(&IpcRequest::Listen(ListenRequest {
                    timeout_secs,
                    max_duration_secs,
                    silence_ms,
                    language,
                }))
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            print_listen_response(&out, json, color)?;
        }
        Commands::Converse {
            prompt,
            interrupt,
            timeout_secs,
            max_duration_secs,
            silence_ms,
            language,
            json,
        } => {
            let out: ListenResponse = client
                .call(&IpcRequest::Converse(ConverseRequest {
                    speak: Some(prompt),
                    interrupt,
                    listen: ListenRequest {
                        timeout_secs,
                        max_duration_secs,
                        silence_ms,
                        language,
                    },
                }))
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            print_listen_response(&out, json, color)?;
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

fn parse_dimensions(raw: &str) -> Result<[u32; 2], String> {
    let (w_str, h_str) = raw
        .split_once('x')
        .or_else(|| raw.split_once('X'))
        .ok_or_else(|| format!("expected `WxH` dimensions (such as `1280x800`), got `{raw}`"))?;
    let w: u32 = w_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid width `{w_str}`"))?;
    let h: u32 = h_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid height `{h_str}`"))?;
    if !(320..=7680).contains(&w) || !(240..=4320).contains(&h) {
        return Err(format!(
            "dimensions {w}x{h} out of range (320x240..=7680x4320)"
        ));
    }
    Ok([w, h])
}

fn print_listen_response(out: &ListenResponse, json: bool, color: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(out)?);
    } else if out.timed_out {
        println!(
            "{} no speech detected before timeout",
            paint("timeout:", Color::Yellow, color)
        );
    } else {
        println!(
            "{} {} ({} ms, {})",
            paint("transcript:", Color::Green, color),
            out.transcript,
            out.audio_ms,
            out.backend
        );
    }
    Ok(())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

async fn resolve_nested_workspace(
    client: &IpcClient,
    id: Option<&str>,
) -> anyhow::Result<NestedWorkspaceInfo> {
    let list: Vec<NestedWorkspaceInfo> = client
        .call(&IpcRequest::ListNestedWorkspaces)
        .await
        .map_err(|e| anyhow::anyhow!(e.message))?;
    if list.is_empty() {
        bail!("no nested `niri` workspaces are running; start one with `sketchctl start --nested`");
    }
    if let Some(target) = id {
        return list
            .into_iter()
            .find(|w| w.session_id == target || w.label.as_deref() == Some(target))
            .with_context(|| format!("nested workspace `{target}` is not running"));
    }
    if list.len() == 1
        && let Some(sole) = list.first().cloned()
    {
        return Ok(sole);
    }
    let ids: Vec<String> = list.into_iter().map(|w| w.session_id).collect();
    bail!(
        "multiple nested workspaces running ({}); specify `--id <ID>`",
        ids.join(", ")
    )
}

async fn run_nested_command(
    client: &IpcClient,
    sub: NestedCommand,
    color: bool,
) -> anyhow::Result<()> {
    match sub {
        NestedCommand::List { json } => {
            let list: Vec<NestedWorkspaceInfo> = client
                .call(&IpcRequest::ListNestedWorkspaces)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else if list.is_empty() {
                println!("No nested `niri` workspaces running.");
            } else {
                print!("{}", render::nested_workspaces_table(&list, color));
            }
        }
        NestedCommand::Env { id } => {
            let ws = resolve_nested_workspace(client, id.as_deref()).await?;
            let shim_bin = Path::new(&ws.xdg_runtime_dir).join("bin");
            let cur_path = std::env::var("PATH").unwrap_or_default();
            let merged_path = format!("{}:{cur_path}", shim_bin.display());
            println!(
                "export XDG_RUNTIME_DIR={}",
                shell_quote(&ws.xdg_runtime_dir)
            );
            println!(
                "export WAYLAND_DISPLAY={}",
                shell_quote(&ws.wayland_display)
            );
            println!("export NIRI_SOCKET={}", shell_quote(&ws.niri_socket));
            println!("export SKETCH_SOCKET={}", shell_quote(&ws.daemon_socket));
            println!(
                "export DBUS_SESSION_BUS_ADDRESS={}",
                shell_quote(&ws.dbus_address)
            );
            println!("export PATH={}", shell_quote(&merged_path));
            if let Some(x11) = &ws.x11_display {
                println!("export DISPLAY={}", shell_quote(x11));
            } else {
                println!("unset DISPLAY");
            }
        }
        NestedCommand::Exec { id, command } => {
            let Some((prog, args)) = command.split_first() else {
                bail!("provide a command after `--`");
            };
            let ws = resolve_nested_workspace(client, id.as_deref()).await?;
            let shim_bin = Path::new(&ws.xdg_runtime_dir).join("bin");
            let cur_path = std::env::var_os("PATH").unwrap_or_default();
            let mut paths = vec![shim_bin];
            paths.extend(std::env::split_paths(&cur_path));
            let joined_path = std::env::join_paths(paths).context("cannot construct PATH")?;

            let mut child_cmd = TokioCommand::new(prog);
            child_cmd
                .args(args)
                .env("XDG_RUNTIME_DIR", &ws.xdg_runtime_dir)
                .env("WAYLAND_DISPLAY", &ws.wayland_display)
                .env("NIRI_SOCKET", &ws.niri_socket)
                .env("SKETCH_SOCKET", &ws.daemon_socket)
                .env("DBUS_SESSION_BUS_ADDRESS", &ws.dbus_address)
                .env("PATH", joined_path)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
            if let Some(x11) = &ws.x11_display {
                child_cmd.env("DISPLAY", x11);
            } else {
                child_cmd.env_remove("DISPLAY");
            }
            let status = child_cmd
                .status()
                .await
                .with_context(|| format!("cannot execute `{prog}` inside `{}`", ws.session_id))?;
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        NestedCommand::Pause { id, json } => {
            let snap: DaemonSnapshot = client
                .call(&IpcRequest::PauseNestedWorkspace {
                    session_id: id.clone(),
                })
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            print_snap_or_line(&snap, json, format!("Paused nested workspace `{id}`."))?;
        }
        NestedCommand::Resume { id, json } => {
            let snap: DaemonSnapshot = client
                .call(&IpcRequest::ResumeNestedWorkspace {
                    session_id: id.clone(),
                })
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            print_snap_or_line(&snap, json, format!("Resumed nested workspace `{id}`."))?;
        }
        NestedCommand::Stop { id, all, json } => {
            if all {
                let list: Vec<NestedWorkspaceInfo> = client
                    .call(&IpcRequest::ListNestedWorkspaces)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?;
                let mut snap = client
                    .call::<DaemonSnapshot>(&IpcRequest::GetSnapshot)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?;
                let count = list.len();
                for ws in list {
                    snap = client
                        .call(&IpcRequest::StopNestedWorkspace {
                            session_id: ws.session_id,
                        })
                        .await
                        .map_err(|e| anyhow::anyhow!(e.message))?;
                }
                print_snap_or_line(&snap, json, format!("Stopped {count} nested workspace(s)."))?;
            } else {
                let ws = resolve_nested_workspace(client, id.as_deref()).await?;
                let snap: DaemonSnapshot = client
                    .call(&IpcRequest::StopNestedWorkspace {
                        session_id: ws.session_id.clone(),
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?;
                print_snap_or_line(
                    &snap,
                    json,
                    format!("Stopped nested workspace `{}`.", ws.session_id),
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mcp_client_flags_for_serve_and_install() -> anyhow::Result<()> {
        let cli = Cli::try_parse_from(["sketchctl", "mcp", "--client", "pi"])?;
        assert!(matches!(
            cli.command,
            Commands::Mcp {
                client: HarnessChoice::Pi,
                sub: None
            }
        ));

        let serve = Cli::try_parse_from(["sketchctl", "mcp", "serve", "--client", "antigravity"])?;
        assert!(matches!(
            serve.command,
            Commands::Mcp {
                sub: Some(McpCommand::Serve {
                    client: Some(HarnessChoice::Antigravity)
                }),
                ..
            }
        ));

        let install_pi = Cli::try_parse_from(["sketchctl", "mcp", "install", "--client", "pi"])?;
        assert!(matches!(
            install_pi.command,
            Commands::Mcp {
                sub: Some(McpCommand::Install {
                    client: Clients::Pi,
                    ..
                }),
                ..
            }
        ));

        let install_all = Cli::try_parse_from(["sketchctl", "mcp", "install", "--client", "all"])?;
        assert!(matches!(
            install_all.command,
            Commands::Mcp {
                sub: Some(McpCommand::Install {
                    client: Clients::All,
                    ..
                }),
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn parses_nested_start_exec_and_approve_commands() -> anyhow::Result<()> {
        let start = Cli::try_parse_from([
            "sketchctl",
            "start",
            "--nested",
            "--label",
            "agent-2",
            "--size",
            "1440x900",
            "--profile",
            "qa",
            "--mic",
        ])?;
        assert!(matches!(
            start.command,
            Commands::Start {
                nested: true,
                size: Some([1440, 900]),
                mic: true,
                ..
            }
        ));

        let exec = Cli::try_parse_from([
            "sketchctl",
            "nested",
            "exec",
            "--id",
            "nested-1",
            "--",
            "chromium",
            "--new-window",
        ])?;
        if let Commands::Nested {
            sub: NestedCommand::Exec { id, command },
        } = exec.command
        {
            assert_eq!(id.as_deref(), Some("nested-1"));
            assert_eq!(command, vec!["chromium", "--new-window"]);
        } else {
            bail!("expected NestedCommand::Exec");
        }

        let approve = Cli::try_parse_from(["sketchctl", "approve", "--nested"])?;
        assert!(matches!(
            approve.command,
            Commands::Approve {
                nested: true,
                host: false,
                ..
            }
        ));
        Ok(())
    }
}
