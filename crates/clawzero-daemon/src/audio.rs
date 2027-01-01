use std::f64::consts::PI;
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use clawzero_common::config::DEFAULT_PIPEWIRE_RUNTIME_DIR;
use clawzero_common::ipc::NotificationPriority;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::task::JoinHandle;

/// Maximum WAV buffer size (1 MiB) for both `audio.record` and `audio.play`.
pub const MAX_AUDIO_WAV_BYTES: usize = 1024 * 1024;

/// Maximum WAV buffer size (10 MiB) for spoken TTS playback.
pub const MAX_TTS_WAV_BYTES: usize = 10 * 1024 * 1024;

/// Minimum Push-to-Talk recording duration (shorter taps are discarded silently).
pub const PTT_MIN_DURATION_MS: u64 = 350;

/// Default capture duration in milliseconds for `audio.record`.
pub const DEFAULT_RECORD_DURATION_MS: u64 = 3_000;

/// Minimum allowed capture duration in milliseconds.
pub const MIN_RECORD_DURATION_MS: u64 = 500;

/// Maximum allowed capture duration in milliseconds.
pub const MAX_RECORD_DURATION_MS: u64 = 15_000;

/// Default sample rate in Hz for `audio.record` and synthesized tones.
pub const DEFAULT_AUDIO_SAMPLE_RATE: u32 = 16_000;

/// Hard timeout for `audio.play` ALSA playback subprocesses.
pub const AUDIO_PLAY_TIMEOUT: Duration = Duration::from_secs(20);

/// Leading silence prepended to synthesized tones so the ES8389 speaker amp wakes up cleanly.
pub const TONE_LEADING_SILENCE_MS: u32 = 500;

/// Trailing silence appended to synthesized tones so the final note is not clipped on close.
pub const TONE_TRAILING_SILENCE_MS: u32 = 200;

/// Retry interval when ALSA reports `Device or resource busy` (e.g., PipeWire idle-suspend window).
pub const ALSA_BUSY_RETRY_INTERVAL: Duration = Duration::from_millis(750);

/// Maximum total retry window for transient ALSA busy errors (10s covers back-to-back PipeWire idle-suspend holds).
pub const ALSA_BUSY_RETRY_BUDGET: Duration = Duration::from_secs(10);

/// Environment variable to force mock ALSA/PipeWire capture/playback in tests (`1` / `true`).
pub const AUDIO_MOCK_ENV: &str = "CLAWZERO_AUDIO_MOCK";

/// Environment variable overriding the PipeWire runtime directory for `pw-play`/`pw-record`.
pub const PIPEWIRE_RUNTIME_DIR_ENV: &str = "PIPEWIRE_RUNTIME_DIR";

/// Resolve the PipeWire runtime directory (`PIPEWIRE_RUNTIME_DIR` env var if non-empty,
/// else config `pipewire_runtime_dir`, else `/run/pipewire-shared`).
pub fn resolve_pipewire_runtime_dir(configured: &str) -> String {
    if let Ok(env_dir) = std::env::var(PIPEWIRE_RUNTIME_DIR_ENV) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        DEFAULT_PIPEWIRE_RUNTIME_DIR.to_string()
    }
}

/// Check dynamically whether `<runtime_dir>/pipewire-0` exists.
pub fn pipewire_socket_available(runtime_dir: &Path) -> bool {
    let sock = runtime_dir.join("pipewire-0");
    std::fs::metadata(&sock).is_ok()
}

/// Detect whether `pw-play`/`pw-record` stderr indicates a PipeWire daemon connection error
/// that should trigger automatic fallback to ALSA.
pub fn is_pipewire_connect_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("connection refused")
        || lower.contains("host is down")
        || lower.contains("no such file")
        || lower.contains("can't connect")
        || lower.contains("cannot connect")
        || lower.contains("failed to connect")
        || lower.contains("unable to connect")
        || lower.contains("connect failed")
        || lower.contains("broken pipe")
}

#[cfg(target_os = "linux")]
fn binary_available(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let is_exec = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    };
    if is_exec(&Path::new("/usr/bin").join(name)) {
        return true;
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if is_exec(&dir.join(name)) {
                return true;
            }
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn pipewire_ready(runtime_dir: &str, bin: &str) -> bool {
    pipewire_socket_available(Path::new(runtime_dir)) && binary_available(bin)
}

/// Compute DC-removed AC RMS of a 16-bit PCM channel slice.
fn compute_ac_rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let n = samples.len() as f64;
    let mean = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / n;
    let sq_sum = samples
        .iter()
        .map(|&s| {
            let ac = f64::from(s) - mean;
            ac * ac
        })
        .sum::<f64>();
    (sq_sum / n).sqrt()
}

/// Split interleaved stereo (`L/R`) 16-bit PCM into `ch0` and `ch1`, compute each channel's
/// DC-removed AC RMS, and return the stronger active mono channel plus its index (`0` or `1`).
///
/// Safely ignores any odd trailing sample. Prevents 6 dB attenuation when one mic channel is silent.
pub fn extract_active_mono_channel(interleaved_stereo: &[i16]) -> (Vec<i16>, usize) {
    let pair_count = interleaved_stereo.len() / 2;
    let mut ch0 = Vec::with_capacity(pair_count);
    let mut ch1 = Vec::with_capacity(pair_count);
    for pair in interleaved_stereo.as_chunks::<2>().0 {
        ch0.push(pair[0]);
        ch1.push(pair[1]);
    }
    let rms0 = compute_ac_rms(&ch0);
    let rms1 = compute_ac_rms(&ch1);
    if rms1 > rms0 {
        (ch1, 1)
    } else {
        (ch0, 0)
    }
}

/// Active capture backend identifier used for a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackend {
    PipeWire,
    Alsa,
}

impl CaptureBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PipeWire => "pw",
            Self::Alsa => "alsa",
        }
    }
}

/// Shared ALSA hardware lock preventing concurrent `arecord`/`aplay` collisions on ES8389Audio.
#[derive(Debug, Clone, Default)]
pub struct AudioEngine {
    lock: Arc<Mutex<()>>,
}

impl AudioEngine {
    pub fn new() -> Self {
        Self {
            lock: Arc::new(Mutex::new(())),
        }
    }

    /// Record a bounded mono 16-bit PCM WAV clip (PipeWire-first with ALSA fallback).
    pub async fn record(
        &self,
        device: &str,
        pw_runtime_dir: &str,
        params_json: Option<&str>,
    ) -> Result<AudioRecordPayload, AudioError> {
        let opts = parse_record_params(params_json)?;
        let Ok(_guard) = self.lock.try_lock() else {
            return Err(AudioError::Unavailable("Microphone busy".to_string()));
        };

        let max_pcm_bytes = MAX_AUDIO_WAV_BYTES.saturating_sub(44) & !1;
        let requested_pcm_bytes =
            ((opts.sample_rate as u64 * 2 * opts.duration_ms) / 1000) as usize & !1;
        let target_pcm_bytes = requested_pcm_bytes.min(max_pcm_bytes);

        let raw_pcm = capture_raw_pcm(
            device,
            pw_runtime_dir,
            opts.sample_rate,
            opts.duration_ms,
            target_pcm_bytes,
        )
        .await?;

        let trimmed_len = raw_pcm.len().min(target_pcm_bytes) & !1;
        let pcm_slice = &raw_pcm[..trimmed_len];
        let wav_bytes = build_wav_pcm16_mono(pcm_slice, opts.sample_rate);
        if wav_bytes.len() > MAX_AUDIO_WAV_BYTES {
            return Err(AudioError::PayloadTooLarge(format!(
                "recorded WAV ({} bytes) exceeds {} byte limit",
                wav_bytes.len(),
                MAX_AUDIO_WAV_BYTES
            )));
        }

        let actual_duration_ms = if opts.sample_rate > 0 {
            ((pcm_slice.len() as u64) * 1000) / (u64::from(opts.sample_rate) * 2)
        } else {
            0
        };
        let size_bytes = wav_bytes.len();
        let base64 = STANDARD.encode(&wav_bytes);

        Ok(AudioRecordPayload {
            format: "wav".to_string(),
            sample_rate: opts.sample_rate,
            channels: 1,
            bits_per_sample: 16,
            duration_ms: actual_duration_ms,
            size_bytes,
            base64,
        })
    }

    /// Play either a synthesized built-in tone or a validated base64 WAV clip (PipeWire-first with ALSA fallback).
    pub async fn play(
        &self,
        device: &str,
        pw_runtime_dir: &str,
        params_json: Option<&str>,
    ) -> Result<AudioPlayPayload, AudioError> {
        let parsed = parse_play_params(params_json)?;
        let _guard = self.lock.lock().await;

        match parsed {
            ParsedPlayInput::Tone(tone) => {
                let pcm = synthesize_tone_pcm16(tone);
                let duration_ms =
                    ((pcm.len() as u64) * 1000) / (u64::from(DEFAULT_AUDIO_SAMPLE_RATE) * 2);
                play_raw_pcm_16k_mono(device, pw_runtime_dir, &pcm, AUDIO_PLAY_TIMEOUT).await?;
                Ok(AudioPlayPayload {
                    played: true,
                    mode: "tone".to_string(),
                    duration_ms,
                })
            }
            ParsedPlayInput::Wav { bytes, duration_ms } => {
                play_wav_bytes(device, pw_runtime_dir, &bytes, AUDIO_PLAY_TIMEOUT).await?;
                Ok(AudioPlayPayload {
                    played: true,
                    mode: "wav".to_string(),
                    duration_ms,
                })
            }
        }
    }

    /// Attempt to play a notification chime without blocking or queueing behind active ClawZero audio I/O.
    ///
    /// Returns `Ok(true)` if played, `Ok(false)` if skipped because ClawZero audio is currently busy,
    /// or `Err(AudioError)` if playback failed.
    pub async fn try_play_chime_nonblocking(
        &self,
        device: &str,
        pw_runtime_dir: &str,
        tone: BuiltInTone,
    ) -> Result<bool, AudioError> {
        let Ok(_guard) = self.lock.try_lock() else {
            return Ok(false);
        };
        let pcm = synthesize_tone_pcm16(tone);
        play_raw_pcm_16k_mono(device, pw_runtime_dir, &pcm, Duration::from_secs(6)).await?;
        Ok(true)
    }

