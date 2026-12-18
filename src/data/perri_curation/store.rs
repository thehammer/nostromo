//! The manual states: one entry per PR, kept in
//! `<state_root>/perri-queue-holds.json` (mode 0600, written atomically).
//!
//! An entry is keyed by `(repo, number)`, the repository case-folded; a later
//! write replaces an earlier one.  At most [`MAX_ENTRIES`] are kept: the oldest
//! is retired first (the caller audits it).
//!
//! The marker that Perri's ignore file was imported lives in its own file,
//! `<state_root>/perri-queue-import.json`, so a torn or corrupt holds file
//! cannot lose it (and with it bring back states the operator cleared).  A
//! holds file that cannot be read starts empty (every row shown) and counts as
//! "imported": the import never runs over a store it could not read.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{ManualState, SetBy};
use crate::mother::origin::{keep_backup, write_private};

/// File name under the daemon's state root.
pub const HOLDS_FILE: &str = "perri-queue-holds.json";
/// The import marker's file name under the daemon's state root.
pub const IMPORT_MARKER_FILE: &str = "perri-queue-import.json";
/// The most entries kept; the oldest `set_at` goes first.
pub const MAX_ENTRIES: usize = 500;

/// One PR's manual state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenEntry {
    pub repo: String,
    pub number: u64,
    pub state: ManualState,
    /// At most 140 scalars, one line (see `validate::reason`).  Empty for
    /// `shown_by_hand`.
    #[serde(default)]
    pub reason: String,
    /// The person a defer hands the PR to, as typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_to: Option<String>,
    pub set_by: SetBy,
    pub set_at: DateTime<Utc>,
    /// The PR's head when the state was set.
    #[serde(default)]
    pub head_sha: String,
    /// When the state lapses on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    /// A new head clears it.
    #[serde(default)]
    pub resurface_on_new_head: bool,
    /// A hold on a dependabot PR: the version it moved to when held.  A
    /// different one clears the hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
}

impl HiddenEntry {
    /// Is this entry for `(repo, number)`?  The repository is compared
    /// case-insensitively, as GitHub does.
    pub fn is_for(&self, repo: &str, number: u64) -> bool {
        self.number == number && self.repo.eq_ignore_ascii_case(repo)
    }
}

/// The import of Perri's ignore file ran (whatever it found).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportDone {
    pub at: DateTime<Utc>,
    pub imported: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    entries: Vec<HiddenEntry>,
    /// Moves up by one on every change to `entries`, so a replica (and the
    /// queue's revision) can tell "same set" from "changed".
    #[serde(default)]
    store_revision: u64,
    /// Where an earlier build of this slice kept the marker.  Moved to the
    /// marker file at load; written back here only while that move has not
    /// landed, so a save of the holds file never loses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import_done: Option<ImportDone>,
}

/// What [`HiddenStore::put`] replaced and retired, and whether it reached the
/// disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PutOutcome {
    /// The PR's previous entry.
    pub replaced: Option<HiddenEntry>,
    /// Entries dropped to stay within [`MAX_ENTRIES`], oldest first.
    pub retired: Vec<HiddenEntry>,
    /// The file was written.  When not, the change holds in memory only.
    pub saved: bool,
}

/// What [`HiddenStore::remove`] took out, and whether that reached the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub entry: HiddenEntry,
    pub saved: bool,
}

/// The entries, persisted on every change.  Without a path (tests, a daemon
/// with no state root) it lives in memory.
#[derive(Debug, Default)]
pub struct HiddenStore {
    path: Option<PathBuf>,
    marker_path: Option<PathBuf>,
    file: StoreFile,
    import_done: Option<ImportDone>,
    unreadable: bool,
    /// A replica has been sent the primary's set at least once.
    mirror_received: bool,
}

