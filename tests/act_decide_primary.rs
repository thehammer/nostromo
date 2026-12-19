//! The device **Act tier, decisions on the primary** (`docs/device-decisions.md`,
//! D2): an accepted Act phone answers a decision that a session on the **primary
//! itself** is asking (`nostromo.ask_decision`), with a signed `device_act_decide`
//! addressed to the name the primary tells a network peer in `Welcome.host`. The
//! primary runs the answer itself, in the gate order a satellite runs, behind its
//! own "Decisions from devices" switch. A decision of a personal satellite is still
//! forwarded to it and answered there; the phone is told at each step.
//!
//! The rig is the real primary of `tests/support/ws_rig.rs` (Unix socket, WebSocket
//! listener, device registry) with the daemon's decision registry shared with the
//! MCP tool, as `nostromd` shares it, and `tests/support/act_world.rs` for the
//! phone, its key and the satellite world. The device's side is written out here
//! independently of the daemon: the card digest is recomputed from the frame the
//! phone was sent, and the signed body is `"{request_id}\n{card_digest}\n{answer}"`.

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

use nostromo::ipc::decisions::DecisionOutcome;
use nostromo::ipc::protocol::{DecisionChoice, DecisionResolution, DeviceDecisionAnswer};
use nostromo::mcp::tools::ask_decision;
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PerriDaemonState};
use tokio::sync::oneshot;

const PROMPT: &str = "Which database should the migration target?";
const DETAIL: &str = "It is irreversible once run.";
const LABEL_A: &str = "Alpha store";
const LABEL_B: &str = "Beta store";
const LABEL_C: &str = "Gamma store";

fn choice(id: &str, label: &str) -> DecisionChoice {
    DecisionChoice {
        id: id.into(),
        label: label.into(),
        detail: None,
        is_default: false,
    }
}

fn three() -> Vec<DecisionChoice> {
    vec![
        choice("a", LABEL_A),
        choice("b", LABEL_B),
        choice("c", LABEL_C),
    ]
}

/// The card digest as a phone computes it from what it drew.
fn digest_with_deadline(
    request_id: &str,
    deadline_ms: Option<i64>,
    prompt: &str,
    detail: &str,
    choices: &[DecisionChoice],
) -> String {
    let mut bytes = String::from("nostromo-decision-card/1\n");
    let deadline = deadline_ms.map(|m| m.to_string()).unwrap_or_default();
    bytes.push_str(&format!("{request_id}\n{deadline}\n"));
    bytes.push_str(&format!("{}:{}\n", prompt.len(), prompt));
    bytes.push_str(&format!("{}:{}\n", detail.len(), detail));
    bytes.push_str(&format!("{}\n", choices.len()));
    for c in choices {
        let d = c.detail.clone().unwrap_or_default();
        bytes.push_str(&format!(
            "{}:{}\t{}:{}\t{}:{}\n",
            c.id.len(),
            c.id,
            c.label.len(),
            c.label,
            d.len(),
            d
        ));
    }
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes.as_bytes()))
}

impl<'k> Signer<'k> {
    fn decide(
        &self,
        host: &str,
        tag: &str,
        request_id: &str,
        digest: &str,
        answer: &DeviceDecisionAnswer,
        at_ms: u64,
    ) -> ClientMsg {
        let id = fresh_action_id();
        let said = match answer {
            DeviceDecisionAnswer::Choice { choice_id } => format!("choice:{choice_id}"),
            _ => "dismiss".to_string(),
        };
        let body = format!("{request_id}\n{digest}\n{said}");
        ClientMsg::DeviceActDecide {
            host: host.into(),
            tag: tag.into(),
            request_id: request_id.into(),
            card_digest: digest.into(),
            answer: answer.clone(),
            proof: self.proof("decide", host, tag, body.as_bytes(), &id, at_ms),
        }
    }
}

/// A decision request as one connection was sent it.
#[derive(Debug, Clone)]
struct Card {
    request_id: String,
    host: Option<String>,
    digest: String,
    devices_may_answer: bool,
    you_may_answer: bool,
}

