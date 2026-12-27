#!/usr/bin/env python3
"""Exercise loom against a fresh jj repo and print the commands and results."""

import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import tempfile
import time

BIN = str(Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/loom").resolve())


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


def read_output(cwd, *args):
    out = run(cwd, BIN, "read", *args)
    try:
        json.loads(out)
    except json.JSONDecodeError:
        pass
    else:
        raise AssertionError(f"read must not return JSON: {out!r}")
    lines = []
    marker = None
    for raw in out.splitlines():
        if "|" not in raw:
            assert marker is None and raw.startswith("... "), raw
            marker = raw
            continue
        assert marker is None, raw
        number, sep, text = raw.partition("|")
        assert sep == "|" and number.isdigit(), raw
        lines.append({"number": int(number), "text": text})
    return lines, marker


def read_lines(cwd, *args):
    lines, marker = read_output(cwd, *args)
    assert marker is None, marker
    return lines


def jj(cwd, *args):
    return run(cwd, "jj", *args)


def revision(cwd, rev, field="commit_id"):
    return jj(cwd, "log", "--no-graph", "-r", rev, "-T", field).strip()


def meta(ws):
    return json.loads((ws / ".jj" / "loom.json").read_text())


def open_ws(repo, text, *extra):
    ws = Path(task(repo, "ws", "open", text, *extra)["path"])
    task(ws, "begin", text)
    return ws


def lock_test(ws, root):
    # Pause the first mutation inside jj after loom has acquired its flock.
    real_jj = subprocess.check_output(["which", "jj"], text=True).strip()
    shim = root / "bin"
    shim.mkdir(exist_ok=True)
    marker = root / "ready"
    (shim / "jj").write_text(
        "#!/bin/sh\n"
        'case " $* " in *--no-integrate-operation*) : > "$LOOM_READY"; exec sleep 60;; esac\n'
        f'exec {shlex.quote(real_jj)} "$@"\n'
    )
    (shim / "jj").chmod(0o755)
    env = dict(os.environ, PATH=f"{shim}:{os.environ['PATH']}", LOOM_READY=str(marker))
    args = [BIN, "write", "held.txt", "never written"]
    print(f"$ PATH={shim}:$PATH LOOM_READY={marker} {shlex.join(args)} &", flush=True)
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
        request(4, "tools/call", name="ws_open", arguments={"text": "MCP task"}),
        request(5, "tools/call", name="begin", arguments={"message": "MCP task"}),
        request(6, "tools/call", name="write", arguments={"path": "mcp.txt", "content": "via MCP\n"}),
        request(7, "tools/call", name="read", arguments={"path": "mcp.txt"}),
        request(8, "tools/call", name="edit", arguments={"path": "mcp.txt", "hunks": [{"old": "via MCP", "new": "via MCP edited\nsecond"}]}),
        request(9, "tools/call", name="read", arguments={"path": "mcp.txt"}),
        request(10, "tools/call", name="read", arguments={"path": "mcp.txt", "offset": 1, "limit": 1}),
        request(11, "tools/call", name="grep", arguments={"pattern": "via MCP", "path": "mcp.txt"}),
        request(12, "tools/call", name="ws_close", arguments={"discard": True}),
    ]
    wire = "".join(json.dumps(r) + "\n" for r in requests)
    cmd = [BIN, "mcp", "--repo", str(repo)]
    print(f"$ {shlex.join(cmd)} <<'JSON'\n{wire}JSON", flush=True)
    p = subprocess.run(cmd, input=wire, capture_output=True, text=True, timeout=15)
    print(p.stdout, end="")
    assert p.returncode == 0 and not p.stderr, p
    replies = [json.loads(line) for line in p.stdout.splitlines()]
    assert [r["id"] for r in replies] == list(range(1, 13))
    assert all(r["jsonrpc"] == "2.0" for r in replies)
    names = [t["name"] for t in replies[1]["result"]["tools"]]
    assert names == "ws_open ws_status ws_close ws_list ws_gc read edit write remove list grep tamper mkdir move copy begin close log diff status oplog undo".split()
    assert replies[2]["result"]["structuredContent"]["code"] == "OUT_OF_SCOPE"
    assert replies[3]["result"]["isError"] is False
    assert replies[4]["result"]["isError"] is False
    assert replies[4]["result"]["structuredContent"]["files"] == []
    assert replies[5]["result"]["structuredContent"]["files"][0]["path"] == "mcp.txt"
    assert replies[6]["result"]["structuredContent"] == "1|via MCP\n"
    assert replies[6]["result"]["content"][0]["text"] == "1|via MCP\n"
    assert replies[7]["result"]["isError"] is False
    assert replies[8]["result"]["content"][0]["text"] == "1|via MCP edited\n2|second\n"
    assert replies[9]["result"]["isError"] is False
    assert replies[9]["result"]["structuredContent"] == "1|via MCP edited\n... 1 more lines; next offset 2\n"
    assert replies[9]["result"]["content"][0]["text"] == "1|via MCP edited\n... 1 more lines; next offset 2\n"
    assert replies[10]["result"]["content"][0]["text"] == "mcp.txt:1|via MCP edited\n"
    assert replies[10]["result"]["structuredContent"] == "mcp.txt:1|via MCP edited\n"
    assert replies[11]["result"]["structuredContent"]["closed"]
    assert not Path(replies[3]["result"]["structuredContent"]["path"]).exists()
    print(f"$ {shlex.join(cmd)} # interactive MCP lock check", flush=True)
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as peer:
        assert peer.stdin is not None and peer.stdout is not None
        try:
            peer.stdin.write(json.dumps(request(10, "tools/call", name="ws_open", arguments={"text": "MCP lock"})) + "\n")
            peer.stdin.flush()
            line = peer.stdout.readline()
            print(line, end="", flush=True)
            ws = Path(json.loads(line)["result"]["structuredContent"]["path"])
            holder = task(ws, "write", "blocked.txt", "blocked", code=1)["details"]["holder"]
            assert holder["pid"] == peer.pid and holder["op"] == "ws_open"
            peer.stdin.close()
            assert peer.wait(timeout=5) == 0 and ws.is_dir()
            task(ws, "begin", "MCP lock")
            task(ws, "write", "released.txt", "MCP EOF released the lock")
            task(ws, "ws", "close", "--discard")
        finally:
            if peer.poll() is None:
                peer.kill()


