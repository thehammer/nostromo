//! Fred's Slack source against the fake Slack: what becomes a Needs-you row,
//! the unread rules, Mark read, sign-out and keychain states, the request
//! budget, rate limits, a stalled call, wake, the local state file, the
//! internal fact stream and the Needs-you ordering.
//!
//! Determinism. The engine is driven one `step()` at a time on a manual clock
//! (`Clock::manual()`, UTC base 2030-01-01) shared with the client, so no test
//! sleeps or reads the wall clock and an hour of polling takes milliseconds of
//! CPU. Message timestamps are planted near the clock because the hot set
//! counts "the last 24 hours / 7 days" from it. There is no `tokio::time::pause`
//! here (it would fire the client's request timeout against the HTTP fake). The
//! one test on real time (the stalled call) uses tiny timings and a spawned
//! source. Nothing touches `~/.nostromo`, `~/.mother` or the real Slack.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use chrono::Duration as ChronoDuration;
use nostromo::data::fred_calendar::{CalendarEvent, CalendarSnapshot};
use nostromo::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
use nostromo::data::fred_needs_you::{
    needs_you_with_slack, FredSourceKind, FredSourceState, Freshness, NeedsYouKind, SourceInputs,
    WakeFlags,
};
use nostromo::data::power_source::PowerSource;
use nostromo::data::slack::credentials::{
    MemoryStore, SlackCredentialStore, SlackCredentials, StoreError,
};
use nostromo::data::slack::facts::{FactKind, FACT_CAPACITY};
use nostromo::data::slack::limiter::Clock;
use nostromo::data::slack::local_state::LocalState;
use nostromo::data::slack::source::{
    MarkError, RefreshReason, SignedOutReason, SlackCommand, SlackConfig, SlackEvent, SlackMode,
    SlackSource, SlackView,
};
use nostromo::data::work::model::SourceState;
use tokio::sync::{broadcast, watch};

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_source_rig.rs"]
mod rig;

use fake_slack::{conversation, ConvKind, FakeMessage, FakeSlack, FakeUserGroup};
use rig::{
    counts, creds, factory, model_msg, msg, seed, seed_read, t, total_requests, ts, ts_at, Opts,
    Rig, BASE, DAY,
};

// ── the workspace most tests start from ─────────────────────────────────────

/// A DM, three channels (public, public, private) and a thread he is in, all
/// read, plus a usergroup he belongs to. `C4` is unread from the start (its
/// first history call must carry the thread parent).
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

/// A DM and a channel, each with one unread item that needs him.
async fn unread_pair() -> FakeSlack {
    let fake = FakeSlack::start().await;
    seed(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![msg(1, "U0PEER", "read"), msg(2, "U0PEER", "please look")],
        &ts(1),
    );
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![
            msg(1, "U0PEER", "read"),
            msg(2, "U0PEER", "hey <@U0ME> ping"),
        ],
        &ts(1),
    );
    fake
}

