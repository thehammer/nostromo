//! `nostromo.offer_command` end to end (`docs/terminal.md`, "Offered commands").
//!
//! The daemon is the Run Command rig (`tests/support/run_rig.rs`: a real
//! Unix socket and TCP listener, a fake peer verifier, a real audit file and a
//! fake login shell), with the MCP tool dispatched over the same
//! `TerminalManager`. The operator app is a real connection that declares
//! `command_offers_ui` (and `run_command_ui` to run).
//!
//! The binding's stdout half is driven through the registry's own entry
//! points (`begin_session`, `observe`), as a session's reader drives them;
//! `tests/offer_command_binding.rs` drives them from real stub sessions. The
//! registry's clock is the test's, so "one second later" is exact.
//!
//! Sections: the tool (its keys, its checks in order, its answer), runs from
//! an offer (byte for byte, hash, one second, tag, expiry, edited), and the
//! privacy proof (who is sent an offer and its run, and who is not).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use nostromo::ipc::peer::{
    classify_server_msg, may_receive, network_policy, outbound, NetworkPolicy, PeerTrust,
    SensitiveTags, ServerClass,
};
use nostromo::ipc::protocol::{
    ClientMsg, CommandOfferWire, OfferState, RunGesture, RunOutcome, RunSource, RunStartSource,
    ServerMsg,
};
use nostromo::mcp::tools::{dispatch, tool_descriptors, tool_descriptors_for, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PerriDaemonState};
use nostromo::terminal::offers::OfferRegistry;
use nostromo::terminal::TerminalAgentApi;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::sync::broadcast::error::TryRecvError;

#[path = "support/run_rig.rs"]
mod rig;
#[path = "support/ws_rig.rs"]
mod ws;
use rig::*;

const TOOL: &str = "nostromo.offer_command";
const OFFERS_UI: &str = "command_offers_ui";

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn secure_refusals(frames: &[ServerMsg]) -> usize {
    frames
        .iter()
        .filter(|m| {
            matches!(m, ServerMsg::Error { message } if message.starts_with("requires_secure_connection"))
        })
        .count()
}

fn is_offers_frame(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::CommandOffers { .. })
}

/// The daemon, the MCP side over the same terminal manager, and the offer
/// registry's clock.
struct Env {
    d: Daemon,
    state: McpSharedState,
    offers: Arc<OfferRegistry>,
    clock: Arc<Mutex<DateTime<Utc>>>,
}

impl Env {
    async fn start(peers: &[Peer]) -> Env {
        let d = Daemon::start(peers).await;
        let offers = d.terminals.lock().unwrap().offers();
        let clock = Arc::new(Mutex::new(Utc::now()));
        let c = Arc::clone(&clock);
        offers.set_clock(move || *c.lock().unwrap());
        let state = McpSharedState::for_daemon(DaemonMcpBackend {
            pane_registry: Arc::clone(&d.panes),
            session_mgr: Arc::clone(&d.session_mgr),
            broadcast_tx: d.server.tx.clone(),
            perri: PerriDaemonState::default(),
            decisions: Arc::new(Mutex::new(Default::default())),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: TerminalAgentApi::new(Arc::clone(&d.terminals)),
            pane_policy: Default::default(),
            visuals: Default::default(),
        });
        Env {
            d,
            state,
            offers,
            clock,
        }
    }

    fn now(&self) -> DateTime<Utc> {
        *self.clock.lock().unwrap()
    }

    fn advance_ms(&self, ms: i64) {
        *self.clock.lock().unwrap() += chrono::Duration::milliseconds(ms);
    }

    /// The operator app, showing offers and able to run them.
    async fn app(&self) -> Unix {
        let c = self
            .d
            .unix(vec![], Some("mac_app"), &[RUN_UI, OFFERS_UI])
            .await;
        assert!(c.nonce.is_some(), "harness: expected the verified app");
        c
    }

    /// A TCP peer claiming to be the app and to show offers.
    async fn tcp_claiming_offers(&self) -> Tcp {
        let stream = TcpStream::connect(("127.0.0.1", self.d.tcp_port))
            .await
            .expect("tcp connect");
        Client::handshake(stream, Some("mac_app"), vec![], &[RUN_UI, OFFERS_UI]).await
    }

    async fn call(&self, tag: Option<&str>, args: Value) -> Value {
        match dispatch(TOOL, Some(&args), &self.state, tag).await {
            ToolResult::Ok(content) => {
                let text = content[0]["text"].as_str().expect("a text block");
                serde_json::from_str(text).expect("the block is JSON")
            }
            _ => panic!("the tool did not answer with content"),
        }
    }

    /// A session of `tag` started in the rig's work directory (what a spawn
    /// tells the registry).
    fn session(&self, tag: &str) -> u64 {
        self.offers.begin_session(tag, Some(&self.d.work))
    }

    /// `tag`'s own stdout shows the call `tool_use_id` with `args`.
    fn observe(&self, tag: &str, generation: u64, tool_use_id: &str, args: &Value) {
        self.offers
            .observe(tag, generation, tool_use_id, args, self.now());
    }

    fn state_of(&self, tag: &str, offer_id: &str) -> Option<OfferState> {
        self.offers
            .offers_for(tag)
            .into_iter()
            .find(|o| o.offer_id == offer_id)
            .map(|o| o.state)
    }

    /// Offer `args` as `tag` through the tool and have `tag`'s stdout show it.
    async fn offer_live(
        &self,
        tag: &str,
        generation: u64,
        tool_use_id: &str,
        args: Value,
    ) -> String {
        let out = self.call(Some(tag), args.clone()).await;
        let id = out["offer_id"]
            .as_str()
            .unwrap_or_else(|| panic!("the offer was refused: {out}"))
            .to_string();
        self.observe(tag, generation, tool_use_id, &args);
        assert_eq!(
            self.state_of(tag, &id),
            Some(OfferState::Live),
            "harness: the offer should be live: {:?}",
            self.offers.offers_for(tag)
        );
        id
    }

