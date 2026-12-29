//! Mother job notices: tell the focus that queued a job when the job moves.
//!
//! The [`NoticeEngine`] watches the job feed ([`detect`]), batches changes per
//! focus ([`batch`]), and hands the originating focus's session one structured
//! message ([`element`]) through `SessionManager::inject_notice`: an idle
//! session is woken, a busy one gets it behind its turn, a stopped one gets it
//! after its next turn (nothing is started to deliver). It holds deliveries for
//! the hourly cap and the loop guard ([`limits`]), honours the global, focus
//! and job switches, survives a restart without announcing a state twice
//! ([`store`]), audits ids, tags, enums and counts only, and publishes its
//! state for the app (`MotherNoticeState`) and each job's notice record
//! (`MotherJob.nostromo.notice`).
//!
//! Only jobs whose origin the daemon verified (`OriginKind::Focus`) are ever
//! notified, and only their own focus.
//!
//! The engine is built on Jonesy (<https://github.com/thehammer/jonesy>), the
//! event plane. The job feed is a Jonesy *source* (`source`): it reports each
//! change as an event on the job's subject, and a claim for the focus that
//! queued the job. A PR's end comes from Jonesy's GitHub source
//! (`jonesy_github`), on the PR's own subject, which the focus claims *about*
//! the job. Jonesy's hub routes events to the focuses that claimed them and
//! decides when each is told: the windows, the switches, the holds, the cap
//! and the loop guard, with the focus as its actor. What stays here is the
//! edge (`state`): the notice text ([`element`]), the store file ([`store`])
//! and the wire and audit vocabulary. `batch` and `limits` are Jonesy's types
//! under this module's names.
//!
//! A PR a focus opened itself is told in the PR lane (`pr_notice`): the
//! authored-PR list's summary of what needs attention, and, with
//! `NoticeConfig::pr_routing` on, what the relay reports as it happens (a
//! review, a push, a finished check), to the focus that **claimed** the PR
//! (`pr_claims`, from each authored-PR snapshot). A per-PR ledger keeps the two
//! from telling the same thing twice.
//!
//! `pr_state` supplies the "PR merged" signal: relay events and a low-rate
//! `gh` poll, both ending in [`NoticeEngine::pr_event`].
//!
//! This file holds the wire types, the clock and session ports, and the
//! [`NoticeEngine`] API: it takes the lock, calls into the private state
//! machine (`state`) and runs the effects it returns. `wiring` connects the
//! engine to the daemon ([`attach`], [`spawn_feed_watcher`],
//! [`spawn_publisher`]).
//!
//! # Lock order
//!
//! The engine has one `Mutex<State>` and it is a **leaf**: every method
//! computes under it, releases it, and only then calls the session port
//! (`inject_notice`, which takes the session manager's lock), the audit log or
//! the change channel. Nothing else is ever acquired while it is held. So the
//! session manager may call into the engine while holding its own lock
//! ([`NoticeEngine::on_registry`] does), and the origin book may too (the
//! notice-born hook), but the engine never calls them back from under its
//! lock. The port lock (`RwLock<Option<port>>`) is also a leaf: the port is
//! cloned out of it before use. So is the file lock (`written`): the store is
//! snapshotted under the engine lock, and written to disk only after it is
//! released. A call that changes the store writes it on its caller's thread, so
//! a slow disk delays that caller, and any other call that wants to write; but
//! `on_registry` (which the session manager calls under its own lock) never
//! writes: it marks the store dirty and the next call that finishes (the tick)
//! writes it. Snapshots carry a sequence number, so a write that lost the race
//! to a newer one is skipped.
//!
//! Turn events reach the engine from the session readers through a channel to
//! one worker thread ([`attach`]), never on the reader itself, because a
//! delivery takes the session manager's lock.
//!
//! Nothing here logs or audits a title, a reason, a question, a PR URL, a
//! focus name or a session id (SR8).

pub mod batch;
pub mod calendar_source;
pub mod detect;
pub mod element;
pub mod limits;
pub mod peer_traffic;
pub mod pr_claims;
pub mod pr_notice;
pub mod pr_state;
pub mod review_request;
mod source;
mod state;
pub mod store;
pub mod subscription;
mod subscription_quiet;
mod subscription_reload;
pub mod terminal_lane;
mod wiring;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use jonesy_core::{Observed, ObserverId};

use crate::data::authored_prs::auto_tell::{JobPhase, Outcome};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use self::batch::HoldReason;
use self::detect::JobEvent;
use self::limits::{DayCount, DAY_MS};
use self::pr_claims::{PrClaim, PrNoticeFacts, PrTold};
use self::state::{Effect, LaneEffect, State, UnwantedReady};
use self::store::Store;
use super::audit::{MotherAudit, MotherAuditEvent};
use super::origin::NotifyLevel;
use super::MotherJob;
use crate::data::relay_client::{QueueSignal, RelayEvent};
use crate::data::relay_source::relay_event_of;
use crate::ipc::protocol::ServerMsg;
use crate::ipc::session_manager::{
    NoticeDelivery, TurnEvent, MOTHER_NOTICE_KEY_PREFIX, PR_NOTICE_KEY_PREFIX,
    REVIEW_REQUEST_KEY_PREFIX, SUBSCRIPTION_KEY_PREFIX, TERMINAL_FOLLOW_KEY_PREFIX,
};

