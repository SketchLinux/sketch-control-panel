//! `rmcp` server handler bridging stdio MCP clients to the host supervisor daemon
//! and any per-workspace nested `niri` daemons.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sketch_core::{
    ApprovalDecision, AtspiActionResponse, AtspiTreeResponse, BrowserProfileMode, CaptureRequest,
    CaptureResponse, ClientHarness, ComputerUseStatus, IpcClient, IpcRequest, ListenResponse,
    NestedWorkspaceInfo, NestedWorkspaceSpec, SERVER_NAME, SessionCapabilities, SessionTargetMode,
    VirtualCameraAction, VirtualCameraStatus, VoiceStatus,
};
use tokio::process::Command;
use tokio::sync::Mutex;
use tracing::Instrument;

use crate::tools::{self, *};

/// Default `settle_ms` of the screenshot that follows an input action.
const FOLLOW_UP_SETTLE_MS: u32 = 1500;
const HOST_SESSION_KEY: &str = "host";

#[derive(Debug, Clone)]
struct SessionRoute {
    client: IpcClient,
    last_view: Option<CaptureRequest>,
}

/// MCP server forwarding tool invocations to the host `sketch-control-panel` daemon
/// and any approved nested `niri` workspace daemons.
pub struct NcuMcp {
    harness: ClientHarness,
    host_client: IpcClient,
    tools: Vec<Tool>,
    sessions: Mutex<BTreeMap<String, SessionRoute>>,
    active_session: Mutex<Option<String>>,
}

impl NcuMcp {
    pub fn new(host_client: IpcClient) -> Self {
        Self::with_harness(host_client, ClientHarness::Generic)
    }

    pub fn with_harness(host_client: IpcClient, harness: ClientHarness) -> Self {
        let mut initial = BTreeMap::new();
        initial.insert(
            HOST_SESSION_KEY.to_owned(),
            SessionRoute {
                client: host_client.clone(),
                last_view: None,
            },
        );
        Self {
            harness,
            host_client,
            tools: tools::definitions_for(harness),
            sessions: Mutex::new(initial),
            active_session: Mutex::new(None),
        }
    }

    pub fn local(socket: Option<&Path>) -> Self {
        Self::local_for_harness(socket, ClientHarness::Generic)
    }

    pub fn local_for_harness(socket: Option<&Path>, harness: ClientHarness) -> Self {
        let client = match socket {
            Some(path) => IpcClient::new(path.to_owned()),
            None => IpcClient::from_env(),
        };
        Self::with_harness(client, harness)
    }

