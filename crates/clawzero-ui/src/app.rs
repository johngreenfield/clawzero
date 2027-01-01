use clawzero_common::config::{
    next_camera_quality_preset, next_camera_rotation_preset, CameraResolution,
    DEFAULT_CAMERA_QUALITY, DEFAULT_CAMERA_ROTATION,
};
use clawzero_common::ipc::{
    Capability, DiscoveredGateway, NodeStatus, NotificationEntry, VoiceState,
};
use clawzero_common::transport::{
    decode_pairing_setup_code, validate_gateway_url, PairingSetupPayload,
};

/// Number of capability/setting rows visible at once in the scrollable 3:Caps view.
pub const CAPS_VISIBLE_ROWS: usize = 4;

/// Number of notification rows visible at once in the 4:Msgs list view.
pub const MSGS_VISIBLE_ROWS: usize = 5;

/// Number of body text lines visible at once in the 4:Msgs detail view (`FONT_5X8`).
pub const DETAIL_BODY_VISIBLE_LINES: usize = 8;

/// Maximum character columns per wrapped line in the 4:Msgs detail view (`FONT_5X8` on 304px).
pub const DETAIL_BODY_MAX_COLS: usize = 58;

/// The 4 primary screens of the 320x170 ClawZero Launcher UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Status,
    Connect,
    Capabilities,
    Messages,
}

impl Screen {
    pub fn next(self) -> Self {
        match self {
            Self::Status => Self::Connect,
            Self::Connect => Self::Capabilities,
            Self::Capabilities => Self::Messages,
            Self::Messages => Self::Status,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Status => Self::Messages,
            Self::Connect => Self::Status,
            Self::Capabilities => Self::Connect,
            Self::Messages => Self::Capabilities,
        }
    }
}

/// Platform-agnostic keyboard / navigation events delivered by either `sim` or `device`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEvent {
    TabNext,
    TabPrev,
    Up,
    Down,
    Select,
    Back,
    Char(char),
    Backspace,
    SpacePress,
    #[allow(dead_code)]
    SpaceRepeat,
    #[allow(dead_code)]
    SpaceRelease,
}

/// Side-effect requested by the pure UI state machine for the async loop to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    None,
    StartQrScan,
    DiscoverMdns,
    StartPairing {
        gateway_url: String,
    },
    StartPairingSetupCode {
        setup_code: String,
    },
    StartPairingMdns {
        gateway_url: String,
        token: Option<String>,
        tls_fingerprint: Option<String>,
    },
    Disconnect {
        forget: bool,
    },
    SetCapability {
        capability: Capability,
        enabled: bool,
    },
    SetCameraSettings {
        resolution: Option<CameraResolution>,
        quality: Option<u8>,
        rotation: Option<u16>,
    },
    RefreshNotifications,
    MarkNotificationRead {
        id: u64,
    },
    ClearNotifications,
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
    ProbeExpansion,
    ProbeGrove,
    SwitchProfile {
        index: usize,
    },
    SaveCurrentProfile,
    Quit,
}

/// Active modal overlay on the Connect screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectModal {
    None,
    ManualUrl {
        buffer: String,
        error: Option<String>,
    },
    QrPaste {
        buffer: String,
        error: Option<String>,
    },
    ConfirmQr {
        setup_code: String,
        url: String,
        has_tls_pin: bool,
    },
    MdnsDiscover {
        scanning: bool,
        gateways: Vec<DiscoveredGateway>,
        selected: usize,
        error: Option<String>,
    },
    ConfirmMdns {
        gateway: DiscoveredGateway,
        token_buffer: String,
    },
    ConfirmDisconnect {
        /// `false` = Disconnect only, `true` = Forget & Unpair.
        forget_selected: bool,
    },
    PromptCompose {
        buffer: String,
        error: Option<String>,
    },
}

/// Connect screen menu items.
pub const CONNECT_MENU_ITEMS: &[&str] = &[
    "Scan QR (openclaw qr)",
    "Discover LAN (mDNS)",
    "Manual URL Entry",
    "Switch / Save Profile",
    "Disconnect / Unpair",
];

/// Capabilities & settings screen rows (scrollable).
pub const CAPS_MENU_ITEMS: &[&str] = &[
    "Telemetry (info/status)",
    "Camera (camera.snap)",
    "Cam Res",
    "Cam Qual",
    "Cam Rot",
    "Mic (audio.record)",
    "Spkr (audio.play)",
    "Notify Chime",
    "Loc (location.get)",
    "Probe Exp Cap",
    "Sens (sensors.read)",
    "Probe Grove",
    "Speak typed",
];

const MAX_URL_INPUT_LEN: usize = 128;
const MAX_QR_PASTE_LEN: usize = 1024;
const MAX_TOKEN_INPUT_LEN: usize = 128;
pub const MAX_PROMPT_INPUT_LEN: usize = 240;

