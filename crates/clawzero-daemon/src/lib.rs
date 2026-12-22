use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use clawzero_common::config::ClawZeroConfig;
use clawzero_common::error::ClawZeroError;
use clawzero_common::identity::CredentialStore;
use clawzero_common::ipc::{
    Capability, ConnectionState, IpcEndpoint, IpcRequest, IpcResponse, NodeStatus,
    MAX_IPC_LINE_BYTES,
};
use clawzero_common::ipc_client::read_bounded_line;
use clawzero_common::transport::validate_gateway_url;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{watch, Mutex};

/// Shared runtime state owned by `clawzero-daemon`.
#[derive(Debug)]
pub struct DaemonState {
    config: ClawZeroConfig,
    config_path: PathBuf,
    credentials: CredentialStore,
    credentials_path: PathBuf,
    started_at: Instant,
    connection_state: ConnectionState,
}

impl DaemonState {
    /// Load persisted config and Ed25519 credentials (creating a new identity if absent).
    pub fn load(config_path: PathBuf, credentials_path: PathBuf) -> Result<Self, ClawZeroError> {
        let config = ClawZeroConfig::load(&config_path)?;
        let credentials = CredentialStore::load_or_create(&credentials_path)?;
        Ok(Self {
            config,
            config_path,
            credentials,
            credentials_path,
            started_at: Instant::now(),
            connection_state: ConnectionState::Disconnected,
        })
    }

    /// Build a [`NodeStatus`] snapshot from the current daemon state.
    pub fn status_snapshot(&self) -> NodeStatus {
        NodeStatus {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            device_id: Some(self.credentials.device_id.clone()),
            uptime_secs: self.started_at.elapsed().as_secs(),
            connection_state: self.connection_state,
            gateway_url: self
                .credentials
                .gateway_url
                .clone()
                .or_else(|| self.config.gateway_url.clone()),
            capabilities: self.config.capabilities.clone(),
            battery_percent: read_battery_percent(
                self.config.hardware.power_supply_path.as_deref(),
            ),
        }
    }

    /// Return the current configuration.
    pub fn config(&self) -> &ClawZeroConfig {
        &self.config
    }

    /// Return the loaded credential store (secrets are redacted in `Debug`).
    pub fn credentials(&self) -> &CredentialStore {
        &self.credentials
    }

    /// Return the path to the persisted credential store.
    pub fn credentials_path(&self) -> &PathBuf {
        &self.credentials_path
    }
}

/// Process a single decoded [`IpcRequest`] against shared [`DaemonState`].
pub async fn handle_request(state: &Arc<Mutex<DaemonState>>, req: IpcRequest) -> IpcResponse {
    match req {
        IpcRequest::Ping => IpcResponse::Pong,
        IpcRequest::Status => {
            let guard = state.lock().await;
            IpcResponse::Status(guard.status_snapshot())
        }
        IpcRequest::SetCapability {
            capability,
            enabled,
        } => {
            let mut guard = state.lock().await;
            let prev = guard.config.capabilities.clone();
            match capability {
                Capability::Telemetry => guard.config.capabilities.telemetry_enabled = enabled,
                Capability::Camera => guard.config.capabilities.camera_enabled = enabled,
            }
            if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                // Roll back in-memory mutation if persistence failed.
                guard.config.capabilities = prev;
                return IpcResponse::Error {
                    code: "config_save_failed".to_string(),
                    message: err.to_string(),
                };
            }
            IpcResponse::Status(guard.status_snapshot())
        }
        IpcRequest::StartPairing { gateway_url } => {
            let mut guard = state.lock().await;
            if let Some(url) = gateway_url {
                let normalized = match validate_gateway_url(&url) {
                    Ok(valid) => valid,
                    Err(err) => {
                        return IpcResponse::Error {
                            code: "invalid_gateway_url".to_string(),
                            message: err.to_string(),
                        };
                    }
                };
                guard.config.gateway_url = Some(normalized.clone());
                guard.credentials.gateway_url = Some(normalized);
                if let Err(err) = guard.config.save_atomic(&guard.config_path) {
                    return IpcResponse::Error {
                        code: "config_save_failed".to_string(),
                        message: err.to_string(),
                    };
                }
                if let Err(err) = guard.credentials.save_atomic(&guard.credentials_path) {
                    return IpcResponse::Error {
                        code: "credentials_save_failed".to_string(),
                        message: err.to_string(),
                    };
                }
            }
            IpcResponse::Ok {
                message: Some("pairing stubbed until CZ-4".to_string()),
            }
        }
        IpcRequest::Disconnect => {
            let mut guard = state.lock().await;
            guard.connection_state = ConnectionState::Disconnected;
            IpcResponse::Ok {
                message: Some("disconnected".to_string()),
            }
        }
    }
}