    fn refusal_lines(&self) -> Vec<Value> {
        self.d
            .audit()
            .into_iter()
            .filter(|l| l["event"] == "run_refused")
            .collect()
    }
}

/// `run_command_start` from an offer with the one-gesture run (cmd+click);
/// returns the `client_request_id`.
async fn start_offer(
    c: &mut Unix,
    tag: &str,
    offer_id: &str,
    sha256: &str,
    script: &str,
    cwd: Option<&Path>,
) -> String {
    start_offer_as(c, tag, offer_id, sha256, script, cwd, RunGesture::CmdRun).await
}

/// `run_command_start` from an offer with `gesture`.
async fn start_offer_as(
    c: &mut Unix,
    tag: &str,
    offer_id: &str,
    sha256: &str,
    script: &str,
    cwd: Option<&Path>,
    gesture: RunGesture,
) -> String {
    let request_id = format!("offer-req-{}", uuid::Uuid::new_v4().simple());
    c.send(&ClientMsg::RunCommandStart {
        client_request_id: request_id.clone(),
        tag: tag.into(),
        script: script.into(),
        cwd: cwd.map(|p| p.display().to_string()),
        gesture,
        source: RunStartSource::Offer {
            offer_id: offer_id.into(),
            sha256: sha256.into(),
        },
    })
    .await;
    request_id
}

/// A typed `run_command_start` that names the offer it was edited from.
async fn start_edited(c: &mut Unix, tag: &str, script: &str, edited_from: &str) -> String {
    let request_id = format!("edit-req-{}", uuid::Uuid::new_v4().simple());
    c.send(&ClientMsg::RunCommandStart {
        client_request_id: request_id.clone(),
        tag: tag.into(),
        script: script.into(),
        cwd: None,
        gesture: RunGesture::ShiftReview,
        source: RunStartSource::Typed {
            edited_from_offer: Some(edited_from.into()),
        },
    })
    .await;
    request_id
}

fn started_frame(c: &Unix, run_id: &str) -> (String, String, RunSource) {
    c.log
        .iter()
        .find_map(|m| match m {
            ServerMsg::RunCommandStarted {
                run_id: id,
                script,
                cwd,
                source,
                ..
            } if id == run_id => Some((script.clone(), cwd.clone(), *source)),
            _ => None,
        })
        .expect("run_command_started")
}

