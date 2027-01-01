//! The primary's side of satellite mode: which satellites are connected, what
//! the primary accepts from them, and the reads it routes down to them.
//!
//! The primary treats a satellite as possibly compromised. Everything here is
//! enforced on the primary and does not rely on the satellite's own filters:
//!
//! * [`ingest_from_satellite`] is the only path from a satellite's `publish`
//!   frame to the primary's broadcast channel. A frame is admitted only when
//!   it is one of the host-carrying variants, its `host` is exactly the
//!   record's name, it is never one of the administrative or local-only
//!   variants, and it has the shape its egress profile allows.
//! * [`Router::route`] forwards only the six read verbs, only to a `personal`
//!   satellite, under an opaque request id the satellite cannot choose.
//! * [`Router::accept_routed_reply`] takes a satellite's answer only for an
//!   outstanding id issued to that same host, with a variant the verb allows,
//!   and delivers it to the requesting connection alone.
//!
//! Nothing here logs frame content.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use rand::RngCore;
use tokio::sync::{broadcast, mpsc::UnboundedSender, oneshot};
use tracing::{debug, warn};

use super::chat_safe;
use super::devices::Egress;
use super::peer::{
    classify_server_msg, is_uplink_metadata_shape, outbound_for_personal_host, PeerTrust,
    SensitiveTags, ServerClass,
};
use super::protocol::{AttachRefusal, ClientMsg, HostInfo, HostUnavailableReason, ServerMsg};
use super::uplink_wire::UplinkFrame;

mod perri_routing;
mod sessions_routing;
mod visual_routing;

pub use perri_routing::{review_withheld as perri_review_withheld, PerriReadAsk};
pub use sessions_routing::{closed_options, OptionsAsk};
pub use visual_routing::{ShowAsk, ShowRoute};

/// Outstanding routed requests one requesting connection may hold. Smaller than
/// the per-host cap so one connection cannot take all of a host's slots.
pub const MAX_OUTSTANDING_PER_REQUESTER: usize = 8;
/// Outstanding routed requests one host may hold, across requesters.
pub const MAX_OUTSTANDING_PER_HOST: usize = 32;
/// How long a single-answer request waits for its reply.
const SINGLE_ANSWER_TTL: Duration = Duration::from_secs(10);
/// How long a Show waits for its picture: the phone gives up at the same time.
pub const VISUAL_SHOW_TTL: Duration = Duration::from_secs(15);
/// How many recent `show_id`s the primary remembers, to refuse a replay.
const RECENT_SHOWS_MAX: usize = 1024;
/// How long a `show_id` is remembered.
const RECENT_SHOWS_TTL: Duration = Duration::from_secs(15 * 60);
/// The largest picture an offer can promise (W2): what a Show is checked
/// against before it is routed.
const VISUAL_WORST_CASE_BYTES: u64 = crate::visuals::MAX_DELIVERED_BYTES as u64;
/// Routed attaches one requesting connection may start per second, sustained.
/// An attach opens a live subscription on a satellite and costs it a snapshot,
/// so a phone that loops on attach is slowed rather than served.
pub const ATTACH_RATE: f64 = 0.5;
/// The most attaches one connection may start at once before the rate bites.
pub const ATTACH_BURST: f64 = 5.0;

// ── what a satellite is, as the primary knows it ──────────────────────────────

/// The registry record behind an uplink: the primary's own view, never what
/// the `Hello` claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SatelliteRecord {
    pub name: String,
    pub egress: Egress,
}

// ── the six routable read verbs ───────────────────────────────────────────────

/// A read the primary may route to a satellite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    SessionList,
    FocusList,
    SessionModelGet,
    ActivitySnapshot,
    SessionAttach,
    SessionDetach,
    /// A paired device's Show of an offered picture (agent visuals): one
    /// request, one answer, bound to the device and the picture.
    VisualShow,
    /// An accepted Act device's read of one Perri decision's review text: one
    /// request, one answer, to that connection alone.
    PerriReviewRead,
    /// An accepted Act device's read of what a new session can be started
    /// with: one request, one answer, to that connection alone.
    NewSessionOptions,
}

fn verb_of(msg: &ClientMsg) -> Option<Verb> {
    Some(match msg {
        ClientMsg::SessionList { .. } => Verb::SessionList,
        ClientMsg::FocusList { .. } => Verb::FocusList,
        ClientMsg::SessionModelGet { .. } => Verb::SessionModelGet,
        ClientMsg::ActivitySnapshotRequest { .. } => Verb::ActivitySnapshot,
        ClientMsg::SessionAttach { .. } => Verb::SessionAttach,
        ClientMsg::SessionDetach { .. } => Verb::SessionDetach,
        ClientMsg::VisualShow { .. } => Verb::VisualShow,
        _ => return None,
    })
}

/// The host a routable read names, or `None` for this daemon (and for every
/// other message).
pub fn client_host(msg: &ClientMsg) -> Option<&str> {
    match msg {
        ClientMsg::SessionList { host }
        | ClientMsg::FocusList { host }
        | ClientMsg::SessionModelGet { host, .. }
        | ClientMsg::ActivitySnapshotRequest { host, .. }
        | ClientMsg::SessionAttach { host, .. }
        | ClientMsg::SessionDetach { host, .. } => host.as_deref(),
        // A Show names a host too, but it is never a generic routed read: it
        // is answered by `visual_relay::handle` and routed by
        // `Router::route_visual_show` alone.
        _ => None,
    }
}

fn without_host(msg: ClientMsg) -> ClientMsg {
    match msg {
        ClientMsg::SessionList { .. } => ClientMsg::SessionList { host: None },
        ClientMsg::FocusList { .. } => ClientMsg::FocusList { host: None },
        ClientMsg::SessionModelGet { tag, .. } => ClientMsg::SessionModelGet { tag, host: None },
        ClientMsg::ActivitySnapshotRequest { tag, .. } => {
            ClientMsg::ActivitySnapshotRequest { tag, host: None }
        }
        ClientMsg::SessionAttach {
            tag,
            approval_cards,
            ..
        } => ClientMsg::SessionAttach {
            tag,
            host: None,
            approval_cards,
        },
        ClientMsg::SessionDetach { tag, .. } => ClientMsg::SessionDetach { tag, host: None },
        ClientMsg::VisualShow {
            tag,
            visual_id,
            show_id,
            ..
        } => ClientMsg::VisualShow {
            host: None,
            tag,
            visual_id,
            show_id,
        },
        other => other,
    }
}

/// The refusal a routed read gets because of who asked, before it is routed.
/// A routed transcript (`session_attach`) goes to the operator's own devices
/// only: a local peer or a paired device. An unauthenticated TCP peer is
/// refused, with the same typed refusal as any focus that stays on its host.
/// The one place this is decided; `route` itself never looks at trust.
pub fn refusal_for_trust(trust: PeerTrust, msg: &ClientMsg) -> Option<ServerMsg> {
    let ClientMsg::SessionAttach { tag, host, .. } = msg else {
        return None;
    };
    (trust == PeerTrust::Tcp).then(|| ServerMsg::SessionAttachRefused {
        tag: tag.clone(),
        host: host.clone(),
        reason: AttachRefusal::StaysOnHost,
        kept: None,
    })
}

fn tag_of(msg: &ClientMsg) -> Option<&str> {
    match msg {
        ClientMsg::SessionModelGet { tag, .. }
        | ClientMsg::ActivitySnapshotRequest { tag, .. }
        | ClientMsg::SessionAttach { tag, .. }
        | ClientMsg::SessionDetach { tag, .. }
        | ClientMsg::VisualShow { tag, .. } => Some(tag),
        _ => None,
    }
}

// ── the `host` field on a ServerMsg ───────────────────────────────────────────

/// `Some(host)` when the variant carries a `host` field (the inner `Option` is
/// that field's value), `None` when it has none. The variants that have one
/// are exactly the ones a satellite may publish or answer a routed read with;
/// the reply-only ones are listed in `NEVER_FROM_SATELLITE`.
pub fn server_msg_host(msg: &ServerMsg) -> Option<Option<&str>> {
    Some(match msg {
        ServerMsg::MotherJobs { host, .. }
        | ServerMsg::SessionTurns { host, .. }
        | ServerMsg::SessionTurnDelta { host, .. }
        | ServerMsg::SessionTurnOrigin { host, .. }
        | ServerMsg::SessionAttachRefused { host, .. }
        | ServerMsg::PerriState { host, .. }
        | ServerMsg::SessionState { host, .. }
        | ServerMsg::SessionBridge { host, .. }
        | ServerMsg::SessionQuestionState { host, .. }
        | ServerMsg::SessionApprovalStall { host, .. }
        | ServerMsg::SessionDeviceGate { host, .. }
        | ServerMsg::SessionApprovalCard { host, .. }
        | ServerMsg::SessionListResp { host, .. }
        | ServerMsg::FocusListResp { host, .. }
        | ServerMsg::FocusRegistryUpdated { host, .. }
        | ServerMsg::FocusCreated { host, .. }
        | ServerMsg::DecisionRequest { host, .. }
        | ServerMsg::DeviceDecisionCard { host, .. }
        | ServerMsg::VisualData { host, .. }
        | ServerMsg::VisualUnavailable { host, .. }
        | ServerMsg::DecisionResolved { host, .. }
        | ServerMsg::ApprovalPending { host, .. }
        | ServerMsg::TrackerSummary { host, .. }
        | ServerMsg::PerriDeviceState { host, .. }
        | ServerMsg::ChangesDeviceState { host, .. }
        | ServerMsg::PerriAutoStatus { host, .. }
        | ServerMsg::DeviceSessionsCard { host, .. }
        | ServerMsg::NewSessionOptions { host, .. }
        | ServerMsg::PerriReviewText { host, .. } => host.as_deref(),
        ServerMsg::MotherStatusline(status) => status.host.as_deref(),
        ServerMsg::Activity(event) => event.host.as_deref(),
        _ => return None,
    })
}

/// What a frame says about which focus it concerns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgTag<'a> {
    /// The frame is about this one focus.
    Tag(&'a str),
    /// It names no single focus: daemon-wide state, an administrative frame,
    /// or a list carrying many focuses (a list is filtered entry by entry).
    Untagged,
    /// A focus-scoped frame that carries no tag on this occurrence. A filter
    /// must treat it as unclassifiable and fail closed.
    Missing,
}

/// The focus tag a frame is about, decided per variant. The match is
/// exhaustive on purpose: a new `ServerMsg` variant does not compile until it
/// is classified here, so a new focus-scoped frame cannot skip a tag-based
/// egress or reply check (a JSON `"tag"` key lookup misses `Activity`, whose
/// tag is `focus_tag`).
pub fn server_msg_tag(msg: &ServerMsg) -> MsgTag<'_> {
    fn opt(t: &Option<String>) -> MsgTag<'_> {
        t.as_deref().map_or(MsgTag::Missing, MsgTag::Tag)
    }
    match msg {
        ServerMsg::PerriState { tag, .. }
        | ServerMsg::SessionSpawned { tag, .. }
        | ServerMsg::SessionTurns { tag, .. }
        | ServerMsg::SessionTurnDelta { tag, .. }
        | ServerMsg::SessionTurnOrigin { tag, .. }
        | ServerMsg::SessionAttachRefused { tag, .. }
        | ServerMsg::SessionState { tag, .. }
        | ServerMsg::SessionBridge { tag, .. }
        | ServerMsg::SessionQuestionState { tag, .. }
        | ServerMsg::SessionApprovalStall { tag, .. }
        | ServerMsg::SessionDeviceGate { tag, .. }
        | ServerMsg::SessionApprovalCard { tag, .. }
        | ServerMsg::SessionExited { tag, .. }
        | ServerMsg::SessionDown { tag, .. }
        | ServerMsg::SessionSummaryUpdate { tag, .. }
        | ServerMsg::FocusLayout { tag, .. }
        | ServerMsg::PaneContent { tag, .. }
        | ServerMsg::DecisionRequest { tag, .. }
        | ServerMsg::DeviceDecisionCard { tag, .. }
        | ServerMsg::VisualData { tag, .. }
        | ServerMsg::VisualUnavailable { tag, .. }
        | ServerMsg::DecisionResolved { tag, .. }
        | ServerMsg::ApprovalRequest { tag, .. }
        | ServerMsg::ApprovalPreview { tag, .. }
        | ServerMsg::ApprovalResolved { tag, .. }
        | ServerMsg::ApprovalSessionRules { tag, .. }
        | ServerMsg::ApprovalPending { tag, .. }
        | ServerMsg::ApprovalGuardBlocked { tag, .. }
        | ServerMsg::PaneActionResult { tag, .. }
        | ServerMsg::Notification { tag, .. }
        | ServerMsg::ActivitySnapshot { tag, .. }
        | ServerMsg::SessionQueue { tag, .. }
        | ServerMsg::SessionQueueResult { tag, .. }
        | ServerMsg::SessionQueueReturned { tag, .. }
        | ServerMsg::SessionTasks { tag, .. }
        | ServerMsg::SessionTaskDetail { tag, .. }
        | ServerMsg::SessionCommands { tag, .. }
        | ServerMsg::ConversationResumeFailed { tag, .. }
        | ServerMsg::SessionTaskStopResult { tag, .. }
        | ServerMsg::SessionMcpResult { tag, .. }
        | ServerMsg::SessionTaskOutputResult { tag, .. }
        | ServerMsg::TrackerBoard { tag, .. }
        | ServerMsg::TrackerEditResult { tag, .. }
        | ServerMsg::TrackerSummary { tag, .. } => MsgTag::Tag(tag),
        ServerMsg::TerminalStagingList { owner_tag, .. } => MsgTag::Tag(owner_tag),
        ServerMsg::ConversationResumeResult { tag, .. }
        | ServerMsg::RemoteShellConfirmRequest { tag, .. } => opt(tag),
        ServerMsg::Activity(event) => opt(&event.focus_tag),
        // LocalOnly, and pinned by a source scan to appear only as `{ .. }`:
        // never forwarded, and unclassifiable here.
        ServerMsg::SessionPermissionRequest { .. } => MsgTag::Missing,
        ServerMsg::SessionModelState(state) => MsgTag::Tag(&state.tag),
        ServerMsg::TerminalState { terminal } => MsgTag::Tag(&terminal.tag),
        ServerMsg::TerminalClosed(closed) => MsgTag::Tag(&closed.tag),
        // Many focuses (or none): judged entry by entry by the filter.
        ServerMsg::MotherJobs { .. }
        | ServerMsg::SessionListResp { .. }
        | ServerMsg::FocusListResp { .. }
        | ServerMsg::FocusRegistryUpdated { .. }
        | ServerMsg::FocusCreated { .. }
        | ServerMsg::MotherNoticeState { .. }
        | ServerMsg::MotherStatusline(_)
        | ServerMsg::MotherAwaitDetected(_) => MsgTag::Untagged,
        // Daemon-wide, administrative or bookkeeping: no focus.
        ServerMsg::Welcome { .. }
        | ServerMsg::TeriState { .. }
        | ServerMsg::FredState { .. }
        | ServerMsg::SlackState { .. }
        | ServerMsg::SlackConversation { .. }
        | ServerMsg::SlackResult { .. }
        | ServerMsg::FredArchiveResult { .. }
        | ServerMsg::Pong
        | ServerMsg::Error { .. }
        | ServerMsg::MotherPeek { .. }
        | ServerMsg::ApprovalsSnapshot { .. }
        | ServerMsg::ApprovalRules { .. }
        | ServerMsg::ApprovalsLogPage { .. }
        | ServerMsg::ApprovalsLogDetail { .. }
        | ServerMsg::ApprovalsLogRefused { .. }
        | ServerMsg::ApprovalAnswerRefused { .. }
        | ServerMsg::ClaudeLoginState { .. }
        | ServerMsg::SessionAutostartState { .. }
        | ServerMsg::ActivityHealth { .. }
        | ServerMsg::WorkSourceStatus { .. }
        | ServerMsg::WorkSnapshot { .. }
        | ServerMsg::TeriPicks { .. }
        | ServerMsg::WorkDetail { .. }
        | ServerMsg::StandupState { .. }
        | ServerMsg::StandupDay { .. }
        | ServerMsg::WorkSendPreview { .. }
        | ServerMsg::WorkSendResult { .. }
        | ServerMsg::Withheld { .. }
        | ServerMsg::ModelCatalog { .. }
        | ServerMsg::ModelDefaults { .. }
        | ServerMsg::ModelRequestResult { .. }
        | ServerMsg::ConversationHistory { .. }
        | ServerMsg::ConversationHistoryChanged { .. }
        | ServerMsg::TerminalList { .. }
        | ServerMsg::TerminalReplay { .. }
        | ServerMsg::TerminalOutput { .. }
        | ServerMsg::TerminalRefused { .. }
        | ServerMsg::TerminalRemoteSummary { .. }
        | ServerMsg::CommandOffers { .. }
        | ServerMsg::RunCommandStarted { .. }
        | ServerMsg::RunCommandOutput { .. }
        | ServerMsg::RunCommandFinished { .. }
        | ServerMsg::RunCommandRefused { .. }
        | ServerMsg::RunCommandSnapshotBegin { .. }
        | ServerMsg::RunCommandSnapshotRun { .. }
        | ServerMsg::RunCommandSnapshotEnd { .. }
        | ServerMsg::RunCommandRunError { .. }
        | ServerMsg::RemoteShellTargets { .. }
        | ServerMsg::RemoteShellResolved { .. }
        | ServerMsg::EnvTunnelConfirmRequest { .. }
        | ServerMsg::EnvTunnelResolved { .. }
        | ServerMsg::EnvTunnelOpened { .. }
        | ServerMsg::EnvTunnelRefused { .. }
        | ServerMsg::EnvTunnelList { .. }
        | ServerMsg::EnvPolicyPreview { .. }
        | ServerMsg::EnvPolicyState { .. }
        | ServerMsg::EnvTunnelUnsanctioned { .. }
        | ServerMsg::DaemonReconnected
        | ServerMsg::AuthoredPrPreview { .. }
        | ServerMsg::AuthoredPrNotifyResult { .. }
        | ServerMsg::AuthoredPrStartSessionResult { .. }
        | ServerMsg::AuthoredPrLinkResult { .. }
        | ServerMsg::AuthoredPrMarkHandledResult { .. }
        | ServerMsg::AuthoredPrMergeResult { .. }
        | ServerMsg::PerriQueueActResult { .. }
        | ServerMsg::PerriQueueHistoryResp { .. }
        | ServerMsg::PerriHiddenSync { .. }
        | ServerMsg::PerriHiddenWriteResult { .. }
        | ServerMsg::PerriHiddenHistoryResp { .. }
        | ServerMsg::AuthoredPrs { .. }
        | ServerMsg::PairOffer { .. }
        | ServerMsg::Paired { .. }
        | ServerMsg::DeviceTokenRotated { .. }
        | ServerMsg::PairRefused { .. }
        | ServerMsg::Unauthorized { .. }
        | ServerMsg::DeviceUnpaired
        | ServerMsg::PushSentLog { .. }
        | ServerMsg::PushWaiting { .. }
        | ServerMsg::PushDetail { .. }
        | ServerMsg::PushStatus(_)
        | ServerMsg::PushAdmin { .. }
        | ServerMsg::PushAdminTestResult { .. }
        | ServerMsg::DevicePairing { .. }
        | ServerMsg::DevicePairOutcome { .. }
        | ServerMsg::DeviceTvRequestsResp { .. }
        | ServerMsg::DeviceTvApproveResp { .. }
        | ServerMsg::DeviceTvProfileResp { .. }
        | ServerMsg::DeviceTvRequestsChanged { .. }
        | ServerMsg::Devices { .. }
        | ServerMsg::DeviceRevoked { .. }
        | ServerMsg::DeviceRenamed { .. }
        | ServerMsg::DeviceAdminError { .. }
        | ServerMsg::DeviceActOffer { .. }
        | ServerMsg::DeviceActState { .. }
        | ServerMsg::DeviceActRoster { .. }
        | ServerMsg::DeviceActAcceptances { .. }
        | ServerMsg::DeviceActResult { .. }
        | ServerMsg::DeviceWatchPairing { .. }
        | ServerMsg::DeviceActAudit { .. }
        | ServerMsg::DeviceActivity { .. }
        | ServerMsg::FocusDevicePresence { .. }
        | ServerMsg::FocusDeviceGates { .. }
        | ServerMsg::DeviceApprovalsState { .. }
        | ServerMsg::DeviceDecisionsState { .. }
        | ServerMsg::PerriDecisions { .. }
        | ServerMsg::PerriDecisionAnswerResult { .. }
        | ServerMsg::PerriRunStartResult { .. }
        | ServerMsg::PerriRunState { .. }
        | ServerMsg::DevicePerriState { .. }
        | ServerMsg::DeviceSessionsState { .. }
        // Neither names a focus.
        | ServerMsg::DeviceSessionsCard { .. }
        | ServerMsg::NewSessionOptions { .. }
        | ServerMsg::PerriAutoState { .. }
        | ServerMsg::PerriAutoLogRows { .. }
        // A Mac's auto-mode status card names no focus and holds no text.
        | ServerMsg::PerriAutoStatus { .. }
        // Perri's device projection and a drafted review's text name no focus:
        // the satellite withholds both when its `perri` tag is sensitive.
        | ServerMsg::PerriDeviceState { .. }
        | ServerMsg::ChangesDeviceState { .. }
        | ServerMsg::PerriReviewText { .. }
        | ServerMsg::DeviceSharingResult { .. }
        | ServerMsg::DeviceSharingState { .. }
        | ServerMsg::Hosts { .. }
        | ServerMsg::HostUnavailable { .. }
        | ServerMsg::Gap { .. }
        | ServerMsg::DeviceAdminLevel { .. }
        | ServerMsg::KeepAwakeState { .. }
        | ServerMsg::UplinkSecurityState { .. }
        | ServerMsg::ClientDiagnosticsResult { .. }
        | ServerMsg::ClientDiagnosticsResp { .. } => MsgTag::Untagged,
    }
}

