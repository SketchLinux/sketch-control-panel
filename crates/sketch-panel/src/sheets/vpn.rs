//! Sheet 7: VPN. Each WireGuard tunnel drawn as machine → router → endpoint
//! → internet, its readings as a table, importing a `.conf`, and the kill
//! switch, which is a NixOS option in the user's `hosts/<host>/panel.nix`.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use iced::{Color, Rectangle, Task};

use super::backup::span;
use super::{header, notes, rect, table};
use crate::app::{Hit, Message, Panel};
use crate::pen::{Align, FIG, LETTER, LETTER_BOLD, Pen};
use crate::sources::portal;
use crate::sources::vpn::{self, Import, Tunnel, Vpn};
use crate::sources::wgconf::Secret;

/// Something clickable on the VPN sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpnHit {
    Tab(usize),
    Connect,
    Autoconnect,
    Remove,
    Paste,
    Pick,
    Save,
    Cancel,
    KillSwitch,
    Rebuild,
}

/// What the VPN sheet keeps between redraws.
#[derive(Debug, Default)]
pub struct State {
    pub data: Option<Vpn>,
    pub sel: usize,
    /// A pasted or picked config, waiting for Save or Cancel.
    pub import: Option<Import>,
    /// The tunnel whose Remove was clicked once; a second click removes it.
    pub confirm_remove: Option<String>,
}

impl State {
    fn selected(&self) -> Option<&Tunnel> {
        let t = &self.data.as_ref()?.tunnels;
        t.get(self.sel.min(t.len().saturating_sub(1)))
    }
}

const MAX_TABS: usize = 5;
const CONNECT: Rectangle = button(124.0, 408.0, 150.0);
const AUTOCONNECT: Rectangle = button(300.0, 408.0, 190.0);
const REMOVE: Rectangle = button(520.0, 408.0, 150.0);
const PASTE: Rectangle = button(124.0, 484.0, 150.0);
const PICK: Rectangle = button(290.0, 484.0, 150.0);
const SAVE: Rectangle = button(490.0, 484.0, 130.0);
const CANCEL: Rectangle = button(636.0, 484.0, 110.0);
const KILL: Rectangle = button(836.0, 426.0, 220.0);
const REBUILD: Rectangle = button(830.0, 520.0, 190.0);

const fn button(x: f32, y: f32, w: f32) -> Rectangle {
    Rectangle {
        x,
        y,
        width: w,
        height: 30.0,
    }
}

fn tab(i: usize) -> Rectangle {
    rect(124.0 + i as f32 * 134.0, 146.0, 126.0, 26.0)
}

pub fn regions(p: &Panel) -> Vec<(Rectangle, Hit)> {
    let s = &p.vpn;
    let mut v: Vec<(Rectangle, VpnHit)> = vec![(PASTE, VpnHit::Paste), (PICK, VpnHit::Pick)];
    if let Some(i) = &s.import {
        if i.conf.is_ok() {
            v.push((SAVE, VpnHit::Save));
        }
        v.push((CANCEL, VpnHit::Cancel));
    }
    if let Some(d) = &s.data {
        if d.tunnels.len() > 1 {
            v.extend((0..d.tunnels.len().min(MAX_TABS)).map(|i| (tab(i), VpnHit::Tab(i))));
        }
        if !d.tunnels.is_empty() {
            v.extend([
                (CONNECT, VpnHit::Connect),
                (AUTOCONNECT, VpnHit::Autoconnect),
                (REMOVE, VpnHit::Remove),
            ]);
        }
        if d.kill.file.is_some() {
            v.push((KILL, VpnHit::KillSwitch));
            if rebuild_needed(d) {
                v.push((REBUILD, VpnHit::Rebuild));
            }
        }
    }
    v.into_iter().map(|(r, h)| (r, Hit::Vpn(h))).collect()
}

