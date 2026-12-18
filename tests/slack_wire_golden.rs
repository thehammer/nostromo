//! The golden frames of Slack on the local wire (S1d), daemon to the Mac app
//! and back, and the compatibility rules around them.
//!
//! `tests/fixtures/fred/slack-*.json`, `client-slack-*.json` and
//! `fred-state-needs-you-slack.json` are the exact bytes serde produces for the
//! values built below (pretty JSON, a trailing newline, fixed times, nothing
//! that varies run to run). The Kit and Mac tests read the same files, so they
//! are never edited by hand: after an intended change to the wire shape,
//! regenerate them with
//!
//!   UPDATE_FIXTURES=1 cargo test --test slack_wire_golden
//!
//! (in the RWX sandbox the variable must travel inside the command:
//! `rwx sandbox exec -- env UPDATE_FIXTURES=1 cargo test --test slack_wire_golden`;
//! the written files are pulled back) and review the diff (the Swift side must still decode them). Every value
//! here is synthetic: no real workspace, person, channel, message or token.
//!
//! Every addition is optional on the wire, so an older Mac app decodes a newer
//! frame, a newer one decodes an older frame, and a word it does not know
//! decodes to `Unknown` instead of failing the frame.

use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::data::fred_calendar::{CalendarEvent, CalendarSnapshot};
use nostromo::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
use nostromo::data::fred_needs_you::{
    needs_you_in_with_slack, FredSourceKind, FredSourceState, FredSourceStatus, FredStateReason,
    Freshness, NeedsYouKind, NeedsYouRow, SlackInput, SourceInputs, WakeFlags,
};
use nostromo::data::slack::model::{ConvKind, FileRef, Me, Message, Model, Team, Ts};
use nostromo::data::slack::source::{ConversationSummary, SignedOutReason, SlackView};
use nostromo::data::slack::wire::{
    message_wire, state_body, SegmentWire, SignInToken, SlackConvKind, SlackHosting, SlackOp,
    SlackRefusal, SlackSection,
};
use nostromo::data::work::model::SourceState;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::ipc::slack_verbs::state_frame;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fred")
}

fn at(day: u32, h: u32, m: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, h, m, s).unwrap()
}

/// "Now" for every frame below.
fn now() -> DateTime<Utc> {
    at(10, 15, 0, 0)
}

/// A Slack timestamp `secs` seconds before now.
fn ts_ago(secs: u64) -> Ts {
    Ts::parse(&format!("{}.000100", now().timestamp() as u64 - secs)).unwrap()
}

fn rendered<T: Serialize>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("serialise");
    text.push('\n');
    text
}

/// Compare `value`'s rendering with the committed file, or write the file when
/// `UPDATE_FIXTURES=1`. The file must also decode back into a `T` that renders
/// the same: a shape the daemon can write is a shape it can read.
fn check_golden<T: Serialize + DeserializeOwned>(name: &str, value: &T) {
    let want = rendered(value);
    let path = dir().join(name);
    if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_FIXTURES=1 on this test file")
    });
    assert!(
        have == want,
        "{name} drifted from what serde produces; if the change is intended, regenerate it \
         with UPDATE_FIXTURES=1 and review the diff\n--- file\n{have}\n--- serde\n{want}"
    );
    assert!(
        have.ends_with('\n') && !have.ends_with("\n\n"),
        "{name}: one trailing newline"
    );
    let decoded: T = serde_json::from_str(&have).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        serde_json::from_str::<Value>(&have).unwrap(),
        "{name}: does not round-trip"
    );
}

// ── The values ────────────────────────────────────────────────────────────────

fn status(state: FredSourceState, checked: bool, has_data: bool) -> FredSourceStatus {
    FredSourceStatus {
        source: FredSourceKind::Slack,
        state,
        checked_at: checked.then(|| now() - chrono::Duration::seconds(10)),
        retry_at: None,
        failing_accounts: Vec::new(),
        has_data,
        reason: None,
    }
}

fn view(input: SlackInput) -> SlackView {
    SlackView {
        input,
        reason: None,
        mark_read_available: false,
        live_reason: None,
        team: None,
        me: None,
        me_user_id: None,
        conversations: Vec::new(),
    }
}

