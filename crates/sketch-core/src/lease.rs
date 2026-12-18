//! Lease and granular capability state machine for gated computer use.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Error returned when a gated computer-use tool is rejected.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize, JsonSchema)]
#[error("{message}")]
pub struct PermissionError {
    pub code: PermissionErrorCode,
    pub message: String,
}

/// Machine-readable reason why a computer-use action was blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionErrorCode {
    SessionStopped,
    SessionPaused,
    CapabilityDisabled,
    ProtectedWindowGeometry,
    PinnedWindowViolation,
}

impl PermissionError {
    pub fn stopped() -> Self {
        Self {
            code: PermissionErrorCode::SessionStopped,
            message: "Computer use is stopped. Call `request_computer_use` and wait for operator approval.".into(),
        }
    }

    pub fn paused() -> Self {
        Self {
            code: PermissionErrorCode::SessionPaused,
            message: "Computer use is paused by the operator. Wait for the operator to resume the session.".into(),
        }
    }

    pub fn capability(name: &str) -> Self {
        Self {
            code: PermissionErrorCode::CapabilityDisabled,
            message: format!("Capability `{name}` is disabled for the active session."),
        }
    }

    pub fn geometry(detail: impl Into<String>) -> Self {
        Self {
            code: PermissionErrorCode::ProtectedWindowGeometry,
            message: detail.into(),
        }
    }

    pub fn pinned_window(detail: impl Into<String>) -> Self {
        Self {
            code: PermissionErrorCode::PinnedWindowViolation,
            message: detail.into(),
        }
    }
}

/// Execution environment for a computer-use session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionTargetMode {
    /// Controls the primary host `niri` desktop.
    #[default]
    Host,
    /// Controls a temporary nested `niri` workspace.
    Nested,
}

/// Granular per-session capability switches and optional window pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionCapabilities {
    /// Allows `capture_screen` and `niri_state`.
    pub allow_capture: bool,
    /// Allows `atspi_tree` and `atspi_action`.
    pub allow_atspi: bool,
    /// Allows `mouse_action`, `keyboard_action`, mutating `niri_action`, and `atspi_action`.
    pub allow_input: bool,
    /// Allows streaming the desktop to a `v4l2loopback` virtual camera.
    pub allow_virtual_camera: bool,
    /// Allows capturing operator speech from PipeWire via `listen` and `converse`.
    #[serde(default)]
    pub allow_microphone: bool,
    /// Marks that the calling harness already runs a native bidirectional Live Voice session
    /// (such as Antigravity Gemini Live), keeping spoken audio inside the harness.
    #[serde(default)]
    pub live_mode: bool,
    /// Optional `niri` window ID restricting input, AT-SPI, and window actions to one window.
    pub pinned_window_id: Option<u64>,
}

impl Default for SessionCapabilities {
    fn default() -> Self {
        Self {
            allow_capture: true,
            allow_atspi: true,
            allow_input: true,
            allow_virtual_camera: false,
            allow_microphone: false,
            live_mode: false,
            pinned_window_id: None,
        }
    }
}

/// Partial update to [`SessionCapabilities`] applied live from the UI or CLI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityPatch {
    pub allow_capture: Option<bool>,
    pub allow_atspi: Option<bool>,
    pub allow_input: Option<bool>,
    pub allow_virtual_camera: Option<bool>,
    pub allow_microphone: Option<bool>,
    pub live_mode: Option<bool>,
    #[serde(default)]
    pub update_pinned_window: bool,
    pub pinned_window_id: Option<u64>,
}

impl SessionCapabilities {
    pub fn apply(&mut self, patch: &CapabilityPatch) {
        if let Some(v) = patch.allow_capture {
            self.allow_capture = v;
        }
        if let Some(v) = patch.allow_atspi {
            self.allow_atspi = v;
        }
        if let Some(v) = patch.allow_input {
            self.allow_input = v;
        }
        if let Some(v) = patch.allow_virtual_camera {
            self.allow_virtual_camera = v;
        }
        if let Some(v) = patch.allow_microphone {
            self.allow_microphone = v;
        }
        if let Some(v) = patch.live_mode {
            self.live_mode = v;
        }
        if patch.update_pinned_window {
            self.pinned_window_id = patch.pinned_window_id;
        }
    }
}

