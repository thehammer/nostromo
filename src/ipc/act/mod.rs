//! The device **Act** tier: a paired phone or iPad that a human has raised,
//! confirmed on the device with a device-held key, and had accepted on each
//! satellite it may send to.
//!
//! This module holds what every part shares: the limits, the wire types and
//! (in [`proof`]) the signature primitives. The satellite's acceptance store is
//! [`acceptances`], its executor of signed actions [`executor`] and its log
//! [`activity_log`]; the primary's router of actions is [`primary`].

pub mod acceptances;
pub mod activity_log;
pub mod attach_view;
pub mod clock;
pub mod decide;
pub mod executor;
#[cfg(test)]
mod executor_answer_tests;
#[cfg(test)]
mod executor_approve_tests;
#[cfg(test)]
mod executor_decide_tests;
#[cfg(test)]
mod executor_perri_auto_tests;
#[cfg(test)]
mod executor_perri_queue_tests;
#[cfg(test)]
mod executor_perri_tests;
#[cfg(test)]
mod executor_session_tests;
#[cfg(test)]
mod executor_tests;
pub mod image_staging;
pub mod images;
pub mod perri;
pub mod perri_queue;
pub mod primary;
#[cfg(test)]
mod primary_tests;
pub mod proof;
pub mod rules;
pub mod session;

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The Welcome feature of a primary that takes device actions: the phone
/// shows its composer only against one that has it.
pub const FEATURE_ACT: &str = "act";

/// How long a raise waits for the device's confirm before it lapses.
pub const ACT_RAISE_TTL: Duration = Duration::from_secs(10 * 60);
/// How old a signed action may be when a satellite checks it (slice 2).
pub const ACT_EXPIRY: Duration = Duration::from_secs(120);
/// How old a signed **approve** may be: an answer not delivered within a
/// minute of signing expires (the other verbs keep [`ACT_EXPIRY`]).
pub const ACT_APPROVAL_EXPIRY: Duration = Duration::from_secs(60);
/// How far in the future a signed action's timestamp may be (slice 2).
pub const ACT_FORWARD_SKEW: Duration = Duration::from_secs(10);
/// The longest text a device may send, in Unicode scalar values (slice 2).
pub const ACT_MAX_TEXT_SCALARS: usize = 8_000;
/// The longest text a device may send, in bytes (slice 2).
pub const ACT_MAX_TEXT_BYTES: usize = 32 * 1024;

/// How long a satellite and the primary remember an action id after its last
/// state, to answer a re-send without acting again.
pub const ACT_DEDUPE_TTL: Duration = Duration::from_secs(10 * 60);
/// How long the primary waits for a satellite's answer to an action.
pub const ACT_OUTSTANDING_TTL: Duration = Duration::from_secs(15 * 60);
/// How many times the primary forwards one action id again.
pub const ACT_MAX_RESENDS: u32 = 10;
/// How many ids one `DeviceActStatus` may ask about.
pub const ACT_MAX_STATUS_IDS: usize = 20;
/// Per device, across hosts: one message every 2 s (burst 1).
pub const ACT_MESSAGE_RATE: f64 = 0.5;
pub const ACT_MESSAGE_BURST: f64 = 1.0;
/// Per device, across hosts: 120 actions in any rolling hour.
pub const ACT_HOURLY_ACTIONS: usize = 120;
pub const ACT_HOUR: Duration = Duration::from_secs(3600);
/// Status reads per device: 2 a second, burst 5.
pub const ACT_STATUS_RATE: f64 = 2.0;
pub const ACT_STATUS_BURST: f64 = 5.0;

/// The longest device id, tag and action id a Device activity line holds; a
/// longer one is logged as [`OVERSIZED`], never as its content.
pub const LOG_DEVICE_ID_MAX: usize = 128;
pub const LOG_TAG_MAX: usize = 256;
pub const LOG_ACTION_ID_MAX: usize = 64;
/// What an oversized field is logged as.
pub const OVERSIZED: &str = "<oversized>";

