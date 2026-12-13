#!/usr/bin/env bash
# Build the ShareZone Android app (debug or release APK): sharezone-ffi for arm64 via cargo-ndk, UniFFI
# Kotlin bindings, then Gradle. Needs ~/.sharezone-env (see "Build environment" in docs/DESIGN.md §9).
# Usage: tools/build-android.sh [--release] [--install]
#   --release: minified release APK signed with ~/.android-keys/sharezone-release.properties
#   --install: adb install -r on the connected phone
set -euo pipefail
source "$HOME/.sharezone-env"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
APP="$REPO/android/app/src/main"
export CARGO_TARGET_DIR="$HOME/sz/target-android"
cd "$REPO"
VARIANT=debug INSTALL=0
for a in "$@"; do
  case "$a" in
    --release) VARIANT=release ;;
    --install) INSTALL=1 ;;
    *) echo "unknown option $a" >&2; exit 2 ;;
  esac
done

echo "== Rust: libsharezone_ffi.so (arm64-v8a, release)"
cargo ndk -t arm64-v8a --platform 29 -o "$APP/jniLibs" build -p sharezone-ffi --release
# cargo-ndk also copies the cdylibs of dependencies (iroh's libiroh.so, libiroh_relay.so);
# only our library is loaded.
find "$APP/jniLibs/arm64-v8a" -name '*.so' ! -name 'libsharezone_ffi.so' -delete
ls -la "$APP/jniLibs/arm64-v8a/"

echo "== UniFFI Kotlin bindings"
# Library mode reads metadata from an unstripped host build (release strips it).
HOST_TARGET="$HOME/sz/target-host"
CARGO_TARGET_DIR="$HOST_TARGET" cargo build -q -p sharezone-ffi --lib
rm -rf "$APP/java/uniffi"
CARGO_TARGET_DIR="$HOST_TARGET" cargo run -q -p sharezone-ffi --bin uniffi-bindgen -- generate \
  --library "$HOST_TARGET/debug/libsharezone_ffi.so" --language kotlin --out-dir "$APP/java" --no-format

TASK="assemble${VARIANT^}"
echo "== Gradle $TASK"
cd "$REPO/android"
echo "sdk.dir=$ANDROID_HOME" > local.properties
set +e
gradle --console=plain -q "$TASK" 2>&1 | grep -vE "^w: |warning:"
status=${PIPESTATUS[0]}
set -e
if [[ $status != 0 ]]; then
  echo "Gradle $TASK failed" >&2
  exit 1
fi
APK="$REPO/android/app/build/outputs/apk/$VARIANT/app-$VARIANT.apk"
if [[ ! -f "$APK" ]]; then
  echo "no signed APK at $APK (release needs ~/.android-keys/sharezone-release.properties)" >&2
  exit 1
fi
ls -la "$APK"
if [[ $INSTALL == 1 ]]; then
  adb install -r "$APK"
fi
