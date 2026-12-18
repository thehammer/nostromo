//! Fred's Slack source: the model, kept current by a request-budgeted engine.
//!
//! One task owns the engine ([`SlackSource`]); everything else talks to it
//! through [`SlackHandle`] (a `watch` of the latest [`SlackView`] and a command
//! channel). It runs under the Fred supervisor with an iteration deadline, so a
//! stuck call never parks it. Nothing here logs content: log lines carry counts
//! and the closed words only.
//!
//! Modes (see `docs/fred-slack.md` for the request budget):
//! * **Polling**: a tick every 60 s on power / 120 s on battery over a hot set
//!   of at most 30, an `info` per unread conversation, and a cold sweep of 10.
//! * **Reconcile** (S1c sets it while Socket Mode is live): every 5 minutes
//!   membership, 5 hot and a sweep of 5, plus an `info` per unread conversation
//!   each 60 / 120 s.
//! * **Catching up**: at start, on wake, on Retry and on sign-in.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use tracing::{debug, warn};

use crate::data::fred_needs_you::{FredSourceKind, FredSourceState, FredSourceStatus, SlackInput};
use crate::data::fred_refresh::FredRefreshReason;
use crate::data::fred_supervisor::{self, Heartbeat, Supervision};
use crate::data::power_source::{Power, PowerSource, REREAD_EVERY};

use super::client::{check_s1_scopes, AuthTestInfo, SlackClient, SlackMethod};
use super::credentials::{
    run_blocking, SlackCredentialStore, SlackCredentials, StoreError, KEYCHAIN_TIMEOUT,
};
use super::error::{AuthFailure, SlackError};
use super::facts::{FactBus, FactKind, SlackFact};
use super::limiter::Clock;
use super::local_state::LocalState;
use super::model::{ConvKind, Conversation, Me, Message, Model, ReadCursor, Team, Ts};
use super::rules;

/// The shortest `run_loop` ever waits between two steps.
///
/// Commands and wakes are `select!`ed beside the sleep and never wait for it,
/// so the floor only paces turns the engine's own timers ask for. Legitimate
/// back-to-back turns (catch-up chunks of [`CATCH_UP_CHUNK`]) cost at most
/// about 0.6 s extra for 100 conversations, while a deadline that is never
/// advanced (a bug) is capped at 20 turns a second instead of 1000.
pub const MIN_LOOP_WAIT: Duration = Duration::from_millis(50);

/// How often the engine looks again when it has no client: not set up, signed
/// out, or (unreachable today) `Active` without one.
const NO_CLIENT_RECHECK: Duration = Duration::from_secs(60);

/// The longest the heartbeat backs off after failed `auth.test`s in a row.
const HEARTBEAT_BACKOFF_MAX: Duration = Duration::from_secs(10 * 60);

const HOUR_SECS: u64 = 3_600;
const DAY_SECS: u64 = 24 * HOUR_SECS;
/// Longest a DM stays in the hot set without a message.
const DM_HOT_DAYS: u64 = 7;
/// Largest hot set.
pub const HOT_MAX: usize = 30;
/// Channels the cold sweep looks at per polling tick / per reconcile.
pub const SWEEP_POLLING: usize = 10;
pub const SWEEP_RECONCILE: usize = 5;
/// Hot conversations read per reconcile.
pub const RECONCILE_HOT: usize = 5;
/// Channels read first, after every DM, before the state says `checked`.
pub const PRIORITY_CHANNELS: usize = 20;
/// Conversations read per engine step while catching up (so commands and
/// ticks still get their turn).
const CATCH_UP_CHUNK: usize = 8;
/// Tracked threads refreshed at catch-up, newest first.
const CATCH_UP_THREADS: usize = 20;
/// Requests an hour the source stays under (documented in `docs/fred-slack.md`).
const HOURLY_CAP: usize = 3_000;
/// Requests per polling tick that cap allows: a tick every 60 s on power, the
/// busiest case (battery ticks are every 120 s, so half as many an hour).
const TICK_BUDGET: usize = HOURLY_CAP / 60;
/// `conversations.info` calls per tick or per unread check, however many
/// conversations are unread: what the tick budget leaves after the hot set's
/// `history` calls and the cold sweep, 50 - 30 - 10 = 10. A channel unread
/// elsewhere is then noticed within about `unread channels / 10` ticks.
pub const INFO_PER_TICK: usize = TICK_BUDGET - HOT_MAX - SWEEP_POLLING;
/// Most `conversations.history` messages asked per call.
const HISTORY_LIMIT: u32 = 100;
/// Most messages a `Messages` command returns.
pub const MESSAGES_MAX: usize = 50;
/// Most `users.info` calls in a rolling minute.
pub const USERS_INFO_PER_MINUTE: usize = 30;
/// Pages read of one listing, at most.
const MAX_PAGES: usize = 20;

/// How the engine paces itself. Every interval is here so tests can shrink it.
#[derive(Debug, Clone)]
pub struct SlackTiming {
    pub tick_power: Duration,
    pub tick_battery: Duration,
    pub reconcile_every: Duration,
    /// A reconcile asked for by a (re)connected socket (`GoLive`) waits until
    /// this long after the last one, so a socket that says `hello` and drops
    /// again cannot make a pass per connection. A wake or Retry is exempt.
    pub golive_min_gap: Duration,
    /// An unread conversation's `info` while reconciling, on power / battery.
    pub unread_check_power: Duration,
    pub unread_check_battery: Duration,
    /// When no user-token call succeeded for this long, one `auth.test`.
    pub auth_heartbeat: Duration,
    pub emoji_every: Duration,
    pub power_reread: Duration,
    pub supervision: Supervision,
}

impl Default for SlackTiming {
    fn default() -> Self {
        Self {
            tick_power: Duration::from_secs(60),
            tick_battery: Duration::from_secs(120),
            reconcile_every: Duration::from_secs(5 * 60),
            golive_min_gap: Duration::from_secs(2 * 60),
            unread_check_power: Duration::from_secs(60),
            unread_check_battery: Duration::from_secs(120),
            auth_heartbeat: Duration::from_secs(60),
            emoji_every: Duration::from_secs(6 * HOUR_SECS),
            power_reread: REREAD_EVERY,
            supervision: Supervision::default(),
        }
    }
}

/// Builds the client for loaded credentials. Production: `SlackClient::new`
/// with default options; tests point it at the fake.
pub type ClientFactory = Arc<dyn Fn(SlackCredentials) -> SlackClient + Send + Sync>;

/// Everything the source needs besides the store and the client factory.
pub struct SlackConfig {
    pub timing: SlackTiming,
    /// `~/.nostromo/fred/slack-local.json`; `None` keeps local state in memory.
    pub state_path: Option<PathBuf>,
    /// The clock the source and its client share (tests pass a manual one).
    pub clock: Clock,
    pub power: PowerSource,
    /// The wake counter of `fred_wake` (production: `fred_wake::subscribe()`).
    pub wake: Option<watch::Receiver<u64>>,
}

impl SlackConfig {
    pub fn new(clock: Clock) -> Self {
        Self {
            timing: SlackTiming::default(),
            state_path: None,
            clock,
            power: PowerSource::System,
            wake: None,
        }
    }
}

/// Why the source is signed out. The words are closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedOutReason {
    /// Slack refused the token (revoked, expired, deactivated).
    SignInEnded,
    /// The Keychain would not give the token up.
    KeychainDenied,
    /// The sign-in lacks permissions, or has ones S1 refuses.
    ScopesRefused,
}

impl SignedOutReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignInEnded => "sign_in_ended",
            Self::KeychainDenied => "keychain_denied",
            Self::ScopesRefused => "scopes_refused",
        }
    }
}

/// How the engine is currently kept up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlackMode {
    /// Polling is the whole source (no live channel exists).
    Polling,
    /// Polling because the live channel is down: `live_off`.
    PollingLiveOff,
    /// The live channel is up; the engine only reconciles.
    Reconcile,
}

/// Why the live channel is off, when it is more than "the connection dropped".
/// The words are closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveOffReason {
    /// Slack told the client Socket Mode is switched off for the app.
    SocketModeOff,
    /// Slack refused the app-level token (revoked or invalid).
    AppTokenInvalid,
}

impl LiveOffReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SocketModeOff => "socket_mode_off",
            Self::AppTokenInvalid => "app_token_invalid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshReason {
    Start,
    Retry,
    Opened,
    Wake,
    SignedIn,
}

