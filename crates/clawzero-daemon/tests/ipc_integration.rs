use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use clawzero_common::config::CameraResolution;
use clawzero_common::ipc::{
    Capability, ConnectionState, IpcEndpoint, IpcResponse, NotificationDelivery,
    NotificationPriority,
};
use clawzero_common::ipc_client::IpcClient;
use clawzero_daemon::notifications::SanitizedNotification;
use clawzero_daemon::{DaemonState, IpcServer};
use tokio::sync::{watch, Mutex};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_test_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "clawzero-{prefix}-{}-{}",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn test_endpoint(dir: &std::path::Path) -> IpcEndpoint {
    #[cfg(target_os = "linux")]
    {
        IpcEndpoint::unix(dir.join("ipc.sock"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        IpcEndpoint::tcp("127.0.0.1:0")
    }
}

#[tokio::test]
async fn ipc_round_trip_and_config_persistence_across_restarts() {
    let dir = temp_test_dir("ipc-roundtrip");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");
    let endpoint_cfg = test_endpoint(&dir);

    // --- First daemon instance ---
    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone())
            .expect("load initial state"),
    ));
    let server = IpcServer::bind(&endpoint_cfg, Arc::clone(&state))
        .await
        .expect("bind first server");
    let bound_ep = server.bound_endpoint();

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let IpcEndpoint::Unix(ref sock_path) = bound_ep;
        let mode = std::fs::metadata(sock_path)
            .expect("sock metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o660);
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.serve(shutdown_rx).await });

    let client = IpcClient::new(bound_ep.clone());

    // 1. ping -> pong
    client.ping().await.expect("ping should return pong");

    // 2. status -> default capabilities (telemetry=true, camera=false) + stable device_id
    let status = client.status().await.expect("initial status");
    assert_eq!(status.daemon_version, env!("CARGO_PKG_VERSION"));
    let first_device_id = status.device_id.clone().expect("device_id present");
    assert_eq!(first_device_id.len(), 64);
    assert_eq!(status.connection_state, ConnectionState::Disconnected);
    assert!(status.capabilities.telemetry_enabled);
    assert!(!status.capabilities.camera_enabled);

    // 3. set_capability -> enable camera and disable telemetry
    let updated = client
        .set_capability(Capability::Camera, true)
        .await
        .expect("enable camera");
    assert!(updated.capabilities.camera_enabled);
    assert!(updated.capabilities.telemetry_enabled);

    let updated = client
        .set_capability(Capability::Telemetry, false)
        .await
        .expect("disable telemetry");
    assert!(updated.capabilities.camera_enabled);
    assert!(!updated.capabilities.telemetry_enabled);

    // 3b. set_camera_settings persists resolution, quality, rotation and rejects invalid values
    assert!(client
        .set_camera_settings(None, None, Some(90))
        .await
        .is_err());
    assert!(client
        .set_camera_settings(None, Some(5), None)
        .await
        .is_err());
    let cam_updated = client
        .set_camera_settings(Some(CameraResolution::Fhd1920x1080), Some(90), Some(0))
        .await
        .expect("update camera settings");
    assert_eq!(
        cam_updated.camera_resolution,
        CameraResolution::Fhd1920x1080
    );
    assert_eq!(cam_updated.camera_quality, 90);
    assert_eq!(cam_updated.camera_rotation, 0);

    // 3c. Audio toggles (mic, speaker, chime) persist across restarts
    let audio_st = client
        .set_capability(Capability::Mic, true)
        .await
        .expect("enable mic");
    assert!(audio_st.audio_mic_enabled);
    assert!(!audio_st.audio_speaker_enabled);

    let audio_st = client
        .set_capability(Capability::Speaker, true)
        .await
        .expect("enable speaker");
    assert!(audio_st.audio_speaker_enabled);

    let audio_st = client
        .set_capability(Capability::Chime, false)
        .await
        .expect("disable chime");
    assert!(!audio_st.notify_chime_enabled);

    let loc_st = client
        .set_capability(Capability::Location, true)
        .await
        .expect("enable location");
    assert!(loc_st.location_enabled);

    // 3d. Expansion probe IPC round-trip works cleanly without physical cap hardware
    let _probed = client.probe_expansion().await.expect("probe expansion");

    // 3e. Sensors capability toggle + read_sensors IPC round-trip
    assert!(!loc_st.sensors_enabled);
    let sens_st = client
        .set_capability(Capability::Sensors, true)
        .await
        .expect("enable sensors");
    assert!(sens_st.sensors_enabled);
    let sens_payload = client.read_sensors(None).await.expect("read_sensors");
    assert!(sens_payload.get("timestamp").is_some());
    assert!(sens_payload.get("grove").is_some());

    // 4. start_pairing rejects insecure ws:// Tailscale URL, accepts wss://, and disconnect works
    let rejected = client
        .start_pairing(
            None,
            Some("ws://gateway.example.ts.net:18789".to_string()),
            None,
        )
        .await
        .expect("start_pairing returns structured error");
    assert!(matches!(rejected, IpcResponse::Error { .. }));

    let pair_resp = client
        .start_pairing(None, Some("wss://gateway.example.ts.net".to_string()), None)
        .await
        .expect("start_pairing");
    assert!(matches!(pair_resp, IpcResponse::Ok { .. }));

    let disc_resp = client.disconnect(false).await.expect("disconnect");
    assert!(matches!(disc_resp, IpcResponse::Ok { .. }));

    // 5. Shut down first daemon cleanly
    let _ = shutdown_tx.send(true);
    server_task
        .await
        .expect("server join")
        .expect("clean shutdown");

    #[cfg(target_os = "linux")]
    {
        let IpcEndpoint::Unix(ref sock_path) = bound_ep;
        assert!(
            !sock_path.exists(),
            "Unix socket file must be removed on clean shutdown"
        );
    }

    // --- Second daemon instance (simulated restart) ---
    let state2 = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone())
            .expect("reload persisted state"),
    ));
    let server2 = IpcServer::bind(&endpoint_cfg, Arc::clone(&state2))
        .await
        .expect("bind second server");
    let bound_ep2 = server2.bound_endpoint();
    let (shutdown_tx2, shutdown_rx2) = watch::channel(false);
    let server_task2 = tokio::spawn(async move { server2.serve(shutdown_rx2).await });

    let client2 = IpcClient::new(bound_ep2);
    let reloaded = client2.status().await.expect("status after restart");
    assert_eq!(
        reloaded.device_id.as_deref(),
        Some(first_device_id.as_str())
    );
    assert!(reloaded.capabilities.camera_enabled);
    assert!(!reloaded.capabilities.telemetry_enabled);
    assert_eq!(reloaded.camera_resolution, CameraResolution::Fhd1920x1080);
    assert_eq!(reloaded.camera_quality, 90);
    assert_eq!(reloaded.camera_rotation, 0);
    assert!(reloaded.audio_mic_enabled);
    assert!(reloaded.audio_speaker_enabled);
    assert!(!reloaded.notify_chime_enabled);
    assert!(reloaded.location_enabled);
    assert!(reloaded.sensors_enabled);
    assert_eq!(
        reloaded.gateway_url.as_deref(),
        Some("wss://gateway.example.ts.net")
    );

    let _ = shutdown_tx2.send(true);
    server_task2
        .await
        .expect("second server join")
        .expect("second clean shutdown");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn notifications_ipc_round_trip_and_event_hook() {
    let dir = temp_test_dir("ipc-notifs");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");
    let endpoint_cfg = test_endpoint(&dir);

    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path, credentials_path).expect("load state"),
    ));
    let mut notif_rx = state.lock().await.subscribe_notifications();

    let server = IpcServer::bind(&endpoint_cfg, Arc::clone(&state))
        .await
        .expect("bind server");
    let bound_ep = server.bound_endpoint();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.serve(shutdown_rx).await });

    let client = IpcClient::new(bound_ep);
    assert!(client
        .list_notifications()
        .await
        .expect("list empty")
        .is_empty());

    // Push a notification and verify the internal broadcast hook fires (CZ-12 audio chime hook).
    let inserted = {
        let mut guard = state.lock().await;
        guard.push_notification(SanitizedNotification {
            title: "Build Complete".to_string(),
            body: "All checks passed.".to_string(),
            priority: NotificationPriority::TimeSensitive,
            delivery: NotificationDelivery::Overlay,
        })
    };
    let hook_ev = notif_rx.try_recv().expect("broadcast notification event");
    assert_eq!(hook_ev.id, inserted.id);
    assert_eq!(hook_ev.priority, NotificationPriority::TimeSensitive);

    let st = client.status().await.expect("status");
    assert_eq!(st.unread_notifications, 1);

    let list = client.list_notifications().await.expect("list 1");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "Build Complete");
    assert!(!list[0].read);

    let after_read = client
        .mark_notification_read(inserted.id)
        .await
        .expect("mark read");
    assert!(after_read[0].read);
    assert_eq!(
        client.status().await.expect("status").unread_notifications,
        0
    );

    let after_clear = client.clear_notifications().await.expect("clear");
    assert!(after_clear.is_empty());

    let _ = shutdown_tx.send(true);
    server_task
        .await
        .expect("server join")
        .expect("clean shutdown");

    // Restart daemon and verify notifications.json persisted with monotonic IDs
    let state_restarted = Arc::new(Mutex::new(
        DaemonState::load(dir.join("config.json"), dir.join("credentials.json"))
            .expect("reload state"),
    ));
    let next_after_restart = {
        let mut guard = state_restarted.lock().await;
        guard.push_notification(SanitizedNotification {
            title: "Post Restart".to_string(),
            body: "Monotonic check".to_string(),
            priority: NotificationPriority::Active,
            delivery: NotificationDelivery::Auto,
        })
    };
    assert_eq!(next_after_restart.id, inserted.id + 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn multi_profile_save_switch_delete_and_persistence_across_restarts() {
    let dir = temp_test_dir("ipc-profiles");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");
    let endpoint_cfg = test_endpoint(&dir);

    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone()).expect("load state"),
    ));
    let server = IpcServer::bind(&endpoint_cfg, Arc::clone(&state))
        .await
        .expect("bind server");
    let bound_ep = server.bound_endpoint();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(async move { server.serve(shutdown_rx).await });

    let client = IpcClient::new(bound_ep);

    // Save 3 profiles (max capacity)
    let (p1, _) = client
        .save_profile(
            Some("lan".to_string()),
            Some("ws://192.168.1.50:18789".to_string()),
            None,
            None,
        )
        .await
        .expect("save profile 1");
    assert_eq!(p1.len(), 1);

    let (p2, _) = client
        .save_profile(
            Some("tailscale".to_string()),
            Some("wss://gw.example.ts.net".to_string()),
            None,
            None,
        )
        .await
        .expect("save profile 2");
    assert_eq!(p2.len(), 2);

    let (p3, _) = client
        .save_profile(
            Some("office".to_string()),
            Some("wss://office.example.com".to_string()),
            None,
            None,
        )
        .await
        .expect("save profile 3");
    assert_eq!(p3.len(), 3);

    // 4th profile must be rejected cleanly
    assert!(client
        .save_profile(
            Some("extra".to_string()),
            Some("wss://extra.example.com".to_string()),
            None,
            None,
        )
        .await
        .is_err());

    // Switch to profile 1 ("tailscale")
    let switched = client.switch_profile(1).await.expect("switch profile");
    assert_eq!(switched.active_profile_index, 1);
    assert_eq!(switched.active_profile_name.as_deref(), Some("tailscale"));
    assert_eq!(
        switched.gateway_url.as_deref(),
        Some("wss://gw.example.ts.net")
    );
    assert_eq!(switched.profile_count, 3);

    // Delete profile 2 ("office")
    let (after_del, active) = client.delete_profile(2).await.expect("delete profile");
    assert_eq!(after_del.len(), 2);
    assert_eq!(active, 1);

    let _ = shutdown_tx.send(true);
    server_task
        .await
        .expect("server join")
        .expect("clean shutdown");

    // Verify profiles & active selection persisted across restart
    let state2 = Arc::new(Mutex::new(
        DaemonState::load(config_path, credentials_path).expect("reload state"),
    ));
    let st2 = state2.lock().await.status_snapshot();
    assert_eq!(st2.profile_count, 2);
    assert_eq!(st2.active_profile_index, 1);
    assert_eq!(st2.active_profile_name.as_deref(), Some("tailscale"));

    let _ = std::fs::remove_dir_all(&dir);
}