def pinned_mcp_test(repo):
    def request(id, method, **params):
        return {"jsonrpc": "2.0", "id": id, "method": method, "params": params}

    ws = Path(task(repo, "ws", "open", "Pinned MCP workspace")["path"])
    assert revision(ws, "@", "description").strip() == ""
    before = revision(ws, "@")
    requests = [
        request(1, "initialize", protocolVersion="2025-03-26", capabilities={}, clientInfo={"name": "acceptance", "version": "1"}),
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        request(2, "tools/list"),
        request(3, "tools/call", name="ws_status", arguments={}),
        request(4, "tools/call", name="begin", arguments={"message": "Pinned MCP commit"}),
    ]
    wire = "".join(json.dumps(r) + "\n" for r in requests)
    cmd = [BIN, "mcp", "--repo", str(ws)]
    print(f"$ {shlex.join(cmd)} <<'JSON'\n{wire}JSON", flush=True)
    p = subprocess.run(cmd, input=wire, capture_output=True, text=True, timeout=15)
    print(p.stdout, end="")
    assert p.returncode == 0 and not p.stderr, p
    replies = [json.loads(line) for line in p.stdout.splitlines()]
    assert [r["id"] for r in replies] == [1, 2, 3, 4]
    status = replies[2]["result"]
    assert status["isError"] is False, status
    state = status["structuredContent"]
    assert state["checkpoint"] == before
    assert state["main_id"] == revision(ws, "main")
    began = replies[3]["result"]
    assert began["isError"] is False, began
    assert revision(ws, "@", "description") == "Pinned MCP commit"
    assert began["structuredContent"]["checkpoint"] == revision(ws, "@")
    assert task(ws, "ws", "status")["checkpoint"] == revision(ws, "@")
    assert task(ws, "ws", "close", "--discard")["closed"]


def snapshot_recovery_test(repo, root):
    ws = open_ws(repo, "Recover after snapshot failure")
    real_jj = subprocess.check_output(["which", "jj"], text=True).strip()
    shim = root / "fail-snapshot"
    shim.mkdir()
    target = ws / "pending.txt"
    (shim / "jj").write_text(
        "#!/bin/sh\n"
        'case " $* " in *" util snapshot "*) if [ -f "$LOOM_PENDING_FILE" ]; then echo "Injected snapshot failure" >&2; exit 15; fi;; esac\n'
        f'exec {shlex.quote(real_jj)} "$@"\n'
    )
    (shim / "jj").chmod(0o755)
    env = dict(os.environ, PATH=f"{shim}:{os.environ['PATH']}", LOOM_PENDING_FILE=str(target))
    print(f"$ export PATH={shim}:$PATH LOOM_PENDING_FILE={target}  # next command only", flush=True)
    failed = task(ws, "write", "pending.txt", "on disk\n", code=1, env=env)
    assert failed["code"] == "JJ_FAILURE" and failed["applied"] == "unknown"
    assert target.read_text() == "on disk\n"
    blocked = task(ws, "write", "blocked.txt", "x", code=1)
    assert blocked["code"] == "JJ_FAILURE" and blocked["recovery"] == "ws status"
    state = task(ws, "ws", "status")
    assert state["files"][0]["path"] == "pending.txt"
    task(ws, "write", "after.txt", "unblocked")
    task(ws, "ws", "close", "--discard")


