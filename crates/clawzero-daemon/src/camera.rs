use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use clawzero_common::config::{
    CameraResolution, DEFAULT_CAMERA_QUALITY, DEFAULT_CAMERA_ROTATION as COMMON_CAMERA_ROTATION,
};
use serde::{Deserialize, Serialize};

/// Environment variable overriding the camera CLI binary (`/usr/bin/rpicam-still` by default).
/// Set to `"mock"` in tests to return a deterministic valid JPEG without physical camera hardware.
pub const CAMERA_BIN_ENV: &str = "CLAWZERO_CAMERA_BIN";

/// Environment variable overriding `rpicam-still` rotation (`0` or `180`).
pub const CAMERA_ROTATION_ENV: &str = "CLAWZERO_CAMERA_ROTATION";

/// Default Raspberry Pi / Cardputer Zero camera capture CLI.
pub const DEFAULT_CAMERA_BIN: &str = "/usr/bin/rpicam-still";

/// Default IMX219 rotation on the Cardputer Zero (sensor is physically mounted 180° rotated).
pub const DEFAULT_CAMERA_ROTATION: u16 = COMMON_CAMERA_ROTATION;

/// Default JPEG quality (1..=100 scale).
pub const DEFAULT_JPEG_QUALITY: u8 = DEFAULT_CAMERA_QUALITY;

/// Maximum raw JPEG size before base64 encoding (~176 KiB encoded, safely under 180 KiB / 200 KiB limit).
pub const MAX_RAW_JPEG_BYTES: usize = 132 * 1024;

/// Persisted default settings used by `camera.snap` when per-call overrides are omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraSnapDefaults {
    pub resolution: CameraResolution,
    pub quality: u8,
    pub rotation: u16,
}

impl Default for CameraSnapDefaults {
    fn default() -> Self {
        Self {
            resolution: CameraResolution::default(),
            quality: DEFAULT_JPEG_QUALITY,
            rotation: DEFAULT_CAMERA_ROTATION,
        }
    }
}

/// Incoming `camera.snap` request parameters (`paramsJSON`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSnapParams {
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub quality: Option<f64>,
    #[serde(default)]
    pub delay_ms: Option<u64>,
    #[serde(default)]
    pub facing: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
}

/// Resolved, bounded capture settings passed to `rpicam-still`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedSnapOptions {
    pub width: u32,
    pub height: u32,
    pub quality: u8,
    pub delay_ms: u64,
}

impl CameraSnapParams {
    /// Parse optional `paramsJSON` with default persisted settings.
    pub fn parse_and_resolve(
        params_json: Option<&str>,
    ) -> Result<ResolvedSnapOptions, CameraError> {
        Self::parse_and_resolve_with_defaults(params_json, CameraSnapDefaults::default())
    }

    /// Parse optional `paramsJSON`, falling back to `defaults` and strictly clamping
    /// to safe 512 MB CM0 bounds (`160x120 ..= 1920x1080`, quality `10..=95`, delay `0..=5000`).
    pub fn parse_and_resolve_with_defaults(
        params_json: Option<&str>,
        defaults: CameraSnapDefaults,
    ) -> Result<ResolvedSnapOptions, CameraError> {
        let parsed: Self = match params_json {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw).map_err(|e| {
                CameraError::InvalidParams(format!("invalid camera.snap paramsJSON: {e}"))
            })?,
            _ => Self::default(),
        };

        if let Some(ref fmt) = parsed.format {
            let lower = fmt.trim().to_ascii_lowercase();
            if !lower.is_empty() && lower != "jpg" && lower != "jpeg" {
                return Err(CameraError::InvalidParams(format!(
                    "unsupported camera.snap format '{fmt}'; only 'jpg' is supported"
                )));
            }
        }

