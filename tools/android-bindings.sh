#!/usr/bin/env bash
# Generate the Kotlin side of sharezone-ffi (android/app/src/main/java/uniffi, not in the repo).
# tools/build-android.sh and tools/test-android.sh call this.
set -euo pipefail
source "$HOME/.sharezone-env"
cd "$(dirname "$0")/.."
# Library mode reads metadata from an unstripped host build (release strips it).
export CARGO_TARGET_DIR="$HOME/sz/target-host"
OUT=android/app/src/main/java
cargo build --locked -q -p sharezone-ffi --lib
rm -rf "$OUT/uniffi"
cargo run --locked -q -p sharezone-ffi --bin uniffi-bindgen -- generate \
  --library "$CARGO_TARGET_DIR/debug/libsharezone_ffi.so" --language kotlin --out-dir "$OUT" --no-format
