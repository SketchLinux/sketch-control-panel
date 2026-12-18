//! Core permission, IPC, voice, and Wayland coordinator shared by the control panel
//! and pure-Rust `sketchctl headless` modes.

pub mod nested;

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
    DaemonSnapshot, EnqueueApproval, IpcRequest, IpcResponse, LeaseController, LeaseState, M3Theme,
    NestedWorkspaceSpec, PermissionError, PermissionErrorCode, ResolveApprovalParams,
    SessionCapabilities, SessionTargetMode, VirtualCameraAction, VirtualCameraRequest,
    VoiceConfigPatch, now_ms,
};
use sketch_voice::VoiceEngine;
use sketch_wayland::DesktopBackend;
use tokio::io::BufReader;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, MutexGuard, mpsc, watch};

pub use nested::{NestedEvent, NestedWorkspaceSupervisor};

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

/// Central daemon coordinating session permissions, voice, Wayland, nested workspaces, and IPC.
pub struct DaemonCore {
    pid: u32,
    target: SessionTargetMode,
    workspace_id: Option<String>,
    state: Mutex<MutableState>,
    voice: VoiceEngine,
    desktop: DesktopBackend,
    nested: NestedWorkspaceSupervisor,
    theme: M3Theme,
    snapshot_tx: watch::Sender<DaemonSnapshot>,
    snapshot_rx: watch::Receiver<DaemonSnapshot>,
    ui_tx: Option<mpsc::UnboundedSender<UiSignal>>,
}

impl DaemonCore {
    pub fn new(ui_tx: Option<mpsc::UnboundedSender<UiSignal>>) -> Arc<Self> {
        let env_ws = std::env::var("SKETCH_NESTED_WORKSPACE_ID")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        Self::new_for_workspace(ui_tx, env_ws)
    }

