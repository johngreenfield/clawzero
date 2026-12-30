use serde::{Deserialize, Serialize};

use clawzero_common::config::HardwareOverrides;
use clawzero_common::ipc::{ExpansionCapInfo, GroveSensorInfo};

/// Optional environment variable overriding the Linux `/sys/class/power_supply/*` directory.
pub const POWER_SUPPLY_DIR_ENV: &str = "CLAWZERO_POWER_SUPPLY_DIR";

/// Response payload for `device.info` aligned with OpenClaw's shared device contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfoPayload {
    pub device_name: String,
    pub model_identifier: String,
    pub system_name: String,
    pub system_version: String,
    pub app_version: String,
    pub app_build: String,
    pub locale: String,
    pub hostname: String,
    pub arch: String,
    pub kernel: String,
    pub cpu_count: usize,
    #[serde(default)]
    pub imu_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expansion_cap: Option<ExpansionCapInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grove_sensor: Option<GroveSensorInfo>,
}

/// Battery telemetry section inside `device.status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatteryStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level_percent: Option<u8>,
    pub state: String,
    pub low_power_mode_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voltage_mv: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_ma: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_to_full_seconds: Option<u64>,
}

/// Thermal telemetry section inside `device.status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThermalStatus {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_temp_c: Option<f64>,
}

/// Memory telemetry section inside `device.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryStatus {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

/// Root storage telemetry section inside `device.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStatus {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

/// CPU / load telemetry section inside `device.status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuStatus {
    pub cores: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_average: Option<[f64; 3]>,
}

/// Network telemetry section inside `device.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkStatus {
    pub status: String,
    pub is_expensive: bool,
    pub is_constrained: bool,
    pub interfaces: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wifi_rssi_dbm: Option<i32>,
}

/// Hardware RTC clock snapshot inside `device.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RtcStatus {
    pub present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

/// Response payload for `device.status` aligned with OpenClaw's shared device contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatusPayload {
    pub battery: BatteryStatus,
    pub thermal: ThermalStatus,
    pub memory: MemoryStatus,
    pub storage: StorageStatus,
    pub cpu: CpuStatus,
    pub network: NetworkStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtc: Option<RtcStatus>,
    #[serde(default)]
    pub imu_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expansion_cap: Option<ExpansionCapInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grove_sensor: Option<GroveSensorInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_rss_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_name: Option<String>,
    pub uptime_seconds: f64,
}

/// Collect `device.info` telemetry for the current platform.
pub fn collect_device_info() -> DeviceInfoPayload {
    platform::collect_device_info()
}

/// Collect `device.status` telemetry for the current platform.
pub fn collect_device_status(hardware: &HardwareOverrides) -> DeviceStatusPayload {
    platform::collect_device_status(hardware)
}

/// Convenience helper for reading battery percentage for local IPC status snapshots.
pub fn read_battery_percent(override_path: Option<&str>) -> Option<u8> {
    platform::read_battery_percent(override_path)
}

/// Convenience helper for reading current Wi-Fi RSSI (dBm) from `/proc/net/wireless` on Linux.
pub fn read_wifi_rssi_dbm() -> Option<i32> {
    platform::read_wifi_rssi_dbm()
}

/// Convenience helper for reading current daemon resident set size (`VmRSS` in KiB) from `/proc/self/status`.
pub fn read_daemon_rss_kb() -> Option<u64> {
    platform::read_daemon_rss_kb()
}

/// Parse `VmRSS:` (in KiB) from Linux `/proc/self/status` contents.
pub fn parse_proc_self_status_rss_kb(contents: &str) -> Option<u64> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("VmRSS:") {
            let mut parts = rest.split_whitespace();
            if let Some(val) = parts.next() {
                if let Ok(kb) = val.parse::<u64>() {
                    return Some(kb);
                }
            }
        }
    }
    None
}

