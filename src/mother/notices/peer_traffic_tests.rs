//! Messages one hosted session sent another, as the plane sees them
//! (`peer_traffic`, flag `observe_peer_messages`): what an observer of
//! `peer://` is shown, what the audit file keeps, the loop rule, and that no
//! session is told anything and nothing is stored.
//!
//! The session manager hands the engine a `PeerReceipt` (facts only) as a
//! `TurnEvent::Peer`; these tests feed those directly. Everything runs on the
//! rig's `ManualClock`; nothing sleeps. The loop rule's numbers are spelled
//! out here (6 each way, 15 minutes), not read from the implementation.

use std::sync::atomic::{AtomicU32, Ordering};

use jonesy_core::Event;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::ipc::session_manager::PeerReceipt;
use crate::mother::notices::NoticeScope;

const ID1: &str = "aaaaaaaa-1111-4111-8111-111111111111";

/// Messages each way that make a focus engaged.
const EACH_WAY: usize = 6;
const WINDOW: i64 = 15 * MIN;

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// A fresh uuid.
fn fresh_id() -> String {
    format!(
        "{:08x}-0000-4000-8000-000000000000",
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}

fn receipt(from: Option<&str>, id: Option<&str>, began_turn: bool) -> PeerReceipt {
    PeerReceipt {
        from: from.map(str::to_owned),
        msg_id: id.map(str::to_owned),
        bytes: 321,
        hops: 3,
        began_turn,
        unverified: false,
    }
}

impl Rig {
    /// `to`'s session received `receipt`.
    fn receives(&self, to: &str, receipt: PeerReceipt) {
        self.turn(to, TurnEvent::Peer(receipt));
    }

    /// `to` received a message (a fresh id) from the focus `from`, which began
    /// a turn; then a second passes.
    fn sends(&self, from: &str, to: &str) {
        self.receives(to, receipt(Some(from), Some(&fresh_id()), true));
        self.advance(SEC);
    }

    /// `to` received a message (a fresh id) from no focus.
    fn send_from_outside(&self, to: &str) {
        self.receives(to, receipt(None, Some(&fresh_id()), true));
        self.advance(SEC);
    }

    /// `n` rounds of `a` to `b`, then `b` to `a`.
    fn ping_pong(&self, a: &str, b: &str, n: usize) {
        for _ in 0..n {
            self.sends(a, b);
            self.sends(b, a);
        }
    }

    fn suspected(&self) -> Vec<Value> {
        self.audit_events("peer_loop_suspected")
    }

    fn cleared(&self) -> Vec<Value> {
        self.audit_events("peer_loop_cleared")
    }

    fn observed(&self) -> Vec<Value> {
        self.audit_events("peer_message_observed")
    }

    /// Something other than a peer message makes the store write.
    fn force_store_write(&self) {
        self.engine
            .apply_settings(NoticeScope::Global, None, None, Some(true))
            .unwrap();
    }

    fn store_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.store_file()).ok()
    }
}

fn drain(rx: &mut UnboundedReceiver<Event>) -> Vec<Event> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

fn facts(e: &Event) -> Value {
    Value::Object(e.facts.clone())
}