    /// Play a subtle, brief end-tick after PTT capture closes (non-blocking).
    pub async fn try_play_end_tick_nonblocking(
        &self,
        device: &str,
        pw_runtime_dir: &str,
    ) -> Result<bool, AudioError> {
        let Ok(_guard) = self.lock.try_lock() else {
            return Ok(false);
        };
        let mut pcm = Vec::new();
        append_silence(&mut pcm, 120);
        append_sine_segment(&mut pcm, 740.0, 65, 0.30);
        append_silence(&mut pcm, 80);
        play_raw_pcm_16k_mono(device, pw_runtime_dir, &pcm, Duration::from_secs(4)).await?;
        Ok(true)
    }

    /// Start an interruptible Push-to-Talk microphone capture at 16 kHz 16-bit PCM
    /// (PipeWire-first stereo with active-channel extraction, falling back to ALSA mono).
    ///
    /// Shares the audio mutex with `audio.record` so concurrent mic access fails gracefully
    /// with `"Microphone busy"`.
    pub fn try_start_ptt(
        &self,
        device: &str,
        pw_runtime_dir: &str,
        max_secs: u32,
    ) -> Result<PttCaptureHandle, AudioError> {
        let guard = self
            .lock
            .clone()
            .try_lock_owned()
            .map_err(|_| AudioError::Unavailable("Microphone busy".to_string()))?;

        let max_secs = max_secs.clamp(5, 60);
        let max_mono_pcm_bytes = (max_secs as usize) * (DEFAULT_AUDIO_SAMPLE_RATE as usize) * 2;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let finished_flag = Arc::new(AtomicBool::new(false));
        let started_at = Instant::now();

        let task_stop = Arc::clone(&stop_flag);
        let task_finished = Arc::clone(&finished_flag);
        let dev = device.to_string();
        let pw_dir = resolve_pipewire_runtime_dir(pw_runtime_dir);

        let task = tokio::spawn(async move {
            let res =
                capture_ptt_pcm_stream(&dev, &pw_dir, max_secs, max_mono_pcm_bytes, task_stop)
                    .await;
            task_finished.store(true, Ordering::SeqCst);
            res
        });

        Ok(PttCaptureHandle {
            started_at,
            stop_flag,
            finished_flag,
            task,
            _guard: guard,
        })
    }

    /// Play an arbitrary validated 16-bit PCM WAV buffer (PipeWire-first with ALSA fallback)
    /// with optional leading silence pad and immediate barge-in cancellation.
    pub async fn play_wav_interruptible(
        &self,
        device: &str,
        pw_runtime_dir: &str,
        wav: &[u8],
        lead_in_ms: u32,
        cancel: Arc<AtomicBool>,
    ) -> Result<u64, AudioError> {
        let padded = prepend_wav_lead_in_silence(wav, lead_in_ms)?;
        let parsed = parse_wav_pcm16(&padded, MAX_TTS_WAV_BYTES)?;
        if cancel.load(Ordering::Relaxed) {
            return Ok(0);
        }
        let _guard = self.lock.lock().await;
        if cancel.load(Ordering::Relaxed) {
            return Ok(0);
        }
        let pcm = &padded[parsed.pcm_offset..parsed.pcm_offset + parsed.pcm_len];
        let resolved_pw = resolve_pipewire_runtime_dir(pw_runtime_dir);
        play_pcm_interruptible(
            device,
            &resolved_pw,
            pcm,
            parsed.sample_rate,
            parsed.channels,
            cancel,
        )
        .await?;
        Ok(parsed.duration_ms)
    }
}

/// Summary metrics emitted by [`condition_ptt_pcm_with_report`] for diagnostic logging.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PttConditionReport {
    pub backend: &'static str,
    pub channel: usize,
    pub trimmed_start_samples: usize,
    pub trimmed_end_samples: usize,
    pub rms_ref: f64,
    pub peak_before: u16,
    pub peak_after: u16,
    pub gain: f64,
}

/// Active Push-to-Talk microphone capture handle holding the audio lock until stopped or cancelled.
pub struct PttCaptureHandle {
    started_at: Instant,
    stop_flag: Arc<AtomicBool>,
    finished_flag: Arc<AtomicBool>,
    task: JoinHandle<Result<(Vec<u8>, CaptureBackend), AudioError>>,
    _guard: OwnedMutexGuard<()>,
}

impl fmt::Debug for PttCaptureHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PttCaptureHandle")
            .field("elapsed_ms", &self.elapsed_ms())
            .field("finished", &self.is_finished())
            .finish()
    }
}

impl PttCaptureHandle {
    /// Elapsed recording duration in milliseconds.
    pub fn elapsed_ms(&self) -> u32 {
        self.started_at
            .elapsed()
            .as_millis()
            .min(u128::from(u32::MAX)) as u32
    }

    /// Returns `true` if capture already terminated (e.g., hit `ptt_max_secs`).
    pub fn is_finished(&self) -> bool {
        self.finished_flag.load(Ordering::SeqCst)
    }

    /// Stop capture gracefully, condition the PCM (trim ES8389 startup pop & Space release click,
    /// DC removal, 10 ms edge fades, click-immune speech-envelope normalization + soft limiter),
    /// and return `(wav_bytes, elapsed_ms, report)`.
    pub async fn stop(
        self,
        trim_start_ms: u32,
        trim_end_ms: u32,
    ) -> Result<(Vec<u8>, u64, PttConditionReport), AudioError> {
        let elapsed_ms = self.started_at.elapsed().as_millis() as u64;
        self.stop_flag.store(true, Ordering::SeqCst);
        let (pcm, backend) = self
            .task
            .await
            .map_err(|e| AudioError::Unavailable(format!("PTT capture task failed: {e}")))??;
        drop(self._guard);

        let raw_samples: Vec<i16> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| i16::from_le_bytes(c))
            .collect();
        let (mono_samples, channel) = match backend {
            CaptureBackend::PipeWire => extract_active_mono_channel(&raw_samples),
            CaptureBackend::Alsa => (raw_samples, 0),
        };
        let (conditioned, mut report) = condition_ptt_pcm_with_report(
            &mono_samples,
            DEFAULT_AUDIO_SAMPLE_RATE,
            trim_start_ms,
            trim_end_ms,
        );
        report.backend = backend.as_str();
        report.channel = channel;
        let mut conditioned_bytes = Vec::with_capacity(conditioned.len() * 2);
        for s in conditioned {
            conditioned_bytes.extend_from_slice(&s.to_le_bytes());
        }
        let wav = build_wav_pcm16_mono(&conditioned_bytes, DEFAULT_AUDIO_SAMPLE_RATE);
        Ok((wav, elapsed_ms, report))
    }

    /// Cancel capture immediately and discard recorded audio.
    pub async fn cancel(self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = self.task.await;
        drop(self._guard);
    }
}

/// Built-in pure-Rust synthesized speaker tones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltInTone {
    Chime,
    Alert,
    Beep,
}

impl BuiltInTone {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chime" => Some(Self::Chime),
            "alert" => Some(Self::Alert),
            "beep" => Some(Self::Beep),
            _ => None,
        }
    }
}

/// Determine whether an incoming `system.notify` notification should play a chime and which tone.
pub fn select_notification_chime(
    speaker_enabled: bool,
    chime_enabled: bool,
    priority: NotificationPriority,
) -> Option<BuiltInTone> {
    if !speaker_enabled || !chime_enabled {
        return None;
    }
    match priority {
        NotificationPriority::Passive => None,
        NotificationPriority::Active => Some(BuiltInTone::Chime),
        NotificationPriority::TimeSensitive => Some(BuiltInTone::Alert),
    }
}

/// Incoming `audio.record` JSON params.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioRecordParams {
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub sample_rate: Option<u32>,
    #[serde(default)]
    pub format: Option<String>,
}

/// Validated, clamped `audio.record` options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRecordOptions {
    pub duration_ms: u64,
    pub sample_rate: u32,
}

/// Outgoing `audio.record` result payload (base64 redacted in `Debug`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioRecordPayload {
    pub format: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub duration_ms: u64,
    pub size_bytes: usize,
    pub base64: String,
}

impl fmt::Debug for AudioRecordPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioRecordPayload")
            .field("format", &self.format)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("bits_per_sample", &self.bits_per_sample)
            .field("duration_ms", &self.duration_ms)
            .field("size_bytes", &self.size_bytes)
            .field("base64", &"[REDACTED]")
            .finish()
    }
}

/// Incoming `audio.play` JSON params (base64 redacted in `Debug`).
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPlayParams {
    #[serde(default)]
    pub tone: Option<String>,
    #[serde(default)]
    pub base64: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
}

impl fmt::Debug for AudioPlayParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioPlayParams")
            .field("tone", &self.tone)
            .field("base64", &self.base64.as_ref().map(|_| "[REDACTED]"))
            .field("format", &self.format)
            .finish()
    }
}

/// Validated `audio.play` input variant.
#[derive(Clone, PartialEq, Eq)]
pub enum ParsedPlayInput {
    Tone(BuiltInTone),
    Wav { bytes: Vec<u8>, duration_ms: u64 },
}

/// Outgoing `audio.play` result payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPlayPayload {
    pub played: bool,
    pub mode: String,
    pub duration_ms: u64,
}

/// Structured audio operation error mapped into `node.invoke.result.error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    InvalidParams(String),
    PayloadTooLarge(String),
    Timeout(String),
    Unavailable(String),
}

impl AudioError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidParams(_) => "INVALID_PARAMS",
            Self::PayloadTooLarge(_) => "PAYLOAD_TOO_LARGE",
            Self::Timeout(_) => "TIMEOUT",
            Self::Unavailable(_) => "UNAVAILABLE",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::InvalidParams(m)
            | Self::PayloadTooLarge(m)
            | Self::Timeout(m)
            | Self::Unavailable(m) => m,
        }
    }
}

