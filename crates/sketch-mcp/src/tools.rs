//! MCP tool names, parameter schemas, and portable JSON Schema definitions.

use std::sync::Arc;

use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sketch_core::{
    AtspiActionRequest, AtspiTreeRequest, CaptureRequest, KeyboardActionRequest,
    MouseActionRequest, NiriActionSpec, VirtualCameraRequest,
};

pub const SPEAK: &str = "speak";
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
pub struct EmptyParams {}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpeakParams {
    /// Text spoken through the tuned neural voice pipeline (`en-US-AriaNeural`, `-5%`, `-13 LUFS`).
    pub text: String,
    /// Interrupt current speech and clear queued utterances before speaking.
    #[serde(default)]
    pub interrupt: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestComputerUseParams {
    /// Clear explanation shown to the human operator in the approval prompt.
    pub reason: String,
    /// Requested lease duration in minutes (default 15; 0 requests an unlimited session).
    pub duration_minutes: Option<u32>,
    /// Request screen capture permission (`capture_screen`). Defaults to true.
    pub allow_capture: Option<bool>,
    /// Request AT-SPI accessibility permission (`atspi_tree`, `atspi_action`). Defaults to true.
    pub allow_atspi: Option<bool>,
    /// Request pointer, keyboard, and window input synthesis. Defaults to true.
    pub allow_input: Option<bool>,
    /// Request streaming the screen to the `v4l2loopback` virtual camera. Defaults to false.
    #[serde(default)]
    pub enable_virtual_camera: bool,
    /// Optional `niri` window ID pinning input and AT-SPI actions to one window.
    pub pinned_window_id: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NiriActionParams {
    pub action: NiriActionSpec,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct MouseActionParams {
    #[serde(flatten)]
    pub action: MouseActionRequest,
    /// Screenshot to return after the action. Pass `{}` to show the same output, area,
    /// and width as the last screenshot. The screenshot waits until the screen is
    /// stable (`settle_ms`, default 1500) and shows a ring at the pointer position.
    pub capture: Option<CaptureRequest>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct KeyboardActionParams {
    #[serde(flatten)]
    pub action: KeyboardActionRequest,
    /// Screenshot to return after the action. Pass `{}` to show the same output, area,
    /// and width as the last screenshot. The screenshot waits until the screen is
    /// stable (`settle_ms`, default 1500).
    pub capture: Option<CaptureRequest>,
}

/// Returns all MCP tool definitions in deterministic order.
pub fn definitions() -> Vec<Tool> {
    let ro = || ToolAnnotations::new().read_only(true).open_world(false);
    let rw = || {
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .open_world(false)
    };

    vec![
        Tool::new(
            SPEAK,
            "Speak text aloud via the tuned neural TTS pipeline (en-US-AriaNeural, -5% rate, \
             EBU R128 -13 LUFS / -0.5 dBTP) over PipeWire unless muted by the operator.",
            portable(schema_for_type::<SpeakParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            VOICE_STATUS,
            "Return mute state, active playback status, queue depth, and current voice tuning.",
            portable(schema_for_type::<EmptyParams>()),
        )
        .with_annotations(ro()),
        Tool::new(
            COMPUTER_USE_STATUS,
            "Return current permission lease state (stopped, active, or paused), granular \
             capability switches, optional pinned window ID, remaining seconds, virtual camera \
             state, and Wayland outputs.",
            portable(schema_for_type::<EmptyParams>()),
        )
        .with_annotations(ro()),
        Tool::new(
            REQUEST_COMPUTER_USE,
            "Request operator permission in the control panel and its layer-shell pill \
             for screen capture, AT-SPI inspection, input synthesis, or virtual camera streaming. \
             Waits for the operator to click Allow or Deny.",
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
            portable(schema_for_type::<CaptureRequest>()),
        )
        .with_annotations(ro()),
        Tool::new(
            NIRI_STATE,
            "Query outputs, workspaces, open windows (with logical bounds), and focused window \
             from $NIRI_SOCKET. Requires an active, unpaused session.",
            portable(schema_for_type::<EmptyParams>()),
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
             states, and callable actions) using P2P peer sockets with broker fallback. Requires \
             an active session with atspi_accessibility enabled.",
            portable(schema_for_type::<AtspiTreeRequest>()),
        )
        .with_annotations(ro()),
        Tool::new(
            ATSPI_ACTION,
            "Invoke a semantic AT-SPI2 widget action (Press, Toggle, click, focus, or set_text) \
             by node_id from atspi_tree, trying ActionProxy first. Requires an active session \
             with both atspi_accessibility and input_synthesis enabled.",
            portable(schema_for_type::<AtspiActionRequest>()),
        )
        .with_annotations(rw()),
        Tool::new(
            MOUSE_ACTION,
            "Synthesize Wayland pointer motion, click, double_click, down, up, drag, or scroll \
             via zwlr_virtual_pointer_manager_v1. The pointer glides to the target. Rejects \
             coordinates inside sketch-control-panel windows (+12px margin) or outside a pinned \
             window. Set `capture` to get a screenshot of the result in the same call.",
            portable(schema_for_type::<MouseActionParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            KEYBOARD_ACTION,
            "Type UTF-8 text or send key combinations (e.g. Ctrl+L, Alt+Tab, Return, Escape) via \
             zwp_virtual_keyboard_manager_v1. Requires an active session with input_synthesis \
             enabled. Set `capture` to get a screenshot of the result in the same call.",
            portable(schema_for_type::<KeyboardActionParams>()),
        )
        .with_annotations(rw()),
        Tool::new(
            VIRTUAL_CAMERA,
            "Inspect, list_devices, start, or stop feeding captured Wayland frames into a \
             v4l2loopback virtual camera (/dev/video*). Automatically switches to a Material 3 \
             paused slate while the session is paused.",
            portable(schema_for_type::<VirtualCameraRequest>()),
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
