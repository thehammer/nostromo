//! `lambert.frame` and `lambert.summarize_lineage`: the two tools that need
//! the host's framer and answer asynchronously.
//!
//! **No framer rule lives here.** `lambert.frame` hands the call to the
//! crate's `FrameEngine`, which checks the request and either answers an
//! applied proposal or returns a started run's reply and its future. The crate
//! never spawns, so this file does: it replies at once and runs the future on
//! its own task, which ends by telling the starting session. The crate is
//! synchronous and reads files, so that call runs under `spawn_blocking`.
//! `lambert.summarize_lineage` is a read (`ops::is_write` is false) that spends
//! a CLI call, so it needs a summarizer: without a `claude` CLI on this host it
//! answers `not_supported`.

use std::collections::HashMap;
use std::sync::Arc;

use lambert_core::events::schema::EventRef;
use lambert_core::events::summarize::{summarize_lineage, LineageError};
use lambert_core::framer::FrameOutcome;
use lambert_core::ops::{target, ToolError};
use serde_json::{json, Value};

use super::lambert_tools::{caller_name, checked_host};
use crate::lambert_host::sources::OwnedSources;
use crate::lambert_host::LambertHost;
use crate::mcp::state::McpSharedState;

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
    let by = caller_name(state, pty_id).await;
    let answer = if name == "lambert.frame" {
        let live = state.mother_jobs_rx.borrow().clone();
        let tag = pty_id.filter(|p| !p.is_empty()).map(str::to_owned);
        frame(host, live, args, by, tag).await
    } else {
        let live = state.mother_jobs_rx.borrow().clone();
        summarize(host, live, args).await
    };
    answer.unwrap_or_else(|e| e.to_json())
}

async fn frame(
    host: Arc<LambertHost>,
    live: Vec<crate::mother::MotherJob>,
    args: Value,
    by: String,
    tag: Option<String>,
) -> Result<Value, ToolError> {
    let outcome = tokio::task::spawn_blocking(move || {
        let sources = Arc::new(OwnedSources::build(&host, &live));
        host.framer.frame(sources, &args, &by, tag.as_deref())
    })
    .await
    .map_err(internal)??;
    match outcome {
        FrameOutcome::Started { reply, run } => {
            tokio::spawn(run);
            Ok(reply)
        }
        FrameOutcome::Done(value) => Ok(value),
    }
}

async fn summarize(
    host: Arc<LambertHost>,
    live: Vec<crate::mother::MotherJob>,
    args: Value,
) -> Result<Value, ToolError> {
    let Some(summarizer) = host.summarizer.clone() else {
        return Err(ToolError::new(
            "not_supported",
            "no claude CLI on this host",
        ));
    };
    let node_id = args
        .get("node_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ToolError::new("invalid_args", "node_id is required").with("key", "node_id")
        })?
        .to_owned();
    let through = match args.get("through_event") {
        None => None,
        Some(v) => Some(serde_json::from_value::<EventRef>(v.clone()).map_err(|_| {
            ToolError::new(
                "invalid_args",
                "through_event needs session_id and event_index",
            )
            .with("key", "through_event")
        })?),
    };
    let (node, nodes) = {
        let host = Arc::clone(&host);
        tokio::task::spawn_blocking(move || {
            let view = host.engine.read_view(&host.sources(&live))?;
            let node = target(&view, &node_id)?.node.clone();
            let nodes: HashMap<_, _> = view
                .tree()
                .nodes()
                .iter()
                .map(|f| (f.node.node_id.clone(), f.node.clone()))
                .collect();
            Ok::<_, ToolError>((node, nodes))
        })
        .await
        .map_err(internal)??
    };
    let engine = &host.engine;
    let summary = summarize_lineage(
        engine.events(),
        engine.summaries(),
        summarizer.as_ref(),
        &node,
        &nodes,
        through,
        engine.settings().framer_step_budget_usd,
        engine.clock().now(),
    )
    .await
    .map_err(lineage_error)?;
    Ok(json!({
        "summary_id": summary.summary_id,
        "covers_from": summary.covers_from,
        "covers_through": summary.covers_through,
        "covers_epochs": summary.covers_epochs,
        "content": summary.content,
    }))
}

fn lineage_error(e: LineageError) -> ToolError {
    match e {
        LineageError::NoLineage => ToolError::new("no_lineage", e.to_string()),
        LineageError::Store(_) => ToolError::new("store_unavailable", e.to_string()),
        LineageError::BudgetExhausted => ToolError::new("budget_exhausted", e.to_string()),
        LineageError::Failed(_) => ToolError::new("summarize_failed", e.to_string()),
    }
}

fn internal(e: tokio::task::JoinError) -> ToolError {
    ToolError::new("internal", e.to_string())
}
