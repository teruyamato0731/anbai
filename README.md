# anbai

anbai (塩梅) is a ROS 2 parameter tool. It inspects the live ROS graph,
reads node parameters, compares YAML to live parameters, and can preview a local YAML scalar edit without saving it.
It can explicitly apply validated typed YAML values to an existing node. It does not write YAML or require a companion node on the target.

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


## Compare YAML with a live node

```sh
./target/debug/anbai compare robot.yaml /robot/controller
./target/debug/anbai compare robot.yaml /robot/controller --differences-only
```

The same validated exact-selector YAML subset is read with ROS's native
types, then the node's parameters are fetched with ListParameters and
GetParameters. Output is sorted by name with four tab-separated fields:
quoted parameter name, comparison result, file type/value, live type/value.

```text
"enabled"	same	bool:true	bool:true
"gain"	different	double:1.0	double:1.25
"label"	type_mismatch	string:"yes"	bool:true
```

Use `--differences-only` to omit matching rows without changing comparison semantics.
Other statuses are `file_only` and `live_only`; absent values are shown as
`-`. Live-only parameters include node defaults such as `use_sim_time`.
An observed `not_set` type is distinct from an absent name. Supported
arrays are compared element by element, and finite doubles by exact bits
(including signed zero). An ordinary mismatch is a successful inspection,
not a command failure. Discovery, response and unsupported YAML errors
still fail without partial comparison output. This is not an atomic
snapshot; the live graph or values may change after reading. No settings
are changed and the command never writes its input file.

## Apply file values to one live node

```sh
# Show changes and ask for confirmation in a terminal (default: no).
./target/debug/anbai apply robot.yaml /robot/controller
# Inspect only; never send a write request.
./target/debug/anbai apply robot.yaml /robot/controller --dry-run
# Apply without asking, including from scripts.
./target/debug/anbai apply robot.yaml /robot/controller --yes
```

The same single-file, exact-selector YAML subset is used. All file parameters
must already exist on the live node with the same ROS type; a missing name,
NOT_SET or a type mismatch refuses the entire plan. Live-only parameters are
not included. Matching file values are omitted from the request.
`--dry-run` (`-n`) shows the proposed old/new values without writing.
By default a nonempty plan is shown and confirmation is requested only
when both stdin and stdout are terminals. Only an explicit `y` or `yes`
proceeds; an empty answer, EOF, other input or a noninteractive session
cancels with a nonzero status. Use `--yes` (`-y`) for unattended execution.
The two flags are mutually exclusive. An empty plan sends no request and
needs no confirmation.

After confirmation or with `--yes`, the CLI sends **one** SetParametersAtomically request to the
specified node, with typed values directly from the native ROS parser (not
`ros2 param load`). A successful service response is followed by GetParameters
for all file parameters; the command reports success only if they match.
A response rejection is reported, not retried. After a send attempt without
a confirmed response, the outcome is unknown: check with `compare` before
deciding whether to retry. No automatic rollback or retry is attempted,
including when an accepted update fails readback verification.

The CLI rechecks all file-parameter values immediately before sending and
refuses if they changed since the initial plan. The graph can show duplicate
nodes but cannot establish permanent uniqueness.
The read, write and readback are separate service operations; ROS offers no
compare-and-set guarantee here. Another writer or node restart can intervene.
Use only on the intended node, when changing its parameters is safe. Files
are never modified and there is no automatic sync.
