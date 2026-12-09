//! Vellum drawing vocabulary: palette, fonts, and a `Pen` that draws in sheet
//! coordinates (a fixed 1200 × 780 design space) onto an iced canvas frame.

// Drawing calls take position, size, and style together, like a plotter command.
#![allow(clippy::too_many_arguments)]

use iced::alignment;
use iced::widget::canvas::{self, Frame, LineCap, LineDash, Path, Stroke, Text};
use iced::{Color, Font, Pixels, Point, Rectangle, Size, Vector, font};

/// Drawing-film palette: pale blue-grey paper, navy ink, red markup.
#[derive(Debug, Clone, Copy)]
pub struct Ink {
    pub paper: Color,
    pub ink: Color,
    pub ink2: Color,
    pub ink3: Color,
    pub hi: Color,
    pub grid: Color,
}

pub const VELLUM: Ink = Ink {
    paper: rgb(0xEE, 0xF3, 0xF6),
    ink: rgb(0x1D, 0x35, 0x57),
    ink2: rgba(0x1D, 0x35, 0x57, 0.60),
    ink3: rgba(0x1D, 0x35, 0x57, 0.20),
    hi: rgb(0xD1, 0x36, 0x1B),
    grid: rgba(0x1D, 0x35, 0x57, 0.07),
};

/// Night finish: plotter pen on dark film.
pub const PLOTTER: Ink = Ink {
    paper: rgb(0x0C, 0x11, 0x17),
    ink: rgb(0x9F, 0xE6, 0xFF),
    ink2: rgba(0x9F, 0xE6, 0xFF, 0.55),
    ink3: rgba(0x9F, 0xE6, 0xFF, 0.20),
    hi: rgb(0xFF, 0xB0, 0x20),
    grid: rgba(0x9F, 0xE6, 0xFF, 0.05),
};

impl Ink {
    /// Blends two finishes; `t = 0` is `a`, `t = 1` is `b`.
    pub fn mix(a: Ink, b: Ink, t: f32) -> Ink {
        let m = |x: Color, y: Color| Color {
            r: x.r + (y.r - x.r) * t,
            g: x.g + (y.g - x.g) * t,
            b: x.b + (y.b - x.b) * t,
            a: x.a + (y.a - x.a) * t,
        };
        Ink {
            paper: m(a.paper, b.paper),
            ink: m(a.ink, b.ink),
            ink2: m(a.ink2, b.ink2),
            ink3: m(a.ink3, b.ink3),
            hi: m(a.hi, b.hi),
            grid: m(a.grid, b.grid),
        }
    }