        let (base_w, base_h) = defaults.resolution.dimensions();
        let (width, height) = if let Some(req_max_w) = parsed.max_width {
            let mut w = (req_max_w.clamp(160, 1920) / 2) * 2;
            let mut h = ((((u64::from(w) * u64::from(base_h)) / u64::from(base_w)) as u32) / 2) * 2;
            if h > 1080 {
                h = 1080;
                w = ((((1080u64 * u64::from(base_w)) / u64::from(base_h)) as u32).clamp(160, 1920)
                    / 2)
                    * 2;
            }
            if h < 120 {
                h = 120;
            }
            (w, h)
        } else {
            (base_w, base_h)
        };

        let quality = match parsed.quality {
            Some(q) if q.is_finite() && q > 0.0 && q <= 1.0 => {
                (q * 100.0).round().clamp(10.0, 95.0) as u8
            }
            Some(q) if q.is_finite() && q > 1.0 => q.round().clamp(10.0, 95.0) as u8,
            _ => defaults.quality.clamp(10, 95),
        };

        let delay_ms = parsed.delay_ms.unwrap_or(0).min(5_000);

        Ok(ResolvedSnapOptions {
            width,
            height,
            quality,
            delay_ms,
        })
    }
}

/// Single camera descriptor returned in `camera.list` (`devices` array).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraDeviceInfo {
    pub id: String,
    pub name: String,
    pub position: String,
    pub device_type: String,
}

/// Outgoing `camera.list` response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraListPayload {
    pub devices: Vec<CameraDeviceInfo>,
}

fn cardputer_imx219_device() -> CameraDeviceInfo {
    CameraDeviceInfo {
        id: "imx219-0".to_string(),
        name: "IMX219 (Cardputer Zero)".to_string(),
        position: "back".to_string(),
        device_type: "wideAngle".to_string(),
    }
}

/// Outgoing `camera.snap` response payload (`src/cli/nodes-camera.ts` `parseCameraSnapPayload`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSnapPayload {
    pub format: String,
    pub base64: String,
    pub width: u32,
    pub height: u32,
}

/// Structured camera capture error mapped into `node.invoke.result.error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraError {
    InvalidParams(String),
    PayloadTooLarge(String),
    Timeout(String),
    Unavailable(String),
}

impl CameraError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidParams(_) => "INVALID_PARAMS",
            Self::PayloadTooLarge(_) => "PAYLOAD_TOO_LARGE",
            Self::Timeout(_) => "TIMEOUT",
            Self::Unavailable(_) => "UNAVAILABLE",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::InvalidParams(m)
            | Self::PayloadTooLarge(m)
            | Self::Timeout(m)
            | Self::Unavailable(m) => m,
        }
    }
}

/// Minimal valid 1x1 baseline JPEG (SOI + APP0 + DQT + SOF0[1x1] + DHT + SOS + EOI).
const MOCK_JPEG_1X1: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x01, 0x00, 0x48,
    0x00, 0x48, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x03, 0x02, 0x02, 0x03, 0x02, 0x02, 0x03,
    0x03, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x05, 0x08, 0x05, 0x05, 0x04, 0x04, 0x05, 0x0A, 0x07,
    0x07, 0x06, 0x08, 0x0C, 0x0A, 0x0C, 0x0C, 0x0B, 0x0A, 0x0B, 0x0B, 0x0D, 0x0E, 0x12, 0x10, 0x0D,
    0x0E, 0x11, 0x0E, 0x0B, 0x0B, 0x10, 0x16, 0x10, 0x11, 0x13, 0x14, 0x15, 0x15, 0x15, 0x0C, 0x0F,
    0x17, 0x18, 0x16, 0x14, 0x18, 0x12, 0x14, 0x15, 0x14, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01,
    0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0xFF, 0xC4, 0x00, 0x14,
    0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xD2, 0xCF, 0x20, 0xFF,
    0xD9,
];