    pub fn new_for_workspace(
        ui_tx: Option<mpsc::UnboundedSender<UiSignal>>,
        workspace_id: Option<String>,
    ) -> Arc<Self> {
        let pid = std::process::id();
        let target = if workspace_id.is_some() {
            SessionTargetMode::Nested
        } else {
            SessionTargetMode::Host
        };
        let voice = VoiceEngine::default();
        let desktop = DesktopBackend::new(pid as i32);
        let nested = NestedWorkspaceSupervisor::new();
        let theme = M3Theme::load_from_host();

        let initial_voice = sketch_core::VoiceStatus {
            muted: false,
            speaking: false,
            listening: false,
            live_mode: false,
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
            target,
            workspace_id: workspace_id.clone(),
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
            nested_workspaces: Vec::new(),
        };

        let (snapshot_tx, snapshot_rx) = watch::channel(initial_snap);
        let core = Arc::new(Self {
            pid,
            target,
            workspace_id,
            state: Mutex::new(MutableState {
                lease: LeaseController::new(),
                approvals: ApprovalManager::new(),
                audit: AuditLog::default(),
            }),
            voice,
            desktop,
            nested,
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

    pub fn target(&self) -> SessionTargetMode {
        self.target
    }

    pub fn workspace_id(&self) -> Option<&str> {
        self.workspace_id.as_deref()
    }

    /// Closes the nested workspaces that an earlier daemon left behind when it
    /// did not stop cleanly. Call once at the start of a host daemon.
    pub async fn close_orphaned_workspaces(&self) {
        if self.target == SessionTargetMode::Host {
            self.nested.reap_orphans().await;
        }
    }

    pub async fn shutdown(&self) {
        self.desktop.set_overlay_visible(false);
        self.nested.shutdown_all().await;
        self.voice.shutdown().await;
        self.desktop.reset_input_devices().await;
        self.desktop.vcam().stop().await;
    }

    /// Advances the lease clock. The caller that sees the lease expire releases
    /// what the session held, so the result does not depend on which of the
    /// callers (the timer, a status request, a tool call) comes first.
    async fn tick_lease(&self) -> bool {
        let expired = {
            let mut g = self.state.lock().await;
            let expired = g.lease.tick(now_ms());
            if expired {
                g.audit.record(
                    "session",
                    "Session lease expired automatically",
                    AuditOutcome::Allowed,
                );
            }
            expired
        };
        if expired {
            self.release_session_resources().await;
        }
        expired
    }

    /// Locks the state with the lease clock advanced.
    async fn current_state(&self) -> MutexGuard<'_, MutableState> {
        self.tick_lease().await;
        self.state.lock().await
    }

    /// Stops everything that only a running session can use.
    async fn release_session_resources(&self) {
        self.voice.cancel_listen().await;
        self.voice.set_live_mode(false).await;
        self.desktop.reset_input_devices().await;
        self.desktop.vcam().stop().await;
    }

    async fn on_second_tick(&self) {
        let nested_events = if self.target == SessionTargetMode::Host {
            self.nested.supervise().await
        } else {
            Vec::new()
        };
        let mut changed = self.tick_lease().await;

        {
            let mut g = self.state.lock().await;
            for event in nested_events {
                changed = true;
                let summary = match event {
                    NestedEvent::WindowClosed(id) => {
                        format!("Nested workspace `{id}` window closed")
                    }
                    NestedEvent::IdleClosed(id) => format!(
                        "Nested workspace `{id}` closed: no lease for {} minutes",
                        nested::IDLE_GRACE.as_secs() / 60
                    ),
                };
                g.audit
                    .record("nested_workspace", summary, AuditOutcome::Allowed);
            }
            for req in g.approvals.expire(now_ms()) {
                g.audit.record(
                    "request_computer_use",
                    format!("Approval timed out: {}", req.reason),
                    AuditOutcome::Denied,
                );
            }
            if !matches!(g.lease.state(), LeaseState::Stopped) || !g.approvals.is_empty() {
                changed = true;
            }
        }

        if changed {
            let _ = self.publish_snapshot().await;
        }
    }

    pub async fn publish_snapshot(&self) -> DaemonSnapshot {
        let now = now_ms();
        let (lease, remaining_seconds, pending_approvals, audit_log) = {
            let g = self.current_state().await;
            let lease = g.lease.state().clone();
            let rem = lease.remaining_seconds(now);
            (lease, rem, g.approvals.list(), g.audit.entries())
        };

        let overlay_active = self.target == SessionTargetMode::Nested
            || !matches!(lease, LeaseState::Stopped)
            || !pending_approvals.is_empty();
        self.desktop.set_overlay_visible(overlay_active);

        let voice = self.voice.status().await;
        let virtual_camera = self.desktop.vcam().status().await;
        let nested_workspaces = if self.target == SessionTargetMode::Host {
            self.nested.list().await
        } else {
            Vec::new()
        };
        // A host session does not reach into a nested workspace: that workspace
        // has its own lease, and its pill is drawn inside its window.
        self.desktop.set_guarded_pids(
            nested_workspaces
                .iter()
                .filter_map(|ws| i32::try_from(ws.compositor_pid).ok())
                .collect(),
        );
        let (outputs, windows, focused_output) = self.desktop.list_outputs_and_windows().await;

        let snap = DaemonSnapshot {
            pid: self.pid,
            target: self.target,
            workspace_id: self.workspace_id.clone(),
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
            nested_workspaces,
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
        let mut capabilities = capabilities;
        // The harness can announce its voice call with `set_live_mode` before it
        // has a session; a new session does not switch that off.
        capabilities.live_mode |= self.voice.status().await.live_mode;
        let want_vcam = capabilities.allow_virtual_camera;
        let want_live = capabilities.live_mode;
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
        if want_live {
            self.voice.set_live_mode(true).await;
        }
        self.desktop.vcam().set_paused_slate(false).await;
        if want_vcam {
            let (_, _, focused) = self.desktop.list_outputs_and_windows().await;
            let _ = self.desktop.vcam().start(None, focused, 20, false).await;
        }
        self.publish_snapshot().await
    }

    pub async fn start_nested_workspace_from_ui(
        &self,
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        reason: Option<String>,
        spec: NestedWorkspaceSpec,
    ) -> Result<sketch_core::NestedWorkspaceInfo, String> {
        match self
            .nested
            .start_workspace(duration_secs, capabilities, reason, spec)
            .await
        {
            Ok(info) => {
                self.record_audit(
                    "nested_workspace",
                    format!("Started nested workspace `{}`", info.session_id),
                    AuditOutcome::Allowed,
                )
                .await;
                Ok(info)
            }
            Err(err) => {
                let msg = format!("{err:#}");
                self.record_audit("nested_workspace", &msg, AuditOutcome::Error)
                    .await;
                Err(msg)
            }
        }
    }

    pub async fn stop_nested_workspace_from_ui(&self, session_id: String) -> DaemonSnapshot {
        if self.nested.stop_workspace(&session_id).await {
            self.record_audit(
                "nested_workspace",
                format!("Stopped nested workspace `{session_id}`"),
                AuditOutcome::Allowed,
            )
            .await;
        }
        self.publish_snapshot().await
    }

    pub async fn pause_session(&self) -> DaemonSnapshot {
        let transitioned = {
            let mut g = self.current_state().await;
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
            self.voice.cancel_listen().await;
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
        self.release_session_resources().await;
        self.publish_snapshot().await
    }

    pub async fn update_capabilities(&self, patch: CapabilityPatch) -> DaemonSnapshot {
        let (is_paused, allow_input, allow_vcam, allow_mic, live_mode) = {
            let mut g = self.state.lock().await;
            g.lease.update_capabilities(&patch);
            let st = g.lease.state();
            let is_paused = st.is_paused();
            let caps = st.capabilities().cloned().unwrap_or_default();
            g.audit.record(
                "capabilities",
                format!(
                    "Updated capabilities (capture={}, atspi={}, input={}, vcam={}, mic={}, live={}, pin={:?})",
                    caps.allow_capture,
                    caps.allow_atspi,
                    caps.allow_input,
                    caps.allow_virtual_camera,
                    caps.allow_microphone,
                    caps.live_mode,
                    caps.pinned_window_id
                ),
                AuditOutcome::Allowed,
            );
            (
                is_paused,
                caps.allow_input,
                caps.allow_virtual_camera,
                caps.allow_microphone,
                caps.live_mode,
            )
        };

        if !allow_mic {
            self.voice.cancel_listen().await;
        }
        if patch.live_mode.is_some() {
            self.voice.set_live_mode(live_mode).await;
        }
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
        // The request leaves the queue here. An `id` that is not pending any more
        // (it expired, or another control resolved it) resolves nothing: the
        // operator decided about that request and not about a different one.
        let Some(claimed) = self.state.lock().await.approvals.claim(params.id) else {
            return self.publish_snapshot().await;
        };
        let req = claimed.request.clone();

        if !params.approved {
            claimed.respond(ApprovalDecision::Denied { note: params.note });
            self.record_audit(
                "request_computer_use",
                format!("Operator denied request: {}", req.reason),
                AuditOutcome::Denied,
            )
            .await;
            return self.publish_snapshot().await;
        }

        let dur = params.duration_secs.or(req.duration_secs);
        let caps = params.capabilities.unwrap_or(req.capabilities);
        let chosen_target = if self.target == SessionTargetMode::Nested {
            SessionTargetMode::Nested
        } else {
            params.target.unwrap_or(req.preferred_target)
        };

        if chosen_target == SessionTargetMode::Nested && self.target == SessionTargetMode::Host {
            // The launch takes some seconds. The controls already show no request,
            // so a second click cannot start a second workspace.
            let _ = self.publish_snapshot().await;

            let renewed = match &req.renew_session {
                Some(id) => self
                    .nested
                    .renew_workspace(id, dur, caps.clone(), Some(req.reason.clone()))
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };
            let is_new = renewed.is_none();
            let workspace = match renewed {
                Some(info) => Ok(info),
                None => {
                    self.nested
                        .start_workspace(
                            dur,
                            caps.clone(),
                            Some(req.reason.clone()),
                            req.nested_spec,
                        )
                        .await
                }
            };
            match workspace {
                Ok(ws_info) => {
                    let session_id = ws_info.session_id.clone();
                    let delivered = claimed.respond(ApprovalDecision::Approved {
                        target: SessionTargetMode::Nested,
                        duration_secs: dur,
                        capabilities: caps,
                        nested_workspace: Some(Box::new(ws_info)),
                    });
                    if delivered {
                        self.record_audit(
                            "request_computer_use",
                            format!(
                                "Approved in nested workspace `{session_id}`{}: {}",
                                if is_new { "" } else { " (lease renewed)" },
                                req.reason
                            ),
                            AuditOutcome::Allowed,
                        )
                        .await;
                    } else {
                        // Nobody received the workspace, so nobody would use or close it.
                        if is_new {
                            self.nested.stop_workspace(&session_id).await;
                        }
                        self.record_audit(
                            "request_computer_use",
                            format!("Requester left before `{session_id}` was ready"),
                            AuditOutcome::Error,
                        )
                        .await;
                    }
                }
                Err(err) => {
                    let err_text = format!("failed to launch nested niri workspace: {err:#}");
                    claimed.respond(ApprovalDecision::Denied {
                        note: Some(err_text.clone()),
                    });
                    self.record_audit("request_computer_use", err_text, AuditOutcome::Error)
                        .await;
                }
            }
            return self.publish_snapshot().await;
        }

        let delivered = claimed.respond(ApprovalDecision::Approved {
            target: self.target,
            duration_secs: dur,
            capabilities: caps.clone(),
            nested_workspace: None,
        });
        if delivered {
            return self.start_session(dur, caps, Some(req.reason)).await;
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
                    target: snap.target,
                    workspace_id: snap.workspace_id,
                    lease: snap.lease,
                    remaining_seconds: snap.remaining_seconds,
                    pending_approvals: snap.pending_approvals,
                    virtual_camera: snap.virtual_camera,
                    outputs: snap.outputs,
                    focused_output: snap.focused_output,
                    nested_workspaces: snap.nested_workspaces,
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
            IpcRequest::Listen(listen_req) => {
                // Taken before the check: a stop after the check cancels this turn.
                let ticket = self.voice.listen_ticket();
                let check = {
                    let g = self.current_state().await;
                    g.lease.state().check_microphone(now_ms()).cloned()
                };
                if let Err(perm) = check {
                    self.record_audit("listen", &perm.message, Self::outcome_for_perm(&perm))
                        .await;
                    return IpcResponse::err_perm(perm);
                }
                match self.voice.listen(&listen_req, ticket).await {
                    Ok(resp) => {
                        let summary = if resp.timed_out {
                            "Microphone listen timed out without speech".to_owned()
                        } else {
                            format!(
                                "Transcribed utterance ({}ms via {})",
                                resp.audio_ms, resp.backend
                            )
                        };
                        self.record_audit("listen", summary, AuditOutcome::Allowed)
                            .await;
                        IpcResponse::ok(&resp)
                    }
                    Err(err) => {
                        self.record_audit("listen", format!("{err}"), AuditOutcome::Error)
                            .await;
                        IpcResponse::err_msg(format!("{err:#}"))
                    }
                }
            }
            IpcRequest::Converse(conv_req) => {
                let ticket = self.voice.listen_ticket();
                let check = {
                    let g = self.current_state().await;
                    g.lease.state().check_microphone(now_ms()).cloned()
                };
                if let Err(perm) = check {
                    self.record_audit("converse", &perm.message, Self::outcome_for_perm(&perm))
                        .await;
                    return IpcResponse::err_perm(perm);
                }
                match self.voice.converse(&conv_req, ticket).await {
                    Ok(resp) => {
                        let summary = if resp.timed_out {
                            "Converse turn timed out awaiting speech".to_owned()
                        } else {
                            format!("Converse turn ({}ms via {})", resp.audio_ms, resp.backend)
                        };
                        self.record_audit("converse", summary, AuditOutcome::Allowed)
                            .await;
                        IpcResponse::ok(&resp)
                    }
                    Err(err) => {
                        self.record_audit("converse", format!("{err}"), AuditOutcome::Error)
                            .await;
                        IpcResponse::err_msg(format!("{err:#}"))
                    }
                }
            }
            IpcRequest::CancelListen => IpcResponse::ok(&self.voice.cancel_listen().await),
            IpcRequest::VoiceStatus => IpcResponse::ok(&self.voice.status().await),
            IpcRequest::UpdateVoiceConfig { patch } => {
                IpcResponse::ok(&self.voice.update_config(patch).await)
            }
            IpcRequest::SetLiveMode { enabled } => {
                {
                    let mut g = self.state.lock().await;
                    g.lease.update_capabilities(&CapabilityPatch {
                        live_mode: Some(enabled),
                        ..Default::default()
                    });
                }
                let st = self.voice.set_live_mode(enabled).await;
                self.record_audit(
                    "live_mode",
                    format!("Harness Live Voice mode set to {enabled}"),
                    AuditOutcome::Allowed,
                )
                .await;
                IpcResponse::ok(&st)
            }
            IpcRequest::RequestComputerUse {
                reason,
                duration_secs,
                capabilities,
                preferred_target,
                nested_spec,
                renew_session,
            } => {
                let is_live_req = capabilities.live_mode;
                let rx = {
                    let mut g = self.state.lock().await;
                    let (_, rx) = g.approvals.enqueue(
                        now_ms(),
                        EnqueueApproval {
                            reason: reason.clone(),
                            duration_secs,
                            capabilities,
                            preferred_target,
                            nested_spec,
                            renew_session,
                        },
                        Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS),
                    );
                    g.audit.record(
                        "request_computer_use",
                        format!("Pending operator approval ({preferred_target:?}): {reason}"),
                        AuditOutcome::Allowed,
                    );
                    rx
                };
                let _ = self.publish_snapshot().await;
                if let Some(ref tx) = self.ui_tx {
                    let _ = tx.send(UiSignal::ApprovalArrived);
                }

                let voice_st = self.voice.status().await;
                if !is_live_req
                    && !voice_st.live_mode
                    && voice_st.config.announce_requests
                    && !voice_st.muted
                {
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
            IpcRequest::StartNestedWorkspace {
                duration_secs,
                capabilities,
                reason,
                spec,
            } => match self
                .nested
                .start_workspace(duration_secs, capabilities, reason, spec)
                .await
            {
                Ok(info) => {
                    self.record_audit(
                        "nested_workspace",
                        format!("Started nested workspace `{}`", info.session_id),
                        AuditOutcome::Allowed,
                    )
                    .await;
                    IpcResponse::ok(&info)
                }
                Err(err) => {
                    self.record_audit("nested_workspace", format!("{err}"), AuditOutcome::Error)
                        .await;
                    IpcResponse::err_msg(format!("{err:#}"))
                }
            },
            IpcRequest::ListNestedWorkspaces => IpcResponse::ok(&self.nested.list().await),
            IpcRequest::PauseNestedWorkspace { session_id } => {
                match self.nested.pause_workspace(&session_id).await {
                    Ok(()) => {
                        self.record_audit(
                            "nested_workspace",
                            format!("Paused `{session_id}`"),
                            AuditOutcome::Paused,
                        )
                        .await;
                        IpcResponse::ok(&self.publish_snapshot().await)
                    }
                    Err(err) => IpcResponse::err_msg(format!("{err:#}")),
                }
            }
            IpcRequest::ResumeNestedWorkspace { session_id } => {
                match self.nested.resume_workspace(&session_id).await {
                    Ok(()) => {
                        self.record_audit(
                            "nested_workspace",
                            format!("Resumed `{session_id}`"),
                            AuditOutcome::Allowed,
                        )
                        .await;
                        IpcResponse::ok(&self.publish_snapshot().await)
                    }
                    Err(err) => IpcResponse::err_msg(format!("{err:#}")),
                }
            }
            IpcRequest::StopNestedWorkspace { session_id } => {
                if self.nested.stop_workspace(&session_id).await {
                    self.record_audit(
                        "nested_workspace",
                        format!("Stopped `{session_id}`"),
                        AuditOutcome::Allowed,
                    )
                    .await;
                }
                IpcResponse::ok(&self.publish_snapshot().await)
            }
            IpcRequest::PauseSession => IpcResponse::ok(&self.pause_session().await),
            IpcRequest::ResumeSession => IpcResponse::ok(&self.resume_session().await),
            IpcRequest::StopSession => IpcResponse::ok(&self.stop_session().await),
            IpcRequest::UpdateCapabilities { patch } => {
                IpcResponse::ok(&self.update_capabilities(patch).await)
            }
            IpcRequest::CaptureScreen(cap_req) => {
                let check = {
                    let g = self.current_state().await;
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
                    let g = self.current_state().await;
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
                    let g = self.current_state().await;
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
                    let g = self.current_state().await;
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
                    let g = self.current_state().await;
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
                    let g = self.current_state().await;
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
                    let g = self.current_state().await;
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
                    let g = self.current_state().await;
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
                        allow_microphone: false,
                        live_mode: false,
                        pinned_window_id: None,
                    },
                    preferred_target: SessionTargetMode::Host,
                    nested_spec: NestedWorkspaceSpec::default(),
                    renew_session: None,
                })
                .await
                .map_err(|e| anyhow::anyhow!(e.message))
        });

        tokio::time::sleep(Duration::from_millis(60)).await;
        let _snap: DaemonSnapshot = client
            .call(&IpcRequest::ResolveApproval(ResolveApprovalParams {
                id: None,
                approved: true,
                target: Some(SessionTargetMode::Host),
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

    #[tokio::test]
    async fn an_approval_for_a_request_that_is_gone_approves_nothing() -> anyhow::Result<()> {
        let core = DaemonCore::new(None);
        core.voice.set_muted(true).await;

        let waiter = {
            let core = Arc::clone(&core);
            tokio::spawn(async move {
                core.handle_ipc(IpcRequest::RequestComputerUse {
                    reason: "other request".into(),
                    duration_secs: Some(300),
                    capabilities: SessionCapabilities::default(),
                    preferred_target: SessionTargetMode::Host,
                    nested_spec: NestedWorkspaceSpec::default(),
                    renew_session: None,
                })
                .await
            })
        };
        while core.state.lock().await.approvals.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // The operator approved a request that expired in the meantime.
        let snap = core
            .resolve_approval(ResolveApprovalParams {
                id: Some(uuid::Uuid::now_v7()),
                approved: true,
                target: Some(SessionTargetMode::Host),
                duration_secs: None,
                capabilities: None,
                note: None,
            })
            .await;
        assert_eq!(snap.pending_approvals.len(), 1);
        assert_eq!(snap.lease, LeaseState::Stopped);

        waiter.abort();
        core.shutdown().await;
        Ok(())
    }
}
