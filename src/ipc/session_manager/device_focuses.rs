//! Focuses a paired device started, and what only the daemon knows of them.
//!
//! The app's registry push replaces the registry, and nothing replays
//! `FocusCreated`, so a focus created while no app was open would vanish at the
//! next push. Each one is held here until a push names it; from then on it is
//! an ordinary focus, closed on the Mac like any other.
//!
//! The record outlives that first push, until the focus is gone: the app learns
//! neither that a focus has no codebase nor which folder that focus runs in, so
//! its pushes leave both out, and the daemon puts them back. The records are
//! written to a small private file so they survive a restart.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::ipc::protocol::FocusMeta;

/// The most focuses recorded at once; the oldest the app has seen go first.
const MAX_HELD: usize = 100;

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    meta: FocusMeta,
    /// A push has named it: it is no longer added to a push that does not.
    #[serde(default)]
    seen: bool,
}

#[derive(Default)]
pub(super) struct DeviceFocuses {
    /// `None`: held in memory only (tests).
    path: Option<PathBuf>,
    records: Vec<Record>,
}

impl DeviceFocuses {
    /// The records `path` holds (none when it is missing or unreadable), kept
    /// there from now on.
    pub(super) fn load(path: PathBuf) -> Self {
        let records = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                warn!("the file of device-started focuses could not be read: {e}");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Self {
            path: Some(path),
            records,
        }
    }

    /// The focuses no push has named yet.
    pub(super) fn held(&self) -> Vec<FocusMeta> {
        self.records
            .iter()
            .filter(|r| !r.seen)
            .map(|r| r.meta.clone())
            .collect()
    }

    /// The folder a recorded focus runs in.
    pub(super) fn cwd_of(&self, tag: &str) -> Option<PathBuf> {
        let record = self.records.iter().find(|r| r.meta.tag == tag)?;
        record.meta.cwd.as_deref().map(PathBuf::from)
    }

    /// The folders of the recorded focuses that have no codebase.
    pub(super) fn space_folders(&self) -> impl Iterator<Item = String> + '_ {
        self.records
            .iter()
            .filter(|r| r.meta.no_codebase == Some(true))
            .filter_map(|r| r.meta.cwd.clone())
    }

    /// Put back what a pushed entry of a recorded focus does not carry.
    pub(super) fn restore(&self, pushed: &mut [FocusMeta]) {
        for focus in pushed {
            if let Some(record) = self.records.iter().find(|r| r.meta.tag == focus.tag) {
                focus.cwd = focus.cwd.take().or_else(|| record.meta.cwd.clone());
                focus.no_codebase = focus.no_codebase.or(record.meta.no_codebase);
                focus.started_from = record.meta.started_from.clone();
            }
        }
    }

    /// Record `meta`, not yet seen. A focus that cannot be written down is not
    /// recorded.
    pub(super) fn hold(&mut self, meta: FocusMeta) -> std::io::Result<()> {
        let mut records = self.records.clone();
        records.retain(|r| r.meta.tag != meta.tag);
        records.push(Record { meta, seen: false });
        while records.len() > MAX_HELD {
            let oldest = records.iter().position(|r| r.seen).unwrap_or(0);
            records.remove(oldest);
        }
        self.write(&records)?;
        self.records = records;
        Ok(())
    }

    /// A push named every focus in `tags`.
    pub(super) fn see(&mut self, tags: &HashSet<String>) {
        let mut changed = false;
        for record in &mut self.records {
            if !record.seen && tags.contains(&record.meta.tag) {
                record.seen = true;
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    /// The focus `tag` is gone.
    pub(super) fn forget(&mut self, tag: &str) {
        let before = self.records.len();
        self.records.retain(|r| r.meta.tag != tag);
        if self.records.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        if let Err(e) = self.write(&self.records) {
            warn!("the file of device-started focuses could not be written: {e}");
        }
    }

    fn write(&self, records: &[Record]) -> std::io::Result<()> {
        match &self.path {
            Some(path) => write_private(path, &serde_json::to_vec(records)?),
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
