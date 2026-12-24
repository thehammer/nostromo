//! What bounding a satellite's job list for its uplink must do, seen from the
//! outside: the list fits the budget, nothing a person is waiting on is lost,
//! the oldest finished work goes first, and the same queue sends the same bytes.

use std::collections::{BTreeSet, HashSet};

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;

use super::*;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap()
}

fn json_len(jobs: &[MotherJob]) -> usize {
    serde_json::to_vec(jobs).unwrap().len()
}

fn ids(jobs: &[MotherJob]) -> Vec<String> {
    jobs.iter().map(|j| j.id.clone()).collect()
}

/// A job shaped like a real one: long title, 2.6 KB of adherence notes,
/// phases and cycles, a crew overlay with gates, a review wave and progress.
fn big_job(id: &str, state: &str) -> MotherJob {
    let notes = "Reviewed the diff against the plan and found it consistent. ".repeat(44);
    let phase = |agent: &str, request_type: &str| {
        json!({
            "agent": agent, "request_type": request_type, "state": "succeeded",
            "started_at": "2026-12-01T10:00:00Z", "finished_at": "2026-12-01T10:20:00Z",
            "findings": 3,
        })
    };
    let results: Vec<_> = (0..6)
        .map(|n| {
            json!({
                "name": format!("gate-number-{n}"), "result": "passed",
                "blocking": true, "duration_s": 30 + n, "exit_code": 0,
            })
        })
        .collect();
    let lenses: Vec<_> = ["correctness", "phi-security", "tests", "ops-infra"]
        .iter()
        .map(|l| {
            json!({
                "reviewer": format!("perri-{l}"), "lens": l, "state": "done",
                "findings": {"blocking": 0, "advisory": 2},
                "cost_usd": 0.41, "examined_files": 14,
            })
        })
        .collect();
    let job: MotherJob = serde_json::from_value(json!({
        "id": id,
        "state": state,
        "repo": "/Users/dev/Code/some-service",
        "isolation": "worktree",
        "title": format!("Make the satellite queue survive a very long backlog of finished work ({id}) \
                          without the primary dropping its frame on the floor, with a tail of words"),
        "plan_path": format!("/Users/dev/.mother/plans/{id}.md"),
        "adherence_notes": notes,
        "adherence_status": "passed",
        "current_tier": "tier2",
        "current_activity": "running the cargo test gate for the second attempt",
        "kind": "pipeline",
        "phases": [phase("cody", "implement"), phase("perri", "review"), phase("cody", "fixup")],
        "cycles": [
            {"cycle": 1, "phases": [phase("cody", "implement"), phase("perri", "review")]},
            {"cycle": 2, "phases": [phase("cody", "fixup"), phase("perri", "review")]},
        ],
        "failure_reason": "the gate named gate-number-3 failed twice in a row",
        "actual_cost_usd": 4.25,
        "status_line": "held: cost cap since 14:02",
        "activity": "gating",
        "pr_url": format!("https://github.com/example/some-service/pull/{}", id.len() * 37),
        "crew": {"gates": {"cmd": "cargo test"}},
        "gates": {
            "mode": "enforce", "posture": "strict", "status": "passed",
            "attempt": 1, "max_attempts": 3, "head_sha": "0123456789abcdef",
            "started_at": "2026-12-01T10:00:00Z", "finished_at": "2026-12-01T10:30:00Z",
            "results": results, "not_run": [],
        },
        "review_wave": {
            "mode": "full", "cycle": 1, "cycle_cap": 3, "status": "done",
            "budget_usd": 5.0, "spent_usd": 1.64, "lenses": lenses,
        },
        "progress": {
            "v": 1, "pct": 80, "label": "reviewing", "stage": "review",
            "updated_at": "2026-12-01T10:30:00Z",
        },
        "origin": {"label": "cody"},
    }))
    .unwrap();
    assert!(
        job.gates.is_some(),
        "set-up: the corpus job decodes its gates"
    );
    assert!(job.review_wave.is_some(), "set-up: and its review wave");
    assert!(job.progress.is_some(), "set-up: and its progress");
    assert!(job.crew_opt_in, "set-up: and its crew opt-in");
    assert!(!job.phases.is_empty() && !job.cycles.is_empty());
    job
}

