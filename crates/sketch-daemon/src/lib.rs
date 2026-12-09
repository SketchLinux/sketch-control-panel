//! Core permission, IPC, voice, and Wayland coordinator shared by the control panel
//! and pure-Rust `sketchctl headless` modes.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use sketch_core::approval::DEFAULT_APPROVAL_TIMEOUT_SECS;
use sketch_core::ipc::{read_request, write_response};
use sketch_core::{
    ApprovalDecision, ApprovalManager, AuditLog, AuditOutcome, CapabilityPatch, ComputerUseStatus,
    DaemonSnapshot, IpcRequest, IpcResponse, LeaseController, LeaseState, M3Theme, PermissionError,
    PermissionErrorCode, ResolveApprovalParams, SessionCapabilities, VirtualCameraAction,
    VirtualCameraRequest, VoiceConfigPatch, now_ms,
};
use sketch_voice::VoiceEngine;
use sketch_wayland::DesktopBackend;
use tokio::io::BufReader;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, mpsc, watch};

pub const RECOMMENDED_NIRI_KDL: &str = r#"layer-rule {
    match namespace="^sketch-control-panel-overlay$"
    block-out-from "screencast"
}"#;

struct MutableState {
    lease: LeaseController,
    approvals: ApprovalManager,
    audit: AuditLog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiSignal {
    OpenDashboard,
    ApprovalArrived,
}

/// Central daemon coordinating session permissions, voice, Wayland, and IPC.
pub struct DaemonCore {
    pid: u32,
    state: Mutex<MutableState>,
    voice: VoiceEngine,
    desktop: DesktopBackend,
    theme: M3Theme,
    snapshot_tx: watch::Sender<DaemonSnapshot>,
    snapshot_rx: watch::Receiver<DaemonSnapshot>,
    ui_tx: Option<mpsc::UnboundedSender<UiSignal>>,
}

impl DaemonCore {
    pub fn new(ui_tx: Option<mpsc::UnboundedSender<UiSignal>>) -> Arc<Self> {
        let pid = std::process::id();
        let voice = VoiceEngine::default();
        let desktop = DesktopBackend::new(pid as i32);
        let theme = M3Theme::load_from_host();

        let initial_voice = sketch_core::VoiceStatus {
            muted: false,
            speaking: false,
            queue_depth: 0,
            config: sketch_core::VoiceConfig::default(),
            recent_utterances: Vec::new(),
        };
        let initial_vcam = sketch_core::VirtualCameraStatus {
            running: false,
            paused_slate: false,
            device: None,
            output: None,
            fps: 20,
            width: 1920,
            height: 1080,
            available_devices: sketch_wayland::vcam::discover_v4l2_devices(),
            last_error: None,
        };
        let initial_snap = DaemonSnapshot {
            pid,
            lease: LeaseState::Stopped,
            remaining_seconds: Some(0),
            pending_approvals: Vec::new(),
            voice: initial_voice,
            virtual_camera: initial_vcam,
            outputs: Vec::new(),
            windows: Vec::new(),
            focused_output: None,
            audit_log: Vec::new(),
            theme: theme.clone(),
            niri_window_rule_kdl: RECOMMENDED_NIRI_KDL.into(),
        };

        let (snapshot_tx, snapshot_rx) = watch::channel(initial_snap);
        let core = Arc::new(Self {
            pid,
            state: Mutex::new(MutableState {
                lease: LeaseController::new(),
                approvals: ApprovalManager::new(),
                audit: AuditLog::default(),
            }),
            voice,
            desktop,
            theme,
            snapshot_tx,
            snapshot_rx,
            ui_tx,
        });

        Self::spawn_background_tasks(&core);
        core
    }

    fn spawn_background_tasks(core: &Arc<Self>) {
        let tick_core = Arc::clone(core);
        tokio::spawn(async move {
            let _ = tick_core.publish_snapshot().await;
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                tick_core.on_second_tick().await;
            }
        });

        let voice_core = Arc::clone(core);
        let mut voice_rx = core.voice.subscribe();
        tokio::spawn(async move {
            while voice_rx.changed().await.is_ok() {
                let _ = voice_core.publish_snapshot().await;
            }
        });

