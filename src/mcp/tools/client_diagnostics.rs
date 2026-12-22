//! `nostromo.get_client_diagnostics`: the numbers-only performance snapshots a
//! paired iPhone or iPad sent to this Mac (`docs/client-diagnostics.md`).
//!
//! Read-only and not focus-scoped. The value is built by
//! [`crate::ipc::client_diag::report_json`], the same one the CLI prints with
//! `--json`. It never includes the device's operator-chosen name.

use std::time::Instant;

use serde_json::{json, Value};

use crate::ipc::client_diag::{is_active, no_hub_json, report_json};
use crate::mcp::state::McpSharedState;

pub const TOOL_NAME: &str = "nostromo.get_client_diagnostics";

pub fn descriptor() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Answers \"is the slowness the app or the phone?\" for a paired iPhone or iPad: the performance snapshots the device sent to this Mac (Settings > Performance). Numbers and closed values only (counts, durations, thermal state, build identifiers): no text, no names, never the device's own name. Held in memory on the primary for up to an hour (newest 12 per device); a daemon restart empties it. A revoked or unpaired device is never listed. Returns { devices: [{ device_id, kind, model, app, os, latest: { age_s, reason, snapshot }, verdicts, history? }], note }. Check `latest.age_s` (seconds since the Mac received it) before trusting a verdict; to get a fresh one ask the operator to tap Settings > Performance > Send snapshot now. Verdicts: composer is `insufficient` with fewer than 10 keystrokes (such a snapshot says nothing about typing), else by keystroke-to-frame p95: `ok` at 50 ms or less, `sluggish` up to 120 ms, `slow` above. main_thread, from 100 ms hangs per foreground minute: `ok` at 0, `hitching` below 3, `hanging` at 3 or more or when 250 ms hangs reach 1 a minute. phone_constrained is true when thermal is serious or critical, Low Power Mode is on, or available memory is under 200 MB. `likely` is the first match of: inconclusive, app_rerender (composer sluggish or slow, and chat or transcript rows re-render, at least as fast as the keystrokes), phone_constrained, app_main_thread, app_unexplained, healthy. On a daemon with no device hub (a satellite) devices is [] and the note says diagnostics are kept on the primary.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "device": { "type": "string", "description": "Only this device id; omit for every device that has reported" },
                "history": { "type": "boolean", "description": "Also return up to 12 older snapshots per device, newest first, as { age_s, composer_p95_ms, hangs_100ms, thermal }. Default false" }
            },
            "required": []
        }
    })
}

/// `args` is `{ device?: string, history?: bool }`.
pub fn handle(state: &McpSharedState, args: &Value) -> Value {
    let device = args.get("device").and_then(Value::as_str);
    let history = args
        .get("history")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let slot = state.device_hub.as_ref();
    let Some(hub) = slot.and_then(|s| s.get()) else {
        return no_hub_json();
    };
    let store = state
        .client_diag
        .clone()
        .or_else(|| slot.map(|s| std::sync::Arc::clone(s.client_diag())));
    let Some(store) = store else {
        return no_hub_json();
    };
    let registry = hub.registry();
    report_json(
        &store,
        &|id| registry.kind_of(id),
        &|id| is_active(registry, id),
        device,
        history,
        Instant::now(),
    )
}
