//! Speech-to-text dispatcher. Recognition is local by default:
//! - a warm `onnx-asr` worker (NVIDIA `nemo-parakeet-tdt-0.6b-v3` int8; the
//!   package contains the model files, so the default model needs no download),
//! - local Whisper through `whisper-cli` or a warm `faster-whisper` worker (`large-v3-turbo`).
//!
//! Audio leaves the machine only when the operator selects the `open_ai_compat`
//! backend, and then only to the server in `SKETCH_STT_URL`. No other
//! environment variable is read for a server address or a key.

use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use sketch_core::{SttBackendKind, VoiceConfig};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::resolve_binary;

/// Default local ONNX ASR model (`onnx-asr`).
pub const DEFAULT_ONNX_ASR_MODEL: &str = "nemo-parakeet-tdt-0.6b-v3";
/// Default local Faster-Whisper model.
pub const DEFAULT_WHISPER_MODEL: &str = "large-v3-turbo";
/// Default model name sent to the server in `SKETCH_STT_URL`.
pub const DEFAULT_REMOTE_STT_MODEL: &str = "whisper-large-v3-turbo";

/// Time to wait in one call for a worker to load its model. A model that is
/// not packaged is downloaded at its first use, which can take longer; the
/// worker then continues to load and a later call waits for it again.
const WORKER_READY_TIMEOUT: Duration = Duration::from_secs(90);
const WORKER_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const STDERR_TAIL_BYTES: usize = 4096;

const ONNX_ASR_WORKER_PY: &str = r#"
import json, sys
import onnx_asr

model_name = sys.argv[1]
model_dir = sys.argv[2] if len(sys.argv) > 2 else None
if model_dir:
    model = onnx_asr.load_model(model_name, model_dir, quantization="int8")
else:
    try:
        model = onnx_asr.load_model(model_name, quantization="int8")
    except Exception:
        model = onnx_asr.load_model(model_name)

sys.stdout.write(json.dumps({"ready": True}) + "\n")
sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    req = json.loads(raw)
    wav = req["wav"]
    lang = req.get("language")
    try:
        if lang:
            try:
                res = model.recognize(wav, language=lang)
            except TypeError:
                res = model.recognize(wav)
        else:
            res = model.recognize(wav)
        text = res if isinstance(res, str) else getattr(res, "text", str(res))
        sys.stdout.write(json.dumps({"ok": True, "text": text.strip()}) + "\n")
    except Exception as exc:
        sys.stdout.write(json.dumps({"ok": False, "error": str(exc)}) + "\n")
    sys.stdout.flush()
"#;

const FASTER_WHISPER_WORKER_PY: &str = r#"
import json, sys
from faster_whisper import WhisperModel

model_name = sys.argv[1]
model = WhisperModel(model_name, device="auto", compute_type="int8")

sys.stdout.write(json.dumps({"ready": True}) + "\n")
sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    req = json.loads(raw)
    wav = req["wav"]
    lang = req.get("language") or None
    try:
        segments, _ = model.transcribe(wav, language=lang, vad_filter=True)
        text = " ".join(s.text.strip() for s in segments).strip()
        sys.stdout.write(json.dumps({"ok": True, "text": text}) + "\n")
    except Exception as exc:
        sys.stdout.write(json.dumps({"ok": False, "error": str(exc)}) + "\n")
    sys.stdout.flush()
"#;

#[derive(Serialize)]
struct WorkerReq<'a> {
    wav: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<&'a str>,
}

#[derive(Deserialize)]
struct WorkerResp {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    text: String,
    #[serde(default)]
    error: String,
}

type StderrTail = Arc<Mutex<VecDeque<u8>>>;

struct WarmPythonWorker {
    key: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_tail: StderrTail,
    ready: bool,
    /// Part of the readiness line that an earlier call already read.
    ready_line: Vec<u8>,
}

