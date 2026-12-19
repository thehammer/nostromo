//! Perri-scoped MCP tool handlers.
//!
//! ## Tools
//! - `perri.list_pr_queue({ include_hidden? })` — the rows in Needs you from
//!   `perri_queue_rx`, or every row with `include_hidden`
//! - `perri.get_current_pr({ view_id? })` — the *calling focus's* PR snapshot
//! - `perri.get_state({ view_id? })` — composite
//!   `{ queue, current_pr, other_focuses, stale }`
//!
//! `list_pr_queue` takes no focus: the queue is fleet-wide and every focus
//! sees the same one (W7 — D9). Only "the PR under review" is per-focus.
//!
//! `selected_index` is intentionally not a field of `get_state()` — see the
//! doc comment on [`get_state`]. It's exposed through the dedicated
//! `perri.get_selected_index` / `perri.set_selected_index` tools in
//! [`super::perri_mutators`] instead.

use serde_json::{json, Value};

use chrono::{DateTime, Utc};

use crate::data::perri_curation::{QueueCuration, QueueGroup, QueueReason, SetBy};
use crate::data::perri_queue::{AbsentReason, PrQueueItem};
use crate::mcp::state::McpSharedState;

/// The groups, in the fixed order the list and the pane show them.
pub const GROUP_ORDER: [QueueGroup; 8] = [
    QueueGroup::NeedsYou,
    QueueGroup::BumpsReady,
    QueueGroup::AwaitingAuthor,
    QueueGroup::ApprovedReplies,
    QueueGroup::Held,
    QueueGroup::Deferred,
    QueueGroup::Ignored,
    QueueGroup::CiNotReady,
];

/// A group's wire word.
pub fn group_word(group: QueueGroup) -> &'static str {
    match group {
        QueueGroup::NeedsYou | QueueGroup::Unknown => "needs_you",
        QueueGroup::BumpsReady => "bumps_ready",
        QueueGroup::AwaitingAuthor => "awaiting_author",
        QueueGroup::ApprovedReplies => "approved_replies",
        QueueGroup::Held => "held",
        QueueGroup::Deferred => "deferred",
        QueueGroup::Ignored => "ignored",
        QueueGroup::CiNotReady => "ci_not_ready",
    }
}

/// The chip in words, the `reason` of an automatic hidden row (a manual state
/// carries the note its author typed).
fn chip_words(chip: QueueReason) -> &'static str {
    match chip {
        QueueReason::WaitingChangesRequested => "waiting on the author after your changes request",
        QueueReason::WaitingCommented => "waiting on the author after your comment",
        QueueReason::AuthorReplied => "approved at this head; the author has replied since",
        QueueReason::HeldRuleMajor => "major version bump, held by rule",
        QueueReason::HeldRuleActions => "GitHub Actions bump, held by rule",
        QueueReason::HeldRuleOurCommits => "has our commits: needs someone else's approval",
        QueueReason::HeldRuleUnknownUpdate => "unknown kind of update, held by rule",
        QueueReason::NewTargetVersion => "the bump's target version changed since it was held",
        QueueReason::ChecksFailing => "checks failing",
        QueueReason::ChecksRunning => "checks running",
        QueueReason::ManualHold => "held",
        QueueReason::ManualDefer => "deferred",
        QueueReason::ManualIgnore => "ignored",
        _ => "not ready for you yet",
    }
}

fn is_hidden_group(group: QueueGroup) -> bool {
    matches!(
        group,
        QueueGroup::AwaitingAuthor
            | QueueGroup::ApprovedReplies
            | QueueGroup::Held
            | QueueGroup::Deferred
            | QueueGroup::Ignored
            | QueueGroup::CiNotReady
    )
}