pub use self::subscription_reload::spawn as spawn_subscription_reloader;
pub use self::wiring::{
    attach, spawn_feed_watcher, spawn_publisher, ManagerPort, PUBLISH_DEBOUNCE, TICK_EVERY,
};

/// Jobs absent from the feed this long are forgotten.
pub const JOB_ABSENT_MAX_MS: i64 = 7 * DAY_MS;
/// A focus's mode is forgotten when the focus has not been seen this long.
pub use jonesy_core::delivery::ACTOR_UNSEEN_MAX_MS as FOCUS_UNSEEN_MAX_MS;
/// History entries kept per job.
pub const HISTORY_MAX: usize = 10;

// ── wire types ───────────────────────────────────────────────────────────────

/// `MotherJob.nostromo.notice.status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeStatus {
    /// Delivered: written to an idle session, or the queued message written.
    Told,
    /// Waiting (see the reason).
    Held,
    /// Thrown away by a switch, or expired.
    Dropped,
    /// Its focus is closed.
    NotSent,
    /// Nothing to say (yet), or never notifiable.
    #[default]
    None,
}

/// `MotherJob.nostromo.notice.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeReason {
    Batching,
    Busy,
    Cap,
    LoopGuard,
    SessionNotRunning,
    Quiet,
    FocusOff,
    GlobalOff,
    FocusClosed,
    NotNotifiable,
}

impl From<HoldReason> for NoticeReason {
    fn from(r: HoldReason) -> Self {
        match r {
            HoldReason::Quiet => Self::Quiet,
            HoldReason::SessionNotRunning => Self::SessionNotRunning,
            HoldReason::Busy => Self::Busy,
            HoldReason::Cap => Self::Cap,
            HoldReason::LoopGuard => Self::LoopGuard,
        }
    }
}

/// One entry of a job's notice history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeHistoryEntry {
    pub states: Vec<JobEvent>,
    pub status: NoticeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<NoticeReason>,
    pub wake: bool,
    pub at_ms: i64,
}

/// `MotherJob.nostromo.notice` (plan index §W).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeView {
    pub status: NoticeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<NoticeReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_state: Option<JobEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<i64>,
    /// The newest [`HISTORY_MAX`] deliveries, holds and drops, newest last.
    /// Absent on the wire while empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<NoticeHistoryEntry>,
}

/// `MotherNoticeState.focuses[].held`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldSummary {
    pub count: usize,
    pub reason: NoticeReason,
}

/// `MotherNoticeState.focuses[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusNoticeState {
    pub tag: String,
    pub mode: NotifyLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<HeldSummary>,
    pub chain_held: bool,
    #[serde(default)]
    pub wakes_by_day: Vec<DayCount>,
}

/// `MotherNoticeSettingsSet.scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeScope {
    Focus,
    Global,
}

/// Why a settings change was refused (a fixed word, sent back to the app).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsError {
    /// `scope: focus` without a valid `tag` and `mode`.
    FocusNeedsTagAndMode,
    /// `scope: global` without `enabled`.
    GlobalNeedsEnabled,
}

impl SettingsError {
    pub fn code(self) -> &'static str {
        match self {
            Self::FocusNeedsTagAndMode => "invalid_settings: focus scope needs tag and mode",
            Self::GlobalNeedsEnabled => "invalid_settings: global scope needs enabled",
        }
    }
}

// ── clock and session port ───────────────────────────────────────────────────

/// The clock every window, cap and expiry runs on (milliseconds since the
/// epoch), the wall clock, and a clock tests move by hand: Jonesy's.
pub use jonesy_core::{Clock, ManualClock, SystemClock};

/// Where notices go: the session manager in the daemon, a recorder in tests.
pub trait SessionPort: Send + Sync {
    /// See `SessionManager::inject_notice`. An error means the focus has no
    /// live session.
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery>;
    /// Whether `tag` has a session that can take a message now. A session
    /// that started while a delivery was failing is found out by this.
    fn is_live(&self, _tag: &str) -> bool {
        false
    }
    /// Whether the message handed over under `key` still waits in `tag`'s
    /// queue, unwritten.
    fn is_queued(&self, _tag: &str, _key: &str) -> bool {
        false
    }
    /// Take back a queued, unwritten notice for `tag`.
    fn withdraw(&self, tag: &str);
    /// Take back a queued, unwritten PR notice for `tag`.
    fn withdraw_pr(&self, _tag: &str) {}
    /// Take back the queued, unwritten terminal-follow message for `tag`.
    fn withdraw_terminal(&self, _tag: &str) {}
    /// Take back the queued, unwritten review-request message for `tag`.
    fn withdraw_review(&self, _tag: &str) {}
    /// Take back the queued, unwritten subscription message for `tag`.
    fn withdraw_subscription(&self, _tag: &str) {}
}