def tamper_test(root):
    repo = root / "tamper-repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    (repo / ".gitignore").write_text("target/\n")
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    ws = open_ws(repo, "Tamper task")
    status = task(ws, "ws", "status")
    assert status["tampered"] is False and status["paths"] == []
    assert set(meta(ws)) == {"name", "repo", "base"}
    assert meta(ws)["name"] == ws.name
    assert ws.name not in jj(repo, "bookmark", "list")

    # Ignored paths created by a shell are not tampering.
    (ws / "target").mkdir()
    (ws / "target" / "x").write_text("build output\n")
    status = task(ws, "ws", "status")
    assert status["tampered"] is False and status["paths"] == []
    task(ws, "write", "notes.txt", "one\n")
    recorded = revision(ws, "@")

    # External edit.
    (ws / "notes.txt").write_text("tampered\n")
    status = task(ws, "ws", "status")
    assert status["tampered"] is True and status["paths"] == ["notes.txt"]
    err = task(ws, "read", "notes.txt", code=1)
    assert err["code"] == "TAMPERED" and err["applied"] is False
    assert err["details"]["paths"] == ["notes.txt"]
    assert "loom tamper --restore" in err["recovery"]
    for args, kwargs in [
        (("write", "blocked.txt", "x"), {}),
        (("edit", "notes.txt", json.dumps([{"old": "tampered", "new": "y"}])), {}),
        (("grep", "tampered"), {}),
        (("ws", "close", "--discard"), {}),
        (("ws", "gc"), {}),
    ]:
        assert task(ws, *args, code=1, **kwargs)["code"] == "TAMPERED", args
    assert not (ws / "blocked.txt").exists()

    shown = task(ws, "tamper")
    assert shown["tampered"] is True
    assert shown["paths"] == ["notes.txt"]
    assert "+tampered" in shown["diff"]
    assert (ws / "notes.txt").read_text() == "tampered\n"

    restored = task(ws, "tamper", "--restore")
    assert restored["restored"] == ["notes.txt"]
    assert (ws / "notes.txt").read_text() == "one\n"
    assert revision(ws, "@") != recorded
    status = task(ws, "ws", "status")
    assert status["tampered"] is False and status["paths"] == []
    assert read_lines(ws, "notes.txt") == [{"number": 1, "text": "one"}]
    task(ws, "write", "after.txt", "normal\n")

    # External add and delete.
    (ws / "added.txt").write_text("new\n")
    status = task(ws, "ws", "status")
    assert status["tampered"] is True and status["paths"] == ["added.txt"]
    assert task(ws, "tamper", "--restore")["restored"] == ["added.txt"]
    assert not (ws / "added.txt").exists()
    (ws / "notes.txt").unlink()
    status = task(ws, "ws", "status")
    assert status["tampered"] is True and status["paths"] == ["notes.txt"]
    assert task(ws, "tamper", "--restore")["restored"] == ["notes.txt"]
    assert (ws / "notes.txt").read_text() == "one\n"
    assert task(ws, "ws", "status")["tampered"] is False
    task(ws, "write", "final.txt", "done\n")

    task(ws, "edit", "notes.txt", json.dumps([{"old": "one", "new": "edited"}]))
    assert (ws / "notes.txt").read_text() == "edited\n"
    status = task(ws, "ws", "status")
    assert status["tampered"] is False and status["paths"] == []
    (ws / "notes.txt").write_text("external after edit\n")
    status = task(ws, "ws", "status")
    assert status["tampered"] is True and status["paths"] == ["notes.txt"]
    assert task(ws, "tamper", "--restore")["restored"] == ["notes.txt"]
    assert (ws / "notes.txt").read_text() == "edited\n"
    status = task(ws, "ws", "status")
    assert status["tampered"] is False and status["paths"] == []
    task(ws, "edit", "notes.txt", json.dumps([{"old": "edited", "new": "final edit"}]))
    assert (ws / "notes.txt").read_text() == "final edit\n"
    task(ws, "ws", "close", "--discard")
    assert not ws.exists()


