//! The drawing sheet: frame, sheet index column, title block, and the content
//! of whichever sheet is open. Sheets are drawn in 1200 × 780 sheet units:
//! the main drawing left of x = 820, tables and legends right of it. [`Layout`]
//! stretches the frame to the window and, in tall tiles, moves the right-hand
//! zone under the main one.

mod agent;
pub mod backup;
mod hardware;
mod nixos;
pub mod power;
mod pulse;
mod sched;
pub mod vpn;

use std::time::{Duration, Instant};

use iced::{Point, Rectangle, Size, Vector};

use crate::app::{Hit, Panel, SheetId};
use crate::pen::{Align, FIG, Fit, LETTER, LETTER_BOLD, Pen};

/// Sheets put their main drawing left of this x and tables right of it.
const SPLIT: f32 = 820.0;

/// One drawing pass: which x-range of the sheet to draw, and where to move it.
type Pass = (Option<(f32, f32)>, (f32, f32));

/// How the sheet sits in a window of a given size.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub fit: Fit,
    /// Sheet size in sheet units; the frame runs along its edges.
    pub w: f32,
    pub h: f32,
    pub portrait: bool,
    /// Offsets of the main zone and the right-hand zone.
    pub main: (f32, f32),
    pub side: (f32, f32),
}

impl Layout {
    pub fn new(size: Size) -> Self {
        let land = (size.width / 1200.0).min(size.height / 780.0);
        let port = (size.width / 860.0).min(size.height / 1300.0);
        let portrait = port > land;
        let s = if portrait { port } else { land }.max(0.01);
        let (w, h) = (size.width / s, size.height / s);
        let (bw, bh) = if portrait {
            (860.0, 1300.0)
        } else {
            (1200.0, 780.0)
        };
        let (ex, ey) = (((w - bw) / 2.0).max(0.0), ((h - bh) / 2.0).max(0.0));
        let main = (ex, ey);
        let side = if portrait {
            (ex - 720.0, ey + 620.0)
        } else {
            main
        };
        Self {
            fit: Fit {
                scale: s,
                origin: Vector::ZERO,
            },
            w,
            h,
            portrait,
            main,
            side,
        }
    }

    pub fn to_sheet(self, p: Point) -> Point {
        Point::new(p.x / self.fit.scale, p.y / self.fit.scale)
    }

    /// Moves a content rectangle (in 1200 × 780 units) to where it is drawn.
    pub fn place(&self, r: Rectangle) -> Rectangle {
        let (dx, dy) = if r.x >= SPLIT { self.side } else { self.main };
        Rectangle::new(Point::new(r.x + dx, r.y + dy), r.size())
    }

    fn title_block(&self) -> (f32, f32) {
        (self.w - 370.0, self.h - 130.0)
    }

    fn notes_at(&self) -> (f32, f32) {
        if self.portrait {
            (self.w - 370.0, self.h - 220.0)
        } else {
            (self.w - 700.0, self.h - 100.0)
        }
    }

    fn projection_at(&self) -> (f32, f32) {
        if self.portrait {
            (self.w - 340.0, self.h - 280.0)
        } else {
            (130.0, self.h - 80.0)
        }
    }

    fn nav_box(&self, i: usize) -> Rectangle {
        rect(40.0, 38.0 + i as f32 * 74.0, 52.0, 64.0)
    }
}

