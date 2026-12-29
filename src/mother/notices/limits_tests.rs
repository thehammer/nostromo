//! The hourly cap (SR5), the loop guard (R10) and notice turns per local day
//! (SR9): MF2a-7 and the `wakes_by_day` half of MF2a-12.

use super::*;

use chrono::{Local, TimeZone};

use crate::mother::notices::limits::DayCount;

// ── the cap: six notice turns per focus per rolling hour ─────────────────────

/// Six notices for F, each run as a notice turn that queues nothing, inside
/// ten minutes. Returns when the first notice turn started.
fn six_notice_turns(r: &Rig) -> i64 {
    let mut first = None;
    for k in 0..6 {
        r.jobs(&[job(F, &format!("c{k}"), "succeeded")]);
        r.after(30 * SEC);
        assert_eq!(r.deliveries_to(F).len(), k + 1, "notice {k} is delivered");
        if first.is_none() {
            first = Some(r.now());
        }
        r.notice_turn(F);
        r.advance(MIN);
    }
    first.unwrap()
}

#[test]
fn the_seventh_notice_turn_inside_an_hour_is_held_for_the_cap_and_goes_when_the_hour_rolls() {
    let r = Rig::new();
    let first = six_notice_turns(&r);
    r.jobs(&[job(F, "seventh", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 6, "the seventh waits");
    assert_eq!(
        r.status("seventh"),
        (NoticeStatus::Held, Some(NoticeReason::Cap))
    );
    let held = r.focus(F).and_then(|f| f.held).expect("F shows a hold");
    assert_eq!(held.reason, NoticeReason::Cap);

    r.clock.set(first + HOUR - 1);
    r.tick();
    assert_eq!(r.deliveries().len(), 6, "not before the hour rolls");
    r.clock.set(first + HOUR);
    r.tick();
    let ds = r.deliveries();
    assert_eq!(ds.len(), 7, "delivered when the hour rolls");
    assert_eq!(ids(&ds[6].fresh), sorted(&["seventh"]));
    assert_eq!(r.status("seventh").0, NoticeStatus::Told);
}

#[test]
fn a_cap_hold_goes_behind_the_users_next_message() {
    let r = Rig::new();
    six_notice_turns(&r);
    r.jobs(&[job(F, "seventh", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 6);

    r.reply(F, Reply::Queued);
    r.cli_turn_starts(F);
    assert_eq!(
        r.deliveries().len(),
        6,
        "only the user's turn lifts the cap early"
    );
    r.turn_ends(F);
    r.user_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 7);
    assert_eq!(ids(&ds[6].fresh), sorted(&["seventh"]));
}

#[test]
fn changes_held_by_the_cap_are_combined_into_one_delivery() {
    let r = Rig::new();
    six_notice_turns(&r);
    r.jobs(&[job(F, "x", "succeeded")]);
    r.after(30 * SEC);
    r.after(MIN);
    r.jobs(&[job(F, "y", "failed")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 6);
    r.after(HOUR);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 7, "one delivery for everything held");
    assert_eq!(ids(&ds[6].fresh), sorted(&["x", "y"]));
    assert_one_advisory_last(&ds[6].fresh);
}

#[test]
fn a_delivery_made_after_a_turn_counts_toward_the_cap() {
    // Q3: a held delivery written behind another turn is a notice turn too.
    let r = Rig::new();
    for k in 0..5 {
        r.jobs(&[job(F, &format!("c{k}"), "succeeded")]);
        r.after(30 * SEC);
        r.notice_turn(F);
        r.advance(MIN);
    }
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "held", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(
        r.status("held"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning))
    );
    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    r.turn_ends(F);
    r.notice_turn(F);
    assert_eq!(r.wakes(F), 6);

    r.reply(F, Reply::Woke);
    let before = r.deliveries().len();
    r.jobs(&[job(F, "next", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(
        r.deliveries().len(),
        before,
        "the sixth notice turn reached the cap"
    );
    assert_eq!(
        r.status("next"),
        (NoticeStatus::Held, Some(NoticeReason::Cap))
    );
}

#[test]
fn turns_the_user_or_the_cli_started_never_count_toward_the_cap() {
    let r = Rig::new();
    for _ in 0..10 {
        r.user_turn_starts(F);
        r.turn_ends(F);
        r.cli_turn_starts(F);
        r.turn_ends(F);
    }
    for k in 0..6 {
        r.jobs(&[job(F, &format!("c{k}"), "succeeded")]);
        r.after(30 * SEC);
        assert_eq!(r.deliveries().len(), k + 1);
        r.notice_turn(F);
    }
}

// ── the loop guard ───────────────────────────────────────────────────────────

/// A notice turn (for the newest notice to F) in which the agent queues the
/// job `born` of its own focus, seen in the feed during the turn.
fn notice_turn_queueing(r: &Rig, born: &str) {
    r.notice_turn_starts(F);
    r.jobs(&[job(F, born, "queued")]);
    r.turn_ends(F);
}

/// `id` (queued earlier) finishes; its notice is due when the window closes.
fn finishes(r: &Rig, id: &str) {
    r.advance(MIN);
    r.jobs(&[job(F, id, "succeeded")]);
    r.after(30 * SEC);
}

#[test]
fn an_agent_that_queues_a_job_on_every_notice_gets_exactly_three_notice_turns() {
    let r = Rig::new();
    r.jobs(&[job(F, "seed", "succeeded")]);
    r.after(30 * SEC);
    notice_turn_queueing(&r, "n1");
    finishes(&r, "n1");
    notice_turn_queueing(&r, "n2");
    finishes(&r, "n2");
    notice_turn_queueing(&r, "n3");
    assert_eq!(r.deliveries().len(), 3);
    assert!(
        r.focus(F).expect("F has a chain").chain_held,
        "three notice turns in a row each queued a job"
    );
    match r.engine.state_msg() {
        crate::ipc::protocol::ServerMsg::MotherNoticeState { focuses, .. } => {
            assert!(focuses.iter().any(|f| f.tag == F && f.chain_held));
        }
        other => panic!("not a notice state frame: {other:?}"),
    }

    r.advance(MIN);
    r.jobs(&[job(F, "n3", "succeeded"), job(F, "x", "failed")]);
    r.after(30 * SEC);
    r.after(2 * HOUR);
    assert_eq!(r.deliveries().len(), 3, "the fourth waits for the user");
    for id in ["n3", "x"] {
        assert_eq!(
            r.status(id),
            (NoticeStatus::Held, Some(NoticeReason::LoopGuard)),
            "{id}"
        );
    }
    r.cli_turn_starts(F);
    r.turn_ends(F);
    assert_eq!(
        r.deliveries().len(),
        3,
        "only the user releases the loop guard"
    );

    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 4, "the user's turn releases exactly one delivery");
    assert_eq!(ids(&ds[3].fresh), sorted(&["n3", "x"]));
    assert_one_advisory_last(&ds[3].fresh);
    assert!(
        !r.focus(F).expect("F").chain_held,
        "the user's turn ends the chain"
    );
}

#[test]
fn a_job_stamped_during_a_notice_turn_is_notice_born() {
    let r = Rig::new();
    r.jobs(&[job(F, "seed", "succeeded")]);
    r.after(30 * SEC);
    for (born, prev) in [("m1", None), ("m2", Some("m1")), ("m3", Some("m2"))] {
        if let Some(prev) = prev {
            finishes(&r, prev);
        }
        r.notice_turn_starts(F);
        r.engine.note_job_origin(born, F);
        r.turn_ends(F);
        // The feed shows it only after the turn.
        r.jobs(&[job(F, born, "queued")]);
    }
    assert_eq!(r.deliveries().len(), 3);
    assert!(r.focus(F).expect("F").chain_held);
    finishes(&r, "m3");
    assert_eq!(r.deliveries().len(), 3);
    assert_eq!(
        r.status("m3"),
        (NoticeStatus::Held, Some(NoticeReason::LoopGuard))
    );
}

#[test]
fn a_notice_turn_that_queues_nothing_ends_the_chain() {
    let r = Rig::new();
    r.jobs(&[job(F, "seed", "succeeded")]);
    r.after(30 * SEC);
    notice_turn_queueing(&r, "n1");
    finishes(&r, "n1");
    notice_turn_queueing(&r, "n2");
    finishes(&r, "n2");
    r.notice_turn(F);
    finishes(&r, "other");
    assert_eq!(r.deliveries().len(), 4, "the chain was broken");
    assert!(!r.focus(F).expect("F").chain_held);
}

#[test]
fn a_user_turn_in_the_middle_ends_the_chain() {
    let r = Rig::new();
    r.jobs(&[job(F, "seed", "succeeded")]);
    r.after(30 * SEC);
    notice_turn_queueing(&r, "n1");
    finishes(&r, "n1");
    notice_turn_queueing(&r, "n2");
    r.user_turn_starts(F);
    r.turn_ends(F);
    finishes(&r, "n2");
    notice_turn_queueing(&r, "n3");
    finishes(&r, "n3");
    notice_turn_queueing(&r, "n4");
    finishes(&r, "n4");
    assert_eq!(r.deliveries().len(), 5, "two chains of two, never three");
    assert!(!r.focus(F).expect("F").chain_held);
}

#[test]
fn a_job_queued_by_another_focus_does_not_grow_the_chain() {
    let r = Rig::new();
    r.jobs(&[job(F, "seed", "succeeded")]);
    r.after(30 * SEC);
    for k in 0..4 {
        r.notice_turn_starts(F);
        r.jobs(&[job(G, &format!("g{k}"), "queued")]);
        r.turn_ends(F);
        finishes(&r, &format!("f{k}"));
    }
    assert_eq!(r.deliveries_to(F).len(), 5);
    assert!(!r.focus(F).expect("F").chain_held);
}

/// `job`, finished (same job, same creation time).
fn finished(job: &MotherJob) -> MotherJob {
    MotherJob {
        state: "succeeded".to_owned(),
        ..job.clone()
    }
}

/// Three notice turns in a row. After each turn's `Completed` the feed shows,
/// for the first time, a new job of F whose `created_at` is
/// `created_at(turn_started_ms, turn_ended_ms)`; that job then finishes so the
/// next notice is due. Returns the last such job.
fn three_notice_turns_with_jobs_seen_after_the_turn(
    r: &Rig,
    created_at: impl Fn(i64, i64) -> i64,
) -> MotherJob {
    r.jobs(&[job(F, "seed", "succeeded")]);
    r.after(30 * SEC);
    let mut previous: Option<MotherJob> = None;
    for k in 1..=3 {
        if let Some(p) = &previous {
            r.advance(MIN);
            r.jobs(&[finished(p)]);
            r.after(30 * SEC);
            assert_eq!(r.deliveries().len(), k, "notice {k} is delivered");
        }
        r.notice_turn_starts(F);
        let started = r.now();
        r.advance(15 * SEC);
        let ended = r.now();
        r.turn_ends(F);
        // The feed catches up later.
        r.advance(5 * SEC);
        let born = job(F, &format!("born{k}"), "queued").created(created_at(started, ended));
        r.jobs(std::slice::from_ref(&born));
        previous = Some(born);
    }
    previous.unwrap()
}

#[test]
fn a_job_created_during_a_notice_turn_counts_for_the_loop_guard_even_if_the_feed_shows_it_after_the_turn(
) {
    let r = Rig::new();
    let last = three_notice_turns_with_jobs_seen_after_the_turn(&r, |started, _| started + 5 * SEC);
    assert_eq!(r.deliveries().len(), 3);
    assert!(
        r.focus(F).expect("F has a chain").chain_held,
        "three notice turns in a row each queued a job (seen late)"
    );

    r.advance(MIN);
    r.jobs(&[finished(&last)]);
    r.after(30 * SEC);
    r.after(2 * HOUR);
    assert_eq!(r.deliveries().len(), 3, "the fourth waits for the user");
    assert_eq!(
        r.status("born3"),
        (NoticeStatus::Held, Some(NoticeReason::LoopGuard))
    );
    r.cli_turn_starts(F);
    r.turn_ends(F);
    assert_eq!(r.deliveries().len(), 3, "only the user releases the guard");

    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 4, "the user's turn releases it");
    assert_eq!(ids(&ds[3].fresh), sorted(&["born3"]));
    assert!(!r.focus(F).expect("F").chain_held);
}

#[test]
fn a_job_created_outside_the_notice_turn_never_counts_for_the_loop_guard_however_late_it_is_seen() {
    // Created long before the turn, or after it had ended: not the turn's job.
    type CreatedAt = fn(i64, i64) -> i64;
    let cases: [(&str, CreatedAt); 2] = [
        ("long before the turn", |_, _| T0 - HOUR),
        ("after the turn ended", |_, ended| ended + 3 * SEC),
    ];
    for (name, created_at) in cases {
        let r = Rig::new();
        let last = three_notice_turns_with_jobs_seen_after_the_turn(&r, created_at);
        assert!(
            !r.focus(F).expect("F").chain_held,
            "{name}: the chain grew without a notice-born job"
        );
        r.advance(MIN);
        r.jobs(&[finished(&last)]);
        r.after(30 * SEC);
        assert_eq!(r.deliveries().len(), 4, "{name}: the fourth is delivered");
    }
}

// ── wakes per local day ──────────────────────────────────────────────────────

fn local_noon(y: i32, m: u32, d: u32) -> i64 {
    Local
        .with_ymd_and_hms(y, m, d, 12, 0, 0)
        .single()
        .expect("an unambiguous local noon")
        .timestamp_millis()
}

fn local_day(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .expect("a local time")
        .format("%Y-%m-%d")
        .to_string()
}

/// `n` notices for `tag`, each run as a notice turn, with a user turn and a
/// CLI turn after each (which never count).
fn notice_turns(r: &Rig, tag: &str, n: usize, prefix: &str) {
    for k in 0..n {
        r.jobs(&[job(tag, &format!("{prefix}{k}"), "succeeded")]);
        r.after(30 * SEC);
        r.notice_turn(tag);
        r.user_turn_starts(tag);
        r.turn_ends(tag);
        r.cli_turn_starts(tag);
        r.turn_ends(tag);
        r.advance(MIN);
    }
}

#[test]
fn wakes_by_day_counts_notice_turns_per_local_day() {
    let day1 = local_noon(2026, 10, 20);
    let day2 = local_noon(2026, 10, 21);
    let r = Rig::new();
    r.clock.set(day1);
    notice_turns(&r, F, 3, "a");
    r.clock.set(day2);
    notice_turns(&r, F, 2, "b");
    assert_eq!(
        r.focus(F).expect("F has notice turns").wakes_by_day,
        vec![
            DayCount {
                day: local_day(day1),
                count: 3
            },
            DayCount {
                day: local_day(day2),
                count: 2
            },
        ]
    );
}

#[test]
fn wakes_by_day_reports_the_last_seven_local_days_oldest_first() {
    let r = Rig::new();
    let start = local_noon(2026, 10, 1);
    for d in 0..9 {
        r.clock.set(start + d * DAY);
        notice_turns(&r, F, 1, &format!("d{d}-"));
    }
    let days = r.focus(F).expect("F").wakes_by_day;
    assert_eq!(days.len(), 7, "{days:?}");
    assert_eq!(days.last().unwrap().day, local_day(r.now()));
    assert_eq!(days.first().unwrap().day, local_day(start + 2 * DAY));
    assert!(days.windows(2).all(|w| w[0].day < w[1].day));
}

#[test]
fn wakes_are_counted_per_focus() {
    let r = Rig::new();
    notice_turns(&r, F, 2, "f");
    notice_turns(&r, G, 1, "g");
    assert_eq!(r.wakes(F), 2);
    assert_eq!(r.wakes(G), 1);
}

// ── ready to merge: the cap and the loop guard ───────────────────────────────

const PR_URL: &str = "https://github.com/acme/repo/pull/7";

/// The agent pushed to PR 7 (the relay says so).
fn pushes(r: &Rig) {
    r.engine
        .ingest_relay(&crate::data::relay_client::RelayEvent {
            event_type: "pr.synchronize".to_owned(),
            repo: Some("acme/repo".to_owned()),
            number: Some(7),
            ..Default::default()
        });
}

/// F's job `j1` opened PR 7, succeeded, and F has been told so.
fn rig_with_a_told_pr_job() -> Rig {
    let r = Rig::with_pr_routing();
    r.jobs(&[job(F, "j1", "succeeded").with_pr(PR_URL)]);
    r.engine.claim_prs(&[], &[("acme/repo".to_owned(), 7)]);
    r.after(30 * SEC);
    r.notice_turn(F);
    r
}

fn ready(r: &Rig, k: usize) {
    assert!(r
        .engine
        .pr_ready("j1", &format!("required checks passed (head {k}{k}{k}{k})")));
}

#[test]
fn a_ready_notice_waits_for_the_hourly_cap() {
    let r = Rig::new();
    six_notice_turns(&r);
    assert!(r
        .engine
        .pr_ready("c0", "required checks passed (head 1a2b3c4d)"));
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 6);
    assert_eq!(
        r.status("c0"),
        (NoticeStatus::Held, Some(NoticeReason::Cap))
    );
}

#[test]
fn ready_turns_have_an_hourly_cap_of_their_own() {
    use crate::data::authored_prs::auto_tell::Outcome;
    let r = rig_with_a_told_pr_job();
    let first = r.now() + MIN;
    for k in 1..=6 {
        r.advance(MIN);
        ready(&r, k);
        r.after(30 * SEC);
        r.notice_turn(F);
    }
    assert_eq!(r.deliveries().len(), 7);
    let fate = || r.engine.job_ready_outcome("j1", 0);
    assert_eq!(fate(), Outcome::Told);

    // The seventh is put off; what needs attention is not.
    ready(&r, 7);
    assert_eq!(fate(), Outcome::Later);
    assert!(r.engine.pr_attention("j1", "merge conflicts"));
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 8);
    let sent = r.last_delivery(F).fresh;
    assert!(sent.contains("pr_needs_attention"), "{sent}");
    assert!(!sent.contains("pr_ready"), "{sent}");
    r.notice_turn(F);

    // The cap rolls: the first turn started after `first`.
    r.advance(first + HOUR + MIN - r.now());
    ready(&r, 8);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 9);
}

