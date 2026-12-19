//! Slack on the local wire (S1d): what the Mac app can ask of the daemon, what
//! other local processes are told, what Fred's own session can read, and what
//! a host that does not hold Slack says.
//!
//! The rig is the real thing from the outside: a Unix-socket daemon front end
//! (`tests/support/ws_rig.rs`) with a `SlackService` installed around the real
//! Slack source, which talks to the fake Slack on loopback and a memory
//! credential store. The Mac app is a Unix connection whose Hello claims
//! `mac_app` (the fake verifier agrees); any other local process leaves the
//! claim out. Network peers (TCP, a paired device) are in
//! `tests/ipc_peer_gating.rs`; log and frame privacy is in
//! `tests/slack_privacy.rs`; the wire's golden frames are in
//! `tests/slack_wire_golden.rs`.
//!
//! Time is the source's manual clock (`SlackWorld::advance` moves it and wakes
//! the engine), so "within a minute" is the engine's minute. Nothing here
//! touches the real Slack, the Keychain or `~/.nostromo`.

#![recursion_limit = "512"]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use nostromo::config::Config;
use nostromo::data::fred_calendar::{CalendarEvent, CalendarSnapshot};
use nostromo::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
use nostromo::data::fred_needs_you::{
    needs_you_with_slack, FredSourceKind, FredSourceState, FredSourceStatus, FredStateReason,
    Freshness, NeedsYouRow, SourceInputs, WakeFlags,
};
use nostromo::data::slack::wire::{SignInToken, SlackHosting, SlackOp, SlackRefusal};
use nostromo::data::work::model::SourceState;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};
use nostromo::mcp::tools::{dispatch, tool_descriptors, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PerriDaemonState};
use serde_json::{json, Value};

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_source_rig.rs"]
mod rig;
#[path = "support/slack_world.rs"]
mod world;
#[path = "support/ws_rig.rs"]
mod ws_rig;

use fake_slack::{ConvKind, FakeSlack, FakeUserGroup};
use rig::{msg, seed, t, ts};
use world::{seed_unread_pair, Setup, SlackWorld, FAKE_APP_TOKEN, FAKE_USER_TOKEN};
use ws_rig::{request_id, Conn, Rig};

// ── verbs and answers ────────────────────────────────────────────────────────

#[derive(Debug)]
struct Answer {
    op: SlackOp,
    ok: bool,
    reason: Option<SlackRefusal>,
    scopes: Vec<String>,
}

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

fn mark_read(id: &str, conversation: &str, thread: Option<String>, up_to: String) -> ClientMsg {
    ClientMsg::SlackMarkRead {
        request_id: id.into(),
        conversation: conversation.into(),
        thread_ts: thread,
        up_to_ts: up_to,
        operator_nonce: None,
    }
}

fn conversation_request(
    id: &str,
    conversation: &str,
    thread: Option<String>,
    limit: u32,
) -> ClientMsg {
    ClientMsg::SlackConversationRequest {
        request_id: id.into(),
        conversation: conversation.into(),
        thread_ts: thread,
        before: None,
        limit,
        operator_nonce: None,
    }
}

/// Send a verb and read until its `slack_result`.
async fn ask(conn: &mut Conn, verb: ClientMsg, id: &str) -> Answer {
    conn.send(&verb).await;
    let frame = conn
        .next_matching(
            "the slack_result",
            |m| matches!(m, ServerMsg::SlackResult { request_id, .. } if request_id == id),
        )
        .await;
    match frame {
        ServerMsg::SlackResult {
            op,
            ok,
            reason,
            scopes,
            ..
        } => Answer {
            op,
            ok,
            reason,
            scopes,
        },
        other => panic!("not a slack_result: {other:?}"),
    }
}

/// Send a conversation request and read the `slack_conversation` answer.
async fn read_conversation(
    conn: &mut Conn,
    conversation: &str,
    thread: Option<String>,
    limit: u32,
) -> ConversationFrame {
    let id = request_id();
    conn.send(&conversation_request(&id, conversation, thread, limit))
        .await;
    let frame = conn
        .next_matching(
            "the slack_conversation",
            |m| matches!(m, ServerMsg::SlackConversation { request_id, .. } if *request_id == id),
        )
        .await;
    match frame {
        ServerMsg::SlackConversation {
            conversation,
            thread_ts,
            messages,
            has_more,
            newest_shown_ts,
            ..
        } => ConversationFrame {
            conversation,
            thread_ts,
            messages,
            has_more,
            newest_shown_ts,
        },
        other => panic!("not a slack_conversation: {other:?}"),
    }
}

struct ConversationFrame {
    conversation: String,
    thread_ts: Option<String>,
    messages: Vec<nostromo::data::slack::wire::SlackMessageWire>,
    has_more: bool,
    newest_shown_ts: Option<nostromo::data::slack::model::Ts>,
}

async fn app(rig: &Rig) -> Conn {
    rig.unix(vec![Topic::Fred], true).await
}

async fn other_local(rig: &Rig) -> Conn {
    rig.unix(vec![Topic::Fred], false).await
}

/// A signed-out world on `fake`, with the daemon's front end beside it.
async fn signed_out_world(fake: FakeSlack) -> (SlackWorld, Rig) {
    let mut w = SlackWorld::build(fake, Setup::here()).await;
    let rig = Rig::new().await;
    w.forward_state_to(rig.server.tx.clone());
    (w, rig)
}

/// A world whose sign-in is already stored and read.
async fn signed_in_world(fake: FakeSlack) -> (SlackWorld, Rig) {
    let mut w = SlackWorld::build(fake, Setup::signed_in()).await;
    let rig = Rig::new().await;
    w.forward_state_to(rig.server.tx.clone());
    w.settled().await;
    (w, rig)
}

fn record_states(w: &SlackWorld) -> Arc<Mutex<Vec<FredSourceState>>> {
    let seen = Arc::new(Mutex::new(vec![w.state()]));
    let mut rx = w.service.view_rx();
    let log = seen.clone();
    tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            let state = rx.borrow_and_update().input.status.state;
            let mut log = log.lock().unwrap();
            if log.last() != Some(&state) {
                log.push(state);
            }
        }
    });
    seen
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. Sign-in is the Mac app's
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn signing_in_from_the_mac_app_saves_the_sign_in_and_the_source_catches_up_to_checked() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_out_world(fake).await;
    let mut app = app(&rig).await;
    assert_eq!(w.state(), FredSourceState::NotSetUp, "control: nothing yet");
    assert!(w.store.saved().is_none(), "control: nothing stored");
    let states = record_states(&w);

    let id = request_id();
    let answer = ask(
        &mut app,
        sign_in(&id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN)),
        &id,
    )
    .await;
    assert!(answer.ok, "{answer:?}");
    assert_eq!(answer.op, SlackOp::SignIn);
    assert_eq!(answer.reason, None);
    assert!(answer.scopes.is_empty());

    w.settled().await;
    let seen = states.lock().unwrap().clone();
    let catching = seen
        .iter()
        .position(|s| *s == FredSourceState::CatchingUp)
        .unwrap_or_else(|| panic!("the source never said catching_up: {seen:?}"));
    let checked = seen
        .iter()
        .position(|s| matches!(s, FredSourceState::Checked | FredSourceState::Live))
        .unwrap_or_else(|| panic!("the source never said checked: {seen:?}"));
    assert!(catching < checked, "catching up, then checked: {seen:?}");

    // Saved, both tokens, with the account ids Slack gave.
    let saved = w.store.saved().expect("the sign-in is stored");
    assert_eq!(saved.user_token.expose(), FAKE_USER_TOKEN);
    assert_eq!(
        saved.app_token.as_ref().map(|t| t.expose()),
        Some(FAKE_APP_TOKEN)
    );
    assert_eq!(saved.team_id, "T0FAKE");
    assert_eq!(saved.user_id, "U0ME");
    assert!(
        w.fake.violations().is_empty(),
        "a token travelled outside the bearer header: {:?}",
        w.fake.violations()
    );

    // The app is told, on the wire, with the workspace and the conversations.
    let frame = app
        .next_matching("a slack_state that says checked", |m| {
            matches!(m, ServerMsg::SlackState { status, .. }
                if matches!(status.state, FredSourceState::Checked | FredSourceState::Live))
        })
        .await;
    let ServerMsg::SlackState {
        status,
        workspace,
        me,
        elsewhere_host,
        mark_read_available,
        conversations,
    } = frame
    else {
        unreachable!()
    };
    assert_eq!(status.source, FredSourceKind::Slack);
    assert_eq!(status.reason, None);
    assert_eq!(workspace.expect("the workspace").name, "Fake Team");
    assert_eq!(me.expect("who he is").user_id, "U0ME");
    assert_eq!(elsewhere_host, None);
    assert!(mark_read_available, "the fake grants the write scopes");
    let mut ids: Vec<&str> = conversations.iter().map(|c| c.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["C1", "D1"]);

    // The answer to the sign-in did not echo a token.
    for raw in &app.raw {
        assert!(
            !raw.contains(FAKE_USER_TOKEN) && !raw.contains(FAKE_APP_TOKEN),
            "a frame carried a token: {raw}"
        );
    }
}

