//! Tuned neural TTS voice engine (`en-US-AriaNeural`, `-5%` rate, EBU R128
//! `-13 LUFS` / `-0.5 dBTP` normalization, sequential PipeWire playback) and
//! operator-gated PipeWire microphone listening with SoTA STT fallback.

pub mod stt;
pub mod vad;

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use anyhow::{Context, bail};
use sketch_core::{
    ConverseRequest, ListenRequest, ListenResponse, SpokenEntry, VoiceConfig, VoiceConfigPatch,
    VoiceStatus,
};
use tokio::process::Command;
use tokio::sync::{Mutex, Notify, mpsc, oneshot, watch};

use crate::stt::SttEngine;
use crate::vad::{CaptureOutcome, capture_utterance};

const HISTORY_CAPACITY: usize = 30;
const QUEUE_CAPACITY: usize = 64;

#[derive(Debug)]
struct QueuedUtterance {
    text: String,
    done_tx: Option<oneshot::Sender<anyhow::Result<()>>>,
}

#[derive(Debug)]
struct SharedVoiceState {
    config: VoiceConfig,
    speaking: bool,
    listening: bool,
    live_mode: bool,
    pending: VecDeque<QueuedUtterance>,
    history: VecDeque<SpokenEntry>,
    generation: u64,
}

impl SharedVoiceState {
    fn snapshot(&self) -> VoiceStatus {
        VoiceStatus {
            muted: self.config.muted,
            speaking: self.speaking,
            listening: self.listening,
            live_mode: self.live_mode,
            queue_depth: self.pending.len(),
            config: self.config.clone(),
            recent_utterances: self.history.iter().cloned().collect(),
        }
    }

    fn tts_suppressed(&self) -> bool {
        self.config.muted || (self.live_mode && self.config.suppress_tts_in_live_mode)
    }

    fn clear_pending(&mut self) {
        while let Some(item) = self.pending.pop_front() {
            if let Some(tx) = item.done_tx {
                let _ = tx.send(Ok(()));
            }
        }
    }

    fn push_history(&mut self, text: String, suppressed_by_mute: bool) {
        if self.history.len() >= HISTORY_CAPACITY {
            self.history.pop_back();
        }
        self.history.push_front(SpokenEntry {
            timestamp_iso: sketch_core::now_iso(),
            text,
            suppressed_by_mute,
        });
    }
}

/// Permission to run one microphone turn. Take it with [`VoiceEngine::listen_ticket`]
/// before the permission check, so that a cancellation between the check and the
/// start of the capture is not lost.
#[derive(Debug, Clone, Copy)]
pub struct ListenTicket(u64);

/// Asynchronous controller for neural TTS playback, `live_mode` passthrough, and STT microphone turns.
#[derive(Clone)]
pub struct VoiceEngine {
    inner: Arc<Mutex<SharedVoiceState>>,
    wake_tx: mpsc::UnboundedSender<()>,
    cancel_notify: Arc<Notify>,
    /// Number of cancellations so far. A microphone turn stops when this value
    /// is not the value of its ticket.
    listen_epoch: Arc<watch::Sender<u64>>,
    listen_lock: Arc<Mutex<()>>,
    stt: Arc<SttEngine>,
    status_tx: Arc<watch::Sender<VoiceStatus>>,
    status_rx: watch::Receiver<VoiceStatus>,
}

impl Default for VoiceEngine {
    fn default() -> Self {
        Self::new(VoiceConfig::default())
    }
}

