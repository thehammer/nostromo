//! The Stand-up tab's source: watches `~/.claude/standup-reports/`, parses
//! every report it finds (untrusted input, see [`contract`]) and publishes the
//! result as `ServerMsg::StandupState`, answering `StandupDayRequest` with a
//! fresh read of one day.
//!
//! - [`contract`]  pure parser: bytes to a [`wire::StandupDay`]
//! - [`folder`]    which files count and how they are read safely
//! - [`central`]   Central-time formatting, independent of the process zone
//! - [`day_facts`] what the calendar says about a day without a report
//! - [`send`]      Send to agent for one item
//! - [`wire`]      the frames
//!
//! **Nostromo never writes to the folder.** The Teri skill is the only writer.
//!
//! The source is one tokio task. Each state build (folder listing, a stat per
//! file, the reads of changed files, the Jira site lookup) runs on a blocking
//! thread, never on an async worker; the task awaits it, so a paused-time test
//! still controls every timer (tokio does not auto-advance time while a
//! blocking task runs).

pub mod central;
pub mod contract;
pub mod day_facts;
pub mod folder;
pub mod send;
pub mod wire;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc, watch, Semaphore};
use tokio::time::Instant;
use tracing::{debug, warn};

use self::contract::ParseCtx;
use self::day_facts::{derive_today, DayFacts, DerivedDay, StandupDayFacts};
use self::folder::{FolderCheck, ParseCache, ParsedDay, Reader};
pub use self::send::item_plain_text;
use self::wire::{
    ErrorClass, FolderState, StandupDay, StandupOutcome, StandupState, TodayKind, TodayState,
    MAX_DAYS,
};
use crate::data::authored_prs::Clock;
use crate::data::work::credentials::JiraSite;
use crate::data::work::model::WorkError;
use crate::ipc::protocol::ServerMsg;

/// A burst of events is rescanned once, this long after the last.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// ...but never later than this after the first event of the burst.
const MAX_DEBOUNCE: Duration = Duration::from_secs(2);
/// Everything is re-read this often, catching what events missed.
const SAFETY_RESCAN: Duration = Duration::from_secs(5 * 60);
/// The clock-driven parts (today, derived day state) are re-evaluated at least
/// this often, so a Mac that slept through midnight catches up.
const IDLE_WAKE: Duration = Duration::from_secs(60);
/// At most this many `standup_day_request`s read files at once; the rest wait.
const MAX_DAY_REQUESTS: usize = 4;

/// What the source needs.
pub struct StandupDeps {
    /// `$HOME/.claude/standup-reports`.
    pub dir: PathBuf,
    pub broadcast_tx: broadcast::Sender<ServerMsg>,
    /// Changes when the server's retained-frame cache lagged: send again.
    pub republish_rx: Option<watch::Receiver<u64>>,
    pub jira_site: JiraSite,
    pub facts: Arc<dyn StandupDayFacts>,
    pub clock: Arc<dyn Clock>,
    /// Overrides the 250 ms debounce (tests).
    pub debounce: Option<Duration>,
}

/// The running source.
#[derive(Clone)]
pub struct StandupHandle {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    state: RwLock<StandupState>,
    jira_site: Mutex<JiraSite>,
    reader: Reader,
    /// Bounds the blocking threads `standup_day_request`s may hold at once.
    request_slots: Semaphore,
    refresh_tx: mpsc::UnboundedSender<Msg>,
}

enum Msg {
    /// A file-system event.
    Fs,
    /// Rescan now.
    Refresh,
}

impl StandupHandle {
    /// The state last published.
    pub fn state(&self) -> StandupState {
        self.inner.state.read().unwrap().clone()
    }

    /// How many files this source has opened for reading (a test seam).
    pub fn files_read(&self) -> u64 {
        self.inner.reader.count()
    }

    /// Rescan the folder now.
    pub fn refresh(&self) {
        let _ = self.inner.refresh_tx.send(Msg::Refresh);
    }

