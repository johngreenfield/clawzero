#!/usr/bin/env bash
set -euo pipefail

TARGET="${CARGO_BUILD_TARGET:-aarch64-unknown-linux-gnu}"
RELEASE_DIR="target/$TARGET/release"

install -D -m 0755 "$RELEASE_DIR/clawzero-ui" "$STAGE$INSTALL_PREFIX/bin/clawzero-ui"
install -D -m 0755 "$RELEASE_DIR/clawzero-daemon" "$STAGE$INSTALL_PREFIX/bin/clawzero-daemon"
install -D -m 0644 "packaging/clawzero-daemon.service" "$STAGE/lib/systemd/system/clawzero-daemon.service"
install -D -m 0644 "packaging/clawzero-pipewire.conf" "$STAGE/usr/lib/tmpfiles.d/clawzero-pipewire.conf"
install -D -m 0644 "packaging/10-clawzero-socket.conf" "$STAGE/usr/share/pipewire/pipewire.conf.d/10-clawzero-socket.conf"
