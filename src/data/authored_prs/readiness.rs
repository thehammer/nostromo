//! Is a pull request ready to merge? Pure, judged from one GraphQL answer.
//!
//! The signal is GitHub's own `mergeStateStatus`, checked against the names of
//! the required checks read from the base branch: a required check can be
//! missing from the rollup altogether, so "every reported required check
//! passed" is not one. Review state and Perri's verdict are never inputs,
//! except that an outstanding required review may explain a `BLOCKED`, and
//! only when nothing else can. See
//! `docs/authored-prs.md`.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};

use super::classify::{classify, RawContext, RawPr};
use super::snapshot::ChecksState;
use super::verdicts::is_full_sha;

/// With no required check, a workflow that has not reported may not have
/// started until the newest commit is this old.
const NO_CHECKS_GRACE_MIN: i64 = 5;

/// The ruleset rule types that cannot be what blocks a PR a review rule
/// already explains.
const EXPLAINABLE_RULES: [&str; 7] = [
    "PULL_REQUEST",
    "REQUIRED_STATUS_CHECKS",
    "MERGE_QUEUE",
    "REQUIRED_LINEAR_HISTORY",
    "NON_FAST_FORWARD",
    "DELETION",
    "CREATION",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Ready {
        none_required: bool,
        review_blocks: bool,
    },
    /// Could become ready with no push: read it again on the pending tick.
    Unsettled,
    NotReady,
}

const PLAIN_READY: Readiness = Readiness::Ready {
    none_required: false,
    review_blocks: false,
};

/// What `pr` (as read at `now`) says about merging it. First match wins.
pub fn readiness(pr: &RawPr, now: DateTime<Utc>) -> Readiness {
    let open = pr.state.eq_ignore_ascii_case("OPEN") && !pr.merged;
    let queued = pr.is_in_merge_queue || pr.merge_queue_entry.is_some();
    if !open || pr.is_draft || queued || !is_full_sha(&pr.head_ref_oid) {
        return Readiness::NotReady;
    }
    let mergeable = pr.mergeable.as_str();
    let state = pr.merge_state_status.as_str();
    if mergeable == "CONFLICTING" || matches!(state, "DIRTY" | "BEHIND" | "DRAFT") {
        return Readiness::NotReady;
    }
    // Never announce on unknown.
    if mergeable != "MERGEABLE" || !matches!(state, "CLEAN" | "UNSTABLE" | "HAS_HOOKS" | "BLOCKED")
    {
        return Readiness::Unsettled;
    }
    let required = required_checks(pr);
    if state != "BLOCKED" {
        // GitHub itself says the required checks are satisfied.
        return match &required {
            Some(names) if !names.is_empty() => PLAIN_READY,
            _ => no_required_rule(pr, now, required.is_some()),
        };
    }
    let Some(names) = required else {
        return Readiness::NotReady;
    };
    let passed = if names.is_empty() {
        no_required_rule(pr, now, true)
    } else {
        required_passed(pr, &names)
    };
    match passed {
        Readiness::Ready { none_required, .. } if review_explains_block(pr) => Readiness::Ready {
            none_required,
            review_blocks: true,
        },
        Readiness::Ready { .. } => Readiness::NotReady,
        other => other,
    }
}

/// The names of the required checks: classic protection, the ref's update rule
/// and every ruleset. `None` when they could not all be read.
fn required_checks(pr: &RawPr) -> Option<BTreeSet<&str>> {
    if pr.required_unreadable {
        return None;
    }
    let base = pr.base_ref.as_ref()?;
    // `refUpdateRule` alone says there is a rule whose contexts we cannot see.
    if base.ref_update_rule.is_some() && base.branch_protection_rule.is_none() {
        return None;
    }
    let rules = base.rules.as_ref()?;
    if rules.total_count as usize > rules.nodes.len() {
        return None;
    }
    let mut names = BTreeSet::new();
    let classic = base
        .branch_protection_rule
        .as_ref()
        .filter(|r| r.requires_status_checks)
        .and_then(|r| r.required_status_check_contexts.as_ref());
    let update = base
        .ref_update_rule
        .as_ref()
        .and_then(|r| r.required_status_check_contexts.as_ref());
    for contexts in [classic, update].into_iter().flatten() {
        names.extend(contexts.iter().flatten().map(String::as_str));
    }
    for rule in &rules.nodes {
        if rule.kind == "REQUIRED_STATUS_CHECKS" {
            let checks = rule.parameters.as_ref()?.required_status_checks.as_ref()?;
            names.extend(checks.iter().map(|c| c.context.as_str()));
        }
    }
    Some(names)
}