/// Operator-controlled session lease state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeaseState {
    /// Default denied state.
    #[default]
    Stopped,
    /// Active session granted by the operator.
    Active {
        granted_at_ms: i64,
        expires_at_ms: Option<i64>,
        #[serde(flatten)]
        capabilities: SessionCapabilities,
        reason: Option<String>,
    },
    /// Temporarily frozen session. Capture, AT-SPI, and input are denied and the
    /// virtual camera displays the paused slate.
    Paused {
        paused_at_ms: i64,
        remaining_ms: Option<u64>,
        #[serde(flatten)]
        capabilities: SessionCapabilities,
        reason: Option<String>,
    },
}

impl LeaseState {
    pub fn status_name(&self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Active { .. } => "active",
            Self::Paused { .. } => "paused",
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn is_paused(&self) -> bool {
        matches!(self, Self::Paused { .. })
    }

    pub fn capabilities(&self) -> Option<&SessionCapabilities> {
        match self {
            Self::Stopped => None,
            Self::Active { capabilities, .. } | Self::Paused { capabilities, .. } => {
                Some(capabilities)
            }
        }
    }

    pub fn pinned_window_id(&self) -> Option<u64> {
        self.capabilities().and_then(|c| c.pinned_window_id)
    }

    pub fn virtual_cam_requested(&self) -> bool {
        self.capabilities().is_some_and(|c| c.allow_virtual_camera)
    }

    /// Remaining lease duration in whole seconds, or `None` when unlimited.
    pub fn remaining_seconds(&self, now_ms: i64) -> Option<u64> {
        match self {
            Self::Stopped => Some(0),
            Self::Active { expires_at_ms, .. } => {
                expires_at_ms.map(|exp| exp.saturating_sub(now_ms).cast_unsigned().div_ceil(1000))
            }
            Self::Paused { remaining_ms, .. } => remaining_ms.map(|ms| ms.div_ceil(1000)),
        }
    }

    /// Expires an `Active` lease when `now_ms >= expires_at_ms`. Returns `true` on transition.
    pub fn tick_expiration(&mut self, now_ms: i64) -> bool {
        if let Self::Active {
            expires_at_ms: Some(exp),
            ..
        } = self
            && now_ms >= *exp
        {
            *self = Self::Stopped;
            return true;
        }
        false
    }

    fn active_caps(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        match self {
            Self::Stopped => Err(PermissionError::stopped()),
            Self::Paused { .. } => Err(PermissionError::paused()),
            Self::Active {
                expires_at_ms,
                capabilities,
                ..
            } => {
                if expires_at_ms.is_some_and(|exp| now_ms >= exp) {
                    return Err(PermissionError::stopped());
                }
                Ok(capabilities)
            }
        }
    }

    pub fn check_capture(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        let caps = self.active_caps(now_ms)?;
        if !caps.allow_capture {
            return Err(PermissionError::capability("screen_capture"));
        }
        Ok(caps)
    }

    pub fn check_niri_read(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        let caps = self.active_caps(now_ms)?;
        if !caps.allow_capture && !caps.allow_atspi && !caps.allow_input {
            return Err(PermissionError::capability("niri_state"));
        }
        Ok(caps)
    }

    pub fn check_atspi_read(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        let caps = self.active_caps(now_ms)?;
        if !caps.allow_atspi {
            return Err(PermissionError::capability("atspi_accessibility"));
        }
        Ok(caps)
    }

    pub fn check_atspi_action(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        let caps = self.active_caps(now_ms)?;
        if !caps.allow_atspi {
            return Err(PermissionError::capability("atspi_accessibility"));
        }
        if !caps.allow_input {
            return Err(PermissionError::capability("input_synthesis"));
        }
        Ok(caps)
    }

    pub fn check_input(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        let caps = self.active_caps(now_ms)?;
        if !caps.allow_input {
            return Err(PermissionError::capability("input_synthesis"));
        }
        Ok(caps)
    }

    pub fn check_virtual_cam(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        let caps = self.active_caps(now_ms)?;
        if !caps.allow_virtual_camera {
            return Err(PermissionError::capability("virtual_camera"));
        }
        Ok(caps)
    }

    pub fn check_microphone(&self, now_ms: i64) -> Result<&SessionCapabilities, PermissionError> {
        let caps = self.active_caps(now_ms)?;
        if !caps.allow_microphone {
            return Err(PermissionError::capability("microphone"));
        }
        Ok(caps)
    }
}

/// Mutable controller around [`LeaseState`].
#[derive(Debug, Clone, Default)]
pub struct LeaseController {
    state: LeaseState,
}

impl LeaseController {
    pub fn new() -> Self {
        Self {
            state: LeaseState::Stopped,
        }
    }

