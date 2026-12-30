//! The standing permission and its file: `<state_root>/perri-auto.json`, mode
//! 0600, written atomically.
//!
//! One `Mutex`. Every transition checks the state **under the lock**, writes the
//! file, and only then changes memory: a failed write changes nothing. A failed
//! write of a transition that ends the permission (off, a trip, a lapse) must
//! not leave it posting either, so the store also **holds** it: the permission
//! still reads as it was, but no grant is good until a write works
//! ([`AutoStore::retry_held`]). The file, which still says on, is deleted or
//! emptied, so a restart before then loads off.
//!
//! The file is not trusted: one that does not hold a complete armed record
//! loads **off**. Whether it is due or lapsed is computed from the clock at each
//! read, so a timer that runs late never extends it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::policy::Permission;
use super::{scope_digest, AutoStatus, By, ByKind, Clock, Lapse, Trip, AUTO_RULES_VERSION};
use crate::data::perri_decisions::{random_id, valid_id};
use crate::mother::origin::write_private;

/// The file's name under the state root.
pub const FILE_NAME: &str = "perri-auto.json";
/// A person must keep it on this long after the last arm or keep-on.
pub const RECONFIRM_AFTER_MS: i64 = 7 * 24 * 3600 * 1000;
/// And it lapses this long after that.
pub const LAPSE_GRACE_MS: i64 = 72 * 3600 * 1000;
/// This many consecutive auto posts that end not posted trip it.
pub const MAX_FAILURES: u32 = 3;

/// The permission while it is given.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Armed {
    grant_id: String,
    /// The grants before a keep-on of this same arming: a post under one still
    /// counts for it. None of them is good for a new post.
    #[serde(default)]
    earlier_grants: Vec<String>,
    armed_by: By,
    armed_at_ms: i64,
    confirmed_at_ms: i64,
    login: String,
    rules_version: u32,
    scope_digest: String,
}

impl Armed {
    fn complete(&self) -> bool {
        valid_id(&self.grant_id)
            && matches!(self.armed_by.kind, ByKind::Mac | ByKind::Device)
            && self.armed_at_ms > 0
            && self.confirmed_at_ms >= self.armed_at_ms
            && !self.login.is_empty()
            && self.scope_digest == scope_digest(self.rules_version)
    }

    fn due_at(&self) -> i64 {
        self.confirmed_at_ms.saturating_add(RECONFIRM_AFTER_MS)
    }

    fn lapses_at(&self) -> i64 {
        self.due_at().saturating_add(LAPSE_GRACE_MS)
    }

    fn is_ours(&self, grant_id: &str) -> bool {
        self.grant_id == grant_id || self.earlier_grants.iter().any(|g| g == grant_id)
    }
}

/// How the last arming ended.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Ended {
    by: By,
    at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trip: Option<Trip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lapse: Option<Lapse>,
    armed_by: By,
    armed_at_ms: i64,
    confirmed_at_ms: i64,
    /// Its grants: a post under one that is recorded late still counts for it.
    #[serde(default)]
    grants: Vec<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    armed: Option<Armed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<Ended>,
    #[serde(default)]
    posts_since_armed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_post_at_ms: Option<i64>,
    #[serde(default)]
    consecutive_failures: u32,
    /// The rules version last turned on **at this Mac**.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    configured_rules_version: Option<u32>,
}

impl Record {
    fn is_ours(&self, grant_id: &str) -> bool {
        match (&self.armed, &self.ended) {
            (Some(a), _) => a.is_ours(grant_id),
            (None, Some(e)) => e.grants.iter().any(|g| g == grant_id),
            (None, None) => false,
        }
    }
}

/// Why a transition changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// A device's first arm: these rules were never turned on at this Mac.
    NotConfiguredAtMac,
    /// A keep-on of a permission that is not on.
    NotArmed,
    SaveFailed,
}

/// A transition that ended the permission, or found nothing to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Ended,
    /// It was not on (off is idempotent).
    AlreadyEnded,
}

/// What one auto outcome did to the permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A review was posted.
    Posted,
    /// Not posted, for a reason that counts toward [`MAX_FAILURES`].
    Failed,
}

