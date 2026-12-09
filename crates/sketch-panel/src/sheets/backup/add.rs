//! ADD TARGET: a new remote backup, from the choice of service to the
//! recovery key, written to `hosts/<host>/panel.nix`.

use iced::Rectangle;

use super::ui::{Act, Field};
use super::usbkey::disk_row;
use super::widgets::{self, FieldLook, Look};
use crate::app::{Hit, Panel};
use crate::pen::{Align, FIG, LETTER, LETTER_BOLD, Pen};
use crate::sheets::rect;
use crate::sources::backup::Backup;
use crate::sources::backup_ops::{self as ops, Kind};

const NAME: Rectangle = Rectangle {
    x: 124.0,
    y: 222.0,
    width: 150.0,
    height: 26.0,
};
const SIGN_IN: Rectangle = Rectangle {
    x: 590.0,
    y: 300.0,
    width: 190.0,
    height: 26.0,
};
const COUNTERS: [f32; 3] = [124.0, 270.0, 416.0];
const KEEP_ROW: f32 = 410.0;
const SAVED: Rectangle = Rectangle {
    x: 124.0,
    y: 474.0,
    width: 420.0,
    height: 22.0,
};
const ADD: Rectangle = Rectangle {
    x: 124.0,
    y: 528.0,
    width: 320.0,
    height: 30.0,
};
const DISK_ROWS: usize = 2;

fn kind_box(i: usize) -> Rectangle {
    rect(124.0 + i as f32 * 95.0, 148.0, 89.0, 42.0)
}

fn text_box(i: usize) -> Rectangle {
    rect(
        124.0 + (i % 2) as f32 * 340.0,
        286.0 + (i / 2) as f32 * 50.0,
        320.0,
        26.0,
    )
}

/// Disk rows sit lower here than on the USB KEY view.
fn add_disk_row(i: usize) -> Rectangle {
    let r = disk_row(i);
    rect(r.x, 270.0 + i as f32 * 30.0, r.width, r.height)
}

pub fn regions(p: &Panel, _b: &Backup) -> Vec<(Rectangle, Hit)> {
    let ui = &p.backup_ui;
    let hit = |a| Hit::BackupUi(a);
    let mut v: Vec<(Rectangle, Hit)> = (0..Kind::ALL.len())
        .map(|i| (kind_box(i), hit(Act::Kind(i))))
        .collect();
    let Some(kind) = ui.kind else { return v };
    v.push((NAME, hit(Act::Focus(Field::Name))));
    match kind {
        Kind::Disk => {
            v.extend(
                (0..ui.disks.len().min(DISK_ROWS))
                    .map(|i| (add_disk_row(i), hit(Act::PickDisk(i)))),
            );
        }
        k if k.web().is_some() => v.push((SIGN_IN, hit(Act::SignIn))),
        k => {
            v.extend((0..k.fields().len()).map(|i| (text_box(i), hit(Act::Focus(Field::Text(i))))))
        }
    }
    for (i, x) in COUNTERS.iter().enumerate() {
        let [m, mid, pl] = widgets::counter_rects(*x, KEEP_ROW);
        v.push((m, hit(Act::Step(Field::NewKeep(i), -1))));
        v.push((mid, hit(Act::Focus(Field::NewKeep(i)))));
        v.push((pl, hit(Act::Step(Field::NewKeep(i), 1))));
    }
    v.push((SAVED, hit(Act::KeySaved)));
    v.push((ADD, hit(Act::Add)));
    v
}

