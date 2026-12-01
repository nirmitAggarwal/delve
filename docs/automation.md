# Commands & workflow automation

Delve's automation subsystem replaces the older "command folder / run command
set" concept with a reusable **command library** and a dependency-driven
**workflow engine** edited in a visual **Workflow Studio**. The legacy
`RunCommand` profiles are untouched: they keep working, and their instructions
are imported once into the new library (see [Legacy import](#legacy-import)).

Nothing in this subsystem is a placeholder. Every command, node kind, status and
control described below is implemented, and the engine is covered by automated
tests that do not need a display.

## Contents

- [Opening the Studio](#opening-the-studio)
- [Tour of the window](#tour-of-the-window)
- [Commands](#commands)
- [Workflows](#workflows)
- [Process safety](#process-safety)
- [Storage](#storage)
- [Testing](#testing)
- [Troubleshooting](#troubleshooting)
- [Verification status](#verification-status)
- [Current limitations](#current-limitations)

## Opening the Studio

Use **Sidebar → AUTOMATION → Commands & workflows**. The Studio is a separate
window, not a modal dialog, so it can stay open beside the file manager. It is
scoped to the folder in the active tab: that folder is the default working
directory for runs and the owner of any project-scope definitions you create
there.

Clicking the row again (or opening the Studio while it exists) presents the
existing window. Closing it drops the cached window; a running workflow keeps
executing and still writes its history.

For automated or headless checks, the environment variable
`DELVE_OPEN_AUTOMATION=1` opens the Studio immediately after Delve's main window
starts:

```bash
DELVE_OPEN_AUTOMATION=1 ./target/debug/delve
```

Delve's GTK application rejects unknown command-line options, so the environment
variable is the supported test hook rather than a `--automation` flag.

## Tour of the window

The window has three columns and a toolbar.

| Area | Contents |
| --- | --- |
| **Toolbar** | `New command`, `New workflow`, undo/redo, `Save`, `Validate`, `Run`, `Cancel run`. |
| **Library (left)** | Commands grouped by scope (built-in, global, project), then saved workflows, then the six most recent executions. |
| **Canvas (middle)** | Scrollable, draggable, zoomable graph. Node cards show kind icon, name, one-line detail, sequence number and live status. Bezier edges carry direction and condition. Tools above it: `Auto layout`, `Fit`, zoom in/out. Clicking empty canvas returns to the workflow settings. |
| **Inspector (right)** | The selected node's configuration and live execution detail. With nothing selected it configures the workflow itself. |

Keyboard: `Ctrl+Z` undoes a structural change, `Ctrl+Shift+Z` redoes it.
Dragging a node is undoable; typing in a text field is not part of undo history.
The title bar shows the workflow name with `•` while there are unsaved changes.

With no node selected, the inspector edits the workflow name, description,
workflow variables (`KEY=VALUE` lines), maximum parallel tasks, and offers
`Add node` plus `Delete this workflow`. Selecting a node switches the inspector
to that node; clicking empty canvas switches back. `Add node` is therefore
reachable at any time, which is what makes larger graphs editable.

With a node selected, the inspector edits:

- name and type;
- the type-specific payload: saved command, shell instructions, script path,
  subworkflow, or delay in milliseconds;
- working directory and timeout;
- failure policy;
- environment (`KEY=VALUE` lines);
- declared outputs (comma-separated names);
- dependencies, each with a condition toggle and a remove button, plus a
  dropdown to add another node as a dependency.

During a run the inspector also shows the node's status, exit code, duration,
captured output and, while a task is running, a `Cancel this task` button.

`Fit` and the zoom buttons scale the canvas between 0.5× and 1.8×; node drags
are divided by the current zoom so positions stay correct.

## Commands

A command has a stable UUID, name, description, scope, type (`shell` or
`script`), instructions, working directory, environment, declared inputs and
outputs, timeout, and timestamps.

### Scopes

| Scope | Availability | Storage |
| --- | --- | --- |
| **Built-in** | Every folder. Protected: cannot be edited or deleted. Clicking one duplicates it. | `commands/built-in/` |
| **Global** | Every folder. | `commands/global/` |
| **Project** | Only the folder it belongs to. | `commands/projects/<slug>-<hash>/` |

A project slug is the sanitised folder name plus an FNV-1a hash of the absolute
path, so two projects with the same name never share commands.

Built-ins are rewritten from code on every start with fixed UUIDs, which is what
allows shipped workflows to reference them across releases. Edits to a built-in
are impossible; `duplicate_command` copies it into a global or project command
with an `origin` reference and a `(copy)` suffix.

The shipped commands are:

| Name | Instructions | Notes |
| --- | --- | --- |
| Git: working tree status | `git status --short --branch` | |
| Git: recent commits | `git log --oneline -n 15` | |
| Disk usage of this folder | `du -sh .` | |
| Find large files | `find . -maxdepth 2 -type f -size +100M …` | |
| Count files by extension | `find . -maxdepth 1 … \| sort \| uniq -c` | |
| Remove build outputs | `rm -rf ./target ./build ./dist` | Marked destructive; requires confirmation at run time. |

Every built-in declares a `STDOUT` output, which exposes the whole captured
standard output to dependent workflow nodes.

### Creating and editing

`New command` opens a dialog with name, description, type, scope, shell
instructions, script path, working directory, timeout, and a destructive flag.
Saving validates that a name exists and that shell-type commands have
instructions. The dialog is also the place to delete a non-protected command,
after a confirmation.

## Workflows

A workflow is a DAG: nodes plus edges. Node positions are presentation data and
never affect scheduling. Definitions are JSON with a schema version and UUIDs.

### Node kinds

| Kind | Runs |
| --- | --- |
| **Command** | A command from the library, resolved by UUID at run start. |
| **Shell** | Arbitrary shell instructions through `/bin/sh -c`. |
| **Script** | An executable script file (validated to exist before the run starts). |
| **Subworkflow** | Another workflow, executed inline with the same scheduler. |
| **Delay** | A sleep, in milliseconds. |
| **Condition** | A shell test; its exit status selects the success or failure branch. |

An interactive `input` node is intentionally not implemented (see
[Current limitations](#current-limitations)).

### Edges and branching

Edges carry a condition:

- **On success** (the default, stored as `always`): the target is eligible once
  the source succeeded.
- **On failure**: the target is eligible once the source failed.

Together with a **Condition** node this implements branching: point the
condition's success edge at the happy path and its failure edge at the recovery
path. In the inspector, each incoming dependency has a button that toggles it
between *on success* and *on failure*, and a remove button. New dependencies are
added from the node dropdown at the bottom of the **DEPENDENCIES** section,
which rejects any connection that would create a cycle before it is stored.

The canvas draws on-failure edges in red and highlights edges whose source
satisfied them during a run.

### Validation

`Validate` (and every `Run`) checks for missing references, duplicate edges,
self-edges, empty instructions, missing scripts or subworkflows, nonexistent
working directories, invalid concurrency and cycles. Errors are reported before
any process is spawned.

### Scheduling and statuses

For each pending node the engine inspects every incoming edge. A node becomes:

- **Ready** when every incoming edge is resolved and at least one is satisfied;
- **Skipped** when every incoming edge is resolved and none is satisfied;
- **Pending** while any source is unresolved.

Ready nodes are launched while fewer than `max_concurrency` tasks run. Each node
gets its own thread, so parallelism is real, not interleaved shell calls.
Statuses shown on the cards are Pending, Ready, Running, Completed, Failed,
Skipped and Cancelled.

A merge node with two incoming edges therefore waits for both: it is not ready
until both sources are terminal, and it is skipped if neither edge was
satisfied.

### Failure policies

Each node chooses what a failure means for the rest of the run:

| Policy | Effect |
| --- | --- |
| **Continue other branches** (default) | Independent branches keep running; dependents of the failed node are skipped. |
| **Stop the whole workflow** | Running tasks are cancelled and nothing further is scheduled. |
| **Ignore and run dependents** | Dependents run as if the node succeeded, while the node stays visibly failed. |

### Data flow and placeholders

A node's declared outputs are parsed from `NAME=VALUE` lines on stdout, with
`STDOUT` available for the full captured output. Only a node's **direct
upstream dependencies** can see its outputs, so parallel branches never observe
each other by timing accident. Completed outputs are:

- substituted into dependent instructions as `{{NAME}}`;
- exported to child processes as `DELVE_OUT_NAME` and `DELVE_VAR_NAME`.

Workflow variables and node inputs are substituted the same way. Unknown
placeholders are left in place so typos surface in the output instead of
silently becoming empty strings.

Every task runs in its own process (no shared shell state) with its own process
group.

## Process safety

- Commands only start from an explicit **Run** action, after a confirmation that
  lists the node count, maximum parallelism and any destructive nodes.
- Nothing executes on selection, loading, import or navigation.
- Shell and condition nodes run through `/bin/sh -c`; script nodes run the file.
  Standard input is closed, standard output and error are captured.
- Each child gets its own process group. Cancellation and timeouts signal the
  group (`SIGTERM`, then `SIGKILL` after a short grace period), so helpers
  spawned by the command are stopped too.
- Output is capped at 512 KiB per node per stream; the pipe keeps draining so a
  runaway command cannot exhaust memory.
- There is no sudo, no privilege elevation and no sandbox claim. Commands run
  with the user's permissions.

## Storage

```
$XDG_DATA_HOME/delve/
├── commands/
│   ├── built-in/<uuid>.json
│   ├── global/<uuid>.json
│   ├── projects/<slug>-<hash>/<uuid>.json
│   └── legacy-imported.json
├── workflows/
│   ├── global/<uuid>.json
│   └── projects/<slug>-<hash>/<uuid>.json
└── history/<execution-uuid>/
    ├── execution.json
    └── logs/<node-uuid>.log
```

- Writes go to a temporary file and are renamed into place.
- Execution logs are never embedded in workflow definitions; history is pruned
  to the 100 most recent runs.
- `legacy-imported.json` records which `RunCommand` profiles have already been
  converted, so repeated starts never duplicate them.

### Legacy import

On startup, `settings.json`'s `commands` array is converted into shell commands:
`set -e` followed by one properly quoted line per step. Each imported profile id
is recorded in `commands/legacy-imported.json`, so repeated starts do not
duplicate anything. Profiles with a folder become project commands; the rest
become global commands. The original profile list is left untouched so the
legacy dialog keeps working.

## Testing

### Automated tests

```bash
cargo test
```

The suite has 34 tests, 30 of them for this subsystem:

| Area | Tests |
| --- | --- |
| Model | `ids_are_unique_and_uuid_shaped`, `workflow_json_round_trips`, `old_command_json_uses_defaults`, `duplicate_edges_are_rejected`, `removing_a_node_removes_its_edges` |
| Store | `slugs_are_safe_and_distinct`, `legacy_steps_become_shell_instructions`, `quoting_handles_spaces`, `builtins_are_protected_and_unique` |
| Graph | `layers_follow_dependencies`, `diamond_is_valid`, `cycle_is_detected`, `would_cycle_is_predictive`, `auto_layout_puts_parallel_nodes_in_one_column`, `labels_are_presentation_only` |
| Engine | `sequential_success`, `parallel_branches_overlap`, `merge_waits_for_all_branches`, `failure_skips_dependents`, `ignore_policy_runs_dependents`, `condition_node_branches_on_failure_edges`, `declared_outputs_are_parsed_and_substituted`, `dependency_outputs_reach_later_nodes`, `placeholder_rendering_leaves_unknown_keys`, `timeout_fails_the_node`, `cancel_marks_unstarted_nodes`, `subworkflow_runs_as_a_component`, `iso_time_formats_epoch` |
| UI helpers | `time_format_is_stable`, `node_status_css_classes_are_distinct` |

The engine tests execute real `/bin/sh` processes with real sleeps and assertions
about overlap, ordering and exit codes. They are the fastest way to check a
change to scheduling, cancellation or substitution.

### Building and launching

```bash
cargo build
./target/debug/delve
```

To keep a test run away from your real library, point the XDG directories at a
scratch directory:

```bash
mkdir -p /tmp/delve-test/{data,config,cache}
XDG_DATA_HOME=/tmp/delve-test/data \
XDG_CONFIG_HOME=/tmp/delve-test/config \
XDG_CACHE_HOME=/tmp/delve-test/cache \
DELVE_OPEN_AUTOMATION=1 ./target/debug/delve
```

All storage paths in the rest of this section refer to
`${XDG_DATA_HOME:-$HOME/.local/share}/delve`.

### Manual end-to-end checklist

These are the checks that need a display. Each step states what should happen,
so a failure is unambiguous.

#### A. Library and scopes

1. Open **AUTOMATION → Commands & workflows**. The left column lists the six
   built-ins under **BUILT-IN**.
2. Click a built-in. A `(copy)` command is created and the status line confirms
   it; clicking the copy opens the edit dialog with every field populated.
   Save, reopen the dialog and confirm the values persisted.
3. **New command**, name `Echo demo`, shell `echo "NAME=delve"; echo hello`,
   output `NAME`, scope Global, Save. It appears under **GLOBAL**.
4. Navigate Delve to a project folder, reopen the Studio, create a command with
   scope **Project**, and confirm it is stored under
   `commands/projects/<slug>-<hash>/`.
5. Delete a non-protected command. The confirmation must appear, and the row
   must disappear from the library.

#### B. Diamond workflow: parallelism, merge, outputs

1. **New workflow**; the inspector already shows **WORKFLOW**; name it `Diamond
   test` and set *Maximum parallel tasks* to 4.
2. Select the default node: type **Shell**, name `Start`, instructions
   `sleep 1; echo "NAME=delve"; echo "branch A done"`, outputs `NAME`.
3. Click empty canvas to return to the workflow inspector, then **Add node** →
   `B`: `sleep 2; echo "branch B done"`.
4. Click empty canvas again, **Add node** → `C`: `sleep 2; echo "branch C done"`.
5. Click empty canvas again, **Add node** → `D`: `echo "merge saw {{NAME}}"`.
6. Select each new node and set its name in the inspector (`B`, `C`, `D`).
7. Select `B` → **DEPENDENCIES** → choose `Start` → **Add**. Repeat for `C`.
8. Select `D` and add dependencies from both `B` and `C`.
9. **Validate** reports valid; **Save** reports saved.
10. **Run**, read the confirmation (4 nodes, parallelism 4, no destructive
    nodes), then confirm.

Expected result:

- `Start` runs first, then `B` and `C` turn Running at the same time and finish
  about two seconds later. Serial execution means concurrency is broken.
- `D` waits for both branches and its output contains `merge saw delve`.
- All cards end **Completed**, the edges that carried the run are highlighted,
  and the status line reports the duration and that history was saved.

#### C. Persistence

Close the Studio completely, reopen it from the sidebar, and click `Diamond
test` under **WORKFLOWS**. Nodes, edges, positions and all inspector values must
be intact. A second start of Delve must show the same workflow.

#### D. Conditions and failure branches

1. Create a workflow with a **Condition** node
   `test -f /definitely-not-here`, a node `echo recovered`, and a node
   `echo should not run`, using **Add node** from the workflow inspector and
   the type dropdown in each node's inspector.
2. Add the condition as a dependency of `recovered`, then toggle that edge to
   **On failure**. Add it as a dependency of `should not run`, leaving that edge
   on success.
3. Run.

Expected result: the condition is **Failed**, `recovered` is **Completed`, and
`should not run` is **Skipped** — never silently executed.

Repeat with the failing node's policy changed:

- **Ignore and run dependents** — the success dependent now runs while the
  condition stays visibly failed.
- **Stop the whole workflow** — remaining nodes end **Cancelled**.

#### E. Timeout and cancellation

1. Node with `sleep 60` and a 2-second timeout. Run: it must fail after about
   two seconds with a timeout detail, not hang.
2. Node with `sleep 300` and no timeout. Run, select it while Running, use
   **Cancel this task**. Only that node is cancelled; independent branches keep
   running and its dependents become **Skipped**.
3. Run `sleep 300` again and press **Cancel run**. Every running card ends
   **Cancelled** and the status line reports the cancellation.
4. Confirm no orphan processes survive:

   ```bash
   pgrep -af 'sleep 300'
   ```

   This must print nothing.

#### F. Destructive confirmation

In a scratch directory only, add the built-in `Remove build outputs` to a
workflow and press **Run**. The confirmation must list the node under
"Potentially destructive nodes" and the confirm button must be styled as
dangerous. Cancel once and verify nothing was deleted.

#### G. Validation and undo

- Try to add a dependency that closes a cycle. The Studio refuses with
  "already depends on this node — that would create a cycle."
- Delete a node and press `Ctrl+Z`: it returns together with its edges.
  `Ctrl+Shift+Z` removes it again.
- **Auto layout** places the diamond in dependency-depth columns.
- **Fit** and the zoom buttons scale the canvas; dragging a node at 0.5× and
  1.8× keeps the pointer aligned with the card.
- Clicking empty canvas clears the node selection and brings back the workflow
  settings; clicking a node selects it again.

#### H. Legacy import

If your `settings.json` contains legacy command sets, start Delve once and check
that each profile appears as a global or project command with `set -e` followed
by one quoted line per step, and that `commands/legacy-imported.json` lists the
imported ids. A second start must not create duplicates. Use a backup of your
settings if you want to repeat the test from scratch.

### Verifying results on disk

```bash
D=${XDG_DATA_HOME:-$HOME/.local/share}/delve
find "$D" -maxdepth 4 -type f | sort

latest=$(ls -t "$D/history" | head -1)
cat "$D/history/$latest/execution.json"
ls "$D/history/$latest/logs"
```

Check that:

- `execution.json` contains ISO-8601 start and finish times, the overall status,
  and per-node name, status, exit code, timings, stdout, stderr and parsed
  outputs;
- `logs/<node-uuid>.log` matches the output shown in the inspector;
- the workflow JSON under `workflows/` contains no captured output;
- running the same workflow again creates a new history directory rather than
  overwriting the old one.

## Troubleshooting

**The Studio opens but controls do nothing.**
The window must be owned for the lifetime of its signal handlers. In the code
this is the `STUDIO: RefCell<Option<Rc<Studio>>>` thread-local in
`src/automation/ui.rs`; without it, GTK drops the `Rc` when `open` returns and
every closure sees a dead weak reference.

**`Unknown option --automation` at startup.**
Delve's `Application` has no such option. Use
`DELVE_OPEN_AUTOMATION=1 ./target/debug/delve` instead.

**A warning mentions `GtkGizmo … (progress) reported min width -2`.**
This is a pre-existing GTK sizing warning from the progress widget and is
unrelated to the Studio.

**A run reports "Already running".**
Only one run per Studio window is allowed. Cancel it first; closing the window
does not stop the run.

**A headless launch exits immediately with status 0 and creates no data.**
Delve is a single-instance GTK application (`io.github.delve.FileManager`). If
an instance is already running — including one left behind by an earlier timed
test — the new process hands its arguments to that instance and exits. Stop the
existing process first:

```bash
pkill -f 'target/debug/delve'
```

**Nothing runs and the status line says "Cannot run".**
Validation failed. The message names the problem (missing command, missing
script, missing working directory, cycle, bad concurrency). `Validate` shows the
same report without starting anything.

## Verification status

The following has actually been exercised:

- `cargo build` succeeds.
- `cargo test`: 34 passed, 0 failed.
- A fresh headless Studio launch with isolated XDG directories stays running
  for the full timeout (exit status 124), writes the six built-ins and the
  migration marker, and logs only the pre-existing GTK minimum-width warning.
- Built-in installation and legacy migration were verified on disk: six
  built-ins, one global and one project command imported, the marker written,
  and a second start produced no duplicates.
- The engine tests drive real processes for sequencing, parallelism, merges,
  failures, conditions, outputs, timeouts, cancellation and subworkflows.

The manual checklist above has **not** been clicked through. In particular,
canvas drag/zoom, live node colouring, dialog layout and the save/load path
driven from the UI are visually unverified.

Clicking empty canvas to deselect a node was added while writing this document,
because without it `Add node` and the workflow settings became unreachable
after the first selection. It compiles and the test suite passes, but the
gesture itself has not been exercised with a pointer.

## Current limitations

- **No `input` node.** An interactive prompt at runtime is not implemented; the
  condition node plus on-failure edges covers branching without blocking a run.
- **No pause/resume.** Process suspension is not reliable across arbitrary child
  trees, so only cancellation is offered.
- **History is not browsable in detail.** Runs are written and retained on disk
  and the six most recent appear in the library, but the Studio cannot open an
  old run or replay its logs.
- **Node inputs have no editor.** `{{NAME}}` substitution and workflow variables
  are supported, and the model persists per-node inputs, but only workflow
  variables are exposed in the inspector.
