use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{CapabilityConfig, ClawZeroConfig};
use crate::identity::SignedDeviceChallenge;

/// Canonical OpenClaw Gateway client ID for a standalone node daemon
/// (`GATEWAY_CLIENT_IDS.NODE_HOST` in `packages/gateway-protocol/src/client-info.ts`).
pub const GATEWAY_CLIENT_ID_NODE_HOST: &str = "node-host";

/// Canonical OpenClaw Gateway client mode for a node (`GATEWAY_CLIENT_MODES.NODE`).
pub const GATEWAY_CLIENT_MODE_NODE: &str = "node";

/// Canonical OpenClaw node role.
pub const GATEWAY_ROLE_NODE: &str = "node";

/// Canonical OpenClaw companion operator client ID on Linux (`openclaw-linux`).
pub const GATEWAY_CLIENT_ID_OPERATOR_LINUX: &str = "openclaw-linux";

/// Canonical OpenClaw companion operator client mode (`backend`).
pub const GATEWAY_CLIENT_MODE_BACKEND: &str = "backend";

/// Canonical OpenClaw operator role.
pub const GATEWAY_ROLE_OPERATOR: &str = "operator";

/// Least-privilege scopes for the companion operator socket (no `operator.admin`).
pub const GATEWAY_OPERATOR_SCOPES: &[&str] = &["operator.read", "operator.write", "operator.talk"];

/// Safe maximum payload size for `node.invoke.result` (below OpenClaw's 200 KiB limit).
pub const MAX_NODE_INVOKE_RESULT_BYTES: usize = 180 * 1024;

/// Maximum payload size for `audio.record` `node.invoke.result` (holds up to ~1 MiB WAV base64-encoded).
pub const MAX_AUDIO_INVOKE_RESULT_BYTES: usize = 1536 * 1024;

/// Top-level OpenClaw Gateway WS v4 frame union (`GatewayFrameSchema`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum GatewayFrame {
    Req(RequestFrame),
    Res(ResponseFrame),
    Event(EventFrame),
}

/// Request frame (`type: "req"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestFrame {
    pub id: String,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// Response frame (`type: "res"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorShape>,
}

/// Event frame (`type: "event"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventFrame {
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

/// Gateway error payload (`ErrorShapeSchema`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorShape {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

/// Pre-connect `connect.challenge` event payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectChallengePayload {
    pub nonce: String,
    pub ts: u64,
}

/// `connect.params.client` metadata block (`ConnectParamsSchema.client`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectClientInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub version: String,
    pub platform: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_identifier: Option<String>,
    pub mode: String,
}

/// `connect.params.auth` credentials block (`ConnectParamsSchema.auth`).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectAuth {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bootstrap_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_token: Option<String>,
}

impl ConnectAuth {
    pub fn is_empty(&self) -> bool {
        self.token.is_none() && self.bootstrap_token.is_none() && self.device_token.is_none()
    }
}

impl fmt::Debug for ConnectAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectAuth")
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field(
                "bootstrap_token",
                &self.bootstrap_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "device_token",
                &self.device_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// `method: "connect"` params (`ConnectParamsSchema`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectParams {
    pub min_protocol: u32,
    pub max_protocol: u32,
    pub client: ConnectClientInfo,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub permissions: BTreeMap<String, bool>,
    pub role: String,
    pub scopes: Vec<String>,
    pub device: SignedDeviceChallenge,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<ConnectAuth>,
}

/// `hello-ok` auth section (`HelloOkSchema.auth`).
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloOkAuth {
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub device_token: Option<String>,
    pub role: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub issued_at_ms: Option<u64>,
}

impl fmt::Debug for HelloOkAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HelloOkAuth")
            .field("method", &self.method)
            .field(
                "device_token",
                &self.device_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("role", &self.role)
            .field("scopes", &self.scopes)
            .field("issued_at_ms", &self.issued_at_ms)
            .finish()
    }
}

/// `hello-ok` policy section (`HelloOkSchema.policy`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloOkPolicy {
    #[serde(default)]
    pub max_payload: Option<u64>,
    #[serde(default)]
    pub max_buffered_bytes: Option<u64>,
    #[serde(default)]
    pub tick_interval_ms: Option<u64>,
}

/// `hello-ok` response payload (`HelloOkSchema`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloOkPayload {
    #[serde(rename = "type")]
    pub kind: String,
    pub protocol: u32,
    #[serde(default)]
    pub auth: Option<HelloOkAuth>,
    #[serde(default)]
    pub policy: Option<HelloOkPolicy>,
}

