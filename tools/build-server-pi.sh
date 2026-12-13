#!/usr/bin/env bash
# Cross-build sharezone-server (+ smoke example) for the Raspberry Pi (aarch64, glibc >= 2.36) with cargo-zigbuild.
set -euo pipefail
cd "$(dirname "$0")/.."
source tools/build-env.sh
# zig: a plain release in ~/opt/zig (Linux) or the ziglang pip venv (WSL setup)
export PATH="$HOME/opt/zig:$HOME/opt/zigvenv/bin:$PATH"
T=aarch64-unknown-linux-gnu
cargo zigbuild --release -p sharezone-server --bin sharezone-server --example smoke --target $T.2.36 "$@"
mkdir -p deploy/bin
cp "$CARGO_TARGET_DIR/$T/release/sharezone-server" deploy/bin/
cp "$CARGO_TARGET_DIR/$T/release/examples/smoke" deploy/bin/sz-smoke
ls -la deploy/bin
