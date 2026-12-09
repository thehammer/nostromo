//! What a routed attach tells an Act device beyond the transcript: where each
//! of the focus's questions stands, which tool-permission prompts wait on the
//! Mac (and how they ended), and whether the focus takes device messages.
//!
//! Everything here is a read-only projection of what the daemon already knows
//! (the transcript, the approval broker's held requests and recent endings, the
//! per-focus switch). There is no verb that changes a stall: the device is told
//! "Waiting for approval on <host>" and later "Approved/Denied on <host>", and
//! that is all. [`project`] is pure; [`AttachView`] keeps what was last sent so
//! only changes go out.

use std::collections::HashMap;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use crate::approvals::broker::{is_answerable_question, stall_subject, EndingSummary};
use crate::approvals::questions;
use crate::approvals::wire::ApprovalRequestWire;
use crate::ipc::protocol::{QuestionState, ServerMsg, StallState};
use crate::ipc::stream_json::{Turn, TurnBlock};

/// The key prefix of a card in [`project`]'s frames.
const CARD_KEY: &str = "c:";

/// How many of the newest turns are looked at for questions.
pub const QUESTION_TURNS: usize = 20;

/// What the projection reads.
pub struct ViewInput<'a> {
    pub tag: &'a str,
    /// The newest turns of the focus, oldest first.
    pub turns: &'a [Turn],
    /// The focus's held approval requests.
    pub held: &'a [ApprovalRequestWire],
    /// How the focus's held requests recently ended.
    pub endings: &'a [EndingSummary],
    /// Does the focus take device messages right now?
    pub gate_open: bool,
    /// This Mac's own name, for an answer typed on the Mac.
    pub host_name: &'a str,
    /// Set only for an attach that asked for approval cards (`approval_cards:
    /// true`) from a device that may be shown them: the device's kind and
    /// where [`device_approval_gate`](crate::ipc::uplink) put the focus.
    /// `None`: exactly the frames an older app is sent.
    pub cards: Option<CardsInput>,
}

/// What an attach that asked for approval cards adds to the projection.
#[derive(Debug, Clone, Copy)]
pub struct CardsInput {
    pub device_kind: crate::ipc::devices::DeviceKind,
    pub gate: crate::approvals::device::ApprovalsGate,
}

/// `base64url(SHA-256(request_id))`, first 16 characters: the stall's id. The
/// request id itself is never sent.
pub fn stall_id(request_id: &str) -> String {
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(request_id.as_bytes()));
    digest[..16].to_string()
}

/// The frames that describe `input` now, each under a key that names what it
/// is about (so a change to one replaces its earlier value).
pub fn project(input: &ViewInput<'_>) -> Vec<(String, ServerMsg)> {
    let mut frames = Vec::new();
    let tag = input.tag.to_string();

    for wire in input.held.iter().filter(|w| !is_answerable_question(w)) {
        let (tool, target) = stall_subject(wire);
        let id = stall_id(&wire.request_id);
        frames.push((
            format!("s:{id}"),
            ServerMsg::SessionApprovalStall {
                tag: tag.clone(),
                host: None,
                stall_id: id,
                tool,
                target,
                state: StallState::Waiting,
            },
        ));
    }
    for done in input.endings.iter().filter(|e| !e.question) {
        let id = stall_id(&done.request_id);
        let state = if done.outcome.starts_with("allowed") || done.outcome == "answered" {
            StallState::Approved
        } else {
            StallState::Denied
        };
        frames.push((
            format!("s:{id}"),
            ServerMsg::SessionApprovalStall {
                tag: tag.clone(),
                host: None,
                stall_id: id,
                tool: done.tool.clone(),
                target: done.target.clone(),
                state,
            },
        ));
    }

    // Cards: only for an attach that asked, and only while the gate is open.
    if let Some(cards) = input
        .cards
        .filter(|c| c.gate == crate::approvals::device::ApprovalsGate::Open)
    {
        for wire in input.held.iter().filter(|w| !is_answerable_question(w)) {
            let card = crate::approvals::device::card_for(cards.device_kind, wire);
            frames.push((
                format!("{CARD_KEY}{}", card.card_id),
                ServerMsg::SessionApprovalCard {
                    tag: tag.clone(),
                    host: None,
                    card,
                },
            ));
        }
    }

    let first = input.turns.len().saturating_sub(QUESTION_TURNS);
    for (turn_index, turn) in input.turns.iter().enumerate().skip(first) {
        for (block_index, block) in turn.blocks.iter().enumerate() {
            let TurnBlock::AskQuestion {
                options,
                multi_select,
                tool_use_id,
                ..
            } = block
            else {
                continue;
            };
            let state = question_state(
                input,
                turn_index,
                options.iter().map(|o| o.label.as_str()),
                *multi_select,
                tool_use_id.as_deref(),
            );
            frames.push((
                format!("q:{}:{block_index}", turn.id),
                ServerMsg::SessionQuestionState {
                    tag: tag.clone(),
                    host: None,
                    tool_use_id: tool_use_id.clone(),
                    turn_id: turn.id.clone(),
                    block_index: block_index as u32,
                    state,
                },
            ));
        }
    }

    frames.push((
        "gate".to_string(),
        ServerMsg::SessionDeviceGate {
            tag,
            host: None,
            open: input.gate_open,
            approvals: input.cards.map(|c| c.gate),
            images: Some(super::images::ImageLimitsWire::current()),
        },
    ));
    frames
}