fn finished(id: &str, state: &str, at: DateTime<Utc>) -> MotherJob {
    let mut j = big_job(id, state);
    j.created_at = Some(at - Duration::hours(2));
    j.started_at = Some(at - Duration::hours(1));
    j.finished_at = Some(at);
    j
}

fn open(id: &str, state: &str, created: DateTime<Utc>) -> MotherJob {
    let mut j = big_job(id, state);
    j.created_at = Some(created);
    j.started_at = Some(created + Duration::minutes(5));
    if state == "awaiting" {
        j.question = Some("Which of the two migrations do you want first? ".repeat(6));
    }
    if state == "paused" {
        j.paused_at = Some(created + Duration::hours(1));
        j.paused_reason = Some("user".into());
    }
    j
}

/// The states and ages the plan names; 400 jobs, in a scrambled order.
fn corpus() -> Vec<MotherJob> {
    let n = now();
    let mut v = Vec::new();
    // Old finished work: the bulk of the queue (334 of 400).
    for i in 0..314 {
        let state = match i % 11 {
            0 => "cancelled",
            5 => "canceled",
            _ => "succeeded",
        };
        v.push(finished(
            &format!("old-{i:04}"),
            state,
            n - Duration::hours(30) - Duration::minutes(47 * i),
        ));
    }
    // Old finished work that only has a creation time.
    for i in 0..20 {
        let mut j = big_job(&format!("oldc-{i:04}"), "succeeded");
        j.created_at = Some(n - Duration::hours(26) - Duration::minutes(53 * i + 7));
        v.push(j);
    }
    for i in 0..12 {
        v.push(finished(
            &format!("recent-{i:02}"),
            "succeeded",
            n - Duration::hours(1) - Duration::minutes(110 * i),
        ));
    }
    let created = n - Duration::days(3);
    for (state, count) in [
        ("running", 8),
        ("ready", 5),
        ("queued", 6),
        ("awaiting", 10),
        ("paused", 5),
        ("blocked", 4),
    ] {
        for i in 0..count {
            v.push(open(
                &format!("{state}-{i:02}"),
                state,
                created - Duration::minutes(i),
            ));
        }
    }
    for i in 0..12 {
        v.push(finished(
            &format!("failed-{i:02}"),
            "failed",
            n - Duration::days(5) - Duration::hours(i),
        ));
    }
    for i in 0..2 {
        v.push(finished(
            &format!("weird-{i:02}"),
            "needs_triage",
            n - Duration::days(5) - Duration::hours(i),
        ));
        v.push(big_job(&format!("nots-{i:02}"), "succeeded"));
    }
    assert_eq!(v.len(), 400, "set-up: the corpus is 400 jobs");
    // A fixed permutation, so the input is not already in age order.
    let len = v.len();
    let mut slots: Vec<Option<MotherJob>> = v.into_iter().map(Some).collect();
    (0..len)
        .map(|k| slots[(k * 131) % len].take().unwrap())
        .collect()
}

/// Mirrors the rule in the plan: a finished job old enough to give up.
fn is_old_finished(j: &MotherJob) -> bool {
    matches!(j.state.as_str(), "succeeded" | "cancelled" | "canceled")
        && j.finished_at
            .or(j.created_at)
            .is_some_and(|t| t < now() - Duration::hours(24))
}

fn finish_time(j: &MotherJob) -> DateTime<Utc> {
    j.finished_at.or(j.created_at).unwrap()
}

// ── the corpus fits, and nothing a person waits on is lost ───────────────────

