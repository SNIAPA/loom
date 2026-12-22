ACTIVE BRIEF: master llmapp with a fanout launch tool (first slice)

Approved shape: master is a normal llmapp whose --system prompt says how to orchestrate; it gets
one launch tool (stdlib python script) plus the loom tool. Children are ordinary llmapp
one-shot processes, each opens its own loom workspace (feature text = description), works,
leaves the workspace unlanded. Launch tool blocks until all children exit and returns one JSON
summary.

Pass/fail checks:
P1 launch-agents.py: stdlib python, args --repo PATH --deadline SECS FEATURES (newline or ';'
   separated); spawns llmapp children concurrently; JSON summary on stdout; exit 0 if every child
   exited 0, 1 otherwise; exit 2 on usage/bad repo/empty features with one line on stderr.
P2 each child: runs LLMAPP_BIN (default ~/Projects/llmapp/repo/target/debug/llmapp) with the
   loom tool spec, --max-rounds 20, prompt asking it to do the feature in its own loom workspace
   and report; each child opens one workspace with the feature text; main untouched.
P3 launcher JSON: {"repo", "deadline", "features":[{feature, exit, timed_out, workspace,
   final_text, stderr_tail}]}; workspace resolved by comparing loom ws list before/after.
P4 children killed at deadline (process group) and marked timed_out, still reported.
P5 master demo: scratch jj repo, goal with 3 tiny features, deepseek-chat, master llmapp with
   launch tool + master-prompt.txt; exit 0; master stdout names the 3 workspaces/results.
P6 after demo: jj log main unchanged, 3 workspaces with changes, files contain expected text,
   ws list shows 3 idle workspaces.
