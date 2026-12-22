use clawzero_common::ipc::{Capability, IpcResponse};
use clawzero_common::ipc_client::IpcClient;
use clawzero_common::{DISPLAY_HEIGHT, DISPLAY_WIDTH};
use embedded_graphics::{
    mono_font::{ascii::FONT_6X10, MonoTextStyle},
    pixelcolor::{raw::RawU16, Rgb565},
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::{Baseline, Text},
};

/// In-memory 320x170 RGB565 surface used for rendering and cross-platform testing.
struct MemorySurface {
    width: u32,
    height: u32,
    pixels: Vec<u16>,
}

impl MemorySurface {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; (width * height) as usize],
        }
    }

    fn non_zero_pixels(&self) -> usize {
        self.pixels.iter().filter(|&&px| px != 0).count()
    }
}

impl OriginDimensions for MemorySurface {
    fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }
}

impl DrawTarget for MemorySurface {
    type Color = Rgb565;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if point.x >= 0
                && point.y >= 0
                && (point.x as u32) < self.width
                && (point.y as u32) < self.height
            {
                let idx = (point.y as u32 * self.width + point.x as u32) as usize;
                self.pixels[idx] = RawU16::from(color).into_inner();
            }
        }
        Ok(())
    }
}

/// Render the v0.1 ClawZero placeholder frame onto any `Rgb565` `DrawTarget`.
fn render_splash<D>(target: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    Rectangle::new(Point::zero(), Size::new(DISPLAY_WIDTH, DISPLAY_HEIGHT))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(2, 4, 8)))
        .draw(target)?;

    let text_style = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);
    Text::with_baseline(
        "ClawZero v0.1",
        Point::new(16, 16),
        text_style,
        Baseline::Top,
    )
    .draw(target)?;
    Ok(())
}

#[cfg(all(feature = "device", target_os = "linux"))]
fn backend_name() -> &'static str {
    "linux-device-fb0"
}

#[cfg(not(all(feature = "device", target_os = "linux")))]
fn backend_name() -> &'static str {
    "simulator"
}

fn looks_like_ws_url(input: &str) -> bool {
    let lower = input.trim().to_ascii_lowercase();
    lower.starts_with("ws://") || lower.starts_with("wss://")
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(flag) = args.get(1).map(String::as_str) {
        let client = IpcClient::from_env();
        match flag {
            "--ping" => match client.ping().await {
                Ok(()) => {
                    println!("pong ({})", client.endpoint());
                    return;
                }
                Err(err) => {
                    eprintln!("IPC ping failed: {err}");
                    std::process::exit(1);
                }
            },
            "--status" => match client.status().await {
                Ok(status) => {
                    let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                    println!("{pretty}");
                    return;
                }
                Err(err) => {
                    eprintln!("IPC status failed: {err}");
                    std::process::exit(1);
                }
            },
            "--pair" => {
                let Some(target) = args.get(2) else {
                    eprintln!("Usage: clawzero-ui --pair <setup-code-or-url> [--token <token>]");
                    std::process::exit(2);
                };
                let token = args
                    .windows(2)
                    .find(|w| w[0] == "--token")
                    .map(|w| w[1].clone());

                let (setup_code, gateway_url) = if looks_like_ws_url(target) {
                    (None, Some(target.clone()))
                } else {
                    (Some(target.clone()), None)
                };

                match client.start_pairing(setup_code, gateway_url, token).await {
                    Ok(IpcResponse::Ok { message }) => {
                        println!(
                            "{}",
                            message.unwrap_or_else(|| "pairing started".to_string())
                        );
                        return;
                    }
                    Ok(IpcResponse::Error { code, message }) => {
                        eprintln!("Pairing error ({code}): {message}");
                        std::process::exit(1);
                    }
                    Ok(other) => {
                        eprintln!("Unexpected response: {other:?}");
                        std::process::exit(1);
                    }
                    Err(err) => {
                        eprintln!("IPC pairing request failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--set-capability" => {
                let (Some(cap_arg), Some(val_arg)) = (args.get(2), args.get(3)) else {
                    eprintln!("Usage: clawzero-ui --set-capability <telemetry|camera> <on|off>");
                    std::process::exit(2);
                };
                let capability = match cap_arg.to_ascii_lowercase().as_str() {
                    "telemetry" => Capability::Telemetry,
                    "camera" => Capability::Camera,
                    other => {
                        eprintln!(
                            "Unknown capability '{other}' (expected 'telemetry' or 'camera')"
                        );
                        std::process::exit(2);
                    }
                };
                let enabled = match val_arg.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "enable" => true,
                    "off" | "false" | "0" | "disable" => false,
                    other => {
                        eprintln!("Invalid state '{other}' (expected 'on' or 'off')");
                        std::process::exit(2);
                    }
                };
                match client.set_capability(capability, enabled).await {
                    Ok(status) => {
                        let pretty = serde_json::to_string_pretty(&status).unwrap_or_default();
                        println!("{pretty}");
                        return;
                    }
                    Err(err) => {
                        eprintln!("IPC set_capability failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            "--disconnect" => {
                let forget = args.iter().any(|a| a == "--forget");
                match client.disconnect(forget).await {
                    Ok(IpcResponse::Ok { message }) => {
                        println!("{}", message.unwrap_or_else(|| "disconnected".to_string()));
                        return;
                    }
                    Ok(IpcResponse::Error { code, message }) => {
                        eprintln!("Disconnect error ({code}): {message}");
                        std::process::exit(1);
                    }
                    Ok(other) => {
                        eprintln!("Unexpected response: {other:?}");
                        std::process::exit(1);
                    }
                    Err(err) => {
                        eprintln!("IPC disconnect request failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            _ => {}
        }
    }

    let mut surface = MemorySurface::new(DISPLAY_WIDTH, DISPLAY_HEIGHT);
    let _ = render_splash(&mut surface);
    println!(
        "clawzero-ui v{} ({}) rendered {}x{} frame ({} lit pixels)",
        env!("CARGO_PKG_VERSION"),
        backend_name(),
        DISPLAY_WIDTH,
        DISPLAY_HEIGHT,
        surface.non_zero_pixels()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_renders_into_320x170_surface() {
        let mut surface = MemorySurface::new(DISPLAY_WIDTH, DISPLAY_HEIGHT);
        render_splash(&mut surface).expect("render splash");
        assert_eq!(surface.size(), Size::new(320, 170));
        assert!(surface.non_zero_pixels() > 0);
    }
}
