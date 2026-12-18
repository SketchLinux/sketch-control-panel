//! `sketchctl doctor`: non-mutating health check of Wayland, `niri`, daemon socket,
//! AT-SPI bus, `v4l2loopback`, voice tools, and coding-agent MCP registrations.

use std::path::Path;
use std::time::Duration;

use crossterm::style::Color;
use serde::Serialize;
use sketch_core::{DaemonSnapshot, IpcClient, IpcRequest};

use crate::render::{Table, bold, paint};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckLevel {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorItem {
    pub check: String,
    pub status: CheckLevel,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub healthy: bool,
    pub checks: Vec<DoctorItem>,
}

pub async fn run_doctor(socket_path: &Path) -> DoctorReport {
    let mut checks = Vec::new();
    let env = sketch_core::env::discover_desktop_env();

    // 1. Wayland display
    match &env.wayland_display {
        Some(wl) => {
            let sock = env.runtime_dir.join(wl);
            checks.push(DoctorItem {
                check: "wayland".into(),
                status: CheckLevel::Ok,
                detail: format!("{wl} ({})", sock.display()),
            });
        }
        None => checks.push(DoctorItem {
            check: "wayland".into(),
            status: CheckLevel::Fail,
            detail: "no WAYLAND_DISPLAY socket found in XDG_RUNTIME_DIR".into(),
        }),
    }

    // 2. niri IPC socket
    match sketch_wayland::niri::query_state(std::process::id() as i32).await {
        Ok(st) => checks.push(DoctorItem {
            check: "niri-ipc".into(),
            status: CheckLevel::Ok,
            detail: format!(
                "niri {} ({} output(s), {} window(s))",
                st.version,
                st.outputs.len(),
                st.windows.len()
            ),
        }),
        Err(err) => checks.push(DoctorItem {
            check: "niri-ipc".into(),
            status: CheckLevel::Fail,
            detail: format!("{err}"),
        }),
    }

    // 3. Daemon socket
    let client = IpcClient::new(socket_path.to_owned());
    match tokio::time::timeout(
        Duration::from_millis(500),
        client.call::<DaemonSnapshot>(&IpcRequest::GetSnapshot),
    )
    .await
    {
        Ok(Ok(snap)) => checks.push(DoctorItem {
            check: "daemon".into(),
            status: CheckLevel::Ok,
            detail: format!(
                "listening at {} (pid {}, session {})",
                socket_path.display(),
                snap.pid,
                snap.lease.status_name()
            ),
        }),
        _ => checks.push(DoctorItem {
            check: "daemon".into(),
            status: CheckLevel::Warn,
            detail: format!(
                "offline at {} (start with `sketchctl gui --minimized`)",
                socket_path.display()
            ),
        }),
    }

    // 4. GUI binary
    match sketch_core::env::find_gui_binary() {
        Some(gui_bin) => checks.push(DoctorItem {
            check: "gui-binary".into(),
            status: CheckLevel::Ok,
            detail: gui_bin.display().to_string(),
        }),
        None => checks.push(DoctorItem {
            check: "gui-binary".into(),
            status: CheckLevel::Warn,
            detail: "sketch-control-panel not found next to sketchctl or on PATH".into(),
        }),
    }

    // 5. AT-SPI2 bus
    let atspi_item = match tokio::time::timeout(
        Duration::from_secs(2),
        atspi::AccessibilityConnection::new(),
    )
    .await
    {
        Ok(Ok(_)) => DoctorItem {
            check: "at-spi2".into(),
            status: CheckLevel::Ok,
            detail: "org.a11y.Bus reachable (P2P enabled)".into(),
        },
        Ok(Err(err)) => {
            let s = err.to_string();
            let detail = if s.contains("ServiceUnknown") {
                "org.a11y.Bus inactive; enable services.sketch-control-panel.enable in NixOS".into()
            } else {
                format!("P2P probe returned warning ({s}); broker fallback available")
            };
            DoctorItem {
                check: "at-spi2".into(),
                status: CheckLevel::Warn,
                detail,
            }
        }
        Err(_) => DoctorItem {
            check: "at-spi2".into(),
            status: CheckLevel::Warn,
            detail: "timed out probing org.a11y.Bus".into(),
        },
    };
    checks.push(atspi_item);

    // 6. v4l2loopback devices
    let devs = sketch_wayland::vcam::discover_v4l2_devices();
    let loopbacks: Vec<_> = devs.iter().filter(|d| d.is_loopback).collect();
    if loopbacks.is_empty() {
        checks.push(DoctorItem {
            check: "v4l2loopback".into(),
            status: CheckLevel::Warn,
            detail: format!(
                "no loopback device ({} hardware camera(s) skipped); enable virtualCamera.enable for virtual cam",
                devs.len()
            ),
        });
    } else {
        let names: Vec<String> = loopbacks
            .iter()
            .map(|d| format!("{} ({})", d.path, d.name))
            .collect();
        checks.push(DoctorItem {
            check: "v4l2loopback".into(),
            status: CheckLevel::Ok,
            detail: names.join(", "),
        });
    }

    // 7. Voice binaries
    let mut missing_voice = Vec::new();
    for (env_k, bin) in [
        ("SKETCH_EDGE_TTS_BIN", "edge-tts"),
        ("SKETCH_FFMPEG_BIN", "ffmpeg"),
        ("SKETCH_PW_PLAY_BIN", "pw-play"),
    ] {
        if sketch_voice::resolve_binary(env_k, bin).is_err() {
            missing_voice.push(bin);
        }
    }
    if missing_voice.is_empty() {
        checks.push(DoctorItem {
            check: "voice-tools".into(),
            status: CheckLevel::Ok,
            detail: "edge-tts, ffmpeg, and pw-play found on PATH".into(),
        });
    } else {
        checks.push(DoctorItem {
            check: "voice-tools".into(),
            status: CheckLevel::Warn,
            detail: format!("missing on PATH: {}", missing_voice.join(", ")),
        });
    }

    // 8. Microphone capture and speech-to-text backends
    checks.push(probe_stt_microphone().await);

    // 9. Nested niri workspace runtime prerequisites
    checks.push(probe_nested_niri().await);

    let healthy = checks.iter().all(|c| c.status != CheckLevel::Fail);
    DoctorReport { healthy, checks }
}

async fn probe_stt_microphone() -> DoctorItem {
    let pw_rec = sketch_voice::resolve_binary("SKETCH_PW_RECORD_BIN", "pw-record").ok();
    if pw_rec.is_none() {
        return DoctorItem {
            check: "stt-microphone".into(),
            status: CheckLevel::Warn,
            detail: "pw-record not found on PATH (PipeWire microphone capture unavailable)".into(),
        };
    }

    let mut backends = Vec::new();
    if let Ok(py) = sketch_voice::stt::resolve_stt_python() {
        if python_has_module(&py, "onnx_asr").await {
            backends.push("onnx-asr (Parakeet TDT v3)");
        }
        if python_has_module(&py, "faster_whisper").await {
            backends.push("faster-whisper");
        }
    }
    if sketch_voice::resolve_binary("SKETCH_WHISPER_BIN", "whisper-cli").is_ok()
        || sketch_voice::resolve_binary("SKETCH_WHISPER_BIN", "whisper-cpp").is_ok()
    {
        backends.push("whisper.cpp");
    }
    // The one remote backend. It is used only when the operator selects it.
    if std::env::var_os("SKETCH_STT_URL").is_some_and(|v| !v.is_empty()) {
        backends.push("remote server in SKETCH_STT_URL (only with stt_backend open_ai_compat)");
    }

    if backends.is_empty() {
        DoctorItem {
            check: "stt-microphone".into(),
            status: CheckLevel::Warn,
            detail: "pw-record ready, but no STT backend detected (install onnx-asr or whisper-cli; Antigravity Gemini Live still works)".into(),
        }
    } else {
        DoctorItem {
            check: "stt-microphone".into(),
            status: CheckLevel::Ok,
            detail: format!("pw-record + {}", backends.join(", ")),
        }
    }
}

async fn python_has_module(python: &Path, module: &str) -> bool {
    let probe = tokio::process::Command::new(python)
        .args(["-c", &format!("import {module}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    matches!(
        tokio::time::timeout(Duration::from_secs(2), probe).await,
        Ok(Ok(st)) if st.success()
    )
}

/// Looks for the tools in the session environment, as the daemon does when it
/// starts a workspace.
async fn probe_nested_niri() -> DoctorItem {
    match sketch_daemon::nested::launch_tools().await {
        Ok(tools) => DoctorItem {
            check: "nested-niri".into(),
            status: CheckLevel::Ok,
            detail: format!(
                "niri ({}) + dbus-daemon ({}){}",
                tools.niri.display(),
                tools.dbus_daemon.display(),
                match tools.xwayland_satellite {
                    Some(sat) => format!(" + xwayland-satellite ({})", sat.display()),
                    None => "; no xwayland-satellite, so no X11 programs".into(),
                }
            ),
        },
        Err(err) => DoctorItem {
            check: "nested-niri".into(),
            status: CheckLevel::Warn,
            detail: format!("nested workspaces unavailable: {err}"),
        },
    }
}

pub fn render_doctor(report: &DoctorReport, color: bool) -> String {
    let mut table = Table::new([
        bold("STATUS", color),
        bold("CHECK", color),
        bold("DETAIL", color),
    ]);
    for item in &report.checks {
        let badge = match item.status {
            CheckLevel::Ok => paint("OK", Color::Green, color),
            CheckLevel::Warn => paint("WARN", Color::Yellow, color),
            CheckLevel::Fail => paint("FAIL", Color::Red, color),
        };
        table.row([badge, item.check.clone(), item.detail.clone()]);
    }
    table.render()
}
