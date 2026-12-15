#!/usr/bin/env bash
# Pack a built product into the archive attached to a release.
#   server: what `deploy/` needs on the Pi; unpack, then SZ_DEPLOY_HOST=<host> ./deploy.sh
#   linux:  the desktop app and its installer; unpack, then tools/install-desktop.sh
# Usage: tools/package-release.sh <server|linux> <binary> <output folder>
set -euo pipefail
[[ $# == 3 ]] || { echo "usage: $0 <server|linux> <binary> <output folder>" >&2; exit 2; }
REPO="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$("$REPO/tools/version.sh")"
case "$1" in
  server) NAME="sharezone-server-$VERSION-linux-arm64" ;;
  linux) NAME="ShareZone-$VERSION-linux-x86_64" ;;
  *) echo "unknown product $1" >&2; exit 2 ;;
esac
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
D="$TMP/$NAME"
mkdir -p "$D" "$3"
install -m 644 "$REPO/LICENSE" "$REPO/README.md" "$D/"
if [[ $1 == server ]]; then
  install -D -m 755 "$2" "$D/bin/sharezone-server"
  install -m 644 "$REPO"/deploy/{Dockerfile,Caddyfile,relay.toml,compose.yaml} "$D/"
  install -m 755 "$REPO/deploy/deploy.sh" "$D/"
else
  install -m 755 "$2" "$D/sharezone"
  install -D -m 755 "$REPO/tools/install-desktop.sh" "$D/tools/install-desktop.sh"
  mkdir -p "$D/desktop/assets"
  install -m 644 "$REPO"/desktop/assets/dev.sharezone.ShareZone.{desktop,svg} "$D/desktop/assets/"
fi
tar -C "$TMP" --owner=0 --group=0 --numeric-owner -czf "$3/$NAME.tar.gz" "$NAME"
ls -la "$3/$NAME.tar.gz"
