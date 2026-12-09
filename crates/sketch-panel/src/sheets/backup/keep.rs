//! KEEP: how far back the local snapshots and each remote reach (Detail F),
//! with counters that write `hosts/<host>/panel.nix`.

use iced::Rectangle;

use super::ui::{Act, Field, Ui};
use super::widgets::{self, Look};
use crate::app::{Hit, Panel};
use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};
use crate::sheets::rect;
use crate::sources::backup::{Backup, Counts, now_us, remote_counts};
use crate::sources::backup_ops::{self as ops, HostFiles};

const X0: f32 = 150.0;
const X1: f32 = 790.0;
const LOCAL_Y: f32 = 196.0;
const REMOTE_Y: f32 = 262.0;
const COUNTERS: [f32; 3] = [124.0, 270.0, 416.0];
const LOCAL_ROW: f32 = 350.0;
const REMOTE_ROW: f32 = 448.0;
const SAVE: Rectangle = Rectangle {
    x: 124.0,
    y: 528.0,
    width: 200.0,
    height: 30.0,
};
const REBUILD: Rectangle = Rectangle {
    x: 334.0,
    y: 528.0,
    width: 210.0,
    height: 30.0,
};

fn target_tab(i: usize) -> Rectangle {
    rect(420.0 + i as f32 * 92.0, 408.0, 86.0, 22.0)
}

/// x of a moment `h` hours ago on a log axis reaching back about a year.
fn x_at(h: f32) -> f32 {
    X1 - ((1.0 + h.max(0.0)).log10() / (1.0 + 24.0 * 400.0_f32).log10()) * (X1 - X0)
}

/// Hours the oldest copy reaches back.
fn reach(c: Counts, hours: [f32; 3]) -> f32 {
    (0..3)
        .rev()
        .find(|&i| c[i] > 0)
        .map_or(1.0, |i| c[i] as f32 * hours[i])
}

fn human(h: f32) -> String {
    if h >= 24.0 * 60.0 {
        format!("{} MONTHS", (h / 24.0 / 30.0).round())
    } else if h >= 24.0 * 14.0 {
        format!("{} WEEKS", (h / 168.0).round())
    } else if h >= 48.0 {
        format!("{} DAYS", (h / 24.0).round())
    } else {
        format!("{} HOURS", h.round())
    }
}

const LOCAL_HOURS: [f32; 3] = [1.0, 24.0, 168.0];
const REMOTE_HOURS: [f32; 3] = [24.0, 168.0, 730.0];

pub fn regions(p: &Panel, b: &Backup) -> Vec<(Rectangle, Hit)> {
    let hit = |a| Hit::BackupUi(a);
    let mut v = Vec::new();
    for (i, x) in COUNTERS.iter().enumerate() {
        let [m, mid, pl] = widgets::counter_rects(*x, LOCAL_ROW);
        v.push((m, hit(Act::Step(Field::Local(i), -1))));
        v.push((mid, hit(Act::Focus(Field::Local(i)))));
        v.push((pl, hit(Act::Step(Field::Local(i), 1))));
        if !b.jobs.is_empty() {
            let [m, mid, pl] = widgets::counter_rects(*x, REMOTE_ROW);
            v.push((m, hit(Act::Step(Field::Remote(i), -1))));
            v.push((mid, hit(Act::Focus(Field::Remote(i)))));
            v.push((pl, hit(Act::Step(Field::Remote(i), 1))));
        }
    }
    if b.jobs.len() > 1 {
        v.extend((0..b.jobs.len().min(4)).map(|i| (target_tab(i), Hit::BackupTarget(i))));
    }
    v.push((SAVE, hit(Act::SaveKeep)));
    if p.backup_ui.rebuild {
        v.push((REBUILD, hit(Act::Rebuild)));
    }
    v
}

fn part(hover: Option<Hit>, f: Field) -> Option<usize> {
    match hover {
        Some(Hit::BackupUi(Act::Step(g, d))) if g == f => Some(if d < 0 { 0 } else { 2 }),
        Some(Hit::BackupUi(Act::Focus(g))) if g == f => Some(1),
        _ => None,
    }
}