/// No required check: ready when nothing is pending and nothing failed.
/// `readable`: the empty set was really read, so it may be said.
fn no_required_rule(pr: &RawPr, now: DateTime<Utc>, readable: bool) -> Readiness {
    let checks = classify(pr).checks;
    if checks.state == ChecksState::Failing {
        return Readiness::NotReady;
    }
    if checks.state == ChecksState::Pending || checks.pending > 0 {
        return Readiness::Unsettled;
    }
    // One early check that passed says nothing about the workflows that have
    // not registered yet.
    let settled = pr
        .commits
        .nodes
        .last()
        .and_then(|n| n.commit.committed_date)
        .is_some_and(|at| now - at >= Duration::minutes(NO_CHECKS_GRACE_MIN));
    if !settled {
        return Readiness::Unsettled;
    }
    Readiness::Ready {
        none_required: readable,
        review_blocks: false,
    }
}

/// How one reported context counts for a required check.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Passed,
    Pending,
    Failed,
}

/// GitHub is satisfied by `success`, `skipped` and `neutral`; `cancelled` and
/// everything else is not.
fn run_of(c: &RawContext) -> Run {
    let lower = |s: &Option<String>| s.as_deref().map(str::to_ascii_lowercase);
    if c.typename == "StatusContext" {
        return match lower(&c.state).as_deref() {
            Some("success") => Run::Passed,
            Some("pending" | "expected") | None => Run::Pending,
            _ => Run::Failed,
        };
    }
    match lower(&c.conclusion).as_deref() {
        Some("success" | "skipped" | "neutral") => Run::Passed,
        None => Run::Pending,
        Some(_) => Run::Failed,
    }
}

fn required_passed(pr: &RawPr, names: &BTreeSet<&str>) -> Readiness {
    let contexts = pr
        .commits
        .nodes
        .last()
        .and_then(|n| n.commit.status_check_rollup.as_ref())
        .map_or(&[][..], |r| r.contexts.nodes.as_slice());
    let mut failed = false;
    for name in names {
        let mut reported = false;
        for c in contexts {
            if c.name.as_deref().or(c.context.as_deref()) != Some(*name) {
                continue;
            }
            reported = true;
            match run_of(c) {
                Run::Passed => {}
                Run::Pending => return Readiness::Unsettled,
                Run::Failed => failed = true,
            }
        }
        if !reported {
            return Readiness::Unsettled;
        }
    }
    if failed {
        Readiness::NotReady
    } else {
        PLAIN_READY
    }
}

