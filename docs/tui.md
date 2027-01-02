# Interactive comparison and explicit sync

```sh
anbai tui robot.yaml /robot/controller
# Or choose a node from the file inside the TUI:
anbai tui robot.yaml
# Or select an explicit set of files:
anbai tui --file robot.yaml --file sensors.yaml
```

The TUI uses the same typed snapshots and
[comparison semantics](cli.md#compare-yaml-with-a-live-node) as `compare`.
It requires an interactive terminal. The first read starts automatically.

## Navigation

| Key | Action |
| --- | --- |
| `1` / `2` / `3` | Focus Files / Nodes / Parameters |
| Tab / Shift-Tab | Cycle available panels |
| Up / Down or `k` / `j` | Move the cursor or scroll |
| Space / Enter | Select the highlighted file or node |
| Enter (parameters) | Inspect the highlighted parameter |
| `v` (details) | Toggle stacked / side-by-side layout |
| `d` | Toggle differences only |
| `/` | Find parameter names |
| `n` / `N` | Next / previous match |
| `r` | Refresh the current target |
| `e` | Open the external editor |
| `:` | Run a shell command |
| `a` / `s` (parameters) | Prepare Apply / Save for all file parameters |
| Shift+S (wildcard parameter list) | Review Save of all winning exact and shared definitions |
| `a` / `s` (details) | Prepare Apply / Save for this different parameter only |
| `?` | Keyboard help and status symbols |
| `q` / Ctrl-C | Quit when no confirmed write is in flight |

With a small viewport, only the focused panel is shown; a single file with a
single node keeps the parameter-only layout. Mouse clicks focus and highlight
a row; the wheel moves the cursor or scrolls a read-only panel. Clicks do not
change the active file/node or confirm a write.

With multiple files, the active file and concrete node name form one target.
Files are not merged and a repeated node name in different files remains a
separate target. Optional `--node` selects the initial node in the first file.
Selecting a file reads its exact YAML node names, not the live graph. Changing the pair
discards the previous snapshot and reads the new target without writing.

## Wildcard selectors (Node only)

Use the ordinary TUI command with a concrete node name, even if that node
does not have an exact selector in the file:

```sh
anbai tui shared.yaml /robot/controller
anbai tui --file robot.yaml --file shared.yaml --node /robot/controller
```

When the file includes ROS wildcard selectors, the TUI automatically shows
**Effective YAML** and marks the comparison **Node only**. It uses the same
rclcpp resolution as the CLI [compare](cli.md#compare-yaml-with-a-live-node)
command, including declaration order and later overrides.
Parameter details show **Defined by** with the last contributing selector,
including when multiple selectors supply identical values. This attribution
is verified against the whole-file native resolver and the ordered source
syntax tree. If attribution cannot be verified, it is shown as **unknown**.
A shared wildcard definition may affect other current or future nodes;
knowing the source selector is not permission to edit it.

The Nodes panel lists concrete exact selectors from the file plus the active
concrete target; wildcard patterns are never selectable as node names. A
wildcard-only initial file requires an explicit concrete target. When selecting
a wildcard file from a multi-file workspace, the current concrete target is
retained. If no selector matches it, the comparison reports an error.

Apply resolves the effective values for the selected concrete node only.
Press `a` in the list for all effective parameters, or in details for a single
different parameter. Confirm the named live target and scope; the query does
not narrow the all-parameter scope. Apply uses the same typed atomic request
and source/live rechecks as exact-only files. A changed file mode or unknown
source attribution rejects the plan. The YAML is never changed and no request
is sent to other nodes.

Save (`s`) updates only existing parameters whose winning declaration is the
selected concrete node's exact selector, preserving unrelated source bytes.
It never adds selectors or parameters, reorders declarations, or changes a
shared value implicitly. An all-parameter TUI Save skips verified shared
definitions and explicitly lists skipped differences; only winning exact
definitions are updated. Unknown origins or invalid exact edits still refuse
the plan. Select an exact-winning
parameter in the detail view to save it individually. Use the editor outside
anbai to explicitly restructure the YAML, or use Shared Save below to edit
the existing winning shared definition.

The entire typed selector map and selector order are validated for the
candidate, followed by native effective resolution and attribution for the
target. The existing source identity/byte and live rechecks, atomic replacement,
and confirmation apply. Shared definitions, other nodes' effective values,
and live ROS parameters remain unchanged. The external editor can open the YAML or jump to the current verified winning
definition. CLI Apply and Save use the same effective write plans; CLI Preview
remains exact-selector only.

### Explicit shared selector Save

From the details of a different, same-type parameter with a verified
winning **shared selector**, press `s` to review Shared Save. As with ordinary
Save, Enter or `y` confirms after the complete review; Esc or `n` cancels.
In the parameter list,
lowercase `s` is still exact-only; **Shift+S** reviews an explicit bulk Save
of all winning exact and shared definitions from the selected live node.
It operates on all effective file parameters regardless of search/filter.
No selectors or parameter keys are added. An invalid, missing, or
unverifiable parameter rejects the entire plan rather than writing a subset.
Single-parameter Shared Save is also available through [explicit shared CLI Save](cli.md#explicit-shared-save).

All TUI Save confirmations use the same compact before → after change list.
Ordinary Save identifies the file and selected node; differing shared
parameters that are skipped are listed together by selector, only when present.
For Shared Save, the compact confirmation groups changes by their winning
selector (with a short `[shared]` suffix only for wildcard definitions), including
the selected live node and file, each before → after value, visible affected
nodes, and overridden nodes when present. Bulk Save groups parameters with
identical selector and impact; different overrides are reported separately.
An exact selector identifies its sole affected node, so the list is not repeated.
For shared selectors, a nonzero unmatched count is shown without listing
unaffected nodes. These
are YAML effects on next load, not changes to running ROS parameters.
Future or undiscovered matching nodes may also use the new value. Scroll
to the end of the plan to enable confirmation if it does not fit.

The graph is a bounded DDS observation, not an inventory. Shared Save
rejects duplicate or invalid graph names, an incomplete/native provenance
audit, more than 128 visible nodes, ambiguous source edits, or changes to
the graph, source bytes, or selected live value between review and write.
No wildcard matcher is implemented independently; native rclcpp resolves
each concrete node before and after the complete candidate, not once per
parameter. A single-parameter Save changes one definition; bulk Save changes
only the reviewed existing winning definitions, preserving all other typed
values and selector order. All changes are committed in one atomic replacement,
with the normal source identity and live-value rechecks. There is no live ROS write, no automatic retry,
and no guarantee against changes racing after the final observation.

## Parameter comparison

Press `/` in the Parameters panel to find names by case-insensitive substring.
All parameters in the current view remain visible; matching names are highlighted
and the selection moves to the first match at or after the current row, wrapping
at the end. The query and match count appear above the table. Enter retains the
query; `n` / `N` move to the next / previous match with wraparound. Escape while
editing restores the previous query and selection. Backspace removes a character;
Ctrl+U clears the query. Press `/`, Ctrl+U, then Enter to clear highlighting.
The separate `d` differences-only view determines which rows can be found.
Find survives a refresh and resets when changing the active file or node.
While entering text, navigation and write shortcuts are disabled. Apply/Save
from the list still prepares **all** file parameters, independently of the find query.

| Marker | Status |
| --- | --- |
| `=` | Same |
| `*` | Different |
| `!` | Type mismatch |
| `↑` | File only |
| `↓` | Live only |

Parameter details show the name, status, both types and values, distinguishing
absent and not-set values. Open with Enter. On wide terminals, arrays and long
strings default to side-by-side comparison with headings visible while scrolling;
short scalars default to stacked values. Press `v` to switch the layout while
the detail panel is open. Narrow or short terminals keep the stacked view.
Scroll with arrows or j/k and close with Enter or Esc. Very large names or values are marked as truncated
beyond 32 KiB per item. The detail view can prepare a single-parameter confirmation or open the external
editor; it cannot write directly or refresh. Press `?` for the read-only keyboard guide;
scroll with arrows or j/k and close with `?` or Esc.

A refresh runs off the terminal thread and retains the previous snapshot
while reading or on failure, explicitly marked stale. Preparing a sync keeps
the comparison visible and replaces the shortcuts with a loading indicator.
A read is not an atomic snapshot. There is no periodic refresh or automatic
synchronization.

## Apply and Save

- In the parameters panel, press `a` to prepare Apply (File YAML → Live ROS) or `s` to prepare Save
  (File YAML ← Live ROS). The worker reads a fresh typed plan of **all** file
  parameters, not just filtered or selected rows, and displays the direction,
  exact target and before/after values in a centered confirmation dialog,
  leaving the comparison visible behind it. Scroll with j/k or arrows.
  Very narrow or short terminals use the full screen for the review.
- From the parameter detail screen (Enter), press `a` / `s` on a different
  same-type parameter to prepare an explicit **single-parameter** plan. The
  confirmation names that parameter as its scope. Other parameters, including
  unrelated type mismatches or missing live values, are not part of the write
  or live recheck. Missing or mismatched selected values are rejected on fresh
  preflight. Save still checks the whole YAML document, including unchanged
  values and source identity; Apply rechecks source identity and verifies only
  the requested value after the atomic call. Cancelling the dialog returns to
  the same parameter detail; a confirmed write returns to the refreshed
  comparison list. The Find query is never the write scope.
- Only a deliberate `Enter` or `y` key on the rendered confirmation screen
  confirms; `n` or Escape cancels. Keys queued during preparation and repeat
  events do not confirm. An invalid or empty plan cannot write.
  After confirmation the same CLI execution paths and constraints for
  [Apply](cli.md#apply-file-values-to-one-live-node) and [Save](cli.md#save-live-values-to-an-existing-yaml-file) apply. Apply additionally refuses if file bytes or identity changed since
  the TUI preview; Save uses its existing strict source checks and atomic
  same-directory replacement. A changed live value in the plan scope refuses either direction.
- One worker runs at a time. A confirmed write cannot be cancelled by quitting;
  wait for its reported result. After a successful write, the comparison is refreshed once automatically.
  A rejected read-only plan keeps the detail open and allows another action.
  If the YAML mode changed, or a confirmed write failed or has an unknown
  outcome, press `r` before preparing a new plan. An unknown outcome is not a cancellation and
  no automatic retry or rollback is attempted. Race windows and the lack of
  compare-and-set still apply. Use disposable fixtures first.

## External editor

Press `e` from the idle comparison to open the YAML file in an external editor.
The first nonempty `VISUAL` or `EDITOR` command is used (default: `vi`).
For a graphical editor, configure it to wait until the file is closed, for
example `EDITOR='code --wait'`. The TUI restores the terminal while the editor
runs and reads a fresh snapshot when it exits, including on nonzero exit.
Editing does not apply any values to ROS; use an explicit Apply afterward.
From the parameter detail panel (Enter), press `e` to open the YAML at the
selected parameter's value (the first item for arrays). In a wildcard file,
the current YAML is re-resolved with rclcpp at launch and the verified winning
selector is used; if its origin is unavailable, the editor opens the whole
file without guessing a location. Editing a shared declaration may affect
other current and future nodes on their next load. Simple nano, vim/nvim,
emacs/emacsclient and VS Code/VSCodium commands (including flags such as
`EDITOR='code --wait'`) receive a line and column. Generic vi, or a nano/Emacs
line prefix containing tabs or non-ASCII characters, uses line-only navigation
rather than guessing the editor's display column. The current YAML source is read
at launch, including exact, shared and nested parameter keys. If the source location
is absent or the configured editor does not support this jump, the whole file
is opened instead. After the editor closes, the comparison is refreshed and
the selected parameter is retained if it still exists. The shortcut is
unavailable in confirmation/help panels or during an in-flight operation.

## Terminal and platform

If quitting during a read, terminal restoration precedes waiting for the
bounded current read to finish. The supported ROS distributions/platform remain
Jazzy/Lyrical on Linux AMD64 and ARM64. Ratatui and Crossterm are used for terminal rendering and
input.

To try both directions without hardware, see the [disposable Docker demo](../examples/docker/README.md)
(no host ROS 2 or Rust required) or the [native demo](../examples/README.md).


## Shell commands

Press `:` to open a shell command prompt in an idle TUI. For instance,
enter `ros2 topic list` or `ros2 node info /robot/controller`. Edit with
arrows, Home/End, Backspace/Delete and Ctrl-U. Enter runs the typed command;
Esc cancels it. Multiline bracketed paste is rejected. The prompt is unavailable
during sync confirmation or an in-flight operation.

Anbai restores the terminal, invokes `$SHELL -c` (or `/bin/sh -c` if unset),
and leaves the output visible until you press Enter to return. The subprocess
inherits the original working directory and environment, including ROS
configuration. It may change files or live nodes just as a normal shell
command can; anbai does not sandbox or automatically approve those operations.
The TUI refreshes once after the command exits, and the exit status is shown.
Commands are not saved as history or interpolated with parameter values.
