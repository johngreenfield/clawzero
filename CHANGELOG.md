# Changelog

All notable changes to **ClawZero** are documented in this file.

## [0.3.1] - 2027-01-01

CardputerZero AppStore packaging compliance fix for the PipeWire shared-socket drop-in.

### Fixed
- **Store-Compliant PipeWire Drop-In Path (`packaging/`):**
  - Relocated the packaged PipeWire drop-in from `/usr/share/pipewire/pipewire.conf.d/10-clawzero-socket.conf` to `/usr/share/clawzero/pipewire/10-clawzero-socket.conf` (`0644`) so every static path under `/usr/share/` starts with `clawzero` per `dev.cardputer.cc` policy.
  - Updated `postinst` to symlink `/usr/share/clawzero/pipewire/10-clawzero-socket.conf` into `/etc/pipewire/pipewire.conf.d/10-clawzero-socket.conf` before restarting active user PipeWire sessions, and updated `postrm` (`remove|purge`) to remove the symlink, prune empty `/etc/pipewire` directories safely, and `try-restart` user PipeWire sessions.

## [0.3.0] - 2027-01-01

Major feature release adding companion `operator` two-way chat, Push-to-Talk (`Hold Space`) voice prompts with spoken TTS replies, PipeWire-first ES8389 audio with zero-touch `.deb` shared socket packaging, onboard 9-axis IMU & Grove I2C telemetry (`sensors.read`), multi-gateway profiles, and daily-driver polish.

### Added
- **Companion `operator` WebSocket & Two-Way Chat (`CZ-17`, `CZ-17.1`):**
  - Lightweight companion `role: "operator"` WebSocket (`openclaw-linux`, `backend`, least-privilege scopes `operator.read`, `operator.write`, `operator.talk`) sharing the Ed25519 device identity and persisting `operator_device_token` separately from the `node` token.
  - Subscribes via `sessions.messages.subscribe` and dispatches prompts via `chat.send`, streaming live assistant replies back into `4:Msgs` (with empty `replace: true` delta protection and `(runId, seq)` deduplication).
  - Compose prompts directly in `4:Msgs` or over SSH via `--send <MESSAGE>`.
- **Push-to-Talk (PTT) Voice Prompts & Spoken Replies (`CZ-18`, `CZ-18.1`, `CZ-18.2`):**
  - **Hold `Space`** in `4:Msgs` (outside compose mode) to record from the ES8389 microphone; release to transcribe via OpenAI-compatible STT (`voice.stt_url`, e.g., self-hosted Speaches / Faster-Whisper), show the transcript in `4:Msgs`, and send it via `chat.send`.
  - Pure-Rust ES8389 audio conditioning: configurable startup pop trim (`ptt_trim_start_ms`, default `250 ms`), `Space` key-release tail trim (`ptt_trim_end_ms`, default `120 ms`), DC offset removal, 10 ms edge fades, click-immune 20 ms frame 95th-percentile RMS normalization with silence guard and C1 soft limiter, `< 350 ms` short-tap guard, and `Esc` cancellation.
  - Spoken assistant replies via OpenClaw Gateway `tts.speak` (or optional direct `voice.tts_url` OpenAI-compatible `/v1/audio/speech` override): always spoken for voice prompts when Speaker is enabled, and opt-in for typed prompts via the persisted `Speak typed` (`voice.tts_for_typed_prompts`) toggle in `3:Caps` / `--set-tts-typed`.
  - `650 ms` ES8389 DAC unmute lead-in silence padding (`voice.tts_lead_in_ms`) and `<= 50 ms` `Esc` / new-PTT barge-in cancellation, plus `--speak`, `--ptt-start`, `--ptt-stop`, `--ptt-cancel`, `--tts-stop`, and `--set-tts-typed` CLI flags.
- **PipeWire-First Audio & Zero-Touch `.deb` Packaging (`CZ-18.3`):**
  - Dynamic per-call PipeWire detection (`pw-play` / `pw-record` via `PIPEWIRE_RUNTIME_DIR=/run/pipewire-shared`) with active-channel stereo extraction (`ch0`/`ch1`) so ClawZero coexists cleanly with `M5CardputerZero-APPLaunch` without I2S clock distortion or contention.
  - Automatic transparent fallback to direct ALSA (`aplay` / `arecord` on `plughw:CARD=ES8389Audio,DEV=0`) with bounded `Device or resource busy` (`EBUSY`) retry/backoff on headless or non-PipeWire setups.
  - Zero-touch `.deb` packaging installs `/usr/lib/tmpfiles.d/clawzero-pipewire.conf` and `/usr/share/pipewire/pipewire.conf.d/10-clawzero-socket.conf` and reloads active desktop PipeWire user sessions in `postinst`.
- **Onboard 9-Axis IMU & Grove I2C Telemetry (`CZ-16`):**
  - Opt-in `sensors.read` command (`caps: ["sensors"]`) reading Linux IIO `bmi270` (accel, gyro, die temp, derived pitch/roll) and `bmm150` (magnetometer µT) dynamically by device name, plus non-destructive RAII-guarded Grove I2C (`/dev/i2c-1`) support for Unit ENV III (`SHT30` 0x44 temp/humidity + `QMP6988` 0x70 pressure) with 250 ms cold-settle retry.
  - Added `Sensors` toggle in `3:Caps` and `--read-sensors` CLI flag.
