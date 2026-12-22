use std::sync::Arc;

use clawzero_common::config::ClawZeroConfig;
use clawzero_common::ipc::IpcEndpoint;
use clawzero_daemon::{wait_for_shutdown_signal, DaemonState, IpcServer};
use tokio::sync::{watch, Mutex};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let config_path = ClawZeroConfig::default_path();
    let state = match DaemonState::load(config_path.clone()) {
        Ok(state) => Arc::new(Mutex::new(state)),
        Err(err) => {
            eprintln!(
                "clawzero-daemon: failed to load config at {}: {err}",
                config_path.display()
            );
            std::process::exit(1);
        }
    };

    let endpoint = IpcEndpoint::from_env();
    let server = match IpcServer::bind(&endpoint, Arc::clone(&state)).await {
        Ok(server) => server,
        Err(err) => {
            eprintln!("clawzero-daemon: failed to bind IPC server on {endpoint}: {err}");
            std::process::exit(1);
        }
    };

    println!(
        "clawzero-daemon v{} listening on {} (config: {})",
        env!("CARGO_PKG_VERSION"),
        server.bound_endpoint(),
        config_path.display()
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    if let Err(err) = server.serve(shutdown_rx).await {
        eprintln!("clawzero-daemon: server error: {err}");
        std::process::exit(1);
    }

    println!("clawzero-daemon: shut down cleanly");
}
