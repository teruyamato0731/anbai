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

# OCI manifest config digest must equal the tested local image ID.
docker buildx imagetools inspect --raw "$image@$digest" |
    jq -e --arg id "$tested_id" '.config.digest == $id'
printf '%s\n' "$digest" > "$output"
