//! [`ProcessRunner`]: the host's `claude -p` process runner for the framer.
//!
//! `lambert-core` never starts a process: a stepper builds a [`RunSpec`] and
//! hands it to a [`HeadlessRunner`] the host implements (L10a). This is that
//! host piece. It follows the hardened headless spawn in
//! [`crate::model::catalog`]: piped stdin, captured stdout, **stderr thrown
//! away unread** (it can carry prompt or file content, so it is never held and
//! never logged), and `kill_on_drop` so the child cannot outlive the run.
//!
//! What the runner does *not* do: pick the arguments. The crate's spec says
//! what the child may see (no MCP servers, no tools beyond its `args`); the
//! runner only prepends the executable, sets the working directory and
//! environment, and marks the child with [`FRAMER_ENV`] so Nostromo's own
//! hooks can tell a framer run from a person's session.

use std::path::PathBuf;
use std::process::Stdio;

use anyhow::Result;
use async_trait::async_trait;
use lambert_core::framer::runner::{HeadlessRunner, RunOutput, RunSpec, RunnerError};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tracing::debug;

use crate::ipc::session_manager::resolve_claude;

/// Set to `1` in every framer child's environment.
pub const FRAMER_ENV: &str = "NOSTROMO_LAMBERT_FRAMER";

/// Runs the framer's headless `claude` invocations as child processes.
#[derive(Debug, Clone)]
pub struct ProcessRunner {
    executable: PathBuf,
}

impl ProcessRunner {
    /// A runner for the `claude` CLI [`resolve_claude`] finds, resolved once.
    pub fn new() -> Result<Self> {
        Ok(Self::with_executable(resolve_claude()?))
    }

    /// A runner for the executable at `path` (tests give it a fake CLI).
    pub fn with_executable(path: impl Into<PathBuf>) -> Self {
        Self {
            executable: path.into(),
        }
    }
}

#[async_trait]
impl HeadlessRunner for ProcessRunner {
    async fn run(&self, spec: RunSpec) -> Result<RunOutput, RunnerError> {
        let mut child = Command::new(&self.executable)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .env(FRAMER_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                let class = spawn_class(&e);
                debug!(class, "lambert framer child did not start");
                RunnerError::Spawn(class.to_owned())
            })?;

        let mut stdin = child.stdin.take();
        let input = spec.stdin;
        // Write the prompt and close stdin while stdout is drained, so a child
        // that answers before it has read everything cannot deadlock the pair.
        // A write error (the child left without reading) is the child's
        // business: its exit status says how it went.
        let feed = async move {
            if let Some(stdin) = stdin.as_mut() {
                let _ = stdin.write_all(input.as_bytes()).await;
                let _ = stdin.shutdown().await;
            }
            drop(stdin);
        };
        let finish = async { tokio::join!(feed, child.wait_with_output()).1 };

        // On timeout the future (and with it the child) is dropped: killed.
        match tokio::time::timeout(spec.timeout, finish).await {
            Err(_) => {
                debug!("lambert framer child timed out");
                Err(RunnerError::Timeout)
            }
            Ok(Err(e)) => {
                let class = spawn_class(&e);
                debug!(class, "lambert framer child could not be waited for");
                Err(RunnerError::Spawn(class.to_owned()))
            }
            Ok(Ok(out)) => Ok(RunOutput {
                exit_code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            }),
        }
    }
}

/// A short class for an I/O failure: never the OS message, which names paths.
fn spawn_class(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::NotFound => "not_found",
        std::io::ErrorKind::PermissionDenied => "permission_denied",
        _ => "other",
    }
}
