//! PipeWire 16 kHz mono PCM capture (`pw-record`), adaptive energy Voice Activity
//! Detection (VAD), and RIFF/WAVE encoding.

use std::collections::VecDeque;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use sketch_core::ListenRequest;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;

use crate::resolve_binary;

/// Sample rate used for STT capture (16 kHz mono `s16le`).
pub const SAMPLE_RATE_HZ: u32 = 16_000;
/// Frame duration processed by the VAD (20 ms = 320 samples = 640 bytes).
pub const FRAME_MS: u32 = 20;
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE_HZ as usize * FRAME_MS as usize) / 1000;
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2;

/// Number of pre-roll frames retained before speech onset (300 ms = 15 frames)
/// so leading consonants are never clipped.
const PREROLL_FRAMES: usize = 15;
/// Consecutive active frames (60 ms) required to trigger speech onset.
const ONSET_CONSECUTIVE_FRAMES: u32 = 3;
/// Minimum RMS thresholds on normalized `[-1.0, 1.0]` PCM samples.
const MIN_ONSET_RMS: f32 = 0.014;
const MIN_CONTINUE_RMS: f32 = 0.009;
const MAX_NOISE_FLOOR_RMS: f32 = 0.045;
/// Frames at the start of a capture (300 ms) that only measure the room noise.
const CALIBRATION_FRAMES: usize = 15;

/// Outcome of a segmented microphone capture turn.
#[derive(Debug, Clone)]
pub enum CaptureOutcome {
    Speech { wav_bytes: Vec<u8>, audio_ms: u32 },
    TimedOut,
}

/// Pure-Rust adaptive energy VAD segmenter operating on 20 ms `i16` frames.
#[derive(Debug)]
pub struct VadSegmenter {
    preroll: VecDeque<Vec<i16>>,
    captured: Vec<i16>,
    noise_rms: f32,
    calibration: Vec<f32>,
    speech_started: bool,
    consecutive_active: u32,
    trailing_silence_ms: u32,
    total_ms: u32,
    speech_ms: u32,
    onset_timeout_ms: u32,
    max_duration_ms: u32,
    end_silence_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadStep {
    Continue,
    TimedOut,
    Finished,
}

impl VadSegmenter {
    pub fn new(req: &ListenRequest) -> Self {
        let onset_timeout_ms = req.timeout_secs.unwrap_or(12).clamp(2, 60) * 1000;
        let max_duration_ms = req.max_duration_secs.unwrap_or(45).clamp(5, 180) * 1000;
        let end_silence_ms = req.silence_ms.unwrap_or(1000).clamp(300, 4000);
        Self {
            preroll: VecDeque::with_capacity(PREROLL_FRAMES + 1),
            captured: Vec::new(),
            noise_rms: 0.004,
            calibration: Vec::with_capacity(CALIBRATION_FRAMES),
            speech_started: false,
            consecutive_active: 0,
            trailing_silence_ms: 0,
            total_ms: 0,
            speech_ms: 0,
            onset_timeout_ms,
            max_duration_ms,
            end_silence_ms,
        }
    }

