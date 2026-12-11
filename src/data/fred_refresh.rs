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

/// Fewest seconds between two accepted refresh requests of one source.
pub const REQUEST_DEBOUNCE: Duration = Duration::from_secs(2);

static STATE_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static DEBOUNCE: Mutex<Option<Debounce>> = Mutex::new(None);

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
/// source this daemon does not read (Slack has none yet).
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
    let now = Instant::now();
    [FredSourceKind::Mail, FredSourceKind::Calendar]
        .into_iter()
        .fold(false, |written, kind| {
            signal(kind, now, Debounced::Yes) || written
        })
}

/// Ask one source to fetch now: the dirty file of that source only. A request
/// within [`REQUEST_DEBOUNCE`] of that source's last accepted one is dropped
/// (false). `now` is the caller's clock, so tests need no sleep. False too for a
/// source this daemon does not read.
pub fn request_source(kind: FredSourceKind, reason: FredRefreshReason, now: Instant) -> bool {
    let written = signal(kind, now, Debounced::Yes);
    debug!(source = ?kind, ?reason, written, "fred refresh requested");
    written
}

/// Ask every Fred source to fetch now, whatever was asked a moment ago: the
/// machine woke and every source is behind.
pub fn request_all_now() -> bool {
    let now = Instant::now();
    [FredSourceKind::Mail, FredSourceKind::Calendar]
        .into_iter()
        .fold(false, |written, kind| {
            signal(kind, now, Debounced::No) || written
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Debounced {
    Yes,
    No,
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

    /// One test: the directory is process-wide state.
    #[test]
    fn request_writes_both_signal_files_once_installed() {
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
}
