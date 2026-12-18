//! Perri's session parks PRs in its own queue: `perri.defer_pr`,
//! `perri.ignore_pr`, `perri.hold_pr`, `perri.unhide_pr` and
//! `perri.list_hidden`.
//!
//! These change a note in the daemon's own store (`HiddenStoreHandle`); none
//! of them talks to GitHub, and none changes a check, a review or a merge.
//!
//! Who may call: a **registered Perri focus** (its registered agent is Perri,
//! or it is the built-in `perri` focus).  A caller with no registered focus is
//! `unidentified_caller`; a registered focus of another agent is
//! `not_permitted` and nothing changes.  A session a network peer is steering
//! is never offered the tools (see `is_network_withheld_tool`).  The tag is
//! self-declared, so `set_by` records who, it does not prove who.
//!
//! The bounds (a reason of 1-140 characters on one line with no control or
//! invisible characters, `deferred_to` of at most 39, `until` within 30 days)
//! are `perri_curation::validate`'s, shared with the Mac verb.  An unknown
//! argument is `invalid_args`.  Errors are a closed set: `invalid_args`,
//! `not_permitted`, `unidentified_caller`, `not_found`, `no_effect_on_checks`,
//! `primary_unreachable`, `not_on_this_mac`, `not_supported`.  The refusals
//! the daemon has no word for in that set map to the nearest one with a fixed
//! detail: `head_unknown` is `not_found` (the head cannot be read yet), and
//! `not_saved` and `perri_off` are `not_supported`.

use serde_json::{json, Value};

use crate::data::perri_curation::handle::{QueueOp, QueueOpError};
use crate::data::perri_curation::{validate, SetBy};
use crate::data::perri_current_pr::BUILTIN_PERRI_TAG;
use crate::ipc::peer::is_perri_agent;
use crate::mcp::state::{DaemonMcpBackend, McpSharedState};

use super::perri::{all_rows, group_word, GROUP_ORDER};
use super::perri_verdict::registered_focus;

/// The tools this module serves, for dispatch and the network-withheld set.
pub const DEFER_TOOL: &str = "perri.defer_pr";
pub const IGNORE_TOOL: &str = "perri.ignore_pr";
pub const HOLD_TOOL: &str = "perri.hold_pr";
pub const UNHIDE_TOOL: &str = "perri.unhide_pr";
pub const LIST_HIDDEN_TOOL: &str = "perri.list_hidden";

/// Is `name` one of the queue tools that change or read the manual states?
pub fn is_queue_ops_tool(name: &str) -> bool {
    matches!(
        name,
        DEFER_TOOL | IGNORE_TOOL | HOLD_TOOL | UNHIDE_TOOL | LIST_HIDDEN_TOOL
    )
}

fn error(code: &str, detail: &str) -> Value {
    json!({ "error": code, "detail": detail })
}

fn invalid(detail: &str) -> Value {
    error("invalid_args", detail)
}

/// The refusal for a daemon-side failure, as a closed code with a fixed detail.
fn refusal(e: QueueOpError) -> Value {
    match e {
        QueueOpError::InvalidArgs(word) => invalid(word),
        QueueOpError::NotFound => error("not_found", "no such open PR in the queue"),
        QueueOpError::NoEffectOnChecks => error(
            "no_effect_on_checks",
            "the row is waiting on its checks and has no note to clear",
        ),
        QueueOpError::HeadUnknown => error(
            "not_found",
            "the PR's head cannot be read yet; try again after the next refresh",
        ),
        QueueOpError::NotSaved => error("not_supported", "the note could not be saved"),
        QueueOpError::PrimaryUnreachable => error(
            "primary_unreachable",
            "the Mac that keeps the notes cannot be reached",
        ),
        QueueOpError::NotOnThisMac => {
            error("not_on_this_mac", "this PR's notes live on another Mac")
        }
        QueueOpError::PerriOff => error("not_supported", "the Perri queue is not running"),
    }
}

/// The focus tag of a permitted caller, or the refusal.
fn caller(daemon: &DaemonMcpBackend, pty_id: Option<&str>) -> Result<String, Value> {
    let Some(focus) = registered_focus(daemon, pty_id) else {
        return Err(error(
            "unidentified_caller",
            "queue notes are set by a registered Perri focus; the caller is none",
        ));
    };
    let is_perri = is_perri_agent(&focus.agent_name)
        || (focus.tag == BUILTIN_PERRI_TAG && focus.agent_name.is_empty());
    if is_perri {
        Ok(focus.tag)
    } else {
        Err(error(
            "not_permitted",
            "only Perri's own session may change the queue's notes",
        ))
    }
}

fn pr_identity(obj: &serde_json::Map<String, Value>) -> Result<(String, u64), Value> {
    let repo = obj
        .get("repo")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("repo must be owner/name"))?;
    let number = obj
        .get("pr")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("pr must be a positive integer"))?;
    validate::pr(repo, number).map_err(refusal)?;
    Ok((repo.to_owned(), number))
}

fn optional_string(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, Value> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(invalid(&format!("{key} must be a string"))),
    }
}

