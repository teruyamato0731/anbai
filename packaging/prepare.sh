#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo"
case "$(uname -m)" in
    x86_64) arch=amd64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) echo "Prepare on a native AMD64 or ARM64 host." >&2; exit 2 ;;
esac
if [[ $(git branch --show-current) != main || -n $(git status --porcelain) ]]; then
    echo "Release preparation requires a clean main checkout." >&2
    exit 2
fi
git fetch origin main
commit=$(git rev-parse HEAD)
if [[ $commit != "$(git rev-parse FETCH_HEAD)" ]]; then
    echo "Local main does not match the fetched remote main." >&2
    exit 2
fi

version=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "Expected a stable release version in Cargo.toml." >&2
    exit 2
fi
notes="packaging/release-notes/v$version.md"
if [[ ! -f $notes ]]; then echo "Missing release notes: $notes" >&2; exit 2; fi
out="$repo/target/release-packages/v$version"
mkdir -p -- "$(dirname "$out")"
mkdir -- "$out" # Refuse to overwrite any existing preparation.

prepare_distro() {
    local distro=$1 image=$2 archive dir log
    archive="anbai-$version-ros-$distro-linux-$arch.tar.gz"
    dir="$out/$distro"
    log="$out/$distro.log"
    printf 'Building and testing %s (log: %s)\n' "$distro" "$log"
    if ! bash packaging/build.sh "$distro" "$image" "$dir" > "$log" 2>&1 ||
       ! bash packaging/verify.sh "$dir" >> "$log" 2>&1; then
        tail -n 50 "$log" >&2
        echo "Preparation failed; inspect $log before retrying in a fresh output directory." >&2
        return 1
    fi
    python3 - "$dir/build-info.json" "$version" "$distro" "$commit" "$arch" <<'PY'
import json
import sys
from pathlib import Path

path, version, distro, commit, arch = sys.argv[1:]
info = json.loads(Path(path).read_text())
expected = {"version": version, "ros_distribution": distro, "architecture": arch,
            "source_commit": commit}
for key, value in expected.items():
    if info.get(key) != value:
        raise SystemExit(f"Candidate {key} mismatch: {info.get(key)!r} != {value!r}")
PY
    (cd "$dir" && sha256sum -c archive.sha256)
    cp -- "$dir/$archive" "$out/$archive"
}

prepare_distro jazzy ros:jazzy-ros-base-noble
prepare_distro lyrical ros:lyrical-ros-base-resolute
if [[ $(git rev-parse HEAD) != "$commit" || -n $(git status --porcelain) ]]; then
    echo "Checkout changed during preparation." >&2
    exit 1
fi
(
    cd "$out"
    sha256sum "anbai-$version-ros-jazzy-linux-$arch.tar.gz" \
              "anbai-$version-ros-lyrical-linux-$arch.tar.gz" > SHA256SUMS
    sha256sum -c SHA256SUMS
)
printf '%s\n' "$commit" > "$out/source-commit"
cp -- "$notes" "$out/release-notes.md"
printf '\nPrepared v%s from %s\nAssets and notes: %s\nNo tag or release was created.\n' "$version" "$commit" "$out"
