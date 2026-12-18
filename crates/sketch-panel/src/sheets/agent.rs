//! Sheet 4: Agent. The computer-use session as a state diagram, a rotary
//! switch for session length, a Host/Nested target selector, capability switches
//! (including Microphone), voice/camera, active nested workspaces, change
//! requests (approvals), and the audit log as a revision table.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use iced::Rectangle;
use sketch_core::{AuditOutcome, LeaseState, SessionTargetMode};

use super::{header, notes, rect};
use crate::app::{Cap, DURATIONS, Hit, Panel};
use crate::pen::{Align, FIG, LETTER, LETTER_BOLD, Pen};

#[derive(Clone, Copy, PartialEq)]
enum State {
    Stopped,
    Active,
    Paused,
}

fn state(p: &Panel) -> State {
    match p.snap.lease {
        LeaseState::Active { .. } => State::Active,
        LeaseState::Paused { .. } => State::Paused,
        _ => State::Stopped,
    }
}

const STOPPED: (f32, f32) = (180.0, 250.0);
const ACTIVE: (f32, f32) = (400.0, 175.0);
const PAUSED: (f32, f32) = (400.0, 325.0);
const NODE_R: f32 = 34.0;

// Transition label boxes (clickable when the transition is available).
const T_START: Rectangle = Rectangle {
    x: 246.0,
    y: 166.0,
    width: 64.0,
    height: 22.0,
};
const T_STOP_A: Rectangle = Rectangle {
    x: 262.0,
    y: 226.0,
    width: 52.0,
    height: 22.0,
};
const T_STOP_P: Rectangle = Rectangle {
    x: 262.0,
    y: 300.0,
    width: 52.0,
    height: 22.0,
};
const T_PAUSE: Rectangle = Rectangle {
    x: 322.0,
    y: 240.0,
    width: 58.0,
    height: 22.0,
};
const T_RESUME: Rectangle = Rectangle {
    x: 420.0,
    y: 240.0,
    width: 66.0,
    height: 22.0,
};

const SW_CX: f32 = 160.0;
const SW_CY: f32 = 574.0;
const SW_R: f32 = 70.0;

const TARGET_HOST_BTN: Rectangle = Rectangle {
    x: 332.0,
    y: 536.0,
    width: 132.0,
    height: 26.0,
};
const TARGET_NESTED_BTN: Rectangle = Rectangle {
    x: 332.0,
    y: 570.0,
    width: 132.0,
    height: 26.0,
};

fn throw_pos(i: usize) -> (f32, f32) {
    let a = (-33.0 + i as f32 * 22.0).to_radians();
    (SW_CX + SW_R * a.cos(), SW_CY + SW_R * a.sin())
}

fn cap_row(i: usize) -> f32 {
    178.0 + i as f32 * 31.0
}

const APPROVE_NESTED: Rectangle = Rectangle {
    x: 842.0,
    y: 196.0,
    width: 102.0,
    height: 30.0,
};
const APPROVE_HOST: Rectangle = Rectangle {
    x: 950.0,
    y: 196.0,
    width: 98.0,
    height: 30.0,
};
const DENY_THREE: Rectangle = Rectangle {
    x: 1054.0,
    y: 196.0,
    width: 102.0,
    height: 30.0,
};

const APPROVE_TWO: Rectangle = Rectangle {
    x: 846.0,
    y: 196.0,
    width: 150.0,
    height: 30.0,
};
const DENY_TWO: Rectangle = Rectangle {
    x: 1006.0,
    y: 196.0,
    width: 150.0,
    height: 30.0,
};

