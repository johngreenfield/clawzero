use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use crate::config::CameraResolution;
use crate::error::ClawZeroError;
use crate::ipc::{
    Capability, DiscoveredGateway, ExpansionCapInfo, GatewayProfileSummary, IpcEndpoint,
    IpcRequest, IpcResponse, NodeStatus, NotificationEntry, MAX_IPC_LINE_BYTES,
};

const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Async JSON-lines IPC client for talking to `clawzero-daemon`.
#[derive(Debug, Clone)]
pub struct IpcClient {
    endpoint: IpcEndpoint,
    io_timeout: Duration,
}

impl IpcClient {
    /// Create a client targeting the default environment-resolved endpoint.
    pub fn from_env() -> Self {
        Self::new(IpcEndpoint::from_env())
    }

    /// Create a client targeting an explicit [`IpcEndpoint`].
    pub fn new(endpoint: IpcEndpoint) -> Self {
        Self {
            endpoint,
            io_timeout: DEFAULT_IO_TIMEOUT,
        }
    }

    /// Override the per-request I/O timeout.
    pub fn with_timeout(mut self, io_timeout: Duration) -> Self {
        self.io_timeout = io_timeout;
        self
    }

    /// Return the configured IPC endpoint.
    pub fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    /// Send a raw [`IpcRequest`] and return the decoded [`IpcResponse`].
    pub async fn request(&self, req: &IpcRequest) -> Result<IpcResponse, ClawZeroError> {
        timeout(self.io_timeout, self.request_inner(req))
            .await
            .map_err(|_| {
                ClawZeroError::Ipc(format!(
                    "IPC request to {} timed out after {:?}",
                    self.endpoint, self.io_timeout
                ))
            })?
    }

    async fn request_inner(&self, req: &IpcRequest) -> Result<IpcResponse, ClawZeroError> {
        #[cfg(target_os = "linux")]
        {
            let IpcEndpoint::Unix(ref path) = self.endpoint;
            let stream = tokio::net::UnixStream::connect(path).await.map_err(|e| {
                ClawZeroError::Ipc(format!("failed to connect to {}: {e}", path.display()))
            })?;
            exchange_json_line(stream, req).await
        }

        #[cfg(not(target_os = "linux"))]
        {
            let IpcEndpoint::Tcp(ref addr) = self.endpoint;
            let stream = tokio::net::TcpStream::connect(addr)
                .await
                .map_err(|e| ClawZeroError::Ipc(format!("failed to connect to {addr}: {e}")))?;
            exchange_json_line(stream, req).await
        }
    }

