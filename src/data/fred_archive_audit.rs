//! Audit lines for Fred mail archive, undo, refusal and failure events,
//! appended to the daemon's activity log (`crate::model::activity::activity_path`)
//! in that file's existing shape (see `agent_bus::ActivityEvent`).
//!
//! [`ArchiveAudit`] deliberately has no field that could hold a subject,
//! sender, recipient, preview or body. Keep it that way.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use serde::Serialize;

/// Longest message id written; ids come from clients.
pub const MAX_ID_CHARS: usize = 512;

/// What was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveAction {
    Archive,
    Undo,
    Refused,
}

/// How it ended: success, a failure, or why it was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveOutcome {
    Ok,
    // Failures.
    Permission,
    Gone,
    Throttled,
    Server,
    Network,
    TokenExpired,
    NoArchiveFolder,
    UndoGone,
    UndoGaveUp,
    /// The message may be in the Inbox or the Archive folder.
    Unconfirmed,
    /// The job died before it had sent anything.
    JobFailed,
    // Refusals.
    NotReady,
    MalformedId,
    NotInInbox,
    UnknownRequest,
    /// The request's commit was too long ago to still be sent.
    CommitTooOld,
    UndoWindowClosed,
    /// Nothing this daemon archived goes by that id.
    UndoNotArchived,
    /// An earlier undo of the message has already ended.
    UndoAlreadyEnded,
    RefusedNetwork,
    NotOperatorApp,
}

/// Who asked: the app window, or the kind of peer that was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveOrigin {
    App,
    LocalOther,
    Tcp,
    Paired,
    Satellite,
}

/// One Fred archive event.
#[derive(Debug, Clone)]
pub struct ArchiveAudit {
    pub action: ArchiveAction,
    pub outcome: ArchiveOutcome,
    /// The message id before the move.
    pub message_id: Option<String>,
    /// The message id after the move.
    pub new_message_id: Option<String>,
    pub origin: ArchiveOrigin,
}

#[derive(Serialize)]
struct Line {
    ts: String,
    agent: &'static str,
    kind: &'static str,
    summary: String,
    action: ArchiveAction,
    outcome: ArchiveOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_message_id: Option<String>,
    origin: ArchiveOrigin,
}

/// Append `entry` to the log at `path`. Best effort: a failure is logged
/// without the entry's contents and never fails the archive.
pub fn append(path: &Path, entry: &ArchiveAudit) {
    if let Err(e) = try_append(path, entry) {
        tracing::warn!(path = %path.display(), "could not append Fred archive audit line: {e:#}");
    }
}

fn try_append(path: &Path, entry: &ArchiveAudit) -> anyhow::Result<()> {
    let line = Line {
        ts: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        agent: "fred",
        kind: "fred_archive",
        summary: summary(entry.action, entry.outcome),
        action: entry.action,
        outcome: entry.outcome,
        message_id: entry.message_id.as_deref().map(clean_id),
        new_message_id: entry.new_message_id.as_deref().map(clean_id),
        origin: entry.origin,
    };
    let mut text = serde_json::to_string(&line)?;
    text.push('\n');
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    Ok(())
}

