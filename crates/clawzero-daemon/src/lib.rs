pub mod audio;
pub mod camera;
pub mod discovery;
pub mod expansion;
pub mod gateway;
pub mod notifications;
pub mod operator;
pub mod sensors;
pub mod telemetry;
pub mod voice;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clawzero_common::config::{
    derive_profile_name_from_url, ClawZeroConfig, GatewayProfile, MAX_GATEWAY_PROFILES,
};
use clawzero_common::error::ClawZeroError;
use clawzero_common::identity::{CredentialStore, DeviceGrant};
use clawzero_common::ipc::{
    Capability, ConnectionState, ExpansionCapInfo, GatewayProfileSummary, GroveSensorInfo,
    IpcEndpoint, IpcRequest, IpcResponse, NodeStatus, NotificationDelivery, NotificationEntry,
    NotificationPriority, OperatorState, VoiceState, MAX_IPC_LINE_BYTES,
};
use clawzero_common::ipc_client::read_bounded_line;
use clawzero_common::transport::{
    decode_pairing_setup_code, normalize_tls_fingerprint, validate_gateway_url,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc, watch, Mutex};

use crate::audio::{
    select_notification_chime, AudioEngine, BuiltInTone, PttCaptureHandle, PTT_MIN_DURATION_MS,
};
use crate::expansion::ExpansionManager;
use crate::gateway::GatewayCommand;
use crate::notifications::{
    notifications_path_for_config, now_unix_secs, sanitize_chat_text, NotificationEvent,
    NotificationStore, SanitizedNotification, MAX_PROMPT_CHARS,
};
use crate::operator::OperatorCommand;
use crate::sensors::{resolve_include_flags, SensorManager};
use crate::voice::{
    play_tts_wav_interruptible, sanitize_text_for_tts, synthesize_direct_wav, transcribe_wav,
    PromptOrigin, VOICE_HTTP_TIMEOUT,
};

/// Shared runtime state owned by `clawzero-daemon`.
#[derive(Debug)]
pub struct DaemonState {
    config: ClawZeroConfig,
    config_path: PathBuf,
    credentials: CredentialStore,
    credentials_path: PathBuf,
    notifications_path: PathBuf,
    started_at: Instant,
    connection_state: ConnectionState,
    status_message: Option<String>,
    last_command: Option<String>,
    last_command_at: Option<u64>,
    notifications: NotificationStore,
    notification_tx: broadcast::Sender<NotificationEvent>,
    audio: AudioEngine,
    expansion: ExpansionManager,
    expansion_cap: Option<ExpansionCapInfo>,
    sensors: SensorManager,
    grove_sensor: Option<GroveSensorInfo>,
    awaiting_reply_since: Option<Instant>,
    operator_state: OperatorState,
    operator_error: Option<String>,
    voice_state: VoiceState,
    voice_error: Option<String>,
    ptt_capture: Option<PttCaptureHandle>,
    tts_cancel: Option<Arc<AtomicBool>>,
    pending_prompt_origin: Option<PromptOrigin>,
    gateway_tx: Option<mpsc::Sender<GatewayCommand>>,
    operator_tx: Option<mpsc::Sender<OperatorCommand>>,
}

impl DaemonState {
    /// Load persisted config, Ed25519 credentials, and notification ring buffer (creating defaults if absent).
    pub fn load(config_path: PathBuf, credentials_path: PathBuf) -> Result<Self, ClawZeroError> {
        let config_existed = config_path.exists();
        let mut config = ClawZeroConfig::load(&config_path)?;
        let credentials = CredentialStore::load_or_create(&credentials_path)?;
        let migrated = config.migrate_legacy_profile(
            credentials.gateway_url.as_deref(),
            credentials.tls_fingerprint.as_deref(),
            credentials.grant.as_ref(),
        );
        if !config_existed || migrated {
            config.save_atomic(&config_path)?;
        }
        let notifications_path = notifications_path_for_config(&config_path);
        let notifications = NotificationStore::load_or_default(&notifications_path);
        let (notification_tx, _) = broadcast::channel(16);
        Ok(Self {
            config,
            config_path,
            credentials,
            credentials_path,
            notifications_path,
            started_at: Instant::now(),
            connection_state: ConnectionState::Disconnected,
            status_message: None,
            last_command: None,
            last_command_at: None,
            notifications,
            notification_tx,
            audio: AudioEngine::new(),
            expansion: ExpansionManager::new(),
            expansion_cap: None,
            sensors: SensorManager::new(),
            grove_sensor: None,
            awaiting_reply_since: None,
            operator_state: OperatorState::Disconnected,
            operator_error: None,
            voice_state: VoiceState::Idle,
            voice_error: None,
            ptt_capture: None,
            tts_cancel: None,
            pending_prompt_origin: None,
            gateway_tx: None,
            operator_tx: None,
        })
    }

    /// Return a cloneable handle to the shared ALSA [`AudioEngine`] (mutex-guarded).
    pub fn audio_engine(&self) -> AudioEngine {
        self.audio.clone()
    }

    /// Return a cloneable handle to the shared [`ExpansionManager`] (mutex-guarded).
    pub fn expansion_manager(&self) -> ExpansionManager {
        self.expansion.clone()
    }

    /// Return the most recently probed expansion cap info, if any.
    pub fn expansion_cap(&self) -> Option<ExpansionCapInfo> {
        self.expansion_cap.clone()
    }

    /// Update the cached expansion cap probe result.
    pub fn set_expansion_cap(&mut self, cap: Option<ExpansionCapInfo>) {
        self.expansion_cap = cap;
    }

    /// Return a cloneable handle to the shared [`SensorManager`] (mutex-guarded Grove bus).
    pub fn sensor_manager(&self) -> SensorManager {
        self.sensors.clone()
    }

    /// Return the most recently detected Grove I2C sensor info, if any.
    pub fn grove_sensor(&self) -> Option<GroveSensorInfo> {
        self.grove_sensor.clone()
    }

    /// Update the cached Grove I2C sensor info.
    pub fn set_grove_sensor(&mut self, info: Option<GroveSensorInfo>) {
        self.grove_sensor = info;
    }

    /// Attach a channel for sending live control commands to the Gateway WS loop (`role: "node"`).
    pub fn with_gateway_tx(mut self, tx: mpsc::Sender<GatewayCommand>) -> Self {
        self.gateway_tx = Some(tx);
        self
    }

    /// Attach a channel for sending live control commands to the companion operator WS loop.
    pub fn with_operator_tx(mut self, tx: mpsc::Sender<OperatorCommand>) -> Self {
        self.operator_tx = Some(tx);
        self
    }

    /// Subscribe to incoming notification events (internal hook for CZ-12 audio chime).
    pub fn subscribe_notifications(&self) -> broadcast::Receiver<NotificationEvent> {
        self.notification_tx.subscribe()
    }