/// Incoming `node.invoke.request` event payload (`NodeInvokeRequestEventSchema`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInvokeRequest {
    pub id: String,
    pub node_id: String,
    pub command: String,
    #[serde(rename = "paramsJSON", skip_serializing_if = "Option::is_none")]
    pub params_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Error body inside `node.invoke.result` (`NodeInvokeResultParamsSchema.error`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInvokeError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Outgoing `method: "node.event"` params (`NodeEventParamsSchema`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeEventParams {
    pub event: String,
    #[serde(rename = "payloadJSON", skip_serializing_if = "Option::is_none")]
    pub payload_json: Option<String>,
}

/// Build a `node.event` WS request frame for `chat.subscribe`.
pub fn build_chat_subscribe_frame(id: impl Into<String>, session_key: &str) -> GatewayFrame {
    let payload_json = serde_json::json!({ "sessionKey": session_key }).to_string();
    GatewayFrame::Req(RequestFrame {
        id: id.into(),
        method: "node.event".to_string(),
        params: serde_json::to_value(NodeEventParams {
            event: "chat.subscribe".to_string(),
            payload_json: Some(payload_json),
        })
        .ok(),
    })
}

/// Build a `node.event` WS request frame for `agent.request`.
pub fn build_agent_request_frame(
    id: impl Into<String>,
    session_key: &str,
    message: &str,
) -> GatewayFrame {
    let payload_json = serde_json::json!({
        "sessionKey": session_key,
        "message": message,
    })
    .to_string();
    GatewayFrame::Req(RequestFrame {
        id: id.into(),
        method: "node.event".to_string(),
        params: serde_json::to_value(NodeEventParams {
            event: "agent.request".to_string(),
            payload_json: Some(payload_json),
        })
        .ok(),
    })
}

/// Build a `sessions.messages.subscribe` RPC frame conforming strictly to
/// OpenClaw's closed-object `SessionsMessagesSubscribeParamsSchema` (`{ "key": ... }`).
pub fn build_sessions_messages_subscribe_frame(id: impl Into<String>, key: &str) -> GatewayFrame {
    GatewayFrame::Req(RequestFrame {
        id: id.into(),
        method: "sessions.messages.subscribe".to_string(),
        params: Some(serde_json::json!({ "key": key })),
    })
}

/// Build a `chat.send` RPC frame conforming strictly to OpenClaw's closed-object
/// `ChatSendParamsSchema` (`{ "sessionKey", "message", "idempotencyKey" }` ONLY).
pub fn build_chat_send_frame(
    id: impl Into<String>,
    session_key: &str,
    message: &str,
    idempotency_key: &str,
) -> GatewayFrame {
    GatewayFrame::Req(RequestFrame {
        id: id.into(),
        method: "chat.send".to_string(),
        params: Some(serde_json::json!({
            "sessionKey": session_key,
            "message": message,
            "idempotencyKey": idempotency_key,
        })),
    })
}

/// Build a `tts.speak` RPC frame over the companion operator socket (`{ "text": text }`).
pub fn build_tts_speak_frame(id: impl Into<String>, text: &str) -> GatewayFrame {
    GatewayFrame::Req(RequestFrame {
        id: id.into(),
        method: "tts.speak".to_string(),
        params: Some(serde_json::json!({ "text": text })),
    })
}

/// Outgoing `method: "node.invoke.result"` params (`NodeInvokeResultParamsSchema`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInvokeResultParams {
    pub id: String,
    pub node_id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(rename = "payloadJSON", skip_serializing_if = "Option::is_none")]
    pub payload_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<NodeInvokeError>,
}

/// Build dynamic `caps`, `commands`, and `permissions` for `connect` from user capability toggles.
///
/// Only enabled capabilities and their commands are advertised.
pub fn build_node_capabilities(
    cfg: &CapabilityConfig,
) -> (Vec<String>, Vec<String>, BTreeMap<String, bool>) {
    build_node_capabilities_with_audio(cfg, false, false)
}

/// Build dynamic `caps`, `commands`, and `permissions` from the full persisted [`ClawZeroConfig`].
pub fn build_node_capabilities_from_config(
    cfg: &ClawZeroConfig,
) -> (Vec<String>, Vec<String>, BTreeMap<String, bool>) {
    build_node_capabilities_all(
        &cfg.capabilities,
        cfg.audio_mic_enabled,
        cfg.audio_speaker_enabled,
        cfg.location_enabled,
        cfg.sensors_enabled,
    )
}