fn keys(v: &Value) -> Vec<String> {
    let mut keys: Vec<String> = v.as_object().expect("an object").keys().cloned().collect();
    keys.sort();
    keys
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

// ── the flag ──────────────────────────────────────────────────────────────────

#[test]
fn with_the_flag_off_a_peer_receipt_changes_nothing() {
    let off = Rig::with_store();
    let control = Rig::with_store();
    assert!(!off.engine.observes_peer_messages());
    let mut rx = off.engine.peer_events();

    // Enough traffic to trip the loop rule, were it on, and some from outside.
    off.ping_pong("a", "b", EACH_WAY + 2);
    off.receives("b", receipt(None, Some(ID1), true));
    off.receives("b", receipt(Some("a"), None, false));
    off.tick();
    // Same clock and same other change in both rigs, so the stores can match.
    control.advance(off.now() - control.now());
    off.force_store_write();
    control.force_store_write();

    assert!(drain(&mut rx).is_empty(), "no event");
    let lines = off.audit();
    assert!(
        lines
            .iter()
            .all(|l| !l["event"].as_str().unwrap_or_default().starts_with("peer_")),
        "no peer audit line: {lines:?}"
    );
    assert!(off.deliveries().is_empty());
    assert_eq!(off.store_bytes(), control.store_bytes());
}

#[test]
fn with_the_flag_on_the_engine_says_so() {
    assert!(Rig::with_peer_messages().engine.observes_peer_messages());
    assert!(!Rig::new().engine.observes_peer_messages());
}

// ── what an observer is shown ────────────────────────────────────────────────

#[test]
fn a_message_from_a_focus_is_published_on_its_peer_subject_with_facts_only() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();
    r.advance(5 * SEC);

    r.receives(
        "b",
        PeerReceipt {
            from: Some("a".into()),
            msg_id: Some(ID1.into()),
            bytes: 321,
            hops: 3,
            began_turn: false,
            unverified: false,
        },
    );

    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    let e = &got[0];
    assert_eq!(e.source, "peer");
    assert_eq!(e.kind, "peer.received");
    assert_eq!(e.subject, "peer://b/a");
    assert_eq!(e.id, None, "the hub's repeat memory is not spent");
    assert_eq!(e.content, None);
    assert!(!e.waking);
    assert_eq!(e.time_ms, r.now());
    assert_eq!(
        facts(e),
        json!({
            "to": "b",
            "from": "a",
            "outside": false,
            "bytes": 321,
            "hops": 3,
            "began_turn": false,
            "sender_turn": "none",
        })
    );
    assert_eq!(
        keys(&facts(e)),
        strs(&[
            "began_turn",
            "bytes",
            "from",
            "hops",
            "outside",
            "sender_turn",
            "to"
        ])
    );
    // Nobody claims `peer://`: no focus is told anything.
    assert!(r.deliveries().is_empty());
}

#[test]
fn a_message_from_outside_is_published_without_a_sender() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();

    r.receives("b", receipt(None, Some(ID1), true));

    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    let e = &got[0];
    assert_eq!(e.subject, "peer://b/~outside");
    assert_eq!(e.kind, "peer.received");
    assert_eq!(e.id, None, "the hub's repeat memory is not spent");
    assert_eq!(
        facts(e),
        json!({
            "to": "b",
            "outside": true,
            "bytes": 321,
            "hops": 3,
            "began_turn": true,
        })
    );
    assert!(e.facts.get("from").is_none());
    assert!(e.facts.get("sender_turn").is_none());
}

#[test]
fn a_message_without_a_uuid_id_is_published_without_an_event_id() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();

    r.receives("b", receipt(Some("a"), None, true));

    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].id, None);
    assert_eq!(got[0].subject, "peer://b/a");
}

#[test]
fn the_same_message_id_is_observed_once_and_no_id_is_never_a_repeat() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();

    // The CLI reports a message twice (it is drained, then replayed).
    r.receives("b", receipt(Some("a"), Some(ID1), true));
    r.receives("b", receipt(Some("a"), Some(ID1), false));
    let once = drain(&mut rx);
    assert_eq!(once.len(), 1, "{once:?}");
    assert_eq!(r.observed().len(), 1, "a repeat is not audited either");

    // A different id is another message; no id at all is never a repeat.
    r.receives("b", receipt(Some("a"), Some(&fresh_id()), true));
    r.receives("b", receipt(Some("a"), None, true));
    r.receives("b", receipt(Some("a"), None, true));
    let rest = drain(&mut rx);
    assert_eq!(rest.len(), 3, "{rest:?}");
    assert_eq!(r.observed().len(), 4);
}

