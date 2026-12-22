#[cfg(any(all(feature = "device", target_os = "linux"), test))]
use clawzero_common::transport::{decode_pairing_setup_code, PairingSetupPayload};
#[cfg(any(all(feature = "device", target_os = "linux"), test))]
use clawzero_common::{DISPLAY_HEIGHT, DISPLAY_WIDTH};
#[cfg(any(all(feature = "device", target_os = "linux"), test))]
use embedded_graphics::{
    mono_font::{ascii::FONT_5X8, MonoTextStyle},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, Rectangle},
    text::{Baseline, Text},
};

#[cfg(any(all(feature = "device", target_os = "linux"), test))]
use crate::surface::Canvas;

#[cfg(all(feature = "device", target_os = "linux"))]
pub const QR_VID_BIN_ENV: &str = "CLAWZERO_QR_VID_BIN";
#[cfg(all(feature = "device", target_os = "linux"))]
pub const DEFAULT_QR_VID_BIN: &str = "/usr/bin/rpicam-vid";

#[cfg(any(all(feature = "device", target_os = "linux"), test))]
pub const QR_FRAME_WIDTH: usize = 640;
#[cfg(any(all(feature = "device", target_os = "linux"), test))]
pub const QR_FRAME_HEIGHT: usize = 360;
#[cfg(any(all(feature = "device", target_os = "linux"), test))]
pub const QR_Y_PLANE_BYTES: usize = QR_FRAME_WIDTH * QR_FRAME_HEIGHT;
#[cfg(all(feature = "device", target_os = "linux"))]
pub const QR_YUV420_FRAME_BYTES: usize = QR_Y_PLANE_BYTES + (QR_Y_PLANE_BYTES / 2);

/// Attempt to detect and decode an `openclaw qr` setup code from a grayscale Y-plane buffer.
///
/// Returns:
/// - `None` if no QR code was detected in the frame
/// - `Some(Ok((raw_code, payload)))` if a valid OpenClaw setup code was decoded
/// - `Some(Err(reason))` if a QR code was decoded but failed OpenClaw validation/expiry/TLS checks
#[cfg(any(all(feature = "device", target_os = "linux"), test))]
pub fn decode_qr_from_luma(
    y_plane: &[u8],
    width: usize,
    height: usize,
) -> Option<Result<(String, PairingSetupPayload), String>> {
    if y_plane.len() < width.saturating_mul(height) || width == 0 || height == 0 {
        return None;
    }

    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| y_plane[y * width + x]);
    let grids = prepared.detect_grids();
    let mut last_err: Option<String> = None;

    for grid in grids {
        if let Ok((_meta, content)) = grid.decode() {
            match decode_pairing_setup_code(&content, None, false) {
                Ok(payload) => return Some(Ok((content, payload))),
                Err(err) => last_err = Some(err.to_string()),
            }
        }
    }

    last_err.map(Err)
}

/// Render a monochrome Y-plane viewfinder directly onto the 320x170 RGB565 `Canvas`
/// with a centered aiming reticle and bottom status bar.
#[cfg(any(all(feature = "device", target_os = "linux"), test))]
pub fn render_viewfinder(
    y_plane: &[u8],
    src_w: usize,
    src_h: usize,
    canvas: &mut Canvas,
    status_msg: Option<&str>,
) {
    let footer_h = 14usize;
    let view_w = DISPLAY_WIDTH as usize;
    let view_h = (DISPLAY_HEIGHT as usize).saturating_sub(footer_h);

    if y_plane.len() >= src_w * src_h && src_w > 0 && src_h > 0 {
        let mut pixels = Vec::with_capacity(view_w * view_h);
        for dy in 0..view_h {
            let sy = (dy * src_h) / view_h;
            let row_off = sy * src_w;
            for dx in 0..view_w {
                let sx = (dx * src_w) / view_w;
                let luma = y_plane[row_off + sx];
                let r5 = luma >> 3;
                let g6 = luma >> 2;
                let b5 = luma >> 3;
                pixels.push(Pixel(
                    Point::new(dx as i32, dy as i32),
                    Rgb565::new(r5, g6, b5),
                ));
            }
        }
        let _ = canvas.draw_iter(pixels);
    } else {
        canvas.clear_rgb565(Rgb565::BLACK);
    }

    // Centered cyan aiming reticle (corner brackets)
    let reticle_col = Rgb565::new(4, 58, 30);
    let stroke = PrimitiveStyle::with_stroke(reticle_col, 2);
    let rx0 = 100;
    let ry0 = 18;
    let rx1 = 220;
    let ry1 = 138;
    let arm = 18;

    let corners = [
        ((rx0, ry0), (rx0 + arm, ry0)),
        ((rx0, ry0), (rx0, ry0 + arm)),
        ((rx1, ry0), (rx1 - arm, ry0)),
        ((rx1, ry0), (rx1, ry0 + arm)),
        ((rx0, ry1), (rx0 + arm, ry1)),
        ((rx0, ry1), (rx0, ry1 - arm)),
        ((rx1, ry1), (rx1 - arm, ry1)),
        ((rx1, ry1), (rx1, ry1 - arm)),
    ];
    for ((x0, y0), (x1, y1)) in corners {
        let _ = Line::new(Point::new(x0, y0), Point::new(x1, y1))
            .into_styled(stroke)
            .draw(canvas);
    }

    // Bottom status bar
    let footer_y = view_h as i32;
    let _ = Rectangle::new(
        Point::new(0, footer_y),
        Size::new(DISPLAY_WIDTH, footer_h as u32),
    )
    .into_styled(PrimitiveStyle::with_fill(Rgb565::new(2, 5, 8)))
    .draw(canvas);

    let msg = status_msg.unwrap_or("Scanning QR...  ESC:Cancel");
    let text_style = MonoTextStyle::new(&FONT_5X8, Rgb565::WHITE);
    let _ = Text::with_baseline(msg, Point::new(6, footer_y + 3), text_style, Baseline::Top)
        .draw(canvas);
}

