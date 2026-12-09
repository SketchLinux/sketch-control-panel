//! USB KEY: writes the TPM-sealed pool passphrase to a stick labelled ZFSKEY,
//! which unlocks the pool at boot.

use iced::Rectangle;

use super::ui::{Act, Field};
use super::widgets::{self, FieldLook, Look};
use crate::app::{Hit, Panel};
use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};
use crate::sheets::rect;
use crate::sources::backup::Backup;
use crate::sources::backup_ops::POOL;

const LIST_Y: f32 = 232.0;
const MAX_ROWS: usize = 4;
const REFRESH: Rectangle = Rectangle {
    x: 640.0,
    y: 202.0,
    width: 150.0,
    height: 24.0,
};
const PASS: Rectangle = Rectangle {
    x: 124.0,
    y: 382.0,
    width: 360.0,
    height: 26.0,
};
const WRITE: Rectangle = Rectangle {
    x: 124.0,
    y: 426.0,
    width: 260.0,
    height: 30.0,
};
const ERASE: Rectangle = Rectangle {
    x: 140.0,
    y: 524.0,
    width: 380.0,
    height: 28.0,
};
const CANCEL: Rectangle = Rectangle {
    x: 532.0,
    y: 524.0,
    width: 120.0,
    height: 28.0,
};

pub fn disk_row(i: usize) -> Rectangle {
    rect(124.0, LIST_Y + i as f32 * 30.0, 666.0, 26.0)
}

fn ready(b: &Backup) -> bool {
    b.host.usb_unlock && b.host.tpm2
}

pub fn regions(p: &Panel, b: &Backup) -> Vec<(Rectangle, Hit)> {
    if !ready(b) {
        return Vec::new();
    }
    let ui = &p.backup_ui;
    let hit = |a| Hit::BackupUi(a);
    let mut v = vec![
        (REFRESH, hit(Act::ListDisks)),
        (PASS, hit(Act::Focus(Field::Pass))),
        (WRITE, hit(Act::WriteKey)),
    ];
    v.extend((0..ui.disks.len().min(MAX_ROWS)).map(|i| (disk_row(i), hit(Act::PickDisk(i)))));
    if ui.confirm_erase {
        v.push((ERASE, hit(Act::EraseKey)));
        v.push((CANCEL, hit(Act::Cancel)));
    }
    v
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, b: &Backup, hover: Option<Hit>) {
    let ink = pen.ink;
    let ui = &p.backup_ui;
    pen.title(124.0, 136.0, "DETAIL C — USB KEY STICK");
    let checks = [
        (
            b.host.usb_unlock,
            "USB UNLOCK IS ON FOR THIS HOST (sketch.storage.usbUnlock.enable)",
        ),
        (b.host.tpm2, "THIS MACHINE HAS A TPM 2.0"),
    ];
    for (i, (ok, what)) in checks.iter().enumerate() {
        let y = 162.0 + i as f32 * 20.0;
        let (mark, c) = if *ok {
            ("✓", ink.ink)
        } else {
            ("✗", ink.hi)
        };
        pen.fig(124.0, y, mark, 13.0, c, Align::Left);
        pen.text(144.0, y, *what, 12.5, LETTER, c, Align::Left);
    }
    flow(pen, b);
    if !ready(b) {
        pen.dim_label(
            124.0,
            226.0,
            "THE KEY STICK NEEDS BOTH. TURN ON USB UNLOCK IN THE HOST FILE AND REBUILD.",
            12.0,
        );
        return;
    }

    pen.title(124.0, 218.0, "REMOVABLE DISKS");
    widgets::button(
        pen,
        REFRESH,
        "LOOK AGAIN",
        Look::Plain,
        hover == Some(Hit::BackupUi(Act::ListDisks)),
    );
    if ui.disks.is_empty() {
        pen.dim_label(
            124.0,
            LIST_Y + 18.0,
            "NO REMOVABLE DISK. PUT IN A STICK AND LOOK AGAIN.",
            12.0,
        );
    }
    for (i, d) in ui.disks.iter().take(MAX_ROWS).enumerate() {
        let tag = if d.has_key {
            "HAS A ZFSKEY PARTITION"
        } else {
            "NO ZFSKEY PARTITION"
        };
        widgets::row(
            pen,
            disk_row(i),
            &d.describe(),
            tag,
            ui.disk == Some(i),
            hover == Some(Hit::BackupUi(Act::PickDisk(i))),
        );
    }

    widgets::field(
        pen,
        PASS,
        FieldLook {
            label: &format!("PASSPHRASE OF {POOL} · CHECKED, NEVER CHANGED"),
            value: &ui.pass,
            secret: true,
            example: "the passphrase you type at boot",
            focused: ui.focus == Some(Field::Pass),
            hover: hover == Some(Hit::BackupUi(Act::Focus(Field::Pass))),
        },
    );
    let ok = ui.disk.is_some() && !ui.pass.is_empty() && ui.working.is_none() && !ui.confirm_erase;
    widgets::button(
        pen,
        WRITE,
        "CHECK, SEAL AND WRITE",
        if ok { Look::Main } else { Look::Off },
        hover == Some(Hit::BackupUi(Act::WriteKey)),
    );

    if ui.confirm_erase
        && let Some(d) = ui.disk.and_then(|i| ui.disks.get(i))
    {
        pen.rect(124.0, 470.0, 666.0, 96.0, ink.hi, 1.6);
        pen.text(
            140.0,
            492.0,
            "THIS STICK HAS NO VFAT PARTITION LABELLED ZFSKEY.",
            13.0,
            LETTER_BOLD,
            ink.hi,
            Align::Left,
        );
        pen.text(
            140.0,
            510.0,
            format!("ERASE {}? ALL DATA ON IT IS LOST.", d.describe()),
            13.0,
            LETTER_BOLD,
            ink.hi,
            Align::Left,
        );
        let model = if d.model.is_empty() {
            d.path.clone()
        } else {
            d.model.to_uppercase()
        };
        let label: String = format!("ERASE {model} AND WRITE")
            .chars()
            .take(40)
            .collect();
        widgets::button(
            pen,
            ERASE,
            &label,
            Look::Main,
            hover == Some(Hit::BackupUi(Act::EraseKey)),
        );
        widgets::button(
            pen,
            CANCEL,
            "CANCEL",
            Look::Plain,
            hover == Some(Hit::BackupUi(Act::Cancel)),
        );
    }
    widgets::status(pen, 596.0, ui.working, ui.status.as_ref());
}