/// Map Linux power_supply `status` strings into OpenClaw's battery state enum.
pub fn map_linux_battery_state(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "charging" => "charging".to_string(),
        "full" => "full".to_string(),
        "discharging" | "not charging" => "unplugged".to_string(),
        _ => "unknown".to_string(),
    }
}

/// Map CPU temperature (°C) into OpenClaw's thermal state enum.
pub fn map_thermal_state(temp_c: Option<f64>) -> String {
    match temp_c {
        Some(t) if t >= 85.0 => "critical".to_string(),
        Some(t) if t >= 75.0 => "serious".to_string(),
        Some(t) if t >= 60.0 => "fair".to_string(),
        Some(_) => "nominal".to_string(),
        None => "unknown".to_string(),
    }
}

/// Parse `/proc/meminfo` text into `(total_bytes, free_bytes, used_bytes)`.
pub fn parse_proc_meminfo(contents: &str) -> Option<MemoryStatus> {
    let mut total_kb: Option<u64> = None;
    let mut available_kb: Option<u64> = None;
    let mut free_kb: Option<u64> = None;

    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val_str) = parts.next() else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "MemTotal:" => total_kb = Some(val),
            "MemAvailable:" => available_kb = Some(val),
            "MemFree:" => free_kb = Some(val),
            _ => {}
        }
    }

    let total_bytes = total_kb?.saturating_mul(1024);
    let free_bytes = available_kb.or(free_kb).unwrap_or(0).saturating_mul(1024);
    let used_bytes = total_bytes.saturating_sub(free_bytes);

    Some(MemoryStatus {
        total_bytes,
        free_bytes,
        used_bytes,
    })
}

/// Parse `/proc/uptime` into uptime seconds.
pub fn parse_proc_uptime(contents: &str) -> Option<f64> {
    contents.split_whitespace().next()?.parse::<f64>().ok()
}

/// Parse `/proc/loadavg` into `[1m, 5m, 15m]` load averages.
pub fn parse_proc_loadavg(contents: &str) -> Option<[f64; 3]> {
    let mut parts = contents.split_whitespace();
    let l1 = parts.next()?.parse::<f64>().ok()?;
    let l5 = parts.next()?.parse::<f64>().ok()?;
    let l15 = parts.next()?.parse::<f64>().ok()?;
    Some([l1, l5, l15])
}