/// Told that a notice for `tag` found no live session, so the daemon may start
/// one (`docs/session-autostart.md`). Called with no lock held; it must not
/// block.
pub type NotRunningHook = Arc<dyn Fn(&str) + Send + Sync>;

/// The coalesce key of generation `gen` of `tag`'s notices.
pub fn notice_key(tag: &str, gen: u64) -> String {
    format!("{MOTHER_NOTICE_KEY_PREFIX}{tag}#{gen}")
}

/// The coalesce key of generation `gen` of `tag`'s PR notices.
pub fn pr_notice_key(tag: &str, gen: u64) -> String {
    format!("{PR_NOTICE_KEY_PREFIX}{tag}#{gen}")
}

/// The coalesce key of generation `gen` of `tag`'s review-request messages.
pub fn review_request_key(tag: &str, gen: u64) -> String {
    format!("{REVIEW_REQUEST_KEY_PREFIX}{tag}#{gen}")
}

/// The coalesce key of generation `gen` of `tag`'s subscription messages.
pub fn subscription_key(tag: &str, gen: u64) -> String {
    format!("{SUBSCRIPTION_KEY_PREFIX}{tag}#{gen}")
}

/// The coalesce key of generation `gen` of `tag`'s terminal-follow messages.
pub fn terminal_follow_key(tag: &str, gen: u64) -> String {
    format!("{TERMINAL_FOLLOW_KEY_PREFIX}{tag}#{gen}")
}

/// The generation in a key the plane wrote a message under (any lane's).
fn gen_of(key: &str) -> Option<u64> {
    key.strip_prefix(MOTHER_NOTICE_KEY_PREFIX)
        .or_else(|| key.strip_prefix(PR_NOTICE_KEY_PREFIX))
        .or_else(|| key.strip_prefix(REVIEW_REQUEST_KEY_PREFIX))
        .or_else(|| key.strip_prefix(SUBSCRIPTION_KEY_PREFIX))
        .or_else(|| key.strip_prefix(TERMINAL_FOLLOW_KEY_PREFIX))?
        .rsplit_once('#')?
        .1
        .parse()
        .ok()
}

// ── the engine ───────────────────────────────────────────────────────────────

/// How the engine is built.
pub struct NoticeConfig {
    /// `None`: nothing is written (the engine starts as if it had run before).
    pub store_path: Option<PathBuf>,
    pub audit: MotherAudit,
    pub clock: Arc<dyn Clock>,
    /// Claim the PRs a focus owns and tell it the relay's reviews, pushes and
    /// finished checks on them (`authored_prs_auto_tell`). Off: none of that
    /// exists, and the store has no `pr_claims`.
    pub pr_routing: bool,
    /// Wake the built-in Perri focus on a review requested of the user
    /// (`perri_review_wake`). Off: no review lane, nothing stored under
    /// `review_focuses`.
    pub review_wake: bool,
    /// Fred's calendar monitor (`[agents.fred] starting_soon`): the lead in
    /// minutes, `None` when off. Off: no calendar state, nothing stored under
    /// `calendar_announced`.
    pub calendar_lead_minutes: Option<u32>,
    /// Let a focus subscribe to events in the user's configuration
    /// (`focus_subscriptions`). Off: no subscription lane, no claims, nothing
    /// stored under `subscription_focuses`.
    pub subscriptions: bool,
    /// Observe the peer messages hosted sessions receive
    /// (`observe_peer_messages`): a facts-only `peer.received` event for
    /// observers, an audit line each, and a suspected loop between focuses
    /// audited and logged. Nothing is told to any session. Off: no peer state,
    /// no event, no audit line.
    pub peer_messages: bool,
}

/// Where an observer of the plane is shown what it watches.
enum ObserverTx {
    /// The GitHub relay's events, as the relay's own signals.
    Github(mpsc::UnboundedSender<QueueSignal>),
    /// Calendar announcements, as they are.
    Calendar(mpsc::UnboundedSender<jonesy_core::Event>),
    /// Peer-message observations, as they are.
    Peer(mpsc::UnboundedSender<jonesy_core::Event>),
}