def conflict_test(root):
    repo = root / "non-colocated"
    repo.mkdir()
    jj(repo, "git", "init", "--no-colocate")
    (repo / "conflict.txt").write_text("original\n")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    ws = open_ws(repo, "Conflict task")
    task(ws, "write", "conflict.txt", "task version\n")
    jj(repo, "new", "-m", "Advance main with same file", "main")
    (repo / "conflict.txt").write_text("upstream version\n")
    jj(repo, "bookmark", "move", "main", "--to", "@")
    jj(ws, "rebase", "-s", "@", "-d", "main")
    state = task(ws, "ws", "status")
    assert state["conflicts"][0]["paths"] == ["conflict.txt"]
    assert not task(ws, "write", "conflict.txt", "resolved version\n")["conflicts"]
    task(ws, "ws", "close", "--discard")


def edit_test(root):
    repo = root / "edit-repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    ws = open_ws(repo, "Edit task")
    task(ws, "write", "file.txt", "alpha\nbeta\nalpha\nbeta\n")
    assert read_lines(ws, "file.txt") == [
        {"number": 1, "text": "alpha"},
        {"number": 2, "text": "beta"},
        {"number": 3, "text": "alpha"},
        {"number": 4, "text": "beta"},
    ]
    truncated, marker = read_output(ws, "file.txt", "--offset", "2", "--limit", "2")
    assert truncated == [
        {"number": 2, "text": "beta"},
        {"number": 3, "text": "alpha"},
    ]
    assert marker == "... 1 more lines; next offset 4"

    hunks = json.dumps([{"old": "beta\nalpha", "new": "beta\nALPHA"}])
    print(f"$ {BIN} edit file.txt <<'JSON'\n{hunks}\nJSON", flush=True)
    p = subprocess.run([BIN, "edit", "file.txt"], cwd=ws, input=hunks, capture_output=True, text=True, timeout=15)
    print(p.stdout, end="")
    assert p.returncode == 0, p
    json.loads(p.stdout)
    assert (ws / "file.txt").read_text() == "alpha\nbeta\nALPHA\nbeta\n"

    err = task(ws, "edit", "file.txt", json.dumps([{"old": "beta", "new": "B"}]), code=1)
    assert err["code"] == "DRIFT" and err["details"]["failed_hunk"] == 0
    assert err["details"]["kind"] == "ambiguous" and err["details"]["match_count"] == 2
    assert err["details"]["match_lines"] == [2, 4]
    assert (ws / "file.txt").read_text() == "alpha\nbeta\nALPHA\nbeta\n"

    err = task(ws, "edit", "file.txt", json.dumps([{"old": "betaX\nnext", "new": "x"}]), code=1)
    assert err["code"] == "DRIFT" and err["details"]["failed_hunk"] == 0
    assert err["details"]["kind"] == "no_match" and err["details"]["hint_lines"] == [2, 4]
    assert (ws / "file.txt").read_text() == "alpha\nbeta\nALPHA\nbeta\n"

    task(ws, "edit", "file.txt", json.dumps([{"old": "beta", "new": "BETA", "replace_all": True}]))
    assert (ws / "file.txt").read_text() == "alpha\nBETA\nALPHA\nBETA\n"

    task(ws, "write", "file.txt", "same\nA\nsame\nB\n")
    task(ws, "edit", "file.txt", json.dumps([
        {"old": "same\nA", "new": "one\nA"},
        {"old": "same\nB", "new": "two\nB"},
    ]))
    assert (ws / "file.txt").read_text() == "one\nA\ntwo\nB\n"

    err = task(ws, "edit", "file.txt", json.dumps([
        {"old": "one", "new": "ONE"},
        {"old": "absent", "new": "x"},
    ]), code=1)
    assert err["code"] == "DRIFT" and err["details"]["failed_hunk"] == 1
    assert (ws / "file.txt").read_text() == "one\nA\ntwo\nB\n"

    task(ws, "write", "lines.txt", "b\nc\n")
    task(ws, "edit", "lines.txt", json.dumps([{"line": 0, "new": "a\n"}]))
    assert (ws / "lines.txt").read_text() == "a\nb\nc\n"
    task(ws, "edit", "lines.txt", json.dumps([{"line": 1, "new": "x\n"}]))
    assert (ws / "lines.txt").read_text() == "a\nx\nb\nc\n"
    task(ws, "edit", "lines.txt", json.dumps([{"line": 4, "new": "d\n"}]))
    assert (ws / "lines.txt").read_text() == "a\nx\nb\nc\nd\n"
    task(ws, "edit", "lines.txt", json.dumps([{"line": 3, "new": "y"}]))
    assert (ws / "lines.txt").read_text() == "a\nx\nb\ny\nc\nd\n"
    err = task(ws, "edit", "lines.txt", json.dumps([{"line": 7, "new": "z\n"}]), code=1)
    assert err["code"] == "DRIFT" and err["details"]["kind"] == "out_of_range"
    assert err["details"]["line"] == 7 and err["details"]["line_count"] == 6
    assert (ws / "lines.txt").read_text() == "a\nx\nb\ny\nc\nd\n"

    task(ws, "write", "tail.txt", "tail")
    task(ws, "edit", "tail.txt", json.dumps([{"line": 1, "new": "more\n"}]))
    assert (ws / "tail.txt").read_text() == "tail\nmore\n"
    task(ws, "write", "empty.txt", "")
    task(ws, "edit", "empty.txt", json.dumps([{"line": 0, "new": "first"}]))
    assert (ws / "empty.txt").read_text() == "first"

    for bad in [
        [{"old": "", "new": "y"}],
        [{"old": "x"}],
        [{"old": "x", "line": 1, "new": "y"}],
        [{"old": "x", "new": "y", "extra": 1}],
        [{"old": "x", "new": "y", "replace_all": "yes"}],
        [{"line": "1", "new": "y"}],
        [{"line": 0, "new": ""}],
        [{"line": 0, "new": "y", "replace_all": True}],
        [],
    ]:
        assert task(ws, "edit", "file.txt", json.dumps(bad), code=2)["code"] == "USAGE", bad

    task(ws, "write", "plain.txt", "one\n")
    task(ws, "write", "plain.txt", "two\n")
    assert (ws / "plain.txt").read_text() == "two\n"
    task(ws, "remove", "plain.txt")
    assert not (ws / "plain.txt").exists()
    assert task(ws, "remove", "plain.txt", code=1)["code"] == "IO_FAILURE"
    task(ws, "ws", "close", "--discard")


