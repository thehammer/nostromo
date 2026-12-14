//! The satellite's executor for a device's **answer to a question**
//! (`DeviceActAnswer`, Act slice 3), through its public surface only.
//!
//! Contract under test:
//!
//! * a held request with the action's `tool_use_id` goes to the broker's
//!   questions-only method, and nowhere else: `answered` (by the device, with the
//!   label) when it took, `answered_elsewhere` (by whoever got there first, with what
//!   they chose) when it did not;
//! * `NotAQuestion` and `NotAnswerable` are refused `not_answerable` (a tool-permission
//!   prompt is never a device's to answer, and the device is told it is not a question
//!   rather than that the focus is closed); `WrongTag` is refused `focus_closed`; a
//!   label that is not the held question's option at the stated index, or an answer the
//!   broker finds not to fit, is refused `malformed`;
//! * with no held request the card in the transcript is answered by sending the
//!   option's label as a device message through the normal send path: `queued`, then
//!   `answered` when it is delivered; a card with a later user turn is
//!   `answered_elsewhere` (by that turn's device or this Mac, and the choice only when
//!   the turn's text is exactly an option's label);
//! * the usual checks come first (bad proof, per-focus switch, text rules), and
//!   `ActTarget` has no way to reach the Mac's answer.
//!
//! The target is a fake that records what it is asked.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::acceptances::{AcceptanceStore, Standing};
use super::activity_log::ActivityLog;
use super::clock::ActClock;
use super::executor::{
    ActExecutor, ActTarget, CardView, HeldQuestion, LaterTurn, OutcomeMsg, StopResult,
};
use super::proof::testing::TestKey;
use super::{ActProof, ActRefusal, ActState, ActivityEntry, ActivityKind};
use crate::approvals::broker::DeviceAnswerResult;
use crate::approvals::wire::QuestionAnswer;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::protocol::{ClientMsg, ServerMsg};
use crate::ipc::session_manager::{DeviceOutcome, DeviceSender, OutcomeHook};

const HOST: &str = "mac-a";
const DEVICE: &str = "dev-1";
const DEVICE_NAME: &str = "Rivera iPhone";
/// A second accepted device (its own key), for two devices answering one card.
const DEVICE2: &str = "dev-2";
const DEVICE2_NAME: &str = "Okafor iPad";
const TAG: &str = "focus-a";
const TOOL_USE_ID: &str = "toolu_q1";
const TURN: &str = "t4";
const QUESTION: &str = "Which database should we use?";
const GH: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

fn id(n: u32) -> String {
    format!("{n:08x}-2222-4222-8222-222222222222")
}

/// The bytes a device signs, written out from the wire contract.
fn canonical(
    kind: &str,
    device: &str,
    host: &str,
    tag: &str,
    action_id: &str,
    created_ms: u64,
    body: &str,
) -> Vec<u8> {
    format!(
        "nostromo-act/1\n{kind}\n{device}\n{host}\n{tag}\n{action_id}\n{created_ms}\n{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
    )
    .into_bytes()
}

// ── the fake target ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    AnswerHeld {
        tag: String,
        tool_use_id: String,
        answers: Vec<QuestionAnswer>,
        device_name: String,
    },
    Send {
        tag: String,
        text: String,
        device_name: String,
        device_kind: DeviceKind,
        action_id: String,
    },
}

struct Target {
    key: TestKey,
    /// The second device's key.
    key2: TestKey,
    /// When set, the per-focus switch is this store's (as a daemon's is), not `gate_open`.
    gate_store: Mutex<Option<AcceptanceStore>>,
    gate_open: Mutex<bool>,
    held: Mutex<HashMap<String, HeldQuestion>>,
    answer_result: Mutex<DeviceAnswerResult>,
    /// What the broker says for one particular tool-use id, over the default.
    answer_results: Mutex<HashMap<String, DeviceAnswerResult>>,
    cards: Mutex<HashMap<(String, u32), CardView>>,
    calls: Mutex<Vec<Call>>,
    hooks: Mutex<HashMap<String, OutcomeHook>>,
    send_fails: Mutex<bool>,
}

impl Target {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl ActTarget for Target {
    fn standing(&self, device_id: &str) -> Standing {
        match device_id {
            DEVICE => Standing::Accepted {
                key: self.key.public(),
                name: DEVICE_NAME.into(),
                kind: DeviceKind::Iphone,
            },
            DEVICE2 => Standing::Accepted {
                key: self.key2.public(),
                name: DEVICE2_NAME.into(),
                kind: DeviceKind::Ipad,
            },
            _ => Standing::NotAccepted,
        }
    }

    fn device_name(&self, device_id: &str) -> Option<String> {
        match device_id {
            DEVICE => Some(DEVICE_NAME.to_string()),
            DEVICE2 => Some(DEVICE2_NAME.to_string()),
            _ => None,
        }
    }

    fn focus_open(&self, tag: &str) -> bool {
        tag == TAG
    }

    fn device_gate(&self, tag: &str) -> bool {
        match self.gate_store.lock().unwrap().as_ref() {
            Some(store) => store.device_gate(tag),
            None => *self.gate_open.lock().unwrap(),
        }
    }

    fn held_question(&self, _tag: &str, tool_use_id: &str) -> Option<HeldQuestion> {
        self.held.lock().unwrap().get(tool_use_id).cloned()
    }

    fn answer_held(
        &self,
        tag: &str,
        tool_use_id: &str,
        answers: Vec<QuestionAnswer>,
        device_name: &str,
    ) -> DeviceAnswerResult {
        self.calls.lock().unwrap().push(Call::AnswerHeld {
            tag: tag.into(),
            tool_use_id: tool_use_id.into(),
            answers,
            device_name: device_name.into(),
        });
        self.answer_results
            .lock()
            .unwrap()
            .get(tool_use_id)
            .cloned()
            .unwrap_or_else(|| self.answer_result.lock().unwrap().clone())
    }

    fn card(&self, _tag: &str, turn_id: &str, block_index: u32) -> Option<CardView> {
        self.cards
            .lock()
            .unwrap()
            .get(&(turn_id.to_string(), block_index))
            .cloned()
    }

    fn focus_label(&self, _tag: &str) -> Option<String> {
        Some("A focus".into())
    }

