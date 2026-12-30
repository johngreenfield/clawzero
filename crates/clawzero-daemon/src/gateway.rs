use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clawzero_common::error::ClawZeroError;
use clawzero_common::identity::{DeviceAuthPayloadV3, DeviceGrant, OPENCLAW_PROTOCOL_VERSION};
use clawzero_common::ipc::ConnectionState;
use clawzero_common::protocol::{
    build_node_capabilities_from_config, detect_device_token_rejected, detect_pairing_required,
    ConnectAuth, ConnectChallengePayload, ConnectClientInfo, ConnectParams, EventFrame,
    GatewayFrame, HelloOkPayload, NodeInvokeError, NodeInvokeRequest, NodeInvokeResultParams,
    RequestFrame, ResponseFrame, GATEWAY_CLIENT_ID_NODE_HOST, GATEWAY_CLIENT_MODE_NODE,
    GATEWAY_ROLE_NODE, MAX_AUDIO_INVOKE_RESULT_BYTES, MAX_NODE_INVOKE_RESULT_BYTES,
};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme,
};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::time::{interval, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

use crate::camera::{capture_camera_snap, list_cameras, CameraSnapDefaults};
use crate::notifications::{parse_and_sanitize_notify_params, SystemNotifyResult};
use crate::sensors::{parse_sensors_read_params, SensorManager};
use crate::telemetry::{collect_device_info, collect_device_status};
use crate::DaemonState;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_TICK_INTERVAL_MS: u64 = 30_000;
const MIN_TICK_INTERVAL_MS: u64 = 1_000;

static FRAME_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_frame_id(prefix: &str) -> String {
    let seq = FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{seq}")
}

/// Control commands sent from IPC handlers to the background Gateway WS manager.
#[derive(Clone)]
pub enum GatewayCommand {
    StartPairing {
        gateway_url: String,
        bootstrap_token: Option<String>,
        shared_token: Option<String>,
        tls_fingerprint: Option<String>,
    },
    Reconnect,
    Disconnect {
        forget: bool,
    },
}

impl fmt::Debug for GatewayCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StartPairing {
                gateway_url,
                bootstrap_token,
                shared_token,
                tls_fingerprint,
            } => f
                .debug_struct("StartPairing")
                .field("gateway_url", gateway_url)
                .field(
                    "bootstrap_token",
                    &bootstrap_token.as_ref().map(|_| "[REDACTED]"),
                )
                .field("shared_token", &shared_token.as_ref().map(|_| "[REDACTED]"))
                .field("tls_fingerprint", tls_fingerprint)
                .finish(),
            Self::Reconnect => write!(f, "Reconnect"),
            Self::Disconnect { forget } => f
                .debug_struct("Disconnect")
                .field("forget", forget)
                .finish(),
        }
    }
}

/// Tuning parameters for the Gateway reconnect loop (overridable for fast integration tests).
#[derive(Debug, Clone)]
pub struct GatewayLoopConfig {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub pending_approval_backoff: Duration,
    pub handshake_timeout: Duration,
}

impl Default for GatewayLoopConfig {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            pending_approval_backoff: Duration::from_secs(5),
            handshake_timeout: HANDSHAKE_TIMEOUT,
        }
    }
}

/// Custom `rustls` certificate verifier that pins the server's leaf certificate SHA-256
/// fingerprint (for self-signed `wss://` Gateways paired via `openclaw qr`).
#[derive(Debug)]
struct FingerprintCertVerifier {
    expected_sha256_hex: String,
    provider: Arc<CryptoProvider>,
}

impl FingerprintCertVerifier {
    fn new(expected_sha256_hex: String, provider: Arc<CryptoProvider>) -> Self {
        Self {
            expected_sha256_hex: expected_sha256_hex.to_ascii_lowercase(),
            provider,
        }
    }
}

