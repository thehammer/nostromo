//! The live Slack channel (Socket Mode) under the service (S1d): it starts when
//! the person signs in or the daemon starts signed in, restarts on a changed
//! sign-in, stops on sign-out and when the service is gone, and is never started
//! where Slack is not held or there is no app token.
//!
//! The rig is the one `tests/slack_wire.rs` uses: a Unix-socket daemon front end
//! with a `SlackService` around the real Slack source, a memory credential
//! store and the fake Slack on loopback, whose Socket Mode acceptor is the
//! channel's far end. The Mac app is a Unix connection whose Hello claims
//! `mac_app`. The world runs the live channel on its manual clock with
//! loopback `ws://` allowed (what `start_slack` does with the production clock).
//!
//! Time is the manual clock only: a test moves it with `pass` / `tick` (one
//! step, a ping to every open socket as Slack sends, a few real milliseconds
//! for the loopback I/O to settle). No `tokio::time::pause` (it would fire the
//! HTTP client's request timeout against the fake). The channel's Tier-1
//! limiter (one `apps.connections.open` a minute) jumps the manual clock
//! forward at once, so these tests assert on `opens()`, `connections()` and
//! the tokens the fake saw, never on exact clock reads. The one wall-clock wait
//! is a bounded real-time poll for the I/O. Nothing here touches the real Slack,
//! the Keychain or `~/.nostromo`.

#![recursion_limit = "512"]

use std::sync::Arc;
use std::time::Duration;

use nostromo::data::fred_needs_you::{FredSourceState, FredStateReason};
use nostromo::data::power_source::PowerSource;
use nostromo::data::slack::credentials::{MemoryStore, SlackCredentialStore};
use nostromo::data::slack::limiter::Clock;
use nostromo::data::slack::service::{LiveSettings, SlackService};
use nostromo::data::slack::source::{SlackConfig, SlackSource};
use nostromo::data::slack::wire::{SignInToken, SlackHosting, SlackOp, SlackRefusal};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_socket_rig.rs"]
mod live;
#[path = "support/slack_source_rig.rs"]
mod rig;
#[path = "support/slack_world.rs"]
mod world;
#[path = "support/ws_rig.rs"]
mod ws_rig;

use fake_slack::{message_event, ConvKind, FakeSlack};
use live::{real_ms, until, SETTLE_MS};
use rig::{msg, seed_read, ts};
use world::{stored_credentials, Setup, SlackWorld, FAKE_APP_TOKEN, FAKE_USER_TOKEN};
use ws_rig::{request_id, Conn, Rig};

/// A second app token the fake can be told to accept (a rotated one).
const NEW_APP_TOKEN: &str = "xapp-FAKE-SECRET-MARKER-NEW-APP-TOKEN";

// ── verbs and helpers ────────────────────────────────────────────────────────

fn sign_in(id: &str, user: &str, app: Option<&str>) -> ClientMsg {
    ClientMsg::SlackSignIn {
        request_id: id.into(),
        user_token: SignInToken::new(user.into()),
        app_token: app.map(|a| SignInToken::new(a.into())),
        operator_nonce: None,
    }
}

fn sign_out(id: &str) -> ClientMsg {
    ClientMsg::SlackSignOut {
        request_id: id.into(),
        operator_nonce: None,
    }
}

#[derive(Debug)]
struct Answer {
    op: SlackOp,
    ok: bool,
    reason: Option<SlackRefusal>,
}

async fn answer_of(conn: &mut Conn, id: &str) -> Answer {
    let frame = conn
        .next_matching(
            "the slack_result",
            |m| matches!(m, ServerMsg::SlackResult { request_id, .. } if request_id == id),
        )
        .await;
    match frame {
        ServerMsg::SlackResult { op, ok, reason, .. } => Answer { op, ok, reason },
        other => panic!("not a slack_result: {other:?}"),
    }
}

/// Send a verb and read until its `slack_result`.
async fn ask(conn: &mut Conn, verb: ClientMsg, id: &str) -> Answer {
    conn.send(&verb).await;
    answer_of(conn, id).await
}

async fn app(rig: &Rig) -> Conn {
    rig.unix(vec![Topic::Fred], true).await
}

/// The Mac app is told Slack is in `state`.
async fn app_hears_state(app: &mut Conn, state: FredSourceState) -> ServerMsg {
    app.next_matching(
        "a slack_state with the wanted state",
        move |m| matches!(m, ServerMsg::SlackState { status, .. } if status.state == state),
    )
    .await
}

