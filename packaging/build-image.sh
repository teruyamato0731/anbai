#!/usr/bin/env bash
set -euo pipefail
if [[ $# -ne 7 ]]; then
    echo "Usage: $0 ARCHIVE CHECKSUMS VERSION COMMIT DISTRO ARCH IMAGE_TAG" >&2
    exit 2
fi
archive=$1 checksums=$2 version=$3 commit=$4 distro=$5 arch=$6 tag=$7
case "$arch:$(uname -m)" in
    amd64:x86_64|arm64:aarch64|arm64:arm64) ;;
    *) echo "Expected native architecture: $arch" >&2; exit 2 ;;
esac
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
temp=$(mktemp -d)
container=
cleanup() {
    if [[ -n "$container" ]]; then docker rm -f "$container" >/dev/null; fi
    rm -rf -- "$temp"
}
trap cleanup EXIT
python3 -B "$repo/packaging/prepare_image.py" "$archive" "$checksums" "$temp/context" \
    "$version" "$commit" "$distro" "$arch" > "$temp/info.json"
ros_image=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["ros_image"])' "$temp/info.json")
docker build --platform "linux/$arch" -f "$repo/packaging/Dockerfile" \
    --build-arg VERSION="$version" --build-arg SOURCE_COMMIT="$commit" \
    --build-arg ROS_DISTRO="$distro" -t "$tag" "$temp/context"
test "$(docker image inspect --format '{{.Architecture}}' "$tag")" = "$arch"
# The scratch image is a carrier only. Inspect its contents without running it.
container=$(docker create --platform "linux/$arch" "$tag" /anbai)
docker cp "$container:/anbai" "$temp/anbai"
docker cp "$container:/usr/share/doc/anbai" "$temp/notices"
cmp "$temp/context/anbai" "$temp/anbai"
diff -r "$temp/context/notices" "$temp/notices"
docker rm "$container" >/dev/null
container=
# Exercise COPY --from in the exact ROS base used to build the archive.
docker pull --platform "linux/$arch" "$ros_image"
docker build --platform "linux/$arch" -t anbai-carrier-smoke:local -f - "$temp/context" <<DOCKERFILE
FROM $tag AS carrier
FROM $ros_image
COPY --from=carrier /anbai /usr/local/bin/anbai
COPY --from=carrier /usr/share/doc/anbai/ /usr/share/doc/anbai/
DOCKERFILE
docker run --rm --platform "linux/$arch" --network none anbai-carrier-smoke:local bash -ec '
    set -o pipefail
    ldd /usr/local/bin/anbai | tee /tmp/anbai-ldd
    if grep -F "not found" /tmp/anbai-ldd; then exit 1; fi
    ROS_DOMAIN_ID=invalid anbai --version
    anbai --help
    test -s /usr/share/doc/anbai/LICENSE
    test -s /usr/share/doc/anbai/LICENSE-INVENTORY.json
'
