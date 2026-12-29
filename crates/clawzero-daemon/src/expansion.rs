use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use clawzero_common::ipc::ExpansionCapInfo;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::notifications::now_unix_secs;

/// Cardputer Zero 14-pin EXT.CAP 5V rail brightness sysfs path (`root:gpio`, `0664`).
pub const DEFAULT_EXT_5V_BRIGHTNESS_PATH: &str = "/sys/class/leds/ext_5v_out/brightness";

/// Cardputer Zero GNSS UART device (`root:dialout`, `0660`, ATGM336H-6N at 115200 8N1).
pub const DEFAULT_GNSS_UART_PATH: &str = "/dev/ttyS0";

/// Optional I2C bus for PI4IOE5V6408 0x43 expander probe on Cap LoRa-1262.
pub const DEFAULT_I2C_BUS_PATH: &str = "/dev/i2c-1";

/// Default `location.get` fix timeout in milliseconds.
pub const DEFAULT_LOCATION_TIMEOUT_MS: u64 = 10_000;

/// Minimum `location.get` fix timeout in milliseconds.
pub const MIN_LOCATION_TIMEOUT_MS: u64 = 1_000;

/// Maximum `location.get` fix timeout in milliseconds.
pub const MAX_LOCATION_TIMEOUT_MS: u64 = 30_000;

/// Maximum `location.get` cached-fix `maxAgeMs` (5 minutes).
pub const MAX_LOCATION_MAX_AGE_MS: u64 = 300_000;

/// Time to wait for the EXT.CAP 5V rail to stabilize before probing I2C/UART.
const EXT_5V_SETTLE_DELAY: Duration = Duration::from_millis(400);

/// Maximum time to wait for the first valid NMEA sentence during `location.get` before
/// concluding that no GNSS receiver is streaming (`LOCATION_UNAVAILABLE`).
const NMEA_STREAM_DETECT_TIMEOUT: Duration = Duration::from_millis(2_500);

/// Grid step in degrees (~2.2 km at equator) used to blur coordinates when `desiredAccuracy == "coarse"`.
const COARSE_GRID_DEG: f64 = 0.02;

/// Knots to meters/second conversion factor.
const KNOTS_TO_MPS: f64 = 0.514_444;

/// RAII power guard for `/sys/class/leds/ext_5v_out/brightness`.
///
/// Reads the current rail state (`0` or `1`), writes `1` only if it was `0`, and always restores
/// the original state on `Drop` so ClawZero neither drains the battery nor cuts power while
/// another app is actively using the expansion cap.
pub struct Ext5vPowerGuard {
    path: PathBuf,
    was_off: bool,
}

impl Ext5vPowerGuard {
    /// Acquire power on `path`, saving the original state for automatic restoration on drop.
    pub fn acquire(path: impl Into<PathBuf>) -> Result<Self, std::io::Error> {
        let path = path.into();
        let raw = fs::read_to_string(&path)?;
        let was_off = raw.trim() == "0";
        if was_off {
            fs::write(&path, b"1")?;
        }
        Ok(Self { path, was_off })
    }

    /// Returns `true` if the rail was originally off (`0`) and will be turned back off on drop.
    pub fn was_originally_off(&self) -> bool {
        self.was_off
    }
}

impl Drop for Ext5vPowerGuard {
    fn drop(&mut self) {
        if self.was_off {
            let _ = fs::write(&self.path, b"0");
        }
    }
}

/// Desired accuracy level accepted by OpenClaw's `location.get` command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DesiredAccuracy {
    Coarse,
    #[default]
    Balanced,
    Precise,
}

/// Incoming `location.get` JSON parameters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationGetParams {
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_age_ms: Option<u64>,
    #[serde(default)]
    pub desired_accuracy: Option<DesiredAccuracy>,
}

/// Validated, clamped `location.get` options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedLocationOptions {
    pub timeout_ms: u64,
    pub max_age_ms: u64,
    pub desired_accuracy: DesiredAccuracy,
}