- **Daily-Driver Polish (`CZ-15`):**
  - Atomic (`0600`) persistence of the 25-entry `4:Msgs` ring buffer (`notifications.json`) preserving monotonic IDs and `Incoming`/`Outgoing` direction across restarts.
  - Up to 3 saved Gateway profiles (`profiles` / `active_profile`) with automatic single-gateway migration, `2:Conn` profile switching, and `--profiles` / `--switch-profile` / `--delete-profile` CLI flags.
  - Enriched `1:Stat` diagnostics (active profile, Wi-Fi RSSI dBm, daemon RSS MB, expansion cap, last-command age) and compact `H` / `?` keymap cheat-sheet overlay.

### Fixed
- **UI Startup Flash (`CZ-18.2`):** Eliminated the ~1-second `"Daemon Unreachable"` flash on UI launch by awaiting an immediate initial IPC `GetStatus` poll before rendering the first frame.
- **Systemd `ConfigurationDirectoryMode` Warning:** Aligned `clawzero-daemon.service` to `ConfigurationDirectoryMode=0700` (matching `/etc/clawzero` on upgraded systems and `StateDirectoryMode=0700`), silencing the mode mismatch warning on daemon restarts with zero `chmod` in `postinst`.
- **GitHub Actions Node.js 24 Upgrade:** Upgraded workflow actions (`actions/checkout@v7`, `actions/upload-artifact@v7`, `actions/download-artifact@v8`, `softprops/action-gh-release@v3`) to native Node.js 24 releases to eliminate Node 20 deprecation warnings.

## [0.2.0] - 2026-12-30

Feature release adding OpenClaw `system.notify` notifications (`4:Msgs`), richer IMX219 camera controls (`camera.list` + persisted resolution/quality/rotation), opt-in direct-ALSA audio (`audio.record`, `audio.play`, and notification chimes on ES8389Audio), and non-destructive Cap LoRa-1262 expansion awareness + opt-in GNSS `location.get`.

### Added
- **Notifications & 4th Tab (`CZ-10`):**
  - OpenClaw `system.notify` command (`passive` / `active` / `timeSensitive`, sanitized & length-clamped) backed by a 25-entry newest-first in-memory ring buffer and internal broadcast event hook.
  - 4th UI tab (`4:Msgs`) with top-bar unread indicator, scrollable list with unread `*` and priority `!` markers, word-wrapped scrollable Message Detail view (`Enter` marks read via IPC, `Del`/`Backspace` clears all, `ESC` returns to list), and `--notifications` / `--clear-notifications` SSH CLI flags.
- **Richer Camera Controls & `camera.list` (`CZ-11`):**
  - Persisted `camera_resolution` (`640x480`, `1280x720` default, `1920x1080`), `camera_quality` (`60` / `75` / `90`), and `camera_rotation` (`180` / `0`) with backwards-compatible config upgrades.
  - Advertised `camera.list` alongside `camera.snap` when camera is enabled, strict per-call `camera.snap` override clamping (`160x120..=1920x1080`, quality `10..=95`, `delayMs` `0..=5000`), scrollable `3:Caps` controls, and `--set-camera-res` / `--set-camera-quality` / `--set-camera-rotation` CLI flags.
- **Opt-In Direct-ALSA Audio & Notification Chimes (`CZ-12`, `CZ-12.1`):**
  - Opt-in `audio.record` (mono 16-bit PCM WAV via `arecord`, 44-byte RIFF/WAVE header in Rust, zero temp files, 1 MiB cap) and `audio.play` (pure-Rust synthesized `"chime"` / `"alert"` / `"beep"` tones with 500 ms leading / 200 ms trailing ES8389 wake-up silence and 10 ms fade envelopes, or validated base64 WAV clips via `aplay`) on `plughw:CARD=ES8389Audio,DEV=0`.
  - Non-blocking notification chime listener (`try_lock()`) playing `"chime"` / `"alert"` on non-passive `system.notify` when Speaker + Notify Chime are enabled, plus bounded 10s ALSA `Device or resource busy` retry/backoff to wait out PipeWire idle-suspend holds.
  - Scrollable `3:Caps` toggles (`Mic`, `Spkr`, `Notify Chime`) and `--set-capability <mic|speaker|chime> <on|off>`.
- **Expansion Cap Awareness & Opt-In `location.get` (`CZ-13`):**
  - Non-destructive EXT.CAP probe using an RAII `/sys/class/leds/ext_5v_out/brightness` power guard (saving and restoring rail state on drop/error/timeout), optional `/dev/i2c-1` `0x43` read-only check, and raw 115200 8N1 `/dev/ttyS0` checksummed NMEA 0183 detection for Cap LoRa-1262 (ATGM336H-6N).
  - Pure-Rust NMEA 0183 parser (`$GNRMC`/`$GPRMC`, `$GNGGA`/`$GPGGA`), in-memory last-fix cache (`maxAgeMs`), opt-in `location.get` with ~2 km coarse grid blurring and stable `LOCATION_DISABLED` / `LOCATION_UNAVAILABLE` / `LOCATION_TIMEOUT` error codes, `expansion_cap` in `device.info` / `device.status` / `1:Stat`, `Loc` + `Probe Exp Cap` in `3:Caps`, `--probe-caps` CLI flag, and `gpio`/`dialout` supplementary groups.
- **v0.2.0 Release Prep (`CZ-14`):** Bumped workspace/packaging to `0.2.0`, updated `app-builder.json` permissions (`microphone: true`, `additional_hardware: true`), regenerated sanitized 4-tab 320×170 screenshots, and updated `README.md`.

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