/// The notice engine. See the module docs.
pub struct NoticeEngine {
    state: Mutex<State>,
    clock: Arc<dyn Clock>,
    audit: MotherAudit,
    store_path: Option<PathBuf>,
    /// The sequence number of the newest snapshot written to `store_path`;
    /// held while writing. Taken only with the engine lock released.
    written: Mutex<u64>,
    port: RwLock<Option<Arc<dyn SessionPort>>>,
    /// Told when a notice finds its focus's session not running.
    not_running: RwLock<Option<NotRunningHook>>,
    /// Where each observer of the plane is shown what it watches. A leaf
    /// lock: taken only with the engine lock released.
    observers: Mutex<HashMap<ObserverId, ObserverTx>>,
    changes: watch::Sender<u64>,
    /// Runs just before the store is written (tests hold the write here).
    #[cfg(test)]
    before_write: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl NoticeEngine {
    /// An engine with the store at `config.store_path` (loaded now).
    pub fn new(config: NoticeConfig) -> Arc<Self> {
        let (store, existed) = match &config.store_path {
            Some(path) => store::load(path),
            None => (Store::default(), true),
        };
        let now = config.clock.now_ms();
        Arc::new(Self {
            state: Mutex::new(State::new(
                store,
                existed,
                now,
                config.pr_routing,
                config.review_wake,
                config.calendar_lead_minutes,
                config.subscriptions,
                config.peer_messages,
            )),
            clock: config.clock,
            audit: config.audit,
            store_path: config.store_path,
            written: Mutex::new(0),
            port: RwLock::new(None),
            not_running: RwLock::new(None),
            observers: Mutex::new(HashMap::new()),
            changes: watch::channel(0).0,
            #[cfg(test)]
            before_write: Mutex::new(None),
        })
    }

    /// The GitHub login of the user, whose review requests wake the built-in
    /// Perri focus (`NoticeConfig::review_wake`). Until it is known, nothing
    /// is told. Returns whether `login` is one the engine can use (a login it
    /// cannot validate is not kept, and nothing is told).
    pub fn set_review_login(&self, login: &str) -> bool {
        self.lock().set_review_login(login)
    }

    /// The subscriptions the user configured are now `set` (`rejected` entries
    /// of the configuration were refused). New and changed ones are claimed;
    /// removed and changed ones are released and what waits for them is taken
    /// back. A no-op while `NoticeConfig::subscriptions` is off.
    pub fn set_subscriptions(&self, set: &subscription::SubscriptionSet, rejected: usize) {
        let now = self.now();
        let mut st = self.lock();
        let effects = st.set_subscriptions(set, rejected, now);
        self.finish(st, effects);
    }

    /// Where deliveries go from now on.
    pub fn set_port(&self, port: Arc<dyn SessionPort>) {
        *self.port.write().unwrap_or_else(|e| e.into_inner()) = Some(port);
    }

    /// Be told when a notice finds no live session (see [`NotRunningHook`]).
    pub fn set_not_running_hook(&self, hook: NotRunningHook) {
        *self.not_running.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Bumped whenever something the app or the feed shows changed.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// The time on the engine's clock (milliseconds since the epoch).
    pub(crate) fn now(&self) -> i64 {
        self.clock.now_ms()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn port(&self) -> Option<Arc<dyn SessionPort>> {
        self.port.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    // ── inputs ──────────────────────────────────────────────────────────────

    /// A new job list from the feed (annotated with origins).
    pub fn on_jobs(&self, jobs: &[MotherJob]) {
        let now = self.now();
        let mut st = self.lock();
        let effects = st.on_jobs(jobs, now);
        self.finish(st, effects);
    }

    /// A job's PR was merged (`true`) or closed without merging (`false`).
    /// Fed by MF2b; announced at most once per job and outcome.
    pub fn pr_event(&self, job_id: &str, merged: bool) {
        let now = self.now();
        let mut st = self.lock();
        let effects = st.pr_event(job_id, merged, now);
        self.finish(st, effects);
    }

    /// Show `tx` every GitHub event the relay reports, and a `Reconnected`
    /// whenever the relay may have missed some: exactly what a subscriber of
    /// the relay itself would get. The plane is the relay's one consumer;
    /// Perri's queue and the authored-PR list observe it.
    pub fn observe_github(&self, tx: mpsc::UnboundedSender<QueueSignal>) {
        let id = self.lock().observe_github();
        self.observers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, ObserverTx::Github(tx));
    }

    /// [`observe_github`](Self::observe_github), returning the receiving end.
    pub fn github_events(&self) -> mpsc::UnboundedReceiver<QueueSignal> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.observe_github(tx);
        rx
    }

    /// Every calendar announcement (`calendar.starting_soon`), as it is.
    /// Production does not call this; tests do.
    pub fn calendar_events(&self) -> mpsc::UnboundedReceiver<jonesy_core::Event> {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.lock().observe_calendar();
        self.observers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, ObserverTx::Calendar(tx));
        rx
    }

    /// Every peer-message observation (`peer.received`), as it is.
    /// Production does not call this; tests do.
    pub fn peer_events(&self) -> mpsc::UnboundedReceiver<jonesy_core::Event> {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.lock().observe_peers();
        self.observers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, ObserverTx::Peer(tx));
        rx
    }

    /// Whether the peer ledger holds any state for `tag` (tests only).
    #[cfg(test)]
    pub(super) fn peer_holds(&self, tag: &str) -> bool {
        self.lock().peer_holds(tag)
    }

    /// Whether peer messages are observed (`NoticeConfig::peer_messages`).
    pub fn observes_peer_messages(&self) -> bool {
        self.lock().observes_peer_messages()
    }

