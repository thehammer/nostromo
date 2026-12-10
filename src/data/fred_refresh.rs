//! "Refresh Fred now" from inside the daemon.
//!
//! The Fred sources already wake early when `mailbox.dirty` / `calendar.dirty`
//! appear in the Fred state directory (see `dirty_file`). The Mac app's Retry
//! sends the existing `WorkRefresh { fred: true }` message; the IPC server calls
//! [`request`], which drops those two files.

use std::path::PathBuf;
use std::sync::RwLock;

use tracing::debug;

static STATE_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Remember the Fred state directory the sources watch. Called once at startup.
pub fn install(state_dir: PathBuf) {
    *STATE_DIR.write().unwrap_or_else(|e| e.into_inner()) = Some(state_dir);
}

/// Ask Fred's mail and calendar sources to fetch now. Returns whether the
/// signal files were written (false when Fred is not set up in this daemon).
pub fn request() -> bool {
    let Some(dir) = STATE_DIR.read().unwrap_or_else(|e| e.into_inner()).clone() else {
        return false;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        debug!(kind = ?e.kind(), "fred refresh: cannot create the state directory");
        return false;
    }
    let mut written = true;
    for name in ["mailbox.dirty", "calendar.dirty"] {
        if let Err(e) = std::fs::write(dir.join(name), b"") {
            debug!(kind = ?e.kind(), "fred refresh: cannot write {name}");
            written = false;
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
    }
}
