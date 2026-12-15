#!/usr/bin/env bash
# Start a server image on an empty volume and check what a deployment relies on: it becomes
# healthy by its own health check, reports this version, runs without root, keeps its data when
# the container is replaced, and stops at once. Needs docker.
# Usage: tools/test-server-image.sh <image>
set -euo pipefail
IMAGE="${1:?usage: $0 <image>}"
VERSION="$("$(dirname "$0")/version.sh")"
NAME="sz-image-test-$$"
trap 'docker rm -f "$NAME" > /dev/null 2>&1 || true; docker volume rm "$NAME" > /dev/null 2>&1 || true' EXIT
fail() { echo "FAILED: $1" >&2; exit 1; }
start() {
  docker run -d --init --name "$NAME" -v "$NAME:/data" -p 127.0.0.1:18080:8080 --health-interval 1s "$IMAGE" > /dev/null
  for _ in $(seq 60); do
    [[ "$(docker inspect -f '{{.State.Health.Status}}' "$NAME")" == healthy ]] && return
    sleep 1
  done
  fail "not healthy after a minute"
}
start
curl -fsS http://127.0.0.1:18080/api/v1/health | tee /dev/stderr | grep -q "\"version\":\"$VERSION\"" || fail "not version $VERSION"
echo
# 10001:999 owns the files on existing volumes.
[[ "$(docker exec "$NAME" id -u):$(docker exec "$NAME" id -g)" == 10001:999 ]] || fail "wrong user"
docker exec "$NAME" test -s /etc/ssl/certs/ca-certificates.crt || fail "no certificates"
BEFORE="$(docker exec "$NAME" sha256sum /data/setup-invite.txt)"
T=$SECONDS
docker stop "$NAME" > /dev/null
((SECONDS - T < 5)) || fail "took $((SECONDS - T)) s to stop"
docker rm "$NAME" > /dev/null
start
[[ "$(docker exec "$NAME" sha256sum /data/setup-invite.txt)" == "$BEFORE" ]] || fail "data lost with the container"
echo "Image works: $(docker image inspect -f '{{.Os}}/{{.Architecture}}, {{.Size}} bytes' "$IMAGE")"
