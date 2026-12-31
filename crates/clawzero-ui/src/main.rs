mod app;
mod backend_device;
mod backend_sim;
mod qr;
mod render;
mod surface;

use clawzero_common::config::CameraResolution;
use clawzero_common::ipc::{Capability, IpcResponse};
use clawzero_common::ipc_client::IpcClient;

fn looks_like_ws_url(input: &str) -> bool {
    let lower = input.trim().to_ascii_lowercase();
    lower.starts_with("ws://") || lower.starts_with("wss://")
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let client = IpcClient::from_env();

    if let Some(flag) = args.get(1).map(String::as_str) {
        match flag {
            "--ping" => match client.ping().await {
                Ok(()) => {
                    println!("pong ({})", client.endpoint());
                    return;
                }
                Err(err) => {
                    eprintln!("IPC ping failed: {err}");
                    std::process::exit(1);
                }
            },
            "--status" => match client.status().await {
                Ok(status) => {
                    let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                    println!("{pretty}");
                    return;
                }
                Err(err) => {
                    eprintln!("IPC status failed: {err}");
                    std::process::exit(1);
                }
            },
            "--discover" => match client.discover_gateways(Some(2_500)).await {
                Ok(gateways) => {
                    let pretty = serde_json::to_string_pretty(&gateways).unwrap_or_default();
                    println!("{pretty}");
                    return;
                }
                Err(err) => {
                    eprintln!("IPC discover failed: {err}");
                    std::process::exit(1);
                }
            },
            "--notifications" => match client.list_notifications().await {
                Ok(notifications) => {
                    let pretty = serde_json::to_string_pretty(&notifications).unwrap_or_default();
                    println!("{pretty}");
                    return;
                }
                Err(err) => {
                    eprintln!("IPC notifications failed: {err}");
                    std::process::exit(1);
                }
            },
            "--clear-notifications" => match client.clear_notifications().await {
                Ok(_) => {
                    println!("Cleared notifications");
                    return;
                }
                Err(err) => {
                    eprintln!("IPC clear_notifications failed: {err}");
                    std::process::exit(1);
                }
            },
            "--probe-caps" => match client.probe_expansion().await {
                Ok(cap) => {
                    let pretty = serde_json::to_string_pretty(&cap).unwrap_or_default();
                    println!("{pretty}");
                    return;
                }
                Err(err) => {
                    eprintln!("IPC probe_expansion failed: {err}");
                    std::process::exit(1);
                }
            },
            "--profiles" => match client.list_profiles().await {
                Ok((profiles, _active)) => {
                    let pretty = serde_json::to_string_pretty(&profiles).unwrap_or_default();
                    println!("{pretty}");
                    return;
                }
                Err(err) => {
                    eprintln!("IPC list_profiles failed: {err}");
                    std::process::exit(1);
                }
            },
            "--switch-profile" => {
                let Some(selector) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --switch-profile <index|name>");
                    std::process::exit(2);
                };
                let target_index = if let Ok(idx) = selector.trim().parse::<usize>() {
                    idx
                } else {
                    match client.list_profiles().await {
                        Ok((profiles, _)) => {
                            let needle = selector.trim().to_ascii_lowercase();
                            match profiles
                                .iter()
                                .find(|p| p.name.to_ascii_lowercase() == needle)
                            {
                                Some(p) => p.index,
                                None => {
                                    eprintln!("No saved profile named '{selector}'");
                                    std::process::exit(1);
                                }
                            }
                        }
                        Err(err) => {
                            eprintln!("IPC list_profiles failed: {err}");
                            std::process::exit(1);
                        }
                    }
                };
                match client.switch_profile(target_index).await {
                    Ok(status) => {
                        let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC switch_profile failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--delete-profile" => {
                let Some(idx_arg) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --delete-profile <index>");
                    std::process::exit(2);
                };
                let Ok(index) = idx_arg.trim().parse::<usize>() else {
                    eprintln!("Invalid profile index '{idx_arg}'");
                    std::process::exit(2);
                };
                match client.delete_profile(index).await {
                    Ok((profiles, _)) => {
                        let pretty = serde_json::to_string_pretty(&profiles).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC delete_profile failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--pair" => {
                let Some(target) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --pair <setup-code-or-url> [--token <token>]");
                    std::process::exit(2);
                };
                let token = args
                    .windows(2)
                    .find(|w| w[0] == "--token")
                    .map(|w| w[1].clone());

                let (setup_code, gateway_url) = if looks_like_ws_url(target) {
                    (None, Some(target.clone()))
                } else {
                    (Some(target.clone()), None)
                };

                match client.start_pairing(setup_code, gateway_url, token).await {
                    Ok(IpcResponse::Ok { message }) => {
                        println!(
                            "{}",
                            message.unwrap_or_else(|| "pairing started".to_string())
                        );
                        return;
                    }
                    Ok(IpcResponse::Error { code, message }) => {
                        eprintln!("Pairing error ({code}): {message}");
                        std::process::exit(1);
                    }
                    Ok(other) => {
                        eprintln!("Unexpected response: {other:?}");
                        std::process::exit(1);
                    }
                    Err(err) => {
                        eprintln!("IPC pairing request failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--set-capability" => {
                let (Some(cap_arg), Some(val_arg)) = (args.get(2), args.get(3)) else {
                    eprintln!(
                        "Usage: clawzero-ui --set-capability <telemetry|camera|mic|speaker|chime|location|sensors> <on|off>"
                    );
                    std::process::exit(2);
                };
                let capability = match cap_arg.to_ascii_lowercase().as_str() {
                    "telemetry" => Capability::Telemetry,
                    "camera" => Capability::Camera,
                    "mic" => Capability::Mic,
                    "speaker" => Capability::Speaker,
                    "chime" => Capability::Chime,
                    "location" => Capability::Location,
                    "sensors" => Capability::Sensors,
                    other => {
                        eprintln!(
                            "Unknown capability '{other}' (expected 'telemetry', 'camera', 'mic', 'speaker', 'chime', 'location', or 'sensors')"
                        );
                        std::process::exit(2);
                    }
                };
                let enabled = match val_arg.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "enable" => true,
                    "off" | "false" | "0" | "disable" => false,
                    other => {
                        eprintln!("Invalid state '{other}' (expected 'on' or 'off')");
                        std::process::exit(2);
                    }
                };
                match client.set_capability(capability, enabled).await {
                    Ok(status) => {
                        let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC set_capability failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--set-camera-res" => {
                let Some(val_arg) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --set-camera-res <640x480|1280x720|1920x1080>");
                    std::process::exit(2);
                };
                let Some(res) = CameraResolution::parse_preset(val_arg) else {
                    eprintln!(
                        "Invalid camera resolution '{val_arg}' (expected 640x480, 1280x720, or 1920x1080)"
                    );
                    std::process::exit(2);
                };
                match client.set_camera_settings(Some(res), None, None).await {
                    Ok(status) => {
                        let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC set_camera_settings failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--set-camera-quality" => {
                let Some(val_arg) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --set-camera-quality <60|75|90>");
                    std::process::exit(2);
                };
                let quality = match val_arg.trim().parse::<u8>() {
                    Ok(q @ (60 | 75 | 90)) => q,
                    _ => {
                        eprintln!("Invalid camera quality '{val_arg}' (expected 60, 75, or 90)");
                        std::process::exit(2);
                    }
                };
                match client.set_camera_settings(None, Some(quality), None).await {
                    Ok(status) => {
                        let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC set_camera_settings failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--set-camera-rotation" => {
                let Some(val_arg) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --set-camera-rotation <0|180>");
                    std::process::exit(2);
                };
                let rotation = match val_arg.trim().parse::<u16>() {
                    Ok(r @ (0 | 180)) => r,
                    _ => {
                        eprintln!("Invalid camera rotation '{val_arg}' (expected 0 or 180)");
                        std::process::exit(2);
                    }
                };
                match client.set_camera_settings(None, None, Some(rotation)).await {
                    Ok(status) => {
                        let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC set_camera_settings failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--read-sensors" => {
                let sensor_client = client.with_timeout(std::time::Duration::from_secs(6));
                match sensor_client.read_sensors(None).await {
                    Ok(payload) => {
                        let pretty = serde_json::to_string_pretty(&payload).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC read_sensors failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--send" => {
                if args.len() < 3 {
                    eprintln!("Usage: clawzero-ui --send <MESSAGE>");
                    std::process::exit(2);
                }
                let message = args[2..].join(" ");
                match client.send_prompt(message).await {
                    Ok((id, session_key)) => {
                        let out = serde_json::json!({
                            "ok": true,
                            "id": id,
                            "session_key": session_key,
                        });
                        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC send_prompt failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--ptt-start" => match client.ptt_start().await {
                Ok(status) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&status).unwrap_or_default()
                    );
                    return;
                }
                Err(err) => {
                    eprintln!("IPC ptt_start failed: {err}");
                    std::process::exit(1);
                }
            },
            "--ptt-stop" => match client.ptt_stop().await {
                Ok(status) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&status).unwrap_or_default()
                    );
                    return;
                }
                Err(err) => {
                    eprintln!("IPC ptt_stop failed: {err}");
                    std::process::exit(1);
                }
            },
            "--ptt-cancel" => match client.ptt_cancel().await {
                Ok(status) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&status).unwrap_or_default()
                    );
                    return;
                }
                Err(err) => {
                    eprintln!("IPC ptt_cancel failed: {err}");
                    std::process::exit(1);
                }
            },
            "--tts-stop" => match client.tts_stop().await {
                Ok(status) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&status).unwrap_or_default()
                    );
                    return;
                }
                Err(err) => {
                    eprintln!("IPC tts_stop failed: {err}");
                    std::process::exit(1);
                }
            },
            "--set-tts-typed" => {
                let Some(val_arg) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --set-tts-typed <on|off>");
                    std::process::exit(2);
                };
                let enabled = match val_arg.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "enable" => true,
                    "off" | "false" | "0" | "disable" => false,
                    other => {
                        eprintln!("Invalid state '{other}' (expected 'on' or 'off')");
                        std::process::exit(2);
                    }
                };
                match client.set_tts_for_typed_prompts(enabled).await {
                    Ok(status) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&status).unwrap_or_default()
                        );
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC set_tts_for_typed_prompts failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--speak" => {
                if args.len() < 3 {
                    eprintln!("Usage: clawzero-ui --speak <TEXT>");
                    std::process::exit(2);
                }
                let text = args[2..].join(" ");
                match client.speak_text(text).await {
                    Ok(IpcResponse::Ok { message }) => {
                        println!("{}", message.unwrap_or_else(|| "spoken".to_string()));
                        return;
                    }
                    Ok(IpcResponse::Error { code, message }) => {
                        eprintln!("Speak error ({code}): {message}");
                        std::process::exit(1);
                    }
                    Ok(other) => {
                        eprintln!("Unexpected response: {other:?}");
                        std::process::exit(1);
                    }
                    Err(err) => {
                        eprintln!("IPC speak_text failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--disconnect" => {
                let forget = args.iter().any(|a| a == "--forget");
                match client.disconnect(forget).await {
                    Ok(IpcResponse::Ok { message }) => {
                        println!("{}", message.unwrap_or_else(|| "disconnected".to_string()));
                        return;
                    }
                    Ok(IpcResponse::Error { code, message }) => {
                        eprintln!("Disconnect error ({code}): {message}");
                        std::process::exit(1);
                    }
                    Ok(other) => {
                        eprintln!("Unexpected response: {other:?}");
                        std::process::exit(1);
                    }
                    Err(err) => {
                        eprintln!("IPC disconnect request failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            other => {
                eprintln!(
                    "Unknown argument '{other}'. Supported flags: --ping, --status, --discover, --notifications, --clear-notifications, --probe-caps, --read-sensors, --send, --ptt-start, --ptt-stop, --ptt-cancel, --tts-stop, --set-tts-typed, --speak, --profiles, --switch-profile, --delete-profile, --pair, --set-capability, --set-camera-res, --set-camera-quality, --set-camera-rotation, --disconnect"
                );
                std::process::exit(2);
            }
        }
    }

    run_interactive_ui(client).await;
}

async fn run_interactive_ui(client: IpcClient) {
    #[cfg(all(feature = "device", target_os = "linux"))]
    {
        backend_device::run_device(client).await;
    }

    #[cfg(all(feature = "sim", not(all(feature = "device", target_os = "linux"))))]
    {
        backend_sim::run_sim(client).await;
    }

    #[cfg(not(any(feature = "sim", all(feature = "device", target_os = "linux"))))]
    {
        let _ = client;
        eprintln!("clawzero-ui: built without 'sim' or 'device' UI backend feature");
        std::process::exit(1);
    }
}