/// Parse and clamp `audio.record` params.
pub fn parse_record_params(params_json: Option<&str>) -> Result<ResolvedRecordOptions, AudioError> {
    let parsed: AudioRecordParams = match params_json {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|e| AudioError::InvalidParams(format!("invalid audio.record params: {e}")))?,
        _ => AudioRecordParams::default(),
    };

    if let Some(ref fmt) = parsed.format {
        let lower = fmt.trim().to_ascii_lowercase();
        if !lower.is_empty() && lower != "wav" {
            return Err(AudioError::InvalidParams(format!(
                "unsupported audio.record format '{fmt}'; only 'wav' is supported"
            )));
        }
    }

    let sample_rate = parsed.sample_rate.unwrap_or(DEFAULT_AUDIO_SAMPLE_RATE);
    if sample_rate != 8_000 && sample_rate != 16_000 {
        return Err(AudioError::InvalidParams(format!(
            "unsupported sampleRate {sample_rate}; allowed values are 8000 or 16000"
        )));
    }

    let duration_ms = parsed
        .duration_ms
        .unwrap_or(DEFAULT_RECORD_DURATION_MS)
        .clamp(MIN_RECORD_DURATION_MS, MAX_RECORD_DURATION_MS);

    Ok(ResolvedRecordOptions {
        duration_ms,
        sample_rate,
    })
}

/// Parse and validate `audio.play` params (mutually exclusive `tone` vs `base64` WAV).
pub fn parse_play_params(params_json: Option<&str>) -> Result<ParsedPlayInput, AudioError> {
    let raw = params_json
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AudioError::InvalidParams("audio.play requires either 'tone' or 'base64'".to_string())
        })?;

    let parsed: AudioPlayParams = serde_json::from_str(raw)
        .map_err(|e| AudioError::InvalidParams(format!("invalid audio.play params: {e}")))?;

    let tone_opt = parsed
        .tone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let b64_opt = parsed
        .base64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (tone_opt, b64_opt) {
        (Some(_), Some(_)) => Err(AudioError::InvalidParams(
            "audio.play 'tone' and 'base64' are mutually exclusive".to_string(),
        )),
        (None, None) => Err(AudioError::InvalidParams(
            "audio.play requires either 'tone' or 'base64'".to_string(),
        )),
        (Some(tone_str), None) => {
            let tone = BuiltInTone::parse(tone_str).ok_or_else(|| {
                AudioError::InvalidParams(format!(
                    "unsupported tone '{tone_str}'; expected 'chime', 'alert', or 'beep'"
                ))
            })?;
            Ok(ParsedPlayInput::Tone(tone))
        }
        (None, Some(b64)) => {
            if let Some(ref fmt) = parsed.format {
                let lower = fmt.trim().to_ascii_lowercase();
                if !lower.is_empty() && lower != "wav" {
                    return Err(AudioError::InvalidParams(format!(
                        "unsupported audio.play format '{fmt}'; only 'wav' is supported"
                    )));
                }
            }
            let max_b64_len = (MAX_AUDIO_WAV_BYTES / 3 + 2) * 4;
            if b64.len() > max_b64_len {
                return Err(AudioError::PayloadTooLarge(format!(
                    "audio.play base64 payload exceeds {} byte decoded limit",
                    MAX_AUDIO_WAV_BYTES
                )));
            }
            let decoded = STANDARD.decode(b64).map_err(|_| {
                AudioError::InvalidParams("invalid base64 audio payload".to_string())
            })?;
            let duration_ms = validate_wav_bytes(&decoded)?;
            Ok(ParsedPlayInput::Wav {
                bytes: decoded,
                duration_ms,
            })
        }
    }
}

/// Prepend a valid 44-byte RIFF/WAVE header to 16-bit little-endian PCM bytes (`channels` = 1 or 2).
pub fn build_wav_pcm16(pcm_bytes: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let block_align: u16 = channels.saturating_mul(2);
    let align_usize = usize::from(block_align).max(2);
    let data_len = ((pcm_bytes.len() / align_usize) * align_usize) as u32;
    let riff_size = 36u32.saturating_add(data_len);
    let bits_per_sample: u16 = 16;
    let byte_rate: u32 = sample_rate.saturating_mul(u32::from(block_align));

    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = PCM (1)
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&pcm_bytes[..data_len as usize]);
    out
}

/// Prepend a valid 44-byte RIFF/WAVE header to mono 16-bit little-endian PCM bytes.
pub fn build_wav_pcm16_mono(pcm_bytes: &[u8], sample_rate: u32) -> Vec<u8> {
    build_wav_pcm16(pcm_bytes, sample_rate, 1)
}

/// Prepend `lead_in_ms` milliseconds of zero-filled PCM silence to a validated 16-bit PCM WAV,
/// matching its sample rate and channel count and updating RIFF/data chunk sizes accurately.
pub fn prepend_wav_lead_in_silence(wav: &[u8], lead_in_ms: u32) -> Result<Vec<u8>, AudioError> {
    let parsed = parse_wav_pcm16(wav, MAX_TTS_WAV_BYTES)?;
    let pcm = &wav[parsed.pcm_offset..parsed.pcm_offset + parsed.pcm_len];
    let lead_frames = (u64::from(parsed.sample_rate) * u64::from(lead_in_ms)) / 1000;
    let lead_bytes = (lead_frames as usize)
        .saturating_mul(usize::from(parsed.channels))
        .saturating_mul(2);
    let total_pcm = lead_bytes.saturating_add(pcm.len());
    if total_pcm.saturating_add(44) > MAX_TTS_WAV_BYTES {
        return Err(AudioError::PayloadTooLarge(format!(
            "padded WAV ({} bytes) exceeds {} byte limit",
            total_pcm.saturating_add(44),
            MAX_TTS_WAV_BYTES
        )));
    }
    let mut padded_pcm = vec![0u8; total_pcm];
    padded_pcm[lead_bytes..].copy_from_slice(pcm);
    Ok(build_wav_pcm16(
        &padded_pcm,
        parsed.sample_rate,
        parsed.channels,
    ))
}

/// C1-continuous soft knee limiter above `26000.0` so stray clicks/plosives never wrap or clip.
pub fn soft_limit_i16(x: f64) -> i16 {
    let abs_x = x.abs();
    let limited = if abs_x <= 26_000.0 {
        abs_x
    } else {
        let excess = abs_x - 26_000.0;
        26_000.0 + 6_000.0 * (excess / (excess + 6_000.0))
    };
    let signed = if x < 0.0 { -limited } else { limited };
    signed
        .round()
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// Condition captured 16-bit mono PTT PCM for ES8389 hardware:
/// 1. Trim `trim_start_ms` startup pop and `trim_end_ms` Space-release click (keeping >= 350 ms).
/// 2. Remove DC offset (subtract mean).
/// 3. Apply smooth 10 ms linear fade-in and fade-out.
/// 4. Click-immune speech-envelope normalization (20 ms frame RMS, 95th percentile excluding the
///    3 loudest frames when `n >= 8`, silence guard `rms_ref >= 15.0`, target `3200.0`,
///    gain `1.0..=64.0`) followed by a C1-continuous soft limiter above `26000.0`.
pub fn condition_ptt_pcm(
    samples: &[i16],
    sample_rate: u32,
    trim_start_ms: u32,
    trim_end_ms: u32,
) -> Vec<i16> {
    condition_ptt_pcm_with_report(samples, sample_rate, trim_start_ms, trim_end_ms).0
}

/// Same as [`condition_ptt_pcm`], also returning [`PttConditionReport`] metrics for logging.
pub fn condition_ptt_pcm_with_report(
    samples: &[i16],
    sample_rate: u32,
    trim_start_ms: u32,
    trim_end_ms: u32,
) -> (Vec<i16>, PttConditionReport) {
    if samples.is_empty() {
        return (
            Vec::new(),
            PttConditionReport {
                backend: "alsa",
                channel: 0,
                trimmed_start_samples: 0,
                trimmed_end_samples: 0,
                rms_ref: 0.0,
                peak_before: 0,
                peak_after: 0,
                gain: 1.0,
            },
        );
    }

    // 1. Trim start & end transients while always keeping at least 350 ms of audio intact.
    //    If shorter, skip end trim first, then start trim as needed.
    let req_start = ((u64::from(sample_rate) * u64::from(trim_start_ms)) / 1000) as usize;
    let req_end = ((u64::from(sample_rate) * u64::from(trim_end_ms)) / 1000) as usize;
    let min_keep = ((u64::from(sample_rate) * 350) / 1000) as usize;

    let (trimmed_start_samples, trimmed_end_samples) =
        if samples.len() >= req_start.saturating_add(req_end).saturating_add(min_keep) {
            (req_start, req_end)
        } else if samples.len() >= req_start.saturating_add(min_keep) {
            (req_start, 0)
        } else {
            (0, 0)
        };

    let slice = &samples[trimmed_start_samples..samples.len() - trimmed_end_samples];

    // 2. DC offset removal.
    let sum: f64 = slice.iter().map(|&s| f64::from(s)).sum();
    let mean = sum / (slice.len() as f64);
    let mut out: Vec<i16> = slice
        .iter()
        .map(|&s| {
            (f64::from(s) - mean)
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
        })
        .collect();

    // 3. 10 ms linear fade-in at start and 10 ms linear fade-out at end.
    let fade_samples = (((u64::from(sample_rate) * 10) / 1000) as usize).min(out.len() / 2);
    if fade_samples > 0 {
        for (i, sample) in out.iter_mut().take(fade_samples).enumerate() {
            let scale = (i as f64) / (fade_samples as f64);
            *sample = (f64::from(*sample) * scale)
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        }
        let len = out.len();
        for i in 0..fade_samples {
            let scale = (i as f64) / (fade_samples as f64);
            let idx = len - 1 - i;
            out[idx] = (f64::from(out[idx]) * scale)
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        }
    }

    let peak_before = out.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);

    // 4. Click-immune speech-envelope normalization (20 ms frames).
    let frame_len = ((sample_rate / 50) as usize).max(1);
    let mut frame_rms: Vec<f64> = out
        .chunks(frame_len)
        .filter(|chunk| chunk.len() >= frame_len / 2)
        .map(|chunk| {
            let sq_sum: f64 = chunk
                .iter()
                .map(|&s| {
                    let v = f64::from(s);
                    v * v
                })
                .sum();
            (sq_sum / (chunk.len() as f64)).sqrt()
        })
        .collect();

    frame_rms.sort_by(|a, b| a.total_cmp(b));
    let rms_ref = if frame_rms.is_empty() {
        0.0
    } else if frame_rms.len() >= 8 {
        let n = frame_rms.len();
        let idx = (((n - 1) * 95) / 100).min(n - 4);
        frame_rms[idx]
    } else {
        frame_rms[frame_rms.len() / 2]
    };

    let gain = if rms_ref >= 15.0 {
        (3_200.0 / rms_ref).clamp(1.0, 64.0)
    } else {
        1.0
    };

    if gain > 1.0 {
        for sample in &mut out {
            *sample = soft_limit_i16(f64::from(*sample) * gain);
        }
    }

    let peak_after = out.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);
    (
        out,
        PttConditionReport {
            backend: "alsa",
            channel: 0,
            trimmed_start_samples,
            trimmed_end_samples,
            rms_ref,
            peak_before,
            peak_after,
            gain,
        },
    )
}

