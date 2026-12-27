use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::session::{self, Session};
use crate::files;

#[derive(Clone, Copy)]
enum Kind {
    String,
    Revision,
    Positive,
    Natural,
    Bool,
    Hunks,
}

impl Kind {
    fn schema(self) -> Value {
        match self {
            Self::String => json!({"type":"string"}),
            Self::Revision => json!({"type":"string","minLength":1,"pattern":"^[^-]"}),
            Self::Positive => json!({"type":"integer","minimum":1}),
            Self::Natural => json!({"type":"integer","minimum":0}),
            Self::Bool => json!({"type":"boolean"}),
            Self::Hunks => json!({"type":"array","minItems":1,"items":{
                "oneOf":[
                    {
                        "type":"object","additionalProperties":false,"required":["old","new"],
                        "properties":{
                            "old":{"type":"string","minLength":1},
                            "new":{"type":"string"},
                            "replace_all":{"type":"boolean"}
                        }
                    },
                    {
                        "type":"object","additionalProperties":false,"required":["line","new"],
                        "properties":{
                            "line":{"type":"integer","minimum":0},
                            "new":{"type":"string","minLength":1}
                        }
                    }
                ]
            }}),
        }
    }

    fn parse_cli(self, token: &str) -> Result {
        match self {
            Self::String | Self::Revision => Ok(json!(token)),
            Self::Bool => Ok(json!(true)),
            Self::Positive | Self::Natural => token
                .parse::<usize>()
                .map(|n| json!(n))
                .map_err(|_| usage("Expected a nonnegative integer")),
            Self::Hunks => serde_json::from_str(token)
                .map_err(|err| usage(format!("Expected a JSON array: {err}"))),
        }
    }

    fn valid(self, v: &Value) -> bool {
        match self {
            Self::String => v.is_string(),
            Self::Revision => v
                .as_str()
                .is_some_and(|s| !s.is_empty() && !s.starts_with('-')),
            Self::Bool => v.is_boolean(),
            Self::Positive | Self::Natural => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .is_some_and(|n| n > 0 || matches!(self, Self::Natural)),
            Self::Hunks => files::parse_hunks(v).is_ok(),
        }
    }
}

struct Argument {
    name: &'static str,
    kind: Kind,
    required: bool,
    positional: bool,
}

const fn pos(name: &'static str, kind: Kind, required: bool) -> Argument {
    Argument {
        name,
        kind,
        required,
        positional: true,
    }
}
const fn flag(name: &'static str, kind: Kind, required: bool) -> Argument {
    Argument {
        name,
        kind,
        required,
        positional: false,
    }
}

pub struct Context {
    pub repo: PathBuf,
    pub dir: PathBuf,
    pub wait: Duration,
    pub session: Option<Session>,
}

pub fn needs_session(name: &str) -> bool {
    !matches!(name, "ws_open" | "ws_list" | "ws_gc")
}

pub fn needs_commit(name: &str) -> bool {
    matches!(name, "edit" | "write" | "remove" | "mkdir" | "move" | "copy" | "undo")
}

pub struct Op {
    pub name: &'static str,
    pub cli: &'static str,
    pub description: &'static str,
    args: &'static [Argument],
    handler: fn(&mut Context, &Value) -> Result,
}

pub fn usage(text: impl Into<String>) -> Box<Error> {
    Error::new("USAGE", text)
}

fn s<'a>(a: &'a Value, name: &str, default: &'a str) -> &'a str {
    a[name].as_str().unwrap_or(default)
}
fn n(a: &Value, name: &str, default: usize) -> usize {
    a[name].as_u64().map_or(default, |i| i as usize)
}
impl Op {
    pub fn schema(&self) -> Value {
        let properties: Map<String, Value> = self
            .args
            .iter()
            .map(|a| (a.name.to_owned(), a.kind.schema()))
            .collect();
        let required: Vec<_> = self
            .args
            .iter()
            .filter(|a| a.required)
            .map(|a| a.name)
            .collect();
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
    }

    pub fn help(&self) -> String {
        self.args.iter().fold(self.cli.to_owned(), |mut text, arg| {
            let name = arg.name.replace('_', "-");
            let syntax = if arg.positional {
                name.to_ascii_uppercase()
            } else if matches!(arg.kind, Kind::Bool) {
                format!("--{name}")
            } else {
                format!("--{name} {}", name.to_ascii_uppercase())
            };
            text.push(' ');
            if !arg.required {
                text.push('[');
            }
            text.push_str(&syntax);
            if !arg.required {
                text.push(']');
            }
            text
        })
    }

