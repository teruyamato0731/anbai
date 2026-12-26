#!/usr/bin/env bash
set -euo pipefail

image=${1:?registry image}
commit=${2:?commit SHA}
directory=${3:?digest directory}
[[ "$commit" =~ ^[0-9a-f]{40}$ ]]
amd64=$(cat "$directory/amd64.digest")
arm64=$(cat "$directory/arm64.digest")
[[ "$amd64" =~ ^sha256:[0-9a-f]{64}$ && "$arm64" =~ ^sha256:[0-9a-f]{64}$ ]]
test "$amd64" != "$arm64"

verify_manifest() {
    docker buildx imagetools inspect --raw "$1" |
        jq -e --arg amd64 "$amd64" --arg arm64 "$arm64" '
          .manifests as $m |
          ($m | length) == 2 and
          ($m | any(.digest == $amd64 and .platform.os == "linux" and .platform.architecture == "amd64")) and
          ($m | any(.digest == $arm64 and .platform.os == "linux" and .platform.architecture == "arm64"))
        '
}

exact="$image:sha-$commit-lyrical"
docker buildx imagetools create --tag "$exact" "$image@$amd64" "$image@$arm64"
verify_manifest "$exact"

# Do not let an older run move the main preview tag backwards.
current=$(git ls-remote origin refs/heads/main | cut -f1)
if [[ "$current" == "$commit" ]]; then
    docker buildx imagetools create --tag "$image:main-lyrical" "$exact"
    verify_manifest "$image:main-lyrical"
else
    echo "main moved; exact commit image published, main-lyrical left unchanged."
fi
