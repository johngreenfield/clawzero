# Changelog

All notable changes to **ClawZero** are documented in this file.

## [0.1.1] - 2026-12-23

CardputerZero AppStore packaging compliance and Store listing polish.

### Changed
- **Store-Compliant Maintainer Scripts (`packaging/`):**
  - Removed `rm -rf` on absolute paths from `packaging/postrm`; systemd now owns `/run/clawzero` cleanup via `RuntimeDirectory=clawzero`, while `purge` removes only `config.json` and `credentials.json` safely without triggering the dev-portal root/home deletion check.
  - Removed `chmod` and manual directory/config creation from `packaging/postinst`; `clawzero-daemon.service` sets `ConfigurationDirectory=clawzero` + `ConfigurationDirectoryMode=0750`, and `clawzero-daemon` atomically initializes `/etc/clawzero/config.json` (`0600`) on first startup if absent.
- **AppStore Manifest & Screenshots:** Updated `app-builder.json` to `0.1.1` with verified unique `share_code` (`CLWZ`), full 7-key `permissions`, localized metadata, and 3 crisp 320×170 PNG screenshots (`docs/screenshots/{status,connect,capabilities}.png`) rendered directly from `clawzero-ui`.

## [0.1.0] - 2026-12-23

Initial v0.1.0 release — an all-Rust OpenClaw Gateway WS v4 companion node daemon and 320×170 Launcher UI for the M5Stack Cardputer Zero, live-verified on physical hardware (~3.9 MB daemon RSS).

### Added
- **Workspace & ARM64 Packaging (`CZ-1`, `CZ-9`):** 3-crate pure-Rust workspace (`clawzero-common`, `clawzero-daemon`, `clawzero-ui`), `app-builder.json` AppStore manifest, 256×256 APPLaunch icon (`packaging/icon.png`), upgrade-safe `postinst`/`prerm`/`postrm` maintainer scripts, and GitHub Actions cross-compile workflow producing `clawzero_0.1.0-1_arm64.deb` + `SHA256SUMS.txt` with automated `v*` tag releases.
- **Non-Root Service & Local IPC (`CZ-2`):** Dedicated `clawzero:video` systemd unit (`SupplementaryGroups=i2c input audio render`, `0700` config/state dirs, `0660` `/run/clawzero/ipc.sock`) and async JSON-lines IPC server/client (Unix socket on Linux, loopback TCP fallback on Windows).
- **Identity, Credentials & Transport Security (`CZ-3`):** Pure-Rust Ed25519 identity (`ed25519-dalek`), SHA-256 `deviceId`, atomic `0600` credential persistence with secret redaction, strict `ws://`/`wss://` URL policy (rejecting plaintext Tailscale/public URLs), and `openclaw qr` setup-code parser.
- **OpenClaw Gateway WS v4 Client (`CZ-4`):** Pure-Rust `tokio-tungstenite` + `rustls` state machine with `connect.challenge` v3 signing, `hello-ok` `deviceToken` persistence, `PAIRING_REQUIRED` backoff, SHA-256 `tlsFingerprint` pinning, `tickIntervalMs` keepalive, automatic reconnect, and revoked/mismatched device-token halt protection.
- **Hardware Telemetry & Opt-In Camera (`CZ-5`, `CZ-6`, `CZ-8.1`):**
  - `device.info` and `device.status` handlers reading BQ27220 battery sysfs, CPU load/thermal, `/proc/meminfo`, root `statvfs`, `wlan0` RSSI, and `rtc0`.
  - Opt-in `camera.snap` via `/usr/bin/rpicam-still` stdout capture (`--rotation 180` default via configurable `camera_rotation`), bounded resolution/quality, and 180 KiB payload cap.
- **320×170 Launcher UI, QR Scanner & LAN mDNS (`CZ-7`, `CZ-8`, `CZ-8.1`):**
  - Shared `embedded-graphics` 3-screen UI (`Status`, `Connect`, `Capabilities`) with desktop `sim` (`minifb`) and Linux `device` (`/dev/fb0` + auto-detected `tca8418c` `evdev` + clean `SIGTERM` exit).
  - Decoupled lag-free upright IMX219 QR viewfinder (`rpicam-vid --rotation 180`, direct zero-alloc RGB565 luma blit, background `rqrr` worker, strict child process cleanup).
  - Hardened `_openclaw-gw._tcp.local.` LAN mDNS discovery (`mdns-sd`) enforcing CVE-2026-26327 (SRV+A routing only, no silent TLS pin overwrites, explicit confirmation modal) and `--discover` CLI flag.
  - Cardputer Zero no-Fn keyboard ergonomics (`Z`/`C` tabs, `F`/`X` move, `1`/`2`/`3` direct tabs) plus SSH CLI helpers (`--ping`, `--status`, `--discover`, `--pair`, `--set-capability`, `--disconnect`).