/// Where the question in turn `turn_index` stands.
fn question_state<'a>(
    input: &ViewInput<'_>,
    turn_index: usize,
    options: impl Iterator<Item = &'a str> + Clone,
    multi_select: bool,
    tool_use_id: Option<&str>,
) -> QuestionState {
    if let Some(id) = tool_use_id {
        // A held request (the Mac's own approval form has it).
        if let Some(wire) = input.held.iter().find(|w| w.tool_use_id == id) {
            return QuestionState::Open {
                answerable: device_answerable(wire),
            };
        }
        // Ended: answered (by whom, and what), or closed without an answer.
        if let Some(done) = input
            .endings
            .iter()
            .rev()
            .find(|e| e.tool_use_id.as_deref() == Some(id))
        {
            return if done.outcome == "answered" {
                QuestionState::Answered {
                    by: done
                        .by
                        .clone()
                        .unwrap_or_else(|| input.host_name.to_string()),
                    choice: done.choice.clone(),
                }
            } else {
                QuestionState::Closed
            };
        }
    }
    if let Some(answer) = answered_by_later_turn(input, turn_index, options) {
        return answer;
    }
    // The tool call finished (its result is in): nobody can answer it now.
    if let Some(id) = tool_use_id {
        if has_result(input.turns, id) {
            return QuestionState::Closed;
        }
    }
    QuestionState::Open {
        answerable: !multi_select,
    }
}

/// May a device answer this held request: an `AskUserQuestion` of exactly one
/// single-select question?
fn device_answerable(wire: &ApprovalRequestWire) -> bool {
    is_answerable_question(wire)
        && questions::parse_questions(&wire.input)
            .is_some_and(|q| q.len() == 1 && !q[0].multi_select)
}

/// The first user turn after `turn_index` is the answer to a card nobody held:
/// who sent it (a device by name, else this Mac) and, when it is exactly one
/// option's label, what.
fn answered_by_later_turn<'a>(
    input: &ViewInput<'_>,
    turn_index: usize,
    mut options: impl Iterator<Item = &'a str> + Clone,
) -> Option<QuestionState> {
    let later = later_user_turn(input.turns, turn_index)?;
    let by = later
        .sent_from
        .as_ref()
        .map(|s| s.device_name.clone())
        .unwrap_or_else(|| input.host_name.to_string());
    let choice = options
        .any(|label| label == later.user_input)
        .then(|| later.user_input.clone());
    Some(QuestionState::Answered { by, choice })
}

/// The first user turn after `turn_index` that a person wrote (not a
/// terminal's delivery or a notice).
pub fn later_user_turn(turns: &[Turn], turn_index: usize) -> Option<&Turn> {
    turns
        .iter()
        .skip(turn_index + 1)
        .find(|t| t.origin.is_none() && !t.user_input.trim().is_empty())
}

/// Has the result of tool call `tool_use_id` been recorded?
pub fn has_result(turns: &[Turn], tool_use_id: &str) -> bool {
    turns.iter().flat_map(|t| t.blocks.iter()).any(
        |b| matches!(b, TurnBlock::ToolResult { tool_use_id: Some(id), .. } if id == tool_use_id),
    )
}

/// What was last sent on one attach, so only changes are sent again.
#[derive(Default)]
pub struct AttachView {
    sent: HashMap<String, String>,
    /// Card ids the forwarder withheld for good (kept while the card lasts).
    given_up: std::collections::HashSet<String>,
}

