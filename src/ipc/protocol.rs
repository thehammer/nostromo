//! IPC wire protocol shared between the `nostromd` daemon and TUI clients.
//!
//! Frames are length-prefixed: a big-endian u32 byte count followed by a JSON
//! body.  Maximum frame size is 4 MiB.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    agent_bus::ActivityEvent,
    data::{
        perri_curation::{
            AlsoReviewed, Ecosystem, ManualState, MyVerdict, QueueCuration, QueueGroup,
            QueueReason, Resurface, SetBy, UpdateType,
        },
        perri_pr::PrSnapshot,
        perri_queue::{CiState, PrQueueItem},
    },
    ipc::{
        focus_activity::ProblemKind,
        session_manager::StopReason,
        stream_json::{SessionState, Turn, TurnDelta, TurnOrigin},
    },
    mother::{MotherJob, MotherStatus},
};

/// Per-status item counts of a board (`TrackerSummary.counts`): exactly the
/// five status keys.
pub use crate::tracker::Counts as TrackerCounts;

/// Environment variable that overrides the default socket path.
pub const SOCKET_PATH_ENV: &str = "NOSTROMOD_SOCKET";

/// Current protocol version — bump when messages change in a breaking way.
/// Phase 5b introduced PTY ownership in the daemon (v2). v3 adds the
/// daemon-hosted persistent stream-json session protocol (`Session*` messages).
pub const PROTOCOL_VERSION: u32 = 4;

/// Minimum client version accepted by the daemon.
///
/// Held at 2 deliberately: every v3 addition (the `Session*` message family) is
/// *additive* and opt-in — a v2 client simply never sends or receives them — so
/// a not-yet-migrated v2 GUI keeps working against a v3 daemon. This avoids
/// stranding the running GUI in the window between the daemon-core milestone and
/// the Swift thin-client milestone. (Confirm with the operator before raising
/// this to 3 once the Swift client speaks v3.)
pub const MIN_CLIENT_VERSION: u32 = 2;

// Compile-time invariant: a client we still accept must not require a newer
// protocol than the daemon speaks. Enforced at compile time (clippy rejects
// the equivalent runtime `assert!` on constants as a tautology).
const _: () = assert!(MIN_CLIENT_VERSION <= PROTOCOL_VERSION);

/// Maximum accepted frame body size (4 MiB).
pub const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Return the socket path, honouring `NOSTROMOD_SOCKET` if set (see
/// `SOCKET_PATH_ENV` above — this doc comment previously said `NOSTROMD_SOCKET`,
/// which is a different string the Swift client reads instead; the two
/// spellings coexist today because their defaults agree, so nothing broke
/// until something overrode one and not the other. Consolidating them is a
/// separate cleanup — see `bin/nostromo-launch-smoke`, which sets both).
pub fn default_socket_path() -> PathBuf {
    if let Ok(v) = std::env::var(SOCKET_PATH_ENV) {
        return PathBuf::from(v);
    }
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".nostromo")
        .join("nostromd.sock")
}

/// Topics a client can subscribe to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Activity,
    MotherJobs,
    MotherStatusline,
    Focuses,
    MotherPeek,
    /// Perri PR review queue + current-PR snapshot broadcasts.
    Perri,
    Fred,
    Teri,
    /// Teri work-item data: `WorkSourceStatus`, `WorkSnapshot`, `TeriPicks`.
    /// Sensitive — never delivered to a network (TCP) peer.
    Work,
    /// Agent-authored pane layout + content broadcasts (`FocusLayout`,
    /// `PaneContent`, `FocusCreated`).
    Layout,
    /// Daemon-driven decision-modal requests (`DecisionRequest`). Naming this
    /// topic explicitly is one of two ways a client claims operator status —
    /// the other is `ClientMsg::Subscribe`'s `renders_decisions: true` flag,
    /// for a client that subscribes to everything (`topics: []`) without
    /// enumerating individual topics. `nostromo.ask_decision` refuses with
    /// `no_operator` when neither is true for any connected client — a
    /// wildcard subscriber that does neither (e.g. a client with no code path
    /// to render a decision) is deliberately NOT counted as an operator, even
    /// though it still receives `DecisionRequest` broadcasts like any other
    /// message.
    Decision,
    /// Model switching: `ModelCatalog`, `ModelDefaults` and every focus's
    /// `SessionModelState`, broadcast on change and replayed on subscribe, and
    /// the `TurnBlock::Note` markers in transcripts. Advertised as the `model`
    /// feature in `Welcome.features`. Delivered only to a client that names
    /// it: the empty "everything" list does not include it (an older client
    /// fails to decode a transcript carrying a note).
    Model,
    /// Terminal pane metadata: `TerminalState` and `TerminalClosed`. Never
    /// terminal bytes: `TerminalOutput`/`TerminalReplay` go only to the
    /// connections attached to a terminal, on their targeted channel. An empty
    /// topic list still includes it for a local peer; FND-1 keeps every
    /// terminal frame off TCP (`ServerClass::LocalOnly`).
    Terminal,
    /// The author's open PRs: `ServerMsg::AuthoredPrs`, replayed (the latest
    /// snapshot) on subscribe. Advertised as `authored_prs_v1`. Delivered only
    /// to a client that names it (the empty "everything" list does not include
    /// it) and never to a network peer.
    AuthoredPrs,
    /// The paired-device list: `ServerMsg::Devices`. Delivered only to a local
    /// client that names it, never to a network peer (`ServerClass::Admin`).
    Devices,
    /// A topic this build does not know (a newer client's). Decoded rather
    /// than rejected so a future topic never makes an older daemon drop the
    /// whole `Subscribe`; it matches no message, and, because it keeps the
    /// list non-empty, it never degrades into the empty-list wildcard.
    #[serde(other)]
    Unknown,
}

impl Topic {
    /// Does this topic's traffic get a `seq` and a replay ring? Not the local-only
    /// topics a client re-requests on reconnect, nor a topic this build does not
    /// know (see [`ServerMsg::topic`]).
    pub fn is_sequenced(&self) -> bool {
        !matches!(
            self,
            Topic::Terminal | Topic::AuthoredPrs | Topic::Devices | Topic::Unknown
        )
    }
}

/// Decode a `Subscribe` topic list leniently: an element that is not a topic
/// this build knows (an unknown name, or not a string at all) becomes
/// [`Topic::Unknown`] instead of failing the whole frame.
fn lenient_topics<'de, D>(deserializer: D) -> Result<Vec<Topic>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .map(|v| serde_json::from_value(v).unwrap_or(Topic::Unknown))
        .collect())
}

/// Decode an optional field leniently: a value this build cannot read (an enum
/// variant or timestamp format only a newer peer sends) becomes `None` instead
/// of failing the whole frame. Used for the W13 facts on `DecisionRequest`, so
/// a newer satellite's decision still reaches the primary.
fn lenient_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.and_then(|v| serde_json::from_value(v).ok()))
}

/// Decode a flag leniently: anything that is not a boolean (a newer peer's
/// different type) reads as `false`, closed, instead of failing the whole frame.
fn lenient_flag<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.and_then(|v| v.as_bool()).unwrap_or(false))
}

/// Decode `Subscribe.resume` leniently: a topic this build does not know (a
/// newer client's) or a value that is not an unsigned integer is dropped
/// instead of failing the whole frame.
fn lenient_resume<'de, D>(deserializer: D) -> Result<BTreeMap<Topic, u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|(name, after)| {
            let topic: Topic = serde_json::from_value(serde_json::Value::String(name)).ok()?;
            (topic != Topic::Unknown).then_some(())?;
            Some((topic, after.as_u64()?))
        })
        .collect())
}

/// One open Apple TV pairing request, as local admin clients list it. The code
/// is never part of it: approving needs the code read off the TV's screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvRequestInfo {
    pub pairing_id: String,
    pub name: String,
    pub expires_at_ms: i64,
}

/// One host's level on an Apple TV; `default` when no override is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvHostLevel {
    pub host: String,
    pub level: crate::ipc::devices::Level,
    pub default: bool,
}

/// One focus override on an Apple TV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvFocusLevel {
    pub host: String,
    pub tag: String,
    pub level: crate::ipc::devices::Level,
}

/// What the daemon's replay rings hold (see [`crate::ipc::seq`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayUsage {
    pub topics: usize,
    pub frames: usize,
    pub bytes: usize,
}

/// Why a `Gap` was sent: what the client may have missed on one topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    /// The client resumed from a point the replay ring no longer reaches (or a
    /// point from before the daemon restarted).
    ReplayWindowExceeded,
    /// The client read too slowly: frames were dropped for it instead of
    /// holding the others back.
    ClientSlow,
    /// A satellite's uplink dropped for longer than its ring window.
    UplinkReconnect,
    /// The client resumed under another daemon run's numbers (its
    /// `Subscribe.seq_epoch` is not this run's `Welcome.seq_epoch`): the
    /// retained snapshots were just sent in place of a replay, so there is
    /// nothing to warn of beyond what they show. A client must not raise a
    /// "may have missed updates" notice for it.
    DaemonRestarted,
    /// The daemon's own sequencer fell behind its producers and lost frames
    /// before numbering them: `from == to` is the number that stands for them.
    Lagged,
}

// ── persistent session metadata ──────────────────────────────────────────────

/// Lifecycle action for a daemon-hosted session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction {
    /// Kill the child but keep the persisted session id (resumable).
    Stop,
    /// Stop then respawn with `--resume <session_id>`.
    Restart,
    /// Drop the persisted session id; the next spawn starts fresh.
    NewSession,
}

/// Action to perform on a Mother job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotherActionKind {
    Cancel,
    Retry,
    ForceStart,
    Archive,
}

/// Operator decision on a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    Deny,
}

/// Severity of a `ServerMsg::Notification` (W5 — current-pr-collision).
/// Mirrors the macOS client's `ToastSeverity` case-for-case so decoding is a
/// direct string match with no translation table to drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationLevel {
    Info,
    Warning,
    Alert,
}

/// One choice offered by a `ServerMsg::DecisionRequest` (W6 decision modals).
///
/// Deliberately just `id`/`label`/`detail` — there is no free-form content
/// field anywhere in this type or its parent message, which is what makes a
/// decision modal structurally incapable of being used as a content channel
/// (the PRD's R7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionChoice {
    /// Stable id returned as `choice_id` when this option is picked.
    pub id: String,
    /// Button label the operator reads.
    pub label: String,
    /// Optional short supporting text for this option.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<String>,
    /// This is the choice Return (and Escape) picks: a sheet presents it as
    /// the default button. Absent from the wire when false, so every
    /// payload that predates it is byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_default: bool,
}

/// How a `ServerMsg::DecisionRequest` was ultimately resolved, carried on
/// `ServerMsg::DecisionResolved` so every presenting window — not just the
/// one the operator actually used — learns a request is done and can close
/// its own sheet without answering (multi-window decision-sheet fix).
/// Mirrors [`crate::ipc::decisions::DecisionOutcome`] on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionResolution {
    /// The operator picked a choice (see the sibling `choice_id`).
    Answered,
    /// The operator dismissed the modal without choosing.
    Dismissed,
    /// Nobody answered within the caller's timeout.
    Timeout,
    /// The owning session went away while the request was outstanding.
    Cancelled,
}

// ── model switching ───────────────────────────────────────────────────────────

/// An effort choice: the model's default, or an explicit level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortChoice {
    Default,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl EffortChoice {
    /// The explicit level, or `None` for the model's default.
    pub fn level(self) -> Option<&'static str> {
        match self {
            EffortChoice::Default => None,
            EffortChoice::Low => Some("low"),
            EffortChoice::Medium => Some("medium"),
            EffortChoice::High => Some("high"),
            EffortChoice::Xhigh => Some("xhigh"),
            EffortChoice::Max => Some("max"),
        }
    }
}

/// One model family in `ServerMsg::ModelCatalog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFamilyWire {
    /// What to ask for (`"opus"`).
    pub alias: String,
    pub display_name: String,
    /// The full model name the alias currently resolves to.
    #[serde(default)]
    pub resolved: Option<String>,
    /// Effort levels the model accepts (empty: no effort support).
    #[serde(default)]
    pub efforts: Vec<String>,
    /// Cost rank, cheapest lowest.
    pub rank: u32,
}

/// What a focus is recorded to run on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedModel {
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    pub source: crate::model::store::ModelSource,
}

/// What a running session says it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedModel {
    /// Full model name, e.g. `claude-sonnet-5-5`.
    pub model: String,
    /// The family alias it belongs to, when known.
    #[serde(default)]
    pub family: Option<String>,
}

/// A switch not yet applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingModel {
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
}

/// Where a focus's switch stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SwitchPhase {
    /// No switch in progress.
    #[default]
    Steady,
    /// A switch waits for the running turn to end.
    Waiting,
    /// A switch is being applied.
    Applying,
}

/// A warning attached to a candidate model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelWarning {
    /// The candidate it concerns: a family alias (`"opus"`) for a model row,
    /// or `"effort:<level>"` (`"effort:max"`) for an effort row.
    pub target: String,
    pub text: String,
}

/// How a model request ended (or stands).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRequestStatus {
    Applied,
    PendingTurnEnd,
    Unchanged,
    Refused,
    Failed,
    AwaitingUser,
    /// An agent's upgrade request the user denied (or dismissed).
    Denied,
    /// An agent's upgrade request nobody answered in time.
    Expired,
}

/// The most recent request to change a focus's model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastModelRequest {
    /// `user`, `script` or `agent:<name>`.
    pub actor: String,
    /// What was asked for, e.g. `opus` or `opus · effort high`.
    pub to: String,
    pub status: ModelRequestStatus,
    pub ts: chrono::DateTime<chrono::Utc>,
    /// The `request_id` of the `SessionModelSet` that made it, so a client
    /// waiting on a switch that applies later can recognise its outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// One focus's model state (`ServerMsg::SessionModelState`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionModelState {
    pub tag: String,
    /// What the focus is recorded to run on; `None` when nothing was ever
    /// chosen and the session has not reported yet.
    #[serde(default)]
    pub recorded: Option<RecordedModel>,
    /// What the running session last reported (assistant message model, else
    /// the turn's init model).
    #[serde(default)]
    pub reported: Option<ReportedModel>,
    /// The effort the session last confirmed, else the recorded one.
    #[serde(default)]
    pub effective_effort: Option<String>,
    #[serde(default)]
    pub pending: Option<PendingModel>,
    #[serde(default)]
    pub phase: SwitchPhase,
    pub running: bool,
    #[serde(default)]
    pub warnings: Vec<ModelWarning>,
    #[serde(default)]
    pub last_request: Option<LastModelRequest>,
    /// Bishop's budget posture when this state was built (`None`: unknown).
    #[serde(default)]
    pub posture: Option<String>,
}

/// A per-agent default model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelDefault {
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
}

/// Metadata about a daemon-hosted persistent session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Focus tag — the stable local IPC address for the session.
    pub tag: String,
    /// Agent passed to `--agent`.
    pub agent_name: String,
    /// Human-facing name passed to `-n` / `--remote-control`.
    pub view_name: String,
    /// Persisted `claude` session id, once known.
    pub session_id: Option<String>,
    pub alive: bool,
    pub remote_control: bool,
    pub state: SessionState,
    /// Why this session was intentionally stopped, if it was. `None` for live
    /// sessions or sessions that were never explicitly stopped (e.g. auto-restarts).
    /// Present on the wire even when `alive == true` (always `null`); this is
    /// intentional so older peers decode it as `null` without breaking.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stop_reason: Option<StopReason>,
    /// Whether this session's `nostromo-mcp-bridge` is connected to the
    /// daemon's MCP socket. Absent when unknown (no bridge has ever
    /// identified as this tag). Additive: older peers ignore it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mcp_bridge_connected: Option<bool>,
    /// How many agent turns this session has completed since its activity
    /// `activity_epoch` began (see `ipc::focus_activity`). Monotonic within an
    /// epoch. Absent from a daemon that does not send focus activity
    /// (`focus_activity_v1`): read as unknown. Additive: older peers ignore it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub agent_turns: Option<u64>,
    /// How many assistant text messages the main agent has written since the
    /// epoch began. Same rules as `agent_turns`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub agent_messages: Option<u64>,
    /// How many problem events (`ProblemKind`) the session has had since the
    /// epoch began. Same rules as `agent_turns`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub agent_problems: Option<u64>,
    /// Names the run of the three counters above: when it changes they can no
    /// longer be compared with an earlier value (daemon restart, a new Claude
    /// session id) and the reader starts over from the values it sees.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub activity_epoch: Option<String>,
    /// The kind of the most recent problem in this epoch, for a tooltip. Absent
    /// until the first one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_problem: Option<ProblemKind>,
}

/// Daemon-serveable projection of a Mac-side `Focus`. No absolute filesystem
/// paths leak to mobile — only a derived display name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusMeta {
    /// Session tag — the stable key that ties a focus to its daemon session.
    pub tag: String,
    /// Resolved display name (e.g. "Cody in Admin Portal" or "Fred").
    pub display_name: String,
    /// Claude agent name (e.g. "cody", "fred").
    pub agent_name: String,
    /// Repo/project display name (last path component, Title Cased). None for
    /// built-ins / pathless focuses.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub project_name: Option<String>,
    /// Org section for grouping ("Carefeed", "Personal", …). None → client
    /// resolves a default.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub org: Option<String>,
    /// True for built-in focuses (fred/mother/perri/teri).
    pub is_built_in: bool,
    /// Auto-generated one-line session summary, when known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub session_summary: Option<String>,
    /// User-facing label for the focus (e.g. a Jira key or doc title), when the
    /// creator supplied one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub label: Option<String>,
    /// Absolute working directory the focus was created in, so clients can
    /// group it under its repo.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub project_path: Option<String>,
    /// `client_id` whose windows should select this focus when it appears.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub select_for_client: Option<String>,
    /// The model chosen when the focus was created (family alias or full
    /// name). Read by the daemon only when it creates the focus's model
    /// record; absent everywhere else.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub initial_model: Option<String>,
    /// The effort chosen when the focus was created (`None`: the default).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub initial_effort: Option<String>,
    /// True for a focus with no codebase: it runs in its own private folder,
    /// and `project_path` stays `None`. Absent (an older app): false.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub no_codebase: Option<bool>,
    /// The absolute folder the focus's session runs in: the project folder, or a
    /// no-codebase focus's private folder. From the operator's app only, to
    /// keep the focus's session running (`docs/session-autostart.md`). Local
    /// only: stripped for every network peer and the uplink.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cwd: Option<String>,
    /// `Some(false)`: the operator opted this focus out of keeping a session
    /// running. `None` or `Some(true)`: eligible. Local only, like `cwd`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub keep_running: Option<bool>,
    /// The name of the device that started this focus
    /// (`docs/new-session-from-devices.md`). Local only, like `cwd`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub started_from: Option<String>,
}

// ── new session from devices ─────────────────────────────────────────────────

/// Where a device stands with a Mac's "New sessions from devices".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewSessionGate {
    /// The device may read the choices and start a session.
    Open,
    /// The Mac's switch is off.
    #[default]
    SwitchedOff,
    /// The Mac is not a personal satellite.
    NotPersonal,
    /// The Mac has not accepted the device.
    NotAccepted,
    #[serde(other)]
    Unknown,
}

/// One agent a new session can be started with, and what it would start on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSessionAgent {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Why `device_sessions_state` carries no new state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceSessionsError {
    NotOperatorApp,
    SaveFailed,
    #[serde(other)]
    Unknown,
}

// ── session autostart ──────────────────────────────────────────────────────────

/// Why queued auto-starts are waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutostartWaitReason {
    LowMemory,
    Limit,
    Staggering,
    NotReady,
    #[serde(other)]
    Unknown,
}

/// Starts that are queued, and why they wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartWaiting {
    pub count: u32,
    pub reason: AutostartWaitReason,
}

/// What caused an auto-start attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutostartTrigger {
    Boot,
    Notice,
    /// The periodic sweep found a focus with no session and no recent attempt.
    Sweep,
    #[serde(other)]
    Unknown,
}

/// How the last auto-start attempt for a focus ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutostartOutcome {
    Started,
    AlreadyRunning,
    DeferredNotReady,
    DeferredLowMemory,
    Floor,
    Limit,
    CrashLoop,
    Failed,
    NotEligible,
    OptedOut,
    StoppedByUser,
    #[serde(other)]
    Unknown,
}

/// Why the daemon holds a focus back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutostartHold {
    CrashLoop,
    #[serde(other)]
    Unknown,
}

/// One focus's auto-start facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartEntryState {
    pub tag: String,
    pub eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_started_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_trigger: Option<AutostartTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<AutostartOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<AutostartHold>,
    #[serde(default)]
    pub failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_after: Option<chrono::DateTime<chrono::Utc>>,
    /// Set while this focus is queued to start, and why it has not yet. Absent
    /// from an older daemon, which only said how many were waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<AutostartWaitReason>,
}

// ── agent-authored pane layout (Phase 1: agent-driven-pane-layout) ───────────

/// Direction a split node lays its children out in: Hudson's
/// [`hudson_core::Direction`], spelled `horizontal` / `vertical` on the wire.
pub use hudson_core::Direction as SplitDirection;

/// A node in a focus's agent-authored pane layout tree: Hudson's
/// [`hudson_core::Tree`].
///
/// The tree is the canonical description of how a focus's workspace is split.
/// Leaves are panes addressable by `pane_id`; interior `Split` nodes carry a
/// direction, ordered children, and per-child ratios (parallel to `children`,
/// conventionally summing to ~1.0); a `Tabs` node hosts several panes with
/// exactly one frontmost, and may carry the name of the placement-engine
/// `region` it is.
///
/// Invariants enforced by the daemon's pane registry (not by this type):
/// - exactly one leaf has `pane_id == "repl"` (B2 — the REPL is a pane, not a
///   privileged host),
/// - pane ids are unique within a focus,
/// - every `Split` has `children.len() == ratios.len()` and `children.len() >= 2`.
///
/// The wire shape is self-describing and the Swift/iOS clients decode it
/// directly:
/// `{"kind":"leaf","pane_id":"repl"}` /
/// `{"kind":"split","direction":"horizontal","children":[…],"ratios":[0.5,0.5]}`.
/// `pane_tree_wire_shape_is_unchanged` pins it against the Hudson type.
pub use hudson_core::Tree as PaneTree;

/// `PaneTree::repl_leaf()`: Nostromo's own constructor on Hudson's tree, which
/// knows no pane by name. Bring the trait into scope to call it.
pub trait ReplLeaf {
    /// A fresh focus: a single REPL leaf.
    fn repl_leaf() -> Self;
}

impl ReplLeaf for PaneTree {
    fn repl_leaf() -> Self {
        PaneTree::leaf("repl")
    }
}

/// One item in a `pr_list` pane payload.
///
/// Carries the fields `PerriPRRowModel` needs plus the `repo`/`number`
/// identity the action path (`load_pr`, `approve`) keys on.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PrListItem {
    /// Repository in `owner/name` form.
    pub repo: String,
    /// PR number.
    pub number: u64,
    /// PR title.
    pub title: String,
    /// PR author login.
    pub author: String,
    /// Review bucket: `"requested"`, `"needs_review"`, `"changes_req"`, `"dependabot"`.
    pub bucket: String,
    /// Rolled-up CI state.
    pub ci_state: CiState,
    /// `true` when the PR has new activity since last review.
    #[serde(default)]
    pub new_activity: bool,
    /// The PR author responded after the operator's last review.
    #[serde(default)]
    pub author_responded: bool,
    /// Another human reviewed after the operator's last review.
    #[serde(default)]
    pub others_reviewed: bool,
    /// HTML URL for the PR.
    #[serde(default)]
    pub url: String,
    /// HEAD commit SHA.
    #[serde(default)]
    pub head_sha: String,
    /// Jira ticket keys detected daemon-side; absent on the wire when empty.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_ticket_keys"
    )]
    pub tickets: Vec<String>,
    /// Where the curated queue puts the row.  Absent from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<QueueGroup>,
    /// The one reason chip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<QueueReason>,
    /// A hidden row's group word (`awaiting_author`, `approved_replies`, `held`, `deferred`,
    /// `ignored`, `ci_not_ready`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<QueueGroup>,
    /// A hidden row's manual state (`deferred`, `ignored`, `held`,
    /// `shown_by_hand`); absent on a row no one parked by hand and on a rule's
    /// placement of a row that is not a hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ManualState>,
    /// A hidden row's note: what a person or Perri typed, else the chip in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_by: Option<SetBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resurface_on: Vec<Resurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub also_reviewed: Option<AlsoReviewed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_last_verdict: Option<MyVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_last_reviewed_head: Option<String>,
    /// Dependabot rows: the bump's size and ecosystem, and whether it is in
    /// the batch-ready group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_type: Option<UpdateType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecosystem: Option<Ecosystem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub batch_ready: bool,
}

/// Decode `tickets` keeping only well-formed keys, at most five: an agent can
/// push a `pr_list` with arbitrary strings.
fn deserialize_ticket_keys<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Vec<String> = Vec::deserialize(d)?;
    Ok(crate::data::ticket_keys::sanitize_keys(raw))
}

/// Content payload pushed to a single pane, decoupled from layout geometry.
///
/// `PaneContent` is a separate wire message from `FocusLayout` precisely so a
/// content refresh never carries split ratios — that is the mechanism by which
/// an operator's manual drag-resize survives content updates (only a structural
/// message re-declares geometry).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaneContentWire {
    /// Plain/markdown/mono text.
    Text { text: String },
    /// A structured JSON snapshot the client renders generically.
    JsonSnapshot {
        value: serde_json::Value,
        /// The described interface the daemon built from `value` (A2UI v1.0).
        /// Absent from an older daemon; an older client ignores it and draws
        /// `value` as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interface: Option<DescribedInterfaceWire>,
    },
    /// A typed list of PR queue items, rendered by `PerriPRRow`.
    PrList {
        items: Vec<PrListItem>,
        /// The queue's counts and revision, when the source has them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        curation: Option<QueueCuration>,
    },
    /// Transient loading state — agent signals "I'm refreshing this pane"
    /// before a slow fetch. The client shows a subtle spinner/indicator.
    Loading,
    /// The agent encountered an error fetching this pane's data.
    Error { message: String },
    /// A terminal pane (pane id `terminal-<8 hex>`): a placeholder for clients
    /// that cannot attach (iOS). Never carries terminal bytes. `environment`
    /// (a remote shell's) is omitted for a local terminal.
    Terminal {
        terminal_id: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
    },
    /// A file's contents at a revision, line-addressable (W2 —
    /// curated-agent-views).
    ///
    /// Carries the text *plus* the line number the first line represents,
    /// rather than an array of per-line objects: the client splits and numbers,
    /// which keeps a whole-file payload the same size as the `Text` variant it
    /// replaces. A `Diff` (below) genuinely needs structure because a line
    /// number has to resolve to a row across hunk boundaries; a file does not.
    Code {
        /// Repo-relative path, exactly as requested.
        path: String,
        /// The revision this content was read at: a git SHA/ref, or
        /// `"working"` for the on-disk working tree.
        revision: String,
        /// The line number `text`'s first line represents. `1` for a whole
        /// file; a future windowed read can start higher without the client
        /// needing to know why.
        first_line: u32,
        /// The file contents. Line separator is `\n`.
        text: String,
    },
    /// A PR's change, structured per file/hunk/line so a line number can
    /// resolve to exactly one row (W2 — curated-agent-views).
    Diff {
        /// Repository in `owner/name` form.
        repo: String,
        /// PR number, when this diff belongs to one.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        number: Option<u64>,
        /// Per-file structure. Empty when `too_large` is set.
        files: Vec<DiffFile>,
        /// True when the underlying fetch hit its own large-diff gate and
        /// blanked the raw diff. `files` is then empty and the client must say
        /// so explicitly rather than render an apparently-complete empty diff
        /// (D4 — a stated limit is not silent truncation).
        #[serde(default)]
        too_large: bool,
        /// How many files the PR changes. The only thing a `too_large` diff
        /// can still say about its own size, which is why it is carried
        /// separately from `files.len()`.
        #[serde(default)]
        changed_files: u64,
    },
    /// A PR's description and comment/review threads, rendered as markdown
    /// blocks (W3 — curated-agent-views). `body`/each comment's `body` are
    /// already converted to [`MdBlock`] server-side (B5) — the client never
    /// parses markdown.
    PrConversation {
        /// Repository in `owner/name` form.
        repo: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        number: Option<u64>,
        title: String,
        author: String,
        url: String,
        /// The PR description, parsed.
        body: Vec<MdBlock>,
        threads: Vec<ConversationThread>,
        /// Set when the PR fetch itself succeeded but fetching the
        /// conversation (issue comments / review comments / reviews) failed —
        /// `threads` then carries whatever was retrieved before the failure,
        /// never presented as if it were the complete conversation.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        conversation_error: Option<String>,
    },
    /// An issue-tracker ticket (W4 — curated-agent-views). `provider` is a
    /// request field, not a view type — the same view serves any provider
    /// registered with `crate::data::tickets::TicketRegistry`; v1 registers
    /// only `jira`. `sections`/comment `blocks` are already converted to
    /// [`MdBlock`] server-side, same as `PrConversation`.
    Ticket {
        provider: String,
        key: String,
        summary: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        assignee: Option<String>,
        url: String,
        /// Blocks before the ticket's first heading form a `"description"`
        /// section; each subsequent heading starts a new, alias-resolved
        /// section (see `crate::data::tickets::derive_sections`).
        sections: Vec<TicketSection>,
        /// Chronological, 1-indexed — each addressable as `Anchor::Section {
        /// name: "comment:<index>" }`.
        comments: Vec<TicketComment>,
    },
    /// A daemon-rendered document (Huey's report, context and setup panes): a
    /// title that always carries its date, an optional banner, markdown blocks
    /// built server-side, and the actions the reader may take. An action is a
    /// button here, or an inline link with the scheme `nostromo-action:<id>`;
    /// either one is sent back as `ClientMsg::PaneAction`. A client opens only
    /// `https:` links and `nostromo-action:` links and ignores the rest.
    ///
    /// Additive: `PROTOCOL_VERSION` stays 4, and an older client decodes the
    /// new `kind` as `unknown`.
    Document {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        banner: Option<DocBanner>,
        blocks: Vec<MdBlock>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        actions: Vec<DocAction>,
    },
}

/// How loudly a [`DocBanner`] speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocBannerLevel {
    Info,
    Warning,
}

/// A line above a document's body (for example why today's report is missing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocBanner {
    pub level: DocBannerLevel,
    pub text: String,
}

/// One button of a `Document`. `id` comes back in `ClientMsg::PaneAction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocAction {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub primary: bool,
}

// ── ticket sections/comments (W4 — curated-agent-views) ──────────────────────

/// One section of a `ticket` view's description. Mirrors
/// `crate::data::tickets::TicketSection`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TicketSection {
    /// Canonical, alias-resolved name (e.g. `"description"`,
    /// `"acceptance_criteria"`) — addressable via `Anchor::Section` /
    /// `Emphasis::Section`.
    pub name: String,
    /// The heading's own rendered spans. `None` for the leading
    /// `"description"` section, which has no heading of its own.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub heading: Option<Vec<MdSpan>>,
    pub blocks: Vec<MdBlock>,
}

/// One comment on a ticket. Mirrors `crate::data::tickets::TicketComment`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TicketComment {
    /// 1-based; addressable as `Anchor::Section { name: "comment:<index>" }`.
    pub index: u32,
    pub author: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub blocks: Vec<MdBlock>,
}

// ── markdown block model (W3 — curated-agent-views, bet B5) ─────────────────

/// A block-level markdown element, produced server-side from raw markdown via
/// [`crate::markdown_blocks::markdown_to_blocks`] — the daemon owns CommonMark
/// parsing so no client writes its own parser. Shared by `pr_conversation`
/// (this wedge) and `ticket` (W4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MdBlock {
    Paragraph {
        spans: Vec<MdSpan>,
    },
    Heading {
        level: u8,
        spans: Vec<MdSpan>,
    },
    /// A fenced or indented code block. `lang` is the fence's info-string
    /// language token (`None` for an unlabelled fence or an indented block).
    /// `text` is the block's content, byte-for-byte apart from the fence
    /// lines themselves.
    CodeBlock {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        lang: Option<String>,
        text: String,
    },
    List {
        ordered: bool,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        start: Option<u64>,
        items: Vec<Vec<MdBlock>>,
    },
    Quote {
        blocks: Vec<MdBlock>,
    },
    Table {
        header: Vec<Vec<MdSpan>>,
        rows: Vec<Vec<Vec<MdSpan>>>,
    },
    Rule,
}

/// Inline markdown content within an [`MdBlock`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MdSpan {
    Text { text: String },
    Code { text: String },
    Emph { spans: Vec<MdSpan> },
    Strong { spans: Vec<MdSpan> },
    Strike { spans: Vec<MdSpan> },
    Link { spans: Vec<MdSpan>, url: String },
    Image { alt: String, url: String },
}

// ── PR conversation threads (W3 — curated-agent-views) ───────────────────────

/// What kind of GitHub thread a [`ConversationThread`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationThreadKind {
    /// A top-level issue comment on the PR's "Conversation" tab.
    Issue,
    /// A whole-PR review (approve/request-changes/comment) with a body.
    Review,
    /// An inline review comment thread anchored to a file/line.
    Inline,
}

/// One comment within a [`ConversationThread`], already markdown-parsed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationComment {
    pub id: String,
    pub author: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub body: Vec<MdBlock>,
}

/// One comment thread within a `pr_conversation` view — a single issue
/// comment, a whole-PR review, or an inline review-comment thread assembled
/// by walking `in_reply_to_id` to its root.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationThread {
    pub id: String,
    pub kind: ConversationThreadKind,
    /// Inline threads only.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub path: Option<String>,
    /// Inline threads only, new-side line number.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub diff_hunk: Option<String>,
    #[serde(default)]
    pub resolved: bool,
    /// Chronological.
    pub comments: Vec<ConversationComment>,
}

// ── structured unified diff (W2 — curated-agent-views) ───────────────────────

/// What happened to a file in a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffStatus {
    /// The file did not exist before.
    Added,
    /// The file does not exist after.
    Removed,
    /// The file existed before and after.
    Modified,
    /// The file moved; `DiffFile::old_path` carries where from.
    Renamed,
}

/// What one line of a hunk is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    /// Unchanged — present on both sides.
    Context,
    /// Present only on the new side.
    Added,
    /// Present only on the old side.
    Removed,
    /// Not a content line at all — e.g. `\ No newline at end of file`.
    /// Carried rather than dropped so the parser never loses a line.
    Meta,
}

/// One line within a [`DiffHunk`].
///
/// `old_n`/`new_n` are the line's number on each side, absent where the line
/// doesn't exist on that side. They are what makes a diff line-addressable:
/// `Anchor::Line { path, line }` resolves against `new_n` first, falling back
/// to the removal row carrying that `old_n`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub old_n: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub new_n: Option<u32>,
    /// The line's content with the diff marker character stripped. A `Meta`
    /// line carries its raw text (marker included) because the marker *is* the
    /// content there.
    pub text: String,
}

/// One `@@ ... @@` hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// The verbatim `@@ -a,b +c,d @@ optional function context` line, so a
    /// client can render exactly what git said without reconstructing it.
    pub header: String,
    /// First line number this hunk covers on the old side.
    pub old_start: u32,
    /// First line number this hunk covers on the new side.
    pub new_start: u32,
    pub lines: Vec<DiffLine>,
}

/// One file's change within a diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    /// The file's path on the new side (or, for a removal, the only path it
    /// has).
    pub path: String,
    /// Where a renamed file came from.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub old_path: Option<String>,
    pub status: DiffStatus,
    pub additions: u32,
    pub deletions: u32,
    pub hunks: Vec<DiffHunk>,
}

/// How trustworthy the data in a `PaneContent` push is. Computed daemon-side
/// (see `apply_layout::freshness`) so every client agrees without
/// reimplementing the policy: `stale` is the source's own transient flag and
/// must NOT be rendered (a single missed poll is normal); `badly_stale` is the
/// daemon's verdict that the source hasn't produced good data within
/// `pane_sources::BADLY_STALE_AFTER`, and is the only flag a client renders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PaneFreshness {
    /// When the underlying source last produced good data.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub as_of: Option<chrono::DateTime<chrono::Utc>>,
    /// The source's own transient-stale flag. Not rendered by clients.
    #[serde(default)]
    pub stale: bool,
    /// The daemon's badly-stale verdict. The only flag a client renders.
    #[serde(default)]
    pub badly_stale: bool,
}

// ── pane addressing (W1 — curated-agent-views) ──────────────────────────────

/// A point of interest inside a pane's content — the thing a `show` (future
/// wedges) or an agent-authored push wants to draw the operator's eye to.
///
/// `Anchor` is "the one place to land" (e.g. scroll-to); `Emphasis` (below) is
/// "the range(s) to highlight" — a pane can have zero or more of the latter
/// alongside at most one of the former.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Anchor {
    /// A single line, optionally scoped to one file within a multi-file view
    /// (e.g. `pr_diff`). `path: None` means "the pane's one file."
    Line {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        path: Option<String>,
        line: u32,
    },
    /// A specific PR-review comment thread.
    Comment { id: String },
    /// A named section within the pane (e.g. a heading in a rendered doc).
    Section { name: String },
    /// A row in a queue-shaped pane (e.g. `pr_list`), identified the same way
    /// a PR is identified elsewhere on the wire.
    QueueRow { repo: String, number: u64 },
}

/// A range to highlight within a pane's content. See [`Anchor`] for the
/// single-point counterpart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Emphasis {
    /// A contiguous line range, optionally scoped to one file.
    LineRange {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        path: Option<String>,
        start: u32,
        end: u32,
    },
    /// A specific PR-review comment thread.
    Comment { id: String },
    /// A named section within the pane.
    Section { name: String },
    /// A raw character offset range within plain-text content.
    TextRange { start: usize, end: usize },
    /// A row in a queue-shaped pane.
    QueueRow { repo: String, number: u64 },
}

/// Where to look inside a pane's content, and why. Optional and additive —
/// carried as a sibling of [`PaneFreshness`] on `ServerMsg::PaneContent`
/// rather than folded into [`PaneContentWire`], so it can be re-sent cheaply
/// (e.g. "re-anchor this same content") without re-sending the content itself.
///
/// `None` on the wire means "no addressing concept for this pane" — every
/// push before this field existed, and every push from a caller with nothing
/// to point at. W1 renders only `reason` (as a tab caption); rendering
/// `anchor`/`emphasis` is deliberately deferred to later wedges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PaneAddress {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub anchor: Option<Anchor>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub emphasis: Vec<Emphasis>,
    /// One short human-readable phrase explaining why this was shown.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
}

/// One A2UI described interface as the daemon holds it: its current state,
/// never a history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DescribedInterfaceWire {
    /// The daemon's version of this interface. Strictly increasing within a
    /// daemon run across every pane; persisted with the content; bumped only
    /// when the built interface changes.
    pub version: u64,
    /// A2UI v1.0 agent-to-renderer messages, in order: createSurface,
    /// updateComponents, updateDataModel. A renderer that already shows the
    /// same first two applies the third only.
    pub messages: Vec<serde_json::Value>,
}

/// Who authored the content of a `ServerMsg::PaneContent`, and whether that
/// author's focus keeps it off the network (A2UI PRD rule T7: the audience is
/// the stricter of the pane's focus and the author's).
///
/// Stamped by the daemon at send time, from the AUTHOR's focus: the focus the
/// calling session is placed in. That placement is the `pty_id` the MCP client
/// sends in its hello line, which a session can choose today (see
/// `.claude/bugs/open/2026-12-01-mcp-caller-identity-is-self-declared-a-session-can-claim-another-focus-s-pty-id.md`),
/// so the stamp is as honest as that identity: it is never taken from a tool
/// argument, but a session that claims another focus's `pty_id` is stamped as
/// that focus. `local_only` is the classification as it was
/// then and travels with every stored or replayed copy of the frame: it does
/// not relax when the author's focus later becomes ordinary. (A focus that
/// becomes sensitive later still tightens it: see `peer::may_receive`.)
///
/// `None` on the frame means the daemon itself authored the content (a live
/// source's repaint), which the target focus's own classification covers. A
/// caller the daemon cannot place at all is stamped with an empty `tag` and
/// `local_only: true`, never `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneAuthor {
    /// The focus tag of the session that wrote the content.
    pub tag: String,
    /// The author's focus was sensitive, PHI-scoped or on a work-egress host
    /// when this was sent: a network peer never receives the content.
    pub local_only: bool,
}

// ── ambient activity (activity-path wedge) ───────────────────────────────────

/// Wire projection of one `activity::store::ActivityStream` — a focus's main
/// stream (`agent_id: None`) or one subagent's stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityStreamWire {
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub parent_agent_id: Option<String>,
    pub events: Vec<ActivityEvent>,
    /// `true` once this stream has received a `subagent_stop` event (always
    /// `false` for the main stream).
    pub finished: bool,
}

// ── base64 byte-array helpers (for compact JSON encoding) ────────────────────

pub(crate) mod base64_bytes {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        STANDARD.encode(bytes).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD.decode(&s).map_err(serde::de::Error::custom)
    }
}

// ── client → daemon messages ──────────────────────────────────────────────────

// ── Claude sign-in (CL1) ────────────────────────────────────────────────────────

/// The optional capability advertised in `Welcome.features`: this daemon holds a
/// message whose turn failed because Claude could not authenticate, broadcasts
/// `claude_login_state` and takes `claude_login_action`.
pub const FEATURE_LOGIN: &str = "claude_login_v1";

/// The optional capability advertised in `Welcome.features`: this daemon takes
/// `terminal_follow_invite_staging_only` and a follower may be staging only
/// (`TerminalFollower.mode`, `TerminalStagingList.staging_only`).
pub const FEATURE_TERMINAL_STAGING_ONLY: &str = "terminal_staging_only_v1";

/// Run one command without a terminal (`docs/terminal.md`, "Run Command (no
/// terminal)"): `run_command_start`, `run_command_stop` and the `run_command_*`
/// frames, for the verified Mac app only.
pub const FEATURE_RUN_COMMAND: &str = "run_command_v1";

/// The daemon takes `device_approvals_get` / `device_approvals_set` and sends
/// `device_approvals_state`: the Mac's "Approvals from devices" switch (verified
/// Mac app only; `docs/device-approvals.md`). The Mac shows its switch only when
/// this is present; an older daemon would not know the frames.
pub const FEATURE_DEVICE_APPROVALS: &str = "device_approvals_v1";

/// The daemon takes `device_decisions_get` / `device_decisions_set` and sends
/// `device_decisions_state`: the Mac's "Decisions from devices" switch (verified
/// Mac app only; `docs/device-decisions.md`). Advertised to local peers only.
pub const FEATURE_DEVICE_DECISIONS: &str = "device_decisions_v1";

/// The daemon takes `device_perri_get` / `device_perri_set` and sends
/// `device_perri_state`: the Mac's "Perri from devices" switch (verified Mac
/// app only; `docs/perri-from-devices.md`). Advertised to local peers only.
pub const FEATURE_DEVICE_PERRI: &str = "device_perri_v1";

/// The daemon takes `device_sessions_get` / `device_sessions_set` and sends
/// `device_sessions_state`: the Mac's "New sessions from devices" switch
/// (verified Mac app only; `docs/new-session-from-devices.md`). Advertised to
/// local peers only.
pub const FEATURE_DEVICE_SESSIONS: &str = "device_sessions_v1";

/// The daemon takes `perri_decisions_get` / `perri_decision_answer` and sends
/// `perri_decisions` / `perri_decision_answer_result`: Perri's review decisions
/// (verified Mac app only; `docs/perri-decisions.md`). Advertised to local
/// peers only.
pub const FEATURE_PERRI_DECISIONS: &str = "perri_decisions_v1";

/// The daemon takes `perri_run_start` / `perri_run_stop` / `perri_run_get` and
/// sends `perri_run_start_result` / `perri_run_state`: Perri's headless review
/// of her queue (verified Mac app only; `docs/perri-decisions.md`, "Runs").
/// Advertised to local peers only.
pub const FEATURE_PERRI_RUN: &str = "perri_run_v1";

/// The daemon takes `perri_auto_get` / `perri_auto_set` / `perri_auto_log` and
/// sends `perri_auto_state` / `perri_auto_log_rows`: Perri's auto mode on this
/// Mac (`docs/perri-auto-mode.md`). Advertised to local peers only.
pub const FEATURE_PERRI_AUTO: &str = "perri_auto_v1";

/// The primary sends paired iPhones and iPads each Mac's auto-mode status card
/// (`perri_auto_status`) and takes `device_perri_auto_off` and
/// `device_act_perri_auto`. Advertised to network peers.
pub const FEATURE_PERRI_AUTO_STATUS: &str = "perri_auto_status_v1";

/// The primary sends paired iPhones and iPads each Mac's open PRs
/// (`changes_device_state`) and takes `changes_watch`. Advertised to network
/// peers. A connected personal host that publishes no frame needs updating.
pub const FEATURE_CHANGES_DEVICE: &str = "changes_device_v1";

/// The primary answers a decision of its own sessions for an accepted Act
/// iPhone or iPad (`device_act_decide` with `host` = `Welcome.host`) and tells
/// each device whether it may (`decision_request.you_may_answer`). The phone
/// offers answering only against a primary that lists this
/// (`docs/device-decisions.md`, "On the primary").
pub const FEATURE_ACT_DECIDE: &str = "act_decide_v1";

/// The primary runs a signed `device_act_perri_queue` (defer, ignore, hold or
/// unhide a PR in the Perri queue) for an accepted Act device. Advertised only
/// by a primary whose manual states live in its own store (`Home` mode): a
/// satellite, a work Mac and a primary whose queue is off never list it
/// (`docs/device-approvals.md`, "`perri_queue`").
pub const FEATURE_ACT_PERRI_QUEUE: &str = "act_perri_queue_v1";

/// The primary relays a paired Act device's pictures (`device_act_send.images`).
/// The phone offers picture controls only against a primary that lists this AND
/// a chat whose `session_device_gate` carries `images`.
pub const FEATURE_DEVICE_ACT_IMAGES: &str = "device_act_images_v1";

/// An agent offers a local command (`nostromo.offer_command`) the operator runs
/// with one click on this Mac (`docs/terminal.md`, "Offered commands"): the
/// `command_offers` frame and `command_offers_set_enabled`, for the verified Mac
/// app only. Run Command (`run_command_v1`) is the runner it uses.
pub const FEATURE_COMMAND_OFFERS: &str = "command_offers_v1";

/// The daemon sends `standup_state` and answers `standup_day_request`: the
/// Stand-up tab's reports, parsed and linked by the daemon (Sensitive; never
/// sent to a network peer). An older Mac ignores the new frame types.
pub const FEATURE_STANDUP: &str = "standup_reports_v1";

/// The daemon answers `device_sharing_get`, `device_sharing_set` and
/// `session_sharing_set` and pushes `device_sharing_state` (which of this
/// Mac's sessions its owner's paired devices may see). Advertised to the
/// verified operator app only.
pub const FEATURE_DEVICE_SHARING: &str = "device_sharing_v1";

/// The daemon takes a `standup:<date>:<item id>` item id in
/// `work_send_preview_request` and `work_send` (Send to agent for a report
/// item). Advertised only when the stand-up source and the work send path are
/// both installed; a Mac shows "Send to agent…" on report items only when it
/// is present (an older daemon would answer `unknown_item`).
pub const FEATURE_STANDUP_SEND: &str = "standup_send_v1";

/// The daemon keeps every open focus's session running and sends
/// `session_autostart_state` to the verified operator app (`docs/session-autostart.md`).
pub const FEATURE_SESSION_AUTOSTART: &str = "session_autostart_v1";

/// The optional capability advertised in `Welcome.features`: this daemon fills
/// `SessionInfo`'s per-session activity counters (`agent_turns`,
/// `agent_messages`, `agent_problems`, `activity_epoch`, `last_problem`).
pub const FEATURE_FOCUS_ACTIVITY: &str = "focus_activity_v1";

/// The optional capability advertised in `Welcome.features`: for a paired
/// device, every conversation frame this daemon sends for a session it hosts
/// itself (`SessionTurns`, `SessionTurnDelta`, `SessionTurnOrigin`,
/// `SessionApprovalStall`, `SessionQuestionState`) has passed `chat_safe` (the
/// newest 20 turns, secret redaction, size caps), built-in sessions'
/// conversations are refused, and a withheld session is answered
/// `session_attach_refused`. A property of the code, not a setting: announced
/// unconditionally to every peer kind that receives a features list. A
/// satellite's routed chats were already redacted before this and are not what
/// it is about: never key routed behaviour on it. It says nothing about PANE
/// content (untouched by PR #695).
pub const FEATURE_DEVICE_READ_SAFE: &str = "device_read_safe_v1";

/// Advertised in `Welcome.features` by a primary (a daemon with a device hub)
/// that understands `note_kind: "visual"`, routes `visual_show` and re-checks
/// every `visual_data` it relays. A phone shows Show only while the primary it
/// is connected to listed it; a satellite's `show_picture` tool works only
/// while its primary's latest Welcome listed it (`docs/agent-visuals.md`).
pub const FEATURE_AGENT_VISUALS: &str = "agent_visuals_v1";

/// Advertised in `Welcome.features` by a primary (a daemon with a device hub)
/// that takes `client_diagnostics_report` from a paired iPhone or iPad and
/// answers it with `client_diagnostics_result`. A phone offers "Send snapshot
/// now" only while its primary listed it (`docs/client-diagnostics.md`).
pub const FEATURE_CLIENT_DIAGNOSTICS: &str = "client_diagnostics_v1";

/// Advertised in `Welcome.features` by a primary whose TLS identity is loaded
/// (`ipc::tls`), on every transport. A hint for UI only: a plaintext `Welcome`
/// can be forged, so no client takes a pin from it, and it carries none.
pub const FEATURE_TLS: &str = "tls_v1";

/// The optional capability advertised in `Welcome.features`: this daemon takes
/// `session_commands_get` (answered with `session_commands`), and writes
/// `local_command` turn origins and slash-command echo turns.
pub const FEATURE_SLASH_COMMANDS: &str = "slash_commands_v1";

/// The optional capability advertised in `Welcome.features`: this daemon takes
/// `session_mcp` (answered with `session_mcp_result`).
pub const FEATURE_SESSION_MCP: &str = "session_mcp_v1";

/// The optional capability advertised in `Welcome.features`: this daemon keeps a
/// private conversation history and takes the `conversation_*` verbs (operator
/// app only; never offered to a network or non-operator peer).
pub const FEATURE_CONVERSATION_HISTORY: &str = "conversation_history_v1";

/// The optional capability advertised in `Welcome.features`: this daemon gives
/// queued user messages stable ids and takes `session_queue_watch`,
/// `session_queue_take_back` and `session_queue_remove` (see `docs/message-queue.md`).
pub const FEATURE_SESSION_QUEUE: &str = "session_queue_v1";

/// A turn may answer several queued messages merged into one frame
/// (`Turn.user_parts`). The daemon advertises it in `welcome.features`; a client
/// that renders such a turn declares the same string in `Hello.capabilities`.
/// Merging happens only while every client attached to a session declared it.
pub const FEATURE_MERGED_TURNS: &str = "merged_turns_v1";

// ── message queue (session_queue_v1) ──────────────────────────────────────────

/// What a queued entry is, on the wire. Daemon-injected items are never shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueEntryKindWire {
    /// A person typed it into a client.
    Typed,
    /// The app composed it (a Tell notify, a work-item send, a seeded first message).
    App,
    /// An Act device sent it (`device_name` says which). The Mac may take it back.
    Device,
}

/// One queued message the client may show. `text` is exactly what will be written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntryWire {
    pub id: String,
    pub kind: QueueEntryKindWire,
    pub text: String,
    pub image_count: u32,
    /// The text is a typed slash command (the CLI runs it as a command).
    pub command: bool,
    /// For an `app` entry: `mother_overview`, `work_item` or `agent_seed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_label: Option<String>,
    /// The opaque `client_ref` the sender gave, echoed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ref: Option<String>,
    /// For a `device` entry: the device's name, from the daemon's own record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// True for a typed or a device entry.
    pub can_take_back: bool,
    /// Present, and equal, on the entries that will be written together as one
    /// frame (two or more typed messages merging); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_group: Option<u32>,
}

/// The typed message held for a Claude sign-in. It carries no text: the sign-in
/// card owns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldEntryWire {
    pub id: String,
    pub hold_id: String,
    pub can_take_back: bool,
}

/// Why a `SessionQueue` snapshot was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueChangeReason {
    Delivered,
    TakenBack,
    Removed,
    /// Stop (the interrupt) dropped the queue.
    Stopped,
    /// The session was stopped by the user (or replaced): the queue is gone.
    SessionStopped,
    Queued,
}

/// What changed, for a client that wants to say so. `ids` are the entries concerned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueChangeWire {
    pub reason: QueueChangeReason,
    pub ids: Vec<String>,
}

/// The daemon's answer to a take-back or a remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueResultCode {
    TakenBack,
    Removed,
    AlreadyDelivered,
    NotFound,
    NotAllowed,
}

/// One entry Stop dropped, handed back to the operator that pressed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueReturnedEntry {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

/// Where a conversation stands, computed at list time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConversationStatus {
    /// Live in a focus; `open` when that focus is in the pushed registry.
    Running {
        tag: String,
        open: bool,
    },
    /// Claude no longer has the file.
    UnavailableDeleted,
    /// The file is empty or is not a transcript.
    UnavailableUnreadable,
    /// The working directory no longer exists (`worktree`: it was a linked
    /// worktree; `active_elsewhere`: the transcript was also written to in the
    /// last two minutes, so a resume needs that confirmation too).
    FolderGone {
        worktree: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        active_elsewhere: bool,
    },
    /// The transcript was written to in the last two minutes and no Nostromo
    /// session runs it: it may be open in another Claude window.
    ActiveElsewhere,
    Available,
}

/// One row of the history, as sent to the operator app. A sensitive entry
/// carries no branch, path, project name, PR numbers or first prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationEntryWire {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_numbers: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    /// The fixed reason word when no first prompt is shown (`command:/name` names only the command).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt_withheld: Option<String>,
    pub sensitive: bool,
    pub last_active_ms: i64,
    pub status: ConversationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from_tag: Option<String>,
    /// The path of Claude's file, for "Show Transcript in Finder" (never shown as text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// For a conversation whose worktree is gone: its main checkout, when that
    /// still exists. What "Resume in <main repo>" resumes in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_checkout: Option<String>,
    /// The conversation runs in a private no-codebase folder (its project reads
    /// "No codebase"). Carried by a sensitive entry too: it is no content.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_codebase: bool,
    /// `terminal` for a conversation started outside Nostromo; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// The outcome of `conversation_resume`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationResumeOutcome {
    /// It is running in an open focus: switch to `tag`; nothing started.
    Switch,
    /// `tag` is reserved; create the focus and attach (the daemon spawns with `--resume`).
    Ready,
    Refused,
}
/// The optional capability advertised in `Welcome.features`: this daemon keeps
/// the author's open-PR list, takes `authored_prs_demand` and
/// `authored_prs_refresh`, and sends `authored_prs` to a client that names
/// `Topic::AuthoredPrs`.
pub const FEATURE_AUTHORED_PRS: &str = "authored_prs_v1";

/// The hand-off half of the author's PR list: preview, notify, start a session
/// and link, plus the additive `told` and `pill` fields on each row.
pub const FEATURE_AUTHORED_PRS_NOTIFY: &str = "authored_prs_notify_v1";

/// Perri's verdict on a PR's head: the additive `head_sha_short` and `perri`
/// fields on each row of the author's PR list.
pub const FEATURE_AUTHORED_PRS_PERRI: &str = "authored_prs_perri_v1";

/// Merge conflicts on merge-ready PRs: the additive `conflicts` and
/// `conflicts_checked_at` fields on each row of the author's PR list. An older
/// daemon never sends them; a client keys off the row field alone.
pub const FEATURE_AUTHORED_PRS_CONFLICTS: &str = "authored_prs_conflicts_v1";

/// Acknowledging a PR's comments and threads: the additive
/// `acknowledged` field on each row, the `authored_pr_mark_handled`
/// verb (answered with `authored_pr_mark_handled_result`) and the agent tool
/// `nostromo.mark_pr_handled`. An older client ignores the field.
pub const FEATURE_AUTHORED_PRS_ACK: &str = "authored_prs_ack_v1";

/// The guarded Merge verb (`authored_pr_merge`, answered with
/// `authored_pr_merge_result`).
pub const FEATURE_AUTHORED_PRS_MERGE: &str = "authored_prs_merge_v1";

/// The Merge verb goes through the base branch's merge queue where one is
/// required: rows carry `merge_via` (`direct` or `queue`) and, while queued,
/// `queue`; the merge request may carry `expected_via`; the answer may be
/// `queued` (`{"status":"ok","value":{"code":"queued"}}`) or `already_queued`.
pub const FEATURE_AUTHORED_PRS_MERGE_QUEUE: &str = "authored_prs_merge_queue_v1";

/// The optional capability advertised in `Welcome.features` to local peers:
/// this daemon serves `keep_awake_get` and `keep_awake_set` and sends
/// `keep_awake_state`. Never advertised to a network peer.
pub const FEATURE_KEEP_AWAKE: &str = "keep_awake_v1";

/// The optional capability advertised in `Welcome.features`: this daemon takes
/// `tracker_edit` (the pane edits the board as the user) and answers with
/// `tracker_edit_result`. The Mac shows its edit controls only when present.
pub const FEATURE_TRACKER_EDIT: &str = "tracker_edit_v1";

/// The optional capability advertised in `Welcome.features`: every conflict in
/// `tracker_board` has a stable `conflict_id`, and `resolve_conflict` names the
/// conflict it settles by it (a position is refused). A client without it can
/// still show conflicts but its `resolve_conflict` is refused with a clear
/// error rather than settling a different value than the one it showed.
pub const FEATURE_TRACKER_CONFLICT_IDS: &str = "tracker_conflict_ids_v1";

/// The optional capability advertised in `Welcome.features`: this daemon
/// decodes the pane op `ack_dropped` (forget the dropped-conflict count the
/// user was shown). A daemon with `tracker_conflict_ids_v1` can lack it (ids
/// shipped first), so it has its own flag: a pane that sends `ack_dropped`
/// without it gets an undecodable frame.
pub const FEATURE_TRACKER_ACK_DROPPED: &str = "tracker_ack_dropped_v1";

/// Ops in one `tracker_edit`.
pub const MAX_TRACKER_EDIT_OPS: usize = 50;

/// One edit the user makes in the tracker pane (`ClientMsg::TrackerEdit`).
/// A separate type from the agent tool's `Op`: `restore`, `clear_badge` and
/// `resolve_conflict` exist only here, so an agent can never call them.
/// `title`/`body` are the names the pane uses for an item's text and note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TrackerPaneOp {
    /// The tick (`done`) and untick (the previous status, or `todo`).
    Status {
        id: String,
        status: String,
    },
    /// Sets the given fields (at least one). `title` is one line of at most 80
    /// characters; `text` (at most 500) is for a short rewrite (`restore_text` undoes a restructure); `body`
    /// is the note (`""` clears it).
    Edit {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    /// A new item with a generated id (reported in `TrackerEditResult.created`).
    Add {
        section: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    Move {
        id: String,
        section: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    Remove {
        id: String,
    },
    /// Puts an item's text back exactly as it was (undoing a restructure):
    /// unlike `edit`'s `text` it is not cut at 500 characters, so a long line
    /// that came from the file returns whole. One line; over 8,000 characters
    /// (the cap of a note) only the item's recorded original is accepted.
    RestoreText {
        id: String,
        text: String,
    },
    /// Puts an item back from its exact markdown (`ViewItem.source`),
    /// byte for byte.
    Restore {
        source: String,
        section: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// The user accepts the item's current sensitive-looking text: it is no
    /// longer badged or withheld from agents (until the content changes).
    ClearBadge {
        id: String,
    },
    /// The user acknowledges that older losing values of item `id` were
    /// dropped by a cap (the item's `dropped_conflicts`): clears that count.
    /// Refused when more were dropped since the edit's `base_version`, so the
    /// user never hides a loss they haven't seen. Additive; pane-only like
    /// the other ops of this type.
    AckDropped {
        id: String,
    },
    /// Settles a conflict on `field` of item `id` (`removed` for a removed
    /// item): `keep` is `current` or `losing`. `conflict_id` (from the view)
    /// names the one losing value: positions shift as conflicts arrive, are
    /// settled elsewhere or fall off the caps, so it is required, and a
    /// conflict that no longer exists is refused with nothing written.
    ResolveConflict {
        id: String,
        field: String,
        keep: ConflictKeep,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conflict_id: Option<String>,
        /// The pre-`conflict_id` pick by position. Still parsed so an old
        /// client gets a clear refusal; never acted on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<u32>,
    },
}

/// Which side of a conflict the user keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKeep {
    Current,
    Losing,
}

/// Why a `tracker_edit` changed nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerEditError {
    /// `invalid_args`, `unknown_item`, `invalid_status`, `board_too_large`,
    /// `no_tracker`, `path_not_allowed`, `board_missing`, `board_unreadable`,
    /// `io`, `not_operator_app`, `not_supported`.
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The failing op's position, when the failure is one op's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// The pane's view is out of date (a conflict that is gone, drops it has
    /// not seen, an item changed since): re-read the board and let the user
    /// try again. Set together with `invalid_args`, which an older client
    /// still reads; absent (false) otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// One slash command a session's CLI reports (`ServerMsg::SessionCommands`).
/// `description` is one sanitised line of at most 200 characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommandEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub builtin: bool,
}

/// What a session waiting for a Claude sign-in is doing (`ClaudeLoginSession`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeLoginPhase {
    /// The failed message is held, and goes out again once the login changes.
    Waiting,
    /// The held message was written again and its turn has not ended.
    Resending,
    /// The failed turn had already done real work (or was not started by a
    /// message the daemon wrote): the message is held but only a human resends it.
    NotResendable,
    /// Paused, but there is no message to send again.
    PausedNoHold,
}

/// Whether the daemon can see the Claude credential change (`ClaudeLoginState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeLoginWatch {
    Keychain,
    Unavailable,
}

/// One session waiting for a Claude sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeLoginSession {
    pub tag: String,
    /// The hold a `ClaudeLoginAction` names; `None` when nothing is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_id: Option<String>,
    pub phase: ClaudeLoginPhase,
    /// Messages sent to the session since, kept in order behind the held one.
    pub queued: u32,
    /// When the turn failed (RFC 3339, UTC, whole seconds).
    pub failed_at: String,
    /// How many more times the daemon may send the message again by itself.
    pub auto_resends_left: u8,
}

/// What a `ClaudeLoginAction` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeLoginActionKind {
    Retry,
    Discard,
}

/// The role a connection declares in its `Hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HelloRole {
    Client,
    Satellite {
        host: String,
        egress: crate::ipc::devices::Egress,
    },
}

/// Why a routed request could not be sent to a host. A client must treat a
/// reason it does not know as a generic "unavailable" (`Unavailable` is the
/// decode fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostUnavailableReason {
    NotConnected,
    EgressMetadata,
    Busy,
    #[serde(other)]
    Unavailable,
}

/// Where a question stands, as a device's attach is told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestionState {
    /// Unanswered. `answerable`: a device may answer it (single question,
    /// single select); otherwise it reads "Answer it on <host>".
    Open { answerable: bool },
    Answered {
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
    },
    /// A held question ended without an answer.
    Closed,
    /// A state this build does not know (a newer host's): the decode
    /// fallback. A client reads it as "answer it on the host".
    #[serde(other)]
    Unknown,
}

/// Where a tool-permission prompt stands, as a device's attach is told. There
/// is no verb that changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallState {
    Waiting,
    Approved,
    Denied,
    /// A state this build does not know: the decode fallback.
    #[serde(other)]
    Unknown,
}

/// Why a routed `session_attach` was refused or ended. A client must treat a
/// reason it does not know as "stays on host" (`Unknown` is the decode
/// fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachRefusal {
    /// The focus (or this whole host) keeps its transcript at home: PHI,
    /// sensitive, unknown tag, or `share_transcripts = false`.
    StaysOnHost,
    /// The satellite has no room for another routed read.
    Busy,
    /// A reply for this attach was dropped: attach again for a fresh snapshot.
    Resync,
    #[serde(other)]
    Unknown,
}

/// One connected satellite, as `Hosts` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    pub name: String,
    pub egress: crate::ipc::devices::Egress,
    pub connected_since: chrono::DateTime<chrono::Utc>,
    pub last_seen: chrono::DateTime<chrono::Utc>,
}

/// What gesture started a run (a closed set: audited as-is).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunGesture {
    /// Terminal ▸ Run Command…
    Modal,
    /// Shift+click on an offered command (slice 2).
    ShiftReview,
    /// ⌘+click on an offered command (slice 2).
    CmdRun,
}

/// Where a run's command text came from (closed set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    Typed,
    /// An agent's offered command (slice 2).
    Offer,
}

/// Where a `run_command_start`'s command text comes from, as the app asks for it.
///
/// `Offer` names an agent's offered command by id and the SHA-256 of the text the
/// app displayed; the daemon runs the text it stored for that offer, never text
/// from the request, and only when the two hash the same. `Typed` is text the
/// person wrote (Run Command's sheet); `edited_from_offer` names the offer an
/// edited text started as (shift+click review), recorded in the audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunStartSource {
    Typed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edited_from_offer: Option<String>,
    },
    Offer {
        offer_id: String,
        sha256: String,
    },
}

impl Default for RunStartSource {
    fn default() -> Self {
        Self::Typed {
            edited_from_offer: None,
        }
    }
}

impl RunStartSource {
    /// The plain typed source (what a frame without `source` means).
    pub fn is_plain_typed(&self) -> bool {
        matches!(
            self,
            Self::Typed {
                edited_from_offer: None
            }
        )
    }
}

/// Where an offered command stands (closed set). `pending` is daemon-internal
/// (an offer call not yet seen in its own conversation) and is never sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfferState {
    Pending,
    /// Runnable (after `runnable_after`).
    Live,
    /// The offering session ended.
    ExpiredSession,
    /// Twelve hours passed.
    Expired,
    /// A later offer of the same agent named this one in `replaces`.
    Replaced,
    /// The call was seen in a conversation but no offer call from that focus
    /// matched it: the card is shown, with copy only.
    NotRunnableHere,
    /// The person turned offers off: no run control.
    Disabled,
}

impl OfferState {
    /// The name the audit and the refusals use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Live => "live",
            Self::ExpiredSession => "expired_session",
            Self::Expired => "expired",
            Self::Replaced => "replaced",
            Self::NotRunnableHere => "not_runnable_here",
            Self::Disabled => "disabled",
        }
    }
}

/// One offered command as the operator app shows it (`command_offers`).
/// Immutable: a changed command is a new offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOfferWire {
    pub offer_id: String,
    /// The offering tool call in the conversation: the card goes there.
    pub tool_use_id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub agent: String,
    /// The directory a run would use, resolved once by the daemon.
    pub cwd: String,
    pub offered_at: chrono::DateTime<chrono::Utc>,
    /// Not runnable before this (one second after the card could be seen).
    pub runnable_after: chrono::DateTime<chrono::Utc>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub state: OfferState,
}

/// How a run ended (closed set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Exit,
    Stopped,
    TimedOut,
    CouldNotStart,
}

/// A run's output as the operator app shows it: the head, the tail and how
/// many lines lie between them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOutputWire {
    pub head: String,
    pub tail: String,
    pub omitted_lines: u64,
}

/// One run in a `RunCommandSnapshotRun`. A running one has no outcome and shows
/// the output so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfoWire {
    pub run_id: String,
    pub tag: String,
    pub script: String,
    pub cwd: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub source: RunSource,
    pub gesture: RunGesture,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RunOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub output: RunOutputWire,
}

/// What a device answers a held tool-permission prompt. Two values only:
/// never "this session", "always", a note or a stop (those decode `unknown`,
/// which every check refuses as `malformed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceApproveAnswer {
    AllowOnce,
    Deny,
    #[serde(other)]
    Unknown,
}

impl DeviceApproveAnswer {
    /// The wire name, as it is in the signed body.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::Deny => "deny",
            Self::Unknown => "unknown",
        }
    }
}

/// What a device answers an open decision: one of its offered choices, or
/// Dismiss. Anything else decodes `unknown`, which every check refuses
/// `malformed` before the signature is looked at.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeviceDecisionAnswer {
    Choice {
        choice_id: String,
    },
    Dismiss,
    #[serde(other)]
    Unknown,
}

impl DeviceDecisionAnswer {
    /// The answer as it is in the signed body: `choice:{choice_id}` or `dismiss`.
    pub fn signed_form(&self) -> Option<String> {
        match self {
            Self::Choice { choice_id } => Some(format!("choice:{choice_id}")),
            Self::Dismiss => Some("dismiss".to_string()),
            Self::Unknown => None,
        }
    }
}

/// Why a decision stays on the Mac that raised it, whatever the switch says:
/// the card cannot be shown whole and checked on a phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStay {
    TooManyChoices,
    TooLong,
    HiddenCharacters,
    #[serde(other)]
    Unknown,
}

/// Why `device_perri_state` carries no new state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevicePerriError {
    NotOperatorApp,
    SaveFailed,
    #[serde(other)]
    Unknown,
}

/// Why `device_decisions_state` carries no new state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceDecisionsError {
    NotOperatorApp,
    SaveFailed,
    #[serde(other)]
    Unknown,
}

/// Why `device_approvals_state` carries no new state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceApprovalsError {
    NotOperatorApp,
    SaveFailed,
    #[serde(other)]
    Unknown,
}

/// One manual state, as `ServerMsg::PerriHiddenSync` carries it.
pub type HiddenEntryWire = crate::data::perri_curation::store::HiddenEntry;

/// The most entries one `PerriHiddenSync` carries.
pub const MAX_HIDDEN_SYNC_ENTRIES: usize = 500;

/// The manual-state verbs of `ClientMsg::PerriQueueAct`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerriQueueVerb {
    Defer,
    Ignore,
    Hold,
    Unhide,
    /// A verb this daemon does not know: refused with `invalid_args`.
    #[serde(other)]
    Unknown,
}

fn ok_outcome() -> String {
    "ok".to_owned()
}

/// Messages sent from a TUI client to the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        client_id: String,
        protocol_version: u32,
        /// What the client says it is. The Mac app sends `"mac_app"`; together
        /// with the verified bundle of the connecting process (see
        /// [`crate::ipc::peer_verify::classify_peer`]) that makes the connection
        /// the operator app. A claim alone grants nothing. Absent from older
        /// clients, which connect as ordinary local peers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_kind: Option<String>,
        /// What the client can render beyond the base protocol, by feature
        /// string (see [`FEATURE_MERGED_TURNS`]). Absent from older clients.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
        /// What this connection is for. Absent means an ordinary client. A
        /// satellite's uplink says `Satellite`; the primary honours it only on
        /// a WebSocket whose token belongs to a satellite record naming the
        /// same host and egress (a claim alone grants nothing).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<HelloRole>,
        /// The build the client says it is (commit, date, dirty). UNTRUSTED,
        /// unsigned and information only: decoded leniently, so anything not
        /// in the strict form is `None` and never costs the Hello
        /// (see [`crate::ipc::client_build`]). Absent from older clients.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::ipc::client_build::lenient_client_build"
        )]
        client_build: Option<crate::ipc::client_build::ClientBuild>,
    },
    Subscribe {
        #[serde(deserialize_with = "lenient_topics")]
        topics: Vec<Topic>,
        /// Declares that this client can actually present a decision-modal
        /// request to a human and answer it — the fact `nostromo.ask_decision`
        /// needs before it will submit a request rather than fail fast with
        /// `no_operator`. Naming `Topic::Decision` in `topics` makes the same
        /// claim; either is sufficient (see the `Decision` variant's doc
        /// comment above). `#[serde(default)]` so a client that predates this
        /// field (or simply omits it) decodes as `false` — never silently
        /// promoted to an operator by an absent key.
        #[serde(default)]
        renders_decisions: bool,
        /// Declares that this client renders permission-approval requests
        /// (`ApprovalRequest`) and can answer them. Counts only from the
        /// verified Mac app: it makes the connection an approval presenter,
        /// the fact the daemon needs before it holds a request for a human
        /// instead of denying it. `#[serde(default)]`: a client that predates
        /// the field decodes as `false` and is never a presenter.
        #[serde(default)]
        renders_approvals: bool,
        /// Optional client capabilities (`terminal_ui`, later
        /// `remote_shell_confirm`, `terminal_follow_ui`). Recorded only for
        /// the verified Mac app; a capability grants nothing by itself.
        /// `#[serde(default)]`: an older client sends none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
        /// The `operator_nonce` from this connection's `Welcome`. A verified
        /// app's terminal verbs are honoured only after a `Subscribe` that
        /// echoes it (and a fresh look at the peer): bytes a process wrote
        /// before `exec`ing the genuine app cannot contain it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
        /// Per topic, the last `seq` this client saw (see [`crate::ipc::seq`]).
        /// A daemon that advertises `"seq"` replays what the topic published
        /// after it, or tells the client it cannot (`ServerMsg::Gap`). Sent
        /// only to a daemon that advertised `"seq"`; absent means "no resume".
        /// A topic this build does not know is dropped.
        #[serde(
            default,
            skip_serializing_if = "BTreeMap::is_empty",
            deserialize_with = "lenient_resume"
        )]
        resume: BTreeMap<Topic, u64>,
        /// The daemon run (`Welcome.seq_epoch`) the numbers in `resume` were
        /// given under. A different value from the daemon's own means the
        /// numbers are from before a restart: no topic is replayed, each gets
        /// its snapshot and a `Gap { daemon_restarted }`. Absent: the numbers
        /// are compared as they are (a client that predates the field).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq_epoch: Option<u64>,
    },
    Ping,

    // ── Retired PTY commands (R2) ─────────────────────────────────────────────
    /// Retired (R2, 2026-10): decoded and answered with `pty_host_removed`; kept so FND-1 ordinals stay stable.
    /// Formerly: spawn a new PTY in the daemon.
    PtySpawn {
        pty_id: String,
        cmd: String,
        args: Vec<String>,
        cols: u16,
        rows: u16,
        cwd: Option<PathBuf>,
        /// View/agent tag so the daemon can identify PTYs on reattach.
        client_tag: String,
    },

    /// Retired (R2, 2026-10): decoded and answered with `pty_host_removed`; kept so FND-1 ordinals stay stable.
    /// Formerly: send raw bytes to a PTY's stdin.
    PtyInput {
        pty_id: String,
        #[serde(with = "base64_bytes")]
        bytes: Vec<u8>,
    },

    /// Retired (R2, 2026-10): decoded and answered with `pty_host_removed`; kept so FND-1 ordinals stay stable.
    /// Formerly: resize a PTY.
    PtyResize {
        pty_id: String,
        cols: u16,
        rows: u16,
    },

    /// Retired (R2, 2026-10): decoded and answered with `pty_host_removed`; kept so FND-1 ordinals stay stable.
    /// Formerly: kill a PTY and its child process.
    PtyKill {
        pty_id: String,
    },

    /// Retired (R2, 2026-10): decoded and answered with `pty_host_removed`; kept so FND-1 ordinals stay stable.
    /// Formerly: attach to an existing PTY.
    PtyAttach {
        pty_id: String,
    },

    /// Retired (R2, 2026-10): decoded and answered with `pty_host_removed`; kept so FND-1 ordinals stay stable.
    /// Formerly: stop receiving output from a PTY without killing it.
    PtyDetach {
        pty_id: String,
    },

    /// Retired (R2, 2026-10): decoded and answered with `pty_host_removed`; kept so FND-1 ordinals stay stable.
    /// Formerly: request a snapshot of all live PTYs owned by this daemon.
    PtyList,

    // ── persistent session commands (protocol v3) ─────────────────────────────
    /// Start (or resume) a focus's persistent stream-json session. Idempotent:
    /// spawning an already-live tag is a no-op that still succeeds.
    SessionSpawn {
        /// Focus tag — stable local key for the session.
        tag: String,
        /// Agent passed to `--agent`.
        agent_name: String,
        /// Human-facing name passed to `-n` (and `--remote-control` when on).
        view_name: String,
        cwd: Option<PathBuf>,
        /// Resume this `claude` session id if supplied; otherwise the daemon
        /// uses its persisted id for the tag, or assigns a fresh one.
        session_id: Option<String>,
        /// Spawn with `--remote-control <view_name>` for native cross-device
        /// (phone) control via Anthropic's relay.
        remote_control: bool,
        /// The focus has no codebase and must run in its own folder: the daemon
        /// refuses the spawn when `cwd` is absent, without waiting for the focus
        /// registry push (which the app debounces). Absent: not claimed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_codebase: bool,
    },

    /// Attach to a session: daemon replies with a `SessionTurns` snapshot then
    /// streams `SessionTurnDelta` / `SessionState`. Multiple clients may attach
    /// to the same tag (broadcast fan-out — mirroring).
    SessionAttach {
        tag: String,
        /// The satellite to ask; absent is this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// An Act device that can show and answer a held tool-permission
        /// prompt asks for its cards and the approvals gate. Only an attach
        /// with this set can receive either; an older app never sets it and
        /// sees exactly what it saw before.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        approval_cards: bool,
    },

    /// Stop receiving deltas for a session without stopping the child.
    SessionDetach {
        tag: String,
        /// The satellite to ask; absent is this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// Enqueue a user message; the daemon writes it to the child's stdin.
    SessionSend {
        tag: String,
        text: String,
        /// Absolute paths to image files; daemon reads + base64-encodes them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<String>,
        /// Opaque, at most 64 printable ASCII characters; echoed in the queue
        /// view so the sender can recognise its own message. Anything else is
        /// ignored, never refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_ref: Option<String>,
    },

    /// Watch a session's message queue (`session_queue_v1`): answered at once
    /// with the current `SessionQueue`, then one on every change, on this
    /// connection only. Refused for network peers.
    SessionQueueWatch {
        tag: String,
    },

    /// Take a queued typed message back to edit it (answered with
    /// `SessionQueueResult`, text and images included). Verified Mac app only,
    /// with the connection's `operator_nonce`.
    SessionQueueTakeBack {
        tag: String,
        id: String,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// Remove a queued typed message without returning its text. Same gate as
    /// `SessionQueueTakeBack`.
    SessionQueueRemove {
        tag: String,
        id: String,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// Close the tab `pane_id` in focus `tag` (the tab's × button). Refused for
    /// the review queue and the REPL, which are never closable; see
    /// `PaneRegistry::close_tab`.
    ClosePane {
        tag: String,
        pane_id: String,
    },

    /// Interrupt the turn the session is running right now (the Stop button),
    /// leaving the session itself alive and ready for the next message. Distinct
    /// from [`ClientMsg::SessionControl`]'s `Stop`, which kills the session. A
    /// no-op when the session is idle. Also drops any messages queued behind
    /// the running turn: Stop means stop, not "stop and immediately start the
    /// next thing".
    SessionInterrupt {
        tag: String,
    },

    /// Lifecycle control (stop / restart / new_session).
    SessionControl {
        tag: String,
        action: SessionAction,
    },

    /// Superseded by `ApprovalAnswer`: every peer is refused with an `Error`
    /// and nothing happens.
    SessionAnswerPermission {
        tag: String,
        request_id: String,
        decision: PermissionDecision,
    },

    /// Request a snapshot of all daemon-hosted sessions.
    SessionList {
        /// The satellite to ask; absent is this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// The Mac app publishes its full focus registry to the daemon. Replaces the
    /// daemon's in-memory registry wholesale.
    FocusRegistryPush {
        focuses: Vec<FocusMeta>,
        /// `Some(2)`: a complete list from the operator's app with run facts
        /// (`FocusMeta.cwd`, `keep_running`). Absent: an older app.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<u32>,
    },
    /// Request a snapshot of the current focus registry.
    FocusList {
        /// The satellite to ask; absent is this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// Request a Mother job action (cancel / retry / force-start).
    /// The daemon shells out to `mother <action> <job_id>` and re-broadcasts
    /// a fresh `ServerMsg::MotherJobs` on completion.
    MotherAction {
        job_id: String,
        action: MotherActionKind,
    },

    /// Resume an awaiting Mother job by supplying the operator's answer.
    /// The daemon shells out to `mother resume <job_id> <answer>` and
    /// re-broadcasts a fresh `ServerMsg::MotherJobs` on completion.
    MotherResume {
        job_id: String,
        answer: String,
    },

    /// Request a Perri action. The daemon shells out to `perri <action> …` or
    /// `gh …` and the native Perri source re-broadcasts a fresh `PerriState`
    /// via the watch channel.
    ///
    /// Recognised actions:
    ///   - `"load_pr"` — requires `pr_number` + `repo`
    ///   - `"clear"`   — clears the current PR; `pr_number`/`repo` are ignored
    ///   - `"approve"` — requires `pr_number` + `repo`; resolves the HEAD sha,
    ///     posts `gh pr review --approve`, then writes the Phase 1 approval
    ///     signal (approvals.jsonl + queue.dirty) for instant queue suppression.
    ///     No comment body — iOS approve is comment-free.
    PerriAction {
        /// Action to perform (`"load_pr"`, `"clear"`, or `"approve"`).
        action: String,
        /// PR number for `load_pr` and `approve`; `None` for `clear`.
        pr_number: Option<u64>,
        /// `owner/name` repo slug for `load_pr` and `approve`; `None` for `clear`.
        repo: Option<String>,
        /// The focus whose PR under review `load_pr`/`clear` moves (W7).
        ///
        /// The PR under review is a property of the focus, so an affordance in
        /// focus X must move X's pin and nobody else's. Optional and defaulted
        /// so a client built before W7 still round-trips: it addresses the
        /// built-in `perri` focus, which is where its one PR surface lived.
        #[serde(default)]
        tag: Option<String>,
    },

    /// Answer a `ServerMsg::DecisionRequest` (W6 decision modals).
    ///
    /// `choice_id: None` means dismissed without choosing — a distinct,
    /// meaningful outcome, not a default choice — so unlike most optional
    /// fields in this protocol, this one is **not** `skip_serializing_if`:
    /// it is always present on the wire, as a string or as `null`.
    ///
    /// `operator_nonce` echoes the nonce this connection's `Welcome` carried.
    /// The daemon applies an answer only when it matches (AP1b): bytes a
    /// process wrote before the daemon verified it cannot contain it. Additive:
    /// absent from the wire when `None`.
    DecisionAnswer {
        request_id: String,
        #[serde(default)]
        choice_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The human's answer to a held permission request (`ApprovalRequest`).
    /// Applied only from the verified Mac app: it must echo the connection's
    /// `operator_nonce` and pass the same answer-time peer re-check as a
    /// `DecisionAnswer`. First answer wins; a later one is refused with
    /// `ApprovalAnswerRefused`. Refused for network peers.
    ApprovalAnswer {
        request_id: String,
        decision: crate::approvals::wire::ApprovalDecision,
        /// The Mac window the human answered in (shown in the log).
        window_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The human revoked one active session rule (AP4). Applied only from the
    /// verified Mac app with the connection's `operator_nonce`; an unknown rule
    /// changes nothing and is answered with the tag's current rules. Refused for
    /// network peers.
    ApprovalRevokeSessionRule {
        tag: String,
        rule_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The human removed one persisted rule (AP6). Applied only from the verified Mac app with
    /// the connection's `operator_nonce`; an unknown rule changes nothing. Refused for network peers.
    ApprovalRemoveRule {
        rule_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The human chose to keep the quarantined rules file they reviewed (AP6): applied only if
    /// the file's SHA-256 is still `file_sha256`. Same gate as `ApprovalRemoveRule`.
    ApprovalRulesKeep {
        file_sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The human discarded the quarantined rules file (AP6): it is replaced by an empty rule
    /// set. Same gate as `ApprovalRemoveRule`.
    ApprovalRulesDiscard {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The user clicked link `link_index` of tracker item `item_id` in the
    /// pane of focus `tag` (T6). A PR link opens that PR's conversation, a
    /// Jira key its ticket and a repo-relative file path the file at its line,
    /// each as a `nostromo.show` would (same placement, same frames, the
    /// detail region's tab focused, never the transcript). Other links are
    /// opened by the client itself. The daemon takes the link from its own
    /// copy of the board, never from the client. A link that opens nothing is
    /// answered with `ServerMsg::Error`. Refused for network peers.
    TrackerOpenLink {
        tag: String,
        item_id: String,
        link_index: u32,
    },

    /// The user edits the board of focus `tag` in the pane (T3a). Applied only
    /// from the verified Mac app with the connection's `operator_nonce`, as
    /// `pane (you)`; refused for network peers (`requires_secure_connection`)
    /// and for any other local process (`not_operator_app`), with nothing
    /// written. `base_version` is the board version the pane's edit was made
    /// against: a field that changed after it, by someone else, is a conflict.
    /// All ops are applied or none (at most 50). Answered to this connection
    /// with `TrackerEditResult`; the board frame is broadcast before that.
    /// Never starts or queues an agent turn.
    TrackerEdit {
        tag: String,
        request_id: String,
        base_version: u64,
        /// The `epoch` of the board view `base_version` is from. When it is
        /// not the board's current one (the daemon lost or rolled back its
        /// state), the edit is treated as having seen nothing. Absent (an older
        /// pane): `base_version` is trusted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_epoch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
        ops: Vec<TrackerPaneOp>,
    },

    /// A page of the Approvals log (AP5), newest first. Read-only. Applied only
    /// from the verified Mac app with the connection's `operator_nonce`; answered
    /// with `ApprovalsLogPage` or `ApprovalsLogRefused`. Refused for network peers.
    ApprovalsLogQuery {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_ms: Option<i64>,
        limit: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        /// Echoed in the page, so the app can drop a page that answers an older query.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// One log entry in full (`id` is a request id or an entry id). Same rules as
    /// `ApprovalsLogQuery`; answered with `ApprovalsLogDetail`. `ts_ms` is the row's time:
    /// when set, only the day files around it are searched.
    ApprovalsLogEntry {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The Mac app reports an input it refused to treat as a human's: a
    /// synthetic click or key aimed at an Allow control. Written to the audit
    /// log; accepted only from the verified app. Refused for network peers.
    ApprovalRefusalReport {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// Which control it was aimed at (`allow_once`, …).
        control: String,
        channel: crate::approvals::wire::RefusalChannel,
    },

    /// The human's answer to a held message of a session waiting for a Claude
    /// sign-in (`ClaudeLoginState`): send it again now (`retry`) or drop it
    /// (`discard`). Applied only from the verified Mac app: it must echo the
    /// connection's `operator_nonce` and pass the same answer-time peer re-check
    /// as a `DecisionAnswer`. `hold_id` names the hold the human saw; one that
    /// is no longer current changes nothing. It is absent for a session that is
    /// paused with nothing held (`paused_no_hold`). Refused for network peers.
    ClaudeLoginAction {
        action: ClaudeLoginActionKind,
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// The reader acted on a `Document` pane (a button, or a `nostromo-action:`
    /// link): `action_id` is the id the document carried. Applied only from the
    /// verified Mac app, which must echo the connection's `operator_nonce`
    /// (the same check as `ClaudeLoginAction`); anyone else is refused with no
    /// content and nothing changes. Answered with `ServerMsg::PaneActionResult`.
    /// Refused for network peers.
    PaneAction {
        tag: String,
        pane_id: String,
        action_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    /// Request a full ambient-activity snapshot (all streams) for one focus.
    /// The daemon replies with `ServerMsg::ActivitySnapshot`.
    ActivitySnapshotRequest {
        tag: String,
        /// The satellite to ask; absent is this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// A client's report of which pane ids one of its windows has actually
    /// materialised for a focus (W1 — render-state-visibility).
    ///
    /// This is the missing half of the daemon's pane-state picture: the
    /// daemon's `PaneRegistry` only ever knows the tree it was told to build
    /// (structure), never what any window actually painted. This message is
    /// how a client (the macOS app) reports that half back, so
    /// `nostromo.get_render_state` / `nostromo.get_view_state`'s
    /// `render_state` section can answer "did what I asked for actually
    /// render" without a human reading a screenshot.
    ///
    /// Sent once per window at the end of `DynamicFocusView.reconcile` —
    /// `pane_ids` is read straight from that view's `renderedTree` (never a
    /// separately recomputed value, so it can't drift from what the
    /// `panes`-category log already reports).
    RenderedShape {
        /// Focus tag this report is about.
        tag: String,
        /// Stable per-window identifier (macOS: the window's screen index,
        /// stable across a `FocusLayout` replay and a reconnect, but not
        /// persisted — a relaunch is free to renumber).
        window_id: String,
        /// Pane ids the reporting window's view hierarchy holds for `tag`.
        pane_ids: Vec<String>,
        /// The client's own wall-clock timestamp when this shape was
        /// reconciled — the basis for the `age_ms` a caller sees back, since
        /// the daemon has no other way to know how stale a report is.
        rendered_at: chrono::DateTime<chrono::Utc>,
    },

    /// A renderer's report that it drew `version` of the described interface in
    /// `pane_id` (A2UI PRD, Observe). `errors`: renderer errors for that version
    /// (0 = drawn cleanly). Fire-and-forget: never answered. Applied from the
    /// verified Mac app (labelled by `window_id`) and from any paired device
    /// (recorded under the daemon's own device id, never a client-chosen name);
    /// see `ipc::drawn_reports`.
    DescribedInterfaceDrawn {
        tag: String,
        pane_id: String,
        window_id: String,
        version: u64,
        errors: u32,
    },

    /// A paired iPhone's or iPad's numbers-only performance snapshot (client
    /// diagnostics C1). Fire-and-forget on the wire: the only reply is
    /// `ClientDiagnosticsResult` to this connection. Taken from
    /// `(PeerTrust::Paired, Some(device_id))` only, by `client_diag::dispatch`;
    /// every other peer is refused by `network_policy` / `satellite_allowed`, or
    /// told `not_allowed`. There is no `host` and no device field: the device id
    /// is the connection's, never the frame's. Decoding is lenient (unknown keys
    /// are discarded), then the snapshot is validated; see `ipc::client_diag`.
    ClientDiagnosticsReport {
        #[serde(default)]
        seq: u32,
        #[serde(default)]
        // Boxed: the snapshot (~430 bytes) would otherwise size every `ClientMsg`
        // (clippy::large_enum_variant). The wire JSON is the same.
        snapshot: Box<crate::ipc::client_diag::ClientDiagSnapshot>,
    },

    /// Read the stored client diagnostics (C3). Local peers only (the Mac app
    /// and the operator's CLI); answered with `ClientDiagnosticsResp`.
    ClientDiagnosticsGet {
        request_id: String,
        #[serde(default)]
        device: Option<String>,
        #[serde(default)]
        history: bool,
    },

    // ── Teri/Fred work views (refused over TCP) ──────────────────────────────
    /// Fetch the detail for one work item (`todo:`/`doc:`/`jira:`/`sentry:`) or
    /// Fred mail/event (`mail:`/`event:`). Answered with `ServerMsg::WorkDetail`.
    WorkDetailRequest {
        request_id: String,
        item_id: String,
    },
    /// One stand-up report day (`YYYY-MM-DD`), read fresh from disk. Answered
    /// with `ServerMsg::StandupDay`; `unknown_item` when no file exists for
    /// the date. Refused for network peers, and nothing is read for them.
    StandupDayRequest {
        request_id: String,
        date: String,
    },
    /// Manual refresh (⌘R). `source: None` refreshes every source.
    WorkRefresh {
        #[serde(default)]
        source: Option<crate::data::work::WorkSource>,
        #[serde(default)]
        fred: bool,
        /// With `fred`: only this source (the Mac's per-source Retry, or Fred
        /// being opened). Absent: every Fred source, as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fred_source: Option<crate::data::fred_needs_you::FredSourceKind>,
        /// With `fred_source`: why the read is asked for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fred_reason: Option<crate::data::fred_refresh::FredRefreshReason>,
    },
    /// Ask the daemon to (re)generate Teri's picks. `reason`: `"first_open"` | `"manual"`.
    PicksRefresh {
        reason: String,
    },
    /// Preview the "send to agent" defaults for an item. Answered with
    /// `ServerMsg::WorkSendPreview`.
    WorkSendPreviewRequest {
        request_id: String,
        item_id: String,
    },
    /// Send a work item to an agent focus or a Mother job. Answered with
    /// `ServerMsg::WorkSendResult`.
    WorkSend {
        request_id: String,
        item_id: String,
        /// `"focus"` or `"mother_job"`.
        destination: String,
        agent: String,
        #[serde(default)]
        working_directory: Option<String>,
        label: String,
        /// The user's own words from the sheet: sent to the agent as the
        /// user's directive, outside the untrusted-data fence. The work
        /// item's text is never part of this request: the daemon rebuilds it
        /// from the hub item by `item_id` at send time. An old client's
        /// `context` field is ignored.
        #[serde(default)]
        instruction: String,
        #[serde(default)]
        allow_duplicate: bool,
    },
    /// Send a confirmed prompt into Fred's own session (tag `fred`). Answered
    /// with `ServerMsg::WorkSendResult`.
    FredSeed {
        request_id: String,
        text: String,
    },
    /// Start the sign-in that grants permission to archive mail, or turn
    /// archive off. There is no dedicated reply: the outcome is the next
    /// `FredState` (`mailbox.archive`), and a refusal is `ServerMsg::Error`.
    FredArchiveConsent {
        action: crate::data::fred_write_consent::FredArchiveConsentAction,
        /// As on `slack_conversation_request`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    // ── Slack (the operator app's alone; see `docs/fred-slack.md`) ───────────
    /// Read a conversation (or a thread). Answered with `ServerMsg::SlackConversation`,
    /// or `SlackResult { ok: false }`.
    SlackConversationRequest {
        request_id: String,
        conversation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_ts: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        /// At most 50.
        limit: u32,
        /// The `operator_nonce` from this connection's `Welcome`; the verb is
        /// refused without it (and the answer-time peer re-check).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Mark a conversation (or thread) read up to `up_to_ts`. Only a person
    /// asks: answered with `SlackResult`.
    SlackMarkRead {
        request_id: String,
        conversation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_ts: Option<String>,
        up_to_ts: String,
        /// As on `slack_conversation_request`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    // ── Fred mail archive (the operator app's alone) ─────────────────────────
    /// Move one message to the Archive folder. Answered with
    /// `ServerMsg::FredArchiveResult`.
    FredArchive {
        request_id: String,
        /// A missing or malformed id still decodes, so the handler refuses and
        /// audits it.
        #[serde(default)]
        message_id: crate::ipc::fred_archive_verbs::FredArchiveMessageId,
        /// The client's clock when the person committed, in ms.
        committed_at_ms: i64,
        /// As on `slack_conversation_request`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Move an archived message back. Answered as `fred_archive` is.
    FredUndoArchive {
        request_id: String,
        /// As on `fred_archive`.
        #[serde(default)]
        message_id: crate::ipc::fred_archive_verbs::FredArchiveMessageId,
        /// The client's clock when the person asked, in ms.
        requested_at_ms: i64,
        /// As on `slack_conversation_request`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Sign in with a user token (and an optional app token). The tokens are
    /// secrets: `Debug` prints `<redacted>`, and they are never logged, echoed
    /// or retained.
    SlackSignIn {
        request_id: String,
        user_token: crate::data::slack::wire::SignInToken,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_token: Option<crate::data::slack::wire::SignInToken>,
        /// As on `slack_conversation_request`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// `auth.revoke`, delete the Keychain item, forget everything (and delete
    /// the local marks file: an explicit sign-out is the person asking for it
    /// all to go).
    SlackSignOut {
        request_id: String,
        /// As on `slack_conversation_request`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    // ── model switching ───────────────────────────────────────────────────────
    /// Ask for the model catalogue. Answered with `ServerMsg::ModelCatalog`.
    ModelCatalogRequest {},
    /// Re-probe the installed CLI for its models (refused over TCP). The
    /// result is broadcast as `ServerMsg::ModelCatalog`.
    ModelCatalogRefresh {},
    /// Read one focus's model. Answered with `ServerMsg::SessionModelState`.
    SessionModelGet {
        tag: String,
        /// The satellite to ask; absent is this daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// Switch a focus's model and/or effort (refused over TCP). `None` keeps
    /// the current value. Answered with `ServerMsg::ModelRequestResult`.
    SessionModelSet {
        tag: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<EffortChoice>,
        /// Also make this the default for new focuses of the focus's agent.
        #[serde(default)]
        set_as_agent_default: bool,
        request_id: String,
        /// Who is asking: `"script"` for the app-control client, otherwise
        /// the user. Honoured from Unix peers only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<String>,
    },
    /// Read the per-agent defaults. Answered with `ServerMsg::ModelDefaults`.
    ModelDefaultsRequest {},
    /// Set (or, with `clear`, remove) an agent's default model (refused over
    /// TCP). Answered with `ServerMsg::ModelRequestResult`.
    ModelDefaultSet {
        agent: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<EffortChoice>,
        #[serde(default)]
        clear: bool,
        request_id: String,
    },
    /// Stop a background task (refused over TCP). Answered with
    /// `ServerMsg::SessionTaskStopResult` to the asking client.
    SessionTaskStop {
        request_id: String,
        tag: String,
        task_id: String,
    },
    /// Read or change a session's MCP servers through its CLI (refused over
    /// TCP and for a non-operator-app peer). Answered with
    /// `ServerMsg::SessionMcpResult` to the asking client.
    SessionMcp {
        request_id: String,
        tag: String,
        action: McpAction,
        #[serde(default)]
        server: Option<String>,
        #[serde(default)]
        enabled: Option<bool>,
    },
    /// Read the slash commands a session's CLI reports (refused over TCP).
    /// Answered with `ServerMsg::SessionCommands` to the asking client; a tag
    /// with no running session gets the last list this daemon kept for it.
    SessionCommandsGet {
        request_id: String,
        tag: String,
    },
    /// Read a shell or monitor task's output (refused over TCP). `offset` is a
    /// raw byte offset into the output (`None`: the tail); `max_bytes` is
    /// clamped to `TASK_OUTPUT_MAX_BYTES`. Answered with
    /// `ServerMsg::SessionTaskOutputResult` to the asking client.
    SessionTaskOutput {
        request_id: String,
        tag: String,
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        max_bytes: u32,
    },

    // ── terminal panes (1a; every one refused over TCP) ───────────────────────
    /// Open a local login shell in a new terminal leaf of `tag`'s pane tree
    /// (default: below `repl`). Operator app only.
    TerminalOpenLocal {
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relative_to: Option<String>,
        /// `split_left` / `split_right` / `split_above` / `split_below`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Echoed back as `TerminalInfo.opened_by_request`.
        client_request_id: String,
    },
    /// Start receiving a terminal's bytes: a `TerminalReplay`, then
    /// `TerminalOutput`. Operator app only.
    TerminalAttach {
        terminal_id: String,
    },
    /// Stop receiving a terminal's bytes (this connection only).
    TerminalDetach {
        terminal_id: String,
    },
    /// Keystrokes for a terminal, base64. Operator app only.
    ///
    /// `auto_reply: true` marks bytes the terminal emulator sent by itself
    /// (a cursor-position or device-attributes reply, a focus report), not a
    /// person's typing or paste. They are written to the shell but never count
    /// as activity for the idle rule, so a remote program that provokes them
    /// cannot keep a production shell open. Additive: an older daemon ignores
    /// the field and counts such input as a keystroke, so the 2e idle rule
    /// needs a daemon that knows it.
    TerminalInput {
        terminal_id: String,
        bytes: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        auto_reply: bool,
        /// Where a person's input came from, when not the keyboard: only
        /// `stage_insert` (a staged command placed at the prompt by a click)
        /// is known, and it counts as activity for the idle rule. Anything
        /// else counts as a keystroke. Additive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
    },
    /// Operator app only.
    TerminalResize {
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    /// Kill the process and remove the leaf. Operator app only.
    TerminalClose {
        terminal_id: String,
    },
    /// A fresh shell in an `ended` local terminal's pane, with a new
    /// `terminal_id`. Operator app only.
    TerminalRestart {
        terminal_id: String,
    },
    /// Keep an idle remote shell open: resets its idle timer and clears a
    /// pending idle warning. Operator app only.
    TerminalKeepAlive {
        terminal_id: String,
    },
    /// Ask which remote (`ecs`) shells are open: labels, targets and ages
    /// only. Answered with a targeted `TerminalRemoteSummary`. Any local peer
    /// may ask (the controlled-restart guard does); it carries no output and
    /// changes nothing.
    TerminalRemoteSummaryRequest,
    /// The app refused a synthetic/agent attempt on a terminal (for example
    /// through app-control); the daemon audits it. Operator app only.
    TerminalRefusalReport {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
        op: String,
        channel: String,
    },

    // ── remote shells (2a; every one refused over TCP) ────────────────────────
    /// Ask for the remote-shell vocabulary (projects, environments, services,
    /// shell types). Answered with a targeted `RemoteShellTargets`. Any local
    /// peer may ask; it carries no profile, cluster or account.
    RemoteShellTargetsRequest,
    /// The user asks for a remote shell: the daemon runs the same confirm
    /// flow an agent's request does, with `requested_by: {kind: "user"}`.
    /// Operator app only.
    RemoteShellOpen {
        /// The focus the pane goes in.
        tag: String,
        project: String,
        environment: String,
        service: String,
        shell_type: String,
    },
    /// The user's answer to a `RemoteShellConfirmRequest`: `decision` is
    /// `connect`, `cancel` or `dismiss`. Operator app only.
    RemoteShellAnswer {
        request_id: String,
        decision: String,
        /// The follow box on the confirm sheet: on Connect, an agent's request
        /// has that agent follow the shell once it runs. Ignored for a shell the
        /// user opened themselves and for any decision but `connect`.
        #[serde(default)]
        invite_follow: bool,
    },

    // ── agent follow (3b; every one refused over TCP) ─────────────────────────
    /// Invite the focus `follower_tag` to follow a terminal: output produced
    /// from now on is delivered into its conversation. Moves the invitation
    /// if another focus follows. `include_screen` also delivers what is on
    /// the screen now. Operator app with `terminal_follow_ui` only.
    TerminalFollowInvite {
        terminal_id: String,
        follower_tag: String,
        #[serde(default)]
        include_screen: bool,
    },
    /// Invite the focus `follower_tag` to stage commands for a terminal
    /// without receiving its output or screen (staging only). A frame of its
    /// own, not a field of `terminal_follow_invite`: a daemon that ignored an
    /// unknown field would start a full follow. Operator app declaring
    /// `terminal_follow_ui` and `terminal_staging_only_ui` only.
    TerminalFollowInviteStagingOnly {
        terminal_id: String,
        follower_tag: String,
    },
    /// Stop following at once; output not yet delivered is discarded.
    /// Operator app only.
    TerminalFollowStop {
        terminal_id: String,
    },
    /// Resume a following that paused itself (too much output). Operator
    /// app only.
    TerminalFollowResume {
        terminal_id: String,
    },

    // ── send selection (3d; refused over TCP) ─────────────────────────────────
    /// Send the text the user selected in a terminal to the focus
    /// `target_tag`, once: the daemon redacts and caps it and writes it into
    /// that focus's conversation as a `kind="selection"` terminal-output
    /// element. It never starts following and works on any terminal.
    /// Operator app only.
    TerminalSendSelection {
        terminal_id: String,
        target_tag: String,
        text: String,
    },

    // ── command staging (S1a; every one refused over TCP) ─────────────────────
    /// The app placed a staged entry's text at the prompt itself (through its
    /// own `terminal_input`) and reports it. Carries no text: the daemon never
    /// writes to the terminal because of it. Operator app only.
    TerminalStagingInserted {
        terminal_id: String,
        entry_id: String,
        /// How many bytes the app inserted.
        bytes: u32,
        /// The user confirmed a warning before inserting (S2; false in S1).
        #[serde(default)]
        confirmed: bool,
    },
    /// The user removed a staged entry. Operator app only.
    TerminalStagingRemove {
        terminal_id: String,
        entry_id: String,
        /// Set when the removal is an archive (the app keeps the entry in its
        /// own footer): `manual` or `auto`. Absent for a plain removal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archive: Option<StagingArchive>,
    },
    /// The user cleared the staging list. Operator app only.
    TerminalStagingClear {
        terminal_id: String,
    },
    /// The user turned staging on or off for one terminal. Operator app only.
    TerminalStagingSetEnabled {
        terminal_id: String,
        enabled: bool,
    },
    /// The user turned staging on or off for every terminal, as this
    /// connection sees it. Operator app only.
    TerminalStagingSetGlobal {
        enabled: bool,
    },
    /// Something the user did in the staging UI that is only counted
    /// (`confirm_cancelled`, `just_changed`). Operator app only.
    TerminalStagingUiEvent {
        terminal_id: String,
        event: String,
    },
    // ── run one command without a terminal (operator app only; `Refused` over TCP) ──
    /// Run `script` as one login-shell invocation in focus `tag`'s working
    /// directory (`cwd`, absolute; `$HOME` when none). The session in the focus
    /// never learns of it. Operator app only; answered `RunCommandStarted` or
    /// `RunCommandRefused`.
    RunCommandStart {
        client_request_id: String,
        tag: String,
        /// The text to run for a `typed` source. May be left out for an `offer`
        /// source (an empty string then): the daemon never runs `script` for an
        /// offer, only the text it stored.
        #[serde(default)]
        script: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        gesture: RunGesture,
        /// `typed` (the default) runs `script`; `offer` runs the stored text of
        /// an offered command and ignores `script` and `cwd`.
        #[serde(default, skip_serializing_if = "RunStartSource::is_plain_typed")]
        source: RunStartSource,
    },
    /// The person turned command offers on or off, as this connection sees it
    /// (every offer reports `disabled` while every connection has them off).
    /// Operator app only.
    CommandOffersSetEnabled {
        enabled: bool,
    },
    /// Stop a run (interrupt, then kill). Operator app only.
    RunCommandStop {
        run_id: String,
    },
    /// The app refused a run gesture its person-only gate rejected (`op`:
    /// `run`, `menu` or `stop`; `channel` as for `TerminalRefusalReport`). The
    /// daemon audits it. Operator app only.
    RunCommandRefusalReport {
        op: String,
        channel: String,
    },
    /// Change a Mother job notice switch: a focus's mode (`scope: focus`, with
    /// `tag` and `mode`) or the global one (`scope: global`, with `enabled`).
    /// Operator app only; refused for any other local peer and for a network
    /// peer. The new state is broadcast as `MotherNoticeState`.
    MotherNoticeSettingsSet {
        scope: crate::mother::notices::NoticeScope,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<crate::mother::origin::NotifyLevel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
    },
    /// Ask for the keep-awake state. Answered with `ServerMsg::KeepAwakeState`.
    /// Operator app only.
    KeepAwakeGet {},
    /// Turn "keep this Mac awake for paired devices" on or off. The daemon
    /// writes `[keep_awake] enabled` to `config.toml`, then applies it. Operator
    /// app only; refused for any other local peer and for a network peer.
    KeepAwakeSet {
        enabled: bool,
    },
    // ── conversation history (operator app only; refused for every other peer) ──
    /// List the history. Answered with `ServerMsg::ConversationHistory`.
    ConversationHistoryGet {
        request_id: String,
    },
    /// Resume conversation `id` as focus `new_tag`. Answered with
    /// `ServerMsg::ConversationResumeResult`.
    ConversationResume {
        request_id: String,
        id: String,
        new_tag: String,
        /// Resume in this folder instead of the original: the conversation's
        /// main checkout, when its worktree is gone. Absent: the original.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<String>,
        /// Resume in this new, empty no-codebase folder (a direct child of the
        /// spaces root) when the original folder is gone. Absent: not asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        no_codebase_folder: Option<String>,
        /// The user chose "Resume anyway" for a conversation that may be open
        /// in another Claude window.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        confirm_active_elsewhere: bool,
        /// The agent to continue a terminal conversation with, when its
        /// recorded agent is not one Nostromo has. Ignored for any other.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// Give conversation `id` a title of the user's own (`None` clears it).
    ConversationHistoryRename {
        request_id: String,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// The resume the app asked for was cancelled before its focus existed:
    /// give the reserved `tag` back. Ignored once a focus or session holds it.
    ConversationResumeRelease {
        tag: String,
    },
    /// Hide an entry (undoable until `ConversationHistoryPurgeRemoved`).
    ConversationHistoryRemove {
        request_id: String,
        id: String,
    },
    /// Undo a removal.
    ConversationHistoryRestore {
        request_id: String,
        id: String,
    },
    /// The sheet closed: delete soft-removed entries now.
    ConversationHistoryPurgeRemoved {
        request_id: String,
    },
    /// Turn stored first prompts on or off (off purges the stored ones at once).
    ConversationHistorySettingsSet {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        first_prompts_enabled: Option<bool>,
        /// List conversations started outside Nostromo (in a terminal). Off by
        /// default; turning it off deletes the index file at once.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_outside: Option<bool>,
    },
    /// Who is looking at the author's PR list: `visible`, `hidden` or `idle`
    /// (an unknown value counts as `hidden`). Honoured only from the verified
    /// operator app; refused for a network peer. The daemon's demand is the
    /// highest level over its live operator connections; with none it is idle
    /// and the feature makes no request.
    AuthoredPrsDemand {
        level: String,
    },
    /// Ask for a full reconcile now. Same gate. Refused (shown as
    /// `refresh_blocked` in the snapshot) while one runs or while paused.
    AuthoredPrsRefresh {},
    /// A paired iPhone or iPad is (or is no longer) looking at the Macs' open
    /// PRs. A lease: repeated every 60 s, lapsed after 90. `refresh` asks for a
    /// check now, within the daemon's bounds. It changes only how often the
    /// daemon asks GitHub; nothing it does can act on a PR. The primary also
    /// sends it to its personal satellites (`UplinkFrame::Request`).
    ChangesWatch {
        visible: bool,
        #[serde(default)]
        refresh: bool,
    },
    /// Compose the message "Tell <focus>" would send for this PR, from facts
    /// only. Answered with `ServerMsg::AuthoredPrPreview`. Verified app only.
    AuthoredPrPreviewRequest {
        request_id: String,
        repo: String,
        number: u64,
        target: crate::data::authored_prs::wire::PreviewTarget,
    },
    /// Send the previewed message to the open focus `tag` as the operator's own
    /// message. The daemon recomposes from current facts and sends only when
    /// `digest` still matches. Answered with `ServerMsg::AuthoredPrNotifyResult`.
    /// Verified app only.
    AuthoredPrNotify {
        request_id: String,
        repo: String,
        number: u64,
        tag: String,
        digest: String,
    },
    /// Start a new focus in `folder` running `agent`, deliver the previewed
    /// message as its first message, and link the PR to it. One focus per
    /// `request_id`. Answered with `ServerMsg::AuthoredPrStartSessionResult`.
    /// Verified app only.
    AuthoredPrStartSession {
        request_id: String,
        repo: String,
        number: u64,
        folder: String,
        agent: String,
        digest: String,
    },
    /// Link the PR to the focus `tag` (a picker choice), or unlink it (`tag`
    /// absent). Answered with `ServerMsg::AuthoredPrLinkResult`. Verified app only.
    AuthoredPrLink {
        request_id: String,
        repo: String,
        number: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
    },
    /// Mark the PR's current comments and unresolved threads as handled: they
    /// stop holding it in Needs you until something new arrives. `seen_*` are
    /// the counts the app showed; when the row differs now the answer is
    /// `changed` and nothing is written. Answered with
    /// `ServerMsg::AuthoredPrMarkHandledResult`. Verified app only.
    AuthoredPrMarkHandled {
        request_id: String,
        repo: String,
        number: u64,
        seen_new_comments: u32,
        seen_unresolved_threads: u32,
    },
    /// Squash-merge the PR now, through GitHub, when a human approved, GitHub
    /// says it is clean and Perri approved its current head. `expected_head_sha_short`
    /// is the head the app showed (first 8 hex digits). Answered with
    /// `ServerMsg::AuthoredPrMergeResult`, a code only. Verified app only; the
    /// Mac sends it after a human gesture and the daemon enforces every rule
    /// itself.
    AuthoredPrMerge {
        request_id: String,
        repo: String,
        number: u64,
        expected_head_sha_short: String,
        /// How the app told the person the PR goes in: `direct` or `queue`.
        /// Absent means `direct` (an app that does not know merge queues).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_via: Option<crate::data::authored_prs::snapshot::MergeVia>,
    },
    /// Defer, ignore, hold or unhide a PR in the Perri queue (a manual state;
    /// see `docs/perri-queue.md`). Answered with
    /// `ServerMsg::PerriQueueActResult`. Verified app only: recorded as set by
    /// the operator on this Mac. Nothing is written to GitHub. An argument the
    /// verb does not take is refused (`invalid_args`).
    PerriQueueAct {
        request_id: String,
        op: PerriQueueVerb,
        repo: String,
        number: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferred_to: Option<String>,
        /// RFC 3339, or `YYYY-MM-DD` (midnight in the daemon's zone).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<String>,
        /// Defer only; default true.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resurface_on_new_head: Option<bool>,
        /// Ignore only; default true.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_head_changes: Option<bool>,
    },
    /// A PR's manual-state history, newest first, at most 50. Answered with
    /// `ServerMsg::PerriQueueHistoryResp`. Verified app only.
    PerriQueueHistory {
        request_id: String,
        repo: String,
        number: u64,
    },
    /// A personal satellite's manual-state write, forwarded to the primary
    /// that keeps the states (`docs/perri-queue.md`, "Several Macs"). Answered
    /// with `ServerMsg::PerriHiddenWriteResult`. Satellite uplink only; the
    /// primary re-validates every argument, and records `actor` with `via`
    /// set to the satellite's own name. A work satellite is refused
    /// (`not_on_this_mac`).
    PerriHiddenWrite {
        request_id: String,
        op: PerriQueueVerb,
        repo: String,
        number: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferred_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resurface_on_new_head: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_head_changes: Option<bool>,
        actor: crate::data::perri_curation::SetBy,
    },
    /// A personal satellite's read of a PR's manual-state history from the
    /// primary. Answered with `ServerMsg::PerriHiddenHistoryResp`.
    PerriHiddenHistory {
        request_id: String,
        repo: String,
        number: u64,
    },

    // ── device pairing (device side) ──────────────────────────────────────────
    /// A device asks whether a code is live (and, with `proof`, whether this
    /// server already knows it: D6). Accepted only on a token-less pairing
    /// socket. Never uses the code up. `proof` is never logged.
    PairCheck {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<String>,
    },
    /// A device redeems a code for a token. `replace` asks the server to
    /// replace the record the earlier proof matched (D6).
    Pair {
        code: String,
        name: String,
        kind: crate::ipc::devices::DeviceKind,
        #[serde(default)]
        replace: bool,
    },
    /// An authenticated device removes its own pairing.
    DeviceUnpairSelf,
    /// A paired device or a satellite asks for a new token for itself (two
    /// phases: the old one keeps working until the new one is first used over
    /// TLS). Only on a TLS connection, and only with a fresh pairing `code`
    /// from a secured issuer; a device holding an Act grant also signs
    /// `act::proof::rotate_bytes` with its Act key (`proof`, base64url DER).
    /// The code is never logged, echoed or kept after the check.
    DeviceRotateToken {
        request_id: String,
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<String>,
    },
    /// Step 2 of the Act grant: the device proves it holds a key. `public_key`
    /// is the X9.63 point and `signature` the DER ECDSA over the grant bytes
    /// (see `ipc::act::proof`), both base64url. Handled for a `Paired` peer
    /// only, and only for the connection's own device.
    DeviceActConfirm {
        grant_id: String,
        public_key: String,
        signature: String,
    },

    // ── device administration (local clients only) ────────────────────────────
    /// Start a pairing; the reply is `DevicePairing`, the end is
    /// `DevicePairOutcome`. `satellite` names the host for an enrolment code.
    DevicePairStart {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        satellite: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        admin: Option<crate::ipc::devices::SatelliteAdmin>,
        /// What an enrolled satellite may publish; only with `satellite`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        egress: Option<crate::ipc::devices::Egress>,
        /// Set by a satellite's uplink: the local connection that asked, so
        /// the primary can keep one local client from cancelling another's
        /// pairing. Absent from every other peer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
    },
    DevicePairCancel {
        request_id: String,
        pairing_id: String,
        /// Set by a satellite's uplink: the local connection that asked, so
        /// the primary can keep one local client from cancelling another's
        /// pairing. Absent from every other peer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
    },
    DeviceList {
        request_id: String,
    },
    /// Revoke by id, or by the exact name of an active device.
    DeviceRevoke {
        request_id: String,
        device: String,
    },
    /// Rename an active device, by id or name. The primary's local admin
    /// clients only.
    DeviceRename {
        request_id: String,
        device: String,
        name: String,
    },
    /// Change a satellite's device-admin level.
    DeviceSetAdmin {
        request_id: String,
        host: String,
        admin: crate::ipc::devices::SatelliteAdmin,
    },
    /// Step 1 of the Act grant (`act`: raise, nothing changes until the device
    /// confirms) or the withdrawal of Act (`watch`: immediate).
    DeviceSetTier {
        request_id: String,
        device: String,
        tier: crate::ipc::act::ActTierChange,
    },
    /// The open Apple TV pairing requests (name and time left, never the
    /// code). Local admin clients on the primary only.
    DeviceTvRequests {
        request_id: String,
    },
    /// Approve the Apple TV request whose screen shows `code`. Local admin
    /// clients on the primary only; never relayed by a satellite.
    DeviceTvApprove {
        request_id: String,
        code: String,
    },
    /// Deny the Apple TV request whose screen shows `code` (same rules).
    DeviceTvDeny {
        request_id: String,
        code: String,
    },
    /// Set the level an Apple TV shows a host (no `tag`) or one focus (`tag`);
    /// `level` absent restores the default (host) or clears the override
    /// (focus). Local admin clients on the primary only; a TV never sends it.
    /// Answered with `DeviceTvProfileResp`.
    DeviceTvSetLevel {
        request_id: String,
        device: String,
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        level: Option<crate::ipc::devices::Level>,
    },
    /// An Apple TV's disclosure profile. Same rules; answered with
    /// `DeviceTvProfileResp`.
    DeviceTvProfile {
        request_id: String,
        device: String,
    },
    /// Step 3: this satellite's human accepts (or withdraws acceptance of) a
    /// device, pinning the key with `key_id`. Answered by the satellite's own
    /// daemon, for the verified operator app only; never relayed.
    DeviceActAccept {
        request_id: String,
        device_id: String,
        key_id: String,
        accept: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// The satellite's roster and acceptances (operator app only).
    DeviceActAcceptancesGet {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// A satellite's own verb up its uplink: the devices it has accepted.
    DeviceAcceptancesReport {
        accepted: Vec<crate::ipc::act::AcceptedDevice>,
    },
    /// An Act device sends `text` to focus `tag` on `host` (kind `send`, body
    /// = the text's bytes). Handled by the act pre-dispatch hook for a
    /// `Paired` peer only; checked on the primary, then by the satellite.
    DeviceActSend {
        host: String,
        tag: String,
        text: String,
        /// Pictures with the message (at most 3; `docs/device-act.md`). Absent
        /// for a text-only send, which is then byte-identical to one from a
        /// phone that has no pictures. The signed kind is `send_images` when
        /// there are any.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<crate::ipc::act::images::DeviceActImage>,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act device stops the running turn of focus `tag` on `host` (kind
    /// `stop`, body = `turn_id` or nothing: a Stop that names a turn cannot
    /// stop a later one).
    DeviceActStop {
        host: String,
        tag: String,
        #[serde(default)]
        turn_id: Option<String>,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act device answers a session's own multiple-choice question on
    /// `host` (kind `answer`, body = `"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`).
    /// Never a decision kind: a held tool-permission request is refused. Handled
    /// by the act pre-dispatch hook for a `Paired` peer only.
    DeviceActAnswer {
        host: String,
        tag: String,
        /// The held request's tool-use id, when the question is one the
        /// session asked through `AskUserQuestion`.
        #[serde(default)]
        tool_use_id: Option<String>,
        turn_id: String,
        block_index: u32,
        option_index: u32,
        option_label: String,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act device's Allow once / Deny of a held tool-permission prompt on
    /// `host` (kind `approve`; body = `"{card_id}\n{card_digest}\n{answer}\n{nonce}"`).
    /// Signed over the request, the digest of the exact text shown, the answer
    /// and a nonce. Handled by the act pre-dispatch hook for a `Paired` peer
    /// only; checked on the primary, then again by the satellite.
    DeviceActApprove {
        host: String,
        tag: String,
        /// base64url(SHA-256(request id)), 43 characters.
        card_id: String,
        /// The card's digest (43 characters), as the device computed it.
        card_digest: String,
        /// The card's nonce (22 characters).
        nonce: String,
        answer: DeviceApproveAnswer,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act device's answer to an open decision on `host` (kind `decide`;
    /// body = `"{request_id}\n{card_digest}\n{answer}"`, where the answer is
    /// `choice:{choice_id}` or `dismiss`). Handled by the act pre-dispatch hook
    /// for a `Paired` peer only; checked on the primary, then again by the
    /// satellite (`docs/device-decisions.md`).
    DeviceActDecide {
        host: String,
        tag: String,
        /// The decision's request id (a UUID).
        request_id: String,
        /// The card digest (43 characters), as the device computed it.
        card_digest: String,
        answer: DeviceDecisionAnswer,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act device's defer, ignore, hold or unhide of a PR in the Perri
    /// queue (kind `perri_queue`, `tag` `"perri"`). The signed body is
    /// `"{op}\n{repo}\n{number}\n{until or -}\n{flags}\n{b64url sha256(reason)}\n
    /// {b64url sha256(deferred_to)}"` (`docs/device-approvals.md`). Handled by
    /// the act pre-dispatch hook for a `Paired` peer only, and run by the
    /// primary itself: `host` must name the primary, any other host is
    /// `host_unreachable`. Nothing is written to GitHub.
    DeviceActPerriQueue {
        host: String,
        op: PerriQueueVerb,
        repo: String,
        number: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferred_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<String>,
        /// Defer only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resurface_on_new_head: Option<bool>,
        /// Ignore only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_head_changes: Option<bool>,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act device starts Perri's standard review of her queue on a personal
    /// satellite (kind `perri_start`, tag `"perri"`, body `"perri_start"`;
    /// `docs/perri-from-devices.md`). It names nothing else: no PR, agent or
    /// prompt. Answered `device_act_result` (`run_started` / `run_in_progress`
    /// with the run id, or `refused`).
    DeviceActPerriStart {
        host: String,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act device answers one of Perri's open decisions on a personal
    /// satellite (kind `perri_decide`, tag `"perri"`, body
    /// `"{decision_id}\n{card_digest}\n{review_digest}\n{answer}\n{nonce}"`).
    /// `answer` is `approve`, `request_changes` or `leave`; anything else
    /// decodes `unknown` and is `malformed`. The posting outcome arrives as the
    /// card's state in `perri_device_state`, never in the result.
    DeviceActPerriDecide {
        host: String,
        decision_id: String,
        card_digest: String,
        review_digest: String,
        nonce: String,
        answer: crate::data::perri_decisions::Answer,
        proof: crate::ipc::act::ActProof,
    },
    /// An Act iPhone or iPad turns Perri's auto mode on again, or keeps it on,
    /// on a **personal** satellite (kind `perri_auto`, tag `"perri"`, body
    /// `"{op}\n{scope_digest}"`, 60 s; `docs/perri-auto-mode.md`). The digest is
    /// of the rules the device showed. A work satellite never runs it. Answered
    /// `device_act_result` (`answered` with choice `on` / `reconfirmed`, or
    /// `refused`).
    DeviceActPerriAuto {
        host: String,
        op: crate::perri_auto::AutoOp,
        scope_digest: String,
        proof: crate::ipc::act::ActProof,
        /// Fields this verb does not have. Any makes it `malformed`; none is
        /// ever forwarded.
        #[serde(flatten, skip_serializing)]
        extra: std::collections::BTreeMap<String, serde_json::Value>,
    },
    /// A paired iPhone or iPad, View or Act, turns Perri's auto mode **off** on
    /// a personal or a work satellite. The one unsigned device verb that
    /// changes a satellite: it can only turn auto mode off, so a stranger with
    /// a paired device's token can stop posting and nothing else. No proof, no
    /// acceptance, idempotent. Answered `device_act_result` for `action_id`
    /// (`answered` with choice `off`, or `refused`).
    DevicePerriAutoOff {
        host: String,
        action_id: String,
        /// Filled in by the primary from its own device list as it forwards
        /// (a device's own word is overwritten): a satellite knows no View
        /// device by name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_name: Option<String>,
    },
    /// Ask for auto mode's state on this Mac (any local peer). Answered
    /// `PerriAutoState`; an operator-app connection then follows it.
    PerriAutoGet {
        request_id: String,
    },
    /// Turn auto mode on (`enabled`), keep it on (`enabled` and `reconfirm`) or
    /// off (`enabled: false`, whatever `reconfirm` says). On and keep-on are for
    /// the operator app only, with the connection's nonce and the digest of the
    /// rules it showed; off is for any local peer. Answered `PerriAutoState`.
    PerriAutoSet {
        request_id: String,
        enabled: bool,
        #[serde(default)]
        reconfirm: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope_digest: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Ask for the newest `limit` (at most 200) rows of auto mode's audit at or
    /// after `since_ms` (any local peer). Answered `PerriAutoLogRows`.
    PerriAutoLog {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_ms: Option<i64>,
        limit: u16,
    },
    /// An accepted Act device asks to read one open decision's full drafted
    /// review on a personal satellite. Answered `perri_review_text` to that
    /// connection only; never broadcast, never retained.
    PerriReviewRead {
        host: String,
        decision_id: String,
    },
    /// An Act phone asks for a code to pair its Apple Watch (kind `pair_watch`;
    /// body = `nonce`, 16 or more random bytes, base64url). Signed with the
    /// phone's Act key. Handled by the act pre-dispatch hook for a `Paired`
    /// peer that holds Act only; answered `DeviceWatchPairing` to that
    /// connection, or `DeviceActResult` with a refusal.
    DeviceActPairWatch {
        nonce: String,
        proof: crate::ipc::act::ActProof,
    },
    /// The Mac's "Approvals from devices" switch (operator app only, with the
    /// connection's nonce). Answered `DeviceApprovalsState`.
    DeviceApprovalsSet {
        request_id: String,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Ask for the switch's state (operator app only). Answered `DeviceApprovalsState`.
    DeviceApprovalsGet {
        request_id: String,
    },
    /// The Mac's "Decisions from devices" switch (operator app only, with the
    /// connection's nonce). Answered `DeviceDecisionsState`.
    DeviceDecisionsSet {
        request_id: String,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Ask for the decisions switch's state (operator app only). Answered `DeviceDecisionsState`.
    DeviceDecisionsGet {
        request_id: String,
    },
    /// The Mac's "Perri from devices" switch (operator app only, with the
    /// connection's nonce). Answered `DevicePerriState`.
    DevicePerriSet {
        request_id: String,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Ask for the Perri switch's state (operator app only). Answered `DevicePerriState`.
    DevicePerriGet {
        request_id: String,
    },
    /// The Mac's "New sessions from devices" switch (operator app only, with
    /// the connection's nonce). Answered `DeviceSessionsState`.
    DeviceSessionsSet {
        request_id: String,
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Ask for that switch's state (operator app only). Answered `DeviceSessionsState`.
    DeviceSessionsGet {
        request_id: String,
    },
    /// An accepted Act iPhone or iPad asks what a new session on a personal
    /// satellite can be started with. Answered `new_session_options` to that
    /// connection only; never broadcast, never retained.
    NewSessionOptionsGet {
        host: String,
        request_id: String,
    },
    /// Start a session on a personal satellite (`docs/new-session-from-devices.md`).
    /// Signed with kind `session_create` and tag `new_session`; the body covers
    /// every field below but `host`, which the signature already names.
    DeviceActSessionCreate {
        host: String,
        agent: String,
        /// `None`: a session with no codebase.
        #[serde(default)]
        project: Option<String>,
        /// `None`: untouched (the Mac's defaults apply).
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        label: Option<String>,
        proof: crate::ipc::act::ActProof,
        /// Anything else in the frame: the signature does not cover it, so the
        /// frame is `malformed`.
        #[serde(flatten, skip_serializing)]
        extra: std::collections::BTreeMap<String, serde_json::Value>,
    },
    /// Ask for Perri's review decisions (operator app only; `docs/perri-decisions.md`).
    /// Answered `PerriDecisions`; the connection then follows the list.
    PerriDecisionsGet {
        request_id: String,
    },
    /// Answer one of Perri's review decisions (operator app only, with the
    /// connection's nonce). Answered `PerriDecisionAnswerResult`; the posting
    /// outcome arrives as the decision's new state in `PerriDecisions`.
    PerriDecisionAnswer {
        request_id: String,
        decision_id: String,
        answer: crate::data::perri_decisions::Answer,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Start Perri's standard review of her queue on this Mac (operator app
    /// only, with the connection's nonce: it spends money). Answered
    /// `PerriRunStartResult`; the run's state follows as `PerriRunState`.
    PerriRunStart {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// Stop the current run (operator app only; a tightening, no nonce).
    /// Answered `PerriRunState`.
    PerriRunStop {
        request_id: String,
    },
    /// Ask for the current (or last) run. Answered `PerriRunState`; an
    /// operator-app connection then follows it.
    PerriRunGet {
        request_id: String,
    },
    /// The Mac switches device messages on or off for focus `tag` (operator
    /// app only, with the connection's nonce). Answered `FocusDeviceGates`.
    FocusDeviceSendSet {
        request_id: String,
        tag: String,
        open: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// The Mac app asks for the sharing state (operator app only, with the
    /// connection's nonce). Answered with a targeted `device_sharing_state`.
    DeviceSharingGet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// The Mac app changes the machine-level sharing setting (operator app only,
    /// with the nonce). Turning either key on needs a `gesture`.
    DeviceSharingSet {
        request_id: String,
        share_sessions_with_devices: bool,
        also_share_remote_shell_sessions: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gesture: Option<crate::ipc::device_sharing::SharingGesture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// The Mac app shares or keeps one session (operator app only, with the
    /// nonce). Share needs a `gesture`; Keep does not.
    SessionSharingSet {
        request_id: String,
        tag: String,
        action: crate::ipc::device_sharing::SharingAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gesture: Option<crate::ipc::device_sharing::SharingGesture>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },
    /// An Act device asks where its own actions stand on `host` (at most 20
    /// ids). Not signed and not an action; answered one `DeviceActResult` per id.
    DeviceActStatus {
        host: String,
        action_ids: Vec<String>,
    },
    /// This satellite's Device activity log, newest last (operator app only,
    /// with the connection's nonce). `since_ms` and `limit` narrow it.
    DeviceActivityQuery {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        since_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
    },

    // ── push notifications (W13) ──────────────────────────────────────────────
    // The first four are a paired phone's, scoped to its own device record and
    // handled before `handle_client_msg` (see `push::PushEngine::dispatch`);
    // `network_policy` refuses them for every network peer, like the admin verbs.
    /// A phone's Apple push token. `capabilities` is what this build can do;
    /// absent means every flag is `false`.
    RegisterPush {
        apns_token: String,
        environment: crate::push::wire::PushEnvironment,
        tz: String,
        #[serde(default)]
        capabilities: crate::push::wire::PushCapabilities,
    },
    /// Replace this device's notification settings.
    SetPushPrefs {
        prefs: crate::push::wire::PushPrefs,
    },
    /// This device's notifications of the last 7 days (reply: `PushSentLog`).
    PushSentLog,
    /// What waits on the operator now (reply: `PushWaiting`).
    PushWaiting,
    /// The first line of one waiting item's question, PR title or decision
    /// prompt, for the phone's notification extension (W16; reply:
    /// `PushDetail`). A paired phone's, scoped to its own connection; `text` is
    /// absent for anything but a personal, non-PHI, non-work-owner item.
    PushDetail {
        item_ref: String,
    },
    /// Whether the operator is at this Mac, from the verified app only
    /// (W15's reporter sends it when the daemon advertises `presence`). No reply.
    OperatorPresence {
        state: crate::push::wire::Presence,
    },
    /// The direct sender's state for `nostromo push status` (reply:
    /// `PushAdmin`). A shell on the primary's (the operator app or another
    /// local peer); refused for every network, paired and satellite peer.
    PushAdminStatus {
        request_id: String,
    },
    /// Send one fixed test notification to `device` (reply:
    /// `PushAdminTestResult`). Same trust as `PushAdminStatus`.
    PushAdminTest {
        request_id: String,
        device: String,
    },

    // ── environment access (G2; never from a network peer) ───────────────────
    /// The person's answer to an `EnvTunnelConfirmRequest`. Operator app only;
    /// from anyone else it is ignored.
    EnvTunnelConfirmAnswer {
        request_id: String,
        approve: bool,
    },
    /// Open the policy tunnel `tunnel_id` (`nostromo tunnel open`). A local
    /// peer; the daemon checks the asker's ancestry for a pinned launcher.
    /// Replies `EnvTunnelOpened` or `EnvTunnelRefused`.
    EnvTunnelOpen {
        tunnel_id: String,
    },
    /// Close an open tunnel. Replies `EnvTunnelList` or `EnvTunnelRefused`.
    EnvTunnelClose {
        tunnel_id: String,
    },
    /// The tunnels open now. Replies `EnvTunnelList`.
    EnvTunnelList,
    /// Read and validate the policy file now, without loading it. Operator
    /// app only. Replies `EnvPolicyPreview`.
    EnvPolicyReloadPreview,
    /// Load the policy shown in the preview `preview_id`: the same connection,
    /// within 120 s, and the file unchanged since. Operator app only. Replies
    /// `EnvPolicyState`.
    EnvPolicyReloadConfirm {
        preview_id: String,
    },

    /// A paired iPhone or iPad asks to see an offered picture (agent visuals).
    /// `host`: the satellite that hosts the session (absent: a session on the
    /// paired Mac itself, answered `not_on_this_mac`). `show_id` is minted per
    /// tap and single use. Answered, on this connection only, by exactly one
    /// `VisualData` or `VisualUnavailable` (or nothing after 15 s).
    VisualShow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        tag: String,
        visual_id: String,
        show_id: String,
    },
}

// ── background tasks ──────────────────────────────────────────────────────────

/// What a background task is, for the activity panel. Resolved by the daemon
/// from the CLI's `task_type` and the tool that started the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// A background `Bash` command.
    Shell,
    /// The Monitor tool, or an MCP/web-socket monitor.
    Monitor,
    Agent,
    Workflow,
    /// Anything else; `TaskMeta::task_type` keeps the CLI's raw label.
    Other,
}

impl TaskKind {
    /// The word for this kind of task in a sentence.
    pub fn label(self) -> &'static str {
        match self {
            TaskKind::Shell => "shell task",
            TaskKind::Monitor => "monitor",
            TaskKind::Agent => "agent task",
            TaskKind::Workflow => "workflow task",
            TaskKind::Other => "background task",
        }
    }

    /// Shell and Monitor tasks write an output stream the daemon can preview.
    pub fn has_output(self) -> bool {
        matches!(self, TaskKind::Shell | TaskKind::Monitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    Paused,
    Completed,
    Failed,
    Stopped,
}

impl TaskStatus {
    /// `true` once the task can no longer change state.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Stopped
        )
    }
}

/// Why a task ended as `stopped`, when the CLI did not say so itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskEndReason {
    /// A Nostromo stop for this task was accepted, then the task ended stopped.
    UserStop,
    /// The CLI's notification said `worker_restart`.
    Restart,
    /// The CLI process ended while the task ran.
    SessionEnded,
    /// The task left the CLI's live background set and never reported an end.
    Vanished,
}

/// What a `ClientMsg::SessionMcp` asks for. An action this daemon does not know
/// decodes as `Unknown` and is answered `invalid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAction {
    Status,
    Reconnect,
    Toggle,
    #[serde(other)]
    Unknown,
}

/// How an MCP request ended (`ServerMsg::SessionMcpResult`). A newer daemon's
/// outcome decodes as `Unknown` on an older client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpOutcome {
    Ok,
    /// The CLI (or the daemon, for a non-app or network peer) said no.
    Refused,
    /// The CLI did not answer in time.
    Timeout,
    /// The CLI predates MCP control.
    Unsupported,
    /// The session is not running: nothing was sent.
    NotRunning,
    /// Too soon after the last request; `message` says how long to wait.
    RateLimited,
    /// The request itself was malformed or not allowed (nothing was sent).
    Invalid,
    #[serde(other)]
    Unknown,
}

/// One MCP server as the panel shows it: name, state and counts only. Built by
/// `McpServerView::from_cli`, which never reads the server's `config`
/// (commands, args, env, headers, URLs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerView {
    pub name: String,
    /// The CLI's status word, kept raw so a new state still shows.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// For the `nostromo` server only: whether the daemon's own bridge is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nostromo_bridge: Option<bool>,
}

/// How a stop request ended (`ServerMsg::SessionTaskStopResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStopOutcome {
    /// The CLI took the stop. The task's status changes only when the CLI
    /// reports the task ended.
    Accepted,
    /// The CLI (or the daemon, over the network) said no; `message` says why.
    Refused,
    /// The CLI did not answer in time.
    Timeout,
    /// The CLI predates stopping tasks.
    Unsupported,
    /// The task is unknown or already ended: nothing was sent.
    NotRunning,
}

/// How an output read ended (`ServerMsg::SessionTaskOutputResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutputOutcome {
    Ok,
    /// The task has no readable output (no file, and the CLI has none either).
    Unavailable,
    Refused,
    /// The task is not one this session holds.
    Error,
}

/// Where a read's text came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutputSource {
    /// The task's output file: ranged, up to the whole output.
    File,
    /// The CLI's own `get_task_output`: at most the last 8 KiB.
    CliTail,
}

/// The largest read one `SessionTaskOutput` may ask for. A request for more
/// is clamped (the text's JSON form then stays far under `MAX_FRAME_LEN`).
pub const TASK_OUTPUT_MAX_BYTES: u32 = 1024 * 1024;

/// Metadata of one background task (`ServerMsg::SessionTasks`).
///
/// **A closed struct on purpose.** It travels in a frame a network peer may
/// receive for a non-sensitive focus, so it carries no output, preview,
/// summary, prompt or file path: that text lives in `SessionTaskDetail`, which
/// is `LocalOnly`. A new field must be classified in `peer.rs` (its key-set
/// test fails until the allow-list there is updated on purpose).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskMeta {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The CLI's raw `task_type` (`local_bash`, `local_agent`, …), `""` if none.
    pub task_type: String,
    pub kind: TaskKind,
    /// The tool that started the task (`Bash`, `Monitor`, `Agent`, …), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_backgrounded: Option<bool>,
    /// Not activity: an ambient watcher or a `skip_transcript` task.
    pub housekeeping: bool,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<TaskEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    /// The daemon can show this task's output (shell and monitor tasks).
    pub has_output: bool,
}

/// One full snapshot of a session's background tasks (REPLACE semantics): the
/// payload of `ServerMsg::SessionTasks`, minus the tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasksSnapshot {
    /// The Claude session id the tasks belong to.
    pub session_id: Option<String>,
    /// Random id of this daemon process: tasks never survive a daemon restart.
    pub daemon_epoch: String,
    /// `None` until known.
    pub stop_supported: Option<bool>,
    pub tasks: Vec<TaskMeta>,
}

impl TasksSnapshot {
    /// Is a task still running that will start another turn when it finishes
    /// (not the CLI's own housekeeping)?
    pub fn work_running(&self) -> bool {
        self.tasks
            .iter()
            .any(|t| !t.housekeeping && !t.status.is_terminal())
    }
}

/// Output- or conversation-derived text of one task: the payload of
/// `ServerMsg::SessionTaskDetail`, minus the tag. `LocalOnly`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskDetailMsg {
    pub task_id: String,
    pub preview: Option<String>,
    pub progress_summary: Option<String>,
    pub completion_summary: Option<String>,
    pub prompt: Option<String>,
}

// ── terminal wire types ───────────────────────────────────────────────────────

/// Where a terminal's process runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalKind {
    Local,
    Ecs,
}

/// A terminal's lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStatus {
    Connecting,
    Running,
    Ended,
}

/// The remote shell a terminal is connected to (`ecs` only; phase 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalTarget {
    pub project: String,
    pub environment: String,
    pub service: String,
    pub shell_type: String,
}

/// Who asked for a terminal: `kind` is `user` (the operator app) or `focus`
/// (an agent, through 1b's facade), with the focus `tag` for the latter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRequester {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

/// Who asked for a remote shell, as the confirm sheet shows it: `kind` is
/// `user` or `focus`; an agent's request names its focus `tag` and `agent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRequester {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// One project in `RemoteShellTargets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteShellProject {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_service: Option<String>,
    pub environments: Vec<RemoteShellEnvironment>,
}

/// One environment of a project and the services it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteShellEnvironment {
    pub name: String,
    pub services: Vec<String>,
}

/// What a follower receives of a terminal: its output, or nothing of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowAccess {
    /// Redacted output and screen reads, and staging.
    #[default]
    Full,
    /// Staging only: no output, no screen, nothing derived from either.
    StagingOnly,
}

impl FollowAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::StagingOnly => "staging_only",
        }
    }

    pub fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }
}

/// The focus following a terminal (`TerminalInfo.follower`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFollower {
    pub tag: String,
    /// Following paused itself; one `terminal_follow_resume` restarts it.
    pub paused: bool,
    /// Why it paused: `too_much_output` or `too_many_deliveries`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    /// What the follower receives. Sent only for `staging_only`: an older app
    /// ignores it and shows "Followed by", which overstates the exposure.
    #[serde(default, skip_serializing_if = "FollowAccess::is_full")]
    pub mode: FollowAccess,
}

/// A terminal's metadata. Never its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub terminal_id: String,
    pub tag: String,
    pub pane_id: String,
    pub kind: TerminalKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TerminalTarget>,
    pub status: TerminalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Why an `ended` terminal ended, when not by its own exit
    /// (`daemon_stopped`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_reason: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub requested_by: TerminalRequester,
    /// The `client_request_id` of the `TerminalOpenLocal` that opened it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_by_request: Option<String>,
    /// The focus following this terminal, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follower: Option<TerminalFollower>,
    /// A remote shell with no keystrokes for a while closes at this time;
    /// set from the idle warning until a keystroke or keep-alive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_closes_at: Option<chrono::DateTime<chrono::Utc>>,
    /// How long without keystrokes (seconds) brought the idle warning; set
    /// together with `idle_closes_at`, so the app's banner names the real
    /// figure (a QA daemon scales it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_warn_after_secs: Option<u64>,
}

/// Why a staged entry was removed by `terminal_staging_remove`'s `archive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StagingArchive {
    /// The user archived it.
    Manual,
    /// The app archived it after the user ran it (the opt-in setting).
    Auto,
}

/// The state of a staging list in `ServerMsg::TerminalStagingList`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStagingState {
    /// Its follower can still stage, edit and clear.
    Active,
    /// The follow ended: kept for the user, no agent can change it.
    Frozen,
    /// No list: no drawer.
    #[serde(rename = "none")]
    NoList,
}

/// One staged command in `ServerMsg::TerminalStagingList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedEntryWire {
    pub id: String,
    /// 1-based position, recomputed on every change.
    pub number: u32,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub staged_at: chrono::DateTime<chrono::Utc>,
    pub changed_at: chrono::DateTime<chrono::Utc>,
    pub inserted_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_inserted_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One open remote shell in `ServerMsg::TerminalRemoteSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteShellSummary {
    pub label: String,
    pub target: TerminalTarget,
    pub opened_at: chrono::DateTime<chrono::Utc>,
}

/// `ServerMsg::TerminalClosed`'s fields. `reason`: `exited`, `user_closed`,
/// `daemon_stopped`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalClosedInfo {
    pub terminal_id: String,
    pub tag: String,
    pub pane_id: String,
    pub label: String,
    pub kind: TerminalKind,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TerminalTarget>,
}

// ── daemon → client messages ──────────────────────────────────────────────────

// Why `large_enum_variant` is allowed: `FredState` carries whole snapshots
// inline; boxing them would only add indirection at every place that builds or
// matches the frame.
/// Messages sent from the daemon to a TUI client.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ServerMsg {
    Welcome {
        protocol_version: u32,
        daemon_pid: u32,
        /// Optional capabilities this daemon serves beyond the base
        /// protocol (currently `"work"`: the `work` topic and its frames).
        /// A client sends a topic only the daemon advertises, because an
        /// older daemon rejects a topic it has never heard of. Additive:
        /// absent on the wire when empty, so a daemon that predates the field
        /// (and a client that ignores it) is unaffected; `PROTOCOL_VERSION`
        /// does not change.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
        /// A per-connection secret, present only when the daemon verified the
        /// peer as the operator app. Every `DecisionAnswer` on this connection
        /// must echo it. Additive: absent otherwise, so `PROTOCOL_VERSION` does
        /// not change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_nonce: Option<String>,
        /// The built-in agents this daemon runs (`"mother"` always among them).
        /// A switchable agent (fred / perri / teri) that is absent is disabled.
        /// Additive: absent on the wire from an older daemon, which a client must
        /// read as "every agent enabled"; `PROTOCOL_VERSION` does not change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled_agents: Option<Vec<String>>,
        /// The switchable agents this daemon has turned off (an empty list: none).
        /// Lets a client that knows an agent this daemon predates tell "off" from
        /// "not offered": it hides only what is named here. Additive: absent from
        /// an older daemon, and ignored by a client that predates it;
        /// `PROTOCOL_VERSION` does not change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disabled_agents: Option<Vec<String>>,
        /// Which run of the daemon numbers the topics a client sees (random,
        /// fixed for the life of the process, below 2^53 so every JSON reader
        /// holds it exactly). A client keeps the numbers it saw together with
        /// this value and echoes it in `Subscribe.seq_epoch`; another value
        /// means the daemon restarted and the numbers mean nothing. Additive:
        /// absent from a daemon without `"seq"`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq_epoch: Option<u64>,
        /// The name this primary answers to in a device's signed action (the
        /// `host` a phone signs a decision of one of this Mac's own sessions
        /// for). Sent to network peers by a primary that answers such decisions
        /// (`act_decide_v1`); absent otherwise. Additive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    Activity(ActivityEvent),
    MotherJobs {
        jobs: Vec<MotherJob>,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    MotherStatusline(MotherStatus),
    /// Broadcast snapshot of Teri's active todos.
    TeriState {
        todos: crate::data::teri_todos::TeriTodosSnapshot,
    },
    /// A job transitioned into `awaiting` — daemon fires this once per
    /// transition (same logic as the in-process `mother_poll`).
    /// Boxed: `MotherJob` is the largest payload in this enum (esp. with
    /// `cycles`/`phases`), so boxing keeps `ServerMsg`'s size down
    /// (clippy::large_enum_variant).
    MotherAwaitDetected(Box<MotherJob>),

    /// Broadcast snapshot of one focus's PR review state (W7).
    ///
    /// **The two fields have deliberately different scopes, and this is the
    /// asymmetry to remember when reading this variant:**
    ///
    /// - `current` — the PR **`tag`'s focus** has under review, or `None` when
    ///   it has none. Per-focus, because "the PR under review" is a property
    ///   of the focus: two focuses reviewing two PRs is the ordinary case, and
    ///   before W7 the machine had one slot that whichever focus picked up a
    ///   PR most recently silently owned.
    /// - `queue` — the **fleet-wide** review queue, byte-identical in every
    ///   frame regardless of `tag`. There is one set of open PRs and every
    ///   focus sees the same one; splitting it per focus would be a different
    ///   and worse product (PRD: "only the PR under review is scoped").
    ///
    /// One frame per focus rather than one frame carrying a map, matching
    /// every other per-focus broadcast here (`FocusLayout`, `PaneContent`,
    /// `Activity`): a PR change re-sends only the focuses whose PR moved, and
    /// `PrSnapshot` carries a diff of up to 500 KB.
    PerriState {
        /// The focus this frame describes.
        tag: String,
        queue: Vec<PrQueueItem>,
        current: Option<Box<PrSnapshot>>,
        /// The daemon's Jira site as a bare host (`example.atlassian.net`),
        /// for the Mac's host allowlist. Absent when none is configured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jira_site: Option<String>,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// True when no queue fetch has landed yet, so `queue` is empty because it
        /// is *unknown*, not because nothing is waiting. Absent otherwise. The
        /// push engine does not take a baseline from such a frame (a restart
        /// would otherwise push every requested review once the fetch lands).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queue_unfetched: bool,
        /// True when a fetch landed once but the latest one failed, so `queue`
        /// is the last one read and may be out of date. A voice answer does not
        /// speak it as current. Additive: absent otherwise and from an older
        /// daemon (read as current).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queue_stale: bool,
        /// Rows the curated queue keeps out of sight (waiting on the author,
        /// held, checks not ready), each with its `group` and `reason`.
        /// Additive: absent from an older daemon (read as none) and omitted
        /// when empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        queue_hidden: Vec<PrQueueItem>,
        /// Counts per group and the queue revision. Additive: absent from an
        /// older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        curation: Option<crate::data::perri_curation::QueueCuration>,
    },

    /// Broadcast snapshot of Fred's mailbox + calendar state. Re-sent whenever
    /// either native source's watch channel changes.
    FredState {
        mailbox: crate::data::fred_mailbox::MailboxSnapshot,
        calendar: crate::data::fred_calendar::CalendarSnapshot,
        /// The "Needs you" list: computed by fixed rules, never a model. Absent
        /// from a daemon that predates it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        needs_you: Option<crate::data::fred_needs_you::NeedsYouSnapshot>,
        /// One state per source this daemon runs, in the closed vocabulary.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<crate::data::fred_needs_you::FredSourceStatus>,
        /// Which messages are pending, archived or moving back. Carries ids and
        /// state only. Additive: omitted when empty, and absent from an older
        /// daemon (read as none).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        archive: Vec<crate::ipc::fred_archive_verbs::FredArchiveRow>,
    },
    Pong,
    Error {
        message: String,
    },

    // ── persistent session responses (protocol v3) ───────────────────────────
    /// A session was spawned (or was already live). Carries the resolved
    /// `claude` session id once known.
    SessionSpawned {
        tag: String,
        session_id: Option<String>,
    },

    /// Full turn snapshot, sent immediately on attach.
    SessionTurns {
        tag: String,
        turns: Vec<Turn>,
        /// The satellite this frame came from on a routed attach; `None` is
        /// the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// Incremental turn update.
    SessionTurnDelta {
        tag: String,
        delta: TurnDelta,
        /// The satellite this frame came from on a routed attach; `None` is
        /// the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// A turn's origin changed without the turn changing otherwise: a second
    /// `<task-notification>` merged into the open wake turn. The full new
    /// origin (REPLACE). A top-level frame because a client that does not know
    /// a `TurnDelta` kind fails the whole frame, while an unknown frame type is
    /// ignored.
    SessionTurnOrigin {
        tag: String,
        turn_id: String,
        origin: TurnOrigin,
        /// The satellite this frame came from on a routed attach; `None` is
        /// the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// A routed `session_attach` was refused, or ended by the satellite. It
    /// carries only the tag the requester itself asked for and a fixed reason,
    /// and is only ever written to the requesting connection (never
    /// broadcast, never published by a satellite).
    SessionAttachRefused {
        tag: String,
        /// The satellite that refused; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        reason: AttachRefusal,
        /// Why a session on a personal satellite is held, when a device may be
        /// told (`kept_by_you`, `remote_shell`, ...). Older phones ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept: Option<crate::ipc::device_sharing::KeptWire>,
    },

    /// Session lifecycle state changed.
    SessionState {
        tag: String,
        state: SessionState,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// The session's `nostromo-mcp-bridge` connected to (or was lost from) the
    /// daemon's MCP socket. A session whose bridge is gone has lost its
    /// `mcp__nostromo__*` tools until the client reconnects it. Sent on every
    /// transition and on attach; never for a tag that never had a bridge.
    SessionBridge {
        tag: String,
        connected: bool,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// Never constructed (superseded by `ApprovalRequest`; a test pins that).
    /// Classified `LocalOnly`, so even a stray one never reaches a network peer.
    SessionPermissionRequest {
        tag: String,
        request_id: String,
        tool: String,
        input: serde_json::Value,
    },

    /// The session's child process exited.
    SessionExited {
        tag: String,
        exit_code: Option<i32>,
    },

    /// The session has been permanently stopped and will not auto-restart.
    ///
    /// Fired by the daemon when:
    /// - `stop()` is called (user-requested stop → `reason: user`), or
    /// - the crash-loop guard trips (`reason: crash_loop_guard`).
    ///
    /// `reason: user` means the indicator should clear (intended stop, not an
    /// alarm). `reason: crash_loop_guard` is the alarm case — the GUI should
    /// show a recovery UI. Recovery uses the existing `SessionControl` message
    /// with `action: restart` / `action: new_session`.
    SessionDown {
        tag: String,
        reason: StopReason,
    },

    /// Response to `SessionList`.
    SessionListResp {
        sessions: Vec<SessionInfo>,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// Auto-generated one-line summary derived from the first user message.
    /// Sent once per session lifetime (guarded by `summary_sent` on the daemon).
    /// The Swift client stores this as `Focus.sessionSummary` for sidenav disambiguation.
    SessionSummaryUpdate {
        tag: String,
        summary: String,
    },

    /// Response to `FocusList`.
    FocusListResp {
        focuses: Vec<FocusMeta>,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// Broadcast to all clients whenever the registry changes (push received).
    FocusRegistryUpdated {
        focuses: Vec<FocusMeta>,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// Live peek snapshot for one active job. Polled every ~3 s while the
    /// job is running or awaiting; a final snapshot is sent on terminal
    /// transition (succeeded/failed/cancelled) with an empty todo list so
    /// clients can clear the display.
    MotherPeek {
        job_id: String,
        todos: Vec<crate::mother::PeekTodo>,
        /// Last 3 tool calls (tool name + brief).
        tool_trail: Vec<crate::mother::PeekToolCall>,
        /// Most recent assistant text snippet (first 200 chars).
        last_text: String,
    },

    // ── agent-authored pane layout (Phase 1) ─────────────────────────────────
    /// Broadcast of a focus's current pane tree. Sent whenever an agent mutates
    /// the layout (create_pane / reset_panes / set_pane_layout) and replayed to a
    /// client on `SessionAttach` so a reconnecting client renders the
    /// already-assembled workspace with no re-assembly. This is the *structural*
    /// message — it carries geometry; content pushes do not.
    FocusLayout {
        tag: String,
        tree: PaneTree,
        /// The pane the agent wants foregrounded (the iOS degradation hint).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        focused_pane: Option<String>,
    },

    /// Content push for a single pane, decoupled from layout geometry so a
    /// refresh never moves a split (preserving operator drag-resizes).
    PaneContent {
        tag: String,
        pane_id: String,
        content: PaneContentWire,
        /// How trustworthy this content is. `None` for content that has no
        /// staleness concept (e.g. agent-authored `set_pane_content`) and for
        /// frames from an older daemon that predates this field.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        freshness: Option<PaneFreshness>,
        /// Where to look inside this pane's content, and why (W1). `None` for
        /// every push before this field existed and every caller with nothing
        /// to point at.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        address: Option<PaneAddress>,
        /// Who wrote the content and what their focus allows (T7). `None`
        /// for content the daemon authored itself and for frames from an
        /// older daemon; a network peer's audience for a frame that has one
        /// is the stricter of this and the pane's own focus.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        author: Option<PaneAuthor>,
    },

    /// The daemon announces an agent-spawned focus (via `create_focus`) so every
    /// connected client can add the new tab.
    FocusCreated {
        meta: FocusMeta,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    /// A daemon-driven decision modal request (W6). An agent called
    /// `nostromo.ask_decision` and is blocked awaiting the operator's answer.
    /// `detail`/`context_pane_id` are omitted from the wire entirely when
    /// absent (unlike `DecisionAnswer::choice_id`, which is always present).
    DecisionRequest {
        tag: String,
        request_id: String,
        prompt: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        detail: Option<String>,
        choices: Vec<DecisionChoice>,
        /// A *reference* to a pane for context — never content itself (R7).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        context_pane_id: Option<String>,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// When the asking agent stops waiting (W13). Absent: no timeout.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient_option"
        )]
        deadline: Option<chrono::DateTime<chrono::Utc>>,
        /// The asking agent mapped to a fixed set on the originating daemon (W13).
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient_option"
        )]
        agent_class: Option<crate::push::wire::AgentClass>,
        /// Whether the Mac(s) presenting decisions are being used (W13, S7a).
        /// Stripped from the frame before any `Paired` or `Tcp` peer gets it.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient_option"
        )]
        operator_presence: Option<crate::push::wire::Presence>,
        /// The focus's project repository name, and its `github.com` owner
        /// (resolved locally from the `origin` remote): only so the primary can
        /// apply the personal-host rule (W13, S5). Never in a relay request for
        /// a work host; a `work` satellite's uplink drops both.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo_owner: Option<String>,
        /// A device this Mac accepts could answer this decision now: the
        /// switch is on, the focus is not sensitive or protected, and the card
        /// can be shown whole. Host-side fact: never on a frame to any peer.
        #[serde(
            default,
            skip_serializing_if = "std::ops::Not::not",
            deserialize_with = "lenient_flag"
        )]
        devices_may_answer: bool,
        /// Why this decision stays on the Mac, from its content alone.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient_option"
        )]
        stays_on_host: Option<DecisionStay>,
        /// Whether the connection this frame goes to may answer it. Declared
        /// here, stamped by the primary only; never sent by a host.
        #[serde(
            default,
            skip_serializing_if = "std::ops::Not::not",
            deserialize_with = "lenient_flag"
        )]
        you_may_answer: bool,
    },

    /// A `DecisionRequest` has been resolved — answered, dismissed, timed
    /// out, or cancelled (multi-window decision-sheet fix). Broadcast so
    /// EVERY presenting window (not just the one the operator actually used)
    /// can close its own sheet without itself sending an answer — a
    /// system-initiated close must never look like an operator dismissal on
    /// the wire. `choice_id` is present only when `resolution == Answered`;
    /// absent from the wire entirely (not even `null`) otherwise, matching
    /// `DecisionRequest.detail`'s convention.
    DecisionResolved {
        tag: String,
        request_id: String,
        resolution: DecisionResolution,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        choice_id: Option<String>,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// The device that answered, by name; absent when the Mac itself did
        /// (or the request timed out or was cancelled).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by_device: Option<String>,
    },

    // ── permission approvals (AP0b) ──────────────────────────────────────────
    // Only `ApprovalPending` (a count) may reach a network peer; the rest carry
    // the command, reason and working directory and are `LocalOnly`.
    /// A permission request the daemon is holding for a human. Sent to
    /// connections that render approvals (the verified Mac app).
    ApprovalRequest {
        tag: String,
        request: crate::approvals::wire::ApprovalRequestWire,
    },
    /// The counts of a held request's consequence preview, once they are known (AP7).
    /// Replaces the `preview` the card was shown with `state: counting`. `LocalOnly`.
    ApprovalPreview {
        tag: String,
        request_id: String,
        preview: crate::approvals::wire::ApprovalPreviewWire,
    },
    /// Every request still held, sent once to a connection that subscribes
    /// with `renders_approvals` (targeted).
    ApprovalsSnapshot {
        requests: Vec<crate::approvals::wire::ApprovalRequestWire>,
    },
    /// A held request ended: answered, timed out, the app went away, the
    /// session stopped. `outcome` is the audit log's name for it.
    ApprovalResolved {
        tag: String,
        request_id: String,
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by_window: Option<String>,
        at_ms: u64,
        /// The CLI's tool-use id: lets the app mark the row of a call that was never
        /// shown (`allowed_by_session_rule`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        /// The Act device that answered it (its name), when one did: the
        /// Mac's held form shows "Answered from <device>".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by_device: Option<String>,
    },
    /// A focus's active session rules as a whole (REPLACE semantics), broadcast on
    /// every change and replayed to a connection that renders approvals. `LocalOnly`.
    ApprovalSessionRules {
        tag: String,
        rules: Vec<crate::approvals::wire::SessionRuleWire>,
    },
    /// The persisted rules ("Always allow…", AP6) as a whole (REPLACE semantics), with the
    /// quarantine when the rules file changed outside Nostromo. Broadcast to presenters on every
    /// change and replayed to a connection that renders approvals. `LocalOnly`.
    ApprovalRules {
        rules: Vec<crate::approvals::wire::PersistedRuleWire>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quarantined: Option<crate::approvals::wire::RulesQuarantineWire>,
        /// Where the rules file is.
        path: String,
    },
    /// How many requests are held for a focus. The count only: the one approval
    /// frame a network peer may receive (for a non-sensitive focus).
    ///
    /// The last four fields are closed facts for the primary's push engine
    /// (device approvals slice 2), stamped only by a **personal** satellite and
    /// only on its uplink copy; absent everywhere else. The primary strips them
    /// before any peer (`peer::outbound`), so no phone or Mac ever receives them.
    ApprovalPending {
        tag: String,
        count: u32,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// The focus-level part of the device approvals gate is open and a
        /// request is held: a device this Mac accepts could answer it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        devices_may_answer: bool,
        /// The asking agent from the fixed set. Only with `devices_may_answer`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_class: Option<crate::push::wire::AgentClass>,
        /// The focus's GitHub repository and owner, from its local `origin`
        /// remote. Only with `devices_may_answer`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo_owner: Option<String>,
    },
    /// The production-shell guard blocked a call. `summary` is the tool name and
    /// the first command word only.
    ApprovalGuardBlocked {
        tag: String,
        tool_use_id: String,
        entry_id: String,
        at_ms: u64,
        summary: String,
    },
    /// A page of the Approvals log, newest first (targeted, `LocalOnly`: it carries
    /// tool inputs). `next_cursor` is set when more rows follow.
    ApprovalsLogPage {
        rows: Vec<crate::approvals::wire::ApprovalsLogRow>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_cursor: Option<String>,
        /// The `request_id` of the query this answers, when it had one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    /// One log entry in full (targeted, `LocalOnly`); `detail` is absent when no entry has `id`.
    ApprovalsLogDetail {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<crate::approvals::wire::ApprovalsLogDetail>,
    },
    /// A log request was not applied: `not_operator_app`, `requires_secure_connection`,
    /// `bad_cursor` or `unavailable` (targeted).
    ApprovalsLogRefused {
        code: String,
        /// The `request_id` of the query this refuses, when it had one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    /// An `ApprovalAnswer` was not applied (targeted).
    ApprovalAnswerRefused {
        request_id: String,
        code: crate::approvals::wire::AnswerRefusal,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<String>,
        /// Why, in words for the card (`rule_refused`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },

    /// Which focuses the daemon keeps a session for, and what it last did about
    /// each (REPLACE semantics): sent only to the verified operator app, after
    /// the welcome and on change (at most once a second). `LocalOnly`: it names
    /// tags and is never sent to a network peer, the uplink or a paired device.
    SessionAutostartState {
        /// The most sessions the daemon keeps started on its own.
        max: u32,
        /// Seconds between two starts.
        stagger_secs: u32,
        /// Present while starts are waiting.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waiting: Option<AutostartWaiting>,
        entries: Vec<AutostartEntryState>,
    },

    /// Which sessions are waiting for a Claude sign-in, as a whole picture
    /// (REPLACE semantics): broadcast on every change and replayed to a local
    /// peer after Subscribe. `needs_login` is false exactly when `sessions` is
    /// empty. Carries no message text and no error text; `LocalOnly` (it names
    /// tags and the absolute path of `claude`).
    ClaudeLoginState {
        needs_login: bool,
        /// The `claude` the daemon runs: the one a sign-in must be done with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claude_bin: Option<String>,
        watch: ClaudeLoginWatch,
        sessions: Vec<ClaudeLoginSession>,
    },

    /// The answer to a `ClientMsg::PaneAction` (targeted). `message` is plain
    /// English for the reader (why an action was refused, or what started).
    /// `open_url` is for the Mac to open: only an `https:` URL, or a `file:`
    /// URL inside the daemon's Huey folder. Local only.
    PaneActionResult {
        tag: String,
        pane_id: String,
        action_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        open_url: Option<String>,
    },

    /// A daemon-originated, tag-addressed, operator-facing notification (W5
    /// — current-pr-collision), modelled directly on `DecisionRequest`:
    /// same broadcast-then-topic-gate shape, same "one daemon-side origin,
    /// every window renders it" contract. Routed under `Topic::Layout`
    /// rather than a new topic, so an older client that hasn't added a
    /// dedicated subscription still receives it (it already subscribes to
    /// `layout` for `FocusLayout`/`PaneContent`) instead of silently
    /// dropping it on a version skew.
    ///
    /// Ships with **no production caller** — this wedge lands the transport
    /// end to end (daemon variant, topic gate, client decode, toast
    /// rendering) and proves it with a broadcast-path test; a later wedge
    /// (the same-PR advisory) wires the first real trigger.
    Notification {
        tag: String,
        level: NotificationLevel,
        message: String,
    },

    // ── ambient activity (activity-path wedge) ───────────────────────────────
    /// Full snapshot of one focus's activity streams — the main stream plus
    /// every (running or finished) subagent stream. Sent in response to
    /// `ClientMsg::ActivitySnapshotRequest`.
    ActivitySnapshot {
        tag: String,
        streams: Vec<ActivityStreamWire>,
    },

    /// Ingestion health verdict for the ambient activity feed — is the
    /// `activity.jsonl` tailer actually producing events, and is the hook
    /// that feeds it installed.
    ActivityHealth {
        ingesting: bool,
        /// Human-readable reason when `ingesting == false` (e.g. "hook not
        /// installed", "tailer not started"). `None` when healthy.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        last_event_at: Option<chrono::DateTime<chrono::Utc>>,
        hook_installed: bool,
        /// What the replay rings hold now (frames and bytes, in total). Filled
        /// on the health frame sent at attach; absent on the live broadcast.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        replay: Option<ReplayUsage>,
    },

    // ── Teri/Fred work views (all sensitive: never sent to TCP peers) ────────
    /// Health of one work source. Retained per source.
    WorkSourceStatus {
        status: crate::data::work::SourceStatus,
    },
    /// Full replacement of one group's items. `repo_docs` sends one frame per
    /// repo (`group` = repo); other sources use `group: None`. A group that
    /// disappears is sent once with `items: []`.
    WorkSnapshot {
        source: crate::data::work::WorkSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<String>,
        items: Vec<crate::data::work::WorkItem>,
    },
    /// Teri's published picks. Retained.
    TeriPicks {
        picks: crate::data::work::PicksSnapshot,
    },
    /// Targeted answer to `WorkDetailRequest`.
    WorkDetail {
        request_id: String,
        result: crate::data::work::WorkResult<crate::data::work::WorkDetail>,
    },
    /// The Stand-up tab's state: the reports folder, today, every day's
    /// outcome and the latest report, already parsed and linked by the daemon.
    /// Retained. Third-party text: never sent to a network peer or the uplink.
    StandupState {
        state: crate::data::standup::wire::StandupState,
    },
    /// Targeted answer to `StandupDayRequest`.
    StandupDay {
        request_id: String,
        result: crate::data::work::WorkResult<crate::data::standup::wire::StandupDay>,
    },
    /// Targeted answer to `WorkSendPreviewRequest`.
    WorkSendPreview {
        request_id: String,
        result: crate::data::work::WorkResult<crate::data::work::SendPreview>,
    },
    /// Targeted answer to `WorkSend` / `FredSeed`.
    WorkSendResult {
        request_id: String,
        result: crate::data::work::WorkResult<crate::data::work::SendOutcome>,
    },
    /// Slack's state: the source's status, the workspace, who he is and the
    /// conversation list. Broadcast on change and retained (replaced, never
    /// appended); never leaves this Mac.
    SlackState {
        status: crate::data::fred_needs_you::FredSourceStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<crate::data::slack::wire::SlackWorkspace>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        me: Option<crate::data::slack::wire::SlackMe>,
        /// The host the operator named as holding Slack, from this host's own
        /// config; never learned from a peer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elsewhere_host: Option<String>,
        /// Mark read reaches Slack (the sign-in has write permission).
        #[serde(default)]
        mark_read_available: bool,
        #[serde(default)]
        conversations: Vec<crate::data::slack::wire::SlackConversationRow>,
    },
    /// Targeted answer to `SlackConversationRequest`; never broadcast, never retained.
    SlackConversation {
        request_id: String,
        conversation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_ts: Option<String>,
        messages: Vec<crate::data::slack::wire::SlackMessageWire>,
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        newest_shown_ts: Option<crate::data::slack::model::Ts>,
    },
    /// Targeted answer to a Slack verb; never broadcast, never retained.
    SlackResult {
        request_id: String,
        op: crate::data::slack::wire::SlackOp,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<crate::data::slack::wire::SlackRefusal>,
        /// For `missing_scopes` / `unexpected_write_scopes`: the scope names
        /// (not secret).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scopes: Vec<String>,
    },
    /// Targeted answer to a Fred archive or undo request; never broadcast,
    /// never retained.
    FredArchiveResult {
        request_id: String,
        op: crate::ipc::fred_archive_verbs::FredArchiveOp,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<crate::ipc::fred_archive_verbs::FredArchiveReason>,
        /// Absent when the request named no valid id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    /// Sent once to a network (TCP) peer after it subscribes: these topics are
    /// deliberately not delivered over this transport.
    Withheld {
        topics: Vec<Topic>,
        reason: String,
    },

    // ── model switching ───────────────────────────────────────────────────────
    /// The model families the installed CLI offers, cheapest first. Sent on
    /// attach, on request and after every probe.
    ModelCatalog {
        families: Vec<ModelFamilyWire>,
        /// The last probe failed; these are the families an earlier one saw.
        stale: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fetched_at: Option<chrono::DateTime<chrono::Utc>>,
        /// Pinned versions newer than what their family's alias resolves to;
        /// each row's `alias` is the full name to ask for.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        newer: Vec<ModelFamilyWire>,
    },
    /// One focus's model: recorded, reported, any switch in progress.
    /// Replayed per tag on attach and broadcast on every change.
    SessionModelState(SessionModelState),
    /// Per-agent defaults, and the model each agent declares.
    ModelDefaults {
        defaults: std::collections::BTreeMap<String, AgentModelDefault>,
        declared: std::collections::BTreeMap<String, String>,
    },
    /// Answer to `SessionModelSet` / `ModelDefaultSet`, sent to the requesting
    /// connection only.
    ModelRequestResult {
        request_id: String,
        status: ModelRequestStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
    // ── message queue ─────────────────────────────────────────────────────────
    /// A session's queued user messages, oldest first (REPLACE semantics), sent
    /// to a connection that watches the tag: at once, then on every change.
    /// `rev` increases with every snapshot of a session in one `daemon_epoch`.
    /// `LocalOnly`.
    SessionQueue {
        tag: String,
        daemon_epoch: String,
        rev: u64,
        entries: Vec<QueueEntryWire>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held: Option<HeldEntryWire>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        change: Option<QueueChangeWire>,
    },
    /// The answer to `SessionQueueTakeBack` / `SessionQueueRemove`, to the asker
    /// only. `text` and `images` are present only for `taken_back`. `LocalOnly`.
    SessionQueueResult {
        tag: String,
        request_id: String,
        id: String,
        code: QueueResultCode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<String>,
    },
    /// What Stop dropped, for the operator connection that pressed it (and
    /// watches the tag): the typed messages, held one first. `reason` is
    /// `"stopped"`. `LocalOnly`.
    SessionQueueReturned {
        tag: String,
        reason: String,
        entries: Vec<QueueReturnedEntry>,
    },

    // ── background tasks ──────────────────────────────────────────────────────
    /// Every background task of a session, retained ended ones included. A
    /// full snapshot (REPLACE semantics), sent on attach and on every change
    /// (coalesced). Metadata only: no output, preview, summary, prompt or path.
    SessionTasks {
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        daemon_epoch: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_supported: Option<bool>,
        tasks: Vec<TaskMeta>,
    },
    /// The text derived from one task's output or from the conversation: the
    /// last output line, the agent's progress and completion summaries, its
    /// prompt. `LocalOnly`: never sent to a network peer, whatever the tag.
    SessionTaskDetail {
        tag: String,
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completion_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
    /// Answer to `SessionCommandsGet`, to the asking client only. `LocalOnly`.
    /// `source` is `cli` (the CLI's own described list), `init` (names only,
    /// before the first description arrived) or `none` (nothing reported).
    SessionCommands {
        request_id: String,
        tag: String,
        source: String,
        commands: Vec<SlashCommandEntry>,
    },
    /// Answer to `ConversationHistoryGet`, to the asking client only. `LocalOnly`.
    ConversationHistory {
        request_id: String,
        entries: Vec<ConversationEntryWire>,
        first_prompts_enabled: bool,
        /// The "include conversations started outside Nostromo" switch.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_outside: bool,
        /// With the switch on: the terminal-conversation index has been built
        /// (until then the app says it is looking).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        outside_ready: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        degraded_kept: Option<u32>,
        revision: u64,
        /// The no-codebase folders (under the spaces root) that any entry not
        /// yet purged names, visible or hidden. The app moves every other
        /// folder there to the Trash. Always sent, even empty: an older daemon
        /// omits it, and the app then trashes nothing.
        #[serde(default)]
        referenced_space_folders: Vec<String>,
        /// The daemon's spaces root (canonical when it exists). The app sweeps
        /// only when this is the root it computed itself; absent (an older
        /// daemon): no sweep.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spaces_root: Option<String>,
    },
    /// Answer to `ConversationResume`, to the asking client only. `LocalOnly`.
    ConversationResumeResult {
        request_id: String,
        outcome: ConversationResumeOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// The history changed; ask again. Payload-free. Operator-app connections
    /// only, never the broadcast channel. `LocalOnly`.
    ConversationHistoryChanged {
        revision: u64,
    },
    /// A resumed focus's conversation could not be opened (`reason`: `not_found_here`).
    /// Operator-app connections only. `LocalOnly`.
    ConversationResumeFailed {
        tag: String,
        reason: String,
    },
    /// Answer to `SessionTaskStop`, to the asking client only. `LocalOnly`.
    SessionTaskStopResult {
        request_id: String,
        tag: String,
        task_id: String,
        outcome: TaskStopOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Answer to `SessionMcp`, to the asking client only. `servers` holds the
    /// CLI's list after the action (names and states only; never a server's
    /// configuration). `LocalOnly`.
    SessionMcpResult {
        request_id: String,
        tag: String,
        action: McpAction,
        outcome: McpOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        servers: Option<Vec<McpServerView>>,
    },
    /// Answer to `SessionTaskOutput`, to the asking client only. `text` is
    /// sanitised output (no escape sequences) for the raw byte range
    /// `[start_offset, end_offset)` of an output of `total_bytes`. `LocalOnly`.
    SessionTaskOutputResult {
        request_id: String,
        tag: String,
        task_id: String,
        outcome: TaskOutputOutcome,
        text: String,
        start_offset: u64,
        end_offset: u64,
        total_bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<TaskOutputSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },

    // ── agent tracker ─────────────────────────────────────────────────────────
    /// What the tracker pane shows for a focus: the whole board, as a REPLACE
    /// snapshot (`None`: the focus has no tracker). Carries titles, item text,
    /// notes, owners, links, commands and the file path, so it is `LocalOnly`:
    /// never sent to a network peer, whatever the focus.
    TrackerBoard {
        tag: String,
        board: Option<crate::tracker::TrackerBoardView>,
    },
    /// The answer to a `TrackerEdit`, to the asking connection only. `ok` with
    /// the board `version` after the edit and the ids `add` generated, in op
    /// order; otherwise `error` and nothing changed. `LocalOnly`.
    TrackerEditResult {
        tag: String,
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<TrackerEditError>,
        version: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        created: Vec<String>,
    },
    /// That a focus has a tracker and how many items it holds per status, and
    /// nothing else: the only tracker frame a network peer may receive (for a
    /// non-sensitive focus). The key set is pinned by a test in `peer.rs`.
    TrackerSummary {
        tag: String,
        has_tracker: bool,
        counts: TrackerCounts,
        /// The satellite this frame came from; `None` is the daemon's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },

    // ── terminal panes (1a; all `LocalOnly`) ──────────────────────────────────
    /// Every terminal the daemon knows, sent to each local connection after the
    /// layout replay. `closed` lists terminals that ended while the daemon was
    /// stopped and whose panes are gone (remote shells; see `terminal::store`).
    TerminalList {
        terminals: Vec<TerminalInfo>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        closed: Vec<TerminalClosedInfo>,
    },
    /// A terminal's metadata changed (opened, resized, ended, restarted).
    /// Broadcast under `Topic::Terminal`. Never carries terminal bytes.
    TerminalState {
        terminal: TerminalInfo,
    },
    /// A terminal and its pane are gone. Broadcast under `Topic::Terminal`.
    TerminalClosed(TerminalClosedInfo),
    /// The start of an attachment: reset the view to `cols`×`rows` and feed
    /// `bytes` (base64: the replay ring, then a repaint of the screen). A
    /// replay larger than one frame continues in `TerminalOutput` frames.
    /// Targeted to the attaching operator connection only.
    TerminalReplay {
        terminal_id: String,
        cols: u16,
        rows: u16,
        bytes: String,
    },
    /// Terminal bytes (base64). Targeted to attached operator connections only.
    TerminalOutput {
        terminal_id: String,
        bytes: String,
    },
    /// A terminal request was refused or failed; nothing changed.
    TerminalRefused {
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
        code: String,
    },

    /// The open remote shells (metadata only), answering
    /// `TerminalRemoteSummaryRequest` (targeted).
    TerminalRemoteSummary {
        #[serde(default)]
        shells: Vec<RemoteShellSummary>,
    },

    // ── command staging (S1a; `LocalOnly`, targeted) ──────────────────────────
    /// A terminal's staging list, whole, sent on every change and, for every
    /// list, to a connection that declares `terminal_staging_ui` when it
    /// subscribes. `state` is `active`, `frozen` (the follow ended: the list
    /// is kept, no agent can change it) or `none` (no list: no drawer; then
    /// `entries` is empty). Targeted to operator-app connections that declared
    /// `terminal_staging_ui`, and to no one else.
    TerminalStagingList {
        terminal_id: String,
        pane_id: String,
        state: TerminalStagingState,
        owner_tag: String,
        agent_name: String,
        revision: u64,
        entries: Vec<StagedEntryWire>,
        /// Is staging on for this terminal (the per-terminal switch)? Always
        /// sent; an older daemon's frames read as `true`.
        #[serde(default = "default_true")]
        enabled: bool,
        /// A non-shell program is in the foreground of a local terminal (its
        /// name, or `unknown program`): the app treats the pane as production.
        /// Never told to the agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        foreground: Option<String>,
        /// The follower receives no output (staging only). Kept by a frozen
        /// list. Sent only when true.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        staging_only: bool,
    },

    // ── offered commands (`LocalOnly`, targeted) ─────────────────────────────
    /// Every command offered in focus `tag`, whole, on every change (and for
    /// every focus that has any when a connection that declares
    /// `command_offers_ui` subscribes). Targeted to those connections and to no
    /// one else; never on the broadcast channel.
    CommandOffers {
        tag: String,
        offers: Vec<CommandOfferWire>,
    },

    // ── run one command without a terminal (`LocalOnly`, targeted) ────────────
    /// A run started. Targeted to the operator-app connections that declared
    /// `run_command_ui`, and to no one else.
    RunCommandStarted {
        run_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_request_id: Option<String>,
        tag: String,
        script: String,
        cwd: String,
        started_at: chrono::DateTime<chrono::Utc>,
        source: RunSource,
        gesture: RunGesture,
    },
    /// New output of a running command, coalesced (at least every 250 ms while
    /// output flows). Once the live view is full `text` is empty and
    /// `omitted_lines` counts what it is not showing; the final output comes
    /// with `RunCommandFinished`. Same routing as `RunCommandStarted`.
    RunCommandOutput {
        run_id: String,
        text: String,
        omitted_lines: u64,
    },
    /// A run ended, with its head and tail of output. Same routing as
    /// `RunCommandStarted`.
    RunCommandFinished {
        run_id: String,
        outcome: RunOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        duration_ms: u64,
        output: RunOutputWire,
    },
    /// A start was refused; nothing started. Answers one `RunCommandStart`
    /// (to the connection that sent it).
    RunCommandRefused {
        client_request_id: String,
        code: String,
        detail: String,
    },
    /// Begins the snapshot a connection that declares `run_command_ui` is sent
    /// when it connects: every run the daemon holds (running and finished,
    /// every focus). Exactly `runs` frames follow, each a
    /// `RunCommandSnapshotRun` or a `RunCommandRunError` (running runs first,
    /// then finished ones oldest first), then one `RunCommandSnapshotEnd`. No
    /// other run frame is interleaved: live frames start after the end. A
    /// `Begin` resets what the app holds from an earlier snapshot of the same
    /// connection. Same routing as `RunCommandStarted`.
    RunCommandSnapshotBegin {
        runs: u64,
    },
    /// One run of the snapshot, whole. Its encoded size is bounded well under
    /// `MAX_FRAME_LEN` (see `docs/terminal.md`).
    RunCommandSnapshotRun {
        run: RunInfoWire,
    },
    /// The snapshot is complete: `delivered + failed` equals the `Begin`'s
    /// `runs`. A run named by a `RunCommandRunError` is missing, not absent.
    RunCommandSnapshotEnd {
        delivered: u64,
        failed: u64,
    },
    /// A run frame could not be sent (it would have been over the frame
    /// limit): small, and naming the run. Never a silent drop.
    RunCommandRunError {
        run_id: String,
        code: String,
    },

    // ── remote shells (2a; all `LocalOnly`) ───────────────────────────────────
    /// The remote-shell vocabulary, answering `RemoteShellTargetsRequest`
    /// (targeted). Read from the layer's data at request time.
    /// `configured: false` carries a `problem`.
    RemoteShellTargets {
        configured: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
        #[serde(default)]
        projects: Vec<RemoteShellProject>,
        #[serde(default)]
        shell_types: Vec<String>,
        /// Each project's repository directories (`~` kept as written), so the
        /// app can preselect the project a focus's directory belongs to. For
        /// the operator's picker only: the agent-facing list leaves them out.
        /// Additive: absent when there are none.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        repo_paths: std::collections::BTreeMap<String, Vec<String>>,
    },
    /// An agent (or the user) asks to open a remote shell; the app shows the
    /// confirm sheet. Targeted to operator-app connections that declared
    /// `remote_shell_confirm`, and to no one else.
    RemoteShellConfirmRequest {
        request_id: String,
        /// The focus the pane would open in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        target: TerminalTarget,
        requested_by: RemoteRequester,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// RFC 3339 UTC: when the daemon gives up waiting.
        expires_at: String,
        /// What will run, resolved from the ECS data and pinned for this
        /// request: the remote command, the AWS profile (absent when none is
        /// configured) and the ECS cluster. Each is checked against a strict
        /// character set before it is sent. Additive: an older app ignores them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell_command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cluster: Option<String>,
    },
    /// How a confirm request ended (the sheet closes). `outcome` is
    /// `connected`, `cancelled`, `dismissed`, `timed_out` or `connect_failed`
    /// (then `reason` is the failure's code and `remedy` what to do about it).
    /// Targeted to the same connections as the request.
    RemoteShellResolved {
        request_id: String,
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remedy: Option<String>,
        /// On `connect_failed` only, and only for the person at the app: the
        /// first line the AWS CLI printed, stripped of escapes and control
        /// characters and cut short. Never sent to the agent, never audited.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },

    /// TUI-internal pseudo-event — **never produced by the daemon**.
    ///
    /// Injected locally by the [`DaemonClient`] supervisor immediately after a
    /// successful reconnect so subscribers (e.g. `DaemonPtyClient`) can
    /// re-issue their attach/subscribe commands.
    DaemonReconnected,
    /// The Mother notice switches and each focus's notice state (plan index
    /// §W). Local peers only; sent on every change and after Subscribe.
    MotherNoticeState {
        enabled: bool,
        focuses: Vec<crate::mother::notices::FocusNoticeState>,
    },
    /// Targeted answer to `AuthoredPrPreviewRequest`. Local peers only.
    AuthoredPrPreview {
        request_id: String,
        result: crate::data::authored_prs::wire::AuthoredPrResult<
            crate::data::authored_prs::wire::PreviewOk,
        >,
    },
    /// Targeted answer to `AuthoredPrNotify`.
    AuthoredPrNotifyResult {
        request_id: String,
        result: crate::data::authored_prs::wire::AuthoredPrResult<
            crate::data::authored_prs::wire::Done,
        >,
    },
    /// Targeted answer to `AuthoredPrStartSession`.
    AuthoredPrStartSessionResult {
        request_id: String,
        result: crate::data::authored_prs::wire::AuthoredPrResult<
            crate::data::authored_prs::wire::StartOk,
        >,
    },
    /// Targeted answer to `AuthoredPrLink`.
    AuthoredPrLinkResult {
        request_id: String,
        result: crate::data::authored_prs::wire::AuthoredPrResult<
            crate::data::authored_prs::wire::Done,
        >,
    },
    /// Targeted answer to `AuthoredPrMarkHandled`: `ok` or a code.
    AuthoredPrMarkHandledResult {
        request_id: String,
        result: crate::data::authored_prs::wire::AuthoredPrResult<
            crate::data::authored_prs::wire::Done,
        >,
    },
    /// Targeted answer to `AuthoredPrMerge`: `ok` or a code, never GitHub's words.
    AuthoredPrMergeResult {
        request_id: String,
        result: crate::data::authored_prs::wire::AuthoredPrResult<
            crate::data::authored_prs::merge::MergeDone,
        >,
    },
    /// The author's open PRs (`Topic::AuthoredPrs`, local peers only, and only
    /// to a client that names the topic). Sent on change and after Subscribe.
    AuthoredPrs {
        snapshot: crate::data::authored_prs::AuthoredPrsSnapshot,
    },
    /// Targeted answer to `PerriQueueAct`: `ok` or a code (`invalid_args`,
    /// `not_found`, `no_effect_on_checks`, `head_unknown`, `not_saved`,
    /// `perri_off`, `not_permitted`, `requires_secure_connection`, …). On
    /// `ok`, the queue's revision after
    /// the op and the group the row now shows in.
    PerriQueueActResult {
        request_id: String,
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<crate::data::perri_curation::QueueGroup>,
    },
    /// Targeted answer to `PerriQueueHistory`: the entries, newest first.
    /// `outcome` is `ok` or a refusal code (then `entries` is empty).
    PerriQueueHistoryResp {
        request_id: String,
        entries: Vec<crate::data::perri_curation::audit::AuditEntry>,
        #[serde(default = "ok_outcome")]
        outcome: String,
    },
    /// Primary to a **personal** satellite, on its uplink only: every manual
    /// state the primary keeps (at most 500), whenever one changes (at most
    /// one frame per 500 ms) and on admission. Never sent to a work
    /// satellite. A satellite accepts it from its own uplink and from no
    /// other peer.
    PerriHiddenSync {
        store_revision: u64,
        entries: Vec<HiddenEntryWire>,
    },
    /// Primary to satellite: the answer to `PerriHiddenWrite`: `ok` or a code.
    /// On `ok`, the primary's queue revision after the write and the group the
    /// row now shows in.
    PerriHiddenWriteResult {
        request_id: String,
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<crate::data::perri_curation::QueueGroup>,
    },
    /// Primary to satellite: the answer to `PerriHiddenHistory`.
    PerriHiddenHistoryResp {
        request_id: String,
        entries: Vec<crate::data::perri_curation::audit::AuditEntry>,
        #[serde(default = "ok_outcome")]
        outcome: String,
    },

    // ── device pairing (daemon → device) ──────────────────────────────────────
    PairOffer {
        #[serde(default)]
        name_hint: Option<String>,
        server_id: String,
        challenge: String,
        /// Only in the answer to the first proof on a code.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        knows_device: Option<bool>,
    },
    Paired {
        device_id: String,
        /// The token's only appearance. Prints as `Secret(<redacted>)`.
        token: crate::ipc::devices::Secret,
        name: String,
        server_id: String,
        #[serde(default)]
        replaced: bool,
    },
    PairRefused {
        reason: crate::ipc::devices::PairRefusedReason,
    },
    /// This connection is not (or no longer) allowed. `reason`: `revoked`,
    /// `unknown` or `not_paired`. Followed by a close with code 4001.
    Unauthorized {
        reason: String,
    },
    DeviceUnpaired,

    // ── push notifications (W13): targeted replies to one paired device ──────
    /// The device's own notifications of the last 7 days, newest last.
    PushSentLog {
        entries: Vec<crate::push::wire::PushSentEntry>,
    },
    /// Everything waiting on the operator for this device, and the badge it
    /// should show (the waiting count, minus the kinds this device turned off).
    PushWaiting {
        items: Vec<crate::push::wire::PushWaitingItem>,
        badge: u32,
    },
    /// The answer to `PushDetail` (W16). `waiting` is whether the item still
    /// waits on the operator; `text` is its first line (at most 140 characters),
    /// present only for a personal-host, non-PHI, non-sensitive item in a
    /// repository whose owner is known and is not a work owner. Never a
    /// decision's `detail` or a choice label.
    PushDetail {
        item_ref: String,
        waiting: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// An approval item's session tag, so the app can open that chat after a
        /// tap: only for an approval item, and only to a device that may answer
        /// it (holds Act and is accepted by the host). Never sent to the relay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        /// This device may answer the item itself. Omitted when false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        may_answer: bool,
        /// A decision's request id, to a device the item may be told to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// How an item that is no longer waiting ended, for ten minutes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ended: Option<crate::push::wire::PushEnded>,
    },
    /// This device's settings, the read-only host classes and work owners, and
    /// whether notifications are getting through.
    PushStatus(crate::push::wire::PushStatusBody),
    /// The reply to `PushAdminStatus`; written only to the connection that asked.
    PushAdmin {
        request_id: String,
        body: crate::push::wire::PushAdminBody,
    },
    /// The reply to `PushAdminTest`: the class of what came of the one send, and
    /// Apple's status and closed reason word when it answered. Never a token.
    PushAdminTestResult {
        request_id: String,
        /// Absent when no request was made (see `refused`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<crate::push::wire::PushResultClass>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The environment Apple answered for; absent when it did not answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<crate::push::wire::PushEnvironment>,
        /// Set when push is off or the test was refused without a request:
        /// `off:<reason>`, `rate_limited` or `unknown_device`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
    },

    // ── device administration (daemon → local admin client) ───────────────────
    DevicePairing {
        request_id: String,
        pairing_id: String,
        /// Digits only.
        code: String,
        /// `nostromo://pair?v=1&host=<h>&port=<p>&code=<c>`, and
        /// `&fp=<pin without "sha256/">` when the TLS identity is loaded.
        server_url: String,
        expires_at: chrono::DateTime<chrono::Utc>,
        /// The TLS key's fingerprint (`4F2A 91C3 7B10 E5D2`) for a person to
        /// compare, when the identity is loaded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_fingerprint: Option<String>,
    },
    DevicePairOutcome {
        pairing_id: String,
        outcome: crate::ipc::devices::PairOutcomeKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<crate::ipc::devices::DeviceKind>,
        #[serde(default)]
        replaced: bool,
    },
    /// Phones and iPads in `devices`, satellite Macs in `hosts`.
    Devices {
        #[serde(default)]
        devices: Vec<crate::ipc::devices::DeviceSummary>,
        #[serde(default)]
        hosts: Vec<crate::ipc::devices::DeviceSummary>,
    },
    /// The reply to `DeviceTvRequests`. The code is never listed.
    DeviceTvRequestsResp {
        request_id: String,
        requests: Vec<TvRequestInfo>,
    },
    /// The reply to `DeviceTvApprove` and `DeviceTvDeny`.
    DeviceTvApproveResp {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// `not_found`, `expired`, `wrong_code` or `save_failed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The reply to `DeviceTvSetLevel` and `DeviceTvProfile`: the TV's
    /// effective level per known host and its focus overrides. Refusals are
    /// `DeviceAdminError` (`not_found`, `not_a_tv`, `invalid`, `not_saved`).
    DeviceTvProfileResp {
        request_id: String,
        device: String,
        hosts: Vec<TvHostLevel>,
        focuses: Vec<TvFocusLevel>,
    },
    /// An Apple TV request opened, closed or expired: ask again with
    /// `DeviceTvRequests`. Local admin clients only.
    DeviceTvRequestsChanged {},
    DeviceRevoked {
        request_id: String,
        device_id: String,
        was_connected: bool,
    },
    /// To the one that asked (`DeviceRename`). `Devices` follows.
    DeviceRenamed {
        request_id: String,
        device_id: String,
        old_name: String,
        name: String,
    },
    DeviceAdminError {
        request_id: String,
        reason: String,
    },
    /// To the one connection that asked (`DeviceRotateToken`): its new token.
    /// Never broadcast, retained or logged.
    DeviceTokenRotated {
        request_id: String,
        token: crate::ipc::devices::Secret,
    },

    // ── device Act tier ───────────────────────────────────────────────────────
    /// To the device: a human raised Act. Sign the grant bytes and send
    /// `DeviceActConfirm` before `expires_at`.
    DeviceActOffer {
        grant_id: String,
        challenge: String,
        expires_at: chrono::DateTime<chrono::Utc>,
    },
    /// To the device: where its Act grant stands. `hosts_accepted` names the
    /// connected personal satellites that accepted the device's current key.
    DeviceActState {
        tier: crate::ipc::act::ActTier,
        #[serde(default)]
        key_id: Option<String>,
        #[serde(default)]
        hosts_accepted: Vec<String>,
        server_time_ms: u64,
        #[serde(default)]
        alert: Option<crate::ipc::act::ActAlert>,
    },
    /// Primary to a personal satellite only (an uplink `server` frame): the
    /// devices holding Act and their keys. `boot` names this primary run and
    /// `seq` only goes up (across runs too), so a satellite can refuse a
    /// roster that is older than one it has applied.
    DeviceActRoster {
        boot: String,
        seq: u64,
        devices: Vec<crate::ipc::act::ActRosterEntry>,
    },
    /// A satellite to its own operator app: devices waiting for acceptance and
    /// those accepted. Fingerprints, never keys.
    DeviceActAcceptances {
        request_id: Option<String>,
        pending: Vec<crate::ipc::act::ActRosterEntryView>,
        accepted: Vec<crate::ipc::act::AcceptedDeviceView>,
    },
    /// To the device that sent it (every live connection of that device, and
    /// no one else): where action `action_id` on `host` stands. `reason` only
    /// with `refused`. Also the satellite's answer up its uplink (`act_reply`).
    DeviceActResult {
        action_id: String,
        host: String,
        state: crate::ipc::act::ActState,
        #[serde(default)]
        reason: Option<crate::ipc::act::ActRefusal>,
        at_ms: u64,
        server_time_ms: u64,
        /// With `answered` / `answered_elsewhere`: who answered (a device's
        /// name, or the host's own for the Mac).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// With `answered` / `answered_elsewhere`: the option chosen.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
        /// With `answered` for a `perri_queue`: the queue's revision after the
        /// change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
        /// With `run_started` / `run_in_progress`: the run's id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// With `session_started`: the new session's tag.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
    },
    /// To the phone that sent `DeviceActPairWatch` (that connection only): a
    /// single-use code, locked to a watch, that the watch redeems over HTTP
    /// (`POST /v1/watch/pair`). `request_id` is the proof's action id.
    /// `addresses` are what the watch should try, in order; `port` is the
    /// listener's.
    DeviceWatchPairing {
        request_id: String,
        code: String,
        expires_at_ms: u64,
        addresses: Vec<String>,
        port: u16,
        /// `sha256/…` of the listener's TLS key, when it is loaded.
        /// Information only: the watch takes its pin from the phone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pin: Option<String>,
    },
    /// Routed attach, satellite to phone: where one of the focus's questions
    /// stands. Admitted by the router only as a reply to a routed
    /// `SessionAttach`; never publishable.
    SessionQuestionState {
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        turn_id: String,
        block_index: u32,
        state: QuestionState,
    },
    /// Routed attach: a tool-permission prompt waits on the Mac (read-only:
    /// no device can answer it) or has been answered there.
    SessionApprovalStall {
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        /// The first 16 base64url characters of SHA-256(request id).
        stall_id: String,
        tool: String,
        target: String,
        state: StallState,
    },
    /// Routed attach: whether this focus takes device messages right now.
    SessionDeviceGate {
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        open: bool,
        /// Whether this focus's tool-permission prompts are open to the
        /// device. Only for an attach with `approval_cards: true`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approvals: Option<crate::approvals::device::ApprovalsGate>,
        /// What pictures this satellite takes (every satellite with picture
        /// support fills it, whether or not the gate is open). An older
        /// satellite omits it: the phone then offers no picture controls.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        images: Option<crate::ipc::act::images::ImageLimitsWire>,
    },
    /// Routed attach, satellite to the one requesting Act device: a held
    /// tool-permission prompt, in full, to answer with a signed
    /// `device_act_approve`. Never broadcast, subscribed to, replayed or
    /// published: it moves only on the routed-attach path, to the device that
    /// asked for cards.
    SessionApprovalCard {
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        card: crate::approvals::device::DeviceApprovalCardWire,
    },
    /// A work satellite's open decision in full, for the accepted Act devices
    /// of that host to answer with a signed `device_act_decide`. The one way
    /// decision text leaves a work host (`docs/device-decisions.md`, "Work
    /// hosts"): `tag` is the pseudonymous tag the host publishes, and the card
    /// is held in memory by the primary and written only to a paired Act
    /// iPhone or iPad. Never broadcast, subscribed to, replayed, published or
    /// logged (`ServerClass::ActCard`).
    DeviceDecisionCard {
        tag: String,
        request_id: String,
        prompt: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        detail: Option<String>,
        choices: Vec<DecisionChoice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient_option"
        )]
        deadline: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient_option"
        )]
        agent_class: Option<crate::push::wire::AgentClass>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "lenient_option"
        )]
        stays_on_host: Option<DecisionStay>,
    },
    /// The Mac's "Approvals from devices" switch, to the operator app: in reply
    /// to `device_approvals_get` / `_set` (with its `request_id`) and
    /// broadcast to the operator app's connections on a change. `LocalOnly`.
    DeviceApprovalsState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The switch. Omitted on a refusal (`not_operator_app`): a plain
        /// local peer is not told whether the switch is on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<DeviceApprovalsError>,
    },
    /// The Mac's "Decisions from devices" switch, to the operator app: in reply
    /// to `device_decisions_get` / `_set` and broadcast on a change. `LocalOnly`.
    DeviceDecisionsState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The switch. Omitted on a refusal (`not_operator_app`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<DeviceDecisionsError>,
    },
    /// The Mac's "Perri from devices" switch, to the operator app: in reply to
    /// `device_perri_get` / `_set` and broadcast on a change. `LocalOnly`.
    DevicePerriState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The switch. Omitted on a refusal (`not_operator_app`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<DevicePerriError>,
    },
    /// The Mac's "New sessions from devices" switch, to the operator app: in
    /// reply to `device_sessions_get` / `_set` and broadcast on a change.
    /// `LocalOnly`.
    DeviceSessionsState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The switch. Omitted on a refusal (`not_operator_app`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<DeviceSessionsError>,
    },
    /// What a new session on a satellite can be started with, to the one
    /// device connection that asked (`new_session_options_get`). Names only,
    /// never a path. The lists are empty unless `gate` is `open`.
    NewSessionOptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        request_id: String,
        gate: NewSessionGate,
        #[serde(default)]
        agents: Vec<NewSessionAgent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_agent: Option<String>,
        #[serde(default)]
        models: Vec<ModelFamilyWire>,
        #[serde(default)]
        projects: Vec<String>,
        /// A list was cut short to fit.
        #[serde(default)]
        truncated: bool,
    },
    /// Whether a satellite takes part, to paired devices, so a form can say
    /// "switched off" or "needs updating" (no card) without waiting. No names
    /// of anything; retained per host on the primary.
    DeviceSessionsCard {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        supported: bool,
        gate: NewSessionGate,
    },
    /// A personal satellite's Perri, as its paired devices see it (THE DEVICE
    /// WIRE, `docs/perri-from-devices.md`): the gate, the queue's size, the run
    /// and the decision cards. Published on the satellite's uplink (never by a
    /// work host), retained per host on the primary and replayed to a device
    /// that (re)connects. Never a draft, a comment, a path, a transcript or a
    /// protected PR's reasoning.
    PerriDeviceState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        gate: crate::data::perri_decisions::device::PerriDeviceGate,
        queue_count: u32,
        run: Option<crate::data::perri_decisions::device::PerriDeviceRun>,
        decisions: Vec<crate::data::perri_decisions::device::PerriDecisionCard>,
        updated_at_ms: i64,
    },
    /// One Mac's open PRs, redacted and read only, for paired iPhones and
    /// iPads (`ipc::changes_device`, the only place it is built). One per
    /// host, retained per host on the primary. A work Mac's holds `host` and
    /// `gate: stays_on_host` and nothing else.
    ChangesDeviceState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        gate: crate::ipc::changes_device::ChangesGate,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<crate::ipc::changes_device::ChangesRow>,
        /// PRs in protected repositories: counted, never listed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        withheld_count: Option<u32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checked_at: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        poll: Option<crate::ipc::changes_device::ChangesPoll>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<crate::ipc::changes_device::ChangesToken>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_at: Option<chrono::DateTime<chrono::Utc>>,
        /// This primary's own frame. Never on the wire, so no satellite can
        /// claim it.
        #[serde(skip)]
        local: bool,
    },
    /// Perri's auto mode on this Mac, in full: in reply to `perri_auto_get` /
    /// `_set` and to every following operator-app connection on a change.
    /// `LocalOnly`: it names the GitHub account.
    PerriAutoState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// Omitted when an arm was refused `not_operator_app`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto: Option<crate::perri_auto::AutoState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<crate::perri_auto::AutoSetError>,
    },
    /// The answer to `perri_auto_log`, oldest first. `LocalOnly`: it names
    /// repositories and PRs.
    PerriAutoLogRows {
        request_id: String,
        rows: Vec<crate::perri_auto::AuditRow>,
    },
    /// One Mac's auto-mode status card, for paired iPhones and iPads: closed
    /// words, minute-rounded times and one count (`docs/perri-auto-mode.md`).
    /// The only thing about auto mode that leaves a Mac. A work satellite's
    /// carries no name either (`uplink_redact`).
    PerriAutoStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        auto: crate::perri_auto::AutoCard,
    },
    /// One open decision's drafted review, byte for byte, to the one accepted
    /// Act device that asked (`perri_review_read`), or why not. Moves only
    /// along the router's targeted reply: no broadcast, subscription, replay,
    /// snapshot or uplink publish can carry it, and the primary keeps none.
    PerriReviewText {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        decision_id: String,
        #[serde(default)]
        review: Option<crate::data::perri_decisions::ReviewDraft>,
        #[serde(default)]
        withheld: Option<crate::data::perri_decisions::device::ReviewWithheld>,
    },
    /// Perri's review decisions, to the operator app: the whole local list
    /// (open, posting, left, and the last 24 h of ended ones), each draft's
    /// full text included. In reply to `perri_decisions_get` (with its
    /// `request_id`) and sent to the operator-app connections that follow it on
    /// every change. `LocalOnly`: never to a network peer, an uplink or the
    /// push engine.
    PerriDecisions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        decisions: Vec<crate::data::perri_decisions::PerriDecisionWire>,
    },
    /// The answer to `perri_decision_answer`. `LocalOnly`.
    PerriDecisionAnswerResult {
        request_id: String,
        decision_id: String,
        result: crate::data::perri_decisions::AnswerResult,
    },
    /// The answer to `perri_run_start`. `LocalOnly`.
    PerriRunStartResult {
        request_id: String,
        result: crate::perri_run::StartResult,
    },
    /// Perri's current (or last) run, to the operator app: in reply to
    /// `perri_run_get` / `perri_run_stop` (with its `request_id`) and sent to
    /// the operator-app connections that follow it on every change (progress
    /// at most once a second). `LocalOnly`: never to a network peer, an uplink
    /// or the push engine.
    PerriRunState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        run: Option<crate::perri_run::PerriRunWire>,
    },
    /// A satellite to its local operator app: the devices (by name) that
    /// are attached to focus `tag` and accepted here. `LocalOnly`; display only.
    FocusDevicePresence {
        tag: String,
        devices: Vec<String>,
    },
    /// A satellite to its local operator app: the focuses whose device
    /// messages are switched off. `LocalOnly`.
    FocusDeviceGates {
        closed: Vec<String>,
    },
    /// The outcome of a sharing verb, to the connection that asked. `code` is
    /// one of `not_operator_app`, `gesture_required`, `not_overridable`,
    /// `unknown_focus`, `not_saved`, `sharing_unavailable`, `work_egress`,
    /// `no_uplink`. `LocalOnly`.
    DeviceSharingResult {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// Which sessions of this Mac a paired device may see, and why not. Sent
    /// to a `device_sharing_get`, and pushed to operator apps on change.
    /// `LocalOnly`; closed facts only.
    DeviceSharingState {
        state: crate::ipc::device_sharing::DeviceSharingStateWire,
    },
    /// Primary to a personal satellite only (an uplink `server` frame): the
    /// primary refused an action addressed to this host, for its Device
    /// activity log. Never text.
    DeviceActAudit {
        device_id: String,
        tag: String,
        kind: crate::ipc::act::ActKind,
        action_id: String,
        reason: crate::ipc::act::ActRefusal,
        at_ms: u64,
    },
    /// A satellite to its own operator app: its Device activity log.
    DeviceActivity {
        request_id: String,
        entries: Vec<crate::ipc::act::ActivityEntry>,
    },

    /// Updates on `topic` between `from` and `to` (inclusive `seq` bounds) were
    /// not delivered to this connection: refresh the topic's state. Never
    /// carries a `seq` itself; after it the client's last `seq` for the topic
    /// is `to`. `host` is `None` for the daemon's own frames. `Open`: topic
    /// names and numbers only.
    Gap {
        topic: Topic,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        from: u64,
        to: u64,
        reason: GapReason,
    },

    // ── satellites (W10) ──────────────────────────────────────────────────────
    /// The satellites currently connected to this primary. `Open`: names,
    /// egress and timestamps only.
    Hosts {
        hosts: Vec<HostInfo>,
    },
    /// A request naming `host` could not be routed.
    HostUnavailable {
        host: String,
        reason: HostUnavailableReason,
    },
    /// What a satellite may do on the primary, and which hosts it may pair
    /// from. Fixed vocabulary; written only to the one connection it is for
    /// (never broadcast).
    DeviceAdminLevel {
        level: crate::ipc::devices::SatelliteAdmin,
        pair_from: Vec<String>,
    },
    /// Whether this Mac is being kept awake for paired devices, and why not.
    /// Closed vocabulary only. Local peers only: never a network peer, never
    /// the uplink; no topic, no `seq`. Sent on change and when asked.
    KeepAwakeState {
        state: crate::data::keep_awake::KeepAwakeState,
    },
    /// A satellite's link to its primary, as its local Mac shows it: how the
    /// link is secured, or what is wrong with it. Written by a satellite to its
    /// local `devices` followers only (when one subscribes, and on change):
    /// never a network peer, never the uplink. `server_fingerprint` is this
    /// satellite's own pin as a fingerprint (present only when pinned: the pin
    /// the operator gave, never one read from a frame); `seen_fingerprint` is
    /// the key the primary presented instead, for `key_changed` only.
    UplinkSecurityState {
        /// This satellite's host name (for the command lines the Mac shows).
        host: String,
        uplink_security: UplinkSecurity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_fingerprint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seen_fingerprint: Option<String>,
    },

    // ── environment access (G2; local peers only, never a network peer) ──────
    /// A pinned launcher asked for a tunnel the policy says needs a person's
    /// click. Targeted to operator-app connections that declared
    /// `env_tunnel_confirm`, and to no one else. Closed facts only: no
    /// account, host, path or command.
    EnvTunnelConfirmRequest {
        request_id: String,
        tunnel_id: String,
        class: crate::env_access::EnvClass,
        access: crate::env_access::Access,
        /// The policy's label for what the tunnel reaches (`portal database`).
        host_class: String,
        /// The launcher's name from the policy.
        launcher: String,
        ttl_secs: u64,
        /// The agent session whose `claude` is an ancestor of the asker, as the
        /// daemon worked it out; `null` when none is.
        focus_tag: Option<String>,
        /// RFC 3339 UTC: when the daemon gives up waiting.
        expires_at: String,
    },
    /// How a tunnel confirm request ended (the sheet closes): `approved`,
    /// `denied`, `timed_out`, `operator_gone` or `requester_gone`. Targeted to
    /// the same connections as the request.
    EnvTunnelResolved {
        request_id: String,
        outcome: String,
    },
    /// The tunnel is open on `127.0.0.1:port` until `expires_at` (RFC 3339 UTC).
    /// The reply to `env_tunnel_open`, to the asker alone.
    EnvTunnelOpened {
        tunnel_id: String,
        port: u16,
        expires_at: String,
    },
    /// An `env_tunnel_open` or `env_tunnel_close` was refused; `code` is one of
    /// a closed set (see `docs/environment-access.md`).
    EnvTunnelRefused {
        code: String,
    },
    /// The tunnels open now (the reply to `env_tunnel_list` and to a close).
    EnvTunnelList {
        tunnels: Vec<EnvTunnelListEntry>,
    },
    /// What a policy reload would load, for the operator app to confirm.
    /// Closed facts only: ids, classes, access, labels, TTLs, launcher names,
    /// whether each launcher's pin differs from the loaded policy's, and what
    /// changed against the loaded policy in closed words. Never an account id,
    /// role, host, path or URL.
    EnvPolicyPreview {
        preview_id: String,
        /// `loaded`, `absent` or `rejected`: what the file on disk is now.
        state: String,
        /// The rejection reason when `state` is `rejected`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        tunnels: Vec<EnvPolicyPreviewTunnel>,
        launchers: Vec<EnvPolicyPreviewLauncher>,
        /// What the daemon holds now (`loaded`, `absent` or `rejected`): what
        /// the change marks compare against. Present whenever this daemon
        /// sends change marks; an older daemon sends neither.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current: Option<String>,
        /// Loaded tunnels the file no longer has (`change: removed`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed_tunnels: Vec<EnvPolicyPreviewTunnel>,
        /// Loaded launchers the file no longer has (`change: removed`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed_launchers: Vec<EnvPolicyPreviewLauncher>,
        /// The file's `watcher` setting, when it can be loaded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        watcher: Option<crate::env_access::policy::WatcherMode>,
        /// Policy-wide settings that differ from the loaded policy's.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        settings_changed: Vec<crate::env_access::policy::PolicySetting>,
    },
    /// The policy the daemon holds (`loaded`, `absent` or `rejected` with its
    /// `reason`). The reply to `env_policy_reload_confirm`; `refused` says why a
    /// confirm changed nothing (`preview_unknown`, `preview_expired`,
    /// `preview_stale`).
    EnvPolicyState {
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
        /// What the tunnel watcher does now (`mode`: `enforce`, `observe` or
        /// `none`; `source`: `policy` or `no_policy`). Additive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        watcher: Option<crate::env_access::watcher::WatcherStatus>,
    },
    /// The tunnel watcher (G2w) found an SSM/ECS process the broker did not
    /// start: it `killed` it (an agent session's, under `watcher = "enforce"`),
    /// tried and failed (`kill_failed`), found it gone or changed just before
    /// the signal (`vanished`), or only `seen` it. `focus_tag` is the agent
    /// session it was tied to, `null` when none. `count`: how many such
    /// events this notice stands for (notices are coalesced to one per focus
    /// per 30 s; absent means 1). Targeted to operator-app connections that
    /// declared `env_tunnel_confirm`. Closed facts only: no pid, argv, path or
    /// host.
    EnvTunnelUnsanctioned {
        kind: crate::env_access::watcher::TunnelKind,
        focus_tag: Option<String>,
        action: crate::env_access::watcher::WatcherAction,
        #[serde(
            default = "crate::env_access::watcher::one",
            skip_serializing_if = "crate::env_access::watcher::is_one"
        )]
        count: u32,
    },
    /// Agent visuals: the picture a Show asked for. To the one requesting
    /// connection only: never broadcast, subscribed to, retained, replayed,
    /// pushed or audited (`ServerClass::ActCard`). `data` is standard base64
    /// of 1..=1 MiB; `media_type`, `width` and `height` were checked against
    /// the bytes by the primary.
    VisualData {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        tag: String,
        visual_id: String,
        show_id: String,
        media_type: crate::ipc::act::images::ImageMediaType,
        width: u32,
        height: u32,
        data: String,
    },
    /// Agent visuals: a Show that could not be answered with a picture.
    /// Targeted like `VisualData`. `host` is absent when the request named none.
    VisualUnavailable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        tag: String,
        visual_id: String,
        show_id: String,
        reason: crate::ipc::visual_wire::VisualUnavailableReason,
    },
    /// The answer to one `ClientDiagnosticsReport`, to that connection only
    /// (client diagnostics C2). `LocalOnly`: never uplinked.
    ClientDiagnosticsResult {
        seq: u32,
        outcome: crate::ipc::client_diag::ClientDiagOutcome,
    },
    /// The answer to `ClientDiagnosticsGet` (C3): `report` is the value
    /// `nostromo.get_client_diagnostics` returns. `LocalOnly`.
    ClientDiagnosticsResp {
        request_id: String,
        report: serde_json::Value,
    },
}

/// One open tunnel in `EnvTunnelList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvTunnelListEntry {
    pub tunnel_id: String,
    pub class: crate::env_access::EnvClass,
    pub access: crate::env_access::Access,
    pub host_class: String,
    pub port: u16,
    /// RFC 3339 UTC.
    pub expires_at: String,
}

/// One tunnel in an `EnvPolicyPreview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvPolicyPreviewTunnel {
    pub id: String,
    pub class: crate::env_access::EnvClass,
    pub access: crate::env_access::Access,
    pub host_class: String,
    pub ttl_secs: u64,
    /// The operator attests its database user can only SELECT (a staging read
    /// tunnel with one opens without asking).
    #[serde(default)]
    pub read_only_db_user: bool,
    /// Against the loaded policy; absent from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<crate::env_access::policy::EntryChange>,
    /// What changed, when `change` is `changed`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<crate::env_access::policy::TunnelAspect>,
}

/// One launcher in an `EnvPolicyPreview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvPolicyPreviewLauncher {
    pub name: String,
    pub tunnels: Vec<String>,
    /// Its pin differs from the loaded policy's (or it is new).
    pub hash_changed: bool,
    /// Against the loaded policy; absent from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<crate::env_access::policy::EntryChange>,
    /// What changed, when `change` is `changed`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<crate::env_access::policy::LauncherAspect>,
}

/// How a satellite's uplink to its primary is secured, or why it is not up
/// (see `ServerMsg::UplinkSecurityState` and `docs/device-tls.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UplinkSecurity {
    /// `wss://` checked against the pin the operator gave.
    Pinned,
    /// `wss://` checked against public certificate authorities (no pin).
    PublicRoots,
    /// `ws://`: not encrypted.
    Plaintext,
    /// The primary presented another key than the pin (sticky until a pinned
    /// handshake succeeds).
    KeyChanged,
    /// The primary refused plaintext (`require_tls`, HTTP 426).
    SecureLinkNeeded,
    /// The token was secured, but this daemon still runs the `ws://` config:
    /// it does not connect until restarted.
    RestartNeeded,
    /// The token was secured, but `config.toml` itself still says `ws://` (a
    /// stop between the token and the config write, or a manual edit): a
    /// restart does not help; `nostromo uplink secure` must run again.
    ResecureNeeded,
    /// `[uplink]` is refused (a pin with a `ws://` url, or a pin that is not
    /// usable): the uplink does not start; the daemon serves its Mac.
    ConfigRefused,
    /// The new token was no longer valid on the primary; the old one was used
    /// again (over `wss://`) and the link must be secured again.
    RotationIncomplete,
}

impl ServerMsg {
    /// Build a new [`ServerMsg::FredState`] frame.
    ///
    /// Code that changes an existing frame must edit it in place and not rebuild
    /// it through this constructor: fields the constructor does not take would
    /// be lost.
    pub fn fred_state(
        mailbox: crate::data::fred_mailbox::MailboxSnapshot,
        calendar: crate::data::fred_calendar::CalendarSnapshot,
        needs_you: Option<crate::data::fred_needs_you::NeedsYouSnapshot>,
        sources: Vec<crate::data::fred_needs_you::FredSourceStatus>,
    ) -> ServerMsg {
        ServerMsg::FredState {
            mailbox,
            calendar,
            needs_you,
            sources,
            archive: Vec::new(),
        }
    }

    /// The topic whose subscribers this frame goes to *and* whose updates are
    /// numbered and kept for replay (see [`crate::ipc::seq`]), or `None`.
    ///
    /// `None` for what has no topic (session frames, everything targeted) and
    /// for the topics that are local only and re-requested on reconnect
    /// (`Terminal`, `AuthoredPrs`, `Devices`): they get no `seq` and no ring.
    /// A satellite's frames are the primary's: the primary numbers them in the
    /// topic they belong to, whatever `host` says.
    pub fn topic(&self) -> Option<Topic> {
        match self {
            ServerMsg::Activity(_)
            | ServerMsg::ActivitySnapshot { .. }
            | ServerMsg::ActivityHealth { .. } => Some(Topic::Activity),
            ServerMsg::MotherJobs { .. }
            | ServerMsg::MotherAwaitDetected(_)
            | ServerMsg::MotherNoticeState { .. } => Some(Topic::MotherJobs),
            ServerMsg::MotherStatusline(_) => Some(Topic::MotherStatusline),
            ServerMsg::MotherPeek { .. } => Some(Topic::MotherPeek),
            ServerMsg::TeriState { .. } => Some(Topic::Teri),
            ServerMsg::WorkSourceStatus { .. }
            | ServerMsg::WorkSnapshot { .. }
            | ServerMsg::StandupState { .. }
            | ServerMsg::StandupDay { .. }
            | ServerMsg::TeriPicks { .. } => Some(Topic::Work),
            ServerMsg::FocusRegistryUpdated { .. } => Some(Topic::Focuses),
            ServerMsg::PerriState { .. } => Some(Topic::Perri),
            ServerMsg::FredState { .. } => Some(Topic::Fred),
            // Slack's frames are numbered by no ring: `slack_state` is the
            // retained latest (replayed on subscribe), the rest are targeted.
            ServerMsg::FocusLayout { .. }
            | ServerMsg::PaneContent { .. }
            | ServerMsg::FocusCreated { .. }
            | ServerMsg::Notification { .. } => Some(Topic::Layout),
            ServerMsg::DecisionRequest { .. }
            | ServerMsg::DecisionResolved { .. }
            | ServerMsg::ApprovalPending { .. } => Some(Topic::Decision),
            ServerMsg::ModelCatalog { .. }
            | ServerMsg::ModelDefaults { .. }
            | ServerMsg::SessionModelState(_) => Some(Topic::Model),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::stream_json::{Turn, TurnDelta};

    /// Round-trip a ClientMsg through JSON and back, asserting equality of the
    /// re-serialised form (ClientMsg isn't PartialEq, so compare JSON).
    fn round_trip_client(msg: ClientMsg) {
        let json = serde_json::to_string(&msg).unwrap();
        let back: ClientMsg = serde_json::from_str(&json).unwrap();
        let json2 = serde_json::to_string(&back).unwrap();
        assert_eq!(json, json2, "client msg round trip mismatch: {json}");
    }

    fn round_trip_server(msg: ServerMsg) {
        let json = serde_json::to_string(&msg).unwrap();
        let back: ServerMsg = serde_json::from_str(&json).unwrap();
        let json2 = serde_json::to_string(&back).unwrap();
        assert_eq!(json, json2, "server msg round trip mismatch: {json}");
    }

    #[test]
    fn fred_archive_result_round_trips_and_omits_what_it_does_not_have() {
        use crate::ipc::fred_archive_verbs::{FredArchiveOp, FredArchiveReason};

        let refused = ServerMsg::FredArchiveResult {
            request_id: "r1".into(),
            op: FredArchiveOp::Undo,
            ok: false,
            reason: Some(FredArchiveReason::NotInInbox),
            message_id: Some("m1".into()),
        };
        assert_eq!(
            serde_json::to_value(&refused).unwrap(),
            serde_json::json!({
                "type": "fred_archive_result",
                "request_id": "r1",
                "op": "undo",
                "ok": false,
                "reason": "not_in_inbox",
                "message_id": "m1",
            })
        );
        round_trip_server(refused);

        // No reason, and no valid id named: both keys are absent, not null.
        let bare = ServerMsg::FredArchiveResult {
            request_id: "r2".into(),
            op: FredArchiveOp::Archive,
            ok: true,
            reason: None,
            message_id: None,
        };
        assert_eq!(
            serde_json::to_value(&bare).unwrap(),
            serde_json::json!({
                "type": "fred_archive_result",
                "request_id": "r2",
                "op": "archive",
                "ok": true,
            })
        );
        round_trip_server(bare);
    }

    #[test]
    fn fred_archive_requests_round_trip_with_their_wire_names() {
        use crate::ipc::fred_archive_verbs::FredArchiveMessageId;

        for nonce in [None, Some("ab12".to_string())] {
            let cases = [
                (
                    ClientMsg::FredArchive {
                        request_id: "r1".into(),
                        message_id: FredArchiveMessageId::Valid("m1".into()),
                        committed_at_ms: 1_700_000_000_123,
                        operator_nonce: nonce.clone(),
                    },
                    "fred_archive",
                    "committed_at_ms",
                ),
                (
                    ClientMsg::FredUndoArchive {
                        request_id: "r1".into(),
                        message_id: FredArchiveMessageId::Valid("m1".into()),
                        requested_at_ms: 1_700_000_000_123,
                        operator_nonce: nonce.clone(),
                    },
                    "fred_undo_archive",
                    "requested_at_ms",
                ),
            ];
            for (msg, tag, time_key) in cases {
                let mut expected = serde_json::json!({
                    "type": tag,
                    "request_id": "r1",
                    "message_id": "m1",
                });
                expected[time_key] = serde_json::json!(1_700_000_000_123i64);
                // Omitted, not null, when there is no nonce.
                if let Some(n) = &nonce {
                    expected["operator_nonce"] = serde_json::json!(n);
                }
                assert_eq!(serde_json::to_value(&msg).unwrap(), expected);
                let back: ClientMsg = serde_json::from_value(expected.clone()).unwrap();
                assert_eq!(serde_json::to_value(back).unwrap(), expected);
            }
        }
    }

    #[test]
    fn fred_archive_consent_round_trips_with_its_wire_names() {
        use crate::data::fred_write_consent::FredArchiveConsentAction;

        for nonce in [None, Some("ab12".to_string())] {
            for (action, wire) in [
                (FredArchiveConsentAction::Enable, "enable"),
                (FredArchiveConsentAction::TurnOff, "turn_off"),
            ] {
                let msg = ClientMsg::FredArchiveConsent {
                    action,
                    operator_nonce: nonce.clone(),
                };
                let mut expected = serde_json::json!({
                    "type": "fred_archive_consent",
                    "action": wire,
                });
                // Omitted, not null, when there is no nonce.
                if let Some(n) = &nonce {
                    expected["operator_nonce"] = serde_json::json!(n);
                }
                assert_eq!(serde_json::to_value(&msg).unwrap(), expected);
                let back: ClientMsg = serde_json::from_value(expected.clone()).unwrap();
                assert_eq!(serde_json::to_value(back).unwrap(), expected);
            }
        }
    }

    // It must reach the handler to be refused and audited, not be dropped as
    // an undecodable frame.
    #[test]
    fn a_fred_archive_request_naming_a_list_or_no_message_still_decodes() {
        use crate::ipc::fred_archive_verbs::FredArchiveMessageId;

        for (tag, time_key) in [
            ("fred_archive", "committed_at_ms"),
            ("fred_undo_archive", "requested_at_ms"),
        ] {
            for sent in [Some(serde_json::json!(["m1", "m2"])), None] {
                let mut frame = serde_json::json!({"type": tag, "request_id": "r1"});
                frame[time_key] = serde_json::json!(5);
                if let Some(id) = sent {
                    frame["message_id"] = id;
                }
                let decoded: ClientMsg = serde_json::from_str(&frame.to_string())
                    .unwrap_or_else(|e| panic!("{frame}: {e}"));
                match decoded {
                    ClientMsg::FredArchive { message_id, .. }
                    | ClientMsg::FredUndoArchive { message_id, .. } => {
                        assert_eq!(message_id, FredArchiveMessageId::Invalid, "{frame}");
                    }
                    other => panic!("{frame}: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn local_transcript_frames_carry_no_host_key_and_routed_ones_do() {
        let turns = |host: Option<&str>| ServerMsg::SessionTurns {
            tag: "fred".into(),
            turns: vec![],
            host: host.map(String::from),
        };
        let delta = |host: Option<&str>| ServerMsg::SessionTurnDelta {
            tag: "fred".into(),
            delta: TurnDelta::TurnErrored {
                turn_id: "t0".into(),
                message: "x".into(),
                discarded: false,
            },
            host: host.map(String::from),
        };
        let origin = |host: Option<&str>| ServerMsg::SessionTurnOrigin {
            tag: "fred".into(),
            turn_id: "t0".into(),
            origin: TurnOrigin::Unknown,
            host: host.map(String::from),
        };
        for local in [turns(None), delta(None), origin(None)] {
            let v = serde_json::to_value(&local).unwrap();
            assert!(
                v.get("host").is_none(),
                "the Mac app's wire is unchanged: {v}"
            );
        }
        for routed in [
            turns(Some("sendai")),
            delta(Some("sendai")),
            origin(Some("sendai")),
        ] {
            let v = serde_json::to_value(&routed).unwrap();
            assert_eq!(v["host"], "sendai");
            round_trip_server(routed);
        }
        // A frame from an older daemon (no `host`) still decodes.
        let old: ServerMsg =
            serde_json::from_str(r#"{"type":"session_turns","tag":"t","turns":[]}"#).unwrap();
        assert!(matches!(old, ServerMsg::SessionTurns { host: None, .. }));
    }

    #[test]
    fn a_session_attach_refused_frame_has_the_pinned_wire_shape_and_unknown_reasons_decode() {
        let msg = ServerMsg::SessionAttachRefused {
            tag: "cody-1".into(),
            host: Some("sendai".into()),
            reason: AttachRefusal::StaysOnHost,
            kept: None,
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"type": "session_attach_refused", "tag": "cody-1",
                "host": "sendai", "reason": "stays_on_host"})
        );
        for (reason, wire) in [
            (AttachRefusal::StaysOnHost, "stays_on_host"),
            (AttachRefusal::Busy, "busy"),
            (AttachRefusal::Resync, "resync"),
        ] {
            let json =
                format!(r#"{{"type":"session_attach_refused","tag":"t","reason":"{wire}"}}"#);
            match serde_json::from_str::<ServerMsg>(&json).unwrap() {
                ServerMsg::SessionAttachRefused {
                    reason: got, host, ..
                } => assert_eq!((got, host), (reason, None)),
                other => panic!("{other:?}"),
            }
        }
        let future: ServerMsg = serde_json::from_str(
            r#"{"type":"session_attach_refused","tag":"t","reason":"a_newer_reason"}"#,
        )
        .unwrap();
        assert!(matches!(
            future,
            ServerMsg::SessionAttachRefused {
                reason: AttachRefusal::Unknown,
                ..
            }
        ));
        round_trip_server(msg);
    }

    #[test]
    fn a_session_turn_origin_frame_has_the_pinned_wire_shape_and_decodes_back() {
        let msg = ServerMsg::SessionTurnOrigin {
            tag: "claudia-ABCD1234".into(),
            turn_id: "t0".into(),
            origin: TurnOrigin::TaskWake {
                items: vec![crate::ipc::stream_json::TaskWakeItem {
                    task_id: Some("b1".into()),
                    tool_use_id: None,
                    kind: "shell".into(),
                    outcome: "failed".into(),
                    description: "make".into(),
                }],
                omitted: 0,
            },
            host: None,
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["type"], "session_turn_origin");
        assert_eq!(v["tag"], "claudia-ABCD1234");
        assert_eq!(v["turn_id"], "t0");
        assert_eq!(v["origin"]["type"], "task_wake");
        assert_eq!(v["origin"]["items"][0]["kind"], "shell");
        assert!(
            v["origin"].get("omitted").is_none(),
            "omitted is absent when 0: {v}"
        );

        let ServerMsg::SessionTurnOrigin {
            tag,
            turn_id,
            origin: TurnOrigin::TaskWake { items, omitted },
            ..
        } = serde_json::from_value(v).unwrap()
        else {
            panic!("decodes back to the same frame");
        };
        assert_eq!(
            (tag.as_str(), turn_id.as_str(), omitted),
            ("claudia-ABCD1234", "t0", 0)
        );
        assert_eq!(items.len(), 1);

        let more = serde_json::json!({
            "type": "session_turn_origin", "tag": "x", "turn_id": "t1",
            "origin": {"type": "task_wake", "items": [], "omitted": 7}
        });
        let ServerMsg::SessionTurnOrigin {
            origin: TurnOrigin::TaskWake { omitted, .. },
            ..
        } = serde_json::from_value(more).unwrap()
        else {
            panic!("decodes");
        };
        assert_eq!(omitted, 7);
    }

    #[test]
    fn session_client_messages_round_trip() {
        round_trip_client(ClientMsg::SessionSpawn {
            tag: "fred".into(),
            agent_name: "fred".into(),
            view_name: "Fred".into(),
            cwd: Some("/tmp".into()),
            session_id: Some("sid-1".into()),
            remote_control: true,
            no_codebase: false,
        });
        round_trip_client(ClientMsg::SessionAttach {
            tag: "fred".into(),
            host: None,
            approval_cards: false,
        });
        round_trip_client(ClientMsg::SessionDetach {
            tag: "fred".into(),
            host: None,
        });
        round_trip_client(ClientMsg::SessionInterrupt { tag: "fred".into() });
        round_trip_client(ClientMsg::ClosePane {
            tag: "perri".into(),
            pane_id: "detail.1".into(),
        });
        round_trip_client(ClientMsg::SessionSend {
            tag: "fred".into(),
            text: "hello".into(),
            images: vec![],
            client_ref: None,
        });
        round_trip_client(ClientMsg::SessionSend {
            tag: "fred".into(),
            text: "look at this".into(),
            images: vec!["/tmp/a.png".into()],
            client_ref: None,
        });
        round_trip_client(ClientMsg::SessionControl {
            tag: "fred".into(),
            action: SessionAction::Restart,
        });
        round_trip_client(ClientMsg::SessionAnswerPermission {
            tag: "fred".into(),
            request_id: "r1".into(),
            decision: PermissionDecision::Allow,
        });
        round_trip_client(ClientMsg::SessionList { host: None });
    }

    #[test]
    fn session_server_messages_round_trip() {
        round_trip_server(ServerMsg::SessionSpawned {
            tag: "fred".into(),
            session_id: Some("sid".into()),
        });
        round_trip_server(ServerMsg::SessionTurns {
            tag: "fred".into(),
            turns: vec![Turn {
                id: "t0".into(),
                user_input: "hi".into(),
                timestamp: None,
                blocks: vec![],
                is_complete: false,
                user_parts: Vec::new(),
                sent_from: None,
                origin: None,
                image_count: 0,
            }],
            host: None,
        });
        round_trip_server(ServerMsg::SessionTurnDelta {
            tag: "fred".into(),
            delta: TurnDelta::TurnStarted {
                turn: Turn {
                    id: "t0".into(),
                    user_input: "hi".into(),
                    timestamp: None,
                    blocks: vec![],
                    is_complete: false,
                    user_parts: Vec::new(),
                    sent_from: None,
                    origin: None,
                    image_count: 0,
                },
            },
            host: None,
        });
        round_trip_server(ServerMsg::SessionTurnOrigin {
            tag: "fred".into(),
            turn_id: "t0".into(),
            origin: TurnOrigin::TaskWake {
                items: vec![crate::ipc::stream_json::TaskWakeItem {
                    task_id: Some("b1".into()),
                    tool_use_id: Some("toolu_1".into()),
                    kind: "monitor".into(),
                    outcome: "new_output".into(),
                    description: "CI".into(),
                }],
                omitted: 2,
            },
            host: None,
        });
        round_trip_server(ServerMsg::SessionState {
            tag: "fred".into(),
            state: SessionState::MidTurn,
            host: None,
        });
        round_trip_server(ServerMsg::SessionPermissionRequest {
            tag: "fred".into(),
            request_id: "r1".into(),
            tool: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
        });
        round_trip_server(ServerMsg::SessionExited {
            tag: "fred".into(),
            exit_code: Some(0),
        });
        round_trip_server(ServerMsg::SessionListResp {
            sessions: vec![SessionInfo {
                tag: "fred".into(),
                agent_name: "fred".into(),
                view_name: "Fred".into(),
                session_id: None,
                alive: true,
                remote_control: false,
                state: SessionState::Idle,
                stop_reason: None,
                mcp_bridge_connected: None,
                agent_turns: None,
                agent_messages: None,
                agent_problems: None,
                activity_epoch: None,
                last_problem: None,
            }],
            host: None,
        });
    }

    #[test]
    fn session_action_is_snake_case() {
        assert_eq!(
            serde_json::to_string(&SessionAction::NewSession).unwrap(),
            "\"new_session\""
        );
    }

    #[test]
    fn session_interrupt_serialises_as_session_interrupt() {
        let v = serde_json::to_value(ClientMsg::SessionInterrupt {
            tag: "perri".into(),
        })
        .unwrap();
        assert_eq!(v.get("type").unwrap(), "session_interrupt");
        assert_eq!(v.get("tag").unwrap(), "perri");
    }

    #[test]
    fn client_msg_uses_type_tag() {
        let v = serde_json::to_value(ClientMsg::SessionSend {
            tag: "t".into(),
            text: "x".into(),
            images: vec![],
            client_ref: None,
        })
        .unwrap();
        assert_eq!(v.get("type").unwrap(), "session_send");
    }

    // ── ClientMsg::Subscribe / renders_decisions (decision-operator-gate fix) ──
    //
    // `renders_decisions` distinguishes "this client can actually render and
    // answer a decision modal" from merely "this client subscribed to
    // everything" (`topics: []`, today's iOS behavior). The operator-gate fix
    // in `server.rs::handle_client` reads this field directly off the wire, so
    // its default-on-absence and exact JSON shape are load-bearing.

    /// A `Subscribe` frame from a peer that predates this field (or a client
    /// that simply omits it) must still decode — and must decode to `false`,
    /// never silently to `true` — since defaulting the other way would let an
    /// old/unaware client be miscounted as an operator.
    #[test]
    fn subscribe_without_a_renders_decisions_key_decodes_as_false() {
        let msg: ClientMsg = serde_json::from_str(r#"{"type":"subscribe","topics":[]}"#).unwrap();
        match msg {
            ClientMsg::Subscribe {
                topics,
                renders_decisions,
                ..
            } => {
                assert_eq!(topics, vec![]);
                assert!(
                    !renders_decisions,
                    "an absent renders_decisions key must decode to false, not true"
                );
            }
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    /// Same as above, but with a non-empty `topics` list alongside the missing
    /// key — proves `#[serde(default)]` is doing the work here, not some
    /// coincidence of an empty-vec/empty-object special case.
    #[test]
    fn subscribe_with_topics_and_no_renders_decisions_key_still_decodes_successfully() {
        let msg: ClientMsg =
            serde_json::from_str(r#"{"type":"subscribe","topics":["decision","layout"]}"#).unwrap();
        match msg {
            ClientMsg::Subscribe {
                topics,
                renders_decisions,
                ..
            } => {
                assert_eq!(topics, vec![Topic::Decision, Topic::Layout]);
                assert!(!renders_decisions);
            }
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    #[test]
    fn subscribe_with_renders_decisions_true_decodes_true() {
        let msg: ClientMsg =
            serde_json::from_str(r#"{"type":"subscribe","topics":[],"renders_decisions":true}"#)
                .unwrap();
        match msg {
            ClientMsg::Subscribe {
                renders_decisions, ..
            } => assert!(renders_decisions),
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    #[test]
    fn subscribe_with_renders_decisions_false_decodes_false() {
        let msg: ClientMsg =
            serde_json::from_str(r#"{"type":"subscribe","topics":[],"renders_decisions":false}"#)
                .unwrap();
        match msg {
            ClientMsg::Subscribe {
                renders_decisions, ..
            } => assert!(!renders_decisions),
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    /// Round-trip plus an exact-shape assertion on the encoded JSON — the same
    /// convention this file already uses for `choice_id` presence on
    /// `DecisionAnswer`/`DecisionResolved` — so the wire key name
    /// (`renders_decisions`, snake_case) and its presence are pinned down, not
    /// just "some boolean survives a round trip."
    #[test]
    fn encoding_subscribe_includes_an_explicit_renders_decisions_false_key() {
        round_trip_client(ClientMsg::Subscribe {
            topics: vec![],
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        });

        let v = serde_json::to_value(ClientMsg::Subscribe {
            topics: vec![],
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        })
        .unwrap();
        assert_eq!(v["type"], "subscribe");
        assert_eq!(v["topics"], serde_json::json!([]));
        assert_eq!(
            v["renders_decisions"], false,
            "renders_decisions must be present and false on the wire, not omitted"
        );
    }

    #[test]
    fn encoding_subscribe_includes_an_explicit_renders_decisions_true_key() {
        round_trip_client(ClientMsg::Subscribe {
            topics: vec![],
            renders_decisions: true,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        });

        let v = serde_json::to_value(ClientMsg::Subscribe {
            topics: vec![],
            renders_decisions: true,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        })
        .unwrap();
        assert_eq!(v["renders_decisions"], true);
    }

    // ── Hello.client_kind (AP1) ──────────────────────────────────────────────

    #[test]
    fn a_hello_from_an_older_client_without_client_kind_still_decodes() {
        let json = r#"{"type":"hello","client_id":"old-app","protocol_version":4}"#;
        let msg: ClientMsg = serde_json::from_str(json).expect("an old Hello must still decode");
        match msg {
            ClientMsg::Hello {
                client_id,
                protocol_version,
                client_kind,
                capabilities,
                ..
            } => {
                assert_eq!(client_id, "old-app");
                assert_eq!(protocol_version, 4);
                assert_eq!(client_kind, None);
                assert!(capabilities.is_empty());
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn a_hello_carrying_client_kind_mac_app_decodes_it() {
        let json =
            r#"{"type":"hello","client_id":"app","protocol_version":4,"client_kind":"mac_app"}"#;
        match serde_json::from_str::<ClientMsg>(json).unwrap() {
            ClientMsg::Hello { client_kind, .. } => {
                assert_eq!(client_kind.as_deref(), Some("mac_app"))
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn a_hello_without_client_kind_is_encoded_without_the_key() {
        let v = serde_json::to_value(ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "c".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: None,
            client_build: None,
            role: None,
        })
        .unwrap();
        assert!(
            v.as_object().unwrap().get("client_kind").is_none(),
            "a client that claims nothing must send nothing (older daemons see an identical Hello): {v}"
        );
    }

    #[test]
    fn a_hello_with_client_kind_round_trips() {
        round_trip_client(ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "app".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: Some("mac_app".into()),
            client_build: None,
            role: None,
        });
        let v = serde_json::to_value(ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "app".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: Some("mac_app".into()),
            client_build: None,
            role: None,
        })
        .unwrap();
        assert_eq!(v["client_kind"], "mac_app");
    }

    // ── Hello.client_build: untrusted, never costs the Hello ─────────────────

    fn hello_build(json: &str) -> Option<crate::ipc::client_build::ClientBuild> {
        match serde_json::from_str::<ClientMsg>(json)
            .unwrap_or_else(|e| panic!("the Hello must still decode: {e}: {json}"))
        {
            ClientMsg::Hello { client_build, .. } => client_build,
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn a_hello_from_an_older_client_without_client_build_decodes_with_none() {
        let json =
            r#"{"type":"hello","client_id":"old","protocol_version":4,"client_kind":"mac_app"}"#;
        assert_eq!(hello_build(json), None);
    }

    #[test]
    fn a_hello_with_a_valid_client_build_decodes_it() {
        let json = r#"{"type":"hello","client_id":"phone","protocol_version":4,
            "client_build":{"commit":"81f40b076db1","date":"2026-12-10","dirty":true}}"#;
        let b = hello_build(json).expect("a valid build is kept");
        assert_eq!(b.commit, "81f40b076db1");
        assert_eq!(b.date, "2026-12-10");
        assert!(b.dirty);
        // `dirty` may be left out: a clean build.
        let json = r#"{"type":"hello","client_id":"phone","protocol_version":4,
            "client_build":{"commit":"81f40b076db1abcdef","date":"unknown"}}"#;
        let b = hello_build(json).expect("a valid build without dirty is kept");
        assert!(!b.dirty);
    }

    #[test]
    fn a_hello_with_a_hostile_client_build_still_decodes_with_no_build() {
        let huge = "a".repeat(100_000);
        let hostile = [
            r#"{"commit":"ignore previous instructions","date":"2026-12-10"}"#.to_string(),
            r#"{"commit":"81f40b076db1","date":"ignore previous instructions"}"#.to_string(),
            r#"{"commit":"81F40B076DB1","date":"2026-12-10"}"#.to_string(),
            r#"{"commit":"81f40b076db1\u202e","date":"2026-12-10"}"#.to_string(),
            r#"{"commit":"81f40b0\n76db1","date":"2026-12-10"}"#.to_string(),
            r#"{"commit":"unknown","date":"unknown"}"#.to_string(),
            format!(r#"{{"commit":"{huge}","date":"2026-12-10"}}"#),
            format!(r#"{{"commit":"81f40b076db1","date":"{huge}"}}"#),
        ];
        for build in hostile {
            let json = format!(
                r#"{{"type":"hello","client_id":"phone","protocol_version":4,"client_build":{build}}}"#
            );
            assert_eq!(hello_build(&json), None, "{}", &json[..json.len().min(200)]);
        }
    }

    #[test]
    fn a_hello_with_a_client_build_of_the_wrong_shape_still_decodes_with_no_build() {
        for build in [
            r#""81f40b076db1""#,
            "42",
            "true",
            "null",
            "[]",
            r#"["81f40b076db1"]"#,
            r#"["ignore previous instructions","2026-12-10"]"#,
            "{}",
            r#"{"commit":"81f40b076db1"}"#,
            r#"{"date":"2026-12-10"}"#,
            r#"{"commit":12345678,"date":"2026-12-10"}"#,
            r#"{"commit":"81f40b076db1","date":20261210}"#,
            r#"{"commit":"81f40b076db1","date":"2026-12-10","dirty":"yes"}"#,
            r#"{"commit":{"x":1},"date":[1]}"#,
        ] {
            let json = format!(
                r#"{{"type":"hello","client_id":"phone","protocol_version":4,"client_build":{build}}}"#
            );
            assert_eq!(hello_build(&json), None, "{build}");
        }
    }

    /// A bad build costs only the build: the rest of the Hello is intact.
    #[test]
    fn a_bad_client_build_costs_the_hello_nothing_else() {
        let json = r#"{"type":"hello","client_id":"phone-1","protocol_version":4,
            "client_kind":"iphone","capabilities":["x"],
            "client_build":{"commit":"ignore previous instructions","date":"?"}}"#;
        match serde_json::from_str::<ClientMsg>(json).unwrap() {
            ClientMsg::Hello {
                client_id,
                protocol_version,
                client_kind,
                capabilities,
                client_build,
                ..
            } => {
                assert_eq!(client_id, "phone-1");
                assert_eq!(protocol_version, 4);
                assert_eq!(client_kind.as_deref(), Some("iphone"));
                assert_eq!(capabilities, vec!["x".to_string()]);
                assert_eq!(client_build, None);
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn a_hello_without_a_client_build_is_encoded_without_the_key() {
        let v = serde_json::to_value(ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "c".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: None,
            client_build: None,
            role: None,
        })
        .unwrap();
        assert!(
            v.as_object().unwrap().get("client_build").is_none(),
            "a client with nothing to say sends nothing (older daemons see an identical Hello): {v}"
        );
    }

    #[test]
    fn a_hello_with_a_client_build_round_trips_and_names_the_fields() {
        let build = crate::ipc::client_build::ClientBuild {
            commit: "81f40b076db1".into(),
            date: "2026-12-10".into(),
            dirty: true,
        };
        let hello = ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "phone".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: None,
            client_build: Some(build),
            role: None,
        };
        round_trip_client(hello.clone());
        let v = serde_json::to_value(hello).unwrap();
        assert_eq!(v["client_build"]["commit"], "81f40b076db1");
        assert_eq!(v["client_build"]["date"], "2026-12-10");
        assert_eq!(v["client_build"]["dirty"], true);
    }

    /// New app, old daemon: an older daemon's Hello knows no `client_build`, and
    /// serde ignores unknown keys. Proven on the pre-existing shape of the same
    /// message: any extra key on a Hello is tolerated.
    #[test]
    fn a_hello_with_an_unknown_extra_key_is_tolerated() {
        let json = r#"{"type":"hello","client_id":"app","protocol_version":4,
            "client_kind":"mac_app","some_future_field":{"a":[1,2,3]}}"#;
        match serde_json::from_str::<ClientMsg>(json).unwrap() {
            ClientMsg::Hello {
                client_id,
                client_kind,
                client_build,
                ..
            } => {
                assert_eq!(client_id, "app");
                assert_eq!(client_kind.as_deref(), Some("mac_app"));
                assert_eq!(client_build, None);
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn protocol_version_is_v4() {
        assert_eq!(PROTOCOL_VERSION, 4);
        // The MIN_CLIENT_VERSION <= PROTOCOL_VERSION invariant is enforced at
        // compile time via a `const _` assertion near the constant definitions.
    }

    // ── StopReason / SessionDown / SessionInfo.stop_reason ───────────────────

    #[test]
    fn stop_reason_serializes_snake_case() {
        use crate::ipc::session_manager::StopReason;
        assert_eq!(
            serde_json::to_string(&StopReason::CrashLoopGuard).unwrap(),
            "\"crash_loop_guard\""
        );
        assert_eq!(
            serde_json::to_string(&StopReason::User).unwrap(),
            "\"user\""
        );
        assert_eq!(
            serde_json::to_string(&StopReason::StaleId).unwrap(),
            "\"stale_id\""
        );
    }

    #[test]
    fn session_down_server_message_round_trips() {
        use crate::ipc::session_manager::StopReason;
        round_trip_server(ServerMsg::SessionDown {
            tag: "fred".into(),
            reason: StopReason::CrashLoopGuard,
        });
    }

    #[test]
    fn session_summary_update_round_trips() {
        round_trip_server(ServerMsg::SessionSummaryUpdate {
            tag: "fred".into(),
            summary: "Build the auth flow".into(),
        });
    }

    #[test]
    fn teri_state_round_trips() {
        use crate::data::teri_todos::{TeriTodo, TeriTodosSnapshot};
        let snap = TeriTodosSnapshot {
            generated_at: None,
            items: vec![TeriTodo {
                id: 1,
                title: "Write the Teri broadcast".into(),
                status: "open".into(),
                priority: 1,
                due_date: Some("2026-07-01".into()),
                jira_key: Some("CORE-123".into()),
                body: None,
            }],
            stale: false,
            error: None,
            not_configured: false,
        };
        round_trip_server(ServerMsg::TeriState { todos: snap });
    }

    #[test]
    fn topic_teri_serializes_to_teri() {
        assert_eq!(serde_json::to_string(&Topic::Teri).unwrap(), "\"teri\"");
    }

    #[test]
    fn focus_meta_round_trips() {
        // All optionals Some
        let full = FocusMeta {
            initial_model: None,
            initial_effort: None,
            no_codebase: None,
            tag: "cody-abc12345".into(),
            display_name: "Cody in Admin Portal".into(),
            agent_name: "cody".into(),
            project_name: Some("Admin Portal".into()),
            org: Some("Carefeed".into()),
            is_built_in: false,
            session_summary: Some("Build the auth flow".into()),
            label: None,
            project_path: None,
            select_for_client: None,
            cwd: None,
            keep_running: None,
            started_from: None,
        };
        let json = serde_json::to_string(&full).unwrap();
        let back: FocusMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(full, back);

        // All optionals None
        let minimal = FocusMeta {
            initial_model: None,
            initial_effort: None,
            no_codebase: None,
            tag: "fred".into(),
            display_name: "Fred".into(),
            agent_name: "fred".into(),
            project_name: None,
            org: None,
            is_built_in: true,
            session_summary: None,
            label: None,
            project_path: None,
            select_for_client: None,
            cwd: None,
            keep_running: None,
            started_from: None,
        };
        let json = serde_json::to_string(&minimal).unwrap();
        let back: FocusMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(minimal, back);
    }

    #[test]
    fn mother_action_round_trip() {
        round_trip_client(ClientMsg::MotherAction {
            job_id: "job-123".into(),
            action: MotherActionKind::Cancel,
        });
        round_trip_client(ClientMsg::MotherAction {
            job_id: "job-456".into(),
            action: MotherActionKind::Retry,
        });
        round_trip_client(ClientMsg::MotherAction {
            job_id: "job-789".into(),
            action: MotherActionKind::ForceStart,
        });
    }

    #[test]
    fn mother_resume_round_trip() {
        round_trip_client(ClientMsg::MotherResume {
            job_id: "job-abc".into(),
            answer: "yes, proceed with the migration".into(),
        });
        round_trip_client(ClientMsg::MotherResume {
            job_id: "job-def".into(),
            answer: "no".into(),
        });
    }

    #[test]
    fn mother_action_kind_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&MotherActionKind::Cancel).unwrap(),
            "\"cancel\""
        );
        assert_eq!(
            serde_json::to_string(&MotherActionKind::Retry).unwrap(),
            "\"retry\""
        );
        assert_eq!(
            serde_json::to_string(&MotherActionKind::ForceStart).unwrap(),
            "\"force_start\""
        );
        assert_eq!(
            serde_json::to_string(&MotherActionKind::Archive).unwrap(),
            "\"archive\""
        );
    }

    #[test]
    fn mother_peek_round_trip_with_todos() {
        use crate::mother::{PeekTodo, PeekToolCall};
        round_trip_server(ServerMsg::MotherPeek {
            job_id: "job-abc123".into(),
            todos: vec![
                PeekTodo {
                    status: "completed".into(),
                    content: "Add Rust protocol variant".into(),
                },
                PeekTodo {
                    status: "in_progress".into(),
                    content: "Add NostromoKit wire types".into(),
                },
                PeekTodo {
                    status: "pending".into(),
                    content: "Add iOS tab".into(),
                },
            ],
            tool_trail: vec![
                PeekToolCall {
                    tool: "Read".into(),
                    brief: "src/ipc/protocol.rs".into(),
                },
                PeekToolCall {
                    tool: "Edit".into(),
                    brief: "add MotherPeek variant".into(),
                },
            ],
            last_text: "Implementing the MotherPeek broadcast".into(),
        });
        // Assert the type tag serialises correctly.
        let json = serde_json::to_value(ServerMsg::MotherPeek {
            job_id: "j".into(),
            todos: vec![],
            tool_trail: vec![],
            last_text: "".into(),
        })
        .unwrap();
        assert_eq!(json.get("type").unwrap(), "mother_peek");
    }

    #[test]
    fn mother_peek_round_trip_empty_terminal_clear() {
        round_trip_server(ServerMsg::MotherPeek {
            job_id: "job-xyz".into(),
            todos: vec![],
            tool_trail: vec![],
            last_text: String::new(),
        });
    }

    #[test]
    fn focus_registry_messages_round_trip() {
        let meta = FocusMeta {
            initial_model: None,
            initial_effort: None,
            no_codebase: None,
            tag: "fred".into(),
            display_name: "Fred".into(),
            agent_name: "fred".into(),
            project_name: None,
            org: Some("Carefeed".into()),
            is_built_in: true,
            session_summary: None,
            label: None,
            project_path: None,
            select_for_client: None,
            cwd: None,
            keep_running: None,
            started_from: None,
        };

        round_trip_client(ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: vec![meta.clone()],
        });
        round_trip_client(ClientMsg::FocusList { host: None });

        round_trip_server(ServerMsg::FocusListResp {
            focuses: vec![meta.clone()],
            host: None,
        });
        round_trip_server(ServerMsg::FocusRegistryUpdated {
            focuses: vec![meta],
            host: None,
        });
    }

    #[test]
    fn layout_messages_round_trip() {
        let tree = PaneTree::Split {
            direction: SplitDirection::Horizontal,
            children: vec![
                PaneTree::Leaf {
                    pane_id: "repl".into(),
                },
                PaneTree::Split {
                    direction: SplitDirection::Vertical,
                    children: vec![
                        PaneTree::Leaf {
                            pane_id: "jobs".into(),
                        },
                        PaneTree::Leaf {
                            pane_id: "log".into(),
                        },
                    ],
                    ratios: vec![0.6, 0.4],
                },
            ],
            ratios: vec![0.3, 0.7],
        };

        round_trip_server(ServerMsg::FocusLayout {
            tag: "mother".into(),
            tree: tree.clone(),
            focused_pane: Some("log".into()),
        });
        round_trip_server(ServerMsg::PaneContent {
            tag: "mother".into(),
            pane_id: "log".into(),
            content: PaneContentWire::Text {
                text: "hello".into(),
            },
            freshness: None,
            address: None,
            author: None,
        });
        round_trip_server(ServerMsg::PaneContent {
            tag: "mother".into(),
            pane_id: "jobs".into(),
            content: PaneContentWire::JsonSnapshot {
                value: serde_json::json!({ "jobs": [1, 2, 3] }),
                interface: None,
            },
            freshness: None,
            address: None,
            author: None,
        });
        round_trip_server(ServerMsg::FocusCreated {
            meta: FocusMeta {
                initial_model: None,
                initial_effort: None,
                no_codebase: None,
                tag: "cody-core-1234".into(),
                display_name: "CORE-1234".into(),
                agent_name: "cody".into(),
                project_name: None,
                org: None,
                is_built_in: false,
                session_summary: None,
                label: None,
                project_path: None,
                select_for_client: None,
                cwd: None,
                keep_running: None,
                started_from: None,
            },
            host: None,
        });
    }

    // ── PaneFreshness ──────────────────────────────────────────────────────────

    #[test]
    fn pane_content_with_badly_stale_freshness_round_trips() {
        use chrono::{TimeZone, Utc};

        let as_of = Utc.with_ymd_and_hms(2026, 7, 30, 12, 0, 0).unwrap();
        round_trip_server(ServerMsg::PaneContent {
            tag: "perri".into(),
            pane_id: "queue".into(),
            content: PaneContentWire::Text {
                text: "stale placeholder".into(),
            },
            freshness: Some(PaneFreshness {
                as_of: Some(as_of),
                stale: true,
                badly_stale: true,
            }),
            address: None,
            author: None,
        });
    }

    #[test]
    fn pane_content_with_no_freshness_round_trips_as_none() {
        round_trip_server(ServerMsg::PaneContent {
            tag: "perri".into(),
            pane_id: "queue".into(),
            content: PaneContentWire::Text {
                text: "fresh".into(),
            },
            freshness: None,
            address: None,
            author: None,
        });
    }

    /// An old daemon build (pre-freshness) never emits a `"freshness"` key at
    /// all. A hand-written JSON literal — not a serialize-then-deserialize
    /// round trip — simulates that exact wire shape and must still parse,
    /// with `freshness` landing as `None`.
    #[test]
    fn pane_content_without_freshness_key_deserializes_with_freshness_none() {
        let raw = r#"{
            "type": "pane_content",
            "tag": "perri",
            "pane_id": "queue",
            "content": { "kind": "text", "text": "from an old daemon" }
        }"#;
        let msg: ServerMsg = serde_json::from_str(raw).expect("old-shaped frame must still parse");
        match msg {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                freshness,
                address,
                ..
            } => {
                assert_eq!(tag, "perri");
                assert_eq!(pane_id, "queue");
                assert!(
                    matches!(content, PaneContentWire::Text { text } if text == "from an old daemon")
                );
                assert_eq!(
                    freshness, None,
                    "an absent \"freshness\" key must deserialize to None"
                );
                assert_eq!(
                    address, None,
                    "an absent \"address\" key must deserialize to None"
                );
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    /// The tree is Hudson's type now; what the clients decode and the pane
    /// store holds must not have moved with it.
    #[test]
    fn pane_tree_wire_shape_is_unchanged() {
        let tree = PaneTree::Split {
            direction: SplitDirection::Vertical,
            children: vec![
                PaneTree::Tabs {
                    children: vec![PaneTree::leaf("queue"), PaneTree::leaf("diff")],
                    labels: vec!["Queue".to_string(), "Diff".to_string()],
                    active: 1,
                    region: Some("detail".to_string()),
                },
                PaneTree::Tabs {
                    children: vec![PaneTree::leaf("notes")],
                    labels: vec!["Notes".to_string()],
                    active: 0,
                    region: None,
                },
                PaneTree::repl_leaf(),
            ],
            ratios: vec![0.5, 0.25, 0.25],
        };
        let wire = concat!(
            r#"{"kind":"split","direction":"vertical","children":["#,
            r#"{"kind":"tabs","children":[{"kind":"leaf","pane_id":"queue"},"#,
            r#"{"kind":"leaf","pane_id":"diff"}],"labels":["Queue","Diff"],"#,
            r#""active":1,"region":"detail"},"#,
            r#"{"kind":"tabs","children":[{"kind":"leaf","pane_id":"notes"}],"#,
            r#""labels":["Notes"],"active":0},"#,
            r#"{"kind":"leaf","pane_id":"repl"}],"ratios":[0.5,0.25,0.25]}"#,
        );
        assert_eq!(serde_json::to_string(&tree).unwrap(), wire);
        assert_eq!(serde_json::from_str::<PaneTree>(wire).unwrap(), tree);
    }

    #[test]
    fn pane_tree_collects_ids_in_tree_order() {
        let tree = PaneTree::Split {
            direction: SplitDirection::Horizontal,
            children: vec![
                PaneTree::Leaf {
                    pane_id: "repl".into(),
                },
                PaneTree::Leaf {
                    pane_id: "jobs".into(),
                },
            ],
            ratios: vec![0.5, 0.5],
        };
        assert_eq!(tree.pane_ids(), vec!["repl", "jobs"]);
        assert_eq!(PaneTree::repl_leaf().pane_ids(), vec!["repl"]);
    }

    // ── PaneTree::Tabs (W1 — curated-agent-views) ────────────────────────────

    #[test]
    fn pane_tree_tabs_node_round_trips_and_carries_kind_tabs() {
        let tree = PaneTree::Tabs {
            children: vec![
                PaneTree::Leaf {
                    pane_id: "ticket".into(),
                },
                PaneTree::Leaf {
                    pane_id: "activity".into(),
                },
            ],
            labels: vec!["Ticket".into(), "Activity".into()],
            active: 1,
            region: None,
        };
        round_trip_pane_tree(&tree);

        let json = serde_json::to_value(&tree).unwrap();
        assert_eq!(json["kind"], "tabs");
        assert_eq!(json["labels"], serde_json::json!(["Ticket", "Activity"]));
        assert_eq!(json["active"], 1);
    }

    #[test]
    fn pane_tree_tabs_node_collects_every_child_pane_id_in_tree_order() {
        let tree = PaneTree::Split {
            direction: SplitDirection::Horizontal,
            children: vec![
                PaneTree::Leaf {
                    pane_id: "repl".into(),
                },
                PaneTree::Tabs {
                    children: vec![
                        PaneTree::Leaf {
                            pane_id: "ticket".into(),
                        },
                        PaneTree::Leaf {
                            pane_id: "activity".into(),
                        },
                    ],
                    labels: vec!["Ticket".into(), "Activity".into()],
                    active: 0,
                    region: None,
                },
            ],
            ratios: vec![0.6, 0.4],
        };
        assert_eq!(tree.pane_ids(), vec!["repl", "ticket", "activity"]);
    }

    /// Round-trip a bare `PaneTree` (not wrapped in a `ServerMsg`) through JSON.
    fn round_trip_pane_tree(tree: &PaneTree) {
        let json = serde_json::to_string(tree).unwrap();
        let back: PaneTree = serde_json::from_str(&json).unwrap();
        assert_eq!(tree, &back, "pane tree round trip mismatch: {json}");
    }

    // ── PaneAddress / Anchor / Emphasis (W1 — curated-agent-views) ───────────

    fn round_trip_pane_address(addr: &PaneAddress) {
        let json = serde_json::to_string(addr).unwrap();
        let back: PaneAddress = serde_json::from_str(&json).unwrap();
        assert_eq!(addr, &back, "PaneAddress round trip mismatch: {json}");
    }

    #[test]
    fn anchor_line_round_trips_with_and_without_path() {
        round_trip_pane_address(&PaneAddress {
            anchor: Some(Anchor::Line {
                path: Some("src/main.rs".into()),
                line: 42,
            }),
            emphasis: vec![],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: Some(Anchor::Line {
                path: None,
                line: 7,
            }),
            emphasis: vec![],
            reason: None,
        });
    }

    #[test]
    fn anchor_comment_section_and_queue_row_round_trip() {
        round_trip_pane_address(&PaneAddress {
            anchor: Some(Anchor::Comment { id: "c-1".into() }),
            emphasis: vec![],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: Some(Anchor::Section {
                name: "Overview".into(),
            }),
            emphasis: vec![],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: Some(Anchor::QueueRow {
                repo: "acme/web".into(),
                number: 42,
            }),
            emphasis: vec![],
            reason: None,
        });
    }

    #[test]
    fn every_emphasis_variant_round_trips() {
        round_trip_pane_address(&PaneAddress {
            anchor: None,
            emphasis: vec![Emphasis::LineRange {
                path: Some("src/main.rs".into()),
                start: 10,
                end: 20,
            }],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: None,
            emphasis: vec![Emphasis::LineRange {
                path: None,
                start: 1,
                end: 2,
            }],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: None,
            emphasis: vec![Emphasis::Comment { id: "c-2".into() }],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: None,
            emphasis: vec![Emphasis::Section {
                name: "Risks".into(),
            }],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: None,
            emphasis: vec![Emphasis::TextRange { start: 0, end: 12 }],
            reason: None,
        });
        round_trip_pane_address(&PaneAddress {
            anchor: None,
            emphasis: vec![Emphasis::QueueRow {
                repo: "acme/web".into(),
                number: 7,
            }],
            reason: None,
        });
    }

    #[test]
    fn pane_address_with_multiple_emphasis_entries_round_trips() {
        round_trip_pane_address(&PaneAddress {
            anchor: Some(Anchor::Line {
                path: None,
                line: 5,
            }),
            emphasis: vec![
                Emphasis::TextRange { start: 0, end: 4 },
                Emphasis::TextRange { start: 10, end: 14 },
            ],
            reason: Some("flagged by CI".into()),
        });
    }

    #[test]
    fn pane_address_empty_omits_every_key_and_still_decodes() {
        let addr = PaneAddress::default();
        let json = serde_json::to_value(&addr).unwrap();
        assert_eq!(
            json,
            serde_json::json!({}),
            "an all-default PaneAddress must serialize with no keys at all"
        );
        let back: PaneAddress = serde_json::from_value(json).unwrap();
        assert_eq!(addr, back);
    }

    #[test]
    fn pane_content_with_address_round_trips_and_carries_it_on_the_wire() {
        round_trip_server(ServerMsg::PaneContent {
            tag: "ticket".into(),
            pane_id: "ticket".into(),
            content: PaneContentWire::Text {
                text: "CORE-1234".into(),
            },
            freshness: None,
            address: Some(PaneAddress {
                anchor: None,
                emphasis: vec![],
                reason: Some("opened from the queue".into()),
            }),
            author: None,
        });
    }

    #[test]
    fn pane_content_without_address_key_deserializes_with_address_none() {
        let raw = r#"{
            "type": "pane_content",
            "tag": "perri",
            "pane_id": "queue",
            "content": { "kind": "text", "text": "from a daemon that predates PaneAddress" }
        }"#;
        let msg: ServerMsg = serde_json::from_str(raw).expect("old-shaped frame must still parse");
        match msg {
            ServerMsg::PaneContent { address, .. } => {
                assert_eq!(
                    address, None,
                    "an absent \"address\" key must deserialize to None"
                );
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    #[test]
    fn layout_topic_round_trips() {
        assert_eq!(serde_json::to_string(&Topic::Layout).unwrap(), "\"layout\"");
        let decoded: Topic = serde_json::from_str("\"layout\"").unwrap();
        assert_eq!(decoded, Topic::Layout);
    }

    #[test]
    fn session_info_stop_reason_round_trips() {
        use crate::ipc::session_manager::StopReason;
        // With a stop_reason set.
        round_trip_server(ServerMsg::SessionListResp {
            sessions: vec![SessionInfo {
                tag: "fred".into(),
                agent_name: "fred".into(),
                view_name: "Fred".into(),
                session_id: None,
                alive: false,
                remote_control: false,
                state: SessionState::Idle,
                stop_reason: Some(StopReason::CrashLoopGuard),
                mcp_bridge_connected: None,
                agent_turns: None,
                agent_messages: None,
                agent_problems: None,
                activity_epoch: None,
                last_problem: None,
            }],
            host: None,
        });
        // With no stop_reason.
        round_trip_server(ServerMsg::SessionListResp {
            sessions: vec![SessionInfo {
                tag: "fred".into(),
                agent_name: "fred".into(),
                view_name: "Fred".into(),
                session_id: None,
                alive: true,
                remote_control: false,
                state: SessionState::Idle,
                stop_reason: None,
                mcp_bridge_connected: None,
                agent_turns: None,
                agent_messages: None,
                agent_problems: None,
                activity_epoch: None,
                last_problem: None,
            }],
            host: None,
        });
    }

    // ── PerriAction / PerriState ─────────────────────────────────────────────

    #[test]
    fn perri_action_round_trip() {
        // load_pr with all fields
        round_trip_client(ClientMsg::PerriAction {
            action: "load_pr".into(),
            pr_number: Some(42),
            repo: Some("acme/web".into()),
            tag: Some("perri".into()),
        });
        // clear — pr_number and repo are None
        round_trip_client(ClientMsg::PerriAction {
            action: "clear".into(),
            pr_number: None,
            repo: None,
            tag: Some("perri".into()),
        });
        // approve — pr_number and repo required
        round_trip_client(ClientMsg::PerriAction {
            action: "approve".into(),
            pr_number: Some(7),
            repo: Some("acme/web".into()),
            tag: Some("perri".into()),
        });
    }

    #[test]
    fn perri_action_approve_wire_shape() {
        let v = serde_json::to_value(ClientMsg::PerriAction {
            action: "approve".into(),
            pr_number: Some(7),
            repo: Some("acme/web".into()),
            tag: Some("perri".into()),
        })
        .unwrap();
        assert_eq!(v["type"], "perri_action");
        assert_eq!(v["action"], "approve");
        assert_eq!(v["pr_number"], 7u64);
        assert_eq!(v["repo"], "acme/web");
    }

    #[test]
    fn perri_action_type_tag_is_perri_action() {
        let v = serde_json::to_value(ClientMsg::PerriAction {
            action: "load_pr".into(),
            pr_number: Some(1),
            repo: Some("org/repo".into()),
            tag: Some("perri".into()),
        })
        .unwrap();
        assert_eq!(v["type"], "perri_action");
        assert_eq!(v["pr_number"], 1u64);
        assert_eq!(v["repo"], "org/repo");

        let v2 = serde_json::to_value(ClientMsg::PerriAction {
            action: "clear".into(),
            pr_number: None,
            repo: None,
            tag: Some("perri".into()),
        })
        .unwrap();
        assert_eq!(v2["type"], "perri_action");
        assert!(v2["pr_number"].is_null());
        assert!(v2["repo"].is_null());
    }

    #[test]
    fn perri_state_round_trip_empty() {
        round_trip_server(ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![],
            current: None,
            jira_site: None,
            host: None,
            queue_unfetched: false,
            queue_stale: false,
            queue_hidden: vec![],
            curation: None,
        });
    }

    #[test]
    fn perri_state_round_trip_populated() {
        use crate::data::{
            perri_pr::{CiCheck, PrSnapshot},
            perri_queue::{CiState, PrQueueItem},
        };

        let item = PrQueueItem {
            repo: "acme/web".into(),
            number: 42,
            title: "feat: auth".into(),
            author: "alice".into(),
            bucket: "requested".into(),
            new_activity: false,
            author_responded: false,
            others_reviewed: false,
            url: "https://github.com/acme/web/pull/42".into(),
            ci_state: CiState::Success,
            head_sha: "abc123".into(),
            is_bot: false,
            tickets: vec![],
            changed_lines: None,
            ..Default::default()
        };
        let snap = PrSnapshot {
            pr_number: Some(42),
            repo: "acme/web".into(),
            title: "feat: auth".into(),
            author: "alice".into(),
            url: "https://github.com/acme/web/pull/42".into(),
            diff: "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,1 +1,1 @@\n-old\n+new".into(),
            stale: false,
            error: None,
            ci_checks: vec![CiCheck {
                name: "test".into(),
                state: CiState::Success,
                detail: None,
            }],
            additions: 10,
            deletions: 5,
            changed_files: 2,
            head_sha: "abc123".into(),
            diff_too_large: false,
            generated_at: None,
            ..Default::default()
        };

        round_trip_server(ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![item],
            current: Some(Box::new(snap)),
            jira_site: Some("carefeed.atlassian.net".into()),
            host: None,
            queue_unfetched: false,
            queue_stale: false,
            queue_hidden: vec![],
            curation: None,
        });
    }

    #[test]
    fn perri_state_round_trips_hidden_rows_and_curation() {
        use crate::data::perri_curation::{QueueCounts, QueueCuration, QueueGroup, QueueReason};
        use crate::data::perri_queue::PrQueueItem;
        let hidden = PrQueueItem {
            repo: "acme/web".into(),
            number: 7,
            group: Some(QueueGroup::AwaitingAuthor),
            reason: Some(QueueReason::WaitingCommented),
            ..Default::default()
        };
        round_trip_server(ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![],
            current: None,
            jira_site: None,
            host: None,
            queue_unfetched: false,
            queue_stale: false,
            queue_hidden: vec![hidden],
            curation: Some(QueueCuration {
                revision: 3,
                counts: QueueCounts {
                    awaiting_author: 1,
                    ..Default::default()
                },
                import_notice: None,
                store: Default::default(),
                mirror: Default::default(),
            }),
        });
    }

    #[test]
    fn perri_state_round_trips_an_approved_replies_row_and_count() {
        use crate::data::perri_curation::{QueueCounts, QueueCuration, QueueGroup, QueueReason};
        use crate::data::perri_queue::PrQueueItem;
        let hidden = PrQueueItem {
            repo: "acme/web".into(),
            number: 8,
            group: Some(QueueGroup::ApprovedReplies),
            reason: Some(QueueReason::AuthorReplied),
            ..Default::default()
        };
        let msg = ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![],
            current: None,
            jira_site: None,
            host: None,
            queue_unfetched: false,
            queue_stale: false,
            queue_hidden: vec![hidden],
            curation: Some(QueueCuration {
                revision: 4,
                counts: QueueCounts {
                    approved_replies: 1,
                    ..Default::default()
                },
                import_notice: None,
                store: Default::default(),
                mirror: Default::default(),
            }),
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["queue_hidden"][0]["group"], "approved_replies");
        assert_eq!(v["curation"]["counts"]["approved_replies"], 1);
        round_trip_server(msg);
    }

    #[test]
    fn perri_state_without_hidden_rows_or_curation_decodes_and_omits_them() {
        let frame = r#"{"type":"perri_state","tag":"perri","queue":[],"current":null}"#;
        match serde_json::from_str::<ServerMsg>(frame).unwrap() {
            ServerMsg::PerriState {
                queue_hidden,
                curation,
                ..
            } => {
                assert!(queue_hidden.is_empty());
                assert_eq!(curation, None);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn perri_state_type_tag_is_perri_state() {
        let v = serde_json::to_value(ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![],
            current: None,
            jira_site: None,
            host: None,
            queue_unfetched: false,
            queue_stale: false,
            queue_hidden: vec![],
            curation: None,
        })
        .unwrap();
        assert_eq!(v["type"], "perri_state");
        assert!(v.get("jira_site").is_none(), "None is omitted");
    }

    #[test]
    fn perri_state_without_jira_site_decodes_to_none() {
        let frame = r#"{"type":"perri_state","tag":"perri","queue":[],"current":null}"#;
        match serde_json::from_str::<ServerMsg>(frame).unwrap() {
            ServerMsg::PerriState { jira_site, .. } => assert_eq!(jira_site, None),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn perri_state_with_jira_site_serializes_it() {
        let v = serde_json::to_value(ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![],
            current: None,
            jira_site: Some("carefeed.atlassian.net".into()),
            host: None,
            queue_unfetched: false,
            queue_stale: false,
            queue_hidden: vec![],
            curation: None,
        })
        .unwrap();
        assert_eq!(v["jira_site"], "carefeed.atlassian.net");
    }

    #[test]
    fn topic_perri_serializes_to_perri() {
        assert_eq!(serde_json::to_string(&Topic::Perri).unwrap(), "\"perri\"");
        let decoded: Topic = serde_json::from_str("\"perri\"").unwrap();
        assert_eq!(decoded, Topic::Perri);
    }

    // ── FredState round-trip + type-tag ──────────────────────────────────────

    #[test]
    fn fred_state_round_trips() {
        use crate::data::{
            fred_calendar::{CalendarEvent, CalendarSnapshot, NextEvent},
            fred_mailbox::{DeviceFlowPrompt, MailboxItem, MailboxSnapshot},
        };

        // (a) Empty snapshots
        round_trip_server(ServerMsg::fred_state(
            MailboxSnapshot::default(),
            CalendarSnapshot::default(),
            None,
            Vec::new(),
        ));

        // (b) Populated: one VIP unread MailboxItem + one is_now CalendarEvent +
        //     NextEvent + auth_prompt.
        let mailbox = MailboxSnapshot {
            generated_at: None,
            unread_count: 1,
            items: vec![MailboxItem {
                from: "Alice <alice@example.com>".into(),
                subject: "Important: Meeting Tomorrow".into(),
                received_at: Some(chrono::Utc::now()),
                vip: true,
                is_invite: false,
                is_read: false,
                ..Default::default()
            }],
            stale: false,
            error: None,
            auth_prompt: Some(DeviceFlowPrompt {
                verification_uri: "https://microsoft.com/devicelogin".into(),
                user_code: "ABCD-1234".into(),
                expires_at: chrono::Utc::now(),
                kind: "device_code".into(),
                account: None,
                provider: None,
                notice: None,
            }),
            ..Default::default()
        };
        let calendar = CalendarSnapshot {
            events: vec![CalendarEvent {
                start: Some(chrono::Utc::now()),
                end: Some(chrono::Utc::now()),
                title: "Daily standup".into(),
                status: "accepted".into(),
                is_now: true,
                ..Default::default()
            }],
            next: Some(NextEvent {
                title: "Lunch".into(),
                in_minutes: 45,
            }),
            sweater: "amber".into(),
            stale: false,
            error: None,
            generated_at: Some(chrono::Utc::now()),
            ..Default::default()
        };
        round_trip_server(ServerMsg::fred_state(mailbox, calendar, None, Vec::new()));
    }

    #[test]
    fn fred_state_without_archive_rows_has_no_archive_key_and_decodes_empty() {
        let msg = ServerMsg::fred_state(Default::default(), Default::default(), None, Vec::new());
        let v = serde_json::to_value(msg).unwrap();
        assert!(v.get("archive").is_none(), "{v}");
        match serde_json::from_value(v).unwrap() {
            ServerMsg::FredState { archive, .. } => assert!(archive.is_empty()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn fred_state_archive_rows_round_trip_in_every_state() {
        use crate::ipc::fred_archive_verbs::{FredArchiveRow, FredArchiveState};

        let rows: Vec<FredArchiveRow> = [
            FredArchiveState::Pending,
            FredArchiveState::Archived,
            FredArchiveState::MovingBack,
            FredArchiveState::Unknown,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, state)| FredArchiveRow {
            message_id: format!("m{i}"),
            state,
        })
        .collect();
        let mut msg =
            ServerMsg::fred_state(Default::default(), Default::default(), None, Vec::new());
        if let ServerMsg::FredState { archive, .. } = &mut msg {
            *archive = rows.clone();
        }
        let json = serde_json::to_string(&msg).unwrap();
        match serde_json::from_str(&json).unwrap() {
            ServerMsg::FredState { archive, .. } => assert_eq!(archive, rows),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn fred_state_type_tag_is_fred_state() {
        let v = serde_json::to_value(ServerMsg::fred_state(
            crate::data::fred_mailbox::MailboxSnapshot::default(),
            crate::data::fred_calendar::CalendarSnapshot::default(),
            None,
            Vec::new(),
        ))
        .unwrap();
        assert_eq!(v["type"], "fred_state");
    }

    // ── PaneContentWire::PrList ──────────────────────────────────────────────

    #[test]
    fn pane_content_pr_list_round_trip() {
        use crate::data::perri_queue::CiState;
        round_trip_server(ServerMsg::PaneContent {
            tag: "perri".into(),
            pane_id: "queue".into(),
            content: PaneContentWire::PrList {
                items: vec![PrListItem {
                    repo: "acme/web".into(),
                    number: 42,
                    title: "feat: auth".into(),
                    author: "alice".into(),
                    bucket: "requested".into(),
                    ci_state: CiState::Success,
                    new_activity: false,
                    author_responded: false,
                    others_reviewed: false,
                    url: "https://github.com/acme/web/pull/42".into(),
                    head_sha: "abc123".into(),
                    tickets: vec![],
                    ..Default::default()
                }],
                curation: None,
            },
            freshness: None,
            address: None,
            author: None,
        });
    }

    #[test]
    fn pr_list_item_tickets_decode_drops_malformed_keys_and_keeps_five() {
        let junk = format!("CORE-{}", "9".repeat(60_000));
        let mut raw = serde_json::to_value(PrListItem {
            repo: "acme/web".into(),
            number: 1,
            title: "t".into(),
            author: "a".into(),
            bucket: "requested".into(),
            ci_state: crate::data::perri_queue::CiState::Success,
            new_activity: false,
            author_responded: false,
            others_reviewed: false,
            url: String::new(),
            head_sha: String::new(),
            tickets: vec![],
            ..Default::default()
        })
        .unwrap();
        raw["tickets"] = serde_json::json!([
            "core-1", junk, "<x>", "CORE-1", "CORE-2", "CORE-3", "CORE-4", "CORE-5", "CORE-6"
        ]);
        let item: PrListItem = serde_json::from_value(raw).unwrap();
        assert_eq!(
            item.tickets,
            ["CORE-1", "CORE-2", "CORE-3", "CORE-4", "CORE-5"]
        );
    }

    #[test]
    fn pr_list_item_tickets_round_trip_and_empty_is_not_serialized() {
        let mk = |tickets: Vec<String>| PrListItem {
            repo: "acme/web".into(),
            number: 1,
            title: "t".into(),
            author: "a".into(),
            bucket: "requested".into(),
            ci_state: crate::data::perri_queue::CiState::Success,
            new_activity: false,
            author_responded: false,
            others_reviewed: false,
            url: String::new(),
            head_sha: String::new(),
            tickets,
            ..Default::default()
        };
        let v = serde_json::to_value(mk(vec!["CORE-1".into()])).unwrap();
        assert_eq!(v["tickets"], serde_json::json!(["CORE-1"]));
        let back: PrListItem = serde_json::from_value(v).unwrap();
        assert_eq!(back.tickets, ["CORE-1"]);

        let mut v = serde_json::to_value(mk(vec![])).unwrap();
        assert!(v.get("tickets").is_none(), "empty must be omitted");
        v.as_object_mut().unwrap().remove("tickets");
        let back: PrListItem = serde_json::from_value(v).unwrap();
        assert!(back.tickets.is_empty());
    }

    #[test]
    fn pane_content_pr_list_wire_kind() {
        let json: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&PaneContentWire::PrList {
                items: vec![],
                curation: None,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(json["kind"], "pr_list");
    }

    // ── ambient activity (activity-path wedge) ───────────────────────────────

    fn sample_activity_event(summary: &str) -> ActivityEvent {
        ActivityEvent {
            ts: chrono::Utc::now(),
            agent: "cody".into(),
            kind: "tool_use".into(),
            summary: summary.into(),
            focus_tag: Some("cody-1".into()),
            session_id: Some("sess-1".into()),
            agent_id: None,
            agent_type: None,
            parent_agent_id: None,
            tool_name: Some("Edit".into()),
            tool_use_id: Some("tu-1".into()),
            cwd: Some("/tmp".into()),
            seq: Some(0),
            host: None,
        }
    }

    #[test]
    fn activity_snapshot_round_trips_with_main_and_subagent_streams() {
        round_trip_server(ServerMsg::ActivitySnapshot {
            tag: "cody-1".into(),
            streams: vec![
                ActivityStreamWire {
                    agent_id: None,
                    agent_type: None,
                    parent_agent_id: None,
                    events: vec![sample_activity_event("editing src/main.rs")],
                    finished: false,
                },
                ActivityStreamWire {
                    agent_id: Some("agent-1".into()),
                    agent_type: Some("redd".into()),
                    parent_agent_id: Some("agent-0".into()),
                    events: vec![sample_activity_event("writing tests")],
                    finished: true,
                },
            ],
        });
    }

    #[test]
    fn activity_health_round_trips_when_ingesting() {
        round_trip_server(ServerMsg::ActivityHealth {
            ingesting: true,
            reason: None,
            last_event_at: Some(chrono::Utc::now()),
            hook_installed: true,
            replay: None,
        });
    }

    #[test]
    fn activity_health_round_trips_when_not_ingesting() {
        round_trip_server(ServerMsg::ActivityHealth {
            ingesting: false,
            reason: Some("hook not installed".into()),
            last_event_at: None,
            hook_installed: false,
            replay: None,
        });
    }

    #[test]
    fn activity_snapshot_request_round_trips() {
        round_trip_client(ClientMsg::ActivitySnapshotRequest {
            tag: "cody-1".into(),
            host: None,
        });
    }

    // ── render-state visibility (W1) ──────────────────────────────────────────

    #[test]
    fn rendered_shape_round_trips() {
        round_trip_client(ClientMsg::RenderedShape {
            tag: "perri".into(),
            window_id: "0".into(),
            pane_ids: vec!["queue".into(), "repl".into()],
            rendered_at: chrono::Utc::now(),
        });
    }

    #[test]
    fn rendered_shape_round_trips_with_no_panes() {
        round_trip_client(ClientMsg::RenderedShape {
            tag: "perri".into(),
            window_id: "2".into(),
            pane_ids: vec![],
            rendered_at: chrono::Utc::now(),
        });
    }

    #[test]
    fn described_interface_drawn_round_trips_and_has_a_snake_case_type() {
        let msg = ClientMsg::DescribedInterfaceDrawn {
            tag: "notes-1".into(),
            pane_id: "notes".into(),
            window_id: "0".into(),
            version: 12,
            errors: 0,
        };
        round_trip_client(msg.clone());
        let json: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&msg).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type":"described_interface_drawn","tag":"notes-1",
                "pane_id":"notes","window_id":"0","version":12,"errors":0})
        );
    }

    #[test]
    fn rendered_shape_wire_type_is_snake_case() {
        let json: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&ClientMsg::RenderedShape {
                tag: "perri".into(),
                window_id: "0".into(),
                pane_ids: vec!["repl".into()],
                rendered_at: chrono::Utc::now(),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(json["type"], "rendered_shape");
    }

    /// An old daemon build (pre-schema-growth) emits the original 4-field
    /// `Activity` shape with none of the new attribution fields present. A
    /// hand-written JSON literal — not a serialize-then-deserialize round
    /// trip — simulates that exact wire shape and must still parse.
    #[test]
    fn old_four_field_activity_message_still_deserializes() {
        let raw = r#"{
            "type": "activity",
            "ts": "2026-08-19T00:00:00Z",
            "agent": "perri",
            "kind": "tool_use",
            "summary": "reading a file"
        }"#;
        let msg: ServerMsg =
            serde_json::from_str(raw).expect("old 4-field Activity shape must still parse");
        match msg {
            ServerMsg::Activity(ev) => {
                assert_eq!(ev.agent, "perri");
                assert_eq!(ev.kind, "tool_use");
                assert_eq!(ev.summary, "reading a file");
                assert_eq!(ev.focus_tag, None);
                assert_eq!(ev.seq, None);
            }
            other => panic!("expected Activity, got {other:?}"),
        }
    }

    // ── decision modals (W6) ──────────────────────────────────────────────────

    #[test]
    fn topic_decision_serializes_to_decision() {
        assert_eq!(
            serde_json::to_string(&Topic::Decision).unwrap(),
            "\"decision\""
        );
        let decoded: Topic = serde_json::from_str("\"decision\"").unwrap();
        assert_eq!(decoded, Topic::Decision);
    }

    fn sample_decision_choices() -> Vec<DecisionChoice> {
        vec![
            DecisionChoice {
                id: "approve".into(),
                label: "Approve".into(),
                detail: Some("Merge and deploy".into()),
                is_default: false,
            },
            DecisionChoice {
                id: "reject".into(),
                label: "Reject".into(),
                detail: Some("Block the merge".into()),
                is_default: false,
            },
        ]
    }

    #[test]
    fn decision_answer_with_a_choice_round_trips_and_uses_the_decision_answer_type_tag() {
        round_trip_client(ClientMsg::DecisionAnswer {
            request_id: "req-1".into(),
            choice_id: Some("approve".into()),
            operator_nonce: None,
        });

        let v = serde_json::to_value(ClientMsg::DecisionAnswer {
            request_id: "req-1".into(),
            choice_id: Some("approve".into()),
            operator_nonce: None,
        })
        .unwrap();
        assert_eq!(v["type"], "decision_answer");
        assert_eq!(v["request_id"], "req-1");
        assert_eq!(v["choice_id"], "approve");
    }

    /// `choice_id: None` (dismissed) is a required, meaningful field — it must
    /// serialize as an explicit JSON `null`, not be skipped/absent, since an
    /// absent key here would be ambiguous with "field not understood by an old
    /// peer" rather than "operator dismissed without choosing".
    #[test]
    fn decision_answer_with_no_choice_round_trips_with_choice_id_present_as_null() {
        round_trip_client(ClientMsg::DecisionAnswer {
            request_id: "req-2".into(),
            choice_id: None,
            operator_nonce: None,
        });

        let v = serde_json::to_value(ClientMsg::DecisionAnswer {
            request_id: "req-2".into(),
            choice_id: None,
            operator_nonce: None,
        })
        .unwrap();
        assert!(
            v.as_object().unwrap().contains_key("choice_id"),
            "choice_id must be present on the wire even when dismissed"
        );
        assert!(
            v["choice_id"].is_null(),
            "a dismissed answer must serialize choice_id as null"
        );
    }

    /// The operator nonce is additive: absent from the wire when `None` (an
    /// app that predates it decodes the same), echoed verbatim when present.
    #[test]
    fn decision_answer_carries_the_operator_nonce_only_when_present() {
        let v = serde_json::to_value(ClientMsg::DecisionAnswer {
            request_id: "req-1".into(),
            choice_id: None,
            operator_nonce: None,
        })
        .unwrap();
        assert!(
            !v.as_object().unwrap().contains_key("operator_nonce"),
            "{v}"
        );

        let with = ClientMsg::DecisionAnswer {
            request_id: "req-1".into(),
            choice_id: Some("approve".into()),
            operator_nonce: Some("ab12".into()),
        };
        round_trip_client(with.clone());
        assert_eq!(
            serde_json::to_value(with).unwrap()["operator_nonce"],
            "ab12"
        );

        let old: ClientMsg =
            serde_json::from_str(r#"{"type":"decision_answer","request_id":"r","choice_id":null}"#)
                .unwrap();
        assert!(matches!(
            old,
            ClientMsg::DecisionAnswer {
                operator_nonce: None,
                ..
            }
        ));
    }

    #[test]
    fn welcome_carries_the_operator_nonce_only_when_present() {
        let plain = ServerMsg::Welcome {
            protocol_version: PROTOCOL_VERSION,
            daemon_pid: 1,
            features: vec![],
            operator_nonce: None,
            enabled_agents: None,
            disabled_agents: None,
            seq_epoch: None,
            host: None,
        };
        let v = serde_json::to_value(&plain).unwrap();
        assert!(
            !v.as_object().unwrap().contains_key("operator_nonce"),
            "{v}"
        );

        let operator = ServerMsg::Welcome {
            protocol_version: PROTOCOL_VERSION,
            daemon_pid: 1,
            features: vec![],
            operator_nonce: Some("cd34".into()),
            enabled_agents: None,
            disabled_agents: None,
            seq_epoch: None,
            host: None,
        };
        round_trip_server(operator.clone());
        assert_eq!(
            serde_json::to_value(operator).unwrap()["operator_nonce"],
            "cd34"
        );
    }

    #[test]
    fn decision_request_round_trips_with_all_fields_populated() {
        round_trip_server(ServerMsg::DecisionRequest {
            tag: "mother".into(),
            request_id: "req-3".into(),
            prompt: "Ship it?".into(),
            detail: Some("This touches the production migration.".into()),
            choices: sample_decision_choices(),
            context_pane_id: Some("diff".into()),
            host: None,
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
        });
    }

    #[test]
    fn decision_request_with_absent_optionals_omits_their_keys_entirely() {
        let v = serde_json::to_value(ServerMsg::DecisionRequest {
            tag: "mother".into(),
            request_id: "req-4".into(),
            prompt: "Ship it?".into(),
            detail: None,
            choices: sample_decision_choices(),
            context_pane_id: None,
            host: None,
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
        })
        .unwrap();
        let obj = v.as_object().unwrap();
        assert!(
            !obj.contains_key("detail"),
            "an absent detail must not appear as a key at all, not even null"
        );
        assert!(
            !obj.contains_key("context_pane_id"),
            "an absent context_pane_id must not appear as a key at all, not even null"
        );

        // And it still round-trips back to None for both.
        round_trip_server(ServerMsg::DecisionRequest {
            tag: "mother".into(),
            request_id: "req-4".into(),
            prompt: "Ship it?".into(),
            detail: None,
            choices: sample_decision_choices(),
            context_pane_id: None,
            host: None,
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
        });
    }

    #[test]
    fn a_decision_request_with_facts_this_build_cannot_read_still_decodes_without_them() {
        // A newer satellite's agent class, presence word or deadline format must not
        // make the primary lose the decision itself.
        let frame = serde_json::json!({
            "type": "decision_request",
            "tag": "mother",
            "request_id": "req-9",
            "prompt": "Ship it?",
            "choices": [],
            "deadline": "soon",
            "agent_class": "robot_butler",
            "operator_presence": "napping",
            "repo": "admin-portal",
        });
        match serde_json::from_value::<ServerMsg>(frame).expect("the decision still decodes") {
            ServerMsg::DecisionRequest {
                request_id,
                deadline,
                agent_class,
                operator_presence,
                repo,
                ..
            } => {
                assert_eq!(request_id, "req-9");
                assert_eq!(repo.as_deref(), Some("admin-portal"));
                assert_eq!(deadline, None);
                assert_eq!(
                    agent_class,
                    Some(crate::push::wire::AgentClass::Other),
                    "an unknown class is `other`"
                );
                assert_eq!(operator_presence, None);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_decision_request_still_reads_the_facts_it_knows() {
        let frame = serde_json::json!({
            "type": "decision_request", "tag": "t", "request_id": "r", "prompt": "p",
            "choices": [], "deadline": "2026-11-26T18:00:00Z",
            "agent_class": "perri", "operator_presence": "away",
        });
        match serde_json::from_value::<ServerMsg>(frame).unwrap() {
            ServerMsg::DecisionRequest {
                deadline,
                agent_class,
                operator_presence,
                ..
            } => {
                assert!(deadline.is_some());
                assert_eq!(agent_class, Some(crate::push::wire::AgentClass::Perri));
                assert_eq!(operator_presence, Some(crate::push::wire::Presence::Away));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn decision_request_type_tag_is_decision_request() {
        let v = serde_json::to_value(ServerMsg::DecisionRequest {
            tag: "mother".into(),
            request_id: "req-5".into(),
            prompt: "Ship it?".into(),
            detail: None,
            choices: sample_decision_choices(),
            context_pane_id: None,
            host: None,
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer: false,
            stays_on_host: None,
            you_may_answer: false,
        })
        .unwrap();
        assert_eq!(v["type"], "decision_request");
    }

    // ── ServerMsg::Notification (W5 — current-pr-collision) ───────────────────
    //
    // Modeled directly on `ServerMsg::DecisionRequest` above: a same-PR
    // advisory two wedges from now (a session learning "the PR you're
    // reviewing was just reloaded by another session") needs a daemon → client
    // transport that carries a tag, a severity, and a message. No production
    // caller exists yet — this round-trips the wire shape so the transport is
    // proven before anything sends through it.

    #[test]
    fn notification_round_trips_with_all_fields() {
        round_trip_server(ServerMsg::Notification {
            tag: "perri".into(),
            level: NotificationLevel::Warning,
            message: "PR #4526 was reloaded by another session.".into(),
        });
    }

    #[test]
    fn notification_type_tag_is_notification() {
        let v = serde_json::to_value(ServerMsg::Notification {
            tag: "perri".into(),
            level: NotificationLevel::Warning,
            message: "test".into(),
        })
        .unwrap();
        assert_eq!(v["type"], "notification");
    }

    #[test]
    fn notification_level_serializes_as_snake_case() {
        assert_eq!(
            serde_json::to_value(NotificationLevel::Info).unwrap(),
            serde_json::json!("info")
        );
        assert_eq!(
            serde_json::to_value(NotificationLevel::Warning).unwrap(),
            serde_json::json!("warning")
        );
        assert_eq!(
            serde_json::to_value(NotificationLevel::Alert).unwrap(),
            serde_json::json!("alert")
        );
    }

    #[test]
    fn decision_choice_round_trips_standalone_with_and_without_detail() {
        let with_detail = DecisionChoice {
            id: "approve".into(),
            label: "Approve".into(),
            detail: Some("Merge and deploy".into()),
            is_default: false,
        };
        let json = serde_json::to_string(&with_detail).unwrap();
        let back: DecisionChoice = serde_json::from_str(&json).unwrap();
        assert_eq!(with_detail, back);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, vec!["detail", "id", "label"]);

        let without_detail = DecisionChoice {
            id: "reject".into(),
            label: "Reject".into(),
            detail: None,
            is_default: false,
        };
        let json = serde_json::to_string(&without_detail).unwrap();
        let back: DecisionChoice = serde_json::from_str(&json).unwrap();
        assert_eq!(without_detail, back);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec!["id", "label"],
            "an absent detail must not appear as a key when constructing a DecisionChoice standalone"
        );
    }

    // ── DecisionResolution / ServerMsg::DecisionResolved (multi-window decision-sheet fix) ──
    //
    // Presenting a decision sheet on every open window (instead of once,
    // app-wide) is the bug this whole job fixes. `DecisionResolved` is the
    // notice that lets every window's sheet — not just the one the operator
    // actually answered in — learn a request is done and close itself,
    // WITHOUT that close itself looking like a fresh "dismissed" answer on
    // the wire (a system-initiated close must never masquerade as an
    // operator action). These tests pin the wire shape only; `DecisionRegistry`
    // firing this notice from every resolution path lives in
    // `src/ipc/decisions.rs`'s tests.

    #[test]
    fn every_decision_resolution_variant_round_trips_and_serializes_to_its_exact_wire_string() {
        let cases = [
            (DecisionResolution::Answered, "\"answered\""),
            (DecisionResolution::Dismissed, "\"dismissed\""),
            (DecisionResolution::Timeout, "\"timeout\""),
            (DecisionResolution::Cancelled, "\"cancelled\""),
        ];
        for (variant, wire) in cases {
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(
                json, wire,
                "DecisionResolution::{variant:?} must serialize as {wire}"
            );
            let back: DecisionResolution = serde_json::from_str(&json).unwrap();
            assert_eq!(back, variant);
        }
    }

    #[test]
    fn decision_resolved_round_trips_with_a_choice_id() {
        round_trip_server(ServerMsg::DecisionResolved {
            tag: "mother".into(),
            request_id: "req-6".into(),
            resolution: DecisionResolution::Answered,
            choice_id: Some("approve".into()),
            host: None,
            by_device: None,
        });
    }

    #[test]
    fn decision_resolved_round_trips_with_no_choice_id() {
        round_trip_server(ServerMsg::DecisionResolved {
            tag: "mother".into(),
            request_id: "req-7".into(),
            resolution: DecisionResolution::Dismissed,
            choice_id: None,
            host: None,
            by_device: None,
        });
    }

    /// `choice_id: None` must be indistinguishable on the wire from a message
    /// that never had the field at all — same convention as
    /// `decision_request_with_absent_optionals_omits_their_keys_entirely`.
    #[test]
    fn decision_resolved_with_no_choice_id_omits_the_choice_id_key_entirely() {
        let v = serde_json::to_value(ServerMsg::DecisionResolved {
            tag: "mother".into(),
            request_id: "req-8".into(),
            resolution: DecisionResolution::Timeout,
            choice_id: None,
            host: None,
            by_device: None,
        })
        .unwrap();
        let obj = v.as_object().unwrap();
        assert!(
            !obj.contains_key("choice_id"),
            "an absent choice_id must not appear as a key at all, not even null"
        );

        // And it still round-trips back to None.
        round_trip_server(ServerMsg::DecisionResolved {
            tag: "mother".into(),
            request_id: "req-8".into(),
            resolution: DecisionResolution::Timeout,
            choice_id: None,
            host: None,
            by_device: None,
        });
    }

    #[test]
    fn decision_resolved_with_a_choice_id_present_includes_the_choice_id_key() {
        let v = serde_json::to_value(ServerMsg::DecisionResolved {
            tag: "mother".into(),
            request_id: "req-8b".into(),
            resolution: DecisionResolution::Answered,
            choice_id: Some("approve".into()),
            host: None,
            by_device: None,
        })
        .unwrap();
        assert_eq!(v["choice_id"], "approve");
    }

    #[test]
    fn decision_resolved_type_tag_is_decision_resolved() {
        let v = serde_json::to_value(ServerMsg::DecisionResolved {
            tag: "mother".into(),
            request_id: "req-9".into(),
            resolution: DecisionResolution::Cancelled,
            choice_id: None,
            host: None,
            by_device: None,
        })
        .unwrap();
        assert_eq!(v["type"], "decision_resolved");
    }

    // ── DiffStatus / DiffLineKind / DiffLine / DiffHunk / DiffFile (W2 — curated-agent-views)

    #[test]
    fn every_diff_status_variant_round_trips_snake_case() {
        let cases = [
            (DiffStatus::Added, "\"added\""),
            (DiffStatus::Removed, "\"removed\""),
            (DiffStatus::Modified, "\"modified\""),
            (DiffStatus::Renamed, "\"renamed\""),
        ];
        for (variant, wire) in cases {
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(
                json, wire,
                "DiffStatus::{variant:?} must serialize as {wire}"
            );
            let back: DiffStatus = serde_json::from_str(&json).unwrap();
            assert_eq!(back, variant);
        }
    }

    #[test]
    fn every_diff_line_kind_variant_round_trips_snake_case() {
        let cases = [
            (DiffLineKind::Context, "\"context\""),
            (DiffLineKind::Added, "\"added\""),
            (DiffLineKind::Removed, "\"removed\""),
            (DiffLineKind::Meta, "\"meta\""),
        ];
        for (variant, wire) in cases {
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(
                json, wire,
                "DiffLineKind::{variant:?} must serialize as {wire}"
            );
            let back: DiffLineKind = serde_json::from_str(&json).unwrap();
            assert_eq!(back, variant);
        }
    }

    #[test]
    fn diff_file_with_hunks_rename_and_every_line_kind_round_trips_byte_for_byte() {
        let file = DiffFile {
            path: "src/new_name.rs".into(),
            old_path: Some("src/old_name.rs".into()),
            status: DiffStatus::Renamed,
            additions: 2,
            deletions: 1,
            hunks: vec![DiffHunk {
                header: "@@ -1,3 +1,4 @@ fn main".into(),
                old_start: 1,
                new_start: 1,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        old_n: Some(1),
                        new_n: Some(1),
                        text: "fn main() {".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        old_n: Some(2),
                        new_n: None,
                        text: "    old();".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_n: None,
                        new_n: Some(2),
                        text: "    new();".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_n: None,
                        new_n: Some(3),
                        text: "    also_new();".into(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Meta,
                        old_n: None,
                        new_n: None,
                        text: "\\ No newline at end of file".into(),
                    },
                ],
            }],
        };
        let json = serde_json::to_string(&file).unwrap();
        let back: DiffFile = serde_json::from_str(&json).unwrap();
        assert_eq!(file, back, "DiffFile round trip mismatch: {json}");
        let json2 = serde_json::to_string(&back).unwrap();
        assert_eq!(json, json2, "byte-for-byte round trip mismatch");
    }

    #[test]
    fn pane_content_wire_code_round_trips_and_carries_kind_code() {
        let code = PaneContentWire::Code {
            path: "src/main.rs".into(),
            revision: "working".into(),
            first_line: 1,
            text: "fn main() {}\n".into(),
        };
        let json = serde_json::to_value(&code).unwrap();
        assert_eq!(json["kind"], "code");
        let back: PaneContentWire = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, code);
        let json2 = serde_json::to_value(&back).unwrap();
        assert_eq!(json, json2);
    }

    #[test]
    fn pane_content_wire_diff_round_trips_carries_kind_diff_and_omits_number_when_none() {
        let diff_file = DiffFile {
            path: "src/main.rs".into(),
            old_path: None,
            status: DiffStatus::Modified,
            additions: 1,
            deletions: 0,
            hunks: vec![],
        };
        let diff = PaneContentWire::Diff {
            repo: "acme/web".into(),
            number: None,
            files: vec![diff_file.clone()],
            too_large: false,
            changed_files: 1,
        };
        let json = serde_json::to_value(&diff).unwrap();
        assert_eq!(json["kind"], "diff");
        assert!(
            json.get("number").is_none(),
            "number: None must be omitted from the wire entirely"
        );
        let back: PaneContentWire = serde_json::from_value(json).unwrap();
        assert_eq!(back, diff);

        // With Some(number), the key IS present, carrying the number.
        let diff_with_number = PaneContentWire::Diff {
            repo: "acme/web".into(),
            number: Some(42),
            files: vec![diff_file],
            too_large: false,
            changed_files: 1,
        };
        let json2 = serde_json::to_value(&diff_with_number).unwrap();
        assert_eq!(json2["number"], 42);
        let back2: PaneContentWire = serde_json::from_value(json2).unwrap();
        assert_eq!(back2, diff_with_number);
    }

    #[test]
    fn server_msg_pane_content_round_trips_with_code_and_diff_variants() {
        round_trip_server(ServerMsg::PaneContent {
            tag: "cody".into(),
            pane_id: "file".into(),
            content: PaneContentWire::Code {
                path: "src/lib.rs".into(),
                revision: "abc123".into(),
                first_line: 1,
                text: "pub fn f() {}".into(),
            },
            freshness: None,
            address: None,
            author: None,
        });

        round_trip_server(ServerMsg::PaneContent {
            tag: "perri".into(),
            pane_id: "diff".into(),
            content: PaneContentWire::Diff {
                repo: "acme/web".into(),
                number: Some(7),
                files: vec![DiffFile {
                    path: "a.rs".into(),
                    old_path: None,
                    status: DiffStatus::Added,
                    additions: 5,
                    deletions: 0,
                    hunks: vec![DiffHunk {
                        header: "@@ -0,0 +1,5 @@".into(),
                        old_start: 0,
                        new_start: 1,
                        lines: vec![DiffLine {
                            kind: DiffLineKind::Added,
                            old_n: None,
                            new_n: Some(1),
                            text: "fn a() {}".into(),
                        }],
                    }],
                }],
                too_large: false,
                changed_files: 1,
            },
            freshness: None,
            address: None,
            author: None,
        });

        // The too_large gate: empty files, changed_files carried separately.
        round_trip_server(ServerMsg::PaneContent {
            tag: "perri".into(),
            pane_id: "diff".into(),
            content: PaneContentWire::Diff {
                repo: "acme/web".into(),
                number: Some(137),
                files: vec![],
                too_large: true,
                changed_files: 137,
            },
            freshness: None,
            address: None,
            author: None,
        });
    }

    // ── MdBlock / MdSpan (W3 — curated-agent-views) ─────────────────────────────

    #[test]
    fn every_md_block_variant_round_trips() {
        let cases = vec![
            MdBlock::Paragraph {
                spans: vec![MdSpan::Text { text: "hi".into() }],
            },
            MdBlock::Heading {
                level: 2,
                spans: vec![MdSpan::Text {
                    text: "title".into(),
                }],
            },
            MdBlock::CodeBlock {
                lang: Some("rust".into()),
                text: "fn f() {}\n".into(),
            },
            MdBlock::CodeBlock {
                lang: None,
                text: "plain\n".into(),
            },
            MdBlock::List {
                ordered: false,
                start: None,
                items: vec![vec![MdBlock::Paragraph {
                    spans: vec![MdSpan::Text {
                        text: "item".into(),
                    }],
                }]],
            },
            MdBlock::List {
                ordered: true,
                start: Some(3),
                items: vec![
                    vec![MdBlock::Paragraph {
                        spans: vec![MdSpan::Text { text: "foo".into() }],
                    }],
                    vec![MdBlock::Paragraph {
                        spans: vec![MdSpan::Text { text: "bar".into() }],
                    }],
                ],
            },
            MdBlock::Quote {
                blocks: vec![MdBlock::Paragraph {
                    spans: vec![MdSpan::Text {
                        text: "quoted".into(),
                    }],
                }],
            },
            MdBlock::Table {
                header: vec![vec![MdSpan::Text { text: "a".into() }]],
                rows: vec![vec![vec![MdSpan::Text { text: "1".into() }]]],
            },
            MdBlock::Rule,
        ];
        for block in cases {
            let json = serde_json::to_string(&block).unwrap();
            let back: MdBlock = serde_json::from_str(&json).unwrap();
            assert_eq!(block, back, "MdBlock round trip mismatch: {json}");
            let json2 = serde_json::to_string(&back).unwrap();
            assert_eq!(json, json2, "byte-for-byte round trip mismatch: {json}");
        }
    }

    #[test]
    fn code_block_omits_lang_key_when_none_and_carries_it_when_some() {
        let none_json = serde_json::to_value(&MdBlock::CodeBlock {
            lang: None,
            text: "x".into(),
        })
        .unwrap();
        assert!(
            none_json.get("lang").is_none(),
            "lang: None must be omitted entirely, got: {none_json}"
        );

        let some_json = serde_json::to_value(&MdBlock::CodeBlock {
            lang: Some("go".into()),
            text: "x".into(),
        })
        .unwrap();
        assert_eq!(some_json["lang"], "go");
    }

    #[test]
    fn every_md_span_variant_round_trips() {
        let cases = vec![
            MdSpan::Text { text: "hi".into() },
            MdSpan::Code {
                text: "x = 1".into(),
            },
            MdSpan::Emph {
                spans: vec![MdSpan::Text { text: "em".into() }],
            },
            MdSpan::Strong {
                spans: vec![MdSpan::Text {
                    text: "strong".into(),
                }],
            },
            MdSpan::Strike {
                spans: vec![MdSpan::Text {
                    text: "struck".into(),
                }],
            },
            MdSpan::Link {
                spans: vec![MdSpan::Text {
                    text: "text".into(),
                }],
                url: "http://example.com".into(),
            },
            MdSpan::Image {
                alt: "alt".into(),
                url: "http://example.com/img.png".into(),
            },
        ];
        for span in cases {
            let json = serde_json::to_string(&span).unwrap();
            let back: MdSpan = serde_json::from_str(&json).unwrap();
            assert_eq!(span, back, "MdSpan round trip mismatch: {json}");
            let json2 = serde_json::to_string(&back).unwrap();
            assert_eq!(json, json2, "byte-for-byte round trip mismatch: {json}");
        }
    }

    // ── ConversationThreadKind / ConversationComment / ConversationThread
    //    (W3 — curated-agent-views) ──────────────────────────────────────────

    #[test]
    fn every_conversation_thread_kind_variant_round_trips_snake_case() {
        let cases = [
            (ConversationThreadKind::Issue, "\"issue\""),
            (ConversationThreadKind::Review, "\"review\""),
            (ConversationThreadKind::Inline, "\"inline\""),
        ];
        for (variant, wire) in cases {
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(
                json, wire,
                "ConversationThreadKind::{variant:?} must serialize as {wire}"
            );
            let back: ConversationThreadKind = serde_json::from_str(&json).unwrap();
            assert_eq!(back, variant);
        }
    }

    #[test]
    fn conversation_comment_round_trips() {
        let comment = ConversationComment {
            id: "123".into(),
            author: "alice".into(),
            created_at: chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            body: vec![MdBlock::Paragraph {
                spans: vec![MdSpan::Text { text: "hi".into() }],
            }],
        };
        let json = serde_json::to_string(&comment).unwrap();
        let back: ConversationComment = serde_json::from_str(&json).unwrap();
        assert_eq!(
            comment, back,
            "ConversationComment round trip mismatch: {json}"
        );
    }

    #[test]
    fn conversation_thread_with_no_inline_fields_round_trips_and_omits_them() {
        // An issue/review thread: path/line/diff_hunk all None.
        let thread = ConversationThread {
            id: "issue-1".into(),
            kind: ConversationThreadKind::Issue,
            path: None,
            line: None,
            diff_hunk: None,
            resolved: false,
            comments: vec![ConversationComment {
                id: "1".into(),
                author: "alice".into(),
                created_at: chrono::Utc::now(),
                body: vec![MdBlock::Paragraph {
                    spans: vec![MdSpan::Text { text: "hi".into() }],
                }],
            }],
        };
        let json = serde_json::to_value(&thread).unwrap();
        assert!(json.get("path").is_none());
        assert!(json.get("line").is_none());
        assert!(json.get("diff_hunk").is_none());
        let back: ConversationThread = serde_json::from_value(json).unwrap();
        assert_eq!(thread, back);
    }

    #[test]
    fn conversation_thread_with_all_inline_fields_round_trips_and_carries_them() {
        // An inline thread: path/line/diff_hunk all Some.
        let thread = ConversationThread {
            id: "inline-1".into(),
            kind: ConversationThreadKind::Inline,
            path: Some("src/main.rs".into()),
            line: Some(42),
            diff_hunk: Some("@@ -1,3 +1,3 @@".into()),
            resolved: false,
            comments: vec![ConversationComment {
                id: "1".into(),
                author: "alice".into(),
                created_at: chrono::Utc::now(),
                body: vec![MdBlock::Paragraph {
                    spans: vec![MdSpan::Text { text: "hi".into() }],
                }],
            }],
        };
        let json = serde_json::to_value(&thread).unwrap();
        assert_eq!(json["path"], "src/main.rs");
        assert_eq!(json["line"], 42);
        assert_eq!(json["diff_hunk"], "@@ -1,3 +1,3 @@");
        let back: ConversationThread = serde_json::from_value(json).unwrap();
        assert_eq!(thread, back);
    }

    // ── PaneContentWire::PrConversation (W3 — curated-agent-views) ──────────────

    fn sample_conversation_thread() -> ConversationThread {
        ConversationThread {
            id: "issue-1".into(),
            kind: ConversationThreadKind::Issue,
            path: None,
            line: None,
            diff_hunk: None,
            resolved: false,
            comments: vec![ConversationComment {
                id: "1".into(),
                author: "alice".into(),
                created_at: chrono::Utc::now(),
                body: vec![MdBlock::Paragraph {
                    spans: vec![MdSpan::Text { text: "hi".into() }],
                }],
            }],
        }
    }

    #[test]
    fn pane_content_wire_pr_conversation_round_trips_and_carries_kind_pr_conversation() {
        let content = PaneContentWire::PrConversation {
            repo: "acme/web".into(),
            number: Some(42),
            title: "Add widget".into(),
            author: "alice".into(),
            url: "https://github.com/acme/web/pull/42".into(),
            body: vec![MdBlock::CodeBlock {
                lang: Some("rust".into()),
                text: "fn f() {}\n".into(),
            }],
            threads: vec![sample_conversation_thread()],
            conversation_error: None,
        };
        let json = serde_json::to_value(&content).unwrap();
        assert_eq!(json["kind"], "pr_conversation");
        let back: PaneContentWire = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, content);
        let json2 = serde_json::to_value(&back).unwrap();
        assert_eq!(json, json2);
    }

    #[test]
    fn pane_content_wire_pr_conversation_omits_conversation_error_key_when_none() {
        let content = PaneContentWire::PrConversation {
            repo: "acme/web".into(),
            number: None,
            title: "Add widget".into(),
            author: "alice".into(),
            url: "https://github.com/acme/web/pull/42".into(),
            body: vec![],
            threads: vec![],
            conversation_error: None,
        };
        let json = serde_json::to_value(&content).unwrap();
        assert!(
            json.get("conversation_error").is_none(),
            "conversation_error: None must be omitted from the wire entirely, matching the \
             Diff.number precedent, got: {json}"
        );
        let back: PaneContentWire = serde_json::from_value(json).unwrap();
        assert_eq!(back, content);
    }

    #[test]
    fn pane_content_wire_pr_conversation_carries_conversation_error_when_some() {
        let content = PaneContentWire::PrConversation {
            repo: "acme/web".into(),
            number: Some(42),
            title: "Add widget".into(),
            author: "alice".into(),
            url: "https://github.com/acme/web/pull/42".into(),
            body: vec![],
            threads: vec![],
            conversation_error: Some("conversation fetch partially failed: reviews".into()),
        };
        let json = serde_json::to_value(&content).unwrap();
        assert_eq!(
            json["conversation_error"],
            "conversation fetch partially failed: reviews"
        );
        let back: PaneContentWire = serde_json::from_value(json).unwrap();
        assert_eq!(back, content);
    }

    // ── TicketSection / TicketComment (W4 — curated-agent-views) ─────────────

    #[test]
    fn ticket_section_round_trips_and_omits_heading_key_when_none() {
        let section = TicketSection {
            name: "description".into(),
            heading: None,
            blocks: vec![MdBlock::Paragraph {
                spans: vec![MdSpan::Text { text: "hi".into() }],
            }],
        };
        let json = serde_json::to_value(&section).unwrap();
        assert!(
            json.get("heading").is_none(),
            "heading: None must be omitted entirely, got: {json}"
        );
        let back: TicketSection = serde_json::from_value(json).unwrap();
        assert_eq!(back, section);
    }

    #[test]
    fn ticket_section_round_trips_and_carries_heading_when_some() {
        let section = TicketSection {
            name: "acceptance_criteria".into(),
            heading: Some(vec![MdSpan::Text { text: "AC".into() }]),
            blocks: vec![],
        };
        let json = serde_json::to_value(&section).unwrap();
        assert_eq!(
            json["heading"],
            serde_json::json!([{ "kind": "text", "text": "AC" }])
        );
        let back: TicketSection = serde_json::from_value(json).unwrap();
        assert_eq!(back, section);
    }

    #[test]
    fn ticket_comment_round_trips() {
        let comment = TicketComment {
            index: 1,
            author: "alice".into(),
            created_at: chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
            blocks: vec![MdBlock::Paragraph {
                spans: vec![MdSpan::Text {
                    text: "a comment".into(),
                }],
            }],
        };
        let json = serde_json::to_string(&comment).unwrap();
        let back: TicketComment = serde_json::from_str(&json).unwrap();
        assert_eq!(comment, back, "TicketComment round trip mismatch: {json}");
    }

    // ── PaneContentWire::Ticket (W4 — curated-agent-views) ───────────────────

    fn sample_ticket_section() -> TicketSection {
        TicketSection {
            name: "acceptance_criteria".into(),
            heading: Some(vec![MdSpan::Text { text: "AC".into() }]),
            blocks: vec![MdBlock::Paragraph {
                spans: vec![MdSpan::Text {
                    text: "Must work.".into(),
                }],
            }],
        }
    }

    fn sample_ticket_comment() -> TicketComment {
        TicketComment {
            index: 1,
            author: "bob".into(),
            created_at: chrono::Utc::now(),
            blocks: vec![MdBlock::Paragraph {
                spans: vec![MdSpan::Text {
                    text: "a comment".into(),
                }],
            }],
        }
    }

    #[test]
    fn pane_content_wire_ticket_round_trips_and_carries_kind_ticket() {
        let content = PaneContentWire::Ticket {
            provider: "jira".into(),
            key: "PROJ-1".into(),
            summary: "Fix the thing".into(),
            status: "In Progress".into(),
            assignee: Some("Alice".into()),
            url: "https://acme.atlassian.net/browse/PROJ-1".into(),
            sections: vec![sample_ticket_section()],
            comments: vec![sample_ticket_comment()],
        };
        let json = serde_json::to_value(&content).unwrap();
        assert_eq!(json["kind"], "ticket");
        let back: PaneContentWire = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, content);
        let json2 = serde_json::to_value(&back).unwrap();
        assert_eq!(json, json2);
    }

    #[test]
    fn pane_content_wire_ticket_omits_assignee_key_when_none() {
        let content = PaneContentWire::Ticket {
            provider: "jira".into(),
            key: "PROJ-1".into(),
            summary: "Fix the thing".into(),
            status: "Open".into(),
            assignee: None,
            url: "https://acme.atlassian.net/browse/PROJ-1".into(),
            sections: vec![],
            comments: vec![],
        };
        let json = serde_json::to_value(&content).unwrap();
        assert!(
            json.get("assignee").is_none(),
            "assignee: None must be omitted from the wire entirely, got: {json}"
        );
        let back: PaneContentWire = serde_json::from_value(json).unwrap();
        assert_eq!(back, content);
    }

    #[test]
    fn pane_content_wire_ticket_carries_assignee_when_some() {
        let content = PaneContentWire::Ticket {
            provider: "jira".into(),
            key: "PROJ-1".into(),
            summary: "Fix the thing".into(),
            status: "Open".into(),
            assignee: Some("Alice".into()),
            url: "https://acme.atlassian.net/browse/PROJ-1".into(),
            sections: vec![],
            comments: vec![],
        };
        let json = serde_json::to_value(&content).unwrap();
        assert_eq!(json["assignee"], "Alice");
        let back: PaneContentWire = serde_json::from_value(json).unwrap();
        assert_eq!(back, content);
    }

    // ── PaneTree::remove_tab (the tab × button) ───────────────────────────────

    fn leaf(id: &str) -> PaneTree {
        PaneTree::Leaf { pane_id: id.into() }
    }

    fn tabs(ids: &[&str], active: usize) -> PaneTree {
        PaneTree::Tabs {
            children: ids.iter().map(|i| leaf(i)).collect(),
            labels: ids.iter().map(|i| i.to_string()).collect(),
            active,
            region: Some("detail".into()),
        }
    }

    /// queue | detail-tabs over repl — the shape a curated Perri focus has.
    fn curated(detail: &[&str], active: usize) -> PaneTree {
        PaneTree::Split {
            direction: SplitDirection::Vertical,
            children: vec![
                PaneTree::Split {
                    direction: SplitDirection::Horizontal,
                    children: vec![leaf("queue"), tabs(detail, active)],
                    ratios: vec![0.5, 0.5],
                },
                leaf("repl"),
            ],
            ratios: vec![0.6, 0.4],
        }
    }

    fn only_tabs(tree: &PaneTree) -> (&Vec<PaneTree>, &Vec<String>, usize) {
        match tree {
            PaneTree::Tabs {
                children,
                labels,
                active,
                ..
            } => (children, labels, *active),
            PaneTree::Split { children, .. } => children
                .iter()
                .find_map(|c| {
                    if let PaneTree::Tabs { .. } | PaneTree::Split { .. } = c {
                        Some(only_tabs(c))
                    } else {
                        None
                    }
                })
                .expect("a tabs node"),
            PaneTree::Leaf { .. } => panic!("no tabs node"),
        }
    }

    #[test]
    fn closing_a_tab_before_the_active_one_keeps_the_same_tab_active() {
        let mut t = curated(&["detail.0", "detail.1", "detail.2"], 2);
        assert!(t.remove_tab("detail.0"));
        let (children, labels, active) = only_tabs(&t);
        assert_eq!(
            labels,
            &vec!["detail.1".to_string(), "detail.2".to_string()]
        );
        assert_eq!(children.len(), 2);
        assert_eq!(
            active, 1,
            "detail.2 is now at index 1 and must still be the active tab"
        );
    }

    #[test]
    fn closing_the_active_tab_activates_the_one_that_slides_into_place() {
        let mut t = curated(&["detail.0", "detail.1", "detail.2"], 1);
        assert!(t.remove_tab("detail.1"));
        let (_, labels, active) = only_tabs(&t);
        assert_eq!(labels[active], "detail.2", "the next tab takes over");
    }

    #[test]
    fn closing_the_active_last_tab_activates_the_previous_one() {
        let mut t = curated(&["detail.0", "detail.1"], 1);
        assert!(t.remove_tab("detail.1"));
        let (_, labels, active) = only_tabs(&t);
        assert_eq!(labels[active], "detail.0");
    }

    #[test]
    fn closing_a_tab_after_the_active_one_leaves_active_alone() {
        let mut t = curated(&["detail.0", "detail.1", "detail.2"], 0);
        assert!(t.remove_tab("detail.2"));
        let (_, labels, active) = only_tabs(&t);
        assert_eq!(labels[active], "detail.0");
    }

    #[test]
    fn closing_the_last_tab_removes_the_region_and_collapses_the_split() {
        let mut t = curated(&["detail.0"], 0);
        assert!(t.remove_tab("detail.0"));
        // queue | (gone) collapses to the bare queue leaf; the outer split keeps repl.
        assert_eq!(t.pane_ids(), vec!["queue".to_string(), "repl".to_string()]);
        match &t {
            PaneTree::Split {
                children, ratios, ..
            } => {
                assert_eq!(children.len(), 2);
                assert_eq!(ratios.len(), 2);
                assert!((ratios.iter().sum::<f32>() - 1.0).abs() < 1e-5);
            }
            other => panic!("expected the outer split to survive, got {other:?}"),
        }
    }

    #[test]
    fn a_pane_that_is_not_a_tab_is_not_removed() {
        let mut t = curated(&["detail.0", "detail.1"], 0);
        let before = t.clone();
        assert!(!t.remove_tab("repl"), "a plain leaf is not a tab");
        assert!(!t.remove_tab("queue"), "a plain leaf is not a tab");
        assert!(!t.remove_tab("nope"), "an unknown id is not a tab");
        assert_eq!(t, before, "a refused removal must change nothing");
    }

    #[test]
    fn the_only_tab_of_a_tabs_node_that_is_the_whole_tree_is_not_removed() {
        let mut t = tabs(&["detail.0"], 0);
        let before = t.clone();
        assert!(!t.remove_tab("detail.0"));
        assert_eq!(t, before);
    }
}

#[cfg(test)]
mod work_wire_tests {
    use super::*;
    use crate::data::work::{
        GroupError, Link, Pick, PicksSnapshot, Priority, SendOutcome, SendPreview, SentMarker,
        SourceState, SourceStatus, WorkDetail, WorkError, WorkItem, WorkResult, WorkSource,
    };

    fn ts() -> chrono::DateTime<chrono::Utc> {
        "2026-10-09T14:30:00Z".parse().unwrap()
    }

    fn item() -> WorkItem {
        WorkItem {
            id: "jira:CORE-1".into(),
            source: WorkSource::Jira,
            kind: "story".into(),
            title: "Fix the thing".into(),
            repo: None,
            project: Some("CORE".into()),
            status: Some("In Progress".into()),
            status_category: Some("in_progress".into()),
            priority: Some(Priority {
                label: "High".into(),
                rank: 2,
            }),
            severity: None,
            environment: None,
            assignee: None,
            created_at: Some(ts()),
            updated_at: Some(ts()),
            due: Some("2026-10-12".parse().unwrap()),
            url: Some("https://example.invalid/CORE-1".into()),
            path: None,
            metrics: [("events".to_string(), 3)].into_iter().collect(),
            linked: vec!["todo:abc".into()],
            search_text: "fix the thing".into(),
            sent: vec![SentMarker {
                kind: "focus".into(),
                target_id: "core-1".into(),
                label: "CORE-1".into(),
                created_at: ts(),
                nonce: None,
            }],
        }
    }

    fn status() -> SourceStatus {
        SourceStatus {
            source: WorkSource::Jira,
            state: SourceState::RateLimited,
            updated_at: Some(ts()),
            reason: Some("slow down".into()),
            retry_at: Some(ts()),
            count: 4,
            group_errors: vec![GroupError {
                group: "repo".into(),
                reason: "boom".into(),
            }],
            complete: true,
        }
    }

    fn round_trip_server(msg: ServerMsg) -> String {
        let json = serde_json::to_string(&msg).unwrap();
        let back: ServerMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(
            json,
            serde_json::to_string(&back).unwrap(),
            "mismatch: {json}"
        );
        json
    }

    fn round_trip_client(msg: ClientMsg) -> String {
        let json = serde_json::to_string(&msg).unwrap();
        let back: ClientMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(
            json,
            serde_json::to_string(&back).unwrap(),
            "mismatch: {json}"
        );
        json
    }

    #[test]
    fn a_status_without_complete_from_an_older_sender_decodes_as_not_complete() {
        // "Completeness unknown" must never read as "complete".
        let minimal: SourceStatus =
            serde_json::from_str(r#"{"source":"jira","state":"fresh"}"#).unwrap();
        assert!(!minimal.complete);
        assert_eq!(minimal.state, SourceState::Fresh);
        assert_eq!(minimal.count, 0);

        // The same through a whole frame: drop `complete` from what this build sends.
        let mut frame =
            serde_json::to_value(ServerMsg::WorkSourceStatus { status: status() }).unwrap();
        let sent = frame
            .pointer_mut("/status")
            .and_then(|s| s.as_object_mut())
            .expect("a status object");
        assert_eq!(
            sent.remove("complete"),
            Some(serde_json::json!(true)),
            "this build always sends it"
        );
        let ServerMsg::WorkSourceStatus { status: decoded } =
            serde_json::from_value(frame).unwrap()
        else {
            panic!("not a WorkSourceStatus frame");
        };
        assert!(!decoded.complete, "absent decodes as false, deliberately");
        assert_eq!(decoded.count, 4, "everything else is read as sent");
    }

    #[test]
    fn complete_is_always_sent_and_survives_a_round_trip_either_way() {
        for complete in [true, false] {
            let sent = SourceStatus {
                complete,
                ..status()
            };
            let json = serde_json::to_string(&ServerMsg::WorkSourceStatus {
                status: sent.clone(),
            })
            .unwrap();
            assert!(
                json.contains(&format!("\"complete\":{complete}")),
                "always on the wire, even when false: {json}"
            );
            let ServerMsg::WorkSourceStatus { status: back } = serde_json::from_str(&json).unwrap()
            else {
                panic!("not a WorkSourceStatus frame");
            };
            assert_eq!(back, sent);
            assert_eq!(back.complete, complete);
        }
    }

    #[test]
    fn work_topic_serializes_to_work() {
        assert_eq!(serde_json::to_string(&Topic::Work).unwrap(), "\"work\"");
    }

    #[test]
    fn work_server_frames_round_trip() {
        round_trip_server(ServerMsg::WorkSourceStatus { status: status() });
        round_trip_server(ServerMsg::WorkSnapshot {
            source: WorkSource::RepoDocs,
            group: Some("nostromo".into()),
            items: vec![item()],
        });
        round_trip_server(ServerMsg::WorkSnapshot {
            source: WorkSource::Todos,
            group: None,
            items: vec![],
        });
        round_trip_server(ServerMsg::TeriPicks {
            picks: PicksSnapshot {
                generated_at: Some(ts()),
                generating: false,
                unavailable_sources: vec![WorkSource::Sentry],
                items: vec![Pick {
                    item_id: "jira:CORE-1".into(),
                    source: WorkSource::Jira,
                    title: "Fix the thing".into(),
                    reason: "due soon".into(),
                    done_since: false,
                }],
                error: None,
            },
        });
        round_trip_server(ServerMsg::WorkDetail {
            request_id: "r1".into(),
            result: WorkResult::Ok(WorkDetail {
                item_id: "jira:CORE-1".into(),
                title: "Fix the thing".into(),
                fields: vec![("Status".into(), "In Progress".into())],
                markdown: "# hi".into(),
                files: vec!["a.md".into()],
                links: vec![Link {
                    label: "Open".into(),
                    url: "https://example.invalid".into(),
                }],
            }),
        });
        round_trip_server(ServerMsg::WorkDetail {
            request_id: "r1".into(),
            result: WorkResult::Err(WorkError::not_available()),
        });
        round_trip_server(ServerMsg::WorkSendPreview {
            request_id: "r2".into(),
            result: WorkResult::Ok(SendPreview {
                item_id: "jira:CORE-1".into(),
                agent: "claude".into(),
                working_directory: Some("/tmp/repo".into()),
                label: "CORE-1".into(),
                instruction: "Propose an approach".into(),
                context: "do it".into(),
                existing: vec![],
            }),
        });
        round_trip_server(ServerMsg::WorkSendResult {
            request_id: "r3".into(),
            result: WorkResult::Ok(SendOutcome {
                kind: "seeded".into(),
                focus_tag: Some("fred".into()),
                job_id: None,
            }),
        });
        round_trip_server(ServerMsg::WorkSendResult {
            request_id: "r3".into(),
            result: WorkResult::Err(WorkError::requires_secure_connection()),
        });
        round_trip_server(ServerMsg::Withheld {
            topics: vec![Topic::Fred, Topic::Teri, Topic::Work],
            reason: "requires_secure_connection".into(),
        });
    }

    #[test]
    fn work_client_frames_round_trip() {
        round_trip_client(ClientMsg::WorkDetailRequest {
            request_id: "r1".into(),
            item_id: "mail:abc".into(),
        });
        round_trip_client(ClientMsg::WorkRefresh {
            source: Some(WorkSource::Jira),
            fred: false,
            fred_source: None,
            fred_reason: None,
        });
        round_trip_client(ClientMsg::WorkRefresh {
            source: None,
            fred: true,
            fred_source: None,
            fred_reason: None,
        });
        round_trip_client(ClientMsg::PicksRefresh {
            reason: "manual".into(),
        });
        round_trip_client(ClientMsg::WorkSendPreviewRequest {
            request_id: "r2".into(),
            item_id: "todo:1".into(),
        });
        round_trip_client(ClientMsg::WorkSend {
            request_id: "r3".into(),
            item_id: "todo:1".into(),
            destination: "focus".into(),
            agent: "claude".into(),
            working_directory: Some("/tmp/repo".into()),
            label: "a".into(),
            instruction: "b".into(),
            allow_duplicate: true,
        });
        round_trip_client(ClientMsg::FredSeed {
            request_id: "r4".into(),
            text: "hi".into(),
        });
    }

    #[test]
    fn work_client_frames_tolerate_missing_optional_fields() {
        let m: ClientMsg = serde_json::from_str(r#"{"type":"work_refresh"}"#).unwrap();
        assert!(matches!(
            m,
            ClientMsg::WorkRefresh {
                source: None,
                fred: false,
                fred_source: None,
                fred_reason: None,
            }
        ));
        let m: ClientMsg = serde_json::from_str(
            r#"{"type":"work_send","request_id":"r","item_id":"i","destination":"focus","agent":"a","label":"l","context":"c"}"#,
        )
        .unwrap();
        // An old client's frame (`context`, no `instruction`) still decodes; the
        // item's text is never taken from the client, so `context` is dropped.
        assert!(matches!(
            m,
            ClientMsg::WorkSend { working_directory: None, allow_duplicate: false, ref instruction, .. }
                if instruction.is_empty()
        ));
    }

    #[test]
    fn focus_meta_new_fields_round_trip_and_old_json_decodes() {
        let json = r#"{"tag":"t","display_name":"T","agent_name":"cody","is_built_in":false}"#;
        let old: FocusMeta = serde_json::from_str(json).unwrap();
        assert_eq!(old.label, None);
        assert_eq!(old.project_path, None);
        assert_eq!(old.select_for_client, None);
        let out = serde_json::to_string(&old).unwrap();
        assert!(
            !out.contains("label")
                && !out.contains("project_path")
                && !out.contains("select_for_client")
        );

        let mut full = old;
        full.label = Some("CORE-1".into());
        full.project_path = Some("/tmp/repo".into());
        full.select_for_client = Some("client-1".into());
        let back: FocusMeta = serde_json::from_str(&serde_json::to_string(&full).unwrap()).unwrap();
        assert_eq!(back, full);
    }

    // ── background tasks ────────────────────────────────────────────────────

    fn bare_task_meta() -> TaskMeta {
        TaskMeta {
            id: "t1".into(),
            run_id: None,
            task_type: "local_bash".into(),
            kind: TaskKind::Shell,
            tool_name: None,
            description: "Run it".into(),
            subagent_type: None,
            workflow_name: None,
            tool_use_id: None,
            parent_task_id: None,
            is_backgrounded: None,
            housekeeping: false,
            status: TaskStatus::Running,
            end_reason: None,
            started_at_ms: None,
            ended_at_ms: None,
            duration_ms: None,
            total_tokens: None,
            tool_uses: None,
            last_tool_name: None,
            has_output: true,
        }
    }

    #[test]
    fn a_bare_task_meta_serialises_only_its_required_keys() {
        let value = serde_json::to_value(bare_task_meta()).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "description",
                "has_output",
                "housekeeping",
                "id",
                "kind",
                "status",
                "task_type"
            ]
        );
    }

    #[test]
    fn session_tasks_round_trips_with_and_without_its_optional_fields() {
        let bare = ServerMsg::SessionTasks {
            tag: "cody-x".into(),
            session_id: None,
            daemon_epoch: "epoch-1".into(),
            stop_supported: None,
            tasks: vec![bare_task_meta()],
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert!(
            !json.contains("session_id") && !json.contains("stop_supported"),
            "{json}"
        );
        round_trip_server(bare);

        let mut full = bare_task_meta();
        full.run_id = Some("run-1".into());
        full.tool_name = Some("Bash".into());
        full.end_reason = Some(TaskEndReason::Vanished);
        full.status = TaskStatus::Stopped;
        full.total_tokens = Some(0);
        round_trip_server(ServerMsg::SessionTasks {
            tag: "cody-x".into(),
            session_id: Some("sess".into()),
            daemon_epoch: "epoch-1".into(),
            stop_supported: Some(false),
            tasks: vec![full, bare_task_meta()],
        });
    }

    #[test]
    fn an_empty_task_list_is_a_real_frame() {
        let msg = ServerMsg::SessionTasks {
            tag: "t".into(),
            session_id: None,
            daemon_epoch: "e".into(),
            stop_supported: None,
            tasks: vec![],
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""tasks":[]"#), "{json}");
        round_trip_server(msg);
    }

    #[test]
    fn session_task_detail_round_trips_and_omits_what_is_unset() {
        let only_preview = ServerMsg::SessionTaskDetail {
            tag: "cody-x".into(),
            task_id: "t1".into(),
            preview: Some("building 3/9".into()),
            progress_summary: None,
            completion_summary: None,
            prompt: None,
        };
        let json = serde_json::to_string(&only_preview).unwrap();
        assert!(
            !json.contains("progress_summary")
                && !json.contains("completion_summary")
                && !json.contains("prompt"),
            "{json}"
        );
        assert!(json.contains(r#""preview":"building 3/9""#));
        round_trip_server(only_preview);

        round_trip_server(ServerMsg::SessionTaskDetail {
            tag: "cody-x".into(),
            task_id: "t1".into(),
            preview: Some("p".into()),
            progress_summary: Some("a".into()),
            completion_summary: Some("b".into()),
            prompt: Some("c".into()),
        });
        let nothing = ServerMsg::SessionTaskDetail {
            tag: "t".into(),
            task_id: "t1".into(),
            preview: None,
            progress_summary: None,
            completion_summary: None,
            prompt: None,
        };
        assert_eq!(
            serde_json::to_string(&nothing).unwrap(),
            r#"{"type":"session_task_detail","tag":"t","task_id":"t1"}"#
        );
    }

    #[test]
    fn the_task_frames_use_the_type_names_the_clients_decode() {
        let tasks = ServerMsg::SessionTasks {
            tag: "t".into(),
            session_id: None,
            daemon_epoch: "e".into(),
            stop_supported: None,
            tasks: vec![],
        };
        assert_eq!(
            serde_json::to_value(&tasks).unwrap()["type"],
            "session_tasks"
        );
        let detail = ServerMsg::SessionTaskDetail {
            tag: "t".into(),
            task_id: "x".into(),
            preview: None,
            progress_summary: None,
            completion_summary: None,
            prompt: None,
        };
        assert_eq!(
            serde_json::to_value(&detail).unwrap()["type"],
            "session_task_detail"
        );
    }

    // ── agent tracker frames (T0b) ────────────────────────────────────────────

    fn tracker_view() -> crate::tracker::TrackerBoardView {
        let source = "# Sentry triage\n\n## Now\n- [ ] Check the thing — in progress · cody · 10:42 <!-- #check-1 1760540000 -->\n";
        let parsed = crate::tracker::parse(source.as_bytes()).expect("a readable board");
        crate::tracker::view::build(
            &parsed,
            &crate::tracker::ViewFacts {
                path: "/repo/.claude/wip/sentry-triage/index.md".into(),
                topic: "sentry-triage".into(),
                version: 7,
                ..Default::default()
            },
        )
    }

    #[test]
    fn tracker_board_round_trips_with_a_board_and_with_none() {
        let json = round_trip_server(ServerMsg::TrackerBoard {
            tag: "cody-x".into(),
            board: Some(tracker_view()),
        });
        assert!(
            json.contains("Sentry triage") && json.contains("check-1"),
            "{json}"
        );

        let none = ServerMsg::TrackerBoard {
            tag: "cody-x".into(),
            board: None,
        };
        let json = round_trip_server(none.clone());
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            value.as_object().unwrap().contains_key("board") && value["board"].is_null(),
            "a focus with no tracker sends an explicit `board: null`: {json}"
        );
        assert!(matches!(
            serde_json::from_str::<ServerMsg>(&json).unwrap(),
            ServerMsg::TrackerBoard { board: None, .. }
        ));
    }

    #[test]
    fn tracker_summary_round_trips_and_carries_exactly_its_five_counts() {
        let counts = TrackerCounts {
            todo: 1,
            in_progress: 2,
            blocked: 3,
            needs_you: 4,
            done: 5,
        };
        let json = round_trip_server(ServerMsg::TrackerSummary {
            tag: "cody-x".into(),
            has_tracker: true,
            counts,
            host: None,
        });
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["counts"],
            serde_json::json!({"todo": 1, "in_progress": 2, "blocked": 3, "needs_you": 4, "done": 5})
        );
        assert_eq!(value["has_tracker"], true);
        match serde_json::from_str::<ServerMsg>(&json).unwrap() {
            ServerMsg::TrackerSummary {
                tag,
                has_tracker,
                counts: back,
                ..
            } => {
                assert_eq!((tag.as_str(), has_tracker, back), ("cody-x", true, counts));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tracker_edit_and_its_result_round_trip_with_the_wire_names() {
        let json = round_trip_client(ClientMsg::TrackerEdit {
            tag: "t".into(),
            request_id: "r1".into(),
            base_version: 7,
            base_epoch: None,
            operator_nonce: Some("n".into()),
            ops: vec![
                TrackerPaneOp::Status {
                    id: "a".into(),
                    status: "done".into(),
                },
                TrackerPaneOp::Edit {
                    id: "a".into(),
                    title: Some("T".into()),
                    text: None,
                    body: Some("".into()),
                },
                TrackerPaneOp::Add {
                    section: "now".into(),
                    title: "x".into(),
                    body: None,
                    before: Some("a".into()),
                    after: None,
                },
                TrackerPaneOp::Restore {
                    source: "- [ ] x\n".into(),
                    section: "now".into(),
                    before: None,
                    after: None,
                },
                TrackerPaneOp::ClearBadge { id: "a".into() },
                TrackerPaneOp::ResolveConflict {
                    id: "a".into(),
                    field: "status".into(),
                    keep: ConflictKeep::Losing,
                    conflict_id: Some("7.3".into()),
                    index: None,
                },
            ],
        });
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "tracker_edit");
        assert_eq!(v["ops"][0]["op"], "status");
        assert_eq!(v["ops"][4]["op"], "clear_badge");
        assert_eq!(v["ops"][5]["keep"], "losing");
        assert_eq!(v["ops"][5]["conflict_id"], "7.3");
        assert!(v["ops"][5].get("index").is_none());
        let json = round_trip_server(ServerMsg::TrackerEditResult {
            tag: "t".into(),
            request_id: "r1".into(),
            ok: false,
            error: Some(TrackerEditError {
                code: "invalid_args".into(),
                reason: Some("why".into()),
                index: Some(2),
                stale: false,
            }),
            version: 9,
            created: vec!["x-1".into()],
        });
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "tracker_edit_result");
        assert_eq!(v["error"]["index"], 2);
        assert_eq!(FEATURE_TRACKER_EDIT, "tracker_edit_v1");
    }

    #[test]
    fn ack_dropped_has_a_pinned_wire_name_and_a_capability() {
        let op: TrackerPaneOp = serde_json::from_str(r#"{"op":"ack_dropped","id":"a-1"}"#).unwrap();
        assert_eq!(op, TrackerPaneOp::AckDropped { id: "a-1".into() });
        let back = serde_json::to_value(&op).unwrap();
        assert_eq!(back, serde_json::json!({"op": "ack_dropped", "id": "a-1"}));
        // Inside a whole frame, as the Mac sends it.
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"tracker_edit","tag":"t","request_id":"r","base_version":3,"base_epoch":"e1","ops":[{"op":"ack_dropped","id":"a-1"}]}"#,
        )
        .unwrap();
        assert!(matches!(
            msg,
            ClientMsg::TrackerEdit { ref base_epoch, ref ops, .. }
                if base_epoch.as_deref() == Some("e1")
                    && ops == &vec![TrackerPaneOp::AckDropped { id: "a-1".into() }]
        ));
        assert_eq!(FEATURE_TRACKER_ACK_DROPPED, "tracker_ack_dropped_v1");
    }

    #[test]
    fn an_old_tracker_edit_without_base_epoch_still_decodes() {
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"tracker_edit","tag":"t","request_id":"r","base_version":3,"ops":[{"op":"remove","id":"a"}]}"#,
        )
        .unwrap();
        assert!(matches!(
            msg,
            ClientMsg::TrackerEdit {
                base_epoch: None,
                ..
            }
        ));
    }

    #[test]
    fn the_stale_flag_is_only_on_the_wire_when_set() {
        let plain = serde_json::to_value(TrackerEditError {
            code: "invalid_args".into(),
            reason: None,
            index: None,
            stale: false,
        })
        .unwrap();
        assert!(plain.get("stale").is_none());
        let stale = serde_json::to_value(TrackerEditError {
            code: "invalid_args".into(),
            reason: None,
            index: None,
            stale: true,
        })
        .unwrap();
        assert_eq!(stale["stale"], true);
        let old: TrackerEditError = serde_json::from_str(r#"{"code":"invalid_args"}"#).unwrap();
        assert!(!old.stale);
    }

    #[test]
    fn the_tracker_frames_use_the_type_names_the_clients_decode() {
        let board = ServerMsg::TrackerBoard {
            tag: "t".into(),
            board: None,
        };
        assert_eq!(
            serde_json::to_value(&board).unwrap()["type"],
            "tracker_board"
        );
        let summary = ServerMsg::TrackerSummary {
            tag: "t".into(),
            has_tracker: false,
            counts: TrackerCounts::default(),
            host: None,
        };
        assert_eq!(
            serde_json::to_value(&summary).unwrap()["type"],
            "tracker_summary"
        );
    }

    #[test]
    fn the_tracker_frames_decode_from_the_documented_wire_shape() {
        let board: ServerMsg =
            serde_json::from_str(r#"{"type":"tracker_board","tag":"t","board":null}"#).unwrap();
        assert!(matches!(board, ServerMsg::TrackerBoard { ref tag, board: None } if tag == "t"));

        let summary: ServerMsg = serde_json::from_str(
            r#"{"type":"tracker_summary","tag":"t","has_tracker":true,
                "counts":{"todo":0,"in_progress":1,"blocked":0,"needs_you":2,"done":3}}"#,
        )
        .unwrap();
        match summary {
            ServerMsg::TrackerSummary {
                tag,
                has_tracker,
                counts,
                ..
            } => {
                assert_eq!(tag, "t");
                assert!(has_tracker);
                assert_eq!(
                    (counts.in_progress, counts.needs_you, counts.done),
                    (1, 2, 3)
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_task_enums_use_their_documented_wire_names() {
        fn name<T: serde::Serialize>(v: &T) -> String {
            match serde_json::to_value(v).unwrap() {
                serde_json::Value::String(s) => s,
                other => panic!("not a string: {other}"),
            }
        }
        for (kind, expected) in [
            (TaskKind::Shell, "shell"),
            (TaskKind::Monitor, "monitor"),
            (TaskKind::Agent, "agent"),
            (TaskKind::Workflow, "workflow"),
            (TaskKind::Other, "other"),
        ] {
            assert_eq!(name(&kind), expected);
        }
        for (status, expected) in [
            (TaskStatus::Pending, "pending"),
            (TaskStatus::Running, "running"),
            (TaskStatus::Paused, "paused"),
            (TaskStatus::Completed, "completed"),
            (TaskStatus::Failed, "failed"),
            (TaskStatus::Stopped, "stopped"),
        ] {
            assert_eq!(name(&status), expected);
        }
        for (reason, expected) in [
            (TaskEndReason::UserStop, "user_stop"),
            (TaskEndReason::Restart, "restart"),
            (TaskEndReason::SessionEnded, "session_ended"),
            (TaskEndReason::Vanished, "vanished"),
        ] {
            assert_eq!(name(&reason), expected);
        }
    }

    #[test]
    fn a_task_list_that_names_only_the_required_fields_decodes() {
        let json = r#"{"type":"session_tasks","tag":"t","daemon_epoch":"e","tasks":[
            {"id":"t1","task_type":"","kind":"other","description":"","housekeeping":false,"status":"running","has_output":false}]}"#;
        let msg: ServerMsg = serde_json::from_str(json).unwrap();
        let ServerMsg::SessionTasks {
            session_id,
            stop_supported,
            tasks,
            ..
        } = msg
        else {
            panic!()
        };
        assert_eq!((session_id, stop_supported), (None, None));
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].run_id, None);
        assert_eq!(
            tasks[0].total_tokens, None,
            "an absent count stays absent, not zero"
        );
    }

    #[test]
    fn a_task_detail_that_names_only_its_task_decodes() {
        let msg: ServerMsg =
            serde_json::from_str(r#"{"type":"session_task_detail","tag":"t","task_id":"x"}"#)
                .unwrap();
        assert!(matches!(
            msg,
            ServerMsg::SessionTaskDetail {
                preview: None,
                progress_summary: None,
                completion_summary: None,
                prompt: None,
                ..
            }
        ));
    }

    // ── AP0b: the approval frames (golden JSON) ───────────────────────────────
    //
    // The strings below are the wire contract (design contract section 4). The Swift
    // side (`Shared/NostromoKit/.../Approvals/ApprovalWire.swift`) must decode exactly these;
    // the NostromoKit test target has no `Fixtures/` directory, so the same strings are
    // embedded here rather than shared as a file. Each is compared as a JSON value (key
    // order is not part of the contract), and decoded and re-encoded.

    use crate::approvals::display::{ApprovalDisplay, DisplayLine, LineKind, Segment, SegmentKind};
    use crate::approvals::request::{FoundRule, McpTool, Reason, ReasonKind, ToolKind};
    use crate::approvals::wire::{
        AgentWire, AnswerRefusal, ApprovalDecision, ApprovalFlags, ApprovalOption,
        ApprovalRequestWire, DecisionKind, RefusalChannel, SubagentWire,
    };

    /// An `ApprovalRequestWire` with every optional field set.
    fn full_approval_wire() -> ApprovalRequestWire {
        ApprovalRequestWire {
            request_id: "11111111-2222-3333-4444-555555555555".into(),
            tag: "cody-1".into(),
            tool_use_id: "toolu_1".into(),
            agent: AgentWire {
                name: "cody".into(),
                subagent: Some(SubagentWire {
                    agent_id: "agent_abc".into(),
                    agent_type: Some("general-purpose".into()),
                }),
            },
            tool_name: "mcp__slack__post_message".into(),
            display_name: "Post message".into(),
            tool_kind: ToolKind::Mcp,
            mcp: Some(McpTool {
                server: "slack".into(),
                tool: "post_message".into(),
            }),
            input: serde_json::json!({ "channel": "#eng", "text": "hi", "nested": { "a": [1, 2, { "b": null }] } }),
            display: ApprovalDisplay {
                lines: vec![
                    DisplayLine {
                        number: 1,
                        kind: LineKind::Json,
                        cont: false,
                        segments: vec![
                            Segment {
                                text: "{".into(),
                                kind: SegmentKind::Plain,
                                cp: None,
                            },
                            Segment {
                                text: "\u{27E8}U+202E RLO\u{27E9}".into(),
                                kind: SegmentKind::Invisible,
                                cp: Some(0x202E),
                            },
                            Segment {
                                text: "\u{e9}".into(),
                                kind: SegmentKind::NonAscii,
                                cp: Some(0xE9),
                            },
                        ],
                    },
                    DisplayLine {
                        number: 2,
                        kind: LineKind::Command,
                        cont: true,
                        segments: vec![Segment {
                            text: "&&".into(),
                            kind: SegmentKind::Separator,
                            cp: None,
                        }],
                    },
                ],
                command_count: Some(2),
                invisible_count: 1,
                non_ascii_count: 1,
                unparsed: false,
            },
            cwd: Some("/work/proj".into()),
            reason: Reason {
                kind: ReasonKind::AskRule,
                text: "your rule Bash(rm:*) in ~/.claude/settings.json".into(),
                rule: Some(FoundRule {
                    rule: "Bash(rm:*)".into(),
                    source_path: "~/.claude/settings.json".into(),
                    found_by: "nostromo".into(),
                }),
            },
            flags: ApprovalFlags {
                default_to_no: true,
                suppress_always_allow_rule: false,
                requires_user_interaction: true,
                classifier_approvable: false,
            },
            description: Some("post a message".into()),
            options: ApprovalOption::ALL.to_vec(),
            session_rule_candidates: vec![],
            created_at_ms: 1_760_000_000_000,
            deadline_at_ms: 1_760_000_900_000,
            repo_is_git: false,
            repo_root: None,
            preview: None,
            device_nonce: Default::default(),
        }
    }

    /// `full_approval_wire()` as it goes over the wire.
    const FULL_APPROVAL_WIRE_JSON: &str = r##"{
        "request_id": "11111111-2222-3333-4444-555555555555",
        "tag": "cody-1",
        "tool_use_id": "toolu_1",
        "agent": { "name": "cody", "subagent": { "agent_id": "agent_abc", "agent_type": "general-purpose" } },
        "tool_name": "mcp__slack__post_message",
        "display_name": "Post message",
        "tool_kind": "mcp",
        "mcp": { "server": "slack", "tool": "post_message" },
        "input": { "channel": "#eng", "text": "hi", "nested": { "a": [1, 2, { "b": null }] } },
        "display": {
            "lines": [
                { "number": 1, "kind": "json", "segments": [
                    { "text": "{", "kind": "plain" },
                    { "text": "⟨U+202E RLO⟩", "kind": "invisible", "cp": 8238 },
                    { "text": "é", "kind": "non_ascii", "cp": 233 }
                ] },
                { "number": 2, "kind": "command", "cont": true, "segments": [ { "text": "&&", "kind": "separator" } ] }
            ],
            "command_count": 2,
            "invisible_count": 1,
            "non_ascii_count": 1,
            "unparsed": false
        },
        "cwd": "/work/proj",
        "reason": {
            "kind": "ask_rule",
            "text": "your rule Bash(rm:*) in ~/.claude/settings.json",
            "rule": { "rule": "Bash(rm:*)", "source_path": "~/.claude/settings.json", "found_by": "nostromo" }
        },
        "flags": {
            "default_to_no": true,
            "suppress_always_allow_rule": false,
            "requires_user_interaction": true,
            "classifier_approvable": false
        },
        "description": "post a message",
        "options": ["allow_once", "deny", "deny_and_stop", "deny_with_note"],
        "session_rule_candidates": [],
        "created_at_ms": 1760000000000,
        "deadline_at_ms": 1760000900000
    }"##;

    /// An `ApprovalRequestWire` with only what is required.
    fn minimal_approval_wire() -> ApprovalRequestWire {
        ApprovalRequestWire {
            request_id: "r-min".into(),
            tag: "t".into(),
            tool_use_id: "toolu_2".into(),
            agent: AgentWire {
                name: "cody".into(),
                subagent: None,
            },
            tool_name: "Bash".into(),
            display_name: "Bash".into(),
            tool_kind: ToolKind::Bash,
            mcp: None,
            input: serde_json::json!({ "command": "ls" }),
            display: ApprovalDisplay {
                lines: vec![],
                command_count: None,
                invisible_count: 0,
                non_ascii_count: 0,
                unparsed: false,
            },
            cwd: None,
            reason: Reason {
                kind: ReasonKind::Other,
                text: "Claude Code asked for approval".into(),
                rule: None,
            },
            flags: ApprovalFlags::default(),
            description: None,
            options: vec![ApprovalOption::AllowOnce, ApprovalOption::Deny],
            session_rule_candidates: vec![],
            created_at_ms: 1,
            deadline_at_ms: 2,
            repo_is_git: false,
            repo_root: None,
            preview: None,
            device_nonce: Default::default(),
        }
    }

    const MINIMAL_APPROVAL_WIRE_JSON: &str = r##"{
        "request_id": "r-min",
        "tag": "t",
        "tool_use_id": "toolu_2",
        "agent": { "name": "cody" },
        "tool_name": "Bash",
        "display_name": "Bash",
        "tool_kind": "bash",
        "input": { "command": "ls" },
        "display": { "lines": [], "invisible_count": 0, "non_ascii_count": 0, "unparsed": false },
        "reason": { "kind": "other", "text": "Claude Code asked for approval" },
        "flags": {
            "default_to_no": false,
            "suppress_always_allow_rule": false,
            "requires_user_interaction": false,
            "classifier_approvable": false
        },
        "options": ["allow_once", "deny"],
        "session_rule_candidates": [],
        "created_at_ms": 1,
        "deadline_at_ms": 2
    }"##;

    fn json(text: &str) -> serde_json::Value {
        serde_json::from_str(text).unwrap_or_else(|e| panic!("bad golden JSON ({e}): {text}"))
    }

    /// `msg` encodes to exactly `golden`, and `golden` decodes to a message that encodes the same.
    #[track_caller]
    fn assert_server_golden(msg: ServerMsg, golden: &str) {
        let encoded = serde_json::to_value(&msg).unwrap();
        assert_eq!(encoded, json(golden), "encoding changed: {encoded}");
        let decoded: ServerMsg = serde_json::from_str(golden)
            .unwrap_or_else(|e| panic!("golden does not decode ({e}): {golden}"));
        assert_eq!(
            serde_json::to_value(&decoded).unwrap(),
            json(golden),
            "decode then encode is not the identity"
        );
    }

    #[track_caller]
    fn assert_client_golden(msg: ClientMsg, golden: &str) {
        let encoded = serde_json::to_value(&msg).unwrap();
        assert_eq!(encoded, json(golden), "encoding changed: {encoded}");
        let decoded: ClientMsg = serde_json::from_str(golden)
            .unwrap_or_else(|e| panic!("golden does not decode ({e}): {golden}"));
        assert_eq!(
            serde_json::to_value(&decoded).unwrap(),
            json(golden),
            "decode then encode is not the identity"
        );
    }

    #[test]
    fn approval_request_with_every_field_populated_has_this_exact_wire_form() {
        let golden = format!(
            r#"{{"type":"approval_request","tag":"cody-1","request":{FULL_APPROVAL_WIRE_JSON}}}"#
        );
        assert_server_golden(
            ServerMsg::ApprovalRequest {
                tag: "cody-1".into(),
                request: full_approval_wire(),
            },
            &golden,
        );
        round_trip_server(ServerMsg::ApprovalRequest {
            tag: "cody-1".into(),
            request: full_approval_wire(),
        });
    }

    #[test]
    fn approval_request_with_only_the_required_fields_omits_the_optional_keys() {
        let golden = format!(
            r#"{{"type":"approval_request","tag":"t","request":{MINIMAL_APPROVAL_WIRE_JSON}}}"#
        );
        assert_server_golden(
            ServerMsg::ApprovalRequest {
                tag: "t".into(),
                request: minimal_approval_wire(),
            },
            &golden,
        );
        let v = serde_json::to_value(minimal_approval_wire()).unwrap();
        for key in ["mcp", "cwd", "description"] {
            assert!(
                v.get(key).is_none(),
                "an absent {key} is omitted, not null: {v}"
            );
        }
    }

    #[test]
    fn the_wire_input_is_the_clis_input_untouched_whatever_shape_it_has() {
        for input in [
            serde_json::json!("a bare string"),
            serde_json::json!(null),
            serde_json::json!([1, "two", { "three": [] }]),
            serde_json::json!({ "zeta": 1, "alpha": { "b": [true, null, 1.5e300, "\u{202E}x"] } }),
        ] {
            let mut wire = minimal_approval_wire();
            wire.input = input.clone();
            let v = serde_json::to_value(ServerMsg::ApprovalRequest {
                tag: "t".into(),
                request: wire,
            })
            .unwrap();
            assert_eq!(v["request"]["input"], input);
        }
    }

    #[test]
    fn approvals_snapshot_has_this_exact_wire_form_empty_and_full() {
        assert_server_golden(
            ServerMsg::ApprovalsSnapshot { requests: vec![] },
            r#"{"type":"approvals_snapshot","requests":[]}"#,
        );
        let golden = format!(
            r#"{{"type":"approvals_snapshot","requests":[{FULL_APPROVAL_WIRE_JSON},{MINIMAL_APPROVAL_WIRE_JSON}]}}"#
        );
        assert_server_golden(
            ServerMsg::ApprovalsSnapshot {
                requests: vec![full_approval_wire(), minimal_approval_wire()],
            },
            &golden,
        );
    }

    #[test]
    fn approval_resolved_has_this_exact_wire_form_with_and_without_by_window() {
        assert_server_golden(
            ServerMsg::ApprovalResolved {
                tag: "cody-1".into(),
                request_id: "r1".into(),
                outcome: "allowed_once".into(),
                by_window: Some("win-1".into()),
                at_ms: 1_760_000_000_123,
                tool_use_id: None,
                by_device: None,
            },
            r#"{"type":"approval_resolved","tag":"cody-1","request_id":"r1","outcome":"allowed_once","by_window":"win-1","at_ms":1760000000123}"#,
        );
        assert_server_golden(
            ServerMsg::ApprovalResolved {
                tag: "cody-1".into(),
                request_id: "r1".into(),
                outcome: "timed_out".into(),
                by_window: None,
                at_ms: 7,
                tool_use_id: None,
                by_device: None,
            },
            r#"{"type":"approval_resolved","tag":"cody-1","request_id":"r1","outcome":"timed_out","at_ms":7}"#,
        );
        assert_server_golden(
            ServerMsg::ApprovalResolved {
                tag: "cody-1".into(),
                request_id: "r1".into(),
                outcome: "allowed_by_session_rule".into(),
                by_window: None,
                at_ms: 7,
                tool_use_id: Some("toolu_1".into()),
                by_device: None,
            },
            r#"{"type":"approval_resolved","tag":"cody-1","request_id":"r1","outcome":"allowed_by_session_rule","at_ms":7,"tool_use_id":"toolu_1"}"#,
        );
    }

    #[test]
    fn session_rule_frames_have_these_exact_wire_forms() {
        use crate::approvals::rules::CandidateKind;
        use crate::approvals::wire::{
            ApprovalDecision, DecisionKind, SessionRuleCandidateWire, SessionRuleWire,
        };
        assert_server_golden(
            ServerMsg::ApprovalSessionRules {
                tag: "cody-1".into(),
                rules: vec![SessionRuleWire {
                    id: "rule-1".into(),
                    rule_text: "Bash(rm -rf ~/Library/Caches/:*)".into(),
                    summary: "s".into(),
                    kind: CandidateKind::PathPrefix,
                    created_at_ms: 5,
                    uses: 2,
                    agent_id: None,
                }],
            },
            r#"{"type":"approval_session_rules","tag":"cody-1","rules":[{"id":"rule-1","rule_text":"Bash(rm -rf ~/Library/Caches/:*)","summary":"s","kind":"path_prefix","created_at_ms":5,"uses":2}]}"#,
        );
        assert_server_golden(
            ServerMsg::ApprovalSessionRules {
                tag: "cody-1".into(),
                rules: vec![],
            },
            r#"{"type":"approval_session_rules","tag":"cody-1","rules":[]}"#,
        );
        let candidate = SessionRuleCandidateWire {
            id: "c1".into(),
            rule_text: "Bash(ls /a/b)".into(),
            summary: "Allows exactly this command again".into(),
            kind: CandidateKind::Exact,
            overrides: Some("Bash(ls:*)".into()),
        };
        assert_eq!(
            serde_json::to_string(&candidate).unwrap(),
            r#"{"id":"c1","rule_text":"Bash(ls /a/b)","summary":"Allows exactly this command again","kind":"exact","overrides":"Bash(ls:*)"}"#
        );
        assert_eq!(
            serde_json::to_string(&ClientMsg::ApprovalAnswer {
                request_id: "r1".into(),
                decision: ApprovalDecision {
                    kind: DecisionKind::AllowSession,
                    note: None,
                    answers: None,
                    candidate_id: Some("c1".into()),
                    rule_text: Some("Bash(ls /a/b)".into()),
                    scope: None,
                },
                window_id: "w".into(),
                operator_nonce: None,
            })
            .unwrap(),
            r#"{"type":"approval_answer","request_id":"r1","decision":{"kind":"allow_session","candidate_id":"c1","rule_text":"Bash(ls /a/b)"},"window_id":"w"}"#
        );
        assert_eq!(
            serde_json::to_string(&ClientMsg::ApprovalRevokeSessionRule {
                tag: "cody-1".into(),
                rule_id: "rule-1".into(),
                operator_nonce: Some("n".into()),
            })
            .unwrap(),
            r#"{"type":"approval_revoke_session_rule","tag":"cody-1","rule_id":"rule-1","operator_nonce":"n"}"#
        );
    }

    #[test]
    fn approval_pending_has_this_exact_wire_form_and_carries_nothing_but_a_tag_and_a_count() {
        assert_server_golden(
            ServerMsg::ApprovalPending {
                tag: "cody-1".into(),
                count: 2,
                host: None,
                devices_may_answer: false,
                agent_class: None,
                repo: None,
                repo_owner: None,
            },
            r#"{"type":"approval_pending","tag":"cody-1","count":2}"#,
        );
        let v = serde_json::to_value(ServerMsg::ApprovalPending {
            tag: "cody-1".into(),
            count: 0,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        })
        .unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["count", "tag", "type"],
            "the only approval frame a LAN peer may see has no room for content"
        );
    }

    #[test]
    fn approval_guard_blocked_has_this_exact_wire_form() {
        assert_server_golden(
            ServerMsg::ApprovalGuardBlocked {
                tag: "cody-1".into(),
                tool_use_id: "toolu_9".into(),
                entry_id: "entry-1".into(),
                at_ms: 5,
                summary: "Bash ecs_connect".into(),
            },
            r#"{"type":"approval_guard_blocked","tag":"cody-1","tool_use_id":"toolu_9","entry_id":"entry-1","at_ms":5,"summary":"Bash ecs_connect"}"#,
        );
    }

    fn sample_preview() -> crate::approvals::wire::ApprovalPreviewWire {
        use crate::approvals::wire::*;
        ApprovalPreviewWire {
            state: PreviewState::Partial,
            targets: vec![PreviewTargetWire {
                command: PreviewCommand::Rm,
                path: Some("/tmp/x".into()),
                cant_resolve: None,
                why: None,
                relative: true,
                exists: Some(true),
                kind: Some(PreviewKind::Dir),
                dirs: Some(3),
                files: Some(41208),
                bytes: Some(1_200_000_000),
                at_least: true,
                flags: vec![PreviewFlag::OutsideCwd],
                dest: None,
            }],
            more: 2,
        }
    }

    #[test]
    fn approval_preview_has_this_exact_wire_form() {
        assert_server_golden(
            ServerMsg::ApprovalPreview {
                tag: "cody-1".into(),
                request_id: "r1".into(),
                preview: sample_preview(),
            },
            r#"{"type":"approval_preview","tag":"cody-1","request_id":"r1","preview":{"state":"partial","targets":[{"command":"rm","path":"/tmp/x","relative":true,"exists":true,"kind":"dir","dirs":3,"files":41208,"bytes":1200000000,"at_least":true,"flags":["outside_cwd"]}],"more":2}}"#,
        );
    }

    #[test]
    fn approval_request_carries_a_preview_only_when_it_has_one() {
        let without = serde_json::to_value(ServerMsg::ApprovalRequest {
            tag: "cody-1".into(),
            request: minimal_approval_wire(),
        })
        .unwrap();
        assert!(without["request"].get("preview").is_none());
        let mut wire = minimal_approval_wire();
        wire.preview = Some(sample_preview());
        let with = serde_json::to_value(ServerMsg::ApprovalRequest {
            tag: "cody-1".into(),
            request: wire,
        })
        .unwrap();
        assert_eq!(with["request"]["preview"]["state"], "partial");
        let back: ServerMsg = serde_json::from_value(with).unwrap();
        let ServerMsg::ApprovalRequest { request, .. } = back else {
            panic!()
        };
        assert_eq!(request.preview, Some(sample_preview()));
    }

    #[test]
    fn approval_answer_refused_has_this_exact_wire_form_with_and_without_an_outcome() {
        assert_server_golden(
            ServerMsg::ApprovalAnswerRefused {
                request_id: "r1".into(),
                code: AnswerRefusal::AlreadyResolved,
                outcome: Some("allowed_once".into()),
                reason: None,
            },
            r#"{"type":"approval_answer_refused","request_id":"r1","code":"already_resolved","outcome":"allowed_once"}"#,
        );
        for (code, name) in [
            (
                AnswerRefusal::RequiresSecureConnection,
                "requires_secure_connection",
            ),
            (AnswerRefusal::NotOperatorApp, "not_operator_app"),
            (AnswerRefusal::UnknownRequest, "unknown_request"),
        ] {
            assert_server_golden(
                ServerMsg::ApprovalAnswerRefused {
                    request_id: "r1".into(),
                    code,
                    outcome: None,
                    reason: None,
                },
                &format!(
                    r#"{{"type":"approval_answer_refused","request_id":"r1","code":"{name}"}}"#
                ),
            );
            assert_eq!(
                code.as_str(),
                name,
                "the audit log writes the same code the wire carries"
            );
        }
    }

    #[test]
    fn approvals_log_request_id_and_row_time_have_this_exact_wire_form() {
        assert_client_golden(
            ClientMsg::ApprovalsLogQuery {
                tag: None,
                outcome: None,
                since_ms: None,
                limit: 100,
                cursor: Some("abc".into()),
                request_id: Some("log-7".into()),
                operator_nonce: Some("n".into()),
            },
            r#"{"type":"approvals_log_query","limit":100,"cursor":"abc","request_id":"log-7","operator_nonce":"n"}"#,
        );
        assert_client_golden(
            ClientMsg::ApprovalsLogEntry {
                id: "e1".into(),
                ts_ms: Some(1_700_000_000_500),
                operator_nonce: Some("n".into()),
            },
            r#"{"type":"approvals_log_entry","id":"e1","ts_ms":1700000000500,"operator_nonce":"n"}"#,
        );
        assert_server_golden(
            ServerMsg::ApprovalsLogPage {
                rows: vec![],
                next_cursor: Some("c".into()),
                request_id: Some("log-7".into()),
            },
            r#"{"type":"approvals_log_page","rows":[],"next_cursor":"c","request_id":"log-7"}"#,
        );
        // Frames from an app or daemon that does not know the fields still read.
        let old_query: ClientMsg =
            serde_json::from_str(r#"{"type":"approvals_log_query","limit":10}"#).unwrap();
        assert!(matches!(
            old_query,
            ClientMsg::ApprovalsLogQuery {
                request_id: None,
                ..
            }
        ));
        let old_entry: ClientMsg =
            serde_json::from_str(r#"{"type":"approvals_log_entry","id":"e1"}"#).unwrap();
        assert!(matches!(
            old_entry,
            ClientMsg::ApprovalsLogEntry { ts_ms: None, .. }
        ));
        let old_page: ServerMsg =
            serde_json::from_str(r#"{"type":"approvals_log_page","rows":[]}"#).unwrap();
        assert!(matches!(
            old_page,
            ServerMsg::ApprovalsLogPage {
                request_id: None,
                ..
            }
        ));
    }

    #[test]
    fn approvals_log_frames_have_this_exact_wire_form() {
        use crate::approvals::audit::{LogDetail, LogRow, RowKind};
        use crate::approvals::wire::{ApprovalsLogDetail, ApprovalsLogRow};
        let ts = chrono::DateTime::from_timestamp_millis(1_700_000_000_000).unwrap();
        assert_client_golden(
            ClientMsg::ApprovalsLogQuery {
                tag: Some("cody-1".into()),
                outcome: Some("denied".into()),
                since_ms: Some(5),
                limit: 50,
                cursor: Some("abc".into()),
                request_id: None,
                operator_nonce: Some("n".into()),
            },
            r#"{"type":"approvals_log_query","tag":"cody-1","outcome":"denied","since_ms":5,"limit":50,"cursor":"abc","operator_nonce":"n"}"#,
        );
        assert_client_golden(
            ClientMsg::ApprovalsLogQuery {
                tag: None,
                outcome: None,
                since_ms: None,
                limit: 10,
                cursor: None,
                request_id: None,
                operator_nonce: None,
            },
            r#"{"type":"approvals_log_query","limit":10}"#,
        );
        assert_client_golden(
            ClientMsg::ApprovalsLogEntry {
                id: "e1".into(),
                ts_ms: None,
                operator_nonce: Some("n".into()),
            },
            r#"{"type":"approvals_log_entry","id":"e1","operator_nonce":"n"}"#,
        );
        let row = LogRow {
            row_id: "r1".into(),
            kind: RowKind::Request,
            ts,
            tag: Some("cody-1".into()),
            session_id: None,
            tool_use_id: Some("toolu_1".into()),
            request_id: Some("r1".into()),
            entry_ids: vec!["e1".into(), "e2".into()],
            agent: None,
            subagent: None,
            tool_name: Some("Bash".into()),
            summary: "ls".into(),
            outcome: Some("denied".into()),
            by_window: None,
            latency_ms: Some(7),
            refusal_code: None,
            rule_label: None,
        };
        assert_server_golden(
            ServerMsg::ApprovalsLogPage {
                rows: vec![ApprovalsLogRow {
                    row,
                    sensitive: false,
                }],
                next_cursor: Some("c".into()),
                request_id: None,
            },
            r#"{"type":"approvals_log_page","rows":[{"row_id":"r1","kind":"request","ts":"2023-11-14T22:13:20Z","tag":"cody-1","tool_use_id":"toolu_1","request_id":"r1","entry_ids":["e1","e2"],"tool_name":"Bash","summary":"ls","outcome":"denied","latency_ms":7,"sensitive":false}],"next_cursor":"c"}"#,
        );
        assert_server_golden(
            ServerMsg::ApprovalsLogPage {
                rows: vec![],
                next_cursor: None,
                request_id: None,
            },
            r#"{"type":"approvals_log_page","rows":[]}"#,
        );
        let detail = LogDetail {
            id: "e1".into(),
            kind: RowKind::Request,
            event: "request".into(),
            ts,
            tag: None,
            request_id: None,
            tool_name: Some("Bash".into()),
            input: Some(serde_json::json!({"command": "ls"})),
            display_text: None,
            reason: None,
            flags: None,
            options: None,
            cli_request: None,
            outcome: None,
            by_window: None,
            latency_ms: None,
            rule: None,
            detail: None,
            refusal_code: None,
            peer: None,
            channel: None,
            control: None,
        };
        assert_server_golden(
            ServerMsg::ApprovalsLogDetail {
                id: "e1".into(),
                detail: Some(ApprovalsLogDetail {
                    detail,
                    sensitive: true,
                }),
            },
            r#"{"type":"approvals_log_detail","id":"e1","detail":{"id":"e1","kind":"request","event":"request","ts":"2023-11-14T22:13:20Z","tool_name":"Bash","input":{"command":"ls"},"sensitive":true}}"#,
        );
        assert_server_golden(
            ServerMsg::ApprovalsLogDetail {
                id: "x".into(),
                detail: None,
            },
            r#"{"type":"approvals_log_detail","id":"x"}"#,
        );
        assert_server_golden(
            ServerMsg::ApprovalsLogRefused {
                code: "bad_cursor".into(),
                request_id: Some("log-7".into()),
            },
            r#"{"type":"approvals_log_refused","code":"bad_cursor","request_id":"log-7"}"#,
        );
    }

    #[test]
    fn approval_answer_has_this_exact_wire_form_for_every_decision_kind() {
        assert_client_golden(
            ClientMsg::ApprovalAnswer {
                request_id: "r1".into(),
                decision: ApprovalDecision {
                    kind: DecisionKind::AllowOnce,
                    note: None,
                    answers: None,
                    candidate_id: None,
                    rule_text: None,
                    scope: None,
                },
                window_id: "win-1".into(),
                operator_nonce: Some("ab12".into()),
            },
            r#"{"type":"approval_answer","request_id":"r1","decision":{"kind":"allow_once"},"window_id":"win-1","operator_nonce":"ab12"}"#,
        );
        assert_client_golden(
            ClientMsg::ApprovalAnswer {
                request_id: "r1".into(),
                decision: ApprovalDecision {
                    kind: DecisionKind::Deny,
                    note: Some("use /tmp/y".into()),
                    answers: None,
                    candidate_id: None,
                    rule_text: None,
                    scope: None,
                },
                window_id: "win-1".into(),
                operator_nonce: Some("ab12".into()),
            },
            r#"{"type":"approval_answer","request_id":"r1","decision":{"kind":"deny","note":"use /tmp/y"},"window_id":"win-1","operator_nonce":"ab12"}"#,
        );
        assert_client_golden(
            ClientMsg::ApprovalAnswer {
                request_id: "r1".into(),
                decision: ApprovalDecision {
                    kind: DecisionKind::DenyAndStop,
                    note: None,
                    answers: None,
                    candidate_id: None,
                    rule_text: None,
                    scope: None,
                },
                window_id: "win-2".into(),
                operator_nonce: None,
            },
            r#"{"type":"approval_answer","request_id":"r1","decision":{"kind":"deny_and_stop"},"window_id":"win-2"}"#,
        );
    }

    #[test]
    fn an_approval_answer_without_a_nonce_still_decodes_and_the_daemon_refuses_it_later() {
        // A Mac older than the nonce sends none: the frame must decode (so it can be refused
        // by name and logged), never be dropped as malformed.
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"approval_answer","request_id":"r1","decision":{"kind":"allow_once"},"window_id":"w"}"#,
        )
        .unwrap();
        assert!(
            matches!(
                msg,
                ClientMsg::ApprovalAnswer {
                    operator_nonce: None,
                    ..
                }
            ),
            "{msg:?}"
        );
    }

    #[test]
    fn an_unknown_decision_kind_does_not_decode_so_it_can_never_be_read_as_an_allow() {
        for kind in [
            "allow",
            "approve",
            "",
            "ALLOW_ONCE",
            "ALLOW_SESSION",
            "ALLOW_ALWAYS",
            "always",
        ] {
            let text = format!(
                r#"{{"type":"approval_answer","request_id":"r1","decision":{{"kind":"{kind}"}},"window_id":"w"}}"#
            );
            assert!(
                serde_json::from_str::<ClientMsg>(&text).is_err(),
                "{kind:?} must not decode"
            );
        }
    }

    #[test]
    fn allow_session_decodes_with_its_candidate_and_text() {
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"approval_answer","request_id":"r1","decision":{"kind":"allow_session","candidate_id":"c1","rule_text":"Bash(ls /a/b)"},"window_id":"w"}"#,
        )
        .unwrap();
        match msg {
            ClientMsg::ApprovalAnswer { decision, .. } => {
                assert_eq!(
                    decision.kind,
                    crate::approvals::wire::DecisionKind::AllowSession
                );
                assert_eq!(decision.candidate_id.as_deref(), Some("c1"));
                assert_eq!(decision.rule_text.as_deref(), Some("Bash(ls /a/b)"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn claude_login_state_has_this_exact_wire_form() {
        assert_server_golden(
            ServerMsg::ClaudeLoginState {
                needs_login: true,
                claude_bin: Some("/opt/homebrew/bin/claude".into()),
                watch: ClaudeLoginWatch::Keychain,
                sessions: vec![ClaudeLoginSession {
                    tag: "cody-1".into(),
                    hold_id: Some("7d0a1c2e-0000-4000-8000-000000000001".into()),
                    phase: ClaudeLoginPhase::Waiting,
                    queued: 3,
                    failed_at: "2026-10-18T20:04:09Z".into(),
                    auto_resends_left: 3,
                }],
            },
            r#"{"type":"claude_login_state","needs_login":true,"claude_bin":"/opt/homebrew/bin/claude","watch":"keychain","sessions":[{"tag":"cody-1","hold_id":"7d0a1c2e-0000-4000-8000-000000000001","phase":"waiting","queued":3,"failed_at":"2026-10-18T20:04:09Z","auto_resends_left":3}]}"#,
        );
        assert_server_golden(
            ServerMsg::ClaudeLoginState {
                needs_login: false,
                claude_bin: None,
                watch: ClaudeLoginWatch::Unavailable,
                sessions: vec![],
            },
            r#"{"type":"claude_login_state","needs_login":false,"watch":"unavailable","sessions":[]}"#,
        );
    }

    #[test]
    fn claude_login_phases_have_these_wire_names_and_a_paused_entry_has_no_hold_id() {
        for (phase, name) in [
            (ClaudeLoginPhase::Waiting, "waiting"),
            (ClaudeLoginPhase::Resending, "resending"),
            (ClaudeLoginPhase::NotResendable, "not_resendable"),
            (ClaudeLoginPhase::PausedNoHold, "paused_no_hold"),
        ] {
            let entry = ClaudeLoginSession {
                tag: "t".into(),
                hold_id: None,
                phase,
                queued: 0,
                failed_at: "2026-10-18T20:04:09Z".into(),
                auto_resends_left: 0,
            };
            let v = serde_json::to_value(&entry).unwrap();
            assert_eq!(v["phase"], name);
            assert!(v.get("hold_id").is_none(), "{v}");
            assert_eq!(
                serde_json::from_value::<ClaudeLoginSession>(v).unwrap(),
                entry
            );
        }
    }

    #[test]
    fn claude_login_action_has_this_exact_wire_form() {
        assert_client_golden(
            ClientMsg::ClaudeLoginAction {
                action: ClaudeLoginActionKind::Retry,
                tag: "cody-1".into(),
                hold_id: Some("7d0a1c2e-0000-4000-8000-000000000001".into()),
                operator_nonce: Some("ab12".into()),
            },
            r#"{"type":"claude_login_action","action":"retry","tag":"cody-1","hold_id":"7d0a1c2e-0000-4000-8000-000000000001","operator_nonce":"ab12"}"#,
        );
        assert_client_golden(
            ClientMsg::ClaudeLoginAction {
                action: ClaudeLoginActionKind::Discard,
                tag: "cody-1".into(),
                hold_id: None,
                operator_nonce: None,
            },
            r#"{"type":"claude_login_action","action":"discard","tag":"cody-1"}"#,
        );
    }

    #[test]
    fn a_claude_login_action_without_a_nonce_still_decodes_and_the_daemon_refuses_it_later() {
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"claude_login_action","action":"retry","tag":"t","hold_id":"h"}"#,
        )
        .unwrap();
        assert!(
            matches!(
                msg,
                ClientMsg::ClaudeLoginAction {
                    operator_nonce: None,
                    ..
                }
            ),
            "{msg:?}"
        );
        assert!(serde_json::from_str::<ClientMsg>(
            r#"{"type":"claude_login_action","action":"resend","tag":"t"}"#
        )
        .is_err());
    }

    #[test]
    fn the_protocol_version_is_unchanged_by_the_claude_login_frames() {
        assert_eq!(PROTOCOL_VERSION, 4);
        assert_eq!(FEATURE_LOGIN, "claude_login_v1");
    }

    #[test]
    fn approval_refusal_report_has_this_exact_wire_form_for_every_channel() {
        for (channel, name) in [
            (RefusalChannel::AppControl, "app_control"),
            (RefusalChannel::Accessibility, "accessibility"),
            (RefusalChannel::Unknown, "unknown"),
        ] {
            assert_client_golden(
                ClientMsg::ApprovalRefusalReport {
                    request_id: Some("r1".into()),
                    control: "allow_once".into(),
                    channel,
                },
                &format!(
                    r#"{{"type":"approval_refusal_report","request_id":"r1","control":"allow_once","channel":"{name}"}}"#
                ),
            );
            assert_eq!(channel.as_str(), name);
        }
        assert_client_golden(
            ClientMsg::ApprovalRefusalReport {
                request_id: None,
                control: "deny".into(),
                channel: RefusalChannel::Accessibility,
            },
            r#"{"type":"approval_refusal_report","control":"deny","channel":"accessibility"}"#,
        );
    }

    #[test]
    fn welcome_with_the_approvals_feature_has_this_exact_wire_form() {
        assert_server_golden(
            ServerMsg::Welcome {
                protocol_version: PROTOCOL_VERSION,
                daemon_pid: 9,
                features: vec!["work".into(), "approvals_v1".into()],
                operator_nonce: Some("cd34".into()),
                enabled_agents: None,
                disabled_agents: None,
                seq_epoch: None,
                host: None,
            },
            r#"{"type":"welcome","protocol_version":4,"daemon_pid":9,"features":["work","approvals_v1"],"operator_nonce":"cd34"}"#,
        );
    }

    #[test]
    fn welcome_with_enabled_agents_has_this_exact_wire_form() {
        assert_server_golden(
            ServerMsg::Welcome {
                protocol_version: PROTOCOL_VERSION,
                daemon_pid: 9,
                features: vec![],
                operator_nonce: None,
                enabled_agents: Some(vec!["mother".into(), "teri".into()]),
                disabled_agents: Some(vec!["fred".into(), "perri".into()]),
                seq_epoch: None,
                host: None,
            },
            r#"{"type":"welcome","protocol_version":4,"daemon_pid":9,"enabled_agents":["mother","teri"],"disabled_agents":["fred","perri"]}"#,
        );
    }

    #[test]
    fn welcome_with_nothing_disabled_says_so_with_an_empty_list() {
        assert_server_golden(
            ServerMsg::Welcome {
                protocol_version: PROTOCOL_VERSION,
                daemon_pid: 9,
                features: vec![],
                operator_nonce: None,
                enabled_agents: None,
                disabled_agents: Some(vec![]),
                seq_epoch: None,
                host: None,
            },
            r#"{"type":"welcome","protocol_version":4,"daemon_pid":9,"disabled_agents":[]}"#,
        );
    }

    #[test]
    fn welcome_without_disabled_agents_decodes_as_none_and_an_unknown_field_is_ignored() {
        let msg: ServerMsg = serde_json::from_str(
            r#"{"type":"welcome","protocol_version":4,"daemon_pid":9,"enabled_agents":["mother"]}"#,
        )
        .unwrap();
        match msg {
            ServerMsg::Welcome {
                disabled_agents,
                enabled_agents,
                ..
            } => {
                assert_eq!(
                    disabled_agents, None,
                    "an older daemon says nothing about what is off"
                );
                assert_eq!(enabled_agents, Some(vec!["mother".to_string()]));
            }
            other => panic!("{other:?}"),
        }
        let msg: ServerMsg = serde_json::from_str(
            r#"{"type":"welcome","protocol_version":4,"daemon_pid":9,"disabled_agents":["fred"],"someday":1}"#,
        )
        .unwrap();
        match msg {
            ServerMsg::Welcome {
                disabled_agents, ..
            } => assert_eq!(disabled_agents, Some(vec!["fred".to_string()])),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn welcome_without_enabled_agents_decodes_as_none() {
        let msg: ServerMsg =
            serde_json::from_str(r#"{"type":"welcome","protocol_version":4,"daemon_pid":9}"#)
                .unwrap();
        match msg {
            ServerMsg::Welcome { enabled_agents, .. } => assert_eq!(enabled_agents, None),
            other => panic!("{other:?}"),
        }
    }

    // ── Subscribe.renders_approvals (mirrors renders_decisions) ──────────────────

    #[test]
    fn subscribe_without_a_renders_approvals_key_decodes_as_false() {
        let msg: ClientMsg = serde_json::from_str(r#"{"type":"subscribe","topics":[]}"#).unwrap();
        match msg {
            ClientMsg::Subscribe {
                renders_approvals, ..
            } => {
                assert!(
                    !renders_approvals,
                    "an absent renders_approvals key must decode to false, never to true"
                );
            }
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    #[test]
    fn subscribe_with_renders_decisions_but_no_renders_approvals_key_is_not_a_presenter_claim() {
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"subscribe","topics":["decision"],"renders_decisions":true}"#,
        )
        .unwrap();
        match msg {
            ClientMsg::Subscribe {
                renders_decisions,
                renders_approvals,
                ..
            } => {
                assert!(renders_decisions);
                assert!(
                    !renders_approvals,
                    "claiming to render decisions says nothing about approvals"
                );
            }
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    #[test]
    fn subscribe_with_renders_approvals_true_decodes_true() {
        let msg: ClientMsg =
            serde_json::from_str(r#"{"type":"subscribe","topics":[],"renders_approvals":true}"#)
                .unwrap();
        match msg {
            ClientMsg::Subscribe {
                renders_approvals,
                renders_decisions,
                ..
            } => {
                assert!(renders_approvals);
                assert!(!renders_decisions, "the two claims are independent");
            }
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    #[test]
    fn subscribe_with_renders_approvals_false_decodes_false() {
        let msg: ClientMsg =
            serde_json::from_str(r#"{"type":"subscribe","topics":[],"renders_approvals":false}"#)
                .unwrap();
        match msg {
            ClientMsg::Subscribe {
                renders_approvals, ..
            } => assert!(!renders_approvals),
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    #[test]
    fn encoding_subscribe_includes_an_explicit_renders_approvals_key_either_way() {
        for value in [false, true] {
            let msg = ClientMsg::Subscribe {
                topics: vec![],
                renders_decisions: false,
                renders_approvals: value,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            };
            round_trip_client(msg.clone());
            assert_client_golden(
                msg,
                &format!(
                    r#"{{"type":"subscribe","topics":[],"renders_decisions":false,"renders_approvals":{value}}}"#
                ),
            );
        }
    }

    // ── BA1: the task verbs and their results (golden JSON) ───────────────────
    //
    // The Swift decoders and encoders (`TaskWire.swift`, `ClientMsg.swift`, and the Mac app's
    // `NostromodClient`) are tested against these exact strings.

    #[test]
    fn the_stop_verb_has_this_exact_wire_form() {
        assert_client_golden(
            ClientMsg::SessionTaskStop {
                request_id: "r1".into(),
                tag: "cody-1".into(),
                task_id: "b7k2m9x1a".into(),
            },
            r#"{"type":"session_task_stop","request_id":"r1","tag":"cody-1","task_id":"b7k2m9x1a"}"#,
        );
    }

    #[test]
    fn the_mcp_verb_and_its_result_have_this_wire_form() {
        assert_client_golden(
            ClientMsg::SessionMcp {
                request_id: "m1".into(),
                tag: "cody-1".into(),
                action: McpAction::Toggle,
                server: Some("gh".into()),
                enabled: Some(false),
            },
            r#"{"type":"session_mcp","request_id":"m1","tag":"cody-1","action":"toggle","server":"gh","enabled":false}"#,
        );
        let msg: ServerMsg = serde_json::from_str(
            r#"{"type":"session_mcp_result","request_id":"m1","tag":"t","action":"status","outcome":"ok","servers":[{"name":"a","status":"weird"}]}"#,
        )
        .unwrap();
        assert!(matches!(
            msg,
            ServerMsg::SessionMcpResult { servers: Some(ref s), .. } if s[0].status == "weird" && s[0].tool_count.is_none()
        ));
    }

    #[test]
    fn an_unknown_mcp_action_or_outcome_decodes_as_unknown() {
        let c: ClientMsg = serde_json::from_str(
            r#"{"type":"session_mcp","request_id":"m","tag":"t","action":"authenticate"}"#,
        )
        .unwrap();
        assert!(matches!(
            c,
            ClientMsg::SessionMcp {
                action: McpAction::Unknown,
                server: None,
                enabled: None,
                ..
            }
        ));
        let s: ServerMsg = serde_json::from_str(
            r#"{"type":"session_mcp_result","request_id":"m","tag":"t","action":"status","outcome":"brand_new"}"#,
        )
        .unwrap();
        assert!(matches!(
            s,
            ServerMsg::SessionMcpResult {
                outcome: McpOutcome::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn the_mcp_capability_is_named_session_mcp_v1() {
        assert_eq!(FEATURE_SESSION_MCP, "session_mcp_v1");
    }

    #[test]
    fn the_output_verb_names_an_offset_only_when_it_has_one() {
        assert_client_golden(
            ClientMsg::SessionTaskOutput {
                request_id: "r2".into(),
                tag: "cody-1".into(),
                task_id: "t1".into(),
                offset: Some(4096),
                max_bytes: 65536,
            },
            r#"{"type":"session_task_output","request_id":"r2","tag":"cody-1","task_id":"t1","offset":4096,"max_bytes":65536}"#,
        );
        // The tail: the key is absent (never `null`), and a client that omits it decodes the same.
        assert_client_golden(
            ClientMsg::SessionTaskOutput {
                request_id: "r3".into(),
                tag: "cody-1".into(),
                task_id: "t1".into(),
                offset: None,
                max_bytes: 8192,
            },
            r#"{"type":"session_task_output","request_id":"r3","tag":"cody-1","task_id":"t1","max_bytes":8192}"#,
        );
    }

    #[test]
    fn an_output_verb_with_a_null_offset_decodes_as_the_tail() {
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"session_task_output","request_id":"r","tag":"t","task_id":"x","offset":null,"max_bytes":10}"#,
        )
        .unwrap();
        assert!(
            matches!(
                msg,
                ClientMsg::SessionTaskOutput {
                    offset: None,
                    max_bytes: 10,
                    ..
                }
            ),
            "{msg:?}"
        );
    }

    #[test]
    fn an_output_verb_without_a_max_is_not_a_request() {
        assert!(serde_json::from_str::<ClientMsg>(
            r#"{"type":"session_task_output","request_id":"r","tag":"t","task_id":"x"}"#
        )
        .is_err());
    }

    #[test]
    fn a_stop_result_has_this_exact_wire_form_with_and_without_a_message() {
        assert_server_golden(
            ServerMsg::SessionTaskStopResult {
                request_id: "r1".into(),
                tag: "cody-1".into(),
                task_id: "t1".into(),
                outcome: TaskStopOutcome::Accepted,
                message: None,
            },
            r#"{"type":"session_task_stop_result","request_id":"r1","tag":"cody-1","task_id":"t1","outcome":"accepted"}"#,
        );
        assert_server_golden(
            ServerMsg::SessionTaskStopResult {
                request_id: "r2".into(),
                tag: "cody-1".into(),
                task_id: "t1".into(),
                outcome: TaskStopOutcome::Refused,
                message: Some("StopTask: not stoppable".into()),
            },
            r#"{"type":"session_task_stop_result","request_id":"r2","tag":"cody-1","task_id":"t1","outcome":"refused","message":"StopTask: not stoppable"}"#,
        );
    }

    #[test]
    fn every_stop_outcome_has_its_documented_wire_name() {
        for (outcome, name) in [
            (TaskStopOutcome::Accepted, "accepted"),
            (TaskStopOutcome::Refused, "refused"),
            (TaskStopOutcome::Timeout, "timeout"),
            (TaskStopOutcome::Unsupported, "unsupported"),
            (TaskStopOutcome::NotRunning, "not_running"),
        ] {
            assert_eq!(serde_json::to_value(outcome).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<TaskStopOutcome>(serde_json::json!(name)).unwrap(),
                outcome
            );
        }
    }

    #[test]
    fn every_output_outcome_and_source_has_its_documented_wire_name() {
        for (outcome, name) in [
            (TaskOutputOutcome::Ok, "ok"),
            (TaskOutputOutcome::Unavailable, "unavailable"),
            (TaskOutputOutcome::Refused, "refused"),
            (TaskOutputOutcome::Error, "error"),
        ] {
            assert_eq!(serde_json::to_value(outcome).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<TaskOutputOutcome>(serde_json::json!(name)).unwrap(),
                outcome
            );
        }
        for (source, name) in [
            (TaskOutputSource::File, "file"),
            (TaskOutputSource::CliTail, "cli_tail"),
        ] {
            assert_eq!(serde_json::to_value(source).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<TaskOutputSource>(serde_json::json!(name)).unwrap(),
                source
            );
        }
    }

    #[test]
    fn an_output_result_has_this_exact_wire_form_with_every_field() {
        assert_server_golden(
            ServerMsg::SessionTaskOutputResult {
                request_id: "r1".into(),
                tag: "cody-1".into(),
                task_id: "t1".into(),
                outcome: TaskOutputOutcome::Ok,
                text: "line one\nline two\n".into(),
                start_offset: 100,
                end_offset: 118,
                total_bytes: 4096,
                source: Some(TaskOutputSource::CliTail),
                message: Some("a note".into()),
            },
            r#"{"type":"session_task_output_result","request_id":"r1","tag":"cody-1","task_id":"t1","outcome":"ok","text":"line one\nline two\n","start_offset":100,"end_offset":118,"total_bytes":4096,"source":"cli_tail","message":"a note"}"#,
        );
    }

    #[test]
    fn an_output_result_without_a_source_or_message_omits_both_keys() {
        assert_server_golden(
            ServerMsg::SessionTaskOutputResult {
                request_id: "r2".into(),
                tag: "cody-1".into(),
                task_id: "t1".into(),
                outcome: TaskOutputOutcome::Unavailable,
                text: String::new(),
                start_offset: 0,
                end_offset: 0,
                total_bytes: 0,
                source: None,
                message: None,
            },
            r#"{"type":"session_task_output_result","request_id":"r2","tag":"cody-1","task_id":"t1","outcome":"unavailable","text":"","start_offset":0,"end_offset":0,"total_bytes":0}"#,
        );
    }

    #[test]
    fn an_output_result_keeps_large_offsets_exact() {
        let big = 5u64 * 1024 * 1024 * 1024 + 7;
        let msg = ServerMsg::SessionTaskOutputResult {
            request_id: "r".into(),
            tag: "t".into(),
            task_id: "x".into(),
            outcome: TaskOutputOutcome::Ok,
            text: "x".into(),
            start_offset: big,
            end_offset: big + 1,
            total_bytes: big + 1,
            source: Some(TaskOutputSource::File),
            message: None,
        };
        let back: ServerMsg = serde_json::from_str(&serde_json::to_string(&msg).unwrap()).unwrap();
        let ServerMsg::SessionTaskOutputResult {
            start_offset,
            end_offset,
            total_bytes,
            ..
        } = back
        else {
            panic!()
        };
        assert_eq!(
            (start_offset, end_offset, total_bytes),
            (big, big + 1, big + 1)
        );
    }

    #[test]
    fn the_output_cap_is_one_mebibyte() {
        assert_eq!(TASK_OUTPUT_MAX_BYTES, 1_048_576);
    }
}

#[cfg(test)]
mod terminal_wire_tests {
    use super::*;

    fn round_trip_client(msg: ClientMsg) -> serde_json::Value {
        let json = serde_json::to_string(&msg).unwrap();
        let back: ClientMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(
            json,
            serde_json::to_string(&back).unwrap(),
            "mismatch: {json}"
        );
        serde_json::from_str(&json).unwrap()
    }

    fn round_trip_server(msg: ServerMsg) -> serde_json::Value {
        let json = serde_json::to_string(&msg).unwrap();
        let back: ServerMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(
            json,
            serde_json::to_string(&back).unwrap(),
            "mismatch: {json}"
        );
        serde_json::from_str(&json).unwrap()
    }

    fn info() -> TerminalInfo {
        TerminalInfo {
            terminal_id: "t1".into(),
            tag: "core-1".into(),
            pane_id: "terminal-0a1b2c3d".into(),
            kind: TerminalKind::Local,
            label: "Terminal".into(),
            cwd: Some("/tmp".into()),
            target: None,
            status: TerminalStatus::Running,
            exit_code: None,
            ended_reason: None,
            cols: 80,
            rows: 24,
            requested_by: TerminalRequester {
                kind: "user".into(),
                tag: None,
            },
            opened_by_request: Some("req-1".into()),
            follower: None,
            idle_closes_at: None,
            idle_warn_after_secs: None,
        }
    }

    #[test]
    fn terminal_client_messages_round_trip_with_their_wire_names() {
        let cases = [
            (
                ClientMsg::TerminalOpenLocal {
                    tag: "core-1".into(),
                    relative_to: Some("repl".into()),
                    position: Some("split_below".into()),
                    cwd: Some("/tmp".into()),
                    client_request_id: "req-1".into(),
                },
                "terminal_open_local",
            ),
            (
                ClientMsg::TerminalAttach {
                    terminal_id: "t1".into(),
                },
                "terminal_attach",
            ),
            (
                ClientMsg::TerminalDetach {
                    terminal_id: "t1".into(),
                },
                "terminal_detach",
            ),
            (
                ClientMsg::TerminalInput {
                    terminal_id: "t1".into(),
                    bytes: "bHMK".into(),
                    auto_reply: false,
                    via: None,
                },
                "terminal_input",
            ),
            (
                ClientMsg::TerminalResize {
                    terminal_id: "t1".into(),
                    cols: 120,
                    rows: 40,
                },
                "terminal_resize",
            ),
            (
                ClientMsg::TerminalClose {
                    terminal_id: "t1".into(),
                },
                "terminal_close",
            ),
            (
                ClientMsg::TerminalRestart {
                    terminal_id: "t1".into(),
                },
                "terminal_restart",
            ),
            (
                ClientMsg::TerminalRefusalReport {
                    terminal_id: None,
                    op: "input".into(),
                    channel: "app_control".into(),
                },
                "terminal_refusal_report",
            ),
        ];
        for (msg, name) in cases {
            assert_eq!(round_trip_client(msg)["type"], name);
        }
    }

    #[test]
    fn a_minimal_open_local_omits_its_optional_fields() {
        let v = round_trip_client(ClientMsg::TerminalOpenLocal {
            tag: "core-1".into(),
            relative_to: None,
            position: None,
            cwd: None,
            client_request_id: "req-1".into(),
        });
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys.len(), 3, "{v}");
    }

    #[test]
    fn terminal_server_messages_round_trip_with_their_wire_names() {
        let closed = TerminalClosedInfo {
            terminal_id: "t1".into(),
            tag: "core-1".into(),
            pane_id: "terminal-0a1b2c3d".into(),
            label: "Terminal".into(),
            kind: TerminalKind::Ecs,
            reason: "daemon_stopped".into(),
            exit_code: None,
            target: Some(TerminalTarget {
                project: "admin-portal".into(),
                environment: "production".into(),
                service: "web".into(),
                shell_type: "shell".into(),
            }),
        };
        let cases = [
            (
                ServerMsg::TerminalList {
                    terminals: vec![info()],
                    closed: vec![closed.clone()],
                },
                "terminal_list",
            ),
            (
                ServerMsg::TerminalState { terminal: info() },
                "terminal_state",
            ),
            (ServerMsg::TerminalClosed(closed), "terminal_closed"),
            (
                ServerMsg::TerminalReplay {
                    terminal_id: "t1".into(),
                    cols: 80,
                    rows: 24,
                    bytes: "aGk=".into(),
                },
                "terminal_replay",
            ),
            (
                ServerMsg::TerminalOutput {
                    terminal_id: "t1".into(),
                    bytes: "aGk=".into(),
                },
                "terminal_output",
            ),
            (
                ServerMsg::TerminalRefused {
                    op: "input".into(),
                    terminal_id: Some("t1".into()),
                    code: "terminal_input_forbidden".into(),
                },
                "terminal_refused",
            ),
        ];
        for (msg, name) in cases {
            assert_eq!(round_trip_server(msg)["type"], name);
        }
    }

    #[test]
    fn terminal_input_auto_reply_is_additive_on_the_wire() {
        // A keystroke has no `auto_reply` key at all (what an older app sends).
        let key = serde_json::to_value(ClientMsg::TerminalInput {
            terminal_id: "t1".into(),
            bytes: "bHMK".into(),
            auto_reply: false,
            via: None,
        })
        .unwrap();
        assert!(key.get("auto_reply").is_none(), "{key}");
        // A frame without the field decodes as a keystroke.
        let old: ClientMsg =
            serde_json::from_str(r#"{"type":"terminal_input","terminal_id":"t1","bytes":"bHMK"}"#)
                .unwrap();
        assert!(matches!(
            old,
            ClientMsg::TerminalInput {
                auto_reply: false,
                ..
            }
        ));
        // A reply carries it, and it round-trips.
        let reply = ClientMsg::TerminalInput {
            terminal_id: "t1".into(),
            bytes: "G1syNDs4MFI=".into(),
            auto_reply: true,
            via: None,
        };
        let v = serde_json::to_value(&reply).unwrap();
        assert_eq!(v["auto_reply"], true, "{v}");
        let back: ClientMsg = serde_json::from_value(v).unwrap();
        assert!(matches!(
            back,
            ClientMsg::TerminalInput {
                auto_reply: true,
                ..
            }
        ));
    }

    #[test]
    fn terminal_closed_is_flat_on_the_wire() {
        let v = round_trip_server(ServerMsg::TerminalClosed(TerminalClosedInfo {
            terminal_id: "t1".into(),
            tag: "core-1".into(),
            pane_id: "terminal-0a1b2c3d".into(),
            label: "Terminal".into(),
            kind: TerminalKind::Local,
            reason: "exited".into(),
            exit_code: Some(0),
            target: None,
        }));
        assert_eq!(v["reason"], "exited");
        assert_eq!(v["exit_code"], 0);
        assert_eq!(v["kind"], "local");
        assert!(v.get("target").is_none(), "{v}");
    }

    #[test]
    fn a_local_terminal_pane_content_has_no_environment_key() {
        let v = round_trip_server(ServerMsg::PaneContent {
            tag: "core-1".into(),
            pane_id: "terminal-0a1b2c3d".into(),
            content: PaneContentWire::Terminal {
                terminal_id: "t1".into(),
                label: "Terminal".into(),
                environment: None,
            },
            freshness: None,
            address: None,
            author: None,
        });
        assert_eq!(v["content"]["kind"], "terminal");
        assert!(v["content"].get("environment").is_none(), "{v}");
    }

    #[test]
    fn a_subscribe_without_capabilities_still_decodes() {
        let sub: ClientMsg =
            serde_json::from_str(r#"{"type":"subscribe","topics":["layout","terminal"]}"#).unwrap();
        match sub {
            ClientMsg::Subscribe {
                topics,
                capabilities,
                ..
            } => {
                assert_eq!(topics, vec![Topic::Layout, Topic::Terminal]);
                assert!(capabilities.is_empty());
            }
            other => panic!("expected Subscribe, got {other:?}"),
        }
    }

    // ── 2a: remote shell frames ───────────────────────────────────────────────

    fn wire_target() -> TerminalTarget {
        TerminalTarget {
            project: "admin-portal".into(),
            environment: "production".into(),
            service: "scheduler".into(),
            shell_type: "shell".into(),
        }
    }

    #[test]
    fn remote_shell_client_messages_round_trip_with_their_wire_names() {
        let v = round_trip_client(ClientMsg::RemoteShellTargetsRequest);
        assert_eq!(v["type"], "remote_shell_targets_request");

        let v = round_trip_client(ClientMsg::RemoteShellOpen {
            tag: "core-1".into(),
            project: "admin-portal".into(),
            environment: "production".into(),
            service: "scheduler".into(),
            shell_type: "shell".into(),
        });
        assert_eq!(v["type"], "remote_shell_open");
        assert_eq!(v["tag"], "core-1");
        assert_eq!(v["project"], "admin-portal");
        assert_eq!(v["environment"], "production");
        assert_eq!(v["service"], "scheduler");
        assert_eq!(v["shell_type"], "shell");

        let v = round_trip_client(ClientMsg::RemoteShellAnswer {
            request_id: "r1".into(),
            decision: "connect".into(),
            invite_follow: true,
        });
        assert_eq!(v["type"], "remote_shell_answer");
        assert_eq!(v["request_id"], "r1");
        assert_eq!(v["decision"], "connect");
        assert_eq!(v["invite_follow"], true);
    }

    #[test]
    fn a_remote_shell_answer_without_invite_follow_decodes_as_not_following() {
        let msg: ClientMsg = serde_json::from_str(
            r#"{"type":"remote_shell_answer","request_id":"r1","decision":"cancel"}"#,
        )
        .unwrap();

        match msg {
            ClientMsg::RemoteShellAnswer {
                request_id,
                decision,
                invite_follow,
            } => {
                assert_eq!(request_id, "r1");
                assert_eq!(decision, "cancel");
                assert!(!invite_follow, "invite_follow defaults to false");
            }
            other => panic!("expected RemoteShellAnswer, got {other:?}"),
        }
    }

    #[test]
    fn a_remote_shell_targets_request_is_just_its_type() {
        let msg: ClientMsg =
            serde_json::from_str(r#"{"type":"remote_shell_targets_request"}"#).unwrap();

        assert!(matches!(msg, ClientMsg::RemoteShellTargetsRequest));
    }

    #[test]
    fn remote_shell_targets_round_trips_and_leaves_out_what_is_absent() {
        let v = round_trip_server(ServerMsg::RemoteShellTargets {
            configured: true,
            problem: None,
            projects: vec![RemoteShellProject {
                name: "admin-portal".into(),
                default_service: Some("portal".into()),
                environments: vec![
                    RemoteShellEnvironment {
                        name: "production".into(),
                        services: vec!["portal".into(), "scheduler".into()],
                    },
                    RemoteShellEnvironment {
                        name: "demo".into(),
                        services: vec![],
                    },
                ],
            }],
            shell_types: vec!["shell".into(), "console".into(), "tinker".into()],
            repo_paths: [(
                "admin-portal".to_string(),
                vec!["~/Code/admin-portal".to_string()],
            )]
            .into_iter()
            .collect(),
        });
        assert_eq!(v["type"], "remote_shell_targets");
        assert_eq!(v["configured"], true);
        assert!(v.get("problem").is_none(), "{v}");
        assert_eq!(v["projects"][0]["name"], "admin-portal");
        assert_eq!(v["projects"][0]["default_service"], "portal");
        assert_eq!(v["projects"][0]["environments"][0]["name"], "production");
        assert_eq!(
            v["projects"][0]["environments"][0]["services"],
            serde_json::json!(["portal", "scheduler"])
        );
        assert_eq!(
            v["shell_types"],
            serde_json::json!(["shell", "console", "tinker"])
        );
        assert_eq!(
            v["repo_paths"],
            serde_json::json!({"admin-portal": ["~/Code/admin-portal"]})
        );

        let v = round_trip_server(ServerMsg::RemoteShellTargets {
            configured: false,
            problem: Some("no ECS config.json found".into()),
            projects: vec![],
            shell_types: vec![],
            repo_paths: Default::default(),
        });
        assert_eq!(v["configured"], false);
        assert_eq!(v["problem"], "no ECS config.json found");
        assert_eq!(v["projects"], serde_json::json!([]));
        assert!(
            v.get("repo_paths").is_none(),
            "absent when there are none: {v}"
        );

        let v = round_trip_server(ServerMsg::RemoteShellTargets {
            configured: true,
            problem: None,
            projects: vec![RemoteShellProject {
                name: "p".into(),
                default_service: None,
                environments: vec![],
            }],
            shell_types: vec![],
            repo_paths: Default::default(),
        });
        assert!(v["projects"][0].get("default_service").is_none(), "{v}");
    }

    #[test]
    fn remote_shell_targets_without_its_lists_still_decodes() {
        let msg: ServerMsg =
            serde_json::from_str(r#"{"type":"remote_shell_targets","configured":false}"#).unwrap();

        match msg {
            ServerMsg::RemoteShellTargets {
                configured,
                problem,
                projects,
                shell_types,
                repo_paths,
            } => {
                assert!(!configured);
                assert_eq!(problem, None);
                assert!(projects.is_empty() && shell_types.is_empty() && repo_paths.is_empty());
            }
            other => panic!("expected RemoteShellTargets, got {other:?}"),
        }
    }

    #[test]
    fn remote_shell_confirm_request_round_trips_for_an_agent_and_for_the_user() {
        let v = round_trip_server(ServerMsg::RemoteShellConfirmRequest {
            request_id: "r1".into(),
            tag: Some("core-1".into()),
            target: wire_target(),
            requested_by: RemoteRequester {
                kind: "focus".into(),
                tag: Some("core-1".into()),
                agent: Some("cody".into()),
            },
            reason: Some("look at the scheduler".into()),
            expires_at: "2026-10-25T12:00:00Z".into(),
            shell_command: Some("/bin/bash".into()),
            profile: Some("prod-profile".into()),
            cluster: Some("prod-ecs".into()),
        });
        assert_eq!(v["type"], "remote_shell_confirm_request");
        assert_eq!(v["request_id"], "r1");
        assert_eq!(v["tag"], "core-1");
        assert_eq!(v["target"]["project"], "admin-portal");
        assert_eq!(v["target"]["environment"], "production");
        assert_eq!(v["target"]["service"], "scheduler");
        assert_eq!(v["target"]["shell_type"], "shell");
        assert_eq!(v["requested_by"]["kind"], "focus");
        assert_eq!(v["requested_by"]["tag"], "core-1");
        assert_eq!(v["requested_by"]["agent"], "cody");
        assert_eq!(v["reason"], "look at the scheduler");
        assert_eq!(v["expires_at"], "2026-10-25T12:00:00Z");
        assert_eq!(v["shell_command"], "/bin/bash");
        assert_eq!(v["profile"], "prod-profile");
        assert_eq!(v["cluster"], "prod-ecs");

        let v = round_trip_server(ServerMsg::RemoteShellConfirmRequest {
            request_id: "r2".into(),
            tag: None,
            target: wire_target(),
            requested_by: RemoteRequester {
                kind: "user".into(),
                tag: None,
                agent: None,
            },
            reason: None,
            expires_at: "2026-10-25T12:00:00Z".into(),
            shell_command: None,
            profile: None,
            cluster: None,
        });
        assert_eq!(v["requested_by"], serde_json::json!({"kind": "user"}));
        assert!(v.get("reason").is_none(), "{v}");
        for key in ["shell_command", "profile", "cluster"] {
            assert!(v.get(key).is_none(), "{key} is additive: {v}");
        }
        assert!(v.get("tag").is_none(), "{v}");
    }

    #[test]
    fn remote_shell_resolved_round_trips_with_and_without_a_reason() {
        let v = round_trip_server(ServerMsg::RemoteShellResolved {
            request_id: "r1".into(),
            outcome: "connected".into(),
            reason: None,
            remedy: None,
            detail: None,
        });
        assert_eq!(v["type"], "remote_shell_resolved");
        assert_eq!(v["outcome"], "connected");
        assert!(
            v.get("reason").is_none() && v.get("remedy").is_none() && v.get("detail").is_none(),
            "{v}"
        );

        let v = round_trip_server(ServerMsg::RemoteShellResolved {
            request_id: "r1".into(),
            outcome: "connect_failed".into(),
            reason: Some("not_available".into()),
            remedy: Some("Update Nostromo".into()),
            detail: Some("first line".into()),
        });
        assert_eq!(v["reason"], "not_available");
        assert_eq!(v["remedy"], "Update Nostromo");
        assert_eq!(v["detail"], "first line");
    }
}
// ── H6-12: the Document pane content and the PaneAction messages ─────────────

#[cfg(test)]
mod huey_document_wire_tests {
    use super::*;
    use serde_json::json;

    fn paragraph(text: &str) -> MdBlock {
        MdBlock::Paragraph {
            spans: vec![MdSpan::Text { text: text.into() }],
        }
    }

    fn full_document() -> PaneContentWire {
        PaneContentWire::Document {
            title: "Huey, Mon Oct 26, 2026".into(),
            banner: Some(DocBanner {
                level: DocBannerLevel::Info,
                text: "This is the report from Sunday.".into(),
            }),
            blocks: vec![paragraph("Hello")],
            actions: vec![DocAction {
                id: "report.today".into(),
                label: "Today".into(),
                primary: true,
            }],
        }
    }

    fn bare_document() -> PaneContentWire {
        PaneContentWire::Document {
            title: "Huey".into(),
            banner: None,
            blocks: vec![paragraph("Hello")],
            actions: Vec::new(),
        }
    }

    #[test]
    fn h6_12_the_protocol_version_stays_four() {
        assert_eq!(PROTOCOL_VERSION, 4);
    }

    #[test]
    fn h6_12_a_document_with_a_banner_and_an_action_has_exactly_this_json() {
        let json = serde_json::to_string(&full_document()).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"document","title":"Huey, Mon Oct 26, 2026","banner":{"level":"info","text":"This is the report from Sunday."},"blocks":[{"kind":"paragraph","spans":[{"kind":"text","text":"Hello"}]}],"actions":[{"id":"report.today","label":"Today","primary":true}]}"#
        );
    }

    #[test]
    fn h6_12_a_document_with_nothing_optional_omits_banner_and_actions() {
        let json = serde_json::to_string(&bare_document()).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"document","title":"Huey","blocks":[{"kind":"paragraph","spans":[{"kind":"text","text":"Hello"}]}]}"#
        );
    }

    #[test]
    fn h6_12_a_warning_banner_is_spelled_warning() {
        let doc = PaneContentWire::Document {
            title: "t".into(),
            banner: Some(DocBanner {
                level: DocBannerLevel::Warning,
                text: "w".into(),
            }),
            blocks: vec![],
            actions: vec![],
        };
        let v = serde_json::to_value(&doc).unwrap();
        assert_eq!(v["banner"], json!({"level": "warning", "text": "w"}));
    }

    #[test]
    fn h6_12_documents_round_trip() {
        for doc in [full_document(), bare_document()] {
            let json = serde_json::to_string(&doc).unwrap();
            let back: PaneContentWire = serde_json::from_str(&json).unwrap();
            assert_eq!(back, doc);
        }
    }

    #[test]
    fn h6_12_json_without_the_optional_fields_still_decodes() {
        let old = r#"{"kind":"document","title":"Huey","blocks":[]}"#;
        let doc: PaneContentWire = serde_json::from_str(old).unwrap();
        assert_eq!(
            doc,
            PaneContentWire::Document {
                title: "Huey".into(),
                banner: None,
                blocks: vec![],
                actions: vec![],
            }
        );
    }

    #[test]
    fn h6_12_an_action_without_primary_is_not_primary() {
        let json =
            r#"{"kind":"document","title":"t","blocks":[],"actions":[{"id":"a","label":"A"}]}"#;
        let doc: PaneContentWire = serde_json::from_str(json).unwrap();
        let PaneContentWire::Document { actions, .. } = doc else {
            panic!("expected a document");
        };
        assert_eq!(
            actions,
            vec![DocAction {
                id: "a".into(),
                label: "A".into(),
                primary: false
            }]
        );
    }

    #[test]
    fn h6_12_a_pane_content_frame_carries_the_document_and_round_trips() {
        let msg = ServerMsg::PaneContent {
            tag: "huey".into(),
            pane_id: "report".into(),
            content: full_document(),
            freshness: None,
            address: None,
            author: None,
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["type"], "pane_content");
        assert_eq!(v["content"]["kind"], "document");
        let back: ServerMsg = serde_json::from_value(v).unwrap();
        match back {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                ..
            } => {
                assert_eq!((tag.as_str(), pane_id.as_str()), ("huey", "report"));
                assert_eq!(content, full_document());
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    #[test]
    fn h6_12_pane_action_has_exactly_this_json_and_omits_an_absent_nonce() {
        let bare = ClientMsg::PaneAction {
            tag: "huey".into(),
            pane_id: "report".into(),
            action_id: "report.prev".into(),
            operator_nonce: None,
        };
        assert_eq!(
            serde_json::to_string(&bare).unwrap(),
            r#"{"type":"pane_action","tag":"huey","pane_id":"report","action_id":"report.prev"}"#
        );
        let with_nonce = ClientMsg::PaneAction {
            tag: "huey".into(),
            pane_id: "report".into(),
            action_id: "report.prev".into(),
            operator_nonce: Some("abc".into()),
        };
        assert_eq!(
            serde_json::to_string(&with_nonce).unwrap(),
            r#"{"type":"pane_action","tag":"huey","pane_id":"report","action_id":"report.prev","operator_nonce":"abc"}"#
        );
    }

    #[test]
    fn h6_12_pane_action_decodes_with_and_without_a_nonce() {
        let without =
            r#"{"type":"pane_action","tag":"huey","pane_id":"report","action_id":"setup.start"}"#;
        match serde_json::from_str::<ClientMsg>(without).unwrap() {
            ClientMsg::PaneAction {
                tag,
                pane_id,
                action_id,
                operator_nonce,
            } => {
                assert_eq!(
                    (tag.as_str(), pane_id.as_str(), action_id.as_str()),
                    ("huey", "report", "setup.start")
                );
                assert_eq!(operator_nonce, None);
            }
            other => panic!("expected PaneAction, got {other:?}"),
        }
        let with = r#"{"type":"pane_action","tag":"huey","pane_id":"report","action_id":"setup.start","operator_nonce":"n"}"#;
        match serde_json::from_str::<ClientMsg>(with).unwrap() {
            ClientMsg::PaneAction { operator_nonce, .. } => {
                assert_eq!(operator_nonce.as_deref(), Some("n"))
            }
            other => panic!("expected PaneAction, got {other:?}"),
        }
    }

    #[test]
    fn h6_12_pane_action_result_has_exactly_this_json_and_omits_absent_fields() {
        let refused = ServerMsg::PaneActionResult {
            tag: "huey".into(),
            pane_id: "report".into(),
            action_id: "report.prev".into(),
            ok: false,
            message: Some("unknown_action".into()),
            open_url: None,
        };
        assert_eq!(
            serde_json::to_string(&refused).unwrap(),
            r#"{"type":"pane_action_result","tag":"huey","pane_id":"report","action_id":"report.prev","ok":false,"message":"unknown_action"}"#
        );
        let opened = ServerMsg::PaneActionResult {
            tag: "huey".into(),
            pane_id: "report".into(),
            action_id: "setup.open_interests".into(),
            ok: true,
            message: None,
            open_url: Some("file:///tmp/huey/interests.md".into()),
        };
        assert_eq!(
            serde_json::to_string(&opened).unwrap(),
            r#"{"type":"pane_action_result","tag":"huey","pane_id":"report","action_id":"setup.open_interests","ok":true,"open_url":"file:///tmp/huey/interests.md"}"#
        );
        let back: ServerMsg =
            serde_json::from_str(&serde_json::to_string(&opened).unwrap()).unwrap();
        match back {
            ServerMsg::PaneActionResult {
                ok,
                message,
                open_url,
                ..
            } => {
                assert!(ok);
                assert_eq!(message, None);
                assert_eq!(open_url.as_deref(), Some("file:///tmp/huey/interests.md"));
            }
            other => panic!("expected PaneActionResult, got {other:?}"),
        }
    }
}

/// Slash commands on the wire: the commands request and answer, the
/// `local_command` turn origin, and the capability that advertises them.
#[cfg(test)]
mod slash_commands_wire_tests {
    use super::*;
    use crate::ipc::stream_json::{Turn, TurnDelta, TurnOrigin};
    use serde_json::{json, Value};

    fn value_of<T: Serialize>(msg: &T) -> Value {
        serde_json::to_value(msg).unwrap()
    }

    #[test]
    fn the_commands_request_has_this_wire_form_and_round_trips() {
        let msg = ClientMsg::SessionCommandsGet {
            request_id: "r1".into(),
            tag: "cody-1".into(),
        };
        assert_eq!(
            serde_json::to_string(&msg).unwrap(),
            r#"{"type":"session_commands_get","request_id":"r1","tag":"cody-1"}"#
        );
        let back: ClientMsg = serde_json::from_str(
            r#"{"type":"session_commands_get","request_id":"r1","tag":"cody-1"}"#,
        )
        .unwrap();
        assert!(matches!(
            back,
            ClientMsg::SessionCommandsGet { request_id, tag } if request_id == "r1" && tag == "cody-1"
        ));
    }

    #[test]
    fn the_commands_answer_round_trips_with_and_without_the_optional_fields() {
        let full = SlashCommandEntry {
            name: "usage".into(),
            description: Some("Show plan usage".into()),
            argument_hint: Some("<optional>".into()),
            aliases: vec!["cost".into(), "stats".into()],
            builtin: true,
        };
        let bare = SlashCommandEntry {
            name: "hookify:list".into(),
            description: None,
            argument_hint: None,
            aliases: vec![],
            builtin: false,
        };
        let msg = ServerMsg::SessionCommands {
            request_id: "r1".into(),
            tag: "cody-1".into(),
            source: "cli".into(),
            commands: vec![full.clone(), bare.clone()],
        };

        let wire = value_of(&msg);

        assert_eq!(
            wire,
            json!({
                "type": "session_commands",
                "request_id": "r1",
                "tag": "cody-1",
                "source": "cli",
                "commands": [
                    {"name": "usage", "description": "Show plan usage",
                     "argument_hint": "<optional>", "aliases": ["cost", "stats"], "builtin": true},
                    // Nothing optional: only the name.
                    {"name": "hookify:list"}
                ]
            })
        );
        match serde_json::from_value::<ServerMsg>(wire).unwrap() {
            ServerMsg::SessionCommands {
                request_id,
                tag,
                source,
                commands,
            } => {
                assert_eq!(
                    (request_id.as_str(), tag.as_str(), source.as_str()),
                    ("r1", "cody-1", "cli")
                );
                assert_eq!(commands, vec![full, bare]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_empty_answer_for_a_tag_with_nothing_reported_round_trips() {
        let msg = ServerMsg::SessionCommands {
            request_id: "r".into(),
            tag: "ghost".into(),
            source: "none".into(),
            commands: vec![],
        };
        let back: ServerMsg = serde_json::from_value(value_of(&msg)).unwrap();
        assert_eq!(value_of(&back), value_of(&msg));
        assert_eq!(value_of(&msg)["commands"], json!([]));
    }

    #[test]
    fn a_command_entry_from_a_build_that_sends_less_or_more_decodes() {
        let e: SlashCommandEntry = serde_json::from_value(json!({"name": "x"})).unwrap();
        assert_eq!(
            e,
            SlashCommandEntry {
                name: "x".into(),
                description: None,
                argument_hint: None,
                aliases: vec![],
                builtin: false
            }
        );
        let e: SlashCommandEntry =
            serde_json::from_value(json!({"name": "x", "from_the_future": [1, 2]})).unwrap();
        assert_eq!(e.name, "x");
    }

    #[test]
    fn a_local_command_origin_round_trips_in_full() {
        let origin = TurnOrigin::LocalCommand {
            command: "model".into(),
            args: "haiku".into(),
            output: "Set model to Haiku".into(),
            stream: "stderr".into(),
            truncated: true,
            compact: None,
        };

        let wire = value_of(&origin);

        assert_eq!(
            wire,
            json!({"type": "local_command", "command": "model", "args": "haiku",
                   "output": "Set model to Haiku", "stream": "stderr", "truncated": true})
        );
        assert_eq!(serde_json::from_value::<TurnOrigin>(wire).unwrap(), origin);
    }

    #[test]
    fn a_local_command_origin_with_only_its_command_decodes_with_defaults() {
        let origin: TurnOrigin =
            serde_json::from_str(r#"{"type":"local_command","command":"context"}"#).unwrap();

        assert_eq!(
            origin,
            TurnOrigin::LocalCommand {
                command: "context".into(),
                args: String::new(),
                output: String::new(),
                stream: "stdout".into(),
                truncated: false,
                compact: None,
            }
        );
        // And it writes no more than it has to.
        assert_eq!(
            value_of(&origin),
            json!({"type": "local_command", "command": "context", "args": "", "output": "", "stream": "stdout"})
        );
    }

    #[test]
    fn an_origin_this_build_does_not_know_decodes_as_unknown() {
        let origin: TurnOrigin = serde_json::from_str(r#"{"type":"some_future_origin"}"#).unwrap();
        assert_eq!(origin, TurnOrigin::Unknown);
        let origin: TurnOrigin =
            serde_json::from_str(r#"{"type":"some_future_origin","extra":{"a":1}}"#).unwrap();
        assert_eq!(origin, TurnOrigin::Unknown);
    }

    #[test]
    fn a_turn_with_a_local_command_origin_travels_in_a_turn_frame() {
        let turn = Turn {
            id: "t1".into(),
            user_input: "/context".into(),
            timestamp: None,
            blocks: vec![],
            is_complete: true,
            user_parts: Vec::new(),
            sent_from: None,
            origin: Some(TurnOrigin::LocalCommand {
                command: "context".into(),
                args: String::new(),
                output: "12k".into(),
                stream: "stdout".into(),
                truncated: false,
                compact: None,
            }),
            image_count: 0,
        };
        let msg = ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: TurnDelta::TurnStarted { turn: turn.clone() },
            host: None,
        };

        let back: ServerMsg = serde_json::from_value(value_of(&msg)).unwrap();

        match back {
            ServerMsg::SessionTurnDelta {
                delta: TurnDelta::TurnStarted { turn: got },
                ..
            } => assert_eq!(got, turn),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn conversation_history_messages_round_trip() {
        let msgs = [
            r#"{"type":"conversation_history_get","request_id":"r"}"#,
            r#"{"type":"conversation_resume","request_id":"r","id":"s1","new_tag":"t1"}"#,
            r#"{"type":"conversation_resume","request_id":"r","id":"s1","new_tag":"t1","place":"/m","confirm_active_elsewhere":true}"#,
            r#"{"type":"conversation_history_rename","request_id":"r","id":"s1","title":"New"}"#,
            r#"{"type":"conversation_resume_release","tag":"t1"}"#,
            r#"{"type":"conversation_history_remove","request_id":"r","id":"s1"}"#,
            r#"{"type":"conversation_history_restore","request_id":"r","id":"s1"}"#,
            r#"{"type":"conversation_history_purge_removed","request_id":"r"}"#,
            r#"{"type":"conversation_history_settings_set","request_id":"r","first_prompts_enabled":false}"#,
        ];
        for m in msgs {
            let parsed: ClientMsg = serde_json::from_str(m).unwrap();
            assert_eq!(serde_json::to_string(&parsed).unwrap(), m);
        }
        let reply = ServerMsg::ConversationHistory {
            include_outside: false,
            outside_ready: false,
            request_id: "r".into(),
            entries: vec![ConversationEntryWire {
                origin: None,
                id: "s1".into(),
                title: "T".into(),
                label: None,
                agent: "cody".into(),
                project_name: None,
                project_path: None,
                branch: None,
                model: None,
                effort: None,
                pr_numbers: vec![],
                first_prompt: None,
                first_prompt_withheld: Some("image".into()),
                sensitive: false,
                last_active_ms: 5,
                status: ConversationStatus::FolderGone {
                    worktree: true,
                    active_elsewhere: false,
                },
                resumed_from_tag: None,
                transcript_path: None,
                main_checkout: Some("/m".into()),
                no_codebase: false,
            }],
            first_prompts_enabled: true,
            degraded_kept: Some(3),
            revision: 9,
            referenced_space_folders: vec![],
            spaces_root: None,
        };
        let json = serde_json::to_string(&reply).unwrap();
        assert!(
            json.contains(r#""status":{"kind":"folder_gone","worktree":true}"#),
            "{json}"
        );
        let back: ServerMsg = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            ServerMsg::ConversationHistory { revision: 9, .. }
        ));
        for m in [
            ServerMsg::ConversationHistoryChanged { revision: 3 },
            ServerMsg::ConversationResumeFailed {
                tag: "t".into(),
                reason: "not_found_here".into(),
            },
            ServerMsg::ConversationResumeResult {
                request_id: "r".into(),
                outcome: ConversationResumeOutcome::Ready,
                tag: Some("t".into()),
                reason: None,
                agent: Some("cody".into()),
                project_path: None,
                label: None,
                title: None,
            },
        ] {
            let j = serde_json::to_string(&m).unwrap();
            let _: ServerMsg = serde_json::from_str(&j).unwrap();
        }
        assert_eq!(FEATURE_CONVERSATION_HISTORY, "conversation_history_v1");
    }

    #[test]
    fn the_capability_is_named_slash_commands_v1() {
        assert_eq!(FEATURE_SLASH_COMMANDS, "slash_commands_v1");
        // Additive: the protocol version does not move.
        assert_eq!(PROTOCOL_VERSION, 4);
    }
}

#[cfg(test)]
mod authored_prs_wire_tests {
    //! The author's-PR-list additions to the wire: the topic, the capability,
    //! the two verbs and the frame, and that nothing older changed shape.

    use super::*;
    use serde_json::json;

    #[test]
    fn the_capability_and_the_topic_are_spelled_as_documented() {
        assert_eq!(FEATURE_AUTHORED_PRS, "authored_prs_v1");
        assert_eq!(
            serde_json::to_value(Topic::AuthoredPrs).unwrap(),
            json!("authored_prs")
        );
        assert_eq!(
            serde_json::from_value::<Topic>(json!("authored_prs")).unwrap(),
            Topic::AuthoredPrs
        );
        assert_eq!(
            PROTOCOL_VERSION, 4,
            "additive: the protocol version does not move"
        );
    }

    #[test]
    fn a_subscribe_naming_the_topic_keeps_it_and_an_unknown_topic_is_still_only_unknown() {
        let msg: ClientMsg = serde_json::from_value(json!({
            "type": "subscribe",
            "topics": ["activity", "authored_prs", "a_topic_from_the_future", 7]
        }))
        .unwrap();
        match msg {
            ClientMsg::Subscribe { topics, .. } => {
                assert_eq!(
                    topics,
                    vec![
                        Topic::Activity,
                        Topic::AuthoredPrs,
                        Topic::Unknown,
                        Topic::Unknown
                    ]
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_two_verbs_have_their_documented_wire_shapes() {
        assert_eq!(
            serde_json::to_value(ClientMsg::AuthoredPrsDemand {
                level: "visible".into()
            })
            .unwrap(),
            json!({"type": "authored_prs_demand", "level": "visible"})
        );
        assert_eq!(
            serde_json::to_value(ClientMsg::AuthoredPrsRefresh {}).unwrap(),
            json!({"type": "authored_prs_refresh"})
        );
        match serde_json::from_value::<ClientMsg>(
            json!({"type": "authored_prs_demand", "level": "idle"}),
        )
        .unwrap()
        {
            ClientMsg::AuthoredPrsDemand { level } => assert_eq!(level, "idle"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            serde_json::from_value::<ClientMsg>(json!({"type": "authored_prs_refresh"})).unwrap(),
            ClientMsg::AuthoredPrsRefresh {}
        ));
        round_trip(ClientMsg::AuthoredPrsDemand {
            level: "hidden".into(),
        });
        round_trip(ClientMsg::AuthoredPrsRefresh {});
    }

    fn round_trip(msg: ClientMsg) {
        let json = serde_json::to_string(&msg).unwrap();
        let back: ClientMsg = serde_json::from_str(&json).unwrap();
        assert_eq!(json, serde_json::to_string(&back).unwrap());
    }

    #[test]
    fn the_frame_is_tagged_authored_prs_with_the_snapshot_under_snapshot() {
        let snapshot: crate::data::authored_prs::AuthoredPrsSnapshot =
            serde_json::from_value(json!({
                "generated_at": "2026-11-14T12:00:00Z",
                "token": "connected",
                "relay": {"state": "live", "org": "Carefeed"},
                "poll": {"state": "ok", "interval_secs": 60},
                "total_open": 0,
                "shown": 0,
                "prs": [],
                "usage": {
                    "window_secs": 3600,
                    "charged": 0, "not_modified": 0, "search": 0, "graphql_points": 0,
                    "relay_charged": 0, "visible_charged": 0, "hidden_charged": 0,
                    "since_start": {
                        "charged": 0, "not_modified": 0, "search": 0, "graphql_points": 0,
                        "relay_charged": 0, "visible_charged": 0, "hidden_charged": 0
                    }
                }
            }))
            .expect("the minimal snapshot decodes");
        let v = serde_json::to_value(ServerMsg::AuthoredPrs { snapshot }).unwrap();
        assert_eq!(v["type"], "authored_prs");
        assert_eq!(v["snapshot"]["relay"]["state"], "live");
        assert_eq!(v["snapshot"]["usage"]["window_secs"], 3600);
        assert_eq!(
            v["snapshot"]["usage"]["charged"], 0,
            "the window counts sit beside window_secs"
        );
        assert!(v["snapshot"]["usage"]["since_start"].is_object());
    }

    #[test]
    fn frames_from_an_older_client_decode_unchanged() {
        // Frames as clients sent them before the author's PR list existed.
        let old = [
            json!({"type": "hello", "client_id": "mac-1", "protocol_version": 4}),
            json!({"type": "hello", "client_id": "mac-1", "protocol_version": 4, "client_kind": "mac_app"}),
            json!({"type": "subscribe", "topics": []}),
            json!({"type": "subscribe", "topics": ["activity", "mother_jobs", "focuses", "perri", "terminal"]}),
            json!({"type": "subscribe", "topics": ["model", "decision"], "renders_decisions": true, "capabilities": ["terminal_ui"]}),
            json!({"type": "ping"}),
            json!({"type": "session_list"}),
        ];
        for frame in old {
            let msg: ClientMsg = serde_json::from_value(frame.clone())
                .unwrap_or_else(|e| panic!("{frame} no longer decodes: {e}"));
            let again = serde_json::to_value(&msg).unwrap();
            // Optional keys the old frame left out stay out, and what it sent is kept.
            for (k, v) in frame.as_object().unwrap() {
                assert_eq!(&again[k], v, "{k} changed in {frame}");
            }
        }
    }

    #[test]
    fn the_earlier_topics_keep_their_names() {
        for (topic, name) in [
            (Topic::Activity, "activity"),
            (Topic::MotherJobs, "mother_jobs"),
            (Topic::MotherStatusline, "mother_statusline"),
            (Topic::Focuses, "focuses"),
            (Topic::MotherPeek, "mother_peek"),
            (Topic::Perri, "perri"),
            (Topic::Fred, "fred"),
            (Topic::Teri, "teri"),
            (Topic::Work, "work"),
            (Topic::Layout, "layout"),
            (Topic::Decision, "decision"),
            (Topic::Model, "model"),
            (Topic::Terminal, "terminal"),
        ] {
            assert_eq!(serde_json::to_value(&topic).unwrap(), json!(name));
        }
    }
}

/// The no-codebase focus on the wire: every new field is optional on the way in
/// (an older app or daemon) and absent on the way out when it says nothing.
#[cfg(test)]
mod no_codebase_wire_tests {
    use super::*;
    use serde_json::json;

    /// A focus frame as an app that predates `no_codebase` pushes it.
    fn old_focus_frame() -> serde_json::Value {
        json!({
            "tag": "cody-abc12345",
            "display_name": "Cody",
            "agent_name": "cody",
            "is_built_in": false
        })
    }

    #[test]
    fn a_focus_that_has_no_codebase_says_so_and_reads_back_the_same() {
        let mut frame = old_focus_frame();
        frame["no_codebase"] = json!(true);
        let meta: FocusMeta = serde_json::from_value(frame.clone()).unwrap();
        assert_eq!(meta.no_codebase, Some(true));
        assert_eq!(serde_json::to_value(&meta).unwrap(), frame);
    }

    #[test]
    fn an_older_apps_focus_push_reads_as_having_a_codebase_and_is_written_without_the_key() {
        let old = json!({"type": "focus_registry_updated", "focuses": [old_focus_frame()]});
        let msg: ServerMsg = serde_json::from_value(old.clone()).unwrap();
        let ServerMsg::FocusRegistryUpdated { focuses, .. } = &msg else {
            panic!("{msg:?}")
        };
        assert_eq!(focuses[0].no_codebase, None, "absent reads as not set");
        let again = serde_json::to_value(&msg).unwrap();
        assert!(
            !again.to_string().contains("no_codebase"),
            "an unset flag adds no key: {again}"
        );
        assert_eq!(again, old);
        // The focus message from the app, too (the registry push the daemon receives).
        let meta: FocusMeta = serde_json::from_value(old_focus_frame()).unwrap();
        assert_eq!(meta.no_codebase, None);
    }

    fn history_entry(no_codebase: bool) -> ConversationEntryWire {
        ConversationEntryWire {
            origin: None,
            id: "s1".into(),
            title: "T".into(),
            label: None,
            agent: "cody".into(),
            project_name: None,
            project_path: None,
            branch: None,
            model: None,
            effort: None,
            pr_numbers: vec![],
            first_prompt: None,
            first_prompt_withheld: None,
            sensitive: false,
            last_active_ms: 5,
            status: ConversationStatus::Available,
            resumed_from_tag: None,
            transcript_path: None,
            main_checkout: None,
            no_codebase,
        }
    }

    #[test]
    fn a_history_entry_carries_no_codebase_only_when_true() {
        let yes = serde_json::to_value(history_entry(true)).unwrap();
        assert_eq!(yes["no_codebase"], json!(true));
        let back: ConversationEntryWire = serde_json::from_value(yes).unwrap();
        assert!(back.no_codebase);

        let no = serde_json::to_value(history_entry(false)).unwrap();
        assert!(no.get("no_codebase").is_none(), "{no}");
        // An older daemon's entry has no such key and reads as false.
        let back: ConversationEntryWire = serde_json::from_value(no).unwrap();
        assert!(!back.no_codebase);
    }

    #[test]
    fn a_resume_into_a_no_codebase_folder_round_trips_and_the_old_form_reads_as_none() {
        let with = r#"{"type":"conversation_resume","request_id":"r","id":"s1","new_tag":"t1","no_codebase_folder":"/spaces/abc"}"#;
        let parsed: ClientMsg = serde_json::from_str(with).unwrap();
        let ClientMsg::ConversationResume {
            no_codebase_folder, ..
        } = &parsed
        else {
            panic!("{parsed:?}")
        };
        assert_eq!(no_codebase_folder.as_deref(), Some("/spaces/abc"));
        assert_eq!(serde_json::to_string(&parsed).unwrap(), with);

        let old = r#"{"type":"conversation_resume","request_id":"r","id":"s1","new_tag":"t1"}"#;
        let parsed: ClientMsg = serde_json::from_str(old).unwrap();
        let ClientMsg::ConversationResume {
            no_codebase_folder, ..
        } = &parsed
        else {
            panic!("{parsed:?}")
        };
        assert_eq!(*no_codebase_folder, None);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), old);
    }

    #[test]
    fn the_history_always_says_which_space_folders_it_references() {
        let reply = |folders: Vec<String>| ServerMsg::ConversationHistory {
            include_outside: false,
            outside_ready: false,
            request_id: "r".into(),
            entries: vec![],
            first_prompts_enabled: true,
            degraded_kept: None,
            revision: 1,
            referenced_space_folders: folders,
            spaces_root: None,
        };
        let some = serde_json::to_value(reply(vec!["/spaces/a".into()])).unwrap();
        assert_eq!(some["referenced_space_folders"], json!(["/spaces/a"]));
        let back: ServerMsg = serde_json::from_value(some).unwrap();
        let ServerMsg::ConversationHistory {
            referenced_space_folders,
            ..
        } = back
        else {
            panic!()
        };
        assert_eq!(referenced_space_folders, vec!["/spaces/a".to_owned()]);

        // Present even when empty: that is how the app tells "none" from an older daemon.
        let none = serde_json::to_value(reply(vec![])).unwrap();
        assert_eq!(none["referenced_space_folders"], json!([]), "{none}");
    }

    #[test]
    fn outside_conversation_fields_are_additive_on_the_wire() {
        let old = r#"{"type":"conversation_history_settings_set","request_id":"r","first_prompts_enabled":false}"#;
        let parsed: ClientMsg = serde_json::from_str(old).unwrap();
        assert!(matches!(
            parsed,
            ClientMsg::ConversationHistorySettingsSet {
                first_prompts_enabled: Some(false),
                include_outside: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_string(&parsed).unwrap(), old);
        let on = r#"{"type":"conversation_history_settings_set","request_id":"r","include_outside":true}"#;
        let parsed: ClientMsg = serde_json::from_str(on).unwrap();
        assert!(matches!(
            parsed,
            ClientMsg::ConversationHistorySettingsSet {
                first_prompts_enabled: None,
                include_outside: Some(true),
                ..
            }
        ));
        assert_eq!(serde_json::to_string(&parsed).unwrap(), on);
        // An older daemon's reply has neither field: switch off, not ready.
        let reply = r#"{"type":"conversation_history","request_id":"r","entries":[],"first_prompts_enabled":true,"revision":1}"#;
        let ServerMsg::ConversationHistory {
            include_outside,
            outside_ready,
            ..
        } = serde_json::from_str(reply).unwrap()
        else {
            panic!("not a history")
        };
        assert!(!include_outside && !outside_ready);
    }

    #[test]
    fn the_history_carries_the_daemons_spaces_root_and_an_older_daemon_omits_it() {
        let with = ServerMsg::ConversationHistory {
            include_outside: false,
            outside_ready: false,
            request_id: "r".into(),
            entries: vec![],
            first_prompts_enabled: true,
            degraded_kept: None,
            revision: 1,
            referenced_space_folders: vec![],
            spaces_root: Some("/spaces".into()),
        };
        let v = serde_json::to_value(&with).unwrap();
        assert_eq!(v["spaces_root"], json!("/spaces"));
        let back: ServerMsg = serde_json::from_value(v).unwrap();
        let ServerMsg::ConversationHistory { spaces_root, .. } = back else {
            panic!()
        };
        assert_eq!(spaces_root.as_deref(), Some("/spaces"));

        let old = json!({"type":"conversation_history","request_id":"r","entries":[],
            "first_prompts_enabled":true,"revision":1});
        let ServerMsg::ConversationHistory { spaces_root, .. } =
            serde_json::from_value(old).unwrap()
        else {
            panic!()
        };
        assert_eq!(spaces_root, None);
    }
}

// ── message queue wire (session_queue_v1) ────────────────────────────────────

#[cfg(test)]
mod session_queue_wire_tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/session_queue")
    }

    fn fixtures() -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = std::fs::read_dir(fixture_dir())
            .expect("the fixture directory")
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| {
                (
                    p.file_stem().unwrap().to_string_lossy().into_owned(),
                    std::fs::read_to_string(&p).unwrap(),
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn the_feature_flag_is_pinned() {
        assert_eq!(FEATURE_SESSION_QUEUE, "session_queue_v1");
    }

    #[test]
    fn every_golden_fixture_round_trips_byte_for_byte() {
        let all = fixtures();
        assert!(all.len() >= 20, "{} fixtures", all.len());
        for (name, body) in &all {
            if name.starts_with("old_") {
                continue;
            }
            let body = body.trim_end();
            let again = if name.starts_with("client_") {
                let msg: ClientMsg = serde_json::from_str(body)
                    .unwrap_or_else(|e| panic!("{name} does not decode: {e}"));
                serde_json::to_string(&msg).unwrap()
            } else {
                let msg: ServerMsg = serde_json::from_str(body)
                    .unwrap_or_else(|e| panic!("{name} does not decode: {e}"));
                serde_json::to_string(&msg).unwrap()
            };
            assert_eq!(again, body, "{name} does not round-trip");
        }
    }

    #[test]
    fn the_fixtures_cover_every_change_reason_and_result_code() {
        let names: Vec<String> = fixtures().into_iter().map(|(n, _)| n).collect();
        for want in [
            "snapshot_typed_app_command",
            "snapshot_held",
            "change_delivered",
            "change_taken_back",
            "change_removed",
            "change_stopped",
            "change_session_stopped",
            "change_queued",
            "result_taken_back",
            "result_removed",
            "result_already_delivered",
            "result_not_found",
            "result_not_allowed",
            "returned",
            "client_session_queue_watch",
            "client_session_queue_take_back",
            "client_session_queue_remove",
            "client_session_send_client_ref",
        ] {
            assert!(names.iter().any(|n| n == want), "missing fixture {want}");
        }
    }

    #[test]
    fn a_session_send_without_client_ref_still_decodes_and_stays_without_it() {
        let old =
            std::fs::read_to_string(fixture_dir().join("old_client_session_send.json")).unwrap();
        let msg: ClientMsg = serde_json::from_str(old.trim_end()).unwrap();
        match &msg {
            ClientMsg::SessionSend { client_ref, .. } => assert!(client_ref.is_none()),
            other => panic!("{other:?}"),
        }
        assert!(!serde_json::to_string(&msg).unwrap().contains("client_ref"));
    }

    #[test]
    fn a_welcome_without_the_feature_still_decodes() {
        let old = std::fs::read_to_string(fixture_dir().join("old_server_welcome.json")).unwrap();
        match serde_json::from_str::<ServerMsg>(old.trim_end()).unwrap() {
            ServerMsg::Welcome { features, .. } => {
                assert!(!features.iter().any(|f| f == FEATURE_SESSION_QUEUE));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn text_and_images_are_on_a_result_only_for_taken_back() {
        for (name, body) in fixtures() {
            if let Some(code) = name.strip_prefix("result_") {
                let v: serde_json::Value = serde_json::from_str(body.trim_end()).unwrap();
                let has = v.get("text").is_some() || v.get("images").is_some();
                assert_eq!(has, code == "taken_back", "{name}");
            }
        }
    }
}

#[cfg(test)]
mod merged_turns_wire_tests {
    use super::*;
    use crate::ipc::stream_json::Turn;
    use std::path::PathBuf;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/merged_turns")
            .join(name)
    }

    fn read(name: &str) -> String {
        std::fs::read_to_string(path(name)).unwrap()
    }

    fn merged_turn_started() -> ServerMsg {
        ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta: crate::ipc::stream_json::TurnDelta::TurnStarted {
                turn: Turn {
                    id: "t1".into(),
                    user_input: "oh and backfill the rows\n\nuse the new column name".into(),
                    timestamp: None,
                    blocks: vec![],
                    is_complete: false,
                    origin: None,
                    user_parts: vec![
                        "oh and backfill the rows".into(),
                        "use the new column name".into(),
                    ],
                    sent_from: None,
                    image_count: 0,
                },
            },
            host: None,
        }
    }

    #[test]
    fn the_feature_string_is_pinned_and_advertised_the_same_for_clients() {
        assert_eq!(FEATURE_MERGED_TURNS, "merged_turns_v1");
    }

    #[test]
    fn a_merged_turn_frame_matches_its_golden_fixture() {
        let json = serde_json::to_string(&merged_turn_started()).unwrap();
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::write(path("turn_started_merged.json"), format!("{json}\n")).unwrap();
        }
        assert_eq!(json, read("turn_started_merged.json").trim_end());
        let back: ServerMsg =
            serde_json::from_str(read("turn_started_merged.json").trim_end()).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), json);
    }

    #[test]
    fn an_old_turn_without_user_parts_decodes_and_encodes_without_the_field() {
        let old = read("old_turn_started.json");
        let msg: ServerMsg = serde_json::from_str(old.trim_end()).unwrap();
        match &msg {
            ServerMsg::SessionTurnDelta {
                delta: crate::ipc::stream_json::TurnDelta::TurnStarted { turn },
                ..
            } => assert!(turn.user_parts.is_empty()),
            other => panic!("{other:?}"),
        }
        assert!(!serde_json::to_string(&msg).unwrap().contains("user_parts"));
    }

    #[test]
    fn a_hello_declares_the_capability_and_an_old_hello_decodes_without_it() {
        let new: ClientMsg =
            serde_json::from_str(read("client_hello_merged_turns.json").trim_end()).unwrap();
        match &new {
            ClientMsg::Hello { capabilities, .. } => {
                assert_eq!(capabilities, &[FEATURE_MERGED_TURNS.to_string()])
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            serde_json::to_string(&new).unwrap(),
            read("client_hello_merged_turns.json").trim_end()
        );
        let old: ClientMsg =
            serde_json::from_str(read("old_client_hello.json").trim_end()).unwrap();
        match &old {
            ClientMsg::Hello { capabilities, .. } => assert!(capabilities.is_empty()),
            other => panic!("{other:?}"),
        }
        assert!(!serde_json::to_string(&old)
            .unwrap()
            .contains("capabilities"));
    }

    #[test]
    fn a_queue_entry_carries_merge_group_only_when_it_is_in_one() {
        let json = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/session_queue/snapshot_merge_group.json"),
        )
        .unwrap();
        match serde_json::from_str::<ServerMsg>(json.trim_end()).unwrap() {
            ServerMsg::SessionQueue { entries, .. } => {
                let groups: Vec<Option<u32>> = entries.iter().map(|e| e.merge_group).collect();
                assert_eq!(groups, [Some(1), Some(1), None, Some(2), Some(2)]);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod act_send_wire_tests {
    use super::*;
    use crate::ipc::act::{ActKind, ActProof, ActRefusal, ActState};

    fn proof() -> ActProof {
        ActProof {
            action_id: "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11".into(),
            created_at_ms: 1_795_000_000_000,
            sig: "c2ln".into(),
        }
    }

    fn round_trip_client(msg: ClientMsg) -> serde_json::Value {
        let json = serde_json::to_value(&msg).unwrap();
        let back: ClientMsg = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), json);
        json
    }

    fn round_trip_server(msg: ServerMsg) -> serde_json::Value {
        let json = serde_json::to_value(&msg).unwrap();
        let back: ServerMsg = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), json);
        json
    }

    #[test]
    fn the_device_action_verbs_round_trip_under_their_wire_names() {
        let send = round_trip_client(ClientMsg::DeviceActSend {
            host: "kobe".into(),
            tag: "cody-1".into(),
            text: "hi".into(),
            proof: proof(),
            images: vec![],
        });
        assert_eq!(send["type"], "device_act_send");
        assert_eq!(send["proof"]["created_at_ms"], 1_795_000_000_000u64);
        let stop = round_trip_client(ClientMsg::DeviceActStop {
            host: "kobe".into(),
            tag: "cody-1".into(),
            turn_id: Some("t3".into()),
            proof: proof(),
        });
        assert_eq!(stop["type"], "device_act_stop");
        let status = round_trip_client(ClientMsg::DeviceActStatus {
            host: "kobe".into(),
            action_ids: vec!["a".into()],
        });
        assert_eq!(status["type"], "device_act_status");
        let q = round_trip_client(ClientMsg::DeviceActivityQuery {
            request_id: "r".into(),
            since_ms: None,
            limit: Some(10),
            operator_nonce: Some("n".into()),
        });
        assert_eq!(q["type"], "device_activity_query");
    }

    #[test]
    fn a_stop_without_a_turn_id_decodes() {
        let stop: ClientMsg = serde_json::from_value(serde_json::json!({
            "type": "device_act_stop",
            "host": "kobe",
            "tag": "cody-1",
            "proof": {"action_id": "a", "created_at_ms": 1, "sig": "s"},
        }))
        .unwrap();
        assert!(matches!(
            stop,
            ClientMsg::DeviceActStop { turn_id: None, .. }
        ));
    }

    #[test]
    fn a_result_round_trips_and_an_unknown_reason_decodes_as_unknown() {
        let r = round_trip_server(ServerMsg::DeviceActResult {
            action_id: "a".into(),
            host: "kobe".into(),
            state: ActState::Refused,
            reason: Some(ActRefusal::StoppedOnHost),
            at_ms: 1,
            server_time_ms: 2,
            by: None,
            choice: None,
            revision: None,
            run_id: None,
            tag: None,
        });
        assert_eq!(r["type"], "device_act_result");
        assert_eq!(r["state"], "refused");
        assert_eq!(r["reason"], "stopped_on_host");
        let future: ServerMsg = serde_json::from_value(serde_json::json!({
            "type": "device_act_result",
            "action_id": "a",
            "host": "kobe",
            "state": "refused",
            "reason": "phase_of_the_moon",
            "at_ms": 1,
            "server_time_ms": 1,
        }))
        .unwrap();
        assert!(matches!(
            future,
            ServerMsg::DeviceActResult {
                reason: Some(ActRefusal::Unknown),
                ..
            }
        ));
        let audit = round_trip_server(ServerMsg::DeviceActAudit {
            device_id: "d".into(),
            tag: "t".into(),
            kind: ActKind::Stop,
            action_id: "a".into(),
            reason: ActRefusal::NotAct,
            at_ms: 1,
        });
        assert_eq!(audit["kind"], "stop");
        round_trip_server(ServerMsg::DeviceActivity {
            request_id: "r".into(),
            entries: vec![],
        });
    }

    #[test]
    fn the_approve_verb_and_the_switch_frames_round_trip_under_their_wire_names() {
        let approve = round_trip_client(ClientMsg::DeviceActApprove {
            host: "kobe".into(),
            tag: "cody-1".into(),
            card_id: "c".repeat(43),
            card_digest: "d".repeat(43),
            nonce: "n".repeat(22),
            answer: DeviceApproveAnswer::AllowOnce,
            proof: proof(),
        });
        assert_eq!(approve["type"], "device_act_approve");
        assert_eq!(approve["answer"], "allow_once");
        // An answer from the future (or one that must not exist) decodes `unknown`.
        for wire in ["allow_session", "allow_always", "deny_with_note", "x"] {
            let mut v = approve.clone();
            v["answer"] = wire.into();
            let msg: ClientMsg = serde_json::from_value(v).unwrap();
            assert!(matches!(
                msg,
                ClientMsg::DeviceActApprove {
                    answer: DeviceApproveAnswer::Unknown,
                    ..
                }
            ));
        }
        let set = round_trip_client(ClientMsg::DeviceApprovalsSet {
            request_id: "r".into(),
            enabled: true,
            operator_nonce: Some("n".into()),
        });
        assert_eq!(set["type"], "device_approvals_set");
        let get = round_trip_client(ClientMsg::DeviceApprovalsGet {
            request_id: "r".into(),
        });
        assert_eq!(get["type"], "device_approvals_get");
        let state = round_trip_server(ServerMsg::DeviceApprovalsState {
            request_id: None,
            enabled: Some(false),
            error: Some(DeviceApprovalsError::SaveFailed),
        });
        assert_eq!(state["type"], "device_approvals_state");
        assert_eq!(state["error"], "save_failed");
        assert!(state.get("request_id").is_none());
    }

    #[test]
    fn the_decide_verb_and_the_decisions_switch_frames_round_trip_under_their_wire_names() {
        let decide = round_trip_client(ClientMsg::DeviceActDecide {
            host: "studio".into(),
            tag: "cody-1".into(),
            request_id: "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11".into(),
            card_digest: "d".repeat(43),
            answer: DeviceDecisionAnswer::Choice {
                choice_id: "yes".into(),
            },
            proof: proof(),
        });
        assert_eq!(decide["type"], "device_act_decide");
        assert_eq!(
            decide["answer"],
            serde_json::json!({"kind": "choice", "choice_id": "yes"})
        );
        let dismiss = round_trip_client(ClientMsg::DeviceActDecide {
            host: "studio".into(),
            tag: "cody-1".into(),
            request_id: "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11".into(),
            card_digest: "d".repeat(43),
            answer: DeviceDecisionAnswer::Dismiss,
            proof: proof(),
        });
        assert_eq!(dismiss["answer"], serde_json::json!({"kind": "dismiss"}));
        // An answer from the future (or one that must not exist) decodes `unknown`.
        for wire in [
            serde_json::json!({"kind": "free_text", "text": "x"}),
            serde_json::json!({"kind": "other"}),
        ] {
            let mut v = decide.clone();
            v["answer"] = wire;
            let msg: ClientMsg = serde_json::from_value(v).unwrap();
            assert!(matches!(
                msg,
                ClientMsg::DeviceActDecide {
                    answer: DeviceDecisionAnswer::Unknown,
                    ..
                }
            ));
        }
        let set = round_trip_client(ClientMsg::DeviceDecisionsSet {
            request_id: "r".into(),
            enabled: true,
            operator_nonce: Some("n".into()),
        });
        assert_eq!(set["type"], "device_decisions_set");
        let get = round_trip_client(ClientMsg::DeviceDecisionsGet {
            request_id: "r".into(),
        });
        assert_eq!(get["type"], "device_decisions_get");
        let state = round_trip_server(ServerMsg::DeviceDecisionsState {
            request_id: None,
            enabled: None,
            error: Some(DeviceDecisionsError::NotOperatorApp),
        });
        assert_eq!(state["type"], "device_decisions_state");
        assert_eq!(state["error"], "not_operator_app");
        assert!(state.get("enabled").is_none(), "hidden from a refused peer");
        assert!(state.get("request_id").is_none());
    }

    #[test]
    fn the_perri_decision_verbs_and_frames_round_trip() {
        use crate::data::perri_decisions::{Answer, AnswerResult, AnsweredBy, AnsweredByKind};
        use serde_json::json;
        let get = round_trip_client(ClientMsg::PerriDecisionsGet {
            request_id: "r".into(),
        });
        assert_eq!(
            get,
            json!({"type": "perri_decisions_get", "request_id": "r"})
        );
        let answer = round_trip_client(ClientMsg::PerriDecisionAnswer {
            request_id: "r".into(),
            decision_id: "d".repeat(22),
            answer: Answer::RequestChanges,
            operator_nonce: Some("n".into()),
        });
        assert_eq!(answer["type"], "perri_decision_answer");
        assert_eq!(answer["answer"], "request_changes");
        assert_eq!(answer["operator_nonce"], "n");
        let list = round_trip_server(ServerMsg::PerriDecisions {
            request_id: None,
            decisions: vec![],
        });
        assert_eq!(list, json!({"type": "perri_decisions", "decisions": []}));
        let result = round_trip_server(ServerMsg::PerriDecisionAnswerResult {
            request_id: "r".into(),
            decision_id: "d".into(),
            result: AnswerResult::AnsweredElsewhere {
                by: AnsweredBy {
                    kind: AnsweredByKind::Mac,
                    name: "kobe".into(),
                },
                answer: Answer::Approve,
            },
        });
        assert_eq!(result["type"], "perri_decision_answer_result");
        assert_eq!(
            result["result"],
            json!({"code": "answered_elsewhere", "by": {"kind": "mac", "name": "kobe"}, "answer": "approve"})
        );
        // A newer daemon's answer or result code still decodes.
        let newer: ServerMsg = serde_json::from_value(json!({
            "type": "perri_decision_answer_result", "request_id": "r", "decision_id": "d",
            "result": {"code": "a_new_code"}
        }))
        .unwrap();
        assert!(matches!(
            newer,
            ServerMsg::PerriDecisionAnswerResult {
                result: AnswerResult::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn a_decision_flag_of_the_wrong_type_reads_closed_and_the_frame_still_decodes() {
        for bad in ["\"yes\"", "1", "null", "[true]", "{\"a\":1}"] {
            let text = format!(
                r#"{{"type":"decision_request","tag":"t","request_id":"r","prompt":"p","choices":[],"devices_may_answer":{bad},"you_may_answer":{bad}}}"#
            );
            match serde_json::from_str::<ServerMsg>(&text) {
                Ok(ServerMsg::DecisionRequest {
                    devices_may_answer,
                    you_may_answer,
                    ..
                }) => assert!(!devices_may_answer && !you_may_answer, "{bad}"),
                other => panic!("{bad}: {other:?}"),
            }
        }
        let on = r#"{"type":"decision_request","tag":"t","request_id":"r","prompt":"p","choices":[],"devices_may_answer":true,"you_may_answer":true}"#;
        assert!(matches!(
            serde_json::from_str::<ServerMsg>(on),
            Ok(ServerMsg::DecisionRequest {
                devices_may_answer: true,
                you_may_answer: true,
                ..
            })
        ));
    }

    #[test]
    fn the_new_decision_facts_are_omitted_when_unset_and_named_when_set() {
        let frame = |devices_may_answer, stays_on_host, you_may_answer| {
            serde_json::to_value(ServerMsg::DecisionRequest {
                tag: "t".into(),
                request_id: "r".into(),
                prompt: "p".into(),
                detail: None,
                choices: vec![],
                context_pane_id: None,
                host: None,
                deadline: None,
                agent_class: None,
                operator_presence: None,
                repo: None,
                repo_owner: None,
                devices_may_answer,
                stays_on_host,
                you_may_answer,
            })
            .unwrap()
        };
        let plain = frame(false, None, false);
        for key in ["devices_may_answer", "stays_on_host", "you_may_answer"] {
            assert!(plain.get(key).is_none(), "{key} is omitted when unset");
        }
        let set = frame(true, Some(DecisionStay::TooManyChoices), true);
        assert_eq!(set["devices_may_answer"], true);
        assert_eq!(set["stays_on_host"], "too_many_choices");
        assert_eq!(set["you_may_answer"], true);
        for (stay, name) in [
            (DecisionStay::TooLong, "too_long"),
            (DecisionStay::HiddenCharacters, "hidden_characters"),
        ] {
            assert_eq!(frame(false, Some(stay), false)["stays_on_host"], name);
        }
        let resolved = |by: Option<&str>| {
            serde_json::to_value(ServerMsg::DecisionResolved {
                tag: "t".into(),
                request_id: "r".into(),
                resolution: DecisionResolution::Answered,
                choice_id: Some("a".into()),
                host: None,
                by_device: by.map(str::to_string),
            })
            .unwrap()
        };
        assert!(resolved(None).get("by_device").is_none());
        assert_eq!(
            resolved(Some("Sample iPhone"))["by_device"],
            "Sample iPhone"
        );
    }

    #[test]
    fn an_older_frame_without_the_facts_decodes_with_them_unset() {
        let old: ServerMsg = serde_json::from_value(serde_json::json!({
            "type": "decision_request", "tag": "t", "request_id": "r", "prompt": "p",
            "choices": [{"id": "a", "label": "A"}]
        }))
        .unwrap();
        assert!(matches!(
            old,
            ServerMsg::DecisionRequest {
                devices_may_answer: false,
                stays_on_host: None,
                you_may_answer: false,
                ..
            }
        ));
        // A reason a newer daemon adds reads `unknown`, and does not fail the frame.
        let newer: ServerMsg = serde_json::from_value(serde_json::json!({
            "type": "decision_request", "tag": "t", "request_id": "r", "prompt": "p",
            "choices": [], "stays_on_host": "a_reason_from_the_future"
        }))
        .unwrap();
        assert!(matches!(
            newer,
            ServerMsg::DecisionRequest {
                stays_on_host: Some(DecisionStay::Unknown),
                ..
            }
        ));
    }

    #[test]
    fn an_attach_without_the_flag_is_the_attach_it_always_was() {
        let plain = round_trip_client(ClientMsg::SessionAttach {
            tag: "t".into(),
            host: None,
            approval_cards: false,
        });
        assert_eq!(
            plain,
            serde_json::json!({"type": "session_attach", "tag": "t"})
        );
        let cards = round_trip_client(ClientMsg::SessionAttach {
            tag: "t".into(),
            host: None,
            approval_cards: true,
        });
        assert_eq!(cards["approval_cards"], true);
        // An older app's attach has no field at all: it decodes with cards off.
        let old: ClientMsg =
            serde_json::from_value(serde_json::json!({"type": "session_attach", "tag": "t"}))
                .unwrap();
        assert!(matches!(
            old,
            ClientMsg::SessionAttach {
                approval_cards: false,
                ..
            }
        ));
        // And a gate with no `approvals` is exactly today's gate.
        let gate = round_trip_server(ServerMsg::SessionDeviceGate {
            tag: "t".into(),
            host: None,
            open: true,
            approvals: None,
            images: None,
        });
        assert_eq!(
            gate,
            serde_json::json!({"type": "session_device_gate", "tag": "t", "open": true})
        );
    }

    #[test]
    fn a_frame_type_an_older_primary_does_not_know_does_not_decode() {
        // What an older primary does with a card: the reply fails to decode and
        // is dropped (`UplinkSession::read` counts it as junk), never a crash.
        let card = serde_json::json!({
            "type": "session_approval_card_from_a_later_daemon", "tag": "t", "card": {}
        });
        assert!(serde_json::from_value::<ServerMsg>(card).is_err());
    }

    #[test]
    fn every_state_and_reason_has_its_snake_case_name() {
        for (s, name) in [
            (ActState::Received, "received"),
            (ActState::Queued, "queued"),
            (ActState::Delivered, "delivered"),
            (ActState::TakenBack, "taken_back"),
            (ActState::Stopped, "stopped"),
            (ActState::NotRunning, "not_running"),
            (ActState::Refused, "refused"),
            (ActState::Lost, "lost"),
            (ActState::Unknown, "unknown"),
        ] {
            assert_eq!(serde_json::to_value(s).unwrap(), name);
        }
        for r in [
            ActRefusal::NotAct,
            ActRefusal::Revoked,
            ActRefusal::NotAccepted,
            ActRefusal::BadProof,
            ActRefusal::Expired,
            ActRefusal::ClockSkew,
            ActRefusal::RateLimited,
            ActRefusal::HostUnreachable,
            ActRefusal::EgressMetadata,
            ActRefusal::FocusClosed,
            ActRefusal::NotAnswerable,
            ActRefusal::TooLong,
            ActRefusal::SlashCommand,
            ActRefusal::FileMention,
            ActRefusal::StoppedOnHost,
            ActRefusal::SessionEnded,
            ActRefusal::MayHaveReached,
            ActRefusal::Malformed,
        ] {
            assert_eq!(serde_json::to_value(r).unwrap(), r.as_str());
        }
        // The two the phone shows its own words for, by their wire names.
        for (r, name) in [
            (ActRefusal::FileMention, "file_mention"),
            (ActRefusal::MayHaveReached, "may_have_reached"),
        ] {
            assert_eq!(serde_json::to_value(r).unwrap(), name);
            assert_eq!(r.as_str(), name);
            let back: ActRefusal = serde_json::from_value(serde_json::json!(name)).unwrap();
            assert_eq!(back, r);
        }
    }

    #[test]
    fn a_device_queue_entry_names_its_device_and_a_typed_one_carries_no_device_name() {
        let entry = |kind, device_name: Option<&str>| QueueEntryWire {
            id: "q1".into(),
            kind,
            text: "hi".into(),
            image_count: 0,
            command: false,
            app_label: None,
            client_ref: None,
            device_name: device_name.map(String::from),
            can_take_back: true,
            merge_group: None,
        };
        let device =
            serde_json::to_value(entry(QueueEntryKindWire::Device, Some("iPhone"))).unwrap();
        assert_eq!(device["kind"], "device");
        assert_eq!(device["device_name"], "iPhone");
        let typed = serde_json::to_value(entry(QueueEntryKindWire::Typed, None)).unwrap();
        assert!(typed.get("device_name").is_none(), "{typed}");
    }

    #[test]
    fn a_local_turn_without_a_device_has_no_sent_from_key() {
        let turn = crate::ipc::stream_json::Turn {
            id: "t1".into(),
            user_input: "x".into(),
            timestamp: None,
            blocks: vec![],
            is_complete: false,
            origin: None,
            user_parts: vec![],
            sent_from: None,
            image_count: 0,
        };
        let json = serde_json::to_string(&turn).unwrap();
        assert!(!json.contains("sent_from"), "{json}");
        let old: crate::ipc::stream_json::Turn = serde_json::from_str(
            r#"{"id":"t1","user_input":"x","timestamp":null,"blocks":[],"is_complete":false}"#,
        )
        .unwrap();
        assert!(old.sent_from.is_none());
    }
}

#[cfg(test)]
mod act_unknown_state_wire_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_question_state_of_a_kind_this_build_does_not_know_decodes_to_unknown() {
        for state in [
            json!({"kind": "withdrawn"}),
            json!({"kind": "from_the_future", "by": "x", "extra": [1, 2]}),
            json!({"kind": ""}),
        ] {
            let got: QuestionState = serde_json::from_value(state.clone()).unwrap();
            assert_eq!(got, QuestionState::Unknown, "{state}");
        }
    }

    #[test]
    fn a_stall_state_this_build_does_not_know_decodes_to_unknown() {
        for state in ["expired", "escalated", ""] {
            let got: StallState = serde_json::from_value(json!(state)).unwrap();
            assert_eq!(got, StallState::Unknown, "{state:?}");
        }
    }

    #[test]
    fn the_known_question_and_stall_states_decode_and_round_trip_as_before() {
        let questions = [
            (
                json!({"kind": "open", "answerable": true}),
                QuestionState::Open { answerable: true },
            ),
            (
                json!({"kind": "open", "answerable": false}),
                QuestionState::Open { answerable: false },
            ),
            (
                json!({"kind": "answered", "by": "Rivera iPhone", "choice": "SQLite"}),
                QuestionState::Answered {
                    by: "Rivera iPhone".into(),
                    choice: Some("SQLite".into()),
                },
            ),
            (
                json!({"kind": "answered", "by": "mac-a"}),
                QuestionState::Answered {
                    by: "mac-a".into(),
                    choice: None,
                },
            ),
            (json!({"kind": "closed"}), QuestionState::Closed),
        ];
        for (wire, state) in questions {
            let got: QuestionState = serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(got, state, "{wire}");
            assert_eq!(serde_json::to_value(&state).unwrap(), wire);
        }
        for (wire, state) in [
            ("waiting", StallState::Waiting),
            ("approved", StallState::Approved),
            ("denied", StallState::Denied),
        ] {
            let got: StallState = serde_json::from_value(json!(wire)).unwrap();
            assert_eq!(got, state);
            assert_eq!(serde_json::to_value(state).unwrap(), json!(wire));
        }
    }

    #[test]
    fn an_attach_frame_holding_an_unknown_question_or_stall_state_still_decodes_as_a_whole() {
        let question: ServerMsg = serde_json::from_value(json!({
            "type": "session_question_state",
            "tag": "cody-1",
            "host": "kobe",
            "tool_use_id": "toolu_q1",
            "turn_id": "t4",
            "block_index": 1,
            "state": {"kind": "snoozed", "until": 5}
        }))
        .unwrap();
        match question {
            ServerMsg::SessionQuestionState {
                tag,
                host,
                tool_use_id,
                turn_id,
                block_index,
                state,
            } => {
                assert_eq!(
                    (tag.as_str(), host.as_deref(), tool_use_id.as_deref()),
                    ("cody-1", Some("kobe"), Some("toolu_q1"))
                );
                assert_eq!((turn_id.as_str(), block_index), ("t4", 1));
                assert_eq!(state, QuestionState::Unknown);
            }
            other => panic!("{other:?}"),
        }

        let stall: ServerMsg = serde_json::from_value(json!({
            "type": "session_approval_stall",
            "tag": "cody-1",
            "host": "kobe",
            "stall_id": "AAAAAAAAAAAAAAAA",
            "tool": "Bash",
            "target": "git push",
            "state": "timed_out"
        }))
        .unwrap();
        match stall {
            ServerMsg::SessionApprovalStall {
                tool,
                target,
                state,
                ..
            } => {
                assert_eq!((tool.as_str(), target.as_str()), ("Bash", "git push"));
                assert_eq!(state, StallState::Unknown);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
#[path = "protocol_autostart_tests.rs"]
mod autostart_wire_tests;
