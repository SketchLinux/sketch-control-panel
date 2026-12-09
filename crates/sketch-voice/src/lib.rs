//! Tuned neural TTS voice engine (`en-US-AriaNeural`, `-5%` rate, EBU R128
//! `-13 LUFS` / `-0.5 dBTP` normalization, and sequential PipeWire playback).

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use anyhow::{Context, bail};
use sketch_core::{SpokenEntry, VoiceConfig, VoiceConfigPatch, VoiceStatus};
use tokio::process::Command;
use tokio::sync::{Mutex, Notify, mpsc, watch};

const HISTORY_CAPACITY: usize = 30;
const QUEUE_CAPACITY: usize = 64;

#[derive(Debug)]
struct SharedVoiceState {
    config: VoiceConfig,
    speaking: bool,
    pending: VecDeque<String>,
    history: VecDeque<SpokenEntry>,
    generation: u64,
}

impl SharedVoiceState {
    fn snapshot(&self) -> VoiceStatus {
        VoiceStatus {
            muted: self.config.muted,
            speaking: self.speaking,
            queue_depth: self.pending.len(),
            config: self.config.clone(),
            recent_utterances: self.history.iter().cloned().collect(),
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

/// Asynchronous controller for the sequential neural TTS speech pipeline.
#[derive(Clone)]
pub struct VoiceEngine {
    inner: Arc<Mutex<SharedVoiceState>>,
    wake_tx: mpsc::UnboundedSender<()>,
    cancel_notify: Arc<Notify>,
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
            pending: VecDeque::new(),
            history: VecDeque::new(),
            generation: 0,
        };
        let initial_snapshot = initial_state.snapshot();
        let inner = Arc::new(Mutex::new(initial_state));
        let (wake_tx, wake_rx) = mpsc::unbounded_channel();
        let cancel_notify = Arc::new(Notify::new());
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

    /// Enqueues `text` for neural speech synthesis and PipeWire playback.
    pub async fn speak(
        &self,
        text: impl Into<String>,
        interrupt: bool,
    ) -> anyhow::Result<VoiceStatus> {
        let cleaned = text.into().trim().to_owned();
        if cleaned.is_empty() {
            bail!("speech text must not be empty");
        }

        let mut guard = self.inner.lock().await;
        if guard.config.muted {
            guard.push_history(cleaned, true);
            let snap = guard.snapshot();
            let _ = self.status_tx.send(snap.clone());
            return Ok(snap);
        }

        if interrupt {
            guard.pending.clear();
            guard.generation = guard.generation.wrapping_add(1);
            self.cancel_notify.notify_waiters();
        }

        if guard.pending.len() >= QUEUE_CAPACITY {
            guard.pending.pop_front();
        }
        guard.pending.push_back(cleaned);
        let snap = guard.snapshot();
        drop(guard);

        let _ = self.status_tx.send(snap.clone());
        let _ = self.wake_tx.send(());
        Ok(snap)
    }

    /// Clears queued utterances and interrupts active playback immediately.
    pub async fn stop_speaking(&self) -> VoiceStatus {
        let mut guard = self.inner.lock().await;
        guard.pending.clear();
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
            guard.pending.clear();
            guard.generation = guard.generation.wrapping_add(1);
            guard.speaking = false;
            self.cancel_notify.notify_waiters();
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
        if let Some(muted) = patch.muted {
            guard.config.muted = muted;
            if muted {
                guard.pending.clear();
                guard.generation = guard.generation.wrapping_add(1);
                guard.speaking = false;
                self.cancel_notify.notify_waiters();
            }
        }
        let snap = guard.snapshot();
        drop(guard);

        let _ = self.status_tx.send(snap.clone());
        snap
    }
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
            if guard.config.muted {
                guard.pending.clear();
                guard.speaking = false;
                let _ = status_tx.send(guard.snapshot());
                None
            } else if let Some(text) = guard.pending.pop_front() {
                guard.speaking = true;
                guard.push_history(text.clone(), false);
                let generation = guard.generation;
                let config = guard.config.clone();
                let _ = status_tx.send(guard.snapshot());
                Some((text, config, generation))
            } else {
                guard.speaking = false;
                let _ = status_tx.send(guard.snapshot());
                None
            }
        };

        let Some((text, config, start_gen)) = next_item else {
            if wake_rx.recv().await.is_none() {
                break;
            }
            continue;
        };

        let cancelled = cancel_notify.notified();
        tokio::select! {
            _ = cancelled => {
                tracing::debug!("interrupted active voice synthesis/playback");
            }
            result = synthesize_and_play(&text, &config) => {
                if let Err(err) = result {
                    let current_gen = inner.lock().await.generation;
                    if current_gen == start_gen {
                        tracing::warn!(%err, "voice pipeline failed");
                    }
                }
            }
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
}
