//! The engine's behaviour over time: windows (MF2a-1), quiet changes and PR
//! events (MF2a-2), merging while the agent is busy (MF2a-3, engine side),
//! switches (MF2a-5), closed focuses, holds, expiry and restarts (MF2a-6), and
//! the notice record each job carries (§W).

use super::*;

use crate::ipc::protocol::ServerMsg;
use crate::mother::notices::detect::JobEvent;
use crate::mother::notices::{NoticeScope, SettingsError};
use crate::mother::JobsFeed;

// ── MF2a-1: one delivery at last + 30 s, never past first + 2 min ───────────

#[test]
fn each_waking_state_reaches_an_idle_focus_exactly_once_30_seconds_after_the_change() {
    for state in ["succeeded", "failed", "cancelled", "awaiting"] {
        let r = Rig::new();
        r.jobs(&[job(F, "j1", "running")]);
        r.advance(SEC);
        r.jobs(&[job(F, "j1", state).asking("Which region?")]);

        r.after(30 * SEC - 1);
        assert!(
            r.deliveries().is_empty(),
            "{state}: nothing before the window closes"
        );

        r.after(1);
        let ds = r.deliveries();
        assert_eq!(ds.len(), 1, "{state}: one delivery when the window closes");
        assert_eq!(ds[0].tag, F, "{state}: to the focus that queued it");
        let el = element_for(&ds[0].fresh, "j1").to_owned();
        assert_eq!(attr(&el, "state").as_deref(), Some(state), "{el}");
        assert_one_advisory_last(&ds[0].fresh);

        r.after(HOUR);
        r.after(HOUR);
        assert_eq!(r.deliveries().len(), 1, "{state}: never again");
        assert_eq!(r.status("j1"), (NoticeStatus::Told, None), "{state}");
    }
}

#[test]
fn a_change_while_the_window_is_open_joins_it_and_moves_its_end() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(20 * SEC);
    r.jobs(&[job(F, "a", "succeeded"), job(F, "b", "running")]);
    r.after(30 * SEC - 1);
    assert!(
        r.deliveries().is_empty(),
        "a quiet change while the window is open still moves its end"
    );
    r.after(1);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1);
    assert_eq!(ids(&ds[0].fresh), sorted(&["a", "b"]));
}

#[test]
fn a_window_with_a_change_every_20_seconds_closes_two_minutes_after_its_first_change() {
    let r = Rig::new();
    for (i, at) in [0, 20, 40, 60, 80, 100, 110].iter().enumerate() {
        r.clock.set(T0 + at * SEC);
        r.jobs(&[job(F, &format!("j{i}"), "succeeded")]);
        r.tick();
        assert!(r.deliveries().is_empty(), "still batching at +{at}s");
    }
    r.clock.set(T0 + 2 * MIN - 1);
    r.tick();
    assert!(r.deliveries().is_empty(), "not before first + 2 min");
    r.clock.set(T0 + 2 * MIN);
    r.tick();
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "one delivery at first + 2 min");
    assert_eq!(elements(&ds[0].fresh).len(), 7);
    assert_one_advisory_last(&ds[0].fresh);
}

#[test]
fn while_a_window_is_open_the_jobs_notice_is_held_for_batching() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")]);
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Batching))
    );
}

#[test]
fn each_focus_has_its_own_window_and_gets_only_its_own_jobs() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.advance(10 * SEC);
    r.jobs(&[job(F, "a", "succeeded"), job(G, "b", "failed")]);
    r.after(20 * SEC);
    assert_eq!(r.deliveries_to(F).len(), 1);
    assert!(r.deliveries_to(G).is_empty(), "G's window opened later");
    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["a"]));
    r.after(10 * SEC);
    assert_eq!(ids(&r.last_delivery(G).fresh), sorted(&["b"]));
}

// ── MF2a-2: quiet changes ride along, PR events ──────────────────────────────

#[test]
fn queued_ready_and_running_alone_never_deliver_and_appear_as_since_of_the_next_delivery() {
    let r = Rig::new();
    r.jobs(&[job(F, "q", "queued")]);
    r.after(MIN);
    r.jobs(&[job(F, "q", "ready")]);
    r.after(MIN);
    r.jobs(&[job(F, "q", "running")]);
    for _ in 0..6 {
        r.after(30 * MIN);
    }
    assert!(
        r.deliveries().is_empty(),
        "quiet changes never start a turn"
    );

    r.jobs(&[job(F, "q", "succeeded")]);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1);
    let el = element_for(&ds[0].fresh, "q");
    assert_eq!(attr(el, "state").as_deref(), Some("succeeded"));
    assert_eq!(
        attr(el, "since").as_deref(),
        Some("queued,ready,running"),
        "earlier states, oldest first"
    );
}

#[test]
fn a_retry_alone_never_delivers_and_rides_along_in_the_next_delivery() {
    let r = Rig::new();
    r.jobs(&[job(F, "r", "running")]);
    r.advance(SEC);
    r.jobs(&[job(F, "r", "failed")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1, "the failure is told");

    r.after(MIN);
    r.jobs(&[job(F, "r", "queued")]);
    for _ in 0..4 {
        r.after(30 * MIN);
    }
    assert_eq!(r.deliveries().len(), 1, "retry_started never starts a turn");

    r.jobs(&[job(F, "r", "running")]);
    r.after(MIN);
    r.jobs(&[job(F, "r", "succeeded")]);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2);
    let el = element_for(&ds[1].fresh, "r");
    assert_eq!(attr(el, "state").as_deref(), Some("succeeded"));
    assert_eq!(attr(el, "since").as_deref(), Some("retry_started,running"));
}

#[test]
fn a_quiet_change_of_another_job_rides_along_in_the_next_delivery() {
    let r = Rig::new();
    r.jobs(&[job(F, "quiet", "running")]);
    r.after(10 * MIN);
    assert!(r.deliveries().is_empty());
    r.jobs(&[job(F, "quiet", "running"), job(F, "loud", "succeeded")]);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1);
    assert_eq!(ids(&ds[0].fresh), sorted(&["loud", "quiet"]));
    assert_eq!(
        attr(element_for(&ds[0].fresh, "quiet"), "state").as_deref(),
        Some("running")
    );
    assert_one_advisory_last(&ds[0].fresh);
}

#[test]
fn a_pr_opened_then_success_within_30_seconds_is_one_wake_naming_both() {
    let pr = "https://github.com/acme/repo/pull/7";
    let r = Rig::new();
    r.jobs(&[job(F, "a", "running")]);
    r.after(MIN);
    r.jobs(&[job(F, "a", "running").with_pr(pr)]);
    r.after(10 * SEC);
    r.jobs(&[job(F, "a", "succeeded").with_pr(pr)]);

    r.after(30 * SEC - 1);
    assert!(
        r.deliveries().is_empty(),
        "the success moved the window's end"
    );
    r.after(1);
    r.after(HOUR);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "one wake for both changes");
    let el = element_for(&ds[0].fresh, "a");
    assert_eq!(attr(el, "state").as_deref(), Some("succeeded"));
    assert_eq!(attr(el, "since").as_deref(), Some("running,pr_opened"));
    assert_eq!(attr(el, "pr").as_deref(), Some(pr));
}

#[test]
fn a_pr_opened_with_nothing_final_gives_one_wake_for_pr_opened() {
    let pr = "https://github.com/acme/repo/pull/8";
    let r = Rig::new();
    r.jobs(&[job(F, "a", "running")]);
    r.after(MIN);
    r.jobs(&[job(F, "a", "running").with_pr(pr)]);
    r.after(30 * SEC);
    r.after(HOUR);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1);
    let el = element_for(&ds[0].fresh, "a");
    assert_eq!(attr(el, "state").as_deref(), Some("pr_opened"));
    assert_eq!(attr(el, "pr").as_deref(), Some(pr));
}

#[test]
fn a_merged_pr_wakes_once_however_often_it_is_reported() {
    let pr = "https://github.com/acme/repo/pull/9";
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded").with_pr(pr)]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1);

    r.after(5 * MIN);
    r.engine.pr_event("a", true);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "pr_merged wakes");
    let el = element_for(&ds[1].fresh, "a");
    assert_eq!(attr(el, "state").as_deref(), Some("pr_merged"));
    assert_eq!(attr(el, "pr").as_deref(), Some(pr));

    r.engine.pr_event("a", true);
    r.after(30 * SEC);
    r.after(HOUR);
    assert_eq!(r.deliveries().len(), 2, "a repeated merge says nothing");
}