async fn wait_offers(
    c: &mut Unix,
    from: usize,
    tag: &str,
    pred: impl Fn(&[CommandOfferWire]) -> bool,
) -> Vec<CommandOfferWire> {
    let (_, m) = c
        .wait_since(from, "a command_offers frame", |m| {
            matches!(m, ServerMsg::CommandOffers { tag: t, offers } if t == tag && pred(offers))
        })
        .await;
    match m {
        ServerMsg::CommandOffers { offers, .. } => offers,
        _ => unreachable!(),
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// The tool
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_listed_schema_takes_exactly_command_note_and_replaces_and_names_every_error() {
    let tool = tool_descriptors()
        .into_iter()
        .find(|d| d["name"] == TOOL)
        .expect("the tool is listed");
    let schema = &tool["inputSchema"];
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["required"], json!(["command"]));
    let mut props: Vec<&str> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    props.sort_unstable();
    assert_eq!(props, ["command", "note", "replaces"]);
    let description = tool["description"].as_str().unwrap();
    for code in [
        "invalid_args",
        "unknown_argument",
        "unknown_view",
        "no_operator",
        "offers_disabled",
        "rate_limited",
        "invalid_text",
        "too_long",
        "looks_like_secret",
        "remote_shell_command",
        "types_into_another_terminal",
    ] {
        assert!(description.contains(code), "the description misses {code}");
    }
}

#[tokio::test]
async fn a_key_outside_command_note_and_replaces_is_unknown_argument_before_anything_else() {
    let env = Env::start(&[]).await;
    // No app, and an unknown caller: the key is still what is reported.
    for tag in [Some(TAG), None, Some("no-such-focus")] {
        let out = env
            .call(tag, json!({ "command": "ls", "keys": "ls\n" }))
            .await;
        assert_eq!(out["error"], "unknown_argument", "{tag:?}: {out}");
        assert!(out.get("ok").is_none());
    }
    for key in ["cwd", "tag", "terminal_id", "script", "run"] {
        let out = env
            .call(Some(TAG), json!({ "command": "ls", key: "x" }))
            .await;
        assert_eq!(out["error"], "unknown_argument", "{key}: {out}");
    }
}

#[tokio::test]
async fn a_missing_command_or_a_value_that_is_not_a_string_is_invalid_args() {
    let env = Env::start(&[]).await;
    for args in [
        json!({}),
        json!({ "command": 5 }),
        json!({ "command": null }),
        json!({ "command": "ls", "note": 5 }),
        json!({ "command": "ls", "replaces": 5 }),
        json!("ls"),
    ] {
        let out = env.call(Some(TAG), args.clone()).await;
        assert_eq!(out["error"], "invalid_args", "{args}: {out}");
    }
}

#[tokio::test]
async fn an_unknown_or_missing_caller_is_unknown_view_before_the_operator_is_looked_at() {
    // No app is connected: a known caller would be told no_operator.
    let env = Env::start(&[]).await;
    for tag in [None, Some(""), Some("no-such-focus")] {
        let out = env.call(tag, json!({ "command": "ls" })).await;
        assert_eq!(out, json!({ "error": "unknown_view" }), "{tag:?}");
    }
    assert_eq!(
        env.call(Some(TAG), json!({ "command": "ls" })).await["error"],
        "no_operator"
    );
}

#[tokio::test]
async fn only_a_verified_app_that_declared_command_offers_ui_lifts_no_operator() {
    let env = Env::start(&[Peer::App, Peer::Script, Peer::App]).await;
    let ask = || env.call(Some(TAG), json!({ "command": "ls" }));
    assert_eq!(ask().await["error"], "no_operator", "nobody connected");

    let _run_only = env.d.unix(vec![], Some("mac_app"), &[RUN_UI]).await;
    assert_eq!(
        ask().await["error"],
        "no_operator",
        "an app that does not show offers"
    );
    let pretender = env
        .d
        .unix(vec![], Some("mac_app"), &[RUN_UI, OFFERS_UI])
        .await;
    assert!(pretender.nonce.is_none(), "harness: not the verified app");
    assert_eq!(
        ask().await["error"],
        "no_operator",
        "a local process claiming to be the app"
    );
    let _tcp = env.tcp_claiming_offers().await;
    assert_eq!(ask().await["error"], "no_operator", "a TCP peer");

    let app = env.app().await;
    let ok = ask().await;
    assert_eq!(ok["ok"], true, "{ok}");

    // The app quits: no_operator again.
    drop(app);
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        let out = ask().await;
        if out["error"] == "no_operator" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "still accepted after the app left: {out}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn offers_are_disabled_only_while_every_app_has_its_switch_off() {
    let env = Env::start(&[Peer::App, Peer::App]).await;
    let ask = || env.call(Some(TAG), json!({ "command": "ls" }));
    let mut one = env.app().await;
    one.send(&ClientMsg::CommandOffersSetEnabled { enabled: false })
        .await;
    one.sync().await;
    assert_eq!(ask().await["error"], "offers_disabled");

    // A second window, on by default: one on is enough.
    let mut two = env.app().await;
    assert_eq!(ask().await["ok"], true);
    two.send(&ClientMsg::CommandOffersSetEnabled { enabled: false })
        .await;
    two.sync().await;
    assert_eq!(ask().await["error"], "offers_disabled");
    one.send(&ClientMsg::CommandOffersSetEnabled { enabled: true })
        .await;
    one.sync().await;
    assert_eq!(ask().await["ok"], true);
}

#[tokio::test]
async fn neither_a_tcp_peer_nor_a_plain_local_process_can_turn_offers_off() {
    let env = Env::start(&[Peer::App, Peer::Script]).await;
    let _app = env.app().await;
    let mut plain = env.d.script().await;
    let mut tcp = env.tcp_claiming_offers().await;
    plain
        .send(&ClientMsg::CommandOffersSetEnabled { enabled: false })
        .await;
    plain.sync().await;
    tcp.send(&ClientMsg::CommandOffersSetEnabled { enabled: false })
        .await;
    tcp.sync().await;
    assert_eq!(
        secure_refusals(&tcp.log),
        1,
        "the TCP peer is told requires_secure_connection: {}",
        tcp.summary()
    );
    let out = env.call(Some(TAG), json!({ "command": "ls" })).await;
    assert_eq!(out["ok"], true, "the switch moved: {out}");
}

#[tokio::test]
async fn the_thirty_first_call_in_an_hour_is_rate_limited_with_a_retry_after() {
    let env = Env::start(&[Peer::App]).await;
    let _app = env.app().await;
    for n in 0..30 {
        let out = env
            .call(Some(TAG), json!({ "command": format!("echo {n}") }))
            .await;
        assert_eq!(out["ok"], true, "call {n}: {out}");
    }
    let out = env.call(Some(TAG), json!({ "command": "echo 30" })).await;
    assert_eq!(out["error"], "rate_limited", "{out}");
    let retry = out["retry_after"].as_u64().expect("retry_after seconds");
    assert!(retry >= 1, "{out}");
    assert!(out.get("offer_id").is_none());
}

#[tokio::test]
async fn each_text_rule_is_refused_with_its_code_and_nothing_is_shown() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let from = app.mark();
    let long_note = "n".repeat(121);
    let forty_one = (1..=41)
        .map(|n| format!("echo {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    for (args, code) in [
        (json!({ "command": "echo\tx" }), "invalid_text"),
        (json!({ "command": "ls\r\npwd" }), "invalid_text"),
        (json!({ "command": "echo \u{202E}gpj.exe" }), "invalid_text"),
        (json!({ "command": "ls " }), "invalid_text"),
        (json!({ "command": "\nls" }), "invalid_text"),
        (json!({ "command": "" }), "invalid_text"),
        (
            json!({ "command": "echo <nostromo-notice>" }),
            "invalid_text",
        ),
        (json!({ "command": "ls\n     pwd" }), "invalid_text"),
        (json!({ "command": forty_one }), "too_long"),
        (json!({ "command": "ls", "note": long_note }), "too_long"),
        (
            json!({ "command": "ls", "note": "two\nlines" }),
            "invalid_text",
        ),
        (
            json!({ "command": "echo AKIAABCDEFGHIJKLMNOP" }),
            "looks_like_secret",
        ),
        (
            json!({ "command": "aws ecs execute-command --cluster prod --task t --interactive --command sh" }),
            "remote_shell_command",
        ),
        (
            json!({ "command": "cd /tmp\nls\naws ssm start-session --target i-0123456789abcdef0" }),
            "remote_shell_command",
        ),
        (
            json!({ "command": "tmux send-keys -t main:1 'ls' Enter" }),
            "types_into_another_terminal",
        ),
    ] {
        let out = env.call(Some(TAG), args.clone()).await;
        assert_eq!(out["error"], code, "{args}: {out}");
        assert!(out.get("offer_id").is_none());
    }
    app.sync().await;
    assert!(
        !app.log[from..].iter().any(is_offers_frame),
        "a refusal sent the app an offer frame: {}",
        app.summary()
    );
    assert!(env.offers.offers_for(TAG).is_empty());
}

#[tokio::test]
async fn a_success_answers_exactly_ok_offer_id_and_expires_at() {
    let env = Env::start(&[Peer::App]).await;
    let _app = env.app().await;
    let out = env
        .call(
            Some(TAG),
            json!({ "command": "git status", "note": "what changed" }),
        )
        .await;
    let mut keys: Vec<&str> = out
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["expires_at", "offer_id", "ok"], "{out}");
    assert_eq!(out["ok"], true);
    assert!(!out["offer_id"].as_str().unwrap().is_empty());
    let expires: DateTime<Utc> = out["expires_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(expires, env.now() + chrono::Duration::hours(12));
}

#[tokio::test]
async fn replaces_must_name_an_offer_of_the_calling_focus() {
    let env = Env::start(&[Peer::App]).await;
    let _app = env.app().await;
    let g = env.session(TAG);
    let go = env.session(OTHER_TAG);
    let mine = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": "ls" }))
        .await;
    let theirs = env
        .offer_live(OTHER_TAG, go, "toolu_o", json!({ "command": "pwd" }))
        .await;
    for bad in [theirs.as_str(), "no-such-offer"] {
        let out = env
            .call(Some(TAG), json!({ "command": "ls -la", "replaces": bad }))
            .await;
        assert_eq!(out["error"], "invalid_args", "replaces {bad}: {out}");
    }
    let out = env
        .call(Some(TAG), json!({ "command": "ls -la", "replaces": mine }))
        .await;
    assert_eq!(out["ok"], true, "{out}");
}

#[tokio::test]
async fn a_refused_call_creates_no_offer_and_its_own_tool_call_is_only_ever_a_copy_only_card() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let from = app.mark();
    let args = json!({ "command": "ls", "replaces": "no-such-offer" });
    assert_eq!(
        env.call(Some(TAG), args.clone()).await["error"],
        "invalid_args"
    );
    // Nothing was offered, so nothing is shown by the call itself.
    app.sync().await;
    assert!(
        !app.log[from..].iter().any(is_offers_frame),
        "{}",
        app.summary()
    );
    // Its tool call, seen in the conversation, settles as the refused call's:
    // a card with copy only (Perri round 1: a retry must not take it).
    env.observe(TAG, g, "toolu_1", &args);
    let shown = wait_offers(&mut app, from, TAG, |o| !o.is_empty()).await;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].tool_use_id, "toolu_1");
    assert_eq!(shown[0].state, OfferState::NotRunnableHere);

    // Control: a call that is accepted binds and is shown.
    let ok = json!({ "command": "ls" });
    let id = env.call(Some(TAG), ok.clone()).await["offer_id"]
        .as_str()
        .unwrap()
        .to_string();
    env.observe(TAG, g, "toolu_2", &ok);
    let shown = wait_offers(&mut app, from, TAG, |o| {
        o.iter().any(|x| x.state == OfferState::Live)
    })
    .await;
    let live = shown.iter().find(|o| o.offer_id == id).expect("live offer");
    assert_eq!(live.tool_use_id, "toolu_2");
    assert_eq!(live.state, OfferState::Live);
}