/// How long a sheet takes to draw itself in after it opens.
pub const DRAW_IN: Duration = Duration::from_millis(900);
/// How long readings take to glide to a new sample.
pub const TWEEN: Duration = Duration::from_millis(450);

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rectangle {
    Rectangle::new(Point::new(x, y), Size::new(w, h))
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub fn progress(since: Instant, now: Instant, over: Duration) -> f32 {
    ease(now.saturating_duration_since(since).as_secs_f32() / over.as_secs_f32())
}

/// Everything clickable on the current sheet, where it is drawn in `layout`.
pub fn regions(p: &Panel, layout: &Layout) -> Vec<(Rectangle, Hit)> {
    let mut v: Vec<(Rectangle, Hit)> = Vec::new();
    match p.sheet {
        SheetId::Index => v.extend(index_regions()),
        SheetId::Agent => v.extend(agent::regions(p)),
        SheetId::Scheduler => v.extend(sched::regions(p)),
        SheetId::Power => v.extend(power::regions(p)),
        SheetId::Backup => v.extend(backup::regions(p)),
        SheetId::Vpn => v.extend(vpn::regions(p)),
        _ => {}
    }
    let mut out: Vec<(Rectangle, Hit)> = SheetId::ALL
        .iter()
        .enumerate()
        .filter(|(_, s)| p.nested_workspace.is_none() || **s == SheetId::Agent)
        .map(|(i, s)| (layout.nav_box(i), Hit::Sheet(*s)))
        .collect();
    out.extend(v.into_iter().map(|(r, h)| (layout.place(r), h)));
    out
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>, layout: &Layout) {
    let now = p.now.max(Instant::now());
    pen.progress = progress(p.drawn_at, now, DRAW_IN);
    frame(pen, layout);
    nav(pen, p.sheet, hover, layout, p.nested_workspace.is_some());
    title_block(pen, p, layout);
    pen.notes_at = layout.notes_at();
    // In landscape both zones share one offset, so one pass draws everything.
    let passes: &[Pass] = if layout.portrait {
        &[
            (Some((0.0, SPLIT)), layout.main),
            (Some((SPLIT, f32::MAX)), layout.side),
        ]
    } else {
        &[(None, layout.main)]
    };
    for (zone, shift) in passes {
        pen.zone = *zone;
        pen.shift = *shift;
        content(pen, p, hover, now);
    }
    pen.zone = None;
    pen.shift = layout.main;
    notice(pen, p, now);
    pen.shift = (0.0, 0.0);
}

fn content(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>, now: Instant) {
    match p.sheet {
        SheetId::Index => index(pen, p, hover),
        SheetId::Pulse => pulse::draw(pen, p, now),
        SheetId::Agent => agent::draw(pen, p, hover, now),
        SheetId::Scheduler => sched::draw(pen, p, hover),
        SheetId::Power => power::draw(pen, p, hover),
        SheetId::Backup => backup::draw(pen, p, hover),
        SheetId::Vpn => vpn::draw(pen, p, hover),
        SheetId::Hardware => hardware::draw(pen, p),
        SheetId::Nixos => nixos::draw(pen, p),
    }
}

/// One line under the drawing reporting the last control action.
fn notice(pen: &mut Pen<'_>, p: &Panel, now: Instant) {
    let ink = pen.ink;
    if p.busy {
        pen.text(
            124.0,
            640.0,
            "WORKING…",
            12.5,
            LETTER_BOLD,
            ink.ink2,
            Align::Left,
        );
        return;
    }
    let Some((at, text, failed)) = &p.notice else {
        return;
    };
    if now.saturating_duration_since(*at) > Duration::from_secs(15) {
        return;
    }
    let (mark, c) = if *failed {
        ("REFUSED", ink.hi)
    } else {
        ("DONE", ink.ink)
    };
    pen.text(
        124.0,
        640.0,
        format!("{mark} · {}", text.to_uppercase()),
        12.5,
        LETTER_BOLD,
        c,
        Align::Left,
    );
}

fn frame(pen: &mut Pen<'_>, l: &Layout) {
    let c = pen.ink.ink;
    let (w, h) = (l.w, l.h);
    pen.rect(10.0, 10.0, w - 20.0, h - 20.0, c, 1.6);
    pen.rect(30.0, 30.0, w - 60.0, h - 60.0, c, 1.0);
    // Grid references: numbered columns, lettered rows, about 190 × 180 units each.
    let cols = ((w - 60.0) / 190.0).round().max(1.0) as usize;
    let cw = (w - 60.0) / cols as f32;
    for i in 0..cols {
        let x = 30.0 + (i + 1) as f32 * cw;
        if i + 1 < cols {
            pen.line(x, 10.0, x, 30.0, c, 1.0);
            pen.line(x, h - 30.0, x, h - 10.0, c, 1.0);
        }
        let label = (i + 1).to_string();
        pen.fig(x - cw / 2.0, 24.0, label.clone(), 11.0, c, Align::Center);
        pen.fig(x - cw / 2.0, h - 16.0, label, 11.0, c, Align::Center);
    }
    let rows = ((h - 60.0) / 180.0).round().clamp(1.0, 26.0) as usize;
    let rh = (h - 60.0) / rows as f32;
    for i in 0..rows {
        let y = 30.0 + (i + 1) as f32 * rh;
        if i + 1 < rows {
            pen.line(10.0, y, 30.0, y, c, 1.0);
            pen.line(w - 30.0, y, w - 10.0, y, c, 1.0);
        }
        let z = char::from(b'A' + i as u8).to_string();
        pen.fig(20.0, y - rh / 2.0 + 4.0, z.clone(), 11.0, c, Align::Center);
        pen.fig(w - 20.0, y - rh / 2.0 + 4.0, z, 11.0, c, Align::Center);
    }
    pen.line(100.0, 30.0, 100.0, h - 30.0, c, 1.0);
    if l.portrait {
        let (tx, ty) = l.title_block();
        pen.line(tx - 20.0, ty - 180.0, w - 30.0, ty - 180.0, c, 1.0);
        pen.line(tx - 20.0, ty - 180.0, tx - 20.0, h - 30.0, c, 1.0);
    } else {
        pen.line(100.0, h - 130.0, w - 30.0, h - 130.0, c, 1.0);
    }
}

fn nav(pen: &mut Pen<'_>, current: SheetId, hover: Option<Hit>, l: &Layout, nested_only: bool) {
    for (i, s) in SheetId::ALL.iter().enumerate() {
        let y = l.nav_box(i).y;
        let disabled = nested_only && *s != SheetId::Agent;
        let act = *s == current;
        let hov = !disabled && hover == Some(Hit::Sheet(*s));
        let col = if act {
            pen.ink.hi
        } else if disabled {
            pen.ink.ink3
        } else {
            pen.ink.ink
        };
        let frame_col = if act {
            pen.ink.hi
        } else if hov {
            pen.ink.ink2
        } else {
            pen.ink.ink3
        };
        if disabled {
            pen.dashed_rect(40.0, y, 52.0, 64.0, frame_col, 0.9);
        } else {
            pen.rect(40.0, y, 52.0, 64.0, frame_col, if act { 1.6 } else { 1.0 });
        }
        icon(pen, *s, 54.0, y + 8.0, col);
        let num_col = if act { pen.ink.hi } else { pen.ink.ink2 };
        pen.fig(
            66.0,
            y + 56.0,
            format!("S{}", i + 1),
            11.0,
            num_col,
            Align::Center,
        );
        if act {
            pen.fill_poly(
                &[(93.0, y + 28.0), (100.0, y + 32.0), (93.0, y + 36.0)],
                pen.ink.hi,
            );
        }
    }
}

/// Line icons drawn on a 24-unit grid with the top-left corner at `(x, y)`.
pub fn icon(pen: &mut Pen<'_>, s: SheetId, x: f32, y: f32, c: iced::Color) {
    let w = 1.6;
    let l = |pen: &mut Pen<'_>, pts: &[(f32, f32)]| {
        let mapped: Vec<(f32, f32)> = pts.iter().map(|(a, b)| (x + a, y + b)).collect();
        pen.polyline(&mapped, c, w);
    };
    match s {
        SheetId::Index => {
            for (a, b) in [(3.0, 3.0), (14.0, 3.0), (3.0, 14.0), (14.0, 14.0)] {
                pen.rect(x + a, y + b, 7.0, 7.0, c, w);
            }
        }
        SheetId::Pulse => l(
            pen,
            &[
                (2.0, 12.0),
                (6.0, 12.0),
                (9.0, 4.0),
                (14.0, 20.0),
                (17.0, 12.0),
                (22.0, 12.0),
            ],
        ),
        SheetId::Backup => {
            pen.rect(x + 3.0, y + 4.0, 18.0, 5.0, c, w);
            l(pen, &[(5.0, 9.0), (5.0, 20.0), (19.0, 20.0), (19.0, 9.0)]);
            l(pen, &[(10.0, 13.0), (14.0, 13.0)]);
        }
        SheetId::Agent => {
            l(
                pen,
                &[
                    (5.0, 3.0),
                    (19.0, 10.0),
                    (13.0, 12.0),
                    (11.0, 18.0),
                    (5.0, 3.0),
                ],
            );
            l(pen, &[(13.0, 12.0), (18.0, 17.0)]);
        }
        SheetId::Scheduler => {
            let pts: Vec<(f32, f32)> = (0..=16)
                .map(|i| {
                    let a = std::f32::consts::PI * (1.0 + i as f32 / 16.0);
                    (12.0 + 8.0 * a.cos(), 17.0 + 8.0 * a.sin())
                })
                .collect();
            l(pen, &pts);
            l(pen, &[(12.0, 17.0), (16.0, 12.0)]);
        }
        SheetId::Power => l(
            pen,
            &[
                (13.0, 2.0),
                (4.0, 14.0),
                (11.0, 14.0),
                (10.0, 22.0),
                (19.0, 10.0),
                (12.0, 10.0),
                (13.0, 2.0),
            ],
        ),
        SheetId::Hardware => {
            pen.rect(x + 7.0, y + 7.0, 10.0, 10.0, c, w);
            for k in [10.0, 14.0] {
                l(pen, &[(k, 3.0), (k, 7.0)]);
                l(pen, &[(k, 17.0), (k, 21.0)]);
                l(pen, &[(3.0, k), (7.0, k)]);
                l(pen, &[(17.0, k), (21.0, k)]);
            }
        }
        SheetId::Vpn => {
            // A padlock: shackle over a body.
            let pts: Vec<(f32, f32)> = (0..=12)
                .map(|i| {
                    let a = std::f32::consts::PI * (1.0 + i as f32 / 12.0);
                    (12.0 + 5.0 * a.cos(), 10.0 + 5.0 * a.sin())
                })
                .collect();
            l(pen, &pts);
            l(pen, &[(7.0, 10.0), (7.0, 11.0)]);
            l(pen, &[(17.0, 10.0), (17.0, 11.0)]);
            pen.rect(x + 4.0, y + 11.0, 16.0, 10.0, c, w);
            l(pen, &[(12.0, 14.0), (12.0, 18.0)]);
        }
        SheetId::Nixos => {
            l(
                pen,
                &[
                    (12.0, 3.0),
                    (3.0, 8.0),
                    (12.0, 13.0),
                    (21.0, 8.0),
                    (12.0, 3.0),
                ],
            );
            l(pen, &[(3.0, 13.0), (12.0, 18.0), (21.0, 13.0)]);
        }
    }
}