/// Right zone: the passphrase's path from the keyboard to the stick.
fn flow(pen: &mut Pen<'_>, b: &Backup) {
    let ink = pen.ink;
    let (x, w, h) = (860.0, 290.0, 46.0);
    pen.title(830.0, 56.0, "WHAT HAPPENS");
    let host = if b.host.name.is_empty() {
        "<host>"
    } else {
        &b.host.name
    };
    let steps = [
        ("PASSPHRASE", "TYPED HERE, SENT ON STANDARD INPUT"),
        (
            "zfs load-key -n",
            "CHECKS IT AGAINST THE POOL; CHANGES NOTHING",
        ),
        (
            "systemd-creds · TPM 2.0",
            "SEALS IT; OPENS ONLY ON THIS MACHINE",
        ),
        ("ZFSKEY STICK", ""),
    ];
    for (i, (name, note)) in steps.iter().enumerate() {
        let y = 74.0 + i as f32 * 74.0;
        pen.draw_rect(x, y, w, h, ink.ink, 1.3);
        pen.text(
            x + w / 2.0,
            y + 21.0,
            *name,
            14.0,
            LETTER_BOLD,
            ink.ink,
            Align::Center,
        );
        let sub = if i == 3 {
            format!("zfs-key-{host}.cred")
        } else {
            (*note).to_owned()
        };
        pen.text(
            x + w / 2.0,
            y + 37.0,
            sub,
            10.5,
            LETTER,
            ink.ink2,
            Align::Center,
        );
        if i < 3 {
            pen.draw_line(x + w / 2.0, y + h, x + w / 2.0, y + 74.0, ink.ink, 1.2);
            pen.arrowhead(x + w / 2.0, y + 74.0, 0.0, 1.0, ink.ink);
        }
    }
    let mut y = 74.0 + 4.0 * 74.0;
    for (i, note) in [
        "A lost stick reveals nothing by itself: only this machine's TPM opens the file.",
        "After a firmware or Secure Boot change the TPM may refuse; boot then asks for the passphrase. Write the stick again.",
    ]
    .iter()
    .enumerate()
    {
        pen.fig(830.0, y, format!("{}.", i + 1), 11.0, ink.ink, Align::Left);
        let lines = widgets::wrap(note, 46);
        for (k, l) in lines.iter().enumerate() {
            pen.text(848.0, y + k as f32 * 15.0, l.clone(), 11.5, LETTER, ink.ink, Align::Left);
        }
        y += 15.0 * lines.len() as f32 + 8.0;
    }
}