fn msg_type(msg: &ServerMsg) -> String {
    serde_json::to_value(msg)
        .ok()
        .and_then(|v| v.get("type").and_then(|t| t.as_str().map(String::from)))
        .unwrap_or_else(|| "unknown".to_string())
}

/// Variants that never come from a satellite, whatever its egress, named so a
/// later `host` field on one of them cannot open it.
const NEVER_FROM_SATELLITE: &[&str] = &[
    "hosts",
    "host_unavailable",
    "welcome",
    "pong",
    "error",
    "mother_peek",
    "mother_await_detected",
    "pair_offer",
    "paired",
    "pair_refused",
    "unauthorized",
    "device_unpaired",
    // Replies to one paired device; never state a satellite publishes.
    "device_act_offer",
    "device_act_state",
    // A satellite's answer to a device action travels only as an `act_reply`,
    // judged by the primary's action router; a satellite never publishes one.
    "device_act_result",
    // Transcripts and attach refusals answer a routed read; they are never
    // state a satellite publishes.
    "session_turns",
    "session_turn_delta",
    "session_turn_origin",
    "session_attach_refused",
    // The Act tier's attach frames (a question's state, a tool-permission
    // stall, the per-focus switch): replies to one routed attach, read-only,
    // never state a satellite publishes.
    "session_question_state",
    "session_approval_stall",
    "session_device_gate",
    // A held tool-permission prompt in full: a reply to one routed attach, to
    // one Act device; never state a satellite publishes.
    "session_approval_card",
    // A work satellite's decision in full: its own carrier (`act_reply`), to
    // the primary's memory and to Act devices only.
    "device_decision_card",
];

/// The administrative classes and the named list. Applied to what a satellite
/// *publishes*; a reply is held to its verb table and the network filter
/// instead (see `accept_routed_reply`).
fn never_from_satellite(msg: &ServerMsg) -> bool {
    if matches!(
        classify_server_msg(msg),
        ServerClass::LocalOnly
            | ServerClass::Admin
            | ServerClass::SatelliteControl
            | ServerClass::ActCard(_)
            | ServerClass::ActText
    ) {
        return true;
    }
    NEVER_FROM_SATELLITE.contains(&msg_type(msg).as_str())
}

fn unchanged_by_tcp_outbound(msg: &ServerMsg, tags: &SensitiveTags) -> bool {
    let Some(after) = outbound_for_personal_host(msg.clone(), tags) else {
        return false;
    };
    match (serde_json::to_value(msg), serde_json::to_value(&after)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

// ── ingest ────────────────────────────────────────────────────────────────────

/// Why a published frame was not admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestDrop {
    /// Not one of the host-carrying variants.
    NotHostCarrying,
    /// An administrative, local-only or bookkeeping variant.
    NeverFromSatellite,
    /// The `host` is not exactly the record's name (absent included).
    WrongHost,
    /// A `work` satellite's frame is not in the metadata shape.
    Shape,
    /// A `personal` satellite's frame would be changed by the network filter.
    Egress,
    /// An `approval_pending`'s push facts are inconsistent (a fact without
    /// `devices_may_answer`, or `devices_may_answer` with nothing held) or a
    /// repository or owner is not in its shape.
    ApprovalFacts,
    /// A `decision_request`'s facts are inconsistent: `devices_may_answer`
    /// together with `stays_on_host`, or `you_may_answer` (the primary's alone),
    /// (a work host's `devices_may_answer` is allowed: it carries only the two
    /// closed facts, and the text travels as `device_decision_card`).
    DecisionFacts,
}

/// The push facts a satellite may stamp on `approval_pending` (device
/// approvals slice 2), split off the frame.
struct PushFacts {
    devices_may_answer: bool,
    agent_class: Option<crate::push::wire::AgentClass>,
    repo: Option<String>,
    repo_owner: Option<String>,
}

impl PushFacts {
    /// Facts only with `devices_may_answer`, `devices_may_answer` only with a
    /// request held, and a repository and owner only in the shapes a
    /// notification may show.
    fn consistent(&self, count: u32) -> bool {
        let facts = self.agent_class.is_some() || self.repo.is_some() || self.repo_owner.is_some();
        (self.devices_may_answer || !facts)
            && (!self.devices_may_answer || count > 0)
            && self
                .repo
                .as_deref()
                .is_none_or(crate::push::vocab::valid_repo_name)
            && self
                .repo_owner
                .as_deref()
                .is_none_or(crate::push::owner::valid_owner)
    }
}

/// `msg` without its push facts, and the facts (`None` for any other frame).
fn split_push_facts(msg: ServerMsg) -> (ServerMsg, Option<(u32, PushFacts)>) {
    match msg {
        ServerMsg::ApprovalPending {
            tag,
            count,
            host,
            devices_may_answer,
            agent_class,
            repo,
            repo_owner,
        } => (
            ServerMsg::ApprovalPending {
                tag,
                count,
                host,
                devices_may_answer: false,
                agent_class: None,
                repo: None,
                repo_owner: None,
            },
            Some((
                count,
                PushFacts {
                    devices_may_answer,
                    agent_class,
                    repo,
                    repo_owner,
                },
            )),
        ),
        other => (other, None),
    }
}

/// What a satellite may stamp on a `decision_request`: `devices_may_answer`
/// (split off the frame like the approval facts: no peer is sent it).
/// `you_may_answer` is the primary's alone, so any a satellite sets is carried
/// here to be refused.
struct DecisionFacts {
    devices_may_answer: bool,
    stays_on_host: bool,
    you_may_answer: bool,
}

impl DecisionFacts {
    /// Never `you_may_answer`, and never `devices_may_answer` with a content
    /// that keeps the decision on its Mac.
    fn consistent(&self) -> bool {
        !self.you_may_answer && !(self.devices_may_answer && self.stays_on_host)
    }
}

/// `msg` without a decision request's `devices_may_answer`, and the facts.
fn split_decision_facts(msg: ServerMsg) -> (ServerMsg, Option<DecisionFacts>) {
    match msg {
        ServerMsg::DecisionRequest {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            context_pane_id,
            host,
            deadline,
            agent_class,
            operator_presence,
            repo,
            repo_owner,
            devices_may_answer,
            stays_on_host,
            you_may_answer,
        } => {
            let facts = DecisionFacts {
                devices_may_answer,
                stays_on_host: stays_on_host.is_some(),
                you_may_answer,
            };
            (
                ServerMsg::DecisionRequest {
                    tag,
                    request_id,
                    prompt,
                    detail,
                    choices,
                    context_pane_id,
                    host,
                    deadline,
                    agent_class,
                    operator_presence,
                    repo,
                    repo_owner,
                    devices_may_answer: false,
                    stays_on_host,
                    you_may_answer: false,
                },
                Some(facts),
            )
        }
        other => (other, None),
    }
}

/// A device's name as a satellite reports it in `decision_resolved.by_device`,
/// redacted again here (the primary trusts no satellite's text): control and
/// format characters stripped, and dropped when empty or longer than 64
/// characters.
pub(crate) fn redact_by_device(name: &str) -> Option<String> {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control() && !crate::approvals::device::is_hidden_char(*c))
        .collect();
    (!clean.is_empty() && clean.chars().count() <= 64).then_some(clean)
}

/// `msg` with a resolved decision's `by_device` redacted again.
fn with_redacted_by_device(msg: ServerMsg) -> ServerMsg {
    match msg {
        ServerMsg::DecisionResolved {
            tag,
            request_id,
            resolution,
            choice_id,
            host,
            by_device,
        } => ServerMsg::DecisionResolved {
            tag,
            request_id,
            resolution,
            choice_id,
            host,
            by_device: by_device.as_deref().and_then(redact_by_device),
        },
        other => other,
    }
}

/// An admitted `decision_request` with the host's `devices_may_answer` back on it.
fn with_devices_may_answer(mut msg: ServerMsg) -> ServerMsg {
    if let ServerMsg::DecisionRequest {
        devices_may_answer, ..
    } = &mut msg
    {
        *devices_may_answer = true;
    }
    msg
}

/// Put the push facts back on an admitted `approval_pending`.
fn with_push_facts(msg: ServerMsg, facts: PushFacts) -> ServerMsg {
    match msg {
        ServerMsg::ApprovalPending {
            tag, count, host, ..
        } => ServerMsg::ApprovalPending {
            tag,
            count,
            host,
            devices_may_answer: facts.devices_may_answer,
            agent_class: facts.agent_class,
            repo: facts.repo,
            repo_owner: facts.repo_owner,
        },
        other => other,
    }
}

/// The one path from a satellite's `publish` frame to the primary's broadcast
/// channel. `Ok` is the frame to broadcast; it is the frame the satellite sent
/// (the primary never rewrites it, so what it forwards is what it checked).
pub fn ingest_from_satellite(
    record: &SatelliteRecord,
    msg: ServerMsg,
    tags: &SensitiveTags,
) -> Result<ServerMsg, IngestDrop> {
    // Step 2 first: a named administrative frame is reported as that, even if
    // a later `host` field opens it.
    if never_from_satellite(&msg) {
        return Err(IngestDrop::NeverFromSatellite);
    }
    // Step 1: only the host-carrying variants, and the host is the record's.
    match server_msg_host(&msg) {
        None => return Err(IngestDrop::NotHostCarrying),
        Some(Some(h)) if h == record.name => {}
        Some(_) => return Err(IngestDrop::WrongHost),
    }
    // Step 3: an approval count's push facts are consistent, from any host;
    // they are judged apart from the rest of the frame (no peer is sent them).
    let (msg, facts) = split_push_facts(msg);
    if let Some((count, facts)) = &facts {
        if !facts.consistent(*count) {
            return Err(IngestDrop::ApprovalFacts);
        }
    }
    // A decision request's facts likewise: judged apart from the rest.
    let (msg, decision) = split_decision_facts(msg);
    if decision.as_ref().is_some_and(|d| !d.consistent()) {
        return Err(IngestDrop::DecisionFacts);
    }
    // Step 4: the shape the record's egress allows.
    match record.egress {
        Egress::Work => {
            if !is_uplink_metadata_shape(&msg) {
                return Err(IngestDrop::Shape);
            }
            // A work host's push facts are never kept: it publishes metadata
            // only. Its decision's two closed facts are (`devices_may_answer`
            // and `stays_on_host`); the text is the card's, never this frame's.
            Ok(match decision {
                Some(d) if d.devices_may_answer => with_devices_may_answer(msg),
                _ => msg,
            })
        }
        Egress::Personal => {
            if !unchanged_by_tcp_outbound(&msg, tags) {
                return Err(IngestDrop::Egress);
            }
            let msg = match facts {
                Some((_, facts)) => with_push_facts(msg, facts),
                None => msg,
            };
            let msg = with_redacted_by_device(msg);
            Ok(match decision {
                Some(d) if d.devices_may_answer => with_devices_may_answer(msg),
                _ => msg,
            })
        }
    }
}

// ── replies ───────────────────────────────────────────────────────────────────

/// May `msg` answer a routed `verb`? What `handle_client_msg` sends for the
/// verb, plus the two refusals (so a refused read reaches the requester).
pub fn reply_allowed(verb: Verb, msg: &ServerMsg) -> bool {
    if matches!(msg, ServerMsg::Error { .. } | ServerMsg::Withheld { .. }) {
        return true;
    }
    match verb {
        Verb::SessionList => matches!(msg, ServerMsg::SessionListResp { .. }),
        Verb::FocusList => matches!(msg, ServerMsg::FocusListResp { .. }),
        Verb::SessionModelGet => matches!(msg, ServerMsg::SessionModelState(_)),
        Verb::ActivitySnapshot => matches!(msg, ServerMsg::ActivitySnapshot { .. }),
        // A routed attach is a chat: no pane content.
        Verb::SessionAttach => matches!(
            msg,
            ServerMsg::SessionTurns { .. }
                | ServerMsg::SessionTurnDelta { .. }
                | ServerMsg::SessionTurnOrigin { .. }
                | ServerMsg::SessionState { .. }
                | ServerMsg::SessionBridge { .. }
                | ServerMsg::SessionAttachRefused { .. }
                | ServerMsg::SessionQuestionState { .. }
                | ServerMsg::SessionApprovalStall { .. }
                | ServerMsg::SessionDeviceGate { .. }
                | ServerMsg::SessionApprovalCard { .. }
        ),
        Verb::SessionDetach => false,
        // Answered only through `accept_visual_reply`, which re-checks the
        // picture: never by this generic path.
        Verb::VisualShow | Verb::PerriReviewRead | Verb::NewSessionOptions => false,
    }
}

/// Why a routed reply was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyDrop {
    UnknownId,
    Expired,
    /// The id was issued for a request routed to another host.
    ForeignHost,
    /// A `work` satellite never holds an id.
    WorkHost,
    WrongVariant,
    WrongHostField,
    /// The reply is about a different focus than the request.
    WrongTag,
    Egress,
    /// A transcript frame the chat-safe trimming would change: unredacted,
    /// over a cap, or too large.
    NotChatSafe,
    /// An approval card (or an approvals gate) the requester may not be sent:
    /// the attach did not ask for cards, the device holds no Act now or is not
    /// accepted by the host, or the card is not `card_safe`. Counted, never
    /// described.
    ApprovalCard,
    /// A picture reply (`visual_data`) the primary does not relay: its
    /// binding or content failed a check. The code names the check, never the
    /// content.
    Visual(&'static str),
    /// A Perri review text the primary does not deliver: its binding failed,
    /// or the requester no longer holds Act, is not accepted by the host, or
    /// the host is not personal. The code names the check, never the content.
    PerriText(&'static str),
    /// A new-session list for a device that no longer may be told it.
    NewSessionDevice,
}

// ── flood control ─────────────────────────────────────────────────────────────

/// What the rate limit says about one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Drop,
    /// Over the limit for the whole sustain window: close the connection.
    Close,
}

/// Drops further apart than this are separate runs, not one sustained flood.
const DROP_GAP: Duration = Duration::from_secs(5);

/// A token bucket that also notices a sender that stays over its limit.
#[derive(Debug)]
pub struct Bucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    last: Instant,
    over_since: Option<Instant>,
    last_drop: Option<Instant>,
    sustain: Duration,
}

impl Bucket {
    pub fn new(rate: f64, burst: f64, sustain: Duration, now: Instant) -> Self {
        Self {
            rate,
            burst,
            tokens: burst,
            last: now,
            over_since: None,
            last_drop: None,
            sustain,
        }
    }

    pub fn take(&mut self, now: Instant) -> Verdict {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Verdict::Allow;
        }
        // A run of drops: it restarts when the previous drop was long enough
        // ago that the sender had a calm spell in between. An allowed frame
        // does not end it (a flood at twice the rate is allowed every other
        // frame and must still close); a quiet gap does.
        let since = match (self.over_since, self.last_drop) {
            (Some(since), Some(last)) if now.saturating_duration_since(last) <= DROP_GAP => since,
            _ => now,
        };
        self.over_since = Some(since);
        self.last_drop = Some(now);
        if now.saturating_duration_since(since) >= self.sustain {
            Verdict::Close
        } else {
            Verdict::Drop
        }
    }
}

/// The limits on one uplink connection.
#[derive(Debug, Clone)]
pub struct UplinkLimits {
    /// `publish` frames per second, and the burst.
    pub publish_rate: f64,
    pub publish_burst: f64,
    /// A `publish` frame over this many bytes is dropped.
    pub max_publish_bytes: usize,
    /// `reply` frames per second, and the burst.
    pub reply_rate: f64,
    pub reply_burst: f64,
    /// `client` frames (the satellite's own verbs) per second, and the burst.
    pub client_rate: f64,
    pub client_burst: f64,
    /// `act_reply` frames (where a device action stands) per second, and the burst.
    pub act_reply_rate: f64,
    pub act_reply_burst: f64,
    /// How long over the limit, in a row, closes the uplink with 1008.
    pub sustain: Duration,
}

impl Default for UplinkLimits {
    fn default() -> Self {
        Self {
            publish_rate: 50.0,
            publish_burst: 200.0,
            max_publish_bytes: 256 * 1024,
            reply_rate: 200.0,
            reply_burst: 400.0,
            client_rate: 10.0,
            client_burst: 30.0,
            act_reply_rate: 50.0,
            act_reply_burst: 100.0,
            sustain: Duration::from_secs(30),
        }
    }
}

// ── the host table and the outstanding-request table ─────────────────────────

struct Uplink {
    conn_id: u64,
    egress: Egress,
    connected_since: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    tx: UnboundedSender<UplinkFrame>,
}

/// A `ChangesWatch` needs no reply, so it has no id to be answered under.
fn send_changes_watch(up: &Uplink, visible: bool, refresh: bool) {
    let _ = up.tx.send(UplinkFrame::Request {
        id: String::new(),
        msg: ClientMsg::ChangesWatch { visible, refresh },
        device_id: None,
        replay_end: false,
    });
}

struct Outstanding {
    requester: UnboundedSender<ServerMsg>,
    conn_key: String,
    host: String,
    verb: Verb,
    tag: Option<String>,
    /// `None` for a `SessionAttach`, which lives until it is detached.
    expires: Option<Instant>,
    /// The attach asked for approval cards (`approval_cards: true`).
    approval_cards: bool,
    /// The paired device behind the attach.
    device_id: Option<String>,
    /// Fired when the host says the attach's opening replay is queued
    /// ([`UplinkFrame::ReplayEnd`]); only a watch's one-shot attach waits.
    replay_end: Option<oneshot::Sender<()>>,
    /// A Show: the picture and the tap this entry is bound to.
    visual: Option<VisualBinding>,
    /// A Perri review read: the decision this entry is bound to. A
    /// new-session read: the device's own request id.
    asked: Option<String>,
}

