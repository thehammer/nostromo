//! A device's signed change to the Perri queue (`perri_queue`): the pure parts.
//!
//! The signed body, its shape, the bounds on its content (the daemon's own
//! [`validate`], never a copy), and the words each queue refusal is told to the
//! device in (`docs/device-approvals.md`, "`perri_queue`").
//!
//! The body is
//! `"{op}\n{repo}\n{number}\n{until or -}\n{flags}\n{b64url sha256(reason)}\n{b64url sha256(deferred_to)}"`.
//! `flags` is `resurface_on_new_head` then `until_head_changes`, each `0` or `1`
//! (an absent flag is its default, `1`). The reason and `deferred_to` are signed
//! as digests, so what is signed stays one line however the reason is written.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::ActRefusal;
use crate::data::perri_curation::handle::{QueueOp, QueueOpError};
use crate::data::perri_curation::validate;
use crate::ipc::protocol::PerriQueueVerb;

/// The `tag` a `perri_queue` is signed for: it is about no session.
pub const PERRI_QUEUE_TAG: &str = "perri";

/// The longest `until` a device may send (an RFC 3339 instant is 35).
const MAX_UNTIL_BYTES: usize = 64;

/// What a `DeviceActPerriQueue` names.
#[derive(Debug, Clone, Copy)]
pub struct PerriQueueBody<'a> {
    pub op: PerriQueueVerb,
    pub repo: &'a str,
    pub number: u64,
    pub reason: Option<&'a str>,
    pub deferred_to: Option<&'a str>,
    pub until: Option<&'a str>,
    pub resurface_on_new_head: Option<bool>,
    pub until_head_changes: Option<bool>,
}

impl PerriQueueBody<'_> {
    /// The verb as a closed word (also the activity row's `op`).
    pub fn op_word(&self) -> Option<&'static str> {
        op_word(self.op)
    }
}

/// The closed word of a verb; `None` for one this build does not know.
pub fn op_word(op: PerriQueueVerb) -> Option<&'static str> {
    match op {
        PerriQueueVerb::Defer => Some("defer"),
        PerriQueueVerb::Ignore => Some("ignore"),
        PerriQueueVerb::Hold => Some("hold"),
        PerriQueueVerb::Unhide => Some("unhide"),
        PerriQueueVerb::Unknown => None,
    }
}

/// The closed word of a logged `op`, or `None`: nothing else is ever kept.
pub fn closed_op(word: &str) -> Option<&'static str> {
    ["defer", "ignore", "hold", "unhide"]
        .into_iter()
        .find(|w| *w == word)
}

fn digest(text: Option<&str>) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.unwrap_or_default().as_bytes()))
}

fn bit(flag: Option<bool>) -> char {
    if flag.unwrap_or(true) {
        '1'
    } else {
        '0'
    }
}

/// The bytes the body hash covers; `None` for a verb this build does not know.
pub fn perri_queue_body(b: &PerriQueueBody<'_>) -> Option<String> {
    Some(format!(
        "{}\n{}\n{}\n{}\n{}{}\n{}\n{}",
        b.op_word()?,
        b.repo,
        b.number,
        b.until.unwrap_or("-"),
        bit(b.resurface_on_new_head),
        bit(b.until_head_changes),
        digest(b.reason),
        digest(b.deferred_to),
    ))
}

/// The shape checks made before the signature: a known verb, a plausible PR,
/// a line-safe `until`, and only the arguments the verb takes. Never the
/// content of a reason (that is [`validate_content`], after the signature).
pub fn shape_ok(b: &PerriQueueBody<'_>) -> bool {
    let takes_reason = matches!(
        b.op,
        PerriQueueVerb::Defer | PerriQueueVerb::Ignore | PerriQueueVerb::Hold
    );
    let takes_until = takes_reason;
    b.op_word().is_some()
        && validate::pr(b.repo, b.number).is_ok()
        && b.until.is_none_or(|u| {
            takes_until
                && !u.is_empty()
                && u.len() <= MAX_UNTIL_BYTES
                && !u.chars().any(char::is_control)
        })
        && (b.reason.is_some() == takes_reason)
        && (b.deferred_to.is_none() || b.op == PerriQueueVerb::Defer)
        && (b.resurface_on_new_head.is_none() || b.op == PerriQueueVerb::Defer)
        && (b.until_head_changes.is_none() || b.op == PerriQueueVerb::Ignore)
}

/// The op the body asks for, once its content passed [`validate_content`].
pub fn queue_op(b: &PerriQueueBody<'_>) -> Option<QueueOp> {
    let (repo, number) = (b.repo.to_owned(), b.number);
    let reason = b.reason.map(str::to_owned);
    let until = b.until.map(str::to_owned);
    Some(match b.op {
        PerriQueueVerb::Defer => QueueOp::Defer {
            repo,
            number,
            reason: reason?,
            deferred_to: b.deferred_to.map(str::to_owned),
            until,
            resurface_on_new_head: b.resurface_on_new_head,
        },
        PerriQueueVerb::Ignore => QueueOp::Ignore {
            repo,
            number,
            reason: reason?,
            until,
            until_head_changes: b.until_head_changes,
        },
        PerriQueueVerb::Hold => QueueOp::Hold {
            repo,
            number,
            reason: reason?,
            until,
        },
        PerriQueueVerb::Unhide => QueueOp::Unhide { repo, number },
        PerriQueueVerb::Unknown => return None,
    })
}

/// The bounds on what the body writes, by the daemon's own validator: the
/// reason, `deferred_to` and the PR. (`until` is judged against the clock when
/// the op is applied.) A reason over its length is `too_long`; anything else
/// out of bounds is `malformed`.
pub fn validate_content(b: &PerriQueueBody<'_>) -> Result<(), ActRefusal> {
    let refusal = |e: QueueOpError| match e {
        QueueOpError::InvalidArgs("reason_too_long") => ActRefusal::TooLong,
        _ => ActRefusal::Malformed,
    };
    validate::pr(b.repo, b.number).map_err(refusal)?;
    if let Some(reason) = b.reason {
        validate::reason(reason).map_err(refusal)?;
    }
    if let Some(to) = b.deferred_to {
        validate::deferred_to(to).map_err(refusal)?;
    }
    Ok(())
}

/// What a refusal of the queue is told to the device as.
pub fn refusal_of(e: QueueOpError) -> ActRefusal {
    match e {
        QueueOpError::InvalidArgs("reason_too_long") => ActRefusal::TooLong,
        QueueOpError::InvalidArgs(_) => ActRefusal::Malformed,
        QueueOpError::NotFound | QueueOpError::HeadUnknown => ActRefusal::NotFound,
        QueueOpError::NoEffectOnChecks => ActRefusal::NoEffectOnChecks,
        // Not written: the same as a queue that is not running.
        QueueOpError::NotSaved | QueueOpError::PerriOff => ActRefusal::PerriOff,
        // The states live on the primary and only it runs this.
        QueueOpError::PrimaryUnreachable | QueueOpError::NotOnThisMac => {
            ActRefusal::HostUnreachable
        }
    }
}

/// The name a device's change is recorded under: one line, nothing a person
/// cannot see, at most 64 scalars.
pub fn actor_label(device_name: &str) -> String {
    use crate::approvals::device::is_hidden_char;
    device_name
        .chars()
        .filter(|c| !c.is_control() && !is_hidden_char(*c))
        .take(64)
        .collect()
}