impl AttachView {
    /// The frames of `frames` that differ from what was last sent for their key.
    ///
    /// A card the projection no longer holds (the gate closed, or the stall
    /// ended) is forgotten: the device has withdrawn it, so the same card (same
    /// id, nonce and digest) is sent again when the device is next eligible
    /// while the stall is still outstanding. Without this a card withdrawn and
    /// restored looked "already sent" and never reached the device again.
    pub fn changed(&mut self, frames: Vec<(String, ServerMsg)>) -> Vec<ServerMsg> {
        let present: std::collections::HashSet<&str> =
            frames.iter().map(|(k, _)| k.as_str()).collect();
        self.sent
            .retain(|k, _| !k.starts_with(CARD_KEY) || present.contains(k.as_str()));
        self.given_up
            .retain(|id| present.contains(format!("{CARD_KEY}{id}").as_str()));
        let mut out = Vec::new();
        for (key, msg) in frames {
            let Ok(json) = serde_json::to_string(&msg) else {
                continue;
            };
            if self.sent.get(&key) != Some(&json) {
                self.sent.insert(key, json);
                out.push(msg);
            }
        }
        out
    }

    /// A card the forwarder withheld for good: it is not re-offered while it lasts.
    pub fn give_up(&mut self, card: &ServerMsg) {
        if let ServerMsg::SessionApprovalCard { card, .. } = card {
            self.given_up.insert(card.card_id.clone());
        }
    }

    pub fn is_given_up(&self, card_id: &str) -> bool {
        self.given_up.contains(card_id)
    }

    /// Forget one key, so its next value is sent again (a frame that could not be queued).
    pub fn forget(&mut self, key_of: &ServerMsg) {
        if let Some(key) = key_for(key_of) {
            self.sent.remove(&key);
        }
    }
}

