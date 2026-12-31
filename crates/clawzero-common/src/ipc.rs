#[cfg(target_os = "linux")]
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{
    default_audio_device, default_camera_quality, default_camera_rotation, CameraResolution,
    CapabilityConfig, DEFAULT_AUDIO_DEVICE, DEFAULT_CAMERA_QUALITY, DEFAULT_CAMERA_ROTATION,
};

fn default_true() -> bool {
    true
}

/// Default Linux Unix domain socket path for `clawzero-daemon`.
pub const DEFAULT_LINUX_IPC_SOCK: &str = "/run/clawzero/ipc.sock";

/// Default non-Linux loopback TCP address for local development and testing.
pub const DEFAULT_FALLBACK_IPC_ADDR: &str = "127.0.0.1:47291";

/// Environment variable overriding the IPC socket path (Linux) or TCP address (non-Linux).
pub const IPC_SOCK_ENV: &str = "CLAWZERO_IPC_SOCK";

/// Maximum single JSON-line IPC frame length (64 KiB).
pub const MAX_IPC_LINE_BYTES: usize = 64 * 1024;

/// Platform-appropriate IPC endpoint for communicating with `clawzero-daemon`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcEndpoint {
    #[cfg(target_os = "linux")]
    Unix(PathBuf),
    #[cfg(not(target_os = "linux"))]
    Tcp(String),
}

impl IpcEndpoint {
    /// Resolve the IPC endpoint from `CLAWZERO_IPC_SOCK` (or `RUNTIME_DIRECTORY` on Linux).
    pub fn from_env() -> Self {
        #[cfg(target_os = "linux")]
        {
            if let Ok(path) = std::env::var(IPC_SOCK_ENV) {
                if !path.trim().is_empty() {
                    return Self::Unix(PathBuf::from(path));
                }
            }
            if let Ok(runtime_dir) = std::env::var("RUNTIME_DIRECTORY") {
                if !runtime_dir.trim().is_empty() {
                    return Self::Unix(PathBuf::from(runtime_dir).join("ipc.sock"));
                }
            }
            Self::Unix(PathBuf::from(DEFAULT_LINUX_IPC_SOCK))
        }

        #[cfg(not(target_os = "linux"))]
        {
            if let Ok(addr) = std::env::var(IPC_SOCK_ENV) {
                if !addr.trim().is_empty() {
                    return Self::Tcp(addr);
                }
            }
            Self::Tcp(DEFAULT_FALLBACK_IPC_ADDR.to_string())
        }
    }

    #[cfg(target_os = "linux")]
    pub fn unix(path: impl Into<PathBuf>) -> Self {
        Self::Unix(path.into())
    }

    #[cfg(not(target_os = "linux"))]
    pub fn tcp(addr: impl Into<String>) -> Self {
        Self::Tcp(addr.into())
    }
}

impl std::fmt::Display for IpcEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(target_os = "linux")]
            Self::Unix(path) => write!(f, "unix://{}", path.display()),
            #[cfg(not(target_os = "linux"))]
            Self::Tcp(addr) => write!(f, "tcp://{addr}"),
        }
    }
}

/// Toggleable node capability identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Telemetry,
    Camera,
    Mic,
    Speaker,
    Chime,
    Location,
    Sensors,
}

/// Detected M5Stack Grove I2C sensor unit (e.g., Unit ENV III with SHT30 + QMP6988).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroveSensorInfo {
    pub device: String,
    pub sensors: Vec<String>,
    pub i2c_bus: String,
    /// UTC Unix timestamp in seconds when the Grove port was probed.
    pub probed_at: u64,
}

/// Detected Cardputer Zero EXT.CAP expansion hardware (e.g., Cap LoRa-1262 with ATGM336H-6N GNSS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpansionCapInfo {
    pub id: String,
    pub name: String,
    pub gnss_present: bool,
    pub i2c_expander_0x43: bool,
    pub uart_device: String,
    /// UTC Unix timestamp in seconds when the expansion cap was probed.
    pub probed_at: u64,
}

/// Connection lifecycle state between `clawzero-daemon` and the OpenClaw Gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    PendingApproval,
    Connected,
}