/// Build dynamic `caps`, `commands`, and `permissions` including opt-in audio capabilities.
pub fn build_node_capabilities_with_audio(
    cfg: &CapabilityConfig,
    audio_mic_enabled: bool,
    audio_speaker_enabled: bool,
) -> (Vec<String>, Vec<String>, BTreeMap<String, bool>) {
    build_node_capabilities_all(cfg, audio_mic_enabled, audio_speaker_enabled, false, false)
}

/// Build dynamic `caps`, `commands`, and `permissions` including opt-in audio and location capabilities.
pub fn build_node_capabilities_full(
    cfg: &CapabilityConfig,
    audio_mic_enabled: bool,
    audio_speaker_enabled: bool,
    location_enabled: bool,
) -> (Vec<String>, Vec<String>, BTreeMap<String, bool>) {
    build_node_capabilities_all(
        cfg,
        audio_mic_enabled,
        audio_speaker_enabled,
        location_enabled,
        false,
    )
}

/// Build dynamic `caps`, `commands`, and `permissions` including all opt-in hardware capabilities.
pub fn build_node_capabilities_all(
    cfg: &CapabilityConfig,
    audio_mic_enabled: bool,
    audio_speaker_enabled: bool,
    location_enabled: bool,
    sensors_enabled: bool,
) -> (Vec<String>, Vec<String>, BTreeMap<String, bool>) {
    let mut caps = Vec::new();
    let mut commands = Vec::new();
    let mut permissions = BTreeMap::new();

    if cfg.telemetry_enabled {
        caps.push("device".to_string());
        commands.push("device.info".to_string());
        commands.push("device.status".to_string());
    }

    // Safe non-invasive notification sink enabled by default on OpenClaw nodes.
    caps.push("system".to_string());
    commands.push("system.notify".to_string());

    if cfg.camera_enabled {
        caps.push("camera".to_string());
        commands.push("camera.snap".to_string());
        commands.push("camera.list".to_string());
        permissions.insert("camera".to_string(), true);
    } else {
        permissions.insert("camera".to_string(), false);
    }

    if audio_mic_enabled || audio_speaker_enabled {
        caps.push("audio".to_string());
    }
    if audio_mic_enabled {
        commands.push("audio.record".to_string());
    }
    if audio_speaker_enabled {
        commands.push("audio.play".to_string());
    }
    permissions.insert("microphone".to_string(), audio_mic_enabled);

    if location_enabled {
        caps.push("location".to_string());
        commands.push("location.get".to_string());
        permissions.insert("location".to_string(), true);
    } else {
        permissions.insert("location".to_string(), false);
    }

    if sensors_enabled {
        caps.push("sensors".to_string());
        commands.push("sensors.read".to_string());
        permissions.insert("sensors".to_string(), true);
    } else {
        permissions.insert("sensors".to_string(), false);
    }

    (caps, commands, permissions)
}