/// Is an outstanding required review the only thing that can be what blocks?
/// GitHub must say the review is outstanding, and every other setting that can
/// block must have been read and be off (or, for conversation resolution,
/// satisfied). Anything not read is not established.
fn review_explains_block(pr: &RawPr) -> bool {
    let Some(base) = pr.base_ref.as_ref() else {
        return false;
    };
    let rules = base.rules.as_ref().map_or(&[][..], |r| r.nodes.as_slice());
    let requires_review = base
        .branch_protection_rule
        .as_ref()
        .is_some_and(|r| r.requires_approving_reviews)
        || rules.iter().any(|r| r.kind == "PULL_REQUEST");
    let outstanding = matches!(
        pr.review_decision.as_deref(),
        Some("REVIEW_REQUIRED" | "CHANGES_REQUESTED")
    );
    if !requires_review
        || !outstanding
        || !rules
            .iter()
            .all(|r| EXPLAINABLE_RULES.contains(&r.kind.as_str()))
    {
        return false;
    }
    // Whether each place that can require resolved conversations does.
    let mut conversations = Vec::new();
    if let Some(r) = base.branch_protection_rule.as_ref() {
        let off = [
            r.requires_commit_signatures,
            r.requires_deployments,
            r.lock_branch,
            r.restricts_pushes,
        ];
        if off.iter().any(|setting| *setting != Some(false)) {
            return false;
        }
        conversations.push(r.requires_conversation_resolution);
    }
    for rule in rules.iter().filter(|r| r.kind == "PULL_REQUEST") {
        let parameters = rule.parameters.as_ref();
        conversations.push(parameters.and_then(|p| p.required_review_thread_resolution));
    }
    let threads = &pr.review_threads;
    let resolved = threads.total_count as usize <= threads.nodes.len()
        && threads.nodes.iter().all(|t| t.is_resolved);
    conversations
        .iter()
        .all(|required| *required == Some(false) || (*required == Some(true) && resolved))
}

#[cfg(test)]
mod tests {
    use super::Readiness::{NotReady, Ready, Unsettled};
    use super::*;
    use serde_json::{json, Value};

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    fn run(name: &str, conclusion: &str) -> Value {
        json!({"__typename": "CheckRun", "name": name, "status": "COMPLETED", "conclusion": conclusion})
    }

    fn running(name: &str) -> Value {
        json!({"__typename": "CheckRun", "name": name, "status": "IN_PROGRESS"})
    }

    fn passed(name: &str) -> Value {
        run(name, "SUCCESS")
    }

    fn failed(name: &str) -> Value {
        run(name, "FAILURE")
    }

    /// An open, mergeable PR in `state` whose rollup holds `checks`, on a base
    /// branch with no protection at all. The head commit is an hour old.
    fn pr(state: &str, checks: &[Value]) -> Value {
        json!({
            "number": 7,
            "state": "OPEN",
            "headRefOid": "a".repeat(40),
            "mergeable": "MERGEABLE",
            "mergeStateStatus": state,
            // Read only where a review rule could explain a `BLOCKED`.
            "reviewDecision": "REVIEW_REQUIRED",
            "commits": {"nodes": [{"commit": {
                "committedDate": "2027-01-15T07:00:00Z",
                "statusCheckRollup": if checks.is_empty() {
                    Value::Null
                } else {
                    json!({"contexts": {"totalCount": checks.len(), "nodes": checks}})
                }
            }}]},
            "baseRef": {
                "refUpdateRule": null,
                "branchProtectionRule": null,
                "rules": {"totalCount": 0, "nodes": []}
            }
        })
    }

    /// Classic protection requiring `names`.
    fn requiring(mut pr: Value, names: &[&str]) -> Value {
        pr["baseRef"]["refUpdateRule"] = json!({"requiredStatusCheckContexts": names});
        pr["baseRef"]["branchProtectionRule"] = json!({
            "requiresStatusChecks": true,
            "requiredStatusCheckContexts": names,
            "requiresApprovingReviews": false,
            "requiresConversationResolution": false,
            "requiresCommitSignatures": false,
            "requiresDeployments": false,
            "lockBranch": false,
            "restrictsPushes": false
        });
        pr
    }

    fn with_rules(mut pr: Value, rules: &[Value]) -> Value {
        pr["baseRef"]["rules"] = json!({"totalCount": rules.len(), "nodes": rules});
        pr
    }

    fn rule(kind: &str) -> Value {
        match kind {
            "PULL_REQUEST" => json!({"type": kind, "parameters": {
                "__typename": "PullRequestParameters",
                "requiredReviewThreadResolution": false
            }}),
            _ => json!({"type": kind}),
        }
    }

    fn check_rule(names: &[&str]) -> Value {
        let checks: Vec<Value> = names.iter().map(|n| json!({"context": n})).collect();
        json!({"type": "REQUIRED_STATUS_CHECKS", "parameters": {
            "__typename": "RequiredStatusChecksParameters",
            "requiredStatusChecks": checks
        }})
    }

