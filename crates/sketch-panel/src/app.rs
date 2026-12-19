//! The control panel: an iced daemon that hosts the computer-use daemon core,
//! one drawing-sheet window, the tray icon, and the agent pill child process.

use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::animation::Animation;
use iced::futures::Stream;
use iced::keyboard;
use iced::mouse;
use iced::widget::canvas::{self, Canvas, Event, Geometry};
use iced::window;
use iced::{Element, Fill, Rectangle, Renderer, Subscription, Task, Theme};
use sketch_core::{
    CapabilityPatch, DaemonSnapshot, LeaseState, NestedWorkspaceSpec, ResolveApprovalParams,
    SessionCapabilities, SessionTargetMode, VirtualCameraAction, VoiceConfigPatch,
};
use sketch_daemon::{DaemonCore, UiSignal};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::metrics::{Pulse, Sampler};
use crate::pen::{self, Ink, Pen};
use crate::sheets;
use crate::sheets::backup::ui as backup_ui;
use crate::sources::{
    self, backup::Backup, hardware::Hardware, nixos::Nixos, power::Power, sched::Sched, vpn::Vpn,
    wgconf::Secret,
};
use crate::tray::{self, TrayCmd};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SheetId {
    Index,
    Pulse,
    Backup,
    Agent,
    Scheduler,
    Power,
    Vpn,
    Hardware,
    Nixos,
}