#[test]
fn taking_back_a_jobs_ready_notice_keeps_its_success() {
    let r = Rig::new();
    let done = [job(F, "j1", "succeeded").with_pr(PR_URL)];
    r.jobs(&done);
    ready(&r, 1);
    assert!(r.engine.retract_ready(Some("j1"), "acme/repo", 7));
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1);
    let sent = r.last_delivery(F).fresh;
    assert!(sent.contains("state=\"succeeded\""), "{sent}");
    assert!(!sent.contains("pr_ready"), "{sent}");
    assert!(!sent.contains("required checks"), "{sent}");
    // Told: too late to take back.
    r.notice_turn(F);
    ready(&r, 2);
    r.after(30 * SEC);
    r.notice_turn(F);
    assert!(!r.engine.retract_ready(Some("j1"), "acme/repo", 7));
}

#[test]
fn a_restart_forgets_a_waiting_ready_notice_and_keeps_the_jobs_own() {
    let r = Rig::with_store();
    r.jobs(&[]);
    let done = [job(F, "j1", "succeeded").with_pr(PR_URL)];
    r.jobs(&done);
    ready(&r, 1);
    let r = r.restart();
    r.jobs(&done);
    r.after(30 * SEC);
    r.user_turn_starts(F);
    r.turn_ends(F);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1, "{:?}", r.deliveries());
    let sent = r.last_delivery(F).fresh;
    assert!(sent.contains("state=\"succeeded\""), "{sent}");
    assert!(!sent.contains("pr_ready"), "{sent}");
}

