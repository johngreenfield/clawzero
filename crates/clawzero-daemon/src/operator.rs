use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use clawzero_common::identity::{generate_uuid_v4, DeviceAuthPayloadV3, OPENCLAW_PROTOCOL_VERSION};
use clawzero_common::ipc::{NotificationPriority, OperatorState};
use clawzero_common::protocol::{
    build_chat_send_frame, build_sessions_messages_subscribe_frame, build_tts_speak_frame,
    ConnectAuth, ConnectClientInfo, ConnectParams, GatewayFrame, RequestFrame,
    GATEWAY_CLIENT_ID_OPERATOR_LINUX, GATEWAY_CLIENT_MODE_BACKEND, GATEWAY_OPERATOR_SCOPES,
    GATEWAY_ROLE_OPERATOR,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use tokio::time::{interval, timeout};
use tokio_tungstenite::connect_async_tls_with_config;
use tokio_tungstenite::tungstenite::Message;

use crate::gateway::{
    build_tls_connector, next_frame_id, wait_for_challenge, wait_for_connect_response,
    ChatEventOutcome, ChatStreamTracker, ConnectResponseError, GatewayLoopConfig,
};
use crate::voice::{should_speak_reply, PromptOrigin};
use crate::{spawn_tts_playback, DaemonState};

const DEFAULT_TICK_INTERVAL_MS: u64 = 30_000;
const MIN_TICK_INTERVAL_MS: u64 = 1_000;

/// Control commands sent to the companion `role: "operator"` WebSocket manager.
pub enum OperatorCommand {
    SyncTarget {
        gateway_url: String,
        tls_fingerprint: Option<String>,
        shared_token: Option<String>,
    },
    Disconnect,
    SendPrompt {
        session_key: String,
        message: String,
        origin: PromptOrigin,
        ack_tx: oneshot::Sender<Result<u64, String>>,
    },
    SpeakTts {
        text: String,
        resp_tx: oneshot::Sender<Result<Vec<u8>, String>>,
    },
}

impl fmt::Debug for OperatorCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SyncTarget {
                gateway_url,
                tls_fingerprint,
                shared_token,
            } => f
                .debug_struct("SyncTarget")
                .field("gateway_url", gateway_url)
                .field("tls_fingerprint", tls_fingerprint)
                .field("shared_token", &shared_token.as_ref().map(|_| "[REDACTED]"))
                .finish(),
            Self::Disconnect => write!(f, "Disconnect"),
            Self::SendPrompt {
                session_key,
                message,
                origin,
                ..
            } => f
                .debug_struct("SendPrompt")
                .field("session_key", session_key)
                .field("message_len", &message.len())
                .field("origin", origin)
                .finish(),
            Self::SpeakTts { text, .. } => f
                .debug_struct("SpeakTts")
                .field("text_len", &text.len())
                .finish(),
        }
    }
}

struct OperatorTarget {
    gateway_url: String,
    tls_fingerprint: Option<String>,
    shared_token: Option<String>,
}

enum OperatorSessionExit {
    Shutdown,
    DisconnectedByCommand,
    SwitchTarget(OperatorTarget),
    AwaitingApproval(Option<String>),
    RetryableError(String),
}

