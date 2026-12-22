mod error;
mod files;
mod history;
mod jj;
mod lock;
mod mcp;
mod ops;
mod session;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

use error::Result;
use ops::{Context, OPS, usage};
use session::Session;

fn global_options(args: Vec<String>) -> Result<(Vec<String>, Duration)> {
    let mut args = args.into_iter();
    let mut rest = Vec::new();
    let mut wait = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            rest.push(arg);
            rest.extend(args);
            break;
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
    Ok((rest, wait.unwrap_or_default()))
}

fn run(is_mcp: &mut bool) -> Result<Option<Value>> {
    let args = std::env::args_os()
        .skip(1)
        .map(|a| {
            a.into_string()
                .map_err(|_| usage("Arguments must be UTF-8"))
        })
        .collect::<Result<Vec<_>>>()?;
    let (args, wait) = global_options(args)?;
    let cwd = std::env::current_dir()?;
    let mut ctx = Context {
        repo: cwd.clone(),
        wait,
        session: None,
    };
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err(usage("Missing command; see taskws --help"));
    };
    if matches!(cmd, "-h" | "--help" | "help") {
        println!("Usage: taskws [--wait SECS] COMMAND\n       taskws mcp --repo PATH\n");
        for op in OPS {
            println!("  {:<53} {}", op.help(), op.description);
        }
        return Ok(None);
    }
    if cmd == "mcp" {
        *is_mcp = true;
        match args.as_slice() {
            [_, flag, repo] if flag == "--repo" => ctx.repo = PathBuf::from(repo),
            [_, arg] if arg.starts_with("--repo=") => ctx.repo = PathBuf::from(&arg[7..]),
            _ => return Err(usage("Usage: taskws mcp --repo PATH")),
        }
        mcp::serve(ctx)?;
        return Ok(None);
    }
    let (name, skip) = if cmd == "task" {
        let sub = args
            .get(1)
            .ok_or_else(|| usage("Expected task open, status, or close"))?;
        (format!("task {sub}"), 2)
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
            "Usage: taskws [--wait SECS] {}\n{}",
            op.help(),
            op.description
        );
        return Ok(None);
    }
    let params = op.parse(&args[skip..])?;
    op.validate(&params)?;
    if op.name != "task_open" {
        ctx.session = Some(Session::attach(Path::new(&cwd), op.name, wait)?);
    }
    op.invoke(&mut ctx, &params).map(Some)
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
