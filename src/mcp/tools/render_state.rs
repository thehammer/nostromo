//! `nostromo.get_render_state` tool handler (W1 — render-state-visibility).
//!
//! The daemon's [`PaneRegistry`](crate::ipc::pane_registry::PaneRegistry) only
//! ever knows the pane tree it was told to build — structure, never what any
//! window actually painted. `nostromo.show` and friends return success the
//! moment the daemon accepts and registers a call, not when anything is
//! actually on screen (see the 2026-09-04 live QA pass this wedge answers).
//!
//! This module closes that gap from the other side: the macOS client reports
//! what each of its windows actually materialised (`ClientMsg::RenderedShape`,
//! stored in `PaneRegistry::record_rendered_shape`), and [`compute`] diffs
//! that report against the daemon's own idea of "expected"
//! (`PaneRegistry::pane_ids`).
//!
//! [`compute`] is the single source of truth for this comparison — both the
//! standalone [`handle`] (`nostromo.get_render_state`) and the `render_state`
//! section `nostromo.get_view_state` adds to its response (D7) call it, so
//! there is exactly one place that can get "does a missing report count as
//! agreement" wrong.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::ipc::pane_registry::PaneRegistry;
use crate::mcp::{state::McpSharedState, tools::apply_layout::target_tag};

/// Handle `nostromo.get_render_state({ view_id? })`. `view_id` defaults to the
/// caller's own focus (resolved from `pty_id`), matching every other pane
/// tool's `target_tag` convention.
pub async fn handle(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    let Some(tag) = target_tag(args, pty_id) else {
        return json!({ "error": "unidentified_caller" });
    };
    compute(state, tag)
}

/// Compute the render-state response body for `tag`.
///
/// Returns `windows: []` and `agrees_everywhere: null` (never `true`) when no
/// window has ever reported for this tag — a missing report must never read
/// as agreement, or the tool would lie by omission exactly where it matters
/// most (a client that crashed, never connected, or hasn't caught up yet).
pub fn compute(state: &McpSharedState, tag: &str) -> Value {
    let Some(daemon) = &state.daemon else {
        return json!({
            "error": "not_supported",
            "detail": "nostromo.get_render_state requires the daemon-hosted MCP server",
        });
    };

    let now = chrono::Utc::now();
    let (expected, reports, interfaces) = {
        let reg = daemon.pane_registry.lock().unwrap();
        let expected = reg.pane_ids(tag);
        let reports: Vec<(String, Vec<String>, chrono::DateTime<chrono::Utc>)> = reg
            .rendered_shapes_for_tag(tag)
            .into_iter()
            .map(|(window_id, report)| (window_id, report.pane_ids.clone(), report.reported_at))
            .collect();
        let interfaces = interfaces_section(&reg, tag, now);
        (expected, reports, interfaces)
    };

    let windows: Vec<Value> = reports
        .into_iter()
        .map(|(window_id, rendered, reported_at)| {
            let diff = diff_shapes(&expected, &rendered);
            let age_ms = (now - reported_at).num_milliseconds().max(0);
            json!({
                "window_id": window_id,
                "rendered": rendered,
                "missing": diff.missing,
                "extra": diff.extra,
                "reported_at": reported_at.to_rfc3339(),
                "age_ms": age_ms,
                "agrees": diff.agrees,
            })
        })
        .collect();

    let agrees_everywhere = if windows.is_empty() {
        Value::Null
    } else {
        Value::Bool(windows.iter().all(|w| w["agrees"] == Value::Bool(true)))
    };

    json!({
        "tag": tag,
        "expected": expected,
        "windows": windows,
        "windows_reporting": windows.len(),
        "agrees_everywhere": agrees_everywhere,
        "interfaces": interfaces,
        "interfaces_note": INTERFACES_NOTE,
    })
}

const INTERFACES_NOTE: &str = "A renderer not listed, or listed as no_report, has not said it drew this pane: treat it as unknown, never as drawn.";

