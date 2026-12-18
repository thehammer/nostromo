//! `nostromo.get_daemon_diagnostics` tool handler.
//!
//! Returns an on-demand latency snapshot for the daemon's MCP tool surface —
//! per-tool call counts and p50/p95/max wall-clock durations in milliseconds,
//! plus process identity and uptime. Backed entirely by
//! [`crate::mcp::tool_stats::ToolStats`]: in-memory, bounded, and reset on
//! daemon restart. Not a metrics pipeline.
//!
//! ```json
//! {
//!   "nostromo_version": "0.1.0",
//!   "pid": 41231,
//!   "started_at": "2026-08-17T09:12:03Z",
//!   "uptime_secs": 4821,
//!   "total_calls": 137,
//!   "distinct_tools": 6,
//!   "sample_window": 256,
//!   "keep_awake": {
//!     "enabled": true,
//!     "status": "holding",
//!     "reason": "holding",
//!     "power": "mains",
//!     "battery_percent": 82
//!   },
//!   "tools": [
//!     {
//!       "name": "nostromo.apply_layout",
//!       "calls": 12,
//!       "window": 12,
//!       "p50_ms": 8.4,
//!       "p95_ms": 210.7,
//!       "max_ms": 311.2,
//!       "last_ms": 9.1
//!     }
//!   ]
//! }
//! ```
//!
//! `env_access_watcher` is the tunnel watcher's effective mode and its source
//! (`{"mode": "observe", "source": "no_policy"}`; see
//! `docs/environment-access.md`).
//!
//! `perri_queue_review_rules` is the Perri queue's review-rules health fact:
//! enums and counts only (see `perri.get_state`'s `review_rules`).
//!
//! This tool's own row lags by one call: the snapshot is taken before its own
//! dispatch duration is recorded by the `tools::dispatch` timing wrapper.

use serde_json::{json, Value};

use crate::mcp::state::McpSharedState;

/// Handle `nostromo.get_daemon_diagnostics`.
pub fn handle(state: &McpSharedState) -> Value {
    let mut snapshot = state.tool_stats.snapshot_json();

    // snapshot_json() returns the `tools`/`total_calls`/etc. fields; splice in
    // process identity and the wall-clock start time.
    let obj = snapshot
        .as_object_mut()
        .expect("snapshot_json returns an object");
    obj.insert(
        "nostromo_version".to_string(),
        json!(env!("CARGO_PKG_VERSION")),
    );
    obj.insert("pid".to_string(), json!(std::process::id()));
    obj.insert(
        "daemon_build".to_string(),
        super::build_json::daemon_build(),
    );
    obj.insert("app_build".to_string(), super::build_json::app_build());
    obj.insert(
        "started_at".to_string(),
        json!(state.tool_stats.started_at_rfc3339()),
    );

    // Counts only: never an entry, title, path or prompt.
    if let Some(daemon) = &state.daemon {
        let (entries, removed_pending, degraded) = daemon
            .session_mgr
            .lock()
            .map(|m| m.conversation_counts())
            .unwrap_or((0, 0, false));
        obj.insert(
            "conversation_history".to_string(),
            json!({ "entries": entries, "removed_pending": removed_pending, "degraded": degraded }),
        );
    }

    // Keep-awake (macOS power assertion): closed facts only. Absent when the
    // daemon runs no service. `battery_percent` is omitted when there is none.
    if let Some(keep_awake) = &state.keep_awake {
        if let Ok(value) = serde_json::to_value(keep_awake.state()) {
            obj.insert("keep_awake".to_string(), value);
        }
    }

    // The tunnel watcher's effective mode and where it came from: closed
    // words only. Absent where this server runs outside the daemon.
    if let Some(status) = &state.env_watcher {
        if let Ok(value) = serde_json::to_value(status()) {
            obj.insert("env_access_watcher".to_string(), value);
        }
    }

    // Approval cards the satellite's forwarder withheld from a device: a
    // number only. Absent where there is no relay (a primary, or no daemon).
    if let Some(n) = state.device_hub.as_ref().and_then(|h| h.cards_withheld()) {
        obj.insert("device_approval_cards_withheld".to_string(), json!(n));
    }

    // The Perri queue's review-rules health: enums and counts only (no repo,
    // team or login), the same fact `perri.get_state` carries.
    let review_rules = state
        .perri_queue_rx
        .borrow()
        .as_ref()
        .map(|s| s.review_rules.clone())
        .unwrap_or_default();
    obj.insert("perri_queue_review_rules".to_string(), json!(review_rules));

    snapshot
}
