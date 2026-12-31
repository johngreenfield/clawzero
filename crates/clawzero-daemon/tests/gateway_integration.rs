use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use clawzero_common::config::{ClawZeroConfig, HardwareOverrides};
use clawzero_common::identity::{
    verify_challenge_signature, CredentialStore, DeviceAuthPayloadV3, DeviceGrant,
    OPENCLAW_PROTOCOL_VERSION,
};
use clawzero_common::ipc::{Capability, ConnectionState, IpcEndpoint, IpcResponse};
use clawzero_common::ipc_client::IpcClient;
use clawzero_common::protocol::{
    ConnectParams, ErrorShape, EventFrame, GatewayFrame, NodeInvokeResultParams, RequestFrame,
    ResponseFrame, MAX_NODE_INVOKE_RESULT_BYTES,
};
use clawzero_common::transport::{encode_pairing_setup_code, PairingSetupPayload};
use clawzero_daemon::camera::CameraSnapPayload;
use clawzero_daemon::gateway::{run_gateway_loop, GatewayLoopConfig};
use clawzero_daemon::operator::run_operator_loop;
use clawzero_daemon::telemetry::{DeviceInfoPayload, DeviceStatusPayload};
use clawzero_daemon::{DaemonState, IpcServer};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch, Mutex};
use tokio::time::sleep;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("clawzero-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn ipc_endpoint(dir: &std::path::Path) -> IpcEndpoint {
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
async fn full_gateway_v4_pairing_reconnect_and_node_invoke_round_trip() {
    let dir = temp_dir("gw-v4-e2e");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");

    // Seed a deterministic BQ27220 sysfs fixture so device.status battery parsing
    // is exercised identically on Windows and on battery-less Linux CI VMs.
    let battery_fixture_dir = dir.join("bq27220-0");
    std::fs::create_dir_all(&battery_fixture_dir).expect("create battery fixture dir");
    std::fs::write(battery_fixture_dir.join("capacity"), "48\n").unwrap();
    std::fs::write(battery_fixture_dir.join("status"), "Charging\n").unwrap();
    std::fs::write(battery_fixture_dir.join("voltage_now"), "3796000\n").unwrap();
    std::fs::write(battery_fixture_dir.join("current_now"), "546000\n").unwrap();
    std::fs::write(battery_fixture_dir.join("temp"), "259\n").unwrap();
    let initial_cfg = ClawZeroConfig {
        hardware: HardwareOverrides {
            power_supply_path: Some(battery_fixture_dir.to_string_lossy().to_string()),
            camera_bin: Some("mock".to_string()),
            ..HardwareOverrides::default()
        },
        ..ClawZeroConfig::default()
    };
    initial_cfg
        .save_atomic(&config_path)
        .expect("write initial test config");

    // --- Spin up local mock OpenClaw Gateway WS v4 server ---
    let gw_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock gateway");
    let gw_addr = gw_listener.local_addr().expect("mock gateway addr");
    let gw_url = format!("ws://{gw_addr}");

    let approved = Arc::new(AtomicBool::new(false));
    let connect_count = Arc::new(AtomicUsize::new(0));
    let observed_camera_advertised = Arc::new(AtomicBool::new(false));
    let observed_device_token_used = Arc::new(AtomicBool::new(false));
    let observed_invoke_results: Arc<Mutex<Vec<NodeInvokeResultParams>>> =
        Arc::new(Mutex::new(Vec::new()));

    let (gw_shutdown_tx, mut gw_shutdown_rx) = watch::channel(false);

    let gw_approved = Arc::clone(&approved);
    let gw_connects = Arc::clone(&connect_count);
    let gw_cam_adv = Arc::clone(&observed_camera_advertised);
    let gw_dt_used = Arc::clone(&observed_device_token_used);
    let gw_invoke_res = Arc::clone(&observed_invoke_results);

    let gw_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = gw_shutdown_rx.changed() => break,
                accepted = gw_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let approved = Arc::clone(&gw_approved);
                    let connects = Arc::clone(&gw_connects);
                    let cam_adv = Arc::clone(&gw_cam_adv);
                    let dt_used = Arc::clone(&gw_dt_used);
                    let invoke_res = Arc::clone(&gw_invoke_res);

                    tokio::spawn(async move {
                        let Ok(ws) = accept_async(stream).await else { return };
                        let (mut tx, mut rx) = ws.split();

                        // 1. Send connect.challenge
                        let nonce = format!("nonce-{}", connects.fetch_add(1, Ordering::SeqCst) + 1);
                        let ts = 1_737_264_000_000u64;
                        let challenge = GatewayFrame::Event(EventFrame {
                            event: "connect.challenge".to_string(),
                            payload: Some(json!({ "nonce": nonce, "ts": ts })),
                            seq: Some(0),
                        });
                        tx.send(Message::Text(serde_json::to_string(&challenge).unwrap().into()))
                            .await
                            .unwrap();

                        // 2. Receive signed connect request
                        let Some(Ok(Message::Text(raw_req))) = rx.next().await else { return };
                        let GatewayFrame::Req(RequestFrame { id, method, params }) =
                            serde_json::from_str(&raw_req).expect("parse connect frame")
                        else {
                            panic!("expected req frame");
                        };
                        assert_eq!(method, "connect");
                        let connect_params: ConnectParams =
                            serde_json::from_value(params.expect("connect params"))
                                .expect("decode connect params");

                        assert_eq!(connect_params.min_protocol, OPENCLAW_PROTOCOL_VERSION);
                        assert_eq!(connect_params.max_protocol, OPENCLAW_PROTOCOL_VERSION);
                        assert_eq!(connect_params.role, "node");
                        assert_eq!(connect_params.client.id, "node-host");
                        assert_eq!(connect_params.client.mode, "node");
                        assert_eq!(connect_params.device.signed_at, ts);
                        assert_eq!(connect_params.device.nonce, nonce);

                        let auth_token = connect_params.auth.as_ref().and_then(|a| {
                            a.device_token
                                .as_deref()
                                .or(a.bootstrap_token.as_deref())
                                .or(a.token.as_deref())
                        });

                        // Verify Ed25519 signature over v3 payload!
                        let payload_v3 = DeviceAuthPayloadV3 {
                            device_id: &connect_params.device.id,
                            client_id: &connect_params.client.id,
                            client_mode: &connect_params.client.mode,
                            role: &connect_params.role,
                            scopes: &[],
                            signed_at_ms: ts,
                            token: auth_token,
                            nonce: &nonce,
                            platform: Some(&connect_params.client.platform),
                            device_family: connect_params.client.device_family.as_deref(),
                        };
                        assert!(
                            verify_challenge_signature(
                                &connect_params.device.public_key,
                                &payload_v3.build_signing_string(),
                                &connect_params.device.signature,
                            ),
                            "Ed25519 challenge signature must verify!"
                        );

                        if !approved.load(Ordering::SeqCst) {
                            // First attempt must carry bootstrapToken and receive PAIRING_REQUIRED.
                            assert_eq!(
                                connect_params
                                    .auth
                                    .as_ref()
                                    .and_then(|a| a.bootstrap_token.as_deref()),
                                Some("qr-bootstrap-secret")
                            );
                            let err_res = GatewayFrame::Res(ResponseFrame {
                                id,
                                ok: false,
                                payload: None,
                                error: Some(ErrorShape {
                                    code: "UNAUTHORIZED".to_string(),
                                    message: "device pairing required".to_string(),
                                    details: Some(json!({
                                        "code": "PAIRING_REQUIRED",
                                        "reason": "not-paired",
                                        "requestId": "req-99"
                                    })),
                                    retryable: Some(true),
                                    retry_after_ms: None,
                                }),
                            });
                            let _ = tx
                                .send(Message::Text(serde_json::to_string(&err_res).unwrap().into()))
                                .await;
                            return;
                        }

                        let has_device_token = connect_params
                            .auth
                            .as_ref()
                            .and_then(|a| a.device_token.as_deref())
                            == Some("issued-device-token-abc");
                        if has_device_token {
                            dt_used.store(true, Ordering::SeqCst);
                            assert!(
                                connect_params
                                    .auth
                                    .as_ref()
                                    .and_then(|a| a.bootstrap_token.as_deref())
                                    .is_none(),
                                "one-time bootstrapToken must be cleared after pairing"
                            );
                        }
                        if connect_params.commands.iter().any(|c| c == "camera.snap") {
                            cam_adv.store(true, Ordering::SeqCst);
                        }

                        // Send hello-ok with deviceToken on first approval, omit on reconnect to verify both paths
                        let hello_auth = if has_device_token {
                            json!({
                                "method": "device-token",
                                "role": "node",
                                "scopes": ["node.invoke"]
                            })
                        } else {
                            json!({
                                "method": "bootstrap-token",
                                "deviceToken": "issued-device-token-abc",
                                "role": "node",
                                "scopes": ["node.invoke"],
                                "issuedAtMs": 1_737_264_001_000u64
                            })
                        };

                        let hello_res = GatewayFrame::Res(ResponseFrame {
                            id,
                            ok: true,
                            payload: Some(json!({
                                "type": "hello-ok",
                                "protocol": 4,
                                "auth": hello_auth,
                                "policy": {
                                    "maxPayload": 204800,
                                    "maxBufferedBytes": 1048576,
                                    "tickIntervalMs": 5000
                                }
                            })),
                            error: None,
                        });
                        tx.send(Message::Text(serde_json::to_string(&hello_res).unwrap().into()))
                            .await
                            .unwrap();

                        // If first connected session, send three node.invoke.request events!
                        if !has_device_token {
                            let inv1 = GatewayFrame::Event(EventFrame {
                                event: "node.invoke.request".to_string(),
                                payload: Some(json!({
                                    "id": "inv-1",
                                    "nodeId": connect_params.device.id,
                                    "command": "camera.snap"
                                })),
                                seq: Some(1),
                            });
                            let inv2 = GatewayFrame::Event(EventFrame {
                                event: "node.invoke.request".to_string(),
                                payload: Some(json!({
                                    "id": "inv-2",
                                    "nodeId": connect_params.device.id,
                                    "command": "device.info"
                                })),
                                seq: Some(2),
                            });
                            let inv3 = GatewayFrame::Event(EventFrame {
                                event: "node.invoke.request".to_string(),
                                payload: Some(json!({
                                    "id": "inv-3",
                                    "nodeId": connect_params.device.id,
                                    "command": "device.status"
                                })),
                                seq: Some(3),
                            });
                            tx.send(Message::Text(serde_json::to_string(&inv1).unwrap().into()))
                                .await
                                .unwrap();
                            tx.send(Message::Text(serde_json::to_string(&inv2).unwrap().into()))
                                .await
                                .unwrap();
                            tx.send(Message::Text(serde_json::to_string(&inv3).unwrap().into()))
                                .await
                                .unwrap();
                        } else if !connect_params.commands.iter().any(|c| c == "device.status")
                            && connect_params.commands.iter().any(|c| c == "camera.snap")
                        {
                            // On reconnect with telemetry disabled & camera enabled:
                            // - inv-4: device.status -> CAPABILITY_DISABLED
                            // - inv-5: camera.snap -> ok + valid base64 JPEG
                            let inv4 = GatewayFrame::Event(EventFrame {
                                event: "node.invoke.request".to_string(),
                                payload: Some(json!({
                                    "id": "inv-4",
                                    "nodeId": connect_params.device.id,
                                    "command": "device.status"
                                })),
                                seq: Some(4),
                            });
                            let inv5 = GatewayFrame::Event(EventFrame {
                                event: "node.invoke.request".to_string(),
                                payload: Some(json!({
                                    "id": "inv-5",
                                    "nodeId": connect_params.device.id,
                                    "command": "camera.snap",
                                    "paramsJSON": r#"{"maxWidth":640,"quality":0.75}"#
                                })),
                                seq: Some(5),
                            });
                            tx.send(Message::Text(serde_json::to_string(&inv4).unwrap().into()))
                                .await
                                .unwrap();
                            tx.send(Message::Text(serde_json::to_string(&inv5).unwrap().into()))
                                .await
                                .unwrap();
                        }

                        // Collect node.invoke.result frames until closed
                        while let Some(Ok(msg)) = rx.next().await {
                            match msg {
                                Message::Text(txt) => {
                                    if let Ok(GatewayFrame::Req(req)) =
                                        serde_json::from_str::<GatewayFrame>(&txt)
                                    {
                                        if req.method == "node.invoke.result" {
                                            if let Some(p) = req.params {
                                                if let Ok(parsed) =
                                                    serde_json::from_value::<NodeInvokeResultParams>(p)
                                                {
                                                    invoke_res.lock().await.push(parsed);
                                                }
                                            }
                                        }
                                    }
                                }
                                Message::Close(_) => break,
                                _ => {}
                            }
                        }
                    });
                }
            }
        }
    });

    // --- Spin up daemon IPC server + Gateway WS loop ---
    let (gw_cmd_tx, gw_cmd_rx) = mpsc::channel(16);
    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone())
            .expect("load daemon state")
            .with_gateway_tx(gw_cmd_tx),
    ));
    let ipc_server = IpcServer::bind(&ipc_endpoint(&dir), Arc::clone(&state))
        .await
        .expect("bind ipc");
    let ipc_client = IpcClient::new(ipc_server.bound_endpoint());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let ipc_task = tokio::spawn({
        let rx = shutdown_rx.clone();
        async move { ipc_server.serve(rx).await }
    });
    let gw_loop_task = tokio::spawn({
        let st = Arc::clone(&state);
        let rx = shutdown_rx.clone();
        async move {
            run_gateway_loop(
                st,
                gw_cmd_rx,
                rx,
                GatewayLoopConfig {
                    initial_backoff: Duration::from_millis(30),
                    max_backoff: Duration::from_millis(100),
                    pending_approval_backoff: Duration::from_millis(40),
                    handshake_timeout: Duration::from_secs(3),
                },
            )
            .await;
        }
    });

    // 1. Pair using an `openclaw qr` setup code (oc-pair://...)
    let qr_payload = PairingSetupPayload {
        url: gw_url.clone(),
        urls: None,
        bootstrap_token: "qr-bootstrap-secret".to_string(),
        expires_at_ms: None,
        tls_fingerprint: None,
    };
    let setup_code = format!(
        "oc-pair://{}",
        encode_pairing_setup_code(&qr_payload).expect("encode setup code")
    );
    let pair_resp = ipc_client
        .start_pairing(Some(setup_code), None, None)
        .await
        .expect("start_pairing via setup code");
    assert!(matches!(pair_resp, IpcResponse::Ok { .. }));

    // 2. Wait for PendingApproval state (requestId: req-99)
    let mut saw_pending = false;
    for _ in 0..50 {
        let st = ipc_client.status().await.expect("status");
        if st.connection_state == ConnectionState::PendingApproval {
            assert!(st
                .status_message
                .as_deref()
                .unwrap_or("")
                .contains("req-99"));
            saw_pending = true;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_pending, "daemon should enter PendingApproval");

    // 3. Approve device on mock Gateway -> daemon should connect & persist deviceToken
    approved.store(true, Ordering::SeqCst);

    let mut saw_connected = false;
    for _ in 0..50 {
        let st = ipc_client.status().await.expect("status");
        if st.connection_state == ConnectionState::Connected
            && st.last_command.as_deref() == Some("device.status")
        {
            saw_connected = true;
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(
        saw_connected,
        "daemon should connect and process node.invoke.request"
    );

    // Verify persisted deviceToken on disk
    let persisted = CredentialStore::load_or_create(&credentials_path).expect("reload creds");
    assert_eq!(
        persisted.grant.as_ref().map(|g| g.device_token.as_str()),
        Some("issued-device-token-abc")
    );

    // Verify node.invoke.result responses:
    // - inv-1: camera.snap -> CAPABILITY_DISABLED
    // - inv-2: device.info -> ok + valid DeviceInfoPayload JSON
    // - inv-3: device.status -> ok + valid DeviceStatusPayload JSON
    for _ in 0..30 {
        if observed_invoke_results.lock().await.len() >= 3 {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    {
        let results = observed_invoke_results.lock().await;
        assert_eq!(results.len(), 3);

        assert_eq!(results[0].id, "inv-1");
        assert!(!results[0].ok);
        assert_eq!(
            results[0].error.as_ref().and_then(|e| e.code.as_deref()),
            Some("CAPABILITY_DISABLED")
        );

        assert_eq!(results[1].id, "inv-2");
        assert!(results[1].ok);
        let info_json = results[1]
            .payload_json
            .as_deref()
            .expect("device.info payloadJSON");
        assert!(info_json.len() <= MAX_NODE_INVOKE_RESULT_BYTES);
        let info: DeviceInfoPayload =
            serde_json::from_str(info_json).expect("valid DeviceInfoPayload");
        assert_eq!(info.model_identifier, "M5Stack-CardputerZero");
        assert_eq!(info.app_version, env!("CARGO_PKG_VERSION"));
        assert!(info.cpu_count >= 1);

        assert_eq!(results[2].id, "inv-3");
        assert!(results[2].ok);
        let status_json = results[2]
            .payload_json
            .as_deref()
            .expect("device.status payloadJSON");
        assert!(status_json.len() <= MAX_NODE_INVOKE_RESULT_BYTES);
        let status: DeviceStatusPayload =
            serde_json::from_str(status_json).expect("valid DeviceStatusPayload");
        assert!(status.memory.total_bytes > 0);
        assert!(status.storage.total_bytes > 0);
        assert!(status.cpu.cores >= 1);
        assert_eq!(status.battery.level_percent, Some(48));
        assert_eq!(status.battery.state, "charging");
        assert_eq!(status.battery.voltage_mv, Some(3796));
    }

    // 4. Enable camera & disable telemetry -> triggers reconnect using persisted deviceToken
    let updated = ipc_client
        .set_capability(Capability::Camera, true)
        .await
        .expect("enable camera");
    assert!(updated.capabilities.camera_enabled);

    let updated = ipc_client
        .set_capability(Capability::Telemetry, false)
        .await
        .expect("disable telemetry");
    assert!(!updated.capabilities.telemetry_enabled);

    for _ in 0..50 {
        if observed_device_token_used.load(Ordering::SeqCst)
            && observed_camera_advertised.load(Ordering::SeqCst)
            && observed_invoke_results.lock().await.len() >= 5
        {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(
        observed_device_token_used.load(Ordering::SeqCst),
        "reconnect must authenticate with persisted deviceToken"
    );
    assert!(
        observed_camera_advertised.load(Ordering::SeqCst),
        "reconnect after toggling camera must advertise camera.snap"
    );
    {
        let results = observed_invoke_results.lock().await;
        let inv4 = results
            .iter()
            .find(|r| r.id == "inv-4")
            .expect("inv-4 result when telemetry disabled");
        assert!(!inv4.ok);
        assert_eq!(
            inv4.error.as_ref().and_then(|e| e.code.as_deref()),
            Some("CAPABILITY_DISABLED")
        );

        let inv5 = results
            .iter()
            .find(|r| r.id == "inv-5")
            .expect("inv-5 camera.snap result when camera enabled");
        assert!(inv5.ok);
        let snap_json = inv5
            .payload_json
            .as_deref()
            .expect("camera.snap payloadJSON");
        assert!(snap_json.len() <= MAX_NODE_INVOKE_RESULT_BYTES);
        let snap: CameraSnapPayload =
            serde_json::from_str(snap_json).expect("valid CameraSnapPayload");
        assert_eq!(snap.format, "jpg");
        assert!(snap.width >= 1 && snap.height >= 1);
        let jpeg_bytes = STANDARD
            .decode(&snap.base64)
            .expect("valid standard base64");
        assert_eq!(&jpeg_bytes[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg_bytes[jpeg_bytes.len() - 2..], &[0xFF, 0xD9]);
    }

    // 5. Clean disconnect and shutdown
    let disc = ipc_client.disconnect(false).await.expect("disconnect");
    assert!(matches!(disc, IpcResponse::Ok { .. }));

    let _ = shutdown_tx.send(true);
    let _ = gw_shutdown_tx.send(true);
    let _ = ipc_task.await;
    let _ = gw_loop_task.await;
    let _ = gw_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn device_token_mismatch_halts_reconnect_and_surfaces_repair_hint() {
    let dir = temp_dir("gw-token-mismatch");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");

    let gw_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock gateway");
    let gw_addr = gw_listener.local_addr().expect("mock gateway addr");
    let gw_url = format!("ws://{gw_addr}");

    // Seed saved credentials with a revoked/stale deviceToken.
    let mut creds = CredentialStore::load_or_create(&credentials_path).expect("init creds");
    creds.gateway_url = Some(gw_url.clone());
    creds.grant = Some(DeviceGrant {
        device_token: "revoked-stale-token".to_string(),
        role: "node".to_string(),
        scopes: vec![],
        issued_at_ms: Some(1_737_264_000_000),
    });
    creds.save_atomic(&credentials_path).expect("save creds");

    let attempts = Arc::new(AtomicUsize::new(0));
    let (gw_shutdown_tx, mut gw_shutdown_rx) = watch::channel(false);
    let gw_attempts = Arc::clone(&attempts);

    let gw_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = gw_shutdown_rx.changed() => break,
                accepted = gw_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let count = gw_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::spawn(async move {
                        let Ok(ws) = accept_async(stream).await else { return };
                        let (mut tx, mut rx) = ws.split();
                        let challenge = GatewayFrame::Event(EventFrame {
                            event: "connect.challenge".to_string(),
                            payload: Some(json!({ "nonce": format!("n-{count}"), "ts": 1_737_264_000_000u64 })),
                            seq: Some(0),
                        });
                        let _ = tx.send(Message::Text(serde_json::to_string(&challenge).unwrap().into())).await;
                        if let Some(Ok(Message::Text(raw_req))) = rx.next().await {
                            if let Ok(GatewayFrame::Req(RequestFrame { id, .. })) =
                                serde_json::from_str::<GatewayFrame>(&raw_req)
                            {
                                let err_res = GatewayFrame::Res(ResponseFrame {
                                    id,
                                    ok: false,
                                    payload: None,
                                    error: Some(ErrorShape {
                                        code: "UNAUTHORIZED".to_string(),
                                        message: "unauthorized: device token mismatch".to_string(),
                                        details: Some(json!({
                                            "code": "AUTH_DEVICE_TOKEN_MISMATCH"
                                        })),
                                        retryable: Some(false),
                                        retry_after_ms: None,
                                    }),
                                });
                                let _ = tx
                                    .send(Message::Text(serde_json::to_string(&err_res).unwrap().into()))
                                    .await;
                            }
                        }
                    });
                }
            }
        }
    });

    let (gw_cmd_tx, gw_cmd_rx) = mpsc::channel(16);
    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone())
            .expect("load daemon state")
            .with_gateway_tx(gw_cmd_tx),
    ));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let gw_loop_task = tokio::spawn({
        let st = Arc::clone(&state);
        let rx = shutdown_rx.clone();
        async move {
            run_gateway_loop(
                st,
                gw_cmd_rx,
                rx,
                GatewayLoopConfig {
                    initial_backoff: Duration::from_millis(20),
                    max_backoff: Duration::from_millis(40),
                    pending_approval_backoff: Duration::from_millis(20),
                    handshake_timeout: Duration::from_secs(2),
                },
            )
            .await;
        }
    });

    // Wait long enough that a retry loop would have attempted many reconnects.
    sleep(Duration::from_millis(200)).await;

    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "daemon must halt reconnect loop after AUTH_DEVICE_TOKEN_MISMATCH"
    );
    let snapshot = state.lock().await.status_snapshot();
    assert_eq!(snapshot.connection_state, ConnectionState::Disconnected);
    let msg = snapshot.status_message.unwrap_or_default();
    assert!(msg.contains("--disconnect --forget"), "msg was: {msg}");
    assert!(msg.contains("--pair"), "msg was: {msg}");

    let _ = shutdown_tx.send(true);
    let _ = gw_shutdown_tx.send(true);
    let _ = gw_loop_task.await;
    let _ = gw_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sensors_read_disabled_and_enabled_over_gateway() {
    let dir = temp_dir("gw-sensors");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");
    let ipc_endpoint_cfg = ipc_endpoint(&dir);

    let gw_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock gateway");
    let gw_addr = gw_listener.local_addr().expect("gateway addr");
    let gw_url = format!("ws://{gw_addr}");

    // Pre-seed a paired credential store so the daemon connects immediately.
    let mut creds = CredentialStore::load_or_create(&credentials_path).expect("create creds");
    creds.gateway_url = Some(gw_url.clone());
    creds.grant = Some(DeviceGrant {
        device_token: "sensors-test-token".to_string(),
        role: "node".to_string(),
        scopes: vec![],
        issued_at_ms: Some(1_737_264_000_000),
    });
    creds.save_atomic(&credentials_path).expect("save creds");

    let observed_results: Arc<Mutex<Vec<NodeInvokeResultParams>>> =
        Arc::new(Mutex::new(Vec::new()));
    let observed_sensors_advertised = Arc::new(AtomicBool::new(false));
    let (gw_shutdown_tx, mut gw_shutdown_rx) = watch::channel(false);

    let gw_results = Arc::clone(&observed_results);
    let gw_adv = Arc::clone(&observed_sensors_advertised);
    let gw_task = tokio::spawn(async move {
        let mut conn_num: u32 = 0;
        loop {
            tokio::select! {
                _ = gw_shutdown_rx.changed() => break,
                accepted = gw_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    conn_num += 1;
                    let this_conn = conn_num;
                    let results_ref = Arc::clone(&gw_results);
                    let adv_ref = Arc::clone(&gw_adv);
                    tokio::spawn(async move {
                        let Ok(ws) = accept_async(stream).await else { return };
                        let (mut tx, mut rx) = ws.split();
                        let challenge = GatewayFrame::Event(EventFrame {
                            event: "connect.challenge".to_string(),
                            payload: Some(json!({ "nonce": format!("s-{this_conn}"), "ts": 1_737_264_000_000u64 })),
                            seq: Some(0),
                        });
                        let _ = tx.send(Message::Text(serde_json::to_string(&challenge).unwrap().into())).await;

                        let Some(Ok(Message::Text(raw_req))) = rx.next().await else { return };
                        let Ok(GatewayFrame::Req(RequestFrame { id, params, .. })) =
                            serde_json::from_str::<GatewayFrame>(&raw_req)
                        else {
                            return;
                        };
                        let connect_params: ConnectParams =
                            serde_json::from_value(params.unwrap()).expect("ConnectParams");
                        let has_sensors = connect_params.caps.iter().any(|c| c == "sensors")
                            && connect_params.commands.iter().any(|c| c == "sensors.read");
                        if has_sensors {
                            adv_ref.store(true, Ordering::SeqCst);
                        }

                        let hello = GatewayFrame::Res(ResponseFrame {
                            id,
                            ok: true,
                            payload: Some(json!({
                                "type": "hello-ok",
                                "protocol": 4,
                                "policy": { "tickIntervalMs": 30000 }
                            })),
                            error: None,
                        });
                        let _ = tx.send(Message::Text(serde_json::to_string(&hello).unwrap().into())).await;

                        let inv_id = if has_sensors { "sens-enabled" } else { "sens-disabled" };
                        let inv = GatewayFrame::Event(EventFrame {
                            event: "node.invoke.request".to_string(),
                            payload: Some(json!({
                                "id": inv_id,
                                "nodeId": connect_params.device.id,
                                "command": "sensors.read",
                                "paramsJSON": "{\"include\":[\"imu\",\"grove\"]}",
                                "timeoutMs": 5000
                            })),
                            seq: Some(1),
                        });
                        let _ = tx.send(Message::Text(serde_json::to_string(&inv).unwrap().into())).await;

                        while let Some(Ok(Message::Text(msg))) = rx.next().await {
                            if let Ok(GatewayFrame::Req(RequestFrame { method, params, .. })) =
                                serde_json::from_str::<GatewayFrame>(&msg)
                            {
                                if method == "node.invoke.result" {
                                    if let Some(p) = params {
                                        if let Ok(res) = serde_json::from_value::<NodeInvokeResultParams>(p) {
                                            results_ref.lock().await.push(res);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }
    });

    let (gw_cmd_tx, gw_cmd_rx) = mpsc::channel(16);
    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone())
            .expect("load daemon state")
            .with_gateway_tx(gw_cmd_tx),
    ));
    let ipc_server = IpcServer::bind(&ipc_endpoint_cfg, Arc::clone(&state))
        .await
        .expect("bind ipc");
    let bound_ipc = ipc_server.bound_endpoint();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let ipc_task = tokio::spawn({
        let rx = shutdown_rx.clone();
        async move { ipc_server.serve(rx).await }
    });
    let gw_loop_task = tokio::spawn({
        let st = Arc::clone(&state);
        let rx = shutdown_rx.clone();
        async move {
            run_gateway_loop(
                st,
                gw_cmd_rx,
                rx,
                GatewayLoopConfig {
                    initial_backoff: Duration::from_millis(20),
                    max_backoff: Duration::from_millis(40),
                    pending_approval_backoff: Duration::from_millis(20),
                    handshake_timeout: Duration::from_secs(2),
                },
            )
            .await;
        }
    });

    // Wait for initial disabled sensors.read result
    for _ in 0..50 {
        if !observed_results.lock().await.is_empty() {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    {
        let results = observed_results.lock().await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "sens-disabled");
        assert!(!results[0].ok);
        assert_eq!(
            results[0].error.as_ref().and_then(|e| e.code.as_deref()),
            Some("SENSORS_DISABLED")
        );
    }

    // Enable sensors via IPC -> triggers reconnect advertising sensors.read
    let ipc_client = IpcClient::new(bound_ipc);
    let st = ipc_client
        .set_capability(Capability::Sensors, true)
        .await
        .expect("enable sensors");
    assert!(st.sensors_enabled);

    for _ in 0..60 {
        if observed_sensors_advertised.load(Ordering::SeqCst)
            && observed_results.lock().await.len() >= 2
        {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(observed_sensors_advertised.load(Ordering::SeqCst));
    {
        let results = observed_results.lock().await;
        let enabled_res = results
            .iter()
            .find(|r| r.id == "sens-enabled")
            .expect("sens-enabled invoke result");
        assert!(enabled_res.ok);
        let payload_json = enabled_res
            .payload_json
            .as_deref()
            .expect("sensors.read payloadJSON");
        assert!(payload_json.len() <= MAX_NODE_INVOKE_RESULT_BYTES);
        let val: serde_json::Value = serde_json::from_str(payload_json).expect("valid JSON");
        assert!(val.get("timestamp").and_then(|v| v.as_str()).is_some());
        assert!(val.get("grove").is_some());
    }

    let _ = shutdown_tx.send(true);
    let _ = gw_shutdown_tx.send(true);
    let _ = ipc_task.await;
    let _ = gw_loop_task.await;
    let _ = gw_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn two_way_chat_subscribe_send_prompt_and_receive_reply() {
    let dir = temp_dir("gw-chat-prompt");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");
    let ipc_endpoint_cfg = ipc_endpoint(&dir);

    let gw_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock gateway");
    let gw_addr = gw_listener.local_addr().expect("gateway addr");
    let gw_url = format!("ws://{gw_addr}");

    let mut creds = CredentialStore::load_or_create(&credentials_path).expect("create creds");
    let canonical_session_key = format!("agent:main:node-{}", creds.device_id);
    creds.gateway_url = Some(gw_url.clone());
    creds.grant = Some(DeviceGrant {
        device_token: "node-device-token-keep".to_string(),
        role: "node".to_string(),
        scopes: vec![],
        issued_at_ms: Some(1_737_264_000_000),
    });
    creds.save_atomic(&credentials_path).expect("save creds");

    let operator_approved = Arc::new(AtomicBool::new(false));
    let observed_op_subscribe = Arc::new(AtomicBool::new(false));
    let observed_node_chat_sub = Arc::new(AtomicBool::new(false));
    let chat_send_count = Arc::new(AtomicUsize::new(0));
    let (gw_shutdown_tx, mut gw_shutdown_rx) = watch::channel(false);

    let gw_approved = Arc::clone(&operator_approved);
    let gw_sub = Arc::clone(&observed_op_subscribe);
    let gw_node_sub = Arc::clone(&observed_node_chat_sub);
    let gw_sends = Arc::clone(&chat_send_count);
    let canonical_sk_clone = canonical_session_key.clone();
    let gw_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = gw_shutdown_rx.changed() => break,
                accepted = gw_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let approved_ref = Arc::clone(&gw_approved);
                    let sub_ref = Arc::clone(&gw_sub);
                    let node_sub_ref = Arc::clone(&gw_node_sub);
                    let sends_ref = Arc::clone(&gw_sends);
                    let sk = canonical_sk_clone.clone();
                    tokio::spawn(async move {
                        let Ok(ws) = accept_async(stream).await else { return };
                        let (mut tx, mut rx) = ws.split();

                        let challenge = GatewayFrame::Event(EventFrame {
                            event: "connect.challenge".to_string(),
                            payload: Some(json!({ "nonce": "chat-n1", "ts": 1_737_264_000_000u64 })),
                            seq: Some(0),
                        });
                        let _ = tx.send(Message::Text(serde_json::to_string(&challenge).unwrap().into())).await;

                        let Some(Ok(Message::Text(raw_connect))) = rx.next().await else { return };
                        let Ok(GatewayFrame::Req(RequestFrame { id, params, .. })) =
                            serde_json::from_str::<GatewayFrame>(&raw_connect)
                        else {
                            return;
                        };
                        let connect_params: ConnectParams =
                            serde_json::from_value(params.unwrap()).expect("ConnectParams");

                        if connect_params.role == "operator" {
                            assert_eq!(connect_params.client.id, "openclaw-linux");
                            assert_eq!(connect_params.client.mode, "backend");
                            assert_eq!(
                                connect_params.scopes,
                                vec!["operator.read", "operator.write", "operator.talk"]
                            );
                            if !approved_ref.load(Ordering::SeqCst) {
                                let err_res = GatewayFrame::Res(ResponseFrame {
                                    id,
                                    ok: false,
                                    payload: None,
                                    error: Some(ErrorShape {
                                        code: "UNAUTHORIZED".to_string(),
                                        message: "pairing required (role-upgrade)".to_string(),
                                        details: Some(json!({
                                            "reason": "role-upgrade",
                                            "requestId": "op-req-1"
                                        })),
                                        retryable: Some(true),
                                        retry_after_ms: None,
                                    }),
                                });
                                let _ = tx.send(Message::Text(serde_json::to_string(&err_res).unwrap().into())).await;
                                return;
                            }
                            let hello = GatewayFrame::Res(ResponseFrame {
                                id,
                                ok: true,
                                payload: Some(json!({
                                    "type": "hello-ok",
                                    "protocol": 4,
                                    "auth": {
                                        "deviceToken": "operator-device-token-xyz",
                                        "role": "operator",
                                        "scopes": ["operator.read", "operator.write", "operator.talk"]
                                    },
                                    "policy": { "tickIntervalMs": 30000 }
                                })),
                                error: None,
                            });
                            let _ = tx.send(Message::Text(serde_json::to_string(&hello).unwrap().into())).await;
                        } else {
                            let hello = GatewayFrame::Res(ResponseFrame {
                                id,
                                ok: true,
                                payload: Some(json!({
                                    "type": "hello-ok",
                                    "protocol": 4,
                                    "policy": { "tickIntervalMs": 30000 }
                                })),
                                error: None,
                            });
                            let _ = tx.send(Message::Text(serde_json::to_string(&hello).unwrap().into())).await;
                        }

                        while let Some(Ok(Message::Text(msg))) = rx.next().await {
                            if let Ok(GatewayFrame::Req(RequestFrame { id, method, params })) =
                                serde_json::from_str::<GatewayFrame>(&msg)
                            {
                                if method == "node.event" {
                                    node_sub_ref.store(true, Ordering::SeqCst);
                                } else if method == "sessions.messages.subscribe" {
                                    let p = params.unwrap_or_default();
                                    let obj = p.as_object().expect("subscribe params object");
                                    assert_eq!(obj.len(), 1);
                                    assert_eq!(obj["key"], sk);
                                    sub_ref.store(true, Ordering::SeqCst);
                                    let ack = GatewayFrame::Res(ResponseFrame {
                                        id,
                                        ok: true,
                                        payload: Some(json!({ "ok": true })),
                                        error: None,
                                    });
                                    let _ = tx.send(Message::Text(serde_json::to_string(&ack).unwrap().into())).await;
                                } else if method == "chat.send" {
                                    let p = params.unwrap_or_default();
                                    let obj = p.as_object().expect("chat.send params object");
                                    assert_eq!(obj.len(), 3);
                                    assert_eq!(obj["sessionKey"], sk);
                                    assert!(!obj["idempotencyKey"].as_str().unwrap().is_empty());
                                    let turn = sends_ref.fetch_add(1, Ordering::SeqCst) + 1;
                                    let ack = GatewayFrame::Res(ResponseFrame {
                                        id,
                                        ok: true,
                                        payload: Some(json!({ "runId": "reused-session-run-id", "status": "started" })),
                                        error: None,
                                    });
                                    let _ = tx.send(Message::Text(serde_json::to_string(&ack).unwrap().into())).await;

                                    // Exact OpenClaw 2026.12.18 sequence: delta("pong") -> empty replace=true delta -> final(empty)
                                    let reply_text = if turn == 1 { "pong" } else { "pong-2" };
                                    let base_seq = (turn as u64) * 10;
                                    let delta_1 = GatewayFrame::Event(EventFrame {
                                        event: "chat".to_string(),
                                        payload: Some(json!({
                                            "sessionKey": sk,
                                            "runId": "reused-session-run-id",
                                            "state": "delta",
                                            "deltaText": reply_text
                                        })),
                                        seq: Some(base_seq + 1),
                                    });
                                    let _ = tx.send(Message::Text(serde_json::to_string(&delta_1).unwrap().into())).await;

                                    let delta_empty_replace = GatewayFrame::Event(EventFrame {
                                        event: "chat".to_string(),
                                        payload: Some(json!({
                                            "sessionKey": sk,
                                            "runId": "reused-session-run-id",
                                            "state": "delta",
                                            "deltaText": "",
                                            "replace": true,
                                            "message": { "role": "assistant", "content": [{ "type": "text", "text": "" }] }
                                        })),
                                        seq: Some(base_seq + 2),
                                    });
                                    let _ = tx.send(Message::Text(serde_json::to_string(&delta_empty_replace).unwrap().into())).await;

                                    let final_ev = GatewayFrame::Event(EventFrame {
                                        event: "chat".to_string(),
                                        payload: Some(json!({
                                            "sessionKey": sk,
                                            "runId": "reused-session-run-id",
                                            "state": "final",
                                            "message": { "role": "assistant", "content": [{ "type": "text", "text": "" }] }
                                        })),
                                        seq: Some(base_seq + 3),
                                    });
                                    let _ = tx.send(Message::Text(serde_json::to_string(&final_ev).unwrap().into())).await;
                                }
                            }
                        }
                    });
                }
            }
        }
    });

    let (gw_cmd_tx, gw_cmd_rx) = mpsc::channel(16);
    let (op_cmd_tx, op_cmd_rx) = mpsc::channel(16);
    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone())
            .expect("load daemon state")
            .with_gateway_tx(gw_cmd_tx)
            .with_operator_tx(op_cmd_tx),
    ));
    let ipc_server = IpcServer::bind(&ipc_endpoint_cfg, Arc::clone(&state))
        .await
        .expect("bind ipc");
    let bound_ipc = ipc_server.bound_endpoint();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let fast_cfg = GatewayLoopConfig {
        initial_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(40),
        pending_approval_backoff: Duration::from_millis(30),
        handshake_timeout: Duration::from_secs(2),
    };
    let ipc_task = tokio::spawn({
        let rx = shutdown_rx.clone();
        async move { ipc_server.serve(rx).await }
    });
    let gw_loop_task = tokio::spawn({
        let st = Arc::clone(&state);
        let rx = shutdown_rx.clone();
        let cfg = fast_cfg.clone();
        async move { run_gateway_loop(st, gw_cmd_rx, rx, cfg).await }
    });
    let op_loop_task = tokio::spawn({
        let st = Arc::clone(&state);
        let rx = shutdown_rx.clone();
        async move { run_operator_loop(st, op_cmd_rx, rx, fast_cfg).await }
    });

    let ipc_client = IpcClient::new(bound_ipc);

    // 1. Before approval: operator_state == AwaitingApproval, send_prompt fails immediately without hanging
    for _ in 0..60 {
        let st = ipc_client.status().await.expect("status");
        if st.operator_state == clawzero_common::ipc::OperatorState::AwaitingApproval {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let pre_st = ipc_client.status().await.expect("status before approval");
    assert_eq!(
        pre_st.operator_state,
        clawzero_common::ipc::OperatorState::AwaitingApproval
    );
    assert!(ipc_client.send_prompt("ping".to_string()).await.is_err());
    assert!(!ipc_client.status().await.expect("status").awaiting_reply);

    // 2. Approve operator role upgrade -> connects, persists operator_device_token, subscribes
    operator_approved.store(true, Ordering::SeqCst);
    for _ in 0..80 {
        if observed_op_subscribe.load(Ordering::SeqCst) {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(observed_op_subscribe.load(Ordering::SeqCst));
    assert!(
        !observed_node_chat_sub.load(Ordering::SeqCst),
        "node socket must NOT send chat.subscribe"
    );

    // Verify operator_device_token persisted WITHOUT clobbering node device_token
    {
        let guard = state.lock().await;
        assert_eq!(
            guard
                .credentials()
                .grant
                .as_ref()
                .map(|g| g.device_token.as_str()),
            Some("node-device-token-keep")
        );
        assert_eq!(
            guard.stored_operator_device_token().as_deref(),
            Some("operator-device-token-xyz")
        );
    }

    // 3. Turn 1: send "ping" -> receives "pong" despite empty replace=true delta & empty final
    let (id1, sk1) = ipc_client
        .send_prompt("ping".to_string())
        .await
        .expect("turn 1 send_prompt");
    assert_eq!(id1, 1);
    assert_eq!(sk1, canonical_session_key);

    for _ in 0..60 {
        if ipc_client.list_notifications().await.expect("list").len() >= 2 {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let after_t1 = ipc_client.list_notifications().await.expect("list t1");
    assert_eq!(after_t1[0].title, "OpenClaw");
    assert_eq!(after_t1[0].body, "pong");
    assert_eq!(after_t1[1].title, "You");
    assert_eq!(after_t1[1].body, "ping");
    assert!(!ipc_client.status().await.expect("status").awaiting_reply);

    // 4. Turn 2: reusing same runId on Gateway still delivers "pong-2" cleanly!
    let (id2, _) = ipc_client
        .send_prompt("ping again".to_string())
        .await
        .expect("turn 2 send_prompt");
    assert_eq!(id2, 3);
    for _ in 0..60 {
        if ipc_client.list_notifications().await.expect("list").len() >= 4 {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let after_t2 = ipc_client.list_notifications().await.expect("list t2");
    assert_eq!(after_t2[0].title, "OpenClaw");
    assert_eq!(after_t2[0].body, "pong-2");
    assert_eq!(after_t2[1].title, "You");
    assert_eq!(after_t2[1].body, "ping again");
    assert_eq!(chat_send_count.load(Ordering::SeqCst), 2);

    let _ = shutdown_tx.send(true);
    let _ = gw_shutdown_tx.send(true);
    let _ = ipc_task.await;
    let _ = gw_loop_task.await;
    let _ = op_loop_task.await;
    let _ = gw_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn operator_tts_speak_rpc_and_ptt_short_tap_and_cancel_guards() {
    let dir = temp_dir("gw-tts-ptt");
    let config_path = dir.join("config.json");
    let credentials_path = dir.join("credentials.json");
    let ipc_endpoint_cfg = ipc_endpoint(&dir);

    let gw_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock gateway");
    let gw_addr = gw_listener.local_addr().expect("gateway addr");
    let gw_url = format!("ws://{gw_addr}");

    let mut creds = CredentialStore::load_or_create(&credentials_path).expect("create creds");
    creds.gateway_url = Some(gw_url.clone());
    creds.operator_device_token = Some("op-tts-token".to_string());
    creds.save_atomic(&credentials_path).expect("save creds");

    // Seed config with mic + speaker enabled and an STT URL (which must NOT be called on short tap or cancel)
    let mut cfg = clawzero_common::config::ClawZeroConfig {
        gateway_url: Some(gw_url.clone()),
        audio_mic_enabled: true,
        audio_speaker_enabled: true,
        ..clawzero_common::config::ClawZeroConfig::default()
    };
    cfg.voice.stt_url = Some("http://127.0.0.1:9/v1/audio/transcriptions".to_string());
    cfg.save_atomic(&config_path).expect("save config");

    let observed_tts_speak = Arc::new(AtomicBool::new(false));
    let (gw_shutdown_tx, mut gw_shutdown_rx) = watch::channel(false);

    let gw_tts = Arc::clone(&observed_tts_speak);
    let gw_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = gw_shutdown_rx.changed() => break,
                accepted = gw_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let tts_ref = Arc::clone(&gw_tts);
                    tokio::spawn(async move {
                        let Ok(ws) = accept_async(stream).await else { return };
                        let (mut tx, mut rx) = ws.split();

                        let challenge = GatewayFrame::Event(EventFrame {
                            event: "connect.challenge".to_string(),
                            payload: Some(json!({ "nonce": "tts-n1", "ts": 1_737_264_000_000u64 })),
                            seq: Some(0),
                        });
                        let _ = tx.send(Message::Text(serde_json::to_string(&challenge).unwrap().into())).await;

                        let Some(Ok(Message::Text(raw_connect))) = rx.next().await else { return };
                        let Ok(GatewayFrame::Req(RequestFrame { id, .. })) =
                            serde_json::from_str::<GatewayFrame>(&raw_connect)
                        else {
                            return;
                        };
                        let hello = GatewayFrame::Res(ResponseFrame {
                            id,
                            ok: true,
                            payload: Some(json!({
                                "type": "hello-ok",
                                "protocol": 4,
                                "policy": { "tickIntervalMs": 30000 }
                            })),
                            error: None,
                        });
                        let _ = tx.send(Message::Text(serde_json::to_string(&hello).unwrap().into())).await;

                        while let Some(Ok(Message::Text(msg))) = rx.next().await {
                            if let Ok(GatewayFrame::Req(RequestFrame { id, method, params })) =
                                serde_json::from_str::<GatewayFrame>(&msg)
                            {
                                if method == "sessions.messages.subscribe" {
                                    let ack = GatewayFrame::Res(ResponseFrame {
                                        id,
                                        ok: true,
                                        payload: Some(json!({ "ok": true })),
                                        error: None,
                                    });
                                    let _ = tx.send(Message::Text(serde_json::to_string(&ack).unwrap().into())).await;
                                } else if method == "tts.speak" {
                                    let p = params.unwrap_or_default();
                                    assert_eq!(p.get("text").and_then(|v| v.as_str()), Some("Hello Cardputer Zero"));
                                    tts_ref.store(true, Ordering::SeqCst);
                                    let wav = clawzero_daemon::audio::build_wav_pcm16_mono(&vec![0u8; 3_200], 16_000);
                                    let b64 = STANDARD.encode(&wav);
                                    let res = GatewayFrame::Res(ResponseFrame {
                                        id,
                                        ok: true,
                                        payload: Some(json!({
                                            "audioBase64": b64,
                                            "provider": "mock-kokoro",
                                            "outputFormat": "wav",
                                            "mimeType": "audio/wav",
                                            "fileExtension": ".wav"
                                        })),
                                        error: None,
                                    });
                                    let _ = tx.send(Message::Text(serde_json::to_string(&res).unwrap().into())).await;
                                }
                            }
                        }
                    });
                }
            }
        }
    });

    // Enable mock audio so ALSA subprocesses are bypassed cleanly on CI VMs
    std::env::set_var(clawzero_daemon::audio::AUDIO_MOCK_ENV, "1");

    let (op_cmd_tx, op_cmd_rx) = mpsc::channel(16);
    let state = Arc::new(Mutex::new(
        DaemonState::load(config_path.clone(), credentials_path.clone())
            .expect("load daemon state")
            .with_operator_tx(op_cmd_tx),
    ));
    let ipc_server = IpcServer::bind(&ipc_endpoint_cfg, Arc::clone(&state))
        .await
        .expect("bind ipc");
    let bound_ipc = ipc_server.bound_endpoint();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let fast_cfg = GatewayLoopConfig {
        initial_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(40),
        pending_approval_backoff: Duration::from_millis(30),
        handshake_timeout: Duration::from_secs(2),
    };
    let ipc_task = tokio::spawn({
        let rx = shutdown_rx.clone();
        async move { ipc_server.serve(rx).await }
    });
    let op_loop_task = tokio::spawn({
        let st = Arc::clone(&state);
        let rx = shutdown_rx.clone();
        async move { run_operator_loop(st, op_cmd_rx, rx, fast_cfg).await }
    });

    let ipc_client = IpcClient::new(bound_ipc);
    for _ in 0..60 {
        let st = ipc_client.status().await.expect("status");
        if st.operator_state == clawzero_common::ipc::OperatorState::Connected {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }

    // 1. Verify tts.speak RPC end-to-end via SpeakText IPC
    let speak_resp = ipc_client
        .speak_text("Hello **Cardputer Zero**".to_string())
        .await
        .expect("speak_text IPC");
    assert!(matches!(speak_resp, IpcResponse::Ok { .. }));
    assert!(observed_tts_speak.load(Ordering::SeqCst));

    // 2. Verify < 350 ms short tap discards cleanly with "Hold Space to talk" (no STT call)
    let st_rec = ipc_client.ptt_start().await.expect("ptt_start");
    assert_eq!(
        st_rec.voice_state,
        clawzero_common::ipc::VoiceState::Recording
    );
    let st_short = ipc_client.ptt_stop().await.expect("ptt_stop short tap");
    assert_eq!(st_short.voice_state, clawzero_common::ipc::VoiceState::Idle);
    assert_eq!(st_short.voice_error.as_deref(), Some("Hold Space to talk"));

    // 3. Verify PttCancel discards cleanly without calling STT
    let st_rec2 = ipc_client.ptt_start().await.expect("ptt_start 2");
    assert_eq!(
        st_rec2.voice_state,
        clawzero_common::ipc::VoiceState::Recording
    );
    let st_cancelled = ipc_client.ptt_cancel().await.expect("ptt_cancel");
    assert_eq!(
        st_cancelled.voice_state,
        clawzero_common::ipc::VoiceState::Idle
    );
    assert!(st_cancelled.voice_error.is_none());

    // 4. Verify SetTtsForTypedPrompts persists
    let st_tts = ipc_client
        .set_tts_for_typed_prompts(true)
        .await
        .expect("set_tts_for_typed_prompts");
    assert!(st_tts.tts_for_typed_prompts);

    let _ = shutdown_tx.send(true);
    let _ = gw_shutdown_tx.send(true);
    let _ = ipc_task.await;
    let _ = op_loop_task.await;
    let _ = gw_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}
