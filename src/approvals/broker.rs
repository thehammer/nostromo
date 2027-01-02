//! The approval broker (design contract §6): the daemon's one place that hears
//! a session's permission requests, logs them, and **always answers them**.
//!
//! A request the guard lets through is **held** for a human only when all of
//! these are true: a verified Mac app that renders approvals is connected
//! ([`Presenter::can_present`]), and the session carries the guard hook
//! ([`SessionInfo::guarded`], the ordering rule: no Approve before the guard).
//! Otherwise it ends at once as `no_app` / `approval_unavailable`: a clear deny
//! plus a `request` and an `outcome` entry in the audit log. (The Mac app does
//! not claim to render approvals yet, so on a real machine nothing is held.)
//!
//! A held request is broadcast ([`ServerMsg::ApprovalRequest`]) and waits for
//! one of: an answer ([`ApprovalBroker::answer`], first wins), the 15-minute
//! deadline ([`APPROVAL_TIMEOUT`]), the app going away for longer than
//! [`PRESENTER_GRACE`], its session stopping, or the CLI withdrawing it.
//!
//! # Invariants
//!
//! - **Never auto-approve (T-INV-3).** `"behavior":"allow"` is written by exactly
//!   eight endings, and only they set [`Ending::allow`]. The eighth is the Perri
//!   run policy (`Ending::run_policy_allow`): only for the `perri-run` tag, after
//!   the guard, when [`crate::perri_run::policy::decide`] finds the call on its
//!   reviewed read-only allowlist (`docs/perri-decisions.md`, "Runs"). Of the other seven, four are the human's answer
//!   to that very request ([`ApprovalBroker::answer`], which the server calls only
//!   for the verified app's connection): `allow_once` (`allowed_once`),
//!   `answer_questions` (`answered`; the answers fit the held `AskUserQuestion`
//!   request's own questions), `allow_session` (`allowed_for_session`; it also
//!   creates the session rule the human chose from that request's own candidates) and
//!   `allow_always` (`allowed_always`; it also writes the persisted rule the human chose
//!   from that request's own candidates, after the daemon re-checked the guard and the
//!   protected lists). One is an `answered` from an Act device
//!   ([`ApprovalBroker::answer_questions_from_device`]): only for an `AskUserQuestion`
//!   request, with the one option label validated against that request's own single,
//!   single-select question (no free text); it never creates a rule and never applies to
//!   any other tool. The last two are matches of a rule such an answer created:
//!   `allowed_by_session_rule` and `allowed_by_your_rule`. [`Inner::process`] answers a later
//!   request itself, after the guard, only when it matches a session rule (same session
//!   process (tag + generation) and requester) or a persisted rule (its scope covers the
//!   session's working directory, it passed [`rules::revalidate`], and the file is not
//!   quarantined), while an app that can show and remove rules is connected. Every other
//!   ending (timeout, error, restart, no app, a closed channel, a failed write) writes
//!   a deny or nothing. `updatedPermissions` is never sent (the CLI keeps its own rules).
//! - **Exactly one ending per request.** A request lives in `pending` until one
//!   path removes it (the answer path, the guard, the timeout, a cancel, the
//!   session going away, shutdown, the watchdog). Whoever removes it owns the
//!   response and the `outcome` entry; everyone else finds nothing and does
//!   nothing.
//! - **Never write to a session that is gone.** The sink is looked up by the
//!   session's generation and must report itself live; otherwise the ending is
//!   recorded as `cancelled` and nothing is written.
//! - **The reader never waits on the broker.** [`ApprovalBroker::submit`] takes a
//!   short lock and sends to a channel. A worker thread does the parsing, the
//!   guard (which may run `tmux`/`ps`), the audit writes and the stdin writes.
//! - **Lock order.** The state lock is held for map operations only, never across
//!   I/O, and never while calling into a sink (the session's stdin lock is a
//!   leaf lock). The broker never takes the session manager's lock.
//! - **A stuck worker cannot strand a request.** A request is registered when it
//!   is submitted, and a timer task (on the tokio runtime the daemon always has,
//!   captured at [`ApprovalBroker::register_session`]; not the worker) force-denies it if it is
//!   still unresolved [`ARRIVAL_WATCHDOG`] after arriving (for a held request:
//!   [`WATCHDOG_GRACE`] after its deadline), logging `watchdog: true`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::task::AbortHandle;
use tracing::{debug, error, info, warn};

use super::audit::{sanitize_string, AuditFilter, AuditLog, Entry, Event};
use super::display::ApprovalDisplay;
use super::guard::{self, GuardVerdict, HookPayload, PaneProbe, SystemPaneProbe};
use super::persisted::{AddError, ChangeError, External, PersistedRule, RulesStore, Scope};
use super::preview::{self, PreviewFs, RealFs, TargetSpec};
use super::questions;
use super::request::{FileSettings, PermissionRequest, Reason, SettingsSource};
use super::rules::{self, Candidate, SessionRule};

/// The longest the broker's worker waits on the file system for a consequence preview.
const PREVIEW_QUICK_WAIT: std::time::Duration = std::time::Duration::from_millis(50);
/// Preview walks that may run at once (the quick and the full pass share it), apart from
/// the helpers session-rule matching uses.
const MAX_PREVIEW_WALKS: usize = 2;

/// The most one request may spend on all of its session-rule file system work, matching
/// (every rule together) and, separately, deriving candidates.
const RULE_MATCH_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);
use super::wire::{
    clean_note, AgentWire, AnswerRefusal, ApprovalDecision, ApprovalFlags, ApprovalOption,
    ApprovalPreviewWire, ApprovalRequestWire, DecisionKind, PreviewState, QuestionAnswer,
    RefusalChannel, RuleScopeChoice, SessionRuleCandidateWire, SessionRuleWire, SubagentWire,
};
use super::ApprovalsPaths;
use crate::data::work::is_invisible;
use crate::ipc::protocol::{ServerMsg, MAX_FRAME_LEN};

// ── the words an agent is told (contract §6.2, verbatim) ──────────────────────

/// The contract's words for a request nobody could be asked about because the app is
/// closed (no verified Nostromo app is connected).
pub const NO_APP_MESSAGE: &str =
    "Nostromo can't ask anyone right now (the app is closed), so this was denied. Tell the user what you wanted to run.";
/// What an agent is told when the app is open but cannot show the request: its
/// approval screen isn't there (the app does not render approvals yet, or the
/// session cannot be asked about safely). (An `ExitPlanMode` request, if one
/// reaches `can_use_tool` and cannot be held, gets these words too.)
pub const APPROVAL_UNAVAILABLE_MESSAGE: &str = "Nostromo's approval screen isn't available yet, so this was denied. Tell the user what you wanted to run and give them the exact command; do not retry it.";
/// The error answer to a `control_request` of any subtype but `can_use_tool`: the
/// host does not handle it.
pub const UNSUPPORTED_REQUEST_ERROR: &str = "Nostromo does not handle this kind of request.";
/// A held request nobody answered in time.
pub const TIMED_OUT_MESSAGE: &str = "No one answered the approval request in Nostromo within 15 minutes, so it was denied. Don't retry it unless the user asks; tell them what you wanted to run.";
/// The daemon is shutting down.
pub const RESTART_MESSAGE: &str =
    "Nostromo restarted before anyone answered; this was not approved.";
/// The request could not be read (not in the contract's table: there is no
/// other honest thing to say about a frame we cannot parse).
pub const INVALID_REQUEST_MESSAGE: &str =
    "Nostromo couldn't read this permission request, so it was denied. Tell the user what you wanted to run.";

/// How long a held request waits for a human (user default U1).
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// What the agent is told when a request is too large to show.
pub const TOO_LARGE_MESSAGE: &str = "This permission request is too large for Nostromo to show, so it was denied. Tell the user what you wanted to do; do not retry it.";
/// Room left under [`MAX_FRAME_LEN`] for the frame's envelope: a held request, or all
/// of them in one snapshot, must serialize to at most `MAX_FRAME_LEN - FRAME_MARGIN`.
const FRAME_MARGIN: usize = 64 * 1024;
/// How long the last approval-rendering app may be gone (a reconnect) before
/// every held request is denied `no_app`.
pub const PRESENTER_GRACE: Duration = Duration::from_secs(3);
/// What the agent is told when the user denies a request.
pub const DENIED_MESSAGE: &str = "The user denied this in Nostromo.";
/// How many ended held requests are remembered, so a late answer can be told what happened.
const RECENT_ENDED: usize = 256;
/// A request that has not been resolved this long after its deadline is force-denied.
pub const WATCHDOG_GRACE: Duration = Duration::from_secs(5);
/// A request that has not been resolved or held this long after arriving is force-denied.
pub const ARRIVAL_WATCHDOG: Duration = Duration::from_secs(1);

/// The file (beside the audit files) that remembers which focuses had a
/// request pending when the daemon crashed.
pub const RESTART_NOTES_FILE: &str = "restart-notes.json";

/// The one line an agent is told after a crash (contract §6.2).
pub fn restart_note_text(tool: &str) -> String {
    format!(
        "A permission request for {tool} was pending when Nostromo restarted. It was not approved."
    )
}

// ── outcomes ──────────────────────────────────────────────────────────────────

/// How a request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nobody could be asked: no verified Mac app is connected (contract §6.2).
    NoApp,
    /// Nobody could be asked: the app is open but cannot show the request.
    NotAvailable,
    /// The deny could not be written to the session.
    DenyWriteFailed,
    TimedOut,
    AllowedOnce,
    /// The human allowed this call and created a session rule from it.
    AllowedForSession,
    /// A session rule the human created covers this call: the daemon allowed it.
    AllowedBySessionRule,
    /// The human allowed this call and wrote a persisted rule from it (AP6).
    AllowedAlways,
    /// A persisted rule the human wrote covers this call: the daemon allowed it (AP6).
    AllowedByYourRule,
    /// The human answered an `AskUserQuestion` request (an allow whose input carries the answers).
    Answered,
    Denied,
    DeniedAndStopped,
    Restart,
    RestartCrash,
    Withdrawn,
    Cancelled,
    GuardBlocked,
    InvalidRequest,
    /// The request cannot be shown: its frame would not fit.
    TooLarge,
}

impl Outcome {
    /// The name in the audit log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoApp => "no_app",
            Self::NotAvailable => "approval_unavailable",
            Self::DenyWriteFailed => "deny_write_failed",
            Self::TimedOut => "timed_out",
            Self::AllowedOnce => "allowed_once",
            Self::AllowedForSession => "allowed_for_session",
            Self::AllowedBySessionRule => "allowed_by_session_rule",
            Self::AllowedAlways => "allowed_always",
            Self::AllowedByYourRule => "allowed_by_your_rule",
            Self::Answered => "answered",
            Self::Denied => "denied",
            Self::DeniedAndStopped => "denied_and_stopped",
            Self::Restart => "restart",
            Self::RestartCrash => "restart_crash",
            Self::Withdrawn => "withdrawn",
            Self::Cancelled => "cancelled",
            Self::GuardBlocked => "guard_blocked",
            Self::InvalidRequest => "invalid_request",
            Self::TooLarge => "too_large",
        }
    }
}

/// How one request ends: what the log says, and what (if anything) the agent is told.
#[derive(Debug, Clone)]
struct Ending {
    outcome: Outcome,
    /// The deny message to write; `None` writes nothing (unless `allow`).
    message: Option<String>,
    rule: Option<Value>,
    watchdog: bool,
    /// Write `{"behavior":"allow","updatedInput":<this>}` instead of a deny. Set
    /// only by [`Ending::allow_once`], [`Ending::answered`],
    /// [`Ending::allowed_for_session`] and [`Ending::allowed_always`] (which only
    /// [`ApprovalBroker::answer`] calls) and [`Ending::allowed_by_session_rule`] and
    /// [`Ending::allowed_by_your_rule`] (which only [`Inner::process`] calls, for a rule
    /// the human created), and [`Ending::run_policy_allow`] (which only
    /// `Inner::perri_run_ending` calls, for the `perri-run` tag).
    allow: Option<Value>,
    /// The deny also interrupts the agent (`deny_and_stop`).
    interrupt: bool,
    /// The window that answered.
    by_window: Option<String>,
    /// The Act device that answered (its name), for an answer from a device.
    by_device: Option<String>,
    /// The option chosen, for an answered question.
    choice: Option<String>,
}

impl Ending {
    fn silent(outcome: Outcome) -> Self {
        Self {
            outcome,
            message: None,
            rule: None,
            watchdog: false,
            allow: None,
            interrupt: false,
            by_window: None,
            by_device: None,
            choice: None,
        }
    }

    fn deny(outcome: Outcome, message: &str) -> Self {
        Self {
            message: Some(message.to_owned()),
            ..Self::silent(outcome)
        }
    }

    /// The one ending that approves: the human allowed this call once. The input
    /// goes back to the CLI unchanged.
    fn allow_once(input: Value, by_window: &str) -> Self {
        Self {
            allow: Some(input),
            by_window: Some(by_window.to_owned()),
            ..Self::silent(Outcome::AllowedOnce)
        }
    }

    /// The human allowed this call and chose the session rule `rule` (its identity, for the log).
    fn allowed_for_session(input: Value, by_window: &str, rule: Value) -> Self {
        Self {
            allow: Some(input),
            by_window: Some(by_window.to_owned()),
            rule: Some(rule),
            ..Self::silent(Outcome::AllowedForSession)
        }
    }

    /// The human allowed this call and wrote the persisted rule `rule` (its identity, for the log).
    fn allowed_always(input: Value, by_window: &str, rule: Value) -> Self {
        Self {
            allow: Some(input),
            by_window: Some(by_window.to_owned()),
            rule: Some(rule),
            ..Self::silent(Outcome::AllowedAlways)
        }
    }

    /// A persisted rule the human wrote covers this call (`rule`: its identity, for the log).
    fn allowed_by_your_rule(input: Value, rule: Value) -> Self {
        Self {
            allow: Some(input),
            rule: Some(rule),
            ..Self::silent(Outcome::AllowedByYourRule)
        }
    }

    /// A rule the human created covers this call (`rule`: its identity, for the log).
    fn allowed_by_session_rule(input: Value, rule: Value) -> Self {
        Self {
            allow: Some(input),
            rule: Some(rule),
            ..Self::silent(Outcome::AllowedBySessionRule)
        }
    }

    /// The Perri run policy allowed this call of the `perri-run` session (a
    /// reviewed read-only allowlist; see [`crate::perri_run::policy`]). The
    /// input goes back unchanged.
    fn run_policy_allow(input: Value) -> Self {
        Self {
            allow: Some(input),
            by_window: Some(crate::perri_run::policy::POLICY_WINDOW.to_owned()),
            ..Self::silent(Outcome::AllowedOnce)
        }
    }

    /// The Perri run policy refused this call; the closed reason is logged.
    fn run_policy_deny(why: crate::perri_run::DenyWhy) -> Self {
        Self {
            by_window: Some(crate::perri_run::policy::POLICY_WINDOW.to_owned()),
            rule: Some(json!({ "run_policy": why.as_str() })),
            ..Self::deny(Outcome::Denied, &crate::perri_run::deny_message(why))
        }
    }

    /// The other ending that approves: the human answered an `AskUserQuestion` request.
    /// `updated_input` is the original input plus `answers` ([`questions::updated_input`]).
    fn answered(updated_input: Value, by_window: &str) -> Self {
        Self {
            allow: Some(updated_input),
            by_window: Some(by_window.to_owned()),
            ..Self::silent(Outcome::Answered)
        }
    }

    /// The human denied it (and, for `stop`, interrupted the agent).
    fn denied(note: Option<&str>, stop: bool, by_window: &str) -> Self {
        let mut message = DENIED_MESSAGE.to_owned();
        if let Some(note) = note {
            message.push_str("\n\nUser's note: ");
            message.push_str(note);
        }
        Self {
            interrupt: stop,
            by_window: Some(by_window.to_owned()),
            ..Self::deny(
                if stop {
                    Outcome::DeniedAndStopped
                } else {
                    Outcome::Denied
                },
                &message,
            )
        }
    }

    /// Nobody can be asked. `app_connected`: a verified app is there but cannot
    /// show the request, so the agent is not told the app is closed.
    fn cannot_ask(guarded: bool, app_connected: bool) -> Self {
        if app_connected && guarded {
            Self::unavailable()
        } else if app_connected {
            Self::deny(Outcome::NoApp, APPROVAL_UNAVAILABLE_MESSAGE)
        } else {
            Self::deny(Outcome::NoApp, NO_APP_MESSAGE)
        }
    }

    /// The body of the `control_response`.
    fn response(&self) -> Option<Value> {
        if let Some(input) = &self.allow {
            return Some(json!({ "behavior": "allow", "updatedInput": input }));
        }
        let mut body = deny_response(self.message.as_deref()?);
        if self.interrupt {
            body["interrupt"] = json!(true);
        }
        Some(body)
    }

    fn unavailable() -> Self {
        Self::deny(Outcome::NotAvailable, APPROVAL_UNAVAILABLE_MESSAGE)
    }

    fn watchdog() -> Self {
        Self {
            watchdog: true,
            ..Self::unavailable()
        }
    }