#[test]
fn a_four_hundred_job_queue_is_bounded_to_the_frame_budget() {
    let input = corpus();
    assert!(
        json_len(&input) > PRIMARY_PUBLISH_CAP,
        "set-up: the raw queue is over the primary's cap ({} bytes)",
        json_len(&input)
    );
    let protected: Vec<MotherJob> = input
        .iter()
        .filter(|j| !is_old_finished(j))
        .cloned()
        .collect();
    assert!(
        exact_budget(&protected) < JOBS_FRAME_BUDGET,
        "set-up: the jobs that must stay fit the budget once slimmed ({} bytes)",
        exact_budget(&protected)
    );
    let (out, trim) = bound_jobs(input, now(), JOBS_FRAME_BUDGET);
    assert!(
        json_len(&out) <= JOBS_FRAME_BUDGET,
        "{} bytes over a {JOBS_FRAME_BUDGET} budget",
        json_len(&out)
    );
    assert!(trim.is_some(), "a trimmed list says so");
}

#[test]
fn every_job_that_is_not_old_and_finished_survives_the_bound() {
    let input = corpus();
    let must_keep: Vec<String> = input
        .iter()
        .filter(|j| !is_old_finished(j))
        .map(|j| j.id.clone())
        .collect();
    assert!(must_keep.len() > 60, "set-up: a realistic protected share");
    let (out, _) = bound_jobs(input, now(), JOBS_FRAME_BUDGET);
    let kept: HashSet<String> = ids(&out).into_iter().collect();
    for id in must_keep {
        assert!(kept.contains(&id), "{id} was dropped");
    }
    // Spot-check the families by name: each state the plan lists.
    for prefix in [
        "running-",
        "ready-",
        "queued-",
        "awaiting-",
        "paused-",
        "blocked-",
        "failed-",
        "weird-",
        "recent-",
        "nots-",
    ] {
        assert!(
            kept.iter().any(|i| i.starts_with(prefix)),
            "no {prefix} job survived"
        );
    }
}

#[test]
fn only_old_finished_jobs_are_dropped_and_the_oldest_go_first() {
    let input = corpus();
    let by_id: std::collections::HashMap<String, MotherJob> =
        input.iter().map(|j| (j.id.clone(), j.clone())).collect();
    let (out, _) = bound_jobs(input.clone(), now(), JOBS_FRAME_BUDGET);
    let kept: HashSet<String> = ids(&out).into_iter().collect();
    let dropped: Vec<&MotherJob> = input.iter().filter(|j| !kept.contains(&j.id)).collect();
    assert!(!dropped.is_empty());
    for j in &dropped {
        assert!(is_old_finished(j), "{} ({}) was dropped", j.id, j.state);
    }
    let surviving_old: Vec<&MotherJob> = out
        .iter()
        .map(|j| &by_id[&j.id])
        .filter(|j| is_old_finished(j))
        .collect();
    assert!(
        !surviving_old.is_empty(),
        "dropping is bounded: some old work is still there"
    );
    let newest_dropped = dropped.iter().map(|j| finish_time(j)).max().unwrap();
    let oldest_survivor = surviving_old.iter().map(|j| finish_time(j)).min().unwrap();
    assert!(
        oldest_survivor >= newest_dropped,
        "a job finished at {oldest_survivor} survived while one finished at {newest_dropped} was dropped"
    );
}

#[test]
fn it_does_not_drop_more_than_it_has_to() {
    let input = corpus();
    let by_id: std::collections::HashMap<String, MotherJob> =
        input.iter().map(|j| (j.id.clone(), j.clone())).collect();
    let (out, _) = bound_jobs(input.clone(), now(), JOBS_FRAME_BUDGET);
    let kept: HashSet<String> = ids(&out).into_iter().collect();
    let newest_dropped = input
        .iter()
        .filter(|j| !kept.contains(&j.id))
        .max_by_key(|j| finish_time(j))
        .unwrap();
    let one_more = json_len(&[slim_job(by_id[&newest_dropped.id].clone())]);
    assert!(
        json_len(&out) + one_more > JOBS_FRAME_BUDGET,
        "the newest dropped job would still have fitted"
    );
}

#[test]
fn survivors_keep_their_input_order() {
    let input = corpus();
    let position: std::collections::HashMap<String, usize> = input
        .iter()
        .enumerate()
        .map(|(i, j)| (j.id.clone(), i))
        .collect();
    let (out, _) = bound_jobs(input, now(), JOBS_FRAME_BUDGET);
    let positions: Vec<usize> = out.iter().map(|j| position[&j.id]).collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "the survivors were reordered"
    );
}