fn conv(
    id: &str,
    kind: ConvKind,
    name: &str,
    ext: bool,
    unread: u32,
    mentions: u32,
    ago: u64,
) -> ConversationSummary {
    ConversationSummary {
        id: id.into(),
        kind,
        name: name.into(),
        is_ext_shared: ext,
        unread,
        mentions,
        latest: Some(ts_ago(ago)),
    }
}

/// Signed in, checked, with a conversation of every kind and in every section,
/// through the daemon's own mapping (`state_body`, `state_frame`).
fn slack_state_signed_in() -> ServerMsg {
    let mut v = view(SlackInput {
        status: status(FredSourceState::Checked, true, true),
        rows: Vec::new(),
    });
    v.mark_read_available = true;
    v.team = Some(Team {
        id: "T0SAMPLE".into(),
        name: "Sample Workspace".into(),
        domain: "sample-workspace".into(),
    });
    v.me = Some(("U0SAMPLEME".into(), Some("Sam Sample".into())));
    v.conversations = vec![
        conv("C0GENERAL", ConvKind::Public, "general", false, 0, 0, 4_000),
        conv("D0PAT", ConvKind::Im, "Pat Peer", false, 2, 0, 120),
        conv(
            "G0ONCALL",
            ConvKind::Private,
            "oncall-private",
            false,
            5,
            1,
            300,
        ),
        conv("C0SHARED", ConvKind::Public, "partners", true, 1, 1, 60),
        conv("M0TRIO", ConvKind::Mpim, "Pat, Olive, Sam", false, 3, 0, 30),
    ];
    state_frame(state_body(&v, &SlackHosting::Here))
}

/// The sign-in ended: everything is dropped at once and the reason is the closed
/// word `sign_in_ended`.
fn slack_state_signed_out_ended() -> ServerMsg {
    let mut v = view(SlackInput {
        status: status(FredSourceState::SignedOut, false, false),
        rows: Vec::new(),
    });
    v.reason = Some(SignedOutReason::SignInEnded);
    state_frame(state_body(&v, &SlackHosting::Here))
}

/// This host does not hold Slack: another host's name, from this host's config.
fn slack_state_elsewhere() -> ServerMsg {
    let v = view(SlackInput {
        status: status(FredSourceState::NotSetUp, false, false),
        rows: Vec::new(),
    });
    state_frame(state_body(&v, &SlackHosting::Elsewhere("kobe".into())))
}

fn message(
    n: u64,
    user: &str,
    text: &str,
    thread: Option<u64>,
    replies: u32,
    edited: bool,
    files: &[(&str, &str)],
) -> Message {
    Message {
        ts: ts_ago(n),
        user: user.into(),
        text: text.into(),
        thread_ts: thread.map(ts_ago),
        reply_count: replies,
        edited,
        subtype: None,
        files: files
            .iter()
            .map(|(name, filetype)| FileRef {
                name: (*name).into(),
                filetype: (*filetype).into(),
            })
            .collect(),
    }
}

fn names_model() -> Model {
    let mut model = Model::default();
    model.me = Some(Me {
        user_id: "U0SAMPLEME".into(),
        groups: vec!["S0ONCALL".into()],
    });
    model.cache_user("U0SAMPLEME", "Sam Sample");
    model.cache_user("U0PAT", "Pat Peer");
    model.cache_user("U0OLIVE", "Olive Other");
    model
}

/// Every kind of segment, an edit, files by name and type, and a thread
/// parent (a thread's own reply is in `slack_conversation_thread`).
fn slack_conversation() -> ServerMsg {
    let model = names_model();
    let rich = "Release notes ready <@U0OLIVE> and <!subteam^S0ONCALL|@oncall>, see \
<#C0GENERAL|general>. <https://example.test/notes|the notes> :tada: :sample_parrot: \
`cargo build` ```fn main() {}``` *bold _and italic_* ~dropped~ hey <@U0SAMPLEME>";
    let messages = [
        message(600, "U0PAT", rich, None, 0, false, &[]),
        message(500, "U0OLIVE", "Fixed a typo", None, 0, true, &[]),
        message(
            400,
            "U0PAT",
            "Attached",
            None,
            0,
            false,
            &[("release-notes.pdf", "pdf"), ("diagram.png", "png")],
        ),
        message(
            300,
            "U0OLIVE",
            "Anyone free to review?",
            Some(300),
            2,
            false,
            &[],
        ),
    ];
    let messages: Vec<_> = messages.iter().map(|m| message_wire(m, &model)).collect();
    ServerMsg::SlackConversation {
        request_id: "req-conversation-1".into(),
        conversation: "C0GENERAL".into(),
        thread_ts: None,
        newest_shown_ts: messages.last().map(|m| m.ts),
        messages,
        has_more: true,
    }
}