impl WarmPythonWorker {
    fn spawn(
        key: String,
        python_bin: &Path,
        script: &str,
        model: &str,
        model_dir: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let mut child = Command::new(python_bin)
            .args(["-u", "-c", script, model])
            .args(model_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("cannot start Python ASR worker {}", python_bin.display()))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            bail!("ASR worker pipes unavailable");
        };
        Ok(Self {
            key,
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_tail: keep_stderr_tail(stderr),
            ready: false,
            ready_line: Vec::new(),
        })
    }

    /// Stops the worker and returns the end of its error output.
    async fn stop(mut self) -> String {
        let _ = self.child.kill().await;
        let tail = self.stderr_tail.lock().await;
        let (front, back) = tail.as_slices();
        let text = [front, back].concat();
        String::from_utf8_lossy(&text).trim().to_owned()
    }
}

/// Reads `stderr` to its end, so that the worker never blocks on a full pipe,
/// and keeps the last [`STDERR_TAIL_BYTES`] for error messages.
fn keep_stderr_tail(mut stderr: ChildStderr) -> StderrTail {
    let tail = StderrTail::default();
    let sink = Arc::clone(&tail);
    tokio::spawn(async move {
        let mut buf = [0_u8; 1024];
        while let Ok(n) = stderr.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let mut kept = sink.lock().await;
            kept.extend(&buf[..n]);
            let excess = kept.len().saturating_sub(STDERR_TAIL_BYTES);
            kept.drain(..excess);
        }
    });
    tail
}

/// Manages persistent warm local ASR workers and the optional remote server.
#[derive(Default)]
pub struct SttEngine {
    onnx_worker: Mutex<Option<WarmPythonWorker>>,
    whisper_worker: Mutex<Option<WarmPythonWorker>>,
}

impl SttEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn shutdown(&self) {
        if let Some(w) = self.onnx_worker.lock().await.take() {
            w.stop().await;
        }
        if let Some(w) = self.whisper_worker.lock().await.take() {
            w.stop().await;
        }
    }

    /// Transcribes `wav_bytes` with the configured backend. Returns the text and
    /// the name of the backend that produced it. `language` must come from
    /// [`validate_language`].
    pub async fn transcribe(
        &self,
        wav_bytes: &[u8],
        language: Option<&str>,
        config: &VoiceConfig,
    ) -> anyhow::Result<(String, String)> {
        let tmp = tempfile::Builder::new()
            .prefix("sketchctl-stt-")
            .tempdir()
            .context("cannot create temporary STT directory")?;
        let _ = std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700));
        let wav_path = tmp.path().join("utterance.wav");
        tokio::fs::write(&wav_path, wav_bytes)
            .await
            .context("cannot write temporary utterance WAV")?;

        // The model setting belongs to the selected backend. A model name of one
        // backend is not valid for another, so a fallback never receives it.
        let model = config
            .stt_model
            .clone()
            .or_else(|| non_empty_env("SKETCH_STT_MODEL"));
        let model = model.as_deref();

        match config.stt_backend {
            SttBackendKind::OnnxAsr => self.run_onnx_asr(&wav_path, model, language).await,
            SttBackendKind::WhisperLocal => {
                self.run_whisper_local(&wav_path, model, language).await
            }
            SttBackendKind::OpenAiCompat => {
                run_remote_stt(tmp.path(), &wav_path, model, language).await
            }
            SttBackendKind::Auto => {
                let onnx_err = match self.run_onnx_asr(&wav_path, model, language).await {
                    Ok(res) => return Ok(res),
                    Err(err) => err,
                };
                let whisper_err = match self.run_whisper_local(&wav_path, None, language).await {
                    Ok(res) => return Ok(res),
                    Err(err) => err,
                };
                bail!(
                    "no local speech-to-text backend succeeded (onnx-asr: {onnx_err:#}; whisper: {whisper_err:#}). \
                     Install `onnx-asr` (packaged by default in Nix) or `whisper-cli`"
                )
            }
        }
    }

    async fn run_onnx_asr(
        &self,
        wav_path: &Path,
        model: Option<&str>,
        language: Option<&str>,
    ) -> anyhow::Result<(String, String)> {
        let model = model.unwrap_or(DEFAULT_ONNX_ASR_MODEL);
        let py = resolve_stt_python()?;
        let model_dir = packaged_onnx_asr_model(model);
        let text = run_warm_python_worker(
            &self.onnx_worker,
            &py,
            ONNX_ASR_WORKER_PY,
            model,
            model_dir.as_deref(),
            wav_path,
            language,
        )
        .await?;
        Ok((text, format!("onnx-asr:{model}")))
    }

    /// Runs `whisper-cli` when a model file is given (`model`, or
    /// `SKETCH_WHISPER_MODEL`), and `faster-whisper` otherwise or when
    /// `whisper-cli` fails.
    async fn run_whisper_local(
        &self,
        wav_path: &Path,
        model: Option<&str>,
        language: Option<&str>,
    ) -> anyhow::Result<(String, String)> {
        let model_file = model
            .filter(|m| Path::new(m).is_file())
            .map(str::to_owned)
            .or_else(|| non_empty_env("SKETCH_WHISPER_MODEL"));
        let mut cli_error = String::new();
        if let Some(model_file) = model_file {
            let attempt = match resolve_binary("SKETCH_WHISPER_BIN", "whisper-cli") {
                Ok(bin) => run_whisper_cli(&bin, &model_file, wav_path, language).await,
                Err(err) => Err(err),
            };
            match attempt {
                Ok(text) => return Ok((text, "whisper-cli".into())),
                Err(err) => cli_error = format!("whisper-cli: {err:#}; "),
            }
        }

        let model_name = model
            .filter(|m| !Path::new(m).is_file())
            .unwrap_or(DEFAULT_WHISPER_MODEL);
        let attempt = match resolve_stt_python() {
            Ok(py) => {
                run_warm_python_worker(
                    &self.whisper_worker,
                    &py,
                    FASTER_WHISPER_WORKER_PY,
                    model_name,
                    None,
                    wav_path,
                    language,
                )
                .await
            }
            Err(err) => Err(err),
        };
        match attempt {
            Ok(text) => Ok((text, format!("faster-whisper:{model_name}"))),
            Err(err) => bail!("{cli_error}faster-whisper: {err:#}"),
        }
    }
}

