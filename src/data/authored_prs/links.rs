//! What the user decided about a PR, kept across restarts: which focus it is
//! linked to (a picker choice) and which focus was last told about it.
//!
//! Persisted at `<state_root>/authored-pr-links.json`, mode 0600, keyed by
//! lowercased `owner/name#number`. An entry holds a link `{tag, at}`, a
//! session claim `claim {tag, at}` (a focus said it opened the PR with
//! `nostromo.claim_pr`), `withdrawn {tag, at}` (the user removed a session's
//! claim; sessions may not claim the PR again) and a told record
//! `{tag, at, attention_key, source?}`, a ready-to-merge record
//! `ready_told {tag, head, at}` (kept apart from the told record), and an acknowledgement
//! `acked {at, by, tag?, head?}` (who dealt with the PR's comments and threads
//! and when: the operator, or a focus by tag; the head is the PR's head SHA at
//! the time) and **nothing else**: no title, branch, check or comment data
//! (SP5), never comment text. Entries end when the PR is seen merged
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
    /// What wrote the record. Absent on a record from before acknowledgements
    /// existed (its source cannot be known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ToldSource>,
}

/// What wrote a told record: the operator's Tell click, or auto-tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToldSource {
    Click,
    Auto,
    /// A value a newer daemon wrote that this one does not know: read as an
    /// auto-tell (not an acknowledgement), so the file still loads.
    #[serde(other)]
    Unknown,
}

/// Who acknowledged a PR's comments and threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AckBy {
    Operator,
    Focus,
    /// A value a newer daemon wrote that this one does not know: the record
    /// counts as no acknowledgement, so the file still loads.
    #[serde(other)]
    Unknown,
}

/// The one acknowledgement of a PR: who, when, and the head at the time (the
/// audit of who acknowledged what; never any text).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckRecord {
    pub at: DateTime<Utc>,
    pub by: AckBy,
    /// The focus tag, only for `by: focus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// The engine's full head SHA at the time, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// A PR's owner was told it is ready to merge at `head` (the full oid).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyTold {
    pub tag: String,
    pub head: String,
    pub at: DateTime<Utc>,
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
    /// The acknowledgement of the PR's comments and threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acked: Option<AckRecord>,
    /// The head its owner was told is ready to merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_told: Option<ReadyTold>,
}

impl Entry {
    /// The acknowledgement in force: none when the record is one this daemon
    /// cannot read (an `Unknown` writer).
    pub fn ack(&self) -> Option<&AckRecord> {
        self.acked.as_ref().filter(|a| a.by != AckBy::Unknown)
    }