impl SheetId {
    pub const ALL: [SheetId; 9] = [
        SheetId::Index,
        SheetId::Pulse,
        SheetId::Backup,
        SheetId::Agent,
        SheetId::Scheduler,
        SheetId::Power,
        SheetId::Vpn,
        SheetId::Hardware,
        SheetId::Nixos,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SheetId::Index => "INDEX",
            SheetId::Pulse => "PULSE",
            SheetId::Backup => "BACKUP",
            SheetId::Agent => "AGENT",
            SheetId::Scheduler => "SCHEDULER",
            SheetId::Power => "POWER",
            SheetId::Vpn => "VPN",
            SheetId::Hardware => "HARDWARE",
            SheetId::Nixos => "NIXOS",
        }
    }

    pub fn number(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0) + 1
    }

    /// How often the sheet's data is re-read while it is open.
    pub fn refresh_every(self) -> Option<Duration> {
        match self {
            SheetId::Scheduler | SheetId::Power => Some(Duration::from_secs(2)),
            SheetId::Vpn => Some(Duration::from_secs(3)),
            SheetId::Backup => Some(Duration::from_secs(15)),
            SheetId::Nixos => Some(Duration::from_secs(30)),
            SheetId::Hardware => Some(Duration::from_secs(60)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    Capture,
    Atspi,
    Input,
    Camera,
    Microphone,
}

impl Cap {
    pub const ALL: [Cap; 5] = [
        Cap::Capture,
        Cap::Atspi,
        Cap::Input,
        Cap::Camera,
        Cap::Microphone,
    ];

    pub fn get(self, c: &SessionCapabilities) -> bool {
        match self {
            Cap::Capture => c.allow_capture,
            Cap::Atspi => c.allow_atspi,
            Cap::Input => c.allow_input,
            Cap::Camera => c.allow_virtual_camera,
            Cap::Microphone => c.allow_microphone,
        }
    }

    pub fn patch(self, on: bool) -> CapabilityPatch {
        let mut p = CapabilityPatch::default();
        match self {
            Cap::Capture => p.allow_capture = Some(on),
            Cap::Atspi => p.allow_atspi = Some(on),
            Cap::Input => p.allow_input = Some(on),
            Cap::Camera => p.allow_virtual_camera = Some(on),
            Cap::Microphone => p.allow_microphone = Some(on),
        }
        p
    }
}

/// Durations offered when starting a session, in minutes (`None` = no limit).
pub const DURATIONS: [Option<u64>; 4] = [Some(15), Some(30), Some(60), None];

/// Something clickable on a sheet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hit {
    Sheet(SheetId),
    Duration(usize),
    StartTarget(SessionTargetMode),
    Start,
    Pause,
    Resume,
    Stop,
    Cap(Cap),
    /// `Some(mode)` approves in `Host` or `Nested`; `None` denies.
    Approve(Uuid, Option<SessionTargetMode>),
    StopNested(usize),
    Mute,
    Camera,
    SchedPick(usize),
    SchedMode(u32),
    SchedRestore,
    SchedStop,
    Profile(usize),
    Governor(usize),
    Epp(usize),
    MaxFreq(usize),
    Boost,
    BackupRun(usize),
    BackupTarget(usize),
    Vpn(sheets::vpn::VpnHit),
    BackupUi(backup_ui::Act),
}

/// Fresh readings for one of the data-backed sheets.
#[derive(Debug, Clone)]
pub enum SheetData {
    Sched(Sched),
    Power(Power),
    Backup(Backup),
    Hardware(Hardware),
    Nixos(Nixos),
    Vpn(Vpn),
}

#[derive(Debug, Clone)]
pub enum Message {
    Snapshot(Box<DaemonSnapshot>),
    Signal(UiSignal),
    Tray(TrayCmd),
    Sample,
    Frame(Instant),
    Hit(Hit),
    WindowClosed(window::Id),
    CloseRequested(window::Id),
    Opened,
    Done,
    Dark(bool),
    Refresh,
    Data(Box<SheetData>),
    Acted(Result<String, String>),
    /// A pasted or picked WireGuard config: its file name and text.
    VpnLoaded(Result<Option<(String, Secret)>, String>),
    BackupUi(Box<backup_ui::Event>),
    /// A key typed into a form field of a sheet.
    Key(backup_ui::Key),
    Exit,
}

static CORE: OnceLock<Arc<DaemonCore>> = OnceLock::new();
static UI_RX: Mutex<Option<mpsc::UnboundedReceiver<UiSignal>>> = Mutex::new(None);

pub struct Boot {
    pub core: Arc<DaemonCore>,
    pub ui_rx: mpsc::UnboundedReceiver<UiSignal>,
    pub socket_path: PathBuf,
    pub minimized: bool,
    pub nested_workspace: Option<String>,
}

pub struct Panel {
    core: Arc<DaemonCore>,
    socket_path: PathBuf,
    pub nested_workspace: Option<String>,
    pub start_target: SessionTargetMode,
    pub snap: DaemonSnapshot,
    pub pulse: Pulse,
    pub prev_pulse: Pulse,
    sampler: Sampler,
    last_sample: Instant,
    pub sampled_at: Instant,
    window: Option<window::Id>,
    pub sheet: SheetId,
    pub drawn_at: Instant,
    pub now: Instant,
    pub duration: usize,
    pub caps: [Animation<bool>; 5],
    pub mute: Animation<bool>,
    pub dark: Animation<bool>,
    pill: Option<Child>,
    pub sched: Option<Sched>,
    pub power: Option<Power>,
    pub backup: Option<Backup>,
    pub hardware: Option<Hardware>,
    pub nixos: Option<Nixos>,
    /// Outcome of the last control action: when, text, and whether it failed.
    pub notice: Option<(Instant, String, bool)>,
    pub busy: bool,
    /// Which backup target the Backup sheet shows.
    pub backup_sel: usize,
    pub vpn: sheets::vpn::State,
    pub backup_ui: backup_ui::Ui,
    exiting: bool,
}

impl Panel {
    pub fn boot(b: Boot) -> (Self, Task<Message>) {
        let _ = CORE.set(Arc::clone(&b.core));
        if let Ok(mut g) = UI_RX.lock() {
            *g = Some(b.ui_rx);
        }
        let now = Instant::now();
        let mut sampler = Sampler::new();
        let pulse = sampler.sample(1.0);
        let anim = |v: bool| Animation::new(v).duration(Duration::from_millis(420));
        let snap = b.core.subscribe().borrow().clone();
        let is_nested = b.nested_workspace.is_some();
        let initial_sheet = if is_nested {
            SheetId::Agent
        } else {
            std::env::var("SKETCH_PANEL_SHEET")
                .ok()
                .and_then(|v| {
                    SheetId::ALL
                        .into_iter()
                        .find(|s| s.name().eq_ignore_ascii_case(&v))
                })
                .unwrap_or(SheetId::Pulse)
        };
        let mut panel = Self {
            core: b.core,
            socket_path: b.socket_path,
            nested_workspace: b.nested_workspace,
            start_target: if is_nested {
                SessionTargetMode::Nested
            } else {
                SessionTargetMode::Host
            },
            snap,
            prev_pulse: pulse.clone(),
            pulse,
            sampler,
            last_sample: now,
            sampled_at: now,
            window: None,
            sheet: initial_sheet,
            drawn_at: now,
            now,
            duration: 1,
            caps: [anim(true), anim(true), anim(true), anim(false), anim(false)],
            mute: anim(false),
            dark: Animation::new(false).duration(Duration::from_millis(900)),
            pill: None,
            sched: None,
            power: None,
            backup: None,
            hardware: None,
            nixos: None,
            notice: None,
            busy: false,
            backup_sel: 0,
            vpn: Default::default(),
            backup_ui: backup_ui::Ui::default(),
            exiting: false,
        };
        panel.sync_pill();
        let task = if b.minimized {
            Task::none()
        } else {
            Task::batch([panel.open_window(), panel.refresh()])
        };
        (panel, task)
    }

    fn open_window(&mut self) -> Task<Message> {
        if let Some(id) = self.window {
            return window::gain_focus(id);
        }
        let settings = window::Settings {
            size: iced::Size::new(1200.0, 780.0),
            min_size: Some(iced::Size::new(860.0, 560.0)),
            platform_specific: window::settings::PlatformSpecific {
                application_id: sketch_core::APP_ID.into(),
                ..Default::default()
            },
            exit_on_close_request: false,
            ..Default::default()
        };
        let (id, open) = window::open(settings);
        self.window = Some(id);
        self.drawn_at = Instant::now();
        open.map(|_| Message::Opened)
    }

    pub fn title(&self, _id: window::Id) -> String {
        sketch_core::MAIN_WINDOW_TITLE.into()
    }

    pub fn lease_caps(&self) -> Option<&SessionCapabilities> {
        match &self.snap.lease {
            LeaseState::Active { capabilities, .. } | LeaseState::Paused { capabilities, .. } => {
                Some(capabilities)
            }
            _ => None,
        }
    }

    fn act<F, Fut>(&self, f: F) -> Task<Message>
    where
        F: FnOnce(Arc<DaemonCore>) -> Fut,
        Fut: std::future::Future<Output = DaemonSnapshot> + Send + 'static,
    {
        Task::perform(f(Arc::clone(&self.core)), |_| Message::Done)
    }

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Snapshot(snap) => {
                let now = Instant::now();
                if let Some(c) = match &snap.lease {
                    LeaseState::Active { capabilities, .. }
                    | LeaseState::Paused { capabilities, .. } => Some(capabilities.clone()),
                    _ => None,
                } {
                    for (i, cap) in Cap::ALL.iter().enumerate() {
                        let v = cap.get(&c);
                        if self.caps[i].value() != v {
                            self.caps[i].go_mut(v, now);
                        }
                    }
                }
                if self.mute.value() != snap.voice.muted {
                    self.mute.go_mut(snap.voice.muted, now);
                }
                self.snap = *snap;
                self.sync_pill();
                Task::none()
            }
            Message::Signal(sig) => match sig {
                UiSignal::OpenDashboard => self.open_window(),
                UiSignal::ApprovalArrived => {
                    self.sheet = SheetId::Agent;
                    self.drawn_at = Instant::now();
                    self.open_window()
                }
            },
            Message::Tray(cmd) => match cmd {
                TrayCmd::Open => self.open_window(),
                TrayCmd::Pause => self.act(|c| async move { c.pause_session().await }),
                TrayCmd::Resume => self.act(|c| async move { c.resume_session().await }),
                TrayCmd::Stop => self.act(|c| async move { c.stop_session().await }),
                TrayCmd::ToggleMute => {
                    let muted = !self.snap.voice.muted;
                    self.act(move |c| async move {
                        c.update_voice_from_ui(VoiceConfigPatch {
                            muted: Some(muted),
                            ..Default::default()
                        })
                        .await
                    })
                }
                TrayCmd::Quit => self.quit(),
            },
            Message::Sample => {
                let now = Instant::now();
                let dt = now.duration_since(self.last_sample).as_secs_f64();
                self.last_sample = now;
                self.prev_pulse = std::mem::take(&mut self.pulse);
                self.pulse = self.sampler.sample(dt);
                self.sampled_at = now;
                self.now = now;
                Task::none()
            }
            Message::Frame(now) => {
                self.now = now;
                Task::none()
            }
            Message::Hit(hit) => self.on_hit(hit),
            Message::Opened => Task::none(),
            Message::CloseRequested(id) => {
                // Closing the window hides the panel; the daemon keeps running in the tray.
                window::close(id)
            }
            Message::WindowClosed(id) => {
                if self.window == Some(id) {
                    self.window = None;
                }
                Task::none()
            }
            Message::Done => Task::none(),
            Message::Refresh => self.refresh(),
            Message::Data(d) => {
                match *d {
                    SheetData::Sched(s) => self.sched = Some(s),
                    SheetData::Power(s) => self.power = Some(s),
                    SheetData::Backup(s) => {
                        self.backup_ui.sync(&s);
                        self.backup = Some(s);
                    }
                    SheetData::Hardware(s) => self.hardware = Some(s),
                    SheetData::Nixos(s) => self.nixos = Some(s),
                    SheetData::Vpn(s) => self.vpn.data = Some(s),
                }
                Task::none()
            }
            Message::Acted(r) => {
                self.busy = false;
                self.notice = Some(match r {
                    Ok(m) => (Instant::now(), m, false),
                    Err(e) => (Instant::now(), e, true),
                });
                self.refresh()
            }
            Message::VpnLoaded(r) => self.on_vpn_loaded(r),
            Message::BackupUi(e) => {
                if self.backup_ui.event(*e) {
                    self.refresh()
                } else {
                    Task::none()
                }
            }
            Message::Key(k) => self
                .backup_ui
                .key(k, self.backup.as_ref(), self.backup_sel)
                .map(|e| Message::BackupUi(Box::new(e))),
            Message::Dark(d) => {
                if self.dark.value() != d {
                    self.dark.go_mut(d, Instant::now());
                }
                Task::none()
            }
            Message::Exit => iced::exit(),
        }
    }

    fn on_hit(&mut self, hit: Hit) -> Task<Message> {
        match hit {
            Hit::Sheet(s) => {
                if self.nested_workspace.is_some() && s != SheetId::Agent {
                    return Task::none();
                }
                if self.sheet != s {
                    self.sheet = s;
                    self.drawn_at = Instant::now();
                    self.notice = None;
                }
                self.refresh()
            }
            Hit::SchedPick(i) => {
                let Some(s) = &self.sched else {
                    return Task::none();
                };
                let Some(name) = s.supported.get(i).cloned() else {
                    return Task::none();
                };
                let mode = s.mode;
                self.run(
                    format!("SWITCHED TO {name}"),
                    sources::sched::switch(name, mode),
                )
            }
            Hit::SchedMode(m) => {
                let Some(name) = self.sched.as_ref().and_then(|s| s.current.clone()) else {
                    return Task::none();
                };
                let label = sources::sched::MODES
                    .get(m as usize)
                    .copied()
                    .unwrap_or("?");
                self.run(
                    format!("{name} NOW IN {label} MODE"),
                    sources::sched::switch(name, m),
                )
            }
            Hit::SchedRestore => self.run(
                "RESTORED THE DEFAULT SCHEDULER".into(),
                sources::sched::restore_default(),
            ),
            Hit::SchedStop => self.run(
                "STOPPED; THE KERNEL USES EEVDF".into(),
                sources::sched::stop(),
            ),
            Hit::Profile(i) => {
                let Some(prof) = self.power.as_ref().and_then(|p| p.profiles.get(i).cloned())
                else {
                    return Task::none();
                };
                self.run(
                    format!("PROFILE SET TO {prof}"),
                    sources::power::set_profile(prof),
                )
            }
            Hit::Governor(i) => {
                let Some(g) = self
                    .power
                    .as_ref()
                    .and_then(|p| p.governors.get(i).cloned())
                else {
                    return Task::none();
                };
                self.run(
                    format!("GOVERNOR SET TO {g}"),
                    sources::power::helper("governor", g),
                )
            }
            Hit::Epp(i) => {
                let Some(e) = self.power.as_ref().and_then(|p| p.epps.get(i).cloned()) else {
                    return Task::none();
                };
                self.run(format!("EPP SET TO {e}"), sources::power::helper("epp", e))
            }
            Hit::MaxFreq(i) => {
                let Some(p) = &self.power else {
                    return Task::none();
                };
                let k = sheets::power::cap_khz(p.hw_min_khz, p.hw_max_khz, i);
                self.run(
                    format!("MAX FREQUENCY CAPPED AT {:.2} GHz", k as f64 / 1e6),
                    sources::power::helper("max-freq", k.to_string()),
                )
            }
            Hit::Boost => {
                let on = !self.power.as_ref().and_then(|p| p.boost).unwrap_or(false);
                let v = if on { "on" } else { "off" };
                self.run(
                    format!("BOOST {}", v.to_uppercase()),
                    sources::power::helper("boost", v.into()),
                )
            }
            Hit::BackupTarget(i) => {
                self.backup_sel = i;
                Task::none()
            }
            Hit::BackupUi(a) => self
                .backup_ui
                .act(a, self.backup.as_ref(), self.backup_sel)
                .map(|e| Message::BackupUi(Box::new(e))),
            Hit::BackupRun(i) => {
                let Some(unit) = self
                    .backup
                    .as_ref()
                    .and_then(|b| b.jobs.get(i))
                    .map(|j| j.unit.clone())
                else {
                    return Task::none();
                };
                self.run(format!("STARTED {unit}"), sources::backup::run_now(unit))
            }
            Hit::Vpn(h) => self.on_vpn(h),
            Hit::Duration(i) => {
                self.duration = i.min(DURATIONS.len() - 1);
                Task::none()
            }
            Hit::StartTarget(target) => {
                if self.nested_workspace.is_none() {
                    self.start_target = target;
                }
                Task::none()
            }
            Hit::Start => {
                let secs = DURATIONS[self.duration].map(|m| m * 60);
                if self.nested_workspace.is_none() && self.start_target == SessionTargetMode::Nested
                {
                    let core = Arc::clone(&self.core);
                    self.run("STARTED NESTED WORKSPACE".into(), async move {
                        core.start_nested_workspace_from_ui(
                            secs,
                            SessionCapabilities::default(),
                            Some("panel start".into()),
                            NestedWorkspaceSpec::default(),
                        )
                        .await
                        .map(|_| ())
                    })
                } else {
                    self.act(move |c| async move {
                        c.start_session(secs, SessionCapabilities::default(), None)
                            .await
                    })
                }
            }
            Hit::Pause => self.act(|c| async move { c.pause_session().await }),
            Hit::Resume => self.act(|c| async move { c.resume_session().await }),
            Hit::Stop => self.act(|c| async move { c.stop_session().await }),
            Hit::Cap(cap) => {
                let on = !self.lease_caps().is_some_and(|c| cap.get(c));
                let patch = cap.patch(on);
                self.act(move |c| async move { c.update_capabilities(patch).await })
            }
            Hit::Approve(id, choice) => {
                let params = ResolveApprovalParams {
                    id: Some(id),
                    approved: choice.is_some(),
                    target: choice,
                    duration_secs: None,
                    capabilities: None,
                    note: None,
                };
                self.act(move |c| async move { c.resolve_approval(params).await })
            }
            Hit::StopNested(idx) => {
                let Some(ws_id) = self
                    .snap
                    .nested_workspaces
                    .get(idx)
                    .map(|w| w.session_id.clone())
                else {
                    return Task::none();
                };
                self.act(move |c| async move { c.stop_nested_workspace_from_ui(ws_id).await })
            }
            Hit::Mute => {
                let muted = !self.snap.voice.muted;
                self.act(move |c| async move {
                    c.update_voice_from_ui(VoiceConfigPatch {
                        muted: Some(muted),
                        ..Default::default()
                    })
                    .await
                })
            }
            Hit::Camera => {
                let action = if self.snap.virtual_camera.running {
                    VirtualCameraAction::Stop
                } else {
                    VirtualCameraAction::Start
                };
                self.act(
                    move |c| async move { c.handle_ui_virtual_camera(action, None, None).await },
                )
            }
        }
    }

    /// Runs a control action once; its outcome lands in the sheet's notice line.
    pub(crate) fn run<F>(&mut self, ok: String, fut: F) -> Task<Message>
    where
        F: std::future::Future<Output = Result<(), String>> + Send + 'static,
    {
        if self.busy {
            return Task::none();
        }
        self.busy = true;
        Task::perform(fut, move |r| Message::Acted(r.map(|()| ok.clone())))
    }

    fn refresh(&self) -> Task<Message> {
        let wrap = |d: SheetData| Message::Data(Box::new(d));
        match self.sheet {
            SheetId::Scheduler => Task::perform(sources::sched::read_state(), move |s| {
                wrap(SheetData::Sched(s))
            }),
            SheetId::Power => Task::perform(sources::power::read_state(), move |s| {
                wrap(SheetData::Power(s))
            }),
            SheetId::Backup => Task::perform(sources::backup::read_state(), move |s| {
                wrap(SheetData::Backup(s))
            }),
            SheetId::Nixos => Task::perform(sources::nixos::read_state(), move |s| {
                wrap(SheetData::Nixos(s))
            }),
            SheetId::Vpn => {
                Task::perform(sources::vpn::read_state(), move |s| wrap(SheetData::Vpn(s)))
            }
            SheetId::Hardware => {
                let outs = self.snap.outputs.clone();
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || sources::hardware::read_state(&outs))
                            .await
                            .unwrap_or_default()
                    },
                    move |s| wrap(SheetData::Hardware(s)),
                )
            }
            _ => Task::none(),
        }
    }

    fn quit(&mut self) -> Task<Message> {
        if self.exiting {
            return Task::none();
        }
        self.exiting = true;
        self.kill_pill();
        let core = Arc::clone(&self.core);
        let sock = self.socket_path.clone();
        Task::perform(
            async move {
                core.shutdown().await;
                sketch_daemon::cleanup_socket_file(&sock);
            },
            |_| Message::Exit,
        )
    }

    /// Runs the layer-shell pill as a child process while a session or approval is live
    /// (and keeps the workspace pill mapped inside nested `niri` workspaces).
    fn sync_pill(&mut self) {
        let want = self.nested_workspace.is_some()
            || !matches!(self.snap.lease, LeaseState::Stopped)
            || !self.snap.pending_approvals.is_empty();
        if let Some(child) = &mut self.pill
            && let Ok(Some(_)) = child.try_wait()
        {
            self.pill = None;
        }
        match (want, self.pill.is_some()) {
            (true, false) => {
                let exe = std::env::current_exe().unwrap_or_else(|_| "sketch-control-panel".into());
                match Command::new(exe)
                    .arg("--pill")
                    .arg("--socket")
                    .arg(&self.socket_path)
                    .spawn()
                {
                    Ok(child) => self.pill = Some(child),
                    Err(err) => tracing::warn!("could not start the agent pill: {err}"),
                }
            }
            (false, true) => self.kill_pill(),
            _ => {}
        }
    }

    fn kill_pill(&mut self) {
        if let Some(mut child) = self.pill.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn animating(&self) -> bool {
        let now = Instant::now();
        now.duration_since(self.drawn_at) < sheets::DRAW_IN
            || now.duration_since(self.sampled_at) < sheets::TWEEN
            || self.caps.iter().any(|a| a.is_animating(now))
            || self.mute.is_animating(now)
            || self.dark.is_animating(now)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Subscription::run(snapshots).map(|s| Message::Snapshot(Box::new(s))),
            Subscription::run(ui_signals).map(Message::Signal),
            Subscription::run(crate::appearance::dark_mode).map(Message::Dark),
            window::close_requests().map(Message::CloseRequested),
            window::close_events().map(Message::WindowClosed),
        ];
        if self.nested_workspace.is_none() {
            subs.push(Subscription::run(tray::commands).map(Message::Tray));
        }
        if self.window.is_some() {
            if let Some(every) = self.sheet.refresh_every() {
                subs.push(iced::time::every(every).map(|_| Message::Refresh));
            }
            if self.sheet == SheetId::Pulse {
                subs.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::Sample));
            }
            if self.sheet == SheetId::Agent && !matches!(self.snap.lease, LeaseState::Stopped) {
                subs.push(iced::time::every(Duration::from_secs(1)).map(Message::Frame));
            }
            if self.animating() {
                subs.push(window::frames().map(Message::Frame));
            }
        }
        Subscription::batch(subs)
    }

    pub fn view(&self, _id: window::Id) -> Element<'_, Message> {
        Canvas::new(SheetCanvas { panel: self })
            .width(Fill)
            .height(Fill)
            .into()
    }

    pub fn theme(&self, _id: window::Id) -> Theme {
        if self.dark.value() {
            Theme::Dark
        } else {
            Theme::Light
        }
    }
}