    /// A fresh read of an account's calendar (Fred's calendar monitor).
    /// Announces what it makes due to observers and the subscriptions that
    /// match; returns what it takes back: the subjects of announced instances
    /// it shows cancelled, declined or gone (`withdrawn`) or at another start
    /// (`moved`). The subscription lane has already taken back what waited
    /// about them, before this call's announcements were routed. A no-op while
    /// the monitor is off.
    pub fn calendar_read(
        &self,
        read: calendar_source::CalendarRead,
    ) -> calendar_source::ReadOutcome {
        let now = self.now();
        let mut st = self.lock();
        let (effects, shown, outcome) = st.calendar_read(read, now);
        self.finish(st, effects);
        self.show(shown);
        outcome
    }

    /// What the calendar monitor's series read of one pass showed. May warn
    /// (log and audit) that a subscribed series has gone quiet; sends nothing
    /// to any session. A no-op while subscriptions are off.
    pub fn series_activity(&self, read: calendar_source::SeriesActivityRead) {
        let mut st = self.lock();
        st.series_activity(&read);
        self.finish(st, Vec::new());
    }

    /// One event from the github-relay: observers are shown it, and a PR's
    /// end is told to the focus of each job on that PR (see
    /// `State::ingest_relay`).
    pub fn ingest_relay(&self, event: &RelayEvent) {
        let now = self.now();
        let mut st = self.lock();
        let (shown, effects) = st.ingest_relay(event, now);
        self.finish(st, effects);
        self.show(shown);
    }

    /// The relay reconnected: it may have missed events, and observers are
    /// told to reconcile.
    pub fn relay_reconnected(&self) {
        let now = self.now();
        let shown = self.lock().relay_gap(now);
        self.show(shown);
    }

    /// Hand each observer what it is shown. An observer whose receiver is
    /// gone is forgotten.
    fn show(&self, shown: Vec<(ObserverId, Observed)>) {
        if shown.is_empty() {
            return;
        }
        let mut observers = self.observers.lock().unwrap_or_else(|e| e.into_inner());
        for (id, seen) in shown {
            let gone = match observers.get(&id) {
                Some(ObserverTx::Github(tx)) => {
                    let signal = match seen {
                        Observed::Gap { .. } => QueueSignal::Reconnected,
                        Observed::Event(event) => match relay_event_of(&event) {
                            Some(ev) => QueueSignal::Event(ev),
                            None => continue,
                        },
                    };
                    tx.send(signal).is_err()
                }
                Some(ObserverTx::Calendar(tx) | ObserverTx::Peer(tx)) => match seen {
                    Observed::Event(event) => tx.send(event).is_err(),
                    Observed::Gap { .. } => false,
                },
                None => false,
            };
            if gone {
                observers.remove(&id);
            }
        }
    }

    /// `job_id`'s PR needs attention (failing checks, requested changes,
    /// unanswered comments), for `reason`: one clean line composed from
    /// structured facts (`authored_prs::notice::attention_reason`). The focus
    /// that queued the job is told like any other change to it, under the same
    /// switches, window, cap and loop guard. Returns whether there was a focus
    /// to tell. Fed by the authored-PR list when `authored_prs_auto_tell` is on.
    pub fn pr_attention(&self, job_id: &str, reason: &str) -> bool {
        let now = self.now();
        let mut st = self.lock();
        let (routed, effects) = st.pr_attention(job_id, reason, now);
        self.finish(st, effects);
        routed
    }

    /// `job_id`'s PR is ready to merge, for `reason`: told like
    /// [`pr_attention`](Self::pr_attention), as `state="pr_ready"`.
    pub fn pr_ready(&self, job_id: &str, reason: &str) -> bool {
        let now = self.now();
        let mut st = self.lock();
        let (routed, effects) = st.pr_ready(job_id, reason, now);
        self.finish(st, effects);
        routed
    }

    /// `tag` owns the PR `repo#number` at `url`, which it opened itself, and it
    /// is ready to merge, for `reason`: an `update` of its PR notice.
    pub fn pr_ready_notice(
        &self,
        tag: &str,
        repo: &str,
        number: u64,
        url: &str,
        reason: &str,
    ) -> bool {
        let now = self.now();
        let mut st = self.lock();
        let routed = st.pr_ready_notice(tag, repo, number, url, reason, now);
        self.finish(st, Vec::new());
        routed
    }

    /// What became of the ready notice handed over at `since_ms` for `job_id`.
    pub fn job_ready_outcome(&self, job_id: &str, since_ms: i64) -> Outcome {
        self.lock().ready_outcome(Some(job_id), "", 0, since_ms)
    }

    /// [`job_ready_outcome`](Self::job_ready_outcome), for a PR its focus
    /// opened itself.
    pub fn pr_ready_outcome(&self, repo: &str, number: u64, since_ms: i64) -> Outcome {
        self.lock().ready_outcome(None, repo, number, since_ms)
    }