    fn send(
        &self,
        tag: &str,
        text: &str,
        _images: &[crate::ipc::act::images::CheckedImage],
        sender: DeviceSender,
        on_outcome: OutcomeHook,
    ) -> anyhow::Result<()> {
        self.calls.lock().unwrap().push(Call::Send {
            tag: tag.into(),
            text: text.into(),
            device_name: sender.device_name.clone(),
            device_kind: sender.device_kind,
            action_id: sender.action_id.clone(),
        });
        self.hooks
            .lock()
            .unwrap()
            .insert(sender.action_id, on_outcome);
        if *self.send_fails.lock().unwrap() {
            return Err(anyhow::anyhow!("the session is gone"));
        }
        Ok(())
    }

    fn stop(
        &self,
        _tag: &str,
        _device_name: &str,
        _turn_id: Option<&str>,
    ) -> anyhow::Result<StopResult> {
        panic!("an answer never stops a turn")
    }
}

// ── the rig ───────────────────────────────────────────────────────────────────

struct Rig {
    exec: Arc<ActExecutor>,
    rx: mpsc::UnboundedReceiver<OutcomeMsg>,
    target: Arc<Target>,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    replies: Arc<Mutex<Vec<ServerMsg>>>,
    _dir: tempfile::TempDir,
}

fn build(egress: Egress) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::with_cap(
        dir.path().join("device-activity.jsonl"),
        1 << 20,
    ));
    let target = Arc::new(Target {
        key: TestKey::new(),
        key2: TestKey::new(),
        gate_store: Mutex::new(None),
        gate_open: Mutex::new(true),
        held: Mutex::new(HashMap::new()),
        answer_result: Mutex::new(DeviceAnswerResult::NotFound),
        answer_results: Mutex::new(HashMap::new()),
        cards: Mutex::new(HashMap::new()),
        calls: Mutex::new(Vec::new()),
        hooks: Mutex::new(HashMap::new()),
        send_fails: Mutex::new(false),
    });
    let replies = Arc::new(Mutex::new(Vec::new()));
    let (exec, rx) = ActExecutor::new(
        HOST.into(),
        egress,
        Arc::clone(&clock),
        Arc::clone(&log),
        Arc::clone(&target) as Arc<dyn ActTarget>,
    );
    let sink = Arc::clone(&replies);
    exec.set_reply(Some(Arc::new(move |m| sink.lock().unwrap().push(m))));
    Rig {
        exec,
        rx,
        target,
        clock,
        log,
        replies,
        _dir: dir,
    }
}

fn rig() -> Rig {
    build(Egress::Personal)
}

/// What a device was told: state, reason, who, what.
type Told = (ActState, Option<ActRefusal>, Option<String>, Option<String>);

impl Rig {
    fn held_question(&self, tool_use_id: &str, options: &[&str]) {
        self.target.held.lock().unwrap().insert(
            tool_use_id.into(),
            HeldQuestion {
                question: Some((
                    QUESTION.into(),
                    options.iter().map(|o| (*o).to_string()).collect(),
                )),
            },
        );
    }

    fn held_other(&self, tool_use_id: &str) {
        self.target
            .held
            .lock()
            .unwrap()
            .insert(tool_use_id.into(), HeldQuestion { question: None });
    }

    fn result_of_broker(&self, result: DeviceAnswerResult) {
        *self.target.answer_result.lock().unwrap() = result;
    }

    /// What the broker says for this one tool-use id (the default otherwise).
    fn broker_says(&self, tool_use_id: &str, result: DeviceAnswerResult) {
        self.target
            .answer_results
            .lock()
            .unwrap()
            .insert(tool_use_id.into(), result);
    }

    fn card(
        &self,
        turn: &str,
        block: u32,
        options: &[&str],
        multi: bool,
        later: Option<LaterTurn>,
    ) {
        self.card_of(turn, block, options, multi, None, later);
    }

    /// A card that carries its own tool-use id (the tool call it is).
    fn card_of(
        &self,
        turn: &str,
        block: u32,
        options: &[&str],
        multi: bool,
        tool_use_id: Option<&str>,
        later: Option<LaterTurn>,
    ) {
        self.target.cards.lock().unwrap().insert(
            (turn.into(), block),
            CardView {
                options: options.iter().map(|o| (*o).to_string()).collect(),
                multi_select: multi,
                tool_use_id: tool_use_id.map(str::to_string),
                later,
            },
        );
    }

    fn go(&self, d: &Draft) {
        let key = if d.device == DEVICE2 {
            &self.target.key2
        } else {
            &self.target.key
        };
        self.exec.run(d.device, &d.sign(key));
    }

    fn apply(&mut self) {
        self.exec.apply_outcomes(&mut self.rx);
    }

    fn fire(&mut self, d: &Draft, outcome: DeviceOutcome) {
        let hook = self.target.hooks.lock().unwrap()[&d.id].clone();
        hook.fire(outcome);
        self.apply();
    }

    /// Everything the device was told, in order.
    fn told(&self) -> Vec<Told> {
        self.replies
            .lock()
            .unwrap()
            .iter()
            .map(|m| match m {
                ServerMsg::DeviceActResult {
                    state,
                    reason,
                    by,
                    choice,
                    ..
                } => (*state, *reason, by.clone(), choice.clone()),
                other => panic!("not a DeviceActResult: {other:?}"),
            })
            .collect()
    }

    fn last(&self) -> Told {
        self.told().last().cloned().expect("the device was told")
    }

    fn draft(&self, n: u32) -> Draft {
        Draft {
            device: DEVICE,
            id: id(n),
            created_ms: self.clock.wall_ms(),
            tool_use_id: Some(TOOL_USE_ID.into()),
            turn_id: TURN.into(),
            block_index: 0,
            option_index: 1,
            label: "SQLite".into(),
            signed_body: None,
            signed_tag: TAG.into(),
        }
    }

    /// An answer that leaves the tool-use id out: all a card names is the turn
    /// and block.
    fn card_only(&self, n: u32) -> Draft {
        let mut d = self.draft(n);
        d.tool_use_id = None;
        d
    }

    /// `card_only`, from the second device.
    fn card_only_from_device2(&self, n: u32) -> Draft {
        let mut d = self.card_only(n);
        d.device = DEVICE2;
        d
    }

    fn lines_of_log(&self) -> Vec<ActivityEntry> {
        self.log.load()
    }
}

#[derive(Clone)]
struct Draft {
    /// The device that signs and sends it.
    device: &'static str,
    id: String,
    created_ms: u64,
    tool_use_id: Option<String>,
    turn_id: String,
    block_index: u32,
    option_index: u32,
    label: String,
    /// What the body hash covers when it is not what the frame carries.
    signed_body: Option<String>,
    signed_tag: String,
}