fn snapshots() -> impl Stream<Item = DaemonSnapshot> {
    iced::stream::channel(4, async |mut out| {
        use iced::futures::SinkExt;
        let Some(core) = CORE.get() else { return };
        let mut rx = core.subscribe();
        loop {
            let snap = rx.borrow_and_update().clone();
            if out.send(snap).await.is_err() || rx.changed().await.is_err() {
                break;
            }
        }
    })
}

fn ui_signals() -> impl Stream<Item = UiSignal> {
    iced::stream::channel(4, async |mut out| {
        use iced::futures::SinkExt;
        let rx = UI_RX.lock().ok().and_then(|mut g| g.take());
        let Some(mut rx) = rx else { return };
        while let Some(sig) = rx.recv().await {
            if out.send(sig).await.is_err() {
                break;
            }
        }
    })
}

/// Canvas program that draws the current sheet and turns clicks into [`Hit`]s.
struct SheetCanvas<'a> {
    panel: &'a Panel,
}

#[derive(Default)]
struct CanvasState {
    hover: Option<Hit>,
}

impl SheetCanvas<'_> {
    fn hit_at(&self, bounds: Rectangle, cursor: mouse::Cursor) -> Option<Hit> {
        let pos = cursor.position_in(bounds)?;
        let layout = sheets::Layout::new(bounds.size());
        let p = layout.to_sheet(pos);
        sheets::regions(self.panel, &layout)
            .into_iter()
            .find(|(r, _)| r.contains(p))
            .map(|(_, h)| h)
    }
}