#[tokio::test]
async fn the_tool_is_withheld_from_a_session_a_network_peer_is_steering() {
    let env = Env::start(&[Peer::App]).await;
    let _app = env.app().await;
    env.d
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_network_driven(TAG);
    let listed = tool_descriptors_for(&env.state, Some(TAG)).await;
    assert!(
        !listed.iter().any(|d| d["name"] == TOOL),
        "offered to a network-driven session"
    );
    let ordinary = tool_descriptors_for(&env.state, Some(OTHER_TAG)).await;
    assert!(ordinary.iter().any(|d| d["name"] == TOOL));
    let called = dispatch(
        TOOL,
        Some(&json!({ "command": "ls" })),
        &env.state,
        Some(TAG),
    )
    .await;
    if let ToolResult::Ok(content) = &called {
        let text = content[0]["text"].as_str().unwrap_or("");
        assert!(
            !text.contains("offer_id"),
            "a network-driven session made an offer: {text}"
        );
    }
    assert!(env.offers.offers_for(TAG).is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// Running an offer
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_run_from_an_offer_runs_the_stored_text_byte_for_byte_in_the_offer_directory() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let command = "printf '%s\\n' first\nif true; then\n    pwd\nfi";
    let id = env
        .offer_live(
            TAG,
            g,
            "toolu_1",
            json!({ "command": command, "note": "where am I" }),
        )
        .await;
    env.advance_ms(1_500);

    // The request's script and directory are not what runs.
    let req = start_offer(
        &mut app,
        TAG,
        &id,
        &sha256_hex(command),
        "echo REQUESTSCRIPTMARK",
        Some(&env.d.home),
    )
    .await;
    let run_id = app.started(&req).await;
    let fin = app.finished(&run_id).await;
    let (script, cwd, source) = started_frame(&app, &run_id);
    assert_eq!(script, command, "the stored bytes run");
    assert_eq!(
        cwd,
        env.d.work.display().to_string(),
        "in the offer's directory"
    );
    assert_eq!(source, RunSource::Offer);
    assert_eq!(fin.outcome, RunOutcome::Exit);
    assert_eq!(
        format!("{}{}", fin.output.head, fin.output.tail),
        format!("first\n{}\n", env.d.work.display())
    );
    assert!(!format!("{}{}", fin.output.head, fin.output.tail).contains("REQUESTSCRIPTMARK"));

    let started = env
        .d
        .wait_audit("run_started", 1, |l| l["event"] == "run_started")
        .await;
    assert_eq!(started[0]["source"], "offer");
    assert_eq!(started[0]["offer_id"], id.as_str());
    assert_eq!(started[0]["sha256"], sha256_hex(command).as_str());
}

#[tokio::test]
async fn a_hash_of_other_text_is_refused_offer_changed_and_nothing_runs() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let id = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": "echo stored" }))
        .await;
    env.advance_ms(2_000);
    let req = start_offer(
        &mut app,
        TAG,
        &id,
        &sha256_hex("echo shown"),
        "echo shown",
        None,
    )
    .await;
    let (code, _) = app.refusal(&req).await;
    assert_eq!(code, "offer_changed");
    assert_eq!(env.d.invocation_count(), 0);
    let lines = env.refusal_lines();
    assert_eq!(lines.last().unwrap()["code"], "offer_changed", "{lines:#?}");
}

