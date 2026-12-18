//! The manual states' audit log: `<state_root>/perri-queue-audit.jsonl`, mode
//! 0600, one JSON object per line, appended.  Kept for 90 days: pruned when
//! the daemon starts and once a day after.
//!
//! Every line carries the same keys (absent facts are `null`), so a reader
//! never guesses.  The operator reads it per PR, newest first, at most 50.
//! This is the queue's own log; the approvals audit is a different file.

use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::store::HiddenEntry;
use super::{ManualState, Resurface, SetBy};

/// File name under the daemon's state root.
pub const AUDIT_FILE: &str = "perri-queue-audit.jsonl";
/// Entries older than this are pruned.
pub const KEEP_DAYS: i64 = 90;
/// A history read returns at most this many entries.
pub const HISTORY_MAX: usize = 50;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEvent {
    /// A state was set on a PR that had none.
    Set,
    /// A state replaced another.
    Changed,
    /// "Show in Needs you" cleared it.
    Unhidden,
    /// An event on the PR cleared it (see `cause`).
    Resurfaced,
    /// Its `until` passed.
    Expired,
    /// The PR closed or merged, or the store was full.
    Retired,
    /// A line of Perri's ignore file became a live state.
    Imported,
    /// A line of Perri's ignore file did not (see `cause`, and `count` for a
    /// summary entry).
    ImportedSkipped,
    #[serde(other)]
    Unknown,
}

/// Why, for a re-surface, an expiry, a retirement or a skipped import line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditCause {
    NewHead,
    Rerequested,
    /// The operator was mentioned after the state was set.
    MentionedYou,
    Until,
    TargetVersion,
    Closed,
    Merged,
    /// The store was full; the oldest entry went.
    Capacity,
    /// An import line whose PR's head has moved.
    OutOfDate,
    /// An import line whose PR could not be read.
    Unreadable,
    /// Import lines that did not parse (counted).
    Malformed,
    /// Import lines past the limit (counted).
    OverLimit,
    /// A `set_at` or `until` more than 30 days ahead: the clock ran ahead
    /// when it was set.
    ClockAhead,
    /// An import line whose PR already had a state.
    Existing,
    #[serde(other)]
    Unknown,
}

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts: DateTime<Utc>,
    pub repo: String,
    pub number: u64,
    pub event: AuditEvent,
    pub state: Option<ManualState>,
    /// The group word (`held`, `deferred`, `ignored`, …) or, for a rule, the
    /// rule's reason word (`held_rule_major`).
    pub reason_code: Option<String>,
    pub reason: Option<String>,
    pub deferred_to: Option<String>,
    pub set_by: Option<SetBy>,
    pub head_sha: Option<String>,
    #[serde(default)]
    pub resurface_on: Vec<Resurface>,
    pub cause: Option<AuditCause>,
    /// How many lines a summary entry stands for.
    pub count: Option<u32>,
}

impl AuditEntry {
    /// An entry about `entry`, with its facts.
    pub fn about(ts: DateTime<Utc>, event: AuditEvent, entry: &HiddenEntry) -> Self {
        AuditEntry {
            ts,
            repo: entry.repo.clone(),
            number: entry.number,
            event,
            state: Some(entry.state),
            reason_code: Some(entry.state.word().to_owned()),
            reason: Some(entry.reason.clone()).filter(|r| !r.is_empty()),
            deferred_to: entry.deferred_to.clone(),
            set_by: Some(entry.set_by.clone()),
            head_sha: Some(entry.head_sha.clone()).filter(|h| !h.is_empty()),
            resurface_on: resurface_on(entry),
            cause: None,
            count: None,
        }
    }

    /// A bare entry for a PR (or none: `repo` empty, `number` 0).
    pub fn bare(ts: DateTime<Utc>, repo: &str, number: u64, event: AuditEvent) -> Self {
        AuditEntry {
            ts,
            repo: repo.to_owned(),
            number,
            event,
            state: None,
            reason_code: None,
            reason: None,
            deferred_to: None,
            set_by: None,
            head_sha: None,
            resurface_on: Vec::new(),
            cause: None,
            count: None,
        }
    }