    /// Only a read sent after this says whether the PR is ready: see
    /// `Teller::ready_read_after_ms`.
    pub fn ready_read_after_ms(&self, job_id: Option<&str>, repo: &str, number: u64) -> i64 {
        self.lock().ready_read_after_ms(job_id, repo, number)
    }

    /// A read sent at `read_ms` still shows the PR ready: what waits about it
    /// is good until that read is too old.
    pub fn confirm_ready(&self, job_id: Option<&str>, repo: &str, number: u64, read_ms: i64) {
        self.lock().confirm_ready(job_id, repo, number, read_ms);
    }

    /// The PR is not ready any more: a ready notice about it that waits is
    /// taken back. `false` when it was told already.
    pub fn retract_ready(&self, job_id: Option<&str>, repo: &str, number: u64) -> bool {
        let now = self.now();
        let mut st = self.lock();
        let (untold, effects) = st.retract_ready(job_id, repo, number, now);
        self.finish(st, effects);
        untold
    }

    /// Where the job is, for a ready notice to wait on.
    pub fn job_phase(&self, job_id: &str) -> JobPhase {
        self.lock().job_phase(job_id)
    }

    /// `tag` owns the PR `repo#number` at `url`, which it opened itself (no
    /// Mother job is involved), and the PR needs attention, for `reason`: one
    /// clean line composed from structured facts. The focus is told in a
    /// message of its own kind (`pr_notice`), under its notify switch, with
    /// the job notices' window, cap and loop guard but a budget of its own.
    /// Returns whether there was anyone to tell. Fed by the authored-PR list
    /// when `authored_prs_auto_tell` is on.
    pub fn pr_notice(&self, tag: &str, repo: &str, number: u64, url: &str, reason: &str) -> bool {
        self.pr_notice_with(tag, repo, number, url, reason, &PrNoticeFacts::default())
    }

    /// [`pr_notice`](Self::pr_notice), with the structured facts the reason
    /// was composed from: with PR routing on they are noted as told, so the
    /// relay's events do not say them again.
    pub fn pr_notice_with(
        &self,
        tag: &str,
        repo: &str,
        number: u64,
        url: &str,
        reason: &str,
        facts: &PrNoticeFacts,
    ) -> bool {
        let now = self.now();
        let mut st = self.lock();
        let (routed, effects) = st.pr_notice(tag, repo, number, url, reason, facts, now);
        self.finish(st, effects);
        routed
    }

    /// The authored-PR list was read: `claims` are the open PRs a focus owns
    /// itself (each is claimed by its focus), `unclaimed` the PRs nobody owns
    /// that way now (any claim on them is released). A PR in neither keeps
    /// its claim. A no-op with PR routing off.
    pub fn claim_prs(&self, claims: &[PrClaim], unclaimed: &[(String, u64)]) {
        let now = self.now();
        let mut st = self.lock();
        let effects = st.claim_prs(claims, unclaimed, now);
        self.finish(st, effects);
    }

    /// What the focus was told about `repo#number` already (failing checks,
    /// change requesters), for the summary to leave out.
    pub fn pr_told(&self, repo: &str, number: u64) -> PrTold {
        self.lock().pr_told(repo, number)
    }

    /// What became of the PR notice about `repo#number` handed over at
    /// `since_ms`; `None` when the engine knows nothing of it.
    pub fn pr_notice_status(&self, repo: &str, number: u64, since_ms: i64) -> Option<NoticeStatus> {
        self.lock()
            .pr_notice_status(repo, number, since_ms)
            .map(NoticeStatus::from)
    }

    /// Terminal follow hands `tag` (the follower) `text` about `terminal_id`:
    /// exactly what it used to write into the session itself. Delivered now,
    /// or with the rest of what waits when the lane's running turn ends (see
    /// [`terminal_lane`]). A follower with no live session loses it.
    pub fn terminal_output(&self, tag: &str, terminal_id: &str, text: &str) {
        let now = self.now();
        let mut st = self.lock();
        let effects = st.terminal_output(tag, terminal_id, text, now);
        self.finish(st, effects);
    }

    /// `tag` no longer follows `terminal_id`: what was handed over about it
    /// and not yet written is taken back.
    pub fn terminal_retract(&self, tag: &str, terminal_id: &str) {
        let now = self.now();
        let mut st = self.lock();
        let effects = st.terminal_retract(tag, terminal_id, now);
        self.finish(st, effects);
    }

    /// The jobs whose PRs are worth asking about: a verified origin, an open
    /// focus, a level that is not Off, no PR outcome announced yet, still in
    /// the feed, and running or finished less than 14 days ago. `None` until
    /// the engine has seen the feed once; empty while the global switch is off.
    pub fn pr_candidates(&self) -> Option<Vec<pr_state::PrCandidate>> {
        let now = self.now();
        self.lock().pr_candidates(now)
    }

