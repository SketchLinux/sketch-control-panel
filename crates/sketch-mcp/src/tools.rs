//! MCP tool names, harness-specialized parameter schemas, and portable JSON Schema definitions.

use std::sync::Arc;

use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sketch_core::{
    AtspiActionRequest, AtspiTreeRequest, CaptureRequest, ClientHarness, ConverseRequest,
    KeyboardActionRequest, ListenRequest, MouseActionRequest, NiriActionSpec, SessionTargetMode,
    VirtualCameraRequest,
};

pub const SPEAK: &str = "speak";
pub const LISTEN: &str = "listen";
pub const CONVERSE: &str = "converse";
pub const SET_LIVE_MODE: &str = "set_live_mode";
pub const VOICE_STATUS: &str = "voice_status";
pub const COMPUTER_USE_STATUS: &str = "computer_use_status";
pub const REQUEST_COMPUTER_USE: &str = "request_computer_use";
pub const CAPTURE_SCREEN: &str = "capture_screen";
pub const NIRI_STATE: &str = "niri_state";
pub const NIRI_ACTION: &str = "niri_action";
pub const ATSPI_TREE: &str = "atspi_tree";
pub const ATSPI_ACTION: &str = "atspi_action";
pub const MOUSE_ACTION: &str = "mouse_action";
pub const KEYBOARD_ACTION: &str = "keyboard_action";
pub const VIRTUAL_CAMERA: &str = "virtual_camera";

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionScopedParams {
    /// Optional target session identifier (for example `"nested-1"` or `"host"`).
    /// Defaults to this MCP client's active session when omitted.
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpeakParams {
    /// Text spoken through the tuned neural voice pipeline (`en-US-AriaNeural`, `-5%`, `-13 LUFS`).
    pub text: String,
    /// Interrupt current speech and clear queued utterances before speaking.
    #[serde(default)]
    pub interrupt: bool,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct ListenParams {
    #[serde(flatten)]
    pub request: ListenRequest,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct ConverseParams {
    #[serde(flatten)]
    pub request: ConverseRequest,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetLiveModeParams {
    /// Set `true` when the harness's native bidirectional Live Voice mode (such as Antigravity
    /// Gemini Live) is active so local TTS playback yields to the harness voice stream.
    pub enabled: bool,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestComputerUseParams {
    /// Clear explanation shown to the human operator in the approval prompt.
    pub reason: String,
    /// Preferred target environment: `"nested"` starts a temporary `niri` workspace in its own
    /// window (with its own control pill, AT-SPI bus, audio passthrough, and browser profile;
    /// multiple agents can run concurrent nested workspaces); `"host"` requests the primary
    /// desktop. A nested workspace is a separate desktop session, not a sandbox: its programs
    /// have the user's files, network and installed software. The operator can choose either
    /// `NESTED` or `HOST` on the prompt.
    pub target: Option<SessionTargetMode>,
    /// Requested lease duration in minutes (default 15; 0 requests an unlimited session).
    pub duration_minutes: Option<u32>,
    /// Request screen capture permission (`capture_screen`). Defaults to true.
    pub allow_capture: Option<bool>,
    /// Request AT-SPI accessibility permission (`atspi_tree`, `atspi_action`). Defaults to true.
    pub allow_atspi: Option<bool>,
    /// Request pointer, keyboard, and window input synthesis. Defaults to true.
    pub allow_input: Option<bool>,
    /// Request PipeWire microphone capture permission (`listen`, `converse`). Defaults to false.
    pub allow_microphone: Option<bool>,
    /// Request streaming the screen to the `v4l2loopback` virtual camera. Defaults to false.
    #[serde(default)]
    pub enable_virtual_camera: bool,
    /// Set `true` when the user is conversing in the harness's native Live Voice mode (e.g.
    /// Antigravity Gemini Live) so spoken audio stays in the harness without duplicate TTS.
    #[serde(default)]
    pub live_mode: bool,
    /// Optional `niri` window ID pinning input and AT-SPI actions to one window.
    pub pinned_window_id: Option<u64>,
    /// Optional human-readable label when starting a nested workspace (e.g. `"ui-test"`).
    pub label: Option<String>,
    /// Optional initial `[width, height]` logical window size for a nested workspace (default `[1280, 800]`).
    pub nested_size: Option<[u32; 2]>,
    /// Optional named persistent browser profile for a nested workspace (defaults to a fresh ephemeral profile).
    pub browser_profile: Option<String>,
    /// Forward PipeWire/PulseAudio sockets into a nested workspace (defaults to `true`).
    pub enable_audio: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct CaptureScreenParams {
    #[serde(flatten)]
    pub request: CaptureRequest,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NiriActionParams {
    pub action: NiriActionSpec,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct AtspiTreeParams {
    #[serde(flatten)]
    pub request: AtspiTreeRequest,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct AtspiActionParams {
    #[serde(flatten)]
    pub request: AtspiActionRequest,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct MouseActionParams {
    #[serde(flatten)]
    pub action: MouseActionRequest,
    /// Screenshot to return after the action. Pass `{}` to show the same output, area,
    /// and width as the last screenshot. The screenshot waits until the screen is
    /// stable (`settle_ms`, default 1500) and shows a ring at the pointer position.
    pub capture: Option<CaptureRequest>,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct KeyboardActionParams {
    #[serde(flatten)]
    pub action: KeyboardActionRequest,
    /// Screenshot to return after the action. Pass `{}` to show the same output, area,
    /// and width as the last screenshot. The screenshot waits until the screen is
    /// stable (`settle_ms`, default 1500).
    pub capture: Option<CaptureRequest>,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct VirtualCameraParams {
    #[serde(flatten)]
    pub request: VirtualCameraRequest,
    /// Optional session identifier (`"nested-1"`, `"host"`, etc.).
    pub session_id: Option<String>,
}

/// Returns default generic MCP tool definitions.
pub fn definitions() -> Vec<Tool> {
    definitions_for(ClientHarness::Generic)
}

/// Returns MCP tool definitions specialized for `harness`.
pub fn definitions_for(harness: ClientHarness) -> Vec<Tool> {
    let ro = || ToolAnnotations::new().read_only(true).open_world(false);
    let rw = || {
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .open_world(false)
    };

    let speak_desc = if harness.supports_native_live_voice() {
        "Speak text aloud via the local neural TTS queue over PipeWire. Do NOT call `speak` \
         while Antigravity Voice Mode (Gemini Live) is active — pass `live_mode: true` instead \
         so spoken conversation stays cleanly inside Gemini Live."
    } else {
        "Speak text aloud via the tuned neural TTS pipeline (en-US-AriaNeural, -5% rate, \
         EBU R128 -13 LUFS / -0.5 dBTP) over PipeWire unless muted by the operator."
    };

    let converse_desc = if harness.supports_native_live_voice() {
        "Speak an optional prompt and capture a spoken reply from PipeWire with speech recognition. \
         Only for text-mode sessions without Gemini Live; when Antigravity Voice Mode is on, \
         pass `live_mode: true` and talk directly through Gemini Live instead."
    } else {
        "Hold a two-way spoken turn with the operator: optionally speaks `speak` aloud, waits \
         for playback to finish, captures the operator's microphone reply over PipeWire with \
         adaptive VAD, and transcribes it with the configured speech recognizer, which is local by default \
         (requires `allow_microphone` enabled on the active session)."
    };

    let listen_desc = if harness.supports_native_live_voice() {
        "Capture and transcribe one spoken microphone utterance via PipeWire and speech recognition \
         (for non-Live sessions only; requires `allow_microphone`)."
    } else {
        "Capture one spoken utterance from the operator's microphone over PipeWire using \
         adaptive energy VAD and transcribe it with the configured speech recognizer, which is \
         local by default (requires an active session with `allow_microphone` enabled)."
    };

    vec![
        Tool::new(SPEAK, speak_desc, portable(schema_for_type::<SpeakParams>()))
            .with_annotations(rw()),
        Tool::new(
            CONVERSE,
            converse_desc,
            portable(schema_for_type::<ConverseParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            LISTEN,
            listen_desc,
            portable(schema_for_type::<ListenParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            SET_LIVE_MODE,
            "Toggle harness native Live Voice passthrough (`enabled: true` suppresses local TTS \
             announcements and playback while a built-in Live Voice call such as Gemini Live is active).",
            portable(schema_for_type::<SetLiveModeParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            VOICE_STATUS,
            "Return mute state, active playback/listening status, `live_mode` flag, queue depth, \
             and current voice/STT tuning.",
            portable(schema_for_type::<SessionScopedParams>()),
        )
        .with_annotations(ro()),
        Tool::new(
            COMPUTER_USE_STATUS,
            "Return current permission lease state (stopped, active, or paused), target mode \
             (`host` or `nested`), granular capability switches, active nested workspaces, \
             remaining seconds, virtual camera state, and Wayland outputs.",
            portable(schema_for_type::<SessionScopedParams>()),
        )
        .with_annotations(ro()),
        Tool::new(
            REQUEST_COMPUTER_USE,
            "Request operator permission on the top-level control panel / pill for screen capture, \
             AT-SPI inspection, input synthesis, microphone conversation, or virtual camera streaming. \
             Set `target: 'nested'` when a temporary `niri` workspace in its own window suffices \
             (multiple nested workspaces can run concurrently across agents). When this client \
             already has a nested workspace, a nested approval renews its lease and keeps its \
             programs. Waits for the operator to choose NESTED, HOST, or DENY.",
            portable(schema_for_type::<RequestComputerUseParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            CAPTURE_SCREEN,
            "Capture a Wayland output via ext_image_copy_capture_manager_v1 (requires an active, \
             unpaused session with screen_capture enabled). Returns a PNG image and the \
             geometry that maps image pixels to the output. `region` captures a part of the \
             output at higher detail. `settle_ms` waits until the screen stops changing. `marks` \
             draws numbered rings at the given points, to check a target before a click. \
             Coordinates with coord_space='image' always refer to the last image of that output.",
            portable(schema_for_type::<CaptureScreenParams>()),
        )
        .with_annotations(ro()),
        Tool::new(
            NIRI_STATE,
            "Query outputs, workspaces, open windows (with logical bounds), and focused window \
             from $NIRI_SOCKET of the target session. Requires an active, unpaused session.",
            portable(schema_for_type::<SessionScopedParams>()),
        )
        .with_annotations(ro()),
        Tool::new(
            NIRI_ACTION,
            "Execute a niri compositor action (focus_window, focus_workspace, close_window, \
             fullscreen_window, maximize_column, move_window_to_workspace, spawn). Requires an \
             active session with input_synthesis enabled; protects sketch-control-panel windows and \
             enforces window pinning.",
            portable(schema_for_type::<NiriActionParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            ATSPI_TREE,
            "Inspect the semantic AT-SPI2 accessibility widget tree (roles, names, screen bounds, \
             states, and callable actions) using P2P peer sockets with broker fallback (isolated to \
             the nested D-Bus session when in nested mode). Requires atspi_accessibility enabled.",
            portable(schema_for_type::<AtspiTreeParams>()),
        )
        .with_annotations(ro()),
        Tool::new(
            ATSPI_ACTION,
            "Invoke a semantic AT-SPI2 widget action (Press, Toggle, click, focus, or set_text) \
             by node_id from atspi_tree, trying ActionProxy first. Requires an active session \
             with both atspi_accessibility and input_synthesis enabled.",
            portable(schema_for_type::<AtspiActionParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            MOUSE_ACTION,
            "Synthesize Wayland pointer motion, click, double_click, down, up, drag, or scroll \
             via zwlr_virtual_pointer_manager_v1 (strictly isolated to the nested seat in nested \
             workspaces). Rejects coordinates inside sketch-control-panel windows (+12px margin) or \
             outside a pinned window. Set `capture` to get a screenshot of the result in the same call.",
            portable(schema_for_type::<MouseActionParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            KEYBOARD_ACTION,
            "Type UTF-8 text or send key combinations (e.g. Ctrl+L, Alt+Tab, Return, Escape) via \
             zwp_virtual_keyboard_manager_v1 (isolated to the nested seat in nested workspaces). \
             Requires input_synthesis enabled. Set `capture` to get a screenshot in the same call.",
            portable(schema_for_type::<KeyboardActionParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            VIRTUAL_CAMERA,
            "Inspect, list_devices, start, or stop feeding captured Wayland frames into a \
             v4l2loopback virtual camera (/dev/video*). Automatically switches to a Material 3 \
             paused slate while the session is paused.",
            portable(schema_for_type::<VirtualCameraParams>()),
        )
        .with_annotations(rw()),
    ]
}

fn portable(schema: Arc<JsonObject>) -> Arc<JsonObject> {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(object) => {
                if object
                    .get("format")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|fmt| fmt.starts_with("uint") || fmt.starts_with("int"))
                {
                    object.remove("format");
                }
                object.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut object = (*schema).clone();
    for value in object.values_mut() {
        strip(value);
    }
    Arc::new(object)
}