#[test]
fn the_trim_report_adds_up() {
    let input = corpus();
    let before = json_len(&input);
    let (out, trim) = bound_jobs(input, now(), JOBS_FRAME_BUDGET);
    let trim = trim.expect("the queue was trimmed");
    assert_eq!(trim.jobs_in, 400);
    assert_eq!(trim.jobs_out, out.len());
    assert_eq!(trim.jobs_in, trim.jobs_out + trim.dropped);
    assert_eq!(trim.budget, JOBS_FRAME_BUDGET);
    assert_eq!(trim.bytes_before, before);
    assert_eq!(trim.bytes_after, json_len(&out));
    assert!(trim.bytes_before > trim.budget);
    assert!(trim.bytes_after <= trim.budget);
    assert!(trim.dropped > 0);
    assert_eq!(
        (trim.truncated, trim.minimized),
        (0, 0),
        "dropping old finished jobs was enough, so no text was cut"
    );
}

// ── determinism and idempotence ──────────────────────────────────────────────

#[test]
fn the_same_queue_at_the_same_time_bounds_to_the_same_bytes() {
    let a = bound_jobs(corpus(), now(), JOBS_FRAME_BUDGET);
    let b = bound_jobs(corpus(), now(), JOBS_FRAME_BUDGET);
    assert_eq!(
        serde_json::to_vec(&a.0).unwrap(),
        serde_json::to_vec(&b.0).unwrap()
    );
    assert_eq!(a.1, b.1);
    assert!(a.1.is_some(), "set-up: the queue was actually trimmed");
}

#[test]
fn bounding_a_bounded_list_again_changes_nothing() {
    let (once, _) = bound_jobs(corpus(), now(), JOBS_FRAME_BUDGET);
    let (twice, trim) = bound_jobs(once.clone(), now(), JOBS_FRAME_BUDGET);
    assert_eq!(
        serde_json::to_vec(&once).unwrap(),
        serde_json::to_vec(&twice).unwrap()
    );
    assert!(trim.is_none(), "{trim:?}");
    assert!(
        json_len(&once) <= JOBS_FRAME_BUDGET,
        "set-up: it was bounded"
    );
}

#[test]
fn a_small_queue_is_only_slimmed() {
    let n = now();
    let input = vec![
        open("run-1", "running", n - Duration::hours(3)),
        finished("done-1", "succeeded", n - Duration::days(9)),
        open("ask-1", "awaiting", n - Duration::days(2)),
        finished("bad-1", "failed", n - Duration::days(4)),
        finished("done-2", "cancelled", n - Duration::hours(2)),
    ];
    let (out, trim) = bound_jobs(input.clone(), n, JOBS_FRAME_BUDGET);
    assert!(trim.is_none(), "slimming alone fits: {trim:?}");
    assert_eq!(ids(&out), ids(&input), "nothing dropped, same order");
    for (o, i) in out.iter().zip(&input) {
        assert_eq!(*o, slim_job(i.clone()));
    }
    assert!(
        out.iter()
            .all(|j| j.adherence_notes.is_none() && j.phases.is_empty()),
        "the bulky fields no client reads are gone"
    );
}

#[test]
fn slimming_alone_is_enough_for_a_queue_that_only_the_dead_weight_made_too_big() {
    let n = now();
    let input: Vec<MotherJob> = (0..40)
        .map(|i| {
            finished(
                &format!("old-{i:02}"),
                "succeeded",
                n - Duration::days(3 + i),
            )
        })
        .collect();
    assert!(
        json_len(&input) > JOBS_FRAME_BUDGET,
        "set-up: raw is over budget"
    );
    let (out, trim) = bound_jobs(input.clone(), n, JOBS_FRAME_BUDGET);
    assert!(trim.is_none(), "{trim:?}");
    assert_eq!(ids(&out), ids(&input), "no old job is dropped needlessly");
    assert!(json_len(&out) <= JOBS_FRAME_BUDGET);
}

// ── the rule for what may be dropped, in small ───────────────────────────────