#[test]
fn a_pr_that_needs_attention_wakes_the_jobs_focus_with_the_reason() {
    let pr = "https://github.com/acme/repo/pull/11";
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")
        .titled("Fix the export")
        .with_pr(pr)]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1);

    assert!(r.engine.pr_attention("a", "failing checks: \"build\""));
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Batching))
    );
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "one delivery, when the window closes");
    assert_eq!(ds[1].tag, F);
    let el = element_for(&ds[1].fresh, "a");
    assert_eq!(attr(el, "state").as_deref(), Some("pr_needs_attention"));
    // Inside the attribute the quotes around a check name are escaped, so the
    // name cannot end the attribute.
    assert_eq!(
        attr(el, "reason").as_deref(),
        Some("failing checks: &quot;build&quot;")
    );
    assert_eq!(attr(el, "title").as_deref(), Some("Fix the export"));
    assert_eq!(attr(el, "pr").as_deref(), Some(pr));
    assert_eq!(r.status("a"), (NoticeStatus::Told, None));
    assert_eq!(r.notice("a").last_state, Some(JobEvent::PrNeedsAttention));
}

#[test]
fn a_pr_needing_attention_again_for_another_reason_is_told_again_and_the_reason_does_not_linger() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded").with_pr("https://github.com/acme/repo/pull/12")]);
    r.after(30 * SEC);
    r.notice_turn(F);

    assert!(r.engine.pr_attention("a", "failing checks: \"build\""));
    // The facts moved before the window closed: one notice, the newest reason.
    assert!(r.engine.pr_attention("a", "changes requested by alice"));
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 2);
    let el_text = r.last_delivery(F).fresh;
    assert_eq!(
        attr(element_for(&el_text, "a"), "reason").as_deref(),
        Some("changes requested by alice")
    );
    r.notice_turn(F);

    assert!(r.engine.pr_attention("a", "failing checks: \"lint\""));
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 3, "a later state is news again");
    r.notice_turn(F);

    // The merge that follows carries no reason from before.
    r.engine.pr_event("a", true);
    r.after(30 * SEC);
    let merged = r.last_delivery(F).fresh;
    let el = element_for(&merged, "a");
    assert_eq!(attr(el, "state").as_deref(), Some("pr_merged"));
    assert_eq!(attr(el, "reason"), None);
}

#[test]
fn a_pr_needing_attention_obeys_the_focus_switch_and_tells_nobody_without_a_verified_focus() {
    let r = Rig::new();
    r.jobs(&[
        job(F, "a", "succeeded"),
        job(G, "b", "succeeded"),
        job_of_kind(OriginKind::Unverified, Some(F), "c", "succeeded"),
    ]);
    r.after(30 * SEC);
    let before = r.deliveries().len();

    set_focus(&r, F, NotifyLevel::Off);
    assert!(
        r.engine.pr_attention("a", "1 failing check"),
        "routed, then dropped"
    );
    assert!(
        !r.engine.pr_attention("c", "1 failing check"),
        "nobody to tell"
    );
    assert!(!r.engine.pr_attention("no-such-job", "1 failing check"));
    r.after(HOUR);
    assert_eq!(r.deliveries().len(), before);
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Dropped, Some(NoticeReason::FocusOff))
    );

    assert!(r.engine.pr_attention("b", "1 failing check"));
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), before + 1, "G is told");
}

#[test]
fn the_engine_says_what_became_of_a_pr_attention_notice() {
    use crate::data::authored_prs::auto_tell::{Outcome, Teller};
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded"), job(G, "b", "succeeded")]);
    r.after(30 * SEC);
    r.notice_turn(F);
    r.notice_turn(G);
    let engine: &dyn Teller = r.engine.as_ref();

    let sent = r.now();
    assert!(engine.tell("a", "1 failing check"));
    assert_eq!(engine.outcome("a", sent), Outcome::Waiting, "batching");
    r.after(30 * SEC);
    assert_eq!(engine.outcome("a", sent), Outcome::Told);
    // An older told entry is not this notice's.
    assert_eq!(engine.outcome("a", r.now() + 1), Outcome::Waiting);

    // Told together with a later state, the notice still counts as told.
    r.notice_turn(F);
    let sent = r.now();
    assert!(engine.tell("a", "2 failing checks"));
    r.engine.pr_event("a", true);
    r.after(30 * SEC);
    assert_eq!(r.notice("a").last_state, Some(JobEvent::PrMerged));
    assert_eq!(engine.outcome("a", sent), Outcome::Told);

    set_focus(&r, G, NotifyLevel::Off);
    let sent = r.now();
    assert!(engine.tell("b", "1 failing check"));
    assert_eq!(engine.outcome("b", sent), Outcome::NotTold, "dropped");
    assert_eq!(engine.outcome("no-such-job", sent), Outcome::NotTold);
}

#[test]
fn a_closed_pr_is_quiet_and_rides_along_in_the_next_delivery() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded").with_pr("https://github.com/acme/repo/pull/10")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1);

    r.engine.pr_event("a", false);
    r.after(HOUR);
    r.after(HOUR);
    assert_eq!(r.deliveries().len(), 1, "pr_closed alone never wakes");

    r.jobs(&[job(F, "b", "succeeded")]);
    r.after(30 * SEC);
    let msg = r.last_delivery(F).fresh;
    assert_eq!(
        attr(element_for(&msg, "a"), "state").as_deref(),
        Some("pr_closed")
    );
}

#[test]
fn a_job_first_seen_in_a_waking_state_after_bootstrap_counts_as_a_change() {
    let r = Rig::new();
    r.jobs(&[job(F, "fresh", "failed")
        .failing_with("timeout")
        .costing(1.5)]);
    r.after(30 * SEC);
    let msg = r.last_delivery(F).fresh;
    let el = element_for(&msg, "fresh");
    assert_eq!(attr(el, "state").as_deref(), Some("failed"));
    assert_eq!(attr(el, "reason").as_deref(), Some("failure: timeout"));
    assert_eq!(attr(el, "cost_usd").as_deref(), Some("1.50"));
    assert_eq!(attr(el, "since"), None, "nothing earlier to report");
}

// ── MF2a-3 (engine side): one message while the agent is busy ───────────────

#[test]
fn notices_arriving_while_a_turn_runs_are_merged_into_one_message_with_one_advisory_line() {
    let r = Rig::new();
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    let first = r.last_delivery(F);
    assert_eq!(ids(&first.fresh), sorted(&["a"]));
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Busy)),
        "queued behind the turn: not told yet"
    );

    r.reply(F, Reply::Replaced);
    r.advance(10 * SEC);
    r.jobs(&[job(F, "a", "succeeded"), job(F, "b", "failed")]);
    r.after(30 * SEC);
    let ds = r.deliveries_to(F);
    assert_eq!(ds.len(), 2);
    let second = &ds[1];
    assert_eq!(
        ids(&second.merged),
        sorted(&["a", "b"]),
        "the merged text carries what is still waiting"
    );
    assert_one_advisory_last(&second.merged);
    assert_eq!(
        ids(&second.fresh),
        sorted(&["b"]),
        "fresh is only the new news"
    );
    assert_one_advisory_last(&second.fresh);
    assert_ne!(first.key, second.key, "a new generation");

    r.notice_turn_starts(F);
    for id in ["a", "b"] {
        let n = r.notice(id);
        assert_eq!(n.status, NoticeStatus::Told, "{id}");
        assert!(
            !n.history.last().expect("a history entry").wake,
            "{id}: written behind a turn, not a wake"
        );
    }
    let delivered = r.audit_events("job_notice_delivered");
    let last = delivered.last().expect("a delivery audit");
    assert_eq!(last["combined"], 2);
    assert_eq!(last["wake"], false);
}

#[test]
fn a_job_that_moves_again_while_its_notice_waits_is_one_element_in_the_merged_message() {
    // §W: one element per job. The job asked a question (queued behind the
    // turn), then resumed and finished before that turn ended: the merged
    // message reports it once, newest state last.
    let r = Rig::new();
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "a", "awaiting").asking("Which one?")]);
    r.after(30 * SEC);
    r.reply(F, Reply::Replaced);
    r.advance(5 * SEC);
    r.jobs(&[job(F, "a", "running")]);
    r.advance(5 * SEC);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    let merged = r.last_delivery(F).merged;
    let for_a: Vec<&str> = elements(&merged)
        .into_iter()
        .filter(|e| attr(e, "id").as_deref() == Some("a"))
        .collect();
    assert_eq!(for_a.len(), 1, "one element for the job:\n{merged}");
    assert_eq!(attr(for_a[0], "state").as_deref(), Some("succeeded"));
    let since = attr(for_a[0], "since").unwrap_or_default();
    assert!(
        since.starts_with("awaiting"),
        "the earlier states of this delivery, oldest first: {since}"
    );
    assert_one_advisory_last(&merged);
}