#[tokio::test]
async fn another_local_process_is_refused_every_slack_verb_and_nothing_happens() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_out_world(fake).await;
    let mut other = other_local(&rig).await;

    type Verb = fn(&str) -> ClientMsg;
    let cases: Vec<(&str, Verb, SlackOp)> = vec![
        (
            "slack_sign_in",
            |id| sign_in(id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN)),
            SlackOp::SignIn,
        ),
        ("slack_sign_out", |id| sign_out(id), SlackOp::SignOut),
        (
            "slack_mark_read",
            |id| mark_read(id, "C1", None, ts(2)),
            SlackOp::MarkRead,
        ),
        (
            "slack_conversation_request",
            |id| conversation_request(id, "C1", None, 20),
            SlackOp::Conversation,
        ),
    ];
    for (what, verb, op) in cases {
        let id = request_id();
        let answer = ask(&mut other, verb(&id), &id).await;
        assert!(!answer.ok, "{what}: {answer:?}");
        assert_eq!(answer.op, op, "{what}");
        assert_eq!(
            answer.reason,
            Some(SlackRefusal::NotOperatorApp),
            "{what}: {answer:?}"
        );
        assert!(answer.scopes.is_empty(), "{what}");
    }

    assert!(w.store.saved().is_none(), "nothing was saved");
    assert_eq!(w.requests_seen(), 0, "Slack was never asked anything");
    assert_eq!(w.state(), FredSourceState::NotSetUp);
}

#[tokio::test]
async fn the_mac_app_is_the_only_one_a_slack_sign_in_acts_for_even_when_both_are_connected() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_out_world(fake).await;
    let mut other = other_local(&rig).await;
    let mut app = app(&rig).await;

    let id = request_id();
    let refused = ask(&mut other, sign_in(&id, FAKE_USER_TOKEN, None), &id).await;
    assert_eq!(refused.reason, Some(SlackRefusal::NotOperatorApp));
    assert!(w.store.saved().is_none());

    let id = request_id();
    let answered = ask(&mut app, sign_in(&id, FAKE_USER_TOKEN, None), &id).await;
    assert!(answered.ok, "{answered:?}");
    assert!(w.store.saved().is_some());
    w.settled().await;
}

/// `verb` carrying `nonce` as its `operator_nonce`.
fn with_nonce(verb: ClientMsg, nonce: Option<&str>) -> ClientMsg {
    let mut value = serde_json::to_value(&verb).unwrap();
    match nonce {
        Some(n) => value["operator_nonce"] = json!(n),
        None => {
            value.as_object_mut().unwrap().remove("operator_nonce");
        }
    }
    serde_json::from_value(value).unwrap()
}

/// The four verbs, each as a closure over its request id.
type Verb = (&'static str, fn(&str) -> ClientMsg, SlackOp);

fn every_verb() -> Vec<Verb> {
    vec![
        (
            "slack_sign_in",
            |id| sign_in(id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN)),
            SlackOp::SignIn,
        ),
        ("slack_sign_out", |id| sign_out(id), SlackOp::SignOut),
        (
            "slack_mark_read",
            |id| mark_read(id, "C1", None, ts(2)),
            SlackOp::MarkRead,
        ),
        (
            "slack_conversation_request",
            |id| conversation_request(id, "C1", None, 20),
            SlackOp::Conversation,
        ),
    ]
}

/// A verb the Mac app's own connection sends without, or with the wrong,
/// `operator_nonce` is refused as if from another process, and nothing happens:
/// Slack is never asked, the Keychain is untouched, no row changes.
#[tokio::test]
async fn a_slack_verb_without_this_connections_nonce_is_refused_with_no_side_effect() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;
    let another_app = self::app(&rig).await;
    let stored = w.store.saved();
    assert!(stored.is_some());
    let own = app.operator_nonce().expect("the app's Welcome has a nonce");
    let theirs = another_app.operator_nonce().expect("a nonce");
    assert_ne!(own, theirs);
    let rows = slack_rows_of(&w);
    let before = w.requests_seen();

    let nonces: Vec<(&str, Option<String>)> = vec![
        ("no nonce", None),
        ("a wrong nonce", Some("not-the-nonce".to_string())),
        ("an empty nonce", Some(String::new())),
        ("another connection's nonce", Some(theirs.clone())),
    ];
    for (what, verb, op) in every_verb() {
        for (case, nonce) in &nonces {
            let id = request_id();
            app.send_verbatim(&with_nonce(verb(&id), nonce.as_deref()))
                .await;
            let frame = app
                .next_matching(
                    "the refusal",
                    |m| matches!(m, ServerMsg::SlackResult { request_id, .. } if *request_id == id),
                )
                .await;
            let ServerMsg::SlackResult {
                op: got,
                ok,
                reason,
                ..
            } = frame
            else {
                unreachable!()
            };
            assert!(!ok, "{what} with {case}");
            assert_eq!(got, op, "{what} with {case}");
            assert_eq!(
                reason,
                Some(SlackRefusal::NotOperatorApp),
                "{what} with {case}"
            );
        }
    }
    assert_eq!(w.requests_seen(), before, "Slack was never asked anything");
    assert_eq!(w.fake.requests("auth.revoke"), 0);
    assert_eq!(w.fake.requests("conversations.mark"), 0);
    assert!(w.store.saved() == stored, "the Keychain is untouched");
    assert_eq!(slack_rows_of(&w), rows);
    assert_eq!(w.state(), FredSourceState::Checked);
    // The nonce is not a bearer of the answer: the refused frames carried
    // no conversation either.
    assert!(app
        .take_all()
        .iter()
        .all(|m| !matches!(m, ServerMsg::SlackConversation { .. })));

    // The connection's own nonce is accepted: the same verbs now act.
    let id = request_id();
    app.send_verbatim(&with_nonce(mark_read(&id, "C1", None, ts(2)), Some(&own)))
        .await;
    let answered = app
        .next_matching(
            "the answer",
            |m| matches!(m, ServerMsg::SlackResult { request_id, .. } if *request_id == id),
        )
        .await;
    assert!(matches!(answered, ServerMsg::SlackResult { ok: true, .. }));
    let id = request_id();
    app.send_verbatim(&with_nonce(
        conversation_request(&id, "C1", None, 20),
        Some(&own),
    ))
    .await;
    app.next_matching(
        "the conversation",
        |m| matches!(m, ServerMsg::SlackConversation { request_id, .. } if *request_id == id),
    )
    .await;
    let id = request_id();
    app.send_verbatim(&with_nonce(sign_out(&id), Some(&own)))
        .await;
    let out = app
        .next_matching(
            "the sign-out",
            |m| matches!(m, ServerMsg::SlackResult { request_id, .. } if *request_id == id),
        )
        .await;
    assert!(matches!(out, ServerMsg::SlackResult { ok: true, .. }));
    assert!(w.store.saved().is_none());
}

/// A sign-in the app's connection sends with a wrong nonce saves nothing.
#[tokio::test]
async fn a_slack_sign_in_with_the_wrong_nonce_saves_nothing_and_the_right_one_signs_in() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_out_world(fake).await;
    let mut app = app(&rig).await;
    let own = app.operator_nonce().unwrap();

    let id = request_id();
    app.send_verbatim(&with_nonce(
        sign_in(&id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN)),
        Some("wrong"),
    ))
    .await;
    app.next_matching(
        "the refusal",
        |m| matches!(m, ServerMsg::SlackResult { request_id, ok: false, .. } if *request_id == id),
    )
    .await;
    assert!(w.store.saved().is_none());
    assert_eq!(w.requests_seen(), 0);
    assert_eq!(w.state(), FredSourceState::NotSetUp);

    let id = request_id();
    app.send_verbatim(&with_nonce(sign_in(&id, FAKE_USER_TOKEN, None), Some(&own)))
        .await;
    app.next_matching(
        "the sign-in",
        |m| matches!(m, ServerMsg::SlackResult { request_id, ok: true, .. } if *request_id == id),
    )
    .await;
    assert!(w.store.saved().is_some());
    w.settled().await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. What a sign-in is refused for