/// The card a phone draws from a `decision_request`, and what it was told.
fn card_of(m: &ServerMsg) -> Option<Card> {
    let ServerMsg::DecisionRequest {
        request_id,
        prompt,
        detail,
        choices,
        host,
        devices_may_answer,
        you_may_answer,
        ..
    } = m
    else {
        return None;
    };
    // The deadline as it is on the wire, parsed to milliseconds as a phone does.
    let wire = serde_json::to_value(m).unwrap();
    let deadline_ms = wire.get("deadline").and_then(Value::as_str).map(|t| {
        chrono::DateTime::parse_from_rfc3339(t)
            .unwrap()
            .timestamp_millis()
    });
    Some(Card {
        request_id: request_id.clone(),
        host: host.clone(),
        digest: digest_with_deadline(
            request_id,
            deadline_ms,
            prompt,
            detail.as_deref().unwrap_or(""),
            choices,
        ),
        devices_may_answer: *devices_may_answer,
        you_may_answer: *you_may_answer,
    })
}

fn is_request(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DecisionRequest { .. })
}

fn is_resolved(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DecisionResolved { .. })
}

/// `(resolution, choice, host, by_device)` of a resolved frame.
fn resolved_of(
    m: &ServerMsg,
) -> (
    DecisionResolution,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    match m {
        ServerMsg::DecisionResolved {
            resolution,
            choice_id,
            host,
            by_device,
            ..
        } => (
            *resolution,
            choice_id.clone(),
            host.clone(),
            by_device.clone(),
        ),
        other => panic!("not a resolved decision: {other:?}"),
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary's own session
// ═════════════════════════════════════════════════════════════════════════════

/// A primary with a paired Act phone, the Mac app as the one who can answer, and
/// a session on the primary that asks through the MCP tool.
struct Primary {
    rig: Rig,
    phone: Phone,
    key: DeviceKey,
    /// The Mac app: a verified local peer subscribed to decisions.
    app: Conn,
    mcp: McpSharedState,
    /// The name the primary told the phone it answers to.
    host: String,
    _admin: Conn,
}

impl Primary {
    async fn new() -> Primary {
        let rig = Rig::new().await;
        // As `nostromd` wires them: every resolution is announced, and the
        // primary knows which focuses exist (an unknown tag is closed to devices).
        rig.decisions
            .lock()
            .unwrap()
            .configure_broadcast(rig.server.tx.clone());
        rig.session_mgr
            .lock()
            .unwrap()
            .set_focus_registry(vec![focus_json(TAG, "/code/blog")]);
        rig.server.device_decisions().configure(true, None);

        let mut admin = rig.unix(vec![Topic::Devices], false).await;
        let mut phone = Phone::new(&rig, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        let app = rig.unix(vec![Topic::Decision], true).await;
        let host = match phone.conn.welcome.clone() {
            Some(ServerMsg::Welcome { host: Some(h), .. }) => h,
            other => panic!("the phone's Welcome names no host: {other:?}"),
        };
        let mcp = McpSharedState::for_daemon(DaemonMcpBackend {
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
        });
        Primary {
            rig,
            phone,
            key,
            app,
            mcp,
            host,
            _admin: admin,
        }
    }

    /// The session on the primary asks (the MCP tool blocks until answered).
    fn ask(&self, choices: Vec<DecisionChoice>) -> tokio::task::JoinHandle<Value> {
        let state = self.mcp.clone();
        let args = json!({
            "prompt": PROMPT,
            "detail": DETAIL,
            "choices": choices
                .iter()
                .map(|c| json!({"id": c.id, "label": c.label}))
                .collect::<Vec<_>>(),
            "view_id": TAG,
            "timeout_secs": 60,
        });
        tokio::spawn(async move { ask_decision::handle(&state, &args, Some(TAG)).await })
    }

    /// The decision as the phone was sent it.
    async fn phone_card(&mut self) -> Card {
        let m = self
            .phone
            .conn
            .next_matching("the decision on the phone", is_request)
            .await;
        card_of(&m).unwrap()
    }

    fn pick(&self, card: &Card, id: &str) -> ClientMsg {
        self.pick_for(&self.host, card, id)
    }

    fn pick_for(&self, host: &str, card: &Card, id: &str) -> ClientMsg {
        Signer::new(&self.key, &self.phone.id).decide(
            host,
            TAG,
            &card.request_id,
            &card.digest,
            &DeviceDecisionAnswer::Choice {
                choice_id: id.into(),
            },
            real_now_ms(),
        )
    }

    async fn run(&mut self, msg: &ClientMsg) -> Vec<Outcome> {
        let id = action_id_of(msg);
        self.phone.conn.send(msg).await;
        self.phone.story(&id).await
    }

    fn still_open(&self, card: &Card) -> bool {
        self.rig
            .decisions
            .lock()
            .unwrap()
            .active_request_id(TAG)
            .as_deref()
            == Some(card.request_id.as_str())
    }

    async fn agent_told(pending: tokio::task::JoinHandle<Value>) -> Value {
        tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .expect("the asking session is answered")
            .unwrap()
    }
}

#[tokio::test]
async fn an_act_phone_answers_a_decision_of_a_session_on_the_primary_and_the_session_gets_its_choice(
) {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let card = p.phone_card().await;
    assert_eq!(card.host, None, "the primary's own session names no host");
    assert!(card.you_may_answer, "the phone is told it may answer");
    assert!(
        !card.devices_may_answer,
        "the host's own fact never reaches a peer"
    );

    let msg = p.pick(&card, "b");
    assert_eq!(p.run(&msg).await, vec![received(), answered(PHONE, "b")]);

    // The session that asked is handed the device's choice.
    assert_eq!(
        Primary::agent_told(pending).await,
        json!({"ok": true, "choice_id": "b"})
    );
    // The Mac app and the phone are told who answered.
    let on_app = p
        .app
        .next_matching("the resolved decision on the app", is_resolved)
        .await;
    assert_eq!(
        resolved_of(&on_app),
        (
            DecisionResolution::Answered,
            Some("b".into()),
            None,
            Some(PHONE.into())
        )
    );
    let on_phone = p
        .phone
        .conn
        .next_matching("the resolved decision on the phone", is_resolved)
        .await;
    assert_eq!(resolved_of(&on_phone).3.as_deref(), Some(PHONE));
}

#[tokio::test]
async fn the_primarys_device_activity_holds_the_answer_with_the_phones_name_and_no_text() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let card = p.phone_card().await;
    let msg = p.pick(&card, "b");
    p.run(&msg).await;
    Primary::agent_told(pending).await;

    let log = raw_log(&primary_log(&p.rig));
    assert!(log.contains("answered_decision"), "{log}");
    assert!(log.contains(PHONE), "{log}");
    for secret in [PROMPT, DETAIL, LABEL_A, LABEL_B, LABEL_C] {
        assert!(
            !log.contains(secret),
            "the activity line leaked text: {log}"
        );
    }
    assert!(!log.contains(&card.digest), "{log}");
}

#[tokio::test]
async fn a_signed_dismiss_on_the_primary_returns_dismissed_to_the_session() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let card = p.phone_card().await;
    let msg = Signer::new(&p.key, &p.phone.id).decide(
        &p.host,
        TAG,
        &card.request_id,
        &card.digest,
        &DeviceDecisionAnswer::Dismiss,
        real_now_ms(),
    );
    assert_eq!(
        p.run(&msg).await,
        vec![
            received(),
            (ActState::Answered, None, Some(PHONE.to_string()), None)
        ]
    );
    assert_eq!(
        Primary::agent_told(pending).await,
        json!({"ok": true, "outcome": "dismissed"})
    );
    let on_app = p
        .app
        .next_matching("the resolved decision", is_resolved)
        .await;
    assert_eq!(
        resolved_of(&on_app),
        (
            DecisionResolution::Dismissed,
            None,
            None,
            Some(PHONE.into())
        )
    );
}

#[tokio::test]
async fn the_mac_app_never_sees_the_device_facts_of_a_decision() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let on_app = p
        .app
        .next_matching("the decision on the app", is_request)
        .await;
    let card = card_of(&on_app).unwrap();
    assert!(!card.you_may_answer);
    assert!(!card.devices_may_answer);
    let json = serde_json::to_string(&on_app).unwrap();
    assert!(!json.contains("you_may_answer"), "{json}");
    assert!(!json.contains("devices_may_answer"), "{json}");
    // Let the session finish.
    let phone_card = p.phone_card().await;
    let msg = p.pick(&phone_card, "a");
    p.run(&msg).await;
    Primary::agent_told(pending).await;
}

