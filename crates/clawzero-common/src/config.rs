use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::ClawZeroError;
use crate::identity::DeviceGrant;

/// Maximum number of saved OpenClaw Gateway profiles.
pub const MAX_GATEWAY_PROFILES: usize = 3;

/// Environment variable overriding the configuration file path.
pub const CONFIG_PATH_ENV: &str = "CLAWZERO_CONFIG_PATH";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_true() -> bool {
    true
}

/// Default JPEG quality for `camera.snap` (10..=95; UI presets 60 / 75 / 90).
pub const DEFAULT_CAMERA_QUALITY: u8 = 75;

/// Default IMX219 sensor rotation on Cardputer Zero (`0` or `180`).
pub const DEFAULT_CAMERA_ROTATION: u16 = 180;

/// Default ALSA device for Cardputer Zero onboard ES8389 audio codec.
pub const DEFAULT_AUDIO_DEVICE: &str = "plughw:CARD=ES8389Audio,DEV=0";

pub fn default_camera_quality() -> u8 {
    DEFAULT_CAMERA_QUALITY
}

pub fn default_camera_rotation() -> u16 {
    DEFAULT_CAMERA_ROTATION
}

pub fn default_audio_device() -> String {
    DEFAULT_AUDIO_DEVICE.to_string()
}

/// Supported persisted resolution presets for `camera.snap`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CameraResolution {
    #[serde(rename = "640x480")]
    Vga640x480,
    #[default]
    #[serde(rename = "1280x720")]
    Hd1280x720,
    #[serde(rename = "1920x1080")]
    Fhd1920x1080,
}

impl CameraResolution {
    /// Return `(width, height)` in pixels for this preset.
    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Vga640x480 => (640, 480),
            Self::Hd1280x720 => (1280, 720),
            Self::Fhd1920x1080 => (1920, 1080),
        }
    }

    /// Canonical string representation (`640x480`, `1280x720`, `1920x1080`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vga640x480 => "640x480",
            Self::Hd1280x720 => "1280x720",
            Self::Fhd1920x1080 => "1920x1080",
        }
    }

    /// Cycle to the next resolution preset in UI order.
    pub fn next_preset(self) -> Self {
        match self {
            Self::Vga640x480 => Self::Hd1280x720,
            Self::Hd1280x720 => Self::Fhd1920x1080,
            Self::Fhd1920x1080 => Self::Vga640x480,
        }
    }

    /// Parse a preset string (`640x480`, `1280x720`, `1920x1080`).
    pub fn parse_preset(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "640x480" => Some(Self::Vga640x480),
            "1280x720" => Some(Self::Hd1280x720),
            "1920x1080" => Some(Self::Fhd1920x1080),
            _ => None,
        }
    }
}

impl std::fmt::Display for CameraResolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cycle JPEG quality through the UI presets (`60 -> 75 -> 90 -> 60`).
pub fn next_camera_quality_preset(current: u8) -> u8 {
    match current {
        ..=67 => 75,
        68..=82 => 90,
        _ => 60,
    }
}

/// Toggle camera rotation between the two `rpicam-still`-supported orientations (`180 <-> 0`).
pub fn next_camera_rotation_preset(current: u16) -> u16 {
    if current == 0 {
        180
    } else {
        0
    }
}

/// Saved OpenClaw Gateway profile allowing fast switching (e.g., LAN vs. Tailscale) without re-pairing.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayProfile {
    pub name: String,
    pub gateway_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<DeviceGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_device_token: Option<String>,
}