fn slack_conversation_thread() -> ServerMsg {
    let model = names_model();
    let messages = [
        message(
            300,
            "U0OLIVE",
            "Anyone free to review?",
            Some(300),
            2,
            false,
            &[],
        ),
        message(240, "U0PAT", "On it", Some(300), 0, false, &[]),
        message(180, "U0OLIVE", "Thanks", Some(300), 0, false, &[]),
    ];
    let messages: Vec<_> = messages.iter().map(|m| message_wire(m, &model)).collect();
    ServerMsg::SlackConversation {
        request_id: "req-conversation-2".into(),
        conversation: "C0GENERAL".into(),
        thread_ts: Some(ts_ago(300).to_string()),
        newest_shown_ts: messages.last().map(|m| m.ts),
        messages,
        has_more: false,
    }
}

/// Every refusal the wire can carry, so the Mac can name each one.
fn every_refusal() -> Vec<(SlackRefusal, SlackOp)> {
    use SlackOp as O;
    use SlackRefusal as R;
    // Wildcard-free: a new refusal does not compile until it is listed here
    // (and so reaches the golden file).
    fn listed(r: SlackRefusal) {
        match r {
            R::NotOperatorApp
            | R::NotSignedIn
            | R::BadTokenFormat
            | R::AuthFailed
            | R::MissingScopes
            | R::UnexpectedWriteScopes
            | R::KeychainDenied
            | R::KeychainUnavailable
            | R::UnsupportedHost
            | R::RateLimited
            | R::BeyondNewest
            | R::NotFound
            | R::Network
            | R::MarkReadUnavailable
            | R::MarkReadOlder
            | R::Other
            | R::Unknown => {}
        }
    }
    let all = vec![
        (R::NotOperatorApp, O::MarkRead),
        (R::NotSignedIn, O::Conversation),
        (R::BadTokenFormat, O::SignIn),
        (R::AuthFailed, O::SignIn),
        (R::MissingScopes, O::SignIn),
        (R::UnexpectedWriteScopes, O::SignIn),
        (R::KeychainDenied, O::SignIn),
        (R::KeychainUnavailable, O::SignOut),
        (R::UnsupportedHost, O::SignIn),
        (R::RateLimited, O::Conversation),
        (R::BeyondNewest, O::MarkRead),
        (R::NotFound, O::Conversation),
        (R::Network, O::SignIn),
        (R::MarkReadUnavailable, O::MarkRead),
        (R::MarkReadOlder, O::MarkRead),
        (R::Other, O::SignOut),
    ];
    all.iter().for_each(|(r, _)| listed(*r));
    all
}

fn slack_result_refusals() -> Vec<ServerMsg> {
    let mut frames: Vec<ServerMsg> = every_refusal()
        .into_iter()
        .enumerate()
        .map(|(i, (reason, op))| ServerMsg::SlackResult {
            request_id: format!("req-refused-{}", i + 1),
            op,
            ok: false,
            reason: Some(reason),
            scopes: match reason {
                SlackRefusal::MissingScopes => vec!["im:history".into(), "users:read".into()],
                SlackRefusal::UnexpectedWriteScopes => vec!["chat:write".into()],
                _ => Vec::new(),
            },
        })
        .collect();
    // And one success per op.
    for (i, op) in [
        SlackOp::MarkRead,
        SlackOp::SignIn,
        SlackOp::SignOut,
        SlackOp::Conversation,
    ]
    .into_iter()
    .enumerate()
    {
        // Wildcard-free, as above.
        match op {
            SlackOp::MarkRead
            | SlackOp::SignIn
            | SlackOp::SignOut
            | SlackOp::Conversation
            | SlackOp::Unknown => {}
        }
        frames.push(ServerMsg::SlackResult {
            request_id: format!("req-ok-{}", i + 1),
            op,
            ok: true,
            reason: None,
            scopes: Vec::new(),
        });
    }
    frames
}