/// Extract `(width, height)` from a JPEG byte stream's SOF0/SOF1/SOF2 marker.
pub fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;

        // Standalone markers with no payload length.
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if i + 1 >= bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        // SOF0 (0xC0), SOF1 (0xC1), SOF2 (0xC2)
        if matches!(marker, 0xC0..=0xC2) && seg_len >= 7 {
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            if width > 0 && height > 0 {
                return Some((width, height));
            }
        }
        i += seg_len;
    }
    None
}

/// Resolve and validate `rpicam-still` rotation (`0` or `180`).
///
/// Precedence: `CLAWZERO_CAMERA_ROTATION` env override -> `config.json` `camera_rotation` -> `180`.
pub fn resolve_camera_rotation(
    config_rotation: Option<u16>,
    env_override: Option<&str>,
) -> Result<u16, CameraError> {
    let raw = if let Some(env_str) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        env_str.parse::<u16>().map_err(|_| {
            CameraError::InvalidParams(format!(
                "invalid {CAMERA_ROTATION_ENV}='{env_str}'; expected 0 or 180"
            ))
        })?
    } else if let Some(cfg_val) = config_rotation {
        cfg_val
    } else {
        DEFAULT_CAMERA_ROTATION
    };

    match raw {
        0 | 180 => Ok(raw),
        other => Err(CameraError::InvalidParams(format!(
            "unsupported camera_rotation {other}; expected 0 or 180"
        ))),
    }
}

/// Build the exact CLI argument list for `rpicam-still` stdout JPEG capture.
pub fn build_rpicam_still_args(opts: ResolvedSnapOptions, rotation: u16) -> Vec<String> {
    let mut args = vec![
        "--nopreview".to_string(),
        "--rotation".to_string(),
        rotation.to_string(),
        "--width".to_string(),
        opts.width.to_string(),
        "--height".to_string(),
        opts.height.to_string(),
        "--quality".to_string(),
        opts.quality.to_string(),
    ];

    if opts.delay_ms == 0 {
        args.push("--immediate".to_string());
    } else {
        args.push("--timeout".to_string());
        args.push(opts.delay_ms.to_string());
    }

    // Write JPEG directly to stdout (avoids SD card writes).
    args.push("-o".to_string());
    args.push("-".to_string());
    args
}

/// Capture a JPEG snapshot using `rpicam-still` on Linux (or deterministic mock on non-Linux / test override).
pub async fn capture_camera_snap(
    params_json: Option<&str>,
    capture_timeout: Duration,
    bin_override: Option<&str>,
    defaults: CameraSnapDefaults,
) -> Result<CameraSnapPayload, CameraError> {
    let opts = CameraSnapParams::parse_and_resolve_with_defaults(params_json, defaults)?;
    let env_rot = std::env::var(CAMERA_ROTATION_ENV).ok();
    let rotation = resolve_camera_rotation(Some(defaults.rotation), env_rot.as_deref())?;
    let effective_timeout = capture_timeout
        .max(Duration::from_millis(opts.delay_ms.saturating_add(5_000)))
        .min(Duration::from_secs(15));
    let raw_jpeg = capture_raw_jpeg(opts, rotation, effective_timeout, bin_override).await?;

    if raw_jpeg.len() < 4 || raw_jpeg[0] != 0xFF || raw_jpeg[1] != 0xD8 {
        return Err(CameraError::Unavailable(
            "camera output was not a valid JPEG image".to_string(),
        ));
    }

    if raw_jpeg.len() > MAX_RAW_JPEG_BYTES {
        return Err(CameraError::PayloadTooLarge(format!(
            "captured JPEG is {} bytes (max {} bytes); reduce maxWidth or quality",
            raw_jpeg.len(),
            MAX_RAW_JPEG_BYTES
        )));
    }

    let (width, height) = parse_jpeg_dimensions(&raw_jpeg).unwrap_or((opts.width, opts.height));
    let base64 = STANDARD.encode(&raw_jpeg);

    Ok(CameraSnapPayload {
        format: "jpg".to_string(),
        base64,
        width,
        height,
    })
}