    fn newest(&self) -> Option<DateTime<Utc>> {
        [&self.link, &self.claim, &self.withdrawn]
            .into_iter()
            .flatten()
            .map(|l| l.at)
            .chain(self.told.as_ref().map(|t| t.at))
            .chain(self.acked.as_ref().map(|a| a.at))
            .chain(self.ready_told.as_ref().map(|r| r.at))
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

/// The acknowledgement could not be written to the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotSaved;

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
        let (mut entries, _) = load_json_checked::<BTreeMap<String, Entry>>(&path);
        upgrade_told_records(&mut entries);
        AuthoredPrStore {
            path: Some(path),
            entries: Mutex::new(entries),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write the file; `false` when it could not be written (the in-memory
    /// entries are kept either way, so the list keeps working).
    fn persist(&self, entries: &mut BTreeMap<String, Entry>) -> bool {
        entries.retain(|_, e| {
            e.link.is_some()
                || e.told.is_some()
                || e.claim.is_some()
                || e.withdrawn.is_some()
                || e.acked.is_some()
                || e.ready_told.is_some()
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
                return false;
            }
        }
        true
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
        // A refusal needs an existing entry, so nothing empty is left behind.
        if matches!(result, Ok(true)) {
            self.persist(&mut g);
        }
        result
    }

    /// Release `tag`'s own claim. `Ok(true)` when removed, `Ok(false)` when
    /// there was none, `Err(ClaimedByOther)` when another tag holds it (nothing changes).
    pub fn release_claim(&self, key: &str, tag: &str) -> Result<bool, ClaimRefusal> {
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
            Some(_) => Err(ClaimRefusal::ClaimedByOther),
        }
    }

    /// A told record from `source`. It acknowledges nothing: see
    /// [`Self::told_by_operator`] for the click, which does.
    pub fn told(
        &self,
        key: &str,
        tag: &str,
        now: DateTime<Utc>,
        attention_key: &str,
        source: ToldSource,
    ) {
        let mut g = self.lock();
        set_told(
            g.entry(key.to_owned()).or_default(),
            tag,
            now,
            attention_key,
            source,
        );
        self.persist(&mut g);
    }

    /// `tag` was told the PR is ready to merge at `head`. It touches nothing
    /// else: not the told record, not the acknowledgement.
    pub fn ready_told(&self, key: &str, tag: &str, head: &str, now: DateTime<Utc>) {
        let mut g = self.lock();
        g.entry(key.to_owned()).or_default().ready_told = Some(ReadyTold {
            tag: tag.to_owned(),
            head: head.to_owned(),
            at: now,
        });
        self.persist(&mut g);
    }

    /// The operator's Tell click: the told record (`source: click`, at `now`)
    /// and the acknowledgement (`by: operator`, at `acked_at`: what the daemon
    /// had read, never later than `now`) in one write.
    pub fn told_by_operator(
        &self,
        key: &str,
        tag: &str,
        now: DateTime<Utc>,
        attention_key: &str,
        acked_at: DateTime<Utc>,
        head: Option<&str>,
    ) {
        let mut g = self.lock();
        let e = g.entry(key.to_owned()).or_default();
        set_told(e, tag, now, attention_key, ToldSource::Click);
        set_acked(e, AckBy::Operator, None, acked_at, head);
        self.persist(&mut g);
    }

    /// Acknowledge the PR's comments and threads at `at`. It never moves
    /// backwards: an acknowledgement at or after `at` stays as it is, whole.
    /// `Ok(true)` when the acknowledgement was written, `Ok(false)` when an
    /// existing one already covers `at`. When the file cannot be written the
    /// in-memory record is rolled back (`Err(NotSaved)`), so the row and the
    /// file agree.
    pub fn acknowledge(
        &self,
        key: &str,
        by: AckBy,
        tag: Option<&str>,
        at: DateTime<Utc>,
        head: Option<&str>,
    ) -> Result<bool, NotSaved> {
        let mut g = self.lock();
        let before = g.get(key).cloned();
        let e = g.entry(key.to_owned()).or_default();
        if !set_acked(e, by, tag, at, head) {
            if before.is_none() {
                g.remove(key);
            }
            return Ok(false);
        }
        if self.persist(&mut g) {
            return Ok(true);
        }
        match before {
            Some(old) => g.insert(key.to_owned(), old),
            None => g.remove(key),
        };
        Err(NotSaved)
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

fn set_told(e: &mut Entry, tag: &str, now: DateTime<Utc>, attention_key: &str, source: ToldSource) {
    e.told = Some(ToldRecord {
        tag: tag.to_owned(),
        at: now,
        attention_key: attention_key.to_owned(),
        source: Some(source),
    });
}

/// Record the acknowledgement unless an existing one is at or after `at`:
/// then it stays whole (`by`, `tag` and `head` included), so the record always
/// describes one acknowledgement. `true` when written.
fn set_acked(
    e: &mut Entry,
    by: AckBy,
    tag: Option<&str>,
    at: DateTime<Utc>,
    head: Option<&str>,
) -> bool {
    if e.ack().is_some_and(|a| a.at >= at) {
        return false;
    }
    e.acked = Some(AckRecord {
        at,
        by,
        tag: (by == AckBy::Focus).then(|| tag.unwrap_or_default().to_owned()),
        head: head.map(str::to_owned),
    });
    true
}

/// A told record written before acknowledgements existed (`source` absent)
/// counts as an acknowledgement by the operator at its time, once: its source
/// cannot be known. In memory only; the next write persists it. Idempotent:
/// the record keeps `source: None`, and a second run finds `acked.at >= told.at`.
fn upgrade_told_records(entries: &mut BTreeMap<String, Entry>) {
    for e in entries.values_mut() {
        let Some(told) = e.told.as_ref().filter(|t| t.source.is_none()) else {
            continue;
        };
        if e.ack().is_some_and(|a| a.at >= told.at) {
            continue;
        }
        e.acked = Some(AckRecord {
            at: told.at,
            by: AckBy::Operator,
            tag: None,
            head: None,
        });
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
        store.told(&k, "cody", t(5), "abc", ToldSource::Click);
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
        assert_eq!(told_keys, ["at", "attention_key", "source", "tag"]);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("authored-pr-links.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_ready_told_record_survives_a_reload_and_later_writes_and_touches_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        let head = "a".repeat(40);
        // An entry that holds nothing else is kept.
        store.ready_told("o/n#1", "cody", &head, t(5));
        store.link("o/n#2", "a", t(6));
        drop(store);

        let again = AuthoredPrStore::open(dir.path());
        let e = again.get("o/n#1").expect("kept");
        let record = e.ready_told.expect("ready_told");
        assert_eq!(
            (record.tag.as_str(), record.head.as_str(), record.at),
            ("cody", head.as_str(), t(5))
        );
        assert!(e.told.is_none() && e.acked.is_none() && e.link.is_none());

        // Another record on the same PR is left as it was.
        again.told("o/n#1", "cody", t(7), "k", ToldSource::Auto);
        again.ready_told("o/n#1", "cody", &"b".repeat(40), t(8));
        let e = again.get("o/n#1").unwrap();
        assert_eq!(e.told.unwrap().attention_key, "k");
        assert_eq!(e.ready_told.unwrap().head, "b".repeat(40));
    }

    #[test]
    fn unlink_removes_only_the_link_and_a_corrupt_file_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        store.link("o/n#1", "a", t(0));
        store.told("o/n#1", "a", t(1), "k", ToldSource::Click);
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

    // ── a session's claim (nostromo.claim_pr) ─────────────────────────────

    const DAY: i64 = 24 * 3600;

    fn raw_file(dir: &std::path::Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join("authored-pr-links.json")).unwrap())
            .unwrap()
    }

    fn keys_of(v: &serde_json::Value) -> Vec<&str> {
        let mut k: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        k.sort_unstable();
        k
    }

    #[test]
    fn a_claim_survives_a_reload_and_the_file_holds_only_claim_tag_and_at_at_mode_0600() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        assert_eq!(store.claim("o/n#1", "cody", t(0), None), Ok(true));
        drop(store);

        let again = AuthoredPrStore::open(dir.path());
        let e = again.get("o/n#1").unwrap();
        assert_eq!(
            e.claim,
            Some(LinkRecord {
                tag: "cody".into(),
                at: t(0)
            })
        );
        assert!(e.link.is_none() && e.told.is_none() && e.withdrawn.is_none());

        let raw = raw_file(dir.path());
        assert_eq!(keys_of(&raw["o/n#1"]), ["claim"]);
        assert_eq!(keys_of(&raw["o/n#1"]["claim"]), ["at", "tag"]);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("authored-pr-links.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_file_written_before_claims_existed_reads_with_no_claim_and_is_written_back_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let old = r#"{
            "o/n#1": {
                "link": {"tag": "alpha", "at": "2027-01-15T08:00:00Z"},
                "told": {"tag": "alpha", "at": "2027-01-15T09:00:00Z", "attention_key": "k"}
            }
        }"#;
        std::fs::write(dir.path().join("authored-pr-links.json"), old).unwrap();
        let store = AuthoredPrStore::open(dir.path());
        let e = store.get("o/n#1").unwrap();
        assert_eq!(e.link.as_ref().unwrap().tag, "alpha");
        assert!(e.told.is_some());
        assert!(e.claim.is_none() && e.withdrawn.is_none());

        // Any write persists every entry again.
        store.told("o/n#2", "beta", t(0), "x", ToldSource::Click);
        let raw = raw_file(dir.path());
        let before: serde_json::Value = serde_json::from_str(old).unwrap();
        // The upgrade turns the pre-claims told record into an acknowledgement by
        // the operator at its time: `acked` is the one new key, and nothing else
        // on the entry changed (the told record keeps no `source`).
        let mut expected = before["o/n#1"].clone();
        expected["acked"] = serde_json::json!({"at": "2027-01-15T09:00:00Z", "by": "operator"});
        assert_eq!(raw["o/n#1"], expected, "exactly one new key, `acked`");
    }

    #[test]
    fn the_users_link_replaces_a_claim_and_clears_a_withdrawal() {
        let store = AuthoredPrStore::in_memory();
        assert_eq!(store.claim("o/n#1", "a", t(0), None), Ok(true));
        store.link("o/n#1", "b", t(1));
        let e = store.get("o/n#1").unwrap();
        assert_eq!(e.link.as_ref().unwrap().tag, "b");
        assert!(e.claim.is_none() && e.withdrawn.is_none());

        // A withdrawal: the user unlinked a claim, then links the PR.
        assert_eq!(store.claim("o/n#2", "a", t(0), None), Ok(true));
        assert!(store.unlink("o/n#2", t(1)));
        assert!(store.get("o/n#2").unwrap().withdrawn.is_some());
        store.link("o/n#2", "a", t(2));
        let e = store.get("o/n#2").unwrap();
        assert_eq!(e.link.as_ref().unwrap().tag, "a");
        assert!(e.claim.is_none() && e.withdrawn.is_none());
    }

    #[test]
    fn unlinking_a_claim_removes_it_and_records_whose_it_was_as_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        assert_eq!(store.claim("o/n#1", "cody", t(0), None), Ok(true));
        assert!(store.unlink("o/n#1", t(5)), "something was removed");
        let e = store.get("o/n#1").unwrap();
        assert!(e.claim.is_none() && e.link.is_none());
        assert_eq!(
            e.withdrawn,
            Some(LinkRecord {
                tag: "cody".into(),
                at: t(5)
            })
        );
        // And it is on disk.
        assert_eq!(
            AuthoredPrStore::open(dir.path())
                .get("o/n#1")
                .unwrap()
                .withdrawn
                .unwrap()
                .tag,
            "cody"
        );
        assert!(!store.unlink("o/n#1", t(6)), "nothing left to remove");
    }

    #[test]
    fn an_entry_holding_only_a_withdrawal_survives_every_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        assert_eq!(store.claim("o/n#1", "cody", t(0), None), Ok(true));
        assert!(store.unlink("o/n#1", t(1)));
        store.told("o/n#2", "x", t(2), "k", ToldSource::Click);
        assert!(store.get("o/n#1").unwrap().withdrawn.is_some());
        let raw = raw_file(dir.path());
        assert_eq!(keys_of(&raw["o/n#1"]), ["withdrawn"]);
        assert_eq!(keys_of(&raw["o/n#1"]["withdrawn"]), ["at", "tag"]);
    }

    #[test]
    fn a_claim_is_refused_when_the_user_linked_withdrew_or_another_focus_claimed_and_nothing_changes(
    ) {
        let store = AuthoredPrStore::in_memory();
        store.link("o/n#1", "a", t(0));
        assert_eq!(
            store.claim("o/n#1", "a", t(1), None),
            Err(ClaimRefusal::Linked { same_tag: true })
        );
        assert_eq!(
            store.claim("o/n#1", "b", t(1), None),
            Err(ClaimRefusal::Linked { same_tag: false })
        );
        assert!(store.get("o/n#1").unwrap().claim.is_none());

        assert_eq!(store.claim("o/n#2", "a", t(0), None), Ok(true));
        assert!(store.unlink("o/n#2", t(1)));
        for tag in ["a", "b"] {
            assert_eq!(
                store.claim("o/n#2", tag, t(2), None),
                Err(ClaimRefusal::Withdrawn),
                "{tag}"
            );
        }
        assert!(store.get("o/n#2").unwrap().claim.is_none());

        assert_eq!(store.claim("o/n#3", "a", t(0), None), Ok(true));
        let before = store.get("o/n#3").unwrap();
        assert_eq!(
            store.claim("o/n#3", "b", t(9), None),
            Err(ClaimRefusal::ClaimedByOther)
        );
        assert_eq!(store.get("o/n#3").unwrap(), before);
    }

    #[test]
    fn only_the_replaceable_tags_claim_can_be_replaced() {
        let store = AuthoredPrStore::in_memory();
        assert_eq!(store.claim("o/n#1", "gone", t(0), None), Ok(true));
        assert_eq!(
            store.claim("o/n#1", "b", t(1), Some("someone-else")),
            Err(ClaimRefusal::ClaimedByOther),
            "a replaceable tag that does not hold it changes nothing"
        );
        assert_eq!(store.get("o/n#1").unwrap().claim.unwrap().tag, "gone");

        assert_eq!(store.claim("o/n#1", "b", t(2), Some("gone")), Ok(true));
        let c = store.get("o/n#1").unwrap().claim.unwrap();
        assert_eq!((c.tag.as_str(), c.at), ("b", t(2)));

        // `gone` no longer holds it, so naming it again replaces nothing.
        assert_eq!(
            store.claim("o/n#1", "c", t(3), Some("gone")),
            Err(ClaimRefusal::ClaimedByOther)
        );
        assert_eq!(store.get("o/n#1").unwrap().claim.unwrap().tag, "b");
    }

    #[test]
    fn claiming_again_for_the_same_tag_writes_nothing_and_keeps_the_first_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        assert_eq!(store.claim("o/n#1", "a", t(0), None), Ok(true));
        assert_eq!(store.claim("o/n#1", "a", t(100), None), Ok(false));
        assert_eq!(store.get("o/n#1").unwrap().claim.unwrap().at, t(0));
        assert_eq!(
            AuthoredPrStore::open(dir.path())
                .get("o/n#1")
                .unwrap()
                .claim
                .unwrap()
                .at,
            t(0)
        );
    }

