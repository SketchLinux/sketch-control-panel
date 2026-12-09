//! Sheet 3: Backup. The off-site pipeline as a flow diagram, its runs as a
//! revision table, and local ZFS snapshots as tick axes per dataset; then
//! forms to change retention, write the USB key stick and add a target.

mod add;
mod keep;
pub mod ui;
mod usbkey;
mod widgets;

use iced::Rectangle;

use super::{header, notes, table};
use crate::app::{Hit, Panel};
use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};
use crate::sources::backup::{Run, now_us};
use ui::{Act, View};

const RUN_NOW: Rectangle = Rectangle {
    x: 124.0,
    y: 350.0,
    width: 150.0,
    height: 30.0,
};

/// Target selector tabs, shown when there is more than one target.
fn tab(i: usize) -> Rectangle {
    super::rect(124.0 + i as f32 * 134.0, 146.0, 126.0, 26.0)
}

const MAX_TABS: usize = 5;

/// The view selector in the header.
fn view_tab(i: usize) -> Rectangle {
    super::rect(476.0 + i as f32 * 82.0, 50.0, 78.0, 26.0)
}

pub fn regions(p: &Panel) -> Vec<(Rectangle, Hit)> {
    let Some(b) = &p.backup else {
        return Vec::new();
    };
    let mut v: Vec<(Rectangle, Hit)> = View::ALL
        .iter()
        .enumerate()
        .map(|(i, w)| (view_tab(i), Hit::BackupUi(Act::View(*w))))
        .collect();
    match p.backup_ui.view {
        View::Overview => {
            if !b.jobs.is_empty() {
                v.push((RUN_NOW, Hit::BackupRun(p.backup_sel.min(b.jobs.len() - 1))));
            }
            if b.jobs.len() > 1 {
                v.extend((0..b.jobs.len().min(MAX_TABS)).map(|i| (tab(i), Hit::BackupTarget(i))));
            }
        }
        View::Keep => v.extend(keep::regions(p, b)),
        View::UsbKey => v.extend(usbkey::regions(p, b)),
        View::Add => v.extend(add::regions(p, b)),
    }
    v
}

fn view_tabs(pen: &mut Pen<'_>, current: View, hover: Option<Hit>) {
    let ink = pen.ink;
    for (i, w) in View::ALL.iter().enumerate() {
        let r = view_tab(i);
        let act = *w == current;
        if hover == Some(Hit::BackupUi(Act::View(*w))) && !act {
            pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.8);
        }
        pen.rect(
            r.x,
            r.y,
            r.width,
            r.height,
            if act { ink.hi } else { ink.ink },
            if act { 1.8 } else { 1.0 },
        );
        pen.text(
            r.x + r.width / 2.0,
            r.y + 18.0,
            w.label(),
            12.5,
            LETTER_BOLD,
            if act { ink.hi } else { ink.ink },
            Align::Center,
        );
    }
}

pub fn local(us: u64, fmt: &str) -> String {
    jiff::Timestamp::from_microsecond(us as i64)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime(fmt)
                .to_string()
        })
        .unwrap_or_default()
}

pub fn span(secs: i64) -> String {
    let s = secs.unsigned_abs();
    let (d, h, m) = (s / 86_400, (s % 86_400) / 3600, (s % 3600) / 60);
    if d > 0 {
        format!("{d} D {h} H")
    } else if h > 0 {
        format!("{h} H {m} MIN")
    } else {
        format!("{m} MIN")
    }
}

