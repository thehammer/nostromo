//! `nostromo.get_self` tool handler.
//!
//! Returns identity information about the Nostromo PTY session that is calling
//! the tool.  The caller is identified via the `pty_id` extracted from the
//! per-connection `Hello` frame (see `src/mcp/server.rs`).

use serde_json::{json, Value};

use crate::ipc::pane_registry::REPL_PANE_ID;
use crate::mcp::state::McpSharedState;

/// JSON response for a successfully identified caller.
///
/// Daemon-hosted path:
/// ```json
/// {
///   "view_id": "perri",
///   "view_title": "Perri",
///   "agent_name": "perri",
///   "pty_id": "perri",
///   "session_id": "perri",
///   "pane_ids": ["queue", "diff", "repl"],
///   "layout_applied": true,
///   "nostromo_version": "0.1.0"
/// }
/// ```
/// The `mcp_bridge_*` fields report this caller's bridge connections (live
/// count, and reconnects since the daemon started) for debugging a session
/// whose `mcp__nostromo__*` tools went away.
///
/// Before any layout has been assembled for the tag, `pane_ids` collapses to
/// `["repl"]` and `layout_applied` is `false` — that combination signals "no
/// layout yet", not "the pane/tool is unavailable".
pub async fn handle(state: &McpSharedState, pty_id: Option<&str>) -> Value {
    let Some(pty_id) = pty_id else {
        return json!({ "error": "unidentified_caller", "reason": "no pty_id in Hello frame" });
    };

    // ── daemon-hosted path ──────────────────────────────────────────────────
    // In the daemon, the Hello `pty_id` *is* the focus tag. Identity comes from
    // the session/focus registry and live pane membership from the pane registry
    // (always at least `["repl"]`).
    if let Some(daemon) = &state.daemon {
        let tag = pty_id;
        let (pane_ids, layout_applied) = {
            let reg = daemon.pane_registry.lock().unwrap();
            let ids = reg.pane_ids(tag);
            if ids.is_empty() {
                (vec![REPL_PANE_ID.to_string()], false)
            } else {
                let applied = ids.iter().any(|id| id != REPL_PANE_ID);
                (ids, applied)
            }
        };
        let (view_title, agent_name) = {
            let mgr = daemon.session_mgr.lock().unwrap();
            mgr.focus_registry()
                .into_iter()
                .find(|f| f.tag == tag)
                .map(|f| (f.display_name, Some(f.agent_name)))
                .unwrap_or_else(|| (tag.to_string(), None))
        };
        // W7 — D12. "Which PR am I reviewing?" is now a fact about *this*
        // focus, so it belongs in the tool whose whole job is telling an agent
        // about itself — and an agent that can read it without a second call
        // has no reason to assume the last PR it heard about is still its own.
        //
        // Always present, `null` when this focus has no PR under review. An
        // absent key and a null key are different on the wire, and only one of
        // them is answerable.
        let pr_under_review = match state.pr_for(Some(tag)) {
            Some(snap) => match snap.pr_number {
                // A snapshot mid-fetch can carry a repo with no number yet;
                // half a PR identity is not one to report.
                Some(number) => json!({ "repo": snap.repo, "number": number }),
                None => Value::Null,
            },
            None => Value::Null,
        };
        return json!({
            "view_id": tag,
            "view_title": view_title,
            "agent_name": agent_name,
            "pty_id": tag,
            "session_id": tag,
            "pane_ids": pane_ids,
            "layout_applied": layout_applied,
            "pr_under_review": pr_under_review,
            "mcp_bridge_connected": state.bridges.live(tag) > 0,
            "mcp_bridge_connections": state.bridges.live(tag),
            "mcp_bridge_reconnects": state.bridges.reconnects(tag),
            "nostromo_version": env!("CARGO_PKG_VERSION"),
            "daemon_build": crate::mcp::tools::build_json::daemon_build(),
            "app_build": crate::mcp::tools::build_json::app_build(),
        });
    }

    let ptys = state.ptys.read().await;
    let Some(identity) = ptys.get(pty_id) else {
        return json!({
            "error": "unidentified_caller",
            "reason": "pty_id not found in registry"
        });
    };

    let view_id = identity.view_id;
    let session_id = identity.session_id.clone();
    drop(ptys);

    // Look up the matching ViewMeta.
    let views = state.views_meta.read().await;
    let (view_title, pane_ids): (String, Vec<&'static str>) = views
        .iter()
        .find(|v| v.id == view_id)
        .map(|v| (v.title.clone(), v.pane_ids.clone()))
        .unwrap_or_else(|| (view_id.to_string(), vec![]));
    drop(views);

    // No `pr_under_review` outside the daemon: it has no focus registry, so it
    // has no focus to answer for. Degrading by omission is what `create_focus`
    // and `show` already do here.
    json!({
        "view_id": view_id,
        "view_title": view_title,
        "pty_id": pty_id,
        "session_id": session_id,
        "pane_ids": pane_ids,
        "mcp_bridge_connected": state.bridges.live(pty_id) > 0,
        "mcp_bridge_connections": state.bridges.live(pty_id),
        "mcp_bridge_reconnects": state.bridges.reconnects(pty_id),
        "nostromo_version": env!("CARGO_PKG_VERSION"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::state::{PtyIdentity, ViewMeta};

    async fn make_state() -> McpSharedState {
        let state = McpSharedState::for_test();

        // Register one view.
        state.views_meta.write().await.push(ViewMeta {
            id: "perri",
            title: "Perri".to_string(),
            pane_ids: vec!["pr_queue", "diff", "repl"],
        });

        // Register one PTY.
        state
            .register_pty(
                "test-pty-id".to_string(),
                PtyIdentity {
                    view_id: "perri",
                    session_id: "test-session-id".to_string(),
                    spawned_at: std::time::SystemTime::now(),
                },
            )
            .await;

        state
    }

    #[tokio::test]
    async fn returns_self_info_for_known_pty() {
        let state = make_state().await;
        let result = handle(&state, Some("test-pty-id")).await;

        assert_eq!(result["view_id"], "perri");
        assert_eq!(result["view_title"], "Perri");
        assert_eq!(result["pty_id"], "test-pty-id");
        assert_eq!(result["session_id"], "test-session-id");
        assert!(result["pane_ids"].is_array());
        let pane_ids: Vec<&str> = result["pane_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(pane_ids, vec!["pr_queue", "diff", "repl"]);
    }

    // ── W7 — D12: an agent can read its own PR under review ──────────────────

    fn daemon_state(tmp: &tempfile::TempDir) -> McpSharedState {
        use crate::ipc::{pane_registry::PaneRegistry, SessionManager};
        use crate::mcp::state::{DaemonMcpBackend, PerriDaemonState};
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, Mutex};
        use tokio::sync::broadcast;

        let (broadcast_tx, _rx) = broadcast::channel(64);
        McpSharedState::for_daemon(DaemonMcpBackend {
            pane_registry: Arc::new(Mutex::new(PaneRegistry::with_store_path(
                tmp.path().join("panes.json"),
            ))),
            session_mgr: Arc::new(Mutex::new(SessionManager::with_store_path(
                tmp.path().join("sessions.json"),
            ))),
            broadcast_tx,
            perri: PerriDaemonState {
                state_dir: Some(tmp.path().join("perri-state")),
                pr_refresh_tx: None,
                queue_refresh_tx: None,
                selected_index: Arc::new(AtomicUsize::new(0)),
                settle_timeout: std::time::Duration::from_millis(50),
            },
            decisions: Arc::new(Mutex::new(
                crate::ipc::decisions::DecisionRegistry::default(),
            )),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: crate::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        })
    }

    fn snapshot(repo: &str, number: u64) -> crate::data::perri_pr::PrSnapshot {
        crate::data::perri_pr::PrSnapshot {
            pr_number: Some(number),
            repo: repo.to_string(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn get_self_reports_this_focus_s_pr_under_review() {
        let tmp = tempfile::tempdir().unwrap();
        let state = daemon_state(&tmp);
        state.set_pr_for("perri", snapshot("Carefeed/admin-portal", 4526));

        let result = handle(&state, Some("perri")).await;

        assert_eq!(result["pr_under_review"]["repo"], "Carefeed/admin-portal");
        assert_eq!(result["pr_under_review"]["number"], 4526);
    }

    /// The key is always present. An absent key and a null key are different
    /// on the wire, and an agent can only act on one of them.
    #[tokio::test]
    async fn get_self_reports_a_present_null_when_this_focus_has_no_pr() {
        let tmp = tempfile::tempdir().unwrap();
        let state = daemon_state(&tmp);

        let result = handle(&state, Some("perri")).await;

        assert!(
            result.get("pr_under_review").is_some(),
            "pr_under_review must be present even when there is no PR"
        );
        assert!(result["pr_under_review"].is_null());
    }

    /// The whole point of the wedge: what `get_self` reports is *this* focus's
    /// PR, never whichever focus picked one up most recently.
    #[tokio::test]
    async fn get_self_never_reports_another_focus_s_pr() {
        let tmp = tempfile::tempdir().unwrap();
        let state = daemon_state(&tmp);
        state.set_pr_for("perri", snapshot("Carefeed/admin-portal", 4526));
        state.set_pr_for("cody", snapshot("Carefeed/operations", 42));

        let perri = handle(&state, Some("perri")).await;
        let cody = handle(&state, Some("cody")).await;
        let bystander = handle(&state, Some("fred")).await;

        assert_eq!(perri["pr_under_review"]["number"], 4526);
        assert_eq!(cody["pr_under_review"]["number"], 42);
        assert!(
            bystander["pr_under_review"].is_null(),
            "a focus with no PR must report none, not the busiest focus's"
        );
    }

    #[tokio::test]
    async fn returns_error_for_unknown_pty() {
        let state = make_state().await;
        let result = handle(&state, Some("unknown-pty-id")).await;
        assert_eq!(result["error"], "unidentified_caller");
    }

    #[tokio::test]
    async fn returns_error_when_no_pty_id() {
        let state = make_state().await;
        let result = handle(&state, None).await;
        assert_eq!(result["error"], "unidentified_caller");
    }

    // ── daemon-hosted `layout_applied` ──────────────────────────────────────
    //
    // The daemon-hosted path collapses "no layout applied yet" and "the
    // layout genuinely has only a repl pane" into the same `pane_ids: ["repl"]`
    // shape, leaving the caller unable to tell the two apart. `layout_applied`
    // must disambiguate: false when the tag has no pane-registry entry (or
    // only the implicit repl) because no layout was ever applied, true once a
    // real (multi-pane) layout has been applied for that tag.

    /// Build a daemon-hosted `McpSharedState` backed by a real `PaneRegistry`
    /// and `SessionManager`, mirroring `apply_layout::tests::make_state`.
    fn make_daemon_state() -> McpSharedState {
        use crate::ipc::pane_registry::PaneRegistry;
        use crate::ipc::SessionManager;
        use crate::mcp::DaemonMcpBackend;
        use std::sync::{Arc, Mutex};
        use tokio::sync::broadcast;

        let tmp = tempfile::TempDir::new().unwrap();
        let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
            tmp.path().join("panes.json"),
        )));
        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            tmp.path().join("sessions.json"),
        )));
        // Leak the tempdir so it outlives the test.
        std::mem::forget(tmp);
        let (broadcast_tx, _rx) = broadcast::channel(64);
        let backend = DaemonMcpBackend {
            pane_registry,
            session_mgr,
            broadcast_tx,
            perri: crate::mcp::PerriDaemonState::default(),
            decisions: Arc::new(Mutex::new(
                crate::ipc::decisions::DecisionRegistry::default(),
            )),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: crate::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        };
        McpSharedState::for_daemon(backend)
    }

    #[tokio::test]
    async fn layout_applied_is_false_before_a_layout_is_applied_and_true_after() {
        let state = make_daemon_state();

        // Fresh tag: never registered/initialised in the PaneRegistry, so no
        // layout has ever been applied for it. The caller must be told that,
        // not shown a bare `["repl"]` that looks indistinguishable from a
        // deliberate repl-only layout.
        let before = handle(&state, Some("perri")).await;
        assert_eq!(before["layout_applied"], false);

        // Apply the compiled-in multi-pane "perri-standard" layout for the
        // same tag.
        let apply_result = crate::mcp::tools::apply_layout::apply_layout(
            &state,
            &json!({ "name": "perri-standard" }),
            Some("perri"),
        )
        .await;
        assert_eq!(apply_result["ok"], true);

        let after = handle(&state, Some("perri")).await;
        assert_eq!(after["layout_applied"], true);
    }
}
