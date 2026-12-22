use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    dir: PathBuf,
    repo: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "loom-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        jj(&repo, &["git", "init", "--colocate"]);
        jj(&repo, &["bookmark", "create", "main", "-r", "@"]);
        Self { dir, repo }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run(bin: &str, dir: &Path, args: &[&str]) -> Output {
    Command::new(bin)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}
fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "{:?}: {} {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn jj(dir: &Path, args: &[&str]) -> String {
    ok(run("jj", dir, args))
}
const BIN: &str = env!("CARGO_BIN_EXE_loom");

#[test]
fn open_uses_main_and_sets_description() {
    let f = Fixture::new();
    let out = ok(run(BIN, &f.repo, &["ws", "open", "Write the first task"]));
    assert!(out.contains("\"path\":"), "no workspace path in {out}");
    let ws = fs::read_dir(&f.dir)
        .unwrap()
        .map(|r| r.unwrap().path())
        .find(|p| p != &f.repo)
        .unwrap();
    assert_eq!(
        jj(&ws, &["log", "--no-graph", "-r", "@", "-T", "description"]),
        "Write the first task\n"
    );
    assert_eq!(
        jj(&ws, &["log", "--no-graph", "-r", "@-", "-T", "commit_id"]),
        jj(
            &f.repo,
            &["log", "--no-graph", "-r", "main", "-T", "commit_id"]
        )
    );
    let meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(ws.join(".jj/loom.json")).unwrap()).unwrap();
    let mut keys: Vec<_> = meta.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["base", "name", "repo"]);
    let name = ws.file_name().unwrap().to_str().unwrap();
    assert_eq!(meta["name"], name);
    assert_eq!(
        jj(&ws, &["log", "--no-graph", "-r", "@", "-T", "description"]),
        "Write the first task\n"
    );
    let bookmarks = jj(&f.repo, &["bookmark", "list"]);
    assert!(bookmarks.contains("main"), "{bookmarks}");
    assert!(!bookmarks.contains(name), "{bookmarks}");
}

fn run_stdin(bin: &str, dir: &Path, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(bin)
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}
fn field(out: &str, name: &str) -> String {
    serde_json::from_str::<serde_json::Value>(out).unwrap()[name]
        .as_str()
        .unwrap()
        .to_owned()
}
fn open(f: &Fixture, text: &str) -> (PathBuf, String) {
    let out = ok(run(BIN, &f.repo, &["ws", "open", text]));
    let path = field(&out, "path");
    (PathBuf::from(&path), path)
}

#[test]
fn workspace_flag_and_stdin_edits() {
    let f = Fixture::new();
    let (ws, path) = open(&f, "Edit from anywhere");
    let out = ok(run_stdin(
        BIN,
        &f.dir,
        &["-C", &path, "write", "notes.txt"],
        "one\ntwo\n",
    ));
    assert!(out.contains("notes.txt"), "{out}");
    let read = ok(run(BIN, &f.dir, &["-C", &path, "read", "notes.txt"]));
    assert_eq!(read, "1|one\n2|two\n");
    assert!(!read.contains("hash"), "{read}");
    let hunks = r#"[{"old":"two\n","new":"TWO\n"}]"#;
    ok(run_stdin(
        BIN,
        &f.dir,
        &["-C", &path, "edit", "notes.txt"],
        hunks,
    ));
    let read = ok(run(BIN, &f.dir, &["-C", &path, "read", "notes.txt"]));
    assert_eq!(read, "1|one\n2|TWO\n");
    let out = ok(run(BIN, &f.dir, &["-C", &path, "ws", "status"]));
    assert!(ws.join("notes.txt").is_file());
    assert!(out.contains("\"stale_main\":false"), "{out}");
}

