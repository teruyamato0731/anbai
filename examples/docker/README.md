# Docker demo

Try anbai with ROS 2 Lyrical and a disposable parameter node, without
installing ROS 2 or Rust on your host.

The image supports Linux AMD64 and ARM64; Docker selects the matching image automatically.
Run the [demo image](https://github.com/teruyamato0731/anbai/pkgs/container/anbai-demo):

```sh
docker run --rm -it --network none --pull always ghcr.io/teruyamato0731/anbai-demo:main-lyrical
```

| Key | Action |
| --- | --- |
| `d` | Toggle differences |
| `Enter` | Inspect the selected parameter |
| `1/2/3` | Focus Files / Nodes / Parameters |
| `Tab` | Cycle panels |
| `e` | Edit the disposable YAML in nano |
| `a` | Apply YAML values to the node |
| `s` | Save existing exact definitions; in details, review a shared parameter explicitly |
| Shift+S | Review all exact and shared differences in the selected effective YAML |
| `Enter` / `y` | Confirm a proposed change |
| `Esc` / `n` | Cancel a proposed change |
| `?` | Keyboard help |
| `r` | Refresh |
| `q` | Quit |

The demo starts with fresh temporary files and prints the final YAML on exit.
No host mounts or ROS network access are required.

To run an exact commit, use the tag `sha-<full commit SHA>-lyrical`.
Multi-platform tags are available for commits after ARM64 support was added; older preview tags may be AMD64-only.

## Build locally

With [mise](https://mise.jdx.dev/) and Docker installed, run these from your checkout:

```sh
mise run demo        # build the current working tree and start the TUI
mise run demo:run    # reuse the previously built local image
mise run demo:check     # build and test without opening the TUI
mise run demo:statuses  # build and show all five comparison statuses
```

The normal demo includes a long calibration parameter name and string, plus
an integer sample array. Select either calibration row with the arrow keys and
press Enter to view its details; Enter or Esc returns to the comparison.
Both values match. By default, `robot.yaml` has a shared `gain: 1.0`
under `/anbai_demo/*`, inherited by the controller and sensors, and an
exact drive override of 0.75. The controller starts with three differences.
Inspect `gain` to see its definition, use `s` in the list to review only exact
changes, or Shift+S to review all three differences. The Shared Save review
lists affected controller/sensors and the overridden drive. Save changes
YAML only; Apply writes only to the selected live node.

Press `2` and select `/anbai_demo/drive` with Enter to try the exact override
and wheel radius; press `1` to select `sensors.yaml` and try a second YAML
file. Selecting `robot.yaml` again retains the sensors target, so its inherited
gain can also be inspected. Smaller terminals show one panel at a time. Press `e`
to try the bundled nano editor. Save with Ctrl+O, Enter and exit with
Ctrl+X (or exit without saving). The returned comparison is refreshed; no ROS write
occurs until you explicitly Apply. The statuses demo shows a matching
value, a different value, a type mismatch, a file-only value and a live-only
value. Apply/save are expected to reject the invalid plan in that scenario.
For an existing image, append `/usr/local/bin/anbai-demo statuses` to the Docker
run command.

Local builds use Docker's native platform (AMD64 or ARM64) by default.
The local image is separate from the registry image. No merge or push is needed.

The build uses Docker BuildKit cache mounts for downloaded Cargo crates and
compiled dependencies. Editing application source normally rebuilds anbai
without downloading and compiling unchanged dependencies again. Target caches
are separated by installed package versions and Rust toolchain (including host
architecture). The first build, a new builder, or cache eviction requires a
cold build. `demo:run` never rebuilds the image; use `demo` after source changes.
No ROS 2 or Rust installation on the host is required.

Without mise:

```sh
bash examples/docker/check.sh
docker run --rm -it --network none anbai-demo
```
