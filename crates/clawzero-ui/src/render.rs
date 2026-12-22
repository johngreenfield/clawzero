use clawzero_common::ipc::ConnectionState;
use clawzero_common::{DISPLAY_HEIGHT, DISPLAY_WIDTH};
use embedded_graphics::{
    mono_font::{
        ascii::{FONT_5X8, FONT_6X10},
        MonoTextStyle,
    },
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::{Baseline, Text},
};

use crate::app::{AppState, ConnectModal, Screen, CAPS_MENU_ITEMS, CONNECT_MENU_ITEMS};
use crate::surface::Canvas;

// High-contrast dark palette tuned for the 320x170 ST7789V RGB565 panel.
const BG_COLOR: Rgb565 = Rgb565::new(1, 3, 5);
const BAR_BG: Rgb565 = Rgb565::new(3, 7, 11);
const PANEL_BG: Rgb565 = Rgb565::new(2, 5, 8);
const BORDER_COLOR: Rgb565 = Rgb565::new(8, 18, 14);
const TEXT_PRIMARY: Rgb565 = Rgb565::new(30, 61, 30);
const TEXT_MUTED: Rgb565 = Rgb565::new(18, 38, 22);
const ACCENT_CYAN: Rgb565 = Rgb565::new(4, 52, 30);
const SEL_BG: Rgb565 = Rgb565::new(3, 18, 16);
const BADGE_ONLINE: Rgb565 = Rgb565::new(4, 52, 8);
const BADGE_PAIRING: Rgb565 = Rgb565::new(30, 46, 4);
const BADGE_OFFLINE: Rgb565 = Rgb565::new(28, 14, 6);

const TOP_BAR_H: u32 = 18;
const FOOTER_H: u32 = 14;
const FOOTER_Y: i32 = (DISPLAY_HEIGHT - FOOTER_H) as i32;

/// Render the full 320x170 ClawZero UI onto `canvas`.
pub fn render_app(state: &AppState, canvas: &mut Canvas) {
    canvas.clear_rgb565(BG_COLOR);

    draw_top_bar(state, canvas);

    match state.screen {
        Screen::Status => draw_status_screen(state, canvas),
        Screen::Connect => draw_connect_screen(state, canvas),
        Screen::Capabilities => draw_capabilities_screen(state, canvas),
    }

    draw_footer_bar(state, canvas);
}

fn draw_top_bar(state: &AppState, canvas: &mut Canvas) {
    let _ = Rectangle::new(Point::zero(), Size::new(DISPLAY_WIDTH, TOP_BAR_H))
        .into_styled(PrimitiveStyle::with_fill(BAR_BG))
        .draw(canvas);
    let _ = Line::new(
        Point::new(0, TOP_BAR_H as i32),
        Point::new(DISPLAY_WIDTH as i32 - 1, TOP_BAR_H as i32),
    )
    .into_styled(PrimitiveStyle::with_stroke(BORDER_COLOR, 1))
    .draw(canvas);

    let tabs = [
        (Screen::Status, "1:Stat", 4),
        (Screen::Connect, "2:Conn", 54),
        (Screen::Capabilities, "3:Caps", 104),
    ];

    for (screen, label, x) in tabs {
        let active = state.screen == screen;
        if active {
            let _ = Rectangle::new(Point::new(x - 2, 2), Size::new(46, 14))
                .into_styled(PrimitiveStyle::with_fill(SEL_BG))
                .draw(canvas);
        }
        let style = MonoTextStyle::new(&FONT_6X10, if active { ACCENT_CYAN } else { TEXT_MUTED });
        let _ = Text::with_baseline(label, Point::new(x, 4), style, Baseline::Top).draw(canvas);
    }

    // Connection badge
    let (badge_label, badge_color) = match state.status.as_ref().map(|s| s.connection_state) {
        Some(ConnectionState::Connected) if state.daemon_reachable => ("ONLINE", BADGE_ONLINE),
        Some(ConnectionState::PendingApproval | ConnectionState::Connecting)
            if state.daemon_reachable =>
        {
            ("PAIRING", BADGE_PAIRING)
        }
        _ => ("OFFLINE", BADGE_OFFLINE),
    };

    let badge_x = 166;
    let badge_w = (badge_label.len() as u32) * 6 + 8;
    let _ = Rectangle::new(Point::new(badge_x, 2), Size::new(badge_w, 14))
        .into_styled(PrimitiveStyle::with_fill(badge_color))
        .draw(canvas);
    let badge_style = MonoTextStyle::new(&FONT_6X10, Rgb565::BLACK);
    let _ = Text::with_baseline(
        badge_label,
        Point::new(badge_x + 4, 4),
        badge_style,
        Baseline::Top,
    )
    .draw(canvas);

    // Battery percentage (right-aligned)
    let bat_text = match state.status.as_ref().and_then(|s| s.battery_percent) {
        Some(pct) => format!("BAT {pct:>3}%"),
        None => "BAT  --%".to_string(),
    };
    let bat_style = MonoTextStyle::new(&FONT_6X10, TEXT_PRIMARY);
    let _ =
        Text::with_baseline(&bat_text, Point::new(266, 4), bat_style, Baseline::Top).draw(canvas);
}

