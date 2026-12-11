//! "Refresh Fred now" from inside the daemon.
//!
//! The Fred sources already wake early when `mailbox.dirty` / `calendar.dirty`
//! appear in the Fred state directory (see `dirty_file`). The Mac app's Retry
//! sends the existing `WorkRefresh { fred: true }` message; the IPC server calls
//! [`request`], which drops those two files, at most once per source every
//! [`REQUEST_DEBOUNCE`] (a burst of Retry clicks is one refresh). [`Debounce`]
//! is the per-source rule; per-source Retry reuses it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use tracing::debug;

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

/// Ask Fred's mail and calendar sources to fetch now. Returns whether a signal
/// file was written (false when Fred is not set up in this daemon, or both
/// sources were asked within the last [`REQUEST_DEBOUNCE`]).
pub fn request() -> bool {
    let Some(dir) = STATE_DIR.read().unwrap_or_else(|e| e.into_inner()).clone() else {
        return false;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        debug!(kind = ?e.kind(), "fred refresh: cannot create the state directory");
        return false;
    }
    let now = Instant::now();
    let mut written = false;
    for (source, name) in [("mailbox", "mailbox.dirty"), ("calendar", "calendar.dirty")] {
        let accepted = DEBOUNCE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| Debounce::new(REQUEST_DEBOUNCE))
            .allow(source, now);
        if !accepted {
            debug!(source, "fred refresh: debounced");
            continue;
        }
        match std::fs::write(dir.join(name), b"") {
            Ok(()) => written = true,
            Err(e) => debug!(kind = ?e.kind(), "fred refresh: cannot write {name}"),
        }
    }
    written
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
