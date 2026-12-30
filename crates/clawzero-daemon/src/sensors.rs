use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clawzero_common::ipc::GroveSensorInfo;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::notifications::now_unix_secs;

/// Linux IIO sysfs root directory for dynamic `bmi270` / `bmm150` discovery.
pub const DEFAULT_IIO_DEVICES_DIR: &str = "/sys/bus/iio/devices";

/// Cardputer Zero Grove port 5V rail brightness sysfs path (`root:gpio`, `0664`).
pub const DEFAULT_GROVE_5V_BRIGHTNESS_PATH: &str = "/sys/class/leds/grove_5v_out/brightness";

/// Cardputer Zero Grove port function-select mux sysfs path (`root:gpio`, `0664`; `1` = I2C1).
pub const DEFAULT_GROVE_FUN_BRIGHTNESS_PATH: &str = "/sys/class/leds/grove_fun/brightness";

/// Cardputer Zero shared I2C bus exposed when `grove_fun=1`.
pub const DEFAULT_GROVE_I2C_BUS_PATH: &str = "/dev/i2c-1";

/// SHT30 I2C 7-bit address (M5Stack Unit ENV III).
pub const SHT30_I2C_ADDR: u8 = 0x44;

/// QMP6988 I2C 7-bit address (M5Stack Unit ENV III).
pub const QMP6988_I2C_ADDR: u8 = 0x70;

/// Expected QMP6988 chip ID at register `0xD1`.
pub const QMP6988_CHIP_ID: u8 = 0x5C;

/// Settling delay after enabling `grove_5v_out=1` and `grove_fun=1` (cold power-up).
pub const GROVE_POWER_SETTLE_DELAY: Duration = Duration::from_millis(250);

/// Short delay before a single cold-start retry if the initial Grove read returns `None`.
pub const GROVE_COLD_RETRY_DELAY: Duration = Duration::from_millis(100);

/// 3-axis vector reading (`x`, `y`, `z`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// Onboard 9-axis IMU reading (BMI270 accel/gyro/die-temp + optional BMM150 magnetometer).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImuReading {
    pub accel_mps2: Vec3,
    pub gyro_rads: Vec3,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mag_ut: Option<Vec3>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_c: Option<f64>,
    pub pitch_deg: f64,
    pub roll_deg: f64,
}

/// Grove I2C environmental sensor reading (e.g., M5Stack Unit ENV III: SHT30 + QMP6988).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroveReading {
    pub device: String,
    pub sensors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub humidity_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure_hpa: Option<f64>,
}

/// Incoming `sensors.read` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SensorsReadParams {
    #[serde(default)]
    pub include: Option<Vec<String>>,
}

/// Outgoing `sensors.read` response payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SensorsReadPayload {
    pub timestamp: String,
    pub imu: Option<ImuReading>,
    pub grove: Option<GroveReading>,
}

/// Resolved `include` flags for `sensors.read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorIncludeFlags {
    pub imu: bool,
    pub grove: bool,
}

/// Parse and validate `sensors.read` parameters (`include`: `"imu"`, `"grove"`, default both).
pub fn parse_sensors_read_params(params_json: Option<&str>) -> Result<SensorIncludeFlags, String> {
    let parsed: SensorsReadParams = match params_json {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str(raw).map_err(|e| format!("invalid sensors.read params: {e}"))?
        }
        _ => SensorsReadParams::default(),
    };
    resolve_include_flags(parsed.include.as_deref())
}

/// Validate an optional `include` list (`"imu"`, `"grove"`).
pub fn resolve_include_flags(include: Option<&[String]>) -> Result<SensorIncludeFlags, String> {
    let Some(items) = include else {
        return Ok(SensorIncludeFlags {
            imu: true,
            grove: true,
        });
    };
    if items.is_empty() {
        return Ok(SensorIncludeFlags {
            imu: true,
            grove: true,
        });
    }
    let mut flags = SensorIncludeFlags {
        imu: false,
        grove: false,
    };
    for item in items {
        match item.trim().to_ascii_lowercase().as_str() {
            "imu" => flags.imu = true,
            "grove" => flags.grove = true,
            other => {
                return Err(format!(
                    "unsupported sensors.read include target '{other}'; expected 'imu' or 'grove'"
                ));
            }
        }
    }
    Ok(flags)
}

