//! Domain data structures shared across voice, Wayland, MCP, and panel crates.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::approval::ApprovalRequest;
use crate::audit::AuditEntry;
use crate::lease::{LeaseState, SessionCapabilities, SessionTargetMode};
use crate::theme::M3Theme;

/// Axis-aligned rectangle in logical output coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
        }
    }

    pub fn expanded(self, padding: f64) -> Self {
        Self::new(
            self.x - padding,
            self.y - padding,
            self.width + padding * 2.0,
            self.height + padding * 2.0,
        )
    }

    pub fn contains(self, px: f64, py: f64) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }

    /// Returns `true` when the segment `(x0, y0) -> (x1, y1)` touches or crosses `self`.
    pub fn intersects_segment(self, x0: f64, y0: f64, x1: f64, y1: f64) -> bool {
        if self.contains(x0, y0) || self.contains(x1, y1) {
            return true;
        }
        let dx = x1 - x0;
        let dy = y1 - y0;
        let p = [-dx, dx, -dy, dy];
        let q = [
            x0 - self.x,
            (self.x + self.width) - x0,
            y0 - self.y,
            (self.y + self.height) - y0,
        ];
        let mut u1 = 0.0_f64;
        let mut u2 = 1.0_f64;
        for i in 0..4 {
            if p[i].abs() < f64::EPSILON {
                if q[i] < 0.0 {
                    return false;
                }
            } else {
                let t = q[i] / p[i];
                if p[i] < 0.0 {
                    u1 = u1.max(t);
                } else {
                    u2 = u2.min(t);
                }
                if u1 > u2 {
                    return false;
                }
            }
        }
        true
    }
}

fn default_true() -> bool {
    true
}

/// Coding-agent harness connected to `sketchctl mcp`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientHarness {
    #[default]
    Generic,
    Claude,
    Codex,
    Pi,
    Antigravity,
}

impl ClientHarness {
    /// Returns `true` when the harness natively supports a built-in bidirectional Live Voice mode.
    pub fn supports_native_live_voice(self) -> bool {
        matches!(self, Self::Antigravity)
    }
}

/// Speech-to-text engine selection for operator microphone conversation (`listen` / `converse`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SttBackendKind {
    /// Local recognizers only: `onnx-asr` (`nemo-parakeet-tdt-0.6b-v3`), then local
    /// Whisper (`whisper-cli` or `faster-whisper`). Audio does not leave the machine.
    #[default]
    Auto,
    /// Local ONNX recognizer via `onnx-asr` (defaults to NVIDIA `nemo-parakeet-tdt-0.6b-v3` int8).
    OnnxAsr,
    /// Local Whisper recognizer (`whisper-cli`, or `faster-whisper` with `large-v3-turbo`).
    WhisperLocal,
    /// Remote OpenAI-compatible `/v1/audio/transcriptions` server at `SKETCH_STT_URL`
    /// (key in `SKETCH_STT_API_KEY`). Audio is sent to that server.
    OpenAiCompat,
}

/// Neural TTS and SoTA STT configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VoiceConfig {
    pub voice: String,
    pub rate: String,
    pub pitch: String,
    pub target_lufs: f32,
    pub true_peak_db: f32,
    pub volume: f32,
    pub muted: bool,
    pub announce_requests: bool,
    #[serde(default)]
    pub stt_backend: SttBackendKind,
    /// Optional model for the selected STT backend. With `auto` it applies to
    /// `onnx-asr` only; the Whisper fallback keeps its default model.
    #[serde(default)]
    pub stt_model: Option<String>,
    /// Suppress local TTS playback when a harness native Live Voice session is active.
    #[serde(default = "default_true")]
    pub suppress_tts_in_live_mode: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            voice: "en-US-AriaNeural".into(),
            rate: "-5%".into(),
            pitch: "+0Hz".into(),
            target_lufs: -13.0,
            true_peak_db: -0.5,
            volume: 1.0,
            muted: false,
            announce_requests: true,
            stt_backend: SttBackendKind::Auto,
            stt_model: None,
            suppress_tts_in_live_mode: true,
        }
    }
}

