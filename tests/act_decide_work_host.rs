//! The device **Act tier, decisions on a work host** (`docs/device-decisions.md`,
//! "Work hosts", D4): an accepted Act phone answers an open decision of a
//! `work` satellite with a signed `device_act_decide`, and that is the one thing
//! it can do there.
//!
//! A work satellite publishes metadata only. Its decision reaches the primary as
//! a text-free shell (the pseudonymous tag, `c0..cN` choices, two closed facts)
//! on the broadcast channel, and the text reaches it as a `device_decision_card`
//! on the uplink's `act_reply` frame, which the primary keeps in memory and
//! writes only to the paired Act iPhones and iPads that host accepts.
//!
//! Two rigs. `WorkWorld` is a real primary, a real work satellite (its own
//! daemon, decision registry, acceptance store and gate) and a phone on Act
//! accepted on it. `RawWorld` is the real primary and a hand-written uplink
//! socket that plays a work host (or an older one, or a personal one), so the
//! primary's side is judged by what it does with what it is sent.
//!
//! The device's side is written out here independently of the daemon: the card
//! digest is recomputed from the card the phone was sent, and the signed body is
//! `"{request_id}\n{card_digest}\n{answer}"`.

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

use nostromo::ipc::act::AcceptedDevice;
use nostromo::ipc::decisions::{DecisionMeta, DecisionOutcome};
use nostromo::ipc::protocol::{
    DecisionChoice, DecisionResolution, DecisionStay, DeviceDecisionAnswer,
};
use tokio::sync::oneshot;

const PROMPT: &str = "Which datastore should the quarterly migration target?";
const DETAIL: &str = "It cannot be undone once it has run.";
const LABEL_A: &str = "Alpha datastore";
const LABEL_B: &str = "Beta datastore";
const LABEL_C: &str = "Gamma datastore";
/// A name for a host that is nobody's.
const RAW: &str = "tokyo-work";
/// A pseudonymous tag in shape (`f-` and eight hex).
const RAW_TAG: &str = "f-0a1b2c3d";
const RAW_REQUEST: &str = "11111111-1111-4111-8111-111111111111";

/// Every piece of a card's text: none may be in a log, a file or any frame that
/// is not the card itself.
const TEXTS: [&str; 5] = [PROMPT, DETAIL, LABEL_A, LABEL_B, LABEL_C];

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

    /// An approve, as a phone signs one.
    fn approve(&self, host: &str, tag: &str, at_ms: u64) -> ClientMsg {
        let id = fresh_action_id();
        let (card, digest, nonce) = ("c".repeat(43), "d".repeat(43), "n".repeat(22));
        let body = format!("{card}\n{digest}\nallow_once\n{nonce}");
        ClientMsg::DeviceActApprove {
            host: host.into(),
            tag: tag.into(),
            card_id: card,
            card_digest: digest,
            nonce,
            answer: nostromo::ipc::protocol::DeviceApproveAnswer::AllowOnce,
            proof: self.proof("approve", host, tag, body.as_bytes(), &id, at_ms),
        }
    }
}

fn pick(id: &str) -> DeviceDecisionAnswer {
    DeviceDecisionAnswer::Choice {
        choice_id: id.into(),
    }
}

// ── what a phone is sent ──────────────────────────────────────────────────────

fn is_card(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DeviceDecisionCard { .. })
}

fn is_request(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DecisionRequest { .. })
}

fn is_resolved(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DecisionResolved { .. })
}

/// A `device_decision_card` as the phone draws it.
#[derive(Debug, Clone)]
struct Card {
    tag: String,
    request_id: String,
    host: Option<String>,
    prompt: String,
    detail: Option<String>,
    choices: Vec<DecisionChoice>,
    stays_on_host: Option<DecisionStay>,
    digest: String,
}

fn card_of(m: &ServerMsg) -> Card {
    let ServerMsg::DeviceDecisionCard {
        tag,
        request_id,
        prompt,
        detail,
        choices,
        host,
        stays_on_host,
        ..
    } = m
    else {
        panic!("not a card: {m:?}");
    };
    // The deadline as it is on the wire, parsed to milliseconds as a phone does.
    let wire = serde_json::to_value(m).unwrap();
    let deadline_ms = wire.get("deadline").and_then(Value::as_str).map(|t| {
        chrono::DateTime::parse_from_rfc3339(t)
            .unwrap()
            .timestamp_millis()
    });
    Card {
        tag: tag.clone(),
        request_id: request_id.clone(),
        host: host.clone(),
        prompt: prompt.clone(),
        detail: detail.clone(),
        choices: choices.clone(),
        stays_on_host: *stays_on_host,
        digest: digest_with_deadline(
            request_id,
            deadline_ms,
            prompt,
            detail.as_deref().unwrap_or(""),
            choices,
        ),
    }
}

/// The text-free decision a work host publishes, as one connection was sent it.
#[derive(Debug, Clone)]
struct Shell {
    tag: String,
    request_id: String,
    host: Option<String>,
    prompt: String,
    detail: Option<String>,
    choices: Vec<(String, String)>,
    devices_may_answer: bool,
    you_may_answer: bool,
    stays_on_host: Option<DecisionStay>,
}

fn shell_of(m: &ServerMsg) -> Shell {
    let ServerMsg::DecisionRequest {
        tag,
        request_id,
        prompt,
        detail,
        choices,
        host,
        devices_may_answer,
        you_may_answer,
        stays_on_host,
        ..
    } = m
    else {
        panic!("not a decision request: {m:?}");
    };
    Shell {
        tag: tag.clone(),
        request_id: request_id.clone(),
        host: host.clone(),
        prompt: prompt.clone(),
        detail: detail.clone(),
        choices: choices
            .iter()
            .map(|c| (c.id.clone(), c.label.clone()))
            .collect(),
        devices_may_answer: *devices_may_answer,
        you_may_answer: *you_may_answer,
        stays_on_host: *stays_on_host,
    }
}

/// How many decision cards sit unread on `c` once everything sent before now has
/// arrived.
async fn cards_on(c: &mut Conn) -> usize {
    c.sync().await;
    c.inbox.iter().filter(|m| is_card(m)).count()
}

/// Nothing `c` was ever sent carries any piece of the card's text.
fn assert_no_text(what: &str, c: &Conn) {
    for raw in &c.raw {
        for text in TEXTS {
            assert!(!raw.contains(text), "{what} was sent card text: {raw}");
        }
    }
}

fn assert_no_text_in_logs() {
    let logs = captured_logs();
    for text in TEXTS {
        assert!(
            !logs.contains(text),
            "a log line carries card text {text:?}"
        );
    }
}

