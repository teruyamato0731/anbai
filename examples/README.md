# Try the interactive workflow

For a ready-to-run container without a host ROS 2 installation, see the
[Docker demo](docker/README.md).

This example is a parameter-only node. It does not control hardware. Use a
new temporary directory and an unused ROS domain, not your robot's domain.
Run in two local terminals, in the repository root. The build instructions
and supported ROS distributions are in the [installation guide](../docs/installation.md).
Use the same sourced ROS installation in both terminals.

Terminal 1:

```sh
source /opt/ros/jazzy/setup.bash  # or lyrical
export ROS_DOMAIN_ID=137   # choose an unused domain
export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST
python3 examples/demo_node.py
```

Terminal 2:

```sh
source /opt/ros/jazzy/setup.bash  # or lyrical
export ROS_DOMAIN_ID=137
export ROS_AUTOMATIC_DISCOVERY_RANGE=LOCALHOST
cargo build --locked
work=$(mktemp -d)
cp examples/robot.yaml "$work/robot.yaml"
./target/debug/anbai tui "$work/robot.yaml" /anbai_demo/controller
```

1. Three values differ; `retry_count` and both calibration parameters already agree. Select the long calibration description or sample array and press Enter to inspect its full name, type and value. Enter or Esc closes details. Press `d` to filter differences, `a` for Apply,
   and inspect the direction and all before/after values. Try `n` to cancel.
2. Press `a` again, `y` to confirm, wait for verification and automatic refresh. The parameters should now agree. The file has not changed.
3. Quit with `q` (or use a third terminal with the same environment). Change
   the **demo** live node using the standard ROS 2 CLI:
   `ros2 param set --no-daemon --spin-time 2.0 --timeout 5 /anbai_demo/controller gain 2.5`.
   Using direct discovery avoids a stale ROS daemon graph.
4. Open the TUI again (or press `r` when still open); press `s` for Save,
   inspect the reversed direction and new value, then `y` to confirm.
   Wait for automatic refresh and inspect the file; only the gain token changed, and the
   comment should remain intact.
5. Press `2` to focus Nodes, then use arrows and Space or Enter to select `/anbai_demo/drive` and compare its own `wheel_radius`. Apply and Save still affect just the selected node. Select the controller again to return.
6. Quit, stop the demo nodes with Ctrl-C, and remove the temporary directory
   when finished, if desired.

To inspect all comparison statuses, copy `examples/robot-statuses.yaml` instead
of `examples/robot.yaml`. It intentionally contains an undeclared parameter and
a type mismatch; apply and save must refuse the plan.

Anbai never writes on launch, filter, navigation, or refresh. Unknown or
rejected writes need inspection, not automatic retry. Do not apply/save to
a real robot until you understand and can safely evaluate the changes.