    pub fn for_dark(t: f32) -> Ink {
        Ink::mix(VELLUM, PLOTTER, t.clamp(0.0, 1.0))
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// Technical lettering for labels and titles.
pub const LETTER: Font = Font {
    family: font::Family::Name("Barlow Condensed"),
    weight: font::Weight::Medium,
    ..Font::DEFAULT
};

/// Heavier lettering for detail titles and the sheet name.
pub const LETTER_BOLD: Font = Font {
    family: font::Family::Name("Barlow Condensed"),
    weight: font::Weight::Semibold,
    ..Font::DEFAULT
};

/// Figures: every number on the sheet.
pub const FIG: Font = Font {
    family: font::Family::Name("B612 Mono"),
    ..Font::DEFAULT
};

pub const FONT_BYTES: [&[u8]; 3] = [
    include_bytes!("../assets/fonts/BarlowCondensed-Medium.ttf"),
    include_bytes!("../assets/fonts/BarlowCondensed-SemiBold.ttf"),
    include_bytes!("../assets/fonts/B612Mono-Regular.ttf"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Maps sheet coordinates to frame pixels and draws with the palette.
pub struct Pen<'a> {
    pub frame: &'a mut Frame,
    pub ink: Ink,
    scale: f32,
    origin: Vector,
    /// Draw-in progress in `0..=1`; strokes made with [`Pen::draw_line`] are trimmed to it.
    pub progress: f32,
    /// Offset added to every sheet coordinate (moves a zone of the sheet).
    pub shift: (f32, f32),
    /// When set, only primitives whose left edge lies in `[from, to)` are drawn.
    pub zone: Option<(f32, f32)>,
    /// Where the NOTES block goes, in unshifted sheet coordinates.
    pub notes_at: (f32, f32),
}

/// The transform from the sheet's design space into a canvas of `size`.
#[derive(Debug, Clone, Copy)]
pub struct Fit {
    pub scale: f32,
    pub origin: Vector,
}

impl Fit {
    pub fn new(size: Size, design_w: f32, design_h: f32) -> Self {
        let scale = (size.width / design_w)
            .min(size.height / design_h)
            .max(0.01);
        let origin = Vector::new(
            (size.width - design_w * scale) / 2.0,
            (size.height - design_h * scale) / 2.0,
        );
        Self { scale, origin }
    }

    /// Converts a canvas-local point back into sheet coordinates.
    pub fn to_sheet(self, p: Point) -> Point {
        Point::new(
            (p.x - self.origin.x) / self.scale,
            (p.y - self.origin.y) / self.scale,
        )
    }
}

impl<'a> Pen<'a> {
    pub fn new(frame: &'a mut Frame, ink: Ink, fit: Fit) -> Self {
        Self {
            frame,
            ink,
            scale: fit.scale,
            origin: fit.origin,
            progress: 1.0,
            shift: (0.0, 0.0),
            zone: None,
            notes_at: (500.0, 680.0),
        }
    }

    /// Whether a primitive starting at sheet x-coordinate `x` belongs to the current zone.
    fn keep(&self, x: f32) -> bool {
        self.zone.is_none_or(|(a, b)| x >= a && x < b)
    }

    pub fn p(&self, x: f32, y: f32) -> Point {
        Point::new(
            self.origin.x + (x + self.shift.0) * self.scale,
            self.origin.y + (y + self.shift.1) * self.scale,
        )
    }

    fn stroke(&self, color: Color, width: f32) -> Stroke<'static> {
        Stroke::default()
            .with_color(color)
            .with_width((width * self.scale).max(0.6))
            .with_line_cap(LineCap::Round)
    }

    fn stroke_dashed(&self, color: Color, width: f32, dash: &'static [f32]) -> Stroke<'static> {
        let mut s = self.stroke(color, width);
        s.line_cap = LineCap::Butt;
        s.line_dash = LineDash {
            segments: dash,
            offset: 0,
        };
        s
    }

    /// Paper with the fine drafting grid, filling the whole frame.
    pub fn paper(&mut self, bounds: Size) {
        self.frame
            .fill_rectangle(Point::ORIGIN, bounds, self.ink.paper);
        let step = 20.0 * self.scale;
        if step < 4.0 {
            return;
        }
        let grid = self.stroke(self.ink.grid, 1.0 / self.scale);
        let mut x = self.origin.x.rem_euclid(step);
        while x < bounds.width {
            self.frame.stroke(
                &Path::line(Point::new(x, 0.0), Point::new(x, bounds.height)),
                grid,
            );
            x += step;
        }
        let mut y = self.origin.y.rem_euclid(step);
        while y < bounds.height {
            self.frame.stroke(
                &Path::line(Point::new(0.0, y), Point::new(bounds.width, y)),
                grid,
            );
            y += step;
        }
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, w: f32) {
        if !self.keep(x1.min(x2)) {
            return;
        }
        let s = self.stroke(color, w);
        self.frame
            .stroke(&Path::line(self.p(x1, y1), self.p(x2, y2)), s);
    }

    /// A line that draws itself in as `progress` goes from 0 to 1.
    pub fn draw_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, w: f32) {
        let t = self.progress.clamp(0.0, 1.0);
        if t <= 0.0 {
            return;
        }
        self.line(x1, y1, x1 + (x2 - x1) * t, y1 + (y2 - y1) * t, color, w);
    }

    pub fn dashed(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, w: f32) {
        if !self.keep(x1.min(x2)) {
            return;
        }
        let s = self.stroke_dashed(color, w, &[4.0, 3.0]);
        self.frame
            .stroke(&Path::line(self.p(x1, y1), self.p(x2, y2)), s);
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, sw: f32) {
        if !self.keep(x) {
            return;
        }
        let s = self.stroke(color, sw);
        let path = Path::rectangle(self.p(x, y), Size::new(w * self.scale, h * self.scale));
        self.frame.stroke(&path, s);
    }

    /// A rectangle whose four edges draw themselves in.
    pub fn draw_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, sw: f32) {
        self.draw_line(x, y, x + w, y, color, sw);
        self.draw_line(x + w, y, x + w, y + h, color, sw);
        self.draw_line(x + w, y + h, x, y + h, color, sw);
        self.draw_line(x, y + h, x, y, color, sw);
    }

    pub fn dashed_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, sw: f32) {
        if !self.keep(x) {
            return;
        }
        let s = self.stroke_dashed(color, sw, &[4.0, 3.0]);
        let path = Path::rectangle(self.p(x, y), Size::new(w * self.scale, h * self.scale));
        self.frame.stroke(&path, s);
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        if !self.keep(x) {
            return;
        }
        self.frame.fill_rectangle(
            self.p(x, y),
            Size::new(w * self.scale, h * self.scale),
            color,
        );
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Color, sw: f32) {
        if !self.keep(cx) {
            return;
        }
        let s = self.stroke(color, sw);
        self.frame
            .stroke(&Path::circle(self.p(cx, cy), r * self.scale), s);
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        if !self.keep(cx) {
            return;
        }
        self.frame
            .fill(&Path::circle(self.p(cx, cy), r * self.scale), color);
    }

