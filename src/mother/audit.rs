//! The Mother audit trail: `~/.nostromo/audit/mother.jsonl`.
//!
//! The same rotating writer as the terminal audit (`crate::terminal::audit`):
//! directory `0700`, file `0600`, rotation at 10 MiB, twelve rotated files
//! kept. The events are a closed enum with no free-text field, so a job title,
//! a focus name, a session id, a reason, a question, a PR URL or a plan path
//! cannot reach the file: only job ids, focus tags, fixed words, enums and
//! counts.

use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::notices::{NoticeReason, NoticeScope};
use super::origin::{NotifyLevel, Via};
use crate::terminal::audit::AuditLog;

/// The live file under the user's home: `~/.nostromo/audit/mother.jsonl`.
pub fn default_path() -> PathBuf {
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".nostromo")
        .join("audit")
        .join("mother.jsonl")
}

/// One audited Mother event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum MotherAuditEvent {
    /// The daemon recorded who queued a job (an MCP caller's own focus, or the
    /// app's Send to agent, which has no focus).
    JobOriginStamped {
        job: String,
        /// The focus tag; absent when the user queued it in the app.
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<String>,
        via: Via,
    },
    /// A record claimed a focus whose session history does not hold the
    /// record's session id. Audited once per job.
    JobOriginUnverified { job: String, claimed_focus: String },
    /// A notice message reached a focus's agent: written to an idle session
    /// (`wake`), or the queued message was written after a turn.
    JobNoticeDelivered {
        job_ids: Vec<String>,
        focus: String,
        wake: bool,
        /// How many jobs the message carried.
        combined: usize,
    },
    /// A due notice for a focus waits (`cap`, `loop_guard`,
    /// `session_not_running`, `busy`, `quiet`). Audited when the reason changes.
    JobNoticeHeld { focus: String, reason: NoticeReason },
    /// Notices for a focus were thrown away: `focus_off`, `global_off`,
    /// `focus_closed` or `expired` (held longer than 24 h).
    JobNoticeDropped { focus: String, reason: &'static str },
    /// A notice about a PR the focus opened itself reached its agent.
    PrNoticeDelivered {
        focus: String,
        wake: bool,
        /// How many PRs the message carried.
        combined: usize,
    },
    /// A due PR notice for a focus waits. Audited when the reason changes.
    PrNoticeHeld { focus: String, reason: NoticeReason },
    /// PR notices for a focus were thrown away (the words of
    /// `JobNoticeDropped`).
    PrNoticeDropped { focus: String, reason: &'static str },
    /// A review requested of the user reached the built-in Perri focus's agent.
    ReviewRequestDelivered {
        focus: String,
        wake: bool,
        /// How many PRs the message carried.
        combined: usize,
    },
    /// A due review request for a focus waits. Audited when the reason changes.
    ReviewRequestHeld { focus: String, reason: NoticeReason },
    /// Review requests for a focus were thrown away (the words of
    /// `JobNoticeDropped`).
    ReviewRequestDropped { focus: String, reason: &'static str },
    /// A subscription message (an event a focus subscribed to in the user's
    /// configuration) reached its agent.
    SubscriptionDelivered {
        focus: String,
        wake: bool,
        /// How many events the message carried.
        combined: usize,
    },
    /// A due subscription message for a focus waits. Audited when the reason
    /// changes.
    SubscriptionHeld { focus: String, reason: NoticeReason },
    /// Subscription messages for a focus were thrown away (the words of
    /// `JobNoticeDropped`, and `stale`: a restored one a read did not confirm).
    SubscriptionDropped { focus: String, reason: &'static str },
    /// A subscription's message about an event was not sent: a fact failed its
    /// placeholder's check. Counts only.
    SubscriptionRefused { focus: String, refused: usize },
    /// A subscription's focus is closed: its events are not published. Audited
    /// once per subscription per run.
    SubscriptionFocusClosed { focus: String },
    /// No focus registry push since the daemon started named a subscription's
    /// focus (probably a typo in the config); its messages are still held for
    /// the focus. Audited once per subscription per run.
    SubscriptionFocusUnseen { focus: String },
    /// A subscribed series has gone quiet: no instance that would be announced
    /// in the next 35 days, from a fresh, complete read of every id. Once per
    /// subscription per daemon run, re-armed when it is no longer quiet. Counts
    /// only.
    SubscriptionQuiet {
        focus: String,
        index: usize,
        case: &'static str,
        series: usize,
        past: usize,
    },
    /// The daemon applied the configured subscriptions: how many are in force
    /// and how many were rejected.
    SubscriptionsLoaded { count: usize, rejected: usize },
    /// The operator app changed a notice switch.
    MotherNoticeSettingsChanged {
        scope: NoticeScope,
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<NotifyLevel>,
        #[serde(skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
    },
    /// A message from another Claude session reached a session this daemon
    /// hosts. Tags, booleans, fixed words and counts only. A tag that cannot
    /// be part of a subject is left out and `unpublishable` says so.
    PeerMessageObserved {
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        from_focus: Option<String>,
        /// `focus`, `outside` (a verified pid that is no hosted session) or
        /// `unverified` (the line had no usable verified pid).
        sender: &'static str,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        unpublishable: bool,
        began_turn: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        sender_turn: Option<&'static str>,
        bytes: u64,
        hops: u8,
    },
    /// Focuses messaging each other back and forth with no user turn: a
    /// suspected loop. Audited and logged only; no session is told.
    PeerLoopSuspected {
        focuses: Vec<String>,
        messages: usize,
        window_s: u64,
    },
    /// A focus left a suspected loop (`user_turn` or `quiet`).
    PeerLoopCleared { focus: String, reason: &'static str },
    /// A peer that is not the operator app tried to change a notice switch
    /// (`local_other`, `network`).
    MotherNoticeSettingsRefused { peer: &'static str },
}

/// Appends [`MotherAuditEvent`]s. Cheap to clone.
#[derive(Clone, Debug)]
pub struct MotherAudit {
    log: AuditLog,
}

impl MotherAudit {
    /// A log appending to `path`, creating its directory with mode `0700`.
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            log: AuditLog::open(path)?,
        })
    }

    /// A log that records nothing (tests, daemons without a home, or a file
    /// that could not be opened: origins are still computed).
    pub fn disabled() -> Self {
        Self {
            log: AuditLog::disabled(),
        }
    }

    /// The live file, if this log records anything.
    pub fn path(&self) -> Option<&Path> {
        self.log.path()
    }

    /// Append one event. A failed write is logged (content-free) and
    /// otherwise ignored: a job's origin never depends on the audit file.
    pub fn record(&self, event: &MotherAuditEvent) {
        if let Err(e) = self.log.append(event) {
            tracing::warn!(error = %e.kind(), "mother audit append failed");
        }
    }
}