#[test]
fn a_queued_notice_is_told_when_its_turn_starts() {
    let r = Rig::new();
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.status("a").0, NoticeStatus::Held);
    r.user_turn_starts(F);
    assert_eq!(
        r.status("a").0,
        NoticeStatus::Held,
        "a user's turn starting is not the notice's turn"
    );
    r.turn_ends(F);
    r.notice_turn_starts(F);
    assert_eq!(r.status("a"), (NoticeStatus::Told, None));
    assert!(!r.notice("a").history.last().unwrap().wake);
}

#[test]
fn an_idle_wake_is_told_at_once() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    let n = r.notice("a");
    assert_eq!(n.status, NoticeStatus::Told);
    assert!(n.history.last().unwrap().wake);
    let delivered = r.audit_events("job_notice_delivered");
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["wake"], true);
    assert_eq!(delivered[0]["combined"], 1);
    assert_eq!(delivered[0]["focus"], F);
    assert_eq!(delivered[0]["job_ids"], serde_json::json!(["a"]));
}

#[test]
fn deliveries_wait_while_the_focus_runs_a_notice_turn_and_go_when_it_ends() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.notice_turn_starts(F);

    r.jobs(&[job(F, "b", "succeeded")]);
    r.after(30 * SEC);
    r.after(5 * MIN);
    assert_eq!(
        r.deliveries().len(),
        1,
        "nothing while the notice turn runs"
    );
    assert_eq!(
        r.status("b"),
        (NoticeStatus::Held, Some(NoticeReason::Busy))
    );
    let held = r.focus(F).and_then(|f| f.held).expect("F shows a hold");
    assert_eq!(held.reason, NoticeReason::Busy);
    assert_eq!(held.count, 1);

    r.turn_ends(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "delivered when the notice turn ends");
    assert_eq!(ids(&ds[1].fresh), sorted(&["b"]));
}

// ── MF2a-5: switches ─────────────────────────────────────────────────────────

fn set_focus(r: &Rig, tag: &str, mode: NotifyLevel) {
    r.engine
        .apply_settings(NoticeScope::Focus, Some(tag), Some(mode), None)
        .expect("a valid focus setting");
}

fn set_global(r: &Rig, enabled: bool) {
    r.engine
        .apply_settings(NoticeScope::Global, None, None, Some(enabled))
        .expect("a valid global setting");
}

#[test]
fn a_focus_set_off_gets_nothing_and_holds_nothing() {
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Off);
    r.jobs(&[job(F, "a", "running")]);
    r.advance(SEC);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.cli_turn_starts(F);
    r.user_turn_starts(F);
    r.after(2 * HOUR);
    assert!(r.deliveries().is_empty());
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Dropped, Some(NoticeReason::FocusOff))
    );
    let f = r.focus(F).expect("F has a mode set");
    assert_eq!(f.mode, NotifyLevel::Off);
    assert_eq!(f.held, None, "nothing is held for an Off focus");
}

#[test]
fn setting_a_focus_off_drops_what_was_waiting_and_takes_back_a_queued_notice() {
    let r = Rig::new();
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "queued-already", "succeeded")]);
    r.after(30 * SEC);
    r.jobs(&[job(F, "batching", "succeeded")]);

    set_focus(&r, F, NotifyLevel::Off);
    assert!(
        r.withdrawn().contains(&F.to_owned()),
        "the queued notice is taken back"
    );
    for id in ["queued-already", "batching"] {
        assert_eq!(
            r.status(id),
            (NoticeStatus::Dropped, Some(NoticeReason::FocusOff)),
            "{id}"
        );
    }
    r.after(HOUR);
    r.user_turn_starts(F);
    assert_eq!(r.deliveries().len(), 1, "nothing after the switch");
    assert_eq!(r.focus(F).and_then(|f| f.held), None);
}

#[test]
fn global_off_means_no_delivery_to_any_focus_until_it_is_back_on() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded"), job(G, "b", "failed")]);
    set_global(&r, false);
    let withdrawn = r.withdrawn();
    assert!(withdrawn.contains(&F.to_owned()) && withdrawn.contains(&G.to_owned()));
    for id in ["a", "b"] {
        assert_eq!(
            r.status(id),
            (NoticeStatus::Dropped, Some(NoticeReason::GlobalOff)),
            "{id}"
        );
    }
    r.jobs(&[job(F, "c", "cancelled")]);
    assert_eq!(
        r.status("c"),
        (NoticeStatus::Dropped, Some(NoticeReason::GlobalOff))
    );
    r.after(HOUR);
    r.user_turn_starts(F);
    r.user_turn_starts(G);
    assert!(r.deliveries().is_empty());
    match r.engine.state_msg() {
        ServerMsg::MotherNoticeState { enabled, .. } => assert!(!enabled),
        other => panic!("not a notice state frame: {other:?}"),
    }

    set_global(&r, true);
    r.jobs(&[job(F, "d", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["d"]));
}

#[test]
fn a_quiet_focus_is_never_woken_and_gets_one_combined_message_after_its_next_turn_starts() {
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Quiet);
    r.jobs(&[job(F, "a", "succeeded"), job(F, "b", "failed")]);
    r.after(30 * SEC);
    r.after(3 * HOUR);
    assert!(r.deliveries().is_empty(), "Quiet never wakes");
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Quiet))
    );

    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "one message after the turn starts");
    assert_eq!(ids(&ds[0].fresh), sorted(&["a", "b"]));
    assert_one_advisory_last(&ds[0].fresh);

    r.turn_ends(F);
    r.notice_turn_starts(F);
    assert_eq!(r.status("a").0, NoticeStatus::Told);
    assert_eq!(r.status("b").0, NoticeStatus::Told);
}

#[test]
fn a_quiet_focus_releases_after_a_turn_of_any_author() {
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Quiet);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(HOUR);
    r.reply(F, Reply::Queued);
    r.cli_turn_starts(F);
    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["a"]));
}

#[test]
fn switching_a_focus_to_quiet_while_a_window_is_open_stops_the_wake() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")]);
    set_focus(&r, F, NotifyLevel::Quiet);
    r.after(30 * SEC);
    r.after(HOUR);
    assert!(r.deliveries().is_empty());
    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    assert_eq!(r.deliveries().len(), 1);
}

#[test]
fn switching_quiet_back_to_wake_does_not_wake_for_what_is_held() {
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Quiet);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    set_focus(&r, F, NotifyLevel::Wake);
    r.after(30 * SEC);
    r.after(HOUR);
    assert!(r.deliveries().is_empty(), "held items go at the next turn");
    r.reply(F, Reply::Queued);
    r.cli_turn_starts(F);
    assert_eq!(r.deliveries().len(), 1);
}

#[test]
fn a_quiet_focus_is_not_woken_when_a_notice_turn_ends() {
    // Quiet means no wake (MF2a-5). A change that arrives while a Quiet
    // focus runs a notice turn waits for the focus's next turn to start; it
    // does not start a turn of its own when this one ends.
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Quiet);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    assert_eq!(r.deliveries().len(), 1);
    r.turn_ends(F);
    r.notice_turn_starts(F);

    r.jobs(&[job(F, "b", "succeeded")]);
    r.after(30 * SEC);
    // The session is idle once this turn ends: a delivery now would wake it.
    r.reply(F, Reply::Woke);
    r.turn_ends(F);
    r.after(HOUR);
    assert_eq!(
        r.deliveries().len(),
        1,
        "b must not wake the Quiet focus after the notice turn"
    );
    assert_eq!(r.status("b").0, NoticeStatus::Held);

    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["b"]));
}

#[test]
fn a_job_set_to_notify_off_is_never_told_under_a_waking_focus() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded").notify(NotifyLevel::Off)]);
    r.after(30 * SEC);
    r.user_turn_starts(F);
    r.after(HOUR);
    assert!(r.deliveries().is_empty());
    assert_eq!(r.status("a").0, NoticeStatus::Dropped);
}

#[test]
fn a_job_set_to_wake_does_not_wake_a_quiet_focus() {
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Quiet);
    r.jobs(&[job(F, "a", "succeeded").notify(NotifyLevel::Wake)]);
    r.after(30 * SEC);
    r.after(HOUR);
    assert!(r.deliveries().is_empty());
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Quiet))
    );
}

