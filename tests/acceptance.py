#!/usr/bin/env python3
"""Exercise taskws against a fresh jj repo and print the commands and results."""

import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import tempfile
import time

BIN = str(Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/taskws").resolve())


def run(cwd, *argv, code=0, env=None):
    print(f"$ (cd {shlex.quote(str(cwd))} && {shlex.join(argv)})", flush=True)
    p = subprocess.run(argv, cwd=cwd, env=env, capture_output=True, text=True, timeout=15)
    if p.stdout:
        print(p.stdout, end="")
    if p.stderr:
        print(p.stderr, end="")
    print(f"[exit {p.returncode}]", flush=True)
    assert p.returncode == code, p
    return p.stdout


def task(cwd, *args, code=0, env=None):
    return json.loads(run(cwd, BIN, *args, code=code, env=env))


def jj(cwd, *args):
    return run(cwd, "jj", *args)


def revision(cwd, rev, field="commit_id"):
    return jj(cwd, "log", "--no-graph", "-r", rev, "-T", field).strip()


def lock_test(ws, root):
    # Pause the first mutation inside jj after taskws has acquired its flock.
    real_jj = subprocess.check_output(["which", "jj"], text=True).strip()
    shim = root / "bin"
    shim.mkdir(exist_ok=True)
    marker = root / "ready"
    (shim / "jj").write_text(
        "#!/bin/sh\n"
        'case " $* " in *" util snapshot "*) : > "$TASKWS_READY"; exec sleep 60;; esac\n'
        f'exec {shlex.quote(real_jj)} "$@"\n'
    )
    (shim / "jj").chmod(0o755)
    env = dict(os.environ, PATH=f"{shim}:{os.environ['PATH']}", TASKWS_READY=str(marker))
    args = [BIN, "write", "held.txt", "never written"]
    print(f"$ PATH={shim}:$PATH TASKWS_READY={marker} {shlex.join(args)} &", flush=True)
    p = subprocess.Popen(args, cwd=ws, env=env, start_new_session=True)
    try:
        deadline = time.monotonic() + 5
        while not marker.exists():
            assert p.poll() is None and time.monotonic() < deadline
            time.sleep(0.02)
        err = task(ws, "write", "blocked.txt", "blocked", code=1)
        assert err["code"] == "LOCKED"
        assert err["details"]["holder"]["pid"] == p.pid
        assert err["details"]["holder"]["op"] == "write"
        assert task(ws, "--wait", "0.05", "write", "timeout.txt", "blocked", code=1)["code"] == "LOCKED"
        print(f"$ kill -9 {p.pid}", flush=True)
        p.kill()
        assert p.wait(timeout=2) == -signal.SIGKILL
        print("[holder exit -9]", flush=True)
        assert task(ws, "write", "free.txt", "lock released")["files"]
    finally:
        os.killpg(p.pid, signal.SIGKILL)
        p.wait(timeout=2)
    assert not (ws / "held.txt").exists() and not (ws / "blocked.txt").exists()


def mcp_test(repo):
    def request(id, method, **params):
        return {"jsonrpc": "2.0", "id": id, "method": method, "params": params}

    requests = [
        request(1, "initialize", protocolVersion="2025-03-26", capabilities={}, clientInfo={"name": "acceptance", "version": "1"}),
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        request(2, "tools/list"),
        request(3, "tools/call", name="read", arguments={"path": "mcp.txt"}),
        request(4, "tools/call", name="task_open", arguments={"text": "MCP task"}),
        request(5, "tools/call", name="write", arguments={"path": "mcp.txt", "content": "via MCP\n"}),
        request(6, "tools/call", name="read", arguments={"path": "mcp.txt"}),
        request(7, "tools/call", name="task_close", arguments={"discard": True}),
    ]
    wire = "".join(json.dumps(r) + "\n" for r in requests)
    cmd = [BIN, "mcp", "--repo", str(repo)]
    print(f"$ {shlex.join(cmd)} <<'JSON'\n{wire}JSON", flush=True)
    p = subprocess.run(cmd, input=wire, capture_output=True, text=True, timeout=15)
    print(p.stdout, end="")
    assert p.returncode == 0 and not p.stderr, p
    replies = [json.loads(line) for line in p.stdout.splitlines()]
    assert [r["id"] for r in replies] == list(range(1, 8))
    assert all(r["jsonrpc"] == "2.0" for r in replies)
    names = [t["name"] for t in replies[1]["result"]["tools"]]
    assert names == "task_open task_status task_close task_list task_gc read edit write remove list grep log diff new describe squash split rebase abandon restore".split()
    assert replies[2]["result"]["structuredContent"]["code"] == "OUT_OF_SCOPE"
    assert replies[4]["result"]["structuredContent"]["files"][0]["path"] == "mcp.txt"
    assert replies[5]["result"]["structuredContent"]["lines"][0]["text"] == "via MCP"
    assert replies[6]["result"]["structuredContent"]["closed"]
    assert not Path(replies[3]["result"]["structuredContent"]["path"]).exists()
    print(f"$ {shlex.join(cmd)} # interactive MCP lock check", flush=True)
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as peer:
        assert peer.stdin is not None and peer.stdout is not None
        try:
            peer.stdin.write(json.dumps(request(10, "tools/call", name="task_open", arguments={"text": "MCP lock"})) + "\n")
            peer.stdin.flush()
            line = peer.stdout.readline()
            print(line, end="", flush=True)
            ws = Path(json.loads(line)["result"]["structuredContent"]["path"])
            holder = task(ws, "write", "blocked.txt", "blocked", code=1)["details"]["holder"]
            assert holder["pid"] == peer.pid and holder["op"] == "task_open"
            peer.stdin.close()
            assert peer.wait(timeout=5) == 0 and ws.is_dir()
            task(ws, "write", "released.txt", "MCP EOF released the lock")
            task(ws, "task", "close", "--discard")
        finally:
            if peer.poll() is None:
                peer.kill()


def snapshot_recovery_test(repo, root):
    ws = Path(task(repo, "task", "open", "Recover after snapshot failure")["path"])
    real_jj = subprocess.check_output(["which", "jj"], text=True).strip()
    shim = root / "fail-snapshot"
    shim.mkdir()
    target = ws / "pending.txt"
    (shim / "jj").write_text(
        "#!/bin/sh\n"
        'case " $* " in *" util snapshot "*) if [ -f "$TASKWS_PENDING_FILE" ]; then echo "Injected snapshot failure" >&2; exit 15; fi;; esac\n'
        f'exec {shlex.quote(real_jj)} "$@"\n'
    )
    (shim / "jj").chmod(0o755)
    env = dict(os.environ, PATH=f"{shim}:{os.environ['PATH']}", TASKWS_PENDING_FILE=str(target))
    print(f"$ export PATH={shim}:$PATH TASKWS_PENDING_FILE={target}  # next command only", flush=True)
    failed = task(ws, "write", "pending.txt", "on disk\n", code=1, env=env)
    assert failed["code"] == "JJ_FAILURE" and failed["applied"] == "unknown"
    assert target.read_text() == "on disk\n"
    blocked = task(ws, "write", "blocked.txt", "x", code=1)
    assert blocked["code"] == "JJ_FAILURE" and blocked["recovery"] == "task status"
    state = task(ws, "task", "status")
    assert state["files"][0]["path"] == "pending.txt"
    task(ws, "write", "after.txt", "unblocked")
    task(ws, "task", "close", "--discard")


def conflict_test(root):
    repo = root / "non-colocated"
    repo.mkdir()
    jj(repo, "git", "init", "--no-colocate")
    (repo / "conflict.txt").write_text("original\n")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    ws = Path(task(repo, "task", "open", "Conflict task")["path"])
    digest = task(ws, "read", "conflict.txt")["hash"]
    task(ws, "write", "conflict.txt", "task version\n", "--expected-hash", digest)
    jj(repo, "new", "-m", "Advance main with same file", "main")
    (repo / "conflict.txt").write_text("upstream version\n")
    jj(repo, "bookmark", "move", "main", "--to", "@")
    result = task(ws, "rebase", code=1)
    assert result["code"] == "CONFLICT" and result["applied"] is True
    assert result["state"]["conflicts"][0]["paths"] == ["conflict.txt"]
    assert task(ws, "task", "status")["conflicts"] == result["state"]["conflicts"]
    digest = task(ws, "read", "conflict.txt")["hash"]
    assert not task(ws, "write", "conflict.txt", "resolved version\n", "--expected-hash", digest)["conflicts"]
    task(ws, "task", "close", "--discard")


def acceptance(root):
    repo = root / "repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    opened = task(root, "task", "open", "Acceptance task", "--repo", str(repo))
    ws = Path(opened["path"])
    assert ws.parent == root and ws.name.startswith("repo-")
    assert revision(ws, "@", "description") == "Acceptance task"
    assert revision(ws, "@-") == revision(repo, "main")

    created = task(ws, "write", "a.txt", "first\nsecond\n")
    assert created["checkpoint"] == revision(ws, "@") != opened["checkpoint"]
    assert "+second" in jj(ws, "diff", "--git")
    before = task(ws, "read", "a.txt")
    assert [l["number"] for l in before["lines"]] == [1, 2]
    hunks = [{"line": 2, "hashes": [before["lines"][1]["hash"]], "content": "updated\n"}]
    task(ws, "edit", "a.txt", json.dumps(hunks))
    after = task(ws, "read", "a.txt", "--offset", "2", "--limit", "1")
    assert after["lines"][0]["text"] == "updated"
    hunks[0]["hashes"] = [after["lines"][0]["hash"]]
    hunks[0]["content"] = "must not apply\n"
    bad = {"line": 1, "hashes": ["wrong"], "content": "changed\n"}
    err = task(ws, "edit", "a.txt", json.dumps([hunks[0], bad]), code=1)
    assert err["code"] == "DRIFT" and err["details"]["failed_hunks"] == [1]
    assert (ws / "a.txt").read_text() == "first\nupdated\n"
    assert task(ws, "read", "../repo/a.txt", code=1)["code"] == "ESCAPE"
    (ws / "escape").symlink_to(repo)
    assert task(ws, "write", "escape/fail", "x", code=1)["code"] == "ESCAPE"
    (ws / "escape").unlink()
    assert task(ws, "grep", "updated")["matches"][0]["number"] == 2
    assert task(ws, "list", ".", "--depth", "1")["entries"][0]["path"] == "a.txt"
    assert task(ws, "write", "a.txt", "wrong", code=1)["code"] == "DRIFT"
    task(ws, "write", "a.txt", "first\nupdated\n", "--expected-hash", after["hash"])
    task(ws, "write", "delete.txt", "remove me")
    digest = task(ws, "read", "delete.txt")["hash"]
    task(ws, "remove", "delete.txt", "--expected-hash", digest)
    assert not (ws / "delete.txt").exists()

    assert task(ws, "log")["revisions"][0]["description"] == "Acceptance task\n"
    assert task(ws, "log", "all()", code=1)["code"] == "OUT_OF_SCOPE"
    assert task(ws, "describe", "forbidden", "--revision", "main", code=1)["code"] == "OUT_OF_SCOPE"
    assert "+updated" in task(ws, "diff")["diff"]
    boundary = task(ws, "new", "Boundary")
    assert boundary["change_id"] != created["change_id"]
    task(ws, "describe", "Second task change")
    assert revision(ws, "@", "description") == "Second task change"
    task(ws, "write", "b.txt", "split this\n")
    task(ws, "write", "c.txt", "keep this\n")
    task(ws, "split", '["b.txt"]', "--text", "Split task change")
    revs = task(ws, "log")["revisions"]
    assert len(revs) == 3 and revs[1]["description"] == "Split task change\n"
    task(ws, "squash")
    assert len(task(ws, "log")["revisions"]) == 3
    assert revision(ws, "@-", "description") == "Split task change"
    task(ws, "restore", "base", "--paths", '["a.txt"]')
    assert not (ws / "a.txt").exists()
    task(ws, "abandon")
    assert (ws / "a.txt").exists()
    assert "unlanded" in task(ws, "task", "close", code=1)["details"]
    assert ws.is_dir()

    jj(repo, "new", "-m", "Advance main", "main")
    (repo / "main.txt").write_text("upstream\n")
    jj(repo, "bookmark", "move", "main", "--to", "@")
    assert task(ws, "task", "status")["stale_main"]
    assert task(ws, "write", "stale.txt", "x", code=1)["code"] == "STALE_MAIN"
    rebased = task(ws, "rebase")
    assert rebased["base_id"] == rebased["main_id"] and (ws / "main.txt").read_text() == "upstream\n"
    lock_test(ws, root)
    assert task(ws, "task", "close", "--discard")["closed"]
    assert not ws.exists() and ws.name not in jj(repo, "workspace", "list")
    clean = Path(task(repo, "task", "open", "Empty task")["path"])
    assert task(clean, "task", "close")["closed"] and not clean.exists()
    jj(repo, "new", "-m", "Ignore a local file", "main")
    (repo / ".gitignore").write_text("local.txt\n")
    jj(repo, "bookmark", "move", "main", "--to", "@")
    ignored = Path(task(repo, "task", "open", "Ignored file protection")["path"])
    (ignored / "local.txt").write_text("keep until discard\n")
    assert task(ignored, "task", "close", code=1)["details"]["untracked"] == ["local.txt"]
    assert task(ignored, "task", "close", "--discard")["closed"]
    assert task(repo, "read", "mcp", "--offset", "0", code=2)["code"] == "USAGE"
    mcp_test(repo)
    snapshot_recovery_test(repo, root)
    conflict_test(root)


with tempfile.TemporaryDirectory(prefix="taskws-acceptance-") as directory:
    acceptance(Path(directory))
print("All acceptance scenarios passed.")
