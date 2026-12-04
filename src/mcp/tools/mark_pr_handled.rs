//! `nostromo.mark_pr_handled({ repo, pr })`: the calling focus says it replied
//! to or dealt with every comment and review thread on one of the user's own
//! pull requests, so they stop holding the PR in the overview's Needs you.
//!
//! It **only records** an acknowledgement in the daemon's link store (see
//! `data::authored_prs::links`). It reads nothing from GitHub, writes nothing
//! there and tells no one. A reply or new thread after it brings the PR back;
//! changes requested and failing checks keep it in Needs you whatever was said.
//!
//! Who may call it: a registered, tellable focus that **owns the PR** (the
//! focus the overview row and Tell belong to: a Mother job's, the user's link
//! or a claim, or the one on the PR's branch). The acknowledger is always the
//! caller (there is no argument naming a focus); an unregistered or missing
//! caller is `unidentified_caller`, a built-in focus or a mail/calendar/notes
//! one is `not_eligible`, a PR owned by another focus, by none, or by several
//! is `not_your_pr`. A session a network peer is steering is refused at
//! dispatch. A PR that is not in the list, or whose repo belongs to an
//! excluded owner, is `pr_unknown` with nothing written and no echo. No
//! free-form fields: an unknown argument is refused.
//!
//! Trust: the caller is self-declared until MCP caller identity is verified
//! (plan `mcp-caller-identity.md`): a session could name another focus's tag.
//! The worst outcome of a false claim is a row leaving Needs you while still
//! showing its threads; Changes requested and failing checks are never
//! overridden.
//!
//! Errors: `invalid_args`, `unidentified_caller`, `not_eligible`, `pr_unknown`,
//! `not_your_pr`, `not_told`, `not_saved`, `not_supported` (no daemon, or the
//! authored-PR list is off).
//!
//! Bounds: a focus may acknowledge only activity up to the last time THAT
//! focus was told about the PR (a Tell click or an auto-tell to its tag), and
//! never later than the daemon's last read of the PR. A focus never told
//! (a claim alone is no tell) is `not_told`. A call that moves nothing (a
//! newer review, no new tell) succeeds with `handled: false`.

use serde_json::{json, Value};

use crate::data::authored_prs::actions::Acker;
use crate::data::authored_prs::is_tellable_focus;
use crate::data::authored_prs::snapshot::valid_repo;
use crate::mcp::state::McpSharedState;

const ARGS: [&str; 2] = ["repo", "pr"];

fn invalid(detail: &str) -> Value {
    json!({ "error": "invalid_args", "detail": detail })
}

/// Handle `nostromo.mark_pr_handled`.
pub async fn mark_pr_handled(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    let Some(obj) = args.as_object() else {
        return invalid("arguments must be an object");
    };
    if obj.keys().any(|k| !ARGS.contains(&k.as_str())) {
        return invalid("unknown argument");
    }
    let repo = match obj.get("repo").and_then(Value::as_str) {
        Some(r) if valid_repo(r) => r,
        _ => return invalid("repo must be owner/name"),
    };
    let number = match obj.get("pr").and_then(Value::as_u64) {
        Some(n) if n > 0 => n,
        _ => return invalid("pr must be a positive integer"),
    };

    let Some(daemon) = &state.daemon else {
        return json!({ "error": "not_supported", "detail": "requires nostromd" });
    };
    // The acknowledger is the caller, and a registered focus. Self-declared,
    // like a claim: it records who, it does not prove who.
    let focus = pty_id.filter(|t| !t.is_empty()).and_then(|tag| {
        let mgr = daemon.session_mgr.lock().unwrap();
        mgr.focus_registry().into_iter().find(|f| f.tag == tag)
    });
    let Some(focus) = focus else {
        return json!({
            "error": "unidentified_caller",
            "detail": "a PR is marked handled for a registered focus; the caller is none"
        });
    };
    if !is_tellable_focus(focus.is_built_in, &focus.agent_name) {
        return json!({
            "error": "not_eligible",
            "detail": "a PR notice is never routed to this kind of focus"
        });
    }
    let actions = daemon.session_mgr.lock().unwrap().authored_pr_actions();
    let Some(actions) = actions else {
        return json!({ "error": "not_supported", "detail": "the authored-PR list is off" });
    };

    match actions.mark_handled(repo, number, Acker::Focus(focus.tag.clone()), None) {
        Ok(advanced) => json!({
            "ok": true,
            "repo": repo.to_ascii_lowercase(),
            "pr": number,
            "handled": advanced
        }),
        Err("not_told") => json!({
            "error": "not_told",
            "detail": "a focus may only mark handled what it was told about: you have not been \
                       told about this PR (a claim alone is no tell)"
        }),
        Err("not_saved") => json!({
            "error": "not_saved",
            "detail": "the acknowledgement could not be saved; nothing changed, try again later"
        }),
        Err("not_your_pr") => json!({
            "error": "not_your_pr",
            "detail": "only the focus that owns the PR (the one Tell reaches) may mark it handled"
        }),
        Err(_) => json!({
            "error": "pr_unknown",
            "detail": "not in the authored-PR list (yet): it lists only your own open PRs, and a \
                       new one can take a minute or two to appear; try again later"
        }),
    }
}