/// Parsed 16-bit PCM RIFF/WAVE header metadata and data slice bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedWav {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub duration_ms: u64,
    pub pcm_offset: usize,
    pub pcm_len: usize,
}

/// Parse a RIFF/WAVE 16-bit PCM buffer, skipping auxiliary chunks (`LIST`, `JUNK`, `FACT`, etc.).
///
/// Rejects non-WAV payloads and non-PCM audio formats (`audioFormat != 1`) cleanly.
pub fn parse_wav_pcm16(bytes: &[u8], max_bytes: usize) -> Result<ParsedWav, AudioError> {
    if bytes.len() > max_bytes {
        return Err(AudioError::PayloadTooLarge(format!(
            "WAV payload ({} bytes) exceeds {} byte limit",
            bytes.len(),
            max_bytes
        )));
    }
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(AudioError::InvalidParams(
            "invalid WAV header: missing RIFF/WAVE magic".to_string(),
        ));
    }

    let mut offset = 12usize;
    let mut fmt_info: Option<(u32, u16, u16, u32)> = None;
    let mut data_bounds: Option<(usize, usize)> = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]);
        let chunk_data_start = offset + 8;

        if chunk_id == b"fmt " {
            if chunk_size < 16 || chunk_data_start + 16 > bytes.len() {
                return Err(AudioError::InvalidParams(
                    "invalid WAV fmt chunk".to_string(),
                ));
            }
            let audio_format =
                u16::from_le_bytes([bytes[chunk_data_start], bytes[chunk_data_start + 1]]);
            let channels =
                u16::from_le_bytes([bytes[chunk_data_start + 2], bytes[chunk_data_start + 3]]);
            let sample_rate = u32::from_le_bytes([
                bytes[chunk_data_start + 4],
                bytes[chunk_data_start + 5],
                bytes[chunk_data_start + 6],
                bytes[chunk_data_start + 7],
            ]);
            let br = u32::from_le_bytes([
                bytes[chunk_data_start + 8],
                bytes[chunk_data_start + 9],
                bytes[chunk_data_start + 10],
                bytes[chunk_data_start + 11],
            ]);
            let bits_per_sample =
                u16::from_le_bytes([bytes[chunk_data_start + 14], bytes[chunk_data_start + 15]]);
            if audio_format != 1 {
                return Err(AudioError::InvalidParams(format!(
                    "unsupported WAV audioFormat {audio_format}; only uncompressed PCM (1) is supported"
                )));
            }
            if channels == 0 || channels > 2 || sample_rate == 0 || br == 0 || bits_per_sample != 16
            {
                return Err(AudioError::InvalidParams(
                    "invalid WAV fmt parameters (expected 16-bit mono/stereo PCM)".to_string(),
                ));
            }
            fmt_info = Some((sample_rate, channels, bits_per_sample, br));
        } else if chunk_id == b"data" {
            let available = bytes.len().saturating_sub(chunk_data_start);
            let len = (chunk_size as usize).min(available);
            data_bounds = Some((chunk_data_start, len));
            if fmt_info.is_some() {
                break;
            }
        }

        // RIFF chunks are word-aligned (padded to even size).
        let padded = (chunk_size as usize).saturating_add(chunk_size as usize & 1);
        offset = match chunk_data_start.checked_add(padded) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }

    let (sample_rate, channels, bits_per_sample, br) = fmt_info.ok_or_else(|| {
        AudioError::InvalidParams("invalid WAV file: missing fmt chunk".to_string())
    })?;
    let (pcm_offset, pcm_len) = data_bounds.ok_or_else(|| {
        AudioError::InvalidParams("invalid WAV file: missing data chunk".to_string())
    })?;

    let duration_ms = (pcm_len as u64 * 1000) / u64::from(br);
    Ok(ParsedWav {
        sample_rate,
        channels,
        bits_per_sample,
        duration_ms,
        pcm_offset,
        pcm_len,
    })
}

/// Validate a RIFF/WAVE byte buffer (max 1 MiB) and return its approximate duration in milliseconds.
pub fn validate_wav_bytes(bytes: &[u8]) -> Result<u64, AudioError> {
    parse_wav_pcm16(bytes, MAX_AUDIO_WAV_BYTES).map(|w| w.duration_ms)
}

/// Synthesize a pure-Rust 16 kHz S16_LE mono PCM tone with ES8389 wake-up padding
/// (500 ms leading silence, 200 ms trailing silence) and 10 ms fade-in/fade-out envelopes.
pub fn synthesize_tone_pcm16(tone: BuiltInTone) -> Vec<u8> {
    let mut pcm = Vec::new();
    append_silence(&mut pcm, TONE_LEADING_SILENCE_MS);
    match tone {
        BuiltInTone::Beep => {
            append_sine_segment(&mut pcm, 880.0, 260, 0.45);
        }
        BuiltInTone::Chime => {
            append_sine_segment(&mut pcm, 659.25, 160, 0.45); // E5
            append_silence(&mut pcm, 30);
            append_sine_segment(&mut pcm, 880.0, 220, 0.48); // A5
        }
        BuiltInTone::Alert => {
            append_sine_segment(&mut pcm, 1046.5, 120, 0.50); // C6
            append_silence(&mut pcm, 45);
            append_sine_segment(&mut pcm, 1318.5, 120, 0.52); // E6
            append_silence(&mut pcm, 45);
            append_sine_segment(&mut pcm, 1046.5, 160, 0.50); // C6
        }
    }
    append_silence(&mut pcm, TONE_TRAILING_SILENCE_MS);
    pcm
}

/// Detect whether an ALSA stderr/error string indicates transient device contention
/// (`Device or resource busy`, `EBUSY`, or `audio open error`).
pub fn is_alsa_busy_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("device or resource busy")
        || lower.contains("ebusy")
        || lower.contains("audio open error")
}

/// Format an `aplay` failure cleanly, always preferring captured `stderr` over a bare `Broken pipe`.
pub fn format_aplay_failure(
    status: Option<std::process::ExitStatus>,
    stderr: &str,
    write_err: Option<&str>,
) -> String {
    let detail = stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .unwrap_or("");
    match (status, detail.is_empty(), write_err) {
        (Some(st), false, _) => format!("aplay failed ({st}): {detail}"),
        (None, false, _) => format!("aplay failed: {detail}"),
        (Some(st), true, Some(we)) => format!("aplay failed ({st}): {we}"),
        (Some(st), true, None) => format!("aplay failed ({st})"),
        (None, true, Some(we)) => format!("aplay write failed: {we}"),
        (None, true, None) => "aplay failed".to_string(),
    }
}

/// Retry an ALSA operation with bounded backoff when it fails with `Device or resource busy`.
pub async fn retry_on_alsa_busy<T, F, Fut>(
    retry_interval: Duration,
    retry_budget: Duration,
    mut op: F,
) -> Result<T, AudioError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, AudioError>>,
{
    let started = std::time::Instant::now();
    loop {
        match op().await {
            Ok(val) => return Ok(val),
            Err(AudioError::Unavailable(msg)) if is_alsa_busy_error(&msg) => {
                let elapsed = started.elapsed();
                if elapsed >= retry_budget {
                    return Err(AudioError::Unavailable(format!(
                        "ALSA device remained busy after {:.1}s (PipeWire or another app may be holding ES8389Audio): {msg}",
                        elapsed.as_secs_f32()
                    )));
                }
                let wait = retry_interval.min(retry_budget.saturating_sub(elapsed));
                tokio::time::sleep(wait).await;
            }
            Err(err) => return Err(err),
        }
    }
}

fn append_silence(out: &mut Vec<u8>, duration_ms: u32) {
    let samples = (DEFAULT_AUDIO_SAMPLE_RATE as usize * duration_ms as usize) / 1000;
    out.resize(out.len() + samples * 2, 0);
}

