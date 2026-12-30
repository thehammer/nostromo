//! Perri from devices: the pure parts of the signed verbs
//! (`docs/perri-from-devices.md`).
//!
//! `perri_start` starts Perri's standard review on a personal satellite; its
//! body is the fixed word `"perri_start"` (the verb names nothing else: no PR,
//! agent, prompt or merge). `perri_decide` answers one open decision; its body
//! is `"{decision_id}\n{card_digest}\n{review_digest}\n{answer}\n{nonce}"`.
//! `perri_auto` turns Perri's auto mode on or keeps it on
//! (`docs/perri-auto-mode.md`); its body is `"{op}\n{scope_digest}"`. All are
//! signed with tag `"perri"`.
//!
//! The gate these verbs, the review read and the projection's `gate` share is
//! `uplink::device_perri_gate`; its answer is [`PerriGate`].

use crate::approvals::device::is_b64url;
use crate::data::perri_decisions::{valid_id, Answer};
use crate::perri_auto::AutoOp;

/// The `tag` the Perri verbs are signed for: they are about no session.
pub const PERRI_TAG: &str = "perri";

/// The body a `perri_start` signs.
pub const PERRI_START_BODY: &str = "perri_start";

/// What a `DeviceActPerriDecide` names.
#[derive(Debug, Clone, Copy)]
pub struct PerriDecideBody<'a> {
    pub decision_id: &'a str,
    pub card_digest: &'a str,
    pub review_digest: &'a str,
    pub nonce: &'a str,
    pub answer: Answer,
}

/// The bytes a `perri_decide`'s body hash covers; `None` for an answer this
/// build does not know (never signed, `malformed`).
pub fn perri_decide_body(b: &PerriDecideBody<'_>) -> Option<String> {
    if b.answer == Answer::Unknown {
        return None;
    }
    Some(format!(
        "{}\n{}\n{}\n{}\n{}",
        b.decision_id,
        b.card_digest,
        b.review_digest,
        b.answer.as_str(),
        b.nonce
    ))
}

/// The shape checks made before the signature: a 22-character decision id
/// and nonce, 43-character digests (all base64url), and a known answer.
pub fn perri_decide_shape_ok(b: &PerriDecideBody<'_>) -> bool {
    valid_id(b.decision_id)
        && is_b64url(b.nonce, 22)
        && is_b64url(b.card_digest, 43)
        && is_b64url(b.review_digest, 43)
        && b.answer != Answer::Unknown
}

/// What a `DeviceActPerriAuto` names.
#[derive(Debug, Clone, Copy)]
pub struct PerriAutoBody<'a> {
    pub op: AutoOp,
    pub scope_digest: &'a str,
    /// The frame held a field this verb does not have: `malformed`, since the
    /// signature does not cover it.
    pub has_extra: bool,
}

/// The bytes a `perri_auto`'s body hash covers; `None` for an op this build does
/// not know.
pub fn perri_auto_body(b: &PerriAutoBody<'_>) -> Option<String> {
    (b.op != AutoOp::Unknown).then(|| format!("{}\n{}", b.op.as_str(), b.scope_digest))
}

/// A known op, a 43-character digest and nothing else.
pub fn perri_auto_shape_ok(b: &PerriAutoBody<'_>) -> bool {
    b.op != AutoOp::Unknown && is_b64url(b.scope_digest, 43) && !b.has_extra
}

/// Where a device stands with this Mac's Perri, in the order
/// `device_perri_gate` decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerriGate {
    /// The device may start a review, answer a decision and read its text.
    Open,
    /// This satellite is not personal.
    NotPersonal,
    /// The Mac's "Perri from devices" switch is off (`perri_off`).
    SwitchedOff,
    /// Perri is not set up here (`perri_unavailable`).
    Unavailable,
    /// Perri's focus is sensitive on this Mac (the raw registry): nothing of
    /// her work leaves it (`focus_closed`).
    FocusClosed,
    /// The device is not accepted here now under its current key.
    NotAccepted,
}

impl PerriGate {
    /// The refusal a verb is told, `None` when open.
    pub fn refusal(self) -> Option<super::ActRefusal> {
        use super::ActRefusal;
        match self {
            PerriGate::Open => None,
            PerriGate::NotPersonal => Some(ActRefusal::EgressMetadata),
            PerriGate::SwitchedOff => Some(ActRefusal::PerriOff),
            PerriGate::Unavailable => Some(ActRefusal::PerriUnavailable),
            PerriGate::FocusClosed => Some(ActRefusal::FocusClosed),
            PerriGate::NotAccepted => Some(ActRefusal::NotAccepted),
        }
    }
}

/// What starting a review came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerriStartResult {
    /// The run was accepted (`queued`): its preflight and session follow.
    Started { run_id: String },
    /// A run is already queued or running.
    InProgress { run_id: String },
    /// Perri is not set up here, or the run could not be saved.
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const N: &str = "BBBBBBBBBBBBBBBBBBBBBB";
    const DIG: &str = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";

    fn body(answer: Answer) -> PerriDecideBody<'static> {
        PerriDecideBody {
            decision_id: D,
            card_digest: DIG,
            review_digest: DIG,
            nonce: N,
            answer,
        }
    }

    #[test]
    fn the_decide_body_is_its_five_fields_on_five_lines() {
        assert_eq!(
            perri_decide_body(&body(Answer::RequestChanges)).unwrap(),
            format!("{D}\n{DIG}\n{DIG}\nrequest_changes\n{N}")
        );
        assert_eq!(perri_decide_body(&body(Answer::Unknown)), None);
    }

    #[test]
    fn the_shape_needs_every_field_in_its_form_and_a_known_answer() {
        assert!(perri_decide_shape_ok(&body(Answer::Leave)));
        assert!(!perri_decide_shape_ok(&body(Answer::Unknown)));
        let mut b = body(Answer::Approve);
        b.nonce = "short";
        assert!(!perri_decide_shape_ok(&b));
        let mut b = body(Answer::Approve);
        b.card_digest = "x\ny";
        assert!(!perri_decide_shape_ok(&b));
    }
}