fn assert_no_text_in_file(what: &str, path: &Path) {
    let raw = raw_log(path);
    for text in TEXTS {
        assert!(!raw.contains(text), "{what} carries card text {text:?}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// a real work satellite
// ═════════════════════════════════════════════════════════════════════════════

/// A real primary, a real `work` satellite `HOST` with a focus `TAG` and a phone
/// on Act that the satellite accepts, the satellite's operator app (the Mac), and
/// the switch on.
struct WorkWorld {
    phone: Phone,
    key: DeviceKey,
    app: App,
    admin: Conn,
    sat: Sat,
    primary: Rig,
}

impl WorkWorld {
    async fn new() -> WorkWorld {
        Self::new_with(Opts::default()).await
    }

    async fn new_with(opts: Opts) -> WorkWorld {
        let primary = Rig::with_sessions().await;
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let sat = join_with(&primary, HOST, Egress::Work, false, &opts).await;
        let mut app = App::connect(&sat.socket).await;
        let mut phone = Phone::new(&primary, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        app.accept_and_check(&phone.id, &key, true).await;
        let (hub, id) = (Arc::clone(&primary.hub), phone.id.clone());
        Rig::wait_until(
            "the work host's acceptance to reach the primary",
            move || hub.host_accepts_decisions(HOST, &id),
        )
        .await;
        sat.server.device_decisions().configure(true, None);
        let mut world = WorkWorld {
            phone,
            key,
            app,
            admin,
            sat,
            primary,
        };
        world
            .publish_registry(&[
                (TAG, "/code/blog"),
                // A focus of a protected repository (the world's list names this one).
                ("cody-2", "/code/admin-portal"),
            ])
            .await;
        world
    }

    /// The daemon's idea of which focuses exist changes and it announces it, as
    /// it does when a session is created, marked or removed: the primary learns
    /// which sessions the host publishes from this frame alone.
    async fn publish_registry(&mut self, focuses: &[(&str, &str)]) {
        open_registry(&self.sat, focuses);
        self.sat.server.broadcast(ServerMsg::FocusRegistryUpdated {
            focuses: focuses.iter().map(|(t, p)| focus_json(t, p)).collect(),
            host: None,
        });
        let hub = Arc::clone(&self.primary.hub);
        Rig::wait_until("the primary to have the host's registry", move || {
            hub.router().has_published(HOST)
        })
        .await;
    }

    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.phone.id)
    }

    /// The work satellite's session asks (as the MCP tool does): the request is
    /// broadcast on the satellite.
    fn raise_on(
        &self,
        tag: &str,
        choices: Vec<DecisionChoice>,
        meta: DecisionMeta,
    ) -> (String, oneshot::Receiver<DecisionOutcome>) {
        let mut registry = self.sat.decisions.lock().unwrap();
        registry.configure_broadcast(self.sat.server.tx.clone());
        let (request_id, rx, shown) = registry.submit_with(
            tag.into(),
            PROMPT.into(),
            Some(DETAIL.into()),
            choices,
            None,
            meta,
        );
        drop(registry);
        self.sat
            .server
            .broadcast(shown.expect("the request is shown at once"));
        (request_id, rx)
    }

    fn raise(&self, choices: Vec<DecisionChoice>) -> (String, oneshot::Receiver<DecisionOutcome>) {
        self.raise_on(TAG, choices, DecisionMeta::default())
    }

    /// The Mac answers the open request itself.
    fn mac_answers(&self, request_id: &str, choice_id: &str) {
        self.sat
            .decisions
            .lock()
            .unwrap()
            .answer(request_id, Some(choice_id.into()));
    }

    fn is_open(&self, tag: &str, request_id: &str) -> bool {
        self.sat
            .decisions
            .lock()
            .unwrap()
            .active_request_id(tag)
            .as_deref()
            == Some(request_id)
    }

    async fn phone_card(&mut self) -> Card {
        let m = self
            .phone
            .conn
            .next_matching("the decision card on the phone", is_card)
            .await;
        card_of(&m)
    }

    async fn phone_shell(&mut self) -> Shell {
        let m = self
            .phone
            .conn
            .next_matching("the decision shell on the phone", is_request)
            .await;
        shell_of(&m)
    }

    /// The digest of the text this world raises, as a phone that drew it computes it.
    fn digest_of(&self, request_id: &str) -> String {
        digest_with_deadline(request_id, None, PROMPT, DETAIL, &three())
    }

    /// A decide for `request_id` signed by the phone for `tag` (what the phone
    /// was told the focus is called) and `digest`.
    fn decide_msg(&self, tag: &str, request_id: &str, digest: &str, choice_id: &str) -> ClientMsg {
        self.signer().decide(
            HOST,
            tag,
            request_id,
            digest,
            &pick(choice_id),
            real_now_ms(),
        )
    }

    async fn run(&mut self, msg: &ClientMsg) -> Vec<Outcome> {
        let id = action_id_of(msg);
        self.phone.conn.send(msg).await;
        self.phone.story(&id).await
    }

    fn cards_held(&self) -> usize {
        self.primary.hub.work_cards_held()
    }

    /// Wait for the primary to hold exactly `n` cards.
    async fn wait_held(&self, n: usize, what: &str) {
        let hub = Arc::clone(&self.primary.hub);
        Rig::wait_until(what, move || hub.work_cards_held() == n).await;
    }

    /// The pseudonymous tag the phone is told `TAG` is: learned from a first
    /// decision, which the Mac then answers itself.
    async fn learn_tag(&mut self) -> String {
        let (rid, _rx) = self.raise(three());
        let _card = self.phone_card().await;
        let shell = self.phone_shell().await;
        self.mac_answers(&rid, "a");
        self.wait_held(0, "the first decision's card to go").await;
        shell.tag
    }

    /// The set-up for the "no card" cases: the phone reads whatever it is sent
    /// and the primary holds none.
    async fn assert_no_card_for_phone(&mut self, what: &str) {
        assert_eq!(cards_on(&mut self.phone.conn).await, 0, "{what}");
        assert_eq!(self.cards_held(), 0, "{what}: held by the primary");
    }
}

impl App {
    /// `DeviceDecisionsSet`, answered with the state frame for its request id.
    async fn set_decisions(&mut self, enabled: bool) -> ServerMsg {
        let rid = request_id();
        let nonce = Some(self.nonce.clone());
        self.send(&ClientMsg::DeviceDecisionsSet {
            request_id: rid.clone(),
            enabled,
            operator_nonce: nonce,
        })
        .await;
        self.next_matching("the switch's state", move |m| {
            matches!(m, ServerMsg::DeviceDecisionsState { request_id: Some(r), .. } if *r == rid)
        })
        .await
    }
}

// ── D4-1: a phone answers a work host's decision ────────────────────────────

#[tokio::test]
async fn an_accepted_act_phone_answers_a_work_hosts_decision_and_the_agent_receives_the_choice() {
    let mut w = WorkWorld::new().await;
    let (request_id, rx) = w.raise(three());

    // The phone is sent the card (the text, under the tag it will sign) and the
    // text-free shell that says it may answer.
    let card = w.phone_card().await;
    let shell = w.phone_shell().await;
    assert_eq!(card.request_id, request_id);
    assert_eq!(card.host.as_deref(), Some(HOST));
    assert_eq!(card.prompt, PROMPT);
    assert_eq!(card.detail.as_deref(), Some(DETAIL));
    assert_eq!(
        card.choices
            .iter()
            .map(|c| (c.id.as_str(), c.label.as_str()))
            .collect::<Vec<_>>(),
        vec![("a", LABEL_A), ("b", LABEL_B), ("c", LABEL_C)]
    );
    assert_eq!(card.stays_on_host, None);
    assert!(
        card.tag.starts_with("f-") && card.tag.len() == 10 && card.tag != TAG,
        "the pseudonymous tag, never the focus's own: {}",
        card.tag
    );
    assert_eq!(shell.tag, card.tag, "the shell and the card name one focus");
    assert_eq!(shell.request_id, request_id);
    assert_eq!(shell.host.as_deref(), Some(HOST));
    assert!(shell.prompt.is_empty() && shell.detail.is_none());
    assert!(shell.choices.iter().all(|(_, label)| label.is_empty()));
    assert_eq!(
        shell
            .choices
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["c0", "c1", "c2"],
        "the shell carries the number of choices and nothing else about them"
    );
    assert!(
        shell.you_may_answer,
        "this phone was written the card and the host accepts it"
    );
    assert!(
        !shell.devices_may_answer,
        "the host's own fact is not sent on"
    );
    assert_eq!(w.cards_held(), 1);

    // It answers with the choice id it drew from the card.
    let msg = w.decide_msg(&card.tag, &card.request_id, &card.digest, "b");
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "b")]);
    assert_eq!(rx.await.unwrap(), DecisionOutcome::Answered("b".into()));

    // The card goes with the decision, and the text was never anywhere else.
    w.wait_held(0, "the card to go when the decision resolves")
        .await;
    assert_no_text_in_logs();
    assert_no_text_in_file("the satellite's device activity", &sat_log(&w.sat));
    assert_no_text_in_file("the primary's device activity", &primary_log(&w.primary));
    let activity = raw_log(&sat_log(&w.sat));
    assert!(activity.contains("answered_decision"), "{activity}");
    assert!(!activity.contains(&card.digest), "{activity}");
}