#[test]
fn a_tag_that_fails_the_tag_rule_is_audited_without_it_and_not_published() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();
    let long = "a".repeat(200);
    let bad = [
        "",
        "a b",
        "a/b",
        "a?b",
        "a#b",
        "~outside",
        "é",
        "a\nb",
        long.as_str(),
    ];

    for tag in bad {
        r.receives("b", receipt(Some(tag), Some(&fresh_id()), true));
        r.receives(tag, receipt(Some("a"), Some(&fresh_id()), true));
    }
    assert!(drain(&mut rx).is_empty(), "nothing published for a bad tag");
    let lines = r.observed();
    assert_eq!(lines.len(), 2 * bad.len(), "every message is audited");
    for line in &lines {
        assert_eq!(line["unpublishable"], true, "{line}");
    }
    // The tag itself is in no audit line.
    let raw = std::fs::read_to_string(r.audit_path()).unwrap();
    for tag in bad.iter().filter(|t| t.len() > 1) {
        assert!(!raw.contains(tag), "{tag:?} in the audit: {raw}");
    }
    // Sent to `b` by a bad tag: no sender tag, still a focus sender.
    assert!(lines[0].get("from_focus").is_none(), "{}", lines[0]);
    assert_eq!(lines[0]["focus"], "b");
    assert_eq!(lines[0]["sender"], "focus");
    // Received by a bad tag from `a`: no focus tag.
    assert!(lines[1].get("focus").is_none(), "{}", lines[1]);
    assert_eq!(lines[1]["from_focus"], "a");

    // Tags that are fine, in all their shapes, are published.
    for (to, from) in [
        ("A9", "a.b_c-1"),
        ("9lives", "Z"),
        ("x", "x.y"),
        (".a", "-b"),
    ] {
        r.receives(to, receipt(Some(from), Some(&fresh_id()), true));
    }
    let got = drain(&mut rx);
    assert_eq!(
        got.iter().map(|e| e.subject.as_str()).collect::<Vec<_>>(),
        vec![
            "peer://A9/a.b_c-1",
            "peer://9lives/Z",
            "peer://x/x.y",
            "peer://.a/-b"
        ]
    );
}

#[test]
fn a_tag_with_a_colon_is_published_audited_and_counted_by_the_loop_rule() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();

    r.receives(
        "teri:fred",
        receipt(Some("claudia-12345678"), Some(&fresh_id()), true),
    );
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].subject, "peer://teri:fred/claudia-12345678");
    let lines = r.observed();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["focus"], "teri:fred");
    assert_eq!(lines[0]["from_focus"], "claudia-12345678");
    assert!(lines[0].get("unpublishable").is_none(), "{}", lines[0]);

    r.ping_pong("teri:fred", "claudia-12345678", EACH_WAY);
    assert_eq!(r.suspected().len(), 1, "{:?}", r.suspected());
}

#[test]
fn a_repeat_of_a_message_whose_event_cannot_be_built_is_counted_once() {
    // A bad-tag message is audited, and a repeat of it is dropped.
    let r = Rig::with_peer_messages();
    let id = fresh_id();
    r.receives("b", receipt(Some("a b"), Some(&id), true));
    r.receives("b", receipt(Some("a b"), Some(&id), true));
    assert_eq!(r.observed().len(), 1);
}

// ── who sent it ───────────────────────────────────────────────────────────────

#[test]
fn the_audit_line_says_whether_the_sender_was_a_focus_outside_or_unverified() {
    let r = Rig::with_peer_messages();
    r.receives("b", receipt(Some("a"), Some(&fresh_id()), true));
    r.receives("b", receipt(None, Some(&fresh_id()), true));
    let mut unverified = receipt(None, Some(&fresh_id()), true);
    unverified.unverified = true;
    r.receives("b", unverified);

    let words: Vec<_> = r.observed().iter().map(|l| l["sender"].clone()).collect();
    assert_eq!(
        words,
        vec![json!("focus"), json!("outside"), json!("unverified")]
    );
}