fn rows_of(pairs: &[(String, NeedsYouKind)]) -> Vec<(String, NeedsYouKind)> {
    let mut v = pairs.to_vec();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn id(conv: &str, n: u64) -> String {
    format!("slack:{conv}:{}", ts(n))
}

fn thread_id(conv: &str, parent: u64) -> String {
    format!("slack:{conv}:{}:thread", ts(parent))
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. The polling half of "what needs me"
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_new_dm_a_mention_a_group_mention_and_a_reply_in_my_thread_become_rows_and_noise_does_not(
) {
    let mut rig = Rig::new(standard().await).await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    assert!(
        rig.rows().is_empty(),
        "old history must not flood: {:?}",
        rig.rows()
    );

    let f = &rig.fake;
    f.deliver("D1", msg(10, "U0PEER", "hello dm"));
    f.deliver("C1", msg(11, "U0PEER", "hey <@U0ME> ping"));
    f.deliver("C2", msg(12, "U0PEER", "<!subteam^S0GRP|@oncall> look"));
    f.deliver("C4", msg(13, "U0OTHER", "a later reply").reply_to(&ts(2)));
    // none of these may become a row
    f.deliver("C3", msg(14, "U0PEER", "<!here> anyone around"));
    f.deliver("C3", msg(15, "U0PEER", "just chatter"));
    f.deliver("C3", msg(16, "U0ME", "my own <@U0ME> note"));
    rig.minute().await;

    let expected = rows_of(&[
        (id("C1", 11), NeedsYouKind::SlackMention),
        (id("C2", 12), NeedsYouKind::SlackMention),
        (thread_id("C4", 2), NeedsYouKind::SlackThread),
        ("slack:D1".to_string(), NeedsYouKind::SlackDm),
    ]);
    assert_eq!(rig.rows(), expected);
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. Unread and mention counts, with and without Slack's channel `last_read`
// ═════════════════════════════════════════════════════════════════════════════

/// `C1` holds: 1 old, 2 a mention (read when `last_read` is exposed), 3 a
/// mention, 4 his own, 5 an `@here`, 6 plain, 7 a hidden thread reply. `D1`
/// has two messages after its read mark.
async fn counting_workspace(expose_last_read: bool) -> Rig {
    let fake = FakeSlack::start().await;
    fake.with(|w| w.channels_expose_last_read = expose_last_read);
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![
            msg(1, "U0PEER", "old"),
            msg(2, "U0PEER", "<@U0ME> mentioned early"),
            msg(3, "U0PEER", "<@U0ME> mention three"),
            msg(4, "U0ME", "my own message"),
            msg(5, "U0PEER", "<!here> broadcast"),
            msg(6, "U0PEER", "plain six"),
            msg(7, "U0PEER", "hidden thread reply").reply_to(&ts(1)),
        ],
        &ts(2),
    );
    seed(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![
            msg(1, "U0PEER", "read"),
            msg(2, "U0PEER", "unread a"),
            msg(3, "U0PEER", "unread b"),
        ],
        &ts(1),
    );
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    rig
}

async fn deliver_more(rig: &mut Rig) {
    let f = &rig.fake;
    f.deliver("C1", msg(10, "U0PEER", "<@U0ME> a new mention"));
    f.deliver("C1", msg(11, "U0PEER", "new plain"));
    f.deliver("C1", msg(12, "U0ME", "my own again"));
    f.deliver("D1", msg(20, "U0PEER", "unread c"));
    rig.minute().await;
}

#[tokio::test]
async fn unread_and_mention_counts_follow_the_rules_when_slack_exposes_channel_last_read() {
    let mut rig = counting_workspace(true).await;
    let c1 = rig.conv("C1");
    // after Slack's last_read (msg 2): 3, 5, 6 count; his own (4), a hidden thread reply
    // (7) do not; only 3 mentions him (`@here` never does).
    assert_eq!((c1.unread, c1.mentions), (3, 1));
    assert_eq!(rig.conv("D1").unread, 2, "a DM uses Slack's own count");

    deliver_more(&mut rig).await;
    let c1 = rig.conv("C1");
    assert_eq!((c1.unread, c1.mentions), (5, 2));
    assert_eq!(rig.conv("D1").unread, 3);
}

#[tokio::test]
async fn without_slacks_channel_last_read_history_does_not_flood_and_only_new_messages_count() {
    let mut rig = counting_workspace(false).await;
    let c1 = rig.conv("C1");
    assert_eq!(
        (c1.unread, c1.mentions),
        (0, 0),
        "a channel Slack gives no cursor for starts read at first sight"
    );
    assert_eq!(
        rig.conv("D1").unread,
        2,
        "a DM still uses Slack's own count"
    );
    assert!(
        rig.rows().iter().all(|(id, _)| id.starts_with("slack:D1")),
        "no channel row from old history: {:?}",
        rig.rows()
    );

    deliver_more(&mut rig).await;
    let c1 = rig.conv("C1");
    assert_eq!(
        (c1.unread, c1.mentions),
        (2, 1),
        "only messages after first sight"
    );
    assert_eq!(rig.conv("D1").unread, 3);
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. Mark read
// ═════════════════════════════════════════════════════════════════════════════

async fn mark_a_channel(expose_last_read: bool) {
    let fake = FakeSlack::start().await;
    fake.with(|w| w.channels_expose_last_read = expose_last_read);
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![msg(1, "U0PEER", "read"), msg(2, "U0PEER", "x")],
        &ts(1),
    );
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    // Something new after first sight, so there is a row whichever cursor is used.
    rig.fake.deliver("C1", msg(3, "U0PEER", "<@U0ME> first"));
    rig.fake.deliver("C1", msg(4, "U0PEER", "second"));
    rig.minute().await;
    assert_eq!(rig.rows(), vec![(id("C1", 3), NeedsYouKind::SlackMention)]);
    assert!(rig.view().mark_read_available);

    rig.src
        .mark_read("C1", None, t(4))
        .await
        .expect("marking read with write scopes works");
    assert_eq!(rig.fake.marks(), vec![("C1".to_string(), ts(4))]);
    assert!(rig.rows().is_empty(), "the row leaves: {:?}", rig.rows());
    assert_eq!(rig.conv("C1").unread, 0);

    // It stays read across polls.
    rig.minute().await;
    assert!(rig.rows().is_empty());
}

#[tokio::test]
async fn marking_a_channel_read_tells_slack_the_newest_shown_message_and_the_row_leaves() {
    mark_a_channel(true).await;
}

#[tokio::test]
async fn marking_a_channel_read_works_the_same_when_slack_gives_no_channel_last_read() {
    mark_a_channel(false).await;
}

#[tokio::test]
async fn opening_a_conversation_never_marks_it_read() {
    let mut rig = Rig::new(unread_pair().await).await;
    rig.settle().await;
    let before = rig.rows();
    assert_eq!(before.len(), 2);

    let shown = rig.messages("C1", None, None, 20).await;
    assert!(!shown.is_empty());
    let shown = rig.messages("D1", None, None, 20).await;
    assert!(!shown.is_empty());
    rig.minute().await;

    assert_eq!(rig.fake.requests("conversations.mark"), 0);
    assert_eq!(rig.rows(), before, "opening does not clear a row");
}

#[tokio::test]
async fn marking_a_thread_read_is_local_only_and_hides_just_what_was_read() {
    let mut rig = Rig::new(standard().await).await;
    rig.settle().await;
    rig.fake
        .deliver("C4", msg(10, "U0OTHER", "first reply").reply_to(&ts(2)));
    rig.minute().await;
    assert_eq!(
        rig.rows(),
        vec![(thread_id("C4", 2), NeedsYouKind::SlackThread)]
    );

    rig.src
        .mark_read("C4", Some(t(2)), t(10))
        .await
        .expect("a thread can always be marked locally");
    assert_eq!(
        rig.fake.requests("conversations.mark"),
        0,
        "Slack's thread state is never touched"
    );
    assert!(rig.rows().is_empty(), "{:?}", rig.rows());

    // A later reply is news again.
    rig.fake
        .deliver("C4", msg(20, "U0OTHER", "second reply").reply_to(&ts(2)));
    rig.minute().await;
    assert_eq!(
        rig.rows(),
        vec![(thread_id("C4", 2), NeedsYouKind::SlackThread)]
    );
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
}

#[tokio::test]
async fn marking_read_beyond_the_newest_message_held_is_refused_and_calls_nothing() {
    let mut rig = Rig::new(unread_pair().await).await;
    rig.settle().await;
    let before = total_requests(&rig.fake);

    let r = rig.src.mark_read("C1", None, t(9_999)).await;
    assert_eq!(r, Err(MarkError::BeyondNewest));
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
    assert_eq!(total_requests(&rig.fake), before, "nothing reached Slack");
    assert_eq!(rig.rows().len(), 2, "nothing was marked locally either");
}

// ── 3b. a read-only app ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_read_only_app_never_asks_slack_to_mark_but_keeps_a_local_mark() {
    let fake = unread_pair().await;
    fake.with(|w| w.scopes.retain(|s| !s.ends_with(":write")));
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    assert!(!rig.view().mark_read_available);
    assert_eq!(
        rig.state(),
        FredSourceState::Checked,
        "read-only is accepted"
    );
    assert_eq!(rig.rows().len(), 2);

    let r = rig.src.mark_read("C1", None, t(2)).await;
    assert_eq!(r, Err(MarkError::Unavailable));
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
    assert_eq!(
        rig.rows(),
        vec![("slack:D1".to_string(), NeedsYouKind::SlackDm)],
        "the local mark takes the channel row away"
    );

    // Still read after Slack is asked again (Slack's own cursor never moved).
    rig.minute().await;
    assert_eq!(rig.rows().len(), 1);
    assert_eq!(rig.fake.last_read("C1"), ts(1));

    // A message newer than the local mark is unread (after max(Slack, local)).
    rig.fake.deliver("C1", msg(5, "U0PEER", "<@U0ME> again"));
    rig.minute().await;
    assert_eq!(
        rig.rows(),
        rows_of(&[
            (id("C1", 5), NeedsYouKind::SlackMention),
            ("slack:D1".to_string(), NeedsYouKind::SlackDm)
        ])
    );
    assert_eq!(rig.conv("C1").unread, 1);
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. Read somewhere else
// ═════════════════════════════════════════════════════════════════════════════

async fn rows_leave_after_reading_elsewhere(battery: bool, bound_secs: u64) {
    let mut rig = Rig::with(
        unread_pair().await,
        Opts {
            battery,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert_eq!(rig.rows().len(), 2);

    rig.fake.mark_read_elsewhere("D1", &ts(2));
    rig.fake.mark_read_elsewhere("C1", &ts(2));
    rig.run_for(bound_secs, 5).await;

    assert!(
        rig.rows().is_empty(),
        "still listed after {bound_secs} s: {:?}",
        rig.rows()
    );
    assert_eq!(rig.conv("C1").unread, 0);
    assert_eq!(rig.conv("D1").unread, 0);
}

#[tokio::test]
async fn reading_elsewhere_clears_the_rows_within_a_minute_on_power() {
    rows_leave_after_reading_elsewhere(false, 60).await;
}

#[tokio::test]
async fn reading_elsewhere_clears_the_rows_within_two_minutes_on_battery() {
    rows_leave_after_reading_elsewhere(true, 120).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. Sign-in ended, keychain states
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_revoked_sign_in_signs_the_source_out_within_a_minute_and_it_stops_calling_slack() {
    let mut rig = Rig::new(unread_pair().await).await;
    rig.settle().await;
    assert_eq!(rig.rows().len(), 2);

    rig.fake.revoke();
    rig.run_for(60, 5).await;

    let v = rig.view();
    assert_eq!(v.input.status.state, FredSourceState::SignedOut);
    assert_eq!(v.reason, Some(SignedOutReason::SignInEnded));
    assert_eq!(v.reason.map(|r| r.as_str()), Some("sign_in_ended"));
    assert!(v.input.rows.is_empty(), "no stale rows survive a sign-out");
    assert!(
        v.conversations.is_empty(),
        "no conversation content survives either"
    );
    assert!(rig.messages("C1", None, None, 20).await.is_empty());

    // Nothing more is asked of Slack, even when asked to retry, until the sign-in changes.
    let frozen = total_requests(&rig.fake);
    rig.src
        .handle(SlackCommand::Refresh(RefreshReason::Retry))
        .await;
    rig.run_for(600, 10).await;
    assert_eq!(
        total_requests(&rig.fake),
        frozen,
        "the source kept calling Slack"
    );
    assert_eq!(rig.state(), FredSourceState::SignedOut);

    // A new stored sign-in brings it back.
    rig.fake.restore();
    rig.store.save(&creds()).unwrap();
    rig.src.handle(SlackCommand::CredentialsChanged).await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    assert_eq!(rig.view().reason, None);
    assert_eq!(rig.rows().len(), 2);
}

/// A store whose answer a test can change.
struct ScriptedStore(Mutex<Result<Option<SlackCredentials>, StoreError>>);

impl ScriptedStore {
    fn new(answer: Result<Option<SlackCredentials>, StoreError>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(answer)))
    }
    fn answer(&self, answer: Result<Option<SlackCredentials>, StoreError>) {
        *self.0.lock().unwrap() = answer;
    }
}

impl SlackCredentialStore for ScriptedStore {
    fn load(&self) -> Result<Option<SlackCredentials>, StoreError> {
        self.0.lock().unwrap().clone()
    }
    fn save(&self, _: &SlackCredentials) -> Result<(), StoreError> {
        Ok(())
    }
    fn delete(&self) -> Result<(), StoreError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_keychain_that_denies_access_signs_the_source_out_and_retry_reads_it_again() {
    let store = ScriptedStore::new(Err(StoreError::Denied));
    let mut rig = Rig::with(
        unread_pair().await,
        Opts {
            store: Some(store.clone()),
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    let v = rig.view();
    assert_eq!(v.input.status.state, FredSourceState::SignedOut);
    assert_eq!(v.reason, Some(SignedOutReason::KeychainDenied));
    assert_eq!(v.reason.map(|r| r.as_str()), Some("keychain_denied"));
    assert!(v.input.rows.is_empty());
    assert_eq!(total_requests(&rig.fake), 0, "no token, no calls");

    // The person allows it; Try again reads the Keychain again.
    store.answer(Ok(Some(creds())));
    rig.src
        .handle(SlackCommand::Refresh(RefreshReason::Retry))
        .await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    assert_eq!(rig.view().reason, None);
    assert_eq!(rig.rows().len(), 2);
}

#[tokio::test]
async fn an_empty_store_is_not_set_up_and_retry_picks_up_a_sign_in_saved_later() {
    let store = ScriptedStore::new(Ok(None));
    let mut rig = Rig::with(
        unread_pair().await,
        Opts {
            store: Some(store.clone()),
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    let v = rig.view();
    assert_eq!(v.input.status.state, FredSourceState::NotSetUp);
    assert_eq!(v.reason, None, "not set up is not a sign-out");
    assert!(v.input.rows.is_empty());
    assert_eq!(total_requests(&rig.fake), 0);

    store.answer(Ok(Some(creds())));
    rig.src
        .handle(SlackCommand::Refresh(RefreshReason::Retry))
        .await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    assert_eq!(rig.rows().len(), 2);
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. The request budget
// ═════════════════════════════════════════════════════════════════════════════

/// 5 DMs and 40 channels, nothing unread, nothing arriving.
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

/// 30 recently active DMs (the whole hot set), 10 of them with an unread
/// message that stays unread, plus 15 quiet channels.
fn seed_busy(fake: &FakeSlack) {
    for i in 1..=30u64 {
        let m = FakeMessage::new(&ts_at(BASE - 3_600 + i), "U0PEER", "hi");
        let id = format!("D{i:02}");
        if i <= 10 {
            seed(fake, &id, ConvKind::Im, "", vec![m], "0");
        } else {
            seed_read(fake, &id, ConvKind::Im, "", vec![m]);
        }
    }
    for i in 1..=15u64 {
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

/// One simulated hour after catch-up, in 5 s steps.
async fn an_hour(seed_fn: impl Fn(&FakeSlack), battery: bool, reconcile: bool) -> rig::Meter {
    let fake = FakeSlack::start().await;
    seed_fn(&fake);
    let mut rig = Rig::with(
        fake,
        Opts {
            battery,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    if reconcile {
        rig.src
            .handle(SlackCommand::SetMode(SlackMode::Reconcile))
            .await;
        assert_eq!(rig.state(), FredSourceState::Live);
    }
    let m = rig.meter(3_600, 5).await;
    eprintln!(
        "[budget] battery={battery} reconcile={reconcile}: {}",
        m.describe()
    );
    assert!(
        m.worst_per_minute <= 45,
        "{} sent {} requests in one simulated minute (Slack's Tier-3 floor is 45)",
        m.worst_method,
        m.worst_per_minute
    );
    m
}

fn within(m: &rig::Meter, cap: usize, what: &str) {
    assert!(
        m.total <= cap,
        "{what}: {} requests in an hour, cap {cap}. {}",
        m.total,
        m.describe()
    );
}

#[tokio::test]
async fn polling_on_power_an_idle_workspace_stays_within_1100_requests_an_hour() {
    within(
        &an_hour(seed_idle, false, false).await,
        1_100,
        "polling/power/idle",
    );
}

#[tokio::test]
async fn polling_on_power_a_busy_workspace_stays_within_3000_requests_an_hour() {
    within(
        &an_hour(seed_busy, false, false).await,
        3_000,
        "polling/power/busy",
    );
}

#[tokio::test]
async fn polling_on_battery_an_idle_workspace_stays_within_550_requests_an_hour() {
    within(
        &an_hour(seed_idle, true, false).await,
        550,
        "polling/battery/idle",
    );
}

#[tokio::test]
async fn polling_on_battery_a_busy_workspace_stays_within_1500_requests_an_hour() {
    within(
        &an_hour(seed_busy, true, false).await,
        1_500,
        "polling/battery/busy",
    );
}

#[tokio::test]
async fn reconcile_on_power_an_idle_workspace_stays_within_200_requests_an_hour() {
    within(
        &an_hour(seed_idle, false, true).await,
        200,
        "reconcile/power/idle",
    );
}

#[tokio::test]
async fn reconcile_on_power_a_busy_workspace_stays_within_800_requests_an_hour() {
    within(
        &an_hour(seed_busy, false, true).await,
        800,
        "reconcile/power/busy",
    );
}

#[tokio::test]
async fn catching_up_on_a_hundred_conversations_costs_at_most_two_requests_each_within_five_minutes(
) {
    let fake = FakeSlack::start().await;
    for i in 1..=20u64 {
        seed_read(
            &fake,
            &format!("D{i:03}"),
            ConvKind::Im,
            "",
            vec![FakeMessage::new(&ts_at(BASE - 3_600 + i), "U0PEER", "hi")],
        );
    }
    for i in 1..=80u64 {
        seed_read(
            &fake,
            &format!("C{i:03}"),
            ConvKind::Public,
            &format!("chan-{i}"),
            vec![FakeMessage::new(
                &ts_at(BASE - 3 * DAY + i),
                "U0PEER",
                "old",
            )],
        );
    }
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    assert_eq!(
        rig.view().conversations.len(),
        100,
        "every conversation is known"
    );

    let c = counts(&rig.fake);
    let all: usize = c.iter().sum();
    let per_conversation = rig.fake.requests("conversations.info")
        + rig.fake.requests("conversations.history")
        + rig.fake.requests("conversations.replies");
    let detail: Vec<String> = rig::METHODS
        .iter()
        .zip(c.iter())
        .filter(|(_, n)| **n > 0)
        .map(|(m, n)| format!("{m}={n}"))
        .collect();
    eprintln!(
        "[catch-up] 100 conversations: {per_conversation} conversation requests, {all} in all ({}), {} s simulated",
        detail.join(", "),
        rig.now_ms() / 1000
    );
    assert!(
        per_conversation <= 200,
        "catch-up spent {per_conversation} conversation requests on 100 conversations (all methods: {all})"
    );
    assert!(
        rig.now_ms() <= 5 * 60_000,
        "catch-up took {} s of simulated time",
        rig.now_ms() / 1000
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. Rate limits
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_429_on_history_pauses_channel_reads_but_dms_still_update_through_info() {
    let fake = FakeSlack::start().await;
    seed(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![msg(1, "U0PEER", "read"), msg(2, "U0PEER", "one unread")],
        &ts(1),
    );
    seed(
        &fake,
        "D2",
        ConvKind::Im,
        "",
        vec![
            msg(1, "U0PEER", "read"),
            msg(2, "U0PEER", "unread a"),
            msg(3, "U0PEER", "unread b"),
        ],
        &ts(1),
    );
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    assert_eq!(rig.rows().len(), 2);

    rig.fake.rate_limit("conversations.history", 120);
    rig.minute().await; // the tick whose history call is refused
    let v = rig.view();
    assert_eq!(v.input.status.state, FredSourceState::RateLimited);
    let retry_at = v.input.status.retry_at.expect("paused until a time");
    assert!(
        retry_at > rig.clock.to_utc(rig.clock.now_ms()),
        "the pause is in the future"
    );

    // While paused: D1 gets another message, D2 is read on the phone.
    rig.fake.deliver("D1", msg(10, "U0PEER", "another"));
    rig.fake.mark_read_elsewhere("D2", &ts(3));
    rig.run_for(60, 5).await;
    assert_eq!(
        rig.state(),
        FredSourceState::RateLimited,
        "still inside the pause"
    );
    assert_eq!(
        rig.conv("D1").unread,
        2,
        "DM counts still move through info"
    );
    assert_eq!(
        rig.rows(),
        vec![("slack:D1".to_string(), NeedsYouKind::SlackDm)],
        "a DM read elsewhere leaves while history is paused"
    );

    // The pause ends and normal service resumes.
    rig.run_for(70, 5).await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    assert_eq!(rig.view().input.status.retry_at, None);
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. A stalled call cannot park the source (real time, tiny timings)
// ═════════════════════════════════════════════════════════════════════════════

async fn wait_for(
    rx: &mut watch::Receiver<SlackView>,
    what: &str,
    cond: impl Fn(&SlackView) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if cond(&rx.borrow_and_update()) {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.changed()).await {
            Ok(Ok(())) => {}
            _ => panic!("timed out waiting for {what}"),
        }
    }
}

#[tokio::test]
async fn a_stalled_slack_call_is_abandoned_and_the_next_tick_still_runs() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let fake = FakeSlack::start().await;
    seed(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![FakeMessage::new(&ts_at(now - 100), "U0PEER", "earlier")],
        &ts_at(now - 100),
    );
    let store = MemoryStore::new();
    store.save(&creds()).unwrap();
    let clock = Clock::system();
    let mut cfg = SlackConfig::new(clock.clone());
    cfg.power = PowerSource::fixed(false).0;
    // A tick every 200 ms keeps the whole test well under one minute's request
    // budget; the deadline is 300 ms.
    cfg.timing.tick_power = Duration::from_millis(200);
    cfg.timing.tick_battery = Duration::from_millis(200);
    cfg.timing.supervision.iteration_timeout = Duration::from_millis(300);
    let handle = SlackSource::spawn(Arc::new(store), factory(fake.base_url(), clock), cfg);
    let mut rx = handle.rx.clone();

    wait_for(&mut rx, "the first check", |v| {
        v.input.status.state == FredSourceState::Checked
    })
    .await;

    fake.stall("conversations.history");
    fake.deliver(
        "D1",
        FakeMessage::new(&ts_at(now - 5), "U0PEER", "while stalled"),
    );
    wait_for(&mut rx, "the source to say it is stale", |v| {
        v.input.status.state == FredSourceState::Stale
    })
    .await;
    assert!(
        rx.borrow().input.rows.is_empty(),
        "nothing can be claimed while history is stuck"
    );

    fake.unstall("conversations.history");
    wait_for(&mut rx, "the new message to become a row", |v| {
        v.input.rows.iter().any(|r| r.id == "slack:D1")
    })
    .await;
    wait_for(&mut rx, "the state to be checked again", |v| {
        v.input.status.state == FredSourceState::Checked
    })
    .await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 9. Wake, and the cold sweep
// ═════════════════════════════════════════════════════════════════════════════

/// How recently channel `i` (1..=60) was active, 0 (least) to 59 (most). A
/// permutation that does not follow the id order, so reading the channels in id
/// order cannot pass for reading the most active first.
fn recency(i: u64) -> u64 {
    (i * 7) % 60
}

/// 5 DMs, one group DM and 60 channels, none hot, with Slack's `updated` set
/// from `recency`.
fn seed_big(fake: &FakeSlack) {
    for i in 1..=5u64 {
        seed_read(
            fake,
            &format!("D{i:02}"),
            ConvKind::Im,
            "",
            vec![FakeMessage::new(&ts_at(BASE - DAY + i), "U0PEER", "hi")],
        );
    }
    seed_read(
        fake,
        "G0MPIM",
        ConvKind::Mpim,
        "mpdm-a--b--me-1",
        vec![FakeMessage::new(&ts_at(BASE - DAY + 9), "U0PEER", "hi all")],
    );
    for i in 1..=60u64 {
        let at = BASE - 3 * DAY + recency(i) * 10;
        seed_read(
            fake,
            &format!("C{i:03}"),
            ConvKind::Public,
            &format!("chan-{i}"),
            vec![FakeMessage::new(&ts_at(at), "U0PEER", "old")],
        );
        fake.with(|w| {
            w.updated.insert(format!("C{i:03}"), at * 1000);
        });
    }
}

fn info_counts(fake: &FakeSlack, ids: &[String]) -> HashMap<String, usize> {
    ids.iter()
        .map(|i| (i.clone(), fake.requests_for("conversations.info", i)))
        .collect()
}

#[tokio::test]
async fn after_a_wake_dms_and_the_twenty_most_active_channels_are_read_first_and_the_rest_follow() {
    let fake = FakeSlack::start().await;
    seed_big(&fake);
    let (tx, wake_rx) = watch::channel(0u64);
    let mut rig = Rig::with(
        fake,
        Opts {
            wake: Some(wake_rx),
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);

    let dms: Vec<String> = (1..=5)
        .map(|i| format!("D{i:02}"))
        .chain(["G0MPIM".to_string()])
        .collect();
    let newest_channels: Vec<String> = (1..=60)
        .filter(|i| recency(*i) >= 40)
        .map(|i| format!("C{i:03}"))
        .collect();
    assert_eq!(newest_channels.len(), 20);
    let all: Vec<String> = dms
        .iter()
        .cloned()
        .chain((1..=60).map(|i| format!("C{i:03}")))
        .collect();
    let before = info_counts(&rig.fake, &all);
    let woke_at = rig.now_ms();

    tx.send_modify(|n| *n += 1);
    rig.step().await;
    assert_eq!(
        rig.state(),
        FredSourceState::CatchingUp,
        "a wake starts catching up"
    );

    rig.until_not_catching_up().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    let after = info_counts(&rig.fake, &all);
    for id in dms.iter().chain(newest_channels.iter()) {
        assert!(
            after[id] > before[id],
            "{id} was not read again before the state left catching_up"
        );
    }

    // The rest follows in later steps, inside the catch-up budget.
    rig.settle().await;
    let last = info_counts(&rig.fake, &all);
    for id in &all {
        assert!(last[id] > before[id], "{id} was never read after the wake");
    }
    assert!(
        rig.now_ms() - woke_at <= 5 * 60_000,
        "catching up after a wake took {} s of simulated time",
        (rig.now_ms() - woke_at) / 1000
    );
    assert_eq!(rig.state(), FredSourceState::Checked);
}

fn history_counts(fake: &FakeSlack, ids: &[String]) -> HashMap<String, usize> {
    ids.iter()
        .map(|i| (i.clone(), fake.requests_for("conversations.history", i)))
        .collect()
}

fn sixty_cold_channels(fake: &FakeSlack) -> Vec<String> {
    for i in 1..=60u64 {
        seed_read(
            fake,
            &format!("C{i:03}"),
            ConvKind::Public,
            &format!("chan-{i}"),
            vec![FakeMessage::new(
                &ts_at(BASE - 3 * DAY + i),
                "U0PEER",
                "old",
            )],
        );
    }
    (1..=60).map(|i| format!("C{i:03}")).collect()
}

#[tokio::test]
async fn polling_keeps_sweeping_until_every_cold_channel_has_been_read_again() {
    let fake = FakeSlack::start().await;
    let ids = sixty_cold_channels(&fake);
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    let before = history_counts(&rig.fake, &ids);

    rig.run_for(11 * 60, 10).await;

    let after = history_counts(&rig.fake, &ids);
    let missed: Vec<&String> = ids.iter().filter(|i| after[*i] <= before[*i]).collect();
    assert!(missed.is_empty(), "never swept: {missed:?}");
}

#[tokio::test]
async fn reconciling_keeps_sweeping_until_every_cold_channel_has_been_read_again() {
    let fake = FakeSlack::start().await;
    let ids = sixty_cold_channels(&fake);
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    rig.src
        .handle(SlackCommand::SetMode(SlackMode::Reconcile))
        .await;
    let before = history_counts(&rig.fake, &ids);

    rig.run_for(65 * 60, 10).await;

    let after = history_counts(&rig.fake, &ids);
    let missed: Vec<&String> = ids.iter().filter(|i| after[*i] <= before[*i]).collect();
    assert!(missed.is_empty(), "never swept: {missed:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. The local state file
// ═════════════════════════════════════════════════════════════════════════════

fn strings_of(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| strings_of(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| strings_of(x, out)),
        _ => {}
    }
}

fn looks_like_ts(s: &str) -> bool {
    s.split_once('.').is_some_and(|(a, b)| {
        !a.is_empty()
            && !b.is_empty()
            && a.bytes().all(|c| c.is_ascii_digit())
            && b.bytes().all(|c| c.is_ascii_digit())
    })
}

#[tokio::test]
async fn the_local_state_file_is_private_and_holds_only_ids_and_timestamps() {
    use std::os::unix::fs::PermissionsExt;

    let fake = FakeSlack::start().await;
    // No `last_read` for channels, so marks and first sights are stored locally.
    fake.with(|w| {
        w.channels_expose_last_read = false;
        w.team_name = "SECRETTEAM-t0".into();
        w.users.push(("U0ZED".into(), "SECRETPERSON-zed".into()));
    });
    let mut dm = conversation("D0LOCAL", ConvKind::Im, "");
    dm.peer = Some("U0ZED".into());
    dm.messages = vec![FakeMessage::new(&ts(1), "U0ZED", "SECRETTEXT-dm")];
    fake.add_conversation(dm);
    seed(
        &fake,
        "C0LOCAL1",
        ConvKind::Public,
        "SECRETCHAN-general",
        vec![FakeMessage::new(&ts(1), "U0ZED", "SECRETTEXT-chan <@U0ME>")],
        "0",
    );
    let mut with_file = FakeMessage::new(&ts(2), "U0ZED", "SECRETTEXT-file");
    with_file.files = vec![("SECRETFILE-report.pdf".into(), "pdf".into())];
    seed(
        &fake,
        "C0LOCAL2",
        ConvKind::Public,
        "SECRETCHAN-threads",
        vec![
            FakeMessage::new(&ts(2), "U0ZED", "SECRETTEXT-parent"),
            FakeMessage::new(&ts(3), "U0ME", "SECRETTEXT-mine").reply_to(&ts(2)),
        ],
        "0",
    );
    let mut rig = Rig::with(
        fake,
        Opts {
            state_file: true,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    rig.fake.deliver(
        "C0LOCAL2",
        FakeMessage::new(&ts(9), "U0ZED", "SECRETTEXT-reply").reply_to(&ts(2)),
    );
    rig.fake.deliver("C0LOCAL1", with_file);
    rig.minute().await;
    rig.src
        .mark_read("C0LOCAL1", None, t(2))
        .await
        .expect("marked");
    rig.src
        .mark_read("C0LOCAL2", Some(t(2)), t(9))
        .await
        .expect("thread marked");

    let path = rig.state_path();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600, "the file is private");
    assert_eq!(mode(path.parent().unwrap()), 0o700, "so is its directory");

    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("SECRET"), "content reached the file: {text}");
    assert!(
        text.contains("C0LOCAL1"),
        "the file should hold the conversation id: {text}"
    );

    let known: BTreeSet<&str> = ["D0LOCAL", "C0LOCAL1", "C0LOCAL2"].into_iter().collect();
    let mut values = vec![];
    strings_of(&serde_json::from_str(&text).expect("json"), &mut values);
    for v in values {
        assert!(
            known.contains(v.as_str()) || looks_like_ts(&v),
            "a value that is neither an id nor a timestamp: {v}"
        );
    }
}

#[tokio::test]
async fn a_restart_keeps_the_local_read_mark_of_a_channel_slack_gives_no_cursor_for() {
    let fake = FakeSlack::start().await;
    fake.with(|w| w.channels_expose_last_read = false);
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![msg(1, "U0PEER", "old one"), msg(2, "U0PEER", "old two")],
        "0",
    );
    let mut rig = Rig::with(
        fake,
        Opts {
            state_file: true,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert!(rig.rows().is_empty(), "first sight reads nothing as new");
    assert!(
        rig.state_path().exists(),
        "the first sight was written down"
    );

    // The daemon is down while a mention arrives.
    rig.restart();
    rig.fake
        .deliver("C1", msg(10, "U0PEER", "<@U0ME> while you were away"));
    rig.settle().await;
    assert_eq!(
        rig.rows(),
        vec![(id("C1", 10), NeedsYouKind::SlackMention)],
        "without the stored mark the mention would have been taken as already seen"
    );
    assert_eq!(
        rig.conv("C1").unread,
        1,
        "and the old messages are still not unread"
    );

    // A mark made in this session survives the next restart.
    rig.src.mark_read("C1", None, t(10)).await.expect("marked");
    rig.restart();
    rig.settle().await;
    assert!(rig.rows().is_empty(), "{:?}", rig.rows());
}

#[tokio::test]
async fn a_restart_keeps_thread_markers_so_a_reply_that_arrived_while_away_is_listed() {
    let fake = standard().await;
    let mut rig = Rig::with(
        fake,
        Opts {
            state_file: true,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert!(rig.rows().is_empty());

    // The daemon is down while someone replies in the thread he is in.
    rig.restart();
    rig.fake.deliver(
        "C4",
        msg(11, "U0OTHER", "a reply while away").reply_to(&ts(2)),
    );
    rig.settle().await;
    rig.minute().await;
    assert_eq!(
        rig.rows(),
        vec![(thread_id("C4", 2), NeedsYouKind::SlackThread)],
        "without the stored marker the reply would have been taken as already seen"
    );

    // A thread mark made in this session survives the next restart.
    rig.src
        .mark_read("C4", Some(t(2)), t(11))
        .await
        .expect("marked");
    rig.restart();
    rig.settle().await;
    rig.minute().await;
    assert!(rig.rows().is_empty(), "{:?}", rig.rows());
}

#[tokio::test]
async fn a_thread_reply_that_arrived_while_the_machine_slept_is_listed_after_the_wake() {
    let (tx, wake_rx) = watch::channel(0u64);
    let mut rig = Rig::with(
        standard().await,
        Opts {
            wake: Some(wake_rx),
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert!(rig.rows().is_empty());

    rig.fake.deliver(
        "C4",
        msg(11, "U0OTHER", "a reply during sleep").reply_to(&ts(2)),
    );
    tx.send_modify(|n| *n += 1);
    rig.settle().await;
    rig.minute().await;
    assert_eq!(
        rig.rows(),
        vec![(thread_id("C4", 2), NeedsYouKind::SlackThread)],
        "the reply was never fetched after the wake"
    );
}

/// Control for the two tests above: when the thread's parent is behind Slack's
/// read mark it is not read again, and then the reply is found.
#[tokio::test]
async fn a_thread_reply_is_found_after_a_wake_when_its_parent_is_behind_the_read_mark() {
    let (tx, wake_rx) = watch::channel(0u64);
    let mut rig = Rig::with(
        standard().await,
        Opts {
            wake: Some(wake_rx),
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    rig.fake.mark_read_elsewhere("C4", &ts(3));
    rig.minute().await; // the unread poll sees the new read mark

    rig.fake.deliver(
        "C4",
        msg(11, "U0OTHER", "a reply during sleep").reply_to(&ts(2)),
    );
    tx.send_modify(|n| *n += 1);
    rig.settle().await;
    rig.minute().await;
    assert_eq!(
        rig.rows(),
        vec![(thread_id("C4", 2), NeedsYouKind::SlackThread)]
    );
}

#[test]
fn two_writers_at_once_use_distinct_temp_files_and_leave_none_behind() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("fred");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("slack-local.json");
    let state = |c: &str| {
        let mut s = LocalState::default();
        s.cursors.insert(c.to_string(), t(1));
        s
    };
    let (a, b) = (state("C0AAA"), state("C0BBB"));
    let barrier = Arc::new(Barrier::new(2));
    let writers: Vec<_> = [a.clone(), b.clone()]
        .into_iter()
        .map(|s| {
            let (path, barrier) = (path.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                (0..150)
                    .map(|_| s.save(&path))
                    .filter(|r| r.is_err())
                    .count()
            })
        })
        .collect();
    let failures: usize = writers.into_iter().map(|w| w.join().unwrap()).sum();
    assert_eq!(failures, 0, "a save failed while another writer was saving");

    let names: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["slack-local.json".to_string()],
        "stray files: {names:?}"
    );
    let loaded = LocalState::load(&path);
    assert!(
        loaded == a || loaded == b,
        "the file is one writer's whole state"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 12. The internal fact stream
// ═════════════════════════════════════════════════════════════════════════════

fn drain(
    rx: &mut broadcast::Receiver<nostromo::data::slack::facts::SlackFact>,
) -> Vec<nostromo::data::slack::facts::SlackFact> {
    let mut out = vec![];
    while let Ok(f) = rx.try_recv() {
        out.push(f);
    }
    out
}

#[tokio::test]
async fn facts_say_what_kind_of_message_arrived_and_carry_no_text() {
    let mut rig = Rig::new(standard().await).await;
    let mut facts = rig.src.subscribe_facts();
    rig.settle().await;
    assert!(drain(&mut facts).is_empty(), "catching up is not news");

    let f = &rig.fake;
    f.deliver("D1", msg(10, "U0PEER", "SECRETTEXT hello dm"));
    f.deliver("C1", msg(11, "U0PEER", "SECRETTEXT <@U0ME> ping"));
    f.deliver(
        "C4",
        msg(12, "U0OTHER", "SECRETTEXT thread reply").reply_to(&ts(2)),
    );
    f.deliver("C3", msg(13, "U0PEER", "SECRETTEXT plain channel message"));
    f.deliver("C3", msg(14, "U0ME", "SECRETTEXT my own"));
    rig.minute().await;

    let got = drain(&mut facts);
    let mut by_ts: Vec<(String, FactKind)> = got.iter().map(|f| (f.ts.clone(), f.kind)).collect();
    by_ts.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        by_ts,
        vec![
            (ts(10), FactKind::Dm),
            (ts(11), FactKind::Mention),
            (ts(12), FactKind::ThreadReply),
            (ts(13), FactKind::ChannelMessage),
        ],
        "one fact per message that is not his own"
    );
    let refs: BTreeSet<String> = got
        .iter()
        .map(|f| format!("{:?}", f.conversation_ref))
        .collect();
    assert_eq!(
        refs.len(),
        1,
        "the reference prints as the same opaque word"
    );
    for f in &got {
        let shown = format!("{f:?} {:?}", f.conversation_ref);
        for needle in ["SECRET", "D1", "C1", "C3", "C4", "U0"] {
            assert!(!shown.contains(needle), "a fact printed {needle}: {shown}");
        }
    }
    // Different conversations have different references; the same one is stable.
    let c3: Vec<_> = got.iter().filter(|f| f.ts == ts(13)).collect();
    let c1: Vec<_> = got.iter().filter(|f| f.ts == ts(11)).collect();
    assert_ne!(c3[0].conversation_ref, c1[0].conversation_ref);
}

#[tokio::test]
async fn the_source_works_with_no_fact_receiver_and_after_the_receiver_is_dropped() {
    let mut rig = Rig::new(unread_pair().await).await;
    rig.settle().await;
    assert_eq!(rig.rows().len(), 2, "no receiver was ever subscribed");

    drop(rig.src.subscribe_facts());
    rig.fake.deliver("D1", msg(10, "U0PEER", "another"));
    rig.minute().await;
    assert_eq!(
        rig.conv("D1").unread,
        2,
        "a dropped receiver changes nothing"
    );
}

#[tokio::test]
async fn a_receiver_that_never_reads_does_not_slow_or_block_the_source() {
    let fake = FakeSlack::start().await;
    seed_read(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![msg(1, "U0PEER", "old")],
    );
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    let mut lagging = rig.src.subscribe_facts();

    let burst = FACT_CAPACITY + 36;
    for i in 0..burst as u64 {
        rig.fake.deliver("C1", msg(100 + i, "U0PEER", "burst"));
    }
    tokio::time::timeout(Duration::from_secs(30), rig.minute())
        .await
        .expect("the source stalled on a full fact channel");
    assert_eq!(
        rig.conv("C1").unread as usize,
        burst,
        "the model still took every message"
    );

    // The receiver learns it lagged, then gets the newest facts.
    assert!(matches!(
        lagging.try_recv(),
        Err(broadcast::error::TryRecvError::Lagged(_))
    ));
    assert!(lagging.try_recv().is_ok());
}

/// Files whose text must never name the fact stream's types, and macros whose
/// arguments must never mention them.
#[test]
fn only_the_slack_module_names_the_fact_types_and_they_are_never_logged() {
    use std::path::{Path, PathBuf};

    const NAMES: [&str; 3] = ["SlackFact", "FactBus", "ConversationRef"];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let mut files = vec![];
    walk(&src, &mut files);
    assert!(
        files.len() > 100,
        "the scan found only {} files",
        files.len()
    );

    // 1. An allow-list: only `src/data/slack/` may know the types exist.
    let mut outside = 0;
    for p in files
        .iter()
        .filter(|p| !p.strip_prefix(&src).unwrap().starts_with("data/slack"))
    {
        outside += 1;
        let text = std::fs::read_to_string(p).unwrap();
        for n in NAMES {
            assert!(
                !text.contains(n),
                "{} mentions {n}: only src/data/slack/ may",
                p.display()
            );
        }
    }
    assert!(
        outside > 100,
        "the scan looked at only {outside} other files"
    );

    // 2. No log macro anywhere has one of the names in its arguments.
    for p in &files {
        let text = std::fs::read_to_string(p).unwrap();
        if !NAMES.iter().any(|n| text.contains(n)) {
            continue;
        }
        for args in log_macro_arguments(&text) {
            for n in NAMES {
                assert!(
                    !args.contains(n),
                    "{} logs {n}: {}",
                    p.display(),
                    args.chars().take(120).collect::<String>()
                );
            }
        }
    }
}

/// The text between the parentheses of every `trace!`/`debug!`/`info!`/`warn!`/
/// `error!`/`event!` call in `text` (string and char literals are skipped).
fn log_macro_arguments(text: &str) -> Vec<String> {
    let b: Vec<char> = text.chars().collect();
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = vec![];
    for name in ["trace!", "debug!", "info!", "warn!", "error!", "event!"] {
        let pat: Vec<char> = name.chars().collect();
        let mut i = 0;
        while i + pat.len() < b.len() {
            if b[i..i + pat.len()] == pat[..] && (i == 0 || !is_ident(b[i - 1])) {
                let mut j = i + pat.len();
                while j < b.len() && b[j].is_whitespace() {
                    j += 1;
                }
                if j < b.len() && (b[j] == '(' || b[j] == '[' || b[j] == '{') {
                    let (open, close) = match b[j] {
                        '(' => ('(', ')'),
                        '[' => ('[', ']'),
                        _ => ('{', '}'),
                    };
                    let start = j + 1;
                    let mut depth = 1;
                    let mut k = start;
                    while k < b.len() && depth > 0 {
                        match b[k] {
                            '"' => {
                                k += 1;
                                while k < b.len() && b[k] != '"' {
                                    if b[k] == '\\' {
                                        k += 1;
                                    }
                                    k += 1;
                                }
                            }
                            '\'' => {
                                if k + 2 < b.len() && b[k + 2] == '\'' {
                                    k += 2;
                                } else if k + 1 < b.len() && b[k + 1] == '\\' {
                                    k += 2;
                                    while k < b.len() && b[k] != '\'' {
                                        k += 1;
                                    }
                                }
                            }
                            c if c == open => depth += 1,
                            c if c == close => depth -= 1,
                            _ => {}
                        }
                        k += 1;
                    }
                    out.push(b[start..k.min(b.len())].iter().collect());
                    i = k;
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}

#[test]
fn the_log_macro_scanner_sees_arguments_including_strings_with_parens() {
    let src = r#"fn f() { warn!("a ) paren {}", fact); let x = 1; info!(target: "t", bus = ?FactBus::new()); }"#;
    let args = log_macro_arguments(src);
    assert_eq!(args.len(), 2, "{args:?}");
    let warn = args
        .iter()
        .find(|a| a.contains("paren"))
        .expect("the warn! call");
    assert!(warn.contains("fact") && !warn.contains("let x"), "{args:?}");
    assert!(args.iter().any(|a| a.contains("FactBus")), "{args:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// 13. Needs-you ordering with Slack rows
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn slack_rows_sit_after_vip_mail_and_before_invites_and_unread_mail() {
    let fake = FakeSlack::start().await;
    seed(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![msg(1, "U0PEER", "read"), msg(60, "U0PEER", "a dm")],
        &ts(1),
    );
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![
            msg(1, "U0PEER", "read"),
            msg(65, "U0PEER", "<@U0ME> newest mention"),
        ],
        &ts(1),
    );
    seed(
        &fake,
        "C2",
        ConvKind::Public,
        "ops",
        vec![
            msg(1, "U0PEER", "read"),
            msg(55, "U0PEER", "<@U0ME> older mention"),
        ],
        &ts(1),
    );
    seed(
        &fake,
        "C4",
        ConvKind::Public,
        "threads",
        vec![
            msg(2, "U0PEER", "the parent"),
            msg(3, "U0ME", "my reply").reply_to(&ts(2)),
        ],
        "0",
    );
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    rig.fake.deliver(
        "C4",
        msg(70, "U0OTHER", "a reply in my thread").reply_to(&ts(2)),
    );
    rig.minute().await;
    let view = rig.view();
    assert_eq!(view.input.rows.len(), 4, "{:?}", rig.rows());

    let now = rig.clock.to_utc(rig.clock.now_ms());
    let mailbox = MailboxSnapshot {
        generated_at: Some(now),
        unread_count: 2,
        items: vec![
            MailboxItem {
                id: "plain".into(),
                from: "Someone <s@example.com>".into(),
                subject: "plain unread".into(),
                received_at: Some(now - ChronoDuration::minutes(5)),
                ..Default::default()
            },
            MailboxItem {
                id: "vip".into(),
                from: "Boss <b@example.com>".into(),
                subject: "vip mail".into(),
                received_at: Some(now - ChronoDuration::minutes(30)),
                vip: true,
                ..Default::default()
            },
        ],
        state: SourceState::Fresh,
        updated_at: Some(now),
        ..Default::default()
    };
    let calendar = CalendarSnapshot {
        pending_invites: vec![CalendarEvent {
            id: "inv".into(),
            start: Some(now + ChronoDuration::hours(3)),
            end: Some(now + ChronoDuration::hours(4)),
            title: "an invite".into(),
            status: "notResponded".into(),
            response_status: "notResponded".into(),
            ..Default::default()
        }],
        generated_at: Some(now),
        state: SourceState::Fresh,
        updated_at: Some(now),
        sweater: "sage".into(),
        ..Default::default()
    };
    let inputs = SourceInputs {
        mailbox: Some(&mailbox),
        calendar: Some(&calendar),
    };
    let (snapshot, _) = needs_you_with_slack(
        &inputs,
        Some(&view.input),
        now,
        &WakeFlags::default(),
        &Freshness::default(),
    );
    let kinds: Vec<NeedsYouKind> = snapshot.rows.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        vec![
            NeedsYouKind::VipMail,
            NeedsYouKind::SlackMention, // newest first, mentions and DMs together
            NeedsYouKind::SlackDm,
            NeedsYouKind::SlackMention,
            NeedsYouKind::SlackThread,
            NeedsYouKind::Invite,
            NeedsYouKind::UnreadMail,
        ],
        "{:?}",
        snapshot
            .rows
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>()
    );
    let ids: Vec<&str> = snapshot.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids[1], id("C1", 65));
    assert_eq!(ids[2], "slack:D1");
    assert_eq!(ids[3], id("C2", 55));
    assert!(
        snapshot
            .rows
            .iter()
            .filter(|r| r.source == FredSourceKind::Slack)
            .all(|r| !r.dimmed),
        "a checked source's rows are not dimmed"
    );

    // The same rows from a stale Slack source are dimmed.
    let mut stale = view.input.clone();
    stale.status.state = FredSourceState::Stale;
    let (snapshot, _) = needs_you_with_slack(
        &inputs,
        Some(&stale),
        now,
        &WakeFlags::default(),
        &Freshness::default(),
    );
    let slack_rows: Vec<_> = snapshot
        .rows
        .iter()
        .filter(|r| r.source == FredSourceKind::Slack)
        .collect();
    assert_eq!(slack_rows.len(), 4);
    assert!(
        slack_rows.iter().all(|r| r.dimmed),
        "stale Slack rows are dimmed"
    );
    assert!(
        snapshot
            .rows
            .iter()
            .filter(|r| r.source != FredSourceKind::Slack)
            .all(|r| !r.dimmed),
        "mail and calendar rows are untouched"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Live events and opening a conversation
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn live_events_change_the_rows_at_once_and_a_resync_catches_up_again() {
    let fake = FakeSlack::start().await;
    seed_read(&fake, "D1", ConvKind::Im, "", vec![msg(1, "U0PEER", "old")]);
    seed_read(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![msg(1, "U0PEER", "old")],
    );
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    assert!(rig.rows().is_empty());

    rig.src.apply_event(SlackEvent::Message {
        conversation: "C1".into(),
        message: model_msg(20, "U0PEER", "<@U0ME> live mention"),
    });
    assert_eq!(rig.rows(), vec![(id("C1", 20), NeedsYouKind::SlackMention)]);

    rig.src.apply_event(SlackEvent::Message {
        conversation: "D1".into(),
        message: model_msg(21, "U0PEER", "first draft"),
    });
    let title = |rig: &Rig, row: &str| {
        rig.view()
            .input
            .rows
            .iter()
            .find(|r| r.id == row)
            .map(|r| r.title.clone())
    };
    assert_eq!(title(&rig, "slack:D1").as_deref(), Some("first draft"));

    rig.src.apply_event(SlackEvent::MessageChanged {
        conversation: "D1".into(),
        message: model_msg(21, "U0PEER", "edited text"),
    });
    assert_eq!(title(&rig, "slack:D1").as_deref(), Some("edited text"));

    rig.src.apply_event(SlackEvent::MessageDeleted {
        conversation: "D1".into(),
        ts: t(21),
    });
    rig.src.apply_event(SlackEvent::MessageDeleted {
        conversation: "C1".into(),
        ts: t(20),
    });
    assert!(
        rig.rows().is_empty(),
        "deleted messages leave: {:?}",
        rig.rows()
    );

    // A resync lists and reads everything again.
    let listed = rig.fake.requests("users.conversations");
    rig.src.apply_event(SlackEvent::Resync);
    rig.settle().await;
    assert!(
        rig.fake.requests("users.conversations") > listed,
        "a resync lists again"
    );
    assert_eq!(rig.state(), FredSourceState::Checked);
}

#[tokio::test]
async fn messages_come_from_what_is_held_at_most_fifty_and_never_mark_anything_read() {
    let fake = FakeSlack::start().await;
    let held: Vec<FakeMessage> = (2..=71).map(|n| msg(n, "U0PEER", "m")).collect();
    seed(&fake, "C1", ConvKind::Public, "general", held, &ts(1));
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    let calls = rig.fake.requests("conversations.history");

    let newest = rig.messages("C1", None, None, 200).await;
    assert_eq!(newest.len(), 50, "never more than 50");
    let tss: Vec<_> = newest.iter().map(|m| m.ts).collect();
    assert_eq!(tss.first(), Some(&t(22)));
    assert_eq!(
        tss.last(),
        Some(&t(71)),
        "oldest first, ending at the newest"
    );
    assert!(tss.windows(2).all(|w| w[0] < w[1]));

    let older = rig.messages("C1", None, Some(t(40)), 10).await;
    assert_eq!(
        older.iter().map(|m| m.ts).collect::<Vec<_>>(),
        (30..40).map(t).collect::<Vec<_>>()
    );

    assert_eq!(
        rig.fake.requests("conversations.history"),
        calls,
        "what it already held is answered without asking Slack"
    );
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
}

#[tokio::test]
async fn messages_ask_slack_once_for_what_is_not_held_and_still_stop_at_fifty() {
    let fake = FakeSlack::start().await;
    let all: Vec<FakeMessage> = (2..=81).map(|n| msg(n, "U0PEER", "m")).collect();
    seed(&fake, "C1", ConvKind::Public, "general", all, &ts(81));
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    let calls = rig.fake.requests("conversations.history");

    let some = rig.messages("C1", None, None, 30).await;
    assert_eq!(some.len(), 30);
    assert_eq!(some.last().map(|m| m.ts), Some(t(81)));
    assert_eq!(
        rig.fake.requests("conversations.history"),
        calls + 1,
        "one call for what was not held"
    );

    let more = rig.messages("C1", None, None, 200).await;
    assert_eq!(more.len(), 50, "asked for 200, given 50");
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. Unread conversations without an upper bound, shutdown, Debug, the daemon
// ═════════════════════════════════════════════════════════════════════════════

/// 8 unread DMs and `channels` unread channels. Nothing here can clear Slack's
/// own unread state (a read-only app), so they stay unread all hour.
fn seed_unread_flood(fake: &FakeSlack, channels: u64) {
    for i in 1..=8u64 {
        let m = FakeMessage::new(&ts_at(BASE - 3_600 + i), "U0PEER", "hi");
        seed(fake, &format!("D{i:02}"), ConvKind::Im, "", vec![m], "0");
    }
    for i in 1..=channels {
        let m = FakeMessage::new(&ts_at(BASE - 3_600 + i), "U0PEER", "hi");
        seed(
            fake,
            &format!("C{i:03}"),
            ConvKind::Public,
            &format!("chan-{i}"),
            vec![m],
            "0",
        );
    }
}

fn flood_ids(channels: u64) -> (Vec<String>, Vec<String>) {
    (
        (1..=8).map(|i| format!("D{i:02}")).collect(),
        (1..=channels).map(|i| format!("C{i:03}")).collect(),
    )
}

#[tokio::test]
async fn sixty_unread_channels_polling_on_power_stay_within_3000_requests_an_hour() {
    let m = an_hour(|f| seed_unread_flood(f, 60), false, false).await;
    within(&m, 3_000, "polling/power/60 unread channels");
}

#[tokio::test]
async fn three_hundred_unread_channels_polling_on_power_stay_within_3000_requests_an_hour() {
    let m = an_hour(|f| seed_unread_flood(f, 300), false, false).await;
    within(&m, 3_000, "polling/power/300 unread channels");
}

#[tokio::test]
async fn sixty_unread_channels_polling_on_battery_stay_within_1500_requests_an_hour() {
    let m = an_hour(|f| seed_unread_flood(f, 60), true, false).await;
    within(&m, 1_500, "polling/battery/60 unread channels");
}

#[tokio::test]
async fn three_hundred_unread_channels_polling_on_battery_stay_within_1500_requests_an_hour() {
    let m = an_hour(|f| seed_unread_flood(f, 300), true, false).await;
    within(&m, 1_500, "polling/battery/300 unread channels");
}

/// Every unread channel and DM is read again within the documented bound
/// (`ceil(channels / 5)` ticks, 5 being the slots left when 5 or more DMs are
/// unread), and the DMs are all reached within two ticks, whatever the channels.
async fn every_unread_conversation_is_visited(channels: u64, battery: bool) {
    let fake = FakeSlack::start().await;
    seed_unread_flood(&fake, channels);
    let mut rig = Rig::with(
        fake,
        Opts {
            battery,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    let (dms, chans) = flood_ids(channels);
    let tick = if battery { 120 } else { 60 };

    let before_dm = info_counts(&rig.fake, &dms);
    rig.run_for(3 * tick, 5).await;
    let after_dm = info_counts(&rig.fake, &dms);
    let starved: Vec<&String> = dms
        .iter()
        .filter(|d| after_dm[*d] <= before_dm[*d])
        .collect();
    assert!(
        starved.is_empty(),
        "DMs not read within 3 ticks: {starved:?}"
    );

    let before = info_counts(&rig.fake, &chans);
    rig.run_for((channels.div_ceil(5) + 1) * tick, 5).await;
    let after = info_counts(&rig.fake, &chans);
    let missed: Vec<&String> = chans.iter().filter(|c| after[*c] <= before[*c]).collect();
    assert!(
        missed.is_empty(),
        "{} of {channels} unread channels not read within {} ticks",
        missed.len(),
        channels.div_ceil(5) + 1
    );
}

#[tokio::test]
async fn every_one_of_sixty_unread_channels_and_all_dms_are_read_within_the_bound_on_power() {
    every_unread_conversation_is_visited(60, false).await;
}

#[tokio::test]
async fn every_one_of_three_hundred_unread_channels_and_all_dms_are_read_within_the_bound_on_power()
{
    every_unread_conversation_is_visited(300, false).await;
}

#[tokio::test]
async fn every_one_of_sixty_unread_channels_and_all_dms_are_read_within_the_bound_on_battery() {
    every_unread_conversation_is_visited(60, true).await;
}

#[tokio::test]
async fn dropping_the_handle_stops_the_engine_and_every_call_to_slack() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let fake = FakeSlack::start().await;
    seed(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![FakeMessage::new(&ts_at(now - 100), "U0PEER", "earlier")],
        "0",
    );
    let store = MemoryStore::new();
    store.save(&creds()).unwrap();
    let clock = Clock::system();
    let mut cfg = SlackConfig::new(clock.clone());
    cfg.power = PowerSource::fixed(false).0;
    cfg.timing.tick_power = Duration::from_millis(50);
    cfg.timing.tick_battery = Duration::from_millis(50);
    cfg.timing.unread_check_power = Duration::from_millis(50);
    // Restarts would come quickly if the loop ended and nothing stopped them.
    cfg.timing.supervision.restart_gap = Duration::from_millis(20);
    cfg.timing.supervision.check_every = Duration::from_millis(20);
    let handle = SlackSource::spawn(Arc::new(store), factory(fake.base_url(), clock), cfg);
    let mut rx = handle.rx.clone();
    wait_for(&mut rx, "the first check", |v| {
        v.input.status.state == FredSourceState::Checked
    })
    .await;

    drop(rx);
    drop(handle);
    // Let an in-flight call land, then count: nothing more may arrive.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let settled = total_requests(&fake);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        total_requests(&fake),
        settled,
        "Slack was called after the handle was dropped"
    );
}

#[test]
fn debug_of_slack_input_prints_no_row_title_or_sender() {
    use nostromo::data::fred_needs_you::{FredSourceStatus, NeedsYouRow, SlackInput};
    let row = NeedsYouRow {
        id: "slack:LEAKID".into(),
        source: FredSourceKind::Slack,
        kind: NeedsYouKind::SlackDm,
        title: "LEAK message text".into(),
        from: Some("LEAK Person".into()),
        at: None,
        account: Some("LEAK-workspace".into()),
        web_link: Some("https://example.invalid/LEAK".into()),
        join_url: None,
        dimmed: false,
    };
    let input = SlackInput {
        status: FredSourceStatus {
            source: FredSourceKind::Slack,
            state: FredSourceState::Checked,
            checked_at: None,
            retry_at: None,
            failing_accounts: vec![],
            has_data: true,
            reason: None,
        },
        rows: vec![row],
    };
    for printed in [format!("{input:?}"), format!("{input:#?}")] {
        assert!(!printed.contains("LEAK"), "Debug leaked: {printed}");
    }
}

/// `src/bin/`, `src/ipc/` and `src/mcp/` must not start the Slack engine:
/// nothing runs it in `nostromd` until S1d does so deliberately (and then
/// changes this test).
#[test]
fn the_ipc_and_mcp_code_never_start_the_slack_engine() {
    use std::path::{Path, PathBuf};
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![];
    for dir in ["bin", "ipc", "mcp"] {
        walk(&src.join(dir), &mut files);
    }
    assert!(
        files.len() > 10,
        "the scan found only {} files",
        files.len()
    );
    for p in files {
        // `nostromd` starts the engine (S1d), in `start_slack`, and nowhere else.
        if p.ends_with("bin/nostromd.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&p).unwrap();
        for needle in ["SlackSource::spawn", "install_slack(Some"] {
            assert!(
                !text.contains(needle),
                "{} references {needle}: only nostromd starts the Slack engine",
                p.display()
            );
        }
    }
}

/// A rig with a local marks file that holds a mark (made through Mark read).
async fn rig_with_a_marks_file() -> Rig {
    let fake = FakeSlack::start().await;
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![msg(1, "U0PEER", "old one"), msg(2, "U0PEER", "old two")],
        "0",
    );
    let mut rig = Rig::with(
        fake,
        Opts {
            state_file: true,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    rig.src.mark_read("C1", None, t(2)).await.expect("marked");
    assert!(rig.state_path().exists(), "the mark was written down");
    rig
}

#[tokio::test]
async fn an_explicit_sign_out_deletes_the_local_marks_file_and_never_writes_it_back() {
    let mut rig = rig_with_a_marks_file().await;

    rig.src.handle(SlackCommand::SignOut { reply: None }).await;
    assert!(
        !rig.state_path().exists(),
        "the marks file outlived an explicit sign-out"
    );
    // Later ticks do not bring it back, and a restart starts empty.
    rig.minute().await;
    assert!(!rig.state_path().exists(), "written back after sign-out");
    rig.restart();
    rig.settle().await;
    assert!(!rig.state_path().exists());
}

#[tokio::test]
async fn a_change_of_credentials_keeps_the_local_marks_file() {
    let mut rig = rig_with_a_marks_file().await;
    let before = std::fs::read_to_string(rig.state_path()).unwrap();

    rig.src.handle(SlackCommand::CredentialsChanged).await;
    rig.settle().await;
    assert_eq!(
        std::fs::read_to_string(rig.state_path()).expect("the file is still there"),
        before,
        "a credential change must not touch the marks"
    );
}

// ── 3c. never backwards ─────────────────────────────────────────────────────

/// A channel with four messages, the first read, and a rig that has settled.
async fn four_in_a_channel(read_only: bool, expose_last_read: bool) -> Rig {
    let fake = FakeSlack::start().await;
    fake.with(|w| {
        w.channels_expose_last_read = expose_last_read;
        if read_only {
            w.scopes.retain(|s| !s.ends_with(":write"));
        }
    });
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![
            msg(1, "U0PEER", "read"),
            msg(2, "U0PEER", "two"),
            msg(3, "U0PEER", "<@U0ME> three"),
            msg(4, "U0PEER", "four"),
        ],
        &ts(1),
    );
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    rig
}

#[tokio::test]
async fn marking_older_than_the_read_mark_is_refused_with_no_slack_call_and_the_local_mark_stays() {
    let mut rig = four_in_a_channel(false, true).await;
    rig.src.mark_read("C1", None, t(4)).await.expect("marked");
    assert_eq!(rig.fake.marks(), vec![("C1".to_string(), ts(4))]);

    let r = rig.src.mark_read("C1", None, t(2)).await;
    assert_eq!(r, Err(MarkError::Older));
    assert_eq!(rig.fake.requests("conversations.mark"), 1, "no new call");
    assert_eq!(rig.fake.last_read("C1"), ts(4));
    assert_eq!(rig.conv("C1").unread, 0, "the local mark was not lowered");
    assert!(rig.rows().is_empty(), "{:?}", rig.rows());
    rig.minute().await;
    assert!(rig.rows().is_empty());
}

#[tokio::test]
async fn marking_older_than_slacks_last_read_is_refused_even_with_no_local_mark() {
    let mut rig = four_in_a_channel(false, true).await;
    rig.fake.mark_read_elsewhere("C1", &ts(3));
    rig.minute().await;
    let r = rig.src.mark_read("C1", None, t(2)).await;
    assert_eq!(r, Err(MarkError::Older));
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
}

#[tokio::test]
async fn marking_older_than_the_local_mark_is_refused_when_slack_gives_no_last_read() {
    // The first sight set the local mark at 4; 5 and 6 arrive after it.
    let mut rig = four_in_a_channel(false, false).await;
    rig.fake.deliver("C1", msg(5, "U0PEER", "five"));
    rig.fake.deliver("C1", msg(6, "U0PEER", "six"));
    rig.minute().await;
    rig.src.mark_read("C1", None, t(6)).await.expect("marked");
    let r = rig.src.mark_read("C1", None, t(5)).await;
    assert_eq!(r, Err(MarkError::Older));
    assert_eq!(rig.fake.requests("conversations.mark"), 1);
    assert_eq!(rig.conv("C1").unread, 0);
}

#[tokio::test]
async fn marking_exactly_the_read_mark_succeeds_without_calling_slack() {
    let mut rig = four_in_a_channel(false, true).await;
    rig.src.mark_read("C1", None, t(3)).await.expect("marked");
    assert_eq!(rig.fake.requests("conversations.mark"), 1);

    rig.src
        .mark_read("C1", None, t(3))
        .await
        .expect("equal is a no-op success");
    assert_eq!(rig.fake.requests("conversations.mark"), 1, "nothing to do");
    assert_eq!(rig.fake.last_read("C1"), ts(3));
}

#[tokio::test]
async fn marking_newer_calls_slack_once_and_a_refusal_does_not_block_a_later_newer_mark() {
    let mut rig = four_in_a_channel(false, true).await;
    rig.src.mark_read("C1", None, t(3)).await.expect("marked");
    assert_eq!(rig.conv("C1").unread, 1);

    assert_eq!(
        rig.src.mark_read("C1", None, t(1)).await,
        Err(MarkError::Older)
    );
    assert_eq!(rig.fake.requests("conversations.mark"), 1);

    rig.src
        .mark_read("C1", None, t(4))
        .await
        .expect("newer works");
    assert_eq!(rig.fake.requests("conversations.mark"), 2);
    assert_eq!(rig.fake.last_read("C1"), ts(4));
    assert_eq!(rig.conv("C1").unread, 0);
}

#[tokio::test]
async fn a_read_only_app_still_answers_unavailable_not_older() {
    let mut rig = four_in_a_channel(true, true).await;
    let r = rig.src.mark_read("C1", None, t(3)).await;
    assert_eq!(r, Err(MarkError::Unavailable));
    let r = rig.src.mark_read("C1", None, t(2)).await;
    assert_eq!(r, Err(MarkError::Unavailable), "not Older");
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
    assert_eq!(rig.conv("C1").unread, 1, "the local mark stayed at 3");
}

#[tokio::test]
async fn beyond_the_newest_still_wins_over_the_older_check() {
    let mut rig = four_in_a_channel(false, true).await;
    // Slack's mark is past everything Fred holds (newest held is 4), so 9 is
    // both beyond the newest and older than the current mark.
    rig.fake.mark_read_elsewhere("C1", &ts(10));
    rig.minute().await;
    let r = rig.src.mark_read("C1", None, t(9)).await;
    assert_eq!(r, Err(MarkError::BeyondNewest));
    assert_eq!(rig.fake.requests("conversations.mark"), 0);
}

#[tokio::test]
async fn a_conversation_with_only_a_first_sight_mark_accepts_a_newer_mark() {
    let mut rig = four_in_a_channel(false, false).await;
    rig.fake.deliver("C1", msg(5, "U0PEER", "five"));
    rig.minute().await;
    rig.src
        .mark_read("C1", None, t(5))
        .await
        .expect("newer than the first-sight mark");
    assert_eq!(rig.fake.marks(), vec![("C1".to_string(), ts(5))]);
}

/// A read-only app whose Mark read up to 4 kept a local mark at 4 while Slack's
/// own mark stayed at 1; then the credentials change and the app can write.
async fn local_mark_ahead_of_slack_after_write_scopes_arrive() -> Rig {
    let fake = FakeSlack::start().await;
    fake.with(|w| w.scopes.retain(|s| !s.ends_with(":write")));
    seed(
        &fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![
            msg(1, "U0PEER", "read"),
            msg(2, "U0PEER", "two"),
            msg(3, "U0PEER", "<@U0ME> three"),
            msg(4, "U0PEER", "four"),
        ],
        &ts(1),
    );
    let mut rig = Rig::with(
        fake,
        Opts {
            state_file: true,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert_eq!(
        rig.src.mark_read("C1", None, t(4)).await,
        Err(MarkError::Unavailable)
    );
    assert_eq!(rig.fake.last_read("C1"), ts(1), "Slack's own mark stayed");

    rig.fake.with(|w| {
        w.scopes.push("channels:write".into());
        w.scopes.push("groups:write".into());
        w.scopes.push("im:write".into());
        w.scopes.push("mpim:write".into());
    });
    rig.src.handle(SlackCommand::CredentialsChanged).await;
    rig.settle().await;
    assert!(rig.view().mark_read_available, "the app can write now");
    rig
}

#[tokio::test]
async fn a_local_mark_ahead_of_slacks_is_not_the_mark_when_slack_has_one_so_the_same_mark_reaches_slack(
) {
    let mut rig = local_mark_ahead_of_slack_after_write_scopes_arrive().await;
    rig.src
        .mark_read("C1", None, t(4))
        .await
        .expect("marked in Slack");
    assert_eq!(rig.fake.marks(), vec![("C1".to_string(), ts(4))]);
    assert_eq!(rig.fake.last_read("C1"), ts(4), "Slack really moved");
}

#[tokio::test]
async fn a_local_mark_ahead_of_slacks_does_not_refuse_a_mark_that_moves_slack_forward() {
    let mut rig = local_mark_ahead_of_slack_after_write_scopes_arrive().await;
    rig.src
        .mark_read("C1", None, t(3))
        .await
        .expect("3 is newer than Slack's 1");
    assert_eq!(rig.fake.marks(), vec![("C1".to_string(), ts(3))]);
    assert_eq!(rig.fake.last_read("C1"), ts(3));
}

#[tokio::test]
async fn after_the_person_marks_it_unread_in_slack_the_same_mark_in_fred_reaches_slack_again() {
    let mut rig = four_in_a_channel(false, true).await;
    rig.src.mark_read("C1", None, t(4)).await.expect("marked");
    rig.fake.mark_read_elsewhere("C1", &ts(2));
    // Fred reads Slack's mark again for a conversation with something unread.
    rig.fake.deliver("C1", msg(5, "U0PEER", "five"));
    rig.minute().await;
    assert_eq!(rig.fake.last_read("C1"), ts(2));

    rig.src
        .mark_read("C1", None, t(4))
        .await
        .expect("marked again");
    assert_eq!(rig.fake.requests("conversations.mark"), 2, "Slack was told");
    assert_eq!(rig.fake.last_read("C1"), ts(4), "Slack is back at 4");
}

#[tokio::test]
async fn after_the_person_marks_it_unread_in_slack_a_mark_between_moves_slack_and_an_older_one_is_refused(
) {
    let mut rig = four_in_a_channel(false, true).await;
    rig.src.mark_read("C1", None, t(4)).await.expect("marked");
    rig.fake.mark_read_elsewhere("C1", &ts(2));
    // Fred reads Slack's mark again for a conversation with something unread.
    rig.fake.deliver("C1", msg(5, "U0PEER", "five"));
    rig.minute().await;

    assert_eq!(
        rig.src.mark_read("C1", None, t(1)).await,
        Err(MarkError::Older),
        "older than Slack's 2"
    );
    assert_eq!(rig.fake.requests("conversations.mark"), 1);
    rig.src
        .mark_read("C1", None, t(3))
        .await
        .expect("3 is newer than Slack's 2, though older than Fred's old mark");
    assert_eq!(rig.fake.last_read("C1"), ts(3));
}

// ═════════════════════════════════════════════════════════════════════════════
// Regression: Live mode must not busy-loop once the polling tick falls due
// ═════════════════════════════════════════════════════════════════════════════

/// In `Reconcile` (Live) mode the polling tick never runs, so `next_tick` is
/// never moved forward. `next_due` used to take it into account anyway: once a
/// tick interval had passed it said "due now" forever, and the engine looped
/// with no wait, publishing its view on every turn (2026-12-17: the daemon
/// sent ~400 `fred_state` frames a second and the Mac app was cut off).
#[tokio::test]
async fn live_mode_waits_between_passes_after_a_tick_interval_has_passed() {
    let fake = FakeSlack::start().await;
    let mut rig = Rig::new(fake).await;
    rig.settle().await;
    rig.src
        .handle(SlackCommand::SetMode(SlackMode::Reconcile))
        .await;
    assert_eq!(rig.state(), FredSourceState::Live);

    // Past the polling tick (60 s on power), well short of the next reconcile.
    rig.run_for(90, 5).await;

    assert!(
        rig.src.next_due() > Duration::ZERO,
        "Live mode says work is due now with nothing to do; the engine would spin"
    );
}
