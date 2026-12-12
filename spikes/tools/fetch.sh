#!/usr/bin/env bash
# fetch.sh <remote_id> <size> [extra args...]  — run iroh transfer fetch from WSL via the ShareZone relay
set -uo pipefail
ID="$1"; SIZE="$2"; shift 2
"$HOME/sz/iroh/target/release/examples/transfer" fetch "$ID" \
  --remote-relay-url https://sharezone.flander.dev --relay-url https://sharezone.flander.dev \
  --no-address-lookup --size "$SIZE" "$@" 2>&1 \
  | grep -vE "android context|panicked|RUST_BACKTRACE" | sed 's/\x1b\[[0-9;]*m//g' | tail -40