/// Per pane of `tag` holding a kept described interface: its current version
/// and, for every renderer known for the tag, whether it drew it. A renderer is
/// known from a rendered-shape report or from an interface report on any pane of
/// the tag; one with no report for a pane is `no_report`, never `drawn`. `[]`
/// when the focus holds no described interface.
pub fn interfaces_section(
    reg: &PaneRegistry,
    tag: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    let panes = reg.described_interface_versions(tag);
    if panes.is_empty() {
        return json!([]);
    }
    let reports = reg.interface_reports_for_tag(tag);
    let mut known: BTreeSet<String> = reg
        .rendered_shapes_for_tag(tag)
        .into_iter()
        .map(|(window_id, _)| window_id)
        .collect();
    known.extend(reports.iter().map(|r| r.renderer.clone()));

    let entries: Vec<Value> = panes
        .into_iter()
        .map(|(pane_id, version)| {
            let renderers: Vec<Value> = known
                .iter()
                .map(|renderer| {
                    match reports
                        .iter()
                        .find(|r| r.pane_id == pane_id && &r.renderer == renderer)
                    {
                        None => json!({ "renderer": renderer, "state": "no_report" }),
                        Some(r) => {
                            let state = if r.version < version {
                                "behind"
                            } else if r.errors > 0 {
                                "drawn_with_errors"
                            } else {
                                "drawn"
                            };
                            json!({
                                "renderer": renderer,
                                "state": state,
                                "drawn_version": r.version,
                                "errors": r.errors,
                                "age_ms": (now - r.reported_at).num_milliseconds().max(0),
                            })
                        }
                    }
                })
                .collect();
            json!({ "pane_id": pane_id, "version": version, "renderers": renderers })
        })
        .collect();
    Value::Array(entries)
}

