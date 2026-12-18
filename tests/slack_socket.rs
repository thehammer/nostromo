//! Fred's live Slack channel (Socket Mode) against the fake Slack: events
//! become Needs-you rows within seconds, every envelope is acked once and
//! applied once, a dropped or silent socket falls back to polling and comes
//! back only after a reconcile pass, reconnects back off 2/4/8/16/32 s then one
//! try per five minutes until Retry or a wake, Slack's own disconnect reasons
//! are told apart, and a quiet hour is cheap.
//!
//! Determinism. The engine and the channel run as spawned tasks on one manual
//! clock shared with the HTTP client (see `support/slack_socket_rig.rs`); a test
//! "advances time" with `Live::tick`/`advance*` and gives the loopback I/O a few
//! real milliseconds to settle. No `tokio::time::pause` (it would fire the
//! client's request timeout against the HTTP fake). The channel's Tier-1 limiter
//! (one `apps.connections.open` a minute) jumps the manual clock forward at
//! once, so reconnect tests assert on `fake.opens()` and on states, never on
//! exact clock reads. Nothing touches the real Slack, `~/.nostromo` or the
//! Keychain. The log guard (tokens, ticket URL, names, text) is
//! `slack_socket_log_guard.rs`, its own binary.

use std::time::Duration;

use nostromo::data::fred_needs_you::{FredSourceState, NeedsYouKind};
use nostromo::data::slack::model::ConvKind as ModelKind;
use nostromo::data::slack::socket::translate;
use nostromo::data::slack::source::{LiveOffReason, SlackCommand, SlackEvent, SlackMode};
use serde_json::{json, Value};

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_socket_rig.rs"]
mod live;
#[path = "support/slack_source_rig.rs"]
mod rig;

use fake_slack::{message_event, ConvKind, FakeMessage, FakeSlack, FakeUserGroup};
use live::{real_ms, until, Live, Opts};
use rig::{msg, seed, seed_read, t, ts, ts_at, BASE, DAY};

// ── the workspace and the events ─────────────────────────────────────────────

/// A DM, three channels (public, public, private) and a thread he is in, all
/// read, plus a usergroup he belongs to (the S1b workspace).
async fn standard() -> FakeSlack {
    let fake = FakeSlack::start().await;
    fake.with(|w| {
        w.users.push(("U0OTHER".into(), "Olive Other".into()));
        w.usergroups.push(FakeUserGroup {
            id: "S0GRP".into(),
            handle: "oncall".into(),
            users: vec!["U0ME".into()],
        });
    });
    seed_read(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![msg(1, "U0PEER", "an old hello")],
    );
    seed_read(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![msg(1, "U0PEER", "old news")],
    );
    seed_read(
        &fake,
        "C2",
        ConvKind::Public,
        "ops",
        vec![msg(1, "U0PEER", "old ops")],
    );
    seed_read(
        &fake,
        "C3",
        ConvKind::Private,
        "quiet",
        vec![msg(1, "U0PEER", "old quiet")],
    );
    seed(
        &fake,
        "C4",
        ConvKind::Public,
        "threads",
        vec![
            msg(2, "U0PEER", "the parent of the thread"),
            msg(3, "U0ME", "my reply in the thread").reply_to(&ts(2)),
        ],
        "0",
    );
    fake
}

fn id(conv: &str, n: u64) -> String {
    format!("slack:{conv}:{}", ts(n))
}

fn thread_id(conv: &str, parent: u64) -> String {
    format!("slack:{conv}:{}:thread", ts(parent))
}

