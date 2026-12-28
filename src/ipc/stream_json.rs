//! Stream-json turn model + parser — the Rust port of the turn model that used
//! to live in the Swift `ChatModels.swift`.
//!
//! `claude --input-format stream-json --output-format stream-json --verbose`
//! emits one JSON object per line (NDJSON). This module parses those lines into
//! a structured [`Turn`] / [`TurnBlock`] model and assembles them into a
//! [`SessionTranscript`] that the daemon broadcasts to attached clients.
//!
//! ## Turn boundary
//!
//! A turn **completes on the `result` event** — NOT on EOF / process exit (a
//! single persistent process services many turns; verified empirically against
//! `claude` 2.1.158). A new user prompt arriving while a turn is still open
//! also flushes the open turn (defensive; this is how stored-session JSONL,
//! which has no `result` lines, delimits turns).
//!
//! ## Block taxonomy (parity with the Swift render model)
//!
//! `text`, `tool_use` (→ `ToolCall` or the `AskQuestion` card), and
//! `tool_result` content blocks are rendered. `thinking` blocks are dropped —
//! exactly as the Swift parser did — so the GUI renders identically to before
//! the daemon owned parsing.
//!
//! ## Retention
//!
//! [`SessionTranscript`] is a **cache**, not the record of truth — the stored
//! session JSONL under `~/.claude/projects/<encoded-cwd>/<session-id>.jsonl` is
//! authoritative, and the daemon already re-reads it on resume
//! ([`load_scrollback`]). Retention is bounded two ways, enforced after every
//! ingest:
//!
//! - **Turn count** ≤ [`RETAINED_TURNS`] (4× [`SCROLLBACK_TURNS`], the number
//!   of turns actually served on attach/resume — headroom beyond that window
//!   costs memory for no benefit).
//! - **Payload bytes** ≤ [`RETAINED_BYTES`] (32 MiB) — a turn-count cap alone
//!   does not bound memory, since `ToolResult` content and `ToolCall`
//!   `input_full` are retained verbatim and a single agentic turn can carry
//!   hundreds of large tool results.
//!
//! Newest data always wins: trimming drops the oldest complete turns first: if
//! a single retained turn is, on its own, over the byte budget (the
//! in-flight turn is never evicted as a whole to make room), its own oldest
//! blocks are shed instead, newest block last. The one accepted degradation:
//! a single turn whose own text has no blocks to shed (e.g. one oversized user
//! prompt) is retained over budget rather than dropped — being over a soft
//! budget is survivable, dropping human input or spinning forever is not.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::control_scan::scan_control_request;
use super::tasks::{parse_task_event, TaskEvent};
use crate::ipc::session_manager::merge;
use crate::model::batches::BatchRecord;
use crate::model::notes::{LedgerNote, NoteKind};

/// How many turns a fresh attach or resume is served. Do not change this
/// value or its two call sites as part of retention work — it is a separate,
/// already-tested concern (see `.claude/prds/bounded-transcript-memory.md`).
pub const SCROLLBACK_TURNS: usize = 30;

/// Hard cap on retained turns — 4× the served window. The in-memory
/// transcript is a cache; the on-disk JSONL is authoritative and is re-read
/// on resume, so anything past the served window is pure headroom.
pub const RETAINED_TURNS: usize = 4 * SCROLLBACK_TURNS;

/// Hard cap on retained payload bytes per session. A turn cap alone does not
/// bound memory: `TurnBlock::ToolResult.content` and
/// `TurnBlock::ToolCall.input_full` are retained verbatim, and one agentic
/// turn can carry hundreds of ≥256 KB tool results.
pub const RETAINED_BYTES: usize = 32 * 1024 * 1024; // 32 MiB

/// Fixed per-block accounting overhead. Without it, a block whose only
/// content is empty strings (e.g. a degenerate `ResultSummary`) would cost
/// nothing against the byte budget no matter how many are retained.
const BLOCK_OVERHEAD: usize = 64;

/// Fixed per-turn accounting overhead, on top of its blocks' own accounting.
const TURN_OVERHEAD: usize = 128;

// ── turn model ──────────────────────────────────────────────────────────────

/// One render block within a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnBlock {
    Text {
        text: String,
        /// The Agent/Task call this prose came from, when a subagent said it
        /// (`"?"` when the event is marked as a subagent's but names no
        /// parent). `None` for the main agent's own prose.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ToolCall {
        tool_name: String,
        /// One-liner for the collapsed row.
        input_summary: String,
        /// Pretty JSON for possible expansion.
        input_full: String,
        /// The CLI's `tool_use.id`: a durable identity for the call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        /// `input.file_path` / `input.notebook_path` of a file tool
        /// (Read, Write, Edit, MultiEdit, NotebookEdit), kept whole so a
        /// client can count distinct files.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// When the call was made: the source line's timestamp, else (live
        /// only) the daemon's receive time, else unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<chrono::DateTime<chrono::Utc>>,
        /// See [`TurnBlock::Text::parent_tool_use_id`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ToolResult {
        /// Empty for a quiet success: kept on the wire so a client can tell
        /// a finished call from a running one.
        content: String,
        is_error: bool,
        /// The `tool_use_id` of the call this answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        /// When the result arrived (same rule as [`TurnBlock::ToolCall::ts`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<chrono::DateTime<chrono::Utc>>,
        /// See [`TurnBlock::Text::parent_tool_use_id`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ResultSummary {
        duration_ms: u64,
        cost_usd: f64,
        is_error: bool,
        /// The operator pressed Stop: the CLI reports an interrupted turn as an
        /// error result (`error_during_execution`), which is not a failure the
        /// operator should be alarmed by — clients render it as "Interrupted".
        #[serde(default)]
        interrupted: bool,
    },
    ErrorMessage {
        message: String,
    },
    /// Structured question extracted from an `AskUserQuestion` tool_use block
    /// (or a `CONFIRM:` line). Rendered natively as an option card.
    AskQuestion {
        question: String,
        header: String,
        options: Vec<AskOption>,
        multi_select: bool,
        /// The `AskUserQuestion` call's own `tool_use_id`, so a client can tell
        /// the approval form already handles this question. Absent (and left
        /// out of the JSON) for a `CONFIRM:` expansion, which has no tool call
        /// and stays an interactive card.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
    },
    /// A daemon-authored transcript marker ("Model changed to Opus (from
    /// Sonnet) by you."). Not a message: it is never sent to the agent and
    /// never starts a turn. Rendered inline as a system marker, and restored
    /// from the session's notes ledger when a transcript is rebuilt.
    /// (`note_kind`, not `kind`: `kind` is this enum's own tag.)
    Note {
        note_kind: NoteKind,
        text: String,
        ts: chrono::DateTime<chrono::Utc>,
        /// Only on `note_kind: "visual"`: the picture on offer. A `visual`
        /// that does not decode is `None` (the block is a plain note).
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::ipc::visual_wire::lenient_visual"
        )]
        visual: Option<crate::ipc::visual_wire::VisualOffer>,
    },
}

impl TurnBlock {
    /// A main-agent prose block.
    pub fn text(text: impl Into<String>) -> Self {
        TurnBlock::Text {
            text: text.into(),
            parent_tool_use_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskOption {
    pub label: String,
    pub description: String,
    /// True when this is Perri's (or the agent's) recommended choice. Only
    /// ever set from the `CONFIRM:` compact JSON's `"r"` key today — the GUI
    /// renders it as a "(recommended)" suffix on the option label.
    #[serde(default)]
    pub recommended: bool,
}

/// One complete user→assistant exchange.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    /// Stable id assigned by the daemon (monotonic per transcript).
    pub id: String,
    pub user_input: String,
    /// ISO-8601 timestamp from the stream, if present.
    pub timestamp: Option<String>,
    pub blocks: Vec<TurnBlock>,
    pub is_complete: bool,
    /// What opened the turn when it was not something the user typed: output
    /// from a terminal the focus follows, or a follow notice. Derived from the
    /// prompt's text, so a reloaded transcript gets it too; on a live session
    /// the daemon takes back a Mother job notice origin from a turn it did
    /// not write as a notice ([`SessionTranscript::disown_notice_origin`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<TurnOrigin>,
    /// Two or more entries: the turn answers a merged frame, and these are the
    /// messages as typed, in order (`user_input` is them joined by a blank
    /// line). Set only where the daemon knows the split (see
    /// [`SessionTranscript::adopt_batch`]), never read from text alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_parts: Vec<String>,
    /// The turn answers a message an Act device sent ("from iPhone"). Set only
    /// from the daemon's own record of the queue entry it wrote (and, after a
    /// rebuild, from the notes ledger), never read from the prompt's text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_from: Option<SentFrom>,
    /// How many pictures the user message this turn answers carried (its
    /// `"type":"image"` blocks), stored replay and live echo alike. A count
    /// only: image bytes never leave the satellite again, to any client.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub image_count: u32,
}

/// Which Act device sent the message a turn answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentFrom {
    pub device_name: String,
    pub device_kind: crate::ipc::devices::DeviceKind,
}

/// Where a turn's prompt came from when the daemon wrote it (see
/// [`parse_terminal_origin`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnOrigin {
    /// Output from followed terminals (and any follow notices sent with it,
    /// as items of kind `notice`), in the order the message has them.
    TerminalDelivery { items: Vec<DeliveryItem> },
    /// Follow notices only (following started, stopped, paused, resumed).
    TerminalFollowNotice { items: Vec<NoticeItem> },
    /// A Mother job notice: one item per `<nostromo-mother-job …/>` element
    /// (see [`parse_mother_origin`]). Never the session's title.
    MotherJobNotice { items: Vec<MotherNoticeItem> },
    /// The CLI woke the agent because a background task finished or a Monitor
    /// emitted an event (see [`parse_task_wake`]): one item per
    /// `<task-notification>` element, `omitted` more beyond the cap. Never the
    /// session's title and never counted as a prompt.
    TaskWake {
        items: Vec<TaskWakeItem>,
        #[serde(default, skip_serializing_if = "is_zero")]
        omitted: u32,
    },
    /// Messages from other Claude sessions (see [`parse_peer_origin`]): one
    /// item per message, back-to-back ones merged, `omitted` more beyond the
    /// cap. Never the session's title and never counted as a prompt.
    PeerMessage {
        items: Vec<PeerMessageItem>,
        #[serde(default, skip_serializing_if = "is_zero")]
        omitted: u32,
    },
    /// Text the CLI injected as a user message that the user did not type: a
    /// loaded skill (`kind` `skill`), a conversation summary (`summary`) or
    /// anything else the daemon knows it did not write (`other`). `text` is
    /// sanitised and capped. Never the title, never counted as a prompt.
    InjectedContext {
        kind: String,
        title: String,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    /// A slash command the CLI answered itself, with no model turn (`/context`,
    /// `/model haiku`): drawn as a muted, collapsible record, never as a message
    /// from the user. `output` has the `<local-command-*>` wrapper removed and
    /// is sanitised, redacted and capped; `stream` is `stdout` or `stderr`.
    /// Never the session's title and never counted as a prompt (see
    /// [`local_command`]).
    LocalCommand {
        command: String,
        #[serde(default)]
        args: String,
        #[serde(default)]
        output: String,
        #[serde(default = "default_local_stream")]
        stream: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        /// What a `/compact` did (tokens before and after, or why it failed):
        /// set only on a `compact` record, from the CLI's own compaction
        /// lines (see [`ParsedLine::Compaction`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compact: Option<CompactInfo>,
    },
    /// An origin this build does not know (a newer daemon wrote it): read as
    /// such rather than failing the whole turn.
    #[serde(other)]
    Unknown,
}

/// The outcome of one `/compact`, carried by its record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn default_local_stream() -> String {
    "stdout".to_owned()
}

impl TurnOrigin {
    /// A local slash command's record: not a prompt, not a title.
    pub fn is_local_command(&self) -> bool {
        matches!(self, Self::LocalCommand { .. })
    }

    /// An origin the daemon or the CLI wrote as an event, never a person: a
    /// Mother job notice, a task wake, terminal output or a follow notice, a
    /// PR notice, a review request or a subscription message. A turn with one
    /// never carries a device's label ([`Turn::sent_from`]).
    pub fn is_notice_origin(&self) -> bool {
        match self {
            Self::MotherJobNotice { .. }
            | Self::TaskWake { .. }
            | Self::TerminalDelivery { .. }
            | Self::TerminalFollowNotice { .. } => true,
            Self::InjectedContext { kind, .. } => {
                kind == injected::PR_NOTICE_KIND || kind == injected::SUBSCRIPTION_KIND
            }
            _ => false,
        }
    }

    /// An origin the CLI created: a message the user did not type, whose
    /// provenance the session manager checks against what the daemon wrote.
    pub fn is_cli_injected(&self) -> bool {
        matches!(
            self,
            Self::PeerMessage { .. } | Self::InjectedContext { .. }
        )
    }
}

/// One `<cross-session-message>` element of a [`TurnOrigin::PeerMessage`].
/// Plain, sanitised and capped data; `from_mode` is a string so a newer value
/// never fails a decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMessageItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_socket: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// One `<task-notification>` element of a [`TurnOrigin::TaskWake`]. Plain,
/// sanitised and capped data: never an event, result, note, usage or output
/// path. `kind` and `outcome` are strings so a newer value never fails a decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWakeItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// `shell`, `monitor`, `agent` or `other`.
    pub kind: String,
    /// `new_output`, `completed`, `failed`, `stopped`, `ended` or `event`.
    pub outcome: String,
    #[serde(default)]
    pub description: String,
}

/// One `<nostromo-mother-job …/>` element of a [`TurnOrigin::MotherJobNotice`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotherNoticeItem {
    pub job_id: String,
    pub title: String,
    pub state: String,
    /// The earlier states the notice reports, oldest first.
    #[serde(default)]
    pub since: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// The number at the end of a `…/pull/<n>` PR URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u32>,
    /// The job's cost in whole US cents, from the element's `cost_usd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_cents: Option<u64>,
    /// The element's `reason` (`failure: <class>`, or a needs-you question's
    /// first line), capped at the notice renderer's own limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One `<nostromo-terminal-output>` element (or, with kind `notice`, one
/// follow notice) of a [`TurnOrigin::TerminalDelivery`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryItem {
    pub terminal_id: String,
    pub pane: String,
    /// `lines`, `screen`, `selection` or `notice`.
    pub kind: String,
    /// Lines the delivery had before the head/tail cap.
    pub lines: usize,
    /// Lines the cap left out.
    pub omitted: usize,
    /// Secrets replaced by a `[redacted: …]` marker.
    pub redactions: usize,
    /// A notice's event (`started`, `stopped`, `paused`, `resumed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// A notice's reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One `<nostromo-terminal-follow …/>` notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeItem {
    pub terminal_id: String,
    pub pane: String,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Summary fired by a `result` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultSummary {
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub is_error: bool,
    /// See [`TurnBlock::ResultSummary::interrupted`].
    #[serde(default)]
    pub interrupted: bool,
    /// The CLI ended the turn at the session's spend cap (`--max-budget-usd`;
    /// its result's `subtype` is `error_max_budget_usd`). Local only; never on
    /// the wire.
    #[serde(skip)]
    pub budget_exhausted: bool,
}

/// Live session lifecycle state, broadcast as `SessionState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    MidTurn,
    AwaitingPermission,
    Crashed,
}

/// Incremental update to a transcript, broadcast to attached clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "delta", rename_all = "snake_case")]
pub enum TurnDelta {
    /// A new user prompt started a turn.
    TurnStarted { turn: Turn },
    /// A block was appended to an in-flight turn.
    BlockAppended { turn_id: String, block: TurnBlock },
    /// A `result` event completed a turn.
    TurnCompleted {
        turn_id: String,
        summary: ResultSummary,
        /// Total context-window tokens at turn completion (input + cache_read + cache_creation).
        /// None when the stream didn't include usage data for this turn.
        context_tokens: Option<u64>,
    },
    /// The in-flight turn was aborted (e.g. the child crashed).
    TurnErrored {
        turn_id: String,
        message: String,
        /// The turn was never a real one (a phantom prompt dropped when the
        /// next prompt arrived), not a turn that ended: its owner must not
        /// treat it as a turn end. Local only; never on the wire.
        #[serde(skip)]
        discarded: bool,
    },
    /// A [`TurnBlock::Note`] was added after the turn `turn_id` (the latest
    /// turn when the note was made). `turn_id: None` means the session has no
    /// turn yet: the note is shown on its own, and it also leads the blocks of
    /// the next `TurnStarted` turn (clients replace the standalone copy then).
    Note {
        turn_id: Option<String>,
        block: TurnBlock,
    },
}

// ── line parsing ──────────────────────────────────────────────────────────────

/// One parsed stream-json line, before turn assembly.
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedLine {
    /// `session_id` observed (carried on `system`/`init` and most events).
    SessionId(String),
    /// A user message with plain-string (or text-array) content — a human
    /// prompt that opens a new turn.
    UserPrompt {
        text: String,
        is_replay: bool,
        timestamp: Option<String>,
        /// The line says the host sent it (`promptSource`/`turnOrigin` of
        /// `sdk`, as a stored session records a prompt written on stdin): so
        /// its text is the user's or the daemon's, whatever shape it has.
        host_sent: bool,
        /// The line says a person typed it (`origin.kind: "human"`, `promptSource`
        /// `typed`/`queued`): its text is the user's, whatever its shape.
        human: bool,
        /// The line says it is a conversation summary (`isCompactSummary`).
        compact_summary: bool,
        /// A stored line says the CLI injected it (`isMeta`, a peer/scheduled
        /// `origin`/`turnOrigin`, `promptSource: "system"`). Only a stored
        /// session records this: the live stream carries none of these fields.
        injected: bool,
        /// The message's `"type":"image"` blocks (a count, never the bytes).
        image_count: u32,
    },
    /// What a local slash command printed (see [`local_command`] for the rule):
    /// a live assistant line with `local_command_run`, a user line holding
    /// `<local-command-stdout|stderr>`, or a stored `system`/`local_command`
    /// line. `command`/`args` are known only from `local_command_run`; the
    /// others get them from context. Opens a record turn.
    LocalCommandOutput {
        command: Option<String>,
        args: Option<String>,
        output: String,
        stream: String,
        truncated: bool,
        timestamp: Option<String>,
        /// It arrived as a user line (the CLI's replay of a local command's
        /// answer): live, only meaningful while a typed `/` write is unanswered.
        from_user_line: bool,
    },
    /// A conversation compaction, from a `compact_boundary` line (live
    /// `compact_metadata` in snake_case, stored `compactMetadata` in camelCase:
    /// `trigger`, token counts) or a `system/status` line carrying
    /// `compact_result`. Opens no turn: a boundary sets the context figure and
    /// a manual one (or a failure) waits for its `/compact` record.
    Compaction {
        trigger: Option<String>,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
        /// `Some(true)` for `compact_result: "success"`, `Some(false)` for any
        /// other result; `None` on a boundary.
        succeeded: Option<bool>,
        error: Option<String>,
    },
    /// The CLI's harness line for a typed slash command (`<command-name>`,
    /// `<command-message>`, `<command-args>`). By itself it opens no turn: a
    /// local command's output claims it, a prompt-type command is the user's
    /// own turn (live: at once; stored: unless output follows).
    CommandEcho {
        name: String,
        args: String,
        is_replay: bool,
        timestamp: Option<String>,
    },
    /// A `<task-notification>` user event: the CLI woke the agent for a
    /// finished background task or a Monitor event. Opens a turn of its own.
    TaskWake {
        items: Vec<TaskWakeItem>,
        omitted: u32,
        timestamp: Option<String>,
    },
    /// Blocks to append to the current in-flight turn — assistant content
    /// blocks, or `tool_result` blocks carried on a `user` event.
    /// `context_tokens` is the total context-window usage extracted from the
    /// assistant message's `usage` field (input + cache_read + cache_creation).
    Blocks {
        blocks: Vec<TurnBlock>,
        context_tokens: Option<u64>,
        /// `message.model` of an assistant event: the model that answered.
        model: Option<String>,
        /// The line's own `timestamp`, if it carries one (stored JSONL lines
        /// and live `user` lines do; live `assistant` lines do not).
        timestamp: Option<String>,
        /// The Agent/Task call a subagent's line belongs to (`"?"` for a
        /// sidechain line that names none); `None` for the main agent.
        parent_tool_use_id: Option<String>,
    },
    /// Turn boundary.
    Result(ResultSummary),
    /// The model a `system`/`init` event reports (re-emitted at the start of
    /// every turn), with the event's session id.
    Model {
        model: String,
        source: ModelReportSource,
        session_id: Option<String>,
    },
    /// The CLI substituted a fallback model (`system` / `model_fallback`).
    ModelFallback {
        original: Option<String>,
        fallback: Option<String>,
        content: Option<String>,
    },
    /// A background-task event (`task_started`, `task_progress`,
    /// `task_updated`, `task_notification`, `background_tasks_changed`). It
    /// renders nothing: the session's task registry consumes it.
    Task(TaskEvent),
    /// The answer to a control request the daemon sent.
    ControlResponse {
        request_id: String,
        ok: bool,
        error: Option<String>,
        error_code: Option<String>,
        /// The response payload (`response.response`), or `Null`.
        body: Value,
    },
    /// A request the CLI makes of its host (`control_request`): today only
    /// `can_use_tool`, the permission prompt. `request` is the inner request
    /// object, exactly as received (it carries `subtype`).
    ControlRequest {
        request_id: String,
        subtype: String,
        request: Value,
    },
    /// A `control_request` that cannot be handled as a [`ParsedLine::ControlRequest`]:
    /// its JSON does not parse (nested deeper than `serde_json` allows, malformed,
    /// cut off), the line is longer than [`MAX_CONTROL_REQUEST_PARSE_BYTES`], or its
    /// `request_id` is not a string. The CLI waits for an answer to such a request
    /// all the same, so what a shallow scan recovered is handed over to answer it:
    /// `request_id` (a string or a number, as the same JSON value; `None` when it
    /// could not be recovered), `subtype` and `tool_name`.
    UnreadableControlRequest {
        request_id: Option<Value>,
        subtype: Option<String>,
        tool_name: Option<String>,
    },
    /// The CLI withdrew a request it made earlier (`control_cancel_request`),
    /// e.g. because the turn was interrupted.
    ControlCancel { request_id: String },
}

/// A `control_request` line longer than this is not parsed as JSON: it is scanned
/// for its id and answered as unreadable (a request this large is not one a human
/// could be asked about).
pub const MAX_CONTROL_REQUEST_PARSE_BYTES: usize = 4 * 1024 * 1024;

/// Where a reported model came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelReportSource {
    Init,
    Assistant,
}

/// `parent_tool_use_id` for subagent traffic that doesn't say which call it
/// belongs to (an `isSidechain: true` event with no parent id).
pub const UNKNOWN_PARENT: &str = "?";

/// Parse one NDJSON line from the stream-json output. Returns `None` for lines
/// we render nothing from (`rate_limit_event`, hook chatter, blank lines, …).
///
/// A `control_request` that cannot be parsed in full (see
/// [`ParsedLine::UnreadableControlRequest`]) is never dropped: dropping it would
/// leave the CLI waiting for an answer for ever.
pub fn parse_line(line: &str) -> Option<ParsedLine> {
    let line = line.trim();
    let oversize = line.len() > MAX_CONTROL_REQUEST_PARSE_BYTES;
    if oversize {
        // Not parsed as JSON if it is a control request; any other line is parsed as always.
        if let Some(unreadable) = scan_unreadable(line) {
            return Some(unreadable);
        }
    }
    match serde_json::from_str::<Value>(line) {
        Ok(v) => parse_value(&v),
        Err(_) if oversize => None, // already scanned
        Err(_) => scan_unreadable(line),
    }
}

/// A control request that `serde_json` could not read, from a shallow scan of `line`.
fn scan_unreadable(line: &str) -> Option<ParsedLine> {
    let hint = scan_control_request(line)?;
    Some(ParsedLine::UnreadableControlRequest {
        request_id: hint.request_id,
        subtype: hint.subtype,
        tool_name: hint.tool_name,
    })
}