/// The expected/rendered comparison for one window: which expected pane ids
/// never showed up (`missing`), which rendered pane ids weren't expected
/// (`extra`), and whether the two sets are identical (`agrees`). Hudson's
/// [`hudson_core::observe::compare`]: a pure set-diff, order in the inputs
/// irrelevant, output lists sorted for a deterministic wire shape.
fn diff_shapes(expected: &[String], rendered: &[String]) -> hudson_core::observe::ShapeDiff {
    hudson_core::observe::compare(expected, rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── diff_shapes: pure function, table-driven ──────────────────────────────

    #[test]
    fn diff_shapes_equal_sets_agree_with_no_missing_or_extra() {
        let expected = vec!["repl".to_string(), "queue".to_string()];
        let rendered = vec!["queue".to_string(), "repl".to_string()];
        let diff = diff_shapes(&expected, &rendered);
        assert!(diff.agrees);
        assert!(diff.missing.is_empty());
        assert!(diff.extra.is_empty());
    }

    #[test]
    fn diff_shapes_rendered_missing_a_subset() {
        let expected = vec![
            "repl".to_string(),
            "detail.0".to_string(),
            "detail.1".to_string(),
        ];
        let rendered = vec!["repl".to_string()];
        let diff = diff_shapes(&expected, &rendered);
        assert!(!diff.agrees);
        assert_eq!(diff.missing, vec!["detail.0", "detail.1"]);
        assert!(diff.extra.is_empty());
    }

    #[test]
    fn diff_shapes_rendered_has_an_extra_pane() {
        let expected = vec!["repl".to_string()];
        let rendered = vec!["repl".to_string(), "stale_pane".to_string()];
        let diff = diff_shapes(&expected, &rendered);
        assert!(!diff.agrees);
        assert!(diff.missing.is_empty());
        assert_eq!(diff.extra, vec!["stale_pane"]);
    }

    #[test]
    fn diff_shapes_both_missing_and_extra() {
        let expected = vec!["repl".to_string(), "queue".to_string()];
        let rendered = vec!["repl".to_string(), "stale_pane".to_string()];
        let diff = diff_shapes(&expected, &rendered);
        assert!(!diff.agrees);
        assert_eq!(diff.missing, vec!["queue"]);
        assert_eq!(diff.extra, vec!["stale_pane"]);
    }

    #[test]
    fn diff_shapes_empty_rendered_reports_everything_expected_as_missing() {
        let expected = vec!["repl".to_string(), "queue".to_string()];
        let rendered: Vec<String> = vec![];
        let diff = diff_shapes(&expected, &rendered);
        assert!(!diff.agrees);
        assert_eq!(diff.missing, vec!["queue", "repl"]);
        assert!(diff.extra.is_empty());
    }

    #[test]
    fn diff_shapes_empty_expected_reports_everything_rendered_as_extra() {
        let expected: Vec<String> = vec![];
        let rendered = vec!["repl".to_string()];
        let diff = diff_shapes(&expected, &rendered);
        assert!(!diff.agrees);
        assert!(diff.missing.is_empty());
        assert_eq!(diff.extra, vec!["repl"]);
    }

    #[test]
    fn diff_shapes_both_empty_agree() {
        let expected: Vec<String> = vec![];
        let rendered: Vec<String> = vec![];
        let diff = diff_shapes(&expected, &rendered);
        assert!(diff.agrees);
        assert!(diff.missing.is_empty());
        assert!(diff.extra.is_empty());
    }

    // ── interfaces: what each renderer says it drew ──────────────────────────

    fn registry_with_interface() -> (PaneRegistry, u64) {
        use crate::ipc::protocol::PaneAuthor;
        let mut reg = PaneRegistry::in_memory();
        reg.init_focus("cody-1");
        reg.create_pane(
            "cody-1",
            "notes",
            crate::ipc::pane_registry::SplitPosition::Right,
            "repl",
        )
        .unwrap();
        let by = PaneAuthor {
            tag: "cody-1".into(),
            local_only: false,
        };
        reg.store_agent_snapshot("cody-1", "notes", json!({"a": 1}), &by)
            .unwrap();
        let v = reg.agent_content_for("cody-1", "notes").unwrap().version;
        (reg, v)
    }

    fn report_as_app(reg: &mut PaneRegistry, window: &str, version: u64, errors: u32) {
        use crate::ipc::drawn_reports::{Drawn, Renderer, RendererKind};
        let who = Renderer {
            kind: RendererKind::OperatorApp,
            conn_key: "op",
        };
        let d = Drawn {
            tag: "cody-1",
            pane_id: "notes",
            window_id: window,
            version,
            errors,
        };
        reg.record_interface_drawn(
            &who,
            &d,
            &crate::ipc::peer::SensitiveTags::default(),
            std::time::Instant::now(),
        )
        .unwrap();
    }

    fn states(section: &Value) -> Vec<(String, String)> {
        section[0]["renderers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["renderer"].as_str().unwrap().into(),
                    r["state"].as_str().unwrap().into(),
                )
            })
            .collect()
    }

    #[test]
    fn interfaces_report_drawn_with_errors_behind_and_no_report() {
        let (mut reg, v) = registry_with_interface();
        // Known renderers: "0" and "2" reported a shape; "3" reported a draw.
        let now = chrono::Utc::now();
        reg.record_rendered_shape("c", "0", "cody-1", vec!["notes".into()], now);
        reg.record_rendered_shape("c", "1", "cody-1", vec!["notes".into()], now);
        reg.record_rendered_shape("c", "2", "cody-1", vec!["notes".into()], now);
        reg.record_rendered_shape("c", "4", "cody-1", vec!["notes".into()], now);
        report_as_app(&mut reg, "0", v, 0);
        report_as_app(&mut reg, "2", v, 2);
        // A window behind the daemon: needs an older version than the current one.
        report_as_app(&mut reg, "3", v.saturating_sub(1), 0);
        let section = interfaces_section(&reg, "cody-1", now);
        assert_eq!(section[0]["pane_id"], "notes");
        assert_eq!(section[0]["version"], v);
        let got = states(&section);
        let state_of = |r: &str| got.iter().find(|(n, _)| n == r).unwrap().1.clone();
        assert_eq!(state_of("0"), "drawn");
        assert_eq!(state_of("1"), "no_report");
        assert_eq!(state_of("2"), "drawn_with_errors");
        assert_eq!(state_of("4"), "no_report");
        // Version 0 is never the current one, so "3" is behind.
        assert_eq!(state_of("3"), "behind");
        let zero = &section[0]["renderers"][0];
        assert_eq!(zero["drawn_version"], v);
        assert_eq!(zero["errors"], 0);
        assert!(zero["age_ms"].as_i64().unwrap() >= 0);
    }

    #[test]
    fn a_renderer_with_no_report_is_never_drawn() {
        let (mut reg, _v) = registry_with_interface();
        let now = chrono::Utc::now();
        reg.record_rendered_shape("c", "0", "cody-1", vec!["notes".into()], now);
        let section = interfaces_section(&reg, "cody-1", now);
        assert_eq!(
            states(&section),
            vec![("0".to_string(), "no_report".to_string())]
        );
        assert!(section[0]["renderers"][0].get("drawn_version").is_none());
    }

    #[test]
    fn a_focus_holding_no_interface_has_an_empty_section() {
        let mut reg = PaneRegistry::in_memory();
        reg.init_focus("cody-1");
        assert_eq!(
            interfaces_section(&reg, "cody-1", chrono::Utc::now()),
            json!([])
        );
        assert_eq!(
            interfaces_section(&reg, "nobody", chrono::Utc::now()),
            json!([])
        );
    }

    // ── compute: the D3 lying-by-omission guard ───────────────────────────────

    #[test]
    fn compute_with_no_windows_reporting_is_null_not_true() {
        let state = McpSharedState::for_test();
        // `state.daemon` is `None` in `for_test`, so this exercises the
        // `not_supported` branch — the daemon-backed case (windows: []
        // when a tag has no reports) is covered by the integration test in
        // `tests/mcp_render_state.rs`, which can construct a real
        // `DaemonMcpBackend`.
        let result = compute(&state, "perri");
        assert_eq!(result["error"], "not_supported");
    }
}