    #[test]
    fn a_session_releases_only_its_own_claim() {
        let store = AuthoredPrStore::in_memory();
        assert_eq!(store.release_claim("o/n#9", "a"), Ok(false), "no entry");
        assert_eq!(store.lock().len(), 0, "and none was made");

        assert_eq!(store.claim("o/n#1", "a", t(0), None), Ok(true));
        let before = store.get("o/n#1").unwrap();
        assert_eq!(
            store.release_claim("o/n#1", "b"),
            Err(ClaimRefusal::ClaimedByOther)
        );
        assert_eq!(store.get("o/n#1").unwrap(), before, "nothing changed");

        assert_eq!(store.release_claim("o/n#1", "a"), Ok(true));
        assert!(store.get("o/n#1").is_none(), "nothing left to remember");
        assert_eq!(store.release_claim("o/n#1", "a"), Ok(false));

        // Releasing is not the user's unlink: no withdrawal is recorded, so
        // the session may claim again.
        assert_eq!(store.claim("o/n#1", "a", t(5), None), Ok(true));
    }

    #[test]
    fn a_release_or_an_unlink_or_a_refusal_never_leaves_an_empty_entry() {
        let store = AuthoredPrStore::in_memory();
        assert_eq!(store.release_claim("o/n#1", "a"), Ok(false));
        assert!(!store.unlink("o/n#2", t(0)));
        store.link("o/n#3", "a", t(0));
        assert!(store.claim("o/n#3", "b", t(1), None).is_err());
        assert_eq!(store.lock().keys().collect::<Vec<_>>(), ["o/n#3"]);
        assert!(store.get("o/n#1").is_none() && store.get("o/n#2").is_none());
    }

