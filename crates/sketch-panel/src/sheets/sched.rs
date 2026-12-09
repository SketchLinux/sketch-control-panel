//! Sheet 5: Scheduler. The schedulers scx_loader offers as a terminal strip,
//! the mode as a rotary switch, loader state and per-mode flags as tables.

use iced::Rectangle;

use super::{header, notes, rect, rotary, table};
use crate::app::{Hit, Panel};
use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};
use crate::sources::sched::{MODES, describe};

const COLS: usize = 7;

fn terminal(i: usize) -> Rectangle {
    let (r, c) = (i / COLS, i % COLS);
    rect(124.0 + c as f32 * 96.0, 156.0 + r as f32 * 70.0, 88.0, 56.0)
}

const RESTORE: Rectangle = Rectangle {
    x: 830.0,
    y: 300.0,
    width: 165.0,
    height: 30.0,
};
const STOP: Rectangle = Rectangle {
    x: 1005.0,
    y: 300.0,
    width: 165.0,
    height: 30.0,
};
const SW: (f32, f32, f32) = (160.0, 500.0, 72.0);

pub fn regions(p: &Panel) -> Vec<(Rectangle, Hit)> {
    let Some(s) = &p.sched else { return Vec::new() };
    let mut v: Vec<(Rectangle, Hit)> = (0..s.supported.len().min(21))
        .map(|i| (terminal(i), Hit::SchedPick(i)))
        .collect();
    if s.current.is_some() {
        for i in 0..MODES.len() {
            let (x, y) = rotary::throw(SW, MODES.len(), i);
            v.push((
                rect(x - 8.0, y - 12.0, 140.0, 24.0),
                Hit::SchedMode(i as u32),
            ));
        }
    }
    v.push((RESTORE, Hit::SchedRestore));
    v.push((STOP, Hit::SchedStop));
    v
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>) {
    let ink = pen.ink;
    let Some(s) = &p.sched else {
        header(pen, "SCHEDULER", "READING SCX_LOADER…");
        return;
    };
    let running = s.current.clone().unwrap_or_else(|| "NONE (EEVDF)".into());
    header(
        pen,
        "SCHEDULER",
        &format!(
            "SCHED_EXT · KERNEL {} · RUNNING {}",
            s.kernel_state.to_uppercase(),
            running
        ),
    );
    if !s.reachable {
        pen.text(
            124.0,
            170.0,
            "SCX_LOADER IS NOT REACHABLE ON THE SYSTEM BUS",
            16.0,
            LETTER_BOLD,
            ink.hi,
            Align::Left,
        );
        pen.dim_label(
            124.0,
            192.0,
            "ENABLE services.scx-loader, OR CHECK THAT THE SERVICE IS RUNNING.",
            13.0,
        );
        return;
    }

    // ---- Detail A: terminal strip ----
    pen.title(
        124.0,
        136.0,
        "DETAIL A — TERMINAL STRIP, ONE SCHEDULER PER TERMINAL",
    );
    let rows = s.supported.len().div_ceil(COLS).clamp(1, 3);
    // One bus per row, in the gap above it, so drops never cross a terminal.
    for row in 0..rows {
        let y = terminal(row * COLS).y - 8.0;
        pen.draw_line(124.0, y, 124.0 + 7.0 * 96.0 - 8.0, y, ink.ink, 1.4);
        pen.dim_label(124.0 + 7.0 * 96.0, y + 4.0, "BUS", 10.0);
    }
    for (i, name) in s.supported.iter().take(21).enumerate() {
        let r = terminal(i);
        let act = s.current.as_deref() == Some(name.as_str());
        let hov = hover == Some(Hit::SchedPick(i));
        if act {
            pen.line(
                r.x + r.width / 2.0,
                r.y - 8.0,
                r.x + r.width / 2.0,
                r.y,
                ink.hi,
                2.0,
            );
            pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.9);
        } else {
            pen.dashed(
                r.x + r.width / 2.0,
                r.y - 8.0,
                r.x + r.width / 2.0,
                r.y,
                ink.ink3,
                0.8,
            );
        }
        if hov && !act {
            pen.hatch(r.x, r.y, r.width, r.height, 9.0, ink.ink3, 0.8);
        }
        pen.fill_rect(r.x + 4.0, r.y + 18.0, r.width - 8.0, 20.0, ink.paper);
        pen.rect(
            r.x,
            r.y,
            r.width,
            r.height,
            if act { ink.hi } else { ink.ink },
            if act { 2.0 } else { 1.1 },
        );
        pen.terminal(
            r.x + r.width / 2.0,
            r.y,
            3.0,
            if act { ink.hi } else { ink.ink },
        );
        pen.fig(
            r.x + 5.0,
            r.y + 13.0,
            format!("T{}", i + 1),
            10.0,
            ink.ink2,
            Align::Left,
        );
        let short = name.trim_start_matches("scx_").to_uppercase();
        pen.text(
            r.x + r.width / 2.0,
            r.y + 34.0,
            short,
            15.0,
            LETTER_BOLD,
            if act { ink.hi } else { ink.ink },
            Align::Center,
        );
        if name == &s.default {
            pen.dim_label(r.x + r.width / 2.0 - 18.0, r.y + 50.0, "DEFAULT", 9.5);
        }
    }
    let info_y = 156.0 + rows as f32 * 70.0 + 14.0;
    let shown = match hover {
        Some(Hit::SchedPick(i)) => s.supported.get(i).cloned(),
        _ => s.current.clone(),
    };
    if let Some(n) = shown {
        pen.text(
            124.0,
            info_y,
            format!("{n} — {}", describe(&n)),
            14.0,
            LETTER,
            ink.ink,
            Align::Left,
        );
    }
    pen.dim_label(
        124.0,
        info_y + 18.0,
        "CLICK A TERMINAL TO SWITCH; THE CURRENT MODE IS KEPT.",
        11.0,
    );

    // ---- S1: mode switch ----
    pen.title(124.0, 410.0, "S1 — MODE");
    pen.dim_label(
        124.0,
        426.0,
        if s.current.is_some() {
            "APPLIES TO THE RUNNING SCHEDULER"
        } else {
            "START A SCHEDULER FIRST"
        },
        11.0,
    );
    let labels: Vec<String> = MODES.iter().map(|m| (*m).to_owned()).collect();
    let hov = match hover {
        Some(Hit::SchedMode(m)) => Some(m as usize),
        _ => None,
    };
    rotary::draw(pen, SW, &labels, s.mode as usize, hov, s.current.is_some());

    // ---- Per-mode flags ----
    pen.title(500.0, 410.0, "TABLE 2 — FLAGS PER MODE");
    let rows: Vec<Vec<String>> = s
        .mode_args
        .iter()
        .map(|(m, args)| {
            vec![
                MODES.get(*m as usize).copied().unwrap_or("?").to_owned(),
                args.join(" "),
            ]
        })
        .collect();
    if rows.is_empty() {
        pen.dim_label(500.0, 434.0, "NO MODE FLAGS REPORTED", 12.0);
    } else {
        let hi_row = s.mode_args.iter().position(|(m, _)| *m == s.mode);
        table(
            pen,
            500.0,
            420.0,
            300.0,
            &[0.0, 92.0],
            &["MODE", "FLAGS"],
            &rows,
            22.0,
            hi_row,
        );
    }

    // ---- Right column: loader state ----
    let rows = vec![
        vec!["RUNNING".into(), running.clone()],
        vec![
            "MODE".into(),
            if s.current.is_some() {
                MODES.get(s.mode as usize).copied().unwrap_or("?").into()
            } else {
                "—".into()
            },
        ],
        vec![
            "ARGUMENTS".into(),
            if s.args.is_empty() {
                "—".into()
            } else {
                s.args.join(" ")
            },
        ],
        vec![
            "DEFAULT".into(),
            format!(
                "{} · {}",
                s.default,
                MODES.get(s.default_mode as usize).copied().unwrap_or("?")
            ),
        ],
        vec![
            "KERNEL".into(),
            format!(
                "{} · {}",
                s.kernel_state,
                s.kernel_ops.clone().unwrap_or_else(|| "no ops".into())
            ),
        ],
    ];
    let h = table(
        pen,
        830.0,
        40.0,
        340.0,
        &[0.0, 92.0],
        &["ITEM", "VALUE"],
        &rows,
        25.0,
        None,
    );
    pen.title(830.0, 40.0 + h + 18.0, "TABLE 1 — LOADER STATE");
    for (r, text, hit) in [
        (RESTORE, "RESTORE DEFAULT", Hit::SchedRestore),
        (STOP, "STOP · USE EEVDF", Hit::SchedStop),
    ] {
        let hov = hover == Some(hit);
        if hov {
            pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.9);
        }
        pen.rect(
            r.x,
            r.y,
            r.width,
            r.height,
            if hit == Hit::SchedStop {
                ink.hi
            } else {
                ink.ink
            },
            1.3,
        );
        pen.text(
            r.x + r.width / 2.0,
            r.y + 20.0,
            text,
            14.0,
            LETTER_BOLD,
            if hit == Hit::SchedStop {
                ink.hi
            } else {
                ink.ink
            },
            Align::Center,
        );
    }

    notes(
        pen,
        &[
            "SWITCHING ASKS POLKIT (org.scx.loader.manage-schedulers).",
            "THE NIXOS DEFAULT RETURNS AT BOOT.",
        ],
    );
}
