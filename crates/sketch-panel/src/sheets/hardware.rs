//! Sheet 7: Hardware. A block diagram around the processor with numbered
//! balloons that key into a bill of materials.

use super::header;
use crate::app::Panel;
use crate::pen::{Align, FIG, LETTER, LETTER_BOLD, Pen};
use crate::sources::hardware::Kind;

/// Block positions around the CPU, as (x, y, w, h).
fn slot(k: Kind) -> Option<(f32, f32, f32, f32)> {
    Some(match k {
        Kind::Display => (130.0, 160.0, 150.0, 60.0),
        Kind::Gpu => (330.0, 160.0, 170.0, 60.0),
        Kind::Accel => (560.0, 160.0, 170.0, 60.0),
        Kind::Memory => (130.0, 330.0, 150.0, 60.0),
        Kind::Network => (580.0, 330.0, 170.0, 60.0),
        Kind::Usb => (130.0, 500.0, 150.0, 60.0),
        Kind::Storage => (330.0, 500.0, 170.0, 60.0),
        Kind::Audio => (560.0, 500.0, 170.0, 60.0),
        Kind::Cpu => return None,
    })
}

const CPU: (f32, f32, f32, f32) = (340.0, 310.0, 180.0, 100.0);

pub fn draw(pen: &mut Pen<'_>, p: &Panel) {
    let ink = pen.ink;
    let Some(hw) = &p.hardware else {
        header(pen, "HARDWARE", "READING SYSFS…");
        return;
    };
    header(
        pen,
        "HARDWARE",
        &format!(
            "{} {} · BOARD {} · KERNEL {}",
            hw.vendor, hw.product, hw.board, hw.kernel
        )
        .to_uppercase(),
    );

    // Item numbers follow the parts list order.
    let first_item = |k: Kind| hw.parts.iter().position(|p| p.kind == k).map(|i| i + 1);
    let count = |k: Kind| hw.parts.iter().filter(|p| p.kind == k).count();

    pen.title(124.0, 136.0, "DETAIL A — BLOCK DIAGRAM");
    let (cx, cy, cw, ch) = CPU;
    let cpu_name = hw
        .parts
        .iter()
        .find(|p| p.kind == Kind::Cpu)
        .map(|p| p.name.clone())
        .unwrap_or_default();
    for k in [
        Kind::Display,
        Kind::Gpu,
        Kind::Accel,
        Kind::Memory,
        Kind::Network,
        Kind::Usb,
        Kind::Storage,
        Kind::Audio,
    ] {
        let Some((x, y, w, h)) = slot(k) else {
            continue;
        };
        let n = count(k);
        let (bx, by) = (x + w / 2.0, y + h / 2.0);
        // Wire to the nearest CPU edge.
        let tx = bx.clamp(cx, cx + cw);
        let ty = by.clamp(cy, cy + ch);
        if n == 0 {
            pen.dashed(bx, by, tx, ty, ink.ink3, 0.8);
            pen.dashed_rect(x, y, w, h, ink.ink3, 1.0);
            pen.text(
                bx,
                by + 5.0,
                k.label(),
                13.0,
                LETTER,
                ink.ink2,
                Align::Center,
            );
            continue;
        }
        let (sx, sy) = (
            if tx < x {
                x
            } else if tx > x + w {
                x + w
            } else {
                tx
            },
            if ty < y {
                y
            } else if ty > y + h {
                y + h
            } else {
                ty
            },
        );
        pen.draw_line(sx, sy, tx, ty, ink.ink, 1.2);
        pen.fill_circle(tx, ty, 2.5, ink.ink);
        pen.fill_rect(x, y, w, h, ink.paper);
        pen.draw_rect(x, y, w, h, ink.ink, 1.3);
        pen.text(
            bx,
            y + 26.0,
            k.label(),
            15.0,
            LETTER_BOLD,
            ink.ink,
            Align::Center,
        );
        pen.fig(
            bx,
            y + 46.0,
            if n > 1 {
                format!("× {n}")
            } else {
                "× 1".into()
            },
            11.0,
            ink.ink2,
            Align::Center,
        );
        if let Some(item) = first_item(k) {
            pen.balloon(x + w + 2.0, y - 4.0, item as u32, x + w - 6.0, y + 6.0);
        }
    }
    pen.fill_rect(cx, cy, cw, ch, ink.paper);
    pen.hatch(cx, cy, cw, ch, 9.0, ink.ink3, 0.8);
    pen.fill_rect(cx + 12.0, cy + 26.0, cw - 24.0, 50.0, ink.paper);
    pen.draw_rect(cx, cy, cw, ch, ink.hi, 2.0);
    pen.text(
        cx + cw / 2.0,
        cy + 48.0,
        "PROCESSOR",
        17.0,
        LETTER_BOLD,
        ink.hi,
        Align::Center,
    );
    let short: String = cpu_name.chars().take(28).collect();
    pen.text(
        cx + cw / 2.0,
        cy + 68.0,
        short.to_uppercase(),
        11.0,
        LETTER,
        ink.ink,
        Align::Center,
    );
    if let Some(item) = first_item(Kind::Cpu) {
        pen.balloon(
            cx + cw + 4.0,
            cy - 6.0,
            item as u32,
            cx + cw - 6.0,
            cy + 6.0,
        );
    }
    pen.dim_label(
        130.0,
        600.0,
        format!("FIRMWARE {}", hw.firmware).to_uppercase(),
        11.0,
    );

    // ---- Bill of materials ----
    let (x, y, w) = (830.0, 40.0, 340.0);
    let row_h = 30.0;
    let max_rows = ((580.0 - y - 24.0) / row_h) as usize;
    let rows = hw.parts.len().min(max_rows).max(1);
    let h = 24.0 + rows as f32 * row_h;
    pen.draw_rect(x, y, w, h, ink.ink, 1.2);
    pen.line(x, y + 24.0, x + w, y + 24.0, ink.ink, 1.0);
    pen.line(x + 34.0, y, x + 34.0, y + h, ink.ink, 1.0);
    pen.line(x + 118.0, y, x + 118.0, y + h, ink.ink, 1.0);
    pen.title(x + 6.0, y + 17.0, "ITEM");
    pen.title(x + 40.0, y + 17.0, "KIND");
    pen.title(x + 124.0, y + 17.0, "PART");
    for (i, part) in hw.parts.iter().take(max_rows).enumerate() {
        let ry = y + 24.0 + i as f32 * row_h;
        if i > 0 {
            pen.line(x, ry, x + w, ry, ink.ink3, 1.0);
        }
        pen.text(
            x + 6.0,
            ry + 19.0,
            format!("{}", i + 1),
            12.0,
            FIG,
            ink.ink,
            Align::Left,
        );
        pen.text(
            x + 40.0,
            ry + 19.0,
            part.kind.label(),
            11.5,
            LETTER,
            ink.ink2,
            Align::Left,
        );
        let name: String = part.name.chars().take(36).collect();
        pen.text(
            x + 124.0,
            ry + 13.0,
            name,
            12.5,
            LETTER_BOLD,
            ink.ink,
            Align::Left,
        );
        let detail: String = part.detail.chars().take(42).collect();
        pen.text(
            x + 124.0,
            ry + 26.0,
            detail,
            10.0,
            LETTER,
            ink.ink2,
            Align::Left,
        );
    }
    if hw.parts.len() > max_rows {
        pen.dim_label(
            x,
            y + h + 14.0,
            format!("+{} MORE PARTS NOT SHOWN", hw.parts.len() - max_rows),
            11.0,
        );
    }
    pen.title(x, y + h + 32.0, "BILL OF MATERIALS");

    super::notes(
        pen,
        &[
            "READ FROM SYSFS; NOTHING HERE NEEDS ROOT.",
            "SERIAL NUMBERS ARE NOT SHOWN.",
        ],
    );
}