        let vcam_core = Arc::clone(core);
        let mut vcam_rx = core.desktop.vcam().subscribe();
        tokio::spawn(async move {
            while vcam_rx.changed().await.is_ok() {
                let _ = vcam_core.publish_snapshot().await;
            }
        });
    }

    pub fn subscribe(&self) -> watch::Receiver<DaemonSnapshot> {
        self.snapshot_rx.clone()
    }

    pub fn desktop(&self) -> &DesktopBackend {
        &self.desktop
    }

    pub async fn shutdown(&self) {
        self.desktop.set_overlay_visible(false);
        self.voice.stop_speaking().await;
        self.desktop.reset_input_devices().await;
        self.desktop.vcam().stop().await;
    }

    async fn on_second_tick(&self) {
        let now = now_ms();
        let mut expired_lease = false;
        let mut had_activity = false;

        {
            let mut g = self.state.lock().await;
            if g.lease.tick(now) {
                expired_lease = true;
                g.audit.record(
                    "session",
                    "Session lease expired automatically",
                    AuditOutcome::Allowed,
                );
            }
            let expired_reqs = g.approvals.expire(now);
            for req in expired_reqs {
                had_activity = true;
                g.audit.record(
                    "request_computer_use",
                    format!("Approval timed out: {}", req.reason),
                    AuditOutcome::Denied,
                );
            }
            if !matches!(g.lease.state(), LeaseState::Stopped) || !g.approvals.is_empty() {
                had_activity = true;
            }
        }

        if expired_lease {
            self.desktop.reset_input_devices().await;
            self.desktop.vcam().stop().await;
        }

        if expired_lease || had_activity {
            let _ = self.publish_snapshot().await;
        }
    }

    pub async fn publish_snapshot(&self) -> DaemonSnapshot {
        let now = now_ms();
        let (lease, remaining_seconds, pending_approvals, audit_log) = {
            let mut g = self.state.lock().await;
            g.lease.tick(now);
            let lease = g.lease.state().clone();
            let rem = lease.remaining_seconds(now);
            (lease, rem, g.approvals.list(), g.audit.entries())
        };

        let overlay_active = !matches!(lease, LeaseState::Stopped) || !pending_approvals.is_empty();
        self.desktop.set_overlay_visible(overlay_active);

        let voice = self.voice.status().await;
        let virtual_camera = self.desktop.vcam().status().await;
        let (outputs, windows, focused_output) = self.desktop.list_outputs_and_windows().await;

        let snap = DaemonSnapshot {
            pid: self.pid,
            lease,
            remaining_seconds,
            pending_approvals,
            voice,
            virtual_camera,
            outputs,
            windows,
            focused_output,
            audit_log,
            theme: self.theme.clone(),
            niri_window_rule_kdl: RECOMMENDED_NIRI_KDL.into(),
        };
        let _ = self.snapshot_tx.send(snap.clone());
        snap
    }

    async fn record_audit(&self, tool: &str, summary: impl Into<String>, outcome: AuditOutcome) {
        self.state.lock().await.audit.record(tool, summary, outcome);
        let _ = self.publish_snapshot().await;
    }

    fn outcome_for_perm(err: &PermissionError) -> AuditOutcome {
        match err.code {
            PermissionErrorCode::SessionPaused => AuditOutcome::Paused,
            PermissionErrorCode::ProtectedWindowGeometry
            | PermissionErrorCode::PinnedWindowViolation => AuditOutcome::BlockedGeometry,
            PermissionErrorCode::SessionStopped | PermissionErrorCode::CapabilityDisabled => {
                AuditOutcome::Denied
            }
        }
    }

    pub async fn start_session(
        &self,
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        reason: Option<String>,
    ) -> DaemonSnapshot {
        let want_vcam = capabilities.allow_virtual_camera;
        {
            let mut g = self.state.lock().await;
            g.lease
                .start(now_ms(), duration_secs, capabilities, reason.clone());
            g.audit.record(
                "session",
                format!(
                    "Session started (duration_secs={duration_secs:?}, reason={})",
                    reason.as_deref().unwrap_or("operator")
                ),
                AuditOutcome::Allowed,
            );
        }
        self.desktop.vcam().set_paused_slate(false).await;
        if want_vcam {
            let (_, _, focused) = self.desktop.list_outputs_and_windows().await;
            let _ = self.desktop.vcam().start(None, focused, 20, false).await;
        }
        self.publish_snapshot().await
    }