/// A workspace where the person has read everything: no row until Slack says so.
async fn quiet_workspace() -> FakeSlack {
    let fake = FakeSlack::start().await;
    seed_read(
        &fake,
        "D1",
        ConvKind::Im,
        "",
        vec![msg(1, "U0PEER", "an old hello")],
    );
    fake
}

/// A new DM from the peer, as Slack's Events API carries it.
fn dm_event(n: u64, text: &str) -> serde_json::Value {
    message_event("D1", "im", "U0PEER", text, &ts(n))
}

const DM_ROW: &str = "slack:D1";

/// A world with the live channel, and the daemon's front end beside it.
async fn live_world(fake: FakeSlack, setup: Setup) -> (SlackWorld, Rig) {
    let mut w = SlackWorld::build(fake, setup.live()).await;
    let rig = Rig::new().await;
    w.forward_state_to(rig.server.tx.clone());
    (w, rig)
}

/// A signed-in world with the channel started the way `start_slack` starts it
/// at daemon start, up to Live.
async fn signed_in_live_world() -> (SlackWorld, Rig) {
    let (w, rig) = live_world(quiet_workspace().await, Setup::signed_in()).await;
    w.service.restart_live().await;
    assert_live(&w).await;
    (w, rig)
}

/// The fake holds one open socket and the source says Live.
async fn assert_live(w: &SlackWorld) {
    assert!(
        until(
            || w.fake.open_connections() == 1 && w.state() == FredSourceState::Live,
            8_000
        )
        .await,
        "the channel never went Live: state {:?}, opens {}, connections {}, open now {}",
        w.state(),
        w.fake.opens(),
        w.fake.connections(),
        w.fake.open_connections()
    );
}

/// One manual-clock step: move the clock, ping the open sockets (as Slack
/// does, so a quiet one is not taken for dead), and let the I/O settle.
async fn tick(w: &SlackWorld, secs: u64) {
    w.clock.advance(Duration::from_secs(secs));
    w.fake.ping();
    real_ms(SETTLE_MS).await;
}

/// `total` simulated seconds in `step`-second ticks.
async fn pass(w: &SlackWorld, total: u64, step: u64) {
    for _ in 0..(total / step) {
        tick(w, step).await;
    }
}

/// Tick one simulated second at a time until `cond` holds, for at most
/// `max_secs` simulated seconds.
async fn tick_until(w: &SlackWorld, mut cond: impl FnMut() -> bool, max_secs: u64) -> bool {
    for _ in 0..max_secs {
        if until(&mut cond, 8).await {
            return true;
        }
        tick(w, 1).await;
    }
    until(&mut cond, 400).await
}

fn has_dm_row(w: &SlackWorld) -> bool {
    w.needs_you_ids().iter().any(|id| id == DM_ROW)
}

