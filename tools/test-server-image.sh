#!/usr/bin/env bash
# Start a server image and check what a deployment relies on: it becomes healthy by its own
# health check, reports this version, runs without root, can't write anywhere, asks for the access
# code, and stops at once. Needs docker.
# Usage: tools/test-server-image.sh <image>
set -euo pipefail
IMAGE="${1:?usage: $0 <image>}"
VERSION="$("$(dirname "$0")/version.sh")"
NAME="sz-image-test-$$"
CODE="only-for-this-test"
trap 'docker rm -f "$NAME" > /dev/null 2>&1 || true' EXIT
fail() { echo "FAILED: $1" >&2; exit 1; }
docker run -d --init --read-only --name "$NAME" -e SZ_ACCESS_CODE="$CODE" -p 127.0.0.1:18080:8080 --health-interval 1s "$IMAGE" > /dev/null
for _ in $(seq 60); do
  [[ "$(docker inspect -f '{{.State.Health.Status}}' "$NAME")" == healthy ]] && break
  sleep 1
done
[[ "$(docker inspect -f '{{.State.Health.Status}}' "$NAME")" == healthy ]] || fail "not healthy after a minute"
curl -fsS http://127.0.0.1:18080/health | tee /dev/stderr | grep -q "\"version\":\"$VERSION\"" || fail "not version $VERSION"
echo
[[ "$(docker exec "$NAME" id -u)" == 10001 ]] || fail "wrong user"
[[ "$(curl -fsS "http://127.0.0.1:18080/$CODE/api/v2/hello")" == ShareZone ]] || fail "doesn't take the code"
[[ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:18080/api/v2/hello)" == 403 ]] || fail "works without the code"
T=$SECONDS
docker stop "$NAME" > /dev/null
((SECONDS - T < 5)) || fail "took $((SECONDS - T)) s to stop"
echo "Image works: $(docker image inspect -f '{{.Os}}/{{.Architecture}}, {{.Size}} bytes' "$IMAGE")"
