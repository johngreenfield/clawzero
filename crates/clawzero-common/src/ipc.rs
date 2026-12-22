#[cfg(target_os = "linux")]
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::CapabilityConfig;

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
    pub battery_percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_command: Option<String>,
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
            battery_percent: None,
            last_command: None,
        }
    }
}

/// Local JSON-lines IPC request sent from `clawzero-ui` (or CLI) to `clawzero-daemon`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    Status,
    SetCapability {
        capability: Capability,
        enabled: bool,
    },
    StartPairing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        setup_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gateway_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    Disconnect {
        #[serde(default)]
        forget: bool,
    },
}

impl std::fmt::Debug for IpcRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ping => write!(f, "Ping"),
            Self::Status => write!(f, "Status"),
            Self::SetCapability {
                capability,
                enabled,
            } => f
                .debug_struct("SetCapability")
                .field("capability", capability)
                .field("enabled", enabled)
                .finish(),
            Self::StartPairing {
                setup_code,
                gateway_url,
                token,
            } => f
                .debug_struct("StartPairing")
                .field("setup_code", &setup_code.as_ref().map(|_| "[REDACTED]"))
                .field("gateway_url", gateway_url)
                .field("token", &token.as_ref().map(|_| "[REDACTED]"))
                .finish(),
            Self::Disconnect { forget } => f
                .debug_struct("Disconnect")
                .field("forget", forget)
                .finish(),
        }
    }
}

/// Local JSON-lines IPC response sent from `clawzero-daemon` to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong,
    Status(NodeStatus),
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
            IpcRequest::StartPairing {
                setup_code: None,
                gateway_url: Some("wss://gw.example.ts.net".to_string()),
                token: None,
            },
            IpcRequest::Disconnect { forget: false },
        ];

        for req in requests {
            let json = serde_json::to_string(&req).expect("serialize request");
            let parsed: IpcRequest = serde_json::from_str(&json).expect("deserialize request");
            assert_eq!(parsed, req);
        }

        let responses = [
            IpcResponse::Pong,
            IpcResponse::Status(NodeStatus::default()),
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