/// One row as the MCP tools and the `pr_list` pane carry it.
///
/// The queue item's own serialisation is the base; `reason` (the chip enum
/// there) moves to `chip`, and the `hidden` and `dependabot` facts are
/// flattened onto the row.
///
/// An automatic row (waiting on the author, checks not ready, held by rule)
/// has no person's note: its `set_by` is the rule and its `set_at` is when the
/// queue last placed it (`placed_at`, the snapshot's own time), so every hidden
/// row says who and when.
fn row_json(item: &PrQueueItem, placed_at: Option<DateTime<Utc>>) -> Value {
    let mut row = serde_json::to_value(item).unwrap_or(Value::Null);
    let Some(map) = row.as_object_mut() else {
        return row;
    };
    map.remove("reason");
    map.remove("hidden");
    map.remove("dependabot");
    let group = item.group.unwrap_or_default();
    map.insert("group".into(), json!(group_word(group)));
    if let Some(chip) = item.reason {
        map.insert("chip".into(), json!(chip));
    }
    if is_hidden_group(group) {
        map.insert("reason_code".into(), json!(group_word(group)));
        let facts = item.hidden.as_ref();
        let typed = facts.map(|h| h.reason.as_str()).filter(|r| !r.is_empty());
        let words = typed
            .map(str::to_owned)
            .unwrap_or_else(|| chip_words(item.reason.unwrap_or_default()).to_owned());
        map.insert("reason".into(), json!(words));
        if facts.is_none_or(|h| h.set_at.is_none()) && placed_at.is_some() {
            map.insert("set_by".into(), json!(SetBy::rule()));
            map.insert("set_at".into(), json!(placed_at));
        }
        if let Some(h) = facts {
            map.insert("state".into(), json!(h.state.word()));
            map.insert("set_by".into(), json!(h.set_by));
            for (key, value) in [
                ("set_at", json!(h.set_at)),
                ("deferred_to", json!(h.deferred_to)),
                ("until", json!(h.until)),
            ] {
                if !value.is_null() {
                    map.insert(key.into(), value);
                }
            }
            if !h.resurface_on.is_empty() {
                map.insert("resurface_on".into(), json!(h.resurface_on));
            }
        }
    }
    if let Some(d) = &item.dependabot {
        if let Some(t) = d.update_type {
            map.insert("update_type".into(), json!(t));
        }
        map.insert("ecosystem".into(), json!(d.ecosystem));
        if d.batch_ready {
            map.insert("batch_ready".into(), json!(true));
        }
    }
    row
}

/// Every row the queue holds, in the fixed group order and, within a group, the
/// queue's own order.  A row with no group (an older source) or one this build
/// cannot place counts as `needs_you`: unknown is shown.
///
/// This is what the pane's `pr_list` source carries: the pane keeps every row.
pub(crate) fn all_rows(state: &McpSharedState) -> Vec<Value> {
    let guard = state.perri_queue_rx.borrow();
    let Some(snap) = guard.as_ref() else {
        return Vec::new();
    };
    let mut rows: Vec<&PrQueueItem> = snap.items.iter().chain(&snap.hidden).collect();
    let rank = |i: &PrQueueItem| {
        let g = i.group.unwrap_or_default();
        GROUP_ORDER.iter().position(|o| *o == g).unwrap_or_default()
    };
    rows.sort_by_key(|i| rank(i));
    let placed_at = snap.generated_at;
    rows.into_iter().map(|r| row_json(r, placed_at)).collect()
}

/// The queue's counts and revision, when it has published one.
pub(crate) fn curation(state: &McpSharedState) -> Option<QueueCuration> {
    state
        .perri_queue_rx
        .borrow()
        .as_ref()
        .and_then(|s| s.curation)
}

/// The rows that need the operator: what Perri's session works from.
fn needs_you_rows(state: &McpSharedState) -> Vec<Value> {
    all_rows(state)
        .into_iter()
        .filter(|r| r["group"] == "needs_you")
        .collect()
}

