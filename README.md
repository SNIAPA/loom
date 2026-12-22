# loom

`loom` creates a sibling jj workspace for each change. The CLI and the MCP
stdio server expose the same 20 operations; results are JSON except `read`. Requires Linux,
Rust 1.89 or newer, and a recent `jj` with `jj util snapshot` (tested on 0.47.1).
The source repo must have an unambiguous local `main` bookmark.

```sh
cargo build
LOOM="$PWD/target/debug/loom"
workspace=$("$LOOM" ws open 'Update the status page' --repo /path/to/repo | jq -r .path)
cd "$workspace"
"$LOOM" write status.txt 'Ready'
"$LOOM" read status.txt
"$LOOM" diff
"$LOOM" ws status
```

Run `loom --help` for all commands. Exit codes are 0 for success, 1 for a
runtime error, and 2 for invalid usage. CLI JSON and `read` text go to stdout. `-C PATH` (or
`--workspace PATH`) runs any command against the workspace at PATH instead
of the process working directory. `ws open` includes `enter`, the `cd` line
for the new workspace. `write PATH` and `edit PATH` read content or hunk JSON
from stdin when the argument is omitted. Usage errors carry the command syntax
in `recovery`. `--wait SECS` waits up to the given duration for a busy workspace lock; the default is no wait.
The lock coordinates `loom` clients, not direct filesystem or jj commands.
Do not modify a workspace concurrently outside the tool.

## Editing and history

`read PATH [--offset N] [--limit N]` prints plain text lines as `N|TEXT`
(one-based line number, `|` separator, the line's trailing newline stripped),
up to 2000 lines without `--limit`; it does not return JSON. When lines remain
after the returned window, one extra plain line `... R more lines; next offset M`
follows the last `N|TEXT` line, where `R` is the number of remaining lines and
`M` is the first line not shown. `write PATH CONTENT` creates or
overwrites a file. `remove PATH` deletes a file.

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

File mutations snapshot into the current jj change. Use `new` to start a new
change. The returned `checkpoint` is the working-copy commit ID, not a
bookmark. History commands accept `@`, `base`, `main`, or an unambiguous
commit/change ID from the workspace stack. Mutating history cannot target base
or main. `split` takes a JSON array of file or directory paths. Without
`--text`, `squash` keeps the parent's description. `restore` takes a source
revision and an optional `--paths` JSON array.

If `main` has moved, use `rebase`. If rebasing or rewriting history leaves
conflicts, the error includes `applied: true`, the checkpoint, and the
conflicted paths per revision. If a file was written but its snapshot failed,
`applied` is `"unknown"`; run `ws status` before further mutations.
`ws close` refuses unlanded changes unless `--discard` is explicit. There
is no landing operation. `ws list --repo PATH` lists the workspaces of
the source repository with their change description, emptiness and lock holder.
`ws gc --repo PATH` forgets and deletes workspaces that are unlocked
and have an empty change; workspace with work or a held lock are reported in
`kept` and left alone. Both commands also accept a workspace path and resolve
its source repository.

## MCP

Start `loom mcp --repo PATH`. Send one JSON-RPC 2.0 message per line to stdin;
stdout carries only responses. Call `initialize`, then `tools/list` to get the
argument schemas. `tools/call` with `ws_open` binds the connection to a new
workspace and holds its lock until `ws_close` or process exit. Results and
operation errors are returned in `structuredContent` and as text; `read` text is
plain `N|TEXT` plus any truncation marker, other results are JSON. EOF
releases the lock but does not close the workspace; use the CLI to resume it.

## Verification

```sh
cargo build
cargo test
python3 tests/acceptance.py
```

The acceptance script uses throwaway repos and prints the commands and their
actual outputs, including the JSON-RPC exchange and lock contention.
