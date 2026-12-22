#[cfg(all(feature = "device", target_os = "linux"))]
use std::path::PathBuf;
#[cfg(all(feature = "device", target_os = "linux"))]
use std::time::Duration;

#[cfg(all(feature = "device", target_os = "linux"))]
use clawzero_common::ipc::{IpcResponse, NodeStatus};
#[cfg(all(feature = "device", target_os = "linux"))]
use clawzero_common::ipc_client::IpcClient;
#[cfg(all(feature = "device", target_os = "linux"))]
use evdev::{Device, EventType, Key};
#[cfg(all(feature = "device", target_os = "linux"))]
use framebuffer::Framebuffer;
#[cfg(all(feature = "device", target_os = "linux"))]
use tokio::signal::unix::{signal, SignalKind};
#[cfg(all(feature = "device", target_os = "linux"))]
use tokio::sync::mpsc;

#[cfg(all(feature = "device", target_os = "linux"))]
use crate::app::{AppState, UiAction, UiEvent};
#[cfg(all(feature = "device", target_os = "linux"))]
use crate::render::render_app;
#[cfg(all(feature = "device", target_os = "linux"))]
use crate::surface::Canvas;

#[cfg(all(feature = "device", target_os = "linux"))]
const FB_DEV_ENV: &str = "CLAWZERO_FB_DEV";
#[cfg(all(feature = "device", target_os = "linux"))]
const KEYBOARD_DEV_ENV: &str = "CLAWZERO_KEYBOARD_DEV";

/// Auto-detect the Cardputer Zero keyboard (`tca8418c`), avoiding `vc4-hdmi` and `gpio_ir_recv`.
#[cfg(all(feature = "device", target_os = "linux"))]
fn discover_keyboard() -> Option<Device> {
    if let Ok(explicit) = std::env::var(KEYBOARD_DEV_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            if let Ok(dev) = Device::open(trimmed) {
                return Some(dev);
            }
        }
    }

    let entries = std::fs::read_dir("/dev/input").ok()?;
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("event"))
                .unwrap_or(false)
        })
        .collect();
    paths.sort();

    let mut best: Option<(u8, Device)> = None;
    for path in paths {
        let Ok(dev) = Device::open(&path) else {
            continue;
        };
        let name = dev.name().unwrap_or("").to_ascii_lowercase();
        let Some(keys) = dev.supported_keys() else {
            continue;
        };
        let has_esc = keys.contains(Key::KEY_ESC);
        let has_enter = keys.contains(Key::KEY_ENTER);
        let has_alpha = keys.contains(Key::KEY_A) && keys.contains(Key::KEY_Z);

        // Score candidates:
        // 3 = Cardputer Zero TCA8418 matrix keyboard controller
        // 2 = Full alphanumeric keyboard (excluding HDMI CEC / IR receiver)
        // 1 = Fallback device supporting ESC + ENTER
        let score = if name.contains("tca8418") {
            3
        } else if has_alpha
            && has_enter
            && !name.contains("hdmi")
            && !name.contains("gpio_ir")
            && !name.contains("headphone")
        {
            2
        } else if has_esc && has_enter {
            1
        } else {
            0
        };

        if score > 0 && best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, dev));
            if score == 3 {
                break;
            }
        }
    }

    best.map(|(_, dev)| dev)
}