/// Run the companion `role: "operator"` WebSocket loop alongside the `role: "node"` socket.
///
/// Shares the same Ed25519 identity and TLS connector, persists `operator_device_token`
/// independently of `node` `device_token`, subscribes to `agent:main:node-<device_id>`,
/// and routes `4:Msgs` `chat.send` prompts and incoming `chat` events.
pub async fn run_operator_loop(
    state: Arc<Mutex<DaemonState>>,
    mut cmd_rx: mpsc::Receiver<OperatorCommand>,
    mut shutdown_rx: watch::Receiver<bool>,
    loop_cfg: GatewayLoopConfig,
) {
    let mut target: Option<OperatorTarget> = {
        let guard = state.lock().await;
        guard.saved_gateway_url().map(|url| OperatorTarget {
            gateway_url: url,
            tls_fingerprint: guard.credentials().tls_fingerprint.clone(),
            shared_token: guard
                .config()
                .active_gateway_profile()
                .and_then(|p| p.token.clone()),
        })
    };

    let mut backoff = loop_cfg.initial_backoff;
    let mut approval_backoff = loop_cfg.pending_approval_backoff;
    let max_approval_backoff = (loop_cfg.pending_approval_backoff * 3).min(Duration::from_secs(15));
    let mut logged_approval_hint = false;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let Some(ref mut current_target) = target else {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(OperatorCommand::SyncTarget {
                            gateway_url,
                            tls_fingerprint,
                            shared_token,
                        }) => {
                            target = Some(OperatorTarget {
                                gateway_url,
                                tls_fingerprint,
                                shared_token,
                            });
                            backoff = loop_cfg.initial_backoff;
                            approval_backoff = loop_cfg.pending_approval_backoff;
                            logged_approval_hint = false;
                        }
                        Some(OperatorCommand::Disconnect) => {
                            let mut guard = state.lock().await;
                            guard.set_operator_state(OperatorState::Disconnected, None);
                        }
                        Some(OperatorCommand::SendPrompt { ack_tx, .. }) => {
                            let _ = ack_tx.send(Err("Operator companion disconnected".to_string()));
                        }
                        Some(OperatorCommand::SpeakTts { resp_tx, .. }) => {
                            let _ = resp_tx.send(Err("Operator companion disconnected".to_string()));
                        }
                        None => break,
                    }
                }
            }
            continue;
        };

        let outcome = run_single_operator_session(
            Arc::clone(&state),
            current_target,
            &mut cmd_rx,
            &mut shutdown_rx,
            loop_cfg.handshake_timeout,
        )
        .await;

        let sleep_duration = match outcome {
            OperatorSessionExit::Shutdown => break,
            OperatorSessionExit::DisconnectedByCommand => {
                target = None;
                backoff = loop_cfg.initial_backoff;
                approval_backoff = loop_cfg.pending_approval_backoff;
                logged_approval_hint = false;
                continue;
            }
            OperatorSessionExit::SwitchTarget(next_target) => {
                target = Some(next_target);
                backoff = loop_cfg.initial_backoff;
                approval_backoff = loop_cfg.pending_approval_backoff;
                logged_approval_hint = false;
                continue;
            }
            OperatorSessionExit::AwaitingApproval(req_id) => {
                let msg = match req_id {
                    Some(id) => format!("Approve operator on GW (request {id})"),
                    None => "Approve operator on GW (openclaw devices approve)".to_string(),
                };
                if !logged_approval_hint {
                    eprintln!(
                        "clawzero-daemon: Operator companion awaiting approval — run: openclaw devices approve"
                    );
                    logged_approval_hint = true;
                }
                {
                    let mut guard = state.lock().await;
                    guard.set_operator_state(OperatorState::AwaitingApproval, Some(msg));
                }
                let wait = approval_backoff;
                approval_backoff = (approval_backoff * 2).min(max_approval_backoff);
                wait
            }
            OperatorSessionExit::RetryableError(reason) => {
                logged_approval_hint = false;
                approval_backoff = loop_cfg.pending_approval_backoff;
                {
                    let mut guard = state.lock().await;
                    if guard.is_awaiting_reply() {
                        guard.set_awaiting_reply(false);
                        guard.push_chat_reply(
                            "OpenClaw",
                            "Operator companion disconnected before reply arrived.".to_string(),
                            NotificationPriority::Active,
                        );
                    }
                    guard.set_operator_state(OperatorState::Disconnected, Some(reason));
                }
                let wait = backoff;
                backoff = (backoff * 2).min(loop_cfg.max_backoff);
                wait
            }
        };

        tokio::select! {
            _ = tokio::time::sleep(sleep_duration) => {}
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(OperatorCommand::SyncTarget {
                        gateway_url,
                        tls_fingerprint,
                        shared_token,
                    }) => {
                        target = Some(OperatorTarget {
                            gateway_url,
                            tls_fingerprint,
                            shared_token,
                        });
                        backoff = loop_cfg.initial_backoff;
                        approval_backoff = loop_cfg.pending_approval_backoff;
                        logged_approval_hint = false;
                    }
                    Some(OperatorCommand::Disconnect) => {
                        target = None;
                        let mut guard = state.lock().await;
                        guard.set_operator_state(OperatorState::Disconnected, None);
                    }
                    Some(OperatorCommand::SendPrompt { ack_tx, .. }) => {
                        let st = state.lock().await.operator_state();
                        let msg = if st == OperatorState::AwaitingApproval {
                            "Operator companion awaiting approval — run: openclaw devices approve"
                                .to_string()
                        } else {
                            "Operator companion disconnected".to_string()
                        };
                        let _ = ack_tx.send(Err(msg));
                    }
                    Some(OperatorCommand::SpeakTts { resp_tx, .. }) => {
                        let _ = resp_tx.send(Err("Operator companion disconnected".to_string()));
                    }
                    None => break,
                }
            }
        }
    }
}

