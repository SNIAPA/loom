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
            "taskws-test-{}-{}",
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
const BIN: &str = env!("CARGO_BIN_EXE_taskws");

#[test]
fn open_uses_main_and_sets_description() {
    let f = Fixture::new();
    let out = ok(run(BIN, &f.repo, &["task", "open", "Write the first task"]));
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
    let out = ok(run(BIN, &f.repo, &["task", "open", text]));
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
    let out = ok(run(BIN, &f.dir, &["-C", &path, "task", "status"]));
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
        "Usage: taskws remove PATH --expected-hash EXPECTED-HASH"
    );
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
    let out = ok(run(BIN, &f.repo, &["task", "gc"]));
    let value: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["removed"].as_array().unwrap().len(), 1);
    assert_eq!(value["removed"][0]["path"], orphan_path.as_str());
    assert_eq!(value["kept"][0]["path"], kept_path.as_str());
    assert_eq!(value["kept"][0]["reason"], "unlanded work");
    assert!(!orphan.exists());
    let list = ok(run(BIN, &f.repo, &["task", "list"]));
    assert!(list.contains("Has work"), "{list}");
    assert!(!list.contains("Left empty"), "{list}");
}