/// Parse and clamp `location.get` parameters.
pub fn parse_location_params(
    params_json: Option<&str>,
) -> Result<ResolvedLocationOptions, LocationError> {
    let parsed: LocationGetParams = match params_json {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw).map_err(|e| {
            LocationError::InvalidParams(format!("invalid location.get params: {e}"))
        })?,
        _ => LocationGetParams::default(),
    };

    let timeout_ms = parsed
        .timeout_ms
        .unwrap_or(DEFAULT_LOCATION_TIMEOUT_MS)
        .clamp(MIN_LOCATION_TIMEOUT_MS, MAX_LOCATION_TIMEOUT_MS);
    let max_age_ms = parsed.max_age_ms.unwrap_or(0).min(MAX_LOCATION_MAX_AGE_MS);
    let desired_accuracy = parsed.desired_accuracy.unwrap_or_default();

    Ok(ResolvedLocationOptions {
        timeout_ms,
        max_age_ms,
        desired_accuracy,
    })
}

/// Standard OpenClaw `location.get` response payload (coordinates redacted in `Debug`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationGetPayload {
    pub lat: f64,
    pub lon: f64,
    pub accuracy_meters: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude_meters: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_mps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_deg: Option<f64>,
    pub timestamp: String,
    pub is_precise: bool,
    pub source: String,
}

impl fmt::Debug for LocationGetPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocationGetPayload")
            .field("lat", &"[REDACTED]")
            .field("lon", &"[REDACTED]")
            .field("accuracy_meters", &self.accuracy_meters)
            .field("is_precise", &self.is_precise)
            .field("source", &self.source)
            .field("timestamp", &self.timestamp)
            .finish()
    }
}

/// Structured `location.get` error mapped into OpenClaw's stable error codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationError {
    Disabled(String),
    InvalidParams(String),
    Unavailable(String),
    Timeout(String),
}

impl LocationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled(_) => "LOCATION_DISABLED",
            Self::InvalidParams(_) => "INVALID_PARAMS",
            Self::Unavailable(_) => "LOCATION_UNAVAILABLE",
            Self::Timeout(_) => "LOCATION_TIMEOUT",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Disabled(m)
            | Self::InvalidParams(m)
            | Self::Unavailable(m)
            | Self::Timeout(m) => m,
        }
    }
}

/// Raw GNSS fix accumulated from `$GNRMC`/`$GPRMC` and `$GNGGA`/`$GPGGA` NMEA sentences.
#[derive(Clone, Default)]
pub struct GnssFix {
    pub lat: f64,
    pub lon: f64,
    pub accuracy_meters: f64,
    pub altitude_meters: Option<f64>,
    pub speed_mps: Option<f64>,
    pub heading_deg: Option<f64>,
    pub timestamp: String,
    pub satellites: u8,
}

impl fmt::Debug for GnssFix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GnssFix")
            .field("lat", &"[REDACTED]")
            .field("lon", &"[REDACTED]")
            .field("accuracy_meters", &self.accuracy_meters)
            .field("satellites", &self.satellites)
            .field("timestamp", &self.timestamp)
            .finish()
    }
}

impl GnssFix {
    /// Convert a raw GNSS fix into an OpenClaw [`LocationGetPayload`], applying ~2 km coarse
    /// grid blurring and omitting altitude/speed/heading when `desired_accuracy == Coarse`.
    pub fn to_payload(&self, desired_accuracy: DesiredAccuracy) -> LocationGetPayload {
        match desired_accuracy {
            DesiredAccuracy::Coarse => {
                let lat = ((self.lat / COARSE_GRID_DEG).round() * COARSE_GRID_DEG * 100.0).round()
                    / 100.0;
                let lon = ((self.lon / COARSE_GRID_DEG).round() * COARSE_GRID_DEG * 100.0).round()
                    / 100.0;
                LocationGetPayload {
                    lat,
                    lon,
                    accuracy_meters: self.accuracy_meters.max(2_000.0),
                    altitude_meters: None,
                    speed_mps: None,
                    heading_deg: None,
                    timestamp: self.timestamp.clone(),
                    is_precise: false,
                    source: "gps".to_string(),
                }
            }
            DesiredAccuracy::Balanced | DesiredAccuracy::Precise => LocationGetPayload {
                lat: self.lat,
                lon: self.lon,
                accuracy_meters: self.accuracy_meters,
                altitude_meters: self.altitude_meters,
                speed_mps: self.speed_mps,
                heading_deg: self.heading_deg,
                timestamp: self.timestamp.clone(),
                is_precise: true,
                source: "gps".to_string(),
            },
        }
    }
}