impl HiddenStore {
    /// Load `<state_root>/perri-queue-holds.json` and the import marker.  A
    /// missing holds file starts empty; an unreadable one starts empty, is kept
    /// as a backup, and is remembered as [`Self::unreadable`].
    pub fn load(state_root: &Path) -> Self {
        let path = state_root.join(HOLDS_FILE);
        let marker_path = state_root.join(IMPORT_MARKER_FILE);
        let (mut file, unreadable) = match read_json::<StoreFile>(&path, "perri queue holds file") {
            Read::Missing => (StoreFile::default(), false),
            Read::Parsed(file) => (file, false),
            Read::Unreadable => (StoreFile::default(), true),
        };
        let import_done = match read_json::<ImportDone>(&marker_path, "perri queue import marker") {
            // An earlier build kept the marker in the holds file: move it to
            // its own file now, before anything saves the holds file.  Until
            // the move lands it stays in the holds file too.
            Read::Missing => match file.import_done {
                Some(done) if write_private(&marker_path, &done).is_ok() => {
                    file.import_done = None;
                    Some(done)
                }
                Some(done) => {
                    tracing::warn!(
                        outcome = "marker_not_moved",
                        "perri queue import marker could not be saved; kept in the holds file"
                    );
                    Some(done)
                }
                None => None,
            },
            Read::Parsed(done) => {
                file.import_done = None;
                Some(done)
            }
            // A marker that cannot be read still says the import ran.
            Read::Unreadable => Some(ImportDone {
                at: DateTime::UNIX_EPOCH,
                imported: 0,
            }),
        };
        HiddenStore {
            path: Some(path),
            marker_path: Some(marker_path),
            file,
            import_done,
            unreadable,
            mirror_received: false,
        }
    }

    pub fn in_memory() -> Self {
        HiddenStore::default()
    }

    /// A replica's store: the states live on the primary, so the holds file is
    /// neither read nor written, but the import marker (whether this Mac sent
    /// Perri's ignore file up) is kept here.
    pub fn mirror(state_root: &Path) -> Self {
        let marker_path = state_root.join(IMPORT_MARKER_FILE);
        let import_done = match read_json::<ImportDone>(&marker_path, "perri queue import marker") {
            Read::Missing => None,
            Read::Parsed(done) => Some(done),
            // A marker that cannot be read still says the import ran.
            Read::Unreadable => Some(ImportDone {
                at: DateTime::UNIX_EPOCH,
                imported: 0,
            }),
        };
        HiddenStore {
            marker_path: Some(marker_path),
            import_done,
            ..HiddenStore::default()
        }
    }

    /// The set the primary last sent, in memory only.
    pub fn replace_mirror(&mut self, entries: Vec<HiddenEntry>, store_revision: u64) {
        self.file.entries = entries;
        self.file.store_revision = store_revision;
        self.mirror_received = true;
    }

    /// The uplink has been down too long to trust the copy: forget it, so no
    /// row stays hidden on states that may be out of date.  The next set from
    /// the primary replaces it.
    pub fn drop_mirror(&mut self) {
        self.file.entries.clear();
        self.file.store_revision = 0;
        self.mirror_received = false;
    }

    /// Has the primary's set arrived (a replica only)?
    pub fn mirror_received(&self) -> bool {
        self.mirror_received
    }

    /// The change counter (see [`StoreFile`]).
    pub fn store_revision(&self) -> u64 {
        self.file.store_revision
    }

    /// Put the counter back (a write that did not hold is rolled back).
    pub fn set_store_revision(&mut self, store_revision: u64) {
        self.file.store_revision = store_revision;
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The holds file existed at load but could not be read or parsed.
    pub fn unreadable(&self) -> bool {
        self.unreadable
    }

    pub fn entries(&self) -> &[HiddenEntry] {
        &self.file.entries
    }

    pub fn get(&self, repo: &str, number: u64) -> Option<&HiddenEntry> {
        self.file.entries.iter().find(|e| e.is_for(repo, number))
    }

    /// Set the PR's entry, replacing any earlier one, and retire the oldest
    /// beyond [`MAX_ENTRIES`].  Saved before it returns; the outcome says
    /// whether the save landed.
    pub fn put(&mut self, entry: HiddenEntry) -> PutOutcome {
        let replaced = self.take(&entry.repo, entry.number);
        self.file.store_revision += 1;
        self.file.entries.push(entry);
        let mut retired = Vec::new();
        while self.file.entries.len() > MAX_ENTRIES {
            let oldest = self
                .file
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.set_at)
                .map(|(i, _)| i)
                .unwrap_or(0);
            retired.push(self.file.entries.remove(oldest));
        }
        let saved = self.save();
        PutOutcome {
            replaced,
            retired,
            saved,
        }
    }

    /// Drop the PR's entry.  Saved before it returns.
    pub fn remove(&mut self, repo: &str, number: u64) -> Option<Removed> {
        let entry = self.take(repo, number)?;
        self.file.store_revision += 1;
        let saved = self.save();
        Some(Removed { entry, saved })
    }

