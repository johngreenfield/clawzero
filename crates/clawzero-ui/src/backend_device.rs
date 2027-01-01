#[cfg(all(feature = "device", target_os = "linux"))]
use std::io::Read;
#[cfg(all(feature = "device", target_os = "linux"))]
use std::path::PathBuf;
#[cfg(all(feature = "device", target_os = "linux"))]
use std::process::{Command as StdCommand, Stdio};
#[cfg(all(feature = "device", target_os = "linux"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(all(feature = "device", target_os = "linux"))]
use std::sync::{Arc, Mutex as StdMutex};
#[cfg(all(feature = "device", target_os = "linux"))]
use std::time::Duration;

#[cfg(all(feature = "device", target_os = "linux"))]
use clawzero_common::ipc::{DiscoveredGateway, IpcResponse, NodeStatus, NotificationEntry};
#[cfg(all(feature = "device", target_os = "linux"))]
use clawzero_common::ipc_client::IpcClient;
#[cfg(all(feature = "device", target_os = "linux"))]
use clawzero_common::transport::PairingSetupPayload;
#[cfg(all(feature = "device", target_os = "linux"))]
use evdev::{Device, EventType, Key};
#[cfg(all(feature = "device", target_os = "linux"))]
use framebuffer::Framebuffer;
#[cfg(all(feature = "device", target_os = "linux"))]
use tokio::signal::unix::{signal, Signal, SignalKind};
#[cfg(all(feature = "device", target_os = "linux"))]
use tokio::sync::mpsc;

#[cfg(all(feature = "device", target_os = "linux"))]
use crate::app::{AppState, UiAction, UiEvent};
#[cfg(all(feature = "device", target_os = "linux"))]
use crate::qr::{
    decode_qr_from_luma, render_viewfinder, DEFAULT_QR_VID_BIN, QR_FRAME_HEIGHT, QR_FRAME_WIDTH,
    QR_VID_BIN_ENV, QR_YUV420_FRAME_BYTES, QR_Y_PLANE_BYTES,
};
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
enum QrScanOutcome {
    Decoded(String, PairingSetupPayload),
    Cancelled,
    Shutdown,
    Error(String),
}

#[cfg(all(feature = "device", target_os = "linux"))]
enum QrWorkerMsg {
    Decoded(String, PairingSetupPayload),
    Invalid(String),
}

#[cfg(all(feature = "device", target_os = "linux"))]
struct LatestLumaSlot {
    seq: u64,
    y_plane: Vec<u8>,
}

