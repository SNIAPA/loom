use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::jj::{Jj, Revision, decode, fileset};
use crate::lock::Lock;

const MAIN: &str = "bookmarks(exact:\"main\")";
const META: &str = ".jj/loom.json";
const PENDING: &str = ".jj/loom-pending.json";

#[derive(Serialize, Deserialize)]
struct Meta {
    name: String,
    repo: PathBuf,
    base: String,
    head: String,
}

#[derive(Serialize, Deserialize)]
pub struct Pending {
    pub track: Option<String>,
}

pub struct Session {
    pub path: PathBuf,
    pub jj: Jj,
    meta: Meta,
    lock: Lock,
}

#[derive(Serialize)]
pub struct State {
    pub checkpoint: String,
    pub change_id: String,
    pub commit_id: String,
    pub main_id: String,
    pub base_id: String,
    pub stale_main: bool,
    pub files: Vec<Value>,
    pub conflicts: Vec<Value>,
    pub tampered: bool,
    pub paths: Vec<String>,
}

pub struct View {
    pub head: Revision,
    pub main: Revision,
    pub stack: Vec<Revision>,
    pub base: String,
}

impl View {
    pub fn resolve(&self, input: &str, owned: bool) -> Result<&str> {
        match input {
            "base" if !owned => return Ok(&self.base),
            "main" if !owned => return Ok(&self.main.commit_id),
            "@" if !owned
                || self
                    .stack
                    .iter()
                    .any(|r| r.commit_id == self.head.commit_id) =>
            {
                return Ok(&self.head.commit_id);
            }
            _ => {}
        }
        let mut matches = self.stack.iter().filter(|r| {
            !input.is_empty() && (r.commit_id.starts_with(input) || r.change_id.starts_with(input))
        });
        if let Some(rev) = matches.next()
            && matches.next().is_none()
        {
            return Ok(&rev.commit_id);
        }
        Err(Error::new(
            "OUT_OF_SCOPE",
            "Revision is not an unambiguous workspace revision or permitted alias",
        )
        .details(json!({"revision": input})))
    }
}

pub fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes =
        serde_json::to_vec(value).map_err(|err| Error::new("IO_FAILURE", err.to_string()))?;
    let temp = path.with_extension("tmp");
    fs::write(&temp, bytes)?;
    fs::rename(temp, path)?;
    Ok(())
}

fn summary_paths(jj: &Jj, from: &str, to: &str) -> Option<Vec<String>> {
    let out = jj
        .run([
            "--ignore-working-copy",
            "diff",
            "--summary",
            "--from",
            from,
            "--to",
            to,
        ])
        .ok()?;
    Some(
        out.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| match line.trim().split_once(' ') {
                Some((_, path)) => path.trim().to_owned(),
                None => line.trim().to_owned(),
            })
            .collect(),
    )
}

fn check_head(jj: &Jj, expected: &str) -> Result<()> {
    let actual = jj.one("@")?.commit_id;
    if actual == expected {
        return Ok(());
    }
    let mut details = json!({"expected": expected, "actual": actual});
    if let Some(paths) = summary_paths(jj, expected, &actual) {
        details["paths"] = json!(paths);
    }
    Err(
        Error::new("TAMPERED", "Workspace head differs from the commit loom recorded")
            .details(details)
            .recovery("loom tamper to view the changes; loom tamper --restore to restore"),
    )
}