    pub async fn pause_session(&self) -> DaemonSnapshot {
        let transitioned = {
            let mut g = self.state.lock().await;
            let ok = g.lease.pause(now_ms());
            if ok {
                g.audit.record(
                    "session",
                    "Session paused by operator",
                    AuditOutcome::Paused,
                );
            }
            ok
        };
        if transitioned {
            self.desktop.reset_input_devices().await;
            self.desktop.vcam().set_paused_slate(true).await;
        }
        self.publish_snapshot().await
    }

    pub async fn resume_session(&self) -> DaemonSnapshot {
        let transitioned = {
            let mut g = self.state.lock().await;
            let ok = g.lease.resume(now_ms());
            if ok {
                g.audit.record(
                    "session",
                    "Session resumed by operator",
                    AuditOutcome::Allowed,
                );
            }
            ok
        };
        if transitioned {
            self.desktop.vcam().set_paused_slate(false).await;
        }
        self.publish_snapshot().await
    }

    pub async fn stop_session(&self) -> DaemonSnapshot {
        {
            let mut g = self.state.lock().await;
            if g.lease.stop() {
                g.audit.record(
                    "session",
                    "Session stopped by operator",
                    AuditOutcome::Allowed,
                );
            }
        }
        self.desktop.reset_input_devices().await;
        self.desktop.vcam().stop().await;
        self.publish_snapshot().await
    }

    pub async fn update_capabilities(&self, patch: CapabilityPatch) -> DaemonSnapshot {
        let (is_paused, allow_input, allow_vcam) = {
            let mut g = self.state.lock().await;
            g.lease.update_capabilities(&patch);
            let st = g.lease.state();
            let is_paused = st.is_paused();
            let caps = st.capabilities().cloned().unwrap_or_default();
            g.audit.record(
                "capabilities",
                format!(
                    "Updated capabilities (capture={}, atspi={}, input={}, vcam={}, pin={:?})",
                    caps.allow_capture,
                    caps.allow_atspi,
                    caps.allow_input,
                    caps.allow_virtual_camera,
                    caps.pinned_window_id
                ),
                AuditOutcome::Allowed,
            );
            (is_paused, caps.allow_input, caps.allow_virtual_camera)
        };

        if !allow_input {
            self.desktop.reset_input_devices().await;
        }
        if !allow_vcam {
            self.desktop.vcam().stop().await;
        } else if patch.allow_virtual_camera == Some(true)
            && !self.desktop.vcam().status().await.running
        {
            let (_, _, focused) = self.desktop.list_outputs_and_windows().await;
            let _ = self
                .desktop
                .vcam()
                .start(None, focused, 20, is_paused)
                .await;
        }
        self.publish_snapshot().await
    }

    pub async fn resolve_approval(&self, params: ResolveApprovalParams) -> DaemonSnapshot {
        let resolved = {
            let mut g = self.state.lock().await;
            let fallback_req = params
                .id
                .and_then(|id| g.approvals.list().into_iter().find(|r| r.id == id))
                .or_else(|| g.approvals.list().into_iter().next());

            let decision = if params.approved {
                let dur = params
                    .duration_secs
                    .or_else(|| fallback_req.as_ref().and_then(|r| r.duration_secs));
                let caps = params
                    .capabilities
                    .clone()
                    .or_else(|| fallback_req.as_ref().map(|r| r.capabilities.clone()))
                    .unwrap_or_default();
                ApprovalDecision::Approved {
                    duration_secs: dur,
                    capabilities: caps,
                }
            } else {
                ApprovalDecision::Denied {
                    note: params.note.clone(),
                }
            };
            g.approvals
                .resolve(params.id, decision.clone())
                .map(|req| (req, decision))
        };

        if let Some((req, decision)) = resolved {
            match decision {
                ApprovalDecision::Approved {
                    duration_secs,
                    capabilities,
                } => {
                    return self
                        .start_session(duration_secs, capabilities, Some(req.reason))
                        .await;
                }
                ApprovalDecision::Denied { .. } => {
                    self.record_audit(
                        "request_computer_use",
                        format!("Operator denied request: {}", req.reason),
                        AuditOutcome::Denied,
                    )
                    .await;
                }
                ApprovalDecision::TimedOut => {}
            }
        }
        self.publish_snapshot().await
    }