/// A fixed phrase built only from the action and outcome.
fn summary(action: ArchiveAction, outcome: ArchiveOutcome) -> String {
    let action = match action {
        ArchiveAction::Archive => "archive",
        ArchiveAction::Undo => "undo",
        ArchiveAction::Refused => "refused",
    };
    let outcome = match outcome {
        ArchiveOutcome::Ok => "done",
        ArchiveOutcome::Permission => "permission denied",
        ArchiveOutcome::Gone => "message no longer there",
        ArchiveOutcome::Throttled => "throttled",
        ArchiveOutcome::Server => "server error",
        ArchiveOutcome::Network => "network error",
        ArchiveOutcome::TokenExpired => "sign-in expired",
        ArchiveOutcome::NoArchiveFolder => "no archive folder",
        ArchiveOutcome::UndoGone => "archived message no longer there",
        ArchiveOutcome::UndoGaveUp => "gave up undoing",
        ArchiveOutcome::Unconfirmed => "could not be confirmed",
        ArchiveOutcome::JobFailed => "job failed",
        ArchiveOutcome::NotReady => "not ready",
        ArchiveOutcome::MalformedId => "malformed message id",
        ArchiveOutcome::NotInInbox => "message not in inbox",
        ArchiveOutcome::UnknownRequest => "unknown request",
        ArchiveOutcome::CommitTooOld => "request too old",
        ArchiveOutcome::UndoWindowClosed => "undo window closed",
        ArchiveOutcome::UndoNotArchived => "not archived here",
        ArchiveOutcome::UndoAlreadyEnded => "undo already ended",
        ArchiveOutcome::RefusedNetwork => "network caller not allowed",
        ArchiveOutcome::NotOperatorApp => "not the operator app",
    };
    format!("Fred mail {action}: {outcome}")
}

