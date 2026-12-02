//! MCP tool handlers for agent-authored pane assembly (daemon-hosted).
//!
//! - `nostromo.create_pane({ pane_id, position, relative_to, view_id? })` —
//!   split a named leaf, inserting a new pane.
//! - `nostromo.reset_panes({ view_id? })` — collapse the focus to a single REPL.
//!
//! Both operate against the daemon's [`PaneRegistry`] and broadcast a fresh
//! `ServerMsg::FocusLayout` so every connected client re-renders. They are only
//! meaningful in daemon-hosted mode; called against a server that isn't daemon-hosted they
//! return the stable `not_supported` error.

use serde_json::{json, Value};

use crate::ipc::pane_registry::parse_split_position;
use crate::ipc::protocol::ServerMsg;
use crate::mcp::state::McpSharedState;

// The focus-addressing rule lives in exactly one place — see
// `apply_layout::target_tag`. This module kept a byte-identical copy until W7,
// which made that rule decide *which PR a request resolves against*; two
// copies of a rule that load-bearing is a drift waiting to happen.
use crate::mcp::tools::apply_layout::target_tag;
use crate::mcp::tools::{pane_scope, terminal};

/// Handle `nostromo.create_pane`.
pub async fn create_pane(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    let Some(daemon) = &state.daemon else {
        return json!({ "error": "not_supported", "detail": "create_pane requires the daemon-hosted MCP server" });
    };

    let pane_id = match args.get("pane_id").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s,
        _ => return json!({ "error": "invalid_args", "detail": "missing pane_id" }),
    };
    let position = match args.get("position").and_then(|v| v.as_str()) {
        Some(s) => match parse_split_position(s) {
            Ok(p) => p,
            Err(e) => return json!({ "error": e.code() }),
        },
        None => return json!({ "error": "invalid_args", "detail": "missing position" }),
    };
    let relative_to = match args.get("relative_to").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s,
        _ => return json!({ "error": "invalid_args", "detail": "missing relative_to" }),
    };

    // An explicit view_id targets another focus (must already exist). When the
    // agent targets its own focus we ensure the tree exists first.
    let explicit_view = args.get("view_id").and_then(|v| v.as_str()).is_some();
    let Some(tag) = target_tag(args, pty_id) else {
        return json!({ "error": "unidentified_caller" });
    };
    let tag = tag.to_string();
    // Own focus only (unless QA allows more), before the registry is touched.
    if let Err(refusal) = pane_scope::authorize(daemon, "nostromo.create_pane", pty_id, &tag) {
        return refusal;
    }

    let result = {
        let mut reg = daemon.pane_registry.lock().unwrap();
        if !explicit_view {
            reg.get_or_init(&tag);
        }
        reg.create_pane(&tag, pane_id, position, relative_to)
    };

    match result {
        Ok(tree) => {
            let _ = daemon.broadcast_tx.send(ServerMsg::FocusLayout {
                tag,
                tree: tree.clone(),
                focused_pane: None,
            });
            json!({ "ok": true, "tree": tree })
        }
        Err(e) => {
            terminal::audit_pane_refusal(daemon, pty_id, "nostromo.create_pane", e);
            json!({ "error": e.code() })
        }
    }
}

/// Handle `nostromo.reset_panes`.
pub async fn reset_panes(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    let Some(daemon) = &state.daemon else {
        return json!({ "error": "not_supported", "detail": "reset_panes requires the daemon-hosted MCP server" });
    };

    let explicit_view = args.get("view_id").and_then(|v| v.as_str()).is_some();
    let Some(tag) = target_tag(args, pty_id) else {
        return json!({ "error": "unidentified_caller" });
    };
    let tag = tag.to_string();
    // Own focus only (unless QA allows more), before the registry is touched.
    if let Err(refusal) = pane_scope::authorize(daemon, "nostromo.reset_panes", pty_id, &tag) {
        return refusal;
    }

    let result = {
        let mut reg = daemon.pane_registry.lock().unwrap();
        if !explicit_view {
            reg.get_or_init(&tag);
        }
        reg.reset(&tag)
    };

    match result {
        Ok(tree) => {
            let _ = daemon.broadcast_tx.send(ServerMsg::FocusLayout {
                tag,
                tree,
                focused_pane: None,
            });
            json!({ "ok": true })
        }
        Err(e) => {
            terminal::audit_pane_refusal(daemon, pty_id, "nostromo.reset_panes", e);
            json!({ "error": e.code() })
        }
    }
}