#[tokio::test]
async fn with_the_switch_off_the_phone_is_not_offered_the_answer_and_a_forced_one_is_refused() {
    let mut p = Primary::new().await;
    p.rig.server.device_decisions().configure(false, None);
    let pending = p.ask(three());
    let card = p.phone_card().await;
    assert!(!card.you_may_answer, "the switch is off");
    assert!(!card.devices_may_answer);

    let msg = p.pick(&card, "a");
    assert_eq!(p.run(&msg).await, vec![refused(ActRefusal::DecisionsOff)]);
    assert!(p.still_open(&card), "the decision stays open");

    // The Mac's own answer resolves it, with no device named.
    p.rig
        .decisions
        .lock()
        .unwrap()
        .answer(&card.request_id, Some("c".into()));
    assert_eq!(
        Primary::agent_told(pending).await,
        json!({"ok": true, "choice_id": "c"})
    );
    let on_app = p
        .app
        .next_matching("the resolved decision", is_resolved)
        .await;
    assert_eq!(resolved_of(&on_app).3, None);
}

#[tokio::test]
async fn a_refusal_of_a_decide_on_the_primary_is_final_after_the_switch_is_turned_on() {
    let mut p = Primary::new().await;
    p.rig.server.device_decisions().configure(false, None);
    let pending = p.ask(three());
    let card = p.phone_card().await;
    let msg = p.pick(&card, "a");
    assert_eq!(p.run(&msg).await, vec![refused(ActRefusal::DecisionsOff)]);

    p.rig.server.device_decisions().configure(true, None);
    // The same signed frame is told the same refusal and decides nothing.
    p.phone.conn.send(&msg).await;
    let story = p.phone.story(&action_id_of(&msg)).await;
    assert_eq!(story, vec![refused(ActRefusal::DecisionsOff)]);
    assert!(p.still_open(&card));

    // A fresh signed answer is a new action and is taken.
    let fresh = p.pick(&card, "a");
    assert_eq!(p.run(&fresh).await, vec![received(), answered(PHONE, "a")]);
    assert_eq!(
        Primary::agent_told(pending).await,
        json!({"ok": true, "choice_id": "a"})
    );
}

