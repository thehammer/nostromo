//! "Refresh Fred now" from inside the daemon.
//!
//! The Fred sources already wake early when `mailbox.dirty` / `calendar.dirty`
//! appear in the Fred state directory (see `dirty_file`). The Mac app's Retry
//! sends the existing `WorkRefresh { fred: true }` message; the IPC server calls
//! [`request`], which drops those two files, at most once per source every
//! [`REQUEST_DEBOUNCE`] (a burst of Retry clicks is one refresh). [`Debounce`]
//! is the per-source rule. A client may also name one source and a reason
//! ([`request_source`]: Retry on one source, or Fred being opened), and a wake
//! asks every source at once, past the debounce ([`request_all_now`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::data::fred_needs_you::FredSourceKind;
use crate::data::slack::source::{RefreshReason, SlackCommand};

/// Fewest seconds between two accepted refresh requests of one source.
pub const REQUEST_DEBOUNCE: Duration = Duration::from_secs(2);

static STATE_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static DEBOUNCE: Mutex<Option<Debounce>> = Mutex::new(None);
/// The Slack source's command channel, once the daemon has started it.
static SLACK: RwLock<Option<tokio::sync::mpsc::Sender<SlackCommand>>> = RwLock::new(None);

/// Accepts at most one request per key every `every`: a request within `every`
/// of that key's last ACCEPTED request is dropped. Keys are independent. The
/// caller passes `now`, so tests drive it without a clock.
#[derive(Debug)]
pub struct Debounce {
    every: Duration,
    last: HashMap<&'static str, Instant>,
}

impl Debounce {
    pub fn new(every: Duration) -> Self {
        Self {
            every,
            last: HashMap::new(),
        }
    }

    /// Remember `key` as asked at `now`, accepted or not asked at all.
    pub fn record(&mut self, key: &'static str, now: Instant) {
        self.last.insert(key, now);
    }

    /// True when the request for `key` is accepted (and records it).
    pub fn allow(&mut self, key: &'static str, now: Instant) -> bool {
        match self.last.get(key) {
            Some(&last) if now.saturating_duration_since(last) < self.every => false,
            _ => {
                self.last.insert(key, now);
                true
            }
        }
    }
}

/// Remember the Fred state directory the sources watch. Called once at startup
/// (a new directory starts with no debounce history).
pub fn install(state_dir: PathBuf) {
    *STATE_DIR.write().unwrap_or_else(|e| e.into_inner()) = Some(state_dir);
    *DEBOUNCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Register the Slack source's command channel (`None` when it stops), so a
/// refresh request for Slack reaches it. Process-wide, like [`install`].
pub fn install_slack(sender: Option<tokio::sync::mpsc::Sender<SlackCommand>>) {
    *SLACK.write().unwrap_or_else(|e| e.into_inner()) = sender;
}

/// Why a client asks for a read. `Unknown` is a newer client's reason; it is
/// treated like `Retry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredRefreshReason {
    Retry,
    Opened,
    #[serde(other)]
    Unknown,
}

/// The dirty file one source wakes on, and its debounce key. `None` for a
/// source with no dirty file (Slack takes commands instead, see `request_slack`).
fn signal_of(kind: FredSourceKind) -> Option<(&'static str, &'static str)> {
    match kind {
        FredSourceKind::Mail => Some(("mailbox", "mailbox.dirty")),
        FredSourceKind::Calendar => Some(("calendar", "calendar.dirty")),
        FredSourceKind::Slack | FredSourceKind::Unknown => None,
    }
}

/// Ask Fred's mail and calendar sources to fetch now. Returns whether a signal
/// file was written (false when Fred is not set up in this daemon, or both
/// sources were asked within the last [`REQUEST_DEBOUNCE`]).
pub fn request() -> bool {
    signal_both(Instant::now(), Debounced::Yes)
}

/// Ask one source to fetch now: the dirty file of that source only. A request
/// within [`REQUEST_DEBOUNCE`] of that source's last accepted one is dropped
/// (false). `now` is the caller's clock, so tests need no sleep. False too for a
/// source this daemon does not read.
pub fn request_source(kind: FredSourceKind, reason: FredRefreshReason, now: Instant) -> bool {
    let written = if kind == FredSourceKind::Slack {
        request_slack(reason, now)
    } else {
        signal(kind, now, Debounced::Yes)
    };
    debug!(source = ?kind, ?reason, written, "fred refresh requested");
    written
}

/// Send Slack a `Refresh`, debounced like the other sources. False when no
/// Slack source is registered, the request is within the debounce, or its queue
/// is full.
fn request_slack(reason: FredRefreshReason, now: Instant) -> bool {
    let Some(tx) = SLACK.read().unwrap_or_else(|e| e.into_inner()).clone() else {
        return false;
    };
    let accepted = {
        let mut guard = DEBOUNCE.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get_or_insert_with(|| Debounce::new(REQUEST_DEBOUNCE))
            .allow("slack", now)
    };
    if !accepted {
        debug!("fred refresh: slack debounced");
        return false;
    }
    tx.try_send(SlackCommand::Refresh(RefreshReason::from(reason)))
        .is_ok()
}