#[test]
fn the_first_unverified_message_of_a_run_logs_one_fixed_sentence_and_outside_logs_nothing() {
    let (logged, _guard) = crate::test_log::capture_logs();
    let r = Rig::with_peer_messages();

    // A genuine outside sender (a pid that is no hosted session): normal.
    for _ in 0..3 {
        r.receives("b", receipt(None, Some(&fresh_id()), true));
    }
    assert!(
        !logged.text().contains("verified sender pid"),
        "{}",
        logged.text()
    );

    for _ in 0..4 {
        let mut u = receipt(None, Some(&fresh_id()), true);
        u.unverified = true;
        r.receives("b", u);
    }
    let text = logged.text();
    assert_eq!(
        text.matches(
            "peer message without a verified sender pid: senders will be counted as outside"
        )
        .count(),
        1,
        "{text}"
    );
}

// ── repeats ───────────────────────────────────────────────────────────────────

#[test]
fn the_same_message_id_to_two_focuses_is_two_messages() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();
    r.receives("b", receipt(Some("a"), Some(ID1), true));
    r.receives("c", receipt(Some("a"), Some(ID1), true));
    r.receives("b", receipt(Some("a"), Some(ID1), true));
    assert_eq!(drain(&mut rx).len(), 2);
    assert_eq!(r.observed().len(), 2);
}

#[test]
fn the_seen_set_is_bounded_so_an_old_id_is_forgotten() {
    let r = Rig::with_peer_messages();
    r.receives("b", receipt(Some("a"), Some(ID1), true));
    for _ in 0..1030 {
        r.receives("b", receipt(Some("a"), Some(&fresh_id()), false));
    }
    r.receives("b", receipt(Some("a"), Some(ID1), true));
    assert_eq!(r.observed().len(), 1032, "the oldest id was forgotten");
}

#[test]
fn peer_messages_leave_the_hubs_repeat_memory_alone() {
    use crate::data::relay_client::RelayEvent;
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.github_events();
    let relay = RelayEvent {
        event_type: "pr.review_submitted".to_owned(),
        event_id: Some("delivery-1".to_owned()),
        repo: Some("Carefeed/app".to_owned()),
        number: Some(7),
        review_state: Some("approved".to_owned()),
        reviewer: Some("rev".to_owned()),
        ..Default::default()
    };
    let shown = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<_>| {
        let mut n = 0;
        while rx.try_recv().is_ok() {
            n += 1;
        }
        n
    };
    r.engine.ingest_relay(&relay);
    assert!(shown(&mut rx) >= 1, "first delivery is shown");

    for _ in 0..5000 {
        r.receives("b", receipt(Some("a"), Some(&fresh_id()), false));
    }

    r.engine.ingest_relay(&relay);
    assert_eq!(
        shown(&mut rx),
        0,
        "still a repeat after 5,000 peer messages"
    );
}

// ── idle state ────────────────────────────────────────────────────────────────

#[test]
fn a_focus_with_no_traffic_inside_the_window_leaves_no_ledger_state() {
    let r = Rig::with_peer_messages();
    r.receives("b", receipt(Some("a"), Some(&fresh_id()), true));
    r.receives("c", receipt(None, Some(&fresh_id()), true));
    r.user_turn_starts("b");
    r.turn_ends("b");
    assert!(r.engine.peer_holds("a") && r.engine.peer_holds("b") && r.engine.peer_holds("c"));

    r.advance(WINDOW + SEC);
    r.tick();
    for tag in ["a", "b", "c"] {
        assert!(!r.engine.peer_holds(tag), "{tag} still held");
    }
}

// ── the audit file ────────────────────────────────────────────────────────────