fn rebuild_needed(d: &Vpn) -> bool {
    d.kill.configured.is_some_and(|c| d.kill.running != Some(c))
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn ago(ts: u64) -> String {
    let s = now_s().saturating_sub(ts);
    if s < 60 {
        format!("{s} S AGO")
    } else {
        format!("{} AGO", span(s as i64))
    }
}

fn state_name(t: &Tunnel) -> &'static str {
    match t.state {
        1 => "CONNECTING",
        2 => "CONNECTED",
        3 => "DISCONNECTING",
        _ => "NOT CONNECTED",
    }
}

fn handshake(t: &Tunnel, live: bool) -> String {
    if !t.connected() {
        return "—".into();
    }
    match t.live.iter().map(|p| p.handshake).max() {
        _ if !live => "NOT KNOWN".into(),
        Some(h) if h > 0 => ago(h),
        _ => "NONE YET".into(),
    }
}

fn counters(t: &Tunnel) -> Option<(u64, u64)> {
    (!t.live.is_empty()).then(|| {
        t.live
            .iter()
            .fold((0, 0), |(rx, tx), p| (rx + p.rx, tx + p.tx))
    })
}

fn carries_text(c: Option<bool>) -> &'static str {
    match c {
        Some(true) => "ALL TRAFFIC",
        Some(false) => "SOME NETWORKS",
        None => "NOT KNOWN",
    }
}

/// NetworkManager may hide peer details from users; the kernel shows them once connected.
fn or_unknown(s: String) -> String {
    if s.is_empty() {
        "NOT KNOWN UNTIL CONNECTED".into()
    } else {
        s
    }
}

fn endpoint_host(e: &str) -> &str {
    e.rsplit_once(':').map(|(h, _)| h).unwrap_or(e)
}

fn draw_button(pen: &mut Pen<'_>, r: Rectangle, label: &str, primary: bool, hover: bool) {
    let ink = pen.ink;
    if primary {
        pen.fill_rect(
            r.x,
            r.y,
            r.width,
            r.height,
            if hover { ink.ink } else { ink.hi },
        );
    } else {
        if hover {
            pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.8);
        }
        pen.rect(r.x, r.y, r.width, r.height, ink.ink, 1.2);
    }
    let c = if primary { ink.paper } else { ink.ink };
    pen.text(
        r.x + r.width / 2.0,
        r.y + 20.0,
        label,
        14.0,
        LETTER_BOLD,
        c,
        Align::Center,
    );
}

/// A cubic Bézier curve as points.
fn curve(p: [(f32, f32); 4], n: usize) -> Vec<(f32, f32)> {
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                a * p[0].0 + b * p[1].0 + c * p[2].0 + d * p[3].0,
                a * p[0].1 + b * p[1].1 + c * p[2].1 + d * p[3].1,
            )
        })
        .collect()
}

fn dashed_poly(pen: &mut Pen<'_>, pts: &[(f32, f32)], color: Color, w: f32) {
    for (i, seg) in pts.windows(2).enumerate() {
        if i % 2 == 0 {
            pen.line(seg[0].0, seg[0].1, seg[1].0, seg[1].1, color, w);
        }
    }
}

