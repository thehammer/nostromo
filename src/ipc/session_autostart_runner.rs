//! The daemon's auto-start scheduler (`docs/session-autostart.md`): the thin
//! loop that turns "this focus should have a session" into starts, one every
//! `stagger_secs`, held back while the machine is short of memory. All policy
//! is in [`super::session_autostart`]; this only queues, paces and records.
//!
//! Lock order: the session manager, then the book. Nothing here holds the
//! book while taking the manager, and the hooks the manager calls under its
//! own lock only send on a channel.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::memory_pressure::{self, MemorySignal};
use super::protocol::{
    AutostartOutcome, AutostartTrigger, AutostartWaitReason, AutostartWaiting, FocusMeta, ServerMsg,
};
use super::session_autostart::{
    decide, AutostartConfig, Book, Decision, Validator, World, SETTLE_SECS,
};
use super::session_manager::{LifecycleHook, SessionLifecycle, SessionManager, StartOrigin};
use crate::mother::notices::{Clock, NotRunningHook};

/// How often memory pressure is read again while starts are deferred.
pub const MEMORY_RECHECK: Duration = Duration::from_secs(15);
/// How long memory must stay normal before deferred starts resume.
pub const MEMORY_CALM: Duration = Duration::from_secs(30);
/// A start the MCP bridge refused is tried again after this.
pub const NOT_READY_RETRY: Duration = Duration::from_secs(3);
/// The state frame is published at most this often.
pub const PUBLISH_EVERY: Duration = Duration::from_secs(1);
/// How often the sweep looks for a focus that has no session and nothing queued.
pub const SWEEP_EVERY: Duration = Duration::from_secs(30);
/// A focus tried more recently than this is left alone by the sweep.
pub const SWEEP_QUIET: Duration = Duration::from_secs(60);
/// Triggers waiting for the runner; a full channel drops the newest.
const TRIGGER_CAPACITY: usize = 256;

/// What the book's focuses want of the runner.
#[derive(Debug)]
enum Cmd {
    /// Queue every eligible focus (the daemon is ready to start sessions).
    Boot,
    /// A held notice found `tag` without a session.
    Notice(String),
    /// Focuses that just entered the book.
    Added(Vec<String>),
}

/// Reads the machine's memory pressure.
pub type MemoryReader = Arc<dyn Fn() -> MemorySignal + Send + Sync>;

struct Inner {
    book: Mutex<Book>,
    book_path: PathBuf,
    validator: Validator,
    cfg: AutostartConfig,
    cmd_tx: mpsc::Sender<Cmd>,
    life_tx: mpsc::UnboundedSender<SessionLifecycle>,
    /// Bumped (at most once a second) when what the app shows changed.
    published: watch::Sender<u64>,
    waiting: Mutex<Option<AutostartWaiting>>,
    /// Why each queued focus has not started yet.
    queued: Mutex<HashMap<String, AutostartWaitReason>>,
    /// The tags of the operator's latest complete list, once the verified app
    /// has sent one this run.
    registry: Mutex<Option<HashSet<String>>>,
    /// Marks "something changed" for the runner's debounce.
    dirty: watch::Sender<u64>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the rest of the daemon holds: the book, and the way to tell the
/// runner things. Cheap to clone out of the manager.
pub struct AutostartHandle {
    inner: Arc<Inner>,
}

/// What [`AutostartHandle::new`] hands the runner.
pub struct RunnerInput {
    cmd_rx: mpsc::Receiver<Cmd>,
    life_rx: mpsc::UnboundedReceiver<SessionLifecycle>,
    dirty_rx: watch::Receiver<u64>,
}

impl AutostartHandle {
    /// Load the book at `book_path` (entries that fail `validator` are
    /// skipped).
    pub fn new(
        book_path: PathBuf,
        validator: Validator,
        cfg: AutostartConfig,
    ) -> (Arc<Self>, RunnerInput) {
        let book = Book::load(&book_path, &validator);
        let (cmd_tx, cmd_rx) = mpsc::channel(TRIGGER_CAPACITY);
        let (life_tx, life_rx) = mpsc::unbounded_channel();
        let (dirty, dirty_rx) = watch::channel(0);
        let inner = Arc::new(Inner {
            book: Mutex::new(book),
            book_path,
            validator,
            cfg,
            cmd_tx,
            life_tx,
            published: watch::channel(0).0,
            waiting: Mutex::new(None),
            queued: Mutex::new(HashMap::new()),
            registry: Mutex::new(None),
            dirty,
        });
        (
            Arc::new(Self { inner }),
            RunnerInput {
                cmd_rx,
                life_rx,
                dirty_rx,
            },
        )
    }

