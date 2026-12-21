use serde::{Deserialize, Serialize};

/// Persistent user configuration for ClawZero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClawZeroConfig {
    /// Configured OpenClaw Gateway WebSocket URL, if any.
    pub gateway_url: Option<String>,
    /// Opt-in hardware capabilities exposed to the OpenClaw Gateway.
    pub capabilities: CapabilityConfig,
    /// Optional explicit hardware device path overrides.
    #[serde(default)]
    pub hardware: HardwareOverrides,
}

/// Opt-in capability toggles advertised in the Gateway `connect` frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityConfig {
    /// Whether `camera.snap` is enabled (disabled by default for privacy).
    pub camera_enabled: bool,
}

/// Optional overrides for auto-detected Linux device nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareOverrides {
    /// Override for `/dev/fb0` framebuffer path.
    pub framebuffer_path: Option<String>,
    /// Override for `/dev/input/event*` keyboard path.
    pub keyboard_evdev_path: Option<String>,
    /// Override for `/sys/class/power_supply/*` battery sysfs directory.
    pub power_supply_path: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_disables_opt_in_capabilities() {
        let cfg = ClawZeroConfig::default();
        assert!(cfg.gateway_url.is_none());
        assert!(!cfg.capabilities.camera_enabled);
    }

    #[test]
    fn config_round_trips_json() {
        let cfg = ClawZeroConfig {
            gateway_url: Some("wss://gateway.example.ts.net".to_string()),
            capabilities: CapabilityConfig {
                camera_enabled: true,
            },
            hardware: HardwareOverrides::default(),
        };

        let json = serde_json::to_string(&cfg).expect("serialize config");
        let parsed: ClawZeroConfig = serde_json::from_str(&json).expect("deserialize config");
        assert_eq!(parsed, cfg);
    }
}
