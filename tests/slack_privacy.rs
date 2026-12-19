//! Privacy of Slack on the local wire (S1d): what the daemon writes to its log
//! and what it sends to peers that are not the Mac app.
//!
//! One test drives every Slack path the daemon has (a refused sign-in, a good
//! one, state, a channel and a thread read, Mark read, Fred's two read tools,
//! a refusal for every other kind of peer, a revoked sign-in, sign-out, a
//! Keychain that says no) in a workspace where every name is a planted marker,
//! with a process-wide TRACE capture running, and then:
//!
//! * greps everything logged, at every level, for the markers, the tokens and
//!   the ids;
//! * greps every frame a TCP peer and a paired device were sent;
//! * runs every frame the Mac app was sent through the policy for a network
//!   peer and a satellite, and greps what survives;
//! * greps what another local process was told.
//!
//! The capture is process-wide (a thread-local subscriber lets another test's
//! first visit to a call site cache "never log", and the guard would then pass
//! without seeing the line); the rest of this file's tests log nothing.

#![recursion_limit = "512"]

use std::sync::{Arc, Mutex};

use nostromo::data::fred_needs_you::FredSourceState;
use nostromo::data::slack::wire::{SignInToken, SlackOp, SlackRefusal};
use nostromo::ipc::devices::SatelliteAdmin;
use nostromo::ipc::peer::{outbound, PeerTrust, SensitiveTags};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};
use nostromo::mcp::tools::{dispatch, ToolResult};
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

use fake_slack::{conversation, ConvKind, FakeMessage, FakeSlack, FakeUserGroup};
use rig::{msg, ts};
use world::{Setup, SlackWorld, FAKE_APP_TOKEN, FAKE_USER_TOKEN};
use ws_rig::{captured_logs, install_log_capture, request_id, Conn, Rig};

/// What must appear nowhere it does not belong, lower-cased. Every planted
/// string below carries one of the first two; Slack ids carry the third; the
/// last two are the tokens' own shape.
const NEEDLES: [&str; 5] = [
    "secret-marker",
    "secretmarker",
    "xoxp-fake",
    "xapp-fake",
    "xapp-",
];

/// Slack ids carry no hyphen, so they carry this marker instead.
const CHANNEL_ID: &str = "C0SECRETMARKERCHAN";
const DM_ID: &str = "D0SECRETMARKERDM";

const TEXT: &str = "SECRET-MARKER-TEXT hello <@U0SECRETMARKEROLIVE> \
<https://secret-marker.example.test/x|SECRET-MARKER-LABEL> <!subteam^S0SECRETMARKER|@secret-marker-oncall> \
<#C0SECRETMARKERCHAN|secret-marker-channel> `SECRET-MARKER-CODE` :tada:";

fn found(haystack: &str) -> Vec<&'static str> {
    let lower = haystack.to_lowercase();
    NEEDLES
        .iter()
        .copied()
        .filter(|n| lower.contains(n))
        .collect()
}

/// The first line of `text` holding any needle, for a failure message.
fn offending_line(text: &str) -> Option<String> {
    text.lines()
        .find(|l| !found(l).is_empty())
        .map(|l| l.chars().take(400).collect())
}

fn plant(fake: &FakeSlack) {
    fake.with(|w| {
        w.team_name = "SECRET-MARKER-WORKSPACE".into();
        w.team_domain = "secret-marker-domain".into();
        w.users = vec![
            ("U0ME".into(), "SECRET-MARKER-Me Myself".into()),
            ("U0SECRETMARKERPAT".into(), "SECRET-MARKER-Pat Peer".into()),
            (
                "U0SECRETMARKEROLIVE".into(),
                "SECRET-MARKER-Olive Other".into(),
            ),
        ];
        w.usergroups.push(FakeUserGroup {
            id: "S0SECRETMARKER".into(),
            handle: "secret-marker-oncall".into(),
            users: vec!["U0ME".into()],
        });
    });
    // A channel: an unread mention, an edit, a file, and a thread.
    let mut mention = FakeMessage::new(&ts(2), "U0SECRETMARKERPAT", TEXT);
    mention.text.push_str(" <@U0ME>");
    let mut edited = msg(3, "U0SECRETMARKEROLIVE", "SECRET-MARKER-EDITED");
    edited.edited = true;
    let mut filed = msg(4, "U0SECRETMARKERPAT", "SECRET-MARKER-ATTACHED");
    filed.files = vec![("SECRET-MARKER-FILE.pdf".into(), "pdf".into())];
    let parent = msg(5, "U0SECRETMARKEROLIVE", "SECRET-MARKER-THREAD-PARENT");
    let reply = msg(6, "U0SECRETMARKERPAT", "SECRET-MARKER-THREAD-REPLY").reply_to(&ts(5));
    let mut channel = conversation(CHANNEL_ID, ConvKind::Public, "secret-marker-channel");
    channel.messages = vec![
        msg(1, "U0SECRETMARKERPAT", "SECRET-MARKER-READ"),
        mention,
        edited,
        filed,
        parent,
        reply,
    ];
    channel.last_read = ts(1);
    fake.add_conversation(channel);
    // A DM with an unread message.
    let mut dm = conversation(DM_ID, ConvKind::Im, "");
    dm.peer = Some("U0SECRETMARKERPAT".into());
    dm.messages = vec![
        msg(1, "U0SECRETMARKERPAT", "SECRET-MARKER-DM-READ"),
        msg(2, "U0SECRETMARKERPAT", "SECRET-MARKER-DM-UNREAD"),
    ];
    dm.last_read = ts(1);
    fake.add_conversation(dm);
}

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