/// Checks a language hint. Only a language tag such as `en` or `pt-BR` is
/// accepted, because the value goes into command lines and request fields.
pub fn validate_language(raw: Option<&str>) -> anyhow::Result<Option<String>> {
    let Some(tag) = raw.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    let mut subtags = tag.split('-');
    let primary_ok = subtags
        .next()
        .is_some_and(|p| (2..=3).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphabetic()));
    let rest_ok =
        subtags.all(|s| (1..=8).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric()));
    if !primary_ok || !rest_ok || tag.len() > 35 {
        bail!("`language` must be a language tag such as `en` or `pt-BR`");
    }
    Ok(Some(tag.to_owned()))
}

/// The directory with the files of the default `onnx-asr` model, when the
/// package contains them. Other models are downloaded by `onnx-asr`.
fn packaged_onnx_asr_model(model: &str) -> Option<PathBuf> {
    if model != DEFAULT_ONNX_ASR_MODEL {
        return None;
    }
    option_env!("SKETCH_COMPILED_ONNX_ASR_MODEL_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
}

/// Resolves the Python interpreter for `onnx-asr` / `faster-whisper`, preferring explicit
/// `SKETCH_STT_PYTHON_BIN` / `SKETCH_STT_PYTHON` overrides, then the Nix-bundled
/// `SKETCH_COMPILED_STT_PYTHON` environment (so a bare system `python3` on `PATH` does not
/// shadow the packaged `onnx-asr` runtime), and finally `python3` on `PATH`.
pub fn resolve_stt_python() -> anyhow::Result<PathBuf> {
    for var in ["SKETCH_STT_PYTHON_BIN", "SKETCH_STT_PYTHON"] {
        if let Some(raw) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let p = PathBuf::from(raw);
            if super::is_executable(&p) {
                return Ok(p);
            }
            bail!("{var}={} is not an executable file", p.display());
        }
    }
    if let Some(compiled) = option_env!("SKETCH_COMPILED_STT_PYTHON") {
        let p = PathBuf::from(compiled);
        if super::is_executable(&p) {
            return Ok(p);
        }
    }
    resolve_binary("SKETCH_STT_PYTHON_BIN", "python3")
}