    async fn ensure_host_daemon(&self) -> Result<(), String> {
        if self.host_client.is_alive().await {
            return Ok(());
        }
        if let Some(gui_exe) = sketch_core::env::find_gui_binary() {
            let env = sketch_core::env::discover_desktop_env();
            let mut cmd = Command::new(gui_exe);
            cmd.arg("--minimized")
                .arg("--socket")
                .arg(self.host_client.socket_path())
                .env("XDG_RUNTIME_DIR", &env.runtime_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(wl) = env.wayland_display {
                cmd.env("WAYLAND_DISPLAY", wl);
            }
            if let Some(niri) = env.niri_socket {
                cmd.env("NIRI_SOCKET", niri);
            }
            let _ = cmd.spawn();

            for _ in 0..35 {
                tokio::time::sleep(Duration::from_millis(120)).await;
                if self.host_client.is_alive().await {
                    return Ok(());
                }
            }
        }
        Err(format!(
            "cannot reach `sketch-control-panel` daemon at {}; start `sketchctl gui --minimized` in your Wayland session",
            self.host_client.socket_path().display()
        ))
    }

    /// Resolves `(session_key, IpcClient)` for a tool call. The session is
    /// `requested_id`, or the session that `request_computer_use` gave to this
    /// client, or the host when there is neither. A session that is gone is an
    /// error: a call never moves to a different desktop by itself.
    async fn resolve_route(
        &self,
        requested_id: Option<&str>,
    ) -> Result<(String, IpcClient), String> {
        let explicit = requested_id.map(str::trim).filter(|s| !s.is_empty());
        let bound = self.active_session.lock().await.clone();
        let session = match (explicit, bound) {
            (Some(id), _) => id.to_owned(),
            (None, Some(id)) => id,
            (None, None) => HOST_SESSION_KEY.to_owned(),
        };

        if session == HOST_SESSION_KEY {
            self.ensure_host_daemon().await?;
            return Ok((session, self.host_client.clone()));
        }

        let known = self.sessions.lock().await.get(&session).cloned();
        if let Some(route) = known
            && route.client.is_alive().await
        {
            return Ok((session, route.client));
        }

        // A workspace that the operator started is known to the host daemon only.
        if explicit.is_some() {
            self.ensure_host_daemon().await?;
            let list: Vec<NestedWorkspaceInfo> = self
                .host_client
                .call(&IpcRequest::ListNestedWorkspaces)
                .await
                .map_err(|e| e.message)?;
            if let Some(ws) = list.into_iter().find(|w| w.session_id == session) {
                let client = IpcClient::new(PathBuf::from(&ws.daemon_socket));
                self.register_session(ws.session_id.clone(), client.clone(), false)
                    .await;
                return Ok((ws.session_id, client));
            }
        }
        Err(format!(
            "nested workspace `{session}` is not running. Call `request_computer_use` for a new session, \
             or pass `session_id` (`computer_use_status` with `session_id: \"host\"` lists the running workspaces)"
        ))
    }

    async fn register_session(&self, key: String, client: IpcClient, make_active: bool) {
        self.sessions.lock().await.insert(
            key.clone(),
            SessionRoute {
                client,
                last_view: None,
            },
        );
        if make_active {
            *self.active_session.lock().await = Some(key);
        }
    }

    async fn last_view_for(&self, key: &str) -> Option<CaptureRequest> {
        self.sessions
            .lock()
            .await
            .get(key)
            .and_then(|r| r.last_view.clone())
    }

    async fn set_last_view_for(&self, key: &str, view: CaptureRequest) {
        if let Some(route) = self.sessions.lock().await.get_mut(key) {
            route.last_view = Some(view);
        }
    }

    async fn try_call_session<T: DeserializeOwned>(
        &self,
        session_id: Option<&str>,
        req: &IpcRequest,
    ) -> Result<(String, T), String> {
        let (key, client) = self.resolve_route(session_id).await?;
        let val = client.call(req).await.map_err(|err| err.message)?;
        Ok((key, val))
    }

    async fn call_session<T: DeserializeOwned>(
        &self,
        session_id: Option<&str>,
        req: &IpcRequest,
    ) -> Result<(String, T), CallToolResult> {
        self.try_call_session(session_id, req)
            .await
            .map_err(tool_error)
    }

    /// Takes a screenshot on `session_id` and returns its image and geometry blocks.
    async fn capture(
        &self,
        session_id: Option<&str>,
        req: CaptureRequest,
    ) -> Result<Vec<ContentBlock>, String> {
        let (key, cap): (String, CaptureResponse) = self
            .try_call_session(session_id, &IpcRequest::CaptureScreen(req.clone()))
            .await?;
        self.set_last_view_for(
            &key,
            CaptureRequest {
                output: Some(cap.output.clone()),
                max_width: req.max_width,
                region: req.region,
                ..CaptureRequest::default()
            },
        )
        .await;

        let mut meta = serde_json::json!({
            "session_id": key,
            "output": cap.output,
            "image_width": cap.image_width,
            "image_height": cap.image_height,
            "region": cap.region,
            "logical_width": cap.logical_width,
            "logical_height": cap.logical_height,
            "scale": cap.scale,
        });
        if let Some(settled) = cap.settled {
            meta["settled"] = settled.into();
            meta["changed_fraction"] = serde_json::json!(cap.changed_fraction);
            meta["waited_ms"] = cap.waited_ms.into();
        }
        for mark in &cap.marks {
            meta["marks_logical"][mark.index.to_string()] = serde_json::json!(mark.logical);
        }
        if let Some(pointer) = cap.pointer {
            meta["pointer"] = serde_json::json!(pointer);
        }
        Ok(vec![
            ContentBlock::image(cap.png_base64, cap.mime_type),
            ContentBlock::text(meta.to_string()),
        ])
    }

    /// Builds the result of an input action, with the screenshot that the caller asked for.
    async fn action_result(
        &self,
        session_key: &str,
        summary: String,
        capture: Option<CaptureRequest>,
        action_output: Option<String>,
        show_pointer: bool,
    ) -> CallToolResult {
        let mut blocks = vec![ContentBlock::text(summary)];
        if let Some(mut req) = capture {
            let last = self.last_view_for(session_key).await;
            if req.output.is_none() {
                req.output = action_output.or_else(|| last.as_ref().and_then(|v| v.output.clone()));
            }
            if let Some(last) = last
                && last.output == req.output
                && req.max_width.is_none()
                && req.region.is_none()
            {
                req.max_width = last.max_width;
                req.region = last.region;
            }
            req.settle_ms.get_or_insert(FOLLOW_UP_SETTLE_MS);
            req.show_pointer |= show_pointer;
            match self.capture(Some(session_key), req).await {
                Ok(capture_blocks) => blocks.extend(capture_blocks),
                Err(err) => blocks.push(ContentBlock::text(format!(
                    "The action is complete, but the screenshot failed: {err}"
                ))),
            }
        }
        CallToolResult::success(blocks)
    }

    async fn dispatch(&self, request: CallToolRequestParams) -> CallToolResult {
        let args = serde_json::Value::Object(request.arguments.unwrap_or_default());
        let res: Result<CallToolResult, CallToolResult> = async {
            match request.name.as_ref() {
                SPEAK => {
                    let p: SpeakParams = parse_args(args)?;
                    let (_, status): (_, VoiceStatus) = self
                        .call_session(
                            p.session_id.as_deref(),
                            &IpcRequest::Speak {
                                text: p.text,
                                interrupt: p.interrupt,
                            },
                        )
                        .await?;
                    let msg = if status.live_mode {
                        "Session is in harness Live Voice mode; local TTS playback suppressed so audio stays in the harness.".into()
                    } else if status.muted {
                        "Voice is muted by the operator; utterance recorded without audio.".into()
                    } else {
                        format!(
                            "Queued speech (voice={}, rate={}, queue_depth={}).",
                            status.config.voice, status.config.rate, status.queue_depth
                        )
                    };
                    Ok(json_success(msg, &status))
                }
                LISTEN => {
                    let p: ListenParams = parse_args(args)?;
                    let (_, out): (_, ListenResponse) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::Listen(p.request))
                        .await?;
                    let msg = if out.timed_out {
                        "No speech detected before timeout.".into()
                    } else {
                        format!(
                            "Operator said ({}ms, {}): {}",
                            out.audio_ms, out.backend, out.transcript
                        )
                    };
                    Ok(json_success(msg, &out))
                }
                CONVERSE => {
                    let p: ConverseParams = parse_args(args)?;
                    let (_, out): (_, ListenResponse) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::Converse(p.request))
                        .await?;
                    let msg = if out.timed_out {
                        "Prompt finished; no spoken reply detected before timeout.".into()
                    } else {
                        format!(
                            "Operator replied ({}ms, {}): {}",
                            out.audio_ms, out.backend, out.transcript
                        )
                    };
                    Ok(json_success(msg, &out))
                }
                SET_LIVE_MODE => {
                    let p: SetLiveModeParams = parse_args(args)?;
                    let (_, status): (_, VoiceStatus) = self
                        .call_session(
                            p.session_id.as_deref(),
                            &IpcRequest::SetLiveMode { enabled: p.enabled },
                        )
                        .await?;
                    Ok(json_success(
                        format!("Harness Live Voice passthrough set to {}.", status.live_mode),
                        &status,
                    ))
                }
                VOICE_STATUS => {
                    let p: SessionScopedParams = parse_args(args)?;
                    let (_, status): (_, VoiceStatus) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::VoiceStatus)
                        .await?;
                    let msg = format!(
                        "Voice muted={}, speaking={}, listening={}, live_mode={}, queue_depth={}.",
                        status.muted,
                        status.speaking,
                        status.listening,
                        status.live_mode,
                        status.queue_depth
                    );
                    Ok(json_success(msg, &status))
                }
                COMPUTER_USE_STATUS => {
                    let p: SessionScopedParams = parse_args(args)?;
                    let (key, status): (String, ComputerUseStatus) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::ComputerUseStatus)
                        .await?;
                    let msg = format!(
                        "Session `{key}` ({:?}): `{}` (remaining_seconds={:?}, nested_workspaces={}, virtual_camera_running={}).",
                        status.target,
                        status.lease.status_name(),
                        status.remaining_seconds,
                        status.nested_workspaces.len(),
                        status.virtual_camera.running
                    );
                    Ok(json_success(msg, &status))
                }
                REQUEST_COMPUTER_USE => {
                    let p: RequestComputerUseParams = parse_args(args)?;
                    let duration_secs = match p.duration_minutes {
                        Some(0) => None,
                        Some(mins) => Some(u64::from(mins) * 60),
                        None => Some(15 * 60),
                    };
                    let capabilities = SessionCapabilities {
                        allow_capture: p.allow_capture.unwrap_or(true),
                        allow_atspi: p.allow_atspi.unwrap_or(true),
                        allow_input: p.allow_input.unwrap_or(true),
                        allow_virtual_camera: p.enable_virtual_camera,
                        allow_microphone: p.allow_microphone.unwrap_or(false),
                        live_mode: p.live_mode,
                        pinned_window_id: p.pinned_window_id,
                    };
                    let preferred_target = p.target.unwrap_or(SessionTargetMode::Host);
                    let browser_profile = match p.browser_profile {
                        Some(name) if !name.trim().is_empty() => BrowserProfileMode::Named {
                            name: name.trim().to_owned(),
                        },
                        _ => BrowserProfileMode::Ephemeral,
                    };
                    let nested_spec = NestedWorkspaceSpec {
                        label: p.label,
                        size: p.nested_size,
                        enable_audio: p.enable_audio,
                        browser_profile,
                    };

                    // A nested approval renews the lease of the workspace that this
                    // client already uses, which keeps the programs open in it.
                    let renew_session = self
                        .active_session
                        .lock()
                        .await
                        .clone()
                        .filter(|id| id != HOST_SESSION_KEY);

                    self.ensure_host_daemon().await.map_err(tool_error)?;
                    let decision: ApprovalDecision = self
                        .host_client
                        .call(&IpcRequest::RequestComputerUse {
                            reason: p.reason,
                            duration_secs,
                            capabilities,
                            preferred_target,
                            nested_spec,
                            renew_session,
                        })
                        .await
                        .map_err(|e| tool_error(e.message))?;

                    match &decision {
                        ApprovalDecision::Approved {
                            target,
                            duration_secs,
                            capabilities,
                            nested_workspace,
                        } => {
                            if *target == SessionTargetMode::Nested
                                && let Some(ws) = nested_workspace
                            {
                                let client = IpcClient::new(PathBuf::from(&ws.daemon_socket));
                                self.register_session(ws.session_id.clone(), client, true)
                                    .await;
                                Ok(json_success(
                                    format!(
                                        "Operator approved nested workspace `{}` (WAYLAND_DISPLAY={}, duration_secs={duration_secs:?}). \
                                         Launch GUI apps inside it via `niri_action` (`spawn`) or from a shell via `sketchctl nested exec --id {} -- <cmd>`.",
                                        ws.session_id, ws.wayland_display, ws.session_id
                                    ),
                                    &decision,
                                ))
                            } else {
                                self.register_session(
                                    HOST_SESSION_KEY.to_owned(),
                                    self.host_client.clone(),
                                    true,
                                )
                                .await;
                                Ok(json_success(
                                    format!(
                                        "Operator approved host desktop computer-use session (duration_secs={duration_secs:?}, pinned_window={:?}).",
                                        capabilities.pinned_window_id
                                    ),
                                    &decision,
                                ))
                            }
                        }
                        ApprovalDecision::Denied { note } => Err(tool_error(format!(
                            "Operator denied computer-use request{}",
                            note.as_deref()
                                .map(|n| format!(": {n}"))
                                .unwrap_or_default()
                        ))),
                        ApprovalDecision::TimedOut => Err(tool_error(
                            "Approval prompt timed out without an operator response.",
                        )),
                    }
                }
                CAPTURE_SCREEN => {
                    let p: CaptureScreenParams = parse_args(args)?;
                    let blocks = self
                        .capture(p.session_id.as_deref(), p.request)
                        .await
                        .map_err(tool_error)?;
                    Ok(CallToolResult::success(blocks))
                }
                NIRI_STATE => {
                    let p: SessionScopedParams = parse_args(args)?;
                    let (key, state): (_, sketch_core::NiriStateSnapshot) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::NiriState)
                        .await?;
                    let summary = format!(
                        "[{key}] niri {}: {} output(s), {} window(s), focused_output={:?}",
                        state.version,
                        state.outputs.len(),
                        state.windows.len(),
                        state.focused_output
                    );
                    Ok(json_success(summary, &state))
                }
                NIRI_ACTION => {
                    let p: NiriActionParams = parse_args(args)?;
                    let (key, ack): (_, serde_json::Value) = self
                        .call_session(
                            p.session_id.as_deref(),
                            &IpcRequest::NiriAction { action: p.action },
                        )
                        .await?;
                    Ok(json_success(
                        format!("Executed niri action on `{key}`."),
                        &ack,
                    ))
                }
                ATSPI_TREE => {
                    let p: AtspiTreeParams = parse_args(args)?;
                    let (key, tree): (_, AtspiTreeResponse) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::AtspiTree(p.request))
                        .await?;
                    let summary = format!(
                        "[{key}] AT-SPI scanned {} application(s), returned {} node(s) (truncated={}).",
                        tree.applications_scanned, tree.nodes_returned, tree.truncated
                    );
                    Ok(json_success(summary, &tree))
                }
                ATSPI_ACTION => {
                    let p: AtspiActionParams = parse_args(args)?;
                    let (key, out): (_, AtspiActionResponse) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::AtspiAction(p.request))
                        .await?;
                    let summary = format!(
                        "[{key}] AT-SPI action `{}` on `{}` succeeded={}.",
                        out.executed_action, out.node_id, out.succeeded
                    );
                    Ok(json_success(summary, &out))
                }
                MOUSE_ACTION => {
                    let p: MouseActionParams = parse_args(args)?;
                    let output = p.action.output.clone();
                    let (key, msg): (String, String) = self
                        .call_session(p.session_id.as_deref(), &IpcRequest::MouseAction(p.action))
                        .await?;
                    Ok(self
                        .action_result(&key, msg, p.capture, output, true)
                        .await)
                }
                KEYBOARD_ACTION => {
                    let p: KeyboardActionParams = parse_args(args)?;
                    let (key, msg): (String, String) = self
                        .call_session(
                            p.session_id.as_deref(),
                            &IpcRequest::KeyboardAction(p.action),
                        )
                        .await?;
                    Ok(self.action_result(&key, msg, p.capture, None, false).await)
                }
                VIRTUAL_CAMERA => {
                    let p: VirtualCameraParams = parse_args(args)?;
                    let action = p.request.action;
                    let (_, st): (_, VirtualCameraStatus) = self
                        .call_session(
                            p.session_id.as_deref(),
                            &IpcRequest::VirtualCamera(p.request),
                        )
                        .await?;
                    let summary = format!(
                        "Virtual camera ({action:?}): running={}, paused_slate={}, device={:?}.",
                        st.running, st.paused_slate, st.device
                    );
                    Ok(json_success(summary, &st))
                }
                other => Err(tool_error(format!("unknown tool `{other}`"))),
            }
        }
        .await;

        match res {
            Ok(ok) => ok,
            Err(err) => err,
        }
    }
}

