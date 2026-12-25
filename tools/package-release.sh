#!/usr/bin/env bash
# Pack a built product into the archive attached to a release.
#   server: the Docker setup around the published image of this version; unpack, then
#           docker compose up -d, or SZ_DEPLOY_HOST=<host> ./deploy.sh from another computer
#   linux:  the desktop app and its installer; unpack, then tools/install-desktop.sh
# Usage: tools/package-release.sh server <output folder>
#        tools/package-release.sh linux <output folder> <binary>
set -euo pipefail
[[ "$*" == "server "* && $# == 2 || "$*" == "linux "* && $# == 3 ]] || { echo "usage: $0 server <output folder> | linux <output folder> <binary>" >&2; exit 2; }
REPO="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$("$REPO/tools/version.sh")"
case "$1" in
  server) NAME="sharezone-server-$VERSION" ;;
  linux) NAME="ShareZone-$VERSION-linux-x86_64" ;;
  *) echo "unknown product $1" >&2; exit 2 ;;
esac
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
D="$TMP/$NAME"
mkdir -p "$D" "$2"
install -m 644 "$REPO/LICENSE" "$REPO/README.md" "$D/"
if [[ $1 == server ]]; then
  install -m 644 "$REPO"/deploy/{Caddyfile,Caddyfile.https,sharezone.caddy,relay.toml,compose.yaml,compose.https.yaml} "$D/"
  # Under a name of its own, so that unpacking a newer one doesn't replace anyone's settings.
  sed "s/^SZ_VERSION=.*/SZ_VERSION=$VERSION/" "$REPO/deploy/.env.example" > "$D/.env.example"
  install -m 755 "$REPO"/deploy/{deploy.sh,check-update.sh} "$D/"
else
  install -m 755 "$3" "$D/sharezone"
  install -D -m 755 "$REPO/tools/install-desktop.sh" "$D/tools/install-desktop.sh"
  mkdir -p "$D/desktop/assets"
  install -m 644 "$REPO"/desktop/assets/dev.sharezone.ShareZone.{desktop,svg} "$D/desktop/assets/"
fi
tar -C "$TMP" --owner=0 --group=0 --numeric-owner -czf "$2/$NAME.tar.gz" "$NAME"
ls -la "$2/$NAME.tar.gz"