fn tool_text(result: &ToolResult) -> String {
    match result {
        ToolResult::Ok(content) => content[0]["text"].as_str().expect("text").to_owned(),
        ToolResult::Forbidden(_) => "forbidden".into(),
        _ => "other".into(),
    }
}

async fn verb(
    conn: &mut Conn,
    make: impl FnOnce(&str) -> ClientMsg,
) -> (SlackOp, bool, Option<SlackRefusal>) {
    let id = request_id();
    conn.send(&make(&id)).await;
    let frame = conn
        .next_matching(
            "a slack_result",
            |m| matches!(m, ServerMsg::SlackResult { request_id, .. } if *request_id == id),
        )
        .await;
    match frame {
        ServerMsg::SlackResult { op, ok, reason, .. } => (op, ok, reason),
        _ => unreachable!(),
    }
}

fn sign_in(id: &str, user: &str, app: Option<&str>) -> ClientMsg {
    ClientMsg::SlackSignIn {
        request_id: id.into(),
        user_token: SignInToken::new(user.into()),
        app_token: app.map(|a| SignInToken::new(a.into())),
        operator_nonce: None,
    }
}

/// `msg` with another request id.
fn with_id(msg: ClientMsg, id: &str) -> ClientMsg {
    match msg {
        ClientMsg::SlackSignIn {
            user_token,
            app_token,
            operator_nonce,
            ..
        } => ClientMsg::SlackSignIn {
            request_id: id.into(),
            user_token,
            app_token,
            operator_nonce,
        },
        ClientMsg::SlackSignOut { operator_nonce, .. } => ClientMsg::SlackSignOut {
            request_id: id.into(),
            operator_nonce,
        },
        ClientMsg::SlackMarkRead {
            conversation,
            thread_ts,
            up_to_ts,
            operator_nonce,
            ..
        } => ClientMsg::SlackMarkRead {
            request_id: id.into(),
            conversation,
            thread_ts,
            up_to_ts,
            operator_nonce,
        },
        ClientMsg::SlackConversationRequest {
            conversation,
            thread_ts,
            before,
            limit,
            operator_nonce,
            ..
        } => ClientMsg::SlackConversationRequest {
            request_id: id.into(),
            conversation,
            thread_ts,
            before,
            limit,
            operator_nonce,
        },
        other => other,
    }
}

fn every_verb(id: &str) -> Vec<ClientMsg> {
    vec![
        sign_in(id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN)),
        ClientMsg::SlackSignOut {
            request_id: id.into(),
            operator_nonce: None,
        },
        ClientMsg::SlackMarkRead {
            request_id: id.into(),
            conversation: CHANNEL_ID.into(),
            thread_ts: None,
            up_to_ts: ts(2),
            operator_nonce: None,
        },
        ClientMsg::SlackConversationRequest {
            request_id: id.into(),
            conversation: CHANNEL_ID.into(),
            thread_ts: None,
            before: None,
            limit: 20,
            operator_nonce: None,
        },
    ]
}