    /// One day, read fresh from disk. `unknown_item` when the date is not a
    /// date or has no file. A symbolic link is never opened.
    pub async fn day(&self, date: &str) -> Result<StandupDay, WorkError> {
        let unknown =
            || WorkError::new("unknown_item", "There is no stand-up report for that date");
        let date = folder::parse_name(&format!("{date}.json"))
            .map(|(d, _)| d)
            .ok_or_else(unknown)?;
        let _slot = self
            .inner
            .request_slots
            .acquire()
            .await
            .map_err(|_| WorkError::new("internal", "The stand-up reader stopped"))?;
        let inner = Arc::clone(&self.inner);
        let found = tokio::task::spawn_blocking(move || inner.read_day(date))
            .await
            .map_err(|_| WorkError::new("internal", "The stand-up reader stopped"))?;
        found.ok_or_else(unknown)
    }
}

impl Inner {
    fn jira_host(&self) -> Option<String> {
        self.jira_site.lock().unwrap().lookup()
    }

    fn md_path(&self, date: NaiveDate) -> PathBuf {
        folder::file_path(&self.dir, date, "md")
    }

    /// `date`'s day from disk, or `None` when neither file exists.
    fn read_day(&self, date: NaiveDate) -> Option<StandupDay> {
        if folder::check_folder(&self.dir) != FolderCheck::Directory {
            return None;
        }
        let files = folder::list(&self.dir).ok()?.remove(&date)?;
        let ctx = self.ctx(date, files.md);
        match files.json {
            Some(_) => Some(folder::read_day(&self.reader, &self.dir, date, &ctx)),
            None => Some(contract::markdown_only(date, &ctx)),
        }
    }

    fn ctx(&self, date: NaiveDate, has_md: bool) -> ParseCtx {
        ParseCtx {
            jira_host: self.jira_host(),
            has_md,
            md_path: has_md.then(|| self.md_path(date).display().to_string()),
        }
    }
}

/// Start the source. Needs a tokio runtime.
pub fn spawn(deps: StandupDeps) -> StandupHandle {
    let StandupDeps {
        dir,
        broadcast_tx,
        republish_rx,
        jira_site,
        facts,
        clock,
        debounce,
    } = deps;
    let (refresh_tx, msg_rx) = mpsc::unbounded_channel();
    let now = clock.now();
    let inner = Arc::new(Inner {
        dir,
        state: RwLock::new(loading_state(central::central_date(&now))),
        jira_site: Mutex::new(jira_site),
        reader: Reader::default(),
        request_slots: Semaphore::new(MAX_DAY_REQUESTS),
        refresh_tx: refresh_tx.clone(),
    });
    let source = Source {
        inner: Arc::clone(&inner),
        broadcast_tx: broadcast_tx.clone(),
        builder: Some(Builder {
            inner: Arc::clone(&inner),
            facts: Arc::clone(&facts),
            clock: Arc::clone(&clock),
            cache: ParseCache::default(),
            ignored_future: 0,
        }),
        facts,
        clock,
        debounce: debounce.unwrap_or(DEBOUNCE),
        watch: WatchTarget::default(),
    };
    let supervisor = Arc::clone(&inner);
    let task = tokio::spawn(source.run(msg_rx, republish_rx));
    tokio::spawn(async move {
        if let Err(e) = task.await {
            if e.is_panic() {
                warn!("standup: the source panicked");
                let mut state = supervisor.state.read().unwrap().clone();
                state.folder = FolderState::Error;
                state.error_class = Some(ErrorClass::Internal);
                *supervisor.state.write().unwrap() = state.clone();
                let _ = broadcast_tx.send(ServerMsg::StandupState { state });
            }
        }
    });
    StandupHandle { inner }
}

/// The state before the first scan.
pub fn loading_state(today: NaiveDate) -> StandupState {
    StandupState {
        folder: FolderState::Loading,
        error_class: None,
        today: today.to_string(),
        today_state: TodayState {
            kind: TodayKind::None,
            count: None,
            derived: Some(DerivedDay::Unknown),
            meeting_start_line: None,
        },
        days: Vec::new(),
        latest: None,
        last_good: None,
        jira_host: None,
    }
}

