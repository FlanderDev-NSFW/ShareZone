#!/usr/bin/env bash
# Build sz-ffi for Android arm64 and generate Kotlin bindings (uniffi 0.33, library mode).
set -euo pipefail
source "$HOME/.sharezone-env"
export CARGO_TARGET_DIR="$HOME/sz/target-ffi"
export RUSTFLAGS="-Cdebuginfo=0"
SP=/mnt/d/Repos/ShareZone/spikes
cd "$SP/sz-ffi"
cargo ndk -t arm64-v8a --platform 29 -o "$SP/android/app/src/main/jniLibs" build --release 2>&1 | grep -E "^(error|warning: unused)" -A12 | head -60 || true
SO="$CARGO_TARGET_DIR/aarch64-linux-android/release/libsz_ffi.so"
ls -la "$SO"
cargo build -q --lib && cargo run -q --bin uniffi-bindgen -- generate --library "$CARGO_TARGET_DIR/debug/libsz_ffi.so" --language kotlin --out-dir "$SP/android/app/src/main/java" --no-format 2>&1 | tail -5
find "$SP/android/app/src/main" -name "*.kt" -path "*uniffi*" -o -name "*.so" | xargs ls -la