/// Budget that holds exactly `keep`'s slimmed jobs.
fn exact_budget(keep: &[MotherJob]) -> usize {
    let slimmed: Vec<MotherJob> = keep.iter().cloned().map(slim_job).collect();
    json_len(&slimmed)
}

fn plain(id: &str, state: &str) -> MotherJob {
    MotherJob {
        id: id.into(),
        state: state.into(),
        title: format!("title of {id}"),
        ..Default::default()
    }
}

#[test]
fn a_finished_job_with_only_a_creation_time_ages_by_that_time() {
    let n = now();
    let mut older = plain("a-older", "succeeded");
    older.created_at = Some(n - Duration::days(9));
    let mut newer = plain("b-newer", "succeeded");
    newer.created_at = Some(n - Duration::days(3));
    let running = plain("c-running", "running");
    let budget = exact_budget(&[running.clone(), newer.clone()]);
    let (out, trim) = bound_jobs(vec![older, running, newer], n, budget);
    assert_eq!(ids(&out), ["c-running", "b-newer"]);
    assert_eq!(trim.unwrap().dropped, 1);
}

#[test]
fn cancelled_and_canceled_are_both_finished_work() {
    let n = now();
    let mut a = plain("a", "cancelled");
    a.finished_at = Some(n - Duration::days(9));
    let mut b = plain("b", "canceled");
    b.finished_at = Some(n - Duration::days(8));
    let mut keep = plain("c", "succeeded");
    keep.finished_at = Some(n - Duration::days(7));
    let budget = exact_budget(&[keep.clone()]);
    let (out, _) = bound_jobs(vec![a, b, keep], n, budget);
    assert_eq!(ids(&out), ["c"]);
}

#[test]
fn a_finish_inside_the_last_day_is_never_dropped() {
    let n = now();
    let mut fresh = plain("fresh", "succeeded");
    fresh.finished_at = Some(n - Duration::hours(23) - Duration::minutes(59));
    let mut old = plain("old", "succeeded");
    old.finished_at = Some(n - Duration::days(2));
    let (out, _) = bound_jobs(vec![old, fresh.clone()], n, exact_budget(&[fresh]));
    assert_eq!(ids(&out), ["fresh"]);
    // And with a budget too small for either, the fresh one stays.
    let mut fresh = plain("fresh", "succeeded");
    fresh.finished_at = Some(n - Duration::hours(1));
    let (out, _) = bound_jobs(vec![fresh], n, 10);
    assert_eq!(ids(&out), ["fresh"]);
}

#[test]
fn a_finished_job_with_no_timestamps_is_never_dropped() {
    let (out, _) = bound_jobs(vec![plain("untimed", "succeeded")], now(), 10);
    assert_eq!(ids(&out), ["untimed"]);
}

#[test]
fn only_old_finished_work_goes_when_the_protected_jobs_alone_overflow() {
    let n = now();
    let mut jobs: Vec<MotherJob> = [
        "running", "ready", "queued", "awaiting", "paused", "blocked", "failed", "mystery",
    ]
    .iter()
    .map(|s| {
        let mut j = big_job(&format!("p-{s}"), s);
        j.created_at = Some(n - Duration::days(30));
        j.finished_at = Some(n - Duration::days(29));
        j
    })
    .collect();
    for i in 0..5 {
        jobs.push(finished(
            &format!("old-{i}"),
            "succeeded",
            n - Duration::days(10 + i),
        ));
    }
    let (out, _) = bound_jobs(jobs, n, 1_500);
    let kept = ids(&out);
    for s in [
        "running", "ready", "queued", "awaiting", "paused", "blocked", "failed", "mystery",
    ] {
        assert!(kept.contains(&format!("p-{s}")), "p-{s} was dropped");
    }
    assert!(
        kept.iter().all(|i| !i.starts_with("old-")),
        "every old finished job went first: {kept:?}"
    );
}

// ── last resorts: cut text, then minimise; never drop a protected job ───────

fn long(prefix: &str, n: usize) -> String {
    format!("{prefix}{}", "x".repeat(n))
}