impl From<FredRefreshReason> for RefreshReason {
    fn from(r: FredRefreshReason) -> Self {
        match r {
            FredRefreshReason::Opened => RefreshReason::Opened,
            FredRefreshReason::Retry | FredRefreshReason::Unknown => RefreshReason::Retry,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkError {
    /// The sign-in has no write permissions: Slack was not asked. A local mark
    /// was still recorded.
    Unavailable,
    NotSignedIn,
    UnknownConversation,
    /// `up_to` is newer than the newest message the source holds.
    BeyondNewest,
    /// `up_to` is older than the conversation's current read mark. Slack moves
    /// its mark to whatever it is given, so this would make newer messages
    /// unread; nothing was sent and the local mark is unchanged.
    Older,
    Slack(SlackError),
}

impl std::fmt::Display for MarkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("Slack did not give Fred permission to mark read"),
            Self::NotSignedIn => f.write_str("not signed in to Slack"),
            Self::UnknownConversation => f.write_str("that conversation is not known"),
            Self::BeyondNewest => f.write_str("that is newer than the newest message shown"),
            Self::Older => f.write_str("that is older than what is already marked read"),
            Self::Slack(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for MarkError {}

/// What S1c's live channel feeds the model.
#[derive(Debug, Clone)]
pub enum SlackEvent {
    Message {
        conversation: String,
        message: Message,
    },
    MessageChanged {
        conversation: String,
        message: Message,
    },
    MessageDeleted {
        conversation: String,
        ts: Ts,
    },
    /// A conversation the model has not listed yet got a live event: make room
    /// for it with the kind the event says (the next reconcile fills it in).
    Opened {
        conversation: String,
        kind: ConvKind,
    },
    /// Something was missed: catch up again.
    Resync,
}

pub enum SlackCommand {
    Refresh(RefreshReason),
    MarkRead {
        conversation: String,
        thread: Option<Ts>,
        up_to: Ts,
        reply: oneshot::Sender<Result<(), MarkError>>,
    },
    /// Messages older than `before` (or the newest), oldest first, at most
    /// `limit` (and 50). From the model; one call when it holds fewer.
    Messages {
        conversation: String,
        thread: Option<Ts>,
        before: Option<Ts>,
        limit: usize,
        reply: oneshot::Sender<Vec<Message>>,
    },
    /// [`Messages`](Self::Messages), rendered for the wire (names resolved from
    /// the model). S1d's `slack_conversation` and the Fred agent's read tool.
    Conversation {
        conversation: String,
        thread: Option<Ts>,
        before: Option<Ts>,
        limit: usize,
        reply: oneshot::Sender<Vec<super::wire::SlackMessageWire>>,
    },
    CredentialsChanged,
    /// `auth.revoke`, delete the stored sign-in, drop everything.
    SignOut {
        reply: Option<oneshot::Sender<()>>,
    },
    SetMode(SlackMode),
    /// S1c: one live event, translated from a Socket Mode envelope.
    Event(SlackEvent),
    /// S1c: the socket said `hello`. Reconcile mode starts with an immediate
    /// pass, and the state says Live only once that pass succeeded.
    GoLive,
    /// S1c: the live channel is down. Polling resumes at once.
    LiveOff(Option<LiveOffReason>),
}

#[derive(Clone, PartialEq)]
pub struct ConversationSummary {
    pub id: String,
    pub kind: ConvKind,
    pub name: String,
    pub is_ext_shared: bool,
    pub unread: u32,
    pub mentions: u32,
    pub latest: Option<Ts>,
}

impl std::fmt::Debug for ConversationSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversationSummary")
            .field("unread", &self.unread)
            .field("mentions", &self.mentions)
            .finish_non_exhaustive()
    }
}

/// What the source publishes: its state, the conversations and the Needs-you
/// input. S1d turns it into wire.
#[derive(Clone, PartialEq)]
pub struct SlackView {
    pub input: SlackInput,
    pub reason: Option<SignedOutReason>,
    pub mark_read_available: bool,
    /// Why `live_off`, when Slack said so (see [`LiveOffReason`]).
    pub live_reason: Option<LiveOffReason>,
    pub team: Option<Team>,
    /// The operator's user id and, once known, his name.
    pub me: Option<(String, Option<String>)>,
    /// The signed-in user's id (never printed: see the `Debug` below). The
    /// live channel drops envelopes authorised for anyone else.
    pub me_user_id: Option<String>,
    pub conversations: Vec<ConversationSummary>,
}

impl std::fmt::Debug for SlackView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackView")
            .field("state", &self.input.status.state)
            .field("rows", &self.input.rows.len())
            .field("conversations", &self.conversations.len())
            .finish_non_exhaustive()
    }
}

pub struct SlackHandle {
    pub rx: watch::Receiver<SlackView>,
    pub cmd: mpsc::Sender<SlackCommand>,
    facts: FactBus,
    retry: watch::Sender<u64>,
    /// The supervisor of the engine loop. Dropping the handle aborts it (and
    /// with it the loop), so the engine never outlives its owner.
    supervisor: tokio::task::JoinHandle<()>,
}

impl Drop for SlackHandle {
    fn drop(&mut self) {
        self.supervisor.abort();
    }
}

impl SlackHandle {
    /// Closed facts about what arrived (see `facts.rs`). Nothing consumes them yet.
    pub fn subscribe_facts(&self) -> broadcast::Receiver<SlackFact> {
        self.facts.subscribe()
    }

    /// Goes up by one each time the operator asks for a retry (S1c's live
    /// channel resets its failure count on it).
    pub fn subscribe_retry(&self) -> watch::Receiver<u64> {
        self.retry.subscribe()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Credentials not read yet.
    Starting,
    NotSetUp,
    SignedOut(SignedOutReason),
    Active,
}

struct CatchUp {
    /// Account, team, groups and the conversation list are loaded.
    listed: bool,
    queue: VecDeque<String>,
    /// DMs and priority channels still to read before `checked`.
    priority_left: usize,
    threads_done: bool,
}

/// What a failed call means for the work in progress.
enum Flow {
    Continue,
    Abort,
}

impl Flow {
    fn is_abort(&self) -> bool {
        matches!(self, Flow::Abort)
    }
}

#[derive(Default)]
struct Hot {
    conversations: Vec<String>,
    threads: Vec<(String, Ts)>,
}

pub struct SlackSource {
    store: Arc<dyn SlackCredentialStore>,
    factory: ClientFactory,
    timing: SlackTiming,
    state_path: Option<PathBuf>,
    clock: Clock,
    power: PowerSource,
    client: Option<Arc<SlackClient>>,
    model: Model,
    phase: Phase,
    mode: SlackMode,
    /// Reconcile mode was asked for (`GoLive`) and its first pass has not
    /// succeeded yet: the state still says `live_off`.
    live_pending: bool,
    live_reason: Option<LiveOffReason>,
    retry: watch::Sender<u64>,
    catch: Option<CatchUp>,
    mark_read_available: bool,
    /// Local read marks by conversation (also in `model` while it is populated).
    local_cursors: BTreeMap<String, Ts>,
    last_saved: Option<LocalState>,
    // schedule, all in clock milliseconds
    next_tick: u64,
    next_reconcile: u64,
    /// When the last reconcile pass began (not a catch-up or a poll).
    last_reconcile: Option<u64>,
    next_unread_check: u64,
    next_emoji: u64,
    next_power: u64,
    /// After a failed catch-up step, nothing is retried before this.
    catch_resume_at: u64,
    last_user_ok: u64,
    /// The heartbeat is not sent before this, whatever `last_user_ok` says: it
    /// moves when one is attempted (see [`heartbeat_due`](Self::heartbeat_due)).
    next_heartbeat: u64,
    /// Failed heartbeats in a row (any successful call resets it).
    heartbeat_failures: u32,
    on_battery: bool,
    sweep_at: usize,
    /// The last unread DM / channel `refresh_unread` read (round robin).
    info_cursor_dm: Option<String>,
    info_cursor_channel: Option<String>,
    user_calls: VecDeque<u64>,
    last_good: Option<DateTime<Utc>>,
    /// The latest iteration could not reach Slack.
    failing: bool,
    wake: Option<watch::Receiver<u64>>,
    facts: FactBus,
    view_tx: watch::Sender<SlackView>,
    /// Views actually sent on `view_tx` (see [`publishes`](Self::publishes)).
    published: AtomicU64,
    progress: Arc<AtomicU64>,
}

impl SlackSource {
    /// Build the engine without starting it. Tests drive it with [`step`](Self::step)
    /// and a manual clock; production uses [`spawn`](Self::spawn).
    pub fn new(
        store: Arc<dyn SlackCredentialStore>,
        factory: ClientFactory,
        cfg: SlackConfig,
    ) -> (Self, watch::Receiver<SlackView>) {
        let SlackConfig {
            timing,
            state_path,
            clock,
            power,
            wake,
        } = cfg;
        let local = state_path
            .as_deref()
            .map(LocalState::load)
            .unwrap_or_default();
        let mut model = Model::default();
        model.threads = local.tracked_threads();
        let now = clock.now_ms();
        let src = SlackSource {
            store,
            factory,
            timing,
            state_path,
            clock,
            power,
            client: None,
            model,
            phase: Phase::Starting,
            mode: SlackMode::Polling,
            live_pending: false,
            live_reason: None,
            retry: watch::channel(0).0,
            catch: None,
            mark_read_available: false,
            local_cursors: local.cursors.clone(),
            last_saved: Some(local),
            next_tick: now,
            next_reconcile: now,
            last_reconcile: None,
            next_unread_check: now,
            next_emoji: now,
            next_power: now,
            catch_resume_at: now,
            last_user_ok: now,
            next_heartbeat: now,
            heartbeat_failures: 0,
            on_battery: false,
            sweep_at: 0,
            info_cursor_dm: None,
            info_cursor_channel: None,
            user_calls: VecDeque::new(),
            last_good: None,
            failing: false,
            wake,
            facts: FactBus::new(),
            view_tx: watch::channel(empty_view()).0,
            published: AtomicU64::new(0),
            progress: Arc::new(AtomicU64::new(0)),
        };
        let view = src.build_view();
        let rx = src.view_tx.subscribe();
        src.view_tx.send_replace(view);
        (src, rx)
    }

