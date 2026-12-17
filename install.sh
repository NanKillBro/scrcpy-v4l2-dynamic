#!/usr/bin/env bash
set -euo pipefail

PREFIX="${PREFIX:-/usr/local}"
BIN_DIR="${PREFIX}/bin"

if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo (Rust toolchain) is required to build from source." >&2
    exit 1
fi

echo "==> Building scrcpy-v4l2 (release)..."
cargo build --release

echo "==> Installing binary to ${BIN_DIR}/scrcpy-v4l2..."
if [[ -w "${BIN_DIR}" ]]; then
    install -Dm755 target/release/scrcpy-v4l2 "${BIN_DIR}/scrcpy-v4l2"
else
    sudo install -Dm755 target/release/scrcpy-v4l2 "${BIN_DIR}/scrcpy-v4l2"
fi

echo "==> Installed! Run one-time setup next:"
echo "    scrcpy-v4l2 setup"
