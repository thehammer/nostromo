//! The `lambert.*` tools: the plan tree's operations, served over MCP.
//!
//! Every handler is a thin wrapper over `lambert_core::ops` (B13): an
//! availability check, the write guard when `ops::is_write`, then `ops::call`.
//! **No Lambert rule lives here**: statuses, links, gates and conflicts are the
//! crate's, and a later slice that adds or changes an operation reaches this
//! file as a `rev` bump only. This file handles the 12 synchronous tools;
//! `lambert.frame` and `lambert.summarize_lineage` need the host's framer and
//! are in [`super::lambert_frame`].
//!
//! Two things are host-side by nature:
//!
//! * `lambert.get` first refreshes the pull requests linked in the node's
//!   subtree, within [`PR_REFRESH_TIMEOUT`], and answers from the cache when
//!   GitHub is slow, failing or unconfigured (B5). `lambert.list` never
//!   touches the network (PRD c.57).
//! * The engine does synchronous file I/O, so its calls run under
//!   `spawn_blocking`.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use lambert_core::ops::{self, OpContext};
use serde_json::{json, Value};

use crate::lambert_host::LambertHost;
use crate::mcp::state::McpSharedState;

/// How long `lambert.get` waits on GitHub before answering from the cache.
const PR_REFRESH_TIMEOUT: Duration = Duration::from_secs(5);

/// The most pull requests one `lambert.get` refreshes.
const PR_REFRESH_BUDGET: usize = 50;

/// How long `lambert.backfill` waits on GitHub before proposing from the cache.
const BACKFILL_REFRESH_TIMEOUT: Duration = Duration::from_secs(30);

/// The 14 tool descriptors, in the crate's order.
pub fn descriptors() -> Vec<Value> {
    ops::descriptors()
        .into_iter()
        .map(|d| {
            json!({
                "name": d.name,
                "description": d.description,
                "inputSchema": d.input_schema,
            })
        })
        .collect()
}

/// Runs the tool `name`; the answer (or the failure, as `{ error, detail }`)
/// is the tool's result.
pub async fn dispatch(
    name: &str,
    arguments: Option<&Value>,
    state: &McpSharedState,
    pty_id: Option<&str>,
) -> Value {
    let args = arguments.cloned().unwrap_or_else(|| json!({}));
    let host = match checked_host(state, name, &args) {
        Ok(host) => host,
        Err(refusal) => return refusal,
    };
    let live = state.mother_jobs_rx.borrow().clone();
    if name == "lambert.get" {
        refresh_subtree_prs(&host, &live, &args).await;
    }
    if name == "lambert.backfill" && is_propose_or_apply(&args) {
        refresh_backfill_prs(&host, &live).await;
    }
    let by = caller_name(state, pty_id).await;
    let name = name.to_string();
    let answer = tokio::task::spawn_blocking(move || {
        let ctx = OpContext {
            by: &by,
            now: host.engine.clock().now(),
        };
        ops::call(&host.engine, &host.sources(&live), &name, &args, ctx)
    })
    .await;
    match answer {
        Ok(Ok(value)) => value,
        Ok(Err(e)) => e.to_json(),
        Err(e) => json!({ "error": "internal", "detail": e.to_string() }),
    }
}

/// The host when this daemon serves the tree and the caller may make this
/// call; otherwise the refusal to answer with. Shared with `lambert_frame`.
pub(super) fn checked_host(
    state: &McpSharedState,
    name: &str,
    args: &Value,
) -> Result<Arc<LambertHost>, Value> {
    let Some(host) = &state.lambert else {
        return Err(json!({ "error": "not_on_this_host", "detail": "requires nostromd" }));
    };
    host.check()?;
    if ops::is_write(name, args) {
        host.require_write(&state.caller)?;
    }
    Ok(Arc::clone(host))
}

/// Refreshes the stale pull requests linked in `args.node_id`'s subtree. A
/// timeout, a GitHub failure or no client at all leaves the cache as it is.
async fn refresh_subtree_prs(
    host: &Arc<LambertHost>,
    live: &[crate::mother::MotherJob],
    args: &Value,
) {
    let Some(node_id) = args.get("node_id").and_then(Value::as_str) else {
        return;
    };
    let urls = {
        let (host, live, node_id) = (Arc::clone(host), live.to_vec(), node_id.to_string());
        let built = tokio::task::spawn_blocking(move || {
            host.engine
                .read_view(&host.sources(&live))
                .map(|view| view.pr_urls_in_subtree(&node_id))
        })
        .await;
        match built {
            Ok(Ok(urls)) => urls,
            _ => return,
        }
    };
    if host.prs.stale(&urls, Utc::now()).is_empty() {
        return;
    }
    let Some(api) = host.api.as_ref().and_then(|factory| factory()) else {
        return;
    };
    let refresh = host.prs.refresh(&api, &urls, PR_REFRESH_BUDGET);
    if tokio::time::timeout(PR_REFRESH_TIMEOUT, refresh)
        .await
        .is_err()
    {
        tracing::warn!("lambert.get: GitHub did not answer in time; using cached PR states");
    }
}

/// Propose (`{}`) and apply read PR states; undo does not.
fn is_propose_or_apply(args: &Value) -> bool {
    args.get("undo").is_none()
}

/// Refreshes the stale pull requests of the jobs that reach backfill
/// proposals, within [`BACKFILL_REFRESH_TIMEOUT`]. A failure or timeout leaves
/// the cache as it is.
async fn refresh_backfill_prs(host: &Arc<LambertHost>, live: &[crate::mother::MotherJob]) {
    let urls = {
        let (host, live) = (Arc::clone(host), live.to_vec());
        let built = tokio::task::spawn_blocking(move || {
            let sources = host.sources(&live);
            host.engine.read_view(&sources).map(|view| {
                lambert_core::backfill::pr_candidates(&view, &sources, host.engine.root())
            })
        })
        .await;
        match built {
            Ok(Ok(urls)) => urls,
            _ => return,
        }
    };
    let stale = host.prs.stale(&urls, Utc::now());
    if stale.is_empty() {
        return;
    }
    let Some(api) = host.api.as_ref().and_then(|factory| factory()) else {
        return;
    };
    let refresh = host.prs.refresh(&api, &stale, stale.len());
    if tokio::time::timeout(BACKFILL_REFRESH_TIMEOUT, refresh)
        .await
        .is_err()
    {
        tracing::warn!("lambert.backfill: GitHub did not answer in time; using cached PR states");
    }
}

/// Who is calling: the agent's name, else the session tag, else "unknown".
pub(super) async fn caller_name(state: &McpSharedState, pty_id: Option<&str>) -> String {
    match crate::mcp::tool_policy::resolve_agent_name(state, pty_id).await {
        Some(agent) => agent,
        None => pty_id
            .filter(|p| !p.is_empty())
            .unwrap_or("unknown")
            .to_string(),
    }
}