    /// This ending, but the deny could not be written: the log says so and keeps
    /// what the outcome would have been.
    fn write_failed(self) -> Self {
        let mut rule = match self.rule {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        rule.insert("intended_outcome".into(), json!(self.outcome.as_str()));
        Self {
            outcome: Outcome::DenyWriteFailed,
            rule: Some(Value::Object(rule)),
            ..self
        }
    }

    fn guard(message: &str, rule: &str, detail: &str) -> Self {
        Self {
            rule: Some(json!({ "guard_rule": rule, "detail": detail })),
            ..Self::deny(Outcome::GuardBlocked, message)
        }
    }
}

/// The body of a deny answer.
pub fn deny_response(message: &str) -> Value {
    json!({ "behavior": "deny", "message": message })
}

// ── what the broker talks to ──────────────────────────────────────────────────

/// A session's stdin, as the broker writes answers to it.
pub trait SessionSink: Send + Sync {
    /// Is the process still there to read an answer? (False once it has exited.)
    fn live(&self) -> bool;
    /// Write the `control_response` for the CLI's request `cli_request_id` with
    /// `response` as its body.
    fn respond(&self, cli_request_id: &str, response: &Value) -> io::Result<()>;
}

/// Who can put a request in front of a human. In production: a verified Mac app
/// that renders approvals is connected ([`ApprovalPresenters`]).
pub trait Presenter: Send + Sync {
    fn can_present(&self, tag: &str) -> bool;

    /// Is a verified Mac app connected at all (whether or not it renders
    /// approvals)? It decides which words an agent is told when nobody can be
    /// asked. A presenter that doesn't say is taken to have an app.
    fn app_connected(&self) -> bool {
        true
    }
}

/// Nobody can be asked.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPresenter;

impl Presenter for NoPresenter {
    fn can_present(&self, _tag: &str) -> bool {
        false
    }
}

/// The connections the daemon has verified as the Mac app (a shared handle:
/// clones see the same sets). A connection is an *app* once verified, and a
/// *presenter* when it also subscribed with `renders_approvals`. Keyed by the
/// server's per-connection id.
#[derive(Clone, Default)]
pub struct ApprovalPresenters {
    sets: Arc<Mutex<PresenterSets>>,
}

#[derive(Default)]
struct PresenterSets {
    apps: HashSet<String>,
    presenters: HashSet<String>,
}

impl ApprovalPresenters {
    /// Is a verified app that renders approvals connected?
    pub fn has_presenter(&self) -> bool {
        !lock(&self.sets).presenters.is_empty()
    }

    /// Is a verified app connected, rendering approvals or not?
    pub fn has_app(&self) -> bool {
        !lock(&self.sets).apps.is_empty()
    }

    fn is_presenter(&self, conn: &str) -> bool {
        lock(&self.sets).presenters.contains(conn)
    }

    fn remove_presenter(&self, conn: &str) -> bool {
        lock(&self.sets).presenters.remove(conn)
    }

    fn add_app(&self, conn: &str) {
        lock(&self.sets).apps.insert(conn.to_owned());
    }

    fn add_presenter(&self, conn: &str) {
        let mut sets = lock(&self.sets);
        sets.apps.insert(conn.to_owned());
        sets.presenters.insert(conn.to_owned());
    }

    /// Forget `conn`. True if it was a presenter.
    fn remove(&self, conn: &str) -> bool {
        let mut sets = lock(&self.sets);
        sets.apps.remove(conn);
        sets.presenters.remove(conn)
    }
}

impl Presenter for ApprovalPresenters {
    fn can_present(&self, _tag: &str) -> bool {
        self.has_presenter()
    }

    fn app_connected(&self) -> bool {
        self.has_app()
    }
}

/// Makes the probe the guard looks at tmux panes and processes with. A fresh
/// one per request: the system probe reads the process table once.
pub type ProbeFactory = Arc<dyn Fn() -> Box<dyn PaneProbe> + Send + Sync>;

/// What the broker is built from; tests replace any part.
#[derive(Clone)]
pub struct BrokerParts {
    pub presenter: Arc<dyn Presenter>,
    /// The connection sets the server keeps current ([`ApprovalBroker::presenter_connected`]).
    /// With [`BrokerParts::system`] they are what `presenter` reads.
    pub presenters: ApprovalPresenters,
    pub probe: ProbeFactory,
    pub settings: Arc<dyn SettingsSource>,
    /// How long a held request waits ([`APPROVAL_TIMEOUT`]).
    pub timeout: Duration,
}

impl BrokerParts {
    /// The production parts: the connected Mac app is who to ask, the real tmux/ps
    /// probe, the real settings files.
    pub fn system() -> Self {
        let presenters = ApprovalPresenters::default();
        Self {
            presenter: Arc::new(presenters.clone()),
            presenters,
            probe: Arc::new(|| Box::new(SystemPaneProbe::new())),
            settings: Arc::new(FileSettings::new()),
            timeout: qa_timeout_override(|k| std::env::var(k).ok()).unwrap_or(APPROVAL_TIMEOUT),
        }
    }
}

/// `NOSTROMO_QA_APPROVAL_TIMEOUT_SECS` (clamped to 5-900), honoured only when
/// `NOSTROMO_QA_DAEMON=1`: a QA run can make a request time out in seconds. `env`
/// reads one variable.
pub fn qa_timeout_override(env: impl Fn(&str) -> Option<String>) -> Option<Duration> {
    if env("NOSTROMO_QA_DAEMON").as_deref() != Some("1") {
        return None;
    }
    let secs: u64 = env("NOSTROMO_QA_APPROVAL_TIMEOUT_SECS")?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(secs.clamp(5, 900)))
}

/// A session the broker can answer.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub tag: String,
    pub agent: String,
    pub session_id: Option<String>,
    pub cwd: Option<PathBuf>,
    /// The session's arguments carry the guard hook
    /// ([`crate::ipc::SessionManager::session_has_guard`]). A request from a
    /// session without it is never held: no Approve before the guard.
    pub guarded: bool,
}

/// What [`ApprovalBroker::answer`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerResult {
    /// This answer ended the request; `outcome` is how it ended (`allowed_once`,
    /// `denied`, …, or `cancelled` / `deny_write_failed` if the session was gone).
    Applied { outcome: String },
    /// The request had already ended.
    AlreadyResolved { outcome: String },
    /// No held request has this id.
    UnknownRequest,
    /// The answering connection is not one the request was shown to.
    NotPresenter,
    /// An `answer_questions` decision that does not fit the request. The request is still held.
    InvalidAnswer,
    /// An `allow_session` decision that names no candidate of the request, or other text. Still held.
    InvalidRule,
    /// An `allow_always` decision the daemon will not write, with the reason. Still held.
    RuleRefused(String),
    /// The rules file could not be written. Still held.
    RuleWriteFailed,
    /// The rules file is quarantined. Still held.
    RulesQuarantined,
    /// The rule limit is reached. Still held.
    RuleLimit,
}

/// What a change to the persisted rules (remove, keep, discard) did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesChange {
    Applied,
    /// Remove: no such rule; nothing changed.
    Unknown,
    /// The connection is not one that renders approvals.
    NotPresenter,
    /// Remove: the file is quarantined; review it first.
    Quarantined,
    /// Keep or discard: nothing is quarantined.
    NotQuarantined,
    /// Keep: the file is no longer the one the human reviewed.
    Stale,
    /// Keep: the file cannot be read as rules.
    Unreadable,
    WriteFailed,
}

impl RulesChange {
    /// The refusal code written to the audit log, or `None` if applied.
    pub fn refusal_code(self) -> Option<&'static str> {
        match self {
            Self::Applied => None,
            Self::Unknown => Some("unknown_rule"),
            Self::NotPresenter => Some("not_operator_app"),
            Self::Quarantined => Some("rules_quarantined"),
            Self::NotQuarantined => Some("rules_not_quarantined"),
            Self::Stale => Some("rules_file_changed"),
            Self::Unreadable => Some("rules_unreadable"),
            Self::WriteFailed => Some("rule_write_failed"),
        }
    }
}

/// What [`ApprovalBroker::revoke_session_rule`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeResult {
    Revoked,
    /// No such rule in this focus's current session: nothing changed.
    Unknown,
    /// The connection is not one that renders approvals.
    NotPresenter,
}

impl AnswerResult {
    /// The refusal frame's fields, or `None` if the answer was applied.
    pub fn refusal(&self) -> Option<(AnswerRefusal, Option<&str>)> {
        match self {
            Self::Applied { .. } => None,
            Self::AlreadyResolved { outcome } => {
                Some((AnswerRefusal::AlreadyResolved, Some(outcome)))
            }
            Self::UnknownRequest => Some((AnswerRefusal::UnknownRequest, None)),
            Self::NotPresenter => Some((AnswerRefusal::NotOperatorApp, None)),
            Self::InvalidAnswer => Some((AnswerRefusal::InvalidAnswer, None)),
            Self::InvalidRule => Some((AnswerRefusal::InvalidRule, None)),
            Self::RuleRefused(_) => Some((AnswerRefusal::RuleRefused, None)),
            Self::RuleWriteFailed => Some((AnswerRefusal::RuleWriteFailed, None)),
            Self::RulesQuarantined => Some((AnswerRefusal::RulesQuarantined, None)),
            Self::RuleLimit => Some((AnswerRefusal::RuleLimit, None)),
        }
    }

    /// Why an `allow_always` was refused, in words for the card.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::RuleRefused(why) => Some(why),
            _ => None,
        }
    }
}

/// What the session's reader tells the broker.
#[derive(Debug)]
pub enum Incoming {
    /// A `can_use_tool` request; `value` is the CLI's `request` object.
    Request {
        tag: String,
        generation: u64,
        cli_request_id: String,
        value: Value,
    },
    /// The CLI withdrew a request.
    Cancel { tag: String, cli_request_id: String },
    /// The session's process is gone.
    Gone {
        tag: String,
        generation: u64,
        reason: String,
    },
}

// ── the broker ────────────────────────────────────────────────────────────────

/// A handle to the daemon's broker. Clones share everything.
#[derive(Clone)]
pub struct ApprovalBroker {
    inner: Arc<Inner>,
}

struct Inner {
    audit: AuditLog,
    parts: BrokerParts,
    state: Mutex<State>,
    tx: Mutex<Option<Sender<Job>>>,
    /// The runtime the timer tasks run on (captured when one is known).
    runtime: Mutex<Option<tokio::runtime::Handle>>,
    /// Where approval frames are broadcast (the daemon's frame channel), once known.
    events: Mutex<Option<broadcast::Sender<ServerMsg>>>,
    /// Bumped whenever a presenter connects or the last one leaves: a grace timer
    /// acts only if nothing changed since it was armed.
    grace_epoch: AtomicU64,
    /// The home directory `~/` in a session rule means (the user's; tests set their own).
    home: Mutex<PathBuf>,
    /// The persisted rules (AP6), once opened ([`ApprovalBroker::attach_rules_store`]).
    persisted: Mutex<Option<Arc<RulesStore>>>,
    /// The file system the consequence preview reads (the real one; tests inject theirs).
    preview_fs: Mutex<Arc<dyn PreviewFs>>,
    /// Preview walks in flight (this broker's own count).
    preview_slots: rules::HelperCount,
    /// Rule-matching and candidate helper threads in flight (this broker's own count).
    rule_slots: rules::HelperCount,
    /// How long the worker waits for the quick pass (and the quick pass's own budget).
    preview_quick_wait: Mutex<std::time::Duration>,
    /// [`RULE_MATCH_TIMEOUT`], a field so tests can lift it.
    rule_timeout: Mutex<std::time::Duration>,
    /// Counts the Perri run policy's denials (the runner reads it).
    perri_run_denials: Mutex<Option<Arc<crate::perri_run::DenyCounter>>>,
    weak: Weak<Inner>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Registered>,
    pending: HashMap<String, Pending>,
    next_generation: u64,
    /// The daemon is shutting down: whatever arrives now is denied `restart`.
    closing: bool,
    /// tag → tool name of the request that was pending at a crash.
    notes: BTreeMap<String, String>,
    /// How the most recent held requests ended (`request_id → outcome`), so a
    /// late answer is told what happened. Oldest first in `ended_order`.
    ended: HashMap<String, String>,
    ended_order: VecDeque<String>,
    /// The session rules the human created, by the process they were created in
    /// `(tag, generation)`: a rule can never match another process.
    session_rules: HashMap<(String, u64), Vec<SessionRule>>,
    /// The last endings of held requests per tag (memory only), for the
    /// stall and question projection on a device's attach.
    recent: HashMap<String, VecDeque<RecentEnding>>,
}

/// How many endings per tag are remembered, and for how long.
const RECENT_ENDINGS_PER_TAG: usize = 32;
const RECENT_ENDINGS_TTL: Duration = Duration::from_secs(600);

#[derive(Clone)]
struct RecentEnding {
    at: Instant,
    summary: EndingSummary,
}

/// How a held request ended, as a device's attach is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndingSummary {
    pub request_id: String,
    pub tool_use_id: Option<String>,
    /// The tool's own name (`Bash`, `AskUserQuestion`, ...).
    pub tool_name: String,
    /// The request was an answerable `AskUserQuestion`, not a tool-permission prompt.
    pub question: bool,
    /// The tool's display name, at most 64 characters.
    pub tool: String,
    /// What the card names (see [`stall_subject`]); not yet redacted.
    pub target: String,
    /// The audit name of the outcome (`allowed_once`, `answered`, `denied`, ...).
    pub outcome: String,
    /// The Act device that answered (its name); `None`: not a device (the Mac).
    pub by: Option<String>,
    /// The option chosen, for an answered question.
    pub choice: Option<String>,
}

/// What [`ApprovalBroker::answer_questions_from_device`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceAnswerResult {
    /// The device's answer ended the request (`outcome` is `answered`, or
    /// `cancelled` / `deny_write_failed` if the session was gone).
    Applied { outcome: String },
    /// No held request has this tool-use id.
    NotFound,
    /// The held request belongs to another focus.
    WrongTag,
    /// The held request is not an answerable `AskUserQuestion`.
    NotAQuestion,
    /// Not exactly one single-select question.
    NotAnswerable,
    /// The option does not fit the request's own question.
    InvalidAnswer,
    /// Someone else answered first: who (a device's name; `None`: the Mac) and what.
    AlreadyAnswered {
        by: Option<String>,
        choice: Option<String>,
    },
    /// The request ended some other way (denied, timed out, session gone).
    Ended { outcome: String },
}

/// What a device may answer a held tool-permission prompt: two values, and the
/// broker maps each to its own decision (a device never supplies a
/// [`DecisionKind`], a rule or a note).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceDecision {
    AllowOnce,
    Deny,
}

impl DeviceDecision {
    /// The wire name (`DeviceActResult.choice`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::Deny => "deny",
        }
    }
}

/// What a device's signed approve names, as the satellite hands it to the broker.
#[derive(Debug, Clone)]
pub struct DeviceApprove<'a> {
    pub tag: &'a str,
    pub card_id: &'a str,
    pub nonce: &'a str,
    pub card_digest: &'a str,
    /// When the device signed it.
    pub signed_at_ms: u64,
    /// An Allow signed before this was signed before the gate last opened for
    /// the device (or while its cards were withdrawn): refused as a changed
    /// request, with no clock tolerance. 0: no limit. Not applied to a Deny.
    pub not_before_ms: u64,
    pub decision: DeviceDecision,
    pub device_name: &'a str,
    pub device_kind: crate::ipc::devices::DeviceKind,
}

/// What [`ApprovalBroker::answer_from_device`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceApproveResult {
    /// The device's answer ended the request (`outcome`: `allowed_once` or `denied`).
    Applied { outcome: String },
    /// Someone else answered first: who (a device's name; `None`: the Mac) and what.
    AnsweredElsewhere {
        by: Option<String>,
        choice: Option<DeviceDecision>,
    },
    /// The request ended by the 15-minute timeout.
    TimedOut,
    /// Nothing held, and nothing recently ended, has this card id.
    NotPending,
    /// The held request is another than the one signed: its nonce, digest or
    /// creation differ, or it was re-issued.
    RequestChanged,
    /// The device signed before the prompt was created, by more than the
    /// 10-second skew the Act tier allows: its clock is behind. Never a
    /// "request changed": the nonce and the digest (which holds the creation
    /// time) are what bind an answer to its request.
    ClockSkew,
    /// An Allow for a Deny-only prompt.
    DenyOnly(super::device::DenyOnly),
    /// The held request belongs to another focus.
    WrongTag,
}

/// The skew tolerated between a device's clock and this Mac's (the Act tier's
/// `ACT_FORWARD_SKEW`: 10 seconds).
const DEVICE_SIGN_SKEW_MS: u64 = 10_000;