#[tokio::test]
async fn a_decision_the_mac_answered_first_is_told_answered_elsewhere_naming_the_primary() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let card = p.phone_card().await;
    p.rig
        .decisions
        .lock()
        .unwrap()
        .answer(&card.request_id, Some("c".into()));
    assert_eq!(
        Primary::agent_told(pending).await,
        json!({"ok": true, "choice_id": "c"})
    );
    let msg = p.pick(&card, "a");
    assert_eq!(
        p.run(&msg).await,
        vec![received(), answered_elsewhere(&p.host, Some("c"))]
    );
}

#[tokio::test]
async fn a_digest_of_another_card_is_refused_request_changed_and_the_decision_stays_open() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let mut card = p.phone_card().await;
    card.digest = digest_with_deadline(
        &card.request_id,
        None,
        "Another question?",
        DETAIL,
        &three(),
    );
    let msg = p.pick(&card, "a");
    assert_eq!(
        p.run(&msg).await,
        vec![received(), refused(ActRefusal::RequestChanged)]
    );
    assert!(p.still_open(&card));
    p.rig
        .decisions
        .lock()
        .unwrap()
        .answer(&card.request_id, None);
    Primary::agent_told(pending).await;
}

#[tokio::test]
async fn a_decision_with_five_choices_stays_on_the_mac_and_the_phone_is_not_offered_it() {
    let mut p = Primary::new().await;
    let mut five = three();
    five.push(choice("d", "Delta store"));
    five.push(choice("e", "Epsilon store"));
    let pending = p.ask(five);
    let on_phone = p
        .phone
        .conn
        .next_matching("the decision on the phone", is_request)
        .await;
    let card = card_of(&on_phone).unwrap();
    assert!(!card.you_may_answer);
    assert!(matches!(
        on_phone,
        ServerMsg::DecisionRequest {
            stays_on_host: Some(_),
            ..
        }
    ));
    let msg = p.pick(&card, "a");
    assert_eq!(
        p.run(&msg).await,
        vec![received(), refused(ActRefusal::NotAnswerable)]
    );
    assert!(p.still_open(&card));
    p.rig
        .decisions
        .lock()
        .unwrap()
        .answer(&card.request_id, None);
    Primary::agent_told(pending).await;
}

