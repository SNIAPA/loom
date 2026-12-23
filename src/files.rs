use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;
use serde_json::{Value, json};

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
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let total = lines.len();
    let start = offset - 1;
    let mut returned = 0;
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate().skip(start).take(limit) {
        out.push_str(&format!("{}|{}\n", i + 1, line_text(line)));
        returned += 1;
    }
    if start + returned < total {
        let remaining = total - (start + returned);
        out.push_str(&format!(
            "... {remaining} more lines; next offset {}\n",
            offset + returned
        ));
    }
    Ok(json!(out))
}

fn edit_drift(path: &str, hunk: usize, message: String, extra: Value) -> Box<Error> {
    let mut details = json!({"path": path, "failed_hunk": hunk});
    if let (Some(details), Some(extra)) = (details.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            details.insert(key.clone(), value.clone());
        }
    }
    Error::new("DRIFT", message)
        .details(details)
        .recovery("read the current file and retry with matching context")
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
        session.jj.snapshot()?;
        if let Some(path) = track {
            let listed = session.jj.run([
                "--ignore-working-copy",
                "file",
                "list",
                "-r",
                "@",
                "--",
                &fileset(path),
            ])?;
            if listed.trim().is_empty() {
                session
                    .jj
                    .run(["file", "track", "--include-ignored", "--", &fileset(path)])?;
                session.jj.snapshot()?;
            }
        }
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

pub fn write(session: &mut Session, path: &str, content: &str) -> Result {
    let file = resolve(&session.path, path)?;
    prepare(session)?;
    let create = ordinary(&file.disk)?.is_none();
    if create {
        fs::create_dir_all(file.disk.parent().unwrap())?;
    }
    apply(session, create.then_some(file.relative.as_str()), || {
        replace(&file.disk, content.as_bytes(), create)
    })
}

pub fn remove(session: &mut Session, path: &str) -> Result {
    let file = resolve(&session.path, path)?;
    prepare(session)?;
    apply(session, None, || Ok(fs::remove_file(&file.disk)?))
}