#[test]
fn a_job_set_to_quiet_does_not_wake_a_waking_focus() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded").notify(NotifyLevel::Quiet)]);
    r.after(30 * SEC);
    r.after(HOUR);
    assert!(r.deliveries().is_empty());
    r.reply(F, Reply::Queued);
    r.cli_turn_starts(F);
    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["a"]));
}

#[test]
fn settings_survive_a_restart() {
    let r = Rig::with_store();
    r.jobs(&[]);
    set_focus(&r, F, NotifyLevel::Quiet);
    set_focus(&r, G, NotifyLevel::Off);
    set_global(&r, false);

    let r = r.restart();
    match r.engine.state_msg() {
        ServerMsg::MotherNoticeState { enabled, focuses } => {
            assert!(!enabled, "global off survives");
            let mode = |tag: &str| focuses.iter().find(|f| f.tag == tag).map(|f| f.mode);
            assert_eq!(mode(F), Some(NotifyLevel::Quiet));
            assert_eq!(mode(G), Some(NotifyLevel::Off));
        }
        other => panic!("not a notice state frame: {other:?}"),
    }

    set_global(&r, true);
    r.jobs(&[job(F, "a", "succeeded"), job(G, "b", "succeeded")]);
    r.after(30 * SEC);
    r.after(HOUR);
    assert!(
        r.deliveries().is_empty(),
        "Quiet and Off are still honoured"
    );
    assert_eq!(r.status("b").0, NoticeStatus::Dropped);
}

#[test]
fn incomplete_settings_are_refused_and_change_nothing() {
    let r = Rig::new();
    assert_eq!(
        r.engine
            .apply_settings(NoticeScope::Focus, None, Some(NotifyLevel::Off), None),
        Err(SettingsError::FocusNeedsTagAndMode)
    );
    assert_eq!(
        r.engine
            .apply_settings(NoticeScope::Focus, Some(F), None, None),
        Err(SettingsError::FocusNeedsTagAndMode)
    );
    assert!(r
        .engine
        .apply_settings(NoticeScope::Focus, Some(""), Some(NotifyLevel::Off), None)
        .is_err());
    assert_eq!(
        r.engine
            .apply_settings(NoticeScope::Global, None, None, None),
        Err(SettingsError::GlobalNeedsEnabled)
    );
    assert!(r.engine.enabled());
    assert!(r.audit_events("mother_notice_settings_changed").is_empty());
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1, "F is still Wake");
}

#[test]
fn settings_changes_and_refusals_are_audited_with_enums_only() {
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Quiet);
    set_global(&r, false);
    r.engine.audit_settings_refused("local_other");

    let changed = r.audit_events("mother_notice_settings_changed");
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0]["scope"], "focus");
    assert_eq!(changed[0]["focus"], F);
    assert_eq!(changed[0]["mode"], "quiet");
    assert_eq!(changed[1]["scope"], "global");
    assert_eq!(changed[1]["enabled"], false);
    let refused = r.audit_events("mother_notice_settings_refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["peer"], "local_other");
}

// ── MF2a-6: closed focus, not running, expiry, restart ───────────────────────

#[test]
fn a_closed_focus_gets_nothing_and_its_jobs_say_not_sent_focus_closed() {
    let r = Rig::new();
    r.jobs(&[job(F, "pending", "succeeded")]);
    r.engine.on_registry(&[G.to_owned()], &[F.to_owned()]);
    r.after(30 * SEC);
    assert_eq!(
        r.status("pending"),
        (NoticeStatus::NotSent, Some(NoticeReason::FocusClosed))
    );

    r.jobs(&[job(F, "later", "failed")]);
    r.after(30 * SEC);
    r.cli_turn_starts(F);
    r.after(HOUR);
    assert!(
        r.deliveries_to(F).is_empty(),
        "nothing is delivered to a closed focus"
    );
    assert_eq!(
        r.status("later"),
        (NoticeStatus::NotSent, Some(NoticeReason::FocusClosed))
    );
    let dropped = r.audit_events("job_notice_dropped");
    assert!(
        dropped
            .iter()
            .any(|d| d["focus"] == F && d["reason"] == "focus_closed"),
        "{dropped:?}"
    );

    r.jobs(&[job(G, "other", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries_to(G).len(), 1, "other focuses are unaffected");
}

#[test]
fn a_held_notice_for_a_focus_that_closes_is_dropped_as_not_sent() {
    let r = Rig::new();
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.status("a").0, NoticeStatus::Held);
    r.engine.on_registry(&[], &[F.to_owned()]);
    r.tick();
    assert_eq!(
        r.status("a"),
        (NoticeStatus::NotSent, Some(NoticeReason::FocusClosed))
    );
    r.reply(F, Reply::Woke);
    r.user_turn_starts(F);
    assert_eq!(r.deliveries().len(), 1, "only the failed attempt");
}

#[test]
fn a_focus_without_a_running_session_holds_until_its_next_turn_starts() {
    let r = Rig::new();
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning))
    );
    let held = r.focus(F).and_then(|f| f.held).expect("F shows a hold");
    assert_eq!(held.reason, NoticeReason::SessionNotRunning);
    assert_eq!(held.count, 1);
    let attempts = r.deliveries().len();

    // The session comes back, idle. Nothing is written until a turn starts.
    r.reply(F, Reply::Woke);
    r.after(5 * MIN);
    r.after(HOUR);
    assert_eq!(
        r.deliveries().len(),
        attempts,
        "a held notice waits for the focus's next turn, it does not wake"
    );

    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    let d = r.last_delivery(F);
    assert_eq!(ids(&d.fresh), sorted(&["a"]));
    r.turn_ends(F);
    r.notice_turn_starts(F);
    assert_eq!(r.status("a").0, NoticeStatus::Told);
    assert_eq!(r.wakes(F), 1, "that delivery is a notice turn (Q3)");
}

#[test]
fn a_not_running_hold_is_released_by_a_turn_of_any_author() {
    let r = Rig::new();
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    let attempts = r.deliveries().len();
    r.reply(F, Reply::Queued);
    r.cli_turn_starts(F);
    assert_eq!(r.deliveries().len(), attempts + 1);
    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["a"]));
}

#[test]
fn a_hold_older_than_24_hours_is_dropped_and_audited_as_expired() {
    let r = Rig::new();
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.after(23 * HOUR);
    assert_eq!(
        r.status("a").0,
        NoticeStatus::Held,
        "younger than 24 h: kept"
    );
    r.after(2 * HOUR);
    assert_eq!(
        r.status("a").0,
        NoticeStatus::Dropped,
        "older than 24 h: dropped"
    );
    let dropped = r.audit_events("job_notice_dropped");
    assert!(
        dropped
            .iter()
            .any(|d| d["focus"] == F && d["reason"] == "expired"),
        "{dropped:?}"
    );
    let attempts = r.deliveries().len();
    r.reply(F, Reply::Woke);
    r.user_turn_starts(F);
    assert_eq!(
        r.deliveries().len(),
        attempts,
        "an expired notice is never sent"
    );
    assert_eq!(r.focus(F).and_then(|f| f.held), None);
}

#[test]
fn the_first_run_ever_announces_nothing() {
    let r = Rig::with_store();
    r.jobs(&[
        job(F, "a", "succeeded"),
        job(F, "b", "awaiting").asking("Which one?"),
        job(F, "c", "failed").with_pr("https://github.com/acme/repo/pull/1"),
    ]);
    r.after(30 * SEC);
    r.jobs(&[
        job(F, "a", "succeeded"),
        job(F, "b", "awaiting").asking("Which one?"),
        job(F, "c", "failed").with_pr("https://github.com/acme/repo/pull/1"),
    ]);
    r.after(HOUR);
    r.user_turn_starts(F);
    assert!(r.deliveries().is_empty(), "what was there was never news");
    assert!(
        r.store_path.as_ref().unwrap().exists(),
        "the first look is recorded"
    );

    r.jobs(&[job(F, "d", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["d"]));
}

#[test]
fn a_job_that_finished_while_the_daemon_was_down_is_announced_once_and_never_again() {
    let r = Rig::with_store();
    r.jobs(&[job(F, "a", "running")]);
    r.after(HOUR);
    assert!(r.deliveries().is_empty());

    // Down; the job succeeds meanwhile.
    let r = r.restart();
    r.advance(HOUR);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.after(HOUR);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "exactly one notice after the restart");
    assert_eq!(
        attr(element_for(&ds[0].fresh, "a"), "state").as_deref(),
        Some("succeeded")
    );

    let r = r.restart();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.after(HOUR);
    r.user_turn_starts(F);
    assert!(r.deliveries().is_empty(), "a second restart says nothing");
}

