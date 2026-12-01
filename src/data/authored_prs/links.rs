//! What the user decided about a PR, kept across restarts: which focus it is
//! linked to (a picker choice) and which focus was last told about it.
//!
//! Persisted at `<state_root>/authored-pr-links.json`, mode 0600, keyed by
//! lowercased `owner/name#number`. An entry holds a link `{tag, at}`, a
//! session claim `claim {tag, at}` (a focus said it opened the PR with
//! `nostromo.claim_pr`), `withdrawn {tag, at}` (the user removed a session's
//! claim; sessions may not claim the PR again) and a told record
//! `{tag, at, attention_key}` and **nothing else**: no title,
//! branch, check or comment data (SP5). Entries end when the PR is seen merged
//! or closed, or when nothing has touched them for 30 days and the PR is gone;
//! there are at most 500, the oldest dropped first.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::snapshot::Via;
use crate::mother::origin::{load_json_checked, write_private};

pub const MAX_ENTRIES: usize = 500;
pub const MAX_AGE_DAYS: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRecord {
    pub tag: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToldRecord {
    pub tag: String,
    pub at: DateTime<Utc>,
    pub attention_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told: Option<ToldRecord>,
    /// A session's claim (`nostromo.claim_pr`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<LinkRecord>,
    /// The user removed a session's claim; `tag` is the claimant removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<LinkRecord>,
}

impl Entry {
    fn newest(&self) -> Option<DateTime<Utc>> {
        [&self.link, &self.claim, &self.withdrawn]
            .into_iter()
            .flatten()
            .map(|l| l.at)
            .chain(self.told.as_ref().map(|t| t.at))
            .max()
    }

    /// The record that decides the owner: the user's link, else a claim.
    pub fn owner_record(&self) -> Option<(&LinkRecord, Via)> {
        match (&self.link, &self.claim) {
            (Some(l), _) => Some((l, Via::Linked)),
            (None, Some(c)) => Some((c, Via::Claimed)),
            _ => None,
        }
    }
}

/// Why a session claim was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimRefusal {
    /// The user linked the PR; `same_tag` when the link is to the claimant.
    Linked { same_tag: bool },
    /// The user removed a session's claim.
    Withdrawn,
    /// Another focus holds a claim.
    ClaimedByOther,
}

/// `owner/name#number`, lowercased.
pub fn key_string(repo: &str, number: u64) -> String {
    format!("{}#{number}", repo.to_ascii_lowercase())
}

/// Links and told records. Cheap to share behind an `Arc`.
pub struct AuthoredPrStore {
    path: Option<PathBuf>,
    entries: Mutex<BTreeMap<String, Entry>>,
}