static SERVICE: RwLock<Option<StandupHandle>> = RwLock::new(None);

/// Install the process-wide source, replacing any previous one.
pub fn install_standup_service(handle: StandupHandle) {
    *SERVICE.write().unwrap() = Some(handle);
}

/// The installed source, if any.
pub fn standup_service() -> Option<StandupHandle> {
    SERVICE.read().unwrap().clone()
}

/// Clear the installed source. For tests only.
#[doc(hidden)]
pub fn reset_for_test() {
    *SERVICE.write().unwrap() = None;
}

/// Which directory the `notify` watcher follows.
#[derive(Default)]
struct WatchTarget {
    watcher: Option<RecommendedWatcher>,
    current: Option<PathBuf>,
    /// The watcher could not be created: rely on the safety rescan.
    unavailable: bool,
}

impl WatchTarget {
    /// Watch `wanted` (the folder, or its parent while the folder is missing).
    fn sync(&mut self, wanted: Option<&Path>, tx: &mpsc::UnboundedSender<Msg>) {
        if self.unavailable || self.current.as_deref() == wanted {
            return;
        }
        if self.watcher.is_none() {
            let tx = tx.clone();
            let made = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                let Ok(event) = res else { return };
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                let _ = tx.send(Msg::Fs);
            });
            match made {
                Ok(w) => self.watcher = Some(w),
                Err(e) => {
                    warn!(error = %e, "standup: no file watcher; relying on the 5-minute rescan");
                    self.unavailable = true;
                    return;
                }
            }
        }
        let watcher = self.watcher.as_mut().expect("created above");
        if let Some(old) = self.current.take() {
            let _ = watcher.unwatch(&old);
        }
        if let Some(dir) = wanted {
            match watcher.watch(dir, RecursiveMode::NonRecursive) {
                Ok(()) => self.current = Some(dir.to_path_buf()),
                Err(e) => debug!(error = %e, "standup: cannot watch yet; will retry"),
            }
        }
    }
}

struct Source {
    inner: Arc<Inner>,
    broadcast_tx: broadcast::Sender<ServerMsg>,
    facts: Arc<dyn StandupDayFacts>,
    clock: Arc<dyn Clock>,
    debounce: Duration,
    /// `None` only while a build runs on a blocking thread.
    builder: Option<Builder>,
    watch: WatchTarget,
}

/// What one state build needs. It runs on a blocking thread (it lists the
/// folder, stats files, reads changed ones and looks up the Jira site), so it
/// owns its cache and is moved there and back.
struct Builder {
    inner: Arc<Inner>,
    facts: Arc<dyn StandupDayFacts>,
    clock: Arc<dyn Clock>,
    cache: ParseCache,
    /// How many future-dated files the last build ignored (logged on change).
    ignored_future: usize,
}