#[test]
fn usage_errors_carry_syntax() {
    let f = Fixture::new();
    let (_ws, path) = open(&f, "Syntax hint");
    let out = run(BIN, &f.dir, &["-C", &path, "edit", "notes.txt", r#"[{"old":""}]"#]);
    assert_eq!(out.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["code"], "USAGE");
    assert_eq!(
        value["recovery"],
        "Usage: loom edit PATH HUNKS"
    );
    let out = run(
        BIN,
        &f.dir,
        &["-C", &path, "remove", "notes.txt", "--expected-hash", "abc"],
    );
    assert_eq!(out.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["recovery"], "Usage: loom remove PATH");
}

fn parsed(out: Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON ({err}): {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn accepted(out: String) -> serde_json::Value {
    serde_json::from_str(&out).unwrap_or_else(|err| panic!("invalid JSON ({err}): {out}"))
}

#[test]
fn tamper_detection_and_restore() {
    let f = Fixture::new();
    fs::write(f.repo.join(".gitignore"), "target/\n").unwrap();
    jj(&f.repo, &["util", "snapshot"]);
    jj(&f.repo, &["bookmark", "move", "main", "--to", "@"]);
    let (ws, _path) = open(&f, "Tamper task");
    let head = |ws: &Path| jj(ws, &["log", "--no-graph", "-r", "@", "-T", "commit_id"]);

    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
    assert_eq!(status["paths"], serde_json::json!([]));

    // Ignored paths written by a shell are not tampering.
    fs::create_dir_all(ws.join("target")).unwrap();
    fs::write(ws.join("target/x"), "build output").unwrap();
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
    assert!(status["paths"].as_array().unwrap().is_empty());

    let before = accepted(ok(run(BIN, &ws, &["write", "notes.txt", "one\n"])));
    let recorded = before["commit_id"].as_str().unwrap().to_owned();
    assert_eq!(recorded, head(&ws));

    // External edit.
    fs::write(ws.join("notes.txt"), "tampered\n").unwrap();
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], true);
    assert_eq!(status["paths"], serde_json::json!(["notes.txt"]));

    let refused = run(BIN, &ws, &["read", "notes.txt"]);
    assert_eq!(refused.status.code(), Some(1));
    let err = parsed(refused);
    assert_eq!(err["code"], "TAMPERED");
    assert_eq!(err["applied"], false);
    assert_eq!(err["details"]["paths"], serde_json::json!(["notes.txt"]));
    assert!(err["recovery"].as_str().unwrap().contains("loom tamper --restore"));

    let hunks = r#"[{"old":"one\n","new":"y\n"}]"#;
    let attempts: &[&[&str]] = &[
        &["edit", "notes.txt", hunks],
        &["write", "blocked.txt", "x"],
        &["read", "notes.txt"],
        &["remove", "notes.txt"],
        &["grep", "tampered"],
        &["list", "."],
        &["ws", "close", "--discard"],
        &["ws", "gc"],
    ];
    for args in attempts {
        let out = run(BIN, &ws, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(parsed(out)["code"], "TAMPERED", "{args:?}");
    }
    assert!(!ws.join("blocked.txt").exists());

    // tamper without --restore shows the diff and changes nothing.
    let shown = accepted(ok(run(BIN, &ws, &["tamper"])));
    assert_eq!(shown["tampered"], true);
    assert_eq!(shown["paths"], serde_json::json!(["notes.txt"]));
    assert!(
        shown["diff"].as_str().unwrap().contains("+tampered"),
        "{shown}"
    );
    assert_eq!(fs::read_to_string(ws.join("notes.txt")).unwrap(), "tampered\n");

    let restored = accepted(ok(run(BIN, &ws, &["tamper", "--restore"])));
    assert_eq!(restored["restored"], serde_json::json!(["notes.txt"]));
    assert_eq!(fs::read_to_string(ws.join("notes.txt")).unwrap(), "one\n");
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
    assert_eq!(status["paths"], serde_json::json!([]));
    assert!(ok(run(BIN, &ws, &["read", "notes.txt"])).contains("one"));
    ok(run(BIN, &ws, &["write", "after.txt", "normal\n"]));

    // External add.
    fs::write(ws.join("added.txt"), "new\n").unwrap();
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], true);
    assert_eq!(status["paths"], serde_json::json!(["added.txt"]));
    let restored = accepted(ok(run(BIN, &ws, &["tamper", "--restore"])));
    assert_eq!(restored["restored"], serde_json::json!(["added.txt"]));
    assert!(!ws.join("added.txt").exists());

    // External delete.
    fs::remove_file(ws.join("notes.txt")).unwrap();
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], true);
    assert_eq!(status["paths"], serde_json::json!(["notes.txt"]));
    let restored = accepted(ok(run(BIN, &ws, &["tamper", "--restore"])));
    assert_eq!(restored["restored"], serde_json::json!(["notes.txt"]));
    assert_eq!(fs::read_to_string(ws.join("notes.txt")).unwrap(), "one\n");
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
    assert!(status["paths"].as_array().unwrap().is_empty());
    ok(run(BIN, &ws, &["write", "final.txt", "done\n"]));

    // Clean edits with the search/replace syntax still track tamper.
    ok(run(
        BIN,
        &ws,
        &["edit", "notes.txt", r#"[{"old":"one","new":"edited"}]"#],
    ));
    assert_eq!(fs::read_to_string(ws.join("notes.txt")).unwrap(), "edited\n");
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
    fs::write(ws.join("notes.txt"), "external after edit\n").unwrap();
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], true);
    assert_eq!(status["paths"], serde_json::json!(["notes.txt"]));
    ok(run(BIN, &ws, &["tamper", "--restore"]));
    assert_eq!(fs::read_to_string(ws.join("notes.txt")).unwrap(), "edited\n");
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
    ok(run(
        BIN,
        &ws,
        &["edit", "notes.txt", r#"[{"old":"edited","new":"final edit"}]"#],
    ));
    assert_eq!(
        fs::read_to_string(ws.join("notes.txt")).unwrap(),
        "final edit\n"
    );
}