/// What a routed Show may be answered with: nothing else is delivered.
struct VisualBinding {
    visual_id: String,
    show_id: String,
}

#[derive(Default)]
struct Inner {
    hosts: HashMap<String, Uplink>,
    out: HashMap<String, Outstanding>,
    /// The focus tags each host last published (or listed), by host. A routed
    /// attach is routed only for one of these.
    published: HashMap<String, HashSet<String>>,
    /// Attach rate per requesting connection.
    attach_rate: HashMap<String, Bucket>,
    /// Picture bytes delivered per device, with when (the Show allowance).
    visual_bytes: HashMap<String, VecDeque<(Instant, u64)>>,
    /// The `show_id`s seen lately, oldest first: a repeat is refused.
    recent_shows: VecDeque<(String, Instant)>,
    /// Perri review reads per device (the status-read rate).
    perri_reads: HashMap<String, Bucket>,
    /// Is any paired device looking at open PRs?
    changes_live: bool,
    /// The connected hosts whose latest `changes_device_state` is open: only
    /// they are told of it (an older satellite would not understand, and one
    /// with the list off has nothing to check).
    changes_hosts: HashSet<String>,
}

/// What the router did with a read that names a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routed {
    Sent,
    Unavailable(HostUnavailableReason),
    /// An attach for a focus the host has not published: refused here, and the
    /// requester was sent `session_attach_refused` already.
    Refused,
    /// Not one of the six verbs: not the router's to handle.
    NotRoutable,
}

/// Counts of what the primary refused from satellites (never content).
#[derive(Default)]
pub struct DropCounts {
    pub publish: AtomicU64,
    pub reply: AtomicU64,
    pub junk: AtomicU64,
    pub oversize: AtomicU64,
    /// A `publish` or `reply` that arrived before the satellite was admitted.
    pub unadmitted: AtomicU64,
}

#[derive(Default)]
pub struct Router {
    inner: Mutex<Inner>,
    tx: OnceLock<broadcast::Sender<ServerMsg>>,
    next_conn: AtomicU64,
    pub drops: DropCounts,
    /// One WARN per (host, variant) per hour.
    warned: Mutex<HashMap<(String, String), Instant>>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    /// Where `Hosts` frames are broadcast. The first call wins.
    pub fn set_broadcast(&self, tx: broadcast::Sender<ServerMsg>) {
        let _ = self.tx.set(tx);
    }

    /// Record an admitted uplink under the record's `name`. A second uplink
    /// for the same host replaces the first (whose request channel closes).
    /// Returns the connection id to hand back to [`Router::unregister`].
    pub fn register(&self, name: &str, egress: Egress, tx: UnboundedSender<UplinkFrame>) -> u64 {
        let conn_id = self.next_conn.fetch_add(1, Ordering::Relaxed) + 1;
        let now = Utc::now();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.out.retain(|_, o| o.host != name);
            inner.published.remove(name);
            inner.changes_hosts.remove(name);
            inner.hosts.insert(
                name.to_string(),
                Uplink {
                    conn_id,
                    egress,
                    connected_since: now,
                    last_seen: now,
                    tx,
                },
            );
        }
        self.broadcast_hosts();
        conn_id
    }

    /// The uplink `conn_id` of `name` ended. A newer uplink for the same host
    /// is left alone.
    /// Returns whether this connection was still the host's uplink (a newer
    /// uplink that replaced it makes this `false`).
    pub fn unregister(&self, name: &str, conn_id: u64) -> bool {
        let removed = {
            let mut inner = self.inner.lock().unwrap();
            if inner.hosts.get(name).is_some_and(|u| u.conn_id == conn_id) {
                inner.hosts.remove(name);
                inner.out.retain(|_, o| o.host != name);
                inner.published.remove(name);
                inner.changes_hosts.remove(name);
                true
            } else {
                false
            }
        };
        if removed {
            self.broadcast_hosts();
        }
        removed
    }

    /// Note a frame from `name` (for `Hosts.last_seen`).
    pub fn touch(&self, name: &str) {
        if let Some(u) = self.inner.lock().unwrap().hosts.get_mut(name) {
            u.last_seen = Utc::now();
        }
    }

    pub fn hosts_msg(&self) -> ServerMsg {
        let inner = self.inner.lock().unwrap();
        let mut hosts: Vec<HostInfo> = inner
            .hosts
            .iter()
            .map(|(name, u)| HostInfo {
                name: name.clone(),
                egress: u.egress,
                connected_since: u.connected_since,
                last_seen: u.last_seen,
            })
            .collect();
        hosts.sort_by(|a, b| a.name.cmp(&b.name));
        ServerMsg::Hosts { hosts }
    }

    fn broadcast_hosts(&self) {
        if let Some(tx) = self.tx.get() {
            let _ = tx.send(self.hosts_msg());
        }
    }

    pub fn is_connected(&self, name: &str) -> bool {
        self.inner.lock().unwrap().hosts.contains_key(name)
    }

    /// Names of every connected satellite, whatever its egress.
    pub fn connected_hosts(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let mut hosts: Vec<String> = inner.hosts.keys().cloned().collect();
        hosts.sort();
        hosts
    }

    /// Names of the connected satellites whose egress is `personal`.
    pub fn personal_hosts(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let mut hosts: Vec<String> = inner
            .hosts
            .iter()
            .filter(|(_, u)| u.egress == Egress::Personal)
            .map(|(name, _)| name.clone())
            .collect();
        hosts.sort();
        hosts
    }

    /// Pass on that paired devices are (or no longer are) looking at open PRs
    /// to every personal satellite that has published its frame. Never to a
    /// work host.
    pub fn changes_watch(&self, live: bool, refresh: bool) {
        let mut inner = self.inner.lock().unwrap();
        let was = std::mem::replace(&mut inner.changes_live, live);
        if !live && !was {
            return;
        }
        for name in &inner.changes_hosts {
            if let Some(up) = inner.hosts.get(name) {
                send_changes_watch(up, live, refresh);
            }
        }
    }

    /// `name` published its frame, `open` or not: a device already looking is
    /// passed on to a host that has just opened.
    pub fn changes_published(&self, name: &str, open: bool) {
        let mut inner = self.inner.lock().unwrap();
        if !open {
            inner.changes_hosts.remove(name);
            return;
        }
        if inner.hosts.get(name).map(|u| u.egress) != Some(Egress::Personal) {
            return;
        }
        let new = inner.changes_hosts.insert(name.to_string());
        if new && inner.changes_live {
            if let Some(up) = inner.hosts.get(name) {
                send_changes_watch(up, true, false);
            }
        }
    }

    /// Write `msg` to every connected **personal** satellite as an uplink
    /// `server` frame. A `work` host is skipped: it never receives it.
    pub fn send_server_to_personal(&self, msg: ServerMsg) {
        let inner = self.inner.lock().unwrap();
        for up in inner.hosts.values().filter(|u| u.egress != Egress::Work) {
            let _ = up.tx.send(UplinkFrame::Server { msg: msg.clone() });
        }
    }

    /// [`Self::send_server_to_personal`] for one host; `false` when it is not
    /// connected or is a `work` host.
    pub fn send_server_to_host_if_personal(&self, name: &str, msg: ServerMsg) -> bool {
        let inner = self.inner.lock().unwrap();
        match inner.hosts.get(name) {
            Some(up) if up.egress == Egress::Personal => {
                up.tx.send(UplinkFrame::Server { msg }).is_ok()
            }
            _ => false,
        }
    }

    /// Build a frame for `name`'s current uplink connection and send it, both
    /// under the host table's lock: `build` is given that connection's id, so
    /// what it puts in the frame (a roster's boot id) always matches the
    /// connection the frame goes down. `false` when the host is not connected
    /// (`build` is not called then). Any egress: a work satellite is told who
    /// holds Act too, since it takes a device's decision answer.
    pub fn send_server_to_host_with(
        &self,
        name: &str,
        build: impl FnOnce(u64) -> ServerMsg,
    ) -> bool {
        let inner = self.inner.lock().unwrap();
        match inner.hosts.get(name) {
            Some(up) => up
                .tx
                .send(UplinkFrame::Server {
                    msg: build(up.conn_id),
                })
                .is_ok(),
            _ => false,
        }
    }

    /// The egress of connected host `name`, if it is connected.
    pub fn host_egress(&self, name: &str) -> Option<Egress> {
        self.inner.lock().unwrap().hosts.get(name).map(|u| u.egress)
    }

    /// Send a device's action to connected host `name`. A `work` host is sent
    /// a `device_act_decide` or a `device_perri_auto_off` and nothing else
    /// (`EgressMetadata`); an absent
    /// host is `NotConnected`.
    pub fn send_act(
        &self,
        name: &str,
        id: String,
        device_id: &str,
        msg: ClientMsg,
    ) -> Result<(), HostUnavailableReason> {
        self.send_act_with_build(name, id, device_id, msg, None)
    }

    /// [`Self::send_act`] carrying the build `device_id` reported to this
    /// primary (information only; see `UplinkFrame::Act`).
    pub fn send_act_with_build(
        &self,
        name: &str,
        id: String,
        device_id: &str,
        msg: ClientMsg,
        client_build: Option<crate::ipc::client_build::ClientBuild>,
    ) -> Result<(), HostUnavailableReason> {
        let inner = self.inner.lock().unwrap();
        let up = inner
            .hosts
            .get(name)
            .ok_or(HostUnavailableReason::NotConnected)?;
        // The two verbs a work host is sent: a decision's answer, and the
        // unsigned auto-mode off.
        if up.egress != Egress::Personal
            && !matches!(
                msg,
                ClientMsg::DeviceActDecide { .. } | ClientMsg::DevicePerriAutoOff { .. }
            )
        {
            return Err(HostUnavailableReason::EgressMetadata);
        }
        up.tx
            .send(UplinkFrame::Act {
                id,
                device_id: device_id.to_string(),
                msg,
                client_build,
            })
            .map_err(|_| HostUnavailableReason::NotConnected)
    }

    /// Routed requests currently outstanding (all hosts).
    pub fn outstanding(&self) -> usize {
        self.inner.lock().unwrap().out.len()
    }

    /// Learn which focus tags `host` publishes from an admitted
    /// `FocusRegistryUpdated` or `FocusListResp` (replaces the set) or
    /// `FocusCreated` (adds one). Anything else changes nothing.
    pub fn observe_published(&self, host: &str, msg: &ServerMsg) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.hosts.contains_key(host) {
            return;
        }
        match msg {
            ServerMsg::FocusRegistryUpdated { focuses, .. }
            | ServerMsg::FocusListResp { focuses, .. } => {
                inner.published.insert(
                    host.to_string(),
                    focuses.iter().map(|f| f.tag.clone()).collect(),
                );
            }
            ServerMsg::FocusCreated { meta, .. } => {
                inner
                    .published
                    .entry(host.to_string())
                    .or_default()
                    .insert(meta.tag.clone());
            }
            _ => {}
        }
    }

    /// Route a read that names `host`. `requester` is the targeted sender of
    /// the connection that asked; the answer goes there and nowhere else.
    pub fn route(
        &self,
        host: &str,
        msg: ClientMsg,
        requester: &UnboundedSender<ServerMsg>,
        conn_key: &str,
        now: Instant,
    ) -> Routed {
        self.route_for_device(host, msg, requester, conn_key, now, None)
    }

    /// [`Self::route`] for a read a paired device asked: the request carries
    /// `device_id` (display only, never authorisation).
    pub fn route_for_device(
        &self,
        host: &str,
        msg: ClientMsg,
        requester: &UnboundedSender<ServerMsg>,
        conn_key: &str,
        now: Instant,
        device_id: Option<&str>,
    ) -> Routed {
        self.route_inner(host, msg, requester, conn_key, now, device_id, None)
    }

    /// [`Self::route_for_device`] for a watch's one-shot attach: the same
    /// routed attach, and the host is asked to say when its opening replay is
    /// queued; `replay_end` fires then (never a frame to any device).
    #[allow(clippy::too_many_arguments)]
    pub fn route_watch_attach(
        &self,
        host: &str,
        msg: ClientMsg,
        requester: &UnboundedSender<ServerMsg>,
        conn_key: &str,
        now: Instant,
        device_id: &str,
        replay_end: oneshot::Sender<()>,
    ) -> Routed {
        if !matches!(msg, ClientMsg::SessionAttach { .. }) {
            return Routed::NotRoutable;
        }
        self.route_inner(
            host,
            msg,
            requester,
            conn_key,
            now,
            Some(device_id),
            Some(replay_end),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn route_inner(
        &self,
        host: &str,
        msg: ClientMsg,
        requester: &UnboundedSender<ServerMsg>,
        conn_key: &str,
        now: Instant,
        device_id: Option<&str>,
        replay_end: Option<oneshot::Sender<()>>,
    ) -> Routed {
        let wants_end = replay_end.is_some();
        let Some(verb) = verb_of(&msg).filter(|v| *v != Verb::VisualShow) else {
            return Routed::NotRoutable;
        };
        let tag = tag_of(&msg).map(String::from);
        let wants_cards = matches!(
            &msg,
            ClientMsg::SessionAttach {
                approval_cards: true,
                ..
            }
        );
        let mut inner = self.inner.lock().unwrap();
        // Forget what has waited too long before counting.
        inner
            .out
            .retain(|_, o| o.expires.is_none_or(|due| due > now));
        let Some(uplink) = inner.hosts.get(host) else {
            return Routed::Unavailable(HostUnavailableReason::NotConnected);
        };
        // A `work` satellite publishes metadata only: nothing is routed to it.
        if uplink.egress == Egress::Work {
            return Routed::Unavailable(HostUnavailableReason::EgressMetadata);
        }
        let host_tx = uplink.tx.clone();
        // An attach is a subscription: how often one connection may start them
        // is bounded. Over the limit is "busy", never a closed connection.
        if verb == Verb::SessionAttach {
            let bucket = inner
                .attach_rate
                .entry(conn_key.to_string())
                .or_insert_with(|| {
                    Bucket::new(ATTACH_RATE, ATTACH_BURST, Duration::from_secs(30), now)
                });
            if bucket.take(now) != Verdict::Allow {
                return Routed::Unavailable(HostUnavailableReason::Busy);
            }
        }
        // An attach is routed only for a focus the host published. PHI focuses
        // are stripped from what a satellite publishes and sensitive ones are
        // published under an opaque tag, so neither can be attached here even
        // by a satellite that forgot to check.
        if verb == Verb::SessionAttach {
            let known = tag.as_deref().is_some_and(|t| {
                inner
                    .published
                    .get(host)
                    .is_some_and(|tags| tags.contains(t))
            });
            if !known {
                let _ = requester.send(ServerMsg::SessionAttachRefused {
                    tag: tag.unwrap_or_default(),
                    host: Some(host.to_string()),
                    reason: AttachRefusal::StaysOnHost,
                    kept: None,
                });
                return Routed::Refused;
            }
        }
        let find_attach = |inner: &Inner| {
            inner
                .out
                .iter()
                .find(|(_, o)| {
                    o.verb == Verb::SessionAttach
                        && o.conn_key == conn_key
                        && o.host == host
                        && o.tag == tag
                })
                .map(|(id, _)| id.clone())
        };

        if verb == Verb::SessionDetach {
            if let Some(id) = find_attach(&inner) {
                inner.out.remove(&id);
                let _ = host_tx.send(UplinkFrame::Request {
                    id,
                    device_id: None,
                    msg: without_host(msg),
                    replay_end: false,
                });
            }
            return Routed::Sent;
        }

        // Re-attaching the same tag reuses the id (and its slot); what the new
        // attach asked for replaces what the old one did.
        let id = match (verb, find_attach(&inner)) {
            (Verb::SessionAttach, Some(existing)) => {
                if let Some(o) = inner.out.get_mut(&existing) {
                    o.approval_cards = wants_cards;
                    o.device_id = device_id.map(String::from);
                    o.replay_end = replay_end;
                }
                existing
            }
            _ => {
                let by_requester = inner
                    .out
                    .values()
                    .filter(|o| o.conn_key == conn_key)
                    .count();
                let by_host = inner.out.values().filter(|o| o.host == host).count();
                if by_requester >= MAX_OUTSTANDING_PER_REQUESTER
                    || by_host >= MAX_OUTSTANDING_PER_HOST
                {
                    return Routed::Unavailable(HostUnavailableReason::Busy);
                }
                let id = new_request_id();
                inner.out.insert(
                    id.clone(),
                    Outstanding {
                        requester: requester.clone(),
                        conn_key: conn_key.to_string(),
                        host: host.to_string(),
                        verb,
                        tag,
                        expires: (verb != Verb::SessionAttach).then(|| now + SINGLE_ANSWER_TTL),
                        approval_cards: wants_cards,
                        device_id: device_id.map(String::from),
                        replay_end,
                        visual: None,
                        asked: None,
                    },
                );
                id
            }
        };
        if host_tx
            .send(UplinkFrame::Request {
                id: id.clone(),
                device_id: device_id.map(String::from),
                msg: without_host(msg),
                replay_end: wants_end,
            })
            .is_err()
        {
            inner.out.remove(&id);
            return Routed::Unavailable(HostUnavailableReason::NotConnected);
        }
        Routed::Sent
    }

    /// The connection `conn_key` is gone: drop what it was waiting for and tell
    /// each satellite it held an attach on to detach.
    pub fn drop_requester(&self, conn_key: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.attach_rate.remove(conn_key);
        // A Show waiting for this connection is forgotten: a late picture
        // finds no entry and is dropped.
        inner
            .out
            .retain(|_, o| !(o.conn_key == conn_key && o.verb == Verb::VisualShow));
        let ids: Vec<String> = inner
            .out
            .iter()
            .filter(|(_, o)| o.conn_key == conn_key)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(o) = inner.out.remove(&id) else {
                continue;
            };
            if o.verb == Verb::SessionAttach {
                if let (Some(tag), Some(up)) = (o.tag, inner.hosts.get(&o.host)) {
                    let _ = up.tx.send(UplinkFrame::Request {
                        id,
                        device_id: None,
                        msg: ClientMsg::SessionDetach { tag, host: None },
                        replay_end: false,
                    });
                }
            }
        }
    }

    /// A `reply` frame from `record`'s uplink. `Ok` means it was delivered to
    /// the requesting connection; anything else is dropped.
    pub fn accept_routed_reply(
        &self,
        record: &SatelliteRecord,
        id: &str,
        msg: ServerMsg,
        tags: &SensitiveTags,
        now: Instant,
    ) -> Result<(), ReplyDrop> {
        // No hub to ask: no device holds Act, so no card is delivered.
        self.accept_routed_reply_for(record, id, msg, tags, now, &|_| false, &|_, _| false)
    }

    /// [`Self::accept_routed_reply`] for a primary that knows its devices:
    /// `holds_act(device_id)` is whether the device holds Act **now**, and
    /// `host_accepts(host, device_id)` whether the host's last report accepts
    /// it. An approval card, and a gate that carries `approvals`, are delivered
    /// only to a live attach that asked for cards, from a device for which both
    /// hold, from a personal host, and (a card) `card_safe`; otherwise dropped
    /// and counted ([`ReplyDrop::ApprovalCard`]).
    #[allow(clippy::too_many_arguments)]
    pub fn accept_routed_reply_for(
        &self,
        record: &SatelliteRecord,
        id: &str,
        msg: ServerMsg,
        tags: &SensitiveTags,
        now: Instant,
        holds_act: &dyn Fn(&str) -> bool,
        host_accepts: &dyn Fn(&str, &str) -> bool,
    ) -> Result<(), ReplyDrop> {
        let is_card = matches!(msg, ServerMsg::SessionApprovalCard { .. });
        let carries_approvals = is_card
            || matches!(
                msg,
                ServerMsg::SessionDeviceGate {
                    approvals: Some(_),
                    ..
                }
            );
        // Asked of the hub before any router lock is held.
        let device_ok = carries_approvals.then(|| {
            let device = self
                .inner
                .lock()
                .unwrap()
                .out
                .get(id)
                .and_then(|o| o.device_id.clone());
            device.is_some_and(|d| holds_act(&d) && host_accepts(&record.name, &d))
        });
        // The chat-safe check redacts and measures the whole frame, so it runs
        // before the lock is taken, and only for a frame that could be
        // delivered (a personal host's reply to a live attach).
        let is_transcript = matches!(
            msg,
            ServerMsg::SessionTurns { .. }
                | ServerMsg::SessionTurnDelta { .. }
                | ServerMsg::SessionTurnOrigin { .. }
                | ServerMsg::SessionQuestionState { .. }
                | ServerMsg::SessionApprovalStall { .. }
        );
        let chat_safe_ok = (is_transcript
            && record.egress == Egress::Personal
            && self.holds_attach(id, &record.name))
        .then(|| chat_safe::is_chat_safe(&msg, &record.name));
        let (requester, retire, verb) = {
            let mut inner = self.inner.lock().unwrap();
            let Some(entry) = inner.out.get(id) else {
                return Err(ReplyDrop::UnknownId);
            };
            if entry.host != record.name {
                return Err(ReplyDrop::ForeignHost);
            }
            if entry.expires.is_some_and(|due| due <= now) {
                inner.out.remove(id);
                return Err(ReplyDrop::Expired);
            }
            if record.egress != Egress::Personal {
                return Err(ReplyDrop::WorkHost);
            }
            // No `never_from_satellite` here: it is redundant on a reply. The
            // verb table admits only the variants the verb produces, and the
            // network filter below (`outbound(Tcp)`) refuses every local-only,
            // admin and control class, so nothing it would refuse gets by.
            if entry.verb == Verb::VisualShow || !reply_allowed(entry.verb, &msg) {
                return Err(ReplyDrop::WrongVariant);
            }
            if let Some(h) = server_msg_host(&msg) {
                if h != Some(record.name.as_str()) {
                    return Err(ReplyDrop::WrongHostField);
                }
            }
            // A transcript is held to the same trimming the satellite applies:
            // the primary does not relay what that trimming would change.
            if entry.verb == Verb::SessionAttach && is_transcript && chat_safe_ok != Some(true) {
                return Err(ReplyDrop::NotChatSafe);
            }
            // A reply that names a focus names the one the request asked about.
            if let Some(asked) = entry.tag.as_deref() {
                match server_msg_tag(&msg) {
                    MsgTag::Tag(answered) if answered != asked => return Err(ReplyDrop::WrongTag),
                    MsgTag::Missing => return Err(ReplyDrop::WrongTag),
                    _ => {}
                }
            }
            if carries_approvals {
                let asked = entry.verb == Verb::SessionAttach && entry.approval_cards;
                let safe = match &msg {
                    ServerMsg::SessionApprovalCard { tag, card, .. } => {
                        // The primary cannot read the satellite's sharing
                        // decision (it holds no view of that Mac's registry), so
                        // it relies on what the satellite published: a session
                        // that Mac holds from devices, for any reason, is
                        // listed under an opaque `focus-<hex>` id and its real
                        // tag is absent. A card is delivered only when its tag
                        // is, right now, a real (non-opaque) tag this host
                        // publishes. No list yet, a withdrawn tag, an opaque id
                        // or a tag never published all drop it. The primary's
                        // own sensitive-tag registry is about this Mac's
                        // sessions, not the satellite's, and is not asked.
                        inner
                            .published
                            .get(&record.name)
                            .is_some_and(|tags| tags.contains(tag.as_str()))
                            && !super::peer::is_opaque_shape(tag)
                            && crate::approvals::device::card_safe(card)
                    }
                    _ => true,
                };
                if !(asked && device_ok == Some(true) && safe) {
                    return Err(ReplyDrop::ApprovalCard);
                }
            }
            // A card is never rewritten in transit and is withheld from every
            // trust by `may_receive`: its checks are the ones above.
            if !is_card && !unchanged_by_tcp_outbound(&msg, tags) {
                return Err(ReplyDrop::Egress);
            }
            let refusal = matches!(
                msg,
                ServerMsg::Error { .. }
                    | ServerMsg::Withheld { .. }
                    | ServerMsg::SessionAttachRefused { .. }
            );
            let single = entry.verb != Verb::SessionAttach;
            (entry.requester.clone(), refusal || single, entry.verb)
        };
        // A focus list the host answered with is as good a record of what it
        // publishes as its registry frames (it is what the requester will pick
        // an attach from).
        if verb == Verb::FocusList {
            self.observe_published(&record.name, &msg);
        }
        let delivered = requester.send(msg).is_ok();
        if retire || !delivered {
            self.inner.lock().unwrap().out.remove(id);
        }
        Ok(())
    }

    /// A `replay_end` frame from `record`'s uplink: the attach `id` has queued
    /// its opening replay. Only for an outstanding attach issued to that same
    /// host; it fires the waiter, if one waits, and is never delivered as a
    /// frame.
    pub fn accept_replay_end(&self, record: &SatelliteRecord, id: &str) -> Result<(), ReplyDrop> {
        let mut inner = self.inner.lock().unwrap();
        let Some(entry) = inner.out.get_mut(id) else {
            return Err(ReplyDrop::UnknownId);
        };
        if entry.host != record.name {
            return Err(ReplyDrop::ForeignHost);
        }
        if entry.verb != Verb::SessionAttach {
            return Err(ReplyDrop::WrongVariant);
        }
        if let Some(waiter) = entry.replay_end.take() {
            let _ = waiter.send(());
        }
        Ok(())
    }

    /// Ask the host of `conn_key`'s routed attach (a watch's, which asked for
    /// `replay_end`) to work out its Act frames now and say again when they
    /// are queued; `replay_end` fires then. `false`: no such attach (gone).
    pub fn look_again(&self, conn_key: &str, replay_end: oneshot::Sender<()>) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some((id, host)) = inner
            .out
            .iter()
            .find(|(_, o)| o.verb == Verb::SessionAttach && o.conn_key == conn_key)
            .map(|(id, o)| (id.clone(), o.host.clone()))
        else {
            return false;
        };
        let Some(up) = inner.hosts.get(&host) else {
            return false;
        };
        if up.tx.send(UplinkFrame::Look { id: id.clone() }).is_err() {
            return false;
        }
        if let Some(o) = inner.out.get_mut(&id) {
            o.replay_end = Some(replay_end);
        }
        true
    }

    /// Is `id` an outstanding attach on `host`?
    fn holds_attach(&self, id: &str, host: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .out
            .get(id)
            .is_some_and(|o| o.host == host && o.verb == Verb::SessionAttach)
    }

    /// `host` has published its focus set since it (re)connected.
    pub fn has_published(&self, host: &str) -> bool {
        self.inner.lock().unwrap().published.contains_key(host)
    }

    /// Does `host` publish `tag` under its real name right now? The rule a card
    /// is delivered by (see [`Self::accept_routed_reply_for`]); the push engine
    /// asks it before it tells a device about the session's approvals.
    pub fn publishes(&self, host: &str, tag: &str) -> bool {
        !super::peer::is_opaque_shape(tag)
            && self
                .inner
                .lock()
                .unwrap()
                .published
                .get(host)
                .is_some_and(|tags| tags.contains(tag))
    }

    /// Does `host`'s published registry list `tag` right now, whatever its
    /// shape? A work host lists its sessions under pseudonymous tags, and drops
    /// one that turned sensitive or protected: the rule a work decision card is
    /// kept and written by.
    pub fn lists(&self, host: &str, tag: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .published
            .get(host)
            .is_some_and(|tags| tags.contains(tag))
    }

    /// Does `device_id` hold a live routed attach to `tag` on `host` that asked
    /// for approval cards? (The push engine sends no approval alert to it.)
    pub fn attached_with_cards(&self, device_id: &str, host: &str, tag: &str) -> bool {
        self.inner.lock().unwrap().out.values().any(|o| {
            o.verb == Verb::SessionAttach
                && o.approval_cards
                && o.host == host
                && o.tag.as_deref() == Some(tag)
                && o.device_id.as_deref() == Some(device_id)
        })
    }

    /// Count a drop and warn once per (host, variant) per hour.
    pub fn note_drop(&self, host: &str, variant: &str, why: &str) {
        debug!(host, variant, why, "uplink frame dropped");
        let key = (host.to_string(), variant.to_string());
        let mut warned = self.warned.lock().unwrap();
        let due = warned
            .get(&key)
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(3600));
        if due {
            warned.insert(key, Instant::now());
            warn!(
                host,
                variant, why, "a satellite sent a frame the primary does not accept"
            );
        }
    }

    /// The `type` tag of a frame, for [`Router::note_drop`].
    pub fn variant_of(msg: &ServerMsg) -> String {
        msg_type(msg)
    }
}