/// A device- or peer-supplied field as it goes into a log line: control
/// characters stripped, and [`OVERSIZED`] in place of anything longer than
/// `max` characters (the content of an oversized field is never logged).
pub(crate) fn loggable(s: &str, max: usize) -> String {
    if s.len() > max.saturating_mul(4) {
        return OVERSIZED.to_string();
    }
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() > max {
        OVERSIZED.to_string()
    } else {
        clean
    }
}

/// A signed device action's proof (slice 2 attaches it to each verb).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActProof {
    pub action_id: String,
    pub created_at_ms: u64,
    /// ECDSA P-256/SHA-256, DER, base64url.
    pub sig: String,
}

/// What a device may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActTier {
    Watch,
    /// A raise is open: the device is still on View until it confirms.
    Pending,
    Act,
    /// A tier a newer daemon sends. A client that does not know it must treat
    /// the device as having no Act (never as Act).
    #[serde(other)]
    Unknown,
}

/// The tier an admin asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActTierChange {
    Act,
    Watch,
}

/// Why a device is told something changed that it did not ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActAlert {
    /// Two devices answered one raise: Act was voided.
    Contested,
    /// The raise was not confirmed in time.
    Lapsed,
    /// An alert a newer daemon sends.
    #[serde(other)]
    Unknown,
}

/// One device that holds Act, as the primary tells a personal satellite: its
/// key, which the satellite pins when its human accepts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActRosterEntry {
    pub device_id: String,
    pub name: String,
    pub kind: crate::ipc::devices::DeviceKind,
    /// base64url X9.63 point.
    pub public_key: String,
    pub key_id: String,
}

impl std::fmt::Debug for ActRosterEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActRosterEntry")
            .field("device_id", &self.device_id)
            .field("name", &self.name)
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

/// A device a satellite has accepted, and the key it pinned.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AcceptedDevice {
    pub device_id: String,
    pub key_id: String,
}

/// A roster entry as the satellite's operator sees it: the fingerprint, never
/// the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActRosterEntryView {
    pub device_id: String,
    pub name: String,
    pub kind: crate::ipc::devices::DeviceKind,
    /// What the human compares (see [`proof::fingerprint`]).
    pub fingerprint: String,
    /// The id of the key the fingerprint was made from (a hash, not secret).
    /// `DeviceActAccept` carries it back, so the satellite accepts exactly the
    /// entry the human saw, and refuses it if the key changed in between.
    pub key_id: String,
}

/// An accepted device as the satellite's operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedDeviceView {
    pub device_id: String,
    pub name: String,
    pub kind: crate::ipc::devices::DeviceKind,
    pub fingerprint: String,
    pub key_id: String,
    pub accepted_at: chrono::DateTime<chrono::Utc>,
    /// Who accepted it: `user@host` of the Mac that did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_by: Option<String>,
}

/// Where a device action stands, as the device is told (`DeviceActResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActState {
    /// The satellite recorded it and is about to act.
    Received,
    /// Waiting in the session's queue behind a turn.
    Queued,
    /// Written to the session.
    Delivered,
    /// The Mac took it back out of the queue.
    TakenBack,
    /// A Stop took effect.
    Stopped,
    /// A Stop found no turn running (or not the turn it named).
    NotRunning,
    Refused,
    /// A question's answer took effect (`DeviceActResult.by` and `.choice`
    /// say who and what).
    Answered,
    /// The question was answered first by someone else: `by` and `choice`.
    AnsweredElsewhere,
    /// Recorded as received, but the satellite stopped before it could say
    /// more; never acted on again.
    Lost,
    /// Status only: this satellite never received the id.
    Unknown,
    /// A `perri_start` started Perri's review (`run_id` names the run).
    RunStarted,
    /// A `perri_start` found a review already running (`run_id` names it).
    RunInProgress,
    /// A `session_create` made its session (`DeviceActResult.tag` names it).
    SessionStarted,
}

impl ActState {
    /// Is this the action's last word?
    pub fn is_terminal(self) -> bool {
        !matches!(
            self,
            ActState::Received | ActState::Queued | ActState::Unknown
        )
    }
}