impl fmt::Debug for GatewayProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayProfile")
            .field("name", &self.name)
            .field("gateway_url", &self.gateway_url)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("tls_fingerprint", &self.tls_fingerprint)
            .field("grant", &self.grant)
            .field(
                "operator_device_token",
                &self.operator_device_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Derive a concise, human-readable profile name from a Gateway WebSocket URL.
pub fn derive_profile_name_from_url(gateway_url: &str) -> String {
    let host = url::Url::parse(gateway_url)
        .ok()
        .and_then(|u| u.host_str().map(ToString::to_string))
        .unwrap_or_else(|| {
            gateway_url
                .strip_prefix("wss://")
                .or_else(|| gateway_url.strip_prefix("ws://"))
                .unwrap_or(gateway_url)
                .split('/')
                .next()
                .unwrap_or("gateway")
                .to_string()
        });
    let trimmed = host.trim();
    if trimmed.is_empty() {
        "gateway".to_string()
    } else if trimmed.chars().count() <= 24 {
        trimmed.to_string()
    } else {
        trimmed.chars().take(24).collect()
    }
}

/// Default OpenAI-compatible STT model (Speaches / faster-whisper).
pub const DEFAULT_STT_MODEL: &str = "Systran/faster-whisper-small";

/// Default maximum Push-to-Talk recording duration in seconds.
pub const DEFAULT_PTT_MAX_SECS: u32 = 30;

/// Minimum allowed Push-to-Talk max duration in seconds.
pub const MIN_PTT_MAX_SECS: u32 = 5;

/// Maximum allowed Push-to-Talk max duration in seconds.
pub const MAX_PTT_MAX_SECS: u32 = 60;

/// Default leading silence (ms) prepended to TTS WAV playback so ES8389 unmutes cleanly.
pub const DEFAULT_TTS_LEAD_IN_MS: u32 = 650;

/// Maximum configurable TTS lead-in silence in milliseconds.
pub const MAX_TTS_LEAD_IN_MS: u32 = 1_500;

/// Default startup transient trim (ms) dropped from the start of PTT capture (ES8389 ADC pop).
pub const DEFAULT_PTT_TRIM_START_MS: u32 = 250;

/// Maximum configurable PTT startup trim in milliseconds.
pub const MAX_PTT_TRIM_START_MS: u32 = 1_000;

/// Default tail trim (ms) dropped from the end of PTT capture (mechanical Space key release click).
pub const DEFAULT_PTT_TRIM_END_MS: u32 = 120;

/// Maximum configurable PTT tail trim in milliseconds.
pub const MAX_PTT_TRIM_END_MS: u32 = 500;

/// Default shared PipeWire runtime directory containing `pipewire-0`.
pub const DEFAULT_PIPEWIRE_RUNTIME_DIR: &str = "/run/pipewire-shared";

fn default_stt_model() -> String {
    DEFAULT_STT_MODEL.to_string()
}

fn default_stt_language() -> Option<String> {
    Some("en".to_string())
}

fn default_ptt_max_secs() -> u32 {
    DEFAULT_PTT_MAX_SECS
}

fn default_tts_lead_in_ms() -> u32 {
    DEFAULT_TTS_LEAD_IN_MS
}

fn default_ptt_trim_start_ms() -> u32 {
    DEFAULT_PTT_TRIM_START_MS
}

fn default_ptt_trim_end_ms() -> u32 {
    DEFAULT_PTT_TRIM_END_MS
}

fn default_pipewire_runtime_dir() -> String {
    DEFAULT_PIPEWIRE_RUNTIME_DIR.to_string()
}

/// Push-to-Talk STT and spoken reply TTS configuration.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceConfig {
    /// OpenAI-compatible `/v1/audio/transcriptions` URL (e.g., Speaches).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_url: Option<String>,
    /// Model name sent in the multipart STT form.
    #[serde(default = "default_stt_model")]
    pub stt_model: String,
    /// Optional ISO-639-1 language hint sent in the multipart STT form.
    #[serde(
        default = "default_stt_language",
        skip_serializing_if = "Option::is_none"
    )]
    pub stt_language: Option<String>,
    /// Optional Bearer API key for STT (and direct TTS override); redacted in `Debug`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_api_key: Option<String>,
    /// Hard upper bound for a single PTT recording in seconds (clamped `5..=60`).
    #[serde(default = "default_ptt_max_secs")]
    pub ptt_max_secs: u32,
    /// Speak replies to typed prompts aloud (replies to voice prompts are always spoken when speaker is on).
    #[serde(default)]
    pub tts_for_typed_prompts: bool,
    /// Optional direct OpenAI-compatible `/v1/audio/speech` URL override.
    /// When `None`, uses OpenClaw Gateway `tts.speak` over the companion `operator` WebSocket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tts_url: Option<String>,
    /// Optional model name used only when `tts_url` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tts_model: Option<String>,
    /// Optional voice name used only when `tts_url` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tts_voice: Option<String>,
    /// Leading silence (ms) prepended to TTS WAV playback for ES8389 amp unmute (`0..=1500`).
    #[serde(default = "default_tts_lead_in_ms")]
    pub tts_lead_in_ms: u32,
    /// Startup transient (ms) trimmed from the start of PTT capture for ES8389 ADC pop (`0..=1000`).
    #[serde(default = "default_ptt_trim_start_ms")]
    pub ptt_trim_start_ms: u32,
    /// Tail transient (ms) trimmed from the end of PTT capture for Space release click (`0..=500`).
    #[serde(default = "default_ptt_trim_end_ms")]
    pub ptt_trim_end_ms: u32,
    /// Shared PipeWire runtime directory checked dynamically per audio op before ALSA fallback.
    #[serde(default = "default_pipewire_runtime_dir")]
    pub pipewire_runtime_dir: String,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            stt_url: None,
            stt_model: default_stt_model(),
            stt_language: default_stt_language(),
            stt_api_key: None,
            ptt_max_secs: DEFAULT_PTT_MAX_SECS,
            tts_for_typed_prompts: false,
            tts_url: None,
            tts_model: None,
            tts_voice: None,
            tts_lead_in_ms: DEFAULT_TTS_LEAD_IN_MS,
            ptt_trim_start_ms: DEFAULT_PTT_TRIM_START_MS,
            ptt_trim_end_ms: DEFAULT_PTT_TRIM_END_MS,
            pipewire_runtime_dir: default_pipewire_runtime_dir(),
        }
    }
}

