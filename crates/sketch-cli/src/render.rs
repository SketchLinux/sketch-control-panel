//! Human-readable terminal tables, durations, and ANSI styling for `sketchctl`.

use crossterm::style::{Color, Stylize};
use sketch_core::{
    DaemonSnapshot, LeaseState, NestedWorkspaceInfo, OutputInfo, SessionTargetMode, WindowInfo,
};

/// Aligned plain-text table aware of ANSI SGR escape sequences.
#[derive(Debug, Clone, Default)]
pub struct Table {
    rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new<S: Into<String>>(header: impl IntoIterator<Item = S>) -> Self {
        Self {
            rows: vec![header.into_iter().map(Into::into).collect()],
        }
    }

    pub fn row<S: Into<String>>(&mut self, cells: impl IntoIterator<Item = S>) {
        self.rows.push(cells.into_iter().map(Into::into).collect());
    }

    pub fn render(&self) -> String {
        let columns = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut widths = vec![0_usize; columns];
        for row in &self.rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(visible_width(cell));
            }
        }

        let mut out = String::new();
        for row in &self.rows {
            let mut line = String::new();
            for (i, cell) in row.iter().enumerate() {
                if i > 0 {
                    line.push_str("  ");
                }
                line.push_str(cell);
                if i + 1 < row.len() {
                    let pad = widths[i].saturating_sub(visible_width(cell));
                    line.extend(std::iter::repeat_n(' ', pad));
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }
}

/// Counts visible characters, skipping `\x1b[...m` ANSI CSI sequences.
pub fn visible_width(text: &str) -> usize {
    let mut count = 0_usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for esc_ch in chars.by_ref() {
                if esc_ch.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            count += 1;
        }
    }
    count
}

pub fn paint(text: &str, color: Color, enabled: bool) -> String {
    if enabled {
        text.with(color).to_string()
    } else {
        text.to_owned()
    }
}

pub fn bold(text: &str, enabled: bool) -> String {
    if enabled {
        text.bold().to_string()
    } else {
        text.to_owned()
    }
}

pub fn dim(text: &str, enabled: bool) -> String {
    if enabled {
        text.dark_grey().to_string()
    } else {
        text.to_owned()
    }
}

pub fn bool_badge(on: bool, color: bool) -> String {
    if on {
        paint("enabled", Color::Green, color)
    } else {
        dim("disabled", color)
    }
}

pub fn format_duration_secs(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    match (h, m, s) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, _) => format!("{h}h {m:02}m"),
    }
}

pub fn format_remaining(lease: &LeaseState, remaining: Option<u64>) -> String {
    if matches!(lease, LeaseState::Stopped) {
        return "—".into();
    }
    match remaining {
        Some(secs) => format_duration_secs(secs),
        None => "unlimited".into(),
    }
}

pub fn lease_badge(lease: &LeaseState, color: bool) -> String {
    match lease {
        LeaseState::Active { .. } => paint("active", Color::Green, color),
        LeaseState::Paused { .. } => paint("paused", Color::Yellow, color),
        LeaseState::Stopped => dim("stopped", color),
    }
}

pub fn excerpt(text: &str, max: usize) -> String {
    let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= max {
        folded
    } else {
        let mut cut: String = folded.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    }
}