/// Why a device action was refused. The phone maps each to its own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActRefusal {
    NotAct,
    Revoked,
    NotAccepted,
    BadProof,
    Expired,
    ClockSkew,
    RateLimited,
    HostUnreachable,
    EgressMetadata,
    /// Unknown tag, sensitive, PHI-scoped, or a host that shares no transcripts.
    FocusClosed,
    /// An answer named a held request that is not an answerable question (a
    /// tool-permission prompt, a multi-question or multi-select one). Tool
    /// permissions are decided on the host only.
    NotAnswerable,
    TooLong,
    SlashCommand,
    /// The text holds an `@` mention the Claude CLI would expand into a file,
    /// directory or resource read: those stay on the host.
    FileMention,
    /// A Stop on the host dropped the queued message before it was sent.
    StoppedOnHost,
    /// The session ended with the message still queued.
    SessionEnded,
    /// With a `lost` state: the host stopped after recording the action and
    /// before saying how it ended, so the text may have gone in. The device
    /// says "It may have reached <host>. Check there before sending again."
    MayHaveReached,
    Malformed,
    /// The Mac's "Approvals from devices" switch is off.
    ApprovalsOff,
    /// The Mac's "Decisions from devices" switch is off.
    DecisionsOff,
    /// The card id is held but its nonce or digest differ, or it was re-issued.
    RequestChanged,
    /// The request ended by the Mac's 15-minute timeout.
    TimedOut,
    /// An Allow for a Deny-only card.
    DenyOnly,
    /// No such request is held or recently ended on this Mac.
    NotPending,
    /// More pictures than a message may carry.
    TooManyImages,
    /// A picture over its byte or edge limit, or the total over its limit.
    ImageTooLarge,
    /// Not base64, not the media type's bytes, or no dimensions in its header.
    ImageUnreadable,
    /// A `perri_queue` for a primary whose Perri queue is not running; a
    /// `perri_start` or `perri_decide` for a Mac whose "Perri from devices"
    /// switch is off.
    PerriOff,
    /// A `perri_queue` for a PR that is not in the queue's ledger.
    NotFound,
    /// An unhide of a row that is waiting on its checks and has no note to clear.
    NoEffectOnChecks,
    /// Perri is not set up on that Mac (`[agents.perri]` turns her off there).
    PerriUnavailable,
    /// A Perri decision's nonce, card digest or review digest is not the
    /// current offer's.
    DecisionChanged,
    /// The PR of a Perri decision moved or left the queue.
    DecisionStale,
    /// No such open Perri decision (unknown, left, posting or ended, and not
    /// answered by someone else); a keep-on of an auto mode that is not on.
    NotOpen,
    /// Auto mode cannot be turned on at that Mac now (GitHub has not said who
    /// its token is, or the permission could not be saved).
    AutoUnavailable,
    /// The device rendered other auto-mode rules than that Mac has.
    ScopeChanged,
    /// Auto mode's current rules were never turned on at that Mac: the first
    /// time is there.
    NotConfiguredAtMac,
    /// This kind of device may not turn auto mode on or off, or start a
    /// session.
    KindNotAllowed,
    /// The Mac's "New sessions from devices" switch is off.
    SessionsOff,
    /// The agent, project, model or effort is not on offer on that Mac now.
    ChoicesChanged,
    /// The session could not be started. Nothing was left behind.
    StartFailed,
    #[serde(other)]
    Unknown,
}