// ═════════════════════════════════════════════════════════════════════════════

async fn refused_sign_in(
    setup: Setup,
    tweak: impl FnOnce(&FakeSlack),
    user: &str,
    app_token: Option<&str>,
) -> (Answer, SlackWorld, Rig) {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    tweak(&fake);
    let mut w = SlackWorld::build(fake, setup).await;
    let rig = Rig::new().await;
    w.forward_state_to(rig.server.tx.clone());
    let mut app = app(&rig).await;
    let id = request_id();
    let answer = ask(&mut app, sign_in(&id, user, app_token), &id).await;
    (answer, w, rig)
}

#[tokio::test]
async fn a_token_without_the_right_prefix_is_refused_before_slack_is_asked() {
    for (user, app_token) in [
        ("bogus-FAKE-SECRET-MARKER", None),
        ("xoxb-FAKE-SECRET-MARKER-bot", None),
        ("", None),
        (FAKE_USER_TOKEN, Some("xoxb-FAKE-SECRET-MARKER-wrong-kind")),
    ] {
        let (answer, w, _rig) = refused_sign_in(Setup::here(), |_| {}, user, app_token).await;
        assert!(!answer.ok, "{user:?} {app_token:?}: {answer:?}");
        assert_eq!(answer.op, SlackOp::SignIn);
        assert_eq!(
            answer.reason,
            Some(SlackRefusal::BadTokenFormat),
            "{user:?} {app_token:?}"
        );
        assert_eq!(w.requests_seen(), 0, "Slack was asked about {user:?}");
        assert!(w.store.saved().is_none());
        assert_eq!(w.state(), FredSourceState::NotSetUp);
    }
}

#[tokio::test]
async fn a_token_slack_does_not_accept_is_refused_and_nothing_is_saved() {
    {
        let (answer, w, _rig) = refused_sign_in(
            Setup::here(),
            |_| {},
            "xoxp-FAKE-SECRET-MARKER-not-the-real-one",
            None,
        )
        .await;
        assert!(!answer.ok);
        assert_eq!(answer.reason, Some(SlackRefusal::AuthFailed), "{answer:?}");
        assert!(w.store.saved().is_none());
        assert_eq!(w.state(), FredSourceState::NotSetUp);
    }

    // A good user token with a wrong app token is refused too.
    let (answer, w, _rig) = refused_sign_in(
        Setup::here(),
        |_| {},
        FAKE_USER_TOKEN,
        Some("xapp-FAKE-SECRET-MARKER-not-the-real-one"),
    )
    .await;
    assert!(!answer.ok);
    assert_eq!(answer.reason, Some(SlackRefusal::AuthFailed), "{answer:?}");
    assert!(w.store.saved().is_none());
}

#[tokio::test]
async fn a_sign_in_with_a_write_scope_beyond_mark_reads_four_is_refused_naming_the_scope() {
    let (answer, w, _rig) = refused_sign_in(
        Setup::here(),
        |fake| fake.with(|w| w.scopes.push("chat:write".into())),
        FAKE_USER_TOKEN,
        None,
    )
    .await;
    assert!(!answer.ok);
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::UnexpectedWriteScopes),
        "{answer:?}"
    );
    assert_eq!(answer.scopes, ["chat:write"]);
    assert!(w.store.saved().is_none(), "a refused sign-in is not kept");
    assert_eq!(w.state(), FredSourceState::NotSetUp);
}

#[tokio::test]
async fn a_sign_in_missing_a_read_scope_is_refused_naming_the_scope() {
    let (answer, w, _rig) = refused_sign_in(
        Setup::here(),
        |fake| fake.with(|w| w.scopes.retain(|s| s != "im:history")),
        FAKE_USER_TOKEN,
        None,
    )
    .await;
    assert!(!answer.ok);
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::MissingScopes),
        "{answer:?}"
    );
    assert_eq!(answer.scopes, ["im:history"]);
    assert!(w.store.saved().is_none());
    assert_eq!(w.state(), FredSourceState::NotSetUp);
}

#[tokio::test]
async fn a_keychain_that_refuses_the_save_is_reported_and_the_source_stays_not_set_up() {
    let (answer, w, _rig) =
        refused_sign_in(Setup::here().deny_save(), |_| {}, FAKE_USER_TOKEN, None).await;
    assert!(!answer.ok);
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::KeychainDenied),
        "{answer:?}"
    );
    assert!(w.store.saved().is_none());
    assert!(
        w.fake.requests("auth.test") >= 1,
        "control: the token was checked first"
    );
    assert_eq!(w.state(), FredSourceState::NotSetUp);
}

