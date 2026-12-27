# loom

`loom` creates a sibling jj workspace for each change. The CLI and the MCP
stdio server expose the same 22 operations; results are JSON except the plain
text operations `read`, `grep`, `log`, `diff`, `status`, and `oplog`. Requires
Linux, Rust 1.89 or newer, and a recent `jj` with `jj util snapshot` (tested on
0.47.1). The source repo must have an unambiguous local `main` bookmark.

Each workspace is a normal jj repo working copy. `loom` wraps workspace
administration, file edits, and the read-only jj views `log`, `diff`, `status`,
and `oplog`, plus gated `undo`. The agent still runs plain `jj` for the
remaining history operations (new, describe, squash, split, rebase, abandon,
restore).

```sh
cargo build
LOOM="$PWD/target/debug/loom"
workspace=$("$LOOM" ws open 'Update the status page' --repo /path/to/repo | jq -r .path)
cd "$workspace"
"$LOOM" begin 'Update the status page'
"$LOOM" write status.txt 'Ready'
"$LOOM" read status.txt
jj diff
"$LOOM" ws status
```

Run `loom --help` for all commands. Exit codes are 0 for success, 1 for a
runtime error, and 2 for invalid usage. CLI JSON and plain text go to
stdout. `-C PATH` (or `--workspace PATH`) runs any command against the
workspace at PATH instead of the process working directory. `ws open` includes
`enter`, the `cd` line for the new workspace. `write PATH` and `edit PATH` read
content or hunk JSON from stdin when the argument is omitted. Usage errors
carry the command syntax in `recovery`. `--wait SECS` waits up to the given
duration for a busy workspace lock; the default is no wait. The lock
coordinates `loom` clients, not direct filesystem or jj commands. Do not
modify a workspace concurrently outside the tool.

## Operations

| CLI | MCP tool | Gate | Description |
| --- | --- | --- | --- |
| `ws open TEXT [BASE] [--repo PATH]` | `ws_open` | none | Create and bind an idle workspace from BASE (default `main`) |
| `ws status` | `ws_status` | none | Snapshot and reconcile the bound workspace |
| `ws close [--discard]` | `ws_close` | none | Forget and remove the workspace |
| `ws list [--repo PATH]` | `ws_list` | none | List source-repo workspaces |
| `ws gc [--repo PATH]` | `ws_gc` | none | Remove unlocked empty workspaces |
| `read PATH [--offset N] [--limit N]` | `read` | none | Read numbered UTF-8 lines |
| `edit PATH HUNKS` | `edit` | open commit | Atomically apply exact replacements or line inserts |
| `write PATH CONTENT` | `write` | open commit | Create or overwrite a file |
| `remove PATH` | `remove` | open commit | Remove a file |
| `list [PATH] [--depth N]` | `list` | none | List workspace entries |
| `grep PATTERN [PATH] [--ignore-case] [--limit N]` | `grep` | none | Regex search UTF-8 files |
| `tamper [--restore]` | `tamper` | none | Show or restore external changes |
| `mkdir PATH` | `mkdir` | open commit | Create a directory and parents |
| `move SRC DST` | `move` | open commit | Move or rename without overwriting |
| `copy SRC DST` | `copy` | open commit | Copy recursively without overwriting |
| `begin MESSAGE` | `begin` | none | Describe and snapshot `@` to open a commit |
| `close [MESSAGE]` | `close` | none | Finish the open commit and start a fresh `@` |
| `log [N]` | `log` | none | Recent entries on the `@` line (default 10) |
| `diff [REV]` | `diff` | none | Plain `jj diff` for REV (default `@`) |
| `status` | `status` | none | Plain `jj status` |
| `oplog [N]` | `oplog` | none | Recent jj operation log entries (default 10) |
| `undo` | `undo` | open commit | Undo the last jj operation |

## Files