/// RAII guard for Cardputer Zero's Grove 5V rail and I2C mux (`grove_5v_out` + `grove_fun`).
///
/// Saves both original brightness values, enables `grove_5v_out=1` then `grove_fun=1`,
/// and unconditionally restores `grove_fun` then `grove_5v_out` on `Drop`.
pub struct GroveI2cGuard {
    v5_path: PathBuf,
    fun_path: PathBuf,
    orig_v5: String,
    orig_fun: String,
}

impl GroveI2cGuard {
    /// Enable Grove 5V power and I2C routing, saving original states for automatic restoration.
    pub fn acquire(
        v5_path: impl Into<PathBuf>,
        fun_path: impl Into<PathBuf>,
    ) -> Result<Self, std::io::Error> {
        let v5_path = v5_path.into();
        let fun_path = fun_path.into();
        let orig_v5 = fs::read_to_string(&v5_path)?.trim().to_string();
        let orig_fun = fs::read_to_string(&fun_path)?.trim().to_string();

        if orig_v5 != "1" {
            fs::write(&v5_path, b"1")?;
        }
        if orig_fun != "1" {
            if let Err(err) = fs::write(&fun_path, b"1") {
                if orig_v5 != "1" {
                    let _ = fs::write(&v5_path, orig_v5.as_bytes());
                }
                return Err(err);
            }
        }

        Ok(Self {
            v5_path,
            fun_path,
            orig_v5,
            orig_fun,
        })
    }
}

impl Drop for GroveI2cGuard {
    fn drop(&mut self) {
        // Restore mux (`grove_fun`) first, then 5V rail (`grove_5v_out`).
        if self.orig_fun != "1" {
            let _ = fs::write(&self.fun_path, self.orig_fun.as_bytes());
        }
        if self.orig_v5 != "1" {
            let _ = fs::write(&self.v5_path, self.orig_v5.as_bytes());
        }
    }
}

/// Shared manager serializing all Grove I2C bus operations behind a `tokio::sync::Mutex<()>`.
#[derive(Clone, Default)]
pub struct SensorManager {
    grove_lock: Arc<Mutex<()>>,
}

impl fmt::Debug for SensorManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SensorManager").finish_non_exhaustive()
    }
}