/// Everything about the permission a reader may want, at one moment.
#[derive(Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub status: AutoStatus,
    pub trip: Option<Trip>,
    pub lapse: Option<Lapse>,
    pub armed_at_ms: Option<i64>,
    pub confirmed_at_ms: Option<i64>,
    pub reconfirm_due_at_ms: Option<i64>,
    pub lapses_at_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    pub armed_by: Option<By>,
    pub ended_by: Option<By>,
    pub posts_since_armed: u32,
    pub last_post_at_ms: Option<i64>,
    pub configured_at_mac: bool,
}

struct Inner {
    record: Record,
    /// An ending that could not be written: no grant is good while it is held.
    held: Option<(By, Option<Trip>, Option<Lapse>)>,
}

/// The permission. Share it behind an `Arc`.
pub struct AutoStore {
    path: PathBuf,
    clock: Arc<dyn Clock>,
    rules_version: u32,
    inner: Mutex<Inner>,
    fail_writes: AtomicBool,
}

impl AutoStore {
    /// The store under `state_root`. A missing file, or one that does not hold
    /// a complete record, is off (one warning for the latter).
    pub fn open(state_root: &Path, clock: Arc<dyn Clock>) -> Self {
        Self::open_with_rules(state_root, clock, AUTO_RULES_VERSION)
    }

    /// [`Self::open`] under another rules version (tests of a bump).
    #[doc(hidden)]
    pub fn open_with_rules(state_root: &Path, clock: Arc<dyn Clock>, rules_version: u32) -> Self {
        let path = state_root.join(FILE_NAME);
        AutoStore {
            inner: Mutex::new(Inner {
                record: load(&path),
                held: None,
            }),
            path,
            clock,
            rules_version,
            fail_writes: AtomicBool::new(false),
        }
    }

    pub fn rules_version(&self) -> u32 {
        self.rules_version
    }