/// Ask every Fred source to fetch now, whatever was asked a moment ago: the
/// machine woke and every source is behind.
pub fn request_all_now() -> bool {
    signal_both(Instant::now(), Debounced::No)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Debounced {
    Yes,
    No,
}

/// Signal mail and calendar (both, whatever the first answers). True when either
/// file was written.
fn signal_both(now: Instant, debounced: Debounced) -> bool {
    let mail = signal(FredSourceKind::Mail, now, debounced);
    let calendar = signal(FredSourceKind::Calendar, now, debounced);
    mail || calendar
}

/// Write one source's dirty file, unless the debounce drops the request.
fn signal(kind: FredSourceKind, now: Instant, debounced: Debounced) -> bool {
    let Some((source, name)) = signal_of(kind) else {
        return false;
    };
    let Some(dir) = STATE_DIR.read().unwrap_or_else(|e| e.into_inner()).clone() else {
        return false;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        debug!(kind = ?e.kind(), "fred refresh: cannot create the state directory");
        return false;
    }
    let accepted = {
        let mut guard = DEBOUNCE.lock().unwrap_or_else(|e| e.into_inner());
        let debounce = guard.get_or_insert_with(|| Debounce::new(REQUEST_DEBOUNCE));
        match debounced {
            Debounced::Yes => debounce.allow(source, now),
            Debounced::No => {
                debounce.record(source, now);
                true
            }
        }
    };
    if !accepted {
        debug!(source, "fred refresh: debounced");
        return false;
    }
    match std::fs::write(dir.join(name), b"") {
        Ok(()) => true,
        Err(e) => {
            debug!(kind = ?e.kind(), "fred refresh: cannot write {name}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// The installed directory and the debounce are process-wide, so every test
    /// here takes this lock (`cargo test` runs them on threads of one process).
    static GLOBALS: Mutex<()> = Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        GLOBALS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A fresh state directory, with no debounce history.
    fn fresh(dir: &tempfile::TempDir) -> PathBuf {
        let state = dir.path().join("fred-state");
        install(state.clone());
        state
    }

    /// Whether the signal file is there; it is removed, as a source would.
    fn take(file: &Path) -> bool {
        let there = file.exists();
        if there {
            std::fs::remove_file(file).unwrap();
        }
        there
    }

    /// One test: the directory is process-wide state.
    #[test]
    fn request_writes_both_signal_files_once_installed() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("fred-state");
        install(state.clone());
        assert!(request());
        assert!(state.join("mailbox.dirty").exists());
        assert!(state.join("calendar.dirty").exists());

        // A second Retry at once is debounced: nothing is written.
        std::fs::remove_file(state.join("mailbox.dirty")).unwrap();
        std::fs::remove_file(state.join("calendar.dirty")).unwrap();
        assert!(!request());
        assert!(!state.join("mailbox.dirty").exists());
        assert!(!state.join("calendar.dirty").exists());
    }

    #[test]
    fn asking_one_source_writes_only_its_signal_file_and_is_debounced_per_source() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let state = fresh(&dir);
        let (calendar, mailbox) = (state.join("calendar.dirty"), state.join("mailbox.dirty"));
        let t0 = Instant::now();

        assert!(request_source(
            FredSourceKind::Calendar,
            FredRefreshReason::Retry,
            t0
        ));
        assert!(calendar.exists(), "the calendar was asked");
        assert!(!mailbox.exists(), "the mailbox was not");
        assert!(take(&calendar));

        // Mail is independent of what the calendar was just asked.
        assert!(request_source(
            FredSourceKind::Mail,
            FredRefreshReason::Retry,
            t0 + ms(100)
        ));
        assert!(mailbox.exists());
        assert!(
            !calendar.exists(),
            "asking mail does not touch the calendar file"
        );
        assert!(take(&mailbox));

        // One second later, both are inside their own 2 s windows: nothing written.
        assert!(!request_source(
            FredSourceKind::Calendar,
            FredRefreshReason::Retry,
            t0 + ms(1000)
        ));
        assert!(!request_source(
            FredSourceKind::Mail,
            FredRefreshReason::Opened,
            t0 + ms(1000)
        ));
        assert!(!calendar.exists() && !mailbox.exists());

        // Just under two seconds after the last accepted request: still dropped.
        assert!(!request_source(
            FredSourceKind::Calendar,
            FredRefreshReason::Retry,
            t0 + ms(1999)
        ));
        assert!(!calendar.exists());

        // Two seconds after the calendar's accepted request: accepted again.
        assert!(request_source(
            FredSourceKind::Calendar,
            FredRefreshReason::Retry,
            t0 + ms(2000)
        ));
        assert!(take(&calendar));

        // Mail's window runs from ITS accepted request (t0 + 100 ms), not the calendar's.
        assert!(!request_source(
            FredSourceKind::Mail,
            FredRefreshReason::Retry,
            t0 + ms(2000)
        ));
        assert!(request_source(
            FredSourceKind::Mail,
            FredRefreshReason::Retry,
            t0 + ms(2100)
        ));
        assert!(take(&mailbox));
    }

    #[test]
    fn a_dropped_request_does_not_extend_the_debounce_window() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let state = fresh(&dir);
        let t0 = Instant::now();

        assert!(request_source(
            FredSourceKind::Calendar,
            FredRefreshReason::Retry,
            t0
        ));
        for step in 1..=19 {
            // A click every 100 ms: all dropped.
            assert!(!request_source(
                FredSourceKind::Calendar,
                FredRefreshReason::Retry,
                t0 + ms(step * 100)
            ));
        }
        assert!(
            request_source(
                FredSourceKind::Calendar,
                FredRefreshReason::Retry,
                t0 + ms(2000)
            ),
            "measured from the last ACCEPTED request, so the click at 2 s is accepted"
        );
        assert!(state.join("calendar.dirty").exists());
    }

    #[test]
    fn a_source_this_daemon_does_not_read_is_never_signalled() {
        let _globals = lock();
        install_slack(None);
        let dir = tempfile::tempdir().unwrap();
        let state = fresh(&dir);
        let t0 = Instant::now();

        assert!(!request_source(
            FredSourceKind::Slack,
            FredRefreshReason::Retry,
            t0
        ));
        assert!(!request_source(
            FredSourceKind::Unknown,
            FredRefreshReason::Opened,
            t0
        ));
        assert!(!state.join("mailbox.dirty").exists());
        assert!(!state.join("calendar.dirty").exists());
    }

    #[tokio::test]
    async fn slack_refresh_reaches_the_registered_source_debounced() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let state = fresh(&dir);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        install_slack(Some(tx));
        let t0 = Instant::now();

        assert!(request_source(
            FredSourceKind::Slack,
            FredRefreshReason::Retry,
            t0
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(SlackCommand::Refresh(RefreshReason::Retry))
        ));
        assert!(!request_source(
            FredSourceKind::Slack,
            FredRefreshReason::Retry,
            t0 + ms(500)
        ));
        assert!(rx.try_recv().is_err());
        assert!(request_source(
            FredSourceKind::Slack,
            FredRefreshReason::Opened,
            t0 + REQUEST_DEBOUNCE
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(SlackCommand::Refresh(RefreshReason::Opened))
        ));
        install_slack(None);
        assert!(!state.join("mailbox.dirty").exists());
    }

    #[test]
    fn a_reason_from_a_newer_client_is_treated_like_any_other_request() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let state = fresh(&dir);
        assert!(request_source(
            FredSourceKind::Mail,
            FredRefreshReason::Unknown,
            Instant::now()
        ));
        assert!(state.join("mailbox.dirty").exists());
        assert!(!state.join("calendar.dirty").exists());
    }

    #[test]
    fn a_wake_asks_every_source_at_once_past_the_debounce() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let state = fresh(&dir);
        let (calendar, mailbox) = (state.join("calendar.dirty"), state.join("mailbox.dirty"));
        let t0 = Instant::now();

        // The calendar was asked a moment ago, so a Retry is debounced...
        assert!(request_source(
            FredSourceKind::Calendar,
            FredRefreshReason::Retry,
            t0
        ));
        assert!(take(&calendar));
        assert!(!request_source(
            FredSourceKind::Calendar,
            FredRefreshReason::Retry,
            t0 + ms(500)
        ));

        // ...but a wake is not.
        assert!(request_all_now());
        assert!(
            calendar.exists(),
            "the calendar is asked despite the debounce"
        );
        assert!(mailbox.exists());
        assert!(take(&calendar) && take(&mailbox));

        // And again straight away: still both.
        assert!(request_all_now());
        assert!(calendar.exists() && mailbox.exists());
    }

    #[test]
    fn ten_clicks_spread_over_two_seconds_reach_a_source_at_most_twice() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let _state = fresh(&dir);
        let t0 = Instant::now();

        let accepted = (0..10u64)
            .filter(|i| {
                request_source(
                    FredSourceKind::Calendar,
                    FredRefreshReason::Retry,
                    t0 + ms(i * 2000 / 9),
                )
            })
            .count();
        assert!((1..=2).contains(&accepted), "accepted {accepted} of 10");
    }

    #[test]
    fn a_fresh_directory_starts_with_no_debounce_history() {
        let _globals = lock();
        let dir = tempfile::tempdir().unwrap();
        let t0 = Instant::now();
        let first = fresh(&dir);
        assert!(request_source(
            FredSourceKind::Mail,
            FredRefreshReason::Retry,
            t0
        ));
        assert!(first.join("mailbox.dirty").exists());

        let other = tempfile::tempdir().unwrap();
        let second = fresh(&other);
        assert!(
            request_source(FredSourceKind::Mail, FredRefreshReason::Retry, t0 + ms(10)),
            "a newly installed directory is not debounced by the old one"
        );
        assert!(second.join("mailbox.dirty").exists());
    }
}