#[cfg(all(feature = "device", target_os = "linux"))]
pub async fn run_device(client: IpcClient) {
    let fb_path = std::env::var(FB_DEV_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/dev/fb0".to_string());

    let mut fb = match Framebuffer::new(&fb_path) {
        Ok(fb) => fb,
        Err(err) => {
            eprintln!("clawzero-ui: failed to open framebuffer {fb_path}: {err}");
            std::process::exit(1);
        }
    };

    let fb_w = fb.var_screen_info.xres;
    let fb_h = fb.var_screen_info.yres;
    let bpp = fb.var_screen_info.bits_per_pixel;
    let stride = fb.fix_screen_info.line_length;
    let mut fb_frame = vec![0u8; (stride * fb_h) as usize];

    // Spawn dedicated evdev reader thread so blocking reads never stall SIGTERM or IPC.
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<UiEvent>();
    if let Some(mut kb) = discover_keyboard() {
        std::thread::spawn(move || {
            let mut shift_held = false;
            loop {
                match kb.fetch_events() {
                    Ok(events) => {
                        for ev in events {
                            if ev.event_type() != EventType::KEY {
                                continue;
                            }
                            let key = Key::new(ev.code());
                            if matches!(key, Key::KEY_LEFTSHIFT | Key::KEY_RIGHTSHIFT) {
                                shift_held = ev.value() != 0;
                                continue;
                            }
                            // 1 = press, 2 = repeat
                            if ev.value() == 1 || ev.value() == 2 {
                                if let Some(ui_ev) = map_evdev_key(key, shift_held) {
                                    if ev_tx.send(ui_ev).is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });
    } else {
        eprintln!("clawzero-ui: warning: no keyboard evdev device found");
    }

    // Background 1s IPC status poller.
    let (status_tx, mut status_rx) = mpsc::channel::<Result<NodeStatus, String>>(4);
    let poll_client = client.clone().with_timeout(Duration::from_millis(500));
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        loop {
            ticker.tick().await;
            let res = poll_client.status().await.map_err(|e| e.to_string());
            if status_tx.send(res).await.is_err() {
                break;
            }
        }
    });

    let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");

    let mut app = AppState::new();
    let mut canvas = Canvas::new();
    let action_client = client.with_timeout(Duration::from_secs(2));

    // Initial render
    render_app(&app, &mut canvas);
    canvas.write_to_fb_slice(&mut fb_frame, fb_w, fb_h, bpp, stride);
    fb.write_frame(&fb_frame);

    loop {
        let mut dirty = false;

        tokio::select! {
            _ = sigterm.recv() => {
                // APPLaunch long-press ESC sends SIGTERM: exit 0 cleanly without stopping daemon.
                break;
            }
            _ = tokio::signal::ctrl_c() => {
                break;
            }
            Some(update) = status_rx.recv() => {
                match update {
                    Ok(status) => app.apply_status(status),
                    Err(err) => app.apply_daemon_error(err),
                }
                dirty = true;
            }
            Some(ev) = ev_rx.recv() => {
                match app.handle_event(ev) {
                    UiAction::None => {}
                    UiAction::Quit => break,
                    UiAction::StartPairing { gateway_url } => {
                        match action_client
                            .start_pairing(None, Some(gateway_url), None)
                            .await
                        {
                            Ok(IpcResponse::Ok { message }) => {
                                app.set_toast(message.unwrap_or_else(|| "Pairing started".to_string()));
                            }
                            Ok(IpcResponse::Error { message, .. }) => app.set_toast(message),
                            Ok(_) => {}
                            Err(err) => app.set_toast(format!("IPC error: {err}")),
                        }
                    }
                    UiAction::Disconnect { forget } => {
                        match action_client.disconnect(forget).await {
                            Ok(IpcResponse::Ok { message }) => {
                                app.set_toast(message.unwrap_or_else(|| "Disconnected".to_string()));
                            }
                            Ok(IpcResponse::Error { message, .. }) => app.set_toast(message),
                            Ok(_) => {}
                            Err(err) => app.set_toast(format!("IPC error: {err}")),
                        }
                    }
                    UiAction::SetCapability { capability, enabled } => {
                        match action_client.set_capability(capability, enabled).await {
                            Ok(status) => app.apply_status(status),
                            Err(err) => app.set_toast(format!("Toggle failed: {err}")),
                        }
                    }
                }
                dirty = true;
            }
        }

        if dirty {
            render_app(&app, &mut canvas);
            canvas.write_to_fb_slice(&mut fb_frame, fb_w, fb_h, bpp, stride);
            fb.write_frame(&fb_frame);
        }
    }
}

#[cfg(all(feature = "device", target_os = "linux"))]
fn map_evdev_key(key: Key, shift: bool) -> Option<UiEvent> {
    match key {
        Key::KEY_LEFT => Some(UiEvent::TabPrev),
        Key::KEY_RIGHT | Key::KEY_TAB => Some(UiEvent::TabNext),
        Key::KEY_UP => Some(UiEvent::Up),
        Key::KEY_DOWN => Some(UiEvent::Down),
        Key::KEY_ENTER | Key::KEY_KPENTER => Some(UiEvent::Select),
        Key::KEY_BACKSPACE => Some(UiEvent::Backspace),
        Key::KEY_ESC => Some(UiEvent::Back),
        _ => evdev_key_to_char(key, shift).map(UiEvent::Char),
    }
}

#[cfg(all(feature = "device", target_os = "linux"))]
fn evdev_key_to_char(key: Key, shift: bool) -> Option<char> {
    let ch = match key {
        Key::KEY_A => 'a',
        Key::KEY_B => 'b',
        Key::KEY_C => 'c',
        Key::KEY_D => 'd',
        Key::KEY_E => 'e',
        Key::KEY_F => 'f',
        Key::KEY_G => 'g',
        Key::KEY_H => 'h',
        Key::KEY_I => 'i',
        Key::KEY_J => 'j',
        Key::KEY_K => 'k',
        Key::KEY_L => 'l',
        Key::KEY_M => 'm',
        Key::KEY_N => 'n',
        Key::KEY_O => 'o',
        Key::KEY_P => 'p',
        Key::KEY_Q => 'q',
        Key::KEY_R => 'r',
        Key::KEY_S => 's',
        Key::KEY_T => 't',
        Key::KEY_U => 'u',
        Key::KEY_V => 'v',
        Key::KEY_W => 'w',
        Key::KEY_X => 'x',
        Key::KEY_Y => 'y',
        Key::KEY_Z => 'z',
        Key::KEY_0 => return Some(if shift { ')' } else { '0' }),
        Key::KEY_1 => return Some(if shift { '!' } else { '1' }),
        Key::KEY_2 => return Some(if shift { '@' } else { '2' }),
        Key::KEY_3 => return Some(if shift { '#' } else { '3' }),
        Key::KEY_4 => return Some(if shift { '$' } else { '4' }),
        Key::KEY_5 => return Some(if shift { '%' } else { '5' }),
        Key::KEY_6 => return Some(if shift { '^' } else { '6' }),
        Key::KEY_7 => return Some(if shift { '&' } else { '7' }),
        Key::KEY_8 => return Some(if shift { '*' } else { '8' }),
        Key::KEY_9 => return Some(if shift { '(' } else { '9' }),
        Key::KEY_MINUS => return Some(if shift { '_' } else { '-' }),
        Key::KEY_EQUAL => return Some(if shift { '+' } else { '=' }),
        Key::KEY_SEMICOLON => return Some(if shift { ':' } else { ';' }),
        Key::KEY_DOT => return Some(if shift { '>' } else { '.' }),
        Key::KEY_SLASH => return Some(if shift { '?' } else { '/' }),
        Key::KEY_SPACE => return Some(' '),
        _ => return None,
    };
    Some(if shift { ch.to_ascii_uppercase() } else { ch })
}