#[tokio::test]
async fn a_dismiss_from_the_phone_is_answered_on_a_work_host_too() {
    let mut w = WorkWorld::new().await;
    let (request_id, rx) = w.raise(three());
    let card = w.phone_card().await;
    let msg = w.signer().decide(
        HOST,
        &card.tag,
        &request_id,
        &card.digest,
        &DeviceDecisionAnswer::Dismiss,
        real_now_ms(),
    );
    let id = action_id_of(&msg);
    w.phone.conn.send(&msg).await;
    let story = w.phone.story(&id).await;
    assert_eq!(story.first(), Some(&received()));
    assert_eq!(story.last().map(|o| o.0), Some(ActState::Answered));
    assert_eq!(rx.await.unwrap(), DecisionOutcome::Dismissed);
}

#[tokio::test]
async fn the_resolved_decision_of_a_work_host_never_names_the_device_but_the_act_result_does() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let card = w.phone_card().await;
    let msg = w.decide_msg(&card.tag, &request_id, &card.digest, "c");

    // The act result names the device and the choice (the phone's own answer).
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "c")]);

    // The decision's end, as everybody who follows decisions is told it.
    let resolved = w
        .phone
        .conn
        .next_matching("the resolved decision", is_resolved)
        .await;
    let ServerMsg::DecisionResolved {
        request_id: rid,
        resolution,
        by_device,
        host,
        choice_id,
        ..
    } = resolved
    else {
        unreachable!()
    };
    assert_eq!(rid, request_id);
    assert_eq!(resolution, DecisionResolution::Answered);
    assert_eq!(host.as_deref(), Some(HOST));
    assert_eq!(by_device, None, "a work host never names the device");
    assert_eq!(choice_id, None, "nor the choice");
    let wire = w.phone.conn.raw.join("\n");
    assert!(
        !wire.contains("by_device"),
        "no by_device anywhere on the phone's wire"
    );
}

// ── D4-2: nothing else is done for a work host ─────────────────────────────

#[tokio::test]
async fn a_send_stop_answer_and_approve_for_a_real_work_host_are_still_refused_egress_metadata() {
    let mut w = WorkWorld::new().await;
    let now = w.sat_now();
    let signer = w.signer();
    let msgs = [
        ("send", signer.send(HOST, TAG, "hello", now)),
        ("stop", signer.stop(HOST, TAG, None, now)),
        (
            "answer",
            signer.answer(HOST, TAG, Some("toolu_1"), "turn-1", 0, 1, "SQLite", now),
        ),
        ("approve", signer.approve(HOST, TAG, now)),
    ];
    for (what, msg) in msgs {
        assert_eq!(
            w.run(&msg).await,
            vec![refused(ActRefusal::EgressMetadata)],
            "{what}"
        );
    }
    // The satellite heard of none of them: nothing was received or recorded.
    assert!(received_lines(&sat_log(&w.sat)).is_empty());
    assert!(entries_of(&sat_log(&w.sat)).is_empty());
}

impl WorkWorld {
    fn sat_now(&self) -> u64 {
        real_now_ms()
    }
}

// ── the gate: the same one a personal host is held to ──────────────────────

#[tokio::test]
async fn with_the_switch_off_no_card_is_sent_and_a_forced_answer_is_decisions_off() {
    let mut w = WorkWorld::new().await;
    w.sat.server.device_decisions().configure(false, None);
    let (request_id, _rx) = w.raise(three());

    let shell = w.phone_shell().await;
    assert!(!shell.you_may_answer && !shell.devices_may_answer);
    assert!(shell.prompt.is_empty());
    w.assert_no_card_for_phone("the switch is off").await;

    // A phone that signs the shell's tag and the text it was never sent.
    let digest = w.digest_of(&request_id);
    let msg = w.decide_msg(&shell.tag, &request_id, &digest, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::DecisionsOff)]);
    assert!(w.is_open(TAG, &request_id), "the decision stays open");
    assert_no_text_in_logs();
}

#[tokio::test]
async fn turning_the_switch_off_while_a_decision_is_open_takes_back_its_card_and_its_answer() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let card = w.phone_card().await;
    w.wait_held(1, "the card to be held").await;

    let reply = w.app.set_decisions(false).await;
    assert!(matches!(
        reply,
        ServerMsg::DeviceDecisionsState {
            enabled: Some(false),
            ..
        }
    ));
    w.wait_held(0, "the card to go when the host stamps it again")
        .await;

    let msg = w.decide_msg(&card.tag, &request_id, &card.digest, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::DecisionsOff)]);
    assert!(w.is_open(TAG, &request_id));
}

#[tokio::test]
async fn a_sensitive_focus_sends_no_card_and_an_answer_is_focus_closed() {
    let mut w = WorkWorld::new().await;
    let tag = w.learn_tag().await;
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag(TAG);

    let (request_id, _rx) = w.raise(three());

    w.assert_no_card_for_phone("a sensitive focus").await;
    let digest = w.digest_of(&request_id);
    let msg = w.decide_msg(&tag, &request_id, &digest, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.is_open(TAG, &request_id));
    assert_no_text_in_logs();
}

#[tokio::test]
async fn a_protected_repository_sends_no_card_and_an_answer_is_focus_closed() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise_on("cody-2", three(), DecisionMeta::default());

    // The shell is published (no text, no fact in its favour) and no card is.
    let shell = w.phone_shell().await;
    assert!(!shell.you_may_answer && !shell.devices_may_answer);
    w.assert_no_card_for_phone("a protected repository").await;

    let digest = w.digest_of(&request_id);
    let msg = w.decide_msg(&shell.tag, &request_id, &digest, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.is_open("cody-2", &request_id));
    assert_no_text_in_logs();
}

#[tokio::test]
async fn a_signed_tag_that_is_not_a_live_focus_of_the_work_host_is_focus_closed() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let card = w.phone_card().await;

    // The real tag is not what a work host's device signs; nor is a made-up one.
    for tag in [TAG, "f-00000000"] {
        let msg = w.decide_msg(tag, &request_id, &card.digest, "a");
        assert_eq!(
            w.run(&msg).await,
            vec![refused(ActRefusal::FocusClosed)],
            "{tag}"
        );
        assert!(w.is_open(TAG, &request_id), "{tag}");
    }
    // The tag the card carried still works.
    let msg = w.decide_msg(&card.tag, &request_id, &card.digest, "a");
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "a")]);
}

