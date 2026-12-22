use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::ClawZeroError;

/// Environment variable overriding the configuration file path.
pub const CONFIG_PATH_ENV: &str = "CLAWZERO_CONFIG_PATH";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_true() -> bool {
    true
}

/// Persistent user configuration for ClawZero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClawZeroConfig {
    /// Configured OpenClaw Gateway WebSocket URL, if any.
    pub gateway_url: Option<String>,
    /// Opt-in hardware capabilities exposed to the OpenClaw Gateway.
    #[serde(default)]
    pub capabilities: CapabilityConfig,
    /// Optional explicit hardware device path overrides.
    #[serde(default)]
    pub hardware: HardwareOverrides,
}

/// Capability toggles advertised in the Gateway `connect` frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityConfig {
    /// Whether `device.info` / `device.status` telemetry is enabled.
    #[serde(default = "default_true")]
    pub telemetry_enabled: bool,
    /// Whether `camera.snap` is enabled (disabled by default for privacy).
    #[serde(default)]
    pub camera_enabled: bool,
}

impl Default for CapabilityConfig {
    fn default() -> Self {
        Self {
            telemetry_enabled: true,
            camera_enabled: false,
        }
    }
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
    /// Override for `/usr/bin/rpicam-still` camera CLI binary (or `"mock"` for testing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_bin: Option<String>,
    /// Camera rotation in degrees for `rpicam-still` (`0` or `180`; defaults to `180` on Cardputer Zero).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_rotation: Option<u16>,
}

impl ClawZeroConfig {
    /// Resolve the default configuration file path from environment variables.
    ///
    /// Precedence:
    /// 1. `CLAWZERO_CONFIG_PATH` (explicit file path)
    /// 2. `CONFIGURATION_DIRECTORY/config.json` (set by systemd `ConfigurationDirectory=clawzero`)
    /// 3. `XDG_CONFIG_HOME/clawzero/config.json`
    /// 4. `HOME/.config/clawzero/config.json` (or `USERPROFILE` on Windows)
    /// 5. Fallback (`/etc/clawzero/config.json` on Linux, `./clawzero-config.json` elsewhere)
    pub fn default_path() -> PathBuf {
        if let Ok(path) = std::env::var(CONFIG_PATH_ENV) {
            if !path.trim().is_empty() {
                return PathBuf::from(path);
            }
        }
        if let Ok(dir) = std::env::var("CONFIGURATION_DIRECTORY") {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir).join("config.json");
            }
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("clawzero").join("config.json");
            }
        }
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join(".config")
                    .join("clawzero")
                    .join("config.json");
            }
        }
        #[cfg(target_os = "linux")]
        {
            PathBuf::from("/etc/clawzero/config.json")
        }
        #[cfg(not(target_os = "linux"))]
        {
            PathBuf::from("clawzero-config.json")
        }
    }

    /// Load configuration from `path`, returning `Default` if the file does not exist.
    pub fn load(path: &Path) -> Result<Self, ClawZeroError> {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
                ClawZeroError::Config(format!("failed to parse {}: {e}", path.display()))
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(ClawZeroError::Io(err)),
        }
    }

    /// Atomically persist configuration to `path` with `0600` permissions on Unix.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ClawZeroError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        if !parent.exists() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.json");
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let serialized = serde_json::to_string_pretty(self)
            .map_err(|e| ClawZeroError::Config(format!("failed to serialize config: {e}")))?;

        let write_result = (|| -> Result<(), ClawZeroError> {
            let mut file = open_private_file(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;

    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_disables_opt_in_camera() {
        let cfg = ClawZeroConfig::default();
        assert!(cfg.gateway_url.is_none());
        assert!(cfg.capabilities.telemetry_enabled);
        assert!(!cfg.capabilities.camera_enabled);
    }

    #[test]
    fn config_round_trips_json() {
        let cfg = ClawZeroConfig {
            gateway_url: Some("wss://gateway.example.ts.net".to_string()),
            capabilities: CapabilityConfig {
                telemetry_enabled: false,
                camera_enabled: true,
            },
            hardware: HardwareOverrides::default(),
        };

        let json = serde_json::to_string(&cfg).expect("serialize config");
        let parsed: ClawZeroConfig = serde_json::from_str(&json).expect("deserialize config");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn save_atomic_and_load_persists_config() {
        let dir = std::env::temp_dir().join(format!(
            "clawzero-cfg-test-{}-{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("config.json");

        let cfg = ClawZeroConfig {
            gateway_url: Some("wss://node.example.ts.net".to_string()),
            capabilities: CapabilityConfig {
                telemetry_enabled: true,
                camera_enabled: true,
            },
            hardware: HardwareOverrides::default(),
        };

        cfg.save_atomic(&path).expect("save config");
        let loaded = ClawZeroConfig::load(&path).expect("load config");
        assert_eq!(loaded, cfg);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