fn optional_bool(obj: &serde_json::Map<String, Value>, key: &str) -> Result<Option<bool>, Value> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(invalid(&format!("{key} must be a boolean"))),
    }
}

/// The op a tool call names, with its arguments checked.
fn parse_op(tool: &str, args: &Value) -> Result<QueueOp, Value> {
    let Some(obj) = args.as_object() else {
        return Err(invalid("arguments must be an object"));
    };
    let allowed: &[&str] = match tool {
        DEFER_TOOL => &[
            "repo",
            "pr",
            "reason",
            "deferred_to",
            "until",
            "resurface_on_new_head",
        ],
        IGNORE_TOOL => &["repo", "pr", "reason", "until", "until_head_changes"],
        HOLD_TOOL => &["repo", "pr", "reason", "until"],
        _ => &["repo", "pr"],
    };
    let given: Vec<&str> = obj.keys().map(String::as_str).collect();
    validate::known_arguments(&given, allowed).map_err(refusal)?;
    let (repo, number) = pr_identity(obj)?;
    if tool == UNHIDE_TOOL {
        return Ok(QueueOp::Unhide { repo, number });
    }
    let reason =
        validate::reason(&optional_string(obj, "reason")?.unwrap_or_default()).map_err(refusal)?;
    let until = optional_string(obj, "until")?;
    Ok(match tool {
        DEFER_TOOL => QueueOp::Defer {
            repo,
            number,
            reason,
            deferred_to: optional_string(obj, "deferred_to")?
                .map(|d| validate::deferred_to(&d))
                .transpose()
                .map_err(refusal)?,
            until,
            resurface_on_new_head: optional_bool(obj, "resurface_on_new_head")?,
        },
        IGNORE_TOOL => QueueOp::Ignore {
            repo,
            number,
            reason,
            until,
            until_head_changes: optional_bool(obj, "until_head_changes")?,
        },
        _ => QueueOp::Hold {
            repo,
            number,
            reason,
            until,
        },
    })
}

/// Handle `perri.defer_pr`, `perri.ignore_pr`, `perri.hold_pr` and
/// `perri.unhide_pr`.  Returns `{ ok: true, row, revision }`, `row` being the
/// PR as the queue now shows it (`null` when it is in no group).
pub async fn apply(
    tool: &str,
    state: &McpSharedState,
    args: &Value,
    pty_id: Option<&str>,
) -> Value {
    let Some(daemon) = &state.daemon else {
        return error("not_supported", "requires nostromd");
    };
    // Who first: a caller that may not change anything learns nothing about
    // the arguments' bounds.
    let tag = match caller(daemon, pty_id) {
        Ok(tag) => tag,
        Err(refused) => return refused,
    };
    let op = match parse_op(tool, args) {
        Ok(op) => op,
        Err(refused) => return refused,
    };
    let handle = daemon.session_mgr.lock().unwrap().perri_queue_handle();
    let Some(handle) = handle else {
        return refusal(QueueOpError::PerriOff);
    };
    let (repo, number) = {
        let (r, n) = op.pr();
        (r.to_owned(), n)
    };
    match handle.apply(op, SetBy::perri(&tag)).await {
        Ok(applied) => {
            let row = all_rows(state).into_iter().find(|r| {
                r["number"].as_u64() == Some(number)
                    && r["repo"]
                        .as_str()
                        .is_some_and(|x| x.eq_ignore_ascii_case(&repo))
            });
            json!({ "ok": true, "row": row, "revision": applied.revision })
        }
        Err(e) => refusal(e),
    }
}

/// Handle `perri.list_hidden`: every row in a hidden group, in the pane's
/// order, with the facts a person would want to see before bringing it back.
pub async fn list_hidden(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    let Some(daemon) = &state.daemon else {
        return error("not_supported", "requires nostromd");
    };
    if let Err(refused) = caller(daemon, pty_id) {
        return refused;
    }
    match args {
        Value::Null => {}
        Value::Object(m) if m.is_empty() => {}
        Value::Object(_) => return invalid("unknown argument"),
        _ => return invalid("arguments must be an object"),
    }
    let hidden_words: Vec<&str> = GROUP_ORDER.iter().skip(2).map(|g| group_word(*g)).collect();
    let rows: Vec<Value> = all_rows(state)
        .into_iter()
        .filter(|r| {
            r["group"]
                .as_str()
                .is_some_and(|g| hidden_words.contains(&g))
        })
        .map(|r| {
            json!({
                "repo": r["repo"],
                "number": r["number"],
                "title": r["title"],
                "state": r["state"].as_str().map(str::to_owned).unwrap_or_else(|| {
                    r["group"].as_str().unwrap_or_default().to_owned()
                }),
                "reason_code": r["reason_code"],
                "reason": r["reason"],
                "deferred_to": r["deferred_to"],
                "set_by": r["set_by"],
                "set_at": r["set_at"],
                "head_sha": r["head_sha"],
                "resurface_on": r.get("resurface_on").cloned().unwrap_or_else(|| json!([])),
            })
        })
        .collect();
    Value::Array(rows)
}