/// Enumerate available cameras in OpenClaw `camera.list` format with a short timeout and zero leaked children.
pub async fn list_cameras(list_timeout: Duration, bin_override: Option<&str>) -> CameraListPayload {
    #[cfg(target_os = "linux")]
    {
        use std::process::Stdio;
        use tokio::process::Command;
        use tokio::time::timeout;

        let bin = bin_override
            .map(ToString::to_string)
            .or_else(|| {
                std::env::var(CAMERA_BIN_ENV)
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| DEFAULT_CAMERA_BIN.to_string());

        if bin.eq_ignore_ascii_case("mock") {
            return CameraListPayload {
                devices: vec![cardputer_imx219_device()],
            };
        }

        let mut cmd = Command::new(&bin);
        cmd.arg("--list-cameras")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let Ok(Ok(output)) = timeout(list_timeout, cmd.output()).await else {
            return CameraListPayload {
                devices: Vec::new(),
            };
        };

        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let lower = combined.to_ascii_lowercase();
        let has_camera = output.status.success()
            && !lower.contains("no cameras available")
            && (lower.contains("imx219")
                || lower.contains("available cameras")
                || combined.lines().any(|l| l.trim_start().starts_with("0 :")));

        CameraListPayload {
            devices: if has_camera {
                vec![cardputer_imx219_device()]
            } else {
                Vec::new()
            },
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (list_timeout, bin_override);
        CameraListPayload {
            devices: vec![cardputer_imx219_device()],
        }
    }
}

#[cfg(target_os = "linux")]
async fn capture_raw_jpeg(
    opts: ResolvedSnapOptions,
    rotation: u16,
    capture_timeout: Duration,
    bin_override: Option<&str>,
) -> Result<Vec<u8>, CameraError> {
    use std::process::Stdio;
    use tokio::process::Command;
    use tokio::time::timeout;

    let bin = bin_override
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var(CAMERA_BIN_ENV)
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_CAMERA_BIN.to_string());

    if bin.eq_ignore_ascii_case("mock") {
        return Ok(MOCK_JPEG_1X1.to_vec());
    }

    let mut cmd = Command::new(&bin);
    cmd.args(build_rpicam_still_args(opts, rotation))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = timeout(capture_timeout, cmd.output())
        .await
        .map_err(|_| {
            CameraError::Timeout(format!(
                "camera capture timed out after {} ms",
                capture_timeout.as_millis()
            ))
        })?
        .map_err(|err| CameraError::Unavailable(format!("failed to execute '{bin}': {err}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("non-zero exit status")
            .trim();
        return Err(CameraError::Unavailable(format!(
            "camera command failed ({}): {detail}",
            output.status
        )));
    }

    Ok(output.stdout)
}

#[cfg(not(target_os = "linux"))]
async fn capture_raw_jpeg(
    _opts: ResolvedSnapOptions,
    _rotation: u16,
    _capture_timeout: Duration,
    _bin_override: Option<&str>,
) -> Result<Vec<u8>, CameraError> {
    Ok(MOCK_JPEG_1X1.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_snap_params_with_both_quality_scales_and_clamping() {
        let defaults = CameraSnapParams::parse_and_resolve(None).expect("defaults");
        assert_eq!(defaults.width, 1280);
        assert_eq!(defaults.height, 720);
        assert_eq!(defaults.quality, 75);
        assert_eq!(defaults.delay_ms, 0);

        let vga_defaults = CameraSnapDefaults {
            resolution: CameraResolution::Vga640x480,
            quality: 60,
            rotation: 180,
        };
        let from_vga =
            CameraSnapParams::parse_and_resolve_with_defaults(None, vga_defaults).expect("vga");
        assert_eq!(from_vga.width, 640);
        assert_eq!(from_vga.height, 480);
        assert_eq!(from_vga.quality, 60);

        let float_q = CameraSnapParams::parse_and_resolve_with_defaults(
            Some(r#"{"maxWidth":800,"quality":0.6,"delayMs":250}"#),
            vga_defaults,
        )
        .expect("float quality");
        assert_eq!(float_q.width, 800);
        assert_eq!(float_q.height, 600);
        assert_eq!(float_q.quality, 60);
        assert_eq!(float_q.delay_ms, 250);

        // Clamp high maxWidth / quality / delayMs safely to 1920x1080, 95, 5000ms
        let clamped_hi = CameraSnapParams::parse_and_resolve(Some(
            r#"{"maxWidth":4000,"quality":120,"delayMs":20000}"#,
        ))
        .expect("clamped hi");
        assert_eq!(clamped_hi.width, 1920);
        assert_eq!(clamped_hi.height, 1080);
        assert_eq!(clamped_hi.quality, 95);
        assert_eq!(clamped_hi.delay_ms, 5_000);

        // Clamp low maxWidth / quality safely to 160x120+, 10
        let clamped_lo =
            CameraSnapParams::parse_and_resolve(Some(r#"{"maxWidth":50,"quality":0.01}"#))
                .expect("clamped lo");
        assert_eq!(clamped_lo.width, 160);
        assert!(clamped_lo.height >= 120);
        assert_eq!(clamped_lo.quality, 10);

        assert!(CameraSnapParams::parse_and_resolve(Some(r#"{"format":"png"}"#)).is_err());
    }

    #[test]
    fn parses_mock_jpeg_dimensions() {
        assert_eq!(parse_jpeg_dimensions(MOCK_JPEG_1X1), Some((1, 1)));
    }

    #[tokio::test]
    async fn capture_camera_snap_returns_valid_base64_jpeg_payload() {
        let payload = capture_camera_snap(
            None,
            Duration::from_secs(5),
            Some("mock"),
            CameraSnapDefaults::default(),
        )
        .await
        .expect("mock capture");
        assert_eq!(payload.format, "jpg");
        assert_eq!(payload.width, 1);
        assert_eq!(payload.height, 1);
        let decoded = STANDARD.decode(&payload.base64).expect("valid base64");
        assert_eq!(&decoded[..2], &[0xFF, 0xD8]);
        assert_eq!(&decoded[decoded.len() - 2..], &[0xFF, 0xD9]);
    }

    #[tokio::test]
    async fn camera_list_reports_imx219_device_shape() {
        let payload = list_cameras(Duration::from_secs(2), Some("mock")).await;
        assert_eq!(payload.devices.len(), 1);
        assert_eq!(payload.devices[0].id, "imx219-0");
        assert_eq!(payload.devices[0].name, "IMX219 (Cardputer Zero)");
        assert_eq!(payload.devices[0].position, "back");
        assert_eq!(payload.devices[0].device_type, "wideAngle");
    }

    #[test]
    fn resolves_camera_rotation_and_builds_rpicam_still_args() {
        assert_eq!(resolve_camera_rotation(None, None), Ok(180));
        assert_eq!(resolve_camera_rotation(Some(0), None), Ok(0));
        assert_eq!(resolve_camera_rotation(Some(180), None), Ok(180));
        assert_eq!(resolve_camera_rotation(Some(180), Some("0")), Ok(0));
        assert_eq!(resolve_camera_rotation(Some(0), Some("180")), Ok(180));
        assert!(resolve_camera_rotation(Some(90), None).is_err());
        assert!(resolve_camera_rotation(None, Some("270")).is_err());

        let opts = CameraSnapParams::parse_and_resolve(None).expect("default opts");
        let args_180 = build_rpicam_still_args(opts, 180);
        assert!(args_180.windows(2).any(|w| w == ["--rotation", "180"]));
        assert!(args_180.contains(&"--immediate".to_string()));
        assert!(args_180.windows(2).any(|w| w == ["-o", "-"]));

        let args_0 = build_rpicam_still_args(opts, 0);
        assert!(args_0.windows(2).any(|w| w == ["--rotation", "0"]));
    }
}