impl ServerCertVerifier for FingerprintCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let digest = Sha256::digest(end_entity.as_ref());
        let mut actual_hex = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut actual_hex, "{byte:02x}");
        }
        if actual_hex == self.expected_sha256_hex {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(RustlsError::General(format!(
                "TLS certificate SHA-256 fingerprint mismatch (got {actual_hex})"
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn build_tls_connector(tls_fingerprint: Option<&str>) -> Result<Connector, ClawZeroError> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = if let Some(fp) = tls_fingerprint {
        let verifier = Arc::new(FingerprintCertVerifier::new(
            fp.to_string(),
            Arc::clone(&provider),
        ));
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| ClawZeroError::Transport(format!("rustls protocol versions error: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth()
    } else {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| ClawZeroError::Transport(format!("rustls protocol versions error: {e}")))?
            .with_root_certificates(root_store)
            .with_no_client_auth()
    };

    Ok(Connector::Rustls(Arc::new(config)))
}

struct ActiveTarget {
    gateway_url: String,
    tls_fingerprint: Option<String>,
    /// One-time bootstrap token from `openclaw qr` (cleared in memory after `hello-ok`).
    bootstrap_token: Option<String>,
    /// Optional manual shared token provided via `--pair --token`.
    shared_token: Option<String>,
}

enum SessionExit {
    Shutdown,
    DisconnectedByCommand,
    AuthHalted(String),
    ReconnectNow,
    SwitchTarget(ActiveTarget),
    PendingApproval,
    RetryableError(String),
}

/// Run the continuous OpenClaw Gateway WS v4 connection & reconnect manager.
pub async fn run_gateway_loop(
    state: Arc<Mutex<DaemonState>>,
    mut cmd_rx: mpsc::Receiver<GatewayCommand>,
    mut shutdown_rx: watch::Receiver<bool>,
    loop_cfg: GatewayLoopConfig,
) {
    // Auto-connect on startup whenever a Gateway URL is already saved.
    let mut target: Option<ActiveTarget> = {
        let guard = state.lock().await;
        guard.saved_gateway_url().map(|url| ActiveTarget {
            gateway_url: url,
            tls_fingerprint: guard.credentials().tls_fingerprint.clone(),
            bootstrap_token: None,
            shared_token: None,
        })
    };

    let mut backoff = loop_cfg.initial_backoff;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let Some(ref mut current_target) = target else {
            // Idle until a pairing command or shutdown arrives.
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(GatewayCommand::StartPairing {
                            gateway_url,
                            bootstrap_token,
                            shared_token,
                            tls_fingerprint,
                        }) => {
                            target = Some(ActiveTarget {
                                gateway_url,
                                tls_fingerprint,
                                bootstrap_token,
                                shared_token,
                            });
                            backoff = loop_cfg.initial_backoff;
                        }
                        Some(GatewayCommand::Reconnect) => {
                            let guard = state.lock().await;
                            if let Some(url) = guard.saved_gateway_url() {
                                target = Some(ActiveTarget {
                                    gateway_url: url,
                                    tls_fingerprint: guard.credentials().tls_fingerprint.clone(),
                                    bootstrap_token: None,
                                    shared_token: None,
                                });
                                backoff = loop_cfg.initial_backoff;
                            }
                        }
                        Some(GatewayCommand::Disconnect { .. }) => {
                            let mut guard = state.lock().await;
                            guard.set_connection(ConnectionState::Disconnected, Some("disconnected".to_string()));
                        }
                        None => break,
                    }
                }
            }
            continue;
        };

        let outcome = run_single_session(
            Arc::clone(&state),
            current_target,
            &mut cmd_rx,
            &mut shutdown_rx,
            loop_cfg.handshake_timeout,
        )
        .await;

        let sleep_duration = match outcome {
            SessionExit::Shutdown => break,
            SessionExit::DisconnectedByCommand => {
                target = None;
                backoff = loop_cfg.initial_backoff;
                continue;
            }
            SessionExit::AuthHalted(reason) => {
                // Halt reconnect loop on a dead/revoked deviceToken until user re-pairs.
                target = None;
                backoff = loop_cfg.initial_backoff;
                let mut guard = state.lock().await;
                guard.set_connection(ConnectionState::Disconnected, Some(reason));
                continue;
            }
            SessionExit::ReconnectNow => {
                backoff = loop_cfg.initial_backoff;
                continue;
            }
            SessionExit::SwitchTarget(next_target) => {
                target = Some(next_target);
                backoff = loop_cfg.initial_backoff;
                continue;
            }
            SessionExit::PendingApproval => {
                backoff = loop_cfg.initial_backoff;
                loop_cfg.pending_approval_backoff
            }
            SessionExit::RetryableError(reason) => {
                {
                    let mut guard = state.lock().await;
                    if guard.connection_state() != ConnectionState::PendingApproval {
                        guard.set_connection(ConnectionState::Disconnected, Some(reason));
                    }
                }
                let wait = backoff;
                backoff = (backoff * 2).min(loop_cfg.max_backoff);
                wait
            }
        };

        // Wait for backoff duration, but wake immediately on command or shutdown.
        tokio::select! {
            _ = tokio::time::sleep(sleep_duration) => {}
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(GatewayCommand::StartPairing {
                        gateway_url,
                        bootstrap_token,
                        shared_token,
                        tls_fingerprint,
                    }) => {
                        target = Some(ActiveTarget {
                            gateway_url,
                            tls_fingerprint,
                            bootstrap_token,
                            shared_token,
                        });
                        backoff = loop_cfg.initial_backoff;
                    }
                    Some(GatewayCommand::Reconnect) => {
                        backoff = loop_cfg.initial_backoff;
                    }
                    Some(GatewayCommand::Disconnect { .. }) => {
                        target = None;
                        let mut guard = state.lock().await;
                        guard.set_connection(ConnectionState::Disconnected, Some("disconnected".to_string()));
                    }
                    None => break,
                }
            }
        }
    }

    let mut guard = state.lock().await;
    guard.set_connection(
        ConnectionState::Disconnected,
        Some("daemon shutting down".to_string()),
    );
}