impl ActRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            ActRefusal::NotAct => "not_act",
            ActRefusal::Revoked => "revoked",
            ActRefusal::NotAccepted => "not_accepted",
            ActRefusal::BadProof => "bad_proof",
            ActRefusal::Expired => "expired",
            ActRefusal::ClockSkew => "clock_skew",
            ActRefusal::RateLimited => "rate_limited",
            ActRefusal::HostUnreachable => "host_unreachable",
            ActRefusal::EgressMetadata => "egress_metadata",
            ActRefusal::FocusClosed => "focus_closed",
            ActRefusal::NotAnswerable => "not_answerable",
            ActRefusal::TooLong => "too_long",
            ActRefusal::SlashCommand => "slash_command",
            ActRefusal::FileMention => "file_mention",
            ActRefusal::StoppedOnHost => "stopped_on_host",
            ActRefusal::SessionEnded => "session_ended",
            ActRefusal::MayHaveReached => "may_have_reached",
            ActRefusal::Malformed => "malformed",
            ActRefusal::ApprovalsOff => "approvals_off",
            ActRefusal::DecisionsOff => "decisions_off",
            ActRefusal::RequestChanged => "request_changed",
            ActRefusal::TimedOut => "timed_out",
            ActRefusal::DenyOnly => "deny_only",
            ActRefusal::NotPending => "not_pending",
            ActRefusal::TooManyImages => "too_many_images",
            ActRefusal::ImageTooLarge => "image_too_large",
            ActRefusal::ImageUnreadable => "image_unreadable",
            ActRefusal::PerriOff => "perri_off",
            ActRefusal::NotFound => "not_found",
            ActRefusal::NoEffectOnChecks => "no_effect_on_checks",
            ActRefusal::PerriUnavailable => "perri_unavailable",
            ActRefusal::DecisionChanged => "decision_changed",
            ActRefusal::DecisionStale => "decision_stale",
            ActRefusal::NotOpen => "not_open",
            ActRefusal::AutoUnavailable => "auto_unavailable",
            ActRefusal::ScopeChanged => "scope_changed",
            ActRefusal::NotConfiguredAtMac => "not_configured_at_mac",
            ActRefusal::KindNotAllowed => "kind_not_allowed",
            ActRefusal::SessionsOff => "sessions_off",
            ActRefusal::ChoicesChanged => "choices_changed",
            ActRefusal::StartFailed => "start_failed",
            ActRefusal::Unknown => "unknown",
        }
    }
}

/// The `kind` word in the canonical bytes of a phone's request for a watch
/// pairing code (`DeviceActPairWatch`; body = its nonce, `host` and `tag` empty).
/// Not an [`ActKind`]: it forwards nothing to a satellite and is never logged as
/// a message action.
pub const PAIR_WATCH_WORD: &str = "pair_watch";

/// Which signed action a frame is: the `kind` in its canonical bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActKind {
    Send,
    Stop,
    Answer,
    Approve,
    Decide,
    /// Defer, ignore, hold or unhide a PR in the Perri queue. Run by the
    /// primary only.
    PerriQueue,
    /// Start Perri's review on a personal satellite.
    PerriStart,
    /// Answer one of Perri's decisions on a personal satellite.
    PerriDecide,
    /// Turn Perri's auto mode on, or keep it on, on a personal satellite. The
    /// unsigned off (`device_perri_auto_off`) is tracked under it too.
    PerriAuto,
    /// Start a session on a personal satellite (`device_act_session_create`).
    SessionCreate,
}

impl ActKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActKind::Send => "send",
            ActKind::Stop => "stop",
            ActKind::Answer => "answer",
            ActKind::Approve => "approve",
            ActKind::Decide => "decide",
            ActKind::PerriQueue => "perri_queue",
            ActKind::PerriStart => "perri_start",
            ActKind::PerriDecide => "perri_decide",
            ActKind::PerriAuto => "perri_auto",
            ActKind::SessionCreate => "session_create",
        }
    }
}

/// What a Device activity line is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    SentMessage,
    StoppedTurn,
    AnsweredQuestion,
    /// A held tool-permission prompt a device allowed once.
    ApprovedRequest,
    /// A held tool-permission prompt a device denied.
    DeniedRequest,
    /// An open decision a device answered (a choice or Dismiss). Never which.
    AnsweredDecision,
    RefusedAction,
    Status,
    /// A phone that holds Act added an Apple Watch (the watch redeemed the code
    /// the phone asked for). Closed facts only: which phone, and when.
    AddedWatch,
    /// A device that holds Act changed the Perri review queue (deferred,
    /// ignored, held or unhid a PR). The row's `op` names which; never the PR,
    /// the reason or the person.
    ChangedReviewQueue,
    /// A device started Perri's review on this Mac.
    StartedReview,
    /// A device approved a PR (or a batch) Perri proposed.
    ApprovedPr,
    /// A device posted Perri's request for changes.
    RequestedChanges,
    /// A device left Perri's decision for this Mac.
    LeftReview,
    /// Perri's auto mode was turned on (at the Mac, or by a device).
    AutoModeOn,
    /// It was kept on for another week.
    AutoModeReconfirmed,
    /// Someone turned it off.
    AutoModeOff,
    /// It turned itself off (GitHub refused, or a post's outcome is unknown).
    AutoModeTripped,
    /// It ended because nobody kept it on, or the account or rules changed.
    AutoModeLapsed,
    /// Auto mode posted a review. `focus_label` is `"<repo name> #<n>"`.
    AutoPosted,
    /// Auto mode left a PR alone because the operator wrote it.
    AutoSkippedOwnPr,
    /// A device asked to start a session. The line has the agent, the tag and
    /// how it ended; never the label, project, path or model.
    StartedSession,
}