    /// Start the engine under the Fred supervisor.
    pub fn spawn(
        store: Arc<dyn SlackCredentialStore>,
        factory: ClientFactory,
        cfg: SlackConfig,
    ) -> SlackHandle {
        let supervision = cfg.timing.supervision.clone();
        let poll = cfg.timing.tick_power;
        let (engine, rx) = Self::new(store, factory, cfg);
        let facts = engine.facts.clone();
        let retry = engine.retry.clone();
        let progress = engine.progress.clone();
        let (cmd, cmd_rx) = mpsc::channel(32);
        let shared = Arc::new(Mutex::new((engine, cmd_rx)));
        let supervisor = fred_supervisor::supervise_with_progress(
            "slack",
            poll,
            supervision,
            progress,
            move |heartbeat| {
                let shared = shared.clone();
                async move { run_loop(shared, heartbeat).await }
            },
        );
        SlackHandle {
            rx,
            cmd,
            facts,
            retry,
            supervisor,
        }
    }

    pub fn subscribe_facts(&self) -> broadcast::Receiver<SlackFact> {
        self.facts.subscribe()
    }

    pub fn view(&self) -> SlackView {
        self.build_view()
    }

    /// How many views this engine has sent to its watchers so far (the pacing
    /// harness bounds it; a watcher's `changed()` cannot count more than one
    /// per look).
    pub fn publishes(&self) -> u64 {
        self.published.load(Ordering::Relaxed)
    }

    /// Goes up by one at each operator Retry (the live channel watches it).
    pub fn subscribe_retry(&self) -> watch::Receiver<u64> {
        self.retry.subscribe()
    }

    /// Run whatever is due, under the iteration deadline, and publish the view.
    pub async fn step(&mut self) {
        let progress = self.progress.clone();
        let limit = self.timing.supervision.iteration_timeout;
        let outcome = fred_supervisor::within_deadline(limit, &progress, self.run_due()).await;
        if outcome.is_err() {
            warn!("slack iteration exceeded its deadline");
            self.failing = true;
        }
        self.publish();
    }

    /// Run one command, under the same deadline.
    pub async fn handle(&mut self, cmd: SlackCommand) {
        let progress = self.progress.clone();
        let limit = self.timing.supervision.iteration_timeout;
        let outcome =
            fred_supervisor::within_deadline(limit, &progress, self.run_command(cmd)).await;
        if outcome.is_err() {
            warn!("slack command exceeded its deadline");
        }
        self.publish();
    }

    /// How long `run_loop` sleeps after a step: `next_due`, never below
    /// [`MIN_LOOP_WAIT`]. This is the only place the wait is computed; the
    /// pacing harness (`tests/slack_pacing.rs`) drives the engine through it,
    /// so the harness and the loop cannot drift apart.
    pub fn loop_wait(&self) -> Duration {
        self.next_due().max(MIN_LOOP_WAIT)
    }

    /// How long until something is due. Zero while there is work to do now.
    pub fn next_due(&self) -> Duration {
        let now = self.clock.now_ms();
        let due = match self.phase {
            Phase::Starting => now,
            Phase::NotSetUp | Phase::SignedOut(_) => now + ms(NO_CLIENT_RECHECK),
            // `run_due` does nothing without a client, so none of the deadlines
            // below would ever move: wait as a signed-out source does.
            Phase::Active if self.client.is_none() => now + ms(NO_CLIENT_RECHECK),
            Phase::Active => {
                if self.catching_up() {
                    self.catch_resume_at
                } else {
                    let due = self
                        .heartbeat_due()
                        .min(self.next_power)
                        .min(self.next_emoji);
                    // Only the schedule `run_due` actually runs: in Reconcile no
                    // tick runs, so `next_tick` is never moved and would read
                    // "due now" forever (a busy loop).
                    if self.mode == SlackMode::Reconcile {
                        due.min(self.next_reconcile).min(self.next_unread_check)
                    } else {
                        due.min(self.next_tick)
                    }
                }
            }
        };
        Duration::from_millis(due.saturating_sub(now))
    }

    /// Feed one live event into the model (S1c translates the envelopes).
    pub fn apply_event(&mut self, event: SlackEvent) {
        if self.phase != Phase::Active {
            return;
        }
        match event {
            SlackEvent::Message {
                conversation,
                message,
            } => {
                self.ingest(&conversation, vec![Parsed::plain(message)], true);
            }
            SlackEvent::MessageChanged {
                conversation,
                message,
            } => {
                if let Some(c) = self.model.conversations.get_mut(&conversation) {
                    c.absorb([message]);
                }
            }
            SlackEvent::MessageDeleted { conversation, ts } => {
                if let Some(c) = self.model.conversations.get_mut(&conversation) {
                    c.remove(ts);
                }
            }
            SlackEvent::Opened { conversation, kind } => {
                self.model
                    .conversations
                    .entry(conversation.clone())
                    .or_insert_with(|| Conversation::new(&conversation, kind));
            }
            SlackEvent::Resync => self.start_catch_up(),
        }
        rules::recompute(&mut self.model);
        self.persist();
        self.publish();
    }

    /// Mark a conversation (or a thread) read up to `up_to`.
    ///
    /// A conversation: `conversations.mark` when the sign-in may write, then the
    /// cursor moves. Without write permission Slack is never asked: the mark is
    /// kept locally and `Unavailable` comes back. A thread: Nostromo's own
    /// marker only; Slack's thread state is never touched.
    ///
    /// Never backwards: Slack moves its read mark to whatever ts it is given, so
    /// an `up_to` older than the conversation's current mark (Slack's `last_read`
    /// when Fred knows it, else the local mark) is refused with `Older`, with no
    /// Slack call and the local mark unchanged. An `up_to` equal to the current
    /// mark has nothing to do: success, no Slack call.
    pub async fn mark_read(
        &mut self,
        conversation: &str,
        thread: Option<Ts>,
        up_to: Ts,
    ) -> Result<(), MarkError> {
        if self.phase != Phase::Active {
            return Err(MarkError::NotSignedIn);
        }
        let Some(conv) = self.model.conversations.get(conversation) else {
            return Err(MarkError::UnknownConversation);
        };
        let newest = match thread {
            Some(t) => conv
                .recent
                .iter()
                .filter(|m| m.thread_ts == Some(t))
                .map(|m| m.ts)
                .fold(t, Ts::max),
            None => conv.newest_held().unwrap_or(Ts::ZERO),
        };
        if up_to > newest {
            return Err(MarkError::BeyondNewest);
        }

        if let Some(thread_ts) = thread {
            match self.model.thread_mut(conversation, thread_ts) {
                Some(t) => t.marker = t.marker.max(up_to),
                None => self
                    .model
                    .track_thread(conversation, thread_ts, false, false, up_to),
            }
        } else if !self.mark_read_available {
            self.set_local_mark(conversation, up_to);
            self.after_local_change();
            return Err(MarkError::Unavailable);
        } else {
            if let Some(current) = self.current_read_mark(conversation) {
                if up_to < current {
                    return Err(MarkError::Older);
                }
                if up_to == current {
                    return Ok(());
                }
            }
            let params = [
                ("channel", conversation.to_owned()),
                ("ts", up_to.to_string()),
            ];
            self.api(SlackMethod::ConversationsMark, &params)
                .await
                .map_err(MarkError::Slack)?;
            if let Some(c) = self.model.conversations.get_mut(conversation) {
                if c.cursor == ReadCursor::Slack {
                    c.last_read = Some(c.last_read.map_or(up_to, |l| l.max(up_to)));
                }
            }
            self.set_local_mark(conversation, up_to);
        }
        self.after_local_change();
        Ok(())
    }

    /// Slack's `last_read` (as last read) when Fred has one to go on, else the local mark.
    fn current_read_mark(&self, conversation: &str) -> Option<Ts> {
        let c = self.model.conversations.get(conversation)?;
        match (c.cursor, c.last_read) {
            (ReadCursor::Slack, Some(last_read)) => Some(last_read),
            _ => c.local_mark,
        }
    }

    // ── engine ─────────────────────────────────────────────────────────────

    async fn run_due(&mut self) {
        self.reread_power().await;
        if self.phase == Phase::Starting {
            self.load_credentials().await;
        }
        if self.woke() && self.phase == Phase::Active {
            self.start_catch_up();
        }
        if self.phase != Phase::Active || self.client.is_none() {
            return;
        }
        self.run_catch_up().await;
        if self.phase != Phase::Active {
            return;
        }
        let now = self.clock.now_ms();
        // Reading the conversations once is the catch-up's job; ticks wait for it
        // so the two never read the same conversations twice.
        if !self.catching_up() {
            match self.mode {
                SlackMode::Reconcile => self.run_reconcile(now).await,
                _ if now >= self.next_tick => self.run_tick().await,
                _ => {}
            }
        }
        if self.phase != Phase::Active {
            return;
        }
        let now = self.clock.now_ms();
        if now >= self.heartbeat_due() {
            self.run_heartbeat(now).await;
        }
        if now >= self.next_emoji {
            self.next_emoji = now + ms(self.timing.emoji_every);
            self.load_emoji().await;
        }
        self.resolve_users().await;
        rules::recompute(&mut self.model);
        self.persist();
    }

    async fn reread_power(&mut self) {
        let now = self.clock.now_ms();
        if now >= self.next_power {
            // Advanced on attempt, like every deadline `next_due` counts.
            self.next_power = now + ms(self.timing.power_reread);
            self.on_battery = self.power.read().await == Power::Battery;
        }
    }

