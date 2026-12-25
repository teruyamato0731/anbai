#!/usr/bin/env bash
set -euo pipefail

cargo build --locked --release
cargo metadata --locked --format-version 1 --filter-platform x86_64-unknown-linux-gnu > /tmp/cargo-metadata.json
python3 packaging/release_package.py /tmp/cargo-metadata.json target/release/build \
    target/release/anbai "$PWD" /out "$TARGET_ROS" "$(cat /out/ros-image)" "$SOURCE_COMMIT"
