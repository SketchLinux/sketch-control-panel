//! Sheet 6: Power. Power profile as a pointer on a scale, governor and EPP as
//! rotary switches, frequency limits as a dimensioned scale with cap presets,
//! boost as a switch, clocks per policy as a section, and the battery cell.

use iced::Rectangle;

use super::{header, notes, rect, rotary, table};
use crate::app::{Hit, Panel};
use crate::pen::{Align, LETTER, LETTER_BOLD, Pen};

/// Frequency cap presets, as fractions of the hardware maximum.
pub const CAPS: [f32; 4] = [1.0, 0.85, 0.7, 0.5];

const PX0: f32 = 150.0;
const PX1: f32 = 430.0;
const PY: f32 = 196.0;
const GOV: (f32, f32, f32) = (160.0, 318.0, 72.0);
const EPP: (f32, f32, f32) = (160.0, 548.0, 72.0);
const FX0: f32 = 520.0;
const FX1: f32 = 780.0;
const FY: f32 = 200.0;
const BOOST: (f32, f32) = (520.0, 300.0);

fn detent(i: usize, n: usize) -> f32 {
    if n <= 1 {
        (PX0 + PX1) / 2.0
    } else {
        PX0 + i as f32 * (PX1 - PX0) / (n - 1) as f32
    }
}

fn cap_box(i: usize) -> Rectangle {
    rect(FX0 + i as f32 * 68.0, 236.0, 60.0, 38.0)
}

pub fn regions(p: &Panel) -> Vec<(Rectangle, Hit)> {
    let Some(s) = &p.power else { return Vec::new() };
    let mut v = Vec::new();
    for i in 0..s.profiles.len() {
        let x = detent(i, s.profiles.len());
        v.push((rect(x - 44.0, PY - 30.0, 88.0, 66.0), Hit::Profile(i)));
    }
    for i in 0..s.governors.len() {
        let (x, y) = rotary::throw(GOV, s.governors.len(), i);
        v.push((rect(x - 8.0, y - 12.0, 150.0, 24.0), Hit::Governor(i)));
    }
    for i in 0..s.epps.len() {
        let (x, y) = rotary::throw(EPP, s.epps.len(), i);
        v.push((rect(x - 8.0, y - 12.0, 190.0, 24.0), Hit::Epp(i)));
    }
    if s.hw_max_khz > 0 {
        for i in 0..CAPS.len() {
            v.push((cap_box(i), Hit::MaxFreq(i)));
        }
    }
    if s.boost.is_some() {
        v.push((
            rect(BOOST.0 - 14.0, BOOST.1 - 18.0, 160.0, 32.0),
            Hit::Boost,
        ));
    }
    v
}

fn ghz(khz: u64) -> String {
    format!("{:.2}", khz as f64 / 1e6)
}

