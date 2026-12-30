# ClawZero

**ClawZero** (`clawzero`) is an all-Rust [OpenClaw](https://github.com/openclaw/openclaw) companion node daemon and 4-tab 320×170 Launcher UI for the **M5Stack Cardputer Zero** (Raspberry Pi CM0, `aarch64` Debian, 512 MB LPDDR2 RAM).

It packages as a lean, CardputerZero AppStore-compliant `.deb` providing a persistent non-root OpenClaw Gateway WebSocket v4 node (`device.info`, `device.status`, `system.notify`, plus opt-in `camera.snap`, `camera.list`, `audio.record`, `audio.play`, and `location.get`) alongside a fast `embedded-graphics` 320×170 UI for live status, IMX219 QR pairing, hardened LAN mDNS discovery, manual URL entry, scrollable capability controls, and incoming notifications.

| 1:Stat | 2:Conn | 3:Caps | 4:Msgs |
|---|---|---|---|
| ![Status](docs/screenshots/status.png) | ![Connect](docs/screenshots/connect.png) | ![Capabilities](docs/screenshots/capabilities.png) | ![Messages](docs/screenshots/messages.png) |

---

## Highlights

- **Tiny Footprint:** Pure-Rust workspace built with single-threaded Tokio (`current_thread`), `rustls`, `rqrr`, `mdns-sd`, and `embedded-graphics` — live-verified at **~4 MB RSS** on the Cardputer Zero (well under the 15 MB combined RSS budget).
- **Zero C/OpenSSL Cross-Compile Traps:** Uses `tokio-tungstenite` + `rustls` (`webpki-roots` + SHA-256 `tlsFingerprint` pinning), `ed25519-dalek`, `rqrr`, `mdns-sd`, pure-Rust RIFF/WAVE + PCM tone synthesis + NMEA 0183 parsing, and `rpicam-still` / `rpicam-vid` / `arecord` / `aplay` subprocesses rather than `openssl-sys`, `libcamera`, Avahi, or ZBar C FFI.
- **CardputerZero AppStore Compliant:**
  - Dedicated non-root system user (`clawzero:video`, `SupplementaryGroups=i2c input audio render gpio dialout`) created idempotently in `postinst` — no hardcoded `pi` user, no root services, zero `chmod` in `postinst`, zero `rm -rf` in `postrm`.
  - Systemd-managed `ConfigurationDirectory=clawzero` (`0750`), `StateDirectory=clawzero` (`0700`), and `RuntimeDirectory=clawzero` (`0750`) with `0600` config/credential storage and a group-accessible `0660` IPC socket (`/run/clawzero/ipc.sock`) so any interactive Launcher user in `video` can connect immediately.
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
| Audio | ES8389 codec via direct ALSA (`plughw:CARD=ES8389Audio,DEV=0`, 16 kHz `S16_LE` mono, 10 s busy-retry for PipeWire idle-suspend) |
| Expansion Cap (Optional) | Cap LoRa-1262 (ATGM336H-6N GNSS on `/dev/ttyS0` at `115200 8N1`, optional I2C `0x43`, RAII 5V rail via `/sys/class/leds/ext_5v_out/brightness`) |
| Battery Gauge | BQ27220YZFR (`/sys/class/power_supply/bq27220-0`) |
| RTC | I2C RTC (`/sys/class/rtc/rtc0`) |
| Hardware Groups | `video`, `audio`, `i2c`, `input`, `render`, `gpio`, `dialout` |

### Expansion Cap Hardware Safety Notes (Cap LoRa-1262)

- **Power off before swapping:** Always shut down and power off the Cardputer Zero before attaching or detaching the 14-pin EXT.CAP expansion header to avoid hot-plug electrical damage.
- **RP-SMA antenna safety:** Although ClawZero v0.2.0 only uses the GNSS receiver (`location.get`) and does not transmit on the SX1262 LoRa radio, **never transmit on LoRa without a properly matched RP-SMA antenna attached**—transmitting into an open port can permanently damage the RF amplifier.
- **Battery-friendly RAII 5V control:** ClawZero keeps `/sys/class/leds/ext_5v_out/brightness` off by default, powers the rail only during an active probe or `location.get` fix, and always restores the original rail state on completion, error, or timeout.

---

## Workspace Architecture

```text
clawzero/
├── crates/
│   ├── clawzero-common/   # Config, atomic 0600 credential store, Ed25519 signing,
│   │                      # transport URL policy, openclaw qr parser, WS v4 & IPC types
│   ├── clawzero-daemon/   # Non-root systemd service, WS v4 client/reconnect loop,
│   │                      # Unix socket IPC, telemetry, system.notify, camera, ALSA audio,
│   │                      # expansion cap/GNSS location.get, hardened mDNS
│   └── clawzero-ui/       # 4-tab 320×170 embedded-graphics UI (`sim` & `device` features),
│                          # live IMX219 QR viewfinder (`rqrr`), & SSH CLI helpers
├── packaging/             # AppBuilder meta.env, build.sh, stage.sh, icon.png (256×256),
│                          # non-root systemd unit, Store-compliant postinst/prerm/postrm
├── docs/
│   ├── SPEC.md            # Authoritative packaging, hardware, and OpenClaw WS v4 spec
│   └── screenshots/       # Sanitized 320×170 4-tab UI screenshots for AppStore listing
├── app-builder.json       # CardputerZero AppStore manifest
├── CHANGELOG.md           # Release history
└── .github/workflows/     # CI check, ARM64 .deb + SHA-256 checksums, v* tag releases
```

---

## Gateway Prerequisites (OpenClaw 2026.12.17+)

OpenClaw's default `linux` node platform allowlist (`PLATFORM_DEFAULTS.linux`) omits hardware and notification commands by default.

On your **OpenClaw Gateway host**, allowlist the ClawZero node commands you plan to use and restart the Gateway:

```bash
openclaw config set gateway.nodes.commands.allow \
  '["device.status","device.info","system.notify","camera.snap","camera.list","audio.record","audio.play","location.get"]' \
  --strict-json
openclaw gateway restart
```

> **Note:** On OpenClaw `2026.12.17+`, the config key is `gateway.nodes.commands.allow` (not the deprecated `gateway.nodes.allowCommands`). Opt-in capabilities (`camera.*`, `audio.*`, `location.get`) are **disabled by default** on the Cardputer Zero and only advertised after you enable them locally.

To generate a pairing QR code / setup code pointing at your Gateway's `wss://` endpoint:

```bash
openclaw qr --url wss://<your-gateway-host>
```

---

## Installation on Cardputer Zero

Download `clawzero_0.2.0-1_arm64.deb` (and verify against `SHA256SUMS.txt`) from GitHub Releases or the CardputerZero AppStore, copy it to your Cardputer Zero, and install:

```bash
scp clawzero_0.2.0-1_arm64.deb <user>@<device-ip>:/tmp/
ssh <user>@<device-ip> "sudo dpkg -i /tmp/clawzero_0.2.0-1_arm64.deb"
```

Verify the daemon service and IPC socket:

```bash
systemctl status clawzero-daemon.service
ls -la /run/clawzero/ipc.sock
/usr/share/APPLaunch/bin/clawzero-ui --ping
/usr/share/APPLaunch/bin/clawzero-ui --status
```

---

## Pairing, 4-Tab UI Controls & CLI

### Interactive 4-Tab 320×170 UI (APPLaunch)

Launch **ClawZero** from the Cardputer Zero APPLaunch menu.

**No-Fn Cardputer Zero Controls** (on all screens and confirmation dialogs):
- `Z` / `C` (or `Left` / `Right` / `Tab`): Cycle all 4 tabs (`1:Stat`, `2:Conn`, `3:Caps`, `4:Msgs`)
- `1` / `2` / `3` / `4`: Jump directly to Status, Connect, Capabilities, or Messages
- `F` / `X` (or `Up` / `Down`): Move selection / scroll list or message body
- `Enter`: Select / Confirm / Toggle / Open message detail
- `Del` / `Backspace`: Clear all notifications on `4:Msgs` (or delete characters in text modals)
- `ESC`: Return from Message Detail to list, cancel modal, or exit UI cleanly (long-press `ESC` in APPLaunch sends `SIGTERM`, exiting `0` without stopping `clawzero-daemon`)

Inside text input modals (**Manual URL Entry**, **Optional mDNS Token**), `F`/`X`/`Z`/`C` and `1`–`4` type literal characters and `Backspace`/`Enter`/`ESC` edit, submit, or cancel.

**The 4 Tabs:**
1. **`1:Stat` (Status):** Connection state, Gateway host, truncated `deviceId`, uptime & version, last invoked command, and detected expansion cap (`Cap: LoRa-1262 (GNSS)` or `Cap: None`), plus top-bar `ONLINE`/`PAIRING`/`OFFLINE` badge, unread count on `4:Msgs`, and live battery %.
2. **`2:Conn` (Connect & Pair):**
   - **Scan QR (`openclaw qr`):** Live upright monochrome IMX219 viewfinder (`rpicam-vid --rotation 180`), `rqrr` decode, immediate camera release, and confirmation modal before pairing.
   - **Discover LAN (mDNS):** Hardened `_openclaw-gw._tcp.local.` browser (`mdns-sd`) with explicit IP/port/fingerprint confirmation modal.
   - **Manual URL Entry:** Enter a `wss://` or private-LAN `ws://` URL with live transport policy validation.
   - **Disconnect / Unpair:** Disconnect cleanly or forget saved URL and `deviceToken`.
3. **`3:Caps` (Scrollable Capabilities & Settings):**
   - `Telemetry (info/status)` (`[ON]` default)
   - `Camera (camera.snap)` (`[OFF]` default — also enables `camera.list`), `Cam Res` (`640x480` / `1280x720` / `1920x1080`), `Cam Qual` (`60` / `75` / `90`), `Cam Rot` (`180 deg` / `0 deg`)
   - `Mic (audio.record)` (`[OFF]` default), `Spkr (audio.play)` (`[OFF]` default), `Notify Chime` (`[ON]` default; shows `[MUT]` while Speaker is off)
   - `Loc (location.get)` (`[OFF]` default) and `Probe Exp Cap` (`[RUN]` on-demand non-destructive EXT.CAP probe)
4. **`4:Msgs` (Notifications):** Lists up to 25 newest-first OpenClaw `system.notify` notifications with unread `*` and priority `!` (`timeSensitive`) markers and compact age. Press `Enter` to open the scrollable word-wrapped detail view (marking the entry read via IPC) or `Del`/`Backspace` to clear all.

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
/usr/share/APPLaunch/bin/clawzero-ui --notifications
/usr/share/APPLaunch/bin/clawzero-ui --clear-notifications
/usr/share/APPLaunch/bin/clawzero-ui --probe-caps
/usr/share/APPLaunch/bin/clawzero-ui --pair "<setup-code-or-url>" [--token "<token>"]
/usr/share/APPLaunch/bin/clawzero-ui --set-capability <telemetry|camera|mic|speaker|chime|location> <on|off>
/usr/share/APPLaunch/bin/clawzero-ui --set-camera-res <640x480|1280x720|1920x1080>
/usr/share/APPLaunch/bin/clawzero-ui --set-camera-quality <60|75|90>
/usr/share/APPLaunch/bin/clawzero-ui --set-camera-rotation <0|180>
/usr/share/APPLaunch/bin/clawzero-ui --disconnect [--forget]
```

---

## Security Model

- **Non-Root Service:** `clawzero-daemon` runs as `User=clawzero`, `Group=video`, `SupplementaryGroups=i2c input audio render gpio dialout` (~4 MB RSS).
- **Private Credentials & Zero Secret Logging:** Ed25519 keypair, derived SHA-256 `deviceId`, and post-approval `deviceToken` are persisted atomically (`0600`) inside `/var/lib/clawzero` (`0700`) and `/etc/clawzero` (`0750`). Private keys, bootstrap tokens, device tokens, base64 audio payloads, and GNSS coordinates are redacted from `Debug` output and never written to journal logs.
- **Strict Opt-In Privacy Defaults:** `camera.snap`/`camera.list`, `audio.record`, `audio.play`, and `location.get` are **all disabled by default** and omitted from `connect.params.{caps,commands}` until explicitly enabled. Disabled invocations return `CAPABILITY_DISABLED` (or `LOCATION_DISABLED`).
- **Transport TLS Enforcement:** `wss://` is allowed for all hosts (supporting SHA-256 `tlsFingerprint` pinning); plaintext `ws://` is allowed **only** for loopback, RFC1918 private LAN, link-local/ULA, and `*.local` hosts, and **rejected** for Tailscale (`100.64.0.0/10`, `*.ts.net`) and public hosts.
- **CVE-2026-26327 mDNS Hardening:** LAN discovery routes strictly via resolved SRV + A/AAAA records (never untrusted TXT `lanHost`/`tailnetDns`/`gatewayPort`), never auto-connects without explicit confirmation, and never silently overwrites an existing stored `tls_fingerprint` from an mDNS TXT hint.

---

## Troubleshooting

- **`node command not allowed for platform "linux"`**
  - On OpenClaw `2026.12.17+`, set `gateway.nodes.commands.allow` (not the deprecated `gateway.nodes.allowCommands`) and restart the Gateway.
- **`the node does not support "<command>"`**
  - Camera, Mic, Speaker, and Location are opt-in and off by default. Enable the desired capability in `3:Caps` or via `--set-capability`, then run `openclaw nodes approve` if a pending capability update appears on the Gateway.
- **`unauthorized: device token mismatch`**
  - Clear local credentials with `clawzero-ui --disconnect --forget`, remove the stale entry on the Gateway with `openclaw devices remove <deviceId>`, and re-pair.
- **ALSA `Device or resource busy` during audio playback or chimes**
  - Desktop PipeWire/WirePlumber may hold `/dev/snd/pcmC1D0p` for ~5 s after UI sounds. ClawZero automatically retries with bounded backoff for up to 10 s; if another app holds the audio device continuously, close it or retry once playback finishes.
- **`LOCATION_TIMEOUT` (0 satellites) or `LOCATION_UNAVAILABLE`**
  - `LOCATION_TIMEOUT` means valid NMEA sentences are streaming from Cap LoRa-1262 (ATGM336H-6N) without a satellite lock—move near a window or outdoors for a cold-start fix. `LOCATION_UNAVAILABLE` means no cap/NMEA stream was detected on `/dev/ttyS0` (verify the cap is seated while powered off and run `--probe-caps`).
- **LAN mDNS Discovery returns empty (`[]`)**
  - Allow inbound UDP `5353` multicast (`224.0.0.251`) and verify your Wi-Fi AP/mesh does not filter mDNS multicast. On Docker-bridged Linux Gateways, disable OpenClaw's bundled `bonjour` plugin and advertise `_openclaw-gw._tcp` via `avahi-daemon` with `allow-interfaces=eth0`.
- **QR scanning & SSH tips**
  - Hold the fixed-focus IMX219 **~25–45 cm** from the QR screen. Avoid launching the interactive framebuffer UI over SSH while APPLaunch is running—use CLI flags over SSH instead.

---

## Development & Testing

ClawZero compiles and passes all tests natively on Windows and Linux without requiring WSL2 or an ARM64 toolchain locally:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check -p clawzero-ui --no-default-features --features device
```

Preview the desktop simulator UI locally:

```bash
cargo run -p clawzero-ui
```

See [docs/SPEC.md](docs/SPEC.md) for the complete CardputerZero AppBuilder packaging rules, verified hardware paths, and OpenClaw Gateway WS v4 protocol specification.

---

## Milestone Status

- [x] **v0.1.0 – v0.1.1 (`CZ-1` – `CZ-9`):** Pure-Rust 3-crate workspace, non-root `clawzero:video` systemd daemon, Ed25519 WS v4 client, `device.info`/`device.status`, opt-in `camera.snap`, 320×170 UI, upright IMX219 QR scanner, hardened mDNS, and Store-compliant `.deb` packaging.
- [x] **CZ-10:** OpenClaw `system.notify` bounded ring buffer, internal event hook, `4:Msgs` tab + detail view, and `--notifications` CLI.
- [x] **CZ-11:** Persisted camera resolution/quality/rotation, `camera.list`, clamped `camera.snap` overrides, and scrollable `3:Caps` UI.
- [x] **CZ-12 / CZ-12.1:** Opt-in direct-ALSA `audio.record` / `audio.play`, ES8389 wake-up padded notification chimes, and bounded ALSA busy-retry.
- [x] **CZ-13:** Non-destructive Cap LoRa-1262 expansion cap detection (RAII 5V rail), pure-Rust NMEA 0183 parser, opt-in `location.get`, `gpio`/`dialout` groups, and 10 s ALSA busy-retry.
- [x] **CZ-14:** v0.2.0 version bump, Store metadata & policy audit, sanitized 4-tab 320×170 screenshots, and documentation refresh.

---

## License

Licensed under the [MIT License](LICENSE).
