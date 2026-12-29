use std::f64::consts::PI;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use clawzero_common::ipc::NotificationPriority;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

/// Maximum WAV buffer size (1 MiB) for both `audio.record` and `audio.play`.
pub const MAX_AUDIO_WAV_BYTES: usize = 1024 * 1024;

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

/// Environment variable to force mock ALSA capture/playback in tests (`1` / `true`).
pub const AUDIO_MOCK_ENV: &str = "CLAWZERO_AUDIO_MOCK";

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

    /// Record a bounded mono 16-bit PCM WAV clip via `arecord`.
    pub async fn record(
        &self,
        device: &str,
        params_json: Option<&str>,
    ) -> Result<AudioRecordPayload, AudioError> {
        let opts = parse_record_params(params_json)?;
        let _guard = self.lock.lock().await;

        let max_pcm_bytes = MAX_AUDIO_WAV_BYTES.saturating_sub(44) & !1;
        let requested_pcm_bytes =
            ((opts.sample_rate as u64 * 2 * opts.duration_ms) / 1000) as usize & !1;
        let target_pcm_bytes = requested_pcm_bytes.min(max_pcm_bytes);

        let raw_pcm =
            capture_raw_pcm(device, opts.sample_rate, opts.duration_ms, target_pcm_bytes).await?;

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

    /// Play either a synthesized built-in tone or a validated base64 WAV clip via `aplay`.
    pub async fn play(
        &self,
        device: &str,
        params_json: Option<&str>,
    ) -> Result<AudioPlayPayload, AudioError> {
        let parsed = parse_play_params(params_json)?;
        let _guard = self.lock.lock().await;

        match parsed {
            ParsedPlayInput::Tone(tone) => {
                let pcm = synthesize_tone_pcm16(tone);
                let duration_ms =
                    ((pcm.len() as u64) * 1000) / (u64::from(DEFAULT_AUDIO_SAMPLE_RATE) * 2);
                play_raw_pcm_16k_mono(device, &pcm, AUDIO_PLAY_TIMEOUT).await?;
                Ok(AudioPlayPayload {
                    played: true,
                    mode: "tone".to_string(),
                    duration_ms,
                })
            }
            ParsedPlayInput::Wav { bytes, duration_ms } => {
                play_wav_bytes(device, &bytes, AUDIO_PLAY_TIMEOUT).await?;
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
    /// or `Err(AudioError)` if ALSA playback failed (after bounded busy retries).
    pub async fn try_play_chime_nonblocking(
        &self,
        device: &str,
        tone: BuiltInTone,
    ) -> Result<bool, AudioError> {
        let Ok(_guard) = self.lock.try_lock() else {
            return Ok(false);
        };
        let pcm = synthesize_tone_pcm16(tone);
        play_raw_pcm_16k_mono(device, &pcm, Duration::from_secs(6)).await?;
        Ok(true)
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

/// Prepend a valid 44-byte RIFF/WAVE header to mono 16-bit little-endian PCM bytes.
pub fn build_wav_pcm16_mono(pcm_bytes: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = (pcm_bytes.len() & !1) as u32;
    let riff_size = 36u32.saturating_add(data_len);
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let block_align: u16 = channels * (bits_per_sample / 8);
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

/// Validate a RIFF/WAVE byte buffer (max 1 MiB) and return its approximate duration in milliseconds.
pub fn validate_wav_bytes(bytes: &[u8]) -> Result<u64, AudioError> {
    if bytes.len() > MAX_AUDIO_WAV_BYTES {
        return Err(AudioError::PayloadTooLarge(format!(
            "WAV payload ({} bytes) exceeds {} byte limit",
            bytes.len(),
            MAX_AUDIO_WAV_BYTES
        )));
    }
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(AudioError::InvalidParams(
            "invalid WAV header: missing RIFF/WAVE magic".to_string(),
        ));
    }

    let mut offset = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut data_size: Option<u32> = None;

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
            if audio_format == 0 || channels == 0 || sample_rate == 0 || br == 0 {
                return Err(AudioError::InvalidParams(
                    "invalid WAV fmt parameters".to_string(),
                ));
            }
            byte_rate = Some(br);
        } else if chunk_id == b"data" {
            let available = bytes.len().saturating_sub(chunk_data_start) as u32;
            data_size = Some(chunk_size.min(available));
            break;
        }

        // RIFF chunks are word-aligned (padded to even size).
        let padded = (chunk_size as usize).saturating_add(chunk_size as usize & 1);
        offset = match chunk_data_start.checked_add(padded) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }

    let br = byte_rate.ok_or_else(|| {
        AudioError::InvalidParams("invalid WAV file: missing fmt chunk".to_string())
    })?;
    let ds = data_size.ok_or_else(|| {
        AudioError::InvalidParams("invalid WAV file: missing data chunk".to_string())
    })?;

    let duration_ms = (u64::from(ds) * 1000) / u64::from(br);
    Ok(duration_ms)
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

/// Detect whether an ALSA stderr/error string indicates a transient `Device or resource busy` (`EBUSY`) condition.
pub fn is_alsa_busy_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("device or resource busy") || lower.contains("ebusy")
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
    sample_rate: u32,
    duration_ms: u64,
    target_pcm_bytes: usize,
) -> Result<Vec<u8>, AudioError> {
    use std::process::Stdio;
    use tokio::process::Command;
    use tokio::time::timeout;

    if is_audio_mock() {
        return Ok(vec![0u8; target_pcm_bytes]);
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
    pcm: &[u8],
    hard_timeout: Duration,
) -> Result<(), AudioError> {
    if is_audio_mock() {
        return Ok(());
    }
    let args = [
        "-D", device, "-q", "-t", "raw", "-f", "S16_LE", "-r", "16000", "-c", "1", "-",
    ];
    retry_on_alsa_busy(ALSA_BUSY_RETRY_INTERVAL, ALSA_BUSY_RETRY_BUDGET, || {
        pipe_to_aplay(&args, pcm, hard_timeout)
    })
    .await
}

#[cfg(not(target_os = "linux"))]
async fn play_raw_pcm_16k_mono(
    _device: &str,
    _pcm: &[u8],
    _hard_timeout: Duration,
) -> Result<(), AudioError> {
    let _ = is_audio_mock();
    Ok(())
}

#[cfg(target_os = "linux")]
async fn play_wav_bytes(
    device: &str,
    wav: &[u8],
    hard_timeout: Duration,
) -> Result<(), AudioError> {
    if is_audio_mock() {
        return Ok(());
    }
    let args = ["-D", device, "-q", "-"];
    retry_on_alsa_busy(ALSA_BUSY_RETRY_INTERVAL, ALSA_BUSY_RETRY_BUDGET, || {
        pipe_to_aplay(&args, wav, hard_timeout)
    })
    .await
}

#[cfg(not(target_os = "linux"))]
async fn play_wav_bytes(
    _device: &str,
    _wav: &[u8],
    _hard_timeout: Duration,
) -> Result<(), AudioError> {
    let _ = is_audio_mock();
    Ok(())
}

#[cfg(target_os = "linux")]
async fn pipe_to_aplay(
    args: &[&str],
    data: &[u8],
    hard_timeout: Duration,
) -> Result<(), AudioError> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    use tokio::time::timeout;

    let mut child = Command::new("aplay")
        .args(args)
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

    let payload = data.to_vec();
    let run = async move {
        stdin
            .write_all(&payload)
            .await
            .map_err(|e| AudioError::Unavailable(format!("failed writing to aplay stdin: {e}")))?;
        let _ = stdin.shutdown().await;
        drop(stdin);

        let output = child
            .wait_with_output()
            .await
            .map_err(|e| AudioError::Unavailable(format!("aplay wait failed: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("non-zero exit status")
                .trim();
            return Err(AudioError::Unavailable(format!(
                "aplay failed ({}): {detail}",
                output.status
            )));
        }
        Ok(())
    };

    timeout(hard_timeout, run).await.map_err(|_| {
        AudioError::Timeout(format!(
            "aplay timed out after {} ms",
            hard_timeout.as_millis()
        ))
    })?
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
}
