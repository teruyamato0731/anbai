#!/usr/bin/env bash
set -euo pipefail
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export PATH="$tmp:$PATH"
export MANIFEST="sha256:$(printf 'a%.0s' {1..64})"
export CONFIG="sha256:$(printf 'b%.0s' {1..64})"
export OTHER="sha256:$(printf 'c%.0s' {1..64})"
cat > "$tmp/docker" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
    'image inspect')
        case "$4" in
            '{{.Id}}') printf '%s\n' "$TESTED_ID" ;;
            '{{.Architecture}}') printf 'amd64\n' ;;
            *) exit 2 ;;
        esac ;;
    'push repo:tag') printf 'tag: digest: %s size: 123\n' "$MANIFEST" ;;
    'buildx imagetools')
        if [[ ${INDEX:-0} == 1 ]]; then
            printf '{"schemaVersion":2,"manifests":[{"digest":"%s"}]}\n' "$CONFIG"
        else
            printf '{"schemaVersion":2,"config":{"digest":"%s"},"layers":[{}]}\n' "$CONFIG"
        fi ;;
    *) exit 2 ;;
esac
MOCK
chmod +x "$tmp/docker"
script="$repo/.github/actions/build-demo/push-image.sh"
for id in "$CONFIG" "$MANIFEST"; do
    TESTED_ID="$id" bash "$script" repo:tag repo amd64 "$id" "$tmp/digest"
    test "$(cat "$tmp/digest")" = "$MANIFEST"
    rm "$tmp/digest"
done
if TESTED_ID="$OTHER" bash "$script" repo:tag repo amd64 "$OTHER" "$tmp/digest"; then
    echo "Unexpectedly accepted unrelated image" >&2; exit 1
fi
if INDEX=1 TESTED_ID="$MANIFEST" bash "$script" repo:tag repo amd64 "$MANIFEST" "$tmp/digest"; then
    echo "Unexpectedly accepted image index" >&2; exit 1
fi
[[ ! -e "$tmp/digest" ]]
echo "DEMO_PUSH_IDENTITY_PASS"
