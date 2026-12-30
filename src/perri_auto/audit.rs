//! What auto mode did: `<state_root>/perri-auto-audit.jsonl`, mode 0600, one
//! JSON line per event, appended and fsynced, pruned to 90 days at start.
//!
//! A row names the repository, PR number, full head and review id: enough to
//! find a review and answer it with a later one. It never holds a title, a
//! review's text, a path, Perri's reasoning or a GitHub login. The file stays on
//! this Mac.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::By;
use crate::data::perri_decisions::{wire_enum, Confidence, DecisionPr, PerriDecision, ReviewEvent};

/// The file's name under the state root.
pub const FILE_NAME: &str = "perri-auto-audit.jsonl";
/// Rows older than this are dropped at start.
pub const RETENTION_DAYS: i64 = 90;
/// The most rows one read gives.
pub const MAX_ROWS: u16 = 200;

wire_enum!(
    /// What a row is about.
    AuditEvent {
        Armed => "armed",
        Reconfirmed => "reconfirmed",
        TurnedOff => "turned_off",
        Tripped => "tripped",
        Lapsed => "lapsed",
        Posted => "posted",
        NotPosted => "not_posted",
        Skipped => "skipped",
    }
);

/// One line. Which fields a row has depends on its event
/// (`docs/perri-auto-mode.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRow {
    pub at: DateTime<Utc>,
    pub event: AuditEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<By>,
    /// In the file only: [`AuditLog::query`] leaves it out, so no wire has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// 40 hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_event: Option<ReviewEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<u64>,
    /// `review_digest` of what was (or would have been) posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,
    /// `not_posted` only: the engine's closed word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// `tripped`, `lapsed` and `skipped`: why, a closed word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl AuditRow {
    /// A row with nothing but its time and event.
    pub fn new(at: DateTime<Utc>, event: AuditEvent) -> AuditRow {
        AuditRow {
            at,
            event,
            by: None,
            grant_id: None,
            rules_version: None,
            decision_id: None,
            repo: None,
            number: None,
            head: None,
            review_event: None,
            review_id: None,
            text_sha256: None,
            confidence: None,
            code: None,
            reason: None,
        }
    }

    /// The same, about one PR of a decision.
    pub fn about(at: DateTime<Utc>, event: AuditEvent, d: &PerriDecision, pr: &DecisionPr) -> Self {
        AuditRow {
            decision_id: Some(d.id.clone()),
            repo: Some(pr.repo.clone()),
            number: Some(pr.number),
            head: Some(pr.head_sha.clone()),
            ..AuditRow::new(at, event)
        }
    }
}

/// The file.
pub struct AuditLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl AuditLog {
    /// The log under `state_root`, pruned at `now`.
    pub fn open(state_root: &Path, now: DateTime<Utc>) -> Self {
        let log = AuditLog {
            path: state_root.join(FILE_NAME),
            lock: Mutex::new(()),
        };
        log.prune(now);
        log
    }

    /// Append `rows`, fsynced. A failure is warned about by the caller's code
    /// word only.
    pub fn append(&self, rows: &[AuditRow]) -> std::io::Result<()> {
        let mut bytes = Vec::new();
        for row in rows {
            serde_json::to_writer(&mut bytes, row).map_err(std::io::Error::other)?;
            bytes.push(b'\n');
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.open_append()?;
        file.write_all(&bytes)?;
        file.sync_all()
    }

    /// Can a row be written now? Asked before auto mode is turned on: a
    /// permission whose posts cannot be recorded is not given.
    pub fn writable(&self) -> bool {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.open_append().is_ok()
    }

    fn open_append(&self) -> std::io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
    }

    fn read(&self) -> Vec<AuditRow> {
        std::fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// The newest `limit` rows (at most [`MAX_ROWS`]) at or after `since_ms`,
    /// oldest first, without the grant.
    pub fn query(&self, since_ms: Option<i64>, limit: u16) -> Vec<AuditRow> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows: Vec<AuditRow> = self
            .read()
            .into_iter()
            .filter(|r| since_ms.is_none_or(|s| r.at.timestamp_millis() >= s))
            .map(|r| AuditRow {
                grant_id: None,
                ..r
            })
            .collect();
        let limit = usize::from(limit.min(MAX_ROWS));
        rows.drain(..rows.len().saturating_sub(limit));
        rows
    }

    /// Drop rows older than [`RETENTION_DAYS`]. A line that does not parse is
    /// kept: this is a record, and dropping what cannot be read hides it.
    fn prune(&self, now: DateTime<Utc>) {
        let cutoff = now - chrono::Duration::days(RETENTION_DAYS);
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return;
        };
        let kept: String = raw
            .lines()
            .filter(|l| serde_json::from_str::<AuditRow>(l).map_or(true, |r| r.at >= cutoff))
            .flat_map(|l| [l, "\n"])
            .collect();
        if kept.len() != raw.len() && self.rewrite(&kept).is_err() {
            tracing::warn!("perri auto mode: the audit could not be pruned");
        }
    }

    fn rewrite(&self, text: &str) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = self.path.with_extension("jsonl.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn at(day: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_766_000_000, 0).unwrap() + chrono::Duration::days(day)
    }

    #[test]
    fn rows_are_appended_privately_and_read_back_newest_last_without_the_grant() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::open(dir.path(), at(0));
        assert!(log.writable());
        for d in 0..5 {
            let mut row = AuditRow::new(at(d), AuditEvent::Armed);
            row.grant_id = Some("AAAAAAAAAAAAAAAAAAAAAA".into());
            log.append(&[row]).unwrap();
        }
        let path = dir.path().join(FILE_NAME);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(std::fs::read_to_string(&path).unwrap().contains("grant_id"));
        let rows = log.query(None, 2);
        assert_eq!(
            rows.iter().map(|r| r.at).collect::<Vec<_>>(),
            [at(3), at(4)]
        );
        assert!(rows.iter().all(|r| r.grant_id.is_none()));
        assert_eq!(log.query(Some(at(4).timestamp_millis()), 200).len(), 1);
    }

    #[test]
    fn a_start_drops_rows_past_90_days_and_keeps_what_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::open(dir.path(), at(0));
        log.append(&[
            AuditRow::new(at(0), AuditEvent::Armed),
            AuditRow::new(at(1), AuditEvent::Lapsed),
        ])
        .unwrap();
        let path = dir.path().join(FILE_NAME);
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("half a li\n");
        std::fs::write(&path, raw).unwrap();
        let log = AuditLog::open(dir.path(), at(91));
        assert_eq!(log.query(None, 200).len(), 1, "the older row is gone");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("half a li"));
    }

    #[test]
    fn one_read_gives_at_most_200_rows() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::open(dir.path(), at(0));
        let rows: Vec<AuditRow> = (0..250)
            .map(|_| AuditRow::new(at(0), AuditEvent::Skipped))
            .collect();
        log.append(&rows).unwrap();
        assert_eq!(log.query(None, u16::MAX).len(), 200);
    }
}