impl Source {
    async fn run(
        mut self,
        mut msg_rx: mpsc::UnboundedReceiver<Msg>,
        mut republish_rx: Option<watch::Receiver<u64>>,
    ) {
        let mut facts_rx = self.facts.changed();
        let mut pending: Option<(Instant, Instant)> = None;
        let mut next_safety = Instant::now() + SAFETY_RESCAN;
        let mut last: Option<StandupState> = None;
        let tx = self.inner.refresh_tx.clone();

        self.publish(&mut last, true).await;
        loop {
            let now = Instant::now();
            let due = pending.map(|(first, last)| (last + self.debounce).min(first + MAX_DEBOUNCE));
            let wake = [
                due,
                Some(next_safety),
                Some(now + IDLE_WAKE),
                self.clock_wake(now),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(next_safety);

            // A file event only starts (or extends) the debounce: nothing is
            // read until it expires, so a burst of writes is one read.
            let mut rescan = false;
            let mut force = false;
            let mut evaluate = true;
            tokio::select! {
                msg = msg_rx.recv() => match msg {
                    Some(Msg::Fs) => {
                        let now = Instant::now();
                        pending = Some(pending.map_or((now, now), |(first, _)| (first, now)));
                        evaluate = false;
                    }
                    Some(Msg::Refresh) => rescan = true,
                    None => return,
                },
                _ = tokio::time::sleep_until(wake) => {}
                changed = async {
                    match republish_rx.as_mut() {
                        Some(rx) => rx.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if changed.is_err() { republish_rx = None; } else { force = true; }
                }
                changed = async {
                    match facts_rx.as_mut() {
                        Some(rx) => rx.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if changed.is_err() { facts_rx = None; }
                }
            }

            let now = Instant::now();
            if pending.is_some_and(|(first, last)| {
                (last + self.debounce).min(first + MAX_DEBOUNCE) <= now
            }) {
                pending = None;
                rescan = true;
            }
            if now >= next_safety {
                rescan = true;
            }
            if rescan {
                next_safety = now + SAFETY_RESCAN;
                self.rescan_watch(&tx);
            }
            if evaluate || rescan || force {
                self.publish(&mut last, force).await;
            }
        }
    }

    /// When the clock next changes something: the next Central midnight, and
    /// today's meeting start if it is still ahead.
    fn clock_wake(&self, now: Instant) -> Option<Instant> {
        let wall = self.clock.now();
        let today = central::central_date(&wall);
        let midnight = central::central_midnight_utc(today.succ_opt()?);
        let start = match self.facts.for_date(today) {
            DayFacts::Instance { start, .. } if start > wall => Some(start),
            _ => None,
        };
        [Some(midnight), start]
            .into_iter()
            .flatten()
            .min()
            .and_then(|at| (at - wall).to_std().ok())
            .map(|d| now + d)
    }

    /// Point the watcher at the folder, or its parent while the folder is missing.
    fn rescan_watch(&mut self, tx: &mpsc::UnboundedSender<Msg>) {
        let dir = self.inner.dir.clone();
        let wanted = match folder::check_folder(&dir) {
            FolderCheck::Directory => Some(dir),
            _ => dir.parent().map(Path::to_path_buf),
        };
        self.watch.sync(wanted.as_deref(), tx);
    }

    /// Rebuild the state and send it if it changed (or `force`).
    async fn publish(&mut self, last: &mut Option<StandupState>, force: bool) {
        if last.is_none() {
            let tx = self.inner.refresh_tx.clone();
            self.rescan_watch(&tx);
        }
        let Some(state) = self.build().await else {
            return;
        };
        if !force && last.as_ref() == Some(&state) {
            return;
        }
        debug!(
            folder = ?state.folder,
            days = state.days.len(),
            today_kind = ?state.today_state.kind,
            "standup: state published"
        );
        *self.inner.state.write().unwrap() = state.clone();
        let _ = self.broadcast_tx.send(ServerMsg::StandupState {
            state: state.clone(),
        });
        *last = Some(state);
    }

    /// Build the state on a blocking thread.
    async fn build(&mut self) -> Option<StandupState> {
        let mut builder = self.builder.take().expect("the builder is returned below");
        match tokio::task::spawn_blocking(move || {
            let state = builder.build();
            (builder, state)
        })
        .await
        {
            Ok((builder, state)) => {
                self.builder = Some(builder);
                Some(state)
            }
            // The source task panics too, and its supervisor reports it.
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            // The runtime is shutting down.
            Err(_) => None,
        }
    }
}

impl Builder {
    fn build(&mut self) -> StandupState {
        let wall = self.clock.now();
        let today = central::central_date(&wall);
        let mut state = loading_state(today);
        let dir = &self.inner.dir;
        match folder::check_folder(dir) {
            FolderCheck::NotSetUp => {
                state.folder = FolderState::NotSetUp;
                self.cache.retain(|_| false);
            }
            FolderCheck::Unreadable => {
                state.folder = FolderState::Error;
                state.error_class = Some(ErrorClass::Io);
            }
            FolderCheck::Directory => match folder::list(dir) {
                Err(_) => {
                    state.folder = FolderState::Error;
                    state.error_class = Some(ErrorClass::Io);
                }
                Ok(files) => {
                    state.folder = FolderState::Ready;
                    self.fill(&mut state, files, today);
                }
            },
        }
        state.jira_host = self.inner.jira_host();
        state.today_state = self.today_state(&state, today, wall);
        state
    }

    fn fill(
        &mut self,
        state: &mut StandupState,
        files: std::collections::BTreeMap<NaiveDate, folder::DayFiles>,
        today: NaiveDate,
    ) {
        let jira_host = self.inner.jira_host();
        // A file dated after tomorrow (a wrong clock in the generator) takes
        // no slot among the newest days and is never listed.
        let horizon = today.succ_opt().unwrap_or(today);
        let total = files.len();
        let files: Vec<_> = files.into_iter().filter(|(d, _)| *d <= horizon).collect();
        self.note_ignored_future(total - files.len());
        // Only the newest days are read or listed: a folder of thousands of
        // files costs no more than one of a year's.
        let files: Vec<_> = files.into_iter().rev().take(MAX_DAYS).collect();
        let kept: std::collections::HashSet<NaiveDate> = files
            .iter()
            .filter(|(_, f)| f.json.is_some())
            .map(|(d, _)| *d)
            .collect();
        self.cache.retain(|d| kept.contains(d));
        let mut parsed: Vec<ParsedDay> = Vec::new();
        for (date, f) in files.iter() {
            let ctx = ParseCtx {
                jira_host: jira_host.clone(),
                has_md: f.md,
                md_path: f
                    .md
                    .then(|| self.inner.md_path(*date).display().to_string()),
            };
            parsed.push(match &f.json {
                Some(key) => self
                    .cache
                    .day(&self.inner.reader, &self.inner.dir, *date, key, &ctx),
                None => ParsedDay::new(contract::markdown_only(*date, &ctx)),
            });
        }
        state.days = parsed.iter().map(|p| p.summary.clone()).collect();
        let today_name = today.to_string();
        // A report dated after today (tomorrow, at most) is listed but never the latest.
        let newest_ok = parsed
            .iter()
            .find(|p| p.summary.outcome == StandupOutcome::Ok && p.summary.date <= today_name);
        state.last_good = newest_ok.map(|p| p.summary.date.clone());
        let todays = parsed
            .iter()
            .find(|p| p.summary.date == today_name && p.summary.has_json);
        state.latest = todays.or(newest_ok).map(|p| (*p.day).clone());
    }

    /// One closed log fact when the number of ignored future-dated files changes.
    fn note_ignored_future(&mut self, count: usize) {
        if count != self.ignored_future {
            self.ignored_future = count;
            debug!(count, "standup: future-dated files ignored");
        }
    }

    fn today_state(
        &self,
        state: &StandupState,
        today: NaiveDate,
        wall: DateTime<Utc>,
    ) -> TodayState {
        let today_name = today.to_string();
        let todays = state
            .days
            .iter()
            .find(|d| d.date == today_name && d.has_json);
        let kind = |kind| TodayState {
            kind,
            count: None,
            derived: None,
            meeting_start_line: None,
        };
        match todays.map(|d| d.outcome) {
            Some(StandupOutcome::Ok) => TodayState {
                count: todays.and_then(|d| d.item_count),
                ..kind(TodayKind::Ok)
            },
            Some(StandupOutcome::Failed) => kind(TodayKind::Failed),
            Some(StandupOutcome::Skipped) => kind(TodayKind::Skipped),
            Some(_) => kind(TodayKind::Unreadable),
            None => {
                let facts = self.facts.for_date(today);
                let derived = derive_today(&facts, wall);
                let start_line = match (&facts, derived) {
                    (
                        DayFacts::Instance { start, .. },
                        DerivedDay::Upcoming | DerivedDay::Missed,
                    ) => Some(central::time_line(start)),
                    _ => None,
                };
                TodayState {
                    derived: Some(derived),
                    meeting_start_line: start_line,
                    ..kind(TodayKind::None)
                }
            }
        }
    }
}