impl SensorManager {
    pub fn new() -> Self {
        Self {
            grove_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Check whether the onboard BMI270 IMU is present in Linux IIO sysfs.
    pub fn is_imu_present() -> bool {
        #[cfg(target_os = "linux")]
        {
            find_iio_device_by_name(Path::new(DEFAULT_IIO_DEVICES_DIR), "bmi270").is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    }

    /// Non-destructively probe the Grove I2C port for attached sensors (Unit ENV III / SHT30 / QMP6988).
    pub async fn probe_grove(&self) -> Option<GroveSensorInfo> {
        let _guard = self.grove_lock.lock().await;
        let reading = read_grove_hw().await?;
        Some(GroveSensorInfo {
            device: reading.device,
            sensors: reading.sensors,
            i2c_bus: DEFAULT_GROVE_I2C_BUS_PATH.to_string(),
            probed_at: now_unix_secs(),
        })
    }

    /// Read live IMU and/or Grove sensor telemetry, returning both the response payload and
    /// the refreshed [`GroveSensorInfo`] (when Grove was included in the read).
    pub async fn read_sensors(
        &self,
        flags: SensorIncludeFlags,
    ) -> (SensorsReadPayload, Option<Option<GroveSensorInfo>>) {
        let imu = if flags.imu { read_imu_hw() } else { None };
        let (grove, refreshed_grove_info) = if flags.grove {
            let _guard = self.grove_lock.lock().await;
            let reading = read_grove_hw().await;
            let info = reading.as_ref().map(|r| GroveSensorInfo {
                device: r.device.clone(),
                sensors: r.sensors.clone(),
                i2c_bus: DEFAULT_GROVE_I2C_BUS_PATH.to_string(),
                probed_at: now_unix_secs(),
            });
            (reading, Some(info))
        } else {
            (None, None)
        };

        let payload = SensorsReadPayload {
            timestamp: format_utc_rfc3339(now_unix_secs()),
            imu,
            grove,
        };
        (payload, refreshed_grove_info)
    }
}

/// Dynamically locate an IIO device directory under `iio_root` whose `name` file matches `target_name`.
pub fn find_iio_device_by_name(iio_root: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(iio_root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("iio:device") || n.starts_with("iio_device"))
                .unwrap_or(false)
        })
        .collect();
    dirs.sort();

    for dir in dirs {
        if let Ok(name) = fs::read_to_string(dir.join("name")) {
            if name.trim().eq_ignore_ascii_case(target_name) {
                return Some(dir);
            }
        }
    }
    None
}

fn read_f64_file(path: &Path) -> Option<f64> {
    fs::read_to_string(path).ok()?.trim().parse::<f64>().ok()
}

/// Read the onboard 9-axis IMU (`bmi270` + optional `bmm150`) from an IIO sysfs root directory.
pub fn read_imu_from_iio_root(iio_root: &Path) -> Option<ImuReading> {
    let bmi_dir = find_iio_device_by_name(iio_root, "bmi270")?;

    let accel_scale = read_f64_file(&bmi_dir.join("in_accel_scale"))?;
    let ax = read_f64_file(&bmi_dir.join("in_accel_x_raw"))? * accel_scale;
    let ay = read_f64_file(&bmi_dir.join("in_accel_y_raw"))? * accel_scale;
    let az = read_f64_file(&bmi_dir.join("in_accel_z_raw"))? * accel_scale;

    let gyro_scale = read_f64_file(&bmi_dir.join("in_anglvel_scale"))?;
    let gx = read_f64_file(&bmi_dir.join("in_anglvel_x_raw"))? * gyro_scale;
    let gy = read_f64_file(&bmi_dir.join("in_anglvel_y_raw"))? * gyro_scale;
    let gz = read_f64_file(&bmi_dir.join("in_anglvel_z_raw"))? * gyro_scale;

    // BMI270 die temperature: (in_temp_raw + in_temp_offset) * in_temp_scale / 1000.0 (°C).
    let temp_c = match (
        read_f64_file(&bmi_dir.join("in_temp_raw")),
        read_f64_file(&bmi_dir.join("in_temp_offset")),
        read_f64_file(&bmi_dir.join("in_temp_scale")),
    ) {
        (Some(raw), Some(offset), Some(scale)) => Some((raw + offset) * scale / 1000.0),
        _ => None,
    };

    // BMM150 magnetometer: IIO outputs Gauss; multiply by 100.0 for microtesla (µT).
    let mag_ut = find_iio_device_by_name(iio_root, "bmm150").and_then(|bmm_dir| {
        let scale = read_f64_file(&bmm_dir.join("in_magn_scale"))?;
        let mx = read_f64_file(&bmm_dir.join("in_magn_x_raw"))? * scale * 100.0;
        let my = read_f64_file(&bmm_dir.join("in_magn_y_raw"))? * scale * 100.0;
        let mz = read_f64_file(&bmm_dir.join("in_magn_z_raw"))? * scale * 100.0;
        Some(Vec3 {
            x: round4(mx),
            y: round4(my),
            z: round4(mz),
        })
    });

    let roll_deg = ay.atan2(az).to_degrees();
    let pitch_deg = (-ax).atan2((ay * ay + az * az).sqrt()).to_degrees();

    Some(ImuReading {
        accel_mps2: Vec3 {
            x: round4(ax),
            y: round4(ay),
            z: round4(az),
        },
        gyro_rads: Vec3 {
            x: round4(gx),
            y: round4(gy),
            z: round4(gz),
        },
        mag_ut,
        temp_c: temp_c.map(round2),
        pitch_deg: round2(pitch_deg),
        roll_deg: round2(roll_deg),
    })
}

/// Compute SHT30 CRC-8 (polynomial `0x31`, initial value `0xFF`).
pub fn sht30_crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0xFF;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if crc & 0x80 != 0 {
                crc = (crc << 1) ^ 0x31;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Decode a 6-byte SHT30 measurement frame after verifying both CRC-8 checksums.
/// Returns `(temperature_c, humidity_pct)`.
pub fn decode_sht30_measurement(frame: &[u8; 6]) -> Option<(f64, f64)> {
    if sht30_crc8(&frame[0..2]) != frame[2] || sht30_crc8(&frame[3..5]) != frame[5] {
        return None;
    }
    let raw_t = u16::from_be_bytes([frame[0], frame[1]]) as f64;
    let raw_rh = u16::from_be_bytes([frame[3], frame[4]]) as f64;
    let temp_c = -45.0 + 175.0 * (raw_t / 65_535.0);
    let rh_pct = (100.0 * (raw_rh / 65_535.0)).clamp(0.0, 100.0);
    Some((round2(temp_c), round2(rh_pct)))
}

/// Parsed QMP6988 OTP calibration coefficients (`0xA0..=0xB8`, 25 bytes).
#[derive(Debug, Clone, Copy)]
pub struct Qmp6988Calibration {
    pub a0: f64,
    pub a1: f64,
    pub a2: f64,
    pub b00: f64,
    pub bt1: f64,
    pub bt2: f64,
    pub bp1: f64,
    pub b11: f64,
    pub bp2: f64,
    pub b12: f64,
    pub b21: f64,
    pub bp3: f64,
}

fn sign_extend_20(v: u32) -> i32 {
    if v & 0x80000 != 0 {
        (v as i32) - 0x10_0000
    } else {
        v as i32
    }
}

impl Qmp6988Calibration {
    /// Decode the 25-byte QMP6988 OTP register block (`0xA0..=0xB8`) per datasheet Table 9.
    pub fn from_bytes(cal: &[u8; 25]) -> Self {
        let b00_raw = sign_extend_20(
            ((u32::from(cal[0])) << 12)
                | ((u32::from(cal[1])) << 4)
                | ((u32::from(cal[24]) & 0xF0) >> 4),
        );
        let bt1_raw = i16::from_be_bytes([cal[2], cal[3]]);
        let bt2_raw = i16::from_be_bytes([cal[4], cal[5]]);
        let bp1_raw = i16::from_be_bytes([cal[6], cal[7]]);
        let b11_raw = i16::from_be_bytes([cal[8], cal[9]]);
        let bp2_raw = i16::from_be_bytes([cal[10], cal[11]]);
        let b12_raw = i16::from_be_bytes([cal[12], cal[13]]);
        let b21_raw = i16::from_be_bytes([cal[14], cal[15]]);
        let bp3_raw = i16::from_be_bytes([cal[16], cal[17]]);
        let a0_raw = sign_extend_20(
            ((u32::from(cal[18])) << 12)
                | ((u32::from(cal[19])) << 4)
                | (u32::from(cal[24]) & 0x0F),
        );
        let a1_raw = i16::from_be_bytes([cal[20], cal[21]]);
        let a2_raw = i16::from_be_bytes([cal[22], cal[23]]);

        Self {
            a0: f64::from(a0_raw) / 16.0,
            a1: -6.30e-3 + 4.30e-4 * f64::from(a1_raw) / 32_767.0,
            a2: -1.90e-11 + 1.20e-10 * f64::from(a2_raw) / 32_767.0,
            b00: f64::from(b00_raw) / 16.0,
            bt1: 1.00e-1 + 9.10e-2 * f64::from(bt1_raw) / 32_767.0,
            bt2: 1.20e-8 + 1.20e-6 * f64::from(bt2_raw) / 32_767.0,
            bp1: 3.30e-2 + 1.90e-2 * f64::from(bp1_raw) / 32_767.0,
            b11: 2.10e-7 + 1.40e-7 * f64::from(b11_raw) / 32_767.0,
            bp2: -6.30e-10 + 3.50e-10 * f64::from(bp2_raw) / 32_767.0,
            b12: 2.90e-13 + 7.60e-13 * f64::from(b12_raw) / 32_767.0,
            b21: 2.10e-15 + 1.20e-14 * f64::from(b21_raw) / 32_767.0,
            bp3: 1.30e-16 + 7.90e-17 * f64::from(bp3_raw) / 32_767.0,
        }
    }

    /// Compensate a 6-byte raw QMP6988 reading (`0xF7..=0xFC`) into `(pressure_hpa, temperature_c)`.
    pub fn compensate(&self, raw: &[u8; 6]) -> (f64, f64) {
        let dp_u = (u32::from(raw[0]) << 16) | (u32::from(raw[1]) << 8) | u32::from(raw[2]);
        let dt_u = (u32::from(raw[3]) << 16) | (u32::from(raw[4]) << 8) | u32::from(raw[5]);
        let dp = (dp_u as i32 - 8_388_608) as f64;
        let dt = (dt_u as i32 - 8_388_608) as f64;

        let tr = self.a0 + self.a1 * dt + self.a2 * dt * dt;
        let temp_c = tr / 256.0;
        let pr = self.b00
            + self.bt1 * tr
            + self.bp1 * dp
            + self.b11 * tr * dp
            + self.bt2 * tr * tr
            + self.bp2 * dp * dp
            + self.b12 * dp * tr * tr
            + self.b21 * dp * dp * tr
            + self.bp3 * dp * dp * dp;
        let pressure_hpa = pr / 100.0;
        (round2(pressure_hpa), round2(temp_c))
    }
}

/// Identify the attached Grove unit from the detected sensor readings.
pub fn build_grove_reading(
    sht30: Option<(f64, f64)>,
    qmp6988: Option<(f64, f64)>,
) -> Option<GroveReading> {
    match (sht30, qmp6988) {
        (Some((t_sht, rh)), Some((p_hpa, _t_qmp))) => Some(GroveReading {
            device: "Unit ENV III".to_string(),
            sensors: vec!["sht30".to_string(), "qmp6988".to_string()],
            temperature_c: Some(t_sht),
            humidity_pct: Some(rh),
            pressure_hpa: Some(p_hpa),
        }),
        (Some((t_sht, rh)), None) => Some(GroveReading {
            device: "SHT30".to_string(),
            sensors: vec!["sht30".to_string()],
            temperature_c: Some(t_sht),
            humidity_pct: Some(rh),
            pressure_hpa: None,
        }),
        (None, Some((p_hpa, t_qmp))) => Some(GroveReading {
            device: "QMP6988".to_string(),
            sensors: vec!["qmp6988".to_string()],
            temperature_c: Some(t_qmp),
            humidity_pct: None,
            pressure_hpa: Some(p_hpa),
        }),
        (None, None) => None,
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn format_utc_rfc3339(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;
    let ss = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

#[cfg(target_os = "linux")]
fn read_imu_hw() -> Option<ImuReading> {
    read_imu_from_iio_root(Path::new(DEFAULT_IIO_DEVICES_DIR))
}

#[cfg(not(target_os = "linux"))]
fn read_imu_hw() -> Option<ImuReading> {
    Some(ImuReading {
        accel_mps2: Vec3 {
            x: 0.05,
            y: -0.02,
            z: 9.81,
        },
        gyro_rads: Vec3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        mag_ut: Some(Vec3 {
            x: 21.5,
            y: -4.2,
            z: -42.8,
        }),
        temp_c: Some(35.04),
        pitch_deg: -0.29,
        roll_deg: -0.12,
    })
}

#[cfg(target_os = "linux")]
fn i2c_set_slave(fd: libc::c_int, addr: u8) -> bool {
    // I2C_SLAVE = 0x0703
    unsafe { libc::ioctl(fd, 0x0703 as libc::Ioctl, addr as libc::c_ulong) >= 0 }
}

#[cfg(target_os = "linux")]
fn i2c_write_all(file: &mut fs::File, bytes: &[u8]) -> bool {
    use std::io::Write;
    file.write_all(bytes).is_ok()
}

#[cfg(target_os = "linux")]
fn i2c_read_exact(file: &mut fs::File, buf: &mut [u8]) -> bool {
    use std::io::Read;
    file.read_exact(buf).is_ok()
}

#[cfg(target_os = "linux")]
fn read_sht30_linux(file: &mut fs::File) -> Option<(f64, f64)> {
    use std::os::unix::io::AsRawFd;

    if !i2c_set_slave(file.as_raw_fd(), SHT30_I2C_ADDR) {
        return None;
    }
    // High-repeatability single-shot, no clock stretching (avoids bcm2835 I2C quirk).
    if !i2c_write_all(file, &[0x24, 0x00]) {
        return None;
    }
    std::thread::sleep(Duration::from_millis(20));
    let mut frame = [0u8; 6];
    if !i2c_read_exact(file, &mut frame) {
        return None;
    }
    decode_sht30_measurement(&frame)
}

#[cfg(target_os = "linux")]
fn read_qmp6988_linux(file: &mut fs::File) -> Option<(f64, f64)> {
    use std::os::unix::io::AsRawFd;

    if !i2c_set_slave(file.as_raw_fd(), QMP6988_I2C_ADDR) {
        return None;
    }
    // Verify chip ID register 0xD1 == 0x5C
    if !i2c_write_all(file, &[0xD1]) {
        return None;
    }
    let mut chip_id = [0u8; 1];
    if !i2c_read_exact(file, &mut chip_id) || chip_id[0] != QMP6988_CHIP_ID {
        return None;
    }

    // Read 25-byte OTP calibration block (0xA0..=0xB8)
    if !i2c_write_all(file, &[0xA0]) {
        return None;
    }
    let mut cal_bytes = [0u8; 25];
    if !i2c_read_exact(file, &mut cal_bytes) {
        return None;
    }
    let cal = Qmp6988Calibration::from_bytes(&cal_bytes);

    // Trigger forced measurement: 4x temp oversampling (0x03<<5), 4x press oversampling (0x03<<2), forced mode (0x01) = 0x6D
    if !i2c_write_all(file, &[0xF4, 0x6D]) {
        return None;
    }
    std::thread::sleep(Duration::from_millis(40));

    // Read 6 raw pressure+temp bytes (0xF7..=0xFC)
    if !i2c_write_all(file, &[0xF7]) {
        return None;
    }
    let mut raw = [0u8; 6];
    if !i2c_read_exact(file, &mut raw) {
        return None;
    }

    Some(cal.compensate(&raw))
}

/// Execute a Grove sensor read with a single cold-start retry if the first read returns `None`.
pub fn read_grove_with_cold_retry<F>(
    retry_delay: Duration,
    mut read_once: F,
) -> Option<GroveReading>
where
    F: FnMut() -> Option<GroveReading>,
{
    if let Some(reading) = read_once() {
        return Some(reading);
    }
    if !retry_delay.is_zero() {
        std::thread::sleep(retry_delay);
    }
    read_once()
}

#[cfg(target_os = "linux")]
async fn read_grove_hw() -> Option<GroveReading> {
    tokio::task::spawn_blocking(|| {
        let _guard = GroveI2cGuard::acquire(
            DEFAULT_GROVE_5V_BRIGHTNESS_PATH,
            DEFAULT_GROVE_FUN_BRIGHTNESS_PATH,
        )
        .ok()?;
        std::thread::sleep(GROVE_POWER_SETTLE_DELAY);

        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(DEFAULT_GROVE_I2C_BUS_PATH)
            .ok()?;

        read_grove_with_cold_retry(GROVE_COLD_RETRY_DELAY, || {
            let sht30 = read_sht30_linux(&mut file);
            let qmp6988 = read_qmp6988_linux(&mut file);
            build_grove_reading(sht30, qmp6988)
        })
    })
    .await
    .ok()
    .flatten()
}

#[cfg(not(target_os = "linux"))]
async fn read_grove_hw() -> Option<GroveReading> {
    let _ = (
        GROVE_POWER_SETTLE_DELAY,
        GROVE_COLD_RETRY_DELAY,
        DEFAULT_GROVE_5V_BRIGHTNESS_PATH,
        DEFAULT_GROVE_FUN_BRIGHTNESS_PATH,
        SHT30_I2C_ADDR,
        QMP6988_I2C_ADDR,
        QMP6988_CHIP_ID,
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_iio_devices_by_name_and_computes_bmi270_bmm150_math() {
        let dir = std::env::temp_dir().join(format!("clawzero-iio-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let dev0 = dir.join(if cfg!(windows) {
            "iio_device0"
        } else {
            "iio:device0"
        });
        let dev1 = dir.join(if cfg!(windows) {
            "iio_device1"
        } else {
            "iio:device1"
        });
        fs::create_dir_all(&dev0).unwrap();
        fs::create_dir_all(&dev1).unwrap();

        // Put bmm150 at device0 and bmi270 at device1 to prove dynamic discovery by name
        fs::write(dev0.join("name"), "bmm150\n").unwrap();
        fs::write(dev0.join("in_magn_scale"), "0.000625\n").unwrap();
        fs::write(dev0.join("in_magn_x_raw"), "320\n").unwrap(); // 320 * 0.000625 * 100 = 20.0 uT
        fs::write(dev0.join("in_magn_y_raw"), "-160\n").unwrap(); // -10.0 uT
        fs::write(dev0.join("in_magn_z_raw"), "640\n").unwrap(); // 40.0 uT

        fs::write(dev1.join("name"), "bmi270\n").unwrap();
        fs::write(dev1.join("in_accel_scale"), "0.000598\n").unwrap();
        fs::write(dev1.join("in_accel_x_raw"), "0\n").unwrap();
        fs::write(dev1.join("in_accel_y_raw"), "0\n").unwrap();
        fs::write(dev1.join("in_accel_z_raw"), "16405\n").unwrap(); // ~9.81 m/s^2
        fs::write(dev1.join("in_anglvel_scale"), "0.001065\n").unwrap();
        fs::write(dev1.join("in_anglvel_x_raw"), "10\n").unwrap();
        fs::write(dev1.join("in_anglvel_y_raw"), "-20\n").unwrap();
        fs::write(dev1.join("in_anglvel_z_raw"), "0\n").unwrap();
        // Real verified Cardputer Zero BMI270 die temp reading: (6162 + 11776) * 1.953125 / 1000 = 35.04 C
        fs::write(dev1.join("in_temp_raw"), "6162\n").unwrap();
        fs::write(dev1.join("in_temp_offset"), "11776\n").unwrap();
        fs::write(dev1.join("in_temp_scale"), "1.953125\n").unwrap();

        let reading = read_imu_from_iio_root(&dir).expect("imu reading");
        assert!((reading.accel_mps2.z - 9.8102).abs() < 0.01);
        assert_eq!(reading.temp_c, Some(35.04));
        assert_eq!(reading.pitch_deg, 0.0);
        assert_eq!(reading.roll_deg, 0.0);

        let mag = reading.mag_ut.expect("bmm150 mag");
        assert!((mag.x - 20.0).abs() < 1e-4);
        assert!((mag.y - (-10.0)).abs() < 1e-4);
        assert!((mag.z - 40.0).abs() < 1e-4);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verifies_sht30_crc8_and_temp_rh_decoding() {
        // SHT30 datasheet example: 0xBEEF -> CRC 0x92
        assert_eq!(sht30_crc8(&[0xBE, 0xEF]), 0x92);

        // ~25.0 C: raw_t = (25 + 45) / 175 * 65535 = 26214 = 0x6666
        // ~50.0 %RH: raw_rh = 50 / 100 * 65535 = 32768 = 0x8000
        let t_bytes = 26_214u16.to_be_bytes();
        let rh_bytes = 32_768u16.to_be_bytes();
        let frame = [
            t_bytes[0],
            t_bytes[1],
            sht30_crc8(&t_bytes),
            rh_bytes[0],
            rh_bytes[1],
            sht30_crc8(&rh_bytes),
        ];
        let (temp_c, rh_pct) = decode_sht30_measurement(&frame).expect("valid sht30");
        assert!((temp_c - 25.0).abs() < 0.05);
        assert!((rh_pct - 50.0).abs() < 0.05);

        // Corrupt CRC must be rejected
        let mut bad = frame;
        bad[2] ^= 0xFF;
        assert!(decode_sht30_measurement(&bad).is_none());
    }

    #[test]
    fn computes_qmp6988_calibration_and_compensation() {
        // Construct deterministic calibration where a0 = 25.0 * 256 = 6400 (a0_raw = 6400 * 16 = 102400 = 0x19000)
        // and b00 = 101325.0 Pa (b00_raw = 101325 * 16 = 1621200 -> 20-bit signed max is 524287, so use b00_raw = 100000 -> b00 = 6250 Pa)
        // and test zero-offset raw (dp = 0, dt = 0 -> raw = 0x800000).
        let mut cal = [0u8; 25];
        // b00_raw = 0x186A0 (100000) => b00 = 6250.0 Pa
        cal[0] = 0x18;
        cal[1] = 0x6A;
        // a0_raw = 0x19000 (102400) => a0 = 6400.0 => temp_c = 6400 / 256 = 25.0 C
        cal[18] = 0x19;
        cal[19] = 0x00;
        cal[24] = 0x00; // low nibbles both 0

        let coeffs = Qmp6988Calibration::from_bytes(&cal);
        assert!((coeffs.a0 - 6400.0).abs() < 1e-6);
        assert!((coeffs.b00 - 6250.0).abs() < 1e-6);

        // Raw mid-scale (dp = 0, dt = 0)
        let raw = [0x80, 0x00, 0x00, 0x80, 0x00, 0x00];
        let (p_hpa, t_c) = coeffs.compensate(&raw);
        assert!((t_c - 25.0).abs() < 1e-2);
        // pr = b00 + bt1 * tr + bt2 * tr^2 = 6250 + 0.1 * 6400 + 1.2e-8 * 6400^2 ≈ 6890.49 Pa = 68.90 hPa
        assert!((p_hpa - 68.90).abs() < 0.05);

        // Unit ENV III identification
        let env3 = build_grove_reading(Some((24.5, 48.2)), Some((1013.25, 24.8))).expect("env3");
        assert_eq!(env3.device, "Unit ENV III");
        assert_eq!(env3.sensors, vec!["sht30", "qmp6988"]);
        assert_eq!(env3.pressure_hpa, Some(1013.25));
    }

    #[test]
    fn grove_i2c_guard_restores_original_values_on_drop_and_error() {
        let dir = std::env::temp_dir().join(format!("clawzero-grove-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let v5 = dir.join("grove_5v_out");
        let fun = dir.join("grove_fun");

        // Normal drop: 0/0 -> 1/1 -> restored to 0/0
        fs::write(&v5, "0\n").unwrap();
        fs::write(&fun, "0\n").unwrap();
        {
            let _guard = GroveI2cGuard::acquire(&v5, &fun).expect("acquire grove");
            assert_eq!(fs::read_to_string(&v5).unwrap().trim(), "1");
            assert_eq!(fs::read_to_string(&fun).unwrap().trim(), "1");
        }
        assert_eq!(fs::read_to_string(&v5).unwrap().trim(), "0");
        assert_eq!(fs::read_to_string(&fun).unwrap().trim(), "0");

        // Already powered: 1/1 stays 1/1 after drop
        fs::write(&v5, "1\n").unwrap();
        fs::write(&fun, "1\n").unwrap();
        {
            let _guard = GroveI2cGuard::acquire(&v5, &fun).expect("acquire already on");
        }
        assert_eq!(fs::read_to_string(&v5).unwrap().trim(), "1");
        assert_eq!(fs::read_to_string(&fun).unwrap().trim(), "1");

        // Missing grove_fun fails cleanly and does not leave v5 stuck on
        fs::write(&v5, "0\n").unwrap();
        let missing_fun = dir.join("does_not_exist");
        assert!(GroveI2cGuard::acquire(&v5, &missing_fun).is_err());
        assert_eq!(fs::read_to_string(&v5).unwrap().trim(), "0");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_sensors_read_include_params() {
        let both = parse_sensors_read_params(None).expect("default both");
        assert!(both.imu && both.grove);

        let imu_only = parse_sensors_read_params(Some(r#"{"include":["imu"]}"#)).expect("imu");
        assert!(imu_only.imu && !imu_only.grove);

        let grove_only =
            parse_sensors_read_params(Some(r#"{"include":["grove"]}"#)).expect("grove");
        assert!(!grove_only.imu && grove_only.grove);

        assert!(parse_sensors_read_params(Some(r#"{"include":["lidar"]}"#)).is_err());
    }

    #[test]
    fn grove_cold_settle_constants_and_single_retry_behavior() {
        assert_eq!(GROVE_POWER_SETTLE_DELAY, Duration::from_millis(250));
        assert_eq!(GROVE_COLD_RETRY_DELAY, Duration::from_millis(100));

        // First read returns None (cold power-up), second read succeeds
        let mut attempts = 0usize;
        let recovered = read_grove_with_cold_retry(Duration::ZERO, || {
            attempts += 1;
            if attempts == 1 {
                None
            } else {
                build_grove_reading(Some((24.5, 48.0)), Some((1013.2, 24.4)))
            }
        });
        assert_eq!(attempts, 2);
        let reading = recovered.expect("recovered on retry");
        assert_eq!(reading.device, "Unit ENV III");

        // When first read succeeds, no retry is performed
        let mut fast_attempts = 0usize;
        let immediate = read_grove_with_cold_retry(Duration::ZERO, || {
            fast_attempts += 1;
            build_grove_reading(Some((23.0, 50.0)), None)
        });
        assert_eq!(fast_attempts, 1);
        assert_eq!(immediate.unwrap().device, "SHT30");
    }
}
