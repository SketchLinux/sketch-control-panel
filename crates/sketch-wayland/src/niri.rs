//! Direct JSON IPC client for `$NIRI_SOCKET` and `sketch-control-panel` window protection.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::json;
use sketch_core::{
    APP_ID, HIT_TEST_PADDING_PX, MAIN_WINDOW_TITLE, NiriActionSpec, NiriStateSnapshot,
    OVERLAY_APP_ID, OVERLAY_PILL_HEIGHT, OVERLAY_PILL_WIDTH, OVERLAY_WINDOW_TITLE, OutputInfo,
    PermissionError, Rect, WindowInfo, WorkspaceInfo,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn resolve_niri_socket() -> anyhow::Result<PathBuf> {
    if let Some(sock) = sketch_core::env::discover_desktop_env().niri_socket {
        return Ok(sock);
    }
    bail!("NIRI_SOCKET is not set and no active niri socket was found in XDG_RUNTIME_DIR")
}

async fn send_niri_raw(
    socket: &Path,
    request: &serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("cannot connect to niri socket {}", socket.display()))?;
    let (read_half, mut write_half) = stream.into_split();

    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    write_half.write_all(&line).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut reply = String::new();
    reader.read_line(&mut reply).await?;
    let parsed: serde_json::Value =
        serde_json::from_str(&reply).context("invalid JSON reply from niri")?;
    if let Some(err) = parsed.get("Err") {
        bail!("niri IPC returned error: {err}");
    }
    parsed
        .get("Ok")
        .cloned()
        .context("unexpected niri IPC reply envelope")
}

#[derive(Debug, Deserialize)]
struct RawOutput {
    name: String,
    #[serde(default)]
    make: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    modes: Vec<RawMode>,
    current_mode: Option<usize>,
    logical: Option<RawLogical>,
}