#[tokio::test]
async fn a_phone_that_lost_act_is_not_offered_the_answer_and_is_refused_not_act() {
    let mut p = Primary::new().await;
    p.rig
        .registry
        .withdraw_act(&p.phone.id)
        .expect("Act withdrawn");
    let pending = p.ask(three());
    let card = p.phone_card().await;
    assert!(!card.you_may_answer, "no Act, no offer");
    let msg = p.pick(&card, "a");
    assert_eq!(p.run(&msg).await, vec![refused(ActRefusal::NotAct)]);
    assert!(p.still_open(&card));
    p.rig
        .decisions
        .lock()
        .unwrap()
        .answer(&card.request_id, None);
    Primary::agent_told(pending).await;
}

#[tokio::test]
async fn every_other_verb_for_the_primarys_own_name_is_still_refused_host_unreachable() {
    let mut p = Primary::new().await;
    let host = p.host.clone();
    let now = real_now_ms();
    let signer = Signer::new(&p.key, &p.phone.id);
    let msgs = [
        ("send", signer.send(&host, TAG, "hello", now)),
        ("stop", signer.stop(&host, TAG, None, now)),
        (
            "answer",
            signer.answer(&host, TAG, Some("toolu_1"), "turn-1", 0, 1, "SQLite", now),
        ),
    ];
    for (name, msg) in msgs {
        assert_eq!(
            p.run(&msg).await,
            vec![refused(ActRefusal::HostUnreachable)],
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_decide_for_a_host_name_the_primary_does_not_answer_to_is_host_unreachable() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let card = p.phone_card().await;
    let msg = p.pick_for("not-this-primary", &card, "a");
    assert_eq!(
        p.run(&msg).await,
        vec![refused(ActRefusal::HostUnreachable)]
    );
    assert!(p.still_open(&card));
    p.rig
        .decisions
        .lock()
        .unwrap()
        .answer(&card.request_id, None);
    Primary::agent_told(pending).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary's own gate, the real one: sensitive and protected focuses
// ═════════════════════════════════════════════════════════════════════════════

impl Primary {
    /// The phone is not offered the answer, and a signed answer forced anyway is
    /// refused `focus_closed` with the decision left open.
    async fn assert_closed_to_the_phone(&mut self, pending: tokio::task::JoinHandle<Value>) {
        // The phone may not be sent the card at all (a sensitive focus is
        // withheld from devices); the Mac app has it, and a phone that knew the
        // card could still sign for it.
        let on_app = self
            .app
            .next_matching("the decision on the app", is_request)
            .await;
        let card = card_of(&on_app).unwrap();
        assert!(!card.you_may_answer, "the phone is not offered the answer");
        assert!(!card.devices_may_answer);
        let msg = self.pick(&card, "a");
        assert_eq!(self.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
        assert!(self.still_open(&card), "the decision stays open");
        self.rig
            .decisions
            .lock()
            .unwrap()
            .answer(&card.request_id, None);
        Primary::agent_told(pending).await;
    }
}

#[tokio::test]
async fn a_sensitive_focus_is_not_offered_to_the_phone_and_a_forced_answer_is_focus_closed() {
    let mut p = Primary::new().await;
    p.rig
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag(TAG);
    let pending = p.ask(three());
    p.assert_closed_to_the_phone(pending).await;
}

#[tokio::test]
async fn a_focus_in_a_protected_repository_is_not_offered_and_a_forced_answer_is_focus_closed() {
    let mut p = Primary::new().await;
    p.rig
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus_json(TAG, "/code/admin-portal")]);
    let pending = p.ask(three());
    p.assert_closed_to_the_phone(pending).await;
}

#[tokio::test]
async fn the_gate_follows_a_registry_update_without_asking_the_session_manager() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let card = p.phone_card().await;
    assert!(card.you_may_answer, "an ordinary focus is open");

    // The focus now lives in a protected repository. Another thread holds the
    // session manager's lock the whole time: a gate that asked it would hang.
    let mgr = Arc::clone(&p.rig.session_mgr);
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let mut guard = mgr.lock().unwrap();
        guard.set_focus_registry(vec![focus_json(TAG, "/code/referral-monitor")]);
        held_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    held_rx.recv().unwrap();
    let msg = p.pick(&card, "a");
    let id = action_id_of(&msg);
    p.phone.conn.send(&msg).await;
    let story = tokio::time::timeout(Duration::from_secs(10), p.phone.story(&id)).await;
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    let story = story.expect("the gate answers from its snapshot, not from the session manager");
    assert_eq!(story, vec![refused(ActRefusal::FocusClosed)]);
    assert!(p.still_open(&card));

    // And back: the focus moves out of it, and the same decision is answerable.
    p.rig
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus_json(TAG, "/code/blog")]);
    let msg = p.pick(&card, "b");
    assert_eq!(p.run(&msg).await, vec![received(), answered(PHONE, "b")]);
    Primary::agent_told(pending).await;
}

