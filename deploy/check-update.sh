#!/usr/bin/env bash
# Tells you whether a newer ShareZone server release exists than the one running here (DESIGN.md
# §13). Changes nothing. Run it in the folder with the server's .env (~/sharezone on the Pi).
# The update itself is deliberate: from your computer, SZ_DEPLOY_HOST=<host> deploy/deploy.sh
# after a backup of the data volumes, with SZ_VERSION set in .env to the new version.
# Usage: ./check-update.sh   (SHAREZONE_UPDATE_API overrides the GitHub API, for tests)
set -euo pipefail
API="${SHAREZONE_UPDATE_API:-https://api.github.com}"
REPO="FlanderDev-NSFW/ShareZone"
CURRENT="$(sed -n 's/^SZ_VERSION=//p' .env 2>/dev/null || true)"
[[ -n "$CURRENT" ]] || { echo "no SZ_VERSION in ./.env" >&2; exit 1; }
LATEST="$(curl -fsSL -H 'Accept: application/vnd.github+json' "$API/repos/$REPO/releases/latest" \
  | sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p' | head -n1)"
[[ -n "$LATEST" ]] || { echo "could not read the latest release" >&2; exit 1; }
if [[ "$LATEST" == "$CURRENT" ]]; then
  echo "server $CURRENT is the latest release"
  exit 0
fi
# Newer only: sort -V puts the larger version last.
if [[ "$(printf '%s\n%s\n' "$CURRENT" "$LATEST" | sort -V | tail -n1)" == "$CURRENT" ]]; then
  echo "server $CURRENT is newer than the latest release ($LATEST)"
  exit 0
fi
echo "server $CURRENT is running; $LATEST is released."
echo "To update: back up the data volumes, then from your computer:"
echo "  SZ_DEPLOY_HOST=<this host> deploy/deploy.sh   (with SZ_VERSION=$LATEST, see the changelog first)"
