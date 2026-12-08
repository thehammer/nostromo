//! The privacy proof of the approval notification (device approvals slice 2b,
//! P2b-8): what a held tool-permission prompt says stays on the Mac and on the
//! card of a device that may answer it, and the notification a phone is sent
//! says nothing about it.
//!
//! The scenario, built on the rig of `tests/approval_cards_privacy.rs`:
//!
//! * a personal satellite with the "Approvals from devices" switch on holds, in
//!   one session, a **Bash** request whose command carries marker A and an
//!   **Edit** request whose file path carries marker B; the session's working
//!   directory and the focus's project path carry marker C. The markers are
//!   assembled at run time, so no literal is in this source;
//! * the primary runs the real push engine (`Server::start_push`, which wires
//!   the eligibility the daemon injects), pointed at a wiremock relay and a
//!   temporary state directory, with a short `approval_grace_secs`;
//! * three paired phones, all registered for push with
//!   `capabilities.approvals: true`:
//!   **A** holds Act, is accepted by the satellite and is attached to the
//!   session asking for cards (its two cards' `card_id`, `stall_id`, `nonce` and
//!   `card_digest` are captured, and it answers both); **B** holds Act and is
//!   accepted but is not attached (it is the device the alert is for); **C**
//!   holds Act but has not been accepted by the satellite (it may not answer);
//! * a second, **work**-egress satellite holds a request carrying the same
//!   marker, with its switch on too.
//!
//! None of the markers or card values may appear in: any relay request body;
//! the engine's state directory (the sent log and the devices file); any
//! `push_waiting` or `push_detail` frame; any log line at any level (TRACE
//! included); the phones' `approval_pending` frames (which also lack the four
//! fields a personal satellite stamps for the push engine).
//!
//! The session's **tag** reaches exactly one place: the `push_detail` reply to a
//! device that may answer. Never a relay body, never the state directory, never
//! a `push_detail` to one that may not, never a log line at INFO or above (see
//! [`exempt_from_the_tag_log_rule`] for the one satellite-local line that
//! already names a tag).
//!
//! The work satellite's request produces no stamped field on the primary's
//! channel, no approval item and no relay request.
//!
//! ## Which leg is covered where
//!
//! * "Pushed at all", the alert's exact text, level and the withdrawal are
//!   covered by `tests/push_approval_engine.rs` on a fabricated clock, and the rendered
//!   texts by `tests/push_approval_fixtures.rs`. This file does assert that an
//!   approval alert really reaches the relay for the right device, because
//!   every "nothing leaks" assertion about a relay body is empty otherwise.
//! * The engine has to have heard from the host for 10 s before an approval for
//!   it may be pushed (`APPROVAL_SEED_WINDOW`, D8: an approval already waiting
//!   when the daemon starts is counted, never pushed). The rig runs in real time
//!   (the satellite, the uplink and the engine's one-second tick are real), so
//!   the scenario waits about 11.5 s before it holds the requests and takes about
//!   25 s in all. It is run once per process and shared by the tests below.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

include!("support/act_world.rs");
include!("support/approvals_helpers.rs");

use nostromo::config::PushConfig;
use nostromo::push::vocab::{conforms, VocabContext};
use nostromo::push::wire::{HostClass, PushCapabilities, PushEnvironment};
use nostromo::push::ConfigSource;
use tokio::sync::broadcast::error::TryRecvError;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A unique string that is not in this file's text.
fn marker(what: &str) -> String {
    [
        "mark",
        "er-",
        what,
        "-",
        &uuid::Uuid::new_v4().simple().to_string(),
    ]
    .concat()
}

const APNS_A: &str = "abababababababababababababababababababababababababababababababab";
const APNS_B: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
const APNS_C: &str = "efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef";

// ── the world ─────────────────────────────────────────────────────────────────

/// An idle session of the hermetic fake `claude` under `tag` on `sat`, whose
/// working directory is `cwd` (`spawn_fake_session` picks its own).
fn spawn_session_in(sat: &Sat, tag: &str, cwd: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake_dir = sat.tmp.path().join("fake-focus");
    std::fs::create_dir_all(fake_dir.join("fixtures")).unwrap();
    let wrapper = fake_dir.join("claude");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nFAKE_CLAUDE_LOG_DIR='{}' FAKE_CLAUDE_FIXTURE_DIR='{}' exec python3 -I '{FAKE_CLI}' \"$@\"\n",
            fake_dir.display(),
            fake_dir.join("fixtures").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(CLAUDE_BIN_ENV, &wrapper);
    std::fs::create_dir_all(cwd).unwrap();
    sat.session_mgr
        .lock()
        .unwrap()
        .spawn_session(
            tag.into(),
            "cody".into(),
            "View".into(),
            Some(cwd.to_path_buf()),
            None,
            false,
        )
        .expect("the session starts");
    fake_dir
}