#[tokio::test]
async fn a_read_only_sign_in_is_accepted_and_reads_slack_without_offering_mark_read() {
    let (answer, w, rig) = refused_sign_in(
        Setup::here(),
        |fake| fake.with(|w| w.scopes.retain(|s| !s.ends_with(":write"))),
        FAKE_USER_TOKEN,
        Some(FAKE_APP_TOKEN),
    )
    .await;
    assert!(answer.ok, "write scopes are never required: {answer:?}");
    w.settled().await;
    assert!(w.store.saved().is_some());
    assert!(!w.service.state().mark_read_available);

    let mut app = app(&rig).await;
    let frame = app
        .next_matching("a slack_state for the read-only sign-in", |m| {
            matches!(m, ServerMsg::SlackState { status, .. }
                if status.state == FredSourceState::Checked)
        })
        .await;
    let ServerMsg::SlackState {
        mark_read_available,
        conversations,
        ..
    } = frame
    else {
        unreachable!()
    };
    assert!(!mark_read_available);
    assert_eq!(conversations.len(), 2);
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. Reading a conversation
// ═════════════════════════════════════════════════════════════════════════════

/// Every kind of segment Slack's text can render to.
const RICH_TEXT: &str = "plain <@U0OTHER> <!subteam^S0GRP|@oncall> <#C9|secret-marker-channel> \
<https://example.test/x|a label> :tada: :partyparrot: `inline code` ```pre block``` \
*bold* _italic_ ~strike~";

/// An unread channel with a rich message, an edited one, one with files and a
/// thread (parent at 4, replies at 5 and 6).
fn seed_rich_channel(fake: &FakeSlack) {
    fake.with(|w| {
        w.users.push(("U0OTHER".into(), "Olive Other".into()));
        w.usergroups.push(FakeUserGroup {
            id: "S0GRP".into(),
            handle: "oncall".into(),
            users: vec!["U0ME".into()],
        });
    });
    let rich = msg(1, "U0PEER", RICH_TEXT);
    let mut edited = msg(2, "U0OTHER", "an edited note");
    edited.edited = true;
    let mut files = msg(3, "U0PEER", "see attached");
    files.files = vec![
        ("SECRET-MARKER-report.pdf".into(), "pdf".into()),
        ("diagram.png".into(), "png".into()),
    ];
    let parent = msg(4, "U0OTHER", "thread parent");
    let r1 = msg(5, "U0PEER", "reply one").reply_to(&ts(4));
    let r2 = msg(6, "U0OTHER", "reply two").reply_to(&ts(4));
    seed(
        fake,
        "C9",
        ConvKind::Public,
        "secret-marker-channel",
        vec![rich, edited, files, parent, r1, r2],
        &ts(0),
    );
}

/// Every segment object, at any depth, in document order.
fn flatten_segments<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(map) => {
            if map.contains_key("t") {
                out.push(v);
            }
            for child in map.values() {
                flatten_segments(child, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|i| flatten_segments(i, out)),
        _ => {}
    }
}

fn segment_kinds(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(map) => {
            if let Some(Value::String(kind)) = map.get("t") {
                out.insert(kind.clone());
            }
            for child in map.values() {
                segment_kinds(child, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|i| segment_kinds(i, out)),
        _ => {}
    }
}

#[tokio::test]
async fn a_conversation_request_returns_rendered_messages_with_every_kind_of_segment() {
    let fake = FakeSlack::start().await;
    seed_rich_channel(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;

    let frame = read_conversation(&mut app, "C9", None, 50).await;
    assert_eq!(frame.conversation, "C9");
    assert_eq!(frame.thread_ts, None);
    // The channel as a person sees it: the thread's replies are not in the
    // channel, the thread parent is, and it says how many replies it has.
    let stamps: Vec<_> = frame.messages.iter().map(|m| m.ts).collect();
    assert_eq!(stamps, [t(1), t(2), t(3), t(4)], "oldest first");
    assert_eq!(frame.newest_shown_ts, Some(t(4)));
    let parent = &frame.messages[3];
    assert_eq!(parent.reply_count, 2);
    assert_eq!(parent.thread_ts, Some(t(4)));

    let json = serde_json::to_value(&frame.messages).unwrap();
    let mut kinds = BTreeSet::new();
    segment_kinds(&json, &mut kinds);
    let want: BTreeSet<String> = [
        "text", "mention", "group", "channel", "link", "emoji", "code", "pre", "bold", "italic",
        "strike",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(kinds, want, "every segment kind the wire names is rendered");

    // Details of the rich message.
    let rich = &frame.messages[0];
    assert_eq!(rich.user_name, "Pat Peer");
    let rich_json = serde_json::to_value(&rich.segments).unwrap();
    let mut flat = Vec::new();
    flatten_segments(&rich_json, &mut flat);
    let find =
        |kind: &str| -> Vec<&Value> { flat.iter().copied().filter(|s| s["t"] == kind).collect() };
    let links = find("link");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["url"], "https://example.test/x");
    assert_eq!(links[0]["label"], "a label");
    let emoji = find("emoji");
    let tada = emoji.iter().find(|e| e["name"] == "tada").expect("tada");
    assert_eq!(
        tada["unicode"], "🎉",
        "a standard emoji carries its unicode"
    );
    let parrot = emoji
        .iter()
        .find(|e| e["name"] == "partyparrot")
        .expect("parrot");
    assert!(
        parrot.get("unicode").is_none(),
        "an emoji without unicode carries only its name: {parrot}"
    );
    assert_eq!(find("channel")[0]["name"], "secret-marker-channel");
    assert_eq!(find("group")[0]["name"], "oncall");
    assert_eq!(find("code")[0]["text"], "inline code");
    assert_eq!(find("pre")[0]["text"], "pre block");

    // The edit flag and the files, by name and type, nothing else.
    assert!(!rich.edited);
    assert!(frame.messages[1].edited);
    assert!(frame.messages[2]
        .files
        .iter()
        .any(|f| f.name == "SECRET-MARKER-report.pdf" && f.filetype == "pdf"));
    assert_eq!(frame.messages[2].files.len(), 2);
    let files_json = serde_json::to_value(&frame.messages[2].files).unwrap();
    for file in files_json.as_array().unwrap() {
        let keys: BTreeSet<&str> = file
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, BTreeSet::from(["name", "filetype"]), "{file}");
    }

    // Opening a conversation never marks it read.
    assert!(w.fake.marks().is_empty());
    assert_eq!(w.fake.requests("conversations.mark"), 0);
    let state = w.service.state();
    let row = state.conversations.iter().find(|c| c.id == "C9").unwrap();
    assert!(row.unread > 0, "it is still unread after being opened");
}

#[tokio::test]
async fn a_thread_is_read_through_its_thread_ts() {
    let fake = FakeSlack::start().await;
    seed_rich_channel(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;

    let frame = read_conversation(&mut app, "C9", Some(ts(4)), 50).await;
    assert_eq!(frame.thread_ts, Some(ts(4)));
    let stamps: Vec<_> = frame.messages.iter().map(|m| m.ts).collect();
    assert_eq!(stamps, [t(4), t(5), t(6)], "the parent, then the replies");
    assert!(frame.messages[1..]
        .iter()
        .all(|m| m.thread_ts == Some(t(4))));
    assert_eq!(frame.messages[1].user_name, "Pat Peer");
    assert_eq!(frame.messages[2].user_name, "Olive Other");
    assert_eq!(
        w.fake.requests("conversations.mark"),
        0,
        "a thread is read, not marked"
    );
}

#[tokio::test]
async fn a_limit_keeps_the_newest_messages_and_says_there_may_be_more() {
    let fake = FakeSlack::start().await;
    seed_rich_channel(&fake);
    let (_w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;

    let frame = read_conversation(&mut app, "C9", None, 2).await;
    let stamps: Vec<_> = frame.messages.iter().map(|m| m.ts).collect();
    assert_eq!(stamps, [t(3), t(4)]);
    assert!(frame.has_more);
}

#[tokio::test]
async fn asking_for_a_conversation_that_is_not_known_is_refused_not_found() {
    let fake = FakeSlack::start().await;
    seed_rich_channel(&fake);
    let (_w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;

    let id = request_id();
    let answer = ask(&mut app, conversation_request(&id, "C-NOPE", None, 20), &id).await;
    assert!(!answer.ok);
    assert_eq!(answer.op, SlackOp::Conversation);
    assert_eq!(answer.reason, Some(SlackRefusal::NotFound));
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. Mark read
// ═════════════════════════════════════════════════════════════════════════════

fn slack_rows_of(w: &SlackWorld) -> Vec<String> {
    w.needs_you_ids()
}

#[tokio::test]
async fn marking_read_with_write_scopes_tells_slack_and_the_row_leaves_needs_you() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;
    assert_eq!(
        slack_rows_of(&w).len(),
        2,
        "control: a DM row and a mention row"
    );
    assert!(w.service.state().mark_read_available);

    let id = request_id();
    let answer = ask(&mut app, mark_read(&id, "C1", None, ts(2)), &id).await;
    assert!(answer.ok, "{answer:?}");
    assert_eq!(answer.op, SlackOp::MarkRead);
    assert_eq!(w.fake.marks(), vec![("C1".to_string(), ts(2))]);

    w.wait_view("the channel row to leave Needs you", |v| {
        !v.input.rows.iter().any(|r| r.id.starts_with("slack:C1"))
    })
    .await;
    assert_eq!(slack_rows_of(&w), ["slack:D1"], "the DM is untouched");
}

#[tokio::test]
async fn marking_read_on_a_read_only_sign_in_never_asks_slack_but_the_row_still_leaves() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    fake.with(|w| w.scopes.retain(|s| !s.ends_with(":write")));
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;
    assert!(!w.service.state().mark_read_available);
    assert_eq!(slack_rows_of(&w).len(), 2);

    let id = request_id();
    let answer = ask(&mut app, mark_read(&id, "C1", None, ts(2)), &id).await;
    assert!(!answer.ok);
    assert_eq!(answer.op, SlackOp::MarkRead);
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::MarkReadUnavailable),
        "{answer:?}"
    );
    assert_eq!(
        w.fake.requests("conversations.mark"),
        0,
        "Slack was never asked"
    );
    assert!(w.fake.marks().is_empty());
    assert_eq!(
        w.fake.last_read("C1"),
        ts(1),
        "Slack's own cursor never moved"
    );

    // A Nostromo-local mark is kept: the row leaves.
    w.wait_view("the channel row to leave Needs you", |v| {
        !v.input.rows.iter().any(|r| r.id.starts_with("slack:C1"))
    })
    .await;
    assert_eq!(slack_rows_of(&w), ["slack:D1"]);
}

#[tokio::test]
async fn marking_read_beyond_the_newest_message_is_refused_and_changes_nothing() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;
    let before = slack_rows_of(&w);

    let id = request_id();
    let answer = ask(&mut app, mark_read(&id, "C1", None, ts(9_999)), &id).await;
    assert!(!answer.ok);
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::BeyondNewest),
        "{answer:?}"
    );
    assert_eq!(w.fake.requests("conversations.mark"), 0);
    assert_eq!(
        slack_rows_of(&w),
        before,
        "nothing was marked, even locally"
    );

    let id = request_id();
    let answer = ask(&mut app, mark_read(&id, "C-NOPE", None, ts(1)), &id).await;
    assert_eq!(answer.reason, Some(SlackRefusal::NotFound), "{answer:?}");

    let id = request_id();
    let answer = ask(
        &mut app,
        mark_read(&id, "C1", None, "not-a-timestamp".into()),
        &id,
    )
    .await;
    assert!(!answer.ok, "{answer:?}");
    assert_eq!(w.fake.requests("conversations.mark"), 0);
}