    pub fn state(&self) -> &LeaseState {
        &self.state
    }

    pub fn tick(&mut self, now_ms: i64) -> bool {
        self.state.tick_expiration(now_ms)
    }

    pub fn start(
        &mut self,
        now_ms: i64,
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        reason: Option<String>,
    ) -> &LeaseState {
        let expires_at_ms = duration_secs
            .filter(|&secs| secs > 0)
            .map(|secs| now_ms.saturating_add((secs as i64).saturating_mul(1000)));
        self.state = LeaseState::Active {
            granted_at_ms: now_ms,
            expires_at_ms,
            capabilities,
            reason,
        };
        &self.state
    }

    pub fn pause(&mut self, now_ms: i64) -> bool {
        self.state.tick_expiration(now_ms);
        if let LeaseState::Active {
            expires_at_ms,
            capabilities,
            reason,
            ..
        } = &self.state
        {
            let remaining_ms = expires_at_ms.map(|exp| exp.saturating_sub(now_ms).cast_unsigned());
            self.state = LeaseState::Paused {
                paused_at_ms: now_ms,
                remaining_ms,
                capabilities: capabilities.clone(),
                reason: reason.clone(),
            };
            return true;
        }
        false
    }

    pub fn resume(&mut self, now_ms: i64) -> bool {
        if let LeaseState::Paused {
            remaining_ms,
            capabilities,
            reason,
            ..
        } = &self.state
        {
            let expires_at_ms =
                remaining_ms.map(|rem| now_ms.saturating_add(rem.min(i64::MAX as u64) as i64));
            self.state = LeaseState::Active {
                granted_at_ms: now_ms,
                expires_at_ms,
                capabilities: capabilities.clone(),
                reason: reason.clone(),
            };
            return true;
        }
        false
    }

    pub fn stop(&mut self) -> bool {
        let was_running = !matches!(self.state, LeaseState::Stopped);
        self.state = LeaseState::Stopped;
        was_running
    }

    pub fn update_capabilities(&mut self, patch: &CapabilityPatch) {
        match &mut self.state {
            LeaseState::Stopped => {}
            LeaseState::Active { capabilities, .. } | LeaseState::Paused { capabilities, .. } => {
                capabilities.apply(patch);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_lease_denies_all_gated_operations() {
        let ctrl = LeaseController::new();
        assert_eq!(ctrl.state(), &LeaseState::Stopped);
        assert!(ctrl.state().check_capture(1_000).is_err());
        assert!(ctrl.state().check_atspi_read(1_000).is_err());
        assert!(ctrl.state().check_input(1_000).is_err());
        assert!(ctrl.state().check_virtual_cam(1_000).is_err());
        assert!(ctrl.state().check_microphone(1_000).is_err());
    }

    #[test]
    fn granular_toggles_and_pause_resume_expire() {
        let mut ctrl = LeaseController::new();
        ctrl.start(
            10_000,
            Some(60),
            SessionCapabilities {
                allow_capture: true,
                allow_atspi: true,
                allow_input: false,
                allow_virtual_camera: false,
                allow_microphone: false,
                live_mode: false,
                pinned_window_id: Some(42),
            },
            Some("inspect UI".into()),
        );
        assert!(ctrl.state().check_capture(20_000).is_ok());
        assert!(ctrl.state().check_atspi_read(20_000).is_ok());
        assert_eq!(
            ctrl.state().check_atspi_action(20_000).map(|_| ()),
            Err(PermissionError::capability("input_synthesis"))
        );
        assert_eq!(ctrl.state().pinned_window_id(), Some(42));

        ctrl.update_capabilities(&CapabilityPatch {
            allow_input: Some(true),
            update_pinned_window: true,
            pinned_window_id: None,
            ..Default::default()
        });
        assert!(ctrl.state().check_atspi_action(20_000).is_ok());
        assert_eq!(ctrl.state().pinned_window_id(), None);

        assert!(ctrl.pause(25_000));
        assert_eq!(
            ctrl.state().check_capture(26_000).map(|_| ()),
            Err(PermissionError::paused())
        );
        assert_eq!(ctrl.state().remaining_seconds(99_000), Some(45));

        assert!(ctrl.resume(100_000));
        assert!(ctrl.state().check_capture(144_999).is_ok());
        assert!(ctrl.tick(145_000));
        assert_eq!(ctrl.state(), &LeaseState::Stopped);
    }
}