impl VoiceConfig {
    /// Return `ptt_max_secs` clamped safely to `5..=60`.
    pub fn effective_ptt_max_secs(&self) -> u32 {
        self.ptt_max_secs.clamp(MIN_PTT_MAX_SECS, MAX_PTT_MAX_SECS)
    }

    /// Return `tts_lead_in_ms` clamped safely to `0..=1500`.
    pub fn effective_tts_lead_in_ms(&self) -> u32 {
        self.tts_lead_in_ms.min(MAX_TTS_LEAD_IN_MS)
    }

    /// Return `ptt_trim_start_ms` clamped safely to `0..=1000`.
    pub fn effective_ptt_trim_start_ms(&self) -> u32 {
        self.ptt_trim_start_ms.min(MAX_PTT_TRIM_START_MS)
    }

    /// Return `ptt_trim_end_ms` clamped safely to `0..=500`.
    pub fn effective_ptt_trim_end_ms(&self) -> u32 {
        self.ptt_trim_end_ms.min(MAX_PTT_TRIM_END_MS)
    }

    /// Return `true` when a non-empty `stt_url` is configured.
    pub fn is_stt_configured(&self) -> bool {
        self.stt_url
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }
}

impl fmt::Debug for VoiceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceConfig")
            .field("stt_url", &self.stt_url)
            .field("stt_model", &self.stt_model)
            .field("stt_language", &self.stt_language)
            .field(
                "stt_api_key",
                &self.stt_api_key.as_ref().map(|_| "<REDACTED>"),
            )
            .field("ptt_max_secs", &self.ptt_max_secs)
            .field("tts_for_typed_prompts", &self.tts_for_typed_prompts)
            .field("tts_url", &self.tts_url)
            .field("tts_model", &self.tts_model)
            .field("tts_voice", &self.tts_voice)
            .field("tts_lead_in_ms", &self.tts_lead_in_ms)
            .field("ptt_trim_start_ms", &self.ptt_trim_start_ms)
            .field("ptt_trim_end_ms", &self.ptt_trim_end_ms)
            .field("pipewire_runtime_dir", &self.pipewire_runtime_dir)
            .finish()
    }
}

