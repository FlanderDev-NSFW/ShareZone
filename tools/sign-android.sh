#!/usr/bin/env bash
# Sign an unsigned release APK (tools/build-android.sh --release --unsigned) with the ShareZone
# release key and check the result. Runs nothing but the Android SDK's own tools, so the key
# never meets the build and its dependencies.
# The key: a properties file like Gradle's (storeFile, storePassword, keyAlias, keyPassword),
# default ~/.android-keys/sharezone-release.properties, else $SZ_SIGNING.
# Usage: tools/sign-android.sh <unsigned.apk> <signed.apk>
set -euo pipefail
[[ $# == 2 ]] || { echo "usage: $0 <unsigned.apk> <signed.apk>" >&2; exit 2; }
[[ -f "$HOME/.sharezone-env" ]] && source "$HOME/.sharezone-env"
PROPS="${SZ_SIGNING:-$HOME/.android-keys/sharezone-release.properties}"
# Every update must carry this certificate, or phones refuse it.
CERT=6d9b1fdb11ef433bc49a6c069f1d1eee9e2d0eaa5a3ad2b8ce57f6115fc15732
BT="$ANDROID_HOME/build-tools/36.0.0"
prop() { sed -n "s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*//p" "$PROPS" | tr -d '\r' | head -n1; }
[[ -f "$PROPS" ]] || { echo "no signing properties at $PROPS" >&2; exit 1; }
# Passed by environment: arguments are visible to other processes.
SZ_STORE_PW="$(prop storePassword)" SZ_KEY_PW="$(prop keyPassword)"
export SZ_STORE_PW SZ_KEY_PW
"$BT/zipalign" -c -P 16 4 "$1"
"$BT/apksigner" sign --ks "$(prop storeFile)" --ks-key-alias "$(prop keyAlias)" \
  --ks-pass env:SZ_STORE_PW --key-pass env:SZ_KEY_PW --v4-signing-enabled false --out "$2" "$1"
unset SZ_STORE_PW SZ_KEY_PW
GOT="$("$BT/apksigner" verify --print-certs "$2" | sed -n 's/^Signer #1 certificate SHA-256 digest: //p')"
if [[ "$GOT" != "$CERT" ]]; then
  echo "signed with another certificate ($GOT): phones would refuse this update" >&2
  rm -f "$2"
  exit 1
fi
echo "signed with the release key: $2"