    /// A turn event from `tag`'s session.
    pub fn on_turn(&self, tag: &str, event: &TurnEvent) {
        let now = self.now();
        let mut st = self.lock();
        if let TurnEvent::Peer(receipt) = event {
            let shown = st.on_peer(tag, receipt, now);
            self.finish(st, Vec::new());
            self.show(shown);
            return;
        }
        let effects = st.on_turn(tag, event, now);
        self.finish(st, effects);
    }

    /// `tag`'s session started and can take a message: what was held because it
    /// was not running is delivered. Normally this arrives as
    /// `TurnEvent::SessionStarted` through [`Self::on_turn`].
    pub fn session_started(&self, tag: &str) {
        self.on_turn(tag, &TurnEvent::SessionStarted);
    }

    /// The focus registry was pushed: `present` are its tags, `departed` the
    /// tags now gone for good. Called under the session manager's lock, so it
    /// only records: nothing is delivered, audited or written here (the next
    /// tick does).
    pub fn on_registry(&self, present: &[String], departed: &[String]) {
        let now = self.now();
        let mut st = self.lock();
        st.on_registry(present, departed, now);
        let changed = st.take_changed();
        drop(st);
        if changed {
            self.changes.send_modify(|v| *v = v.wrapping_add(1));
        }
    }

    /// `job_id` was just stamped (or first evaluated) as queued by `tag`. When
    /// `tag` is in a notice turn, the job is notice-born (loop guard).
    pub fn note_job_origin(&self, _job_id: &str, tag: &str) {
        let now = self.now();
        self.lock().note_job_origin(tag, now);
    }

    /// Look at the timers: windows that closed, cap holds whose hour rolled,
    /// holds older than 24 h, jobs long gone.
    pub fn tick(&self) {
        let now = self.now();
        let mut st = self.lock();
        let (effects, shown) = st.tick(now);
        let unwanted = st.unwanted_ready();
        self.finish(st, effects);
        self.show(shown);
        self.take_back_queued(unwanted);
    }

    /// Take back the ready notices taken for written whose message the session
    /// still has in its queue (it writes nothing while a sign-in is pending).
    /// Only the session knows, and its lock comes before the engine's.
    fn take_back_queued(&self, unwanted: Vec<UnwantedReady>) {
        let Some(port) = self.port().filter(|_| !unwanted.is_empty()) else {
            return;
        };
        for ready in unwanted {
            let key = if ready.lane == pr_notice::PR_LANE {
                pr_notice_key(&ready.tag, ready.gen)
            } else {
                notice_key(&ready.tag, ready.gen)
            };
            if port.is_queued(&ready.tag, &key) {
                let now = self.now();
                let mut st = self.lock();
                let effects = st.take_back_unwritten(&ready.subject, now);
                self.finish(st, effects);
            }
        }
    }

    /// Apply the app's `MotherNoticeSettingsSet`.
    pub fn apply_settings(
        &self,
        scope: NoticeScope,
        tag: Option<&str>,
        mode: Option<NotifyLevel>,
        enabled: Option<bool>,
    ) -> Result<(), SettingsError> {
        let now = self.now();
        let mut st = self.lock();
        let effects = st.apply_settings(scope, tag, mode, enabled, now)?;
        self.finish(st, effects);
        Ok(())
    }

    /// A settings change was refused because the peer is not the operator
    /// app (`trust` is a fixed word: `local_other`, `network`).
    pub fn audit_settings_refused(&self, trust: &'static str) {
        self.audit
            .record(&MotherAuditEvent::MotherNoticeSettingsRefused { peer: trust });
    }

    // ── outputs ─────────────────────────────────────────────────────────────

    /// Set `nostromo.notice` on every annotated job the engine knows.
    pub fn annotate(&self, jobs: &mut [MotherJob]) {
        let st = self.lock();
        for job in jobs.iter_mut() {
            let (Some(ann), Some(rec)) = (job.nostromo.as_mut(), st.jobs().get(&job.id)) else {
                continue;
            };
            ann.notice = Some(rec.notice.clone());
        }
    }

    /// One job's notice record.
    pub fn notice_of(&self, job_id: &str) -> Option<NoticeView> {
        self.lock().jobs().get(job_id).map(|r| r.notice.clone())
    }

    /// The `MotherNoticeState` frame.
    pub fn state_msg(&self) -> ServerMsg {
        let now = self.now();
        let st = self.lock();
        ServerMsg::MotherNoticeState {
            enabled: st.enabled(),
            focuses: st.focus_states(now),
        }
    }

    /// The focus states alone (tests and diagnostics).
    pub fn focus_state(&self, tag: &str) -> Option<FocusNoticeState> {
        let now = self.now();
        self.lock()
            .focus_states(now)
            .into_iter()
            .find(|f| f.tag == tag)
    }

    /// Is the global switch on?
    pub fn enabled(&self) -> bool {
        self.lock().enabled()
    }

    // ── effects ─────────────────────────────────────────────────────────────