fn draw_status_screen(state: &AppState, canvas: &mut Canvas) {
    let label_style = MonoTextStyle::new(&FONT_6X10, TEXT_MUTED);
    let val_style = MonoTextStyle::new(&FONT_6X10, TEXT_PRIMARY);
    let small_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);

    if !state.daemon_reachable {
        draw_alert_box(
            canvas,
            24,
            BADGE_OFFLINE,
            "Daemon Unreachable",
            state
                .daemon_error
                .as_deref()
                .unwrap_or("Start clawzero-daemon.service"),
        );
        return;
    }

    let Some(ref st) = state.status else {
        let _ = Text::with_baseline(
            "Loading daemon status...",
            Point::new(10, 32),
            val_style,
            Baseline::Top,
        )
        .draw(canvas);
        return;
    };

    let state_str = match st.connection_state {
        ConnectionState::Connected => "Connected",
        ConnectionState::Connecting => "Connecting...",
        ConnectionState::PendingApproval => "Pending Approval",
        ConnectionState::Disconnected => "Disconnected",
    };

    let gw_host = st
        .gateway_url
        .as_deref()
        .map(shorten_url)
        .unwrap_or_else(|| "(not configured)".to_string());

    let dev_id = st
        .device_id
        .as_deref()
        .map(truncate_device_id)
        .unwrap_or_else(|| "--".to_string());

    let uptime = format_uptime(st.uptime_secs);
    let last_cmd = st.last_command.as_deref().unwrap_or("(none)");

    let rows = [
        ("State:", state_str.to_string()),
        ("Gateway:", truncate_str(&gw_host, 36)),
        ("Device:", dev_id),
        ("Uptime:", format!("{uptime}  v{}", st.daemon_version)),
        ("LastCmd:", truncate_str(last_cmd, 36)),
    ];

    let mut y = 24;
    for (k, v) in rows {
        let _ = Text::with_baseline(k, Point::new(8, y), label_style, Baseline::Top).draw(canvas);
        let _ = Text::with_baseline(&v, Point::new(64, y), val_style, Baseline::Top).draw(canvas);
        y += 14;
    }

    if st.connection_state == ConnectionState::PendingApproval {
        let msg = st
            .status_message
            .as_deref()
            .unwrap_or("Run: openclaw devices approve");
        draw_alert_box(canvas, 98, BADGE_PAIRING, "Approve on Gateway:", msg);
    } else if let Some(ref msg) = st.status_message {
        let _ = Text::with_baseline(
            &truncate_str(msg, 58),
            Point::new(8, 102),
            small_style,
            Baseline::Top,
        )
        .draw(canvas);
    }

    if let Some(ref toast) = state.toast {
        let toast_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
        let _ = Text::with_baseline(
            &truncate_str(toast, 58),
            Point::new(8, 142),
            toast_style,
            Baseline::Top,
        )
        .draw(canvas);
    }
}