/// The channel is the thing that carries a new event to the model: deliver one
/// and wait for its row.
async fn an_event_reaches_the_model(w: &SlackWorld, n: u64, text: &str) {
    w.fake.deliver_event(dm_event(n, text));
    assert!(
        tick_until(w, || has_dm_row(w), 10).await,
        "an event delivered over the socket never became a row: {:?}",
        w.needs_you_ids()
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. The channel starts
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn sign_in_over_the_wire_starts_the_channel() {
    let (w, rig) = live_world(quiet_workspace().await, Setup::here()).await;
    let mut app = app(&rig).await;
    assert_eq!(w.fake.connections(), 0, "control: nothing connected yet");
    assert!(w.needs_you_ids().is_empty(), "control: no rows yet");

    let id = request_id();
    let answer = ask(
        &mut app,
        sign_in(&id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN)),
        &id,
    )
    .await;
    assert!(answer.ok, "{answer:?}");
    assert_eq!(answer.op, SlackOp::SignIn);

    // The fake sees the socket, and the Mac app is told Live.
    assert!(
        until(|| w.fake.open_connections() == 1, 8_000).await,
        "no socket after the sign-in: opens {}, connections {}",
        w.fake.opens(),
        w.fake.connections()
    );
    assert_eq!(w.fake.connections(), 1, "exactly one connection");
    app_hears_state(&mut app, FredSourceState::Live).await;
    assert_eq!(w.state(), FredSourceState::Live);

    // And what Slack pushes over it reaches the model.
    assert!(
        w.needs_you_ids().is_empty(),
        "control: no row before the event"
    );
    an_event_reaches_the_model(&w, 10, "are you there").await;
    assert_eq!(w.fake.connections(), 1, "still the one socket");
    assert!(w.fake.violations().is_empty(), "{:?}", w.fake.violations());
}

#[tokio::test]
async fn a_signed_in_daemon_start_starts_the_channel() {
    let (w, rig) = live_world(quiet_workspace().await, Setup::signed_in()).await;
    let mut app = app(&rig).await;

    // What `start_slack` spawns once the service is built.
    w.service.restart_live().await;

    assert!(
        until(|| w.fake.open_connections() == 1, 8_000).await,
        "no socket at daemon start: opens {}, connections {}",
        w.fake.opens(),
        w.fake.connections()
    );
    app_hears_state(&mut app, FredSourceState::Live).await;
    assert_eq!(w.fake.connections(), 1);
    an_event_reaches_the_model(&w, 10, "morning").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. The channel stops
// ═════════════════════════════════════════════════════════════════════════════

/// Sign-out closes the socket first, before Slack is even asked to revoke: the
/// revoke is slowed, so the socket must be closed while the sign-out is still
/// in flight (the sign-in is still stored then), not as a consequence of it
/// finishing. Afterwards nothing reconnects.
#[tokio::test]
async fn sign_out_over_the_wire_stops_the_channel() {
    let (w, rig) = signed_in_live_world().await;
    let mut app = app(&rig).await;
    assert_eq!(w.fake.connections(), 1, "control: one socket up");
    w.fake.slow("auth.revoke", Duration::from_millis(4_000));

    let id = request_id();
    app.send(&sign_out(&id)).await;

    assert!(
        until(|| w.fake.open_connections() == 0, 2_500).await,
        "the socket stayed open while the sign-out was in flight"
    );
    assert!(
        w.store.saved().is_some(),
        "control: the sign-out had not finished when the socket closed"
    );

    let answer = answer_of(&mut app, &id).await;
    assert!(answer.ok, "{answer:?}");
    assert_eq!(answer.op, SlackOp::SignOut);
    assert!(w.store.saved().is_none(), "control: signed out");

    // Fifteen simulated minutes later: no reconnect, no new open.
    let (opens, connections) = (w.fake.opens(), w.fake.connections());
    pass(&w, 900, 30).await;
    assert_eq!(
        w.fake.opens(),
        opens,
        "it asked Slack for a socket after sign-out"
    );
    assert_eq!(
        w.fake.connections(),
        connections,
        "it reconnected after sign-out"
    );
    assert_eq!(w.fake.open_connections(), 0);
}

#[tokio::test]
async fn dropping_the_service_stops_the_channel() {
    // Built without `SlackWorld` so the test holds the only owners: the
    // service (which owns the source handle and the channel) and nothing else.
    let fake = quiet_workspace().await;
    fake.with(|f| {
        f.user_token = FAKE_USER_TOKEN.into();
        f.app_token = FAKE_APP_TOKEN.into();
    });
    let clock = Clock::manual();
    let store: Arc<dyn SlackCredentialStore> = Arc::new(MemoryStore::new());
    store.save(&stored_credentials()).unwrap();
    let make = rig::factory(fake.base_url(), clock.clone());
    let mut cfg = SlackConfig::new(clock.clone());
    cfg.power = PowerSource::fixed(false).0;
    let handle = SlackSource::spawn(store.clone(), make.clone(), cfg);
    let mut settings = LiveSettings::new(clock.clone(), None);
    settings.timing.jitter = 0.0;
    settings.timing.allow_loopback_ws = true;
    let service = SlackService::with_live(
        SlackHosting::Here,
        store,
        make,
        Some(handle),
        Some(settings),
    );
    service.restart_live().await;
    assert!(
        until(|| fake.open_connections() == 1, 8_000).await,
        "control: the channel never came up"
    );

    drop(service);

    assert!(
        until(|| fake.open_connections() == 0, 5_000).await,
        "the socket outlived the service"
    );
    let (opens, connections) = (fake.opens(), fake.connections());
    for _ in 0..20 {
        clock.advance(Duration::from_secs(30));
        fake.ping();
        real_ms(SETTLE_MS).await;
    }
    assert_eq!(
        fake.opens(),
        opens,
        "it asked Slack for a socket after the drop"
    );
    assert_eq!(
        fake.connections(),
        connections,
        "it reconnected after the drop"
    );
    assert_eq!(fake.open_connections(), 0);
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. A changed sign-in
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_credential_change_restarts_the_channel_with_the_new_app_token() {
    let (w, rig) = signed_in_live_world().await;
    let mut app = app(&rig).await;
    assert_eq!(
        w.fake.connections(),
        1,
        "control: one socket, on the old token"
    );
    assert_eq!(
        w.fake.open_tokens(),
        [FAKE_APP_TOKEN],
        "control: opened with A"
    );

    // The person rotated the app token at Slack: only the new one is accepted
    // from now on (the open socket is not kicked), and he signs in again.
    w.fake.with(|f| f.app_token = NEW_APP_TOKEN.into());
    let id = request_id();
    let answer = ask(
        &mut app,
        sign_in(&id, FAKE_USER_TOKEN, Some(NEW_APP_TOKEN)),
        &id,
    )
    .await;
    assert!(answer.ok, "{answer:?}");

    // A second socket was opened (so Slack accepted its token: the old one is
    // refused now), and the first one was closed.
    assert!(
        until(
            || w.fake.connections() == 2 && w.fake.open_connections() == 1,
            8_000
        )
        .await,
        "no restart: connections {}, open now {}, opens {}",
        w.fake.connections(),
        w.fake.open_connections(),
        w.fake.opens()
    );
    assert!(
        until(|| w.state() == FredSourceState::Live, 8_000).await,
        "not Live again: {:?}",
        w.state()
    );

    let tokens = w.fake.open_tokens();
    assert_eq!(tokens.first().map(String::as_str), Some(FAKE_APP_TOKEN));
    assert_eq!(tokens.last().map(String::as_str), Some(NEW_APP_TOKEN));
    assert_eq!(
        tokens.iter().filter(|t| *t == FAKE_APP_TOKEN).count(),
        1,
        "the old token was used again"
    );
    // The sign-in's own check and the new channel's open both carried the new one.
    assert!(
        tokens.iter().filter(|t| *t == NEW_APP_TOKEN).count() >= 2,
        "the channel did not open with the new token: {} opens in all",
        tokens.len()
    );

    // And the new socket carries Slack's events.
    an_event_reaches_the_model(&w, 10, "after the rotation").await;
    assert_eq!(w.fake.connections(), 2, "no further reconnects");
}

#[tokio::test]
async fn a_failed_sign_in_leaves_the_running_channel_alone() {
    let (w, rig) = signed_in_live_world().await;
    let mut app = app(&rig).await;
    let connections = w.fake.connections();

    // A user token Slack refuses.
    let id = request_id();
    let answer = ask(
        &mut app,
        sign_in(&id, "xoxp-NOT-THE-FAKES-TOKEN", Some(FAKE_APP_TOKEN)),
        &id,
    )
    .await;
    assert!(!answer.ok, "{answer:?}");
    assert_eq!(answer.reason, Some(SlackRefusal::AuthFailed));

    // An app token Slack refuses.
    let id = request_id();
    let answer = ask(
        &mut app,
        sign_in(&id, FAKE_USER_TOKEN, Some("xapp-NOT-THE-FAKES-TOKEN")),
        &id,
    )
    .await;
    assert!(!answer.ok, "{answer:?}");
    assert_eq!(answer.reason, Some(SlackRefusal::AuthFailed));

    // Still the one socket, the old sign-in kept, and the channel still works.
    pass(&w, 30, 5).await;
    assert_eq!(
        w.fake.connections(),
        connections,
        "a refused sign-in reconnected"
    );
    assert_eq!(w.fake.open_connections(), 1);
    assert_eq!(w.state(), FredSourceState::Live);
    let saved = w.store.saved().expect("the old sign-in is kept");
    assert_eq!(
        saved.app_token.as_ref().map(|t| t.expose()),
        Some(FAKE_APP_TOKEN)
    );
    an_event_reaches_the_model(&w, 10, "still here").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. No channel where there should be none
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn no_channel_without_a_sign_in() {
    let (w, _rig) = live_world(quiet_workspace().await, Setup::here()).await;

    w.service.restart_live().await;
    pass(&w, 600, 30).await;

    assert_eq!(
        w.fake.opens(),
        0,
        "it asked Slack for a socket with nobody signed in"
    );
    assert_eq!(w.fake.connections(), 0);
    assert_eq!(w.state(), FredSourceState::NotSetUp);
}

#[tokio::test]
async fn no_channel_without_an_app_token() {
    let (w, rig) = live_world(quiet_workspace().await, Setup::here()).await;
    let mut app = app(&rig).await;

    // Signed in over the wire with the user token only.
    let id = request_id();
    let answer = ask(&mut app, sign_in(&id, FAKE_USER_TOKEN, None), &id).await;
    assert!(answer.ok, "{answer:?}");
    w.settled().await;
    pass(&w, 600, 30).await;

    assert_eq!(
        w.fake.opens(),
        0,
        "it asked Slack for a socket with no app token"
    );
    assert_eq!(w.fake.connections(), 0);
    assert_ne!(w.state(), FredSourceState::Live);
}

#[tokio::test]
async fn a_daemon_start_with_only_a_user_token_starts_no_channel() {
    let (w, _rig) = live_world(quiet_workspace().await, Setup::signed_in()).await;
    let mut user_only = stored_credentials();
    user_only.app_token = None;
    w.store.save(&user_only).unwrap();
    w.settled().await;

    w.service.restart_live().await;
    pass(&w, 600, 30).await;

    assert_eq!(w.fake.opens(), 0);
    assert_eq!(w.fake.connections(), 0);
}

async fn a_host_that_does_not_hold_slack_starts_no_channel(hosting: Setup) {
    // The sign-in (with an app token) is in the store, so only the host's
    // standing keeps the channel from starting.
    let setup = Setup {
        signed_in: true,
        ..hosting
    };
    let (w, _rig) = live_world(quiet_workspace().await, setup).await;
    assert!(w.store.saved().is_some(), "control: a sign-in is stored");

    w.service.restart_live().await;
    for _ in 0..20 {
        tick(&w, 30).await;
    }

    assert_eq!(w.fake.opens(), 0, "this host asked Slack for a socket");
    assert_eq!(w.fake.connections(), 0);
}

#[tokio::test]
async fn no_channel_from_a_host_that_does_not_hold_slack_elsewhere() {
    a_host_that_does_not_hold_slack_starts_no_channel(Setup::elsewhere("kobe")).await;
}

#[tokio::test]
async fn no_channel_from_a_host_that_does_not_hold_slack_unsupported() {
    a_host_that_does_not_hold_slack_starts_no_channel(Setup::unsupported()).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. Why live updates are off
// ═════════════════════════════════════════════════════════════════════════════

fn state_reason(m: &ServerMsg) -> Option<FredStateReason> {
    match m {
        ServerMsg::SlackState { status, .. } => status.reason,
        _ => None,
    }
}

#[tokio::test]
async fn slack_state_says_when_slack_refused_the_app_token() {
    let (w, rig) = signed_in_live_world().await;
    let mut app = app(&rig).await;

    w.fake.app_token_error(Some("invalid_auth"));
    w.fake.drop_connection();
    assert!(
        tick_until(
            &w,
            || w.service.state().status.reason == Some(FredStateReason::AppTokenInvalid),
            60
        )
        .await,
        "the service never said why: {:?}",
        w.service.state().status
    );

    let frame = app
        .next_matching("a slack_state that names the app token", |m| {
            matches!(m, ServerMsg::SlackState { status, .. }
                if status.state == FredSourceState::LiveOff)
                && state_reason(m) == Some(FredStateReason::AppTokenInvalid)
        })
        .await;
    assert_eq!(state_reason(&frame), Some(FredStateReason::AppTokenInvalid));
}

#[tokio::test]
async fn slack_state_says_when_socket_mode_is_off_at_slack() {
    let (w, rig) = signed_in_live_world().await;
    let mut app = app(&rig).await;

    w.fake.disconnect("link_disabled");
    assert!(
        tick_until(
            &w,
            || w.service.state().status.reason == Some(FredStateReason::SocketModeOff),
            30
        )
        .await,
        "the service never said why: {:?}",
        w.service.state().status
    );

    let frame = app
        .next_matching("a slack_state that names Socket Mode", |m| {
            matches!(m, ServerMsg::SlackState { status, .. }
                if status.state == FredSourceState::LiveOff)
                && state_reason(m) == Some(FredStateReason::SocketModeOff)
        })
        .await;
    assert_eq!(state_reason(&frame), Some(FredStateReason::SocketModeOff));
}