    /// Make every later write fail (tests of `save_failed`).
    #[doc(hidden)]
    pub fn fail_writes_for_test(&self, fail: bool) {
        self.fail_writes.store(fail, Ordering::SeqCst);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write `next`, then make it the record; a failed write leaves the record
    /// as it was.
    fn commit(&self, inner: &mut Inner, next: Record) -> Result<(), StoreError> {
        let written = if self.fail_writes.load(Ordering::SeqCst) {
            Err(std::io::Error::other("writes disabled"))
        } else {
            write_private(&self.path, &next)
        };
        if written.is_err() {
            tracing::warn!("perri auto mode could not be saved: nothing changed");
            return Err(StoreError::SaveFailed);
        }
        inner.record = next;
        Ok(())
    }

    // ── reads ─────────────────────────────────────────────────────────────────

    fn status_of(&self, inner: &Inner) -> AutoStatus {
        let now = self.clock.now_ms();
        match (&inner.record.armed, &inner.record.ended) {
            (Some(a), _) if now >= a.lapses_at() => AutoStatus::Lapsed,
            (Some(a), _) if now >= a.due_at() => AutoStatus::ReconfirmDue,
            (Some(_), _) => AutoStatus::On,
            (None, Some(e)) if e.trip.is_some() => AutoStatus::Tripped,
            (None, Some(e)) if e.lapse.is_some() => AutoStatus::Lapsed,
            (None, _) => AutoStatus::Off,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        let status = self.status_of(&inner);
        let r = &inner.record;
        let base = Snapshot {
            status,
            trip: None,
            lapse: None,
            armed_at_ms: None,
            confirmed_at_ms: None,
            reconfirm_due_at_ms: None,
            lapses_at_ms: None,
            ended_at_ms: None,
            armed_by: None,
            ended_by: None,
            posts_since_armed: r.posts_since_armed,
            last_post_at_ms: r.last_post_at_ms,
            configured_at_mac: r.configured_rules_version == Some(self.rules_version),
        };
        match (&r.armed, &r.ended) {
            (Some(a), _) => Snapshot {
                // Past its time but not yet written as ended.
                lapse: (status == AutoStatus::Lapsed).then_some(Lapse::NotReconfirmed),
                armed_at_ms: Some(a.armed_at_ms),
                confirmed_at_ms: Some(a.confirmed_at_ms),
                reconfirm_due_at_ms: Some(a.due_at()),
                lapses_at_ms: Some(a.lapses_at()),
                armed_by: Some(a.armed_by.clone()),
                ..base
            },
            (None, Some(e)) => Snapshot {
                trip: e.trip,
                lapse: e.lapse,
                armed_at_ms: Some(e.armed_at_ms),
                confirmed_at_ms: Some(e.confirmed_at_ms),
                ended_at_ms: Some(e.at_ms),
                armed_by: Some(e.armed_by.clone()),
                ended_by: Some(e.by.clone()),
                ..base
            },
            (None, None) => base,
        }
    }

    /// The permission as [`super::policy::consider`] reads it. Off while an
    /// ending is held.
    pub fn permission(&self) -> Permission {
        let inner = self.lock();
        match (&inner.record.armed, &inner.held) {
            (Some(a), None) => Permission {
                status: self.status_of(&inner),
                armed_at_ms: Some(a.armed_at_ms),
                login: Some(a.login.clone()),
                grant_id: Some(a.grant_id.clone()),
            },
            _ => Permission {
                status: AutoStatus::Off,
                armed_at_ms: None,
                login: None,
                grant_id: None,
            },
        }
    }

    /// Is `grant_id` the current grant of a permission that is on now?
    pub fn grant_is_good(&self, grant_id: &str) -> bool {
        let p = self.permission();
        p.status.is_armed() && p.grant_id.as_deref() == Some(grant_id)
    }

    /// The current grant (for the audit's rows about the permission itself).
    pub fn current_grant(&self) -> Option<String> {
        self.lock()
            .record
            .armed
            .as_ref()
            .map(|a| a.grant_id.clone())
    }

    /// When the state next changes by itself: due, then lapsed.
    pub fn next_deadline_ms(&self) -> Option<i64> {
        let now = self.clock.now_ms();
        let inner = self.lock();
        let a = inner.record.armed.as_ref()?;
        Some(if now < a.due_at() {
            a.due_at()
        } else {
            a.lapses_at()
        })
    }

    // ── transitions ───────────────────────────────────────────────────────────

    /// Turn it on, from any state, under a new grant. `login` is the account
    /// that will post. An arm at the Mac also records that these rules were
    /// agreed to here, which a device's arm needs first.
    pub fn arm(&self, by: By, login: &str) -> Result<String, StoreError> {
        let mut inner = self.lock();
        let at_mac = by.kind == ByKind::Mac;
        if !at_mac && inner.record.configured_rules_version != Some(self.rules_version) {
            return Err(StoreError::NotConfiguredAtMac);
        }
        let now = self.clock.now_ms();
        let grant_id = random_id();
        let next = Record {
            armed: Some(Armed {
                grant_id: grant_id.clone(),
                earlier_grants: Vec::new(),
                armed_by: by,
                armed_at_ms: now,
                confirmed_at_ms: now,
                login: login.to_string(),
                rules_version: self.rules_version,
                scope_digest: scope_digest(self.rules_version),
            }),
            ended: None,
            posts_since_armed: 0,
            last_post_at_ms: inner.record.last_post_at_ms,
            consecutive_failures: 0,
            configured_rules_version: if at_mac {
                Some(self.rules_version)
            } else {
                inner.record.configured_rules_version
            },
        };
        self.commit(&mut inner, next)?;
        inner.held = None;
        Ok(grant_id)
    }

    /// Keep it on: from on or due only, a new grant and a new deadline.
    pub fn reconfirm(&self) -> Result<String, StoreError> {
        let mut inner = self.lock();
        if inner.held.is_some() || !self.status_of(&inner).is_armed() {
            return Err(StoreError::NotArmed);
        }
        let mut next = inner.record.clone();
        let Some(a) = next.armed.as_mut() else {
            return Err(StoreError::NotArmed);
        };
        let grant_id = random_id();
        a.earlier_grants
            .push(std::mem::replace(&mut a.grant_id, grant_id.clone()));
        // Never before the arming, whatever the clock did.
        a.confirmed_at_ms = self.clock.now_ms().max(a.armed_at_ms);
        self.commit(&mut inner, next)?;
        Ok(grant_id)
    }

    /// Turn it off, from any state. When the write fails the grant is held
    /// closed all the same.
    pub fn off(&self, by: By) -> Result<Ending, StoreError> {
        self.end(by, None, None)
    }

    /// It turned itself off.
    pub fn trip(&self, why: Trip) -> Result<Ending, StoreError> {
        let by = By::new(ByKind::Trip, "");
        self.end(by, Some(why), None)
    }

    /// It ended without a person's word.
    pub fn lapse(&self, why: Lapse) -> Result<Ending, StoreError> {
        let by = By::new(ByKind::Lapse, "");
        self.end(by, None, Some(why))
    }

    fn end(&self, by: By, trip: Option<Trip>, lapse: Option<Lapse>) -> Result<Ending, StoreError> {
        let mut inner = self.lock();
        self.end_locked(&mut inner, by, trip, lapse)
    }

    fn end_locked(
        &self,
        inner: &mut Inner,
        by: By,
        trip: Option<Trip>,
        lapse: Option<Lapse>,
    ) -> Result<Ending, StoreError> {
        let mut next = inner.record.clone();
        let Some(a) = next.armed.take() else {
            // Off after a trip or a lapse is a person's word on it: plain off.
            return match next.ended.as_mut() {
                Some(e) if trip.is_none() && lapse.is_none() && e.is_self_ended() => {
                    e.trip = None;
                    e.lapse = None;
                    e.by = by;
                    self.commit(inner, next)?;
                    Ok(Ending::Ended)
                }
                _ => Ok(Ending::AlreadyEnded),
            };
        };
        let mut grants = a.earlier_grants;
        grants.push(a.grant_id);
        next.ended = Some(Ended {
            by: by.clone(),
            at_ms: self.clock.now_ms(),
            trip,
            lapse,
            armed_by: a.armed_by,
            armed_at_ms: a.armed_at_ms,
            confirmed_at_ms: a.confirmed_at_ms,
            grants,
        });
        match self.commit(inner, next) {
            Ok(()) => {
                inner.held = None;
                Ok(Ending::Ended)
            }
            Err(e) => {
                self.clear_file();
                inner.held.get_or_insert((by, trip, lapse));
                Err(e)
            }
        }
    }

    /// Take away the file of a permission that ended and could not be saved: it
    /// still says on. Neither way needs room on the disk; where the directory
    /// and the file are both read-only it stays, and a restart loads it as on.
    fn clear_file(&self) {
        let cleared = match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&self.path)
                .and_then(|f| f.sync_all()),
            _ => Ok(()),
        };
        if cleared.is_err() {
            tracing::warn!("perri auto mode is off, but its file still says on: a restart would turn it on again");
        }
    }