#[test]
fn free_text_is_cut_before_a_job_that_must_stay_is_lost() {
    let n = now();
    let input: Vec<MotherJob> = (0..10)
        .map(|i| {
            let mut j = open(&format!("run-{i:02}"), "awaiting", n - Duration::days(2));
            j.title = long(&format!("TITLE-{i:02}-"), 5_000);
            j.question = Some(long("QUESTION-", 5_000));
            j
        })
        .collect();
    let budget = 30_000;
    let (out, trim) = bound_jobs(input.clone(), n, budget);
    assert_eq!(ids(&out), ids(&input), "no protected job is dropped");
    assert!(json_len(&out) <= budget, "{} bytes", json_len(&out));
    let trim = trim.unwrap();
    assert_eq!(trim.dropped, 0);
    assert!(trim.truncated + trim.minimized > 0);
    for (o, i) in out.iter().zip(&input) {
        assert_eq!(o.state, "awaiting");
        assert!(
            o.title.starts_with(&i.title[..12]),
            "a cut title still starts as it did: {:?}",
            &o.title[..o.title.len().min(40)]
        );
        assert!(o.title.len() < i.title.len());
    }
}

#[test]
fn minimised_jobs_keep_what_the_queue_list_needs() {
    let n = now();
    let input: Vec<MotherJob> = (0..20)
        .map(|i| {
            let mut j = open(&format!("run-{i:02}"), "running", n - Duration::days(2));
            j.gates.as_mut().unwrap().results = (0..40)
                .map(|k| crate::mother::crew::GateResultEntry {
                    name: format!("a-gate-with-a-long-name-{k}"),
                    result: "passed".into(),
                    blocking: true,
                    ..Default::default()
                })
                .collect();
            j
        })
        .collect();
    let budget = 28_000;
    let (out, trim) = bound_jobs(input.clone(), n, budget);
    assert_eq!(ids(&out), ids(&input), "no protected job is dropped");
    assert!(json_len(&out) <= budget, "{} bytes", json_len(&out));
    assert!(trim.is_some());
    assert!(
        out.iter().any(|j| j.gates.is_none()),
        "the budget cannot hold every gate list: some jobs were minimised"
    );
    for (o, i) in out.iter().zip(&input) {
        assert_eq!(o.state, i.state);
        assert!(!o.title.is_empty());
        assert!(o.title.starts_with(&i.title[..20]));
        assert_eq!(o.repo, i.repo);
        assert_eq!(o.pr_url, i.pr_url);
        assert_eq!(o.created_at, i.created_at);
        assert_eq!(o.started_at, i.started_at);
        assert_eq!(o.finished_at, i.finished_at);
        assert_eq!(o.origin, i.origin);
    }
}

#[test]
fn a_minimised_job_keeps_every_path_the_primarys_phi_check_judges_by() {
    // The primary runs its own PHI check on a satellite's job text (repo, plan
    // path, pull request): a reduced job must give it the same verdict.
    let n = now();
    let input: Vec<MotherJob> = (0..20)
        .map(|i| {
            let mut j = open(&format!("run-{i:02}"), "running", n - Duration::days(2));
            j.repo = "/Users/dev/Code/blog".into();
            j.plan_path = Some(format!("/Users/dev/Code/admin-portal/plans/{i}.md"));
            j
        })
        .collect();
    let (out, trim) = bound_jobs(input.clone(), n, 6_000);
    assert!(trim.unwrap().minimized > 0, "set-up: jobs were reduced");
    let phi = crate::ipc::uplink::PhiScope::new(vec!["admin-portal".into()]);
    for (o, i) in out.iter().zip(&input) {
        assert!(phi.job_text_is_phi(i), "set-up: the plan path is PHI");
        assert_eq!(phi.job_text_is_phi(o), phi.job_text_is_phi(i), "{}", o.id);
        assert_eq!(o.plan_path, i.plan_path);
    }
}