#[tokio::test]
async fn nothing_slack_touches_reaches_a_log_a_network_peer_or_another_local_process() {
    install_log_capture();

    // ── the daemon, with Slack signed out and every name planted ─────────────
    let fake = FakeSlack::start().await;
    plant(&fake);
    let mut w = SlackWorld::build(fake, Setup::here()).await;
    let rig = Rig::new().await;
    w.forward_state_to(rig.server.tx.clone());

    let mut app = rig.unix(vec![Topic::Fred], true).await;
    let mut other = rig.unix(vec![Topic::Fred], false).await;
    let mut tcp = rig.tcp_raw().await;
    tcp.handshake(&[], vec![], true).await;
    let phone = rig.mint_device("Sample Phone");
    let mut paired = rig.device(&phone.token, &[], vec![]).await;
    let mcp = mcp_state(&rig);

    // ── sign-in: refused (a token Slack does not know), then accepted ────────
    let (op, ok, reason) = verb(&mut app, |id| {
        sign_in(id, "xoxp-FAKE-SECRET-MARKER-WRONG", Some(FAKE_APP_TOKEN))
    })
    .await;
    assert_eq!(
        (op, ok, reason),
        (SlackOp::SignIn, false, Some(SlackRefusal::AuthFailed))
    );
    let (_, ok, reason) = verb(&mut app, |id| sign_in(id, "bogus-SECRET-MARKER", None)).await;
    assert_eq!((ok, reason), (false, Some(SlackRefusal::BadTokenFormat)));
    let (op, ok, reason) = verb(&mut app, |id| {
        sign_in(id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN))
    })
    .await;
    assert_eq!((op, ok, reason), (SlackOp::SignIn, true, None));
    w.settled().await;
    assert_eq!(w.state(), FredSourceState::Checked);

    // ── the Mac app reads a channel and a thread, and marks read ─────────────
    for thread in [None, Some(ts(5))] {
        let id = request_id();
        app.send(&ClientMsg::SlackConversationRequest {
            request_id: id.clone(),
            conversation: CHANNEL_ID.into(),
            thread_ts: thread,
            before: None,
            limit: 50,
            operator_nonce: None,
        })
        .await;
        let frame = app
            .next_matching("slack_conversation", |m| {
                matches!(m, ServerMsg::SlackConversation { request_id, .. } if *request_id == id)
            })
            .await;
        let ServerMsg::SlackConversation { messages, .. } = frame else {
            unreachable!()
        };
        assert!(!messages.is_empty());
    }
    let (op, ok, _) = verb(&mut app, |id| ClientMsg::SlackMarkRead {
        request_id: id.into(),
        conversation: DM_ID.into(),
        thread_ts: None,
        up_to_ts: ts(2),
        operator_nonce: None,
    })
    .await;
    assert_eq!((op, ok), (SlackOp::MarkRead, true));

    // ── Fred's two read tools, and a session that is not Fred ────────────────
    let list = dispatch("fred.list_slack", Some(&json!({})), &mcp, Some("fred")).await;
    let read = dispatch(
        "fred.read_slack_conversation",
        Some(&json!({"conversation": CHANNEL_ID})),
        &mcp,
        Some("fred"),
    )
    .await;
    // Control: Fred is given the planted content (the tools work), so the log
    // below holds none of it only because the daemon wrote none.
    assert!(
        tool_text(&list).to_lowercase().contains("secret-marker"),
        "control: fred.list_slack returned Slack content"
    );
    assert!(
        tool_text(&read).to_lowercase().contains("secret-marker"),
        "control: fred.read_slack_conversation returned Slack content"
    );
    let mut refused = Vec::new();
    for caller in [Some("cody-x"), Some("teri"), None] {
        for tool in ["fred.list_slack", "fred.read_slack_conversation"] {
            let result = dispatch(
                tool,
                Some(&json!({"conversation": CHANNEL_ID, "view_id": "fred"})),
                &mcp,
                caller,
            )
            .await;
            refused.push(tool_text(&result));
        }
    }

    // ── every other kind of peer tries every verb ────────────────────────────
    for template in every_verb("template") {
        let (_, ok, reason) = verb(&mut other, |id| with_id(template, id)).await;
        assert_eq!((ok, reason), (false, Some(SlackRefusal::NotOperatorApp)));
    }
    for conn in [&mut tcp, &mut paired] {
        for verb_msg in every_verb("net-1") {
            conn.send(&verb_msg).await;
        }
        conn.sync().await;
    }

    // ── a revoked sign-in, then a sign-out ───────────────────────────────────
    w.fake.revoke();
    w.advance(60).await;
    w.wait_view("slack to be signed out", |v| {
        v.input.status.state == FredSourceState::SignedOut
    })
    .await;
    let (op, ok, _) = verb(&mut app, |id| ClientMsg::SlackSignOut {
        request_id: id.into(),
        operator_nonce: None,
    })
    .await;
    assert_eq!((op, ok), (SlackOp::SignOut, true));
    w.wait_view("slack to be not set up", |v| {
        v.input.status.state == FredSourceState::NotSetUp
    })
    .await;
    drop(w);

    // ── a Keychain that says no ──────────────────────────────────────────────
    let fake = FakeSlack::start().await;
    plant(&fake);
    let mut denied = SlackWorld::build(fake, Setup::here().deny_save()).await;
    denied.forward_state_to(rig.server.tx.clone());
    let (_, ok, reason) = verb(&mut app, |id| {
        sign_in(id, FAKE_USER_TOKEN, Some(FAKE_APP_TOKEN))
    })
    .await;
    assert_eq!((ok, reason), (false, Some(SlackRefusal::KeychainDenied)));
    drop(denied);

    // ── let everything in flight arrive ──────────────────────────────────────
    for conn in [&mut app, &mut other, &mut tcp, &mut paired] {
        conn.sync().await;
    }
    let tcp_text = tcp.raw.join("\n");
    let paired_text = paired.raw.join("\n");
    let other_text = other.raw.join("\n");
    let app_text = app.raw.join("\n");

    // ── 1. the log ───────────────────────────────────────────────────────────
    let logs = captured_logs();
    assert!(
        logs.len() > 1_000,
        "control: the capture saw the daemon work ({} bytes)",
        logs.len()
    );
    assert!(
        logs.to_lowercase().contains("slack"),
        "control: the capture saw the Slack source and service log"
    );
    assert!(
        offending_line(&logs).is_none(),
        "the log holds Slack content or a token: {:?}\n--- the line\n{}",
        found(&logs),
        offending_line(&logs).unwrap_or_default()
    );

    // ── 2. what the Mac app was sent is its own ──────────────────────────────
    // Control: it was sent plenty of content (the check below is not vacuous).
    assert!(
        app_text.to_lowercase().contains("secret-marker-channel"),
        "control: the Mac app was sent the channel name"
    );
    assert!(
        app_text.to_lowercase().contains("secret-marker-text"),
        "control: the Mac app was sent message text"
    );
    // ...but never a token, in any frame.
    for needle in ["xoxp-", "xapp-"] {
        assert!(
            !app_text.to_lowercase().contains(needle),
            "a frame to the Mac app echoed a token ({needle})"
        );
    }

    // ── 3. network peers were sent none of it ────────────────────────────────
    for (who, text) in [("a TCP peer", &tcp_text), ("a paired device", &paired_text)] {
        assert!(
            offending_line(text).is_none(),
            "{who} was sent Slack content or a token: {:?}\n{}",
            found(text),
            offending_line(text).unwrap_or_default()
        );
    }
    // Control: they were answered (the refusals and the withheld notice).
    assert!(!tcp.raw.is_empty() && !paired.raw.is_empty());
    assert!(
        tcp.raw
            .iter()
            .any(|r| r.contains("requires_secure_connection")),
        "control: the TCP peer was refused"
    );

    // ── 4. another local process was told only its own refusal ───────────────
    assert!(
        offending_line(&other_text).is_none(),
        "another local process was sent Slack content: {}",
        offending_line(&other_text).unwrap_or_default()
    );

    // ── 5. the same frames through the policy for every network trust ────────
    let tags = SensitiveTags::in_memory();
    let mut trusts = vec![PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed];
    for admin in [
        SatelliteAdmin::Off,
        SatelliteAdmin::ReadOnly,
        SatelliteAdmin::RevokeOnly,
        SatelliteAdmin::Full,
    ] {
        trusts.push(PeerTrust::Satellite { admin });
    }
    let frames: Vec<ServerMsg> = app
        .raw
        .iter()
        .map(|r| serde_json::from_str(r).expect("a frame the app was sent"))
        .collect();
    assert!(
        frames
            .iter()
            .filter(|m| matches!(
                m,
                ServerMsg::SlackState { .. } | ServerMsg::SlackConversation { .. }
            ))
            .count()
            >= 4,
        "control: the Mac app was sent state and conversations"
    );
    for frame in &frames {
        for trust in &trusts {
            if let Some(out) = outbound(*trust, frame.clone(), &tags) {
                let text = serde_json::to_string(&out).unwrap();
                assert!(
                    offending_line(&text).is_none(),
                    "{trust:?} would be sent Slack content: {text}"
                );
            }
        }
    }

    // ── 6. a refused session heard nothing of Slack ──────────────────────────
    for text in &refused {
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"error": "Slack is only available to Fred"})
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Debug never prints a token, a name or a text
// ═════════════════════════════════════════════════════════════════════════════