    pub fn parse(&self, tokens: &[String]) -> Result {
        let mut result = Map::new();
        let mut tokens = tokens.iter();
        let mut flags = true;
        while let Some(token) = tokens.next() {
            if flags && token == "--" {
                flags = false;
                continue;
            }
            let (arg, input) = if let Some(name) = token.strip_prefix("--").filter(|_| flags) {
                let (name, attached) = name
                    .split_once('=')
                    .map_or((name, None), |(n, v)| (n, Some(v)));
                let arg = self
                    .args
                    .iter()
                    .find(|a| !a.positional && name == a.name.replace('_', "-"))
                    .ok_or_else(|| usage(format!("Unknown option --{name}")))?;
                let input = if matches!(arg.kind, Kind::Bool) {
                    if attached.is_some() {
                        return Err(usage(format!("--{name} takes no value")));
                    }
                    ""
                } else {
                    attached
                        .or_else(|| tokens.next().map(String::as_str))
                        .ok_or_else(|| usage(format!("--{name} needs a value")))?
                };
                (arg, input)
            } else {
                let arg = self
                    .args
                    .iter()
                    .find(|a| a.positional && !result.contains_key(a.name))
                    .ok_or_else(|| usage(format!("Unexpected positional argument: {token}")))?;
                (arg, token.as_str())
            };
            if result
                .insert(arg.name.to_owned(), arg.kind.parse_cli(input)?)
                .is_some()
            {
                return Err(usage(format!("Duplicate argument {}", arg.name)));
            }
        }
        Ok(Value::Object(result))
    }