    /// Build a [`NodeStatus`] snapshot from the current daemon state.
    pub fn status_snapshot(&self) -> NodeStatus {
        NodeStatus {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            device_id: Some(self.credentials.device_id.clone()),
            uptime_secs: self.started_at.elapsed().as_secs(),
            connection_state: self.connection_state,
            status_message: self.status_message.clone(),
            gateway_url: self.saved_gateway_url(),
            capabilities: self.config.capabilities.clone(),
            camera_resolution: self.config.camera_resolution,
            camera_quality: self.config.camera_quality,
            camera_rotation: self.config.effective_camera_rotation(),
            audio_mic_enabled: self.config.audio_mic_enabled,
            audio_speaker_enabled: self.config.audio_speaker_enabled,
            notify_chime_enabled: self.config.notify_chime_enabled,
            audio_device: self.config.audio_device.clone(),
            location_enabled: self.config.location_enabled,
            expansion_cap: self.expansion_cap.clone(),
            sensors_enabled: self.config.sensors_enabled,
            imu_present: SensorManager::is_imu_present(),
            grove_sensor: self.grove_sensor.clone(),
            battery_percent: telemetry::read_battery_percent(
                self.config.hardware.power_supply_path.as_deref(),
            ),
            wifi_rssi_dbm: telemetry::read_wifi_rssi_dbm(),
            daemon_rss_kb: telemetry::read_daemon_rss_kb(),
            active_profile_name: self.config.active_gateway_profile().map(|p| p.name.clone()),
            active_profile_index: self.config.active_profile,
            profile_count: self.config.profiles.len(),
            last_command: self.last_command.clone(),
            last_command_at: self.last_command_at,
            unread_notifications: self.notifications.unread_count(),
            awaiting_reply: self.is_awaiting_reply(),
            operator_state: self.operator_state,
            operator_error: self.operator_error.clone(),
            voice_state: self.voice_state,
            voice_error: self.voice_error.clone(),
            ptt_elapsed_ms: self
                .ptt_capture
                .as_ref()
                .map(|h| h.elapsed_ms())
                .unwrap_or(0),
            stt_configured: self.config.voice.is_stt_configured(),
            tts_for_typed_prompts: self.config.voice.tts_for_typed_prompts,
        }
    }

    /// Record the origin (`Voice` vs `Typed`) of the prompt currently awaiting a reply.
    pub fn set_pending_prompt_origin(&mut self, origin: Option<PromptOrigin>) {
        self.pending_prompt_origin = origin;
    }

    /// Consume and return the origin of the prompt currently awaiting a reply.
    pub fn take_pending_prompt_origin(&mut self) -> Option<PromptOrigin> {
        self.pending_prompt_origin.take()
    }

    /// Immediately cancel any active TTS playback (barge-in).
    pub fn cancel_active_tts(&mut self) {
        if let Some(cancel) = self.tts_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        if self.voice_state == VoiceState::Speaking {
            self.voice_state = VoiceState::Idle;
        }
    }

    /// Resolve the short node chat session key (`node-<device_id>` or config override).
    pub fn effective_chat_session_key(&self) -> String {
        self.config
            .effective_chat_session_key(&self.credentials.device_id)
    }

    /// Resolve the canonical OpenClaw operator session key (`agent:main:node-<device_id>`).
    pub fn effective_operator_session_key(&self) -> String {
        let short = self.effective_chat_session_key();
        if short.contains(':') {
            short
        } else {
            format!("agent:main:{short}")
        }
    }

    /// Return the companion operator socket state.
    pub fn operator_state(&self) -> OperatorState {
        self.operator_state
    }

    /// Update the companion operator socket state and optional concise error/hint.
    pub fn set_operator_state(&mut self, state: OperatorState, error: Option<String>) {
        self.operator_state = state;
        self.operator_error = error;
    }

    /// Return the stored `operator_device_token` (preferring active profile, falling back to credentials).
    pub fn stored_operator_device_token(&self) -> Option<String> {
        self.config
            .active_gateway_profile()
            .and_then(|p| p.operator_device_token.clone())
            .or_else(|| self.credentials.operator_device_token.clone())
    }

    /// Atomically persist `operator_device_token` without modifying the `node` role's `device_token`.
    pub fn persist_operator_device_token(&mut self, token: String) -> Result<(), ClawZeroError> {
        self.credentials.operator_device_token = Some(token.clone());
        self.credentials.save_atomic(&self.credentials_path)?;
        let active_idx = self.config.active_profile;
        if let Some(prof) = self.config.profiles.get_mut(active_idx) {
            if self.credentials.gateway_url.as_deref() == Some(prof.gateway_url.as_str()) {
                prof.operator_device_token = Some(token);
                self.config.save_atomic(&self.config_path)?;
            }
        }
        Ok(())
    }

    /// Clear a rejected/stale `operator_device_token` without touching the `node` role's `device_token`.
    pub fn clear_operator_device_token(&mut self) -> Result<(), ClawZeroError> {
        self.credentials.operator_device_token = None;
        self.credentials.save_atomic(&self.credentials_path)?;
        let active_idx = self.config.active_profile;
        if let Some(prof) = self.config.profiles.get_mut(active_idx) {
            prof.operator_device_token = None;
            let _ = self.config.save_atomic(&self.config_path);
        }
        Ok(())
    }

    /// Clone the companion operator command channel sender, if attached.
    pub fn operator_tx(&self) -> Option<mpsc::Sender<OperatorCommand>> {
        self.operator_tx.clone()
    }

    fn send_operator_cmd(&self, cmd: OperatorCommand) {
        if let Some(ref tx) = self.operator_tx {
            let _ = tx.try_send(cmd);
        }
    }

    /// Return whether the daemon is currently awaiting an assistant reply (auto-clears after 90 s).
    pub fn is_awaiting_reply(&self) -> bool {
        self.awaiting_reply_since
            .is_some_and(|since| since.elapsed() < crate::gateway::AWAITING_REPLY_TIMEOUT)
    }

    /// Set or clear the in-memory `awaiting_reply` flag.
    pub fn set_awaiting_reply(&mut self, awaiting: bool) {
        self.awaiting_reply_since = if awaiting { Some(Instant::now()) } else { None };
    }

    /// Clone the Gateway command channel sender, if attached.
    pub fn gateway_tx(&self) -> Option<mpsc::Sender<GatewayCommand>> {
        self.gateway_tx.clone()
    }

    /// Return the current configuration.
    pub fn config(&self) -> &ClawZeroConfig {
        &self.config
    }

    /// Return the loaded credential store (secrets are redacted in `Debug`).
    pub fn credentials(&self) -> &CredentialStore {
        &self.credentials
    }

    /// Return the saved Gateway URL, preferring the credential store over config.
    pub fn saved_gateway_url(&self) -> Option<String> {
        self.credentials
            .gateway_url
            .clone()
            .or_else(|| self.config.gateway_url.clone())
    }

    /// Return the current Gateway connection state.
    pub fn connection_state(&self) -> ConnectionState {
        self.connection_state
    }

    /// Update the Gateway connection state and human-readable status message.
    pub fn set_connection(&mut self, state: ConnectionState, message: Option<String>) {
        if state != ConnectionState::Connected {
            self.awaiting_reply_since = None;
        }
        self.connection_state = state;
        self.status_message = message;
    }

    /// Record the most recent `node.invoke.request` command name and UTC timestamp.
    pub fn record_last_command(&mut self, command: String) {
        self.last_command = Some(command);
        self.last_command_at = Some(now_unix_secs());
    }

