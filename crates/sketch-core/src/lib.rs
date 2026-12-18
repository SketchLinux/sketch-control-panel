//! Shared types, permission state machine, audit log, theme loader, and IPC
//! protocol for `sketch-control-panel`.

pub mod approval;
pub mod audit;
pub mod env;
pub mod ipc;
pub mod lease;
pub mod theme;
pub mod types;

pub use approval::{
    ApprovalDecision, ApprovalManager, ApprovalRequest, ClaimedApproval, EnqueueApproval,
};
pub use audit::{AuditEntry, AuditLog, AuditOutcome};
pub use ipc::{IpcClient, IpcRequest, IpcResponse};
pub use lease::{
    CapabilityPatch, LeaseController, LeaseState, PermissionError, PermissionErrorCode,
    SessionCapabilities, SessionTargetMode,
};
pub use theme::M3Theme;
pub use types::*;

/// Canonical MCP server registration name.
pub const SERVER_NAME: &str = "sketch-control-panel";

/// GTK and Wayland application identifier for the main Control Center window.
pub const APP_ID: &str = "sketch-control-panel";

/// Executable name of the control panel (which also hosts the daemon).
pub const GUI_BIN_NAME: &str = "sketch-control-panel";

/// Wayland `zwlr_layer_shell_v1` namespace of the floating control bar.
pub const OVERLAY_NAMESPACE: &str = "sketch-control-panel-overlay";

/// Legacy alias kept for window-title / app-id self-protection checks.
pub const OVERLAY_APP_ID: &str = OVERLAY_NAMESPACE;

/// Window title of the floating screen-share control bar.
pub const OVERLAY_WINDOW_TITLE: &str = "Sketch Control Panel Overlay";

/// Window title of the main Control Center window.
pub const MAIN_WINDOW_TITLE: &str = "Sketch Control Panel";

/// Logical width of the `zwlr_layer_shell_v1` top control pill.
pub const OVERLAY_PILL_WIDTH: f64 = 540.0;

/// Logical height of the `zwlr_layer_shell_v1` top control pill.
pub const OVERLAY_PILL_HEIGHT: f64 = 44.0;

/// Safety padding in logical pixels around `sketch-control-panel` surfaces for pointer exclusion.
pub const HIT_TEST_PADDING_PX: f64 = 12.0;

/// Current Unix epoch time in milliseconds.
pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Current ISO-8601 timestamp string.
pub fn now_iso() -> String {
    jiff::Timestamp::now().to_string()
}