#[derive(Clone)]
struct CachedFix {
    fix: GnssFix,
    captured_at: Instant,
}

/// Shared serializer for `ext_5v_out` + `/dev/ttyS0` operations plus in-memory last-fix cache.
#[derive(Clone, Default)]
pub struct ExpansionManager {
    hw_lock: Arc<Mutex<()>>,
    cached_fix: Arc<StdMutex<Option<CachedFix>>>,
}

impl fmt::Debug for ExpansionManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpansionManager").finish_non_exhaustive()
    }
}

impl ExpansionManager {
    pub fn new() -> Self {
        Self {
            hw_lock: Arc::new(Mutex::new(())),
            cached_fix: Arc::new(StdMutex::new(None)),
        }
    }

    /// Store a valid fix in the in-memory cache (for `maxAgeMs` fast-path).
    pub fn cache_fix(&self, fix: GnssFix) {
        if let Ok(mut slot) = self.cached_fix.lock() {
            *slot = Some(CachedFix {
                fix,
                captured_at: Instant::now(),
            });
        }
    }

    /// Return a cached fix if its age is `<= max_age_ms`.
    pub fn fresh_cached_fix(&self, max_age_ms: u64) -> Option<GnssFix> {
        if max_age_ms == 0 {
            return None;
        }
        let guard = self.cached_fix.lock().ok()?;
        let cached = guard.as_ref()?;
        if cached.captured_at.elapsed() <= Duration::from_millis(max_age_ms) {
            Some(cached.fix.clone())
        } else {
            None
        }
    }

    /// Non-destructively probe the Cardputer Zero EXT.CAP slot for Cap LoRa-1262 (GNSS / I2C 0x43).
    pub async fn probe_expansion_caps(&self) -> Option<ExpansionCapInfo> {
        let _guard = self.hw_lock.lock().await;
        probe_expansion_caps_hw().await
    }

    /// Execute OpenClaw's `location.get` command against the ATGM336H-6N GNSS receiver.
    pub async fn get_location(
        &self,
        params_json: Option<&str>,
    ) -> Result<LocationGetPayload, LocationError> {
        let opts = parse_location_params(params_json)?;

        // Fast path: return a fresh cached fix without powering up the expansion cap.
        if let Some(cached) = self.fresh_cached_fix(opts.max_age_ms) {
            return Ok(cached.to_payload(opts.desired_accuracy));
        }

        let _guard = self.hw_lock.lock().await;

        // Re-check cache after acquiring hardware lock in case a concurrent call just succeeded.
        if let Some(cached) = self.fresh_cached_fix(opts.max_age_ms) {
            return Ok(cached.to_payload(opts.desired_accuracy));
        }

        let fix = acquire_gnss_fix_hw(Duration::from_millis(opts.timeout_ms)).await?;
        self.cache_fix(fix.clone());
        Ok(fix.to_payload(opts.desired_accuracy))
    }
}

/// Verify an NMEA 0183 sentence XOR checksum (`$...*HH`).
pub fn verify_nmea_checksum(sentence: &str) -> bool {
    let trimmed = sentence.trim();
    if !trimmed.starts_with('$') || trimmed.len() < 5 {
        return false;
    }
    let Some(star_idx) = trimmed.rfind('*') else {
        return false;
    };
    if star_idx + 3 != trimmed.len() {
        return false;
    }
    let hex_part = &trimmed[star_idx + 1..];
    let Ok(expected) = u8::from_str_radix(hex_part, 16) else {
        return false;
    };
    let computed = trimmed.as_bytes()[1..star_idx]
        .iter()
        .fold(0u8, |acc, &b| acc ^ b);
    computed == expected
}