impl Draft {
    /// `"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`.
    fn body(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}",
            self.tool_use_id.clone().unwrap_or_default(),
            self.turn_id,
            self.block_index,
            self.option_index,
            self.label
        )
    }

    fn sign(&self, key: &TestKey) -> ClientMsg {
        let body = self.signed_body.clone().unwrap_or_else(|| self.body());
        let bytes = canonical(
            "answer",
            self.device,
            HOST,
            &self.signed_tag,
            &self.id,
            self.created_ms,
            &body,
        );
        ClientMsg::DeviceActAnswer {
            host: HOST.into(),
            tag: TAG.into(),
            tool_use_id: self.tool_use_id.clone(),
            turn_id: self.turn_id.clone(),
            block_index: self.block_index,
            option_index: self.option_index,
            option_label: self.label.clone(),
            proof: ActProof {
                action_id: self.id.clone(),
                created_at_ms: self.created_ms,
                sig: key.sign(&bytes),
            },
        }
    }
}

fn expected_answer(label: &str) -> Vec<QuestionAnswer> {
    vec![QuestionAnswer {
        question: QUESTION.into(),
        selected: vec![label.into()],
        other: None,
    }]
}

fn refused(reason: ActRefusal) -> Told {
    (ActState::Refused, Some(reason), None, None)
}

fn sent_texts(r: &Rig) -> Vec<String> {
    r.target
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Send { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

fn broker_calls(r: &Rig) -> Vec<Call> {
    r.target
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::AnswerHeld { .. }))
        .collect()
}

// ── a held question: the broker's questions-only answer ──────────────────────

#[test]
fn a_held_question_is_answered_through_the_broker_and_told_answered_by_the_device() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::Applied {
        outcome: "answered".into(),
    });

    r.go(&r.draft(1));

    assert_eq!(
        r.told(),
        vec![
            (ActState::Received, None, None, None),
            (
                ActState::Answered,
                None,
                Some(DEVICE_NAME.into()),
                Some("SQLite".into())
            ),
        ]
    );
    assert_eq!(
        r.target.calls(),
        vec![Call::AnswerHeld {
            tag: TAG.into(),
            tool_use_id: TOOL_USE_ID.into(),
            answers: expected_answer("SQLite"),
            device_name: DEVICE_NAME.into(),
        }],
        "the broker is asked once, with the question's own text and the one label, and nothing is sent to the session"
    );
}

#[test]
fn the_name_the_broker_hears_is_this_macs_record_of_the_device_never_the_frames() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::Applied {
        outcome: "answered".into(),
    });

    r.go(&r.draft(1));

    let Some(Call::AnswerHeld { device_name, .. }) = broker_calls(&r).pop() else {
        panic!("the broker was not asked")
    };
    assert_eq!(device_name, DEVICE_NAME);
}

#[test]
fn an_answer_someone_else_got_in_first_is_told_answered_elsewhere_with_who_and_what() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::AlreadyAnswered {
        by: Some("Okafor iPad".into()),
        choice: Some("Postgres".into()),
    });

    r.go(&r.draft(1));

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some("Okafor iPad".into()),
            Some("Postgres".into())
        )
    );
}

#[test]
fn an_answer_the_mac_got_in_first_is_told_answered_elsewhere_by_this_host() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::AlreadyAnswered {
        by: None,
        choice: Some("Postgres".into()),
    });

    r.go(&r.draft(1));

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some(HOST.into()),
            Some("Postgres".into())
        )
    );
}

#[test]
fn a_request_that_is_no_question_is_refused_not_answerable_and_the_broker_alone_decided() {
    for (refusal, reason) in [
        (DeviceAnswerResult::NotAQuestion, ActRefusal::NotAnswerable),
        (DeviceAnswerResult::NotAnswerable, ActRefusal::NotAnswerable),
        // Not this focus's request: the focus is what the device got wrong.
        (DeviceAnswerResult::WrongTag, ActRefusal::FocusClosed),
    ] {
        let r = rig();
        r.held_other(TOOL_USE_ID);
        r.result_of_broker(refusal.clone());

        r.go(&r.draft(1));

        assert_eq!(r.last(), refused(reason), "{refusal:?}");
        assert!(
            sent_texts(&r).is_empty(),
            "the label is never sent as a message"
        );
        assert_eq!(broker_calls(&r).len(), 1);
    }
}

#[test]
fn a_held_tool_permission_prompt_is_never_answered_even_with_a_label_that_looks_like_allow() {
    let r = rig();
    r.held_other(TOOL_USE_ID);
    r.result_of_broker(DeviceAnswerResult::NotAQuestion);
    let mut d = r.draft(1);
    d.label = "Allow once".into();
    d.option_index = 0;

    r.go(&d);

    assert_eq!(r.last(), refused(ActRefusal::NotAnswerable));
    assert!(sent_texts(&r).is_empty());
}

#[test]
fn a_label_that_is_not_the_held_questions_option_at_that_index_is_refused_malformed_before_the_broker(
) {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::Applied {
        outcome: "answered".into(),
    });
    for (n, (index, label)) in [(0, "SQLite"), (1, "Postgres"), (2, "SQLite"), (1, "sqlite")]
        .into_iter()
        .enumerate()
    {
        r.clock.advance(std::time::Duration::from_secs(3));
        let mut d = r.draft(n as u32 + 1);
        d.option_index = index;
        d.label = label.into();

        r.go(&d);

        assert_eq!(r.last(), refused(ActRefusal::Malformed), "{index} {label}");
    }
    assert!(broker_calls(&r).is_empty(), "the broker is never asked");
}

#[test]
fn an_answer_the_broker_finds_not_to_fit_is_refused_malformed() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::InvalidAnswer);

    r.go(&r.draft(1));

    assert_eq!(r.last(), refused(ActRefusal::Malformed));
}

#[test]
fn a_question_that_ended_some_other_way_is_refused_session_ended() {
    for ended in [
        DeviceAnswerResult::Ended {
            outcome: "denied".into(),
        },
        DeviceAnswerResult::Applied {
            outcome: "cancelled".into(),
        },
    ] {
        let r = rig();
        r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
        r.result_of_broker(ended.clone());

        r.go(&r.draft(1));

        assert_eq!(r.last(), refused(ActRefusal::SessionEnded), "{ended:?}");
    }
}

#[test]
fn a_re_sent_answer_is_told_the_same_and_the_broker_is_asked_once() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::Applied {
        outcome: "answered".into(),
    });
    let d = r.draft(1);
    r.go(&d);
    let first = r.last();

    r.go(&d);

    assert_eq!(r.last(), first, "with who and what, as before");
    assert_eq!(broker_calls(&r).len(), 1, "not run twice");
}