pub fn instructions_for(harness: ClientHarness) -> String {
    let voice_guidance = if harness.supports_native_live_voice() {
        "Voice specialization (Antigravity): When the user is talking in Antigravity Voice Mode \
         (Gemini Live), pass `live_mode: true` on `request_computer_use` (or call `set_live_mode` \
         with `enabled: true`) and keep all spoken conversation inside Gemini Live — do NOT call \
         `speak`, `listen`, or `converse` while Gemini Live is active.\n"
    } else {
        "Voice conversation: Use `speak` for one-way TTS announcements, or request \
         `allow_microphone: true` in `request_computer_use` and use `converse` / `listen` for \
         two-way spoken microphone turns over PipeWire with local speech recognition.\n"
    };

    format!(
        "sketch-control-panel provides operator-gated Wayland desktop tools (`computer_use_status`, \
         `request_computer_use`, `capture_screen`, `niri_state`, `niri_action`, `atspi_tree`, \
         `atspi_action`, `mouse_action`, `keyboard_action`, `virtual_camera`) and neural voice / \
         microphone tools (`speak`, `converse`, `listen`, `set_live_mode`, `voice_status`).\n\
         All desktop and microphone tools default to Stopped (denied). Check `computer_use_status` \
         first; when stopped, call `request_computer_use` with a concise `reason`. Set \
         `target: \"nested\"` whenever a temporary `niri` workspace in its own window suffices \
         (multiple agents can run concurrent nested workspaces, each with its own virtual \
         keyboard/mouse, AT-SPI bus, audio passthrough, and browser profile; launch GUI apps inside \
         a nested workspace via `niri_action` `spawn` or `sketchctl nested exec --id <session_id> -- <cmd>`). \
         A nested workspace is a separate desktop session and not a sandbox: its programs have the \
         user's files, network and installed software. Tool calls go to the session that \
         `request_computer_use` returned; pass `session_id` to use a different one.\n\
         {voice_guidance}\
         Visual workflow: take one `capture_screen` (set `max_width` to limit image size), then \
         pass `capture: {{}}` on each `mouse_action` / `keyboard_action` to receive a settled \
         follow-up screenshot in the same call. Pass image pixel coordinates with \
         `coord_space: \"image\"`."
    )
}

