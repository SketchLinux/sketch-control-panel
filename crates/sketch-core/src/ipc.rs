//! Newline-delimited JSON IPC over `$XDG_RUNTIME_DIR/sketch-control-panel/daemon.sock`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::lease::{CapabilityPatch, PermissionError, SessionCapabilities, SessionTargetMode};
use crate::types::*;

/// Maximum IPC JSON frame size in bytes (32 MiB to carry base64 PNG screenshots).
pub const MAX_IPC_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// Request sent over the daemon Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    GetSnapshot,
    ComputerUseStatus,
    OpenDashboard,
    Speak {
        text: String,
        interrupt: bool,
    },
    StopSpeaking,
    Listen(ListenRequest),
    Converse(ConverseRequest),
    CancelListen,
    VoiceStatus,
    UpdateVoiceConfig {
        patch: VoiceConfigPatch,
    },
    SetLiveMode {
        enabled: bool,
    },
    RequestComputerUse {
        reason: String,
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        #[serde(default)]
        preferred_target: SessionTargetMode,
        #[serde(default)]
        nested_spec: NestedWorkspaceSpec,
        /// Nested workspace the requester already uses; see [`crate::ApprovalRequest::renew_session`].
        #[serde(default)]
        renew_session: Option<String>,
    },
    ResolveApproval(ResolveApprovalParams),
    StartSession {
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        reason: Option<String>,
    },
    StartNestedWorkspace {
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        reason: Option<String>,
        #[serde(default)]
        spec: NestedWorkspaceSpec,
    },
    ListNestedWorkspaces,
    PauseNestedWorkspace {
        session_id: String,
    },
    ResumeNestedWorkspace {
        session_id: String,
    },
    StopNestedWorkspace {
        session_id: String,
    },
    PauseSession,
    ResumeSession,
    StopSession,
    UpdateCapabilities {
        patch: CapabilityPatch,
    },
    CaptureScreen(CaptureRequest),
    NiriState,
    NiriAction {
        action: NiriActionSpec,
    },
    MouseAction(MouseActionRequest),
    KeyboardAction(KeyboardActionRequest),
    VirtualCamera(VirtualCameraRequest),
    AtspiTree(AtspiTreeRequest),
    AtspiAction(AtspiActionRequest),
}

/// Structured error returned by the daemon over IPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcErrorPayload {
    pub permission: Option<PermissionError>,
    pub message: String,
}

impl IpcErrorPayload {
    pub fn message(msg: impl Into<String>) -> Self {
        Self {
            permission: None,
            message: msg.into(),
        }
    }

    pub fn permission(err: PermissionError) -> Self {
        Self {
            message: err.message.clone(),
            permission: Some(err),
        }
    }
}

/// Response sent back over the daemon Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok { data: serde_json::Value },
    Err { error: IpcErrorPayload },
}

impl IpcResponse {
    pub fn ok<T: Serialize>(value: &T) -> Self {
        match serde_json::to_value(value) {
            Ok(data) => Self::Ok { data },
            Err(err) => Self::Err {
                error: IpcErrorPayload::message(format!("serialization failure: {err}")),
            },
        }
    }

    pub fn err_msg(msg: impl Into<String>) -> Self {
        Self::Err {
            error: IpcErrorPayload::message(msg),
        }
    }

    pub fn err_perm(err: PermissionError) -> Self {
        Self::Err {
            error: IpcErrorPayload::permission(err),
        }
    }
}

/// Client for communicating with the local `sketch-control-panel` daemon socket.
#[derive(Debug, Clone)]
pub struct IpcClient {
    socket_path: PathBuf,
}

impl IpcClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    pub fn from_env() -> Self {
        Self::new(crate::env::default_socket_path())
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn is_alive(&self) -> bool {
        matches!(
            tokio::time::timeout(Duration::from_millis(400), self.send(&IpcRequest::Ping)).await,
            Ok(Ok(IpcResponse::Ok { .. }))
        )
    }

    pub async fn send(&self, req: &IpcRequest) -> anyhow::Result<IpcResponse> {
        let stream = UnixStream::connect(&self.socket_path)
            .await
            .with_context(|| format!("cannot connect to {}", self.socket_path.display()))?;
        send_on_stream(stream, req).await
    }

    pub async fn call<T: serde::de::DeserializeOwned>(
        &self,
        req: &IpcRequest,
    ) -> Result<T, IpcErrorPayload> {
        let resp = self
            .send(req)
            .await
            .map_err(|err| IpcErrorPayload::message(format!("{err:#}")))?;
        match resp {
            IpcResponse::Ok { data } => serde_json::from_value(data)
                .map_err(|err| IpcErrorPayload::message(format!("invalid daemon response: {err}"))),
            IpcResponse::Err { error } => Err(error),
        }
    }
}

async fn send_on_stream(stream: UnixStream, req: &IpcRequest) -> anyhow::Result<IpcResponse> {
    let (read_half, mut write_half) = stream.into_split();
    let mut payload = serde_json::to_vec(req).context("cannot encode IPC request")?;
    payload.push(b'\n');
    write_half
        .write_all(&payload)
        .await
        .context("cannot write IPC request")?;
    write_half
        .flush()
        .await
        .context("cannot flush IPC request")?;

    let mut reader = BufReader::new(read_half);
    let mut line = Vec::new();
    let bytes = reader
        .read_until(b'\n', &mut line)
        .await
        .context("cannot read IPC response")?;
    if bytes == 0 {
        bail!("daemon closed the connection without replying");
    }
    if line.len() > MAX_IPC_FRAME_BYTES {
        bail!("IPC response exceeded {} bytes", MAX_IPC_FRAME_BYTES);
    }
    serde_json::from_slice(&line).context("cannot decode IPC response")
}

/// Reads one newline-delimited JSON [`IpcRequest`] from `reader`.
pub async fn read_request<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> anyhow::Result<Option<IpcRequest>> {
    let mut buf = Vec::new();
    let n = reader.read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_IPC_FRAME_BYTES {
        bail!("IPC request exceeded {} bytes", MAX_IPC_FRAME_BYTES);
    }
    let req = serde_json::from_slice(&buf).context("invalid IPC request JSON")?;
    Ok(Some(req))
}

/// Writes one newline-delimited JSON [`IpcResponse`] to `writer`.
pub async fn write_response<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    resp: &IpcResponse,
) -> anyhow::Result<()> {
    let mut encoded = serde_json::to_vec(resp)?;
    encoded.push(b'\n');
    writer.write_all(&encoded).await?;
    writer.flush().await?;
    Ok(())
}
