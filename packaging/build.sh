#!/usr/bin/env bash
set -euo pipefail

TARGET="${CARGO_BUILD_TARGET:-aarch64-unknown-linux-gnu}"

cargo build --release --target "$TARGET" -p clawzero-daemon
cargo build --release --target "$TARGET" -p clawzero-ui --no-default-features --features device
