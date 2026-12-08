//! Project-configured effect observers (`.phronesis/observers.json`).
//!
//! An observer is a fixed command the project trusts to read one target's
//! durable state. `observe_effect` runs it with the operation identity on
//! stdin and records what it prints. The argv comes only from the config
//! file: a caller chooses which observer to run, never what it executes.
//!
//! ```json
//! { "observers": [
//!     { "id": "store", "command": ["/usr/local/bin/store-lookup"], "timeout_ms": 2000 }
//! ] }
//! ```
//!
//! Every failure to get an answer — spawn error, non-zero exit, timeout,
//! oversized or malformed reply — is `Unavailable`, never a commit.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use phronesis_governance::effect::{EffectObservation, EffectObserver, OperationRef};
use serde::Deserialize;

const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const MAX_TIMEOUT_MS: u64 = 60_000;
const MAX_REPLY_BYTES: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(10);

/// Path of the observer configuration under `root`.
pub fn config_path(root: &Path) -> PathBuf {
    root.join(".phronesis").join("observers.json")
}

#[derive(Debug, thiserror::Error)]
pub enum ObserverError {
    #[error("no effect observers are configured; create {0}")]
    NoConfig(PathBuf),
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not a valid observer configuration: {source}")]
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("observer `{0}` has an empty command")]
    EmptyCommand(String),
    #[error("observer `{id}` timeout_ms must be between 1 and {MAX_TIMEOUT_MS}")]
    Timeout { id: String },
    #[error("no effect observer named `{id}` in {path}")]
    Unknown { id: String, path: PathBuf },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    observers: Vec<ObserverEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserverEntry {
    id: String,
    command: Vec<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// An observer that runs a configured command in the project root.
#[derive(Debug, Clone)]
pub struct CommandObserver {
    id: String,
    command: Vec<String>,
    timeout: Duration,
    root: PathBuf,
}

/// Load the observer named `id` from the project's configuration.
pub fn load(root: &Path, id: &str) -> Result<CommandObserver, ObserverError> {
    let path = config_path(root);
    if !path.exists() {
        return Err(ObserverError::NoConfig(path));
    }
    let text = std::fs::read_to_string(&path).map_err(|source| ObserverError::Read {
        path: path.clone(),
        source,
    })?;
    let config: ConfigFile =
        serde_json::from_str(&text).map_err(|source| ObserverError::Parse {
            path: path.clone(),
            source,
        })?;
    let entry = config
        .observers
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| ObserverError::Unknown {
            id: id.to_string(),
            path,
        })?;
    if entry
        .command
        .first()
        .is_none_or(|program| program.is_empty())
    {
        return Err(ObserverError::EmptyCommand(entry.id));
    }
    let timeout_ms = entry.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
        return Err(ObserverError::Timeout { id: entry.id });
    }
    Ok(CommandObserver {
        id: entry.id,
        command: entry.command,
        timeout: Duration::from_millis(timeout_ms),
        root: root.to_path_buf(),
    })
}

fn unavailable(reason: impl Into<String>) -> EffectObservation {
    EffectObservation::Unavailable {
        reason: reason.into(),
    }
}

impl EffectObserver for CommandObserver {
    fn name(&self) -> &str {
        &self.id
    }

    fn observe(&self, operation: &OperationRef) -> EffectObservation {
        let Some((program, args)) = self.command.split_first() else {
            return unavailable("observer has no command");
        };
        let request = match serde_json::to_vec(operation) {
            Ok(request) => request,
            Err(error) => return unavailable(format!("cannot encode request: {error}")),
        };
        let mut child = match Command::new(program)
            .args(args)
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => return unavailable(format!("observer did not start: {error}")),
        };
        if let Some(mut stdin) = child.stdin.take() {
            // A command that ignores stdin closes the pipe early; its reply
            // still decides the outcome.
            let _ = stdin.write_all(&request);
        }
        let (sender, reply) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            // Read off-thread so a grandchild holding the pipe open cannot
            // outlast the timeout.
            std::thread::spawn(move || {
                let mut text = String::new();
                let read = stdout.take(MAX_REPLY_BYTES + 1).read_to_string(&mut text);
                let _ = sender.send(read.map(|_| text));
            });
        }
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return unavailable(format!(
                        "observer timed out after {} ms",
                        self.timeout.as_millis()
                    ));
                }
                Err(error) => return unavailable(format!("observer wait failed: {error}")),
            }
        };
        if !status.success() {
            return unavailable(format!("observer exited with {status}"));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match reply.recv_timeout(remaining.max(POLL)) {
            Ok(Ok(text)) if text.len() as u64 > MAX_REPLY_BYTES => {
                unavailable("observer reply exceeds 64 KiB")
            }
            Ok(Ok(text)) => EffectObservation::parse_reply(&text),
            Ok(Err(error)) => unavailable(format!("observer reply unreadable: {error}")),
            Err(_) => unavailable("observer exited without closing its output"),
        }
    }
}