def commit_gate_test(root):
    repo = root / "gate-repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    ws = Path(task(repo, "ws", "open", "Gate task")["path"])
    assert revision(ws, "@", "description").strip() == ""
    assert task(ws, "write", "seed.txt", "seed\n", code=1)["code"] == "NO_COMMIT"
    task(ws, "begin", "Gate task")
    assert revision(ws, "@", "description").strip() == "Gate task"
    task(ws, "write", "seed.txt", "seed\n")

    err = task(ws, "begin", "Another task", code=1)
    assert err["code"] == "CONFLICT" and err["details"]["message"] == "Gate task"
    task(ws, "close", "Closed message")
    assert revision(ws, "@", "description").strip() == ""
    assert revision(ws, "@-", "description").strip() == "Closed message"
    assert (ws / "seed.txt").read_text() == "seed\n"

    err = task(ws, "close", code=1)
    assert err["code"] == "NO_COMMIT" and err["recovery"] == "call begin <message> first"
    assert task(ws, "close", "Late message", code=1)["code"] == "NO_COMMIT"

    for command in [
        ("write", "blocked.txt", "x"),
        ("edit", "seed.txt", json.dumps([{"old": "seed", "new": "SEED"}])),
        ("remove", "seed.txt"),
        ("mkdir", "blocked-dir"),
        ("move", "seed.txt", "moved.txt"),
        ("copy", "seed.txt", "copied.txt"),
    ]:
        err = task(ws, *command, code=1)
        assert err["code"] == "NO_COMMIT", command
        assert err["recovery"] == "call begin <message> first", command
    assert not (ws / "blocked.txt").exists() and not (ws / "blocked-dir").exists()
    assert not (ws / "moved.txt").exists() and not (ws / "copied.txt").exists()
    assert (ws / "seed.txt").read_text() == "seed\n"

    # Read-only operations stay available without an open commit.
    assert read_lines(ws, "seed.txt") == [{"number": 1, "text": "seed"}]
    assert task(ws, "list", ".")["entries"]
    assert run(ws, BIN, "grep", "seed") == "seed.txt:1|seed\n"
    assert task(ws, "ws", "status")["tampered"] is False
    assert task(ws, "tamper")["tampered"] is False

    started = task(ws, "begin", "First task")
    assert started["commit_id"] == revision(ws, "@")
    assert revision(ws, "@", "description").strip() == "First task"
    err = task(ws, "begin", "Second task", code=1)
    assert err["code"] == "CONFLICT" and err["details"]["message"] == "First task"
    assert revision(ws, "@", "description").strip() == "First task"

    # A described commit with no file changes can be closed.
    task(ws, "close")
    assert revision(ws, "@", "description").strip() == ""
    assert revision(ws, "@-", "description").strip() == "First task"
    assert task(ws, "begin", "  ", code=2)["code"] == "USAGE"
    task(ws, "ws", "close", "--discard")