    /// Did the machine wake since the last look?
    fn woke(&mut self) -> bool {
        let Some(rx) = &mut self.wake else {
            return false;
        };
        let changed = rx.has_changed().unwrap_or(false);
        if changed {
            rx.borrow_and_update();
        }
        changed
    }

    async fn run_command(&mut self, cmd: SlackCommand) {
        match cmd {
            SlackCommand::Refresh(reason) => match reason {
                RefreshReason::Retry => {
                    self.retry.send_modify(|n| *n += 1);
                    match self.phase {
                        Phase::SignedOut(SignedOutReason::SignInEnded) => {}
                        Phase::Active => self.start_catch_up(),
                        _ => self.phase = Phase::Starting,
                    }
                }
                RefreshReason::Opened => self.next_tick = self.clock.now_ms(),
                _ => match self.phase {
                    Phase::Active => self.start_catch_up(),
                    _ => self.phase = Phase::Starting,
                },
            },
            SlackCommand::CredentialsChanged => {
                self.client = None;
                self.model.reset_content();
                self.phase = Phase::Starting;
            }
            SlackCommand::Event(event) => self.apply_event(event),
            SlackCommand::GoLive => {
                self.mode = SlackMode::Reconcile;
                self.live_pending = true;
                self.live_reason = None;
                let now = self.clock.now_ms();
                // Right away, unless a pass ran lately: a socket that flaps
                // does not buy a pass per connection.
                self.next_reconcile = self
                    .last_reconcile
                    .map_or(now, |at| now.max(at + ms(self.timing.golive_min_gap)));
                self.next_unread_check = now + ms(self.unread_interval());
            }
            SlackCommand::LiveOff(reason) => {
                self.mode = SlackMode::PollingLiveOff;
                self.live_pending = false;
                self.live_reason = reason;
                // Whatever the socket missed is read by polling right away.
                self.next_tick = self.clock.now_ms();
            }
            SlackCommand::SetMode(mode) => {
                self.mode = mode;
                self.live_pending = false;
                let now = self.clock.now_ms();
                self.next_tick = now;
                self.next_reconcile = now + ms(self.timing.reconcile_every);
                self.next_unread_check = now;
            }
            SlackCommand::MarkRead {
                conversation,
                thread,
                up_to,
                reply,
            } => {
                let r = self.mark_read(&conversation, thread, up_to).await;
                let _ = reply.send(r);
            }
            SlackCommand::Messages {
                conversation,
                thread,
                before,
                limit,
                reply,
            } => {
                let msgs = self.messages(&conversation, thread, before, limit).await;
                let _ = reply.send(msgs);
            }
            SlackCommand::Conversation {
                conversation,
                thread,
                before,
                limit,
                reply,
            } => {
                let msgs = self.messages(&conversation, thread, before, limit).await;
                let wire = msgs
                    .iter()
                    .map(|m| super::wire::message_wire(m, &self.model))
                    .collect();
                let _ = reply.send(wire);
            }
            SlackCommand::SignOut { reply } => {
                if self.client.is_some() {
                    let _ = self.api(SlackMethod::AuthRevoke, &[]).await;
                }
                let _ = run_blocking(self.store.clone(), KEYCHAIN_TIMEOUT, |s| s.delete()).await;
                self.drop_content(Phase::NotSetUp);
                self.forget_local_marks();
                if let Some(reply) = reply {
                    let _ = reply.send(());
                }
            }
        }
    }

    async fn load_credentials(&mut self) {
        let loaded = run_blocking(self.store.clone(), KEYCHAIN_TIMEOUT, |s| s.load()).await;
        match loaded {
            Ok(Some(creds)) => {
                self.client = Some(Arc::new((self.factory)(creds)));
                self.phase = Phase::Active;
                self.start_catch_up();
            }
            Ok(None) | Err(StoreError::Unsupported) => self.drop_content(Phase::NotSetUp),
            Err(StoreError::Denied) | Err(StoreError::Other(_)) => {
                self.drop_content(Phase::SignedOut(SignedOutReason::KeychainDenied))
            }
            Err(StoreError::Corrupt) => {
                self.drop_content(Phase::SignedOut(SignedOutReason::SignInEnded))
            }
        }
    }

    /// Forget every piece of Slack content and stop calling Slack. Tracked
    /// threads and local marks are ids and timestamps and stay.
    fn drop_content(&mut self, phase: Phase) {
        self.client = None;
        self.catch = None;
        self.model.reset_content();
        self.failing = false;
        self.last_good = None;
        self.mark_read_available = false;
        self.phase = phase;
    }

    /// An explicit sign-out is the person asking for it all to go: the local
    /// marks and tracked threads, in memory and on disk. Best effort: the
    /// sign-out never fails because the file could not be removed. (A change of
    /// credentials is not this: it keeps them.)
    fn forget_local_marks(&mut self) {
        self.local_cursors.clear();
        self.model.threads.clear();
        // Empty is what is "on disk" now, so `persist` does not write it back.
        self.last_saved = Some(LocalState::default());
        if let Some(path) = &self.state_path {
            if std::fs::remove_file(path).is_err() && path.exists() {
                debug!("slack: could not remove the local state file");
            }
        }
    }

    /// The catch-up still has conversations to list or read.
    fn catching_up(&self) -> bool {
        self.catch
            .as_ref()
            .is_some_and(|c| !c.listed || !c.queue.is_empty())
    }

    fn start_catch_up(&mut self) {
        let now = self.clock.now_ms();
        self.catch_resume_at = now;
        // A wake, a Retry or a sign-in is on purpose: a socket coming back
        // after one reconciles at once.
        self.last_reconcile = None;
        self.catch = Some(CatchUp {
            listed: false,
            queue: VecDeque::new(),
            priority_left: 0,
            threads_done: false,
        });
        self.next_tick = now;
        self.next_reconcile = if self.live_pending {
            now
        } else {
            now + ms(self.timing.reconcile_every)
        };
        self.next_unread_check = now;
        self.next_emoji = now;
    }

    // ── catching up ────────────────────────────────────────────────────────

    async fn run_catch_up(&mut self) {
        let Some(catch) = &self.catch else { return };
        if self.clock.now_ms() < self.catch_resume_at {
            return;
        }
        if !catch.listed && self.list_everything().await.is_err() {
            // Try again after a tick; the state says why.
            self.retry_catch_up_after_tick();
            return;
        }
        for _ in 0..CATCH_UP_CHUNK {
            let Some(catch) = &mut self.catch else { return };
            let Some(id) = catch.queue.pop_front() else {
                break;
            };
            catch.priority_left = catch.priority_left.saturating_sub(1);
            if self.load_conversation(&id).await.is_abort() {
                if let Some(c) = &mut self.catch {
                    c.queue.push_front(id);
                }
                self.retry_catch_up_after_tick();
                return;
            }
            if self.client.is_none() {
                return;
            }
        }
        let Some(catch) = &self.catch else { return };
        let (drained, threads_done, priority_left) = (
            catch.queue.is_empty() && catch.listed,
            catch.threads_done,
            catch.priority_left,
        );
        if drained {
            if !threads_done {
                self.refresh_tracked_threads().await;
                if let Some(c) = &mut self.catch {
                    c.threads_done = true;
                }
            }
            if self.client.is_some() {
                // Everything was just read: the first tick is one interval away.
                let now = self.clock.now_ms();
                self.next_tick = now + ms(self.tick_interval());
                self.next_unread_check = now + ms(self.unread_interval());
                self.catch = None;
                self.mark_good();
            }
        } else if priority_left == 0 {
            self.mark_good();
        }
    }

    fn retry_catch_up_after_tick(&mut self) {
        self.catch_resume_at = self.clock.now_ms() + ms(self.tick_interval());
    }

    /// `auth.test`, `team.info`, `usergroups.list`, `users.conversations`.
    async fn list_everything(&mut self) -> Result<(), ()> {
        let info = match self.api_auth_test().await {
            Ok(i) => i,
            Err(e) => {
                self.classify(&e);
                return Err(());
            }
        };
        let scopes = check_s1_scopes(&info.scopes);
        if !scopes.missing.is_empty() || !scopes.unexpected.is_empty() {
            self.drop_content(Phase::SignedOut(SignedOutReason::ScopesRefused));
            return Err(());
        }
        self.mark_read_available = scopes.mark_read_available;

        let team = self.fetch_team().await?;
        let groups = self.fetch_groups(&info.user_id).await?;
        self.model.me = Some(Me {
            user_id: info.user_id,
            groups,
        });
        if team.is_some() {
            self.model.team = team;
        }

        let listed = match self.list_conversations().await {
            Ok(l) => l,
            Err(e) => {
                self.classify(&e);
                return Err(());
            }
        };
        let (queue, priority_left) = self.adopt_listing(&listed);
        if let Some(c) = &mut self.catch {
            c.listed = true;
            c.queue = queue;
            c.priority_left = priority_left;
        }
        Ok(())
    }

    /// The workspace; `None` when Slack would not say but the sign-in is fine.
    async fn fetch_team(&mut self) -> Result<Option<Team>, ()> {
        match self.api(SlackMethod::TeamInfo, &[]).await {
            Ok(v) => {
                let t = &v["team"];
                Ok(Some(Team {
                    id: str_of(t, "id"),
                    name: str_of(t, "name"),
                    domain: str_of(t, "domain"),
                }))
            }
            Err(e) if self.classify(&e).is_abort() => Err(()),
            Err(_) => Ok(None),
        }
    }