/// OpenClaw `system.notify` notification priority level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationPriority {
    Passive,
    #[default]
    Active,
    TimeSensitive,
}

/// OpenClaw `system.notify` delivery mode hint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationDelivery {
    System,
    Overlay,
    #[default]
    Auto,
}

/// Direction of a message stored in the `4:Msgs` ring buffer (ready for CZ-17/18 two-way threads).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    #[default]
    Incoming,
    Outgoing,
}

/// A stored `system.notify` notification entry in the daemon's bounded ring buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationEntry {
    pub id: u64,
    pub title: String,
    pub body: String,
    pub priority: NotificationPriority,
    pub delivery: NotificationDelivery,
    /// UTC Unix timestamp in seconds when the notification was received.
    pub timestamp_secs: u64,
    pub read: bool,
    #[serde(default)]
    pub direction: MessageDirection,
}

/// Redacted summary of a saved Gateway profile returned over IPC / CLI (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayProfileSummary {
    pub index: usize,
    pub name: String,
    pub gateway_url: String,
    pub has_token: bool,
    pub has_grant: bool,
    pub has_tls_pin: bool,
    pub active: bool,
}

/// Current Gateway connection state of the companion `role: "operator"` socket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorState {
    #[default]
    Disconnected,
    Connecting,
    AwaitingApproval,
    Connected,
}

/// Current voice interaction state for Push-to-Talk (PTT) and spoken replies (TTS).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    #[default]
    Idle,
    Recording,
    Transcribing,
    Speaking,
}

/// Snapshot of daemon and device state displayed by `clawzero-ui`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStatus {
    pub daemon_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub uptime_secs: u64,
    pub connection_state: ConnectionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    pub gateway_url: Option<String>,
    pub capabilities: CapabilityConfig,
    #[serde(default)]
    pub camera_resolution: CameraResolution,
    #[serde(default = "default_camera_quality")]
    pub camera_quality: u8,
    #[serde(default = "default_camera_rotation")]
    pub camera_rotation: u16,
    #[serde(default)]
    pub audio_mic_enabled: bool,
    #[serde(default)]
    pub audio_speaker_enabled: bool,
    #[serde(default = "default_true")]
    pub notify_chime_enabled: bool,
    #[serde(default = "default_audio_device")]
    pub audio_device: String,
    #[serde(default)]
    pub location_enabled: bool,
    #[serde(default)]
    pub sensors_enabled: bool,
    #[serde(default)]
    pub imu_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expansion_cap: Option<ExpansionCapInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grove_sensor: Option<GroveSensorInfo>,
    pub battery_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_rssi_dbm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_rss_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_name: Option<String>,
    #[serde(default)]
    pub active_profile_index: usize,
    #[serde(default)]
    pub profile_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_command_at: Option<u64>,
    #[serde(default)]
    pub unread_notifications: usize,
    #[serde(default)]
    pub awaiting_reply: bool,
    #[serde(default)]
    pub operator_state: OperatorState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_error: Option<String>,
    #[serde(default)]
    pub voice_state: VoiceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_error: Option<String>,
    #[serde(default)]
    pub ptt_elapsed_ms: u32,
    #[serde(default)]
    pub stt_configured: bool,
    #[serde(default)]
    pub tts_for_typed_prompts: bool,
}

impl Default for NodeStatus {
    fn default() -> Self {
        Self {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            device_id: None,
            uptime_secs: 0,
            connection_state: ConnectionState::Disconnected,
            status_message: None,
            gateway_url: None,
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
            imu_present: false,
            expansion_cap: None,
            grove_sensor: None,
            battery_percent: None,
            wifi_rssi_dbm: None,
            daemon_rss_kb: None,
            active_profile_name: None,
            active_profile_index: 0,
            profile_count: 0,
            last_command: None,
            last_command_at: None,
            unread_notifications: 0,
            awaiting_reply: false,
            operator_state: OperatorState::Disconnected,
            operator_error: None,
            voice_state: VoiceState::Idle,
            voice_error: None,
            ptt_elapsed_ms: 0,
            stt_configured: false,
            tts_for_typed_prompts: false,
        }
    }
}