#[test]
fn edit_search_replace_and_insert() {
    let f = Fixture::new();
    let (ws, _path) = open(&f, "Edit semantics");
    let edit = |hunks: &str| run(BIN, &ws, &["edit", "file.txt", hunks]);
    let content = |path: &str| fs::read_to_string(ws.join(path)).unwrap();

    ok(run(BIN, &ws, &["write", "file.txt", "alpha\nbeta\nalpha\nbeta\n"]));

    let read = ok(run(BIN, &ws, &["read", "file.txt"]));
    assert_eq!(read, "1|alpha\n2|beta\n3|alpha\n4|beta\n");
    assert!(!read.contains("hash"), "{read}");
    assert!(serde_json::from_str::<serde_json::Value>(&read).is_err());
    let windowed = ok(run(BIN, &ws, &["read", "file.txt", "--offset", "2", "--limit", "2"]));
    assert_eq!(
        windowed,
        "2|beta\n3|alpha\n... 1 more lines; next offset 4\n"
    );
    let to_end = ok(run(BIN, &ws, &["read", "file.txt", "--offset", "2", "--limit", "3"]));
    assert_eq!(to_end, "2|beta\n3|alpha\n4|beta\n");
    assert_eq!(ok(run(BIN, &ws, &["read", "file.txt", "--offset", "5"])), "");

    ok(edit(r#"[{"old":"beta\nalpha","new":"beta\nALPHA"}]"#));
    assert_eq!(content("file.txt"), "alpha\nbeta\nALPHA\nbeta\n");

    let out = edit(r#"[{"old":"beta","new":"B"}]"#);
    assert_eq!(out.status.code(), Some(1));
    let err = parsed(out);
    assert_eq!(err["code"], "DRIFT");
    assert_eq!(err["details"]["failed_hunk"], 0);
    assert_eq!(err["details"]["kind"], "ambiguous");
    assert_eq!(err["details"]["match_count"], 2);
    assert_eq!(err["details"]["match_lines"], serde_json::json!([2, 4]));
    assert_eq!(content("file.txt"), "alpha\nbeta\nALPHA\nbeta\n");

    let out = edit(r#"[{"old":"betaX\nnext","new":"x"}]"#);
    assert_eq!(out.status.code(), Some(1));
    let err = parsed(out);
    assert_eq!(err["code"], "DRIFT");
    assert_eq!(err["details"]["failed_hunk"], 0);
    assert_eq!(err["details"]["kind"], "no_match");
    assert_eq!(err["details"]["hint_lines"], serde_json::json!([2, 4]));
    assert_eq!(content("file.txt"), "alpha\nbeta\nALPHA\nbeta\n");

    ok(edit(r#"[{"old":"beta","new":"BETA","replace_all":true}]"#));
    assert_eq!(content("file.txt"), "alpha\nBETA\nALPHA\nBETA\n");

    ok(run(BIN, &ws, &["write", "file.txt", "same\nA\nsame\nB\n"]));
    ok(edit(r#"[{"old":"same\nA","new":"one\nA"},{"old":"same\nB","new":"two\nB"}]"#));
    assert_eq!(content("file.txt"), "one\nA\ntwo\nB\n");

    let out = edit(r#"[{"old":"one","new":"ONE"},{"old":"absent","new":"x"}]"#);
    assert_eq!(out.status.code(), Some(1));
    let err = parsed(out);
    assert_eq!(err["code"], "DRIFT");
    assert_eq!(err["details"]["failed_hunk"], 1);
    assert_eq!(err["details"]["kind"], "no_match");
    assert_eq!(content("file.txt"), "one\nA\ntwo\nB\n");

    ok(run(BIN, &ws, &["write", "lines.txt", "b\nc\n"]));
    let insert = |hunks: &str| run(BIN, &ws, &["edit", "lines.txt", hunks]);
    ok(insert(r#"[{"line":0,"new":"a\n"}]"#));
    assert_eq!(content("lines.txt"), "a\nb\nc\n");
    ok(insert(r#"[{"line":1,"new":"x\n"}]"#));
    assert_eq!(content("lines.txt"), "a\nx\nb\nc\n");
    ok(insert(r#"[{"line":4,"new":"d\n"}]"#));
    assert_eq!(content("lines.txt"), "a\nx\nb\nc\nd\n");
    ok(insert(r#"[{"line":3,"new":"y"}]"#));
    assert_eq!(content("lines.txt"), "a\nx\nb\ny\nc\nd\n");
    let out = insert(r#"[{"line":7,"new":"z\n"}]"#);
    assert_eq!(out.status.code(), Some(1));
    let err = parsed(out);
    assert_eq!(err["code"], "DRIFT");
    assert_eq!(err["details"]["kind"], "out_of_range");
    assert_eq!(err["details"]["line"], 7);
    assert_eq!(err["details"]["line_count"], 6);
    assert_eq!(content("lines.txt"), "a\nx\nb\ny\nc\nd\n");

    ok(run(BIN, &ws, &["write", "tail.txt", "tail"]));
    ok(run(BIN, &ws, &["edit", "tail.txt", r#"[{"line":1,"new":"more\n"}]"#]));
    assert_eq!(content("tail.txt"), "tail\nmore\n");
    ok(run(BIN, &ws, &["write", "empty.txt", ""]));
    ok(run(BIN, &ws, &["edit", "empty.txt", r#"[{"line":0,"new":"first"}]"#]));
    assert_eq!(content("empty.txt"), "first");

    for bad in [
        r#"[{"old":"","new":"y"}]"#,
        r#"[{"old":"x"}]"#,
        r#"[{"old":"x","line":1,"new":"y"}]"#,
        r#"[{"old":"x","new":"y","extra":1}]"#,
        r#"[{"old":"x","new":"y","replace_all":"yes"}]"#,
        r#"[{"line":"1","new":"y"}]"#,
        r#"[{"line":0,"new":""}]"#,
        r#"[{"line":0,"new":"y","replace_all":true}]"#,
        r#"[]"#,
    ] {
        let out = edit(bad);
        assert_eq!(out.status.code(), Some(2), "{bad}");
        assert_eq!(parsed(out)["code"], "USAGE", "{bad}");
    }

    ok(run(BIN, &ws, &["write", "plain.txt", "one\n"]));
    ok(run(BIN, &ws, &["write", "plain.txt", "two\n"]));
    assert_eq!(content("plain.txt"), "two\n");
    ok(run(BIN, &ws, &["remove", "plain.txt"]));
    assert!(!ws.join("plain.txt").exists());
    let out = run(BIN, &ws, &["remove", "plain.txt"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parsed(out)["code"], "IO_FAILURE");
}

#[test]
fn history_operations_are_removed() {
    let f = Fixture::new();
    let (_ws, path) = open(&f, "No wrappers");
    let cases: &[&[&str]] = &[
        &["log"],
        &["diff"],
        &["new"],
        &["describe", "x"],
        &["squash"],
        &["split", r#"["notes.txt"]"#],
        &["rebase"],
        &["abandon"],
        &["restore", "base"],
    ];
    for args in cases {
        let mut full = vec!["-C", path.as_str()];
        full.extend_from_slice(args);
        let out = run(BIN, &f.dir, &full);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let value = parsed(out);
        assert_eq!(value["code"], "USAGE", "{args:?}");
    }
    let help = ok(run(BIN, &f.repo, &["--help"]));
    for name in [
        "log", "diff", "new", "describe", "squash", "split", "rebase", "abandon", "restore",
    ] {
        assert!(
            !help.lines().any(|line| line.trim_start().starts_with(&format!("{name} "))),
            "{name} still in help:\n{help}"
        );
    }
    for (name, cli) in [
        ("read", "read"),
        ("edit", "edit"),
        ("write", "write"),
        ("remove", "remove"),
        ("list", "list"),
        ("grep", "grep"),
        ("ws_open", "ws open"),
        ("ws_status", "ws status"),
        ("ws_close", "ws close"),
        ("ws_list", "ws list"),
        ("ws_gc", "ws gc"),
        ("tamper", "tamper"),
    ] {
        assert!(
            help.lines().any(|line| line.trim_start().starts_with(&format!("{cli} "))),
            "{name} missing from help:\n{help}"
        );
    }
}

#[test]
fn clean_operations_stay_untampered_with_plain_jj() {
    let f = Fixture::new();
    let (ws, _path) = open(&f, "Plain jj history");
    ok(run(BIN, &ws, &["write", "a.txt", "one\ntwo\n"]));
    // The agent uses jj directly for history; loom must not flag it as tampering.
    jj(&ws, &["new", "-m", "Second", "-r", "@"]);
    ok(run(BIN, &ws, &["write", "b.txt", "x\n"]));
    jj(&ws, &["describe", "-m", "Renamed"]);
    jj(&ws, &["squash", "--use-destination-message"]);
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
    assert!(status["paths"].as_array().unwrap().is_empty());
    ok(run(BIN, &ws, &["write", "c.txt", "y\n"]));
}

#[test]
fn gc_removes_only_empty_unlocked_workspaces() {
    let f = Fixture::new();
    let (_kept, kept_path) = open(&f, "Has work");
    ok(run(
        BIN,
        &f.dir,
        &["-C", &kept_path, "write", "work.txt", "x"],
    ));
    let (orphan, orphan_path) = open(&f, "Left empty");
    let out = ok(run(BIN, &f.repo, &["ws", "gc"]));
    let value: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["removed"].as_array().unwrap().len(), 1);
    assert_eq!(value["removed"][0]["path"], orphan_path.as_str());
    assert_eq!(value["kept"][0]["path"], kept_path.as_str());
    assert_eq!(value["kept"][0]["reason"], "unlanded work");
    assert!(!orphan.exists());
    let list = ok(run(BIN, &f.repo, &["ws", "list"]));
    assert!(list.contains("Has work"), "{list}");
    assert!(!list.contains("Left empty"), "{list}");
}

#[test]
fn grep_supports_regex_flags_limit_and_errors() {
    let f = Fixture::new();
    let (_ws, path) = open(&f, "Grep task");
    ok(run(
        BIN,
        &f.dir,
        &["-C", &path, "write", "g.txt", "alpha\nbeta\ngamma\ndelta\n"],
    ));
    let out = ok(run(
        BIN,
        &f.dir,
        &["-C", &path, "grep", "alpha|gamma"],
    ));
    assert_eq!(out, "g.txt:1|alpha\ng.txt:3|gamma\n");
    assert!(serde_json::from_str::<serde_json::Value>(&out).is_err());

    let out = ok(run(BIN, &f.dir, &["-C", &path, "grep", "^[bd]"]));
    assert_eq!(out, "g.txt:2|beta\ng.txt:4|delta\n");

    assert_eq!(
        ok(run(BIN, &f.dir, &["-C", &path, "grep", "BETA"])),
        ""
    );
    let out = ok(run(
        BIN,
        &f.dir,
        &["-C", &path, "grep", "BETA", "--ignore-case"],
    ));
    assert_eq!(out, "g.txt:2|beta\n");

    let out = ok(run(BIN, &f.dir, &["-C", &path, "grep", "beta"]));
    assert_eq!(out, "g.txt:2|beta\n");

    let out = run(BIN, &f.dir, &["-C", &path, "grep", "("]);
    assert_eq!(out.status.code(), Some(2));
    let err = parsed(out);
    assert_eq!(err["code"], "USAGE");
    assert!(
        err["message"].as_str().unwrap().contains("regex"),
        "{err}"
    );

    ok(run(
        BIN,
        &f.dir,
        &["-C", &path, "write", "many.txt", "hit\nhit\nhit\nhit\n"],
    ));
    let out = ok(run(
        BIN,
        &f.dir,
        &["-C", &path, "grep", "hit", "many.txt", "--limit", "2"],
    ));
    assert_eq!(out, "many.txt:1|hit\nmany.txt:2|hit\n");
}