fn append_sine_segment(out: &mut Vec<u8>, freq_hz: f64, duration_ms: u32, amplitude: f64) {
    let sr = DEFAULT_AUDIO_SAMPLE_RATE as f64;
    let total_samples = (DEFAULT_AUDIO_SAMPLE_RATE as usize * duration_ms as usize) / 1000;
    // 10 ms fade-in and fade-out envelope (clamped to half segment) to avoid speaker pops.
    let fade_samples = ((DEFAULT_AUDIO_SAMPLE_RATE as usize * 10) / 1000).min(total_samples / 2);
    let max_amp = amplitude.clamp(0.0, 0.9) * f64::from(i16::MAX);

    out.reserve(total_samples * 2);
    for i in 0..total_samples {
        let env = if fade_samples > 0 && i < fade_samples {
            i as f64 / fade_samples as f64
        } else if fade_samples > 0 && i >= total_samples - fade_samples {
            (total_samples - 1 - i) as f64 / fade_samples as f64
        } else {
            1.0
        };
        let phase = 2.0 * PI * freq_hz * (i as f64) / sr;
        let sample = (phase.sin() * max_amp * env).round() as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
}

fn is_audio_mock() -> bool {
    std::env::var(AUDIO_MOCK_ENV)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
async fn capture_raw_pcm(
    device: &str,
    pw_runtime_dir: &str,
    sample_rate: u32,
    duration_ms: u64,
    target_pcm_bytes: usize,
) -> Result<Vec<u8>, AudioError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;
    use tokio::time::timeout;

    if is_audio_mock() {
        return Ok(vec![0u8; target_pcm_bytes]);
    }

    let resolved_pw = resolve_pipewire_runtime_dir(pw_runtime_dir);
    if pipewire_ready(&resolved_pw, "pw-record") {
        let rate_str = sample_rate.to_string();
        let target_stereo_bytes = target_pcm_bytes.saturating_mul(2);
        let mut cmd = Command::new("pw-record");
        cmd.env(PIPEWIRE_RUNTIME_DIR_ENV, &resolved_pw)
            .args([
                "--raw",
                "--rate",
                &rate_str,
                "--format",
                "s16",
                "--channels",
                "2",
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Ok(mut child) = cmd.spawn() {
            if let Some(mut stdout) = child.stdout.take() {
                let mut stderr_pipe = child.stderr.take();
                let mut stereo_buf = Vec::with_capacity(target_stereo_bytes.min(512 * 1024));
                let mut chunk = [0u8; 2048];
                let deadline =
                    Instant::now() + Duration::from_millis(duration_ms.saturating_add(300));
                let mut sigint_sent = false;

                loop {
                    if !sigint_sent
                        && (stereo_buf.len() >= target_stereo_bytes || Instant::now() >= deadline)
                    {
                        if let Some(pid) = child.id() {
                            unsafe {
                                libc::kill(pid as libc::pid_t, libc::SIGINT);
                            }
                        }
                        sigint_sent = true;
                        break;
                    }
                    match timeout(Duration::from_millis(30), stdout.read(&mut chunk)).await {
                        Ok(Ok(0)) => break,
                        Ok(Ok(n)) => {
                            let rem = target_stereo_bytes.saturating_sub(stereo_buf.len());
                            stereo_buf.extend_from_slice(&chunk[..n.min(rem)]);
                        }
                        Ok(Err(_)) => break,
                        Err(_) => {}
                    }
                }

                let _ = timeout(Duration::from_millis(300), child.wait()).await;
                let _ = child.kill().await;
                let _ = child.wait().await;

                if !stereo_buf.is_empty() {
                    let stereo_i16: Vec<i16> = stereo_buf
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&c| i16::from_le_bytes(c))
                        .collect();
                    let (mono, _) = extract_active_mono_channel(&stereo_i16);
                    let mut mono_bytes = Vec::with_capacity(mono.len() * 2);
                    for s in mono {
                        mono_bytes.extend_from_slice(&s.to_le_bytes());
                    }
                    return Ok(mono_bytes);
                }

                let mut se_buf = Vec::new();
                if let Some(mut se) = stderr_pipe.take() {
                    let _ = timeout(Duration::from_millis(150), se.read_to_end(&mut se_buf)).await;
                }
                let se_str = String::from_utf8_lossy(&se_buf);
                if !is_pipewire_connect_error(&se_str) && !se_str.trim().is_empty() {
                    eprintln!(
                        "clawzero-daemon: pw-record failed, falling back to ALSA: {}",
                        se_str.trim()
                    );
                }
            }
        }
    }

    let ceil_secs = duration_ms.div_ceil(1000).max(1);
    let hard_timeout = Duration::from_millis(duration_ms.saturating_add(5_000));
    let rate_str = sample_rate.to_string();
    let secs_str = ceil_secs.to_string();

    retry_on_alsa_busy(ALSA_BUSY_RETRY_INTERVAL, ALSA_BUSY_RETRY_BUDGET, || {
        let rate_str = rate_str.clone();
        let secs_str = secs_str.clone();
        async move {
            let mut cmd = Command::new("arecord");
            cmd.args([
                "-D", device, "-q", "-t", "raw", "-f", "S16_LE", "-r", &rate_str, "-c", "1", "-d",
                &secs_str,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

            let output = timeout(hard_timeout, cmd.output())
                .await
                .map_err(|_| {
                    AudioError::Timeout(format!(
                        "arecord timed out after {} ms",
                        hard_timeout.as_millis()
                    ))
                })?
                .map_err(|e| AudioError::Unavailable(format!("failed to execute arecord: {e}")))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let detail = stderr
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("non-zero exit status")
                    .trim();
                return Err(AudioError::Unavailable(format!(
                    "arecord failed ({}): {detail}",
                    output.status
                )));
            }

            Ok(output.stdout)
        }
    })
    .await
}

#[cfg(not(target_os = "linux"))]
async fn capture_raw_pcm(
    _device: &str,
    _pw_runtime_dir: &str,
    _sample_rate: u32,
    _duration_ms: u64,
    target_pcm_bytes: usize,
) -> Result<Vec<u8>, AudioError> {
    let _ = is_audio_mock();
    Ok(vec![0u8; target_pcm_bytes])
}

#[cfg(target_os = "linux")]
async fn play_raw_pcm_16k_mono(
    device: &str,
    pw_runtime_dir: &str,
    pcm: &[u8],
    hard_timeout: Duration,
) -> Result<(), AudioError> {
    if is_audio_mock() {
        return Ok(());
    }
    let resolved_pw = resolve_pipewire_runtime_dir(pw_runtime_dir);
    let cancel = Arc::new(AtomicBool::new(false));
    tokio::time::timeout(
        hard_timeout,
        play_pcm_interruptible(
            device,
            &resolved_pw,
            pcm,
            DEFAULT_AUDIO_SAMPLE_RATE,
            1,
            cancel,
        ),
    )
    .await
    .map_err(|_| {
        AudioError::Timeout(format!(
            "audio playback timed out after {} ms",
            hard_timeout.as_millis()
        ))
    })?
}

#[cfg(not(target_os = "linux"))]
async fn play_raw_pcm_16k_mono(
    _device: &str,
    _pw_runtime_dir: &str,
    _pcm: &[u8],
    _hard_timeout: Duration,
) -> Result<(), AudioError> {
    let _ = is_audio_mock();
    Ok(())
}

#[cfg(target_os = "linux")]
async fn play_wav_bytes(
    device: &str,
    pw_runtime_dir: &str,
    wav: &[u8],
    hard_timeout: Duration,
) -> Result<(), AudioError> {
    if is_audio_mock() {
        return Ok(());
    }
    let parsed = parse_wav_pcm16(wav, MAX_AUDIO_WAV_BYTES)?;
    let pcm = &wav[parsed.pcm_offset..parsed.pcm_offset + parsed.pcm_len];
    let resolved_pw = resolve_pipewire_runtime_dir(pw_runtime_dir);
    let cancel = Arc::new(AtomicBool::new(false));
    tokio::time::timeout(
        hard_timeout,
        play_pcm_interruptible(
            device,
            &resolved_pw,
            pcm,
            parsed.sample_rate,
            parsed.channels,
            cancel,
        ),
    )
    .await
    .map_err(|_| {
        AudioError::Timeout(format!(
            "WAV playback timed out after {} ms",
            hard_timeout.as_millis()
        ))
    })?
}

#[cfg(not(target_os = "linux"))]
async fn play_wav_bytes(
    _device: &str,
    _pw_runtime_dir: &str,
    _wav: &[u8],
    _hard_timeout: Duration,
) -> Result<(), AudioError> {
    let _ = is_audio_mock();
    Ok(())
}

#[cfg(target_os = "linux")]
async fn capture_ptt_pcm_stream(
    device: &str,
    pw_runtime_dir: &str,
    max_secs: u32,
    max_mono_pcm_bytes: usize,
    stop_flag: Arc<AtomicBool>,
) -> Result<(Vec<u8>, CaptureBackend), AudioError> {
    if is_audio_mock() {
        let pcm = capture_ptt_mock_stream(max_secs, max_mono_pcm_bytes, stop_flag).await?;
        return Ok((pcm, CaptureBackend::Alsa));
    }

    if pipewire_ready(pw_runtime_dir, "pw-record") {
        let max_stereo_bytes = max_mono_pcm_bytes.saturating_mul(2);
        match capture_ptt_pipewire_stream(
            pw_runtime_dir,
            max_secs,
            max_stereo_bytes,
            Arc::clone(&stop_flag),
        )
        .await
        {
            Ok(pcm) => return Ok((pcm, CaptureBackend::PipeWire)),
            Err((true, msg)) if !stop_flag.load(Ordering::Relaxed) => {
                eprintln!(
                    "clawzero-daemon: pw-record connect failed ({msg}); falling back to ALSA"
                );
            }
            Err((_, msg)) => return Err(AudioError::Unavailable(msg)),
        }
    }

    let pcm = capture_ptt_alsa_stream(device, max_secs, max_mono_pcm_bytes, stop_flag).await?;
    Ok((pcm, CaptureBackend::Alsa))
}

#[cfg(target_os = "linux")]
async fn capture_ptt_pipewire_stream(
    pw_runtime_dir: &str,
    max_secs: u32,
    max_stereo_bytes: usize,
    stop_flag: Arc<AtomicBool>,
) -> Result<Vec<u8>, (bool, String)> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let mut child = Command::new("pw-record")
        .env(PIPEWIRE_RUNTIME_DIR_ENV, pw_runtime_dir)
        .args([
            "--raw",
            "--rate",
            "16000",
            "--format",
            "s16",
            "--channels",
            "2",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| (true, format!("failed to execute pw-record: {e}")))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| (false, "pw-record stdout unavailable".to_string()))?;
    let mut stderr_pipe = child.stderr.take();

    let mut pcm = Vec::with_capacity(128 * 1024);
    let mut chunk = [0u8; 2048]; // ~32 ms stereo at 16 kHz S16_LE
    let deadline = Instant::now() + Duration::from_secs(u64::from(max_secs));
    let mut sigint_deadline: Option<Instant> = None;

    loop {
        if sigint_deadline.is_none()
            && (stop_flag.load(Ordering::Relaxed)
                || pcm.len() >= max_stereo_bytes
                || Instant::now() >= deadline)
        {
            if let Some(pid) = child.id() {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGINT);
                }
            }
            sigint_deadline = Some(Instant::now() + Duration::from_millis(400));
        }

        if let Some(grace_end) = sigint_deadline {
            if Instant::now() >= grace_end {
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
        }

        match tokio::time::timeout(Duration::from_millis(30), stdout.read(&mut chunk)).await {
            Ok(Ok(0)) => {
                let _ = child.wait().await;
                break;
            }
            Ok(Ok(n)) => {
                let remaining = max_stereo_bytes.saturating_sub(pcm.len());
                pcm.extend_from_slice(&chunk[..n.min(remaining)]);
                if pcm.len() >= max_stereo_bytes {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    break;
                }
            }
            Ok(Err(err)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err((false, format!("pw-record read failed: {err}")));
            }
            Err(_) => {}
        }
    }

    if pcm.is_empty() && !stop_flag.load(Ordering::Relaxed) {
        let mut stderr_buf = Vec::new();
        if let Some(mut se) = stderr_pipe.take() {
            let _ =
                tokio::time::timeout(Duration::from_millis(200), se.read_to_end(&mut stderr_buf))
                    .await;
        }
        let stderr_str = String::from_utf8_lossy(&stderr_buf);
        let detail = stderr_str.trim();
        if is_pipewire_connect_error(detail) || !detail.is_empty() {
            return Err((is_pipewire_connect_error(detail), detail.to_string()));
        }
    }

    Ok(pcm)
}

#[cfg(target_os = "linux")]
async fn capture_ptt_alsa_stream(
    device: &str,
    max_secs: u32,
    max_pcm_bytes: usize,
    stop_flag: Arc<AtomicBool>,
) -> Result<Vec<u8>, AudioError> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let secs_str = max_secs.to_string();
    let mut child = Command::new("arecord")
        .args([
            "-D", device, "-q", "-t", "raw", "-f", "S16_LE", "-r", "16000", "-c", "1", "-d",
            &secs_str,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| AudioError::Unavailable(format!("failed to execute arecord: {e}")))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| AudioError::Unavailable("arecord stdout unavailable".to_string()))?;

    let mut pcm = Vec::with_capacity(64 * 1024);
    let mut chunk = [0u8; 1024]; // ~32 ms at 16 kHz S16_LE mono
    let deadline = Instant::now() + Duration::from_secs(u64::from(max_secs));
    let mut sigint_deadline: Option<Instant> = None;

    loop {
        if sigint_deadline.is_none()
            && (stop_flag.load(Ordering::Relaxed)
                || pcm.len() >= max_pcm_bytes
                || Instant::now() >= deadline)
        {
            if let Some(pid) = child.id() {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGINT);
                }
            }
            sigint_deadline = Some(Instant::now() + Duration::from_millis(400));
        }

        if let Some(grace_end) = sigint_deadline {
            if Instant::now() >= grace_end {
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
        }

        match tokio::time::timeout(Duration::from_millis(30), stdout.read(&mut chunk)).await {
            Ok(Ok(0)) => {
                let _ = child.wait().await;
                break;
            }
            Ok(Ok(n)) => {
                let remaining = max_pcm_bytes.saturating_sub(pcm.len());
                pcm.extend_from_slice(&chunk[..n.min(remaining)]);
                if pcm.len() >= max_pcm_bytes {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    break;
                }
            }
            Ok(Err(err)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(AudioError::Unavailable(format!(
                    "arecord read failed: {err}"
                )));
            }
            Err(_) => {}
        }
    }

    Ok(pcm)
}

