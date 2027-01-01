//! Focuses a paired device started that the Mac app has not seen yet.
//!
//! The app's registry push replaces the registry, and nothing replays
//! `FocusCreated`, so a focus created while no app was open would vanish at the
//! next push. Each one is held here until a push names it; from then on it is
//! an ordinary focus, closed on the Mac like any other. The held ones are
//! written to a small private file so they survive a restart.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use tracing::warn;

use crate::ipc::protocol::FocusMeta;

/// The most focuses held at once; the oldest go first.
const MAX_HELD: usize = 100;

#[derive(Default)]
pub(super) struct DeviceFocuses {
    /// `None`: held in memory only (tests).
    path: Option<PathBuf>,
    held: Vec<FocusMeta>,
}

impl DeviceFocuses {
    /// The focuses `path` holds (none when it is missing or unreadable), kept
    /// there from now on.
    pub(super) fn load(path: PathBuf) -> Self {
        let held = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                warn!("the file of device-started focuses could not be read: {e}");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Self {
            path: Some(path),
            held,
        }
    }

    pub(super) fn held(&self) -> &[FocusMeta] {
        &self.held
    }

    /// Hold `meta`. A focus that cannot be written down is not held.
    pub(super) fn hold(&mut self, meta: FocusMeta) -> std::io::Result<()> {
        let mut held = self.held.clone();
        held.retain(|f| f.tag != meta.tag);
        held.push(meta);
        let excess = held.len().saturating_sub(MAX_HELD);
        held.drain(..excess);
        self.write(&held)?;
        self.held = held;
        Ok(())
    }

    /// Stop holding every focus in `tags`.
    pub(super) fn release(&mut self, tags: &HashSet<String>) {
        let before = self.held.len();
        self.held.retain(|f| !tags.contains(&f.tag));
        if self.held.len() != before {
            if let Err(e) = self.write(&self.held) {
                warn!("the file of device-started focuses could not be written: {e}");
            }
        }
    }

    fn write(&self, held: &[FocusMeta]) -> std::io::Result<()> {
        match &self.path {
            Some(path) => write_private(path, &serde_json::to_vec(held)?),
            None => Ok(()),
        }
    }
}

/// Replace `path` with `bytes`, mode 0600.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}
