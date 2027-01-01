#[cfg(feature = "sim")]
use std::sync::{Arc, Mutex};
#[cfg(feature = "sim")]
use std::time::Duration;

#[cfg(feature = "sim")]
use clawzero_common::ipc::{DiscoveredGateway, IpcResponse, NodeStatus, NotificationEntry};
#[cfg(feature = "sim")]
use clawzero_common::ipc_client::IpcClient;
#[cfg(feature = "sim")]
use clawzero_common::{DISPLAY_HEIGHT, DISPLAY_WIDTH};
#[cfg(feature = "sim")]
use minifb::{InputCallback, Key, KeyRepeat, Window, WindowOptions};
#[cfg(feature = "sim")]
use tokio::sync::mpsc;

#[cfg(feature = "sim")]
use crate::app::{AppState, UiAction, UiEvent};
#[cfg(feature = "sim")]
use crate::render::render_app;
#[cfg(feature = "sim")]
use crate::surface::Canvas;

#[cfg(feature = "sim")]
const SIM_SCALE: usize = 3;

#[cfg(feature = "sim")]
struct CharCollector {
    chars: Arc<Mutex<Vec<char>>>,
}

#[cfg(feature = "sim")]
impl InputCallback for CharCollector {
    fn add_char(&mut self, uni_char: u32) {
        if let Some(ch) = char::from_u32(uni_char) {
            if !ch.is_control() {
                if let Ok(mut buf) = self.chars.lock() {
                    buf.push(ch);
                }
            }
        }
    }
}

