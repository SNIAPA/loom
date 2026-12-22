#!/usr/bin/env python3
"""Spawn one llmapp child per feature concurrently and print a JSON summary."""
import argparse
import json
import os
import re
import shlex
import signal
import subprocess
import sys
import time

LLMAPP = os.environ.get("LLMAPP_BIN", "/home/oxymoron/Projects/llmapp/repo/target/debug/llmapp")
LOOM_CLI = "/home/oxymoron/Projects/loom/loom-cli.sh"
LOOM_BIN = "/home/oxymoron/Projects/loom/bin/loom"
LOG_DIR = os.environ.get(
    "LOOM_LAUNCH_LOGS", os.path.expanduser("~/.local/state/loom/launch")
)
SNAPSHOT_TIMEOUT = 3.0
TOOL_SPEC = (
    "loom(args)=" + LOOM_CLI + " $args :: "
    "Runs the loom CLI through bash; loom is on PATH. args is a bash command line. "
    "Start with: loom ws open \"TEXT\" --repo REPO ; the JSON reply has path and enter "
    "(a cd command). Then run ops with that cd or with loom -C <path> <op>. "
    "write PATH CONTENT, or pipe content on stdin with a heredoc: "
    "loom -C <path> write PATH <<'EOF' ... EOF. read PATH prints numbered lines as N|TEXT. "
    "edit PATH takes JSON hunks ({old,new} exact substring or {line,new} insert) on stdin. "
    "ws close --discard forgets the workspace."
)
CHILD_INSTRUCTIONS = (
    "You are a child agent doing ONE feature in your own loom workspace. "
    "First run loom ws open with the feature text as the change description and --repo {repo}. "
    "Do all file changes with the loom tool, never plain shell edits. "
    "When done, run loom ws status and print a short report: workspace path, files changed, "
    "how to verify, and any problem. Leave the workspace open; do not close it."
)


def fail(message):
    sys.stderr.write("launch-agents: " + message + "\n")
    raise SystemExit(2)


def workspaces(repo, timeout):
    try:
        out = subprocess.run(
            [LOOM_BIN, "ws", "list", "--repo", repo],
            capture_output=True, text=True, timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        raise RuntimeError("ws list timed out")
    if out.returncode != 0:
        raise RuntimeError("ws list failed: " + out.stdout.strip()[:120])
    data = json.loads(out.stdout)
    return {row["name"]: row for row in data.get("workspaces", [])}


def split_features(text):
    parts = []
    for line in re.split(r"[\r\n]+", text):
        line = line.strip()
        if line:
            parts.append(line)
    return parts


def open_logs(stamp):
    try:
        os.makedirs(LOG_DIR, exist_ok=True)
        return LOG_DIR
    except OSError:
        return None


def main():
    start = time.monotonic()
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", required=True)
    parser.add_argument("--deadline", type=float, default=25.0)
    parser.add_argument("--profile", default=os.environ.get("LLMAPP_PROFILE", "deepseek"))
    parser.add_argument("features", nargs="+")
    args = parser.parse_args()
    if args.deadline <= 0:
        fail("deadline must be positive")
    repo = os.path.realpath(os.path.expanduser(args.repo))
    if not os.path.isdir(os.path.join(repo, ".jj")):
        fail("not a jj repository: " + repo)
    features = split_features(" ".join(args.features))
    if not features:
        fail("no features given")
    total_deadline = start + args.deadline
    before = {}
    try:
        before = workspaces(repo, min(SNAPSHOT_TIMEOUT, max(0.5, total_deadline - time.monotonic())))
    except (RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        fail(str(exc))
    reserve = min(SNAPSHOT_TIMEOUT, args.deadline * 0.2)
    child_deadline = total_deadline - reserve
    stamp = time.strftime("%Y%m%dT%H%M%S")
    log_dir = open_logs(stamp)
    env = dict(os.environ)
    children = []
    for idx, feature in enumerate(features, 1):
        prompt = feature + "\n\n" + CHILD_INSTRUCTIONS.format(repo=shlex.quote(repo))
        argv = [LLMAPP, "--tool", TOOL_SPEC]
        if args.profile:
            argv += ["--profile", args.profile]
        proc = subprocess.Popen(
            argv,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, cwd=repo, env=env, start_new_session=True,
        )
        try:
            proc.stdin.write(prompt)
            proc.stdin.close()
        except BrokenPipeError:
            pass
        children.append({
            "feature": feature, "proc": proc, "timed_out": False, "done": False,
            "log": os.path.join(log_dir, "%s-%d.log" % (stamp, idx)) if log_dir else None,
        })

    for child in children:
        proc = child["proc"]
        remaining = max(0.0, child_deadline - time.monotonic())
        try:
            child["stdout"], child["stderr"] = proc.communicate(timeout=remaining)
            child["done"] = True
        except subprocess.TimeoutExpired:
            pass
    pending = [c for c in children if not c["done"]]
    if pending:
        for child in pending:
            proc = child["proc"]
            if proc.poll() is None:
                child["timed_out"] = True
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        for child in pending:
            child["stdout"], child["stderr"] = child["proc"].communicate()
            child["done"] = True

    snapshot_error = None
    try:
        after = workspaces(repo, max(0.5, total_deadline - time.monotonic()))
    except (RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        snapshot_error = str(exc)
        after = dict(before)
    new_rows = [row for name, row in after.items() if name not in before]
    used = set()
    report = []
    all_ok = True
    for child in children:
        proc = child["proc"]
        exit_code = proc.returncode
        if child["log"]:
            try:
                with open(child["log"], "w", encoding="utf-8", errors="replace") as handle:
                    handle.write("feature: " + child["feature"] + "\n")
                    handle.write("exit: %s timed_out: %s\n" % (exit_code, child["timed_out"]))
                    handle.write("--- stderr ---\n" + (child.get("stderr") or ""))
                    handle.write("\n--- stdout ---\n" + (child.get("stdout") or ""))
            except OSError:
                pass
        workspace = None
        for row in new_rows:
            if row["name"] in used:
                continue
            if (row.get("description") or "").strip() == child["feature"].strip():
                workspace = row["path"]
                used.add(row["name"])
                break
        if workspace is None and "path" in (child["stdout"] or ""):
            found = re.search(r"(/[^\s\"'`]+-[\w-]+-\w+)", child["stdout"])
            if found:
                workspace = found.group(1)
        if exit_code != 0 or child["timed_out"]:
            all_ok = False
        stderr = (child.get("stderr") or "").strip().splitlines()
        report.append({
            "feature": child["feature"],
            "exit": exit_code,
            "timed_out": child["timed_out"],
            "workspace": workspace,
            "log": child["log"],
            "final_text": (child.get("stdout") or "").strip()[-2000:],
            "stderr_tail": "\n".join(stderr[-4:]),
        })
    summary = {"repo": repo, "deadline": args.deadline, "features": report}
    if snapshot_error:
        summary["workspace_snapshot_error"] = snapshot_error
    print(json.dumps(summary, indent=1))
    return 0 if all_ok else 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except SystemExit:
        raise
    except Exception as exc:
        fail(str(exc))