    /// Build redacted summaries of all saved Gateway profiles for IPC / CLI.
    pub fn profile_summaries(&self) -> Vec<GatewayProfileSummary> {
        self.config
            .profiles
            .iter()
            .enumerate()
            .map(|(index, p)| GatewayProfileSummary {
                index,
                name: p.name.clone(),
                gateway_url: p.gateway_url.clone(),
                has_token: p.token.is_some(),
                has_grant: p.grant.is_some(),
                has_tls_pin: p.tls_fingerprint.is_some(),
                active: index == self.config.active_profile,
            })
            .collect()
    }

    /// Store an outgoing prompt message in `notifications.json` (`direction: Outgoing`, `read: true`).
    pub fn push_outgoing_message(&mut self, body: String) -> NotificationEntry {
        let ts = now_unix_secs();
        let clean = sanitize_chat_text(&body, MAX_PROMPT_CHARS);
        let entry = self
            .notifications
            .push_outgoing("You".to_string(), clean, ts);
        if let Err(err) = self.notifications.save_atomic(&self.notifications_path) {
            eprintln!(
                "clawzero-daemon: failed to persist {}: {err}",
                self.notifications_path.display()
            );
        }
        entry
    }

    /// Store an incoming chat reply or error notice in `notifications.json` WITHOUT firing the chime hook
    /// (used when TTS spoken playback is about to speak the reply directly).
    pub fn push_chat_reply_silent(
        &mut self,
        title: impl Into<String>,
        body: String,
        priority: NotificationPriority,
    ) -> NotificationEntry {
        let ts = now_unix_secs();
        let clean = sanitize_chat_text(&body, MAX_PROMPT_CHARS);
        let entry = self.notifications.push(
            SanitizedNotification {
                title: title.into(),
                body: clean,
                priority,
                delivery: NotificationDelivery::Auto,
            },
            ts,
        );
        if let Err(err) = self.notifications.save_atomic(&self.notifications_path) {
            eprintln!(
                "clawzero-daemon: failed to persist {}: {err}",
                self.notifications_path.display()
            );
        }
        entry
    }

    /// Store an incoming chat reply or error notice in `notifications.json` and fire the chime hook.
    pub fn push_chat_reply(
        &mut self,
        title: impl Into<String>,
        body: String,
        priority: NotificationPriority,
    ) -> NotificationEntry {
        let clean = sanitize_chat_text(&body, MAX_PROMPT_CHARS);
        self.push_notification(SanitizedNotification {
            title: title.into(),
            body: clean,
            priority,
            delivery: NotificationDelivery::Auto,
        })
    }

    /// Store an incoming `system.notify` notification, persist atomically, and notify internal subscribers.
    pub fn push_notification(&mut self, notif: SanitizedNotification) -> NotificationEntry {
        let ts = now_unix_secs();
        let entry = self.notifications.push(notif, ts);
        if let Err(err) = self.notifications.save_atomic(&self.notifications_path) {
            eprintln!(
                "clawzero-daemon: failed to persist {}: {err}",
                self.notifications_path.display()
            );
        }
        let _ = self.notification_tx.send(NotificationEvent {
            id: entry.id,
            title: entry.title.clone(),
            priority: entry.priority,
            delivery: entry.delivery,
            timestamp_secs: entry.timestamp_secs,
        });
        entry
    }

    /// Atomically persist a post-approval Gateway `deviceToken` grant (`0600`) and sync active profile.
    pub fn persist_device_grant(&mut self, grant: DeviceGrant) -> Result<(), ClawZeroError> {
        self.credentials.grant = Some(grant.clone());
        self.credentials.save_atomic(&self.credentials_path)?;
        let active_idx = self.config.active_profile;
        if let Some(prof) = self.config.profiles.get_mut(active_idx) {
            if self.credentials.gateway_url.as_deref() == Some(prof.gateway_url.as_str()) {
                prof.grant = Some(grant);
                let _ = self.config.save_atomic(&self.config_path);
            }
        }
        Ok(())
    }

    fn send_gateway_cmd(&self, cmd: GatewayCommand) {
        if let Some(ref tx) = self.gateway_tx {
            let _ = tx.try_send(cmd);
        }
    }
}

