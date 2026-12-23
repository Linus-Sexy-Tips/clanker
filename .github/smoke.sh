#!/usr/bin/env bash
set -euo pipefail
image="$1:ci"
test "$(docker image inspect "$image" --format '{{.Config.User}}')" = 65532:65532
volume=$(docker volume create)
trap 'docker volume rm "$volume"' EXIT
run=(docker run --rm --network none --read-only -v "$volume:/data" "$image")
code=0
"${run[@]}" || code=$?
test "$code" = 70
code=0
"${run[@]}" --healthcheck || code=$?
test "$code" = 1
builder=$(awk 'NR==2 {print $2}' "Containerfile.${1#slopbot-}")
docker run --rm --network none --read-only -v "$volume:/data" --user 65532:65532 "$builder" \
  sh -ec 'test "$(stat -c %u:%g /data)" = 65532:65532
          if test "$1" = slopbot-matrix; then test -w /data/matrix; fi
          touch /data/heartbeat' sh "$1"
"${run[@]}" --healthcheck