pub fn new_request_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::peer::{outbound, PeerTrust};
    use tokio::sync::mpsc::unbounded_channel;

    fn rec(name: &str, egress: Egress) -> SatelliteRecord {
        SatelliteRecord {
            name: name.into(),
            egress,
        }
    }

    fn attach(tag: &str, host: &str) -> ClientMsg {
        ClientMsg::SessionAttach {
            tag: tag.into(),
            host: Some(host.into()),
            approval_cards: false,
        }
    }

    /// `host` has published a focus named `tag`.
    fn publish(router: &Router, host: &str, tag: &str) {
        let meta: crate::ipc::protocol::FocusMeta = serde_json::from_value(serde_json::json!({
            "tag": tag, "display_name": "d", "agent_name": "cody", "is_built_in": false,
        }))
        .unwrap();
        router.observe_published(
            host,
            &ServerMsg::FocusCreated {
                meta,
                host: Some(host.into()),
            },
        );
    }

    #[test]
    fn a_bucket_allows_a_burst_then_drops_then_closes_a_sustained_flood() {
        let t0 = Instant::now();
        let mut b = Bucket::new(50.0, 200.0, Duration::from_secs(30), t0);
        let allowed = (0..1000).filter(|_| b.take(t0) == Verdict::Allow).count();
        assert_eq!(allowed, 200);
        assert_eq!(b.take(t0), Verdict::Drop);
        // Still flooding 31 s later: closed.
        let mut now = t0;
        let mut last = Verdict::Drop;
        for _ in 0..31 * 100 {
            now += Duration::from_millis(10);
            last = b.take(now);
            if last == Verdict::Close {
                break;
            }
        }
        // 100 frames a second is over the 50/s rate, so it never recovers.
        assert_eq!(last, Verdict::Close);
    }

    #[test]
    fn a_bucket_forgets_a_burst_after_a_calm_spell() {
        let t0 = Instant::now();
        let mut b = Bucket::new(50.0, 200.0, Duration::from_secs(30), t0);
        for _ in 0..300 {
            b.take(t0);
        }
        let later = t0 + Duration::from_secs(10);
        assert_eq!(b.take(later), Verdict::Allow);
        assert_eq!(b.take(later + Duration::from_secs(1)), Verdict::Allow);
    }

    /// The gap between frames of a sender that sends `per_second` a second,
    /// in whole nanoseconds so a long run does not drift.
    fn every(per_second: u64) -> Duration {
        Duration::from_nanos(1_000_000_000 / per_second)
    }

    /// Spend the whole burst at `t0` (and one more frame), so the bucket is
    /// empty and has seen its first drop.
    fn drained(t0: Instant) -> Bucket {
        let mut b = Bucket::new(50.0, 200.0, Duration::from_secs(30), t0);
        let verdicts: Vec<Verdict> = (0..201).map(|_| b.take(t0)).collect();
        assert_eq!(
            verdicts.iter().filter(|v| **v == Verdict::Allow).count(),
            200
        );
        assert_eq!(verdicts[200], Verdict::Drop);
        b
    }

    #[test]
    fn an_honest_sender_that_overran_once_is_never_closed_for_a_later_burst() {
        let t0 = Instant::now();
        let mut b = drained(t0);
        // 40 s at 49 a second, under the 50 a second refill: nothing is dropped.
        let step = every(49);
        let mut now = t0;
        while now - t0 < Duration::from_secs(40) {
            now += step;
            assert_eq!(b.take(now), Verdict::Allow, "at {:?}", now - t0);
        }
        // A burst of 60 now is more than has built up. The first frame over
        // the limit is dropped; the earlier overrun, 40 s ago, is not held
        // against the sender.
        let burst: Vec<Verdict> = (0..60).map(|_| b.take(now)).collect();
        assert!(
            burst.contains(&Verdict::Allow),
            "some of the burst passes: {burst:?}"
        );
        let first_refused = burst
            .iter()
            .find(|v| **v != Verdict::Allow)
            .expect("60 at once is over what has built up");
        assert_eq!(*first_refused, Verdict::Drop);
        assert!(!burst.contains(&Verdict::Close), "{burst:?}");
    }

    /// Keep sending at `per_second` for up to `for_at_most`; how long after
    /// the start the bucket said `Close`, if it did.
    fn closed_after(
        b: &mut Bucket,
        t0: Instant,
        per_second: u64,
        for_at_most: Duration,
    ) -> Option<Duration> {
        let step = every(per_second);
        let mut now = t0;
        while now - t0 < for_at_most {
            now += step;
            if b.take(now) == Verdict::Close {
                return Some(now - t0);
            }
        }
        None
    }

    #[test]
    fn a_sender_at_twice_the_rate_is_closed_after_the_sustain_window_though_half_its_frames_pass() {
        let t0 = Instant::now();
        let mut b = drained(t0);
        let at = closed_after(&mut b, t0, 100, Duration::from_secs(31))
            .expect("100 a second against a 50 a second limit is closed");
        assert!(at >= Duration::from_secs(30), "closed early, at {at:?}");
    }

    #[test]
    fn a_sender_only_just_over_the_rate_is_closed_eventually() {
        let t0 = Instant::now();
        let mut b = drained(t0);
        // 52 a second: drops are a few seconds apart at most, and never calm
        // enough for the run to be forgotten.
        let at = closed_after(&mut b, t0, 52, Duration::from_secs(35))
            .expect("52 a second against a 50 a second limit is closed");
        assert!(at >= Duration::from_secs(30), "closed early, at {at:?}");
    }

    #[test]
    fn route_refuses_unknown_and_work_hosts_and_sends_to_a_personal_one() {
        let router = Router::new();
        let (req_tx, _req_rx) = unbounded_channel();
        let now = Instant::now();
        assert_eq!(
            router.route("nope", attach("t", "nope"), &req_tx, "c1", now),
            Routed::Unavailable(HostUnavailableReason::NotConnected)
        );
        let (work_tx, mut work_rx) = unbounded_channel();
        let (pers_tx, mut pers_rx) = unbounded_channel();
        router.register("kobe", Egress::Work, work_tx);
        router.register("sendai", Egress::Personal, pers_tx);
        publish(&router, "sendai", "t");
        assert_eq!(
            router.route("kobe", attach("t", "kobe"), &req_tx, "c1", now),
            Routed::Unavailable(HostUnavailableReason::EgressMetadata)
        );
        assert!(work_rx.try_recv().is_err(), "nothing reached a work host");
        assert_eq!(
            router.route("sendai", attach("t", "sendai"), &req_tx, "c1", now),
            Routed::Sent
        );
        match pers_rx.try_recv().unwrap() {
            UplinkFrame::Request { id, msg, .. } => {
                assert!(!id.is_empty());
                assert_eq!(client_host(&msg), None, "the host is stripped");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn caps_are_eight_per_requester_and_thirty_two_per_host() {
        let router = Router::new();
        let (host_tx, mut host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        for tag in ["one-more", "late"] {
            publish(&router, "sendai", tag);
        }
        for i in 0..MAX_OUTSTANDING_PER_REQUESTER {
            publish(&router, "sendai", &format!("t{i}"));
            publish(&router, "sendai", &format!("u{i}"));
        }
        // The attach rate limit is not what this test is about: space the
        // attaches out so it never bites.
        let now = Instant::now();
        let spaced = |i: usize| now + Duration::from_secs(2 * i as u64);
        let (r1, _r1rx) = unbounded_channel();
        for i in 0..MAX_OUTSTANDING_PER_REQUESTER {
            assert_eq!(
                router.route(
                    "sendai",
                    attach(&format!("t{i}"), "sendai"),
                    &r1,
                    "c1",
                    spaced(i)
                ),
                Routed::Sent
            );
        }
        assert_eq!(
            router.route(
                "sendai",
                attach("one-more", "sendai"),
                &r1,
                "c1",
                spaced(MAX_OUTSTANDING_PER_REQUESTER)
            ),
            Routed::Unavailable(HostUnavailableReason::Busy)
        );
        // Other requesters still have room, until the host's 32 are used.
        let mut sent = MAX_OUTSTANDING_PER_REQUESTER;
        let mut n = 0;
        while sent < MAX_OUTSTANDING_PER_HOST {
            let (r, _rx) = unbounded_channel();
            for i in 0..MAX_OUTSTANDING_PER_REQUESTER {
                if sent >= MAX_OUTSTANDING_PER_HOST {
                    break;
                }
                assert_eq!(
                    router.route(
                        "sendai",
                        attach(&format!("u{i}"), "sendai"),
                        &r,
                        &format!("c-other-{n}"),
                        spaced(i)
                    ),
                    Routed::Sent
                );
                sent += 1;
            }
            n += 1;
        }
        let (r, _rx) = unbounded_channel();
        assert_eq!(
            router.route("sendai", attach("late", "sendai"), &r, "c-late", spaced(0)),
            Routed::Unavailable(HostUnavailableReason::Busy),
            "the 33rd outstanding id for the host"
        );
        let mut requests = 0;
        while host_rx.try_recv().is_ok() {
            requests += 1;
        }
        assert_eq!(
            requests, MAX_OUTSTANDING_PER_HOST,
            "no 33rd request went down"
        );
    }

    #[test]
    fn one_requester_cannot_take_all_of_a_hosts_slots() {
        const { assert!(MAX_OUTSTANDING_PER_REQUESTER < MAX_OUTSTANDING_PER_HOST) };
    }

    fn issue(
        router: &Router,
        verb_msg: ClientMsg,
        host: &str,
    ) -> (
        String,
        UnboundedSender<ServerMsg>,
        tokio::sync::mpsc::UnboundedReceiver<ServerMsg>,
    ) {
        let (tx, rx) = unbounded_channel();
        if let ClientMsg::SessionAttach { tag, .. } = &verb_msg {
            publish(router, host, tag);
        }
        assert_eq!(
            router.route(host, verb_msg, &tx, "c1", Instant::now()),
            Routed::Sent
        );
        let id = router
            .inner
            .lock()
            .unwrap()
            .out
            .keys()
            .next()
            .unwrap()
            .clone();
        (id, tx, rx)
    }

    #[test]
    fn a_card_is_delivered_only_to_an_attach_that_asked_from_a_device_that_holds_act_and_is_accepted(
    ) {
        let card = |text: &str| -> ServerMsg {
            let card: crate::approvals::device::DeviceApprovalCardWire =
                serde_json::from_value(serde_json::json!({
                    "card_id": "c".repeat(43), "stall_id": "s".repeat(16), "nonce": "n".repeat(22),
                    "card_digest": "d".repeat(43), "agent": {"name": "Cody"}, "tool_name": "Bash",
                    "display_name": "Bash", "tool_kind": "bash", "mcp": null,
                    "display": {"lines": [{"number": 1, "kind": "command",
                                "segments": [{"text": text, "kind": "plain"}]}],
                                "invisible_count": 0, "non_ascii_count": 0, "unparsed": false},
                    "text_omitted": false, "cwd": null, "reason_kind": "other",
                    "description": null, "preview": null, "created_at_ms": 1,
                    "deadline_at_ms": 2, "deny_only": null
                }))
                .unwrap();
            // The digest a real card carries.
            let mut card = card;
            card.card_digest = crate::approvals::device::card_digest(&card);
            ServerMsg::SessionApprovalCard {
                tag: "t".into(),
                host: Some("sendai".into()),
                card,
            }
        };
        let gate = ServerMsg::SessionDeviceGate {
            tag: "t".into(),
            host: Some("sendai".into()),
            open: true,
            approvals: Some(crate::approvals::device::ApprovalsGate::Open),
            images: None,
        };
        let tags = SensitiveTags::default();
        let sendai = rec("sendai", Egress::Personal);
        // (asked for cards, device id, holds Act, host accepts, message, delivered)
        let secret = "curl -H 'Authorization: Bearer ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8' x";
        #[allow(clippy::type_complexity)]
        let cases: Vec<(bool, Option<&str>, bool, bool, ServerMsg, bool)> = vec![
            (true, Some("d1"), true, true, card("ls"), true),
            (true, Some("d1"), true, true, gate.clone(), true),
            // The attach did not ask for cards.
            (false, Some("d1"), true, true, card("ls"), false),
            (false, Some("d1"), true, true, gate.clone(), false),
            // The device holds no Act now (a View-tier token (wire value `watch`), a pending raise).
            (true, Some("d1"), false, true, card("ls"), false),
            (true, Some("d1"), false, true, gate.clone(), false),
            // The host does not accept it.
            (true, Some("d1"), true, false, card("ls"), false),
            // No device behind the attach (a local peer).
            (true, None, true, true, card("ls"), false),
            // A card the chat redactor would change.
            (true, Some("d1"), true, true, card(secret), false),
        ];
        for (n, (asked, device, holds, accepts, msg, delivered)) in cases.into_iter().enumerate() {
            let router = Router::new();
            let (host_tx, _host_rx) = unbounded_channel();
            router.register("sendai", Egress::Personal, host_tx);
            publish(&router, "sendai", "t");
            let (tx, mut rx) = unbounded_channel();
            let attach = ClientMsg::SessionAttach {
                tag: "t".into(),
                host: Some("sendai".into()),
                approval_cards: asked,
            };
            assert_eq!(
                router.route_for_device("sendai", attach, &tx, "c1", Instant::now(), device),
                Routed::Sent
            );
            let id = router
                .inner
                .lock()
                .unwrap()
                .out
                .keys()
                .next()
                .unwrap()
                .clone();
            let got = router.accept_routed_reply_for(
                &sendai,
                &id,
                msg,
                &tags,
                Instant::now(),
                &|_| holds,
                &|_, _| accepts,
            );
            if delivered {
                assert_eq!(got, Ok(()), "case {n}");
                assert!(rx.try_recv().is_ok(), "case {n}: delivered");
            } else {
                assert_eq!(got, Err(ReplyDrop::ApprovalCard), "case {n}");
                assert!(rx.try_recv().is_err(), "case {n}: nothing was delivered");
            }
        }
        // The old entry point has no hub to ask: it never delivers a card.
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        publish(&router, "sendai", "t");
        let (tx, _rx) = unbounded_channel();
        router.route_for_device(
            "sendai",
            ClientMsg::SessionAttach {
                tag: "t".into(),
                host: Some("sendai".into()),
                approval_cards: true,
            },
            &tx,
            "c1",
            Instant::now(),
            Some("d1"),
        );
        let id = router
            .inner
            .lock()
            .unwrap()
            .out
            .keys()
            .next()
            .unwrap()
            .clone();
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, card("ls"), &tags, Instant::now()),
            Err(ReplyDrop::ApprovalCard)
        );
    }

    /// A card for `tag`, as the satellite sends it.
    fn card_for(tag: &str) -> ServerMsg {
        let mut card: crate::approvals::device::DeviceApprovalCardWire =
            serde_json::from_value(serde_json::json!({
                "card_id": "c".repeat(43), "stall_id": "s".repeat(16), "nonce": "n".repeat(22),
                "card_digest": "d".repeat(43), "agent": {"name": "Cody"}, "tool_name": "Bash",
                "display_name": "Bash", "tool_kind": "bash", "mcp": null,
                "display": {"lines": [{"number": 1, "kind": "command",
                            "segments": [{"text": "ls", "kind": "plain"}]}],
                            "invisible_count": 0, "non_ascii_count": 0, "unparsed": false},
                "text_omitted": false, "cwd": null, "reason_kind": "other",
                "description": null, "preview": null, "created_at_ms": 1,
                "deadline_at_ms": 2, "deny_only": null
            }))
            .unwrap();
        card.card_digest = crate::approvals::device::card_digest(&card);
        ServerMsg::SessionApprovalCard {
            tag: tag.into(),
            host: Some("sendai".into()),
            card,
        }
    }

    fn registry_of(host: &str, tags: &[&str]) -> ServerMsg {
        ServerMsg::FocusRegistryUpdated {
            focuses: tags
                .iter()
                .map(|t| {
                    serde_json::from_value(serde_json::json!({
                        "tag": t, "display_name": "d", "agent_name": "cody", "is_built_in": false,
                    }))
                    .unwrap()
                })
                .collect(),
            host: Some(host.into()),
        }
    }

    /// How the primary decides a card may go on: the card's tag is a real tag
    /// the host publishes right now. The satellite lists a session it holds from
    /// devices (kept, remote-shell evidence, a protected repo, anything) under an
    /// opaque id, so a held session can never satisfy it; and the primary's own
    /// sensitive-tag registry is not consulted (it knows nothing of that Mac).
    #[test]
    fn a_card_is_delivered_only_for_a_real_tag_the_host_publishes_now() {
        let sendai = rec("sendai", Egress::Personal);
        let deliver = |setup: &dyn Fn(&Router), primary_tags: &SensitiveTags| -> bool {
            let router = Router::new();
            let (host_tx, _host_rx) = unbounded_channel();
            router.register("sendai", Egress::Personal, host_tx);
            publish(&router, "sendai", "t");
            let (tx, mut rx) = unbounded_channel();
            let attach = ClientMsg::SessionAttach {
                tag: "t".into(),
                host: Some("sendai".into()),
                approval_cards: true,
            };
            assert_eq!(
                router.route_for_device("sendai", attach, &tx, "c1", Instant::now(), Some("d1")),
                Routed::Sent
            );
            let id = router
                .inner
                .lock()
                .unwrap()
                .out
                .keys()
                .next()
                .unwrap()
                .clone();
            setup(&router);
            let got = router.accept_routed_reply_for(
                &sendai,
                &id,
                card_for("t"),
                primary_tags,
                Instant::now(),
                &|_| true,
                &|_, _| true,
            );
            match got {
                Ok(()) => rx.try_recv().is_ok(),
                Err(why) => {
                    assert_eq!(why, ReplyDrop::ApprovalCard);
                    assert!(rx.try_recv().is_err(), "nothing was delivered");
                    false
                }
            }
        };
        let nothing = SensitiveTags::default();
        assert!(deliver(&|_| {}, &nothing), "a published real tag");
        // The primary's own registry has nothing to say about the satellite's tag.
        let primary_marked = SensitiveTags::default();
        primary_marked.mark_tag("t");
        assert!(deliver(&|_| {}, &primary_marked), "the primary's own marks");
        // The satellite re-held the session: it republished it under an opaque
        // id, and the real tag is gone from the list.
        assert!(
            !deliver(
                &|r| r.observe_published(
                    "sendai",
                    &registry_of("sendai", &["focus-0123456789abcdef"])
                ),
                &nothing
            ),
            "re-held while the card was outstanding"
        );
        // The list was replaced by one that does not name it.
        assert!(!deliver(
            &|r| r.observe_published("sendai", &registry_of("sendai", &[])),
            &nothing
        ));
        // A host that has no list (it was dropped, or never sent one).
        assert!(!deliver(
            &|r| {
                r.inner.lock().unwrap().published.remove("sendai");
            },
            &nothing
        ));
    }

    #[test]
    fn a_card_for_an_opaque_id_the_host_published_is_never_delivered() {
        let router = Router::new();
        let sendai = rec("sendai", Egress::Personal);
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        // A held session is published as `focus-<16 hex>`; the primary routes an
        // attach for any published tag, so the card check is the one that holds.
        let opaque = "focus-0123456789abcdef";
        publish(&router, "sendai", opaque);
        let (tx, mut rx) = unbounded_channel();
        let attach = ClientMsg::SessionAttach {
            tag: opaque.into(),
            host: Some("sendai".into()),
            approval_cards: true,
        };
        router.route_for_device("sendai", attach, &tx, "c1", Instant::now(), Some("d1"));
        let id = router
            .inner
            .lock()
            .unwrap()
            .out
            .keys()
            .next()
            .unwrap()
            .clone();
        assert_eq!(
            router.accept_routed_reply_for(
                &sendai,
                &id,
                card_for(opaque),
                &SensitiveTags::default(),
                Instant::now(),
                &|_| true,
                &|_, _| true,
            ),
            Err(ReplyDrop::ApprovalCard)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_reply_is_accepted_only_for_the_issued_id_host_and_variant() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(
            &router,
            ClientMsg::SessionList {
                host: Some("sendai".into()),
            },
            "sendai",
        );
        let list = |host: Option<&str>| ServerMsg::SessionListResp {
            sessions: vec![],
            host: host.map(String::from),
        };
        let now = Instant::now();
        let sendai = rec("sendai", Egress::Personal);
        // Unknown id.
        assert_eq!(
            router.accept_routed_reply(&sendai, "nope", list(Some("sendai")), &tags, now),
            Err(ReplyDrop::UnknownId)
        );
        // Another host's uplink.
        assert_eq!(
            router.accept_routed_reply(
                &rec("kobe", Egress::Personal),
                &id,
                list(Some("kobe")),
                &tags,
                now
            ),
            Err(ReplyDrop::ForeignHost)
        );
        // Wrong variant for the verb.
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, ServerMsg::Pong, &tags, now),
            Err(ReplyDrop::WrongVariant)
        );
        assert_eq!(
            router.accept_routed_reply(
                &sendai,
                &id,
                ServerMsg::Devices {
                    devices: vec![],
                    hosts: vec![]
                },
                &tags,
                now
            ),
            Err(ReplyDrop::WrongVariant)
        );
        // A host field that is not the record's.
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, list(Some("kobe")), &tags, now),
            Err(ReplyDrop::WrongHostField)
        );
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, list(None), &tags, now),
            Err(ReplyDrop::WrongHostField)
        );
        assert!(rx.try_recv().is_err(), "nothing was delivered so far");
        // The honest reply reaches the requester, and retires the id.
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, list(Some("sendai")), &tags, now),
            Ok(())
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(ServerMsg::SessionListResp { .. })
        ));
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, list(Some("sendai")), &tags, now),
            Err(ReplyDrop::UnknownId),
            "a single-answer id is spent"
        );
    }

    #[test]
    fn an_expired_id_is_refused() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, _rx) = issue(
            &router,
            ClientMsg::SessionList {
                host: Some("sendai".into()),
            },
            "sendai",
        );
        let later = Instant::now() + Duration::from_secs(11);
        assert_eq!(
            router.accept_routed_reply(
                &rec("sendai", Egress::Personal),
                &id,
                ServerMsg::SessionListResp {
                    sessions: vec![],
                    host: Some("sendai".into())
                },
                &tags,
                later
            ),
            Err(ReplyDrop::Expired)
        );
    }

    #[test]
    fn a_work_record_never_has_a_reply_accepted() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, _rx) = issue(
            &router,
            ClientMsg::SessionList {
                host: Some("sendai".into()),
            },
            "sendai",
        );
        assert_eq!(
            router.accept_routed_reply(
                &rec("sendai", Egress::Work),
                &id,
                ServerMsg::SessionListResp {
                    sessions: vec![],
                    host: Some("sendai".into())
                },
                &tags,
                Instant::now()
            ),
            Err(ReplyDrop::WorkHost)
        );
    }

    #[test]
    fn a_reply_about_a_different_focus_than_the_request_is_dropped() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        let state = |tag: &str| ServerMsg::SessionState {
            tag: tag.into(),
            state: crate::ipc::stream_json::SessionState::Idle,
            host: Some("sendai".into()),
        };
        // Well formed, for this host, and the right variant: only the focus
        // is wrong.
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, state("cody-2"), &tags, Instant::now()),
            Err(ReplyDrop::WrongTag)
        );
        assert!(rx.try_recv().is_err(), "nothing reached the requester");
        // The id is still live, and the reply about the asked focus gets by.
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, state("cody-1"), &tags, Instant::now()),
            Ok(())
        );
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::SessionState { .. })));
    }

    /// The `MsgTag::Missing => Err(WrongTag)` arm of `accept_routed_reply` is
    /// UNREACHABLE today: `Missing` is what `server_msg_tag` says of a frame
    /// whose focus tag is optional and absent (and of the never-constructed
    /// `SessionPermissionRequest`), and `reply_allowed` admits none of those
    /// for any verb, so `WrongVariant` always fires first. This pins that: if
    /// a verb ever admits a variant that can come without a tag, the arm
    /// becomes live and this fails, so the arm gets a test of its own.
    #[test]
    fn no_reply_a_verb_admits_can_be_classified_as_missing_a_tag() {
        let samples: Vec<(&str, ServerMsg)> = [
            (
                "SessionListResp",
                serde_json::json!({"type": "session_list_resp", "sessions": []}),
            ),
            (
                "FocusListResp",
                serde_json::json!({"type": "focus_list_resp", "focuses": []}),
            ),
            (
                "SessionModelState",
                serde_json::json!({"type": "session_model_state", "tag": "t", "running": false}),
            ),
            (
                "ActivitySnapshot",
                serde_json::json!({"type": "activity_snapshot", "tag": "t", "streams": []}),
            ),
            (
                "SessionTurns",
                serde_json::json!({"type": "session_turns", "tag": "t", "turns": []}),
            ),
            (
                "SessionTurnDelta",
                serde_json::json!({"type": "session_turn_delta", "tag": "t",
                "delta": {"delta": "turn_errored", "turn_id": "t0", "message": "x"}}),
            ),
            (
                "SessionTurnOrigin",
                serde_json::json!({"type": "session_turn_origin", "tag": "t",
                "turn_id": "t0", "origin": {"type": "task_wake", "items": [], "omitted": 0}}),
            ),
            (
                "SessionState",
                serde_json::json!({"type": "session_state", "tag": "t", "state": "idle"}),
            ),
            (
                "SessionBridge",
                serde_json::json!({"type": "session_bridge", "tag": "t", "connected": true}),
            ),
            (
                "SessionAttachRefused",
                serde_json::json!({"type": "session_attach_refused", "tag": "t",
                "reason": "stays_on_host"}),
            ),
            (
                "SessionQuestionState",
                serde_json::json!({"type": "session_question_state", "tag": "t",
                "turn_id": "t0", "block_index": 0,
                "state": {"kind": "open", "answerable": true}}),
            ),
            (
                "SessionApprovalStall",
                serde_json::json!({"type": "session_approval_stall", "tag": "t",
                "stall_id": "abcdefghijklmnop", "tool": "Bash", "target": "git",
                "state": "waiting"}),
            ),
            (
                "SessionDeviceGate",
                serde_json::json!({"type": "session_device_gate", "tag": "t", "open": true}),
            ),
            (
                "SessionApprovalCard",
                serde_json::json!({"type": "session_approval_card", "tag": "t", "host": "h",
                    "card": {
                        "card_id": "c".repeat(43), "stall_id": "s".repeat(16),
                        "nonce": "n".repeat(22), "card_digest": "d".repeat(43),
                        "agent": {"name": "Cody"}, "tool_name": "Bash", "display_name": "Bash",
                        "tool_kind": "bash", "mcp": null,
                        "display": {"lines": [], "invisible_count": 0, "non_ascii_count": 0,
                                    "unparsed": false},
                        "text_omitted": false, "cwd": null, "reason_kind": "other",
                        "description": null, "preview": null, "created_at_ms": 1,
                        "deadline_at_ms": 2, "deny_only": null}}),
            ),
        ]
        .into_iter()
        .map(|(name, v)| (name, decoded(v)))
        .collect();
        let verbs = [
            Verb::SessionList,
            Verb::FocusList,
            Verb::SessionModelGet,
            Verb::ActivitySnapshot,
            Verb::SessionAttach,
            Verb::SessionDetach,
        ];
        for (name, msg) in &samples {
            assert!(
                verbs.iter().any(|v| reply_allowed(*v, msg)),
                "{name} is in this list but no verb admits it: keep the list in step"
            );
            assert_ne!(server_msg_tag(msg), MsgTag::Missing, "{name}");
        }
        // Every variant `reply_allowed` names (other than the two refusals,
        // which carry no tag) has a sample above: a newly admitted variant
        // must be added to the list before this passes.
        let source = include_str!("router.rs");
        let start = source.find("pub fn reply_allowed(").unwrap();
        let end = start
            + source[start..]
                .find("/// Why a routed reply was dropped.")
                .unwrap();
        let named: std::collections::BTreeSet<&str> = source[start..end]
            .split("ServerMsg::")
            .skip(1)
            .map(|rest| {
                let n = rest
                    .find(|c: char| !c.is_alphanumeric())
                    .unwrap_or(rest.len());
                &rest[..n]
            })
            .filter(|n| !matches!(*n, "Error" | "Withheld"))
            .collect();
        let sampled: std::collections::BTreeSet<&str> = samples.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            named, sampled,
            "reply_allowed admits a variant with no sample"
        );
    }

    #[test]
    fn an_attach_id_stays_live_for_deltas_until_detached() {
        let router = Router::new();
        let (host_tx, mut host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        let state = |s: &str| ServerMsg::SessionState {
            tag: "cody-1".into(),
            state: if s == "idle" {
                crate::ipc::stream_json::SessionState::Idle
            } else {
                crate::ipc::stream_json::SessionState::MidTurn
            },
            host: Some("sendai".into()),
        };
        for _ in 0..3 {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, state("idle"), &tags, Instant::now()),
                Ok(())
            );
        }
        assert!(rx.try_recv().is_ok());
        // A refusal retires it.
        assert_eq!(
            router.accept_routed_reply(
                &sendai,
                &id,
                ServerMsg::Error {
                    message: "no".into()
                },
                &tags,
                Instant::now()
            ),
            Ok(())
        );
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, state("idle"), &tags, Instant::now()),
            Err(ReplyDrop::UnknownId)
        );
        // Re-attach, then the requester going away detaches on the host.
        while host_rx.try_recv().is_ok() {}
        assert_eq!(
            router.route(
                "sendai",
                attach("cody-1", "sendai"),
                &tx,
                "c1",
                Instant::now()
            ),
            Routed::Sent
        );
        while host_rx.try_recv().is_ok() {}
        router.drop_requester("c1");
        match host_rx.try_recv().unwrap() {
            UplinkFrame::Request {
                msg: ClientMsg::SessionDetach { tag, .. },
                ..
            } => {
                assert_eq!(tag, "cody-1")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(router.outstanding(), 0);
    }

    #[test]
    fn an_uplink_ending_drops_its_ids_and_a_newer_uplink_survives() {
        let router = Router::new();
        let (a_tx, _a) = unbounded_channel();
        let first = router.register("sendai", Egress::Personal, a_tx);
        let (b_tx, _b) = unbounded_channel();
        let second = router.register("sendai", Egress::Personal, b_tx);
        router.unregister("sendai", first);
        assert!(router.is_connected("sendai"), "the newer uplink stays");
        router.unregister("sendai", second);
        assert!(!router.is_connected("sendai"));
        match router.hosts_msg() {
            ServerMsg::Hosts { hosts } => assert!(hosts.is_empty()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unregister_says_whether_the_ending_connection_was_still_the_hosts_uplink() {
        let router = Router::new();
        let (a_tx, _a) = unbounded_channel();
        let first = router.register("sendai", Egress::Personal, a_tx);
        let (b_tx, _b) = unbounded_channel();
        let second = router.register("sendai", Egress::Personal, b_tx);
        assert!(
            !router.unregister("sendai", first),
            "the replaced uplink was no longer the host's"
        );
        assert!(router.is_connected("sendai"));
        assert!(
            !router.unregister("never-connected", second),
            "a host that is not connected"
        );
        assert!(router.unregister("sendai", second), "the current uplink");
        assert!(!router.unregister("sendai", second), "it is already gone");
    }

    #[test]
    fn a_satellite_can_name_nothing_but_the_records_host() {
        let tags = SensitiveTags::default();
        let kobe = rec("kobe", Egress::Personal);
        let jobs = |host: Option<&str>| ServerMsg::MotherJobs {
            jobs: vec![],
            host: host.map(String::from),
        };
        assert!(ingest_from_satellite(&kobe, jobs(Some("kobe")), &tags).is_ok());
        for host in [Some("sendai"), None, Some("KOBE")] {
            assert_eq!(
                ingest_from_satellite(&kobe, jobs(host), &tags).unwrap_err(),
                IngestDrop::WrongHost,
                "{host:?}"
            );
        }
    }

    // ── a focus's label and summary at the primary's ingest ──────────────────

    fn kobe_focus(label: Option<&str>, summary: Option<&str>) -> crate::ipc::protocol::FocusMeta {
        serde_json::from_value(serde_json::json!({
            "tag": "cody-b", "display_name": "Cody", "agent_name": "cody",
            "is_built_in": false, "label": label, "session_summary": summary,
        }))
        .unwrap()
    }

    /// The three frames that carry focus metadata, from host `host`.
    fn focus_frames_from(
        host: &str,
        meta: &crate::ipc::protocol::FocusMeta,
    ) -> Vec<(&'static str, ServerMsg)> {
        let host = Some(host.to_string());
        vec![
            (
                "FocusCreated",
                ServerMsg::FocusCreated {
                    meta: meta.clone(),
                    host: host.clone(),
                },
            ),
            (
                "FocusRegistryUpdated",
                ServerMsg::FocusRegistryUpdated {
                    focuses: vec![meta.clone()],
                    host: host.clone(),
                },
            ),
            (
                "FocusListResp",
                ServerMsg::FocusListResp {
                    focuses: vec![meta.clone()],
                    host,
                },
            ),
        ]
    }

    fn json_of(msg: &ServerMsg) -> serde_json::Value {
        serde_json::to_value(msg).unwrap()
    }

    #[test]
    fn a_personal_satellites_already_redacted_bounded_focus_text_is_ingested_unchanged() {
        let tags = SensitiveTags::default();
        let kobe = rec("kobe", Egress::Personal);
        let (marked, _) = crate::terminal::redact::Redactor::new()
            .redact("Deploy with ghp_FAKEfakeFAKEfake0123456789abcd now");
        let at_label_cap = "L".repeat(crate::ipc::peer::FOCUS_LABEL_MAX_CHARS);
        let at_summary_cap = "S".repeat(crate::ipc::peer::FOCUS_SUMMARY_MAX_CHARS);
        let cut_label = format!(
            "{}…",
            "L".repeat(crate::ipc::peer::FOCUS_LABEL_MAX_CHARS - 1)
        );
        let cut_summary = format!(
            "{}…",
            "S".repeat(crate::ipc::peer::FOCUS_SUMMARY_MAX_CHARS - 1)
        );
        let cases = [
            (
                "clean",
                "PROJ-9".to_string(),
                "Refactor the router".to_string(),
            ),
            ("already redacted", marked.clone(), marked),
            ("exactly at the caps", at_label_cap, at_summary_cap),
            ("already cut", cut_label, cut_summary),
        ];
        for (name, label, summary) in cases {
            let meta = kobe_focus(Some(&label), Some(&summary));
            for (frame, msg) in focus_frames_from("kobe", &meta) {
                let before = json_of(&msg);
                let admitted = ingest_from_satellite(&kobe, msg, &tags)
                    .unwrap_or_else(|e| panic!("{name} / {frame}: refused {e:?}"));
                assert_eq!(json_of(&admitted), before, "{name} / {frame}: rewritten");
            }
        }
    }

    #[test]
    fn a_personal_satellites_focus_frame_with_text_the_network_filter_would_change_is_refused() {
        let tags = SensitiveTags::default();
        let kobe = rec("kobe", Egress::Personal);
        let cases: Vec<(&str, Option<String>, Option<String>)> = vec![
            (
                "an unredacted token in the summary",
                None,
                Some("run with ghp_FAKEfakeFAKEfake0123456789abcd".into()),
            ),
            (
                "an unredacted token in the label",
                Some("ghp_FAKEfakeFAKEfake0123456789abcd".into()),
                None,
            ),
            (
                "an unredacted bearer token",
                Some("Bearer fakeFAKE0123456789tokenvalue".into()),
                None,
            ),
            (
                "a multi-line summary",
                None,
                Some("first line\nsecond line".into()),
            ),
            (
                "a summary with a doubled space",
                None,
                Some("first  second".into()),
            ),
            (
                "a label one past the cap",
                Some("L".repeat(crate::ipc::peer::FOCUS_LABEL_MAX_CHARS + 1)),
                None,
            ),
            (
                "a summary one past the cap",
                None,
                Some("S".repeat(crate::ipc::peer::FOCUS_SUMMARY_MAX_CHARS + 1)),
            ),
            ("a whitespace-only label", Some("  ".into()), None),
            ("a whitespace-only summary", None, Some("\n".into())),
        ];
        for (name, label, summary) in cases {
            let meta = kobe_focus(label.as_deref(), summary.as_deref());
            for (frame, msg) in focus_frames_from("kobe", &meta) {
                assert_eq!(
                    ingest_from_satellite(&kobe, msg, &tags).unwrap_err(),
                    IngestDrop::Egress,
                    "{name} / {frame}"
                );
            }
        }
    }

    #[test]
    fn a_personal_satellites_focus_frame_with_a_project_path_is_still_refused() {
        let tags = SensitiveTags::default();
        let mut meta = kobe_focus(Some("PROJ-9"), None);
        meta.project_path = Some("/Users/x/repo".into());
        for (frame, msg) in focus_frames_from("kobe", &meta) {
            assert_eq!(
                ingest_from_satellite(&rec("kobe", Egress::Personal), msg, &tags).unwrap_err(),
                IngestDrop::Egress,
                "{frame}"
            );
        }
    }

    #[test]
    fn a_personal_satellites_text_on_a_sensitive_focus_is_refused() {
        let tags = SensitiveTags::default();
        tags.mark_tag("cody-b");
        let meta = kobe_focus(Some("LABEL-SECRET"), Some("SUMMARY-SECRET"));
        for (frame, msg) in focus_frames_from("kobe", &meta) {
            assert_eq!(
                ingest_from_satellite(&rec("kobe", Egress::Personal), msg, &tags).unwrap_err(),
                IngestDrop::Egress,
                "{frame}"
            );
        }
    }

    #[test]
    fn ingest_judges_a_session_the_owner_shares_with_devices_by_the_raw_registry() {
        use crate::ipc::device_sharing::{MarkCode, MarkReason};
        let tags = SensitiveTags::default();
        tags.mark_tag_for(
            "cody-b",
            MarkReason::new(MarkCode::WorkItem, chrono::Utc::now()),
        );
        tags.apply_setting(true, false);
        let meta = kobe_focus(None, None);
        for (frame, msg) in focus_frames_from("kobe", &meta) {
            // The view a paired device is given opens the session ...
            assert!(
                ingest_from_satellite(
                    &rec("kobe", Egress::Personal),
                    msg.clone(),
                    &tags.for_devices()
                )
                .is_ok(),
                "{frame}: the device view opens the session (the test is not vacuous)"
            );
            // ... the registry the primary's ingest holds a satellite to does not.
            assert_eq!(
                ingest_from_satellite(&rec("kobe", Egress::Personal), msg, &tags).unwrap_err(),
                IngestDrop::Egress,
                "{frame}"
            );
        }
    }

    #[test]
    fn a_work_satellites_focus_frame_with_a_label_or_summary_is_refused_for_its_shape() {
        let tags = SensitiveTags::default();
        let kobe = rec("kobe", Egress::Work);
        // Valid in every other respect: a pseudonymous `f-<hex8>` tag and a
        // display name equal to the agent name. Only the text can be at fault.
        let work_shaped = |label: Option<&str>, summary: Option<&str>| {
            let mut meta = kobe_focus(label, summary);
            meta.tag = "f-0a1b2c3d".into();
            meta.display_name = meta.agent_name.clone();
            meta
        };
        for (frame, msg) in focus_frames_from("kobe", &work_shaped(None, None)) {
            assert!(
                ingest_from_satellite(&kobe, msg, &tags).is_ok(),
                "a text-free, well-shaped {frame} is accepted"
            );
        }
        for (label, summary) in [
            (Some("PROJ-9"), None),
            (None, Some("Refactor the router")),
            (Some("PROJ-9"), Some("Refactor the router")),
        ] {
            for (frame, msg) in focus_frames_from("kobe", &work_shaped(label, summary)) {
                assert_eq!(
                    ingest_from_satellite(&kobe, msg, &tags).unwrap_err(),
                    IngestDrop::Shape,
                    "{label:?}/{summary:?} / {frame}"
                );
            }
        }
    }

    #[test]
    fn a_focus_text_ingested_from_a_personal_satellite_reaches_a_paired_device_and_no_one_less() {
        let tags = SensitiveTags::default();
        let meta = kobe_focus(Some("PROJ-9"), Some("Refactor the router"));
        for (frame, msg) in focus_frames_from("kobe", &meta) {
            let admitted = ingest_from_satellite(&rec("kobe", Egress::Personal), msg, &tags)
                .unwrap_or_else(|e| panic!("{frame}: {e:?}"));
            let to_device = outbound(PeerTrust::Paired, admitted.clone(), &tags)
                .unwrap_or_else(|| panic!("{frame}: withheld from the paired device"));
            assert_eq!(
                json_of(&to_device),
                json_of(&admitted),
                "{frame}: the paired device is sent what the satellite published"
            );
            let to_tcp = outbound(PeerTrust::Tcp, admitted, &tags).unwrap();
            let json = serde_json::to_string(&to_tcp).unwrap();
            assert!(
                !json.contains("PROJ-9") && !json.contains("router"),
                "{frame}: an unauthenticated peer was sent the text: {json}"
            );
        }
    }

    #[test]
    fn a_routed_focus_list_reply_is_delivered_with_clean_text_and_refused_with_unclean_text() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(
            &router,
            ClientMsg::FocusList {
                host: Some("sendai".into()),
            },
            "sendai",
        );
        let sendai = rec("sendai", Egress::Personal);
        let now = Instant::now();
        let reply = |label: &str, summary: &str| ServerMsg::FocusListResp {
            focuses: vec![kobe_focus(Some(label), Some(summary))],
            host: Some("sendai".into()),
        };
        for (name, msg) in [
            (
                "an unredacted token",
                reply("PROJ-9", "ghp_FAKEfakeFAKEfake0123456789abcd"),
            ),
            (
                "a multi-line summary",
                reply("PROJ-9", "first line\nsecond line"),
            ),
            (
                "an overlong label",
                reply(
                    &"L".repeat(crate::ipc::peer::FOCUS_LABEL_MAX_CHARS + 1),
                    "ok",
                ),
            ),
        ] {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, msg, &tags, now),
                Err(ReplyDrop::Egress),
                "{name}"
            );
        }
        assert!(rx.try_recv().is_err(), "nothing unclean was delivered");
        let clean = reply("PROJ-9", "Refactor the router");
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, clean.clone(), &tags, now),
            Ok(())
        );
        let delivered = rx
            .try_recv()
            .expect("the clean reply reaches the requester");
        assert_eq!(json_of(&delivered), json_of(&clean));
    }

    /// What an exempted repository's work looks like after the satellite's own
    /// filter: a personal satellite whose `[uplink]` table exempts `admin-portal`.
    fn published_by_a_satellite_exempting_admin_portal() -> Vec<ServerMsg> {
        let cfg: crate::config::Config = toml::from_str(
            "host_name = \"kobe\"\n[uplink]\nurl = \"ws://primary.example:47101\"\negress = \"personal\"\nphi_repos_exempt = [\"admin-portal\"]\n",
        )
        .unwrap();
        let setup = cfg.satellite_setup().unwrap();
        let mut fwd = crate::ipc::uplink::Forwarder::new(
            setup.host.clone(),
            setup.uplink.egress,
            [7u8; 32],
            SensitiveTags::default(),
            setup.phi_repos,
            None,
        );
        let focus = |tag: &str, path: &str| -> crate::ipc::protocol::FocusMeta {
            serde_json::from_value(serde_json::json!({
                "tag": tag, "display_name": "name", "agent_name": "cody",
                "is_built_in": false, "project_path": path,
                "label": "Ledger rework", "session_summary": "Moving the ledger to the new schema",
            }))
            .unwrap()
        };
        let list = ServerMsg::FocusListResp {
            focuses: vec![
                focus("cody-ap", "/code/admin-portal"),
                focus("cody-blog", "/code/blog"),
            ],
            host: None,
        };
        let jobs: ServerMsg = serde_json::from_value(serde_json::json!({
            "type": "mother_jobs",
            "jobs": [{
                "id": "aaaaaaaa", "state": "awaiting", "title": "t",
                "repo": "/code/admin-portal", "question": "q",
                "plan_path": "/code/admin-portal/plan.md", "activity": "gate_hold",
            }],
        }))
        .unwrap();
        let count = ServerMsg::ApprovalPending {
            tag: "cody-ap".into(),
            count: 2,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        };
        [list, jobs, count]
            .into_iter()
            .map(|m| {
                fwd.publish(m)
                    .expect("the exempted repo's frame leaves the satellite")
            })
            .collect()
    }

    fn same_frame(a: &ServerMsg, b: &ServerMsg) -> bool {
        serde_json::to_value(a).unwrap() == serde_json::to_value(b).unwrap()
    }

    #[test]
    fn an_exempted_repos_frames_are_admitted_from_a_personal_satellite_and_sent_on_to_devices_unchanged(
    ) {
        let tags = SensitiveTags::default();
        let kobe = rec("kobe", Egress::Personal);
        for frame in published_by_a_satellite_exempting_admin_portal() {
            let admitted = ingest_from_satellite(&kobe, frame.clone(), &tags)
                .unwrap_or_else(|d| panic!("{d:?}: {frame:?}"));
            assert!(same_frame(&admitted, &frame), "ingest passes it as it is");
            let sent = outbound(PeerTrust::Paired, admitted, &tags)
                .unwrap_or_else(|| panic!("a device is sent {frame:?}"));
            assert!(
                same_frame(&sent, &frame),
                "the per-device filter leaves it alone"
            );
        }
    }

    #[test]
    fn the_primary_and_the_per_device_filter_judge_a_frame_by_its_tags_not_by_a_repository_list() {
        // The satellite is where a repository is recognised as PHI. Past it,
        // only the sensitive tags decide, so the same frame is refused when its
        // focus is marked sensitive.
        let frames = published_by_a_satellite_exempting_admin_portal();
        let kobe = rec("kobe", Egress::Personal);
        let tags = SensitiveTags::in_memory();
        tags.mark_tag("cody-ap");
        let count = frames
            .iter()
            .find(|m| matches!(m, ServerMsg::ApprovalPending { .. }))
            .unwrap();
        assert_eq!(
            ingest_from_satellite(&kobe, count.clone(), &tags).unwrap_err(),
            IngestDrop::Egress
        );
        assert!(outbound(PeerTrust::Tcp, count.clone(), &tags).is_none());
    }

    #[test]
    fn administrative_and_host_less_frames_are_never_ingested() {
        let tags = SensitiveTags::default();
        for egress in [Egress::Work, Egress::Personal] {
            let kobe = rec("kobe", egress);
            for msg in [
                ServerMsg::Devices {
                    devices: vec![],
                    hosts: vec![],
                },
                ServerMsg::Hosts { hosts: vec![] },
                ServerMsg::Pong,
                ServerMsg::Error {
                    message: "x".into(),
                },
                ServerMsg::DeviceUnpaired,
            ] {
                assert_eq!(
                    ingest_from_satellite(&kobe, msg, &tags).unwrap_err(),
                    IngestDrop::NeverFromSatellite
                );
            }
            for msg in [
                ServerMsg::DaemonReconnected,
                ServerMsg::Withheld {
                    topics: vec![],
                    reason: String::new(),
                },
            ] {
                assert!(ingest_from_satellite(&kobe, msg, &tags).is_err());
            }
        }
    }

    #[test]
    fn no_verb_table_admits_an_administrative_or_bookkeeping_frame() {
        let frames = [
            ServerMsg::Devices {
                devices: vec![],
                hosts: vec![],
            },
            ServerMsg::Hosts { hosts: vec![] },
            ServerMsg::Welcome {
                protocol_version: 1,
                daemon_pid: 1,
                features: vec![],
                operator_nonce: None,
                enabled_agents: None,
                disabled_agents: None,
                seq_epoch: None,
                host: None,
            },
            ServerMsg::Pong,
            ServerMsg::DeviceUnpaired,
            ServerMsg::Unauthorized { reason: "x".into() },
            ServerMsg::DeviceAdminError {
                request_id: "r".into(),
                reason: "x".into(),
            },
        ];
        for verb in [
            Verb::SessionList,
            Verb::FocusList,
            Verb::SessionModelGet,
            Verb::ActivitySnapshot,
            Verb::SessionAttach,
            Verb::SessionDetach,
        ] {
            for f in &frames {
                assert!(!reply_allowed(verb, f), "{verb:?} admits {f:?}");
            }
        }
    }

    fn decoded(v: serde_json::Value) -> ServerMsg {
        serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("decode {v}: {e}"))
    }

    fn session_row(tag: &str, agent: &str) -> serde_json::Value {
        serde_json::json!({"tag": tag, "agent_name": agent, "view_name": "a view",
            "session_id": "s-1", "alive": true, "remote_control": false, "state": "idle",
            "mcp_bridge_connected": true, "agent_turns": 4, "agent_messages": 5,
            "agent_problems": 1, "activity_epoch": "e-1"})
    }

    #[test]
    fn a_reply_the_network_filter_would_change_is_refused_and_its_trimmed_form_is_accepted() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, mut rx) = issue(
            &router,
            ClientMsg::SessionList {
                host: Some("sendai".into()),
            },
            "sendai",
        );
        let sendai = rec("sendai", Egress::Personal);
        // A session list that still names a Fred session: what a network peer
        // would never be sent.
        let untrimmed = decoded(serde_json::json!({
            "type": "session_list_resp", "host": "sendai",
            "sessions": [session_row("fred", "fred"), session_row("cody-open", "cody")]}));
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, untrimmed.clone(), &tags, Instant::now()),
            Err(ReplyDrop::Egress)
        );
        assert!(rx.try_recv().is_err(), "nothing was delivered");
        // The id is still live, and the list trimmed the way the network
        // filter trims it is what gets through.
        let trimmed = crate::ipc::peer::redact_for_network(untrimmed, &tags);
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, trimmed, &tags, Instant::now()),
            Ok(())
        );
        match rx.try_recv() {
            Ok(ServerMsg::SessionListResp { sessions, .. }) => {
                assert!(
                    sessions.iter().all(|s| s.agent_name != "fred"),
                    "{sessions:?}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_attach_id_carries_back_only_what_an_attach_produces() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        // Each is well formed for sendai and for this focus, so only the verb
        // table stands between it and the requester.
        for stray in [
            serde_json::json!({"type": "mother_jobs", "jobs": [], "host": "sendai"}),
            serde_json::json!({"type": "session_list_resp", "sessions": [], "host": "sendai"}),
            serde_json::json!({"type": "focus_list_resp", "focuses": [], "host": "sendai"}),
            serde_json::json!({"type": "session_model_state", "tag": "cody-1", "running": false}),
            serde_json::json!({"type": "perri_state", "tag": "cody-1", "host": "sendai",
                "queue": [], "current": null}),
            serde_json::json!({"type": "approval_pending", "tag": "cody-1", "count": 1,
                "host": "sendai"}),
        ] {
            let msg = decoded(stray.clone());
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, msg, &tags, Instant::now()),
                Err(ReplyDrop::WrongVariant),
                "{stray}"
            );
        }
        assert!(rx.try_recv().is_err(), "nothing reached the requester");
        // The attach is still live for what it does produce.
        assert_eq!(
            router.accept_routed_reply(
                &sendai,
                &id,
                decoded(
                    serde_json::json!({"type": "session_turns", "tag": "cody-1", "turns": [],
                    "host": "sendai"})
                ),
                &tags,
                Instant::now()
            ),
            Ok(())
        );
        assert!(matches!(rx.try_recv(), Ok(ServerMsg::SessionTurns { .. })));
    }

    #[test]
    fn no_pane_content_can_be_carried_back_on_an_attach_id() {
        use crate::ipc::protocol::PaneContentWire;
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        let pane = |content| ServerMsg::PaneContent {
            tag: "cody-1".into(),
            pane_id: "report".into(),
            content,
            freshness: None,
            address: None,
            author: None,
        };
        // A routed attach is a chat: neither a document pane (local-only) nor
        // plain text pane content is carried.
        let document = PaneContentWire::Document {
            title: "Huey".into(),
            banner: None,
            blocks: vec![],
            actions: vec![],
        };
        for content in [document, PaneContentWire::Text { text: "hi".into() }] {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, pane(content), &tags, Instant::now()),
                Err(ReplyDrop::WrongVariant)
            );
        }
        assert!(rx.try_recv().is_err(), "a pane reached the requester");
    }

    const GH: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

    fn turns_with(content: &str, host: Option<&str>) -> ServerMsg {
        ServerMsg::SessionTurns {
            tag: "cody-1".into(),
            turns: vec![crate::ipc::stream_json::Turn {
                id: "t0".into(),
                user_input: "hi".into(),
                timestamp: None,
                blocks: vec![crate::ipc::stream_json::TurnBlock::ToolResult {
                    content: content.into(),
                    is_error: false,
                    tool_use_id: None,
                    ts: None,
                    parent_tool_use_id: None,
                }],
                is_complete: true,
                origin: None,
                user_parts: Vec::new(),
                sent_from: None,
                image_count: 0,
            }],
            host: host.map(String::from),
        }
    }

    #[test]
    fn a_transcript_the_trimming_would_change_is_dropped_and_the_trimmed_one_accepted() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        // An unredacted secret in tool output.
        let leaky = turns_with(&format!("token {GH}"), Some("sendai"));
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, leaky.clone(), &tags, Instant::now()),
            Err(ReplyDrop::NotChatSafe)
        );
        // A 100 KiB tool result.
        let big = turns_with(&"b".repeat(100 * 1024), Some("sendai"));
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, big.clone(), &tags, Instant::now()),
            Err(ReplyDrop::NotChatSafe)
        );
        assert!(rx.try_recv().is_err(), "nothing reached the requester");
        // The same frames, trimmed, get through (and the id is still live).
        for frame in [leaky, big] {
            let trimmed = chat_safe::chat_safe(frame, "sendai");
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, trimmed, &tags, Instant::now()),
                Ok(())
            );
            assert!(matches!(rx.try_recv(), Ok(ServerMsg::SessionTurns { .. })));
        }
    }

    #[test]
    fn every_transcript_variant_is_held_to_the_trimming_and_to_the_host_field() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, _rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        // No host: the transcript frames now carry one, and it must be the record's.
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, turns_with("ok", None), &tags, Instant::now()),
            Err(ReplyDrop::WrongHostField)
        );
        let long = "x".repeat(40 * 1024);
        let delta = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: crate::ipc::stream_json::TurnDelta::BlockAppended {
                turn_id: "t0".into(),
                block: crate::ipc::stream_json::TurnBlock::text(long),
            },
            host: Some("sendai".into()),
        };
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, delta, &tags, Instant::now()),
            Err(ReplyDrop::NotChatSafe)
        );
        let origin = ServerMsg::SessionTurnOrigin {
            tag: "cody-1".into(),
            turn_id: "t0".into(),
            origin: crate::ipc::stream_json::TurnOrigin::LocalCommand {
                command: "/x".into(),
                args: String::new(),
                output: format!("out {GH}"),
                stream: "stdout".into(),
                truncated: false,
                compact: None,
            },
            host: Some("sendai".into()),
        };
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, origin, &tags, Instant::now()),
            Err(ReplyDrop::NotChatSafe)
        );
    }

    #[test]
    fn a_work_hosts_transcript_reply_is_dropped_as_a_work_host() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let frame = chat_safe::chat_safe(turns_with("ok", Some("sendai")), "sendai");
        assert_eq!(
            router.accept_routed_reply(
                &rec("sendai", Egress::Work),
                &id,
                frame,
                &tags,
                Instant::now()
            ),
            Err(ReplyDrop::WorkHost)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn an_attach_refusal_is_delivered_and_retires_the_id() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        let refusal = |tag: &str, host: Option<&str>| ServerMsg::SessionAttachRefused {
            tag: tag.into(),
            host: host.map(String::from),
            reason: AttachRefusal::Resync,
            kept: None,
        };
        // Held to the request's focus and the record's host like any reply.
        assert_eq!(
            router.accept_routed_reply(
                &sendai,
                &id,
                refusal("cody-2", Some("sendai")),
                &tags,
                Instant::now()
            ),
            Err(ReplyDrop::WrongTag)
        );
        assert_eq!(
            router.accept_routed_reply(
                &sendai,
                &id,
                refusal("cody-1", Some("kobe")),
                &tags,
                Instant::now()
            ),
            Err(ReplyDrop::WrongHostField)
        );
        assert_eq!(
            router.accept_routed_reply(
                &sendai,
                &id,
                refusal("cody-1", Some("sendai")),
                &tags,
                Instant::now()
            ),
            Ok(())
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(ServerMsg::SessionAttachRefused {
                reason: AttachRefusal::Resync,
                ..
            })
        ));
        assert_eq!(router.outstanding(), 0, "the refusal retired the attach id");
    }

    #[test]
    fn an_attach_for_a_tag_the_host_never_published_is_refused_by_the_primary() {
        let router = Router::new();
        let (host_tx, mut host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let (req_tx, mut req_rx) = unbounded_channel();
        let now = Instant::now();
        // Nothing published yet.
        assert_eq!(
            router.route("sendai", attach("cody-1", "sendai"), &req_tx, "c1", now),
            Routed::Refused
        );
        match req_rx.try_recv() {
            Ok(ServerMsg::SessionAttachRefused {
                tag, host, reason, ..
            }) => {
                assert_eq!(
                    (tag.as_str(), host.as_deref(), reason),
                    ("cody-1", Some("sendai"), AttachRefusal::StaysOnHost)
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(host_rx.try_recv().is_err(), "nothing went down to the host");
        assert_eq!(router.outstanding(), 0);
        // Another focus is published; this one still is not.
        publish(&router, "sendai", "cody-2");
        assert_eq!(
            router.route("sendai", attach("cody-1", "sendai"), &req_tx, "c1", now),
            Routed::Refused
        );
        assert_eq!(
            router.route("sendai", attach("cody-2", "sendai"), &req_tx, "c1", now),
            Routed::Sent
        );
    }

    #[test]
    fn what_a_host_publishes_is_replaced_by_its_registry_and_forgotten_when_it_leaves() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        let conn = router.register("sendai", Egress::Personal, host_tx);
        let (req_tx, _req_rx) = unbounded_channel();
        let now = Instant::now();
        let registry = |tags: &[&str]| ServerMsg::FocusRegistryUpdated {
            focuses: tags
                .iter()
                .map(|t| {
                    serde_json::from_value(serde_json::json!({
                        "tag": t, "display_name": "d", "agent_name": "cody", "is_built_in": false,
                    }))
                    .unwrap()
                })
                .collect(),
            host: Some("sendai".into()),
        };
        router.observe_published("sendai", &registry(&["a", "b"]));
        let at = |tag: &str, i: u64| {
            router.route(
                "sendai",
                attach(tag, "sendai"),
                &req_tx,
                &format!("c{i}"),
                now,
            )
        };
        assert_eq!(at("a", 1), Routed::Sent);
        // A newer registry replaces the set: `a` is gone.
        router.observe_published("sendai", &registry(&["b"]));
        assert_eq!(at("a", 2), Routed::Refused);
        assert_eq!(at("b", 3), Routed::Sent);
        // Frames that are not focus lists change nothing.
        router.observe_published("sendai", &ServerMsg::Pong);
        assert_eq!(at("b", 4), Routed::Sent);
        // A host that is not connected has no set to learn.
        router.observe_published("kobe", &registry(&["a"]));
        // The uplink ending forgets it all.
        router.unregister("sendai", conn);
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        assert_eq!(at("b", 5), Routed::Refused);
    }

    #[test]
    fn a_focus_list_the_host_answered_with_also_tells_the_router_what_it_publishes() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::in_memory();
        let (id, _tx, _rx) = issue(
            &router,
            ClientMsg::FocusList {
                host: Some("sendai".into()),
            },
            "sendai",
        );
        let meta: crate::ipc::protocol::FocusMeta = serde_json::from_value(serde_json::json!({
            "tag": "cody-9", "display_name": "d", "agent_name": "cody", "is_built_in": false,
        }))
        .unwrap();
        let list = ServerMsg::FocusListResp {
            focuses: vec![meta],
            host: Some("sendai".into()),
        };
        assert_eq!(
            router.accept_routed_reply(
                &rec("sendai", Egress::Personal),
                &id,
                list,
                &tags,
                Instant::now()
            ),
            Ok(())
        );
        let (req_tx, _req_rx) = unbounded_channel();
        assert_eq!(
            router.route(
                "sendai",
                attach("cody-9", "sendai"),
                &req_tx,
                "c9",
                Instant::now()
            ),
            Routed::Sent
        );
    }

    #[test]
    fn attaches_over_the_rate_are_busy_and_the_bucket_refills_and_is_forgotten() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let (req_tx, _req_rx) = unbounded_channel();
        let t0 = Instant::now();
        for i in 0..8 {
            publish(&router, "sendai", &format!("t{i}"));
        }
        let go = |i: usize, at: Instant| {
            router.route(
                "sendai",
                attach(&format!("t{i}"), "sendai"),
                &req_tx,
                "c1",
                at,
            )
        };
        let results: Vec<Routed> = (0..8).map(|i| go(i, t0)).collect();
        assert_eq!(
            results.iter().filter(|r| **r == Routed::Sent).count(),
            ATTACH_BURST as usize,
            "{results:?}"
        );
        assert!(results[ATTACH_BURST as usize..]
            .iter()
            .all(|r| *r == Routed::Unavailable(HostUnavailableReason::Busy)));
        // Another connection has its own bucket.
        assert_eq!(
            router.route("sendai", attach("t6", "sendai"), &req_tx, "c2", t0),
            Routed::Sent
        );
        // Two seconds earn one more attach at 0.5 a second.
        assert_eq!(go(5, t0 + Duration::from_secs(2)), Routed::Sent);
        assert_eq!(
            go(6, t0 + Duration::from_secs(2)),
            Routed::Unavailable(HostUnavailableReason::Busy)
        );
        // A connection that goes away starts over.
        router.drop_requester("c1");
        assert_eq!(go(7, t0 + Duration::from_secs(2)), Routed::Sent);
    }

    #[test]
    fn a_satellite_cannot_publish_a_transcript_or_an_attach_refusal() {
        let tags = SensitiveTags::in_memory();
        let frames = [
            turns_with("ok", Some("kobe")),
            ServerMsg::SessionTurnDelta {
                tag: "cody-1".into(),
                delta: crate::ipc::stream_json::TurnDelta::TurnCompleted {
                    turn_id: "t0".into(),
                    summary: crate::ipc::stream_json::ResultSummary {
                        duration_ms: 1,
                        cost_usd: 0.0,
                        is_error: false,
                        interrupted: false,
                        budget_exhausted: false,
                    },
                    context_tokens: None,
                },
                host: Some("kobe".into()),
            },
            ServerMsg::SessionTurnOrigin {
                tag: "cody-1".into(),
                turn_id: "t0".into(),
                origin: crate::ipc::stream_json::TurnOrigin::Unknown,
                host: Some("kobe".into()),
            },
            ServerMsg::SessionAttachRefused {
                tag: "cody-1".into(),
                host: Some("kobe".into()),
                reason: AttachRefusal::StaysOnHost,
                kept: None,
            },
        ];
        for egress in [Egress::Work, Egress::Personal] {
            for frame in &frames {
                assert_eq!(
                    ingest_from_satellite(&rec("kobe", egress), frame.clone(), &tags).unwrap_err(),
                    IngestDrop::NeverFromSatellite,
                    "{frame:?}"
                );
            }
        }
    }

    fn act_result(host: &str) -> ServerMsg {
        ServerMsg::DeviceActResult {
            action_id: "00000001-1111-4111-8111-111111111111".into(),
            host: host.into(),
            state: crate::ipc::act::ActState::Delivered,
            reason: None,
            at_ms: 1,
            server_time_ms: 2,
            by: None,
            choice: None,
            revision: None,
            run_id: None,
            tag: None,
        }
    }

    // A satellite's answer to a device action travels only as an `act_reply`,
    // judged by the primary's action router. This is the one place the
    // explicit entry in `NEVER_FROM_SATELLITE` shows: `server_msg_host` does
    // not list a `DeviceActResult`, so a publish is refused as
    // `NotHostCarrying` without it and as `NeverFromSatellite` with it, and
    // only the second says it is a variant a satellite never publishes.
    #[test]
    fn a_satellite_never_publishes_a_device_act_result_even_one_that_names_itself() {
        let tags = SensitiveTags::in_memory();
        for egress in [Egress::Work, Egress::Personal] {
            for named in ["kobe", "sendai", ""] {
                let frame = act_result(named);
                assert_eq!(
                    ingest_from_satellite(&rec("kobe", egress), frame.clone(), &tags).unwrap_err(),
                    IngestDrop::NeverFromSatellite,
                    "{egress:?} naming {named:?}"
                );
                assert!(never_from_satellite(&frame));
            }
        }
    }

    #[test]
    fn the_transcript_variants_and_the_refusal_name_their_host_and_focus() {
        for frame in [
            turns_with("ok", Some("sendai")),
            ServerMsg::SessionAttachRefused {
                tag: "cody-1".into(),
                host: Some("sendai".into()),
                reason: AttachRefusal::Busy,
                kept: None,
            },
        ] {
            assert_eq!(server_msg_host(&frame), Some(Some("sendai")));
            assert_eq!(server_msg_tag(&frame), MsgTag::Tag("cody-1"));
        }
        assert_eq!(server_msg_host(&turns_with("ok", None)), Some(None));
    }

    #[test]
    fn only_an_unauthenticated_tcp_peer_is_refused_a_routed_transcript() {
        let attach = ClientMsg::SessionAttach {
            tag: "cody-1".into(),
            host: Some("sendai".into()),
            approval_cards: false,
        };
        match refusal_for_trust(PeerTrust::Tcp, &attach) {
            Some(ServerMsg::SessionAttachRefused {
                tag, host, reason, ..
            }) => assert_eq!(
                (tag.as_str(), host.as_deref(), reason),
                ("cody-1", Some("sendai"), AttachRefusal::StaysOnHost)
            ),
            other => panic!("{other:?}"),
        }
        for trust in [
            PeerTrust::Paired,
            PeerTrust::OperatorApp,
            PeerTrust::LocalOther,
        ] {
            assert!(refusal_for_trust(trust, &attach).is_none(), "{trust:?}");
        }
        // Reads that carry no transcript are not this function's to refuse.
        let list = ClientMsg::FocusList {
            host: Some("sendai".into()),
        };
        assert!(refusal_for_trust(PeerTrust::Tcp, &list).is_none());
    }

    // ── the Act tier's attach frames (slice 3) ───────────────────────────────

    const GH_TOKEN: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

    /// The three frames of the Act tier's attach, as `host` stamps them for `tag`.
    fn act_attach_frames(host: &str, tag: &str) -> Vec<(&'static str, ServerMsg)> {
        let decoded = |v: serde_json::Value| -> ServerMsg { serde_json::from_value(v).unwrap() };
        vec![
            (
                "session_question_state",
                decoded(serde_json::json!({
                    "type": "session_question_state", "tag": tag, "host": host,
                    "turn_id": "t0", "block_index": 0,
                    "state": {"kind": "open", "answerable": true}})),
            ),
            (
                "session_approval_stall",
                decoded(serde_json::json!({
                    "type": "session_approval_stall", "tag": tag, "host": host,
                    "stall_id": "abcdefghijklmnop", "tool": "Bash", "target": "git",
                    "state": "waiting"})),
            ),
            (
                "session_device_gate",
                decoded(serde_json::json!({
                    "type": "session_device_gate", "tag": tag, "host": host, "open": false})),
            ),
        ]
    }

    #[test]
    fn the_attach_frames_of_the_act_tier_answer_a_routed_attach_and_nothing_else() {
        let frames = act_attach_frames("sendai", "cody-1");
        for (name, msg) in &frames {
            assert!(reply_allowed(Verb::SessionAttach, msg), "{name}");
            for verb in [
                Verb::SessionList,
                Verb::FocusList,
                Verb::SessionModelGet,
                Verb::ActivitySnapshot,
                Verb::SessionDetach,
            ] {
                assert!(!reply_allowed(verb, msg), "{name} answers {verb:?}");
            }
        }
    }

    #[test]
    fn a_personal_host_reaches_the_requester_with_the_attach_frames_of_the_act_tier() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);

        for (name, msg) in act_attach_frames("sendai", "cody-1") {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, msg.clone(), &tags, Instant::now()),
                Ok(()),
                "{name}"
            );
            assert_eq!(
                serde_json::to_value(rx.try_recv().unwrap()).unwrap(),
                serde_json::to_value(&msg).unwrap(),
                "{name}"
            );
        }
    }

    #[test]
    fn the_attach_frames_of_the_act_tier_answer_no_other_routed_read() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(
            &router,
            ClientMsg::SessionList {
                host: Some("sendai".into()),
            },
            "sendai",
        );
        let sendai = rec("sendai", Egress::Personal);

        for (name, msg) in act_attach_frames("sendai", "cody-1") {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, msg, &tags, Instant::now()),
                Err(ReplyDrop::WrongVariant),
                "{name}"
            );
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_work_host_never_has_one_of_the_attach_frames_accepted() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");

        for egress_record in [rec("sendai", Egress::Work)] {
            for (name, msg) in act_attach_frames("sendai", "cody-1") {
                assert_eq!(
                    router.accept_routed_reply(&egress_record, &id, msg, &tags, Instant::now()),
                    Err(ReplyDrop::WorkHost),
                    "{name}"
                );
            }
        }
        assert!(rx.try_recv().is_err(), "nothing reached the requester");
    }

    #[test]
    fn a_work_hosts_crafted_attach_frames_are_dropped_at_the_door_of_an_attach_it_cannot_hold() {
        // A work satellite is never routed an attach, so it never has an id; a
        // crafted reply under any id (a guessed one, or another host's) is dropped.
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let (work_tx, _work_rx) = unbounded_channel();
        router.register("kobe", Egress::Work, work_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let kobe = rec("kobe", Egress::Work);

        for (name, msg) in act_attach_frames("kobe", "cody-1") {
            for tried in [id.as_str(), "guessed-id"] {
                assert!(
                    router
                        .accept_routed_reply(&kobe, tried, msg.clone(), &tags, Instant::now())
                        .is_err(),
                    "{name} under {tried}"
                );
            }
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn an_attach_frame_about_another_focus_or_stamped_for_another_host_is_dropped() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);

        for (name, msg) in act_attach_frames("sendai", "cody-2") {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, msg, &tags, Instant::now()),
                Err(ReplyDrop::WrongTag),
                "{name}: another focus"
            );
        }
        for (name, msg) in act_attach_frames("kobe", "cody-1") {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, msg, &tags, Instant::now()),
                Err(ReplyDrop::WrongHostField),
                "{name}: another host"
            );
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_stall_or_a_question_state_the_chat_safe_trimming_would_change_is_not_relayed() {
        let router = Router::new();
        let (host_tx, _host_rx) = unbounded_channel();
        router.register("sendai", Egress::Personal, host_tx);
        let tags = SensitiveTags::default();
        let (id, _tx, mut rx) = issue(&router, attach("cody-1", "sendai"), "sendai");
        let sendai = rec("sendai", Egress::Personal);
        let stall = |tool: &str, target: &str| ServerMsg::SessionApprovalStall {
            tag: "cody-1".into(),
            host: Some("sendai".into()),
            stall_id: "abcdefghijklmnop".into(),
            tool: tool.into(),
            target: target.into(),
            state: crate::ipc::protocol::StallState::Waiting,
        };
        let answered = |by: &str, choice: &str| ServerMsg::SessionQuestionState {
            tag: "cody-1".into(),
            host: Some("sendai".into()),
            tool_use_id: None,
            turn_id: "t0".into(),
            block_index: 0,
            state: crate::ipc::protocol::QuestionState::Answered {
                by: by.into(),
                choice: Some(choice.into()),
            },
        };

        for (what, msg) in [
            ("a secret in the target", stall("Bash", GH_TOKEN)),
            ("a target over its cap", stall("Bash", &"a".repeat(500))),
            ("a secret in the tool", stall(GH_TOKEN, "git")),
            ("a secret in who answered", answered(GH_TOKEN, "SQLite")),
            (
                "a secret in what was chosen",
                answered("Rivera iPhone", GH_TOKEN),
            ),
            (
                "a choice over its cap",
                answered("Rivera iPhone", &"c".repeat(500)),
            ),
        ] {
            assert_eq!(
                router.accept_routed_reply(&sendai, &id, msg, &tags, Instant::now()),
                Err(ReplyDrop::NotChatSafe),
                "{what}"
            );
        }
        assert!(rx.try_recv().is_err(), "nothing unclean was delivered");
        assert_eq!(
            router.accept_routed_reply(&sendai, &id, stall("Bash", "git"), &tags, Instant::now()),
            Ok(()),
            "a clean one still gets by"
        );
    }

    #[test]
    fn a_satellite_cannot_publish_any_attach_frame_of_the_act_tier() {
        let tags = SensitiveTags::default();
        for egress in [Egress::Work, Egress::Personal] {
            let kobe = rec("kobe", egress);
            for (name, msg) in act_attach_frames("kobe", "cody-1") {
                assert_eq!(
                    ingest_from_satellite(&kobe, msg, &tags).unwrap_err(),
                    IngestDrop::NeverFromSatellite,
                    "{name} from a {egress:?} satellite"
                );
            }
            // With no host either.
            for (name, msg) in act_attach_frames("", "cody-1") {
                let mut json = serde_json::to_value(&msg).unwrap();
                json.as_object_mut().unwrap().remove("host");
                let msg: ServerMsg = serde_json::from_value(json).unwrap();
                assert_eq!(
                    ingest_from_satellite(&kobe, msg, &tags).unwrap_err(),
                    IngestDrop::NeverFromSatellite,
                    "{name} without a host"
                );
            }
        }
    }

    #[test]
    fn the_local_only_frames_of_the_act_tier_are_never_published_by_a_satellite_either() {
        let tags = SensitiveTags::default();
        for egress in [Egress::Work, Egress::Personal] {
            let kobe = rec("kobe", egress);
            for msg in [
                ServerMsg::FocusDevicePresence {
                    tag: "cody-1".into(),
                    devices: vec!["Rivera iPhone".into()],
                },
                ServerMsg::FocusDeviceGates {
                    closed: vec!["cody-1".into()],
                },
            ] {
                assert!(
                    ingest_from_satellite(&kobe, msg, &tags).is_err(),
                    "from a {egress:?} satellite"
                );
            }
        }
    }
}