impl VoiceEngine {
    pub fn new(config: VoiceConfig) -> Self {
        let initial_state = SharedVoiceState {
            config,
            speaking: false,
            listening: false,
            live_mode: false,
            pending: VecDeque::new(),
            history: VecDeque::new(),
            generation: 0,
        };
        let initial_snapshot = initial_state.snapshot();
        let inner = Arc::new(Mutex::new(initial_state));
        let (wake_tx, wake_rx) = mpsc::unbounded_channel();
        let cancel_notify = Arc::new(Notify::new());
        let listen_epoch = Arc::new(watch::Sender::new(0));
        let (status_tx, status_rx) = watch::channel(initial_snapshot);
        let status_tx = Arc::new(status_tx);

        tokio::spawn(worker_loop(
            Arc::clone(&inner),
            wake_rx,
            Arc::clone(&cancel_notify),
            Arc::clone(&status_tx),
        ));

        Self {
            inner,
            wake_tx,
            cancel_notify,
            listen_epoch,
            listen_lock: Arc::new(Mutex::new(())),
            stt: Arc::new(SttEngine::new()),
            status_tx,
            status_rx,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<VoiceStatus> {
        self.status_rx.clone()
    }

    pub async fn status(&self) -> VoiceStatus {
        self.inner.lock().await.snapshot()
    }

    /// Shuts down active speech, microphone capture, and warm local ASR subprocesses.
    pub async fn shutdown(&self) {
        self.cancel_listen().await;
        self.stop_speaking().await;
        self.stt.shutdown().await;
    }

    /// Toggles harness native Live Voice mode (e.g. Antigravity Gemini Live).
    /// When enabled, local TTS playback and microphone capture yield to the harness.
    pub async fn set_live_mode(&self, enabled: bool) -> VoiceStatus {
        let mut guard = self.inner.lock().await;
        guard.live_mode = enabled;
        if enabled && guard.config.suppress_tts_in_live_mode {
            guard.clear_pending();
            guard.generation = guard.generation.wrapping_add(1);
            guard.speaking = false;
            self.cancel_notify.notify_waiters();
            self.invalidate_listen_tickets();
        }
        let snap = guard.snapshot();
        drop(guard);

        let _ = self.status_tx.send(snap.clone());
        snap
    }

    /// Enqueues `text` for neural speech synthesis and PipeWire playback.
    pub async fn speak(
        &self,
        text: impl Into<String>,
        interrupt: bool,
    ) -> anyhow::Result<VoiceStatus> {
        let (snap, _) = self.enqueue_speech(text.into(), interrupt, false).await?;
        Ok(snap)
    }

    /// Enqueues `text` and waits until playback completes (used before opening the mic in `converse`).
    pub async fn speak_and_wait(
        &self,
        text: impl Into<String>,
        interrupt: bool,
    ) -> anyhow::Result<VoiceStatus> {
        let (_, rx_opt) = self.enqueue_speech(text.into(), interrupt, true).await?;
        if let Some(rx) = rx_opt
            && let Ok(res) = rx.await
        {
            res?;
        }
        Ok(self.status().await)
    }

    async fn enqueue_speech(
        &self,
        raw_text: String,
        interrupt: bool,
        wait_completion: bool,
    ) -> anyhow::Result<(VoiceStatus, Option<oneshot::Receiver<anyhow::Result<()>>>)> {
        let cleaned = raw_text.trim().to_owned();
        if cleaned.is_empty() {
            bail!("speech text must not be empty");
        }

        let mut guard = self.inner.lock().await;
        if guard.tts_suppressed() {
            guard.push_history(cleaned, true);
            let snap = guard.snapshot();
            let _ = self.status_tx.send(snap.clone());
            return Ok((snap, None));
        }

        if interrupt {
            guard.clear_pending();
            guard.generation = guard.generation.wrapping_add(1);
            self.cancel_notify.notify_waiters();
        }

        if guard.pending.len() >= QUEUE_CAPACITY
            && let Some(evicted) = guard.pending.pop_front()
            && let Some(tx) = evicted.done_tx
        {
            let _ = tx.send(Ok(()));
        }

        let (done_tx, done_rx) = if wait_completion {
            let (tx, rx) = oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

        guard.pending.push_back(QueuedUtterance {
            text: cleaned,
            done_tx,
        });
        let snap = guard.snapshot();
        drop(guard);

        let _ = self.status_tx.send(snap.clone());
        let _ = self.wake_tx.send(());
        Ok((snap, done_rx))
    }

    /// Returns the ticket for the next microphone turn.
    pub fn listen_ticket(&self) -> ListenTicket {
        ListenTicket(*self.listen_epoch.borrow())
    }

    fn invalidate_listen_tickets(&self) {
        self.listen_epoch
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    fn ensure_current(&self, ticket: ListenTicket) -> anyhow::Result<()> {
        if *self.listen_epoch.borrow() != ticket.0 {
            bail!("microphone turn cancelled");
        }
        Ok(())
    }

    /// Captures one spoken utterance from PipeWire and transcribes it with the configured STT engine.
    /// The turn stops, and returns no transcript, when `ticket` is cancelled at any point.
    pub async fn listen(
        &self,
        req: &ListenRequest,
        ticket: ListenTicket,
    ) -> anyhow::Result<ListenResponse> {
        let language = stt::validate_language(req.language.as_deref())?;
        let _turn_guard = self.listen_lock.lock().await;

        let config = {
            let guard = self.inner.lock().await;
            if guard.live_mode {
                bail!(
                    "session is in harness Live Voice mode (`live_mode = true`); microphone audio is already handled natively by the harness"
                );
            }
            if guard.config.muted {
                bail!("voice is currently muted by the operator");
            }
            guard.config.clone()
        };

        // Ensure any in-flight TTS utterance finishes or stops so the mic does not record self-audio.
        self.wait_until_not_speaking().await;
        self.ensure_current(ticket)?;

        {
            let mut guard = self.inner.lock().await;
            guard.listening = true;
            let _ = self.status_tx.send(guard.snapshot());
        }

        let capture_res = capture_utterance(req, self.listen_epoch.subscribe(), ticket.0).await;

        {
            let mut guard = self.inner.lock().await;
            guard.listening = false;
            let _ = self.status_tx.send(guard.snapshot());
        }

        match capture_res? {
            CaptureOutcome::TimedOut => Ok(ListenResponse {
                transcript: String::new(),
                timed_out: true,
                audio_ms: 0,
                backend: "vad-timeout".into(),
            }),
            CaptureOutcome::Speech {
                wav_bytes,
                audio_ms,
            } => {
                let (transcript, backend) = self
                    .stt
                    .transcribe(&wav_bytes, language.as_deref(), &config)
                    .await?;
                self.ensure_current(ticket)?;
                Ok(ListenResponse {
                    transcript,
                    timed_out: false,
                    audio_ms,
                    backend,
                })
            }
        }
    }

    /// Speaks an optional prompt aloud, waits for playback to complete, and listens for the operator's reply.
    pub async fn converse(
        &self,
        req: &ConverseRequest,
        ticket: ListenTicket,
    ) -> anyhow::Result<ListenResponse> {
        if let Some(ref prompt) = req.speak
            && !prompt.trim().is_empty()
        {
            let mut epoch = self.listen_epoch.subscribe();
            tokio::select! {
                spoken = self.speak_and_wait(prompt.clone(), req.interrupt) => {
                    spoken?;
                }
                () = epoch_changed(&mut epoch, ticket.0) => {
                    bail!("microphone turn cancelled");
                }
            }
        }
        self.listen(&req.listen, ticket).await
    }

    /// Aborts the active microphone turn, and every turn that already has a ticket.
    pub async fn cancel_listen(&self) -> VoiceStatus {
        self.invalidate_listen_tickets();
        let mut guard = self.inner.lock().await;
        guard.listening = false;
        let snap = guard.snapshot();
        drop(guard);
        let _ = self.status_tx.send(snap.clone());
        snap
    }

    async fn wait_until_not_speaking(&self) {
        let mut rx = self.subscribe();
        loop {
            let snap = rx.borrow().clone();
            if !snap.speaking && snap.queue_depth == 0 {
                break;
            }
            if rx.changed().await.is_err() {
                break;
            }
        }
    }

    /// Clears queued utterances and interrupts active playback immediately.
    pub async fn stop_speaking(&self) -> VoiceStatus {
        let mut guard = self.inner.lock().await;
        guard.clear_pending();
        guard.generation = guard.generation.wrapping_add(1);
        guard.speaking = false;
        let snap = guard.snapshot();
        drop(guard);

        self.cancel_notify.notify_waiters();
        let _ = self.status_tx.send(snap.clone());
        snap
    }

    pub async fn set_muted(&self, muted: bool) -> VoiceStatus {
        let mut guard = self.inner.lock().await;
        guard.config.muted = muted;
        if muted {
            guard.clear_pending();
            guard.generation = guard.generation.wrapping_add(1);
            guard.speaking = false;
            guard.listening = false;
            self.cancel_notify.notify_waiters();
            self.invalidate_listen_tickets();
        }
        let snap = guard.snapshot();
        drop(guard);

        let _ = self.status_tx.send(snap.clone());
        snap
    }

    pub async fn set_volume(&self, volume: f32) -> VoiceStatus {
        self.update_config(VoiceConfigPatch {
            volume: Some(volume),
            ..Default::default()
        })
        .await
    }

    pub async fn update_config(&self, patch: VoiceConfigPatch) -> VoiceStatus {
        let mut guard = self.inner.lock().await;
        if let Some(voice) = patch.voice.filter(|v| !v.trim().is_empty()) {
            guard.config.voice = voice.trim().to_owned();
        }
        if let Some(rate) = patch.rate.filter(|v| !v.trim().is_empty()) {
            guard.config.rate = rate.trim().to_owned();
        }
        if let Some(pitch) = patch.pitch.filter(|v| !v.trim().is_empty()) {
            guard.config.pitch = pitch.trim().to_owned();
        }
        if let Some(volume) = patch.volume {
            guard.config.volume = volume.clamp(0.0, 2.0);
        }
        if let Some(announce) = patch.announce_requests {
            guard.config.announce_requests = announce;
        }
        if let Some(stt_backend) = patch.stt_backend {
            guard.config.stt_backend = stt_backend;
        }
        if let Some(stt_model) = patch.stt_model {
            let trimmed = stt_model.trim();
            guard.config.stt_model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(suppress) = patch.suppress_tts_in_live_mode {
            guard.config.suppress_tts_in_live_mode = suppress;
        }
        if let Some(live) = patch.live_mode {
            guard.live_mode = live;
            if live && guard.config.suppress_tts_in_live_mode {
                guard.clear_pending();
                guard.generation = guard.generation.wrapping_add(1);
                guard.speaking = false;
                self.cancel_notify.notify_waiters();
                self.invalidate_listen_tickets();
            }
        }
        if let Some(muted) = patch.muted {
            guard.config.muted = muted;
            if muted {
                guard.clear_pending();
                guard.generation = guard.generation.wrapping_add(1);
                guard.speaking = false;
                guard.listening = false;
                self.cancel_notify.notify_waiters();
                self.invalidate_listen_tickets();
            }
        }
        let snap = guard.snapshot();
        drop(guard);

        let _ = self.status_tx.send(snap.clone());
        snap
    }
}

/// Completes when the listen epoch is not `epoch` any more.
pub(crate) async fn epoch_changed(current: &mut watch::Receiver<u64>, epoch: u64) {
    let _ = current.wait_for(|value| *value != epoch).await;
}

async fn worker_loop(
    inner: Arc<Mutex<SharedVoiceState>>,
    mut wake_rx: mpsc::UnboundedReceiver<()>,
    cancel_notify: Arc<Notify>,
    status_tx: Arc<watch::Sender<VoiceStatus>>,
) {
    loop {
        let next_item = {
            let mut guard = inner.lock().await;
            if guard.tts_suppressed() {
                guard.clear_pending();
                guard.speaking = false;
                let _ = status_tx.send(guard.snapshot());
                None
            } else if let Some(item) = guard.pending.pop_front() {
                guard.speaking = true;
                guard.push_history(item.text.clone(), false);
                let generation = guard.generation;
                let config = guard.config.clone();
                let _ = status_tx.send(guard.snapshot());
                Some((item, config, generation))
            } else {
                guard.speaking = false;
                let _ = status_tx.send(guard.snapshot());
                None
            }
        };

        let Some((item, config, start_gen)) = next_item else {
            if wake_rx.recv().await.is_none() {
                break;
            }
            continue;
        };

        let cancelled = cancel_notify.notified();
        let outcome = tokio::select! {
            _ = cancelled => {
                tracing::debug!("interrupted active voice synthesis/playback");
                Ok(())
            }
            result = synthesize_and_play(&item.text, &config) => {
                if let Err(ref err) = result {
                    let current_gen = inner.lock().await.generation;
                    if current_gen == start_gen {
                        tracing::warn!(%err, "voice pipeline failed");
                    }
                }
                result
            }
        };

        if let Some(done_tx) = item.done_tx {
            let _ = done_tx.send(outcome);
        }
    }
}

/// Builds the FFmpeg audio filter graph for EBU R128 normalization and user volume.
pub fn build_loudnorm_filter(config: &VoiceConfig) -> String {
    let vol = config.volume.clamp(0.0, 2.0);
    format!(
        "loudnorm=I={:.1}:TP={:.1}:LRA=7.0,volume={:.3}",
        config.target_lufs, config.true_peak_db, vol
    )
}

async fn synthesize_and_play(text: &str, config: &VoiceConfig) -> anyhow::Result<()> {
    let edge_tts = resolve_binary("SKETCH_EDGE_TTS_BIN", "edge-tts")?;
    let ffmpeg = resolve_binary("SKETCH_FFMPEG_BIN", "ffmpeg")?;
    let pw_play = resolve_binary("SKETCH_PW_PLAY_BIN", "pw-play")?;

    let tmp = tempfile::Builder::new()
        .prefix("sketchctl-tts-")
        .tempdir()
        .context("cannot create temporary directory for TTS")?;
    let text_path = tmp.path().join("utterance.txt");
    let raw_mp3 = tmp.path().join("raw.mp3");
    let norm_wav = tmp.path().join("normalized.wav");

    tokio::fs::write(&text_path, text)
        .await
        .context("cannot write utterance text")?;

    let tts_out = Command::new(&edge_tts)
        .arg(format!("--file={}", text_path.display()))
        .arg(format!("--voice={}", config.voice))
        .arg(format!("--rate={}", config.rate))
        .arg(format!("--pitch={}", config.pitch))
        .arg("--no-progress")
        .arg(format!("--write-media={}", raw_mp3.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("cannot execute {}", edge_tts.display()))?;

    if !tts_out.status.success() {
        bail!(
            "edge-tts exited with {}: {}",
            tts_out.status,
            String::from_utf8_lossy(&tts_out.stderr).trim()
        );
    }

    let filter = build_loudnorm_filter(config);
    let ff_out = Command::new(&ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&raw_mp3)
        .args(["-af", &filter, "-ar", "48000", "-ac", "1"])
        .arg(&norm_wav)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("cannot execute {}", ffmpeg.display()))?;

    if !ff_out.status.success() {
        bail!(
            "ffmpeg exited with {}: {}",
            ff_out.status,
            String::from_utf8_lossy(&ff_out.stderr).trim()
        );
    }

    let run_dir = sketch_core::env::runtime_dir();
    let pw_out = Command::new(&pw_play)
        .arg("--media-role=Notification")
        .arg(&norm_wav)
        .env("XDG_RUNTIME_DIR", run_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("cannot execute {}", pw_play.display()))?;

    if !pw_out.status.success() {
        bail!(
            "pw-play exited with {}: {}",
            pw_out.status,
            String::from_utf8_lossy(&pw_out.stderr).trim()
        );
    }

    Ok(())
}

/// Resolves an external tool from an environment override, `PATH`, or Nix store fallback.
pub fn resolve_binary(env_var: &str, name: &str) -> anyhow::Result<PathBuf> {
    if let Some(override_path) = std::env::var_os(env_var).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(override_path);
        if is_executable(&p) {
            return Ok(p);
        }
        bail!("{env_var}={} is not an executable file", p.display());
    }
    if let Some(path) = std::env::var_os("PATH")
        && let Some(found) = find_in_path(name, &path)
    {
        return Ok(found);
    }
    if let Some(compiled) = compiled_tool_fallback(name) {
        let p = PathBuf::from(compiled);
        if is_executable(&p) {
            return Ok(p);
        }
    }
    bail!("required binary `{name}` was not found on PATH")
}

fn compiled_tool_fallback(name: &str) -> Option<&'static str> {
    match name {
        "edge-tts" => option_env!("SKETCH_COMPILED_EDGE_TTS"),
        "ffmpeg" => option_env!("SKETCH_COMPILED_FFMPEG"),
        "pw-play" => option_env!("SKETCH_COMPILED_PW_PLAY"),
        "pw-record" => option_env!("SKETCH_COMPILED_PW_RECORD"),
        "python3" => option_env!("SKETCH_COMPILED_STT_PYTHON"),
        "curl" => option_env!("SKETCH_COMPILED_CURL"),
        _ => None,
    }
}

fn find_in_path(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(is_executable)
}

fn is_executable(path: &PathBuf) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_loudnorm_filter_matches_tuning() {
        let cfg = VoiceConfig::default();
        assert_eq!(cfg.voice, "en-US-AriaNeural");
        assert_eq!(cfg.rate, "-5%");
        assert_eq!(
            build_loudnorm_filter(&cfg),
            "loudnorm=I=-13.0:TP=-0.5:LRA=7.0,volume=1.000"
        );
    }

    #[tokio::test]
    async fn muted_engine_suppresses_playback_and_records_history() -> anyhow::Result<()> {
        let engine = VoiceEngine::new(VoiceConfig {
            muted: true,
            ..VoiceConfig::default()
        });
        let status = engine.speak("Test utterance while muted", false).await?;
        assert!(status.muted);
        assert_eq!(status.queue_depth, 0);
        assert_eq!(status.recent_utterances.len(), 1);
        assert!(status.recent_utterances[0].suppressed_by_mute);
        Ok(())
    }

    #[tokio::test]
    async fn live_mode_suppresses_tts_and_rejects_duplicate_mic_capture() -> anyhow::Result<()> {
        let engine = VoiceEngine::default();
        let st = engine.set_live_mode(true).await;
        assert!(st.live_mode);

        let spoken = engine
            .speak("Should not play over Gemini Live", false)
            .await?;
        assert_eq!(spoken.queue_depth, 0);
        assert_eq!(spoken.recent_utterances.len(), 1);
        assert!(spoken.recent_utterances[0].suppressed_by_mute);

        let listen_res = engine
            .listen(&ListenRequest::default(), engine.listen_ticket())
            .await;
        assert!(listen_res.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_cancelled_ticket_never_opens_the_microphone() -> anyhow::Result<()> {
        let engine = VoiceEngine::default();
        let ticket = engine.listen_ticket();
        // The cancellation arrives before the turn starts to wait for it.
        engine.cancel_listen().await;

        let Err(err) = engine.listen(&ListenRequest::default(), ticket).await else {
            anyhow::bail!("a cancelled ticket must not start a microphone turn");
        };
        assert!(err.to_string().contains("cancelled"));
        assert!(!engine.status().await.listening);
        Ok(())
    }
}