/// Background listener that plays a non-blocking speaker chime on incoming `system.notify` events
/// when `audio_speaker_enabled && notify_chime_enabled` and `priority != Passive`.
pub async fn run_notification_chime_loop(
    state: Arc<Mutex<DaemonState>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut notif_rx = state.lock().await.subscribe_notifications();

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            recv = notif_rx.recv() => {
                match recv {
                    Ok(ev) => {
                        let (speaker_on, chime_on, device, pw_dir, audio) = {
                            let guard = state.lock().await;
                            let cfg = guard.config();
                            (
                                cfg.audio_speaker_enabled,
                                cfg.notify_chime_enabled,
                                cfg.audio_device.clone(),
                                cfg.voice.pipewire_runtime_dir.clone(),
                                guard.audio_engine(),
                            )
                        };
                        if let Some(tone) = select_notification_chime(speaker_on, chime_on, ev.priority) {
                            if let Err(err) = audio.try_play_chime_nonblocking(&device, &pw_dir, tone).await {
                                eprintln!(
                                    "clawzero-daemon: notification chime failed ({}): {}",
                                    err.code(),
                                    err.message()
                                );
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

/// Process a single decoded [`IpcRequest`] against shared [`DaemonState`].
pub async fn handle_request(state: &Arc<Mutex<DaemonState>>, req: IpcRequest) -> IpcResponse {
    match req {
        IpcRequest::Ping => IpcResponse::Pong,
        IpcRequest::Status => {
            let guard = state.lock().await;
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::DiscoverGateways { timeout_ms } => {
            let dur = Duration::from_millis(timeout_ms.unwrap_or(2_500).clamp(500, 5_000));
            match discovery::discover_lan_gateways(dur).await {
                Ok(gateways) => IpcResponse::DiscoveredGateways { gateways },
                Err(err) => IpcResponse::Error {
                    code: "discovery_failed".to_string(),
                    message: err.to_string(),
                },
            }
        }
        IpcRequest::SetCapability {
            capability,
            enabled,
        } => {
            let mut guard = state.lock().await;
            let prev_cfg = guard.config.clone();
            let mut advertised_changed = false;
            match capability {
                Capability::Telemetry => {
                    advertised_changed = guard.config.capabilities.telemetry_enabled != enabled;
                    guard.config.capabilities.telemetry_enabled = enabled;
                }
                Capability::Camera => {
                    advertised_changed = guard.config.capabilities.camera_enabled != enabled;
                    guard.config.capabilities.camera_enabled = enabled;
                }
                Capability::Mic => {
                    advertised_changed = guard.config.audio_mic_enabled != enabled;
                    guard.config.audio_mic_enabled = enabled;
                }
                Capability::Speaker => {
                    advertised_changed = guard.config.audio_speaker_enabled != enabled;
                    guard.config.audio_speaker_enabled = enabled;
                }
                Capability::Chime => {
                    // Toggling notify_chime does not alter advertised Gateway commands.
                    guard.config.notify_chime_enabled = enabled;
                }
                Capability::Location => {
                    advertised_changed = guard.config.location_enabled != enabled;
                    guard.config.location_enabled = enabled;
                }
                Capability::Sensors => {
                    advertised_changed = guard.config.sensors_enabled != enabled;
                    guard.config.sensors_enabled = enabled;
                }
            }
            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                guard.config = prev_cfg;
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            if advertised_changed {
                guard.send_gateway_cmd(GatewayCommand::Reconnect);
            }
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::SetCameraSettings {
            resolution,
            quality,
            rotation,
        } => {
            if let Some(q) = quality {
                if !(10..=95).contains(&q) {
                    return IpcResponse::Error {
                        code: "invalid_camera_quality".to_string(),
                        message: format!("camera_quality must be in 10..=95 (got {q})"),
                    };
                }
            }
            if let Some(rot) = rotation {
                if rot != 0 && rot != 180 {
                    return IpcResponse::Error {
                        code: "invalid_camera_rotation".to_string(),
                        message: format!("camera_rotation must be 0 or 180 (got {rot})"),
                    };
                }
            }

            let mut guard = state.lock().await;
            let prev_cfg = guard.config.clone();
            if let Some(res) = resolution {
                guard.config.camera_resolution = res;
            }
            if let Some(q) = quality {
                guard.config.camera_quality = q;
            }
            if let Some(rot) = rotation {
                guard.config.camera_rotation = rot;
                guard.config.hardware.camera_rotation = None;
            }
            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                guard.config = prev_cfg;
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            // Camera settings do not change advertised Gateway capabilities, so no reconnect is needed.
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::StartPairing {
            setup_code,
            gateway_url,
            token,
            tls_fingerprint,
            from_mdns,
        } => {
            let (resolved_url, bootstrap_token, shared_token, requested_pin) =
                if let Some(code) = setup_code {
                    match decode_pairing_setup_code(&code, None, false) {
                        Ok(payload) => (
                            payload.url,
                            Some(payload.bootstrap_token),
                            None,
                            payload.tls_fingerprint,
                        ),
                        Err(err) => {
                            return IpcResponse::Error {
                                code: "invalid_setup_code".to_string(),
                                message: err.to_string(),
                            };
                        }
                    }
                } else if let Some(url) = gateway_url {
                    match validate_gateway_url(&url) {
                        Ok(valid) => {
                            let clean_tok = token
                                .map(|t| t.trim().to_string())
                                .filter(|t| !t.is_empty());
                            let clean_pin = match tls_fingerprint {
                                Some(ref fp) if !fp.trim().is_empty() => {
                                    match normalize_tls_fingerprint(fp) {
                                        Ok(norm) => Some(norm),
                                        Err(err) => {
                                            return IpcResponse::Error {
                                                code: "invalid_tls_fingerprint".to_string(),
                                                message: err.to_string(),
                                            };
                                        }
                                    }
                                }
                                _ => None,
                            };
                            (valid, None, clean_tok, clean_pin)
                        }
                        Err(err) => {
                            return IpcResponse::Error {
                                code: "invalid_gateway_url".to_string(),
                                message: err.to_string(),
                            };
                        }
                    }
                } else {
                    return IpcResponse::Error {
                        code: "missing_pairing_target".to_string(),
                        message: "provide either setup_code or gateway_url".to_string(),
                    };
                };

            let mut guard = state.lock().await;
            let url_changed = guard.credentials.gateway_url.as_deref() != Some(&resolved_url);
            if url_changed || bootstrap_token.is_some() {
                // Clear any previous gateway's deviceToken when switching targets or re-bootstrapping.
                guard.credentials.grant = None;
                if url_changed {
                    guard.credentials.operator_device_token = None;
                }
            }
            guard.config.gateway_url = Some(resolved_url.clone());
            guard.credentials.gateway_url = Some(resolved_url.clone());

            // CVE-2026-26327: never silently overwrite an existing stored TLS pin from an mDNS hint
            // when re-connecting to the same Gateway URL.
            let effective_pin =
                if from_mdns && !url_changed && guard.credentials.tls_fingerprint.is_some() {
                    guard.credentials.tls_fingerprint.clone()
                } else {
                    guard.credentials.tls_fingerprint = requested_pin.clone();
                    requested_pin
                };

            // Keep the active Gateway profile synchronized with the active pairing target.
            if let Some(existing_idx) = guard
                .config
                .profiles
                .iter()
                .position(|p| p.gateway_url == resolved_url)
            {
                guard.config.active_profile = existing_idx;
                let prof = &mut guard.config.profiles[existing_idx];
                prof.tls_fingerprint = effective_pin.clone();
                if shared_token.is_some() {
                    prof.token = shared_token.clone();
                }
                if url_changed || bootstrap_token.is_some() {
                    prof.grant = None;
                }
            } else if guard.config.profiles.len() < MAX_GATEWAY_PROFILES {
                let new_idx = guard.config.profiles.len();
                guard.config.profiles.push(GatewayProfile {
                    name: derive_profile_name_from_url(&resolved_url),
                    gateway_url: resolved_url.clone(),
                    token: shared_token.clone(),
                    tls_fingerprint: effective_pin.clone(),
                    grant: None,
                    operator_device_token: None,
                });
                guard.config.active_profile = new_idx;
            } else {
                let idx = guard
                    .config
                    .active_profile
                    .min(guard.config.profiles.len() - 1);
                guard.config.profiles[idx] = GatewayProfile {
                    name: derive_profile_name_from_url(&resolved_url),
                    gateway_url: resolved_url.clone(),
                    token: shared_token.clone(),
                    tls_fingerprint: effective_pin.clone(),
                    grant: None,
                    operator_device_token: None,
                };
            }

            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            if let Err(err) = guard.credentials.save_atomic(&guard.credentials_path) {
                return IpcResponse::Error {
                    code: "credentials_save_failed".to_string(),
                    message: err.to_string(),
                };
            }

            guard.send_gateway_cmd(GatewayCommand::StartPairing {
                gateway_url: resolved_url.clone(),
                bootstrap_token,
                shared_token: shared_token.clone(),
                tls_fingerprint: effective_pin.clone(),
            });
            guard.send_operator_cmd(OperatorCommand::SyncTarget {
                gateway_url: resolved_url.clone(),
                tls_fingerprint: effective_pin,
                shared_token,
            });

            IpcResponse::Ok {
                message: Some(format!("pairing initiated for {resolved_url}")),
            }
        }
        IpcRequest::Disconnect { forget } => {
            let mut guard = state.lock().await;
            guard.set_connection(
                ConnectionState::Disconnected,
                Some(if forget {
                    "disconnected and forgot pairing".to_string()
                } else {
                    "disconnected".to_string()
                }),
            );
            if forget {
                guard.config.gateway_url = None;
                guard.credentials.gateway_url = None;
                guard.credentials.tls_fingerprint = None;
                guard.credentials.grant = None;
                guard.credentials.operator_device_token = None;
                if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                    return IpcResponse::Error {
                        code: "config_save_failed".to_string(),
                        message: err.to_string(),
                    };
                }
                if let Err(err) = guard.credentials.save_atomic(&guard.credentials_path) {
                    return IpcResponse::Error {
                        code: "credentials_save_failed".to_string(),
                        message: err.to_string(),
                    };
                }
            }
            guard.send_gateway_cmd(GatewayCommand::Disconnect { forget });
            guard.send_operator_cmd(OperatorCommand::Disconnect);
            IpcResponse::Ok {
                message: Some(if forget {
                    "disconnected and cleared saved credentials".to_string()
                } else {
                    "disconnected".to_string()
                }),
            }
        }
        IpcRequest::ListNotifications => {
            let guard = state.lock().await;
            IpcResponse::Notifications {
                notifications: guard.notifications.list(),
                unread_count: guard.notifications.unread_count(),
            }
        }
        IpcRequest::MarkNotificationRead { id } => {
            let mut guard = state.lock().await;
            if guard.notifications.mark_read(id) {
                let _ = guard.notifications.save_atomic(&guard.notifications_path);
            }
            IpcResponse::Notifications {
                notifications: guard.notifications.list(),
                unread_count: guard.notifications.unread_count(),
            }
        }
        IpcRequest::ClearNotifications => {
            let mut guard = state.lock().await;
            guard.notifications.clear();
            let _ = guard.notifications.save_atomic(&guard.notifications_path);
            IpcResponse::Notifications {
                notifications: Vec::new(),
                unread_count: 0,
            }
        }
        IpcRequest::ProbeExpansion => {
            let mgr = state.lock().await.expansion_manager();
            let cap = mgr.probe_expansion_caps().await;
            state.lock().await.set_expansion_cap(cap.clone());
            IpcResponse::ExpansionProbe { expansion_cap: cap }
        }
        IpcRequest::ListProfiles => {
            let guard = state.lock().await;
            IpcResponse::Profiles {
                profiles: guard.profile_summaries(),
                active_profile: guard.config.active_profile,
            }
        }
        IpcRequest::SwitchProfile { index } => {
            let mut guard = state.lock().await;
            let Some(profile) = guard.config.profiles.get(index).cloned() else {
                return IpcResponse::Error {
                    code: "profile_not_found".to_string(),
                    message: format!("profile index {index} does not exist"),
                };
            };
            guard.config.active_profile = index;
            guard.config.gateway_url = Some(profile.gateway_url.clone());
            guard.credentials.gateway_url = Some(profile.gateway_url.clone());
            guard.credentials.tls_fingerprint = profile.tls_fingerprint.clone();
            guard.credentials.grant = profile.grant.clone();
            guard.credentials.operator_device_token = profile.operator_device_token.clone();

            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            if let Err(err) = guard.credentials.save_atomic(&guard.credentials_path) {
                return IpcResponse::Error {
                    code: "credentials_save_failed".to_string(),
                    message: err.to_string(),
                };
            }

            guard.send_gateway_cmd(GatewayCommand::StartPairing {
                gateway_url: profile.gateway_url.clone(),
                bootstrap_token: None,
                shared_token: profile.token.clone(),
                tls_fingerprint: profile.tls_fingerprint.clone(),
            });
            guard.send_operator_cmd(OperatorCommand::SyncTarget {
                gateway_url: profile.gateway_url,
                tls_fingerprint: profile.tls_fingerprint,
                shared_token: profile.token,
            });
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::SaveProfile {
            name,
            gateway_url,
            token,
            tls_fingerprint,
        } => {
            let mut guard = state.lock().await;
            let target_url = if let Some(url) = gateway_url {
                match validate_gateway_url(&url) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return IpcResponse::Error {
                            code: "invalid_gateway_url".to_string(),
                            message: err.to_string(),
                        };
                    }
                }
            } else if let Some(current) = guard.saved_gateway_url() {
                current
            } else {
                return IpcResponse::Error {
                    code: "missing_gateway_url".to_string(),
                    message: "no active Gateway URL to save".to_string(),
                };
            };

            let clean_pin = match tls_fingerprint {
                Some(ref fp) if !fp.trim().is_empty() => match normalize_tls_fingerprint(fp) {
                    Ok(norm) => Some(norm),
                    Err(err) => {
                        return IpcResponse::Error {
                            code: "invalid_tls_fingerprint".to_string(),
                            message: err.to_string(),
                        };
                    }
                },
                _ => {
                    if guard.credentials.gateway_url.as_deref() == Some(target_url.as_str()) {
                        guard.credentials.tls_fingerprint.clone()
                    } else {
                        None
                    }
                }
            };
            let inherited_grant =
                if guard.credentials.gateway_url.as_deref() == Some(target_url.as_str()) {
                    guard.credentials.grant.clone()
                } else {
                    None
                };
            let prof_name = name
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| derive_profile_name_from_url(&target_url));
            let clean_tok = token
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());

            if let Some(existing) = guard
                .config
                .profiles
                .iter_mut()
                .find(|p| p.gateway_url == target_url)
            {
                existing.name = prof_name;
                if clean_tok.is_some() {
                    existing.token = clean_tok;
                }
                if clean_pin.is_some() {
                    existing.tls_fingerprint = clean_pin;
                }
                if inherited_grant.is_some() {
                    existing.grant = inherited_grant;
                }
            } else {
                if guard.config.profiles.len() >= MAX_GATEWAY_PROFILES {
                    return IpcResponse::Error {
                        code: "profiles_full".to_string(),
                        message: format!(
                            "maximum of {MAX_GATEWAY_PROFILES} saved profiles reached; delete one first"
                        ),
                    };
                }
                guard.config.profiles.push(GatewayProfile {
                    name: prof_name,
                    gateway_url: target_url,
                    token: clean_tok,
                    tls_fingerprint: clean_pin,
                    grant: inherited_grant,
                    operator_device_token: None,
                });
            }

            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            IpcResponse::Profiles {
                profiles: guard.profile_summaries(),
                active_profile: guard.config.active_profile,
            }
        }
        IpcRequest::DeleteProfile { index } => {
            let mut guard = state.lock().await;
            if index >= guard.config.profiles.len() {
                return IpcResponse::Error {
                    code: "profile_not_found".to_string(),
                    message: format!("profile index {index} does not exist"),
                };
            }
            guard.config.profiles.remove(index);
            if guard.config.profiles.is_empty() {
                guard.config.active_profile = 0;
            } else if guard.config.active_profile >= guard.config.profiles.len() {
                guard.config.active_profile = guard.config.profiles.len() - 1;
            } else if index < guard.config.active_profile {
                guard.config.active_profile -= 1;
            }
            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            IpcResponse::Profiles {
                profiles: guard.profile_summaries(),
                active_profile: guard.config.active_profile,
            }
        }
        IpcRequest::ReadSensors { include } => {
            let flags = match resolve_include_flags(include.as_deref()) {
                Ok(f) => f,
                Err(msg) => {
                    return IpcResponse::Error {
                        code: "invalid_params".to_string(),
                        message: msg,
                    };
                }
            };
            let mgr = state.lock().await.sensor_manager();
            let (payload, refreshed_grove) = mgr.read_sensors(flags).await;
            if let Some(info) = refreshed_grove {
                state.lock().await.set_grove_sensor(info);
            }
            match serde_json::to_value(&payload) {
                Ok(val) => IpcResponse::Sensors { payload: val },
                Err(err) => IpcResponse::Error {
                    code: "serialize_failed".to_string(),
                    message: err.to_string(),
                },
            }
        }
        IpcRequest::SendPrompt { message } => {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                return IpcResponse::Error {
                    code: "invalid_prompt".to_string(),
                    message: "prompt message cannot be empty".to_string(),
                };
            }
            if trimmed.chars().count() > MAX_PROMPT_CHARS {
                return IpcResponse::Error {
                    code: "prompt_too_long".to_string(),
                    message: format!("prompt message exceeds {MAX_PROMPT_CHARS} characters"),
                };
            }

            let (op_tx, session_key) = {
                let guard = state.lock().await;
                match guard.operator_state() {
                    OperatorState::AwaitingApproval => {
                        return IpcResponse::Error {
                            code: "operator_awaiting_approval".to_string(),
                            message: "Operator companion awaiting approval — run: openclaw devices approve"
                                .to_string(),
                        };
                    }
                    OperatorState::Connected => {}
                    _ => {
                        return IpcResponse::Error {
                            code: "operator_disconnected".to_string(),
                            message: "Operator companion disconnected".to_string(),
                        };
                    }
                }
                let Some(tx) = guard.operator_tx() else {
                    return IpcResponse::Error {
                        code: "operator_disconnected".to_string(),
                        message: "Operator companion loop is not running".to_string(),
                    };
                };
                (tx, guard.effective_operator_session_key())
            };

            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            if op_tx
                .send(OperatorCommand::SendPrompt {
                    session_key: session_key.clone(),
                    message: trimmed.to_string(),
                    origin: PromptOrigin::Typed,
                    ack_tx,
                })
                .await
                .is_err()
            {
                return IpcResponse::Error {
                    code: "operator_disconnected".to_string(),
                    message: "Operator companion loop is unavailable".to_string(),
                };
            }

            match tokio::time::timeout(Duration::from_secs(10), ack_rx).await {
                Ok(Ok(Ok(id))) => IpcResponse::PromptSent { id, session_key },
                Ok(Ok(Err(reason))) => IpcResponse::Error {
                    code: "prompt_rejected".to_string(),
                    message: reason,
                },
                Ok(Err(_)) => IpcResponse::Error {
                    code: "operator_disconnected".to_string(),
                    message: "Operator companion disconnected before acknowledging prompt"
                        .to_string(),
                },
                Err(_) => IpcResponse::Error {
                    code: "timeout".to_string(),
                    message: "timed out waiting for Gateway chat.send ack".to_string(),
                },
            }
        }
        IpcRequest::PttStart => {
            let mut guard = state.lock().await;
            guard.cancel_active_tts();

            if guard.ptt_capture.is_some() {
                return IpcResponse::Status(Box::new(guard.status_snapshot()));
            }
            if !guard.config.audio_mic_enabled {
                let msg = "Enable Mic in 3:Caps first".to_string();
                guard.voice_error = Some(msg.clone());
                return IpcResponse::Error {
                    code: "mic_disabled".to_string(),
                    message: msg,
                };
            }
            if !guard.config.voice.is_stt_configured() {
                let msg = "Configure voice.stt_url first".to_string();
                guard.voice_error = Some(msg.clone());
                return IpcResponse::Error {
                    code: "stt_not_configured".to_string(),
                    message: msg,
                };
            }
            match guard.operator_state() {
                OperatorState::Connected => {}
                OperatorState::AwaitingApproval => {
                    let msg = "Approve operator on GW".to_string();
                    guard.voice_error = Some(msg.clone());
                    return IpcResponse::Error {
                        code: "operator_awaiting_approval".to_string(),
                        message: msg,
                    };
                }
                _ => {
                    let msg = "Operator companion disconnected".to_string();
                    guard.voice_error = Some(msg.clone());
                    return IpcResponse::Error {
                        code: "operator_disconnected".to_string(),
                        message: msg,
                    };
                }
            }

            let device = guard.config.audio_device.clone();
            let pw_dir = guard.config.voice.pipewire_runtime_dir.clone();
            let max_secs = guard.config.voice.effective_ptt_max_secs();
            match guard.audio.try_start_ptt(&device, &pw_dir, max_secs) {
                Ok(handle) => {
                    guard.ptt_capture = Some(handle);
                    guard.voice_state = VoiceState::Recording;
                    guard.voice_error = None;
                    let snapshot = guard.status_snapshot();
                    drop(guard);

                    // Watchdog auto-stops recording and proceeds to transcription if max_secs elapses.
                    let watchdog_state = Arc::clone(state);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(u64::from(max_secs))).await;
                        let still_finished = watchdog_state
                            .lock()
                            .await
                            .ptt_capture
                            .as_ref()
                            .is_some_and(|h| h.is_finished());
                        if still_finished {
                            finish_ptt_and_dispatch(watchdog_state).await;
                        }
                    });

                    IpcResponse::Status(Box::new(snapshot))
                }
                Err(err) => {
                    let msg = err.message().to_string();
                    guard.voice_error = Some(msg.clone());
                    IpcResponse::Error {
                        code: err.code().to_string(),
                        message: msg,
                    }
                }
            }
        }
        IpcRequest::PttCancel => {
            let handle = {
                let mut guard = state.lock().await;
                guard.voice_state = VoiceState::Idle;
                guard.voice_error = None;
                guard.ptt_capture.take()
            };
            if let Some(h) = handle {
                h.cancel().await;
            }
            let guard = state.lock().await;
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::PttStop => {
            finish_ptt_and_dispatch(Arc::clone(state)).await;
            let guard = state.lock().await;
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::TtsStop => {
            let mut guard = state.lock().await;
            guard.cancel_active_tts();
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::SetTtsForTypedPrompts { enabled } => {
            let mut guard = state.lock().await;
            let prev = guard.config.voice.tts_for_typed_prompts;
            guard.config.voice.tts_for_typed_prompts = enabled;
            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                guard.config.voice.tts_for_typed_prompts = prev;
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            IpcResponse::Status(Box::new(guard.status_snapshot()))
        }
        IpcRequest::SpeakText { text } => {
            let clean = sanitize_text_for_tts(&text);
            if clean.is_empty() {
                return IpcResponse::Error {
                    code: "invalid_text".to_string(),
                    message: "text to speak cannot be empty".to_string(),
                };
            }
            {
                let guard = state.lock().await;
                if !guard.config.audio_speaker_enabled {
                    return IpcResponse::Error {
                        code: "speaker_disabled".to_string(),
                        message: "Speaker (audio.play) is disabled in 3:Caps".to_string(),
                    };
                }
            }
            match run_tts_synthesis_and_playback(Arc::clone(state), clean, false).await {
                Ok(duration_ms) => IpcResponse::Ok {
                    message: Some(format!("spoke {duration_ms} ms")),
                },
                Err(err) => IpcResponse::Error {
                    code: "tts_failed".to_string(),
                    message: err,
                },
            }
        }
    }
}

/// Finalize an active PTT recording: enforce the `< 350 ms` short-tap guard, optionally play a
/// subtle end-tick, transcribe via STT asynchronously, and dispatch via `chat.send` (`PromptOrigin::Voice`).
async fn finish_ptt_and_dispatch(state: Arc<Mutex<DaemonState>>) {
    let (handle, trim_start_ms, trim_end_ms) = {
        let mut guard = state.lock().await;
        let trim_start = guard.config.voice.effective_ptt_trim_start_ms();
        let trim_end = guard.config.voice.effective_ptt_trim_end_ms();
        (guard.ptt_capture.take(), trim_start, trim_end)
    };
    let Some(handle) = handle else {
        return;
    };

    let (wav_bytes, elapsed_ms, report) = match handle.stop(trim_start_ms, trim_end_ms).await {
        Ok(triple) => triple,
        Err(err) => {
            let mut guard = state.lock().await;
            guard.voice_state = VoiceState::Idle;
            guard.voice_error = Some(err.message().to_string());
            return;
        }
    };

    if elapsed_ms < PTT_MIN_DURATION_MS {
        let mut guard = state.lock().await;
        guard.voice_state = VoiceState::Idle;
        guard.voice_error = Some("Hold Space to talk".to_string());
        return;
    }

    let (voice_cfg, audio_device, audio_engine, play_end_tick, op_tx, session_key) = {
        let mut guard = state.lock().await;
        guard.voice_state = VoiceState::Transcribing;
        guard.voice_error = None;
        let cfg = guard.config();
        (
            cfg.voice.clone(),
            cfg.audio_device.clone(),
            guard.audio_engine(),
            cfg.audio_speaker_enabled && cfg.notify_chime_enabled,
            guard.operator_tx(),
            guard.effective_operator_session_key(),
        )
    };

    tokio::spawn(async move {
        if play_end_tick {
            let _ = audio_engine
                .try_play_end_tick_nonblocking(&audio_device, &voice_cfg.pipewire_runtime_dir)
                .await;
        }

        let stt_started = Instant::now();
        let transcript = match transcribe_wav(&voice_cfg, &wav_bytes).await {
            Ok(t) => t,
            Err(err) => {
                let stt_ms = stt_started.elapsed().as_millis();
                eprintln!(
                    "ptt: backend={} ch={} raw_ms={elapsed_ms} trim_start={} trim_end={} rms_ref={:.1} peak_before={} peak_after={} gain={:.1}x stt_ms={stt_ms} transcript_chars=0",
                    report.backend,
                    report.channel,
                    report.trimmed_start_samples,
                    report.trimmed_end_samples,
                    report.rms_ref,
                    report.peak_before,
                    report.peak_after,
                    report.gain
                );
                eprintln!("clawzero-daemon: STT transcription failed: {err}");
                let mut guard = state.lock().await;
                guard.voice_state = VoiceState::Idle;
                guard.voice_error = Some(truncate_voice_err(&err));
                return;
            }
        };
        let stt_ms = stt_started.elapsed().as_millis();
        let trimmed = transcript.trim();
        eprintln!(
            "ptt: backend={} ch={} raw_ms={elapsed_ms} trim_start={} trim_end={} rms_ref={:.1} peak_before={} peak_after={} gain={:.1}x stt_ms={stt_ms} transcript_chars={}",
            report.backend,
            report.channel,
            report.trimmed_start_samples,
            report.trimmed_end_samples,
            report.rms_ref,
            report.peak_before,
            report.peak_after,
            report.gain,
            trimmed.chars().count()
        );
        if trimmed.is_empty() {
            let mut guard = state.lock().await;
            guard.voice_state = VoiceState::Idle;
            guard.voice_error = Some("No speech detected".to_string());
            return;
        }

        {
            let mut guard = state.lock().await;
            guard.voice_state = VoiceState::Idle;
            guard.voice_error = None;
        }

        let Some(tx) = op_tx else {
            let mut guard = state.lock().await;
            guard.voice_error = Some("Operator companion disconnected".to_string());
            return;
        };

        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        if tx
            .send(OperatorCommand::SendPrompt {
                session_key,
                message: trimmed.to_string(),
                origin: PromptOrigin::Voice,
                ack_tx,
            })
            .await
            .is_err()
        {
            let mut guard = state.lock().await;
            guard.voice_error = Some("Operator companion disconnected".to_string());
            return;
        }

        match tokio::time::timeout(Duration::from_secs(10), ack_rx).await {
            Ok(Ok(Ok(_))) => {}
            Ok(Ok(Err(reason))) => {
                let mut guard = state.lock().await;
                guard.voice_error = Some(truncate_voice_err(&reason));
            }
            _ => {
                let mut guard = state.lock().await;
                guard.voice_error = Some("Failed sending voice prompt".to_string());
            }
        }
    });
}

/// Spawn asynchronous TTS synthesis + interruptible playback so the operator WS loop never blocks.
pub fn spawn_tts_playback(
    state: Arc<Mutex<DaemonState>>,
    raw_text: String,
    fallback_chime_on_error: bool,
) {
    let clean = sanitize_text_for_tts(&raw_text);
    if clean.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let _ = run_tts_synthesis_and_playback(state, clean, fallback_chime_on_error).await;
    });
}

async fn run_tts_synthesis_and_playback(
    state: Arc<Mutex<DaemonState>>,
    clean_text: String,
    fallback_chime_on_error: bool,
) -> Result<u64, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let (voice_cfg, audio_device, audio_engine, op_tx, speaker_on, chime_on) = {
        let mut guard = state.lock().await;
        guard.cancel_active_tts();
        guard.tts_cancel = Some(Arc::clone(&cancel));
        guard.voice_state = VoiceState::Speaking;
        guard.voice_error = None;
        let cfg = guard.config();
        (
            cfg.voice.clone(),
            cfg.audio_device.clone(),
            guard.audio_engine(),
            guard.operator_tx(),
            cfg.audio_speaker_enabled,
            cfg.notify_chime_enabled,
        )
    };

    let synth_result: Result<Vec<u8>, String> = if voice_cfg
        .tts_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        synthesize_direct_wav(&voice_cfg, &clean_text).await
    } else if let Some(tx) = op_tx {
        let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
        if tx
            .send(OperatorCommand::SpeakTts {
                text: clean_text,
                resp_tx,
            })
            .await
            .is_err()
        {
            Err("Operator companion disconnected".to_string())
        } else {
            match tokio::time::timeout(VOICE_HTTP_TIMEOUT, resp_rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err("Operator closed before tts.speak replied".to_string()),
                Err(_) => Err("tts.speak timed out".to_string()),
            }
        }
    } else {
        Err("Operator companion disconnected".to_string())
    };

    let lead_in_ms = voice_cfg.effective_tts_lead_in_ms();
    let play_result = match synth_result {
        Ok(wav_bytes) => {
            if cancel.load(Ordering::Relaxed) {
                Ok(0)
            } else {
                play_tts_wav_interruptible(
                    &audio_engine,
                    &audio_device,
                    &voice_cfg.pipewire_runtime_dir,
                    &wav_bytes,
                    lead_in_ms,
                    Arc::clone(&cancel),
                )
                .await
            }
        }
        Err(err) => Err(err),
    };

    {
        let mut guard = state.lock().await;
        if guard
            .tts_cancel
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &cancel))
        {
            guard.tts_cancel = None;
            if guard.voice_state == VoiceState::Speaking {
                guard.voice_state = VoiceState::Idle;
            }
        }
        if let Err(ref err) = play_result {
            if !cancel.load(Ordering::Relaxed) {
                eprintln!("clawzero-daemon: TTS playback failed: {err}");
                guard.voice_error = Some(truncate_voice_err(err));
            }
        }
    }

    if play_result.is_err()
        && !cancel.load(Ordering::Relaxed)
        && fallback_chime_on_error
        && speaker_on
        && chime_on
    {
        let _ = audio_engine
            .try_play_chime_nonblocking(
                &audio_device,
                &voice_cfg.pipewire_runtime_dir,
                BuiltInTone::Chime,
            )
            .await;
    }

    play_result
}