/// The key [`project`] files `msg` under.
fn key_for(msg: &ServerMsg) -> Option<String> {
    match msg {
        ServerMsg::SessionApprovalStall { stall_id, .. } => Some(format!("s:{stall_id}")),
        ServerMsg::SessionQuestionState {
            turn_id,
            block_index,
            ..
        } => Some(format!("q:{turn_id}:{block_index}")),
        ServerMsg::SessionDeviceGate { .. } => Some("gate".to_string()),
        ServerMsg::SessionApprovalCard { card, .. } => Some(format!("{CARD_KEY}{}", card.card_id)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stall_id_is_sixteen_url_safe_characters_and_never_the_request_id() {
        let id = stall_id("0a1b2c3d-request");
        assert_eq!(id.len(), 16);
        assert!(id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert!(!"0a1b2c3d-request".contains(&id));
        assert_eq!(id, stall_id("0a1b2c3d-request"));
        assert_ne!(id, stall_id("0a1b2c3d-request2"));
    }

    #[test]
    fn only_a_changed_frame_is_sent_again() {
        let gate = |open| {
            (
                "gate".to_string(),
                ServerMsg::SessionDeviceGate {
                    tag: "t".into(),
                    host: None,
                    open,
                    approvals: None,
                    images: None,
                },
            )
        };
        let mut view = AttachView::default();
        assert_eq!(view.changed(vec![gate(true)]).len(), 1);
        assert!(view.changed(vec![gate(true)]).is_empty());
        assert_eq!(view.changed(vec![gate(false)]).len(), 1);
    }

    #[test]
    fn an_attach_that_did_not_ask_for_cards_is_projected_exactly_as_before() {
        // No cards input: no card, and the gate carries no `approvals`.
        let frames = project(&ViewInput {
            tag: "t",
            turns: &[],
            held: &[held_bash(
                "a0b1c2d3-e4f5-4a6b-8c7d-9e0f1a2b3c4d",
                "git push",
            )],
            endings: &[],
            gate_open: true,
            host_name: "mac-a",
            cards: None,
        });
        let keys: Vec<&str> = frames.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.iter().all(|k| !k.starts_with("c:")), "{keys:?}");
        let gate = frames.iter().find(|(k, _)| k == "gate").unwrap();
        let json = serde_json::to_value(&gate.1).unwrap();
        assert!(json.get("approvals").is_none(), "{json}");
        assert!(
            !serde_json::to_string(&frames.iter().map(|(_, m)| m).collect::<Vec<_>>())
                .unwrap()
                .contains("session_approval_card")
        );
    }

    #[test]
    fn a_card_is_projected_only_while_the_gate_is_open_keyed_by_its_card_id() {
        use crate::approvals::device::ApprovalsGate;
        let held = [held_bash(
            "a0b1c2d3-e4f5-4a6b-8c7d-9e0f1a2b3c4d",
            "git status",
        )];
        let project_with = |gate| {
            project(&ViewInput {
                tag: "t",
                turns: &[],
                held: &held,
                endings: &[],
                gate_open: true,
                host_name: "mac-a",
                cards: Some(CardsInput {
                    device_kind: DeviceKind::Iphone,
                    gate,
                }),
            })
        };
        let open = project_with(ApprovalsGate::Open);
        let card_keys: Vec<_> = open.iter().filter(|(k, _)| k.starts_with("c:")).collect();
        assert_eq!(card_keys.len(), 1);
        assert_eq!(
            card_keys[0].0,
            format!(
                "c:{}",
                crate::approvals::device::card_id("a0b1c2d3-e4f5-4a6b-8c7d-9e0f1a2b3c4d")
            )
        );
        for gate in [
            ApprovalsGate::SwitchedOff,
            ApprovalsGate::NotAccepted,
            ApprovalsGate::FocusClosed,
        ] {
            let frames = project_with(gate);
            assert!(frames.iter().all(|(k, _)| !k.starts_with("c:")), "{gate:?}");
            // The gate itself is still told.
            let json =
                serde_json::to_value(&frames.iter().find(|(k, _)| k == "gate").unwrap().1).unwrap();
            assert_eq!(json["approvals"], serde_json::to_value(gate).unwrap());
        }
        // A changed card replaces the old one under the same key.
        let mut view = AttachView::default();
        assert_eq!(view.changed(open.clone()).len(), open.len());
        assert!(view.changed(open.clone()).is_empty());
        // A card withdrawn (the gate closed) is sent again, unchanged, when the
        // gate reopens; only the card, and only while it is outstanding.
        let closed = project_with(ApprovalsGate::SwitchedOff);
        let sent = view.changed(closed);
        assert!(sent
            .iter()
            .all(|m| !matches!(m, ServerMsg::SessionApprovalCard { .. })));
        let again = view.changed(open.clone());
        let cards: Vec<_> = again
            .iter()
            .filter(|m| matches!(m, ServerMsg::SessionApprovalCard { .. }))
            .collect();
        assert_eq!(cards.len(), 1, "the withdrawn card comes back");
        let (_, original) = open.iter().find(|(k, _)| k.starts_with("c:")).unwrap();
        assert_eq!(
            serde_json::to_string(cards[0]).unwrap(),
            serde_json::to_string(original).unwrap(),
            "same card id, nonce and digest"
        );
        assert!(view.changed(open).is_empty(), "and then only once");
    }

    // ── the projection: stalls, questions and the gate ───────────────────────

    use crate::approvals::broker::EndingSummary;
    use crate::ipc::devices::DeviceKind;
    use crate::ipc::stream_json::{AskOption, SentFrom, TurnOrigin};
    use serde_json::{json, Value};

    const HOST: &str = "mac-a";
    const SECRET: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

    /// A held request as the broker would hold it.
    fn held(
        request_id: &str,
        tool_use_id: &str,
        tool_name: &str,
        input: Value,
    ) -> ApprovalRequestWire {
        let question =
            tool_name == "AskUserQuestion" && questions::parse_questions(&input).is_some();
        let mut options = vec!["allow_once", "deny", "deny_and_stop", "deny_with_note"];
        if question {
            options.push("answer_questions");
        }
        serde_json::from_value(json!({
            "request_id": request_id,
            "tag": "t",
            "tool_use_id": tool_use_id,
            "agent": { "name": "cody" },
            "tool_name": tool_name,
            "display_name": tool_name,
            "tool_kind": if tool_name == "Bash" { "bash" } else { "other" },
            "input": input,
            "display": { "lines": [], "invisible_count": 0, "non_ascii_count": 0, "unparsed": false },
            "reason": { "kind": "other", "text": "asked" },
            "flags": {
                "default_to_no": false,
                "suppress_always_allow_rule": false,
                "requires_user_interaction": question,
                "classifier_approvable": false
            },
            "options": options,
            "created_at_ms": 1,
            "deadline_at_ms": 2
        }))
        .unwrap()
    }

    fn held_bash(request_id: &str, command: &str) -> ApprovalRequestWire {
        held(
            request_id,
            &format!("toolu_{request_id}"),
            "Bash",
            json!({ "command": command }),
        )
    }

    fn question_input(multi: bool, questions: usize) -> Value {
        json!({ "questions": (0..questions).map(|i| json!({
            "question": format!("Question {i}?"),
            "header": "H",
            "multiSelect": multi,
            "options": [
                { "label": "Postgres", "description": "" },
                { "label": "SQLite", "description": "" }
            ]
        })).collect::<Vec<_>>() })
    }

    fn ended(request_id: &str, tool_name: &str, outcome: &str) -> EndingSummary {
        EndingSummary {
            request_id: request_id.into(),
            tool_use_id: Some(format!("toolu_{request_id}")),
            tool_name: tool_name.into(),
            question: tool_name == "AskUserQuestion",
            tool: tool_name.into(),
            target: if tool_name == "Bash" {
                "git".into()
            } else {
                String::new()
            },
            outcome: outcome.into(),
            by: None,
            choice: None,
        }
    }

    fn turn(id: &str, user_input: &str, blocks: Vec<TurnBlock>) -> Turn {
        Turn {
            id: id.into(),
            user_input: user_input.into(),
            timestamp: None,
            blocks,
            is_complete: true,
            origin: None,
            user_parts: vec![],
            sent_from: None,
            image_count: 0,
        }
    }

    fn card(tool_use_id: Option<&str>, multi: bool) -> TurnBlock {
        TurnBlock::AskQuestion {
            question: "Which database should we use?".into(),
            header: "DB".into(),
            options: ["Postgres", "SQLite"]
                .iter()
                .map(|l| AskOption {
                    label: (*l).into(),
                    description: String::new(),
                    recommended: false,
                })
                .collect(),
            multi_select: multi,
            tool_use_id: tool_use_id.map(str::to_owned),
        }
    }

    fn result_of(tool_use_id: &str) -> TurnBlock {
        TurnBlock::ToolResult {
            content: String::new(),
            is_error: false,
            tool_use_id: Some(tool_use_id.into()),
            ts: None,
            parent_tool_use_id: None,
        }
    }

    fn view<'a>(
        turns: &'a [Turn],
        held: &'a [ApprovalRequestWire],
        endings: &'a [EndingSummary],
        gate_open: bool,
    ) -> ViewInput<'a> {
        ViewInput {
            tag: "t",
            turns,
            held,
            endings,
            gate_open,
            host_name: HOST,
            cards: None,
        }
    }

    fn msgs(frames: Vec<(String, ServerMsg)>) -> Vec<ServerMsg> {
        frames.into_iter().map(|(_, m)| m).collect()
    }

    fn stalls(frames: &[ServerMsg]) -> Vec<(String, String, String, StallState)> {
        frames
            .iter()
            .filter_map(|m| match m {
                ServerMsg::SessionApprovalStall {
                    stall_id,
                    tool,
                    target,
                    state,
                    ..
                } => Some((stall_id.clone(), tool.clone(), target.clone(), *state)),
                _ => None,
            })
            .collect()
    }

    fn question_states(frames: &[ServerMsg]) -> Vec<(String, u32, QuestionState)> {
        frames
            .iter()
            .filter_map(|m| match m {
                ServerMsg::SessionQuestionState {
                    turn_id,
                    block_index,
                    state,
                    ..
                } => Some((turn_id.clone(), *block_index, state.clone())),
                _ => None,
            })
            .collect()
    }

    fn gate(frames: &[ServerMsg]) -> Vec<bool> {
        frames
            .iter()
            .filter_map(|m| match m {
                ServerMsg::SessionDeviceGate { open, .. } => Some(*open),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_stall_id_is_the_first_sixteen_base64url_characters_of_the_sha256_of_the_request_id() {
        // Written out here: SHA-256("abc") is ba7816bf 8f01cfea 414140de 5dae2223 ...
        // base64url of those bytes begins "ungWv48Bz-pBQUDe".
        assert_eq!(stall_id("abc"), "ungWv48Bz-pBQUDe");
    }

    #[test]
    fn a_held_non_question_request_is_a_waiting_stall_naming_the_tool_and_the_first_command_word() {
        let wire = held_bash("req-1", "git push --force origin main");

        let frames = msgs(project(&view(&[], &[wire], &[], true)));

        assert_eq!(
            stalls(&frames),
            vec![(
                stall_id("req-1"),
                "Bash".to_string(),
                "git".to_string(),
                StallState::Waiting
            )]
        );
    }

    #[test]
    fn a_stall_never_carries_the_request_id_or_anything_after_the_first_command_word() {
        let wire = held_bash(
            "req-id-that-must-not-leak",
            &format!("GITHUB_TOKEN={SECRET} git push https://u:{SECRET}@example.com/r.git"),
        );

        let frames = msgs(project(&view(&[], &[wire], &[], true)));

        let json = serde_json::to_string(&frames).unwrap();
        assert!(!json.contains("req-id-that-must-not-leak"), "{json}");
        assert!(!json.contains(SECRET), "{json}");
        assert!(!json.contains("example.com"), "{json}");
        assert_eq!(stalls(&frames)[0].2, "git");
    }

    #[test]
    fn a_file_tool_stall_names_its_path_and_an_mcp_tool_its_server_and_tool() {
        let write = held(
            "req-w",
            "toolu_w",
            "Write",
            json!({ "file_path": "/work/proj/src/lib.rs", "content": "x" }),
        );
        let mut mcp = held(
            "req-m",
            "toolu_m",
            "mcp__slack__send_message",
            json!({"text": "hi"}),
        );
        mcp.mcp = Some(crate::approvals::request::McpTool {
            server: "slack".into(),
            tool: "send_message".into(),
        });

        let frames = msgs(project(&view(&[], &[write, mcp], &[], true)));

        let got = stalls(&frames);
        assert!(
            got.iter()
                .any(|s| s.1 == "Write" && s.2 == "/work/proj/src/lib.rs"),
            "{got:?}"
        );
        assert!(got.iter().any(|s| s.2 == "slack:send_message"), "{got:?}");
    }

    #[test]
    fn a_held_question_is_not_a_stall() {
        let wire = held(
            "req-q",
            "toolu_q",
            "AskUserQuestion",
            question_input(false, 1),
        );

        let frames = msgs(project(&view(&[], &[wire], &[], true)));

        assert!(stalls(&frames).is_empty());
    }

    #[test]
    fn an_allowed_ending_is_approved_and_every_other_ending_is_denied() {
        let approved = [
            "allowed_once",
            "allowed_for_session",
            "allowed_by_session_rule",
            "allowed_always",
            "allowed_by_your_rule",
            "answered",
        ];
        let denied = [
            "denied",
            "denied_and_stopped",
            "timed_out",
            "cancelled",
            "withdrawn",
            "restart",
            "guard_blocked",
            "no_app",
        ];
        for (outcomes, want) in [
            (&approved[..], StallState::Approved),
            (&denied[..], StallState::Denied),
        ] {
            for outcome in outcomes {
                let endings = [ended("req-1", "Bash", outcome)];

                let frames = msgs(project(&view(&[], &[], &endings, true)));

                let got = stalls(&frames);
                assert_eq!(got.len(), 1, "{outcome}");
                assert_eq!(got[0].3, want, "{outcome}");
                assert_eq!(got[0].0, stall_id("req-1"), "{outcome}");
                assert_eq!((got[0].1.as_str(), got[0].2.as_str()), ("Bash", "git"));
            }
        }
    }

    #[test]
    fn a_stall_changes_in_place_from_waiting_to_its_outcome_and_a_repeat_sends_nothing() {
        let mut attach = AttachView::default();
        let wire = held_bash("req-1", "git push");

        let first = attach.changed(project(&view(&[], std::slice::from_ref(&wire), &[], true)));
        let waiting = stalls(&first);
        let repeat = attach.changed(project(&view(&[], std::slice::from_ref(&wire), &[], true)));
        let endings = [ended("req-1", "Bash", "denied")];
        let after = attach.changed(project(&view(&[], &[], &endings, true)));
        let again = attach.changed(project(&view(&[], &[], &endings, true)));

        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].3, StallState::Waiting);
        assert!(stalls(&repeat).is_empty(), "nothing changed");
        assert_eq!(stalls(&after).len(), 1);
        assert_eq!(stalls(&after)[0].3, StallState::Denied);
        assert_eq!(
            stalls(&after)[0].0,
            waiting[0].0,
            "the same stall, so the phone replaces it"
        );
        assert!(stalls(&again).is_empty());
    }

    #[test]
    fn only_changed_frames_are_sent_again_and_a_new_attach_gets_the_full_set() {
        let turns = [turn("t1", "q", vec![card(Some("toolu_q"), false)])];
        let wire = held_bash("req-1", "ls");
        let held = [wire];

        let mut first_attach = AttachView::default();
        let all = first_attach.changed(project(&view(&turns, &held, &[], true)));
        let nothing = first_attach.changed(project(&view(&turns, &held, &[], true)));
        let gate_only = first_attach.changed(project(&view(&turns, &held, &[], false)));
        let mut reconnect = AttachView::default();
        let again_in_full = reconnect.changed(project(&view(&turns, &held, &[], false)));

        assert_eq!(all.len(), 3, "a stall, a question and the gate: {all:?}");
        assert!(nothing.is_empty(), "{nothing:?}");
        assert_eq!(gate(&gate_only), [false]);
        assert_eq!(gate_only.len(), 1);
        assert_eq!(
            again_in_full.len(),
            3,
            "a reconnecting attach is told everything"
        );
    }

    #[test]
    fn the_gate_frame_says_whether_the_focus_takes_device_messages() {
        assert_eq!(gate(&msgs(project(&view(&[], &[], &[], true)))), [true]);
        assert_eq!(gate(&msgs(project(&view(&[], &[], &[], false)))), [false]);
    }

    // ── questions ────────────────────────────────────────────────────────────

    #[test]
    fn a_held_single_select_question_is_open_and_answerable() {
        let turns = [turn("t1", "ask", vec![card(Some("toolu_q"), false)])];
        let wire = held(
            "req-q",
            "toolu_q",
            "AskUserQuestion",
            question_input(false, 1),
        );

        let frames = msgs(project(&view(&turns, &[wire], &[], true)));

        assert_eq!(
            question_states(&frames),
            vec![(
                "t1".to_string(),
                0,
                QuestionState::Open { answerable: true }
            )]
        );
    }

    #[test]
    fn a_held_multi_select_or_multi_question_request_is_open_but_not_answerable() {
        for input in [question_input(true, 1), question_input(false, 2)] {
            let turns = [turn("t1", "ask", vec![card(Some("toolu_q"), false)])];
            let wire = held("req-q", "toolu_q", "AskUserQuestion", input.clone());

            let frames = msgs(project(&view(&turns, &[wire], &[], true)));

            assert_eq!(
                question_states(&frames),
                vec![(
                    "t1".to_string(),
                    0,
                    QuestionState::Open { answerable: false }
                )],
                "{input}"
            );
        }
    }

    #[test]
    fn a_question_answered_by_a_device_says_who_and_what() {
        let turns = [turn("t1", "ask", vec![card(Some("toolu_req-q"), false)])];
        let mut done = ended("req-q", "AskUserQuestion", "answered");
        done.by = Some("Rivera iPhone".into());
        done.choice = Some("SQLite".into());

        let frames = msgs(project(&view(&turns, &[], &[done], true)));

        assert_eq!(
            question_states(&frames),
            vec![(
                "t1".to_string(),
                0,
                QuestionState::Answered {
                    by: "Rivera iPhone".into(),
                    choice: Some("SQLite".into())
                }
            )]
        );
    }

    #[test]
    fn a_question_answered_on_the_mac_names_this_host() {
        let turns = [turn("t1", "ask", vec![card(Some("toolu_req-q"), false)])];
        let mut done = ended("req-q", "AskUserQuestion", "answered");
        done.choice = Some("Postgres".into());

        let frames = msgs(project(&view(&turns, &[], &[done], true)));

        assert_eq!(
            question_states(&frames)[0].2,
            QuestionState::Answered {
                by: HOST.into(),
                choice: Some("Postgres".into())
            }
        );
    }

    #[test]
    fn a_held_question_that_ended_without_an_answer_is_closed() {
        let turns = [turn("t1", "ask", vec![card(Some("toolu_req-q"), false)])];

        for outcome in ["denied", "timed_out", "cancelled", "denied_and_stopped"] {
            let done = ended("req-q", "AskUserQuestion", outcome);

            let frames = msgs(project(&view(&turns, &[], &[done], true)));

            assert_eq!(
                question_states(&frames)[0].2,
                QuestionState::Closed,
                "{outcome}"
            );
        }
    }

    #[test]
    fn a_card_nobody_answered_is_open_and_answerable_unless_it_is_multi_select() {
        let turns = [
            turn("t1", "", vec![card(None, false)]),
            turn("t2", "", vec![card(None, true)]),
        ];

        let frames = msgs(project(&view(&turns, &[], &[], true)));

        assert_eq!(
            question_states(&frames),
            vec![
                (
                    "t1".to_string(),
                    0,
                    QuestionState::Open { answerable: true }
                ),
                (
                    "t2".to_string(),
                    0,
                    QuestionState::Open { answerable: false }
                ),
            ]
        );
    }

    #[test]
    fn a_card_followed_by_a_device_message_is_answered_by_that_device_with_the_label_as_the_choice()
    {
        let mut later = turn("t2", "SQLite", vec![]);
        later.sent_from = Some(SentFrom {
            device_name: "Okafor iPad".into(),
            device_kind: DeviceKind::Iphone,
        });
        let turns = [turn("t1", "ask", vec![card(None, false)]), later];

        let frames = msgs(project(&view(&turns, &[], &[], true)));

        assert_eq!(
            question_states(&frames)[0].2,
            QuestionState::Answered {
                by: "Okafor iPad".into(),
                choice: Some("SQLite".into())
            }
        );
    }

    #[test]
    fn a_card_followed_by_a_typed_message_is_answered_on_this_mac_and_the_choice_only_when_it_is_a_label(
    ) {
        for (text, choice) in [
            ("Postgres", Some("Postgres")),
            ("postgres", None),
            ("Postgres please", None),
            ("let's decide later", None),
        ] {
            let turns = [
                turn("t1", "ask", vec![card(None, false)]),
                turn("t2", text, vec![]),
            ];

            let frames = msgs(project(&view(&turns, &[], &[], true)));

            assert_eq!(
                question_states(&frames)[0].2,
                QuestionState::Answered {
                    by: HOST.into(),
                    choice: choice.map(str::to_owned)
                },
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_blank_turn_or_a_notice_after_a_card_does_not_answer_it() {
        let mut notice = turn("t3", "followed output", vec![]);
        notice.origin = Some(TurnOrigin::InjectedContext {
            kind: "skill".into(),
            title: "x".into(),
            text: String::new(),
            truncated: false,
        });
        let turns = [
            turn("t1", "ask", vec![card(None, false)]),
            turn("t2", "   ", vec![]),
            notice,
        ];

        let frames = msgs(project(&view(&turns, &[], &[], true)));

        assert_eq!(
            question_states(&frames)[0].2,
            QuestionState::Open { answerable: true }
        );
    }

    #[test]
    fn a_question_whose_tool_call_already_has_its_result_is_closed() {
        let turns = [turn(
            "t1",
            "ask",
            vec![card(Some("toolu_q"), false), result_of("toolu_q")],
        )];

        let frames = msgs(project(&view(&turns, &[], &[], true)));

        assert_eq!(question_states(&frames)[0].2, QuestionState::Closed);
    }

    #[test]
    fn a_question_frame_names_its_turn_block_and_tool_use_id() {
        let turns = [turn(
            "t7",
            "ask",
            vec![
                TurnBlock::Text {
                    text: "words".into(),
                    parent_tool_use_id: None,
                },
                card(Some("toolu_q"), false),
            ],
        )];

        let frames = msgs(project(&view(&turns, &[], &[], true)));

        let ServerMsg::SessionQuestionState {
            tag,
            host,
            tool_use_id,
            turn_id,
            block_index,
            ..
        } = frames
            .iter()
            .find(|m| matches!(m, ServerMsg::SessionQuestionState { .. }))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(
            (tag.as_str(), turn_id.as_str(), *block_index),
            ("t", "t7", 1)
        );
        assert_eq!(tool_use_id.as_deref(), Some("toolu_q"));
        assert_eq!(
            host, &None,
            "the forwarder stamps the host, not the projection"
        );
    }

    #[test]
    fn only_the_newest_twenty_turns_are_looked_at_for_questions() {
        let mut turns = vec![turn("old", "ask", vec![card(None, false)])];
        turns.extend((0..QUESTION_TURNS).map(|i| turn(&format!("n{i}"), "chat", vec![])));
        turns.push(turn("newest", "ask", vec![card(None, false)]));

        let frames = msgs(project(&view(&turns, &[], &[], true)));

        let ids: Vec<String> = question_states(&frames).into_iter().map(|q| q.0).collect();
        assert_eq!(
            ids,
            ["newest"],
            "the one beyond twenty turns back is not reported"
        );
    }

    #[test]
    fn the_frames_serialise_with_snake_case_tags_and_no_host_until_stamped() {
        let turns = [turn("t1", "ask", vec![card(Some("toolu_q"), false)])];
        let wire = held_bash("req-1", "ls");

        let frames = msgs(project(&view(&turns, &[wire], &[], false)));

        let json: Vec<Value> = frames
            .iter()
            .map(|m| serde_json::to_value(m).unwrap())
            .collect();
        let kinds: Vec<&str> = json.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert!(kinds.contains(&"session_approval_stall"), "{kinds:?}");
        assert!(kinds.contains(&"session_question_state"), "{kinds:?}");
        assert!(kinds.contains(&"session_device_gate"), "{kinds:?}");
        assert!(json.iter().all(|v| v.get("host").is_none()), "{json:?}");
        let stall = json
            .iter()
            .find(|v| v["type"] == "session_approval_stall")
            .unwrap();
        assert_eq!(stall["state"], "waiting");
        assert_eq!(stall["tool"], "Bash");
        assert_eq!(stall["target"], "ls");
    }

    /// Every gate frame a satellite with picture support sends carries what it
    /// takes, open or closed, with or without cards: the phone offers picture
    /// controls only when it is there.
    #[test]
    fn every_gate_frame_carries_the_picture_limits() {
        use crate::approvals::device::ApprovalsGate;
        let want = super::super::images::ImageLimitsWire {
            max_images: 3,
            max_image_bytes: 1_048_576,
            max_total_bytes: 1_572_864,
            max_edge_px: 2048,
        };
        let cards = [
            None,
            Some(ApprovalsGate::Open),
            Some(ApprovalsGate::SwitchedOff),
            Some(ApprovalsGate::NotAccepted),
            Some(ApprovalsGate::FocusClosed),
        ];
        for gate_open in [true, false] {
            for gate in cards {
                let frames = project(&ViewInput {
                    tag: "t",
                    turns: &[],
                    held: &[],
                    endings: &[],
                    gate_open,
                    host_name: "mac-a",
                    cards: gate.map(|gate| CardsInput {
                        device_kind: DeviceKind::Iphone,
                        gate,
                    }),
                });
                let gates: Vec<_> = frames
                    .iter()
                    .filter_map(|(_, m)| match m {
                        ServerMsg::SessionDeviceGate { images, .. } => Some(*images),
                        _ => None,
                    })
                    .collect();
                assert_eq!(gates, [Some(want)], "open {gate_open}, cards {gate:?}");
            }
        }
    }
}