#[test]
fn a_job_queued_in_a_ready_turn_wakes_nobody_for_quiet_news() {
    let r = rig_with_a_told_pr_job();
    let mut jobs = vec![
        job(F, "j1", "succeeded").with_pr(PR_URL),
        job(F, "q", "running").notify(NotifyLevel::Quiet),
    ];
    r.jobs(&jobs);
    ready(&r, 1);
    r.after(30 * SEC);
    let before = r.deliveries().len();
    r.notice_turn_starts(F);
    jobs[1] = job(F, "q", "succeeded").notify(NotifyLevel::Quiet);
    r.jobs(&jobs);
    r.after(30 * SEC);
    jobs.push(job(F, "n1", "queued"));
    r.jobs(&jobs);
    r.turn_ends(F);
    r.after(HOUR);
    assert_eq!(r.deliveries().len(), before);
    assert_eq!(r.status("q").0, NoticeStatus::Held);
}

#[test]
fn a_job_from_a_ready_turn_that_the_feed_shows_late_counts_for_the_loop_guard() {
    let r = rig_with_a_told_pr_job();
    let mut jobs = vec![job(F, "j1", "succeeded").with_pr(PR_URL)];
    for k in 1..=3 {
        r.advance(MIN);
        ready(&r, k);
        r.after(30 * SEC);
        r.notice_turn_starts(F);
        r.advance(SEC);
        let mut late = job(F, &format!("n{k}"), "queued");
        late.created_at = chrono::DateTime::from_timestamp_millis(r.now());
        r.advance(SEC);
        r.turn_ends(F);
        r.advance(SEC);
        jobs.push(late);
        r.jobs(&jobs);
    }
    assert!(r.focus(F).expect("F").chain_held);
}