    /// The user groups `user_id` belongs to; the known ones when Slack would not say.
    async fn fetch_groups(&mut self, user_id: &str) -> Result<Vec<String>, ()> {
        match self
            .api(
                SlackMethod::UsergroupsList,
                &[("include_users", "true".into())],
            )
            .await
        {
            Ok(v) => Ok(v["usergroups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|g| {
                    g["users"]
                        .as_array()
                        .is_some_and(|us| us.iter().any(|u| u.as_str() == Some(user_id)))
                })
                .map(|g| str_of(g, "id"))
                .collect()),
            Err(e) if self.classify(&e).is_abort() => Err(()),
            Err(_) => Ok(self
                .model
                .me
                .as_ref()
                .map(|m| m.groups.clone())
                .unwrap_or_default()),
        }
    }

    /// Make the model's conversations the listed ones, and return the read
    /// order (every DM, then the channels, most recently updated first) with
    /// how many of them are read before the state says `checked`.
    fn adopt_listing(&mut self, listed: &[Value]) -> (VecDeque<String>, usize) {
        let mut dms: Vec<(u64, String)> = Vec::new();
        let mut channels: Vec<(u64, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for v in listed {
            let id = str_of(v, "id");
            if id.is_empty() {
                continue;
            }
            seen.insert(id.clone());
            let kind = kind_of(v);
            let conv = self
                .model
                .conversations
                .entry(id.clone())
                .or_insert_with(|| Conversation::new(&id, kind));
            apply_listing(conv, v);
            if conv.local_mark.is_none() {
                conv.local_mark = self.local_cursors.get(&id).copied();
            }
            let updated = v["updated"].as_u64().unwrap_or(0);
            if kind.is_dm() {
                dms.push((updated, id));
            } else {
                channels.push((updated, id));
            }
        }
        self.model.conversations.retain(|id, _| seen.contains(id));
        dms.sort_by(|a, b| b.cmp(a));
        channels.sort_by(|a, b| b.cmp(a));
        let priority = dms.len() + channels.len().min(PRIORITY_CHANNELS);
        let queue = dms.into_iter().chain(channels).map(|(_, id)| id).collect();
        (queue, priority)
    }

    async fn api_auth_test(&mut self) -> Result<AuthTestInfo, SlackError> {
        let Some(client) = self.client.clone() else {
            return Err(SlackError::Auth(AuthFailure::NotAuthed));
        };
        let r = client.auth_test().await;
        self.note_outcome(&r);
        r
    }

    async fn list_conversations(&mut self) -> Result<Vec<Value>, SlackError> {
        let mut out = Vec::new();
        let mut cursor = String::new();
        for _ in 0..MAX_PAGES {
            let mut params = vec![
                ("types", "im,mpim,public_channel,private_channel".to_owned()),
                ("exclude_archived", "true".to_owned()),
                ("limit", "200".to_owned()),
            ];
            if !cursor.is_empty() {
                params.push(("cursor", cursor.clone()));
            }
            let v = self.api(SlackMethod::UsersConversations, &params).await?;
            if let Some(items) = v["channels"].as_array() {
                out.extend(items.iter().cloned());
            }
            cursor = v["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            if cursor.is_empty() {
                break;
            }
        }
        Ok(out)
    }

    /// `info` and the messages a conversation needs to be current.
    async fn load_conversation(&mut self, id: &str) -> Flow {
        if self.refresh_info(id).await.is_abort() {
            return Flow::Abort;
        }
        let Some(conv) = self.model.conversations.get(id) else {
            return Flow::Continue;
        };
        let (cursor_kind, last_read, local_mark) = (conv.cursor, conv.last_read, conv.local_mark);
        match (cursor_kind, last_read, local_mark) {
            // First sight of a conversation Slack gives no cursor for: the
            // newest message becomes the local mark, so history is not unread.
            (ReadCursor::Local, _, None) => self.first_sight(id).await,
            (_, Some(read), _) => self.fetch_history(id, Some(read), false).await,
            _ => self.fetch_history(id, None, false).await,
        }
    }

    async fn first_sight(&mut self, id: &str) -> Flow {
        let params = [("channel", id.to_owned()), ("limit", "1".to_owned())];
        match self.api(SlackMethod::ConversationsHistory, &params).await {
            Ok(v) => {
                let msgs = parse_messages(&v);
                let newest = msgs.iter().map(|p| p.msg.ts).max().unwrap_or(Ts::ZERO);
                self.set_local_mark(id, newest);
                self.ingest(id, msgs, false);
                Flow::Continue
            }
            Err(e) => self.classify(&e),
        }
    }

    async fn refresh_tracked_threads(&mut self) {
        let mut threads: Vec<(String, Ts)> = self
            .model
            .threads
            .iter()
            .filter(|t| self.model.conversations.contains_key(&t.conversation))
            .map(|t| (t.conversation.clone(), t.thread_ts))
            .collect();
        threads.sort_by_key(|t| Reverse(t.1));
        threads.truncate(CATCH_UP_THREADS);
        for (conv, ts) in threads {
            if self.poll_replies(&conv, ts, false).await.is_abort() {
                return;
            }
        }
    }

    // ── polling ────────────────────────────────────────────────────────────

    fn tick_interval(&self) -> Duration {
        if self.on_battery {
            self.timing.tick_battery
        } else {
            self.timing.tick_power
        }
    }

    /// How long without a successful call before one `auth.test`. On battery a
    /// tick is already a call every 120 s, so the heartbeat never fires between
    /// ticks (a revoked sign-in is then seen within one tick).
    fn heartbeat_interval(&self) -> Duration {
        if self.on_battery {
            self.timing.auth_heartbeat.max(self.timing.tick_battery)
        } else {
            self.timing.auth_heartbeat
        }
    }

    /// When the next `auth.test` is due: one interval after the last successful
    /// user call, and never before the deadline the last attempt set. `next_due`
    /// and `run_due` both read it, so they cannot disagree.
    fn heartbeat_due(&self) -> u64 {
        (self.last_user_ok + ms(self.heartbeat_interval())).max(self.next_heartbeat)
    }

    /// One `auth.test`. Its deadline moves when it is attempted, not when it
    /// succeeds (the network can be down for hours), and backs off while it
    /// keeps failing: the interval doubled per failure in a row, at most
    /// [`HEARTBEAT_BACKOFF_MAX`]. A refused sign-in still signs out (`api`).
    async fn run_heartbeat(&mut self, now: u64) {
        let interval = ms(self.heartbeat_interval());
        self.next_heartbeat = now + interval;
        if let Err(e) = self.api(SlackMethod::AuthTest, &[]).await {
            let backoff = interval
                .saturating_mul(1u64 << self.heartbeat_failures.min(16))
                .min(ms(HEARTBEAT_BACKOFF_MAX));
            self.next_heartbeat = now + backoff;
            self.heartbeat_failures = self.heartbeat_failures.saturating_add(1);
            self.classify(&e);
        }
    }

    fn unread_interval(&self) -> Duration {
        if self.on_battery {
            self.timing.unread_check_battery
        } else {
            self.timing.unread_check_power
        }
    }

    async fn run_tick(&mut self) {
        self.next_tick = self.clock.now_ms() + ms(self.tick_interval());
        let hot = self.hot_set(HOT_MAX);
        let ok = self.read_hot(&hot).await
            && self.refresh_unread().await
            && self.sweep(SWEEP_POLLING, &hot).await;
        self.finish_pass(ok);
    }

    async fn run_reconcile(&mut self, now: u64) {
        if now >= self.next_reconcile {
            self.last_reconcile = Some(now);
            self.next_reconcile = now + ms(self.timing.reconcile_every);
            self.next_unread_check = now + ms(self.unread_interval());
            let ok = self.reconcile_membership().await
                && {
                    let hot = self.hot_set(RECONCILE_HOT);
                    self.read_hot(&hot).await && self.sweep(SWEEP_RECONCILE, &hot).await
                }
                && self.refresh_unread().await;
            if ok {
                self.live_pending = false;
            } else if self.live_pending {
                // Live is not shown until a pass succeeds: look again soon.
                self.next_reconcile = now + 60_000;
            }
            self.finish_pass(ok);
        } else if now >= self.next_unread_check {
            self.next_unread_check = now + ms(self.unread_interval());
            let ok = self.refresh_unread().await;
            self.finish_pass(ok);
        }
    }

    fn finish_pass(&mut self, ok: bool) {
        if self.phase != Phase::Active {
            return;
        }
        self.failing = !ok;
        if ok {
            self.mark_good();
        }
    }

    fn mark_good(&mut self) {
        self.failing = false;
        self.last_good = Some(self.clock.to_utc(self.clock.now_ms()));
    }

    /// The conversations and threads worth reading every tick, newest activity
    /// first, at most `max` in all.
    fn hot_set(&self, max: usize) -> Hot {
        let now = self.now_ts().secs();
        let me = self.model.me.as_ref();
        // (latest activity, conversation, the thread's root when it is a thread)
        let mut scored: Vec<(u64, String, Option<Ts>)> = Vec::new();
        for c in self.model.conversations.values().filter(|c| c.informed) {
            let latest = c.latest_seen.map_or(0, Ts::secs);
            let recent_dm = c.kind.is_dm() && now.saturating_sub(latest) <= DM_HOT_DAYS * DAY_SECS;
            let involves_me = || {
                c.recent.iter().any(|m| {
                    now.saturating_sub(m.ts.secs()) <= DAY_SECS
                        && me.is_some_and(|me| {
                            m.user == me.user_id || rules::mentions_me(&m.text, me)
                        })
                })
            };
            if recent_dm || c.unread > 0 || involves_me() {
                scored.push((latest, c.id.clone(), None));
            }
        }
        for t in &self.model.threads {
            let active = t.latest_reply.max(t.thread_ts).secs();
            if (t.mine || t.mentioned)
                && now.saturating_sub(active) <= DAY_SECS
                && self.model.conversations.contains_key(&t.conversation)
            {
                scored.push((active, t.conversation.clone(), Some(t.thread_ts)));
            }
        }
        scored.sort_by_key(|s| Reverse(s.0));
        scored.truncate(max);
        let mut hot = Hot::default();
        for (_, id, thread) in scored {
            match thread {
                None => hot.conversations.push(id),
                Some(ts) => hot.threads.push((id, ts)),
            }
        }
        hot
    }

    /// New messages of the hot conversations and replies of the hot threads.
    async fn read_hot(&mut self, hot: &Hot) -> bool {
        for id in &hot.conversations {
            if self.client.is_none() {
                return false;
            }
            if self.poll_history(id).await.is_abort() {
                return false;
            }
        }
        for (conv, ts) in &hot.threads {
            if self.client.is_none() {
                return false;
            }
            if self.poll_replies(conv, *ts, true).await.is_abort() {
                return false;
            }
        }
        true
    }

    /// `info` for the unread conversations, at most [`INFO_PER_TICK`] per call
    /// (the budget), so it sees `last_read` move when he read one somewhere
    /// else. Unread DMs and group DMs are read first (they carry real counts):
    /// half the slots are theirs, more when channels leave some free. Each
    /// class is round robin from where the last call stopped, so with any
    /// number unread every one is reached within a bounded number of ticks.
    async fn refresh_unread(&mut self) -> bool {
        let (mut dms, mut channels) = (Vec::new(), Vec::new());
        // `conversations` is a BTreeMap: ids come sorted, which the cursors need.
        for c in self.model.conversations.values().filter(|c| c.unread > 0) {
            if c.kind.is_dm() {
                dms.push(c.id.clone());
            } else {
                channels.push(c.id.clone());
            }
        }
        let dm_take = dms
            .len()
            .min((INFO_PER_TICK / 2).max(INFO_PER_TICK.saturating_sub(channels.len())));
        let ch_take = channels.len().min(INFO_PER_TICK - dm_take);
        let mut batch = round_robin(&dms, &mut self.info_cursor_dm, dm_take);
        batch.extend(round_robin(
            &channels,
            &mut self.info_cursor_channel,
            ch_take,
        ));
        for id in batch {
            if self.client.is_none() {
                return false;
            }
            if self.refresh_info(&id).await.is_abort() {
                return false;
            }
        }
        rules::recompute(&mut self.model);
        true
    }

    /// The next `n` channels outside the hot set, round robin.
    async fn sweep(&mut self, n: usize, hot: &Hot) -> bool {
        let hot_ids: HashSet<&String> = hot.conversations.iter().collect();
        let cold: Vec<String> = self
            .model
            .conversations
            .values()
            .filter(|c| !c.kind.is_dm() && c.informed && !hot_ids.contains(&c.id))
            .map(|c| c.id.clone())
            .collect();
        if cold.is_empty() {
            return true;
        }
        let start = self.sweep_at % cold.len();
        let take = n.min(cold.len());
        self.sweep_at = (start + take) % cold.len();
        for i in 0..take {
            let id = cold[(start + i) % cold.len()].clone();
            if self.client.is_none() {
                return false;
            }
            if self.poll_history(&id).await.is_abort() {
                return false;
            }
        }
        true
    }

    async fn reconcile_membership(&mut self) -> bool {
        let listed = match self.list_conversations().await {
            Ok(l) => l,
            Err(e) => return !self.classify(&e).is_abort(),
        };
        let mut seen = HashSet::new();
        let mut added = Vec::new();
        for v in &listed {
            let id = str_of(v, "id");
            if id.is_empty() {
                continue;
            }
            seen.insert(id.clone());
            if !self.model.conversations.contains_key(&id) {
                let mut c = Conversation::new(&id, kind_of(v));
                apply_listing(&mut c, v);
                c.local_mark = self.local_cursors.get(&id).copied();
                self.model.conversations.insert(id.clone(), c);
                added.push(id);
            }
        }
        self.model.conversations.retain(|id, _| seen.contains(id));
        for id in added {
            if self.load_conversation(&id).await.is_abort() {
                return false;
            }
        }
        true
    }

    // ── single reads ───────────────────────────────────────────────────────

    async fn refresh_info(&mut self, id: &str) -> Flow {
        match self
            .api(
                SlackMethod::ConversationsInfo,
                &[("channel", id.to_owned())],
            )
            .await
        {
            Ok(v) => {
                self.apply_info(id, &v["channel"]);
                Flow::Continue
            }
            Err(e) => self.classify_for(id, &e),
        }
    }

    fn apply_info(&mut self, id: &str, v: &Value) {
        let stored_mark = self.local_cursors.get(id).copied();
        let Some(c) = self.model.conversations.get_mut(id) else {
            return;
        };
        c.kind = kind_of(v);
        c.is_ext_shared = v["is_ext_shared"].as_bool().unwrap_or(c.is_ext_shared);
        if let Some(n) = v["name"].as_str() {
            c.name = n.to_owned();
        }
        if let Some(u) = v["user"].as_str() {
            c.peer = Some(u.to_owned());
        }
        match v["last_read"].as_str().and_then(Ts::parse) {
            Some(lr) => {
                c.last_read = Some(lr);
                c.cursor = ReadCursor::Slack;
                c.latest_seen = Some(c.latest_seen.map_or(lr, |l| l.max(lr)));
            }
            None if !c.informed => {
                c.cursor = ReadCursor::Local;
                c.local_mark = c.local_mark.or(stored_mark);
            }
            None => {}
        }
        c.info_unread = v["unread_count_display"]
            .as_u64()
            .map(|n| n.min(u32::MAX as u64) as u32);
        c.informed = true;
        if let Some(me) = &self.model.me {
            rules::recount(c, me);
        }
    }

    async fn poll_history(&mut self, id: &str) -> Flow {
        if self.blocked(SlackMethod::ConversationsHistory) {
            return Flow::Continue;
        }
        let Some(c) = self.model.conversations.get(id) else {
            return Flow::Continue;
        };
        let oldest = c.latest_seen.filter(|t| *t > Ts::ZERO);
        // A Local-cursor conversation with no mark yet is a first sight.
        if c.cursor == ReadCursor::Local && c.local_mark.is_none() {
            return self.first_sight(id).await;
        }
        self.fetch_history(id, oldest, true).await
    }

    async fn fetch_history(&mut self, id: &str, oldest: Option<Ts>, emit: bool) -> Flow {
        if self.blocked(SlackMethod::ConversationsHistory) {
            return Flow::Continue;
        }
        let mut params = vec![("channel", id.to_owned())];
        match oldest {
            Some(o) => {
                params.push(("oldest", o.to_string()));
                params.push(("limit", HISTORY_LIMIT.to_string()));
            }
            None => params.push(("limit", "20".to_owned())),
        }
        match self.api(SlackMethod::ConversationsHistory, &params).await {
            Ok(v) => {
                self.ingest(id, parse_messages(&v), emit);
                Flow::Continue
            }
            Err(e) => self.classify_for(id, &e),
        }
    }

    async fn poll_replies(&mut self, conv: &str, thread_ts: Ts, emit: bool) -> Flow {
        if self.blocked(SlackMethod::ConversationsReplies) {
            return Flow::Continue;
        }
        let oldest = self
            .model
            .threads
            .iter()
            .find(|t| t.conversation == conv && t.thread_ts == thread_ts)
            .map(|t| t.latest_reply.max(t.thread_ts))
            .unwrap_or(thread_ts);
        let params = [
            ("channel", conv.to_owned()),
            ("ts", thread_ts.to_string()),
            ("oldest", oldest.to_string()),
            ("limit", HISTORY_LIMIT.to_string()),
        ];
        match self.api(SlackMethod::ConversationsReplies, &params).await {
            Ok(v) => {
                let msgs: Vec<Parsed> = parse_messages(&v)
                    .into_iter()
                    .filter(|p| p.msg.ts != thread_ts)
                    .collect();
                if let Some(newest) = msgs.iter().map(|p| p.msg.ts).max() {
                    if let Some(t) = self.model.thread_mut(conv, thread_ts) {
                        t.latest_reply = t.latest_reply.max(newest);
                    }
                }
                self.ingest(conv, msgs, emit);
                Flow::Continue
            }
            Err(e) => self.classify_for(conv, &e),
        }
    }

    /// Put messages into the model: track threads, publish facts for what is new.
    fn ingest(&mut self, id: &str, msgs: Vec<Parsed>, emit: bool) {
        let Some(me) = self.model.me.clone() else {
            return;
        };
        self.model
            .conversations
            .entry(id.to_owned())
            .or_insert_with(|| Conversation::new(id, ConvKind::Public));
        let mut fresh: Vec<(Ts, FactKind)> = Vec::new();
        for p in &msgs {
            let m = &p.msg;
            let known = self.model.conversations[id]
                .recent
                .iter()
                .any(|x| x.ts == m.ts);
            self.track_threads(id, p, &me);
            if emit && !known && m.user != me.user_id {
                fresh.push((m.ts, self.fact_kind(id, m, &me)));
            }
        }
        if let Some(c) = self.model.conversations.get_mut(id) {
            c.absorb(msgs.into_iter().map(|p| p.msg));
            rules::recount(c, &me);
        }
        for (ts, kind) in fresh {
            self.facts.publish(id, kind, ts);
        }
    }

    /// Track the threads he started or replied in, and those that mention him.
    fn track_threads(&mut self, id: &str, p: &Parsed, me: &Me) {
        let m = &p.msg;
        let Some(root) = m.thread_ts else { return };
        let mine = m.user == me.user_id;
        let is_parent = root == m.ts;
        let newest_hint = p.latest_reply.unwrap_or(m.ts).max(m.ts);
        if mine || (is_parent && p.reply_users.contains(&me.user_id)) {
            self.model.track_thread(id, root, true, false, newest_hint);
        }
        if !mine && rules::mentions_me(&m.text, me) {
            let marker = if is_parent { newest_hint } else { m.ts.prev() };
            self.model.track_thread(id, root, false, true, marker);
        }
        // `latest_reply` is the newest reply actually read. A parent's own
        // `latest_reply` is only a hint and must not move it, or the reply it
        // points at would never be asked for.
        if !is_parent {
            if let Some(t) = self.model.thread_mut(id, root) {
                t.latest_reply = t.latest_reply.max(m.ts);
            }
        }
    }

    /// What a new message from someone else is, for the facts.
    fn fact_kind(&self, id: &str, m: &Message, me: &Me) -> FactKind {
        let in_dm = self
            .model
            .conversations
            .get(id)
            .is_some_and(|c| c.kind.is_dm());
        let in_tracked_thread = m.thread_ts.is_some_and(|t| {
            m.ts != t
                && self
                    .model
                    .threads
                    .iter()
                    .any(|x| x.conversation == id && x.thread_ts == t)
        });
        if in_dm {
            FactKind::Dm
        } else if in_tracked_thread {
            FactKind::ThreadReply
        } else if rules::mentions_me(&m.text, me) && !m.is_hidden_thread_reply() {
            FactKind::Mention
        } else {
            FactKind::ChannelMessage
        }
    }

    // ── messages for display ───────────────────────────────────────────────

    async fn messages(
        &mut self,
        conv: &str,
        thread: Option<Ts>,
        before: Option<Ts>,
        limit: usize,
    ) -> Vec<Message> {
        let limit = limit.min(MESSAGES_MAX);
        if limit == 0 || self.phase != Phase::Active {
            return Vec::new();
        }
        let held = |model: &Model| -> Vec<Message> {
            let Some(c) = model.conversations.get(conv) else {
                return Vec::new();
            };
            let mut v: Vec<Message> = c
                .recent
                .iter()
                .filter(|m| match thread {
                    Some(t) => m.thread_ts == Some(t) || m.ts == t,
                    None => !m.is_hidden_thread_reply(),
                })
                .filter(|m| before.is_none_or(|b| m.ts < b))
                .cloned()
                .collect();
            let skip = v.len().saturating_sub(limit);
            v.drain(..skip);
            v
        };
        let have = held(&self.model);
        if have.len() >= limit || !self.model.conversations.contains_key(conv) {
            return have;
        }
        let mut params = vec![("channel", conv.to_owned()), ("limit", limit.to_string())];
        if let Some(b) = before {
            params.push(("latest", b.to_string()));
        }
        let result = match thread {
            Some(t) => {
                params.push(("ts", t.to_string()));
                self.api(SlackMethod::ConversationsReplies, &params).await
            }
            None => self.api(SlackMethod::ConversationsHistory, &params).await,
        };
        if let Ok(v) = result {
            self.ingest(conv, parse_messages(&v), false);
        }
        held(&self.model)
    }

    // ── users and emoji ────────────────────────────────────────────────────

    /// Names for the people that rows and DM titles need, at most 30 a minute.
    async fn resolve_users(&mut self) {
        for id in self.unnamed_users() {
            let now = self.clock.now_ms();
            while self.user_calls.front().is_some_and(|t| now >= t + 60_000) {
                self.user_calls.pop_front();
            }
            if self.user_calls.len() >= USERS_INFO_PER_MINUTE || self.client.is_none() {
                break;
            }
            self.user_calls.push_back(now);
            match self
                .api(SlackMethod::UsersInfo, &[("user", id.clone())])
                .await
            {
                Ok(v) => self.model.cache_user(&id, &display_name(&v["user"])),
                Err(SlackError::UserNotFound) => self.model.cache_user(&id, "someone"),
                Err(e) => {
                    if self.classify(&e).is_abort() {
                        break;
                    }
                }
            }
        }
    }

    /// The people unread rows, DM titles and tracked threads show, whose names
    /// are not cached yet.
    fn unnamed_users(&self) -> Vec<String> {
        let Some(me) = &self.model.me else {
            return Vec::new();
        };
        let mut wanted: Vec<String> = Vec::new();
        for c in self.model.conversations.values().filter(|c| c.unread > 0) {
            wanted.extend(c.peer.clone());
            wanted.extend(rules::unread_messages(c, me).map(|m| m.user.clone()));
        }
        for t in &self.model.threads {
            if let Some(c) = self.model.conversations.get(&t.conversation) {
                wanted.extend(
                    c.recent
                        .iter()
                        .filter(|m| m.thread_ts == Some(t.thread_ts) && m.ts > t.marker)
                        .map(|m| m.user.clone()),
                );
            }
        }
        let mut seen = HashSet::new();
        wanted.retain(|u| !u.is_empty() && !self.model.has_user(u) && seen.insert(u.clone()));
        wanted
    }

    async fn load_emoji(&mut self) {
        match self.api(SlackMethod::EmojiList, &[]).await {
            Ok(v) => {
                if let Some(map) = v["emoji"].as_object() {
                    self.model.emoji = map.keys().cloned().collect();
                }
            }
            Err(e) => {
                self.classify(&e);
            }
        }
    }

    // ── calls, errors, state ───────────────────────────────────────────────

    async fn api(
        &mut self,
        m: SlackMethod,
        params: &[(&str, String)],
    ) -> Result<Value, SlackError> {
        let Some(client) = self.client.clone() else {
            return Err(SlackError::Auth(AuthFailure::NotAuthed));
        };
        let r = client.call::<Value>(m, params).await;
        self.note_outcome(&r);
        r
    }

    /// A success is a sign of life; a sign-in Slack refuses ends the session.
    fn note_outcome<T>(&mut self, r: &Result<T, SlackError>) {
        match r {
            Ok(_) => {
                self.last_user_ok = self.clock.now_ms();
                // Slack answers again: the heartbeat is back on its interval.
                self.heartbeat_failures = 0;
                self.next_heartbeat = 0;
                self.progress.fetch_add(1, Ordering::Relaxed);
            }
            Err(SlackError::Auth(_)) => {
                self.drop_content(Phase::SignedOut(SignedOutReason::SignInEnded))
            }
            Err(_) => {}
        }
    }

    fn blocked(&self, m: SlackMethod) -> bool {
        self.client
            .as_ref()
            .is_some_and(|c| c.limiter().blocked_until(m).is_some())
    }

    /// Decide what a failed call means. A sign-in Slack refuses was already
    /// handled in `api`.
    fn classify(&mut self, e: &SlackError) -> Flow {
        match e {
            SlackError::Auth(_) => Flow::Abort,
            SlackError::Network(_) | SlackError::Timeout | SlackError::Http(_) => {
                self.failing = true;
                Flow::Abort
            }
            _ => Flow::Continue,
        }
    }

    /// [`classify`](Self::classify) for a call about one conversation: one that
    /// is gone is forgotten.
    fn classify_for(&mut self, id: &str, e: &SlackError) -> Flow {
        if matches!(e, SlackError::ChannelNotFound | SlackError::NotInChannel) {
            self.model.conversations.remove(id);
        }
        self.classify(e)
    }

    fn now_ts(&self) -> Ts {
        Ts::from_secs(self.clock.to_utc(self.clock.now_ms()).timestamp().max(0) as u64)
    }

    fn state(&self) -> (FredSourceState, Option<DateTime<Utc>>) {
        match self.phase {
            Phase::Starting => (FredSourceState::CatchingUp, None),
            Phase::NotSetUp => (FredSourceState::NotSetUp, None),
            Phase::SignedOut(_) => (FredSourceState::SignedOut, None),
            Phase::Active => {
                let retry_at = self.client.as_ref().and_then(|c| {
                    [
                        SlackMethod::ConversationsHistory,
                        SlackMethod::ConversationsInfo,
                        SlackMethod::ConversationsReplies,
                        SlackMethod::UsersConversations,
                    ]
                    .into_iter()
                    .filter_map(|m| c.limiter().blocked_until(m))
                    .min()
                });
                if self.failing {
                    (FredSourceState::Stale, None)
                } else if retry_at.is_some() {
                    (FredSourceState::RateLimited, retry_at)
                } else if self
                    .catch
                    .as_ref()
                    .is_some_and(|c| !c.listed || c.priority_left > 0)
                {
                    (FredSourceState::CatchingUp, None)
                } else {
                    (
                        match self.mode {
                            SlackMode::Polling => FredSourceState::Checked,
                            SlackMode::PollingLiveOff => FredSourceState::LiveOff,
                            SlackMode::Reconcile if self.live_pending => FredSourceState::LiveOff,
                            SlackMode::Reconcile => FredSourceState::Live,
                        },
                        None,
                    )
                }
            }
        }
    }

    fn build_view(&self) -> SlackView {
        let (state, retry_at) = self.state();
        let status = FredSourceStatus {
            source: FredSourceKind::Slack,
            state,
            checked_at: self.last_good,
            retry_at,
            failing_accounts: Vec::new(),
            has_data: self.last_good.is_some() && !self.model.conversations.is_empty(),
            reason: None,
        };
        let conversations = self
            .model
            .conversations
            .values()
            .map(|c| ConversationSummary {
                id: c.id.clone(),
                kind: c.kind,
                name: match (c.kind, &c.peer) {
                    (ConvKind::Im, Some(p)) => self
                        .model
                        .user_name(p)
                        .map(str::to_owned)
                        .unwrap_or_else(|| c.name.clone()),
                    _ => c.name.clone(),
                },
                is_ext_shared: c.is_ext_shared,
                unread: c.unread,
                mentions: c.mentions,
                latest: c.latest_seen,
            })
            .collect();
        SlackView {
            input: SlackInput {
                status,
                rows: rules::needs_you_rows(&self.model),
            },
            reason: match self.phase {
                Phase::SignedOut(r) => Some(r),
                _ => None,
            },
            mark_read_available: self.mark_read_available,
            live_reason: match self.mode {
                SlackMode::PollingLiveOff => self.live_reason,
                _ => None,
            },
            team: self.model.team.clone(),
            me: self.model.me.as_ref().map(|m| {
                (
                    m.user_id.clone(),
                    self.model.user_name(&m.user_id).map(str::to_owned),
                )
            }),
            me_user_id: self.model.me.as_ref().map(|m| m.user_id.clone()),
            conversations,
        }
    }

    /// Send the view to its watchers, only when it differs from the last one
    /// sent: an idle step wakes nobody. The broadcaster's 30 s keep-alive
    /// (`FRED_REBROADCAST` in `nostromd`) re-sends `fred_state` from the current
    /// view on its own tick, whatever the engine does, so it does not need a
    /// publish to fire.
    fn publish(&self) {
        let new = self.build_view();
        let sent = self.view_tx.send_if_modified(|v| {
            if *v != new {
                *v = new;
                true
            } else {
                false
            }
        });
        if sent {
            self.published.fetch_add(1, Ordering::Relaxed);
        }
    }

    // ── local state ────────────────────────────────────────────────────────

    fn set_local_mark(&mut self, id: &str, ts: Ts) {
        let mark = self.local_cursors.get(id).map_or(ts, |m| (*m).max(ts));
        self.local_cursors.insert(id.to_owned(), mark);
        if let Some(c) = self.model.conversations.get_mut(id) {
            c.local_mark = Some(c.local_mark.map_or(mark, |m| m.max(mark)));
        }
    }

    fn after_local_change(&mut self) {
        rules::recompute(&mut self.model);
        self.persist();
        self.publish();
    }

    /// Write the local file when it changed. Ids and timestamps only.
    fn persist(&mut self) {
        let Some(path) = self.state_path.clone() else {
            return;
        };
        let mut state = LocalState::of(&self.model);
        // Marks of conversations the model does not hold right now stay.
        for (id, ts) in &self.local_cursors {
            state.cursors.entry(id.clone()).or_insert(*ts);
        }
        if self.last_saved.as_ref() == Some(&state) {
            return;
        }
        match state.save(&path) {
            Ok(()) => self.last_saved = Some(state),
            Err(_) => debug!("slack: could not write the local state file"),
        }
    }
}

async fn run_loop(
    shared: Arc<Mutex<(SlackSource, mpsc::Receiver<SlackCommand>)>>,
    heartbeat: Heartbeat,
) {
    let mut guard = shared.lock().await;
    let (engine, rx) = &mut *guard;
    let mut wake = engine.wake.clone();
    loop {
        // The owner is gone (its command sender dropped): stop before any call.
        if rx.is_closed() {
            return;
        }
        engine.step().await;
        let wait = engine.loop_wait();
        heartbeat.beat(wait);
        tokio::select! {
            biased;
            cmd = rx.recv() => match cmd {
                Some(cmd) => engine.handle(cmd).await,
                None => return,
            },
            _ = async {
                match &mut wake {
                    Some(w) => {
                        // A dropped sender errors at once: stop watching it
                        // rather than spin.
                        if w.changed().await.is_err() {
                            wake = None;
                        }
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

/// Up to `n` of the sorted `ids`, starting after `cursor` and wrapping; the
/// cursor moves to the last one taken.
fn round_robin(ids: &[String], cursor: &mut Option<String>, n: usize) -> Vec<String> {
    let n = n.min(ids.len());
    if n == 0 {
        return Vec::new();
    }
    let start = cursor
        .as_ref()
        .map_or(0, |last| ids.partition_point(|id| id <= last))
        % ids.len();
    let picked: Vec<String> = (0..n)
        .map(|i| ids[(start + i) % ids.len()].clone())
        .collect();
    *cursor = picked.last().cloned();
    picked
}

// ── parsing helpers ────────────────────────────────────────────────────────

/// A decoded message with the thread hints Slack puts on a parent.
struct Parsed {
    msg: Message,
    reply_users: Vec<String>,
    latest_reply: Option<Ts>,
}

impl Parsed {
    fn plain(msg: Message) -> Self {
        Parsed {
            msg,
            reply_users: Vec::new(),
            latest_reply: None,
        }
    }
}

fn parse_messages(v: &Value) -> Vec<Parsed> {
    v["messages"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|m| {
                    Some(Parsed {
                        msg: Message::from_json(m)?,
                        reply_users: m["reply_users"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|u| u.as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        latest_reply: m["latest_reply"].as_str().and_then(Ts::parse),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The name to show for a `users.info` user: display name, real name, handle.
fn display_name(u: &Value) -> String {
    [
        u["profile"]["display_name"].as_str(),
        u["real_name"].as_str(),
        u["name"].as_str(),
    ]
    .into_iter()
    .flatten()
    .find(|s| !s.is_empty())
    .unwrap_or("someone")
    .to_owned()
}

fn str_of(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

/// What `users.conversations` says about a conversation: kind, whether it is
/// shared with another workspace, and its name (or, for a 1:1 DM, its peer).
fn apply_listing(c: &mut Conversation, v: &Value) {
    c.kind = kind_of(v);
    c.is_ext_shared = v["is_ext_shared"].as_bool().unwrap_or(c.is_ext_shared);
    if c.kind == ConvKind::Im {
        c.peer = v["user"].as_str().map(str::to_owned);
    } else if let Some(n) = v["name"].as_str() {
        c.name = n.to_owned();
    }
}

fn kind_of(v: &Value) -> ConvKind {
    if v["is_im"].as_bool() == Some(true) {
        ConvKind::Im
    } else if v["is_mpim"].as_bool() == Some(true) {
        ConvKind::Mpim
    } else if v["is_private"].as_bool() == Some(true) || v["is_group"].as_bool() == Some(true) {
        ConvKind::Private
    } else {
        ConvKind::Public
    }
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

fn empty_view() -> SlackView {
    SlackView {
        input: SlackInput {
            status: FredSourceStatus {
                source: FredSourceKind::Slack,
                state: FredSourceState::CatchingUp,
                checked_at: None,
                retry_at: None,
                failing_accounts: Vec::new(),
                has_data: false,
                reason: None,
            },
            rows: Vec::new(),
        },
        reason: None,
        mark_read_available: false,
        live_reason: None,
        team: None,
        me: None,
        me_user_id: None,
        conversations: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::SlackOptions;
    use super::super::credentials::MemoryStore;
    use super::*;

    /// A source that never calls Slack: its factory is never reached.
    fn source_without_a_client() -> SlackSource {
        let factory: ClientFactory = Arc::new(|creds| {
            SlackClient::new(
                SlackOptions::for_tests("http://127.0.0.1:9").expect("loopback"),
                creds,
            )
        });
        let mut cfg = SlackConfig::new(Clock::manual());
        cfg.power = PowerSource::fixed(false).0;
        let (mut src, _rx) = SlackSource::new(Arc::new(MemoryStore::new()), factory, cfg);
        // Not reachable through the public API (`load_credentials` sets both
        // together and every path out of `Active` clears the client), but a
        // source in this shape must wait, not spin.
        src.phase = Phase::Active;
        src.client = None;
        src
    }

    /// `Active` without a client has nothing to run, and nothing it could run
    /// would ever move a deadline, so it must report a real wait, never "now":
    /// the loop would otherwise run at its floor for good.
    #[tokio::test]
    async fn an_active_source_without_a_client_waits_instead_of_reporting_due_now() {
        let mut src = source_without_a_client();
        assert!(
            src.next_due() > Duration::ZERO,
            "next_due() is zero for an Active source without a client"
        );
        assert!(src.loop_wait() >= MIN_LOOP_WAIT);

        // A step with no time passing changes none of that.
        src.step().await;
        assert!(
            src.next_due() > Duration::ZERO,
            "next_due() is zero after a step of an Active source without a client"
        );
        assert!(src.loop_wait() >= MIN_LOOP_WAIT);
    }
}