#[tokio::test]
async fn a_run_within_a_second_of_the_card_is_refused_offer_too_new_then_accepted() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let id = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": "echo ok" }))
        .await;
    env.advance_ms(900);
    let req = start_offer(&mut app, TAG, &id, &sha256_hex("echo ok"), "", None).await;
    let (code, _) = app.refusal(&req).await;
    assert_eq!(code, "offer_too_new");
    assert_eq!(env.d.invocation_count(), 0);

    env.advance_ms(100);
    let req = start_offer(&mut app, TAG, &id, &sha256_hex("echo ok"), "", None).await;
    let run_id = app.started(&req).await;
    assert_eq!(app.finished(&run_id).await.outcome, RunOutcome::Exit);
}

#[tokio::test]
async fn an_offer_runs_only_in_its_own_focus() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let go = env.session(OTHER_TAG);
    let theirs = env
        .offer_live(
            OTHER_TAG,
            go,
            "toolu_o",
            json!({ "command": "echo theirs" }),
        )
        .await;
    env.advance_ms(2_000);
    let req = start_offer(&mut app, TAG, &theirs, &sha256_hex("echo theirs"), "", None).await;
    let (code, _) = app.refusal(&req).await;
    assert_eq!(code, "offer_not_live");
    assert_eq!(env.d.invocation_count(), 0);
    // Control: as its own focus it runs.
    let req = start_offer(
        &mut app,
        OTHER_TAG,
        &theirs,
        &sha256_hex("echo theirs"),
        "",
        None,
    )
    .await;
    let run_id = app.started(&req).await;
    app.finished(&run_id).await;
}

#[tokio::test]
async fn replaced_expired_session_ended_and_unknown_offers_are_refused_offer_not_live() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let old = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": "echo old" }))
        .await;
    let new = env
        .offer_live(
            TAG,
            g,
            "toolu_2",
            json!({ "command": "echo new", "replaces": old }),
        )
        .await;
    env.advance_ms(2_000);

    let req = start_offer(&mut app, TAG, &old, &sha256_hex("echo old"), "", None).await;
    let (code, detail) = app.refusal(&req).await;
    assert_eq!(code, "offer_not_live");
    assert!(detail.contains("replaced"), "{detail}");

    env.offers.session_ended(TAG, g);
    let req = start_offer(&mut app, TAG, &new, &sha256_hex("echo new"), "", None).await;
    let (code, detail) = app.refusal(&req).await;
    assert_eq!(code, "offer_not_live");
    assert!(detail.contains("expired_session"), "{detail}");

    let g2 = env.session(TAG);
    let later = env
        .offer_live(TAG, g2, "toolu_3", json!({ "command": "echo later" }))
        .await;
    env.advance_ms(12 * 3_600_000 + 1_000);
    let req = start_offer(&mut app, TAG, &later, &sha256_hex("echo later"), "", None).await;
    let (code, detail) = app.refusal(&req).await;
    assert_eq!(code, "offer_not_live");
    assert!(detail.contains("expired"), "{detail}");

    let req = start_offer(
        &mut app,
        TAG,
        "no-such-offer",
        &sha256_hex("ls"),
        "ls",
        None,
    )
    .await;
    assert_eq!(app.refusal(&req).await.0, "offer_not_live");
    assert_eq!(env.d.invocation_count(), 0, "nothing ran");
}

#[tokio::test]
async fn with_the_switch_off_the_card_reads_disabled_and_cannot_run_until_it_is_on() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let id = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": "echo on" }))
        .await;
    env.advance_ms(2_000);
    let from = app.mark();
    app.send(&ClientMsg::CommandOffersSetEnabled { enabled: false })
        .await;
    let shown = wait_offers(&mut app, from, TAG, |o| {
        o.iter().any(|x| x.state == OfferState::Disabled)
    })
    .await;
    assert_eq!(shown[0].offer_id, id);
    let req = start_offer(&mut app, TAG, &id, &sha256_hex("echo on"), "", None).await;
    let (code, detail) = app.refusal(&req).await;
    assert_eq!(code, "offer_not_live");
    assert!(detail.contains("disabled"), "{detail}");

    let from = app.mark();
    app.send(&ClientMsg::CommandOffersSetEnabled { enabled: true })
        .await;
    wait_offers(&mut app, from, TAG, |o| {
        o.iter().any(|x| x.state == OfferState::Live)
    })
    .await;
    let req = start_offer(&mut app, TAG, &id, &sha256_hex("echo on"), "", None).await;
    let run_id = app.started(&req).await;
    app.finished(&run_id).await;
}

#[tokio::test]
async fn an_edited_offer_is_a_typed_run_and_the_audit_names_the_offer_only_for_that_focus() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let go = env.session(OTHER_TAG);
    let mine = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": "echo mine" }))
        .await;
    let theirs = env
        .offer_live(
            OTHER_TAG,
            go,
            "toolu_o",
            json!({ "command": "echo theirs" }),
        )
        .await;

    // The person's edited text is what runs (no second needed: it is typed).
    let req = start_edited(&mut app, TAG, "echo edited", &mine).await;
    let run_id = app.started(&req).await;
    let fin = app.finished(&run_id).await;
    assert_eq!(
        format!("{}{}", fin.output.head, fin.output.tail),
        "edited\n"
    );
    let (script, _, source) = started_frame(&app, &run_id);
    assert_eq!(script, "echo edited");
    assert_eq!(source, RunSource::Typed);

    let req = start_edited(&mut app, TAG, "echo stolen", &theirs).await;
    let other_run = app.started(&req).await;
    app.finished(&other_run).await;

    let started = env
        .d
        .wait_audit("two run_started", 2, |l| l["event"] == "run_started")
        .await;
    let line = |id: &str| {
        started
            .iter()
            .find(|l| l["run_id"] == id)
            .cloned()
            .expect("run_started line")
    };
    let edited = line(&run_id);
    assert_eq!(edited["source"], "typed");
    assert_eq!(edited["edited_from_offer"], mine.as_str());
    assert!(edited.get("offer_id").is_none());
    let foreign = line(&other_run);
    assert_eq!(foreign["source"], "typed");
    assert!(
        foreign.get("edited_from_offer").is_none(),
        "another focus's offer is named: {foreign}"
    );
}