`read PATH [--offset N] [--limit N]` prints plain text lines as `N|TEXT`
(one-based line number, `|` separator, the line's trailing newline stripped),
up to 2000 lines without `--limit`; it does not return JSON. When lines remain
after the returned window, one extra plain line `... R more lines; next offset M`
follows the last `N|TEXT` line, where `R` is the number of remaining lines and
`M` is the first line not shown. `write PATH CONTENT` creates or
overwrites a file. `remove PATH` deletes a file. `mkdir PATH` creates a
directory and any missing parents and succeeds when the directory already
exists; it refuses an existing non-directory. `move SRC DST` moves or renames a
file or directory and `copy SRC DST` copies a file or a directory recursively;
both create the destination parents, refuse a missing source, refuse an
existing destination (nothing is overwritten or removed), and refuse a
destination inside the source directory. Every path argument must stay inside
the workspace.

`edit PATH HUNKS` takes a JSON array of hunks. A hunk is either
`{"old": "...", "new": "..."}` with an optional `"replace_all": true`, or
`{"line": N, "new": "..."}`. Replace hunks match `old` as an exact substring of
the file text as it stands after earlier hunks in the same call. A unique match
is replaced; zero matches fail with `DRIFT` giving the zero-based `failed_hunk`
and `hint_lines`; multiple matches fail with `DRIFT` giving `match_count` and
`match_lines` unless `replace_all` is true, which replaces every occurrence.
Insert hunks place `new` after one-based line `N` (`0` inserts at the top), where
`N` must be in `0..=line_count`; out of range fails with `DRIFT`. Inserted text
is separated from surrounding lines by newlines as needed; at EOF `new` is
written verbatim. Hunks apply in order to the evolving text, and any failure
leaves the file untouched. Malformed hunks fail with `USAGE`.
Paths are workspace-relative; listing and searching do not follow child
symlinks. `grep PATTERN [PATH] [--ignore-case] [--limit N]` prints plain text,
one `PATH:NUMBER|TEXT` line per match in UTF-8 files (relative path, one-based
line number, trailing newline stripped), with no JSON wrapper or header.
PATTERN is a Rust regex (no lookaround or backreferences), limited to 100
matches by default; `--ignore-case` enables case-insensitive matching, and an
invalid regex fails with `USAGE`. No matches produce empty output.

`status` and `oplog` return plain text. The `log`, `diff`, `status`, and `oplog` operations run
`jj -R <workspace>` with `--ignore-working-copy` so they are read-only and
available without an open commit. `log` and `oplog` accept a positive count `N`
(default 10); `log` prints `CHANGE_ID COMMIT_ID DESCRIPTION` lines from `@` back
`N` commits, and `oplog` prints jj operation log entries. `diff` takes an
optional `REV` passed as a separate jj argv entry (default `@`); a REV starting
with `-` is rejected with `USAGE`. `undo` reverts the last jj operation and is
behind the commit gate.

File mutations snapshot into the current jj change. The `checkpoint` returned
by a successful mutation is the working-copy commit ID, not a bookmark.

## Commit gate

`begin MESSAGE` describes the working-copy commit `@` with MESSAGE and
snapshots; it fails with `CONFLICT` and the open message in `details` when `@`
is already described. `close [MESSAGE]` requires a described `@`, amends its
description when MESSAGE is given, snapshots, and runs `jj new` so `@` becomes
a fresh empty undescribed commit; a described commit with no file changes can
be closed. `close` fails with `NO_COMMIT` when nothing is open.

While no commit is open (`@` has no description), every mutating operation
(`edit`, `write`, `remove`, `mkdir`, `move`, `copy`, `undo`) fails with `NO_COMMIT` and
recovery `call begin <message> first`. Read-only operations (`read`, `list`,
`grep`, `log`, `diff`, `status`, `oplog`, `ws status`, `tamper`) and `begin`/`close` still work; all operations
remain listed by the MCP server. `ws open` leaves its new working-copy commit
undescribed, with `@-` at BASE, so a freshly opened workspace is idle and its
first `begin` opens the commit and seeds the description; the `TEXT` argument
is accepted but not written to `@`. Plain `jj` history commands remain
available in the workspace.

## Workspaces and tamper detection

`.jj/loom.json` stores the workspace name, source repo path, and base commit
(no recorded head). After every successful mutating operation loom runs
`jj util snapshot`. At operation start loom asks jj whether the working copy on
disk differs from the recorded working copy (`jj diff --ignore-working-copy
--summary` via jj's non-integrating snapshot probe). If it does, the workspace
is tampered: every operation except `tamper` and `ws_status` fails with
`TAMPERED`, no operation accepts the changes, and the error details list the
changed `paths`.

`tamper` shows those changes (`jj diff --ignore-working-copy` output) without
modifying the workspace. `tamper --restore` restores the recorded working-copy
content and re-verifies that the diff is empty. `ws status` reports `tampered`
true or false and the changed `paths`. If a file was written but its snapshot
failed, `applied` is `"unknown"`; run `ws status` before further mutations.

`ws open` creates an idle jj workspace from BASE (default `main`) with no
bookmark and an undescribed `@`; the name is the jj workspace name only, and
opening refuses if that workspace already exists. If `main` has moved, run `jj rebase -d main` in the workspace; file
mutations fail with `STALE_MAIN` until the workspace is rebased. Conflicts
created by plain jj commands are reported by `ws status`; resolve them in the
workspace. `ws close` refuses unlanded changes unless `--discard` is explicit.
There is no landing operation. `ws list --repo PATH` lists the workspaces of
the source repository with their change description, emptiness and lock holder.
`ws gc --repo PATH` forgets and deletes workspaces that are unlocked
and have an empty change; workspaces with work or a held lock are reported in
`kept` and left alone. Both commands also accept a workspace path and resolve
its source repository.

## MCP

Start `loom mcp --repo PATH`. Send one JSON-RPC 2.0 message per line to stdin;
stdout carries only responses. Call `initialize`, then `tools/list` to get the
argument schemas. If PATH is an existing loom workspace, the connection starts
bound to it and holds its lock until `ws_close` or process exit. If PATH is a
source repository, `tools/call` with `ws_open` binds the connection to a new
workspace and holds its lock until `ws_close` or process exit. Results and
operation errors are returned in `structuredContent` and as text; `read`,
`grep`, `log`, `diff`, `status`, and `oplog` text is plain (`N|TEXT` plus any
truncation marker for `read`), other results are JSON. EOF releases the lock but does not close the workspace; use
the CLI to resume it.

## Verification

```sh
cargo build
cargo test
python3 tests/acceptance.py
```

The acceptance script uses throwaway repos and prints the commands and their
actual outputs, including the JSON-RPC exchange and lock contention.