/// Detect whether a Gateway `connect` error indicates pairing approval is pending.
///
/// Returns `Some(optional_request_id)` if pairing is required, `None` otherwise.
pub fn detect_pairing_required(err: &ErrorShape) -> Option<Option<String>> {
    let details_code = err
        .details
        .as_ref()
        .and_then(|d| d.get("code"))
        .and_then(Value::as_str);

    let request_id = err
        .details
        .as_ref()
        .and_then(|d| d.get("requestId"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let details_reason = err
        .details
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str);

    if matches!(
        details_code,
        Some("PAIRING_REQUIRED" | "NOT_PAIRED" | "ROLE_UPGRADE" | "SCOPE_UPGRADE")
    ) {
        return Some(request_id);
    }

    if matches!(
        details_reason,
        Some("not-paired" | "role-upgrade" | "scope-upgrade" | "metadata-upgrade")
    ) {
        return Some(request_id);
    }

    if matches!(
        err.code.as_str(),
        "NOT_PAIRED" | "PAIRING_REQUIRED" | "ROLE_UPGRADE" | "SCOPE_UPGRADE"
    ) {
        return Some(request_id);
    }

    let msg_lower = err.message.to_ascii_lowercase();
    if msg_lower.contains("pairing required")
        || msg_lower.contains("not paired")
        || msg_lower.contains("pending approval")
        || msg_lower.contains("role-upgrade")
        || msg_lower.contains("scope-upgrade")
    {
        return Some(request_id);
    }

    None
}

/// Detect whether a Gateway `connect` error indicates the stored `deviceToken` is mismatched,
/// stale, or revoked so the daemon can halt reconnect spam and prompt the user to re-pair.
pub fn detect_device_token_rejected(err: &ErrorShape, used_device_token: bool) -> bool {
    let details_code = err
        .details
        .as_ref()
        .and_then(|d| d.get("code"))
        .and_then(Value::as_str);

    if matches!(
        details_code,
        Some("AUTH_DEVICE_TOKEN_MISMATCH" | "AUTH_DEVICE_TOKEN_STALE" | "AUTH_DEVICE_TOKEN_LEGACY")
    ) {
        return true;
    }

    if matches!(
        err.code.as_str(),
        "AUTH_DEVICE_TOKEN_MISMATCH" | "AUTH_DEVICE_TOKEN_STALE" | "AUTH_DEVICE_TOKEN_LEGACY"
    ) {
        return true;
    }

    if used_device_token {
        let msg_lower = err.message.to_ascii_lowercase();
        if msg_lower.contains("device token mismatch")
            || msg_lower.contains("token mismatch")
            || msg_lower.contains("token revoked")
            || msg_lower.contains("device token revoked")
            || msg_lower.contains("invalid device token")
        {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_capabilities_omit_disabled_commands() {
        let disabled = CapabilityConfig {
            telemetry_enabled: true,
            camera_enabled: false,
        };
        let (caps, cmds, perms) = build_node_capabilities(&disabled);
        assert_eq!(caps, vec!["device", "system"]);
        assert_eq!(cmds, vec!["device.info", "device.status", "system.notify"]);
        assert_eq!(perms.get("camera"), Some(&false));

        let enabled = CapabilityConfig {
            telemetry_enabled: true,
            camera_enabled: true,
        };
        let (caps, cmds, perms) = build_node_capabilities(&enabled);
        assert_eq!(caps, vec!["device", "system", "camera"]);
        assert_eq!(
            cmds,
            vec![
                "device.info",
                "device.status",
                "system.notify",
                "camera.snap",
                "camera.list"
            ]
        );
        assert_eq!(perms.get("camera"), Some(&true));
    }

    #[test]
    fn audio_capability_advertisement_matrix_matches_mic_and_speaker_flags() {
        let base = CapabilityConfig {
            telemetry_enabled: true,
            camera_enabled: false,
        };

        // Neither enabled
        let (caps, cmds, perms) = build_node_capabilities_with_audio(&base, false, false);
        assert!(!caps.iter().any(|c| c == "audio"));
        assert!(!cmds
            .iter()
            .any(|c| c == "audio.record" || c == "audio.play"));
        assert_eq!(perms.get("microphone"), Some(&false));

        // Mic only
        let (caps, cmds, perms) = build_node_capabilities_with_audio(&base, true, false);
        assert!(caps.iter().any(|c| c == "audio"));
        assert!(cmds.iter().any(|c| c == "audio.record"));
        assert!(!cmds.iter().any(|c| c == "audio.play"));
        assert_eq!(perms.get("microphone"), Some(&true));

        // Speaker only
        let (caps, cmds, perms) = build_node_capabilities_with_audio(&base, false, true);
        assert!(caps.iter().any(|c| c == "audio"));
        assert!(!cmds.iter().any(|c| c == "audio.record"));
        assert!(cmds.iter().any(|c| c == "audio.play"));
        assert_eq!(perms.get("microphone"), Some(&false));

        // Both enabled
        let (caps, cmds, perms) = build_node_capabilities_with_audio(&base, true, true);
        assert!(caps.iter().any(|c| c == "audio"));
        assert!(cmds.iter().any(|c| c == "audio.record"));
        assert!(cmds.iter().any(|c| c == "audio.play"));
        assert_eq!(perms.get("microphone"), Some(&true));
        assert!(!caps.iter().any(|c| c == "location"));
        assert!(!cmds.iter().any(|c| c == "location.get"));
        assert_eq!(perms.get("location"), Some(&false));

        // Location enabled
        let (caps, cmds, perms) = build_node_capabilities_full(&base, false, false, true);
        assert!(caps.iter().any(|c| c == "location"));
        assert!(cmds.iter().any(|c| c == "location.get"));
        assert_eq!(perms.get("location"), Some(&true));
        assert!(!caps.iter().any(|c| c == "sensors"));
        assert!(!cmds.iter().any(|c| c == "sensors.read"));

        // Sensors enabled
        let (caps, cmds, perms) = build_node_capabilities_all(&base, false, false, false, true);
        assert!(caps.iter().any(|c| c == "sensors"));
        assert!(cmds.iter().any(|c| c == "sensors.read"));
        assert_eq!(perms.get("sensors"), Some(&true));
    }

    #[test]
    fn detects_pairing_required_errors() {
        let v4_err = ErrorShape {
            code: "UNAUTHORIZED".to_string(),
            message: "device pairing required".to_string(),
            details: Some(serde_json::json!({
                "code": "PAIRING_REQUIRED",
                "reason": "not-paired",
                "requestId": "req-42"
            })),
            retryable: Some(true),
            retry_after_ms: None,
        };
        assert_eq!(
            detect_pairing_required(&v4_err),
            Some(Some("req-42".to_string()))
        );

        let legacy_err = ErrorShape {
            code: "NOT_PAIRED".to_string(),
            message: "not paired".to_string(),
            details: None,
            retryable: None,
            retry_after_ms: None,
        };
        assert_eq!(detect_pairing_required(&legacy_err), Some(None));

        let other_err = ErrorShape {
            code: "INVALID_REQUEST".to_string(),
            message: "bad schema".to_string(),
            details: None,
            retryable: None,
            retry_after_ms: None,
        };
        assert_eq!(detect_pairing_required(&other_err), None);
    }

    #[test]
    fn encodes_chat_subscribe_and_agent_request_node_event_frames() {
        let sub = build_chat_subscribe_frame("sub-1", "node-abc123");
        let sub_val = serde_json::to_value(&sub).expect("serialize chat.subscribe");
        assert_eq!(sub_val["type"], "req");
        assert_eq!(sub_val["id"], "sub-1");
        assert_eq!(sub_val["method"], "node.event");
        assert_eq!(sub_val["params"]["event"], "chat.subscribe");
        let sub_payload: serde_json::Value =
            serde_json::from_str(sub_val["params"]["payloadJSON"].as_str().unwrap()).unwrap();
        assert_eq!(sub_payload["sessionKey"], "node-abc123");

        let req = build_agent_request_frame("req-2", "node-abc123", "Hello OpenClaw");
        let req_val = serde_json::to_value(&req).expect("serialize agent.request");
        assert_eq!(req_val["type"], "req");
        assert_eq!(req_val["id"], "req-2");
        assert_eq!(req_val["method"], "node.event");
        assert_eq!(req_val["params"]["event"], "agent.request");
        let req_payload: serde_json::Value =
            serde_json::from_str(req_val["params"]["payloadJSON"].as_str().unwrap()).unwrap();
        assert_eq!(req_payload["sessionKey"], "node-abc123");
        assert_eq!(req_payload["message"], "Hello OpenClaw");
    }

    #[test]
    fn strict_chat_send_and_sessions_subscribe_closed_object_schemas() {
        let sub = build_sessions_messages_subscribe_frame("op-sub-1", "agent:main:node-abc123");
        let sub_val = serde_json::to_value(&sub).expect("serialize sessions.messages.subscribe");
        assert_eq!(sub_val["type"], "req");
        assert_eq!(sub_val["method"], "sessions.messages.subscribe");
        let sub_obj = sub_val["params"].as_object().expect("params object");
        assert_eq!(sub_obj.len(), 1, "closedObject must only contain 'key'");
        assert_eq!(sub_obj["key"], "agent:main:node-abc123");

        let uuid = crate::identity::generate_uuid_v4();
        assert_eq!(uuid.len(), 36);
        let send = build_chat_send_frame("chat-1", "agent:main:node-abc123", "ping", &uuid);
        let send_val = serde_json::to_value(&send).expect("serialize chat.send");
        assert_eq!(send_val["type"], "req");
        assert_eq!(send_val["method"], "chat.send");
        let send_obj = send_val["params"].as_object().expect("params object");
        assert_eq!(
            send_obj.len(),
            3,
            "closedObject must ONLY contain sessionKey, message, idempotencyKey"
        );
        assert_eq!(send_obj["sessionKey"], "agent:main:node-abc123");
        assert_eq!(send_obj["message"], "ping");
        assert_eq!(send_obj["idempotencyKey"], uuid);
        assert!(!send_obj["idempotencyKey"].as_str().unwrap().is_empty());
    }

    #[test]
    fn detects_operator_role_and_scope_upgrade_errors() {
        let role_err = ErrorShape {
            code: "UNAUTHORIZED".to_string(),
            message: "pairing required (role-upgrade)".to_string(),
            details: Some(serde_json::json!({
                "reason": "role-upgrade",
                "requestId": "op-req-9"
            })),
            retryable: Some(true),
            retry_after_ms: None,
        };
        assert_eq!(
            detect_pairing_required(&role_err),
            Some(Some("op-req-9".to_string()))
        );

        let scope_err = ErrorShape {
            code: "FORBIDDEN".to_string(),
            message: "scope-upgrade pending approval".to_string(),
            details: Some(serde_json::json!({ "reason": "scope-upgrade" })),
            retryable: Some(true),
            retry_after_ms: None,
        };
        assert_eq!(detect_pairing_required(&scope_err), Some(None));
    }
}
