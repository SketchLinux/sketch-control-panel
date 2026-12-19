//! The agent pill: a `zwlr_layer_shell_v1` overlay surface pinned to the top
//! edge, run as a child process of the panel. It never takes keyboard focus and
//! talks to the daemon over the IPC socket.

use std::path::PathBuf;
use std::time::Duration;

use iced::mouse;
use iced::widget::canvas::{self, Canvas, Event, Geometry};
use iced::{Color, Element, Fill, Rectangle, Renderer, Subscription, Task, Theme};
use iced_layershell::reexport::{Anchor, KeyboardInteractivity, Layer};
use iced_layershell::settings::{LayerShellSettings, Settings, StartMode};
use iced_layershell::to_layer_message;
use sketch_core::{
    CapabilityPatch, DaemonSnapshot, IpcClient, IpcRequest, LeaseState, ResolveApprovalParams,
    SessionCapabilities, SessionTargetMode,
};

use crate::app::Cap;
use crate::pen::{self, Align, FIG, Fit, Ink, LETTER_BOLD, Pen, VELLUM};

const W: f32 = sketch_core::OVERLAY_PILL_WIDTH as f32;
const H: f32 = sketch_core::OVERLAY_PILL_HEIGHT as f32;

#[derive(Debug, Clone, Copy, PartialEq)]
enum PillHit {
    Open,
    Cap(Cap),
    StartQuick,
    PauseResume,
    Stop,
    Approve(Option<SessionTargetMode>),
}

#[to_layer_message]
#[derive(Debug, Clone)]
enum Msg {
    Poll,
    Snapshot(Option<Box<DaemonSnapshot>>),
    Hit(PillHit),
    Sent,
    Dark(bool),
}

struct Pill {
    client: IpcClient,
    snap: Option<DaemonSnapshot>,
    dark: bool,
}

pub fn run(socket: PathBuf) -> anyhow::Result<()> {
    let boot = move || {
        (
            Pill {
                client: IpcClient::new(socket.clone()),
                snap: None,
                dark: false,
            },
            Task::done(Msg::Poll),
        )
    };
    let mut fonts: Vec<std::borrow::Cow<'static, [u8]>> = Vec::new();
    for f in pen::FONT_BYTES {
        fonts.push(f.into());
    }
    iced_layershell::build_pattern::application(boot, namespace, update, view)
        .subscription(subscription)
        .style(|_, _| iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: VELLUM.ink,
        })
        .settings(Settings {
            fonts,
            layer_settings: LayerShellSettings {
                size: Some((W as u32, H as u32 + 6)),
                anchor: Anchor::Top,
                layer: Layer::Overlay,
                exclusive_zone: 0,
                margin: (8, 0, 0, 0),
                keyboard_interactivity: KeyboardInteractivity::None,
                start_mode: StartMode::Active,
                ..Default::default()
            },
            ..Default::default()
        })
        .run()
        .map_err(|e| anyhow::anyhow!("pill: {e}"))
}

fn namespace() -> String {
    sketch_core::OVERLAY_NAMESPACE.into()
}

fn subscription(_: &Pill) -> Subscription<Msg> {
    Subscription::batch([
        iced::time::every(Duration::from_millis(400)).map(|_| Msg::Poll),
        Subscription::run(crate::appearance::dark_mode).map(Msg::Dark),
    ])
}

