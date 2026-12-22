# taskws

`taskws` creates a sibling jj workspace for each task. The CLI and the MCP
stdio server expose the same 20 operations and JSON results. Requires Linux,
Rust 1.89 or newer, and a recent `jj` with `jj util snapshot` (tested on 0.47.1).
The source repo must have an unambiguous local `main` bookmark.

```sh
cargo build
TASKWS="$PWD/target/debug/taskws"
workspace=$("$TASKWS" task open 'Update the status page' --repo /path/to/repo | jq -r .path)
cd "$workspace"
"$TASKWS" write status.txt 'Ready'
"$TASKWS" read status.txt
"$TASKWS" diff
"$TASKWS" task status
```

Run `taskws --help` for all commands. Exit codes are 0 for success, 1 for a
runtime error, and 2 for invalid usage. CLI JSON goes to stdout. `-C PATH` (or
`--workspace PATH`) runs any command against the task workspace at PATH instead
of the process working directory. `task open` includes `enter`, the `cd` line
for the new workspace. `write PATH` and `edit PATH` read content or hunk JSON
from stdin when the argument is omitted. Usage errors carry the command syntax
in `recovery`. `--wait SECS` waits up to the given duration for a busy task lock; the default is no wait.
The lock coordinates `taskws` clients, not direct filesystem or jj commands.
Do not modify a workspace concurrently outside the tool.

## Editing and history

`read PATH [--offset N] [--limit N]` returns one-based line numbers, line
anchors, and a whole-file hash; without `--limit` it returns up to 2000 lines. To replace or delete an existing file, pass
its hash as `--expected-hash`. `write` without a hash is create-only.

`edit PATH HUNKS` takes a JSON array. In each hunk, `line` is the first line to
replace, `hashes` contains the anchors of all consecutive lines to replace,
and `content` is the exact replacement text, including any newline. Empty
replacement text deletes the selected lines. Anchors are bound to the file
version, so an unrelated change to the same file also invalidates them.
All hunks are validated against the original file before any are applied.
`DRIFT` reports zero-based failed hunk indices and the current whole-file hash.
Paths are workspace-relative; listing and searching do not follow child
symlinks. `grep` matches literal text in UTF-8 files.

File mutations snapshot into the current jj change. Use `new` to start a new
change. The returned `checkpoint` is the working-copy commit ID, not a
bookmark. History commands accept `@`, `base`, `main`, or an unambiguous
commit/change ID from the task stack. Mutating history cannot target base
or main. `split` takes a JSON array of file or directory paths. Without
`--text`, `squash` keeps the parent's description. `restore` takes a source
revision and an optional `--paths` JSON array.

If `main` has moved, use `rebase`. If rebasing or rewriting history leaves
conflicts, the error includes `applied: true`, the checkpoint, and the
conflicted paths per revision. If a file was written but its snapshot failed,
`applied` is `"unknown"`; run `task status` before further mutations.
`task close` refuses unlanded changes unless `--discard` is explicit. There
is no landing operation. `task list --repo PATH` lists the task workspaces of
the source repository with their task text, emptiness and lock holder.
`task gc --repo PATH` forgets and deletes task workspaces that are unlocked
and have an empty change; workspace with work or a held lock are reported in
`kept` and left alone. Both commands also accept a workspace path and resolve
its source repository.

## MCP

Start `taskws mcp --repo PATH`. Send one JSON-RPC 2.0 message per line to stdin;
stdout carries only responses. Call `initialize`, then `tools/list` to get the
argument schemas. `tools/call` with `task_open` binds the connection to a new
workspace and holds its lock until `task_close` or process exit. Results and
operation errors are returned in `structuredContent` and as JSON text. EOF
releases the lock but does not close the workspace; use the CLI to resume it.

## Verification

```sh
cargo build
cargo test
python3 tests/acceptance.py
```

The acceptance script uses throwaway repos and prints the commands and their
actual outputs, including the JSON-RPC exchange and lock contention.