    pub async fn handle_ipc(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Ping => {
                IpcResponse::ok(&serde_json::json!({ "ok": true, "pid": self.pid }))
            }
            IpcRequest::GetSnapshot => IpcResponse::ok(&self.publish_snapshot().await),
            IpcRequest::ComputerUseStatus => {
                let snap = self.publish_snapshot().await;
                IpcResponse::ok(&ComputerUseStatus {
                    lease: snap.lease,
                    remaining_seconds: snap.remaining_seconds,
                    pending_approvals: snap.pending_approvals,
                    virtual_camera: snap.virtual_camera,
                    outputs: snap.outputs,
                    focused_output: snap.focused_output,
                })
            }
            IpcRequest::OpenDashboard => {
                if let Some(ref tx) = self.ui_tx {
                    let _ = tx.send(UiSignal::OpenDashboard);
                }
                IpcResponse::ok(&serde_json::json!({ "opened": true }))
            }
            IpcRequest::Speak { text, interrupt } => {
                match self.voice.speak(text.clone(), interrupt).await {
                    Ok(st) => {
                        self.record_audit(
                            "speak",
                            format!("Utterance ({} chars, muted={})", text.len(), st.muted),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&st)
                    }
                    Err(err) => {
                        self.record_audit("speak", format!("{err}"), AuditOutcome::Error)
                            .await;
                        IpcResponse::err_msg(format!("{err:#}"))
                    }
                }
            }
            IpcRequest::StopSpeaking => IpcResponse::ok(&self.voice.stop_speaking().await),
            IpcRequest::VoiceStatus => IpcResponse::ok(&self.voice.status().await),
            IpcRequest::UpdateVoiceConfig { patch } => {
                IpcResponse::ok(&self.voice.update_config(patch).await)
            }
            IpcRequest::RequestComputerUse {
                reason,
                duration_secs,
                capabilities,
            } => {
                let rx = {
                    let mut g = self.state.lock().await;
                    let (_, rx) = g.approvals.enqueue(
                        now_ms(),
                        reason.clone(),
                        duration_secs,
                        capabilities,
                        Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS),
                    );
                    g.audit.record(
                        "request_computer_use",
                        format!("Pending operator approval: {reason}"),
                        AuditOutcome::Allowed,
                    );
                    rx
                };
                let _ = self.publish_snapshot().await;
                if let Some(ref tx) = self.ui_tx {
                    let _ = tx.send(UiSignal::ApprovalArrived);
                }

                let voice_st = self.voice.status().await;
                if voice_st.config.announce_requests && !voice_st.muted {
                    let _ = self
                        .voice
                        .speak(format!("Computer use requested: {reason}"), false)
                        .await;
                }

                match rx.await {
                    Ok(decision) => IpcResponse::ok(&decision),
                    Err(_) => IpcResponse::ok(&ApprovalDecision::TimedOut),
                }
            }
            IpcRequest::ResolveApproval(params) => {
                IpcResponse::ok(&self.resolve_approval(params).await)
            }
            IpcRequest::StartSession {
                duration_secs,
                capabilities,
                reason,
            } => IpcResponse::ok(
                &self
                    .start_session(duration_secs, capabilities, reason)
                    .await,
            ),
            IpcRequest::PauseSession => IpcResponse::ok(&self.pause_session().await),
            IpcRequest::ResumeSession => IpcResponse::ok(&self.resume_session().await),
            IpcRequest::StopSession => IpcResponse::ok(&self.stop_session().await),
            IpcRequest::UpdateCapabilities { patch } => {
                IpcResponse::ok(&self.update_capabilities(patch).await)
            }
            IpcRequest::CaptureScreen(cap_req) => {
                let check = {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    g.lease.state().check_capture(now_ms()).cloned()
                };
                if let Err(perm) = check {
                    self.record_audit(
                        "capture_screen",
                        &perm.message,
                        Self::outcome_for_perm(&perm),
                    )
                    .await;
                    return IpcResponse::err_perm(perm);
                }
                match self.desktop.capture_screen(&cap_req).await {
                    Ok(resp) => {
                        self.record_audit(
                            "capture_screen",
                            format!(
                                "Captured `{}` ({}x{} PNG)",
                                resp.output, resp.image_width, resp.image_height
                            ),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&resp)
                    }
                    Err(err) => {
                        self.record_audit("capture_screen", format!("{err}"), AuditOutcome::Error)
                            .await;
                        IpcResponse::err_msg(format!("{err:#}"))
                    }
                }
            }
            IpcRequest::NiriState => {
                let check = {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    g.lease.state().check_niri_read(now_ms()).cloned()
                };
                if let Err(perm) = check {
                    self.record_audit("niri_state", &perm.message, Self::outcome_for_perm(&perm))
                        .await;
                    return IpcResponse::err_perm(perm);
                }
                match self.desktop.niri_state().await {
                    Ok(st) => {
                        self.record_audit(
                            "niri_state",
                            format!("Queried {} window(s)", st.windows.len()),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&st)
                    }
                    Err(err) => IpcResponse::err_msg(format!("{err:#}")),
                }
            }
            IpcRequest::NiriAction { action } => {
                let check = {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    g.lease.state().check_input(now_ms()).cloned()
                };
                let caps = match check {
                    Ok(c) => c,
                    Err(perm) => {
                        self.record_audit(
                            "niri_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        return IpcResponse::err_perm(perm);
                    }
                };
                match self
                    .desktop
                    .niri_action(&action, caps.pinned_window_id)
                    .await
                {
                    Ok(()) => {
                        self.record_audit(
                            "niri_action",
                            format!("{action:?}"),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&serde_json::json!({ "ok": true }))
                    }
                    Err(perm) => {
                        self.record_audit(
                            "niri_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        IpcResponse::err_perm(perm)
                    }
                }
            }
            IpcRequest::AtspiTree(tree_req) => {
                let check = {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    g.lease.state().check_atspi_read(now_ms()).cloned()
                };
                let caps = match check {
                    Ok(c) => c,
                    Err(perm) => {
                        self.record_audit(
                            "atspi_tree",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        return IpcResponse::err_perm(perm);
                    }
                };
                match self
                    .desktop
                    .atspi_tree(&tree_req, caps.pinned_window_id)
                    .await
                {
                    Ok(resp) => {
                        self.record_audit(
                            "atspi_tree",
                            format!(
                                "Inspected {} app(s), {} node(s)",
                                resp.applications_scanned, resp.nodes_returned
                            ),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&resp)
                    }
                    Err(perm) => {
                        self.record_audit(
                            "atspi_tree",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        IpcResponse::err_perm(perm)
                    }
                }
            }
            IpcRequest::AtspiAction(act_req) => {
                let check = {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    g.lease.state().check_atspi_action(now_ms()).cloned()
                };
                let caps = match check {
                    Ok(c) => c,
                    Err(perm) => {
                        self.record_audit(
                            "atspi_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        return IpcResponse::err_perm(perm);
                    }
                };
                match self
                    .desktop
                    .atspi_action(&act_req, caps.pinned_window_id)
                    .await
                {
                    Ok(resp) => {
                        self.record_audit(
                            "atspi_action",
                            format!("`{}` on `{}`", resp.executed_action, resp.node_id),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&resp)
                    }
                    Err(perm) => {
                        self.record_audit(
                            "atspi_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        IpcResponse::err_perm(perm)
                    }
                }
            }
            IpcRequest::MouseAction(mouse_req) => {
                let check = {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    g.lease.state().check_input(now_ms()).cloned()
                };
                let caps = match check {
                    Ok(c) => c,
                    Err(perm) => {
                        self.record_audit(
                            "mouse_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        return IpcResponse::err_perm(perm);
                    }
                };
                match self
                    .desktop
                    .mouse_action(&mouse_req, caps.pinned_window_id)
                    .await
                {
                    Ok(summary) => {
                        self.record_audit("mouse_action", &summary, AuditOutcome::Allowed)
                            .await;
                        IpcResponse::ok(&summary)
                    }
                    Err(perm) => {
                        self.record_audit(
                            "mouse_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        IpcResponse::err_perm(perm)
                    }
                }
            }
            IpcRequest::KeyboardAction(kbd_req) => {
                let check = {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    g.lease.state().check_input(now_ms()).cloned()
                };
                let caps = match check {
                    Ok(c) => c,
                    Err(perm) => {
                        self.record_audit(
                            "keyboard_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        return IpcResponse::err_perm(perm);
                    }
                };
                match self
                    .desktop
                    .keyboard_action(&kbd_req, caps.pinned_window_id)
                    .await
                {
                    Ok(summary) => {
                        self.record_audit("keyboard_action", &summary, AuditOutcome::Allowed)
                            .await;
                        IpcResponse::ok(&summary)
                    }
                    Err(perm) => {
                        self.record_audit(
                            "keyboard_action",
                            &perm.message,
                            Self::outcome_for_perm(&perm),
                        )
                        .await;
                        IpcResponse::err_perm(perm)
                    }
                }
            }
            IpcRequest::VirtualCamera(vc_req) => {
                let is_paused = if matches!(
                    vc_req.action,
                    VirtualCameraAction::Status | VirtualCameraAction::ListDevices
                ) {
                    self.state.lock().await.lease.state().is_paused()
                } else {
                    let mut g = self.state.lock().await;
                    g.lease.tick(now_ms());
                    if vc_req.action == VirtualCameraAction::Start
                        && let Err(perm) = g.lease.state().check_virtual_cam(now_ms())
                    {
                        let p = perm.clone();
                        drop(g);
                        self.record_audit("virtual_camera", &p.message, Self::outcome_for_perm(&p))
                            .await;
                        return IpcResponse::err_perm(p);
                    }
                    g.lease.state().is_paused()
                };

                match self.desktop.virtual_camera(&vc_req, is_paused).await {
                    Ok(st) => {
                        self.record_audit(
                            "virtual_camera",
                            format!("{:?} (running={})", vc_req.action, st.running),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&st)
                    }
                    Err(err) => {
                        self.record_audit("virtual_camera", format!("{err}"), AuditOutcome::Error)
                            .await;
                        IpcResponse::err_msg(format!("{err:#}"))
                    }
                }
            }
        }
    }

    pub async fn handle_ui_virtual_camera(
        &self,
        action: VirtualCameraAction,
        device: Option<String>,
        fps: Option<u32>,
    ) -> DaemonSnapshot {
        let is_paused = self.state.lock().await.lease.state().is_paused();
        let req = VirtualCameraRequest {
            action,
            device,
            output: None,
            fps,
        };
        if let Err(err) = self.desktop.virtual_camera(&req, is_paused).await {
            self.record_audit("virtual_camera", format!("{err}"), AuditOutcome::Error)
                .await;
        }
        self.publish_snapshot().await
    }

    pub async fn update_voice_from_ui(&self, patch: VoiceConfigPatch) -> DaemonSnapshot {
        let _ = self.voice.update_config(patch).await;
        self.publish_snapshot().await
    }

    pub async fn speak_from_ui(&self, text: String, interrupt: bool) -> DaemonSnapshot {
        let _ = self.voice.speak(text, interrupt).await;
        self.publish_snapshot().await
    }

    pub async fn stop_speaking_from_ui(&self) -> DaemonSnapshot {
        let _ = self.voice.stop_speaking().await;
        self.publish_snapshot().await
    }
}

/// Binds the Unix domain socket for IPC, cleaning up any stale socket from an exited process.
pub async fn bind_ipc_listener(socket_path: &Path) -> anyhow::Result<UnixListener> {
    let parent = socket_path
        .parent()
        .context("IPC socket path has no parent directory")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("cannot create socket directory {}", parent.display()))?;
    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));

    if socket_path.exists() {
        let client = sketch_core::IpcClient::new(socket_path.to_owned());
        if client.is_alive().await {
            bail!(
                "another `sketch-control-panel` daemon is already listening on {}",
                socket_path.display()
            );
        }
        let _ = fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("cannot bind IPC socket {}", socket_path.display()))?;
    let _ = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600));
    Ok(listener)
}

/// Serves incoming IPC connections until `listener` is dropped.
pub async fn serve_ipc_loop(listener: UnixListener, core: Arc<DaemonCore>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        let core_ref = Arc::clone(&core);
        tokio::spawn(async move {
            let _ = handle_client_stream(stream, core_ref).await;
        });
    }
}

async fn handle_client_stream(stream: UnixStream, core: Arc<DaemonCore>) -> anyhow::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    while let Some(req) = read_request(&mut reader).await? {
        let resp = core.handle_ipc(req).await;
        write_response(&mut write_half, &resp).await?;
    }
    Ok(())
}