#[test]
fn a_decision_raised_while_a_session_stops_does_not_deadlock_the_daemon() {
    // The session manager takes the decisions lock while it holds its own (a
    // stopping session cancels its decisions); the registry runs the gate under
    // its own lock. The gate must therefore never take the manager's.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let p = rt.block_on(Primary::new());
    let mgr = Arc::clone(&p.rig.session_mgr);
    let decisions = Arc::clone(&p.rig.decisions);
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<&'static str>();

    let stopper = {
        let (mgr, decisions, done) = (Arc::clone(&mgr), Arc::clone(&decisions), done_tx.clone());
        std::thread::spawn(move || {
            for round in 0..20 {
                let mut m = mgr.lock().unwrap();
                if round == 0 {
                    held_tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(200));
                }
                m.set_focus_registry(vec![focus_json(TAG, "/code/blog")]);
                decisions.lock().unwrap().cancel_tag(TAG);
            }
            done.send("stop").unwrap();
        })
    };
    let asker = {
        let decisions = Arc::clone(&decisions);
        std::thread::spawn(move || {
            held_rx.recv().unwrap();
            for _ in 0..20 {
                let mut d = decisions.lock().unwrap();
                let (id, _rx, _shown) = d.submit(TAG.into(), PROMPT.into(), None, three(), None);
                d.restamp_active();
                d.answer(&id, Some("a".into()));
            }
            done_tx.send("decide").unwrap();
        })
    };
    for _ in 0..2 {
        if done_rx.recv_timeout(Duration::from_secs(20)).is_err() {
            // The rig's drop would take the very lock the threads deadlocked on.
            std::mem::forget(p);
            std::mem::forget(rt);
            panic!("the daemon deadlocked: the decision gate waits on the session manager");
        }
    }
    stopper.join().unwrap();
    asker.join().unwrap();
    drop(rt);
}