/// Async JSON-lines IPC server.
///
/// Uses a Unix domain socket (`0660`) on Linux and a loopback TCP socket on non-Linux hosts.
pub struct IpcServer {
    #[cfg(target_os = "linux")]
    listener: tokio::net::UnixListener,
    #[cfg(target_os = "linux")]
    socket_path: PathBuf,
    #[cfg(not(target_os = "linux"))]
    listener: tokio::net::TcpListener,
    #[cfg(not(target_os = "linux"))]
    bound_addr: String,
    state: Arc<Mutex<DaemonState>>,
}

impl IpcServer {
    /// Bind the IPC server to `endpoint`.
    pub async fn bind(
        endpoint: &IpcEndpoint,
        state: Arc<Mutex<DaemonState>>,
    ) -> Result<Self, ClawZeroError> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;

            let IpcEndpoint::Unix(ref path) = endpoint;
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(ClawZeroError::Io(err)),
            }

            let listener = tokio::net::UnixListener::bind(path).map_err(|e| {
                ClawZeroError::Ipc(format!("failed to bind {}: {e}", path.display()))
            })?;

            // Allow group members (video) to connect immediately after installation.
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;

            Ok(Self {
                listener,
                socket_path: path.clone(),
                state,
            })
        }

        #[cfg(not(target_os = "linux"))]
        {
            let IpcEndpoint::Tcp(ref addr) = endpoint;
            let listener = tokio::net::TcpListener::bind(addr)
                .await
                .map_err(|e| ClawZeroError::Ipc(format!("failed to bind {addr}: {e}")))?;
            let bound_addr = listener.local_addr()?.to_string();
            Ok(Self {
                listener,
                bound_addr,
                state,
            })
        }
    }

    /// Return the actual bound [`IpcEndpoint`] (useful when binding ephemeral ports in tests).
    pub fn bound_endpoint(&self) -> IpcEndpoint {
        #[cfg(target_os = "linux")]
        {
            IpcEndpoint::Unix(self.socket_path.clone())
        }
        #[cfg(not(target_os = "linux"))]
        {
            IpcEndpoint::Tcp(self.bound_addr.clone())
        }
    }

    /// Serve IPC connections until `shutdown` transitions to `true`.
    pub async fn serve(self, mut shutdown: watch::Receiver<bool>) -> Result<(), ClawZeroError> {
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let state = Arc::clone(&self.state);
                            tokio::spawn(async move {
                                let _ = handle_connection(stream, state).await;
                            });
                        }
                        Err(err) => {
                            eprintln!("clawzero-daemon: IPC accept error: {err}");
                        }
                    }
                }
            }
        }

        self.cleanup();
        Ok(())
    }

    fn cleanup(&self) {
        #[cfg(target_os = "linux")]
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for IpcServer {
    fn drop(&mut self) {
        self.cleanup();
    }
}

async fn handle_connection<S>(
    stream: S,
    state: Arc<Mutex<DaemonState>>,
) -> Result<(), ClawZeroError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();

    loop {
        let read_res = read_bounded_line(&mut reader, &mut line, MAX_IPC_LINE_BYTES).await;
        let response = match read_res {
            Ok(0) => break,
            Ok(_) => match std::str::from_utf8(&line) {
                Ok(text) => match serde_json::from_str::<IpcRequest>(text.trim_end()) {
                    Ok(req) => handle_request(&state, req).await,
                    Err(err) => IpcResponse::Error {
                        code: "invalid_request".to_string(),
                        message: format!("malformed JSON request: {err}"),
                    },
                },
                Err(err) => IpcResponse::Error {
                    code: "invalid_utf8".to_string(),
                    message: format!("invalid UTF-8: {err}"),
                },
            },
            Err(err) => {
                let resp = IpcResponse::Error {
                    code: "frame_too_large".to_string(),
                    message: err.to_string(),
                };
                write_response(reader.get_mut(), &resp).await?;
                break;
            }
        };

        write_response(reader.get_mut(), &response).await?;
    }

    Ok(())
}

async fn write_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    resp: &IpcResponse,
) -> Result<(), ClawZeroError> {
    let mut encoded = serde_json::to_string(resp)
        .map_err(|e| ClawZeroError::Ipc(format!("failed to encode response: {e}")))?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

/// Wait for `SIGINT` or `SIGTERM` (on Unix) to trigger graceful daemon shutdown.
pub async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(target_os = "linux")]
fn read_battery_percent(override_path: Option<&str>) -> Option<u8> {
    use std::path::Path;

    let parse_capacity = |dir: &Path| -> Option<u8> {
        let raw = std::fs::read_to_string(dir.join("capacity")).ok()?;
        let val: u8 = raw.trim().parse().ok()?;
        Some(val.min(100))
    };

    if let Some(dir) = override_path {
        return parse_capacity(Path::new(dir));
    }

    let known = Path::new("/sys/class/power_supply/bq27220-0");
    if let Some(pct) = parse_capacity(known) {
        return Some(pct);
    }

    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let ps_type = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        if ps_type.trim().eq_ignore_ascii_case("battery") {
            if let Some(pct) = parse_capacity(&path) {
                return Some(pct);
            }
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn read_battery_percent(_override_path: Option<&str>) -> Option<u8> {
    None
}