pub fn status_report(snap: &DaemonSnapshot, color: bool) -> String {
    let mut kv = Table::new([bold("FIELD", color), bold("VALUE", color)]);

    let lease_str = match &snap.lease {
        LeaseState::Stopped => lease_badge(&snap.lease, color),
        LeaseState::Active { reason, .. } | LeaseState::Paused { reason, .. } => {
            let rem = format_remaining(&snap.lease, snap.remaining_seconds);
            match reason.as_deref() {
                Some(r) if !r.is_empty() => {
                    format!(
                        "{} ({rem}, {})",
                        lease_badge(&snap.lease, color),
                        excerpt(r, 48)
                    )
                }
                _ => format!("{} ({rem})", lease_badge(&snap.lease, color)),
            }
        }
    };
    kv.row(["session".into(), lease_str]);
    let target_str = match (snap.target, snap.workspace_id.as_deref()) {
        (SessionTargetMode::Nested, Some(id)) => {
            paint(&format!("nested ({id})"), Color::Cyan, color)
        }
        (SessionTargetMode::Nested, None) => paint("nested", Color::Cyan, color),
        (SessionTargetMode::Host, _) => "host desktop".into(),
    };
    kv.row(["target".into(), target_str]);
    kv.row(["daemon pid".into(), snap.pid.to_string()]);

    if let Some(caps) = snap.lease.capabilities() {
        kv.row([
            "screen capture".into(),
            bool_badge(caps.allow_capture, color),
        ]);
        kv.row(["at-spi tree".into(), bool_badge(caps.allow_atspi, color)]);
        kv.row([
            "input synthesis".into(),
            bool_badge(caps.allow_input, color),
        ]);
        kv.row([
            "virtual camera".into(),
            bool_badge(caps.allow_virtual_camera, color),
        ]);
        kv.row([
            "microphone stt".into(),
            bool_badge(caps.allow_microphone, color),
        ]);
        let pin_str = match caps.pinned_window_id {
            Some(wid) => paint(&format!("window #{wid}"), Color::Cyan, color),
            None => dim("unpinned (all windows)", color),
        };
        kv.row(["window pin".into(), pin_str]);
    }

    let voice_state = if snap.voice.live_mode {
        paint("harness-live", Color::Cyan, color)
    } else if snap.voice.listening {
        paint("listening", Color::Cyan, color)
    } else if snap.voice.muted {
        paint("muted", Color::Yellow, color)
    } else if snap.voice.speaking {
        paint("speaking", Color::Green, color)
    } else {
        paint("ready", Color::Green, color)
    };
    kv.row([
        "voice".into(),
        format!(
            "{voice_state} ({}, rate {}, gain {:.0}%, queue {})",
            snap.voice.config.voice,
            snap.voice.config.rate,
            snap.voice.config.volume * 100.0,
            snap.voice.queue_depth
        ),
    ]);

    let vcam_str = if snap.virtual_camera.running {
        let dev = snap.virtual_camera.device.as_deref().unwrap_or("loopback");
        if snap.virtual_camera.paused_slate {
            format!(
                "{} on {dev} ({} fps)",
                paint("paused-slate", Color::Yellow, color),
                snap.virtual_camera.fps
            )
        } else {
            format!(
                "{} on {dev} ({}x{} @ {} fps)",
                paint("streaming", Color::Green, color),
                snap.virtual_camera.width,
                snap.virtual_camera.height,
                snap.virtual_camera.fps
            )
        }
    } else {
        dim("stopped", color)
    };
    kv.row(["camera stream".into(), vcam_str]);

    let out_str = match snap.focused_output.as_deref() {
        Some(name) => format!("{name} ({} total)", snap.outputs.len()),
        None => format!("{} output(s)", snap.outputs.len()),
    };
    kv.row(["focused output".into(), out_str]);

    let mut out = kv.render();

    if !snap.nested_workspaces.is_empty() {
        out.push('\n');
        out.push_str(&nested_workspaces_table(&snap.nested_workspaces, color));
    }

    if !snap.pending_approvals.is_empty() {
        out.push('\n');
        let mut ap = Table::new([
            bold("PENDING ID", color),
            bold("TARGET", color),
            bold("DURATION", color),
            bold("REASON", color),
        ]);
        for req in &snap.pending_approvals {
            let dur = req
                .duration_secs
                .map_or_else(|| "unlimited".into(), format_duration_secs);
            let target = match req.preferred_target {
                SessionTargetMode::Nested => paint("nested", Color::Cyan, color),
                SessionTargetMode::Host => "host".into(),
            };
            ap.row([req.id.to_string(), target, dur, excerpt(&req.reason, 56)]);
        }
        out.push_str(&ap.render());
    }

    out
}