// ═════════════════════════════════════════════════════════════════════════════
// reading the state of the primary's own decides
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_status_read_for_the_primarys_own_name_answers_from_its_record() {
    let mut p = Primary::new().await;
    let pending = p.ask(three());
    let card = p.phone_card().await;
    let msg = p.pick(&card, "b");
    let id = action_id_of(&msg);
    assert_eq!(p.run(&msg).await, vec![received(), answered(PHONE, "b")]);
    Primary::agent_told(pending).await;

    let unknown = fresh_action_id();
    p.phone
        .conn
        .send(&ClientMsg::DeviceActStatus {
            host: p.host.clone(),
            action_ids: vec![id.clone(), unknown.clone()],
        })
        .await;
    // The record keeps the state, not who answered or what.
    assert_eq!(
        p.phone.story(&id).await,
        vec![(ActState::Answered, None, None, None)]
    );
    assert_eq!(
        p.phone.until(&unknown, ActState::Unknown).await,
        vec![(ActState::Unknown, None, None, None)]
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// a satellite cannot take the primary's name
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_satellite_named_like_the_primary_is_refused_at_admission() {
    let p = Primary::new().await;
    let r = p
        .rig
        .registry
        .redeem_with_egress(
            &p.host,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            Some(Egress::Personal),
            None,
        )
        .expect("a satellite record");
    let mut req = format!("ws://127.0.0.1:{}", p.rig.ws_port)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", r.token)).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("the upgrade");
    ws.send(Message::Text(
        serde_json::to_string(&UplinkFrame::Client {
            msg: ClientMsg::Hello {
                capabilities: vec![],
                client_id: "raw-same-name".into(),
                protocol_version: PROTOCOL_VERSION,
                client_kind: None,
                client_build: None,
                role: Some(HelloRole::Satellite {
                    host: p.host.clone(),
                    egress: Egress::Personal,
                }),
            },
        })
        .unwrap(),
    ))
    .await
    .unwrap();
    ws.send(Message::Text(
        serde_json::to_string(&UplinkFrame::Client {
            msg: Conn::subscribe(vec![Topic::Devices]),
        })
        .unwrap(),
    ))
    .await
    .unwrap();
    let mut refused_with = None;
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(m)) = ws.next().await {
            if let Message::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap();
                let m = if v["msg"].is_object() { &v["msg"] } else { &v };
                if m["type"] == "unauthorized" {
                    refused_with = m["reason"].as_str().map(str::to_string);
                    break;
                }
            }
        }
    })
    .await;
    assert_eq!(refused_with.as_deref(), Some("host_name_is_the_primarys"));
    assert!(
        !p.rig.hub.router().is_connected(&p.host),
        "the satellite is not entered in the host table"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Welcome
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_primary_lists_act_decide_and_names_itself_to_a_network_peer() {
    let rig = Rig::new().await;
    let minted = rig.mint_device("Sample iPhone");
    let phone = rig.device(&minted.token, &[], vec![]).await;
    assert!(
        phone.features().iter().any(|f| f == "act_decide_v1"),
        "{:?}",
        phone.features()
    );
    match phone.welcome.clone() {
        Some(ServerMsg::Welcome { host: Some(h), .. }) => {
            assert!(!h.trim().is_empty(), "an empty host name");
            assert!(h.chars().count() <= 64, "{h:?}");
        }
        other => panic!("the Welcome names no host: {other:?}"),
    }
}

#[tokio::test]
async fn a_local_peer_is_told_act_decide_but_not_the_hosts_name() {
    let rig = Rig::new().await;
    let local = rig.unix(vec![], false).await;
    assert!(local.features().iter().any(|f| f == "act_decide_v1"));
    assert!(matches!(
        local.welcome,
        Some(ServerMsg::Welcome { host: None, .. })
    ));
    let app = rig.unix(vec![], true).await;
    assert!(matches!(
        app.welcome,
        Some(ServerMsg::Welcome { host: None, .. })
    ));
}

#[tokio::test]
async fn a_daemon_with_no_device_listener_neither_lists_act_decide_nor_names_a_host() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("plain.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.path().join("sessions.json"),
    )));
    let _server = Server::bind(
        &socket,
        session_mgr,
        dir.path().join("perri-state"),
        Arc::new(Mutex::new(DecisionRegistry::new())),
        Arc::new(FakePeerVerifier::always_app()),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind");
    let conn = Rig::unix_at(&socket, vec![]).await;
    assert!(
        !conn.features().iter().any(|f| f == "act_decide_v1"),
        "{:?}",
        conn.features()
    );
    assert!(matches!(
        conn.welcome,
        Some(ServerMsg::Welcome { host: None, .. })
    ));
}

// ═════════════════════════════════════════════════════════════════════════════
// a personal satellite's decision, through the primary
// ═════════════════════════════════════════════════════════════════════════════

