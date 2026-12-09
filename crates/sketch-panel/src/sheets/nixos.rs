//! Sheet 9: NixOS. Flake input ages as a bar chart, the running system,
//! generations as a revision table, and failed units.

use std::time::{SystemTime, UNIX_EPOCH};

use super::backup::span;
use super::{header, notes, table};
use crate::app::Panel;
use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};

/// Inputs older than this are drawn in the markup colour.
const STALE_DAYS: f32 = 30.0;

fn local_s(secs: i64, fmt: &str) -> String {
    jiff::Timestamp::from_second(secs)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime(fmt)
                .to_string()
        })
        .unwrap_or_default()
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel) {
    let ink = pen.ink;
    let Some(n) = &p.nixos else {
        header(pen, "NIXOS", "READING THE SYSTEM PROFILE…");
        return;
    };
    header(
        pen,
        "NIXOS",
        &format!("NIXOS {} · KERNEL {}", n.version, n.kernel_running).to_uppercase(),
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // ---- Detail A: flake input age ----
    pen.title(
        124.0,
        136.0,
        "DETAIL A — FLAKE INPUT AGE, DAYS SINCE LAST CHANGE",
    );
    match &n.lock_path {
        None => pen.dim_label(
            124.0,
            160.0,
            "NO flake.lock FOUND (SET SKETCH_FLAKE_LOCK)",
            12.0,
        ),
        Some(path) => {
            pen.dim_label(124.0, 152.0, path.clone(), 10.5);
            let (bx0, bx1) = (300.0, 780.0);
            let ages: Vec<f32> = n
                .inputs
                .iter()
                .map(|i| ((now - i.last_modified) as f32 / 86_400.0).max(0.0))
                .collect();
            let max = ages.iter().copied().fold(60.0_f32, f32::max).min(400.0);
            let xs = |d: f32| bx0 + (d / max).min(1.0) * (bx1 - bx0);
            let rows = n.inputs.len().max(1);
            let row_h = (300.0 / rows as f32).min(24.0);
            let top = 178.0;
            let bottom = top + rows as f32 * row_h;
            for d in [7.0, STALE_DAYS, 90.0, 180.0, 365.0] {
                if d > max {
                    continue;
                }
                let x = xs(d);
                let c = if d == STALE_DAYS { ink.hi } else { ink.ink3 };
                pen.dashed(x, top - 6.0, x, bottom, c, 0.9);
                pen.fig(
                    x,
                    top - 10.0,
                    format!("{d:.0}"),
                    10.0,
                    if d == STALE_DAYS { ink.hi } else { ink.ink2 },
                    Align::Center,
                );
            }
            pen.draw_line(bx0, top - 6.0, bx0, bottom, ink.ink, 1.2);
            for (i, (inp, age)) in n.inputs.iter().zip(&ages).enumerate() {
                let y = top + i as f32 * row_h;
                let stale = *age > STALE_DAYS;
                let c = if stale { ink.hi } else { ink.ink };
                let name: String = inp.name.chars().take(24).collect();
                pen.text(
                    bx0 - 8.0,
                    y + row_h * 0.7,
                    name,
                    12.5_f32.min(row_h * 0.75),
                    LETTER,
                    c,
                    Align::Right,
                );
                let w = xs(*age) - bx0;
                let bh = row_h * 0.55;
                pen.hatch(bx0, y + row_h * 0.2, w, bh, 5.0, c, 1.0);
                pen.rect(bx0, y + row_h * 0.2, w.max(1.0), bh, c, 0.9);
                pen.fig(
                    bx0 + w + 6.0,
                    y + row_h * 0.68,
                    format!("{:.0} · {}", age, inp.rev),
                    9.5,
                    ink.ink2,
                    Align::Left,
                );
            }
        }
    }

    // ---- Detail B: running system ----
    let y = 510.0;
    pen.title(124.0, y, "DETAIL B — RUNNING SYSTEM");
    pen.fig(
        124.0,
        y + 34.0,
        n.version.clone(),
        20.0,
        ink.ink,
        Align::Left,
    );
    pen.fig(
        124.0,
        y + 56.0,
        format!("KERNEL {}", n.kernel_running),
        12.0,
        ink.ink2,
        Align::Left,
    );
    if n.reboot_pending {
        let (sx, sy, sw, sh) = (480.0, y + 14.0, 210.0, 50.0);
        pen.rect(sx, sy, sw, sh, ink.hi, 2.0);
        pen.rect(sx + 4.0, sy + 4.0, sw - 8.0, sh - 8.0, ink.hi, 0.8);
        pen.text(
            sx + sw / 2.0,
            sy + 24.0,
            "REBOOT PENDING",
            18.0,
            LETTER_BOLD,
            ink.hi,
            Align::Center,
        );
        pen.text(
            sx + sw / 2.0,
            sy + 40.0,
            "THE NEW GENERATION HAS A DIFFERENT KERNEL",
            9.5,
            LETTER,
            ink.hi,
            Align::Center,
        );
    } else {
        pen.dim_label(
            480.0,
            y + 34.0,
            "BOOTED KERNEL MATCHES THE CURRENT GENERATION",
            12.0,
        );
    }

    // ---- Generations ----
    let rows: Vec<Vec<String>> = n
        .generations
        .iter()
        .take(10)
        .map(|g| {
            let mark = match (g.current, g.booted) {
                (true, true) => "CUR · BOOT",
                (true, false) => "CURRENT",
                (false, true) => "BOOTED",
                _ => "",
            };
            vec![
                g.number.to_string(),
                local_s(g.created, "%m-%d %H:%M"),
                g.kernel
                    .split(' ')
                    .next()
                    .filter(|k| !k.is_empty())
                    .unwrap_or(&g.version)
                    .to_owned(),
                mark.to_owned(),
            ]
        })
        .collect();
    let cur = n.generations.iter().take(10).position(|g| g.current);
    let h = table(
        pen,
        830.0,
        40.0,
        340.0,
        &[0.0, 40.0, 130.0, 270.0],
        &["GEN", "BUILT", "KERNEL", "STATE"],
        &rows,
        24.0,
        cur,
    );
    let newest = n
        .generations
        .first()
        .map(|g| span(now - g.created))
        .unwrap_or_default();
    pen.title(
        830.0,
        40.0 + h + 18.0,
        format!("REVISIONS — SYSTEM GENERATIONS · NEWEST {newest} AGO"),
    );

    // ---- Failed units ----
    let fy = 40.0 + h + 50.0;
    pen.title(830.0, fy, "TABLE 2 — FAILED UNITS");
    if n.failed_units.is_empty() {
        pen.text(
            830.0,
            fy + 24.0,
            "NONE",
            14.0,
            LETTER_BOLD,
            ink.ink,
            Align::Left,
        );
    } else {
        for (i, u) in n.failed_units.iter().take(6).enumerate() {
            let s: String = u.chars().take(44).collect();
            pen.text(
                830.0,
                fy + 22.0 + i as f32 * 18.0,
                s,
                13.0,
                LETTER,
                ink.hi,
                Align::Left,
            );
        }
    }

    notes(
        pen,
        &[
            "INPUTS UNCHANGED FOR 30 DAYS OR MORE ARE MARKED.",
            "GENERATIONS ARE READ FROM /nix/var/nix/profiles.",
        ],
    );
}
