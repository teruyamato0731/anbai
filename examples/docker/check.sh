#!/usr/bin/env bash
set -euo pipefail
docker build -f examples/docker/Dockerfile -t anbai-demo .
docker run --rm --network none -v "$PWD/tests:/tests:ro" \
    anbai-demo timeout --kill-after=5 100 python3 /tests/demo_image.py