pub fn instructions() -> String {
    instructions_for(ClientHarness::Generic)
}

impl ServerHandler for NcuMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions_for(self.harness))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.tools.clone()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.iter().find(|t| t.name == name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let span = tracing::info_span!("mcp_tool", name = %request.name);
        Ok(self.dispatch(request).instrument(span).await.into())
    }
}

fn parse_args<T: DeserializeOwned>(args: serde_json::Value) -> Result<T, CallToolResult> {
    serde_json::from_value(args).map_err(|err| tool_error(format!("invalid tool arguments: {err}")))
}

fn json_success<T: Serialize>(summary: String, data: &T) -> CallToolResult {
    let pretty = serde_json::to_string_pretty(data).unwrap_or_default();
    CallToolResult::success(vec![
        ContentBlock::text(summary),
        ContentBlock::text(pretty),
    ])
}

fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

#[allow(dead_code)]
const _: VirtualCameraAction = VirtualCameraAction::Status;

#[cfg(test)]
mod tests {
    use super::*;
    use sketch_core::ipc::read_request;
    use sketch_core::{IpcResponse, NiriStateSnapshot};
    use tokio::io::{AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    fn call_params(name: &'static str, args: serde_json::Value) -> CallToolRequestParams {
        let mut params = CallToolRequestParams::new(name);
        if let Some(obj) = args.as_object() {
            params = params.with_arguments(obj.clone());
        }
        params
    }

    async fn spawn_mock_daemon(
        sock_path: PathBuf,
        tag: &'static str,
        nested_sock: Option<PathBuf>,
    ) -> anyhow::Result<tokio::task::JoinHandle<()>> {
        let listener = UnixListener::bind(&sock_path)?;
        Ok(tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let nested_sock = nested_sock.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = stream.into_split();
                    let mut reader = BufReader::new(rd);
                    while let Ok(Some(req)) = read_request(&mut reader).await {
                        let resp = match req {
                            IpcRequest::Ping => IpcResponse::ok(&serde_json::json!({"pong": true})),
                            IpcRequest::RequestComputerUse {
                                duration_secs,
                                capabilities,
                                preferred_target,
                                ..
                            } => {
                                let nested_workspace = if preferred_target
                                    == SessionTargetMode::Nested
                                    && let Some(ns) = &nested_sock
                                {
                                    Some(Box::new(NestedWorkspaceInfo {
                                        session_id: "nested-1".into(),
                                        label: Some("agent-a".into()),
                                        compositor_pid: 4242,
                                        daemon_socket: ns.display().to_string(),
                                        xdg_runtime_dir: "/tmp/mock-nested-1".into(),
                                        wayland_display: "wayland-0".into(),
                                        niri_socket: "/tmp/mock-nested-1/niri.sock".into(),
                                        dbus_address: "unix:path=/tmp/mock-nested-1/bus".into(),
                                        x11_display: None,
                                        audio_enabled: true,
                                        browser_profile_dir: "/tmp/mock-nested-1/browser-profile"
                                            .into(),
                                        lease_status: "active".into(),
                                        remaining_seconds: duration_secs,
                                    }))
                                } else {
                                    None
                                };
                                IpcResponse::ok(&ApprovalDecision::Approved {
                                    target: preferred_target,
                                    duration_secs,
                                    capabilities,
                                    nested_workspace,
                                })
                            }
                            IpcRequest::NiriState => IpcResponse::ok(&NiriStateSnapshot {
                                version: format!("mock-{tag}"),
                                focused_output: Some(tag.into()),
                                outputs: Vec::new(),
                                workspaces: Vec::new(),
                                windows: Vec::new(),
                                focused_window: None,
                            }),
                            IpcRequest::Listen(_) | IpcRequest::Converse(_) => {
                                IpcResponse::ok(&ListenResponse {
                                    transcript: format!("hello from {tag}"),
                                    backend: "onnx-asr:nemo-parakeet-tdt-0.6b-v3".into(),
                                    audio_ms: 820,
                                    timed_out: false,
                                })
                            }
                            _ => IpcResponse::err_msg("unhandled in mock"),
                        };
                        if let Ok(mut raw) = serde_json::to_string(&resp) {
                            raw.push('\n');
                            let _ = wr.write_all(raw.as_bytes()).await;
                        }
                    }
                });
            }
        }))
    }

    #[test]
    fn specializes_instructions_and_tool_descriptions_per_harness() {
        let agy_instr = instructions_for(ClientHarness::Antigravity);
        assert!(agy_instr.contains("Gemini Live"));
        assert!(agy_instr.contains("live_mode: true"));

        let pi_instr = instructions_for(ClientHarness::Pi);
        assert!(pi_instr.contains("allow_microphone: true"));
        assert!(!pi_instr.contains("Antigravity Voice Mode"));

        let agy_tools = tools::definitions_for(ClientHarness::Antigravity);
        let pi_tools = tools::definitions_for(ClientHarness::Pi);
        assert_eq!(agy_tools.len(), pi_tools.len());
        assert!(agy_tools.iter().any(|t| t.name == LISTEN));
        assert!(agy_tools.iter().any(|t| t.name == CONVERSE));
        assert!(agy_tools.iter().any(|t| t.name == SET_LIVE_MODE));
    }

    #[tokio::test]
    async fn routes_approved_nested_workspace_and_explicit_session_ids() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let host_sock = dir.path().join("host.sock");
        let nested_sock = dir.path().join("nested-1.sock");

        let _host_task =
            spawn_mock_daemon(host_sock.clone(), "host", Some(nested_sock.clone())).await?;
        let _nested_task = spawn_mock_daemon(nested_sock.clone(), "nested-1", None).await?;

        let mcp = NcuMcp::local_for_harness(Some(&host_sock), ClientHarness::Pi);

        let res = mcp
            .dispatch(call_params(
                REQUEST_COMPUTER_USE,
                serde_json::json!({
                    "reason": "Run isolated browser workflow",
                    "target": "nested",
                    "allow_microphone": true,
                }),
            ))
            .await;
        assert_ne!(res.is_error, Some(true));

        // Default active session now points to `nested-1`.
        let niri_res = mcp
            .dispatch(call_params(NIRI_STATE, serde_json::Value::Null))
            .await;
        assert_ne!(niri_res.is_error, Some(true));
        let rendered = serde_json::to_string(&niri_res.content)?;
        assert!(rendered.contains("mock-nested-1"));

        // Explicit `session_id: "host"` still reaches the host daemon without overwriting active nested route.
        let host_res = mcp
            .dispatch(call_params(
                NIRI_STATE,
                serde_json::json!({ "session_id": "host" }),
            ))
            .await;
        assert_ne!(host_res.is_error, Some(true));
        let host_rendered = serde_json::to_string(&host_res.content)?;
        assert!(host_rendered.contains("mock-host"));

        // Listen tool routes to active `nested-1`.
        let listen_res = mcp
            .dispatch(call_params(LISTEN, serde_json::Value::Null))
            .await;
        assert_ne!(listen_res.is_error, Some(true));
        let listen_rendered = serde_json::to_string(&listen_res.content)?;
        assert!(listen_rendered.contains("hello from nested-1"));
        Ok(())
    }

    #[tokio::test]
    async fn a_closed_nested_workspace_is_an_error_and_not_the_host() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let host_sock = dir.path().join("host.sock");
        let nested_sock = dir.path().join("nested-1.sock");

        let _host_task =
            spawn_mock_daemon(host_sock.clone(), "host", Some(nested_sock.clone())).await?;
        let nested_task = spawn_mock_daemon(nested_sock.clone(), "nested-1", None).await?;

        let mcp = NcuMcp::local_for_harness(Some(&host_sock), ClientHarness::Pi);
        let res = mcp
            .dispatch(call_params(
                REQUEST_COMPUTER_USE,
                serde_json::json!({ "reason": "Run browser workflow", "target": "nested" }),
            ))
            .await;
        assert_ne!(res.is_error, Some(true));

        // The operator closes the workspace.
        nested_task.abort();
        let _ = nested_task.await;
        std::fs::remove_file(&nested_sock)?;

        // Two calls: the first one must not leave the server in a state that blocks the second.
        for _ in 0..2 {
            let res = tokio::time::timeout(
                Duration::from_secs(5),
                mcp.dispatch(call_params(NIRI_STATE, serde_json::Value::Null)),
            )
            .await?;
            assert_eq!(res.is_error, Some(true));
            let rendered = serde_json::to_string(&res.content)?;
            assert!(rendered.contains("nested-1"));
            assert!(!rendered.contains("mock-host"));
        }

        // The host stays reachable by name.
        let host_res = mcp
            .dispatch(call_params(
                NIRI_STATE,
                serde_json::json!({ "session_id": "host" }),
            ))
            .await;
        assert!(serde_json::to_string(&host_res.content)?.contains("mock-host"));
        Ok(())
    }
}