#[tokio::test]
async fn another_local_process_cannot_mark_anything_read() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut other = other_local(&rig).await;
    let before = slack_rows_of(&w);

    let id = request_id();
    let answer = ask(&mut other, mark_read(&id, "C1", None, ts(2)), &id).await;
    assert!(!answer.ok);
    assert_eq!(answer.op, SlackOp::MarkRead);
    assert_eq!(answer.reason, Some(SlackRefusal::NotOperatorApp));
    assert_eq!(w.fake.requests("conversations.mark"), 0);
    assert!(w.fake.marks().is_empty());
    assert_eq!(slack_rows_of(&w), before);
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. A revoked sign-in, and 6. signing out
// ═════════════════════════════════════════════════════════════════════════════

/// Mail and a meeting, read a moment ago, the way the daemon's frame builder
/// sees them beside Slack.
struct MailAndCalendar {
    mailbox: MailboxSnapshot,
    calendar: CalendarSnapshot,
    now: DateTime<Utc>,
}

impl MailAndCalendar {
    fn new() -> Self {
        let now = Utc::now();
        let read_at = now - Duration::seconds(10);
        let mailbox = MailboxSnapshot {
            generated_at: Some(read_at),
            unread_count: 1,
            items: vec![MailboxItem {
                id: "m1".into(),
                from: "Pat Lee <pat@example.test>".into(),
                subject: "Contract for review".into(),
                received_at: Some(now - Duration::minutes(4)),
                vip: true,
                ..Default::default()
            }],
            state: SourceState::Fresh,
            updated_at: Some(read_at),
            ..Default::default()
        };
        let calendar = CalendarSnapshot {
            events: vec![CalendarEvent {
                id: "e1".into(),
                start: Some(now + Duration::minutes(5)),
                end: Some(now + Duration::minutes(35)),
                title: "Team standup".into(),
                status: "accepted".into(),
                response_status: "accepted".into(),
                ..Default::default()
            }],
            sweater: "amber".into(),
            generated_at: Some(read_at),
            state: SourceState::Fresh,
            updated_at: Some(read_at),
            ..Default::default()
        };
        Self {
            mailbox,
            calendar,
            now,
        }
    }

    /// What the daemon's `fred_state` frame carries for these and `w`'s Slack.
    fn fred_state(&self, w: &SlackWorld) -> (Vec<NeedsYouRow>, Vec<FredSourceStatus>) {
        let slack = w.service.needs_you_input();
        let (list, sources) = needs_you_with_slack(
            &SourceInputs {
                mailbox: Some(&self.mailbox),
                calendar: Some(&self.calendar),
            },
            Some(&slack),
            self.now,
            &WakeFlags::default(),
            &Freshness::default(),
        );
        (list.rows, sources)
    }
}

fn not_slack<T: Clone>(items: &[T], of: impl Fn(&T) -> FredSourceKind) -> Vec<T> {
    items
        .iter()
        .filter(|i| of(i) != FredSourceKind::Slack)
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_revoked_sign_in_signs_slack_out_within_a_minute_and_leaves_mail_and_calendar_alone() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;
    let fred = MailAndCalendar::new();

    let (rows_before, sources_before) = fred.fred_state(&w);
    assert!(
        rows_before
            .iter()
            .any(|r| r.source == FredSourceKind::Slack),
        "control: Slack rows are in Needs you: {rows_before:?}"
    );
    assert_eq!(w.service.state().conversations.len(), 2, "control");

    w.fake.revoke();
    w.advance(60).await;
    w.wait_view("slack to be signed out", |v| {
        v.input.status.state == FredSourceState::SignedOut
    })
    .await;

    let state = w.service.state();
    assert_eq!(state.status.state, FredSourceState::SignedOut);
    assert_eq!(state.status.reason, Some(FredStateReason::SignInEnded));
    assert!(state.conversations.is_empty(), "no content survives");
    assert!(w.service.needs_you_input().rows.is_empty());

    // The wire says so, with the closed reason.
    let frame = app
        .next_matching("a signed-out slack_state", |m| {
            matches!(m, ServerMsg::SlackState { status, .. }
                if status.state == FredSourceState::SignedOut)
        })
        .await;
    let json = serde_json::to_value(&frame).unwrap();
    assert_eq!(json["type"], "slack_state");
    assert_eq!(json["status"]["state"], "signed_out");
    assert_eq!(json["status"]["reason"], "sign_in_ended");
    assert!(
        json["conversations"]
            .as_array()
            .is_none_or(|c| c.is_empty()),
        "{json}"
    );

    // Slack's rows are gone from Needs you; mail and the meeting are as they were.
    let (rows_after, sources_after) = fred.fred_state(&w);
    assert!(
        rows_after.iter().all(|r| r.source != FredSourceKind::Slack),
        "{rows_after:?}"
    );
    assert_eq!(
        not_slack(&rows_after, |r| r.source),
        not_slack(&rows_before, |r| r.source),
        "mail and calendar rows changed"
    );
    assert!(!not_slack(&rows_after, |r| r.source).is_empty(), "control");
    assert_eq!(
        not_slack(&sources_after, |s| s.source),
        not_slack(&sources_before, |s| s.source),
        "mail and calendar source statuses changed"
    );
    let slack_status = sources_after
        .iter()
        .find(|s| s.source == FredSourceKind::Slack)
        .expect("Slack is still listed as a source");
    assert_eq!(slack_status.state, FredSourceState::SignedOut);
    assert_eq!(slack_status.reason, Some(FredStateReason::SignInEnded));

    // And no conversation can be read any more.
    let id = request_id();
    let answer = ask(&mut app, conversation_request(&id, "C1", None, 20), &id).await;
    assert!(!answer.ok);
    assert_eq!(answer.reason, Some(SlackRefusal::NotSignedIn), "{answer:?}");
}

#[tokio::test]
async fn signing_out_revokes_at_slack_empties_the_store_and_forgets_everything() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut app = app(&rig).await;
    let fred = MailAndCalendar::new();
    let (rows_before, sources_before) = fred.fred_state(&w);
    assert!(w.store.saved().is_some(), "control");
    assert!(rows_before
        .iter()
        .any(|r| r.source == FredSourceKind::Slack));

    let id = request_id();
    let answer = ask(&mut app, sign_out(&id), &id).await;
    assert!(answer.ok, "{answer:?}");
    assert_eq!(answer.op, SlackOp::SignOut);

    assert!(w.fake.revoked_at_slack(), "auth.revoke reached Slack");
    assert_eq!(w.fake.requests("auth.revoke"), 1);
    assert!(w.store.saved().is_none(), "the Keychain item is gone");

    let frame = app
        .next_matching("a slack_state that says not set up", |m| {
            matches!(m, ServerMsg::SlackState { status, .. }
                if status.state == FredSourceState::NotSetUp)
        })
        .await;
    let ServerMsg::SlackState {
        workspace,
        me,
        conversations,
        mark_read_available,
        ..
    } = frame
    else {
        unreachable!()
    };
    assert!(workspace.is_none() && me.is_none());
    assert!(conversations.is_empty());
    assert!(!mark_read_available);
    assert!(w.service.needs_you_input().rows.is_empty());

    let (rows_after, sources_after) = fred.fred_state(&w);
    assert!(rows_after.iter().all(|r| r.source != FredSourceKind::Slack));
    assert_eq!(
        not_slack(&rows_after, |r| r.source),
        not_slack(&rows_before, |r| r.source)
    );
    assert_eq!(
        not_slack(&sources_after, |s| s.source),
        not_slack(&sources_before, |s| s.source)
    );

    // A conversation can no longer be read.
    let id = request_id();
    let answer = ask(&mut app, conversation_request(&id, "C1", None, 20), &id).await;
    assert_eq!(answer.reason, Some(SlackRefusal::NotSignedIn), "{answer:?}");
}