pub fn cap_khz(hw_min: u64, hw_max: u64, i: usize) -> u64 {
    let f = CAPS.get(i).copied().unwrap_or(1.0);
    let k = (hw_max as f64 * f as f64 / 100_000.0).round() as u64 * 100_000;
    if i == 0 {
        hw_max
    } else {
        k.clamp(hw_min, hw_max)
    }
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>) {
    let ink = pen.ink;
    let Some(s) = &p.power else {
        header(pen, "POWER", "READING CPUFREQ…");
        return;
    };
    header(
        pen,
        "POWER",
        &format!(
            "{} · {}{}",
            s.driver.to_uppercase(),
            s.pstate_status
                .as_deref()
                .map(|m| format!("MODE {} · ", m.to_uppercase()))
                .unwrap_or_default(),
            if s.ppd {
                "POWER-PROFILES-DAEMON"
            } else {
                "NO PROFILE DAEMON"
            }
        ),
    );

    // ---- P1: profile ----
    pen.title(124.0, 136.0, "P1 — POWER PROFILE");
    if s.profiles.is_empty() {
        pen.dim_label(124.0, 160.0, "POWER-PROFILES-DAEMON IS NOT RUNNING", 12.0);
    } else {
        pen.draw_line(PX0, PY, PX1, PY, ink.ink, 1.4);
        for k in 0..=20 {
            let x = PX0 + k as f32 * (PX1 - PX0) / 20.0;
            pen.line(
                x,
                PY,
                x,
                PY + if k % 10 == 0 { 12.0 } else { 5.0 },
                ink.ink,
                1.0,
            );
        }
        for (i, prof) in s.profiles.iter().enumerate() {
            let x = detent(i, s.profiles.len());
            let act = s.active_profile.as_deref() == Some(prof.as_str());
            let f = if hover == Some(Hit::Profile(i)) {
                LETTER_BOLD
            } else {
                LETTER
            };
            pen.text(
                x,
                PY + 30.0,
                prof.to_uppercase(),
                14.0,
                f,
                if act { ink.hi } else { ink.ink },
                Align::Center,
            );
            if act {
                pen.fill_poly(
                    &[(x, PY - 3.0), (x - 8.0, PY - 17.0), (x + 8.0, PY - 17.0)],
                    ink.hi,
                );
            }
        }
    }

    // ---- S2 governor, S3 EPP ----
    pen.title(124.0, 262.0, "S2 — GOVERNOR");
    let gov_active = s
        .governors
        .iter()
        .position(|g| *g == s.governor)
        .unwrap_or(usize::MAX);
    let ghov = match hover {
        Some(Hit::Governor(i)) => Some(i),
        _ => None,
    };
    let glabels: Vec<String> = s.governors.iter().map(|g| g.to_uppercase()).collect();
    rotary::draw(pen, GOV, &glabels, gov_active, ghov, !glabels.is_empty());

    pen.title(124.0, 470.0, "S3 — ENERGY PERFORMANCE PREFERENCE");
    if s.epps.is_empty() {
        pen.dim_label(124.0, 494.0, "THIS DRIVER HAS NO EPP", 12.0);
    } else {
        let eact = s
            .epp
            .as_ref()
            .and_then(|e| s.epps.iter().position(|x| x == e))
            .unwrap_or(usize::MAX);
        let ehov = match hover {
            Some(Hit::Epp(i)) => Some(i),
            _ => None,
        };
        let elabels: Vec<String> = s
            .epps
            .iter()
            .map(|e| e.replace('_', " ").to_uppercase())
            .collect();
        rotary::draw(pen, EPP, &elabels, eact, ehov, true);
    }

    // ---- Detail B: frequency limits ----
    pen.title(500.0, 136.0, "DETAIL B — FREQUENCY LIMITS, GHz");
    if s.hw_max_khz > 0 {
        let (lo, hi) = (s.hw_min_khz as f32, s.hw_max_khz as f32);
        let xf = |k: u64| FX0 + (k as f32 - lo) / (hi - lo).max(1.0) * (FX1 - FX0);
        pen.draw_line(FX0, FY, FX1, FY, ink.ink, 1.4);
        let mut g = (s.hw_min_khz / 500_000 + 1) * 500_000;
        while g < s.hw_max_khz {
            let x = xf(g);
            let major = g % 1_000_000 == 0;
            pen.line(x, FY, x, FY + if major { 10.0 } else { 5.0 }, ink.ink, 1.0);
            if major {
                pen.fig(
                    x,
                    FY + 24.0,
                    format!("{}", g / 1_000_000),
                    10.0,
                    ink.ink2,
                    Align::Center,
                );
            }
            g += 500_000;
        }
        let (a, b) = (
            xf(s.min_khz.max(s.hw_min_khz)),
            xf(s.max_khz.min(s.hw_max_khz)),
        );
        pen.hatch(a, FY - 12.0, b - a, 12.0, 5.0, ink.ink, 1.0);
        pen.rect(a, FY - 12.0, b - a, 12.0, ink.ink, 1.0);
        pen.dim_h(
            a,
            b,
            FY - 26.0,
            FY - 12.0,
            &format!("{}–{}", ghz(s.min_khz), ghz(s.max_khz)),
        );
        for (i, frac) in CAPS.iter().enumerate() {
            let r = cap_box(i);
            let k = cap_khz(s.hw_min_khz, s.hw_max_khz, i);
            let act = s.max_khz.abs_diff(k) < 60_000;
            let hov = hover == Some(Hit::MaxFreq(i));
            if hov {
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
                r.y + 16.0,
                format!("{:.0} %", frac * 100.0),
                13.0,
                LETTER_BOLD,
                c,
                Align::Center,
            );
            pen.fig(
                r.x + r.width / 2.0,
                r.y + 31.0,
                ghz(k),
                10.0,
                ink.ink2,
                Align::Center,
            );
        }
        pen.dim_label(FX0 + 4.0 * 68.0, 252.0, "MAX CAP", 10.0);
    }
    if let Some(on) = s.boost {
        if hover == Some(Hit::Boost) {
            pen.hatch(
                BOOST.0 - 14.0,
                BOOST.1 - 18.0,
                160.0,
                32.0,
                8.0,
                ink.ink3,
                0.8,
            );
        }
        pen.spst(
            BOOST.0,
            BOOST.1,
            if on { 1.0 } else { 0.0 },
            "BOOST",
            if on { "ON" } else { "OFF" },
        );
    }

    // ---- Section: clock per policy ----
    pen.title(500.0, 350.0, "SECTION B–B — CURRENT CLOCK PER POLICY");
    let (sx0, sx1, base, sh) = (500.0, 790.0, 470.0, 96.0);
    pen.line(sx0, base, sx1, base, ink.ink, 1.3);
    let n = s.cur_khz.len().max(1);
    let bw = (sx1 - sx0) / n as f32;
    let top = s.hw_max_khz.max(1) as f32;
    for (i, k) in s.cur_khz.iter().enumerate() {
        let h = sh * (*k as f32 / top).clamp(0.0, 1.0);
        let x = sx0 + i as f32 * bw + bw * 0.15;
        pen.hatch(x, base - h, bw * 0.7, h, 5.0, ink.ink, 1.0);
        pen.rect(x, base - h, bw * 0.7, h, ink.ink2, 0.8);
    }
    if s.max_khz > 0 {
        let y = base - sh * (s.max_khz as f32 / top).clamp(0.0, 1.0);
        pen.dashed(sx0, y, sx1, y, ink.hi, 1.0);
        pen.fig(sx1 + 4.0, y + 4.0, "CAP", 10.0, ink.hi, Align::Left);
    }
    if let Some(peak) = s.cur_khz.iter().max() {
        pen.fig(
            sx0,
            base + 18.0,
            format!("PEAK {} GHz", ghz(*peak)),
            11.0,
            ink.ink2,
            Align::Left,
        );
    }

    // ---- Detail C: battery ----
    pen.title(830.0, 136.0, "DETAIL C — BATTERY");
    match &s.battery {
        Some(b) => {
            let (x, y, w, h) = (840.0, 176.0, 270.0, 52.0);
            let f = (b.percent as f32 / 100.0).clamp(0.0, 1.0);
            pen.hatch(
                x,
                y,
                w * f,
                h,
                6.0,
                if f < 0.15 { ink.hi } else { ink.ink },
                1.2,
            );
            pen.draw_rect(x, y, w, h, ink.ink, 1.4);
            pen.rect(x + w, y + 15.0, 10.0, h - 30.0, ink.ink, 1.2);
            pen.dim_h(
                x,
                x + w * f,
                y - 12.0,
                y - 2.0,
                &format!("{:.0} %", b.percent),
            );
            let state = match b.state {
                1 => "CHARGING",
                2 => "ON BATTERY",
                4 => "FULL",
                3 => "EMPTY",
                _ => "IDLE",
            };
            let t = match b.state {
                1 if b.time_to_full > 0 => format!(" · FULL IN {}", hm(b.time_to_full)),
                2 if b.time_to_empty > 0 => format!(" · {} LEFT", hm(b.time_to_empty)),
                _ => String::new(),
            };
            pen.text(
                840.0,
                256.0,
                format!("{state}{t}"),
                15.0,
                LETTER_BOLD,
                if b.state == 2 { ink.hi } else { ink.ink },
                Align::Left,
            );
            pen.fig(
                840.0,
                276.0,
                format!(
                    "{:.1} W · {:.1} / {:.1} Wh",
                    b.rate_w, b.energy_wh, b.energy_full_wh
                ),
                11.0,
                ink.ink2,
                Align::Left,
            );
        }
        None => pen.dim_label(840.0, 170.0, "NO BATTERY · MAINS POWER", 13.0),
    }

    let rows = vec![
        vec!["DRIVER".into(), s.driver.clone()],
        vec![
            "MODE".into(),
            s.pstate_status.clone().unwrap_or_else(|| "—".into()),
        ],
        vec!["GOVERNOR".into(), s.governor.clone()],
        vec!["EPP".into(), s.epp.clone().unwrap_or_else(|| "—".into())],
        vec![
            "BOOST".into(),
            s.boost
                .map(|b| if b { "on" } else { "off" }.to_owned())
                .unwrap_or_else(|| "—".into()),
        ],
        vec![
            "HARDWARE".into(),
            format!("{}–{} GHz", ghz(s.hw_min_khz), ghz(s.hw_max_khz)),
        ],
    ];
    let h = table(
        pen,
        830.0,
        330.0,
        340.0,
        &[0.0, 92.0],
        &["ITEM", "VALUE"],
        &rows,
        25.0,
        None,
    );
    pen.title(830.0, 330.0 + h + 18.0, "TABLE 1 — CPUFREQ POLICY 0");

    notes(
        pen,
        &[
            "A PROFILE CHANGE RESETS EPP.",
            "CPUFREQ WRITES RUN sketch-power; DEFAULTS RETURN AT BOOT.",
        ],
    );
}

fn hm(secs: i64) -> String {
    format!("{} H {:02} MIN", secs / 3600, (secs % 3600) / 60)
}
