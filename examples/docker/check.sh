#!/usr/bin/env bash
set -euo pipefail
docker build -f examples/docker/Dockerfile -t anbai-demo .
bash examples/docker/test-image.sh anbai-demo