/// Partial update to [`VoiceConfig`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VoiceConfigPatch {
    pub voice: Option<String>,
    pub rate: Option<String>,
    pub pitch: Option<String>,
    pub volume: Option<f32>,
    pub muted: Option<bool>,
    pub announce_requests: Option<bool>,
    pub stt_backend: Option<SttBackendKind>,
    pub stt_model: Option<String>,
    pub suppress_tts_in_live_mode: Option<bool>,
    pub live_mode: Option<bool>,
}

/// Spoken utterance record in the voice history ring buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpokenEntry {
    pub timestamp_iso: String,
    pub text: String,
    pub suppressed_by_mute: bool,
}

/// Current state of the neural voice and microphone pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VoiceStatus {
    pub muted: bool,
    pub speaking: bool,
    #[serde(default)]
    pub listening: bool,
    /// True when the session is operating inside a harness native Live Voice call
    /// (such as Antigravity Gemini Live), keeping voice I/O in the harness.
    #[serde(default)]
    pub live_mode: bool,
    pub queue_depth: usize,
    pub config: VoiceConfig,
    pub recent_utterances: Vec<SpokenEntry>,
}

/// Parameters for capturing and transcribing one spoken utterance from PipeWire.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListenRequest {
    /// Maximum seconds to wait for speech onset before returning `timed_out = true` (default 12, clamped 2..=60).
    pub timeout_secs: Option<u32>,
    /// Maximum total utterance length in seconds (default 45, clamped 5..=180).
    pub max_duration_secs: Option<u32>,
    /// Trailing silence duration in milliseconds that finishes recording (default 1000, clamped 300..=4000).
    pub silence_ms: Option<u32>,
    /// Optional ISO-639-1 / BCP-47 language code hint (such as `"en"`).
    pub language: Option<String>,
}

/// Parameters for speaking an optional prompt and then listening for the operator's spoken reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConverseRequest {
    /// Optional utterance spoken aloud via neural TTS before opening the microphone.
    pub speak: Option<String>,
    /// Interrupt queued TTS utterances before speaking `speak`.
    #[serde(default)]
    pub interrupt: bool,
    #[serde(flatten)]
    pub listen: ListenRequest,
}

/// Transcribed speech returned by `listen` and `converse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListenResponse {
    pub transcript: String,
    pub timed_out: bool,
    pub audio_ms: u32,
    pub backend: String,
}

/// Browser profile isolation strategy inside a nested `niri` workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserProfileMode {
    /// Fresh profile directory under `$XDG_CACHE_HOME/sketch-control-panel/nested/<id>`
    /// (deleted on stop).
    #[default]
    Ephemeral,
    /// Persistent profile stored under `$XDG_DATA_HOME/sketch-control-panel/profiles/<name>`.
    /// One running workspace can use a named profile at a time.
    Named { name: String },
}

/// Configuration for launching a nested `niri` workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NestedWorkspaceSpec {
    /// Optional human-readable label (for example `"ui-check"` or `"agent-2"`).
    pub label: Option<String>,
    /// Optional initial logical window size `[width, height]` (defaults to `[1280, 800]`).
    pub size: Option<[u32; 2]>,
    /// Forward host PipeWire / PulseAudio sockets into the nested runtime dir (defaults to `true`).
    pub enable_audio: Option<bool>,
    /// Browser profile isolation mode (defaults to `ephemeral`).
    #[serde(default)]
    pub browser_profile: BrowserProfileMode,
}

