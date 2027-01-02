#!/usr/bin/env bash
set -euo pipefail
image=${1:?registry image}
tag=${2:?release tag}
directory=${3:?digest directory}
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]

publish() {
    local distro=$1 amd64 arm64 exact
    amd64=$(cat "$directory/$distro-amd64.digest")
    arm64=$(cat "$directory/$distro-arm64.digest")
    [[ "$amd64" =~ ^sha256:[0-9a-f]{64}$ && "$arm64" =~ ^sha256:[0-9a-f]{64}$ && "$amd64" != "$arm64" ]]
    exact="$image:$tag-$distro"
    docker buildx imagetools create --tag "$exact" "$image@$amd64" "$image@$arm64"
    docker buildx imagetools inspect --raw "$exact" |
        jq -e --arg amd64 "$amd64" --arg arm64 "$arm64" '
          .manifests as $m |
          ($m | length) == 2 and
          ($m | any(.digest == $amd64 and .platform.os == "linux" and .platform.architecture == "amd64")) and
          ($m | any(.digest == $arm64 and .platform.os == "linux" and .platform.architecture == "arm64"))
        '
}
publish jazzy
publish lyrical
