#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then echo "Usage: $0 OUTPUT_DIR" >&2; exit 2; fi
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
out=$(cd -- "$1" && pwd)
cd "$out"
arch=$(python3 -c 'import json; print(json.load(open("build-info.json"))["architecture"])')
case "$arch:$(uname -m)" in
    amd64:x86_64|arm64:aarch64|arm64:arm64) ;;
    *) echo "Candidate architecture does not match native host" >&2; exit 2 ;;
esac
sha256sum -c archive.sha256
archive=$(awk '{print $2}' archive.sha256)
tar -xzf "$archive"
root=${archive%.tar.gz}
cp "$root/anbai" anbai
python3 -c 'import hashlib,json; assert hashlib.sha256(open("anbai","rb").read()).hexdigest() == json.load(open("build-info.json"))["executable_sha256"]'
python3 -B - "$repo" "$arch" <<'PYVERIFY'
import sys
from pathlib import Path
sys.path.insert(0, str(Path(sys.argv[1]) / "packaging"))
from release_package import validate_elf_architecture
validate_elf_architecture(Path("anbai"), sys.argv[2])
PYVERIFY
sha256sum anbai > binary.sha256
cat ros-image binary.sha256 archive.sha256 build-info.json
cat license-inventory.json
find "$root/THIRD_PARTY/ros" -name copyright -type f -print -exec cat {} \;

image=$(cat ros-image)
[[ $(docker image inspect --format "{{.Architecture}}" "$image") == "$arch" ]]
docker run --rm --platform "linux/$arch" --network none \
    -v "$out/anbai:/anbai:ro" "$image" bash -ec '
        set -o pipefail
        ldd /anbai | tee /tmp/anbai-ldd
        if grep -F "not found" /tmp/anbai-ldd; then exit 1; fi
        ROS_DOMAIN_ID=invalid /anbai --version
        /anbai --help
    '

run_fixture() {
    local domain=$1
    shift
    docker run --rm --platform "linux/$arch" --network none -e "ROS_DOMAIN_ID=$domain" \
        -e ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST \
        -v "$out/anbai:/anbai:ro" -v "$repo/tests:/tests:ro" \
        -v "$repo/examples:/examples:ro" "$image" timeout --kill-after=5 200 "$@"
}
run_fixture 81 bash /tests/smoke.sh
run_fixture 82 bash /tests/compare.sh
run_fixture 83 bash /tests/apply.sh
run_fixture 84 python3 /tests/save.py
run_fixture 85 python3 /tests/tui.py
run_fixture 86 python3 /tests/tui_write.py
run_fixture 87 python3 /tests/demo.py
run_fixture 88 bash /tests/preview.sh