/// Connection metadata and live status of a nested `niri` workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NestedWorkspaceInfo {
    pub session_id: String,
    pub label: Option<String>,
    pub compositor_pid: u32,
    pub daemon_socket: String,
    pub xdg_runtime_dir: String,
    pub wayland_display: String,
    pub niri_socket: String,
    pub dbus_address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x11_display: Option<String>,
    pub audio_enabled: bool,
    pub browser_profile_dir: String,
    pub lease_status: String,
    pub remaining_seconds: Option<u64>,
}

/// Logical and physical geometry of a Wayland/`niri` output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OutputInfo {
    pub name: String,
    pub make: String,
    pub model: String,
    pub logical_x: i32,
    pub logical_y: i32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub physical_width: u32,
    pub physical_height: u32,
    pub scale: f64,
    pub transform: String,
    pub focused: bool,
}

/// Workspace summary reported by `niri`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceInfo {
    pub id: u64,
    pub idx: u8,
    pub name: Option<String>,
    pub output: Option<String>,
    pub is_active: bool,
    pub is_focused: bool,
    pub active_window_id: Option<u64>,
}

/// Window summary reported by `niri`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WindowInfo {
    pub id: u64,
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub pid: Option<i32>,
    pub workspace_id: Option<u64>,
    pub is_focused: bool,
    pub is_floating: bool,
    /// Logical `[x, y, width, height]` on its output when visible in the workspace view.
    pub output_rect: Option<Rect>,
    pub output: Option<String>,
    /// True when the window belongs to `sketch-control-panel` and is excluded from synthetic input.
    pub is_protected_window: bool,
}

/// Snapshot of `niri` compositor state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NiriStateSnapshot {
    pub version: String,
    pub focused_output: Option<String>,
    pub outputs: Vec<OutputInfo>,
    pub workspaces: Vec<WorkspaceInfo>,
    pub windows: Vec<WindowInfo>,
    pub focused_window: Option<WindowInfo>,
}

/// Mutating compositor action for `niri_action`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NiriActionSpec {
    FocusWindow {
        id: u64,
    },
    FocusWorkspace {
        index: u8,
    },
    FocusWorkspaceName {
        name: String,
    },
    FocusMonitor {
        output: String,
    },
    CloseWindow {
        id: Option<u64>,
    },
    FullscreenWindow {
        id: Option<u64>,
    },
    MaximizeColumn,
    FocusColumnLeft,
    FocusColumnRight,
    MoveWindowToWorkspace {
        window_id: Option<u64>,
        workspace_index: u8,
    },
    Spawn {
        command: Vec<String>,
    },
}

/// Screen capture request parameters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureRequest {
    /// Output name such as `DP-6` or `eDP-1`; defaults to the focused output.
    pub output: Option<String>,
    /// Optional maximum PNG width in pixels. Defaults to the logical width of the
    /// captured area so PNG pixel distances match `niri` logical distances 1:1.
    pub max_width: Option<u32>,
    /// Logical rectangle of the output to capture; defaults to the whole output.
    /// Capture a small rectangle to read fine detail.
    pub region: Option<Rect>,
    /// Milliseconds to wait before the capture (at most 10000).
    pub delay_ms: Option<u32>,
    /// Maximum milliseconds to wait for the screen to become stable before the
    /// capture (at most 10000). Use it after an action that starts an animation.
    /// A small background animation with a steady rate counts as stable.
    pub settle_ms: Option<u32>,
    /// Points `[x, y]` in `coord_space` to mark on the image with numbered rings.
    /// Use marks to check a target before a click.
    #[serde(default)]
    pub marks: Vec<[f64; 2]>,
    /// Coordinate space of `marks`. `image` is the pixel space of the capture
    /// before this one.
    #[serde(default)]
    pub coord_space: CoordSpace,
    /// Draw a ring at the last synthesized pointer position.
    #[serde(default)]
    pub show_pointer: bool,
}

/// Position of a mark drawn on a captured image.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureMark {
    /// Number drawn next to the ring.
    pub index: u32,
    /// Logical output coordinates, valid with `coord_space = "logical"`.
    pub logical: [f64; 2],
    /// Pixel coordinates in the returned image.
    pub image: [f64; 2],
}