    #[test]
    fn a_claim_only_entry_is_dropped_when_its_pr_ended() {
        let store = AuthoredPrStore::in_memory();
        assert_eq!(store.claim("o/n#1", "a", t(0), None), Ok(true));
        assert_eq!(store.claim("o/n#2", "a", t(0), None), Ok(true));
        store.prune(t(60), |k| k == "o/n#1", |_| true);
        assert!(store.get("o/n#1").is_none(), "ended");
        assert!(store.get("o/n#2").is_some(), "still open");
    }

    #[test]
    fn a_claims_time_counts_as_the_entrys_newest_for_going_stale() {
        let store = AuthoredPrStore::in_memory();
        // A claim made 31 days ago on a PR that is no longer listed: gone.
        assert_eq!(store.claim("o/n#1", "a", t(0), None), Ok(true));
        // The same age on a PR still listed: kept.
        assert_eq!(store.claim("o/n#2", "a", t(0), None), Ok(true));
        // An old told record beside a recent claim: the claim keeps it.
        store.told("o/n#3", "a", t(0), "k", ToldSource::Click);
        assert_eq!(store.claim("o/n#3", "a", t(25 * DAY), None), Ok(true));

        store.prune(t(31 * DAY), |_| false, |k| k == "o/n#2");
        assert!(store.get("o/n#1").is_none(), "stale and unlisted");
        assert!(store.get("o/n#2").is_some(), "stale but still listed");
        assert!(store.get("o/n#3").is_some(), "the claim is 6 days old");
    }