/// Persistent user configuration for ClawZero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClawZeroConfig {
    /// Configured OpenClaw Gateway WebSocket URL, if any.
    pub gateway_url: Option<String>,
    /// Saved Gateway profiles (up to [`MAX_GATEWAY_PROFILES`]).
    #[serde(default)]
    pub profiles: Vec<GatewayProfile>,
    /// Index of the active profile in `profiles`.
    #[serde(default)]
    pub active_profile: usize,
    /// Opt-in hardware capabilities exposed to the OpenClaw Gateway.
    #[serde(default)]
    pub capabilities: CapabilityConfig,
    /// Default `camera.snap` capture resolution preset.
    #[serde(default)]
    pub camera_resolution: CameraResolution,
    /// Default `camera.snap` JPEG quality (`10..=95`; UI presets `60`, `75`, `90`).
    #[serde(default = "default_camera_quality")]
    pub camera_quality: u8,
    /// Default `camera.snap` rotation in degrees (`0` or `180`).
    #[serde(default = "default_camera_rotation")]
    pub camera_rotation: u16,
    /// Opt-in microphone capture (`audio.record`; disabled by default).
    #[serde(default)]
    pub audio_mic_enabled: bool,
    /// Opt-in speaker playback (`audio.play`; disabled by default).
    #[serde(default)]
    pub audio_speaker_enabled: bool,
    /// Play a short chime on incoming non-passive `system.notify` when speaker is enabled.
    #[serde(default = "default_true")]
    pub notify_chime_enabled: bool,
    /// ALSA PCM device string for `arecord` / `aplay`.
    #[serde(default = "default_audio_device")]
    pub audio_device: String,
    /// Opt-in GNSS location reporting (`location.get`; disabled by default).
    #[serde(default)]
    pub location_enabled: bool,
    /// Opt-in onboard IMU & Grove I2C sensor telemetry (`sensors.read`; disabled by default).
    #[serde(default)]
    pub sensors_enabled: bool,
    /// Optional explicit OpenClaw chat session key override (defaults to `node-<device_id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_session_key: Option<String>,
    /// Push-to-Talk STT and spoken reply TTS configuration.
    #[serde(default)]
    pub voice: VoiceConfig,
    /// Optional explicit hardware device path overrides.
    #[serde(default)]
    pub hardware: HardwareOverrides,
}

impl Default for ClawZeroConfig {
    fn default() -> Self {
        Self {
            gateway_url: None,
            profiles: Vec::new(),
            active_profile: 0,
            capabilities: CapabilityConfig::default(),
            camera_resolution: CameraResolution::default(),
            camera_quality: DEFAULT_CAMERA_QUALITY,
            camera_rotation: DEFAULT_CAMERA_ROTATION,
            audio_mic_enabled: false,
            audio_speaker_enabled: false,
            notify_chime_enabled: true,
            audio_device: DEFAULT_AUDIO_DEVICE.to_string(),
            location_enabled: false,
            sensors_enabled: false,
            chat_session_key: None,
            voice: VoiceConfig::default(),
            hardware: HardwareOverrides::default(),
        }
    }
}

