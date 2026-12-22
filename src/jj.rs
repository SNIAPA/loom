use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{Error, Result};

#[derive(Debug)]
pub struct Jj(pub PathBuf);

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct Revision {
    pub commit_id: String,
    pub change_id: String,
    pub parents: Vec<String>,
    pub description: String,
    pub empty: bool,
    pub conflict: bool,
}

pub fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_str(value)
        .map_err(|err| Error::new("JJ_FAILURE", format!("Invalid jj or session data: {err}")))
}

impl Jj {
    pub fn run<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<_> = args.into_iter().collect();
        let out = Command::new("jj")
            .current_dir(&self.0)
            .args(["--color=never", "--no-pager", "--quiet"])
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .map_err(|err| Error::new("JJ_FAILURE", format!("Could not run jj: {err}")))?;
        if !out.status.success() {
            return Err(
                Error::new("JJ_FAILURE", "jj command failed").details(json!({
                    "args": args.iter().map(|a| a.as_ref().to_string_lossy()).collect::<Vec<_>>(),
                    "status": out.status.code(), "stderr": String::from_utf8_lossy(&out.stderr),
                })),
            );
        }
        String::from_utf8(out.stdout).map_err(|err| Error::new("JJ_FAILURE", err.to_string()))
    }

    /// Snapshot virtually without integrating the operation. Returns the
    /// uncommitted snapshot operation ID when the working copy differs from
    /// the recorded `@` commit.
    pub fn probe_snapshot(&self) -> Result<Option<String>> {
        let out = Command::new("jj")
            .current_dir(&self.0)
            .args([
                "--color=never",
                "--no-pager",
                "--no-integrate-operation",
                "log",
                "--no-graph",
                "-r",
                "root()",
                "-T",
                "",
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|err| Error::new("JJ_FAILURE", format!("Could not run jj: {err}")))?;
        if !out.status.success() {
            return Err(
                Error::new("JJ_FAILURE", "jj command failed").details(json!({
                    "args": ["--no-integrate-operation", "log", "--no-graph", "-r", "root()"],
                    "status": out.status.code(), "stderr": String::from_utf8_lossy(&out.stderr),
                })),
            );
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        Ok(stderr.lines().find_map(|line| {
            line.split_once("requested: ")
                .map(|(_, id)| id.trim().to_owned())
                .filter(|id| !id.is_empty())
        }))
    }

    pub fn root(path: &Path) -> Result<Self> {
        let out = Self(path.to_owned()).run(["--ignore-working-copy", "workspace", "root"])?;
        Ok(Self(
            PathBuf::from(out.trim_end_matches('\n')).canonicalize()?,
        ))
    }

    pub fn log(&self, revset: &str) -> Result<Vec<Revision>> {
        const TEMPLATE: &str = r#""{\"commit_id\":" ++ json(commit_id) ++ ",\"change_id\":" ++ json(change_id) ++ ",\"parents\":" ++ json(parents.map(|p| p.commit_id())) ++ ",\"description\":" ++ json(description) ++ ",\"empty\":" ++ json(empty) ++ ",\"conflict\":" ++ json(conflict) ++ "}\n""#;
        self.log_lines(revset, TEMPLATE)?
            .lines()
            .map(decode)
            .collect()
    }

    pub fn log_lines(&self, revset: &str, template: &str) -> Result<String> {
        self.run([
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            revset,
            "-T",
            template,
        ])
    }

    pub fn one(&self, revset: &str) -> Result<Revision> {
        let mut revs = self.log(revset)?;
        if revs.len() != 1 {
            return Err(Error::new("JJ_FAILURE", "Expected exactly one revision")
                .details(json!({"revision": revset})));
        }
        Ok(revs.pop().unwrap())
    }

    pub fn diff_entries(&self, from: &str, to: &str) -> Result<Vec<Value>> {
        const FORMAT: &str = r#""{\"path\":" ++ json(path) ++ ",\"status\":" ++ json(status) ++ ",\"conflict\":" ++ json(target.conflict()) ++ "}\n""#;
        self.run([
            "--ignore-working-copy",
            "diff",
            "--from",
            from,
            "--to",
            to,
            "-T",
            FORMAT,
        ])?
        .lines()
        .map(decode)
        .collect()
    }

    pub fn snapshot(&self) -> Result<()> {
        self.run(["util", "snapshot"])?;
        Ok(())
    }
}

pub fn fileset(relative: &str) -> String {
    format!("root:{}", json!(relative))
}