/// Handle `perri.list_pr_queue({ include_hidden? })`.
///
/// By default only the rows in **Needs you**, in the pane's order; with
/// `include_hidden: true`, every row in the fixed group order.  Each row
/// carries its `group`, its `chip`, and, on a hidden row, `reason_code`,
/// `reason`, `set_by`, `set_at`, `deferred_to`, `until` and `resurface_on`.
/// `[]` when no snapshot is available yet.  An unknown argument is
/// `invalid_args`.
pub fn list_pr_queue(state: &McpSharedState, args: &Value) -> Value {
    let include_hidden = match args {
        Value::Null => false,
        Value::Object(map) => {
            if map.keys().any(|k| k != "include_hidden") {
                return json!({ "error": "invalid_args", "detail": "unknown argument" });
            }
            match map.get("include_hidden") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => {
                    return json!({
                        "error": "invalid_args",
                        "detail": "include_hidden must be a boolean"
                    })
                }
            }
        }
        _ => return json!({ "error": "invalid_args", "detail": "arguments must be an object" }),
    };
    Value::Array(if include_hidden {
        all_rows(state)
    } else {
        needs_you_rows(state)
    })
}

/// Where `perri.load_pr`'s PR stands in the queue: `{ group }` when it is
/// listed, else `{ absent: "approved_at_head" | "not_listed" }`, with the
/// operator's last verdict when it is known.  `None` when the ledger does not
/// know the PR.
pub(crate) fn queue_status(state: &McpSharedState, repo: &str, number: u64) -> Option<Value> {
    let guard = state.perri_queue_rx.borrow();
    let snap = guard.as_ref()?;
    let same = |r: &str, n: u64| n == number && r.eq_ignore_ascii_case(repo);
    if let Some(item) = snap
        .items
        .iter()
        .chain(&snap.hidden)
        .find(|i| same(&i.repo, i.number))
    {
        return Some(json!({
            "group": group_word(item.group.unwrap_or_default()),
            "my_last_verdict": item.my_last_verdict,
            "my_last_reviewed_head": item.my_last_reviewed_head,
        }));
    }
    let u = snap.unlisted.iter().find(|u| same(&u.repo, u.number))?;
    Some(json!({
        "absent": match u.absent {
            AbsentReason::ApprovedAtHead => "approved_at_head",
            AbsentReason::NotListed => "not_listed",
        },
        "my_last_verdict": u.my_last_verdict,
        "my_last_reviewed_head": u.my_last_reviewed_head,
    }))
}

/// Handle `perri.get_current_pr({ view_id? })`.
///
/// Returns the calling focus's `PrSnapshot` as JSON, or `null` when that
/// focus has no PR under review (W7 — D3). Never another focus's: before W7
/// there was one machine-wide answer, and a focus that had picked up nothing
/// still got whatever some other focus was reviewing.
pub fn get_current_pr(state: &McpSharedState, tag: Option<&str>) -> Value {
    match state.pr_for(tag) {
        Some(snap) => serde_json::to_value(&*snap).unwrap_or_else(
            |e| json!({ "error": "serialization_failed", "detail": e.to_string() }),
        ),
        None => Value::Null,
    }
}