#[test]
fn every_message_is_audited_with_tags_and_counts_only() {
    let r = Rig::with_peer_messages();

    r.receives(
        "b",
        PeerReceipt {
            from: Some("a".into()),
            msg_id: Some(ID1.into()),
            bytes: 321,
            hops: 3,
            began_turn: true,
            unverified: false,
        },
    );
    r.receives(
        "c",
        PeerReceipt {
            from: None,
            msg_id: Some(fresh_id()),
            bytes: 7,
            hops: 0,
            began_turn: false,
            unverified: false,
        },
    );

    let lines = r.observed();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let from_a = &lines[0];
    assert_eq!(from_a["focus"], "b");
    assert_eq!(from_a["from_focus"], "a");
    assert_eq!(from_a["began_turn"], true);
    assert_eq!(from_a["sender_turn"], "none");
    assert_eq!(from_a["bytes"], 321);
    assert_eq!(from_a["hops"], 3);
    assert_eq!(
        keys(from_a),
        strs(&[
            "began_turn",
            "bytes",
            "event",
            "focus",
            "from_focus",
            "hops",
            "sender",
            "sender_turn",
            "ts"
        ])
    );
    let outside = &lines[1];
    assert_eq!(outside["focus"], "c");
    assert_eq!(outside["began_turn"], false);
    assert_eq!(outside["bytes"], 7);
    assert_eq!(outside["hops"], 0);
    assert_eq!(
        keys(outside),
        strs(&[
            "began_turn",
            "bytes",
            "event",
            "focus",
            "hops",
            "sender",
            "ts"
        ]),
        "no sender tag when it is outside"
    );
    // Never the message id.
    let raw = std::fs::read_to_string(r.audit_path()).unwrap();
    assert!(!raw.contains(ID1), "{raw}");
}

// ── the sender's turn ─────────────────────────────────────────────────────────

#[test]
fn the_sender_turn_is_the_kind_of_turn_the_sender_was_in() {
    let r = Rig::with_peer_messages();
    let mut rx = r.engine.peer_events();
    // What `a` was last heard doing, when it sends `b` a message now.
    let sender_turn = |r: &Rig, rx: &mut UnboundedReceiver<Event>| -> String {
        drain(rx);
        r.receives("b", receipt(Some("a"), Some(&fresh_id()), true));
        let got = drain(rx);
        assert_eq!(got.len(), 1, "{got:?}");
        let audited = r.observed().pop().unwrap()["sender_turn"].clone();
        let shown = got[0].facts["sender_turn"].as_str().unwrap().to_owned();
        assert_eq!(audited, json!(shown), "the audit says what the event says");
        shown
    };

    // Never heard.
    assert_eq!(sender_turn(&r, &mut rx), "none");

    // The user's turn.
    r.user_turn_starts("a");
    assert_eq!(sender_turn(&r, &mut rx), "user");
    r.turn_ends("a");
    assert_eq!(sender_turn(&r, &mut rx), "none", "a turn that ended");

    // A turn a notice began.
    r.jobs(&[job("a", "j1", "succeeded")]);
    r.after(30 * SEC);
    r.notice_turn_starts("a");
    assert_eq!(sender_turn(&r, &mut rx), "event");
    r.turn_ends("a");

    // A turn a peer message began (heard right after its receipt).
    r.receives("a", receipt(Some("c"), Some(&fresh_id()), true));
    r.cli_turn_starts("a");
    assert_eq!(sender_turn(&r, &mut rx), "peer");
    r.turn_ends("a");

    // A turn the CLI began for another reason.
    r.cli_turn_starts("a");
    assert_eq!(sender_turn(&r, &mut rx), "other");
    r.turn_ends("a");

    // A receipt that began no turn does not make the next turn a peer turn.
    r.receives("a", receipt(Some("c"), Some(&fresh_id()), false));
    r.cli_turn_starts("a");
    assert_eq!(sender_turn(&r, &mut rx), "other");
    r.turn_ends("a");

    // The session went away.
    r.user_turn_starts("a");
    assert_eq!(sender_turn(&r, &mut rx), "user");
    r.turn("a", TurnEvent::Exited);
    assert_eq!(sender_turn(&r, &mut rx), "none");
}

// ── the loop rule ─────────────────────────────────────────────────────────────