/// The first word of a shell command that is not a leading `NAME=value`
/// assignment (quotes are honoured, so a quoted value with spaces is skipped whole).
fn first_command_word(command: &str) -> Option<String> {
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut words = Vec::new();
    for c in command.chars() {
        match quote {
            Some(q) => {
                word.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '\'' || c == '"' => {
                word.push(c);
                quote = Some(c);
            }
            None if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words.into_iter().find(|w| !w.contains('='))
}

/// The tool and target a stall card names: the display name (at most 64
/// characters), and for `Bash` the first word of the command (a leading
/// `NAME=value` assignment is skipped: it may hold a secret), for a file tool
/// its path, for an MCP tool the server and tool names, otherwise nothing.
/// At most 400 characters; callers redact and cap it further.
pub fn stall_subject(wire: &ApprovalRequestWire) -> (String, String) {
    let tool: String = wire.display_name.chars().take(64).collect();
    let target = if wire.tool_name == "Bash" {
        wire.input
            .get("command")
            .and_then(Value::as_str)
            .and_then(first_command_word)
            .unwrap_or_default()
    } else if let Some(mcp) = &wire.mcp {
        format!("{}:{}", mcp.server, mcp.tool)
    } else {
        crate::ipc::stream_json::target_of(&wire.tool_name, &wire.input).unwrap_or_default()
    };
    (tool, target.chars().take(400).collect())
}

impl State {
    fn remember_recent(&mut self, tag: &str, summary: EndingSummary) {
        let now = Instant::now();
        let ring = self.recent.entry(tag.to_owned()).or_default();
        ring.retain(|r| now.saturating_duration_since(r.at) < RECENT_ENDINGS_TTL);
        ring.push_back(RecentEnding { at: now, summary });
        while ring.len() > RECENT_ENDINGS_PER_TAG {
            ring.pop_front();
        }
    }

    /// `tag`'s current session's rules, oldest first.
    fn rules_wire(&self, tag: &str) -> Vec<SessionRuleWire> {
        let Some(generation) = self.sessions.get(tag).map(|r| r.generation) else {
            return Vec::new();
        };
        self.session_rules
            .get(&(tag.to_owned(), generation))
            .map(|rules| rules.iter().map(rule_wire).collect())
            .unwrap_or_default()
    }

    /// Held requests of `tag` still pending.
    fn held_count(&self, tag: &str) -> u32 {
        self.pending
            .values()
            .filter(|p| p.held && p.ident.tag == tag)
            .count() as u32
    }

    fn remember_ended(&mut self, request_id: &str, outcome: &str) {
        if self
            .ended
            .insert(request_id.to_owned(), outcome.to_owned())
            .is_none()
        {
            self.ended_order.push_back(request_id.to_owned());
            while self.ended_order.len() > RECENT_ENDED {
                if let Some(old) = self.ended_order.pop_front() {
                    self.ended.remove(&old);
                }
            }
        }
    }

    /// What a late answer to `request_id` is told: how the held request ended, or
    /// that nobody knows it.
    fn answer_to_ended(&self, request_id: &str) -> AnswerResult {
        match self.ended.get(request_id) {
            Some(outcome) => AnswerResult::AlreadyResolved {
                outcome: outcome.clone(),
            },
            None => AnswerResult::UnknownRequest,
        }
    }

    /// The registration of `tag`'s process `generation`, if that process is still the one registered.
    fn session(&self, tag: &str, generation: u64) -> Option<&Registered> {
        self.sessions
            .get(tag)
            .filter(|r| r.generation == generation)
    }

    /// Who a request from `tag`'s process `generation` belongs to.
    fn ident(&self, request_id: &str, tag: &str, generation: u64, value: &Value) -> Ident {
        let session = self.session(tag, generation).map(|r| &r.info);
        Ident {
            request_id: request_id.to_owned(),
            tag: tag.to_owned(),
            session_id: session.and_then(|s| s.session_id.clone()),
            tool_use_id: value
                .get("tool_use_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            agent: session.map(|s| s.agent.clone()),
            subagent: value
                .get("agent_id")
                .and_then(Value::as_str)
                .map(|id| json!({ "agent_id": id })),
            logged: Arc::new(AtomicBool::new(false)),
        }
    }
}

struct Registered {
    generation: u64,
    info: SessionInfo,
    sink: Arc<dyn SessionSink>,
}

/// A request that has not ended.
struct Pending {
    ident: Ident,
    generation: u64,
    cli_request_id: String,
    arrived: Instant,
    /// Held for a human (a deadline timer is running).
    held: bool,
    /// Aborted when the request ends.
    timers: Timers,
    /// What the CLI sent and when, so an ending that gets there before the worker
    /// can still write the `request` entry (see [`Ident::logged`]).
    raw: Value,
    arrived_at: DateTime<Utc>,
    cwd: Option<PathBuf>,
    /// The tool input as parsed: what an `allow_once` sends back unchanged.
    input: Option<Value>,
    /// What the Mac app was shown (set when the request is held).
    wire: Option<ApprovalRequestWire>,
    /// The session rules this held request offered: the only ones an `allow_session` may name.
    candidates: Vec<Candidate>,
}

/// Tool-use ids the guard is forced to block (tests: a request the matcher would accept,
/// to show the guard really runs first).
#[cfg(any(test, feature = "test-support"))]
fn forced_guard_blocks() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static SET: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    SET.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Make the guard block the request with this `tool_use_id` (tests only).
#[cfg(any(test, feature = "test-support"))]
pub fn force_guard_block_for_test(tool_use_id: &str) {
    forced_guard_blocks().insert(tool_use_id.to_owned());
}

/// The session id a rule is granted under and compared by: the id the request itself
/// carries (a future CLI may add one; today's `can_use_tool` has none), else the id the
/// session was registered with. Grant and match both go through here, so they cannot drift.
fn live_session_id(raw: &Value, registered: Option<&str>) -> Option<String> {
    raw.get("session_id")
        .and_then(Value::as_str)
        .or(registered)
        .map(str::to_owned)
}

/// Who a request belongs to, for the audit entries.
#[derive(Clone)]
struct Ident {
    request_id: String,
    tag: String,
    session_id: Option<String>,
    tool_use_id: Option<String>,
    agent: Option<String>,
    subagent: Option<Value>,
    /// The `request` entry has been written (by the worker, or by an ending that
    /// came first). Whoever flips it writes the entry, so there is exactly one,
    /// and it precedes the outcome in the file.
    logged: Arc<AtomicBool>,
}

#[derive(Default)]
struct Timers(Vec<AbortHandle>);

impl Drop for Timers {
    fn drop(&mut self) {
        for t in &self.0 {
            t.abort();
        }
    }
}

enum Job {
    Request {
        request_id: String,
        arrived_at: DateTime<Utc>,
        ident: Ident,
        generation: u64,
        value: Value,
    },
    Cancel {
        tag: String,
        cli_request_id: String,
    },
    Gone {
        tag: String,
        generation: u64,
        reason: String,
    },
    Stop,
}

#[derive(Clone, Copy)]
enum Timer {
    /// Not held after [`ARRIVAL_WATCHDOG`]: force-deny.
    Arrival,
    /// A held request reached its deadline: `timed_out`.
    Deadline,
    /// Still not ended [`WATCHDOG_GRACE`] after the deadline: force-deny.
    Final,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ApprovalBroker {
    /// A broker over the store at `paths`, with the production parts.
    pub fn open(paths: &ApprovalsPaths) -> io::Result<Self> {
        Ok(Self::new(
            AuditLog::open(paths.dir())?,
            BrokerParts::system(),
        ))
    }

    /// A broker over `audit` with the given parts. Spawns its worker thread.
    pub fn new(audit: AuditLog, parts: BrokerParts) -> Self {
        let (tx, rx) = mpsc::channel();
        let notes = read_notes(audit.dir());
        let inner = Arc::new_cyclic(|weak| Inner {
            audit,
            parts,
            state: Mutex::new(State {
                notes,
                ..State::default()
            }),
            tx: Mutex::new(Some(tx)),
            runtime: Mutex::new(tokio::runtime::Handle::try_current().ok()),
            events: Mutex::new(None),
            grace_epoch: AtomicU64::new(0),
            home: Mutex::new(
                dirs_next::home_dir().unwrap_or_else(|| PathBuf::from("/nonexistent-home")),
            ),
            persisted: Mutex::new(None),
            preview_fs: Mutex::new(Arc::new(RealFs)),
            preview_slots: rules::HelperCount::default(),
            rule_slots: rules::HelperCount::default(),
            preview_quick_wait: Mutex::new(PREVIEW_QUICK_WAIT),
            rule_timeout: Mutex::new(RULE_MATCH_TIMEOUT),
            perri_run_denials: Mutex::new(None),
            weak: weak.clone(),
        });
        let worker = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("approval-broker".into())
            .spawn(move || run_worker(worker, rx))
            .expect("spawn the approval broker thread");
        Self { inner }
    }

    /// Note every Perri run policy denial in `counter` (the run gives each
    /// decision the denials since the previous one).
    pub fn set_perri_run_denials(&self, counter: Arc<crate::perri_run::DenyCounter>) {
        *lock(&self.inner.perri_run_denials) = Some(counter);
    }

    /// The audit store this broker writes.
    pub fn audit(&self) -> &AuditLog {
        &self.inner.audit
    }

    /// A session's process is up and can be answered. Returns its generation:
    /// the number every later call about this process carries, so a request from
    /// an old process can never be answered on a new one.
    pub fn register_session(&self, info: SessionInfo, sink: Arc<dyn SessionSink>) -> u64 {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            *lock(&self.inner.runtime) = Some(handle);
        }
        let tag = info.tag.clone();
        let generation = {
            let mut st = lock(&self.inner.state);
            st.next_generation += 1;
            let generation = st.next_generation;
            st.sessions.insert(
                info.tag.clone(),
                Registered {
                    generation,
                    info,
                    sink,
                },
            );
            generation
        };
        // A rule of an earlier process of this focus is gone, whether or not its
        // `session_gone` was ever delivered.
        self.inner
            .drop_session_rules(|(t, g)| *t == tag && *g != generation, "session_ended");
        generation
    }

    /// Hand a session's frame to the broker without waiting for anything. `Err`
    /// gives the frame back when the broker cannot take it (its worker is gone):
    /// the caller must then answer a request itself.
    #[allow(clippy::result_large_err)] // the rejected frame goes back to the caller
    pub fn submit(&self, incoming: Incoming) -> Result<(), Incoming> {
        match incoming {
            Incoming::Request {
                tag,
                generation,
                cli_request_id,
                value,
            } => {
                let request_id = uuid::Uuid::new_v4().to_string();
                let arrived_at = Utc::now();
                let ident = self.inner.register_request(
                    &request_id,
                    &tag,
                    generation,
                    &cli_request_id,
                    &value,
                    arrived_at,
                );
                let job = Job::Request {
                    request_id: request_id.clone(),
                    arrived_at,
                    ident,
                    generation,
                    value,
                };
                self.inner.send(job).map_err(|job| {
                    // Not taken: forget it (the caller answers), and stop its watchdog.
                    lock(&self.inner.state).pending.remove(&request_id);
                    match job {
                        Job::Request { value, .. } => Incoming::Request {
                            tag,
                            generation,
                            cli_request_id,
                            value,
                        },
                        _ => unreachable!("a request job comes back as a request"),
                    }
                })
            }
            Incoming::Cancel {
                tag,
                cli_request_id,
            } => self
                .inner
                .send(Job::Cancel {
                    tag: tag.clone(),
                    cli_request_id: cli_request_id.clone(),
                })
                .map_err(|_| Incoming::Cancel {
                    tag,
                    cli_request_id,
                }),
            Incoming::Gone {
                tag,
                generation,
                reason,
            } => self
                .inner
                .send(Job::Gone {
                    tag: tag.clone(),
                    generation,
                    reason: reason.clone(),
                })
                .map_err(|_| Incoming::Gone {
                    tag,
                    generation,
                    reason,
                }),
        }
    }

    /// A request the reader had to deny itself because [`Self::submit`] failed:
    /// log it so it is not missing from the record. The `request` entry is written,
    /// then `answer` (the reader's write of the deny), then the `outcome`:
    /// `approval_unavailable`, or `deny_write_failed` if `answer` failed.
    pub fn record_unqueued_denial(
        &self,
        tag: &str,
        generation: u64,
        value: &Value,
        answer: impl FnOnce() -> io::Result<()>,
    ) {
        let request_id = uuid::Uuid::new_v4().to_string();
        let (ident, cwd) = {
            let st = lock(&self.inner.state);
            let cwd = st.session(tag, generation).and_then(|r| r.info.cwd.clone());
            (st.ident(&request_id, tag, generation, value), cwd)
        };
        let parsed = PermissionRequest::from_cli(value);
        self.inner.append(entry(
            request_event(&parsed, value, cwd.as_deref(), &*self.inner.parts.settings),
            &ident,
            Utc::now(),
        ));
        self.inner
            .answer_and_log(&ident, Ending::unavailable(), answer);
    }

    /// A permission request the reader could not read (nested too deep, too large,
    /// malformed, an id that is not a string) but could identify, and denied itself.
    /// `tool_name` is what the reader could still make out. Logged as `request`, then
    /// `answer`, then `outcome: invalid_request` (or `deny_write_failed`).
    pub fn record_unreadable_denial(
        &self,
        tag: &str,
        generation: u64,
        tool_name: Option<&str>,
        answer: impl FnOnce() -> io::Result<()>,
    ) {
        let request_id = uuid::Uuid::new_v4().to_string();
        let ident = lock(&self.inner.state).ident(&request_id, tag, generation, &Value::Null);
        self.inner.append(entry(
            Event::Request {
                tool_name: tool_name.unwrap_or("unknown").to_owned(),
                input: Value::Null,
                display_text: None,
                reason: Some(json!({
                    "kind": "other",
                    "text": "Unreadable request: too large, nested too deeply or malformed to read",
                })),
                flags: None,
                options: Some(json!([])),
                cli_request: None,
            },
            &ident,
            Utc::now(),
        ));
        self.inner.answer_and_log(
            &ident,
            Ending::deny(Outcome::InvalidRequest, INVALID_REQUEST_MESSAGE),
            answer,
        );
    }

    /// A permission request the reader could not even identify (no request id to
    /// answer under): one `outcome: request_unparseable` entry for the session, with
    /// no request id. Nothing of the line is recorded.
    pub fn record_unparseable(&self, tag: &str, generation: u64) {
        let ident = lock(&self.inner.state).ident("", tag, generation, &Value::Null);
        let mut e = entry(
            Event::Outcome {
                outcome: "request_unparseable".into(),
                rule: None,
                by_window: None,
                latency_ms: None,
                watchdog: false,
            },
            &ident,
            Utc::now(),
        );
        e.request_id = None;
        self.inner.append(e);
    }

    /// The CLI withdrew request `cli_request_id`: `withdrawn`, nothing written.
    pub fn on_cancel(&self, tag: &str, cli_request_id: &str) {
        self.inner.cancel(tag, cli_request_id);
    }

    /// The session's process is gone (stopped, restarted, cleared, exited): every
    /// request of that process still pending ends `cancelled`, with nothing
    /// written, and the sink is forgotten.
    pub fn on_session_gone(&self, tag: &str, generation: u64, reason: &str) {
        self.inner.session_gone(tag, generation, reason);
    }

    /// The daemon is shutting down: deny every pending request `restart` (written
    /// before this returns) and refuse new ones. Returns the `(tag, tool_use_id)`
    /// of each deny that was written, so the caller can wait for the CLI to act on it.
    pub fn deny_all_for_shutdown(&self) -> Vec<(String, String)> {
        let ids: Vec<String> = {
            let mut st = lock(&self.inner.state);
            st.closing = true;
            st.pending.keys().cloned().collect()
        };
        let mut written = Vec::new();
        for id in ids {
            if let Some(done) = self
                .inner
                .finish(&id, Ending::deny(Outcome::Restart, RESTART_MESSAGE))
            {
                if let (true, Some(tool_use_id)) = (done.wrote, done.tool_use_id) {
                    written.push((done.tag, tool_use_id));
                }
            }
        }
        self.inner.drop_session_rules(|_| true, "session_ended");
        if let Some(store) = self.inner.rules_store() {
            if let Err(e) = store.flush() {
                warn!("could not write the rules' use counts: {e}");
            }
        }
        written
    }

    /// At daemon start: every `request` entry without an `outcome` was pending
    /// when the daemon died. Each gets `outcome: restart_crash`, and its focus is
    /// remembered so the agent's next message carries a note
    /// ([`Self::take_restart_note`]). Returns how many were reconciled.
    pub fn startup_reconcile(&self, now: DateTime<Utc>) -> io::Result<usize> {
        let since = now - chrono::Duration::days(super::audit::RETENTION_DAYS + 1);
        let range = since..now + chrono::Duration::days(1);
        // Two passes over the files, each line by line: the log can hold 90 days of
        // entries with full inputs, and only the ids and a few fields are kept.
        let mut ended = std::collections::HashSet::new();
        self.inner.audit.for_each(
            range.clone(),
            &AuditFilter {
                tag: None,
                event: Some("outcome".into()),
            },
            |e| {
                ended.extend(e.request_id);
            },
        )?;
        // Only what the `restart_crash` outcome needs is kept of each unresolved request.
        let mut unresolved: Vec<(Entry, String)> = Vec::new();
        self.inner.audit.for_each(
            range,
            &AuditFilter {
                tag: None,
                event: Some("request".into()),
            },
            |e| {
                let Event::Request { tool_name, .. } = &e.event else {
                    return;
                };
                let Some(request_id) = e.request_id.as_deref().filter(|id| !ended.contains(*id))
                else {
                    return;
                };
                let mut outcome = Entry::new(
                    Event::Outcome {
                        outcome: Outcome::RestartCrash.as_str().into(),
                        rule: None,
                        by_window: None,
                        latency_ms: None,
                        watchdog: false,
                    },
                    now,
                );
                outcome.request_id = Some(request_id.to_owned());
                outcome.tag = e.tag.clone();
                outcome.session_id = e.session_id.clone();
                outcome.tool_use_id = e.tool_use_id.clone();
                outcome.agent = e.agent.clone();
                outcome.subagent = e.subagent.clone();
                unresolved.push((outcome, tool_name.clone()));
            },
        )?;
        let mut count = 0;
        let mut notes = Vec::new();
        for (outcome, tool_name) in unresolved {
            if let Err(e) = self.inner.audit.append(&outcome) {
                // Left unresolved: the next start tries again.
                warn!(request_id = ?outcome.request_id, "could not write restart_crash: {e}");
                continue;
            }
            count += 1;
            if let Some(tag) = outcome.tag {
                notes.push((tag, tool_name));
            }
        }
        if !notes.is_empty() {
            let all = {
                let mut st = lock(&self.inner.state);
                for (tag, tool) in notes {
                    st.notes.entry(tag).or_insert(tool);
                }
                st.notes.clone()
            };
            write_notes(self.inner.audit.dir(), &all)?;
        }
        Ok(count)
    }

    /// The note for `tag`, once: the line an agent is told after a crash left
    /// one of its requests pending. `None` if there is none (or it was taken).
    pub fn take_restart_note(&self, tag: &str) -> Option<String> {
        let note = self.peek_restart_note(tag)?;
        self.discard_restart_note(tag);
        Some(note)
    }

    /// [`Self::take_restart_note`] without forgetting it: for a caller that
    /// discards it only once the agent has been told.
    pub fn peek_restart_note(&self, tag: &str) -> Option<String> {
        lock(&self.inner.state)
            .notes
            .get(tag)
            .map(|tool| restart_note_text(tool))
    }

    /// Forget the note for `tag` (the agent has been told).
    pub fn discard_restart_note(&self, tag: &str) {
        let remaining = {
            let mut st = lock(&self.inner.state);
            st.notes.remove(tag).is_some().then(|| st.notes.clone())
        };
        if let Some(Err(e)) = remaining.map(|notes| write_notes(self.inner.audit.dir(), &notes)) {
            warn!(tag, "could not update {RESTART_NOTES_FILE}: {e}");
        }
    }

    /// One page of the audit log, newest first. Read-only.
    pub fn log_query(
        &self,
        q: &super::audit::LogQuery,
    ) -> Result<super::audit::LogPage, super::audit::LogError> {
        self.inner.audit.query(q, Utc::now())
    }

    /// One audit entry in full (`id` is a request id or an entry id). Read-only.
    pub fn log_entry(
        &self,
        id: &str,
        ts_ms: Option<i64>,
    ) -> io::Result<Option<super::audit::LogDetail>> {
        let hint = ts_ms.and_then(DateTime::<Utc>::from_timestamp_millis);
        self.inner.audit.entry_detail_near(id, hint, Utc::now())
    }

    /// Delete audit files past retention ([`AuditLog::sweep`]).
    pub fn sweep(&self, now: DateTime<Utc>) -> io::Result<usize> {
        self.inner.audit.sweep(now)
    }

    // ── the app side ─────────────────────────────────────────────────────────

    /// Where the approval frames are broadcast: the daemon's frame channel. The
    /// server connects it when it binds; nothing is broadcast before then.
    pub fn configure_broadcast(&self, tx: broadcast::Sender<ServerMsg>) {
        *lock(&self.inner.events) = Some(tx);
    }

    /// The connection sets the server keeps current.
    pub fn presenters(&self) -> &ApprovalPresenters {
        &self.inner.parts.presenters
    }

    /// Is a verified Mac app that renders approvals connected?
    pub fn has_approval_presenter(&self) -> bool {
        self.inner.parts.presenters.has_presenter()
    }

    /// Connection `conn` was verified as the Mac app (it may not render approvals).
    pub fn app_connected(&self, conn: &str) {
        self.inner.parts.presenters.add_app(conn);
    }

    /// Connection `conn` (a verified app) renders approvals: held requests can
    /// now be shown. Returns the requests already held, for the connection's
    /// `approvals_snapshot`. Any grace period running for a departed presenter ends.
    pub fn presenter_connected(&self, conn: &str) -> Vec<ApprovalRequestWire> {
        self.inner.parts.presenters.add_presenter(conn);
        self.inner.grace_epoch.fetch_add(1, Ordering::SeqCst);
        self.snapshot()
    }

    /// Connection `conn` resubscribed without `renders_approvals`: it stops being a
    /// presenter (it stays a verified app). If it was the last one, held requests
    /// get [`PRESENTER_GRACE`], as when it disconnects.
    pub fn presenter_revoked(&self, conn: &str) {
        if self.inner.parts.presenters.remove_presenter(conn) && !self.has_approval_presenter() {
            self.presenter_lost();
        }
    }

    /// Connection `conn` is gone. If it was the last presenter, held requests
    /// get [`PRESENTER_GRACE`] for one to reconnect, then are denied `no_app`.
    pub fn app_disconnected(&self, conn: &str) {
        if self.inner.parts.presenters.remove(conn) && !self.has_approval_presenter() {
            self.presenter_lost();
        }
    }

    /// The last presenter left: start the grace period. ([`Self::app_disconnected`]
    /// does this; it is public for a [`Presenter`] that is not [`ApprovalPresenters`].)
    pub fn presenter_lost(&self) {
        self.inner.arm_presenter_grace();
    }

    /// Every request held for a human, oldest first.
    ///
    /// The result always fits one frame: requests (oldest first) are added until the
    /// next would push the frame past the limit, and each one left out is denied
    /// `too_large`, never dropped silently.
    pub fn snapshot(&self) -> Vec<ApprovalRequestWire> {
        let mut wires: Vec<ApprovalRequestWire> = lock(&self.inner.state)
            .pending
            .values()
            .filter(|p| p.held)
            .filter_map(|p| p.wire.clone())
            .collect();
        wires.sort_by_key(|w| w.created_at_ms);
        let mut used = 0usize;
        let mut kept = Vec::with_capacity(wires.len());
        for wire in wires {
            let size = wire_len(&wire);
            if used + size > MAX_FRAME_LEN - FRAME_MARGIN {
                self.inner.finish(
                    &wire.request_id,
                    Ending::deny(Outcome::TooLarge, TOO_LARGE_MESSAGE),
                );
            } else {
                used += size;
                kept.push(wire);
            }
        }
        kept
    }

    /// The requests held for a human on `tag`, oldest first: a read-only
    /// view for a device's attach (it ends nothing, unlike [`Self::snapshot`]).
    /// Per focus tag, how many requests are held for a human right now (tags
    /// with none are left out), in tag order.
    pub fn held_counts(&self) -> Vec<(String, u32)> {
        let mut counts: std::collections::BTreeMap<String, u32> = Default::default();
        for p in lock(&self.inner.state).pending.values().filter(|p| p.held) {
            *counts.entry(p.ident.tag.clone()).or_default() += 1;
        }
        counts.into_iter().collect()
    }

    pub fn held_for_tag(&self, tag: &str) -> Vec<ApprovalRequestWire> {
        let mut wires: Vec<ApprovalRequestWire> = lock(&self.inner.state)
            .pending
            .values()
            .filter(|p| p.held && p.ident.tag == tag)
            .filter_map(|p| p.wire.clone())
            .collect();
        wires.sort_by_key(|w| w.created_at_ms);
        wires
    }

    /// The human's answer to held request `request_id`, from window `window_id`
    /// of connection `conn_key` (the server has already checked the connection is
    /// the verified app). The first answer ends the request and is the only one
    /// ever written; every later one is told what happened.
    pub fn answer(
        &self,
        request_id: &str,
        decision: &ApprovalDecision,
        window_id: &str,
        conn_key: &str,
    ) -> AnswerResult {
        // Only a connection the request was shown to answers it.
        if !self.inner.parts.presenters.is_presenter(conn_key) {
            return AnswerResult::NotPresenter;
        }
        let window_id = sanitize_string(window_id);
        let window_id = window_id.as_str();
        let (input, answerable) = {
            let st = lock(&self.inner.state);
            match st.pending.get(request_id) {
                Some(p) if p.held => (
                    p.input.clone(),
                    p.wire
                        .as_ref()
                        .is_some_and(|w| w.options.contains(&ApprovalOption::AnswerQuestions)),
                ),
                Some(_) => (None, false),
                None => return st.answer_to_ended(request_id),
            }
        };
        let Some(input) = input else {
            return AnswerResult::UnknownRequest;
        };
        let note = decision.note.as_deref().and_then(clean_note);
        let ending = match decision.kind {
            DecisionKind::AllowOnce if answerable => {
                // Allowing a question as-is would forward the agent's own input, which can carry
                // `answers`/`annotations` the CLI reads as the person's words. Only an answer ends it.
                debug!(
                    conn_key,
                    request_id, "allow_once refused: a question is answered, not allowed"
                );
                return AnswerResult::InvalidAnswer;
            }
            DecisionKind::AllowOnce => Ending::allow_once(input, window_id),
            DecisionKind::Deny => Ending::denied(note.as_deref(), false, window_id),
            DecisionKind::DenyAndStop => Ending::denied(note.as_deref(), true, window_id),
            DecisionKind::AllowSession => {
                // Only a candidate this very request offered, with its exact text: anything
                // else leaves the request held, sends nothing and creates no rule.
                let Some(choice) = self
                    .inner
                    .session_rule_choice(request_id, decision, window_id)
                else {
                    debug!(
                        conn_key,
                        request_id, "allow_session refused: not one of the request's candidates"
                    );
                    return AnswerResult::InvalidRule;
                };
                let ending = Ending::allowed_for_session(
                    input,
                    window_id,
                    rules::rule_identity(&choice.rule),
                );
                return self.finish_allow_session(request_id, ending, choice, conn_key);
            }
            DecisionKind::AllowAlways => {
                return self.answer_allow_always(request_id, decision, input, window_id, conn_key);
            }
            DecisionKind::AnswerQuestions => {
                // Only a request the daemon itself listed as answerable, and only with answers
                // that fit its questions: anything else leaves the request held and sends nothing.
                let built = match (answerable, decision.answers.as_deref()) {
                    (true, Some(answers)) => questions::updated_input(&input, answers),
                    _ => Err(questions::AnswerError::NotAnswerable),
                };
                match built {
                    Ok(updated) => {
                        let mut ending = Ending::answered(updated, window_id);
                        ending.choice = decision.answers.as_deref().and_then(first_choice);
                        ending
                    }
                    Err(why) => {
                        debug!(
                            conn_key,
                            request_id,
                            ?why,
                            "answer refused: it does not fit the questions"
                        );
                        return AnswerResult::InvalidAnswer;
                    }
                }
            }
        };
        match self.inner.finish(request_id, ending) {
            Some(done) => {
                debug!(
                    conn_key,
                    request_id,
                    outcome = done.outcome.as_str(),
                    "approval answered"
                );
                AnswerResult::Applied {
                    outcome: done.outcome.as_str().to_owned(),
                }
            }
            // Another answer (or the timeout, or the app quitting) got there between
            // the look above and the removal.
            None => lock(&self.inner.state).answer_to_ended(request_id),
        }
    }

    /// An Act device's answer to the held `AskUserQuestion` request with
    /// `tool_use_id` on `tag`: `answers` must fit its one single-select
    /// question. The only path from a device to an allow, and it builds the
    /// answer itself: a device never names a decision kind, and a held request
    /// of any other tool is refused (`NotAQuestion`) and stays held. The first
    /// answer wins, as in [`Self::answer`]; a late one is told who answered.
    pub fn answer_questions_from_device(
        &self,
        tag: &str,
        tool_use_id: &str,
        answers: Vec<QuestionAnswer>,
        device_name: &str,
    ) -> DeviceAnswerResult {
        let held = {
            let st = lock(&self.inner.state);
            let found = st
                .pending
                .iter()
                .find(|(_, p)| p.held && p.ident.tool_use_id.as_deref() == Some(tool_use_id))
                .map(|(id, p)| {
                    (
                        id.clone(),
                        p.ident.tag.clone(),
                        p.input.clone(),
                        p.wire.clone(),
                    )
                });
            match found {
                Some(found) => found,
                None => {
                    return match st
                        .recent
                        .get(tag)
                        .and_then(|r| {
                            r.iter()
                                .rev()
                                .find(|r| r.summary.tool_use_id.as_deref() == Some(tool_use_id))
                        })
                        .map(|r| r.summary.clone())
                    {
                        Some(done) if done.outcome == Outcome::Answered.as_str() => {
                            DeviceAnswerResult::AlreadyAnswered {
                                by: done.by,
                                choice: done.choice,
                            }
                        }
                        Some(done) => DeviceAnswerResult::Ended {
                            outcome: done.outcome,
                        },
                        None => DeviceAnswerResult::NotFound,
                    };
                }
            }
        };
        let (request_id, held_tag, input, wire) = held;
        if held_tag != tag {
            return DeviceAnswerResult::WrongTag;
        }
        let is_question = wire.as_ref().is_some_and(is_answerable_question);
        let parsed = input.as_ref().and_then(questions::parse_questions);
        let (true, Some(input), Some(parsed)) = (is_question, input.as_ref(), parsed) else {
            return DeviceAnswerResult::NotAQuestion;
        };
        if parsed.len() != 1 || parsed[0].multi_select {
            return DeviceAnswerResult::NotAnswerable;
        }
        // One choice from the question's own options; no free text.
        let fits = answers.len() == 1
            && answers[0].other.is_none()
            && answers[0].question == parsed[0].question
            && answers[0].selected.len() == 1;
        if !fits {
            return DeviceAnswerResult::InvalidAnswer;
        }
        let choice = answers[0].selected[0].clone();
        let Ok(updated) = questions::updated_input(input, &answers) else {
            return DeviceAnswerResult::InvalidAnswer;
        };
        let name = sanitize_string(device_name);
        let mut ending = Ending::answered(updated, &format!("device:{name}"));
        ending.by_device = Some(name.clone());
        ending.choice = Some(choice);
        match self.inner.finish(&request_id, ending) {
            Some(done) => DeviceAnswerResult::Applied {
                outcome: done.outcome.as_str().to_owned(),
            },
            // Another answer got there between the look above and the removal.
            None => {
                let st = lock(&self.inner.state);
                match st.ended.get(&request_id) {
                    Some(outcome) if outcome == Outcome::Answered.as_str() => st
                        .recent
                        .get(tag)
                        .and_then(|r| r.iter().rev().find(|r| r.summary.request_id == request_id))
                        .map_or(
                            DeviceAnswerResult::AlreadyAnswered {
                                by: None,
                                choice: None,
                            },
                            |r| DeviceAnswerResult::AlreadyAnswered {
                                by: r.summary.by.clone(),
                                choice: r.summary.choice.clone(),
                            },
                        ),
                    Some(outcome) => DeviceAnswerResult::Ended {
                        outcome: outcome.clone(),
                    },
                    None => DeviceAnswerResult::NotFound,
                }
            }
        }
    }

    /// An accepted Act device's signed Allow once / Deny of the held
    /// tool-permission prompt with card id `req.card_id` on `req.tag`. The
    /// second path from a device to an allow (after the questions-only one),
    /// and it builds the decision itself: the device names one of two values.
    ///
    /// Everything is decided **under the broker's lock**, from the held entry
    /// itself, in one step with its end: the entry is the one the device saw
    /// (nonce, the digest of the request as held now, created before the
    /// signature), an Allow is not for a Deny-only prompt, and no one answered
    /// first. The first answer wins; a later one is told who answered.
    pub fn answer_from_device(&self, req: &DeviceApprove<'_>) -> DeviceApproveResult {
        let found = {
            let st = lock(&self.inner.state);
            st.pending
                .iter()
                .find(|(id, p)| p.held && super::device::card_id(id) == req.card_id)
                .map(|(id, _)| id.clone())
        };
        let Some(request_id) = found else {
            return self.inner.device_ending_of(req.tag, req.card_id);
        };
        let name = sanitize_string(req.device_name);
        let decided = self.inner.finish_with(&request_id, |p| {
            if !p.held {
                return Err(DeviceApproveResult::NotPending);
            }
            if p.ident.tag != req.tag {
                return Err(DeviceApproveResult::WrongTag);
            }
            let (Some(wire), Some(input)) = (p.wire.as_ref(), p.input.as_ref()) else {
                return Err(DeviceApproveResult::NotPending);
            };
            if wire.device_nonce.is_empty()
                || wire.device_nonce.as_str() != req.nonce
                || super::device::digest_of_request(req.device_kind, wire) != req.card_digest
            {
                return Err(DeviceApproveResult::RequestChanged);
            }
            // After the request is known to be the one signed: a phone whose
            // clock is behind is told so, not that the request changed.
            if req.signed_at_ms.saturating_add(DEVICE_SIGN_SKEW_MS) < wire.created_at_ms {
                return Err(DeviceApproveResult::ClockSkew);
            }
            if req.decision == DeviceDecision::AllowOnce && req.signed_at_ms < req.not_before_ms {
                return Err(DeviceApproveResult::RequestChanged);
            }
            if req.decision == DeviceDecision::AllowOnce {
                if let Some(why) = super::device::deny_only_for(req.device_kind, wire) {
                    return Err(DeviceApproveResult::DenyOnly(why));
                }
            }
            let by_window = format!("device:{name}");
            let mut ending = match req.decision {
                DeviceDecision::AllowOnce => Ending::allow_once(input.clone(), &by_window),
                DeviceDecision::Deny => Ending::denied(None, false, &by_window),
            };
            ending.by_device = Some(name.clone());
            ending.choice = Some(req.decision.as_str().to_owned());
            Ok(ending)
        });
        match decided {
            Err(refusal) => refusal,
            Ok(Some(done)) => DeviceApproveResult::Applied {
                outcome: done.outcome.as_str().to_owned(),
            },
            // Another answer got there between the lookup and the removal.
            Ok(None) => self.inner.device_ending_of(req.tag, req.card_id),
        }
    }

    /// Record an approve from a device a satellite refused (no text, ever).
    pub fn record_device_refusal(&self, tag: &str, card_id: &str, device_id: &str, reason: &str) {
        let mut e = Entry::new(
            Event::DeviceApprovalRefused {
                card_id: card_id.to_owned(),
                device_id: device_id.to_owned(),
                reason: reason.to_owned(),
            },
            Utc::now(),
        );
        e.tag = Some(tag.to_owned());
        self.inner.append(e);
    }

    /// Record a change of the "Decisions from devices" switch.
    pub fn record_device_decisions_switched(&self, enabled: bool, by: &str) {
        self.inner.append(Entry::new(
            Event::DeviceDecisionsSwitched {
                enabled,
                by: by.to_owned(),
            },
            Utc::now(),
        ));
    }

    /// Record a change of the "Perri from devices" switch.
    pub fn record_device_perri_switched(&self, enabled: bool, by: &str) {
        self.inner.append(Entry::new(
            Event::DevicePerriSwitched {
                enabled,
                by: by.to_owned(),
            },
            Utc::now(),
        ));
    }

    /// Record a change of the "New sessions from devices" switch.
    pub fn record_device_sessions_switched(&self, enabled: bool, by: &str) {
        self.inner.append(Entry::new(
            Event::DeviceSessionsSwitched {
                enabled,
                by: by.to_owned(),
            },
            Utc::now(),
        ));
    }

    /// Record a change of the "Approvals from devices" switch.
    pub fn record_device_approvals_switched(&self, enabled: bool, by: &str) {
        self.inner.append(Entry::new(
            Event::DeviceApprovalsSwitched {
                enabled,
                by: by.to_owned(),
            },
            Utc::now(),
        ));
    }

    /// The last endings of held requests on `tag` (at most 32 from the last 10
    /// minutes, oldest first), kept in memory only.
    pub fn recent_endings(&self, tag: &str) -> Vec<EndingSummary> {
        let now = Instant::now();
        lock(&self.inner.state)
            .recent
            .get(tag)
            .map(|ring| {
                ring.iter()
                    .filter(|r| now.saturating_duration_since(r.at) < RECENT_ENDINGS_TTL)
                    .map(|r| r.summary.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// End the request with `allow_session`; the rule exists only if the allow was written
    /// and the session process it belongs to is still the registered one.
    fn finish_allow_session(
        &self,
        request_id: &str,
        ending: Ending,
        choice: SessionRuleChoice,
        conn_key: &str,
    ) -> AnswerResult {
        match self.inner.finish(request_id, ending) {
            Some(done) => {
                if done.wrote && done.outcome == Outcome::AllowedForSession {
                    self.inner.insert_session_rule(choice);
                }
                debug!(
                    conn_key,
                    request_id,
                    outcome = done.outcome.as_str(),
                    "approval answered"
                );
                AnswerResult::Applied {
                    outcome: done.outcome.as_str().to_owned(),
                }
            }
            None => lock(&self.inner.state).answer_to_ended(request_id),
        }
    }

    /// The human revoked rule `rule_id` of `tag`'s current session, from `window_id` of
    /// connection `conn_key` (the server has already checked the connection is the verified
    /// app and sent the nonce).
    pub fn revoke_session_rule(
        &self,
        tag: &str,
        rule_id: &str,
        conn_key: &str,
        window_id: &str,
    ) -> RevokeResult {
        if !self.inner.parts.presenters.is_presenter(conn_key) {
            return RevokeResult::NotPresenter;
        }
        let removed = {
            let mut st = lock(&self.inner.state);
            let generation = st.sessions.get(tag).map(|r| r.generation);
            generation.and_then(|generation| {
                let key = (tag.to_owned(), generation);
                let list = st.session_rules.get_mut(&key)?;
                let at = list.iter().position(|r| r.id == rule_id)?;
                let rule = list.remove(at);
                if list.is_empty() {
                    st.session_rules.remove(&key);
                }
                Some((rule, generation))
            })
        };
        let Some((rule, generation)) = removed else {
            return RevokeResult::Unknown;
        };
        self.inner.log_rule_event(
            false,
            tag,
            generation,
            &rule,
            json!({ "reason": "user", "by_window": sanitize_string(window_id) }),
        );
        self.inner.broadcast(self.session_rules_frame(tag));
        RevokeResult::Revoked
    }

    /// `tag`'s active session rules as one frame (the current session's, oldest first).
    pub fn session_rules_frame(&self, tag: &str) -> ServerMsg {
        let st = lock(&self.inner.state);
        ServerMsg::ApprovalSessionRules {
            tag: tag.to_owned(),
            rules: st.rules_wire(tag),
        }
    }

    /// One frame per focus that has rules, for a connection that has just started
    /// rendering approvals.
    pub fn session_rules_replay(&self) -> Vec<ServerMsg> {
        let st = lock(&self.inner.state);
        let mut tags: Vec<&String> = st.session_rules.keys().map(|(t, _)| t).collect();
        tags.sort();
        tags.dedup();
        tags.into_iter()
            .filter_map(|tag| {
                let rules = st.rules_wire(tag);
                (!rules.is_empty()).then(|| ServerMsg::ApprovalSessionRules {
                    tag: tag.clone(),
                    rules,
                })
            })
            .collect()
    }

    /// Open the persisted rules (`rules.json` beside the audit log): load, check the hash,
    /// revalidate every rule. Writes `rules_loaded` (and `rules_quarantined`). Call once at
    /// start, after [`Self::startup_reconcile`].
    pub fn attach_rules_store(&self) -> Option<super::persisted::LoadReport> {
        let home = lock(&self.inner.home).clone();
        let (store, report) = RulesStore::open(self.inner.audit.dir(), &home);
        *lock(&self.inner.persisted) = Some(Arc::new(store));
        self.log_rules_loaded(&report);
        if let Some((reason, sha)) = &report.quarantined {
            self.log_quarantined(reason, sha);
        }
        Some(report)
    }

    fn log_rules_loaded(&self, report: &super::persisted::LoadReport) {
        self.inner.append(Entry::new(
            Event::RulesLoaded {
                active: report.active as u64,
                inactive: report.inactive as u64,
                quarantined: report.quarantined.is_some(),
            },
            Utc::now(),
        ));
    }

    fn log_quarantined(&self, reason: &str, sha: &str) {
        self.inner.append(Entry::new(
            Event::RulesQuarantined {
                reason: sanitize_string(reason),
                file_sha256: sanitize_string(sha),
            },
            Utc::now(),
        ));
    }

    /// The persisted rules and any quarantine as one frame.
    pub fn rules_frame(&self) -> ServerMsg {
        self.inner.rules_frame()
    }

    /// The frames a connection that has just started rendering approvals needs.
    pub fn rules_replay(&self) -> Vec<ServerMsg> {
        if self.inner.rules_store().is_none() {
            return Vec::new();
        }
        vec![self.inner.rules_frame()]
    }

    /// Did the rules file change behind the daemon's back? Called by the watcher; a change
    /// quarantines every persisted rule.
    pub fn rules_external_check(&self) {
        let Some(store) = self.inner.rules_store() else {
            return;
        };
        let home = lock(&self.inner.home).clone();
        match store.check_external(&home) {
            External::Unchanged => {}
            External::Quarantined(reason, sha) => {
                warn!(
                    reason,
                    "the rules file changed outside Nostromo: rules are off"
                );
                self.log_quarantined(&reason, &sha);
                self.inner.broadcast_persisted_rules();
            }
            External::Deleted => self.inner.broadcast_persisted_rules(),
        }
    }

    /// Watch the approvals directory for changes to `rules.json` the daemon did not make.
    /// The caller keeps the returned watcher alive.
    pub fn start_rules_watcher(&self) -> io::Result<notify::RecommendedWatcher> {
        use notify::{RecursiveMode, Watcher};
        let weak = Arc::downgrade(&self.inner);
        let dir = self.inner.audit.dir().to_path_buf();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            let touches = event.paths.iter().any(|p| {
                p.file_name()
                    .is_some_and(|n| n == super::persisted::RULES_FILE)
            });
            if !touches {
                return;
            }
            if let Some(inner) = weak.upgrade() {
                ApprovalBroker { inner }.rules_external_check();
            }
        })
        .map_err(io::Error::other)?;
        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(io::Error::other)?;
        Ok(watcher)
    }

    /// The human removed persisted rule `rule_id` from `window_id` of connection `conn_key`
    /// (the server has already checked the connection is the verified app with its nonce).
    pub fn remove_persisted_rule(
        &self,
        rule_id: &str,
        conn_key: &str,
        window_id: &str,
    ) -> RulesChange {
        self.change_rules(conn_key, RulesChange::Unknown, |store| {
            match store.remove(rule_id) {
                Ok(Some(rule)) => {
                    self.inner.log_persisted_rule(
                        false,
                        &rule,
                        None,
                        json!({ "reason": "user", "by_window": sanitize_string(window_id) }),
                    );
                    RulesChange::Applied
                }
                Ok(None) => RulesChange::Unknown,
                Err(ChangeError::Quarantined) => RulesChange::Quarantined,
                Err(_) => RulesChange::WriteFailed,
            }
        })
    }

    /// The human chose to keep the quarantined rules file they reviewed (`file_sha256`).
    /// Applied only if the file is still exactly that; every rule is revalidated.
    pub fn keep_quarantined(
        &self,
        file_sha256: &str,
        conn_key: &str,
        _window_id: &str,
    ) -> RulesChange {
        self.change_rules(conn_key, RulesChange::NotQuarantined, |store| {
            let home = lock(&self.inner.home).clone();
            match store.keep(file_sha256, &home) {
                Ok(report) => {
                    self.inner.append(Entry::new(
                        Event::RulesKept {
                            file_sha256: sanitize_string(file_sha256),
                        },
                        Utc::now(),
                    ));
                    self.log_rules_loaded(&report);
                    RulesChange::Applied
                }
                Err(ChangeError::NotQuarantined) => RulesChange::NotQuarantined,
                Err(ChangeError::StaleHash) => RulesChange::Stale,
                Err(ChangeError::Unreadable(_)) => RulesChange::Unreadable,
                Err(_) => RulesChange::WriteFailed,
            }
        })
    }

    /// The human discarded the quarantined rules file: it is replaced with an empty rule set.
    pub fn discard_quarantined(&self, conn_key: &str, _window_id: &str) -> RulesChange {
        self.change_rules(conn_key, RulesChange::NotQuarantined, |store| {
            match store.discard() {
                Ok(()) => {
                    self.inner
                        .append(Entry::new(Event::RulesDiscarded {}, Utc::now()));
                    RulesChange::Applied
                }
                Err(ChangeError::NotQuarantined) => RulesChange::NotQuarantined,
                Err(_) => RulesChange::WriteFailed,
            }
        })
    }

    /// The shared frame of a persisted-rules change: only a presenter may change them; with no
    /// store open the answer is `without_store`; whatever happened, every window is shown the
    /// rules as they now are.
    fn change_rules(
        &self,
        conn_key: &str,
        without_store: RulesChange,
        change: impl FnOnce(&RulesStore) -> RulesChange,
    ) -> RulesChange {
        if !self.inner.parts.presenters.is_presenter(conn_key) {
            return RulesChange::NotPresenter;
        }
        let Some(store) = self.inner.rules_store() else {
            return without_store;
        };
        let result = change(&store);
        self.inner.broadcast_persisted_rules();
        result
    }

    /// `allow_always`: write the persisted rule, then allow this one call. The request stays
    /// held (and nothing is written) if any check fails.
    fn answer_allow_always(
        &self,
        request_id: &str,
        decision: &ApprovalDecision,
        input: Value,
        window_id: &str,
        conn_key: &str,
    ) -> AnswerResult {
        let (rule, store, ident) =
            match self.inner.persisted_choice(request_id, decision, window_id) {
                Ok(choice) => choice,
                Err(refusal) => {
                    debug!(conn_key, request_id, ?refusal, "allow_always refused");
                    return refusal;
                }
            };
        match store.add(rule.clone()) {
            Ok(()) => {}
            Err(AddError::Quarantined) => return AnswerResult::RulesQuarantined,
            Err(AddError::Limit) => return AnswerResult::RuleLimit,
            Err(AddError::Write(e)) => {
                warn!("could not write the rules file: {e}");
                return AnswerResult::RuleWriteFailed;
            }
        }
        self.inner
            .log_persisted_rule(true, &rule, Some(&ident.tag), json!({}));
        let ending = Ending::allowed_always(input, window_id, persisted_identity(&rule));
        let result = match self.inner.finish(request_id, ending) {
            Some(done) => {
                // The rule exists only because this very allow was written.
                if !(done.wrote && done.outcome == Outcome::AllowedAlways) {
                    self.inner
                        .undo_persisted(&store, &rule, "allow_not_written");
                }
                AnswerResult::Applied {
                    outcome: done.outcome.as_str().to_owned(),
                }
            }
            None => {
                self.inner.undo_persisted(&store, &rule, "request_ended");
                lock(&self.inner.state).answer_to_ended(request_id)
            }
        };
        self.inner.broadcast_persisted_rules();
        result
    }

    /// Use `home` as the directory `~/` in session rules means. For tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_home_for_test(&self, home: PathBuf) {
        *lock(&self.inner.home) = home;
    }

    /// Read the consequence preview through `fs` instead of the real file system. For tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_preview_fs_for_test(&self, fs: Arc<dyn PreviewFs>) {
        *lock(&self.inner.preview_fs) = fs;
    }

    /// Wait this long (instead of 50 ms) for the quick preview pass, and give that pass the
    /// same budget. For tests that must not depend on the file system's speed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_preview_quick_wait_for_test(&self, wait: std::time::Duration) {
        *lock(&self.inner.preview_quick_wait) = wait;
    }

    /// Wait this long (instead of 500 ms) for session-rule matching and candidate derivation.
    /// For tests that expect a candidate or a match: a slow machine must not look like a hung
    /// mount.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_rule_timeout_for_test(&self, timeout: std::time::Duration) {
        *lock(&self.inner.rule_timeout) = timeout;
    }

    /// Put a hand-built rule on `tag`'s process `generation`, as if the human had created it.
    /// For tests of the matcher's guard ordering and scope; nothing in production calls it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inject_session_rule_for_test(&self, tag: &str, generation: u64, rule: SessionRule) {
        lock(&self.inner.state)
            .session_rules
            .entry((tag.to_owned(), generation))
            .or_default()
            .push(rule);
    }

    /// [`Self::answer`], and if it was not applied: log the refusal (`peer` is
    /// `{trust, pid?, exe?}`) and return the frame that tells the answering window.
    pub fn answer_or_refusal(
        &self,
        request_id: &str,
        decision: &ApprovalDecision,
        window_id: &str,
        conn_key: &str,
        peer: Value,
    ) -> Option<ServerMsg> {
        let result = self.answer(request_id, decision, window_id, conn_key);
        let (code, outcome) = result.refusal()?;
        self.record_refusal(Some(request_id), code.as_str(), peer, None, None);
        Some(ServerMsg::ApprovalAnswerRefused {
            request_id: request_id.to_owned(),
            code,
            outcome: outcome.map(str::to_owned),
            reason: result.reason().map(str::to_owned),
        })
    }

    /// Record in the audit log that an answer (or a report of a refused input) was
    /// not accepted. `peer` is `{trust, pid?, exe?}`.
    pub fn record_refusal(
        &self,
        request_id: Option<&str>,
        code: &str,
        peer: Value,
        channel: Option<RefusalChannel>,
        control: Option<&str>,
    ) {
        let mut e = Entry::new(
            Event::Refusal {
                refusal_code: code.to_owned(),
                peer: Some(peer),
                channel: channel.map(|c| c.as_str().to_owned()),
                control: control.map(sanitize_string),
            },
            Utc::now(),
        );
        e.request_id = request_id.map(sanitize_string);
        self.inner.append(e);
    }

    /// Stop the worker thread, as if it had died: later [`Self::submit`] calls
    /// fail. For tests of the fail-safe.
    #[doc(hidden)]
    pub fn stop_worker_for_test(&self) {
        let _ = self.inner.send(Job::Stop);
        lock(&self.inner.tx).take();
    }
}

impl Inner {
    // `Err` hands the unsent job back; it is large, and this is not a hot path.
    #[allow(clippy::result_large_err)]
    fn send(&self, job: Job) -> Result<(), Job> {
        match lock(&self.tx).as_ref() {
            Some(tx) => tx.send(job).map_err(|e| e.0),
            None => Err(job),
        }
    }

    /// Record a request the moment it arrives, so a watchdog covers it even if
    /// the worker never gets to it.
    fn register_request(
        &self,
        request_id: &str,
        tag: &str,
        generation: u64,
        cli_request_id: &str,
        value: &Value,
        arrived_at: DateTime<Utc>,
    ) -> Ident {
        let mut st = lock(&self.state);
        let ident = st.ident(request_id, tag, generation, value);
        let cwd = st.session(tag, generation).and_then(|r| r.info.cwd.clone());
        let mut timers = Timers::default();
        timers
            .0
            .extend(self.arm(request_id, ARRIVAL_WATCHDOG, Timer::Arrival));
        st.pending.insert(
            request_id.to_owned(),
            Pending {
                ident: ident.clone(),
                generation,
                cli_request_id: cli_request_id.to_owned(),
                arrived: Instant::now(),
                held: false,
                timers,
                raw: value.clone(),
                arrived_at,
                cwd,
                input: None,
                wire: None,
                candidates: Vec::new(),
            },
        );
        ident
    }

    /// Start a timer task that, after `after`, ends or checks request `request_id`.
    /// The work runs on the blocking pool: it writes to disk and to a pipe.
    fn arm(&self, request_id: &str, after: Duration, timer: Timer) -> Option<AbortHandle> {
        let runtime = lock(&self.runtime).clone()?;
        let weak = self.weak.clone();
        let request_id = request_id.to_owned();
        let task = runtime.spawn(async move {
            tokio::time::sleep(after).await;
            let Some(inner) = weak.upgrade() else { return };
            let _ = tokio::task::spawn_blocking(move || inner.on_timer(&request_id, timer)).await;
        });
        Some(task.abort_handle())
    }

    fn on_timer(&self, request_id: &str, timer: Timer) {
        let held = lock(&self.state).pending.get(request_id).map(|p| p.held);
        let Some(held) = held else { return };
        match timer {
            Timer::Arrival if held => {}
            Timer::Arrival | Timer::Final => {
                warn!(
                    request_id,
                    "approval watchdog: request still unresolved, denying it"
                );
                self.finish(request_id, Ending::watchdog());
            }
            Timer::Deadline => {
                self.finish(
                    request_id,
                    Ending::deny(Outcome::TimedOut, TIMED_OUT_MESSAGE),
                );
            }
        }
    }

    /// How the request with `card_id` on `tag` ended, as a device that came
    /// too late is told: who answered, or that it timed out, or nothing.
    fn device_ending_of(&self, tag: &str, card_id: &str) -> DeviceApproveResult {
        let st = lock(&self.state);
        let ended = st.recent.get(tag).and_then(|ring| {
            ring.iter()
                .rev()
                .find(|r| super::device::card_id(&r.summary.request_id) == card_id)
        });
        let Some(done) = ended.map(|r| &r.summary) else {
            return DeviceApproveResult::NotPending;
        };
        let choice = match done.outcome.as_str() {
            "allowed_once" | "allowed_for_session" | "allowed_always" | "answered" => {
                Some(DeviceDecision::AllowOnce)
            }
            "denied" | "denied_and_stopped" => Some(DeviceDecision::Deny),
            _ => None,
        };
        if done.outcome == Outcome::TimedOut.as_str() {
            DeviceApproveResult::TimedOut
        } else if choice.is_some() {
            DeviceApproveResult::AnsweredElsewhere {
                by: done.by.clone(),
                choice,
            }
        } else {
            DeviceApproveResult::NotPending
        }
    }

    /// End a request: answer it (if the ending says to, and the session can still
    /// hear), then log the outcome. `None` if it had already ended.
    fn finish(&self, request_id: &str, ending: Ending) -> Option<Finished> {
        self.finish_with(request_id, |_| Ok::<Ending, Infallible>(ending))
            .unwrap_or_else(|never| match never {})
    }

    /// [`Self::finish`], with the ending decided **under the broker's lock**,
    /// from the pending entry that is about to be removed: `decide` may refuse
    /// (`Err`), and then nothing ends. So a check on the request and its end
    /// are one step: no other answer, timeout or re-issue can come between.
    fn finish_with<E>(
        &self,
        request_id: &str,
        decide: impl FnOnce(&Pending) -> Result<Ending, E>,
    ) -> Result<Option<Finished>, E> {
        let (pending, sink, held_after, ending) = {
            let mut st = lock(&self.state);
            let ending = match st.pending.get(request_id) {
                None => return Ok(None),
                Some(p) => decide(p)?,
            };
            let Some(pending) = st.pending.remove(request_id) else {
                return Ok(None);
            };
            // In the same critical section as the removal, so a second answer
            // that arrives while this one is being written is told what won.
            if pending.held {
                st.remember_ended(request_id, ending.outcome.as_str());
                // The ring too, in the same step: a racing answer must find who won.
                let (tool, target) = pending.wire.as_ref().map(stall_subject).unwrap_or_default();
                let summary = EndingSummary {
                    request_id: request_id.to_owned(),
                    tool_use_id: pending.ident.tool_use_id.clone(),
                    tool_name: pending
                        .wire
                        .as_ref()
                        .map(|w| w.tool_name.clone())
                        .unwrap_or_default(),
                    question: pending.wire.as_ref().is_some_and(is_answerable_question),
                    tool,
                    target,
                    outcome: ending.outcome.as_str().to_owned(),
                    by: ending.by_device.clone(),
                    choice: ending.choice.clone(),
                };
                st.remember_recent(&pending.ident.tag, summary);
            }
            let held_after = st.held_count(&pending.ident.tag);
            let sink = st
                .session(&pending.ident.tag, pending.generation)
                .map(|r| Arc::clone(&r.sink));
            (pending, sink, held_after, ending)
        };
        let recorded = ending.outcome;
        let mut ending = ending;
        let mut outcome = ending.outcome;
        let mut wrote = false;
        if let Some(body) = ending.response() {
            match sink.filter(|s| s.live()) {
                Some(sink) => match sink.respond(&pending.cli_request_id, &body) {
                    Ok(()) => wrote = true,
                    Err(e) => {
                        warn!(tag = %pending.ident.tag, "could not write the answer: {e}");
                        ending = ending.write_failed();
                        outcome = ending.outcome;
                    }
                },
                // The process is gone: say so, and write nothing.
                None => outcome = Outcome::Cancelled,
            }
        }
        if pending.held && outcome != ending.outcome {
            lock(&self.state).remember_ended(request_id, outcome.as_str());
        }
        if pending.held && outcome != recorded {
            // The write failed or the session was gone: the ring says how it really ended.
            let mut st = lock(&self.state);
            if let Some(ring) = st.recent.get_mut(&pending.ident.tag) {
                if let Some(r) = ring
                    .iter_mut()
                    .rev()
                    .find(|r| r.summary.request_id == request_id)
                {
                    r.summary.outcome = outcome.as_str().to_owned();
                    r.summary.by = None;
                    r.summary.choice = None;
                }
            }
        }
        // The worker may not have got to this request (it is stuck, or still queued):
        // the record must not hold an outcome without its request.
        self.log_request_once(
            &pending.ident,
            pending.arrived_at,
            &pending.raw,
            pending.cwd.as_deref(),
        );
        let latency_ms = pending.arrived.elapsed().as_millis() as u64;
        let entry_id = self.log_outcome(&pending.ident, outcome, &ending, latency_ms);
        // A request answered by a session rule was never held (never shown), but the
        // app still needs to mark its row.
        if pending.held
            || matches!(
                outcome,
                Outcome::AllowedBySessionRule | Outcome::AllowedByYourRule
            )
        {
            self.broadcast(ServerMsg::ApprovalResolved {
                tag: pending.ident.tag.clone(),
                request_id: request_id.to_owned(),
                outcome: outcome.as_str().to_owned(),
                by_window: ending
                    .by_window
                    .clone()
                    .filter(|_| ending.by_device.is_none()),
                at_ms: now_ms(),
                tool_use_id: pending.ident.tool_use_id.clone(),
                by_device: ending.by_device.clone(),
            });
        }
        if pending.held {
            self.broadcast(ServerMsg::ApprovalPending {
                tag: pending.ident.tag.clone(),
                count: held_after,
                host: None,
                devices_may_answer: false,
                agent_class: None,
                repo: None,
                repo_owner: None,
            });
        }
        Ok(Some(Finished {
            tag: pending.ident.tag.clone(),
            tool_use_id: pending.ident.tool_use_id.clone(),
            wrote,
            outcome,
            entry_id,
        }))
    }

    /// Broadcast an approval frame, if the daemon's channel is known (nobody
    /// listening is not an error).
    fn broadcast(&self, msg: ServerMsg) {
        if let Some(tx) = lock(&self.events).as_ref() {
            let _ = tx.send(msg);
        }
    }

    /// Write the `request` entry unless it has been written.
    fn log_request_once(
        &self,
        ident: &Ident,
        arrived_at: DateTime<Utc>,
        raw: &Value,
        cwd: Option<&Path>,
    ) {
        if ident.logged.swap(true, Ordering::SeqCst) {
            return;
        }
        let parsed = PermissionRequest::from_cli(raw);
        self.append(entry(
            request_event(&parsed, raw, cwd, &*self.parts.settings),
            ident,
            arrived_at,
        ));
    }

    /// Run `answer` (the caller's write of the deny for `ending`), then log the outcome:
    /// `ending`'s, or `deny_write_failed` if the write failed.
    fn answer_and_log(
        &self,
        ident: &Ident,
        ending: Ending,
        answer: impl FnOnce() -> io::Result<()>,
    ) {
        let ending = match answer() {
            Ok(()) => ending,
            Err(e) => {
                warn!(tag = %ident.tag, "could not write the deny: {e}");
                ending.write_failed()
            }
        };
        self.log_outcome(ident, ending.outcome, &ending, 0);
    }

    /// Write the `outcome` entry; returns its id.
    fn log_outcome(
        &self,
        ident: &Ident,
        outcome: Outcome,
        ending: &Ending,
        latency_ms: u64,
    ) -> String {
        let event = Event::Outcome {
            outcome: outcome.as_str().into(),
            rule: ending.rule.clone(),
            by_window: ending.by_window.clone(),
            latency_ms: Some(latency_ms),
            watchdog: ending.watchdog,
        };
        let entry = entry(event, ident, Utc::now());
        let id = entry.id.clone();
        self.append(entry);
        id
    }

    /// Append an audit entry. A failure is logged, never a reason to skip the answer.
    fn append(&self, entry: Entry) {
        if let Err(e) = self.audit.append(&entry) {
            error!(
                event = entry.event.kind(),
                "approval audit write failed: {e}"
            );
        }
    }

    fn cancel(&self, tag: &str, cli_request_id: &str) {
        let id = {
            let st = lock(&self.state);
            st.pending
                .iter()
                .find(|(_, p)| p.ident.tag == tag && p.cli_request_id == cli_request_id)
                .map(|(id, _)| id.clone())
        };
        if let Some(id) = id {
            self.finish(&id, Ending::silent(Outcome::Withdrawn));
        }
    }

    fn session_gone(&self, tag: &str, generation: u64, reason: &str) {
        let ids: Vec<String> = {
            let mut st = lock(&self.state);
            if st.session(tag, generation).is_some() {
                st.sessions.remove(tag);
            }
            st.pending
                .iter()
                .filter(|(_, p)| p.ident.tag == tag && p.generation == generation)
                .map(|(id, _)| id.clone())
                .collect()
        };
        debug!(
            tag,
            generation,
            reason,
            pending = ids.len(),
            "approval session gone"
        );
        for id in ids {
            self.finish(&id, Ending::silent(Outcome::Cancelled));
        }
        // Rules die with the process they were created in, for every reason.
        self.drop_session_rules(|(t, g)| t == tag && *g == generation, "session_ended");
    }

    // ── session rules (AP4) ──────────────────────────────────────────────────

    /// Validate an `allow_session` decision against the held request's own candidates:
    /// it must be listed on the wire, name one of the request's stored candidates and carry
    /// its text byte for byte, the session process must still be registered and under the
    /// cap. The rule is built from the stored candidate; the text is never parsed.
    fn session_rule_choice(
        &self,
        request_id: &str,
        decision: &ApprovalDecision,
        window: &str,
    ) -> Option<SessionRuleChoice> {
        let (candidate_id, rule_text) = (
            decision.candidate_id.as_deref()?,
            decision.rule_text.as_deref()?,
        );
        let st = lock(&self.state);
        let p = st.pending.get(request_id).filter(|p| p.held)?;
        if !p
            .wire
            .as_ref()?
            .options
            .contains(&ApprovalOption::AllowSession)
        {
            return None;
        }
        let candidate = p
            .candidates
            .iter()
            .find(|c| c.id == candidate_id && c.rule_text == rule_text)?;
        let tag = p.ident.tag.clone();
        st.session(&tag, p.generation)?;
        if st
            .session_rules
            .get(&(tag.clone(), p.generation))
            .is_some_and(|r| r.len() >= rules::MAX_RULES_PER_SESSION)
        {
            return None;
        }
        let mut rule = SessionRule::from_candidate(
            candidate,
            p.ident
                .subagent
                .as_ref()
                .and_then(|s| s.get("agent_id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            now_ms(),
            request_id,
            window,
        );
        // The id `process` compares on the way back in: the request's own, when the CLI
        // names one, else the one the session was registered with.
        rule.session_id = live_session_id(&p.raw, p.ident.session_id.as_deref());
        Some(SessionRuleChoice {
            rule,
            generation: p.generation,
            ident: p.ident.clone(),
        })
    }

    /// Keep the rule the human just created, if its session process is still the registered one.
    fn insert_session_rule(&self, choice: SessionRuleChoice) {
        let SessionRuleChoice {
            rule,
            generation,
            ident,
        } = choice;
        {
            let mut st = lock(&self.state);
            if st.session(&ident.tag, generation).is_none() {
                return;
            }
            let list = st
                .session_rules
                .entry((ident.tag.clone(), generation))
                .or_default();
            if list.len() >= rules::MAX_RULES_PER_SESSION {
                return;
            }
            list.push(rule.clone());
        }
        self.log_rule_event(true, &ident.tag, generation, &rule, json!({}));
        self.broadcast_rules(&ident.tag);
    }

    /// The rule of `(tag, generation)` that covers `req`, if any: same requester, and the
    /// session process is still the registered one.
    fn matching_session_rule(
        &self,
        tag: &str,
        generation: u64,
        req: &PermissionRequest,
        reason: &Reason,
        cwd: Option<&Path>,
        session_id: Option<&str>,
    ) -> Option<SessionRule> {
        let candidates: Vec<SessionRule> = {
            let st = lock(&self.state);
            st.session(tag, generation)?;
            st.session_rules
                .get(&(tag.to_owned(), generation))?
                .iter()
                .filter(|r| r.agent_id == req.agent_id)
                // A rule belongs to the conversation it was granted in: a different
                // session id (a `/clear` or a resumed conversation) is a different one.
                .filter(|r| r.session_id.as_deref() == session_id)
                .cloned()
                .collect()
        };
        let home = lock(&self.home).clone();
        // Outside the lock: a match looks at the file system, and a hung mount must not
        // stall this worker, so all rules together get one bounded helper; a timeout is no match.
        rules::first_match_within(
            &self.rule_slots,
            *lock(&self.rule_timeout),
            &candidates,
            req,
            reason.kind,
            &home,
            cwd,
        )
    }

    /// One more use of rule `rule_id` was allowed: count it and tell the app.
    fn count_rule_use(&self, tag: &str, generation: u64, rule_id: &str) {
        {
            let mut st = lock(&self.state);
            let Some(rule) = st
                .session_rules
                .get_mut(&(tag.to_owned(), generation))
                .and_then(|l| l.iter_mut().find(|r| r.id == rule_id))
            else {
                return;
            };
            rule.uses += 1;
        }
        self.broadcast_rules(tag);
    }

    fn broadcast_rules(&self, tag: &str) {
        let rules = lock(&self.state).rules_wire(tag);
        self.broadcast(ServerMsg::ApprovalSessionRules {
            tag: tag.to_owned(),
            rules,
        });
    }

    /// Remove every rule whose `(tag, generation)` satisfies `pick`: one
    /// `session_rule_revoked` entry each, then an empty `approval_session_rules` per focus.
    fn drop_session_rules(&self, pick: impl Fn(&(String, u64)) -> bool, reason: &str) {
        let removed: Vec<((String, u64), Vec<SessionRule>)> = {
            let mut st = lock(&self.state);
            let keys: Vec<(String, u64)> = st
                .session_rules
                .keys()
                .filter(|k| pick(k))
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|k| st.session_rules.remove(&k).map(|v| (k, v)))
                .collect()
        };
        let mut tags = std::collections::BTreeSet::new();
        for ((tag, generation), rules) in removed {
            for rule in &rules {
                self.log_rule_event(false, &tag, generation, rule, json!({ "reason": reason }));
            }
            tags.insert(tag);
        }
        for tag in tags {
            self.broadcast_rules(&tag);
        }
    }

    /// Append `session_rule_granted` (`granted`) or `session_rule_revoked`; `extra` is
    /// merged into the rule object (`reason`, `by_window`).
    fn log_rule_event(
        &self,
        granted: bool,
        tag: &str,
        generation: u64,
        rule: &SessionRule,
        extra: Value,
    ) {
        let mut body = json!({
            "id": rule.id,
            "rule_text": rule.rule_text,
            "kind": rule.kind.as_str(),
            "summary": rule.summary,
            "tag": tag,
            "generation": generation,
            "session_id": rule.session_id,
            "agent_id": rule.agent_id,
            "granted_by_request_id": rule.granted_by_request_id,
            "granted_by_window": rule.granted_by_window,
            "created_at": DateTime::<Utc>::from_timestamp_millis(rule.created_at_ms as i64)
                .map(|t| t.to_rfc3339()),
            "uses": rule.uses,
        });
        if let (Some(map), Some(more)) = (body.as_object_mut(), extra.as_object()) {
            map.extend(more.clone());
        }
        let body = super::audit::sanitize_recorded(&body);
        let event = if granted {
            Event::SessionRuleGranted { rule: body }
        } else {
            Event::SessionRuleRevoked { rule: body }
        };
        let mut e = Entry::new(event, Utc::now());
        e.tag = Some(tag.to_owned());
        e.session_id = rule.session_id.clone();
        if granted {
            e.request_id = Some(rule.granted_by_request_id.clone());
        }
        self.append(e);
    }

    fn rules_store(&self) -> Option<Arc<RulesStore>> {
        lock(&self.persisted).clone()
    }

    /// The persisted rule that covers `req`, if any.
    fn matching_persisted_rule(
        &self,
        req: &PermissionRequest,
        reason: &Reason,
        cwd: Option<&Path>,
    ) -> Option<PersistedRule> {
        let store = self.rules_store()?;
        let home = lock(&self.home).clone();
        store.first_match(
            &self.rule_slots,
            *lock(&self.rule_timeout),
            req,
            reason.kind,
            &home,
            cwd,
        )
    }

    /// The persisted rules and any quarantine, as one frame.
    fn rules_frame(&self) -> ServerMsg {
        match self.rules_store() {
            Some(store) => {
                let (rules, quarantined) = store.wire();
                ServerMsg::ApprovalRules {
                    rules,
                    quarantined,
                    path: store.path().to_string_lossy().into_owned(),
                }
            }
            None => ServerMsg::ApprovalRules {
                rules: Vec::new(),
                quarantined: None,
                path: self
                    .audit
                    .dir()
                    .join(super::persisted::RULES_FILE)
                    .to_string_lossy()
                    .into_owned(),
            },
        }
    }

    fn broadcast_persisted_rules(&self) {
        self.broadcast(self.rules_frame());
    }

    /// Append `rule_written` or `rule_removed` for a persisted rule; `extra` is merged into the
    /// rule object (`reason`, `by_window`).
    fn log_persisted_rule(
        &self,
        written: bool,
        rule: &PersistedRule,
        tag: Option<&str>,
        extra: Value,
    ) {
        let mut body = json!({
            "id": rule.id,
            "rule_text": rule.rule_text,
            "kind": rule.kind.as_str(),
            "summary": rule.summary,
            "scope": rule.scope.choice(),
            "root": match &rule.scope {
                Scope::Repo { root } => Some(root.to_string_lossy().into_owned()),
                Scope::AllRepos | Scope::AllReposUnconfirmed => None,
            },
            "source_command": rule.source_command,
            "created_at": DateTime::<Utc>::from_timestamp_millis(rule.created_at_ms as i64)
                .map(|t| t.to_rfc3339()),
            "created_from_request_id": rule.created_from_request_id,
            "created_by_window": rule.created_by_window,
            "uses": rule.uses,
        });
        if let (Some(map), Some(more)) = (body.as_object_mut(), extra.as_object()) {
            map.extend(more.clone());
        }
        let body = super::audit::sanitize_recorded(&body);
        let event = if written {
            Event::RuleWritten { rule: body }
        } else {
            Event::RuleRemoved { rule: body }
        };
        let mut e = Entry::new(event, Utc::now());
        e.tag = tag.map(str::to_owned);
        if written {
            e.request_id = Some(rule.created_from_request_id.clone());
        }
        self.append(e);
    }

    /// A rule that was written but whose allow was not: take it back out.
    fn undo_persisted(&self, store: &RulesStore, rule: &PersistedRule, reason: &str) {
        if let Ok(Some(removed)) = store.remove(&rule.id) {
            self.log_persisted_rule(false, &removed, None, json!({ "reason": reason }));
        }
    }

    /// Validate an `allow_always` decision against the held request: one of its own candidates
    /// with identical text, a scope, the guard and the protected lists once more, and room in
    /// an unquarantined file. Nothing is written here.
    fn persisted_choice(
        &self,
        request_id: &str,
        decision: &ApprovalDecision,
        window: &str,
    ) -> Result<(PersistedRule, Arc<RulesStore>, Ident), AnswerResult> {
        let Some(store) = self.rules_store() else {
            return Err(AnswerResult::RuleWriteFailed);
        };
        let (Some(candidate_id), Some(rule_text)) = (
            decision.candidate_id.as_deref(),
            decision.rule_text.as_deref(),
        ) else {
            return Err(AnswerResult::InvalidRule);
        };
        let (candidate, ident, cwd, raw, source_command) = {
            let st = lock(&self.state);
            let p = st
                .pending
                .get(request_id)
                .filter(|p| p.held)
                .ok_or(AnswerResult::InvalidRule)?;
            let offered = p
                .wire
                .as_ref()
                .is_some_and(|w| w.options.contains(&ApprovalOption::AllowAlways));
            if !offered {
                return Err(AnswerResult::InvalidRule);
            }
            let candidate = p
                .candidates
                .iter()
                .find(|c| c.id == candidate_id && c.rule_text == rule_text)
                .cloned()
                .ok_or(AnswerResult::InvalidRule)?;
            st.session(&p.ident.tag, p.generation)
                .ok_or(AnswerResult::InvalidRule)?;
            let command = p
                .input
                .as_ref()
                .and_then(|i| i.get("command"))
                .and_then(Value::as_str)
                .map(|c| c.trim_matches(' ').to_owned())
                .ok_or(AnswerResult::InvalidRule)?;
            (
                candidate,
                p.ident.clone(),
                p.cwd.clone(),
                p.raw.clone(),
                command,
            )
        };
        let refused = |why: &str| AnswerResult::RuleRefused(why.to_owned());
        let Some(choice) = decision.scope else {
            return Err(refused("Choose where the rule applies."));
        };
        let home = lock(&self.home).clone();
        if let Some(why) = rules::too_broad_for_persisting(&candidate, &home) {
            return Err(refused(&format!("This rule is too broad to keep: {why}.")));
        }
        // The guard once more, on the command the rule stands for (and the one it came from).
        let representative = match &candidate.spec {
            rules::Spec::Exact { command, .. } => command.clone(),
            rules::Spec::PathPrefix { head, prefix, .. } => format!("{} {prefix}", head.join(" ")),
        };
        for command in [&representative, &source_command] {
            let mut value = raw.clone();
            if let Some(input) = value.get_mut("input").and_then(Value::as_object_mut) {
                input.insert("command".into(), json!(command));
            }
            let blocked = PermissionRequest::from_cli(&value)
                .map(|req| self.guard_block(&req, &ident, cwd.as_deref()).is_some())
                .unwrap_or(true);
            if blocked {
                return Err(refused(
                    "The guard blocks this command, so no rule can cover it.",
                ));
            }
        }
        let scope = match choice {
            RuleScopeChoice::AllRepos => Scope::AllRepos,
            RuleScopeChoice::Repo => match &cwd {
                Some(cwd) => Scope::Repo {
                    root: crate::tracker::paths::find_repo_root(cwd).dir,
                },
                None => return Err(refused("This session has no working folder to scope to.")),
            },
        };
        if let Some(why) = super::persisted::scope_problem(&scope, &home) {
            return Err(refused(&format!(
                "This repository cannot hold a saved rule: {why}."
            )));
        }
        match store.can_add() {
            Ok(()) => {}
            Err(AddError::Quarantined) => return Err(AnswerResult::RulesQuarantined),
            Err(AddError::Limit) => return Err(AnswerResult::RuleLimit),
            Err(AddError::Write(_)) => return Err(AnswerResult::RuleWriteFailed),
        }
        let rule = PersistedRule {
            id: uuid::Uuid::new_v4().to_string(),
            rule_text: candidate.rule_text.clone(),
            summary: candidate.summary.clone(),
            kind: candidate.kind,
            spec: candidate.spec.clone(),
            source_command,
            scope,
            created_at_ms: now_ms(),
            created_from_request_id: request_id.to_owned(),
            created_by_window: window.to_owned(),
            uses: 0,
        };
        Ok((rule, store, ident))
    }

    fn handle(&self, job: Job) {
        match job {
            Job::Request {
                request_id,
                arrived_at,
                ident,
                generation,
                value,
            } => self.process(&request_id, arrived_at, &ident, generation, &value),
            Job::Cancel {
                tag,
                cli_request_id,
            } => self.cancel(&tag, &cli_request_id),
            Job::Gone {
                tag,
                generation,
                reason,
            } => self.session_gone(&tag, generation, &reason),
            Job::Stop => {}
        }
    }

    /// Parse, log, guard, then hold or deny one request.
    fn process(
        &self,
        request_id: &str,
        arrived_at: DateTime<Utc>,
        ident: &Ident,
        generation: u64,
        value: &Value,
    ) {
        let epoch_at_check = self.grace_epoch.load(Ordering::SeqCst);
        let session = lock(&self.state)
            .session(&ident.tag, generation)
            .map(|r| r.info.clone());
        let cwd = session.as_ref().and_then(|s| s.cwd.clone());
        self.log_request_once(ident, arrived_at, value, cwd.as_deref());
        if !lock(&self.state).pending.contains_key(request_id) {
            return; // it ended while it waited for the worker
        }
        let Some(session) = session else {
            // The process that asked is not the one registered (or none is): there
            // is nobody to answer, and nobody to ask about a process that is gone.
            self.finish(request_id, Ending::silent(Outcome::Cancelled));
            return;
        };
        let req = match PermissionRequest::from_cli(value) {
            Ok(req) => req,
            Err(e) => {
                warn!(tag = %ident.tag, "unreadable permission request: {e}");
                self.finish(
                    request_id,
                    Ending::deny(Outcome::InvalidRequest, INVALID_REQUEST_MESSAGE),
                );
                return;
            }
        };
        if lock(&self.state).closing {
            self.finish(request_id, Ending::deny(Outcome::Restart, RESTART_MESSAGE));
            return;
        }
        // The guard first: no rule, mode or answer is consulted before it.
        if let Some(ending) = self.guard_block(&req, ident, cwd.as_deref()) {
            if let Some(done) = self.finish(request_id, ending) {
                self.broadcast(ServerMsg::ApprovalGuardBlocked {
                    tag: ident.tag.clone(),
                    tool_use_id: req.tool_use_id.clone(),
                    entry_id: done.entry_id,
                    at_ms: now_ms(),
                    summary: guard_summary(&req),
                });
            }
            return;
        }
        // Perri's unattended run: after the guard, before any rule, card, pending
        // count or presenter, the run policy answers every request itself.
        if ident.tag == crate::perri_run::PERRI_RUN_TAG {
            self.finish(request_id, self.perri_run_ending(&req, cwd.as_deref()));
            return;
        }
        // The ordering rule, in code: a request is held for a human only if the
        // session carries the guard hook *and* someone who can answer is there.
        if session.guarded && self.parts.presenter.can_present(&ident.tag) {
            let reason = req.reason(cwd.as_deref(), &*self.parts.settings);
            // After the guard, before a card: a rule the human created for this very
            // session process and requester. Only while an app that can show and revoke
            // rules is connected (the check above).
            // The id the request itself names, when it names one, must be the rule's too.
            let live_session_id = live_session_id(value, ident.session_id.as_deref());
            if let Some(rule) = self.matching_session_rule(
                &ident.tag,
                generation,
                &req,
                &reason,
                cwd.as_deref(),
                live_session_id.as_deref(),
            ) {
                let ending =
                    Ending::allowed_by_session_rule(req.input.clone(), rules::rule_identity(&rule));
                if let Some(done) = self.finish(request_id, ending) {
                    if done.wrote && done.outcome == Outcome::AllowedBySessionRule {
                        self.count_rule_use(&ident.tag, generation, &rule.id);
                    }
                }
                return;
            }
            // Then a persisted rule (AP6): after the guard and the session rules, before a
            // card, under the same conditions (an app that can show and remove it is connected).
            if let Some(rule) = self.matching_persisted_rule(&req, &reason, cwd.as_deref()) {
                let ending =
                    Ending::allowed_by_your_rule(req.input.clone(), persisted_identity(&rule));
                if let Some(done) = self.finish(request_id, ending) {
                    if done.wrote && done.outcome == Outcome::AllowedByYourRule {
                        if let Some(store) = self.rules_store() {
                            store.record_use(&rule.id);
                        }
                        self.broadcast_persisted_rules();
                    }
                }
                return;
            }
            let home = lock(&self.home).clone();
            // Bounded like the match: the paths in the command are the agent's choice.
            let candidates = rules::candidates_within(
                &self.rule_slots,
                *lock(&self.rule_timeout),
                &req,
                &reason,
                &home,
                cwd.as_deref(),
            );
            let mut wire = approval_wire(
                request_id,
                &ident.tag,
                &session.agent,
                &req,
                reason,
                &candidates,
                cwd.as_deref(),
                self.parts.timeout,
            );
            let (specs, env) = preview_targets(&req, cwd.as_deref(), &home);
            let mut full_walk = false;
            if !specs.is_empty() {
                let (quick, needs_full) = self.quick_preview(&specs, &env);
                full_walk = needs_full;
                wire.preview = Some(quick);
                if wire_len(&wire) > MAX_FRAME_LEN - FRAME_MARGIN {
                    wire.preview = Some(preview::omitted());
                    full_walk = false;
                }
            }
            let shown = wire.preview.clone();
            self.hold(
                request_id,
                wire,
                candidates,
                req.input.clone(),
                epoch_at_check,
            );
            // After the card is out (so the follow-up frame cannot overtake it).
            if let Some(shown) = shown {
                if full_walk {
                    self.start_full_preview(request_id, ident, specs, env);
                } else if shown.state != PreviewState::Omitted {
                    self.log_preview(ident, &shown);
                }
            }
        } else {
            self.finish(
                request_id,
                Ending::cannot_ask(session.guarded, self.parts.presenter.app_connected()),
            );
        }
    }

    /// The Perri run policy's answer to a request of the run session (whose
    /// working directory is the run's scratch directory). Every request is
    /// counted as a call, a denial as a denial too.
    fn perri_run_ending(&self, req: &PermissionRequest, cwd: Option<&Path>) -> Ending {
        use crate::perri_run::{policy, RunVerdict};
        let scratch = cwd.unwrap_or_else(|| Path::new(""));
        let verdict = policy::decide(&req.tool_name, &req.input, scratch);
        if let Some(counter) = lock(&self.perri_run_denials).as_ref() {
            // Every judged request shows the session working; a denial is
            // counted for the run's `denied_commands` too.
            counter.note_call();
            if matches!(verdict, RunVerdict::Deny(_)) {
                counter.note();
            }
        }
        match verdict {
            RunVerdict::Allow => Ending::run_policy_allow(req.input.clone()),
            RunVerdict::Deny(why) => Ending::run_policy_deny(why),
        }
    }

    /// The preview the card is built with, and whether the full walk must still run.
    /// The worker never waits more than [`PREVIEW_QUICK_WAIT`] on the file system for it.
    fn quick_preview(
        &self,
        specs: &[TargetSpec],
        env: &preview::Env,
    ) -> (ApprovalPreviewWire, bool) {
        let fs = lock(&self.preview_fs).clone();
        let (job_specs, job_env) = (specs.to_vec(), env.clone());
        let wait = *lock(&self.preview_quick_wait);
        let budget = preview::Budget {
            time: wait,
            ..preview::Budget::QUICK
        };
        let done = rules::bounded_capped(
            &self.preview_slots,
            MAX_PREVIEW_WALKS,
            "approval-preview",
            wait,
            move || preview::walk(&job_specs, budget, &*fs, &job_env),
        );
        match done {
            Some(p) if p.state == PreviewState::Complete => (p, false),
            // Out of time, or slow: show the targets now and count in the background.
            Some(_) | None => {
                let counting = preview::counting(specs, env);
                // `None` can also mean the cap is full; the full walk then says busy.
                (counting, true)
            }
        }
    }

    /// Count in the background; when done, if the request is still held, tell the app.
    fn start_full_preview(
        &self,
        request_id: &str,
        ident: &Ident,
        specs: Vec<TargetSpec>,
        env: preview::Env,
    ) {
        let fs = lock(&self.preview_fs).clone();
        let weak = self.weak.clone();
        let (job_id, job_ident) = (request_id.to_owned(), ident.clone());
        let (job_specs, job_env) = (specs.clone(), env.clone());
        let started = rules::spawn_capped(
            &self.preview_slots,
            MAX_PREVIEW_WALKS,
            "approval-preview",
            move || {
                let done = preview::walk(&job_specs, preview::Budget::FULL, &*fs, &job_env);
                if let Some(inner) = weak.upgrade() {
                    inner.finish_preview(&job_id, &job_ident, done);
                }
            },
        );
        if !started {
            let busy = preview::busy(&specs, &env);
            self.finish_preview(request_id, ident, busy);
        }
    }

    /// The final preview of a held request: remember it for late joiners, tell the app and
    /// log it. Nothing if the request already ended.
    fn finish_preview(&self, request_id: &str, ident: &Ident, done: ApprovalPreviewWire) {
        let tag = {
            let mut st = lock(&self.state);
            let Some(p) = st.pending.get_mut(request_id).filter(|p| p.held) else {
                return;
            };
            if let Some(w) = p.wire.as_mut() {
                w.preview = Some(done.clone());
            }
            p.ident.tag.clone()
        };
        self.broadcast(ServerMsg::ApprovalPreview {
            tag,
            request_id: request_id.to_owned(),
            preview: done.clone(),
        });
        self.log_preview(ident, &done);
    }

    /// One `preview` audit entry (the log is append-only and the `request` entry is out).
    fn log_preview(&self, ident: &Ident, preview: &ApprovalPreviewWire) {
        let Ok(value) = serde_json::to_value(preview) else {
            return;
        };
        self.append(entry(Event::Preview { preview: value }, ident, Utc::now()));
    }

    /// The ending the guard imposes on `req`, or `None` if it lets the request through.
    fn guard_block(
        &self,
        req: &PermissionRequest,
        ident: &Ident,
        cwd: Option<&Path>,
    ) -> Option<Ending> {
        #[cfg(any(test, feature = "test-support"))]
        if forced_guard_blocks().contains(&req.tool_use_id) {
            return Some(Ending::guard(guard::GUARD_MESSAGE, "forced_for_test", ""));
        }
        let payload = HookPayload {
            tool_name: req.tool_name.clone(),
            tool_input: req.input.clone(),
            session_id: ident.session_id.clone(),
            tool_use_id: Some(req.tool_use_id.clone()),
            permission_mode: None,
            cwd: cwd.map(|c| c.to_string_lossy().into_owned()),
            hook_event_name: None,
        };
        let probe = (self.parts.probe)();
        match guard::evaluate(&payload, &*probe) {
            Ok(GuardVerdict::Block { rule_id, detail }) => Some(Ending::guard(
                guard::block_message(rule_id),
                rule_id,
                &detail,
            )),
            Ok(GuardVerdict::Allow) => None,
            // The guard could not decide: fail closed, like the hook does.
            Err(e) => Some(Ending::guard(
                guard::FAIL_CLOSED_MESSAGE,
                "guard_error",
                &e.to_string(),
            )),
        }
    }

    /// Keep the request until its deadline (or until something else ends it), and
    /// show it to the presenters. `epoch_at_check`: the presenter epoch when the
    /// presenter was asked; a change since means one came or went in between.
    fn hold(
        &self,
        request_id: &str,
        mut wire: ApprovalRequestWire,
        candidates: Vec<Candidate>,
        input: Value,
        epoch_at_check: u64,
    ) {
        // A new nonce for every held entry, never reused: a request re-issued
        // under the same id cannot be approved with an answer to the old one.
        wire.device_nonce = super::wire::DeviceNonce::new(super::device::new_nonce());
        if wire_len(&wire) > MAX_FRAME_LEN - FRAME_MARGIN {
            self.finish(
                request_id,
                Ending::deny(Outcome::TooLarge, TOO_LARGE_MESSAGE),
            );
            return;
        }
        let tag = wire.tag.clone();
        let mut st = lock(&self.state);
        let Some(p) = st.pending.get_mut(request_id) else {
            return;
        };
        p.held = true;
        p.input = Some(input);
        p.wire = Some(wire.clone());
        p.candidates = candidates;
        // The arrival watchdog is replaced by the deadline and its watchdog. (Both
        // need the tokio runtime the daemon always has; see the module docs.)
        p.timers = Timers::default();
        p.timers
            .0
            .extend(self.arm(request_id, self.parts.timeout, Timer::Deadline));
        p.timers.0.extend(self.arm(
            request_id,
            self.parts.timeout + WATCHDOG_GRACE,
            Timer::Final,
        ));
        let count = st.held_count(&tag);
        drop(st);
        self.broadcast(ServerMsg::ApprovalRequest {
            tag: tag.clone(),
            request: wire,
        });
        self.broadcast(ServerMsg::ApprovalPending {
            tag,
            count,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        });
        if self.grace_epoch.load(Ordering::SeqCst) != epoch_at_check {
            // The presenter set changed while this request was being prepared:
            // have it checked again, so a request held just after the last
            // presenter left is not stranded.
            self.arm_presenter_grace();
        }
    }

    /// Start a grace period: if nobody has connected by its end, every held
    /// request that nobody can be asked about is denied.
    fn arm_presenter_grace(&self) {
        let epoch = self.grace_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(runtime) = lock(&self.runtime).clone() else {
            return;
        };
        let weak = self.weak.clone();
        runtime.spawn(async move {
            tokio::time::sleep(PRESENTER_GRACE).await;
            let Some(inner) = weak.upgrade() else { return };
            let _ = tokio::task::spawn_blocking(move || inner.on_presenter_grace(epoch)).await;
        });
    }

    fn on_presenter_grace(&self, epoch: u64) {
        if self.grace_epoch.load(Ordering::SeqCst) != epoch {
            return; // someone connected (or left again): a newer grace period decides
        }
        let held: Vec<(String, String)> = lock(&self.state)
            .pending
            .iter()
            .filter(|(_, p)| p.held)
            .map(|(id, p)| (id.clone(), p.ident.tag.clone()))
            .collect();
        for (id, tag) in held {
            if !self.parts.presenter.can_present(&tag) {
                self.finish(
                    &id,
                    Ending::cannot_ask(true, self.parts.presenter.app_connected()),
                );
            }
        }
    }
}

/// A validated `allow_session` choice: the rule to keep once the allow is written.
struct SessionRuleChoice {
    rule: SessionRule,
    generation: u64,
    ident: Ident,
}

/// A persisted rule's identity, as the outcome entry records it.
fn persisted_identity(rule: &PersistedRule) -> Value {
    super::audit::sanitize_recorded(&json!({
        "rule_id": rule.id,
        "rule_text": rule.rule_text,
        "kind": rule.kind.as_str(),
        "scope": rule.scope.choice(),
        "created_at": DateTime::<Utc>::from_timestamp_millis(rule.created_at_ms as i64)
            .map(|t| t.to_rfc3339()),
        "created_from_request_id": rule.created_from_request_id,
    }))
}

fn rule_wire(rule: &SessionRule) -> SessionRuleWire {
    SessionRuleWire {
        id: rule.id.clone(),
        rule_text: rule.rule_text.clone(),
        summary: rule.summary.clone(),
        kind: rule.kind,
        created_at_ms: rule.created_at_ms,
        uses: rule.uses,
        agent_id: rule.agent_id.clone(),
    }
}

/// What [`Inner::finish`] did.
struct Finished {
    tag: String,
    tool_use_id: Option<String>,
    /// An answer (deny, or the human's allow) was written to the session.
    wrote: bool,
    /// How it ended, as logged.
    outcome: Outcome,
    /// The id of the `outcome` entry.
    entry_id: String,
}

/// What the preview looks at in this request: the `rm` / `rmdir` / `mv` operands of a
/// Bash command, with the session's start folder and the user's home.
fn preview_targets(
    req: &PermissionRequest,
    cwd: Option<&Path>,
    home: &Path,
) -> (Vec<TargetSpec>, preview::Env) {
    let env = preview::Env {
        cwd: cwd.map(Path::to_path_buf),
        home: home.to_path_buf(),
    };
    if req.tool_name != "Bash" {
        return (Vec::new(), env);
    }
    let Some(command) = req.input.get("command").and_then(Value::as_str) else {
        return (Vec::new(), env);
    };
    let parse = super::shell::parse(command);
    (preview::targets(command, &parse, cwd, home), env)
}

/// The serialized size of the frame that shows `wire`.
fn wire_len(wire: &ApprovalRequestWire) -> usize {
    serde_json::to_vec(wire).map_or(usize::MAX, |v| v.len())
}

/// Is this held request an `AskUserQuestion` the Mac can answer (so not a
/// tool-permission prompt)?
pub fn is_answerable_question(wire: &ApprovalRequestWire) -> bool {
    wire.tool_name == "AskUserQuestion" && wire.options.contains(&ApprovalOption::AnswerQuestions)
}

/// The first thing a decision's answers chose: a label, else the free text.
fn first_choice(answers: &[QuestionAnswer]) -> Option<String> {
    let first = answers.first()?;
    first
        .selected
        .first()
        .cloned()
        .or_else(|| first.other.clone())
}

fn now_ms() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

/// What the Mac app is shown of a held request.
#[allow(clippy::too_many_arguments)] // one call site; a parameter struct would only rename them
fn approval_wire(
    request_id: &str,
    tag: &str,
    agent: &str,
    req: &PermissionRequest,
    reason: Reason,
    candidates: &[Candidate],
    cwd: Option<&Path>,
    timeout: Duration,
) -> ApprovalRequestWire {
    let created_at_ms = now_ms();
    let mut options = ApprovalOption::ALL.to_vec();
    if req.tool_name == "AskUserQuestion" && questions::parse_questions(&req.input).is_some() {
        options.push(ApprovalOption::AnswerQuestions);
    }
    if !candidates.is_empty() {
        options.push(ApprovalOption::AllowSession);
        options.push(ApprovalOption::AllowAlways);
    }
    let repo = cwd.map(crate::tracker::paths::find_repo_root);
    ApprovalRequestWire {
        request_id: request_id.to_owned(),
        tag: tag.to_owned(),
        tool_use_id: req.tool_use_id.clone(),
        agent: AgentWire {
            name: agent.to_owned(),
            subagent: req.agent_id.as_ref().map(|id| SubagentWire {
                agent_id: id.clone(),
                agent_type: None,
            }),
        },
        tool_name: req.tool_name.clone(),
        display_name: req
            .display_name
            .clone()
            .unwrap_or_else(|| req.tool_name.clone()),
        tool_kind: req.tool_kind,
        mcp: req.mcp.clone(),
        input: req.input.clone(),
        display: ApprovalDisplay::build(req.tool_kind, &req.input),
        cwd: cwd.map(|c| c.to_string_lossy().into_owned()),
        repo_root: repo.as_ref().map(|r| r.dir.to_string_lossy().into_owned()),
        repo_is_git: repo.as_ref().is_some_and(|r| r.git),
        reason,
        flags: ApprovalFlags {
            default_to_no: req.default_to_no.unwrap_or(false),
            suppress_always_allow_rule: req.suppress_always_allow_rule.unwrap_or(false),
            requires_user_interaction: req.requires_user_interaction.unwrap_or(false),
            classifier_approvable: req.classifier_approvable.unwrap_or(false),
        },
        description: req.description.clone(),
        options,
        session_rule_candidates: candidates
            .iter()
            .map(|c| SessionRuleCandidateWire {
                id: c.id.clone(),
                rule_text: c.rule_text.clone(),
                summary: c.summary.clone(),
                kind: c.kind,
                overrides: c.overrides.clone(),
            })
            .collect(),
        created_at_ms,
        deadline_at_ms: created_at_ms + timeout.as_millis() as u64,
        preview: None,
        device_nonce: Default::default(),
    }
}

/// The guard bar's one line: the tool name, and for Bash the first command word.
/// Never more (the full command stays in the audit log).
fn guard_summary(req: &PermissionRequest) -> String {
    let first_word = (req.tool_kind == super::request::ToolKind::Bash)
        .then(|| req.input.get("command").and_then(Value::as_str))
        .flatten()
        .and_then(|c| c.split_whitespace().next())
        .map(|w| {
            w.chars()
                .filter(|c| !is_invisible(*c))
                .take(64)
                .collect::<String>()
        })
        .filter(|w| !w.is_empty());
    let name: String = req
        .tool_name
        .chars()
        .filter(|c| !is_invisible(*c))
        .take(64)
        .collect();
    match first_word {
        Some(w) => format!("{name} {w}"),
        None => name,
    }
}

fn entry(event: Event, ident: &Ident, ts: DateTime<Utc>) -> Entry {
    let mut e = Entry::new(event, ts);
    e.request_id = Some(ident.request_id.clone());
    e.tag = Some(ident.tag.clone());
    e.session_id = ident.session_id.clone();
    e.tool_use_id = ident.tool_use_id.clone();
    e.agent = ident.agent.clone();
    e.subagent = ident.subagent.clone();
    e
}

/// The `request` audit event: the typed view, plus the request exactly as received.
fn request_event(
    parsed: &Result<PermissionRequest, super::request::RequestError>,
    raw: &Value,
    cwd: Option<&Path>,
    settings: &dyn SettingsSource,
) -> Event {
    match parsed {
        Ok(req) => {
            let display = ApprovalDisplay::build(req.tool_kind, &req.input);
            Event::Request {
                tool_name: req.tool_name.clone(),
                input: req.input.clone(),
                display_text: Some(sanitize_string(&display.shown_text())),
                reason: serde_json::to_value(req.reason(cwd, settings)).ok(),
                flags: Some(json!({
                    "default_to_no": req.default_to_no.unwrap_or(false),
                    "suppress_always_allow_rule": req.suppress_always_allow_rule.unwrap_or(false),
                    "requires_user_interaction": req.requires_user_interaction.unwrap_or(false),
                    "classifier_approvable": req.classifier_approvable.unwrap_or(false),
                })),
                options: Some(json!([])),
                cli_request: Some(without_input(raw)),
            }
        }
        Err(e) => Event::Request {
            tool_name: raw
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            input: raw.get("input").cloned().unwrap_or(Value::Null),
            display_text: None,
            reason: Some(json!({ "kind": "other", "text": format!("Unreadable request: {e}") })),
            flags: None,
            options: Some(json!([])),
            cli_request: Some(without_input(raw)),
        },
    }
}

/// The CLI's request as the log keeps it in `cli_request`: every field but `input`,
/// which the entry records in full in its own `input`.
fn without_input(raw: &Value) -> Value {
    match raw.as_object() {
        Some(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| k.as_str() != "input")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        None => raw.clone(),
    }
}

fn run_worker(inner: Weak<Inner>, rx: Receiver<Job>) {
    while let Ok(job) = rx.recv() {
        if matches!(job, Job::Stop) {
            break;
        }
        let Some(inner) = inner.upgrade() else { break };
        let request_id = match &job {
            Job::Request { request_id, .. } => Some(request_id.clone()),
            _ => None,
        };
        if std::panic::catch_unwind(AssertUnwindSafe(|| inner.handle(job))).is_err() {
            error!("approval broker: handling a request panicked; denying it");
            if let Some(id) = request_id {
                inner.finish(&id, Ending::unavailable());
            }
        }
    }
    info!("approval broker worker stopped");
}

// ── restart notes ─────────────────────────────────────────────────────────────

fn read_notes(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(dir.join(RESTART_NOTES_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_notes(dir: &Path, notes: &BTreeMap<String, String>) -> io::Result<()> {
    use std::io::Write;
    let path = dir.join(RESTART_NOTES_FILE);
    if notes.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let tmp = dir.join(format!("{RESTART_NOTES_FILE}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(
        serde_json::to_string(notes)
            .map_err(io::Error::other)?
            .as_bytes(),
    )?;
    file.sync_data()?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod qa_timeout_tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(name, _)| *name == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn the_qa_timeout_is_ignored_unless_the_qa_daemon_flag_is_one() {
        assert_eq!(
            qa_timeout_override(env(&[("NOSTROMO_QA_APPROVAL_TIMEOUT_SECS", "20")])),
            None
        );
        assert_eq!(
            qa_timeout_override(env(&[
                ("NOSTROMO_QA_DAEMON", "0"),
                ("NOSTROMO_QA_APPROVAL_TIMEOUT_SECS", "20")
            ])),
            None
        );
        assert_eq!(
            qa_timeout_override(env(&[("NOSTROMO_QA_DAEMON", "1")])),
            None
        );
    }

    #[test]
    fn the_qa_timeout_is_clamped_to_five_to_nine_hundred_seconds() {
        let with = |secs: &'static str| {
            qa_timeout_override(env(&[
                ("NOSTROMO_QA_DAEMON", "1"),
                ("NOSTROMO_QA_APPROVAL_TIMEOUT_SECS", secs),
            ]))
        };
        assert_eq!(with("20"), Some(Duration::from_secs(20)));
        assert_eq!(with("1"), Some(Duration::from_secs(5)));
        assert_eq!(with("100000"), Some(Duration::from_secs(900)));
        assert_eq!(with("soon"), None);
    }
}