/// LAN OpenClaw Gateway discovered via `_openclaw-gw._tcp.local.` mDNS/DNS-SD.
///
/// The `url` is strictly constructed from the resolved SRV + A/AAAA endpoint (CVE-2026-26327).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredGateway {
    pub display_name: String,
    pub url: String,
    pub resolved_ip: String,
    pub port: u16,
    pub tls: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Local JSON-lines IPC request sent from `clawzero-ui` (or CLI) to `clawzero-daemon`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    Status,
    DiscoverGateways {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    SetCapability {
        capability: Capability,
        enabled: bool,
    },
    SetCameraSettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolution: Option<CameraResolution>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rotation: Option<u16>,
    },
    StartPairing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        setup_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gateway_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tls_fingerprint: Option<String>,
        #[serde(default)]
        from_mdns: bool,
    },
    Disconnect {
        #[serde(default)]
        forget: bool,
    },
    ListNotifications,
    MarkNotificationRead {
        id: u64,
    },
    ClearNotifications,
    ProbeExpansion,
    ListProfiles,
    SwitchProfile {
        index: usize,
    },
    SaveProfile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gateway_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tls_fingerprint: Option<String>,
    },
    DeleteProfile {
        index: usize,
    },
    ReadSensors {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include: Option<Vec<String>>,
    },
    SendPrompt {
        message: String,
    },
    PttStart,
    PttStop,
    PttCancel,
    TtsStop,
    SetTtsForTypedPrompts {
        enabled: bool,
    },
    SpeakText {
        text: String,
    },
}

impl std::fmt::Debug for IpcRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ping => write!(f, "Ping"),
            Self::Status => write!(f, "Status"),
            Self::DiscoverGateways { timeout_ms } => f
                .debug_struct("DiscoverGateways")
                .field("timeout_ms", timeout_ms)
                .finish(),
            Self::SetCapability {
                capability,
                enabled,
            } => f
                .debug_struct("SetCapability")
                .field("capability", capability)
                .field("enabled", enabled)
                .finish(),
            Self::SetCameraSettings {
                resolution,
                quality,
                rotation,
            } => f
                .debug_struct("SetCameraSettings")
                .field("resolution", resolution)
                .field("quality", quality)
                .field("rotation", rotation)
                .finish(),
            Self::StartPairing {
                setup_code,
                gateway_url,
                token,
                tls_fingerprint,
                from_mdns,
            } => f
                .debug_struct("StartPairing")
                .field("setup_code", &setup_code.as_ref().map(|_| "[REDACTED]"))
                .field("gateway_url", gateway_url)
                .field("token", &token.as_ref().map(|_| "[REDACTED]"))
                .field("tls_fingerprint", tls_fingerprint)
                .field("from_mdns", from_mdns)
                .finish(),
            Self::Disconnect { forget } => f
                .debug_struct("Disconnect")
                .field("forget", forget)
                .finish(),
            Self::ListNotifications => write!(f, "ListNotifications"),
            Self::MarkNotificationRead { id } => f
                .debug_struct("MarkNotificationRead")
                .field("id", id)
                .finish(),
            Self::ClearNotifications => write!(f, "ClearNotifications"),
            Self::ProbeExpansion => write!(f, "ProbeExpansion"),
            Self::ListProfiles => write!(f, "ListProfiles"),
            Self::SwitchProfile { index } => f
                .debug_struct("SwitchProfile")
                .field("index", index)
                .finish(),
            Self::SaveProfile {
                name,
                gateway_url,
                token,
                tls_fingerprint,
            } => f
                .debug_struct("SaveProfile")
                .field("name", name)
                .field("gateway_url", gateway_url)
                .field("token", &token.as_ref().map(|_| "[REDACTED]"))
                .field("tls_fingerprint", tls_fingerprint)
                .finish(),
            Self::DeleteProfile { index } => f
                .debug_struct("DeleteProfile")
                .field("index", index)
                .finish(),
            Self::ReadSensors { include } => f
                .debug_struct("ReadSensors")
                .field("include", include)
                .finish(),
            Self::SendPrompt { message } => f
                .debug_struct("SendPrompt")
                .field("message_len", &message.len())
                .finish(),
            Self::PttStart => write!(f, "PttStart"),
            Self::PttStop => write!(f, "PttStop"),
            Self::PttCancel => write!(f, "PttCancel"),
            Self::TtsStop => write!(f, "TtsStop"),
            Self::SetTtsForTypedPrompts { enabled } => f
                .debug_struct("SetTtsForTypedPrompts")
                .field("enabled", enabled)
                .finish(),
            Self::SpeakText { text } => f
                .debug_struct("SpeakText")
                .field("text_len", &text.len())
                .finish(),
        }
    }
}