/// What the primary admits of a satellite's decisions: the facts a personal host
/// stamps on a `decision_request` for its devices, and the device name on a
/// `decision_resolved` (`docs/device-decisions.md`).
#[cfg(test)]
mod decision_ingest_tests {
    use super::*;
    use crate::ipc::protocol::{DecisionChoice, DecisionResolution, DecisionStay};

    fn rec(name: &str, egress: Egress) -> SatelliteRecord {
        SatelliteRecord {
            name: name.into(),
            egress,
        }
    }

    fn request(
        host: &str,
        devices_may_answer: bool,
        stays_on_host: Option<DecisionStay>,
        you_may_answer: bool,
    ) -> ServerMsg {
        ServerMsg::DecisionRequest {
            tag: "cody-1".into(),
            request_id: "11111111-1111-4111-8111-111111111111".into(),
            prompt: "Ship it?".into(),
            detail: None,
            choices: vec![
                DecisionChoice {
                    id: "yes".into(),
                    label: "Yes".into(),
                    detail: None,
                    is_default: false,
                },
                DecisionChoice {
                    id: "no".into(),
                    label: "No".into(),
                    detail: None,
                    is_default: false,
                },
            ],
            context_pane_id: None,
            host: Some(host.into()),
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer,
            stays_on_host,
            you_may_answer,
        }
    }