#[test]
fn a_push_during_a_ready_only_turn_does_not_grow_the_loop_guard_chain() {
    let r = rig_with_a_told_pr_job();
    for k in 1..=5 {
        r.advance(MIN);
        ready(&r, k);
        r.after(30 * SEC);
        assert_eq!(r.deliveries().len(), k + 1, "ready notice {k}");
        r.notice_turn_starts(F);
        pushes(&r);
        r.turn_ends(F);
    }
    assert!(!r.focus(F).expect("F").chain_held);
}

#[test]
fn a_push_during_a_turn_that_carries_attention_and_ready_still_counts() {
    let r = rig_with_a_told_pr_job();
    for k in 1..=3 {
        r.advance(MIN);
        assert!(r.engine.pr_attention("j1", &format!("{k} failing checks")));
        ready(&r, k);
        r.after(30 * SEC);
        assert_eq!(r.deliveries().len(), k + 1, "notice {k}");
        r.notice_turn_starts(F);
        pushes(&r);
        r.turn_ends(F);
    }
    r.advance(MIN);
    ready(&r, 4);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 4, "the fourth waits for the user");
    assert_eq!(
        r.status("j1"),
        (NoticeStatus::Held, Some(NoticeReason::LoopGuard))
    );
}

#[test]
fn a_job_queued_during_a_ready_turn_still_counts_for_the_loop_guard() {
    let r = rig_with_a_told_pr_job();
    let mut jobs = vec![job(F, "j1", "succeeded").with_pr(PR_URL)];
    for k in 1..=3 {
        r.advance(MIN);
        ready(&r, k);
        r.after(30 * SEC);
        r.notice_turn_starts(F);
        jobs.push(job(F, &format!("n{k}"), "queued"));
        r.jobs(&jobs);
        r.turn_ends(F);
    }
    r.advance(MIN);
    ready(&r, 4);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 4);
    assert!(r.focus(F).expect("F").chain_held);
}