/// Returns `true` if `sentence` is a valid checksummed GNSS NMEA 0183 sentence (`$GN/$GP/$GL/$BD`).
pub fn is_valid_gnss_nmea_sentence(sentence: &str) -> bool {
    let trimmed = sentence.trim();
    if !verify_nmea_checksum(trimmed) {
        return false;
    }
    trimmed.starts_with("$GN")
        || trimmed.starts_with("$GP")
        || trimmed.starts_with("$GL")
        || trimmed.starts_with("$BD")
}

/// Convert NMEA `ddmm.mmmm` / `dddmm.mmmm` + hemisphere (`N`/`S`/`E`/`W`) to signed decimal degrees.
pub fn parse_nmea_coord(raw: &str, hemi: &str) -> Option<f64> {
    let raw = raw.trim();
    let hemi = hemi.trim();
    if raw.is_empty() || hemi.is_empty() {
        return None;
    }
    let dot = raw.find('.')?;
    if dot < 3 {
        return None;
    }
    let deg_digits = dot - 2;
    let deg: f64 = raw[..deg_digits].parse().ok()?;
    let min: f64 = raw[deg_digits..].parse().ok()?;
    if !deg.is_finite() || !min.is_finite() || min >= 60.0 {
        return None;
    }
    let val = deg + (min / 60.0);
    match hemi {
        "N" | "E" => Some(val),
        "S" | "W" => Some(-val),
        _ => None,
    }
}

fn format_nmea_utc_iso8601(time_field: &str, date_field: &str) -> Option<String> {
    let t = time_field.trim();
    let d = date_field.trim();
    if t.len() < 6 || d.len() != 6 {
        return None;
    }
    let hh: u8 = t[0..2].parse().ok()?;
    let mm: u8 = t[2..4].parse().ok()?;
    let ss: u8 = t[4..6].parse().ok()?;
    let dd: u8 = d[0..2].parse().ok()?;
    let mo: u8 = d[2..4].parse().ok()?;
    let yy: u16 = d[4..6].parse().ok()?;
    if hh > 23 || mm > 59 || ss > 60 || !(1..=31).contains(&dd) || !(1..=12).contains(&mo) {
        return None;
    }
    let year = 2000 + yy;
    Some(format!(
        "{year:04}-{mo:02}-{dd:02}T{hh:02}:{mm:02}:{ss:02}Z"
    ))
}