#[cfg(test)]
mod tests {
    use super::*;
    use clawzero_common::transport::encode_pairing_setup_code;
    use qrcode::{Color, QrCode};

    /// Render a QR string onto a synthetic 640x360 grayscale Y-plane buffer with quiet zone.
    fn render_synthetic_qr_luma(data: &str) -> Vec<u8> {
        let code = QrCode::new(data.as_bytes()).expect("generate QR");
        let qr_w = code.width();
        let quiet = 4usize;
        let total_mods = qr_w + quiet * 2;
        let scale = (QR_FRAME_HEIGHT / total_mods).max(2);
        let img_size = total_mods * scale;
        let off_x = (QR_FRAME_WIDTH.saturating_sub(img_size)) / 2;
        let off_y = (QR_FRAME_HEIGHT.saturating_sub(img_size)) / 2;

        let mut y_plane = vec![245u8; QR_Y_PLANE_BYTES];
        for my in 0..qr_w {
            for mx in 0..qr_w {
                if code[(mx, my)] == Color::Dark {
                    let px0 = off_x + (mx + quiet) * scale;
                    let py0 = off_y + (my + quiet) * scale;
                    for dy in 0..scale {
                        let row = (py0 + dy) * QR_FRAME_WIDTH;
                        for dx in 0..scale {
                            y_plane[row + px0 + dx] = 15u8;
                        }
                    }
                }
            }
        }
        y_plane
    }

    #[test]
    fn synthetic_qr_round_trips_valid_openclaw_setup_code() {
        let payload = PairingSetupPayload {
            url: "wss://gateway.example.ts.net".to_string(),
            urls: None,
            bootstrap_token: "boot-qr-token-123".to_string(),
            expires_at_ms: Some(4_000_000_000_000),
            tls_fingerprint: Some(
                "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899".to_string(),
            ),
        };
        let encoded = format!(
            "oc-pair://{}",
            encode_pairing_setup_code(&payload).expect("encode")
        );
        let luma = render_synthetic_qr_luma(&encoded);

        let decoded = decode_qr_from_luma(&luma, QR_FRAME_WIDTH, QR_FRAME_HEIGHT)
            .expect("QR should be detected")
            .expect("OpenClaw setup code should validate");
        assert_eq!(decoded.1.url, "wss://gateway.example.ts.net");
        assert_eq!(decoded.1.bootstrap_token, "boot-qr-token-123");
        assert_eq!(decoded.1.tls_fingerprint, payload.tls_fingerprint);

        // Verify viewfinder rendering produces non-zero pixels without panic.
        let mut canvas = Canvas::new();
        render_viewfinder(&luma, QR_FRAME_WIDTH, QR_FRAME_HEIGHT, &mut canvas, None);
        assert!(canvas.non_zero_pixels() > 1000);
    }

    #[test]
    fn synthetic_qr_rejects_expired_and_insecure_tailscale_ws_payloads() {
        let expired = PairingSetupPayload {
            url: "wss://gateway.example.ts.net".to_string(),
            urls: None,
            bootstrap_token: "boot-old".to_string(),
            expires_at_ms: Some(1_000),
            tls_fingerprint: None,
        };
        let expired_code = encode_pairing_setup_code(&expired).expect("encode expired");
        let luma_exp = render_synthetic_qr_luma(&expired_code);
        assert!(matches!(
            decode_qr_from_luma(&luma_exp, QR_FRAME_WIDTH, QR_FRAME_HEIGHT),
            Some(Err(_))
        ));

        let insecure_ts = PairingSetupPayload {
            url: "ws://mac.tail1234.ts.net:18789".to_string(),
            urls: None,
            bootstrap_token: "boot-bad".to_string(),
            expires_at_ms: None,
            tls_fingerprint: None,
        };
        let bad_code = encode_pairing_setup_code(&insecure_ts).expect("encode bad");
        let luma_bad = render_synthetic_qr_luma(&bad_code);
        assert!(matches!(
            decode_qr_from_luma(&luma_bad, QR_FRAME_WIDTH, QR_FRAME_HEIGHT),
            Some(Err(_))
        ));
    }
}
