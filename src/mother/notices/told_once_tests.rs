//! A message the session has already written is never offered again while its
//! echo is pending, in the job lane and the PR lane (the terminal lane's own
//! case is in `terminal_lane_tests.rs`).
//!
//! The sequence, as the host saw it for the terminal lane: a user turn runs;
//! notice 1 is handed over and queued behind it; the turn ends, so the session
//! writes notice 1 from its queue; the CLI has not echoed it yet, so no turn
//! start has reached the engine. Notice 2 is queued, notice 3 replaces it. The
//! replacement's `merged` text holds what is waiting (2 and 3), never 1.

use super::*;
use crate::mother::notices::pr_notice_key;

use super::pr_notice_tests::{needs_attention, pr_status};

fn pr_author(key: &str) -> TurnAuthor {
    TurnAuthor::Injected {
        key_prefix: "pr-notice".to_owned(),
        key: key.to_owned(),
    }
}

#[test]
fn a_job_notice_the_session_already_wrote_is_never_written_again_while_its_echo_is_pending() {
    let r = Rig::new();
    r.user_turn_starts(F);
    r.reply(F, Reply::Queued);
    r.jobs(&[job(F, "a", "succeeded")]);
    r.after(30 * SEC);
    let first = r.last_delivery(F);
    // The user turn ends; the session writes notice 1. No echo yet.
    r.turn_ends(F);

    r.advance(10 * SEC);
    r.jobs(&[job(F, "a", "succeeded"), job(F, "b", "failed")]);
    r.after(30 * SEC);
    let second = r.last_delivery(F);
    r.reply(F, Reply::Replaced);
    r.advance(10 * SEC);
    r.jobs(&[
        job(F, "a", "succeeded"),
        job(F, "b", "failed"),
        job(F, "c", "succeeded"),
    ]);
    r.after(30 * SEC);
    let third = r.last_delivery(F);

    assert_eq!(r.deliveries_to(F).len(), 3);
    assert_eq!(
        ids(&third.merged),
        sorted(&["b", "c"]),
        "a was already written; the replacement holds what waits plus the new one:\n{}",
        third.merged
    );
    assert_one_advisory_last(&third.merged);

    // What each lane renders for one notice is unchanged.
    let alone = |id: &str, state: &str| {
        let solo = Rig::new();
        solo.jobs(&[job(F, id, state)]);
        solo.after(30 * SEC);
        solo.last_delivery(F).fresh
    };
    assert_eq!(first.fresh, alone("a", "succeeded"));
    assert_eq!(second.fresh, alone("b", "failed"));
    assert_eq!(third.fresh, alone("c", "succeeded"));

    // The turn starts arrive in order, each notice is told once.
    r.turn(
        F,
        TurnEvent::Started {
            author: notice_author(&first.key),
        },
    );
    r.turn_ends(F);
    assert_eq!(r.status("a").0, NoticeStatus::Told);
    assert_ne!(r.status("b").0, NoticeStatus::Told);
    r.turn(
        F,
        TurnEvent::Started {
            author: notice_author(&third.key),
        },
    );
    r.turn_ends(F);
    for id in ["a", "b", "c"] {
        assert_eq!(r.status(id).0, NoticeStatus::Told, "{id}");
    }
    r.after(10 * MIN);
    assert_eq!(r.deliveries_to(F).len(), 3, "nothing is sent again");
}

#[test]
fn a_pr_notice_the_session_already_wrote_is_never_written_again_while_its_echo_is_pending() {
    let r = Rig::new();
    r.user_turn_starts(F);
    r.reply(F, Reply::Queued);
    needs_attention(&r, F, 7);
    r.after(30 * SEC);
    let first = r.last_delivery(F);
    // The user turn ends; the session writes notice 1. No echo yet.
    r.turn_ends(F);

    r.advance(10 * SEC);
    needs_attention(&r, F, 8);
    r.after(30 * SEC);
    let second = r.last_delivery(F);
    r.reply(F, Reply::Replaced);
    r.advance(10 * SEC);
    needs_attention(&r, F, 9);
    r.after(30 * SEC);
    let third = r.last_delivery(F);

    assert_eq!(r.deliveries_to(F).len(), 3);
    assert!(
        !third.merged.contains("number=\"7\""),
        "#7 was already written; the replacement must not carry it again:\n{}",
        third.merged
    );
    assert!(third.merged.contains("number=\"8\""), "{}", third.merged);
    assert!(third.merged.contains("number=\"9\""), "{}", third.merged);

    // What the lane renders for one notice is unchanged.
    let alone = |number: u64| {
        let solo = Rig::new();
        needs_attention(&solo, F, number);
        solo.after(30 * SEC);
        solo.last_delivery(F).fresh
    };
    assert_eq!(first.fresh, alone(7));
    assert_eq!(second.fresh, alone(8));
    assert_eq!(third.fresh, alone(9));

    // The turn starts arrive in order, each notice is told once.
    r.turn(
        F,
        TurnEvent::Started {
            author: pr_author(&first.key),
        },
    );
    r.turn_ends(F);
    assert_eq!(pr_status(&r, 7), Some(NoticeStatus::Told));
    assert_ne!(pr_status(&r, 8), Some(NoticeStatus::Told));
    r.turn(
        F,
        TurnEvent::Started {
            author: pr_author(&third.key),
        },
    );
    r.turn_ends(F);
    for number in [7, 8, 9] {
        assert_eq!(pr_status(&r, number), Some(NoticeStatus::Told), "#{number}");
    }
    r.after(10 * MIN);
    assert_eq!(r.deliveries_to(F).len(), 3, "nothing is sent again");
    assert_eq!(first.key, pr_notice_key(F, 1));
}

#[test]
fn a_ready_notice_the_session_already_wrote_is_never_written_again_while_its_echo_is_pending() {
    let ready = |r: &Rig, number: u64| {
        assert!(r.engine.pr_ready_notice(
            F,
            "acme/app",
            number,
            &format!("https://github.com/acme/app/pull/{number}"),
            "required checks passed (head 1a2b3c4d)"
        ));
    };
    let r = Rig::new();
    r.user_turn_starts(F);
    r.reply(F, Reply::Queued);
    ready(&r, 7);
    r.after(30 * SEC);
    // The user turn ends; the session writes notice 1. No echo yet.
    r.turn_ends(F);
    r.advance(10 * SEC);
    ready(&r, 8);
    r.after(30 * SEC);

    // As for the attention notice above: the replacement of notice 2 must not
    // carry #7 again.
    r.reply(F, Reply::Replaced);
    r.advance(10 * SEC);
    ready(&r, 9);
    r.after(30 * SEC);

    let third = r.last_delivery(F);
    assert_eq!(r.deliveries_to(F).len(), 3);
    assert!(third.merged.contains("number=\"8\""), "{}", third.merged);
    assert!(third.merged.contains("number=\"9\""), "{}", third.merged);
    assert!(!third.merged.contains("number=\"7\""), "{}", third.merged);
}