    pub fn push_frame(&mut self, samples: &[i16]) -> VadStep {
        let rms = frame_rms(samples);
        self.total_ms = self.total_ms.saturating_add(FRAME_MS);

        if !self.speech_started {
            if self.preroll.len() >= PREROLL_FRAMES {
                self.preroll.pop_front();
            }
            self.preroll.push_back(samples.to_vec());

            // The first frames set the noise floor at any level: steady noise above
            // `MIN_ONSET_RMS` must not count as speech. The median ignores a short
            // sound in this window.
            if self.calibration.len() < CALIBRATION_FRAMES {
                self.calibration.push(rms);
                if self.calibration.len() == CALIBRATION_FRAMES {
                    self.calibration.sort_by(f32::total_cmp);
                    self.noise_rms =
                        self.calibration[CALIBRATION_FRAMES / 2].min(MAX_NOISE_FLOOR_RMS);
                }
                return VadStep::Continue;
            }

            let onset_thresh = (self.noise_rms * 2.8).max(MIN_ONSET_RMS);
            if rms >= onset_thresh {
                self.consecutive_active += 1;
            } else {
                self.consecutive_active = 0;
                // Follow slow changes of the room noise during pre-speech silence.
                self.noise_rms = (0.94 * self.noise_rms + 0.06 * rms).min(MAX_NOISE_FLOOR_RMS);
            }

            if self.consecutive_active >= ONSET_CONSECUTIVE_FRAMES {
                self.speech_started = true;
                for frame in self.preroll.drain(..) {
                    self.speech_ms = self.speech_ms.saturating_add(FRAME_MS);
                    self.captured.extend_from_slice(&frame);
                }
                return VadStep::Continue;
            }

            if self.total_ms >= self.onset_timeout_ms {
                return VadStep::TimedOut;
            }
            return VadStep::Continue;
        }

        // Speech already active: append frame and track trailing silence.
        self.captured.extend_from_slice(samples);
        self.speech_ms = self.speech_ms.saturating_add(FRAME_MS);

        let continue_thresh = (self.noise_rms * 1.8).max(MIN_CONTINUE_RMS);
        if rms >= continue_thresh {
            self.trailing_silence_ms = 0;
        } else {
            self.trailing_silence_ms = self.trailing_silence_ms.saturating_add(FRAME_MS);
        }

        if self.trailing_silence_ms >= self.end_silence_ms || self.speech_ms >= self.max_duration_ms
        {
            return VadStep::Finished;
        }

        VadStep::Continue
    }

    pub fn into_wav(self) -> Option<(Vec<u8>, u32)> {
        if !self.speech_started || self.captured.is_empty() {
            return None;
        }
        Some((
            encode_wav_s16le(&self.captured, SAMPLE_RATE_HZ),
            self.speech_ms,
        ))
    }
}

pub fn frame_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let norm = f64::from(s) / 32768.0;
            norm * norm
        })
        .sum();
    ((sum_sq / samples.len() as f64).sqrt()) as f32
}