    /// Send `ping` and verify `pong`.
    pub async fn ping(&self) -> Result<(), ClawZeroError> {
        match self.request(&IpcRequest::Ping).await? {
            IpcResponse::Pong => Ok(()),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to ping: {other:?}"
            ))),
        }
    }

    /// Fetch the current [`NodeStatus`] snapshot from the daemon.
    pub async fn status(&self) -> Result<NodeStatus, ClawZeroError> {
        match self.request(&IpcRequest::Status).await? {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to status: {other:?}"
            ))),
        }
    }

    /// Toggle a capability flag and return the updated [`NodeStatus`].
    pub async fn set_capability(
        &self,
        capability: Capability,
        enabled: bool,
    ) -> Result<NodeStatus, ClawZeroError> {
        match self
            .request(&IpcRequest::SetCapability {
                capability,
                enabled,
            })
            .await?
        {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to set_capability: {other:?}"
            ))),
        }
    }

    /// Update persisted camera settings (resolution, JPEG quality, rotation) without reconnecting.
    pub async fn set_camera_settings(
        &self,
        resolution: Option<CameraResolution>,
        quality: Option<u8>,
        rotation: Option<u16>,
    ) -> Result<NodeStatus, ClawZeroError> {
        match self
            .request(&IpcRequest::SetCameraSettings {
                resolution,
                quality,
                rotation,
            })
            .await?
        {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to set_camera_settings: {other:?}"
            ))),
        }
    }

    /// Browse LAN `_openclaw-gw._tcp.local.` Gateways via the daemon's hardened mDNS browser.
    pub async fn discover_gateways(
        &self,
        timeout_ms: Option<u64>,
    ) -> Result<Vec<DiscoveredGateway>, ClawZeroError> {
        let browse_ms = timeout_ms.unwrap_or(2_500).clamp(500, 5_000);
        let client = self
            .clone()
            .with_timeout(Duration::from_millis(browse_ms + 3_000));
        match client
            .request(&IpcRequest::DiscoverGateways {
                timeout_ms: Some(browse_ms),
            })
            .await?
        {
            IpcResponse::DiscoveredGateways { gateways } => Ok(gateways),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to discover_gateways: {other:?}"
            ))),
        }
    }

    /// Request Gateway pairing via either an `openclaw qr` setup code or manual URL + optional token.
    pub async fn start_pairing(
        &self,
        setup_code: Option<String>,
        gateway_url: Option<String>,
        token: Option<String>,
    ) -> Result<IpcResponse, ClawZeroError> {
        self.start_pairing_with_pin(setup_code, gateway_url, token, None, false)
            .await
    }

    /// Request Gateway pairing with an optional TLS fingerprint and mDNS provenance flag.
    pub async fn start_pairing_with_pin(
        &self,
        setup_code: Option<String>,
        gateway_url: Option<String>,
        token: Option<String>,
        tls_fingerprint: Option<String>,
        from_mdns: bool,
    ) -> Result<IpcResponse, ClawZeroError> {
        self.request(&IpcRequest::StartPairing {
            setup_code,
            gateway_url,
            token,
            tls_fingerprint,
            from_mdns,
        })
        .await
    }

    /// Request Gateway disconnection (optionally forgetting saved URL and deviceToken).
    pub async fn disconnect(&self, forget: bool) -> Result<IpcResponse, ClawZeroError> {
        self.request(&IpcRequest::Disconnect { forget }).await
    }

    /// Fetch the daemon's stored notifications (newest first).
    pub async fn list_notifications(&self) -> Result<Vec<NotificationEntry>, ClawZeroError> {
        match self.request(&IpcRequest::ListNotifications).await? {
            IpcResponse::Notifications { notifications, .. } => Ok(notifications),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to list_notifications: {other:?}"
            ))),
        }
    }

    /// Mark a notification as read by `id` and return the updated notification list.
    pub async fn mark_notification_read(
        &self,
        id: u64,
    ) -> Result<Vec<NotificationEntry>, ClawZeroError> {
        match self
            .request(&IpcRequest::MarkNotificationRead { id })
            .await?
        {
            IpcResponse::Notifications { notifications, .. } => Ok(notifications),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to mark_notification_read: {other:?}"
            ))),
        }
    }

    /// Clear all stored notifications and return the empty list.
    pub async fn clear_notifications(&self) -> Result<Vec<NotificationEntry>, ClawZeroError> {
        match self.request(&IpcRequest::ClearNotifications).await? {
            IpcResponse::Notifications { notifications, .. } => Ok(notifications),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to clear_notifications: {other:?}"
            ))),
        }
    }

    /// Probe the Cardputer Zero EXT.CAP slot (non-destructive 5V rail + optional I2C 0x43 + NMEA UART).
    pub async fn probe_expansion(&self) -> Result<Option<ExpansionCapInfo>, ClawZeroError> {
        let client = self.clone().with_timeout(Duration::from_secs(8));
        match client.request(&IpcRequest::ProbeExpansion).await? {
            IpcResponse::ExpansionProbe { expansion_cap } => Ok(expansion_cap),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to probe_expansion: {other:?}"
            ))),
        }
    }

    /// List all saved Gateway profiles (redacted summaries, up to 3).
    pub async fn list_profiles(
        &self,
    ) -> Result<(Vec<GatewayProfileSummary>, usize), ClawZeroError> {
        match self.request(&IpcRequest::ListProfiles).await? {
            IpcResponse::Profiles {
                profiles,
                active_profile,
            } => Ok((profiles, active_profile)),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to list_profiles: {other:?}"
            ))),
        }
    }

    /// Switch the active Gateway profile by index and trigger a clean reconnect.
    pub async fn switch_profile(&self, index: usize) -> Result<NodeStatus, ClawZeroError> {
        match self.request(&IpcRequest::SwitchProfile { index }).await? {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to switch_profile: {other:?}"
            ))),
        }
    }

    /// Save the current Gateway pairing (or explicit URL/name/token) into a profile slot (max 3).
    pub async fn save_profile(
        &self,
        name: Option<String>,
        gateway_url: Option<String>,
        token: Option<String>,
        tls_fingerprint: Option<String>,
    ) -> Result<(Vec<GatewayProfileSummary>, usize), ClawZeroError> {
        match self
            .request(&IpcRequest::SaveProfile {
                name,
                gateway_url,
                token,
                tls_fingerprint,
            })
            .await?
        {
            IpcResponse::Profiles {
                profiles,
                active_profile,
            } => Ok((profiles, active_profile)),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to save_profile: {other:?}"
            ))),
        }
    }

    /// Delete a saved Gateway profile by index.
    pub async fn delete_profile(
        &self,
        index: usize,
    ) -> Result<(Vec<GatewayProfileSummary>, usize), ClawZeroError> {
        match self.request(&IpcRequest::DeleteProfile { index }).await? {
            IpcResponse::Profiles {
                profiles,
                active_profile,
            } => Ok((profiles, active_profile)),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to delete_profile: {other:?}"
            ))),
        }
    }

    /// Read live onboard IMU and/or Grove I2C sensor telemetry (and refresh cached Grove status).
    pub async fn read_sensors(
        &self,
        include: Option<Vec<String>>,
    ) -> Result<serde_json::Value, ClawZeroError> {
        let client = self.clone().with_timeout(Duration::from_secs(6));
        match client.request(&IpcRequest::ReadSensors { include }).await? {
            IpcResponse::Sensors { payload } => Ok(payload),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to read_sensors: {other:?}"
            ))),
        }
    }

    /// Send an outgoing two-way text prompt to OpenClaw (`node.event` -> `agent.request`).
    pub async fn send_prompt(&self, message: String) -> Result<(u64, String), ClawZeroError> {
        let client = self.clone().with_timeout(Duration::from_secs(15));
        match client.request(&IpcRequest::SendPrompt { message }).await? {
            IpcResponse::PromptSent { id, session_key } => Ok((id, session_key)),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to send_prompt: {other:?}"
            ))),
        }
    }

    /// Start Push-to-Talk microphone capture (`voice_state = recording`).
    pub async fn ptt_start(&self) -> Result<NodeStatus, ClawZeroError> {
        match self.request(&IpcRequest::PttStart).await? {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to ptt_start: {other:?}"
            ))),
        }
    }

    /// Stop Push-to-Talk capture and trigger transcription + prompt submission.
    pub async fn ptt_stop(&self) -> Result<NodeStatus, ClawZeroError> {
        match self.request(&IpcRequest::PttStop).await? {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to ptt_stop: {other:?}"
            ))),
        }
    }

    /// Cancel an active Push-to-Talk capture and discard recorded audio.
    pub async fn ptt_cancel(&self) -> Result<NodeStatus, ClawZeroError> {
        match self.request(&IpcRequest::PttCancel).await? {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to ptt_cancel: {other:?}"
            ))),
        }
    }

    /// Immediately stop active TTS playback (barge-in).
    pub async fn tts_stop(&self) -> Result<NodeStatus, ClawZeroError> {
        match self.request(&IpcRequest::TtsStop).await? {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to tts_stop: {other:?}"
            ))),
        }
    }

    /// Toggle whether replies to typed prompts are spoken aloud (`tts_for_typed_prompts`).
    pub async fn set_tts_for_typed_prompts(
        &self,
        enabled: bool,
    ) -> Result<NodeStatus, ClawZeroError> {
        match self
            .request(&IpcRequest::SetTtsForTypedPrompts { enabled })
            .await?
        {
            IpcResponse::Status(status) => Ok(*status),
            IpcResponse::Error { code, message } => {
                Err(ClawZeroError::Ipc(format!("{code}: {message}")))
            }
            other => Err(ClawZeroError::Ipc(format!(
                "unexpected response to set_tts_for_typed_prompts: {other:?}"
            ))),
        }
    }

    /// Synthesize and play `text` over the speaker (CLI testing helper).
    pub async fn speak_text(&self, text: String) -> Result<IpcResponse, ClawZeroError> {
        let client = self.clone().with_timeout(Duration::from_secs(40));
        client.request(&IpcRequest::SpeakText { text }).await
    }
}

