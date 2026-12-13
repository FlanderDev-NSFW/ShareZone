#!/usr/bin/env bash
# From WSL/Git Bash on the dev machine: build for arm64, copy to the Pi, (re)start the stack.
set -euo pipefail
cd "$(dirname "$0")"
HOST=${SZ_DEPLOY_HOST:-pi}
DIR=${SZ_DEPLOY_DIR:-sharezone}
ssh "$HOST" "mkdir -p $DIR/bin"
scp -q Dockerfile Caddyfile relay.toml compose.yaml "$HOST:$DIR/"
scp -q bin/sharezone-server "$HOST:$DIR/bin/"
ssh "$HOST" "cd $DIR && sudo docker compose up -d --build --remove-orphans && sudo docker compose ps"