/// Removes the socket file on daemon exit.
pub fn cleanup_socket_file(path: &PathBuf) {
    let _ = fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sketch_core::{AtspiTreeRequest, CaptureRequest, IpcClient};

    #[tokio::test]
    async fn ipc_enforces_stopped_approval_pause_and_granular_toggles() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let sock = tmp.path().join("daemon.sock");
        let core = DaemonCore::new(None);
        core.voice.set_muted(true).await;

        let listener = bind_ipc_listener(&sock).await?;
        let server_core = Arc::clone(&core);
        tokio::spawn(async move {
            serve_ipc_loop(listener, server_core).await;
        });

        let client = IpcClient::new(sock);

        let cap_res = client
            .call::<sketch_core::CaptureResponse>(&IpcRequest::CaptureScreen(
                CaptureRequest::default(),
            ))
            .await;
        let Err(cap_err) = cap_res else {
            anyhow::bail!("expected CaptureScreen to fail while Stopped");
        };
        assert_eq!(
            cap_err.permission.map(|p| p.code),
            Some(PermissionErrorCode::SessionStopped)
        );

        let client_req = client.clone();
        let approval_task = tokio::spawn(async move {
            client_req
                .call::<ApprovalDecision>(&IpcRequest::RequestComputerUse {
                    reason: "integration test".into(),
                    duration_secs: Some(300),
                    capabilities: SessionCapabilities {
                        allow_capture: true,
                        allow_atspi: false,
                        allow_input: true,
                        allow_virtual_camera: false,
                        pinned_window_id: None,
                    },
                })
                .await
                .map_err(|e| anyhow::anyhow!(e.message))
        });

        tokio::time::sleep(Duration::from_millis(60)).await;
        let _snap: DaemonSnapshot = client
            .call(&IpcRequest::ResolveApproval(ResolveApprovalParams {
                id: None,
                approved: true,
                duration_secs: None,
                capabilities: None,
                note: None,
            }))
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;

        let decision = approval_task.await??;
        assert!(matches!(decision, ApprovalDecision::Approved { .. }));

        let atspi_res = client
            .call::<sketch_core::AtspiTreeResponse>(&IpcRequest::AtspiTree(
                AtspiTreeRequest::default(),
            ))
            .await;
        let Err(atspi_err) = atspi_res else {
            anyhow::bail!("expected AtspiTree to fail while allow_atspi=false");
        };
        assert_eq!(
            atspi_err.permission.map(|p| p.code),
            Some(PermissionErrorCode::CapabilityDisabled)
        );

        let _: DaemonSnapshot = client
            .call(&IpcRequest::PauseSession)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let paused_res = client
            .call::<sketch_core::CaptureResponse>(&IpcRequest::CaptureScreen(
                CaptureRequest::default(),
            ))
            .await;
        let Err(paused_err) = paused_res else {
            anyhow::bail!("expected CaptureScreen to fail while Paused");
        };
        assert_eq!(
            paused_err.permission.map(|p| p.code),
            Some(PermissionErrorCode::SessionPaused)
        );

        let stopped_snap: DaemonSnapshot = client
            .call(&IpcRequest::StopSession)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        assert_eq!(stopped_snap.lease, LeaseState::Stopped);
        core.shutdown().await;
        Ok(())
    }
}
