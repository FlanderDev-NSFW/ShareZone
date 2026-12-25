#!/usr/bin/env bash
# Run this version of the server on another machine: copies the setup there over ssh, pulls the
# published image and (re)starts what changed. Docker volumes are never deleted.
# The settings are in .env over there (see .env.example); only SZ_VERSION is changed.
# Usage: SZ_DEPLOY_HOST=<ssh host> ./deploy.sh [--local]
#   --local  an unreleased server: build the image over there from deploy/bin
#            (tools/build-server.sh arm64) instead of pulling it
set -euo pipefail
cd "$(dirname "$0")"
HOST=${SZ_DEPLOY_HOST:-pi}
DIR=${SZ_DEPLOY_DIR:-sharezone}
FILES=(Caddyfile Caddyfile.https sharezone.caddy relay.toml compose.yaml compose.https.yaml .env.example check-update.sh)
IMAGE=ghcr.io/flanderdev-nsfw/sharezone-server
ssh "$HOST" "mkdir -p $DIR"
if [[ "${1:-}" == --local ]]; then
  VERSION=local
  tar -c Dockerfile bin/*/sharezone-server | ssh "$HOST" "rm -rf $DIR/build && mkdir $DIR/build && tar -x -C $DIR/build"
  GET="sudo docker build -t $IMAGE:local build"
else
  # A release archive brings its version along; in the repository it's the current one.
  if [[ -x ../tools/version.sh ]]; then VERSION="$(../tools/version.sh)"; else VERSION="$(sed -n 's/^SZ_VERSION=//p' .env.example)"; fi
  [[ -n "$VERSION" ]] || { echo "no SZ_VERSION in .env.example" >&2; exit 1; }
  GET="sudo docker pull $IMAGE:$VERSION"
fi
# Up to 0.7.0, the push server ran without being asked for, with its name in compose.yaml.
if ssh "$HOST" "cd $DIR && sudo docker ps --format '{{.Names}}' | grep -q '^sharezone-ntfy' && ! grep -qs '^COMPOSE_PROFILES=.*push' .env"; then
  echo "There is a push server on $HOST. To keep it, add these to $DIR/.env there, with its name:" >&2
  printf '  COMPOSE_PROFILES=push\n  SZ_PUSH_URL=https://push.example.org\n' >&2
  echo "If you don't need it any more: sudo docker rm -f sharezone-ntfy-1. Nothing was changed." >&2
  exit 1
fi
# Get the image first: if that fails, nothing has changed yet.
ssh "$HOST" "cd $DIR && $GET"
scp -q "${FILES[@]}" "$HOST:$DIR/"
# Other settings in .env stay as they are.
# Only for its user: there may be an access code in it. Caddy and the relay read their files only when they start.
ssh "$HOST" "cd $DIR && umask 077 && touch .env && { grep -v '^SZ_VERSION=' .env || true; echo SZ_VERSION=$VERSION; } > .env.new && mv .env.new .env && sudo docker compose up -d --remove-orphans && sudo docker compose restart caddy relay && sudo docker compose ps"