fn fallback_utc_iso8601(unix_secs: u64) -> String {
    // Civil-from-days (Howard Hinnant algorithm) for clean UTC ISO-8601 without extra crates.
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

/// Incremental NMEA 0183 accumulator combining `$GNRMC`/`$GPRMC` and `$GNGGA`/`$GPGGA` frames.
#[derive(Debug, Default)]
pub struct NmeaAccumulator {
    pub saw_valid_nmea: bool,
    pub satellites_in_use: u8,
    rmc_valid: bool,
    gga_valid: bool,
    lat: Option<f64>,
    lon: Option<f64>,
    hdop: Option<f64>,
    altitude_meters: Option<f64>,
    speed_mps: Option<f64>,
    heading_deg: Option<f64>,
    timestamp: Option<String>,
}

impl NmeaAccumulator {
    /// Feed a single NMEA line. Returns `true` if the checksum was valid and the line was processed.
    pub fn feed_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if !is_valid_gnss_nmea_sentence(trimmed) {
            return false;
        }
        self.saw_valid_nmea = true;

        let body = &trimmed[1..trimmed.len() - 3]; // strip '$' and '*HH'
        let fields: Vec<&str> = body.split(',').collect();
        if fields.is_empty() {
            return true;
        }
        let talker_sentence = fields[0];

        if talker_sentence.ends_with("RMC") && fields.len() >= 10 {
            let status = fields[2].trim();
            if status == "A" {
                if let (Some(lat), Some(lon)) = (
                    parse_nmea_coord(fields[3], fields[4]),
                    parse_nmea_coord(fields[5], fields[6]),
                ) {
                    self.lat = Some(lat);
                    self.lon = Some(lon);
                    self.rmc_valid = true;
                    self.speed_mps = fields[7]
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|knots| knots * KNOTS_TO_MPS);
                    self.heading_deg = fields[8]
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && (0.0..=360.0).contains(v));
                    if let Some(iso) = format_nmea_utc_iso8601(fields[1], fields[9]) {
                        self.timestamp = Some(iso);
                    }
                }
            } else {
                self.rmc_valid = false;
            }
        } else if talker_sentence.ends_with("GGA") && fields.len() >= 10 {
            if let Ok(sats) = fields[7].trim().parse::<u8>() {
                self.satellites_in_use = sats;
            }
            let fix_quality: u8 = fields[6].trim().parse().unwrap_or(0);
            if fix_quality > 0 {
                if let (Some(lat), Some(lon)) = (
                    parse_nmea_coord(fields[2], fields[3]),
                    parse_nmea_coord(fields[4], fields[5]),
                ) {
                    self.lat = Some(lat);
                    self.lon = Some(lon);
                    self.gga_valid = true;
                }
                self.hdop = fields[8]
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0);
                self.altitude_meters = fields[9]
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite());
            } else {
                self.gga_valid = false;
            }
        }

        true
    }

    /// Return a completed [`GnssFix`] once valid coordinates have been parsed from RMC or GGA.
    pub fn current_fix(&self) -> Option<GnssFix> {
        if !(self.rmc_valid || self.gga_valid) {
            return None;
        }
        let (lat, lon) = (self.lat?, self.lon?);
        let accuracy_meters = self.hdop.map(|h| (h * 2.5).max(1.0)).unwrap_or(15.0);
        let timestamp = self
            .timestamp
            .clone()
            .unwrap_or_else(|| fallback_utc_iso8601(now_unix_secs()));
        Some(GnssFix {
            lat,
            lon,
            accuracy_meters,
            altitude_meters: self.altitude_meters,
            speed_mps: self.speed_mps,
            heading_deg: self.heading_deg,
            timestamp,
            satellites: self.satellites_in_use,
        })
    }

    /// Returns `true` when we have both a valid fix AND GGA metadata (or RMC + GGA).
    pub fn has_complete_fix(&self) -> bool {
        self.rmc_valid && self.gga_valid && self.lat.is_some() && self.lon.is_some()
    }
}

#[cfg(target_os = "linux")]
fn probe_i2c_0x43(bus_path: &Path) -> bool {
    use std::os::unix::io::AsRawFd;

    let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(bus_path) else {
        return false;
    };
    let fd = file.as_raw_fd();
    // I2C_SLAVE = 0x0703; read-only 1-byte probe at 0x43 (PI4IOE5V6408).
    let rc = unsafe { libc::ioctl(fd, 0x0703 as libc::Ioctl, 0x43 as libc::c_ulong) };
    if rc < 0 {
        return false;
    }
    let mut byte = [0u8; 1];
    let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
    n == 1
}

#[cfg(target_os = "linux")]
fn open_uart_115200_raw(uart_path: &Path) -> Result<fs::File, std::io::Error> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(uart_path)?;
    let fd = file.as_raw_fd();

    unsafe {
        let mut tio: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut tio) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        libc::cfmakeraw(&mut tio);
        libc::cfsetispeed(&mut tio, libc::B115200);
        libc::cfsetospeed(&mut tio, libc::B115200);
        tio.c_cflag |= libc::CS8 | libc::CREAD | libc::CLOCAL;
        tio.c_cflag &= !(libc::PARENB | libc::CSTOPB | libc::CRTSCTS);
        if libc::tcsetattr(fd, libc::TCSANOW, &tio) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        libc::tcflush(fd, libc::TCIFLUSH);
    }

    Ok(file)
}

