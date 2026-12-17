//! The manual states: one entry per PR, kept in
//! `<state_root>/perri-queue-holds.json` (mode 0600, written atomically).
//!
//! An entry is keyed by `(repo, number)`, the repository case-folded; a later
//! write replaces an earlier one.  At most [`MAX_ENTRIES`] are kept: the oldest
//! is retired first (the caller audits it).  The file also carries the marker
//! that Perri's ignore file was imported, so the import runs once.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{ManualState, SetBy};
use crate::mother::origin::{load_json_checked, write_private};

/// File name under the daemon's state root.
pub const HOLDS_FILE: &str = "perri-queue-holds.json";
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import_done: Option<ImportDone>,
}

/// What [`HiddenStore::put`] replaced and retired.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PutOutcome {
    /// The PR's previous entry.
    pub replaced: Option<HiddenEntry>,
    /// Entries dropped to stay within [`MAX_ENTRIES`], oldest first.
    pub retired: Vec<HiddenEntry>,
}

/// The entries, persisted on every change.  Without a path (tests, a daemon
/// with no state root) it lives in memory.
#[derive(Debug, Default)]
pub struct HiddenStore {
    path: Option<PathBuf>,
    file: StoreFile,
}

impl HiddenStore {
    /// Load `<state_root>/perri-queue-holds.json`.  A missing file starts
    /// empty; an unreadable one starts empty and is kept as a backup.
    pub fn load(state_root: &Path) -> Self {
        let path = state_root.join(HOLDS_FILE);
        let (file, _) = load_json_checked::<StoreFile>(&path);
        HiddenStore {
            path: Some(path),
            file,
        }
    }

    pub fn in_memory() -> Self {
        HiddenStore::default()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn entries(&self) -> &[HiddenEntry] {
        &self.file.entries
    }

    pub fn get(&self, repo: &str, number: u64) -> Option<&HiddenEntry> {
        self.file.entries.iter().find(|e| e.is_for(repo, number))
    }

    /// Set the PR's entry, replacing any earlier one, and retire the oldest
    /// beyond [`MAX_ENTRIES`].  Saved before it returns.
    pub fn put(&mut self, entry: HiddenEntry) -> PutOutcome {
        let replaced = self.take(&entry.repo, entry.number);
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
        self.save();
        PutOutcome { replaced, retired }
    }

    /// Drop the PR's entry.  Saved before it returns.
    pub fn remove(&mut self, repo: &str, number: u64) -> Option<HiddenEntry> {
        let removed = self.take(repo, number);
        if removed.is_some() {
            self.save();
        }
        removed
    }

    pub fn import_done(&self) -> Option<ImportDone> {
        self.file.import_done
    }

    /// Record that the import ran, so it never runs again.
    pub fn mark_import_done(&mut self, at: DateTime<Utc>, imported: u32) {
        self.file.import_done = Some(ImportDone { at, imported });
        self.save();
    }

    fn take(&mut self, repo: &str, number: u64) -> Option<HiddenEntry> {
        let i = self
            .file
            .entries
            .iter()
            .position(|e| e.is_for(repo, number))?;
        Some(self.file.entries.remove(i))
    }

    fn save(&self) {
        if let Some(path) = &self.path {
            if write_private(path, &self.file).is_err() {
                tracing::warn!("perri queue holds could not be saved");
            }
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
