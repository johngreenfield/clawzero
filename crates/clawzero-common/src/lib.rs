pub mod config;
pub mod error;
pub mod identity;
pub mod ipc;
pub mod ipc_client;
pub mod protocol;
pub mod transport;

/// Cardputer Zero ST7789V display width in pixels.
pub const DISPLAY_WIDTH: u32 = 320;

/// Cardputer Zero ST7789V display height in pixels.
pub const DISPLAY_HEIGHT: u32 = 170;
