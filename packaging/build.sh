#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "Usage: $0 {jazzy|lyrical} ROS_IMAGE OUTPUT_DIR" >&2
    exit 2
fi
distro=$1
image=$2
case "$(uname -m)" in
    x86_64) arch=amd64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) echo "Unsupported native host architecture" >&2; exit 2 ;;
esac
if [[ ${EXPECTED_ARCH:-$arch} != "$arch" ]]; then
    echo "Runner architecture does not match EXPECTED_ARCH=$EXPECTED_ARCH" >&2; exit 2
fi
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
python3 -B packaging/test_release_prepare.py
python3 -B packaging/test_prepare_image.py

docker pull --platform "linux/$arch" "$image"
[[ $(docker image inspect --format "{{.Architecture}}" "$image") == "$arch" ]]
docker image inspect --format '{{index .RepoDigests 0}}' "$image" > "$out/ros-image"
docker build --platform "linux/$arch" --build-arg ROS_IMAGE="$(cat "$out/ros-image")" \
    -f .github/ci/Dockerfile -t anbai-release-builder .
# Build the recorded commit rather than copying the working directory and ignored files.
git archive "$source_commit" | docker run --rm -i --platform "linux/$arch" \
    -e "TARGET_ROS=$distro" -e "TARGET_ARCH=$arch" -e "SOURCE_COMMIT=$source_commit" \
    -v "$out:/out" anbai-release-builder bash -ec '
        mkdir /tmp/anbai
        tar -xf - -C /tmp/anbai
        cd /tmp/anbai
        bash packaging/build-in-container.sh
    '
