use std::time::{SystemTime, UNIX_EPOCH};

use clawzero_common::ipc::{
    ConnectionState, DiscoveredGateway, MessageDirection, NotificationPriority, OperatorState,
    VoiceState,
};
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

use crate::app::{
    wrap_text, AppState, ConnectModal, Screen, CAPS_MENU_ITEMS, CAPS_VISIBLE_ROWS,
    CONNECT_MENU_ITEMS, DETAIL_BODY_MAX_COLS, DETAIL_BODY_VISIBLE_LINES, MAX_PROMPT_INPUT_LEN,
    MSGS_VISIBLE_ROWS,
};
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
        Screen::Messages => draw_messages_screen(state, canvas),
    }

    if state.show_help {
        draw_help_overlay(canvas);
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

    // 4-tab layout sized to fit cleanly within 320px with zero overlap:
    // 1:Stat [2..42], 2:Conn [43..83], 3:Caps [84..124], 4:Msgs* [125..171],
    // Badge [178..226], Battery [268..316].
    let unread = state.unread_notifications();
    let tabs = [
        (Screen::Status, "1:Stat", 4, 40u32),
        (Screen::Connect, "2:Conn", 45, 40u32),
        (Screen::Capabilities, "3:Caps", 86, 40u32),
        (
            Screen::Messages,
            "4:Msgs",
            127,
            if unread > 0 { 46u32 } else { 40u32 },
        ),
    ];

    for (screen, label, x, box_w) in tabs {
        let active = state.screen == screen;
        if active {
            let _ = Rectangle::new(Point::new(x - 2, 2), Size::new(box_w, 14))
                .into_styled(PrimitiveStyle::with_fill(SEL_BG))
                .draw(canvas);
        }
        let style = MonoTextStyle::new(&FONT_6X10, if active { ACCENT_CYAN } else { TEXT_MUTED });
        let _ = Text::with_baseline(label, Point::new(x, 4), style, Baseline::Top).draw(canvas);
        if screen == Screen::Messages && unread > 0 {
            let badge_ch = if unread <= 9 {
                unread.to_string()
            } else {
                "+".to_string()
            };
            let unread_style = MonoTextStyle::new(&FONT_6X10, BADGE_PAIRING);
            let _ = Text::with_baseline(
                &badge_ch,
                Point::new(x + 36, 4),
                unread_style,
                Baseline::Top,
            )
            .draw(canvas);
        }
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

    let badge_x = 178;
    let badge_w = (badge_label.len() as u32) * 6 + 6;
    let _ = Rectangle::new(Point::new(badge_x, 2), Size::new(badge_w, 14))
        .into_styled(PrimitiveStyle::with_fill(badge_color))
        .draw(canvas);
    let badge_style = MonoTextStyle::new(&FONT_6X10, Rgb565::BLACK);
    let _ = Text::with_baseline(
        badge_label,
        Point::new(badge_x + 3, 4),
        badge_style,
        Baseline::Top,
    )
    .draw(canvas);

    // Battery percentage (right-aligned: 8 chars * 6px = 48px -> 268..316)
    let bat_text = match state.status.as_ref().and_then(|s| s.battery_percent) {
        Some(pct) => format!("BAT {pct:>3}%"),
        None => "BAT  --%".to_string(),
    };
    let bat_style = MonoTextStyle::new(&FONT_6X10, TEXT_PRIMARY);
    let _ =
        Text::with_baseline(&bat_text, Point::new(268, 4), bat_style, Baseline::Top).draw(canvas);
}

fn draw_status_screen(state: &AppState, canvas: &mut Canvas) {
    let label_style = MonoTextStyle::new(&FONT_6X10, TEXT_MUTED);
    let val_style = MonoTextStyle::new(&FONT_6X10, TEXT_PRIMARY);
    let small_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);

    if state.is_daemon_unreachable() {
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
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last_cmd = match (st.last_command.as_deref(), st.last_command_at) {
        (Some(cmd), Some(ts)) => format!("{cmd} ({})", format_age(now_secs, ts)),
        (Some(cmd), None) => cmd.to_string(),
        _ => "(none)".to_string(),
    };
    let state_line = match st.active_profile_name.as_deref() {
        Some(prof) if st.profile_count > 1 => {
            format!(
                "{state_str} [{}/{} {}]",
                st.active_profile_index + 1,
                st.profile_count,
                truncate_str(prof, 14)
            )
        }
        Some(prof) => format!("{state_str} [{}]", truncate_str(prof, 18)),
        None => state_str.to_string(),
    };
    let rss_part = match st.daemon_rss_kb {
        Some(kb) => format!("{:.1}M", (kb as f64) / 1024.0),
        None => "--M".to_string(),
    };
    let rssi_part = match st.wifi_rssi_dbm {
        Some(dbm) => format!("{dbm}dBm"),
        None => "--dBm".to_string(),
    };
    let sys_line = format!("{uptime}  {rss_part}  {rssi_part}");
    let (hw_label, hw_val) = match (st.expansion_cap.as_ref(), st.grove_sensor.as_ref()) {
        (Some(cap), Some(grove)) => {
            let cap_short = cap
                .name
                .strip_prefix("Cap ")
                .unwrap_or(&cap.name)
                .split(" (")
                .next()
                .unwrap_or(&cap.name);
            let grove_short = grove.device.strip_prefix("Unit ").unwrap_or(&grove.device);
            ("Cap:", format!("{cap_short} | {grove_short}"))
        }
        (Some(cap), None) => (
            "Cap:",
            cap.name
                .strip_prefix("Cap ")
                .unwrap_or(&cap.name)
                .to_string(),
        ),
        (None, Some(grove)) => ("Grove:", grove.device.clone()),
        (None, None) => ("Cap:", "None".to_string()),
    };

    let rows = [
        ("State:", truncate_str(&state_line, 40)),
        ("Gateway:", truncate_str(&gw_host, 40)),
        ("Device:", format!("{dev_id}  v{}", st.daemon_version)),
        ("Sys:", truncate_str(&sys_line, 40)),
        ("LastCmd:", truncate_str(&last_cmd, 40)),
        (hw_label, truncate_str(&hw_val, 40)),
    ];

    let mut y = 22;
    for (k, v) in rows {
        let _ = Text::with_baseline(k, Point::new(8, y), label_style, Baseline::Top).draw(canvas);
        let _ = Text::with_baseline(&v, Point::new(64, y), val_style, Baseline::Top).draw(canvas);
        y += 13;
    }

    if st.connection_state == ConnectionState::PendingApproval {
        let msg = st
            .status_message
            .as_deref()
            .unwrap_or("Run: openclaw devices approve");
        draw_alert_box(canvas, 102, BADGE_PAIRING, "Approve on Gateway:", msg);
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
    let small_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
    let _ = Text::with_baseline(
        "Connect & Pair",
        Point::new(8, 22),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    if let Some(ref st) = state.status {
        if let Some(ref prof) = st.active_profile_name {
            let tag = format!(
                "[{}/{} {}]",
                st.active_profile_index + 1,
                st.profile_count.max(1),
                truncate_str(prof, 18)
            );
            let x = (DISPLAY_WIDTH as i32) - 8 - (tag.len() as i32) * 5;
            let _ =
                Text::with_baseline(&tag, Point::new(x.max(100), 24), small_style, Baseline::Top)
                    .draw(canvas);
        }
    }

    let mut y = 37;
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
        y += 19;
    }

    if let Some(ref toast) = state.toast {
        let toast_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
        let _ = Text::with_baseline(
            &truncate_str(toast, 58),
            Point::new(8, 138),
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
        ConnectModal::QrPaste { buffer, error } => {
            draw_qr_paste_modal(canvas, buffer, error.as_deref());
        }
        ConnectModal::ConfirmQr {
            url, has_tls_pin, ..
        } => {
            draw_confirm_qr_modal(canvas, url, *has_tls_pin);
        }
        ConnectModal::MdnsDiscover {
            scanning,
            gateways,
            selected,
            error,
        } => {
            draw_mdns_discover_modal(canvas, *scanning, gateways, *selected, error.as_deref());
        }
        ConnectModal::ConfirmMdns {
            gateway,
            token_buffer,
        } => {
            draw_confirm_mdns_modal(canvas, gateway, token_buffer);
        }
        ConnectModal::ConfirmDisconnect { forget_selected } => {
            draw_disconnect_modal(canvas, *forget_selected);
        }
        ConnectModal::PromptCompose { .. } => {}
    }
}

fn draw_capabilities_screen(state: &AppState, canvas: &mut Canvas) {
    let title_style = MonoTextStyle::new(&FONT_6X10, TEXT_MUTED);
    let note_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Capabilities & Settings",
        Point::new(8, 22),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let total = CAPS_MENU_ITEMS.len();
    if total > CAPS_VISIBLE_ROWS {
        let up_ind = if state.caps_scroll > 0 { "^" } else { " " };
        let dn_ind = if state.caps_scroll + CAPS_VISIBLE_ROWS < total {
            "v"
        } else {
            " "
        };
        let scroll_txt = format!("{}/{total} {up_ind}{dn_ind}", state.caps_index + 1);
        let x = (DISPLAY_WIDTH as i32) - 8 - (scroll_txt.len() as i32) * 5;
        let _ = Text::with_baseline(&scroll_txt, Point::new(x, 24), note_style, Baseline::Top)
            .draw(canvas);
    }

    let caps = state
        .status
        .as_ref()
        .map(|s| s.capabilities.clone())
        .unwrap_or_default();
    let cam_res = state
        .status
        .as_ref()
        .map(|s| s.camera_resolution)
        .unwrap_or_default();
    let cam_qual = state
        .status
        .as_ref()
        .map(|s| s.camera_quality)
        .unwrap_or(clawzero_common::config::DEFAULT_CAMERA_QUALITY);
    let cam_rot = state
        .status
        .as_ref()
        .map(|s| s.camera_rotation)
        .unwrap_or(clawzero_common::config::DEFAULT_CAMERA_ROTATION);
    let mic_on = state
        .status
        .as_ref()
        .map(|s| s.audio_mic_enabled)
        .unwrap_or(false);
    let spkr_on = state
        .status
        .as_ref()
        .map(|s| s.audio_speaker_enabled)
        .unwrap_or(false);
    let chime_on = state
        .status
        .as_ref()
        .map(|s| s.notify_chime_enabled)
        .unwrap_or(true);
    let loc_on = state
        .status
        .as_ref()
        .map(|s| s.location_enabled)
        .unwrap_or(false);
    let sens_on = state
        .status
        .as_ref()
        .map(|s| s.sensors_enabled)
        .unwrap_or(false);
    let tts_typed = state
        .status
        .as_ref()
        .map(|s| s.tts_for_typed_prompts)
        .unwrap_or(false);

    let start = state.caps_scroll;
    let end = (start + CAPS_VISIBLE_ROWS).min(total);
    for (row_idx, idx) in (start..end).enumerate() {
        let item = CAPS_MENU_ITEMS[idx];
        let y = 39 + (row_idx as i32) * 22;
        let selected = idx == state.caps_index;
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

        let (val_text, val_color) = match idx {
            0 => (
                if caps.telemetry_enabled {
                    "[ ON]".to_string()
                } else {
                    "[OFF]".to_string()
                },
                if caps.telemetry_enabled {
                    BADGE_ONLINE
                } else {
                    TEXT_MUTED
                },
            ),
            1 => (
                if caps.camera_enabled {
                    "[ ON]".to_string()
                } else {
                    "[OFF]".to_string()
                },
                if caps.camera_enabled {
                    BADGE_ONLINE
                } else {
                    TEXT_MUTED
                },
            ),
            2 => (cam_res.as_str().to_string(), ACCENT_CYAN),
            3 => (format!("{cam_qual}"), ACCENT_CYAN),
            4 => (format!("{cam_rot} deg"), ACCENT_CYAN),
            5 => (
                if mic_on {
                    "[ ON]".to_string()
                } else {
                    "[OFF]".to_string()
                },
                if mic_on { BADGE_ONLINE } else { TEXT_MUTED },
            ),
            6 => (
                if spkr_on {
                    "[ ON]".to_string()
                } else {
                    "[OFF]".to_string()
                },
                if spkr_on { BADGE_ONLINE } else { TEXT_MUTED },
            ),
            7 => {
                if !chime_on {
                    ("[OFF]".to_string(), TEXT_MUTED)
                } else if spkr_on {
                    ("[ ON]".to_string(), BADGE_ONLINE)
                } else {
                    ("[MUT]".to_string(), BADGE_PAIRING)
                }
            }
            8 => (
                if loc_on {
                    "[ ON]".to_string()
                } else {
                    "[OFF]".to_string()
                },
                if loc_on { BADGE_ONLINE } else { TEXT_MUTED },
            ),
            9 => ("[RUN]".to_string(), ACCENT_CYAN),
            10 => (
                if sens_on {
                    "[ ON]".to_string()
                } else {
                    "[OFF]".to_string()
                },
                if sens_on { BADGE_ONLINE } else { TEXT_MUTED },
            ),
            11 => ("[RUN]".to_string(), ACCENT_CYAN),
            12 => (
                if tts_typed {
                    "[ ON]".to_string()
                } else {
                    "[OFF]".to_string()
                },
                if tts_typed { BADGE_ONLINE } else { TEXT_MUTED },
            ),
            _ => (String::new(), TEXT_MUTED),
        };
        let val_x = (DISPLAY_WIDTH as i32) - 10 - (val_text.len() as i32) * 6;
        let val_style = MonoTextStyle::new(&FONT_6X10, val_color);
        let _ = Text::with_baseline(&val_text, Point::new(val_x, y), val_style, Baseline::Top)
            .draw(canvas);
    }

    let _ = Text::with_baseline(
        "Note: Linux nodes require gateway.nodes.commands.allow",
        Point::new(8, 132),
        note_style,
        Baseline::Top,
    )
    .draw(canvas);
    let _ = Text::with_baseline(
        "on the OpenClaw Gateway to invoke these commands.",
        Point::new(8, 143),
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

fn draw_qr_paste_modal(canvas: &mut Canvas, buffer: &str, error: Option<&str>) {
    let box_rect = Rectangle::new(Point::new(12, 32), Size::new(DISPLAY_WIDTH - 24, 108));
    let _ = box_rect
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(PANEL_BG)
                .stroke_color(ACCENT_CYAN)
                .stroke_width(1)
                .build(),
        )
        .draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, ACCENT_CYAN);
    let _ = Text::with_baseline(
        "Paste openclaw qr Setup Code",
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
        "Enter: Decode   Bksp: Del   ESC: Cancel",
        Point::new(20, 124),
        hint_style,
        Baseline::Top,
    )
    .draw(canvas);
}

fn draw_confirm_qr_modal(canvas: &mut Canvas, url: &str, has_tls_pin: bool) {
    let box_rect = Rectangle::new(Point::new(14, 34), Size::new(DISPLAY_WIDTH - 28, 102));
    let _ = box_rect
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(PANEL_BG)
                .stroke_color(BADGE_ONLINE)
                .stroke_width(1)
                .build(),
        )
        .draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, BADGE_ONLINE);
    let _ = Text::with_baseline(
        "QR Decoded — Confirm Pairing",
        Point::new(22, 42),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let val_style = MonoTextStyle::new(&FONT_6X10, TEXT_PRIMARY);
    let _ = Text::with_baseline(
        &truncate_str(url, 44),
        Point::new(22, 62),
        val_style,
        Baseline::Top,
    )
    .draw(canvas);

    let pin_text = if has_tls_pin {
        "TLS Pin: SHA-256 pinned"
    } else {
        "TLS Pin: system roots / LAN"
    };
    let pin_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
    let _ =
        Text::with_baseline(pin_text, Point::new(22, 82), pin_style, Baseline::Top).draw(canvas);

    let hint_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Enter: Pair now   ESC: Cancel",
        Point::new(22, 118),
        hint_style,
        Baseline::Top,
    )
    .draw(canvas);
}

fn draw_mdns_discover_modal(
    canvas: &mut Canvas,
    scanning: bool,
    gateways: &[DiscoveredGateway],
    selected: usize,
    error: Option<&str>,
) {
    let box_rect = Rectangle::new(Point::new(10, 26), Size::new(DISPLAY_WIDTH - 20, 120));
    let _ = box_rect
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(PANEL_BG)
                .stroke_color(ACCENT_CYAN)
                .stroke_width(1)
                .build(),
        )
        .draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, ACCENT_CYAN);
    let title = if scanning {
        "Discovering LAN Gateways..."
    } else {
        "LAN Gateways (_openclaw-gw)"
    };
    let _ = Text::with_baseline(title, Point::new(18, 34), title_style, Baseline::Top).draw(canvas);

    let body_style = MonoTextStyle::new(&FONT_5X8, TEXT_PRIMARY);
    if scanning {
        let _ = Text::with_baseline(
            "Browsing _openclaw-gw._tcp.local. (2.5s)...",
            Point::new(18, 58),
            body_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else if let Some(err) = error {
        let err_style = MonoTextStyle::new(&FONT_5X8, BADGE_OFFLINE);
        let _ = Text::with_baseline(
            &truncate_str(err, 52),
            Point::new(18, 58),
            err_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else if gateways.is_empty() {
        let _ = Text::with_baseline(
            "No OpenClaw Gateways found on LAN.",
            Point::new(18, 58),
            body_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else {
        let mut y = 50;
        for (idx, gw) in gateways.iter().take(4).enumerate() {
            let is_sel = idx == selected;
            if is_sel {
                let _ = Rectangle::new(Point::new(14, y - 2), Size::new(DISPLAY_WIDTH - 28, 18))
                    .into_styled(PrimitiveStyle::with_fill(SEL_BG))
                    .draw(canvas);
            }
            let prefix = if is_sel { "> " } else { "  " };
            let line = format!(
                "{prefix}{} ({}:{})",
                truncate_str(&gw.display_name, 16),
                gw.resolved_ip,
                gw.port
            );
            let st = MonoTextStyle::new(&FONT_5X8, if is_sel { ACCENT_CYAN } else { TEXT_PRIMARY });
            let _ = Text::with_baseline(
                &truncate_str(&line, 54),
                Point::new(16, y),
                st,
                Baseline::Top,
            )
            .draw(canvas);
            y += 20;
        }
    }

    let hint_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "F/X:Move   Enter:Inspect   ESC:Cancel",
        Point::new(18, 134),
        hint_style,
        Baseline::Top,
    )
    .draw(canvas);
}

fn draw_confirm_mdns_modal(canvas: &mut Canvas, gw: &DiscoveredGateway, token_buffer: &str) {
    let box_rect = Rectangle::new(Point::new(10, 24), Size::new(DISPLAY_WIDTH - 20, 124));
    let _ = box_rect
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(PANEL_BG)
                .stroke_color(BADGE_PAIRING)
                .stroke_width(1)
                .build(),
        )
        .draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, BADGE_PAIRING);
    let _ = Text::with_baseline(
        &truncate_str(&format!("Confirm: {}", gw.display_name), 44),
        Point::new(18, 30),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let info_style = MonoTextStyle::new(&FONT_5X8, TEXT_PRIMARY);
    let _ = Text::with_baseline(
        &truncate_str(&format!("URL: {}", gw.url), 54),
        Point::new(18, 46),
        info_style,
        Baseline::Top,
    )
    .draw(canvas);

    let fp_str = match gw.tls_fingerprint.as_deref() {
        Some(fp) => format!("TLS SHA256: {}..{}", &fp[..12], &fp[fp.len() - 8..]),
        None if gw.tls => "TLS: system roots (no pin)".to_string(),
        None => "Transport: LAN plaintext ws://".to_string(),
    };
    let fp_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
    let _ = Text::with_baseline(&fp_str, Point::new(18, 58), fp_style, Baseline::Top).draw(canvas);

    let tok_label = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Optional shared token (leave blank if none):",
        Point::new(18, 76),
        tok_label,
        Baseline::Top,
    )
    .draw(canvas);

    let input_rect = Rectangle::new(Point::new(18, 88), Size::new(DISPLAY_WIDTH - 36, 18));
    let _ = input_rect
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(BG_COLOR)
                .stroke_color(BORDER_COLOR)
                .stroke_width(1)
                .build(),
        )
        .draw(canvas);

    let masked: String = "*".repeat(token_buffer.len().min(36));
    let input_style = MonoTextStyle::new(&FONT_6X10, TEXT_PRIMARY);
    let _ = Text::with_baseline(
        &format!("{masked}_"),
        Point::new(22, 92),
        input_style,
        Baseline::Top,
    )
    .draw(canvas);

    let hint_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Enter:Confirm Pair   Bksp:Del   ESC:Cancel",
        Point::new(18, 134),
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

fn draw_messages_screen(state: &AppState, canvas: &mut Canvas) {
    if let Some(entry) = state.active_message() {
        draw_message_detail(entry, state.detail_scroll, canvas);
        return;
    }

    let hdr_style = MonoTextStyle::new(&FONT_6X10, TEXT_MUTED);
    let small_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let unread = state.unread_notifications();
    let header = if unread > 0 {
        format!("Messages ({} / {unread} new)", state.notifications.len())
    } else {
        format!("Messages ({})", state.notifications.len())
    };
    let _ = Text::with_baseline(&header, Point::new(8, 22), hdr_style, Baseline::Top).draw(canvas);
    let awaiting = state
        .status
        .as_ref()
        .map(|s| s.awaiting_reply)
        .unwrap_or(false);
    let op_awaiting_approval = state
        .status
        .as_ref()
        .map(|s| s.operator_state == OperatorState::AwaitingApproval)
        .unwrap_or(false);
    let voice_state = state
        .status
        .as_ref()
        .map(|s| s.voice_state)
        .unwrap_or(VoiceState::Idle);
    let ptt_elapsed_ms = state.status.as_ref().map(|s| s.ptt_elapsed_ms).unwrap_or(0);
    let voice_error = state.status.as_ref().and_then(|s| s.voice_error.as_deref());

    if voice_state == VoiceState::Recording {
        let secs = (ptt_elapsed_ms as f32) / 1000.0;
        let rec_txt = format!("REC {secs:04.1}s [Rel=Send Esc=Stop]");
        let rec_style = MonoTextStyle::new(&FONT_5X8, BADGE_OFFLINE);
        let _ = Text::with_baseline(&rec_txt, Point::new(146, 24), rec_style, Baseline::Top)
            .draw(canvas);
    } else if voice_state == VoiceState::Transcribing {
        let tr_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
        let _ = Text::with_baseline(
            "Transcribing...",
            Point::new(236, 24),
            tr_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else if voice_state == VoiceState::Speaking {
        let spk_style = MonoTextStyle::new(&FONT_5X8, BADGE_ONLINE);
        let _ = Text::with_baseline(
            "Speaking... [Esc=Stop]",
            Point::new(200, 24),
            spk_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else if op_awaiting_approval {
        let warn_style = MonoTextStyle::new(&FONT_5X8, BADGE_PAIRING);
        let _ = Text::with_baseline(
            "Approve operator on GW",
            Point::new(146, 24),
            warn_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else if awaiting {
        let think_style = MonoTextStyle::new(&FONT_5X8, ACCENT_CYAN);
        let _ = Text::with_baseline(
            "Thinking...",
            Point::new(196, 24),
            think_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else if let Some(err) = voice_error {
        let err_style = MonoTextStyle::new(&FONT_5X8, BADGE_OFFLINE);
        let _ = Text::with_baseline(
            &truncate_str(err, 32),
            Point::new(150, 24),
            err_style,
            Baseline::Top,
        )
        .draw(canvas);
    }
    if !state.notifications.is_empty()
        && !op_awaiting_approval
        && voice_state == VoiceState::Idle
        && voice_error.is_none()
    {
        let _ = Text::with_baseline(
            "[Del:Clear]",
            Point::new(258, 24),
            small_style,
            Baseline::Top,
        )
        .draw(canvas);
    }

    if state.notifications.is_empty() {
        let (title, body) = if op_awaiting_approval {
            ("Approve operator on GW", "Run: openclaw devices approve")
        } else {
            (
                "No messages yet",
                "Press P to prompt OpenClaw, or await alerts.",
            )
        };
        draw_alert_box(
            canvas,
            52,
            if op_awaiting_approval {
                BADGE_PAIRING
            } else {
                BORDER_COLOR
            },
            title,
            body,
        );
    } else {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let start = state.msgs_scroll;
        let end = (start + MSGS_VISIBLE_ROWS).min(state.notifications.len());
        for (row_idx, idx) in (start..end).enumerate() {
            let entry = &state.notifications[idx];
            let y = 36 + (row_idx as i32) * 23;
            let selected = idx == state.msgs_index;
            if selected {
                let _ = Rectangle::new(Point::new(6, y - 1), Size::new(DISPLAY_WIDTH - 12, 20))
                    .into_styled(PrimitiveStyle::with_fill(SEL_BG))
                    .draw(canvas);
            }

            let is_outgoing = entry.direction == MessageDirection::Outgoing;
            if is_outgoing {
                let out_style = MonoTextStyle::new(&FONT_6X10, BADGE_ONLINE);
                let _ = Text::with_baseline(">", Point::new(10, y + 4), out_style, Baseline::Top)
                    .draw(canvas);
            } else {
                // Unread marker (*)
                if !entry.read {
                    let unread_style = MonoTextStyle::new(&FONT_6X10, ACCENT_CYAN);
                    let _ = Text::with_baseline(
                        "*",
                        Point::new(10, y + 4),
                        unread_style,
                        Baseline::Top,
                    )
                    .draw(canvas);
                }

                // Priority marker (! for timeSensitive, - for passive)
                let (prio_ch, prio_color) = match entry.priority {
                    NotificationPriority::TimeSensitive => ("!", BADGE_OFFLINE),
                    NotificationPriority::Passive => ("-", TEXT_MUTED),
                    NotificationPriority::Active => (" ", TEXT_MUTED),
                };
                if prio_ch != " " {
                    let p_style = MonoTextStyle::new(&FONT_6X10, prio_color);
                    let _ =
                        Text::with_baseline(prio_ch, Point::new(18, y + 4), p_style, Baseline::Top)
                            .draw(canvas);
                }
            }

            let row_label = if is_outgoing {
                let preview = entry.body.replace('\n', " ");
                format!("You: {preview}")
            } else if entry.title == "OpenClaw" && !entry.body.is_empty() {
                let preview = entry.body.replace('\n', " ");
                format!("OpenClaw: {preview}")
            } else {
                entry.title.clone()
            };

            let title_color = if selected {
                ACCENT_CYAN
            } else if is_outgoing || !entry.read {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            };
            let title_style = MonoTextStyle::new(&FONT_6X10, title_color);
            let _ = Text::with_baseline(
                &truncate_str(&row_label, 38),
                Point::new(28, y + 4),
                title_style,
                Baseline::Top,
            )
            .draw(canvas);

            // Compact age right-aligned
            let age = format_age(now_secs, entry.timestamp_secs);
            let age_x = (DISPLAY_WIDTH as i32) - 10 - (age.len() as i32) * 5;
            let _ = Text::with_baseline(&age, Point::new(age_x, y + 6), small_style, Baseline::Top)
                .draw(canvas);
        }
    }

    if let ConnectModal::PromptCompose {
        ref buffer,
        ref error,
    } = state.modal
    {
        draw_prompt_compose_modal(canvas, buffer, error.as_deref());
    }
}

fn draw_prompt_compose_modal(canvas: &mut Canvas, buffer: &str, error: Option<&str>) {
    let rect = Rectangle::new(Point::new(12, 26), Size::new(DISPLAY_WIDTH - 24, 118));
    let box_style = PrimitiveStyleBuilder::new()
        .fill_color(PANEL_BG)
        .stroke_color(ACCENT_CYAN)
        .stroke_width(1)
        .build();
    let _ = rect.into_styled(box_style).draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, ACCENT_CYAN);
    let count_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let _ = Text::with_baseline(
        "Prompt OpenClaw",
        Point::new(20, 32),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);
    let count_txt = format!("{}/{}", buffer.chars().count(), MAX_PROMPT_INPUT_LEN);
    let count_x = (DISPLAY_WIDTH as i32) - 20 - (count_txt.len() as i32) * 5;
    let _ = Text::with_baseline(
        &count_txt,
        Point::new(count_x, 34),
        count_style,
        Baseline::Top,
    )
    .draw(canvas);

    let input_rect = Rectangle::new(Point::new(20, 46), Size::new(DISPLAY_WIDTH - 40, 68));
    let _ = input_rect
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(BG_COLOR)
                .stroke_color(BORDER_COLOR)
                .stroke_width(1)
                .build(),
        )
        .draw(canvas);

    let with_cursor = format!("{buffer}_");
    let wrapped = wrap_text(&with_cursor, 52);
    let visible_lines = 6usize;
    let skip = wrapped.len().saturating_sub(visible_lines);
    let input_style = MonoTextStyle::new(&FONT_5X8, TEXT_PRIMARY);
    for (i, line) in wrapped.iter().skip(skip).take(visible_lines).enumerate() {
        let _ = Text::with_baseline(
            line,
            Point::new(24, 50 + (i as i32) * 10),
            input_style,
            Baseline::Top,
        )
        .draw(canvas);
    }

    if let Some(err) = error {
        let err_style = MonoTextStyle::new(&FONT_5X8, BADGE_OFFLINE);
        let _ = Text::with_baseline(
            &truncate_str(err, 54),
            Point::new(20, 120),
            err_style,
            Baseline::Top,
        )
        .draw(canvas);
    } else {
        let _ = Text::with_baseline(
            "Enter: Send   Bksp: Delete   ESC: Cancel",
            Point::new(20, 120),
            count_style,
            Baseline::Top,
        )
        .draw(canvas);
    }
}

fn draw_message_detail(
    entry: &clawzero_common::ipc::NotificationEntry,
    scroll: usize,
    canvas: &mut Canvas,
) {
    let title_style = MonoTextStyle::new(&FONT_6X10, ACCENT_CYAN);
    let meta_style = MonoTextStyle::new(&FONT_5X8, TEXT_MUTED);
    let body_style = MonoTextStyle::new(&FONT_5X8, TEXT_PRIMARY);

    // Wrapped title (up to 2 lines, 50 cols at 6px = 300px)
    let title_lines = wrap_text(&entry.title, 50);
    let title_shown = title_lines.len().min(2);
    for (i, line) in title_lines.iter().take(title_shown).enumerate() {
        let _ = Text::with_baseline(
            line,
            Point::new(8, 22 + (i as i32) * 11),
            title_style,
            Baseline::Top,
        )
        .draw(canvas);
    }

    let meta_y = 22 + (title_shown as i32) * 11 + 2;
    let (prio_tag, prio_color) = if entry.direction == MessageDirection::Outgoing {
        ("[SENT]", ACCENT_CYAN)
    } else {
        match entry.priority {
            NotificationPriority::TimeSensitive => ("[URGENT]", BADGE_OFFLINE),
            NotificationPriority::Active => ("[ACTIVE]", BADGE_ONLINE),
            NotificationPriority::Passive => ("[PASSIVE]", TEXT_MUTED),
        }
    };
    let _ = Text::with_baseline(
        prio_tag,
        Point::new(8, meta_y),
        MonoTextStyle::new(&FONT_5X8, prio_color),
        Baseline::Top,
    )
    .draw(canvas);

    let utc_hms = format_utc_hms(entry.timestamp_secs);
    let body_lines = wrap_text(&entry.body, DETAIL_BODY_MAX_COLS);
    let total_lines = body_lines.len().max(1);
    let clamped_scroll = scroll.min(total_lines.saturating_sub(DETAIL_BODY_VISIBLE_LINES));
    let meta_right = format!("UTC {utc_hms}  {}/{}", clamped_scroll + 1, total_lines);
    let _ = Text::with_baseline(
        &meta_right,
        Point::new(64, meta_y),
        meta_style,
        Baseline::Top,
    )
    .draw(canvas);

    let div_y = meta_y + 11;
    let _ = Line::new(
        Point::new(8, div_y),
        Point::new(DISPLAY_WIDTH as i32 - 9, div_y),
    )
    .into_styled(PrimitiveStyle::with_stroke(BORDER_COLOR, 1))
    .draw(canvas);

    let body_y = div_y + 4;
    let max_body_rows = ((FOOTER_Y - body_y) / 10).max(1) as usize;
    let visible_rows = max_body_rows.min(DETAIL_BODY_VISIBLE_LINES);
    for (i, line) in body_lines
        .iter()
        .skip(clamped_scroll)
        .take(visible_rows)
        .enumerate()
    {
        let _ = Text::with_baseline(
            line,
            Point::new(8, body_y + (i as i32) * 10),
            body_style,
            Baseline::Top,
        )
        .draw(canvas);
    }
}

fn format_age(now_secs: u64, ts_secs: u64) -> String {
    let diff = now_secs.saturating_sub(ts_secs);
    if diff < 60 {
        "now".to_string()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86_400 {
        format!("{}h", diff / 3600)
    } else {
        format!("{}d", diff / 86_400)
    }
}

fn format_utc_hms(ts_secs: u64) -> String {
    let secs_of_day = ts_secs % 86_400;
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let s = secs_of_day % 60;
    format!("{h:02}:{m:02}:{s:02}")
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

fn draw_help_overlay(canvas: &mut Canvas) {
    let rect = Rectangle::new(Point::new(14, 20), Size::new(DISPLAY_WIDTH - 28, 132));
    let box_style = PrimitiveStyleBuilder::new()
        .fill_color(PANEL_BG)
        .stroke_color(ACCENT_CYAN)
        .stroke_width(1)
        .build();
    let _ = rect.into_styled(box_style).draw(canvas);

    let title_style = MonoTextStyle::new(&FONT_6X10, ACCENT_CYAN);
    let key_style = MonoTextStyle::new(&FONT_5X8, BADGE_PAIRING);
    let desc_style = MonoTextStyle::new(&FONT_5X8, TEXT_PRIMARY);

    let _ = Text::with_baseline(
        "Keymap Cheat-Sheet",
        Point::new(22, 25),
        title_style,
        Baseline::Top,
    )
    .draw(canvas);

    let entries = [
        ("1-4", "Jump to Tab (Stat/Conn/Caps/Msgs)"),
        ("Z / C", "Previous / Next Tab"),
        ("F / X", "Move Selection / Scroll Body"),
        ("Enter", "Select / Toggle / Open Message"),
        ("P", "Prompt OpenClaw (on 4:Msgs)"),
        ("Del", "Clear All Messages (on 4:Msgs)"),
        ("H / ?", "Toggle This Keymap Help"),
        ("ESC", "Back / Dismiss / Exit to Launcher"),
    ];

    let mut y = 41;
    for (k, d) in entries {
        let _ = Text::with_baseline(k, Point::new(24, y), key_style, Baseline::Top).draw(canvas);
        let _ = Text::with_baseline(d, Point::new(62, y), desc_style, Baseline::Top).draw(canvas);
        y += 13;
    }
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

    let hint = if state.show_help {
        "Press ESC, H, ?, or Enter to close help"
    } else {
        match state.modal {
            ConnectModal::ManualUrl { .. } | ConnectModal::QrPaste { .. } => {
                "Type text   Enter:Submit   Bksp:Del   ESC:Back"
            }
            ConnectModal::ConfirmQr { .. } => "Enter:Confirm Pair   ESC:Cancel",
            ConnectModal::MdnsDiscover { .. } => "F/X:Move   Enter:Inspect   ESC:Cancel",
            ConnectModal::ConfirmMdns { .. } => "Optional token   Enter:Confirm   ESC:Cancel",
            ConnectModal::ConfirmDisconnect { .. } => "F/X:Option   Enter:Confirm   ESC:Cancel",
            ConnectModal::PromptCompose { .. } => {
                "Type prompt   Enter:Send   Bksp:Del   ESC:Cancel"
            }
            ConnectModal::None => match state.screen {
                Screen::Messages if state.active_message_id.is_some() => {
                    "F/X:Scroll   ESC:Back to Messages"
                }
                Screen::Messages => {
                    let stt_on = state
                        .status
                        .as_ref()
                        .map(|s| s.stt_configured)
                        .unwrap_or(false);
                    if stt_on {
                        "Z/C:Tab F/X:Sel P:Type Hold Space:Talk"
                    } else {
                        "Z/C:Tab F/X:Sel Enter:Open P:Prompt H:Help"
                    }
                }
                _ => "Z/C:Tab F/X:Move Enter:Sel H:Help ESC:Exit",
            },
        }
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

        for screen in [
            Screen::Status,
            Screen::Connect,
            Screen::Capabilities,
            Screen::Messages,
        ] {
            state.screen = screen;
            render_app(&state, &mut canvas);
            assert!(canvas.non_zero_pixels() > 100);
        }

        // Also render populated Messages list + detail view with unread badge.
        state.apply_notifications(vec![clawzero_common::ipc::NotificationEntry {
            id: 1,
            title: "Deploy Succeeded".to_string(),
            body: "Release v0.2.0 deployed cleanly to production.".to_string(),
            priority: NotificationPriority::TimeSensitive,
            delivery: clawzero_common::ipc::NotificationDelivery::Overlay,
            timestamp_secs: 1_700_000_000,
            read: false,
            direction: clawzero_common::ipc::MessageDirection::Incoming,
        }]);
        state.screen = Screen::Messages;
        render_app(&state, &mut canvas);
        assert!(canvas.non_zero_pixels() > 100);

        state.active_message_id = Some(1);
        render_app(&state, &mut canvas);
        assert!(canvas.non_zero_pixels() > 100);

        // Also verify help overlay renders cleanly without panic
        state.show_help = true;
        render_app(&state, &mut canvas);
        assert!(canvas.non_zero_pixels() > 100);

        // Also verify 1:Stat with both Expansion Cap and Grove Unit ENV III, and Grove-only
        state.show_help = false;
        state.screen = Screen::Status;
        if let Some(ref mut st) = state.status {
            st.grove_sensor = Some(clawzero_common::ipc::GroveSensorInfo {
                device: "Unit ENV III".to_string(),
                sensors: vec!["sht30".to_string(), "qmp6988".to_string()],
                i2c_bus: "/dev/i2c-1".to_string(),
                probed_at: 1_700_000_000,
            });
            st.expansion_cap = Some(clawzero_common::ipc::ExpansionCapInfo {
                id: "cap-lora-1262".to_string(),
                name: "Cap LoRa-1262 (GNSS)".to_string(),
                gnss_present: true,
                i2c_expander_0x43: false,
                uart_device: "/dev/ttyS0".to_string(),
                probed_at: 1_700_000_000,
            });
        }
        render_app(&state, &mut canvas);
        assert!(canvas.non_zero_pixels() > 100);

        if let Some(ref mut st) = state.status {
            st.expansion_cap = None;
            st.awaiting_reply = true;
        }
        render_app(&state, &mut canvas);
        assert!(canvas.non_zero_pixels() > 100);

        // Also verify 4:Msgs with Outgoing + Incoming + Thinking... + PromptCompose modal
        state.screen = Screen::Messages;
        state.active_message_id = None;
        state.apply_notifications(vec![
            clawzero_common::ipc::NotificationEntry {
                id: 2,
                title: "OpenClaw".to_string(),
                body: "All systems nominal.".to_string(),
                priority: NotificationPriority::Active,
                delivery: clawzero_common::ipc::NotificationDelivery::Auto,
                timestamp_secs: 1_700_000_010,
                read: false,
                direction: clawzero_common::ipc::MessageDirection::Incoming,
            },
            clawzero_common::ipc::NotificationEntry {
                id: 1,
                title: "You".to_string(),
                body: "Status check?".to_string(),
                priority: NotificationPriority::Active,
                delivery: clawzero_common::ipc::NotificationDelivery::Auto,
                timestamp_secs: 1_700_000_000,
                read: true,
                direction: clawzero_common::ipc::MessageDirection::Outgoing,
            },
        ]);
        render_app(&state, &mut canvas);
        assert!(canvas.non_zero_pixels() > 100);

        state.modal = ConnectModal::PromptCompose {
            buffer: "Check battery and temperature".to_string(),
            error: None,
        };
        render_app(&state, &mut canvas);
        assert!(canvas.non_zero_pixels() > 100);
    }

    #[test]
    #[ignore]
    fn export_store_screenshots_ppm() {
        let out_dir = std::env::var("CLAWZERO_SCREENSHOT_OUT_DIR")
            .unwrap_or_else(|_| "docs/screenshots".to_string());
        std::fs::create_dir_all(&out_dir).expect("create screenshot output dir");

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1_735_560_000);

        let mut canvas = Canvas::new();
        let mut state = AppState::new();
        state.apply_status(NodeStatus {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            device_id: Some("7a4f91c208e53b1094d62c8e1f03ab42".to_string()),
            uptime_secs: 5120,
            connection_state: ConnectionState::Connected,
            status_message: Some("Connected to OpenClaw Gateway".to_string()),
            gateway_url: Some("wss://openclaw.example.com".to_string()),
            capabilities: clawzero_common::config::CapabilityConfig {
                telemetry_enabled: true,
                camera_enabled: true,
            },
            audio_mic_enabled: false,
            audio_speaker_enabled: true,
            notify_chime_enabled: true,
            location_enabled: false,
            expansion_cap: Some(clawzero_common::ipc::ExpansionCapInfo {
                id: "cap-lora-1262".to_string(),
                name: "Cap LoRa-1262 (GNSS)".to_string(),
                gnss_present: true,
                i2c_expander_0x43: false,
                uart_device: "/dev/ttyS0".to_string(),
                probed_at: now_secs.saturating_sub(120),
            }),
            battery_percent: Some(84),
            last_command: Some("device.status".to_string()),
            unread_notifications: 2,
            ..NodeStatus::default()
        });
        state.apply_notifications(vec![
            clawzero_common::ipc::NotificationEntry {
                id: 3,
                title: "Build Pipeline Complete".to_string(),
                body: "ARM64 release artifact passed all Store policy checks.".to_string(),
                priority: NotificationPriority::TimeSensitive,
                delivery: clawzero_common::ipc::NotificationDelivery::Overlay,
                timestamp_secs: now_secs.saturating_sub(45),
                read: false,
                direction: clawzero_common::ipc::MessageDirection::Incoming,
            },
            clawzero_common::ipc::NotificationEntry {
                id: 2,
                title: "Gateway Sync Ready".to_string(),
                body: "Node telemetry and opt-in capabilities registered.".to_string(),
                priority: NotificationPriority::Active,
                delivery: clawzero_common::ipc::NotificationDelivery::Auto,
                timestamp_secs: now_secs.saturating_sub(420),
                read: false,
                direction: clawzero_common::ipc::MessageDirection::Incoming,
            },
            clawzero_common::ipc::NotificationEntry {
                id: 1,
                title: "Nightly Backup Finished".to_string(),
                body: "All snapshots verified with zero errors.".to_string(),
                priority: NotificationPriority::Passive,
                delivery: clawzero_common::ipc::NotificationDelivery::System,
                timestamp_secs: now_secs.saturating_sub(3_900),
                read: true,
                direction: clawzero_common::ipc::MessageDirection::Incoming,
            },
        ]);

        let write_ppm = |canvas: &Canvas, filename: &str| {
            let rgb = canvas.to_rgb888();
            let mut ppm = format!("P6\n{DISPLAY_WIDTH} {DISPLAY_HEIGHT}\n255\n").into_bytes();
            ppm.extend_from_slice(&rgb);
            std::fs::write(std::path::Path::new(&out_dir).join(filename), ppm)
                .expect("write ppm screenshot");
        };

        // 1:Stat
        state.screen = Screen::Status;
        render_app(&state, &mut canvas);
        write_ppm(&canvas, "status.ppm");

        // 2:Conn
        state.screen = Screen::Connect;
        render_app(&state, &mut canvas);
        write_ppm(&canvas, "connect.ppm");

        // 3:Caps (scrolled to show camera rotation + opt-in audio & location rows + scroll indicator)
        state.screen = Screen::Capabilities;
        state.caps_index = 6;
        state.caps_scroll = 5;
        render_app(&state, &mut canvas);
        write_ppm(&canvas, "capabilities.ppm");

        // 4:Msgs (notifications list with unread * and ! priority indicators)
        state.screen = Screen::Messages;
        state.msgs_index = 0;
        state.active_message_id = None;
        render_app(&state, &mut canvas);
        write_ppm(&canvas, "messages.ppm");
    }
}