#[cfg(feature = "sim")]
pub async fn run_sim(client: IpcClient) {
    let win_w = DISPLAY_WIDTH as usize * SIM_SCALE;
    let win_h = DISPLAY_HEIGHT as usize * SIM_SCALE;
    let mut window = match Window::new(
        "ClawZero UI (320x170 @ 3x)",
        win_w,
        win_h,
        WindowOptions::default(),
    ) {
        Ok(w) => w,
        Err(err) => {
            eprintln!("clawzero-ui: failed to open simulator window: {err}");
            std::process::exit(1);
        }
    };
    window.set_target_fps(30);

    let typed_chars: Arc<Mutex<Vec<char>>> = Arc::new(Mutex::new(Vec::new()));
    window.set_input_callback(Box::new(CharCollector {
        chars: Arc::clone(&typed_chars),
    }));

    // Background 1s IPC status poller so rendering and keypresses never block.
    let (status_tx, mut status_rx) = mpsc::channel::<Result<NodeStatus, String>>(4);
    let (notif_tx, mut notif_rx) = mpsc::channel::<Vec<NotificationEntry>>(4);
    let poll_client = client.clone().with_timeout(Duration::from_millis(500));
    let poll_status_tx = status_tx.clone();
    let poll_notif_tx = notif_tx.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        let mut last_unread: Option<usize> = None;
        loop {
            ticker.tick().await;
            let res = poll_client.status().await.map_err(|e| e.to_string());
            let should_fetch_notifs = match &res {
                Ok(st) => {
                    let changed = last_unread != Some(st.unread_notifications);
                    last_unread = Some(st.unread_notifications);
                    changed
                }
                Err(_) => false,
            };
            if poll_status_tx.send(res).await.is_err() {
                break;
            }
            if should_fetch_notifs {
                if let Ok(list) = poll_client.list_notifications().await {
                    let _ = poll_notif_tx.send(list).await;
                }
            }
        }
    });

    let (mdns_tx, mut mdns_rx) = mpsc::channel::<Result<Vec<DiscoveredGateway>, String>>(2);
    let mut app = AppState::new();
    let mut canvas = Canvas::new();
    let mut fb_buf = vec![0u32; win_w * win_h];
    let action_client = client.with_timeout(Duration::from_secs(2));

    // Fetch initial status + notifications before rendering the first frame.
    let init_client = action_client
        .clone()
        .with_timeout(Duration::from_millis(500));
    match init_client.status().await {
        Ok(st) => app.apply_status(st),
        Err(err) => app.apply_daemon_error(err.to_string()),
    }
    if let Ok(list) = init_client.list_notifications().await {
        app.apply_notifications(list);
    }

    while window.is_open() {
        while let Ok(update) = status_rx.try_recv() {
            match update {
                Ok(status) => app.apply_status(status),
                Err(err) => app.apply_daemon_error(err),
            }
        }
        while let Ok(list) = notif_rx.try_recv() {
            app.apply_notifications(list);
        }
        while let Ok(mdns_res) = mdns_rx.try_recv() {
            app.apply_mdns_results(mdns_res);
        }

        let mut events = Vec::new();
        for key in window.get_keys_pressed(KeyRepeat::No) {
            if let Some(ev) = map_minifb_key(key) {
                events.push(ev);
            }
        }
        if let Ok(mut buf) = typed_chars.lock() {
            for ch in buf.drain(..) {
                events.push(UiEvent::Char(ch));
            }
        }

        for ev in events {
            match app.handle_event(ev) {
                UiAction::None => {}
                UiAction::Quit => return,
                UiAction::StartQrScan => {
                    app.open_qr_paste_modal();
                }
                UiAction::DiscoverMdns => {
                    let disc_client = action_client.clone();
                    let tx = mdns_tx.clone();
                    tokio::spawn(async move {
                        let res = disc_client
                            .discover_gateways(Some(2_500))
                            .await
                            .map_err(|e| e.to_string());
                        let _ = tx.send(res).await;
                    });
                }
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
                UiAction::StartPairingSetupCode { setup_code } => {
                    match action_client
                        .start_pairing(Some(setup_code), None, None)
                        .await
                    {
                        Ok(IpcResponse::Ok { message }) => {
                            app.set_toast(
                                message.unwrap_or_else(|| "QR pairing started".to_string()),
                            );
                        }
                        Ok(IpcResponse::Error { message, .. }) => app.set_toast(message),
                        Ok(_) => {}
                        Err(err) => app.set_toast(format!("IPC error: {err}")),
                    }
                }
                UiAction::StartPairingMdns {
                    gateway_url,
                    token,
                    tls_fingerprint,
                } => {
                    match action_client
                        .start_pairing_with_pin(
                            None,
                            Some(gateway_url),
                            token,
                            tls_fingerprint,
                            true,
                        )
                        .await
                    {
                        Ok(IpcResponse::Ok { message }) => {
                            app.set_toast(
                                message.unwrap_or_else(|| "LAN pairing started".to_string()),
                            );
                        }
                        Ok(IpcResponse::Error { message, .. }) => app.set_toast(message),
                        Ok(_) => {}
                        Err(err) => app.set_toast(format!("IPC error: {err}")),
                    }
                }
                UiAction::Disconnect { forget } => match action_client.disconnect(forget).await {
                    Ok(IpcResponse::Ok { message }) => {
                        app.set_toast(message.unwrap_or_else(|| "Disconnected".to_string()));
                    }
                    Ok(IpcResponse::Error { message, .. }) => app.set_toast(message),
                    Ok(_) => {}
                    Err(err) => app.set_toast(format!("IPC error: {err}")),
                },
                UiAction::SetCapability {
                    capability,
                    enabled,
                } => match action_client.set_capability(capability, enabled).await {
                    Ok(status) => app.apply_status(status),
                    Err(err) => app.set_toast(format!("Toggle failed: {err}")),
                },
                UiAction::SetCameraSettings {
                    resolution,
                    quality,
                    rotation,
                } => match action_client
                    .set_camera_settings(resolution, quality, rotation)
                    .await
                {
                    Ok(status) => app.apply_status(status),
                    Err(err) => app.set_toast(format!("Camera setting failed: {err}")),
                },
                UiAction::RefreshNotifications => {
                    if let Ok(list) = action_client.list_notifications().await {
                        app.apply_notifications(list);
                    }
                }
                UiAction::MarkNotificationRead { id } => {
                    if let Ok(list) = action_client.mark_notification_read(id).await {
                        app.apply_notifications(list);
                    }
                }
                UiAction::ClearNotifications => match action_client.clear_notifications().await {
                    Ok(list) => app.apply_notifications(list),
                    Err(err) => app.set_toast(format!("Clear failed: {err}")),
                },
                UiAction::SendPrompt { message } => {
                    match action_client.send_prompt(message).await {
                        Ok(_) => {
                            app.set_toast("Prompt sent");
                            if let Ok(list) = action_client.list_notifications().await {
                                app.apply_notifications(list);
                            }
                            if let Ok(st) = action_client.status().await {
                                app.apply_status(st);
                            }
                        }
                        Err(err) => app.set_toast(format!("Send failed: {err}")),
                    }
                }
                UiAction::PttStart => match action_client.ptt_start().await {
                    Ok(status) => app.apply_status(status),
                    Err(err) => app.set_toast(format!("{err}")),
                },
                UiAction::PttStop => match action_client.ptt_stop().await {
                    Ok(status) => app.apply_status(status),
                    Err(err) => app.set_toast(format!("{err}")),
                },
                UiAction::PttCancel => match action_client.ptt_cancel().await {
                    Ok(status) => app.apply_status(status),
                    Err(err) => app.set_toast(format!("{err}")),
                },
                UiAction::TtsStop => match action_client.tts_stop().await {
                    Ok(status) => app.apply_status(status),
                    Err(err) => app.set_toast(format!("{err}")),
                },
                UiAction::SetTtsForTypedPrompts { enabled } => {
                    match action_client.set_tts_for_typed_prompts(enabled).await {
                        Ok(status) => app.apply_status(status),
                        Err(err) => app.set_toast(format!("Toggle failed: {err}")),
                    }
                }
                UiAction::ProbeExpansion => {
                    let probe_client = action_client.clone();
                    let tx = status_tx.clone();
                    tokio::spawn(async move {
                        let _ = probe_client.probe_expansion().await;
                        let res = probe_client.status().await.map_err(|e| e.to_string());
                        let _ = tx.send(res).await;
                    });
                }
                UiAction::ProbeGrove => {
                    let probe_client = action_client.clone();
                    let tx = status_tx.clone();
                    tokio::spawn(async move {
                        let _ = probe_client
                            .read_sensors(Some(vec!["grove".to_string()]))
                            .await;
                        let res = probe_client.status().await.map_err(|e| e.to_string());
                        let _ = tx.send(res).await;
                    });
                }
                UiAction::SwitchProfile { index } => {
                    match action_client.switch_profile(index).await {
                        Ok(status) => {
                            let label = status
                                .active_profile_name
                                .clone()
                                .unwrap_or_else(|| format!("profile {}", index + 1));
                            app.apply_status(status);
                            app.set_toast(format!("Switched to {label}"));
                        }
                        Err(err) => app.set_toast(format!("Switch failed: {err}")),
                    }
                }
                UiAction::SaveCurrentProfile => {
                    match action_client.save_profile(None, None, None, None).await {
                        Ok((profiles, _)) => {
                            app.set_toast(format!("Saved ({}/3 profiles)", profiles.len()));
                            if let Ok(st) = action_client.status().await {
                                app.apply_status(st);
                            }
                        }
                        Err(err) => app.set_toast(format!("Save failed: {err}")),
                    }
                }
            }
        }

        render_app(&app, &mut canvas);
        canvas.write_argb8888_scaled(&mut fb_buf, SIM_SCALE);
        if window.update_with_buffer(&fb_buf, win_w, win_h).is_err() {
            break;
        }
        tokio::task::yield_now().await;
    }
}

#[cfg(feature = "sim")]
fn map_minifb_key(key: Key) -> Option<UiEvent> {
    match key {
        Key::Left => Some(UiEvent::TabPrev),
        Key::Right | Key::Tab => Some(UiEvent::TabNext),
        Key::Up => Some(UiEvent::Up),
        Key::Down => Some(UiEvent::Down),
        Key::Enter | Key::NumPadEnter => Some(UiEvent::Select),
        Key::Backspace | Key::Delete => Some(UiEvent::Backspace),
        Key::Escape => Some(UiEvent::Back),
        Key::Space => Some(UiEvent::SpacePress),
        _ => None,
    }
}
