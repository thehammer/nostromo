//! Integration tests for `nostromo.get_daemon_diagnostics` and the
//! dispatch-timing wrapper in `tools::dispatch`.
//!
//! Tests call through `tools::dispatch` (the public dispatch entry point,
//! same as the MCP server uses) rather than the tool handler directly, since
//! the behaviour under test — every successful dispatch gets timed exactly
//! once, unknown tools create no stats entry — lives in the wrapper, not in
//! `daemon_diagnostics::handle` itself.

use nostromo::mcp::{state::McpSharedState, tools};
use serde_json::Value;

/// Build a minimal `McpSharedState` for dispatch tests.
fn test_state() -> McpSharedState {
    McpSharedState::for_test()
}

/// Dispatch a tool call and return the decoded JSON body (unwraps the
/// `{"type":"text","text":"<json>"}` content wrapper `dispatch` produces).
async fn dispatch_json(name: &str, state: &McpSharedState) -> Value {
    match tools::dispatch(name, None, state, None).await {
        tools::ToolResult::Ok(content) => {
            let text = content[0]["text"].as_str().expect("text content");
            serde_json::from_str(text).expect("valid JSON body")
        }
        tools::ToolResult::UnknownTool(n) => panic!("unexpected UnknownTool({n})"),
        tools::ToolResult::Forbidden(n) => panic!("unexpected Forbidden({n})"),
        tools::ToolResult::TerminalForbidden { name, .. } => {
            panic!("unexpected TerminalForbidden({name})")
        }
    }
}

#[tokio::test]
async fn diagnostics_reports_calls_for_dispatched_tools() {
    let state = test_state();

    dispatch_json("nostromo.list_views", &state).await;
    dispatch_json("nostromo.list_views", &state).await;

    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    let tools_arr = diag["tools"].as_array().expect("tools array");
    let row = tools_arr
        .iter()
        .find(|r| r["name"] == "nostromo.list_views")
        .expect("nostromo.list_views row present");
    assert_eq!(row["calls"], 2);
}

#[tokio::test]
async fn unknown_tool_creates_no_stats_entry() {
    let state = test_state();

    let result = tools::dispatch("completely.unknown.tool", None, &state, None).await;
    match result {
        tools::ToolResult::UnknownTool(name) => assert_eq!(name, "completely.unknown.tool"),
        tools::ToolResult::Ok(_) => panic!("expected UnknownTool"),
        tools::ToolResult::Forbidden(_) => panic!("expected UnknownTool, got Forbidden"),
        tools::ToolResult::TerminalForbidden { .. } => {
            panic!("expected UnknownTool, got TerminalForbidden")
        }
    }

    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert!(
        diag["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["name"] != "completely.unknown.tool"),
        "unknown tool must not create a stats row"
    );
    // distinct_tools reflects only nostromo.get_daemon_diagnostics's own
    // (pre-recording) snapshot state — the unknown tool must not have bumped it.
    assert_eq!(diag["distinct_tools"], 0);
}

#[tokio::test]
async fn descriptor_is_registered_and_dispatchable() {
    let descriptors = tools::tool_descriptors();
    assert!(
        descriptors
            .iter()
            .any(|d| d["name"] == "nostromo.get_daemon_diagnostics"),
        "nostromo.get_daemon_diagnostics must be listed in tool_descriptors()"
    );

    let state = test_state();
    match tools::dispatch("nostromo.get_daemon_diagnostics", None, &state, None).await {
        tools::ToolResult::Ok(_) => {}
        tools::ToolResult::UnknownTool(_)
        | tools::ToolResult::Forbidden(_)
        | tools::ToolResult::TerminalForbidden { .. } => {
            panic!("nostromo.get_daemon_diagnostics must be dispatchable")
        }
    }
}

#[tokio::test]
async fn diagnostics_reports_uptime_and_sample_window() {
    let state = test_state();
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;

    assert!(diag["uptime_secs"].as_u64().is_some());
    assert_eq!(diag["sample_window"], 256);
}

#[tokio::test]
async fn diagnostics_omits_keep_awake_without_a_service_and_reports_it_with_one() {
    use nostromo::data::keep_awake::decide::{Lid, Power};
    use nostromo::data::keep_awake::platform::{FakePower, PowerFacts};

    let mut state = test_state();
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert!(diag.get("keep_awake").is_none(), "{diag}");

    let (btx, _rx) = tokio::sync::broadcast::channel(4);
    state.keep_awake = Some(nostromo::data::keep_awake::spawn(
        nostromo::data::keep_awake::Deps {
            platform: Box::new(FakePower::new(PowerFacts {
                lid: Lid::Open,
                external_displays: Some(0),
                power: Power::Battery,
                battery_percent: Some(72),
            })),
            enabled: true,
            config_path: std::path::PathBuf::new(),
            paired: Box::new(|| true),
            broadcast_tx: btx,
            epoch_rx: None,
            timing: Default::default(),
        },
    ));
    // The first evaluation runs on the platform thread, after `spawn` returns.
    for _ in 0..200 {
        let k = state.keep_awake.as_ref().unwrap().state();
        if k.reason != nostromo::data::keep_awake::wire::Reason::FactsUnavailable {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert_eq!(
        diag["keep_awake"],
        serde_json::json!({
            "enabled": true, "status": "holding", "reason": "holding",
            "power": "battery", "battery_percent": 72
        })
    );
}

#[tokio::test]
async fn diagnostics_reports_the_withheld_card_count_as_a_number_only_where_there_is_a_relay() {
    use nostromo::ipc::device_hub::HubCell;
    use nostromo::ipc::devices::SatelliteAdmin;
    use nostromo::ipc::uplink::UplinkRelay;

    let mut state = test_state();
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert!(
        diag.get("device_approval_cards_withheld").is_none(),
        "{diag}"
    );

    // A primary's slot has no relay: nothing to report.
    let slot = std::sync::Arc::new(HubCell::default());
    state.device_hub = Some(std::sync::Arc::clone(&slot));
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert!(
        diag.get("device_approval_cards_withheld").is_none(),
        "{diag}"
    );

    // A satellite's relay: a bare number.
    let _ = slot.set_relay(UplinkRelay::new(SatelliteAdmin::Full));
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert_eq!(diag["device_approval_cards_withheld"], serde_json::json!(0));
}

#[tokio::test]
async fn diagnostics_reports_what_the_tunnel_watcher_does_only_where_there_is_a_watcher() {
    use nostromo::env_access::policy::WatcherMode;
    use nostromo::env_access::watcher::watcher_status;
    use std::sync::{Arc, Mutex};

    let mut state = test_state();
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert!(diag.get("env_access_watcher").is_none(), "{diag}");

    // No policy loaded: the watcher only observes, and says so.
    let policy: Arc<Mutex<Option<WatcherMode>>> = Arc::default();
    state.env_watcher = Some(Arc::new({
        let policy = Arc::clone(&policy);
        move || serde_json::to_value(watcher_status(*policy.lock().unwrap())).unwrap()
    }));
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert_eq!(
        diag["env_access_watcher"],
        serde_json::json!({"mode": "observe", "source": "no_policy"})
    );

    // Read afresh on every call.
    *policy.lock().unwrap() = Some(WatcherMode::Enforce);
    let diag = dispatch_json("nostromo.get_daemon_diagnostics", &state).await;
    assert_eq!(
        diag["env_access_watcher"],
        serde_json::json!({"mode": "enforce", "source": "policy"})
    );
}