fn title_block(pen: &mut Pen<'_>, p: &Panel, l: &Layout) {
    let c = pen.ink.ink;
    // Drawn in 1200 × 780 units, then moved to the layout's corner.
    let (tx, ty) = l.title_block();
    pen.shift = (tx - 830.0, ty - 650.0);
    pen.rect(830.0, 650.0, 340.0, 100.0, c, 1.2);
    let cell =
        |pen: &mut Pen<'_>, x: f32, y: f32, w: f32, h: f32, lab: &str, val: String, big: bool| {
            pen.rect(x, y, w, h, c, 1.0);
            pen.text(
                x + 6.0,
                y + 13.0,
                lab,
                10.0,
                LETTER,
                pen.ink.ink2,
                Align::Left,
            );
            if big {
                pen.text(x + 6.0, y + h - 8.0, val, 20.0, LETTER_BOLD, c, Align::Left);
            } else {
                pen.text(x + 6.0, y + h - 8.0, val, 13.0, FIG, c, Align::Left);
            }
        };
    cell(
        pen,
        830.0,
        650.0,
        220.0,
        44.0,
        "TITLE",
        p.sheet.name().into(),
        true,
    );
    cell(
        pen,
        1050.0,
        650.0,
        120.0,
        44.0,
        "SHEET",
        format!("{} / {}", p.sheet.number(), SheetId::ALL.len()),
        false,
    );
    let host = if p.pulse.host.is_empty() {
        "—".to_owned()
    } else {
        p.pulse.host.clone()
    };
    cell(pen, 830.0, 694.0, 150.0, 56.0, "HOST", host, false);
    cell(
        pen,
        980.0,
        694.0,
        70.0,
        56.0,
        "SCALE",
        "1 : 1".into(),
        false,
    );
    cell(
        pen,
        1050.0,
        694.0,
        120.0,
        56.0,
        "DRAWN BY",
        "sketch-panel".into(),
        false,
    );

    // Projection symbol and unit note.
    let (px, py) = l.projection_at();
    pen.shift = (0.0, 0.0);
    pen.polyline(
        &[
            (px, py - 14.0),
            (px + 34.0, py - 8.0),
            (px + 34.0, py + 8.0),
            (px, py + 14.0),
            (px, py - 14.0),
        ],
        c,
        1.1,
    );
    pen.dashed(px - 6.0, py, px + 40.0, py, pen.ink.ink2, 0.8);
    pen.circle(px + 70.0, py, 14.0, c, 1.1);
    pen.circle(px + 70.0, py, 7.0, c, 1.1);
    pen.dashed(px + 50.0, py, px + 90.0, py, pen.ink.ink2, 0.8);
    pen.label(px + 104.0, py - 4.0, "THIRD ANGLE PROJECTION", 12.0);
    pen.dim_label(px + 104.0, py + 12.0, "UNITS: GiB · MB/s · % · °C", 11.0);
}

