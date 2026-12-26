//! The run's state, its wire and its file (`<state_root>/perri-run.json`).
//!
//! `idle` (no run) → `queued` (start accepted, preflight running) → `running`
//! (session spawned, prompt delivered) → `done` | `failed(reason)`. The file
//! holds the current run plus the last [`HISTORY`] runs, mode 0600, written
//! atomically **before** a transition is announced. A daemon that finds a run
//! `queued` or `running` at start fails it (`perri_stopped`, `daemon_restarted`);
//! nothing restarts on its own.
//!
//! Every enum is `snake_case` with `#[serde(other)] Unknown`, so an older
//! reader decodes a newer value.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::data::perri_decisions::{
    answers_offered, Answer, DecisionKind, DecisionState, PerriDecision, Recommendation,
};
use crate::data::perri_queue::CiState;

/// The file's name under the daemon's state root.
pub const FILE_NAME: &str = "perri-run.json";
/// Ended runs kept besides the current one.
pub const HISTORY: usize = 10;

macro_rules! run_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($var,)+
            /// A value this build does not know (a newer writer's).
            #[serde(other)]
            Unknown,
        }

        impl $name {
            /// Every known value (not `Unknown`).
            pub const ALL: &'static [$name] = &[$($name::$var),+];

            /// The wire word: a closed code, safe to log.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$var => $s,)+
                    $name::Unknown => "unknown",
                }
            }
        }
    };
}

run_enum!(
    /// Where a run is.
    RunState { Queued => "queued", Running => "running", Done => "done", Failed => "failed" }
);

run_enum!(
    /// Why a run failed (B6: every failure has one).
    RunFailure {
        GithubUnreachable => "github_unreachable",
        ClaudeUnavailable => "claude_unavailable",
        PerriStopped => "perri_stopped",
        PerriDisabled => "perri_disabled",
    }
);

run_enum!(
    /// What stopped Perri, with `perri_stopped` (the Mac only; job 4 strips it
    /// for devices).
    StopDetail {
        SessionDied => "session_died",
        DaemonRestarted => "daemon_restarted",
        TimedOut => "timed_out",
        SpendCap => "spend_cap",
        StoppedOnMac => "stopped_on_mac",
    }
);

run_enum!(
    /// Who started a run.
    StarterKind { Mac => "mac", Device => "device" }
);

/// Who started a run: the Mac (its host name) or a device (its name).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartedBy {
    pub kind: StarterKind,
    pub name: String,
}

impl StartedBy {
    /// The Mac at this desk, named `host`.
    pub fn mac(host: &str) -> Self {
        Self {
            kind: StarterKind::Mac,
            name: host.to_owned(),
        }
    }

    /// A paired device, by the name this Mac knows it by.
    pub fn device(name: &str) -> Self {
        Self {
            kind: StarterKind::Device,
            name: name.to_owned(),
        }
    }
}

/// THE RUN WIRE (jobs 3 and 4 quote it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerriRunWire {
    pub run_id: String,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<RunFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_detail: Option<StopDetail>,
    pub started_by: StartedBy,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    /// PRs in the run's snapshot.
    pub total: u32,
    /// Snapshot PRs with a decision from this run (any recommendation) or carried over.
    pub reviewed: u32,
    /// Of those: decisions with a posting answer offered (approve / request
    /// changes / comment, batch members), on a PR that is not protected.
    pub decided: u32,
    /// Discuss, skip, protected, and (once ended) not reached.
    pub left_for_host: u32,
    /// Open decisions with a posting answer, across all runs, right now.
    pub waiting: u32,
}

/// One PR of a run's snapshot: the daemon's own queue facts at start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotPr {
    pub repo: String,
    pub number: u64,
    pub head_sha: String,
    pub bucket: String,
    pub ci: CiState,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_lines: Option<u64>,
    /// A protected repository: a decision on it is answered at the Mac only.
    #[serde(default)]
    pub protected: bool,
    /// The `open` or `left` decision for this head that existed when the run
    /// started ("carried over"): the PR is done from the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_over: Option<String>,
}

/// One run as the file keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub state: RunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<RunFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_detail: Option<StopDetail>,
    pub started_by: StartedBy,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    #[serde(default)]
    pub snapshot: Vec<SnapshotPr>,
}

impl RunRecord {
    /// A new run, `queued`.
    pub fn queued(run_id: String, started_by: StartedBy, now_ms: i64) -> Self {
        Self {
            run_id,
            state: RunState::Queued,
            failure: None,
            stop_detail: None,
            started_by,
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            ended_at_ms: None,
            snapshot: Vec::new(),
        }
    }

    /// `queued` or `running`.
    pub fn is_active(&self) -> bool {
        matches!(self.state, RunState::Queued | RunState::Running)
    }

    /// `queued` → `running`.
    pub fn run(&mut self, now_ms: i64) {
        if self.state == RunState::Queued {
            self.state = RunState::Running;
            self.updated_at_ms = now_ms;
        }
    }