    /// An open contact: paper-filled circle with an ink rim.
    pub fn terminal(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        self.fill_circle(cx, cy, r, self.ink.paper);
        self.circle(cx, cy, r, color, 1.3);
    }

    pub fn polyline(&mut self, pts: &[(f32, f32)], color: Color, w: f32) {
        if !self.keep(pts.iter().map(|p| p.0).fold(f32::MAX, f32::min)) {
            return;
        }
        if pts.len() < 2 {
            return;
        }
        let path = Path::new(|b| {
            b.move_to(self.p(pts[0].0, pts[0].1));
            for &(x, y) in &pts[1..] {
                b.line_to(self.p(x, y));
            }
        });
        let s = self.stroke(color, w);
        self.frame.stroke(&path, s);
    }

    pub fn fill_poly(&mut self, pts: &[(f32, f32)], color: Color) {
        if !self.keep(pts.iter().map(|p| p.0).fold(f32::MAX, f32::min)) {
            return;
        }
        if pts.len() < 3 {
            return;
        }
        let path = Path::new(|b| {
            b.move_to(self.p(pts[0].0, pts[0].1));
            for &(x, y) in &pts[1..] {
                b.line_to(self.p(x, y));
            }
            b.close();
        });
        self.frame.fill(&path, color);
    }

    /// 45° section hatching clipped to a rectangle.
    pub fn hatch(&mut self, x: f32, y: f32, w: f32, h: f32, spacing: f32, color: Color, sw: f32) {
        self.hatch_dir(x, y, w, h, spacing, color, sw, false);
    }

    /// Cross-hatching (used for caches and shared regions).
    pub fn cross(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        self.hatch_dir(x, y, w, h, 7.0, color, 0.9, false);
        self.hatch_dir(x, y, w, h, 7.0, color, 0.9, true);
    }

    fn hatch_dir(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        spacing: f32,
        color: Color,
        sw: f32,
        flip: bool,
    ) {
        if !self.keep(x) {
            return;
        }
        if w <= 0.5 || h <= 0.5 {
            return;
        }
        let s = self.stroke(color, sw);
        // Lines x - y = c (or x + y = c when flipped), clipped to the rectangle.
        let mut k = -h;
        while k < w {
            let (a, b) = if flip {
                ((x + k, y), (x + k + h, y + h))
            } else {
                ((x + k, y + h), (x + k + h, y))
            };
            if let Some((p, q)) = clip_segment(a, b, x, y, x + w, y + h) {
                self.frame
                    .stroke(&Path::line(self.p(p.0, p.1), self.p(q.0, q.1)), s);
            }
            k += spacing;
        }
    }

    /// Text whose `y` is the baseline, as on a drawing.
    pub fn text(
        &mut self,
        x: f32,
        y: f32,
        s: impl Into<String>,
        size: f32,
        font: Font,
        color: Color,
        align: Align,
    ) {
        if !self.keep(x) {
            return;
        }
        let (ax, px) = match align {
            Align::Left => (iced::widget::text::Alignment::Left, x),
            Align::Center => (iced::widget::text::Alignment::Center, x),
            Align::Right => (iced::widget::text::Alignment::Right, x),
        };
        self.frame.fill_text(Text {
            content: s.into(),
            position: self.p(px, y + size * 0.24),
            color,
            size: Pixels(size * self.scale),
            font,
            align_x: ax,
            align_y: alignment::Vertical::Bottom,
            ..Text::default()
        });
    }

    pub fn label(&mut self, x: f32, y: f32, s: impl Into<String>, size: f32) {
        let c = self.ink.ink;
        self.text(x, y, s, size, LETTER, c, Align::Left);
    }

    pub fn dim_label(&mut self, x: f32, y: f32, s: impl Into<String>, size: f32) {
        let c = self.ink.ink2;
        self.text(x, y, s, size, LETTER, c, Align::Left);
    }