fn parse_value(v: &Value) -> Option<ParsedLine> {
    let obj = v.as_object()?;

    match obj.get("type")?.as_str()? {
        "system" => parse_system_event(obj),

        "control_response" => parse_control_response(obj),

        "control_request" => parse_control_request(obj),

        "control_cancel_request" => Some(ParsedLine::ControlCancel {
            request_id: obj.get("request_id")?.as_str()?.to_string(),
        }),

        "assistant" => {
            if let Some(local) = parse_local_command_assistant(obj) {
                return Some(local);
            }
            let msg = obj.get("message")?;
            // A subagent's messages arrive on the parent's stdout too, carrying
            // the subagent's model: that is not what the session runs on.
            let parent_tool_use_id = subagent_parent(obj);
            let from_subagent = parent_tool_use_id.is_some();
            let model = msg
                .get("model")
                .and_then(|m| m.as_str())
                .filter(|m| !m.is_empty() && !from_subagent && *m != "<synthetic>")
                .map(str::to_string);
            let Some(content) = msg.get("content").and_then(|c| c.as_array()) else {
                return model.map(|model| ParsedLine::Blocks {
                    blocks: vec![],
                    context_tokens: None,
                    model: Some(model),
                    timestamp: None,
                    parent_tool_use_id: None,
                });
            };
            let blocks: Vec<TurnBlock> = content
                .iter()
                .filter_map(parse_content_block)
                .flat_map(expand_confirm)
                .collect();
            // Extract total context-window usage: input + cache_read + cache_creation.
            // These three sum to the number of tokens currently occupying the context window.
            let context_tokens = msg.get("usage").and_then(|u| {
                let input = u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                let cached = u
                    .get("cache_read_input_tokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let creating = u
                    .get("cache_creation_input_tokens")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                let total = input + cached + creating;
                if total > 0 {
                    Some(total)
                } else {
                    None
                }
            });
            if blocks.is_empty() && context_tokens.is_none() && model.is_none() {
                None
            } else {
                Some(ParsedLine::Blocks {
                    blocks,
                    context_tokens,
                    model,
                    timestamp: line_timestamp(obj),
                    parent_tool_use_id,
                })
            }
        }

        "user" => parse_user_event(obj),
        "attachment" => parse_queued_peer_attachment(obj),

        "result" => Some(ParsedLine::Result(ResultSummary {
            duration_ms: obj.get("duration_ms").and_then(|x| x.as_u64()).unwrap_or(0),
            cost_usd: obj
                .get("total_cost_usd")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
            is_error: obj
                .get("is_error")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            // Only the daemon knows an interrupt was requested; the transcript
            // sets this when it consumes the result (see
            // `SessionTranscript::mark_interrupt_requested`).
            interrupted: false,
            budget_exhausted: obj.get("subtype").and_then(|x| x.as_str())
                == Some("error_max_budget_usd"),
        })),

        // rate_limit_event and any other type render nothing.
        _ => None,
    }
}

/// Is a user line the echo of a stdin write (`isReplay`)? Not when the CLI's
/// own record field says a peer session sent it: `origin.kind: "peer"` is set
/// by the CLI on a message it drained from another session, and the host's
/// frame cannot carry it (the daemon builds the frame; typed text is only its
/// `content`). Such a line is the CLI's own, as an idle peer message is.
fn line_is_echo(obj: &serde_json::Map<String, Value>) -> bool {
    let peer = obj
        .get("origin")
        .and_then(|o| o.get("kind"))
        .and_then(|k| k.as_str())
        == Some("peer");
    obj.get("isReplay").and_then(|x| x.as_bool()) == Some(true) && !peer
}

/// A stored `attachment` record of a queued command the CLI drained into a
/// running turn, when the record's own `origin.kind` says a peer session sent
/// it: the mid-turn form of a peer message (no `user` record exists for it).
/// Read by the record's provenance field, never by its text: any other queued
/// command (the user's own mid-turn message) stays unread, as it always was.
/// The prompt is the untrusted text; the origin parsers read its shape only
/// after this field vouched for it.
fn parse_queued_peer_attachment(obj: &serde_json::Map<String, Value>) -> Option<ParsedLine> {
    let att = obj.get("attachment")?.as_object()?;
    if att.get("type")?.as_str()? != "queued_command" {
        return None;
    }
    if att.get("origin")?.get("kind")?.as_str()? != "peer" {
        return None;
    }
    let text = match att.get("prompt")? {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim().to_owned();
    if text.is_empty() {
        return None;
    }
    Some(ParsedLine::UserPrompt {
        text,
        is_replay: false,
        timestamp: line_timestamp(obj).or_else(|| line_timestamp(att)),
        host_sent: false,
        human: false,
        compact_summary: false,
        injected: true,
        image_count: 0,
    })
}

/// The line's top-level `timestamp`, if it has one.
fn line_timestamp(obj: &serde_json::Map<String, Value>) -> Option<String> {
    obj.get("timestamp")
        .and_then(|x| x.as_str())
        .map(str::to_string)
}

/// Which subagent call an event belongs to: its top-level
/// `parent_tool_use_id` when non-null, else [`UNKNOWN_PARENT`] when the event
/// is marked `isSidechain: true` without one, else `None` (the main agent).
fn subagent_parent(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let named = obj
        .get("parent_tool_use_id")
        .and_then(|p| p.as_str())
        .filter(|p| !p.is_empty());
    if let Some(parent) = named {
        return Some(parent.to_string());
    }
    let sidechain = obj.get("isSidechain").and_then(|x| x.as_bool()) == Some(true);
    sidechain.then(|| UNKNOWN_PARENT.to_string())
}

/// `system` events: the init event (session id, and the model the turn runs
/// on), a model fallback, or anything else that carries a session id.
fn parse_system_event(obj: &serde_json::Map<String, Value>) -> Option<ParsedLine> {
    let str_field = |k: &str| obj.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let session_id = str_field("session_id");
    match obj.get("subtype").and_then(|x| x.as_str()) {
        Some("init") => match str_field("model").filter(|m| !m.is_empty()) {
            Some(model) => Some(ParsedLine::Model {
                model,
                source: ModelReportSource::Init,
                session_id,
            }),
            None => session_id.map(ParsedLine::SessionId),
        },
        Some("local_command") => {
            let text = str_field("content")?;
            let (stream, body) = split_local_output(&text)?;
            let (output, truncated) = record_output(body);
            Some(ParsedLine::LocalCommandOutput {
                command: None,
                args: None,
                output,
                stream: stream.to_owned(),
                truncated,
                timestamp: line_timestamp(obj),
                from_user_line: false,
            })
        }
        Some("compact_boundary") => {
            let meta = obj
                .get("compact_metadata")
                .or_else(|| obj.get("compactMetadata"))
                .and_then(|m| m.as_object());
            let num = |snake: &str, camel: &str| {
                meta.and_then(|m| m.get(snake).or_else(|| m.get(camel)))
                    .and_then(|x| x.as_u64())
            };
            Some(ParsedLine::Compaction {
                trigger: meta
                    .and_then(|m| m.get("trigger"))
                    .and_then(|x| x.as_str())
                    .map(str::to_owned),
                pre_tokens: num("pre_tokens", "preTokens"),
                post_tokens: num("post_tokens", "postTokens"),
                succeeded: None,
                error: None,
            })
        }
        Some("status") => match str_field("compact_result") {
            Some(result) => Some(ParsedLine::Compaction {
                trigger: None,
                pre_tokens: None,
                post_tokens: None,
                succeeded: Some(result == "success"),
                error: str_field("compact_error")
                    .map(|e| crate::data::work::untrusted::one_line(&e, 512)),
            }),
            None => session_id.map(ParsedLine::SessionId),
        },
        Some("model_fallback")
        | Some("model_refusal_fallback")
        | Some("model_consent_fallback") => Some(ParsedLine::ModelFallback {
            original: str_field("original_model"),
            fallback: str_field("fallback_model"),
            content: str_field("content"),
        }),
        Some(
            subtype @ ("task_started"
            | "task_progress"
            | "task_updated"
            | "task_notification"
            | "background_tasks_changed"),
        ) => match parse_task_event(subtype, obj) {
            Some(event) => Some(ParsedLine::Task(event)),
            // Malformed: treated like any other `system` line.
            None => session_id.map(ParsedLine::SessionId),
        },
        _ => session_id.map(ParsedLine::SessionId),
    }
}

/// `{"type":"control_response","response":{"subtype":"success"|"error",
/// "request_id":…, "error":…, "error_code":…, "response":{…}}}`.
fn parse_control_response(obj: &serde_json::Map<String, Value>) -> Option<ParsedLine> {
    let response = obj.get("response")?;
    let str_field = |k: &str| response.get(k).and_then(|x| x.as_str()).map(str::to_string);
    Some(ParsedLine::ControlResponse {
        request_id: str_field("request_id")?,
        ok: response.get("subtype").and_then(|x| x.as_str()) == Some("success"),
        error: str_field("error"),
        error_code: str_field("error_code"),
        body: response.get("response").cloned().unwrap_or(Value::Null),
    })
}

fn parse_control_request(obj: &serde_json::Map<String, Value>) -> Option<ParsedLine> {
    let request = obj.get("request").cloned().unwrap_or(Value::Null);
    let subtype = request.get("subtype").and_then(|x| x.as_str());
    match obj.get("request_id") {
        Some(Value::String(id)) => Some(ParsedLine::ControlRequest {
            request_id: id.clone(),
            subtype: subtype.unwrap_or_default().to_string(),
            request,
        }),
        // An id that is not a string is still answered, as the same value.
        other => Some(ParsedLine::UnreadableControlRequest {
            request_id: other.filter(|id| id.is_number()).cloned(),
            subtype: subtype.map(str::to_string),
            tool_name: request
                .get("tool_name")
                .and_then(|x| x.as_str())
                .filter(|name| name.len() <= 256)
                .map(str::to_string),
        }),
    }
}

fn parse_user_event(obj: &serde_json::Map<String, Value>) -> Option<ParsedLine> {
    let parent_tool_use_id = subagent_parent(obj);
    let content = obj.get("message")?.get("content")?;

    // Sub-agent prompts are emitted on the parent process's stdout as `user`
    // events tagged `isSidechain: true`. They are NOT human input — dropping
    // them here prevents a spurious cornflower user bubble / new turn. The
    // sub-agent's prompt is still visible via the parent's `Agent` tool_use
    // block (rendered expandable in the GUI). The one exception: a sidechain
    // event made only of `tool_result` blocks carries a subagent call's
    // result, not a prompt, and is kept (tagged with its parent).
    // A newer CLI tags the prompt with `parent_tool_use_id` alone.
    let sidechain = obj.get("isSidechain").and_then(|x| x.as_bool()) == Some(true)
        || obj
            .get("parent_tool_use_id")
            .and_then(|p| p.as_str())
            .is_some_and(|p| !p.is_empty());
    if sidechain && !is_only_tool_results(content) {
        return None;
    }

    // Plain-string content → a human prompt (new turn), unless it's a
    // harness-injected notification (see is_harness_notification below).
    if let Some(s) = content.as_str() {
        if s.trim_start().starts_with(TASK_NOTIFICATION_OPEN) {
            return Some(task_wake_line_of(s, obj));
        }
        if let Some(line) = command_line_of(s, obj) {
            return Some(line);
        }
        if s.trim().is_empty() || is_harness_notification(s) {
            return None;
        }
        return Some(ParsedLine::UserPrompt {
            text: strip_nostromo_note(s).to_string(),
            is_replay: line_is_echo(obj),
            timestamp: obj
                .get("timestamp")
                .and_then(|x| x.as_str())
                .map(str::to_string),
            host_sent: line_is_host_sent(obj),
            human: line_is_human(obj),
            compact_summary: obj.get("isCompactSummary").and_then(|x| x.as_bool()) == Some(true),
            injected: line_is_injected(obj),
            image_count: 0,
        });
    }

    // Array content → either tool_result blocks (append to current turn) or a
    // text-array human prompt.
    let arr = content.as_array()?;

    if is_only_tool_results(content) {
        let blocks: Vec<TurnBlock> = arr.iter().filter_map(parse_content_block).collect();
        return if blocks.is_empty() {
            None
        } else {
            Some(ParsedLine::Blocks {
                blocks,
                context_tokens: None,
                model: None,
                timestamp: line_timestamp(obj),
                parent_tool_use_id,
            })
        };
    }

    // Text-array → new human turn.
    let text = arr
        .iter()
        .filter_map(|b| {
            if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                b.get("text").and_then(|t| t.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();

    if text.starts_with(TASK_NOTIFICATION_OPEN) {
        return Some(task_wake_line_of(&text, obj));
    }
    if let Some(line) = command_line_of(&text, obj) {
        return Some(line);
    }
    if text.is_empty() || is_harness_notification(&text) {
        return None;
    }
    Some(ParsedLine::UserPrompt {
        text: strip_nostromo_note(&text).to_string(),
        is_replay: line_is_echo(obj),
        timestamp: obj
            .get("timestamp")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        host_sent: line_is_host_sent(obj),
        human: line_is_human(obj),
        compact_summary: obj.get("isCompactSummary").and_then(|x| x.as_bool()) == Some(true),
        injected: line_is_injected(obj),
        image_count: arr
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("image"))
            .count() as u32,
    })
}

/// The line `text` is when it is a slash command's harness line or a local
/// command's output (see [`local_command`]); `None` for any other text.
fn command_line_of(text: &str, obj: &serde_json::Map<String, Value>) -> Option<ParsedLine> {
    if let Some((stream, body)) = split_local_output(text) {
        let (output, truncated) = record_output(body);
        return Some(ParsedLine::LocalCommandOutput {
            command: None,
            args: None,
            output,
            stream: stream.to_owned(),
            truncated,
            timestamp: line_timestamp(obj),
            from_user_line: true,
        });
    }
    let (name, args) = parse_command_echo(text)?;
    Some(ParsedLine::CommandEcho {
        name,
        args,
        is_replay: obj.get("isReplay").and_then(|x| x.as_bool()) == Some(true),
        timestamp: line_timestamp(obj),
    })
}

/// A live assistant line the CLI wrote for a local command: it names the
/// command (`local_command_run`) or its raw output (`local_command_source`),
/// and its text is the output. Never blocks for the previous turn.
fn parse_local_command_assistant(obj: &serde_json::Map<String, Value>) -> Option<ParsedLine> {
    let run = obj.get("local_command_run").filter(|r| r.is_object());
    let source = obj.get("local_command_source").and_then(|x| x.as_str());
    if run.is_none() && source.is_none() {
        return None;
    }
    let text = source.map(str::to_owned).or_else(|| {
        let content = obj.get("message")?.get("content")?.as_array()?;
        Some(
            content
                .iter()
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    })?;
    let (stream, body) = split_local_output(&text).unwrap_or(("stdout", text.as_str()));
    let (output, truncated) = record_output(body);
    let run_field = |k: &str| {
        run.and_then(|r| r.get(k))
            .and_then(|x| x.as_str())
            .map(str::to_owned)
    };
    Some(ParsedLine::LocalCommandOutput {
        command: run_field("command").and_then(|c| clean_name(c.trim_start_matches('/'))),
        args: run_field("args").map(|a| clean_args(&a)),
        output,
        stream: stream.to_owned(),
        truncated,
        timestamp: line_timestamp(obj),
        from_user_line: false,
    })
}

/// Does a stored line carry a signal that the CLI (not a person) wrote it?
/// These always win over any other provenance field: `turnOrigin` describes the
/// TURN, and the CLI writes lines of its own (compaction summaries, slash-command
/// lines, artifact content) inside a turn the host started.
fn has_injected_signal(obj: &serde_json::Map<String, Value>) -> bool {
    // `task-notification` is not here: a scheduled trigger on plain content stays
    // a prompt (BA6a).
    const INJECTED_ORIGIN_KINDS: [&str; 2] = ["peer", "system"];
    const INJECTED_TURN_ORIGINS: [&str; 4] = ["peer", "scheduled", "system", "task_notification"];
    let flag = |k: &str| obj.get(k).and_then(|x| x.as_bool()) == Some(true);
    let str_of = |k: &str| obj.get(k).and_then(|x| x.as_str());
    let origin_kind = obj
        .get("origin")
        .filter(|o| o.is_object())
        .and_then(|o| o.get("kind"))
        .and_then(|k| k.as_str());
    flag("isMeta")
        || flag("isVisibleInTranscriptOnly")
        || flag("isCompactSummary")
        || obj.get("sourceToolUseID").is_some_and(|v| !v.is_null())
        || obj.get("turnCompanion").is_some_and(|v| !v.is_null())
        || origin_kind.is_some_and(|k| INJECTED_ORIGIN_KINDS.contains(&k))
        || str_of("promptSource") == Some("system")
        || str_of("turnOrigin").is_some_and(|o| INJECTED_TURN_ORIGINS.contains(&o))
}

/// A stored session records a prompt the host wrote on stdin with
/// `promptSource: "sdk"`. Not `turnOrigin`: that names the turn, and CLI-written
/// lines inside a host-started turn carry it too. Never true on a line with an
/// injected signal.
fn line_is_host_sent(obj: &serde_json::Map<String, Value>) -> bool {
    !has_injected_signal(obj) && obj.get("promptSource").and_then(|x| x.as_str()) == Some("sdk")
}

/// The line says a person typed it: `origin.kind: "human"` or `promptSource` of
/// `typed`/`queued`. Its text is the user's whatever its shape. Never true on a
/// line with an injected signal.
fn line_is_human(obj: &serde_json::Map<String, Value>) -> bool {
    !has_injected_signal(obj)
        && (obj
            .get("origin")
            .and_then(|o| o.get("kind"))
            .and_then(|k| k.as_str())
            == Some("human")
            || matches!(
                obj.get("promptSource").and_then(|x| x.as_str()),
                Some("typed" | "queued")
            ))
}

/// Does a stored line say the CLI injected it (not the user)? Provenance is
/// judged by explicit lists, so text a human typed in a terminal session
/// (`origin.kind: "human"`, `turnOrigin: "human"`, `promptSource: "typed"` or
/// `"queued"`) is never demoted to a marker.
///
/// * Injected signals win ([`has_injected_signal`]), even over `sdk` fields.
/// * Else a host-sent line (`promptSource: "sdk"`) is not injected.
/// * Else human signals: `origin.kind: "human"`, `turnOrigin` of `human`,
///   `user` or `sdk`, `promptSource` of `typed` or `queued`: not injected.
/// * Else provenance of a value on neither list (an `origin` of an unknown
///   kind, an unknown `turnOrigin` or `promptSource`) counts as injected, so it
///   fails toward a marker.
/// * A line with no provenance field at all is not injected; the reader still
///   gives a known text shape its marker.
fn line_is_injected(obj: &serde_json::Map<String, Value>) -> bool {
    const HUMAN_TURN_ORIGINS: [&str; 3] = ["human", "user", "sdk"];
    const HUMAN_PROMPT_SOURCES: [&str; 2] = ["typed", "queued"];

    if has_injected_signal(obj) {
        return true;
    }
    if line_is_host_sent(obj) {
        return false;
    }
    let str_of = |k: &str| {
        obj.get(k)
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
    };
    let origin = obj.get("origin").filter(|o| o.is_object());
    let origin_kind = origin.and_then(|o| o.get("kind")).and_then(|k| k.as_str());
    let turn_origin = str_of("turnOrigin");
    let prompt_source = str_of("promptSource");

    let human = origin_kind == Some("human")
        || turn_origin.is_some_and(|o| HUMAN_TURN_ORIGINS.contains(&o))
        || prompt_source.is_some_and(|p| HUMAN_PROMPT_SOURCES.contains(&p));
    if human {
        return false;
    }
    (origin.is_some() && origin_kind != Some("task-notification"))
        || turn_origin.is_some()
        || prompt_source.is_some()
}

/// `content` is a non-empty array made only of `tool_result` blocks.
fn is_only_tool_results(content: &Value) -> bool {
    content.as_array().is_some_and(|arr| {
        !arr.is_empty()
            && arr
                .iter()
                .all(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
    })
}

/// Wrapper tags Claude Code's own harness injects as plain "user" events for
/// out-of-band signals — ambient context (`<system-reminder>`) — arriving on the wire in the exact
/// same shape as real human input. These are not something a human typed;
/// rendering one as a chat bubble reads as garbled human input (see the
/// isSidechain drop above for the same problem with sub-agent prompts).
/// Checked as a prefix after trimming leading whitespace/newlines, since the
/// harness sometimes leads with blank lines before the tag.
///
/// Older CLIs wrote three user entries of their own for a model switch
/// (`set_model`): the `<local-command-caveat>` meta entry, the
/// `<command-name>/model</command-name>` entry and the
/// `<local-command-stdout>Set model to …` entry. Claude Code 2.1.318 writes NONE
/// for `set_model`, live or stored. The `<local-command-caveat>` is still
/// dropped here, with any other `<local-command-*>` kind. The command tags and
/// the stdout/stderr tags are read BEFORE this check
/// ([`command_line_of`]): a typed slash command's echo and a local command's
/// output are what the slash-command records are made of (see [`local_command`]).
/// Matched by tags alone, not wording: a CLI release that rewords a message
/// must not turn it into a prompt. (Should the tags change too,
/// `SessionTranscript::discard_orphan_prompt` is the net.)
///
/// `<task-notification>` is not here: it is the CLI waking the agent, and
/// opens a turn of its own ([`ParsedLine::TaskWake`]).
fn is_harness_notification(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("<system-reminder>")
        || trimmed.starts_with("<local-command-")
        || trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<command-message>")
        || trimmed.starts_with("<command-args>")
}

/// Opening tag of the one-line note the daemon may put in front of a user
/// message it writes, for the agent's eyes only (e.g. the outcome of the
/// agent's own model request).
pub const NOSTROMO_NOTE_OPEN: &str = "<nostromo-note>";
/// Closing tag, followed by a blank line before the user's own text.
pub const NOSTROMO_NOTE_CLOSE: &str = "</nostromo-note>\n\n";

/// The user's own text of a prompt: a leading
/// `<nostromo-note>…</nostromo-note>\n\n` is the daemon's, not the user's,
/// and is never displayed.
pub fn strip_nostromo_note(text: &str) -> &str {
    text.strip_prefix(NOSTROMO_NOTE_OPEN)
        .and_then(|rest| {
            rest.find(NOSTROMO_NOTE_CLOSE)
                .map(|end| &rest[end + NOSTROMO_NOTE_CLOSE.len()..])
        })
        .unwrap_or(text)
}

/// Every element the daemon writes into a followed terminal's delivery or a
/// follow notice starts with this.
pub const TERMINAL_ELEMENT_PREFIX: &str = "<nostromo-terminal-";
/// The element carrying one delivery of terminal output.
pub const TERMINAL_OUTPUT_TAG: &str = "nostromo-terminal-output";
/// The (empty) element of a follow notice.
pub const TERMINAL_FOLLOW_TAG: &str = "nostromo-terminal-follow";
/// A Mother job notice starts with this (`mother::notices::element`).
pub const MOTHER_ELEMENT_PREFIX: &str = "<nostromo-mother-job ";

/// What a Mother job notice carries: one item per leading
/// `<nostromo-mother-job …/>` line, read from its `id`, `state`, `title`,
/// `pr` and `since` attributes. `None` unless `text` starts with
/// [`MOTHER_ELEMENT_PREFIX`], or when an element cannot be read (no closing
/// `/>`, an attribute that is not `name="value"`, no `id`, `state` or
/// `title`): such a message shows as a plain turn.
///
/// Reading stops at the first line that is not an element (the `K more` line
/// and the advisory line, and anything after them, are ignored). Values are
/// unescaped (`&amp; &lt; &gt; &quot; &#39;`); other attributes are ignored.
pub fn parse_mother_origin(text: &str) -> Option<TurnOrigin> {
    if !text.starts_with(MOTHER_ELEMENT_PREFIX) {
        return None;
    }
    let mut items = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        let Some(rest) = line.strip_prefix(MOTHER_ELEMENT_PREFIX) else {
            break;
        };
        let head = rest.trim_end().strip_suffix("/>")?;
        let attrs = parse_mother_attributes(head)?;
        let attr = |key: &str| attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let pr_url = attr("pr").filter(|p| !p.is_empty());
        items.push(MotherNoticeItem {
            job_id: attr("id")?,
            title: attr("title")?,
            state: attr("state")?,
            since: attr("since")
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            pr_number: pr_url.as_deref().and_then(pr_number_of),
            pr_url,
            cost_cents: attr("cost_usd").as_deref().and_then(cost_cents_of),
            reason: attr("reason")
                .map(|r| {
                    r.chars()
                        .take(crate::mother::notices::element::REASON_MAX_CHARS)
                        .collect::<String>()
                })
                .filter(|r| !r.is_empty()),
        });
    }
    (!items.is_empty()).then_some(TurnOrigin::MotherJobNotice { items })
}

/// Whole cents of a `cost_usd` value: a plain non-negative decimal with at
/// most 6 integer digits and 2 fraction digits (`2.14`, `3`, `0.5`). Anything
/// else (a sign, an exponent, more digits) is `None`.
fn cost_cents_of(value: &str) -> Option<u64> {
    let (whole, frac) = value.split_once('.').unwrap_or((value, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty()
        || whole.len() > 6
        || frac.len() > 2
        || value.ends_with('.')
        || !digits(whole)
        || !digits(frac)
    {
        return None;
    }
    let dollars: u64 = whole.parse().ok()?;
    let cents: u64 = format!("{frac:0<2}").parse().ok()?;
    Some(dollars * 100 + cents)
}

/// `name="value"` pairs of a Mother element's head; `None` when anything in
/// it is not one.
fn parse_mother_attributes(mut s: &str) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            return Some(out);
        }
        let eq = s.find('=')?;
        let name = &s[..eq];
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        let value = s[eq + 1..].strip_prefix('"')?;
        let end = value.find('"')?;
        out.push((name.to_owned(), unescape_mother_attribute(&value[..end])));
        s = &value[end + 1..];
    }
}

/// Undo the five escapes a Mother element's values carry.
fn unescape_mother_attribute(v: &str) -> String {
    v.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// A background task's completion or a Monitor event starts its user event
/// with this (the CLI's own wake-up; see [`parse_task_wake`]).
pub const TASK_NOTIFICATION_OPEN: &str = "<task-notification>";
const TASK_NOTIFICATION_CLOSE: &str = "</task-notification>";
/// Items a wake turn's origin keeps; the rest are counted in `omitted`.
pub const MAX_WAKE_ITEMS: usize = 50;
const WAKE_DESCRIPTION_CHARS: usize = 200;
const WAKE_LINE_DESCRIPTION_CHARS: usize = 80;
const WAKE_ID_CHARS: usize = 128;

fn task_wake_line_of(text: &str, obj: &serde_json::Map<String, Value>) -> ParsedLine {
    let (items, omitted) = parse_task_wake(text);
    ParsedLine::TaskWake {
        items,
        omitted,
        timestamp: obj
            .get("timestamp")
            .and_then(|x| x.as_str())
            .map(str::to_string),
    }
}

/// What a `<task-notification>` user event carries: one item per element, at
/// most [`MAX_WAKE_ITEMS`], with the rest counted. Always at least one item:
/// a wake opens a turn, so its reply never lands on the previous one.
///
/// Only the metadata before an element's first `<event>`, `<result>`,
/// `<note>` or `<usage>` tag is read (`task-id`, `tool-use-id`, `status`,
/// `summary`); those bodies, the output file and the summary's tail are never
/// read. The summary's text is XML-unescaped, and its description (between
/// the prefix's quote and the last `"`) is sanitised and capped. Ids outside
/// `[A-Za-z0-9._:-]{1,128}` are dropped.
pub fn parse_task_wake(text: &str) -> (Vec<TaskWakeItem>, u32) {
    let mut items: Vec<TaskWakeItem> = Vec::new();
    let mut omitted = 0u32;
    let mut rest = text;
    while let Some(start) = rest.find(TASK_NOTIFICATION_OPEN) {
        let after = &rest[start + TASK_NOTIFICATION_OPEN.len()..];
        let (body, next) = match after.find(TASK_NOTIFICATION_CLOSE) {
            Some(end) => (&after[..end], &after[end + TASK_NOTIFICATION_CLOSE.len()..]),
            None => (after, ""),
        };
        if items.len() < MAX_WAKE_ITEMS {
            items.push(parse_wake_element(body));
        } else {
            omitted = omitted.saturating_add(1);
        }
        rest = next;
    }
    if items.is_empty() {
        items.push(TaskWakeItem {
            task_id: None,
            tool_use_id: None,
            kind: "other".to_owned(),
            outcome: "event".to_owned(),
            description: String::new(),
        });
    }
    (items, omitted)
}

fn parse_wake_element(body: &str) -> TaskWakeItem {
    let head_end = ["<event>", "<result>", "<note>", "<usage>"]
        .iter()
        .filter_map(|tag| body.find(tag))
        .min()
        .unwrap_or(body.len());
    let head = &body[..head_end];

    let task_id = tag_values(head, "task-id")
        .find(|v| !v.starts_with("__"))
        .and_then(wake_id);
    let tool_use_id = tag_values(head, "tool-use-id").next().and_then(wake_id);
    let status = tag_values(head, "status")
        .next()
        .map(|s| s.trim().to_owned());
    let from_status = || match status.as_deref() {
        Some("completed") => "completed",
        Some("failed") => "failed",
        Some("killed") | Some("stopped") => "stopped",
        _ => "event",
    };
    let summary = tag_values(head, "summary")
        .next()
        .map(decode_xml_entities)
        .unwrap_or_default();

    let described = |prefix: &str| -> String {
        let rest = summary.strip_prefix(prefix).unwrap_or(&summary);
        let inner = rest.rfind('"').map_or(rest, |end| &rest[..end]);
        let clean = crate::ipc::task_output::sanitize(inner.as_bytes());
        crate::data::work::untrusted::one_line(&clean, WAKE_DESCRIPTION_CHARS)
    };
    let (kind, outcome, description) = if summary.starts_with("Monitor event: \"") {
        ("monitor", "new_output", described("Monitor event: \""))
    } else if summary.starts_with("Monitor \"") {
        let outcome = if summary.contains("\" stream ended") {
            "ended"
        } else {
            from_status()
        };
        ("monitor", outcome, described("Monitor \""))
    } else if summary.starts_with("Background command \"") {
        ("shell", from_status(), described("Background command \""))
    } else if summary.starts_with("Agent \"") {
        ("agent", from_status(), described("Agent \""))
    } else if summary.starts_with("Background agent \"") {
        ("agent", from_status(), described("Background agent \""))
    } else {
        ("other", from_status(), String::new())
    };
    TaskWakeItem {
        task_id,
        tool_use_id,
        kind: kind.to_owned(),
        outcome: outcome.to_owned(),
        description,
    }
}

/// The text of each `<tag>…</tag>` in `s`, in order.
fn tag_values<'a>(s: &'a str, tag: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut rest = s;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let end = rest[start..].find(&close)?;
        let value = &rest[start..start + end];
        rest = &rest[start + end + close.len()..];
        Some(value)
    })
}

/// An id of 1-128 ASCII `[A-Za-z0-9._:-]` characters, or nothing.
fn wake_id(v: &str) -> Option<String> {
    let v = v.trim();
    let ok = !v.is_empty()
        && v.len() <= WAKE_ID_CHARS
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    ok.then(|| v.to_owned())
}

/// Undo `&lt; &gt; &amp; &quot; &apos; &#NN; &#xHH;` in one pass (an escaped
/// `&amp;lt;` stays `&lt;`). Anything else is left as written.
fn decode_xml_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        // Look for the `;` in a bounded window only: a scan to the end of the
        // string for every `&` is quadratic. The window is cut on a char
        // boundary so a multi-byte character never splits.
        let mut window_end = tail.len().min(11);
        while !tail.is_char_boundary(window_end) {
            window_end -= 1;
        }
        let decoded = tail[..window_end]
            .find(';')
            .and_then(|end| decode_entity(&tail[1..end]).map(|c| (c, end)));
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_entity(name: &str) -> Option<char> {
    match name {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let digits = name.strip_prefix('#')?;
            let code = match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => digits.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// The line a wake turn carries as its `user_input`: a fallback for clients
/// that do not know `task_wake`, never the notification itself.
/// `⟲ Monitor: new output "CI for PR #251"`, `⟲ Agent: finished "…"`,
/// `⟲ 3 background events`, `⟲ Background event`.
pub fn task_wake_line(items: &[TaskWakeItem], omitted: u32) -> String {
    let total = items.len() + omitted as usize;
    let [item] = items else {
        return format!("⟲ {total} background events");
    };
    if omitted > 0 {
        return format!("⟲ {total} background events");
    }
    let kind = match item.kind.as_str() {
        "shell" => "Shell",
        "monitor" => "Monitor",
        "agent" => "Agent",
        _ => "Background task",
    };
    let outcome = match (item.kind.as_str(), item.outcome.as_str()) {
        ("agent", "completed") => "finished",
        (_, "new_output") => "new output",
        (_, "completed") => "completed",
        (_, "failed") => "failed",
        (_, "stopped") => "stopped",
        (_, "ended") => "ended",
        _ => "event",
    };
    let description: String = item.description.replace('"', "'");
    let description = if description.chars().count() > WAKE_LINE_DESCRIPTION_CHARS {
        let mut cut: String = description
            .chars()
            .take(WAKE_LINE_DESCRIPTION_CHARS - 1)
            .collect();
        cut.push('…');
        cut
    } else {
        description
    };
    match (item.kind.as_str(), description.is_empty()) {
        ("other", true) => "⟲ Background event".to_owned(),
        (_, true) => format!("⟲ {kind}: {outcome}"),
        _ => format!("⟲ {kind}: {outcome} \"{description}\""),
    }
}

/// The PR number of a `…/pull/<n>` URL.
fn pr_number_of(url: &str) -> Option<u32> {
    let (_, tail) = url.rsplit_once("/pull/")?;
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// What a prompt the daemon wrote for a followed terminal carries: one item
/// per `<nostromo-terminal-output …>` element or `<nostromo-terminal-follow
/// …/>` notice, read from their attributes. `None` unless `text` (the prompt
/// after [`strip_nostromo_note`]) starts with [`TERMINAL_ELEMENT_PREFIX`], or
/// when no element can be read.
///
/// Tolerant: attribute values are double-quoted with `&quot;`, `&amp;`,
/// `&lt;` and `&gt;` unescaped; a missing or unreadable count is 0; an
/// unknown element is skipped; reading stops at the first element with no
/// closing `>`. A delivery's body cannot end the element early: the daemon
/// escapes [`TERMINAL_ELEMENT_PREFIX`] inside it.
pub fn parse_terminal_origin(text: &str) -> Option<TurnOrigin> {
    if !text.starts_with(TERMINAL_ELEMENT_PREFIX) {
        return None;
    }
    let mut items: Vec<DeliveryItem> = Vec::new();
    let mut has_output = false;
    let mut rest = text;
    while let Some(start) = rest.find(TERMINAL_ELEMENT_PREFIX) {
        let element = &rest[start + 1..];
        let Some(close) = element.find('>') else {
            break;
        };
        let head = &element[..close];
        let name_end = head
            .find(|c: char| c.is_whitespace() || c == '/')
            .unwrap_or(head.len());
        let attrs = parse_attributes(&head[name_end..]);
        let attr = |key: &str| attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let count = |key: &str| attr(key).and_then(|v| v.parse().ok()).unwrap_or(0);
        let after_open = &element[close + 1..];
        match &head[..name_end] {
            TERMINAL_OUTPUT_TAG => {
                has_output = true;
                items.push(DeliveryItem {
                    terminal_id: attr("terminal_id").unwrap_or_default(),
                    pane: attr("pane").unwrap_or_default(),
                    kind: attr("kind").unwrap_or_else(|| "lines".into()),
                    lines: count("lines"),
                    omitted: count("omitted"),
                    redactions: count("redactions"),
                    event: None,
                    reason: None,
                });
                let end_tag = format!("</{TERMINAL_OUTPUT_TAG}>");
                rest = after_open
                    .find(&end_tag)
                    .map_or("", |end| &after_open[end + end_tag.len()..]);
            }
            TERMINAL_FOLLOW_TAG => {
                items.push(DeliveryItem {
                    terminal_id: attr("terminal_id").unwrap_or_default(),
                    pane: attr("pane").unwrap_or_default(),
                    kind: "notice".into(),
                    lines: 0,
                    omitted: 0,
                    redactions: 0,
                    event: Some(attr("event").unwrap_or_default()),
                    reason: attr("reason"),
                });
                rest = after_open;
            }
            _ => rest = after_open,
        }
    }
    if items.is_empty() {
        return None;
    }
    Some(if has_output {
        TurnOrigin::TerminalDelivery { items }
    } else {
        TurnOrigin::TerminalFollowNotice {
            items: items
                .into_iter()
                .map(|i| NoticeItem {
                    terminal_id: i.terminal_id,
                    pane: i.pane,
                    event: i.event.unwrap_or_default(),
                    reason: i.reason,
                })
                .collect(),
        }
    })
}

/// `name="value"` pairs of an element's head, values unescaped. Stops at the
/// first thing that is not one.
fn parse_attributes(mut s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        let Some(eq) = s.find('=') else { break };
        let name = s[..eq].trim();
        let Some(value) = s[eq + 1..].trim_start().strip_prefix('"') else {
            break;
        };
        let Some(end) = value.find('"') else { break };
        if name.is_empty() || name.contains(char::is_whitespace) {
            break;
        }
        out.push((name.to_string(), unescape_attribute(&value[..end])));
        s = &value[end + 1..];
    }
    out
}

/// Undo [`escape_attribute`].
fn unescape_attribute(v: &str) -> String {
    v.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// An attribute value as the daemon writes it inside double quotes.
pub fn escape_attribute(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn parse_content_block(b: &Value) -> Option<TurnBlock> {
    match b.get("type")?.as_str()? {
        "text" => {
            let t = b.get("text")?.as_str()?.trim().to_string();
            if t.is_empty() {
                None
            } else {
                Some(TurnBlock::Text {
                    text: t,
                    parent_tool_use_id: None,
                })
            }
        }

        "tool_use" => {
            let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("Tool");
            let input = b
                .get("input")
                .cloned()
                .unwrap_or(Value::Object(Default::default()));

            // AskUserQuestion → a structured card instead of a generic tool row.
            if name == "AskUserQuestion" {
                if let Some(card) = parse_ask_question(&input, str_field(b, "id")) {
                    return Some(card);
                }
            }

            // A picture offer's path never enters a block: the summary is the
            // title, the full input has no `path`, and there is no target.
            let (input_summary, input_full, target) = if crate::visuals::is_show_picture_tool(name)
            {
                (
                    crate::visuals::call_summary(&input),
                    pretty_json(&crate::visuals::call_input_without_path(&input)),
                    None,
                )
            } else {
                (
                    summarize(name, &input),
                    pretty_json(&input),
                    target_of(name, &input),
                )
            };
            Some(TurnBlock::ToolCall {
                tool_name: name.to_string(),
                input_summary,
                input_full,
                tool_use_id: str_field(b, "id"),
                target,
                ts: None,
                parent_tool_use_id: None,
            })
        }

        "tool_result" => {
            let is_error = b.get("is_error").and_then(|x| x.as_bool()).unwrap_or(false);
            let text = extract_tool_result_text(b);
            // Suppress the "Answer questions?" error AskUserQuestion always
            // returns in non-interactive mode — the card handles the UX.
            if is_error && text.trim() == "Answer questions?" {
                return None;
            }
            // An empty successful result is kept (`content: ""`): it is the
            // only sign that a quiet call (`mkdir`, `git add`) finished.
            // Clients fold it into its call rather than render it.
            Some(TurnBlock::ToolResult {
                content: text,
                is_error,
                tool_use_id: str_field(b, "tool_use_id"),
                ts: None,
                parent_tool_use_id: None,
            })
        }

        // thinking and any other block type are dropped (parity with Swift).
        _ => None,
    }
}

fn str_field(b: &Value, key: &str) -> Option<String> {
    b.get(key)
        .and_then(|x| x.as_str())
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

/// The file a file tool works on: `input.file_path`, else `input.notebook_path`.
pub(crate) fn target_of(name: &str, input: &Value) -> Option<String> {
    if !matches!(
        name,
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit"
    ) {
        return None;
    }
    str_field(input, "file_path").or_else(|| str_field(input, "notebook_path"))
}

fn extract_tool_result_text(b: &Value) -> String {
    match b.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

// ── AskUserQuestion / CONFIRM: parsing ──────────────────────────────────────

/// Extract an `AskQuestion` block from an `AskUserQuestion` tool input.
fn parse_ask_question(input: &Value, tool_use_id: Option<String>) -> Option<TurnBlock> {
    let questions = input.get("questions")?.as_array()?;
    let first = questions.first()?;
    let question = first.get("question")?.as_str()?.to_string();
    if question.is_empty() {
        return None;
    }
    let header = first
        .get("header")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let multi_select = first
        .get("multiSelect")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let options = first
        .get("options")
        .and_then(|x| x.as_array())
        .map(|raw| {
            raw.iter()
                .filter_map(|opt| {
                    let label = opt.get("label").and_then(|x| x.as_str())?;
                    if label.is_empty() {
                        return None;
                    }
                    Some(AskOption {
                        label: label.to_string(),
                        description: opt
                            .get("description")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string(),
                        recommended: false,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(TurnBlock::AskQuestion {
        question,
        header,
        options,
        multi_select,
        tool_use_id,
    })
}

/// If a text block contains one or more `CONFIRM:{json}` lines (emitted by the
/// submit-review skill in place of the unsupported `AskUserQuestion` tool),
/// split it into: leading text • askQuestion card • trailing text.
fn expand_confirm(block: TurnBlock) -> Vec<TurnBlock> {
    let TurnBlock::Text { ref text, .. } = block else {
        return vec![block];
    };

    let mut result: Vec<TurnBlock> = Vec::new();
    let mut pending: Vec<&str> = Vec::new();
    let mut did_split = false;

    for line in text.split('\n') {
        // Tolerate agents wrapping the directive in markdown code formatting —
        // `CONFIRM:{…}` or ```CONFIRM:{…}``` — by stripping surrounding backticks
        // before matching; otherwise it renders as a raw code span, not a dialog.
        let trimmed = line.trim().trim_matches('`').trim();
        if let Some(json_str) = trimmed.strip_prefix("CONFIRM:") {
            let json_str = json_str.trim().trim_end_matches('`').trim();
            let pre = pending.join("\n").trim().to_string();
            if !pre.is_empty() {
                result.push(TurnBlock::Text {
                    text: pre,
                    parent_tool_use_id: None,
                });
            }
            pending.clear();

            if let Ok(json) = serde_json::from_str::<Value>(json_str) {
                if let Some(card) = parse_confirm_json(&json) {
                    result.push(card);
                    did_split = true;
                }
            }
            // Malformed JSON → the line is silently dropped.
        } else {
            pending.push(line);
        }
    }

    let tail = pending.join("\n").trim().to_string();
    if !tail.is_empty() {
        result.push(TurnBlock::Text {
            text: tail,
            parent_tool_use_id: None,
        });
    }

    if did_split {
        result
    } else {
        vec![block]
    }
}

/// Parse the compact JSON the submit-review skill emits on a `CONFIRM:` line.
/// Keys: `q` (question), `h` (header), `opts` (array of `{l, d, r}` — `r` is
/// an optional bool marking Perri's recommended option).
fn parse_confirm_json(json: &Value) -> Option<TurnBlock> {
    let question = json
        .get("q")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let header = json
        .get("h")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let options: Vec<AskOption> = json
        .get("opts")
        .and_then(|x| x.as_array())
        .map(|raw| {
            raw.iter()
                .filter_map(|opt| {
                    let label = opt.get("l").and_then(|x| x.as_str())?;
                    if label.is_empty() {
                        return None;
                    }
                    Some(AskOption {
                        label: label.to_string(),
                        description: opt
                            .get("d")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string(),
                        recommended: opt.get("r").and_then(|x| x.as_bool()).unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if question.is_empty() && options.is_empty() {
        return None;
    }
    Some(TurnBlock::AskQuestion {
        question,
        header,
        options,
        multi_select: false,
        tool_use_id: None,
    })
}

// ── input summarisation ───────────────────────────────────────────────────────

fn summarize(name: &str, input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(|x| x.as_str()).unwrap_or("");
    match name {
        "Read" | "Write" | "Edit" | "MultiEdit" => short_name(s("file_path")),
        "Bash" => s("command").chars().take(80).collect(),
        "Grep" => format!("pattern: {}", s("pattern")),
        "Glob" => s("pattern").to_string(),
        "WebFetch" => s("url").to_string(),
        "Agent" => {
            let d = s("description");
            if d.is_empty() {
                "subagent".to_string()
            } else {
                d.chars().take(60).collect()
            }
        }
        "TodoWrite" => "update todos".to_string(),
        _ => input
            .as_object()
            .and_then(|m| m.values().find_map(|v| v.as_str()))
            .map(|v| v.chars().take(80).collect())
            .unwrap_or_default(),
    }
}

fn short_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

pub(crate) fn pretty_json(v: &Value) -> String {
    // serde_json has no `preserve_order` feature enabled in this crate, so its
    // Map is a BTreeMap and keys serialise sorted — matching the Swift
    // `sortedKeys` behaviour.
    serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".to_string())
}

// ── transcript accumulator ────────────────────────────────────────────────────

/// Owns the canonical turn list for one session and turns parsed lines into
/// broadcastable [`TurnDelta`]s. The daemon holds one per live session.
#[derive(Debug, Default)]
pub struct SessionTranscript {
    session_id: Option<String>,
    turns: Vec<Turn>,
    next_seq: u64,
    /// Most recent context-window token count from an assistant message's usage field.
    last_context_tokens: Option<u64>,
    /// Running total of retained payload bytes — see the module-level
    /// `## Retention` docs. Kept incrementally in sync with `turns` at every
    /// mutation site; never recomputed from scratch on the hot path.
    retained_bytes: usize,
    /// The very first user prompt this transcript ever ingested. Set once and
    /// never cleared by trimming, so the session summary (derived from it)
    /// doesn't change or disappear once old turns fall out of `turns`.
    first_user_input: Option<String>,
    /// The operator asked to interrupt the in-flight turn; the next `result`
    /// is rendered as "Interrupted" and clears this.
    interrupt_pending: bool,
    /// How many user prompts this transcript has ingested in all, trimming
    /// notwithstanding: the absolute prompt number of the newest turn. Notes
    /// are positioned by it (`LedgerNote::after_prompt`).
    prompt_count: u64,
    /// Notes made before the first turn existed. They lead the blocks of the
    /// next turn to start.
    orphan_notes: Vec<TurnBlock>,
    /// The lines being ingested are arriving now, from the running CLI, as
    /// opposed to a replay of a stored session. Only a live transcript may
    /// stamp a call or result that has no timestamp of its own with the
    /// daemon's receive time; a replay never invents times.
    live: bool,
    /// Which tool each retained call belongs to, and where a background
    /// `Bash` writes its output: what the task registry needs to tell a
    /// `Monitor` from a `Bash` and to find an output file.
    tool_index: ToolIndex,
    /// The newest wake merge not yet taken: the turn id and its full new
    /// origin (see [`Self::take_origin_update`]).
    origin_update: Option<(String, TurnOrigin)>,
    /// The id of an open, unanswered peer turn that the live peer-shaped line
    /// just ingested followed: the reader may fold that line back into it
    /// ([`Self::merge_into_previous_peer`]).
    peer_merge_candidate: Option<String>,
    /// A stored replay's `<command-name>` harness line, waiting to see what
    /// follows: local output claims it (a record), anything else makes it the
    /// user's own `/<name> <args>` turn first. Never set on a live transcript.
    pending_command: Option<PendingCommand>,
    /// A manual compaction (or a failed one) the CLI reported, waiting for the
    /// `/compact` record that shows it. Any other turn starting clears it.
    pending_compact: Option<CompactInfo>,
    /// The newest `result` line and the turn it ended (see [`Self::latest_result`]).
    last_result: Option<(String, ResultSummary)>,
}

/// A harness line of a typed slash command, held by [`SessionTranscript`].
#[derive(Debug, Clone)]
struct PendingCommand {
    name: String,
    args: String,
    timestamp: Option<String>,
}

impl SessionTranscript {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark the transcript live (see the `live` field). Set it once any
    /// scrollback has been loaded and the CLI's own output is what's ingested.
    pub fn set_live(&mut self, live: bool) {
        self.live = live;
    }

    pub fn is_live(&self) -> bool {
        self.live
    }

    /// Record that the operator pressed Stop, so the `result` that ends the
    /// interrupted turn is flagged [`ResultSummary::interrupted`] — exactly
    /// once. The CLI reports an interrupt as `error_during_execution`
    /// (`is_error: true`); without this the transcript would show a red failure
    /// for something the operator did on purpose.
    pub fn mark_interrupt_requested(&mut self) {
        self.interrupt_pending = true;
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The result that ended the latest turn; `None` while that turn runs, or when
    /// it ended without one.
    pub fn latest_result(&self) -> Option<&ResultSummary> {
        let (turn_id, summary) = self.last_result.as_ref()?;
        (self.turns.last()?.id == *turn_id).then_some(summary)
    }

    pub fn snapshot(&self) -> Vec<Turn> {
        self.turns.clone()
    }

    /// Has the result of the call `tool_use_id` been ingested (newest turn first)?
    pub fn has_tool_result(&self, tool_use_id: &str) -> bool {
        self.turns.iter().rev().flat_map(|t| t.blocks.iter().rev()).any(|b| {
            matches!(b, TurnBlock::ToolResult { tool_use_id: Some(id), .. } if id == tool_use_id)
        })
    }

    /// Current retained payload byte total — see the module-level
    /// `## Retention` docs. Always ≤ [`RETAINED_BYTES`], except for the one
    /// documented escape hatch: a single turn with no blocks left to shed.
    pub fn byte_len(&self) -> usize {
        self.retained_bytes
    }

    /// Number of turns currently retained. Always ≤ [`RETAINED_TURNS`].
    pub fn turn_count(&self) -> usize {
        self.turns.len()
    }

    /// The very first user prompt this transcript ever ingested, surviving
    /// trimming (see the `first_user_input` field doc).
    pub fn first_user_input(&self) -> Option<&str> {
        self.first_user_input.as_deref()
    }

    /// The last `max_turns` turns, newest last — same order as `snapshot()`.
    /// Returns everything if `max_turns` exceeds the retained count, and an
    /// empty vec for `max_turns == 0`. Clones only the requested tail, unlike
    /// `snapshot()` + a manual `split_off`.
    pub fn recent_turns(&self, max_turns: usize) -> Vec<Turn> {
        let len = self.turns.len();
        self.turns[len.saturating_sub(max_turns)..].to_vec()
    }

    /// `true` while the most recent turn is still open.
    pub fn is_mid_turn(&self) -> bool {
        self.turns.last().map(|t| !t.is_complete).unwrap_or(false)
    }

    fn alloc_id(&mut self) -> String {
        let id = format!("t{}", self.next_seq);
        self.next_seq += 1;
        id
    }

    /// The name of the tool call `tool_use_id` belongs to, while that call is
    /// retained (top-level and subagent calls alike).
    pub fn tool_name_of(&self, tool_use_id: &str) -> Option<&str> {
        self.tool_index.names.get(tool_use_id).map(String::as_str)
    }

    /// Where the background `Bash` call `tool_use_id` writes its output,
    /// as its tool result said. A path the CLI reported, not yet validated.
    pub fn background_output_path(&self, tool_use_id: &str) -> Option<&str> {
        self.tool_index
            .output_paths
            .get(tool_use_id)
            .map(String::as_str)
    }

    /// Total user prompts ingested (see the `prompt_count` field).
    pub fn prompt_count(&self) -> u64 {
        self.prompt_count
    }

    /// Add a note after the latest turn (or, with no turn yet, ahead of the
    /// next one) and return the delta announcing it.
    pub fn add_note(&mut self, block: TurnBlock) -> TurnDelta {
        let delta = match self.turns.last_mut() {
            Some(turn) => {
                self.retained_bytes += block_bytes(&block);
                turn.blocks.push(block.clone());
                TurnDelta::Note {
                    turn_id: Some(turn.id.clone()),
                    block,
                }
            }
            None => {
                self.orphan_notes.push(block.clone());
                TurnDelta::Note {
                    turn_id: None,
                    block,
                }
            }
        };
        self.enforce_limits();
        delta
    }

    /// Put ledger notes back in place after a rebuild from the session JSONL:
    /// each after the last turn of prompt `after_prompt`'s group (the counted
    /// turn and the wake turns that follow it, before the next counted turn:
    /// where a live `add_note` put it). Wake turns are not prompts and do not
    /// count. Notes older than the retained turns are dropped; notes past the
    /// newest group follow the newest turn.
    pub fn merge_ledger_notes(&mut self, notes: &[LedgerNote]) {
        let is_counted = |t: &Turn| {
            !matches!(t.origin, Some(TurnOrigin::TaskWake { .. }))
                && !t.origin.as_ref().is_some_and(TurnOrigin::is_cli_injected)
                && !t.origin.as_ref().is_some_and(TurnOrigin::is_local_command)
        };
        let counted_retained = self.turns.iter().filter(|t| is_counted(t)).count() as u64;
        let first_retained = self.prompt_count.saturating_sub(counted_retained) + 1;
        // Index of the last turn of each retained prompt's group.
        let mut group_last: Vec<usize> = Vec::new();
        // Index of each retained prompt's own (counted) turn.
        let mut counted_index: Vec<usize> = Vec::new();
        for (index, turn) in self.turns.iter().enumerate() {
            if is_counted(turn) {
                group_last.push(index);
                counted_index.push(index);
            } else if let Some(last) = group_last.last_mut() {
                *last = index;
            }
        }
        let mut leading = 0usize;
        for note in notes {
            // Not a block: it labels the turn of the prompt after `after_prompt`.
            if note.kind == NoteKind::SentFromDevice {
                let prompt = note.after_prompt + 1;
                if prompt < first_retained {
                    continue;
                }
                let start = (prompt - first_retained) as usize;
                if start >= counted_index.len() {
                    continue;
                }
                // A device's message is never an event: when the count has
                // drifted onto a notice, the label goes to the next counted
                // turn that is not one, and to none that already has a label.
                let target = counted_index[start..].iter().copied().find(|&i| {
                    !self.turns[i]
                        .origin
                        .as_ref()
                        .is_some_and(TurnOrigin::is_notice_origin)
                });
                if let (Some(index), Some(kind)) = (target, note.device_kind) {
                    let turn = &mut self.turns[index];
                    if turn.sent_from.is_none() {
                        turn.sent_from = Some(SentFrom {
                            device_name: note.text.clone(),
                            device_kind: kind,
                        });
                    }
                }
                continue;
            }
            // A visual note is derived from the picture tool's result, never
            // read back from the ledger; a kind this build does not know has
            // no meaning to draw.
            if matches!(note.kind, NoteKind::Visual | NoteKind::Unknown) {
                continue;
            }
            let block = TurnBlock::Note {
                note_kind: note.kind,
                text: note.text.clone(),
                ts: note.ts,
                visual: None,
            };
            if note.after_prompt == 0 {
                match self.turns.first_mut() {
                    Some(first) if first_retained == 1 => {
                        self.retained_bytes += block_bytes(&block);
                        first.blocks.insert(leading, block);
                        leading += 1;
                    }
                    Some(_) => {}
                    None => self.orphan_notes.push(block),
                }
                continue;
            }
            if note.after_prompt < first_retained {
                continue;
            }
            let group = (note.after_prompt - first_retained) as usize;
            let index = group_last
                .get(group)
                .or(group_last.last())
                .copied()
                .unwrap_or(0)
                .min(self.turns.len().saturating_sub(1));
            match self.turns.get_mut(index) {
                Some(turn) => {
                    self.retained_bytes += block_bytes(&block);
                    turn.blocks.push(block);
                }
                None => self.orphan_notes.push(block),
            }
        }
        self.enforce_limits();
    }

    /// Ingest one stream-json line, mutate the transcript, and return the
    /// deltas to broadcast (may be empty).
    pub fn ingest_line(&mut self, line: &str) -> Vec<TurnDelta> {
        match parse_line(line) {
            Some(parsed) => self.ingest_parsed(parsed),
            None => vec![],
        }
    }

    /// [`Self::ingest_line`] for an already-parsed line. Model reports and
    /// control responses only contribute their session id here.
    pub fn ingest_parsed(&mut self, parsed: ParsedLine) -> Vec<TurnDelta> {
        // A stored harness line waits for the line after it: anything that is
        // not local output (or bookkeeping) makes it the user's own turn.
        let mut lead = match &parsed {
            ParsedLine::UserPrompt { .. }
            | ParsedLine::TaskWake { .. }
            | ParsedLine::Blocks { .. }
            | ParsedLine::Result(_)
            | ParsedLine::CommandEcho { .. }
            | ParsedLine::LocalCommandOutput {
                command: Some(_), ..
            } => self.open_pending_command(),
            _ => vec![],
        };
        let deltas = self.ingest_parsed_line(parsed);
        lead.extend(deltas);
        lead
    }

    fn ingest_parsed_line(&mut self, parsed: ParsedLine) -> Vec<TurnDelta> {
        match parsed {
            ParsedLine::LocalCommandOutput {
                command,
                args,
                output,
                stream,
                truncated,
                timestamp,
                ..
            } => {
                let pending = self.pending_command.take();
                // Older CLIs wrote the stored `/model` triple for the daemon's
                // own model switch: no turn, no record (an operator never typed
                // it, and the ledger's "Model changed" note covers it).
                if !self.live
                    && pending.as_ref().is_some_and(|p| p.name == "model")
                    && output.starts_with("Set model to")
                {
                    return vec![];
                }
                let (command, args) = match (command, pending) {
                    (Some(command), _) => (command, args.unwrap_or_default()),
                    (None, Some(p)) => (p.name, p.args),
                    // A replay's output with no command line before it: nothing
                    // to name. (A live one is named by the written message.)
                    (None, None) if !self.live => return vec![],
                    (None, None) => (String::new(), String::new()),
                };
                self.ingest_local_command(
                    TurnOrigin::LocalCommand {
                        command,
                        args,
                        output,
                        stream,
                        truncated,
                        compact: None,
                    },
                    timestamp,
                )
            }

            ParsedLine::Compaction {
                trigger,
                pre_tokens,
                post_tokens,
                succeeded,
                error,
            } => {
                match succeeded {
                    // The boundary: the context is now `post_tokens`, whoever
                    // asked. Only a manual one gets a record.
                    None => {
                        if post_tokens.is_some() {
                            self.last_context_tokens = post_tokens;
                        }
                        if trigger.as_deref() == Some("manual") {
                            self.pending_compact = Some(CompactInfo {
                                pre_tokens,
                                post_tokens,
                                failed: false,
                                error: None,
                            });
                        }
                    }
                    Some(false) => {
                        self.pending_compact = Some(CompactInfo {
                            failed: true,
                            error,
                            ..CompactInfo::default()
                        });
                    }
                    Some(true) => {}
                }
                vec![]
            }

            ParsedLine::CommandEcho {
                name,
                args,
                is_replay,
                timestamp,
            } => {
                if !self.live {
                    self.pending_command = Some(PendingCommand {
                        name,
                        args,
                        timestamp,
                    });
                    return vec![];
                }
                // Live: only the echo of a write (`isReplay`) is a turn: the
                // user's own, a prompt-type command.
                if !is_replay {
                    return vec![];
                }
                self.ingest_command_turn(&name, &args, timestamp, true)
            }

            ParsedLine::SessionId(sid)
            | ParsedLine::Model {
                session_id: Some(sid),
                ..
            } => {
                if self.session_id.is_none() {
                    self.session_id = Some(sid);
                }
                vec![]
            }

            ParsedLine::Model {
                session_id: None, ..
            }
            | ParsedLine::ModelFallback { .. }
            | ParsedLine::ControlResponse { .. }
            | ParsedLine::ControlRequest { .. }
            | ParsedLine::UnreadableControlRequest { .. }
            | ParsedLine::ControlCancel { .. } => vec![],

            // Background tasks are the registry's business: a task event
            // never opens a turn or adds a block, so a transcript recorded
            // with or without them is the same.
            ParsedLine::Task(TaskEvent { session_id, .. }) => {
                if let (None, Some(sid)) = (&self.session_id, session_id) {
                    self.session_id = Some(sid);
                }
                vec![]
            }

            ParsedLine::UserPrompt {
                text,
                timestamp,
                host_sent,
                human,
                compact_summary,
                injected,
                is_replay,
                image_count,
            } => {
                // The live stream carries no provenance fields: a live line's
                // provenance is the daemon's `written` queue, judged by the
                // session reader. Stored fields apply to a replay only.
                //
                // A live `isReplay` line is the echo of a write: the user's or
                // the daemon's turn, whatever its shape (the reader never
                // takes it for the CLI's own). It is judged so here, as the
                // turn is made, not taken back by the reader afterwards: a
                // snapshot taken in between would show a typed message as an
                // injected marker.
                let live_echo = self.live && is_replay;
                let (host_sent, human, injected) = (
                    (host_sent && !self.live) || live_echo,
                    human && !self.live,
                    injected && !self.live,
                );
                let mut deltas: Vec<TurnDelta> = self.discard_orphan_prompt().into_iter().collect();
                let origin = parse_terminal_origin(&text)
                    .or_else(|| parse_mother_origin(&text))
                    // A PR notice, by shape: the session reader keeps it only
                    // on a turn the notice engine wrote.
                    .or_else(|| parse_pr_notice_origin(&text))
                    .or_else(|| parse_review_request_origin(&text))
                    .or_else(|| parse_subscription_origin(&text))
                    .or_else(|| {
                        // A line the host sent is the user's or the daemon's,
                        // whatever its shape; only a summary says so itself.
                        (!(host_sent || human) || compact_summary)
                            .then(|| parse_injected_origin(&text, compact_summary))
                            .flatten()
                    })
                    // Stored as CLI-injected, of no known shape: a marker,
                    // never a bubble or the title.
                    .or_else(|| injected.then(|| other_injected_origin(&text)));
                // Before the flush below: a peer message may merge into the
                // open peer turn.
                if let Some(origin) = origin.as_ref().filter(|o| o.is_cli_injected()) {
                    return self.ingest_injected(origin.clone(), timestamp, deltas);
                }
                self.pending_compact = None;
                // Flush any still-open turn (defensive; stored JSONL has no
                // `result` lines and delimits turns by the next user prompt).
                if let Some(last) = self.turns.last_mut() {
                    last.is_complete = true;
                }
                // A Mother job notice is never the session's title.
                let notice = matches!(origin, Some(TurnOrigin::MotherJobNotice { .. }));
                if self.first_user_input.is_none() && !notice {
                    self.first_user_input = Some(text.clone());
                }
                self.prompt_count += 1;
                let id = self.alloc_id();
                let turn = Turn {
                    id,
                    user_input: text,
                    timestamp,
                    blocks: std::mem::take(&mut self.orphan_notes),
                    is_complete: false,
                    origin,
                    user_parts: Vec::new(),
                    sent_from: None,
                    image_count,
                };
                self.retained_bytes += turn_bytes(&turn);
                self.turns.push(turn.clone());
                deltas.push(TurnDelta::TurnStarted { turn });
                self.enforce_limits();
                deltas
            }

            ParsedLine::TaskWake {
                items,
                omitted,
                timestamp,
            } => self.ingest_task_wake(items, omitted, timestamp),

            ParsedLine::Blocks {
                blocks,
                context_tokens,
                timestamp,
                parent_tool_use_id,
                ..
            } => {
                if let Some(ct) = context_tokens {
                    self.last_context_tokens = Some(ct);
                }
                let ts = timestamp
                    .as_deref()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.with_timezone(&chrono::Utc))
                    .or_else(|| self.live.then(chrono::Utc::now));
                let mut deltas = Vec::with_capacity(blocks.len());
                if let Some(turn) = self.turns.last_mut() {
                    let turn_id = turn.id.clone();
                    for mut b in blocks {
                        stamp_block(&mut b, ts, parent_tool_use_id.as_deref());
                        self.tool_index.note_block(&b);
                        let offer = self.tool_index.visual_note_for(&b);
                        for block in std::iter::once(b).chain(offer) {
                            self.retained_bytes += block_bytes(&block);
                            turn.blocks.push(block.clone());
                            deltas.push(TurnDelta::BlockAppended {
                                turn_id: turn_id.clone(),
                                block,
                            });
                        }
                    }
                }
                self.enforce_limits();
                deltas
            }

            ParsedLine::Result(summary) => {
                let summary = ResultSummary {
                    interrupted: std::mem::take(&mut self.interrupt_pending),
                    ..summary
                };
                let deltas = if let Some(turn) = self.turns.last_mut() {
                    let turn_id = turn.id.clone();
                    let block = TurnBlock::ResultSummary {
                        duration_ms: summary.duration_ms,
                        cost_usd: summary.cost_usd,
                        is_error: summary.is_error,
                        interrupted: summary.interrupted,
                    };
                    self.retained_bytes += block_bytes(&block);
                    turn.blocks.push(block);
                    turn.is_complete = true;
                    self.last_result = Some((turn_id.clone(), summary.clone()));
                    let context_tokens = self.last_context_tokens;
                    vec![TurnDelta::TurnCompleted {
                        turn_id,
                        summary,
                        context_tokens,
                    }]
                } else {
                    vec![]
                };
                self.enforce_limits();
                deltas
            }
        }
    }

    /// A stored harness line that nothing claimed is the user's own typed
    /// command (a prompt-type one): open its `/<name> <args>` turn.
    fn open_pending_command(&mut self) -> Vec<TurnDelta> {
        match self.pending_command.take() {
            Some(p) => self.ingest_command_turn(&p.name, &p.args, p.timestamp, false),
            None => vec![],
        }
    }

    /// The user's own turn for a typed slash command the CLI echoed as a harness
    /// line: an ordinary prompt of `/<name> <args>`.
    fn ingest_command_turn(
        &mut self,
        name: &str,
        args: &str,
        timestamp: Option<String>,
        is_replay: bool,
    ) -> Vec<TurnDelta> {
        self.ingest_parsed_line(ParsedLine::UserPrompt {
            text: local_command::command_line(name, args),
            is_replay,
            timestamp,
            host_sent: false,
            human: false,
            compact_summary: false,
            injected: false,
            image_count: 0,
        })
    }

    /// What a local slash command printed: a record turn of its own. Not a
    /// prompt: not counted in `prompt_count`, never the session's title, and
    /// the answer is never appended to the previous turn.
    fn ingest_local_command(
        &mut self,
        mut origin: TurnOrigin,
        timestamp: Option<String>,
    ) -> Vec<TurnDelta> {
        let pending = self.pending_compact.take();
        if let TurnOrigin::LocalCommand {
            command, compact, ..
        } = &mut origin
        {
            // A live form-B line names no command until the daemon adopts the
            // message it wrote ([`Self::adopt_written_command`]): keep the
            // detail for it, which drops it again unless that was `/compact`.
            if command == "compact" || command.is_empty() {
                *compact = pending;
            }
        }
        let mut deltas: Vec<TurnDelta> = self.discard_orphan_prompt().into_iter().collect();
        if let Some(last) = self.turns.last_mut() {
            last.is_complete = true;
        }
        let user_input = match &origin {
            TurnOrigin::LocalCommand { command, args, .. } => {
                local_command::command_line(command, args)
            }
            _ => String::new(),
        };
        let id = self.alloc_id();
        let turn = Turn {
            id,
            user_input,
            timestamp,
            blocks: std::mem::take(&mut self.orphan_notes),
            is_complete: false,
            origin: Some(origin),
            user_parts: Vec::new(),
            sent_from: None,
            image_count: 0,
        };
        self.retained_bytes += turn_bytes(&turn);
        self.turns.push(turn.clone());
        deltas.push(TurnDelta::TurnStarted { turn });
        self.enforce_limits();
        deltas
    }

    /// Turn `turn_id`, a record or a command echo's turn, answers the message
    /// the daemon wrote (`written`, a typed `/…` line): it takes that text as
    /// its `user_input` (so a client's optimistic echo adopts it by text), a
    /// record fills a command or arguments it lacks from it, and a user turn's
    /// title follows. Returns the turn as it now is, or `None` if it is gone.
    pub fn adopt_written_command(&mut self, turn_id: &str, written: &str) -> Option<Turn> {
        let (name, args) = local_command::split_typed_command(written)?;
        let idx = self.turns.iter().position(|t| t.id == turn_id)?;
        let turn = &mut self.turns[idx];
        let old_input = std::mem::replace(&mut turn.user_input, written.trim().to_owned());
        self.retained_bytes = self
            .retained_bytes
            .saturating_sub(old_input.len())
            .saturating_add(turn.user_input.len());
        if let Some(TurnOrigin::LocalCommand {
            command,
            args: a,
            compact,
            ..
        }) = turn.origin.as_mut()
        {
            if command.is_empty() {
                *command = name;
            }
            if command != "compact" {
                *compact = None;
            }
            if a.is_empty() {
                *a = args;
            }
        } else if turn.origin.is_none()
            && self.first_user_input.as_deref() == Some(old_input.as_str())
        {
            self.first_user_input = Some(turn.user_input.clone());
        }
        Some(turn.clone())
    }

    /// Turn `turn_id` answers a message an Act device sent (from the daemon's
    /// own queue record). Returns the turn as it now is, or `None` if it is
    /// gone or an event turn (see [`TurnOrigin::is_notice_origin`]).
    pub fn set_sent_from(&mut self, turn_id: &str, from: SentFrom) -> Option<Turn> {
        let idx = self.turns.iter().position(|t| t.id == turn_id)?;
        let turn = &mut self.turns[idx];
        // An event is no person's message: never labelled, whatever bound it.
        if turn
            .origin
            .as_ref()
            .is_some_and(TurnOrigin::is_notice_origin)
        {
            return None;
        }
        let before = turn_bytes(turn);
        turn.sent_from = Some(from);
        self.retained_bytes = self
            .retained_bytes
            .saturating_sub(before)
            .saturating_add(turn_bytes(turn));
        Some(turn.clone())
    }

    /// Turn `turn_id` answers a merged frame the daemon wrote: its
    /// `user_input` becomes the messages `parts` joined by a blank line (no
    /// framing), `user_parts` the parts themselves, and the session's title
    /// follows. Returns the turn as it now is, or `None` if it is gone.
    pub fn adopt_batch(&mut self, turn_id: &str, parts: Vec<String>) -> Option<Turn> {
        if parts.len() < 2 {
            return None;
        }
        let idx = self.turns.iter().position(|t| t.id == turn_id)?;
        let turn = &mut self.turns[idx];
        let before = turn_bytes(turn);
        let old_input = std::mem::replace(&mut turn.user_input, parts.join("\n\n"));
        turn.user_parts = parts;
        self.retained_bytes = self
            .retained_bytes
            .saturating_sub(before)
            .saturating_add(turn_bytes(turn));
        if turn.origin.is_none() && self.first_user_input.as_deref() == Some(old_input.as_str()) {
            self.first_user_input = Some(turn.user_input.clone());
        }
        Some(turn.clone())
    }

    /// After a rebuild from the CLI's JSONL: split each turn whose prompt is a
    /// merged frame (it parses strictly) AND whose boundary and count the
    /// batch ledger recorded. Any other turn, a lone typed message that
    /// imitates an envelope included, shows verbatim.
    ///
    /// Each ledger record answers at most one turn, in order: a real envelope
    /// pasted again later as a lone message finds its record used up.
    pub fn apply_batch_ledger(&mut self, records: &[BatchRecord]) {
        let mut used = vec![false; records.len()];
        for idx in 0..self.turns.len() {
            let turn = &self.turns[idx];
            if turn.origin.is_some() || !turn.user_parts.is_empty() {
                continue;
            }
            let Some(parsed) = merge::parse(&turn.user_input) else {
                continue;
            };
            let recorded = records.iter().enumerate().position(|(i, r)| {
                !used[i] && r.boundary == parsed.boundary && r.count as usize == parsed.parts.len()
            });
            if let Some(i) = recorded {
                used[i] = true;
                let id = turn.id.clone();
                self.adopt_batch(&id, parsed.parts);
            }
        }
    }

    /// A `<task-notification>` event. Two in a row with no reply between
    /// them merge into the open wake turn (its `user_input` and timestamp stay
    /// the first's, no delta, an origin update instead); otherwise it opens a
    /// turn of its own. A wake is not a prompt: it is not counted in
    /// `prompt_count` and is never the session's title.
    fn ingest_task_wake(
        &mut self,
        items: Vec<TaskWakeItem>,
        omitted: u32,
        timestamp: Option<String>,
    ) -> Vec<TurnDelta> {
        self.pending_compact = None;
        if let Some(turn) = self.turns.last_mut() {
            let bare = turn
                .blocks
                .iter()
                .all(|b| matches!(b, TurnBlock::Note { .. }));
            if let (
                false,
                true,
                Some(TurnOrigin::TaskWake {
                    items: have,
                    omitted: more,
                }),
            ) = (turn.is_complete, bare, turn.origin.as_mut())
            {
                *more = more.saturating_add(omitted);
                for item in items {
                    if have.len() < MAX_WAKE_ITEMS {
                        have.push(item);
                    } else {
                        *more = more.saturating_add(1);
                    }
                }
                if let Some(origin) = turn.origin.clone() {
                    self.origin_update = Some((turn.id.clone(), origin));
                }
                return vec![];
            }
        }
        let mut deltas: Vec<TurnDelta> = self.discard_orphan_prompt().into_iter().collect();
        if let Some(last) = self.turns.last_mut() {
            last.is_complete = true;
        }
        let id = self.alloc_id();
        let turn = Turn {
            id,
            user_input: task_wake_line(&items, omitted),
            timestamp,
            blocks: std::mem::take(&mut self.orphan_notes),
            is_complete: false,
            origin: Some(TurnOrigin::TaskWake { items, omitted }),
            user_parts: Vec::new(),
            sent_from: None,
            image_count: 0,
        };
        self.retained_bytes += turn_bytes(&turn);
        self.turns.push(turn.clone());
        deltas.push(TurnDelta::TurnStarted { turn });
        self.enforce_limits();
        deltas
    }

    /// A message the CLI injected (peer message, skill, summary). Two peer
    /// messages in a row with no reply between them merge into the open peer
    /// turn (an origin update, no delta); otherwise it opens a turn of its own.
    /// Not a prompt: not counted in `prompt_count`, never the session's title.
    fn ingest_injected(
        &mut self,
        origin: TurnOrigin,
        timestamp: Option<String>,
        mut deltas: Vec<TurnDelta>,
    ) -> Vec<TurnDelta> {
        // Only a replay merges here. A live line may be the user's own text
        // (peer-shaped): the session reader merges it once the daemon's
        // `written` queue says the CLI began it (`merge_into_previous_peer`).
        if let (
            false,
            TurnOrigin::PeerMessage {
                items: new_items, ..
            },
            Some(turn),
        ) = (self.live, &origin, self.turns.last_mut())
        {
            let bare = turn
                .blocks
                .iter()
                .all(|b| matches!(b, TurnBlock::Note { .. }));
            if let (false, true, Some(TurnOrigin::PeerMessage { items, omitted })) =
                (turn.is_complete, bare, turn.origin.as_mut())
            {
                for item in new_items {
                    if items.len() < MAX_PEER_ITEMS {
                        items.push(item.clone());
                    } else {
                        *omitted = omitted.saturating_add(1);
                    }
                }
                turn.user_input = turn.origin.as_ref().map(injected_line).unwrap_or_default();
                if let Some(origin) = turn.origin.clone() {
                    self.origin_update = Some((turn.id.clone(), origin));
                }
                return deltas;
            }
        }
        self.peer_merge_candidate = match (self.live, &origin, self.turns.last()) {
            (true, TurnOrigin::PeerMessage { .. }, Some(last))
                if !last.is_complete
                    && matches!(last.origin, Some(TurnOrigin::PeerMessage { .. }))
                    && last
                        .blocks
                        .iter()
                        .all(|b| matches!(b, TurnBlock::Note { .. })) =>
            {
                Some(last.id.clone())
            }
            _ => None,
        };
        if let Some(last) = self.turns.last_mut() {
            last.is_complete = true;
        }
        let id = self.alloc_id();
        let turn = Turn {
            id,
            user_input: injected_line(&origin),
            timestamp,
            blocks: std::mem::take(&mut self.orphan_notes),
            is_complete: false,
            origin: Some(origin),
            user_parts: Vec::new(),
            sent_from: None,
            image_count: 0,
        };
        self.retained_bytes += turn_bytes(&turn);
        self.turns.push(turn.clone());
        deltas.push(TurnDelta::TurnStarted { turn });
        self.enforce_limits();
        deltas
    }

    /// Turn `turn_id`, the newest, is a peer message the CLI began itself and
    /// follows an open peer turn with no reply between them: fold it into that
    /// turn (an origin update, announced by [`Self::take_origin_update`]) and
    /// drop it. Returns whether it merged; if not, nothing changed.
    pub fn merge_into_previous_peer(&mut self, turn_id: &str) -> bool {
        let n = self.turns.len();
        if n < 2 || self.turns[n - 1].id != turn_id {
            return false;
        }
        let new_items = match &self.turns[n - 1].origin {
            Some(TurnOrigin::PeerMessage { items, omitted }) if *omitted == 0 => items.clone(),
            _ => return false,
        };
        let prev = &mut self.turns[n - 2];
        if self.peer_merge_candidate.take().as_deref() != Some(prev.id.as_str()) {
            return false;
        }
        let Some(TurnOrigin::PeerMessage { items, omitted }) = prev.origin.as_mut() else {
            return false;
        };
        // Flushed shut by the line's own ingest; it was open before it.
        prev.is_complete = false;
        for item in new_items {
            if items.len() < MAX_PEER_ITEMS {
                items.push(item);
            } else {
                *omitted = omitted.saturating_add(1);
            }
        }
        prev.user_input = prev.origin.as_ref().map(injected_line).unwrap_or_default();
        let (prev_id, origin) = (prev.id.clone(), prev.origin.clone());
        let Some(dropped) = self.turns.pop() else {
            return false;
        };
        self.retained_bytes = self.retained_bytes.saturating_sub(turn_bytes(&dropped));
        // Notes the dropped turn took lead the merged turn's blocks.
        let prev = self.turns.last_mut().expect("previous turn");
        prev.blocks.extend(dropped.blocks);
        if let Some(origin) = origin {
            self.origin_update = Some((prev_id, origin));
        }
        true
    }

    /// Turn `turn_id` was written by the user or the daemon, whatever its text
    /// says: take back a peer-message or injected-context origin read from that
    /// text, and give the turn its text back (`raw`), its place among the
    /// prompts and, if it is the first real prompt, the title. Returns whether
    /// anything changed.
    pub fn disown_injected_origin(&mut self, turn_id: &str, raw: &str) -> bool {
        let Some(turn) = self.turns.iter_mut().find(|t| t.id == turn_id) else {
            return false;
        };
        if !turn
            .origin
            .as_ref()
            .is_some_and(TurnOrigin::is_cli_injected)
        {
            return false;
        }
        turn.origin = None;
        turn.user_input = raw.to_owned();
        self.prompt_count += 1;
        if self.first_user_input.is_none() {
            self.first_user_input = Some(raw.to_owned());
        }
        true
    }

    /// Turn `turn_id` was begun by the CLI itself (the daemon wrote nothing for
    /// it) and its text matches no shape the daemon knows: it is injected
    /// context, not a prompt. Gives it the generic origin and takes it out of
    /// the prompt count and the title. Returns the new origin.
    pub fn adopt_injected_origin(&mut self, turn_id: &str) -> Option<TurnOrigin> {
        let turn = self.turns.iter_mut().find(|t| t.id == turn_id)?;
        if turn.origin.is_some() {
            return None;
        }
        let origin = other_injected_origin(&turn.user_input);
        let raw = std::mem::replace(&mut turn.user_input, injected_line(&origin));
        turn.origin = Some(origin.clone());
        self.prompt_count = self.prompt_count.saturating_sub(1);
        if self.first_user_input.as_deref() == Some(raw.as_str()) {
            self.first_user_input = None;
        }
        Some(origin)
    }

    /// The newest wake merge since the last call: the turn's id and its full
    /// new origin. Holds at most one; a later merge overwrites it.
    pub fn take_origin_update(&mut self) -> Option<(String, TurnOrigin)> {
        self.origin_update.take()
    }

    /// Turn `turn_id` was written by the user or the daemon, whatever its text
    /// says: take back the `TaskWake` origin read from that text. The turn
    /// stays as it is otherwise. Returns whether anything changed.
    pub fn disown_wake_origin(&mut self, turn_id: &str) -> bool {
        let Some(turn) = self.turns.iter_mut().find(|t| t.id == turn_id) else {
            return false;
        };
        if !matches!(turn.origin, Some(TurnOrigin::TaskWake { .. })) {
            return false;
        }
        turn.origin = None;
        true
    }

    /// The newest turn is a phantom if its "prompt" is a tag-wrapped system
    /// message (`<…>…</…>`), nothing answered it and it is still open when the
    /// next prompt arrives: the CLI's replay of a local command whose tags
    /// `is_harness_notification` does not know (yet). Such a turn never gets a
    /// result, and counting it would shift every ledger note's position
    /// (`prompt_count`). Drop it, keep its notes for the next turn, and return
    /// the delta that closes it for a client that already saw it start.
    fn discard_orphan_prompt(&mut self) -> Option<TurnDelta> {
        let last = self.turns.last()?;
        let wrapped = {
            let t = last.user_input.trim();
            t.starts_with('<') && t.ends_with('>')
        };
        let answered = last
            .blocks
            .iter()
            .any(|b| !matches!(b, TurnBlock::Note { .. }));
        if last.is_complete || !wrapped || answered {
            return None;
        }
        let turn = self.turns.pop()?;
        self.prompt_count = self.prompt_count.saturating_sub(1);
        self.retained_bytes = self.retained_bytes.saturating_sub(turn_bytes(&turn));
        if self.turns.is_empty() {
            self.first_user_input = None;
        }
        // Notes made while it was the newest turn lead the next one.
        let mut notes = turn.blocks;
        notes.append(&mut self.orphan_notes);
        self.orphan_notes = notes;
        Some(TurnDelta::TurnErrored {
            turn_id: turn.id,
            message: "Not a message: a system entry the CLI replayed.".to_owned(),
            discarded: true,
        })
    }

    /// Turn `turn_id` was not written by the daemon's notice engine, whatever
    /// its text says: take back a Mother job notice origin read from that text
    /// (a user pasted it, or the CLI began the turn itself), and let the turn
    /// be the session's title if it is the first real prompt. Returns whether
    /// anything changed.
    pub fn disown_notice_origin(&mut self, turn_id: &str) -> bool {
        let Some(turn) = self.turns.iter_mut().find(|t| t.id == turn_id) else {
            return false;
        };
        if !matches!(turn.origin, Some(TurnOrigin::MotherJobNotice { .. })) {
            return false;
        }
        turn.origin = None;
        if self.first_user_input.is_none() {
            self.first_user_input = Some(turn.user_input.clone());
        }
        true
    }

    /// Turn `turn_id` answers a message an Act device sent, so it is a
    /// person's text, whatever it says: take back a terminal delivery or
    /// follow notice origin read from that text. Returns whether anything
    /// changed.
    pub fn disown_terminal_origin(&mut self, turn_id: &str) -> bool {
        let Some(turn) = self.turns.iter_mut().find(|t| t.id == turn_id) else {
            return false;
        };
        if !matches!(
            turn.origin,
            Some(TurnOrigin::TerminalDelivery { .. } | TurnOrigin::TerminalFollowNotice { .. })
        ) {
            return false;
        }
        turn.origin = None;
        true
    }

    /// Mark the in-flight turn as errored (used on unexpected child exit).
    /// Returns the delta if there was an open turn to abort.
    pub fn mark_current_errored(&mut self, message: &str) -> Option<TurnDelta> {
        let turn = self.turns.last_mut()?;
        if turn.is_complete {
            return None;
        }
        let block = TurnBlock::ErrorMessage {
            message: message.to_string(),
        };
        self.retained_bytes += block_bytes(&block);
        turn.blocks.push(block);
        turn.is_complete = true;
        let delta = Some(TurnDelta::TurnErrored {
            turn_id: turn.id.clone(),
            message: message.to_string(),
            discarded: false,
        });
        self.enforce_limits();
        delta
    }

    /// Complete any trailing open turn without a delta (used after replaying a
    /// stored-session transcript that has no final `result` line).
    pub fn flush(&mut self) {
        let _ = self.open_pending_command();
        if let Some(last) = self.turns.last_mut() {
            last.is_complete = true;
        }
    }

    /// A replayed transcript whose last turn called a tool that never got an
    /// answer ended with its process (it died mid-turn, or an approval was
    /// pending): finish that turn as interrupted so it never reads as running,
    /// and nothing is offered to answer. Only for stored history; a live turn
    /// is never touched.
    fn mark_unanswered_tail_interrupted(&mut self) {
        let Some(last) = self.turns.last_mut() else {
            return;
        };
        let has_result = last
            .blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::ResultSummary { .. }));
        let unanswered = last.blocks.iter().any(|b| match b {
            TurnBlock::ToolCall {
                tool_use_id: Some(id),
                ..
            } => !last.blocks.iter().any(
                |r| matches!(r, TurnBlock::ToolResult { tool_use_id: Some(rid), .. } if rid == id),
            ),
            _ => false,
        });
        if !has_result && unanswered {
            last.blocks.push(TurnBlock::ResultSummary {
                duration_ms: 0,
                cost_usd: 0.0,
                is_error: true,
                interrupted: true,
            });
            last.is_complete = true;
        }
    }

    /// Keep only the last `max_turns` turns (scrollback trimming).
    pub fn truncate_to_last(&mut self, max_turns: usize) {
        while self.turns.len() > max_turns {
            self.drop_oldest_turn();
        }
    }

    /// Enforce both retention bounds, in order: turn count, then byte budget
    /// by dropping whole (completed-first) turns, then — last resort — the
    /// oldest blocks of a single turn that's over budget on its own. Every
    /// loop removes exactly one element per iteration and stops when there is
    /// nothing left to remove, so this always terminates: it runs on the
    /// session's blocking stdout reader thread while holding the transcript
    /// mutex, and a non-terminating trim would hang every attached client.
    fn enforce_limits(&mut self) {
        while self.turns.len() > RETAINED_TURNS {
            self.drop_oldest_turn();
        }
        // Never drop the last turn here — `ingest_line` appends to
        // `turns.last_mut()`, so evicting it as a whole would silently
        // discard the live turn's output.
        while self.retained_bytes > RETAINED_BYTES && self.turns.len() > 1 {
            self.drop_oldest_turn();
        }
        if self.retained_bytes > RETAINED_BYTES {
            self.shed_oldest_blocks_of_last_turn();
        }
    }

    /// Drop the oldest retained turn and subtract its bytes from the running
    /// total. No-op on an empty transcript.
    fn drop_oldest_turn(&mut self) {
        if let Some(t) = self.turns.first() {
            self.retained_bytes = self.retained_bytes.saturating_sub(turn_bytes(t));
            self.tool_index.forget_blocks(&t.blocks);
        }
        if !self.turns.is_empty() {
            self.turns.remove(0);
        }
    }

    /// Last resort when a single retained turn is, on its own, over budget:
    /// shed its own oldest blocks (never its newest) until back within budget
    /// or no blocks are left. May leave the transcript over budget afterward
    /// (e.g. a single oversized user prompt with no blocks at all) — a
    /// soft-budget overage is survivable, spinning on the reader thread is
    /// not.
    fn shed_oldest_blocks_of_last_turn(&mut self) {
        let over = self.retained_bytes - RETAINED_BYTES;
        let Some(turn) = self.turns.last_mut() else {
            return;
        };
        let mut shed = 0usize;
        let mut count = 0usize;
        for b in turn.blocks.iter() {
            if shed >= over {
                break;
            }
            shed += block_bytes(b);
            count += 1;
        }
        if count > 0 {
            let shed_blocks: Vec<TurnBlock> = turn.blocks.drain(0..count).collect();
            let freed: usize = shed_blocks.iter().map(block_bytes).sum();
            self.retained_bytes = self.retained_bytes.saturating_sub(freed);
            self.tool_index.forget_blocks(&shed_blocks);
        }
    }
}

/// The side index of a transcript: tool names by call id, and the output
/// path of each background `Bash`. Bounded by what the transcript retains:
/// entries go when their turn (or block) does.
#[derive(Debug, Default)]
struct ToolIndex {
    names: std::collections::HashMap<String, String>,
    output_paths: std::collections::HashMap<String, String>,
}

/// The text a background `Bash` result carries before the output path.
const OUTPUT_PATH_MARKER: &str = "Output is being written to: ";

impl ToolIndex {
    /// Record what `block` tells: a call's tool name, a background `Bash`
    /// result's output path.
    fn note_block(&mut self, block: &TurnBlock) {
        match block {
            TurnBlock::ToolCall {
                tool_name,
                tool_use_id: Some(id),
                ..
            } => {
                self.names.insert(id.clone(), tool_name.clone());
            }
            TurnBlock::ToolResult {
                content,
                tool_use_id: Some(id),
                ..
            } if self.names.get(id).map(String::as_str) == Some("Bash") => {
                if let Some(path) = output_path_in(content) {
                    self.output_paths.insert(id.clone(), path);
                }
            }
            _ => {}
        }
    }

    /// The visual note a successful `show_picture` result stands for, to put
    /// right after it (a top-level block, whoever made the call). Derived,
    /// never stored: a rebuilt transcript derives the same note in the same
    /// place. A refusal, an error result, another tool's result and anything
    /// malformed give none.
    fn visual_note_for(&self, block: &TurnBlock) -> Option<TurnBlock> {
        let TurnBlock::ToolResult {
            content,
            is_error: false,
            tool_use_id: Some(id),
            ts,
            ..
        } = block
        else {
            return None;
        };
        if !self
            .names
            .get(id)
            .is_some_and(|n| crate::visuals::is_show_picture_tool(n))
        {
            return None;
        }
        let offer = crate::ipc::visual_wire::offer_from_tool_result(content)?;
        // Without a stamp (a rebuild of a line with no timestamp) the offer
        // time is what the store gave it: 24 hours before it expires.
        let ts = ts.unwrap_or_else(|| {
            offer.expires_at - chrono::Duration::seconds(crate::visuals::OFFER_TTL_SECS)
        });
        Some(TurnBlock::Note {
            note_kind: NoteKind::Visual,
            text: offer.note_text(),
            ts,
            visual: Some(offer),
        })
    }

    fn forget_blocks(&mut self, blocks: &[TurnBlock]) {
        for block in blocks {
            match block {
                TurnBlock::ToolCall {
                    tool_use_id: Some(id),
                    ..
                } => {
                    self.names.remove(id);
                    self.output_paths.remove(id);
                }
                TurnBlock::ToolResult {
                    tool_use_id: Some(id),
                    ..
                } => {
                    self.output_paths.remove(id);
                }
                _ => {}
            }
        }
    }
}

/// The path in `… Output is being written to: <path>.` (the sentence's full
/// stop is not part of the path).
fn output_path_in(result_text: &str) -> Option<String> {
    let rest = &result_text[result_text.find(OUTPUT_PATH_MARKER)? + OUTPUT_PATH_MARKER.len()..];
    let line = rest.lines().next()?.trim();
    let path = line.strip_suffix('.').unwrap_or(line).trim();
    (!path.is_empty()).then(|| path.to_owned())
}

/// Fill in what only the line knows: when a call or result happened, and
/// which subagent call the block came from.
fn stamp_block(
    block: &mut TurnBlock,
    at: Option<chrono::DateTime<chrono::Utc>>,
    parent: Option<&str>,
) {
    let tag_parent = |slot: &mut Option<String>| {
        if slot.is_none() {
            *slot = parent.map(str::to_string);
        }
    };
    match block {
        TurnBlock::Text {
            parent_tool_use_id, ..
        } => tag_parent(parent_tool_use_id),
        TurnBlock::ToolCall {
            ts,
            parent_tool_use_id,
            ..
        }
        | TurnBlock::ToolResult {
            ts,
            parent_tool_use_id,
            ..
        } => {
            if ts.is_none() {
                *ts = at;
            }
            tag_parent(parent_tool_use_id);
        }
        _ => {}
    }
}

/// Accounting weight of one block: fixed overhead plus its own String
/// payloads. Matches on every [`TurnBlock`] variant with no wildcard arm, so
/// adding a variant to the wire type is a compile error here rather than a
/// silently unmetered payload.
fn block_bytes(b: &TurnBlock) -> usize {
    let payload = match b {
        TurnBlock::Text {
            text,
            parent_tool_use_id,
        } => text.len() + opt_len(parent_tool_use_id),
        TurnBlock::ToolCall {
            tool_name,
            input_summary,
            input_full,
            tool_use_id,
            target,
            ts,
            parent_tool_use_id,
        } => {
            tool_name.len()
                + input_summary.len()
                + input_full.len()
                + opt_len(tool_use_id)
                + opt_len(target)
                + ts_bytes(ts)
                + opt_len(parent_tool_use_id)
        }
        TurnBlock::ToolResult {
            content,
            tool_use_id,
            ts,
            parent_tool_use_id,
            ..
        } => content.len() + opt_len(tool_use_id) + ts_bytes(ts) + opt_len(parent_tool_use_id),
        TurnBlock::ResultSummary { .. } => 0,
        TurnBlock::ErrorMessage { message } => message.len(),
        TurnBlock::Note { text, .. } => text.len(),
        TurnBlock::AskQuestion {
            question,
            header,
            options,
            ..
        } => {
            question.len()
                + header.len()
                + options
                    .iter()
                    .map(|o| o.label.len() + o.description.len())
                    .sum::<usize>()
        }
    };
    BLOCK_OVERHEAD + payload
}

fn opt_len(s: &Option<String>) -> usize {
    s.as_deref().map_or(0, str::len)
}

fn ts_bytes(ts: &Option<chrono::DateTime<chrono::Utc>>) -> usize {
    ts.map_or(0, |_| std::mem::size_of::<chrono::DateTime<chrono::Utc>>())
}

/// Accounting weight of one turn: fixed overhead, its own String fields, and
/// every block it currently holds.
fn turn_bytes(t: &Turn) -> usize {
    TURN_OVERHEAD
        + t.id.len()
        + t.user_input.len()
        + t.timestamp.as_deref().map(str::len).unwrap_or(0)
        + t.user_parts.iter().map(String::len).sum::<usize>()
        + t.blocks.iter().map(block_bytes).sum::<usize>()
}

/// Build a [`SessionTranscript`] from the lines of a stored-session JSONL.
pub fn transcript_from_jsonl(content: &str, max_turns: usize) -> SessionTranscript {
    let mut t = SessionTranscript::new();
    for line in content.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let _ = t.ingest_line(line);
    }
    t.flush();
    t.mark_unanswered_tail_interrupted();
    t.truncate_to_last(max_turns);
    // A wake merged while replaying is history, not news: no origin frame.
    t.origin_update = None;
    // Rebase to the oldest SURVIVING turn, matching what `derive_summary`
    // reads via `turns.first()` today — preserves today's resume-summary
    // behavior exactly, even though the true first prompt of the whole
    // session may have been trimmed away by `truncate_to_last` above.
    // A Mother job notice or a wake is never the title: the oldest other turn is.
    t.first_user_input = t
        .turns
        .iter()
        .find(|turn| {
            !matches!(
                turn.origin,
                Some(TurnOrigin::MotherJobNotice { .. } | TurnOrigin::TaskWake { .. })
            ) && !turn
                .origin
                .as_ref()
                .is_some_and(|o| o.is_cli_injected() || o.is_local_command())
        })
        .map(|turn| turn.user_input.clone());
    t
}

/// Locate the stored JSONL for `session_id` under `~/.claude/projects/*/` and
/// build a transcript from it. Returns an empty transcript if not found.
///
/// Sessions are stored at `~/.claude/projects/<encoded-cwd>/<session_id>.jsonl`;
/// the encoded directory isn't known at load time, so every immediate
/// subdirectory is searched (mirrors the Swift `loadScrollback`).
pub fn load_scrollback(session_id: &str, max_turns: usize) -> SessionTranscript {
    let Some(home) = dirs_next::home_dir() else {
        return SessionTranscript::new();
    };
    load_scrollback_from(
        &home.join(".claude").join("projects"),
        session_id,
        max_turns,
    )
}

/// Most bytes of a session file read for scrollback: the end of the file, where
/// the last turns are. Longer files lose only their oldest turns.
pub const SCROLLBACK_MAX_BYTES: u64 = 32 << 20;

/// The text of the last [`SCROLLBACK_MAX_BYTES`] of `path`, starting on a line
/// boundary. A regular file only.
fn read_scrollback_text(path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = crate::conversations::transcript::open_regular(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(SCROLLBACK_MAX_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(SCROLLBACK_MAX_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    if start > 0 {
        // Cut mid-file: drop the partial first line.
        let skip = bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| i + 1);
        bytes.drain(..skip);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// [`load_scrollback`] over the project folders under `projects`.
pub fn load_scrollback_from(
    projects: &std::path::Path,
    session_id: &str,
    max_turns: usize,
) -> SessionTranscript {
    let Ok(entries) = std::fs::read_dir(projects) else {
        return SessionTranscript::new();
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let candidate = entry.path().join(format!("{session_id}.jsonl"));
        if crate::conversations::transcript::is_safe_transcript_under(projects, &candidate) {
            if let Some(content) = read_scrollback_text(&candidate) {
                return transcript_from_jsonl(&content, max_turns);
            }
        }
    }
    SessionTranscript::new()
}

#[path = "stream_json_local_command.rs"]
pub mod local_command;
use local_command::{
    clean_args, clean_name, parse_command_echo, record_output, split_local_output,
};

#[path = "stream_json_injected.rs"]
mod injected;
pub use injected::{
    injected_line, other_injected_origin, parse_injected_origin, parse_peer_origin,
    parse_pr_notice_origin, parse_review_request_origin, parse_subscription_origin,
    INJECTED_BODY_BYTES, MAX_PEER_ITEMS, PEER_OPEN, PR_NOTICE_KIND, REVIEW_REQUEST_ELEMENT_PREFIX,
    SUBSCRIPTION_ELEMENT_PREFIX, SUBSCRIPTION_KIND,
};

#[cfg(test)]
#[path = "stream_json_injected_tests.rs"]
mod injected_tests;

#[cfg(test)]
#[path = "stream_json_origin_tests.rs"]
mod origin_tests;

#[cfg(test)]
#[path = "stream_json_mother_tests.rs"]
mod mother_tests;

#[cfg(test)]
#[path = "stream_json_batch_tests.rs"]
mod batch_tests;

#[cfg(test)]
#[path = "stream_json_visual_tests.rs"]
mod visual_tests;

#[cfg(test)]
#[path = "stream_json_wake_tests.rs"]
mod wake_tests;

#[cfg(test)]
#[path = "stream_json_local_command_tests.rs"]
mod local_command_tests;

#[cfg(test)]
#[path = "stream_json_compact_tests.rs"]
mod compact_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE: &str = include_str!("testdata/stream_simple.jsonl");
    const TOOL_SUCCESS: &str = include_str!("testdata/stream_tool_success.jsonl");
    const REPLAY_BLOCKED: &str = include_str!("testdata/stream_replay_blocked.jsonl");
    const MULTI_TURN: &str = include_str!("testdata/stream_multi_turn.jsonl");
    const SCROLLBACK: &str = include_str!("testdata/scrollback_session.jsonl");

    fn ingest_all(t: &mut SessionTranscript, content: &str) -> Vec<TurnDelta> {
        let mut deltas = vec![];
        for line in content.split('\n') {
            if line.trim().is_empty() {
                continue;
            }
            deltas.extend(t.ingest_line(line));
        }
        deltas
    }

    // ── line parsing ────────────────────────────────────────────────────────

    #[test]
    fn parses_session_id_from_init() {
        let line = r#"{"type":"system","subtype":"init","session_id":"abc-123","cwd":"/tmp"}"#;
        assert_eq!(
            parse_line(line),
            Some(ParsedLine::SessionId("abc-123".to_string()))
        );
    }

    #[test]
    fn parses_assistant_text_block() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks, .. }) => {
                assert_eq!(blocks, vec![TurnBlock::text("hello")]);
            }
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn drops_thinking_blocks_for_render_parity() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"answer"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks, .. }) => {
                assert_eq!(blocks, vec![TurnBlock::text("answer")]);
            }
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn parses_tool_use_into_tool_call_with_summary() {
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash","id":"t1","input":{"command":"echo hi"}}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks, .. }) => match &blocks[0] {
                TurnBlock::ToolCall {
                    tool_name,
                    input_summary,
                    ..
                } => {
                    assert_eq!(tool_name, "Bash");
                    assert_eq!(input_summary, "echo hi");
                }
                other => panic!("expected ToolCall, got {other:?}"),
            },
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn read_tool_summary_is_basename_only() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/a/b/c/deep.rs"}}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks: b, .. }) => match &b[0] {
                TurnBlock::ToolCall { input_summary, .. } => assert_eq!(input_summary, "deep.rs"),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parses_user_string_as_prompt_with_replay_flag() {
        let line = r#"{"type":"user","message":{"role":"user","content":"hi there"},"isReplay":true,"timestamp":"2026-05-30T22:00:00.000Z"}"#;
        assert_eq!(
            parse_line(line),
            Some(ParsedLine::UserPrompt {
                text: "hi there".into(),
                is_replay: true,
                timestamp: Some("2026-05-30T22:00:00.000Z".into()),
                host_sent: false,
                human: false,
                compact_summary: false,
                injected: false,
                image_count: 0,
            })
        );
    }

    #[test]
    fn sidechain_user_event_is_dropped() {
        // A sub-agent's prompt is emitted on the parent's stdout as a `user`
        // event with isSidechain:true — it must NOT open a turn.
        let line = r#"{"type":"user","message":{"role":"user","content":"You are a sub-agent. Do X."},"isSidechain":true}"#;
        assert_eq!(parse_line(line), None);
    }

    #[test]
    fn task_notification_user_event_opens_a_wake() {
        // A completed background task delivers a <task-notification> block as
        // a plain "user" event; the CLI answers it, so it opens a turn of its
        // own (never a user bubble, never part of the previous turn).
        let line = r#"{"type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>abc123</task-id>\n<status>completed</status>\n</task-notification>"}}"#;
        let Some(ParsedLine::TaskWake { items, omitted, .. }) = parse_line(line) else {
            panic!("expected a wake");
        };
        assert_eq!(omitted, 0);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].task_id.as_deref(), Some("abc123"));
        assert_eq!(
            (items[0].kind.as_str(), items[0].outcome.as_str()),
            ("other", "completed")
        );
    }

    #[test]
    fn system_reminder_user_event_is_dropped() {
        let line = r#"{"type":"user","message":{"role":"user","content":"<system-reminder>Ambient context.</system-reminder>"}}"#;
        assert_eq!(parse_line(line), None);
    }

    #[test]
    fn task_notification_in_text_array_opens_a_wake() {
        // The same applies when the notification arrives as a text-array
        // content shape rather than a plain string.
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"<task-notification><status>completed</status></task-notification>"}]}}"#;
        assert!(matches!(
            parse_line(line),
            Some(ParsedLine::TaskWake { .. })
        ));
    }

    #[test]
    fn leading_whitespace_before_notification_tag_still_opens_a_wake() {
        let line = r#"{"type":"user","message":{"role":"user","content":"\n\n<task-notification>...</task-notification>"}}"#;
        assert!(matches!(
            parse_line(line),
            Some(ParsedLine::TaskWake { .. })
        ));
    }

    #[test]
    fn non_sidechain_user_event_still_parses() {
        // Regression guard: a normal prompt (no isSidechain, or false) still parses.
        let line =
            r#"{"type":"user","message":{"role":"user","content":"hi"},"isSidechain":false}"#;
        assert!(matches!(
            parse_line(line),
            Some(ParsedLine::UserPrompt { .. })
        ));
    }

    #[test]
    fn parses_user_tool_result_array_as_blocks() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok","is_error":false,"tool_use_id":"t1"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks: b, .. }) => assert_eq!(
                b,
                vec![TurnBlock::ToolResult {
                    content: "ok".into(),
                    is_error: false,
                    tool_use_id: Some("t1".into()),
                    ts: None,
                    parent_tool_use_id: None,
                }]
            ),
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn parses_result_event() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1234,"total_cost_usd":0.05}"#;
        assert_eq!(
            parse_line(line),
            Some(ParsedLine::Result(ResultSummary {
                duration_ms: 1234,
                cost_usd: 0.05,
                is_error: false,
                interrupted: false,
                budget_exhausted: false,
            }))
        );
    }

    #[test]
    fn a_result_after_an_interrupt_request_is_marked_interrupted_exactly_once() {
        // The CLI ends an interrupted turn with an error result
        // (`error_during_execution`). The operator did that on purpose, so it
        // must be flagged, and ONLY that result: the next turn is a normal one.
        let mut t = SessionTranscript::new();
        t.mark_interrupt_requested();
        ingest_all(&mut t, SIMPLE);
        ingest_all(&mut t, SIMPLE);

        let results: Vec<bool> = t
            .snapshot()
            .iter()
            .flat_map(|turn| turn.blocks.iter())
            .filter_map(|b| match b {
                TurnBlock::ResultSummary { interrupted, .. } => Some(*interrupted),
                _ => None,
            })
            .collect();
        assert_eq!(
            results,
            vec![true, false],
            "first result interrupted, the next not"
        );
    }

    #[test]
    fn a_result_without_an_interrupt_request_is_not_interrupted() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, SIMPLE);
        assert!(t
            .snapshot()
            .iter()
            .flat_map(|turn| turn.blocks.iter())
            .all(|b| !matches!(
                b,
                TurnBlock::ResultSummary {
                    interrupted: true,
                    ..
                }
            )));
    }

    #[test]
    fn the_completion_delta_carries_the_interrupted_flag_too() {
        let mut t = SessionTranscript::new();
        t.mark_interrupt_requested();
        let mut saw = None;
        for line in SIMPLE.lines() {
            for d in t.ingest_line(line) {
                if let TurnDelta::TurnCompleted { summary, .. } = d {
                    saw = Some(summary.interrupted);
                }
            }
        }
        assert_eq!(
            saw,
            Some(true),
            "live clients get the flag on TurnCompleted, not only on replay"
        );
    }

    #[test]
    fn rate_limit_event_is_ignored() {
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{}}"#;
        assert_eq!(parse_line(line), None);
    }

    #[test]
    fn malformed_line_is_ignored() {
        assert_eq!(parse_line("not json"), None);
        assert_eq!(parse_line(""), None);
    }

    #[test]
    fn ask_user_question_becomes_card() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"AskUserQuestion","input":{"questions":[{"question":"Pick one","header":"H","multiSelect":false,"options":[{"label":"A","description":"first"},{"label":"B","description":"second"}]}]}}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks: b, .. }) => match &b[0] {
                TurnBlock::AskQuestion {
                    question,
                    options,
                    multi_select,
                    ..
                } => {
                    assert_eq!(question, "Pick one");
                    assert_eq!(options.len(), 2);
                    assert!(!multi_select);
                }
                other => panic!("expected AskQuestion, got {other:?}"),
            },
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn ask_user_question_carries_tool_use_id_on_the_wire() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_Q1","name":"AskUserQuestion","input":{"questions":[{"question":"Pick one","header":"H","multiSelect":false,"options":[{"label":"A","description":"first"}]}]}}]}}"#;
        let Some(ParsedLine::Blocks { blocks: b, .. }) = parse_line(line) else {
            panic!("expected Blocks");
        };
        let json = serde_json::to_value(&b[0]).unwrap();
        assert_eq!(json["kind"], "ask_question");
        assert_eq!(json["tool_use_id"], "toolu_Q1");
    }

    #[test]
    fn ask_question_without_id_omits_the_field_on_the_wire() {
        // A CONFIRM: expansion has no tool call, so no id, and the key is absent
        // (an older client sees exactly the shape it always did).
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"CONFIRM:{\"q\":\"OK?\",\"h\":\"Review\",\"opts\":[{\"l\":\"Yes\",\"d\":\"do it\"}]}"}]}}"#;
        let Some(ParsedLine::Blocks { blocks: b, .. }) = parse_line(line) else {
            panic!("expected Blocks");
        };
        let card = b
            .iter()
            .find(|x| matches!(x, TurnBlock::AskQuestion { .. }))
            .expect("a card");
        let json = serde_json::to_value(card).unwrap();
        assert_eq!(json["kind"], "ask_question");
        assert!(json.get("tool_use_id").is_none());

        // An old daemon's JSON (no key) still deserializes, as None.
        let old = r#"{"kind":"ask_question","question":"q","header":"h","options":[],"multi_select":false}"#;
        match serde_json::from_str::<TurnBlock>(old).unwrap() {
            TurnBlock::AskQuestion { tool_use_id, .. } => assert_eq!(tool_use_id, None),
            other => panic!("expected AskQuestion, got {other:?}"),
        }
    }

    #[test]
    fn confirm_line_splits_text_into_card() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"before\nCONFIRM:{\"q\":\"OK?\",\"h\":\"Review\",\"opts\":[{\"l\":\"Yes\",\"d\":\"do it\"}]}\nafter"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks: b, .. }) => {
                assert_eq!(b.len(), 3);
                assert_eq!(b[0], TurnBlock::text("before"));
                assert!(matches!(b[1], TurnBlock::AskQuestion { .. }));
                assert_eq!(b[2], TurnBlock::text("after"));
            }
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn confirm_option_recommended_flag_is_parsed() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"CONFIRM:{\"q\":\"Submit?\",\"h\":\"PR\",\"opts\":[{\"l\":\"Approve\",\"d\":\"Post approval\",\"r\":true},{\"l\":\"Skip\",\"d\":\"Do nothing\"}]}"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks: b, .. }) => match &b[0] {
                TurnBlock::AskQuestion { options, .. } => {
                    assert_eq!(options.len(), 2);
                    assert!(options[0].recommended);
                    assert!(!options[1].recommended);
                }
                other => panic!("expected AskQuestion, got {other:?}"),
            },
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn confirm_line_wrapped_in_backticks_still_splits() {
        // Agents sometimes emit the directive as markdown code: `CONFIRM:{…}`.
        // It must still render as a card, not raw text.
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"before\n`CONFIRM:{\"q\":\"OK?\",\"h\":\"Review\",\"opts\":[{\"l\":\"Yes\",\"d\":\"do it\"}]}`\nafter"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks: b, .. }) => {
                assert_eq!(b.len(), 3);
                assert_eq!(b[0], TurnBlock::text("before"));
                assert!(matches!(b[1], TurnBlock::AskQuestion { .. }));
                assert_eq!(b[2], TurnBlock::text("after"));
            }
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn suppresses_answer_questions_noise() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Answer questions?","is_error":true,"tool_use_id":"t1"}]}}"#;
        // The only block is suppressed, so the whole line renders nothing.
        assert_eq!(parse_line(line), None);
    }

    // ── transcript assembly ───────────────────────────────────────────────────

    #[test]
    fn simple_fixture_yields_one_completed_turn() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, SIMPLE);
        let turns = t.snapshot();
        assert_eq!(turns.len(), 1);
        assert!(turns[0].is_complete, "turn must complete on result");
        // text block + result summary
        assert!(turns[0]
            .blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::Text { .. })));
        assert!(turns[0]
            .blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::ResultSummary { .. })));
        // The replayed user message opens the turn.
        assert_eq!(turns[0].user_input, "say hi in exactly two words");
        assert!(t.session_id().is_some(), "session id captured from init");
    }

    #[test]
    fn tool_success_fixture_has_toolcall_and_result_blocks() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, TOOL_SUCCESS);
        let turns = t.snapshot();
        assert_eq!(turns.len(), 1);
        let blocks = &turns[0].blocks;
        assert!(blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::ToolCall { .. })));
        assert!(blocks.iter().any(|b| matches!(
            b,
            TurnBlock::ToolResult {
                is_error: false,
                ..
            }
        )));
        assert!(turns[0].is_complete);
    }

    #[test]
    fn replay_fixture_creates_turn_from_replayed_user_message() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, REPLAY_BLOCKED);
        let turns = t.snapshot();
        assert_eq!(turns.len(), 1, "the isReplay user message opens the turn");
        assert!(turns[0]
            .user_input
            .starts_with("Write a file named hello.txt"));
        // The blocked write surfaces an errored tool_result.
        assert!(turns[0]
            .blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::ToolResult { is_error: true, .. })));
        assert!(turns[0].is_complete);
    }

    #[test]
    fn turn_completes_on_result_not_eof() {
        // Feed everything EXCEPT the final result line; the turn must stay open.
        let mut t = SessionTranscript::new();
        let no_result: String = SIMPLE
            .split('\n')
            .filter(|l| !l.contains(r#""type":"result""#))
            .collect::<Vec<_>>()
            .join("\n");
        ingest_all(&mut t, &no_result);
        assert!(
            t.is_mid_turn(),
            "without a result event the turn must remain in-flight (boundary = result, not EOF)"
        );
    }

    #[test]
    fn multi_turn_one_process_preserves_order() {
        let mut t = SessionTranscript::new();
        let deltas = ingest_all(&mut t, MULTI_TURN);
        let turns = t.snapshot();
        assert_eq!(turns.len(), 2, "two result events → two turns");
        assert_eq!(turns[0].user_input, "first question");
        assert_eq!(turns[1].user_input, "second question");
        assert!(turns[0].is_complete && turns[1].is_complete);
        assert_ne!(turns[0].id, turns[1].id, "turn ids must be unique");

        // Delta ordering: two TurnStarted and two TurnCompleted, started[0]
        // before completed[0] before started[1].
        let kinds: Vec<&str> = deltas
            .iter()
            .map(|d| match d {
                TurnDelta::TurnStarted { .. } => "start",
                TurnDelta::BlockAppended { .. } => "block",
                TurnDelta::TurnCompleted { .. } => "complete",
                TurnDelta::TurnErrored { .. } => "error",
                TurnDelta::Note { .. } => "note",
            })
            .collect();
        let first_complete = kinds.iter().position(|k| *k == "complete").unwrap();
        let second_start = kinds.iter().rposition(|k| *k == "start").unwrap();
        assert!(
            first_complete < second_start,
            "first turn completes before second starts: {kinds:?}"
        );
    }

    #[test]
    fn scrollback_without_result_lines_splits_turns_on_user_prompt() {
        let t = transcript_from_jsonl(SCROLLBACK, 30);
        let turns = t.snapshot();
        assert_eq!(turns.len(), 2, "two user prompts → two turns");
        assert_eq!(turns[0].user_input, "what is 2+2");
        assert_eq!(turns[1].user_input, "list the file");
        assert!(
            turns.iter().all(|t| t.is_complete),
            "flush completes the trailing turn even without a result line"
        );
        // Second turn carries the tool call + result.
        assert!(turns[1]
            .blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::ToolCall { .. })));
    }

    fn has_interrupted_result(turn: &Turn) -> bool {
        turn.blocks.iter().any(|b| {
            matches!(
                b,
                TurnBlock::ResultSummary {
                    interrupted: true,
                    ..
                }
            )
        })
    }

    const UNANSWERED_TAIL: &str = concat!(
        r#"{"type":"user","message":{"role":"user","content":"run it"},"timestamp":"2026-05-30T20:00:00.000Z"}"#,
        "\n",
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash","id":"toolu_x","input":{"command":"ls"}}]},"timestamp":"2026-05-30T20:00:01.000Z"}"#,
        "\n",
    );

    #[test]
    fn a_stored_transcript_ending_on_an_unanswered_tool_call_loads_interrupted_and_finished() {
        let t = transcript_from_jsonl(UNANSWERED_TAIL, 30);
        let turns = t.snapshot();
        assert_eq!(turns.len(), 1);
        assert!(turns[0].is_complete, "never reads as running");
        assert!(has_interrupted_result(&turns[0]), "{:?}", turns[0].blocks);
        assert!(!t.is_mid_turn());
    }

    #[test]
    fn an_answered_tool_call_at_the_end_of_a_stored_transcript_is_not_marked_interrupted() {
        let t = transcript_from_jsonl(SCROLLBACK, 30);
        assert!(t
            .snapshot()
            .iter()
            .all(|turn| !has_interrupted_result(turn)));
    }

    #[test]
    fn scrollback_reads_only_the_end_of_a_huge_file() {
        use std::io::{Seek, SeekFrom, Write};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("proj");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("big-sid.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        // 256 MiB of hole, then two complete lines.
        let hole: u64 = 256 << 20;
        f.set_len(hole).unwrap();
        f.seek(SeekFrom::Start(hole)).unwrap();
        f.write_all(b"\n").unwrap();
        f.write_all(
            br#"{"type":"user","message":{"role":"user","content":"the latest question"},"timestamp":"2026-05-30T20:00:00.000Z"}"#,
        )
        .unwrap();
        f.write_all(b"\n").unwrap();
        f.write_all(
            br#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"the answer"}]},"timestamp":"2026-05-30T20:00:01.000Z"}"#,
        )
        .unwrap();
        f.write_all(b"\n").unwrap();
        drop(f);

        let text = read_scrollback_text(&path).unwrap();
        assert!(
            text.len() as u64 <= SCROLLBACK_MAX_BYTES,
            "{} bytes read",
            text.len()
        );
        let t = load_scrollback_from(dir.path(), "big-sid", 30);
        let turns = t.snapshot();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].user_input, "the latest question");

        // A file under the bound is read whole.
        let small = folder.join("small.jsonl");
        std::fs::write(&small, SCROLLBACK).unwrap();
        assert_eq!(
            load_scrollback_from(dir.path(), "small", 30)
                .snapshot()
                .len(),
            2
        );
        // A FIFO or a symlink is not a transcript.
        let link = folder.join("link.jsonl");
        std::os::unix::fs::symlink(&small, &link).unwrap();
        assert!(read_scrollback_text(&link).is_none());
    }

    #[test]
    fn scrollback_never_follows_a_symlinked_project_folder_out_of_the_projects_folder() {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("esc.jsonl"), SCROLLBACK).unwrap();
        std::os::unix::fs::symlink(&outside, projects.join("linked")).unwrap();
        assert!(load_scrollback_from(&projects, "esc", 30)
            .snapshot()
            .is_empty());
        std::fs::create_dir_all(projects.join("real")).unwrap();
        std::fs::write(projects.join("real").join("ok.jsonl"), SCROLLBACK).unwrap();
        assert_eq!(
            load_scrollback_from(&projects, "ok", 30).snapshot().len(),
            2
        );
    }

    #[test]
    fn truncate_keeps_last_n_turns() {
        let mut t = transcript_from_jsonl(SCROLLBACK, 1);
        t.truncate_to_last(1);
        assert_eq!(t.snapshot().len(), 1);
        assert_eq!(t.snapshot()[0].user_input, "list the file");
    }

    // ── crash recovery ────────────────────────────────────────────────────────

    #[test]
    fn mark_current_errored_aborts_open_turn() {
        let mut t = SessionTranscript::new();
        let _ =
            t.ingest_line(r#"{"type":"user","message":{"content":"do a thing"},"isReplay":true}"#);
        assert!(t.is_mid_turn());
        let delta = t.mark_current_errored("child crashed");
        assert!(matches!(delta, Some(TurnDelta::TurnErrored { .. })));
        let turns = t.snapshot();
        assert!(turns[0].is_complete);
        assert!(turns[0]
            .blocks
            .iter()
            .any(|b| matches!(b, TurnBlock::ErrorMessage { .. })));
    }

    #[test]
    fn mark_current_errored_noop_when_no_open_turn() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, SIMPLE); // completes its turn
        assert!(t.mark_current_errored("x").is_none());
    }

    // ── serde round-trips (Swift interop guard) ───────────────────────────────

    #[test]
    fn turn_block_variants_round_trip() {
        let blocks = vec![
            TurnBlock::text("hi"),
            TurnBlock::ToolCall {
                tool_name: "Bash".into(),
                input_summary: "ls".into(),
                input_full: "{}".into(),
                tool_use_id: None,
                target: None,
                ts: None,
                parent_tool_use_id: None,
            },
            TurnBlock::ToolResult {
                content: "out".into(),
                is_error: false,
                tool_use_id: None,
                ts: None,
                parent_tool_use_id: None,
            },
            TurnBlock::ResultSummary {
                duration_ms: 10,
                cost_usd: 0.1,
                is_error: false,
                interrupted: false,
            },
            TurnBlock::ErrorMessage {
                message: "boom".into(),
            },
            TurnBlock::AskQuestion {
                question: "q".into(),
                header: "h".into(),
                options: vec![AskOption {
                    label: "A".into(),
                    description: "d".into(),
                    recommended: true,
                }],
                multi_select: true,
                tool_use_id: None,
            },
        ];
        for b in blocks {
            let json = serde_json::to_string(&b).unwrap();
            let back: TurnBlock = serde_json::from_str(&json).unwrap();
            assert_eq!(b, back, "round trip for {json}");
        }
    }

    #[test]
    fn turn_block_uses_kind_tag() {
        let json = serde_json::to_value(TurnBlock::text("x")).unwrap();
        assert_eq!(json.get("kind").unwrap(), "text");
        assert_eq!(json.get("text").unwrap(), "x");
    }

    #[test]
    fn turn_delta_round_trips() {
        let deltas = vec![
            TurnDelta::TurnStarted {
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
            TurnDelta::BlockAppended {
                turn_id: "t0".into(),
                block: TurnBlock::text("a"),
            },
            TurnDelta::TurnCompleted {
                turn_id: "t0".into(),
                summary: ResultSummary {
                    duration_ms: 1,
                    cost_usd: 0.0,
                    is_error: false,
                    interrupted: false,
                    budget_exhausted: false,
                },
                context_tokens: None,
            },
            TurnDelta::TurnErrored {
                turn_id: "t0".into(),
                message: "x".into(),
                discarded: false,
            },
        ];
        for d in deltas {
            let json = serde_json::to_string(&d).unwrap();
            let back: TurnDelta = serde_json::from_str(&json).unwrap();
            assert_eq!(d, back);
        }
    }

    #[test]
    fn session_state_round_trips() {
        for s in [
            SessionState::Idle,
            SessionState::MidTurn,
            SessionState::AwaitingPermission,
            SessionState::Crashed,
        ] {
            let json = serde_json::to_string(&s).unwrap();
            let back: SessionState = serde_json::from_str(&json).unwrap();
            assert_eq!(s, back);
        }
        assert_eq!(
            serde_json::to_string(&SessionState::MidTurn).unwrap(),
            "\"mid_turn\""
        );
    }

    // ── retention bounds ──────────────────────────────────────────────────────

    fn user_line(i: usize) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":"prompt {i}"}},"isReplay":true}}"#
        )
    }

    fn user_prompt_line(text: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":"{text}"}},"isReplay":true}}"#
        )
    }

    fn tool_result_line(bytes: usize) -> String {
        let content = "x".repeat(bytes);
        format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","content":"{content}","is_error":false,"tool_use_id":"t"}}]}}}}"#
        )
    }

    /// Like `tool_result_line`, but the content starts with a distinguishing
    /// `marker` so a test can tell WHICH specific block survived trimming.
    /// Plain `tool_result_line` output is byte-for-byte identical across
    /// calls, which makes "is the first one gone / is the last one present"
    /// unanswerable without a marker.
    fn tool_result_line_marked(marker: &str, bytes: usize) -> String {
        let mut content = marker.to_string();
        if bytes > content.len() {
            content.push_str(&"x".repeat(bytes - content.len()));
        }
        format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","content":"{content}","is_error":false,"tool_use_id":"t"}}]}}}}"#
        )
    }

    /// A fat `tool_use` block — its `input_full` (pretty-printed JSON) also
    /// counts toward retained bytes, same as a tool_result's content.
    fn tool_use_line(bytes: usize) -> String {
        let payload = "y".repeat(bytes);
        format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","name":"Bash","id":"tu","input":{{"command":"{payload}"}}}}]}}}}"#
        )
    }

    fn result_line() -> &'static str {
        r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"total_cost_usd":0.0}"#
    }

    /// Independent recount of retained byte volume, used as a drift guard
    /// against `byte_len()`'s own running total. The per-turn/per-block
    /// payload summing below is written independently of `turn_bytes`/
    /// `block_bytes` — only the two fixed overhead constants are shared,
    /// since they're production-side *parameters*, not summing logic. A
    /// mismatch here means the running total has drifted from what's
    /// actually retained, which is the real bug this recount exists to
    /// catch.
    fn recount_bytes(t: &SessionTranscript) -> usize {
        t.snapshot()
            .iter()
            .map(|turn| {
                let mut n = TURN_OVERHEAD
                    + turn.id.len()
                    + turn.user_input.len()
                    + turn.timestamp.clone().unwrap_or_default().len();
                for b in &turn.blocks {
                    n += BLOCK_OVERHEAD;
                    n += match b {
                        TurnBlock::Text {
                            text,
                            parent_tool_use_id,
                        } => text.len() + parent_tool_use_id.as_deref().map_or(0, str::len),
                        TurnBlock::ToolCall {
                            tool_name,
                            input_summary,
                            input_full,
                            tool_use_id,
                            target,
                            ts,
                            parent_tool_use_id,
                        } => {
                            tool_name.len()
                                + input_summary.len()
                                + input_full.len()
                                + tool_use_id.as_deref().map_or(0, str::len)
                                + target.as_deref().map_or(0, str::len)
                                + ts.map_or(0, |_| 12)
                                + parent_tool_use_id.as_deref().map_or(0, str::len)
                        }
                        TurnBlock::ToolResult {
                            content,
                            tool_use_id,
                            ts,
                            parent_tool_use_id,
                            ..
                        } => {
                            content.len()
                                + tool_use_id.as_deref().map_or(0, str::len)
                                + ts.map_or(0, |_| 12)
                                + parent_tool_use_id.as_deref().map_or(0, str::len)
                        }
                        TurnBlock::ResultSummary { .. } => 0,
                        TurnBlock::ErrorMessage { message } => message.len(),
                        TurnBlock::Note { text, .. } => text.len(),
                        TurnBlock::AskQuestion {
                            question,
                            header,
                            options,
                            ..
                        } => {
                            question.len()
                                + header.len()
                                + options
                                    .iter()
                                    .map(|o| o.label.len() + o.description.len())
                                    .sum::<usize>()
                        }
                    };
                }
                n
            })
            .sum()
    }

    #[test]
    fn ingest_past_retained_turns_keeps_only_the_newest() {
        let mut t = SessionTranscript::new();
        let total = 5 * RETAINED_TURNS;
        for i in 0..total {
            t.ingest_line(&user_line(i));
            t.ingest_line(result_line());
        }

        assert_eq!(
            t.turn_count(),
            RETAINED_TURNS,
            "turn count must be capped at RETAINED_TURNS after heavy ingest"
        );

        let turns = t.snapshot();
        let newest = turns.last().expect("transcript must not be empty");
        assert_eq!(
            newest.user_input,
            format!("prompt {}", total - 1),
            "the newest turn ingested must survive"
        );
        assert!(
            turns.iter().all(|turn| turn.user_input != "prompt 0"),
            "the very first turn must have been evicted by retention trimming"
        );

        // Turn ids stay unique and strictly increasing across trims — the
        // monotonic counter must never reset or reuse an id.
        let ids: Vec<u64> = turns
            .iter()
            .map(|turn| turn.id.trim_start_matches('t').parse::<u64>().unwrap())
            .collect();
        let mut sorted_ids = ids.clone();
        sorted_ids.sort_unstable();
        assert_eq!(
            ids, sorted_ids,
            "surviving turn ids must remain in strictly increasing order"
        );
        let mut deduped_ids = ids.clone();
        deduped_ids.dedup();
        assert_eq!(
            deduped_ids.len(),
            ids.len(),
            "surviving turn ids must be unique — the id counter must not be reset by trimming"
        );
    }

    #[test]
    fn retained_bytes_accounting_matches_a_full_recount() {
        let mut t = SessionTranscript::new();
        // Mixed workload: plenty of small turns, a couple carrying big
        // tool-result blocks, one carrying a fat tool_use, and one completed
        // via mark_current_errored instead of a result line — enough total
        // volume to cross BOTH RETAINED_TURNS and RETAINED_BYTES.
        let total = RETAINED_TURNS + 20;
        for i in 0..total {
            t.ingest_line(&user_line(i));
            if i == 5 {
                t.ingest_line(&tool_result_line(100 * 1024));
            }
            if i == 6 {
                t.ingest_line(&tool_result_line(250 * 1024));
                t.ingest_line(&tool_use_line(50 * 1024));
            }
            if i == 7 {
                // Completed via the crash path instead of a `result` line.
                t.mark_current_errored("simulated crash");
                continue;
            }
            t.ingest_line(result_line());
        }

        assert_eq!(
            t.byte_len(),
            recount_bytes(&t),
            "byte_len() must match an independent recount of retained turn content \
             (drift guard, not an exact-formula check — see comment on recount_bytes)"
        );
    }

    #[test]
    fn byte_budget_drops_whole_turns_before_touching_the_live_one() {
        let mut t = SessionTranscript::new();
        let one_mib = 1024 * 1024;
        // Enough completed 1 MiB turns to blow well past RETAINED_BYTES.
        let completed_turns = (RETAINED_BYTES / one_mib) + 10;
        for i in 0..completed_turns {
            t.ingest_line(&user_line(i));
            t.ingest_line(&tool_result_line(one_mib));
            t.ingest_line(result_line());
        }

        // One more turn, left in-flight, carrying a couple of small blocks.
        t.ingest_line(&user_line(completed_turns));
        t.ingest_line(&tool_result_line(1024));
        t.ingest_line(&tool_result_line(2048));

        assert!(
            t.byte_len() <= RETAINED_BYTES,
            "byte_len {} must respect RETAINED_BYTES {} after heavy ingest",
            t.byte_len(),
            RETAINED_BYTES
        );
        assert!(
            t.turn_count() < RETAINED_TURNS,
            "the byte budget must bite before the turn-count cap, given how large each turn is"
        );

        let snap = t.snapshot();
        let live = snap.last().expect("transcript must not be empty");
        assert!(
            !live.is_complete,
            "the freshly ingested turn must still be in-flight"
        );
        let has_len = |n: usize| {
            live.blocks
                .iter()
                .any(|b| matches!(b, TurnBlock::ToolResult { content, .. } if content.len() == n))
        };
        assert!(
            has_len(1024) && has_len(2048),
            "both blocks appended to the live in-flight turn must survive trimming untouched: {:?}",
            live.blocks
        );
    }

    #[test]
    fn single_oversized_turn_sheds_its_oldest_blocks() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_line(0));

        let one_mib = 1024 * 1024;
        let block_count = (RETAINED_BYTES / one_mib) + 10;
        for i in 0..block_count {
            t.ingest_line(&tool_result_line_marked(&format!("block{i}"), one_mib));
        }

        assert_eq!(
            t.turn_count(),
            1,
            "a single in-flight turn must never be dropped as a whole turn"
        );
        assert!(
            t.byte_len() <= RETAINED_BYTES,
            "byte_len {} must be capped at RETAINED_BYTES {} even for one oversized turn",
            t.byte_len(),
            RETAINED_BYTES
        );

        let snap = t.snapshot();
        let blocks = &snap[0].blocks;
        let has_marker = |marker: &str| {
            blocks.iter().any(
                |b| matches!(b, TurnBlock::ToolResult { content, .. } if content.starts_with(marker)),
            )
        };
        assert!(
            has_marker(&format!("block{}", block_count - 1)),
            "the LAST block ingested must still be present after shedding"
        );
        assert!(
            !has_marker("block0"),
            "the FIRST block ingested must have been shed to make room — newest data wins"
        );
    }

    #[test]
    fn a_single_giant_user_prompt_terminates_without_spinning() {
        let mut t = SessionTranscript::new();
        // The prompt text alone exceeds RETAINED_BYTES, with no blocks at all
        // — nothing left to shed, so it's retained as-is (documented escape
        // hatch). The test itself completing within the normal test timeout
        // IS the proof that enforcement doesn't spin/hang on this case.
        let giant = "x".repeat(RETAINED_BYTES + 1);
        t.ingest_line(&user_prompt_line(&giant));

        assert_eq!(
            t.turn_count(),
            1,
            "the oversized prompt turn must be retained since there's nothing left to shed"
        );

        // The transcript must keep working afterward.
        t.ingest_line(&user_line(999));
        t.ingest_line(result_line());
        assert!(
            t.turn_count() >= 1,
            "transcript must still be operable after housing an oversized turn"
        );
        let snap = t.snapshot();
        assert_eq!(
            snap.last().unwrap().user_input,
            "prompt 999",
            "a normal turn ingested after the giant one must complete normally"
        );
    }

    #[test]
    fn trimming_never_drops_the_in_flight_turn() {
        let mut t = SessionTranscript::new();
        let one_mib = 1024 * 1024;
        // Drive well past BOTH RETAINED_TURNS and RETAINED_BYTES with
        // completed turns — a trim must fire on at least one of these ingests.
        let completed_turns = 2 * RETAINED_TURNS;
        for i in 0..completed_turns {
            t.ingest_line(&user_line(i));
            t.ingest_line(&tool_result_line(one_mib));
            t.ingest_line(result_line());
        }

        // Drive one fresh turn through start → block → complete, capturing
        // the deltas each ingest_line call returns.
        let started = t.ingest_line(&user_line(completed_turns));
        let blocked = t.ingest_line(&tool_result_line(1024));
        let completed = t.ingest_line(result_line());

        let started_id = match started.as_slice() {
            [TurnDelta::TurnStarted { turn }] => turn.id.clone(),
            other => panic!("expected a single TurnStarted delta, got {other:?}"),
        };
        let blocked_id = match blocked.as_slice() {
            [TurnDelta::BlockAppended { turn_id, .. }] => turn_id.clone(),
            other => panic!("expected a single BlockAppended delta, got {other:?}"),
        };
        let completed_id = match completed.as_slice() {
            [TurnDelta::TurnCompleted { turn_id, .. }] => turn_id.clone(),
            other => panic!("expected a single TurnCompleted delta, got {other:?}"),
        };
        assert_eq!(
            started_id, blocked_id,
            "the block must land on the turn that was just started"
        );
        assert_eq!(
            blocked_id, completed_id,
            "the completion must land on the same turn that was started and blocked"
        );

        let snap = t.snapshot();
        let last = snap.last().expect("transcript must not be empty");
        assert!(
            last.is_complete,
            "the freshly driven turn must have completed"
        );
        assert_eq!(
            last.id, started_id,
            "the in-flight turn must never be evicted mid-turn by a trim triggered by earlier ingests"
        );
        assert!(
            last.blocks.iter().any(
                |b| matches!(b, TurnBlock::ToolResult { content, .. } if content.len() == 1024)
            ),
            "the block appended to the live turn must survive: {:?}",
            last.blocks
        );
    }

    #[test]
    fn first_user_input_survives_trimming() {
        let mut t = SessionTranscript::new();
        let total = RETAINED_TURNS + 50;
        for i in 0..total {
            t.ingest_line(&user_line(i));
            t.ingest_line(result_line());
        }

        assert_eq!(
            t.first_user_input(),
            Some("prompt 0"),
            "first_user_input must survive trimming even though the first turn is long gone"
        );
        assert_ne!(
            t.snapshot()[0].user_input,
            "prompt 0",
            "sanity check: the oldest surviving turn really has been trimmed away"
        );
    }

    #[test]
    fn transcript_from_jsonl_rebases_first_user_input_to_the_oldest_retained_turn() {
        // Same fixture + max_turns as `truncate_keeps_last_n_turns`, which
        // proves the surviving turn's user_input is "list the file".
        // first_user_input() must rebase to match — preserving today's
        // resume-summary behavior (which reads turns.first()) exactly, NOT
        // the true first prompt of the whole session if that was trimmed away.
        let t = transcript_from_jsonl(SCROLLBACK, 1);
        assert_eq!(
            t.first_user_input(),
            Some("list the file"),
            "first_user_input must rebase to the oldest SURVIVING turn after load-time truncation"
        );
    }

    #[test]
    fn truncate_to_last_updates_byte_accounting() {
        let mut t = SessionTranscript::new();
        for i in 0..10 {
            t.ingest_line(&user_line(i));
            if i % 3 == 0 {
                t.ingest_line(&tool_result_line(50_000));
            } else {
                t.ingest_line(&tool_result_line(500));
            }
            t.ingest_line(result_line());
        }

        t.truncate_to_last(4);

        assert_eq!(t.snapshot().len(), 4);
        assert_eq!(
            t.byte_len(),
            recount_bytes(&t),
            "byte_len() must be updated to reflect only the surviving turns after truncate_to_last"
        );
    }

    #[test]
    fn recent_turns_returns_the_newest_and_never_more_than_asked() {
        let mut t = SessionTranscript::new();
        for i in 0..5 {
            t.ingest_line(&user_line(i));
            t.ingest_line(result_line());
        }
        let snap = t.snapshot();

        let last_two = t.recent_turns(2);
        assert_eq!(last_two.len(), 2);
        assert_eq!(
            last_two,
            snap[snap.len() - 2..],
            "recent_turns(2) must be the last two turns, newest last, same order as snapshot()"
        );

        assert_eq!(
            t.recent_turns(0).len(),
            0,
            "recent_turns(0) must return an empty vec"
        );

        let all = t.recent_turns(100);
        assert_eq!(
            all.len(),
            5,
            "asking for more turns than exist must return everything, not panic"
        );
        assert_eq!(all, snap);
    }

    // ── replay frames the CLI writes for its own commands ─────────────────────

    fn user_event(content: serde_json::Value) -> String {
        serde_json::json!({"type": "user", "isReplay": true, "message": {"role": "user", "content": content}}).to_string()
    }

    fn assistant_event(text: &str) -> String {
        serde_json::json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}).to_string()
    }

    const PHANTOM: &str = "<new-wrapper>whatever</new-wrapper>";

    #[test]
    fn the_clis_own_command_replays_make_no_turn_whatever_wording_they_carry() {
        for text in [
            "<local-command-stdout>Switched the model → sonnet</local-command-stdout>",
            "<local-command-stdout>Set model to `sonnet (claude-sonnet-5-5)`</local-command-stdout>",
            "<local-command-stdout>Effort set to high</local-command-stdout>",
            "<local-command-stderr>Error: no such model</local-command-stderr>",
            "<local-command-caveat>Caveat: the messages below were generated by the user.</local-command-caveat>",
            "<local-command-some-future-kind>anything at all</local-command-some-future-kind>",
            "\n\n  <local-command-stdout>after leading blank space</local-command-stdout>",
            "<command-name>/model</command-name>\n            <command-message>model</command-message>\n            <command-args>opus</command-args>",
            "<command-name>/effort</command-name>",
            "<command-message>effort</command-message>",
            "<command-args>high</command-args>",
        ] {
            // Never a prompt, whatever shape the content has; and a lone line
            // makes no turn (a command line waits for output, output with no
            // command line or written message names nothing).
            for content in [
                serde_json::json!(text),
                serde_json::json!([{"type": "text", "text": text}]),
            ] {
                let line = user_event(content);
                assert!(
                    !matches!(parse_line(&line), Some(ParsedLine::UserPrompt { .. })),
                    "{text:?}"
                );
                let mut t = SessionTranscript::new();
                t.set_live(false);
                assert!(t.ingest_line(&line).is_empty(), "{text:?}");
                assert_eq!(t.turn_count(), 0, "{text:?}");
            }
        }
    }

    #[test]
    fn a_real_prompt_that_only_mentions_such_a_tag_is_still_a_prompt() {
        for text in [
            "why does <local-command-stdout> show up in my transcript?",
            "what does <command-name> mean here",
            "ok, now run /model and tell me about <command-args>",
        ] {
            assert!(
                matches!(
                    parse_line(&user_event(serde_json::json!(text))),
                    Some(ParsedLine::UserPrompt { .. })
                ),
                "{text:?} is something the user typed"
            );
        }
    }

    #[test]
    fn a_wrapped_prompt_that_was_never_answered_is_dropped_once_the_next_prompt_arrives() {
        let mut t = SessionTranscript::new();
        let started = t.ingest_line(&user_event(serde_json::json!(PHANTOM)));
        let phantom_id = match &started[..] {
            [TurnDelta::TurnStarted { turn }] => turn.id.clone(),
            other => panic!("a prompt opens a turn: {other:?}"),
        };

        let replaced = t.ingest_line(&user_event(serde_json::json!("hi")));
        t.ingest_line(&assistant_event("hello"));
        t.ingest_line(result_line());

        let turns = t.snapshot();
        assert_eq!(turns.len(), 1, "only the real prompt is a turn: {turns:?}");
        assert_eq!(turns[0].user_input, "hi");
        assert!(turns[0].is_complete);
        assert_eq!(t.prompt_count(), 1, "the phantom never counted as a prompt");
        assert!(
            replaced.iter().any(
                |d| matches!(d, TurnDelta::TurnErrored { turn_id, .. } if *turn_id == phantom_id)
            ),
            "a client that already saw the phantom's TurnStarted is told to close it: {replaced:?}"
        );
        assert!(
            replaced
                .iter()
                .any(|d| matches!(d, TurnDelta::TurnStarted { turn } if turn.user_input == "hi")),
            "{replaced:?}"
        );
    }

    /// The `TurnErrored` deltas among `deltas`, as `(turn_id, discarded)`.
    fn errored(deltas: &[TurnDelta]) -> Vec<(String, bool)> {
        deltas
            .iter()
            .filter_map(|d| match d {
                TurnDelta::TurnErrored {
                    turn_id, discarded, ..
                } => Some((turn_id.clone(), *discarded)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_delta_that_drops_a_phantom_says_it_was_discarded_so_it_is_not_mistaken_for_a_turn_end() {
        let mut t = SessionTranscript::new();
        let started = t.ingest_line(&user_event(serde_json::json!(PHANTOM)));
        let phantom_id = match &started[..] {
            [TurnDelta::TurnStarted { turn }] => turn.id.clone(),
            other => panic!("a prompt opens a turn: {other:?}"),
        };

        let replaced = t.ingest_line(&user_event(serde_json::json!("hi")));

        assert_eq!(
            errored(&replaced),
            [(phantom_id, true)],
            "the phantom is closed for the clients that saw it start, and marked as never having been a turn"
        );
    }

    #[test]
    fn a_turn_aborted_by_a_crash_is_an_ended_turn_not_a_discard() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_event(serde_json::json!("do a thing")));

        let delta = t
            .mark_current_errored("child crashed")
            .expect("there was an open turn");

        assert_eq!(
            errored(&[delta])
                .iter()
                .map(|(_, discarded)| *discarded)
                .collect::<Vec<_>>(),
            [false]
        );
    }

    #[test]
    fn whether_an_errored_turn_was_discarded_is_not_on_the_wire() {
        let ended = TurnDelta::TurnErrored {
            turn_id: "t0".into(),
            message: "x".into(),
            discarded: false,
        };
        let dropped = TurnDelta::TurnErrored {
            turn_id: "t1".into(),
            message: "y".into(),
            discarded: true,
        };

        for delta in [&ended, &dropped] {
            let json = serde_json::to_value(delta).unwrap();
            assert_eq!(json["delta"], "turn_errored");
            assert!(
                json.get("discarded").is_none(),
                "no new key for the clients to trip over: {json}"
            );
            assert_eq!(
                json.as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>(),
                ["delta", "message", "turn_id"]
                    .map(String::from)
                    .into_iter()
                    .collect(),
                "the same keys as before the flag existed"
            );
        }
        let back: TurnDelta =
            serde_json::from_value(serde_json::to_value(&ended).unwrap()).unwrap();
        assert_eq!(back, ended, "an ordinary errored turn still round-trips");
    }

    #[test]
    fn a_note_made_while_a_phantom_was_the_last_turn_leads_the_real_turn() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_event(serde_json::json!(PHANTOM)));
        t.add_note(TurnBlock::Note {
            note_kind: NoteKind::ModelChanged,
            text: "Model changed to Opus (from Sonnet) by you.".into(),
            ts: chrono::Utc::now(),
            visual: None,
        });

        t.ingest_line(&user_event(serde_json::json!("hi")));

        let turns = t.snapshot();
        assert_eq!(turns.len(), 1);
        assert!(
            matches!(turns[0].blocks.first(), Some(TurnBlock::Note { text, .. }) if text.starts_with("Model changed")),
            "the note did not vanish with the phantom: {:?}",
            turns[0].blocks
        );
        assert_eq!(turns[0].user_input, "hi");
    }

    #[test]
    fn a_real_unanswered_prompt_is_never_dropped() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_event(serde_json::json!("hello")));
        t.ingest_line(&user_event(serde_json::json!("hello? anyone?")));

        let turns = t.snapshot();
        assert_eq!(
            turns
                .iter()
                .map(|t| t.user_input.as_str())
                .collect::<Vec<_>>(),
            ["hello", "hello? anyone?"]
        );
        assert_eq!(t.prompt_count(), 2);
    }

    #[test]
    fn a_wrapped_prompt_that_got_an_answer_is_a_real_turn() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_event(serde_json::json!("<tag>pasted xml</tag>")));
        t.ingest_line(&assistant_event("I see the tag"));
        t.ingest_line(&user_event(serde_json::json!("next")));

        assert_eq!(t.turn_count(), 2);
        assert_eq!(t.prompt_count(), 2);
    }

    #[test]
    fn a_wrapped_prompt_is_kept_until_something_follows_it() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_event(serde_json::json!(PHANTOM)));

        assert_eq!(t.turn_count(), 1, "it may still be answered");
        assert_eq!(t.prompt_count(), 1);
    }

    #[test]
    fn a_stored_session_drops_the_same_phantom() {
        let jsonl = [
            user_event(serde_json::json!(PHANTOM)),
            user_event(serde_json::json!("hi")),
            assistant_event("hello"),
        ]
        .join("\n");

        let t = transcript_from_jsonl(&jsonl, 100);

        assert_eq!(t.turn_count(), 1);
        assert_eq!(t.prompt_count(), 1);
        assert_eq!(t.snapshot()[0].user_input, "hi");
    }

    // ── TF1: wire enrichment (ids, times, targets, subagent tags) ───────────────

    const SUBAGENT: &str = include_str!("testdata/stream_subagent.jsonl");
    const THINKING_BETWEEN_CALLS: &str =
        include_str!("testdata/stream_thinking_between_calls.jsonl");

    fn utc(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .expect("test timestamp")
            .with_timezone(&chrono::Utc)
    }

    /// The blocks of the transcript's only turn, minus the end-of-turn summary.
    fn only_turn_blocks(t: &SessionTranscript) -> Vec<TurnBlock> {
        let turns = t.snapshot();
        assert_eq!(turns.len(), 1, "expected exactly one turn");
        turns[0]
            .blocks
            .iter()
            .filter(|b| !matches!(b, TurnBlock::ResultSummary { .. }))
            .cloned()
            .collect()
    }

    fn call_parts(b: &TurnBlock) -> (&str, Option<&str>, Option<&str>, Option<&str>) {
        match b {
            TurnBlock::ToolCall {
                tool_name,
                tool_use_id,
                target,
                parent_tool_use_id,
                ..
            } => (
                tool_name,
                tool_use_id.as_deref(),
                target.as_deref(),
                parent_tool_use_id.as_deref(),
            ),
            other => panic!("expected ToolCall, got {other:?}"),
        }
    }

    fn result_parts(b: &TurnBlock) -> (&str, Option<&str>, Option<&str>) {
        match b {
            TurnBlock::ToolResult {
                content,
                tool_use_id,
                parent_tool_use_id,
                ..
            } => (
                content,
                tool_use_id.as_deref(),
                parent_tool_use_id.as_deref(),
            ),
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    fn parent_of(b: &TurnBlock) -> Option<&str> {
        match b {
            TurnBlock::Text {
                parent_tool_use_id, ..
            }
            | TurnBlock::ToolCall {
                parent_tool_use_id, ..
            }
            | TurnBlock::ToolResult {
                parent_tool_use_id, ..
            } => parent_tool_use_id.as_deref(),
            other => panic!("block carries no parent: {other:?}"),
        }
    }

    fn ts_of(b: &TurnBlock) -> Option<chrono::DateTime<chrono::Utc>> {
        match b {
            TurnBlock::ToolCall { ts, .. } | TurnBlock::ToolResult { ts, .. } => *ts,
            other => panic!("block carries no ts: {other:?}"),
        }
    }

    fn first_call(blocks: &[TurnBlock]) -> &TurnBlock {
        blocks
            .iter()
            .find(|b| matches!(b, TurnBlock::ToolCall { .. }))
            .expect("a tool call")
    }

    fn first_result(blocks: &[TurnBlock]) -> &TurnBlock {
        blocks
            .iter()
            .find(|b| matches!(b, TurnBlock::ToolResult { .. }))
            .expect("a tool result")
    }

    /// A turn opened by a prompt, ready for further lines.
    fn transcript_with_open_turn() -> SessionTranscript {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_line(0));
        t
    }

    #[test]
    fn a_call_and_its_result_share_the_cli_tool_use_id() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, TOOL_SUCCESS);
        let blocks = only_turn_blocks(&t);

        let (name, call_id, _, _) = call_parts(first_call(&blocks));
        let (_, result_id, _) = result_parts(first_result(&blocks));

        assert_eq!(name, "Bash");
        assert_eq!(call_id, Some("toolu_011LGjEjhLiT5jVof1o2zFHU"));
        assert_eq!(result_id, Some("toolu_011LGjEjhLiT5jVof1o2zFHU"));
    }

    #[test]
    fn a_result_takes_the_timestamp_of_the_line_that_carried_it() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, TOOL_SUCCESS);
        let blocks = only_turn_blocks(&t);

        assert_eq!(
            ts_of(first_result(&blocks)),
            Some(utc("2026-05-30T22:38:55.755Z"))
        );
    }

    #[test]
    fn a_call_from_a_line_without_a_timestamp_has_no_time_unless_the_transcript_is_live() {
        // Live `assistant` lines carry no timestamp.
        let mut replay = SessionTranscript::new();
        assert!(!replay.is_live(), "a new transcript is not live");
        ingest_all(&mut replay, TOOL_SUCCESS);
        assert_eq!(ts_of(first_call(&only_turn_blocks(&replay))), None);

        let mut live = SessionTranscript::new();
        live.set_live(true);
        assert!(live.is_live());
        let before = chrono::Utc::now();
        ingest_all(&mut live, TOOL_SUCCESS);
        let after = chrono::Utc::now();
        let blocks = only_turn_blocks(&live);

        let call_ts = ts_of(first_call(&blocks)).expect("a live call is stamped with receive time");
        assert!(
            before <= call_ts && call_ts <= after,
            "{call_ts} not within {before}..{after}"
        );
        // A line that has its own timestamp keeps it, live or not.
        assert_eq!(
            ts_of(first_result(&blocks)),
            Some(utc("2026-05-30T22:38:55.755Z"))
        );
    }

    #[test]
    fn a_replayed_session_gets_times_from_its_lines_and_never_invents_one() {
        let t = transcript_from_jsonl(SCROLLBACK, 30);
        assert!(!t.is_live(), "a stored session is a replay");

        let turns = t.snapshot();
        let blocks = &turns[1].blocks;
        assert_eq!(ts_of(first_call(blocks)), Some(utc("2026-05-30T20:01:01Z")));
        assert_eq!(
            ts_of(first_result(blocks)),
            Some(utc("2026-05-30T20:01:02Z"))
        );

        // Every time on the wire is one that is present in the source lines.
        let source: Vec<chrono::DateTime<chrono::Utc>> = SCROLLBACK
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v.get("timestamp")?.as_str().map(utc))
            .collect();
        let mut stamped = 0;
        for turn in &turns {
            for b in &turn.blocks {
                if let TurnBlock::ToolCall { ts, .. } | TurnBlock::ToolResult { ts, .. } = b {
                    stamped += 1;
                    let ts = ts.expect("every line in this session has a timestamp");
                    assert!(source.contains(&ts), "{ts} is not a source-line time");
                }
            }
        }
        assert_eq!(stamped, 2, "the call and its result");
    }

    #[test]
    fn a_replayed_line_without_a_timestamp_stays_untimed() {
        let jsonl = [
            r#"{"type":"user","message":{"role":"user","content":"go"},"timestamp":"2026-05-30T20:00:00.000Z"}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash","id":"toolu_x","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"a","is_error":false,"tool_use_id":"toolu_x"}]}}"#,
        ]
        .join("\n");

        let t = transcript_from_jsonl(&jsonl, 30);
        let blocks = only_turn_blocks(&t);

        assert_eq!(ts_of(first_call(&blocks)), None);
        assert_eq!(ts_of(first_result(&blocks)), None);
        assert!(!t.is_live());
    }

    #[test]
    fn an_empty_successful_result_is_kept_with_its_id() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"","is_error":false,"tool_use_id":"toolu_quiet"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks, .. }) => {
                assert_eq!(blocks.len(), 1);
                match &blocks[0] {
                    TurnBlock::ToolResult {
                        content,
                        is_error,
                        tool_use_id,
                        ..
                    } => {
                        assert_eq!(content, "");
                        assert!(!is_error);
                        assert_eq!(tool_use_id.as_deref(), Some("toolu_quiet"));
                    }
                    other => panic!("expected ToolResult, got {other:?}"),
                }
            }
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_successful_result_reaches_the_transcript() {
        let mut t = transcript_with_open_turn();
        t.ingest_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"","is_error":false,"tool_use_id":"toolu_quiet"}]}}"#);

        let blocks = &t.snapshot()[0].blocks;
        let (content, id, _) = result_parts(first_result(blocks));
        assert_eq!(content, "");
        assert_eq!(id, Some("toolu_quiet"));
    }

    #[test]
    fn the_answer_questions_error_is_still_suppressed_next_to_a_kept_empty_result() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Answer questions?","is_error":true,"tool_use_id":"toolu_ask"},{"type":"tool_result","content":"","is_error":false,"tool_use_id":"toolu_quiet"}]}}"#;
        match parse_line(line) {
            Some(ParsedLine::Blocks { blocks, .. }) => {
                assert_eq!(blocks.len(), 1, "only the quiet success survives");
                assert_eq!(result_parts(&blocks[0]).1, Some("toolu_quiet"));
            }
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    // ── subagent traffic ─────────────────────────────────────────────────────────

    #[test]
    fn subagent_traffic_is_tagged_with_its_agent_call_and_the_main_agents_is_not() {
        // stream_subagent.jsonl is SYNTHETIC (hand-written to the shape the CLI
        // is believed to emit; JSONL has no comments, so it is flagged here).
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, SUBAGENT);
        let blocks = only_turn_blocks(&t);
        const AGENT: Option<&str> = Some("toolu_agent1");

        assert_eq!(blocks.len(), 10, "{blocks:#?}");

        // Main agent: prose, the Agent call.
        assert!(
            matches!(&blocks[0], TurnBlock::Text { text, .. } if text == "Delegating the survey.")
        );
        assert_eq!(parent_of(&blocks[0]), None);
        assert_eq!(call_parts(&blocks[1]), ("Agent", AGENT, None, None));

        // Subagent: text, Read call, its result.
        assert!(
            matches!(&blocks[2], TurnBlock::Text { text, .. } if text == "Reading the config.")
        );
        assert_eq!(parent_of(&blocks[2]), AGENT);
        assert_eq!(
            call_parts(&blocks[3]),
            (
                "Read",
                Some("toolu_sub_read"),
                Some("/repo/src/config.rs"),
                AGENT
            )
        );
        assert_eq!(
            result_parts(&blocks[4]),
            ("fn config() {}", Some("toolu_sub_read"), AGENT)
        );

        // Subagent: text, Bash call, its quiet (empty) result.
        assert!(matches!(&blocks[5], TurnBlock::Text { text, .. } if text == "Staging the notes."));
        assert_eq!(parent_of(&blocks[5]), AGENT);
        assert_eq!(
            call_parts(&blocks[6]),
            ("Bash", Some("toolu_sub_bash"), None, AGENT)
        );
        assert_eq!(
            result_parts(&blocks[7]),
            ("", Some("toolu_sub_bash"), AGENT)
        );

        // The Agent call's own result and the main agent's closing prose.
        assert_eq!(
            result_parts(&blocks[8]),
            (
                "The config is one small function.",
                Some("toolu_agent1"),
                None
            )
        );
        assert!(
            matches!(&blocks[9], TurnBlock::Text { text, .. } if text.starts_with("The subagent found"))
        );
        assert_eq!(parent_of(&blocks[9]), None);
    }

    #[test]
    fn subagent_results_carry_the_times_of_their_lines() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, SUBAGENT);
        let blocks = only_turn_blocks(&t);

        assert_eq!(ts_of(&blocks[4]), Some(utc("2026-06-01T10:00:05Z")));
        assert_eq!(ts_of(&blocks[7]), Some(utc("2026-06-01T10:00:08Z")));
        assert_eq!(ts_of(&blocks[8]), Some(utc("2026-06-01T10:00:09Z")));
    }

    #[test]
    fn a_subagent_prompt_opens_no_turn_and_the_fixture_makes_one_turn() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, SUBAGENT);

        assert_eq!(t.turn_count(), 1);
        assert_eq!(t.prompt_count(), 1);
        assert_eq!(
            t.snapshot()[0].user_input,
            "Survey the config and tell me what you find."
        );
        assert!(t.snapshot()[0].is_complete);
    }

    #[test]
    fn a_sidechain_prompt_alone_opens_no_turn() {
        let mut t = SessionTranscript::new();
        t.ingest_line(r#"{"type":"user","message":{"role":"user","content":"Do X."},"isSidechain":true,"parent_tool_use_id":"toolu_agent1"}"#);

        assert_eq!(t.turn_count(), 0);
        assert_eq!(t.prompt_count(), 0);
    }

    #[test]
    fn a_sidechain_text_array_prompt_is_dropped() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Do X."}]},"isSidechain":true,"parent_tool_use_id":"toolu_agent1"}"#;
        assert_eq!(parse_line(line), None);
    }

    #[test]
    fn a_sidechain_user_event_mixing_text_and_tool_results_is_dropped() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"out","is_error":false,"tool_use_id":"toolu_s"},{"type":"text","text":"and a prompt"}]},"isSidechain":true,"parent_tool_use_id":"toolu_agent1"}"#;
        assert_eq!(parse_line(line), None);
    }

    #[test]
    fn a_sidechain_event_with_no_parent_id_is_tagged_with_the_unknown_marker() {
        let mut t = transcript_with_open_turn();
        t.ingest_line(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"sub says"},{"type":"tool_use","id":"toolu_s1","name":"Bash","input":{"command":"ls"}}]},"isSidechain":true}"#);
        t.ingest_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"out","is_error":false,"tool_use_id":"toolu_s1"}]},"isSidechain":true}"#);

        let blocks = &t.snapshot()[0].blocks;
        assert_eq!(blocks.len(), 3);
        for b in blocks {
            assert_eq!(parent_of(b), Some("?"), "{b:?}");
        }
        assert_eq!(UNKNOWN_PARENT, "?");
    }

    #[test]
    fn a_non_sidechain_result_that_names_a_parent_is_tagged() {
        let mut t = transcript_with_open_turn();
        t.ingest_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"out","is_error":false,"tool_use_id":"toolu_s1"}]},"parent_tool_use_id":"toolu_agent1"}"#);

        let blocks = &t.snapshot()[0].blocks;
        assert_eq!(
            result_parts(&blocks[0]),
            ("out", Some("toolu_s1"), Some("toolu_agent1"))
        );
    }

    #[test]
    fn a_null_parent_and_no_sidechain_flag_is_the_main_agent() {
        let mut t = transcript_with_open_turn();
        t.ingest_line(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"mine"}]},"parent_tool_use_id":null,"isSidechain":false}"#);

        assert_eq!(parent_of(&t.snapshot()[0].blocks[0]), None);
    }

    // ── thinking between calls ───────────────────────────────────────────────────

    #[test]
    fn two_calls_separated_only_by_thinking_end_up_adjacent() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, THINKING_BETWEEN_CALLS);
        let blocks = only_turn_blocks(&t);

        let call_positions: Vec<usize> = blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(b, TurnBlock::ToolCall { .. }))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(call_positions.len(), 2);
        assert_eq!(
            call_positions[1],
            call_positions[0] + 1,
            "no block (thinking is dropped) sits between the calls: {blocks:#?}"
        );
        assert_eq!(
            call_parts(&blocks[call_positions[0]]).1,
            Some("toolu_first")
        );
        assert_eq!(
            call_parts(&blocks[call_positions[1]]).1,
            Some("toolu_second")
        );
        assert!(
            blocks.iter().all(|b| !matches!(b, TurnBlock::Note { .. })),
            "thinking must not surface as another kind of block"
        );
    }

    // ── target ───────────────────────────────────────────────────────────────────

    fn call_target(tool: &str, input: &str) -> Option<String> {
        let line = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"toolu_t","name":"{tool}","input":{input}}}]}}}}"#
        );
        match parse_line(&line) {
            Some(ParsedLine::Blocks { blocks, .. }) => match &blocks[0] {
                TurnBlock::ToolCall { target, .. } => target.clone(),
                other => panic!("expected ToolCall, got {other:?}"),
            },
            other => panic!("expected Blocks, got {other:?}"),
        }
    }

    #[test]
    fn file_tools_report_the_full_path_they_work_on() {
        for tool in ["Read", "Write", "Edit", "MultiEdit"] {
            assert_eq!(
                call_target(tool, r#"{"file_path":"/repo/deep/dir/file.rs"}"#).as_deref(),
                Some("/repo/deep/dir/file.rs"),
                "{tool}"
            );
        }
        assert_eq!(
            call_target("NotebookEdit", r#"{"notebook_path":"/repo/nb/run.ipynb"}"#).as_deref(),
            Some("/repo/nb/run.ipynb")
        );
    }

    #[test]
    fn tools_that_are_not_file_tools_report_no_target() {
        assert_eq!(call_target("Bash", r#"{"command":"ls"}"#), None);
        assert_eq!(
            call_target("Bash", r#"{"command":"ls","file_path":"/x"}"#),
            None
        );
        assert_eq!(
            call_target("Grep", r#"{"pattern":"x","path":"/repo"}"#),
            None
        );
        assert_eq!(call_target("Read", r#"{}"#), None);
    }

    // ── serde: additive, optional fields ─────────────────────────────────────────

    fn fully_tagged_blocks() -> Vec<TurnBlock> {
        let ts = Some(utc("2026-06-01T10:00:05.250Z"));
        vec![
            TurnBlock::Text {
                text: "hi".into(),
                parent_tool_use_id: Some("toolu_agent1".into()),
            },
            TurnBlock::ToolCall {
                tool_name: "Read".into(),
                input_summary: "a.rs".into(),
                input_full: "{}".into(),
                tool_use_id: Some("toolu_c".into()),
                target: Some("/repo/a.rs".into()),
                ts,
                parent_tool_use_id: Some("toolu_agent1".into()),
            },
            TurnBlock::ToolResult {
                content: "out".into(),
                is_error: true,
                tool_use_id: Some("toolu_c".into()),
                ts,
                parent_tool_use_id: Some("?".into()),
            },
        ]
    }

    #[test]
    fn enriched_blocks_round_trip_through_json() {
        for block in fully_tagged_blocks() {
            let json = serde_json::to_string(&block).unwrap();
            let back: TurnBlock = serde_json::from_str(&json).unwrap();
            assert_eq!(back, block, "{json}");
        }
    }

    #[test]
    fn enriched_blocks_use_the_documented_key_names() {
        let blocks = fully_tagged_blocks();
        let call = serde_json::to_value(&blocks[1]).unwrap();
        assert_eq!(call["tool_use_id"], "toolu_c");
        assert_eq!(call["target"], "/repo/a.rs");
        assert_eq!(call["parent_tool_use_id"], "toolu_agent1");
        let ts = call["ts"].as_str().expect("ts is an RFC 3339 string");
        assert_eq!(utc(ts), utc("2026-06-01T10:00:05.250Z"));

        let result = serde_json::to_value(&blocks[2]).unwrap();
        assert_eq!(result["tool_use_id"], "toolu_c");
        assert!(result["ts"].is_string());
        assert_eq!(result["parent_tool_use_id"], "?");

        let text = serde_json::to_value(&blocks[0]).unwrap();
        assert_eq!(text["parent_tool_use_id"], "toolu_agent1");
    }

    #[test]
    fn blocks_from_before_the_enrichment_still_deserialize_with_the_new_fields_unset() {
        let call: TurnBlock = serde_json::from_str(
            r#"{"kind":"tool_call","tool_name":"Bash","input_summary":"ls","input_full":"{}"}"#,
        )
        .unwrap();
        assert_eq!(
            call,
            TurnBlock::ToolCall {
                tool_name: "Bash".into(),
                input_summary: "ls".into(),
                input_full: "{}".into(),
                tool_use_id: None,
                target: None,
                ts: None,
                parent_tool_use_id: None,
            }
        );

        let result: TurnBlock =
            serde_json::from_str(r#"{"kind":"tool_result","content":"x","is_error":false}"#)
                .unwrap();
        assert_eq!(
            result,
            TurnBlock::ToolResult {
                content: "x".into(),
                is_error: false,
                tool_use_id: None,
                ts: None,
                parent_tool_use_id: None,
            }
        );

        let text: TurnBlock = serde_json::from_str(r#"{"kind":"text","text":"x"}"#).unwrap();
        assert_eq!(text, TurnBlock::text("x"));
    }

    #[test]
    fn untagged_blocks_serialize_with_exactly_the_pre_enrichment_keys() {
        fn keys(b: &TurnBlock) -> Vec<String> {
            let mut k: Vec<String> = serde_json::to_value(b)
                .unwrap()
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            k.sort();
            k
        }
        let call = TurnBlock::ToolCall {
            tool_name: "Bash".into(),
            input_summary: "ls".into(),
            input_full: "{}".into(),
            tool_use_id: None,
            target: None,
            ts: None,
            parent_tool_use_id: None,
        };
        let result = TurnBlock::ToolResult {
            content: "x".into(),
            is_error: false,
            tool_use_id: None,
            ts: None,
            parent_tool_use_id: None,
        };

        assert_eq!(
            keys(&call),
            ["input_full", "input_summary", "kind", "tool_name"]
        );
        assert_eq!(keys(&result), ["content", "is_error", "kind"]);
        assert_eq!(keys(&TurnBlock::text("x")), ["kind", "text"]);
    }

    // ── byte accounting of the new fields ────────────────────────────────────────

    fn call_line(extra: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use",{extra}"name":"Bash","input":{{"command":"same"}}}}]}}}}"#
        )
    }

    fn retained_after(setup: impl FnOnce(&mut SessionTranscript), line: &str) -> usize {
        let mut t = transcript_with_open_turn();
        setup(&mut t);
        let before = t.byte_len();
        t.ingest_line(line);
        t.byte_len() - before
    }

    #[test]
    fn identity_time_and_parentage_all_count_toward_retained_bytes() {
        let plain = retained_after(|_| {}, &call_line(""));
        let with_id = retained_after(|_| {}, &call_line(r#""id":"toolu_0123456789","#));
        assert!(
            with_id > plain,
            "tool_use_id must be counted: {with_id} vs {plain}"
        );

        let live = retained_after(|t| t.set_live(true), &call_line(""));
        assert!(
            live > plain,
            "a stamped ts must be counted: {live} vs {plain}"
        );

        let sidechain = retained_after(
            |_| {},
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"same"}}]},"parent_tool_use_id":"toolu_agent_long_id"}"#,
        );
        assert!(
            sidechain > plain,
            "parent id must be counted: {sidechain} vs {plain}"
        );
    }

    #[test]
    fn a_target_counts_toward_retained_bytes() {
        let call = |target: Option<&str>| TurnBlock::ToolCall {
            tool_name: "Read".into(),
            input_summary: "a.rs".into(),
            input_full: "{}".into(),
            tool_use_id: None,
            target: target.map(str::to_string),
            ts: None,
            parent_tool_use_id: None,
        };
        assert!(block_bytes(&call(Some("/a/long/path/to/a.rs"))) > block_bytes(&call(None)));
    }

    #[test]
    fn a_live_echo_is_the_users_turn_the_moment_it_is_ingested_whatever_its_shape() {
        // The reader used to take an injected-context origin back after the
        // turn was made, so a snapshot in between showed a typed message as a
        // marker. An `isReplay` line is judged as the turn is made.
        let shapes = [
            "This session is being continued from a previous conversation that ran out of context.",
            "Base directory for this skill: /x/.claude/skills/demo\n\nbody",
            "Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/x.sock\" from-name=\"Claudia\" from-mode=\"bypass\">\nhi\n</cross-session-message>",
        ];
        for text in shapes {
            let mut t = SessionTranscript::new();
            t.set_live(true);
            let line = serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": text},
                "isReplay": true,
            })
            .to_string();
            ingest_all(&mut t, &line);
            let turns = t.snapshot();
            assert_eq!(turns.len(), 1, "{text}");
            assert_eq!(turns[0].origin, None, "{text}");
            assert_eq!(turns[0].user_input, text);
            assert_eq!(t.prompt_count(), 1, "{text}");
            assert_eq!(t.first_user_input(), Some(text), "{text}");
        }
    }

    #[test]
    fn a_live_line_that_is_not_an_echo_keeps_the_shape_it_reads_as() {
        let mut t = SessionTranscript::new();
        t.set_live(true);
        let line = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "This session is being continued from a previous conversation that ran out of context."},
        })
        .to_string();
        ingest_all(&mut t, &line);
        let turns = t.snapshot();
        assert!(matches!(
            turns[0].origin,
            Some(TurnOrigin::InjectedContext { .. })
        ));
    }

    #[test]
    fn retained_bytes_still_match_a_full_recount_with_the_new_fields_present() {
        let mut t = SessionTranscript::new();
        t.set_live(true);
        ingest_all(&mut t, SUBAGENT);
        ingest_all(&mut t, THINKING_BETWEEN_CALLS);
        ingest_all(&mut t, TOOL_SUCCESS);
        // Make sure the interesting fields really are on the wire here.
        let tagged = t
            .snapshot()
            .iter()
            .flat_map(|turn| turn.blocks.clone())
            .any(|b| {
                matches!(
                    &b,
                    TurnBlock::ToolCall {
                        target: Some(_),
                        ts: Some(_),
                        parent_tool_use_id: Some(_),
                        tool_use_id: Some(_),
                        ..
                    }
                )
            });
        assert!(tagged);

        assert_eq!(t.byte_len(), recount_bytes(&t));
    }
    // ── background-task events ──────────────────────────────────────────────

    use crate::ipc::protocol::{TaskKind, TaskMeta, TaskStatus};
    use crate::ipc::tasks::{
        LevelTask, RawTaskStatus, TaskEvent, TaskEventKind, TaskRegistry, TaskStarted, TaskUsage,
    };

    const TASK_EVENTS: &str = include_str!("testdata/tasks-events.jsonl");
    const TASK_MALFORMED: &str = include_str!("testdata/tasks-malformed.jsonl");
    const TASK_SESSION: &str = include_str!("testdata/tasks-session.jsonl");

    fn fixture_line(content: &str, n: usize) -> &str {
        content
            .lines()
            .nth(n)
            .unwrap_or_else(|| panic!("fixture has no line {n}"))
    }

    fn task_event_at(n: usize) -> TaskEvent {
        match parse_line(fixture_line(TASK_EVENTS, n)) {
            Some(ParsedLine::Task(event)) => event,
            other => panic!("tasks-events.jsonl line {n} should be a task event, got {other:?}"),
        }
    }

    /// A line the CLI emits about its background tasks, found without the parser.
    fn is_task_line(line: &str) -> bool {
        line.contains(r#""subtype":"task_"#)
            || line.contains(r#""subtype":"background_tasks_changed""#)
    }

    #[test]
    fn every_line_of_the_task_event_fixture_parses_to_a_task_event() {
        let lines = TASK_EVENTS.lines().filter(|l| !l.trim().is_empty()).count();
        assert_eq!(lines, 17);
        for n in 0..lines {
            task_event_at(n);
        }
    }

    #[test]
    fn the_fixture_covers_all_five_subtypes() {
        let mut seen = std::collections::HashSet::new();
        for n in 0..17 {
            seen.insert(match task_event_at(n).kind {
                TaskEventKind::Started(_) => "started",
                TaskEventKind::Progress(_) => "progress",
                TaskEventKind::Updated(_) => "updated",
                TaskEventKind::Notification(_) => "notification",
                TaskEventKind::LevelChanged(_) => "level",
            });
        }
        assert_eq!(seen.len(), 5, "{seen:?}");
    }

    #[test]
    fn task_started_parses_with_its_fields() {
        let e = task_event_at(0);
        assert_eq!(e.session_id.as_deref(), Some("tsk-0001"));
        assert_eq!(
            e.kind,
            TaskEventKind::Started(TaskStarted {
                task_id: "b7k2m9x1a".into(),
                run_id: Some("run-001".into()),
                tool_use_id: Some("toolu_bash_bg".into()),
                description: "Run the nightly build".into(),
                task_type: Some("local_bash".into()),
                is_backgrounded: Some(true),
                ..Default::default()
            })
        );
    }

    #[test]
    fn an_agent_start_carries_its_prompt_and_subagent_type() {
        let TaskEventKind::Started(s) = task_event_at(2).kind else {
            panic!()
        };
        assert_eq!(s.task_id, "agt5r1w3d");
        assert_eq!(s.task_type.as_deref(), Some("local_agent"));
        assert_eq!(s.subagent_type.as_deref(), Some("Explore"));
        assert_eq!(
            s.prompt.as_deref(),
            Some("Read the config and report what you find.")
        );
        assert_eq!(s.is_backgrounded, Some(false));
        assert_eq!(s.run_id, None);
    }

    #[test]
    fn a_workflow_start_carries_its_name_and_parent() {
        let TaskEventKind::Started(s) = task_event_at(3).kind else {
            panic!()
        };
        assert_eq!(s.task_type.as_deref(), Some("local_workflow"));
        assert_eq!(s.workflow_name.as_deref(), Some("release-checks"));
        assert_eq!(s.parent_task_id.as_deref(), Some("agt5r1w3d"));
    }

    #[test]
    fn a_future_task_type_is_carried_through_untouched() {
        let TaskEventKind::Started(s) = task_event_at(4).kind else {
            panic!()
        };
        assert_eq!(s.task_type.as_deref(), Some("quantum_task"));
    }

    #[test]
    fn ambient_and_skip_transcript_are_read_from_a_start() {
        let TaskEventKind::Started(ambient) = task_event_at(5).kind else {
            panic!()
        };
        assert!(ambient.ambient && !ambient.skip_transcript);
        let TaskEventKind::Started(skip) = task_event_at(6).kind else {
            panic!()
        };
        assert!(skip.skip_transcript && !skip.ambient);
        let TaskEventKind::Started(plain) = task_event_at(0).kind else {
            panic!()
        };
        assert!(!plain.ambient && !plain.skip_transcript);
    }

    #[test]
    fn task_progress_parses_usage_last_tool_and_summary() {
        let TaskEventKind::Progress(p) = task_event_at(7).kind else {
            panic!()
        };
        assert_eq!(p.task_id, "agt5r1w3d");
        assert_eq!(p.tool_use_id.as_deref(), Some("toolu_agent1"));
        assert_eq!(p.description.as_deref(), Some("Reading the config files"));
        assert_eq!(p.subagent_type.as_deref(), Some("Explore"));
        assert_eq!(
            p.usage,
            Some(TaskUsage {
                total_tokens: Some(1234),
                tool_uses: Some(3),
                duration_ms: Some(4200)
            })
        );
        assert_eq!(p.last_tool_name.as_deref(), Some("Read"));
        assert_eq!(p.summary.as_deref(), Some("Reading the config files"));
    }

    #[test]
    fn partial_and_absent_usage_stay_partial_and_absent() {
        let TaskEventKind::Progress(partial) = task_event_at(8).kind else {
            panic!()
        };
        assert_eq!(
            partial.usage,
            Some(TaskUsage {
                total_tokens: Some(50),
                tool_uses: None,
                duration_ms: None
            })
        );
        let TaskEventKind::Progress(none) = task_event_at(9).kind else {
            panic!()
        };
        assert_eq!(none.usage, None);
    }

    #[test]
    fn task_updated_parses_its_patch() {
        let TaskEventKind::Updated(u) = task_event_at(10).kind else {
            panic!()
        };
        assert_eq!(u.task_id, "b7k2m9x1a");
        assert_eq!(u.run_id.as_deref(), Some("run-001"));
        assert_eq!(u.patch.status, Some(RawTaskStatus::Completed));
        assert_eq!(u.patch.end_time, Some(1_760_000_012_345));

        let TaskEventKind::Updated(misc) = task_event_at(11).kind else {
            panic!()
        };
        assert_eq!(misc.patch.status, None);
        assert_eq!(
            misc.patch.description.as_deref(),
            Some("Watch the deploy log (prod)")
        );
        assert_eq!(misc.patch.is_backgrounded, Some(true));
        assert_eq!(misc.patch.end_time, None);
    }

    #[test]
    fn task_notification_parses_status_reason_output_file_and_usage() {
        let TaskEventKind::Notification(n) = task_event_at(12).kind else {
            panic!()
        };
        assert_eq!(n.task_id, "agt5r1w3d");
        assert_eq!(n.tool_use_id.as_deref(), Some("toolu_agent1"));
        assert_eq!(n.status, TaskStatus::Completed);
        assert_eq!(n.reason, None);
        assert_eq!(
            n.output_file.as_deref(),
            Some("/private/tmp/claude-501/-repo/tsk-0001/tasks/agt5r1w3d.output")
        );
        assert_eq!(
            n.summary.as_deref(),
            Some("Agent \"Survey the config\" finished")
        );
        assert_eq!(
            n.usage,
            Some(TaskUsage {
                total_tokens: Some(2000),
                tool_uses: Some(5),
                duration_ms: Some(9000)
            })
        );

        let TaskEventKind::Notification(restart) = task_event_at(13).kind else {
            panic!()
        };
        assert_eq!(restart.status, TaskStatus::Stopped);
        assert_eq!(restart.reason.as_deref(), Some("worker_restart"));
    }

    #[test]
    fn background_tasks_changed_parses_the_whole_level() {
        let TaskEventKind::LevelChanged(level) = task_event_at(14).kind else {
            panic!()
        };
        assert_eq!(
            level,
            vec![
                LevelTask {
                    task_id: "mon4q8z2c".into(),
                    task_type: Some("local_bash".into()),
                    description: "Watch the deploy log".into(),
                    ..Default::default()
                },
                LevelTask {
                    task_id: "amb8u4t6g".into(),
                    task_type: Some("monitor_ws".into()),
                    description: "Watch the socket".into(),
                    ambient: true,
                    ..Default::default()
                },
                LevelTask {
                    task_id: "agt5r1w3d".into(),
                    run_id: Some("run-007".into()),
                    task_type: Some("local_agent".into()),
                    subagent_type: Some("Explore".into()),
                    description: "Survey the config".into(),
                    parent_task_id: Some("top1".into()),
                    ambient: false,
                },
            ]
        );
        let TaskEventKind::LevelChanged(empty) = task_event_at(15).kind else {
            panic!()
        };
        assert!(empty.is_empty(), "an empty level is a real, empty level");
    }

    #[test]
    fn a_frame_naming_an_earlier_run_still_parses_and_is_left_to_the_registry() {
        let TaskEventKind::Progress(p) = task_event_at(16).kind else {
            panic!()
        };
        assert_eq!(p.run_id.as_deref(), Some("run-000"));
    }

    #[test]
    fn a_malformed_or_unknown_task_event_falls_back_to_the_old_behaviour() {
        let sid = |n: usize| parse_line(fixture_line(TASK_MALFORMED, n));
        for n in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11] {
            assert_eq!(
                sid(n),
                Some(ParsedLine::SessionId("tsk-0002".into())),
                "tasks-malformed.jsonl line {n}: {}",
                fixture_line(TASK_MALFORMED, n)
            );
        }
        assert_eq!(sid(10), None, "malformed and no session id: nothing at all");
    }

    #[test]
    fn a_level_without_tasks_is_not_mistaken_for_an_empty_level() {
        // An empty level would end every background task after the grace.
        assert!(!matches!(
            parse_line(
                r#"{"type":"system","subtype":"background_tasks_changed","session_id":"s"}"#
            ),
            Some(ParsedLine::Task(_))
        ));
        assert!(!matches!(
            parse_line(
                r#"{"type":"system","subtype":"background_tasks_changed","tasks":null,"session_id":"s"}"#
            ),
            Some(ParsedLine::Task(_))
        ));
    }

    #[test]
    fn odd_but_usable_task_events_are_tolerated() {
        // Garbage entries in a level are skipped, the good one is kept.
        let Some(ParsedLine::Task(TaskEvent {
            kind: TaskEventKind::LevelChanged(level),
            ..
        })) = parse_line(fixture_line(TASK_MALFORMED, 12))
        else {
            panic!("line 12 should still be a level")
        };
        assert_eq!(level.len(), 1);
        assert_eq!(level[0].task_id, "ok1");
        // A usage that is not an object is no usage.
        let Some(ParsedLine::Task(TaskEvent {
            kind: TaskEventKind::Progress(p),
            ..
        })) = parse_line(fixture_line(TASK_MALFORMED, 13))
        else {
            panic!("line 13 should still be progress")
        };
        assert_eq!(p.usage, None);
        // An unknown patch status and an end_time that is not a number are ignored.
        let Some(ParsedLine::Task(TaskEvent {
            kind: TaskEventKind::Updated(u),
            ..
        })) = parse_line(fixture_line(TASK_MALFORMED, 14))
        else {
            panic!("line 14 should still be an update")
        };
        assert_eq!((u.patch.status, u.patch.end_time), (None, None));
    }

    #[test]
    fn a_task_event_never_makes_a_delta_or_a_turn() {
        let mut t = SessionTranscript::new();
        for n in 0..17 {
            let deltas = t.ingest_line(fixture_line(TASK_EVENTS, n));
            assert!(deltas.is_empty(), "line {n} produced {deltas:?}");
        }
        assert_eq!(t.turn_count(), 0);
        assert!(!t.is_mid_turn());
        assert_eq!(t.prompt_count(), 0);
        assert_eq!(t.first_user_input(), None);
    }

    #[test]
    fn a_task_event_still_teaches_the_transcript_its_session_id_like_any_system_line() {
        let mut t = SessionTranscript::new();
        t.ingest_line(fixture_line(TASK_EVENTS, 0));
        assert_eq!(t.session_id(), Some("tsk-0001"));
        t.ingest_line(
            r#"{"type":"system","subtype":"task_progress","task_id":"x","session_id":"another"}"#,
        );
        assert_eq!(t.session_id(), Some("tsk-0001"), "the first id sticks");
    }

    #[test]
    fn a_recorded_session_with_task_events_builds_the_same_transcript_as_without_them() {
        let all: Vec<&str> = TASK_SESSION
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        let task_lines = all.iter().filter(|l| is_task_line(l)).count();
        assert!(
            task_lines >= 7,
            "the fixture must really interleave task events ({task_lines})"
        );
        for line in all.iter().filter(|l| is_task_line(l)) {
            assert!(
                matches!(parse_line(line), Some(ParsedLine::Task(_))),
                "{line}"
            );
        }

        let mut with = SessionTranscript::new();
        let mut without = SessionTranscript::new();
        let (mut deltas_with, mut deltas_without) = (vec![], vec![]);
        for line in &all {
            let before = serde_json::to_string(&with.snapshot()).unwrap();
            let d = with.ingest_line(line);
            if is_task_line(line) {
                assert!(d.is_empty(), "a task event produced deltas: {d:?}");
                assert_eq!(
                    serde_json::to_string(&with.snapshot()).unwrap(),
                    before,
                    "a task event changed a turn"
                );
            } else {
                deltas_without.extend(without.ingest_line(line));
            }
            deltas_with.extend(d);
        }

        assert_eq!(
            serde_json::to_string(&deltas_with).unwrap(),
            serde_json::to_string(&deltas_without).unwrap(),
            "the broadcast deltas are byte-identical"
        );
        assert_eq!(
            serde_json::to_string(&with.snapshot()).unwrap(),
            serde_json::to_string(&without.snapshot()).unwrap(),
            "the turns are byte-identical"
        );
        assert_eq!(with.turn_count(), 2);
        assert_eq!(with.byte_len(), without.byte_len());
        assert_eq!(with.prompt_count(), without.prompt_count());
        assert_eq!(with.is_mid_turn(), without.is_mid_turn());
        assert_eq!(with.session_id(), without.session_id());
        assert_eq!(with.first_user_input(), without.first_user_input());
    }

    #[test]
    fn a_stored_session_with_task_events_reads_back_the_same_turns_as_without_them() {
        let without: String = TASK_SESSION
            .lines()
            .filter(|l| !is_task_line(l))
            .collect::<Vec<_>>()
            .join("\n");
        let a = transcript_from_jsonl(TASK_SESSION, 100);
        let b = transcript_from_jsonl(&without, 100);
        assert_eq!(
            serde_json::to_string(&a.snapshot()).unwrap(),
            serde_json::to_string(&b.snapshot()).unwrap()
        );
    }

    // ── the tool index ──────────────────────────────────────────────────────

    /// Every tool call in the transcript, as `(tool_use_id, tool_name, tagged as a subagent's)`.
    fn calls_in(t: &SessionTranscript) -> Vec<(String, String, bool)> {
        t.snapshot()
            .iter()
            .flat_map(|turn| turn.blocks.iter())
            .filter_map(|b| match b {
                TurnBlock::ToolCall {
                    tool_name,
                    tool_use_id: Some(id),
                    parent_tool_use_id,
                    ..
                } => Some((id.clone(), tool_name.clone(), parent_tool_use_id.is_some())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_tool_call_is_findable_by_its_id_including_a_subagents() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, SUBAGENT);
        let calls = calls_in(&t);
        assert!(calls.len() >= 3, "{calls:?}");
        assert!(
            calls.iter().any(|(_, _, sub)| *sub),
            "the fixture has a subagent's calls"
        );
        assert!(calls.iter().any(|(_, _, sub)| !sub), "and a top-level one");

        for (id, name, _) in &calls {
            assert_eq!(t.tool_name_of(id), Some(name.as_str()), "{id}");
        }
        assert_eq!(t.tool_name_of("toolu_agent1"), Some("Agent"));
        assert_eq!(t.tool_name_of("toolu_sub_read"), Some("Read"));
        assert_eq!(t.tool_name_of("toolu_sub_bash"), Some("Bash"));
    }

    #[test]
    fn an_id_that_never_named_a_call_has_no_tool_name() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, TOOL_SUCCESS);
        assert_eq!(t.tool_name_of("toolu_never_seen"), None);
        assert_eq!(t.tool_name_of(""), None);
    }

    #[test]
    fn the_tool_names_of_a_recorded_session_are_indexed() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, TASK_SESSION);
        assert_eq!(t.tool_name_of("toolu_bash_bg"), Some("Bash"));
        assert_eq!(t.tool_name_of("toolu_monitor1"), Some("Monitor"));
    }

    fn bash_background_exchange(i: usize, path: &str) -> String {
        format!(
            concat!(
                r#"{{"type":"user","message":{{"role":"user","content":"prompt {i}"}},"isReplay":true}}"#,
                "\n",
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_{i}","name":"Bash","input":{{"command":"make {i}","run_in_background":true}}}}]}}}}"#,
                "\n",
                r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","content":"Command running in background with ID: b{i}. Output is being written to: {path}","is_error":false,"tool_use_id":"toolu_{i}"}}]}}}}"#,
                "\n",
                r#"{{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"total_cost_usd":0.0}}"#,
                "\n",
            ),
            i = i,
            path = path,
        )
    }

    #[test]
    fn a_background_bash_results_output_path_is_captured_without_the_full_stop() {
        let mut t = SessionTranscript::new();
        ingest_all(
            &mut t,
            &bash_background_exchange(0, "/private/tmp/claude-501/-repo/s1/tasks/b0.output."),
        );
        assert_eq!(
            t.background_output_path("toolu_0"),
            Some("/private/tmp/claude-501/-repo/s1/tasks/b0.output")
        );
    }

    #[test]
    fn the_path_is_taken_whether_or_not_a_full_stop_follows_it() {
        let mut t = SessionTranscript::new();
        ingest_all(
            &mut t,
            &bash_background_exchange(1, "/private/tmp/claude-501/-repo/s1/tasks/b1.output"),
        );
        assert_eq!(
            t.background_output_path("toolu_1"),
            Some("/private/tmp/claude-501/-repo/s1/tasks/b1.output")
        );
    }

    #[test]
    fn text_after_the_path_line_is_not_part_of_the_path() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_line(0));
        t.ingest_line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_x","name":"Bash","input":{"command":"x"}}]}}"#);
        t.ingest_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Started. Output is being written to: /p/q/tasks/bx.output.\nYou will be notified when it completes.","is_error":false,"tool_use_id":"toolu_x"}]}}"#);
        assert_eq!(
            t.background_output_path("toolu_x"),
            Some("/p/q/tasks/bx.output")
        );
    }

    #[test]
    fn only_a_bash_call_gets_an_output_path_from_its_result() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_line(0));
        for tool in ["Monitor", "Read", "Agent"] {
            t.ingest_line(&format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"toolu_{tool}","name":"{tool}","input":{{}}}}]}}}}"#
            ));
            t.ingest_line(&format!(
                r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","content":"Output is being written to: /p/q/tasks/b.output.","is_error":false,"tool_use_id":"toolu_{tool}"}}]}}}}"#
            ));
            assert_eq!(
                t.background_output_path(&format!("toolu_{tool}")),
                None,
                "{tool}"
            );
        }
    }

    #[test]
    fn a_result_for_a_call_never_seen_gets_no_output_path() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_line(0));
        t.ingest_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Output is being written to: /p/q/tasks/b.output.","is_error":false,"tool_use_id":"toolu_orphan"}]}}"#);
        assert_eq!(t.background_output_path("toolu_orphan"), None);
    }

    #[test]
    fn a_bash_result_without_the_sentence_has_no_output_path() {
        let mut t = SessionTranscript::new();
        ingest_all(&mut t, TOOL_SUCCESS);
        for (id, name, _) in calls_in(&t) {
            if name == "Bash" {
                assert_eq!(t.background_output_path(&id), None, "{id}");
            }
        }
    }

    #[test]
    fn a_subagents_background_bash_is_indexed_too() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_line(0));
        t.ingest_line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_sb","name":"Bash","input":{"command":"x"}}]},"parent_tool_use_id":"toolu_agent9"}"#);
        t.ingest_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Output is being written to: /p/q/tasks/sb.output.","is_error":false,"tool_use_id":"toolu_sb"}]},"isSidechain":true,"parent_tool_use_id":"toolu_agent9"}"#);
        assert_eq!(t.tool_name_of("toolu_sb"), Some("Bash"));
        assert_eq!(
            t.background_output_path("toolu_sb"),
            Some("/p/q/tasks/sb.output")
        );
    }

    #[test]
    fn the_index_forgets_the_calls_of_turns_the_transcript_drops() {
        let mut t = SessionTranscript::new();
        let total = 5 * RETAINED_TURNS;
        for i in 0..total {
            ingest_all(
                &mut t,
                &bash_background_exchange(i, &format!("/p/q/tasks/b{i}.output.")),
            );
        }
        assert_eq!(t.turn_count(), RETAINED_TURNS);

        let kept: std::collections::HashSet<String> =
            calls_in(&t).into_iter().map(|(id, _, _)| id).collect();
        assert_eq!(kept.len(), RETAINED_TURNS);
        for i in 0..total {
            let id = format!("toolu_{i}");
            if kept.contains(&id) {
                assert_eq!(t.tool_name_of(&id), Some("Bash"), "{id} is retained");
                assert!(t.background_output_path(&id).is_some(), "{id} is retained");
            } else {
                assert_eq!(t.tool_name_of(&id), None, "{id} was dropped with its turn");
                assert_eq!(
                    t.background_output_path(&id),
                    None,
                    "{id} was dropped with its turn"
                );
            }
        }
    }

    #[test]
    fn the_index_forgets_the_calls_of_turns_cut_by_truncate_to_last() {
        let mut t = SessionTranscript::new();
        for i in 0..6 {
            ingest_all(
                &mut t,
                &bash_background_exchange(i, &format!("/p/q/tasks/b{i}.output.")),
            );
        }

        t.truncate_to_last(2);

        for i in 0..4 {
            assert_eq!(t.tool_name_of(&format!("toolu_{i}")), None, "toolu_{i}");
            assert_eq!(
                t.background_output_path(&format!("toolu_{i}")),
                None,
                "toolu_{i}"
            );
        }
        for i in 4..6 {
            assert_eq!(
                t.tool_name_of(&format!("toolu_{i}")),
                Some("Bash"),
                "toolu_{i}"
            );
            assert!(
                t.background_output_path(&format!("toolu_{i}")).is_some(),
                "toolu_{i}"
            );
        }
    }

    #[test]
    fn a_stored_session_trimmed_to_its_last_turns_indexes_only_those() {
        let content: String = (0..6)
            .map(|i| bash_background_exchange(i, &format!("/p/q/tasks/b{i}.output.")))
            .collect();
        let t = transcript_from_jsonl(&content, 2);
        assert_eq!(t.tool_name_of("toolu_3"), None);
        assert_eq!(t.tool_name_of("toolu_4"), Some("Bash"));
        assert_eq!(t.tool_name_of("toolu_5"), Some("Bash"));
    }

    #[test]
    fn the_index_forgets_calls_shed_from_a_single_oversized_turn() {
        let mut t = SessionTranscript::new();
        t.ingest_line(&user_line(0));
        t.ingest_line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_early","name":"Bash","input":{"command":"x"}}]}}"#);
        t.ingest_line(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"Output is being written to: /p/q/tasks/early.output.","is_error":false,"tool_use_id":"toolu_early"}]}}"#);
        assert_eq!(t.tool_name_of("toolu_early"), Some("Bash"));
        assert!(t.background_output_path("toolu_early").is_some());

        let one_mib = 1024 * 1024;
        for i in 0..(RETAINED_BYTES / one_mib) + 10 {
            t.ingest_line(&tool_result_line_marked(&format!("block{i}"), one_mib));
        }
        t.ingest_line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_late","name":"Monitor","input":{}}]}}"#);

        assert_eq!(t.turn_count(), 1);
        assert_eq!(t.tool_name_of("toolu_early"), None, "its block was shed");
        assert_eq!(t.background_output_path("toolu_early"), None);
        assert_eq!(t.tool_name_of("toolu_late"), Some("Monitor"));
    }

    // ── kind resolution: live equals reloaded ───────────────────────────────

    /// The registry a daemon would hold after `content`, with tool names looked
    /// up as the reader does: against the transcript as it is when each event
    /// arrives (`live`), or against a transcript rebuilt from the stored lines.
    fn registry_for(content: &str, live: bool) -> (TaskRegistry, SessionTranscript) {
        let lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut registry = TaskRegistry::new();
        let mut t = SessionTranscript::new();
        let replayed = transcript_from_jsonl(content, 1000);
        for (i, line) in lines.iter().enumerate() {
            if let Some(ParsedLine::Task(event)) = parse_line(line) {
                let now = 1_000 + 10 * i as u64;
                if live {
                    registry.apply(&event, now, &|id| t.tool_name_of(id).map(str::to_owned));
                } else {
                    registry.apply(&event, now, &|id| {
                        replayed.tool_name_of(id).map(str::to_owned)
                    });
                }
            }
            t.ingest_line(line);
        }
        let t = if live { t } else { replayed };
        (registry, t)
    }

    fn resolved(registry: &TaskRegistry, t: &SessionTranscript) -> Vec<TaskMeta> {
        registry.snapshot(&|id| t.tool_name_of(id).map(str::to_owned))
    }

    #[test]
    fn kind_resolution_after_a_scrollback_reload_equals_live_resolution() {
        let (live_registry, live) = registry_for(TASK_SESSION, true);
        let (replay_registry, replayed) = registry_for(TASK_SESSION, false);

        for id in ["toolu_bash_bg", "toolu_monitor1", "toolu_missing"] {
            assert_eq!(live.tool_name_of(id), replayed.tool_name_of(id), "{id}");
            assert_eq!(
                live.background_output_path(id),
                replayed.background_output_path(id),
                "{id}"
            );
        }
        assert_eq!(
            live.background_output_path("toolu_bash_bg"),
            Some("/private/tmp/claude-501/-repo/tsk-0003/tasks/b7k2m9x1a.output")
        );
        let from_live = resolved(&live_registry, &live);
        let from_replay = resolved(&replay_registry, &replayed);
        assert_eq!(from_live, from_replay);
        let kinds: Vec<(&str, TaskKind)> =
            from_live.iter().map(|t| (t.id.as_str(), t.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("b7k2m9x1a", TaskKind::Shell),
                ("mon4q8z2c", TaskKind::Monitor)
            ]
        );
    }

    #[test]
    fn the_recorded_sessions_tasks_end_as_the_events_say() {
        let (registry, t) = registry_for(TASK_SESSION, true);
        let tasks = resolved(&registry, &t);
        assert_eq!(tasks[0].status, TaskStatus::Completed);
        assert_eq!(tasks[1].status, TaskStatus::Stopped, "killed");
        assert!(tasks.iter().all(|t| t.has_output));
    }

    // ── CLI requests of the host (permission prompts) ───────────────────────
    //
    // Frames copied verbatim from the CLI spike captures (real 2.1.296):
    // run-deny.jsonl (a rule-forced ask) and run-interrupt.jsonl (the withdrawal).

    const SPIKE_CAN_USE_TOOL: &str = r#"{"type":"control_request","request_id":"315e4b2d-d8ae-4f3e-b81a-fc597edca048","request":{"subtype":"can_use_tool","tool_name":"Bash","display_name":"Bash","input":{"command":"rm -rf /tmp/archie-spike/work/victim/a","description":"remove a"},"description":"remove a","decision_reason_type":"rule","tool_use_id":"toolu_spike_0"}}"#;
    const SPIKE_CANCEL: &str =
        r#"{"type":"control_cancel_request","request_id":"1b4be05b-b626-44da-9c7c-e5596c1df87f"}"#;

    #[test]
    fn a_permission_prompt_parses_as_a_control_request_carrying_the_request_object_as_received() {
        let frame: Value = serde_json::from_str(SPIKE_CAN_USE_TOOL).unwrap();

        match parse_line(SPIKE_CAN_USE_TOOL) {
            Some(ParsedLine::ControlRequest {
                request_id,
                subtype,
                request,
            }) => {
                assert_eq!(request_id, "315e4b2d-d8ae-4f3e-b81a-fc597edca048");
                assert_eq!(subtype, "can_use_tool");
                assert_eq!(
                    request, frame["request"],
                    "the inner request, field for field"
                );
            }
            other => panic!("expected a control request, got {other:?}"),
        }
    }

    #[test]
    fn a_control_request_of_another_subtype_names_its_subtype() {
        let line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"hook_callback","callback_id":"hook_0"}}"#;

        match parse_line(line) {
            Some(ParsedLine::ControlRequest {
                request_id,
                subtype,
                request,
            }) => {
                assert_eq!(
                    (request_id.as_str(), subtype.as_str()),
                    ("r1", "hook_callback")
                );
                assert_eq!(request["callback_id"], "hook_0");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_withdrawn_request_parses_as_a_control_cancel_with_its_request_id() {
        assert_eq!(
            parse_line(SPIKE_CANCEL),
            Some(ParsedLine::ControlCancel {
                request_id: "1b4be05b-b626-44da-9c7c-e5596c1df87f".to_string()
            })
        );
    }

    #[test]
    fn a_cancel_without_a_string_request_id_is_not_a_line_we_act_on() {
        // With no id there is nothing to withdraw.
        for line in [
            r#"{"type":"control_cancel_request"}"#,
            r#"{"type":"control_cancel_request","request_id":null}"#,
        ] {
            assert_eq!(parse_line(line), None, "{line}");
        }
    }

    #[test]
    fn a_control_request_without_a_string_id_is_unreadable_and_keeps_a_numeric_id() {
        // The CLI waits for an answer all the same, so it is handed on, not dropped.
        assert_eq!(
            parse_line(
                r#"{"type":"control_request","request":{"subtype":"can_use_tool","tool_name":"Bash"}}"#
            ),
            Some(ParsedLine::UnreadableControlRequest {
                request_id: None,
                subtype: Some("can_use_tool".to_string()),
                tool_name: Some("Bash".to_string()),
            })
        );
        assert_eq!(
            parse_line(
                r#"{"type":"control_request","request_id":7,"request":{"subtype":"can_use_tool"}}"#
            ),
            Some(ParsedLine::UnreadableControlRequest {
                request_id: Some(serde_json::json!(7)),
                subtype: Some("can_use_tool".to_string()),
                tool_name: None,
            })
        );
    }

    #[test]
    fn the_transcript_ignores_control_requests_and_cancels() {
        let mut t = SessionTranscript::new();
        t.ingest_line(r#"{"type":"system","subtype":"init","session_id":"s-1","cwd":"/tmp"}"#);
        let before = t.snapshot().len();
        let session = t.session_id().map(str::to_owned);

        for line in [SPIKE_CAN_USE_TOOL, SPIKE_CANCEL] {
            assert!(t.ingest_line(line).is_empty(), "no turn event for {line}");
            let parsed = parse_line(line).expect("parses");
            assert!(
                t.ingest_parsed(parsed).is_empty(),
                "no turn event for {line}"
            );
        }

        assert_eq!(
            t.snapshot().len(),
            before,
            "a prompt opens no turn and adds no block"
        );
        assert_eq!(t.session_id().map(str::to_owned), session);
    }

    #[test]
    fn a_control_response_still_parses_as_before() {
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"interrupt-1","response":{"still_queued":[]}}}"#;

        assert!(
            matches!(parse_line(line), Some(ParsedLine::ControlResponse { .. })),
            "{:?}",
            parse_line(line)
        );
    }

    // ── image_count: the pictures of the message a turn answers ──────────────

    fn image_block() -> serde_json::Value {
        serde_json::json!({"type": "image", "source": {"type": "base64",
            "media_type": "image/png", "data": "iVBORw0KGgo="}})
    }

    fn picture_line(images: usize, live_echo: bool) -> String {
        let mut content = vec![serde_json::json!({"type": "text", "text": "what is this?"})];
        content.extend((0..images).map(|_| image_block()));
        let mut line = serde_json::json!({"type": "user",
            "message": {"role": "user", "content": content},
            "timestamp": "2026-12-08T10:00:00.000Z"});
        if live_echo {
            line["isReplay"] = serde_json::json!(true);
        }
        line.to_string()
    }

    fn first_turn(live: bool, images: usize) -> Turn {
        let mut t = SessionTranscript::new();
        t.set_live(live);
        t.ingest_line(&picture_line(images, live));
        let turns = t.snapshot();
        assert_eq!(turns.len(), 1, "live {live}, {images} pictures");
        turns[0].clone()
    }

    #[test]
    fn a_stored_and_a_live_user_message_count_their_image_blocks() {
        for live in [false, true] {
            assert_eq!(first_turn(live, 1).image_count, 1, "live {live}");
            assert_eq!(first_turn(live, 2).image_count, 2, "live {live}");
            assert_eq!(first_turn(live, 0).image_count, 0, "live {live}");
            assert_eq!(first_turn(live, 1).user_input, "what is this?");
        }
        // The live delta carries the count too.
        let mut t = SessionTranscript::new();
        t.set_live(true);
        let deltas = t.ingest_line(&picture_line(3, true));
        assert!(
            deltas.iter().any(|d| matches!(
                d,
                TurnDelta::TurnStarted { turn } if turn.image_count == 3
            )),
            "{deltas:?}"
        );
    }

    #[test]
    fn a_turn_with_no_pictures_carries_no_image_count_on_the_wire() {
        let none = serde_json::to_value(first_turn(true, 0)).unwrap();
        assert!(none.get("image_count").is_none(), "{none}");
        let one = serde_json::to_value(first_turn(true, 1)).unwrap();
        assert_eq!(one["image_count"], 1);
        // Never the bytes.
        assert!(!one.to_string().contains("iVBORw0KGgo"), "{one}");
        // An older turn without the key decodes as none.
        let mut old = one.clone();
        old.as_object_mut().unwrap().remove("image_count");
        let back: Turn = serde_json::from_value(old).unwrap();
        assert_eq!(back.image_count, 0);
    }

    #[test]
    fn text_blocks_are_not_counted_as_pictures() {
        let line = serde_json::json!({"type": "user", "isReplay": true,
        "message": {"role": "user", "content": [
            {"type": "text", "text": "one"}, {"type": "text", "text": "two"},
            image_block(),
        ]}})
        .to_string();
        let mut t = SessionTranscript::new();
        t.set_live(true);
        t.ingest_line(&line);
        assert_eq!(t.snapshot()[0].image_count, 1);
    }

    // ── agent visuals: what the transcript carries of a picture offer (C6) ──────

    const SHOW_PICTURE_SPELLINGS: [&str; 3] = [
        "nostromo.show_picture",
        "mcp__nostromo__nostromo_show_picture",
        "mcp__nostromo__nostromo.show_picture",
    ];

    fn picture_call_line(tool: &str, input: serde_json::Value) -> String {
        serde_json::json!({"type": "assistant", "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_pic", "name": tool, "input": input},
        ]}})
        .to_string()
    }

    fn picture_call_of(blocks: &[TurnBlock]) -> (String, String, Option<String>) {
        match first_call(blocks) {
            TurnBlock::ToolCall {
                input_summary,
                input_full,
                target,
                ..
            } => (input_summary.clone(), input_full.clone(), target.clone()),
            other => panic!("expected ToolCall, got {other:?}"),
        }
    }

    #[test]
    fn a_picture_offer_in_the_transcript_carries_its_title_and_never_its_path() {
        for tool in SHOW_PICTURE_SPELLINGS {
            // With a title: the summary is the title; the full input has no path and
            // no key the tool does not define; there is no target.
            let mut t = transcript_with_open_turn();
            t.ingest_line(&picture_call_line(
                tool,
                serde_json::json!({
                    "path": "/tmp/CANARY.png",
                    "description": "d",
                    "title": "T",
                    "extra": "CANARY",
                }),
            ));
            let blocks = only_turn_blocks(&t);
            let (summary, full, target) = picture_call_of(&blocks);
            assert_eq!(summary, "T", "{tool}");
            assert_eq!(target, None, "{tool}");
            let full: serde_json::Value = serde_json::from_str(&full).unwrap();
            assert!(full.get("path").is_none(), "{tool}: {full}");
            assert_eq!(full["title"], "T", "{tool}");
            assert_eq!(full["description"], "d", "{tool}");
            assert!(!full.to_string().contains("CANARY"), "{tool}: {full}");
            // Nothing the transcript serialises names the path.
            let wire = serde_json::to_string(&t.snapshot()).unwrap();
            assert!(!wire.contains("CANARY"), "{tool}: {wire}");

            // Without a title: the summary is "Picture".
            let mut t = transcript_with_open_turn();
            t.ingest_line(&picture_call_line(
                tool,
                serde_json::json!({"path": "/tmp/CANARY.png", "description": "d"}),
            ));
            let blocks = only_turn_blocks(&t);
            let (summary, full, target) = picture_call_of(&blocks);
            assert_eq!(summary, "Picture", "{tool}");
            assert_eq!(target, None, "{tool}");
            assert!(!full.contains("CANARY"), "{tool}: {full}");
            let wire = serde_json::to_string(&t.snapshot()).unwrap();
            assert!(!wire.contains("CANARY"), "{tool}: {wire}");
        }
    }

    #[test]
    fn a_picture_inside_another_tools_result_is_not_kept_only_its_text_is() {
        let mut t = transcript_with_open_turn();
        t.ingest_line(
            &serde_json::json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_shot", "name": "Screenshot", "input": {}},
            ]}})
            .to_string(),
        );
        t.ingest_line(
            &serde_json::json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_shot", "content": [
                    {"type": "text", "text": "ok"},
                    {"type": "image", "source": {"type": "base64",
                        "media_type": "image/png", "data": "iVBORw0KGgo="}},
                ]},
            ]}})
            .to_string(),
        );
        let blocks = only_turn_blocks(&t);
        match first_result(&blocks) {
            TurnBlock::ToolResult { content, .. } => assert_eq!(content, "ok"),
            other => panic!("expected ToolResult, got {other:?}"),
        }
        let wire = serde_json::to_string(&t.snapshot()).unwrap();
        assert!(!wire.contains("iVBORw0KGgo"), "{wire}");
        assert!(!wire.contains("\"image\""), "{wire}");
    }
}