/// Pure UI state machine shared across both desktop simulator and Cardputer Zero framebuffer.
#[derive(Debug, Clone)]
pub struct AppState {
    pub screen: Screen,
    pub status: Option<NodeStatus>,
    pub daemon_reachable: bool,
    pub daemon_error: Option<String>,
    pub connect_index: usize,
    pub caps_index: usize,
    pub caps_scroll: usize,
    pub notifications: Vec<NotificationEntry>,
    pub msgs_index: usize,
    pub msgs_scroll: usize,
    pub active_message_id: Option<u64>,
    pub detail_scroll: usize,
    pub show_help: bool,
    pub modal: ConnectModal,
    pub toast: Option<String>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            screen: Screen::Status,
            status: None,
            daemon_reachable: true,
            daemon_error: None,
            connect_index: 0,
            caps_index: 0,
            caps_scroll: 0,
            notifications: Vec::new(),
            msgs_index: 0,
            msgs_scroll: 0,
            active_message_id: None,
            detail_scroll: 0,
            show_help: false,
            modal: ConnectModal::None,
            toast: None,
        }
    }

    pub fn apply_status(&mut self, status: NodeStatus) {
        self.status = Some(status);
        self.daemon_reachable = true;
        self.daemon_error = None;
    }

    /// Returns `true` only after an actual IPC request has failed (never while initial fetch is in flight).
    pub fn is_daemon_unreachable(&self) -> bool {
        !self.daemon_reachable && self.daemon_error.is_some()
    }

    pub fn apply_notifications(&mut self, list: Vec<NotificationEntry>) {
        let unread = list.iter().filter(|n| !n.read).count();
        self.notifications = list;
        if self.notifications.is_empty() {
            self.msgs_index = 0;
            self.msgs_scroll = 0;
            self.active_message_id = None;
            self.detail_scroll = 0;
        } else {
            if self.msgs_index >= self.notifications.len() {
                self.msgs_index = self.notifications.len() - 1;
            }
            self.sync_msgs_scroll();
            if let Some(id) = self.active_message_id {
                if !self.notifications.iter().any(|n| n.id == id) {
                    self.active_message_id = None;
                    self.detail_scroll = 0;
                }
            }
        }
        if let Some(ref mut status) = self.status {
            status.unread_notifications = unread;
        }
    }

    pub fn active_message(&self) -> Option<&NotificationEntry> {
        let id = self.active_message_id?;
        self.notifications.iter().find(|n| n.id == id)
    }

    pub fn unread_notifications(&self) -> usize {
        self.status
            .as_ref()
            .map(|s| s.unread_notifications)
            .unwrap_or_else(|| self.notifications.iter().filter(|n| !n.read).count())
    }

    fn sync_caps_scroll(&mut self) {
        if self.caps_index < self.caps_scroll {
            self.caps_scroll = self.caps_index;
        } else if self.caps_index >= self.caps_scroll + CAPS_VISIBLE_ROWS {
            self.caps_scroll = self.caps_index + 1 - CAPS_VISIBLE_ROWS;
        }
    }

    fn sync_msgs_scroll(&mut self) {
        if self.msgs_index < self.msgs_scroll {
            self.msgs_scroll = self.msgs_index;
        } else if self.msgs_index >= self.msgs_scroll + MSGS_VISIBLE_ROWS {
            self.msgs_scroll = self.msgs_index + 1 - MSGS_VISIBLE_ROWS;
        }
    }

    fn max_detail_scroll(&self) -> usize {
        let Some(entry) = self.active_message() else {
            return 0;
        };
        let total = wrap_text(&entry.body, DETAIL_BODY_MAX_COLS).len();
        total.saturating_sub(DETAIL_BODY_VISIBLE_LINES)
    }

    pub fn apply_daemon_error(&mut self, err: String) {
        self.daemon_reachable = false;
        self.daemon_error = Some(err);
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(msg.into());
    }

    /// Open the QR confirmation modal after decoding a valid `openclaw qr` setup code.
    pub fn open_qr_confirmation(&mut self, setup_code: String, payload: &PairingSetupPayload) {
        self.screen = Screen::Connect;
        self.modal = ConnectModal::ConfirmQr {
            setup_code,
            url: payload.url.clone(),
            has_tls_pin: payload.tls_fingerprint.is_some(),
        };
        self.toast = None;
    }

    /// Open the desktop/simulator QR paste modal (testing the same confirmation flow without camera).
    #[cfg(any(feature = "sim", test))]
    pub fn open_qr_paste_modal(&mut self) {
        self.screen = Screen::Connect;
        self.modal = ConnectModal::QrPaste {
            buffer: String::new(),
            error: None,
        };
        self.toast = None;
    }

    /// Populate the mDNS discovery modal with results from the daemon.
    pub fn apply_mdns_results(&mut self, result: Result<Vec<DiscoveredGateway>, String>) {
        if let ConnectModal::MdnsDiscover {
            scanning,
            gateways,
            selected,
            error,
        } = &mut self.modal
        {
            *scanning = false;
            match result {
                Ok(list) => {
                    *gateways = list;
                    *selected = 0;
                    *error = None;
                }
                Err(err) => {
                    gateways.clear();
                    *selected = 0;
                    *error = Some(err);
                }
            }
        }
    }

    /// Returns `true` when a text input modal is focused (so `f`/`x`/`z`/`c` type literal chars).
    pub fn is_text_input_active(&self) -> bool {
        matches!(
            self.modal,
            ConnectModal::ManualUrl { .. }
                | ConnectModal::QrPaste { .. }
                | ConnectModal::ConfirmMdns { .. }
                | ConnectModal::PromptCompose { .. }
        )
    }

    /// Process a single [`UiEvent`] and return the resulting [`UiAction`].
    pub fn handle_event(&mut self, raw_ev: UiEvent) -> UiAction {
        // Keymap cheat-sheet overlay (`H` / `?`), guarded so text input modals type literally.
        if !self.is_text_input_active() {
            if self.show_help {
                if matches!(
                    raw_ev,
                    UiEvent::Back | UiEvent::Select | UiEvent::Char('h' | 'H' | '?')
                ) {
                    self.show_help = false;
                }
                return UiAction::None;
            }
            if matches!(raw_ev, UiEvent::Char('h' | 'H' | '?')) {
                self.show_help = true;
                return UiAction::None;
            }
        }

        // Cardputer Zero no-Fn keyboard ergonomics:
        // When no text input modal is focused, bare F/X/Z/C map to Up/Down/Left/Right.
        let ev = if !self.is_text_input_active() {
            match raw_ev {
                UiEvent::Char('f' | 'F') => UiEvent::Up,
                UiEvent::Char('x' | 'X') => UiEvent::Down,
                UiEvent::Char('z' | 'Z') => UiEvent::TabPrev,
                UiEvent::Char('c' | 'C') => UiEvent::TabNext,
                other => other,
            }
        } else {
            match raw_ev {
                UiEvent::SpacePress | UiEvent::SpaceRepeat => UiEvent::Char(' '),
                UiEvent::SpaceRelease => return UiAction::None,
                other => other,
            }
        };

        if !matches!(self.modal, ConnectModal::None) {
            return self.handle_modal_event(ev);
        }

        let voice_state = self
            .status
            .as_ref()
            .map(|s| s.voice_state)
            .unwrap_or(VoiceState::Idle);

        if self.screen == Screen::Messages && self.active_message_id.is_some() {
            return match ev {
                UiEvent::Back => {
                    if voice_state == VoiceState::Speaking {
                        return UiAction::TtsStop;
                    }
                    self.active_message_id = None;
                    self.detail_scroll = 0;
                    UiAction::None
                }
                UiEvent::Up => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(1);
                    UiAction::None
                }
                UiEvent::Down => {
                    let max_scroll = self.max_detail_scroll();
                    if self.detail_scroll < max_scroll {
                        self.detail_scroll += 1;
                    }
                    UiAction::None
                }
                _ => UiAction::None,
            };
        }

        match ev {
            UiEvent::Back => {
                if self.screen == Screen::Messages && voice_state == VoiceState::Recording {
                    UiAction::PttCancel
                } else if voice_state == VoiceState::Speaking {
                    UiAction::TtsStop
                } else {
                    UiAction::Quit
                }
            }
            UiEvent::SpacePress if self.screen == Screen::Messages => {
                if voice_state == VoiceState::Recording {
                    UiAction::PttStop
                } else {
                    UiAction::PttStart
                }
            }
            UiEvent::SpaceRepeat => UiAction::None,
            UiEvent::SpaceRelease if self.screen == Screen::Messages => {
                if voice_state == VoiceState::Recording {
                    UiAction::PttStop
                } else {
                    UiAction::None
                }
            }
            UiEvent::SpacePress | UiEvent::SpaceRelease => UiAction::None,
            UiEvent::TabNext => {
                self.screen = self.screen.next();
                self.toast = None;
                if self.screen == Screen::Messages {
                    UiAction::RefreshNotifications
                } else {
                    UiAction::None
                }
            }
            UiEvent::TabPrev => {
                self.screen = self.screen.prev();
                self.toast = None;
                if self.screen == Screen::Messages {
                    UiAction::RefreshNotifications
                } else {
                    UiAction::None
                }
            }
            UiEvent::Char('1') => {
                self.screen = Screen::Status;
                self.toast = None;
                UiAction::None
            }
            UiEvent::Char('2') => {
                self.screen = Screen::Connect;
                self.toast = None;
                UiAction::None
            }
            UiEvent::Char('3') => {
                self.screen = Screen::Capabilities;
                self.toast = None;
                UiAction::None
            }
            UiEvent::Char('4') => {
                self.screen = Screen::Messages;
                self.toast = None;
                UiAction::RefreshNotifications
            }
            UiEvent::Up => {
                match self.screen {
                    Screen::Connect => {
                        self.connect_index = if self.connect_index == 0 {
                            CONNECT_MENU_ITEMS.len() - 1
                        } else {
                            self.connect_index - 1
                        };
                    }
                    Screen::Capabilities => {
                        self.caps_index = if self.caps_index == 0 {
                            CAPS_MENU_ITEMS.len() - 1
                        } else {
                            self.caps_index - 1
                        };
                        self.sync_caps_scroll();
                    }
                    Screen::Messages if !self.notifications.is_empty() => {
                        self.msgs_index = if self.msgs_index == 0 {
                            self.notifications.len() - 1
                        } else {
                            self.msgs_index - 1
                        };
                        self.sync_msgs_scroll();
                    }
                    Screen::Status | Screen::Messages => {}
                }
                UiAction::None
            }
            UiEvent::Down => {
                match self.screen {
                    Screen::Connect => {
                        self.connect_index = (self.connect_index + 1) % CONNECT_MENU_ITEMS.len();
                    }
                    Screen::Capabilities => {
                        self.caps_index = (self.caps_index + 1) % CAPS_MENU_ITEMS.len();
                        self.sync_caps_scroll();
                    }
                    Screen::Messages if !self.notifications.is_empty() => {
                        self.msgs_index = (self.msgs_index + 1) % self.notifications.len();
                        self.sync_msgs_scroll();
                    }
                    Screen::Status | Screen::Messages => {}
                }
                UiAction::None
            }
            UiEvent::Select => self.handle_select(),
            UiEvent::Backspace => {
                if self.screen == Screen::Messages && !self.notifications.is_empty() {
                    self.notifications.clear();
                    self.msgs_index = 0;
                    self.msgs_scroll = 0;
                    self.active_message_id = None;
                    self.detail_scroll = 0;
                    if let Some(ref mut status) = self.status {
                        status.unread_notifications = 0;
                    }
                    UiAction::ClearNotifications
                } else {
                    UiAction::None
                }
            }
            UiEvent::Char('p' | 'P') if self.screen == Screen::Messages => {
                self.modal = ConnectModal::PromptCompose {
                    buffer: String::new(),
                    error: None,
                };
                self.toast = None;
                UiAction::None
            }
            UiEvent::Char(_) => UiAction::None,
        }
    }

    fn handle_select(&mut self) -> UiAction {
        match self.screen {
            Screen::Status => UiAction::None,
            Screen::Connect => match self.connect_index {
                0 => {
                    self.toast = None;
                    UiAction::StartQrScan
                }
                1 => {
                    self.modal = ConnectModal::MdnsDiscover {
                        scanning: true,
                        gateways: Vec::new(),
                        selected: 0,
                        error: None,
                    };
                    self.toast = None;
                    UiAction::DiscoverMdns
                }
                2 => {
                    let prefill = self
                        .status
                        .as_ref()
                        .and_then(|s| s.gateway_url.clone())
                        .unwrap_or_else(|| "wss://".to_string());
                    self.modal = ConnectModal::ManualUrl {
                        buffer: prefill,
                        error: None,
                    };
                    self.toast = None;
                    UiAction::None
                }
                3 => {
                    let count = self.status.as_ref().map(|s| s.profile_count).unwrap_or(0);
                    let active = self
                        .status
                        .as_ref()
                        .map(|s| s.active_profile_index)
                        .unwrap_or(0);
                    if count >= 2 {
                        let next = (active + 1) % count;
                        self.set_toast(format!("Switching to profile {}...", next + 1));
                        UiAction::SwitchProfile { index: next }
                    } else if self
                        .status
                        .as_ref()
                        .and_then(|s| s.gateway_url.as_ref())
                        .is_some()
                    {
                        self.set_toast("Saving profile slot...");
                        UiAction::SaveCurrentProfile
                    } else {
                        self.set_toast("Pair a Gateway first");
                        UiAction::None
                    }
                }
                4 => {
                    self.modal = ConnectModal::ConfirmDisconnect {
                        forget_selected: false,
                    };
                    self.toast = None;
                    UiAction::None
                }
                _ => UiAction::None,
            },
            Screen::Capabilities => {
                let current_caps = self
                    .status
                    .as_ref()
                    .map(|s| s.capabilities.clone())
                    .unwrap_or_default();
                let current_res = self
                    .status
                    .as_ref()
                    .map(|s| s.camera_resolution)
                    .unwrap_or_default();
                let current_qual = self
                    .status
                    .as_ref()
                    .map(|s| s.camera_quality)
                    .unwrap_or(DEFAULT_CAMERA_QUALITY);
                let current_rot = self
                    .status
                    .as_ref()
                    .map(|s| s.camera_rotation)
                    .unwrap_or(DEFAULT_CAMERA_ROTATION);
                let current_mic = self
                    .status
                    .as_ref()
                    .map(|s| s.audio_mic_enabled)
                    .unwrap_or(false);
                let current_spkr = self
                    .status
                    .as_ref()
                    .map(|s| s.audio_speaker_enabled)
                    .unwrap_or(false);
                let current_chime = self
                    .status
                    .as_ref()
                    .map(|s| s.notify_chime_enabled)
                    .unwrap_or(true);
                let current_loc = self
                    .status
                    .as_ref()
                    .map(|s| s.location_enabled)
                    .unwrap_or(false);
                let current_sens = self
                    .status
                    .as_ref()
                    .map(|s| s.sensors_enabled)
                    .unwrap_or(false);
                let current_tts_typed = self
                    .status
                    .as_ref()
                    .map(|s| s.tts_for_typed_prompts)
                    .unwrap_or(false);
                match self.caps_index {
                    0 => UiAction::SetCapability {
                        capability: Capability::Telemetry,
                        enabled: !current_caps.telemetry_enabled,
                    },
                    1 => UiAction::SetCapability {
                        capability: Capability::Camera,
                        enabled: !current_caps.camera_enabled,
                    },
                    2 => {
                        let next = current_res.next_preset();
                        if let Some(ref mut st) = self.status {
                            st.camera_resolution = next;
                        }
                        UiAction::SetCameraSettings {
                            resolution: Some(next),
                            quality: None,
                            rotation: None,
                        }
                    }
                    3 => {
                        let next = next_camera_quality_preset(current_qual);
                        if let Some(ref mut st) = self.status {
                            st.camera_quality = next;
                        }
                        UiAction::SetCameraSettings {
                            resolution: None,
                            quality: Some(next),
                            rotation: None,
                        }
                    }
                    4 => {
                        let next = next_camera_rotation_preset(current_rot);
                        if let Some(ref mut st) = self.status {
                            st.camera_rotation = next;
                        }
                        UiAction::SetCameraSettings {
                            resolution: None,
                            quality: None,
                            rotation: Some(next),
                        }
                    }
                    5 => UiAction::SetCapability {
                        capability: Capability::Mic,
                        enabled: !current_mic,
                    },
                    6 => UiAction::SetCapability {
                        capability: Capability::Speaker,
                        enabled: !current_spkr,
                    },
                    7 => UiAction::SetCapability {
                        capability: Capability::Chime,
                        enabled: !current_chime,
                    },
                    8 => UiAction::SetCapability {
                        capability: Capability::Location,
                        enabled: !current_loc,
                    },
                    9 => {
                        self.set_toast("Probing EXT.CAP...");
                        UiAction::ProbeExpansion
                    }
                    10 => UiAction::SetCapability {
                        capability: Capability::Sensors,
                        enabled: !current_sens,
                    },
                    11 => {
                        self.set_toast("Probing Grove I2C...");
                        UiAction::ProbeGrove
                    }
                    12 => UiAction::SetTtsForTypedPrompts {
                        enabled: !current_tts_typed,
                    },
                    _ => UiAction::None,
                }
            }
            Screen::Messages => {
                let Some(entry) = self.notifications.get_mut(self.msgs_index) else {
                    return UiAction::None;
                };
                let id = entry.id;
                let was_unread = !entry.read;
                entry.read = true;
                self.active_message_id = Some(id);
                self.detail_scroll = 0;
                if was_unread {
                    if let Some(ref mut status) = self.status {
                        status.unread_notifications = status.unread_notifications.saturating_sub(1);
                    }
                }
                UiAction::MarkNotificationRead { id }
            }
        }
    }

    fn handle_modal_event(&mut self, ev: UiEvent) -> UiAction {
        match &mut self.modal {
            ConnectModal::None => UiAction::None,
            ConnectModal::ManualUrl { buffer, error } => match ev {
                UiEvent::Back => {
                    self.modal = ConnectModal::None;
                    UiAction::None
                }
                UiEvent::Backspace => {
                    buffer.pop();
                    *error = None;
                    UiAction::None
                }
                UiEvent::Char(ch) if !ch.is_control() && buffer.len() < MAX_URL_INPUT_LEN => {
                    buffer.push(ch);
                    *error = None;
                    UiAction::None
                }
                UiEvent::Select => match validate_gateway_url(buffer) {
                    Ok(valid_url) => {
                        self.modal = ConnectModal::None;
                        self.screen = Screen::Status;
                        self.toast = Some(format!("Pairing {valid_url}..."));
                        UiAction::StartPairing {
                            gateway_url: valid_url,
                        }
                    }
                    Err(err) => {
                        *error = Some(err.to_string());
                        UiAction::None
                    }
                },
                _ => UiAction::None,
            },
            ConnectModal::QrPaste { buffer, error } => match ev {
                UiEvent::Back => {
                    self.modal = ConnectModal::None;
                    UiAction::None
                }
                UiEvent::Backspace => {
                    buffer.pop();
                    *error = None;
                    UiAction::None
                }
                UiEvent::Char(ch) if !ch.is_control() && buffer.len() < MAX_QR_PASTE_LEN => {
                    buffer.push(ch);
                    *error = None;
                    UiAction::None
                }
                UiEvent::Select => {
                    let raw = buffer.trim().to_string();
                    match decode_pairing_setup_code(&raw, None, false) {
                        Ok(payload) => {
                            self.open_qr_confirmation(raw, &payload);
                            UiAction::None
                        }
                        Err(err) => {
                            *error = Some(err.to_string());
                            UiAction::None
                        }
                    }
                }
                _ => UiAction::None,
            },
            ConnectModal::ConfirmQr { setup_code, .. } => match ev {
                UiEvent::Back => {
                    self.modal = ConnectModal::None;
                    UiAction::None
                }
                UiEvent::Select => {
                    let code = setup_code.clone();
                    self.modal = ConnectModal::None;
                    self.screen = Screen::Status;
                    self.toast = Some("Pairing via QR setup code...".to_string());
                    UiAction::StartPairingSetupCode { setup_code: code }
                }
                _ => UiAction::None,
            },
            ConnectModal::MdnsDiscover {
                scanning,
                gateways,
                selected,
                ..
            } => match ev {
                UiEvent::Back => {
                    self.modal = ConnectModal::None;
                    UiAction::None
                }
                UiEvent::Up if !gateways.is_empty() => {
                    *selected = if *selected == 0 {
                        gateways.len() - 1
                    } else {
                        *selected - 1
                    };
                    UiAction::None
                }
                UiEvent::Down if !gateways.is_empty() => {
                    *selected = (*selected + 1) % gateways.len();
                    UiAction::None
                }
                UiEvent::Select if !*scanning && !gateways.is_empty() => {
                    let gw = gateways[*selected].clone();
                    self.modal = ConnectModal::ConfirmMdns {
                        gateway: gw,
                        token_buffer: String::new(),
                    };
                    UiAction::None
                }
                _ => UiAction::None,
            },
            ConnectModal::ConfirmMdns {
                gateway,
                token_buffer,
            } => match ev {
                UiEvent::Back => {
                    self.modal = ConnectModal::None;
                    UiAction::None
                }
                UiEvent::Backspace => {
                    token_buffer.pop();
                    UiAction::None
                }
                UiEvent::Char(ch)
                    if !ch.is_control() && token_buffer.len() < MAX_TOKEN_INPUT_LEN =>
                {
                    token_buffer.push(ch);
                    UiAction::None
                }
                UiEvent::Select => {
                    let gw = gateway.clone();
                    let tok = {
                        let t = token_buffer.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(t.to_string())
                        }
                    };
                    self.modal = ConnectModal::None;
                    self.screen = Screen::Status;
                    self.toast = Some(format!("Pairing {}...", gw.display_name));
                    UiAction::StartPairingMdns {
                        gateway_url: gw.url,
                        token: tok,
                        tls_fingerprint: gw.tls_fingerprint,
                    }
                }
                _ => UiAction::None,
            },
            ConnectModal::ConfirmDisconnect { forget_selected } => match ev {
                UiEvent::Back => {
                    self.modal = ConnectModal::None;
                    UiAction::None
                }
                UiEvent::Up | UiEvent::Down | UiEvent::TabNext | UiEvent::TabPrev => {
                    *forget_selected = !*forget_selected;
                    UiAction::None
                }
                UiEvent::Select => {
                    let forget = *forget_selected;
                    self.modal = ConnectModal::None;
                    self.toast = Some(if forget {
                        "Unpaired & cleared credentials".to_string()
                    } else {
                        "Disconnected from gateway".to_string()
                    });
                    UiAction::Disconnect { forget }
                }
                _ => UiAction::None,
            },
            ConnectModal::PromptCompose { buffer, error } => match ev {
                UiEvent::Back => {
                    self.modal = ConnectModal::None;
                    UiAction::None
                }
                UiEvent::Backspace => {
                    buffer.pop();
                    *error = None;
                    UiAction::None
                }
                UiEvent::Char(ch)
                    if !ch.is_control() && buffer.chars().count() < MAX_PROMPT_INPUT_LEN =>
                {
                    buffer.push(ch);
                    *error = None;
                    UiAction::None
                }
                UiEvent::Select => {
                    let trimmed = buffer.trim().to_string();
                    if trimmed.is_empty() {
                        *error = Some("Enter a message first".to_string());
                        UiAction::None
                    } else {
                        self.modal = ConnectModal::None;
                        self.toast = Some("Sending prompt...".to_string());
                        UiAction::SendPrompt { message: trimmed }
                    }
                }
                _ => UiAction::None,
            },
        }
    }
}