#[tokio::test]
async fn another_local_process_cannot_sign_out() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let mut other = other_local(&rig).await;

    let id = request_id();
    let answer = ask(&mut other, sign_out(&id), &id).await;
    assert_eq!(answer.reason, Some(SlackRefusal::NotOperatorApp));
    assert_eq!(w.fake.requests("auth.revoke"), 0);
    assert!(w.store.saved().is_some(), "the sign-in is still stored");
    assert_eq!(w.state(), FredSourceState::Checked);
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. A host that does not hold Slack
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_host_configured_to_leave_slack_elsewhere_says_where_and_refuses_everything() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let mut w = SlackWorld::build(fake, Setup::elsewhere("other")).await;
    let rig = Rig::new().await;
    w.forward_state_to(rig.server.tx.clone());
    let mut app = app(&rig).await;

    assert!(
        w.service.commands().is_none(),
        "no source runs on a host that does not hold Slack"
    );
    assert_eq!(
        w.service.hosting(),
        &SlackHosting::Elsewhere("other".into())
    );

    // The state, from this host's own configuration.
    let frame = app
        .next_matching("a slack_state", |m| {
            matches!(m, ServerMsg::SlackState { .. })
        })
        .await;
    let json = serde_json::to_value(&frame).unwrap();
    assert_eq!(json["status"]["source"], "slack");
    assert_eq!(json["status"]["state"], "not_set_up");
    assert_eq!(json["status"]["reason"], "elsewhere");
    assert_eq!(json["elsewhere_host"], "other");
    assert!(json["conversations"]
        .as_array()
        .is_none_or(|c| c.is_empty()));
    assert!(json.get("workspace").is_none());

    // Fred's frame still lists the source and never a row.
    let fred = MailAndCalendar::new();
    let (rows, sources) = fred.fred_state(&w);
    assert!(rows.iter().all(|r| r.source != FredSourceKind::Slack));
    let slack = sources
        .iter()
        .find(|s| s.source == FredSourceKind::Slack)
        .expect("a host that does not run Slack still lists the source");
    assert_eq!(slack.state, FredSourceState::NotSetUp);
    assert_eq!(slack.reason, Some(FredStateReason::Elsewhere));

    // Every verb is refused as an unsupported host, from the Mac app too.
    let id = request_id();
    let answer = ask(
        &mut app,
        sign_in(&id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN)),
        &id,
    )
    .await;
    assert!(!answer.ok);
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::UnsupportedHost),
        "{answer:?}"
    );
    let id = request_id();
    let answer = ask(&mut app, conversation_request(&id, "C1", None, 20), &id).await;
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::UnsupportedHost),
        "{answer:?}"
    );
    let id = request_id();
    let answer = ask(&mut app, mark_read(&id, "C1", None, ts(2)), &id).await;
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::UnsupportedHost),
        "{answer:?}"
    );
    let id = request_id();
    let answer = ask(&mut app, sign_out(&id), &id).await;
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::UnsupportedHost),
        "{answer:?}"
    );

    assert!(w.store.saved().is_none());
    assert_eq!(w.requests_seen(), 0, "this host never calls Slack");
}

#[tokio::test]
async fn a_host_without_a_keychain_says_unsupported_and_refuses_sign_in() {
    let fake = FakeSlack::start().await;
    let mut w = SlackWorld::build(fake, Setup::unsupported()).await;
    let rig = Rig::new().await;
    w.forward_state_to(rig.server.tx.clone());
    let mut app = app(&rig).await;

    let frame = app
        .next_matching("a slack_state", |m| {
            matches!(m, ServerMsg::SlackState { .. })
        })
        .await;
    let json = serde_json::to_value(&frame).unwrap();
    assert_eq!(json["status"]["state"], "not_set_up");
    assert_eq!(json["status"]["reason"], "unsupported");
    assert!(json.get("elsewhere_host").is_none(), "{json}");

    let id = request_id();
    let answer = ask(&mut app, sign_in(&id, FAKE_USER_TOKEN, None), &id).await;
    assert!(!answer.ok);
    assert_eq!(
        answer.reason,
        Some(SlackRefusal::UnsupportedHost),
        "{answer:?}"
    );
    assert!(w.store.saved().is_none());
    assert_eq!(w.requests_seen(), 0);
}

// ── the configuration key ────────────────────────────────────────────────────