/// One line of a Mac's Device activity log (`device-activity.jsonl`). Never
/// message text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEntry {
    pub ts: chrono::DateTime<chrono::Utc>,
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    pub host: String,
    #[serde(default)]
    pub tag: String,
    /// The focus's label, redacted and at most 80 characters. A Perri line's
    /// is built from the repo name and number (or a batch's count and words),
    /// at most 80 characters, and is not passed through the redactor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_label: Option<String>,
    pub kind: ActivityKind,
    #[serde(default)]
    pub action_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ActState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ActRefusal>,
    /// On a refusal line: how many more refusals of this device came since
    /// its last logged line and were counted here instead of one line each
    /// (a flood never evicts other lines).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub suppressed: u32,
    /// On a send's lines: how many pictures it carried and their decoded
    /// bytes in all. Never content, never a digest.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub image_count: u32,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub image_bytes: u64,
    /// On a `changed_review_queue` line (and the refusal of one that was recorded): which change (`defer`, `ignore`,
    /// `hold` or `unhide`). A closed word, never the PR, reason or person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    /// On a `started_session` line: the agent asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_is_logged_whole_up_to_its_limit_and_as_oversized_beyond_it() {
        for (max, name) in [
            (LOG_DEVICE_ID_MAX, "device id"),
            (LOG_TAG_MAX, "tag"),
            (LOG_ACTION_ID_MAX, "action id"),
        ] {
            let at = "a".repeat(max);
            let over = "a".repeat(max + 1);
            assert_eq!(loggable(&at, max), at, "{name}: {max} chars are kept");
            assert_eq!(loggable(&over, max), OVERSIZED, "{name}: {} chars", max + 1);
        }
        assert_eq!(
            (LOG_DEVICE_ID_MAX, LOG_TAG_MAX, LOG_ACTION_ID_MAX),
            (128, 256, 64)
        );
    }

    #[test]
    fn the_limit_counts_characters_not_bytes() {
        let wide = "é".repeat(LOG_DEVICE_ID_MAX);
        assert_eq!(loggable(&wide, LOG_DEVICE_ID_MAX), wide);
        let emoji = "😀".repeat(LOG_DEVICE_ID_MAX);
        assert_eq!(loggable(&emoji, LOG_DEVICE_ID_MAX), emoji);
        let emoji = "😀".repeat(LOG_DEVICE_ID_MAX + 1);
        assert_eq!(loggable(&emoji, LOG_DEVICE_ID_MAX), OVERSIZED);
    }

    #[test]
    fn control_characters_are_stripped_and_do_not_count_toward_the_limit() {
        assert_eq!(loggable("dev\n1\r\u{7}\u{1b}x", 128), "dev1x");
        let padded = format!("{}{}", "\n".repeat(300), "a".repeat(128));
        assert_eq!(loggable(&padded, 128), "a".repeat(128));
        let over = format!("\n{}", "a".repeat(129));
        assert_eq!(loggable(&over, 128), OVERSIZED);
    }

    #[test]
    fn a_huge_field_is_never_logged_as_its_content() {
        let huge = "SECRET".repeat(1_000_000);
        for max in [LOG_DEVICE_ID_MAX, LOG_TAG_MAX, LOG_ACTION_ID_MAX] {
            assert_eq!(loggable(&huge, max), OVERSIZED);
        }
        assert_eq!(loggable("", 64), "");
    }
}