async fn run_single_session(
    state: Arc<Mutex<DaemonState>>,
    target: &mut ActiveTarget,
    cmd_rx: &mut mpsc::Receiver<GatewayCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
    handshake_timeout: Duration,
) -> SessionExit {
    {
        let mut guard = state.lock().await;
        if guard.connection_state() != ConnectionState::PendingApproval {
            guard.set_connection(
                ConnectionState::Connecting,
                Some(format!("connecting to {}", target.gateway_url)),
            );
        }
    }

    let connector = match build_tls_connector(target.tls_fingerprint.as_deref()) {
        Ok(c) => c,
        Err(err) => return SessionExit::RetryableError(err.to_string()),
    };

    let connect_res = timeout(
        handshake_timeout,
        connect_async_tls_with_config(&target.gateway_url, None, false, Some(connector)),
    )
    .await;

    let (ws_stream, _) = match connect_res {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => return SessionExit::RetryableError(format!("ws connect failed: {err}")),
        Err(_) => return SessionExit::RetryableError("ws connect timed out".to_string()),
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    // 1. Wait for pre-connect `connect.challenge` event.
    let challenge = match wait_for_challenge(&mut ws_rx, handshake_timeout).await {
        Ok(ch) => ch,
        Err(msg) => {
            let _ = ws_tx.send(Message::Close(None)).await;
            return SessionExit::RetryableError(msg);
        }
    };

    // 2. Build and sign `connect` frame using DeviceIdentity (DeviceAuthPayloadV3).
    let connect_id = next_frame_id("connect");
    let (connect_frame, used_device_token) = {
        let guard = state.lock().await;
        let identity = match guard.credentials().identity() {
            Ok(id) => id,
            Err(err) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return SessionExit::RetryableError(format!("identity load failed: {err}"));
            }
        };

        let stored_device_token = guard
            .credentials()
            .grant
            .as_ref()
            .map(|g| g.device_token.clone());

        // Auth selection matching OpenClaw's selectGatewayConnectAuth:
        // prefer stored deviceToken when paired; otherwise bootstrapToken or shared token.
        let (auth, sign_token, used_dt) = if let Some(ref dt) = stored_device_token {
            (
                Some(ConnectAuth {
                    device_token: Some(dt.clone()),
                    ..ConnectAuth::default()
                }),
                Some(dt.as_str()),
                true,
            )
        } else if let Some(ref bt) = target.bootstrap_token {
            (
                Some(ConnectAuth {
                    bootstrap_token: Some(bt.clone()),
                    ..ConnectAuth::default()
                }),
                Some(bt.as_str()),
                false,
            )
        } else if let Some(ref tok) = target.shared_token {
            (
                Some(ConnectAuth {
                    token: Some(tok.clone()),
                    ..ConnectAuth::default()
                }),
                Some(tok.as_str()),
                false,
            )
        } else {
            (None, None, false)
        };

        let platform = std::env::consts::OS;
        // Match upstream `normalizePlatformId(platform, deviceFamily)` so Linux nodes
        // classify as `linux` rather than `unknown`. Hardware identity is in `modelIdentifier`.
        let device_family = platform;
        let payload_v3 = DeviceAuthPayloadV3 {
            device_id: identity.device_id(),
            client_id: GATEWAY_CLIENT_ID_NODE_HOST,
            client_mode: GATEWAY_CLIENT_MODE_NODE,
            role: GATEWAY_ROLE_NODE,
            scopes: &[],
            signed_at_ms: challenge.ts,
            token: sign_token,
            nonce: &challenge.nonce,
            platform: Some(platform),
            device_family: Some(device_family),
        };

        let signed_device = match identity.sign_challenge(&payload_v3) {
            Ok(signed) => signed,
            Err(err) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return SessionExit::RetryableError(format!("challenge signing failed: {err}"));
            }
        };

        let (caps, commands, permissions) = build_node_capabilities_from_config(guard.config());

        let params = ConnectParams {
            min_protocol: OPENCLAW_PROTOCOL_VERSION,
            max_protocol: OPENCLAW_PROTOCOL_VERSION,
            client: ConnectClientInfo {
                id: GATEWAY_CLIENT_ID_NODE_HOST.to_string(),
                display_name: Some("ClawZero".to_string()),
                version: env!("CARGO_PKG_VERSION").to_string(),
                platform: platform.to_string(),
                device_family: Some(device_family.to_string()),
                model_identifier: Some("M5Stack-CardputerZero".to_string()),
                mode: GATEWAY_CLIENT_MODE_NODE.to_string(),
            },
            caps,
            commands,
            permissions,
            role: GATEWAY_ROLE_NODE.to_string(),
            scopes: Vec::new(),
            device: signed_device,
            auth: auth.filter(|a| !a.is_empty()),
        };

        let params_val = match serde_json::to_value(&params) {
            Ok(v) => v,
            Err(err) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return SessionExit::RetryableError(format!("connect encode failed: {err}"));
            }
        };

        (
            GatewayFrame::Req(RequestFrame {
                id: connect_id.clone(),
                method: "connect".to_string(),
                params: Some(params_val),
            }),
            used_dt,
        )
    };

    let connect_json = match serde_json::to_string(&connect_frame) {
        Ok(s) => s,
        Err(err) => return SessionExit::RetryableError(format!("serialize connect failed: {err}")),
    };
    if let Err(err) = ws_tx.send(Message::Text(connect_json.into())).await {
        return SessionExit::RetryableError(format!("send connect failed: {err}"));
    }

    // 3. Await `connect` response (`hello-ok` or error / `PAIRING_REQUIRED` / token mismatch).
    let hello = match wait_for_connect_response(
        &mut ws_rx,
        &connect_id,
        handshake_timeout,
        used_device_token,
    )
    .await
    {
        Ok(hello) => hello,
        Err(ConnectResponseError::PendingApproval(request_id)) => {
            let msg = match request_id {
                Some(req_id) => format!(
                    "pending approval (requestId: {req_id}) — run 'openclaw devices approve {req_id}'"
                ),
                None => "pending approval — run 'openclaw devices approve'".to_string(),
            };
            {
                let mut guard = state.lock().await;
                guard.set_connection(ConnectionState::PendingApproval, Some(msg));
            }
            let _ = ws_tx.send(Message::Close(None)).await;
            return SessionExit::PendingApproval;
        }
        Err(ConnectResponseError::DeviceTokenRejected(detail)) => {
            let _ = ws_tx.send(Message::Close(None)).await;
            return SessionExit::AuthHalted(format!(
                "device token rejected ({detail}) — re-pair with: clawzero-ui --disconnect --forget && clawzero-ui --pair <setup-code-or-url>"
            ));
        }
        Err(ConnectResponseError::Other(msg)) => {
            let _ = ws_tx.send(Message::Close(None)).await;
            return SessionExit::RetryableError(msg);
        }
    };

    // 4. Handshake succeeded (`hello-ok`): persist deviceToken if present, clear bootstrapToken.
    target.bootstrap_token = None;
    {
        let mut guard = state.lock().await;
        if let Some(auth) = hello.auth {
            if let Some(device_token) = auth.device_token {
                let grant = DeviceGrant {
                    device_token,
                    role: auth.role,
                    scopes: auth.scopes,
                    issued_at_ms: auth.issued_at_ms,
                };
                if let Err(err) = guard.persist_device_grant(grant) {
                    eprintln!("clawzero-daemon: failed to persist deviceToken: {err}");
                }
            }
        }
        guard.set_connection(
            ConnectionState::Connected,
            Some(format!("connected (protocol v{})", hello.protocol)),
        );
    }

    let tick_ms = hello
        .policy
        .and_then(|p| p.tick_interval_ms)
        .unwrap_or(DEFAULT_TICK_INTERVAL_MS)
        .max(MIN_TICK_INTERVAL_MS);
    let tick_interval = Duration::from_millis(tick_ms);
    let dead_threshold = tick_interval * 3;
    let mut keepalive_timer = interval(tick_interval);
    keepalive_timer.tick().await; // consume initial immediate tick
    let mut last_activity = Instant::now();

    // 5. Connected event & invoke dispatch loop.
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    return SessionExit::Shutdown;
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(GatewayCommand::StartPairing {
                        gateway_url,
                        bootstrap_token,
                        shared_token,
                        tls_fingerprint,
                    }) => {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        return SessionExit::SwitchTarget(ActiveTarget {
                            gateway_url,
                            tls_fingerprint,
                            bootstrap_token,
                            shared_token,
                        });
                    }
                    Some(GatewayCommand::Reconnect) => {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        return SessionExit::ReconnectNow;
                    }
                    Some(GatewayCommand::Disconnect { .. }) => {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        let mut guard = state.lock().await;
                        guard.set_connection(ConnectionState::Disconnected, Some("disconnected".to_string()));
                        return SessionExit::DisconnectedByCommand;
                    }
                    None => {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        return SessionExit::Shutdown;
                    }
                }
            }
            _ = keepalive_timer.tick() => {
                if last_activity.elapsed() >= dead_threshold {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    return SessionExit::RetryableError("gateway keepalive timed out".to_string());
                }
                if let Err(err) = ws_tx.send(Message::Ping(Vec::new().into())).await {
                    return SessionExit::RetryableError(format!("ws ping failed: {err}"));
                }
            }
            frame = ws_rx.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => {
                        last_activity = Instant::now();
                        if let Ok(GatewayFrame::Event(ev)) = serde_json::from_str::<GatewayFrame>(&text) {
                            if ev.event == "node.invoke.request" {
                                if let Some(payload) = ev.payload {
                                    match serde_json::from_value::<NodeInvokeRequest>(payload) {
                                        Ok(invoke_req) => {
                                            let result_params = dispatch_node_invoke(&state, &invoke_req).await;
                                            let res_frame = GatewayFrame::Req(RequestFrame {
                                                id: next_frame_id("invoke-res"),
                                                method: "node.invoke.result".to_string(),
                                                params: serde_json::to_value(&result_params).ok(),
                                            });
                                            if let Ok(encoded) = serde_json::to_string(&res_frame) {
                                                if encoded.len() <= MAX_NODE_INVOKE_RESULT_BYTES {
                                                    if let Err(err) = ws_tx.send(Message::Text(encoded.into())).await {
                                                        return SessionExit::RetryableError(format!("send invoke result failed: {err}"));
                                                    }
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            eprintln!("clawzero-daemon: malformed node.invoke.request: {err}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        last_activity = Instant::now();
                        let _ = ws_tx.send(Message::Pong(data)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_activity = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) => {
                        return SessionExit::RetryableError("gateway closed connection".to_string());
                    }
                    Some(Ok(_)) => {
                        last_activity = Instant::now();
                    }
                    Some(Err(err)) => {
                        return SessionExit::RetryableError(format!("ws read error: {err}"));
                    }
                    None => {
                        return SessionExit::RetryableError("gateway stream ended".to_string());
                    }
                }
            }
        }
    }
}

async fn wait_for_challenge<S>(
    ws_rx: &mut S,
    handshake_timeout: Duration,
) -> Result<ConnectChallengePayload, String>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    timeout(handshake_timeout, async {
        while let Some(msg) = ws_rx.next().await {
            match msg {
                Ok(Message::Text(text)) => {
                    if let Ok(GatewayFrame::Event(EventFrame { event, payload, .. })) =
                        serde_json::from_str::<GatewayFrame>(&text)
                    {
                        if event == "connect.challenge" {
                            let payload = payload
                                .ok_or_else(|| "connect.challenge missing payload".to_string())?;
                            let parsed: ConnectChallengePayload = serde_json::from_value(payload)
                                .map_err(|e| {
                                format!("invalid connect.challenge payload: {e}")
                            })?;
                            if parsed.nonce.trim().is_empty() {
                                return Err("connect.challenge nonce is empty".to_string());
                            }
                            return Ok(parsed);
                        }
                    }
                }
                Ok(Message::Close(frame)) => {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err(format!("closed before connect.challenge: {reason}"));
                }
                Ok(_) => {}
                Err(err) => return Err(format!("ws error awaiting challenge: {err}")),
            }
        }
        Err("stream closed before connect.challenge".to_string())
    })
    .await
    .map_err(|_| "timed out awaiting connect.challenge".to_string())?
}

enum ConnectResponseError {
    PendingApproval(Option<String>),
    DeviceTokenRejected(String),
    Other(String),
}

async fn wait_for_connect_response<S>(
    ws_rx: &mut S,
    connect_id: &str,
    handshake_timeout: Duration,
    used_device_token: bool,
) -> Result<HelloOkPayload, ConnectResponseError>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    timeout(handshake_timeout, async {
        while let Some(msg) = ws_rx.next().await {
            match msg {
                Ok(Message::Text(text)) => {
                    if let Ok(GatewayFrame::Res(ResponseFrame {
                        id,
                        ok,
                        payload,
                        error,
                    })) = serde_json::from_str::<GatewayFrame>(&text)
                    {
                        if id != connect_id {
                            continue;
                        }
                        if ok {
                            let payload = payload.ok_or_else(|| {
                                ConnectResponseError::Other(
                                    "connect ok missing payload".to_string(),
                                )
                            })?;
                            let hello: HelloOkPayload =
                                serde_json::from_value(payload).map_err(|e| {
                                    ConnectResponseError::Other(format!(
                                        "invalid hello-ok payload: {e}"
                                    ))
                                })?;
                            if hello.kind != "hello-ok" {
                                return Err(ConnectResponseError::Other(format!(
                                    "unexpected connect response payload type '{}'",
                                    hello.kind
                                )));
                            }
                            return Ok(hello);
                        } else if let Some(err) = error {
                            if let Some(req_id) = detect_pairing_required(&err) {
                                return Err(ConnectResponseError::PendingApproval(req_id));
                            }
                            if detect_device_token_rejected(&err, used_device_token) {
                                return Err(ConnectResponseError::DeviceTokenRejected(err.message));
                            }
                            return Err(ConnectResponseError::Other(format!(
                                "connect rejected ({}): {}",
                                err.code, err.message
                            )));
                        } else {
                            return Err(ConnectResponseError::Other(
                                "connect rejected without error payload".to_string(),
                            ));
                        }
                    }
                }
                Ok(Message::Close(frame)) => {
                    let (code, reason) = frame
                        .map(|f| (u16::from(f.code), f.reason.to_string()))
                        .unwrap_or((0, String::new()));
                    let lower = reason.to_ascii_lowercase();
                    if code == 1008
                        && (lower.contains("pair")
                            || lower.contains("not_paired")
                            || lower.contains("approval"))
                    {
                        return Err(ConnectResponseError::PendingApproval(None));
                    }
                    return Err(ConnectResponseError::Other(format!(
                        "closed during connect ({code}): {reason}"
                    )));
                }
                Ok(_) => {}
                Err(err) => {
                    return Err(ConnectResponseError::Other(format!(
                        "ws error awaiting hello-ok: {err}"
                    )))
                }
            }
        }
        Err(ConnectResponseError::Other(
            "stream closed before hello-ok".to_string(),
        ))
    })
    .await
    .map_err(|_| ConnectResponseError::Other("timed out awaiting hello-ok".to_string()))?
}

/// Dispatch an incoming `node.invoke.request` into a structured `node.invoke.result`
/// with timeout and payload-size guards.
async fn dispatch_node_invoke(
    state: &Arc<Mutex<DaemonState>>,
    req: &NodeInvokeRequest,
) -> NodeInvokeResultParams {
    let (
        caps,
        hardware,
        camera_defaults,
        audio_mic_enabled,
        audio_speaker_enabled,
        audio_device,
        audio_engine,
        location_enabled,
        expansion_manager,
        expansion_cap,
        sensors_enabled,
        sensor_manager,
        grove_sensor,
        active_profile_name,
    ) = {
        let mut guard = state.lock().await;
        guard.record_last_command(req.command.clone());
        let cfg = guard.config();
        (
            cfg.capabilities.clone(),
            cfg.hardware.clone(),
            CameraSnapDefaults {
                resolution: cfg.camera_resolution,
                quality: cfg.camera_quality,
                rotation: cfg.effective_camera_rotation(),
            },
            cfg.audio_mic_enabled,
            cfg.audio_speaker_enabled,
            cfg.audio_device.clone(),
            guard.audio_engine(),
            cfg.location_enabled,
            guard.expansion_manager(),
            guard.expansion_cap(),
            cfg.sensors_enabled,
            guard.sensor_manager(),
            guard.grove_sensor(),
            cfg.active_gateway_profile().map(|p| p.name.clone()),
        )
    };

    let invoke_timeout = Duration::from_millis(req.timeout_ms.unwrap_or(5_000).clamp(500, 10_000));

    let make_err = |code: &str, message: String| NodeInvokeResultParams {
        id: req.id.clone(),
        node_id: req.node_id.clone(),
        ok: false,
        payload: None,
        payload_json: None,
        error: Some(NodeInvokeError {
            code: Some(code.to_string()),
            message: Some(message),
        }),
    };

    match req.command.as_str() {
        "device.info" => {
            if !caps.telemetry_enabled {
                return make_err(
                    "CAPABILITY_DISABLED",
                    "device.info is disabled by user configuration".to_string(),
                );
            }
            let work = timeout(invoke_timeout, async move {
                let mut info = collect_device_info();
                info.imu_present = SensorManager::is_imu_present();
                info.expansion_cap = expansion_cap;
                info.grove_sensor = grove_sensor;
                serde_json::to_string(&info)
            })
            .await;
            encode_bounded_invoke_result(req, work)
        }
        "device.status" => {
            if !caps.telemetry_enabled {
                return make_err(
                    "CAPABILITY_DISABLED",
                    "device.status is disabled by user configuration".to_string(),
                );
            }
            let work = timeout(invoke_timeout, async move {
                let mut status = collect_device_status(&hardware);
                status.imu_present = SensorManager::is_imu_present();
                status.expansion_cap = expansion_cap;
                status.grove_sensor = grove_sensor;
                status.active_profile_name = active_profile_name;
                serde_json::to_string(&status)
            })
            .await;
            encode_bounded_invoke_result(req, work)
        }
        "camera.snap" => {
            if !caps.camera_enabled {
                make_err(
                    "CAPABILITY_DISABLED",
                    "camera.snap is disabled by user configuration".to_string(),
                )
            } else {
                let capture_timeout =
                    Duration::from_millis(req.timeout_ms.unwrap_or(10_000).clamp(1_000, 15_000));
                match capture_camera_snap(
                    req.params_json.as_deref(),
                    capture_timeout,
                    hardware.camera_bin.as_deref(),
                    camera_defaults,
                )
                .await
                {
                    Ok(snap) => {
                        let work = Ok(serde_json::to_string(&snap));
                        encode_bounded_invoke_result(req, work)
                    }
                    Err(err) => make_err(err.code(), err.message().to_string()),
                }
            }
        }
        "camera.list" => {
            if !caps.camera_enabled {
                make_err(
                    "CAPABILITY_DISABLED",
                    "camera.list is disabled by user configuration".to_string(),
                )
            } else {
                let list_timeout =
                    Duration::from_millis(req.timeout_ms.unwrap_or(3_000).clamp(500, 5_000));
                let payload = list_cameras(list_timeout, hardware.camera_bin.as_deref()).await;
                let work = Ok(serde_json::to_string(&payload));
                encode_bounded_invoke_result(req, work)
            }
        }
        "system.notify" => match parse_and_sanitize_notify_params(req.params_json.as_deref()) {
            Ok(sanitized) => {
                let entry = {
                    let mut guard = state.lock().await;
                    guard.push_notification(sanitized)
                };
                let result = SystemNotifyResult {
                    ok: true,
                    id: entry.id,
                    delivered: true,
                    priority: entry.priority,
                    delivery: entry.delivery,
                };
                let work = Ok(serde_json::to_string(&result));
                encode_bounded_invoke_result(req, work)
            }
            Err(msg) => make_err("INVALID_PARAMS", msg),
        },
        "audio.record" => {
            if !audio_mic_enabled {
                make_err(
                    "CAPABILITY_DISABLED",
                    "audio.record is disabled by user configuration".to_string(),
                )
            } else {
                match audio_engine
                    .record(&audio_device, req.params_json.as_deref())
                    .await
                {
                    Ok(payload) => {
                        let work = Ok(serde_json::to_string(&payload));
                        encode_bounded_invoke_result_with_limit(
                            req,
                            work,
                            MAX_AUDIO_INVOKE_RESULT_BYTES,
                        )
                    }
                    Err(err) => make_err(err.code(), err.message().to_string()),
                }
            }
        }
        "audio.play" => {
            if !audio_speaker_enabled {
                make_err(
                    "CAPABILITY_DISABLED",
                    "audio.play is disabled by user configuration".to_string(),
                )
            } else {
                match audio_engine
                    .play(&audio_device, req.params_json.as_deref())
                    .await
                {
                    Ok(payload) => {
                        let work = Ok(serde_json::to_string(&payload));
                        encode_bounded_invoke_result(req, work)
                    }
                    Err(err) => {
                        eprintln!(
                            "clawzero-daemon: audio.play failed ({}): {}",
                            err.code(),
                            err.message()
                        );
                        make_err(err.code(), err.message().to_string())
                    }
                }
            }
        }
        "location.get" => {
            if !location_enabled {
                make_err(
                    "LOCATION_DISABLED",
                    "location.get is disabled by user configuration".to_string(),
                )
            } else {
                match expansion_manager
                    .get_location(req.params_json.as_deref())
                    .await
                {
                    Ok(payload) => {
                        let work = Ok(serde_json::to_string(&payload));
                        encode_bounded_invoke_result(req, work)
                    }
                    Err(err) => make_err(err.code(), err.message().to_string()),
                }
            }
        }
        "sensors.read" => {
            if !sensors_enabled {
                make_err(
                    "SENSORS_DISABLED",
                    "sensors.read is disabled by user configuration".to_string(),
                )
            } else {
                match parse_sensors_read_params(req.params_json.as_deref()) {
                    Ok(flags) => {
                        let (payload, refreshed_grove) = sensor_manager.read_sensors(flags).await;
                        if let Some(info) = refreshed_grove {
                            state.lock().await.set_grove_sensor(info);
                        }
                        let work = Ok(serde_json::to_string(&payload));
                        encode_bounded_invoke_result(req, work)
                    }
                    Err(msg) => make_err("INVALID_PARAMS", msg),
                }
            }
        }
        other => make_err("NOT_IMPLEMENTED", format!("unsupported command '{other}'")),
    }
}

fn encode_bounded_invoke_result(
    req: &NodeInvokeRequest,
    outcome: Result<Result<String, serde_json::Error>, tokio::time::error::Elapsed>,
) -> NodeInvokeResultParams {
    encode_bounded_invoke_result_with_limit(req, outcome, MAX_NODE_INVOKE_RESULT_BYTES)
}

fn encode_bounded_invoke_result_with_limit(
    req: &NodeInvokeRequest,
    outcome: Result<Result<String, serde_json::Error>, tokio::time::error::Elapsed>,
    max_bytes: usize,
) -> NodeInvokeResultParams {
    match outcome {
        Ok(Ok(json)) if json.len() <= max_bytes => NodeInvokeResultParams {
            id: req.id.clone(),
            node_id: req.node_id.clone(),
            ok: true,
            payload: None,
            payload_json: Some(json),
            error: None,
        },
        Ok(Ok(json)) => NodeInvokeResultParams {
            id: req.id.clone(),
            node_id: req.node_id.clone(),
            ok: false,
            payload: None,
            payload_json: None,
            error: Some(NodeInvokeError {
                code: Some("PAYLOAD_TOO_LARGE".to_string()),
                message: Some(format!(
                    "result payload ({} bytes) exceeds {} byte limit",
                    json.len(),
                    max_bytes
                )),
            }),
        },
        Ok(Err(err)) => NodeInvokeResultParams {
            id: req.id.clone(),
            node_id: req.node_id.clone(),
            ok: false,
            payload: None,
            payload_json: None,
            error: Some(NodeInvokeError {
                code: Some("INTERNAL_ERROR".to_string()),
                message: Some(format!("failed to serialize telemetry payload: {err}")),
            }),
        },
        Err(_) => NodeInvokeResultParams {
            id: req.id.clone(),
            node_id: req.node_id.clone(),
            ok: false,
            payload: None,
            payload_json: None,
            error: Some(NodeInvokeError {
                code: Some("TIMEOUT".to_string()),
                message: Some(format!("command '{}' timed out", req.command)),
            }),
        },
    }
}
