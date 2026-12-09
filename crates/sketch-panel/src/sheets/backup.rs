//! Sheet 3: Backup. The off-site pipeline as a flow diagram, its runs as a
//! revision table, and local ZFS snapshots as tick axes per dataset.

use iced::Rectangle;

use super::{header, notes, table};
use crate::app::{Hit, Panel};
use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};
use crate::sources::backup::{Run, now_us};

const RUN_NOW: Rectangle = Rectangle {
    x: 124.0,
    y: 330.0,
    width: 150.0,
    height: 30.0,
};

pub fn regions(p: &Panel) -> Vec<(Rectangle, Hit)> {
    match &p.backup {
        Some(b) if !b.jobs.is_empty() => vec![(RUN_NOW, Hit::BackupRun(0))],
        _ => Vec::new(),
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
            "OFF-SITE JOBS {} · LOCAL DATASETS {}",
            b.jobs.len(),
            b.datasets.len()
        ),
    );
    let now = now_us();

    // ---- Detail A: off-site pipeline ----
    match b.jobs.first() {
        None => {
            pen.title(124.0, 136.0, "DETAIL A — OFF-SITE");
            pen.dim_label(
                124.0,
                160.0,
                "NO restic-backups-*.service UNITS FOUND",
                12.0,
            );
        }
        Some(j) => {
            let remote = j
                .unit
                .trim_start_matches("restic-backups-")
                .trim_end_matches(".service")
                .to_uppercase();
            pen.title(
                124.0,
                136.0,
                format!("DETAIL A — OFF-SITE PIPELINE · {}", j.unit),
            );
            let running = j.active == "active" || j.active == "activating";
            let boxes = [
                (124.0, "ZFS SNAPSHOT"),
                (318.0, "RESTIC"),
                (512.0, remote.as_str()),
            ];
            for (i, (x, label)) in boxes.iter().enumerate() {
                let c = if running { ink.hi } else { ink.ink };
                pen.draw_rect(*x, 160.0, 150.0, 52.0, c, if running { 1.8 } else { 1.3 });
                pen.text(x + 75.0, 192.0, *label, 15.0, LETTER_BOLD, c, Align::Center);
                if i < 2 {
                    pen.draw_line(x + 150.0, 186.0, x + 194.0, 186.0, c, 1.2);
                    pen.arrowhead(x + 194.0, 186.0, 1.0, 0.0, c);
                }
            }
            pen.dim_label(124.0, 228.0, "FROZEN VIEW", 10.5);
            pen.dim_label(318.0, 228.0, "ENCRYPTED, DEDUPLICATED", 10.5);
            pen.dim_label(512.0, 228.0, "REMOTE REPOSITORY", 10.5);

            let last = j.runs.iter().find(|r| r.ok.is_some());
            let state_line = if running {
                let since = j
                    .runs
                    .first()
                    .map(|r| span(((now - r.started_us) / 1_000_000) as i64))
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
                272.0,
                state_line.0,
                16.0,
                LETTER_BOLD,
                state_line.1,
                Align::Left,
            );
            if j.next_us > 0 {
                pen.fig(
                    124.0,
                    296.0,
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
            let hov = hover == Some(Hit::BackupRun(0));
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
            if b.jobs.len() > 1 {
                pen.dim_label(
                    290.0,
                    350.0,
                    format!("+{} MORE JOBS", b.jobs.len() - 1),
                    11.0,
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
                "REVISIONS — OFF-SITE RUNS, NEWEST FIRST",
            );
        }
    }

    // ---- Detail B: local snapshots ----
    pen.title(124.0, 400.0, "DETAIL B — LOCAL SNAPSHOTS, LAST 24 H");
    if b.datasets.is_empty() {
        pen.dim_label(124.0, 424.0, "NO ZFS SNAPSHOTS VISIBLE", 12.0);
    }
    let now_s = (now / 1_000_000) as i64;
    for (i, d) in b.datasets.iter().take(3).enumerate() {
        let y = 452.0 + i as f32 * 62.0;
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