    /// Try again to write an ending that could not be saved. `Some` when it
    /// worked: what ended it.
    pub fn retry_held(&self) -> Option<(By, Option<Trip>, Option<Lapse>)> {
        let mut inner = self.lock();
        let (by, trip, lapse) = inner.held.clone()?;
        self.end_locked(&mut inner, by.clone(), trip, lapse).ok()?;
        Some((by, trip, lapse))
    }

    /// Is `grant_id` one of the latest arming's, the current one or an earlier
    /// one, whether or not that arming has ended?
    pub fn is_ours(&self, grant_id: &str) -> bool {
        self.lock().record.is_ours(grant_id)
    }

    /// Count one auto outcome under `grant_id`. `true` when it was the
    /// [`MAX_FAILURES`]th failure in a row. An outcome of an earlier arming
    /// counts for nothing.
    pub fn count(&self, grant_id: &str, outcome: Outcome) -> bool {
        let mut inner = self.lock();
        if !inner.record.is_ours(grant_id) {
            return false;
        }
        let mut next = inner.record.clone();
        match outcome {
            Outcome::Posted => {
                next.posts_since_armed = next.posts_since_armed.saturating_add(1);
                next.last_post_at_ms = Some(self.clock.now_ms());
                next.consecutive_failures = 0;
            }
            Outcome::Failed => {
                next.consecutive_failures = next.consecutive_failures.saturating_add(1);
            }
        }
        let tripped = next.consecutive_failures >= MAX_FAILURES;
        // A count that cannot be saved still counts for this daemon's life. While
        // an ending is held the record still says on, so it is not written.
        if inner.held.is_some() || self.commit(&mut inner, next.clone()).is_err() {
            inner.record = next;
        }
        outcome == Outcome::Failed && tripped
    }

    /// Start-up: a permission given under another rules version lapses.
    pub fn rules_changed(&self) -> bool {
        self.lock()
            .record
            .armed
            .as_ref()
            .is_some_and(|a| a.rules_version != self.rules_version)
    }

