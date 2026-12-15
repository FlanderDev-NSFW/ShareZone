#!/usr/bin/env bash
# Cross-build sharezone-server (+ smoke example) for Linux (glibc >= 2.36) with cargo-zigbuild,
# into deploy/bin/<arm64|amd64>/, where deploy/Dockerfile picks it up.
# Usage: tools/build-server.sh <arm64|amd64|all> [cargo options]
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in
  all) ARCHES=(arm64 amd64) ;;
  arm64 | amd64) ARCHES=("$1") ;;
  *) echo "usage: $0 <arm64|amd64|all> [cargo options]" >&2; exit 2 ;;
esac
shift
source tools/build-env.sh
# zig: a plain release in ~/opt/zig (Linux) or the ziglang pip venv (WSL setup, GitHub)
export PATH="$HOME/opt/zig:$HOME/opt/zigvenv/bin:$PATH"
for A in "${ARCHES[@]}"; do
  [[ $A == arm64 ]] && T=aarch64-unknown-linux-gnu || T=x86_64-unknown-linux-gnu
  cargo zigbuild --release -p sharezone-server --bin sharezone-server --example smoke --target $T.2.36 "$@"
  mkdir -p "deploy/bin/$A"
  cp "$CARGO_TARGET_DIR/$T/release/sharezone-server" "deploy/bin/$A/"
  cp "$CARGO_TARGET_DIR/$T/release/examples/smoke" "deploy/bin/$A/sz-smoke"
  ls -la "deploy/bin/$A"
done