    fn resolved(host: &str, by_device: Option<&str>) -> ServerMsg {
        ServerMsg::DecisionResolved {
            tag: "cody-1".into(),
            request_id: "11111111-1111-4111-8111-111111111111".into(),
            resolution: DecisionResolution::Answered,
            choice_id: Some("yes".into()),
            host: Some(host.into()),
            by_device: by_device.map(str::to_string),
        }
    }

    fn flags(msg: &ServerMsg) -> (bool, Option<DecisionStay>, bool) {
        match msg {
            ServerMsg::DecisionRequest {
                devices_may_answer,
                stays_on_host,
                you_may_answer,
                ..
            } => (*devices_may_answer, *stays_on_host, *you_may_answer),
            other => panic!("not a decision request: {other:?}"),
        }
    }

    fn by_device_of(msg: &ServerMsg) -> Option<String> {
        match msg {
            ServerMsg::DecisionResolved { by_device, .. } => by_device.clone(),
            other => panic!("not a resolved decision: {other:?}"),
        }
    }

    fn ingest(egress: Egress, msg: ServerMsg) -> Result<ServerMsg, IngestDrop> {
        ingest_from_satellite(&rec("kobe", egress), msg, &SensitiveTags::default())
    }

    #[test]
    fn a_personal_hosts_decision_that_its_devices_may_answer_is_admitted_and_keeps_the_fact() {
        let admitted = ingest(Egress::Personal, request("kobe", true, None, false)).unwrap();
        assert_eq!(flags(&admitted), (true, None, false));
    }