    // ── acknowledgements ──────────────────────────────────────────────────

    #[test]
    fn an_acknowledgement_survives_a_reload_and_holds_only_who_when_and_head() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        store
            .acknowledge("o/n#1", AckBy::Focus, Some("cody"), t(3), Some("abc123"))
            .unwrap();
        store
            .acknowledge("o/n#2", AckBy::Operator, None, t(4), None)
            .unwrap();
        drop(store);

        let again = AuthoredPrStore::open(dir.path());
        assert_eq!(
            again.get("o/n#1").unwrap().acked,
            Some(AckRecord {
                at: t(3),
                by: AckBy::Focus,
                tag: Some("cody".into()),
                head: Some("abc123".into())
            })
        );
        let raw = raw_file(dir.path());
        assert_eq!(keys_of(&raw["o/n#1"]), ["acked"]);
        assert_eq!(keys_of(&raw["o/n#1"]["acked"]), ["at", "by", "head", "tag"]);
        assert_eq!(raw["o/n#1"]["acked"]["by"], "focus");
        assert_eq!(keys_of(&raw["o/n#2"]["acked"]), ["at", "by"]);
        assert_eq!(raw["o/n#2"]["acked"]["by"], "operator");
    }

    #[test]
    fn a_tag_is_kept_only_for_a_focus_acknowledgement() {
        let store = AuthoredPrStore::in_memory();
        store
            .acknowledge("o/n#1", AckBy::Operator, Some("cody"), t(1), None)
            .unwrap();
        assert_eq!(store.get("o/n#1").unwrap().acked.unwrap().tag, None);
    }

    #[test]
    fn an_acknowledgement_never_moves_backwards() {
        let store = AuthoredPrStore::in_memory();
        store
            .acknowledge("o/n#1", AckBy::Operator, None, t(10), None)
            .unwrap();
        store
            .acknowledge("o/n#1", AckBy::Focus, Some("cody"), t(5), None)
            .unwrap();
        let a = store.get("o/n#1").unwrap().acked.unwrap();
        assert_eq!(a.at, t(10), "the later time is kept");
        store
            .acknowledge("o/n#1", AckBy::Operator, None, t(20), None)
            .unwrap();
        assert_eq!(store.get("o/n#1").unwrap().acked.unwrap().at, t(20));
    }

    #[test]
    fn the_click_writes_the_told_record_and_the_acknowledgement_together() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        store.told_by_operator("o/n#1", "cody", t(7), "key", t(7), Some("deadbeef"));
        let e = store.get("o/n#1").unwrap();
        let told = e.told.unwrap();
        assert_eq!(told.source, Some(ToldSource::Click));
        assert_eq!(told.at, t(7));
        let acked = e.acked.unwrap();
        assert_eq!((acked.by, acked.at), (AckBy::Operator, t(7)));
        assert_eq!(acked.head.as_deref(), Some("deadbeef"));
        let raw = raw_file(dir.path());
        assert_eq!(keys_of(&raw["o/n#1"]), ["acked", "told"]);
        assert_eq!(raw["o/n#1"]["told"]["source"], "click");
    }

    #[test]
    fn an_auto_told_record_acknowledges_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        store.told("o/n#1", "cody", t(7), "key", ToldSource::Auto);
        drop(store);
        let again = AuthoredPrStore::open(dir.path());
        let e = again.get("o/n#1").unwrap();
        assert_eq!(e.told.unwrap().source, Some(ToldSource::Auto));
        assert!(e.acked.is_none(), "not even after a reload");
        assert_eq!(raw_file(dir.path())["o/n#1"]["told"]["source"], "auto");
    }

    #[test]
    fn a_told_record_from_before_the_upgrade_becomes_an_operator_acknowledgement_once() {
        let dir = tempfile::tempdir().unwrap();
        let old = r#"{
            "o/n#1": {"told": {"tag": "a", "at": "2027-01-15T09:00:00Z", "attention_key": "k"}},
            "o/n#2": {"told": {"tag": "a", "at": "2027-01-15T09:00:00Z", "attention_key": "k", "source": "auto"}},
            "o/n#3": {"told": {"tag": "a", "at": "2027-01-15T09:00:00Z", "attention_key": "k"},
                      "acked": {"at": "2027-01-15T10:00:00Z", "by": "focus", "tag": "a"}}
        }"#;
        let file = dir.path().join("authored-pr-links.json");
        std::fs::write(&file, old).unwrap();
        let store = AuthoredPrStore::open(dir.path());
        let nine = "2027-01-15T09:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let ten = "2027-01-15T10:00:00Z".parse::<DateTime<Utc>>().unwrap();

        let one = store.get("o/n#1").unwrap();
        assert_eq!(
            one.acked,
            Some(AckRecord {
                at: nine,
                by: AckBy::Operator,
                tag: None,
                head: None
            })
        );
        assert_eq!(
            one.told.unwrap().source,
            None,
            "the record itself is untouched"
        );
        assert!(
            store.get("o/n#2").unwrap().acked.is_none(),
            "an auto record is no ack"
        );
        assert_eq!(
            store.get("o/n#3").unwrap().acked.unwrap().at,
            ten,
            "a later acknowledgement stays"
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            old,
            "opening writes nothing"
        );

        // Idempotent: persist, reopen, and the same acknowledgement results.
        store
            .acknowledge("o/n#9", AckBy::Operator, None, t(0), None)
            .unwrap();
        drop(store);
        let again = AuthoredPrStore::open(dir.path());
        assert_eq!(again.get("o/n#1").unwrap().acked.unwrap().at, nine);
        assert!(again.get("o/n#2").unwrap().acked.is_none());
    }

    #[test]
    fn an_acknowledgement_alone_keeps_an_entry_and_is_forgotten_with_an_excluded_owner() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        store
            .acknowledge("acme/app#1", AckBy::Operator, None, t(0), None)
            .unwrap();
        store
            .acknowledge("other/app#1", AckBy::Operator, None, t(0), None)
            .unwrap();
        drop(store);
        let again = AuthoredPrStore::open(dir.path());
        assert!(again.get("acme/app#1").is_some());
        let excluded = super::super::exclude::ExcludedOrgs::new(["acme"]);
        assert_eq!(again.forget_excluded(&excluded), 1);
        assert!(
            !std::fs::read_to_string(dir.path().join("authored-pr-links.json"))
                .unwrap()
                .contains("acme")
        );
    }

    // ── an acknowledgement is one whole record ────────────────────────────

    #[test]
    fn an_existing_acknowledgement_at_or_after_the_new_time_is_kept_whole() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        let first = AckRecord {
            at: t(10),
            by: AckBy::Focus,
            tag: Some("alpha".into()),
            head: Some("aaaa".into()),
        };
        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Focus, Some("alpha"), t(10), Some("aaaa")),
            Ok(true)
        );
        let on_file = std::fs::read(dir.path().join("authored-pr-links.json")).unwrap();

        // Written later, dated earlier: it changes nothing, not even who or
        // which head (the record must not be a mixture of two).
        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Operator, None, t(5), Some("bbbb")),
            Ok(false)
        );
        assert_eq!(store.get("o/n#1").unwrap().acked, Some(first.clone()));
        // The same time is not newer either.
        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Operator, None, t(10), Some("bbbb")),
            Ok(false)
        );
        assert_eq!(store.get("o/n#1").unwrap().acked, Some(first));
        assert_eq!(
            std::fs::read(dir.path().join("authored-pr-links.json")).unwrap(),
            on_file,
            "nothing was written for a call that changed nothing"
        );

        // A newer one replaces it whole: its own who and head, no leftover tag.
        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Operator, None, t(11), Some("cccc")),
            Ok(true)
        );
        assert_eq!(
            store.get("o/n#1").unwrap().acked,
            Some(AckRecord {
                at: t(11),
                by: AckBy::Operator,
                tag: None,
                head: Some("cccc".into())
            })
        );
    }

    // ── a failed write ────────────────────────────────────────────────────

    /// Make every write of the store's file fail: a directory stands where the
    /// file goes (the write renames a temporary file over it).
    fn break_file(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("authored-pr-links.json");
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn an_acknowledgement_that_cannot_be_written_is_rolled_back_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        store.link("o/n#1", "alpha", t(0));
        let saved = std::fs::read(dir.path().join("authored-pr-links.json")).unwrap();
        let before = store.get("o/n#1").unwrap();
        let path = break_file(dir.path());

        // An entry that exists: its other records are untouched.
        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Operator, None, t(3), Some("abc")),
            Err(NotSaved)
        );
        assert_eq!(store.get("o/n#1").unwrap(), before);
        // An entry that does not exist yet is not left behind either.
        assert_eq!(
            store.acknowledge("o/n#2", AckBy::Focus, Some("alpha"), t(3), None),
            Err(NotSaved)
        );
        assert!(store.get("o/n#2").is_none());

        // And what is in memory is what a restart would find on disk.
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, saved).unwrap();
        let again = AuthoredPrStore::open(dir.path());
        assert_eq!(again.get("o/n#1").unwrap(), store.get("o/n#1").unwrap());
        assert!(again.get("o/n#2").is_none());

        // The store is not wedged: with the disk back it writes.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Operator, None, t(3), None),
            Ok(true)
        );
        assert_eq!(
            AuthoredPrStore::open(dir.path())
                .get("o/n#1")
                .unwrap()
                .acked
                .unwrap()
                .at,
            t(3)
        );
    }

    #[test]
    fn a_failed_write_leaves_the_earlier_acknowledgement_standing() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthoredPrStore::open(dir.path());
        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Focus, Some("alpha"), t(1), Some("aaaa")),
            Ok(true)
        );
        let before = store.get("o/n#1").unwrap();
        break_file(dir.path());

        assert_eq!(
            store.acknowledge("o/n#1", AckBy::Operator, None, t(9), Some("bbbb")),
            Err(NotSaved)
        );

        assert_eq!(
            store.get("o/n#1").unwrap(),
            before,
            "the earlier one stands"
        );
    }

    // ── a file written by a newer daemon ──────────────────────────────────

    #[test]
    fn values_this_daemon_does_not_know_still_load_and_acknowledge_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("authored-pr-links.json");
        std::fs::write(
            &file,
            r#"{
            "o/n#1": {"link": {"tag": "a", "at": "2027-01-15T08:00:00Z"},
                      "told": {"tag": "a", "at": "2027-01-15T09:00:00Z", "attention_key": "k", "source": "carrier-pigeon"}},
            "o/n#2": {"link": {"tag": "a", "at": "2027-01-15T08:00:00Z"},
                      "acked": {"at": "2027-01-15T09:00:00Z", "by": "robot", "tag": "x"}},
            "o/n#3": {"told": {"tag": "a", "at": "2027-01-15T09:00:00Z", "attention_key": "k", "source": "click"},
                      "acked": {"at": "2027-01-15T09:00:00Z", "by": "operator"}},
            "o/n#4": {"told": {"tag": "a", "at": "2027-01-15T09:00:00Z", "attention_key": "k"}}
        }"#,
        )
        .unwrap();

        let store = AuthoredPrStore::open(dir.path());

        // The file loaded, and the ordinary records are all there.
        let three = store.get("o/n#3").expect("the other entries are kept");
        assert_eq!(three.ack().unwrap().by, AckBy::Operator);
        assert_eq!(three.told.unwrap().source, Some(ToldSource::Click));
        assert_eq!(store.get("o/n#1").unwrap().link.unwrap().tag, "a");
        assert_eq!(store.get("o/n#2").unwrap().link.unwrap().tag, "a");
        // An old record without a source is still upgraded, once.
        assert_eq!(
            store.get("o/n#4").unwrap().ack().unwrap().by,
            AckBy::Operator
        );
        // An unknown tell source is a tell, and no acknowledgement (not upgraded).
        let one = store.get("o/n#1").unwrap();
        assert_eq!(one.told.as_ref().unwrap().tag, "a");
        assert!(one.ack().is_none(), "{one:?}");
        // An unknown acknowledgement is none.
        assert!(store.get("o/n#2").unwrap().ack().is_none());

        // A real acknowledgement takes the unknown one's place, at any time.
        assert_eq!(
            store.acknowledge("o/n#2", AckBy::Operator, None, t(-1_000_000), None),
            Ok(true)
        );
        assert_eq!(
            store.get("o/n#2").unwrap().ack().unwrap().by,
            AckBy::Operator
        );
        // And the rest of the file survives the write.
        let again = AuthoredPrStore::open(dir.path());
        assert_eq!(
            again.get("o/n#3").unwrap().ack().unwrap().by,
            AckBy::Operator
        );
        assert_eq!(again.get("o/n#1").unwrap().told.unwrap().tag, "a");
    }
}
