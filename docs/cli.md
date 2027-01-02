# Command-line usage

Commands assume `anbai` is on your PATH; see [installation](installation.md).
All command targets use exact fully qualified node names. CLI comparison, Apply, Save, and the TUI effective view additionally support
ROS node selectors containing wildcards in YAML.

Use `anbai --version` (or `anbai -V`) to identify the installed version.
Like `--help`, it does not initialize the ROS graph.

## Discover nodes and fetch values

```sh
anbai nodes
anbai fetch /robot/controller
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

## Preview a YAML edit without saving

```sh
anbai preview robot.yaml /robot/controller nested.kp 2.5
anbai preview robot.yaml /robot/controller label '"new label"'
```

The last argument is one YAML scalar token, not an arbitrary string or
expression. Preserve the original quote style. The command prints a
human-readable line diff only. It does not start a ROS node, contact the live
ROS graph, modify the input file, or apply a parameter. Private temporary
copies are used for input and candidate type checks.

The supported subset is a single UTF-8 file (up to 1 MiB) with exact
fully qualified node selectors and uniquely identified existing parameters.
Plain canonical decimal numbers, `true`/`false`, and single-line quoted
strings can be edited. The preview refuses type changes, no-op edits,
wildcards, duplicate or ambiguous flattened origins, anchors, aliases,
directives, and explicit tags. Nonempty supported arrays may be present as
unrelated values, but array edits are not supported. Other forms may be
refused even if ROS loads them. The CLI accepts one file per command; the [TUI](tui.md) can open several
independent files.

The source tree and byte spans come from oneyaml; the installed
`rcl_yaml_param_parser` supplies ROS's typed values. The candidate is checked
against the entire original parameter map, including other exact nodes.
The small C bridge is used only for the native YAML parser and is compiled
against the installed ROS headers. File replacement uses `rustix`.

## Compare YAML with a live node

```sh
anbai compare robot.yaml /robot/controller
anbai compare robot.yaml /robot/controller --differences-only
```

The validated YAML subset is read with ROS's native types, then the node's
parameters are fetched with ListParameters and GetParameters. For read-only comparison, top-level absolute YAML node selectors may contain whole-token
`*` (one namespace/name token) or `**` (zero or more tokens).

```yaml
/**:
  ros__parameters:
    gain: 1.0
/robot/controller:
  ros__parameters:
    gain: 2.0
/robot/*:
  ros__parameters:
    enabled: true
```

Comparison uses rclcpp's public YAML parameter-map API to resolve selectors
against the concrete node name. For `/robot/controller`, matching selectors
contribute values in file order;
a later matching selector overrides the same parameter name (an exact selector
does not automatically take priority). If no selector matches, comparison
fails. Other restrictions remain, including plain keys, unique flattened
origins per selector, and no aliases or anchors. CLI Apply and Save use the same
native effective resolution as the TUI. Preview remains exact-selector only.
Ordinary Save never adds new selectors or keys and never modifies a shared
definition. Shared Save must explicitly identify one parameter and its
winning shared selector.


Output is sorted by name with four tab-separated fields:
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
anbai apply robot.yaml /robot/controller
# Inspect only; never send a write request.
anbai apply robot.yaml /robot/controller --dry-run
# Apply without asking, including from scripts.
anbai apply robot.yaml /robot/controller --yes
```

The same single-file YAML subset is used, including native wildcard resolution. All effective file parameters
must already exist on the live node with the same ROS type; a missing name,
NOT_SET or a type mismatch refuses the entire plan. Live-only parameters are
not included. Matching file values are omitted from the request. Add `--parameter NAME` to
restrict the entire plan and verification to one existing effective parameter.
The same option is available for Save.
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

The CLI rechecks the YAML source identity and bytes, and all corresponding
live parameter values immediately before sending. It refuses if either
changed since the initial plan. The graph can show duplicate
nodes but cannot establish permanent uniqueness.
The read, write and readback are separate service operations; ROS offers no
compare-and-set guarantee here. Another writer or node restart can intervene.
Use only on the intended node, when changing its parameters is safe. The apply command never modifies files; there is no automatic sync.

## Save live values to an existing YAML file

```sh
# Show old/new values, ask for confirmation (default: no).
anbai save robot.yaml /robot/controller
# Validate and preview without saving.
anbai save robot.yaml /robot/controller -n
# Apply the same validated plan without asking.
anbai save robot.yaml /robot/controller -y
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

Save requires an existing bounded regular file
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
to refer to the previous inode. No autosync, watcher, crash-recovery, multi-file transaction or nonlocal filesystem guarantee is provided.

## Explicit shared Save

```sh
anbai save robot.yaml /robot/controller --parameter gain --shared-selector '/robot/*' --dry-run
```

Ordinary CLI Save updates only existing, winning exact definitions (unlike the
TUI bulk Save, which explicitly skips shared parameters). If a changed
parameter has a shared origin, ordinary Save rejects the entire plan without
adding a new selector or key. Select a single exact-winning parameter with
`--parameter NAME` if appropriate.

To update an existing shared definition, explicitly provide both
`--parameter NAME` and `--shared-selector PATTERN` to `save`. The selector must
contain a whole-token wildcard and be the verified winning definition for the
concrete live target. Quote the pattern in the shell. The shared operation
cannot change more than one parameter, add keys, or write live ROS values.
It uses the same [bounded graph impact audit](tui.md#explicit-shared-selector-save)
and rechecks as the TUI, including future-node warnings and refusal on graph
or input drift. Inspect the audit with `--dry-run` before saving. Default
confirmation requires a terminal; `--yes` explicitly authorizes the requested
shared operation and still prints its audited scope before writing.