#[test]
fn a_restart_while_a_window_is_open_still_announces_the_change_exactly_once() {
    let r = Rig::with_store();
    r.jobs(&[]);
    r.jobs(&[job(F, "a", "running")]);
    r.advance(SEC);
    r.jobs(&[job(F, "a", "succeeded")]);

    let r = r.restart();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(2 * MIN);
    r.user_turn_starts(F);
    r.after(HOUR);
    assert_eq!(r.deliveries().len(), 1);

    let r = r.restart();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(2 * MIN);
    r.user_turn_starts(F);
    assert!(r.deliveries().is_empty());
}

#[test]
fn a_notice_held_for_a_stopped_session_survives_a_restart() {
    let r = Rig::with_store();
    r.jobs(&[]);
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.status("a").0, NoticeStatus::Held);

    let r = r.restart();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(2 * MIN);
    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "delivered once after the restart");
    assert_eq!(ids(&ds[0].fresh), sorted(&["a"]));
}

#[test]
fn a_notice_queued_but_unwritten_when_the_daemon_stopped_is_delivered_once_after_the_restart() {
    let r = Rig::with_store();
    r.jobs(&[]);
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1);

    let r = r.restart();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(2 * MIN);
    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    r.after(HOUR);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "the lost message is delivered once");
    r.turn_ends(F);
    r.notice_turn_starts(F);
    assert_eq!(r.status("a").0, NoticeStatus::Told);
}

#[test]
fn a_notice_left_waiting_by_a_build_before_jonesys_hub_is_delivered_once_with_all_it_said() {
    let pr = "https://github.com/acme/repo/pull/12";
    let r = Rig::with_store();
    r.jobs(&[]);
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")
        .titled("Fix the export")
        .with_pr(pr)
        .costing(2.5)]);
    r.after(30 * SEC);
    assert_eq!(
        r.status("a").0,
        NoticeStatus::Held,
        "the session is not running"
    );

    // That build kept a waiting item as the notice itself, not as an event item.
    r.edit_store_file(|json| {
        let items = json["focuses"][F]["bucket"]["items"]
            .as_array_mut()
            .expect("the store holds F's waiting items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["item"]["subject"], "mother://job/a");
        items[0]["item"] = serde_json::json!({
            "job_id": "a",
            "title": "Fix the export",
            "states": ["pr_opened", "succeeded"],
            "pr_url": pr,
            "cost_usd": 2.5,
        });
    });

    let r = r.restart();
    r.jobs(&[job(F, "a", "succeeded")
        .titled("Fix the export")
        .with_pr(pr)
        .costing(2.5)]);
    r.reply(F, Reply::Queued);
    r.user_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "delivered once after the restart");
    let el = element_for(&ds[0].fresh, "a");
    assert_eq!(attr(el, "state").as_deref(), Some("succeeded"));
    assert_eq!(attr(el, "since").as_deref(), Some("pr_opened"));
    assert_eq!(attr(el, "title").as_deref(), Some("Fix the export"));
    assert_eq!(attr(el, "pr").as_deref(), Some(pr));
    assert_eq!(attr(el, "cost_usd").as_deref(), Some("2.50"));
}

#[test]
fn one_report_of_a_merge_tells_every_job_on_that_pr_and_a_report_per_job_adds_nothing() {
    let pr = "https://github.com/acme/repo/pull/13";
    let r = Rig::with_store();
    r.jobs(&[]);
    let feed = [
        job(F, "first", "succeeded").with_pr(pr),
        job(G, "fixup", "succeeded").with_pr(pr),
    ];
    r.jobs(&feed);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 2, "each focus heard of its own job");

    // The GitHub source reports the merge once, on the PR. Both focuses claimed
    // that PR (each about its own job), so both hear it.
    r.engine.pr_event("first", true);
    r.after(30 * SEC);
    let to_f = r.last_delivery(F).fresh;
    let to_g = r.last_delivery(G).fresh;
    assert_eq!(
        attr(element_for(&to_f, "first"), "state").as_deref(),
        Some("pr_merged")
    );
    assert_eq!(
        attr(element_for(&to_g, "fixup"), "state").as_deref(),
        Some("pr_merged")
    );
    assert_eq!(r.deliveries().len(), 4);

    // The tracker's own report for the second job, and a restart, add nothing.
    r.engine.pr_event("fixup", true);
    r.after(HOUR);
    let r = r.restart();
    r.jobs(&feed);
    r.engine.pr_event("fixup", true);
    r.engine.pr_event("first", true);
    r.after(HOUR);
    assert!(r.deliveries().is_empty(), "nothing is announced again");
    assert_eq!(r.engine.pr_candidates(), Some(Vec::new()), "nor probed");
}

#[test]
fn a_change_dropped_by_a_switch_is_not_announced_after_a_restart_or_when_the_switch_is_back_on() {
    let r = Rig::with_store();
    r.jobs(&[]);
    set_focus(&r, F, NotifyLevel::Off);
    r.jobs(&[job(F, "a", "succeeded")]);
    let r = r.restart();
    set_focus(&r, F, NotifyLevel::Wake);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(HOUR);
    r.user_turn_starts(F);
    assert!(r.deliveries().is_empty());
}

// ── announced once across a restart, whatever the last notice said ───────────

const PR: &str = "https://github.com/acme/repo/pull/7";

/// The daemon has restarted and the feed shows `feed` again. Nothing is said
/// about those jobs however long the windows and whoever speaks, and a job
/// that turns up afterwards is announced alone (the silence is not a switch
/// left off).
fn assert_nothing_is_re_announced(r: &Rig, feed: &[MotherJob]) {
    r.jobs(feed);
    r.after(2 * MIN);
    r.after(HOUR);
    r.user_turn_starts(F);
    r.turn_ends(F);
    assert!(
        r.deliveries().is_empty(),
        "a restart re-announced a job that was already told: {:#?}",
        r.deliveries()
    );

    let mut later = feed.to_vec();
    later.push(job(F, "late", "succeeded"));
    r.jobs(&later);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 1, "exactly the new job is announced: {ds:#?}");
    assert_eq!(ids(&ds[0].fresh), sorted(&["late"]), "{}", ds[0].fresh);
    assert_eq!(ids(&ds[0].merged), sorted(&["late"]), "{}", ds[0].merged);
}

#[test]
fn a_job_told_its_pr_was_merged_is_not_announced_again_after_a_restart() {
    let a = || job(F, "a", "succeeded").with_pr(PR);
    let r = Rig::with_store();
    r.jobs(&[]);
    r.jobs(&[a()]);
    r.after(30 * SEC);
    r.engine.pr_event("a", true);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "succeeded, then the merge: {ds:#?}");
    assert_eq!(
        attr(element_for(&ds[1].fresh, "a"), "state").as_deref(),
        Some("pr_merged")
    );

    let r = r.restart();
    assert_nothing_is_re_announced(&r, &[a()]);
}

#[test]
fn a_job_told_its_pr_opened_after_it_succeeded_is_not_announced_again_after_a_restart() {
    let r = Rig::with_store();
    r.jobs(&[]);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.jobs(&[job(F, "a", "succeeded").with_pr(PR)]);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "succeeded, then the PR: {ds:#?}");
    assert_eq!(
        attr(element_for(&ds[1].fresh, "a"), "state").as_deref(),
        Some("pr_opened")
    );

    let r = r.restart();
    assert_nothing_is_re_announced(&r, &[job(F, "a", "succeeded").with_pr(PR)]);
}

#[test]
fn a_job_told_it_was_retried_is_not_announced_as_running_after_a_restart() {
    let r = Rig::with_store();
    r.jobs(&[]);
    r.jobs(&[job(F, "a", "failed")]);
    r.after(30 * SEC);
    // The retry is quiet; it rides along in the next delivery.
    r.jobs(&[job(F, "a", "running")]);
    r.jobs(&[job(F, "a", "running"), job(F, "z", "succeeded")]);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "{ds:#?}");
    assert_eq!(ids(&ds[1].fresh), sorted(&["a", "z"]), "{}", ds[1].fresh);
    assert_eq!(
        attr(element_for(&ds[1].fresh, "a"), "state").as_deref(),
        Some("retry_started")
    );

    let r = r.restart();
    assert_nothing_is_re_announced(&r, &[job(F, "a", "running")]);
}