fn header(pen: &mut Pen<'_>, name: &str, sub: &str) {
    let c = pen.ink.ink;
    pen.text(124.0, 74.0, name, 38.0, LETTER_BOLD, c, Align::Left);
    pen.dim_label(126.0, 96.0, sub, 13.0);
}

fn index_regions() -> Vec<(Rectangle, Hit)> {
    SheetId::ALL
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                rect(124.0, 150.0 + i as f32 * 40.0, 640.0, 40.0),
                Hit::Sheet(*s),
            )
        })
        .collect()
}

fn index(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>) {
    header(
        pen,
        "INDEX",
        "SHEET LIST · CLICK A ROW OR A SHEET ON THE LEFT",
    );
    let (x, y) = (124.0, 126.0);
    let c = pen.ink.ink;
    let rows_h = SheetId::ALL.len() as f32 * 40.0;
    pen.draw_rect(x, y, 640.0, 24.0 + rows_h, c, 1.2);
    pen.line(x, y + 24.0, x + 640.0, y + 24.0, c, 1.0);
    for (cx, h) in [
        (0.0, "SHEET"),
        (70.0, "TITLE"),
        (250.0, "CONTENT"),
        (560.0, "STATUS"),
    ] {
        pen.text(x + cx + 8.0, y + 17.0, h, 12.0, LETTER_BOLD, c, Align::Left);
    }
    for cx in [70.0, 250.0, 560.0] {
        pen.line(x + cx, y, x + cx, y + 24.0 + rows_h, c, 1.0);
    }
    let what = |s: SheetId| match s {
        SheetId::Index => "This list",
        SheetId::Pulse => "CPU, memory, network, sensors",
        SheetId::Backup => "Off-site runs and local snapshots",
        SheetId::Agent => "Computer-use session and approvals",
        SheetId::Scheduler => "sched_ext scheduler and mode",
        SheetId::Power => "Power profile, EPP, boost",
        SheetId::Vpn => "WireGuard tunnels and kill switch",
        SheetId::Hardware => "Devices in this machine",
        SheetId::Nixos => "Generation and flake inputs",
    };
    for (i, s) in SheetId::ALL.iter().enumerate() {
        let ry = y + 24.0 + i as f32 * 40.0;
        if i > 0 {
            pen.line(x, ry, x + 640.0, ry, pen.ink.ink3, 1.0);
        }
        if hover == Some(Hit::Sheet(*s)) {
            pen.hatch(x + 1.0, ry + 1.0, 638.0, 38.0, 9.0, pen.ink.ink3, 0.8);
        }
        let col = if *s == p.sheet { pen.ink.hi } else { c };
        pen.fig(
            x + 10.0,
            ry + 25.0,
            format!("S{}", i + 1),
            13.0,
            col,
            Align::Left,
        );
        icon(pen, *s, x + 36.0, ry + 8.0, col);
        pen.text(
            x + 78.0,
            ry + 26.0,
            s.name(),
            17.0,
            LETTER_BOLD,
            col,
            Align::Left,
        );
        pen.label(x + 258.0, ry + 25.0, what(*s), 14.0);
        pen.text(x + 568.0, ry + 25.0, "ISSUED", 13.0, LETTER, c, Align::Left);
    }
    notes(
        pen,
        &[
            "CONTROLS THAT CHANGE THE SYSTEM ASK POLKIT FIRST.",
            "CLOSING THE WINDOW KEEPS THE PANEL RUNNING IN THE TRAY.",
        ],
    );
}