/// A paired phone that holds Act and that `sat`'s human has accepted.
async fn accepted_phone(
    primary: &Rig,
    admin: &mut Conn,
    app: &mut App,
    name: &str,
) -> (Phone, DeviceKey) {
    let mut phone = Phone::new(primary, name).await;
    let key = DeviceKey::new();
    grant_act(admin, &mut phone, &key).await;
    app.accept_and_check(&phone.id, &key, true).await;
    phone
        .state("the host accepting", |s| s.hosts == [HOST])
        .await;
    (phone, key)
}

/// `RegisterPush` with `capabilities.approvals: true`, as the app sends it.
async fn register_for_push(phone: &mut Phone, apns_token: &str) {
    phone
        .conn
        .send(&ClientMsg::RegisterPush {
            apns_token: apns_token.to_string(),
            environment: PushEnvironment::Sandbox,
            tz: "UTC".into(),
            capabilities: PushCapabilities {
                approvals: true,
                ..Default::default()
            },
        })
        .await;
    phone
        .conn
        .next_matching("PushStatus", |m| matches!(m, ServerMsg::PushStatus(_)))
        .await;

    // The rig runs on the REAL clock, so its phones must not be subject to quiet
    // hours (22:00-07:00 by default): the engine would rightly hold every alert
    // and the rig would fail for nine hours a night. Turn them off, explicitly.
    let mut prefs = nostromo::push::wire::PushPrefs {
        tz: "UTC".into(),
        ..Default::default()
    };
    prefs.quiet.enabled = false;
    phone.conn.send(&ClientMsg::SetPushPrefs { prefs }).await;
    let status = phone
        .conn
        .next_matching("PushStatus", |m| matches!(m, ServerMsg::PushStatus(_)))
        .await;
    let ServerMsg::PushStatus(body) = status else {
        unreachable!()
    };
    let now = chrono::Utc::now().time();
    assert!(
        !(body.prefs.quiet.enabled && nostromo::push::schedule::in_quiet(now, &body.prefs.quiet)),
        "the rig's phone ({apns_token:.8}) is inside a quiet window at {now} UTC \
         (quiet hours {}-{}, enabled={}): the engine would hold every alert; \
         the rig must turn quiet hours off",
        body.prefs.quiet.start,
        body.prefs.quiet.end,
        body.prefs.quiet.enabled,
    );
}

/// List the host's focuses, attach to `tag` asking for approval cards, read the
/// snapshot.
async fn attach_with_cards(conn: &mut Conn, tag: &str) {
    conn.send(&ClientMsg::FocusList {
        host: Some(HOST.into()),
    })
    .await;
    conn.next_matching("the focus list", |m| {
        matches!(m, ServerMsg::FocusListResp { .. })
    })
    .await;
    conn.send(&ClientMsg::SessionAttach {
        tag: tag.into(),
        host: Some(HOST.into()),
        approval_cards: true,
    })
    .await;
    conn.next_matching("the transcript snapshot", |m| {
        matches!(m, ServerMsg::SessionTurns { .. })
    })
    .await;
}

/// One fixture the fake CLI replays: a Bash and an Edit request, held together.
fn two_requests(command: &str, edited_path: &str) -> Value {
    let bash = json!({ "command": command, "description": "d" });
    let edit = json!({ "file_path": edited_path, "old_string": "x", "new_string": "y" });
    let request = |id: &str, tool: &str, input: &Value| {
        json!({
            "subtype": "can_use_tool", "tool_name": tool, "display_name": tool,
            "input": input, "description": "d", "decision_reason_type": "rule",
            "tool_use_id": id,
        })
    };
    json!({
        "description": "a Bash and an Edit, held at once",
        "tool_uses": [
            { "id": "toolu_a", "name": "Bash", "input": bash },
            { "id": "toolu_b", "name": "Edit", "input": edit },
        ],
        "requests": [
            { "request": request("toolu_a", "Bash", &bash) },
            { "request": request("toolu_b", "Edit", &edit) },
        ],
    })
}