#[test]
fn an_answer_names_who_and_what_with_secrets_removed_and_capped() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::AlreadyAnswered {
        by: Some(format!("Phone {GH}")),
        choice: Some(format!("{GH} {}", "x".repeat(600))),
    });

    r.go(&r.draft(1));

    let (_, _, by, choice) = r.last();
    let (by, choice) = (by.unwrap(), choice.unwrap());
    assert!(!by.contains(GH) && !choice.contains(GH), "{by} / {choice}");
    assert!(choice.len() <= 200, "capped: {}", choice.len());
}

// ── a card: the option's label sent as a device message ──────────────────────

#[test]
fn with_no_held_request_a_card_option_is_sent_as_a_device_message_and_answered_once_delivered() {
    let mut r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    let mut d = r.draft(1);
    d.tool_use_id = None;

    r.go(&d);

    assert_eq!(sent_texts(&r), ["SQLite"], "the label, as a message");
    assert!(broker_calls(&r).is_empty(), "no tool-use id, so no broker");
    assert_eq!(r.told(), vec![(ActState::Received, None, None, None)]);

    r.fire(&d, DeviceOutcome::Queued);
    assert_eq!(r.last().0, ActState::Queued);

    r.fire(&d, DeviceOutcome::Delivered);
    let (state, reason, _by, choice) = r.last();
    assert_eq!((state, reason), (ActState::Answered, None));
    assert_eq!(choice.as_deref(), Some("SQLite"));
    let Some(Call::Send {
        device_name,
        device_kind,
        action_id,
        ..
    }) = r.target.calls().pop()
    else {
        panic!("not sent")
    };
    assert_eq!(device_name, DEVICE_NAME, "labelled as the device's message");
    assert_eq!(
        device_kind,
        DeviceKind::Iphone,
        "and with the kind it paired as, for the line the agent is told"
    );
    assert_eq!(action_id, d.id);
}

#[test]
fn a_card_answer_from_an_ipad_is_sent_as_that_ipads_message() {
    let r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);

    r.go(&r.card_only_from_device2(1));

    let calls = r.target.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let Call::Send {
        tag,
        text,
        device_name,
        device_kind,
        ..
    } = &calls[0]
    else {
        panic!("not sent: {calls:?}")
    };
    assert_eq!((tag.as_str(), text.as_str()), (TAG, "SQLite"));
    assert_eq!(device_name, DEVICE2_NAME);
    assert_eq!(*device_kind, DeviceKind::Ipad);
}

#[test]
fn a_tool_use_id_nothing_holds_falls_back_to_the_card() {
    let r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    r.result_of_broker(DeviceAnswerResult::NotFound);

    r.go(&r.draft(1));

    assert_eq!(broker_calls(&r).len(), 1, "the broker is asked first");
    assert_eq!(sent_texts(&r), ["SQLite"]);
}

#[test]
fn a_card_answered_by_a_later_device_message_is_answered_elsewhere_by_that_device() {
    let r = rig();
    let mut d = r.draft(1);
    d.tool_use_id = None;
    r.card(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(LaterTurn {
            device: Some("Okafor iPad".into()),
            text: "Postgres".into(),
        }),
    );

    r.go(&d);

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some("Okafor iPad".into()),
            Some("Postgres".into())
        )
    );
    assert!(sent_texts(&r).is_empty(), "nothing is sent");
}

#[test]
fn a_card_answered_by_a_typed_turn_is_answered_elsewhere_by_this_mac_with_no_choice_unless_it_is_a_label(
) {
    let r = rig();
    r.card(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(LaterTurn {
            device: None,
            text: "actually use whatever is fastest".into(),
        }),
    );
    let mut d = r.draft(1);
    d.tool_use_id = None;

    r.go(&d);

    assert_eq!(
        r.last(),
        (ActState::AnsweredElsewhere, None, Some(HOST.into()), None),
        "free text is not reported as a choice"
    );

    // Typed on the Mac, exactly an option's label: that is the choice.
    r.clock.advance(std::time::Duration::from_secs(3));
    r.card(
        TURN,
        1,
        &["Postgres", "SQLite"],
        false,
        Some(LaterTurn {
            device: None,
            text: "Postgres".into(),
        }),
    );
    let mut d2 = r.draft(2);
    d2.tool_use_id = None;
    d2.block_index = 1;

    r.go(&d2);

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some(HOST.into()),
            Some("Postgres".into())
        )
    );
}

#[test]
fn a_card_that_is_not_there_or_not_single_select_or_lacks_the_option_is_refused_malformed() {
    // No such card.
    let r = rig();
    let mut d = r.draft(1);
    d.tool_use_id = None;
    r.go(&d);
    assert_eq!(r.last(), refused(ActRefusal::Malformed), "no card");

    // A multi-select card.
    let r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], true, None);
    r.go(&d);
    assert_eq!(r.last(), refused(ActRefusal::Malformed), "multi-select");

    // The option is not at that index.
    let r = rig();
    r.card(TURN, 0, &["SQLite", "Postgres"], false, None);
    r.go(&d);
    assert_eq!(r.last(), refused(ActRefusal::Malformed), "wrong index");

    // The label is not an option.
    let r = rig();
    r.card(TURN, 0, &["Postgres", "MySQL"], false, None);
    r.go(&d);
    assert_eq!(r.last(), refused(ActRefusal::Malformed), "no such label");

    assert!(sent_texts(&r).is_empty());
}

#[test]
fn a_card_option_the_text_rules_refuse_is_refused_and_never_sent() {
    for (label, reason) in [
        ("/clear", ActRefusal::SlashCommand),
        ("@secrets.txt", ActRefusal::FileMention),
    ] {
        let r = rig();
        r.card(TURN, 0, &["Postgres", label], false, None);
        let mut d = r.draft(1);
        d.tool_use_id = None;
        d.label = label.into();

        r.go(&d);

        assert_eq!(r.last(), refused(reason), "{label}");
        assert!(sent_texts(&r).is_empty());
    }
}

#[test]
fn a_card_answer_the_session_cannot_take_is_refused_session_ended() {
    let r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    *r.target.send_fails.lock().unwrap() = true;
    let mut d = r.draft(1);
    d.tool_use_id = None;

    r.go(&d);

    assert_eq!(r.last(), refused(ActRefusal::SessionEnded));
}

