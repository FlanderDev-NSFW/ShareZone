#!/usr/bin/env bash
# Build iroh `transfer` for the Raspberry Pi (aarch64-unknown-linux-gnu) using cargo-zigbuild (no sudo needed).
set -euo pipefail
source "$HOME/.sharezone-env"
python -m venv "$HOME/opt/zigvenv" 2>/dev/null || true
"$HOME/opt/zigvenv/bin/pip" install -q ziglang
export PATH="$HOME/opt/zigvenv/bin:$PATH"
command -v cargo-zigbuild >/dev/null || cargo install --locked cargo-zigbuild 2>&1 | tail -1
cd "$HOME/sz/iroh"
export RUSTFLAGS="-Cdebuginfo=0"
cargo zigbuild -q --release -p iroh --example transfer --features test-utils --target aarch64-unknown-linux-gnu.2.36 2>&1 | grep -E "^error" -A8 | head -30 || true
ls -la target/aarch64-unknown-linux-gnu/release/examples/transfer