impl ClawZeroConfig {
    /// Resolve the active OpenClaw chat session key, defaulting to `node-<device_id>`.
    pub fn effective_chat_session_key(&self, device_id: &str) -> String {
        self.chat_session_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("node-{device_id}"))
    }

    /// Resolve effective camera rotation, honoring legacy `hardware.camera_rotation` if present.
    pub fn effective_camera_rotation(&self) -> u16 {
        self.hardware
            .camera_rotation
            .unwrap_or(self.camera_rotation)
    }

    /// Return the currently active [`GatewayProfile`], if any.
    pub fn active_gateway_profile(&self) -> Option<&GatewayProfile> {
        self.profiles.get(self.active_profile)
    }

    /// Migrate a legacy single-gateway config/credential pair into Profile 0 if `profiles` is empty.
    /// Returns `true` if `profiles` was modified.
    pub fn migrate_legacy_profile(
        &mut self,
        cred_url: Option<&str>,
        cred_pin: Option<&str>,
        cred_grant: Option<&DeviceGrant>,
    ) -> bool {
        if self.profiles.len() > MAX_GATEWAY_PROFILES {
            self.profiles.truncate(MAX_GATEWAY_PROFILES);
        }
        if !self.profiles.is_empty() {
            if self.active_profile >= self.profiles.len() {
                self.active_profile = 0;
            }
            return false;
        }
        let Some(url) = cred_url
            .or(self.gateway_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            self.active_profile = 0;
            return false;
        };
        let url_owned = url.to_string();
        self.profiles.push(GatewayProfile {
            name: derive_profile_name_from_url(&url_owned),
            gateway_url: url_owned.clone(),
            token: None,
            tls_fingerprint: cred_pin.map(ToString::to_string),
            grant: cred_grant.cloned(),
            operator_device_token: None,
        });
        self.active_profile = 0;
        self.gateway_url = Some(url_owned);
        true
    }
}

/// Capability toggles advertised in the Gateway `connect` frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityConfig {
    /// Whether `device.info` / `device.status` telemetry is enabled.
    #[serde(default = "default_true")]
    pub telemetry_enabled: bool,
    /// Whether `camera.snap` is enabled (disabled by default for privacy).
    #[serde(default)]
    pub camera_enabled: bool,
}

impl Default for CapabilityConfig {
    fn default() -> Self {
        Self {
            telemetry_enabled: true,
            camera_enabled: false,
        }
    }
}

/// Optional overrides for auto-detected Linux device nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareOverrides {
    /// Override for `/dev/fb0` framebuffer path.
    pub framebuffer_path: Option<String>,
    /// Override for `/dev/input/event*` keyboard path.
    pub keyboard_evdev_path: Option<String>,
    /// Override for `/sys/class/power_supply/*` battery sysfs directory.
    pub power_supply_path: Option<String>,
    /// Override for `/usr/bin/rpicam-still` camera CLI binary (or `"mock"` for testing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_bin: Option<String>,
    /// Camera rotation in degrees for `rpicam-still` (`0` or `180`; defaults to `180` on Cardputer Zero).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_rotation: Option<u16>,
}