/// Local JSON-lines IPC response sent from `clawzero-daemon` to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong,
    Status(Box<NodeStatus>),
    DiscoveredGateways {
        gateways: Vec<DiscoveredGateway>,
    },
    Notifications {
        notifications: Vec<NotificationEntry>,
        unread_count: usize,
    },
    ExpansionProbe {
        expansion_cap: Option<ExpansionCapInfo>,
    },
    Profiles {
        profiles: Vec<GatewayProfileSummary>,
        active_profile: usize,
    },
    Sensors {
        payload: serde_json::Value,
    },
    PromptSent {
        id: u64,
        session_key: String,
    },
    Ok {
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_messages_serialize_and_deserialize() {
        let requests = [
            IpcRequest::Ping,
            IpcRequest::Status,
            IpcRequest::SetCapability {
                capability: Capability::Camera,
                enabled: true,
            },
            IpcRequest::SetCameraSettings {
                resolution: Some(CameraResolution::Fhd1920x1080),
                quality: Some(90),
                rotation: Some(0),
            },
            IpcRequest::DiscoverGateways {
                timeout_ms: Some(2500),
            },
            IpcRequest::StartPairing {
                setup_code: None,
                gateway_url: Some("wss://gw.example.ts.net".to_string()),
                token: None,
                tls_fingerprint: None,
                from_mdns: false,
            },
            IpcRequest::Disconnect { forget: false },
            IpcRequest::ListNotifications,
            IpcRequest::MarkNotificationRead { id: 7 },
            IpcRequest::ClearNotifications,
            IpcRequest::ProbeExpansion,
            IpcRequest::ListProfiles,
            IpcRequest::SwitchProfile { index: 1 },
            IpcRequest::SaveProfile {
                name: Some("lan".to_string()),
                gateway_url: Some("ws://192.168.1.50:18789".to_string()),
                token: None,
                tls_fingerprint: None,
            },
            IpcRequest::DeleteProfile { index: 0 },
        ];

        for req in requests {
            let json = serde_json::to_string(&req).expect("serialize request");
            let parsed: IpcRequest = serde_json::from_str(&json).expect("deserialize request");
            assert_eq!(parsed, req);
        }

        let responses = [
            IpcResponse::Pong,
            IpcResponse::Status(Box::default()),
            IpcResponse::Notifications {
                notifications: vec![NotificationEntry {
                    id: 1,
                    title: "Hello".to_string(),
                    body: "World".to_string(),
                    priority: NotificationPriority::TimeSensitive,
                    delivery: NotificationDelivery::Overlay,
                    timestamp_secs: 1_700_000_000,
                    read: false,
                    direction: MessageDirection::Incoming,
                }],
                unread_count: 1,
            },
            IpcResponse::Profiles {
                profiles: vec![GatewayProfileSummary {
                    index: 0,
                    name: "lan".to_string(),
                    gateway_url: "ws://192.168.1.50:18789".to_string(),
                    has_token: false,
                    has_grant: true,
                    has_tls_pin: false,
                    active: true,
                }],
                active_profile: 0,
            },
            IpcResponse::Ok {
                message: Some("queued".to_string()),
            },
            IpcResponse::Error {
                code: "not_implemented".to_string(),
                message: "pairing pending CZ-4".to_string(),
            },
        ];

        for resp in responses {
            let json = serde_json::to_string(&resp).expect("serialize response");
            let parsed: IpcResponse = serde_json::from_str(&json).expect("deserialize response");
            assert_eq!(parsed, resp);
        }
    }
}