/// The NOTES block in the lower middle of the sheet.
pub fn notes(pen: &mut Pen<'_>, lines: &[&str]) {
    // Notes have a fixed place on the sheet, whatever zone is being drawn.
    if pen.zone.is_some_and(|(a, _)| a >= SPLIT) {
        return;
    }
    let saved = (pen.shift, pen.zone);
    pen.shift = (0.0, 0.0);
    pen.zone = None;
    let (x, y) = pen.notes_at;
    pen.title(x, y - 12.0, "NOTES");
    for (i, l) in lines.iter().enumerate() {
        let yy = y + 6.0 + i as f32 * 18.0;
        let c = pen.ink.ink;
        pen.fig(x, yy, format!("{}.", i + 1), 12.0, c, Align::Left);
        pen.label(x + 20.0, yy, *l, 12.5);
    }
    (pen.shift, pen.zone) = saved;
}

/// A ruled table with a header row; returns its height. `cols` are the left
/// offsets of each column; the last column runs to `w`.
#[allow(clippy::too_many_arguments)]
pub fn table(
    pen: &mut Pen<'_>,
    x: f32,
    y: f32,
    w: f32,
    cols: &[f32],
    headers: &[&str],
    rows: &[Vec<String>],
    row_h: f32,
    hi_row: Option<usize>,
) -> f32 {
    let ink = pen.ink;
    let n = rows.len().max(1);
    let h = 24.0 + n as f32 * row_h;
    pen.draw_rect(x, y, w, h, ink.ink, 1.2);
    pen.line(x, y + 24.0, x + w, y + 24.0, ink.ink, 1.0);
    for c in &cols[1..] {
        pen.line(x + c, y, x + c, y + h, ink.ink, 1.0);
    }
    for (c, t) in cols.iter().zip(headers) {
        pen.title(x + c + 6.0, y + 17.0, *t);
    }
    for (i, row) in rows.iter().enumerate() {
        let ry = y + 24.0 + i as f32 * row_h;
        if i > 0 {
            pen.line(x, ry, x + w, ry, ink.ink3, 1.0);
        }
        let col = if hi_row == Some(i) { ink.hi } else { ink.ink };
        for (k, cell) in row.iter().enumerate() {
            let cx = cols.get(k).copied().unwrap_or(0.0);
            let next = cols.get(k + 1).copied().unwrap_or(w);
            let max_chars = (((next - cx) - 10.0) / 6.0).max(3.0) as usize;
            let text: String = if cell.chars().count() > max_chars {
                cell.chars()
                    .take(max_chars.saturating_sub(1))
                    .chain(['…'])
                    .collect()
            } else {
                cell.clone()
            };
            pen.text(
                x + cx + 6.0,
                ry + row_h / 2.0 + 4.5,
                text,
                12.5,
                LETTER,
                col,
                Align::Left,
            );
        }
    }
    h
}