/// Captured screen frame and coordinate metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureResponse {
    pub output: String,
    pub mime_type: String,
    pub png_base64: String,
    pub image_width: u32,
    pub image_height: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub physical_width: u32,
    pub physical_height: u32,
    pub scale: f64,
    /// Logical rectangle of the output that the image shows.
    #[serde(default)]
    pub region: Option<Rect>,
    /// Result of the `settle_ms` wait: `false` when the screen still changed at the limit.
    #[serde(default)]
    pub settled: Option<bool>,
    /// Fraction of the captured area that changed in the last interval of the
    /// `settle_ms` wait.
    #[serde(default)]
    pub changed_fraction: Option<f64>,
    /// Milliseconds spent on `delay_ms` and `settle_ms`.
    #[serde(default)]
    pub waited_ms: u32,
    #[serde(default)]
    pub marks: Vec<CaptureMark>,
    /// Logical position of the pointer ring drawn for `show_pointer`.
    #[serde(default)]
    pub pointer: Option<[f64; 2]>,
}

/// Coordinate space for `mouse_action`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoordSpace {
    /// Logical `niri` output pixels (`0..logical_width`, `0..logical_height`).
    #[default]
    Logical,
    /// Pixel space of the most recent `capture_screen` image for that output.
    Image,
    /// Physical output pixels (`0..physical_width`, `0..physical_height`).
    Physical,
    /// Normalized `[0.0, 1.0]` coordinates across the output.
    Normalized,
}

/// Pointer button identifier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseButtonSpec {
    #[default]
    Left,
    Right,
    Middle,
}

/// Synthetic pointer operation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseActionKind {
    Move,
    Click,
    DoubleClick,
    Down,
    Up,
    Drag,
    Scroll,
}

/// Synthetic pointer request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MouseActionRequest {
    pub action: MouseActionKind,
    pub x: Option<f64>,
    pub y: Option<f64>,
    /// Target coordinates for `drag`.
    pub to_x: Option<f64>,
    pub to_y: Option<f64>,
    pub output: Option<String>,
    #[serde(default)]
    pub button: MouseButtonSpec,
    #[serde(default)]
    pub coord_space: CoordSpace,
    /// Horizontal scroll delta for `scroll`.
    pub dx: Option<f64>,
    /// Vertical scroll delta for `scroll` (positive scrolls down).
    pub dy: Option<f64>,
}

/// Synthetic keyboard operation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardActionKind {
    TypeText,
    KeyCombo,
}

/// Synthetic keyboard request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeyboardActionRequest {
    pub action: KeyboardActionKind,
    /// Text to type when `action == "type_text"`.
    pub text: Option<String>,
    /// Key combo string such as `"Ctrl+L"`, `"Alt+Tab"`, `"Return"`, or `"Escape"`.
    pub keys: Option<String>,
}

/// Discovered `/dev/video*` device entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct V4l2DeviceInfo {
    pub path: String,
    pub name: String,
    pub is_loopback: bool,
}

/// Virtual camera runtime state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VirtualCameraStatus {
    pub running: bool,
    pub paused_slate: bool,
    pub device: Option<String>,
    pub output: Option<String>,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub available_devices: Vec<V4l2DeviceInfo>,
    pub last_error: Option<String>,
}

/// Virtual camera management command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VirtualCameraAction {
    Status,
    ListDevices,
    Start,
    Stop,
}

/// Virtual camera request parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VirtualCameraRequest {
    pub action: VirtualCameraAction,
    pub device: Option<String>,
    pub output: Option<String>,
    pub fps: Option<u32>,
}