#[test]
fn a_ping_pong_with_no_user_turn_is_one_suspected_loop() {
    let r = Rig::with_peer_messages();

    // Five each way, and a sixth from a: nobody is engaged yet.
    r.ping_pong("a", "b", EACH_WAY - 1);
    r.sends("a", "b");
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());

    // b's sixth answer makes both engaged.
    r.sends("b", "a");
    let lines = r.suspected();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["focuses"], json!(["a", "b"]));
    assert_eq!(lines[0]["messages"], 12);
    assert_eq!(lines[0]["window_s"], 900);
    assert_eq!(
        keys(&lines[0]),
        strs(&["event", "focuses", "messages", "ts", "window_s"])
    );

    // The loop goes on: no second line while it is flagged.
    r.sends("a", "b");
    r.sends("b", "a");
    r.tick();
    assert_eq!(r.suspected().len(), 1);
    assert!(r.cleared().is_empty());
    assert_eq!(r.observed().len(), 14, "every message is still audited");
}

#[test]
fn a_user_turn_clears_the_loop_and_restarts_the_count() {
    let r = Rig::with_peer_messages();
    r.ping_pong("a", "b", EACH_WAY);
    assert_eq!(r.suspected().len(), 1);

    // The user steps in on a.
    r.advance(SEC);
    r.user_turn_starts("a");
    r.advance(SEC);
    r.tick();
    let cleared = r.cleared();
    assert!(
        cleared
            .iter()
            .any(|l| l["focus"] == "a" && l["reason"] == "user_turn"),
        "{cleared:?}"
    );
    assert!(
        cleared
            .iter()
            .all(|l| l["focus"] != "a" || l["reason"] == "user_turn"),
        "a's loop ended because of the user, not quiet: {cleared:?}"
    );
    for line in &cleared {
        assert_eq!(keys(line), strs(&["event", "focus", "reason", "ts"]));
    }

    // The count starts over: five each way is not a loop...
    r.ping_pong("a", "b", EACH_WAY - 1);
    r.tick();
    assert_eq!(r.suspected().len(), 1, "{:?}", r.suspected());

    // ...six is, and it is a new line.
    r.ping_pong("a", "b", 1);
    let lines = r.suspected();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["focuses"], json!(["a", "b"]));
    assert_eq!(lines[1]["window_s"], 900);
}

#[test]
fn a_loop_that_goes_quiet_clears_after_the_window() {
    let r = Rig::with_peer_messages();
    r.ping_pong("a", "b", EACH_WAY);
    assert_eq!(r.suspected().len(), 1);

    // Still inside the window: still a loop.
    r.after(10 * MIN);
    assert!(r.cleared().is_empty(), "{:?}", r.cleared());

    // The messages are older than 15 minutes now.
    r.after(5 * MIN + SEC);
    let cleared = r.cleared();
    let mut focuses: Vec<&str> = cleared.iter().filter_map(|l| l["focus"].as_str()).collect();
    focuses.sort();
    assert_eq!(focuses, vec!["a", "b"], "{cleared:?}");
    assert!(
        cleared.iter().all(|l| l["reason"] == "quiet"),
        "{cleared:?}"
    );

    // Cleared once, not on every tick.
    r.after(MIN);
    r.after(MIN);
    assert_eq!(r.cleared().len(), 2);
    assert_eq!(r.suspected().len(), 1);
}

#[test]
fn a_ring_of_three_is_one_suspected_loop() {
    let r = Rig::with_peer_messages();

    for _ in 0..EACH_WAY {
        r.sends("a", "b");
        r.sends("b", "c");
        r.sends("c", "a");
    }

    let lines = r.suspected();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["focuses"], json!(["a", "b", "c"]));
    assert_eq!(lines[0]["messages"], 18);
    assert_eq!(lines[0]["window_s"], 900);
}

