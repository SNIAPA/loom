use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use serde_json::json;

use crate::error::{Error, Result};
use crate::jj::fileset;
use crate::session::Session;

pub struct WorkspaceFile {
    pub disk: PathBuf,
    pub relative: String,
}

fn administrative(component: &std::ffi::OsStr) -> bool {
    component == ".jj" || component == ".git"
}

pub fn resolve(root: &Path, input: &str) -> Result<WorkspaceFile> {
    let escape = || {
        Error::new(
            "ESCAPE",
            "Path must stay inside the workspace and outside repository metadata",
        )
        .details(json!({"path": input}))
    };
    let mut disk = root.to_owned();
    for part in Path::new(input).components() {
        match part {
            Component::CurDir => continue,
            Component::Normal(part) if !administrative(part) => disk.push(part),
            _ => return Err(escape()),
        }
        match fs::symlink_metadata(&disk) {
            Ok(_) => {
                disk = disk.canonicalize().map_err(|err| {
                    if err.kind() == io::ErrorKind::NotFound {
                        escape()
                    } else {
                        err.into()
                    }
                })?;
                let relative = disk.strip_prefix(root).map_err(|_| escape())?;
                if relative.components().any(|c| administrative(c.as_os_str())) {
                    return Err(escape());
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    let relative = disk
        .strip_prefix(root)
        .map_err(|_| escape())?
        .to_str()
        .ok_or_else(|| Error::new("IO_FAILURE", "Resolved path is not UTF-8"))?
        .to_owned();
    Ok(WorkspaceFile { disk, relative })
}

pub fn hash(bytes: &[u8]) -> String {
    let mut value = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        value = (value ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
    }
    format!("{value:016x}")
}

fn anchor(file_hash: &str, index: usize, line: &str) -> String {
    hash(format!("{file_hash}:{index}:{line}").as_bytes())
}

fn ordinary(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta)),
        Ok(_) => Err(Error::new("IO_FAILURE", "Path is not a regular file")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn text(file: &WorkspaceFile) -> Result<String> {
    if ordinary(&file.disk)?.is_none() {
        return Err(Error::new("IO_FAILURE", "File does not exist"));
    }
    Ok(fs::read_to_string(&file.disk)?)
}

fn line_text(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

pub fn read(session: &Session, path: &str, offset: usize, limit: usize) -> Result {
    let file = resolve(&session.path, path)?;
    let content = text(&file)?;
    let digest = hash(content.as_bytes());
    let lines: Vec<_> = content.split_inclusive('\n').enumerate().skip(offset - 1).take(limit)
        .map(|(i, line)| json!({"number": i + 1, "text": line_text(line), "hash": anchor(&digest, i + 1, line)})).collect();
    Ok(json!({"path": file.relative, "hash": digest, "lines": lines}))
}

fn drift(path: &str, failed_hunks: Vec<usize>, hash: Option<&str>) -> Box<Error> {
    Error::new(
        "DRIFT",
        "File or edit anchors no longer match the expected version",
    )
    .details(json!({"path": path, "failed_hunks": failed_hunks, "actual_hash": hash}))
    .recovery("read the current file and retry with fresh hashes")
}

fn current(file: &WorkspaceFile) -> Result<Option<String>> {
    ordinary(&file.disk)?
        .map(|_| {
            fs::read(&file.disk)
                .map(|bytes| hash(&bytes))
                .map_err(Into::into)
        })
        .transpose()
}

static TEMP: AtomicU64 = AtomicU64::new(0);

fn replace(file: &Path, bytes: &[u8], create: bool) -> Result<()> {
    let parent = file
        .parent()
        .ok_or_else(|| Error::new("IO_FAILURE", "No parent directory"))?;
    let permissions = if create {
        None
    } else {
        ordinary(file)?.map(|meta| meta.permissions())
    };
    let (mut temp, stage) = loop {
        let stage = parent.join(format!(
            ".loom-{}-{}.tmp",
            std::process::id(),
            TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new().write(true).create_new(true).open(&stage) {
            Ok(temp) => break (temp, stage),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    };
    let result = (|| {
        temp.write_all(bytes)?;
        if let Some(permissions) = permissions {
            temp.set_permissions(permissions)?;
        }
        drop(temp);
        if create {
            fs::hard_link(&stage, file)
        } else {
            fs::rename(&stage, file)
        }
    })();
    if (create || result.is_err())
        && let Err(err) = fs::remove_file(&stage)
        && err.kind() != io::ErrorKind::NotFound
    {
        return Err(Error::new(
            "IO_FAILURE",
            format!("Could not clean up staged write: {err}"),
        )
        .unknown());
    }
    result.map_err(Into::into)
}

fn apply(
    session: &mut Session,
    track: Option<&str>,
    action: impl FnOnce() -> Result<()>,
) -> Result {
    session.pending(track.map(str::to_owned))?;
    if let Err(err) = action() {
        if err.applied != "unknown" {
            session.clear_pending().map_err(|e| e.unknown())?;
        }
        return Err(err);
    }
    (|| {
        if let Some(path) = track {
            session
                .jj
                .run(["file", "track", "--include-ignored", "--", &fileset(path)])?;
        }
        session.jj.snapshot()?;
        let head = session.jj.one("@")?.commit_id;
        session.record_head(&head)?;
        let state = session.mutation_state()?;
        session.clear_pending()?;
        Ok(state)
    })()
    .map_err(|err: Box<Error>| err.unknown())
}

fn prepare(session: &Session) -> Result<()> {
    let view = session.prepare(false)?;
    let head = view.resolve("@", true)?;
    session.guard_rewrite(&view, head)
}

pub fn write(session: &mut Session, path: &str, content: &str, expected: Option<&str>) -> Result {
    let file = resolve(&session.path, path)?;
    prepare(session)?;
    let actual = current(&file)?;
    if actual.as_deref() != expected {
        return Err(drift(path, vec![], actual.as_deref()));
    }
    let create = expected.is_none();
    if create {
        fs::create_dir_all(file.disk.parent().unwrap())?;
    }
    apply(session, create.then_some(file.relative.as_str()), || {
        replace(&file.disk, content.as_bytes(), create)
    })
}

pub fn remove(session: &mut Session, path: &str, expected: &str) -> Result {
    let file = resolve(&session.path, path)?;
    prepare(session)?;
    let actual = current(&file)?;
    if actual.as_deref() != Some(expected) {
        return Err(drift(path, vec![], actual.as_deref()));
    }
    apply(session, None, || Ok(fs::remove_file(&file.disk)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hunk {
    pub line: usize,
    pub hashes: Vec<String>,
    pub content: String,
}

pub fn edit(session: &mut Session, path: &str, hunks: Vec<Hunk>) -> Result {
    let file = resolve(&session.path, path)?;
    prepare(session)?;
    if ordinary(&file.disk)?.is_none() {
        return Err(drift(path, (0..hunks.len()).collect(), None));
    }
    let content = text(&file)?;
    let digest = hash(content.as_bytes());
    let lines: Vec<_> = content.split_inclusive('\n').collect();
    let mut ranges = Vec::new();
    let mut failed = Vec::new();
    for (index, hunk) in hunks.iter().enumerate() {
        let range = hunk
            .line
            .checked_sub(1)
            .and_then(|start| start.checked_add(hunk.hashes.len()).map(|end| start..end));
        let Some(range) = range.filter(|r| !r.is_empty() && r.end <= lines.len()) else {
            failed.push(index);
            continue;
        };
        if !hunk
            .hashes
            .iter()
            .zip(range.clone())
            .all(|(expected, i)| *expected == anchor(&digest, i + 1, lines[i]))
        {
            failed.push(index);
        }
        ranges.push((range, index));
    }
    ranges.sort_unstable_by_key(|(range, _)| range.start);
    let mut widest: Option<(usize, usize)> = None;
    for (range, index) in &ranges {
        if let Some((end, other)) = widest
            && range.start < end
        {
            failed.extend([other, *index]);
        }
        if widest.is_none_or(|(end, _)| range.end > end) {
            widest = Some((range.end, *index));
        }
    }
    if !failed.is_empty() {
        failed.sort_unstable();
        failed.dedup();
        return Err(drift(path, failed, Some(&digest)));
    }
    let mut updated = String::new();
    let mut cursor = 0;
    for (range, index) in ranges {
        updated.extend(lines[cursor..range.start].iter().copied());
        updated.push_str(&hunks[index].content);
        cursor = range.end;
    }
    updated.extend(lines[cursor..].iter().copied());
    apply(session, None, || {
        replace(&file.disk, updated.as_bytes(), false)
    })
}

fn walk(
    path: &Path,
    depth: usize,
    visit: &mut impl FnMut(&Path, &str) -> Result<bool>,
) -> Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_symlink() {
        return visit(path, "symlink");
    }
    if meta.is_file() {
        return visit(path, "file");
    }
    if !meta.is_dir() {
        return Ok(true);
    }
    if !visit(path, "directory")? {
        return Ok(false);
    }
    if depth > 0 {
        let mut children = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
        children.sort_unstable_by_key(|entry| entry.file_name());
        for child in children {
            if !administrative(&child.file_name()) && !walk(&child.path(), depth - 1, visit)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub fn list(session: &Session, path: &str, depth: usize) -> Result {
    let file = resolve(&session.path, path)?;
    let mut entries = Vec::new();
    walk(&file.disk, depth, &mut |path, kind| {
        if path != file.disk || kind != "directory" {
            let path = path.strip_prefix(&session.path).unwrap().to_string_lossy();
            entries.push(json!({"path": path, "kind": kind}));
        }
        Ok(true)
    })?;
    Ok(json!({"entries": entries}))
}

pub fn untracked(session: &Session, commit: &str) -> Result<Vec<String>> {
    use std::collections::HashSet;

    let rows = session.jj.run([
        "--ignore-working-copy",
        "file",
        "list",
        "-r",
        commit,
        "-T",
        r#"json(path) ++ "\n""#,
    ])?;
    let tracked: HashSet<String> = rows.lines().map(crate::jj::decode).collect::<Result<_>>()?;
    let mut untracked = Vec::new();
    walk(&session.path, usize::MAX, &mut |path, kind| {
        if kind != "directory" {
            let relative = path.strip_prefix(&session.path).unwrap();
            if relative.to_str().is_none_or(|p| !tracked.contains(p)) {
                untracked.push(relative.to_string_lossy().into_owned());
            }
        }
        Ok(true)
    })?;
    Ok(untracked)
}

pub fn grep(session: &Session, pattern: &str, path: &str, limit: usize) -> Result {
    let file = resolve(&session.path, path)?;
    let mut matches = Vec::new();
    walk(&file.disk, usize::MAX, &mut |path, kind| {
        if kind == "file" {
            let bytes = fs::read(path)?;
            if !bytes.contains(&0)
                && let Ok(content) = std::str::from_utf8(&bytes)
            {
                for (i, line) in content.lines().enumerate() {
                    if line.contains(pattern) {
                        let path = path.strip_prefix(&session.path).unwrap().to_string_lossy();
                        matches.push(json!({"path": path, "number": i + 1, "text": line}));
                        if matches.len() >= limit {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        Ok(true)
    })?;
    Ok(json!({"matches": matches}))
}
