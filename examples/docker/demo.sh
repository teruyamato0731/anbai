#!/usr/bin/env bash
set -euo pipefail

if (( $# > 1 )); then
    echo "Usage: anbai-demo [sync|statuses]" >&2
    exit 2
fi
case "${1:-sync}" in
    sync) fixture=robot.yaml ;;
    statuses) fixture=robot-statuses.yaml ;;
    *) echo "Usage: anbai-demo [sync|statuses]" >&2; exit 2 ;;
esac

# Only a parameter-only fixture in a dedicated ROS domain and disposable copy.
# Run this container without a network or host mounts (see README).
export ROS_DOMAIN_ID=137
export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST
work=$(mktemp -d)
export ROS_HOME="$work/ros"
node_pid=""
cleanup() {
    if [[ -n "$node_pid" ]]; then
        kill "$node_pid" 2>/dev/null || true
        wait "$node_pid" 2>/dev/null || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cp "/opt/anbai-demo/$fixture" "$work/robot.yaml"
python3 -u /opt/anbai-demo/demo_node.py > "$work/node.log" 2>&1 &
node_pid=$!
for ((i=0; i<100; i++)); do
    if grep -q '^ANBAI_DEMO_READY /anbai_demo/controller$' "$work/node.log"; then
        break
    fi
    if ! kill -0 "$node_pid" 2>/dev/null; then
        cat "$work/node.log" >&2
        exit 1
    fi
    sleep 0.1
done
if ! grep -q '^ANBAI_DEMO_READY /anbai_demo/controller$' "$work/node.log"; then
    cat "$work/node.log" >&2
    echo "Demo fixture did not start within 10 seconds" >&2
    exit 1
fi
if [[ "$fixture" == robot.yaml ]]; then
    cp /opt/anbai-demo/sensors.yaml "$work/sensors.yaml"
    anbai tui --file "$work/robot.yaml" --file "$work/sensors.yaml" --node /anbai_demo/controller
else
    anbai tui "$work/robot.yaml" /anbai_demo/controller
fi
printf '\n=== Final demo YAML (disposable) ===\n'
cat "$work/robot.yaml"
if [[ "$fixture" == robot.yaml ]]; then
    printf '\n=== Final sensors YAML (disposable) ===\n'
    cat "$work/sensors.yaml"
fi
