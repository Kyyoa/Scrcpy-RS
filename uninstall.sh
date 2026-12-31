#!/usr/bin/env bash
set -euo pipefail

rm -f "${HOME}/.local/bin/scrcpy-rs"
echo "Removed: ${HOME}/.local/bin/scrcpy-rs"
echo "Note: cached server at ~/.local/share/scrcpy-rs and config at ~/.config/scrcpy-rs were kept."