fn describe(r: &Run) -> (String, &'static str) {
    match r.ok {
        Some(true) => (
            r.added
                .as_ref()
                .map(|a| format!("+{a}"))
                .unwrap_or_else(|| "completed".into()),
            "✓",
        ),
        Some(false) => ("failed".into(), "!"),
        None => ("running".into(), "…"),
    }
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>) {
    let ink = pen.ink;
    let Some(b) = &p.backup else {
        header(pen, "BACKUP", "READING SYSTEMD AND SNAPSHOTS…");
        return;
    };
    header(
        pen,
        "BACKUP",
        &format!(
            "OFF-SITE TARGETS {} · LOCAL DATASETS {}",
            b.jobs.len(),
            b.datasets.len()
        ),
    );
    let view = p.backup_ui.view;
    view_tabs(pen, view, hover);
    match view {
        View::Overview => {}
        View::Keep => {
            keep::draw(pen, p, b, hover);
            notes(
                pen,
                &[
                    "WRITE CHANGES hosts/<host>/panel.nix ONLY.",
                    "REBUILD RUNS nixos-rebuild switch; POLKIT ASKS FIRST.",
                ],
            );
            return;
        }
        View::UsbKey => {
            usbkey::draw(pen, p, b, hover);
            notes(
                pen,
                &[
                    "THE PASSPHRASE GOES TO THE HELPER ON STANDARD INPUT.",
                    "NOTHING IS ERASED WITHOUT YOUR CONFIRMATION.",
                ],
            );
            return;
        }
        View::Add => {
            add::draw(pen, p, b, hover);
            notes(
                pen,
                &[
                    "SECRETS GO TO /persist/secrets, MODE 600.",
                    "POLKIT ASKS FOR YOUR PASSWORD ONCE FOR THESE STEPS.",
                ],
            );
            return;
        }
    }
    let now = now_us();

    // ---- Detail A: off-site pipeline of the selected target ----
    let sel = p.backup_sel.min(b.jobs.len().saturating_sub(1));
    match b.jobs.get(sel) {
        None => {
            pen.title(124.0, 136.0, "DETAIL A — OFF-SITE");
            pen.dim_label(
                124.0,
                160.0,
                "NO BACKUP TARGETS. ADD ONE ON ADD TARGET.",
                12.0,
            );
        }
        Some(j) => {
            pen.title(
                124.0,
                136.0,
                format!("DETAIL A — OFF-SITE PIPELINE · {}", j.unit),
            );
            if b.jobs.len() > 1 {
                for (i, other) in b.jobs.iter().take(MAX_TABS).enumerate() {
                    let r = tab(i);
                    let act = i == sel;
                    let hov = hover == Some(Hit::BackupTarget(i));
                    let bad = other.result != "success" && !other.result.is_empty();
                    if hov && !act {
                        pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.8);
                    }
                    pen.rect(
                        r.x,
                        r.y,
                        r.width,
                        r.height,
                        if act { ink.hi } else { ink.ink },
                        if act { 1.8 } else { 1.0 },
                    );
                    let label: String = other.name.to_uppercase().chars().take(16).collect();
                    let c = if act || bad { ink.hi } else { ink.ink };
                    pen.text(
                        r.x + r.width / 2.0,
                        r.y + 18.0,
                        label,
                        13.0,
                        LETTER_BOLD,
                        c,
                        Align::Center,
                    );
                }
            }
            let running = j.active == "active" || j.active == "activating";
            let (src, src_note) = match j.source.as_str() {
                "zfs" => ("ZFS SNAPSHOT", "FROZEN VIEW"),
                "paths" => ("LIVE FILES", "READ AS THEY ARE"),
                _ => ("SOURCE", "NOT DESCRIBED BY THE MODULE"),
            };
            let remote = j.remote.to_uppercase();
            let boxes = [(124.0, src), (318.0, "RESTIC"), (512.0, remote.as_str())];
            let by = 184.0;
            for (i, (x, label)) in boxes.iter().enumerate() {
                let c = if running { ink.hi } else { ink.ink };
                pen.draw_rect(*x, by, 150.0, 52.0, c, if running { 1.8 } else { 1.3 });
                let short: String = label.chars().take(18).collect();
                pen.text(
                    x + 75.0,
                    by + 32.0,
                    short,
                    15.0,
                    LETTER_BOLD,
                    c,
                    Align::Center,
                );
                if i < 2 {
                    pen.draw_line(x + 150.0, by + 26.0, x + 194.0, by + 26.0, c, 1.2);
                    pen.arrowhead(x + 194.0, by + 26.0, 1.0, 0.0, c);
                }
            }
            pen.dim_label(124.0, by + 68.0, src_note, 10.5);
            pen.dim_label(318.0, by + 68.0, "ENCRYPTED, DEDUPLICATED", 10.5);
            let preset = if j.preset.is_empty() || j.preset == "generic" {
                "REMOTE REPOSITORY".to_owned()
            } else {
                format!("PRESET {}", j.preset.to_uppercase())
            };
            pen.dim_label(512.0, by + 68.0, preset, 10.5);

            let last = j.runs.iter().find(|r| r.ok.is_some());
            let state_line = if running {
                let since = j
                    .runs
                    .first()
                    .map(|r| span(((now.saturating_sub(r.started_us)) / 1_000_000) as i64))
                    .unwrap_or_default();
                (format!("RUNNING · {since}"), ink.hi)
            } else if j.result != "success" && !j.result.is_empty() {
                (format!("LAST RESULT {}", j.result.to_uppercase()), ink.hi)
            } else {
                match last {
                    Some(r) => (
                        format!(
                            "LAST RUN {} AGO · {}",
                            span(
                                ((now.saturating_sub(r.ended_us.unwrap_or(r.started_us)))
                                    / 1_000_000) as i64
                            ),
                            describe(r).0.to_uppercase()
                        ),
                        ink.ink,
                    ),
                    None => ("NO RUNS IN THE LAST 90 DAYS".into(), ink.ink2),
                }
            };
            pen.text(
                124.0,
                294.0,
                state_line.0,
                16.0,
                LETTER_BOLD,
                state_line.1,
                Align::Left,
            );
            if j.next_us > 0 {
                pen.fig(
                    124.0,
                    318.0,
                    format!(
                        "NEXT {} · IN {}",
                        local(j.next_us, "%a %m-%d %H:%M"),
                        span(((j.next_us.saturating_sub(now)) / 1_000_000) as i64)
                    ),
                    12.0,
                    ink.ink2,
                    Align::Left,
                );
            }
            let hov = hover == Some(Hit::BackupRun(sel));
            let r = RUN_NOW;
            if running {
                pen.dashed_rect(r.x, r.y, r.width, r.height, ink.ink2, 1.2);
                pen.text(
                    r.x + r.width / 2.0,
                    r.y + 20.0,
                    "IN PROGRESS",
                    14.0,
                    LETTER_BOLD,
                    ink.ink2,
                    Align::Center,
                );
            } else {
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
                    "RUN NOW",
                    14.0,
                    LETTER_BOLD,
                    ink.paper,
                    Align::Center,
                );
            }

            // ---- Revisions ----
            let mut rows = Vec::new();
            if j.next_us > 0 {
                rows.push(vec![
                    "—".into(),
                    local(j.next_us, "%m-%d %H:%M"),
                    "next scheduled run".into(),
                    String::new(),
                ]);
            }
            let total = j.runs.len();
            for (i, r) in j.runs.iter().enumerate() {
                let (d, mark) = describe(r);
                rows.push(vec![
                    format!("R{}", total - i),
                    local(r.started_us, "%m-%d %H:%M"),
                    d,
                    mark.into(),
                ]);
            }
            let hi_row = j
                .runs
                .iter()
                .position(|r| r.ok == Some(false))
                .map(|i| i + usize::from(j.next_us > 0));
            let h = table(
                pen,
                830.0,
                40.0,
                340.0,
                &[0.0, 46.0, 150.0, 306.0],
                &["REV", "DATE", "DESCRIPTION", "✓"],
                &rows,
                24.0,
                hi_row,
            );
            pen.title(
                830.0,
                40.0 + h + 18.0,
                format!("REVISIONS — {}, NEWEST FIRST", j.name.to_uppercase()),
            );
        }
    }

    // ---- Detail B: local snapshots ----
    pen.title(124.0, 420.0, "DETAIL B — LOCAL SNAPSHOTS, LAST 24 H");
    if b.datasets.is_empty() {
        pen.dim_label(
            124.0,
            444.0,
            "NO ZFS SNAPSHOTS VISIBLE ON THIS SYSTEM",
            12.0,
        );
    }
    let now_s = (now / 1_000_000) as i64;
    for (i, d) in b.datasets.iter().take(3).enumerate() {
        let y = 470.0 + i as f32 * 56.0;
        let (x0, x1) = (230.0, 780.0);
        pen.text(
            124.0,
            y + 4.0,
            d.mountpoint.clone(),
            14.0,
            LETTER_BOLD,
            ink.ink,
            Align::Left,
        );
        pen.draw_line(x0, y, x1, y, ink.ink, 1.2);
        for h in 0..=24 {
            let x = x0 + h as f32 * (x1 - x0) / 24.0;
            pen.line(
                x,
                y,
                x,
                y + if h % 6 == 0 { 8.0 } else { 4.0 },
                ink.ink2,
                0.9,
            );
        }
        let recent: Vec<i64> = d
            .snaps
            .iter()
            .copied()
            .filter(|t| now_s - t < 86_400)
            .collect();
        for t in &recent {
            let x = x1 - ((now_s - t) as f32 / 86_400.0) * (x1 - x0);
            pen.line(x, y - 10.0, x, y, ink.ink, 1.0);
        }
        if let Some(t) = recent.last() {
            let x = x1 - ((now_s - t) as f32 / 86_400.0) * (x1 - x0);
            pen.line(x, y - 14.0, x, y, ink.hi, 2.0);
        }
        let oldest = d
            .snaps
            .first()
            .map(|t| span(now_s - t))
            .unwrap_or_else(|| "—".into());
        pen.fig(
            x0,
            y + 22.0,
            format!(
                "{} IN 24 H · {} KEPT · OLDEST {} · {} MANUAL",
                recent.len(),
                d.snaps.len(),
                oldest,
                d.manual
            ),
            10.5,
            ink.ink2,
            Align::Left,
        );
        if i == 0 {
            pen.fig(x0, y - 16.0, "−24 H", 10.0, ink.ink2, Align::Left);
            pen.fig(x1, y - 16.0, "NOW", 10.0, ink.ink2, Align::Right);
        }
    }
    if let Some(e) = &b.error {
        pen.text(
            830.0,
            620.0,
            format!("SYSTEMD: {e}"),
            12.0,
            LETTER,
            ink.hi,
            Align::Left,
        );
    }

    notes(
        pen,
        &[
            "RUN NOW STARTS THE UNIT; POLKIT DECIDES.",
            "HISTORY: JOURNAL, 90 DAYS. SNAPSHOTS: .zfs/snapshot.",
        ],
    );
}