/// Handle `perri.get_state({ view_id? })`.
///
/// Returns `{ queue: [...], queue_revision, counts, current_pr: {...}|null,
/// other_focuses: [...], stale: bool, current_pin: {repo, number}|null }`.
/// `queue` is the Needs you list; `counts` has the seven group keys (all zero,
/// and `queue_revision` null, until the queue has published).
///
/// - `current_pr` is **this focus's** PR under review.
/// - `other_focuses` is every *other* focus that has one, as
///   `{ tag, repo, number }`. Isolation would otherwise lose the one thing the
///   old global slot did well: always knowing what the machine as a whole was
///   reviewing. Sorted by tag so the answer is stable between calls.
/// - `queue` stays fleet-wide and identical for every focus (D9). One set of
///   open PRs exists; splitting it per focus would be a different product.
///
/// Both `current_pr` and `other_focuses` are **always present**, explicitly
/// empty (`null` / `[]`) rather than absent — an absent key reads as "this
/// daemon doesn't support it", which is a different and wrong answer.
///
/// `review_rules` is the rule path's closed health fact (always present; the
/// default when the queue has not published): `state` (`not_checked` | `ok` |
/// `degraded`), `rules_unreadable`, `teams_unreadable`, `last_failure`
/// (an object: `rules`, `membership`, `reviews`, `search`), `approved_search`,
/// `truncated`, `deferred`, `budget_paused`. Enums, flags and counts only.
///
/// `selected_index` is deliberately not included here: this handler is
/// synchronous and the selected index lives behind the daemon backend — adding
/// the key here would make the response shape differ by host, which is worse
/// for callers than not having it. Use `perri.get_selected_index` instead.
///
/// `current_pin` (W5 — current-pr-collision) is this focus's same pin in the
/// terse `{repo, number}` shape, via the same
/// [`crate::mcp::tools::apply_layout::pin_for_request`] accessor
/// `nostromo.show`'s error decoration uses — already what an agent reaches
/// for here, so it costs nothing to make the answer complete without needing
/// to know to ask separately. Always a present key, explicit `null` rather
/// than omitted, when this focus has nothing pinned. Since W7 it is keyed on
/// `tag`, so it and `current_pr` can never name two different PRs.
pub fn get_state(state: &McpSharedState, tag: Option<&str>) -> Value {
    let queue = Value::Array(needs_you_rows(state));
    let curation = curation(state);
    let current_pr = get_current_pr(state, tag);
    let other_focuses: Vec<Value> = state
        .all_prs()
        .into_iter()
        .filter(|(other, _)| Some(other.as_str()) != tag)
        .filter_map(|(other, snap)| {
            // A snapshot mid-fetch can carry a repo with no number yet, and
            // half a PR identity is not one to report to another focus.
            let number = snap.pr_number?;
            Some(json!({ "tag": other, "repo": snap.repo, "number": number }))
        })
        .collect();
    let stale = state
        .perri_queue_rx
        .borrow()
        .as_ref()
        .map(|s| s.stale)
        .unwrap_or(false);
    let current_pin =
        crate::mcp::tools::apply_layout::pin_for_request(state, tag).map(|p| p.wire());
    // Enums and counts only; the default when the queue has not published yet.
    let review_rules = state
        .perri_queue_rx
        .borrow()
        .as_ref()
        .map(|s| s.review_rules.clone())
        .unwrap_or_default();
    let c = curation.map(|c| c.counts).unwrap_or_default();
    let counts = json!({
        "needs_you": c.needs_you,
        "bumps_ready": c.bumps_ready,
        "awaiting_author": c.awaiting_author,
        "approved_replies": c.approved_replies,
        "held": c.held,
        "deferred": c.deferred,
        "ignored": c.ignored,
        "ci_not_ready": c.ci_not_ready,
    });
    json!({
        "queue": queue,
        "current_pr": current_pr,
        "other_focuses": other_focuses,
        "stale": stale,
        "current_pin": current_pin,
        "review_rules": review_rules,
        "queue_revision": curation.map(|c| c.revision),
        "counts": counts,
        // selected_index omitted until Phase 3 (view-state plumbing)
    })
}