    /// The login it was armed with, while it is armed.
    pub fn armed_login(&self) -> Option<String> {
        self.lock().record.armed.as_ref().map(|a| a.login.clone())
    }
}

impl Ended {
    fn is_self_ended(&self) -> bool {
        self.trip.is_some() || self.lapse.is_some()
    }
}

/// The record at `path`; anything incomplete is off. The bytes are never logged.
fn load(path: &Path) -> Record {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Record::default(),
        Err(_) => {
            tracing::warn!("perri auto mode: its file could not be read; it is off");
            return Record::default();
        }
    };
    match serde_json::from_slice::<Record>(&bytes) {
        Ok(r) if r.armed.as_ref().is_none_or(Armed::complete) => r,
        _ => {
            tracing::warn!("perri auto mode: its file is not a complete record; it is off");
            Record::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;

    const T0: i64 = 1_766_000_000_000;

    struct Fake(AtomicI64);

    impl Clock for Fake {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    impl Fake {
        fn add(&self, ms: i64) {
            self.0.fetch_add(ms, Ordering::SeqCst);
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        clock: Arc<Fake>,
        store: AutoStore,
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(Fake(AtomicI64::new(T0)));
        let store = AutoStore::open(dir.path(), clock.clone());
        Rig { dir, clock, store }
    }

    impl Rig {
        fn reopen(&self) -> AutoStore {
            AutoStore::open(self.dir.path(), self.clock.clone())
        }

        /// The rig in each state the permission can be in.
        fn enter(&self, status: AutoStatus) {
            if status == AutoStatus::Off {
                return;
            }
            self.store.arm(By::mac("desk"), "me").unwrap();
            match status {
                AutoStatus::ReconfirmDue => self.clock.add(RECONFIRM_AFTER_MS),
                AutoStatus::Tripped => {
                    self.store.trip(Trip::GithubRefused).unwrap();
                }
                AutoStatus::Lapsed => {
                    self.store.lapse(Lapse::IdentityChanged).unwrap();
                }
                _ => {}
            }
            assert_eq!(self.store.snapshot().status, status);
        }
    }

    const STATES: [AutoStatus; 5] = [
        AutoStatus::Off,
        AutoStatus::On,
        AutoStatus::ReconfirmDue,
        AutoStatus::Tripped,
        AutoStatus::Lapsed,
    ];

    #[test]
    fn a_new_store_is_off_and_no_grant_is_good() {
        let r = rig();
        let s = r.store.snapshot();
        assert_eq!(s.status, AutoStatus::Off);
        assert!(!s.configured_at_mac);
        assert!(!r.store.grant_is_good("AAAAAAAAAAAAAAAAAAAAAA"));
        assert_eq!(r.store.next_deadline_ms(), None);
    }

    #[test]
    fn arm_works_from_every_state_with_a_new_grant_and_a_clean_slate() {
        for from in STATES {
            let r = rig();
            r.enter(from);
            let old = r.store.current_grant();
            let grant = r.store.arm(By::mac("desk"), "me").unwrap();
            let s = r.store.snapshot();
            assert_eq!(s.status, AutoStatus::On, "from {from:?}");
            assert_eq!(
                (s.trip, s.lapse, s.ended_by, s.posts_since_armed),
                (None, None, None, 0)
            );
            assert_eq!(s.armed_at_ms, s.confirmed_at_ms);
            assert!(s.configured_at_mac);
            assert!(r.store.grant_is_good(&grant));
            assert_ne!(old.as_deref(), Some(grant.as_str()));
            if let Some(old) = old {
                assert!(!r.store.grant_is_good(&old), "the old grant is dead");
            }
        }
    }

    #[test]
    fn a_keep_on_is_only_for_a_permission_that_is_on() {
        for from in STATES {
            let r = rig();
            r.enter(from);
            let before = r.store.snapshot();
            let old = r.store.current_grant();
            let got = r.store.reconfirm();
            if from.is_armed() {
                let grant = got.unwrap();
                let s = r.store.snapshot();
                assert_eq!(s.status, AutoStatus::On);
                assert_eq!(s.armed_at_ms, before.armed_at_ms, "armed_at is kept");
                assert_eq!(s.confirmed_at_ms, Some(r.clock.now_ms()));
                assert!(r.store.grant_is_good(&grant));
                assert!(!r.store.grant_is_good(&old.unwrap()));
            } else {
                assert_eq!(got, Err(StoreError::NotArmed), "from {from:?}");
                assert!(r.store.snapshot() == before);
            }
        }
    }

    #[test]
    fn off_works_from_every_state_and_twice() {
        for from in STATES {
            let r = rig();
            r.enter(from);
            let grant = r.store.current_grant();
            r.store.off(By::device("phone")).unwrap();
            assert_eq!(r.store.snapshot().status, AutoStatus::Off, "from {from:?}");
            assert_eq!(r.store.off(By::device("phone")), Ok(Ending::AlreadyEnded));
            if let Some(g) = grant {
                assert!(!r.store.grant_is_good(&g));
                assert_eq!(r.store.snapshot().ended_by, Some(By::device("phone")));
            }
        }
    }

    #[test]
    fn a_trip_or_a_lapse_ends_only_what_is_on() {
        for from in STATES {
            for trip in [true, false] {
                let r = rig();
                r.enter(from);
                let before = r.store.snapshot();
                let got = if trip {
                    r.store.trip(Trip::OutcomeUnknown)
                } else {
                    r.store.lapse(Lapse::RulesChanged)
                };
                let s = r.store.snapshot();
                if from.is_armed() {
                    assert_eq!(got, Ok(Ending::Ended));
                    assert_eq!(s.trip, trip.then_some(Trip::OutcomeUnknown));
                    assert_eq!(s.lapse, (!trip).then_some(Lapse::RulesChanged));
                    assert_eq!(r.store.current_grant(), None);
                } else {
                    assert_eq!(got, Ok(Ending::AlreadyEnded), "from {from:?}");
                    assert!(s == before);
                }
            }
        }
    }

    #[test]
    fn it_is_due_at_seven_days_and_lapsed_72_hours_later_without_a_timer() {
        let r = rig();
        let grant = r.store.arm(By::mac("desk"), "me").unwrap();
        r.clock.add(RECONFIRM_AFTER_MS - 1);
        assert_eq!(r.store.snapshot().status, AutoStatus::On);
        r.clock.add(1);
        assert_eq!(r.store.snapshot().status, AutoStatus::ReconfirmDue);
        assert!(r.store.grant_is_good(&grant), "due still posts");
        r.clock.add(LAPSE_GRACE_MS - 1);
        assert!(r.store.grant_is_good(&grant));
        r.clock.add(1);
        let s = r.store.snapshot();
        assert_eq!(
            (s.status, s.lapse),
            (AutoStatus::Lapsed, Some(Lapse::NotReconfirmed))
        );
        assert!(!r.store.grant_is_good(&grant));
        assert_eq!(r.store.reconfirm(), Err(StoreError::NotArmed));
    }

    #[test]
    fn a_device_arms_only_after_the_mac_did_under_these_rules() {
        let r = rig();
        let phone = || By::device("phone");
        assert_eq!(
            r.store.arm(phone(), "me"),
            Err(StoreError::NotConfiguredAtMac)
        );
        assert_eq!(r.store.snapshot().status, AutoStatus::Off);
        r.store.arm(By::mac("desk"), "me").unwrap();
        r.store.off(By::mac("desk")).unwrap();
        r.store.arm(phone(), "me").unwrap();
        assert_eq!(r.store.snapshot().armed_by, Some(phone()));

        let bumped =
            AutoStore::open_with_rules(r.dir.path(), r.clock.clone(), AUTO_RULES_VERSION + 1);
        assert!(bumped.rules_changed());
        assert!(!bumped.snapshot().configured_at_mac);
        bumped.lapse(Lapse::RulesChanged).unwrap();
        assert_eq!(
            bumped.arm(phone(), "me"),
            Err(StoreError::NotConfiguredAtMac)
        );
    }

    #[test]
    fn it_survives_a_restart_and_the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let r = rig();
        let grant = r.store.arm(By::mac("desk"), "me").unwrap();
        assert!(!r.store.count(&grant, Outcome::Posted));
        assert!(!r.store.count(&grant, Outcome::Failed));
        let again = r.reopen();
        assert!(again.snapshot() == r.store.snapshot());
        assert!(again.grant_is_good(&grant));
        assert!(!again.count(&grant, Outcome::Failed));
        assert!(
            again.count(&grant, Outcome::Failed),
            "the count is kept too"
        );
        let mode = std::fs::metadata(r.dir.path().join(FILE_NAME))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_file_missing_any_part_of_the_armed_record_loads_off() {
        let r = rig();
        r.store.arm(By::mac("desk"), "me").unwrap();
        let path = r.dir.path().join(FILE_NAME);
        let good: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for field in [
            "grant_id",
            "armed_by",
            "armed_at_ms",
            "confirmed_at_ms",
            "login",
            "rules_version",
            "scope_digest",
        ] {
            let mut v = good.clone();
            v["armed"].as_object_mut().unwrap().remove(field);
            std::fs::write(&path, v.to_string()).unwrap();
            assert_eq!(r.reopen().snapshot().status, AutoStatus::Off, "{field}");
        }
        for (field, bad) in [
            ("grant_id", serde_json::json!("short")),
            ("login", serde_json::json!("")),
            ("scope_digest", serde_json::json!(scope_digest(99))),
            (
                "armed_by",
                serde_json::json!({"kind": "local", "name": "x"}),
            ),
        ] {
            let mut v = good.clone();
            v["armed"][field] = bad;
            std::fs::write(&path, v.to_string()).unwrap();
            assert_eq!(r.reopen().snapshot().status, AutoStatus::Off, "{field}");
        }
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(r.reopen().snapshot().status, AutoStatus::Off);
        std::fs::write(&path, good.to_string()).unwrap();
        assert_eq!(r.reopen().snapshot().status, AutoStatus::On);
    }

    #[test]
    fn a_failed_write_changes_nothing_but_a_failed_ending_still_stops_posting() {
        let r = rig();
        r.store.fail_writes_for_test(true);
        assert_eq!(
            r.store.arm(By::mac("desk"), "me"),
            Err(StoreError::SaveFailed)
        );
        assert_eq!(r.store.snapshot().status, AutoStatus::Off);

        r.store.fail_writes_for_test(false);
        let grant = r.store.arm(By::mac("desk"), "me").unwrap();
        r.store.fail_writes_for_test(true);
        assert_eq!(r.store.reconfirm(), Err(StoreError::SaveFailed));
        assert!(r.store.grant_is_good(&grant), "the old grant stands");

        let before = r.store.snapshot();
        assert_eq!(
            r.store.trip(Trip::GithubRefused),
            Err(StoreError::SaveFailed)
        );
        assert!(r.store.snapshot() == before, "nothing changed");
        assert!(!r.store.grant_is_good(&grant), "but nothing more posts");
        assert!(!r.store.permission().status.is_armed());
        assert!(r.store.retry_held().is_none());

        r.store.fail_writes_for_test(false);
        let (_, trip, _) = r.store.retry_held().expect("written now");
        assert_eq!(trip, Some(Trip::GithubRefused));
        assert_eq!(r.store.snapshot().status, AutoStatus::Tripped);
        assert!(r.store.retry_held().is_none());
    }

    #[test]
    fn three_failures_in_a_row_are_enough_and_a_post_starts_over() {
        let r = rig();
        let g = r.store.arm(By::mac("desk"), "me").unwrap();
        assert!(!r.store.count(&g, Outcome::Failed));
        assert!(!r.store.count(&g, Outcome::Failed));
        assert!(!r.store.count(&g, Outcome::Posted));
        assert!(!r.store.count(&g, Outcome::Failed));
        let g2 = r.store.reconfirm().unwrap();
        assert!(
            !r.store.count(&g, Outcome::Failed),
            "an earlier grant of this arming"
        );
        assert!(r.store.count(&g2, Outcome::Failed));
        assert_eq!(r.store.snapshot().posts_since_armed, 1);
    }

    #[test]
    fn an_outcome_of_an_earlier_arming_counts_for_nothing() {
        let r = rig();
        let old = r.store.arm(By::mac("desk"), "me").unwrap();
        r.store.arm(By::mac("desk"), "me").unwrap();
        for _ in 0..5 {
            assert!(!r.store.count(&old, Outcome::Failed));
        }
        r.store.count(&old, Outcome::Posted);
        assert_eq!(r.store.snapshot().posts_since_armed, 0);
    }
}