    #[test]
    fn a_personal_hosts_decision_with_no_facts_is_admitted_as_it_is() {
        let admitted = ingest(Egress::Personal, request("kobe", false, None, false)).unwrap();
        assert_eq!(flags(&admitted), (false, None, false));
    }

    #[test]
    fn a_personal_hosts_decision_that_stays_on_the_host_is_admitted_and_still_says_so() {
        let admitted = ingest(
            Egress::Personal,
            request("kobe", false, Some(DecisionStay::TooManyChoices), false),
        )
        .unwrap();
        assert_eq!(
            flags(&admitted),
            (false, Some(DecisionStay::TooManyChoices), false)
        );
    }

    #[test]
    fn a_personal_hosts_devices_may_answer_with_stays_on_host_is_refused_decision_facts() {
        for stay in [
            DecisionStay::TooManyChoices,
            DecisionStay::HiddenCharacters,
            DecisionStay::TooLong,
        ] {
            assert_eq!(
                ingest(Egress::Personal, request("kobe", true, Some(stay), false)).unwrap_err(),
                IngestDrop::DecisionFacts,
                "{stay:?}"
            );
        }
    }

    #[test]
    fn a_satellite_cannot_say_you_may_answer_the_primary_alone_does() {
        for devices_may_answer in [false, true] {
            assert_eq!(
                ingest(
                    Egress::Personal,
                    request("kobe", devices_may_answer, None, true)
                )
                .unwrap_err(),
                IngestDrop::DecisionFacts,
                "personal, devices_may_answer={devices_may_answer}"
            );
            assert_eq!(
                ingest(
                    Egress::Work,
                    request("kobe", devices_may_answer, None, true)
                )
                .unwrap_err(),
                IngestDrop::DecisionFacts,
                "work, devices_may_answer={devices_may_answer}"
            );
        }
    }

