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
    let value: serde_json::Value = serde_json::from_str(&read).unwrap();
    let hash = value["lines"][1]["hash"].as_str().unwrap().to_owned();
    assert_eq!(value["lines"][1]["text"], "two");
    let hunks = format!(r#"[{{"line":2,"hashes":["{hash}"],"content":"TWO\n"}}]"#);
    ok(run_stdin(
        BIN,
        &f.dir,
        &["-C", &path, "edit", "notes.txt"],
        &hunks,
    ));
    let read = ok(run(BIN, &f.dir, &["-C", &path, "read", "notes.txt"]));
    assert!(read.contains("\"text\":\"TWO\""), "{read}");
    let out = ok(run(BIN, &f.dir, &["-C", &path, "ws", "status"]));
    assert!(ws.join("notes.txt").is_file());
    assert!(out.contains("\"stale_main\":false"), "{out}");
}

#[test]
fn usage_errors_carry_syntax() {
    let f = Fixture::new();
    let (_ws, path) = open(&f, "Syntax hint");
    let out = run(BIN, &f.dir, &["-C", &path, "remove", "notes.txt"]);
    assert_eq!(out.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        value["recovery"],
        "Usage: loom remove PATH --expected-hash EXPECTED-HASH"
    );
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

fn meta_head(ws: &Path) -> String {
    let raw = fs::read_to_string(ws.join(".jj/loom.json")).unwrap();
    let meta: serde_json::Value = serde_json::from_str(&raw).unwrap();
    meta["head"].as_str().unwrap().to_owned()
}

#[test]
fn tamper_detection_and_restore() {
    let f = Fixture::new();
    fs::write(f.repo.join(".gitignore"), "target/\n").unwrap();
    jj(&f.repo, &["util", "snapshot"]);
    jj(&f.repo, &["bookmark", "move", "main", "--to", "@"]);
    let (ws, _path) = open(&f, "Tamper task");
    let head = |ws: &Path| jj(ws, &["log", "--no-graph", "-r", "@", "-T", "commit_id"]);
    assert_eq!(meta_head(&ws), head(&ws));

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
    assert_eq!(meta_head(&ws), recorded);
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
    assert_eq!(err["details"]["expected"], recorded.as_str());
    assert_eq!(err["details"]["actual"], head(&ws).as_str());
    assert_eq!(err["details"]["paths"], serde_json::json!(["notes.txt"]));
    assert!(err["recovery"].as_str().unwrap().contains("loom tamper --restore"));

    let hunks = r#"[{"line":1,"hashes":["x"],"content":"y\n"}]"#;
    let attempts: &[&[&str]] = &[
        &["edit", "notes.txt", hunks],
        &["write", "blocked.txt", "x"],
        &["read", "notes.txt"],
        &["remove", "notes.txt", "--expected-hash", "abc"],
        &["grep", "tampered"],
        &["list", "."],
        &["log"],
        &["diff"],
        &["new"],
        &["describe", "x"],
        &["squash"],
        &["split", r#"["notes.txt"]"#],
        &["rebase"],
        &["abandon"],
        &["restore", "base", "--paths", r#"["notes.txt"]"#],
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
    assert_eq!(shown["expected"], recorded.as_str());
    assert_eq!(shown["paths"], serde_json::json!(["notes.txt"]));
    assert!(
        shown["diff"].as_str().unwrap().contains("+tampered"),
        "{shown}"
    );
    assert_eq!(fs::read_to_string(ws.join("notes.txt")).unwrap(), "tampered\n");
    assert_eq!(meta_head(&ws), recorded);

    let restored = accepted(ok(run(BIN, &ws, &["tamper", "--restore"])));
    assert_eq!(restored["restored"], serde_json::json!(["notes.txt"]));
    assert_eq!(fs::read_to_string(ws.join("notes.txt")).unwrap(), "one\n");
    assert_eq!(meta_head(&ws), head(&ws));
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
    assert_eq!(meta_head(&ws), head(&ws));
}

#[test]
fn clean_operations_record_head() {
    let f = Fixture::new();
    let (ws, _path) = open(&f, "Head tracking");
    assert_eq!(
        meta_head(&ws),
        jj(&ws, &["log", "--no-graph", "-r", "@", "-T", "commit_id"])
    );
    ok(run(BIN, &ws, &["write", "a.txt", "one\ntwo\n"]));
    assert_eq!(
        meta_head(&ws),
        jj(&ws, &["log", "--no-graph", "-r", "@", "-T", "commit_id"])
    );
    ok(run(BIN, &ws, &["new", "Second"]));
    assert_eq!(
        meta_head(&ws),
        jj(&ws, &["log", "--no-graph", "-r", "@", "-T", "commit_id"])
    );
    ok(run(BIN, &ws, &["write", "b.txt", "x\n"]));
    ok(run(BIN, &ws, &["describe", "Renamed"]));
    assert_eq!(
        meta_head(&ws),
        jj(&ws, &["log", "--no-graph", "-r", "@", "-T", "commit_id"])
    );
    ok(run(BIN, &ws, &["squash"]));
    assert_eq!(
        meta_head(&ws),
        jj(&ws, &["log", "--no-graph", "-r", "@", "-T", "commit_id"])
    );
    let status = accepted(ok(run(BIN, &ws, &["ws", "status"])));
    assert_eq!(status["tampered"], false);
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