fn client_sign_in() -> Vec<ClientMsg> {
    vec![
        ClientMsg::SlackSignIn {
            request_id: "req-sign-in-1".into(),
            user_token: SignInToken::new("xoxp-FAKE-0000-user".into()),
            app_token: Some(SignInToken::new("xapp-FAKE-0000-app".into())),
            operator_nonce: Some("nonce-FAKE-0000".into()),
        },
        ClientMsg::SlackSignIn {
            request_id: "req-sign-in-2".into(),
            user_token: SignInToken::new("xoxp-FAKE-0000-user".into()),
            app_token: None,
            operator_nonce: None,
        },
    ]
}

fn client_mark_read() -> Vec<ClientMsg> {
    vec![
        ClientMsg::SlackMarkRead {
            request_id: "req-mark-1".into(),
            conversation: "C0GENERAL".into(),
            thread_ts: None,
            up_to_ts: ts_ago(300).to_string(),
            operator_nonce: Some("nonce-FAKE-0000".into()),
        },
        ClientMsg::SlackMarkRead {
            request_id: "req-mark-2".into(),
            conversation: "C0GENERAL".into(),
            thread_ts: Some(ts_ago(300).to_string()),
            up_to_ts: ts_ago(180).to_string(),
            operator_nonce: None,
        },
    ]
}

fn client_conversation_request() -> Vec<ClientMsg> {
    vec![
        ClientMsg::SlackConversationRequest {
            request_id: "req-conversation-1".into(),
            conversation: "C0GENERAL".into(),
            thread_ts: None,
            before: None,
            limit: 50,
            operator_nonce: Some("nonce-FAKE-0000".into()),
        },
        ClientMsg::SlackConversationRequest {
            request_id: "req-conversation-2".into(),
            conversation: "C0GENERAL".into(),
            thread_ts: Some(ts_ago(300).to_string()),
            before: Some(ts_ago(100).to_string()),
            limit: 20,
            operator_nonce: None,
        },
    ]
}

fn client_sign_out() -> Vec<ClientMsg> {
    vec![ClientMsg::SlackSignOut {
        request_id: "req-sign-out-1".into(),
        operator_nonce: Some("nonce-FAKE-0000".into()),
    }]
}

/// Fred's frame with Slack rows of every kind beside mail and a meeting.
fn fred_state_with_slack() -> ServerMsg {
    let read_at = now() - chrono::Duration::seconds(10);
    let mailbox = MailboxSnapshot {
        generated_at: Some(read_at),
        unread_count: 1,
        items: vec![MailboxItem {
            id: "m1".into(),
            from: "Pat Lee <pat@example.test>".into(),
            subject: "Contract for review".into(),
            received_at: Some(now() - chrono::Duration::minutes(4)),
            vip: true,
            web_link: Some("https://mail.example.test/item/m1".into()),
            ..Default::default()
        }],
        state: SourceState::Fresh,
        updated_at: Some(read_at),
        ..Default::default()
    };
    let calendar = CalendarSnapshot {
        events: vec![CalendarEvent {
            id: "e1".into(),
            start: Some(now() + chrono::Duration::minutes(5)),
            end: Some(now() + chrono::Duration::minutes(35)),
            title: "Team standup".into(),
            status: "accepted".into(),
            response_status: "accepted".into(),
            organizer: Some("Sam Organizer".into()),
            web_link: Some("https://calendar.example.test/event/e1".into()),
            ..Default::default()
        }],
        sweater: "amber".into(),
        generated_at: Some(read_at),
        state: SourceState::Fresh,
        updated_at: Some(read_at),
        ..Default::default()
    };
    let row = |id: &str, kind: NeedsYouKind, title: &str, from: &str, ago: u64| NeedsYouRow {
        id: id.into(),
        source: FredSourceKind::Slack,
        kind,
        title: title.into(),
        from: Some(from.into()),
        at: Some(ts_ago(ago).to_utc()),
        account: None,
        web_link: None,
        join_url: None,
        dimmed: false,
    };
    let slack = SlackInput {
        status: status(FredSourceState::Checked, true, true),
        rows: vec![
            row(
                "slack:D0PAT",
                NeedsYouKind::SlackDm,
                "Quick question about the release",
                "Pat Peer",
                120,
            ),
            row(
                &format!("slack:C0GENERAL:{}", ts_ago(60)),
                NeedsYouKind::SlackMention,
                "hey @Sam Sample, can you look at this?",
                "Olive Other",
                60,
            ),
            row(
                &format!("slack:C0GENERAL:{}:thread", ts_ago(300)),
                NeedsYouKind::SlackThread,
                "Anyone free to review?",
                "Olive Other",
                30,
            ),
        ],
    };
    let (list, sources) = needs_you_in_with_slack(
        &SourceInputs {
            mailbox: Some(&mailbox),
            calendar: Some(&calendar),
        },
        Some(&slack),
        now(),
        &WakeFlags::default(),
        &Freshness::default(),
        &Utc,
    );
    ServerMsg::FredState {
        mailbox,
        calendar,
        needs_you: Some(list),
        sources,
    }
}

