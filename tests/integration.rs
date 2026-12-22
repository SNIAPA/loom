use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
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