#[test]
fn a_card_answer_taken_back_by_the_mac_is_told_taken_back() {
    let mut r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    let mut d = r.draft(1);
    d.tool_use_id = None;
    r.go(&d);

    r.fire(&d, DeviceOutcome::Queued);
    r.fire(&d, DeviceOutcome::TakenBack);

    assert_eq!(r.last().0, ActState::TakenBack);
}

// ── a card whose question is still held: the question path, whatever the device said ──

fn applied_answered() -> DeviceAnswerResult {
    DeviceAnswerResult::Applied {
        outcome: "answered".into(),
    }
}

fn broker_ids(r: &Rig) -> Vec<String> {
    broker_calls(r)
        .into_iter()
        .filter_map(|c| match c {
            Call::AnswerHeld { tool_use_id, .. } => Some(tool_use_id),
            _ => None,
        })
        .collect()
}

#[test]
fn an_answer_with_no_tool_use_id_for_a_card_whose_question_is_still_held_goes_through_the_broker_never_as_a_message(
) {
    let mut r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(applied_answered());
    let d = r.card_only(1);

    r.go(&d);

    assert_eq!(
        r.target.calls(),
        vec![Call::AnswerHeld {
            tag: TAG.into(),
            tool_use_id: TOOL_USE_ID.into(),
            answers: expected_answer("SQLite"),
            device_name: DEVICE_NAME.into(),
        }],
        "the broker is asked with the card's own id and the label, and nothing is sent"
    );
    assert!(sent_texts(&r).is_empty(), "never a device message");
    assert!(
        r.target.hooks.lock().unwrap().is_empty(),
        "the session was never written to"
    );
    assert_eq!(
        r.told(),
        vec![
            (ActState::Received, None, None, None),
            (
                ActState::Answered,
                None,
                Some(DEVICE_NAME.into()),
                Some("SQLite".into())
            ),
        ]
    );
    r.apply();
    assert_eq!(r.told().len(), 2, "no queued or delivered follows");
}

#[test]
fn a_card_answer_with_no_tool_use_id_the_mac_answered_first_is_answered_elsewhere_and_nothing_is_delivered(
) {
    let mut r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(DeviceAnswerResult::AlreadyAnswered {
        by: None,
        choice: Some("Postgres".into()),
    });

    r.go(&r.card_only(1));
    r.apply();

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some(HOST.into()),
            Some("Postgres".into())
        )
    );
    assert!(sent_texts(&r).is_empty());
    assert!(r.target.hooks.lock().unwrap().is_empty());
    assert!(
        r.told().iter().all(|t| t.0 != ActState::Answered
            && t.0 != ActState::Queued
            && t.0 != ActState::Delivered),
        "{:?}",
        r.told()
    );
    assert_eq!(broker_ids(&r), [TOOL_USE_ID]);
}

#[test]
fn a_card_answer_with_no_tool_use_id_maps_every_broker_result_as_the_question_path_does() {
    let cases = [
        (
            DeviceAnswerResult::NotAQuestion,
            refused(ActRefusal::NotAnswerable),
        ),
        (
            DeviceAnswerResult::NotAnswerable,
            refused(ActRefusal::NotAnswerable),
        ),
        (
            DeviceAnswerResult::WrongTag,
            refused(ActRefusal::FocusClosed),
        ),
        (
            DeviceAnswerResult::InvalidAnswer,
            refused(ActRefusal::Malformed),
        ),
        (
            DeviceAnswerResult::Ended {
                outcome: "denied".into(),
            },
            refused(ActRefusal::SessionEnded),
        ),
        (
            DeviceAnswerResult::Applied {
                outcome: "cancelled".into(),
            },
            refused(ActRefusal::SessionEnded),
        ),
    ];
    for (result, expected) in cases {
        let r = rig();
        r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
        r.card_of(
            TURN,
            0,
            &["Postgres", "SQLite"],
            false,
            Some(TOOL_USE_ID),
            None,
        );
        r.result_of_broker(result.clone());

        r.go(&r.card_only(1));

        assert_eq!(r.last(), expected, "{result:?}");
        assert!(sent_texts(&r).is_empty(), "{result:?}: nothing is sent");
        assert_eq!(broker_ids(&r), [TOOL_USE_ID], "{result:?}");
    }
}

#[test]
fn a_card_whose_held_question_does_not_offer_the_label_at_that_index_is_refused_malformed_before_the_broker(
) {
    // The card and the held request disagree: the held request's own options rule.
    let r = rig();
    r.held_question(TOOL_USE_ID, &["SQLite", "Postgres"]);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(applied_answered());

    r.go(&r.card_only(1));

    assert_eq!(r.last(), refused(ActRefusal::Malformed));
    assert!(broker_calls(&r).is_empty());
    assert!(sent_texts(&r).is_empty());
}

#[test]
fn a_card_for_a_held_request_that_is_not_one_single_select_question_is_refused_and_never_sent() {
    // A two-question request: the card shows one single-select question, the
    // broker finds the request is not exactly one question.
    let r = rig();
    r.held_other(TOOL_USE_ID);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(DeviceAnswerResult::NotAnswerable);

    r.go(&r.card_only(1));

    assert_eq!(
        r.last(),
        refused(ActRefusal::NotAnswerable),
        "two questions"
    );
    assert!(sent_texts(&r).is_empty(), "two questions: nothing is sent");
    assert_eq!(broker_ids(&r), [TOOL_USE_ID]);

    // A multi-select question whose card says so: refused before anything runs.
    let r = rig();
    r.held_other(TOOL_USE_ID);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        true,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(DeviceAnswerResult::NotAnswerable);

    r.go(&r.card_only(1));

    assert_eq!(
        r.last(),
        refused(ActRefusal::Malformed),
        "multi-select card"
    );
    assert!(
        sent_texts(&r).is_empty(),
        "multi-select card: nothing is sent"
    );

    // A multi-select held request behind a card that does not say so: the
    // broker refuses it, and still nothing is sent.
    let r = rig();
    r.held_other(TOOL_USE_ID);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(DeviceAnswerResult::NotAnswerable);

    r.go(&r.card_only(1));

    assert_eq!(
        r.last(),
        refused(ActRefusal::NotAnswerable),
        "multi-select held"
    );
    assert!(
        sent_texts(&r).is_empty(),
        "multi-select held: nothing is sent"
    );
}