// ── Golden files ──────────────────────────────────────────────────────────────

#[test]
fn the_signed_in_slack_state_frame_is_the_golden_file() {
    check_golden("slack-state.json", &slack_state_signed_in());
}

#[test]
fn the_signed_out_slack_state_frame_with_its_reason_is_the_golden_file() {
    check_golden(
        "slack-state-signed-out-ended.json",
        &slack_state_signed_out_ended(),
    );
}

#[test]
fn the_slack_is_elsewhere_state_frame_is_the_golden_file() {
    check_golden("slack-state-elsewhere.json", &slack_state_elsewhere());
}

#[test]
fn the_slack_conversation_frames_are_the_golden_file() {
    check_golden(
        "slack-conversation.json",
        &vec![slack_conversation(), slack_conversation_thread()],
    );
}

#[test]
fn a_slack_result_for_every_refusal_and_every_op_is_the_golden_file() {
    check_golden("slack-result-refusals.json", &slack_result_refusals());
}

#[test]
fn the_slack_sign_in_frames_are_the_golden_file() {
    check_golden("client-slack-sign-in.json", &client_sign_in());
}

#[test]
fn the_slack_mark_read_frames_are_the_golden_file() {
    check_golden("client-slack-mark-read.json", &client_mark_read());
}

#[test]
fn the_slack_conversation_request_frames_are_the_golden_file() {
    check_golden(
        "client-slack-conversation-request.json",
        &client_conversation_request(),
    );
}

#[test]
fn the_slack_sign_out_frame_is_the_golden_file() {
    check_golden("client-slack-sign-out.json", &client_sign_out());
}

#[test]
fn the_fred_state_frame_with_slack_rows_is_the_golden_file() {
    check_golden("fred-state-needs-you-slack.json", &fred_state_with_slack());
}

// ── What the golden frames say ────────────────────────────────────────────────

