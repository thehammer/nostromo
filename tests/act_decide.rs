//! The device **Act tier, decisions**: an accepted Act phone answers an open
//! `nostromo.ask_decision` on a personal satellite with a signed choice or
//! Dismiss (`docs/device-decisions.md`).
//!
//! The rig is `tests/support/act_world.rs` (a real primary, a paired phone on Act
//! accepted on a real personal satellite). The decision is raised on the
//! satellite's own registry, as the MCP tool does. The device's side is written
//! out here independently of the daemon: the card digest is recomputed from the
//! card as the phone drew it, and the signed body is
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

use nostromo::ipc::decisions::DecisionOutcome;
use nostromo::ipc::protocol::{DecisionChoice, DeviceDecisionAnswer};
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

/// The card digest as a phone computes it from what it drew (no deadline).
fn digest_of(request_id: &str, prompt: &str, detail: &str, choices: &[DecisionChoice]) -> String {
    digest_with_deadline(request_id, None, prompt, detail, choices)
}

/// The same, over the deadline in milliseconds since the epoch.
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

struct Raised {
    request_id: String,
    digest: String,
    rx: oneshot::Receiver<DecisionOutcome>,
}

impl World {
    fn enable_decisions(&self) {
        self.sat.server.device_decisions().configure(true, None);
    }

    fn raise(&self, choices: Vec<DecisionChoice>) -> Raised {
        let (request_id, rx, _) = self.sat.decisions.lock().unwrap().submit(
            TAG.into(),
            PROMPT.into(),
            Some(DETAIL.into()),
            choices.clone(),
            None,
        );
        let digest = digest_of(&request_id, PROMPT, DETAIL, &choices);
        Raised {
            request_id,
            digest,
            rx,
        }
    }

    /// Raised as the MCP tool raises it: a deadline taken from the clock, with
    /// nanoseconds. The phone's digest is made from the deadline string on the
    /// wire, parsed to milliseconds as a phone does.
    fn raise_with_clock_deadline(&self, choices: Vec<DecisionChoice>) -> Raised {
        let deadline = chrono::DateTime::from_timestamp(4_102_444_800, 841_941_001).unwrap();
        let (request_id, rx, shown) = self.sat.decisions.lock().unwrap().submit_with(
            TAG.into(),
            PROMPT.into(),
            Some(DETAIL.into()),
            choices.clone(),
            None,
            nostromo::ipc::decisions::DecisionMeta {
                deadline: Some(deadline),
                ..Default::default()
            },
        );
        let wire = serde_json::to_value(shown.expect("shown at once")).unwrap();
        let text = wire["deadline"].as_str().expect("a deadline").to_string();
        assert!(text.ends_with(".841Z"), "exactly .mmmZ on the wire: {text}");
        let ms = chrono::DateTime::parse_from_rfc3339(&text)
            .unwrap()
            .timestamp_millis();
        let digest = digest_with_deadline(&request_id, Some(ms), PROMPT, DETAIL, &choices);
        Raised {
            request_id,
            digest,
            rx,
        }
    }

    fn pick(&self, r: &Raised, id: &str) -> ClientMsg {
        self.signer().decide(
            HOST,
            TAG,
            &r.request_id,
            &r.digest,
            &DeviceDecisionAnswer::Choice {
                choice_id: id.into(),
            },
            self.now_ms(),
        )
    }

    fn still_open(&self, r: &Raised) -> bool {
        self.sat
            .decisions
            .lock()
            .unwrap()
            .active_request_id(TAG)
            .as_deref()
            == Some(r.request_id.as_str())
    }

    fn activity_text(&self) -> String {
        std::fs::read_to_string(sat_log(&self.sat)).unwrap_or_default()
    }
}

#[tokio::test]
async fn a_signed_choice_resolves_the_decision_and_the_agent_gets_that_choice() {
    let mut w = World::new().await;
    w.enable_decisions();
    let r = w.raise(three());
    let msg = w.pick(&r, "b");
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "b")]);
    assert_eq!(r.rx.await.unwrap(), DecisionOutcome::Answered("b".into()));
    let log = w.activity_text();
    assert!(log.contains("answered_decision"), "{log}");
    for secret in [PROMPT, DETAIL, LABEL_A, LABEL_B, LABEL_C] {
        assert!(
            !log.contains(secret),
            "the activity line leaked text: {log}"
        );
    }
}

#[tokio::test]
async fn a_decision_with_a_clock_deadline_is_answerable_with_the_digest_from_the_wire() {
    let mut w = World::new().await;
    w.enable_decisions();
    let r = w.raise_with_clock_deadline(three());
    let msg = w.pick(&r, "b");
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "b")]);
    assert_eq!(r.rx.await.unwrap(), DecisionOutcome::Answered("b".into()));
}