async fn exchange_json_line<S>(stream: S, req: &IpcRequest) -> Result<IpcResponse, ClawZeroError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut payload = serde_json::to_string(req)
        .map_err(|e| ClawZeroError::Ipc(format!("failed to encode request: {e}")))?;
    payload.push('\n');

    let mut reader = BufReader::new(stream);
    reader
        .get_mut()
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| ClawZeroError::Ipc(format!("failed to write request: {e}")))?;
    reader
        .get_mut()
        .flush()
        .await
        .map_err(|e| ClawZeroError::Ipc(format!("failed to flush request: {e}")))?;

    let mut line = Vec::new();
    let n = read_bounded_line(&mut reader, &mut line, MAX_IPC_LINE_BYTES).await?;
    if n == 0 {
        return Err(ClawZeroError::Ipc(
            "daemon closed IPC connection before responding".to_string(),
        ));
    }

    let text = std::str::from_utf8(&line)
        .map_err(|e| ClawZeroError::Ipc(format!("invalid UTF-8 in response: {e}")))?;
    serde_json::from_str(text.trim_end())
        .map_err(|e| ClawZeroError::Ipc(format!("failed to decode response: {e}")))
}

/// Read a single `\n`-delimited line while enforcing `max_bytes`.
pub async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize, ClawZeroError> {
    buf.clear();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_bytes {
                return Err(ClawZeroError::Ipc(format!(
                    "IPC frame exceeded {max_bytes} byte limit"
                )));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            total += take;
            return Ok(total);
        }
        let len = available.len();
        if total + len > max_bytes {
            return Err(ClawZeroError::Ipc(format!(
                "IPC frame exceeded {max_bytes} byte limit"
            )));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}
