#!/usr/bin/env bash
# Native Linux build of the M0 Android spike app (debug APK).
# Builds sz-ffi for arm64 with cargo-ndk, generates the UniFFI Kotlin bindings, then runs Gradle.
# Needs ~/.sharezone-env (JDK 21, Android SDK/NDK, Gradle 9.9.4, Rust + cargo-ndk).
set -euo pipefail
source "$HOME/.sharezone-env"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
SP="$REPO/spikes"
export CARGO_TARGET_DIR="$HOME/sz/target-ffi"
export RUSTFLAGS="-Cdebuginfo=0"

echo "== Rust: libsz_ffi.so (arm64-v8a)"
cd "$SP/sz-ffi"
cargo ndk -t arm64-v8a --platform 29 -o "$SP/android/app/src/main/jniLibs" build --release
# cargo-ndk also copies iroh's own cdylibs; the app doesn't need them.
rm -f "$SP/android/app/src/main/jniLibs/arm64-v8a/"lib{iroh,iroh_relay}.so

echo "== UniFFI Kotlin bindings"
cargo build -q --lib
cargo run -q --bin uniffi-bindgen -- generate --library "$CARGO_TARGET_DIR/debug/libsz_ffi.so" \
  --language kotlin --out-dir "$SP/android/app/src/main/java" --no-format

echo "== Gradle assembleDebug"
cd "$SP/android"
echo "sdk.dir=$ANDROID_HOME" > local.properties
gradle --console=plain assembleDebug
APK="$SP/android/app/build/outputs/apk/debug/app-debug.apk"
ls -la "$APK"