fn truncate_voice_err(msg: &str) -> String {
    let trimmed = msg.trim();
    if trimmed.chars().count() <= 48 {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(45).collect();
        out.push_str("...");
        out
    }
}

/// Async JSON-lines IPC server.
///
/// Uses a Unix domain socket (`0660`) on Linux and a loopback TCP socket on non-Linux hosts.
pub struct IpcServer {
    #[cfg(target_os = "linux")]
    listener: tokio::net::UnixListener,
    #[cfg(target_os = "linux")]
    socket_path: PathBuf,
    #[cfg(not(target_os = "linux"))]
    listener: tokio::net::TcpListener,
    #[cfg(not(target_os = "linux"))]
    bound_addr: String,
    state: Arc<Mutex<DaemonState>>,
}

impl IpcServer {
    /// Bind the IPC server to `endpoint`.
    pub async fn bind(
        endpoint: &IpcEndpoint,
        state: Arc<Mutex<DaemonState>>,
    ) -> Result<Self, ClawZeroError> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;

            let IpcEndpoint::Unix(ref path) = endpoint;
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(ClawZeroError::Io(err)),
            }

            let listener = tokio::net::UnixListener::bind(path).map_err(|e| {
                ClawZeroError::Ipc(format!("failed to bind {}: {e}", path.display()))
            })?;

            // Allow group members (video) to connect immediately after installation.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;

            Ok(Self {
                listener,
                socket_path: path.clone(),
                state,
            })
        }

        #[cfg(not(target_os = "linux"))]
        {
            let IpcEndpoint::Tcp(ref addr) = endpoint;
            let listener = tokio::net::TcpListener::bind(addr)
                .await
                .map_err(|e| ClawZeroError::Ipc(format!("failed to bind {addr}: {e}")))?;
            let bound_addr = listener.local_addr()?.to_string();
            Ok(Self {
                listener,
                bound_addr,
                state,
            })
        }
    }

    /// Return the actual bound [`IpcEndpoint`] (useful when binding ephemeral ports in tests).
    pub fn bound_endpoint(&self) -> IpcEndpoint {
        #[cfg(target_os = "linux")]
        {
            IpcEndpoint::Unix(self.socket_path.clone())
        }
        #[cfg(not(target_os = "linux"))]
        {
            IpcEndpoint::Tcp(self.bound_addr.clone())
        }
    }

    /// Serve IPC connections until `shutdown` transitions to `true`.
    pub async fn serve(self, mut shutdown: watch::Receiver<bool>) -> Result<(), ClawZeroError> {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let state = Arc::clone(&self.state);
                            tokio::spawn(async move {
                                let _ = handle_connection(stream, state).await;
                            });
                        }
                        Err(err) => {
                            eprintln!("clawzero-daemon: IPC accept error: {err}");
                        }
                    }
                }
            }
        }

        self.cleanup();
        Ok(())
    }

    fn cleanup(&self) {
        #[cfg(target_os = "linux")]
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for IpcServer {
    fn drop(&mut self) {
        self.cleanup();
    }
}

async fn handle_connection<S>(
    stream: S,
    state: Arc<Mutex<DaemonState>>,
) -> Result<(), ClawZeroError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();

    loop {
        let read_res = read_bounded_line(&mut reader, &mut line, MAX_IPC_LINE_BYTES).await;
        let response = match read_res {
            Ok(0) => break,
            Ok(_) => match std::str::from_utf8(&line) {
                Ok(text) => match serde_json::from_str::<IpcRequest>(text.trim_end()) {
                    Ok(req) => handle_request(&state, req).await,
                    Err(err) => IpcResponse::Error {
                        code: "invalid_request".to_string(),
                        message: format!("malformed JSON request: {err}"),
                    },
                },
                Err(err) => IpcResponse::Error {
                    code: "invalid_utf8".to_string(),
                    message: format!("invalid UTF-8: {err}"),
                },
            },
            Err(err) => {
                let resp = IpcResponse::Error {
                    code: "frame_too_large".to_string(),
                    message: err.to_string(),
                };
                write_response(reader.get_mut(), &resp).await?;
                break;
            }
        };

        write_response(reader.get_mut(), &response).await?;
    }

    Ok(())
}

