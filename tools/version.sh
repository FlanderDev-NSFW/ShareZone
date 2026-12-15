#!/usr/bin/env bash
# Print the version all products share. With a tag (v1.2.3): fail unless everything agrees with
# it and CHANGELOG.md describes it. With --notes: print that changelog section.
# Usage: tools/version.sh [<tag> | --notes]
set -euo pipefail
cd "$(dirname "$0")/.."
V="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
A="$(sed -n 's/^ *versionName = "\(.*\)"/\1/p' android/app/build.gradle.kts)"
[[ -n "$V" && "$V" == "$A" ]] || { echo "Cargo.toml says '$V', the Android app '$A'" >&2; exit 1; }
notes() { awk -v h="## $V" 'index($0, "## ") == 1 { on = ($0 == h || index($0, h " ") == 1); next } on' CHANGELOG.md; }
case "${1:-}" in
  "") echo "$V" ;;
  --notes) notes ;;
  *)
    [[ "$1" == "v$V" ]] || { echo "tag $1, but the version is $V" >&2; exit 1; }
    notes | grep -q '[^[:space:]]' || { echo "CHANGELOG.md has no section for $V" >&2; exit 1; }
    echo "$V"
    ;;
esac
