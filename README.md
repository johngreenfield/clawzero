# ClawZero

**ClawZero** (`clawzero`) is an all-Rust [OpenClaw](https://github.com/openclaw/openclaw) companion node daemon and 320×170 Launcher UI for the **M5Stack Cardputer Zero** (Raspberry Pi CM0, `aarch64` Debian, 512 MB LPDDR2 RAM).

It packages as a lean, CardputerZero AppStore-compliant `.deb` providing a persistent non-root OpenClaw Gateway WebSocket v4 node (`device.info`, `device.status`, opt-in `camera.snap`) alongside a lightweight `embedded-graphics` UI for status, pairing (`openclaw qr` / mDNS / manual URL), and capability toggles.

---

## Highlights

- **Tiny Footprint:** Pure-Rust workspace built with single-threaded Tokio (`current_thread`), `rustls`, and `embedded-graphics` — targeting **< 15 MB combined RSS** (daemon idles around ~1.9 MB RSS on hardware).
- **Zero C/OpenSSL Cross-Compile Traps:** Uses `tokio-tungstenite` + `rustls` (`webpki-roots` + SHA-256 `tlsFingerprint` pinning), `ed25519-dalek`, and `rpicam-still` subprocesses rather than `openssl-sys` or `libcamera` C FFI.
- **CardputerZero AppStore Compliant:**
  - Dedicated non-root system user (`clawzero:video`, `SupplementaryGroups=i2c input audio`) created idempotently in `postinst` — no hardcoded `pi` user, no root services.
  - Private `0700` config/state directories (`/etc/clawzero`, `/var/lib/clawzero`) with `0600` credential storage and a group-accessible `0660` IPC socket (`/run/clawzero/ipc.sock`) so any interactive Launcher user in `video` can connect immediately.
  - Clean `SIGTERM` handling for APPLaunch foreground lifecycle without stopping the background daemon.
- **Cross-Platform Development:** Compiles and passes all unit and integration tests natively on **Windows** and **Linux**, with automated `aarch64-unknown-linux-gnu` `.deb` packaging in GitHub Actions via [`CardputerZero/AppBuilder`](https://github.com/CardputerZero/AppBuilder).

---

## Target Hardware

| Subsystem | Cardputer Zero Hardware / Verified Path |
|---|---|
| SoC / OS | Raspberry Pi CM0 (`aarch64` Debian, 512 MB LPDDR2 RAM) |
| Display | ST7789V 320×170 RGB565 LCD (`/dev/fb0`, `root:video` `0660`, symlink `/dev/fb_lcd`) |
| Keyboard | 46-key matrix keyboard (auto-detected via Linux `evdev`) |
| Camera | IMX219 8MP via `/usr/bin/rpicam-still` (opt-in, disabled by default) |
| Battery Gauge | BQ27220YZFR (`/sys/class/power_supply/bq27220-0`) |
| Hardware Groups | `video`, `audio`, `i2c`, `input`, `render`, `gpio`, `spi` |

---

## Workspace Architecture

```text
clawzero/
├── crates/
│   ├── clawzero-common/   # Config, atomic 0600 credential store, Ed25519 signing,
│   │                      # transport URL policy, openclaw qr parser, WS v4 & IPC types
│   ├── clawzero-daemon/   # Non-root systemd service, WS v4 client/reconnect loop,
│   │                      # Unix socket JSON-lines IPC server, node.invoke dispatcher
│   └── clawzero-ui/       # 320×170 embedded-graphics UI (`sim` & `device` features) + CLI helpers
├── packaging/             # AppBuilder meta.env, build.sh, stage.sh, systemd unit, postinst/prerm
├── docs/SPEC.md           # Authoritative packaging, hardware, and OpenClaw WS v4 spec
├── app-builder.json       # CardputerZero AppStore manifest
└── .github/workflows/     # CI check + ARM64 cross-compile & .deb packaging
```

---

## Installation on Cardputer Zero

Download the latest `clawzero_*_arm64.deb` artifact from GitHub Actions, copy it to your Cardputer Zero, and install:

```bash
scp clawzero_*_arm64.deb <user>@<device-ip>:/tmp/
ssh <user>@<device-ip> "sudo dpkg -i /tmp/clawzero_*_arm64.deb"
```

Verify the daemon service and IPC socket:

```bash
systemctl status clawzero-daemon.service
ls -la /run/clawzero/ipc.sock
/usr/share/APPLaunch/bin/clawzero-ui --ping
/usr/share/APPLaunch/bin/clawzero-ui --status
```

---

## Pairing with an OpenClaw Gateway

On your OpenClaw Gateway host, generate a pairing setup code:

```bash
openclaw qr --setup-code-only
```

On the Cardputer Zero (over SSH, or via the 320×170 UI once complete):

```bash
# Pair using an openclaw qr setup code (base64url or oc-pair://...)
/usr/share/APPLaunch/bin/clawzero-ui --pair "<setup-code>"

# Or pair with a manual Gateway URL (and optional shared token)
/usr/share/APPLaunch/bin/clawzero-ui --pair "wss://gateway.example.ts.net" --token "<token>"

# Check status (shows pending_approval + requestId until approved)
/usr/share/APPLaunch/bin/clawzero-ui --status
```

Approve the pending device on the Gateway host:

```bash
openclaw devices list
openclaw devices approve <requestId>
```

Once approved, `clawzero-daemon` automatically connects, persists the issued `deviceToken` with `0600` permissions under `/var/lib/clawzero/credentials.json`, clears the one-time `bootstrapToken`, and auto-reconnects across reboots.

To disconnect (optionally clearing saved URL and credentials):

```bash
/usr/share/APPLaunch/bin/clawzero-ui --disconnect
/usr/share/APPLaunch/bin/clawzero-ui --disconnect --forget
```

---

## Security & Transport Policy

- **Identity & Credentials:** Ed25519 keypair, derived SHA-256 `deviceId`, and post-approval `deviceToken` are persisted atomically with `0600` Unix permissions inside `0700` directories. Private keys, bootstrap tokens, and device tokens are redacted from `Debug` output and logs.
- **Transport TLS Enforcement:**
  - `wss://` is allowed for all valid hosts (with optional SHA-256 `tlsFingerprint` pinning for self-signed Gateways paired via `openclaw qr`).
  - Plaintext `ws://` is allowed **only** for loopback (`localhost`, `127.0.0.0/8`, `::1`), RFC1918 private LAN (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), link-local/ULA, and Bonjour/mDNS (`*.local`).
  - Plaintext `ws://` is **rejected** for Tailscale (`100.64.0.0/10`, `*.ts.net`) and public hosts.
- **Opt-In Capabilities:** Only enabled capabilities (`telemetry_enabled`, `camera_enabled`) are advertised in `connect.params.{caps,commands}`. Disabled commands return a structured `CAPABILITY_DISABLED` error.

---

## Development & Testing

ClawZero compiles and tests natively on Windows and Linux without requiring WSL2 or an ARM64 toolchain locally:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`clawzero-ui` exposes two explicit Cargo features:
- `sim` (default): desktop/in-memory development backend.
- `device`: Linux `/dev/fb0` framebuffer + `evdev` keyboard backend (built automatically by CI for `aarch64-unknown-linux-gnu`).

See [docs/SPEC.md](docs/SPEC.md) for the complete CardputerZero AppBuilder packaging rules, verified hardware paths, and OpenClaw Gateway WS v4 protocol details.

---

## v0.1 Roadmap

- [x] **CZ-1:** 3-crate Cargo workspace, `app-builder.json`, AppBuilder packaging hooks & ARM64 `.deb` CI
- [x] **CZ-2:** Portable non-root `clawzero:video` systemd service & async JSON-lines Unix socket IPC
- [x] **CZ-3:** Ed25519 device identity, `0600` credential persistence, URL security policy & `openclaw qr` parser
- [x] **CZ-4:** OpenClaw Gateway WS v4 handshake (`connect.challenge` / `hello-ok`), pairing, auto-reconnect & `node.invoke` dispatcher skeleton
- [ ] **CZ-5:** `device.info` & `device.status` hardware telemetry handlers (CPU, RAM, uptime, BQ27220 battery)
- [ ] **CZ-6:** Opt-in `camera.snap` handler via `rpicam-still` with timeout & 200 KB payload cap
- [ ] **CZ-7+:** 3-screen 320×170 `embedded-graphics` Launcher UI (Status, Connect via QR/mDNS/manual URL, Capabilities) & Store assets

---

## License

Licensed under the [MIT License](LICENSE).