/// Word-wrap text into lines of at most `max_cols` Unicode scalar values, preserving explicit newlines.
pub fn wrap_text(text: &str, max_cols: usize) -> Vec<String> {
    let max_cols = max_cols.max(1);
    let mut lines = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_len = 0usize;
        for word in raw_line.split_whitespace() {
            let word_len = word.chars().count();
            if current_len == 0 {
                if word_len <= max_cols {
                    current.push_str(word);
                    current_len = word_len;
                } else {
                    let mut chunk = String::new();
                    let mut chunk_len = 0usize;
                    for ch in word.chars() {
                        chunk.push(ch);
                        chunk_len += 1;
                        if chunk_len == max_cols {
                            lines.push(std::mem::take(&mut chunk));
                            chunk_len = 0;
                        }
                    }
                    if chunk_len > 0 {
                        current = chunk;
                        current_len = chunk_len;
                    }
                }
            } else if current_len + 1 + word_len <= max_cols {
                current.push(' ');
                current.push_str(word);
                current_len += 1 + word_len;
            } else {
                lines.push(std::mem::take(&mut current));
                current_len = 0;
                if word_len <= max_cols {
                    current.push_str(word);
                    current_len = word_len;
                } else {
                    let mut chunk = String::new();
                    let mut chunk_len = 0usize;
                    for ch in word.chars() {
                        chunk.push(ch);
                        chunk_len += 1;
                        if chunk_len == max_cols {
                            lines.push(std::mem::take(&mut chunk));
                            chunk_len = 0;
                        }
                    }
                    if chunk_len > 0 {
                        current = chunk;
                        current_len = chunk_len;
                    }
                }
            }
        }
        if !current.is_empty() || lines.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawzero_common::ipc::{MessageDirection, NotificationDelivery, NotificationPriority};
    use clawzero_common::transport::encode_pairing_setup_code;

    #[test]
    fn tab_navigation_and_cardputer_fxzc_ergonomics_work() {
        let mut app = AppState::new();
        assert_eq!(app.screen, Screen::Status);

        // Bare C = Right/TabNext, Z = Left/TabPrev across all 4 tabs
        assert_eq!(app.handle_event(UiEvent::Char('c')), UiAction::None);
        assert_eq!(app.screen, Screen::Connect);

        // Bare X = Down, F = Up on Connect menu
        assert_eq!(app.connect_index, 0);
        assert_eq!(app.handle_event(UiEvent::Char('x')), UiAction::None);
        assert_eq!(app.connect_index, 1);
        assert_eq!(app.handle_event(UiEvent::Char('f')), UiAction::None);
        assert_eq!(app.connect_index, 0);

        assert_eq!(app.handle_event(UiEvent::Char('z')), UiAction::None);
        assert_eq!(app.screen, Screen::Status);

        assert_eq!(app.handle_event(UiEvent::Char('3')), UiAction::None);
        assert_eq!(app.screen, Screen::Capabilities);

        assert_eq!(
            app.handle_event(UiEvent::Char('c')),
            UiAction::RefreshNotifications
        );
        assert_eq!(app.screen, Screen::Messages);

        assert_eq!(app.handle_event(UiEvent::Char('c')), UiAction::None);
        assert_eq!(app.screen, Screen::Status);

        assert_eq!(
            app.handle_event(UiEvent::Char('4')),
            UiAction::RefreshNotifications
        );
        assert_eq!(app.screen, Screen::Messages);
    }

    #[test]
    fn messages_list_detail_scroll_read_clear_and_esc_work() {
        let mut app = AppState::new();
        let long_body = (1..=14)
            .map(|i| format!("Line {i} of a multi-line notification body for scrolling."))
            .collect::<Vec<_>>()
            .join("\n");

        app.apply_notifications(vec![
            NotificationEntry {
                id: 2,
                title: "Alert".to_string(),
                body: long_body,
                priority: NotificationPriority::TimeSensitive,
                delivery: NotificationDelivery::Overlay,
                timestamp_secs: 1_700_000_020,
                read: false,
                direction: MessageDirection::Incoming,
            },
            NotificationEntry {
                id: 1,
                title: "Info".to_string(),
                body: "Short body".to_string(),
                priority: NotificationPriority::Passive,
                delivery: NotificationDelivery::System,
                timestamp_secs: 1_700_000_010,
                read: false,
                direction: MessageDirection::Incoming,
            },
        ]);
        assert_eq!(app.unread_notifications(), 2);

        // Jump to 4:Msgs
        assert_eq!(
            app.handle_event(UiEvent::Char('4')),
            UiAction::RefreshNotifications
        );
        assert_eq!(app.screen, Screen::Messages);

        // Open first message (id=2): marks read via IPC & enters detail view
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::MarkNotificationRead { id: 2 }
        );
        assert_eq!(app.active_message_id, Some(2));
        assert_eq!(app.unread_notifications(), 1);

        // Scroll body down and up with bare X/F
        assert_eq!(app.detail_scroll, 0);
        assert_eq!(app.handle_event(UiEvent::Char('x')), UiAction::None);
        assert_eq!(app.detail_scroll, 1);
        assert_eq!(app.handle_event(UiEvent::Char('f')), UiAction::None);
        assert_eq!(app.detail_scroll, 0);

        // ESC in detail view returns to list (does NOT quit)
        assert_eq!(app.handle_event(UiEvent::Back), UiAction::None);
        assert_eq!(app.active_message_id, None);

        // Backspace clears all notifications
        assert_eq!(
            app.handle_event(UiEvent::Backspace),
            UiAction::ClearNotifications
        );
        assert!(app.notifications.is_empty());
        assert_eq!(app.unread_notifications(), 0);

        // ESC from list exits cleanly
        assert_eq!(app.handle_event(UiEvent::Back), UiAction::Quit);
    }

    #[test]
    fn wrap_text_preserves_newlines_and_breaks_long_words() {
        let lines = wrap_text("Hello world\nSuperlongtoken12345", 10);
        assert_eq!(lines, vec!["Hello", "world", "Superlongt", "oken12345"]);
    }

    #[test]
    fn caps_screen_scrolls_and_cycles_camera_settings() {
        let mut app = AppState::new();
        app.apply_status(NodeStatus::default());
        app.screen = Screen::Capabilities;
        assert_eq!(app.caps_index, 0);
        assert_eq!(app.caps_scroll, 0);

        // Move down to row 2 (Cam Res): cycles 1280x720 -> 1920x1080 -> 640x480
        app.handle_event(UiEvent::Char('x'));
        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 2);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCameraSettings {
                resolution: Some(CameraResolution::Fhd1920x1080),
                quality: None,
                rotation: None,
            }
        );
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCameraSettings {
                resolution: Some(CameraResolution::Vga640x480),
                quality: None,
                rotation: None,
            }
        );

        // Move down to row 3 (Cam Qual): cycles 75 -> 90 -> 60
        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 3);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCameraSettings {
                resolution: None,
                quality: Some(90),
                rotation: None,
            }
        );
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCameraSettings {
                resolution: None,
                quality: Some(60),
                rotation: None,
            }
        );

        // Move down to row 4 (Cam Rot): scrolls window down (caps_scroll == 1) & toggles 180 -> 0 -> 180
        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 4);
        assert_eq!(app.caps_scroll, 1);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCameraSettings {
                resolution: None,
                quality: None,
                rotation: Some(0),
            }
        );
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCameraSettings {
                resolution: None,
                quality: None,
                rotation: Some(180),
            }
        );

        // Move down to rows 5 (Mic), 6 (Spkr), 7 (Notify Chime): scrolls down to caps_scroll == 4
        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 5);
        assert_eq!(app.caps_scroll, 2);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Mic,
                enabled: true,
            }
        );

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 6);
        assert_eq!(app.caps_scroll, 3);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Speaker,
                enabled: true,
            }
        );

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 7);
        assert_eq!(app.caps_scroll, 4);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Chime,
                enabled: false,
            }
        );

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 8);
        assert_eq!(app.caps_scroll, 5);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Location,
                enabled: true,
            }
        );

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 9);
        assert_eq!(app.caps_scroll, 6);
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::ProbeExpansion);

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 10);
        assert_eq!(app.caps_scroll, 7);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Sensors,
                enabled: true,
            }
        );

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 11);
        assert_eq!(app.caps_scroll, 8);
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::ProbeGrove);

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 12);
        assert_eq!(app.caps_scroll, 9);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetTtsForTypedPrompts { enabled: true }
        );

        // Wrap back to top: caps_index == 0, caps_scroll == 0
        app.handle_event(UiEvent::Char('x'));
        assert_eq!(app.caps_index, 0);
        assert_eq!(app.caps_scroll, 0);
    }

    #[test]
    fn manual_url_entry_types_literal_fxzc_and_validates_policy() {
        let mut app = AppState::new();
        app.screen = Screen::Connect;
        app.connect_index = 2; // Manual URL Entry
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::None);
        assert!(app.is_text_input_active());

        // Clear prefilled "wss://" and type a URL containing f, x, z, c literally!
        for _ in 0..6 {
            app.handle_event(UiEvent::Backspace);
        }
        for ch in "wss://fxzc.example.com".chars() {
            app.handle_event(UiEvent::Char(ch));
        }
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::StartPairing {
                gateway_url: "wss://fxzc.example.com".to_string()
            }
        );
        assert_eq!(app.screen, Screen::Status);
        assert_eq!(app.modal, ConnectModal::None);
    }

    #[test]
    fn qr_paste_and_confirmation_flow_pairs_and_jumps_to_status() {
        let payload = PairingSetupPayload {
            url: "wss://mac.tail1234.ts.net".to_string(),
            urls: None,
            bootstrap_token: "boot-qr-secret".to_string(),
            expires_at_ms: Some(4_000_000_000_000),
            tls_fingerprint: Some(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            ),
        };
        let code = encode_pairing_setup_code(&payload).expect("encode");

        let mut app = AppState::new();
        app.open_qr_paste_modal();
        for ch in code.chars() {
            app.handle_event(UiEvent::Char(ch));
        }
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::None);
        assert!(matches!(
            app.modal,
            ConnectModal::ConfirmQr {
                has_tls_pin: true,
                ..
            }
        ));

        // Confirming submits StartPairingSetupCode and switches to Status screen
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::StartPairingSetupCode { setup_code: code }
        );
        assert_eq!(app.screen, Screen::Status);
        assert_eq!(app.modal, ConnectModal::None);
    }

    #[test]
    fn mdns_selection_requires_explicit_confirmation_before_pairing() {
        let mut app = AppState::new();
        app.screen = Screen::Connect;
        app.connect_index = 1; // Discover LAN (mDNS)
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::DiscoverMdns);

        app.apply_mdns_results(Ok(vec![DiscoveredGateway {
            display_name: "Home GW".to_string(),
            url: "wss://192.168.1.50:18789".to_string(),
            resolved_ip: "192.168.1.50".to_string(),
            port: 18789,
            tls: true,
            tls_fingerprint: Some(
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
            ),
            role: Some("gateway".to_string()),
        }]));

        // Selecting an mDNS item opens ConfirmMdns (does NOT immediately pair!)
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::None);
        assert!(matches!(app.modal, ConnectModal::ConfirmMdns { .. }));

        // User confirms -> emits StartPairingMdns and jumps to Status
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::StartPairingMdns {
                gateway_url: "wss://192.168.1.50:18789".to_string(),
                token: None,
                tls_fingerprint: Some(
                    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()
                ),
            }
        );
        assert_eq!(app.screen, Screen::Status);
    }

    #[test]
    fn capabilities_screen_toggles_telemetry_and_camera() {
        let mut app = AppState::new();
        app.apply_status(NodeStatus::default()); // telemetry=true, camera=false
        app.screen = Screen::Capabilities;

        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Telemetry,
                enabled: false,
            }
        );

        app.handle_event(UiEvent::Char('x')); // bare X moves Down
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Camera,
                enabled: true,
            }
        );
    }

    #[test]
    fn disconnect_modal_supports_disconnect_and_forget() {
        let mut app = AppState::new();
        app.screen = Screen::Connect;
        app.connect_index = 4;
        app.handle_event(UiEvent::Select);
        assert!(matches!(
            app.modal,
            ConnectModal::ConfirmDisconnect {
                forget_selected: false
            }
        ));

        app.handle_event(UiEvent::Char('x'));
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::Disconnect { forget: true }
        );
        assert_eq!(app.modal, ConnectModal::None);
    }

    #[test]
    fn help_overlay_toggles_and_respects_text_input_guard() {
        let mut app = AppState::new();
        assert!(!app.show_help);

        // Press 'h' outside text input -> opens help overlay
        assert_eq!(app.handle_event(UiEvent::Char('h')), UiAction::None);
        assert!(app.show_help);

        // ESC dismisses help overlay WITHOUT quitting
        assert_eq!(app.handle_event(UiEvent::Back), UiAction::None);
        assert!(!app.show_help);

        // Press '?' -> opens help overlay; Enter dismisses it
        assert_eq!(app.handle_event(UiEvent::Char('?')), UiAction::None);
        assert!(app.show_help);
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::None);
        assert!(!app.show_help);

        // Inside Manual URL text input, 'h' and '?' type literally and NEVER open help
        app.screen = Screen::Connect;
        app.connect_index = 2;
        app.handle_event(UiEvent::Select);
        assert!(app.is_text_input_active());
        app.handle_event(UiEvent::Char('h'));
        app.handle_event(UiEvent::Char('?'));
        assert!(!app.show_help);
        if let ConnectModal::ManualUrl { ref buffer, .. } = app.modal {
            assert!(buffer.ends_with("h?"));
        } else {
            panic!("expected ManualUrl modal");
        }
    }

    #[test]
    fn connect_screen_cycles_saved_profiles() {
        let mut app = AppState::new();
        app.apply_status(NodeStatus {
            gateway_url: Some("ws://192.168.1.50:18789".to_string()),
            active_profile_name: Some("lan".to_string()),
            active_profile_index: 0,
            profile_count: 2,
            ..NodeStatus::default()
        });
        app.screen = Screen::Connect;
        app.connect_index = 3; // Switch / Save Profile
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SwitchProfile { index: 1 }
        );
    }

    #[test]
    fn messages_prompt_compose_modal_respects_text_input_guard_and_submits() {
        let mut app = AppState::new();
        app.screen = Screen::Messages;

        // Press 'p' on 4:Msgs -> opens PromptCompose modal
        assert_eq!(app.handle_event(UiEvent::Char('p')), UiAction::None);
        assert!(app.is_text_input_active());
        assert!(matches!(app.modal, ConnectModal::PromptCompose { .. }));

        // All bare navigation/shortcut keys must type literally (no tab switch, no help overlay)
        for ch in "14zcfxh?p".chars() {
            assert_eq!(app.handle_event(UiEvent::Char(ch)), UiAction::None);
        }
        assert_eq!(app.screen, Screen::Messages);
        assert!(!app.show_help);

        // Backspace deletes last char
        assert_eq!(app.handle_event(UiEvent::Backspace), UiAction::None);

        // Enter submits SendPrompt and closes modal
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SendPrompt {
                message: "14zcfxh?".to_string()
            }
        );
        assert_eq!(app.modal, ConnectModal::None);

        // Re-open and cancel with ESC -> closes modal WITHOUT quitting
        app.handle_event(UiEvent::Char('P'));
        assert!(app.is_text_input_active());
        assert_eq!(app.handle_event(UiEvent::Back), UiAction::None);
        assert_eq!(app.modal, ConnectModal::None);
    }

    #[test]
    fn messages_ptt_space_hold_release_and_esc_barge_in() {
        let mut app = AppState::new();
        app.screen = Screen::Messages;
        app.apply_status(NodeStatus {
            voice_state: VoiceState::Idle,
            stt_configured: true,
            ..NodeStatus::default()
        });

        // SpacePress starts PTT; SpaceRepeat is ignored; SpaceRelease stops when recording
        assert_eq!(app.handle_event(UiEvent::SpacePress), UiAction::PttStart);
        app.apply_status(NodeStatus {
            voice_state: VoiceState::Recording,
            stt_configured: true,
            ..NodeStatus::default()
        });
        assert_eq!(app.handle_event(UiEvent::SpaceRepeat), UiAction::None);
        assert_eq!(app.handle_event(UiEvent::SpaceRelease), UiAction::PttStop);

        // ESC while recording cancels PTT without quitting
        assert_eq!(app.handle_event(UiEvent::Back), UiAction::PttCancel);

        // ESC while speaking stops TTS without quitting
        app.apply_status(NodeStatus {
            voice_state: VoiceState::Speaking,
            ..NodeStatus::default()
        });
        assert_eq!(app.handle_event(UiEvent::Back), UiAction::TtsStop);

        // Inside PromptCompose modal, Space inserts a literal space character
        app.apply_status(NodeStatus::default());
        app.handle_event(UiEvent::Char('p'));
        app.handle_event(UiEvent::Char('a'));
        assert_eq!(app.handle_event(UiEvent::SpacePress), UiAction::None);
        app.handle_event(UiEvent::Char('b'));
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SendPrompt {
                message: "a b".to_string()
            }
        );
    }

    #[test]
    fn initial_state_is_not_classified_as_daemon_unreachable_before_ipc_failure() {
        let mut app = AppState::new();
        assert!(
            !app.is_daemon_unreachable(),
            "fresh AppState must not flash 'Daemon Unreachable' before an IPC failure"
        );
        app.apply_daemon_error("connection refused".to_string());
        assert!(app.is_daemon_unreachable());
        app.apply_status(NodeStatus::default());
        assert!(!app.is_daemon_unreachable());
    }
}
