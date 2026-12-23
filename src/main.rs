mod error;
mod files;
mod jj;
mod lock;
mod mcp;
mod ops;
mod session;

use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

use error::{Error, Result};
use ops::{Context, OPS, needs_session, usage};
use session::Session;

fn global_options(args: Vec<String>) -> Result<(Vec<String>, Duration, Option<PathBuf>)> {
    let mut args = args.into_iter();
    let mut rest = Vec::new();
    let mut wait = None;
    let mut dir: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            rest.push(arg);
            rest.extend(args);
            break;
        }
        if arg == "-C" || arg == "--workspace" {
            let value = args
                .next()
                .ok_or_else(|| usage("-C needs a workspace path"))?;
            if dir.replace(PathBuf::from(value)).is_some() {
                return Err(usage("Duplicate -C"));
            }
            continue;
        }
        if let Some(value) = arg.strip_prefix("--workspace=") {
            if dir.replace(PathBuf::from(value)).is_some() {
                return Err(usage("Duplicate -C"));
            }
            continue;
        }
        let value = if arg == "--wait" {
            Some(args.next().ok_or_else(|| usage("--wait needs seconds"))?)
        } else {
            arg.strip_prefix("--wait=").map(str::to_owned)
        };
        if let Some(value) = value {
            if wait.is_some() {
                return Err(usage("Duplicate --wait"));
            }
            let secs = value
                .parse::<f64>()
                .ok()
                .and_then(|n| Duration::try_from_secs_f64(n).ok())
                .ok_or_else(|| usage("--wait needs finite nonnegative seconds"))?;
            wait = Some(secs);
        } else {
            rest.push(arg);
        }
    }
    Ok((rest, wait.unwrap_or_default(), dir))
}

fn annotated(mut err: Box<Error>, op: &ops::Op) -> Box<Error> {
    if err.code == "USAGE" && err.recovery.is_null() {
        err.recovery = json!(format!("Usage: loom {}", op.help()));
    }
    err
}

fn run(is_mcp: &mut bool) -> Result<Option<Value>> {
    let args = std::env::args_os()
        .skip(1)
        .map(|a| {
            a.into_string()
                .map_err(|_| usage("Arguments must be UTF-8"))
        })
        .collect::<Result<Vec<_>>>()?;
    let (args, wait, dir) = global_options(args)?;
    let cwd = std::env::current_dir()?;
    let dir = match dir {
        Some(path) if path.is_absolute() => path,
        Some(path) => cwd.join(path),
        None => cwd.clone(),
    };
    let mut ctx = Context {
        repo: cwd.clone(),
        dir: dir.clone(),
        wait,
        session: None,
    };
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err(usage("Missing command; see loom --help"));
    };
    if matches!(cmd, "-h" | "--help" | "help") {
        println!("Usage: loom [--wait SECS] [-C PATH] COMMAND\n       loom mcp --repo PATH\n");
        for op in OPS {
            println!("  {:<53} {}", op.help(), op.description);
        }
        return Ok(None);
    }
    if cmd == "mcp" {
        *is_mcp = true;
        let repo = match args.as_slice() {
            [_, flag, repo] if flag == "--repo" => PathBuf::from(repo),
            [_, arg] if arg.starts_with("--repo=") => PathBuf::from(&arg[7..]),
            _ => return Err(usage("Usage: loom mcp --repo PATH")),
        };
        ctx.repo = if repo.is_absolute() { repo } else { cwd.join(repo) };
        ctx.dir = ctx.repo.clone();
        if ctx.repo.join(".jj/loom.json").is_file() {
            ctx.session = Some(Session::attach(&ctx.repo, "mcp", wait)?);
        }
        mcp::serve(ctx)?;
        return Ok(None);
    }
    let (name, skip) = if cmd == "ws" {
        let sub = args
            .get(1)
            .ok_or_else(|| usage("Expected ws open, status, close, list, or gc"))?;
        (format!("ws {sub}"), 2)
    } else {
        (cmd.to_owned(), 1)
    };
    let op = OPS
        .iter()
        .find(|op| op.cli == name)
        .ok_or_else(|| usage(format!("Unknown command {name}")))?;
    if args
        .get(skip)
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        println!(
            "Usage: loom [--wait SECS] {}\n{}",
            op.help(),
            op.description
        );
        return Ok(None);
    }
    let mut params = op.parse(&args[skip..]).map_err(|err| annotated(err, op))?;
    if let Err(err) = op.validate(&params) {
        let from_stdin = matches!(
            (op.name, err.message.as_str()),
            ("write", "Missing argument content") | ("edit", "Missing argument hunks")
        );
        if err.code != "USAGE" || !from_stdin || std::io::stdin().is_terminal() {
            return Err(annotated(err, op));
        }
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        if op.name == "write" {
            params["content"] = json!(input);
        } else {
            params["hunks"] = serde_json::from_str(&input).map_err(|e| {
                annotated(usage(format!("Expected a JSON array on stdin: {e}")), op)
            })?;
        }
        op.validate(&params).map_err(|err| annotated(err, op))?;
    }
    if needs_session(op.name) {
        ctx.session = Some(Session::attach(Path::new(&dir), op.name, wait)?);
    }
    let result = op.invoke(&mut ctx, &params)?;
    if matches!(op.name, "read" | "grep" | "log" | "diff" | "status" | "oplog") {
        print!("{}", result.as_str().unwrap_or_default());
        return Ok(None);
    }
    Ok(Some(result))
}

fn main() -> ExitCode {
    let mut is_mcp = false;
    match run(&mut is_mcp) {
        Ok(result) => {
            if let Some(value) = result {
                println!("{value}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if is_mcp {
                eprintln!("{}", json!(err));
            } else {
                println!("{}", json!(err));
            }
            ExitCode::from(if err.code == "USAGE" { 2 } else { 1 })
        }
    }
}