#[test]
fn a_reduced_job_keeps_what_push_decides_by_and_waiting_jobs_are_reduced_last() {
    let n = now();
    let mut input: Vec<MotherJob> = (0..10)
        .map(|i| open(&format!("run-{i:02}"), "running", n - Duration::days(9)))
        .collect();
    let mut quota = open("wait-quota", "awaiting", n - Duration::days(30));
    quota.paused_reason = Some("quota_5h".into());
    quota.attention = vec![crate::mother::crew::AttentionEntry {
        reason: "progress_stalled".into(),
        ..Default::default()
    }];
    input.insert(0, quota.clone());
    // Room for the waiting job whole once every other job is reduced.
    let others: Vec<MotherJob> = input[1..].iter().map(minimal).collect();
    let budget = json_len(&others) + 1 + json_len(&[slim_job(quota.clone())]);
    let (out, trim) = bound_jobs(input, n, budget);
    assert!(trim.unwrap().minimized > 0, "set-up: jobs were reduced");
    assert_eq!(
        out[0],
        slim_job(quota.clone()),
        "the waiting job is reduced last"
    );
    let reduced = minimal(&quota);
    assert_eq!(reduced.paused_reason.as_deref(), Some("quota_5h"));
    assert_eq!(reduced.activity, quota.activity);
    assert_eq!(reduced.attention, quota.attention);
}

#[test]
fn the_last_resorts_are_deterministic_and_idempotent() {
    let n = now();
    let input: Vec<MotherJob> = (0..12)
        .map(|i| {
            let mut j = open(&format!("run-{i:02}"), "paused", n - Duration::days(2));
            j.title = long("T-", 3_000);
            j
        })
        .collect();
    let a = bound_jobs(input.clone(), n, 12_000);
    assert!(json_len(&a.0) <= 12_000, "{} bytes", json_len(&a.0));
    assert_eq!(a.0.len(), 12, "no protected job is dropped");
    let b = bound_jobs(input, n, 12_000);
    assert_eq!(
        serde_json::to_vec(&a.0).unwrap(),
        serde_json::to_vec(&b.0).unwrap()
    );
    assert_eq!(a.1, b.1);
    let (again, trim) = bound_jobs(a.0.clone(), n, 12_000);
    assert_eq!(
        serde_json::to_vec(&a.0).unwrap(),
        serde_json::to_vec(&again).unwrap()
    );
    assert!(trim.is_none(), "{trim:?}");
}

// ── slimming ─────────────────────────────────────────────────────────────────

fn full_job() -> MotherJob {
    let mut j: MotherJob = serde_json::from_value(json!({
        "id": "job-full", "state": "awaiting", "repo": "/code/x", "isolation": "worktree",
        "title": "A title", "question": "Which one?",
        "paused_reason": "user", "paused_at": "2026-12-19T08:00:00Z",
        "plan_path": "/Users/dev/.mother/plans/job-full.md",
        "status_line": "held: cost cap since 14:02",
        "activity": "gate_hold", "pr_url": "https://github.com/example/x/pull/9",
        "crew": {"anything": true}, "criteria_source": "ledger",
        "decision": {"id": "d1", "kind": "gate_hold", "options": [
            {"id": "escalate", "label": "Escalate", "consequence": "c", "takes_text": false}],
            "opened_at": "2026-12-19T08:00:00Z"},
        "attention": [{"reason": "progress_stalled", "since": "2026-12-19T08:00:00Z"}],
        "attention_reasons": [{"reason": "burn_ahead", "since": "2026-12-19T08:00:00Z", "acked": false}],
        "last_answer": {"source": "device", "option": "escalate", "at": "2026-12-19T09:00:00Z"},
        "origin": {"label": "cody"},
        "nostromo": {"origin": {"kind": "you"}},
        "failure_reason": "boom", "actual_cost_usd": 1.5,
    }))
    .unwrap();
    let big = big_job("job-full", "awaiting");
    j.created_at = Some(now() - Duration::days(3));
    j.started_at = Some(now() - Duration::days(2));
    j.finished_at = Some(now() - Duration::days(1));
    j.gates = big.gates;
    j.review_wave = big.review_wave;
    j.progress = big.progress;
    j.adherence_notes = big.adherence_notes;
    j.adherence_status = big.adherence_status;
    j.current_tier = big.current_tier;
    j.current_activity = big.current_activity;
    j.kind = big.kind;
    j.phases = big.phases;
    j.cycles = big.cycles;
    for (name, ok) in [
        ("decision", j.decision.is_some()),
        ("attention", !j.attention.is_empty()),
        ("attention_reasons", !j.attention_reasons.is_empty()),
        ("last_answer", j.last_answer.is_some()),
        ("origin", j.origin.is_some()),
        ("nostromo", j.nostromo.is_some()),
        ("paused_at", j.paused_at.is_some()),
        ("criteria_source", j.criteria_source.is_some()),
        ("status_line", j.status_line.is_some()),
        ("failure_reason", j.failure_reason.is_some()),
        ("actual_cost_usd", j.actual_cost_usd.is_some()),
    ] {
        assert!(ok, "set-up: the full job decodes its {name}");
    }
    j
}