    /// An active run → `done`.
    pub fn finish(&mut self, now_ms: i64) {
        if self.is_active() {
            self.state = RunState::Done;
            self.updated_at_ms = now_ms;
            self.ended_at_ms = Some(now_ms);
        }
    }

    /// An active run → `failed(reason)`; `detail` only with `perri_stopped`.
    pub fn fail(&mut self, reason: RunFailure, detail: Option<StopDetail>, now_ms: i64) {
        if self.is_active() {
            self.state = RunState::Failed;
            self.failure = Some(reason);
            self.stop_detail = detail.filter(|_| reason == RunFailure::PerriStopped);
            self.updated_at_ms = now_ms;
            self.ended_at_ms = Some(now_ms);
        }
    }

    /// The decision that covers snapshot PR `pr` for this run: one this run
    /// proposed for the PR (any head, any state), else the one carried over.
    pub fn decision_for<'a>(
        &self,
        pr: &SnapshotPr,
        decisions: &'a [PerriDecision],
    ) -> Option<&'a PerriDecision> {
        decisions
            .iter()
            .find(|d| {
                d.run_id.as_deref() == Some(self.run_id.as_str())
                    && d.prs
                        .iter()
                        .any(|p| p.number == pr.number && p.repo.eq_ignore_ascii_case(&pr.repo))
            })
            .or_else(|| {
                let id = pr.carried_over.as_deref()?;
                decisions.iter().find(|d| d.id == id)
            })
    }

    /// Is snapshot PR `pr` done (a decision from this run, or carried over)?
    pub fn is_done(&self, pr: &SnapshotPr, decisions: &[PerriDecision]) -> bool {
        pr.carried_over.is_some() || self.decision_for(pr, decisions).is_some()
    }

    /// The wire, with every count derived from the snapshot and `decisions`
    /// (the whole store), never counted by hand.
    pub fn wire(&self, decisions: &[PerriDecision]) -> PerriRunWire {
        let ended = !self.is_active();
        let (mut reviewed, mut decided, mut left) = (0u32, 0u32, 0u32);
        for pr in &self.snapshot {
            match self.decision_for(pr, decisions) {
                Some(d) => {
                    reviewed += 1;
                    if posts(d) && !pr.protected {
                        decided += 1;
                    } else {
                        left += 1;
                    }
                }
                // Carried over, but the record is gone from the store.
                None if pr.carried_over.is_some() => {
                    reviewed += 1;
                    left += 1;
                }
                None if ended => left += 1,
                None => {}
            }
        }
        PerriRunWire {
            run_id: self.run_id.clone(),
            state: self.state,
            failure: self.failure,
            stop_detail: self.stop_detail,
            started_by: self.started_by.clone(),
            started_at_ms: self.started_at_ms,
            updated_at_ms: self.updated_at_ms,
            ended_at_ms: self.ended_at_ms,
            total: self.snapshot.len() as u32,
            reviewed,
            decided,
            left_for_host: left,
            waiting: waiting(decisions),
        }
    }
}

/// Does `d` recommend a review that posts (approve, comment, request
/// changes, or a batch)?
fn posts(d: &PerriDecision) -> bool {
    d.kind == DecisionKind::Batch
        || matches!(
            d.recommendation,
            Recommendation::Approve | Recommendation::Comment | Recommendation::RequestChanges
        )
}

/// Open decisions with a posting answer, across all runs.
pub fn waiting(decisions: &[PerriDecision]) -> u32 {
    decisions
        .iter()
        .filter(|d| d.state == DecisionState::Open)
        .filter(|d| {
            answers_offered(d)
                .iter()
                .any(|a| matches!(a, Answer::Approve | Answer::RequestChanges))
        })
        .count() as u32
}

/// The file: the current run and the last [`HISTORY`] ended ones (newest first).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<RunRecord>,
    #[serde(default)]
    pub history: Vec<RunRecord>,
}

impl RunFile {
    /// Read `path` leniently: a missing or unreadable file is empty.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Write `path` atomically, mode 0600.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        write_private_atomic(path, &bytes)
    }

    /// Make `run` the current run; the previous current goes to the history.
    pub fn begin(&mut self, run: RunRecord) {
        if let Some(prev) = self.current.take() {
            self.history.insert(0, prev);
            self.history.truncate(HISTORY);
        }
        self.current = Some(run);
    }

    /// The current run, if it is `run_id` and still `queued` or `running`.
    pub fn active_mut(&mut self, run_id: &str) -> Option<&mut RunRecord> {
        self.current
            .as_mut()
            .filter(|r| r.run_id == run_id && r.is_active())
    }

    /// Fail a run an earlier daemon left `queued` or `running`. Returns whether
    /// anything changed.
    pub fn fail_interrupted(&mut self, now_ms: i64) -> bool {
        match self.current.as_mut() {
            Some(run) if run.is_active() => {
                run.fail(
                    RunFailure::PerriStopped,
                    Some(StopDetail::DaemonRestarted),
                    now_ms,
                );
                true
            }
            _ => false,
        }
    }
}

/// Write `bytes` to `path` through a sibling temp file, mode 0600, renamed into place.
fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp: PathBuf = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
