//! The own-focus rule for pane-writing tools, and the author stamp.
//!
//! **A session may change panes only in its own focus.** Every tool that
//! changes what a focus shows, or how it is laid out, resolves its target
//! focus and asks [`authorize`] whether the caller may change it: the target
//! must be the caller's own focus (its `pty_id`, which in the daemon *is* the
//! focus tag). A mismatch is refused with `not_your_focus` before anything is
//! unbound, laid out or broadcast, and the refusal is logged (tags and the
//! tool name only, never content). A caller the daemon cannot place is
//! refused too (`unidentified_caller`).
//!
//! The one exception is a QA switch the operator sets in the daemon's config
//! file (`[qa] allow_cross_focus_pane_writes`, see
//! [`crate::config::QaConfig`]): with it on, another focus is accepted as the
//! target and each such write is logged at INFO. It is read once at startup
//! into [`PaneWritePolicy`](crate::mcp::state::PaneWritePolicy); nothing a
//! session can call changes it.
//!
//! **Audience is the stricter of the target and the author** (A2UI PRD rule
//! T7). Whatever the flag says, [`authorize`] hands back the [`PaneAuthor`]
//! the content must be broadcast with, so the author's classification is
//! decided here, at send time, from the AUTHOR's focus, and travels with the
//! frame.

use serde_json::{json, Value};
use tracing::{info, warn};

use crate::ipc::protocol::PaneAuthor;
use crate::ipc::uplink::PhiScope;
use crate::mcp::state::DaemonMcpBackend;

/// The stable code a cross-focus write is refused with.
pub const NOT_YOUR_FOCUS: &str = "not_your_focus";

/// The refusal for a write aimed at a focus that is not the caller's own.
fn not_your_focus() -> Value {
    json!({
        "error": NOT_YOUR_FOCUS,
        "detail": "a session may only change panes in its own focus",
    })
}

/// May the caller (`pty_id`) change panes of `target` through `tool`?
///
/// `Ok` carries the author stamp to broadcast any resulting content with;
/// `Err` is the refusal to return to the agent, having changed nothing.
pub(crate) fn authorize(
    daemon: &DaemonMcpBackend,
    tool: &str,
    pty_id: Option<&str>,
    target: &str,
) -> Result<PaneAuthor, Value> {
    let Some(caller) = pty_id.filter(|t| !t.is_empty()) else {
        warn!(tool, target, "pane write refused: unidentified caller");
        return Err(json!({ "error": "unidentified_caller" }));
    };
    if caller != target {
        if !daemon.pane_policy.allow_cross_focus {
            warn!(
                tool,
                author = caller,
                target,
                "pane write refused: not the caller's own focus"
            );
            return Err(not_your_focus());
        }
        info!(
            tool,
            author = caller,
            target,
            "cross-focus pane write allowed by [qa] allow_cross_focus_pane_writes"
        );
    }
    Ok(author_for(daemon, caller))
}

/// The author stamp for a session whose focus is `tag`: its audience as of
/// now. Local only when the focus is sensitive, PHI-scoped (a satellite's
/// resolved list) or on a work-egress host.
pub(crate) fn author_for(daemon: &DaemonMcpBackend, tag: &str) -> PaneAuthor {
    let policy = &daemon.pane_policy;
    let (sensitive, phi) = {
        let mgr = daemon.session_mgr.lock().unwrap();
        let sensitive = mgr.sensitive_tags().tag_is_sensitive(tag);
        let phi = if policy.phi_repos.is_empty() {
            false
        } else {
            let phi_repos = policy.phi_repos.clone();
            let mut scope = PhiScope::new(phi_repos);
            scope.refresh(&mgr.focus_registry());
            scope.tag_is_phi(tag)
        };
        (sensitive, phi)
    };
    PaneAuthor {
        tag: tag.to_string(),
        local_only: sensitive || phi || policy.work_egress,
    }
}

/// The author stamp for tools that keep working across focuses (Perri, Huey):
/// they are never refused, but what they cause to be broadcast as pane content
/// still carries the author, so rule T7 applies to it.
///
/// A caller the daemon cannot place (no `pty_id`, or an empty one) is stamped
/// as an unknown author that is **local only**: its content is never judged by
/// the target focus alone, which is the shape of the original bug.
pub(crate) fn author_of_caller(daemon: &DaemonMcpBackend, pty_id: Option<&str>) -> PaneAuthor {
    match pty_id.filter(|t| !t.is_empty()) {
        Some(tag) => author_for(daemon, tag),
        None => PaneAuthor {
            tag: String::new(),
            local_only: true,
        },
    }
}

/// The refusal for `nostromo.ask_decision` aimed at a focus that is not the
/// caller's own (or from a caller the daemon cannot place). Always refused:
/// a decision frame has no author field, so the QA flag cannot make it safe.
pub(crate) fn refuse_decision_target(pty_id: Option<&str>, target: &str) -> Value {
    match pty_id.filter(|t| !t.is_empty()) {
        None => {
            warn!(
                tool = "nostromo.ask_decision",
                target, "decision refused: unidentified caller"
            );
            json!({ "error": "unidentified_caller" })
        }
        Some(caller) => {
            warn!(
                tool = "nostromo.ask_decision",
                author = caller,
                target,
                "decision refused: not the caller's own focus"
            );
            not_your_focus()
        }
    }
}