#[tokio::test]
async fn a_decision_that_stays_on_the_mac_sends_no_card_and_is_not_answerable() {
    let mut w = WorkWorld::new().await;
    let five: Vec<DecisionChoice> = (0..5).map(|i| choice(&format!("o{i}"), "Option")).collect();
    let (request_id, _rx) = w.raise(five.clone());

    let shell = w.phone_shell().await;
    assert_eq!(shell.stays_on_host, Some(DecisionStay::TooManyChoices));
    assert!(!shell.you_may_answer && !shell.devices_may_answer);
    w.assert_no_card_for_phone("five choices").await;

    let digest = digest_with_deadline(&request_id, None, PROMPT, DETAIL, &five);
    let msg = w.decide_msg(&shell.tag, &request_id, &digest, "o0");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::NotAnswerable)]
    );
    assert!(w.is_open(TAG, &request_id));
}

// ── the card's life at the primary ──────────────────────────────────────────

#[tokio::test]
async fn a_card_is_gone_when_the_mac_answers_and_is_not_replayed_to_a_phone_that_connects_later() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let _ = w.phone_card().await;
    w.wait_held(1, "the card to be held").await;

    w.mac_answers(&request_id, "a");
    w.wait_held(0, "the card to go when the decision resolves")
        .await;

    let mut later = w.phone.second_connection(&w.primary).await;
    assert_eq!(cards_on(&mut later.conn).await, 0);
    assert_no_text("the reconnecting phone", &later.conn);
}

#[tokio::test]
async fn a_phone_that_reconnects_while_the_decision_is_open_is_written_the_card_again() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let first = w.phone_card().await;

    let mut later = w.phone.second_connection(&w.primary).await;
    let card = card_of(
        &later
            .conn
            .next_matching("the card on the new connection", is_card)
            .await,
    );
    assert_eq!(card.request_id, request_id);
    assert_eq!(card.tag, first.tag);
    assert_eq!(card.prompt, PROMPT);
    // Its shell says it may answer, as it does the first connection's.
    let shell = shell_of(
        &later
            .conn
            .next_matching("the shell on the new connection", is_request)
            .await,
    );
    assert!(shell.you_may_answer);
    // And the first connection was not sent it twice.
    assert_eq!(cards_on(&mut w.phone.conn).await, 0);
}

#[tokio::test]
async fn a_card_is_gone_at_its_deadline() {
    let mut w = WorkWorld::new().await;
    let soon = DecisionMeta {
        deadline: Some(chrono::Utc::now() + chrono::Duration::milliseconds(1_500)),
        ..DecisionMeta::default()
    };
    let (_request_id, _rx) = w.raise_on(TAG, three(), soon);
    let card = w.phone_card().await;
    assert_eq!(w.cards_held(), 1);

    w.wait_held(0, "the card to go at its deadline").await;

    let mut later = w.phone.second_connection(&w.primary).await;
    assert_eq!(cards_on(&mut later.conn).await, 0);
    let _ = card;
}

// ── who is sent what ────────────────────────────────────────────────────────

#[tokio::test]
async fn no_other_connection_is_sent_a_card_and_only_the_phone_that_was_written_it_may_answer() {
    let mut w = WorkWorld::new().await;
    // Everyone who could be listening, before the decision is raised.
    let mut feed = w.primary.server.tx.subscribe(); // the push engine's feed
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![Topic::Decision], false).await;
    let mut app = w.primary.unix(vec![Topic::Decision], true).await;
    let mut local = w.primary.unix(vec![Topic::Decision], false).await;
    // A phone on Act that this host does not accept; one that holds no Act.
    let mut unaccepted = Phone::new(&w.primary, "Unaccepted iPhone").await;
    let other_key = DeviceKey::new();
    grant_act(&mut w.admin, &mut unaccepted, &other_key).await;
    let mut no_act = Phone::new(&w.primary, "Plain iPhone").await;

    let (_request_id, _rx) = w.raise(three());
    let card = w.phone_card().await;
    let accepted_shell = w.phone_shell().await;
    assert!(accepted_shell.you_may_answer);

    // Each of the others reads what it was sent, up to now: never a card, never
    // the text, and never the right to answer.
    for (what, conn) in [
        ("the TCP peer", &mut tcp),
        ("the operator app", &mut app),
        ("a local process", &mut local),
        ("the phone this host does not accept", &mut unaccepted.conn),
        ("the phone that holds no Act", &mut no_act.conn),
    ] {
        assert_eq!(cards_on(conn).await, 0, "{what}");
        assert_no_text(what, conn);
        for m in conn.inbox.iter().filter(|m| is_request(m)) {
            let shell = shell_of(m);
            assert!(!shell.you_may_answer, "{what} was told it may answer");
            assert!(!shell.devices_may_answer, "{what} was sent the host's fact");
            assert!(shell.prompt.is_empty(), "{what}");
        }
    }
    // The shell reached the phones that follow decisions, so the above is not
    // vacuous for them.
    for (what, conn) in [
        ("the phone this host does not accept", &mut unaccepted.conn),
        ("the phone that holds no Act", &mut no_act.conn),
    ] {
        assert!(
            conn.inbox.iter().any(is_request),
            "{what} was never sent the decision's shell"
        );
    }

    // The push engine's feed (the broadcast channel) carried the shell and no card.
    let mut seen = 0;
    while let Ok(m) = feed.try_recv() {
        seen += 1;
        assert!(!is_card(&m), "a card on the broadcast channel");
        let wire = serde_json::to_string(&m).unwrap();
        for text in TEXTS {
            assert!(!wire.contains(text), "card text on the broadcast: {wire}");
        }
    }
    assert!(seen > 0, "the feed saw the decision's shell");
    assert_no_text_in_logs();
    let _ = card;
}

// ── a decision no one has a card for ────────────────────────────────────────