// ── tests ────────────────────────────────────────────────────────────────────
//
// W5 (current-pr-collision) gave `get_state` a `tag` parameter and a
// `current_pin` key, present-and-explicit-null when nothing is pinned so a
// caller can tell "checked, nothing pinned" from "this daemon predates the
// field" (a regression to omitting the key entirely is caught by asserting
// `.get("current_pin").is_some()` in addition to the value). W7 made that
// `tag` load-bearing: the pin these tests seed belongs to one named focus.

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal `McpSharedState` for `perri.rs`'s handlers — these only ever
    /// read `perri_pr_rx`/`perri_queue_rx`, so `McpSharedState::for_test`
    /// (no daemon backend, no pane registry) is enough; no need for the
    /// heavier `make_state()` other tool modules build for the full
    /// pane-registry machinery.
    /// `snap` is published as **`"perri"`'s** PR under review (W7): the pin is
    /// per-focus, so every assertion below reads it back with the same tag.
    fn state_with_pr(snap: Option<crate::data::perri_pr::PrSnapshot>) -> McpSharedState {
        let state = McpSharedState::for_test();
        if let Some(snap) = snap {
            state.set_pr_for("perri", snap);
        }
        state
    }

    fn full_pr_snapshot() -> crate::data::perri_pr::PrSnapshot {
        serde_json::from_value(json!({
            "pr_number": 42, "repo": "acme/web", "title": "Add widget",
            "author": "alice", "url": "https://example.com", "diff": "",
            "stale": false, "error": null, "head_sha": "abc123"
        }))
        .unwrap()
    }

    use crate::data::perri_curation::{
        DependabotFacts, Ecosystem, ManualState, QueueCounts, QueueCuration, QueueGroup,
        QueueReason, SetBy, UpdateType,
    };
    use crate::data::perri_queue::{HiddenFacts, PrQueueItem, PrQueueSnapshot};

    fn row(number: u64, group: QueueGroup) -> PrQueueItem {
        PrQueueItem {
            repo: "acme/web".into(),
            number,
            group: Some(group),
            ..Default::default()
        }
    }

    /// A state whose queue has published `snap`.
    fn state_with_queue(snap: PrQueueSnapshot) -> McpSharedState {
        let mut state = McpSharedState::for_test();
        let (_tx, rx) = tokio::sync::watch::channel(Some(snap));
        state.perri_queue_rx = rx;
        state
    }

    fn numbers_and_groups(out: &Value) -> Vec<(u64, String)> {
        out.as_array()
            .expect("an array of rows")
            .iter()
            .map(|r| {
                (
                    r["number"].as_u64().unwrap(),
                    r["group"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    /// Two rows the operator is asked about (one in Needs you, one a ready
    /// bump) and six the queue keeps out of sight, given out of order.
    fn mixed_snapshot() -> PrQueueSnapshot {
        PrQueueSnapshot {
            items: vec![row(1, QueueGroup::NeedsYou), row(2, QueueGroup::BumpsReady)],
            hidden: vec![
                row(3, QueueGroup::Ignored),
                row(4, QueueGroup::AwaitingAuthor),
                row(5, QueueGroup::CiNotReady),
                row(6, QueueGroup::Held),
                row(7, QueueGroup::Deferred),
                row(8, QueueGroup::ApprovedReplies),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn list_pr_queue_by_default_returns_only_the_rows_in_needs_you() {
        let state = state_with_queue(mixed_snapshot());
        for args in [Value::Null, json!({}), json!({ "include_hidden": false })] {
            let out = list_pr_queue(&state, &args);
            assert_eq!(
                numbers_and_groups(&out),
                [(1, "needs_you".to_owned())],
                "args {args}"
            );
        }
    }

    #[test]
    fn list_pr_queue_with_include_hidden_returns_every_row_in_the_fixed_group_order() {
        let state = state_with_queue(mixed_snapshot());
        let out = list_pr_queue(&state, &json!({ "include_hidden": true }));
        let seen: Vec<(u64, &str)> = out
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["number"].as_u64().unwrap(), r["group"].as_str().unwrap()))
            .collect();
        assert_eq!(
            seen,
            [
                (1, "needs_you"),
                (2, "bumps_ready"),
                (4, "awaiting_author"),
                (8, "approved_replies"),
                (6, "held"),
                (7, "deferred"),
                (3, "ignored"),
                (5, "ci_not_ready"),
            ]
        );
    }

    #[test]
    fn a_row_with_no_group_is_shown_in_needs_you_by_default() {
        // An older source publishes rows with no group: unknown is shown.
        let snap = PrQueueSnapshot {
            items: vec![PrQueueItem {
                repo: "acme/web".into(),
                number: 9,
                ..Default::default()
            }],
            ..Default::default()
        };
        let state = state_with_queue(snap);
        let out = list_pr_queue(&state, &Value::Null);
        assert_eq!(numbers_and_groups(&out), [(9, "needs_you".to_owned())]);
    }

    #[test]
    fn list_pr_queue_refuses_an_unknown_argument() {
        let state = state_with_queue(mixed_snapshot());
        let out = list_pr_queue(&state, &json!({ "include_everything": true }));
        assert_eq!(out["error"], "invalid_args", "{out}");
        let out = list_pr_queue(&state, &json!({ "include_hidden": true, "bogus": 1 }));
        assert_eq!(out["error"], "invalid_args", "{out}");
    }

    #[test]
    fn get_state_before_the_queue_publishes_has_zero_counts_and_a_null_revision() {
        let state = McpSharedState::for_test();
        let out = get_state(&state, Some("perri"));
        assert!(
            out.get("queue_revision").is_some(),
            "queue_revision is a present key"
        );
        assert_eq!(out["queue_revision"], Value::Null);
        let counts = out["counts"].as_object().expect("counts is an object");
        let mut keys: Vec<&str> = counts.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "approved_replies",
                "awaiting_author",
                "bumps_ready",
                "ci_not_ready",
                "deferred",
                "held",
                "ignored",
                "needs_you"
            ]
        );
        assert!(counts.values().all(|v| *v == json!(0)), "{counts:?}");
        assert_eq!(out["queue"], json!([]));
    }

    #[test]
    fn get_state_after_a_publish_carries_the_revision_and_counts_and_the_needs_you_list() {
        let mut snap = mixed_snapshot();
        snap.curation = Some(QueueCuration {
            revision: 12,
            counts: QueueCounts {
                needs_you: 1,
                bumps_ready: 1,
                awaiting_author: 1,
                approved_replies: 1,
                held: 1,
                deferred: 1,
                ignored: 1,
                ci_not_ready: 1,
            },
            import_notice: None,
            store: Default::default(),
            mirror: Default::default(),
        });
        let state = state_with_queue(snap);
        let out = get_state(&state, Some("perri"));
        assert_eq!(out["queue_revision"], 12);
        assert_eq!(
            out["counts"],
            json!({
                "needs_you": 1, "bumps_ready": 1, "awaiting_author": 1,
                "approved_replies": 1, "held": 1, "deferred": 1, "ignored": 1, "ci_not_ready": 1
            })
        );
        assert_eq!(
            numbers_and_groups(&out["queue"]),
            [(1, "needs_you".to_owned())],
            "queue is the Needs you list, as the tool returns it by default"
        );
    }

    #[test]
    fn an_automatic_hidden_row_says_why_in_words_from_its_chip() {
        let mut waiting = row(4, QueueGroup::AwaitingAuthor);
        waiting.reason = Some(QueueReason::WaitingChangesRequested);
        let mut checks = row(5, QueueGroup::CiNotReady);
        checks.reason = Some(QueueReason::ChecksFailing);
        let state = state_with_queue(PrQueueSnapshot {
            hidden: vec![waiting, checks],
            ..Default::default()
        });
        let out = list_pr_queue(&state, &json!({ "include_hidden": true }));
        let rows = out.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for r in rows {
            assert!(
                r["reason"].as_str().is_some_and(|s| !s.is_empty()),
                "a hidden row always says why: {r}"
            );
            assert_eq!(r["reason_code"], r["group"]);
        }
        assert_eq!(rows[0]["chip"], "waiting_changes_requested");
        assert_eq!(rows[1]["chip"], "checks_failing");
    }

    #[test]
    fn an_approved_replies_row_is_hidden_by_default_and_says_why() {
        let mut replied = row(8, QueueGroup::ApprovedReplies);
        replied.reason = Some(QueueReason::AuthorReplied);
        let state = state_with_queue(PrQueueSnapshot {
            items: vec![row(1, QueueGroup::NeedsYou)],
            hidden: vec![replied],
            ..Default::default()
        });
        let default = list_pr_queue(&state, &Value::Null);
        assert_eq!(numbers_and_groups(&default), [(1, "needs_you".to_owned())]);
        let out = list_pr_queue(&state, &json!({ "include_hidden": true }));
        let r = &out.as_array().unwrap()[1];
        assert_eq!(r["group"], "approved_replies");
        assert_eq!(r["reason_code"], "approved_replies");
        assert_eq!(r["chip"], "author_replied");
        assert!(r["reason"].as_str().is_some_and(|s| !s.is_empty()), "{r}");
    }

    #[test]
    fn a_manual_hidden_row_carries_the_typed_note_who_set_it_and_when() {
        let set_at = chrono::DateTime::parse_from_rfc3339("2026-12-15T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut ignored = row(3, QueueGroup::Ignored);
        ignored.reason = Some(QueueReason::ManualIgnore);
        ignored.hidden = Some(HiddenFacts {
            state: ManualState::Ignored,
            reason: "not my area".into(),
            set_by: SetBy::perri("perri-main"),
            set_at: Some(set_at),
            ..Default::default()
        });
        let state = state_with_queue(PrQueueSnapshot {
            hidden: vec![ignored],
            ..Default::default()
        });
        let out = list_pr_queue(&state, &json!({ "include_hidden": true }));
        let r = &out.as_array().unwrap()[0];
        assert_eq!(r["reason"], "not my area", "the typed note, not the chip");
        assert_eq!(r["reason_code"], "ignored");
        assert_eq!(r["state"], "ignored");
        assert_eq!(
            r["set_by"],
            json!({ "kind": "perri", "label": "perri-main" })
        );
        assert_eq!(r["set_at"], "2026-12-15T10:00:00Z");
    }

    #[test]
    fn a_row_held_by_rule_says_why_and_that_a_rule_held_it() {
        let mut held = row(6, QueueGroup::Held);
        held.reason = Some(QueueReason::HeldRuleMajor);
        held.hidden = Some(HiddenFacts {
            state: ManualState::Held,
            set_by: SetBy::rule(),
            ..Default::default()
        });
        let state = state_with_queue(PrQueueSnapshot {
            hidden: vec![held],
            ..Default::default()
        });
        let out = list_pr_queue(&state, &json!({ "include_hidden": true }));
        let r = &out.as_array().unwrap()[0];
        assert!(r["reason"].as_str().is_some_and(|s| !s.is_empty()), "{r}");
        assert_eq!(r["set_by"]["kind"], "rule");
    }

    #[test]
    fn a_dependabot_row_carries_the_bumps_size_ecosystem_and_batch_readiness() {
        let mut bump = row(8, QueueGroup::BumpsReady);
        bump.reason = Some(QueueReason::BumpReady);
        bump.dependabot = Some(DependabotFacts {
            update_type: Some(UpdateType::Minor),
            ecosystem: Ecosystem::Npm,
            batch_ready: true,
            ..Default::default()
        });
        let mut major = row(9, QueueGroup::Held);
        major.dependabot = Some(DependabotFacts {
            update_type: Some(UpdateType::Major),
            ecosystem: Ecosystem::Actions,
            ..Default::default()
        });
        let plain = row(10, QueueGroup::NeedsYou);
        let state = state_with_queue(PrQueueSnapshot {
            items: vec![plain, bump],
            hidden: vec![major],
            ..Default::default()
        });
        let out = list_pr_queue(&state, &json!({ "include_hidden": true }));
        let by_number = |n: u64| {
            out.as_array()
                .unwrap()
                .iter()
                .find(|r| r["number"] == n)
                .unwrap()
                .clone()
        };
        let ready = by_number(8);
        assert_eq!(ready["update_type"], "minor");
        assert_eq!(ready["ecosystem"], "npm");
        assert_eq!(ready["batch_ready"], true);
        let held = by_number(9);
        assert_eq!(held["update_type"], "major");
        assert_eq!(held["ecosystem"], "actions");
        assert_ne!(held["batch_ready"], json!(true));
        let human = by_number(10);
        assert!(human.get("update_type").is_none(), "{human}");
        assert!(human.get("ecosystem").is_none(), "{human}");
    }

    #[test]
    fn queue_status_reports_a_listed_prs_group_and_an_unlisted_prs_reason() {
        use crate::data::perri_curation::MyVerdict;
        use crate::data::perri_queue::{AbsentReason, UnlistedPr};
        let mut listed = row(1, QueueGroup::NeedsYou);
        listed.my_last_verdict = Some(MyVerdict::Commented);
        let state = state_with_queue(PrQueueSnapshot {
            items: vec![listed, row(2, QueueGroup::Ignored)],
            unlisted: vec![
                UnlistedPr {
                    repo: "acme/web".into(),
                    number: 20,
                    absent: AbsentReason::ApprovedAtHead,
                    my_last_verdict: Some(MyVerdict::Approved),
                    my_last_reviewed_head: Some("abc".into()),
                },
                UnlistedPr {
                    repo: "acme/web".into(),
                    number: 21,
                    absent: AbsentReason::NotListed,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let s = queue_status(&state, "acme/web", 1).unwrap();
        assert_eq!(s["group"], "needs_you");
        assert_eq!(s["my_last_verdict"], "commented");
        let s = queue_status(&state, "ACME/web", 2).unwrap();
        assert_eq!(s["group"], "ignored", "the repo is matched without case");
        let s = queue_status(&state, "acme/web", 20).unwrap();
        assert_eq!(s["absent"], "approved_at_head");
        assert_eq!(s["my_last_verdict"], "approved");
        assert_eq!(s["my_last_reviewed_head"], "abc");
        let s = queue_status(&state, "acme/web", 21).unwrap();
        assert_eq!(s["absent"], "not_listed");
        assert!(s.get("group").is_none());
        assert!(
            queue_status(&state, "acme/web", 999).is_none(),
            "a PR the ledger does not know has no status"
        );
        assert!(
            queue_status(&McpSharedState::for_test(), "acme/web", 1).is_none(),
            "before the queue publishes there is nothing to say"
        );
    }

    #[test]
    fn get_state_current_pin_reflects_a_fully_loaded_pr() {
        let state = state_with_pr(Some(full_pr_snapshot()));
        let out = get_state(&state, Some("perri"));
        assert_eq!(
            out["current_pin"],
            json!({ "repo": "acme/web", "number": 42 })
        );
    }

    #[test]
    fn get_state_current_pin_is_explicit_null_with_no_snapshot_at_all() {
        let state = state_with_pr(None);
        let out = get_state(&state, Some("perri"));
        assert!(
            out.get("current_pin").is_some(),
            "current_pin must be a present key, not omitted, when nothing is pinned"
        );
        assert_eq!(out["current_pin"], Value::Null);
    }

    #[test]
    fn get_state_current_pin_is_explicit_null_when_the_snapshot_describes_no_pr_under_review() {
        let snap: crate::data::perri_pr::PrSnapshot = serde_json::from_value(json!({
            "pr_number": null, "repo": "acme/web", "title": "",
            "author": "", "url": "", "diff": "",
            "stale": false, "error": null
        }))
        .unwrap();
        let state = state_with_pr(Some(snap));
        let out = get_state(&state, Some("perri"));
        assert!(out.get("current_pin").is_some());
        assert_eq!(out["current_pin"], Value::Null);
    }
}