#[tokio::test]
async fn a_signed_dismiss_returns_dismissed_to_the_agent() {
    let mut w = World::new().await;
    w.enable_decisions();
    let r = w.raise(three());
    let msg = w.signer().decide(
        HOST,
        TAG,
        &r.request_id,
        &r.digest,
        &DeviceDecisionAnswer::Dismiss,
        w.now_ms(),
    );
    assert_eq!(
        w.run(&msg).await,
        vec![
            received(),
            (ActState::Answered, None, Some(PHONE.to_string()), None)
        ]
    );
    assert_eq!(r.rx.await.unwrap(), DecisionOutcome::Dismissed);
}

#[tokio::test]
async fn with_the_switch_off_the_answer_is_refused_and_the_decision_stays_open() {
    let mut w = World::new().await;
    let r = w.raise(three());
    let msg = w.pick(&r, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::DecisionsOff)]);
    assert!(w.still_open(&r));
}

#[tokio::test]
async fn a_session_kept_on_this_mac_is_closed_to_a_device_answer() {
    let mut w = World::new().await;
    w.enable_decisions();
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_network_driven(TAG);
    let r = w.raise(three());
    let msg = w.pick(&r, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.still_open(&r));
}

#[tokio::test]
async fn a_sensitive_session_is_closed_to_a_device_answer() {
    let mut w = World::new().await;
    w.enable_decisions();
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag(TAG);
    let r = w.raise(three());
    let msg = w.pick(&r, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.still_open(&r));
}

#[tokio::test]
async fn a_protected_repository_is_closed_to_a_device_answer() {
    let mut w = World::new_with(Opts {
        phi_repos: Some(vec!["blog".into()]),
        ..Opts::default()
    })
    .await;
    w.enable_decisions();
    let r = w.raise(three());
    let msg = w.pick(&r, "a");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.still_open(&r));
}

#[tokio::test]
async fn a_decision_with_five_choices_stays_on_the_mac() {
    let mut w = World::new().await;
    w.enable_decisions();
    let mut five = three();
    five.push(choice("d", "Delta store"));
    five.push(choice("e", "Epsilon store"));
    let r = w.raise(five);
    let msg = w.pick(&r, "a");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::NotAnswerable)]
    );
    assert!(w.still_open(&r));
}

#[tokio::test]
async fn a_digest_of_a_different_card_is_refused_request_changed() {
    let mut w = World::new().await;
    w.enable_decisions();
    let r = w.raise(three());
    let other = digest_of(&r.request_id, "A different question?", DETAIL, &three());
    let msg = w.signer().decide(
        HOST,
        TAG,
        &r.request_id,
        &other,
        &DeviceDecisionAnswer::Choice {
            choice_id: "a".into(),
        },
        w.now_ms(),
    );
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::RequestChanged)]
    );
    assert!(w.still_open(&r));
}

#[tokio::test]
async fn a_signature_61_seconds_old_is_expired_and_the_decision_stays_open() {
    let mut w = World::new().await;
    w.enable_decisions();
    let r = w.raise(three());
    let msg = w.signer().decide(
        HOST,
        TAG,
        &r.request_id,
        &r.digest,
        &DeviceDecisionAnswer::Choice {
            choice_id: "a".into(),
        },
        w.now_ms() - 61_000,
    );
    let story = w.run(&msg).await;
    assert_eq!(
        story.last(),
        Some(&refused(ActRefusal::Expired)),
        "{story:?}"
    );
    assert!(w.still_open(&r));
}

#[tokio::test]
async fn the_second_device_answer_is_told_who_won() {
    let mut w = World::new().await;
    w.enable_decisions();
    let r = w.raise(three());
    let first = w.pick(&r, "a");
    assert_eq!(w.run(&first).await.last(), Some(&answered(PHONE, "a")));
    let second = w.pick(&r, "c");
    let story = w.run(&second).await;
    assert_eq!(
        story.last(),
        Some(&answered_elsewhere(PHONE, Some("a"))),
        "{story:?}"
    );
    assert_eq!(r.rx.await.unwrap(), DecisionOutcome::Answered("a".into()));
}

// ── the switch (the Mac's "Decisions from devices") ──────────────────────────