#[test]
fn one_way_traffic_and_short_exchanges_never_trip() {
    // A lot one way, a little back.
    let r = Rig::with_peer_messages();
    for _ in 0..20 {
        r.sends("a", "b");
    }
    for _ in 0..(EACH_WAY - 1) {
        r.sends("b", "a");
    }
    r.tick();
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());
    assert_eq!(
        r.observed().len(),
        20 + EACH_WAY - 1,
        "all of it was observed"
    );

    // Five each way.
    let r = Rig::with_peer_messages();
    r.ping_pong("a", "b", EACH_WAY - 1);
    r.tick();
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());

    // Six one way and five the other: still not.
    let r = Rig::with_peer_messages();
    r.ping_pong("a", "b", EACH_WAY - 1);
    r.sends("a", "b");
    r.tick();
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());
}

#[test]
fn a_slow_exchange_never_trips() {
    // One message each way every five minutes, for two hours: never six each
    // way within fifteen minutes.
    let r = Rig::with_peer_messages();
    for _ in 0..24 {
        r.sends("a", "b");
        r.sends("b", "a");
        r.after(5 * MIN);
    }
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());
    assert_eq!(r.observed().len(), 48);
}

#[test]
fn outside_messages_never_trip() {
    let r = Rig::with_peer_messages();

    for _ in 0..40 {
        r.send_from_outside("b");
    }
    for _ in 0..40 {
        r.send_from_outside("a");
    }
    // b answers a a few times, well short of a loop, and a never answers.
    for _ in 0..(EACH_WAY + 2) {
        r.sends("b", "a");
    }
    r.tick();

    assert!(r.suspected().is_empty(), "{:?}", r.suspected());
    assert_eq!(r.observed().len(), 80 + EACH_WAY + 2);
}

#[test]
fn outside_messages_do_not_count_toward_a_real_exchange() {
    // Five each way among focuses, plus plenty from outside: still five.
    let r = Rig::with_peer_messages();
    for _ in 0..(EACH_WAY - 1) {
        r.sends("a", "b");
        r.send_from_outside("b");
        r.sends("b", "a");
        r.send_from_outside("a");
    }
    r.tick();
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());
}

#[test]
fn a_suspected_loop_tells_no_session_and_stores_nothing() {
    let r = Rig::with_peer_messages_and_store();
    r.force_store_write();
    let before = r.store_bytes().expect("the store was written");

    r.ping_pong("a", "b", EACH_WAY);
    assert_eq!(r.suspected().len(), 1);
    r.tick();
    r.after(WINDOW + MIN);
    assert_eq!(r.cleared().len(), 2, "the loop came and went");

    assert!(r.deliveries().is_empty(), "{:?}", r.deliveries());
    assert!(r.withdrawn().is_empty());
    for list in [
        &r.port.withdrawn_prs,
        &r.port.withdrawn_reviews,
        &r.port.withdrawn_subscriptions,
        &r.port.withdrawn_terminals,
    ] {
        assert!(list.lock().unwrap().is_empty());
    }
    assert_eq!(
        r.store_bytes().expect("still there"),
        before,
        "the store is untouched"
    );
    let store: Value = serde_json::from_slice(&before).unwrap();
    assert!(
        store
            .as_object()
            .unwrap()
            .keys()
            .all(|k| !k.contains("peer") && !k.contains("loop")),
        "{store}"
    );
}

#[test]
fn a_departed_focus_is_forgotten_and_a_focus_missing_from_one_push_is_not() {
    // `a` is absent from a registry push that does not list it as departed:
    // what it did still counts.
    let r = Rig::with_peer_messages();
    r.ping_pong("a", "b", EACH_WAY - 1);
    r.engine.on_registry(&strs(&["b"]), &[]);
    r.engine.on_registry(&strs(&["b", "c"]), &[]);
    r.tick();
    r.ping_pong("a", "b", 1);
    assert_eq!(r.suspected().len(), 1, "state survived the pushes");

    // `a` departed: its past is gone, and one exchange more is not a loop.
    let r = Rig::with_peer_messages();
    r.ping_pong("a", "b", EACH_WAY - 1);
    r.engine.on_registry(&strs(&["b"]), &strs(&["a"]));
    r.tick();
    r.ping_pong("a", "b", 1);
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());

    // And it can be a loop again from scratch.
    r.ping_pong("a", "b", EACH_WAY - 1);
    assert_eq!(r.suspected().len(), 1, "{:?}", r.suspected());
}