    /// The daemon can start sessions now: queue every eligible focus.
    pub fn boot(&self) {
        let _ = self.inner.cmd_tx.try_send(Cmd::Boot);
    }

    /// A held notice found `tag` without a session. Dropped when the channel is
    /// full: the next held notice sends it again.
    pub fn notice(&self, tag: &str) {
        if self
            .inner
            .cmd_tx
            .try_send(Cmd::Notice(tag.to_owned()))
            .is_err()
        {
            tracing::debug!(target: "session_autostart", "trigger dropped: channel full");
        }
    }

    /// The hook for `SessionManager::set_lifecycle_hook`.
    pub fn lifecycle_hook(&self) -> LifecycleHook {
        let tx = self.inner.life_tx.clone();
        Arc::new(move |event: &SessionLifecycle| {
            let _ = tx.send(event.clone());
        })
    }

    /// The hook for `NoticeEngine::set_not_running_hook`.
    pub fn not_running_hook(self: &Arc<Self>) -> NotRunningHook {
        let handle = Arc::clone(self);
        Arc::new(move |tag: &str| handle.notice(tag))
    }

    /// A focus registry push. `from_app_v2`: the verified operator app's
    /// schema-2 list, the only thing the book is written from. The tags in
    /// `departed` (gone for two pushes running) leave the book whoever pushed.
    pub fn on_registry_push(&self, from_app_v2: bool, focuses: &[FocusMeta], departed: &[String]) {
        let mut added = Vec::new();
        let changed = {
            let mut book = lock(&self.inner.book);
            let mut changed = book.remove(departed);
            if from_app_v2 {
                let before = book.clone();
                added = book.upsert(focuses, &self.inner.validator);
                changed |= *book != before;
                if !focuses.is_empty() {
                    *lock(&self.inner.registry) =
                        Some(focuses.iter().map(|f| f.tag.clone()).collect());
                }
            }
            if changed {
                self.save(&book);
            }
            changed
        };
        if !added.is_empty() {
            let _ = self.inner.cmd_tx.try_send(Cmd::Added(added));
        }
        if changed {
            self.inner.dirty.send_modify(|v| *v = v.wrapping_add(1));
        }
    }

    /// The frame the operator app is shown.
    pub fn state_msg(&self) -> ServerMsg {
        ServerMsg::SessionAutostartState {
            max: self.inner.cfg.max,
            stagger_secs: self.inner.cfg.stagger_secs,
            waiting: lock(&self.inner.waiting).clone(),
            entries: {
                let queued = lock(&self.inner.queued);
                let mut entries = lock(&self.inner.book).entry_states();
                for e in &mut entries {
                    e.waiting = queued.get(&e.tag).copied();
                }
                entries
            },
        }
    }

    /// Bumped (at most once a second) when [`Self::state_msg`] changed.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.published.subscribe()
    }

    /// A copy of the book.
    pub fn book(&self) -> Book {
        lock(&self.inner.book).clone()
    }

    fn save(&self, book: &Book) {
        if let Err(e) = book.save(&self.inner.book_path) {
            tracing::warn!(target: "session_autostart", kind = ?e.kind(), "autostart book not saved");
        }
    }
}

// ── the runner ───────────────────────────────────────────────────────────────

struct Queued {
    tag: String,
    trigger: AutostartTrigger,
    /// Not before (a refused start is tried again after a pause).
    not_before: Instant,
}

/// An auto-started session still being watched.
struct Watched {
    since: DateTime<Utc>,
    settled: bool,
}

/// How an attempt went, before it is recorded.
enum Attempt {
    Decided(Decision),
    NotReady,
    Started,
    SpawnFailed,
}

/// Run the scheduler until the handle (and the manager's hooks) are gone.
pub fn spawn_runner(
    handle: &Arc<AutostartHandle>,
    input: RunnerInput,
    sessions: &Arc<Mutex<SessionManager>>,
    clock: Arc<dyn Clock>,
    memory: MemoryReader,
) -> tokio::task::JoinHandle<()> {
    spawn_runner_with_sweep(handle, input, sessions, clock, memory, Some(SWEEP_EVERY))
}

