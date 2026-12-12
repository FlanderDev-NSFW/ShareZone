#!/usr/bin/env bash
# Cross-build iroh's `transfer` example for Android arm64 (phone) and report Pi cross-compile options.
set -euo pipefail
source "$HOME/.sharezone-env"
cd "$HOME/sz/iroh"
export RUSTFLAGS="-Cdebuginfo=0"
echo "== android arm64"
cargo ndk -t arm64-v8a --platform 29 build -q --release -p iroh --example transfer --features test-utils 2>&1 | grep -E "^error" -A8 | head -30 || true
ls -la target/aarch64-linux-android/release/examples/transfer
echo "== pi (aarch64-gnu) cross gcc?"; which aarch64-linux-gnu-gcc || echo "no aarch64 gcc"
cat /mnt/c/Users/FlanDev/.wslconfig 2>/dev/null || echo "no .wslconfig"
ip -4 -br addr | grep -v lo