// ── which gesture may run which offer (Perri fixup, item 5) ──────────────────
//
// The daemon decides, not the app: the one-gesture run (cmd+click) shows no
// review, so only an offer of at most 6 lines of at most 200 characters runs
// that way; shift+click shows everything; a modal never runs an offer.

fn numbered_lines(n: usize) -> String {
    (1..=n)
        .map(|i| format!("echo {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_forty_line_offer_run_with_the_one_gesture_run_is_refused_needs_review_and_nothing_starts(
) {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let command = numbered_lines(40);
    let id = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": command }))
        .await;
    env.advance_ms(2_000);
    let from = app.mark();
    let req = start_offer_as(
        &mut app,
        TAG,
        &id,
        &sha256_hex(&command),
        "",
        None,
        RunGesture::CmdRun,
    )
    .await;
    let (code, _) = app.refusal(&req).await;
    assert_eq!(code, "offer_needs_review");
    assert_eq!(env.d.invocation_count(), 0, "nothing ran");
    assert!(
        !app.log[from..].iter().any(|m| matches!(
            m,
            ServerMsg::RunCommandStarted { .. } | ServerMsg::RunCommandOutput { .. }
        )),
        "a run started: {}",
        app.summary()
    );
    let lines = env.refusal_lines();
    assert_eq!(
        lines.last().unwrap()["code"],
        "offer_needs_review",
        "{lines:#?}"
    );
    assert!(
        !env.d.audit().iter().any(|l| l["event"] == "run_started"),
        "a refused run was audited as started"
    );

    // The offer is still live and runnable with the review.
    let req = start_offer_as(
        &mut app,
        TAG,
        &id,
        &sha256_hex(&command),
        "",
        None,
        RunGesture::ShiftReview,
    )
    .await;
    let run_id = app.started(&req).await;
    app.finished(&run_id).await;
}

#[tokio::test]
async fn the_review_gesture_runs_the_stored_bytes_of_a_forty_line_offer() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let command = numbered_lines(40);
    let id = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": command }))
        .await;
    env.advance_ms(2_000);
    let req = start_offer_as(
        &mut app,
        TAG,
        &id,
        &sha256_hex(&command),
        "echo REQUESTSCRIPTMARK",
        Some(&env.d.home),
        RunGesture::ShiftReview,
    )
    .await;
    let run_id = app.started(&req).await;
    let fin = app.finished(&run_id).await;
    let (script, cwd, source) = started_frame(&app, &run_id);
    assert_eq!(script, command, "the stored bytes run");
    assert_eq!(cwd, env.d.work.display().to_string());
    assert_eq!(source, RunSource::Offer);
    assert_eq!(fin.outcome, RunOutcome::Exit);
    let started = env
        .d
        .wait_audit("run_started", 1, |l| l["event"] == "run_started")
        .await;
    assert_eq!(started[0]["source"], "offer");
    assert_eq!(started[0]["offer_id"], id.as_str());
}

#[tokio::test]
async fn an_offer_run_through_the_modal_gesture_is_refused_wrong_gesture_even_when_short() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let id = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": "echo short" }))
        .await;
    env.advance_ms(2_000);
    let req = start_offer_as(
        &mut app,
        TAG,
        &id,
        &sha256_hex("echo short"),
        "echo short",
        None,
        RunGesture::Modal,
    )
    .await;
    let (code, _) = app.refusal(&req).await;
    assert_eq!(code, "offer_wrong_gesture");
    assert_eq!(env.d.invocation_count(), 0, "nothing ran");
    let lines = env.refusal_lines();
    assert_eq!(
        lines.last().unwrap()["code"],
        "offer_wrong_gesture",
        "{lines:#?}"
    );

    // Control: the same short offer runs with the one-gesture run.
    let req = start_offer(&mut app, TAG, &id, &sha256_hex("echo short"), "", None).await;
    let run_id = app.started(&req).await;
    assert_eq!(app.finished(&run_id).await.outcome, RunOutcome::Exit);
}

#[tokio::test]
async fn a_not_live_offer_is_refused_not_live_before_any_gesture_is_judged() {
    let env = Env::start(&[Peer::App]).await;
    let mut app = env.app().await;
    let g = env.session(TAG);
    let command = numbered_lines(40);
    let id = env
        .offer_live(TAG, g, "toolu_1", json!({ "command": command }))
        .await;
    env.advance_ms(2_000);
    env.offers.session_ended(TAG, g);
    for gesture in [RunGesture::Modal, RunGesture::CmdRun] {
        let req =
            start_offer_as(&mut app, TAG, &id, &sha256_hex(&command), "", None, gesture).await;
        assert_eq!(app.refusal(&req).await.0, "offer_not_live", "{gesture:?}");
    }
    assert_eq!(env.d.invocation_count(), 0);
}

// ═════════════════════════════════════════════════════════════════════════════
// Privacy: who is sent an offer and its run
// ═════════════════════════════════════════════════════════════════════════════

/// Everything one offer and its run left behind, and where.
struct Observed {
    env: Env,
    canary: String,
    note_canary: String,
    command: String,
    offer_id: String,
    tool_result: Value,
    run_id: String,
    fin: Fin,
    /// The app showing offers and running them.
    starter: Unix,
    /// A verified app window that declared `run_command_ui` only.
    run_only: Unix,
    /// A verified app window that declared neither.
    nonui: Unix,
    plain: Unix,
    tcp: Tcp,
    broadcast: Vec<String>,
    stdin_before: Vec<u8>,
    stdin_after: Vec<u8>,
}