#[test]
fn a_job_told_its_pr_was_closed_is_not_announced_again_after_a_restart() {
    let a = || job(F, "a", "succeeded").with_pr(PR);
    let r = Rig::with_store();
    r.jobs(&[]);
    r.jobs(&[a()]);
    r.after(30 * SEC);
    // The close is quiet; it rides along in the next delivery.
    r.engine.pr_event("a", false);
    r.jobs(&[a(), job(F, "z", "succeeded")]);
    r.after(30 * SEC);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "{ds:#?}");
    assert_eq!(ids(&ds[1].fresh), sorted(&["a", "z"]), "{}", ds[1].fresh);
    assert_eq!(
        attr(element_for(&ds[1].fresh, "a"), "state").as_deref(),
        Some("pr_closed")
    );

    let r = r.restart();
    assert_nothing_is_re_announced(&r, &[a()]);
}

/// The fields a job record had before the engine kept its Mother state apart
/// from the last notice.
const OLD_JOB_RECORD_FIELDS: [&str; 9] = [
    "state",
    "has_pr",
    "last_seen_ms",
    "last_notified",
    "focus",
    "notify",
    "snapshot",
    "pr_final",
    "notice",
];

#[test]
fn a_store_written_by_the_previous_version_is_trusted_not_re_announced_from() {
    // The old file recorded the last notice's token (`pr_merged`, ...) where a
    // Mother state belongs; whatever it says, a job it knows is not news.
    let cases = [
        ("pr_merged", "succeeded"),
        ("pr_closed", "succeeded"),
        ("pr_opened", "succeeded"),
        ("retry_started", "running"),
    ];
    for (token, state) in cases {
        // `z` succeeding wakes the focus, so `a`'s change is told with it (a
        // quiet `running` alone would only wait in the bucket, untold).
        let feed = || [job(F, "a", state), job(F, "z", "succeeded")];
        let r = Rig::with_store();
        r.jobs(&[]);
        r.jobs(&feed());
        r.after(30 * SEC);
        r.after(HOUR);
        r.edit_store_file(|json| {
            let record = json["jobs"]["a"]
                .as_object_mut()
                .expect("the store knows job a");
            record.retain(|key, _| OLD_JOB_RECORD_FIELDS.contains(&key.as_str()));
            record.insert("last_notified".to_owned(), serde_json::json!(token));
        });

        let r = r.restart();
        assert_nothing_is_re_announced(&r, &feed());
    }
}

// ── a store that cannot be read ──────────────────────────────────────────────

#[test]
fn a_store_that_cannot_be_read_is_kept_as_a_backup_and_the_first_look_is_silent() {
    let garbage: [&[u8]; 2] = [b"{ \"enabled\": tr", b""];
    for bytes in garbage {
        let r = Rig::with_store();
        r.jobs(&[]);
        r.jobs(&[job(F, "old", "succeeded")]);
        r.after(30 * SEC);
        assert!(r.store_file().exists(), "the engine wrote its store");
        std::fs::write(r.store_file(), bytes).expect("corrupt the store");

        let r = r.restart();
        let finished = [
            job(F, "a", "succeeded"),
            job(F, "b", "failed"),
            job(F, "c", "awaiting").asking("Which one?"),
            job(G, "d", "succeeded"),
        ];
        r.jobs(&finished);
        r.after(30 * SEC);
        r.jobs(&finished);
        r.after(HOUR);
        r.user_turn_starts(F);
        r.user_turn_starts(G);
        assert!(
            r.deliveries().is_empty(),
            "old finished jobs were announced after the store was lost ({} bytes): {:#?}",
            bytes.len(),
            r.deliveries()
        );
        if !bytes.is_empty() {
            let backup = r.store_file().with_file_name("mother-notices.json.bak");
            assert_eq!(
                std::fs::read(&backup).expect("the bad file is kept beside the store"),
                bytes
            );
        }

        r.jobs(&[finished.to_vec(), vec![job(F, "fresh", "succeeded")]].concat());
        r.after(30 * SEC);
        let ds = r.deliveries();
        assert_eq!(ds.len(), 1, "the silence was one look long: {ds:#?}");
        assert_eq!(ids(&ds[0].fresh), sorted(&["fresh"]));
    }
}

// ── a notice turn that exited, a delivered notice that ages, the wake race ───

#[test]
fn a_hold_behind_a_notice_turn_whose_session_exited_goes_with_any_turn_not_only_the_users() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    r.notice_turn_starts(F);
    r.jobs(&[job(F, "b", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(
        r.status("b"),
        (NoticeStatus::Held, Some(NoticeReason::Busy))
    );

    r.turn(F, TurnEvent::Exited);
    assert_eq!(
        r.deliveries().len(),
        1,
        "an exited session is not written to"
    );
    assert_eq!(
        r.status("b"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning))
    );
    let held = r.focus(F).and_then(|f| f.held).expect("F shows a hold");
    assert_eq!(held.reason, NoticeReason::SessionNotRunning);

    r.reply(F, Reply::Queued);
    r.cli_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "any turn start releases it");
    assert_eq!(ids(&ds[1].fresh), sorted(&["b"]));
}

#[test]
fn a_notice_already_handed_to_the_session_is_not_expired_and_is_told_when_its_turn_starts() {
    let r = Rig::new();
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.deliveries().len(), 1, "handed to the session's queue");
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Busy))
    );

    r.after(25 * HOUR);
    assert_ne!(
        r.status("a").0,
        NoticeStatus::Dropped,
        "the queued message can still run: it is not expired"
    );
    let expired: Vec<Value> = r
        .audit_events("job_notice_dropped")
        .into_iter()
        .filter(|d| d["reason"] == "expired")
        .collect();
    assert!(expired.is_empty(), "no expiry is audited: {expired:?}");

    r.notice_turn_starts(F);
    assert_eq!(r.status("a").0, NoticeStatus::Told);
}

/// A session port whose `deliver` lets the notice turn's `Started` reach the
/// engine before it returns `Woke`: in the daemon the session reader's worker
/// thread handles the turn event before the deliverer re-takes the lock.
struct RacyPort {
    inner: FakePort,
    engine: Mutex<Option<std::sync::Weak<NoticeEngine>>>,
}

impl SessionPort for RacyPort {
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery> {
        let outcome = self.inner.deliver(tag, key, merged, fresh)?;
        let engine = self
            .engine
            .lock()
            .unwrap()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .expect("the engine is alive");
        engine.on_turn(
            tag,
            &TurnEvent::Started {
                author: notice_author(key),
            },
        );
        Ok(outcome)
    }

    fn withdraw(&self, tag: &str) {
        self.inner.withdraw(tag);
    }
}

#[test]
fn a_wake_whose_turn_started_before_the_delivery_returned_is_still_recorded_as_a_wake() {
    let r = Rig::new();
    let port = Arc::new(RacyPort {
        inner: FakePort::default(),
        engine: Mutex::new(None),
    });
    *port.engine.lock().unwrap() = Some(Arc::downgrade(&r.engine));
    r.engine.set_port(port.clone());

    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(port.inner.deliveries.lock().unwrap().len(), 1);
    assert_eq!(r.status("a"), (NoticeStatus::Told, None));

    let told: Vec<_> = r
        .notice("a")
        .history
        .into_iter()
        .filter(|h| h.status == NoticeStatus::Told)
        .collect();
    assert_eq!(told.len(), 1, "told once: {told:?}");
    assert!(told[0].wake, "the notice woke an idle session: {told:?}");

    let delivered = r.audit_events("job_notice_delivered");
    assert_eq!(delivered.len(), 1, "audited once: {delivered:?}");
    assert_eq!(delivered[0]["job_ids"], serde_json::json!(["a"]));
    assert_eq!(delivered[0]["wake"], true, "{delivered:?}");
    assert_eq!(r.wakes(F), 1, "one notice turn");
}

// ── the notice record (§W) ───────────────────────────────────────────────────

#[test]
fn jobs_not_queued_by_a_verified_focus_are_never_notified() {
    let r = Rig::new();
    let jobs = vec![
        job_of_kind(OriginKind::Unverified, Some(F), "unverified", "running"),
        job_of_kind(OriginKind::You, None, "you", "running"),
        job_of_kind(OriginKind::Unknown, None, "unknown", "running"),
        MotherJob {
            id: "bare".into(),
            state: "running".into(),
            ..Default::default()
        },
    ];
    r.jobs(&jobs);
    let done: Vec<MotherJob> = jobs
        .into_iter()
        .map(|mut j| {
            j.state = "succeeded".into();
            j
        })
        .collect();
    r.jobs(&done);
    r.after(30 * SEC);
    r.user_turn_starts(F);
    r.after(HOUR);
    assert!(r.deliveries().is_empty());
    for id in ["unverified", "you", "unknown"] {
        assert_eq!(
            r.status(id),
            (NoticeStatus::None, Some(NoticeReason::NotNotifiable)),
            "{id}"
        );
    }
}

