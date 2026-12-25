#!/usr/bin/env bash
# Start the setup in deploy/ as someone would who hosts it, with the server as it is now, and try
# it: the access code, live news, a file through the relay, push addresses. Needs docker and the
# ports 62549 and 62550. For GitHub: it takes over the project name "sharezone-test".
# Usage: tools/test-setup.sh
set -euo pipefail
cd "$(dirname "$0")/.."
source ~/.sharezone-env 2> /dev/null || true
cargo build --locked -q -p sharezone-server
cargo test --locked -q -p sharezone-accountless --test setup --no-run
T="$(mktemp -d)"
case "$(uname -m)" in x86_64) A=amd64 ;; *) A=arm64 ;; esac
CODE="only-for-this-test"
IMAGE="ghcr.io/flanderdev-nsfw/sharezone-server:test-setup"
cp deploy/{compose.yaml,compose.https.yaml,Caddyfile,Caddyfile.https,sharezone.caddy,relay.toml,.env.example} "$T/"
mkdir -p "$T/image/bin/$A"
cp deploy/Dockerfile "$T/image/"
cp "${CARGO_TARGET_DIR:-target}/debug/sharezone-server" "$T/image/bin/$A/"
docker build -q -t "$IMAGE" "$T/image" > /dev/null
# Only what .env.example describes.
sed -e 's/^SZ_VERSION=.*/SZ_VERSION=test-setup/' -e "s/^#SZ_ACCESS_CODE=.*/SZ_ACCESS_CODE=$CODE/" \
  -e 's/^#\(COMPOSE_PROFILES\|SZ_PUSH_URL\)=/\1=/' "$T/.env.example" > "$T/.env"
compose() { (cd "$T" && docker compose -p sharezone-test "$@"); }
trap 'compose logs --tail 30 || true; compose down -v > /dev/null 2>&1 || true; rm -rf "$T"' EXIT
fail() { echo "FAILED: $1" >&2; exit 1; }

compose up -d --quiet-pull
for _ in $(seq 60); do
  curl -fsS "http://127.0.0.1:62549/$CODE/api/v2/hello" 2> /dev/null | grep -q ShareZone && break
  sleep 1
done
SZ_ENTRY="http://127.0.0.1:62549/$CODE" cargo test --locked -q -p sharezone-accountless --test setup -- --ignored
status() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
[[ "$(status -d x http://127.0.0.1:62550/upTestTestTest1)" == 200 ]] || fail "push addresses don't work"
[[ "$(status -d x http://127.0.0.1:62550/something)" == 403 ]] || fail "the push server is open to anything"

# The other way: directly on the internet. Without a real name, only whether it's right.
export SZ_HOST=share.example.org
compose -f compose.yaml -f compose.https.yaml config | grep -q 'published: "443"' || fail "port 443"
compose -f compose.yaml -f compose.https.yaml config | grep -q 'published: "62549"' && fail "still at 62549, too"
docker run --rm -v "$T:/etc/caddy:ro" -e SZ_HOST -e SZ_PUSH_HOST=push.localhost caddy:2.11.9-alpine caddy validate --config /etc/caddy/Caddyfile.https 2>&1 | grep "Valid configuration" || fail "Caddyfile.https"
echo "Setup works"
