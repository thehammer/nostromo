//! `lambert.frame` and `lambert.summarize_lineage`: the two tools that need the
//! host's framer and answer asynchronously.
//!
//! Until NF2 lands they run only the checks every `lambert.*` tool runs
//! (availability, and the write guard for `lambert.frame`, which counts as a
//! write) and then answer `not_supported`. NF2 replaces the body of
//! [`dispatch`]; no other slice edits this file.

use serde_json::{json, Value};

use super::lambert_tools::checked_host;
use crate::mcp::state::McpSharedState;

pub async fn dispatch(
    name: &str,
    arguments: Option<&Value>,
    state: &McpSharedState,
    _pty_id: Option<&str>,
) -> Value {
    let args = arguments.cloned().unwrap_or_else(|| json!({}));
    if let Err(refusal) = checked_host(state, name, &args) {
        return refusal;
    }
    json!({ "error": "not_supported", "detail": "lands with NF2" })
}