#[test]
fn a_told_job_records_its_state_time_and_history() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "running")]);
    r.advance(SEC);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    let n = r.notice("a");
    assert_eq!(n.status, NoticeStatus::Told);
    assert_eq!(n.last_state, Some(JobEvent::Succeeded));
    assert_eq!(n.at_ms, Some(r.now()));
    let last = n.history.last().expect("a history entry");
    assert_eq!(last.status, NoticeStatus::Told);
    assert_eq!(last.states, vec![JobEvent::Running, JobEvent::Succeeded]);
    assert!(last.wake);
    assert_eq!(last.at_ms, r.now());
}

#[test]
fn a_jobs_history_keeps_the_newest_ten_entries_newest_last() {
    let r = Rig::new();
    let mut told_at = Vec::new();
    for _ in 0..12 {
        r.jobs(&[job(F, "a", "running")]);
        r.advance(SEC);
        r.jobs(&[job(F, "a", "awaiting").asking("Which one?")]);
        r.after(30 * SEC);
        told_at.push(r.now());
        r.advance(MIN);
    }
    assert_eq!(r.deliveries().len(), 12);
    let history = r.notice("a").history;
    assert_eq!(history.len(), 10);
    assert_eq!(history.last().unwrap().at_ms, *told_at.last().unwrap());
    assert!(
        history.windows(2).all(|w| w[0].at_ms <= w[1].at_ms),
        "oldest first, newest last"
    );
    assert!(
        history.iter().all(|h| h.at_ms >= told_at[2]),
        "the two oldest deliveries are gone"
    );
}

#[test]
fn annotate_puts_each_jobs_notice_record_on_the_job() {
    let r = Rig::new();
    r.jobs(&[job(F, "a", "succeeded"), job(F, "b", "running")]);
    r.after(30 * SEC);
    let mut jobs = vec![job(F, "a", "succeeded"), job(F, "b", "running")];
    r.engine.annotate(&mut jobs);
    let notice = |j: &MotherJob| j.nostromo.as_ref().and_then(|a| a.notice.clone());
    assert_eq!(notice(&jobs[0]), r.engine.notice_of("a"));
    assert_eq!(notice(&jobs[0]).map(|n| n.status), Some(NoticeStatus::Told));
    assert_eq!(notice(&jobs[1]), r.engine.notice_of("b"));
}

#[test]
fn the_feed_republishes_jobs_with_their_fresh_notice_records() {
    let r = Rig::new();
    let feed = JobsFeed::new().with_notices(Arc::clone(&r.engine));
    let published = feed.publish_jobs(vec![job(F, "a", "running")]);
    r.jobs(&published);
    r.advance(SEC);
    let published = feed.publish_jobs(vec![job(F, "a", "succeeded")]);
    r.jobs(&published);
    r.after(30 * SEC);

    let republished = feed
        .republish_annotations()
        .expect("a list was published before");
    let status = |jobs: &[MotherJob]| {
        jobs.iter()
            .find(|j| j.id == "a")
            .and_then(|j| j.nostromo.as_ref())
            .and_then(|a| a.notice.as_ref())
            .map(|n| n.status)
    };
    assert_eq!(status(&republished), Some(NoticeStatus::Told));
    assert_eq!(
        status(&feed.jobs_rx().borrow()),
        Some(NoticeStatus::Told),
        "every reader of the feed sees it"
    );
}

#[test]
fn a_notice_state_change_is_signalled_for_republishing() {
    let r = Rig::new();
    let mut changes = r.engine.changes();
    changes.borrow_and_update();
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert!(changes.has_changed().unwrap_or(false));
}

#[test]
fn the_state_frame_lists_each_focus_with_its_mode_and_hold() {
    let r = Rig::new();
    set_focus(&r, G, NotifyLevel::Quiet);
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    match r.engine.state_msg() {
        ServerMsg::MotherNoticeState { enabled, focuses } => {
            assert!(enabled);
            let f = focuses.iter().find(|f| f.tag == F).expect("F is listed");
            assert_eq!(f.mode, NotifyLevel::Wake);
            let held = f.held.as_ref().expect("F holds a notice");
            assert_eq!(held.count, 1);
            assert_eq!(held.reason, NoticeReason::SessionNotRunning);
            assert!(!f.chain_held);
            let g = focuses.iter().find(|f| f.tag == G).expect("G is listed");
            assert_eq!(g.mode, NotifyLevel::Quiet);
            assert_eq!(g.held, None);
        }
        other => panic!("not a notice state frame: {other:?}"),
    }
}

// ── MF2b leftovers from MF2a: a queued notice whose session exits, and the
// ── wake race for a replaced notice ─────────────────────────────────────────

#[test]
fn a_notice_queued_behind_a_user_turn_is_held_not_lost_when_the_session_exits() {
    let r = Rig::new();
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(
        r.deliveries().len(),
        1,
        "handed to the busy session's queue"
    );
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Busy))
    );

    // The user's turn runs, then the session exits before the queued notice
    // was ever written: the notice died with the session.
    r.user_turn_starts(F);
    r.turn(F, TurnEvent::Exited);
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning)),
        "an untold notice is taken back, not left in flight forever"
    );
    let held = r.focus(F).and_then(|f| f.held).expect("F shows a hold");
    assert_eq!(held.reason, NoticeReason::SessionNotRunning);
    assert_eq!(
        r.deliveries().len(),
        1,
        "an exited session is not written to"
    );

    // It is not silently kept forever: it is still a hold (not told, not gone)
    // however long it waits.
    r.after(2 * HOUR);
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning))
    );
    assert_eq!(r.deliveries().len(), 1);

    // A later turn of any author re-delivers it, once.
    r.reply(F, Reply::Queued);
    r.cli_turn_starts(F);
    let ds = r.deliveries();
    assert_eq!(ds.len(), 2, "the next turn releases it: {ds:#?}");
    assert_eq!(ids(&ds[1].fresh), sorted(&["a"]));
    r.notice_turn_starts(F);
    assert_eq!(r.status("a").0, NoticeStatus::Told);
    r.turn_ends(F);
    r.after(HOUR);
    assert_eq!(r.deliveries().len(), 2, "told once, never again");
    let told = r
        .notice("a")
        .history
        .into_iter()
        .filter(|h| h.status == NoticeStatus::Told)
        .count();
    assert_eq!(told, 1);
}

/// A port that hands out whatever `inner` replies and, once `race` is set,
/// lets the notice turn's `Started` reach the engine before `deliver` returns
/// (the session reader's worker beating the deliverer to the lock).
struct ReplaceRacePort {
    inner: FakePort,
    engine: Mutex<Option<std::sync::Weak<NoticeEngine>>>,
    race: std::sync::atomic::AtomicBool,
}

impl SessionPort for ReplaceRacePort {
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery> {
        let outcome = self.inner.deliver(tag, key, merged, fresh)?;
        if self.race.load(std::sync::atomic::Ordering::SeqCst) {
            let engine = self
                .engine
                .lock()
                .unwrap()
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .expect("the engine is alive");
            engine.on_turn(
                tag,
                &TurnEvent::Started {
                    author: notice_author(key),
                },
            );
        }
        Ok(outcome)
    }

    fn withdraw(&self, tag: &str) {
        self.inner.withdraw(tag);
    }
}