fn ticks(pen: &mut Pen<'_>, y: f32, hours: &[f32], c: iced::Color) {
    for h in hours {
        let x = x_at(*h);
        pen.line(x, y - 12.0, x, y, c, 1.1);
    }
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, b: &Backup, hover: Option<Hit>) {
    let ink = pen.ink;
    let ui = &p.backup_ui;
    let local = ui.local.unwrap_or(super::ui::LOCAL_DEFAULT);
    let sel_name = Ui::selected(b, p.backup_sel);
    let remote = sel_name.and_then(|n| ui.remote.get(n)).copied();

    // ---- Detail F: the timeline ----
    pen.title(124.0, 136.0, "DETAIL F — HOW FAR BACK");
    for (h, label) in [
        (0.0, "NOW"),
        (1.0, "1 H"),
        (24.0, "1 DAY"),
        (168.0, "1 WEEK"),
        (720.0, "1 MONTH"),
        (8760.0, "1 YEAR"),
    ] {
        let x = x_at(h);
        pen.line(x, 176.0, x, REMOTE_Y + 8.0, ink.ink3, 0.8);
        pen.fig(x, REMOTE_Y + 26.0, label, 10.5, ink.ink2, Align::Center);
    }
    for (y, name) in [(LOCAL_Y, "LOCAL"), (REMOTE_Y, "REMOTE")] {
        pen.draw_line(X0, y, X1, y, ink.ink, 1.2);
        pen.text(
            124.0,
            y - 24.0,
            name,
            12.5,
            LETTER_BOLD,
            ink.ink,
            Align::Left,
        );
    }
    let mut lt: Vec<f32> = vec![0.0, 0.25, 0.5, 0.75];
    lt.extend((1..=local[0]).map(|i| i as f32));
    lt.extend((1..=local[1]).map(|i| i as f32 * 24.0));
    lt.extend((1..=local[2]).map(|i| i as f32 * 168.0));
    ticks(pen, LOCAL_Y, &lt, ink.ink);
    pen.fig(
        X1,
        LOCAL_Y - 24.0,
        format!("BACK ABOUT {}", human(reach(local, LOCAL_HOURS))),
        11.0,
        ink.ink,
        Align::Right,
    );
    // Snapshots that exist now, under the planned ticks.
    if let Some(d) = b.datasets.first() {
        let now = (now_us() / 1_000_000) as i64;
        for t in &d.snaps {
            pen.fill_circle(
                x_at((now - t) as f32 / 3600.0),
                LOCAL_Y + 7.0,
                1.6,
                ink.ink2,
            );
        }
        pen.text(
            X0,
            LOCAL_Y + 24.0,
            format!(
                "• THE {} SNAPSHOTS OF {} THAT EXIST NOW",
                d.snaps.len(),
                d.mountpoint
            ),
            10.5,
            LETTER,
            ink.ink2,
            Align::Left,
        );
    }
    match (sel_name, remote) {
        (Some(name), Some(r)) => {
            let mut rt: Vec<f32> = (0..r[0]).map(|i| i as f32 * 24.0).collect();
            rt.extend((1..=r[1]).map(|i| i as f32 * 168.0));
            rt.extend((1..=r[2]).map(|i| i as f32 * 730.0));
            ticks(pen, REMOTE_Y, &rt, ink.hi);
            pen.fig(
                X1,
                REMOTE_Y - 24.0,
                format!(
                    "{} · BACK ABOUT {}",
                    name.to_uppercase(),
                    human(reach(r, REMOTE_HOURS))
                ),
                11.0,
                ink.hi,
                Align::Right,
            );
        }
        _ => pen.fig(
            X1,
            REMOTE_Y - 24.0,
            "NONE: ADD ONE ON ADD TARGET",
            11.0,
            ink.ink2,
            Align::Right,
        ),
    }

    // ---- Local counters ----
    pen.title(
        124.0,
        LOCAL_ROW - 28.0,
        "LOCAL COPIES · ZFS SNAPSHOTS EVERY 15 MINUTES",
    );
    let units = ["ONE PER HOUR", "ONE PER DAY", "ONE PER WEEK"];
    for (i, (x, l)) in COUNTERS
        .iter()
        .zip(["HOURLY", "DAILY", "WEEKLY"])
        .enumerate()
    {
        let f = Field::Local(i);
        widgets::counter(
            pen,
            *x,
            LOCAL_ROW,
            l,
            local[i],
            units[i],
            ui.focus == Some(f),
            part(hover, f),
        );
    }
    for (i, d) in b.datasets.iter().take(3).enumerate() {
        let used = d.snap_bytes.map(ops::gib).unwrap_or_else(|| "—".into());
        pen.fig(
            580.0,
            LOCAL_ROW + 8.0 + i as f32 * 18.0,
            format!(
                "{} · {} COPIES · {used}",
                d.mountpoint,
                d.snaps.len() + d.manual
            ),
            11.0,
            ink.ink,
            Align::Left,
        );
    }
    if b.local_keep.is_none() {
        pen.dim_label(
            580.0,
            LOCAL_ROW + 62.0,
            "ZREPL GRID NOT READ; SHOWING DEFAULTS",
            10.5,
        );
    }

    // ---- Remote counters ----
    pen.title(124.0, REMOTE_ROW - 28.0, "THE REMOTE KEEPS");
    if b.jobs.len() > 1 {
        for (i, j) in b.jobs.iter().take(4).enumerate() {
            let r = target_tab(i);
            let act = Some(j.name.as_str()) == sel_name;
            if hover == Some(Hit::BackupTarget(i)) && !act {
                pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.8);
            }
            pen.rect(
                r.x,
                r.y,
                r.width,
                r.height,
                if act { ink.hi } else { ink.ink },
                if act { 1.6 } else { 1.0 },
            );
            let label: String = j.name.to_uppercase().chars().take(11).collect();
            pen.text(
                r.x + r.width / 2.0,
                r.y + 15.5,
                label,
                12.0,
                LETTER_BOLD,
                if act { ink.hi } else { ink.ink },
                Align::Center,
            );
        }
    }
    match (
        b.jobs.get(p.backup_sel.min(b.jobs.len().saturating_sub(1))),
        remote,
    ) {
        (Some(j), Some(r)) => {
            let units = ["ONE PER DAY", "ONE PER WEEK", "ONE PER MONTH"];
            for (i, (x, l)) in COUNTERS
                .iter()
                .zip(["DAILY", "WEEKLY", "MONTHLY"])
                .enumerate()
            {
                let f = Field::Remote(i);
                widgets::counter(
                    pen,
                    *x,
                    REMOTE_ROW,
                    l,
                    r[i],
                    units[i],
                    ui.focus == Some(f),
                    part(hover, f),
                );
            }
            let in_effect = if j.keep.is_empty() {
                "—".to_owned()
            } else {
                j.keep.join(" ")
            };
            let exact = remote_counts(&j.keep) == r && !j.keep.iter().any(|k| k.contains("within"));
            pen.dim_label(580.0, REMOTE_ROW + 8.0, "IN EFFECT:", 10.5);
            for (k, l) in widgets::wrap(&in_effect, 30).iter().take(3).enumerate() {
                pen.fig(
                    580.0,
                    REMOTE_ROW + 24.0 + k as f32 * 15.0,
                    l.clone(),
                    10.5,
                    ink.ink,
                    Align::Left,
                );
            }
            if !exact {
                pen.dim_label(
                    580.0,
                    REMOTE_ROW + 72.0,
                    "WRITING REPLACES THESE FLAGS",
                    10.5,
                );
            }
        }
        _ => pen.dim_label(
            124.0,
            REMOTE_ROW + 16.0,
            "NO REMOTE TARGET. ADD ONE ON ADD TARGET.",
            12.0,
        ),
    }

    // ---- Actions ----
    let edits = ui.keep_edits(b);
    let files = HostFiles::new(b);
    let save_look = if edits.is_empty() || files.is_err() || ui.working.is_some() {
        Look::Off
    } else {
        Look::Main
    };
    widgets::button(
        pen,
        SAVE,
        "WRITE panel.nix",
        save_look,
        hover == Some(Hit::BackupUi(Act::SaveKeep)),
    );
    if ui.rebuild {
        let look = if ui.working.is_some() {
            Look::Off
        } else {
            Look::Main
        };
        widgets::button(
            pen,
            REBUILD,
            "REBUILD AND SWITCH",
            look,
            hover == Some(Hit::BackupUi(Act::Rebuild)),
        );
    }
    if let Err(e) = &files {
        pen.text(
            124.0,
            SAVE.y + 48.0,
            e.to_uppercase(),
            11.5,
            LETTER,
            ink.hi,
            Align::Left,
        );
    } else if ui.dirty && !edits.is_empty() {
        pen.dim_label(560.0, SAVE.y + 20.0, "CHANGED · NOT WRITTEN YET", 11.0);
    }
    widgets::status(pen, 596.0, ui.working, ui.status.as_ref());

    // ---- Right: what is written ----
    let (tx, mut y) = (830.0, 56.0);
    pen.title(tx, y, "DETAIL E — WHAT IS WRITTEN");
    y += 20.0;
    let file = files
        .as_ref()
        .map(|f| f.show(&f.panel()))
        .unwrap_or_else(|_| "hosts/<host>/panel.nix".into());
    pen.dim_label(tx, y, file, 11.0);
    y += 22.0;
    let lines: Vec<String> = if edits.is_empty() {
        vec!["# nothing changed".into()]
    } else {
        edits
            .iter()
            .map(|e| format!("{} = {};", e.path.join("."), e.value))
            .collect()
    };
    y = widgets::listing(pen, tx, y, &lines, 360.0) + 16.0;
    for (i, note) in [
        "Local copies are on the same disks: they undo mistakes, not a lost machine.",
        "More copies use more disk as files change. Copies made by hand are never removed.",
        "panel.nix takes priority (lib.mkForce) over the same settings in default.nix.",
    ]
    .iter()
    .enumerate()
    {
        pen.fig(tx, y, format!("{}.", i + 1), 11.0, ink.ink, Align::Left);
        for (k, l) in widgets::wrap(note, 46).iter().enumerate() {
            pen.text(
                tx + 18.0,
                y + k as f32 * 15.0,
                l.clone(),
                11.5,
                LETTER,
                ink.ink,
                Align::Left,
            );
        }
        y += 15.0 * widgets::wrap(note, 46).len() as f32 + 8.0;
    }
}
