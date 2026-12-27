#!/usr/bin/env bash
set -euo pipefail

tag=${1:?registry tag}
image=${2:?registry image}
arch=${3:?architecture}
tested_id=${4:?tested image ID}
output=${5:?digest file}

# Push the image that passed the PTY tests, never a newly built image.
test "$(docker image inspect --format '{{.Id}}' "$tag")" = "$tested_id"
test "$(docker image inspect --format '{{.Architecture}}' "$tag")" = "$arch"
result=$(docker push "$tag")
printf '%s\n' "$result"
digest=$(sed -nE 's/^.* digest: (sha256:[0-9a-f]{64}) size: [0-9]+$/\1/p' <<< "$result")
[[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]]

# The classic image store uses the config digest as ID; the containerd
# image store uses the manifest digest. Require a single image manifest
# and exact identity in either representation (never accept an index).
docker buildx imagetools inspect --raw "$image@$digest" |
    jq -e --arg id "$tested_id" --arg digest "$digest" '
        .schemaVersion == 2 and
        (.config.digest | type == "string" and test("^sha256:[0-9a-f]{64}$")) and
        (.layers | type == "array" and length > 0) and
        (.config.digest == $id or $digest == $id)
    '
printf '%s\n' "$digest" > "$output"