#[test]
fn a_replaced_notice_whose_turn_started_before_the_delivery_returned_loses_no_older_job() {
    let r = Rig::new();
    let port = Arc::new(ReplaceRacePort {
        inner: FakePort::default(),
        engine: Mutex::new(None),
        race: std::sync::atomic::AtomicBool::new(false),
    });
    *port.engine.lock().unwrap() = Some(Arc::downgrade(&r.engine));
    r.engine.set_port(port.clone());
    let delivered = || port.inner.deliveries.lock().unwrap().clone();

    // gen 1: handed to a busy session, still waiting in its queue.
    port.inner
        .replies
        .lock()
        .unwrap()
        .insert(F.to_owned(), Reply::Queued);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(delivered().len(), 1);
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::Busy))
    );

    // gen 2 replaces it in the session's queue, and its turn starts before
    // the engine hears "replaced".
    port.inner
        .replies
        .lock()
        .unwrap()
        .insert(F.to_owned(), Reply::Replaced);
    port.race.store(true, std::sync::atomic::Ordering::SeqCst);
    r.jobs(&[job(F, "a", "succeeded"), job(F, "b", "succeeded")]);
    r.after(30 * SEC);
    let ds = delivered();
    assert_eq!(ds.len(), 2, "{ds:#?}");
    assert_eq!(ids(&ds[1].fresh), sorted(&["b"]));
    assert_eq!(
        ids(&ds[1].merged),
        sorted(&["a", "b"]),
        "the replacement carries the older job too"
    );

    // The replacement's turn told both; the older job was not taken back.
    assert_eq!(r.status("a"), (NoticeStatus::Told, None));
    assert_eq!(r.status("b"), (NoticeStatus::Told, None));

    r.turn_ends(F);
    r.after(HOUR);
    r.after(HOUR);
    assert_eq!(
        delivered().len(),
        2,
        "nothing is sent twice after the turn ends: {:#?}",
        delivered()
    );
    for id in ["a", "b"] {
        let told = r
            .notice(id)
            .history
            .into_iter()
            .filter(|h| h.status == NoticeStatus::Told)
            .count();
        assert_eq!(told, 1, "{id} is told exactly once");
    }
}

#[test]
fn a_wake_turn_releases_a_held_notice_without_touching_the_chain_or_the_cap() {
    // A CLI-started turn (a background-task wake) is not a notice turn: it
    // frees what Quiet and not-running holds kept, but it is no wake of ours,
    // so it adds nothing to the chain or the hourly count.
    let r = Rig::new();
    set_focus(&r, F, NotifyLevel::Quiet);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(r.status("a").0, NoticeStatus::Held);
    r.reply(F, Reply::Queued);

    r.cli_turn_starts(F);
    r.turn_ends(F);

    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["a"]));
    assert_eq!(r.wakes(F), 0, "no notice turn was counted");
    assert!(!r.focus(F).expect("F").chain_held, "no chain grew");

    let r = Rig::new();
    r.reply(F, Reply::Down);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    assert_eq!(
        r.status("a"),
        (NoticeStatus::Held, Some(NoticeReason::SessionNotRunning))
    );
    r.reply(F, Reply::Queued);

    r.cli_turn_starts(F);
    r.turn_ends(F);

    assert_eq!(ids(&r.last_delivery(F).fresh), sorted(&["a"]));
    assert_eq!(r.wakes(F), 0);
    assert!(!r.focus(F).expect("F").chain_held);
}

// ── a resumed conversation: its jobs' notices follow it ──────────────────────

#[test]
fn a_job_queued_before_the_conversation_was_resumed_notifies_the_resumed_focus() {
    use crate::mother::origin::{OriginBook, SessionHistory};
    use crate::mother::MotherJobOrigin;
    let sid = "sid-aaaaaaaa-1";
    let history = SessionHistory::in_memory();
    history.record("old-tag", sid);
    let book = OriginBook::in_memory(history.clone(), MotherAudit::disabled());
    let queued = |state: &str| {
        let mut j = MotherJob {
            id: "j1".into(),
            state: state.into(),
            title: "Job j1".into(),
            origin: Some(MotherJobOrigin {
                focus: Some("old-tag".into()),
                session: Some(sid.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        book.annotate(std::slice::from_mut(&mut j));
        j
    };

    let r = Rig::new();
    r.jobs(&[queued("running")]);
    // The conversation is resumed under a new focus tag while the job runs.
    history.move_session(sid, "old-tag", "new-tag");
    r.advance(SEC);
    r.jobs(&[queued("succeeded")]);
    r.after(30 * SEC);

    assert_eq!(
        r.deliveries_to("new-tag").len(),
        1,
        "the resumed focus is told"
    );
    assert!(r.deliveries_to("old-tag").is_empty(), "the old tag is not");
    assert_eq!(
        book.entry("j1").unwrap().focus_tag.as_deref(),
        Some("old-tag"),
        "the stamp is never rewritten"
    );
}

// ── ready to merge ──────────────────────────────────────────────────────────

const READY_REASON: &str = "required checks passed (head 1a2b3c4d)";

#[test]
fn a_ready_pr_is_told_as_the_jobs_change_in_one_message_with_its_success() {
    let pr = "https://github.com/acme/repo/pull/11";
    // The element is the attention element with its own state, byte for byte.
    let told = |ready: bool| {
        let r = Rig::new();
        let job_in = |state: &str| {
            job(F, "a", state)
                .titled("Fix the export")
                .with_pr(pr)
                .costing(1.5)
        };
        r.jobs(&[job_in("running")]);
        r.after(30 * SEC);
        // A job first seen with a PR is one wake of its own (`pr_opened`).
        let before = r.deliveries().len();
        r.jobs(&[job_in("succeeded")]);
        if ready {
            assert!(r.engine.pr_ready("a", READY_REASON));
        } else {
            assert!(r.engine.pr_attention("a", READY_REASON));
        }
        r.after(30 * SEC);
        assert_eq!(r.deliveries().len(), before + 1, "one wake for both");
        assert_eq!(r.status("a"), (NoticeStatus::Told, None));
        element_for(&r.deliveries()[before].fresh, "a").to_owned()
    };
    let element = told(true);
    assert_eq!(attr(&element, "state").as_deref(), Some("pr_ready"));
    assert_eq!(attr(&element, "since").as_deref(), Some("succeeded"));
    assert_eq!(attr(&element, "reason").as_deref(), Some(READY_REASON));
    assert_eq!(
        element,
        told(false).replace("pr_needs_attention", "pr_ready")
    );
}

#[test]
fn a_job_is_running_until_it_has_ended_and_its_failure_has_been_told() {
    use crate::data::authored_prs::auto_tell::JobPhase;
    use crate::data::authored_prs::notice::JobEnd;
    let r = Rig::new();
    assert_eq!(r.engine.job_phase("nope"), JobPhase::Unknown);
    for state in ["queued", "running", "awaiting"] {
        r.jobs(&[job(F, "a", state)]);
        assert_eq!(r.engine.job_phase("a"), JobPhase::Running, "{state}");
    }
    r.jobs(&[job(F, "a", "succeeded")]);
    assert_eq!(
        r.engine.job_phase("a"),
        JobPhase::Ended(JobEnd::Succeeded),
        "a success joins the ready notice, held or not"
    );
    r.after(30 * SEC);

    for (id, state, end) in [
        ("f", "failed", JobEnd::Failed),
        ("c", "cancelled", JobEnd::Cancelled),
    ] {
        r.notice_turn(F);
        r.jobs(&[job(F, id, state)]);
        assert_eq!(
            r.engine.job_phase(id),
            JobPhase::Running,
            "{state}: its own reason is not told yet"
        );
        r.after(30 * SEC);
        assert_eq!(r.engine.job_phase(id), JobPhase::Ended(end), "{state}");
    }
}

#[test]
fn ready_notices_obey_the_switches_and_say_what_became_of_them() {
    use crate::data::authored_prs::auto_tell::{Outcome, Teller};
    let r = Rig::new();
    r.jobs(&[
        job(F, "a", "succeeded"),
        job(G, "b", "succeeded"),
        job_of_kind(OriginKind::Unverified, Some(F), "c", "succeeded"),
    ]);
    r.after(30 * SEC);
    r.notice_turn(F);
    r.notice_turn(G);
    let engine: &dyn Teller = r.engine.as_ref();
    let before = r.deliveries().len();

    assert!(!engine.tell_ready("c", READY_REASON), "nobody to tell");
    assert!(!engine.tell_ready("no-such-job", READY_REASON));
    let sent = r.now();
    assert!(engine.tell_ready("a", READY_REASON));
    assert_eq!(engine.ready_outcome("a", sent), Outcome::Waiting);
    assert_eq!(engine.outcome("a", sent), Outcome::Waiting, "not attention");
    r.after(30 * SEC);
    assert_eq!(engine.ready_outcome("a", sent), Outcome::Told);

    set_focus(&r, G, NotifyLevel::Off);
    let sent = r.now();
    assert!(engine.tell_ready("b", READY_REASON), "routed, then dropped");
    assert!(r.engine.pr_ready_notice(
        G,
        "acme/app",
        7,
        "https://github.com/acme/app/pull/7",
        READY_REASON
    ));
    r.after(HOUR);
    assert_eq!(engine.ready_outcome("b", sent), Outcome::NotTold);
    assert_eq!(engine.pr_outcome("acme/app", 7, sent), Outcome::NotTold);
    assert_eq!(r.deliveries().len(), before + 1, "only F was told");
}
