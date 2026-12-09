//! Async `tokio` `v4l2loopback` virtual camera controller feeding `zwlr_screencopy`
//! frames and swapping to the Material 3 "SESSION PAUSED" slate when paused.

use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, bail};
use sketch_core::{V4l2DeviceInfo, VirtualCameraAction, VirtualCameraRequest, VirtualCameraStatus};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{Mutex, Notify, mpsc, oneshot, watch};
use tokio::time::{MissedTickBehavior, timeout};

use crate::capture::{CapturedFrame, ScreencopySession};
use crate::slate::render_paused_slate;

const DEFAULT_FPS: u32 = 20;
const OUT_WIDTH: u32 = 1920;
const OUT_HEIGHT: u32 = 1080;

struct RunningStream {
    stop_flag: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    device: String,
    output: String,
    fps: u32,
}

struct SharedVcam {
    stream: Option<RunningStream>,
    paused_slate: Arc<AtomicBool>,
    last_error: Option<String>,
}

/// Manages feeding fullscreen Wayland frames or a paused slate into `/dev/video*`.
#[derive(Clone)]
pub struct VirtualCameraController {
    inner: Arc<Mutex<SharedVcam>>,
    status_tx: Arc<watch::Sender<VirtualCameraStatus>>,
    status_rx: watch::Receiver<VirtualCameraStatus>,
}