fn config(src: &str) -> Config {
    toml::from_str::<Config>(src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

#[test]
fn slack_host_in_the_fred_section_names_the_host_that_holds_slack() {
    let (host, warnings) = config("[agents.fred]\nslack_host = \"kobe\"\n").resolve_slack_host();
    assert_eq!(host.as_deref(), Some("kobe"));
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn without_a_slack_host_any_mac_may_hold_slack() {
    for src in [
        "",
        "[agents.fred]\n",
        "[agents.huey]\nslack_host = \"kobe\"\n",
    ] {
        let (host, warnings) = config(src).resolve_slack_host();
        assert_eq!(host, None, "{src:?}");
        assert!(warnings.is_empty(), "{src:?}: {warnings:?}");
    }
}

#[test]
fn an_invalid_slack_host_is_ignored_with_a_warning_that_never_repeats_the_value() {
    for bad in [
        "SECRET-MARKER-Bad Host!",
        "Kobe",
        "ko be",
        "-kobe",
        "a-name-that-is-far-too-long",
        "",
    ] {
        let (host, warnings) =
            config(&format!("[agents.fred]\nslack_host = \"{bad}\"\n")).resolve_slack_host();
        assert_eq!(host, None, "{bad:?}");
        assert_eq!(warnings.len(), 1, "{bad:?}: {warnings:?}");
        assert!(
            warnings[0].contains("slack_host"),
            "the warning names the key: {warnings:?}"
        );
        if !bad.is_empty() {
            assert!(
                !warnings[0].contains(bad),
                "the warning repeated the value: {warnings:?}"
            );
        }
    }
    // Not a string at all.
    let (host, warnings) = config("[agents.fred]\nslack_host = 5\n").resolve_slack_host();
    assert_eq!(host, None);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. Who is sent what
// ═════════════════════════════════════════════════════════════════════════════

fn planted_state() -> ServerMsg {
    serde_json::from_value(json!({
        "type": "slack_state",
        "status": {"source": "slack", "state": "checked", "has_data": true},
        "workspace": {"name": "SECRET-MARKER-workspace", "domain": "secret-marker-domain", "team_id": "T0FAKE"},
        "me": {"user_id": "U0ME", "name": "SECRET-MARKER-me"},
        "mark_read_available": true,
        "conversations": [{
            "id": "C1", "kind": "public", "name": "secret-marker-channel",
            "unread": 1, "mentions": 0, "section": "unread"
        }]
    }))
    .unwrap()
}

fn planted_conversation() -> ServerMsg {
    serde_json::from_value(json!({
        "type": "slack_conversation",
        "request_id": "stray",
        "conversation": "C1",
        "messages": [{
            "ts": rig::ts(1), "user_name": "SECRET-MARKER-person",
            "at": "2030-01-01T00:00:01Z",
            "segments": [{"t": "text", "text": "SECRET-MARKER-text"}],
            "files": [{"name": "SECRET-MARKER-file.pdf", "filetype": "pdf"}]
        }],
        "has_more": false
    }))
    .unwrap()
}

#[tokio::test]
async fn slack_state_and_conversations_reach_the_mac_app_and_no_other_local_process() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let mut w = SlackWorld::build(fake, Setup::signed_in()).await;
    let rig = Rig::new().await;
    // Both connect first, so what they are sent from here on is live traffic
    // (what a late subscriber is replayed is the next tests').
    let mut app = app(&rig).await;
    let mut other = other_local(&rig).await;
    w.forward_state_to(rig.server.tx.clone());
    w.settled().await;

    // The source's own state frames come from the forwarder; add the planted
    // ones and a control frame behind them.
    rig.server.broadcast(planted_state());
    rig.server.broadcast(planted_conversation());
    rig.server.broadcast(ServerMsg::Pong);
    app.next_matching("the control frame", |m| matches!(m, ServerMsg::Pong))
        .await;
    other
        .next_matching("the control frame", |m| matches!(m, ServerMsg::Pong))
        .await;

    // The app got them (control: this is not vacuous).
    let app_frames = app.take_all();
    assert!(
        app_frames
            .iter()
            .any(|m| matches!(m, ServerMsg::SlackState { .. })),
        "the Mac app is sent slack_state"
    );
    assert!(
        app_frames
            .iter()
            .any(|m| matches!(m, ServerMsg::SlackConversation { .. })),
        "the Mac app is sent slack_conversation"
    );

    // The other local process got neither, nor any of their text.
    let other_frames = other.take_all();
    assert!(
        !other_frames.iter().any(|m| matches!(
            m,
            ServerMsg::SlackState { .. } | ServerMsg::SlackConversation { .. }
        )),
        "{other_frames:?}"
    );
    for raw in &other.raw {
        assert!(
            !raw.to_lowercase().contains("secret-marker"),
            "another local process saw Slack content: {raw}"
        );
    }
}

/// A `fred_state` with one row each of mail, Slack and a meeting; the Slack
/// row's title and sender carry a marker.
fn planted_fred_state() -> ServerMsg {
    use nostromo::data::fred_needs_you::{NeedsYouKind, NeedsYouSnapshot, NeedsYouSummary};
    let row = |id: &str, source, kind, title: &str, from: Option<&str>| NeedsYouRow {
        id: id.into(),
        source,
        kind,
        title: title.into(),
        from: from.map(str::to_owned),
        at: None,
        account: None,
        web_link: None,
        join_url: None,
        dimmed: false,
    };
    ServerMsg::FredState {
        mailbox: Default::default(),
        calendar: Default::default(),
        needs_you: Some(NeedsYouSnapshot {
            rows: vec![
                row(
                    "mail:m1",
                    FredSourceKind::Mail,
                    NeedsYouKind::UnreadMail,
                    "mail-subject",
                    None,
                ),
                row(
                    "slack:C1:1",
                    FredSourceKind::Slack,
                    NeedsYouKind::SlackDm,
                    "SECRET-MARKER-message",
                    Some("SECRET-MARKER-sender"),
                ),
                row(
                    "meeting:e1",
                    FredSourceKind::Calendar,
                    NeedsYouKind::MeetingSoon,
                    "standup",
                    None,
                ),
            ],
            count: 3,
            summary: NeedsYouSummary::HasItems,
            worst: None,
        }),
        sources: Vec::new(),
    }
}

fn row_ids(m: &ServerMsg) -> Vec<String> {
    match m {
        ServerMsg::FredState { needs_you, .. } => needs_you
            .as_ref()
            .map(|n| n.rows.iter().map(|r| r.id.clone()).collect())
            .unwrap_or_default(),
        other => panic!("not a fred_state: {other:?}"),
    }
}

/// The `fred_state` frames among `frames`.
fn fred_states(frames: &[ServerMsg]) -> Vec<&ServerMsg> {
    frames
        .iter()
        .filter(|m| matches!(m, ServerMsg::FredState { .. }))
        .collect()
}

/// A world whose state has already been broadcast and retained.
async fn world_with_retained_state() -> (SlackWorld, Rig) {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (w, rig) = signed_in_world(fake).await;
    rig.server.broadcast(planted_state());
    rig.server.broadcast(planted_fred_state());
    // Until the retained-frame cache has observed both broadcasts: a Mac app
    // that connects now is replayed them (bounded; no fixed sleep).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let mut probe = app(&rig).await;
        let frames = probe.take_all();
        let has_slack = frames
            .iter()
            .any(|m| matches!(m, ServerMsg::SlackState { .. }));
        let has_planted = frames.iter().any(|m| {
            matches!(m, ServerMsg::FredState { .. })
                && row_ids(m).contains(&"slack:C1:1".to_string())
        });
        if has_slack && has_planted {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the retained cache never saw the broadcasts"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (w, rig)
}

#[tokio::test]
async fn a_local_process_that_connects_late_is_replayed_no_slack_state_but_the_mac_app_is() {
    let (_w, rig) = world_with_retained_state().await;

    let mut late_app = app(&rig).await;
    let app_frames = late_app.take_all();
    assert!(
        app_frames
            .iter()
            .any(|m| matches!(m, ServerMsg::SlackState { .. })),
        "the Mac app is replayed Slack's state: {app_frames:?}"
    );

    // An ordinary local process subscribing to Fred, or to everything.
    for topics in [vec![Topic::Fred], vec![]] {
        let mut late_other = rig.unix(topics.clone(), false).await;
        let other_frames = late_other.take_all();
        assert!(
            !other_frames
                .iter()
                .any(|m| matches!(m, ServerMsg::SlackState { .. })),
            "{topics:?}: Slack's state was replayed to a process that is not the Mac app: {other_frames:?}"
        );
        for raw in &late_other.raw {
            assert!(
                !raw.to_lowercase().contains("secret-marker"),
                "{topics:?}: replayed Slack content: {raw}"
            );
        }
    }
}

#[tokio::test]
async fn a_local_process_that_adds_the_fred_topic_later_is_not_replayed_slack_state() {
    let (_w, rig) = world_with_retained_state().await;

    let mut other = rig.unix(vec![Topic::Teri], false).await;
    other.take_all();
    other
        .send(&Conn::subscribe(vec![Topic::Teri, Topic::Fred]))
        .await;
    other.sync().await;
    let frames = other.take_all();
    assert!(
        !frames
            .iter()
            .any(|m| matches!(m, ServerMsg::SlackState { .. })),
        "Slack's state was replayed on a later subscribe: {frames:?}"
    );
    // Control: the same step for the Mac app does replay it.
    let mut app = rig.unix(vec![Topic::Teri], true).await;
    app.take_all();
    app.send(&Conn::subscribe(vec![Topic::Teri, Topic::Fred]))
        .await;
    app.sync().await;
    assert!(
        app.take_all()
            .iter()
            .any(|m| matches!(m, ServerMsg::SlackState { .. })),
        "control: the Mac app is replayed Slack's state when it adds the topic"
    );
}

/// Slack rows carry message text and sender names: only the verified Mac app
/// is sent them in a `fred_state`, live. Another local process keeps the mail
/// and calendar rows.
#[tokio::test]
async fn slack_rows_in_fred_state_reach_the_mac_app_and_no_other_local_process_live() {
    let rig = Rig::new().await;
    let mut app = app(&rig).await;
    let mut other = other_local(&rig).await;
    rig.server.broadcast(planted_fred_state());
    rig.server.broadcast(ServerMsg::Pong);
    app.next_matching("the control frame", |m| matches!(m, ServerMsg::Pong))
        .await;
    other
        .next_matching("the control frame", |m| matches!(m, ServerMsg::Pong))
        .await;

    let app_frames = app.take_all();
    let app_states = fred_states(&app_frames);
    assert_eq!(app_states.len(), 1);
    assert_eq!(
        row_ids(app_states[0]),
        ["mail:m1", "slack:C1:1", "meeting:e1"],
        "the Mac app is sent every row"
    );
    let other_frames = other.take_all();
    let other_states = fred_states(&other_frames);
    assert_eq!(other_states.len(), 1, "the frame itself still arrives");
    assert_eq!(
        row_ids(other_states[0]),
        ["mail:m1", "meeting:e1"],
        "mail rows keep today's behaviour; no Slack row"
    );
    for raw in &other.raw {
        assert!(
            !raw.to_lowercase().contains("secret-marker"),
            "another local process saw Slack text: {raw}"
        );
    }
}

#[tokio::test]
async fn slack_rows_in_a_replayed_fred_state_reach_the_mac_app_alone() {
    let (_w, rig) = world_with_retained_state().await;

    let mut late_app = app(&rig).await;
    let frames = late_app.take_all();
    let states = fred_states(&frames);
    assert!(
        states
            .iter()
            .any(|m| row_ids(m).contains(&"slack:C1:1".to_string())),
        "the Mac app is replayed the Slack row: {frames:?}"
    );

    for topics in [vec![Topic::Fred], vec![]] {
        let mut late_other = rig.unix(topics.clone(), false).await;
        let frames = late_other.take_all();
        let states = fred_states(&frames);
        assert!(
            !states.is_empty(),
            "{topics:?}: control: fred_state replayed"
        );
        for m in states {
            assert!(
                !row_ids(m).contains(&"slack:C1:1".to_string()),
                "{topics:?}"
            );
        }
        for raw in &late_other.raw {
            assert!(
                !raw.to_lowercase().contains("secret-marker"),
                "{topics:?}: replayed Slack text: {raw}"
            );
        }
    }
}

#[tokio::test]
async fn slack_rows_in_fred_state_are_not_replayed_to_a_process_that_adds_the_topic_later() {
    let (_w, rig) = world_with_retained_state().await;

    let mut other = rig.unix(vec![Topic::Teri], false).await;
    other.take_all();
    other
        .send(&Conn::subscribe(vec![Topic::Teri, Topic::Fred]))
        .await;
    other.sync().await;
    let frames = other.take_all();
    let states = fred_states(&frames);
    assert!(!states.is_empty(), "control: fred_state replayed");
    for m in states {
        assert!(!row_ids(m).contains(&"slack:C1:1".to_string()));
    }
    for raw in &other.raw {
        assert!(!raw.to_lowercase().contains("secret-marker"), "{raw}");
    }
    // Control: the Mac app, adding the topic the same way, is.
    let mut app = rig.unix(vec![Topic::Teri], true).await;
    app.take_all();
    app.send(&Conn::subscribe(vec![Topic::Teri, Topic::Fred]))
        .await;
    app.sync().await;
    let frames = app.take_all();
    assert!(fred_states(&frames)
        .iter()
        .any(|m| row_ids(m).contains(&"slack:C1:1".to_string())));
}

#[tokio::test]
async fn a_refused_local_process_still_hears_its_own_refusal() {
    let fake = FakeSlack::start().await;
    seed_unread_pair(&fake);
    let (_w, rig) = signed_in_world(fake).await;
    let mut other = other_local(&rig).await;

    let id = request_id();
    other.send(&mark_read(&id, "C1", None, ts(2))).await;
    let frame = other
        .next_matching(
            "its own slack_result",
            |m| matches!(m, ServerMsg::SlackResult { request_id, .. } if *request_id == id),
        )
        .await;
    let json = serde_json::to_value(&frame).unwrap();
    assert_eq!(json["ok"], false);
    assert_eq!(json["op"], "mark_read");
    assert_eq!(json["reason"], "not_operator_app");
}

// ═════════════════════════════════════════════════════════════════════════════
// 9. Fred's own read tools
// ═════════════════════════════════════════════════════════════════════════════

const ONLY_FRED: &str = "Slack is only available to Fred";

fn mcp_state(rig: &Rig) -> McpSharedState {
    McpSharedState::for_daemon(DaemonMcpBackend {
        pane_registry: Arc::new(Mutex::new(
            nostromo::ipc::pane_registry::PaneRegistry::in_memory(),
        )),
        session_mgr: Arc::clone(&rig.session_mgr),
        broadcast_tx: rig.server.tx.clone(),
        perri: PerriDaemonState::default(),
        decisions: Arc::clone(&rig.decisions),
        tickets: Default::default(),
        tracker: Default::default(),
        terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
        pane_policy: Default::default(),
        visuals: Default::default(),
    })
}

fn tool_json(result: &ToolResult) -> Value {
    match result {
        ToolResult::Ok(content) => {
            serde_json::from_str(content[0]["text"].as_str().expect("text")).expect("json content")
        }
        ToolResult::UnknownTool(n) => panic!("unknown tool {n}"),
        ToolResult::Forbidden(_) => panic!("forbidden"),
        ToolResult::TerminalForbidden { .. } => panic!("terminal forbidden"),
    }
}

async fn call(state: &McpSharedState, tool: &str, args: Value, caller: Option<&str>) -> ToolResult {
    dispatch(tool, Some(&args), state, caller).await
}

#[tokio::test]
async fn fred_reads_no_more_than_the_character_cap_of_any_one_message() {
    let fake = FakeSlack::start().await;
    seed(
        &fake,
        "C9",
        ConvKind::Public,
        "general",
        vec![
            msg(1, "U0PEER", &"a".repeat(30_000)),
            msg(2, "U0PEER", "short"),
        ],
        &ts(0),
    );
    let (_w, rig) = signed_in_world(fake).await;
    let state = mcp_state(&rig);

    let read = tool_json(
        &call(
            &state,
            "fred.read_slack_conversation",
            json!({"conversation": "C9", "limit": 50}),
            Some("fred"),
        )
        .await,
    );
    let messages = read["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "{read}");
    let long = messages[0]["text"].as_str().unwrap();
    assert!(
        long.chars().count() <= 4001,
        "{} chars",
        long.chars().count()
    );
    assert!(long.ends_with('…'));
    assert_eq!(messages[1]["text"], "short");
}

#[tokio::test]
async fn fred_reads_slack_through_its_two_tools() {
    let fake = FakeSlack::start().await;
    seed_rich_channel(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let state = mcp_state(&rig);

    let listed = tool_json(&call(&state, "fred.list_slack", json!({}), Some("fred")).await);
    assert_eq!(listed["state"], "checked");
    let ids: Vec<&str> = listed["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["C9"]);
    assert!(listed["conversations"][0]["unread"].as_u64().unwrap() > 0);

    let read = tool_json(
        &call(
            &state,
            "fred.read_slack_conversation",
            json!({"conversation": "C9", "limit": 10}),
            Some("fred"),
        )
        .await,
    );
    assert_eq!(read["conversation"], "C9");
    let messages = read["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4, "{read}");
    let text = messages[0]["text"].as_str().unwrap();
    assert!(
        text.contains("inline code") && text.contains("a label"),
        "{text}"
    );
    assert_eq!(messages[0]["from"], "Pat Peer");
    assert_eq!(messages[1]["edited"], true);
    assert_eq!(messages[2]["files"][0]["name"], "SECRET-MARKER-report.pdf");

    // Reading is not marking.
    assert_eq!(w.fake.requests("conversations.mark"), 0);
    assert!(w.fake.marks().is_empty());
}

#[tokio::test]
async fn every_session_but_freds_is_told_slack_is_only_available_to_fred() {
    let fake = FakeSlack::start().await;
    seed_rich_channel(&fake);
    let (w, rig) = signed_in_world(fake).await;
    let state = mcp_state(&rig);
    let calls_before = w.requests_seen();

    for caller in [
        Some("cody-x"),
        Some("teri"),
        Some("fred-2"),
        Some("Fred"),
        Some("fred "),
        Some(""),
        Some("perri"),
        None,
    ] {
        for (tool, args) in [
            ("fred.list_slack", json!({})),
            (
                "fred.read_slack_conversation",
                json!({"conversation": "C9"}),
            ),
            // The caller's own tag decides: a view_id naming Fred's focus does not.
            ("fred.list_slack", json!({"view_id": "fred"})),
            (
                "fred.read_slack_conversation",
                json!({"conversation": "C9", "view_id": "fred"}),
            ),
        ] {
            let result = call(&state, tool, args.clone(), caller).await;
            let body = tool_json(&result);
            assert_eq!(
                body,
                json!({"error": ONLY_FRED}),
                "{tool} {args} as {caller:?}"
            );
        }
    }
    assert_eq!(
        w.requests_seen(),
        calls_before,
        "a refused caller made the daemon call Slack"
    );
}

#[tokio::test]
async fn a_fred_session_a_network_peer_is_steering_gets_no_slack_tools() {
    let fake = FakeSlack::start().await;
    seed_rich_channel(&fake);
    let (_w, rig) = signed_in_world(fake).await;
    let state = mcp_state(&rig);
    rig.session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_network_driven("fred");

    for tool in ["fred.list_slack", "fred.read_slack_conversation"] {
        let result = call(&state, tool, json!({"conversation": "C9"}), Some("fred")).await;
        assert!(
            matches!(result, ToolResult::Forbidden(_)),
            "{tool} answered a network-driven Fred session"
        );
    }
}

#[test]
fn no_registered_tool_marks_read_signs_in_or_out_or_posts_to_slack() {
    let descriptors = tool_descriptors();
    let names: Vec<&str> = descriptors
        .iter()
        .map(|d| d["name"].as_str().expect("a tool name"))
        .collect();

    // Slack appears in exactly the two read tools' names and descriptions.
    let mentioning: BTreeSet<&str> = descriptors
        .iter()
        .filter(|d| d.to_string().to_lowercase().contains("slack"))
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        mentioning,
        BTreeSet::from(["fred.list_slack", "fred.read_slack_conversation"]),
        "only the two read tools mention Slack"
    );

    for name in names {
        let lower = name.to_lowercase();
        for forbidden in [
            "mark_read",
            "markread",
            "sign_in",
            "signin",
            "sign_out",
            "signout",
            "post_message",
            "send_slack",
            "slack_post",
            "slack_send",
            "slack_reply",
        ] {
            assert!(
                !lower.contains(forbidden),
                "tool {name} looks like it can {forbidden}"
            );
        }
        if lower.contains("slack") {
            assert!(
                ["fred.list_slack", "fred.read_slack_conversation"].contains(&name),
                "an unexpected Slack tool: {name}"
            );
        }
    }
}
