use std::fs::{File, OpenOptions};
use std::io::{Seek, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::error::{Error, Result};

pub struct Lock(File);

impl Lock {
    pub fn take(workspace: &Path, op: &str, wait: Duration) -> Result<Self> {
        let path = workspace.join(".jj/lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
                Err(std::fs::TryLockError::WouldBlock) => {
                    let remaining = wait.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        let holder = std::fs::read_to_string(&path)
                            .ok()
                            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
                        return Err(Error::new("LOCKED", "Workspace is locked")
                            .details(json!({"holder": holder}))
                            .recovery("retry or use --wait SECS"));
                    }
                    thread::sleep(remaining.min(Duration::from_millis(20)));
                }
            }
        }
        let mut lock = Self(file);
        lock.mark(op)?;
        Ok(lock)
    }

    pub fn mark(&mut self, op: &str) -> Result<()> {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.0.set_len(0)?;
        self.0.rewind()?;
        writeln!(
            self.0,
            "{}",
            json!({"pid": std::process::id(), "op": op, "started_at": started})
        )?;
        Ok(())
    }
}