#[cfg(target_os = "linux")]
fn read_nmea_from_uart_blocking(
    uart_path: &Path,
    timeout: Duration,
    stop_on_first_nmea: bool,
) -> Result<NmeaAccumulator, LocationError> {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;

    let mut file = open_uart_115200_raw(uart_path).map_err(|e| {
        LocationError::Unavailable(format!("cannot open {}: {e}", uart_path.display()))
    })?;
    let fd = file.as_raw_fd();

    let started = Instant::now();
    let mut acc = NmeaAccumulator::default();
    let mut line_buf = Vec::<u8>::with_capacity(128);
    let mut chunk = [0u8; 256];
    let mut first_fix_at: Option<Instant> = None;

    while started.elapsed() < timeout {
        if !stop_on_first_nmea
            && !acc.saw_valid_nmea
            && started.elapsed() >= NMEA_STREAM_DETECT_TIMEOUT
        {
            return Err(LocationError::Unavailable(
                "no valid NMEA 0183 stream detected on /dev/ttyS0".to_string(),
            ));
        }

        let remaining_ms = timeout
            .saturating_sub(started.elapsed())
            .as_millis()
            .min(200) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, remaining_ms.max(10)) };
        if ready <= 0 {
            if let Some(t) = first_fix_at {
                if t.elapsed() >= Duration::from_millis(600) {
                    return Ok(acc);
                }
            }
            continue;
        }

        match file.read(&mut chunk) {
            Ok(0) => continue,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' {
                        if let Ok(line) = std::str::from_utf8(&line_buf) {
                            if acc.feed_line(line) {
                                if stop_on_first_nmea {
                                    return Ok(acc);
                                }
                                if acc.has_complete_fix() {
                                    return Ok(acc);
                                }
                                if acc.current_fix().is_some() && first_fix_at.is_none() {
                                    first_fix_at = Some(Instant::now());
                                }
                            }
                        }
                        line_buf.clear();
                    } else if line_buf.len() < 160 {
                        line_buf.push(b);
                    }
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => {
                return Err(LocationError::Unavailable(format!(
                    "UART read error on {}: {e}",
                    uart_path.display()
                )));
            }
        }
    }

    Ok(acc)
}

#[cfg(target_os = "linux")]
async fn probe_expansion_caps_hw() -> Option<ExpansionCapInfo> {
    tokio::task::spawn_blocking(|| {
        let _power = Ext5vPowerGuard::acquire(DEFAULT_EXT_5V_BRIGHTNESS_PATH).ok()?;
        std::thread::sleep(EXT_5V_SETTLE_DELAY);

        let i2c_0x43 = probe_i2c_0x43(Path::new(DEFAULT_I2C_BUS_PATH));
        let gnss_present = read_nmea_from_uart_blocking(
            Path::new(DEFAULT_GNSS_UART_PATH),
            Duration::from_secs(2),
            true,
        )
        .map(|acc| acc.saw_valid_nmea)
        .unwrap_or(false);

        if gnss_present || i2c_0x43 {
            Some(ExpansionCapInfo {
                id: "cap-lora-1262".to_string(),
                name: "Cap LoRa-1262 (GNSS)".to_string(),
                gnss_present,
                i2c_expander_0x43: i2c_0x43,
                uart_device: DEFAULT_GNSS_UART_PATH.to_string(),
                probed_at: now_unix_secs(),
            })
        } else {
            None
        }
    })
    .await
    .ok()
    .flatten()
}

#[cfg(not(target_os = "linux"))]
async fn probe_expansion_caps_hw() -> Option<ExpansionCapInfo> {
    let _ = (
        EXT_5V_SETTLE_DELAY,
        NMEA_STREAM_DETECT_TIMEOUT,
        Path::new(DEFAULT_EXT_5V_BRIGHTNESS_PATH),
        Path::new(DEFAULT_GNSS_UART_PATH),
        Path::new(DEFAULT_I2C_BUS_PATH),
    );
    None
}