async fn run_warm_python_worker(
    slot: &Mutex<Option<WarmPythonWorker>>,
    python_bin: &Path,
    script: &str,
    model: &str,
    model_dir: Option<&Path>,
    wav_path: &Path,
    language: Option<&str>,
) -> anyhow::Result<String> {
    let key = format!("{}::{model}", python_bin.display());
    let mut guard = slot.lock().await;

    // A worker for another model, or one that exited, cannot be used again.
    let reusable = match guard.as_mut() {
        Some(existing) => existing.key == key && matches!(existing.child.try_wait(), Ok(None)),
        None => false,
    };
    if !reusable && let Some(old) = guard.take() {
        old.stop().await;
    }
    let worker = match &mut *guard {
        Some(worker) => worker,
        empty => empty.insert(WarmPythonWorker::spawn(
            key, python_bin, script, model, model_dir,
        )?),
    };

    if !worker.ready {
        let read = tokio::time::timeout(
            WORKER_READY_TIMEOUT,
            worker.stdout.read_until(b'\n', &mut worker.ready_line),
        )
        .await;
        let Ok(read) = read else {
            // The worker stays in the slot and continues to load the model.
            bail!(
                "ASR model `{model}` is not loaded yet (a model that is not packaged is downloaded at its first use); try again in a moment"
            );
        };
        let announced = matches!(read, Ok(n) if n > 0)
            && serde_json::from_slice::<WorkerResp>(&worker.ready_line).is_ok_and(|r| r.ready);
        if !announced {
            let stderr = match guard.take() {
                Some(failed) => failed.stop().await,
                None => String::new(),
            };
            bail!("ASR worker failed to initialize model `{model}`: {stderr}");
        }
        worker.ready = true;
        worker.ready_line = Vec::new();
    }

    let Some(wav_str) = wav_path.to_str() else {
        bail!("utterance WAV path is not valid UTF-8");
    };
    let mut payload = serde_json::to_vec(&WorkerReq {
        wav: wav_str,
        language,
    })?;
    payload.push(b'\n');

    let mut reply_line = String::new();
    let exchange = async {
        worker.stdin.write_all(&payload).await?;
        worker.stdin.flush().await?;
        worker.stdout.read_line(&mut reply_line).await
    };
    let outcome = tokio::time::timeout(WORKER_REPLY_TIMEOUT, exchange).await;
    match outcome {
        Ok(Ok(n)) if n > 0 => {
            let resp: WorkerResp = serde_json::from_str(reply_line.trim())
                .context("invalid JSON response from ASR worker")?;
            if resp.ok {
                Ok(resp.text)
            } else {
                bail!("ASR recognition error: {}", resp.error)
            }
        }
        // No complete reply: the worker is in an unknown state, so it is not used again.
        other => {
            let stderr = match guard.take() {
                Some(failed) => failed.stop().await,
                None => String::new(),
            };
            match other {
                Err(_) => bail!("timed out awaiting transcription from ASR worker"),
                _ => bail!("ASR worker stopped during transcription: {stderr}"),
            }
        }
    }
}

