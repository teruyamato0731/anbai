# anbai

anbai (塩梅) is a ROS 2 parameter tool. It inspects the live ROS graph,
reads node parameters, and can preview a local YAML scalar edit without saving it.
It does not set parameters, write YAML, or require a companion node on the target.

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

## Preview a YAML edit without saving

```sh
./target/debug/anbai preview robot.yaml /robot/controller nested.kp 2.5
./target/debug/anbai preview robot.yaml /robot/controller label '"new label"'
```

The last argument is one YAML scalar token, not an arbitrary string or
expression. Preserve the original quote style. The command prints a
human-readable line diff only. It does not start a ROS node, contact the live
ROS graph, modify the input file, or apply a parameter. Private temporary
copies are used for input and candidate type checks.

The first supported subset is a single UTF-8 file (up to 1 MiB) with exact
fully qualified node selectors and uniquely identified existing parameters.
Plain canonical decimal numbers, `true`/`false`, and single-line quoted
strings can be edited. The preview refuses type changes, no-op edits,
wildcards, duplicate or ambiguous flattened origins, anchors, aliases,
directives, and explicit tags. Nonempty supported arrays may be present as
unrelated values, but array edits are not supported. Other forms may be
refused even if ROS loads them. No generalized YAML or multi-file support
is claimed.

The source tree and byte spans come from oneyaml; the installed
`rcl_yaml_param_parser` supplies ROS's typed values. The candidate is checked
against the entire original parameter map, including other exact nodes.
The small private C bridge is compiled against the installed ROS headers;
a standard C compiler and archiver are required. No new ROS distribution
or platform support is implied.

