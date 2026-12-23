# ClawZero

**ClawZero** (`clawzero`) is an all-Rust [OpenClaw](https://github.com/openclaw/openclaw) companion node daemon and 320×170 Launcher UI for the **M5Stack Cardputer Zero** (Raspberry Pi CM0, `aarch64` Debian, 512 MB LPDDR2 RAM).

It packages as a lean, CardputerZero AppStore-compliant `.deb` providing a persistent non-root OpenClaw Gateway WebSocket v4 node (`device.info`, `device.status`, opt-in `camera.snap`) alongside a fast `embedded-graphics` 320×170 UI for live status, IMX219 QR pairing, hardened LAN mDNS discovery, manual URL entry, and capability toggles.

---

## Highlights

- **Tiny Footprint:** Pure-Rust workspace built with single-threaded Tokio (`current_thread`), `rustls`, `rqrr`, `mdns-sd`, and `embedded-graphics` — live-verified at **~3.9 MB RSS** on the Cardputer Zero (well under the 15 MB combined RSS budget).
- **Zero C/OpenSSL Cross-Compile Traps:** Uses `tokio-tungstenite` + `rustls` (`webpki-roots` + SHA-256 `tlsFingerprint` pinning), `ed25519-dalek`, `rqrr`, `mdns-sd`, and `rpicam-still` / `rpicam-vid` subprocesses rather than `openssl-sys`, `libcamera`, Avahi, or ZBar C FFI.
- **CardputerZero AppStore Compliant:**
  - Dedicated non-root system user (`clawzero:video`, `SupplementaryGroups=i2c input audio render`) created idempotently in `postinst` — no hardcoded `pi` user, no root services.
  - Private `0700` config/state directories (`/etc/clawzero`, `/var/lib/clawzero`) with `0600` config/credential storage and a group-accessible `0660` IPC socket (`/run/clawzero/ipc.sock`) so any interactive Launcher user in `video` can connect immediately.
  - Upgrades (`dpkg -i`) preserve `/etc/clawzero/config.json` and pairing credentials; `dpkg --purge clawzero` cleanly stops/disables the service and removes `/etc/clawzero`, `/run/clawzero`, and `/var/lib/clawzero`.
  - Clean `SIGTERM` handling for APPLaunch foreground lifecycle (long-press `ESC`) without stopping `clawzero-daemon.service`.
- **Cross-Platform Development:** Compiles and passes all unit and integration tests natively on **Windows** and **Linux**, with automated `aarch64-unknown-linux-gnu` `.deb` packaging and release publishing in GitHub Actions via [`CardputerZero/AppBuilder`](https://github.com/CardputerZero/AppBuilder).

---

## Target Hardware

| Subsystem | Cardputer Zero Hardware / Verified Path |
|---|---|
| SoC / OS | Raspberry Pi CM0 (`aarch64` Debian, 512 MB LPDDR2 RAM) |
| Display | ST7789V 320×170 RGB565 LCD (`/dev/fb0`, `root:video` `0660`, `16bpp`, `stride=640`) |
| Keyboard | 46-key matrix keyboard (`tca8418c`, auto-detected via `evdev`, skipping HDMI/IR nodes) |
| Camera | IMX219 8MP (physically mounted 180° rotated) via `/usr/bin/rpicam-still` (`--rotation 180`) & `/usr/bin/rpicam-vid` |
| Battery Gauge | BQ27220YZFR (`/sys/class/power_supply/bq27220-0`) |
| RTC | I2C RTC (`/sys/class/rtc/rtc0`) |
| Hardware Groups | `video`, `audio`, `i2c`, `input`, `render`, `gpio`, `spi` |

---

## Workspace Architecture

```text
clawzero/
├── crates/
│   ├── clawzero-common/   # Config, atomic 0600 credential store, Ed25519 signing,
│   │                      # transport URL policy, openclaw qr parser, WS v4 & IPC types
│   ├── clawzero-daemon/   # Non-root systemd service, WS v4 client/reconnect loop,
│   │                      # Unix socket JSON-lines IPC, telemetry, camera.snap, hardened mDNS
│   └── clawzero-ui/       # 320×170 embedded-graphics UI (`sim` & `device` features),
│                          # live IMX219 QR viewfinder (`rqrr`), & SSH CLI helpers
├── packaging/             # AppBuilder meta.env, build.sh, stage.sh, icon.png (256×256),
│                          # non-root systemd unit, postinst/prerm/postrm
├── docs/SPEC.md           # Authoritative packaging, hardware, and OpenClaw WS v4 spec
├── app-builder.json       # CardputerZero AppStore manifest
├── CHANGELOG.md           # Release history
└── .github/workflows/     # CI check, ARM64 .deb + SHA-256 checksums, v* tag releases
```

---

## Gateway Prerequisites (OpenClaw 2026.12.17+)

OpenClaw's default `linux` node platform allowlist (`PLATFORM_DEFAULTS.linux`) omits `device.info`, `device.status`, and `camera.snap` (which is gated as a dangerous command on all platforms).

On your **OpenClaw Gateway host**, allowlist the ClawZero node commands and restart the Gateway:

```bash
openclaw config set gateway.nodes.commands.allow '["device.status","device.info","camera.snap"]' --strict-json
openclaw gateway restart
```

> **Note:** On OpenClaw `2026.12.17+`, the config key is `gateway.nodes.commands.allow` (not the deprecated `gateway.nodes.allowCommands`).

To generate a pairing QR code / setup code pointing at your Gateway's `wss://` endpoint:

```bash
openclaw qr --url wss://<your-gateway-host>
```

---

## Installation on Cardputer Zero

Download `clawzero_0.1.0-1_arm64.deb` (and optionally verify against `SHA256SUMS.txt`) from GitHub Releases or Actions, copy it to your Cardputer Zero, and install:

```bash
scp clawzero_0.1.0-1_arm64.deb <user>@<device-ip>:/tmp/
ssh <user>@<device-ip> "sudo dpkg -i /tmp/clawzero_0.1.0-1_arm64.deb"
```

Verify the daemon service and IPC socket:

```bash
systemctl status clawzero-daemon.service
ls -la /run/clawzero/ipc.sock
/usr/share/APPLaunch/bin/clawzero-ui --ping
/usr/share/APPLaunch/bin/clawzero-ui --status
```

---

## Pairing, UI Controls & CLI

### Interactive 320×170 UI (APPLaunch)

Launch **ClawZero** from the Cardputer Zero APPLaunch menu.

**No-Fn Cardputer Zero Controls** (on all screens and confirmation dialogs):
- `Z` / `C` (or `Left` / `Right` / `Tab`): Switch tabs (`1:Stat`, `2:Conn`, `3:Caps`)
- `1` / `2` / `3`: Jump directly to Status, Connect, or Capabilities
- `F` / `X` (or `Up` / `Down`): Move selection
- `Enter`: Select / Confirm / Toggle
- `ESC`: Cancel modal or exit UI cleanly (long-press `ESC` in APPLaunch sends `SIGTERM`, exiting `0` without stopping `clawzero-daemon`)

Inside text input modals (**Manual URL Entry**, **Optional mDNS Token**), `F`/`X`/`Z`/`C` type literal characters and `Backspace`/`Enter`/`ESC` edit, submit, or cancel.

**Pairing methods (Screen `2:Conn`):**
1. **Scan QR (`openclaw qr`):** Opens a live, upright monochrome IMX219 viewfinder (`rpicam-vid --rotation 180`), decodes the QR via `rqrr`, immediately releases the camera, and shows a confirmation modal (Gateway URL + TLS pin status) before pairing.
2. **Discover LAN (mDNS):** Browses `_openclaw-gw._tcp.local.` via `mdns-sd`, displays discovered gateways, and requires explicit confirmation showing the resolved IP, port, scheme, and advertised SHA-256 fingerprint before pairing.
3. **Manual URL Entry:** Enter a `wss://` or private-LAN `ws://` URL directly with live transport policy validation.
4. **Disconnect / Unpair:** Disconnect cleanly or forget saved URL and `deviceToken`.

After initiating pairing, approve the device on your Gateway host:

```bash
openclaw devices list
openclaw devices approve <requestId>
```

### SSH CLI Flags

Use `clawzero-ui` CLI flags over SSH (without touching `/dev/fb0`):

```bash
/usr/share/APPLaunch/bin/clawzero-ui --ping
/usr/share/APPLaunch/bin/clawzero-ui --status
/usr/share/APPLaunch/bin/clawzero-ui --discover
/usr/share/APPLaunch/bin/clawzero-ui --pair "<setup-code-or-url>" [--token "<token>"]
/usr/share/APPLaunch/bin/clawzero-ui --set-capability <telemetry|camera> <on|off>
/usr/share/APPLaunch/bin/clawzero-ui --disconnect [--forget]
```

---

## Security Model

- **Non-Root Service:** `clawzero-daemon` runs as `User=clawzero`, `Group=video`, `SupplementaryGroups=i2c input audio render` (~3.9–4 MB RSS).
- **Private Credentials & Zero Secret Logging:** Ed25519 keypair, derived SHA-256 `deviceId`, and post-approval `deviceToken` are persisted atomically (`0600`) inside `0700` directories (`/var/lib/clawzero`, `/etc/clawzero`). Private keys, bootstrap tokens, and device tokens are redacted from `Debug` output and never written to journal logs.
- **Opt-In Capabilities & Camera Orientation:** `camera.snap` is **disabled by default** and omitted from `connect.params.{caps,commands}` until enabled in `3:Caps` or `--set-capability camera on`. Disabled invocations return `CAPABILITY_DISABLED`. `camera_rotation` in `/etc/clawzero/config.json` defaults to `180` (validated to `0` or `180`, overridable via `CLAWZERO_CAMERA_ROTATION`) for upright Cardputer Zero captures.
- **Transport TLS Enforcement:** `wss://` is allowed for all hosts (supporting SHA-256 `tlsFingerprint` pinning); plaintext `ws://` is allowed **only** for loopback, RFC1918 private LAN, link-local/ULA, and `*.local` hosts, and **rejected** for Tailscale (`100.64.0.0/10`, `*.ts.net`) and public hosts.
- **CVE-2026-26327 mDNS Hardening:** LAN discovery routes strictly via resolved SRV + A/AAAA records (never untrusted TXT `lanHost`/`tailnetDns`/`gatewayPort`), never auto-connects without explicit confirmation, and never silently overwrites an existing stored `tls_fingerprint` from an mDNS TXT hint.

---

## Troubleshooting

- **`node command not allowed for platform "linux"`**
  - On OpenClaw `2026.12.17+`, set `gateway.nodes.commands.allow` (not the deprecated `gateway.nodes.allowCommands`):
    ```bash
    openclaw config set gateway.nodes.commands.allow '["device.status","device.info","camera.snap"]' --strict-json
    openclaw gateway restart
    ```
- **`the node does not support "camera.snap"`**
  - Camera access is opt-in and off by default. Enable it in the `3:Caps` UI tab or via `clawzero-ui --set-capability camera on`, then run `openclaw nodes approve` if a pending capability update appears on the Gateway.
- **`unauthorized: device token mismatch`**
  - The daemon halts reconnect retries automatically on a revoked/stale token. Clear local credentials with `clawzero-ui --disconnect --forget`, remove the stale entry on the Gateway with `openclaw devices remove <deviceId>`, and re-pair.
- **LAN mDNS Discovery returns empty (`[]`)**
  - Allow inbound UDP `5353` multicast (`224.0.0.251`) on your host firewall and verify your Wi-Fi AP/mesh is not blocking mDNS multicast.
  - On containerized Linux Gateways with Docker bridges (`docker0`), OpenClaw's bundled `bonjour` plugin may bind to `docker0` instead of `eth0`. Workaround: disable OpenClaw's bundled `bonjour` plugin and advertise `_openclaw-gw._tcp` via `avahi-daemon` with `allow-interfaces=eth0` in `/etc/avahi/avahi-daemon.conf`.
- **QR scanning & SSH tips**
  - The IMX219 is fixed-focus: hold the Cardputer Zero **~25–45 cm** from the QR screen for sharpest focus.
  - Avoid launching the interactive framebuffer UI (`clawzero-ui` with no args) over SSH while APPLaunch is running — use CLI flags (`--status`, `--discover`, `--pair`, `--set-capability`) over SSH and launch the interactive UI from APPLaunch.

---

## Development & Testing

ClawZero compiles and passes all tests natively on Windows and Linux without requiring WSL2 or an ARM64 toolchain locally:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Preview the desktop simulator UI locally:

```bash
cargo run -p clawzero-ui
```

`clawzero-ui` exposes two explicit Cargo features:
- `sim` (default): 3× scaled desktop window (`minifb`, zero SDL2/DLL deps).
- `device`: Linux `/dev/fb0` framebuffer + `evdev` (`tca8418c`) + live `rpicam-vid` QR viewfinder (built automatically by CI for `aarch64-unknown-linux-gnu`).

See [docs/SPEC.md](docs/SPEC.md) for the complete CardputerZero AppBuilder packaging rules, verified hardware paths, and OpenClaw Gateway WS v4 protocol specification.

---

## v0.1.0 Milestone Status

- [x] **CZ-1:** 3-crate Cargo workspace, `app-builder.json`, AppBuilder packaging hooks & ARM64 `.deb` CI
- [x] **CZ-2:** Portable non-root `clawzero:video` systemd service & async JSON-lines Unix socket IPC
- [x] **CZ-3:** Ed25519 device identity, `0600` credential persistence, URL security policy & `openclaw qr` parser
- [x] **CZ-4:** OpenClaw Gateway WS v4 handshake (`connect.challenge` / `hello-ok`), pairing, auto-reconnect & `node.invoke` dispatcher
- [x] **CZ-5:** `device.info` & `device.status` real Linux telemetry (`bq27220`, `/proc`, `statvfs`, `wlan0` RSSI, `rtc0`)
- [x] **CZ-6:** Opt-in `camera.snap` handler (`rpicam-still` stdout capture, size/timeout guards) & token-mismatch hardening
- [x] **CZ-7:** Dual-backend 320×170 `embedded-graphics` UI (desktop `sim` + Linux `/dev/fb0` & `tca8418c` `evdev`)
- [x] **CZ-8 / CZ-8.1:** Decoupled lag-free upright IMX219 QR scanner (`rqrr`), hardened `_openclaw-gw._tcp.local.` mDNS discovery (CVE-2026-26327), `camera_rotation` 180° default & no-Fn `F/X/Z/C` controls
- [x] **CZ-9:** v0.1.0 release packaging, 256×256 APPLaunch icon, upgrade/purge maintainer scripts, SHA-256 release workflow & documentation

---

## License

Licensed under the [MIT License](LICENSE).
