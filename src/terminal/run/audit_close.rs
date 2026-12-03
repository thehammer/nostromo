//! Closing the audit's books on runs a crash left open.
//!
//! A `run_started` line is followed by a `run_finished` one when the run ends.
//! A daemon that dies (a crash, a kill) between the two leaves the audit
//! showing a run as still going. At start the next daemon appends a
//! `run_finished` with the outcome `daemon_restarted` for each such line, so
//! the trail never shows a run as going once the daemon that started it is
//! gone. Counts are zero: nothing is known of what the run did. Only ids and
//! the opaque tag are read from the old lines; no script, directory or output
//! is ever in them.

use std::collections::BTreeMap;
use std::fs;

use serde_json::Value;
use tracing::warn;

use crate::terminal::audit::{AuditEvent, AuditLog, RunAuditOutcome};

/// Append `run_finished {outcome: daemon_restarted}` for every `run_started`
/// in the newest rotated and the live audit file that has no `run_finished`.
/// Returns how many were closed. Call once, at daemon start, before any run
/// can start.
pub fn close_unfinished_runs(audit: &AuditLog) -> usize {
    let mut open: BTreeMap<String, String> = BTreeMap::new();
    for file in audit.recent_files() {
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            if !line.contains("\"event\":\"run_") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let (Some(event), Some(id)) = (
                v.get("event").and_then(Value::as_str),
                v.get("run_id").and_then(Value::as_str),
            ) else {
                continue;
            };
            match event {
                "run_started" => {
                    let tag = v
                        .get("tag")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    open.insert(id.to_owned(), tag);
                }
                "run_finished" => {
                    open.remove(id);
                }
                _ => {}
            }
        }
    }
    let mut closed = 0;
    for (run_id, tag) in open {
        let line = AuditEvent::RunFinished {
            run_id,
            tag,
            outcome: RunAuditOutcome::DaemonRestarted,
            exit_code: None,
            duration_ms: 0,
            output_bytes: 0,
            output_lines: 0,
        };
        match audit.append(&line) {
            Ok(()) => closed += 1,
            Err(e) => warn!("could not close an unfinished run in the audit: {e}"),
        }
    }
    closed
}