impl World {
    /// The satellite's session asks: the request is broadcast as the MCP tool
    /// broadcasts it, and the satellite's registry announces its end.
    fn ask_on_satellite(
        &self,
        choices: Vec<DecisionChoice>,
    ) -> (String, String, oneshot::Receiver<DecisionOutcome>) {
        let mut registry = self.sat.decisions.lock().unwrap();
        registry.configure_broadcast(self.sat.server.tx.clone());
        let (request_id, rx, shown) = registry.submit(
            TAG.into(),
            PROMPT.into(),
            Some(DETAIL.into()),
            choices.clone(),
            None,
        );
        drop(registry);
        let digest = digest_with_deadline(&request_id, None, PROMPT, DETAIL, &choices);
        self.sat.server.broadcast(shown.expect("shown at once"));
        (request_id, digest, rx)
    }
}

#[tokio::test]
async fn a_satellites_decision_reaches_the_phone_with_you_may_answer_and_is_answered_end_to_end() {
    let mut w = World::new().await;
    w.sat.server.device_decisions().configure(true, None);
    let (request_id, digest, rx) = w.ask_on_satellite(three());

    let on_phone = w
        .phone
        .conn
        .next_matching("the satellite's decision on the phone", is_request)
        .await;
    let card = card_of(&on_phone).unwrap();
    assert_eq!(card.request_id, request_id);
    assert_eq!(card.host.as_deref(), Some(HOST));
    assert!(card.you_may_answer, "an accepted Act phone is offered it");
    assert!(
        !card.devices_may_answer,
        "the satellite's fact is cleared before it reaches a peer"
    );

    let msg = w.signer().decide(
        HOST,
        TAG,
        &request_id,
        &digest,
        &DeviceDecisionAnswer::Choice {
            choice_id: "b".into(),
        },
        w.now_ms(),
    );
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "b")]);
    assert_eq!(rx.await.unwrap(), DecisionOutcome::Answered("b".into()));

    // The phone is told who answered, naming the host the decision lives on.
    let resolved = w
        .phone
        .conn
        .next_matching("the resolved decision on the phone", is_resolved)
        .await;
    assert_eq!(
        resolved_of(&resolved),
        (
            DecisionResolution::Answered,
            Some("b".into()),
            Some(HOST.into()),
            Some(PHONE.into())
        )
    );
}

#[tokio::test]
async fn a_satellite_with_the_switch_off_is_not_offered_and_refuses_a_forced_answer_to_the_phone() {
    let mut w = World::new().await;
    let (request_id, digest, _rx) = w.ask_on_satellite(three());
    let on_phone = w
        .phone
        .conn
        .next_matching("the satellite's decision on the phone", is_request)
        .await;
    let card = card_of(&on_phone).unwrap();
    assert!(!card.you_may_answer, "the satellite's switch is off");
    assert!(!card.devices_may_answer);

    let msg = w.signer().decide(
        HOST,
        TAG,
        &request_id,
        &digest,
        &DeviceDecisionAnswer::Choice {
            choice_id: "a".into(),
        },
        w.now_ms(),
    );
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::DecisionsOff)]);
}

#[tokio::test]
async fn a_satellite_that_does_not_accept_the_phone_is_not_offered_the_answer() {
    let mut w = World::new().await;
    w.sat.server.device_decisions().configure(true, None);
    // The satellite's operator withdraws its acceptance of the phone.
    let (phone_id, key_id) = (w.phone.id.clone(), w.key.key_id());
    w.app.accept_and_check(&phone_id, &w.key, false).await;
    let _ = key_id;
    w.phone
        .state("the host no longer accepting", |s| s.hosts.is_empty())
        .await;
    let (_request_id, _digest, _rx) = w.ask_on_satellite(three());
    let on_phone = w
        .phone
        .conn
        .next_matching("the satellite's decision on the phone", is_request)
        .await;
    let card = card_of(&on_phone).unwrap();
    assert!(
        !card.you_may_answer,
        "a host that does not accept the phone cannot be offered to it"
    );
    assert!(!card.devices_may_answer);
}