fn sign_in_frame() -> ClientMsg {
    sign_in(
        "req-1",
        "xoxp-FAKE-SECRET-MARKER-DEBUG-USER",
        Some("xapp-FAKE-SECRET-MARKER-DEBUG-APP"),
    )
}

#[test]
fn the_debug_of_a_sign_in_frame_prints_neither_token_in_any_form() {
    let msg = sign_in_frame();
    let list = vec![msg.clone(), msg.clone()];
    for text in [
        format!("{msg:?}"),
        format!("{msg:#?}"),
        format!("{list:?}"),
        format!("{list:#?}"),
        format!("{:?}", Some(&msg)),
        format!("{:#?}", (&msg, 1)),
    ] {
        assert!(!text.contains("xoxp-"), "{text}");
        assert!(!text.contains("xapp-"), "{text}");
        assert!(!text.contains("SECRET-MARKER"), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
        assert!(
            text.contains("req-1"),
            "the request id is not secret: {text}"
        );
    }
}

#[test]
fn a_decoded_sign_in_frame_prints_redacted_and_still_carries_the_tokens_for_the_daemon() {
    let wire = json!({
        "type": "slack_sign_in", "request_id": "req-2",
        "user_token": "xoxp-FAKE-SECRET-MARKER-WIRE-USER",
        "app_token": "xapp-FAKE-SECRET-MARKER-WIRE-APP"
    })
    .to_string();
    let decoded: ClientMsg = serde_json::from_str(&wire).unwrap();
    let text = format!("{decoded:?} {decoded:#?}");
    assert!(!text.contains("xoxp-") && !text.contains("xapp-"), "{text}");
    assert!(!text.contains("SECRET-MARKER"), "{text}");
    assert_eq!(text.matches("<redacted>").count(), 4, "{text}");

    // The daemon can still use them: that is the one place they leave the type.
    let ClientMsg::SlackSignIn {
        user_token,
        app_token,
        ..
    } = decoded
    else {
        panic!("a slack_sign_in")
    };
    assert_eq!(user_token.expose(), "xoxp-FAKE-SECRET-MARKER-WIRE-USER");
    assert_eq!(
        app_token.expect("an app token").expose(),
        "xapp-FAKE-SECRET-MARKER-WIRE-APP"
    );
}

#[test]
fn the_debug_of_slack_frames_the_daemon_builds_prints_no_name_text_file_or_workspace() {
    let state: ServerMsg = serde_json::from_value(json!({
        "type": "slack_state",
        "status": {"source": "slack", "state": "checked", "has_data": true},
        "workspace": {"name": "SECRET-MARKER-workspace", "domain": "secret-marker-domain", "team_id": "T0SECRETMARKER"},
        "me": {"user_id": "U0SECRETMARKERME", "name": "SECRET-MARKER-me"},
        "mark_read_available": true,
        "conversations": [{
            "id": "C0SECRETMARKER", "kind": "public", "name": "secret-marker-channel",
            "unread": 1, "mentions": 0, "section": "unread"
        }]
    }))
    .unwrap();
    let conversation: ServerMsg = serde_json::from_value(json!({
        "type": "slack_conversation", "request_id": "r", "conversation": "C0SECRETMARKER",
        "messages": [{
            "ts": "1796914800.000100", "user_name": "SECRET-MARKER-person",
            "at": "2026-12-10T15:00:00Z",
            "segments": [
                {"t": "text", "text": "SECRET-MARKER-text"},
                {"t": "link", "url": "https://secret-marker.example.test", "label": "SECRET-MARKER-label"},
                {"t": "bold", "children": [{"t": "text", "text": "SECRET-MARKER-nested"}]}
            ],
            "files": [{"name": "SECRET-MARKER-file.pdf", "filetype": "pdf"}]
        }],
        "has_more": false
    }))
    .unwrap();
    for text in [
        format!("{state:?}"),
        format!("{state:#?}"),
        format!("{conversation:?}"),
        format!("{conversation:#?}"),
        format!("{:?}", vec![&state, &conversation]),
    ] {
        // Names, text, file names, the workspace and its domain: the things the
        // documentation promises no line carries. (A bare Slack id is not
        // among them; the integration test above also keeps ids out of the
        // daemon's log.)
        assert!(!text.to_lowercase().contains("secret-marker"), "{text}");
    }
}
