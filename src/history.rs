use serde_json::json;

use crate::error::{Error, Result};
use crate::files;
use crate::jj::fileset;
use crate::session::Session;

pub fn log(session: &Session, revision: Option<&str>) -> Result {
    let view = session.view()?;
    let revisions = match revision {
        Some(value) => session.jj.log(view.resolve(value, false)?)?,
        None => view.stack,
    };
    Ok(json!({"revisions": revisions}))
}

pub fn diff(session: &Session, from: &str, to: &str, path: Option<&str>) -> Result {
    let view = session.view()?;
    let from = view.resolve(from, false)?;
    let to = view.resolve(to, false)?;
    let mut args = vec![
        "--ignore-working-copy".into(),
        "diff".into(),
        "--git".into(),
        "--from".into(),
        from.to_owned(),
        "--to".into(),
        to.to_owned(),
    ];
    if let Some(path) = path {
        let relative = files::resolve(&session.path, path)?.relative;
        if !relative.is_empty() {
            args.extend(["--".into(), fileset(&relative)]);
        }
    }
    Ok(json!({"from": from, "to": to, "diff": session.jj.run(args)?}))
}

pub fn new(session: &mut Session, text: &str) -> Result {
    let view = session.prepare(false)?;
    session.jj.run([
        "new",
        &format!("--message={text}"),
        "--",
        &view.head.commit_id,
    ])?;
    session.finish_history(None)
}

pub fn describe(session: &mut Session, text: &str, revision: &str) -> Result {
    let view = session.prepare(false)?;
    let id = view.resolve(revision, true)?;
    session.guard_rewrite(&view, id)?;
    session
        .jj
        .run(["describe", &format!("--message={text}"), "-r", id])?;
    session.finish_history(None)
}

pub fn squash(session: &mut Session, revision: &str, text: Option<&str>) -> Result {
    let view = session.prepare(false)?;
    let id = view.resolve(revision, true)?;
    let parent = &view
        .stack
        .iter()
        .find(|r| r.commit_id == id)
        .unwrap()
        .parents[0];
    let into = view.resolve(parent, true)?;
    session.guard_rewrite(&view, into)?;
    let message = text.map(|text| format!("--message={text}"));
    let args = [
        "squash",
        "--from",
        id,
        "--into",
        into,
        message.as_deref().unwrap_or("--use-destination-message"),
    ];
    session.jj.run(args)?;
    session.finish_history(None)
}

fn path_fileset(session: &Session, path: &str) -> Result<String> {
    let relative = files::resolve(&session.path, path)?.relative;
    if relative.is_empty() {
        return Err(Error::new(
            "OUT_OF_SCOPE",
            "Expected a file or subdirectory path",
        ));
    }
    Ok(fileset(&relative))
}

pub fn split(session: &mut Session, revision: &str, text: &str, paths: &[String]) -> Result {
    let view = session.prepare(false)?;
    let id = view.resolve(revision, true)?;
    session.guard_rewrite(&view, id)?;
    let mut args = vec![
        "split".into(),
        "-r".into(),
        id.to_owned(),
        format!("--message={text}"),
        "--".into(),
    ];
    for path in paths {
        args.push(path_fileset(session, path)?);
    }
    session.jj.run(args)?;
    session.finish_history(None)
}

pub fn rebase(session: &mut Session) -> Result {
    let view = session.prepare(true)?;
    if view.base == view.main.commit_id {
        return session.mutation_state();
    }
    let Some(root) = view.stack.last() else {
        return Err(Error::new(
            "OUT_OF_SCOPE",
            "There is no workspace stack to rebase",
        ));
    };
    session.guard_rewrite(&view, &root.commit_id)?;
    session.jj.run([
        "rebase",
        "--source",
        &root.commit_id,
        "--onto",
        &view.main.commit_id,
    ])?;
    session.finish_history(Some(view.main.commit_id))
}

pub fn abandon(session: &mut Session, revision: &str) -> Result {
    let view = session.prepare(false)?;
    let id = view.resolve(revision, true)?;
    session.guard_rewrite(&view, id)?;
    session
        .jj
        .run(["abandon", "--retain-bookmarks", "--", id])?;
    session.finish_history(None)
}

pub fn restore(session: &mut Session, from: &str, revision: &str, paths: &[String]) -> Result {
    let view = session.prepare(false)?;
    let into = view.resolve(revision, true)?;
    let from = view.resolve(from, false)?;
    session.guard_rewrite(&view, into)?;
    let mut args = vec![
        "restore".into(),
        "--from".into(),
        from.to_owned(),
        "--into".into(),
        into.to_owned(),
        "--".into(),
    ];
    for path in paths {
        args.push(path_fileset(session, path)?);
    }
    session.jj.run(args)?;
    session.finish_history(None)
}
