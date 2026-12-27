#!/usr/bin/env bash
# Run the tests of the Android app on this computer: its screens, drawn for real, and the whole app
# on the real Rust core with a server of its own. Pictures: android/app/build/test-screens.
# Needs ~/.sharezone-env (see "Build environment" in docs/DESIGN.md §9), no phone.
# Usage: tools/test-android.sh [options for Gradle, such as --tests '*FilesTest']
set -euo pipefail
source "$HOME/.sharezone-env"
cd "$(dirname "$0")/.."
tools/android-bindings.sh
OUT="$HOME/sz/target-host"
CARGO_TARGET_DIR="$OUT" cargo build --locked -q -p sharezone-server
cd android
echo "sdk.dir=$ANDROID_HOME" > local.properties
# --rerun: Gradle doesn't notice a new core library.
gradle --console=plain :app:testDebugUnitTest --rerun "-Psz.ffi=$OUT/debug" "-Psz.server=$OUT/debug/sharezone-server" "$@"
