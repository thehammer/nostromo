//! `perri.propose_decision` and `perri.list_decisions`: Perri's review
//! decisions as data the daemon holds (`docs/perri-decisions.md`).
//!
//! `perri.propose_decision` **records** a decision; it never answers one and
//! never writes to GitHub (it makes read-only checks: the token's own login and
//! each PR's live head). Only the hidden run session [`PERRI_RUN_TAG`] may call
//! it; everyone else is answered `not_allowed`. It is listed for everyone (the
//! unfiltered list is a contract) and withheld from a session a network peer is
//! steering. The PR facts on the record (title, author, size, CI, protected)
//! come from the daemon's own queue, never from Perri's arguments.
//!
//! `perri.list_decisions` is a status read for `perri-run` and the interactive
//! Perri focus: ids, PRs, short heads, recommendation, state and who answered.
//! No draft text and no reasoning.
//!
//! Errors are codes with a fixed `detail`; nothing a caller sent is echoed and
//! nothing here logs.

use chrono::{Duration, Utc};
use serde_json::{json, Map, Value};

use crate::data::authored_prs::snapshot::valid_repo;
use crate::data::authored_prs::verdicts::{is_full_sha, plain_text};
use crate::data::perri_decisions::post::ApiError;
use crate::data::perri_decisions::store::{NewDecision, ProposeError};
use crate::data::perri_decisions::{
    answers_offered, check_mapping, short, validate_draft, BatchLabel, Confidence, DecisionKind,
    DecisionPr, Engine, FindingCounts, InlineComment, Recommendation, ReviewDraft, ReviewEvent,
    Side, MAX_AUTHOR, MAX_BATCH, MAX_COUNT, MAX_REASONING, MAX_TITLE, MIN_BATCH, PERRI_RUN_TAG,
};
use crate::mcp::state::McpSharedState;

/// The tool that records a decision.
pub const PROPOSE_TOOL: &str = "perri.propose_decision";
/// The tool that lists decisions.
pub const LIST_TOOL: &str = "perri.list_decisions";

const SINGLE_ARGS: [&str; 9] = [
    "repo",
    "pr",
    "head_sha",
    "recommendation",
    "confidence",
    "checks_incomplete",
    "counts",
    "reasoning",
    "review",
];
const BATCH_ARGS: [&str; 5] = [
    "batch",
    "recommendation",
    "confidence",
    "checks_incomplete",
    "reasoning",
];

fn err(code: &str, detail: &str) -> Value {
    json!({ "error": code, "detail": detail })
}

fn invalid(detail: &str) -> Value {
    err("invalid_args", detail)
}

/// A PR named by the arguments.
struct Named {
    repo: String,
    number: u64,
    head_sha: String,
}

/// A proposal that passed shape and mapping checks.
struct Parsed {
    kind: DecisionKind,
    prs: Vec<Named>,
    recommendation: Recommendation,
    confidence: Confidence,
    checks_incomplete: bool,
    counts: FindingCounts,
    reasoning: String,
    draft: Option<ReviewDraft>,
    batch_label: Option<BatchLabel>,
}

fn closed(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), Value> {
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid("unknown argument"));
    }
    Ok(())
}

fn repo_arg(obj: &Map<String, Value>) -> Result<String, Value> {
    match obj.get("repo").and_then(Value::as_str) {
        Some(r) if valid_repo(r) => Ok(r.to_ascii_lowercase()),
        _ => Err(invalid("repo must be owner/name")),
    }
}

fn pr_arg(obj: &Map<String, Value>) -> Result<u64, Value> {
    match obj.get("pr").and_then(Value::as_u64) {
        Some(n) if n > 0 => Ok(n),
        _ => Err(invalid("pr must be a positive integer")),
    }
}