def jj_bundle_test(root):
    repo = root / "jj-bundle-repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    ws = open_ws(repo, "Bundle task")
    task(ws, "write", "seed.txt", "seed\n")
    task(ws, "close", "Bundle commit message")

    log = run(ws, BIN, "log")
    assert "Bundle commit message" in log and log.strip()
    assert not log.lstrip().startswith("{")
    assert run(ws, BIN, "log", "1").strip()

    task(ws, "begin", "Diff task")
    task(ws, "write", "diff.txt", "added line\n")
    diff = run(ws, BIN, "diff")
    assert "diff.txt" in diff and "added line" in diff
    assert not diff.lstrip().startswith("{")
    assert "added line" in run(ws, BIN, "diff", "@")
    assert task(ws, "diff", "--", "-x", code=2)["code"] == "USAGE"
    status = run(ws, BIN, "status")
    assert "diff.txt" in status
    oplog = run(ws, BIN, "oplog")
    assert oplog.strip() and not oplog.lstrip().startswith("{")
    assert run(ws, BIN, "oplog", "1").strip()
    task(ws, "close", "Diff done")

    # undo is gated like file mutators.
    err = task(ws, "undo", code=1)
    assert err["code"] == "NO_COMMIT" and err["recovery"] == "call begin <message> first"
    assert revision(ws, "@-", "description").strip() == "Diff done"

    task(ws, "begin", "Undo task")
    task(ws, "write", "undo.txt", "temporary\n")
    assert (ws / "undo.txt").exists()
    undone = task(ws, "undo")
    assert undone["tampered"] is False
    assert not (ws / "undo.txt").exists()
    assert revision(ws, "@", "description").strip() == "Undo task"

    # Tamper detection and restore still work after undo.
    task(ws, "write", "after.txt", "kept\n")
    (ws / "after.txt").write_text("tampered\n")
    state = task(ws, "ws", "status")
    assert state["tampered"] is True and state["paths"] == ["after.txt"]
    assert task(ws, "tamper", "--restore")["restored"] == ["after.txt"]
    assert (ws / "after.txt").read_text() == "kept\n"
    assert task(ws, "ws", "status")["tampered"] is False
    task(ws, "ws", "close", "--discard")


def open_base_test(root):
    repo = root / "base-repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    jj(repo, "new", "-m", "Feature base")
    (repo / "feature.txt").write_text("feature\n")
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "alt", "-r", "@")
    alt = revision(repo, "alt")
    assert alt != revision(repo, "main")

    ws = Path(task(repo, "ws", "open", "From bookmark", "alt")["path"])
    assert revision(ws, "@-") == alt and meta(ws)["base"] == alt
    assert (ws / "feature.txt").read_text() == "feature\n"
    task(ws, "ws", "close", "--discard")

    ws = Path(task(repo, "ws", "open", "From at", "@")["path"])
    assert revision(ws, "@-") == alt and meta(ws)["base"] == alt
    assert revision(ws, "@", "description").strip() == ""
    task(ws, "ws", "close", "--discard")

    assert task(repo, "ws", "open", "Bad base", "-x", code=2)["code"] == "USAGE"