impl ClawZeroConfig {
    /// Resolve the default configuration file path from environment variables.
    ///
    /// Precedence:
    /// 1. `CLAWZERO_CONFIG_PATH` (explicit file path)
    /// 2. `CONFIGURATION_DIRECTORY/config.json` (set by systemd `ConfigurationDirectory=clawzero`)
    /// 3. `XDG_CONFIG_HOME/clawzero/config.json`
    /// 4. `HOME/.config/clawzero/config.json` (or `USERPROFILE` on Windows)
    /// 5. Fallback (`/etc/clawzero/config.json` on Linux, `./clawzero-config.json` elsewhere)
    pub fn default_path() -> PathBuf {
        if let Ok(path) = std::env::var(CONFIG_PATH_ENV) {
            if !path.trim().is_empty() {
                return PathBuf::from(path);
            }
        }
        if let Ok(dir) = std::env::var("CONFIGURATION_DIRECTORY") {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir).join("config.json");
            }
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("clawzero").join("config.json");
            }
        }
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join(".config")
                    .join("clawzero")
                    .join("config.json");
            }
        }
        #[cfg(target_os = "linux")]
        {
            PathBuf::from("/etc/clawzero/config.json")
        }
        #[cfg(not(target_os = "linux"))]
        {
            PathBuf::from("clawzero-config.json")
        }
    }

    /// Load configuration from `path`, returning `Default` if the file does not exist.
    pub fn load(path: &Path) -> Result<Self, ClawZeroError> {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
                ClawZeroError::Config(format!("failed to parse {}: {e}", path.display()))
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(ClawZeroError::Io(err)),
        }
    }

    /// Atomically persist configuration to `path` with `0600` permissions on Unix.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ClawZeroError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        if !parent.exists() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.json");
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let serialized = serde_json::to_string_pretty(self)
            .map_err(|e| ClawZeroError::Config(format!("failed to serialize config: {e}")))?;

        let write_result = (|| -> Result<(), ClawZeroError> {
            let mut file = open_private_file(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;

    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_disables_opt_in_camera() {
        let cfg = ClawZeroConfig::default();
        assert!(cfg.gateway_url.is_none());
        assert!(cfg.capabilities.telemetry_enabled);
        assert!(!cfg.capabilities.camera_enabled);
    }

    #[test]
    fn config_round_trips_json() {
        let cfg = ClawZeroConfig {
            gateway_url: Some("wss://gateway.example.ts.net".to_string()),
            profiles: vec![GatewayProfile {
                name: "tailscale".to_string(),
                gateway_url: "wss://gateway.example.ts.net".to_string(),
                token: Some("tok-secret".to_string()),
                tls_fingerprint: None,
                grant: None,
                operator_device_token: Some("op-tok-secret".to_string()),
            }],
            active_profile: 0,
            capabilities: CapabilityConfig {
                telemetry_enabled: false,
                camera_enabled: true,
            },
            camera_resolution: CameraResolution::Fhd1920x1080,
            camera_quality: 90,
            camera_rotation: 0,
            audio_mic_enabled: true,
            audio_speaker_enabled: true,
            notify_chime_enabled: false,
            audio_device: "plughw:CARD=ES8389Audio,DEV=0".to_string(),
            location_enabled: true,
            sensors_enabled: true,
            chat_session_key: Some("custom-session".to_string()),
            voice: VoiceConfig::default(),
            hardware: HardwareOverrides::default(),
        };

        let json = serde_json::to_string(&cfg).expect("serialize config");
        let parsed: ClawZeroConfig = serde_json::from_str(&json).expect("deserialize config");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn deserializes_v0_1_1_config_without_camera_setting_fields() {
        let legacy_json = r#"{
            "gateway_url": "wss://openclaw.example.com",
            "capabilities": {
                "telemetry_enabled": true,
                "camera_enabled": false
            },
            "hardware": {
                "framebuffer_path": null,
                "keyboard_evdev_path": null,
                "power_supply_path": null
            }
        }"#;
        let parsed: ClawZeroConfig =
            serde_json::from_str(legacy_json).expect("deserialize legacy v0.1.1 config");
        assert_eq!(
            parsed.gateway_url.as_deref(),
            Some("wss://openclaw.example.com")
        );
        assert_eq!(parsed.camera_resolution, CameraResolution::Hd1280x720);
        assert_eq!(parsed.camera_quality, 75);
        assert_eq!(parsed.camera_rotation, 180);
        assert_eq!(parsed.effective_camera_rotation(), 180);
        assert!(!parsed.audio_mic_enabled);
        assert!(!parsed.audio_speaker_enabled);
        assert!(parsed.notify_chime_enabled);
        assert_eq!(parsed.audio_device, DEFAULT_AUDIO_DEVICE);
        assert!(!parsed.location_enabled);
        assert!(!parsed.sensors_enabled);
        assert!(parsed.profiles.is_empty());
        assert_eq!(parsed.active_profile, 0);

        let mut migrated = parsed;
        assert!(migrated.migrate_legacy_profile(None, None, None));
        assert_eq!(migrated.profiles.len(), 1);
        assert_eq!(migrated.active_profile, 0);
        assert_eq!(migrated.profiles[0].name, "openclaw.example.com");
        assert_eq!(
            migrated.profiles[0].gateway_url,
            "wss://openclaw.example.com"
        );
    }

    #[test]
    fn save_atomic_and_load_persists_config() {
        let dir = std::env::temp_dir().join(format!(
            "clawzero-cfg-test-{}-{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("config.json");

        let cfg = ClawZeroConfig {
            gateway_url: Some("wss://node.example.ts.net".to_string()),
            profiles: Vec::new(),
            active_profile: 0,
            capabilities: CapabilityConfig {
                telemetry_enabled: true,
                camera_enabled: true,
            },
            camera_resolution: CameraResolution::Vga640x480,
            camera_quality: 60,
            camera_rotation: 180,
            audio_mic_enabled: true,
            audio_speaker_enabled: false,
            notify_chime_enabled: true,
            audio_device: DEFAULT_AUDIO_DEVICE.to_string(),
            location_enabled: true,
            sensors_enabled: false,
            chat_session_key: None,
            voice: VoiceConfig::default(),
            hardware: HardwareOverrides::default(),
        };

        cfg.save_atomic(&path).expect("save config");
        let loaded = ClawZeroConfig::load(&path).expect("load config");
        assert_eq!(loaded, cfg);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backwards_compatible_profile_without_operator_token_preserves_device_token() {
        let old_json = r#"{
            "gateway_url": "wss://openclaw.example.com",
            "profiles": [{
                "name": "home",
                "gateway_url": "wss://openclaw.example.com",
                "grant": {
                    "deviceToken": "node-role-token-123",
                    "role": "node",
                    "scopes": []
                }
            }],
            "active_profile": 0
        }"#;
        let mut parsed: ClawZeroConfig = serde_json::from_str(old_json)
            .expect("deserialize old config without operator_device_token");
        assert_eq!(parsed.profiles.len(), 1);
        assert!(parsed.profiles[0].operator_device_token.is_none());
        assert_eq!(
            parsed.profiles[0]
                .grant
                .as_ref()
                .map(|g| g.device_token.as_str()),
            Some("node-role-token-123")
        );

        // Saving operator_device_token must preserve node device_token
        parsed.profiles[0].operator_device_token = Some("operator-role-token-456".to_string());
        let reserialized = serde_json::to_string(&parsed).expect("serialize");
        let reloaded: ClawZeroConfig = serde_json::from_str(&reserialized).expect("re-parse");
        assert_eq!(
            reloaded.profiles[0]
                .grant
                .as_ref()
                .map(|g| g.device_token.as_str()),
            Some("node-role-token-123")
        );
        assert_eq!(
            reloaded.profiles[0].operator_device_token.as_deref(),
            Some("operator-role-token-456")
        );
    }

    #[test]
    fn voice_config_defaults_backwards_compat_and_redacts_api_key() {
        let old_json = r#"{ "gateway_url": "wss://openclaw.example.com" }"#;
        let parsed: ClawZeroConfig =
            serde_json::from_str(old_json).expect("deserialize config without voice key");
        assert!(!parsed.voice.tts_for_typed_prompts);
        assert_eq!(parsed.voice.stt_model, DEFAULT_STT_MODEL);
        assert_eq!(parsed.voice.stt_language.as_deref(), Some("en"));
        assert_eq!(parsed.voice.ptt_max_secs, 30);
        assert_eq!(parsed.voice.tts_lead_in_ms, 650);
        assert_eq!(parsed.voice.ptt_trim_start_ms, 250);
        assert_eq!(parsed.voice.ptt_trim_end_ms, 120);
        assert_eq!(parsed.voice.pipewire_runtime_dir, "/run/pipewire-shared");
        assert!(!parsed.voice.is_stt_configured());

        let with_key = VoiceConfig {
            stt_url: Some("https://speaches.example.com/v1/audio/transcriptions".to_string()),
            stt_api_key: Some("super-secret-stt-key-123".to_string()),
            ptt_max_secs: 120,
            tts_lead_in_ms: 9_999,
            ptt_trim_start_ms: 5_000,
            ptt_trim_end_ms: 2_000,
            ..VoiceConfig::default()
        };
        assert_eq!(with_key.effective_ptt_max_secs(), 60);
        assert_eq!(with_key.effective_tts_lead_in_ms(), 1_500);
        assert_eq!(with_key.effective_ptt_trim_start_ms(), 1_000);
        assert_eq!(with_key.effective_ptt_trim_end_ms(), 500);
        assert!(with_key.is_stt_configured());
        let dbg = format!("{with_key:?}");
        assert!(!dbg.contains("super-secret-stt-key-123"));
        assert!(dbg.contains("<REDACTED>"));
    }
}