async fn run_whisper_cli(
    bin: &Path,
    model_path: &str,
    wav_path: &Path,
    language: Option<&str>,
) -> anyhow::Result<String> {
    let mut cmd = Command::new(bin);
    cmd.arg("-m")
        .arg(model_path)
        .arg("-f")
        .arg(wav_path)
        .arg("-nt")
        .arg("-np")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(lang) = language {
        cmd.arg("-l").arg(lang);
    }
    let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
        .await
        .context("whisper-cli timed out")?
        .with_context(|| format!("cannot execute {}", bin.display()))?;
    if !out.status.success() {
        bail!(
            "whisper-cli exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Sends the utterance to the OpenAI-compatible transcription server that the
/// operator configured in `SKETCH_STT_URL`. The optional bearer key comes from
/// `SKETCH_STT_API_KEY` only: a key for another service is never sent here.
async fn run_remote_stt(
    work_dir: &Path,
    wav_path: &Path,
    model: Option<&str>,
    language: Option<&str>,
) -> anyhow::Result<(String, String)> {
    let url = non_empty_env("SKETCH_STT_URL").context(
        "the `open_ai_compat` backend needs `SKETCH_STT_URL` (the address of your transcription server)",
    )?;
    let curl = resolve_binary("SKETCH_CURL_BIN", "curl")?;
    let model = model.unwrap_or(DEFAULT_REMOTE_STT_MODEL);

    let mut cmd = Command::new(&curl);
    cmd.args(["-sS", "--fail-with-body", "--max-time", "35", "-X", "POST"]);

    if let Some(key) = non_empty_env("SKETCH_STT_API_KEY") {
        let hdr_file = work_dir.join("auth.hdr");
        tokio::fs::write(&hdr_file, format!("Authorization: Bearer {key}\n")).await?;
        let _ = std::fs::set_permissions(&hdr_file, std::fs::Permissions::from_mode(0o600));
        cmd.arg("-H").arg(format!("@{}", hdr_file.display()));
    }

    let Some(wav_str) = wav_path.to_str() else {
        bail!("WAV path is not valid UTF-8");
    };
    // `-F` reads a file for a value that starts with `@` or `<`, so only the
    // audio file uses it. Text fields use `--form-string`, which sends the value as it is.
    let quoted_wav = wav_str.replace('\\', "\\\\").replace('"', "\\\"");
    cmd.arg("-F")
        .arg(format!("file=@\"{quoted_wav}\";type=audio/wav"))
        .arg("--form-string")
        .arg(format!("model={model}"))
        .arg("--form-string")
        .arg("response_format=json");
    if let Some(lang) = language {
        cmd.arg("--form-string").arg(format!("language={lang}"));
    }
    cmd.arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let out = cmd
        .output()
        .await
        .with_context(|| format!("cannot execute {}", curl.display()))?;
    if !out.status.success() {
        bail!(
            "STT request to `SKETCH_STT_URL` failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    let text = parse_openai_stt_json(&out.stdout)?;
    Ok((text, format!("openai-compat:{model}")))
}

pub fn parse_openai_stt_json(body: &[u8]) -> anyhow::Result<String> {
    let val: serde_json::Value =
        serde_json::from_slice(body).context("invalid JSON from OpenAI-compatible STT endpoint")?;
    if let Some(text) = val.get("text").and_then(|v| v.as_str()) {
        return Ok(text.trim().to_owned());
    }
    bail!("STT response JSON did not include a `text` string field")
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_transcription_payload() -> anyhow::Result<()> {
        let oa = br#"{"text": "  open nested workspace please  "}"#;
        assert_eq!(parse_openai_stt_json(oa)?, "open nested workspace please");
        Ok(())
    }

    #[test]
    fn language_hint_accepts_only_language_tags() -> anyhow::Result<()> {
        assert_eq!(validate_language(None)?, None);
        assert_eq!(validate_language(Some("  "))?, None);
        assert_eq!(validate_language(Some(" en "))?.as_deref(), Some("en"));
        assert_eq!(validate_language(Some("pt-BR"))?.as_deref(), Some("pt-BR"));
        for bad in [
            "</etc/passwd",
            "@/home/user/.ssh/id_ed25519",
            "en;type=x",
            "e",
            "en-",
        ] {
            assert!(validate_language(Some(bad)).is_err(), "{bad}");
        }
        Ok(())
    }
}