    /// A work host's decision as it publishes it: the metadata shell (a
    /// pseudonymous tag, no text, choices `c0..`), with the two closed facts.
    fn shell(
        host: &str,
        devices_may_answer: bool,
        stays_on_host: Option<DecisionStay>,
        you_may_answer: bool,
    ) -> ServerMsg {
        let mut msg = request(host, devices_may_answer, stays_on_host, you_may_answer);
        if let ServerMsg::DecisionRequest {
            tag,
            prompt,
            choices,
            ..
        } = &mut msg
        {
            *tag = "f-0a1b2c3d".into();
            prompt.clear();
            for (i, c) in choices.iter_mut().enumerate() {
                c.id = format!("c{i}");
                c.label.clear();
            }
        }
        msg
    }

    #[test]
    fn a_work_hosts_decision_that_its_devices_may_answer_is_admitted_and_keeps_the_fact() {
        let admitted = ingest(Egress::Work, shell("kobe", true, None, false)).unwrap();
        assert_eq!(flags(&admitted), (true, None, false));
    }

    #[test]
    fn a_work_hosts_decision_with_no_facts_is_admitted_with_none() {
        let admitted = ingest(Egress::Work, shell("kobe", false, None, false)).unwrap();
        assert_eq!(flags(&admitted), (false, None, false));
    }

    #[test]
    fn a_work_hosts_decision_that_stays_on_the_host_is_admitted_and_still_says_so() {
        let admitted = ingest(
            Egress::Work,
            shell("kobe", false, Some(DecisionStay::HiddenCharacters), false),
        )
        .unwrap();
        assert_eq!(
            flags(&admitted),
            (false, Some(DecisionStay::HiddenCharacters), false)
        );
    }

    #[test]
    fn a_work_hosts_inconsistent_or_forged_facts_are_still_refused_whole() {
        // Both facts together.
        for stay in [
            DecisionStay::TooManyChoices,
            DecisionStay::HiddenCharacters,
            DecisionStay::TooLong,
        ] {
            assert_eq!(
                ingest(Egress::Work, shell("kobe", true, Some(stay), false)).unwrap_err(),
                IngestDrop::DecisionFacts,
                "{stay:?}"
            );
        }
        // `you_may_answer` is the primary's alone.
        for may in [false, true] {
            assert_eq!(
                ingest(Egress::Work, shell("kobe", may, None, true)).unwrap_err(),
                IngestDrop::DecisionFacts,
                "devices_may_answer={may}"
            );
        }
    }

    #[test]
    fn a_work_hosts_decision_that_carries_any_text_is_still_refused_whatever_its_facts() {
        for may in [false, true] {
            assert_eq!(
                ingest(Egress::Work, request("kobe", may, None, false)).unwrap_err(),
                IngestDrop::Shape,
                "a decision with its text, devices_may_answer={may}"
            );
            let mut with_prompt = shell("kobe", may, None, false);
            if let ServerMsg::DecisionRequest { prompt, .. } = &mut with_prompt {
                *prompt = "Ship it?".into();
            }
            assert_eq!(
                ingest(Egress::Work, with_prompt).unwrap_err(),
                IngestDrop::Shape,
                "a prompt on the shell, devices_may_answer={may}"
            );
            let mut with_label = shell("kobe", may, None, false);
            if let ServerMsg::DecisionRequest { choices, .. } = &mut with_label {
                choices[0].label = "Yes".into();
            }
            assert_eq!(
                ingest(Egress::Work, with_label).unwrap_err(),
                IngestDrop::Shape,
                "a label on the shell, devices_may_answer={may}"
            );
        }
    }

    #[test]
    fn a_work_hosts_resolved_decision_never_names_a_device() {
        let mut ok = resolved("kobe", None);
        if let ServerMsg::DecisionResolved { tag, choice_id, .. } = &mut ok {
            *tag = "f-0a1b2c3d".into();
            *choice_id = None;
        }
        let admitted = ingest(Egress::Work, ok.clone()).unwrap();
        assert_eq!(by_device_of(&admitted), None);

        let mut names = ok;
        if let ServerMsg::DecisionResolved { by_device, .. } = &mut names {
            *by_device = Some("Rivera iPhone".into());
        }
        assert_eq!(
            ingest(Egress::Work, names).unwrap_err(),
            IngestDrop::Shape,
            "a device's name on a work host's resolved decision is refused"
        );
    }

    #[test]
    fn a_work_hosts_device_decision_card_cannot_be_published() {
        let card = ServerMsg::DeviceDecisionCard {
            tag: "f-0a1b2c3d".into(),
            request_id: "11111111-1111-4111-8111-111111111111".into(),
            prompt: "Ship it?".into(),
            detail: None,
            choices: vec![],
            host: Some("kobe".into()),
            deadline: None,
            agent_class: None,
            stays_on_host: None,
        };
        for egress in [Egress::Work, Egress::Personal] {
            assert_eq!(
                ingest(egress, card.clone()).unwrap_err(),
                IngestDrop::NeverFromSatellite,
                "{egress:?}"
            );
        }
    }

    #[test]
    fn a_work_hosts_decision_never_comes_out_with_the_fact() {
        // Whatever else the primary does with it, it is never admitted carrying
        // `devices_may_answer`.
        if let Ok(admitted) = ingest(Egress::Work, request("kobe", false, None, false)) {
            assert_eq!(flags(&admitted), (false, None, false));
        }
    }

    #[test]
    fn a_decision_stamped_for_another_host_is_still_a_wrong_host() {
        assert_eq!(
            ingest(Egress::Personal, request("sendai", true, None, false)).unwrap_err(),
            IngestDrop::WrongHost
        );
    }

    // ── the device that answered ─────────────────────────────────────────────

    #[test]
    fn a_device_name_is_kept_when_it_is_clean() {
        assert_eq!(
            redact_by_device("Rivera iPhone").as_deref(),
            Some("Rivera iPhone")
        );
        let admitted = ingest(Egress::Personal, resolved("kobe", Some("Rivera iPhone"))).unwrap();
        assert_eq!(by_device_of(&admitted).as_deref(), Some("Rivera iPhone"));
    }

    #[test]
    fn control_and_hidden_characters_are_stripped_from_a_device_name() {
        for (dirty, clean) in [
            ("Riv\u{0}era\u{7}iPhone", "RiveraiPhone"),
            ("Rivera\u{202e}iPhone", "RiveraiPhone"),
            ("Rivera\u{200b}iPhone", "RiveraiPhone"),
            ("line\nbreak\tand\rreturn", "linebreakandreturn"),
            ("Rivera \u{1b}[31mphone", "Rivera [31mphone"),
        ] {
            assert_eq!(redact_by_device(dirty).as_deref(), Some(clean), "{dirty:?}");
            let admitted = ingest(Egress::Personal, resolved("kobe", Some(dirty))).unwrap();
            assert_eq!(by_device_of(&admitted).as_deref(), Some(clean), "{dirty:?}");
        }
    }

    #[test]
    fn a_device_name_that_is_empty_or_only_hidden_characters_is_dropped() {
        for name in ["", "\u{0}", "\u{200b}\u{202e}", "\n\t"] {
            assert_eq!(redact_by_device(name), None, "{name:?}");
            let admitted = ingest(Egress::Personal, resolved("kobe", Some(name))).unwrap();
            assert_eq!(by_device_of(&admitted), None, "{name:?}");
        }
    }

    #[test]
    fn a_device_name_over_64_characters_is_dropped_and_64_is_kept() {
        let ok = "n".repeat(64);
        let long = "n".repeat(65);
        assert_eq!(redact_by_device(&ok), Some(ok.clone()));
        assert_eq!(redact_by_device(&long), None);
        let admitted = ingest(Egress::Personal, resolved("kobe", Some(&long))).unwrap();
        assert_eq!(by_device_of(&admitted), None);
        // Characters, not bytes.
        let wide = "é".repeat(64);
        assert_eq!(redact_by_device(&wide), Some(wide.clone()));
    }

    #[test]
    fn a_resolved_decision_without_a_device_name_is_admitted_unchanged() {
        let admitted = ingest(Egress::Personal, resolved("kobe", None)).unwrap();
        assert_eq!(by_device_of(&admitted), None);
        match admitted {
            ServerMsg::DecisionResolved {
                choice_id, host, ..
            } => {
                assert_eq!(choice_id.as_deref(), Some("yes"));
                assert_eq!(host.as_deref(), Some("kobe"));
            }
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod work_host_table_tests {
    use super::*;
    use tokio::sync::mpsc;

    fn router_with_both() -> (
        Router,
        mpsc::UnboundedReceiver<UplinkFrame>,
        mpsc::UnboundedReceiver<UplinkFrame>,
    ) {
        let router = Router::new();
        let (work_tx, work_rx) = mpsc::unbounded_channel();
        let (personal_tx, personal_rx) = mpsc::unbounded_channel();
        router.register("tokyo-work", Egress::Work, work_tx);
        router.register("kobe", Egress::Personal, personal_tx);
        (router, work_rx, personal_rx)
    }

    #[test]
    fn connected_hosts_names_every_satellite_and_personal_hosts_only_the_personal_ones() {
        let (router, _w, _p) = router_with_both();
        assert_eq!(router.connected_hosts(), vec!["kobe", "tokyo-work"]);
        assert_eq!(router.personal_hosts(), vec!["kobe"]);
    }

    #[test]
    fn a_server_frame_built_for_the_connection_goes_to_a_work_host_too() {
        let (router, mut work, mut personal) = router_with_both();
        for host in ["tokyo-work", "kobe"] {
            assert!(
                router.send_server_to_host_with(host, |conn| ServerMsg::DeviceActRoster {
                    boot: format!("boot.{conn}"),
                    seq: 1,
                    devices: vec![],
                }),
                "{host}"
            );
        }
        for rx in [&mut work, &mut personal] {
            assert!(matches!(
                rx.try_recv(),
                Ok(UplinkFrame::Server {
                    msg: ServerMsg::DeviceActRoster { .. }
                })
            ));
        }
        assert!(
            !router.send_server_to_host_with("nowhere", |_| panic!("never built")),
            "an absent host is not built for"
        );
    }

    #[test]
    fn the_primary_still_refuses_a_publish_frame_over_256_kib_and_the_jobs_budget_sits_under_it() {
        use crate::ipc::uplink_jobs_cap::{JOBS_FRAME_BUDGET, PRIMARY_PUBLISH_CAP};
        // The cap is not raised to make room for a long queue: the satellite
        // shrinks what it sends instead.
        assert_eq!(UplinkLimits::default().max_publish_bytes, 256 * 1024);
        assert_eq!(
            PRIMARY_PUBLISH_CAP,
            UplinkLimits::default().max_publish_bytes
        );
        const {
            assert!(
                JOBS_FRAME_BUDGET + 32 * 1024 <= PRIMARY_PUBLISH_CAP,
                "the job list leaves headroom for the envelope and the host stamp"
            )
        };
    }
}