#[test]
fn peer_counts_do_not_survive_a_restart() {
    // Without a restart, five and one more each way is a loop.
    let control = Rig::with_peer_messages();
    control.ping_pong("a", "b", EACH_WAY - 1);
    control.ping_pong("a", "b", 1);
    assert_eq!(control.suspected().len(), 1);

    // With one in between, the daemon forgets the five.
    let r = Rig::with_peer_messages();
    r.ping_pong("a", "b", EACH_WAY - 1);
    let r = r.restart();
    assert!(
        r.engine.observes_peer_messages(),
        "the flag is config, kept"
    );
    r.ping_pong("a", "b", 1);
    r.tick();
    assert!(r.suspected().is_empty(), "{:?}", r.suspected());
    assert_eq!(
        r.observed().len(),
        2 * (EACH_WAY - 1) + 2,
        "the audit file is the log"
    );

    // The same message ids are new to the daemon after a restart.
    let mut rx = r.engine.peer_events();
    r.receives("b", receipt(Some("a"), Some(ID1), true));
    let before = drain(&mut rx).len();
    let r = r.restart();
    let mut rx = r.engine.peer_events();
    r.receives("b", receipt(Some("a"), Some(ID1), true));
    assert_eq!(before, 1);
    assert_eq!(drain(&mut rx).len(), 1);
}

// ── what never reaches the store, the audit or the event ────────────────────

#[test]
fn nothing_of_a_peer_messages_text_reaches_the_store_the_audit_or_the_event() {
    // A receipt cannot hold text (see `peer_receipt`'s tests); what it can
    // hold is a tag, an id and counts. Whatever is in it, the outputs carry
    // only the fields the contract names, and never an id or a rejected tag.
    let r = Rig::with_peer_messages_and_store();
    let mut rx = r.engine.peer_events();
    let canary = "CANARY secret text/with spaces";
    let id = "cccccccc-1111-4111-8111-111111111111";

    r.receives("b", receipt(Some(canary), Some(id), true));
    r.receives(canary, receipt(Some("a"), Some(id), true));
    r.receives("b", receipt(Some("a"), Some(id), true));
    r.send_from_outside("b");
    r.ping_pong("a", "b", EACH_WAY);
    r.force_store_write();

    let events = drain(&mut rx);
    assert!(events.len() > 2);
    for e in &events {
        let shown = serde_json::to_string(e).unwrap();
        assert!(!shown.contains("CANARY"), "{shown}");
        let facts = facts(e);
        let mut names = keys(&facts);
        names.retain(|k| k != "from" && k != "sender_turn");
        assert_eq!(
            names,
            strs(&["began_turn", "bytes", "hops", "outside", "to"]),
            "{shown}"
        );
        assert_eq!(e.content, None);
    }

    let audit = std::fs::read_to_string(r.audit_path()).unwrap();
    let store = std::fs::read_to_string(r.store_file()).unwrap_or_default();
    for (what, text) in [("audit", &audit), ("store", &store)] {
        assert!(!text.contains("CANARY"), "{what}: {text}");
        assert!(!text.contains(id), "{what}: {text}");
    }
    let allowed = [
        "ts",
        "event",
        "focus",
        "from_focus",
        "sender",
        "unpublishable",
        "began_turn",
        "sender_turn",
        "bytes",
        "hops",
        "focuses",
        "messages",
        "window_s",
        "reason",
    ];
    for line in r
        .audit()
        .into_iter()
        .filter(|l| l["event"].as_str().is_some_and(|e| e.starts_with("peer_")))
    {
        for key in line.as_object().unwrap().keys() {
            assert!(allowed.contains(&key.as_str()), "{key} in {line}");
        }
    }
    assert!(
        !store.contains("peer"),
        "peer observation keeps nothing in the store: {store}"
    );
}