    #[cfg(test)]
    fn run_before_write_hook(&self) {
        let hook = self.before_write.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    #[cfg(not(test))]
    fn run_before_write_hook(&self) {}

    /// Snapshot the store if it needs writing, release the lock, then write
    /// it, audit, publish and run `effects` (each delivery's outcome is
    /// applied under the lock again).
    fn finish(&self, st: MutexGuard<'_, State>, effects: Vec<LaneEffect>) {
        self.finish_checked(st, effects, true);
    }

    /// [`Self::finish`]. `recheck`: after a delivery fails for want of a
    /// session, look once more whether one started meanwhile (its start found
    /// the item in flight and delivered nothing).
    fn finish_checked(
        &self,
        mut st: MutexGuard<'_, State>,
        effects: Vec<LaneEffect>,
        recheck: bool,
    ) {
        let snapshot = (st.take_dirty() && self.store_path.is_some()).then(|| {
            st.saves += 1;
            (st.saves, st.store())
        });
        let audits = st.take_audits();
        let changed = st.take_changed();
        drop(st);
        if let (Some((seq, store)), Some(path)) = (snapshot, &self.store_path) {
            self.run_before_write_hook();
            let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
            if seq > *written {
                store::save(path, &store);
                *written = seq;
            }
        }
        for event in &audits {
            self.audit.record(event);
        }
        if changed {
            self.changes.send_modify(|v| *v = v.wrapping_add(1));
        }
        for LaneEffect { lane, effect } in effects {
            let (pr, terminal, review, subscription) = (
                lane == pr_notice::PR_LANE,
                lane == terminal_lane::TERMINAL_LANE,
                lane == review_request::REVIEW_LANE,
                lane == subscription::SUBSCRIPTION_LANE,
            );
            match effect {
                Effect::Withdraw { actor: tag } => {
                    if let Some(port) = self.port() {
                        if pr {
                            port.withdraw_pr(&tag);
                        } else if terminal {
                            port.withdraw_terminal(&tag);
                        } else if review {
                            port.withdraw_review(&tag);
                        } else if subscription {
                            port.withdraw_subscription(&tag);
                        } else {
                            port.withdraw(&tag);
                        }
                    }
                }
                Effect::Deliver {
                    actor: tag,
                    gen,
                    merged,
                    fresh,
                } => {
                    let key = if pr {
                        pr_notice_key(&tag, gen)
                    } else if terminal {
                        terminal_follow_key(&tag, gen)
                    } else if review {
                        review_request_key(&tag, gen)
                    } else if subscription {
                        subscription_key(&tag, gen)
                    } else {
                        notice_key(&tag, gen)
                    };
                    // A session is never handed an empty message. It means every
                    // item waiting was undrawable: they go back, and those that
                    // can never be drawn are dropped.
                    if merged.trim().is_empty() {
                        tracing::warn!(tag = %tag, lane = %lane, gen, "empty notice not delivered");
                        let now = self.now();
                        let mut st = self.lock();
                        st.delivered(&tag, &lane, gen, None, now);
                        let effects = st.drop_undrawable(&tag, &lane, now);
                        self.finish(st, effects);
                        continue;
                    }
                    // The lock was released since this was decided.
                    let now = self.now();
                    if !self.lock().begin_delivery(&tag, &lane, gen, now) {
                        continue;
                    }
                    let result = match self.port() {
                        Some(port) => port.deliver(&tag, &key, &merged, &fresh),
                        None => Err(anyhow::anyhow!("no session port")),
                    };
                    let failed = result.is_err();
                    if failed {
                        tracing::debug!(tag = %tag, gen, "not delivered: no live session");
                        if !terminal {
                            // Before the engine lock: the hook may take others.
                            self.tell_not_running(&tag);
                        }
                    }
                    let lost = terminal && failed;
                    let now = self.now();
                    let mut st = self.lock();
                    st.delivered(&tag, &lane, gen, result.ok(), now);
                    if lost {
                        // A follower whose session is down loses what it was
                        // sent: nothing waits for a session to come back.
                        st.terminal_forget(&tag, now);
                    }
                    // A session that started while this delivery was failing
                    // found nothing held (the item was in flight), and the
                    // outcome just recorded parked it until a turn: give it
                    // the start it missed. The liveness check takes the session
                    // manager's lock, so the engine lock is released for it
                    // (lock order: the engine lock is a leaf). A start in
                    // between is still caught by the re-lock below; the
                    // told-once rule removes any duplicate.
                    let missed = if failed && recheck && !terminal {
                        drop(st);
                        let live = self.port().is_some_and(|p| p.is_live(&tag));
                        st = self.lock();
                        live
                    } else {
                        false
                    };
                    let effects = if missed {
                        st.session_started(&tag, self.now())
                    } else {
                        Vec::new()
                    };
                    self.finish_checked(st, effects, false);
                }
            }
        }
    }
}

impl NoticeEngine {
    fn tell_not_running(&self, tag: &str) {
        let hook = self
            .not_running
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(tag);
        }
    }
}

#[cfg(test)]
mod tests;