    pub fn with_cause(mut self, cause: AuditCause) -> Self {
        self.cause = Some(cause);
        self
    }
}

/// What brings an entry's PR back, as the row says it.
pub fn resurface_on(entry: &HiddenEntry) -> Vec<Resurface> {
    let mut out = Vec::new();
    if entry.state == ManualState::ShownByHand {
        out.push(Resurface::NewHead);
        return out;
    }
    if entry.resurface_on_new_head {
        out.push(Resurface::NewHead);
    }
    if entry.until.is_some() {
        out.push(Resurface::Until);
    }
    if entry.target_version.is_some() {
        out.push(Resurface::TargetVersion);
    }
    out.push(Resurface::Rerequested);
    out
}

/// The log.  Without a path (tests, a daemon with no state root) it keeps its
/// entries in memory.
#[derive(Debug, Default)]
pub struct AuditLog {
    path: Option<PathBuf>,
    memory: Vec<AuditEntry>,
    last_prune: Option<DateTime<Utc>>,
}

impl AuditLog {
    pub fn open(state_root: &Path) -> Self {
        AuditLog {
            path: Some(state_root.join(AUDIT_FILE)),
            ..Default::default()
        }
    }

    pub fn in_memory() -> Self {
        AuditLog::default()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Append one entry.  A write that fails is logged by kind, never content.
    pub fn append(&mut self, entry: &AuditEntry) {
        let Some(path) = &self.path else {
            self.memory.push(entry.clone());
            return;
        };
        if let Err(e) = append_line(path, entry) {
            tracing::warn!(error_kind = ?e.kind(), "perri queue audit could not be written");
        }
    }

    /// Every entry, oldest first.
    pub fn entries(&self) -> Vec<AuditEntry> {
        match &self.path {
            None => self.memory.clone(),
            Some(path) => read_all(path),
        }
    }

    /// The PR's entries, newest first, at most [`HISTORY_MAX`].
    pub fn history(&self, repo: &str, number: u64) -> Vec<AuditEntry> {
        let mut out: Vec<AuditEntry> = self
            .entries()
            .into_iter()
            .filter(|e| e.number == number && e.repo.eq_ignore_ascii_case(repo))
            .collect();
        out.reverse();
        out.truncate(HISTORY_MAX);
        out
    }

    /// Drop entries older than [`KEEP_DAYS`].  Returns how many went.
    pub fn prune(&mut self, now: DateTime<Utc>) -> usize {
        self.last_prune = Some(now);
        let cutoff = now - Duration::days(KEEP_DAYS);
        let Some(path) = self.path.clone() else {
            let before = self.memory.len();
            self.memory.retain(|e| e.ts >= cutoff);
            return before - self.memory.len();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return 0;
        };
        let mut kept = String::new();
        let mut dropped = 0;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str::<AuditEntry>(line) {
                Ok(e) if e.ts >= cutoff => {
                    kept.push_str(line);
                    kept.push('\n');
                }
                _ => dropped += 1,
            }
        }
        if dropped > 0 {
            if let Err(e) = crate::ipc::device_sharing::write_private_atomic(&path, kept.as_bytes())
            {
                tracing::warn!(error_kind = ?e.kind(), "perri queue audit could not be pruned");
                return 0;
            }
        }
        dropped
    }

    /// Prune when it has not been done in the last day.
    pub fn prune_if_due(&mut self, now: DateTime<Utc>) {
        let due = self
            .last_prune
            .is_none_or(|last| now - last >= Duration::days(1));
        if due {
            let dropped = self.prune(now);
            if dropped > 0 {
                tracing::debug!(dropped, "perri queue audit pruned");
            }
        }
    }
}

fn append_line(path: &Path, entry: &AuditEntry) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut line = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&line)
}

fn read_all(path: &Path) -> Vec<AuditEntry> {
    std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}
