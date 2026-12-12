#!/usr/bin/env bash
# Sync the Android spike project to the Linux FS (fast Gradle IO), build the debug APK, copy it back.
set -euo pipefail
source "$HOME/.sharezone-env"
SRC=/mnt/d/Repos/ShareZone/spikes/android
DST="$HOME/sz/android"
mkdir -p "$DST"
rm -rf "$DST/app/src"; (cd "$SRC" && tar --exclude=build --exclude=.gradle -cf - .) | (cd "$DST" && tar -xf -)
echo "sdk.dir=$ANDROID_HOME" > "$DST/local.properties"
cd "$DST"
gradle --console=plain -q assembleDebug 2>&1 | grep -vE "^w: |warning:" | tail -40
APK="$DST/app/build/outputs/apk/debug/app-debug.apk"
ls -la "$APK"
cp "$APK" /mnt/d/Repos/ShareZone/spikes/.bin-sharezone-spike.apk
unzip -l "$APK" | grep -E "\.so$|classes.*dex" | awk '{print $1, $4}'