/// [`spawn_runner`] with the sweep's period chosen (`None`: no sweep).
pub(crate) fn spawn_runner_with_sweep(
    handle: &Arc<AutostartHandle>,
    input: RunnerInput,
    sessions: &Arc<Mutex<SessionManager>>,
    clock: Arc<dyn Clock>,
    memory: MemoryReader,
    sweep_every: Option<Duration>,
) -> tokio::task::JoinHandle<()> {
    let runner = Runner {
        inner: Arc::clone(&handle.inner),
        sessions: Arc::downgrade(sessions),
        clock,
        memory,
        queue: VecDeque::new(),
        next_start: Instant::now(),
        low_memory: false,
        limit_until: None,
        normal_since: None,
        memory_check_at: Instant::now(),
        watched: HashMap::new(),
        user_stopped: HashSet::new(),
        publish_at: None,
        last_publish: None,
        settle_at: None,
        booted: false,
        sweep_every,
        sweep_at: Instant::now(),
    };
    tokio::spawn(runner.run(input))
}

/// The memory reader the daemon uses.
pub fn system_memory() -> MemoryReader {
    Arc::new(memory_pressure::read)
}

struct Runner {
    inner: Arc<Inner>,
    sessions: std::sync::Weak<Mutex<SessionManager>>,
    clock: Arc<dyn Clock>,
    memory: MemoryReader,
    queue: VecDeque<Queued>,
    next_start: Instant,
    low_memory: bool,
    /// Set while the concurrent-session limit is reached: nothing starts until
    /// a session ends or this time passes (then the limit is looked at again).
    limit_until: Option<Instant>,
    normal_since: Option<Instant>,
    memory_check_at: Instant,
    watched: HashMap<String, Watched>,
    /// Tags the operator stopped this daemon run.
    user_stopped: HashSet<String>,
    publish_at: Option<Instant>,
    last_publish: Option<Instant>,
    settle_at: Option<Instant>,
    /// The daemon has said it can start sessions: only then does the sweep run.
    booted: bool,
    sweep_every: Option<Duration>,
    sweep_at: Instant,
}