    fn set(mut pr: Value, field: &str, value: Value) -> Value {
        pr[field] = value;
        pr
    }

    fn read(pr: Value) -> RawPr {
        serde_json::from_value(pr).expect("a PR")
    }

    fn check_table(rows: Vec<(&str, Value, Readiness)>) {
        let wrong: Vec<String> = rows
            .into_iter()
            .filter_map(|(what, value, want)| {
                let got = readiness(&read(value), now());
                (got != want).then(|| format!("{what}: want {want:?}, got {got:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    const READY: Readiness = Ready {
        none_required: false,
        review_blocks: false,
    };
    const NONE_REQUIRED: Readiness = Ready {
        none_required: true,
        review_blocks: false,
    };
    const REVIEW: Readiness = Ready {
        none_required: false,
        review_blocks: true,
    };

    /// Required `test`, passed, in `state`.
    fn good(state: &str) -> Value {
        requiring(pr(state, &[passed("test")]), &["test"])
    }

    #[test]
    fn only_an_open_mergeable_settled_pr_can_be_ready() {
        check_table(vec![
            ("the control", good("CLEAN"), READY),
            ("has hooks", good("HAS_HOOKS"), READY),
            (
                "closed",
                set(good("CLEAN"), "state", json!("CLOSED")),
                NotReady,
            ),
            (
                "merged",
                set(good("CLEAN"), "state", json!("MERGED")),
                NotReady,
            ),
            (
                "draft",
                set(good("CLEAN"), "isDraft", json!(true)),
                NotReady,
            ),
            (
                "queued",
                set(good("CLEAN"), "isInMergeQueue", json!(true)),
                NotReady,
            ),
            (
                "short head",
                set(good("CLEAN"), "headRefOid", json!("abc1234")),
                NotReady,
            ),
            (
                "head not hex",
                set(good("CLEAN"), "headRefOid", json!("z".repeat(40))),
                NotReady,
            ),
            (
                "conflicting",
                set(good("CLEAN"), "mergeable", json!("CONFLICTING")),
                NotReady,
            ),
            ("dirty", good("DIRTY"), NotReady),
            ("behind", good("BEHIND"), NotReady),
            ("draft state", good("DRAFT"), NotReady),
            (
                "mergeable unknown",
                set(good("CLEAN"), "mergeable", json!("UNKNOWN")),
                Unsettled,
            ),
            (
                "mergeable empty",
                set(good("CLEAN"), "mergeable", json!("")),
                Unsettled,
            ),
            ("state unknown", good("UNKNOWN"), Unsettled),
            ("state empty", good(""), Unsettled),
            ("state unrecognised", good("SOMETHING_NEW"), Unsettled),
        ]);
    }

    #[test]
    fn github_saying_the_required_checks_are_satisfied_is_enough_whatever_else_failed() {
        let noisy = [
            passed("test"),
            failed("advisory"),
            run("old", "CANCELLED"),
            running("slow"),
        ];
        check_table(vec![
            (
                "classic protection",
                requiring(pr("UNSTABLE", &noisy), &["test"]),
                READY,
            ),
            (
                "ruleset only",
                with_rules(pr("UNSTABLE", &noisy), &[check_rule(&["test"])]),
                READY,
            ),
            (
                "protection that does not require status checks: its names do not count",
                {
                    let mut p = requiring(pr("UNSTABLE", &[failed("advisory")]), &[]);
                    p["baseRef"]["refUpdateRule"] = Value::Null;
                    p["baseRef"]["branchProtectionRule"] = json!({
                        "requiresStatusChecks": false,
                        "requiredStatusCheckContexts": ["test"]
                    });
                    p
                },
                NotReady,
            ),
        ]);
    }

    #[test]
    fn with_nothing_required_no_check_may_be_pending_or_failing() {
        let young = |minutes: i64| {
            let mut p = pr("CLEAN", &[]);
            p["commits"]["nodes"][0]["commit"]["committedDate"] =
                json!((now() - chrono::Duration::minutes(minutes)).to_rfc3339());
            p
        };
        let truncated = |rollup: &str| {
            let mut p = pr("CLEAN", &[passed("build")]);
            let r = &mut p["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
            r["state"] = json!(rollup);
            r["contexts"]["totalCount"] = json!(150);
            p
        };
        check_table(vec![
            ("passing", pr("CLEAN", &[passed("build")]), NONE_REQUIRED),
            ("pending", pr("UNSTABLE", &[running("build")]), Unsettled),
            ("failing", pr("UNSTABLE", &[failed("build")]), NotReady),
            ("no checks, young commit", young(4), Unsettled),
            ("no checks, five minutes old", young(6), NONE_REQUIRED),
            (
                "one early check passed, young commit",
                {
                    let mut p = young(1);
                    p["commits"]["nodes"][0]["commit"]["statusCheckRollup"] =
                        json!({"contexts": {"totalCount": 1, "nodes": [passed("build")]}});
                    p
                },
                Unsettled,
            ),
            (
                "a failure past the first hundred",
                truncated("FAILURE"),
                NotReady,
            ),
            (
                "a pending past the first hundred",
                truncated("PENDING"),
                Unsettled,
            ),
        ]);
    }

    #[test]
    fn an_unreadable_required_set_never_claims_there_are_no_required_checks() {
        let mut marker_only = pr("CLEAN", &[passed("build")]);
        marker_only["baseRef"]["refUpdateRule"] = json!({"requiredStatusCheckContexts": []});
        let mut more_rules = pr("CLEAN", &[passed("build")]);
        more_rules["baseRef"]["rules"] = json!({"totalCount": 60, "nodes": []});
        for (what, value) in [
            ("refUpdateRule with no protection rule", marker_only.clone()),
            ("more rules than were returned", more_rules),
        ] {
            assert_eq!(readiness(&read(value), now()), READY, "{what}");
        }
        let mut errored = read(pr("CLEAN", &[passed("build")]));
        errored.required_unreadable = true;
        assert_eq!(readiness(&errored, now()), READY, "a GraphQL error");

        marker_only["mergeStateStatus"] = json!("BLOCKED");
        let blocked = with_rules(marker_only, &[rule("PULL_REQUEST")]);
        assert_eq!(readiness(&read(blocked), now()), NotReady, "BLOCKED");
    }

    #[test]
    fn a_blocked_pr_waits_for_every_required_check_to_report_and_pass() {
        let blocked = |checks: &[Value]| {
            with_rules(
                requiring(pr("BLOCKED", checks), &["a", "b"]),
                &[rule("PULL_REQUEST")],
            )
        };
        let status = json!({"__typename": "StatusContext", "context": "b", "state": "SUCCESS"});
        check_table(vec![
            // The shape of PR #943.
            ("one absent", blocked(&[passed("a")]), Unsettled),
            ("all absent", blocked(&[]), Unsettled),
            (
                "one pending",
                blocked(&[passed("a"), running("b")]),
                Unsettled,
            ),
            ("one failed", blocked(&[passed("a"), failed("b")]), NotReady),
            (
                "one cancelled",
                blocked(&[passed("a"), run("b", "CANCELLED")]),
                NotReady,
            ),
            (
                "a name twice, one failed",
                blocked(&[passed("a"), passed("b"), failed("b")]),
                NotReady,
            ),
            ("all passed", blocked(&[passed("a"), passed("b")]), REVIEW),
            (
                "skipped and neutral satisfy",
                blocked(&[run("a", "SKIPPED"), run("b", "NEUTRAL")]),
                REVIEW,
            ),
            ("a commit status", blocked(&[passed("a"), status]), REVIEW),
        ]);
    }

    #[test]
    fn a_block_is_ready_only_when_a_review_rule_explains_all_of_it() {
        let classic_review = || {
            let mut p = good("BLOCKED");
            p["baseRef"]["branchProtectionRule"]["requiresApprovingReviews"] = json!(true);
            p
        };
        let ruleset = |extra: &str| {
            with_rules(
                pr("BLOCKED", &[passed("test")]),
                &[check_rule(&["test"]), rule("PULL_REQUEST"), rule(extra)],
            )
        };
        let free = |checks: &[Value]| with_rules(pr("BLOCKED", checks), &[rule("PULL_REQUEST")]);
        let mut rows = vec![
            ("classic review rule", classic_review(), REVIEW),
            ("no review rule", good("BLOCKED"), NotReady),
            (
                "classic review plus an unlisted rule",
                with_rules(classic_review(), &[rule("REQUIRED_SIGNATURES")]),
                NotReady,
            ),
            (
                "an unlisted rule type",
                ruleset("REQUIRED_SIGNATURES"),
                NotReady,
            ),
            (
                "nothing required, review rule",
                free(&[passed("build")]),
                Ready {
                    none_required: true,
                    review_blocks: true,
                },
            ),
            (
                "nothing required, one failing",
                free(&[failed("build")]),
                NotReady,
            ),
            (
                "nothing required, one pending",
                free(&[running("build")]),
                Unsettled,
            ),
        ];
        for listed in [
            "MERGE_QUEUE",
            "REQUIRED_LINEAR_HISTORY",
            "NON_FAST_FORWARD",
            "DELETION",
            "CREATION",
        ] {
            rows.push((listed, ruleset(listed), REVIEW));
        }
        check_table(rows);
    }

    #[test]
    fn a_block_with_anything_unread_or_another_possible_cause_is_not_ready() {
        let blocked = || {
            let mut p = with_rules(good("BLOCKED"), &[rule("PULL_REQUEST")]);
            p["baseRef"]["branchProtectionRule"]["requiresApprovingReviews"] = json!(true);
            p
        };
        let classic = |field: &str, value: Value| {
            let mut p = blocked();
            p["baseRef"]["branchProtectionRule"][field] = value;
            p
        };
        let threads = |total: u32, resolved: &[bool]| {
            let nodes: Vec<Value> = resolved.iter().map(|r| json!({"isResolved": r})).collect();
            set(
                classic("requiresConversationResolution", json!(true)),
                "reviewThreads",
                json!({"totalCount": total, "nodes": nodes}),
            )
        };
        let mut ruleset_unread = blocked();
        ruleset_unread["baseRef"]["rules"]["nodes"][0]["parameters"] = Value::Null;
        let mut rows = vec![
            ("the control", blocked(), REVIEW),
            (
                "changes requested",
                set(blocked(), "reviewDecision", json!("CHANGES_REQUESTED")),
                REVIEW,
            ),
            (
                "approved",
                set(blocked(), "reviewDecision", json!("APPROVED")),
                NotReady,
            ),
            (
                "no decision",
                set(blocked(), "reviewDecision", Value::Null),
                NotReady,
            ),
            ("every thread resolved", threads(2, &[true, true]), REVIEW),
            ("an open thread", threads(2, &[true, false]), NotReady),
            ("more threads than were read", threads(3, &[true]), NotReady),
            ("ruleset parameters not read", ruleset_unread, NotReady),
        ];
        for field in [
            "requiresCommitSignatures",
            "requiresDeployments",
            "lockBranch",
            "restrictsPushes",
        ] {
            rows.push((field, classic(field, json!(true)), NotReady));
        }
        for field in ["requiresConversationResolution", "lockBranch"] {
            rows.push((field, classic(field, Value::Null), NotReady));
        }
        check_table(rows);
    }

    #[test]
    fn review_state_is_not_an_input() {
        let mut p = good("CLEAN");
        p["latestOpinionatedReviews"] = json!({"nodes": [
            {"state": "CHANGES_REQUESTED", "author": {"__typename": "User", "login": "alice"}}
        ]});
        assert_eq!(readiness(&read(p), now()), READY);
    }
}