impl App {
    /// `DeviceDecisionsSet`, answered with the state frame for its request id.
    async fn set_decisions(&mut self, enabled: bool, nonce: Option<String>) -> ServerMsg {
        let rid = request_id();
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

fn decisions_state_of(
    m: &ServerMsg,
) -> (
    Option<bool>,
    Option<nostromo::ipc::protocol::DeviceDecisionsError>,
) {
    match m {
        ServerMsg::DeviceDecisionsState { enabled, error, .. } => (*enabled, *error),
        other => panic!("not a state: {other:?}"),
    }
}

#[tokio::test]
async fn only_the_verified_app_with_its_nonce_changes_the_switch_and_it_is_audited() {
    use nostromo::ipc::protocol::DeviceDecisionsError as E;
    let mut w = World::new().await;
    let switch = Arc::clone(w.sat.server.device_decisions());
    assert!(!switch.enabled(), "off by default");

    // Without the connection's nonce, or with another's: refused, nothing changes.
    let reply = w.app.set_decisions(true, None).await;
    assert_eq!(decisions_state_of(&reply), (None, Some(E::NotOperatorApp)));
    let reply = w
        .app
        .set_decisions(true, Some("a-nonce-that-is-not-its-own".into()))
        .await;
    assert_eq!(decisions_state_of(&reply), (None, Some(E::NotOperatorApp)));
    assert!(!switch.enabled());

    // A plain local process, even with the app's nonce: refused.
    let mut plain = Rig::unix_at(&w.sat.socket, vec![]).await;
    plain
        .send(&ClientMsg::DeviceDecisionsSet {
            request_id: "plain".into(),
            enabled: true,
            operator_nonce: Some(w.app.nonce.clone()),
        })
        .await;
    let reply = plain
        .next_matching("the refusal", |m| {
            matches!(m, ServerMsg::DeviceDecisionsState { .. })
        })
        .await;
    assert_eq!(decisions_state_of(&reply), (None, Some(E::NotOperatorApp)));
    assert!(!switch.enabled());

    // The app with its nonce: applied, answered, audited, announced, and the
    // open decision is stamped again and broadcast.
    let mut follower = App::connect(&w.sat.socket).await;
    let rid = request_id();
    follower
        .send(&ClientMsg::DeviceDecisionsGet {
            request_id: rid.clone(),
        })
        .await;
    let got = follower
        .next_matching("the state", move |m| {
            matches!(m, ServerMsg::DeviceDecisionsState { request_id: Some(r), .. } if *r == rid)
        })
        .await;
    assert_eq!(decisions_state_of(&got), (Some(false), None));
    let open = w.raise(three());
    let nonce = w.app.nonce.clone();
    let reply = w.app.set_decisions(true, Some(nonce.clone())).await;
    assert_eq!(decisions_state_of(&reply), (Some(true), None));
    assert!(switch.enabled());
    let announced = follower
        .next_matching("the announced state", |m| {
            matches!(
                m,
                ServerMsg::DeviceDecisionsState {
                    request_id: None,
                    ..
                }
            )
        })
        .await;
    assert_eq!(decisions_state_of(&announced), (Some(true), None));
    let id = open.request_id.clone();
    w.app
        .next_matching("the request stamped again", move |m| {
            matches!(m, ServerMsg::DecisionRequest { request_id, .. } if *request_id == id)
        })
        .await;
    let audit = w
        .sat
        .broker
        .audit()
        .read(
            chrono::Utc::now() - chrono::Duration::days(1)
                ..chrono::Utc::now() + chrono::Duration::days(1),
            &nostromo::approvals::audit::AuditFilter::default(),
        )
        .unwrap();
    assert!(audit.iter().any(|e| matches!(
        &e.event,
        nostromo::approvals::audit::Event::DeviceDecisionsSwitched { enabled: true, by }
            if by == "operator_app"
    )));
    // And off again.
    let reply = w.app.set_decisions(false, Some(nonce)).await;
    assert_eq!(decisions_state_of(&reply), (Some(false), None));
    assert!(!switch.enabled());
}

#[tokio::test]
async fn a_decisions_switch_that_cannot_be_saved_applies_nothing() {
    use nostromo::ipc::protocol::DeviceDecisionsError as E;
    let mut w = World::new().await;
    let switch = Arc::clone(w.sat.server.device_decisions());
    // A config path that cannot be written: a directory sits where the file goes.
    let bad = w.sat.tmp.path().join("config-is-a-dir");
    std::fs::create_dir_all(bad.join("config.toml")).unwrap();
    switch.configure(false, Some(bad.join("config.toml")));
    let nonce = w.app.nonce.clone();
    let reply = w.app.set_decisions(true, Some(nonce)).await;
    assert_eq!(
        decisions_state_of(&reply),
        (Some(false), Some(E::SaveFailed))
    );
    assert!(!switch.enabled(), "nothing was applied");
}
