# anbai

anbai (塩梅) is a ROS 2 parameter tool. It inspects the live ROS graph,
reads node parameters, compares YAML to live parameters, and can preview a local YAML scalar edit without saving it.
It can explicitly apply validated typed YAML values to an existing node. It can also save validated live scalar and array values back to an existing YAML file. It does not require a companion node on the target.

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

## Development formatting

Use the pinned Rust toolchain's formatter: `cargo fmt --all`.
CI runs `cargo fmt --all -- --check` before building and testing.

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
The small private C bridge is used only for the native YAML parser and is compiled against the installed ROS headers;
a standard C compiler and archiver are required. File replacement uses the already resolved `rustix` crate directly. No new ROS distribution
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
Use only on the intended node, when changing its parameters is safe. The apply command never modifies files; there is no automatic sync.


## Save live values to an existing YAML file

```sh
# Show old/new values, ask for confirmation (default: no).
./target/debug/anbai save robot.yaml /robot/controller
# Validate and preview without saving.
./target/debug/anbai save robot.yaml /robot/controller -n
# Apply the same validated plan without asking.
./target/debug/anbai save robot.yaml /robot/controller -y
```

The long options are `--dry-run` and `--yes`; rules are identical to apply.
Save does not call a ROS set service. Each existing file parameter must have
a live value of the same ROS type; live-only parameters are ignored. Changed
scalars must use the preview subset (canonical decimal, boolean, or
same-style single-line quoted strings). Nonempty boolean, integer, double and
string arrays of unchanged length can also be saved: only the changed elements'
scalar spans are replaced, preserving surrounding YAML, comments and quoting
style in both flow and block sequences. Changed elements must use the same
scalar subset as above (including quoted strings); unchanged elements need
not be rewritten. Flow and block arrays can also change length. The save
operation preserves existing tokens and item comments where possible; if a
sequence must be rewritten, comments inside that array may be removed.
The CLI and TUI warn before confirming a length change. Comments outside
the affected array are preserved. Empty arrays, byte arrays, new parameters
and type changes are not supported. The native parser must reproduce all
desired typed values, including signed zero and unchanged parameters and
other exact nodes.
An empty plan does not replace the file.

This first Linux implementation requires an existing bounded regular file
owned by the effective user, with one hard link, owner write permission,
ordinary mode and no extended attributes (including ACLs). The immediate
parent must be user-owned and not writable by group or others. Final file
and immediate parent symlinks are refused. The source is read once before
discovery, its identity and bytes are rechecked before replacement, and the
live values are rechecked before committing. The candidate is written to an
exclusive same-directory temporary file with matching owner/group/mode,
flushed, fsynced, atomically renamed over the source and the directory
fsynced. A directory sync failure after rename reports that replacement is
visible but durability is unknown. Do not retry automatically. Errors before
rename leave the source unchanged; a process crash can leave a temporary file.

Atomic replacement prevents a partial file, not conflicts with independent
writers. Neither ROS observations nor the final source check and rename
constitute compare-and-swap. A concurrent editor, directory movement or
node change after the last check can still race. Do not simultaneously edit
or replace the file while saving. An existing open descriptor can continue
to refer to the previous inode. No autosync, watcher, crash-recovery,
multi-file or nonlocal filesystem guarantee is provided.

## Interactive comparison and explicit sync

```sh
./target/debug/anbai tui robot.yaml /robot/controller
# Or choose a node from the file inside the TUI:
./target/debug/anbai tui robot.yaml
# Or select an explicit set of files:
./target/debug/anbai tui --file robot.yaml --file sensors.yaml
```