    pub fn title(&mut self, x: f32, y: f32, s: impl Into<String>) {
        let c = self.ink.ink;
        self.text(x, y, s, 14.0, LETTER_BOLD, c, Align::Left);
    }

    pub fn fig(
        &mut self,
        x: f32,
        y: f32,
        s: impl Into<String>,
        size: f32,
        color: Color,
        align: Align,
    ) {
        self.text(x, y, s, size, FIG, color, align);
    }

    /// Filled arrowhead with its tip at `(x, y)`, pointing along `(dx, dy)`.
    pub fn arrowhead(&mut self, x: f32, y: f32, dx: f32, dy: f32, color: Color) {
        let len = (dx * dx + dy * dy).sqrt().max(1e-3);
        let (ux, uy) = (dx / len, dy / len);
        let (l, w) = (9.0, 3.0);
        let bx = x - ux * l;
        let by = y - uy * l;
        self.fill_poly(
            &[
                (x, y),
                (bx - uy * w, by + ux * w),
                (bx + uy * w, by - ux * w),
            ],
            color,
        );
    }

    /// Horizontal dimension: extension lines from `ext_y`, arrowed line at `y`, label above.
    pub fn dim_h(&mut self, x1: f32, x2: f32, y: f32, ext_y: f32, label: &str) {
        let (c, c2) = (self.ink.ink, self.ink.ink2);
        self.line(x1, ext_y, x1, y + 5.0, c2, 0.8);
        self.line(x2, ext_y, x2, y + 5.0, c2, 0.8);
        if x2 - x1 > 20.0 {
            self.line(x1, y, x2, y, c, 0.9);
            self.arrowhead(x1, y, -1.0, 0.0, c);
            self.arrowhead(x2, y, 1.0, 0.0, c);
        } else {
            self.line(x1 - 18.0, y, x2 + 18.0, y, c, 0.9);
            self.arrowhead(x1, y, 1.0, 0.0, c);
            self.arrowhead(x2, y, -1.0, 0.0, c);
        }
        self.fig((x1 + x2) / 2.0, y - 5.0, label, 12.0, c, Align::Center);
    }

    /// Numbered callout balloon with a leader to `(tx, ty)`.
    pub fn balloon(&mut self, x: f32, y: f32, n: u32, tx: f32, ty: f32) {
        let (c, c2) = (self.ink.ink, self.ink.ink2);
        self.line(x, y, tx, ty, c2, 0.9);
        self.fill_circle(tx, ty, 2.0, c);
        self.fill_circle(x, y, 11.0, self.ink.paper);
        self.circle(x, y, 11.0, c, 1.1);
        self.fig(x, y + 4.5, n.to_string(), 12.0, c, Align::Center);
    }

    /// Single-pole switch symbol; returns nothing, hit-testing is done by the caller.
    pub fn spst(&mut self, x: f32, y: f32, closed: f32, label: &str, on_label: &str) {
        let (c, hi) = (self.ink.ink, self.ink.hi);
        self.line(x - 10.0, y, x, y, c, 1.2);
        self.line(x + 37.0, y, x + 46.0, y, c, 1.2);
        let ang = (-28.0_f32 * (1.0 - closed)).to_radians();
        let col = if closed > 0.5 { hi } else { c };
        self.line(x, y, x + 34.0 * ang.cos(), y + 34.0 * ang.sin(), col, 2.2);
        self.terminal(x, y, 3.0, c);
        self.terminal(x + 34.0, y, 3.0, c);
        let tc = if closed > 0.5 { hi } else { c };
        self.text(
            x + 54.0,
            y + 4.5,
            format!("{label} {on_label}"),
            13.0,
            LETTER,
            tc,
            Align::Left,
        );
    }
}

/// Liang–Barsky clipping of segment `a`–`b` to an axis-aligned box.
fn clip_segment(
    a: (f32, f32),
    b: (f32, f32),
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) -> Option<((f32, f32), (f32, f32))> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
    for (p, q) in [
        (-dx, a.0 - x0),
        (dx, x1 - a.0),
        (-dy, a.1 - y0),
        (dy, y1 - a.1),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
        }
    }
    (t0 < t1).then_some((
        (a.0 + t0 * dx, a.1 + t0 * dy),
        (a.0 + t1 * dx, a.1 + t1 * dy),
    ))
}

/// Builds geometry for one canvas draw.
pub fn frame(renderer: &iced::Renderer, bounds: Rectangle) -> Frame {
    canvas::Frame::new(renderer, bounds.size())
}
