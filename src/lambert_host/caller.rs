//! Who may write the plan tree (B6).
//!
//! A Mother job's own session may read the tree but never write it. Workers
//! start with no nostromo MCP server, but they can still reach the daemon's
//! socket from Bash, so the daemon decides by **process ancestry**: the MCP
//! server records the pid on the other end of the socket, and a caller with a
//! `mother-run-job` process anywhere above it is a worker.
//!
//! The guard fails closed: an unknown pid, an unreadable process table, a pid
//! the table does not list and an ancestry too deep to walk all refuse the
//! write. Reads are never gated here; only write calls (and `lambert.frame`,
//! which counts as one) go through [`require_write`].

use std::path::Path;

use serde_json::{json, Value};

use crate::approvals::guard::ProcessTable;
use crate::env_access::broker::ProcessSource;
use crate::env_access::launcher::{ancestry, MAX_ANCESTORS};
use crate::terminal::offers::OfferCaller;

/// The launcher every Mother worker runs under.
const WORKER_LAUNCHER: &str = "mother-run-job";

/// Is `pid`, or any process above it, `mother-run-job`? An argv token counts
/// when its basename is exactly the launcher's name.
pub fn is_mother_worker(table: &ProcessTable, pid: u32) -> bool {
    ancestry(table, pid).iter().any(|(_, args)| {
        args.split_whitespace().any(|token| {
            Path::new(token)
                .file_name()
                .is_some_and(|n| n == WORKER_LAUNCHER)
        })
    })
}

/// `Ok` when the caller may write the plan tree; otherwise the
/// `{ "error": "not_permitted", "detail" }` answer for the tool call.
pub fn require_write(processes: &ProcessSource, caller: &OfferCaller) -> Result<(), Value> {
    let Some(pid) = caller.pid.and_then(|p| u32::try_from(p).ok()) else {
        return Err(not_permitted("caller unknown"));
    };
    let Some(table) = processes() else {
        return Err(not_permitted(
            "caller unknown: the process table could not be read",
        ));
    };
    if !table.iter().any(|(p, _, _)| *p == pid) {
        return Err(not_permitted("caller unknown: no such process"));
    }
    if is_mother_worker(&table, pid) {
        return Err(not_permitted(
            "a Mother job's own session may read the plan tree but not write to it",
        ));
    }
    if ancestry_is_truncated(&table, pid) {
        return Err(not_permitted(
            "caller unknown: its process ancestry is too deep to check",
        ));
    }
    Ok(())
}

/// Did [`ancestry`] stop at its depth limit with parents still above?
/// Then a launcher further up could not have been seen.
fn ancestry_is_truncated(table: &ProcessTable, pid: u32) -> bool {
    let chain = ancestry(table, pid);
    chain.len() > MAX_ANCESTORS
        && chain.last().is_some_and(|(last, _)| {
            table
                .iter()
                .any(|(p, ppid, _)| p == last && *ppid > 1 && !chain.iter().any(|(c, _)| c == ppid))
        })
}

fn not_permitted(detail: &str) -> Value {
    json!({ "error": "not_permitted", "detail": detail })
}