The TUI uses the same exact-selector, typed snapshots and comparison semantics
as `compare`. It requires an interactive terminal. The first read starts
automatically. Use `1` (files), `2` (nodes), and `3` (parameters) to focus panels;
`Tab` / Shift-Tab cycle available panels. With a small viewport, only the focused
panel is shown; a single file with a single node keeps the parameter-only layout.
Move the cursor with arrows or j/k, then Space (or Enter) to select a file or node.
A mouse click focuses and highlights a row; the wheel moves the cursor or scrolls
a read-only panel. Clicks do not change the active file/node or confirm a write.
With multiple files, the selected file and exact YAML node form one target;
files are not merged and a repeated node name in different files remains a
separate target. Optional `--node` selects the initial node in the first file.
Selecting a file reads its YAML nodes, not the live graph. Each apply/save
targets exactly one file and node. Changing the pair discards the previous snapshot
and reads the new target;
it does not write to ROS or YAML. Press `r` to read a fresh snapshot,
`d` to show only differences,
arrow keys or `j`/`k` to select, `Enter` to inspect the selected parameter,
and `q` or Ctrl-C to quit. Parameter details show the name, status, both types
and values, including absent and not-set values separately. Scroll with `j`/`k`
or the arrow keys, and close with `Enter` or Esc. This is a read-only view of
the current snapshot; it cannot start writes or refresh. Very large names or
values are marked as truncated beyond 32 KiB per item. Press `?` for a
read-only keyboard and status-symbol guide; scroll with `j`/`k` or the arrow
keys and close with `?` or Esc. The guide cannot initiate writes. File and live values
are shown together with a status marker before the parameter name: `=` same,
`*` different, `!` type
mismatch, `↑` file only, `↓` live only. A refresh runs off the terminal
thread, and retains the previous snapshot while reading or on failure, explicitly
marked stale. Preparing a sync keeps the comparison visible and replaces the
shortcuts with a loading indicator until the confirmation is ready. The read
is not an atomic snapshot. There is no automatic refresh
or synchronization and no per-parameter edit control.

- In the parameters panel, press `a` to prepare Apply (File YAML → Live ROS) or `s` to prepare Save
  (File YAML ← Live ROS). The worker reads a fresh typed plan of **all** file
  parameters, not just filtered or selected rows, and displays the direction,
  exact target and before/after values; scroll with j/k or arrows.
- Only a deliberate `Enter` or `y` key on the rendered confirmation screen
  confirms; `n` or Escape cancels. Keys queued during preparation and repeat
  events do not confirm. An invalid or empty plan cannot write.
  After confirmation the same CLI atomic execution paths and type constraints
  apply. Apply additionally refuses if file bytes or identity changed since
  the TUI preview; Save uses its existing strict source checks and atomic
  same-directory replacement. A changed live value refuses either direction.
- One worker runs at a time. A confirmed write cannot be cancelled by quitting;
  wait for its reported result. After a successful write, the comparison is refreshed once automatically.
  After an error or an unknown outcome, press `r` before preparing a new plan. An unknown outcome is not a cancellation and
  no automatic retry or rollback is attempted. Race windows and the lack of
  compare-and-set still apply. Use disposable fixtures first.

Press `e` from the idle comparison to open the YAML file in an external editor.
The first nonempty `VISUAL` or `EDITOR` command is used (default: `vi`).
For a graphical editor, configure it to wait until the file is closed, for
example `EDITOR='code --wait'`. The TUI restores the terminal while the editor
runs and reads a fresh snapshot when it exits, including on nonzero exit.
Editing does not apply any values to ROS; use an explicit Apply afterward.
From the parameter detail panel (Enter), press `e` to open the YAML at the
selected parameter's value (the first item for arrays). Simple nano, vim/nvim,
emacs/emacsclient and VS Code/VSCodium commands (including flags such as
`EDITOR='code --wait'`) receive a line and column. Generic vi, or a nano/Emacs
line prefix containing tabs or non-ASCII characters, uses line-only navigation
rather than guessing the editor's display column. The current YAML source is read
at launch, including exact node and nested parameter keys. If the source location
is absent or the configured editor does not support this jump, the whole file
is opened instead. After the editor closes, the comparison is refreshed and
the selected parameter is retained if it still exists. The shortcut is
unavailable in confirmation/help panels or during an in-flight operation.

If quitting during a read, terminal restoration precedes waiting for the
bounded current read to finish. The supported ROS distributions/platform remain
Jazzy/Lyrical AMD64. Ratatui and Crossterm are used for terminal rendering and
input.

To try both directions without hardware, see the [disposable Docker demo](examples/docker/README.md) (no host ROS 2 or Rust required), or the [native demo](examples/README.md).