#[tokio::test]
async fn a_phone_that_connects_after_the_decision_resolved_is_offered_nothing() {
    // The phone is accepted by the host and holds Act, but it connects after the
    // decision has resolved: nothing to answer, nothing to see.
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let _ = w.phone_card().await;
    w.mac_answers(&request_id, "a");
    w.wait_held(0, "the card to go").await;
    let mut later = w.phone.second_connection(&w.primary).await;
    later.conn.sync().await;
    assert!(
        !later
            .conn
            .inbox
            .iter()
            .filter(|m| is_request(m))
            .any(|m| shell_of(m).you_may_answer),
        "nothing is answerable"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// the races (lock order), on a multi-thread runtime
// ═════════════════════════════════════════════════════════════════════════════

/// What a decide may end as while the switch and the focus registry are changing
/// under it: answered, or refused because the gate had closed, with the request
/// still open.
fn is_race_outcome(story: &[Outcome]) -> bool {
    let last = story.last().unwrap();
    matches!(
        last,
        (ActState::Answered, ..)
            | (ActState::Refused, Some(ActRefusal::DecisionsOff), ..)
            | (ActState::Refused, Some(ActRefusal::FocusClosed), ..)
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_decide_racing_a_switch_off_and_a_registry_update_never_deadlocks() {
    let mut w = WorkWorld::new().await;
    let tag = w.learn_tag().await;
    let switch = Arc::clone(w.sat.server.device_decisions());
    let sessions = Arc::clone(&w.sat.session_mgr);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // The switch is turned off and on again, and the daemon's idea of which
    // focuses exist and where they live is replaced, again and again.
    let flipper = {
        let (switch, stop) = (Arc::clone(&switch), Arc::clone(&stop));
        std::thread::spawn(move || {
            let mut on = true;
            while !stop.load(Ordering::SeqCst) {
                on = !on;
                switch.configure(on, None);
                std::thread::sleep(Duration::from_millis(1));
            }
            switch.configure(true, None);
        })
    };
    let registrar = {
        let (sessions, stop) = (Arc::clone(&sessions), Arc::clone(&stop));
        std::thread::spawn(move || {
            let mut with = true;
            while !stop.load(Ordering::SeqCst) {
                with = !with;
                let focuses = if with {
                    vec![focus_json(TAG, "/code/blog")]
                } else {
                    vec![]
                };
                sessions.lock().unwrap().set_focus_registry(focuses);
                std::thread::sleep(Duration::from_millis(1));
            }
            sessions
                .lock()
                .unwrap()
                .set_focus_registry(vec![focus_json(TAG, "/code/blog")]);
        })
    };

    let rounds = async {
        let (mut answered, mut refused_open) = (0, 0);
        for round in 0..40 {
            let (request_id, rx) = w.raise(three());
            let digest = w.digest_of(&request_id);
            let msg = w.decide_msg(&tag, &request_id, &digest, "b");
            let story = w.run(&msg).await;
            assert!(is_race_outcome(&story), "round {round}: {story:?}");
            match story.last().unwrap().0 {
                ActState::Answered => {
                    answered += 1;
                    assert_eq!(rx.await.unwrap(), DecisionOutcome::Answered("b".into()));
                }
                _ => {
                    refused_open += 1;
                    assert!(
                        w.is_open(TAG, &request_id),
                        "round {round}: a refused answer left the decision open"
                    );
                    w.sat.decisions.lock().unwrap().cancel_tag(TAG);
                }
            }
        }
        (answered, refused_open)
    };
    let outcome = tokio::time::timeout(Duration::from_secs(120), rounds).await;
    stop.store(true, Ordering::SeqCst);
    // The outcome first: a deadlock fails here, where a join would hang on it.
    let (answered, refused_open) =
        outcome.expect("a decide racing a switch-off and a registry update deadlocked");
    flipper.join().unwrap();
    registrar.join().unwrap();
    assert_eq!(answered + refused_open, 40);

    // Once the switch is off and stays off, an answer never applies.
    w.sat.server.device_decisions().configure(false, None);
    let (request_id, _rx) = w.raise(three());
    let digest = w.digest_of(&request_id);
    let msg = w.decide_msg(&tag, &request_id, &digest, "b");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::DecisionsOff)]);
    assert!(w.is_open(TAG, &request_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn new_decisions_the_switch_and_an_answer_at_once_never_deadlock_the_satellite() {
    // Decisions raised and resolved from several threads while the switch moves
    // and a phone answers: the satellite's locks (the decision registry, the
    // uplink's state, the session manager) are taken in an order that cannot
    // deadlock.
    let mut w = WorkWorld::new().await;
    let tag = w.learn_tag().await;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let decisions = Arc::clone(&w.sat.decisions);
    let tx = w.sat.server.tx.clone();
    let switch = Arc::clone(w.sat.server.device_decisions());

    let raiser = {
        let (decisions, tx, stop) = (Arc::clone(&decisions), tx.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let shown = {
                    let mut r = decisions.lock().unwrap();
                    r.configure_broadcast(tx.clone());
                    let (_id, _rx, shown) = r.submit_with(
                        "cody-2".into(),
                        PROMPT.into(),
                        Some(DETAIL.into()),
                        three(),
                        None,
                        DecisionMeta::default(),
                    );
                    shown
                };
                if let Some(shown) = shown {
                    let _ = tx.send(shown);
                }
                decisions.lock().unwrap().cancel_tag("cody-2");
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };
    let flipper = {
        let (switch, stop) = (Arc::clone(&switch), Arc::clone(&stop));
        std::thread::spawn(move || {
            let mut on = false;
            while !stop.load(Ordering::SeqCst) {
                switch.configure(on, None);
                on = !on;
                std::thread::sleep(Duration::from_millis(1));
            }
            switch.configure(true, None);
        })
    };

    let rounds = async {
        for round in 0..25 {
            let (request_id, _rx) = w.raise(three());
            let digest = w.digest_of(&request_id);
            let msg = w.decide_msg(&tag, &request_id, &digest, "a");
            let story = w.run(&msg).await;
            assert!(is_race_outcome(&story), "round {round}: {story:?}");
            w.sat.decisions.lock().unwrap().cancel_tag(TAG);
        }
    };
    let outcome = tokio::time::timeout(Duration::from_secs(120), rounds).await;
    stop.store(true, Ordering::SeqCst);
    // The outcome first: a deadlock fails here, where a join would hang on it.
    outcome.expect("decisions raised, the switch and an answer at once deadlocked");
    raiser.join().unwrap();
    flipper.join().unwrap();
}

// ── the card's life after the host's facts change (Perri round 1) ───────────

impl WorkWorld {
    /// A second phone on Act, accepted on the work host, with its own key.
    async fn accept_another_phone(&mut self, name: &str) -> Phone {
        let mut phone = Phone::new(&self.primary, name).await;
        let key = DeviceKey::new();
        grant_act(&mut self.admin, &mut phone, &key).await;
        self.app.accept_and_check(&phone.id, &key, true).await;
        let (hub, id) = (Arc::clone(&self.primary.hub), phone.id.clone());
        Rig::wait_until(
            "the second phone's acceptance to reach the primary",
            move || hub.host_accepts_decisions(HOST, &id),
        )
        .await;
        phone
    }

    /// Everything that could still hand the text out is looked at: a phone that
    /// reconnects, a phone accepted afterwards, and a late answer.
    async fn assert_card_is_nobodys_now(&mut self, request_id: &str, card: &Card, what: &str) {
        assert_eq!(self.cards_held(), 0, "{what}: held by the primary");
        let mut later = self.phone.second_connection(&self.primary).await;
        assert_eq!(cards_on(&mut later.conn).await, 0, "{what}: a reconnect");
        assert_no_text(what, &later.conn);
        let mut fresh = self.accept_another_phone(&format!("After {what}")).await;
        assert_eq!(cards_on(&mut fresh.conn).await, 0, "{what}: newly accepted");
        assert_no_text(what, &fresh.conn);
        assert_eq!(self.cards_held(), 0, "{what}: held after an acceptance");
        let msg = self.decide_msg(&card.tag, request_id, &card.digest, "a");
        assert_eq!(
            self.run(&msg).await,
            vec![refused(ActRefusal::FocusClosed)],
            "{what}: a late answer"
        );
        assert!(
            self.is_open(TAG, request_id),
            "{what}: the decision stays open"
        );
        assert_no_text_in_logs();
    }
}

#[tokio::test]
async fn a_card_is_taken_back_when_its_session_turns_sensitive_after_it_was_delivered() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let card = w.phone_card().await;
    w.wait_held(1, "the card to be held").await;

    // The Mac marks the session sensitive: its registry no longer lists it, and
    // its shell is never published again.
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag(TAG);
    w.publish_registry(&[("cody-2", "/code/admin-portal"), (TAG, "/code/blog")])
        .await;
    w.wait_held(0, "the card to go when the registry stops listing it")
        .await;

    w.assert_card_is_nobodys_now(&request_id, &card, "a sensitive mark")
        .await;
}

#[tokio::test]
async fn a_card_is_taken_back_when_its_repository_becomes_protected_after_it_was_delivered() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let card = w.phone_card().await;
    w.wait_held(1, "the card to be held").await;

    // The session's project is now a protected repository: the host judges its
    // open decision again and tells the primary the gate is closed.
    w.publish_registry(&[
        (TAG, "/code/admin-portal"),
        ("cody-2", "/code/admin-portal"),
    ])
    .await;
    w.wait_held(0, "the card to go when the host stamps it closed")
        .await;

    w.assert_card_is_nobodys_now(&request_id, &card, "a protected repository")
        .await;
}

#[tokio::test]
async fn no_text_crosses_to_the_primary_while_no_device_is_accepted_and_it_does_once_one_is() {
    let mut w = WorkWorld::new().await;
    // The only acceptance is withdrawn.
    w.app.accept_and_check(&w.phone.id, &w.key, false).await;
    let (hub, id) = (Arc::clone(&w.primary.hub), w.phone.id.clone());
    Rig::wait_until("the withdrawal to reach the primary", move || {
        !hub.host_accepts_decisions(HOST, &id)
    })
    .await;

    let (request_id, _rx) = w.raise(three());
    let shell = w.phone_shell().await;
    assert!(!shell.you_may_answer, "no card, no answer");
    assert_eq!(w.cards_held(), 0, "the text did not leave the work host");
    w.assert_no_card_for_phone("nobody accepted").await;

    // A device is accepted afterwards: the open decision becomes answerable.
    w.app.accept_and_check(&w.phone.id, &w.key, true).await;
    let card = w.phone_card().await;
    assert_eq!(card.request_id, request_id);
    w.wait_held(1, "the card to cross once a device is accepted")
        .await;
    let shell = w.phone_shell().await;
    assert!(shell.you_may_answer);
    let msg = w.decide_msg(&card.tag, &request_id, &card.digest, "b");
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "b")]);
}