fn update(p: &mut Pill, msg: Msg) -> Task<Msg> {
    match msg {
        Msg::Poll => {
            let c = p.client.clone();
            Task::perform(
                async move {
                    c.call::<DaemonSnapshot>(&IpcRequest::GetSnapshot)
                        .await
                        .ok()
                        .map(Box::new)
                },
                Msg::Snapshot,
            )
        }
        Msg::Snapshot(s) => {
            if let Some(s) = s {
                p.snap = Some(*s);
                Task::none()
            } else {
                // The panel went away; so does the pill.
                iced::exit()
            }
        }
        Msg::Hit(h) => {
            let Some(snap) = &p.snap else {
                return Task::none();
            };
            let req = match h {
                PillHit::Open => IpcRequest::OpenDashboard,
                PillHit::StartQuick => IpcRequest::StartSession {
                    duration_secs: Some(15 * 60),
                    capabilities: SessionCapabilities::default(),
                    reason: Some("pill start".into()),
                },
                PillHit::Stop => IpcRequest::StopSession,
                PillHit::PauseResume => match snap.lease {
                    LeaseState::Paused { .. } => IpcRequest::ResumeSession,
                    _ => IpcRequest::PauseSession,
                },
                PillHit::Cap(cap) => {
                    let on = !caps(snap).is_some_and(|c| cap.get(c));
                    let patch: CapabilityPatch = cap.patch(on);
                    IpcRequest::UpdateCapabilities { patch }
                }
                PillHit::Approve(choice) => IpcRequest::ResolveApproval(ResolveApprovalParams {
                    id: snap.pending_approvals.first().map(|a| a.id),
                    approved: choice.is_some(),
                    target: choice,
                    duration_secs: None,
                    capabilities: None,
                    note: None,
                }),
            };
            let c = p.client.clone();
            Task::perform(async move { c.send(&req).await.ok() }, |_| Msg::Sent)
                .chain(Task::done(Msg::Poll))
        }
        Msg::Sent => Task::none(),
        Msg::Dark(d) => {
            p.dark = d;
            Task::none()
        }
        _ => Task::none(),
    }
}

fn caps(s: &DaemonSnapshot) -> Option<&SessionCapabilities> {
    match &s.lease {
        LeaseState::Active { capabilities, .. } | LeaseState::Paused { capabilities, .. } => {
            Some(capabilities)
        }
        _ => None,
    }
}

fn view(p: &Pill) -> Element<'_, Msg> {
    Canvas::new(PillCanvas {
        snap: p.snap.as_ref(),
        ink: Ink::for_dark(if p.dark { 1.0 } else { 0.0 }),
    })
    .width(Fill)
    .height(Fill)
    .into()
}

struct PillCanvas<'a> {
    snap: Option<&'a DaemonSnapshot>,
    ink: Ink,
}

fn r(x: f32, y: f32, w: f32, h: f32) -> Rectangle {
    Rectangle::new(iced::Point::new(x, y), iced::Size::new(w, h))
}

impl PillCanvas<'_> {
    fn regions(&self) -> Vec<(Rectangle, PillHit)> {
        let mut v = vec![(r(4.0, 4.0, 200.0, H - 8.0), PillHit::Open)];
        let Some(s) = self.snap else { return v };
        if !s.pending_approvals.is_empty() {
            if s.target == SessionTargetMode::Host {
                v.push((
                    r(W - 254.0, 9.0, 82.0, H - 18.0),
                    PillHit::Approve(Some(SessionTargetMode::Nested)),
                ));
                v.push((
                    r(W - 166.0, 9.0, 74.0, H - 18.0),
                    PillHit::Approve(Some(SessionTargetMode::Host)),
                ));
                v.push((r(W - 86.0, 9.0, 78.0, H - 18.0), PillHit::Approve(None)));
            } else {
                v.push((
                    r(W - 168.0, 9.0, 78.0, H - 18.0),
                    PillHit::Approve(Some(SessionTargetMode::Nested)),
                ));
                v.push((r(W - 84.0, 9.0, 76.0, H - 18.0), PillHit::Approve(None)));
            }
            return v;
        }
        if matches!(s.lease, LeaseState::Stopped) {
            v.push((r(W - 168.0, 9.0, 78.0, H - 18.0), PillHit::StartQuick));
            v.push((r(W - 84.0, 9.0, 76.0, H - 18.0), PillHit::Open));
            return v;
        }
        for (i, c) in Cap::ALL.iter().enumerate() {
            v.push((
                r(208.0 + i as f32 * 31.0, 9.0, 27.0, H - 18.0),
                PillHit::Cap(*c),
            ));
        }
        v.push((r(W - 168.0, 9.0, 78.0, H - 18.0), PillHit::PauseResume));
        v.push((r(W - 84.0, 9.0, 76.0, H - 18.0), PillHit::Stop));
        v
    }

    fn hit_at(&self, bounds: Rectangle, cursor: mouse::Cursor) -> Option<PillHit> {
        let pos = cursor.position_in(bounds)?;
        let p = Fit::new(bounds.size(), W, H).to_sheet(pos);
        self.regions()
            .into_iter()
            .find(|(r, _)| r.contains(p))
            .map(|(_, h)| h)
    }
}