/// Encodes 16-bit signed little-endian mono PCM into a standard 44-byte RIFF/WAVE container.
pub fn encode_wav_s16le(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2).min(u32::MAX as usize - 36) as u32;
    let riff_size = 36_u32.saturating_add(data_bytes);
    let byte_rate = sample_rate.saturating_mul(2);

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1_u16.to_le_bytes()); // AudioFormat = 1 (PCM)
    out.extend_from_slice(&1_u16.to_le_bytes()); // NumChannels = 1 (mono)
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes()); // BlockAlign = 2
    out.extend_from_slice(&16_u16.to_le_bytes()); // BitsPerSample = 16
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples.iter().take((data_bytes / 2) as usize) {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Captures one spoken utterance from PipeWire (`pw-record`) using [`VadSegmenter`].
/// The capture does not start, or stops, when `cancel_epoch` is not `epoch`.
pub async fn capture_utterance(
    req: &ListenRequest,
    mut cancel_epoch: watch::Receiver<u64>,
    epoch: u64,
) -> anyhow::Result<CaptureOutcome> {
    if *cancel_epoch.borrow() != epoch {
        bail!("microphone capture cancelled");
    }
    let cancelled = crate::epoch_changed(&mut cancel_epoch, epoch);
    tokio::pin!(cancelled);

    let pw_record = resolve_binary("SKETCH_PW_RECORD_BIN", "pw-record")?;
    let run_dir = sketch_core::env::runtime_dir();

    let mut child = Command::new(&pw_record)
        .args(["--format=s16", "--rate=16000", "--channels=1", "-"])
        .env("XDG_RUNTIME_DIR", run_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot spawn {}", pw_record.display()))?;

    let Some(mut stdout) = child.stdout.take() else {
        bail!("pw-record stdout pipe unavailable");
    };

    let mut vad = VadSegmenter::new(req);
    let mut raw_buf = [0_u8; FRAME_BYTES];
    let mut samples = [0_i16; FRAME_SAMPLES];
    let hard_deadline = Instant::now()
        + Duration::from_secs(
            u64::from(req.timeout_secs.unwrap_or(12).clamp(2, 60))
                + u64::from(req.max_duration_secs.unwrap_or(45).clamp(5, 180))
                + 3,
        );

    loop {
        if Instant::now() >= hard_deadline {
            let _ = child.kill().await;
            break;
        }

        let read_res = tokio::select! {
            biased;
            _ = &mut cancelled => {
                let _ = child.kill().await;
                bail!("microphone capture cancelled");
            }
            res = tokio::time::timeout(Duration::from_secs(3), stdout.read_exact(&mut raw_buf)) => res,
        };

        match read_res {
            Ok(Ok(_)) => {
                for (dst, &chunk) in samples.iter_mut().zip(raw_buf.as_chunks::<2>().0) {
                    *dst = i16::from_le_bytes(chunk);
                }
                match vad.push_frame(&samples) {
                    VadStep::Continue => {}
                    VadStep::TimedOut => {
                        let _ = child.kill().await;
                        return Ok(CaptureOutcome::TimedOut);
                    }
                    VadStep::Finished => {
                        let _ = child.kill().await;
                        break;
                    }
                }
            }
            Ok(Err(_)) => {
                let out = child.wait_with_output().await.ok();
                let stderr = out
                    .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned())
                    .unwrap_or_default();
                if let Some((wav_bytes, audio_ms)) = vad.into_wav() {
                    return Ok(CaptureOutcome::Speech {
                        wav_bytes,
                        audio_ms,
                    });
                }
                bail!("pw-record stream ended unexpectedly: {stderr}");
            }
            Err(_) => {
                let _ = child.kill().await;
                bail!("timed out waiting for audio frames from PipeWire (`pw-record`)");
            }
        }
    }

    match vad.into_wav() {
        Some((wav_bytes, audio_ms)) => Ok(CaptureOutcome::Speech {
            wav_bytes,
            audio_ms,
        }),
        None => Ok(CaptureOutcome::TimedOut),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vad_segments_synthetic_speech_and_encodes_valid_wav() {
        let req = ListenRequest {
            timeout_secs: Some(3),
            max_duration_secs: Some(10),
            silence_ms: Some(300),
            language: Some("en".into()),
        };
        let mut vad = VadSegmenter::new(&req);
        let silence = vec![20_i16; FRAME_SAMPLES];
        let loud: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|i| if i % 8 < 4 { 4500 } else { -4500 })
            .collect();

        // 200 ms ambient silence
        for _ in 0..10 {
            assert_eq!(vad.push_frame(&silence), VadStep::Continue);
        }
        // 240 ms active speech (12 frames >= ONSET_CONSECUTIVE_FRAMES)
        for _ in 0..12 {
            assert_eq!(vad.push_frame(&loud), VadStep::Continue);
        }
        // 300 ms trailing silence (15 frames * 20 ms = 300 ms -> Finished)
        let mut finished = false;
        for _ in 0..16 {
            if vad.push_frame(&silence) == VadStep::Finished {
                finished = true;
                break;
            }
        }
        assert!(finished);

        let Some((wav, audio_ms)) = vad.into_wav() else {
            return;
        };
        assert!(audio_ms >= 500);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
    }

    #[test]
    fn steady_noise_above_the_fixed_onset_level_is_not_speech() {
        let req = ListenRequest {
            timeout_secs: Some(2),
            ..Default::default()
        };
        let mut vad = VadSegmenter::new(&req);
        // A constant RMS of about 0.02, which is above `MIN_ONSET_RMS`.
        let fan: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|i| if i % 2 == 0 { 655 } else { -655 })
            .collect();
        let mut last = VadStep::Continue;
        for _ in 0..100 {
            last = vad.push_frame(&fan);
            if last != VadStep::Continue {
                break;
            }
        }
        assert_eq!(last, VadStep::TimedOut);
        assert!(vad.into_wav().is_none());
    }

    #[test]
    fn vad_times_out_on_continuous_silence() {
        let req = ListenRequest {
            timeout_secs: Some(2),
            ..Default::default()
        };
        let mut vad = VadSegmenter::new(&req);
        let silence = vec![10_i16; FRAME_SAMPLES];
        let mut timed_out = false;
        for _ in 0..120 {
            if vad.push_frame(&silence) == VadStep::TimedOut {
                timed_out = true;
                break;
            }
        }
        assert!(timed_out);
        assert!(vad.into_wav().is_none());
    }
}