fn clean_id(id: &str) -> String {
    id.chars()
        .filter(|c| !c.is_control())
        .take(MAX_ID_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use crate::agent_bus::ActivityEvent;

    const ACTIONS: [(ArchiveAction, &str); 3] = [
        (ArchiveAction::Archive, "archive"),
        (ArchiveAction::Undo, "undo"),
        (ArchiveAction::Refused, "refused"),
    ];

    const OUTCOMES: [(ArchiveOutcome, &str); 22] = [
        (ArchiveOutcome::Ok, "ok"),
        (ArchiveOutcome::Permission, "permission"),
        (ArchiveOutcome::Gone, "gone"),
        (ArchiveOutcome::Throttled, "throttled"),
        (ArchiveOutcome::Server, "server"),
        (ArchiveOutcome::Network, "network"),
        (ArchiveOutcome::TokenExpired, "token_expired"),
        (ArchiveOutcome::NoArchiveFolder, "no_archive_folder"),
        (ArchiveOutcome::UndoGone, "undo_gone"),
        (ArchiveOutcome::UndoGaveUp, "undo_gave_up"),
        (ArchiveOutcome::Unconfirmed, "unconfirmed"),
        (ArchiveOutcome::JobFailed, "job_failed"),
        (ArchiveOutcome::NotReady, "not_ready"),
        (ArchiveOutcome::MalformedId, "malformed_id"),
        (ArchiveOutcome::NotInInbox, "not_in_inbox"),
        (ArchiveOutcome::UnknownRequest, "unknown_request"),
        (ArchiveOutcome::CommitTooOld, "commit_too_old"),
        (ArchiveOutcome::UndoWindowClosed, "undo_window_closed"),
        (ArchiveOutcome::UndoNotArchived, "undo_not_archived"),
        (ArchiveOutcome::UndoAlreadyEnded, "undo_already_ended"),
        (ArchiveOutcome::RefusedNetwork, "refused_network"),
        (ArchiveOutcome::NotOperatorApp, "not_operator_app"),
    ];

    const ORIGINS: [(ArchiveOrigin, &str); 5] = [
        (ArchiveOrigin::App, "app"),
        (ArchiveOrigin::LocalOther, "local_other"),
        (ArchiveOrigin::Tcp, "tcp"),
        (ArchiveOrigin::Paired, "paired"),
        (ArchiveOrigin::Satellite, "satellite"),
    ];

    fn entry(action: ArchiveAction, outcome: ArchiveOutcome) -> ArchiveAudit {
        ArchiveAudit {
            action,
            outcome,
            message_id: Some("AAMkAGI2-old=".into()),
            new_message_id: Some("AAMkAGI2-new=".into()),
            origin: ArchiveOrigin::App,
        }
    }

    fn log_in(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("activity.jsonl")
    }

    fn lines_of(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| {
                serde_json::from_str(l).unwrap_or_else(|e| panic!("not a JSON line ({e}): {l}"))
            })
            .collect()
    }

    /// The line one append of `audit` writes to a fresh log.
    fn line_for(audit: &ArchiveAudit) -> serde_json::Value {
        let dir = tempfile::tempdir().unwrap();
        let log = log_in(&dir);
        append(&log, audit);
        let mut lines = lines_of(&log);
        assert_eq!(lines.len(), 1, "one line per call");
        lines.remove(0)
    }

    fn keys_of(line: &serde_json::Value) -> BTreeSet<&str> {
        line.as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect()
    }

    fn summary_of(audit: &ArchiveAudit) -> String {
        line_for(audit)["summary"].as_str().unwrap().to_owned()
    }

    #[test]
    fn an_archive_event_is_recorded_with_what_happened_to_which_message_and_who_asked() {
        let line = line_for(&entry(ArchiveAction::Archive, ArchiveOutcome::Ok));

        assert_eq!(line["agent"], "fred");
        assert_eq!(line["kind"], "fred_archive");
        assert_eq!(line["action"], "archive");
        assert_eq!(line["outcome"], "ok");
        assert_eq!(line["message_id"], "AAMkAGI2-old=");
        assert_eq!(line["new_message_id"], "AAMkAGI2-new=");
        assert_eq!(line["origin"], "app");

        let ts = line["ts"].as_str().unwrap();
        assert!(ts.ends_with('Z'), "UTC: {ts}");
        chrono::DateTime::parse_from_rfc3339(ts).unwrap();
    }

    #[test]
    fn each_call_appends_one_line_and_keeps_what_was_already_there() {
        let dir = tempfile::tempdir().unwrap();
        let log = log_in(&dir);
        let earlier = r#"{"ts":"2026-01-01T00:00:00Z","agent":"cody","kind":"tool_use","summary":"Read a file"}"#;
        std::fs::write(&log, format!("{earlier}\n")).unwrap();

        append(&log, &entry(ArchiveAction::Archive, ArchiveOutcome::Ok));
        append(&log, &entry(ArchiveAction::Undo, ArchiveOutcome::Ok));

        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.starts_with(&format!("{earlier}\n")), "{text}");
        assert!(text.ends_with('\n'), "{text}");
        let actions: Vec<_> = lines_of(&log)[1..]
            .iter()
            .map(|l| l["action"].clone())
            .collect();
        assert_eq!(actions, ["archive", "undo"]);
    }

    #[test]
    fn the_line_is_readable_by_the_activity_feed() {
        let dir = tempfile::tempdir().unwrap();
        let log = log_in(&dir);

        append(&log, &entry(ArchiveAction::Archive, ArchiveOutcome::Gone));

        let text = std::fs::read_to_string(&log).unwrap();
        let event: ActivityEvent = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(event.agent, "fred");
        assert_eq!(event.kind, "fred_archive");
        assert!(!event.summary.is_empty());
    }

    // An exact key set, so no subject, sender, recipient, preview or body can
    // be carried.
    #[test]
    fn the_line_carries_no_fields_beyond_the_audit_ones() {
        let line = line_for(&entry(ArchiveAction::Archive, ArchiveOutcome::Ok));

        assert_eq!(
            keys_of(&line),
            BTreeSet::from([
                "ts",
                "agent",
                "kind",
                "summary",
                "action",
                "outcome",
                "message_id",
                "new_message_id",
                "origin",
            ])
        );
    }

    #[test]
    fn an_unknown_message_id_is_left_out_of_the_line() {
        let mut audit = entry(ArchiveAction::Refused, ArchiveOutcome::NotOperatorApp);
        audit.message_id = None;
        audit.new_message_id = None;

        let line = line_for(&audit);

        assert_eq!(
            keys_of(&line),
            BTreeSet::from(["ts", "agent", "kind", "summary", "action", "outcome", "origin"])
        );
    }

    #[test]
    fn every_action_outcome_and_origin_is_written_by_its_snake_case_name() {
        for (action, name) in ACTIONS {
            let line = line_for(&entry(action, ArchiveOutcome::Ok));
            assert_eq!(line["action"], name);
        }
        for (outcome, name) in OUTCOMES {
            let line = line_for(&entry(ArchiveAction::Archive, outcome));
            assert_eq!(line["outcome"], name);
        }
        for (origin, name) in ORIGINS {
            let mut audit = entry(ArchiveAction::Archive, ArchiveOutcome::Ok);
            audit.origin = origin;
            assert_eq!(line_for(&audit)["origin"], name);
        }
    }

    #[test]
    fn the_summary_does_not_vary_with_the_message_or_quote_its_id() {
        let first = entry(ArchiveAction::Archive, ArchiveOutcome::Ok);
        let mut second = first.clone();
        second.message_id = Some("zzz-other-old".into());
        second.new_message_id = None;
        second.origin = ArchiveOrigin::Paired;

        let summary = summary_of(&first);

        assert_eq!(summary, summary_of(&second));
        assert!(!summary.contains("AAMkAGI2"), "{summary}");
    }

    #[test]
    fn the_summary_tells_actions_and_outcomes_apart_and_fits_the_feed() {
        let mut seen = BTreeSet::new();
        for (action, action_name) in ACTIONS {
            for (outcome, outcome_name) in OUTCOMES {
                let summary = summary_of(&entry(action, outcome));
                let chars = summary.chars().count();
                assert!(
                    (1..=120).contains(&chars),
                    "{action_name}/{outcome_name}: {summary:?}"
                );
                assert!(
                    seen.insert(summary.clone()),
                    "{action_name}/{outcome_name} repeats {summary:?}"
                );
            }
        }
    }

    #[test]
    fn over_long_message_ids_are_cut_to_the_limit_by_characters() {
        assert_eq!(MAX_ID_CHARS, 512);
        let mut audit = entry(ArchiveAction::Archive, ArchiveOutcome::Ok);
        audit.message_id = Some("é".repeat(MAX_ID_CHARS + 100));
        audit.new_message_id = Some("📨".repeat(MAX_ID_CHARS + 1));

        let line = line_for(&audit);

        assert_eq!(line["message_id"], "é".repeat(MAX_ID_CHARS));
        assert_eq!(line["new_message_id"], "📨".repeat(MAX_ID_CHARS));
    }

    #[test]
    fn a_message_id_at_the_limit_is_kept_whole() {
        let mut audit = entry(ArchiveAction::Archive, ArchiveOutcome::Ok);
        audit.message_id = Some("é".repeat(MAX_ID_CHARS));

        assert_eq!(line_for(&audit)["message_id"], "é".repeat(MAX_ID_CHARS));
    }

    #[test]
    fn control_characters_are_dropped_from_message_ids() {
        let mut audit = entry(ArchiveAction::Archive, ArchiveOutcome::Ok);
        audit.message_id = Some("ab\ncd\r\te\u{0}f".into());
        audit.new_message_id = Some("\u{1b}[31mgh\u{7f}i\u{85}".into());

        let line = line_for(&audit);

        assert_eq!(line["message_id"], "abcdef");
        assert_eq!(line["new_message_id"], "[31mghi");
    }

    #[test]
    fn the_log_is_created_readable_by_its_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let log = log_in(&dir);

        append(&log, &entry(ArchiveAction::Archive, ArchiveOutcome::Ok));

        let mode = std::fs::metadata(&log).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn missing_parent_directories_are_created() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("a").join("b").join("activity.jsonl");

        append(&log, &entry(ArchiveAction::Archive, ArchiveOutcome::Ok));

        assert_eq!(lines_of(&log).len(), 1);
    }

    #[test]
    fn an_unwritable_log_is_tolerated_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain-file");
        std::fs::write(&file, "untouched").unwrap();
        let audit = entry(ArchiveAction::Archive, ArchiveOutcome::Ok);

        // The path is a directory, then a path whose parent is a file.
        append(dir.path(), &audit);
        append(&file.join("activity.jsonl"), &audit);

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "untouched");
    }
}