impl AuthoredPrStore {
    /// A store that is never written to disk.
    pub fn in_memory() -> Self {
        AuthoredPrStore {
            path: None,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// The store under `state_root`. A missing file starts empty; a corrupt
    /// one starts empty too and logs the error class only.
    pub fn open(state_root: &std::path::Path) -> Self {
        let path = state_root.join("authored-pr-links.json");
        let (entries, _) = load_json_checked::<BTreeMap<String, Entry>>(&path);
        AuthoredPrStore {
            path: Some(path),
            entries: Mutex::new(entries),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist(&self, entries: &mut BTreeMap<String, Entry>) {
        entries.retain(|_, e| {
            e.link.is_some() || e.told.is_some() || e.claim.is_some() || e.withdrawn.is_some()
        });
        if entries.len() > MAX_ENTRIES {
            let mut by_age: Vec<(DateTime<Utc>, String)> = entries
                .iter()
                .map(|(k, e)| (e.newest().unwrap_or(DateTime::<Utc>::MIN_UTC), k.clone()))
                .collect();
            by_age.sort();
            for (_, k) in by_age.into_iter().take(entries.len() - MAX_ENTRIES) {
                entries.remove(&k);
            }
        }
        if let Some(path) = &self.path {
            if write_private(path, entries).is_err() {
                tracing::warn!("authored-pr links could not be written");
            }
        }
    }

    /// Forget the entries of excluded owners (on load), and write the file
    /// at once so their names do not stay on disk. Returns how many.
    pub fn forget_excluded(&self, excluded: &super::exclude::ExcludedOrgs) -> usize {
        let mut g = self.lock();
        let before = g.len();
        g.retain(|k, _| !excluded.covers_key(k));
        let gone = before - g.len();
        if gone > 0 {
            self.persist(&mut g);
        }
        gone
    }

    pub fn get(&self, key: &str) -> Option<Entry> {
        self.lock().get(key).cloned()
    }

    /// The user's link. It replaces any session claim and clears a
    /// withdrawal: the user always wins.
    pub fn link(&self, key: &str, tag: &str, now: DateTime<Utc>) {
        let mut g = self.lock();
        let e = g.entry(key.to_owned()).or_default();
        e.link = Some(LinkRecord {
            tag: tag.to_owned(),
            at: now,
        });
        e.claim = None;
        e.withdrawn = None;
        self.persist(&mut g);
    }

    /// The user's unlink: remove the link, or a session's claim (then
    /// `withdrawn` records whose it was, so a session cannot undo it). `true`
    /// when a link or a claim was removed.
    pub fn unlink(&self, key: &str, now: DateTime<Utc>) -> bool {
        let mut g = self.lock();
        let Some(e) = g.get_mut(key) else {
            return false;
        };
        let had_link = e.link.take().is_some();
        let claim = e.claim.take();
        if let Some(c) = &claim {
            e.withdrawn = Some(LinkRecord {
                tag: c.tag.clone(),
                at: now,
            });
        }
        let had = had_link || claim.is_some();
        if had {
            self.persist(&mut g);
        }
        had
    }

    /// Record a session's claim for `tag`, atomically. `replaceable` is the
    /// tag of a claim held by a closed focus that may be replaced.
    /// `Ok(true)` when written, `Ok(false)` when `tag` already holds it.
    pub fn claim(
        &self,
        key: &str,
        tag: &str,
        now: DateTime<Utc>,
        replaceable: Option<&str>,
    ) -> Result<bool, ClaimRefusal> {
        let mut g = self.lock();
        let e = g.entry(key.to_owned()).or_default();
        let refusal = if let Some(l) = &e.link {
            Some(ClaimRefusal::Linked {
                same_tag: l.tag == tag,
            })
        } else if e.withdrawn.is_some() {
            Some(ClaimRefusal::Withdrawn)
        } else {
            None
        };
        let result = match (refusal, &e.claim) {
            (Some(r), _) => Err(r),
            (None, Some(c)) if c.tag == tag => Ok(false),
            (None, Some(c)) if Some(c.tag.as_str()) != replaceable => {
                Err(ClaimRefusal::ClaimedByOther)
            }
            _ => {
                e.claim = Some(LinkRecord {
                    tag: tag.to_owned(),
                    at: now,
                });
                Ok(true)
            }
        };
        if matches!(result, Ok(true)) {
            self.persist(&mut g);
        } else if g.get(key).is_some_and(|e| *e == Entry::default()) {
            g.remove(key);
        }
        result
    }

    /// Release `tag`'s own claim. `Ok(true)` when removed, `Ok(false)` when
    /// there was none, `Err` when another tag holds it (nothing changes).
    pub fn release_claim(&self, key: &str, tag: &str) -> Result<bool, ()> {
        let mut g = self.lock();
        let Some(e) = g.get_mut(key) else {
            return Ok(false);
        };
        match &e.claim {
            None => Ok(false),
            Some(c) if c.tag == tag => {
                e.claim = None;
                self.persist(&mut g);
                Ok(true)
            }
            Some(_) => Err(()),
        }
    }

    pub fn told(&self, key: &str, tag: &str, now: DateTime<Utc>, attention_key: &str) {
        let mut g = self.lock();
        g.entry(key.to_owned()).or_default().told = Some(ToldRecord {
            tag: tag.to_owned(),
            at: now,
            attention_key: attention_key.to_owned(),
        });
        self.persist(&mut g);
    }

    /// Drop the entries of PRs that ended (`ended`), and entries older than
    /// 30 days whose PR is no longer listed (`listed` says whether it is).
    pub fn prune(
        &self,
        now: DateTime<Utc>,
        ended: impl Fn(&str) -> bool,
        listed: impl Fn(&str) -> bool,
    ) {
        let mut g = self.lock();
        let before = g.len();
        g.retain(|k, e| {
            if ended(k) {
                return false;
            }
            let stale = e
                .newest()
                .is_none_or(|t| now - t > Duration::days(MAX_AGE_DAYS));
            !(stale && !listed(k))
        });
        if g.len() != before {
            self.persist(&mut g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn a_link_and_a_told_record_survive_a_reload_and_hold_only_their_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        let k = key_string("Carefeed/App", 7);
        assert_eq!(k, "carefeed/app#7");
        store.link(&k, "cody", t(0));
        store.told(&k, "cody", t(5), "abc");
        drop(store);
        let again = AuthoredPrStore::open(dir.path());
        let e = again.get(&k).unwrap();
        assert_eq!(e.link.unwrap().tag, "cody");
        assert_eq!(e.told.unwrap().attention_key, "abc");

        let raw: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("authored-pr-links.json")).unwrap(),
        )
        .unwrap();
        let entry = raw[&k].as_object().unwrap();
        let mut keys: Vec<&str> = entry.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["link", "told"]);
        let mut link_keys: Vec<&str> = entry["link"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        link_keys.sort_unstable();
        assert_eq!(link_keys, ["at", "tag"]);
        let mut told_keys: Vec<&str> = entry["told"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        told_keys.sort_unstable();
        assert_eq!(told_keys, ["at", "attention_key", "tag"]);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("authored-pr-links.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn unlink_removes_only_the_link_and_a_corrupt_file_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        store.link("o/n#1", "a", t(0));
        store.told("o/n#1", "a", t(1), "k");
        assert!(store.unlink("o/n#1", t(2)));
        assert!(!store.unlink("o/n#1", t(3)));
        let e = store.get("o/n#1").unwrap();
        assert!(e.link.is_none() && e.told.is_some());
        std::fs::write(dir.path().join("authored-pr-links.json"), "{not json").unwrap();
        let bad = AuthoredPrStore::open(dir.path());
        assert!(bad.get("o/n#1").is_none());
    }

    #[test]
    fn ended_prs_and_stale_unlisted_entries_are_dropped_and_there_are_at_most_500() {
        let store = AuthoredPrStore::in_memory();
        store.link("o/n#1", "a", t(0));
        store.link("o/n#2", "a", t(0));
        store.link("o/n#3", "a", t(0));
        let later = t(31 * 24 * 3600);
        store.prune(later, |k| k == "o/n#1", |k| k == "o/n#3");
        assert!(store.get("o/n#1").is_none(), "ended");
        assert!(store.get("o/n#2").is_none(), "stale and unlisted");
        assert!(store.get("o/n#3").is_some(), "stale but still listed");

        for i in 0..520 {
            store.link(&format!("o/n#{}", 1000 + i), "a", t(i));
        }
        assert!(store.lock().len() <= MAX_ENTRIES);
        assert!(store.get("o/n#1000").is_none(), "the oldest went first");
        assert!(store.get("o/n#1519").is_some());
    }
}
