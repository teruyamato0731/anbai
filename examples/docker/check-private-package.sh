#!/usr/bin/env bash
set -euo pipefail
image=${1:?Fully qualified GHCR image name required}
# Verify precisely the repository that the workflow will publish.
if [[ ! "$image" =~ ^ghcr\.io/[a-z0-9][a-z0-9-]*/[a-z0-9][a-z0-9._-]*$ ]]; then
    echo "Expected an untagged lowercase GHCR image name" >&2
    exit 1
fi
scope="repository:${image#ghcr.io/}:pull"
response=$(mktemp)
trap 'rm -f -- "$response"' EXIT
# The registry's anonymous pull authorization endpoint, rather than the
# Packages REST API (which can require authentication even for public records).
status=$(curl -sS --max-time 20 -o "$response" -w '%{http_code}' \
    --get --data-urlencode 'service=ghcr.io' --data-urlencode "scope=$scope" \
    'https://ghcr.io/token')
case "$status" in
    401|403)
        if jq -e 'any(.errors[]?; .code == "DENIED" or .code == "UNAUTHORIZED")' "$response" >/dev/null; then
            echo "Anonymous GHCR pull denied (HTTP $status)"
            exit 0
        fi
        ;;
esac
echo "Unable to verify anonymous GHCR pull denial (HTTP $status); refusing publication" >&2
exit 1