#[test]
fn slimming_keeps_every_key_a_client_reads_unchanged() {
    let full = full_job();
    let slim = slim_job(full.clone());
    assert_eq!(slim.id, full.id);
    assert_eq!(slim.state, full.state);
    assert_eq!(slim.title, full.title);
    assert_eq!(slim.repo, full.repo);
    assert_eq!(slim.question, full.question);
    assert_eq!(slim.origin, full.origin);
    assert_eq!(slim.nostromo, full.nostromo);
    assert_eq!(slim.paused_reason, full.paused_reason);
    assert_eq!(slim.status_line, full.status_line);
    assert_eq!(slim.pr_url, full.pr_url);
    assert_eq!(slim.created_at, full.created_at);
    assert_eq!(slim.started_at, full.started_at);
    assert_eq!(slim.finished_at, full.finished_at);
    assert_eq!(slim.crew_opt_in, full.crew_opt_in);
    assert_eq!(slim.activity, full.activity);
    assert_eq!(slim.gates, full.gates);
    assert_eq!(slim.decision, full.decision);
    assert_eq!(slim.attention, full.attention);
    assert_eq!(slim.progress, full.progress);
    assert_eq!(slim.review_wave, full.review_wave);
    assert_eq!(slim.attention_reasons, full.attention_reasons);
    assert_eq!(slim.last_answer, full.last_answer);
    assert_eq!(slim.criteria_source, full.criteria_source);
    // What the primary's own push engine reads of a satellite's job.
    assert_eq!(slim.paused_at, full.paused_at);
    assert_eq!(slim.plan_path, full.plan_path);
}

#[test]
fn slimming_blanks_every_field_no_client_reads() {
    let slim = slim_job(full_job());
    assert_eq!(slim.isolation, "");
    assert_eq!(slim.adherence_notes, None);
    assert_eq!(slim.adherence_status, None);
    assert_eq!(slim.current_tier, None);
    assert_eq!(slim.current_activity, None);
    assert_eq!(slim.kind, None);
    assert!(slim.phases.is_empty());
    assert!(slim.cycles.is_empty());
    assert_eq!(slim.failure_reason, None);
    assert_eq!(slim.actual_cost_usd, None);
}

#[test]
fn a_slimmed_job_writes_no_key_outside_the_keep_lists() {
    let value = serde_json::to_value(slim_job(full_job())).unwrap();
    let allowed: BTreeSet<&str> = KEPT_JOB_KEYS
        .iter()
        .chain(PRIMARY_READ_JOB_KEYS)
        .copied()
        .collect();
    let written: BTreeSet<String> = value
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, v)| match v {
            serde_json::Value::Null | serde_json::Value::Bool(false) => false,
            serde_json::Value::String(s) => !s.is_empty(),
            serde_json::Value::Array(a) => !a.is_empty(),
            serde_json::Value::Object(o) => !o.is_empty(),
            _ => true,
        })
        .map(|(k, _)| k.clone())
        .collect();
    let stray: Vec<_> = written
        .iter()
        .filter(|k| !allowed.contains(k.as_str()))
        .collect();
    assert!(stray.is_empty(), "keys outside the keep lists: {stray:?}");
    assert!(
        written.len() > 15,
        "and it still writes what it keeps: {written:?}"
    );
}

#[test]
fn slimming_twice_is_slimming_once() {
    let once = slim_job(full_job());
    assert_eq!(slim_job(once.clone()), once);
}