    /// Put the entries back as they were, in memory only: after a failed save
    /// the file still holds them.
    pub fn restore(&mut self, entries: Vec<HiddenEntry>) {
        self.file.entries = entries;
    }

    /// Store the head of the PR's entry, in place, when it was not known.
    /// Saved; a failed save keeps it in memory (the next start learns it
    /// again).  No audit: nothing about the state changed.
    pub fn record_head(&mut self, repo: &str, number: u64, head: &str) {
        let Some(e) = self
            .file
            .entries
            .iter_mut()
            .find(|e| e.is_for(repo, number) && e.head_sha.is_empty())
        else {
            return;
        };
        e.head_sha = head.to_owned();
        self.file.store_revision += 1;
        self.save();
    }

    pub fn import_done(&self) -> Option<ImportDone> {
        self.import_done
    }

    /// Record that the import ran, so it never runs again.  Returns whether
    /// the marker reached the disk.
    pub fn mark_import_done(&mut self, at: DateTime<Utc>, imported: u32) -> bool {
        let done = ImportDone { at, imported };
        self.import_done = Some(done);
        match &self.marker_path {
            None => true,
            Some(path) => {
                let saved = write_private(path, &done).is_ok();
                if !saved {
                    tracing::warn!("perri queue import marker could not be saved");
                }
                saved
            }
        }
    }

    fn take(&mut self, repo: &str, number: u64) -> Option<HiddenEntry> {
        let i = self
            .file
            .entries
            .iter()
            .position(|e| e.is_for(repo, number))?;
        Some(self.file.entries.remove(i))
    }

    /// Write the file; `true` when it landed (or there is no file).
    fn save(&self) -> bool {
        let Some(path) = &self.path else {
            return true;
        };
        match write_private(path, &self.file) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error_kind = ?e.kind(), "perri queue holds could not be saved");
                false
            }
        }
    }
}

enum Read<T> {
    Missing,
    Parsed(T),
    Unreadable,
}

/// Read a JSON file, logging a failure by kind and `what` (never content).  A
/// file that does not parse is kept as a backup.
fn read_json<T: serde::de::DeserializeOwned>(path: &Path, what: &str) -> Read<T> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(e) => {
            tracing::warn!(error_kind = ?e.kind(), "{what} could not be read; starting empty");
            return Read::Unreadable;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Read::Parsed(value),
        Err(_) => {
            let backed_up = keep_backup(path).is_some();
            tracing::warn!(
                bytes = bytes.len(),
                backed_up,
                "{what} could not be parsed; starting empty (the file is kept as a backup)"
            );
            Read::Unreadable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn entry(number: u64, minute: u32) -> HiddenEntry {
        HiddenEntry {
            repo: "example-org/app".into(),
            number,
            state: ManualState::Ignored,
            reason: "r".into(),
            deferred_to: None,
            set_by: SetBy::operator("mac"),
            set_at: Utc.with_ymd_and_hms(2026, 12, 15, 0, 0, 0).unwrap()
                + chrono::Duration::minutes(i64::from(minute)),
            head_sha: "h".into(),
            until: None,
            resurface_on_new_head: true,
            target_version: None,
        }
    }

    #[test]
    fn past_the_cap_the_oldest_entry_is_retired_first() {
        let mut store = HiddenStore::in_memory();
        // Set out of order, so "oldest" is by `set_at`, not by insertion.
        store.put(entry(1, 50));
        store.put(entry(2, 10));
        for n in 3..=(MAX_ENTRIES as u64) {
            assert!(store.put(entry(n, 100 + n as u32)).retired.is_empty());
        }
        let outcome = store.put(entry(9_999, 9_999));
        assert_eq!(outcome.retired.len(), 1);
        assert_eq!(outcome.retired[0].number, 2, "the oldest set_at goes");
        assert_eq!(store.entries().len(), MAX_ENTRIES);
        assert!(store.get("example-org/app", 2).is_none());
    }

    #[test]
    fn one_entry_per_pr_whatever_the_repository_case() {
        let mut store = HiddenStore::in_memory();
        store.put(entry(7, 1));
        let mut again = entry(7, 2);
        again.repo = "Example-Org/App".into();
        again.state = ManualState::Held;
        let outcome = store.put(again);
        assert_eq!(
            outcome.replaced.map(|e| e.state),
            Some(ManualState::Ignored)
        );
        assert_eq!(store.entries().len(), 1);
        assert_eq!(
            store.get("example-org/app", 7).map(|e| e.state),
            Some(ManualState::Held)
        );
    }
}
