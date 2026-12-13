#!/usr/bin/env bash
# Build the ShareZone Linux desktop app (DESIGN.md §12): target/…/release/sharezone.
# Needs a Rust toolchain; on this PC ~/.sharezone-env adds the link workarounds for building
# without the -dev packages (libxkbcommon-x11 link name, fontconfig loaded at runtime).
# Usage: tools/build-desktop.sh [--debug]
set -euo pipefail
[[ -f "$HOME/.sharezone-env" ]] && source "$HOME/.sharezone-env"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/sz/target-desktop}"
PROFILE=release
for a in "$@"; do
  case "$a" in
    --debug) PROFILE=debug ;;
    *) echo "unknown option $a" >&2; exit 2 ;;
  esac
done
cd "$REPO"
if [[ $PROFILE == release ]]; then
  cargo build -p sharezone-desktop --release
else
  cargo build -p sharezone-desktop
fi
BIN="$CARGO_TARGET_DIR/$PROFILE/sharezone"
ls -la "$BIN"
echo "$BIN"