fn named(obj: &Map<String, Value>) -> Result<Named, Value> {
    let repo = repo_arg(obj)?;
    let number = pr_arg(obj)?;
    let head_sha = match obj.get("head_sha").and_then(Value::as_str) {
        Some(s) if is_full_sha(s) => s.to_owned(),
        _ => return Err(invalid("head_sha must be 40 lowercase hex digits")),
    };
    Ok(Named {
        repo,
        number,
        head_sha,
    })
}

fn counts(v: Option<&Value>) -> Result<FindingCounts, Value> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(FindingCounts::default());
    };
    let Some(obj) = v.as_object() else {
        return Err(invalid("counts must be an object"));
    };
    closed(obj, &["blocking", "minor", "nit"])?;
    let one = |k: &str| -> Result<u8, Value> {
        match obj.get(k) {
            None | Some(Value::Null) => Ok(0),
            Some(v) => match v.as_u64() {
                Some(n) if n <= u64::from(MAX_COUNT) => Ok(n as u8),
                _ => Err(invalid("each count must be an integer from 0 to 99")),
            },
        }
    };
    Ok(FindingCounts {
        blocking: one("blocking")?,
        minor: one("minor")?,
        nit: one("nit")?,
    })
}

fn inline_comment(c: &Value) -> Result<InlineComment, Value> {
    let Some(c) = c.as_object() else {
        return Err(invalid("each comment must be an object"));
    };
    closed(c, &["path", "line", "side", "body"])?;
    let path = match c.get("path").and_then(Value::as_str) {
        Some(p) => p.to_owned(),
        None => return Err(invalid("a comment needs a path")),
    };
    let line = match c.get("line").and_then(Value::as_u64) {
        Some(n) if n >= 1 && n <= u64::from(u32::MAX) => n as u32,
        _ => return Err(invalid("a comment line must be at least 1")),
    };
    let side = match c.get("side").and_then(Value::as_str) {
        Some("left") => Side::Left,
        Some("right") => Side::Right,
        _ => return Err(invalid("a comment side must be left or right")),
    };
    let body = match c.get("body").and_then(Value::as_str) {
        Some(b) => b.to_owned(),
        None => return Err(invalid("a comment needs a body")),
    };
    Ok(InlineComment {
        path,
        line,
        side,
        body,
    })
}

fn review(v: Option<&Value>) -> Result<Option<ReviewDraft>, Value> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(obj) = v.as_object() else {
        return Err(invalid("review must be an object"));
    };
    closed(obj, &["event", "body", "comments"])?;
    let event = match obj.get("event").and_then(Value::as_str) {
        Some("approve") => ReviewEvent::Approve,
        Some("request_changes") => ReviewEvent::RequestChanges,
        Some("comment") => {
            return Err(invalid(
                "a COMMENT review is not accepted: use approve with a body, or discuss",
            ))
        }
        _ => return Err(invalid("review.event must be approve or request_changes")),
    };
    let body = match obj.get("body") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(invalid("review.body must be a string")),
    };
    let comments = match obj.get("comments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(inline_comment)
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(invalid("review.comments must be an array")),
    };
    let draft = ReviewDraft {
        event,
        body,
        comments,
    };
    validate_draft(&draft).map_err(invalid)?;
    Ok(Some(draft))
}

