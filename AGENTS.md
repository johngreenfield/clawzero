# AGENTS.md — ClawZero

## Project Overview
**ClawZero** (`clawzero`) is an all-Rust OpenClaw companion node and 320×170 Launcher UI for the **M5Stack Cardputer Zero** (Raspberry Pi CM0, `aarch64` Debian, 512 MB LPDDR2 RAM).
- **Repository:** `johngreenfield/clawzero`
- **Target Hardware:** ST7789V 320×170 LCD (`/dev/fb0`), 46-key matrix keyboard (`evdev`), IMX219 8MP camera (`rpicam-still`), BQ27220YZFR battery gauge, ES8389 audio codec, BMI270 IMU.
- **v0.1 Goal:** A lean, CardputerZero AppStore-compliant `.deb` providing a persistent non-root OpenClaw Gateway WS v4 node daemon (`device.info`, `device.status`, opt-in `camera.snap`) plus a 3-screen 320×170 UI (Status, Connect via `openclaw qr` / mDNS / manual URL, Capabilities).

## Workspace Layout
Organize the project as a 3-crate Cargo workspace:
- `crates/clawzero-common` — Shared config schemas, IPC protocol types, error types, and OpenClaw WS v4 frame structs (`serde`).
- `crates/clawzero-daemon` — Persistent background systemd service (`role: "node"`), Ed25519 identity & signing, Gateway WS v4 client, local IPC server, and hardware command handlers.
- `crates/clawzero-ui` — Lightweight 320×170 frontend built with `embedded-graphics`, communicating with the daemon over local IPC.

## Development & Cross-Platform Rules (CRITICAL)
- **Host OS is Windows; Target OS is Linux (`aarch64-unknown-linux-gnu`).**
- All workspace crates MUST compile cleanly on Windows (`cargo check --workspace` and `cargo test --workspace`) so development and unit testing work locally without WSL2.
- Gate Linux-specific implementations (`/dev/fb0`, `evdev`, Unix domain sockets, `/sys/class/power_supply/*`, systemd notify) strictly behind `#[cfg(target_os = "linux")]` with clean mock/stub or desktop-simulator implementations under `#[cfg(not(target_os = "linux"))]`.
- Provide explicit Cargo features on `clawzero-ui`:
  - `sim` — Desktop preview window (320×170 scaled) for local testing on Windows/Linux.
  - `device` — Direct `/dev/fb0` framebuffer + Linux `evdev` input for Cardputer Zero.

## Pure-Rust & Resource Constraints (512 MB RAM Target)
- Keep combined daemon + UI runtime memory under **15 MB RSS**.
- **No C/C++ cross-compile traps on the ARM64 target:**
  - Use `rustls` (never `openssl-sys` or native-tls).
  - Use `tokio-tungstenite` (with `rustls`), `ed25519-dalek`, `mdns-sd`, `rqrr` (QR decoding), and `embedded-graphics`.
  - Shell out to `rpicam-still` with strict timeouts and bounded resolution/JPEG quality rather than linking `libcamera` via C FFI.
  - Never pull in Chromium, WebView, Electron, or heavy GUI toolkits.

## CardputerZero AppStore Compliance (Non-Negotiable)
Before generating packaging or systemd files, fetch and verify against `https://github.com/CardputerZero/AppBuilder` (`docs/APP_BUILDER_JSON.md` and the Rust example under `examples/`).
1. **No Root Services:** The Store rejects any `.deb` whose systemd service runs as root. The `[Service]` section of `clawzero-daemon.service` MUST explicitly pin a non-root `User=` and rely on standard Linux groups (`video`, `i2c`, `input`, `audio`).
2. **Launcher Lifecycle (`SIGTERM`):** APPLaunch terminates foreground apps by sending `SIGTERM` to the app process group on long-press `ESC`. `clawzero-ui` MUST handle `SIGTERM` cleanly (restore/release resources and exit 0) without stopping the independent `clawzero-daemon` systemd service.
3. **Store Metadata:** Maintain a valid `app-builder.json` with package metadata, permission declarations, icon, and 320×170 screenshot paths.

## OpenClaw Protocol & Security Rules
Before writing protocol code (`CZ-3` / `CZ-4`), inspect the authoritative upstream OpenClaw Gateway WS v4 schema (`packages/gateway-protocol/src/schema.ts`) and `connect.challenge` signing specification. Do NOT invent or guess frame fields.
- **Identity:** Persist Ed25519 keypair and post-approval `deviceToken` under `$XDG_CONFIG_HOME/clawzero/` with `0600` permissions (never log private keys or tokens).
- **Transport:** Allow `ws://` ONLY for loopback and RFC1918 private LAN addresses; enforce `wss://` for all remote hosts (e.g., Tailscale / public endpoints).
- **Opt-In Capabilities:** Only advertise `caps` and `commands` in the `connect` frame when the corresponding user toggle is enabled. Return a structured disabled error if an inactive capability is invoked.
- **Payload Guards:** Enforce strict timeouts and cap `node.invoke.result` payload size safely below OpenClaw's 200 KB output limit.

## Hardware Discovery Policy
- Never hardcode unverified `/sys/class/power_supply/` or `/dev/input/event*` paths. Implement auto-detection by device name/capabilities (e.g., matching `bq27220` or battery class properties, scanning `evdev` for keyboard devices) with environment/config overrides.

## Workflow & Engineering Standards
- Work incrementally, one YouTrack issue (`CZ-1` through `CZ-10`) at a time.
- Diagnose root causes from actual compiler output, logs, or upstream specs before modifying code—avoid speculative trial-and-error patches.
- Before marking any task complete:
  1. Run `cargo fmt --check`
  2. Run `cargo clippy --workspace --all-targets`
  3. Run `cargo test --workspace`
- Document any upstream protocol assumptions or hardware path findings in `docs/SPEC.md`.