fn draw_connect_screen(state: &AppState, canvas: &mut Canvas) {
    let title_style = MonoTextStyle::new(&FONT_6X10, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Connect & Pair",
        Point::new(8, 24),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let mut y = 40;
    for (idx, item) in CONNECT_MENU_ITEMS.iter().enumerate() {
        let selected = idx == state.connect_index;
        if selected {
            let _ = Rectangle::new(Point::new(6, y - 2), Size::new(DISPLAY_WIDTH - 12, 16))
                .into_styled(PrimitiveStyle::with_fill(SEL_BG))
                .draw(canvas);
        }
        let prefix = if selected { "> " } else { "  " };
        let style = MonoTextStyle::new(
            &FONT_6X10,
            if selected { ACCENT_CYAN } else { TEXT_PRIMARY },
        );
        let _ = Text::with_baseline(
            &format!("{prefix}{item}"),
            Point::new(10, y),
            style,
            Baseline::Top,
        )
        .draw(canvas);
        y += 20;
    }

    if let Some(ref toast) = state.toast {
        let toast_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
        let _ = Text::with_baseline(
            &truncate_str(toast, 58),
            Point::new(8, 134),
            toast_style,
            Baseline::Top,
        )
        .draw(canvas);
    }

    match &state.modal {
        ConnectModal::None => {}
        ConnectModal::ManualUrl { buffer, error } => {
            draw_manual_url_modal(canvas, buffer, error.as_deref());
        }
        ConnectModal::ConfirmDisconnect { forget_selected } => {
            draw_disconnect_modal(canvas, *forget_selected);
        }
    }
}

fn draw_capabilities_screen(state: &AppState, canvas: &mut Canvas) {
    let title_style = MonoTextStyle::new(&FONT_6X10, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Opt-In Capabilities",
        Point::new(8, 24),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let caps = state
        .status
        .as_ref()
        .map(|s| s.capabilities.clone())
        .unwrap_or_default();
    let flags = [caps.telemetry_enabled, caps.camera_enabled];

    let mut y = 44;
    for (idx, item) in CAPS_MENU_ITEMS.iter().enumerate() {
        let selected = idx == state.caps_index;
        let enabled = flags[idx];
        if selected {
            let _ = Rectangle::new(Point::new(6, y - 3), Size::new(DISPLAY_WIDTH - 12, 18))
                .into_styled(PrimitiveStyle::with_fill(SEL_BG))
                .draw(canvas);
        }
        let prefix = if selected { "> " } else { "  " };
        let style = MonoTextStyle::new(
            &FONT_6X10,
            if selected { ACCENT_CYAN } else { TEXT_PRIMARY },
        );
        let _ = Text::with_baseline(
            &format!("{prefix}{item}"),
            Point::new(10, y),
            style,
            Baseline::Top,
        )
        .draw(canvas);

        let badge = if enabled { "[ ON]" } else { "[OFF]" };
        let badge_style =
            MonoTextStyle::new(&FONT_6X10, if enabled { BADGE_ONLINE } else { TEXT_MUTED });
        let _ =
            Text::with_baseline(badge, Point::new(274, y), badge_style, Baseline::Top).draw(canvas);
        y += 24;
    }

    let note_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Note: Linux nodes require gateway.nodes.commands.allow",
        Point::new(8, 114),
        note_style,
        Baseline::Top,
    )
    .draw(canvas);
    let _ = Text::with_baseline(
        "on the OpenClaw Gateway to invoke these commands.",
        Point::new(8, 126),
        note_style,
        Baseline::Top,
    )
    .draw(canvas);
}

fn draw_manual_url_modal(canvas: &mut Canvas, buffer: &str, error: Option<&str>) {
    let box_rect = Rectangle::new(Point::new(12, 32), Size::new(DISPLAY_WIDTH - 24, 108));
    let box_style = PrimitiveStyleBuilder::new()
        .fill_color(PANEL_BG)
        .stroke_color(ACCENT_CYAN)
        .stroke_width(1)
        .build();
    let _ = box_rect.into_styled(box_style).draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, ACCENT_CYAN);
    let _ = Text::with_baseline(
        "Enter Gateway URL (wss:// or LAN ws://)",
        Point::new(20, 40),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let input_rect = Rectangle::new(Point::new(20, 58), Size::new(DISPLAY_WIDTH - 40, 20));
    let _ = input_rect
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(BG_COLOR)
                .stroke_color(BORDER_COLOR)
                .stroke_width(1)
                .build(),
        )
        .draw(canvas);

    let visible = tail_str(buffer, 42);
    let input_style = MonoTextStyle::new(&FONT_6X10, TEXT_PRIMARY);
    let _ = Text::with_baseline(
        &format!("{visible}_"),
        Point::new(24, 63),
        input_style,
        Baseline::Top,
    )
    .draw(canvas);

    if let Some(err) = error {
        let err_style = MonoTextStyle::new(&FONT_5X8, BADGE_OFFLINE);
        let _ = Text::with_baseline(
            &truncate_str(err, 52),
            Point::new(20, 86),
            err_style,
            Baseline::Top,
        )
        .draw(canvas);
    }

    let hint_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Enter: Pair   Backspace: Del   ESC: Cancel",
        Point::new(20, 124),
        hint_style,
        Baseline::Top,
    )
    .draw(canvas);
}