#[test]
fn a_card_for_a_held_tool_permission_prompt_is_never_answered_with_a_message() {
    let r = rig();
    r.held_other(TOOL_USE_ID);
    r.card_of(
        TURN,
        0,
        &["Allow once", "Deny"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(DeviceAnswerResult::NotAQuestion);
    let mut d = r.card_only(1);
    d.label = "Allow once".into();
    d.option_index = 0;

    r.go(&d);

    assert_eq!(r.last(), refused(ActRefusal::NotAnswerable));
    assert!(sent_texts(&r).is_empty());
}

#[test]
fn a_wrong_tool_use_id_cannot_turn_a_live_question_card_into_a_message() {
    // An id nothing holds, on a card whose own question is live: the card's id
    // is asked next, and the answer goes through the broker.
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.broker_says("toolu_unknown", DeviceAnswerResult::NotFound);
    r.broker_says(TOOL_USE_ID, applied_answered());
    let mut d = r.draft(1);
    d.tool_use_id = Some("toolu_unknown".into());

    r.go(&d);

    assert_eq!(r.last().0, ActState::Answered, "unknown id");
    assert!(sent_texts(&r).is_empty(), "unknown id: nothing is sent");
    assert!(
        broker_ids(&r).contains(&TOOL_USE_ID.to_string()),
        "the card's own id is asked: {:?}",
        broker_ids(&r)
    );

    // Another request that is held, but is no question: refused, nothing sent.
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.held_other("toolu_other");
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.broker_says("toolu_other", DeviceAnswerResult::NotAQuestion);
    r.broker_says(TOOL_USE_ID, applied_answered());
    let mut d = r.draft(1);
    d.tool_use_id = Some("toolu_other".into());

    r.go(&d);

    assert_eq!(
        r.last(),
        refused(ActRefusal::NotAnswerable),
        "another held id"
    );
    assert!(
        sent_texts(&r).is_empty(),
        "another held id: nothing is sent"
    );

    // Another question that is held and already answered by someone else.
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.held_question("toolu_other", &["Postgres", "SQLite"]);
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.broker_says(
        "toolu_other",
        DeviceAnswerResult::AlreadyAnswered {
            by: None,
            choice: Some("Postgres".into()),
        },
    );
    let mut d = r.draft(1);
    d.tool_use_id = Some("toolu_other".into());

    r.go(&d);

    assert_eq!(
        r.last().0,
        ActState::AnsweredElsewhere,
        "another held question"
    );
    assert!(sent_texts(&r).is_empty());
}

#[test]
fn a_card_that_carries_an_id_nothing_holds_and_has_a_later_turn_is_answered_elsewhere() {
    let r = rig();
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        Some(LaterTurn {
            device: Some("Okafor iPad".into()),
            text: "Postgres".into(),
        }),
    );
    r.result_of_broker(DeviceAnswerResult::NotFound);

    r.go(&r.card_only(1));

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some("Okafor iPad".into()),
            Some("Postgres".into())
        )
    );
    assert!(sent_texts(&r).is_empty(), "nothing is sent");
    assert_eq!(
        broker_ids(&r),
        [TOOL_USE_ID],
        "the card's id was asked first"
    );
}

#[test]
fn a_card_that_carries_an_id_nothing_holds_and_is_unanswered_is_answered_by_sending_the_label() {
    let mut r = rig();
    r.card_of(
        TURN,
        0,
        &["Postgres", "SQLite"],
        false,
        Some(TOOL_USE_ID),
        None,
    );
    r.result_of_broker(DeviceAnswerResult::NotFound);
    let d = r.card_only(1);

    r.go(&d);

    assert_eq!(sent_texts(&r), ["SQLite"]);
    assert_eq!(
        broker_ids(&r),
        [TOOL_USE_ID],
        "the card's id was asked first"
    );
    r.fire(&d, DeviceOutcome::Delivered);
    assert_eq!(r.last().0, ActState::Answered);
}

#[test]
fn a_plain_card_with_no_tool_use_id_anywhere_still_sends_the_label_and_asks_no_broker() {
    let r = rig();
    // Something else is held on this Mac; it has nothing to do with this card.
    r.held_question("toolu_elsewhere", &["Postgres", "SQLite"]);
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    r.result_of_broker(applied_answered());

    r.go(&r.card_only(1));

    assert_eq!(sent_texts(&r), ["SQLite"]);
    assert!(broker_calls(&r).is_empty());
}

/// A way to spoil a draft, and what it is called.
type Case = (&'static str, Box<dyn Fn(&mut Draft)>);

// ── the usual checks still come first ─────────────────────────────────────────

#[test]
fn the_per_focus_switch_off_refuses_an_answer_focus_closed_and_touches_nothing() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    *r.target.gate_open.lock().unwrap() = false;
    let d = r.draft(1);

    r.go(&d);

    assert_eq!(r.told(), vec![refused(ActRefusal::FocusClosed)]);
    assert!(r.target.calls().is_empty(), "{:?}", r.target.calls());
}

#[test]
fn an_answer_signed_for_other_fields_is_refused_bad_proof_and_touches_nothing() {
    let cases: Vec<Case> = vec![
        (
            "signed for another option",
            Box::new(|d| d.signed_body = Some("toolu_q1\nt4\n0\n0\nPostgres".into())),
        ),
        (
            "signed for another question's tool-use id",
            Box::new(|d| d.signed_body = Some("toolu_other\nt4\n0\n1\nSQLite".into())),
        ),
        (
            "signed for another turn",
            Box::new(|d| d.signed_body = Some("toolu_q1\nt9\n0\n1\nSQLite".into())),
        ),
        (
            "signed as a send of the same label",
            Box::new(|d| d.signed_body = Some("SQLite".into())),
        ),
        (
            "signed for another focus",
            Box::new(|d| d.signed_tag = "focus-b".into()),
        ),
    ];
    for (what, tamper) in cases {
        let r = rig();
        r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
        let mut d = r.draft(1);
        tamper(&mut d);

        r.go(&d);

        assert_eq!(r.told(), vec![refused(ActRefusal::BadProof)], "{what}");
        assert!(r.target.calls().is_empty(), "{what}");
    }
}

#[test]
fn a_send_signature_cannot_be_replayed_as_an_answer() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    let d = r.draft(1);
    // The same bytes, signed under the kind `send`.
    let mut msg = d.sign(&r.target.key);
    if let ClientMsg::DeviceActAnswer { proof, .. } = &mut msg {
        proof.sig = r.target.key.sign(&canonical(
            "send",
            DEVICE,
            HOST,
            TAG,
            &d.id,
            d.created_ms,
            &d.body(),
        ));
    }

    r.exec.run(DEVICE, &msg);

    assert_eq!(r.told(), vec![refused(ActRefusal::BadProof)]);
    assert!(r.target.calls().is_empty());
}