async fn scenario() -> Observed {
    ws::install_log_capture();
    let env = Env::start(&[Peer::App, Peer::App, Peer::App, Peer::Script]).await;
    let mut starter = env.app().await;
    let mut run_only = env.d.app().await;
    let mut nonui = env.d.app_without_run_ui().await;
    let mut plain = env.d.script().await;
    let mut tcp = env.tcp_claiming_offers().await;
    let mut broadcast_rx = env.d.server.tx.subscribe();

    // The offering focus has a live session whose stdin is captured.
    let stdin_log = env.d.file("offering-session-stdin.log");
    env.d
        .session_mgr
        .lock()
        .unwrap()
        .spawn_program_for_test(
            TAG,
            "/bin/sh".into(),
            vec!["-c".into(), format!("cat > '{}'", stdin_log.display())],
        )
        .expect("spawn the stub session");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stdin_before = std::fs::read(&stdin_log).unwrap_or_default();

    let canary = format!("OFFERCANARY{}", uuid::Uuid::new_v4().simple());
    let note_canary = format!("NOTECANARY{}", uuid::Uuid::new_v4().simple());
    let command = format!("echo {canary}");
    let args = json!({ "command": command, "note": note_canary });
    let g = env.session(TAG);
    let tool_result = env.call(Some(TAG), args.clone()).await;
    let offer_id = tool_result["offer_id"]
        .as_str()
        .unwrap_or_else(|| panic!("refused: {tool_result}"))
        .to_string();
    env.observe(TAG, g, "toolu_canary", &args);
    wait_offers(&mut starter, 0, TAG, |o| {
        o.iter()
            .any(|x| x.offer_id == offer_id && x.state == OfferState::Live)
    })
    .await;
    env.advance_ms(1_500);
    let req = start_offer(
        &mut starter,
        TAG,
        &offer_id,
        &sha256_hex(&command),
        "",
        None,
    )
    .await;
    let run_id = starter.started(&req).await;
    let fin = starter.finished(&run_id).await;

    for c in [&mut run_only, &mut nonui, &mut plain] {
        c.sync().await;
    }
    tcp.sync().await;
    env.d.server.broadcast(ServerMsg::Pong);
    let mut broadcast = Vec::new();
    loop {
        let msg = tokio::time::timeout(WAIT, broadcast_rx.recv())
            .await
            .expect("the fence frame on the broadcast channel")
            .expect("the broadcast channel is open");
        let is_fence = matches!(msg, ServerMsg::Pong);
        broadcast.push(serde_json::to_string(&msg).unwrap());
        if is_fence {
            break;
        }
    }
    loop {
        match broadcast_rx.try_recv() {
            Ok(m) => broadcast.push(serde_json::to_string(&m).unwrap()),
            Err(TryRecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    for c in [&mut run_only, &mut nonui, &mut plain] {
        c.settle_ms(150).await;
    }
    tcp.settle_ms(150).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stdin_after = std::fs::read(&stdin_log).unwrap_or_default();

    Observed {
        env,
        canary,
        note_canary,
        command,
        offer_id,
        tool_result,
        run_id,
        fin,
        starter,
        run_only,
        nonui,
        plain,
        tcp,
        broadcast,
        stdin_before,
        stdin_after,
    }
}

impl Observed {
    fn secrets(&self) -> [&str; 2] {
        [&self.canary, &self.note_canary]
    }

    fn assert_clean(&self, who: &str, raw: &[String]) {
        for secret in self.secrets() {
            for frame in raw {
                assert!(
                    !contains(frame, secret),
                    "{who} was sent the offer's text ({secret}): {}",
                    &frame[..frame.len().min(300)]
                );
            }
        }
    }
}

#[tokio::test]
async fn the_app_showing_offers_gets_the_card_and_the_run_and_the_agent_only_its_ack() {
    let o = scenario().await;
    let card = o
        .starter
        .log
        .iter()
        .find_map(|m| match m {
            ServerMsg::CommandOffers { tag, offers } if tag == TAG => {
                offers.iter().find(|x| x.offer_id == o.offer_id).cloned()
            }
            _ => None,
        })
        .expect("the app was shown the card");
    assert_eq!(card.command, o.command);
    assert_eq!(card.note.as_deref(), Some(o.note_canary.as_str()));
    assert_eq!(card.tool_use_id, "toolu_canary");
    assert_eq!(card.cwd, o.env.d.work.display().to_string());
    let (script, _, source) = started_frame(&o.starter, &o.run_id);
    assert_eq!(script, o.command);
    assert_eq!(source, RunSource::Offer);
    assert_eq!(
        format!("{}{}", o.fin.output.head, o.fin.output.tail),
        format!("{}\n", o.canary)
    );
    let mut keys: Vec<&str> = o
        .tool_result
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["expires_at", "offer_id", "ok"]);
}

#[tokio::test]
async fn a_connection_that_did_not_declare_command_offers_ui_is_never_sent_an_offer() {
    let o = scenario().await;
    assert!(
        !o.run_only.log.iter().any(is_offers_frame),
        "an app window without command_offers_ui was sent offers: {}",
        o.run_only.summary()
    );
    // It is a run viewer: it may see the run, never the note on the card.
    for frame in &o.run_only.raw {
        assert!(
            !contains(frame, &o.note_canary),
            "the note reached a run-only window"
        );
    }
    for (who, frames, raw) in [
        (
            "the app window without either capability",
            o.nonui.log.iter().collect::<Vec<_>>(),
            &o.nonui.raw,
        ),
        (
            "a plain local peer",
            o.plain.log.iter().collect(),
            &o.plain.raw,
        ),
        ("a TCP peer", o.tcp.log.iter().collect(), &o.tcp.raw),
    ] {
        assert!(
            !frames.iter().any(|m| is_offers_frame(m)),
            "{who} was sent an offer frame"
        );
        assert!(
            !frames.iter().any(|m| is_run_frame(m)),
            "{who} was sent a run frame"
        );
        o.assert_clean(who, raw);
    }
}

#[tokio::test]
async fn a_broadcast_subscriber_never_sees_an_offer_or_its_text() {
    let o = scenario().await;
    for json in &o.broadcast {
        let v: Value = serde_json::from_str(json).unwrap();
        let t = v["type"].as_str().unwrap_or("");
        assert_ne!(t, "command_offers", "an offer frame on broadcast_tx");
        assert!(
            !t.starts_with("run_command_"),
            "a run frame on broadcast_tx: {t}"
        );
        for secret in o.secrets() {
            assert!(
                !contains(json, secret),
                "the offer's text on broadcast_tx: {}",
                &json[..json.len().min(300)]
            );
        }
    }
}

#[tokio::test]
async fn the_audit_the_logs_and_the_activity_feed_hold_no_offered_text() {
    let o = scenario().await;
    let made = o
        .env
        .d
        .wait_audit("offer_made", 1, |l| l["event"] == "offer_made")
        .await;
    assert_eq!(made[0]["offer_id"], o.offer_id.as_str());
    assert_eq!(made[0]["sha256"], sha256_hex(&o.command).as_str());
    let started = o
        .env
        .d
        .wait_audit("run_started", 1, |l| l["event"] == "run_started")
        .await;
    assert_eq!(started[0]["run_id"], o.run_id.as_str());
    assert_eq!(started[0]["offer_id"], o.offer_id.as_str());
    o.env
        .d
        .wait_audit("run_finished", 1, |l| l["event"] == "run_finished")
        .await;
    let text = o.env.d.audit_text();
    for secret in o.secrets() {
        assert!(!text.contains(secret), "the audit holds {secret}:\n{text}");
    }

    let logs = ws::captured_logs();
    for secret in o.secrets() {
        assert!(
            !logs.contains(secret),
            "a log line holds {secret}:\n{}",
            logs.lines()
                .filter(|l| l.contains(secret))
                .take(5)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    let mgr = o.env.d.session_mgr.lock().unwrap();
    assert!(mgr.activity_streams_for_focus(TAG).is_empty());
    drop(mgr);
    for name in [
        "mcp__nostromo__nostromo_offer_command",
        "mcp__nostromo__nostromo.offer_command",
    ] {
        let summary = nostromo::activity::summary::summarize(
            name,
            &json!({ "command": o.command, "note": o.note_canary }),
        );
        for secret in o.secrets() {
            assert!(
                !summary.contains(secret),
                "the feed summary holds {secret}: {summary}"
            );
        }
    }
}

#[tokio::test]
async fn the_offering_session_learns_nothing_of_the_run() {
    let o = scenario().await;
    assert!(
        o.env.d.session_mgr.lock().unwrap().has_live_session(TAG),
        "harness: the offering session must still be running to prove anything"
    );
    assert_eq!(
        o.stdin_after, o.stdin_before,
        "a byte reached the offering session's stdin"
    );
    assert!(
        o.env
            .d
            .session_mgr
            .lock()
            .unwrap()
            .queued_typed_texts(TAG)
            .is_empty(),
        "something was queued for the offering focus"
    );
}

#[test]
fn an_offer_frame_is_local_only_and_withheld_from_every_network_trust() {
    let now = Utc::now();
    let frame = ServerMsg::CommandOffers {
        tag: "ordinary-focus".into(),
        offers: vec![CommandOfferWire {
            offer_id: "o".into(),
            tool_use_id: "toolu".into(),
            command: "ls".into(),
            note: Some("n".into()),
            agent: "cody".into(),
            cwd: "/tmp".into(),
            offered_at: now,
            runnable_after: now,
            expires_at: now,
            state: OfferState::Live,
        }],
    };
    assert_eq!(classify_server_msg(&frame), ServerClass::LocalOnly);
    let tags = SensitiveTags::in_memory();
    for trust in [
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Routed,
        PeerTrust::Satellite {
            admin: nostromo::ipc::devices::SatelliteAdmin::Full,
        },
        PeerTrust::Satellite {
            admin: nostromo::ipc::devices::SatelliteAdmin::Off,
        },
    ] {
        assert!(!may_receive(trust, &frame, &tags), "{trust:?}");
        assert!(outbound(trust, frame.clone(), &tags).is_none(), "{trust:?}");
    }
    assert_eq!(
        network_policy(&ClientMsg::CommandOffersSetEnabled { enabled: false }),
        NetworkPolicy::Refused
    );
}

#[tokio::test]
async fn the_network_filter_withholds_an_offer_frame_even_if_one_were_broadcast() {
    let env = Env::start(&[Peer::Script]).await;
    let mut plain = env.d.script().await;
    let mut tcp = env.tcp_claiming_offers().await;
    let inject = format!("INJECTEDOFFER{}", uuid::Uuid::new_v4().simple());
    let (plain_from, tcp_from) = (plain.mark(), tcp.mark());
    let now = Utc::now();
    env.d.server.broadcast(ServerMsg::CommandOffers {
        tag: TAG.into(),
        offers: vec![CommandOfferWire {
            offer_id: "injected".into(),
            tool_use_id: "toolu".into(),
            command: inject.clone(),
            note: None,
            agent: "cody".into(),
            cwd: "/tmp".into(),
            offered_at: now,
            runnable_after: now,
            expires_at: now,
            state: OfferState::Live,
        }],
    });
    env.d.server.broadcast(ServerMsg::Pong);
    plain
        .wait_since(plain_from, "the fence", |m| matches!(m, ServerMsg::Pong))
        .await;
    tcp.wait_since(tcp_from, "the fence", |m| matches!(m, ServerMsg::Pong))
        .await;
    assert!(
        plain.raw[plain_from..].iter().any(|r| contains(r, &inject)),
        "control: a local subscriber gets a broadcast frame"
    );
    assert!(
        !tcp.raw[tcp_from..].iter().any(|r| contains(r, &inject)),
        "a TCP peer was sent a broadcast offer frame"
    );
}