/// Rotary selector switch: a pole on the left and one throw per label on an arc.
pub mod rotary {
    use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};

    pub fn throw(sw: (f32, f32, f32), n: usize, i: usize) -> (f32, f32) {
        let (cx, cy, r) = sw;
        let step = if n > 5 { 15.0 } else { 20.0 };
        let a = (-(n as f32 - 1.0) * step / 2.0 + i as f32 * step).to_radians();
        (cx + r * a.cos(), cy + r * a.sin())
    }

    pub fn draw(
        pen: &mut Pen<'_>,
        sw: (f32, f32, f32),
        labels: &[String],
        active: usize,
        hover: Option<usize>,
        enabled: bool,
    ) {
        let ink = pen.ink;
        let (cx, cy, _) = sw;
        pen.line(cx - 36.0, cy, cx - 6.0, cy, ink.ink, 1.2);
        pen.terminal(cx - 36.0, cy, 3.0, ink.ink);
        for (i, lab) in labels.iter().enumerate() {
            let (x, y) = throw(sw, labels.len(), i);
            let act = i == active && enabled;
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
            let f = if hover == Some(i) {
                LETTER_BOLD
            } else {
                LETTER
            };
            pen.text(x + 28.0, y + 4.5, lab.clone(), 14.0, f, c, Align::Left);
        }
        if enabled && active < labels.len() {
            let (x, y) = throw(sw, labels.len(), active);
            let (dx, dy) = (x - cx, y - cy);
            let len = (dx * dx + dy * dy).sqrt().max(1.0);
            pen.line(
                cx,
                cy,
                cx + dx * (len - 8.0) / len,
                cy + dy * (len - 8.0) / len,
                ink.hi,
                2.6,
            );
        }
        pen.terminal(cx, cy, 6.0, ink.ink);
    }
}