/// Every file under `dir`, with its text.
fn read_tree(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            read_tree(&path, out);
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.push((path, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

fn relay_posts_to(posts: &[Value], apns_token: &str) -> Vec<Value> {
    posts
        .iter()
        .filter(|p| p["apns_token"] == apns_token)
        .cloned()
        .collect()
}

/// Poll the relay until a request `pred` accepts arrives, for at most `limit`.
async fn relay_gets(
    relay: &MockServer,
    limit: Duration,
    pred: impl Fn(&Value) -> bool,
) -> Option<Value> {
    let start = Instant::now();
    loop {
        let posts = relay.received_requests().await.unwrap_or_default();
        for post in posts {
            if let Ok(body) = serde_json::from_slice::<Value>(&post.body) {
                if pred(&body) {
                    return Some(body);
                }
            }
        }
        if start.elapsed() > limit {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

// ── what the scenario left behind ────────────────────────────────────────────

struct Observed {
    /// The three markers: the Bash command, the Edit's path, the session's path.
    markers: [String; 3],
    /// The captured cards' `card_id`, `stall_id`, `nonce` and `card_digest`.
    card_values: Vec<(String, String)>,
    cards: usize,
    /// The session's tag on the satellite.
    tag: String,
    /// The relay requests, as received, and as JSON.
    relay_bodies: Vec<String>,
    relay_posts: Vec<Value>,
    /// The engine's state directory: the sent log, the devices file.
    state_files: Vec<(PathBuf, String)>,
    /// Every frame each phone was sent, as the daemon wrote it.
    a: Vec<String>,
    b: Vec<String>,
    c: Vec<String>,
    /// The primary's own broadcast channel (what the engine reads).
    primary_broadcast: Vec<String>,
    /// Every log line of the process, TRACE included.
    logs: String,
}

impl Observed {
    /// Everything a request says or a card holds, with a name for the failure.
    fn secrets(&self) -> Vec<(String, String)> {
        let mut all = vec![
            ("the Bash command".to_string(), self.markers[0].clone()),
            ("the Edit's file path".to_string(), self.markers[1].clone()),
            ("the session's path".to_string(), self.markers[2].clone()),
        ];
        for (what, value) in &self.card_values {
            all.push((what.clone(), value.clone()));
        }
        all
    }

    /// The names of the secrets that `text` holds.
    fn holds(&self, text: &str) -> Vec<String> {
        self.secrets()
            .into_iter()
            .filter(|(_, value)| text.contains(value.as_str()))
            .map(|(what, _)| what)
            .collect()
    }
}

fn frames_of_type(frames: &[String], kind: &str) -> Vec<Value> {
    frames
        .iter()
        .filter_map(|f| serde_json::from_str::<Value>(f).ok())
        .filter(|v| v["type"] == kind)
        .collect()
}

static OBSERVED: tokio::sync::OnceCell<Observed> = tokio::sync::OnceCell::const_new();

/// The scenario, run once per process.
async fn observed() -> &'static Observed {
    OBSERVED.get_or_init(scenario).await
}

async fn scenario() -> Observed {
    install_log_capture();
    let markers = [marker("a"), marker("b"), marker("c")];
    let tag = format!("focus-{}", uuid::Uuid::new_v4().simple());

    // The primary, running the push engine against a relay that accepts everything.
    let primary = Rig::with_sessions().await;
    let relay = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"apns_status": 200})))
        .mount(&relay)
        .await;
    let relay_token = primary.tmp.path().join("relay-token");
    std::fs::write(&relay_token, "fake-relay-token\n").unwrap();
    let state_dir = primary.tmp.path().join("push");
    let mut cfg = PushConfig {
        relay_url: Some(relay.uri()),
        relay_token_path: Some(relay_token),
        state_dir: Some(state_dir.clone()),
        approval_grace_secs: Some(1),
        ..Default::default()
    };
    cfg.hosts.insert(HOST.into(), HostClass::Personal);
    cfg.hosts.insert("wk".into(), HostClass::Work);
    let source: ConfigSource = Arc::new(move || cfg.clone());
    // Before any satellite joins, so the engine hears of `sat` when it connects.
    assert!(primary.server.start_push(source, "tokyo".into()));
    let mut primary_rx = primary.server.tx.subscribe();

    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let sat = join_with(&primary, HOST, Egress::Personal, true, &Opts::default()).await;
    let heard_from = Instant::now();
    let mut app = App::connect(&sat.socket).await;
    sat.server.device_approvals().configure(true, None);

    let (mut a, a_key) = accepted_phone(&primary, &mut admin, &mut app, "Phone A").await;
    let (mut b, _) = accepted_phone(&primary, &mut admin, &mut app, "Phone B").await;
    // C holds Act, but this satellite has not accepted it.
    let mut c = Phone::new(&primary, "Phone C").await;
    grant_act(&mut admin, &mut c, &DeviceKey::new()).await;

    // The session: its working directory and its focus's project path carry marker C.
    let _sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
    let cwd = sat.tmp.path().join(format!("proj-{}", markers[2]));
    let fake = spawn_session_in(&sat, &tag, &cwd);
    open_registry(&sat, &[(tag.as_str(), cwd.to_str().unwrap())]);

    // A work satellite with a prompt of its own that carries the same markers.
    let work = join_with(&primary, "wk", Egress::Work, true, &Opts::default()).await;
    work.server.device_approvals().configure(true, None);
    let mut work_app = App::connect(&work.socket).await;
    let work_fake = spawn_fake_session(&work, "cody-w");
    open_registry(&work, &[("cody-w", "/code/blog")]);
    let _work_sessions = SatelliteSessions(Arc::clone(&work.session_mgr));

    register_for_push(&mut a, APNS_A).await;
    register_for_push(&mut b, APNS_B).await;
    register_for_push(&mut c, APNS_C).await;
    attach_with_cards(&mut a.conn, &tag).await;

    // The engine pushes an approval only for a host it has heard from for 10 s.
    while heard_from.elapsed() < Duration::from_millis(11_500) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        for conn in [&mut a.conn, &mut b.conn, &mut c.conn] {
            conn.sync().await;
        }
    }

    // Two requests are held in the session; the work satellite holds one too.
    let command = format!("echo {}", markers[0]);
    let edited = format!("/work/src/{}.rs", markers[1]);
    std::fs::write(
        fake.join("fixtures").join("two.json"),
        serde_json::to_string(&two_requests(&command, &edited)).unwrap(),
    )
    .unwrap();
    say(&sat, &tag, "please FIXTURE:two");
    let _ = app.next_request().await;
    let _ = app.next_request().await;
    write_fixture(
        &work_fake,
        "held_w",
        "Bash",
        json!({ "command": command, "description": "d" }),
        None,
    );
    say(&work, "cody-w", "please FIXTURE:held_w");
    let _ = work_app.next_request().await;

    // A's two cards.
    let mut cards: Vec<DeviceApprovalCardWire> = Vec::new();
    while cards.len() < 2 {
        let m = within(
            &mut a.conn,
            Duration::from_secs(10),
            "an approval card",
            |m| card_of(m).is_some(),
        )
        .await;
        let card = card_of(&m).unwrap();
        if !cards.iter().any(|c| c.card_id == card.card_id) {
            cards.push(card);
        }
    }

    // The alert: it is for B (A is attached with cards; C may not answer).
    let alert = relay_gets(&relay, Duration::from_secs(20), |p| {
        p["apns_token"] == APNS_B && p["data"]["kind"] == "approval"
    })
    .await;
    let item_ref = match &alert {
        Some(p) => p["data"]["item"].as_str().unwrap().to_string(),
        None => panic!(
            "no approval alert reached the device that may answer within 20 s; the relay was sent: {:#?}",
            relay.received_requests().await.unwrap_or_default().iter()
                .map(|r| String::from_utf8_lossy(&r.body).into_owned())
                .collect::<Vec<_>>()
        ),
    };

    // What every phone is told while it waits.
    for conn in [&mut a.conn, &mut b.conn, &mut c.conn] {
        conn.send(&ClientMsg::PushWaiting).await;
        conn.next_matching("PushWaiting", |m| {
            matches!(m, ServerMsg::PushWaiting { .. })
        })
        .await;
        conn.send(&ClientMsg::PushDetail {
            item_ref: item_ref.clone(),
        })
        .await;
        conn.next_matching("PushDetail", |m| matches!(m, ServerMsg::PushDetail { .. }))
            .await;
    }

    // A answers both cards (a Deny), so the answer path's logging is in the capture.
    let signer = Signer::new(&a_key, &a.id);
    for card in &cards {
        let msg = signer.approve(HOST, &tag, card, "deny", real_now_ms());
        let id = approve_id(&msg);
        a.conn.send(&msg).await;
        let story = a.story(&id).await;
        assert_eq!(
            story.last().map(|o| o.0),
            Some(ActState::Answered),
            "{story:?}"
        );
    }
    // The withdrawal follows (not asserted here; it is in the relay's record if it came).
    let _ = relay_gets(&relay, Duration::from_secs(8), |p| {
        p["data"]["resolved"] == true
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    for conn in [&mut a.conn, &mut b.conn, &mut c.conn] {
        conn.sync().await;
    }

    let mut primary_broadcast = Vec::new();
    loop {
        match primary_rx.try_recv() {
            Ok(m) => primary_broadcast.push(serde_json::to_string(&m).unwrap()),
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    let received = relay.received_requests().await.unwrap_or_default();
    let relay_bodies: Vec<String> = received
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    let relay_posts: Vec<Value> = relay_bodies
        .iter()
        .filter_map(|b| serde_json::from_str(b).ok())
        .collect();
    let mut state_files = Vec::new();
    read_tree(&state_dir, &mut state_files);
    let mut card_values = Vec::new();
    for (i, card) in cards.iter().enumerate() {
        card_values.push((format!("card {i}'s card_id"), card.card_id.clone()));
        card_values.push((format!("card {i}'s stall_id"), card.stall_id.clone()));
        card_values.push((format!("card {i}'s nonce"), card.nonce.clone()));
        card_values.push((format!("card {i}'s card_digest"), card.card_digest.clone()));
    }

    Observed {
        markers,
        card_values,
        cards: cards.len(),
        tag,
        relay_bodies,
        relay_posts,
        state_files,
        a: a.conn.raw.clone(),
        b: b.conn.raw.clone(),
        c: c.conn.raw.clone(),
        primary_broadcast,
        logs: captured_logs(),
    }
}

// ── the alert exists, so that "nothing leaks" is not vacuous ─────────────────

#[tokio::test]
async fn an_approval_alert_reaches_the_device_that_may_answer_and_no_other_in_the_closed_vocabulary(
) {
    let o = observed().await;
    assert_eq!(o.cards, 2, "the setup held a Bash and an Edit request");

    let to_b = relay_posts_to(&o.relay_posts, APNS_B);
    let alerts: Vec<&Value> = to_b
        .iter()
        .filter(|p| p["data"]["kind"] == "approval" && p.get("title").is_some())
        .collect();
    assert!(!alerts.is_empty(), "no approval alert for B: {to_b:#?}");
    let first = alerts[0];
    assert_eq!(first["title"], "Approval · sat", "{first}");
    let body = first["body"].as_str().unwrap();
    assert!(
        body == "A session is waiting for your approval"
            || body == "A session is waiting for your approval · 2 requests",
        "{body}"
    );
    assert_eq!(first["interruption_level"], "time-sensitive", "{first}");
    assert_eq!(first["mutable_content"], false, "{first}");
    let data = first["data"].as_object().unwrap();
    assert!(
        data.keys()
            .all(|k| ["item", "kind", "host", "resolved"].contains(&k.as_str())),
        "{data:?}"
    );

    // Everything any request says is in the closed vocabulary.
    let vocab = VocabContext {
        hosts: vec![HOST.into()],
        repos: vec![],
    };
    for post in &o.relay_posts {
        for field in ["title", "body"] {
            if let Some(text) = post.get(field).and_then(Value::as_str) {
                assert!(
                    conforms(text, &vocab).is_ok(),
                    "{field} {text:?} is not in the closed vocabulary: {post}"
                );
            }
        }
    }

    // The device that has not been accepted by the satellite is sent nothing.
    assert!(
        relay_posts_to(&o.relay_posts, APNS_C).is_empty(),
        "a device that may not answer was pushed: {:#?}",
        relay_posts_to(&o.relay_posts, APNS_C)
    );
}

// ── nothing a request says, or a card holds, leaves ──────────────────────────

#[tokio::test]
async fn nothing_a_request_says_or_a_card_holds_reaches_the_relay_the_state_files_or_a_phones_push_frames(
) {
    let o = observed().await;
    let mut leaks: Vec<String> = Vec::new();

    for (i, body) in o.relay_bodies.iter().enumerate() {
        for what in o.holds(body) {
            leaks.push(format!("relay request {i} holds {what}: {body}"));
        }
    }

    // The sent log and the devices file exist (so this is not about nothing).
    let names: Vec<String> = o
        .state_files
        .iter()
        .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().any(|n| n == "sent.jsonl"), "{names:?}");
    assert!(names.iter().any(|n| n == "devices.json"), "{names:?}");
    for (file, text) in &o.state_files {
        for what in o.holds(text) {
            leaks.push(format!("{} holds {what}", file.display()));
        }
    }

    // `push_waiting` and `push_detail`, to every phone.
    for (who, frames) in [("A", &o.a), ("B", &o.b), ("C", &o.c)] {
        for kind in ["push_waiting", "push_detail"] {
            let sent = frames_of_type(frames, kind);
            assert!(!sent.is_empty(), "{who} was sent no {kind}");
            for frame in sent {
                for what in o.holds(&frame.to_string()) {
                    leaks.push(format!("a {kind} to {who} holds {what}: {frame}"));
                }
            }
        }
    }
    // An approval's `push_detail` never carries text.
    for (who, frames) in [("A", &o.a), ("B", &o.b), ("C", &o.c)] {
        for frame in frames_of_type(frames, "push_detail") {
            if frame["waiting"] == true {
                assert!(
                    frame.get("text").is_none_or(Value::is_null),
                    "a push_detail to {who} carries text: {frame}"
                );
            }
        }
    }

    assert!(leaks.is_empty(), "{leaks:#?}");
}

#[tokio::test]
async fn no_log_line_at_any_level_carries_a_request_a_path_or_a_card_value() {
    let o = observed().await;
    let leaks: Vec<String> = o
        .logs
        .lines()
        .flat_map(|line| {
            o.holds(line)
                .into_iter()
                .map(move |what| format!("{what} in a log line: {line}"))
        })
        .collect();
    assert!(leaks.is_empty(), "{leaks:#?}");
}

#[tokio::test]
async fn a_phones_approval_pending_frames_carry_no_push_facts_and_no_request_text() {
    let o = observed().await;
    for (who, frames) in [("A", &o.a), ("B", &o.b)] {
        let pending: Vec<Value> = frames_of_type(frames, "approval_pending")
            .into_iter()
            .filter(|f| f["tag"] == o.tag.as_str())
            .collect();
        assert!(
            !pending.is_empty(),
            "{who} was never sent the session's approval_pending"
        );
        for frame in pending {
            for field in ["devices_may_answer", "agent_class", "repo", "repo_owner"] {
                assert!(
                    frame.get(field).is_none(),
                    "{who}'s approval_pending carries {field}: {frame}"
                );
            }
            if let Some(what) = o.holds(&frame.to_string()).first() {
                panic!("{who}'s approval_pending holds {what}: {frame}");
            }
        }
    }
}

// ── the tag ──────────────────────────────────────────────────────────────────

/// The level and target of the log event a line belongs to (continuation lines
/// belong to the event before them).
fn log_events(logs: &str) -> Vec<(String, String, &str)> {
    let mut current = ("TRACE".to_string(), String::new());
    let mut out = Vec::new();
    for line in logs.lines() {
        let mut words = line.split_whitespace();
        if let Some(level) = words.next() {
            if ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"].contains(&level) {
                let target = words.next().unwrap_or("").trim_end_matches(':');
                current = (level.to_string(), target.to_string());
            }
        }
        out.push((current.0.clone(), current.1.clone(), line));
    }
    out
}

/// The satellite's own session manager logs `session spawned` with the tag at
/// INFO, on the Mac that owns the session. That is not the push path and is
/// unchanged; everything else that names the tag at INFO or above is a leak.
fn exempt_from_the_tag_log_rule(target: &str) -> bool {
    target.starts_with("nostromo::ipc::session_manager")
}

#[tokio::test]
async fn the_session_tag_reaches_only_the_push_detail_of_a_device_that_may_answer() {
    let o = observed().await;
    let tag = o.tag.as_str();

    // It does reach a device that may answer, in `push_detail` (and nowhere else
    // on the push path), so the app can open the session after a tap.
    for (who, frames) in [("A", &o.a), ("B", &o.b)] {
        let details: Vec<Value> = frames_of_type(frames, "push_detail")
            .into_iter()
            .filter(|f| f["waiting"] == true)
            .collect();
        assert!(!details.is_empty(), "{who} was told nothing is waiting");
        for d in details {
            assert_eq!(d["tag"], tag, "{who}'s push_detail names the session: {d}");
        }
    }

    // It never reaches a device that may not answer.
    for frame in frames_of_type(&o.c, "push_detail") {
        assert!(
            frame.get("tag").is_none() && !frame.to_string().contains(tag),
            "a push_detail to a device that may not answer carries the tag: {frame}"
        );
    }
    // Nor does any `push_waiting` carry it, to anyone.
    for (who, frames) in [("A", &o.a), ("B", &o.b), ("C", &o.c)] {
        for frame in frames_of_type(frames, "push_waiting") {
            assert!(
                !frame.to_string().contains(tag),
                "a push_waiting to {who} carries the tag: {frame}"
            );
        }
    }

    // Never the relay, never the engine's files.
    for body in &o.relay_bodies {
        assert!(
            !body.contains(tag),
            "a relay request carries the tag: {body}"
        );
    }
    for (file, text) in &o.state_files {
        assert!(
            !text.contains(tag),
            "{} holds the session's tag",
            file.display()
        );
    }

    // Never a log line at INFO or above, outside the satellite's own session manager.
    let leaks: Vec<String> = log_events(&o.logs)
        .into_iter()
        .filter(|(level, target, line)| {
            ["INFO", "WARN", "ERROR"].contains(&level.as_str())
                && !exempt_from_the_tag_log_rule(target)
                && line.contains(tag)
        })
        .map(|(level, target, line)| format!("{level} {target}: {line}"))
        .collect();
    assert!(leaks.is_empty(), "{leaks:#?}");
}

// ── a work satellite ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_work_egress_satellites_request_yields_no_stamped_field_no_approval_item_and_no_push() {
    let o = observed().await;

    // The control: the personal satellite's frame, on the primary's own channel
    // (the one the engine reads), does carry the facts. The phones never see them.
    let channel: Vec<Value> = o
        .primary_broadcast
        .iter()
        .filter_map(|f| serde_json::from_str::<Value>(f).ok())
        .filter(|v| v["type"] == "approval_pending")
        .collect();
    assert!(
        channel.iter().any(|f| f["host"] == HOST
            && f["devices_may_answer"] == true
            && f["count"].as_u64() > Some(0)),
        "the personal satellite stamped nothing for the engine: {channel:#?}"
    );

    // The work satellite's own frame did reach the primary (a count with a
    // pseudonymous tag) and carries none of the four fields.
    let work: Vec<&Value> = channel.iter().filter(|f| f["host"] == "wk").collect();
    assert!(
        !work.is_empty(),
        "the work satellite's approval_pending never reached the primary: {channel:#?}"
    );
    for frame in work {
        for field in ["devices_may_answer", "agent_class", "repo", "repo_owner"] {
            assert!(
                frame.get(field).is_none(),
                "a work satellite's frame carries {field}: {frame}"
            );
        }
    }

    // No approval item on the work host, for any phone.
    for (who, frames) in [("A", &o.a), ("B", &o.b), ("C", &o.c)] {
        for frame in frames_of_type(frames, "push_waiting") {
            let items = frame["items"].as_array().cloned().unwrap_or_default();
            assert!(
                items.iter().all(|i| i["host"] != "wk"),
                "{who} is told an item waits on the work host: {frame}"
            );
        }
    }

    // No relay request about it.
    for post in &o.relay_posts {
        assert!(
            post["data"]["host"] != "wk"
                && !post["title"].as_str().unwrap_or_default().contains("wk"),
            "a push about the work satellite: {post}"
        );
    }
}

// ── keeping a session while its request is held ──────────────────────────────

/// `Keep on This Mac` inside the grace: the satellite cannot send a count of 0 for a
/// kept session (it stops being published), so the primary's `session_shared` rule is what
/// stops the push. Two sessions hold a request; one is kept at once, the other (the control,
/// so that the silence is not vacuous) is not.
#[tokio::test]
async fn keeping_a_session_inside_the_grace_sends_no_push_and_leaks_no_tag() {
    let kept_tag = format!("focus-{}", uuid::Uuid::new_v4().simple());
    let open_tag = format!("focus-{}", uuid::Uuid::new_v4().simple());
    let primary = Rig::with_sessions().await;
    let relay = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"apns_status": 200})))
        .mount(&relay)
        .await;
    let relay_token = primary.tmp.path().join("relay-token");
    std::fs::write(&relay_token, "fake-relay-token\n").unwrap();
    let state_dir = primary.tmp.path().join("push");
    let mut cfg = PushConfig {
        relay_url: Some(relay.uri()),
        relay_token_path: Some(relay_token),
        state_dir: Some(state_dir.clone()),
        // Long enough to keep the session inside it, short enough for a test.
        approval_grace_secs: Some(6),
        ..Default::default()
    };
    cfg.hosts.insert(HOST.into(), HostClass::Personal);
    let source: ConfigSource = Arc::new(move || cfg.clone());
    assert!(primary.server.start_push(source, "tokyo".into()));
    let mut primary_rx = primary.server.tx.subscribe();

    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let sat = join_with(&primary, HOST, Egress::Personal, true, &Opts::default()).await;
    let heard_from = Instant::now();
    let mut app = App::connect(&sat.socket).await;
    sat.server.device_approvals().configure(true, None);
    let (mut b, _) = accepted_phone(&primary, &mut admin, &mut app, "Phone B").await;
    let _sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
    let kept_fake = spawn_fake_session(&sat, &kept_tag);
    let open_fake = spawn_fake_session(&sat, &open_tag);
    open_registry(
        &sat,
        &[
            (kept_tag.as_str(), "/code/kept"),
            (open_tag.as_str(), "/code/open"),
        ],
    );
    register_for_push(&mut b, APNS_B).await;
    // The phone lists the host's focuses: the primary learns which the host publishes.
    b.conn
        .send(&ClientMsg::FocusList {
            host: Some(HOST.into()),
        })
        .await;
    b.conn
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;

    // The engine pushes an approval only for a host it has heard from for 10 s.
    while heard_from.elapsed() < Duration::from_millis(11_500) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        b.conn.sync().await;
    }
    for (fake, tag) in [(&kept_fake, &kept_tag), (&open_fake, &open_tag)] {
        write_fixture(
            fake,
            "held",
            "Bash",
            json!({ "command": "ls", "description": "d" }),
            None,
        );
        say(&sat, tag, "please FIXTURE:held");
        let _ = app.next_request().await;
    }
    // Kept at once, well inside the grace.
    sat.session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .keep_session(&kept_tag)
        .unwrap();
    // The host republishes what it shares (here the phone's own list asks it to).
    b.conn
        .send(&ClientMsg::FocusList {
            host: Some(HOST.into()),
        })
        .await;
    b.conn
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;

    // The control's alert arrives (so a push is possible at all) ...
    let alert = relay_gets(&relay, Duration::from_secs(20), |p| {
        p["apns_token"] == APNS_B && p["data"]["kind"] == "approval"
    })
    .await
    .unwrap_or_else(|| {
        let mut seen = Vec::new();
        while let Ok(m) = primary_rx.try_recv() {
            if matches!(
                m,
                ServerMsg::ApprovalPending { .. } | ServerMsg::Hosts { .. }
            ) {
                seen.push(serde_json::to_string(&m).unwrap());
            }
        }
        panic!("no alert for the unkept session; primary saw: {seen:#?}")
    });
    let open_item = alert["data"]["item"].as_str().unwrap().to_string();
    // ... and a little longer for a second one that must not come.
    tokio::time::sleep(Duration::from_secs(4)).await;

    let mut frames = Vec::new();
    for item_ref in [open_item.clone()] {
        b.conn.send(&ClientMsg::PushWaiting).await;
        b.conn
            .next_matching("PushWaiting", |m| {
                matches!(m, ServerMsg::PushWaiting { .. })
            })
            .await;
        b.conn.send(&ClientMsg::PushDetail { item_ref }).await;
        b.conn
            .next_matching("PushDetail", |m| matches!(m, ServerMsg::PushDetail { .. }))
            .await;
    }
    for raw in &b.conn.raw {
        if raw.contains("push_waiting") || raw.contains("push_detail") {
            frames.push(raw.clone());
        }
    }
    let received = relay.received_requests().await.unwrap_or_default();
    let bodies: Vec<String> = received
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    let approvals_to_b = bodies
        .iter()
        .filter_map(|b| serde_json::from_str::<Value>(b).ok())
        .filter(|p| p["apns_token"] == APNS_B && p["data"]["kind"] == "approval")
        .count();
    assert_eq!(
        approvals_to_b, 1,
        "only the unkept session is pushed: {bodies:#?}"
    );
    let mut state_files = Vec::new();
    read_tree(&state_dir, &mut state_files);
    let waiting_items = frames
        .iter()
        .filter_map(|f| serde_json::from_str::<Value>(f).ok())
        .filter(|v| v["type"] == "push_waiting")
        .flat_map(|v| v["items"].as_array().cloned().unwrap_or_default())
        .filter(|i| i["kind"] == "approval")
        .count();
    assert_eq!(
        waiting_items, 1,
        "the kept session is not counted: {frames:#?}"
    );
    let everywhere: Vec<String> = bodies
        .iter()
        .cloned()
        .chain(frames.iter().cloned())
        .chain(state_files.iter().map(|(_, t)| t.clone()))
        .collect();
    for (what, text) in everywhere.iter().enumerate() {
        assert!(
            !text.contains(&kept_tag),
            "the kept session's tag reached place {what}: {text}"
        );
    }
}