fn present(file: &WorkspaceFile) -> Result<bool> {
    match fs::symlink_metadata(&file.disk) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn require_source(file: &WorkspaceFile) -> Result<()> {
    if !present(file)? {
        return Err(
            Error::new("IO_FAILURE", "Source does not exist").details(json!({"path": file.relative}))
        );
    }
    Ok(())
}

fn require_free(file: &WorkspaceFile) -> Result<()> {
    if present(file)? {
        return Err(Error::new("CONFLICT", "Destination already exists")
            .details(json!({"path": file.relative})));
    }
    Ok(())
}

fn nesting(from: &WorkspaceFile, to: &WorkspaceFile) -> Result<()> {
    if to.disk.starts_with(&from.disk) {
        return Err(Error::new("CONFLICT", "Destination is inside the source")
            .details(json!({"src": from.relative, "dst": to.relative})));
    }
    Ok(())
}

pub fn mkdir(session: &mut Session, path: &str) -> Result {
    let dir = resolve(&session.path, path)?;
    prepare(session)?;
    let kind = fs::symlink_metadata(&dir.disk);
    match kind {
        Ok(meta) if !meta.is_dir() => {
            return Err(Error::new("IO_FAILURE", "Path exists and is not a directory")
                .details(json!({"path": dir.relative})));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    apply(session, None, || Ok(fs::create_dir_all(&dir.disk)?))
}

pub fn move_path(session: &mut Session, src: &str, dst: &str) -> Result {
    let from = resolve(&session.path, src)?;
    let to = resolve(&session.path, dst)?;
    prepare(session)?;
    require_source(&from)?;
    require_free(&to)?;
    nesting(&from, &to)?;
    apply(session, None, || {
        fs::create_dir_all(to.disk.parent().unwrap())?;
        Ok(fs::rename(&from.disk, &to.disk)?)
    })
}

fn copy_entry(src: &Path, dst: &Path, meta: &Metadata) -> Result<()> {
    if meta.is_dir() {
        fs::create_dir(dst)?;
        let mut children = fs::read_dir(src)?.collect::<io::Result<Vec<_>>>()?;
        children.sort_unstable_by_key(|entry| entry.file_name());
        for child in children {
            if administrative(&child.file_name()) {
                continue;
            }
            let child_meta = fs::symlink_metadata(child.path())?;
            copy_entry(&child.path(), &dst.join(child.file_name()), &child_meta)?;
        }
        Ok(())
    } else if meta.is_symlink() {
        let target = fs::read_link(src)?;
        Ok(std::os::unix::fs::symlink(target, dst)?)
    } else if meta.is_file() {
        fs::copy(src, dst)?;
        Ok(())
    } else {
        Err(
            Error::new("IO_FAILURE", "Unsupported source file type")
                .details(json!({"path": src.to_string_lossy()})),
        )
    }
}

pub fn copy(session: &mut Session, src: &str, dst: &str) -> Result {
    let from = resolve(&session.path, src)?;
    let to = resolve(&session.path, dst)?;
    prepare(session)?;
    require_source(&from)?;
    require_free(&to)?;
    nesting(&from, &to)?;
    let meta = fs::symlink_metadata(&from.disk)?;
    apply(session, None, || {
        fs::create_dir_all(to.disk.parent().unwrap())?;
        copy_entry(&from.disk, &to.disk, &meta)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHunk {
    #[serde(default)]
    line: Option<usize>,
    #[serde(default)]
    old: Option<String>,
    new: String,
    #[serde(default)]
    replace_all: Option<bool>,
}

pub enum Hunk {
    Replace {
        old: String,
        new: String,
        replace_all: bool,
    },
    Insert {
        line: usize,
        new: String,
    },
}

fn usage(message: impl Into<String>) -> Box<Error> {
    Error::new("USAGE", message)
}

fn hunk_error(index: usize, message: &str) -> Box<Error> {
    usage(format!("Invalid argument hunks[{index}]: {message}"))
}

pub fn parse_hunks(value: &Value) -> Result<Vec<Hunk>> {
    let items = value
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| usage("Invalid argument hunks: expected a nonempty JSON array"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let raw: RawHunk = serde_json::from_value(item.clone())
                .map_err(|err| hunk_error(index, &err.to_string()))?;
            match (raw.old, raw.line) {
                (Some(_), Some(_)) => Err(hunk_error(index, "hunk cannot have both old and line")),
                (None, None) => Err(hunk_error(index, "hunk needs old or line")),
                (Some(old), None) => {
                    if old.is_empty() {
                        return Err(hunk_error(index, "old must not be empty"));
                    }
                    Ok(Hunk::Replace {
                        old,
                        new: raw.new,
                        replace_all: raw.replace_all.unwrap_or(false),
                    })
                }
                (None, Some(line)) => {
                    if raw.replace_all.is_some() {
                        return Err(hunk_error(index, "replace_all requires old"));
                    }
                    if raw.new.is_empty() {
                        return Err(hunk_error(index, "insert new must not be empty"));
                    }
                    Ok(Hunk::Insert {
                        line,
                        new: raw.new,
                    })
                }
            }
        })
        .collect()
}

fn find_all(text: &str, old: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut start = 0;
    while let Some(pos) = text[start..].find(old) {
        let index = start + pos;
        found.push(index);
        start = index + old.len();
    }
    found
}

fn line_at(text: &str, pos: usize) -> usize {
    1 + text[..pos].bytes().filter(|&b| b == b'\n').count()
}

fn hint_lines(text: &str, old: &str) -> Vec<usize> {
    let first = old.split('\n').next().unwrap_or("");
    if first.is_empty() {
        return Vec::new();
    }
    let lines: Vec<&str> = text
        .split_inclusive('\n')
        .map(|line| line_text(line))
        .collect();
    let containing: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains(first))
        .map(|(i, _)| i + 1)
        .collect();
    if !containing.is_empty() {
        return containing;
    }
    let mut best = 0;
    let mut result = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let common = line
            .chars()
            .zip(first.chars())
            .take_while(|(a, b)| a == b)
            .count();
        if common > best {
            best = common;
            result = vec![i + 1];
        } else if common == best && best > 0 {
            result.push(i + 1);
        }
    }
    result
}

fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.bytes().filter(|&b| b == b'\n').count() + usize::from(!text.ends_with('\n'))
    }
}

fn insert_at(text: &mut String, line: usize, new: &str) {
    let lengths: Vec<usize> = text.split_inclusive('\n').map(str::len).collect();
    let mut dest = 0;
    for &length in lengths.iter().take(line) {
        dest += length;
    }
    let at_eof = line >= lengths.len();
    let mut chunk = String::new();
    if line > 0 && !text[..dest].ends_with('\n') {
        chunk.push('\n');
    }
    chunk.push_str(new);
    if !at_eof && !new.ends_with('\n') {
        chunk.push('\n');
    }
    text.insert_str(dest, &chunk);
}

pub fn edit(session: &mut Session, path: &str, hunks: Vec<Hunk>) -> Result {
    let file = resolve(&session.path, path)?;
    prepare(session)?;
    if ordinary(&file.disk)?.is_none() {
        return Err(edit_drift(
            path,
            0,
            "File does not exist".to_owned(),
            json!({"kind": "missing_file"}),
        ));
    }
    let mut content = text(&file)?;
    for (index, hunk) in hunks.iter().enumerate() {
        match hunk {
            Hunk::Replace {
                old,
                new,
                replace_all,
            } => {
                let found = find_all(&content, old);
                if found.is_empty() {
                    let hints = hint_lines(&content, old);
                    return Err(edit_drift(
                        path,
                        index,
                        format!("Edit hunk {index} has no exact match in the file"),
                        json!({"kind": "no_match", "hint_lines": hints}),
                    ));
                }
                if *replace_all {
                    content = content.replace(old, new);
                } else if found.len() > 1 {
                    let lines: Vec<usize> =
                        found.iter().map(|&pos| line_at(&content, pos)).collect();
                    return Err(edit_drift(
                        path,
                        index,
                        format!(
                            "Edit hunk {index} matches {} locations; add context or set replace_all",
                            found.len()
                        ),
                        json!({
                            "kind": "ambiguous",
                            "match_count": found.len(),
                            "match_lines": lines
                        }),
                    ));
                } else {
                    let pos = found[0];
                    content.replace_range(pos..pos + old.len(), new);
                }
            }
            Hunk::Insert { line, new } => {
                let count = line_count(&content);
                if *line > count {
                    return Err(edit_drift(
                        path,
                        index,
                        format!("Insert line {line} is out of range 0..={count}"),
                        json!({
                            "kind": "out_of_range",
                            "line": line,
                            "line_count": count
                        }),
                    ));
                }
                insert_at(&mut content, *line, new);
            }
        }
    }
    apply(session, None, || {
        replace(&file.disk, content.as_bytes(), false)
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

pub fn grep(
    session: &Session,
    pattern: &str,
    path: &str,
    limit: usize,
    ignore_case: bool,
) -> Result {
    let regex = regex::RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .map_err(|err| crate::ops::usage(err.to_string()))?;
    let file = resolve(&session.path, path)?;
    let mut out = String::new();
    let mut count = 0;
    walk(&file.disk, usize::MAX, &mut |path, kind| {
        if kind == "file" {
            let bytes = fs::read(path)?;
            if !bytes.contains(&0)
                && let Ok(content) = std::str::from_utf8(&bytes)
            {
                for (i, line) in content.lines().enumerate() {
                    if regex.is_match(line) {
                        let path = path.strip_prefix(&session.path).unwrap().to_string_lossy();
                        out.push_str(&format!("{}:{}|{}\n", path, i + 1, line));
                        count += 1;
                        if count >= limit {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        Ok(true)
    })?;
    Ok(json!(out))
}