#[cfg(target_os = "linux")]
async fn acquire_gnss_fix_hw(timeout: Duration) -> Result<GnssFix, LocationError> {
    tokio::task::spawn_blocking(move || {
        let _power = Ext5vPowerGuard::acquire(DEFAULT_EXT_5V_BRIGHTNESS_PATH).map_err(|e| {
            LocationError::Unavailable(format!(
                "cannot control {DEFAULT_EXT_5V_BRIGHTNESS_PATH}: {e}"
            ))
        })?;
        std::thread::sleep(EXT_5V_SETTLE_DELAY);

        let acc = read_nmea_from_uart_blocking(Path::new(DEFAULT_GNSS_UART_PATH), timeout, false)?;
        if let Some(fix) = acc.current_fix() {
            Ok(fix)
        } else if acc.saw_valid_nmea {
            Err(LocationError::Timeout(format!(
                "no GNSS fix within {} ms ({} satellites in use; move outdoors for clear sky view)",
                timeout.as_millis(),
                acc.satellites_in_use
            )))
        } else {
            Err(LocationError::Unavailable(
                "no valid NMEA 0183 stream detected on /dev/ttyS0".to_string(),
            ))
        }
    })
    .await
    .map_err(|e| LocationError::Unavailable(format!("GNSS task join error: {e}")))?
}