def file_ops_test(root):
    repo = root / "ops-repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    (repo / "escape").symlink_to(root)
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    ws = open_ws(repo, "File ops task")

    task(ws, "mkdir", "dir/sub")
    assert (ws / "dir/sub").is_dir()
    task(ws, "mkdir", "dir/sub")
    assert (ws / "dir/sub").is_dir()
    task(ws, "write", "dir/sub/file.txt", "data\n")
    assert task(ws, "mkdir", "dir/sub/file.txt", code=1)["code"] == "IO_FAILURE"
    for path in ["../outside", "/tmp/outside", "escape/new"]:
        assert task(ws, "mkdir", path, code=1)["code"] == "ESCAPE", path

    task(ws, "move", "dir/sub/file.txt", "moved/inner/file.txt")
    assert not (ws / "dir/sub/file.txt").exists()
    assert (ws / "moved/inner/file.txt").read_text() == "data\n"
    task(ws, "write", "other.txt", "other\n")

    for command in [
        ("move", "moved/inner/file.txt", "other.txt"),
        ("copy", "moved/inner/file.txt", "other.txt"),
        ("move", "moved", "other.txt"),
        ("copy", "moved", "other.txt"),
    ]:
        err = task(ws, *command, code=1)
        assert err["code"] == "CONFLICT" and err["details"]["path"] == "other.txt", command
    assert (ws / "moved/inner/file.txt").read_text() == "data\n"
    assert (ws / "other.txt").read_text() == "other\n"

    for command in [("move", "absent.txt", "x.txt"), ("copy", "absent.txt", "x.txt")]:
        assert task(ws, *command, code=1)["code"] == "IO_FAILURE", command
    for command in [
        ("move", "other.txt", "../escaped.txt"),
        ("copy", "other.txt", "../escaped.txt"),
        ("move", "other.txt", "/tmp/escaped.txt"),
        ("copy", "other.txt", "/tmp/escaped.txt"),
        ("move", "other.txt", "escape/escaped.txt"),
        ("copy", "other.txt", "escape/escaped.txt"),
    ]:
        assert task(ws, *command, code=1)["code"] == "ESCAPE", command
    assert (ws / "other.txt").exists()

    for command in [
        ("move", "moved", "moved/inner/copy"),
        ("copy", "moved", "moved/inner/copy"),
    ]:
        assert task(ws, *command, code=1)["code"] == "CONFLICT", command
    assert not (ws / "moved/inner/copy").exists()

    task(ws, "copy", "other.txt", "deep/dir/copied.txt")
    assert (ws / "deep/dir/copied.txt").read_text() == "other\n"
    task(ws, "copy", "moved", "moved-copy")
    assert (ws / "moved-copy/inner/file.txt").read_text() == "data\n"
    assert (ws / "moved/inner/file.txt").read_text() == "data\n"
    assert task(ws, "copy", "moved", "moved-copy", code=1)["code"] == "CONFLICT"
    task(ws, "move", "moved-copy", "renamed-copy")
    assert not (ws / "moved-copy").exists()
    assert (ws / "renamed-copy/inner/file.txt").read_text() == "data\n"

    state = task(ws, "ws", "status")
    assert state["tampered"] is False
    paths = [entry["path"] for entry in state["files"]]
    for expected in ["other.txt", "deep/dir/copied.txt", "renamed-copy/inner/file.txt"]:
        assert expected in paths, (expected, paths)
    task(ws, "ws", "close", "--discard")