#[cfg(not(target_os = "linux"))]
async fn capture_ptt_pcm_stream(
    _device: &str,
    _pw_runtime_dir: &str,
    max_secs: u32,
    max_mono_pcm_bytes: usize,
    stop_flag: Arc<AtomicBool>,
) -> Result<(Vec<u8>, CaptureBackend), AudioError> {
    let pcm = capture_ptt_mock_stream(max_secs, max_mono_pcm_bytes, stop_flag).await?;
    Ok((pcm, CaptureBackend::Alsa))
}

async fn capture_ptt_mock_stream(
    max_secs: u32,
    max_pcm_bytes: usize,
    stop_flag: Arc<AtomicBool>,
) -> Result<Vec<u8>, AudioError> {
    let mut pcm = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(u64::from(max_secs));
    let chunk_bytes = ((DEFAULT_AUDIO_SAMPLE_RATE as usize * 2) / 50) & !1; // 20 ms
    while !stop_flag.load(Ordering::Relaxed)
        && pcm.len() < max_pcm_bytes
        && Instant::now() < deadline
    {
        let remaining = max_pcm_bytes.saturating_sub(pcm.len());
        pcm.resize(pcm.len() + chunk_bytes.min(remaining), 0);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(pcm)
}

#[cfg(target_os = "linux")]
async fn play_pcm_interruptible(
    device: &str,
    pw_runtime_dir: &str,
    pcm: &[u8],
    sample_rate: u32,
    channels: u16,
    cancel: Arc<AtomicBool>,
) -> Result<(), AudioError> {
    if is_audio_mock() {
        return Ok(());
    }

    if pipewire_ready(pw_runtime_dir, "pw-play") {
        match play_pcm_pipewire_interruptible(
            pw_runtime_dir,
            pcm,
            sample_rate,
            channels,
            Arc::clone(&cancel),
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err((true, msg)) if !cancel.load(Ordering::Relaxed) => {
                eprintln!("clawzero-daemon: pw-play connect failed ({msg}); falling back to ALSA");
            }
            Err((_, msg)) => return Err(AudioError::Unavailable(msg)),
        }
    }

    play_pcm_alsa_interruptible(device, pcm, sample_rate, channels, cancel).await
}

#[cfg(target_os = "linux")]
async fn play_pcm_pipewire_interruptible(
    pw_runtime_dir: &str,
    pcm: &[u8],
    sample_rate: u32,
    channels: u16,
    cancel: Arc<AtomicBool>,
) -> Result<(), (bool, String)> {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }

    let rate_str = sample_rate.to_string();
    let ch_str = channels.to_string();
    let bytes_per_frame = usize::from(channels) * 2;
    let slice_bytes = (((sample_rate as usize * bytes_per_frame) / 40).max(bytes_per_frame)
        / bytes_per_frame)
        * bytes_per_frame;

    let mut child = Command::new("pw-play")
        .env(PIPEWIRE_RUNTIME_DIR_ENV, pw_runtime_dir)
        .args([
            "--raw",
            "--rate",
            &rate_str,
            "--channels",
            &ch_str,
            "--format",
            "s16",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| (true, format!("failed to execute pw-play: {e}")))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| (false, "pw-play stdin unavailable".to_string()))?;
    let mut stderr_pipe = child.stderr.take();

    let mut write_err_msg: Option<String> = None;
    for chunk in pcm.chunks(slice_bytes) {
        if cancel.load(Ordering::Relaxed) {
            drop(stdin);
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Ok(());
        }
        if let Err(err) = stdin.write_all(chunk).await {
            if cancel.load(Ordering::Relaxed) {
                drop(stdin);
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Ok(());
            }
            write_err_msg = Some(err.to_string());
            break;
        }
    }
    let _ = stdin.shutdown().await;
    drop(stdin);

    let exit_status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => tokio::time::sleep(Duration::from_millis(25)).await,
            Err(_) => break None,
        }
    };

    if write_err_msg.is_none() && exit_status.is_some_and(|st| st.success()) {
        return Ok(());
    }

    let mut stderr_buf = Vec::new();
    if let Some(mut se) = stderr_pipe.take() {
        let _ =
            tokio::time::timeout(Duration::from_millis(250), se.read_to_end(&mut stderr_buf)).await;
    }
    let stderr_str = String::from_utf8_lossy(&stderr_buf).to_string();
    let is_connect = is_pipewire_connect_error(&stderr_str)
        || write_err_msg
            .as_deref()
            .is_some_and(is_pipewire_connect_error);
    let formatted = format_aplay_failure(exit_status, &stderr_str, write_err_msg.as_deref())
        .replace("aplay", "pw-play");
    Err((is_connect, formatted))
}

#[cfg(target_os = "linux")]
async fn play_pcm_alsa_interruptible(
    device: &str,
    pcm: &[u8],
    sample_rate: u32,
    channels: u16,
    cancel: Arc<AtomicBool>,
) -> Result<(), AudioError> {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    if is_audio_mock() {
        return Ok(());
    }

    let rate_str = sample_rate.to_string();
    let ch_str = channels.to_string();
    let bytes_per_frame = usize::from(channels) * 2;
    // Write in ~25 ms slices so barge-in stops playback within <= 50 ms.
    let slice_bytes = (((sample_rate as usize * bytes_per_frame) / 40).max(bytes_per_frame)
        / bytes_per_frame)
        * bytes_per_frame;

    let retry_deadline = Instant::now() + Duration::from_secs(6);
    let backoff_step = Duration::from_millis(250);

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }

        let mut child = Command::new("aplay")
            .args([
                "-D", device, "-q", "-t", "raw", "-f", "S16_LE", "-r", &rate_str, "-c", &ch_str,
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AudioError::Unavailable(format!("failed to execute aplay: {e}")))?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| AudioError::Unavailable("aplay stdin unavailable".to_string()))?;
        let mut stderr_pipe = child.stderr.take();

        let mut write_err_msg: Option<String> = None;
        for chunk in pcm.chunks(slice_bytes) {
            if cancel.load(Ordering::Relaxed) {
                drop(stdin);
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Ok(());
            }
            if let Err(err) = stdin.write_all(chunk).await {
                if cancel.load(Ordering::Relaxed) {
                    drop(stdin);
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Ok(());
                }
                write_err_msg = Some(err.to_string());
                break;
            }
        }
        // Close stdin cleanly before waiting so aplay flushes (or exits with its real stderr).
        let _ = stdin.shutdown().await;
        drop(stdin);

        let exit_status = loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Ok(());
            }
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => tokio::time::sleep(Duration::from_millis(25)).await,
                Err(_) => break None,
            }
        };

        if write_err_msg.is_none() && exit_status.is_some_and(|st| st.success()) {
            return Ok(());
        }

        let mut stderr_buf = Vec::new();
        if let Some(mut se) = stderr_pipe.take() {
            let _ =
                tokio::time::timeout(Duration::from_millis(250), se.read_to_end(&mut stderr_buf))
                    .await;
        }
        let stderr_str = String::from_utf8_lossy(&stderr_buf).to_string();
        let formatted = format_aplay_failure(exit_status, &stderr_str, write_err_msg.as_deref());

        if is_alsa_busy_error(&stderr_str) && Instant::now() < retry_deadline {
            // Sleep 250 ms in <= 50 ms increments so Esc / barge-in cancels immediately.
            let sleep_end = (Instant::now() + backoff_step).min(retry_deadline);
            while Instant::now() < sleep_end {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            continue;
        }

        return Err(AudioError::Unavailable(formatted));
    }
}

