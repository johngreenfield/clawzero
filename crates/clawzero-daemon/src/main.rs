use std::sync::Arc;

use clawzero_common::config::ClawZeroConfig;
use clawzero_common::identity::CredentialStore;
use clawzero_common::ipc::IpcEndpoint;
use clawzero_daemon::gateway::{run_gateway_loop, GatewayLoopConfig};
use clawzero_daemon::operator::run_operator_loop;
use clawzero_daemon::{
    run_notification_chime_loop, wait_for_shutdown_signal, DaemonState, IpcServer,
};
use tokio::sync::{mpsc, watch, Mutex};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let config_path = ClawZeroConfig::default_path();
    let credentials_path = CredentialStore::default_path();
    let (gateway_tx, gateway_rx) = mpsc::channel(16);
    let (operator_tx, operator_rx) = mpsc::channel(16);

    let state = match DaemonState::load(config_path.clone(), credentials_path.clone()) {
        Ok(state) => Arc::new(Mutex::new(
            state
                .with_gateway_tx(gateway_tx)
                .with_operator_tx(operator_tx),
        )),
        Err(err) => {
            eprintln!(
                "clawzero-daemon: failed to initialize state (config={}, credentials={}): {err}",
                config_path.display(),
                credentials_path.display()
            );
            std::process::exit(1);
        }
    };

    let device_id = state.lock().await.credentials().device_id.clone();

    let endpoint = IpcEndpoint::from_env();
    let server = match IpcServer::bind(&endpoint, Arc::clone(&state)).await {
        Ok(server) => server,
        Err(err) => {
            eprintln!("clawzero-daemon: failed to bind IPC server on {endpoint}: {err}");
            std::process::exit(1);
        }
    };

    println!(
        "clawzero-daemon v{} listening on {} (device_id={}, config={})",
        env!("CARGO_PKG_VERSION"),
        server.bound_endpoint(),
        device_id,
        config_path.display()
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    let gw_state = Arc::clone(&state);
    let gw_shutdown = shutdown_rx.clone();
    let gateway_task = tokio::spawn(async move {
        run_gateway_loop(
            gw_state,
            gateway_rx,
            gw_shutdown,
            GatewayLoopConfig::default(),
        )
        .await;
    });

    let op_state = Arc::clone(&state);
    let op_shutdown = shutdown_rx.clone();
    let operator_task = tokio::spawn(async move {
        run_operator_loop(
            op_state,
            operator_rx,
            op_shutdown,
            GatewayLoopConfig::default(),
        )
        .await;
    });

    let chime_state = Arc::clone(&state);
    let chime_shutdown = shutdown_rx.clone();
    let chime_task = tokio::spawn(async move {
        run_notification_chime_loop(chime_state, chime_shutdown).await;
    });

    // Non-blocking startup expansion cap probe (never delays IPC or Gateway startup).
    let probe_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mgr = probe_state.lock().await.expansion_manager();
        let cap = mgr.probe_expansion_caps().await;
        probe_state.lock().await.set_expansion_cap(cap);
    });

    // Non-blocking startup Grove I2C probe (never delays IPC or Gateway startup).
    let grove_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mgr = grove_state.lock().await.sensor_manager();
        let info = mgr.probe_grove().await;
        grove_state.lock().await.set_grove_sensor(info);
    });

    if let Err(err) = server.serve(shutdown_rx).await {
        eprintln!("clawzero-daemon: server error: {err}");
        std::process::exit(1);
    }

    let _ = gateway_task.await;
    let _ = operator_task.await;
    let _ = chime_task.await;
    println!("clawzero-daemon: shut down cleanly");
}
