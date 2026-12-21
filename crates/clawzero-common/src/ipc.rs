use serde::{Deserialize, Serialize};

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
    pub connection_state: ConnectionState,
    pub gateway_url: Option<String>,
    pub camera_enabled: bool,
    pub battery_percent: Option<u8>,
}

impl Default for NodeStatus {
    fn default() -> Self {
        Self {
            connection_state: ConnectionState::Disconnected,
            gateway_url: None,
            camera_enabled: false,
            battery_percent: None,
        }
    }
}

/// Local IPC request sent from `clawzero-ui` to `clawzero-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    GetStatus,
    SetCameraEnabled { enabled: bool },
    Connect { gateway_url: String },
    Disconnect,
}

/// Local IPC response sent from `clawzero-daemon` to `clawzero-ui`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Status(NodeStatus),
    Ok,
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_messages_serialize_and_deserialize() {
        let req = IpcRequest::SetCameraEnabled { enabled: true };
        let req_json = serde_json::to_string(&req).expect("serialize request");
        let parsed_req: IpcRequest = serde_json::from_str(&req_json).expect("deserialize request");
        assert_eq!(parsed_req, req);

        let resp = IpcResponse::Status(NodeStatus::default());
        let resp_json = serde_json::to_string(&resp).expect("serialize response");
        let parsed_resp: IpcResponse =
            serde_json::from_str(&resp_json).expect("deserialize response");
        assert_eq!(parsed_resp, resp);
    }
}