#[tokio::test]
async fn withdrawing_the_last_acceptance_takes_the_held_cards_back() {
    let mut w = WorkWorld::new().await;
    let (request_id, _rx) = w.raise(three());
    let card = w.phone_card().await;
    w.wait_held(1, "the card to be held").await;

    w.app.accept_and_check(&w.phone.id, &w.key, false).await;
    w.wait_held(0, "the card to go with the last acceptance")
        .await;

    // Accepted again: the decision is still open, so the card is sent again.
    w.app.accept_and_check(&w.phone.id, &w.key, true).await;
    let again = w.phone_card().await;
    assert_eq!(again.request_id, request_id);
    assert_eq!(again.tag, card.tag);
    w.wait_held(1, "the card to be held again").await;
}

#[tokio::test]
async fn a_rebroadcast_of_an_unchanged_decision_does_not_write_the_phone_the_card_again() {
    let mut w = WorkWorld::new().await;
    let (_request_id, _rx) = w.raise(three());
    let _ = w.phone_card().await;
    w.wait_held(1, "the card to be held").await;

    // The Mac's switch is turned off and on again: the decision is restamped
    // twice and sent twice, its text the same.
    let _ = w.app.set_decisions(false).await;
    w.wait_held(0, "the card to go").await;
    let _ = w.app.set_decisions(true).await;
    let _ = w.phone_card().await;
    w.wait_held(1, "the card to come back").await;
    // A registry update restamps it again, unchanged: nothing is re-sent.
    w.publish_registry(&[(TAG, "/code/blog"), ("cody-2", "/code/admin-portal")])
        .await;
    assert_eq!(cards_on(&mut w.phone.conn).await, 0, "written once");
    assert_eq!(w.cards_held(), 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary's side, against a hand-written uplink
// ═════════════════════════════════════════════════════════════════════════════

/// A real primary, a hand-written uplink playing host `RAW`, and a phone on Act
/// that the host reports accepting.
struct RawWorld {
    primary: Rig,
    admin: Conn,
    phone: Phone,
    key: DeviceKey,
    sat: RawSat,
}

impl RawWorld {
    async fn new(egress: Egress) -> RawWorld {
        let primary = Rig::new().await;
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let mut sat = raw_sat(&primary, RAW, egress).await;
        let mut phone = Phone::new(&primary, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        sat.send(&UplinkFrame::Client {
            msg: ClientMsg::DeviceAcceptancesReport {
                accepted: vec![AcceptedDevice {
                    device_id: phone.id.clone(),
                    key_id: key.key_id(),
                }],
            },
        })
        .await;
        let (hub, id) = (Arc::clone(&primary.hub), phone.id.clone());
        Rig::wait_until("the host's acceptance to be applied", move || {
            hub.host_accepts_decisions(RAW, &id)
        })
        .await;
        let mut world = RawWorld {
            primary,
            admin,
            phone,
            key,
            sat,
        };
        world.list(&[RAW_TAG]).await;
        world
    }

    /// The host publishes its registry listing exactly `tags`, and the primary
    /// has taken it.
    async fn list(&mut self, tags: &[&str]) {
        let focuses = tags
            .iter()
            .map(|tag| {
                serde_json::from_value(serde_json::json!({
                    "tag": tag, "display_name": "cody", "agent_name": "cody", "is_built_in": false,
                }))
                .unwrap()
            })
            .collect();
        self.publish(ServerMsg::FocusRegistryUpdated {
            focuses,
            host: Some(RAW.into()),
        })
        .await;
        self.sat.settle().await;
    }

    fn card(&self, request_id: &str, deadline: Option<chrono::DateTime<chrono::Utc>>) -> ServerMsg {
        ServerMsg::DeviceDecisionCard {
            tag: RAW_TAG.into(),
            request_id: request_id.into(),
            prompt: PROMPT.into(),
            detail: Some(DETAIL.into()),
            choices: three(),
            host: Some(RAW.into()),
            deadline,
            agent_class: None,
            stays_on_host: None,
        }
    }

    /// The metadata shell, as a work host publishes it.
    fn shell(&self, request_id: &str, may_answer: bool) -> ServerMsg {
        ServerMsg::DecisionRequest {
            tag: RAW_TAG.into(),
            request_id: request_id.into(),
            prompt: String::new(),
            detail: None,
            choices: (0..3).map(|i| choice(&format!("c{i}"), "")).collect(),
            context_pane_id: None,
            host: Some(RAW.into()),
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer: may_answer,
            stays_on_host: None,
            you_may_answer: false,
        }
    }

    fn resolved(&self, request_id: &str) -> ServerMsg {
        ServerMsg::DecisionResolved {
            tag: RAW_TAG.into(),
            request_id: request_id.into(),
            resolution: DecisionResolution::Answered,
            choice_id: None,
            host: Some(RAW.into()),
            by_device: None,
        }
    }

    async fn send_card(&mut self, msg: ServerMsg) {
        self.sat.send(&UplinkFrame::ActReply { msg }).await;
    }

    async fn publish(&mut self, msg: ServerMsg) {
        self.sat.send(&UplinkFrame::Publish { msg }).await;
    }

    /// Everything published and sent so far has been processed by the primary.
    async fn settle(&mut self) {
        self.sat.settle().await;
        self.phone.conn.sync().await;
    }

    fn held(&self) -> usize {
        self.primary.hub.work_cards_held()
    }

    async fn wait_held(&self, n: usize, what: &str) {
        let hub = Arc::clone(&self.primary.hub);
        Rig::wait_until(what, move || hub.work_cards_held() == n).await;
    }
}

#[tokio::test]
async fn the_primary_writes_a_work_hosts_card_to_the_accepted_phone_before_its_shell_says_you_may_answer(
) {
    let mut r = RawWorld::new(Egress::Work).await;
    r.send_card(r.card(RAW_REQUEST, None)).await;
    r.publish(r.shell(RAW_REQUEST, true)).await;

    let card = card_of(&r.phone.conn.next_matching("the card", is_card).await);
    let shell = shell_of(&r.phone.conn.next_matching("the shell", is_request).await);
    assert_eq!(card.request_id, RAW_REQUEST);
    assert_eq!(card.tag, RAW_TAG);
    assert!(shell.you_may_answer);
    assert!(!shell.devices_may_answer);
    assert_eq!(r.held(), 1);
}

#[tokio::test]
async fn a_shell_with_no_card_before_it_is_not_answerable_whatever_the_host_says() {
    // The mixed-version case: a work daemon that stamps the fact but sends no
    // card (or an older one that stamps nothing): the phone is never offered it.
    for (older, may_answer) in [("an older daemon", false), ("a card that never came", true)] {
        let mut r = RawWorld::new(Egress::Work).await;
        r.publish(r.shell(RAW_REQUEST, may_answer)).await;
        let shell = shell_of(&r.phone.conn.next_matching("the shell", is_request).await);
        assert!(!shell.you_may_answer, "{older}");
        assert_eq!(cards_on(&mut r.phone.conn).await, 0, "{older}");
        assert_eq!(r.held(), 0, "{older}");
        assert_eq!(r.primary.hub.card_drops(), 0, "{older}");

        // A decide the phone forces is forwarded as it always was (the host
        // takes or drops it) and is not answered by the primary.
        let digest = "d".repeat(43);
        let msg = Signer::new(&r.key, &r.phone.id).decide(
            RAW,
            RAW_TAG,
            RAW_REQUEST,
            &digest,
            &pick("a"),
            real_now_ms(),
        );
        let id = action_id_of(&msg);
        r.phone.conn.send(&msg).await;
        r.sat
            .next("the decide the older daemon is sent", |f| {
                f["uplink"] == "act" && f["msg"]["type"] == "device_act_decide"
            })
            .await;
        let told = tokio::time::timeout(Duration::from_millis(1_500), r.phone.story(&id)).await;
        assert!(
            told.is_err(),
            "{older}: the phone is told nothing final (it is timed out, not answered): {told:?}"
        );
    }
}

#[tokio::test]
async fn a_card_goes_when_the_host_reports_the_decision_resolved() {
    let mut r = RawWorld::new(Egress::Work).await;
    r.send_card(r.card(RAW_REQUEST, None)).await;
    r.publish(r.shell(RAW_REQUEST, true)).await;
    let _ = r.phone.conn.next_matching("the card", is_card).await;
    assert_eq!(r.held(), 1);

    r.publish(r.resolved(RAW_REQUEST)).await;
    r.wait_held(0, "the card to go with the decision").await;

    let mut later = r.phone.second_connection(&r.primary).await;
    assert_eq!(cards_on(&mut later.conn).await, 0, "not replayed");
}

#[tokio::test]
async fn a_card_goes_when_the_host_stamps_the_request_again_with_devices_may_answer_false() {
    let mut r = RawWorld::new(Egress::Work).await;
    r.send_card(r.card(RAW_REQUEST, None)).await;
    r.publish(r.shell(RAW_REQUEST, true)).await;
    let _ = r.phone.conn.next_matching("the card", is_card).await;
    assert_eq!(r.held(), 1);

    // The switch went off on the host: the same request, stamped again.
    r.publish(r.shell(RAW_REQUEST, false)).await;
    r.wait_held(0, "the card to go when the gate closes").await;
    let mut later = r.phone.second_connection(&r.primary).await;
    assert_eq!(cards_on(&mut later.conn).await, 0);
}

#[tokio::test]
async fn a_card_goes_when_the_hosts_uplink_ends() {
    let mut r = RawWorld::new(Egress::Work).await;
    r.send_card(r.card(RAW_REQUEST, None)).await;
    r.publish(r.shell(RAW_REQUEST, true)).await;
    let _ = r.phone.conn.next_matching("the card", is_card).await;
    assert_eq!(r.held(), 1);

    let RawWorld {
        primary,
        phone,
        sat,
        ..
    } = r;
    drop(sat);
    let hub = Arc::clone(&primary.hub);
    Rig::wait_until("the card to go with the uplink", move || {
        hub.work_cards_held() == 0
    })
    .await;
    let mut later = phone.second_connection(&primary).await;
    assert_eq!(cards_on(&mut later.conn).await, 0);
}

#[tokio::test]
async fn a_card_that_is_not_from_a_work_host_naming_itself_is_dropped_and_counted() {
    // A personal host's decisions travel whole: it has no card to send.
    {
        // (Dropped before the next world starts: each holds the process-wide
        // environment lock for reading, and a writer queued behind one would
        // block a second reader.)
        let mut personal = RawWorld::new(Egress::Personal).await;
        personal.send_card(personal.card(RAW_REQUEST, None)).await;
        personal.settle().await;
        assert_eq!(personal.held(), 0);
        assert_eq!(personal.primary.hub.card_drops(), 1);
        assert_eq!(cards_on(&mut personal.phone.conn).await, 0);
    }

    // A work host's card that names another host, a real tag, or ends already.
    let mut r = RawWorld::new(Egress::Work).await;
    let named_other = {
        let mut c = r.card(RAW_REQUEST, None);
        if let ServerMsg::DeviceDecisionCard { host, .. } = &mut c {
            *host = Some("kobe".into());
        }
        c
    };
    let real_tag = {
        let mut c = r.card(RAW_REQUEST, None);
        if let ServerMsg::DeviceDecisionCard { tag, .. } = &mut c {
            *tag = TAG.into();
        }
        c
    };
    let ended = r.card(
        RAW_REQUEST,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    let stays_home = {
        let mut c = r.card(RAW_REQUEST, None);
        if let ServerMsg::DeviceDecisionCard { choices, .. } = &mut c {
            *choices = (0..5).map(|i| choice(&format!("o{i}"), "Option")).collect();
        }
        c
    };
    for card in [named_other, real_tag, ended, stays_home] {
        r.send_card(card).await;
    }
    r.settle().await;
    assert_eq!(r.held(), 0);
    assert_eq!(r.primary.hub.card_drops(), 4);
    assert_eq!(cards_on(&mut r.phone.conn).await, 0);
    assert_no_text("the phone", &r.phone.conn);
}

#[tokio::test]
async fn a_work_host_cannot_publish_a_card_to_everyone() {
    let mut r = RawWorld::new(Egress::Work).await;
    let mut feed = r.primary.server.tx.subscribe();
    let mut tcp = r.primary.tcp_raw().await;
    tcp.handshake(&[], vec![Topic::Decision], false).await;

    r.publish(r.card(RAW_REQUEST, None)).await;
    r.settle().await;

    assert_eq!(r.held(), 0, "a published card is not a held one");
    assert_eq!(cards_on(&mut r.phone.conn).await, 0);
    assert_eq!(cards_on(&mut tcp).await, 0);
    assert_no_text("the phone", &r.phone.conn);
    assert_no_text("the TCP peer", &tcp);
    while let Ok(m) = feed.try_recv() {
        assert!(
            !is_card(&m),
            "a published card reached the broadcast channel"
        );
    }
}

// ── D4-2 at the primary: only a decide is forwarded to a work host ─────────

#[tokio::test]
async fn the_primary_forwards_a_decide_to_a_work_host_and_no_other_kind() {
    let mut r = RawWorld::new(Egress::Work).await;
    let now = real_now_ms();
    let signer = Signer::new(&r.key, &r.phone.id);
    let others = [
        ("send", signer.send(RAW, RAW_TAG, "hello", now)),
        ("stop", signer.stop(RAW, RAW_TAG, None, now)),
        (
            "answer",
            signer.answer(RAW, RAW_TAG, Some("toolu_1"), "turn-1", 0, 1, "SQLite", now),
        ),
        ("approve", signer.approve(RAW, RAW_TAG, now)),
    ];
    for (what, msg) in others {
        let id = action_id_of(&msg);
        r.phone.conn.send(&msg).await;
        assert_eq!(
            r.phone.story(&id).await,
            vec![refused(ActRefusal::EgressMetadata)],
            "{what}"
        );
    }
    // A status read is told the host is metadata-only.
    r.phone
        .conn
        .send(&ClientMsg::DeviceActStatus {
            host: RAW.into(),
            action_ids: vec![fresh_action_id()],
        })
        .await;
    r.phone
        .conn
        .next_matching("the status refusal", |m| {
            matches!(
                m,
                ServerMsg::HostUnavailable {
                    reason: HostUnavailableReason::EgressMetadata,
                    ..
                }
            )
        })
        .await;
    r.sat.settle().await;
    assert!(
        !r.sat.was_sent_an_act(),
        "the work host was sent an action it is never sent"
    );

    // A decide is forwarded, and its result reaches the phone, redacted again.
    let msg = Signer::new(&r.key, &r.phone.id).decide(
        RAW,
        RAW_TAG,
        RAW_REQUEST,
        &"d".repeat(43),
        &pick("b"),
        real_now_ms(),
    );
    let id = action_id_of(&msg);
    r.phone.conn.send(&msg).await;
    let frame = r
        .sat
        .next("the decide", |f| {
            f["uplink"] == "act" && f["msg"]["type"] == "device_act_decide"
        })
        .await;
    assert_eq!(frame["device_id"], r.phone.id.as_str());
    assert_eq!(frame["msg"]["proof"]["action_id"], id.as_str());
    let secret = "ghp_Zk3Qx8Lm2Vb7Nc4Rd9Tw6Yh1Jp5Ua0Es8Xf";
    r.sat
        .send(&UplinkFrame::ActReply {
            msg: ServerMsg::DeviceActResult {
                action_id: id.clone(),
                host: RAW.into(),
                state: ActState::Answered,
                reason: None,
                at_ms: real_now_ms(),
                server_time_ms: real_now_ms(),
                by: Some(format!("{PHONE} {secret}")),
                choice: Some("b".into()),
                revision: None,
                run_id: None,
                tag: None,
            },
        })
        .await;
    let told = r.phone.story(&id).await;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].0, ActState::Answered);
    let by = told[0].2.clone().unwrap();
    assert!(by.starts_with(PHONE) && !by.contains(secret), "{by}");
    assert_eq!(told[0].3.as_deref(), Some("b"));
}

#[tokio::test]
async fn a_work_hosts_word_on_anything_but_a_decide_it_was_sent_reaches_nobody() {
    let mut r = RawWorld::new(Egress::Work).await;
    // An id nobody sent it, as a result, and a status-shaped reply: dropped.
    for state in [ActState::Answered, ActState::Delivered, ActState::Unknown] {
        r.sat
            .send(&UplinkFrame::ActReply {
                msg: ServerMsg::DeviceActResult {
                    action_id: fresh_action_id(),
                    host: RAW.into(),
                    state,
                    reason: None,
                    at_ms: 1,
                    server_time_ms: 1,
                    by: Some("anyone".into()),
                    choice: Some("a".into()),
                    revision: None,
                    run_id: None,
                    tag: None,
                },
            })
            .await;
    }
    r.settle().await;
    assert!(
        r.phone
            .conn
            .inbox
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceActResult { .. })),
        "a work host's unsolicited result reached the phone"
    );

    // Perri's auto-mode off is the other thing a work host is asked: its word on
    // one it was sent, and only on that, reaches the phone that asked.
    let secret = "ghp_Zk3Qx8Lm2Vb7Nc4Rd9Tw6Yh1Jp5Ua0Es8Xf";
    let mut other = Phone::new(&r.primary, "Another iPhone").await;
    let mut elsewhere = raw_sat(&r.primary, "osaka-work", Egress::Work).await;
    let result = |action_id: &str, host: &str, state: ActState| ServerMsg::DeviceActResult {
        action_id: action_id.into(),
        host: host.into(),
        state,
        reason: None,
        at_ms: 1,
        server_time_ms: 1,
        by: Some(format!("{PHONE} {secret}")),
        choice: Some(format!("off {secret}")),
        revision: Some(9),
        run_id: Some("A".repeat(22)),
        tag: None,
    };
    let reply = |msg: ServerMsg| UplinkFrame::ActReply { msg };
    let results = |c: &Conn| {
        c.raw
            .iter()
            .filter(|f| f.contains("\"device_act_result\""))
            .count()
    };

    // Before it is asked: nothing it says of an off id counts.
    let id = fresh_action_id();
    r.sat
        .send(&reply(result(&id, RAW, ActState::Answered)))
        .await;
    r.settle().await;
    assert_eq!(results(&r.phone.conn), 0, "an answer to an off nobody sent");

    r.phone
        .conn
        .send(&ClientMsg::DevicePerriAutoOff {
            host: RAW.into(),
            action_id: id.clone(),
            device_name: None,
        })
        .await;
    let frame = r
        .sat
        .next("the off", |f| {
            f["uplink"] == "act" && f["msg"]["type"] == "device_perri_auto_off"
        })
        .await;
    assert_eq!(frame["device_id"], r.phone.id.as_str());
    assert_eq!(frame["msg"]["action_id"], id.as_str());
    assert_eq!(frame["msg"]["device_name"], PHONE);

    // While it is outstanding: not another work host's word on it, not this
    // host's in another's name, not a shrug, not another id, and no other frame
    // in its place.
    elsewhere
        .send(&reply(result(&id, "osaka-work", ActState::Answered)))
        .await;
    elsewhere
        .send(&reply(result(&id, RAW, ActState::Answered)))
        .await;
    elsewhere.settle().await;
    for msg in [
        result(&id, "osaka-work", ActState::Answered),
        result(&id, RAW, ActState::Unknown),
        result(&fresh_action_id(), RAW, ActState::Answered),
        ServerMsg::Error {
            message: format!("{id} {secret}"),
        },
        r.resolved(&id),
    ] {
        r.sat.send(&reply(msg)).await;
    }
    r.settle().await;
    assert_eq!(results(&r.phone.conn), 0, "somebody else's word on the off");

    // The host it was sent to answers it: the asking phone is told, once, with
    // who and what redacted again and nothing else of the host's.
    r.sat
        .send(&reply(result(&id, RAW, ActState::Answered)))
        .await;
    let told = r.phone.story(&id).await;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].0, ActState::Answered);
    let by = told[0].2.clone().unwrap();
    assert!(by.starts_with(PHONE), "{by}");
    assert!(told[0].3.as_deref().is_some_and(|c| c.starts_with("off")));
    let line = r
        .phone
        .conn
        .raw
        .iter()
        .find(|f| f.contains("\"device_act_result\""))
        .unwrap()
        .clone();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert!(
        v.get("run_id").is_none() && v.get("revision").is_none(),
        "{line}"
    );

    // And nobody else hears of any of it.
    r.settle().await;
    other.conn.sync().await;
    assert_eq!(results(&other.conn), 0, "the result reached another phone");
    for f in r.phone.conn.raw.iter().chain(&other.conn.raw) {
        assert!(!f.contains(secret), "{f}");
    }
}
