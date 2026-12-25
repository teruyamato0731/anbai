#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "Usage: $0 {jazzy|lyrical} ROS_IMAGE OUTPUT_DIR" >&2
    exit 2
fi
distro=$1
image=$2
case "$distro" in jazzy|lyrical) ;; *) echo "Unsupported ROS distribution: $distro" >&2; exit 2 ;; esac
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
mkdir -p -- "$3"
out=$(cd -- "$3" && pwd)
if [[ -n $(ls -A -- "$out") ]]; then
    echo "Output directory must be empty: $out" >&2
    exit 2
fi
cd "$repo"
if [[ -n $(git status --porcelain) ]]; then
    echo "Release candidate requires a clean checkout." >&2
    exit 2
fi
source_commit=$(git rev-parse HEAD)
python3 -B packaging/test_release_inventory.py
python3 -B packaging/test_release_package.py

docker pull --platform linux/amd64 "$image"
docker image inspect --format '{{index .RepoDigests 0}}' "$image" > "$out/ros-image"
docker build --platform linux/amd64 --build-arg ROS_IMAGE="$(cat "$out/ros-image")" \
    -f .github/ci/Dockerfile -t anbai-release-builder .
# Build the recorded commit rather than copying the working directory and ignored files.
git archive "$source_commit" | docker run --rm -i --platform linux/amd64 \
    -e "TARGET_ROS=$distro" -e "SOURCE_COMMIT=$source_commit" \
    -v "$out:/out" anbai-release-builder bash -ec '
        mkdir /tmp/anbai
        tar -xf - -C /tmp/anbai
        cd /tmp/anbai
        bash packaging/build-in-container.sh
    '