async fn run_single_operator_session(
    state: Arc<Mutex<DaemonState>>,
    target: &OperatorTarget,
    cmd_rx: &mut mpsc::Receiver<OperatorCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
    handshake_timeout: Duration,
) -> OperatorSessionExit {
    {
        let mut guard = state.lock().await;
        if guard.operator_state() != OperatorState::AwaitingApproval {
            guard.set_operator_state(OperatorState::Connecting, None);
        }
    }

    let connector = match build_tls_connector(target.tls_fingerprint.as_deref()) {
        Ok(c) => c,
        Err(err) => return OperatorSessionExit::RetryableError(err.to_string()),
    };

    let connect_res = timeout(
        handshake_timeout,
        connect_async_tls_with_config(&target.gateway_url, None, false, Some(connector)),
    )
    .await;

    let (ws_stream, _) = match connect_res {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            return OperatorSessionExit::RetryableError(format!(
                "operator ws connect failed: {err}"
            ))
        }
        Err(_) => {
            return OperatorSessionExit::RetryableError("operator ws connect timed out".to_string())
        }
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    // 1. Wait for pre-connect `connect.challenge`.
    let challenge = match wait_for_challenge(&mut ws_rx, handshake_timeout).await {
        Ok(ch) => ch,
        Err(msg) => {
            let _ = ws_tx.send(Message::Close(None)).await;
            return OperatorSessionExit::RetryableError(msg);
        }
    };

    // 2. Build and sign `connect` frame with `role: "operator"` and least-privilege scopes.
    let connect_id = next_frame_id("op-connect");
    let (connect_frame, used_op_token) = {
        let guard = state.lock().await;
        let identity = match guard.credentials().identity() {
            Ok(id) => id,
            Err(err) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return OperatorSessionExit::RetryableError(format!("identity load failed: {err}"));
            }
        };

        let stored_op_token = guard.stored_operator_device_token();
        let (auth, sign_token, used_dt) = if let Some(ref dt) = stored_op_token {
            (
                Some(ConnectAuth {
                    device_token: Some(dt.clone()),
                    ..ConnectAuth::default()
                }),
                Some(dt.as_str()),
                true,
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

        // Match the node record's platform/deviceFamily ("linux" on Linux, OS elsewhere)
        // to avoid triggering `metadata-upgrade` on the shared Ed25519 device identity.
        let platform = std::env::consts::OS;
        let device_family = platform;

        let payload_v3 = DeviceAuthPayloadV3 {
            device_id: identity.device_id(),
            client_id: GATEWAY_CLIENT_ID_OPERATOR_LINUX,
            client_mode: GATEWAY_CLIENT_MODE_BACKEND,
            role: GATEWAY_ROLE_OPERATOR,
            scopes: GATEWAY_OPERATOR_SCOPES,
            signed_at_ms: challenge.ts,
            token: sign_token,
            nonce: &challenge.nonce,
            platform: Some(platform),
            device_family: Some(device_family),
        };
        let signed_device = match identity.sign_challenge(&payload_v3) {
            Ok(d) => d,
            Err(err) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return OperatorSessionExit::RetryableError(format!("signing failed: {err}"));
            }
        };

        let params = ConnectParams {
            min_protocol: OPENCLAW_PROTOCOL_VERSION,
            max_protocol: OPENCLAW_PROTOCOL_VERSION,
            client: ConnectClientInfo {
                id: GATEWAY_CLIENT_ID_OPERATOR_LINUX.to_string(),
                display_name: Some("Cardputer Zero".to_string()),
                version: env!("CARGO_PKG_VERSION").to_string(),
                platform: platform.to_string(),
                device_family: Some(device_family.to_string()),
                model_identifier: Some("M5Stack-CardputerZero".to_string()),
                mode: GATEWAY_CLIENT_MODE_BACKEND.to_string(),
            },
            caps: Vec::new(),
            commands: Vec::new(),
            permissions: Default::default(),
            role: GATEWAY_ROLE_OPERATOR.to_string(),
            scopes: GATEWAY_OPERATOR_SCOPES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            device: signed_device,
            auth,
        };

        let req = GatewayFrame::Req(RequestFrame {
            id: connect_id.clone(),
            method: "connect".to_string(),
            params: serde_json::to_value(&params).ok(),
        });
        (req, used_dt)
    };

    let encoded_connect = match serde_json::to_string(&connect_frame) {
        Ok(s) => s,
        Err(err) => {
            return OperatorSessionExit::RetryableError(format!("connect serialize error: {err}"))
        }
    };
    if let Err(err) = ws_tx.send(Message::Text(encoded_connect.into())).await {
        return OperatorSessionExit::RetryableError(format!("operator connect send failed: {err}"));
    }

    // 3. Await `hello-ok` or role/scope-upgrade approval error.
    let hello =
        match wait_for_connect_response(&mut ws_rx, &connect_id, handshake_timeout, used_op_token)
            .await
        {
            Ok(h) => h,
            Err(ConnectResponseError::PendingApproval(req_id)) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return OperatorSessionExit::AwaitingApproval(req_id);
            }
            Err(ConnectResponseError::DeviceTokenRejected(detail)) => {
                // Clear stale operator_device_token so next retry can fall back cleanly without
                // disturbing the node's device_token.
                let _ = state.lock().await.clear_operator_device_token();
                let _ = ws_tx.send(Message::Close(None)).await;
                return OperatorSessionExit::RetryableError(format!(
                    "operator device token rejected ({detail})"
                ));
            }
            Err(ConnectResponseError::Other(msg)) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                return OperatorSessionExit::RetryableError(msg);
            }
        };

    // 4. Handshake succeeded (`hello-ok`): persist `operator_device_token` independently of node token.
    let (node_session_key, canonical_session_key) = {
        let mut guard = state.lock().await;
        if let Some(auth) = hello.auth {
            if let Some(op_token) = auth.device_token {
                if let Err(err) = guard.persist_operator_device_token(op_token) {
                    eprintln!("clawzero-daemon: failed to persist operator_device_token: {err}");
                }
            }
        }
        guard.set_operator_state(OperatorState::Connected, None);
        (
            guard.effective_chat_session_key(),
            guard.effective_operator_session_key(),
        )
    };

    // 5. Subscribe to the node's canonical session messages via closed-object `sessions.messages.subscribe`.
    let sub_frame =
        build_sessions_messages_subscribe_frame(next_frame_id("op-sub"), &canonical_session_key);
    if let Ok(encoded) = serde_json::to_string(&sub_frame) {
        if let Err(err) = ws_tx.send(Message::Text(encoded.into())).await {
            return OperatorSessionExit::RetryableError(format!(
                "sessions.messages.subscribe send failed: {err}"
            ));
        }
    }

    type PendingSendEntry = (String, PromptOrigin, oneshot::Sender<Result<u64, String>>);
    let mut pending_sends: HashMap<String, PendingSendEntry> = HashMap::new();
    let mut pending_tts: HashMap<String, oneshot::Sender<Result<Vec<u8>, String>>> = HashMap::new();
    let mut chat_tracker = ChatStreamTracker::new();

    let tick_ms = hello
        .policy
        .and_then(|p| p.tick_interval_ms)
        .unwrap_or(DEFAULT_TICK_INTERVAL_MS)
        .max(MIN_TICK_INTERVAL_MS);
    let tick_interval = Duration::from_millis(tick_ms);
    let dead_threshold = tick_interval * 3;
    let mut keepalive_timer = interval(tick_interval);
    keepalive_timer.tick().await;
    let mut last_activity = Instant::now();

    // 6. Connected operator event & `chat.send` dispatch loop.
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    chat_tracker.clear_active();
                    let _ = ws_tx.send(Message::Close(None)).await;
                    return OperatorSessionExit::Shutdown;
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(OperatorCommand::SyncTarget {
                        gateway_url,
                        tls_fingerprint,
                        shared_token,
                    }) => {
                        chat_tracker.clear_active();
                        let _ = ws_tx.send(Message::Close(None)).await;
                        return OperatorSessionExit::SwitchTarget(OperatorTarget {
                            gateway_url,
                            tls_fingerprint,
                            shared_token,
                        });
                    }
                    Some(OperatorCommand::Disconnect) => {
                        chat_tracker.clear_active();
                        let _ = ws_tx.send(Message::Close(None)).await;
                        let mut guard = state.lock().await;
                        guard.set_awaiting_reply(false);
                        guard.set_operator_state(OperatorState::Disconnected, None);
                        return OperatorSessionExit::DisconnectedByCommand;
                    }
                    Some(OperatorCommand::SendPrompt {
                        session_key,
                        message,
                        origin,
                        ack_tx,
                    }) => {
                        let req_id = next_frame_id("chat-send");
                        let idempotency_key = generate_uuid_v4();
                        let req_frame =
                            build_chat_send_frame(&req_id, &session_key, &message, &idempotency_key);
                        match serde_json::to_string(&req_frame) {
                            Ok(encoded) => {
                                if let Err(err) = ws_tx.send(Message::Text(encoded.into())).await {
                                    let _ = ack_tx.send(Err(format!("chat.send write failed: {err}")));
                                    return OperatorSessionExit::RetryableError(format!(
                                        "chat.send write failed: {err}"
                                    ));
                                }
                                pending_sends.insert(req_id, (message, origin, ack_tx));
                            }
                            Err(err) => {
                                let _ = ack_tx.send(Err(format!("chat.send encode failed: {err}")));
                            }
                        }
                    }
                    Some(OperatorCommand::SpeakTts { text, resp_tx }) => {
                        let req_id = next_frame_id("tts-speak");
                        let req_frame = build_tts_speak_frame(&req_id, &text);
                        match serde_json::to_string(&req_frame) {
                            Ok(encoded) => {
                                if let Err(err) = ws_tx.send(Message::Text(encoded.into())).await {
                                    let _ = resp_tx.send(Err(format!("tts.speak write failed: {err}")));
                                    return OperatorSessionExit::RetryableError(format!(
                                        "tts.speak write failed: {err}"
                                    ));
                                }
                                pending_tts.insert(req_id, resp_tx);
                            }
                            Err(err) => {
                                let _ = resp_tx.send(Err(format!("tts.speak encode failed: {err}")));
                            }
                        }
                    }
                    None => {
                        chat_tracker.clear_active();
                        let _ = ws_tx.send(Message::Close(None)).await;
                        return OperatorSessionExit::Shutdown;
                    }
                }
            }
            _ = keepalive_timer.tick() => {
                if last_activity.elapsed() >= dead_threshold {
                    chat_tracker.clear_active();
                    let _ = ws_tx.send(Message::Close(None)).await;
                    return OperatorSessionExit::RetryableError(
                        "operator keepalive timed out".to_string(),
                    );
                }
                if let Err(err) = ws_tx.send(Message::Ping(Vec::new().into())).await {
                    chat_tracker.clear_active();
                    return OperatorSessionExit::RetryableError(format!("operator ping failed: {err}"));
                }
            }
            frame = ws_rx.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => {
                        last_activity = Instant::now();
                        match serde_json::from_str::<GatewayFrame>(&text) {
                            Ok(GatewayFrame::Res(res)) => {
                                if let Some((prompt_body, origin, ack_tx)) =
                                    pending_sends.remove(&res.id)
                                {
                                    if res.ok {
                                        let entry_id = {
                                            let mut guard = state.lock().await;
                                            let entry = guard.push_outgoing_message(prompt_body);
                                            guard.set_pending_prompt_origin(Some(origin));
                                            guard.set_awaiting_reply(true);
                                            entry.id
                                        };
                                        let _ = ack_tx.send(Ok(entry_id));
                                    } else {
                                        let err_msg = res
                                            .error
                                            .as_ref()
                                            .map(|e| e.message.clone())
                                            .unwrap_or_else(|| "chat.send rejected by Gateway".to_string());
                                        {
                                            let mut guard = state.lock().await;
                                            guard.set_pending_prompt_origin(None);
                                            guard.set_awaiting_reply(false);
                                            guard.push_chat_reply(
                                                "OpenClaw",
                                                format!("Error: {err_msg}"),
                                                NotificationPriority::Active,
                                            );
                                        }
                                        let _ = ack_tx.send(Err(err_msg));
                                    }
                                } else if let Some(resp_tx) = pending_tts.remove(&res.id) {
                                    if res.ok {
                                        let b64 = res
                                            .payload
                                            .as_ref()
                                            .and_then(|p| p.get("audioBase64"))
                                            .and_then(|v| v.as_str());
                                        match b64 {
                                            Some(encoded) => match STANDARD.decode(encoded) {
                                                Ok(wav_bytes) => {
                                                    let _ = resp_tx.send(Ok(wav_bytes));
                                                }
                                                Err(_) => {
                                                    let _ = resp_tx.send(Err(
                                                        "tts.speak returned invalid base64 audio"
                                                            .to_string(),
                                                    ));
                                                }
                                            },
                                            None => {
                                                let _ = resp_tx.send(Err(
                                                    "tts.speak response missing audioBase64"
                                                        .to_string(),
                                                ));
                                            }
                                        }
                                    } else {
                                        let err_msg = res
                                            .error
                                            .as_ref()
                                            .map(|e| e.message.clone())
                                            .unwrap_or_else(|| "tts.speak failed".to_string());
                                        let _ = resp_tx.send(Err(err_msg));
                                    }
                                }
                            }
                            Ok(GatewayFrame::Event(ev)) if ev.event == "chat" => {
                                if let Some(payload) = ev.payload {
                                    if let Some(outcome) = chat_tracker.process_chat_event(
                                        &node_session_key,
                                        &payload,
                                        ev.seq,
                                    ) {
                                        match outcome {
                                            ChatEventOutcome::Final { text, .. } => {
                                                let should_speak = {
                                                    let mut guard = state.lock().await;
                                                    let origin = guard
                                                        .take_pending_prompt_origin()
                                                        .unwrap_or(PromptOrigin::Typed);
                                                    let speak = should_speak_reply(
                                                        origin,
                                                        guard.config().voice.tts_for_typed_prompts,
                                                        guard.config().audio_speaker_enabled,
                                                    );
                                                    if speak {
                                                        // Skip duplicate notification chime while TTS plays;
                                                        // spawn_tts_playback falls back to chime on TTS error.
                                                        guard.push_chat_reply_silent(
                                                            "OpenClaw",
                                                            text.clone(),
                                                            NotificationPriority::Active,
                                                        );
                                                    } else {
                                                        guard.push_chat_reply(
                                                            "OpenClaw",
                                                            text.clone(),
                                                            NotificationPriority::Active,
                                                        );
                                                    }
                                                    guard.set_awaiting_reply(false);
                                                    speak
                                                };
                                                if should_speak {
                                                    spawn_tts_playback(
                                                        Arc::clone(&state),
                                                        text,
                                                        true,
                                                    );
                                                }
                                            }
                                            ChatEventOutcome::Error { message }
                                            | ChatEventOutcome::Aborted { message } => {
                                                let mut guard = state.lock().await;
                                                guard.set_pending_prompt_origin(None);
                                                guard.push_chat_reply(
                                                    "OpenClaw",
                                                    message,
                                                    NotificationPriority::Active,
                                                );
                                                guard.set_awaiting_reply(false);
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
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
                        chat_tracker.clear_active();
                        return OperatorSessionExit::RetryableError(
                            "operator gateway closed connection".to_string(),
                        );
                    }
                    Some(Ok(_)) => {
                        last_activity = Instant::now();
                    }
                    Some(Err(err)) => {
                        chat_tracker.clear_active();
                        return OperatorSessionExit::RetryableError(format!(
                            "operator ws read error: {err}"
                        ));
                    }
                    None => {
                        chat_tracker.clear_active();
                        return OperatorSessionExit::RetryableError(
                            "operator gateway stream ended".to_string(),
                        );
                    }
                }
            }
        }
    }
}