impl Default for VirtualCameraController {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualCameraController {
    pub fn new() -> Self {
        let initial = VirtualCameraStatus {
            running: false,
            paused_slate: false,
            device: None,
            output: None,
            fps: DEFAULT_FPS,
            width: OUT_WIDTH,
            height: OUT_HEIGHT,
            available_devices: discover_v4l2_devices(),
            last_error: None,
        };
        let (tx, rx) = watch::channel(initial);
        Self {
            inner: Arc::new(Mutex::new(SharedVcam {
                stream: None,
                paused_slate: Arc::new(AtomicBool::new(false)),
                last_error: None,
            })),
            status_tx: Arc::new(tx),
            status_rx: rx,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<VirtualCameraStatus> {
        self.status_rx.clone()
    }

    pub async fn status(&self) -> VirtualCameraStatus {
        let guard = self.inner.lock().await;
        Self::build_status(&guard)
    }

    /// Switches the running virtual camera between live screen frames and the paused slate.
    pub async fn set_paused_slate(&self, paused: bool) {
        let guard = self.inner.lock().await;
        guard.paused_slate.store(paused, Ordering::SeqCst);
        let snap = Self::build_status(&guard);
        drop(guard);
        let _ = self.status_tx.send(snap);
    }

    pub async fn stop(&self) -> VirtualCameraStatus {
        let mut guard = self.inner.lock().await;
        if let Some(running) = guard.stream.take() {
            running.stop_flag.store(true, Ordering::SeqCst);
            running.stop_notify.notify_waiters();
        }
        guard.paused_slate.store(false, Ordering::SeqCst);
        let snap = Self::build_status(&guard);
        drop(guard);
        let _ = self.status_tx.send(snap.clone());
        snap
    }

    pub async fn handle_request(
        &self,
        req: &VirtualCameraRequest,
        default_output: Option<String>,
        is_paused: bool,
    ) -> anyhow::Result<VirtualCameraStatus> {
        match req.action {
            VirtualCameraAction::Status | VirtualCameraAction::ListDevices => {
                let snap = self.status().await;
                let _ = self.status_tx.send(snap.clone());
                Ok(snap)
            }
            VirtualCameraAction::Stop => Ok(self.stop().await),
            VirtualCameraAction::Start => {
                self.start(
                    req.device.clone(),
                    req.output.clone().or(default_output),
                    req.fps.unwrap_or(DEFAULT_FPS),
                    is_paused,
                )
                .await
            }
        }
    }

    pub async fn start(
        &self,
        requested_device: Option<String>,
        output: Option<String>,
        fps: u32,
        is_paused: bool,
    ) -> anyhow::Result<VirtualCameraStatus> {
        let devices = tokio::task::spawn_blocking(discover_v4l2_devices)
            .await
            .unwrap_or_default();

        let target_dev = match requested_device {
            Some(explicit) => {
                let found = devices.iter().find(|d| d.path == explicit);
                if let Some(info) = found
                    && !info.is_loopback
                {
                    bail!(
                        "refusing to stream into hardware camera `{}` ({}); select a v4l2loopback device",
                        info.path,
                        info.name
                    );
                }
                if found.is_none() && !Path::new(&explicit).exists() {
                    bail!("V4L2 device `{explicit}` does not exist");
                }
                explicit
            }
            None => devices
                .iter()
                .find(|d| d.is_loopback)
                .map(|d| d.path.clone())
                .context(
                    "no v4l2loopback device found under /sys/devices/virtual/video4linux; enable `services.sketch-control-panel.virtualCamera.enable = true`",
                )?,
        };

        let fps = fps.clamp(5, 30);

        let mut guard = self.inner.lock().await;
        if let Some(old) = guard.stream.take() {
            old.stop_flag.store(true, Ordering::SeqCst);
            old.stop_notify.notify_waiters();
        }
        guard.paused_slate.store(is_paused, Ordering::SeqCst);
        guard.last_error = None;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_notify = Arc::new(Notify::new());
        let paused_flag = Arc::clone(&guard.paused_slate);
        let out_label = output.clone().unwrap_or_else(|| "focused".into());

        guard.stream = Some(RunningStream {
            stop_flag: Arc::clone(&stop_flag),
            stop_notify: Arc::clone(&stop_notify),
            device: target_dev.clone(),
            output: out_label,
            fps,
        });
        let snap = Self::build_status(&guard);
        drop(guard);
        let _ = self.status_tx.send(snap.clone());

        let inner_ref = Arc::clone(&self.inner);
        let tx_ref = Arc::clone(&self.status_tx);
        let flag_ref = Arc::clone(&stop_flag);
        tokio::spawn(async move {
            let err = run_vcam_async(
                target_dev,
                output,
                fps,
                Arc::clone(&stop_flag),
                stop_notify,
                paused_flag,
            )
            .await
            .err();

            let mut g = inner_ref.lock().await;
            if g.stream
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(&s.stop_flag, &flag_ref))
            {
                g.stream = None;
            }
            if let Some(e) = err {
                g.last_error = Some(format!("{e:#}"));
            }
            let _ = tx_ref.send(Self::build_status(&g));
        });

        Ok(snap)
    }

    fn build_status(guard: &SharedVcam) -> VirtualCameraStatus {
        VirtualCameraStatus {
            running: guard.stream.is_some(),
            paused_slate: guard.paused_slate.load(Ordering::SeqCst),
            device: guard.stream.as_ref().map(|s| s.device.clone()),
            output: guard.stream.as_ref().map(|s| s.output.clone()),
            fps: guard.stream.as_ref().map_or(DEFAULT_FPS, |s| s.fps),
            width: OUT_WIDTH,
            height: OUT_HEIGHT,
            available_devices: discover_v4l2_devices(),
            last_error: guard.last_error.clone(),
        }
    }
}

async fn run_vcam_async(
    device: String,
    output: Option<String>,
    fps: u32,
    stop_flag: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    paused_flag: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    // Isolate synchronous Wayland `ScreencopySession` dispatches inside `spawn_blocking`,
    // communicating with the async `tokio` FFmpeg writer over a bounded 1-frame channel.
    let (req_tx, mut req_rx) = mpsc::channel::<oneshot::Sender<anyhow::Result<CapturedFrame>>>(1);
    let out_for_cap = output.clone();
    tokio::task::spawn_blocking(move || {
        let mut session_opt: Option<ScreencopySession> = None;
        while let Some(reply_tx) = req_rx.blocking_recv() {
            let res = (|| -> anyhow::Result<CapturedFrame> {
                let s = match session_opt.as_mut() {
                    Some(existing) => existing,
                    None => session_opt.insert(ScreencopySession::connect()?),
                };
                s.capture_rgba(out_for_cap.as_deref(), true)
            })();
            if res.is_err() {
                session_opt = None;
            }
            let _ = reply_tx.send(res);
        }
    });

    let capture_next = || async {
        let (tx, rx) = oneshot::channel();
        req_tx
            .send(tx)
            .await
            .map_err(|_| anyhow::anyhow!("screencopy producer closed"))?;
        timeout(Duration::from_secs(3), rx)
            .await
            .context("screencopy frame timed out")?
            .context("screencopy producer dropped reply")?
    };

    let first = capture_next().await?;
    let in_w = first.width;
    let in_h = first.height;
    let paused_frame = tokio::task::spawn_blocking(move || render_paused_slate(in_w, in_h))
        .await
        .context("paused slate render join failed")?;

    let vf = format!(
        "scale={OUT_WIDTH}:{OUT_HEIGHT}:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad={OUT_WIDTH}:{OUT_HEIGHT}:(ow-iw)/2:(oh-ih)/2:color=#141218,format=yuyv422"
    );

    let ffmpeg = resolve_ffmpeg();
    let mut child = Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-video_size",
            &format!("{in_w}x{in_h}"),
            "-framerate",
            &fps.to_string(),
            "-i",
            "pipe:0",
            "-vf",
            &vf,
            "-f",
            "v4l2",
            &device,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot start ffmpeg virtual camera writer for {device}"))?;

    let mut stdin = child.stdin.take().context("missing ffmpeg stdin pipe")?;
    let mut ticker =
        tokio::time::interval(Duration::from_micros(1_000_000 / u64::from(fps.max(1))));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    while !stop_flag.load(Ordering::Relaxed) {
        tokio::select! {
            _ = stop_notify.notified() => break,
            _ = ticker.tick() => {}
        }
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }

        let write_res = if paused_flag.load(Ordering::Relaxed) {
            timeout(Duration::from_secs(2), stdin.write_all(&paused_frame)).await
        } else {
            let frame = capture_next().await?;
            if frame.width != in_w || frame.height != in_h {
                break;
            }
            timeout(Duration::from_secs(2), stdin.write_all(&frame.rgba)).await
        };

        match write_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                drop(stdin);
                let out = child.wait_with_output().await.ok();
                let stderr = out
                    .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned())
                    .unwrap_or_default();
                bail!("virtual camera stream ended ({err}): {stderr}");
            }
            Err(_) => bail!("virtual camera write timed out on {device}"),
        }
    }

    drop(stdin);
    let _ = child.kill().await;
    Ok(())
}

