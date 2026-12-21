use clawzero_common::config::ClawZeroConfig;
use clawzero_common::ipc::NodeStatus;

#[cfg(target_os = "linux")]
mod platform {
    pub fn target_label() -> &'static str {
        "linux"
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    pub fn target_label() -> &'static str {
        "mock-host"
    }
}

/// Build the initial daemon status snapshot from configuration.
fn initial_status(config: &ClawZeroConfig) -> NodeStatus {
    NodeStatus {
        gateway_url: config.gateway_url.clone(),
        camera_enabled: config.capabilities.camera_enabled,
        ..NodeStatus::default()
    }
}

fn main() {
    let config = ClawZeroConfig::default();
    let status = initial_status(&config);
    println!(
        "clawzero-daemon v{} ({}) initialized: state={:?}, camera_enabled={}",
        env!("CARGO_PKG_VERSION"),
        platform::target_label(),
        status.connection_state,
        status.camera_enabled
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawzero_common::ipc::ConnectionState;

    #[test]
    fn initial_status_reflects_config() {
        let mut cfg = ClawZeroConfig::default();
        cfg.capabilities.camera_enabled = true;
        let status = initial_status(&cfg);
        assert_eq!(status.connection_state, ConnectionState::Disconnected);
        assert!(status.camera_enabled);
    }
}