async fn write_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    resp: &IpcResponse,
) -> Result<(), ClawZeroError> {
    let mut encoded = serde_json::to_string(resp)
        .map_err(|e| ClawZeroError::Ipc(format!("failed to encode response: {e}")))?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

/// Wait for `SIGINT` or `SIGTERM` (on Unix) to trigger graceful daemon shutdown.
pub async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cve_2026_26327_mdns_cannot_overwrite_stored_tls_pin() {
        let dir = std::env::temp_dir().join(format!("clawzero-pin-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let cfg_path = dir.join("config.json");
        let cred_path = dir.join("credentials.json");

        let original_pin = "1111111111111111111111111111111111111111111111111111111111111111";
        let spoofed_pin = "2222222222222222222222222222222222222222222222222222222222222222";

        let state = Arc::new(Mutex::new(
            DaemonState::load(cfg_path, cred_path.clone()).expect("load state"),
        ));

        // First pair sets the legitimate TLS pin.
        let res1 = handle_request(
            &state,
            IpcRequest::StartPairing {
                setup_code: None,
                gateway_url: Some("wss://192.168.1.50:18789".to_string()),
                token: None,
                tls_fingerprint: Some(original_pin.to_string()),
                from_mdns: false,
            },
        )
        .await;
        assert!(matches!(res1, IpcResponse::Ok { .. }));
        assert_eq!(
            state.lock().await.credentials().tls_fingerprint.as_deref(),
            Some(original_pin)
        );

        // Subsequent mDNS-sourced pairing for the same URL with a different TXT fingerprint
        // MUST NOT overwrite the stored TLS pin.
        let res2 = handle_request(
            &state,
            IpcRequest::StartPairing {
                setup_code: None,
                gateway_url: Some("wss://192.168.1.50:18789".to_string()),
                token: None,
                tls_fingerprint: Some(spoofed_pin.to_string()),
                from_mdns: true,
            },
        )
        .await;
        assert!(matches!(res2, IpcResponse::Ok { .. }));
        assert_eq!(
            state.lock().await.credentials().tls_fingerprint.as_deref(),
            Some(original_pin),
            "mDNS TXT gatewayTlsSha256 must never silently overwrite an existing stored TLS pin"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
