//! Drawn controls for the Backup sheet's forms: buttons, typed fields,
//! counters and a check box, in the sheet's own pen.

use iced::Rectangle;

use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};

/// How a button looks: the main action, a plain one, or one that is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Main,
    Plain,
    Off,
}

pub fn button(pen: &mut Pen<'_>, r: Rectangle, label: &str, look: Look, hover: bool) {
    let ink = pen.ink;
    let cx = r.x + r.width / 2.0;
    let by = r.y + r.height / 2.0 + 5.0;
    match look {
        Look::Main => {
            pen.fill_rect(
                r.x,
                r.y,
                r.width,
                r.height,
                if hover { ink.ink } else { ink.hi },
            );
            pen.text(cx, by, label, 13.5, LETTER_BOLD, ink.paper, Align::Center);
        }
        Look::Plain => {
            if hover {
                pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.8);
            }
            pen.rect(r.x, r.y, r.width, r.height, ink.ink, 1.2);
            pen.text(cx, by, label, 13.5, LETTER_BOLD, ink.ink, Align::Center);
        }
        Look::Off => {
            pen.dashed_rect(r.x, r.y, r.width, r.height, ink.ink2, 1.0);
            pen.text(cx, by, label, 13.5, LETTER_BOLD, ink.ink2, Align::Center);
        }
    }
}

/// Keeps the end of `s` that fits in `chars` characters.
fn tail(s: &str, chars: usize) -> String {
    let n = s.chars().count();
    if n <= chars {
        s.to_owned()
    } else {
        std::iter::once('…')
            .chain(s.chars().skip(n + 1 - chars))
            .collect()
    }
}

pub struct FieldLook<'a> {
    pub label: &'a str,
    pub value: &'a str,
    pub secret: bool,
    pub example: &'a str,
    pub focused: bool,
    pub hover: bool,
}

pub fn field(pen: &mut Pen<'_>, r: Rectangle, f: FieldLook<'_>) {
    let ink = pen.ink;
    pen.text(r.x, r.y - 5.0, f.label, 10.5, LETTER, ink.ink2, Align::Left);
    if f.hover && !f.focused {
        pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.8);
    }
    pen.rect(
        r.x,
        r.y,
        r.width,
        r.height,
        if f.focused { ink.hi } else { ink.ink },
        if f.focused { 1.6 } else { 1.0 },
    );
    let fits = ((r.width - 16.0) / 7.8).max(4.0) as usize;
    let shown = if f.secret {
        "•".repeat(f.value.chars().count())
    } else {
        f.value.to_owned()
    };
    let by = r.y + r.height / 2.0 + 4.5;
    if shown.is_empty() && !f.focused {
        pen.fig(r.x + 8.0, by, f.example, 12.0, ink.ink3, Align::Left);
    } else {
        let t = tail(&shown, fits);
        let w = t.chars().count() as f32 * 7.8;
        pen.fig(r.x + 8.0, by, t, 13.0, ink.ink, Align::Left);
        if f.focused {
            let x = r.x + 9.0 + w;
            pen.line(x, r.y + 5.0, x, r.y + r.height - 5.0, ink.hi, 1.4);
        }
    }
}

/// The three parts of a counter at `(x, y)`: minus, value, plus.
pub fn counter_rects(x: f32, y: f32) -> [Rectangle; 3] {
    [
        super::super::rect(x, y, 26.0, 26.0),
        super::super::rect(x + 30.0, y, 58.0, 26.0),
        super::super::rect(x + 92.0, y, 26.0, 26.0),
    ]
}

/// A number with − and + boxes; `hover` is the part under the pointer.
#[allow(clippy::too_many_arguments)]
pub fn counter(
    pen: &mut Pen<'_>,
    x: f32,
    y: f32,
    label: &str,
    value: u32,
    unit: &str,
    focused: bool,
    hover: Option<usize>,
) {
    let ink = pen.ink;
    let [minus, mid, plus] = counter_rects(x, y);
    pen.text(x, y - 6.0, label, 10.5, LETTER_BOLD, ink.ink, Align::Left);
    for (i, (r, sign)) in [(minus, "−"), (plus, "+")].into_iter().enumerate() {
        if hover == Some(i * 2) {
            pen.hatch(r.x, r.y, r.width, r.height, 6.0, ink.ink3, 0.8);
        }
        pen.rect(r.x, r.y, r.width, r.height, ink.ink, 1.0);
        pen.text(
            r.x + 13.0,
            r.y + 19.0,
            sign,
            17.0,
            LETTER_BOLD,
            ink.ink,
            Align::Center,
        );
    }
    if hover == Some(1) && !focused {
        pen.hatch(mid.x, mid.y, mid.width, mid.height, 7.0, ink.ink3, 0.8);
    }
    pen.rect(
        mid.x,
        mid.y,
        mid.width,
        mid.height,
        if focused { ink.hi } else { ink.ink },
        if focused { 1.6 } else { 1.0 },
    );
    pen.fig(
        mid.x + mid.width / 2.0,
        mid.y + 18.0,
        value.to_string(),
        14.0,
        if focused { ink.hi } else { ink.ink },
        Align::Center,
    );
    pen.text(x, y + 40.0, unit, 10.5, LETTER, ink.ink2, Align::Left);
}