#[test]
fn the_golden_state_frames_say_what_the_documentation_promises() {
    let signed_in = serde_json::to_value(slack_state_signed_in()).unwrap();
    assert_eq!(signed_in["type"], "slack_state");
    assert_eq!(signed_in["status"]["source"], "slack");
    assert_eq!(signed_in["status"]["state"], "checked");
    assert!(signed_in["status"].get("reason").is_none());
    assert_eq!(signed_in["mark_read_available"], true);
    assert_eq!(signed_in["workspace"]["domain"], "sample-workspace");
    let sections: Vec<&str> = signed_in["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["section"].as_str().unwrap())
        .collect();
    assert_eq!(
        sections,
        ["dms", "dms", "unread", "unread", "channels"],
        "DMs, then unread channels, then the rest"
    );
    let kinds: std::collections::BTreeSet<&str> = signed_in["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["im", "mpim", "private", "public"].into_iter().collect()
    );

    let ended = serde_json::to_value(slack_state_signed_out_ended()).unwrap();
    assert_eq!(ended["status"]["state"], "signed_out");
    assert_eq!(ended["status"]["reason"], "sign_in_ended");
    assert!(ended["conversations"]
        .as_array()
        .is_none_or(|c| c.is_empty()));

    let elsewhere = serde_json::to_value(slack_state_elsewhere()).unwrap();
    assert_eq!(elsewhere["status"]["state"], "not_set_up");
    assert_eq!(elsewhere["status"]["reason"], "elsewhere");
    assert_eq!(elsewhere["elsewhere_host"], "kobe");
}

#[test]
fn the_golden_conversation_frame_carries_every_segment_kind_an_edit_files_and_a_thread() {
    let frames = [slack_conversation(), slack_conversation_thread()];
    let all = serde_json::to_value(&frames).unwrap();
    let mut kinds = std::collections::BTreeSet::new();
    fn walk(v: &Value, out: &mut std::collections::BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                if let Some(Value::String(t)) = m.get("t") {
                    out.insert(t.clone());
                }
                m.values().for_each(|c| walk(c, out));
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    walk(&all, &mut kinds);
    let want: std::collections::BTreeSet<String> = [
        "text", "mention", "group", "channel", "link", "emoji", "code", "pre", "bold", "italic",
        "strike",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(kinds, want);

    let messages = all[0]["messages"].as_array().unwrap();
    assert_eq!(messages[0]["mentions_me"], true);
    assert_eq!(messages[1]["edited"], true);
    assert_eq!(messages[2]["files"][1]["filetype"], "png");
    assert_eq!(messages[3]["reply_count"], 2);
    assert_eq!(all[1]["thread_ts"], ts_ago(300).to_string());
    // Files are names and types only.
    for file in messages[2]["files"].as_array().unwrap() {
        let keys: std::collections::BTreeSet<&str> = file
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["filetype", "name"].into_iter().collect());
    }
}

#[test]
fn the_golden_refusals_name_every_reason_and_every_op_once_with_scopes_where_they_apply() {
    let frames = serde_json::to_value(slack_result_refusals()).unwrap();
    let frames = frames.as_array().unwrap();
    let reasons: std::collections::BTreeSet<&str> =
        frames.iter().filter_map(|f| f["reason"].as_str()).collect();
    assert_eq!(
        reasons,
        [
            "not_operator_app",
            "not_signed_in",
            "bad_token_format",
            "auth_failed",
            "missing_scopes",
            "unexpected_write_scopes",
            "keychain_denied",
            "keychain_unavailable",
            "unsupported_host",
            "rate_limited",
            "beyond_newest",
            "not_found",
            "network",
            "mark_read_unavailable",
            "mark_read_older",
            "other",
        ]
        .into_iter()
        .collect()
    );
    let ops: std::collections::BTreeSet<&str> =
        frames.iter().map(|f| f["op"].as_str().unwrap()).collect();
    assert_eq!(
        ops,
        ["mark_read", "sign_in", "sign_out", "conversation"]
            .into_iter()
            .collect()
    );
    for f in frames {
        match f["reason"].as_str() {
            Some("missing_scopes") | Some("unexpected_write_scopes") => {
                assert!(!f["scopes"].as_array().unwrap().is_empty(), "{f}")
            }
            _ => assert!(f.get("scopes").is_none(), "{f}"),
        }
        assert_eq!(f["ok"], f["reason"].is_null(), "{f}");
    }
}

#[test]
fn the_golden_fred_frame_lists_slack_rows_and_a_slack_source_beside_mail_and_calendar() {
    let ServerMsg::FredState {
        needs_you: Some(list),
        sources,
        ..
    } = fred_state_with_slack()
    else {
        panic!("a FredState with a needs_you")
    };
    let kinds: Vec<NeedsYouKind> = list.rows.iter().map(|r| r.kind).collect();
    for k in [
        NeedsYouKind::SlackDm,
        NeedsYouKind::SlackMention,
        NeedsYouKind::SlackThread,
        NeedsYouKind::VipMail,
        NeedsYouKind::MeetingSoon,
    ] {
        assert!(kinds.contains(&k), "{k:?} in {kinds:?}");
    }
    let kinds: Vec<FredSourceKind> = sources.iter().map(|s| s.source).collect();
    assert_eq!(
        kinds,
        [
            FredSourceKind::Mail,
            FredSourceKind::Calendar,
            FredSourceKind::Slack
        ]
    );
}

#[test]
fn the_golden_sign_in_frames_hold_only_obviously_fake_tokens() {
    let text = rendered(&client_sign_in());
    for line in text.lines().filter(|l| l.contains("_token")) {
        assert!(line.contains("FAKE"), "{line}");
    }
}

// ── Decoding the golden client frames ────────────────────────────────────────

#[test]
fn the_golden_client_frames_decode_to_the_verbs_they_name() {
    let read = |name: &str| -> Vec<ClientMsg> {
        serde_json::from_str(&std::fs::read_to_string(dir().join(name)).unwrap()).unwrap()
    };
    let sign_in = read("client-slack-sign-in.json");
    assert!(matches!(
        &sign_in[0],
        ClientMsg::SlackSignIn { app_token: Some(a), user_token, operator_nonce: Some(n), .. }
            if a.expose() == "xapp-FAKE-0000-app" && user_token.expose() == "xoxp-FAKE-0000-user"
                && n == "nonce-FAKE-0000"
    ));
    assert!(matches!(
        &sign_in[1],
        ClientMsg::SlackSignIn {
            app_token: None,
            ..
        }
    ));
    let mark = read("client-slack-mark-read.json");
    assert!(matches!(
        &mark[1],
        ClientMsg::SlackMarkRead {
            thread_ts: Some(_),
            ..
        }
    ));
    let req = read("client-slack-conversation-request.json");
    assert!(matches!(
        &req[1],
        ClientMsg::SlackConversationRequest {
            before: Some(_),
            limit: 20,
            ..
        }
    ));
    assert!(matches!(
        read("client-slack-sign-out.json")[0],
        ClientMsg::SlackSignOut { .. }
    ));
}

// ── Compatibility ─────────────────────────────────────────────────────────────

#[test]
fn words_the_daemon_does_not_know_decode_to_unknown_instead_of_failing_the_frame() {
    // A refusal, an op, a state reason, a segment, a conversation kind and a
    // section from a newer daemon.
    let result: ServerMsg = serde_json::from_value(json!({
        "type": "slack_result", "request_id": "r", "op": "post_message",
        "ok": false, "reason": "workspace_on_fire"
    }))
    .unwrap();
    assert!(matches!(
        result,
        ServerMsg::SlackResult {
            op: SlackOp::Unknown,
            ok: false,
            reason: Some(SlackRefusal::Unknown),
            ..
        }
    ));

    let state: ServerMsg = serde_json::from_value(json!({
        "type": "slack_state",
        "status": {"source": "slack", "state": "signed_out", "reason": "brand_new_reason"},
        "conversations": [{
            "id": "C1", "kind": "hologram", "name": "n", "unread": 0, "mentions": 0,
            "section": "pinned"
        }]
    }))
    .unwrap();
    let ServerMsg::SlackState {
        status,
        conversations,
        ..
    } = state
    else {
        panic!("a slack_state")
    };
    assert_eq!(status.reason, Some(FredStateReason::Unknown));
    assert_eq!(status.state, FredSourceState::SignedOut);
    assert_eq!(conversations[0].kind, SlackConvKind::Unknown);
    assert_eq!(conversations[0].section, SlackSection::Unknown);

    let conversation: ServerMsg = serde_json::from_value(json!({
        "type": "slack_conversation", "request_id": "r", "conversation": "C1",
        "messages": [{
            "ts": "1796914800.000100", "user_name": "n", "at": "2026-12-10T15:00:00Z",
            "segments": [
                {"t": "text", "text": "hello"},
                {"t": "hologram", "depth": 3},
                {"t": "bold", "children": [{"t": "sparkle"}]}
            ],
            "a_field_from_the_future": true
        }],
        "has_more": false
    }))
    .unwrap();
    let ServerMsg::SlackConversation { messages, .. } = conversation else {
        panic!("a slack_conversation")
    };
    assert_eq!(messages[0].segments[1], SegmentWire::Unknown);
    assert_eq!(
        messages[0].segments[2],
        SegmentWire::Bold {
            children: vec![SegmentWire::Unknown]
        }
    );

    for (word, want) in [
        ("sign_in_ended", FredStateReason::SignInEnded),
        ("keychain_denied", FredStateReason::KeychainDenied),
        ("socket_mode_off", FredStateReason::SocketModeOff),
        ("app_token_invalid", FredStateReason::AppTokenInvalid),
        ("elsewhere", FredStateReason::Elsewhere),
        ("unsupported", FredStateReason::Unsupported),
        ("something_else", FredStateReason::Unknown),
    ] {
        let got: FredStateReason = serde_json::from_value(json!(word)).unwrap();
        assert_eq!(got, want, "{word}");
        if want != FredStateReason::Unknown {
            assert_eq!(serde_json::to_value(want).unwrap(), json!(word));
        }
    }
}

#[test]
fn frames_with_only_their_required_fields_decode_with_the_defaults() {
    let state: ServerMsg = serde_json::from_value(json!({
        "type": "slack_state",
        "status": {"source": "slack", "state": "not_set_up"}
    }))
    .unwrap();
    let ServerMsg::SlackState {
        status,
        workspace,
        me,
        elsewhere_host,
        mark_read_available,
        conversations,
    } = state
    else {
        panic!("a slack_state")
    };
    assert_eq!(status.reason, None);
    assert!(workspace.is_none() && me.is_none() && elsewhere_host.is_none());
    assert!(!mark_read_available && conversations.is_empty());

    let result: ServerMsg = serde_json::from_value(json!({
        "type": "slack_result", "request_id": "r", "op": "sign_in", "ok": true
    }))
    .unwrap();
    assert!(matches!(
        result,
        ServerMsg::SlackResult { reason: None, ref scopes, .. } if scopes.is_empty()
    ));

    let sign_in: ClientMsg = serde_json::from_value(json!({
        "type": "slack_sign_in", "request_id": "r", "user_token": "xoxp-FAKE-1"
    }))
    .unwrap();
    assert!(matches!(
        sign_in,
        ClientMsg::SlackSignIn {
            app_token: None,
            ..
        }
    ));
}

/// What an older Mac decodes a source status into: no `reason`.
#[derive(Debug, Deserialize)]
struct OldFredSourceStatus {
    source: String,
    state: String,
    #[serde(default)]
    has_data: bool,
}

/// What an older Mac decodes a FredState into: no `needs_you`, no `sources`.
#[derive(Debug, Deserialize)]
struct OldFredState {
    mailbox: Value,
    calendar: Value,
}

#[test]
fn an_older_reader_without_the_reason_field_still_decodes_fred_state_and_its_sources() {
    let new = serde_json::to_value(fred_state_with_slack()).unwrap();
    let old: OldFredState = serde_json::from_value(new.clone()).expect("forward compatible");
    assert!(old.mailbox.is_object() && old.calendar.is_object());

    let sources = new["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 3);
    for s in sources {
        let old: OldFredSourceStatus =
            serde_json::from_value(s.clone()).expect("a status without `reason` decodes");
        assert!(!old.source.is_empty() && !old.state.is_empty());
        let _ = old.has_data;
    }

    // And an old daemon's status (no reason) decodes in the new reader.
    let status: FredSourceStatus =
        serde_json::from_value(json!({"source": "mail", "state": "checked"})).unwrap();
    assert_eq!(status.reason, None);
}

#[test]
fn a_status_without_a_reason_serialises_exactly_as_it_did_before_slack() {
    let status = FredSourceStatus {
        source: FredSourceKind::Mail,
        state: FredSourceState::Checked,
        checked_at: None,
        retry_at: None,
        failing_accounts: Vec::new(),
        has_data: true,
        reason: None,
    };
    let v = serde_json::to_value(&status).unwrap();
    assert!(v.get("reason").is_none(), "{v}");
}

#[test]
fn the_wire_words_of_slack_are_the_documented_snake_case() {
    for (value, word) in [
        (
            serde_json::to_value(SlackOp::MarkRead).unwrap(),
            "mark_read",
        ),
        (serde_json::to_value(SlackOp::SignIn).unwrap(), "sign_in"),
        (serde_json::to_value(SlackOp::SignOut).unwrap(), "sign_out"),
        (
            serde_json::to_value(SlackOp::Conversation).unwrap(),
            "conversation",
        ),
        (
            serde_json::to_value(SlackRefusal::UnexpectedWriteScopes).unwrap(),
            "unexpected_write_scopes",
        ),
        (
            serde_json::to_value(SlackRefusal::MarkReadUnavailable).unwrap(),
            "mark_read_unavailable",
        ),
        (
            serde_json::to_value(SlackRefusal::MarkReadOlder).unwrap(),
            "mark_read_older",
        ),
        (
            serde_json::to_value(FredStateReason::SignInEnded).unwrap(),
            "sign_in_ended",
        ),
        (
            serde_json::to_value(NeedsYouKind::SlackDm).unwrap(),
            "slack_dm",
        ),
    ] {
        assert_eq!(value, json!(word));
    }
    let frame = |msg: &ServerMsg| serde_json::to_value(msg).unwrap()["type"].clone();
    assert_eq!(frame(&slack_state_signed_in()), "slack_state");
    assert_eq!(frame(&slack_conversation()), "slack_conversation");
    assert_eq!(frame(&slack_result_refusals()[0]), "slack_result");
    let client = |msg: &ClientMsg| serde_json::to_value(msg).unwrap()["type"].clone();
    assert_eq!(client(&client_sign_in()[0]), "slack_sign_in");
    assert_eq!(client(&client_sign_out()[0]), "slack_sign_out");
    assert_eq!(client(&client_mark_read()[0]), "slack_mark_read");
    assert_eq!(
        client(&client_conversation_request()[0]),
        "slack_conversation_request"
    );
}