def acceptance(root):
    repo = root / "repo"
    repo.mkdir()
    jj(repo, "git", "init", "--colocate")
    (repo / "escape").symlink_to(root)
    jj(repo, "util", "snapshot")
    jj(repo, "bookmark", "create", "main", "-r", "@")
    opened = task(root, "ws", "open", "Acceptance task", "--repo", str(repo))
    ws = Path(opened["path"])
    assert ws.parent == root and ws.name.startswith("repo-")
    assert revision(ws, "@", "description") == ""
    assert revision(ws, "@-") == revision(repo, "main")
    assert set(meta(ws)) == {"name", "repo", "base"}
    assert meta(ws)["name"] == ws.name
    assert ws.name not in jj(repo, "bookmark", "list")
    task(ws, "begin", "Acceptance task")
    assert revision(ws, "@", "description") == "Acceptance task"

    created = task(ws, "write", "a.txt", "first\nsecond\n")
    assert created["checkpoint"] == revision(ws, "@") != opened["checkpoint"]
    assert "+second" in jj(ws, "diff", "--git")
    before = read_lines(ws, "a.txt")
    assert [l["number"] for l in before] == [1, 2]
    task(ws, "edit", "a.txt", json.dumps([{"old": "second", "new": "updated"}]))
    after = read_lines(ws, "a.txt", "--offset", "2", "--limit", "1")
    assert after == [{"number": 2, "text": "updated"}]
    err = task(ws, "edit", "a.txt", json.dumps([
        {"old": "updated", "new": "must not apply"},
        {"old": "absent", "new": "x"},
    ]), code=1)
    assert err["code"] == "DRIFT" and err["details"]["failed_hunk"] == 1
    assert err["details"]["kind"] == "no_match"
    assert (ws / "a.txt").read_text() == "first\nupdated\n"
    assert task(ws, "read", "../repo/a.txt", code=1)["code"] == "ESCAPE"
    assert task(ws, "write", "escape/fail", "x", code=1)["code"] == "ESCAPE"
    assert run(ws, BIN, "grep", "updated") == "a.txt:2|updated\n"
    assert run(ws, BIN, "grep", "first|updated", "a.txt") == "a.txt:1|first\na.txt:2|updated\n"
    assert run(ws, BIN, "grep", "^f", "a.txt") == "a.txt:1|first\n"
    assert run(ws, BIN, "grep", "FIRST", "a.txt") == ""
    assert run(ws, BIN, "grep", "FIRST", "a.txt", "--ignore-case") == "a.txt:1|first\n"
    err = task(ws, "grep", "(", "a.txt", code=2)
    assert err["code"] == "USAGE" and "regex" in err["message"].lower()
    task(ws, "write", "many.txt", "hit\n" * 5)
    assert run(ws, BIN, "grep", "hit", "many.txt", "--limit", "2") == "many.txt:1|hit\nmany.txt:2|hit\n"
    task(ws, "remove", "many.txt")
    assert task(ws, "list", ".", "--depth", "1")["entries"][0]["path"] == "a.txt"
    task(ws, "write", "a.txt", "first\nupdated\n")
    task(ws, "write", "delete.txt", "remove me")
    task(ws, "remove", "delete.txt")
    assert not (ws / "delete.txt").exists()
    assert task(ws, "remove", "delete.txt", code=1)["code"] == "IO_FAILURE"

    for command in [
        ("new",),
        ("describe", "x"),
        ("squash",),
        ("split", '["a.txt"]'),
        ("rebase",),
        ("abandon",),
        ("restore", "base"),
    ]:
        assert task(ws, *command, code=2)["code"] == "USAGE", command
    # History is plain jj in the workspace.
    assert "+updated" in jj(ws, "diff", "--git")
    jj(ws, "describe", "-m", "Second task change")
    assert revision(ws, "@", "description") == "Second task change"
    jj(ws, "new", "-m", "Split task change", "-r", "@")
    task(ws, "write", "b.txt", "split this\n")
    task(ws, "write", "c.txt", "keep this\n")
    assert revision(ws, "@-", "description") == "Second task change"
    assert "unlanded" in task(ws, "ws", "close", code=1)["details"]
    assert ws.is_dir()

    jj(repo, "new", "-m", "Advance main", "main")
    (repo / "main.txt").write_text("upstream\n")
    jj(repo, "bookmark", "move", "main", "--to", "@")
    assert task(ws, "ws", "status")["stale_main"]
    assert task(ws, "write", "stale.txt", "x", code=1)["code"] == "STALE_MAIN"
    jj(ws, "rebase", "-s", "@", "-d", "main")
    rebased = task(ws, "ws", "status")
    assert rebased["base_id"] == rebased["main_id"] and (ws / "main.txt").read_text() == "upstream\n"
    lock_test(ws, root)
    assert task(ws, "ws", "close", "--discard")["closed"]
    assert not ws.exists() and ws.name not in jj(repo, "workspace", "list")
    clean = Path(task(repo, "ws", "open", "Empty task")["path"])
    assert task(clean, "ws", "close")["closed"] and not clean.exists()
    jj(repo, "new", "-m", "Ignore a local file", "main")
    (repo / ".gitignore").write_text("local.txt\n")
    jj(repo, "bookmark", "move", "main", "--to", "@")
    ignored = Path(task(repo, "ws", "open", "Ignored file protection")["path"])
    (ignored / "local.txt").write_text("keep until discard\n")
    assert task(ignored, "ws", "close", code=1)["details"]["untracked"] == ["local.txt"]
    assert task(ignored, "ws", "close", "--discard")["closed"]
    assert task(repo, "read", "mcp", "--offset", "0", code=2)["code"] == "USAGE"
    mcp_test(repo)
    pinned_mcp_test(repo)
    snapshot_recovery_test(repo, root)
    conflict_test(root)
    tamper_test(root)
    edit_test(root)
    commit_gate_test(root)
    jj_bundle_test(root)
    open_base_test(root)
    file_ops_test(root)


with tempfile.TemporaryDirectory(prefix="loom-acceptance-") as directory:
    acceptance(Path(directory))
print("All acceptance scenarios passed.")