    pub fn validate(&self, args: &Value) -> Result<()> {
        let values = args
            .as_object()
            .ok_or_else(|| usage("Arguments must be a JSON object"))?;
        for name in values.keys() {
            if !self.args.iter().any(|a| a.name == name) {
                return Err(usage(format!("Unknown argument {name}")));
            }
        }
        for arg in self.args {
            match values.get(arg.name) {
                Some(value) if !arg.kind.valid(value) => {
                    let message = if matches!(arg.kind, Kind::Hunks) {
                        files::parse_hunks(value)
                            .err()
                            .map_or_else(|| format!("Invalid argument {}", arg.name), |err| err.message)
                    } else if matches!(arg.kind, Kind::Revision) {
                        format!(
                            "Invalid argument {}: must be non-empty and must not start with '-'",
                            arg.name
                        )
                    } else {
                        format!("Invalid argument {}", arg.name)
                    };
                    return Err(usage(message));
                }
                None if arg.required => {
                    return Err(usage(format!("Missing argument {}", arg.name)));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn invoke(&self, ctx: &mut Context, args: &Value) -> Result {
        self.validate(args)?;
        if needs_session(self.name) {
            let session = ctx.session.as_mut().ok_or_else(|| {
                Error::new("OUT_OF_SCOPE", "No workspace is bound").recovery("ws_open")
            })?;
            session.mark(self.name)?;
            if !matches!(self.name, "tamper" | "ws_status") {
                session.check_tampered()?;
            }
            if needs_commit(self.name) {
                session.require_commit()?;
            }
        }
        (self.handler)(ctx, args)
    }
}

use Kind::{Bool, Hunks, Natural, Positive, Revision, String as Text};

macro_rules! op {
    ($name:literal, $cli:literal, $desc:literal, [$($arg:expr),*], $handler:expr) => {
        Op { name: $name, cli: $cli, description: $desc, args: &[$($arg),*], handler: $handler }
    };
}

pub static OPS: &[Op] = &[
    op!(
        "ws_open",
        "ws open",
        "Create and open an idle workspace from BASE (default main); text is not written to @; enter is the cd command for it",
        [pos("text", Text, true), pos("base", Revision, false), flag("repo", Text, false)],
        |c, a| {
            if c.session.is_some() {
                return Err(
                    Error::new("OUT_OF_SCOPE", "A workspace is already bound").recovery("ws_close")
                );
            }
            let repo = a["repo"].as_str().map_or(c.dir.as_path(), Path::new);
            let session = Session::open(repo, s(a, "base", "main"), c.wait)?;
            let state = session.mutation_state();
            let path = session.path.clone();
            c.session = Some(session);
            let mut state = state?;
            state["enter"] = json!(format!("cd {}", path.display()));
            state["path"] = json!(path);
            Ok(state)
        }
    ),
    op!(
        "ws_status",
        "ws status",
        "Snapshot and reconcile the bound workspace",
        [],
        |c, _| Ok(json!(c.session.as_mut().unwrap().reconcile()?))
    ),
    op!(
        "ws_close",
        "ws close",
        "Forget and remove the workspace",
        [flag("discard", Bool, false)],
        |c, a| {
            let result = c.session.as_ref().unwrap().close(a["discard"] == true)?;
            c.session = None;
            Ok(result)
        }
    ),
    op!(
        "ws_list",
        "ws list",
        "List workspaces of the source repository with lock holder and emptiness",
        [flag("repo", Text, false)],
        |c, a| session::list_workspaces(a["repo"].as_str().map_or(c.dir.as_path(), Path::new))
    ),
    op!(
        "ws_gc",
        "ws gc",
        "Remove unlocked empty workspaces of the source repository",
        [flag("repo", Text, false)],
        |c, a| session::gc_workspaces(a["repo"].as_str().map_or(c.dir.as_path(), Path::new))
    ),
    op!(
        "read",
        "read",
        "Read numbered UTF-8 lines as N|TEXT plain text, up to 2000 lines by default, with a trailing ... more lines; next offset N marker when truncated",
        [
            pos("path", Text, true),
            flag("offset", Positive, false),
            flag("limit", Positive, false)
        ],
        |c, a| files::read(
            c.session.as_ref().unwrap(),
            s(a, "path", ""),
            n(a, "offset", 1),
            n(a, "limit", 2000)
        )
    ),
    op!(
        "edit",
        "edit",
        "Atomically replace unique exact substrings or insert lines; CLI reads hunks JSON from stdin when omitted",
        [pos("path", Text, true), pos("hunks", Hunks, true)],
        |c, a| {
            let hunks = files::parse_hunks(&a["hunks"])?;
            files::edit(c.session.as_mut().unwrap(), s(a, "path", ""), hunks)
        }
    ),
    op!(
        "write",
        "write",
        "Create or overwrite a file; CLI reads content from stdin when omitted",
        [pos("path", Text, true), pos("content", Text, true)],
        |c, a| files::write(
            c.session.as_mut().unwrap(),
            s(a, "path", ""),
            s(a, "content", "")
        )
    ),
    op!(
        "remove",
        "remove",
        "Remove a file",
        [pos("path", Text, true)],
        |c, a| files::remove(c.session.as_mut().unwrap(), s(a, "path", ""))
    ),
    op!(
        "list",
        "list",
        "List workspace entries without following child symlinks",
        [pos("path", Text, false), flag("depth", Natural, false)],
        |c, a| files::list(
            c.session.as_ref().unwrap(),
            s(a, "path", "."),
            n(a, "depth", 1)
        )
    ),
    op!(
        "grep",
        "grep",
        "Find lines matching a regex in workspace UTF-8 files as PATH:NUMBER|TEXT lines",
        [
            pos("pattern", Text, true),
            pos("path", Text, false),
            flag("ignore_case", Bool, false),
            flag("limit", Positive, false)
        ],
        |c, a| files::grep(
            c.session.as_ref().unwrap(),
            s(a, "pattern", ""),
            s(a, "path", "."),
            n(a, "limit", 100),
            a["ignore_case"] == true
        )
    ),
    op!(
        "tamper",
        "tamper",
        "Show changes made outside loom, or restore them from the recorded working copy",
        [flag("restore", Bool, false)],
        |c, a| c.session.as_mut().unwrap().tamper(a["restore"] == true)
    ),
    op!(
        "mkdir",
        "mkdir",
        "Create a directory and its parents inside the workspace",
        [pos("path", Text, true)],
        |c, a| files::mkdir(c.session.as_mut().unwrap(), s(a, "path", ""))
    ),
    op!(
        "move",
        "move",
        "Move a file or directory, creating destination parents and refusing an existing destination",
        [pos("src", Text, true), pos("dst", Text, true)],
        |c, a| files::move_path(
            c.session.as_mut().unwrap(),
            s(a, "src", ""),
            s(a, "dst", "")
        )
    ),
    op!(
        "copy",
        "copy",
        "Copy a file or directory recursively, creating destination parents and refusing an existing destination",
        [pos("src", Text, true), pos("dst", Text, true)],
        |c, a| files::copy(
            c.session.as_mut().unwrap(),
            s(a, "src", ""),
            s(a, "dst", "")
        )
    ),
    op!(
        "begin",
        "begin",
        "Open a commit by describing the working-copy commit with a message",
        [pos("message", Text, true)],
        |c, a| {
            let message = s(a, "message", "");
            if message.trim().is_empty() {
                return Err(usage("Message must not be empty"));
            }
            c.session.as_mut().unwrap().begin(message)
        }
    ),
    op!(
        "close",
        "close",
        "Close the open commit, optionally amending its description, and start a fresh empty commit",
        [pos("message", Text, false)],
        |c, a| {
            let message = a.get("message").and_then(Value::as_str);
            if message.is_some_and(|m| m.trim().is_empty()) {
                return Err(usage("Message must not be empty"));
            }
            c.session.as_mut().unwrap().finish(message)
        }
    ),
    op!(
        "log",
        "log",
        "Show recent ledger entries for the workspace as CHANGE COMMIT DESCRIPTION lines",
        [pos("n", Positive, false)],
        |c, a| Ok(json!(c.session.as_ref().unwrap().jj.log_text(n(a, "n", 10))?))
    ),
    op!(
        "diff",
        "diff",
        "Show the jj diff for REV (default @) as plain text",
        [pos("rev", Revision, false)],
        |c, a| Ok(json!(c.session.as_ref().unwrap().jj.diff_text(s(a, "rev", "@"))?))
    ),
    op!(
        "status",
        "status",
        "Show the jj status of the workspace as plain text",
        [],
        |c, _| Ok(json!(c.session.as_ref().unwrap().jj.status_text()?))
    ),
    op!(
        "oplog",
        "oplog",
        "Show recent jj operation log entries as plain text",
        [pos("n", Positive, false)],
        |c, a| Ok(json!(c.session.as_ref().unwrap().jj.oplog_text(n(a, "n", 10))?))
    ),
    op!(
        "undo",
        "undo",
        "Undo the last jj operation in the workspace",
        [],
        |c, _| {
            let session = c.session.as_mut().unwrap();
            session.jj.undo()?;
            session.mutation_state()
        }
    ),
];