/// Steps 1 and 2: shape and caps, then the mapping table.
fn parse(args: &Value) -> Result<Parsed, Value> {
    let Some(obj) = args.as_object() else {
        return Err(invalid("arguments must be an object"));
    };
    let is_batch = obj.contains_key("batch");
    closed(obj, if is_batch { &BATCH_ARGS } else { &SINGLE_ARGS })?;

    let (kind, prs, batch_label) = if is_batch {
        let Some(batch) = obj.get("batch").and_then(Value::as_object) else {
            return Err(invalid("batch must be an object"));
        };
        closed(batch, &["label", "members"])?;
        let label = match batch
            .get("label")
            .and_then(Value::as_str)
            .and_then(BatchLabel::parse)
        {
            Some(l) => l,
            None => {
                return Err(invalid(
                    "batch.label must be dependency_bumps, trivial_changes or clean_prs",
                ))
            }
        };
        let Some(members) = batch.get("members").and_then(Value::as_array) else {
            return Err(invalid("batch.members must be an array"));
        };
        if !(MIN_BATCH..=MAX_BATCH).contains(&members.len()) {
            return Err(invalid("a batch has 2 to 10 members"));
        }
        let mut prs: Vec<Named> = Vec::with_capacity(members.len());
        for m in members {
            let Some(m) = m.as_object() else {
                return Err(invalid("each batch member must be an object"));
            };
            closed(m, &["repo", "pr", "head_sha"])?;
            let n = named(m)?;
            if prs.iter().any(|p| p.repo == n.repo && p.number == n.number) {
                return Err(invalid("batch members must be distinct PRs"));
            }
            prs.push(n);
        }
        (DecisionKind::Batch, prs, Some(label))
    } else {
        (DecisionKind::Single, vec![named(obj)?], None)
    };

    let recommendation = match obj
        .get("recommendation")
        .and_then(Value::as_str)
        .and_then(Recommendation::parse)
    {
        Some(r) => r,
        None => {
            return Err(invalid(
                "recommendation must be approve, request_changes, comment, discuss or skip",
            ))
        }
    };
    // Required: a silent `high` would let auto mode post.
    let confidence = match obj
        .get("confidence")
        .and_then(Value::as_str)
        .and_then(Confidence::parse)
    {
        Some(c) => c,
        None => return Err(invalid("confidence is required: high, medium or low")),
    };
    let checks_incomplete = match obj.get("checks_incomplete") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(invalid("checks_incomplete must be a boolean")),
    };
    let counts = counts(obj.get("counts"))?;
    let reasoning = match obj.get("reasoning") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => {
            let plain = plain_text(s, usize::MAX);
            if plain.chars().count() > MAX_REASONING {
                return Err(invalid("reasoning is longer than 280 characters"));
            }
            plain.trim().to_owned()
        }
        Some(_) => return Err(invalid("reasoning must be a string")),
    };
    let draft = review(obj.get("review"))?;

    check_mapping(kind, recommendation, draft.as_ref()).map_err(invalid)?;

    Ok(Parsed {
        kind,
        prs,
        recommendation,
        confidence,
        checks_incomplete,
        counts,
        reasoning,
        draft,
        batch_label,
    })
}

fn engine_of(state: &McpSharedState) -> Option<std::sync::Arc<Engine>> {
    state
        .daemon
        .as_ref()?
        .session_mgr
        .lock()
        .unwrap()
        .perri_decisions()
}

/// Perri's headless run, when the daemon holds it.
pub(crate) fn runner_of(
    state: &McpSharedState,
) -> Option<std::sync::Arc<crate::perri_run::PerriRunner>> {
    state
        .daemon
        .as_ref()?
        .session_mgr
        .lock()
        .unwrap()
        .perri_run()
}

/// Handle `perri.run_queue` (the dispatch already refused every caller but
/// the run session; checked again here).
pub fn run_queue(state: &McpSharedState, pty_id: Option<&str>) -> Value {
    if pty_id != Some(PERRI_RUN_TAG) {
        return err(
            "not_allowed",
            "only Perri's run session may read the run's queue",
        );
    }
    let Some(runner) = runner_of(state) else {
        return err("not_supported", "Perri's runs are not on in this daemon");
    };
    match runner.run_queue() {
        Some(queue) => queue,
        None => err("no_run", "no run is active"),
    }
}

fn read_failure(e: ApiError) -> Value {
    match e {
        ApiError::RateLimited => err(
            "rate_limited",
            "GitHub is rate-limiting the daemon, so the PR could not be checked and nothing was \
             recorded; try again later",
        ),
        _ => err(
            "unreachable",
            "the PR could not be read from GitHub, so nothing was recorded; try again",
        ),
    }
}