pub fn nested_workspaces_table(workspaces: &[NestedWorkspaceInfo], color: bool) -> String {
    let mut table = Table::new([
        bold("NESTED ID", color),
        bold("LABEL", color),
        bold("STATE", color),
        bold("REMAINING", color),
        bold("PID", color),
        bold("AUDIO", color),
        bold("BROWSER PROFILE", color),
    ]);
    for ws in workspaces {
        let state = match ws.lease_status.as_str() {
            "active" => paint("active", Color::Green, color),
            "paused" => paint("paused", Color::Yellow, color),
            other => dim(other, color),
        };
        let rem = match ws.remaining_seconds {
            Some(secs) => format_duration_secs(secs),
            None if ws.lease_status == "stopped" => "—".into(),
            None => "unlimited".into(),
        };
        table.row([
            ws.session_id.clone(),
            ws.label.clone().unwrap_or_else(|| "—".into()),
            state,
            rem,
            ws.compositor_pid.to_string(),
            if ws.audio_enabled {
                paint("yes", Color::Green, color)
            } else {
                dim("no", color)
            },
            excerpt(&ws.browser_profile_dir, 40),
        ]);
    }
    table.render()
}

pub fn windows_table(windows: &[WindowInfo], color: bool) -> String {
    let mut table = Table::new([
        bold("ID", color),
        bold("APP", color),
        bold("OUTPUT", color),
        bold("BOUNDS", color),
        bold("FLAGS", color),
        bold("TITLE", color),
    ]);

    for w in windows {
        let app = w.app_id.as_deref().unwrap_or("—");
        let output = w.output.as_deref().unwrap_or("—");
        let bounds = match w.output_rect {
            Some(r) => format!("{:.0},{:.0} {:.0}x{:.0}", r.x, r.y, r.width, r.height),
            None => dim("off-view", color),
        };
        let mut flags = Vec::new();
        if w.is_focused {
            flags.push(paint("focused", Color::Green, color));
        }
        if w.is_floating {
            flags.push("floating".into());
        }
        if w.is_protected_window {
            flags.push(paint("protected", Color::Yellow, color));
        }
        let flag_str = if flags.is_empty() {
            dim("tiled", color)
        } else {
            flags.join(",")
        };
        let title = excerpt(w.title.as_deref().unwrap_or("—"), 48);
        table.row([
            w.id.to_string(),
            app.to_owned(),
            output.to_owned(),
            bounds,
            flag_str,
            title,
        ]);
    }
    table.render()
}

pub fn outputs_table(outputs: &[OutputInfo], color: bool) -> String {
    let mut table = Table::new([
        bold("OUTPUT", color),
        bold("LOGICAL", color),
        bold("PHYSICAL", color),
        bold("SCALE", color),
        bold("FOCUS", color),
        bold("MODEL", color),
    ]);

    for o in outputs {
        let focus = if o.focused {
            paint("yes", Color::Green, color)
        } else {
            dim("no", color)
        };
        let model = excerpt(&format!("{} {}", o.make, o.model), 38);
        table.row([
            o.name.clone(),
            format!("{}x{}", o.logical_width, o.logical_height),
            format!("{}x{}", o.physical_width, o.physical_height),
            format!("{:.2}x", o.scale),
            focus,
            model,
        ]);
    }
    table.render()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_ansi_styled_columns_without_debug_tokens() {
        let mut t = Table::new(["KEY", "STATE"]);
        t.row(["capture", &paint("enabled", Color::Green, true)]);
        t.row(["camera", &dim("disabled", true)]);
        let rendered = t.render();
        assert!(!rendered.contains("Some("));
        assert!(!rendered.contains("None"));
        assert_eq!(visible_width(&paint("enabled", Color::Green, true)), 7);
    }
}
