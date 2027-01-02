//! What a voice summary (`POST /v1/voice/summary`, `docs/device-voice.md`) may
//! take from a device's waiting list: closed facts only.
//!
//! **No free text.** Never a prompt, a question, a command, a PR title, a
//! request id, an `item_ref` or a session tag as something to say. The two join
//! keys ([`VoiceWaitingItem::join`]) exist only so the builder can look up an
//! already-redacted name in the device's own view; they are never serialised.

use chrono::{DateTime, Utc};

use crate::mother::MotherJob;
use crate::push::items::{reason_of, Detail, ItemKey, MotherReason, Waiting};
use crate::push::wire::{AgentClass, PushKind};

/// A device's waiting list as a voice answer reads it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VoiceWaiting {
    pub items: Vec<VoiceWaitingItem>,
    /// The number `push_waiting.badge` carries to this device now.
    pub badge: u32,
    /// Approvals the device could answer but its host withholds because the
    /// focus is sensitive: not in `items` or the badge, one per focus.
    pub withheld_sensitive_approvals: usize,
    /// Every contributing host's review queue has been fetched and its latest
    /// fetch worked. When false the reviews may be missing or out of date.
    pub reviews_current: bool,
}

/// One waiting item, reduced.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceWaitingItem {
    pub kind: PushKind,
    /// The host label as the push engine knows it.
    pub host: String,
    /// The asking agent (a decision or an approval).
    pub agent: Option<AgentClass>,
    pub since: Option<DateTime<Utc>>,
    /// An approval item: how many requests the focus holds.
    pub approvals: u32,
    /// A Mother item: the code of why it waits (`user`, `cost_cap`, ... or
    /// `needs_you`).
    pub reason: Option<&'static str>,
    /// Join key only: a Mother job's id, or an approval's focus tag.
    pub join: Option<String>,
    /// The item sits on a sensitive focus (the sensitive registry): a voice
    /// answer counts it as private, with no host and no agent.
    pub sensitive: bool,
}

impl VoiceWaitingItem {
    pub fn of(w: &Waiting) -> Self {
        let (agent, approvals, reason) = match &w.detail {
            Detail::Approval { agent, count, .. } => (Some(*agent), *count, None),
            Detail::Decision { agent, .. } => (Some(*agent), 0, None),
            Detail::Mother { reason, .. } => (None, 0, Some(reason_code(*reason))),
            Detail::Attention => (None, 0, Some("needs_you")),
            Detail::Review { .. } => (None, 0, None),
        };
        let join = match &w.key {
            ItemKey::Mother { job_id, .. } | ItemKey::Attention { job_id, .. } => {
                Some(job_id.clone())
            }
            ItemKey::Approval { tag, .. } => Some(tag.clone()),
            ItemKey::Decision { .. } | ItemKey::Review { .. } => None,
        };
        Self {
            kind: w.kind(),
            host: w.host.clone(),
            agent,
            since: w.start,
            approvals,
            reason,
            join,
            sensitive: false,
        }
    }
}

/// The paused-reason / activity key (`tests/fixtures/push-vocab/reason_phrases.json`)
/// a Mother reason stands for.
fn reason_code(reason: MotherReason) -> &'static str {
    match reason {
        MotherReason::Asked => "user",
        MotherReason::BlockedAfterReview => "adherence_blocked",
        MotherReason::HeldAfterFailure => "operator_hold",
        MotherReason::SpendCap => "cost_cap",
        MotherReason::PipelineBlocked => "pipeline_blocked",
        MotherReason::NeedsYou => "needs_you",
    }
}

/// The code a Mother job's hold reads as: [`VoiceWaitingItem::reason`] for a
/// job in the device's own view.
pub fn mother_reason_code(job: &MotherJob) -> &'static str {
    reason_code(reason_of(job))
}