/// Parameters for inspecting the AT-SPI accessibility widget tree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AtspiTreeRequest {
    /// Case-insensitive substring filter on application name or root window title.
    pub app_filter: Option<String>,
    /// Case-insensitive substring filter on accessible role name.
    pub role_filter: Option<String>,
    /// Maximum traversal depth (default 8, clamped to 1..=16).
    pub max_depth: Option<u32>,
    /// Maximum total nodes returned across applications (default 250, clamped to 1..=1000).
    pub max_nodes: Option<u32>,
    /// Include hidden/off-screen subtrees when true (defaults to false).
    #[serde(default)]
    pub include_hidden: bool,
}

/// Compact semantic node in the AT-SPI accessibility tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AtspiNode {
    /// Address `<bus_name>|<object_path>` accepted by `atspi_action`.
    pub node_id: String,
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Rect>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub states: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub actions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_preview: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub children: Vec<AtspiNode>,
}

/// Result of an AT-SPI accessibility tree query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AtspiTreeResponse {
    pub applications_scanned: usize,
    pub nodes_returned: usize,
    pub truncated: bool,
    pub trees: Vec<AtspiNode>,
}

/// Request to invoke an AT-SPI semantic action on a widget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AtspiActionRequest {
    /// Target `<bus_name>|<object_path>` from `atspi_tree`.
    pub node_id: String,
    /// Action name (such as `"Press"`, `"Toggle"`, `"click"`, `"focus"`, or `"set_text"`).
    /// Defaults to the widget's primary `ActionProxy` action (index 0) when omitted.
    pub action: Option<String>,
    /// Text content used when `action` is `"set_text"`.
    pub text: Option<String>,
}

/// Result of an AT-SPI semantic action call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AtspiActionResponse {
    pub node_id: String,
    pub executed_action: String,
    pub succeeded: bool,
}

/// Status response returned by `computer_use_status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ComputerUseStatus {
    #[serde(default)]
    pub target: SessionTargetMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub lease: LeaseState,
    pub remaining_seconds: Option<u64>,
    pub pending_approvals: Vec<ApprovalRequest>,
    pub virtual_camera: VirtualCameraStatus,
    pub outputs: Vec<OutputInfo>,
    pub focused_output: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested_workspaces: Vec<NestedWorkspaceInfo>,
}

/// Full daemon snapshot pushed to the control panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DaemonSnapshot {
    pub pid: u32,
    #[serde(default)]
    pub target: SessionTargetMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub lease: LeaseState,
    pub remaining_seconds: Option<u64>,
    pub pending_approvals: Vec<ApprovalRequest>,
    pub voice: VoiceStatus,
    pub virtual_camera: VirtualCameraStatus,
    pub outputs: Vec<OutputInfo>,
    pub windows: Vec<WindowInfo>,
    pub focused_output: Option<String>,
    pub audit_log: Vec<AuditEntry>,
    pub theme: M3Theme,
    pub niri_window_rule_kdl: String,
    #[serde(default)]
    pub nested_workspaces: Vec<NestedWorkspaceInfo>,
}

/// Operator resolution payload for a pending approval prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolveApprovalParams {
    #[schemars(with = "Option<String>")]
    pub id: Option<Uuid>,
    pub approved: bool,
    /// Target scope chosen by the operator (`Host` or `Nested`); defaults to the request's `preferred_target`.
    pub target: Option<SessionTargetMode>,
    pub duration_secs: Option<u64>,
    pub capabilities: Option<SessionCapabilities>,
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_padding_and_segment_hit_test() {
        let overlay = Rect::new(400.0, 12.0, 500.0, 52.0).expanded(12.0);
        assert!(overlay.contains(400.0, 12.0));
        assert!(overlay.contains(390.0, 30.0));
        assert!(!overlay.contains(380.0, 30.0));
        assert!(overlay.intersects_segment(200.0, 30.0, 1100.0, 30.0));
        assert!(!overlay.intersects_segment(200.0, 200.0, 1100.0, 200.0));
    }
}
