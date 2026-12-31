#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
CFG_DIR="${HOME}/.config/scrcpy-rs"

cargo build --release
mkdir -p "$BIN_DIR" "$CFG_DIR"
install -m 755 target/release/scrcpy-rs "$BIN_DIR/scrcpy-rs"

echo "Installed: $BIN_DIR/scrcpy-rs"
"$BIN_DIR/scrcpy-rs" --version