fn resolve_ffmpeg() -> String {
    if let Some(custom) = std::env::var_os("SKETCH_FFMPEG_BIN").filter(|v| !v.is_empty()) {
        return custom.to_string_lossy().into_owned();
    }
    "ffmpeg".into()
}

/// Lists V4L2 devices and identifies kernel `v4l2loopback` virtual devices.
pub fn discover_v4l2_devices() -> Vec<V4l2DeviceInfo> {
    let Ok(entries) = fs::read_dir("/sys/class/video4linux") else {
        return Vec::new();
    };
    let mut list: Vec<V4l2DeviceInfo> = entries
        .flatten()
        .filter_map(|entry| {
            let dev_name = entry.file_name().into_string().ok()?;
            if !dev_name.starts_with("video") {
                return None;
            }
            let name = fs::read_to_string(entry.path().join("name"))
                .unwrap_or_else(|_| dev_name.clone())
                .trim()
                .to_owned();
            let is_loopback = Path::new("/sys/devices/virtual/video4linux")
                .join(&dev_name)
                .exists()
                || name.to_ascii_lowercase().contains("loopback")
                || name.to_ascii_lowercase().contains("niri computer use");
            Some(V4l2DeviceInfo {
                path: format!("/dev/{dev_name}"),
                name,
                is_loopback,
            })
        })
        .collect();
    list.sort_by(|a, b| {
        b.is_loopback
            .cmp(&a.is_loopback)
            .then_with(|| a.path.cmp(&b.path))
    });
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_slate_has_expected_rgba_byte_size() {
        let slate = render_paused_slate(640, 360);
        assert_eq!(slate.len(), 640 * 360 * 4);
    }
}