fn part(hover: Option<Hit>, f: Field) -> Option<usize> {
    match hover {
        Some(Hit::BackupUi(Act::Step(g, d))) if g == f => Some(if d < 0 { 0 } else { 2 }),
        Some(Hit::BackupUi(Act::Focus(g))) if g == f => Some(1),
        _ => None,
    }
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, b: &Backup, hover: Option<Hit>) {
    let ink = pen.ink;
    let ui = &p.backup_ui;
    pen.title(124.0, 136.0, "DETAIL D — ADD A REMOTE TARGET");
    for (i, k) in Kind::ALL.iter().enumerate() {
        let r = kind_box(i);
        let act = ui.kind == Some(*k);
        if hover == Some(Hit::BackupUi(Act::Kind(i))) && !act {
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
        let c = if act { ink.hi } else { ink.ink };
        pen.text(
            r.x + r.width / 2.0,
            r.y + 18.0,
            k.label(),
            13.0,
            LETTER_BOLD,
            c,
            Align::Center,
        );
        pen.text(
            r.x + r.width / 2.0,
            r.y + 33.0,
            k.sub().to_uppercase(),
            9.5,
            LETTER,
            ink.ink2,
            Align::Center,
        );
    }
    let Some(kind) = ui.kind else {
        pen.dim_label(
            124.0,
            222.0,
            "CHOOSE WHERE THE BACKUP GOES. LOCAL SNAPSHOTS STAY AS THEY ARE.",
            12.0,
        );
        widgets::status(pen, 596.0, ui.working, ui.status.as_ref());
        preview(pen, p, b);
        return;
    };

    widgets::field(
        pen,
        NAME,
        FieldLook {
            label: "NAME",
            value: &ui.name,
            secret: false,
            example: kind.name(),
            focused: ui.focus == Some(Field::Name),
            hover: hover == Some(Hit::BackupUi(Act::Focus(Field::Name))),
        },
    );
    pen.dim_label(
        290.0,
        240.0,
        "a-z, 0-9 and -; also the name of the unit",
        10.5,
    );

    match kind {
        Kind::Disk => {
            pen.text(
                124.0,
                262.0,
                "DISK · ERASED WHEN ADDED",
                10.5,
                LETTER,
                ink.ink2,
                Align::Left,
            );
            if ui.disks.is_empty() {
                pen.dim_label(
                    124.0,
                    288.0,
                    "NO REMOVABLE DISK. CONNECT ONE AND CHOOSE USB DISK AGAIN.",
                    12.0,
                );
            }
            for (i, d) in ui.disks.iter().take(DISK_ROWS).enumerate() {
                let tag = if d.mounted { "IN USE" } else { "" };
                widgets::row(
                    pen,
                    add_disk_row(i),
                    &d.describe(),
                    tag,
                    ui.add_disk == Some(i),
                    hover == Some(Hit::BackupUi(Act::PickDisk(i))),
                );
            }
            if let Some(d) = ui.add_disk.and_then(|i| ui.disks.get(i)) {
                pen.text(
                    124.0,
                    350.0,
                    format!("ADD ERASES {}. ALL DATA ON IT IS LOST.", d.describe()),
                    12.5,
                    LETTER_BOLD,
                    ink.hi,
                    Align::Left,
                );
            }
        }
        k if k.web().is_some() => {
            pen.rect(124.0, 262.0, 666.0, 78.0, ink.ink, 1.2);
            pen.line(124.0, 282.0, 790.0, 282.0, ink.ink, 1.0);
            pen.text(
                134.0,
                276.0,
                format!("https://{}/ · {}'S OWN SIGN-IN PAGE", k.site(), k.label()),
                11.0,
                FIG,
                ink.ink2,
                Align::Left,
            );
            if ui.section.is_some() {
                pen.text(
                    134.0,
                    304.0,
                    "SIGNED IN.",
                    13.0,
                    LETTER_BOLD,
                    ink.ink,
                    Align::Left,
                );
                pen.dim_label(
                    134.0,
                    322.0,
                    "SKETCH MAY USE ONLY THE FILES IT MAKES, IN SKETCH/<HOST>.",
                    11.0,
                );
            } else {
                pen.dim_label(
                    134.0,
                    304.0,
                    format!(
                        "OPENS IN A WINDOW THAT CAN REACH ONLY {}",
                        k.site().to_uppercase()
                    ),
                    11.0,
                );
                pen.dim_label(
                    134.0,
                    322.0,
                    "AND THE LOCAL CALLBACK. SKETCH NEVER SEES YOUR PASSWORD.",
                    11.0,
                );
            }
            let label = if ui.section.is_some() {
                "SIGN IN AGAIN".to_owned()
            } else {
                format!("SIGN IN TO {}", k.label())
            };
            let look = if ui.working.is_some() {
                Look::Off
            } else if ui.section.is_some() {
                Look::Plain
            } else {
                Look::Main
            };
            widgets::button(
                pen,
                SIGN_IN,
                &label,
                look,
                hover == Some(Hit::BackupUi(Act::SignIn)),
            );
        }
        k => {
            for (i, (label, secret, example)) in k.fields().iter().enumerate() {
                let f = Field::Text(i);
                widgets::field(
                    pen,
                    text_box(i),
                    FieldLook {
                        label,
                        value: ui.text.get(i).map_or("", String::as_str),
                        secret: *secret,
                        example,
                        focused: ui.focus == Some(f),
                        hover: hover == Some(Hit::BackupUi(Act::Focus(f))),
                    },
                );
            }
        }
    }

    pen.title(124.0, KEEP_ROW - 28.0, "THE REMOTE KEEPS");
    let units = ["ONE PER DAY", "ONE PER WEEK", "ONE PER MONTH"];
    for (i, (x, l)) in COUNTERS
        .iter()
        .zip(["DAILY", "WEEKLY", "MONTHLY"])
        .enumerate()
    {
        let f = Field::NewKeep(i);
        widgets::counter(
            pen,
            *x,
            KEEP_ROW,
            l,
            ui.new_keep[i],
            units[i],
            ui.focus == Some(f),
            part(hover, f),
        );
    }

    pen.title(580.0, KEEP_ROW - 28.0, "RECOVERY KEY");
    pen.dim_label(580.0, KEEP_ROW - 12.0, "ENCRYPTS THE REMOTE BACKUP", 10.5);
    if let Some(key) = &ui.key {
        let groups: Vec<&str> = key.split('-').collect();
        for (r, chunk) in groups.chunks(3).enumerate() {
            pen.fig(
                580.0,
                KEEP_ROW + 14.0 + r as f32 * 22.0,
                chunk.join("-"),
                17.0,
                ink.hi,
                Align::Left,
            );
        }
        pen.dim_label(
            580.0,
            KEEP_ROW + 66.0,
            "SHOWN ONCE. WITHOUT IT NOBODY",
            10.5,
        );
        pen.dim_label(580.0, KEEP_ROW + 80.0, "CAN READ THE BACKUP.", 10.5);
    }
    widgets::check(
        pen,
        SAVED,
        ui.key_saved,
        "I HAVE WRITTEN THIS KEY DOWN OR PHOTOGRAPHED IT",
        hover == Some(Hit::BackupUi(Act::KeySaved)),
    );

    let blocker = ui.add_blocker(b);
    let label = match ui.add_disk.and_then(|i| ui.disks.get(i)) {
        Some(d) if kind == Kind::Disk => {
            let m = if d.model.is_empty() {
                d.path.clone()
            } else {
                d.model.to_uppercase()
            };
            format!("ERASE {m} AND ADD").chars().take(36).collect()
        }
        _ => "ADD TARGET".to_owned(),
    };
    let look = if blocker.is_none() && ui.working.is_none() {
        Look::Main
    } else {
        Look::Off
    };
    widgets::button(
        pen,
        ADD,
        &label,
        look,
        hover == Some(Hit::BackupUi(Act::Add)),
    );
    if let Some(why) = blocker {
        pen.text(
            456.0,
            ADD.y + 20.0,
            why.to_uppercase(),
            11.5,
            LETTER,
            ink.ink2,
            Align::Left,
        );
    }
    widgets::status(pen, 596.0, ui.working, ui.status.as_ref());
    preview(pen, p, b);
}

/// Right zone: the Nix and the secret files the new target writes.
fn preview(pen: &mut Pen<'_>, p: &Panel, b: &Backup) {
    let ink = pen.ink;
    let ui = &p.backup_ui;
    let (tx, mut y) = (830.0, 56.0);
    pen.title(tx, y, "DETAIL E — WHAT IS WRITTEN");
    y += 20.0;
    pen.dim_label(
        tx,
        y,
        format!(
            "hosts/{}/panel.nix",
            if b.host.name.is_empty() {
                "<host>"
            } else {
                &b.host.name
            }
        ),
        11.0,
    );
    y += 22.0;
    let Some(t) = ui.new_target(b) else {
        pen.fig(tx, y, "# choose a target", 11.0, ink.ink2, Align::Left);
        return;
    };
    let mut lines = Vec::new();
    for e in ops::target_edits(&t) {
        let mut first = true;
        for l in e.value.lines() {
            lines.push(if first {
                format!("{} = {l}", e.path.join("."))
            } else {
                l.to_owned()
            });
            first = false;
        }
        if let Some(last) = lines.last_mut() {
            last.push(';');
        }
    }
    y = widgets::listing(pen, tx, y, &lines, 420.0) + 14.0;
    pen.dim_label(tx, y, "ALSO WRITTEN · MODE 600", 11.0);
    y += 18.0;
    let mut files = vec![format!("{}/backup-{}.key", ops::SECRETS, t.name)];
    match t.kind {
        Kind::Disk => {}
        Kind::S3 => files.push(format!("{}/backup-{}.env", ops::SECRETS, t.name)),
        _ => files.push(format!("{}/rclone.conf [{}]", ops::SECRETS, t.name)),
    }
    for f in files {
        pen.fig(tx, y, f, 11.0, ink.ink, Align::Left);
        y += 15.0;
    }
    pen.dim_label(
        tx,
        y + 8.0,
        "THE FIRST BACKUP RUNS AFTER THE REBUILD, ON SCHEDULE.",
        10.5,
    );
}
