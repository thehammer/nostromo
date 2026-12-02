//! `nostromo.claim_pr({ repo, pr, claim? })`: the calling focus says it opened
//! one of the user's own pull requests by hand, so the overview lists the PR
//! under it and the PR lane tells it the PR's reviews, pushes and checks.
//!
//! It **only records** a claim in the daemon's link store (see
//! `data::authored_prs::links`). It reads nothing from GitHub, writes nothing
//! there and grants nothing: it says where notices go and how the overview
//! groups the PR. The PR must already be in the daemon's list of the user's
//! open PRs; one that is not (or not yet) is `pr_unknown`.
//!
//! Who may call it: a registered, tellable focus. The claimant is always the
//! caller (there is no argument naming a focus); an unregistered or missing
//! caller is `unidentified_caller`, a built-in focus or a mail/calendar/notes
//! one is `not_eligible`. A session a network peer is steering is refused at
//! dispatch. No free-form fields: an unknown argument is refused.
//!
//! A claim never takes a PR from another owner (the user's link, a Mother job,
//! another focus on the branch or another claim) and never undoes the user's
//! removal of a claim. A refusal says by what kind of evidence the PR is owned
//! (`owner_via`), never by whom. A repo of an excluded owner is `pr_unknown`
//! with no echo.
//!
//! Errors: `invalid_args`, `unidentified_caller`, `not_eligible`, `pr_unknown`,
//! `already_owned`, `ambiguous`, `released_by_user`, `not_your_claim`,
//! `not_supported` (no daemon, or the authored-PR list is off).

use serde_json::{json, Value};

use crate::data::authored_prs::snapshot::valid_repo;
use crate::data::authored_prs::{is_tellable_focus, ClaimOutcome};
use crate::mcp::state::McpSharedState;

const ARGS: [&str; 3] = ["repo", "pr", "claim"];

fn invalid(detail: &str) -> Value {
    json!({ "error": "invalid_args", "detail": detail })
}

fn detail_of(code: &str) -> &'static str {
    match code {
        "pr_unknown" => {
            "not in the authored-PR list (yet): it lists only your own open PRs, and a new one \
             can take a minute or two to appear; try again later"
        }
        "already_owned" => "the PR already has an owner; a claim never takes it",
        "ambiguous" => "several focuses could own it; the user chooses in the overview",
        "released_by_user" => "the user removed a claim on this PR; a session may not undo that",
        _ => "this focus holds no claim on the PR",
    }
}

/// Handle `nostromo.claim_pr`.
pub async fn claim_pr(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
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
    let claim = match obj.get("claim") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return invalid("claim must be a boolean"),
    };

    let Some(daemon) = &state.daemon else {
        return json!({ "error": "not_supported", "detail": "requires nostromd" });
    };
    // The claimant is the caller, and a registered focus. Self-declared, like
    // Perri's verdict: it records who, it does not prove who.
    let focus = pty_id.filter(|t| !t.is_empty()).and_then(|tag| {
        let mgr = daemon.session_mgr.lock().unwrap();
        mgr.focus_registry().into_iter().find(|f| f.tag == tag)
    });
    let Some(focus) = focus else {
        return json!({
            "error": "unidentified_caller",
            "detail": "a claim is made for a registered focus; the caller is none"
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

    let repo_out = repo.to_ascii_lowercase();
    match actions.claim_pr(repo, number, &focus.tag, claim) {
        Ok(ClaimOutcome::Claimed) => {
            json!({ "ok": true, "repo": repo_out, "pr": number, "claimed": true })
        }
        Ok(ClaimOutcome::AlreadyOwner(by)) => json!({
            "ok": true, "repo": repo_out, "pr": number, "claimed": false, "already_owner": by
        }),
        Ok(ClaimOutcome::Released(released)) => {
            json!({ "ok": true, "repo": repo_out, "pr": number, "released": released })
        }
        Err(e) => {
            let mut v = json!({ "error": e.code, "detail": detail_of(e.code) });
            if let Some(via) = e.owner_via {
                v["owner_via"] = json!(via);
            }
            v
        }
    }
}
