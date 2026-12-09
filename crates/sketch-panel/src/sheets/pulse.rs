//! Sheet 2: Pulse. The CPU package in plan view with cores hatched by load, a
//! section through the cores, memory as a dimensioned module, network trace,
//! sensors table, and pressure scales.

use std::time::Instant;

use super::{TWEEN, header, notes, progress};
use crate::app::Panel;
use crate::metrics::{gib, uptime_text};
use crate::pen::{Align, LETTER, Pen};

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, now: Instant) {
    let t = progress(p.sampled_at, now, TWEEN);
    let cur = &p.pulse;
    let prev = &p.prev_pulse;
    let ink = pen.ink;

    header(
        pen,
        "PULSE",
        &format!(
            "SYSTEM MONITOR · HOST {} · UP {}",
            cur.host,
            uptime_text(cur.uptime_secs)
        ),
    );

    // ---- CPU readout and package (detail A) ----
    let cpu = lerp(prev.cpu_total, cur.cpu_total, t);
    pen.dim_label(124.0, 136.0, "CPU", 14.0);
    pen.fig(
        156.0,
        138.0,
        format!("{:.0} %", cpu * 100.0),
        24.0,
        ink.hi,
        Align::Left,
    );
    pen.fig(
        262.0,
        136.0,
        format!(
            "{:.2} GHz · {} T",
            cur.freq_mhz as f64 / 1000.0,
            cur.cores.len()
        ),
        13.0,
        ink.ink2,
        Align::Left,
    );

    let (px, py, pw, ph) = (150.0, 150.0, 260.0, 280.0);
    pen.draw_rect(px, py, pw, ph, ink.ink, 1.4);
    for i in 0..20 {
        let x = px + 14.0 + i as f32 * 12.2;
        pen.line(x, py - 6.0, x, py, ink.ink2, 1.0);
        pen.line(x, py + ph, x, py + ph + 6.0, ink.ink2, 1.0);
    }
    for i in 0..22 {
        let y = py + 12.0 + i as f32 * 12.2;
        pen.line(px - 6.0, y, px, y, ink.ink2, 1.0);
        pen.line(px + pw, y, px + pw + 6.0, y, ink.ink2, 1.0);
    }

    let n = cur.cores.len().max(1);
    let cols = if n <= 16 { 4 } else { 8 };
    let rows = n.div_ceil(cols);
    let (dx, dy, dw, dh) = (180.0, 176.0, 200.0, 228.0);
    pen.rect(dx, dy, dw, dh, ink.ink, 1.1);
    let gap = 4.0;
    let cw = (dw - gap * (cols as f32 + 1.0)) / cols as f32;
    let ch = (dh - gap * (rows as f32 + 1.0)) / rows as f32;
    let loads: Vec<f32> = (0..n)
        .map(|k| {
            let a = prev.cores.get(k).copied().unwrap_or(0.0);
            let b = cur.cores.get(k).copied().unwrap_or(0.0);
            lerp(a, b, t).clamp(0.0, 1.0)
        })
        .collect();
    let hot = loads
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let mut hot_pos = (dx, dy);
    for (k, load) in loads.iter().enumerate() {
        let (r, c) = (k / cols, k % cols);
        let x = dx + gap + c as f32 * (cw + gap);
        let y = dy + gap + r as f32 * (ch + gap);
        pen.rect(x, y, cw, ch, ink.ink2, 0.9);
        let fill = ch * load;
        pen.hatch(x, y + ch - fill, cw, fill, 6.0, ink.ink, 1.2);
        if k == hot {
            pen.rect(x - 1.5, y - 1.5, cw + 3.0, ch + 3.0, ink.hi, 1.6);
            hot_pos = (x + cw, y + ch / 2.0);
        }
    }
    pen.balloon(446.0, 176.0, 1, dx + dw, dy + 20.0);
    pen.balloon(446.0, 300.0, 2, hot_pos.0, hot_pos.1);

    // Section line A–A through the first row of cores.
    let sy = dy + gap + ch / 2.0;
    pen.dashed(px - 18.0, sy, px + pw + 18.0, sy, ink.ink2, 0.9);
    pen.arrowhead(px - 18.0, sy + 12.0, 0.0, 1.0, ink.ink);
    pen.arrowhead(px + pw + 18.0, sy + 12.0, 0.0, 1.0, ink.ink);
    pen.fig(px - 24.0, sy - 4.0, "A", 12.0, ink.ink, Align::Right);
    pen.fig(px + pw + 24.0, sy - 4.0, "A", 12.0, ink.ink, Align::Left);

    pen.title(124.0, 460.0, "DETAIL A — CPU PACKAGE");
    let brand = if cur.cpu_brand.is_empty() {
        "CORES HATCHED BY LOAD".to_owned()
    } else {
        cur.cpu_brand.to_uppercase()
    };
    pen.dim_label(124.0, 476.0, brand, 11.0);

    // ---- Section A–A: every core as an elevation bar ----
    let (sx0, sx1, sbase, sh) = (124.0, 470.0, 630.0, 110.0);
    pen.title(124.0, 506.0, "SECTION A–A — LOAD PER LOGICAL CPU");
    pen.draw_line(sx0, sbase, sx1, sbase, ink.ink, 1.3);
    let bw = (sx1 - sx0) / n as f32;
    for (k, load) in loads.iter().enumerate() {
        let x = sx0 + k as f32 * bw + bw * 0.15;
        let w = bw * 0.7;
        let h = sh * load;
        pen.hatch(
            x,
            sbase - h,
            w,
            h,
            5.0,
            if k == hot { ink.hi } else { ink.ink },
            1.1,
        );
        pen.rect(
            x,
            sbase - h,
            w,
            h,
            if k == hot { ink.hi } else { ink.ink2 },
            0.8,
        );
    }
    for (frac, lab) in [(0.5, "50"), (1.0, "100 %")] {
        let y = sbase - sh * frac;
        pen.dashed(sx0, y, sx1, y, ink.ink3, 0.8);
        pen.fig(sx1 + 4.0, y + 4.0, lab, 10.0, ink.ink2, Align::Left);
    }

    // ---- Detail B: memory module ----
    pen.title(500.0, 138.0, "DETAIL B — MEMORY");
    let total = gib(cur.mem_total).max(0.001);
    pen.dim_label(500.0, 154.0, format!("{total:.1} GiB INSTALLED"), 11.0);
    let (mx, my, mw, mh) = (510.0, 196.0, 280.0, 46.0);
    let used = lerp(gib(prev.mem_used) as f32, gib(cur.mem_used) as f32, t);
    let used_frac = (used / total as f32).clamp(0.0, 1.0);
    pen.hatch(mx, my, mw * used_frac, mh, 6.0, ink.ink, 1.2);
    if let Some(arc) = cur.arc_bytes {
        let a = (gib(arc) as f32 / total as f32).clamp(0.0, used_frac);
        pen.cross(mx, my, mw * a, mh, ink.ink2);
        pen.line(
            mx + mw * a / 2.0,
            my + mh - 10.0,
            mx + mw * a / 2.0 + 10.0,
            my + mh + 34.0,
            ink.ink2,
            0.8,
        );
        pen.fig(
            mx + mw * a / 2.0 + 14.0,
            my + mh + 44.0,
            format!("ARC {:.1}", gib(arc)),
            11.0,
            ink.ink2,
            Align::Left,
        );
    }
    pen.polyline(
        &[
            (mx, my),
            (mx + mw, my),
            (mx + mw, my + mh),
            (mx + 150.0, my + mh),
            (mx + 150.0, my + mh - 6.0),
            (mx + 142.0, my + mh - 6.0),
            (mx + 142.0, my + mh),
            (mx, my + mh),
            (mx, my),
        ],
        ink.ink,
        1.3,
    );
    for i in 0..8 {
        pen.rect(
            mx + 12.0 + i as f32 * 33.0,
            my + 8.0,
            24.0,
            22.0,
            ink.ink2,
            0.9,
        );
    }
    for i in 0..54 {
        let cx = mx + 6.0 + i as f32 * 5.1;
        if cx > mx + 138.0 && cx < mx + 154.0 {
            continue;
        }
        pen.line(cx, my + mh - 5.0, cx, my + mh, ink.ink3, 1.0);
    }
    pen.dim_h(
        mx,
        mx + mw * used_frac,
        my - 14.0,
        my - 2.0,
        &format!("USED {used:.1} GiB"),
    );
    pen.dim_h(
        mx,
        mx + mw,
        my + mh + 18.0,
        my + mh + 2.0,
        &format!("{total:.0} GiB"),
    );
    let swap = if cur.swap_total == 0 {
        "SWAP NONE".to_owned()
    } else {
        format!("SWAP {:.1}/{:.0}", gib(cur.swap_used), gib(cur.swap_total))
    };
    pen.fig(mx + mw, my + mh + 44.0, swap, 11.0, ink.ink2, Align::Right);

    // ---- Detail C: network trace ----
    pen.title(
        500.0,
        312.0,
        format!("DETAIL C — NETWORK {}", cur.net_iface),
    );
    let (x0, x1, y0, y1) = (530.0, 790.0, 326.0, 422.0);
    pen.draw_line(x0, y0 - 6.0, x0, y1, ink.ink, 1.2);
    pen.draw_line(x0, y1, x1 + 6.0, y1, ink.ink, 1.2);
    let peak = cur.net_rx.iter().copied().fold(0.0_f64, f64::max);
    let top = if peak < 1.0 {
        nice_ceil(peak * 1000.0) / 1000.0
    } else {
        nice_ceil(peak)
    };
    for i in 0..=6 {
        let x = x0 + i as f32 * (x1 - x0) / 6.0;
        pen.line(x, y1, x, y1 + 5.0, ink.ink, 1.0);
        pen.dashed(x, y0, x, y1, ink.ink3, 0.7);
    }
    for i in 0..=4 {
        let y = y1 - i as f32 * (y1 - y0) / 4.0;
        pen.line(x0 - 5.0, y, x0, y, ink.ink, 1.0);
    }
    let (top_v, top_u) = rate(top);
    pen.fig(x0 - 8.0, y0 + 4.0, top_v, 11.0, ink.ink2, Align::Right);
    pen.fig(x0 + 6.0, y0 + 4.0, top_u, 10.0, ink.ink2, Align::Left);
    pen.fig(x0 - 8.0, y1 + 4.0, "0", 11.0, ink.ink2, Align::Right);
    pen.fig(x0, y1 + 20.0, "−60 s", 11.0, ink.ink2, Align::Left);
    pen.fig(x1, y1 + 20.0, "NOW", 11.0, ink.ink2, Align::Right);
    let len = cur.net_rx.len().max(2);
    let pts: Vec<(f32, f32)> = cur
        .net_rx
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                x0 + i as f32 * (x1 - x0) / (len - 1) as f32,
                y1 - (v / top).min(1.0) as f32 * (y1 - y0),
            )
        })
        .collect();
    pen.polyline(&pts, ink.ink, 1.6);
    if let Some(&(ex, ey)) = pts.last() {
        pen.fill_circle(ex, ey, 3.5, ink.hi);
    }
    let rx_now = cur.net_rx.back().copied().unwrap_or(0.0);
    let (rx_v, rx_u) = rate(rx_now);
    let (tx_v, tx_u) = rate(cur.net_tx_now);
    pen.label(500.0, 466.0, "↓", 14.0);
    pen.fig(514.0, 466.0, rx_v, 20.0, ink.hi, Align::Left);
    pen.dim_label(584.0, 466.0, rx_u, 12.0);
    pen.fig(
        630.0,
        466.0,
        format!("↑ {tx_v} {tx_u}"),
        12.0,
        ink.ink2,
        Align::Left,
    );

    // ---- Right column: sensors table ----
    let (tx, ty, tw) = (830.0, 40.0, 340.0);
    let rows = cur.temps.len().max(1);
    let th = 24.0 + rows as f32 * 25.0;
    pen.draw_rect(tx, ty, tw, th, ink.ink, 1.2);
    pen.line(tx, ty + 24.0, tx + tw, ty + 24.0, ink.ink, 1.0);
    pen.line(tx + 250.0, ty, tx + 250.0, ty + th, ink.ink, 1.0);
    pen.title(tx + 6.0, ty + 17.0, "SENSOR");
    pen.title(tx + 256.0, ty + 17.0, "°C");
    if cur.temps.is_empty() {
        pen.dim_label(tx + 6.0, ty + 41.0, "NO SENSORS REPORTED", 12.5);
    }
    for (i, (name, temp)) in cur.temps.iter().enumerate() {
        let yy = ty + 24.0 + i as f32 * 25.0;
        if i > 0 {
            pen.line(tx, yy, tx + tw, yy, ink.ink3, 1.0);
        }
        let col = if i == 0 { ink.hi } else { ink.ink };
        let short: String = name.chars().take(34).collect();
        pen.text(
            tx + 6.0,
            yy + 17.0,
            short.to_uppercase(),
            12.5,
            LETTER,
            col,
            Align::Left,
        );
        pen.fig(
            tx + 256.0,
            yy + 17.0,
            format!("{temp:.0}"),
            12.0,
            col,
            Align::Left,
        );
    }
    pen.title(tx, ty + th + 18.0, "TABLE 1 — SENSORS, HOTTEST FIRST");

    // ---- Pressure scales ----
    let py0 = 300.0;
    pen.title(830.0, py0, "PRESSURE STALL — SOME, AVG 10 s");
    for (i, (lab, v)) in [
        ("CPU", cur.psi_cpu),
        ("MEM", cur.psi_mem),
        ("I/O", cur.psi_io),
    ]
    .iter()
    .enumerate()
    {
        let y = py0 + 34.0 + i as f32 * 38.0;
        let (s0, s1) = (880.0, 1150.0);
        pen.label(830.0, y + 4.0, *lab, 13.0);
        pen.line(s0, y, s1, y, ink.ink, 1.2);
        for k in 0..=10 {
            let x = s0 + k as f32 * (s1 - s0) / 10.0;
            pen.line(
                x,
                y,
                x,
                y + if k % 5 == 0 { 9.0 } else { 4.0 },
                ink.ink,
                1.0,
            );
        }
        match v {
            Some(v) => {
                let x = s0 + (v / 25.0).clamp(0.0, 1.0) * (s1 - s0);
                pen.fill_poly(
                    &[(x, y - 2.0), (x - 6.0, y - 13.0), (x + 6.0, y - 13.0)],
                    ink.hi,
                );
                pen.fig(
                    x + 9.0,
                    y - 5.0,
                    format!("{v:.1}"),
                    10.0,
                    ink.hi,
                    Align::Left,
                );
            }
            None => pen.dim_label(s0 + 4.0, y - 5.0, "NOT AVAILABLE", 11.0),
        }
    }
    pen.fig(
        880.0,
        py0 + 34.0 + 3.0 * 38.0 - 14.0,
        "0",
        10.0,
        ink.ink2,
        Align::Center,
    );
    pen.fig(
        1150.0,
        py0 + 34.0 + 3.0 * 38.0 - 14.0,
        "25 %",
        10.0,
        ink.ink2,
        Align::Center,
    );

    // ---- Load average and legend ----
    let ly = 470.0;
    pen.title(830.0, ly, "LOAD AVERAGE");
    let (l1, l5, l15) = cur.load_avg;
    for (i, (lab, v)) in [("1 MIN", l1), ("5 MIN", l5), ("15 MIN", l15)]
        .iter()
        .enumerate()
    {
        let x = 830.0 + i as f32 * 110.0;
        pen.dim_label(x, ly + 22.0, *lab, 11.0);
        pen.fig(x, ly + 44.0, format!("{v:.2}"), 18.0, ink.ink, Align::Left);
    }
    let gy = 566.0;
    pen.title(830.0, gy, "LEGEND");
    pen.rect(830.0, gy + 14.0, 28.0, 16.0, ink.ink, 1.0);
    pen.hatch(830.0, gy + 14.0, 28.0, 16.0, 6.0, ink.ink, 1.2);
    pen.label(870.0, gy + 26.0, "LOAD, USED", 12.0);
    pen.rect(830.0, gy + 38.0, 28.0, 16.0, ink.ink, 1.0);
    pen.cross(830.0, gy + 38.0, 28.0, 16.0, ink.ink2);
    pen.label(870.0, gy + 50.0, "ZFS ARC CACHE", 12.0);
    pen.rect(830.0, gy + 62.0, 28.0, 16.0, ink.hi, 1.6);
    pen.label(870.0, gy + 74.0, "HOTTEST, NEEDS ATTENTION", 12.0);

    notes(
        pen,
        &[
            "READINGS REFRESH EVERY SECOND WHILE THIS SHEET IS OPEN.",
            "PRESSURE SCALE ENDS AT 25 %; HIGHER VALUES PIN TO THE END.",
        ],
    );
}

/// Formats a rate given in MB/s, dropping to kB/s below 1 MB/s.
fn rate(mb: f64) -> (String, &'static str) {
    if mb >= 1.0 {
        (format!("{mb:.1}"), "MB/s")
    } else {
        (format!("{:.0}", mb * 1000.0), "kB/s")
    }
}

fn nice_ceil(v: f64) -> f64 {
    let v = v.max(1.0);
    // 1, 2, 5 × 10^n
    let mag = 10f64.powf(v.log10().floor());
    for m in [1.0, 2.0, 5.0, 10.0] {
        if v <= m * mag {
            return m * mag;
        }
    }
    10.0 * mag
}
