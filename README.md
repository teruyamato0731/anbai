# anbai

anbai (塩梅) is a ROS 2 parameter tool. This first milestone only inspects the
live ROS graph and reads parameters. It does not set parameters, read or write
YAML, or require a companion node on the target.

## Build and run

Build separately for ROS 2 Jazzy (Ubuntu 24.04) and Lyrical (Ubuntu 26.04) on
AMD64. Use a sourced ROS environment that includes the generated Rust
interfaces; CI builds against the official ros-base images. Install the Rust
toolchain in `rust-toolchain.toml` and standard build tools first.

```sh
source /opt/ros/jazzy/setup.bash  # or /opt/ros/lyrical/setup.bash
cargo build --locked
./target/debug/anbai nodes
./target/debug/anbai fetch /robot/controller
```

Use the environment for the target ROS domain and discovery configuration.
`nodes` prints the node names seen within a two-second discovery window. An
empty list only means nothing was seen during that window. Use an exact fully
qualified name for `fetch`. It uses the standard ListParameters and
GetParameters services and prints one line per name: quoted name, type, and
value, separated by tabs. Strings are escaped on a single line.

```text
"gain"	double	1.25
"label"	string	"left wheel"
```

This is a human-readable preview, not a stable interchange format. A fetch is
not an atomic snapshot: parameters may change between listing and reading.
Multiple visible graph entries at the requested name are rejected, but the ROS
graph cannot prove that a name is unique. A node that does not expose
parameter services is not readable. Discovery and response failures go to
stderr with a nonzero exit status.

ARM64, other ROS 2 distributions, and additional middleware configurations
are not part of this milestone.
