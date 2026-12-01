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
    turns.iter().flat_map(|t| t.blocks.iter()).any(|b| {
        matches!(b, TurnBlock::ToolResult { tool_use_id: Some(id), .. } if id == tool_use_id)
    })
}

/// What was last sent on one attach, so only changes are sent again.
#[derive(Default)]
pub struct AttachView {
    sent: HashMap<String, String>,
}

impl AttachView {
    /// The frames of `frames` that differ from what was last sent for their key.
    pub fn changed(&mut self, frames: Vec<(String, ServerMsg)>) -> Vec<ServerMsg> {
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
                },
            )
        };
        let mut view = AttachView::default();
        assert_eq!(view.changed(vec![gate(true)]).len(), 1);
        assert!(view.changed(vec![gate(true)]).is_empty());
        assert_eq!(view.changed(vec![gate(false)]).len(), 1);
    }
}
