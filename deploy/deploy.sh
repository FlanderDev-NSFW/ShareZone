#!/usr/bin/env bash
# Run this version of the server on another machine: copies the setup there over ssh, pulls the
# published image and (re)starts what changed. Docker volumes are never deleted.
# Usage: SZ_DEPLOY_HOST=<ssh host> ./deploy.sh [--local]
#   --local  an unreleased server: build the image over there from deploy/bin
#            (tools/build-server.sh arm64) instead of pulling it
set -euo pipefail
cd "$(dirname "$0")"
HOST=${SZ_DEPLOY_HOST:-pi}
DIR=${SZ_DEPLOY_DIR:-sharezone}
FILES=(Caddyfile relay.toml compose.yaml check-update.sh)
IMAGE=ghcr.io/flanderdev-nsfw/sharezone-server
ssh "$HOST" "mkdir -p $DIR"
if [[ "${1:-}" == --local ]]; then
  VERSION=local
  tar -c Dockerfile bin/*/sharezone-server | ssh "$HOST" "rm -rf $DIR/build && mkdir $DIR/build && tar -x -C $DIR/build"
  GET="sudo docker build -t $IMAGE:local build"
else
  # A release archive brings its version along; in the repository it's the current one.
  if [[ -f .env ]]; then VERSION="$(sed -n 's/^SZ_VERSION=//p' .env)"; else VERSION="$(../tools/version.sh)"; fi
  [[ -n "$VERSION" ]] || { echo "no SZ_VERSION in .env" >&2; exit 1; }
  GET="sudo docker pull $IMAGE:$VERSION"
fi
# Get the image first: if that fails, nothing has changed yet.
ssh "$HOST" "cd $DIR && $GET"
scp -q "${FILES[@]}" "$HOST:$DIR/"
# Other settings in .env stay as they are.
# Only for its user: there may be an access code in it. Caddy and the relay read their files only when they start.
ssh "$HOST" "cd $DIR && umask 077 && touch .env && { grep -v '^SZ_VERSION=' .env || true; echo SZ_VERSION=$VERSION; } > .env.new && mv .env.new .env && sudo docker compose up -d --remove-orphans && sudo docker compose restart caddy relay && sudo docker compose ps"