impl Runner {
    async fn run(mut self, mut input: RunnerInput) {
        loop {
            self.work(Instant::now());
            let wake = self.next_wake();
            tokio::select! {
                cmd = input.cmd_rx.recv() => match cmd {
                    Some(cmd) => self.on_cmd(cmd),
                    None => break,
                },
                event = input.life_rx.recv() => match event {
                    Some(event) => self.on_lifecycle(event),
                    None => break,
                },
                changed = input.dirty_rx.changed() => {
                    if changed.is_err() { break; }
                    self.mark_dirty();
                },
                () = async {
                    match wake {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
    }

    fn now(&self) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(self.clock.now_ms()).unwrap_or_default()
    }

    fn on_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Boot => {
                if !self.booted {
                    self.booted = true;
                    self.sweep_at = Instant::now() + self.sweep_every.unwrap_or_default();
                }
                let tags: Vec<String> = lock(&self.inner.book)
                    .eligible()
                    .map(|e| e.tag.clone())
                    .collect();
                for tag in tags {
                    self.enqueue(tag, AutostartTrigger::Boot);
                }
            }
            Cmd::Added(tags) => {
                for tag in tags {
                    self.enqueue(tag, AutostartTrigger::Boot);
                }
            }
            Cmd::Notice(tag) => self.enqueue(tag, AutostartTrigger::Notice),
        }
        self.mark_dirty();
    }

    fn enqueue(&mut self, tag: String, trigger: AutostartTrigger) {
        if self.queue.iter().all(|q| q.tag != tag) {
            self.queue.push_back(Queued {
                tag,
                trigger,
                not_before: Instant::now(),
            });
        }
    }

    fn on_lifecycle(&mut self, event: SessionLifecycle) {
        let now = self.now();
        let mut changed = false;
        match event {
            SessionLifecycle::Started {
                tag,
                origin: StartOrigin::Client,
            } => {
                // The operator opened it: whatever held the daemon back is over.
                self.user_stopped.remove(&tag);
                self.watched.remove(&tag);
                lock(&self.inner.book).record_manual_start(&tag);
                changed = true;
            }
            SessionLifecycle::Started { .. } => {}
            SessionLifecycle::UserStopped { tag } => {
                self.limit_until = None;
                self.watched.remove(&tag);
                self.user_stopped.insert(tag);
            }
            SessionLifecycle::Exited { tag } | SessionLifecycle::GuardTripped { tag } => {
                // A slot may have freed.
                self.limit_until = None;
                if let Some(w) = self.watched.remove(&tag) {
                    let mut book = lock(&self.inner.book);
                    if (now - w.since).num_seconds() < SETTLE_SECS {
                        book.record_failure(&tag, None, now);
                    } else {
                        book.record_settled(&tag);
                    }
                    changed = true;
                }
            }
        }
        if changed {
            self.save();
            self.mark_dirty();
        }
    }

    fn mark_dirty(&mut self) {
        if self.publish_at.is_none() {
            let due = self
                .last_publish
                .map_or_else(Instant::now, |t| t + PUBLISH_EVERY);
            self.publish_at = Some(due.max(Instant::now()));
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        let mut at: Vec<Instant> = Vec::new();
        at.extend(self.publish_at);
        at.extend(self.settle_at);
        if self.booted && self.sweep_every.is_some() {
            at.push(self.sweep_at);
        }
        if let Some(due) = self.queue.iter().map(|q| q.not_before).min() {
            // When something could next start: it is due, the stagger has
            // passed, and neither the limit nor the memory hold stands.
            let mut next = due.max(self.next_start);
            if self.low_memory {
                next = next.max(self.memory_check_at);
            }
            at.push(self.limit_until.map_or(next, |l| next.max(l)));
        }
        at.into_iter().min()
    }

    /// Everything that is due at `now`: settle checks, one start, the publish.
    fn work(&mut self, now: Instant) {
        self.settle();
        if let Some(every) = self
            .sweep_every
            .filter(|_| self.booted && now >= self.sweep_at)
        {
            self.sweep_at = now + every;
            self.sweep();
        }
        let limited = self.limit_until.is_some_and(|until| now < until);
        if !limited && self.queue.iter().any(|q| q.not_before <= now) && now >= self.next_start {
            if self.memory_allows(now) {
                self.start_next(now);
            } else {
                self.set_waiting();
            }
        }
        self.set_waiting();
        if self.publish_at.is_some_and(|at| at <= now) {
            self.publish_at = None;
            self.last_publish = Some(now);
            self.inner.published.send_modify(|v| *v = v.wrapping_add(1));
        }
    }

    /// An auto-started session still alive after [`SETTLE_SECS`] did not fail.
    fn settle(&mut self) {
        let now = self.now();
        let mut book_changed = false;
        for (tag, w) in &mut self.watched {
            if !w.settled && (now - w.since).num_seconds() >= SETTLE_SECS {
                w.settled = true;
                lock(&self.inner.book).record_settled(tag);
                book_changed = true;
            }
        }
        if book_changed {
            self.save();
        }
        let pending = self.watched.values().any(|w| !w.settled);
        self.settle_at = pending.then(|| Instant::now() + MEMORY_RECHECK);
    }

    fn memory_allows(&mut self, now: Instant) -> bool {
        if self.low_memory && now < self.memory_check_at {
            return false;
        }
        if (self.memory)().is_elevated() {
            self.low_memory = true;
            self.normal_since = None;
            self.memory_check_at = now + MEMORY_RECHECK;
            return false;
        }
        if self.low_memory {
            let since = *self.normal_since.get_or_insert(now);
            if now.duration_since(since) < MEMORY_CALM {
                self.memory_check_at = now + MEMORY_RECHECK;
                return false;
            }
            self.low_memory = false;
            self.normal_since = None;
        }
        true
    }

    /// A registered, eligible focus with no session, nothing queued and no
    /// recent attempt is queued again, so a missed trigger never strands it.
    /// The queue's pacing still holds: one start per stagger.
    fn sweep(&mut self) {
        let Some(sessions) = self.sessions.upgrade() else {
            return;
        };
        let wall = self.now();
        let stranded: Vec<String> = {
            let mgr = lock(&sessions);
            let registry = lock(&self.inner.registry).clone();
            let book = lock(&self.inner.book);
            book.eligible()
                .filter(|e| {
                    let state = book.state.get(&e.tag);
                    self.queue.iter().all(|q| q.tag != e.tag)
                        && !self.user_stopped.contains(&e.tag)
                        && registry.as_ref().is_none_or(|r| r.contains(&e.tag))
                        && state.is_none_or(|s| s.held.is_none())
                        && state
                            .and_then(|s| s.last_attempt_at)
                            .is_none_or(|at| (wall - at).to_std().is_ok_and(|d| d >= SWEEP_QUIET))
                        && !mgr.has_live_session(&e.tag)
                })
                .map(|e| e.tag.clone())
                .collect()
        };
        if !stranded.is_empty() {
            tracing::info!(
                target: "session_autostart",
                count = stranded.len(),
                "sweep queued focuses with no session"
            );
            for tag in stranded {
                self.enqueue(tag, AutostartTrigger::Sweep);
            }
            self.mark_dirty();
        }
    }

    /// Publish what is queued and why each focus has not started. A focus
    /// queued behind a failed start's floor is told by its own outcome.
    fn set_waiting(&mut self) {
        let now = Instant::now();
        let limited = self.limit_until.is_some_and(|until| now < until);
        let global = if self.low_memory {
            AutostartWaitReason::LowMemory
        } else if limited {
            AutostartWaitReason::Limit
        } else if self.queue.iter().any(|q| q.not_before > now) {
            AutostartWaitReason::NotReady
        } else {
            AutostartWaitReason::Staggering
        };
        let waiting = (!self.queue.is_empty()).then_some(AutostartWaiting {
            count: self.queue.len() as u32,
            reason: global,
        });
        let mut per_focus = HashMap::new();
        {
            let book = lock(&self.inner.book);
            for q in &self.queue {
                let reason = if self.low_memory {
                    Some(AutostartWaitReason::LowMemory)
                } else if limited {
                    Some(AutostartWaitReason::Limit)
                } else if q.not_before > now {
                    book.floor_ends_at(&q.tag)
                        .is_none()
                        .then_some(AutostartWaitReason::NotReady)
                } else {
                    Some(AutostartWaitReason::Staggering)
                };
                if let Some(reason) = reason {
                    per_focus.insert(q.tag.clone(), reason);
                }
            }
        }
        let mut changed = false;
        {
            let mut slot = lock(&self.inner.waiting);
            if *slot != waiting {
                *slot = waiting;
                changed = true;
            }
        }
        {
            let mut slot = lock(&self.inner.queued);
            if *slot != per_focus {
                *slot = per_focus;
                changed = true;
            }
        }
        if changed {
            self.mark_dirty();
        }
    }

    fn start_next(&mut self, now: Instant) {
        let Some(pos) = self.queue.iter().position(|q| q.not_before <= now) else {
            return;
        };
        let Some(queued) = self.queue.remove(pos) else {
            return;
        };
        let wall = self.now();
        match self.attempt(&queued.tag, wall) {
            Attempt::Decided(Decision::DeferredLowMemory) => {
                // Memory tightened since the read: wait, and keep the place.
                self.low_memory = true;
                self.normal_since = None;
                self.memory_check_at = now + MEMORY_RECHECK;
                self.queue.push_front(queued);
            }
            Attempt::Decided(Decision::Limit) => {
                // Every slot is taken: keep the place, start nothing more
                // until a session ends (or the limit is looked at again).
                let first = self.limit_until.is_none();
                self.limit_until = Some(now + MEMORY_RECHECK);
                self.queue.push_front(queued);
                if first {
                    // Once per run of waiting, so the book is not rewritten at
                    // every look: each queued focus shows why it has not started.
                    let waiting: Vec<(String, AutostartTrigger)> = self
                        .queue
                        .iter()
                        .map(|q| (q.tag.clone(), q.trigger))
                        .collect();
                    for (tag, trigger) in waiting {
                        self.record(
                            &tag,
                            trigger,
                            AutostartOutcome::Limit,
                            Recorded::Nothing,
                            wall,
                        );
                    }
                }
            }
            Attempt::Decided(Decision::Floor) => {
                // A failed start's floor: try again when it ends, not never.
                let wait = lock(&self.inner.book)
                    .floor_ends_at(&queued.tag)
                    .and_then(|ends| (ends - wall).to_std().ok())
                    .unwrap_or_default();
                self.record(
                    &queued.tag,
                    queued.trigger,
                    AutostartOutcome::Floor,
                    Recorded::Nothing,
                    wall,
                );
                self.queue.push_back(Queued {
                    not_before: now + wait,
                    ..queued
                });
            }
            Attempt::NotReady => {
                // The daemon is still starting: try again shortly, and count
                // nothing against the focus.
                self.record(
                    &queued.tag,
                    queued.trigger,
                    AutostartOutcome::DeferredNotReady,
                    Recorded::Nothing,
                    wall,
                );
                self.queue.push_back(Queued {
                    not_before: now + NOT_READY_RETRY,
                    ..queued
                });
            }
            Attempt::Decided(d) => {
                self.record(
                    &queued.tag,
                    queued.trigger,
                    d.outcome(),
                    Recorded::Nothing,
                    wall,
                );
            }
            Attempt::Started => {
                self.record(
                    &queued.tag,
                    queued.trigger,
                    AutostartOutcome::Started,
                    Recorded::Started,
                    wall,
                );
                self.next_start = now + self.stagger();
            }
            Attempt::SpawnFailed => {
                self.record(
                    &queued.tag,
                    queued.trigger,
                    AutostartOutcome::Failed,
                    Recorded::Failed,
                    wall,
                );
                self.next_start = now + self.stagger();
            }
        }
        self.save();
        self.mark_dirty();
    }

    fn stagger(&self) -> Duration {
        Duration::from_secs(u64::from(self.inner.cfg.stagger_secs))
    }

    /// Decide and, when the policy says so, start `tag`'s session. Holds the
    /// session manager's lock throughout (the book is taken inside it).
    fn attempt(&mut self, tag: &str, wall: DateTime<Utc>) -> Attempt {
        let Some(sessions) = self.sessions.upgrade() else {
            return Attempt::Decided(Decision::NotEligible);
        };
        let mut mgr = lock(&sessions);
        let alive_autostarted = self
            .watched
            .keys()
            .filter(|t| mgr.has_live_session(t))
            .count() as u32;
        let registry = lock(&self.inner.registry);
        let world = World {
            now: wall,
            alive_autostarted,
            max: self.inner.cfg.max,
            registry_known: registry.is_some(),
            in_registry: registry.as_ref().is_some_and(|r| r.contains(tag)),
            live: mgr.has_live_session(tag),
            user_stopped: self.user_stopped.contains(tag),
            // Memory was read just before this start.
            memory: MemorySignal::Normal,
        };
        drop(registry);
        let (decision, entry) = {
            let book = lock(&self.inner.book);
            (decide(&book, tag, &world), book.entry(tag).cloned())
        };
        let (Decision::Start, Some(entry)) = (decision, entry) else {
            return Attempt::Decided(decision);
        };
        if mgr.awaiting_mcp_bridge() {
            return Attempt::NotReady;
        }
        match mgr.autostart_session(
            entry.tag.clone(),
            entry.agent_name.clone(),
            entry.view_name.clone(),
            PathBuf::from(&entry.cwd),
        ) {
            Ok(_) => Attempt::Started,
            Err(_) => Attempt::SpawnFailed,
        }
    }

    /// Record one attempt in the book and log its one line (the tag, the
    /// trigger and the outcome: nothing else).
    fn record(
        &mut self,
        tag: &str,
        trigger: AutostartTrigger,
        outcome: AutostartOutcome,
        recorded: Recorded,
        wall: DateTime<Utc>,
    ) {
        let mut outcome = outcome;
        {
            let mut book = lock(&self.inner.book);
            if book.entry(tag).is_none() {
                // Not a focus the book knows: nothing to remember or to say.
                tracing::debug!(target: "session_autostart", "notice for a focus not in the book");
                return;
            }
            match recorded {
                Recorded::Started => {
                    book.record_started(tag, trigger, wall);
                    self.watched.insert(
                        tag.to_owned(),
                        Watched {
                            since: wall,
                            settled: false,
                        },
                    );
                }
                Recorded::Failed => {
                    if book.record_failure(tag, Some(trigger), wall) {
                        outcome = AutostartOutcome::CrashLoop;
                    }
                }
                Recorded::Nothing => book.record_outcome(tag, trigger, outcome, wall),
            }
        }
        tracing::info!(
            target: "session_autostart",
            tag,
            trigger = word(&trigger),
            outcome = word(&outcome),
            "session autostart"
        );
    }

    fn save(&self) {
        let book = lock(&self.inner.book);
        if let Err(e) = book.save(&self.inner.book_path) {
            tracing::warn!(target: "session_autostart", kind = ?e.kind(), "autostart book not saved");
        }
    }
}

/// What an attempt leaves in the book.
enum Recorded {
    Started,
    Failed,
    Nothing,
}

/// A closed enum's wire word.
fn word<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "session_autostart_runner_tests.rs"]
mod tests;