fn rows_of(rows: &[(String, NeedsYouKind)]) -> Vec<(String, NeedsYouKind)> {
    let mut v = rows.to_vec();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// A DM from the peer in `D1` at `n` seconds after the clock's base.
fn dm(n: u64, text: &str) -> Value {
    message_event("D1", "im", "U0PEER", text, &ts(n))
}

fn changed(channel: &str, kind: &str, user: &str, text: &str, n: u64) -> Value {
    json!({
        "type": "message", "subtype": "message_changed", "hidden": true,
        "channel": channel, "channel_type": kind, "event_ts": ts(n + 1),
        "message": {
            "type": "message", "user": user, "text": text, "ts": ts(n),
            "edited": {"user": user, "ts": ts(n + 1)},
        },
    })
}

fn deleted(channel: &str, kind: &str, n: u64) -> Value {
    json!({
        "type": "message", "subtype": "message_deleted", "hidden": true,
        "channel": channel, "channel_type": kind, "deleted_ts": ts(n), "event_ts": ts(n + 1),
    })
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. Connected and Live: what becomes a row
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_dm_a_mention_a_group_mention_and_a_thread_reply_become_rows_within_five_seconds_and_noise_does_not(
) {
    let live = Live::up(standard().await).await;
    assert_eq!(live.state(), FredSourceState::Live);
    assert!(live.rows().is_empty(), "{:?}", live.rows());

    let f = &live.fake;
    f.deliver_event(dm(10, "hello dm"));
    f.deliver_event(message_event(
        "C1",
        "channel",
        "U0PEER",
        "hey <@U0ME> ping",
        &ts(11),
    ));
    f.deliver_event(message_event(
        "C3",
        "group",
        "U0PEER",
        "private <@U0ME> ping",
        &ts(12),
    ));
    let mut reply = message_event("C4", "channel", "U0OTHER", "a later reply", &ts(13));
    reply["thread_ts"] = json!(ts(2));
    f.deliver_event(reply);
    // none of these may become a row
    f.deliver_event(message_event(
        "C2",
        "channel",
        "U0PEER",
        "<!here> anyone around",
        &ts(14),
    ));
    f.deliver_event(message_event(
        "C2",
        "channel",
        "U0PEER",
        "just chatter",
        &ts(15),
    ));
    f.deliver_event(message_event(
        "C2",
        "channel",
        "U0ME",
        "my own <@U0ME> note",
        &ts(16),
    ));

    let expected = rows_of(&[
        (id("C1", 11), NeedsYouKind::SlackMention),
        (id("C3", 12), NeedsYouKind::SlackMention),
        (thread_id("C4", 2), NeedsYouKind::SlackThread),
        ("slack:D1".to_string(), NeedsYouKind::SlackDm),
    ]);
    let took = live.advance_until(|| live.rows() == expected, 5).await;
    assert!(
        took.is_some(),
        "the rows never matched within 5 s.\nwant {expected:?}\ngot  {:?}",
        live.rows()
    );
    // and the noise never shows up afterwards either
    live.advance(5).await;
    assert_eq!(live.rows(), expected);
    assert_eq!(live.state(), FredSourceState::Live);
}

#[tokio::test]
async fn a_dm_in_a_conversation_the_model_had_not_listed_becomes_a_row_within_five_seconds() {
    let live = Live::up(standard().await).await;
    assert!(live.conv("D9").is_none(), "the model lists no D9 yet");
    // The person starts a new DM after the last listing.
    seed(
        &live.fake,
        "D9",
        ConvKind::Im,
        "",
        vec![msg(20, "U0PEER", "a new person writes")],
        "0",
    );
    live.fake.deliver_event(message_event(
        "D9",
        "im",
        "U0PEER",
        "a new person writes",
        &ts(20),
    ));

    let took = live.advance_until(|| live.has_row("slack:D9"), 5).await;
    assert!(
        took.is_some(),
        "a DM to an unlisted conversation never became a row: {:?}",
        live.rows()
    );
    let c = live.conv("D9").expect("the conversation is now known");
    assert_eq!(c.kind, ModelKind::Im, "its kind comes from the event");
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. Edits and deletes
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_edited_message_shows_its_new_text_and_is_marked_edited() {
    let live = Live::up(standard().await).await;
    live.fake.deliver_event(dm(10, "first draft"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
    assert_eq!(live.row_title("slack:D1").as_deref(), Some("first draft"));

    live.fake
        .deliver_event(changed("D1", "im", "U0PEER", "edited text", 10));
    let took = live
        .advance_until(
            || live.row_title("slack:D1").as_deref() == Some("edited text"),
            5,
        )
        .await;
    assert!(
        took.is_some(),
        "the row kept its old title: {:?}",
        live.row_title("slack:D1")
    );

    let held = live.messages("D1", None, None, 50).await;
    let m = held
        .iter()
        .find(|m| m.ts == t(10))
        .expect("the edited message is still held");
    assert_eq!(m.text, "edited text");
    assert!(m.edited, "it is marked edited");
    assert_eq!(live.state(), FredSourceState::Live);
}

#[tokio::test]
async fn a_deleted_message_leaves_the_model_and_its_rows_within_five_seconds() {
    let live = Live::up(standard().await).await;
    live.fake.deliver_event(dm(10, "oops wrong chat"));
    live.fake.deliver_event(message_event(
        "C1",
        "channel",
        "U0PEER",
        "hey <@U0ME> also oops",
        &ts(11),
    ));
    let both = rows_of(&[
        (id("C1", 11), NeedsYouKind::SlackMention),
        ("slack:D1".to_string(), NeedsYouKind::SlackDm),
    ]);
    assert!(live
        .advance_until(|| live.rows() == both, 5)
        .await
        .is_some());

    live.fake.deliver_event(deleted("D1", "im", 10));
    let took = live.advance_until(|| !live.has_row("slack:D1"), 5).await;
    assert!(took.is_some(), "the DM row stayed: {:?}", live.rows());
    assert!(
        live.has_row(&id("C1", 11)),
        "only the deleted message's row goes"
    );
    let held = live.messages("D1", None, None, 50).await;
    assert!(
        held.iter().all(|m| m.ts != t(10)),
        "the deleted message is still held"
    );

    live.fake.deliver_event(deleted("C1", "channel", 11));
    assert!(
        live.advance_until(|| live.rows().is_empty(), 5)
            .await
            .is_some(),
        "the mention row stayed: {:?}",
        live.rows()
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. Acks and duplicates
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn every_envelope_is_acked_exactly_once_whether_or_not_it_is_used() {
    let live = Live::up(standard().await).await;
    let f = &live.fake;
    let ids = [
        f.deliver_event(dm(10, "hello")),
        f.deliver_event(message_event(
            "C1",
            "channel",
            "U0PEER",
            "<@U0ME> hi",
            &ts(11),
        )),
        f.deliver_event(changed("D1", "im", "U0PEER", "hello again", 10)),
        // ones the channel has no use for
        f.deliver_event(
            json!({"type": "message", "subtype": "channel_join", "channel": "C2",
            "channel_type": "channel", "user": "U0PEER", "text": "joined", "ts": ts(12)}),
        ),
        f.deliver_event(
            json!({"type": "channel_marked", "channel": "D1", "ts": ts(5),
            "event_ts": ts(13)}),
        ),
        f.deliver_event_authorized(dm(14, "someone else's authorisation"), true),
    ];
    let n = ids.len();
    assert!(
        until(|| f.acked_envelopes() == n, 3_000).await,
        "only {} of {n} envelopes were acked",
        f.acked_envelopes()
    );
    // give any stray second ack time to arrive
    real_ms(250).await;
    assert_eq!(f.acked_envelopes(), n);
    assert_eq!(f.acks(), n, "an envelope was acked more than once");
    assert_eq!(f.bad_acks(), 0, "an ack was more than the envelope id");
}

#[tokio::test]
async fn an_envelope_is_acked_at_once_even_when_the_engine_is_busy_so_slack_never_resends_it() {
    let live = Live::up_with(
        standard().await,
        Opts {
            iteration_timeout: Some(Duration::from_millis(1_500)),
            ..Default::default()
        },
    )
    .await;
    live.fake.require_ack(Duration::from_millis(300));

    // Keep the engine stuck inside a stalled history call.
    let before = live.fake.requests("conversations.history");
    live.fake.stall("conversations.history");
    live.retry().await;
    assert!(
        until(
            || live.fake.requests("conversations.history") > before,
            3_000
        )
        .await,
        "the engine never made the call that stalls it"
    );

    // More envelopes than the engine's command queue holds (32): acking must not
    // wait for the engine to take them.
    const N: usize = 40;
    for i in 0..N {
        live.fake
            .deliver_event(dm(10 + i as u64, "while the engine is busy"));
    }
    assert!(
        until(|| live.fake.acks() >= N, 1_500).await,
        "only {} of {N} envelopes were acked while the engine was busy",
        live.fake.acks()
    );
    // Three resend intervals (100 ms tick, 300 ms patience) and more pass.
    real_ms(900).await;
    assert_eq!(
        live.fake.acks(),
        N,
        "Slack resent an envelope that had been acked"
    );
    assert_eq!(live.fake.acked_envelopes(), N);
    live.fake.unstall("conversations.history");
}

#[tokio::test]
async fn a_resent_envelope_is_acked_again_but_not_applied_twice() {
    let live = Live::up(standard().await).await;
    let first = live.fake.deliver_event(dm(10, "first draft"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
    live.fake
        .deliver_event(changed("D1", "im", "U0PEER", "edited text", 10));
    assert!(live
        .advance_until(
            || live.row_title("slack:D1").as_deref() == Some("edited text"),
            5
        )
        .await
        .is_some());

    // Slack sends the first envelope again (it did not see the ack in time).
    let acks = live.fake.acks();
    live.fake.resend_envelope(&first);
    assert!(
        until(|| live.fake.acks() > acks, 2_000).await,
        "the repeat was not acked"
    );
    live.advance(3).await;

    assert_eq!(
        live.row_title("slack:D1").as_deref(),
        Some("edited text"),
        "the repeat of the first envelope was applied again"
    );
    assert_eq!(live.rows().len(), 1, "{:?}", live.rows());
    assert_eq!(live.conv("D1").map(|c| c.unread), Some(1));
}

#[tokio::test]
async fn a_resent_envelope_does_not_bring_a_deleted_message_back() {
    let live = Live::up(standard().await).await;
    let first = live.fake.deliver_event(dm(10, "regretted"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
    live.fake.deliver_event(deleted("D1", "im", 10));
    assert!(live
        .advance_until(|| !live.has_row("slack:D1"), 5)
        .await
        .is_some());

    let acks = live.fake.acks();
    live.fake.resend_envelope(&first);
    assert!(until(|| live.fake.acks() > acks, 2_000).await);
    live.advance(3).await;
    assert!(
        !live.has_row("slack:D1"),
        "a repeated envelope resurrected a deleted message"
    );
}

#[tokio::test]
async fn an_event_authorised_as_a_bot_is_acked_but_not_applied() {
    let live = Live::up(standard().await).await;
    live.fake
        .deliver_event_authorized(dm(10, "meant for someone else"), true);
    assert!(until(|| live.fake.acked_envelopes() == 1, 3_000).await);
    live.advance(5).await;
    assert!(live.rows().is_empty(), "{:?}", live.rows());
    assert_eq!(live.conv("D1").map(|c| c.unread), Some(0));

    // the channel is still alive and applies the person's own deliveries
    live.fake.deliver_event(dm(11, "for me"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
}

#[tokio::test]
async fn unsupported_subtypes_and_other_event_types_are_acked_and_ignored() {
    let live = Live::up(standard().await).await;
    let f = &live.fake;
    f.deliver_event(
        json!({"type": "message", "subtype": "channel_join", "channel": "C1",
        "channel_type": "channel", "user": "U0PEER", "text": "<@U0ME> has joined", "ts": ts(10)}),
    );
    f.deliver_event(
        json!({"type": "message", "subtype": "channel_topic", "channel": "C2",
        "channel_type": "channel", "user": "U0PEER", "text": "new topic <@U0ME>", "ts": ts(11)}),
    );
    f.deliver_event(
        json!({"type": "channel_marked", "channel": "D1", "ts": ts(5),
        "event_ts": ts(12)}),
    );
    f.deliver_event(
        json!({"type": "reaction_added", "user": "U0PEER", "reaction": "tada",
        "item": {"type": "message", "channel": "D1", "ts": ts(1)}, "event_ts": ts(13)}),
    );
    assert!(until(|| f.acked_envelopes() == 4, 3_000).await);
    live.advance(5).await;
    assert!(live.rows().is_empty(), "{:?}", live.rows());
    assert_eq!(live.state(), FredSourceState::Live);

    f.deliver_event(dm(14, "a real one"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. A dropped connection: polling, reconnecting, Live only after a pass
// ═════════════════════════════════════════════════════════════════════════════

/// Drop the socket and keep it from coming back; a message that exists only in
/// Slack's history must reach a row through polling within `bound_secs`.
async fn polling_after_a_drop(battery: bool, bound_secs: u64) {
    let live = Live::up_with(
        standard().await,
        Opts {
            battery,
            ..Default::default()
        },
    )
    .await;
    live.fake.refuse_opens(1_000);
    live.fake.drop_connection();
    let off = live
        .advance_until(|| live.state() == FredSourceState::LiveOff, 30)
        .await;
    assert!(off.is_some(), "never LiveOff, state {:?}", live.state());
    assert_eq!(live.live_reason(), None, "a plain drop has no reason");

    live.fake
        .deliver("D1", msg(10, "U0PEER", "only in history"));
    let found = live
        .advance_until(|| live.has_row("slack:D1"), bound_secs)
        .await;
    assert!(
        found.is_some(),
        "polling did not deliver the DM within {bound_secs} s (battery={battery}); state {:?}",
        live.state()
    );
}

#[tokio::test]
async fn after_a_drop_polling_delivers_a_new_dm_within_sixty_seconds_on_power() {
    polling_after_a_drop(false, 60).await;
}

#[tokio::test]
async fn after_a_drop_polling_delivers_a_new_dm_within_two_minutes_on_battery() {
    polling_after_a_drop(true, 120).await;
}

#[tokio::test]
async fn a_dropped_connection_comes_back_within_seconds_and_events_flow_again() {
    let live = Live::up(standard().await).await;
    live.fake.drop_connection();
    assert!(
        live.advance_until(|| live.state() == FredSourceState::LiveOff, 30)
            .await
            .is_some(),
        "never LiveOff"
    );
    // A reconnect is within seconds; Live waits for a reconcile pass, which a
    // socket that just reconnected spaces two minutes from the last one.
    assert!(
        live.advance_until(|| live.fake.connections() == 2, 30)
            .await
            .is_some(),
        "no second connection within 30 s"
    );
    let back = live
        .advance_until(|| live.state() == FredSourceState::Live, 150)
        .await;
    assert!(
        back.is_some(),
        "not Live within 150 s: connections {}, state {:?}",
        live.fake.connections(),
        live.state()
    );
    assert_eq!(live.fake.open_connections(), 1);

    live.fake.deliver_event(dm(10, "after the reconnect"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
}

#[tokio::test]
async fn after_a_reconnect_the_state_is_not_live_until_a_reconcile_pass_has_succeeded() {
    let live = Live::up_with(
        standard().await,
        Opts {
            iteration_timeout: Some(Duration::from_millis(400)),
            ..Default::default()
        },
    )
    .await;
    // No reconcile pass can finish while history is stuck.
    live.fake.stall("conversations.history");
    live.fake.drop_connection();
    let reconnected = live
        .advance_until(|| live.fake.connections() == 2, 10)
        .await;
    assert!(reconnected.is_some(), "the channel never reconnected");

    // The new connection has said hello; look at the state for a while.
    let mut seen = Vec::new();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_millis(1_500) {
        seen.push(live.state());
        real_ms(5).await;
    }
    assert!(
        !seen.contains(&FredSourceState::Live),
        "Live was shown after hello but before any reconcile pass had succeeded: {seen:?}"
    );

    live.fake.unstall("conversations.history");
    let history_before = live.fake.requests("conversations.history");
    let back = live
        .advance_until_by(|| live.state() == FredSourceState::Live, 300, 10)
        .await;
    assert!(back.is_some(), "never Live again, state {:?}", live.state());
    assert!(
        live.fake.requests("conversations.history") > history_before,
        "Live came back without a pass reading Slack"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. A silent socket
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_socket_that_goes_silent_is_given_up_after_sixty_seconds_and_polling_catches_up() {
    let live = Live::up(standard().await).await;
    // One last frame, then nothing: the clock stands still meanwhile.
    live.fake.ping();
    real_ms(60).await;
    live.fake.silent_drop();
    live.fake
        .deliver("D1", msg(10, "U0PEER", "exists only in history"));

    live.advance(59).await;
    assert_eq!(
        live.state(),
        FredSourceState::Live,
        "a socket was declared dead before 59 s of silence"
    );
    let off = live
        .advance_until(|| live.state() != FredSourceState::Live, 3)
        .await;
    assert!(
        off.is_some(),
        "the silent socket was still trusted 62 s after its last frame"
    );
    assert_eq!(live.state(), FredSourceState::LiveOff);

    let found = live
        .advance_until_by(|| live.has_row("slack:D1"), 300, 5)
        .await;
    assert!(
        found.is_some(),
        "a message that only exists in history was not found within 5 minutes"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. Backoff, the slow retry, Retry and wake
// ═════════════════════════════════════════════════════════════════════════════

/// Five refused reconnects in a row after a drop. Returns `opens` before the
/// drop (so the refused attempts are `base+1..=base+5`). The drop itself comes
/// right after `hello` (no simulated time has passed), so it is a failure too:
/// six in all, and the fifth refused attempt is about 360 test seconds after the
/// drop (4 + 8 + 16 + 32 + 300; the limiter's own clock jumps are not counted).
async fn five_refused_attempts(live: &Live) -> usize {
    let base = live.fake.opens();
    live.fake.refuse_opens(5);
    live.fake.drop_connection();
    let fifth = live
        .advance_until(|| live.fake.opens() >= base + 5, 600)
        .await;
    assert!(
        fifth.is_some(),
        "only {} refused attempts after the drop in 400 s",
        live.fake.opens() - base
    );
    // let the channel finish handling the fifth refusal before time moves
    real_ms(80).await;
    assert_eq!(live.fake.opens(), base + 5);
    assert_ne!(live.state(), FredSourceState::Live);
    base
}

#[tokio::test]
async fn after_five_failed_reconnects_it_tries_only_every_five_minutes() {
    let live = Live::up(standard().await).await;
    let base = five_refused_attempts(&live).await;

    // 32 s (the old fifth step) later: nothing.
    live.advance_by(32, 4).await;
    assert_eq!(live.fake.opens(), base + 5, "tried again after 32 s");
    // and nothing until just under five minutes.
    live.advance_by(264, 33).await; // 296 s in all
    live.advance(3).await; // 299 s
    assert_eq!(
        live.fake.opens(),
        base + 5,
        "tried again before five minutes"
    );

    live.advance(2).await; // 301 s
    assert!(
        until(|| live.fake.opens() == base + 6, 2_000).await,
        "no sixth attempt five minutes after the fifth (opens {})",
        live.fake.opens()
    );
    // The refusals are used up: this one connects.
    assert!(
        until(|| live.state() == FredSourceState::Live, 5_000).await,
        "never Live after the sixth attempt, state {:?}",
        live.state()
    );
    assert_eq!(live.fake.open_connections(), 1);
}

#[tokio::test]
async fn retry_resets_the_failure_count_and_the_next_attempt_is_at_once() {
    let live = Live::up(standard().await).await;
    let base = five_refused_attempts(&live).await;
    // well inside the five-minute wait, and past Slack's one-a-minute limit
    live.advance_by(120, 30).await;
    assert_eq!(live.fake.opens(), base + 5);

    // The next attempt fails too, so the wait after it shows the count.
    live.fake.refuse_opens(1);
    live.retry().await;
    assert!(
        until(|| live.fake.opens() == base + 6, 3_000).await,
        "Retry did not make an attempt at once"
    );
    real_ms(80).await;
    live.advance(3).await;
    assert_eq!(
        live.fake.opens(),
        base + 6,
        "the next wait was shorter than 4 s"
    );
    live.advance(2).await;
    assert!(
        until(|| live.fake.opens() == base + 7, 3_000).await,
        "after Retry the next attempt waited more than 5 s: the failure count was not reset"
    );
    assert!(
        until(|| live.state() == FredSourceState::Live, 5_000).await,
        "never Live, state {:?}",
        live.state()
    );
}

#[tokio::test]
async fn a_wake_resets_the_failure_count_and_the_next_attempt_is_at_once() {
    let live = Live::up(standard().await).await;
    let base = five_refused_attempts(&live).await;
    live.advance_by(120, 30).await;
    assert_eq!(live.fake.opens(), base + 5);

    live.fake.refuse_opens(1);
    live.wake();
    assert!(
        until(|| live.fake.opens() == base + 6, 3_000).await,
        "a wake did not make an attempt at once"
    );
    real_ms(80).await;
    live.advance(3).await;
    assert_eq!(
        live.fake.opens(),
        base + 6,
        "the next wait was shorter than 4 s"
    );
    live.advance(2).await;
    assert!(
        until(|| live.fake.opens() == base + 7, 3_000).await,
        "after a wake the next attempt waited more than 5 s: the failure count was not reset"
    );
    assert!(until(|| live.state() == FredSourceState::Live, 5_000).await);
}

#[tokio::test]
async fn a_wake_is_not_a_failure_so_five_wakes_in_a_row_never_slow_the_retries() {
    let live = Live::up(standard().await).await;
    live.fake.refuse_opens(1_000);
    live.fake.drop_connection();
    assert!(live
        .advance_until(|| live.state() == FredSourceState::LiveOff, 30)
        .await
        .is_some());
    let base = live.fake.opens();

    // Six wakes, each answered by an attempt (refused) without any time passing.
    for k in 1..=6 {
        live.wake();
        assert!(
            until(|| live.fake.opens() == base + k, 3_000).await,
            "wake {k} did not make an attempt at once (opens {})",
            live.fake.opens()
        );
        real_ms(60).await;
    }
    // Had the wakes counted as failures the wait would now be five minutes.
    live.advance(5).await;
    assert!(
        until(|| live.fake.opens() == base + 7, 3_000).await,
        "after six wakes the next attempt did not come within 5 s: the wakes were counted as failures"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. Wake while Live
// ═════════════════════════════════════════════════════════════════════════════

/// A wake while Live: the channel closes the connection, tells the engine
/// (`LiveOff`), dials a new one and tells the engine again (`GoLive`); the
/// engine publishes each of those and is Live again once it has reconciled.
///
/// `engine_busy`: the engine is inside a call to Slack that does not answer
/// when the wake arrives (so it handles nothing and publishes nothing until it
/// answers). The new connection is then up while the view still says Live from
/// before the wake: "Live and two connections" is not "back", the view must
/// have left Live and come back.
async fn a_wake_while_live(engine_busy: bool) {
    let live = Live::up(standard().await).await;
    let log = live.record();
    let left_live = || log.states().iter().any(|s| *s != FredSourceState::Live);
    if engine_busy {
        // The engine is in the middle of its five-minute reconcile pass, its
        // first call answered 0.8 s (real time) late.
        let before = live.fake.requests("users.conversations");
        live.fake
            .slow("users.conversations", Duration::from_millis(800));
        live.advance(301).await;
        assert!(
            until(|| live.fake.requests("users.conversations") > before, 3_000).await,
            "the reconcile pass never started"
        );
    }
    live.wake();
    if engine_busy {
        assert!(
            until(|| live.fake.connections() == 2, 5_000).await,
            "no new connection after the wake"
        );
        assert_eq!(
            (live.state(), log.states()),
            (FredSourceState::Live, vec![FredSourceState::Live]),
            "the busy engine must not have published anything yet"
        );
        live.fake.slow("users.conversations", Duration::ZERO);
    }
    let back = live
        .advance_until(
            || live.fake.connections() == 2 && left_live() && live.state() == FredSourceState::Live,
            // A late answer costs real time, not clock time, and each simulated
            // second takes a few real milliseconds: leave room for it.
            if engine_busy { 120 } else { 30 },
        )
        .await;
    assert!(
        back.is_some(),
        "not Live again on a new connection in time: connections {}, state {:?}, seen {:?}",
        live.fake.connections(),
        live.state(),
        log.states()
    );
    assert!(
        left_live(),
        "a wake must leave Live (catching up) until the new connection is reconciled: {:?}",
        log.states()
    );
    assert_eq!(
        live.fake.open_connections(),
        1,
        "the old connection was left open"
    );

    live.fake.deliver_event(dm(10, "after the wake"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
}

#[tokio::test]
async fn a_wake_while_live_catches_up_on_a_new_connection_and_is_live_again_within_thirty_seconds()
{
    a_wake_while_live(false).await;
}

#[tokio::test]
async fn a_wake_while_the_engine_is_busy_is_not_taken_for_live_again_before_the_view_has_left_live()
{
    a_wake_while_live(true).await;
}

/// The state log keeps a state that was published and replaced with no
/// await in between (the engine takes two commands back to back and has
/// nothing due in between, so no observer task gets to run): the view then
/// only ever shows `Live` to anyone polling it.
#[tokio::test]
async fn the_state_log_sees_a_state_that_is_replaced_before_any_observer_runs() {
    let live = Live::engine(standard().await, Opts::default()).await;
    live.cmd
        .send(SlackCommand::SetMode(SlackMode::Reconcile))
        .await
        .unwrap();
    assert!(until(|| live.state() == FredSourceState::Live, 3_000).await);
    // A reconcile pass, so the next `GoLive` has to wait out its minimum gap
    // and the engine does no I/O for it.
    let before = live.fake.requests("users.conversations");
    live.clock.advance(Duration::from_secs(301));
    assert!(
        until(|| live.fake.requests("users.conversations") > before, 3_000).await,
        "no reconcile pass"
    );
    real_ms(100).await;
    assert_eq!(live.state(), FredSourceState::Live);

    let log = live.record();
    live.cmd.try_send(SlackCommand::GoLive).unwrap();
    live.cmd
        .try_send(SlackCommand::SetMode(SlackMode::Reconcile))
        .unwrap();
    assert!(
        until(|| log.states().len() >= 3, 3_000).await,
        "the log missed the state between the two commands: {:?}",
        log.states()
    );
    assert_eq!(
        log.states(),
        vec![
            FredSourceState::Live,
            FredSourceState::LiveOff,
            FredSourceState::Live
        ]
    );
}

#[tokio::test]
async fn after_a_wake_the_state_is_not_live_while_the_new_connection_has_no_hello() {
    let mut live = Live::engine(standard().await, Opts::default()).await;
    live.start_channel(live::fast_timing());
    assert!(until(|| live.state() == FredSourceState::Live, 8_000).await);

    live.fake.withhold_hello(true);
    live.wake();
    assert!(
        until(|| live.fake.connections() == 2, 3_000).await,
        "a wake did not open a new connection"
    );
    // the old one is closed, the new one is greeted by no one
    assert!(until(|| live.fake.open_connections() == 1, 3_000).await);
    live.advance(5).await;
    real_ms(100).await;
    assert_ne!(
        live.state(),
        FredSourceState::Live,
        "Live was shown on a connection that never said hello"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. Slack's own reasons
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn link_disabled_means_socket_mode_is_off_and_polling_carries_on_until_retry() {
    let live = Live::up(standard().await).await;
    live.fake.disconnect("link_disabled");
    assert!(
        until(
            || live.state() == FredSourceState::LiveOff
                && live.live_reason() == Some(LiveOffReason::SocketModeOff),
            3_000
        )
        .await,
        "state {:?}, reason {:?}",
        live.state(),
        live.live_reason()
    );
    assert!(until(|| live.fake.open_connections() == 0, 3_000).await);

    // polling carries on
    live.fake
        .deliver("D1", msg(10, "U0PEER", "only in history"));
    assert!(
        live.advance_until_by(|| live.has_row("slack:D1"), 60, 1)
            .await
            .is_some(),
        "polling stopped after link_disabled"
    );
    assert_eq!(live.live_reason(), Some(LiveOffReason::SocketModeOff));

    // it does not hammer Slack while Socket Mode is off
    live.advance_by(600, 30).await;
    assert_eq!(
        live.fake.opens(),
        1,
        "it kept reopening a link Slack disabled"
    );
    assert_eq!(live.fake.connections(), 1);

    // the operator fixes it at Slack and presses Retry
    live.retry().await;
    assert!(
        until(|| live.state() == FredSourceState::Live, 5_000).await,
        "Retry did not bring the socket back, state {:?}",
        live.state()
    );
    assert_eq!(live.live_reason(), None);
    assert_eq!(live.fake.open_connections(), 1);
}

#[tokio::test]
async fn a_refused_app_token_is_reported_as_such_and_polling_carries_on_until_retry() {
    let live = Live::up(standard().await).await;
    live.fake.app_token_error(Some("invalid_auth"));
    live.fake.drop_connection();
    let reported = live
        .advance_until(
            || live.live_reason() == Some(LiveOffReason::AppTokenInvalid),
            30,
        )
        .await;
    assert!(
        reported.is_some(),
        "state {:?}, reason {:?}, opens {}",
        live.state(),
        live.live_reason(),
        live.fake.opens()
    );
    assert_eq!(live.state(), FredSourceState::LiveOff);

    live.fake
        .deliver("D1", msg(10, "U0PEER", "only in history"));
    assert!(
        live.advance_until_by(|| live.has_row("slack:D1"), 60, 1)
            .await
            .is_some(),
        "polling stopped after the app token was refused"
    );
    let opens = live.fake.opens();
    live.advance_by(600, 30).await;
    assert_eq!(
        live.fake.opens(),
        opens,
        "it kept trying a refused app token"
    );

    live.fake.app_token_error(None);
    live.retry().await;
    assert!(
        until(|| live.state() == FredSourceState::Live, 5_000).await,
        "Retry with a good app token did not bring the socket back, state {:?}",
        live.state()
    );
    assert_eq!(live.live_reason(), None);
}

/// Slack announces a refresh: a second connection must be open before the
/// first one closes, the state never leaves Live, and an event delivered right
/// after still arrives.
async fn a_refresh_is_a_seamless_handover(reason: &str) {
    let live = Live::up(standard().await).await;
    // Slack refreshes long after the first open: the Tier-1 window has passed.
    live.advance(61).await;
    let log = live.record();
    live.fake.disconnect(reason);
    assert!(
        until(|| live.fake.connections() == 2, 3_000).await,
        "{reason}: no second connection"
    );
    assert_eq!(live.fake.opens(), 2, "{reason}: one new open, no more");
    assert!(
        until(|| live.fake.open_connections() == 1, 3_000).await,
        "{reason}: the old connection was never closed"
    );

    live.fake.deliver_event(dm(10, "right after the handover"));
    assert!(
        live.advance_until(|| live.has_row("slack:D1"), 5)
            .await
            .is_some(),
        "{reason}: an event after the handover never arrived"
    );
    assert_eq!(
        log.states(),
        vec![FredSourceState::Live],
        "{reason}: the state left Live during the handover"
    );
}

#[tokio::test]
async fn a_warning_that_slack_will_disconnect_is_handled_by_a_seamless_handover() {
    a_refresh_is_a_seamless_handover("warning").await;
}

#[tokio::test]
async fn a_refresh_requested_by_slack_is_handled_by_a_seamless_handover() {
    a_refresh_is_a_seamless_handover("refresh_requested").await;
}

#[tokio::test]
async fn the_old_connection_stays_open_until_the_new_one_has_said_hello() {
    let live = Live::up(standard().await).await;
    live.advance(61).await;
    live.fake.withhold_hello(true);
    live.fake.disconnect("warning");
    assert!(
        until(|| live.fake.connections() == 2, 3_000).await,
        "no second connection"
    );
    real_ms(300).await;
    assert_eq!(
        live.fake.open_connections(),
        2,
        "the first connection closed before the second had said hello"
    );
    assert_eq!(live.state(), FredSourceState::Live);
}

#[tokio::test]
async fn a_revoked_sign_in_closes_the_socket_and_it_is_not_reopened() {
    let live = Live::up(standard().await).await;
    live.fake.revoke();
    let out = live
        .advance_until_by(|| live.state() == FredSourceState::SignedOut, 150, 5)
        .await;
    assert!(out.is_some(), "never signed out, state {:?}", live.state());
    assert!(
        until(|| live.fake.open_connections() == 0, 3_000).await,
        "the socket stayed open after the sign-in ended"
    );
    live.advance_by(600, 30).await;
    assert_eq!(live.fake.open_connections(), 0);
    assert_eq!(
        live.fake.connections(),
        1,
        "the socket was reopened while signed out"
    );
    assert_eq!(live.fake.opens(), 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// Hello
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn without_a_hello_it_is_never_live_and_after_ten_seconds_the_connection_is_abandoned_and_retried(
) {
    let mut live = Live::engine(standard().await, Opts::default()).await;
    live.fake.withhold_hello(true);
    let log = live.record();
    live.start_channel(live::fast_timing());
    assert!(
        until(|| live.fake.connections() == 1, 3_000).await,
        "the channel never connected"
    );

    live.advance(9).await;
    assert_eq!(
        live.fake.open_connections(),
        1,
        "abandoned before the 10 s hello wait"
    );
    assert_ne!(live.state(), FredSourceState::Live);

    live.advance(2).await; // 11 s
    assert!(
        until(|| live.fake.open_connections() == 0, 3_000).await,
        "a connection that never said hello was kept"
    );
    assert!(
        !log.saw(FredSourceState::Live),
        "Live was shown without a hello: {:?}",
        log.states()
    );
    // The retry (its wait is clock-based) gets its hello this time.
    live.fake.withhold_hello(false);
    let back = live
        .advance_until(|| live.state() == FredSourceState::Live, 120)
        .await;
    assert!(
        back.is_some(),
        "never Live after the hello came, state {:?}",
        live.state()
    );
    assert_eq!(live.fake.opens(), 2, "exactly one retry");
    assert_eq!(live.fake.connections(), 2);
}

// ═════════════════════════════════════════════════════════════════════════════
// 9. A quiet hour
// ═════════════════════════════════════════════════════════════════════════════

/// 5 DMs and 40 channels, nothing unread, nothing arriving (the S1b idle
/// workspace).
fn seed_idle(fake: &FakeSlack) {
    for i in 1..=5u64 {
        seed_read(
            fake,
            &format!("D{i:02}"),
            ConvKind::Im,
            "",
            vec![FakeMessage::new(&ts_at(BASE - DAY + i), "U0PEER", "hi")],
        );
    }
    for i in 1..=40u64 {
        seed_read(
            fake,
            &format!("C{i:02}"),
            ConvKind::Public,
            &format!("chan-{i}"),
            vec![FakeMessage::new(
                &ts_at(BASE - 3 * DAY + i),
                "U0PEER",
                "old",
            )],
        );
    }
}

#[tokio::test]
async fn an_idle_hour_while_live_costs_no_more_than_the_reconcile_budget_plus_the_connection() {
    let fake = FakeSlack::start().await;
    seed_idle(&fake);
    let mut live = Live::engine(fake, Opts::default()).await;
    // The first catch-up spent this workspace's whole `conversations.info`
    // minute at one instant; let the window pass, as it does in real life, so
    // the first reconcile pass (which Live waits for) has its budget.
    live.advance_by(70, 10).await;
    live.start_channel(live::fast_timing());
    assert!(
        until(|| live.state() == FredSourceState::Live, 8_000).await,
        "never Live (state {:?})",
        live.state()
    );

    let before = rig::counts(&live.fake);
    // Slack pings a quiet socket; `tick` does the same at every step.
    live.advance_by(3_600, 10).await;
    real_ms(300).await;
    let after = rig::counts(&live.fake);

    let per_method: Vec<String> = rig::METHODS
        .iter()
        .enumerate()
        .filter(|(i, _)| after[*i] > before[*i])
        .map(|(i, m)| format!("{m}={}", after[i] - before[i]))
        .collect();
    let total: usize = (0..after.len()).map(|i| after[i] - before[i]).sum();
    let opens = live.fake.requests("apps.connections.open") - before[11];
    eprintln!(
        "[budget] live idle hour: total {total} ({})",
        per_method.join(", ")
    );
    assert!(
        opens <= 2,
        "{opens} connection opens in a quiet hour ({})",
        per_method.join(", ")
    );
    assert!(
        total <= 200 + opens,
        "{total} requests in an idle hour while Live, cap 200 + {opens} opens ({})",
        per_method.join(", ")
    );
    assert_eq!(
        live.fake.open_connections(),
        1,
        "exactly one open connection"
    );
    assert_eq!(live.state(), FredSourceState::Live);
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. Perri round 1: where the socket may connect, whose events, shutdown
// ═════════════════════════════════════════════════════════════════════════════

/// The channel is handed `url` by `apps.connections.open`; it must not connect.
async fn refuses_socket_url(url: String) {
    let fake = standard().await;
    fake.set_socket_url(Some(&url));
    let mut live = Live::engine(fake, Opts::default()).await;
    live.start_channel(live::fast_timing());
    assert!(
        until(|| live.fake.opens() >= 1, 8_000).await,
        "the channel never asked Slack for a socket"
    );
    real_ms(200).await;
    assert_eq!(
        live.fake.connections(),
        0,
        "the channel connected to a URL it should have refused"
    );
    assert_ne!(live.state(), FredSourceState::Live);
    // nothing was left half open either
    assert_eq!(live.fake.open_connections(), 0);
}

macro_rules! refused_urls {
    ($($name:ident: $url:expr,)*) => {$(
        #[tokio::test]
        async fn $name() {
            refuses_socket_url($url).await;
        }
    )*};
}

fn port_of(fake: &FakeSlack) -> String {
    fake.socket_addr().rsplit(':').next().unwrap().to_owned()
}

refused_urls! {
    a_host_that_only_ends_in_slack_is_refused: "wss://evilslack.com/link/?ticket=T".to_owned(),
    slack_com_as_the_start_of_another_domain_is_refused: "wss://wss-primary.slack.com.evil.example/link/?ticket=T".to_owned(),
    a_trailing_dot_host_is_refused: "wss://wss-primary.slack.com./link/?ticket=T".to_owned(),
    a_slack_name_in_the_userinfo_of_another_host_is_refused: "wss://wss-primary.slack.com@evil.example/link/?ticket=T".to_owned(),
    userinfo_on_a_slack_host_is_refused: "wss://user:pw@wss-primary.slack.com/link/?ticket=T".to_owned(),
    a_slack_host_on_another_port_is_refused: "wss://wss-primary.slack.com:8443/link/?ticket=T".to_owned(),
    plain_ws_to_a_slack_host_is_refused: "ws://wss-primary.slack.com/link/?ticket=T".to_owned(),
    an_idn_lookalike_of_slack_is_refused: "wss://wss-primary.sl\u{0430}ck.com/link/?ticket=T".to_owned(),
    the_bare_apex_is_refused: "wss://slack.com/link/?ticket=T".to_owned(),
    an_ip_address_is_refused: "wss://34.1.1.1/link/?ticket=T".to_owned(),
    a_non_websocket_scheme_is_refused: "https://wss-primary.slack.com/link/?ticket=T".to_owned(),
    garbage_is_refused: "not a url".to_owned(),
}

#[tokio::test]
async fn a_localhost_name_is_refused_even_in_tests_only_the_loopback_address_is_let_through() {
    let fake = standard().await;
    let url = format!("ws://localhost:{}/link/?ticket=T", port_of(&fake));
    fake.set_socket_url(Some(&url));
    let mut live = Live::engine(fake, Opts::default()).await;
    live.start_channel(live::fast_timing());
    assert!(until(|| live.fake.opens() >= 1, 8_000).await);
    real_ms(200).await;
    assert_eq!(live.fake.connections(), 0);
}

#[tokio::test]
async fn a_userinfo_trick_pointing_at_the_fake_is_refused_and_never_connects() {
    let fake = standard().await;
    let url = format!("ws://127.0.0.1@localhost:{}/link/?ticket=T", port_of(&fake));
    fake.set_socket_url(Some(&url));
    let mut live = Live::engine(fake, Opts::default()).await;
    live.start_channel(live::fast_timing());
    assert!(until(|| live.fake.opens() >= 1, 8_000).await);
    real_ms(200).await;
    assert_eq!(
        live.fake.connections(),
        0,
        "the userinfo trick reached the fake"
    );
    assert_ne!(live.state(), FredSourceState::Live);
}

#[tokio::test]
async fn the_fake_own_loopback_url_is_accepted_in_tests() {
    let live = Live::up(standard().await).await;
    assert_eq!(live.fake.connections(), 1);
}

// ── whose events ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_envelope_for_another_user_or_another_team_or_with_no_authorisation_is_acked_but_not_applied(
) {
    let live = Live::up(standard().await).await;
    let f = &live.fake;
    let infos = f.requests("conversations.info");
    f.deliver_event_for(dm(10, "another user's DM"), "U0SOMEONEELSE", "T0FAKE");
    f.deliver_event_for(dm(11, "another team's DM"), "U0ME", "T0OTHER");
    f.deliver_event_unauthorized(dm(12, "nobody's DM"));
    // an unknown conversation of someone else's: no lookup, no row
    f.deliver_event_for(
        message_event("D9", "im", "U0PEER", "elsewhere", &ts(13)),
        "U0SOMEONEELSE",
        "T0OTHER",
    );
    assert!(
        until(|| f.acked_envelopes() == 4, 3_000).await,
        "only {} of 4 were acked",
        f.acked_envelopes()
    );
    live.advance(10).await;
    assert!(live.rows().is_empty(), "{:?}", live.rows());
    assert_eq!(live.conv("D1").map(|c| c.unread), Some(0));
    assert!(
        live.conv("D9").is_none(),
        "another user's conversation was opened"
    );
    assert_eq!(f.requests("conversations.info"), infos);
    assert_eq!(f.bad_acks(), 0);
    assert_eq!(live.state(), FredSourceState::Live);

    // the signed-in user's own delivery goes through
    f.deliver_event_for(dm(14, "mine"), "U0ME", "T0FAKE");
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
}

// ── the ack ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn every_ack_is_exactly_the_envelope_id_and_nothing_else() {
    let live = Live::up(standard().await).await;
    let f = &live.fake;
    f.deliver_event(dm(10, "hello"));
    f.deliver_event(changed("D1", "im", "U0PEER", "hello again", 10));
    f.deliver_event_authorized(dm(11, "a bot's"), true);
    f.deliver_event_for(dm(12, "someone else's"), "U0SOMEONEELSE", "T0FAKE");
    f.deliver_event(
        json!({"type": "channel_marked", "channel": "D1", "ts": ts(5), "event_ts": ts(13)}),
    );
    assert!(until(|| f.acks() == 5, 3_000).await, "{} acks", f.acks());
    real_ms(200).await;
    assert_eq!(f.acks(), 5);
    assert_eq!(
        f.bad_acks(),
        0,
        "an ack carried something besides the envelope id"
    );
}

// ── duplicates by event id ───────────────────────────────────────────────────

#[tokio::test]
async fn a_retried_event_in_a_new_envelope_is_not_applied_again() {
    let live = Live::up(standard().await).await;
    let f = &live.fake;
    let auth = json!([{"is_bot": false, "user_id": "U0ME", "team_id": "T0FAKE"}]);
    let edit = |event_id: &str, text: &str| {
        json!({"type": "event_callback", "event_id": event_id, "authorizations": auth,
            "event": changed("D1", "im", "U0PEER", text, 10)})
    };
    f.deliver_event(dm(10, "v0"));
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
    f.deliver_payload(edit("Ev-EDIT-1", "v1"));
    f.deliver_payload(edit("Ev-EDIT-2", "v2"));
    assert!(live
        .advance_until(|| live.row_title("slack:D1").as_deref() == Some("v2"), 5)
        .await
        .is_some());

    // Slack retries the first edit under a NEW envelope id: same `event_id`.
    let acks = f.acks();
    f.deliver_payload(edit("Ev-EDIT-1", "v1"));
    assert!(
        until(|| f.acks() > acks, 2_000).await,
        "the retry was not acked"
    );
    live.advance(5).await;
    assert_eq!(
        live.row_title("slack:D1").as_deref(),
        Some("v2"),
        "a retried event was applied again and undid the later edit"
    );
}

// ── the frame size ───────────────────────────────────────────────────────────

#[tokio::test]
async fn an_oversize_frame_closes_the_link_and_the_channel_comes_back() {
    let live = Live::up(standard().await).await;
    let big = format!(
        "{{\"type\":\"events_api\",\"envelope_id\":\"env-big\",\"pad\":\"{}\"}}",
        "x".repeat(2 << 20)
    );
    live.fake.send_text(big);
    assert!(
        live.advance_until(|| live.fake.connections() == 2, 150)
            .await
            .is_some(),
        "the channel did not drop an oversize frame and reconnect"
    );
    assert!(live.fake.open_connections() <= 1);
    assert_eq!(
        live.fake.acked_envelopes(),
        0,
        "the oversize frame was read"
    );
}

// ── shutdown ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_engine_going_away_ends_the_channel_for_good() {
    let live = Live::up(standard().await).await;
    let opens = live.fake.opens();
    live.kill_engine();
    assert!(
        until(|| live.channel_finished(), 3_000).await,
        "the channel task kept running after its engine was gone"
    );
    assert!(
        until(|| live.fake.open_connections() == 0, 3_000).await,
        "the connection stayed open"
    );
    live.advance_by(900, 30).await;
    assert_eq!(live.fake.opens(), opens, "the channel reconnected");
    assert_eq!(live.fake.connections(), 1);
}

/// The engine as production starts it (`SlackSource::spawn`) and the live
/// channel as production starts it (`start_live_with`).
async fn spawned(
    fake: &FakeSlack,
) -> (
    nostromo::data::slack::source::SlackHandle,
    nostromo::data::slack::limiter::Clock,
    nostromo::data::slack::credentials::SlackCredentials,
) {
    use nostromo::data::power_source::PowerSource;
    use nostromo::data::slack::credentials::{MemoryStore, SlackCredentialStore};
    use nostromo::data::slack::source::{SlackConfig, SlackSource};
    let clock = nostromo::data::slack::limiter::Clock::manual();
    let creds = rig::creds();
    let store = MemoryStore::new();
    store.save(&creds).unwrap();
    let mut cfg = SlackConfig::new(clock.clone());
    cfg.power = PowerSource::fixed(false).0;
    let handle = SlackSource::spawn(
        std::sync::Arc::new(store),
        rig::factory(fake.base_url(), clock.clone()),
        cfg,
    );
    (handle, clock, creds)
}

async fn tick_clock(clock: &nostromo::data::slack::limiter::Clock, fake: &FakeSlack, secs: u64) {
    for _ in 0..secs {
        clock.advance(Duration::from_secs(1));
        fake.ping();
        real_ms(8).await;
    }
}

#[tokio::test]
async fn dropping_the_channel_started_by_start_live_stops_it_and_nothing_reconnects() {
    let fake = standard().await;
    let (handle, clock, creds) = spawned(&fake).await;
    let client = (rig::factory(fake.base_url(), clock.clone()))(creds.clone());
    let channel = nostromo::data::slack::socket::start_live_with(
        &handle,
        client,
        &creds,
        None,
        clock.clone(),
        live::fast_timing(),
    )
    .expect("the credentials have an app token");
    for _ in 0..400 {
        if handle.rx.borrow().input.status.state == FredSourceState::Live {
            break;
        }
        tick_clock(&clock, &fake, 1).await;
    }
    assert_eq!(
        handle.rx.borrow().input.status.state,
        FredSourceState::Live,
        "start_live never went Live"
    );
    assert_eq!(fake.connections(), 1);
    let opens = fake.opens();

    drop(channel);
    assert!(
        until(|| fake.open_connections() == 0, 3_000).await,
        "the connection stayed open after the channel was dropped"
    );
    tick_clock(&clock, &fake, 300).await;
    assert_eq!(fake.opens(), opens, "the dropped channel opened a socket");
    assert_eq!(fake.connections(), 1, "the dropped channel reconnected");
    drop(handle);
}

#[tokio::test]
async fn dropping_the_source_handle_ends_the_channel_started_by_start_live() {
    let fake = standard().await;
    let (handle, clock, creds) = spawned(&fake).await;
    let client = (rig::factory(fake.base_url(), clock.clone()))(creds.clone());
    let _channel = nostromo::data::slack::socket::start_live_with(
        &handle,
        client,
        &creds,
        None,
        clock.clone(),
        live::fast_timing(),
    )
    .unwrap();
    for _ in 0..400 {
        if handle.rx.borrow().input.status.state == FredSourceState::Live {
            break;
        }
        tick_clock(&clock, &fake, 1).await;
    }
    assert_eq!(fake.connections(), 1);
    let opens = fake.opens();

    drop(handle);
    assert!(
        until(|| fake.open_connections() == 0, 3_000).await,
        "the connection outlived its source"
    );
    tick_clock(&clock, &fake, 300).await;
    assert_eq!(fake.opens(), opens);
    assert_eq!(fake.connections(), 1);
}

// ── a flapping socket ────────────────────────────────────────────────────────

#[tokio::test]
async fn a_socket_that_says_hello_and_drops_does_not_buy_a_reconcile_per_connection() {
    let live = Live::up(standard().await).await;
    let passes_before = live.fake.requests("users.conversations");
    let t0 = live.clock.now_ms();
    let flaps = 6;
    for n in 0..flaps {
        live.fake.drop_connection();
        let back = live
            .advance_until_by(|| live.fake.connections() == n + 2, 400, 5)
            .await;
        assert!(back.is_some(), "flap {n}: no new connection");
    }
    let passes = live.fake.requests("users.conversations") - passes_before;
    let elapsed_ms = live.clock.now_ms() - t0;
    // One pass per two minutes at the most, plus the one that may be running.
    let bound = (elapsed_ms / 120_000) as usize + 1;
    assert!(
        passes <= bound,
        "{passes} reconcile passes in {} s of flapping (bound {bound})",
        elapsed_ms / 1000
    );
}

/// A socket that says hello and drops at once, every time. A connection that
/// did not stay up long enough to be called healthy (30 s) is a failure, so the
/// backoff keeps climbing: 4, 8, 16, 32 s, then one try per five minutes. It
/// does not start over at 2 s with every hello (which is one connection, one
/// reconcile request and one `apps.connections.open` a minute, forever).
///
/// What bounds it. Twenty simulated minutes after the first drop. `Live::up`
/// made open 1; the drop (up for no simulated time) is failure 1. Opens are also
/// held to one a minute by the channel's own Tier-1 limiter, which moves the
/// manual clock forward to the next free minute. Counting from the drop at
/// clock D:
///
/// | open | when | what follows |
/// |---|---|---|
/// | 2 | D + 60 (4 s wait, then the limiter) | failure 2, waits 8 s |
/// | 3 | D + 120 | failure 3, waits 16 s |
/// | 4 | D + 180 | failure 4, waits 32 s |
/// | 5 | D + 240 | failure 5, waits 300 s |
/// | 6 | D + 540 | failure 6, waits 300 s |
/// | 7 | D + 840 | |
/// | 8 | D + 1140 | |
///
/// The first four opens are waited for by the limiter, which jumps the clock
/// (180 s of the 240 in all); the rest is the test's own ticks. The 20 minutes
/// of ticks therefore end at about D + 1380, and the ninth open (D + 1440) is
/// out of reach. One open, one connection and one
/// hello (one `GoLive`) per open: at most 8, and a spare one for an off-by-one
/// in where the first failure is counted. Before this rule (the count restarted
/// at every hello, so the wait was always 2 s) every open then waits for the limiter,
/// which moves the clock a whole minute on its own: the 20 minutes of ticks buy
/// hundreds of opens (240 measured on the engine as of #780, one per tick).
#[tokio::test]
async fn a_socket_that_greets_and_drops_at_once_escalates_to_the_slow_retry() {
    let live = Live::up(standard().await).await;
    live.fake.drop_after_hello(true);
    live.fake.drop_connection();

    // When (on the manual clock) each new open was first seen.
    let mut seen = vec![live.clock.now_ms()];
    let mut last = live.fake.opens();
    for _ in 0..(20 * 60 / 5) {
        live.tick(5).await;
        let now = live.fake.opens();
        for _ in last..now {
            seen.push(live.clock.now_ms());
        }
        last = now;
    }
    real_ms(100).await;
    let opens = live.fake.opens();
    let connections = live.fake.connections();
    assert!(
        opens <= 9,
        "{opens} opens in 20 simulated minutes of a socket that drops after every hello (at most 8 expected: the backoff 4/8/16/32 s then one try per 5 minutes, one open a minute at the most)"
    );
    assert!(
        connections <= 9,
        "{connections} connections (hellos) in 20 simulated minutes of a flapping socket"
    );
    assert!(
        opens >= 5,
        "only {opens} opens: the channel gave up instead of retrying slowly"
    );
    let widest = seen.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0);
    assert!(
        widest >= 290_000,
        "the longest gap between two opens was {} s: the slow retry (about 300 s) was never reached ({} opens)",
        widest / 1000,
        seen.len()
    );
}

/// A connection that says `hello` and then goes silent is given up only after
/// the read deadline (60 s), which is longer than `stable_after` (30 s). It was
/// never seen alive after its `hello`, so it is a failure: the next try waits
/// the second backoff step (4 s), not the first (2 s). Uptime is measured to the
/// last frame read, not to when the silence was noticed.
#[tokio::test]
async fn a_connection_silent_since_its_hello_counts_as_a_failure_when_it_is_given_up() {
    let live = Live::up(standard().await).await;
    let base = live.fake.opens();
    live.fake.silent_drop();
    let off = live
        .advance_until(|| live.state() == FredSourceState::LiveOff, 90)
        .await;
    assert!(
        off.is_some(),
        "a silent connection was not given up within 90 s (state {:?})",
        live.state()
    );
    // The wait began at most one tick before LiveOff was seen. With the first
    // step (2 s) the next open would come within these two ticks.
    live.advance(2).await;
    real_ms(60).await;
    assert_eq!(
        live.fake.opens(),
        base,
        "reconnected within 2 s of giving up a connection that was silent since its hello: it was taken for a healthy one"
    );
    assert!(
        live.advance_until(|| live.fake.opens() == base + 1, 6)
            .await
            .is_some(),
        "no reconnect within the second backoff step (opens {}, base {base})",
        live.fake.opens()
    );
}

/// The healthy case, as it is today: a connection that stayed up past
/// `stable_after` (30 s) and then dropped is not a failure, so the first
/// backoff step (2 s, no jitter in the rig) applies.
#[tokio::test]
async fn a_connection_up_past_stable_after_then_dropped_retries_after_the_first_backoff_step() {
    let live = Live::up(standard().await).await;
    // Well past 30 s of uptime, and past the one-open-a-minute limit so the
    // limiter does not move the clock for the next open.
    live.advance(61).await;
    assert_eq!(live.state(), FredSourceState::Live);
    let base = live.fake.opens();

    live.fake.drop_connection();
    // The channel tells the engine `LiveOff` just before it works out its wait:
    // once the view says so, the wait started at this clock reading.
    assert!(
        until(|| live.state() == FredSourceState::LiveOff, 3_000).await,
        "the drop was never seen (state {:?})",
        live.state()
    );
    assert_eq!(
        live.fake.opens(),
        base,
        "reconnected before any time passed"
    );

    live.advance(1).await;
    real_ms(60).await;
    assert_eq!(
        live.fake.opens(),
        base,
        "reconnected after 1 s: the first backoff step is 2 s"
    );

    live.advance(1).await;
    assert!(
        until(|| live.fake.opens() == base + 1, 3_000).await,
        "no reconnect 2 s after a healthy connection dropped (opens {}, base {base})",
        live.fake.opens()
    );
}

// ── a handover keeps reading and acking the old connection ───────────────────

#[tokio::test]
async fn during_a_handover_the_old_connection_is_still_read_and_acked() {
    let live = Live::up(standard().await).await;
    live.advance(61).await;
    // The new connection never says hello: the handover stays open.
    live.fake.withhold_hello(true);
    live.fake.disconnect("warning");
    assert!(until(|| live.fake.connections() == 2, 3_000).await);
    let acked = live.fake.acked_envelopes();
    live.fake.deliver_event(dm(10, "mid-handover"));
    assert!(
        until(|| live.fake.acked_envelopes() > acked, 2_000).await,
        "an envelope on the old connection was not acked during the handover"
    );
    assert!(live
        .advance_until(|| live.has_row("slack:D1"), 5)
        .await
        .is_some());
}

#[tokio::test]
async fn a_sign_out_during_a_handover_closes_everything_and_nothing_reopens() {
    let live = Live::up(standard().await).await;
    live.advance(61).await;
    live.fake.withhold_hello(true);
    live.fake.disconnect("refresh_requested");
    assert!(until(|| live.fake.connections() == 2, 3_000).await);
    live.fake.revoke();
    let out = live
        .advance_until_by(|| live.state() == FredSourceState::SignedOut, 150, 5)
        .await;
    assert!(out.is_some(), "never signed out, state {:?}", live.state());
    assert!(
        until(|| live.fake.open_connections() == 0, 3_000).await,
        "a connection stayed open after the sign-out during the handover"
    );
    live.advance_by(300, 30).await;
    assert_eq!(live.fake.open_connections(), 0);
    assert_eq!(live.fake.connections(), 2);
}

// ── a flood ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_flood_of_events_for_unknown_conversations_then_an_hour_stays_inside_the_request_budget()
{
    let fake = FakeSlack::start().await;
    seed_idle(&fake);
    let mut live = Live::engine(fake, Opts::default()).await;
    live.advance_by(70, 10).await;
    live.start_channel(live::fast_timing());
    assert!(until(|| live.state() == FredSourceState::Live, 8_000).await);

    let before = rig::counts(&live.fake);
    for i in 0..2_000u64 {
        live.fake.deliver_event(message_event(
            &format!("D9{i:04}"),
            "im",
            "U0PEER",
            "flood",
            &ts_at(BASE + i),
        ));
        if i % 200 == 199 {
            real_ms(20).await;
        }
    }
    live.advance_by(3_600, 10).await;
    real_ms(300).await;
    let after = rig::counts(&live.fake);
    let total: usize = (0..after.len()).map(|i| after[i] - before[i]).sum();
    let opens = live.fake.requests("apps.connections.open") - before[11];
    // S1b's reconcile row, busy, on power: 800 requests an hour.
    let per_method: Vec<String> = rig::METHODS
        .iter()
        .enumerate()
        .filter(|(i, _)| after[*i] > before[*i])
        .map(|(i, m)| format!("{m}={}", after[i] - before[i]))
        .collect();
    assert!(
        total <= 800 + opens,
        "{total} requests in an hour after a flood (cap 800 + {opens} opens): {}",
        per_method.join(", ")
    );
    assert_eq!(live.fake.open_connections(), 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// Envelope translation (no I/O)
// ═════════════════════════════════════════════════════════════════════════════

fn payload(event: Value) -> Value {
    json!({"authorizations": [{"is_bot": false}], "event": event})
}

#[test]
fn a_message_in_a_known_conversation_is_one_message_event() {
    let p = payload(message_event("C1", "channel", "U0PEER", "hi", &ts(10)));
    let out = translate(&p, |c| c == "C1");
    assert!(
        matches!(out.as_slice(),
            [SlackEvent::Message { conversation, message }]
                if conversation == "C1" && message.ts == t(10) && message.text == "hi"
                    && message.user == "U0PEER"),
        "{out:?}"
    );
}

#[test]
fn a_message_in_an_unknown_conversation_opens_it_with_the_kind_the_event_names_first() {
    for (channel, channel_type, kind) in [
        ("D9", "im", ModelKind::Im),
        ("G9", "mpim", ModelKind::Mpim),
        ("G8", "group", ModelKind::Private),
        ("C9", "channel", ModelKind::Public),
    ] {
        let p = payload(message_event(
            channel,
            channel_type,
            "U0PEER",
            "hi",
            &ts(10),
        ));
        let out = translate(&p, |_| false);
        assert!(
            matches!(out.as_slice(),
                [SlackEvent::Opened { conversation, kind: k }, SlackEvent::Message { .. }]
                    if conversation == channel && *k == kind),
            "{channel_type}: {out:?}"
        );
    }
}

#[test]
fn a_thread_reply_keeps_its_thread() {
    let mut e = message_event("C4", "channel", "U0OTHER", "a reply", &ts(13));
    e["thread_ts"] = json!(ts(2));
    let out = translate(&payload(e), |_| true);
    assert!(
        matches!(out.as_slice(),
            [SlackEvent::Message { message, .. }] if message.thread_ts == Some(t(2))),
        "{out:?}"
    );
}

#[test]
fn an_edit_and_a_delete_translate_to_their_own_events() {
    let out = translate(&payload(changed("D1", "im", "U0PEER", "new", 10)), |_| true);
    assert!(
        matches!(out.as_slice(),
            [SlackEvent::MessageChanged { conversation, message }]
                if conversation == "D1" && message.ts == t(10) && message.text == "new"
                    && message.edited),
        "{out:?}"
    );
    let out = translate(&payload(deleted("D1", "im", 10)), |_| true);
    assert!(
        matches!(out.as_slice(),
            [SlackEvent::MessageDeleted { conversation, ts }] if conversation == "D1" && *ts == t(10)),
        "{out:?}"
    );
}

#[test]
fn a_thread_broadcast_a_file_share_and_a_me_message_are_messages() {
    for subtype in ["thread_broadcast", "file_share", "me_message"] {
        let mut e = message_event("C1", "channel", "U0PEER", "x", &ts(10));
        e["subtype"] = json!(subtype);
        let out = translate(&payload(e), |_| true);
        assert!(
            matches!(out.as_slice(), [SlackEvent::Message { .. }]),
            "{subtype}: {out:?}"
        );
    }
}

#[test]
fn bot_authorised_other_types_unsupported_subtypes_and_malformed_events_translate_to_nothing() {
    let known = |_: &str| true;
    // someone else's authorisation
    let bot = json!({"authorizations": [{"is_bot": true}],
        "event": message_event("D1", "im", "U0PEER", "hi", &ts(10))});
    assert!(translate(&bot, known).is_empty());
    // another event type
    let marked = payload(json!({"type": "channel_marked", "channel": "D1", "ts": ts(5)}));
    assert!(translate(&marked, known).is_empty());
    // subtypes S1 has no use for
    for subtype in [
        "channel_join",
        "channel_leave",
        "channel_topic",
        "bot_message",
        "pinned_item",
    ] {
        let mut e = message_event("C1", "channel", "U0PEER", "x", &ts(10));
        e["subtype"] = json!(subtype);
        assert!(translate(&payload(e), known).is_empty(), "{subtype}");
    }
    // malformed: no channel, no ts, a ts that is not one, a delete without a ts
    let mut no_channel = message_event("C1", "channel", "U0PEER", "x", &ts(10));
    no_channel.as_object_mut().unwrap().remove("channel");
    assert!(translate(&payload(no_channel), known).is_empty());
    let mut no_ts = message_event("C1", "channel", "U0PEER", "x", &ts(10));
    no_ts.as_object_mut().unwrap().remove("ts");
    assert!(translate(&payload(no_ts), known).is_empty());
    let bad_ts = message_event("C1", "channel", "U0PEER", "x", "not-a-ts");
    assert!(translate(&payload(bad_ts), known).is_empty());
    let mut del = deleted("D1", "im", 10);
    del.as_object_mut().unwrap().remove("deleted_ts");
    assert!(translate(&payload(del), known).is_empty());
    assert!(translate(&json!({}), known).is_empty());
}
