#!/usr/bin/env bash
# One-time toolchain setup inside WSL (no sudo): JDK 21, Android SDK + NDK, Rust Android targets, cargo-ndk.
set -euo pipefail
OPT="$HOME/opt"; SDK="$HOME/android-sdk"
mkdir -p "$OPT" "$SDK/cmdline-tools"

if [ ! -x "$OPT/jdk21/bin/java" ]; then
  echo "== JDK 21"
  curl -fsSL -o /tmp/jdk21.tgz "https://api.adoptium.net/v3/binary/latest/21/ga/linux/x64/jdk/hotspot/normal/eclipse"
  mkdir -p "$OPT/jdk21" && tar -xzf /tmp/jdk21.tgz -C "$OPT/jdk21" --strip-components=1
fi
export JAVA_HOME="$OPT/jdk21"; export PATH="$JAVA_HOME/bin:$PATH"

if [ ! -x "$SDK/cmdline-tools/latest/bin/sdkmanager" ]; then
  echo "== Android cmdline-tools"
  curl -fsSL -o /tmp/clt.zip "https://dl.google.com/android/repository/commandlinetools-linux-13114758_latest.zip"
  rm -rf /tmp/clt && mkdir /tmp/clt && (cd /tmp/clt && unzip -q /tmp/clt.zip)
  rm -rf "$SDK/cmdline-tools/latest" && mv /tmp/clt/cmdline-tools "$SDK/cmdline-tools/latest"
fi
SM="$SDK/cmdline-tools/latest/bin/sdkmanager"
yes | "$SM" --sdk_root="$SDK" --licenses >/dev/null || true
NDK_PKG=$("$SM" --sdk_root="$SDK" --list 2>/dev/null | grep -oE 'ndk;[0-9]+\.[0-9]+\.[0-9]+ ' | grep -v rc | sort -t';' -k2 -V | tail -1 | tr -d ' ')
echo "== SDK packages (+ $NDK_PKG)"
"$SM" --sdk_root="$SDK" "platform-tools" "platforms;android-36" "build-tools;36.0.0" "$NDK_PKG" >/dev/null

echo "== Rust targets + cargo-ndk"
rustup target add aarch64-linux-android x86_64-linux-android
cargo install --locked cargo-ndk >/dev/null 2>&1 || cargo install cargo-ndk

NDK_DIR=$(ls -d "$SDK"/ndk/* | sort -V | tail -1)
cat > "$HOME/.sharezone-env" <<EOF
export JAVA_HOME="$OPT/jdk21"
export ANDROID_HOME="$SDK"
export ANDROID_SDK_ROOT="$SDK"
export ANDROID_NDK_HOME="$NDK_DIR"
export PATH="\$JAVA_HOME/bin:\$ANDROID_HOME/platform-tools:\$PATH"
EOF
echo "== DONE: NDK=$NDK_DIR"; java -version 2>&1 | head -1; cargo ndk --version
