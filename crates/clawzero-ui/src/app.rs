use clawzero_common::ipc::{Capability, NodeStatus};
use clawzero_common::transport::validate_gateway_url;

/// The 3 primary screens of the 320x170 ClawZero Launcher UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Status,
    Connect,
    Capabilities,
}

impl Screen {
    pub fn next(self) -> Self {
        match self {
            Self::Status => Self::Connect,
            Self::Connect => Self::Capabilities,
            Self::Capabilities => Self::Status,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Status => Self::Capabilities,
            Self::Connect => Self::Status,
            Self::Capabilities => Self::Connect,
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
}

/// Side-effect requested by the pure UI state machine for the async loop to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    None,
    StartPairing {
        gateway_url: String,
    },
    Disconnect {
        forget: bool,
    },
    SetCapability {
        capability: Capability,
        enabled: bool,
    },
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
    ConfirmDisconnect {
        /// `false` = Disconnect only, `true` = Forget & Unpair.
        forget_selected: bool,
    },
}

/// Connect screen menu items.
pub const CONNECT_MENU_ITEMS: &[&str] = &[
    "Scan QR (openclaw qr)",
    "Discover LAN (mDNS)",
    "Manual URL Entry",
    "Disconnect / Unpair",
];

/// Capabilities screen toggle items.
pub const CAPS_MENU_ITEMS: &[&str] = &["Telemetry (info/status)", "Camera (camera.snap)"];

const MAX_URL_INPUT_LEN: usize = 128;

/// Pure UI state machine shared across both desktop simulator and Cardputer Zero framebuffer.
#[derive(Debug, Clone)]
pub struct AppState {
    pub screen: Screen,
    pub status: Option<NodeStatus>,
    pub daemon_reachable: bool,
    pub daemon_error: Option<String>,
    pub connect_index: usize,
    pub caps_index: usize,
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
            daemon_reachable: false,
            daemon_error: None,
            connect_index: 0,
            caps_index: 0,
            modal: ConnectModal::None,
            toast: None,
        }
    }

    pub fn apply_status(&mut self, status: NodeStatus) {
        self.status = Some(status);
        self.daemon_reachable = true;
        self.daemon_error = None;
    }

    pub fn apply_daemon_error(&mut self, err: String) {
        self.daemon_reachable = false;
        self.daemon_error = Some(err);
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(msg.into());
    }

    /// Process a single [`UiEvent`] and return the resulting [`UiAction`].
    pub fn handle_event(&mut self, ev: UiEvent) -> UiAction {
        // Modal dialogs capture input first so text typing never triggers tab switches.
        if !matches!(self.modal, ConnectModal::None) {
            return self.handle_modal_event(ev);
        }

        match ev {
            UiEvent::Back => UiAction::Quit,
            UiEvent::TabNext => {
                self.screen = self.screen.next();
                self.toast = None;
                UiAction::None
            }
            UiEvent::TabPrev => {
                self.screen = self.screen.prev();
                self.toast = None;
                UiAction::None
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
                    }
                    Screen::Status => {}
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
                    }
                    Screen::Status => {}
                }
                UiAction::None
            }
            UiEvent::Select => self.handle_select(),
            UiEvent::Char(_) | UiEvent::Backspace => UiAction::None,
        }
    }

    fn handle_select(&mut self) -> UiAction {
        match self.screen {
            Screen::Status => UiAction::None,
            Screen::Connect => match self.connect_index {
                0 => {
                    self.toast = Some("QR scan coming in CZ-8".to_string());
                    UiAction::None
                }
                1 => {
                    self.toast = Some("mDNS LAN discovery coming in CZ-8".to_string());
                    UiAction::None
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
                match self.caps_index {
                    0 => UiAction::SetCapability {
                        capability: Capability::Telemetry,
                        enabled: !current_caps.telemetry_enabled,
                    },
                    1 => UiAction::SetCapability {
                        capability: Capability::Camera,
                        enabled: !current_caps.camera_enabled,
                    },
                    _ => UiAction::None,
                }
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_navigation_cycles_through_all_three_screens() {
        let mut app = AppState::new();
        assert_eq!(app.screen, Screen::Status);

        assert_eq!(app.handle_event(UiEvent::TabNext), UiAction::None);
        assert_eq!(app.screen, Screen::Connect);

        assert_eq!(app.handle_event(UiEvent::TabNext), UiAction::None);
        assert_eq!(app.screen, Screen::Capabilities);

        assert_eq!(app.handle_event(UiEvent::TabNext), UiAction::None);
        assert_eq!(app.screen, Screen::Status);

        assert_eq!(app.handle_event(UiEvent::TabPrev), UiAction::None);
        assert_eq!(app.screen, Screen::Capabilities);

        assert_eq!(app.handle_event(UiEvent::Char('2')), UiAction::None);
        assert_eq!(app.screen, Screen::Connect);
    }

    #[test]
    fn manual_url_entry_validates_transport_policy_and_submits() {
        let mut app = AppState::new();
        app.screen = Screen::Connect;
        app.connect_index = 2; // Manual URL Entry
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::None);

        // Clear prefilled "wss://" and enter an insecure Tailscale ws:// URL
        for _ in 0..6 {
            app.handle_event(UiEvent::Backspace);
        }
        for ch in "ws://host.ts.net:18789".chars() {
            app.handle_event(UiEvent::Char(ch));
        }
        // Submitting insecure Tailscale ws:// must stay in modal with error
        assert_eq!(app.handle_event(UiEvent::Select), UiAction::None);
        assert!(matches!(
            app.modal,
            ConnectModal::ManualUrl { error: Some(_), .. }
        ));

        // Replace with valid wss:// URL
        if let ConnectModal::ManualUrl { ref mut buffer, .. } = app.modal {
            buffer.clear();
            buffer.push_str("wss://gateway.example.ts.net");
        }
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::StartPairing {
                gateway_url: "wss://gateway.example.ts.net".to_string()
            }
        );
        assert_eq!(app.modal, ConnectModal::None);
    }

    #[test]
    fn capabilities_screen_toggles_telemetry_and_camera() {
        let mut app = AppState::new();
        app.apply_status(NodeStatus::default()); // telemetry=true, camera=false
        app.screen = Screen::Capabilities;

        // Toggle telemetry off
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::SetCapability {
                capability: Capability::Telemetry,
                enabled: false,
            }
        );

        // Move down to camera and toggle on
        app.handle_event(UiEvent::Down);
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
        app.connect_index = 3;
        app.handle_event(UiEvent::Select);
        assert!(matches!(
            app.modal,
            ConnectModal::ConfirmDisconnect {
                forget_selected: false
            }
        ));

        app.handle_event(UiEvent::Down);
        assert_eq!(
            app.handle_event(UiEvent::Select),
            UiAction::Disconnect { forget: true }
        );
        assert_eq!(app.modal, ConnectModal::None);
    }
}