/// Detail A: the machine, the router of the local network, the internet, and
/// the tunnel to its endpoint.
fn drawing(pen: &mut Pen<'_>, p: &Panel, d: &Vpn, t: Option<&Tunnel>) {
    let ink = pen.ink;
    let host = if p.pulse.host.is_empty() {
        "THIS MACHINE".to_owned()
    } else {
        p.pulse.host.to_uppercase()
    };
    let up = t.is_some_and(Tunnel::connected);
    let carries = t.and_then(Tunnel::carries_all);
    let all = carries == Some(true);

    // Machine.
    pen.draw_rect(124.0, 196.0, 130.0, 92.0, ink.ink, 1.3);
    let short: String = host.chars().take(14).collect();
    pen.text(
        189.0,
        232.0,
        short,
        15.0,
        LETTER_BOLD,
        ink.ink,
        Align::Center,
    );
    pen.dim_label(150.0, 250.0, "NETWORKMANAGER", 10.5);
    if let Some(t) = t {
        pen.fig(
            189.0,
            274.0,
            t.interface.clone(),
            11.0,
            ink.ink,
            Align::Center,
        );
        let what = carries_text(carries);
        pen.text(
            124.0,
            312.0,
            format!("CARRIES {what}"),
            12.0,
            LETTER_BOLD,
            if up { ink.hi } else { ink.ink2 },
            Align::Left,
        );
    }

    // Router and the local network.
    pen.draw_rect(340.0, 262.0, 84.0, 28.0, ink.ink, 1.2);
    pen.text(
        382.0,
        281.0,
        "ROUTER",
        12.0,
        LETTER_BOLD,
        ink.ink,
        Align::Center,
    );
    pen.dim_label(344.0, 254.0, "LOCAL NETWORK", 10.5);
    pen.draw_line(254.0, 276.0, 340.0, 276.0, ink.ink, 1.2);
    pen.draw_line(424.0, 276.0, 650.0, 276.0, ink.ink2, 1.0);

    // Internet: three arcs on a base line.
    let base = 286.0;
    for (cx, r) in [(664.0, 14.0), (700.0, 22.0), (742.0, 20.0)] {
        let pts: Vec<(f32, f32)> = (0..=16)
            .map(|i| {
                let a = std::f32::consts::PI * (1.0 + i as f32 / 16.0);
                (cx + r * a.cos(), base + r * a.sin())
            })
            .collect();
        pen.polyline(&pts, ink.ink, 1.2);
    }
    pen.line(650.0, base, 762.0, base, ink.ink, 1.2);
    pen.dim_label(682.0, 304.0, "INTERNET", 10.5);

    // What happens to traffic outside the tunnel.
    let kill_on = d.kill.running == Some(true);
    if t.is_some() && !up && kill_on {
        let (x, y) = (540.0, 276.0);
        pen.line(x - 7.0, y - 7.0, x + 7.0, y + 7.0, ink.hi, 2.0);
        pen.line(x - 7.0, y + 7.0, x + 7.0, y - 7.0, ink.hi, 2.0);
        pen.text(
            x,
            y - 12.0,
            "BLOCKED",
            11.0,
            LETTER_BOLD,
            ink.hi,
            Align::Center,
        );
    } else {
        let label = match (t.is_some(), up, all) {
            (true, true, true) => "ONLY THE TUNNEL'S UDP",
            (true, true, false) => "OTHER TRAFFIC",
            _ => "DIRECT",
        };
        pen.text(540.0, 264.0, label, 10.5, LETTER, ink.ink2, Align::Center);
    }

    let Some(t) = t else {
        return;
    };
    // Endpoint, reached over the internet.
    let ep = t
        .peers
        .first()
        .map(|p| p.endpoint.clone())
        .unwrap_or_default();
    let c = if up { ink.hi } else { ink.ink };
    pen.draw_rect(612.0, 330.0, 188.0, 36.0, c, if up { 1.8 } else { 1.2 });
    let host: String = if ep.is_empty() {
        "ENDPOINT NOT KNOWN".into()
    } else {
        endpoint_host(&ep).chars().take(24).collect()
    };
    pen.fig(706.0, 352.0, host, 12.0, c, Align::Center);
    pen.line(706.0, base, 706.0, 330.0, ink.ink2, 1.0);
    pen.text(
        706.0,
        384.0,
        format!("HANDSHAKE {}", handshake(t, d.live)),
        11.0,
        LETTER,
        ink.ink2,
        Align::Center,
    );

    // The tunnel: a double line from the machine to the endpoint.
    for off in [0.0, 6.0] {
        let pts = curve(
            [
                (254.0, 280.0 + off),
                (360.0, 330.0 + off),
                (470.0, 350.0 + off),
                (612.0, 342.0 + off),
            ],
            32,
        );
        if up {
            pen.polyline(&pts, ink.hi, 1.6);
        } else {
            dashed_poly(pen, &pts, ink.ink2, 1.2);
        }
    }
    pen.text(
        300.0,
        366.0,
        "WIREGUARD",
        12.0,
        LETTER_BOLD,
        if up { ink.hi } else { ink.ink2 },
        Align::Left,
    );
    if let Some((rx, tx)) = counters(t) {
        pen.fig(
            300.0,
            382.0,
            format!("↓ {}  ↑ {}", bytes(rx), bytes(tx)),
            11.0,
            ink.ink,
            Align::Left,
        );
    }
}