#[cfg(not(target_os = "linux"))]
async fn play_pcm_interruptible(
    _device: &str,
    _pw_runtime_dir: &str,
    _pcm: &[u8],
    _sample_rate: u32,
    _channels: u16,
    _cancel: Arc<AtomicBool>,
) -> Result<(), AudioError> {
    let _ = is_audio_mock();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_validates_riff_wave_header_and_rejects_bad_inputs() {
        let pcm = vec![0u8; 16_000 * 2]; // 1 second at 16 kHz mono 16-bit
        let wav = build_wav_pcm16_mono(&pcm, 16_000);
        assert_eq!(wav.len(), 44 + 32_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");

        let duration_ms = validate_wav_bytes(&wav).expect("valid wav");
        assert_eq!(duration_ms, 1_000);

        // Reject invalid header
        assert!(validate_wav_bytes(b"NOT_A_WAV_FILE").is_err());

        // Reject oversized WAV (> 1 MiB)
        let huge = vec![0u8; MAX_AUDIO_WAV_BYTES + 1];
        assert!(matches!(
            validate_wav_bytes(&huge),
            Err(AudioError::PayloadTooLarge(_))
        ));
    }

    #[test]
    fn synthesizes_tones_with_fade_envelope_and_bounds() {
        let lead_bytes =
            (DEFAULT_AUDIO_SAMPLE_RATE as usize * TONE_LEADING_SILENCE_MS as usize) / 1000 * 2;
        let trail_bytes =
            (DEFAULT_AUDIO_SAMPLE_RATE as usize * TONE_TRAILING_SILENCE_MS as usize) / 1000 * 2;

        for tone in [BuiltInTone::Beep, BuiltInTone::Chime, BuiltInTone::Alert] {
            let pcm = synthesize_tone_pcm16(tone);
            assert!(pcm.len() > lead_bytes + trail_bytes);
            assert_eq!(pcm.len() % 2, 0);

            // Exact 500 ms leading silence and 200 ms trailing silence must be all zero.
            assert!(pcm[..lead_bytes].iter().all(|&b| b == 0));
            assert!(pcm[pcm.len() - trail_bytes..].iter().all(|&b| b == 0));

            // Audible region starts and ends cleanly at 0 (fade-in/out) and contains non-zero waveform.
            let audible = &pcm[lead_bytes..pcm.len() - trail_bytes];
            let first = i16::from_le_bytes([audible[0], audible[1]]);
            let last = i16::from_le_bytes([audible[audible.len() - 2], audible[audible.len() - 1]]);
            assert_eq!(first, 0);
            assert_eq!(last, 0);
            assert!(audible.iter().any(|&b| b != 0));
        }
    }

    #[test]
    fn detects_alsa_busy_errors() {
        assert_eq!(ALSA_BUSY_RETRY_BUDGET, Duration::from_secs(10));
        assert!(is_alsa_busy_error(
            "aplay: main:831: audio open error: Device or resource busy"
        ));
        assert!(is_alsa_busy_error("ALSA lib pcm_hw.c: EBUSY"));
        assert!(!is_alsa_busy_error("aplay: No such file or directory"));
        assert!(!is_alsa_busy_error("broken pipe"));
    }

    #[tokio::test]
    async fn retries_transient_alsa_busy_and_stops_after_budget() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Succeeds on 3rd attempt after two transient Device or resource busy errors.
        let attempts = AtomicUsize::new(0);
        let ok_res =
            retry_on_alsa_busy(Duration::from_millis(5), Duration::from_millis(200), || {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 2 {
                        Err(AudioError::Unavailable(
                            "aplay failed: audio open error: Device or resource busy".to_string(),
                        ))
                    } else {
                        Ok(42usize)
                    }
                }
            })
            .await;
        assert_eq!(ok_res, Ok(42));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        // 2. Stops after retry budget expires and surfaces clear PipeWire/ES8389Audio guidance.
        let busy_attempts = AtomicUsize::new(0);
        let err_res: Result<(), AudioError> =
            retry_on_alsa_busy(Duration::from_millis(5), Duration::from_millis(25), || {
                busy_attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    Err(AudioError::Unavailable(
                        "audio open error: Device or resource busy".to_string(),
                    ))
                }
            })
            .await;
        assert!(busy_attempts.load(Ordering::SeqCst) >= 2);
        match err_res {
            Err(AudioError::Unavailable(msg)) => {
                assert!(msg.contains("PipeWire"));
                assert!(msg.contains("ES8389Audio"));
            }
            other => panic!("expected Unavailable busy error, got {other:?}"),
        }

        // 3. Non-busy errors are not retried.
        let non_busy_attempts = AtomicUsize::new(0);
        let non_busy_res: Result<(), AudioError> =
            retry_on_alsa_busy(Duration::from_millis(5), Duration::from_millis(100), || {
                non_busy_attempts.fetch_add(1, Ordering::SeqCst);
                async move { Err(AudioError::Unavailable("No such device".to_string())) }
            })
            .await;
        assert!(non_busy_res.is_err());
        assert_eq!(non_busy_attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn clamps_audio_record_and_validates_audio_play_params() {
        let defaults = parse_record_params(None).expect("defaults");
        assert_eq!(defaults.duration_ms, 3_000);
        assert_eq!(defaults.sample_rate, 16_000);

        let clamped_lo = parse_record_params(Some(r#"{"durationMs":100,"sampleRate":8000}"#))
            .expect("clamped lo");
        assert_eq!(clamped_lo.duration_ms, 500);
        assert_eq!(clamped_lo.sample_rate, 8_000);

        let clamped_hi = parse_record_params(Some(r#"{"durationMs":99000}"#)).expect("clamped hi");
        assert_eq!(clamped_hi.duration_ms, 15_000);

        assert!(parse_record_params(Some(r#"{"sampleRate":44100}"#)).is_err());
        assert!(parse_record_params(Some(r#"{"format":"mp3"}"#)).is_err());

        // audio.play mutual exclusion
        assert!(parse_play_params(None).is_err());
        assert!(parse_play_params(Some(r#"{}"#)).is_err());
        assert!(parse_play_params(Some(r#"{"tone":"chime","base64":"AAAA"}"#)).is_err());
        assert!(parse_play_params(Some(r#"{"tone":"siren"}"#)).is_err());
        assert!(matches!(
            parse_play_params(Some(r#"{"tone":"alert"}"#)),
            Ok(ParsedPlayInput::Tone(BuiltInTone::Alert))
        ));

        let wav = build_wav_pcm16_mono(&vec![0u8; 3200], 16_000);
        let b64 = STANDARD.encode(&wav);
        let wav_param = serde_json::json!({ "base64": b64, "format": "wav" }).to_string();
        assert!(matches!(
            parse_play_params(Some(&wav_param)),
            Ok(ParsedPlayInput::Wav {
                duration_ms: 100,
                ..
            })
        ));
    }

    #[test]
    fn filters_notification_chime_by_speaker_chime_and_priority() {
        // Speaker off -> never chime
        assert_eq!(
            select_notification_chime(false, true, NotificationPriority::TimeSensitive),
            None
        );
        // Chime disabled -> never chime
        assert_eq!(
            select_notification_chime(true, false, NotificationPriority::Active),
            None
        );
        // Passive priority -> skipped even when speaker & chime enabled
        assert_eq!(
            select_notification_chime(true, true, NotificationPriority::Passive),
            None
        );
        // Active -> chime, TimeSensitive -> alert
        assert_eq!(
            select_notification_chime(true, true, NotificationPriority::Active),
            Some(BuiltInTone::Chime)
        );
        assert_eq!(
            select_notification_chime(true, true, NotificationPriority::TimeSensitive),
            Some(BuiltInTone::Alert)
        );
    }

    #[test]
    fn debug_redacts_base64_audio_payloads() {
        let rec = AudioRecordPayload {
            format: "wav".to_string(),
            sample_rate: 16_000,
            channels: 1,
            bits_per_sample: 16,
            duration_ms: 500,
            size_bytes: 16_044,
            base64: "SECRET_AUDIO_DATA".to_string(),
        };
        let dbg = format!("{rec:?}");
        assert!(!dbg.contains("SECRET_AUDIO_DATA"));
        assert!(dbg.contains("[REDACTED]"));

        let play = AudioPlayParams {
            tone: None,
            base64: Some("SECRET_PLAY_DATA".to_string()),
            format: Some("wav".to_string()),
        };
        let play_dbg = format!("{play:?}");
        assert!(!play_dbg.contains("SECRET_PLAY_DATA"));
        assert!(play_dbg.contains("[REDACTED]"));
    }

    #[test]
    fn parses_16khz_and_24khz_wav_with_list_fact_chunks_and_rejects_mp3() {
        // 1. Standard 44-byte 16 kHz mono WAV
        let wav16 = build_wav_pcm16_mono(&vec![0u8; 32_000], 16_000);
        let p16 = parse_wav_pcm16(&wav16, MAX_TTS_WAV_BYTES).expect("parse 16kHz WAV");
        assert_eq!(p16.sample_rate, 16_000);
        assert_eq!(p16.channels, 1);
        assert_eq!(p16.duration_ms, 1000);
        assert_eq!(p16.pcm_offset, 44);
        assert_eq!(p16.pcm_len, 32_000);

        // 2. 24 kHz WAV (Kokoro) containing extra LIST and FACT chunks before data
        let pcm24 = vec![0u8; 24_000 * 2]; // 1 second at 24 kHz mono S16_LE
        let mut wav24 = Vec::new();
        wav24.extend_from_slice(b"RIFF");
        wav24.extend_from_slice(&0u32.to_le_bytes()); // patched below
        wav24.extend_from_slice(b"WAVE");
        // fmt chunk (24 kHz, 1 ch, 16-bit PCM)
        wav24.extend_from_slice(b"fmt ");
        wav24.extend_from_slice(&16u32.to_le_bytes());
        wav24.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav24.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav24.extend_from_slice(&24_000u32.to_le_bytes());
        wav24.extend_from_slice(&48_000u32.to_le_bytes());
        wav24.extend_from_slice(&2u16.to_le_bytes());
        wav24.extend_from_slice(&16u16.to_le_bytes());
        // LIST chunk (odd length 5 to test word-alignment padding!)
        wav24.extend_from_slice(b"LIST");
        wav24.extend_from_slice(&5u32.to_le_bytes());
        wav24.extend_from_slice(b"INFO!");
        wav24.push(0); // pad byte
                       // fact chunk
        wav24.extend_from_slice(b"fact");
        wav24.extend_from_slice(&4u32.to_le_bytes());
        wav24.extend_from_slice(&24_000u32.to_le_bytes());
        // data chunk
        wav24.extend_from_slice(b"data");
        wav24.extend_from_slice(&(pcm24.len() as u32).to_le_bytes());
        let expected_offset = wav24.len();
        wav24.extend_from_slice(&pcm24);
        let riff_len = (wav24.len() - 8) as u32;
        wav24[4..8].copy_from_slice(&riff_len.to_le_bytes());

        let p24 =
            parse_wav_pcm16(&wav24, MAX_TTS_WAV_BYTES).expect("parse 24kHz WAV with LIST/fact");
        assert_eq!(p24.sample_rate, 24_000);
        assert_eq!(p24.channels, 1);
        assert_eq!(p24.duration_ms, 1000);
        assert_eq!(p24.pcm_offset, expected_offset);
        assert_eq!(p24.pcm_len, pcm24.len());

        // 3. Reject MP3 / non-WAV bytes cleanly
        let mp3_header = b"ID3\x03\x00\x00\x00\x00\x00\x00\xff\xfb\x90\x00".repeat(5);
        assert!(parse_wav_pcm16(&mp3_header, MAX_TTS_WAV_BYTES).is_err());
    }

    #[test]
    fn prepends_650ms_lead_in_silence_to_24khz_wav_accurately() {
        let orig_pcm = vec![0x2Au8; 4_800]; // 100 ms at 24 kHz 16-bit mono
        let wav24 = build_wav_pcm16_mono(&orig_pcm, 24_000);
        let padded = prepend_wav_lead_in_silence(&wav24, 650).expect("prepend 650 ms");

        // 650 ms at 24,000 Hz mono 16-bit = 15,600 frames = 31,200 zero bytes
        let expected_lead_bytes = 31_200usize;
        assert_eq!(padded.len(), 44 + expected_lead_bytes + orig_pcm.len());

        let riff_size = u32::from_le_bytes([padded[4], padded[5], padded[6], padded[7]]) as usize;
        assert_eq!(riff_size, padded.len() - 8);

        let parsed = parse_wav_pcm16(&padded, MAX_TTS_WAV_BYTES).expect("re-parse padded WAV");
        assert_eq!(parsed.sample_rate, 24_000);
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.pcm_len, expected_lead_bytes + orig_pcm.len());
        assert_eq!(parsed.duration_ms, 750);
        assert!(
            padded[parsed.pcm_offset..parsed.pcm_offset + expected_lead_bytes]
                .iter()
                .all(|&b| b == 0)
        );
        assert_eq!(
            &padded[parsed.pcm_offset + expected_lead_bytes..],
            orig_pcm.as_slice()
        );
    }

    #[test]
    fn conditions_ptt_pcm_click_immune_rms_and_soft_limiter_and_silence_guard() {
        let sr = 16_000u32;
        let total_samples = (sr as usize * 25) / 10; // 2.5 s = 40,000 samples

        // 1. Synthetic 2.5 s buffer:
        //    - 32767 startup pop in 0..200 ms
        //    - quiet arm's-length speech (peak=220, rms ~ 45..60) in 0.5s..1.8s
        //    - stray 10 ms mid-utterance click (16700) at 1.0s
        //    - 16800 key-release click in final 100 ms
        let mut buf = vec![0i16; total_samples];
        buf[500] = 32_767;
        buf[600] = -32_767;

        let speech_start = sr as usize / 2; // 0.5 s
        let speech_end = (sr as usize * 18) / 10; // 1.8 s
        for (i, sample) in buf[speech_start..speech_end].iter_mut().enumerate() {
            // Realistic quiet arm's-length speech: ~45 RMS with occasional peaks up to ~220
            let carrier = (2.0 * PI * 320.0 * (i as f64) / f64::from(sr)).sin();
            let amp = if i % 400 < 20 { 220.0 } else { 64.0 };
            *sample = (carrier * amp).round() as i16;
        }
        // Stray 10 ms (160 samples) mid-utterance zero-mean mechanical click at 1.0 s
        let click_start = sr as usize;
        for (i, sample) in buf[click_start..click_start + 160].iter_mut().enumerate() {
            *sample = if i % 2 == 0 { 16_700 } else { -16_700 };
        }
        // Key-release click in final 100 ms (after 2.4 s)
        buf[total_samples - 800] = 16_800;
        buf[total_samples - 799] = -16_800;

        let (out, rep) = condition_ptt_pcm_with_report(&buf, sr, 250, 120);
        assert_eq!(rep.trimmed_start_samples, 4_000);
        assert_eq!(rep.trimmed_end_samples, 1_920);
        assert_eq!(out.len(), total_samples - 4_000 - 1_920);
        assert_eq!(out[0], 0, "10 ms fade-in starts at 0");
        assert_eq!(out[out.len() - 1], 0, "10 ms fade-out ends at 0");
        assert!(
            rep.gain >= 20.0,
            "stray 10ms click must NOT starve speech gain (got {:.1}x, rms_ref={:.1})",
            rep.gain,
            rep.rms_ref
        );
        assert!(
            rep.peak_after <= 32_000,
            "soft limiter must keep stray click <= 32000 without wrap (got {})",
            rep.peak_after
        );

        // 2. Silence guard: pure low-level noise (peak=35, rms~6) stays at gain == 1.0
        let mut quiet_noise = vec![0i16; total_samples];
        for (i, sample) in quiet_noise.iter_mut().enumerate() {
            *sample = if i % 40 == 0 {
                35
            } else if i % 40 == 20 {
                -35
            } else if i % 2 == 0 {
                4
            } else {
                -4
            };
        }
        let (_, rep_silent) = condition_ptt_pcm_with_report(&quiet_noise, sr, 250, 120);
        assert!(rep_silent.rms_ref < 15.0);
        assert_eq!(rep_silent.gain, 1.0);
    }

    #[test]
    fn soft_limiter_preserves_knee_and_bounds_huge_values() {
        assert_eq!(soft_limit_i16(26_000.0), 26_000);
        assert_eq!(soft_limit_i16(-26_000.0), -26_000);
        assert_eq!(soft_limit_i16(12_345.0), 12_345);

        let pos_huge = soft_limit_i16(200_000.0);
        assert!(pos_huge > 26_000 && pos_huge < 32_000);
        let neg_huge = soft_limit_i16(-200_000.0);
        assert!(neg_huge < -26_000 && neg_huge > -32_000);
        assert_eq!(pos_huge, -neg_huge);
    }

    #[test]
    fn alsa_busy_predicate_and_stderr_formatting() {
        assert!(is_alsa_busy_error(
            "aplay: main:831: audio open error: Device or resource busy"
        ));
        assert!(is_alsa_busy_error(
            "aplay: main:831: audio open error: Permission denied"
        ));
        assert!(!is_alsa_busy_error(
            "aplay: set_params:1349: Sample format non available"
        ));

        let msg = format_aplay_failure(
            None,
            "aplay: main:831: audio open error: Device or resource busy\n",
            Some("Broken pipe (os error 32)"),
        );
        assert!(msg.contains("Device or resource busy"));
        assert!(!msg.contains("Broken pipe"));

        let non_retry = format_aplay_failure(
            None,
            "aplay: set_params:1349: Channels count non available\n",
            Some("Broken pipe (os error 32)"),
        );
        assert!(non_retry.contains("Channels count non available"));
    }

    #[test]
    fn extracts_stronger_active_mono_channel_from_interleaved_stereo() {
        // ch0 has speech (ac_rms ~ 60), ch1 is near-silent (ac_rms ~ 1) + odd trailing sample
        let mut stereo = Vec::with_capacity(2001);
        for i in 0..1000 {
            let speech = ((2.0 * PI * 300.0 * (i as f64) / 16_000.0).sin() * 85.0).round() as i16;
            let quiet = if i % 2 == 0 { 1 } else { -1 };
            stereo.push(speech);
            stereo.push(quiet);
        }
        stereo.push(9999); // odd trailing sample must be safely ignored

        let (mono0, ch0) = extract_active_mono_channel(&stereo);
        assert_eq!(ch0, 0);
        assert_eq!(mono0.len(), 1000);
        assert_eq!(
            mono0[10], stereo[20],
            "zero amplitude loss on active channel"
        );

        // Reversed: ch1 has speech, ch0 is near-silent
        let mut reversed = Vec::with_capacity(2000);
        for i in 0..1000 {
            let quiet = if i % 2 == 0 { 1 } else { -1 };
            let speech = ((2.0 * PI * 300.0 * (i as f64) / 16_000.0).sin() * 85.0).round() as i16;
            reversed.push(quiet);
            reversed.push(speech);
        }
        let (mono1, ch1) = extract_active_mono_channel(&reversed);
        assert_eq!(ch1, 1);
        assert_eq!(mono1.len(), 1000);
        assert_eq!(mono1[10], reversed[21]);
    }

    #[test]
    fn detects_pipewire_socket_dynamically_and_classifies_connect_errors() {
        let dir = std::env::temp_dir().join(format!("clawzero-pw-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(!pipewire_socket_available(&dir));
        std::fs::write(dir.join("pipewire-0"), b"").unwrap();
        assert!(pipewire_socket_available(&dir));

        assert!(is_pipewire_connect_error("can't connect: Host is down"));
        assert!(is_pipewire_connect_error(
            "failed to connect: Connection refused"
        ));
        assert!(is_pipewire_connect_error("No such file or directory"));
        assert!(!is_pipewire_connect_error("invalid sample rate 999999"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