/// Parse `/proc/net/wireless` and return the first active `(interface_name, rssi_dbm)`.
pub fn parse_proc_net_wireless(contents: &str) -> Option<(String, Option<i32>)> {
    for line in contents.lines().skip(2) {
        let Some((iface_raw, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = iface_raw.trim();
        if iface.is_empty() {
            continue;
        }
        // Columns after colon: status, link quality, signal level (dBm), noise level
        let cols: Vec<&str> = rest.split_whitespace().collect();
        let rssi = cols
            .get(2)
            .and_then(|s| s.trim_end_matches('.').parse::<f64>().ok())
            .map(|v| v.round() as i32);
        return Some((iface.to_string(), rssi));
    }
    None
}

/// Parse a Linux `power_supply` sysfs directory (e.g. `/sys/class/power_supply/bq27220-0`).
pub fn read_battery_dir(dir: &std::path::Path) -> BatteryStatus {
    let read_trim = |file: &str| -> Option<String> {
        let raw = std::fs::read_to_string(dir.join(file)).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };

    let level_percent = read_trim("capacity")
        .and_then(|s| s.parse::<u8>().ok())
        .map(|v| v.min(100));
    let level = level_percent.map(|pct| (f64::from(pct) / 100.0 * 100.0).round() / 100.0);
    let state = read_trim("status")
        .map(|s| map_linux_battery_state(&s))
        .unwrap_or_else(|| "unknown".to_string());
    let voltage_mv = read_trim("voltage_now")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|uv| uv / 1000);
    let current_ma = read_trim("current_now")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|ua| ua / 1000);
    let temperature_c = read_trim("temp")
        .and_then(|s| s.parse::<i64>().ok())
        .map(|tenths| (tenths as f64) / 10.0);
    let health = read_trim("health");
    let cycle_count = read_trim("cycle_count").and_then(|s| s.parse::<u64>().ok());
    let time_to_full_seconds = read_trim("time_to_full_now").and_then(|s| s.parse::<u64>().ok());

    BatteryStatus {
        level,
        level_percent,
        state,
        low_power_mode_enabled: false,
        voltage_mv,
        current_ma,
        temperature_c,
        health,
        cycle_count,
        time_to_full_seconds,
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::net::UdpSocket;
    use std::path::{Path, PathBuf};

    use super::*;

    pub fn collect_device_info() -> DeviceInfoPayload {
        let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .or_else(|_| std::fs::read_to_string("/etc/hostname"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "CardputerZero".to_string());

        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());

        let os_pretty = read_os_pretty_name().unwrap_or_else(|| format!("Linux {kernel}"));
        let locale = std::env::var("LANG")
            .ok()
            .and_then(|raw| raw.split('.').next().map(|s| s.replace('_', "-")))
            .filter(|s| !s.is_empty() && s != "C" && s != "POSIX")
            .unwrap_or_else(|| "en-US".to_string());

        let cpu_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);

        DeviceInfoPayload {
            device_name: hostname.clone(),
            model_identifier: "M5Stack-CardputerZero".to_string(),
            system_name: "Linux".to_string(),
            system_version: os_pretty,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            app_build: env!("CARGO_PKG_VERSION").to_string(),
            locale,
            hostname,
            arch: std::env::consts::ARCH.to_string(),
            kernel,
            cpu_count,
            imu_present: false,
            expansion_cap: None,
            grove_sensor: None,
        }
    }

    pub fn collect_device_status(hardware: &HardwareOverrides) -> DeviceStatusPayload {
        let battery = discover_battery_dir(hardware.power_supply_path.as_deref())
            .map(|dir| read_battery_dir(&dir))
            .unwrap_or_else(|| BatteryStatus {
                level: None,
                level_percent: None,
                state: "unknown".to_string(),
                low_power_mode_enabled: false,
                voltage_mv: None,
                current_ma: None,
                temperature_c: None,
                health: None,
                cycle_count: None,
                time_to_full_seconds: None,
            });

        let cpu_temp_c = read_cpu_temp_c();
        let thermal = ThermalStatus {
            state: map_thermal_state(cpu_temp_c),
            cpu_temp_c,
        };

        let memory = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| parse_proc_meminfo(&s))
            .unwrap_or(MemoryStatus {
                total_bytes: 0,
                free_bytes: 0,
                used_bytes: 0,
            });

        let storage = read_root_storage().unwrap_or(StorageStatus {
            total_bytes: 0,
            free_bytes: 0,
            used_bytes: 0,
        });

        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let load_average = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| parse_proc_loadavg(&s));
        let cpu = CpuStatus {
            cores,
            load_average,
        };

        let network = read_network_status();
        let rtc = read_rtc_status();
        let uptime_seconds = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| parse_proc_uptime(&s))
            .unwrap_or(0.0);

        DeviceStatusPayload {
            battery,
            thermal,
            memory,
            storage,
            cpu,
            network,
            rtc,
            imu_present: false,
            expansion_cap: None,
            grove_sensor: None,
            daemon_rss_kb: read_daemon_rss_kb(),
            active_profile_name: None,
            uptime_seconds,
        }
    }

    pub fn read_battery_percent(override_path: Option<&str>) -> Option<u8> {
        let dir = discover_battery_dir(override_path)?;
        read_battery_dir(&dir).level_percent
    }

    pub fn read_wifi_rssi_dbm() -> Option<i32> {
        std::fs::read_to_string("/proc/net/wireless")
            .ok()
            .and_then(|s| parse_proc_net_wireless(&s))
            .and_then(|(_, rssi)| rssi)
    }

    pub fn read_daemon_rss_kb() -> Option<u64> {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| parse_proc_self_status_rss_kb(&s))
    }

    fn discover_battery_dir(override_path: Option<&str>) -> Option<PathBuf> {
        if let Some(dir) = override_path {
            let p = PathBuf::from(dir);
            if p.is_dir() {
                return Some(p);
            }
        }
        if let Ok(env_dir) = std::env::var(POWER_SUPPLY_DIR_ENV) {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_dir() {
                    return Some(p);
                }
            }
        }

        let entries: Vec<PathBuf> = std::fs::read_dir("/sys/class/power_supply")
            .ok()?
            .flatten()
            .map(|e| e.path())
            .collect();

        // Prefer BQ27220 fuel gauge explicitly when present.
        if let Some(bq) = entries.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase().starts_with("bq27220"))
                .unwrap_or(false)
        }) {
            return Some(bq.clone());
        }

        // Fallback: first supply with type == Battery.
        entries.into_iter().find(|p| {
            std::fs::read_to_string(p.join("type"))
                .map(|t| t.trim().eq_ignore_ascii_case("battery"))
                .unwrap_or(false)
        })
    }

    fn read_os_pretty_name() -> Option<String> {
        let raw = std::fs::read_to_string("/etc/os-release").ok()?;
        for line in raw.lines() {
            if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
                let trimmed = val.trim().trim_matches('"');
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    fn read_cpu_temp_c() -> Option<f64> {
        let raw = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp").ok()?;
        let milli: i64 = raw.trim().parse().ok()?;
        Some(((milli as f64) / 100.0).round() / 10.0)
    }

    fn read_root_storage() -> Option<StorageStatus> {
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c"/".as_ptr(), &mut st) };
        if rc != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        let block_size = st.f_frsize as u64;
        #[allow(clippy::unnecessary_cast)]
        let total_bytes = (st.f_blocks as u64).saturating_mul(block_size);
        #[allow(clippy::unnecessary_cast)]
        let free_bytes = (st.f_bavail as u64).saturating_mul(block_size);
        let used_bytes = total_bytes.saturating_sub(free_bytes);
        Some(StorageStatus {
            total_bytes,
            free_bytes,
            used_bytes,
        })
    }

    fn read_active_ipv4() -> Option<String> {
        let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
        sock.connect("192.0.2.1:80").ok()?;
        let addr = sock.local_addr().ok()?.ip();
        if addr.is_loopback() || addr.is_unspecified() {
            None
        } else {
            Some(addr.to_string())
        }
    }

    fn read_network_status() -> NetworkStatus {
        let ip_address = read_active_ipv4();
        let wireless = std::fs::read_to_string("/proc/net/wireless")
            .ok()
            .and_then(|s| parse_proc_net_wireless(&s));

        let (interface_name, wifi_rssi_dbm, mut interfaces) = if let Some((iface, rssi)) = wireless
        {
            (Some(iface), rssi, vec!["wifi".to_string()])
        } else {
            let mut found_iface = None;
            let mut found_kinds = Vec::new();
            if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name == "lo" {
                        continue;
                    }
                    let up = std::fs::read_to_string(entry.path().join("operstate"))
                        .map(|s| s.trim() == "up")
                        .unwrap_or(false);
                    if up {
                        let is_wifi =
                            entry.path().join("wireless").is_dir() || name.starts_with("wl");
                        let kind = if is_wifi { "wifi" } else { "wired" };
                        if !found_kinds.iter().any(|k| k == kind) {
                            found_kinds.push(kind.to_string());
                        }
                        if found_iface.is_none() {
                            found_iface = Some(name);
                        }
                    }
                }
            }
            (found_iface, None, found_kinds)
        };

        if interfaces.is_empty() && ip_address.is_some() {
            interfaces.push("wired".to_string());
        }

        let status = if ip_address.is_some() || !interfaces.is_empty() {
            "connected".to_string()
        } else {
            "offline".to_string()
        };

        NetworkStatus {
            status,
            is_expensive: false,
            is_constrained: false,
            interfaces,
            interface_name,
            ip_address,
            wifi_rssi_dbm,
        }
    }

    fn read_rtc_status() -> Option<RtcStatus> {
        let rtc_root = Path::new("/sys/class/rtc");
        let entries = std::fs::read_dir(rtc_root).ok()?;
        let mut candidates: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        candidates.sort();
        let rtc_dir = candidates.into_iter().next()?;
        let device = rtc_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToString::to_string);
        let date = std::fs::read_to_string(rtc_dir.join("date"))
            .ok()
            .map(|s| s.trim().to_string());
        let time = std::fs::read_to_string(rtc_dir.join("time"))
            .ok()
            .map(|s| s.trim().to_string());
        let iso = match (date, time) {
            (Some(d), Some(t)) if !d.is_empty() && !t.is_empty() => Some(format!("{d}T{t}Z")),
            _ => None,
        };
        Some(RtcStatus {
            present: true,
            device,
            time: iso,
        })
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::*;

    pub fn collect_device_info() -> DeviceInfoPayload {
        let cpu_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        DeviceInfoPayload {
            device_name: "CardputerZero-Mock".to_string(),
            model_identifier: "M5Stack-CardputerZero".to_string(),
            system_name: std::env::consts::OS.to_string(),
            system_version: format!("mock-{}", std::env::consts::OS),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            app_build: env!("CARGO_PKG_VERSION").to_string(),
            locale: "en-US".to_string(),
            hostname: "cardputerzero-mock".to_string(),
            arch: std::env::consts::ARCH.to_string(),
            kernel: "mock-kernel".to_string(),
            cpu_count,
            imu_present: false,
            expansion_cap: None,
            grove_sensor: None,
        }
    }

    pub fn collect_device_status(hardware: &HardwareOverrides) -> DeviceStatusPayload {
        let battery = hardware
            .power_supply_path
            .as_deref()
            .map(std::path::Path::new)
            .filter(|p| p.is_dir())
            .map(read_battery_dir)
            .unwrap_or_else(|| BatteryStatus {
                level: Some(0.85),
                level_percent: Some(85),
                state: "charging".to_string(),
                low_power_mode_enabled: false,
                voltage_mv: Some(4012),
                current_ma: Some(320),
                temperature_c: Some(26.5),
                health: Some("Good".to_string()),
                cycle_count: Some(2),
                time_to_full_seconds: Some(1800),
            });

        DeviceStatusPayload {
            battery,
            thermal: ThermalStatus {
                state: "nominal".to_string(),
                cpu_temp_c: Some(41.5),
            },
            memory: MemoryStatus {
                total_bytes: 512 * 1024 * 1024,
                free_bytes: 384 * 1024 * 1024,
                used_bytes: 128 * 1024 * 1024,
            },
            storage: StorageStatus {
                total_bytes: 32 * 1024 * 1024 * 1024,
                free_bytes: 24 * 1024 * 1024 * 1024,
                used_bytes: 8 * 1024 * 1024 * 1024,
            },
            cpu: CpuStatus {
                cores: std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4),
                load_average: Some([0.12, 0.08, 0.05]),
            },
            network: NetworkStatus {
                status: "connected".to_string(),
                is_expensive: false,
                is_constrained: false,
                interfaces: vec!["wifi".to_string()],
                interface_name: Some("wlan0".to_string()),
                ip_address: Some("192.168.1.42".to_string()),
                wifi_rssi_dbm: Some(-55),
            },
            rtc: Some(RtcStatus {
                present: true,
                device: Some("rtc0".to_string()),
                time: Some("2026-12-22T16:30:00Z".to_string()),
            }),
            imu_present: false,
            expansion_cap: None,
            grove_sensor: None,
            daemon_rss_kb: Some(4120),
            active_profile_name: None,
            uptime_seconds: 1234.5,
        }
    }

    pub fn read_battery_percent(override_path: Option<&str>) -> Option<u8> {
        let dir = override_path
            .map(std::path::Path::new)
            .filter(|p| p.is_dir())?;
        read_battery_dir(dir).level_percent
    }

    pub fn read_wifi_rssi_dbm() -> Option<i32> {
        Some(-50)
    }

    pub fn read_daemon_rss_kb() -> Option<u64> {
        Some(4120)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_meminfo_uptime_loadavg_and_wireless() {
        let meminfo = "\
MemTotal:         524288 kB
MemFree:          120000 kB
MemAvailable:     300000 kB
";
        let mem = parse_proc_meminfo(meminfo).expect("parse meminfo");
        assert_eq!(mem.total_bytes, 524_288 * 1024);
        assert_eq!(mem.free_bytes, 300_000 * 1024);
        assert_eq!(mem.used_bytes, (524_288 - 300_000) * 1024);

        assert_eq!(parse_proc_uptime("4321.55 8123.10\n"), Some(4321.55));
        assert_eq!(
            parse_proc_loadavg("0.15 0.10 0.05 1/120 456\n"),
            Some([0.15, 0.10, 0.05])
        );

        let wireless = "\
Inter-| sta-|   Quality        |   Discarded packets               | Missed | WE
 face | tus | link level noise |  nwid  crypt   frag  retry   misc | beacon | 22
 wlan0: 0000   54.  -56.  -256        0      0      0      0      0        0
";
        assert_eq!(
            parse_proc_net_wireless(wireless),
            Some(("wlan0".to_string(), Some(-56)))
        );
    }

    #[test]
    fn parses_verified_bq27220_sysfs_fixture() {
        let dir =
            std::env::temp_dir().join(format!("clawzero-bq27220-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create fixture dir");

        std::fs::write(dir.join("capacity"), "48\n").unwrap();
        std::fs::write(dir.join("status"), "Charging\n").unwrap();
        std::fs::write(dir.join("voltage_now"), "3796000\n").unwrap();
        std::fs::write(dir.join("current_now"), "546000\n").unwrap();
        std::fs::write(dir.join("temp"), "259\n").unwrap();
        std::fs::write(dir.join("health"), "Good\n").unwrap();
        std::fs::write(dir.join("cycle_count"), "2\n").unwrap();
        std::fs::write(dir.join("time_to_full_now"), "4500\n").unwrap();

        let bat = read_battery_dir(&dir);
        assert_eq!(bat.level_percent, Some(48));
        assert_eq!(bat.level, Some(0.48));
        assert_eq!(bat.state, "charging");
        assert_eq!(bat.voltage_mv, Some(3796));
        assert_eq!(bat.current_ma, Some(546));
        assert_eq!(bat.temperature_c, Some(25.9));
        assert_eq!(bat.health.as_deref(), Some("Good"));
        assert_eq!(bat.cycle_count, Some(2));
        assert_eq!(bat.time_to_full_seconds, Some(4500));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_device_status_handles_missing_optional_hardware_gracefully() {
        let status = collect_device_status(&HardwareOverrides::default());
        assert!(status.memory.total_bytes > 0);
        assert!(status.storage.total_bytes > 0);
        assert!(status.cpu.cores >= 1);
        assert!(status.uptime_seconds >= 0.0);
        // On a battery-less Linux VM `level_percent` is legitimately `None`;
        // when present it must stay within 0..=100.
        if let Some(pct) = status.battery.level_percent {
            assert!(pct <= 100);
        }
    }

    #[test]
    fn parses_cardputer_wireless_and_proc_self_status_rss() {
        let cp0_wireless = "Inter-| sta-|   Quality        |   Discarded packets\n face | tus | link level noise\n wlan0: 0000   60.  -50.  -256        0      0      0      0      0        0\n";
        assert_eq!(
            parse_proc_net_wireless(cp0_wireless),
            Some(("wlan0".to_string(), Some(-50)))
        );

        let proc_status =
            "Name:\tclawzero-daemon\nVmPeak:\t   74776 kB\nVmRSS:\t    4156 kB\nThreads:\t2\n";
        assert_eq!(parse_proc_self_status_rss_kb(proc_status), Some(4156));
        assert_eq!(parse_proc_self_status_rss_kb("Name:\tfoo\n"), None);
    }
}