#[cfg(all(feature = "device", target_os = "linux"))]
#[allow(clippy::too_many_arguments)]
async fn run_qr_scanner_viewfinder(
    fb: &mut Framebuffer,
    fb_frame: &mut [u8],
    fb_w: u32,
    fb_h: u32,
    bpp: u32,
    stride: u32,
    canvas: &mut Canvas,
    ev_rx: &mut mpsc::UnboundedReceiver<UiEvent>,
    sigterm: &mut Signal,
) -> QrScanOutcome {
    let bin = std::env::var(QR_VID_BIN_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_QR_VID_BIN.to_string());

    let mut child = match StdCommand::new(&bin)
        .args([
            "--nopreview",
            "--rotation",
            "180",
            "--codec",
            "yuv420",
            "--width",
            "640",
            "--height",
            "360",
            "--framerate",
            "12",
            "-t",
            "0",
            "-o",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => return QrScanOutcome::Error(format!("rpicam-vid failed: {err}")),
    };

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return QrScanOutcome::Error("rpicam-vid missing stdout".to_string());
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let latest_slot = Arc::new(StdMutex::new(LatestLumaSlot {
        seq: 0,
        y_plane: vec![0u8; QR_Y_PLANE_BYTES],
    }));

    // Stage 1: Dedicated reader thread drains rpicam-vid stdout continuously into a single
    // latest-frame slot (overwriting unread frames so pipe latency stays < 1 frame).
    let (eof_tx, mut eof_rx) = mpsc::channel::<String>(1);
    let reader_stop = Arc::clone(&stop_flag);
    let reader_slot = Arc::clone(&latest_slot);
    std::thread::spawn(move || {
        let mut frame_buf = vec![0u8; QR_YUV420_FRAME_BYTES];
        while !reader_stop.load(Ordering::Relaxed) {
            match stdout.read_exact(&mut frame_buf) {
                Ok(()) => {
                    if let Ok(mut guard) = reader_slot.lock() {
                        guard
                            .y_plane
                            .copy_from_slice(&frame_buf[..QR_Y_PLANE_BYTES]);
                        guard.seq = guard.seq.wrapping_add(1);
                    }
                }
                Err(err) => {
                    let _ = eof_tx.blocking_send(format!("camera stream ended: {err}"));
                    break;
                }
            }
        }
    });

    // Stage 2: Dedicated background rqrr worker thread (~4 Hz) reading from latest-frame slot
    // so QR decoding never blocks viewfinder redraws or ESC exit.
    let (qr_tx, mut qr_rx) = mpsc::channel::<QrWorkerMsg>(4);
    let worker_stop = Arc::clone(&stop_flag);
    let worker_slot = Arc::clone(&latest_slot);
    std::thread::spawn(move || {
        let mut last_seq = 0u64;
        let mut local_luma = vec![0u8; QR_Y_PLANE_BYTES];
        while !worker_stop.load(Ordering::Relaxed) {
            let has_new = if let Ok(guard) = worker_slot.lock() {
                if guard.seq != last_seq {
                    local_luma.copy_from_slice(&guard.y_plane);
                    last_seq = guard.seq;
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if has_new {
                match decode_qr_from_luma(&local_luma, QR_FRAME_WIDTH, QR_FRAME_HEIGHT) {
                    Some(Ok((code, payload))) => {
                        let _ = qr_tx.blocking_send(QrWorkerMsg::Decoded(code, payload));
                        break;
                    }
                    Some(Err(err)) => {
                        let _ = qr_tx.try_send(QrWorkerMsg::Invalid(err));
                    }
                    None => {}
                }
            }

            std::thread::sleep(Duration::from_millis(250));
        }
    });

    // Stage 3: Main async viewfinder loop blits latest Y-plane at ~15 Hz without blocking input.
    let mut render_ticker = tokio::time::interval(Duration::from_millis(66));
    let mut rendered_seq = 0u64;
    let mut render_luma = vec![0u8; QR_Y_PLANE_BYTES];
    let mut last_status: Option<String> = None;

    let outcome = loop {
        tokio::select! {
            _ = sigterm.recv() => break QrScanOutcome::Shutdown,
            _ = tokio::signal::ctrl_c() => break QrScanOutcome::Shutdown,
            ev = ev_rx.recv() => {
                match ev {
                    Some(UiEvent::Back) => break QrScanOutcome::Cancelled,
                    None => break QrScanOutcome::Shutdown,
                    _ => {}
                }
            }
            Some(msg) = qr_rx.recv() => {
                match msg {
                    QrWorkerMsg::Decoded(code, payload) => {
                        break QrScanOutcome::Decoded(code, payload);
                    }
                    QrWorkerMsg::Invalid(err) => {
                        last_status = Some(format!("Invalid QR: {err}"));
                    }
                }
            }
            Some(eof_err) = eof_rx.recv() => {
                break QrScanOutcome::Error(eof_err);
            }
            _ = render_ticker.tick() => {
                let updated = if let Ok(guard) = latest_slot.lock() {
                    if guard.seq != rendered_seq {
                        render_luma.copy_from_slice(&guard.y_plane);
                        rendered_seq = guard.seq;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                if updated {
                    render_viewfinder(
                        &render_luma,
                        QR_FRAME_WIDTH,
                        QR_FRAME_HEIGHT,
                        canvas,
                        last_status.as_deref(),
                    );
                    canvas.write_to_fb_slice(fb_frame, fb_w, fb_h, bpp, stride);
                    fb.write_frame(fb_frame);
                }
            }
        }
    };

    // Always signal worker threads and immediately kill & reap rpicam-vid so IMX219 is never locked.
    stop_flag.store(true, Ordering::Relaxed);
    let _ = child.kill();
    let _ = child.wait();
    outcome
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
                            if key == Key::KEY_SPACE {
                                let space_ev = match ev.value() {
                                    1 => Some(UiEvent::SpacePress),
                                    2 => Some(UiEvent::SpaceRepeat),
                                    0 => Some(UiEvent::SpaceRelease),
                                    _ => None,
                                };
                                if let Some(ui_ev) = space_ev {
                                    if ev_tx.send(ui_ev).is_err() {
                                        return;
                                    }
                                }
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
    let (notif_tx, mut notif_rx) = mpsc::channel::<Vec<NotificationEntry>>(4);
    let poll_client = client.clone().with_timeout(Duration::from_millis(500));
    let poll_status_tx = status_tx.clone();
    tokio::spawn(async move {
        let mut last_unread: Option<usize> = None;
        let mut last_voice_state: Option<clawzero_common::ipc::VoiceState> = None;
        loop {
            let poll_delay = if matches!(
                last_voice_state,
                Some(
                    clawzero_common::ipc::VoiceState::Recording
                        | clawzero_common::ipc::VoiceState::Transcribing
                )
            ) {
                Duration::from_millis(200)
            } else {
                Duration::from_secs(1)
            };
            tokio::time::sleep(poll_delay).await;
            let res = poll_client.status().await.map_err(|e| e.to_string());
            let should_fetch_notifs = match &res {
                Ok(st) => {
                    let unread_changed = last_unread != Some(st.unread_notifications);
                    let voice_finished = last_voice_state
                        == Some(clawzero_common::ipc::VoiceState::Transcribing)
                        && st.voice_state != clawzero_common::ipc::VoiceState::Transcribing;
                    last_unread = Some(st.unread_notifications);
                    last_voice_state = Some(st.voice_state);
                    unread_changed || voice_finished
                }
                Err(_) => false,
            };
            if poll_status_tx.send(res).await.is_err() {
                break;
            }
            if should_fetch_notifs {
                if let Ok(list) = poll_client.list_notifications().await {
                    let _ = notif_tx.send(list).await;
                }
            }
        }
    });

    let (mdns_tx, mut mdns_rx) = mpsc::channel::<Result<Vec<DiscoveredGateway>, String>>(2);
    let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");

    let mut app = AppState::new();
    let mut canvas = Canvas::new();
    let action_client = client.with_timeout(Duration::from_secs(2));

    // Fetch initial status + notifications before drawing the first frame (~39 ms on Cardputer Zero)
    // so the UI never flashes "Daemon Unreachable" on launch.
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
            Some(list) = notif_rx.recv() => {
                app.apply_notifications(list);
                dirty = true;
            }
            Some(mdns_res) = mdns_rx.recv() => {
                app.apply_mdns_results(mdns_res);
                dirty = true;
            }
            Some(ev) = ev_rx.recv() => {
                match app.handle_event(ev) {
                    UiAction::None => {}
                    UiAction::Quit => break,
                    UiAction::StartQrScan => {
                        match run_qr_scanner_viewfinder(
                            &mut fb,
                            &mut fb_frame,
                            fb_w,
                            fb_h,
                            bpp,
                            stride,
                            &mut canvas,
                            &mut ev_rx,
                            &mut sigterm,
                        )
                        .await
                        {
                            QrScanOutcome::Decoded(code, payload) => {
                                app.open_qr_confirmation(code, &payload);
                            }
                            QrScanOutcome::Cancelled => {
                                app.set_toast("QR scan cancelled");
                            }
                            QrScanOutcome::Shutdown => break,
                            QrScanOutcome::Error(err) => {
                                app.set_toast(err);
                            }
                        }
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
                                app.set_toast(message.unwrap_or_else(|| "QR pairing started".to_string()));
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
                            .start_pairing_with_pin(None, Some(gateway_url), token, tls_fingerprint, true)
                            .await
                        {
                            Ok(IpcResponse::Ok { message }) => {
                                app.set_toast(message.unwrap_or_else(|| "LAN pairing started".to_string()));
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
                    UiAction::SetCameraSettings {
                        resolution,
                        quality,
                        rotation,
                    } => {
                        match action_client
                            .set_camera_settings(resolution, quality, rotation)
                            .await
                        {
                            Ok(status) => app.apply_status(status),
                            Err(err) => app.set_toast(format!("Camera setting failed: {err}")),
                        }
                    }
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
                    UiAction::ClearNotifications => {
                        match action_client.clear_notifications().await {
                            Ok(list) => app.apply_notifications(list),
                            Err(err) => app.set_toast(format!("Clear failed: {err}")),
                        }
                    }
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
        Key::KEY_BACKSPACE | Key::KEY_DELETE => Some(UiEvent::Backspace),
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