/// A key press as form input.
fn typed(
    key: &keyboard::Key,
    text: Option<&str>,
    mods: keyboard::Modifiers,
) -> Option<backup_ui::Key> {
    use backup_ui::Key as K;
    use keyboard::key::Named;
    match key {
        keyboard::Key::Named(Named::Backspace) => Some(K::Backspace),
        keyboard::Key::Named(Named::Tab) => Some(K::Tab(mods.shift())),
        keyboard::Key::Named(Named::Enter) => Some(K::Enter),
        keyboard::Key::Named(Named::Escape) => Some(K::Escape),
        keyboard::Key::Named(Named::ArrowUp) => Some(K::Up),
        keyboard::Key::Named(Named::ArrowDown) => Some(K::Down),
        keyboard::Key::Character(c) if mods.command() => (c.as_str() == "v").then_some(K::Paste),
        _ => text
            .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
            .map(|t| K::Char(t.to_owned())),
    }
}

impl canvas::Program<Message> for SheetCanvas<'_> {
    type State = CanvasState;

    fn update(
        &self,
        state: &mut CanvasState,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let h = self.hit_at(bounds, cursor);
                if h != state.hover {
                    state.hover = h;
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => self
                .hit_at(bounds, cursor)
                .map(|h| canvas::Action::publish(Message::Hit(h)).and_capture()),
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modifiers,
                text,
                ..
            }) if self.panel.sheet == SheetId::Backup && self.panel.backup_ui.wants_keys() => {
                typed(key, text.as_deref(), *modifiers)
                    .map(|k| canvas::Action::publish(Message::Key(k)).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &CanvasState,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = pen::frame(renderer, bounds);
        let layout = sheets::Layout::new(bounds.size());
        {
            let t = self.panel.dark.interpolate(0.0, 1.0, Instant::now());
            let mut pen = Pen::new(&mut frame, Ink::for_dark(t), layout.fit);
            pen.paper(bounds.size());
            sheets::draw(&mut pen, self.panel, state.hover, &layout);
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        state: &CanvasState,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.hover.is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}