#[test]
fn an_answer_with_an_unusable_field_is_refused_malformed() {
    let cases: Vec<Case> = vec![
        ("an empty label", Box::new(|d| d.label = String::new())),
        (
            "a 201-character label",
            Box::new(|d| d.label = "a".repeat(201)),
        ),
        ("a label with a NUL", Box::new(|d| d.label = "a\0b".into())),
        (
            "an empty tool-use id",
            Box::new(|d| d.tool_use_id = Some(String::new())),
        ),
        (
            "a 129-character tool-use id",
            Box::new(|d| d.tool_use_id = Some("t".repeat(129))),
        ),
        ("an empty turn id", Box::new(|d| d.turn_id = String::new())),
    ];
    for (what, tamper) in cases {
        let r = rig();
        r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
        let mut d = r.draft(1);
        tamper(&mut d);

        r.go(&d);

        assert_eq!(r.last(), refused(ActRefusal::Malformed), "{what}");
        assert!(sent_texts(&r).is_empty(), "{what}: nothing is sent");
        assert!(
            r.target.hooks.lock().unwrap().is_empty(),
            "{what}: the session was never written to"
        );
    }
}

#[test]
fn a_work_satellite_drops_an_answer_without_a_word() {
    let r = build(Egress::Work);
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);

    r.go(&r.draft(1));

    assert!(r.told().is_empty());
    assert!(r.target.calls().is_empty());
    assert_eq!(r.exec.work_drops(), 1, "counted as a drop");
}

// ── the log ───────────────────────────────────────────────────────────────────

#[test]
fn an_answer_is_logged_as_an_answered_question_and_the_log_holds_no_label() {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::Applied {
        outcome: "answered".into(),
    });
    let d = r.draft(1);

    r.go(&d);

    let lines: Vec<_> = r
        .lines_of_log()
        .into_iter()
        .filter(|l| l.action_id == d.id)
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.kind == ActivityKind::AnsweredQuestion
                && l.result == Some(ActState::Answered)),
        "{lines:?}"
    );
    let raw = serde_json::to_string(&lines).unwrap();
    assert!(!raw.contains("SQLite"), "no option text in the log: {raw}");
    assert!(
        !raw.contains(QUESTION),
        "no question text in the log: {raw}"
    );
}

#[test]
fn a_refused_answer_is_logged_as_a_refused_action_with_its_reason() {
    let r = rig();
    r.held_other(TOOL_USE_ID);
    r.result_of_broker(DeviceAnswerResult::NotAQuestion);
    let d = r.draft(1);

    r.go(&d);

    let lines: Vec<_> = r
        .lines_of_log()
        .into_iter()
        .filter(|l| l.action_id == d.id)
        .collect();
    assert!(
        lines.iter().any(|l| l.kind == ActivityKind::RefusedAction
            && l.reason == Some(ActRefusal::NotAnswerable)),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .all(|l| l.reason != Some(ActRefusal::FocusClosed)),
        "the Device activity line says not_answerable, never focus_closed: {lines:?}"
    );
    let raw = serde_json::to_string(&lines).unwrap();
    assert!(raw.contains("not_answerable"), "{raw}");
    assert!(!raw.contains("focus_closed"), "{raw}");
}

// ── a card answered twice through this daemon (the first still queued) ───────

fn open_card(r: &Rig) {
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
}

/// The other option of the card: "Postgres", at index 0.
fn the_other_option(mut d: Draft) -> Draft {
    d.option_index = 0;
    d.label = "Postgres".into();
    d
}

#[test]
fn two_devices_answering_one_card_while_the_session_is_busy_the_second_is_told_answered_elsewhere_by_the_first(
) {
    let mut r = rig();
    open_card(&r);
    let first = r.card_only(1);
    r.go(&first);
    r.fire(&first, DeviceOutcome::Queued);
    let second = the_other_option(r.card_only_from_device2(2));

    r.go(&second);

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some(DEVICE_NAME.into()),
            Some("SQLite".into())
        ),
        "told who got in first and what they chose"
    );
    assert_eq!(sent_texts(&r), ["SQLite"], "only the first answer is sent");

    // The late answer does not disturb the first one's own ending.
    r.fire(&first, DeviceOutcome::Delivered);
    assert_eq!(
        r.last(),
        (
            ActState::Answered,
            None,
            Some(DEVICE_NAME.into()),
            Some("SQLite".into())
        )
    );
    // And once it is delivered it still stands against a third answer.
    r.clock.advance(std::time::Duration::from_secs(3));
    let third = the_other_option(r.card_only_from_device2(3));
    r.go(&third);
    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some(DEVICE_NAME.into()),
            Some("SQLite".into())
        )
    );
    assert_eq!(sent_texts(&r), ["SQLite"]);
}

#[test]
fn the_same_device_answering_a_card_twice_under_two_action_ids_is_sent_once() {
    let mut r = rig();
    open_card(&r);
    let first = r.card_only(1);
    r.go(&first);
    r.fire(&first, DeviceOutcome::Queued);
    r.clock.advance(std::time::Duration::from_secs(3));
    let again = the_other_option(r.card_only(2));

    r.go(&again);

    assert_eq!(
        r.last(),
        (
            ActState::AnsweredElsewhere,
            None,
            Some(DEVICE_NAME.into()),
            Some("SQLite".into())
        )
    );
    assert_eq!(sent_texts(&r), ["SQLite"]);
}

#[test]
fn a_first_answer_that_did_not_go_in_frees_the_card_for_the_next() {
    for outcome in [
        DeviceOutcome::TakenBack,
        DeviceOutcome::StoppedOnHost,
        DeviceOutcome::SessionEnded,
    ] {
        let mut r = rig();
        open_card(&r);
        let first = r.card_only(1);
        r.go(&first);
        r.fire(&first, DeviceOutcome::Queued);
        r.fire(&first, outcome);
        let second = the_other_option(r.card_only_from_device2(2));

        r.go(&second);

        assert_eq!(
            sent_texts(&r),
            ["SQLite", "Postgres"],
            "{outcome:?}: the second answer goes in"
        );
        assert_eq!(r.last().0, ActState::Received, "{outcome:?}");
    }
}

#[test]
fn a_first_answer_the_session_refused_frees_the_card_for_the_next() {
    let r = rig();
    open_card(&r);
    *r.target.send_fails.lock().unwrap() = true;
    r.go(&r.card_only(1));
    assert_eq!(r.last(), refused(ActRefusal::SessionEnded));
    *r.target.send_fails.lock().unwrap() = false;
    let second = the_other_option(r.card_only_from_device2(2));

    r.go(&second);

    assert_eq!(sent_texts(&r), ["SQLite", "Postgres"]);
    assert_eq!(r.last().0, ActState::Received);
}