impl Session {
    pub fn open(repo: &Path, text: &str, wait: Duration) -> Result<Self> {
        let repo = Jj::root(repo)?;
        if repo.0.join(META).is_file() {
            return Err(Error::new(
                "OUT_OF_SCOPE",
                "Open new workspaces from the source repository, not a workspace",
            ));
        }
        repo.snapshot()?;
        let base = repo.one(MAIN)?.commit_id;
        let stem =
            repo.0.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
                Error::new("IO_FAILURE", "Repository needs a UTF-8 directory name")
            })?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = format!("{stem}-{time:x}-{:x}", std::process::id());
        let path = repo.0.with_file_name(&name);
        let path_arg = path
            .to_str()
            .ok_or_else(|| Error::new("IO_FAILURE", "Workspace path is not UTF-8"))?;
        // Reserve the destination before jj registers it.
        fs::create_dir(&path)?;
        if let Err(err) = repo.run([
            "workspace",
            "add",
            "--no-colocate",
            "--sparse-patterns",
            "full",
            "--name",
            &name,
            "-r",
            &base,
            &format!("--message={text}"),
            "--",
            path_arg,
        ]) {
            let _ = fs::remove_dir(&path);
            return Err(err);
        }
        let setup = (|| {
            let lock = Lock::take(&path, "ws_open", wait)?;
            let jj = Jj(path.clone());
            let head = jj.one("@")?.commit_id;
            let meta = Meta {
                name: name.clone(),
                repo: repo.0.clone(),
                base,
                head,
            };
            atomic_json(&path.join(META), &meta)?;
            Ok(Self {
                jj,
                path: path.clone(),
                meta,
                lock,
            })
        })();
        if setup.is_err() {
            if repo
                .run(["--ignore-working-copy", "workspace", "forget", "--", &name])
                .is_ok()
            {
                let _ = fs::remove_dir_all(&path);
            }
            return setup.map_err(|err: Box<Error>| err.details(json!({"path": path})).unknown());
        }
        setup
    }

    pub fn attach(path: &Path, op: &str, wait: Duration) -> Result<Self> {
        let jj = Jj::root(path)?;
        let path = jj.0.clone();
        if !path.join(META).is_file() {
            return Err(Error::new(
                "OUT_OF_SCOPE",
                "Not a loom workspace; run inside one or pass -C PATH",
            )
            .recovery("cd <workspace> or pass -C <workspace> to loom"));
        }
        let lock = Lock::take(&path, op, wait)?;
        let meta: Meta = decode(&fs::read_to_string(path.join(META))?)?;
        if path != meta.repo.with_file_name(&meta.name) || !meta.repo.is_dir() {
            return Err(Error::new(
                "OUT_OF_SCOPE",
                "Workspace has moved or its source repository is missing",
            ));
        }
        Ok(Self {
            path,
            jj,
            meta,
            lock,
        })
    }

    pub fn mark(&mut self, name: &str) -> Result<()> {
        self.lock.mark(name)
    }

    pub fn view(&self) -> Result<View> {
        let head = self.jj.one("@")?;
        let main = self.jj.one(MAIN)?;
        let base = self.meta.base.clone();
        if !(base.len() == 40 || base.len() == 64) || !base.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::new("JJ_FAILURE", "Invalid recorded base commit ID"));
        }
        let mut stack = self.jj.log(&format!(
            "::{} ~ ::{base} ~ ::{}",
            head.commit_id, main.commit_id
        ))?;
        // Follow the single-parent chain, rejecting external merges or a detached base.
        let mut ordered = Vec::new();
        let mut next = head.commit_id.as_str();
        while let Some(i) = stack.iter().position(|r| r.commit_id == next) {
            let rev = stack.swap_remove(i);
            if rev.parents.len() != 1 {
                return Err(Error::new("OUT_OF_SCOPE", "Workspace stack is not linear"));
            }
            ordered.push(rev);
            next = &ordered.last().unwrap().parents[0];
        }
        if !stack.is_empty()
            || (next != base
                && self
                    .jj
                    .log(&format!("{next} & ::{} & {base}::", main.commit_id))?
                    .is_empty())
        {
            return Err(Error::new(
                "OUT_OF_SCOPE",
                "Workspace stack no longer descends from its recorded base",
            ));
        }
        // A landed prefix becomes the effective base, never a mutable revision.
        let base = next.to_owned();
        Ok(View {
            head,
            main,
            stack: ordered,
            base,
        })
    }

    pub fn state_for(&self, view: &View) -> Result<State> {
        let files = self.jj.diff_entries(&view.base, &view.head.commit_id)?;
        let mut conflicts = Vec::new();
        for rev in view
            .stack
            .iter()
            .chain(std::iter::once(&view.head).filter(|_| view.stack.is_empty()))
        {
            if rev.conflict {
                let rows = self.jj.run([
                    "--ignore-working-copy",
                    "file",
                    "list",
                    "-r",
                    &rev.commit_id,
                    "-T",
                    r#"if(conflict, json(path) ++ "\n")"#,
                ])?;
                let paths: Vec<String> = rows.lines().map(decode).collect::<Result<_>>()?;
                conflicts.push(json!({"commit_id": rev.commit_id, "paths": paths}));
            }
        }
        let tampered = view.head.commit_id != self.meta.head;
        let paths = if tampered {
            summary_paths(&self.jj, &self.meta.head, &view.head.commit_id).unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(State {
            checkpoint: view.head.commit_id.clone(),
            change_id: view.head.change_id.clone(),
            commit_id: view.head.commit_id.clone(),
            main_id: view.main.commit_id.clone(),
            base_id: view.base.clone(),
            stale_main: view.base != view.main.commit_id,
            files,
            conflicts,
            tampered,
            paths,
        })
    }

    pub fn state(&self) -> Result<State> {
        self.state_for(&self.view()?)
    }

    pub fn check_pending(&self) -> Result<()> {
        if self.path.join(PENDING).try_exists()? {
            return Err(
                Error::new("JJ_FAILURE", "A previous mutation needs reconciliation").unknown(),
            );
        }
        Ok(())
    }

    pub fn check_tampered(&self) -> Result<()> {
        self.check_pending()?;
        self.jj.snapshot()?;
        check_head(&self.jj, &self.meta.head)
    }

    pub fn record_head(&mut self, head: &str) -> Result<()> {
        self.meta.head = head.to_owned();
        atomic_json(&self.path.join(META), &self.meta)
    }

    pub fn tamper(&mut self, restore: bool) -> Result<Value> {
        self.check_pending()?;
        self.jj.snapshot()?;
        let expected = self.meta.head.clone();
        let actual = self.jj.one("@")?.commit_id;
        let paths = summary_paths(&self.jj, &expected, &actual).unwrap_or_default();
        if !restore {
            let diff = self.jj.run([
                "--ignore-working-copy",
                "diff",
                "--git",
                "--from",
                &expected,
                "--to",
                &actual,
            ])?;
            return Ok(json!({
                "expected": expected,
                "actual": actual,
                "tampered": actual != expected,
                "paths": paths,
                "diff": diff,
            }));
        }
        if actual != expected {
            self.jj.run(["restore", "--from", &expected, "--to", "@"])?;
            self.jj.snapshot()?;
        }
        let head = self.jj.one("@")?.commit_id;
        // Restoring rewrites @ with a new committer timestamp, so the commit ID
        // can differ even when the restored content matches the recorded head.
        if head != expected
            && !summary_paths(&self.jj, &expected, &head).is_some_and(|paths| paths.is_empty())
        {
            let mut details = json!({"expected": expected, "actual": head});
            if let Some(remaining) = summary_paths(&self.jj, &expected, &head) {
                details["paths"] = json!(remaining);
            }
            return Err(Error::new(
                "TAMPERED",
                "Workspace still differs from the recorded head after restore",
            )
            .applied()
            .details(details)
            .recovery("loom tamper"));
        }
        self.record_head(&head)?;
        Ok(json!({"expected": expected, "head": head, "restored": paths}))
    }

    pub fn prepare(&self, allow_stale: bool) -> Result<View> {
        self.check_pending()?;
        self.jj.snapshot()?;
        check_head(&self.jj, &self.meta.head)?;
        let view = self.view()?;
        if !allow_stale && view.base != view.main.commit_id {
            return Err(
                Error::new("STALE_MAIN", "Main has moved since the workspace base")
                    .state(json!(self.state_for(&view)?))
                    .recovery("rebase"),
            );
        }
        Ok(view)
    }

    pub fn pending(&self, track: Option<String>) -> Result<()> {
        atomic_json(&self.path.join(PENDING), &Pending { track })
    }

    pub fn clear_pending(&self) -> Result<()> {
        match fs::remove_file(self.path.join(PENDING)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    pub fn reconcile(&mut self) -> Result<State> {
        let pending = self.path.join(PENDING);
        if !pending.try_exists()? {
            self.jj.snapshot()?;
            return self.state();
        }
        (|| {
            let record: Pending = decode(&fs::read_to_string(&pending)?)?;
            if let Some(ref relative) = record.track {
                let file = crate::files::resolve(&self.path, relative)?;
                if file.disk.is_file() {
                    self.jj.run([
                        "file",
                        "track",
                        "--include-ignored",
                        "--",
                        &fileset(relative),
                    ])?;
                }
            }
            self.jj.snapshot()?;
            let head = self.jj.one("@")?.commit_id;
            self.record_head(&head)?;
            let state = self.state()?;
            self.clear_pending()?;
            Ok(state)
        })()
        .map_err(|err: Box<Error>| err.unknown())
    }

    pub fn mutation_state(&self) -> Result<Value> {
        self.state()
            .map(|state| json!(state))
            .map_err(|err| err.unknown())
    }

    pub fn finish_history(&mut self, new_base: Option<String>) -> Result<Value> {
        if let Some(base) = new_base {
            self.meta.base = base;
        }
        let head = self
            .jj
            .one("@")
            .map_err(|err| err.unknown())?
            .commit_id;
        self.record_head(&head).map_err(|e| e.unknown())?;
        let state = self.state().map_err(|err| err.unknown())?;
        if !state.conflicts.is_empty() {
            return Err(
                Error::new("CONFLICT", "History updated with unresolved conflicts")
                    .applied()
                    .state(json!(state))
                    .recovery("Read the conflicted paths and edit or restore them"),
            );
        }
        Ok(json!(state))
    }

    pub fn guard_rewrite(&self, view: &View, target: &str) -> Result<()> {
        let owned = view
            .stack
            .iter()
            .map(|r| r.commit_id.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        let shared =
            format!("{target}:: & (bookmarks() | tags() | remote_bookmarks() | remote_tags())");
        let template = format!(
            "if(working_copies.filter(|w| w.name() != {}).len() > 0, \"shared\\n\")",
            json!(self.meta.name)
        );
        let shared_workspaces = self
            .jj
            .log_lines(&format!("{target}::"), &template)?;
        let external = format!("({target}:: ~ ({owned})) | ({shared})");
        if !shared_workspaces.is_empty() || !self.jj.log(&external)?.is_empty() {
            return Err(Error::new(
                "OUT_OF_SCOPE",
                "Rewriting this revision could affect a bookmark or another workspace",
            ));
        }
        Ok(())
    }

    pub fn close(&self, discard: bool) -> Result<Value> {
        let view = self.prepare(true)?;
        let state = self.state_for(&view)?;
        if !discard {
            let untracked = crate::files::untracked(self, &view.head.commit_id)?;
            if !untracked.is_empty() || view.stack.iter().any(|r| !r.empty) {
                return Err(
                    Error::new("OUT_OF_SCOPE", "Workspace contains unlanded work")
                        .details(json!({"unlanded": true, "untracked": untracked}))
                        .state(json!(state))
                        .recovery("ws close --discard"),
                );
            }
        }
        Jj(self.meta.repo.clone()).run([
            "--ignore-working-copy",
            "workspace",
            "forget",
            "--",
            &self.meta.name,
        ])?;
        fs::remove_dir_all(&self.path)
            .map_err(|err| Error::new("IO_FAILURE", err.to_string()).unknown())?;
        Ok(json!({"closed": true, "path": self.path, "state": state}))
    }
}

fn source_repo(path: &Path) -> Result<PathBuf> {
    let root = Jj::root(path)?;
    if root.0.join(META).is_file() {
        let meta: Meta = decode(&fs::read_to_string(root.0.join(META))?)?;
        return Ok(meta.repo);
    }
    Ok(root.0)
}

fn workspace_list(repo: &Path) -> Result<Vec<(PathBuf, Meta)>> {
    let parent = repo
        .parent()
        .ok_or_else(|| Error::new("IO_FAILURE", "Repository has no parent directory"))?;
    let mut found = Vec::new();
    for entry in fs::read_dir(parent)? {
        let path = entry?.path();
        if path == repo || !path.join(META).is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(path.join(META)) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Meta>(&raw) else {
            continue;
        };
        if meta.repo == repo {
            found.push((path, meta));
        }
    }
    found.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    Ok(found)
}

fn probe_lock(path: &Path) -> Result<Value> {
    match Lock::take(path, "ws_probe", Duration::ZERO) {
        Ok(_lock) => Ok(Value::Null),
        Err(err) if err.code == "LOCKED" => Ok(err.details["holder"].clone()),
        Err(err) => Err(err),
    }
}

pub fn list_workspaces(path: &Path) -> Result<Value> {
    let repo = source_repo(path)?;
    let mut rows = Vec::new();
    for (ws, meta) in workspace_list(&repo)? {
        let holder = probe_lock(&ws)?;
        let jj = Jj(ws.clone());
        let head = jj.one("@").ok();
        rows.push(json!({
            "name": meta.name,
            "path": ws,
            "description": head.as_ref().map(|r| r.description.clone()),
            "empty": head.as_ref().map(|r| r.empty),
            "locked": holder,
        }));
    }
    Ok(json!({"repo": repo, "workspaces": rows}))
}

pub fn gc_workspaces(path: &Path) -> Result<Value> {
    let repo = source_repo(path)?;
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    for (ws, meta) in workspace_list(&repo)? {
        let lock = match Lock::take(&ws, "ws_gc", Duration::ZERO) {
            Ok(lock) => lock,
            Err(err) if err.code == "LOCKED" => {
                kept.push(json!({"name": meta.name, "path": ws, "reason": "locked", "holder": err.details["holder"].clone()}));
                continue;
            }
            Err(err) => {
                kept.push(json!({"name": meta.name, "path": ws, "reason": err.message}));
                continue;
            }
        };
        let jj = Jj(ws.clone());
        let snapshot = jj.snapshot();
        if snapshot.is_ok() {
            check_head(&jj, &meta.head)?;
        }
        let empty = snapshot.is_ok_and(|_| jj.one("@").is_ok_and(|rev| rev.empty));
        if !empty {
            kept.push(json!({"name": meta.name, "path": ws, "reason": "unlanded work"}));
            drop(lock);
            continue;
        }
        let outcome = Jj(repo.clone())
            .run([
                "--ignore-working-copy",
                "workspace",
                "forget",
                "--",
                &meta.name,
            ])
            .and_then(|_| fs::remove_dir_all(&ws).map_err(Into::into));
        match outcome {
            Ok(()) => {
                drop(lock);
                removed.push(json!({"name": meta.name, "path": ws}));
            }
            Err(err) => {
                drop(lock);
                kept.push(json!({"name": meta.name, "path": ws, "reason": err.message}));
            }
        }
    }
    Ok(json!({"repo": repo, "removed": removed, "kept": kept}))
}