fn draw_disconnect_modal(canvas: &mut Canvas, forget_selected: bool) {
    let box_rect = Rectangle::new(Point::new(24, 40), Size::new(DISPLAY_WIDTH - 48, 92));
    let box_style = PrimitiveStyleBuilder::new()
        .fill_color(PANEL_BG)
        .stroke_color(BADGE_PAIRING)
        .stroke_width(1)
        .build();
    let _ = box_rect.into_styled(box_style).draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, BADGE_PAIRING);
    let _ = Text::with_baseline(
        "Disconnect / Unpair",
        Point::new(34, 48),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let opt1_style = MonoTextStyle::new(
        &FONT_6X10,
        if !forget_selected {
            ACCENT_CYAN
        } else {
            TEXT_PRIMARY
        },
    );
    let opt2_style = MonoTextStyle::new(
        &FONT_6X10,
        if forget_selected {
            BADGE_OFFLINE
        } else {
            TEXT_PRIMARY
        },
    );

    let _ = Text::with_baseline(
        if !forget_selected {
            "> Disconnect only"
        } else {
            "  Disconnect only"
        },
        Point::new(34, 70),
        opt1_style,
        Baseline::Top,
    )
    .draw(canvas);
    let _ = Text::with_baseline(
        if forget_selected {
            "> Forget URL & deviceToken"
        } else {
            "  Forget URL & deviceToken"
        },
        Point::new(34, 88),
        opt2_style,
        Baseline::Top,
    )
    .draw(canvas);

    let hint_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "^/v: Choose   Enter: Confirm   ESC: Cancel",
        Point::new(34, 114),
        hint_style,
        Baseline::Top,
    )
    .draw(canvas);
}

fn draw_alert_box(canvas: &mut Canvas, y: i32, border: Rgb565, title: &str, body: &str) {
    let rect = Rectangle::new(Point::new(8, y), Size::new(DISPLAY_WIDTH - 16, 40));
    let style = PrimitiveStyleBuilder::new()
        .fill_color(PANEL_BG)
        .stroke_color(border)
        .stroke_width(1)
        .build();
    let _ = rect.into_styled(style).draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, border);
    let body_style = MonoTextStyle::new(&FONT_5X8, TEXT_PRIMARY);
    let _ =
        Text::with_baseline(title, Point::new(14, y + 6), title_style, Baseline::Top).draw(canvas);
    let _ = Text::with_baseline(
        &truncate_str(body, 56),
        Point::new(14, y + 22),
        body_style,
        Baseline::Top,
    )
    .draw(canvas);
}

fn draw_footer_bar(state: &AppState, canvas: &mut Canvas) {
    let _ = Rectangle::new(Point::new(0, FOOTER_Y), Size::new(DISPLAY_WIDTH, FOOTER_H))
        .into_styled(PrimitiveStyle::with_fill(BAR_BG))
        .draw(canvas);
    let _ = Line::new(
        Point::new(0, FOOTER_Y),
        Point::new(DISPLAY_WIDTH as i32 - 1, FOOTER_Y),
    )
    .into_styled(PrimitiveStyle::with_stroke(BORDER_COLOR, 1))
    .draw(canvas);

    let hint = match state.modal {
        ConnectModal::ManualUrl { .. } => "Type URL   Enter:Submit   Bksp:Del   ESC:Back",
        ConnectModal::ConfirmDisconnect { .. } => "^/v:Option   Enter:Confirm   ESC:Cancel",
        ConnectModal::None => "</>:Tab  ^/v:Move  Enter:Select  ESC:Exit",
    };
    let style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ =
        Text::with_baseline(hint, Point::new(6, FOOTER_Y + 3), style, Baseline::Top).draw(canvas);
}

fn shorten_url(url: &str) -> String {
    url.strip_prefix("wss://")
        .or_else(|| url.strip_prefix("ws://"))
        .unwrap_or(url)
        .to_string()
}

fn truncate_device_id(id: &str) -> String {
    if id.len() <= 16 {
        id.to_string()
    } else {
        format!("{}...{}", &id[..8], &id[id.len() - 4..])
    }
}

fn format_uptime(secs: u64) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn tail_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        s.chars().skip(count - max_chars).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawzero_common::ipc::NodeStatus;

    #[test]
    fn renders_all_three_screens_without_panic() {
        let mut canvas = Canvas::new();
        let mut state = AppState::new();
        state.apply_status(NodeStatus {
            device_id: Some("0123456789abcdef0123456789abcdef".to_string()),
            connection_state: ConnectionState::Connected,
            gateway_url: Some("wss://gateway.example.ts.net".to_string()),
            battery_percent: Some(48),
            uptime_secs: 3725,
            ..NodeStatus::default()
        });

        for screen in [Screen::Status, Screen::Connect, Screen::Capabilities] {
            state.screen = screen;
            render_app(&state, &mut canvas);
            assert!(canvas.non_zero_pixels() > 100);
        }
    }
}