fn import_preview(pen: &mut Pen<'_>, i: &Import) {
    let ink = pen.ink;
    let y = 538.0;
    match &i.conf {
        Err(errs) => {
            pen.text(
                124.0,
                y,
                format!(
                    "{} · {} PROBLEM(S) TO FIX",
                    i.name.to_uppercase(),
                    errs.len()
                ),
                13.0,
                LETTER_BOLD,
                ink.hi,
                Align::Left,
            );
            for (k, e) in errs.iter().take(4).enumerate() {
                let s: String = e.chars().take(96).collect();
                pen.text(
                    124.0,
                    y + 18.0 + k as f32 * 16.0,
                    s,
                    12.0,
                    LETTER,
                    ink.hi,
                    Align::Left,
                );
            }
            if errs.len() > 4 {
                pen.dim_label(
                    124.0,
                    y + 18.0 + 4.0 * 16.0,
                    format!("AND {} MORE", errs.len() - 4),
                    11.0,
                );
            }
        }
        Ok(c) => {
            pen.text(
                124.0,
                y,
                format!("{} · A VALID WIREGUARD CONFIG", i.name.to_uppercase()),
                13.0,
                LETTER_BOLD,
                ink.ink,
                Align::Left,
            );
            let carries = if c.carries_all() {
                "ALL TRAFFIC".to_owned()
            } else {
                let nets: Vec<String> = c
                    .peers
                    .iter()
                    .flat_map(|p| &p.allowed_ips)
                    .map(ToString::to_string)
                    .collect();
                format!("ONLY {}", nets.join(", "))
            };
            let ep = c.peers.first().map(|p| p.endpoint.as_str()).unwrap_or("");
            let dns = if c.interface.dns.is_empty() {
                "THE NETWORK'S OWN".to_owned()
            } else {
                c.interface
                    .dns
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let lines = [
                format!("ENDPOINT {ep} · CARRIES {carries}"),
                format!(
                    "ADDRESS {} · DNS {dns}",
                    c.interface
                        .addresses
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                "SAVE KEEPS THE PRIVATE KEY IN NETWORKMANAGER; THE PANEL DOES NOT SHOW IT."
                    .to_owned(),
            ];
            for (k, l) in lines.into_iter().enumerate() {
                let s: String = l.chars().take(100).collect();
                pen.fig(
                    124.0,
                    y + 20.0 + k as f32 * 17.0,
                    s,
                    11.0,
                    ink.ink2,
                    Align::Left,
                );
            }
        }
    }
}

fn kill_switch(pen: &mut Pen<'_>, d: &Vpn, hover: Option<Hit>) {
    let ink = pen.ink;
    let k = &d.kill;
    pen.title(830.0, 404.0, "DETAIL C — KILL SWITCH");
    let on = k.configured.or(k.running).unwrap_or(false);
    if k.file.is_some() {
        if hover == Some(Hit::Vpn(VpnHit::KillSwitch)) {
            pen.hatch(KILL.x, KILL.y, KILL.width, KILL.height, 7.0, ink.ink3, 0.8);
        }
        pen.spst(
            KILL.x + 14.0,
            KILL.y + 15.0,
            if on { 1.0 } else { 0.0 },
            "KILL SWITCH",
            if on { "ON" } else { "OFF" },
        );
    }
    let what = if on {
        "TUNNEL DOWN: INTERNET TRAFFIC IS BLOCKED."
    } else {
        "TUNNEL DOWN: TRAFFIC GOES OUT DIRECTLY."
    };
    pen.dim_label(830.0, 474.0, what, 11.0);
    pen.dim_label(830.0, 490.0, "THE LOCAL NETWORK STAYS REACHABLE.", 11.0);
    let val = |v: Option<bool>, none: &str| match v {
        Some(true) => "ON".to_owned(),
        Some(false) => "OFF".to_owned(),
        None => none.to_owned(),
    };
    pen.fig(
        830.0,
        510.0,
        format!(
            "panel.nix {} · RUNNING SYSTEM {}",
            val(k.configured, "NOT SET"),
            val(k.running, "NO OPTION")
        ),
        11.0,
        ink.ink,
        Align::Left,
    );
    if rebuild_needed(d) {
        draw_button(
            pen,
            REBUILD,
            "REBUILD TO APPLY",
            true,
            hover == Some(Hit::Vpn(VpnHit::Rebuild)),
        );
    }
    if let Some(f) = &k.file {
        let s = f.to_string_lossy();
        let tail: String = {
            let n = s.chars().count();
            if n > 52 {
                std::iter::once('…').chain(s.chars().skip(n - 51)).collect()
            } else {
                s.into_owned()
            }
        };
        pen.text(830.0, 572.0, tail, 10.5, FIG, ink.ink2, Align::Left);
    }
    if let Some(e) = &k.error {
        let s: String = e.to_uppercase().chars().take(56).collect();
        pen.text(830.0, 592.0, s, 11.0, LETTER, ink.hi, Align::Left);
    }
}

pub fn draw(pen: &mut Pen<'_>, p: &Panel, hover: Option<Hit>) {
    let ink = pen.ink;
    let s = &p.vpn;
    let Some(d) = &s.data else {
        header(pen, "VPN", "READING NETWORKMANAGER…");
        return;
    };
    let kill = match d.kill.running {
        Some(true) => "KILL SWITCH ON",
        Some(false) => "KILL SWITCH OFF",
        None => "NO KILL SWITCH OPTION",
    };
    header(
        pen,
        "VPN",
        &format!("WIREGUARD · {} TUNNEL(S) · {kill}", d.tunnels.len()),
    );
    let hov = |h: VpnHit| hover == Some(Hit::Vpn(h));
    let t = s.selected();
    let sel = s.sel.min(d.tunnels.len().saturating_sub(1));

    // ---- Detail A ----
    pen.title(
        124.0,
        136.0,
        match t {
            Some(t) => format!("DETAIL A — TUNNEL · {}", t.id.to_uppercase()),
            None => "DETAIL A — CONNECTIONS".into(),
        },
    );
    if d.tunnels.len() > 1 {
        for (i, other) in d.tunnels.iter().take(MAX_TABS).enumerate() {
            let r = tab(i);
            let act = i == sel;
            if hov(VpnHit::Tab(i)) && !act {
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
            let label: String = other.id.to_uppercase().chars().take(16).collect();
            let c = if act || other.connected() {
                ink.hi
            } else {
                ink.ink
            };
            pen.text(
                r.x + r.width / 2.0,
                r.y + 18.0,
                label,
                13.0,
                LETTER_BOLD,
                c,
                Align::Center,
            );
        }
    }
    drawing(pen, p, d, t);
    if let Some(e) = &d.error {
        let s: String = format!("NETWORKMANAGER: {e}")
            .to_uppercase()
            .chars()
            .take(80)
            .collect();
        pen.text(124.0, 186.0, s, 12.0, LETTER, ink.hi, Align::Left);
    } else if t.is_none() {
        pen.dim_label(
            124.0,
            186.0,
            "NO WIREGUARD PROFILES YET. IMPORT A CONFIG BELOW.",
            12.0,
        );
    }

    if let Some(t) = t {
        let label = if t.active.is_some() {
            "DISCONNECT"
        } else {
            "CONNECT"
        };
        draw_button(
            pen,
            CONNECT,
            label,
            t.active.is_none(),
            hov(VpnHit::Connect),
        );
        if hov(VpnHit::Autoconnect) {
            let r = AUTOCONNECT;
            pen.hatch(r.x, r.y, r.width, r.height, 7.0, ink.ink3, 0.8);
        }
        pen.spst(
            AUTOCONNECT.x + 14.0,
            AUTOCONNECT.y + 15.0,
            if t.autoconnect { 1.0 } else { 0.0 },
            "AUTOCONNECT",
            if t.autoconnect { "ON" } else { "OFF" },
        );
        let confirm = s.confirm_remove.as_deref() == Some(t.uuid.as_str());
        draw_button(
            pen,
            REMOVE,
            if confirm { "CONFIRM REMOVE" } else { "REMOVE" },
            confirm,
            hov(VpnHit::Remove),
        );

        // ---- Readings ----
        let first = t.peers.first();
        let (rx, tx) = counters(t)
            .map(|(r, x)| (bytes(r), bytes(x)))
            .unwrap_or_else(|| ("—".into(), "—".into()));
        let allowed: Vec<String> = t.peers.iter().flat_map(|p| p.allowed_ips.clone()).collect();
        let key = first
            .map(|p| p.public_key.chars().take(10).chain(['…']).collect())
            .unwrap_or_default();
        let rows: Vec<Vec<String>> = [
            ("STATE", state_name(t).to_owned()),
            ("INTERFACE", t.interface.clone()),
            (
                "ENDPOINT",
                or_unknown(first.map(|p| p.endpoint.clone()).unwrap_or_default()),
            ),
            ("HANDSHAKE", handshake(t, d.live)),
            ("RECEIVED", rx),
            ("SENT", tx),
            ("CARRIES", carries_text(t.carries_all()).to_owned()),
            ("ALLOWED IPS", or_unknown(allowed.join(", "))),
            ("ADDRESS", t.addresses.join(", ")),
            (
                "DNS",
                if t.dns.is_empty() {
                    "THE NETWORK'S OWN".to_owned()
                } else {
                    t.dns.join(", ")
                },
            ),
            (
                "AUTOCONNECT",
                if t.autoconnect { "ON" } else { "OFF" }.to_owned(),
            ),
            ("PEER KEY", key),
            ("PRIVATE KEY", "STORED, NOT SHOWN".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| vec![k.to_owned(), v])
        .collect();
        let h = table(
            pen,
            830.0,
            40.0,
            340.0,
            &[0.0, 104.0],
            &["PROPERTY", "VALUE"],
            &rows,
            22.0,
            t.connected().then_some(0),
        );
        pen.title(
            830.0,
            40.0 + h + 18.0,
            format!("TUNNEL — {}", t.id.to_uppercase()),
        );
    }

    // ---- Detail B: import ----
    pen.title(124.0, 470.0, "DETAIL B — IMPORT A WIREGUARD CONFIG");
    draw_button(pen, PASTE, "PASTE .CONF", false, hov(VpnHit::Paste));
    draw_button(pen, PICK, "PICK A FILE", false, hov(VpnHit::Pick));
    match &s.import {
        Some(i) => {
            if i.conf.is_ok() {
                draw_button(pen, SAVE, "SAVE PROFILE", true, hov(VpnHit::Save));
            }
            draw_button(pen, CANCEL, "CANCEL", false, hov(VpnHit::Cancel));
            import_preview(pen, i);
        }
        None => pen.dim_label(
            124.0,
            538.0,
            "COPY THE CONFIG FROM YOUR VPN PROVIDER OR YOUR SERVER, OR PICK ITS .conf FILE.",
            11.5,
        ),
    }

    kill_switch(pen, d, hover);

    notes(
        pen,
        &[
            "PROFILE CHANGES ASK POLKIT FIRST.",
            "PRIVATE KEYS STAY IN NETWORKMANAGER.",
            "KILL SWITCH: sketch.vpn.killSwitch IN panel.nix.",
        ],
    );
}

impl Panel {
    pub(crate) fn on_vpn(&mut self, h: VpnHit) -> Task<Message> {
        let s = &mut self.vpn;
        if !matches!(h, VpnHit::Remove) {
            s.confirm_remove = None;
        }
        let t = s.selected().cloned();
        match h {
            VpnHit::Tab(i) => {
                s.sel = i;
                Task::none()
            }
            VpnHit::Connect => {
                let Some(t) = t else { return Task::none() };
                match t.active {
                    Some(a) => self.run(format!("DISCONNECTED {}", t.id), vpn::disconnect(a)),
                    None => self.run(format!("CONNECTING {}", t.id), vpn::connect(t.path)),
                }
            }
            VpnHit::Autoconnect => {
                let Some(t) = t else { return Task::none() };
                let on = !t.autoconnect;
                self.run(
                    format!("AUTOCONNECT {} FOR {}", if on { "ON" } else { "OFF" }, t.id),
                    vpn::set_autoconnect(t.path, on),
                )
            }
            VpnHit::Remove => {
                let Some(t) = t else { return Task::none() };
                if s.confirm_remove.as_deref() == Some(t.uuid.as_str()) {
                    s.confirm_remove = None;
                    s.sel = 0;
                    self.run(format!("REMOVED {}", t.id), vpn::remove(t.path))
                } else {
                    s.confirm_remove = Some(t.uuid);
                    Task::none()
                }
            }
            VpnHit::Paste => iced::clipboard::read().map(|text| {
                Message::VpnLoaded(match text {
                    Some(t) if !t.trim().is_empty() => {
                        Ok(Some(("wireguard".into(), Secret::new(t))))
                    }
                    _ => Err("the clipboard has no text".into()),
                })
            }),
            VpnHit::Pick => Task::perform(
                portal::pick("Import a WireGuard config", "WireGuard config", "*.conf"),
                |r| Message::VpnLoaded(r.map(|o| o.map(|(n, t)| (n, Secret::new(t))))),
            ),
            VpnHit::Save => {
                let Some(mut import) = s.import.take() else {
                    return Task::none();
                };
                let tunnels = s.data.as_ref().map(|d| d.tunnels.as_slice()).unwrap_or(&[]);
                let ids: Vec<String> = tunnels.iter().map(|t| t.id.clone()).collect();
                let ifaces: Vec<String> = tunnels.iter().map(|t| t.interface.clone()).collect();
                import.name = unique(&import.name, &ids);
                let name = import.name.clone();
                self.run(format!("SAVED PROFILE {name}"), vpn::add(import, ifaces))
            }
            VpnHit::Cancel => {
                s.import = None;
                Task::none()
            }
            VpnHit::KillSwitch => {
                let Some(d) = &s.data else {
                    return Task::none();
                };
                let on = !d.kill.configured.or(d.kill.running).unwrap_or(false);
                self.run(
                    format!(
                        "KILL SWITCH SET {} IN panel.nix; REBUILD TO APPLY",
                        if on { "ON" } else { "OFF" }
                    ),
                    vpn::write_kill_switch(on),
                )
            }
            VpnHit::Rebuild => self.run("SYSTEM REBUILT".into(), vpn::rebuild()),
        }
    }

    pub(crate) fn on_vpn_loaded(
        &mut self,
        r: Result<Option<(String, Secret)>, String>,
    ) -> Task<Message> {
        match r {
            Ok(Some((name, text))) => self.vpn.import = Some(Import::new(&name, &text)),
            Ok(None) => {}
            Err(e) => self.notice = Some((Instant::now(), e, true)),
        }
        Task::none()
    }
}

/// `name`, or `name-2`, `name-3`, … when a profile already has that name.
fn unique(name: &str, taken: &[String]) -> String {
    if !taken.iter().any(|t| t == name) {
        return name.to_owned();
    }
    (2..)
        .map(|n| format!("{name}-{n}"))
        .find(|c| !taken.contains(c))
        .unwrap_or_else(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes_and_names() {
        assert_eq!(super::bytes(512), "512 B");
        assert_eq!(super::bytes(3 * 1024 * 1024 / 2), "1.5 MiB");
        assert_eq!(
            super::unique("home", &["home".into(), "home-2".into()]),
            "home-3"
        );
    }
}