/// Would the chat redactor change `s`?
fn looks_secret(s: &str) -> bool {
    crate::ipc::chat_safe::redact_text(s) != s
}

/// Handle `perri.propose_decision`.
pub async fn propose_decision(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    if pty_id != Some(PERRI_RUN_TAG) {
        return err(
            "not_allowed",
            "only Perri's run session may propose a decision",
        );
    }
    let p = match parse(args) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let Some(engine) = engine_of(state) else {
        return err(
            "not_supported",
            "Perri's decisions are not on in this daemon",
        );
    };

    // In a daemon that runs Perri's headless review, a proposal belongs to the
    // active run and names only PRs of its snapshot.
    let ticket = match runner_of(state) {
        None => None,
        Some(runner) => {
            let prs: Vec<(&str, u64)> = p.prs.iter().map(|n| (n.repo.as_str(), n.number)).collect();
            match runner.ticket(&prs) {
                Ok(ticket) => Some((runner, ticket)),
                Err(crate::perri_run::ProposeGate::NoRun) => {
                    return err("no_run", "no run is active, so nothing was recorded")
                }
                Err(crate::perri_run::ProposeGate::NotInRun) => {
                    return err(
                        "not_in_run",
                        "a PR is not in this run's list (perri.run_queue)",
                    )
                }
            }
        }
    };

    // 3. Each PR is an actionable row of the daemon's queue; the facts on the
    //    record come from there.
    let items: Vec<crate::data::perri_queue::PrQueueItem> = {
        let guard = state.perri_queue_rx.borrow();
        let Some(snap) = guard.as_ref() else {
            return err("not_in_queue", "a PR is not in Perri's queue on this Mac");
        };
        let mut items = Vec::with_capacity(p.prs.len());
        for n in &p.prs {
            match crate::data::perri_queue_native::find_actionable(snap, &n.repo, n.number) {
                Some(item) => items.push(item),
                None => return err("not_in_queue", "a PR is not in Perri's queue on this Mac"),
            }
        }
        items
    };

    // 4. Never the operator's own PR.
    let me = match engine.own_login().await {
        Ok(me) => me,
        Err(e) => return read_failure(e),
    };
    if items.iter().any(|i| i.author.eq_ignore_ascii_case(&me)) {
        return err(
            "own_pr",
            "a PR is the operator's own; it is never reviewed here",
        );
    }

    // 5. The head is live.
    for n in &p.prs {
        let live = match engine.live_pr(&n.repo, n.number).await {
            Ok(live) => live,
            Err(ApiError::NotFound) => {
                return err("pr_closed", "a PR is closed, merged or gone on GitHub")
            }
            Err(e) => return read_failure(e),
        };
        if !live.open {
            return err("pr_closed", "a PR is closed, merged or gone on GitHub");
        }
        if live.head_sha != n.head_sha {
            return err(
                "head_not_current",
                "a head_sha is not the PR's head on GitHub right now; review the current head",
            );
        }
    }

    // 7. The reasoning is stored redacted; the draft raw, flagged when the
    //    redactor would change any of it.
    let redacted = crate::ipc::chat_safe::redact_text(&p.reasoning);
    let reasoning_redacted = redacted != p.reasoning;
    let draft_secret = p.draft.as_ref().is_some_and(|d| {
        looks_secret(&d.body)
            || d.comments
                .iter()
                .any(|c| looks_secret(&c.body) || looks_secret(&c.path))
    });

    let prs: Vec<DecisionPr> = p
        .prs
        .iter()
        .zip(&items)
        .map(|(n, item)| DecisionPr {
            repo: n.repo.clone(),
            number: n.number,
            head_sha: n.head_sha.clone(),
            title: plain_text(&item.title, MAX_TITLE),
            author: plain_text(&item.author, MAX_AUTHOR),
            changed_lines: item.changed_lines,
            ci: item.ci_state,
            protected: engine.is_protected(&n.repo),
        })
        .collect();

    // 6. Duplicates are refused under the store's lock.
    let result = engine.store().propose(NewDecision {
        run_id: ticket.as_ref().map(|(_, t)| t.run_id.clone()),
        kind: p.kind,
        prs,
        recommendation: p.recommendation,
        confidence: p.confidence,
        checks_incomplete: p.checks_incomplete,
        denied_commands: ticket.as_ref().map_or(0, |(_, t)| t.denied_commands),
        draft_secret,
        counts: p.counts,
        reasoning: if reasoning_redacted {
            plain_text(&redacted, MAX_REASONING)
        } else {
            p.reasoning
        },
        reasoning_redacted,
        draft: p.draft,
        batch_label: p.batch_label,
    });
    if let (Ok(_), Some((runner, ticket))) = (&result, &ticket) {
        runner.proposed(ticket);
    }
    match result {
        Ok(d) => json!({
            "ok": true,
            "decision_id": d.id,
            "answers": answers_offered(&d),
        }),
        Err(ProposeError::Duplicate(existing)) => json!({
            "error": "duplicate",
            "detail": "a decision for this PR at this head is already waiting",
            "existing_id": existing,
        }),
        Err(ProposeError::SaveFailed) => err(
            "save_failed",
            "the decision could not be saved; nothing was recorded",
        ),
        Err(ProposeError::Invalid) => invalid("not a valid decision"),
        Err(ProposeError::Full) => err(
            "store_full",
            "too many decisions are waiting; answer or leave some first",
        ),
    }
}

