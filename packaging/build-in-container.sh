#!/usr/bin/env bash
set -euo pipefail

case "$TARGET_ARCH:$(uname -m)" in
    amd64:x86_64) target=x86_64-unknown-linux-gnu ;;
    arm64:aarch64|arm64:arm64) target=aarch64-unknown-linux-gnu ;;
    *) echo "Unexpected native container architecture" >&2; exit 2 ;;
esac
cargo build --locked --release
cargo metadata --locked --format-version 1 --filter-platform "$target" > /tmp/cargo-metadata.json
python3 packaging/release_package.py /tmp/cargo-metadata.json target/release/build \
    target/release/anbai "$PWD" /out "$TARGET_ROS" "$TARGET_ARCH" "$(cat /out/ros-image)" "$SOURCE_COMMIT"