#[test]
fn a_queued_first_answer_is_remembered_however_long_it_waits_and_forgotten_with_its_record() {
    let mut r = rig();
    open_card(&r);
    let first = r.card_only(1);
    r.go(&first);
    r.fire(&first, DeviceOutcome::Queued);

    // Half an hour behind a long turn: it has no last word, so it still stands.
    r.clock.advance(std::time::Duration::from_secs(30 * 60));
    let second = the_other_option(r.card_only_from_device2(2));
    r.go(&second);
    assert_eq!(r.last().0, ActState::AnsweredElsewhere);
    assert_eq!(sent_texts(&r), ["SQLite"]);

    // Delivered, and its record forgotten after ten minutes: from then on the
    // transcript is what answers (the fake's card shows no later turn).
    r.fire(&first, DeviceOutcome::Delivered);
    r.clock.advance(std::time::Duration::from_secs(10 * 60 + 1));
    let third = the_other_option(r.card_only_from_device2(3));
    r.go(&third);
    assert_eq!(
        sent_texts(&r),
        ["SQLite", "Postgres"],
        "nothing is remembered past the record it points at"
    );
}

// ── answers spend the message allowance ───────────────────────────────────────

#[test]
fn a_second_answer_within_2_s_from_the_same_device_is_refused_rate_limited_and_another_device_is_not(
) {
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.card(TURN, 1, &["Postgres", "SQLite"], false, None);
    r.result_of_broker(applied_answered());
    r.go(&r.draft(1));
    assert_eq!(r.last().0, ActState::Answered);

    let mut quick = r.draft(2);
    quick.block_index = 1;
    r.go(&quick);
    assert_eq!(r.last(), refused(ActRefusal::RateLimited));
    assert_eq!(
        broker_calls(&r).len(),
        1,
        "the refused answer reached no one"
    );

    let mut other_device = r.draft(3);
    other_device.device = DEVICE2;
    r.go(&other_device);
    assert_eq!(r.last().0, ActState::Answered, "its own allowance");

    r.clock.advance(std::time::Duration::from_secs(2));
    let mut later = r.draft(4);
    later.block_index = 1;
    r.go(&later);
    assert_eq!(r.last().0, ActState::Answered, "2 s after the last");
}

// ── the per-focus switch survives a restart ───────────────────────────────────

#[test]
fn a_focus_the_mac_switched_off_stays_off_after_a_restart_and_an_answer_there_is_refused_focus_closed(
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("acceptances.json");
    {
        let mut store = AcceptanceStore::load(&path).unwrap();
        store.set_focus_gate(TAG, false).unwrap();
    } // the daemon stops
    let restarted = AcceptanceStore::load(&path).unwrap();
    assert!(!restarted.device_gate(TAG), "still switched off");
    assert!(restarted.device_gate("another-focus"), "others untouched");

    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    r.result_of_broker(applied_answered());
    *r.target.gate_store.lock().unwrap() = Some(restarted);

    r.go(&r.draft(1));

    assert_eq!(r.told(), vec![refused(ActRefusal::FocusClosed)]);
    assert!(r.target.calls().is_empty(), "{:?}", r.target.calls());

    // Switched back on, and that is kept across the next restart too.
    {
        let mut store = r.target.gate_store.lock().unwrap();
        store.as_mut().unwrap().set_focus_gate(TAG, true).unwrap();
    }
    let reopened = AcceptanceStore::load(&path).unwrap();
    assert!(reopened.device_gate(TAG));
}

// ── control characters in the ids an answer's body is built from ─────────────

const CONTROLS: [&str; 7] = ["\n", "\r", "\t", "\u{7}", "\u{1b}", "\u{7f}", "\u{85}"];

#[test]
fn an_answer_whose_tool_use_id_or_turn_id_holds_a_control_character_is_refused_malformed_though_correctly_signed(
) {
    for control in CONTROLS {
        for place in ["start", "middle", "end"] {
            let with = |base: &str| match place {
                "start" => format!("{control}{base}"),
                "middle" => format!("{base}{control}{base}"),
                _ => format!("{base}{control}"),
            };
            for field in ["tool_use_id", "turn_id"] {
                let r = rig();
                r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
                r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
                r.result_of_broker(applied_answered());
                let mut d = r.draft(1);
                if field == "tool_use_id" {
                    d.tool_use_id = Some(with("toolu_q1"));
                } else {
                    d.turn_id = with("t4");
                }

                r.go(&d);

                assert_eq!(
                    r.last(),
                    refused(ActRefusal::Malformed),
                    "{field} with {control:?} at the {place}: the signature is good, the field is not"
                );
                assert!(
                    r.target.calls().is_empty(),
                    "{field} {control:?}: nothing was asked or sent"
                );
            }
        }
    }
}

// ── what a re-sent action is told ─────────────────────────────────────────────

#[test]
fn a_re_sent_answer_names_who_and_what_only_in_an_answers_own_states() {
    // Answered elsewhere: who and what are given again.
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::AlreadyAnswered {
        by: Some("Okafor iPad".into()),
        choice: Some("Postgres".into()),
    });
    let d = r.draft(1);
    r.go(&d);
    let first = r.last();
    r.go(&d);
    assert_eq!(r.last(), first);
    assert_eq!(
        first,
        (
            ActState::AnsweredElsewhere,
            None,
            Some("Okafor iPad".into()),
            Some("Postgres".into())
        )
    );

    // Received: the device's own pick is not "the choice" yet.
    let r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    let d = r.card_only(1);
    r.go(&d);
    r.go(&d);
    assert_eq!(r.last(), (ActState::Received, None, None, None));

    // Queued: still no choice.
    let mut r = rig();
    r.card(TURN, 0, &["Postgres", "SQLite"], false, None);
    let d = r.card_only(1);
    r.go(&d);
    r.fire(&d, DeviceOutcome::Queued);
    r.go(&d);
    assert_eq!(r.last(), (ActState::Queued, None, None, None));

    // Refused: the reason, and no choice.
    let r = rig();
    r.held_question(TOOL_USE_ID, &["Postgres", "SQLite"]);
    r.result_of_broker(DeviceAnswerResult::InvalidAnswer);
    let d = r.draft(1);
    r.go(&d);
    r.go(&d);
    assert_eq!(r.last(), refused(ActRefusal::Malformed));
}