#[cfg(not(target_os = "linux"))]
async fn acquire_gnss_fix_hw(_timeout: Duration) -> Result<GnssFix, LocationError> {
    Err(LocationError::Unavailable(
        "GNSS hardware (/dev/ttyS0) is only available on Linux".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_nmea_checksums_and_parses_indoor_no_fix_frames() {
        // Real indoor no-fix frames from Cardputer Zero Cap LoRa-1262 (ATGM336H-6N)
        let rmc_nofix = "$GNRMC,,V,,,,,,,,,,N,V*37";
        let gga_nofix = "$GNGGA,,,,,,0,00,25.5,,,,,,*64";

        assert!(verify_nmea_checksum(rmc_nofix));
        assert!(verify_nmea_checksum(gga_nofix));
        assert!(is_valid_gnss_nmea_sentence(rmc_nofix));
        assert!(is_valid_gnss_nmea_sentence(gga_nofix));
        assert!(!verify_nmea_checksum("$GNRMC,,V,,,,,,,,,,N,V*00"));
        assert!(!verify_nmea_checksum("garbage"));

        let mut acc = NmeaAccumulator::default();
        assert!(acc.feed_line(rmc_nofix));
        assert!(acc.feed_line(gga_nofix));
        assert!(acc.saw_valid_nmea);
        assert_eq!(acc.satellites_in_use, 0);
        assert!(acc.current_fix().is_none());
    }

    fn with_nmea_checksum(body: &str) -> String {
        let sum = body.as_bytes().iter().fold(0u8, |acc, &b| acc ^ b);
        format!("${body}*{sum:02X}")
    }

    #[test]
    fn parses_valid_ns_ew_fixes_and_applies_coarse_blurring() {
        // Valid Southern + Western fix (e.g., Sydney-ish / Buenos Aires-ish: 34°36.2220'S, 58°22.8960'W)
        let rmc =
            with_nmea_checksum("GNRMC,123519,A,3436.2220,S,05822.8960,W,10.0,185.5,291226,,,A");
        let gga =
            with_nmea_checksum("GNGGA,123519,3436.2220,S,05822.8960,W,1,08,1.2,45.6,M,0.0,M,,");

        let mut acc = NmeaAccumulator::default();
        assert!(acc.feed_line(&rmc));
        assert!(acc.feed_line(&gga));
        assert!(acc.has_complete_fix());
        assert_eq!(acc.satellites_in_use, 8);

        let fix = acc.current_fix().expect("valid fix");
        assert!((fix.lat - (-34.6037)).abs() < 1e-4);
        assert!((fix.lon - (-58.3816)).abs() < 1e-4);
        assert!((fix.accuracy_meters - 3.0).abs() < 1e-6);
        assert_eq!(fix.altitude_meters, Some(45.6));
        assert!((fix.speed_mps.unwrap() - 5.14444).abs() < 1e-4);
        assert_eq!(fix.heading_deg, Some(185.5));
        assert_eq!(fix.timestamp, "2026-12-29T12:35:19Z");

        // Balanced/Precise payload retains full details
        let precise = fix.to_payload(DesiredAccuracy::Precise);
        assert!(precise.is_precise);
        assert_eq!(precise.source, "gps");
        assert_eq!(precise.altitude_meters, Some(45.6));
        assert!(precise.speed_mps.is_some());
        assert!(precise.heading_deg.is_some());

        // Coarse payload blurs to ~2 km grid (0.02 deg) and omits altitude/speed/heading
        let coarse = fix.to_payload(DesiredAccuracy::Coarse);
        assert!(!coarse.is_precise);
        assert!(coarse.accuracy_meters >= 2_000.0);
        assert!((coarse.lat - (-34.60)).abs() < 1e-6);
        assert!((coarse.lon - (-58.38)).abs() < 1e-6);
        assert!(coarse.altitude_meters.is_none());
        assert!(coarse.speed_mps.is_none());
        assert!(coarse.heading_deg.is_none());

        // Debug must redact coordinates
        let dbg = format!("{precise:?}");
        assert!(!dbg.contains("-34.6037"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn ext_5v_power_guard_saves_and_restores_original_state() {
        let dir = std::env::temp_dir().join(format!("clawzero-ext5v-test-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("brightness");

        // Case 1: originally off ("0") -> turns on ("1"), restores "0" on drop
        fs::write(&path, "0\n").expect("write 0");
        {
            let guard = Ext5vPowerGuard::acquire(&path).expect("acquire from 0");
            assert!(guard.was_originally_off());
            assert_eq!(fs::read_to_string(&path).unwrap().trim(), "1");
        }
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), "0");

        // Case 2: originally on ("1") -> leaves "1" alone on drop
        fs::write(&path, "1\n").expect("write 1");
        {
            let guard = Ext5vPowerGuard::acquire(&path).expect("acquire from 1");
            assert!(!guard.was_originally_off());
            assert_eq!(fs::read_to_string(&path).unwrap().trim(), "1");
        }
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), "1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clamps_location_get_params_and_validates_error_codes() {
        let def = parse_location_params(None).expect("defaults");
        assert_eq!(def.timeout_ms, 10_000);
        assert_eq!(def.max_age_ms, 0);
        assert_eq!(def.desired_accuracy, DesiredAccuracy::Balanced);

        let clamped = parse_location_params(Some(
            r#"{"timeoutMs":100,"maxAgeMs":999999,"desiredAccuracy":"coarse"}"#,
        ))
        .expect("clamped");
        assert_eq!(clamped.timeout_ms, 1_000);
        assert_eq!(clamped.max_age_ms, 300_000);
        assert_eq!(clamped.desired_accuracy, DesiredAccuracy::Coarse);

        let hi = parse_location_params(Some(r#"{"timeoutMs":120000}"#)).expect("hi");
        assert_eq!(hi.timeout_ms, 30_000);

        assert_eq!(
            LocationError::Disabled("off".to_string()).code(),
            "LOCATION_DISABLED"
        );
        assert_eq!(
            LocationError::Unavailable("no uart".to_string()).code(),
            "LOCATION_UNAVAILABLE"
        );
        assert_eq!(
            LocationError::Timeout("0 sats".to_string()).code(),
            "LOCATION_TIMEOUT"
        );
    }

    #[tokio::test]
    async fn cached_fix_serves_fresh_max_age_ms_without_hardware() {
        let mgr = ExpansionManager::new();
        mgr.cache_fix(GnssFix {
            lat: 51.5074,
            lon: -0.1278,
            accuracy_meters: 4.5,
            altitude_meters: Some(11.0),
            speed_mps: Some(0.0),
            heading_deg: Some(0.0),
            timestamp: "2026-12-29T12:00:00Z".to_string(),
            satellites: 7,
        });

        let payload = mgr
            .get_location(Some(r#"{"maxAgeMs":60000,"desiredAccuracy":"coarse"}"#))
            .await
            .expect("cached fix");
        assert!(!payload.is_precise);
        assert_eq!(payload.source, "gps");
        assert!((payload.lat - 51.50).abs() < 1e-6);
        assert!((payload.lon - (-0.12)).abs() < 1e-6);
    }
}