#[derive(Default)]
struct PillState {
    hover: Option<PillHit>,
}

impl canvas::Program<Msg> for PillCanvas<'_> {
    type State = PillState;

    fn update(
        &self,
        state: &mut PillState,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Msg>> {
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. } | mouse::Event::CursorLeft) => {
                let h = self.hit_at(bounds, cursor);
                (h != state.hover).then(|| {
                    state.hover = h;
                    canvas::Action::request_redraw()
                })
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => self
                .hit_at(bounds, cursor)
                .map(|h| canvas::Action::publish(Msg::Hit(h)).and_capture()),
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &PillState,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = pen::frame(renderer, bounds);
        let fit = Fit::new(bounds.size(), W, H);
        {
            let mut pen = Pen::new(&mut frame, self.ink, fit);
            let ink = pen.ink;
            pen.fill_rect(0.0, 0.0, W, H, ink.paper);
            pen.rect(0.5, 0.5, W - 1.0, H - 1.0, ink.ink, 1.2);
            pen.rect(3.5, 3.5, W - 7.0, H - 7.0, ink.ink3, 0.8);
            let Some(s) = self.snap else {
                pen.text(
                    16.0,
                    28.0,
                    "CONNECTING…",
                    13.0,
                    LETTER_BOLD,
                    ink.ink2,
                    Align::Left,
                );
                return vec![frame.into_geometry()];
            };
            let scope = s
                .workspace_id
                .as_deref()
                .map(|id| id.to_uppercase())
                .unwrap_or_else(|| "AGENT".to_owned());
            let (label, led) = if !s.pending_approvals.is_empty() {
                ("REQUEST WAITING".to_owned(), ink.hi)
            } else if s.voice.listening {
                (format!("{scope} LISTENING"), ink.hi)
            } else {
                match &s.lease {
                    LeaseState::Active { .. } => {
                        let t = s
                            .remaining_seconds
                            .map(|r| format!(" · {}:{:02}", r / 60, r % 60))
                            .unwrap_or_default();
                        let state_tag = if s.target == SessionTargetMode::Nested {
                            ""
                        } else {
                            " ACTIVE"
                        };
                        (format!("{scope}{state_tag}{t}"), ink.hi)
                    }
                    LeaseState::Paused { .. } => (format!("{scope} PAUSED"), ink.ink2),
                    _ => (format!("{scope} IDLE"), ink.ink3),
                }
            };
            pen.fill_circle(16.0, H / 2.0, 4.5, led);
            if state.hover == Some(PillHit::Open) {
                pen.hatch(6.0, 6.0, 196.0, H - 12.0, 7.0, ink.ink3, 0.8);
            }
            pen.text(27.0, H / 2.0 + 5.0, label, 12.5, FIG, ink.ink, Align::Left);
            let button =
                |pen: &mut Pen<'_>, x: f32, w: f32, text: &str, strong: bool, hov: bool| {
                    if strong {
                        pen.fill_rect(x, 9.0, w, H - 18.0, if hov { ink.ink } else { ink.hi });
                        pen.text(
                            x + w / 2.0,
                            H / 2.0 + 5.0,
                            text,
                            12.5,
                            LETTER_BOLD,
                            ink.paper,
                            Align::Center,
                        );
                    } else {
                        if hov {
                            pen.hatch(x, 9.0, w, H - 18.0, 6.0, ink.ink3, 0.8);
                        }
                        pen.rect(x, 9.0, w, H - 18.0, ink.ink, 1.2);
                        pen.text(
                            x + w / 2.0,
                            H / 2.0 + 5.0,
                            text,
                            12.5,
                            LETTER_BOLD,
                            ink.ink,
                            Align::Center,
                        );
                    }
                };
            if let Some(first_req) = s.pending_approvals.first() {
                if s.target == SessionTargetMode::Host {
                    let pref = first_req.preferred_target;
                    button(
                        &mut pen,
                        W - 254.0,
                        82.0,
                        "NESTED",
                        pref == SessionTargetMode::Nested,
                        state.hover == Some(PillHit::Approve(Some(SessionTargetMode::Nested))),
                    );
                    button(
                        &mut pen,
                        W - 166.0,
                        74.0,
                        "HOST",
                        pref == SessionTargetMode::Host,
                        state.hover == Some(PillHit::Approve(Some(SessionTargetMode::Host))),
                    );
                    button(
                        &mut pen,
                        W - 86.0,
                        78.0,
                        "DENY",
                        false,
                        state.hover == Some(PillHit::Approve(None)),
                    );
                } else {
                    button(
                        &mut pen,
                        W - 168.0,
                        78.0,
                        "APPROVE",
                        true,
                        state.hover == Some(PillHit::Approve(Some(SessionTargetMode::Nested))),
                    );
                    button(
                        &mut pen,
                        W - 84.0,
                        76.0,
                        "DENY",
                        false,
                        state.hover == Some(PillHit::Approve(None)),
                    );
                }
            } else if matches!(s.lease, LeaseState::Stopped) {
                button(
                    &mut pen,
                    W - 168.0,
                    78.0,
                    "START",
                    true,
                    state.hover == Some(PillHit::StartQuick),
                );
                button(
                    &mut pen,
                    W - 84.0,
                    76.0,
                    "PANEL",
                    false,
                    state.hover == Some(PillHit::Open),
                );
            } else {
                let caps = caps(s);
                for (i, (cap, tag)) in Cap::ALL
                    .iter()
                    .zip(["CAP", "A11Y", "IN", "CAM", "MIC"])
                    .enumerate()
                {
                    let on = caps.is_some_and(|c| cap.get(c));
                    let x = 208.0 + i as f32 * 31.0;
                    let hov = state.hover == Some(PillHit::Cap(*cap));
                    if on {
                        pen.rect(x, 9.0, 27.0, H - 18.0, ink.hi, if hov { 2.0 } else { 1.3 });
                    } else {
                        pen.dashed_rect(
                            x,
                            9.0,
                            27.0,
                            H - 18.0,
                            ink.ink2,
                            if hov { 1.6 } else { 1.0 },
                        );
                    }
                    pen.text(
                        x + 13.5,
                        H / 2.0 + 4.0,
                        tag,
                        9.5,
                        LETTER_BOLD,
                        if on { ink.hi } else { ink.ink2 },
                        Align::Center,
                    );
                }
                let paused = matches!(s.lease, LeaseState::Paused { .. });
                button(
                    &mut pen,
                    W - 168.0,
                    78.0,
                    if paused { "RESUME" } else { "PAUSE" },
                    false,
                    state.hover == Some(PillHit::PauseResume),
                );
                button(
                    &mut pen,
                    W - 84.0,
                    76.0,
                    "STOP",
                    true,
                    state.hover == Some(PillHit::Stop),
                );
            }
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &PillState,
        _b: Rectangle,
        _c: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.hover.is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}
