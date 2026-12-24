#!/usr/bin/env bash
set -euo pipefail
image=${1:?Usage: bash examples/docker/test-image.sh IMAGE}
docker run --rm --network none -v "$PWD/tests:/tests:ro" \
    "$image" timeout --kill-after=5 100 python3 /tests/demo_image.py
docker run --rm --network none -v "$PWD/tests:/tests:ro" \
    "$image" timeout --kill-after=5 100 python3 /tests/demo_statuses.py