pub fn check(pen: &mut Pen<'_>, r: Rectangle, on: bool, label: &str, hover: bool) {
    let ink = pen.ink;
    let b = 14.0;
    let y = r.y + (r.height - b) / 2.0;
    if hover {
        pen.hatch(r.x, y, b, b, 4.0, ink.ink3, 0.8);
    }
    pen.rect(r.x, y, b, b, if on { ink.hi } else { ink.ink }, 1.2);
    if on {
        pen.line(r.x + 3.0, y + 7.5, r.x + 6.0, y + 11.0, ink.hi, 1.8);
        pen.line(r.x + 6.0, y + 11.0, r.x + 11.5, y + 3.0, ink.hi, 1.8);
    }
    pen.text(
        r.x + b + 8.0,
        y + 11.5,
        label,
        12.5,
        LETTER_BOLD,
        if on { ink.ink } else { ink.hi },
        Align::Left,
    );
}

/// One selectable row of a list, with a radio mark.
pub fn row(pen: &mut Pen<'_>, r: Rectangle, text: &str, tag: &str, chosen: bool, hover: bool) {
    let ink = pen.ink;
    if hover && !chosen {
        pen.hatch(r.x, r.y, r.width, r.height, 8.0, ink.ink3, 0.8);
    }
    pen.rect(
        r.x,
        r.y,
        r.width,
        r.height,
        if chosen { ink.hi } else { ink.ink3 },
        if chosen { 1.5 } else { 1.0 },
    );
    let cy = r.y + r.height / 2.0;
    if chosen {
        pen.fill_circle(r.x + 14.0, cy, 4.5, ink.hi);
    } else {
        pen.circle(r.x + 14.0, cy, 4.5, ink.ink, 1.0);
    }
    pen.fig(
        r.x + 28.0,
        cy + 4.5,
        text,
        12.5,
        if chosen { ink.hi } else { ink.ink },
        Align::Left,
    );
    pen.text(
        r.x + r.width - 8.0,
        cy + 4.5,
        tag,
        11.0,
        LETTER,
        ink.ink2,
        Align::Right,
    );
}

/// Wraps `s` into lines of at most `width` characters at spaces, keeping
/// each line's indentation.
pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in s.lines() {
        let body = para.trim_start();
        let indent = &para[..para.len() - body.len()];
        let mut line = indent.to_owned();
        for word in body.split(' ').filter(|w| !w.is_empty()) {
            let used = line.trim_start().chars().count();
            if used > 0 && line.chars().count() + 1 + word.chars().count() > width {
                out.push(std::mem::replace(&mut line, indent.to_owned()));
            }
            if !line.trim_start().is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        out.push(line);
    }
    out
}

/// Lines of Nix in the right-hand zone; returns the y after the last line.
pub fn listing(pen: &mut Pen<'_>, x: f32, mut y: f32, lines: &[String], bottom: f32) -> f32 {
    let ink = pen.ink;
    for l in lines {
        for part in wrap(l, 50) {
            if y > bottom {
                pen.fig(x, y, "…", 11.0, ink.ink2, Align::Left);
                return y + 15.0;
            }
            pen.fig(x, y, part, 11.0, ink.ink, Align::Left);
            y += 15.0;
        }
    }
    y
}

pub fn status(pen: &mut Pen<'_>, y: f32, working: Option<&str>, status: Option<&(String, bool)>) {
    let ink = pen.ink;
    if let Some(w) = working {
        pen.text(124.0, y, w, 13.0, LETTER_BOLD, ink.ink2, Align::Left);
        return;
    }
    if let Some((text, failed)) = status {
        let (mark, c) = if *failed {
            ("REFUSED", ink.hi)
        } else {
            ("DONE", ink.ink)
        };
        let lines = wrap(&format!("{mark} · {}", text.to_uppercase()), 96);
        for (i, l) in lines.iter().take(2).enumerate() {
            pen.text(
                124.0,
                y + i as f32 * 16.0,
                l.clone(),
                12.5,
                LETTER_BOLD,
                c,
                Align::Left,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_trims() {
        assert_eq!(wrap("aa bb cc", 5), vec!["aa bb", "cc"]);
        assert_eq!(wrap("  keep = 1;", 40), vec!["  keep = 1;"]);
        assert_eq!(tail("abcdef", 4), "…def");
    }
}
