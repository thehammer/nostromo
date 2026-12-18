//! The queue revision: a number that moves only when the curated result does.
//!
//! The revision is a fingerprint's shadow.  The fingerprint is a SHA-256 over
//! the sorted `(repo, number, group, reason, also_reviewed, ci_state,
//! head_sha)` of every row, the counts, and every manual state's `(repo,
//! number, state, set_by, set_at, until, reason hash)`, so an op that changes
//! nothing bumps nothing.  It is persisted with the revision
//! so a restart that finds the same queue keeps the number, and a restart can
//! never hand out a number it already used.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::data::{
    perri_curation::{store::HiddenEntry, MirrorState, QueueCounts},
    perri_queue::PrQueueItem,
};
use crate::mother::origin::{load_json_checked, write_private};

/// File name under the daemon's state root.
pub const REVISION_FILE: &str = "perri-queue-revision.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    fingerprint: String,
}

/// Holds the current revision and persists it.  Without a path it lives in
/// memory only (tests, and a daemon with no state root).
#[derive(Debug, Default)]
pub struct RevisionTracker {
    path: Option<PathBuf>,
    stored: Stored,
}

impl RevisionTracker {
    /// Load the persisted revision from `<state_root>/perri-queue-revision.json`.
    /// A missing or unreadable file starts at zero.
    pub fn load(state_root: &std::path::Path) -> Self {
        let path = state_root.join(REVISION_FILE);
        let (stored, _) = load_json_checked::<Stored>(&path);
        Self {
            path: Some(path),
            stored,
        }
    }

    pub fn revision(&self) -> u64 {
        self.stored.revision
    }

    /// Note a render.  The revision goes up by one when the fingerprint of
    /// `items` and `counts` differs from the last one seen, and stays put
    /// otherwise.  Returns the (possibly new) revision.
    pub fn observe<'a>(
        &mut self,
        items: impl IntoIterator<Item = &'a PrQueueItem>,
        counts: &QueueCounts,
        entries: &[HiddenEntry],
        store_revision: u64,
        mirror: MirrorState,
    ) -> u64 {
        let fingerprint = fingerprint(items, counts, entries, store_revision, mirror);
        if fingerprint != self.stored.fingerprint {
            self.stored.revision += 1;
            self.stored.fingerprint = fingerprint;
            if let Some(path) = &self.path {
                if write_private(path, &self.stored).is_err() {
                    tracing::warn!("perri queue revision could not be saved");
                }
            }
        }
        self.stored.revision
    }
}

fn fingerprint<'a>(
    items: impl IntoIterator<Item = &'a PrQueueItem>,
    counts: &QueueCounts,
    entries: &[HiddenEntry],
    store_revision: u64,
    mirror: MirrorState,
) -> String {
    let mut rows: Vec<String> = items
        .into_iter()
        .map(|i| {
            format!(
                "{}#{}|{:?}|{:?}|{:?}|{:?}|{}",
                i.repo, i.number, i.group, i.reason, i.also_reviewed, i.ci_state, i.head_sha
            )
        })
        .collect();
    let mut states: Vec<String> = entries
        .iter()
        .map(|e| {
            let reason: String = Sha256::digest(e.reason.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            format!(
                "{}#{}|{:?}|{:?}|{}|{}|{:?}|{reason}",
                e.repo.to_ascii_lowercase(),
                e.number,
                e.state,
                e.set_by.kind,
                e.set_by.label,
                e.set_at.to_rfc3339(),
                e.until.map(|u| u.to_rfc3339()),
            )
        })
        .collect();
    rows.sort();
    states.sort();
    rows.extend(states);
    let mut hasher = Sha256::new();
    for row in &rows {
        hasher.update(row.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(format!("{counts:?}").as_bytes());
    // Every Mac's revision moves when a manual state changes anywhere.
    hasher.update(format!("|store:{store_revision}").as_bytes());
    // Only a stale mirror adds a word, so a live queue keeps its fingerprint.
    if !mirror.is_live() {
        hasher.update(format!("|mirror:{mirror:?}").as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