/// May `pty_id` read the list: `perri-run`, the `perri` tag, or a registered
/// focus running Perri.
fn may_list(state: &McpSharedState, pty_id: Option<&str>) -> bool {
    match pty_id {
        Some(PERRI_RUN_TAG) | Some("perri") => true,
        Some(_) => state.daemon.as_ref().is_some_and(|daemon| {
            super::perri_verdict::registered_focus(daemon, pty_id)
                .is_some_and(|f| crate::ipc::peer::is_perri_agent(&f.agent_name))
        }),
        None => false,
    }
}

/// Handle `perri.list_decisions`.
pub fn list_decisions(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    if !may_list(state, pty_id) {
        return err("not_allowed", "only Perri may list her decisions");
    }
    let filter: Option<(String, u64)> = match args {
        Value::Null => None,
        Value::Object(obj) if obj.is_empty() => None,
        Value::Object(obj) => {
            if let Err(e) = closed(obj, &["repo", "pr"]) {
                return e;
            }
            let parsed = repo_arg(obj).and_then(|repo| Ok((repo, pr_arg(obj)?)));
            match parsed {
                Ok(filter) => Some(filter),
                Err(e) => return e,
            }
        }
        _ => return invalid("arguments must be an object"),
    };
    let Some(engine) = engine_of(state) else {
        return err(
            "not_supported",
            "Perri's decisions are not on in this daemon",
        );
    };
    let since = Utc::now() - Duration::days(7);
    let decisions: Vec<Value> = engine
        .store()
        .list()
        .into_iter()
        .filter(|d| d.created_at >= since)
        .filter(|d| {
            filter.as_ref().is_none_or(|(repo, number)| {
                d.prs.iter().any(|p| p.number == *number && p.repo == *repo)
            })
        })
        .map(|d| {
            let mut row = json!({
                "id": d.id,
                "kind": d.kind,
                "prs": d.prs.iter().map(|p| json!({
                    "repo": p.repo,
                    "pr": p.number,
                    "head": short(&p.head_sha),
                })).collect::<Vec<_>>(),
                "recommendation": d.recommendation,
                "state": d.state,
            });
            if let Some(a) = &d.answered {
                row["answered"] = json!({
                    "by": { "kind": a.by.kind, "name": a.by.name },
                    "answer": a.answer,
                });
            }
            row
        })
        .collect();
    json!({ "decisions": decisions })
}