#[derive(Debug, Deserialize)]
struct RawMode {
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
struct RawLogical {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
    transform: String,
}

#[derive(Debug, Deserialize)]
struct RawWorkspace {
    id: u64,
    idx: u8,
    name: Option<String>,
    output: Option<String>,
    #[serde(default)]
    is_active: bool,
    #[serde(default)]
    is_focused: bool,
    active_window_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawWindow {
    id: u64,
    title: Option<String>,
    app_id: Option<String>,
    pid: Option<i32>,
    workspace_id: Option<u64>,
    #[serde(default)]
    is_focused: bool,
    #[serde(default)]
    is_floating: bool,
    layout: Option<RawLayout>,
}

#[derive(Debug, Deserialize)]
struct RawLayout {
    #[serde(default)]
    window_size: [i32; 2],
    tile_pos_in_workspace_view: Option<[f64; 2]>,
    #[serde(default)]
    window_offset_in_tile: [f64; 2],
}

/// Returns `true` when a `niri` window belongs to `sketch-control-panel`.
pub fn is_protected_own_window(
    pid: Option<i32>,
    app_id: Option<&str>,
    title: Option<&str>,
    self_pid: i32,
) -> bool {
    if pid == Some(self_pid) {
        return true;
    }
    if let Some(app) = app_id
        && matches!(app, APP_ID | OVERLAY_APP_ID)
    {
        return true;
    }
    if let Some(t) = title
        && (t == OVERLAY_WINDOW_TITLE || t == MAIN_WINDOW_TITLE)
    {
        return true;
    }
    false
}

/// Queries full compositor state from `$NIRI_SOCKET`.
pub async fn query_state(self_pid: i32) -> anyhow::Result<NiriStateSnapshot> {
    let sock = resolve_niri_socket()?;
    query_state_at(&sock, self_pid).await
}

/// Queries full compositor state from an explicit `niri` IPC socket path.
pub async fn query_state_at(sock: &Path, self_pid: i32) -> anyhow::Result<NiriStateSnapshot> {
    let ver_ok = send_niri_raw(sock, &json!("Version")).await?;
    let out_ok = send_niri_raw(sock, &json!("Outputs")).await?;
    let foc_out_ok = send_niri_raw(sock, &json!("FocusedOutput")).await?;
    let ws_ok = send_niri_raw(sock, &json!("Workspaces")).await?;
    let win_ok = send_niri_raw(sock, &json!("Windows")).await?;

    let version = ver_ok
        .get("Version")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_owned();

    let focused_output = foc_out_ok
        .get("FocusedOutput")
        .and_then(|v| v.get("name"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    let raw_outputs: HashMap<String, RawOutput> = out_ok
        .get("Outputs")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();

    let mut outputs: Vec<OutputInfo> = raw_outputs
        .into_values()
        .map(|o| {
            let (pw, ph) = o
                .current_mode
                .and_then(|idx| o.modes.get(idx))
                .or_else(|| o.modes.first())
                .map(|m| (m.width, m.height))
                .unwrap_or((1920, 1080));
            let (lx, ly, lw, lh, scale, transform) = match o.logical {
                Some(l) => (l.x, l.y, l.width, l.height, l.scale, l.transform),
                None => (0, 0, pw, ph, 1.0, "Normal".into()),
            };
            let focused = focused_output.as_deref() == Some(o.name.as_str());
            OutputInfo {
                name: o.name,
                make: o.make,
                model: o.model,
                logical_x: lx,
                logical_y: ly,
                logical_width: lw,
                logical_height: lh,
                physical_width: pw,
                physical_height: ph,
                scale,
                transform,
                focused,
            }
        })
        .collect();
    outputs.sort_by(|a, b| b.focused.cmp(&a.focused).then_with(|| a.name.cmp(&b.name)));

    let raw_workspaces: Vec<RawWorkspace> = ws_ok
        .get("Workspaces")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();

    let ws_by_id: HashMap<u64, &RawWorkspace> =
        raw_workspaces.iter().map(|ws| (ws.id, ws)).collect();

    let raw_windows: Vec<RawWindow> = win_ok
        .get("Windows")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();

    let mut windows = Vec::with_capacity(raw_windows.len());
    for rw in raw_windows {
        let ws = rw.workspace_id.and_then(|id| ws_by_id.get(&id).copied());
        let output = ws.and_then(|w| w.output.clone());
        let is_on_active_ws = ws.is_some_and(|w| w.is_active);
        let output_rect = if is_on_active_ws {
            rw.layout.as_ref().and_then(|layout| {
                let [tx, ty] = layout.tile_pos_in_workspace_view?;
                let [ox, oy] = layout.window_offset_in_tile;
                let [w, h] = layout.window_size;
                Some(Rect::new(
                    tx + ox,
                    ty + oy,
                    f64::from(w.max(0)),
                    f64::from(h.max(0)),
                ))
            })
        } else {
            None
        };
        let protected =
            is_protected_own_window(rw.pid, rw.app_id.as_deref(), rw.title.as_deref(), self_pid);
        windows.push(WindowInfo {
            id: rw.id,
            title: rw.title,
            app_id: rw.app_id,
            pid: rw.pid,
            workspace_id: rw.workspace_id,
            is_focused: rw.is_focused,
            is_floating: rw.is_floating,
            output_rect,
            output,
            is_protected_window: protected,
        });
    }

    let focused_window = windows.iter().find(|w| w.is_focused).cloned();
    let workspaces = raw_workspaces
        .into_iter()
        .map(|ws| WorkspaceInfo {
            id: ws.id,
            idx: ws.idx,
            name: ws.name,
            output: ws.output,
            is_active: ws.is_active,
            is_focused: ws.is_focused,
            active_window_id: ws.active_window_id,
        })
        .collect();

    Ok(NiriStateSnapshot {
        version,
        focused_output,
        outputs,
        workspaces,
        windows,
        focused_window,
    })
}

/// Returns all `sketch-control-panel` window and layer-shell pill rectangles on
/// `output`, each expanded by [`HIT_TEST_PADDING_PX`].
pub fn protected_rects_for_output(
    state: &NiriStateSnapshot,
    output: &OutputInfo,
    overlay_layer_visible: bool,
) -> Vec<Rect> {
    let mut rects: Vec<Rect> = state
        .windows
        .iter()
        .filter(|w| w.is_protected_window && w.output.as_deref() == Some(output.name.as_str()))
        .filter_map(|w| w.output_rect.map(|r| r.expanded(HIT_TEST_PADDING_PX)))
        .collect();

    if overlay_layer_visible {
        let top_bar_offset = state
            .windows
            .iter()
            .filter(|w| !w.is_floating && w.output.as_deref() == Some(output.name.as_str()))
            .filter_map(|w| w.output_rect.map(|r| r.y))
            .fold(46.0_f64, f64::min)
            .clamp(0.0, 80.0);
        let pill_x = ((f64::from(output.logical_width) - OVERLAY_PILL_WIDTH) / 2.0).max(0.0);
        let pill_bottom = top_bar_offset.max(46.0) + 10.0 + OVERLAY_PILL_HEIGHT;
        rects.push(
            Rect::new(pill_x, 0.0, OVERLAY_PILL_WIDTH, pill_bottom).expanded(HIT_TEST_PADDING_PX),
        );
    }
    rects
}

/// Executes a `niri` compositor action while enforcing protected-window and window-pin rules.
/// `state` is the current compositor state with its protected windows marked.
pub async fn execute_action(
    action: &NiriActionSpec,
    state: &NiriStateSnapshot,
    pinned_window_id: Option<u64>,
) -> Result<(), PermissionError> {
    let check_target_id = |id: Option<u64>, verb: &str| -> Result<u64, PermissionError> {
        let target = match id {
            Some(explicit) => state.windows.iter().find(|w| w.id == explicit),
            None => state.focused_window.as_ref(),
        }
        .ok_or_else(|| {
            PermissionError::geometry(format!("target window for `{verb}` not found"))
        })?;

        if target.is_protected_window {
            return Err(PermissionError::geometry(format!(
                "refusing `{verb}` on protected window (sketch-control-panel, or a nested workspace that has its own `session_id`) (id={})",
                target.id
            )));
        }
        if let Some(pin_id) = pinned_window_id
            && target.id != pin_id
        {
            return Err(PermissionError::pinned_window(format!(
                "refusing `{verb}` on window id={} while pinned to window id={pin_id}",
                target.id
            )));
        }
        Ok(target.id)
    };

    let reject_when_pinned = |verb: &str| -> Result<(), PermissionError> {
        if let Some(pin_id) = pinned_window_id {
            return Err(PermissionError::pinned_window(format!(
                "`{verb}` is not permitted while session is pinned to window id={pin_id}"
            )));
        }
        Ok(())
    };

    let payload = match action {
        NiriActionSpec::FocusWindow { id } => {
            check_target_id(Some(*id), "focus_window")?;
            json!({ "Action": { "FocusWindow": { "id": id } } })
        }
        NiriActionSpec::FocusWorkspace { index } => {
            reject_when_pinned("focus_workspace")?;
            json!({ "Action": { "FocusWorkspace": { "reference": { "Index": index } } } })
        }
        NiriActionSpec::FocusWorkspaceName { name } => {
            reject_when_pinned("focus_workspace_name")?;
            json!({ "Action": { "FocusWorkspace": { "reference": { "Name": name } } } })
        }
        NiriActionSpec::FocusMonitor { output } => {
            reject_when_pinned("focus_monitor")?;
            json!({ "Action": { "FocusMonitor": { "output": output } } })
        }
        NiriActionSpec::CloseWindow { id } => {
            let resolved_id = check_target_id(*id, "close_window")?;
            json!({ "Action": { "CloseWindow": { "id": resolved_id } } })
        }
        NiriActionSpec::FullscreenWindow { id } => {
            let resolved_id = check_target_id(*id, "fullscreen_window")?;
            json!({ "Action": { "FullscreenWindow": { "id": resolved_id } } })
        }
        NiriActionSpec::MaximizeColumn => {
            check_target_id(None, "maximize_column")?;
            json!({ "Action": { "MaximizeColumn": {} } })
        }
        NiriActionSpec::FocusColumnLeft => {
            reject_when_pinned("focus_column_left")?;
            json!({ "Action": { "FocusColumnLeft": {} } })
        }
        NiriActionSpec::FocusColumnRight => {
            reject_when_pinned("focus_column_right")?;
            json!({ "Action": { "FocusColumnRight": {} } })
        }
        NiriActionSpec::MoveWindowToWorkspace {
            window_id,
            workspace_index,
        } => {
            let resolved_id = check_target_id(*window_id, "move_window_to_workspace")?;
            json!({
                "Action": {
                    "MoveWindowToWorkspace": {
                        "window_id": resolved_id,
                        "reference": { "Index": workspace_index },
                        "focus": true
                    }
                }
            })
        }
        NiriActionSpec::Spawn { command } => {
            reject_when_pinned("spawn")?;
            if command.is_empty() {
                return Err(PermissionError::geometry("spawn command must not be empty"));
            }
            json!({ "Action": { "Spawn": { "command": command } } })
        }
    };

    let sock = resolve_niri_socket()
        .map_err(|err| PermissionError::geometry(format!("niri socket unavailable: {err}")))?;
    send_niri_raw(&sock, &payload)
        .await
        .map_err(|err| PermissionError::geometry(format!("niri action failed: {err}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_protected_windows_and_layer_pill_hit_box() {
        assert!(is_protected_own_window(Some(999), None, None, 999));
        assert!(is_protected_own_window(
            Some(100),
            Some("sketch-control-panel-overlay"),
            None,
            999
        ));
        assert!(is_protected_own_window(
            Some(100),
            Some("other"),
            Some(MAIN_WINDOW_TITLE),
            999
        ));
        assert!(!is_protected_own_window(
            Some(100),
            Some("org.wezfurlong.wezterm"),
            Some("~"),
            999
        ));

        let out = OutputInfo {
            name: "DP-6".into(),
            make: "LG".into(),
            model: "Example Display".into(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 2560,
            logical_height: 1440,
            physical_width: 3840,
            physical_height: 2160,
            scale: 1.5,
            transform: "Normal".into(),
            focused: true,
        };

        let snap = NiriStateSnapshot {
            version: "test".into(),
            focused_output: Some("DP-6".into()),
            outputs: vec![out.clone()],
            workspaces: vec![],
            windows: vec![WindowInfo {
                id: 7,
                title: Some(MAIN_WINDOW_TITLE.into()),
                app_id: Some(APP_ID.into()),
                pid: Some(999),
                workspace_id: Some(1),
                is_focused: false,
                is_floating: true,
                output_rect: Some(Rect::new(400.0, 200.0, 800.0, 600.0)),
                output: Some("DP-6".into()),
                is_protected_window: true,
            }],
            focused_window: None,
        };

        let rects = protected_rects_for_output(&snap, &out, true);
        assert_eq!(rects.len(), 2);
        assert!(rects[0].contains(390.0, 300.0));
        assert!(!rects[0].contains(380.0, 300.0));
        // Centered layer-shell pill at top of 2560px output (x ≈ 1010..1550, y ≈ 0..100).
        assert!(rects[1].contains(1280.0, 65.0));
        assert!(!rects[1].contains(200.0, 65.0));
    }

    #[tokio::test]
    async fn live_niri_query_state_when_socket_present() -> anyhow::Result<()> {
        if sketch_core::env::discover_desktop_env()
            .niri_socket
            .is_none()
        {
            return Ok(());
        }
        let snap = query_state(std::process::id() as i32).await?;
        assert!(!snap.outputs.is_empty());
        Ok(())
    }
}
