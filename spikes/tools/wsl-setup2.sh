#!/usr/bin/env bash
set -euo pipefail
export JAVA_HOME="$HOME/opt/jdk21"
SDK="$HOME/android-sdk"
SM="$SDK/cmdline-tools/latest/bin/sdkmanager"
"$SM" --sdk_root="$SDK" "platform-tools" "platforms;android-36" "build-tools;36.0.0" | tail -2
rustup target add aarch64-linux-android x86_64-linux-android aarch64-unknown-linux-gnu
cargo install --locked cargo-ndk 2>&1 | tail -1
NDK_DIR=$(ls -d "$SDK"/ndk/* | sort -V | tail -1)
cat > "$HOME/.sharezone-env" <<EOF
export JAVA_HOME="$HOME/opt/jdk21"
export ANDROID_HOME="$SDK"
export ANDROID_SDK_ROOT="$SDK"
export ANDROID_NDK_HOME="$NDK_DIR"
export PATH="\$JAVA_HOME/bin:\$ANDROID_HOME/platform-tools:\$PATH"
EOF
ls "$SDK"; cargo ndk --version; echo "SETUP2 DONE NDK=$NDK_DIR"