pub fn regions(p: &Panel) -> Vec<(Rectangle, Hit)> {
    let mut v = Vec::new();
    let is_host_panel = p.nested_workspace.is_none();
    match state(p) {
        State::Stopped => {
            v.push((T_START, Hit::Start));
            for i in 0..DURATIONS.len() {
                let (x, y) = throw_pos(i);
                v.push((rect(x - 8.0, y - 12.0, 110.0, 24.0), Hit::Duration(i)));
            }
            if is_host_panel {
                v.push((TARGET_HOST_BTN, Hit::StartTarget(SessionTargetMode::Host)));
                v.push((
                    TARGET_NESTED_BTN,
                    Hit::StartTarget(SessionTargetMode::Nested),
                ));
            }
        }
        State::Active => {
            v.push((T_STOP_A, Hit::Stop));
            v.push((T_PAUSE, Hit::Pause));
            if is_host_panel && p.start_target == SessionTargetMode::Nested {
                v.push((T_START, Hit::Start));
            }
        }
        State::Paused => {
            v.push((T_STOP_P, Hit::Stop));
            v.push((T_RESUME, Hit::Resume));
        }
    }
    if p.lease_caps().is_some() {
        for (i, c) in Cap::ALL.iter().enumerate() {
            v.push((rect(500.0, cap_row(i) - 15.0, 300.0, 28.0), Hit::Cap(*c)));
        }
    }
    v.push((rect(500.0, 380.0, 300.0, 30.0), Hit::Mute));
    v.push((rect(500.0, 414.0, 300.0, 30.0), Hit::Camera));

    if is_host_panel {
        for (i, _) in p.snap.nested_workspaces.iter().take(4).enumerate() {
            let ry = 548.0 + i as f32 * 24.0;
            v.push((rect(738.0, ry, 62.0, 20.0), Hit::StopNested(i)));
        }
    }

    if let Some(a) = p.snap.pending_approvals.first() {
        if is_host_panel {
            v.push((
                APPROVE_NESTED,
                Hit::Approve(a.id, Some(SessionTargetMode::Nested)),
            ));
            v.push((
                APPROVE_HOST,
                Hit::Approve(a.id, Some(SessionTargetMode::Host)),
            ));
            v.push((DENY_THREE, Hit::Approve(a.id, None)));
        } else {
            v.push((
                APPROVE_TWO,
                Hit::Approve(a.id, Some(SessionTargetMode::Nested)),
            ));
            v.push((DENY_TWO, Hit::Approve(a.id, None)));
        }
    }
    v
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn mmss(secs: i64) -> String {
    let s = secs.max(0);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>, now: Instant) {
    let ink = pen.ink;
    let st = state(p);
    let is_host_panel = p.nested_workspace.is_none();
    let scope_badge = match p.nested_workspace.as_deref() {
        Some(ws) => format!("NESTED WORKSPACE {} · ", ws.to_uppercase()),
        None => String::new(),
    };
    let reason = match &p.snap.lease {
        LeaseState::Active {
            reason: Some(r), ..
        }
        | LeaseState::Paused {
            reason: Some(r), ..
        } => r.clone(),
        _ => String::new(),
    };
    let st_name = match st {
        State::Stopped => "STOPPED",
        State::Active => "ACTIVE",
        State::Paused => "PAUSED",
    };
    let sub = if reason.is_empty() {
        format!("{scope_badge}COMPUTER-USE SESSION · {st_name}")
    } else {
        format!(
            "{scope_badge}COMPUTER-USE SESSION · {st_name} · {}",
            reason.chars().take(54).collect::<String>()
        )
    };
    header(pen, "AGENT", &sub);

    // ---- Detail A: session state diagram ----
    pen.title(124.0, 136.0, "DETAIL A — SESSION STATES");
    for (pos, name, s) in [
        (STOPPED, "STOPPED", State::Stopped),
        (ACTIVE, "ACTIVE", State::Active),
        (PAUSED, "PAUSED", State::Paused),
    ] {
        let cur = s == st;
        if cur {
            let r = NODE_R - 5.0;
            pen.hatch(
                pos.0 - r * 0.7,
                pos.1 - r * 0.7,
                r * 1.4,
                r * 1.4,
                6.0,
                ink.ink3,
                1.0,
            );
        }
        pen.fill_circle(pos.0, pos.1, NODE_R - 12.0, ink.paper);
        pen.circle(
            pos.0,
            pos.1,
            NODE_R,
            if cur { ink.hi } else { ink.ink },
            if cur { 2.0 } else { 1.2 },
        );
        if cur {
            pen.circle(pos.0, pos.1, NODE_R + 5.0, ink.hi, 0.8);
        }
        let c = if cur { ink.hi } else { ink.ink };
        pen.text(
            pos.0,
            pos.1 + 5.0,
            name,
            14.0,
            LETTER_BOLD,
            c,
            Align::Center,
        );
    }
    let arrow = |pen: &mut Pen<'_>, a: (f32, f32), b: (f32, f32), off: f32| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        let (ux, uy) = (dx / len, dy / len);
        let (nx, ny) = (-uy * off, ux * off);
        let s = (
            a.0 + ux * (NODE_R + 4.0) + nx,
            a.1 + uy * (NODE_R + 4.0) + ny,
        );
        let e = (
            b.0 - ux * (NODE_R + 4.0) + nx,
            b.1 - uy * (NODE_R + 4.0) + ny,
        );
        pen.draw_line(s.0, s.1, e.0, e.1, ink.ink, 1.1);
        pen.arrowhead(e.0, e.1, ux, uy, ink.ink);
    };
    arrow(pen, STOPPED, ACTIVE, -7.0);
    arrow(pen, ACTIVE, STOPPED, -7.0);
    arrow(pen, PAUSED, STOPPED, 0.0);
    arrow(pen, ACTIVE, PAUSED, 10.0);
    arrow(pen, PAUSED, ACTIVE, 10.0);
    let tlabel = |pen: &mut Pen<'_>, r: Rectangle, text: &str, enabled: bool, hit: Hit| {
        let hov = hover == Some(hit);
        pen.fill_rect(r.x, r.y, r.width, r.height, ink.paper);
        if enabled {
            pen.rect(
                r.x,
                r.y,
                r.width,
                r.height,
                ink.hi,
                if hov { 2.0 } else { 1.2 },
            );
            if hov {
                pen.hatch(r.x, r.y, r.width, r.height, 6.0, ink.ink3, 0.8);
            }
        } else {
            pen.dashed_rect(r.x, r.y, r.width, r.height, ink.ink3, 1.0);
        }
        let c = if enabled { ink.hi } else { ink.ink2 };
        pen.text(
            r.x + r.width / 2.0,
            r.y + 16.0,
            text,
            13.0,
            LETTER_BOLD,
            c,
            Align::Center,
        );
    };
    let can_start = st == State::Stopped
        || (is_host_panel && st == State::Active && p.start_target == SessionTargetMode::Nested);
    tlabel(pen, T_START, "START", can_start, Hit::Start);
    tlabel(pen, T_STOP_A, "STOP", st == State::Active, Hit::Stop);
    tlabel(pen, T_STOP_P, "STOP", st == State::Paused, Hit::Stop);
    tlabel(pen, T_PAUSE, "PAUSE", st == State::Active, Hit::Pause);
    tlabel(pen, T_RESUME, "RESUME", st == State::Paused, Hit::Resume);

    // ---- Session time line ----
    let (tx0, tx1, ty) = (150.0, 450.0, 420.0);
    pen.title(124.0, 394.0, "SESSION TIME");
    let (granted, expires) = match &p.snap.lease {
        LeaseState::Active {
            granted_at_ms,
            expires_at_ms,
            ..
        } => (Some(*granted_at_ms), *expires_at_ms),
        _ => (None, None),
    };
    match (st, granted, expires) {
        (State::Active, Some(g), Some(e)) if e > g => {
            let left = (e - now_ms()) / 1000;
            let frac = ((now_ms() - g) as f32 / (e - g) as f32).clamp(0.0, 1.0);
            pen.dim_h(
                tx0,
                tx1,
                ty + 10.0,
                ty + 20.0,
                &format!("{} TOTAL", mmss((e - g) / 1000)),
            );
            pen.hatch(tx0, ty + 22.0, (tx1 - tx0) * frac, 10.0, 5.0, ink.ink2, 1.0);
            pen.rect(tx0, ty + 22.0, tx1 - tx0, 10.0, ink.ink, 1.0);
            let nx = tx0 + (tx1 - tx0) * frac;
            pen.fill_poly(
                &[
                    (nx, ty + 34.0),
                    (nx - 6.0, ty + 46.0),
                    (nx + 6.0, ty + 46.0),
                ],
                ink.hi,
            );
            pen.fig(
                nx,
                ty + 60.0,
                format!("{} LEFT", mmss(left)),
                13.0,
                ink.hi,
                Align::Center,
            );
        }
        (State::Active, Some(_), None) => {
            pen.rect(tx0, ty + 22.0, tx1 - tx0, 10.0, ink.ink, 1.0);
            pen.fig(tx0, ty + 56.0, "NO TIME LIMIT", 13.0, ink.hi, Align::Left);
        }
        (State::Paused, _, _) => {
            let rem = p
                .snap
                .remaining_seconds
                .map(|s| mmss(s as i64))
                .unwrap_or_else(|| "NO LIMIT".into());
            pen.dashed_rect(tx0, ty + 22.0, tx1 - tx0, 10.0, ink.ink2, 1.0);
            pen.fig(
                tx0,
                ty + 56.0,
                format!("FROZEN · {rem} REMAINING"),
                13.0,
                ink.ink,
                Align::Left,
            );
        }
        _ => {
            pen.dashed_rect(tx0, ty + 22.0, tx1 - tx0, 10.0, ink.ink3, 1.0);
            pen.dim_label(
                tx0,
                ty + 56.0,
                "NO SESSION. PICK LENGTH & TARGET BELOW, THEN START.",
                11.5,
            );
        }
    }

    // ---- S1: session length rotary switch ----
    pen.title(124.0, 506.0, "S1 — SESSION LENGTH");
    pen.dim_label(124.0, 522.0, "USED BY START", 11.0);
    pen.line(124.0, SW_CY, SW_CX - 6.0, SW_CY, ink.ink, 1.2);
    pen.terminal(124.0, SW_CY, 3.0, ink.ink);
    let labels = ["15 MIN", "30 MIN", "60 MIN", "NO LIMIT"];
    let enabled = st == State::Stopped;
    for (i, lab) in labels.iter().enumerate() {
        let (x, y) = throw_pos(i);
        let act = i == p.duration;
        let hov = hover == Some(Hit::Duration(i));
        if act {
            pen.fill_circle(x, y, 5.0, ink.hi);
        } else {
            pen.terminal(x, y, 5.0, ink.ink);
        }
        pen.line(x + 6.0, y, x + 22.0, y, ink.ink2, 1.0);
        let c = if act {
            ink.hi
        } else if enabled {
            ink.ink
        } else {
            ink.ink2
        };
        pen.text(
            x + 28.0,
            y + 4.5,
            *lab,
            13.5,
            if hov { LETTER_BOLD } else { LETTER },
            c,
            Align::Left,
        );
    }
    let a = (-33.0 + p.duration as f32 * 22.0).to_radians();
    pen.line(
        SW_CX,
        SW_CY,
        SW_CX + (SW_R - 8.0) * a.cos(),
        SW_CY + (SW_R - 8.0) * a.sin(),
        ink.hi,
        2.6,
    );
    pen.terminal(SW_CX, SW_CY, 6.0, ink.ink);

    // ---- S2: start target selector (Host vs Nested) ----
    if is_host_panel {
        pen.title(332.0, 506.0, "S2 — START TARGET");
        pen.dim_label(332.0, 522.0, "ISOLATE OR FULL DESKTOP", 11.0);
        for (r, label, mode) in [
            (TARGET_HOST_BTN, "HOST DESKTOP", SessionTargetMode::Host),
            (
                TARGET_NESTED_BTN,
                "NEW NESTED NIRI",
                SessionTargetMode::Nested,
            ),
        ] {
            let sel = p.start_target == mode;
            let hov = hover == Some(Hit::StartTarget(mode));
            if sel {
                pen.fill_rect(r.x, r.y, r.width, r.height, ink.hi);
                pen.text(
                    r.x + r.width / 2.0,
                    r.y + 17.5,
                    label,
                    12.0,
                    LETTER_BOLD,
                    ink.paper,
                    Align::Center,
                );
            } else {
                if hov {
                    pen.hatch(r.x, r.y, r.width, r.height, 6.0, ink.ink3, 0.8);
                }
                pen.rect(r.x, r.y, r.width, r.height, ink.ink, 1.1);
                pen.text(
                    r.x + r.width / 2.0,
                    r.y + 17.5,
                    label,
                    12.0,
                    LETTER_BOLD,
                    ink.ink,
                    Align::Center,
                );
            }
        }
    }

    // ---- Detail B: capabilities ----
    pen.title(500.0, 136.0, "DETAIL B — CAPABILITIES");
    let caps = p.lease_caps();
    pen.dim_label(
        500.0,
        152.0,
        if caps.is_some() {
            "CLICK A SWITCH TO TOGGLE"
        } else {
            "AVAILABLE DURING A SESSION"
        },
        11.0,
    );
    for (i, (cap, name)) in Cap::ALL
        .iter()
        .zip([
            "SCREEN CAPTURE",
            "ACCESSIBILITY TREE",
            "INPUT",
            "VIRTUAL CAMERA",
            "MICROPHONE",
        ])
        .enumerate()
    {
        let y = cap_row(i);
        let closed = if caps.is_some() {
            p.caps[i].interpolate(0.0, 1.0, now)
        } else {
            0.0
        };
        if hover == Some(Hit::Cap(*cap)) {
            pen.hatch(500.0, y - 15.0, 300.0, 28.0, 8.0, ink.ink3, 0.8);
        }
        pen.spst(
            520.0,
            y,
            closed,
            name,
            if closed > 0.5 { "ON" } else { "OFF" },
        );
    }

    // ---- Detail C: voice and camera ----
    pen.title(500.0, 366.0, "DETAIL C — VOICE AND CAMERA");
    let voice_on = 1.0 - p.mute.interpolate(0.0, 1.0, now);
    if hover == Some(Hit::Mute) {
        pen.hatch(500.0, 380.0, 300.0, 30.0, 8.0, ink.ink3, 0.8);
    }
    let v = &p.snap.voice;
    let voice_badge = if v.live_mode {
        "HARNESS LIVE"
    } else if voice_on > 0.5 {
        "ON"
    } else {
        "MUTED"
    };
    pen.spst(520.0, 396.0, voice_on, "VOICE", voice_badge);
    let cam = if p.snap.virtual_camera.running {
        1.0
    } else {
        0.0
    };
    if hover == Some(Hit::Camera) {
        pen.hatch(500.0, 414.0, 300.0, 30.0, 8.0, ink.ink3, 0.8);
    }
    pen.spst(
        520.0,
        430.0,
        cam,
        "CAMERA FEED",
        if cam > 0.5 { "ON" } else { "OFF" },
    );
    let activity = if v.live_mode {
        "HARNESS LIVE VOICE"
    } else if v.listening {
        "LISTENING (MIC)"
    } else if v.speaking {
        "SPEAKING"
    } else {
        "IDLE"
    };
    pen.fig(
        500.0,
        466.0,
        format!("{activity} · QUEUE {}", v.queue_depth),
        12.0,
        ink.ink2,
        Align::Left,
    );
    if let Some(u) = v.recent_utterances.first() {
        let line: String = u.text.chars().take(50).collect();
        pen.text(
            500.0,
            486.0,
            format!("“{line}”"),
            13.0,
            LETTER,
            ink.ink,
            Align::Left,
        );
    }
    if let Some(dev) = &p.snap.virtual_camera.device {
        pen.fig(500.0, 506.0, dev.clone(), 11.0, ink.ink2, Align::Left);
    }

    // ---- Detail D: active nested workspaces (on Host sheet) ----
    if is_host_panel && !p.snap.nested_workspaces.is_empty() {
        pen.title(500.0, 534.0, "DETAIL D — NESTED WORKSPACES");
        for (i, ws) in p.snap.nested_workspaces.iter().take(4).enumerate() {
            let ry = 548.0 + i as f32 * 24.0;
            let rem = ws
                .remaining_seconds
                .map(|r| mmss(r as i64))
                .unwrap_or_else(|| "∞".into());
            let tag = match ws.label.as_deref() {
                Some(l) if !l.is_empty() => {
                    format!(
                        "{} ({}) · {} · {rem}",
                        ws.session_id.to_uppercase(),
                        l,
                        ws.lease_status.to_uppercase()
                    )
                }
                _ => format!(
                    "{} · {} · {rem}",
                    ws.session_id.to_uppercase(),
                    ws.lease_status.to_uppercase()
                ),
            };
            pen.fig(
                500.0,
                ry + 14.0,
                tag.chars().take(34).collect::<String>(),
                11.5,
                ink.ink,
                Align::Left,
            );
            let hov = hover == Some(Hit::StopNested(i));
            if hov {
                pen.hatch(738.0, ry, 62.0, 20.0, 5.0, ink.ink3, 0.8);
            }
            pen.rect(738.0, ry, 62.0, 20.0, ink.hi, 1.1);
            pen.text(
                769.0,
                ry + 14.5,
                "CLOSE",
                11.0,
                LETTER_BOLD,
                ink.hi,
                Align::Center,
            );
        }
    }

    // ---- Right column: change request, then audit log ----
    let mut top = 40.0;
    if let Some(req) = p.snap.pending_approvals.first() {
        let (x, y, w, h) = (830.0, 40.0, 340.0, 196.0);
        pen.fill_rect(x, y, w, h, ink.paper);
        pen.rect(x, y, w, h, ink.hi, 1.8);
        pen.rect(x + 4.0, y + 4.0, w - 8.0, h - 8.0, ink.hi, 0.8);
        pen.text(
            x + 14.0,
            y + 26.0,
            "CHANGE REQUEST",
            18.0,
            LETTER_BOLD,
            ink.hi,
            Align::Left,
        );
        let left = (req.expires_at_ms - now_ms()) / 1000;
        pen.fig(
            x + w - 14.0,
            y + 26.0,
            format!("EXPIRES {}", mmss(left)),
            11.0,
            ink.hi,
            Align::Right,
        );
        for (i, l) in wrap(&req.reason, 46).iter().take(3).enumerate() {
            pen.text(
                x + 14.0,
                y + 52.0 + i as f32 * 18.0,
                l.clone(),
                14.0,
                LETTER,
                ink.ink,
                Align::Left,
            );
        }
        let mut want = Vec::new();
        if req.capabilities.allow_capture {
            want.push("CAP");
        }
        if req.capabilities.allow_atspi {
            want.push("A11Y");
        }
        if req.capabilities.allow_input {
            want.push("INPUT");
        }
        if req.capabilities.allow_virtual_camera {
            want.push("CAM");
        }
        if req.capabilities.allow_microphone {
            want.push("MIC");
        }
        let dur = req
            .duration_secs
            .map(|s| mmss(s as i64))
            .unwrap_or_else(|| "NO LIMIT".into());
        let pref_label = match req.preferred_target {
            SessionTargetMode::Host => "PREF HOST",
            SessionTargetMode::Nested => "PREF NESTED",
        };
        pen.fig(
            x + 14.0,
            y + 116.0,
            format!("{pref_label} · {} · {dur}", want.join("+")),
            11.0,
            ink.ink2,
            Align::Left,
        );
        if p.snap.pending_approvals.len() > 1 {
            pen.fig(
                x + 14.0,
                y + 134.0,
                format!("+{} MORE WAITING", p.snap.pending_approvals.len() - 1),
                11.0,
                ink.ink2,
                Align::Left,
            );
        }

        if is_host_panel {
            for (r, text, strong, hit) in [
                (
                    APPROVE_NESTED,
                    "NESTED",
                    req.preferred_target == SessionTargetMode::Nested,
                    Hit::Approve(req.id, Some(SessionTargetMode::Nested)),
                ),
                (
                    APPROVE_HOST,
                    "HOST",
                    req.preferred_target == SessionTargetMode::Host,
                    Hit::Approve(req.id, Some(SessionTargetMode::Host)),
                ),
                (DENY_THREE, "DENY", false, Hit::Approve(req.id, None)),
            ] {
                let hov = hover == Some(hit);
                if strong {
                    pen.fill_rect(
                        r.x,
                        r.y,
                        r.width,
                        r.height,
                        if hov { ink.ink } else { ink.hi },
                    );
                    pen.text(
                        r.x + r.width / 2.0,
                        r.y + 20.0,
                        text,
                        14.0,
                        LETTER_BOLD,
                        ink.paper,
                        Align::Center,
                    );
                } else {
                    if hov {
                        pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.9);
                    }
                    pen.rect(r.x, r.y, r.width, r.height, ink.ink, 1.3);
                    pen.text(
                        r.x + r.width / 2.0,
                        r.y + 20.0,
                        text,
                        14.0,
                        LETTER_BOLD,
                        ink.ink,
                        Align::Center,
                    );
                }
            }
        } else {
            for (r, text, strong, hit) in [
                (
                    APPROVE_TWO,
                    "APPROVE",
                    true,
                    Hit::Approve(req.id, Some(SessionTargetMode::Nested)),
                ),
                (DENY_TWO, "DENY", false, Hit::Approve(req.id, None)),
            ] {
                let hov = hover == Some(hit);
                if strong {
                    pen.fill_rect(
                        r.x,
                        r.y,
                        r.width,
                        r.height,
                        if hov { ink.ink } else { ink.hi },
                    );
                    pen.text(
                        r.x + r.width / 2.0,
                        r.y + 20.0,
                        text,
                        15.0,
                        LETTER_BOLD,
                        ink.paper,
                        Align::Center,
                    );
                } else {
                    if hov {
                        pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.9);
                    }
                    pen.rect(r.x, r.y, r.width, r.height, ink.ink, 1.3);
                    pen.text(
                        r.x + r.width / 2.0,
                        r.y + 20.0,
                        text,
                        15.0,
                        LETTER_BOLD,
                        ink.ink,
                        Align::Center,
                    );
                }
            }
        }
        top = 256.0;
    }

    let (x, w) = (830.0, 340.0);
    let cols = [0.0, 50.0, 120.0, 270.0];
    let max_rows = (((620.0 - top - 24.0) / 22.0) as usize).max(1);
    let entries: Vec<_> = p.snap.audit_log.iter().rev().take(max_rows).collect();
    let rows = entries.len().max(1);
    let h = 24.0 + rows as f32 * 22.0;
    pen.draw_rect(x, top, w, h, ink.ink, 1.2);
    pen.line(x, top + 24.0, x + w, top + 24.0, ink.ink, 1.0);
    for c in &cols[1..] {
        pen.line(x + c, top, x + c, top + h, ink.ink, 1.0);
    }
    for (c, t) in cols.iter().zip(["SEQ", "TIME", "TOOL", "RESULT"]) {
        pen.title(x + c + 6.0, top + 17.0, t);
    }
    if entries.is_empty() {
        pen.dim_label(x + 6.0, top + 41.0, "NO ACTIVITY YET", 12.0);
    }
    for (i, e) in entries.iter().enumerate() {
        let y = top + 24.0 + i as f32 * 22.0;
        if i > 0 {
            pen.line(x, y, x + w, y, ink.ink3, 1.0);
        }
        let (res, bad) = match e.outcome {
            AuditOutcome::Allowed => ("OK", false),
            AuditOutcome::Paused => ("PAUSED", true),
            AuditOutcome::Denied => ("DENIED", true),
            AuditOutcome::BlockedGeometry => ("BLOCKED", true),
            AuditOutcome::Error => ("ERROR", true),
        };
        let c = if bad { ink.hi } else { ink.ink };
        let time = jiff::Timestamp::from_millisecond(e.timestamp_ms)
            .map(|t| {
                t.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default();
        pen.text(
            x + 6.0,
            y + 16.0,
            format!("{}", e.seq),
            11.0,
            FIG,
            c,
            Align::Left,
        );
        pen.text(x + cols[1] + 6.0, y + 16.0, time, 11.0, FIG, c, Align::Left);
        let tool: String = e.tool.chars().take(22).collect();
        pen.text(
            x + cols[2] + 6.0,
            y + 16.0,
            tool.to_uppercase(),
            12.0,
            LETTER,
            c,
            Align::Left,
        );
        pen.text(
            x + cols[3] + 6.0,
            y + 16.0,
            res,
            12.0,
            LETTER,
            c,
            Align::Left,
        );
    }
    pen.title(
        x,
        top + h + 18.0,
        "REVISIONS — AGENT ACTIVITY, NEWEST FIRST",
    );

    notes(
        pen,
        &[
            "THE AGENT CANNOT CLICK THIS WINDOW OR THE PILL.",
            "NESTED APPROVALS LAUNCH A SEPARATE NIRI WORKSPACE WITH ITS OWN PILL.",
        ],
    );
}

fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}
