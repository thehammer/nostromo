//! A satellite's acceptances: which devices its human let send to sessions on
//! this Mac, and the key each was pinned to.
//!
//! The list lives in `~/.nostromo/device-acceptances.json` (0600). A device
//! counts as accepted only while the **latest roster** from the primary, on the
//! current uplink connection, lists it with the **same key id** that was
//! accepted: before any roster, after the uplink drops, after the primary
//! withdraws or revokes the device and after it re-keys, nothing is accepted.
//! Records stay on disk for audit.
//!
//! **Roster freshness.** Each roster carries a boot id (the primary makes a
//! fresh one for every uplink connection it accepts) and a sequence number
//! that only goes up within it. On a **new uplink session** the store applies
//! a roster whose boot id it has never seen, whatever its sequence, and
//! refuses one from a boot id it has seen unless the sequence is above the
//! last it applied from that boot (a replay). Inside one session the boot id
//! must not change and the sequence must strictly rise. So a forged roster
//! with `seq = u64::MAX` wedges the store for one session at most, and a
//! primary whose clock stepped back across a restart is still heard. This is
//! **not** authentication: on plain `ws://` an active attacker can still forge
//! or hold back frames, and a roster held back keeps the last one in force
//! (a satellite's acceptance can outlive a primary-side revoke meanwhile).
//! The reliable kill switch is to withdraw the device **on the satellite**
//! (see the README).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::proof::{fingerprint, key_id, PublicKey};
use super::{AcceptedDevice, AcceptedDeviceView, ActRosterEntry, ActRosterEntryView};
use crate::ipc::devices::DeviceKind;
use crate::ipc::protocol::{ClientMsg, ServerMsg};

/// Environment variable that overrides the store's path (tests).
pub const ACCEPTANCES_PATH_ENV: &str = "NOSTROMO_ACCEPTANCES_PATH";

/// The store's path for a satellite whose uplink tag key is `tag_key_path`:
/// `NOSTROMO_ACCEPTANCES_PATH`, else beside the tag key (`~/.nostromo` in
/// production, the test's own directory in tests).
pub fn acceptances_path_beside(tag_key_path: &Path) -> PathBuf {
    if let Some(p) = std::env::var_os(ACCEPTANCES_PATH_ENV) {
        return PathBuf::from(p);
    }
    tag_key_path
        .parent()
        .map(|d| d.join("device-acceptances.json"))
        .unwrap_or_else(default_acceptances_path)
}

/// `~/.nostromo/device-acceptances.json`, or `NOSTROMO_ACCEPTANCES_PATH`.
pub fn default_acceptances_path() -> PathBuf {
    if let Some(p) = std::env::var_os(ACCEPTANCES_PATH_ENV) {
        return PathBuf::from(p);
    }
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".nostromo")
        .join("device-acceptances.json")
}

/// Why a roster was not applied.
/// `user@host` of this Mac, for the acceptance record. The operator app that
/// accepts runs as the logged-in user on the same machine as this daemon.
pub fn accepted_by_label() -> String {
    let user = std::env::var("USER").unwrap_or_else(|_| "unknown".into());
    let host = hostname::get()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".into());
    format!("{user}@{host}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RosterRefused {
    /// Its sequence is not above the last one applied from its boot: a replay
    /// or a delay.
    Stale,
    /// A different primary boot inside one uplink session.
    BootChanged,
}

/// Where a device stands on this satellite (see [`AcceptanceStore::standing`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    Accepted {
        key: PublicKey,
        name: String,
        kind: DeviceKind,
    },
    NotAccepted,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptError {
    /// The latest roster does not list this device (or there is no roster).
    NotInRoster,
    /// The roster lists the device under a different key than the one shown.
    KeyChanged,
    /// There is nothing accepted for this device to withdraw.
    NotAccepted,
    /// The change is in effect in memory but could not be written.
    NotSaved,
}

impl AcceptError {
    pub fn reason(&self) -> &'static str {
        match self {
            AcceptError::NotInRoster => "not_in_roster",
            AcceptError::KeyChanged => "key_changed",
            AcceptError::NotAccepted => "not_accepted",
            AcceptError::NotSaved => "not_saved",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    device_id: String,
    name: String,
    kind: DeviceKind,
    key_id: String,
    public_key: String,
    accepted_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    withdrawn_at: Option<DateTime<Utc>>,
    /// Who accepted it (`user@host` of this Mac).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accepted_by: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    accepted: Vec<Record>,
    /// Focuses whose device messages the Mac switched off. Persisted here so
    /// a restart does not reopen them.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    closed_tags: std::collections::BTreeSet<String>,
}

pub struct AcceptanceStore {
    path: PathBuf,
    file: File,
    /// The latest roster of this uplink connection; `None` until one arrives.
    roster: Option<Vec<ActRosterEntry>>,
    /// The boot id of the roster this uplink session started with.
    session_boot: Option<String>,
    /// The highest sequence applied from each boot id seen since this process
    /// started (bounded: the oldest boot is forgotten first).
    boots: std::collections::HashMap<String, u64>,
    boot_order: std::collections::VecDeque<String>,
}

/// How many boot ids a satellite remembers. A primary makes one per uplink
/// connection, so this covers far more reconnects than a daemon run sees.
const MAX_BOOTS: usize = 4096;

impl AcceptanceStore {
    /// Load the store at `path` (empty when absent). No roster yet: nothing is accepted.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let file = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => File::default(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        Ok(Self {
            path,
            file,
            roster: None,
            session_boot: None,
            boots: Default::default(),
            boot_order: Default::default(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The primary's latest roster, if it is fresh (see the module docs). An
    /// entry whose key is malformed, is not a point on the curve or does not
    /// hash to its `key_id` is dropped, never stored.
    pub fn apply_roster(
        &mut self,
        boot: &str,
        seq: u64,
        roster: &[ActRosterEntry],
    ) -> Result<(), RosterRefused> {
        if self.session_boot.as_deref().is_some_and(|b| b != boot) {
            return Err(RosterRefused::BootChanged);
        }
        // Within a session, and for a boot seen in an earlier session, the
        // sequence must rise; a boot never seen opens a session at any sequence.
        if self.boots.get(boot).is_some_and(|last| seq <= *last) {
            return Err(RosterRefused::Stale);
        }
        self.session_boot = Some(boot.to_string());
        if self.boots.insert(boot.to_string(), seq).is_none() {
            self.boot_order.push_back(boot.to_string());
            if self.boot_order.len() > MAX_BOOTS {
                if let Some(old) = self.boot_order.pop_front() {
                    self.boots.remove(&old);
                }
            }
        }
        self.roster = Some(
            roster
                .iter()
                .filter(|e| {
                    PublicKey::parse(&e.public_key)
                        .is_some_and(|k| key_id(&k) == e.key_id && k.is_on_curve())
                })
                .cloned()
                .collect(),
        );
        self.follow_renames();
        Ok(())
    }

    /// A device renamed on the primary is called that here too. Only the label
    /// moves, and only for the key that was accepted.
    fn follow_renames(&mut self) {
        let mut changed = false;
        for rec in &mut self.file.accepted {
            let entry = self
                .roster
                .iter()
                .flatten()
                .find(|e| e.device_id == rec.device_id && e.key_id == rec.key_id);
            if let Some(e) = entry.filter(|e| e.name != rec.name) {
                rec.name = e.name.clone();
                changed = true;
            }
        }
        if changed {
            if let Err(e) = self.save() {
                tracing::warn!("could not save a renamed accepted device: {e:?}");
            }
        }
    }

    /// The uplink is gone: nothing is accepted until the next roster.
    pub fn clear_roster(&mut self) {
        self.roster = None;
        // The next session may start with a new boot; what each boot already
        // applied stays, so its old rosters remain refused.
        self.session_boot = None;
    }

    /// Accept the roster's entry for `device_id`, pinning `key_id`;
    /// `accepted_by` names who did (`user@host`).
    pub fn accept(
        &mut self,
        device_id: &str,
        key_id: &str,
        accepted_by: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AcceptError> {
        let entry = self
            .roster
            .as_ref()
            .and_then(|r| r.iter().find(|e| e.device_id == device_id))
            .ok_or(AcceptError::NotInRoster)?;
        if entry.key_id != key_id {
            return Err(AcceptError::KeyChanged);
        }
        let record = Record {
            device_id: entry.device_id.clone(),
            name: entry.name.clone(),
            kind: entry.kind,
            key_id: entry.key_id.clone(),
            public_key: entry.public_key.clone(),
            accepted_at: now,
            withdrawn_at: None,
            accepted_by: Some(accepted_by.to_string()),
        };
        self.file.accepted.retain(|r| r.device_id != device_id);
        self.file.accepted.push(record);
        self.save()
    }

    /// The Mac switches device messages on (`open`) or off for focus `tag`;
    /// effective at once, and kept across a restart.
    pub fn set_focus_gate(&mut self, tag: &str, open: bool) -> Result<(), AcceptError> {
        let changed = if open {
            self.file.closed_tags.remove(tag)
        } else {
            self.file.closed_tags.insert(tag.to_string())
        };
        if changed {
            self.save()?;
        }
        Ok(())
    }

    /// Does focus `tag` take device messages? (Open unless switched off.)
    pub fn device_gate(&self, tag: &str) -> bool {
        !self.file.closed_tags.contains(tag)
    }

    /// The focuses switched off, sorted.
    pub fn closed_tags(&self) -> Vec<String> {
        self.file.closed_tags.iter().cloned().collect()
    }

    /// The human withdraws acceptance; effective at once.
    pub fn withdraw(&mut self, device_id: &str, now: DateTime<Utc>) -> Result<(), AcceptError> {
        let rec = self
            .file
            .accepted
            .iter_mut()
            .find(|r| r.device_id == device_id && r.withdrawn_at.is_none())
            .ok_or(AcceptError::NotAccepted)?;
        rec.withdrawn_at = Some(now);
        self.save()
    }

    /// Is any device accepted here right now (not withdrawn, listed by the
    /// latest roster under its pinned key)?
    pub fn any_accepted(&self) -> bool {
        self.file
            .accepted
            .iter()
            .any(|r| self.live_record(&r.device_id).is_some())
    }

    fn live_record(&self, device_id: &str) -> Option<&Record> {
        let rec = self
            .file
            .accepted
            .iter()
            .find(|r| r.device_id == device_id && r.withdrawn_at.is_none())?;
        let roster = self.roster.as_ref()?;
        roster
            .iter()
            .any(|e| e.device_id == device_id && e.key_id == rec.key_id)
            .then_some(rec)
    }

    /// `Some` only when accepted, not withdrawn, and the latest roster lists
    /// the device under the pinned key.
    pub fn is_accepted(&self, device_id: &str) -> Option<AcceptedDevice> {
        self.live_record(device_id).map(|r| AcceptedDevice {
            device_id: r.device_id.clone(),
            key_id: r.key_id.clone(),
        })
    }

    /// Where a device stands for a signed action: accepted (with the pinned
    /// key and the name and kind it was accepted under), revoked (a roster is
    /// in force and does not list it), or not accepted (no roster, never
    /// accepted, withdrawn here, or re-keyed).
    pub fn standing(&self, device_id: &str) -> Standing {
        if let Some((rec, key)) = self
            .live_record(device_id)
            .and_then(|r| Some((r, PublicKey::parse(&r.public_key)?)))
        {
            return Standing::Accepted {
                key,
                name: rec.name.clone(),
                kind: rec.kind,
            };
        }
        match &self.roster {
            Some(r) if !r.iter().any(|e| e.device_id == device_id) => Standing::Revoked,
            _ => Standing::NotAccepted,
        }
    }

    /// The name this Mac knows `device_id` by (its acceptance record, else the
    /// roster), for the activity log.
    pub fn device_name(&self, device_id: &str) -> Option<String> {
        self.file
            .accepted
            .iter()
            .find(|r| r.device_id == device_id)
            .map(|r| r.name.clone())
            .or_else(|| {
                self.roster
                    .iter()
                    .flatten()
                    .find(|e| e.device_id == device_id)
                    .map(|e| e.name.clone())
            })
    }

    /// The key of a device this Mac knows (its acceptance record, live or not,
    /// else the roster entry), to tell whether a frame that was refused really
    /// came from it. Not an authorisation: only a live record accepts.
    pub fn known_key(&self, device_id: &str) -> Option<PublicKey> {
        self.file
            .accepted
            .iter()
            .find(|r| r.device_id == device_id)
            .map(|r| r.public_key.clone())
            .or_else(|| {
                self.roster
                    .iter()
                    .flatten()
                    .find(|e| e.device_id == device_id)
                    .map(|e| e.public_key.clone())
            })
            .and_then(|k| PublicKey::parse(&k))
    }

    /// The key a satellite verifies the device's actions against (slice 2).
    pub fn pinned_key(&self, device_id: &str) -> Option<PublicKey> {
        self.live_record(device_id)
            .and_then(|r| PublicKey::parse(&r.public_key))
    }

    fn accepted_devices(&self) -> Vec<AcceptedDevice> {
        self.roster
            .iter()
            .flatten()
            .filter_map(|e| self.is_accepted(&e.device_id))
            .collect()
    }

    /// What this satellite reports up to the primary.
    pub fn report(&self) -> ClientMsg {
        ClientMsg::DeviceAcceptancesReport {
            accepted: self.accepted_devices(),
        }
    }

    /// What this satellite's operator app shows.
    pub fn view(&self, request_id: Option<String>) -> ServerMsg {
        let pending = self
            .roster
            .iter()
            .flatten()
            .filter(|e| self.is_accepted(&e.device_id).is_none())
            .filter_map(|e| {
                Some(ActRosterEntryView {
                    device_id: e.device_id.clone(),
                    name: e.name.clone(),
                    kind: e.kind,
                    fingerprint: fingerprint(&PublicKey::parse(&e.public_key)?),
                    key_id: e.key_id.clone(),
                })
            })
            .collect();
        let accepted = self
            .accepted_devices()
            .iter()
            .filter_map(|a| self.live_record(&a.device_id))
            .filter_map(|r| {
                Some(AcceptedDeviceView {
                    device_id: r.device_id.clone(),
                    name: r.name.clone(),
                    kind: r.kind,
                    fingerprint: fingerprint(&PublicKey::parse(&r.public_key)?),
                    key_id: r.key_id.clone(),
                    accepted_at: r.accepted_at,
                    accepted_by: r.accepted_by.clone(),
                })
            })
            .collect();
        ServerMsg::DeviceActAcceptances {
            request_id,
            pending,
            accepted,
        }
    }

    fn save(&self) -> Result<(), AcceptError> {
        crate::ipc::devices::write_atomic(
            &self.path,
            &serde_json::to_vec_pretty(&self.file).map_err(|_| AcceptError::NotSaved)?,
        )
        .map_err(|e| {
            tracing::error!("could not save the device acceptances: {e:#}");
            AcceptError::NotSaved
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::proof::testing::TestKey;
    use super::*;

    fn entry(id: &str, key: &PublicKey) -> ActRosterEntry {
        ActRosterEntry {
            device_id: id.into(),
            name: "iPhone".into(),
            kind: DeviceKind::Iphone,
            public_key: key.to_b64(),
            key_id: key_id(key),
        }
    }

    /// Apply a roster from one boot with a sequence that goes up each call.
    fn apply(s: &mut AcceptanceStore, roster: &[ActRosterEntry]) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        s.apply_roster("boot", seq, roster).unwrap();
    }

    fn store() -> (tempfile::TempDir, AcceptanceStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = AcceptanceStore::load(dir.path().join("acc.json")).unwrap();
        (dir, s)
    }

    #[test]
    fn nothing_is_accepted_before_a_roster_or_for_an_unlisted_device() {
        let (_d, mut s) = store();
        let k = TestKey::new().public();
        assert_eq!(
            s.accept("d", &key_id(&k), "me@mac", Utc::now()),
            Err(AcceptError::NotInRoster)
        );
        apply(&mut s, &[entry("d", &k)]);
        assert_eq!(
            s.accept("other", &key_id(&k), "me@mac", Utc::now()),
            Err(AcceptError::NotInRoster)
        );
        assert!(s.is_accepted("d").is_none());
    }

    #[test]
    fn acceptance_holds_only_while_the_roster_lists_the_same_key() {
        let (_d, mut s) = store();
        let (k1, k2) = (TestKey::new().public(), TestKey::new().public());
        apply(&mut s, &[entry("d", &k1)]);
        s.accept("d", &key_id(&k1), "me@mac", Utc::now()).unwrap();
        assert!(s.is_accepted("d").is_some());
        assert!(s.pinned_key("d").is_some());
        apply(&mut s, &[entry("d", &k2)]);
        assert!(s.is_accepted("d").is_none(), "re-keyed");
        apply(&mut s, &[]);
        assert!(s.is_accepted("d").is_none(), "absent from the roster");
        apply(&mut s, &[entry("d", &k1)]);
        assert!(s.is_accepted("d").is_some(), "the same key is back");
        s.clear_roster();
        assert!(s.is_accepted("d").is_none(), "no roster, fail closed");
    }

    #[test]
    fn accepting_a_different_key_than_the_one_shown_is_refused() {
        let (_d, mut s) = store();
        let (k1, k2) = (TestKey::new().public(), TestKey::new().public());
        apply(&mut s, &[entry("d", &k2)]);
        assert_eq!(
            s.accept("d", &key_id(&k1), "me@mac", Utc::now()),
            Err(AcceptError::KeyChanged)
        );
    }

    #[test]
    fn a_focus_switched_off_stays_off_across_a_restart_and_switching_on_is_kept_too() {
        let (d, mut s) = store();
        assert!(s.device_gate("cody-1"), "open until switched off");
        s.set_focus_gate("cody-1", false).unwrap();
        s.set_focus_gate("cody-2", false).unwrap();
        assert!(!s.device_gate("cody-1"));
        drop(s);

        let mut s = AcceptanceStore::load(d.path().join("acc.json")).unwrap();
        assert!(!s.device_gate("cody-1"), "still off after a restart");
        assert!(!s.device_gate("cody-2"));
        assert!(s.device_gate("cody-3"), "an untouched focus is open");
        assert_eq!(s.closed_tags(), ["cody-1", "cody-2"]);

        s.set_focus_gate("cody-1", true).unwrap();
        drop(s);
        let s = AcceptanceStore::load(d.path().join("acc.json")).unwrap();
        assert!(
            s.device_gate("cody-1"),
            "switched back on, and that is kept"
        );
        assert!(!s.device_gate("cody-2"));
    }

    #[test]
    fn a_withdraw_is_immediate_and_the_record_is_kept() {
        let (d, mut s) = store();
        let k = TestKey::new().public();
        apply(&mut s, &[entry("d", &k)]);
        s.accept("d", &key_id(&k), "me@mac", Utc::now()).unwrap();
        s.withdraw("d", Utc::now()).unwrap();
        assert!(s.is_accepted("d").is_none());
        assert_eq!(s.withdraw("d", Utc::now()), Err(AcceptError::NotAccepted));
        let on_disk = std::fs::read_to_string(d.path().join("acc.json")).unwrap();
        assert!(on_disk.contains("withdrawn_at"));
    }

    #[test]
    fn the_file_is_0600_and_survives_a_reload_but_not_without_a_roster() {
        use std::os::unix::fs::PermissionsExt;
        let (d, mut s) = store();
        let k = TestKey::new().public();
        apply(&mut s, &[entry("d", &k)]);
        s.accept("d", &key_id(&k), "me@mac", Utc::now()).unwrap();
        let path = d.path().join("acc.json");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut again = AcceptanceStore::load(&path).unwrap();
        assert!(
            again.is_accepted("d").is_none(),
            "fail closed until a roster"
        );
        apply(&mut again, &[entry("d", &k)]);
        assert!(again.is_accepted("d").is_some());
    }

    #[test]
    fn a_roster_entry_whose_key_does_not_match_its_id_is_dropped() {
        let (_d, mut s) = store();
        let k = TestKey::new().public();
        let mut bad = entry("d", &k);
        bad.key_id = "AAAAAAAAAAAAAAAA".into();
        apply(&mut s, &[bad]);
        assert_eq!(
            s.accept("d", "AAAAAAAAAAAAAAAA", "me@mac", Utc::now()),
            Err(AcceptError::NotInRoster)
        );
    }

    #[test]
    fn the_view_carries_fingerprints_never_keys() {
        let (_d, mut s) = store();
        let k = TestKey::new().public();
        apply(&mut s, &[entry("d", &k)]);
        let json = serde_json::to_string(&s.view(None)).unwrap();
        assert!(json.contains(&fingerprint(&k)));
        assert!(!json.contains(&k.to_b64()));
        s.accept("d", &key_id(&k), "me@mac", Utc::now()).unwrap();
        let json = serde_json::to_string(&s.view(Some("r".into()))).unwrap();
        assert!(!json.contains(&k.to_b64()));
        assert!(json.contains("accepted_at"));
    }

    // ── what the human is shown is what is accepted ─────────────────────────

    /// The pending and accepted halves of a view.
    fn halves(view: ServerMsg) -> (Vec<ActRosterEntryView>, Vec<AcceptedDeviceView>) {
        match view {
            ServerMsg::DeviceActAcceptances {
                pending, accepted, ..
            } => (pending, accepted),
            other => panic!("not a view: {other:?}"),
        }
    }

    #[test]
    fn an_accept_built_only_from_the_pending_view_entry_succeeds() {
        let (_d, mut s) = store();
        let k = TestKey::new().public();
        apply(&mut s, &[entry("d", &k)]);
        let (pending, _) = halves(s.view(None));
        let shown = &pending[0];
        assert_eq!(shown.fingerprint, fingerprint(&k));
        // Nothing but what the view carried goes into the accept.
        s.accept(&shown.device_id, &shown.key_id, "me@mac", Utc::now())
            .expect("the entry the human saw is accepted");
        assert!(s.is_accepted("d").is_some());
    }

    #[test]
    fn an_accept_built_from_a_view_the_primary_has_since_re_keyed_is_refused() {
        let (_d, mut s) = store();
        let (old, new) = (TestKey::new().public(), TestKey::new().public());
        apply(&mut s, &[entry("d", &old)]);
        let (pending, _) = halves(s.view(None));
        let seen = pending[0].clone();

        apply(&mut s, &[entry("d", &new)]);
        assert_eq!(
            s.accept(&seen.device_id, &seen.key_id, "me@mac", Utc::now()),
            Err(AcceptError::KeyChanged)
        );
        assert!(s.is_accepted("d").is_none());
        // A view rendered after the re-key shows the new key, in both forms.
        let (pending, _) = halves(s.view(None));
        assert_eq!(pending[0].fingerprint, fingerprint(&new));
        assert_eq!(pending[0].key_id, key_id(&new));
        assert_ne!(pending[0].key_id, seen.key_id);
        s.accept("d", &pending[0].key_id, "me@mac", Utc::now())
            .expect("the new key is accepted when it is the one shown");
    }

    #[test]
    fn the_view_names_the_key_id_of_every_pending_and_accepted_entry() {
        let (_d, mut s) = store();
        let (a, b) = (TestKey::new().public(), TestKey::new().public());
        apply(&mut s, &[entry("a", &a), entry("b", &b)]);
        s.accept("a", &key_id(&a), "me@mac", Utc::now()).unwrap();
        let (pending, accepted) = halves(s.view(None));
        assert_eq!(pending.len(), 1);
        assert_eq!(
            (pending[0].device_id.as_str(), pending[0].key_id.as_str()),
            ("b", key_id(&b).as_str())
        );
        assert_eq!(accepted.len(), 1);
        assert_eq!(
            (accepted[0].device_id.as_str(), accepted[0].key_id.as_str()),
            ("a", key_id(&a).as_str())
        );
        assert_eq!(accepted[0].fingerprint, fingerprint(&a));
    }

    // ── who accepted ────────────────────────────────────────────────────────

    #[test]
    fn who_accepted_is_in_the_view_and_in_the_record_on_disk() {
        let (d, mut s) = store();
        let k = TestKey::new().public();
        apply(&mut s, &[entry("d", &k)]);
        s.accept("d", &key_id(&k), "ada@studio", Utc::now())
            .unwrap();

        let (_, accepted) = halves(s.view(None));
        assert_eq!(accepted[0].accepted_by.as_deref(), Some("ada@studio"));

        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(d.path().join("acc.json")).unwrap()).unwrap();
        let record = &on_disk["accepted"][0];
        assert_eq!(record["device_id"], "d");
        assert_eq!(record["accepted_by"], "ada@studio");

        // And it is still there when the file is loaded again.
        let mut again = AcceptanceStore::load(d.path().join("acc.json")).unwrap();
        apply(&mut again, &[entry("d", &k)]);
        let (_, accepted) = halves(again.view(None));
        assert_eq!(accepted[0].accepted_by.as_deref(), Some("ada@studio"));
    }

    #[test]
    fn the_label_the_daemon_records_is_user_at_host() {
        let label = accepted_by_label();
        let (user, host) = label.split_once('@').expect("user@host");
        assert!(!user.is_empty() && !host.is_empty(), "{label}");
    }

    // ── roster freshness ────────────────────────────────────────────────────

    fn accepted_store(k: &PublicKey) -> (tempfile::TempDir, AcceptanceStore) {
        let (d, mut s) = store();
        s.apply_roster("b1", 10, &[entry("d", k)]).unwrap();
        s.accept("d", &key_id(k), "me@mac", Utc::now()).unwrap();
        (d, s)
    }

    #[test]
    fn a_replayed_older_roster_is_refused_and_the_newer_one_stays_in_force() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        // The primary revokes: a newer roster that lists nothing.
        s.apply_roster("b1", 11, &[]).unwrap();
        assert!(s.is_accepted("d").is_none());

        // Someone replays the roster from before the revoke.
        assert_eq!(
            s.apply_roster("b1", 10, &[entry("d", &k)]),
            Err(RosterRefused::Stale)
        );
        assert!(
            s.is_accepted("d").is_none(),
            "a replay must not bring the device back"
        );
        let (pending, accepted) = halves(s.view(None));
        assert!(pending.is_empty() && accepted.is_empty());
        assert!(
            matches!(s.report(), ClientMsg::DeviceAcceptancesReport { accepted } if accepted.is_empty())
        );
    }

    #[test]
    fn a_refused_stale_roster_leaves_the_roster_in_force_whether_it_adds_or_removes() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        // An old roster that lists nothing does not revoke what the newer one holds.
        assert_eq!(s.apply_roster("b1", 9, &[]), Err(RosterRefused::Stale));
        assert!(s.is_accepted("d").is_some());
    }

    #[test]
    fn a_roster_with_the_same_sequence_again_is_stale() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        assert_eq!(s.apply_roster("b1", 10, &[]), Err(RosterRefused::Stale));
        assert!(s.is_accepted("d").is_some());
    }

    #[test]
    fn a_higher_sequence_applies() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        assert_eq!(s.apply_roster("b1", 11, &[]), Ok(()));
        assert!(s.is_accepted("d").is_none());
    }

    #[test]
    fn an_older_sequence_is_still_stale_after_the_uplink_reconnects_but_a_higher_one_applies() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        s.apply_roster("b1", 11, &[]).unwrap();

        // The uplink drops and comes back.
        s.clear_roster();
        assert!(s.is_accepted("d").is_none(), "no roster, fail closed");
        assert_eq!(
            s.apply_roster("b1", 10, &[entry("d", &k)]),
            Err(RosterRefused::Stale),
            "the replay of an older roster on the new connection"
        );
        assert!(s.is_accepted("d").is_none());
        assert_eq!(
            s.apply_roster("b1", 12, &[entry("d", &k)]),
            Ok(()),
            "a fresh roster on the new connection"
        );
        assert!(s.is_accepted("d").is_some());
    }

    #[test]
    fn a_different_boot_inside_one_uplink_session_is_refused() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        assert_eq!(
            s.apply_roster("b2", 1_000, &[]),
            Err(RosterRefused::BootChanged)
        );
        assert!(
            s.is_accepted("d").is_some(),
            "the roster in force is unchanged"
        );
        // The refusal did not move the sequence: this session's boot still works.
        assert_eq!(s.apply_roster("b1", 11, &[entry("d", &k)]), Ok(()));
    }

    #[test]
    fn after_a_reconnect_a_restarted_primary_with_a_higher_sequence_applies() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        s.clear_roster();
        assert_eq!(s.apply_roster("b2", 5_000, &[entry("d", &k)]), Ok(()));
        assert!(s.is_accepted("d").is_some());
        // And the new boot is now the session's.
        assert_eq!(
            s.apply_roster("b1", 5_001, &[]),
            Err(RosterRefused::BootChanged)
        );
    }

    #[test]
    fn a_restarted_primary_whose_clock_stepped_back_is_heard_on_the_next_session() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        s.clear_roster();
        // A new boot with a far lower sequence: its clock went backwards.
        assert_eq!(s.apply_roster("b2", 3, &[entry("d", &k)]), Ok(()));
        assert!(s.is_accepted("d").is_some());
        // Inside that session the sequence must still rise.
        assert_eq!(s.apply_roster("b2", 3, &[]), Err(RosterRefused::Stale));
        assert_eq!(s.apply_roster("b2", 4, &[]), Ok(()));
        assert!(s.is_accepted("d").is_none());
    }

    #[test]
    fn a_forged_maximum_sequence_wedges_one_session_only() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        // A forged roster of the session's own boot at u64::MAX.
        assert_eq!(s.apply_roster("b1", u64::MAX, &[]), Ok(()));
        assert_eq!(
            s.apply_roster("b1", 11, &[entry("d", &k)]),
            Err(RosterRefused::Stale),
            "for the rest of this session, the real primary is refused"
        );
        // The uplink reconnects: the primary's new connection has a new boot.
        s.clear_roster();
        assert_eq!(s.apply_roster("b1-next", 12, &[entry("d", &k)]), Ok(()));
        assert!(
            s.is_accepted("d").is_some(),
            "the wedge ended with the session"
        );
        assert_eq!(s.apply_roster("b1-next", 13, &[]), Ok(()), "and it is live");
    }

    #[test]
    fn an_old_boot_replayed_on_a_new_session_is_refused() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        s.apply_roster("b1", 11, &[]).unwrap();
        s.clear_roster();
        s.apply_roster("b2", 1, &[]).unwrap();
        s.clear_roster();
        // A replay of either earlier session's roster opens nothing.
        assert_eq!(
            s.apply_roster("b1", 10, &[entry("d", &k)]),
            Err(RosterRefused::Stale)
        );
        assert_eq!(
            s.apply_roster("b2", 1, &[entry("d", &k)]),
            Err(RosterRefused::Stale)
        );
        assert!(s.is_accepted("d").is_none());
    }

    // ── keys that are not keys ──────────────────────────────────────────────

    #[test]
    fn a_roster_entry_whose_key_is_not_on_the_curve_is_dropped_even_with_a_matching_key_id() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        let (_d, mut s) = store();
        // 0x04 then 64 bytes that are not a point: the right shape, so it parses.
        let mut bytes = vec![0x04u8];
        bytes.extend(1..=64u8);
        let off_curve = PublicKey::parse(&URL_SAFE_NO_PAD.encode(&bytes)).expect("it parses");
        let forged = ActRosterEntry {
            device_id: "d".into(),
            name: "iPhone".into(),
            kind: DeviceKind::Iphone,
            public_key: URL_SAFE_NO_PAD.encode(&bytes),
            key_id: key_id(&off_curve),
        };
        let real = TestKey::new().public();
        apply(&mut s, &[forged.clone(), entry("real", &real)]);

        assert_eq!(
            s.accept("d", &forged.key_id, "me@mac", Utc::now()),
            Err(AcceptError::NotInRoster)
        );
        let (pending, _) = halves(s.view(None));
        assert_eq!(
            pending
                .iter()
                .map(|p| p.device_id.as_str())
                .collect::<Vec<_>>(),
            ["real"],
            "the off-curve key is not offered to the human"
        );
        s.accept("real", &key_id(&real), "me@mac", Utc::now())
            .expect("a real key in the same roster still works");
    }

    // ── the pinned key is the one that was accepted ──────────────────────────

    #[test]
    fn a_roster_after_acceptance_that_claims_the_pinned_key_id_for_another_key_cannot_make_that_key_act(
    ) {
        let (_d, mut s) = store();
        let (pinned, forged) = (TestKey::new().public(), TestKey::new().public());
        apply(&mut s, &[entry("d", &pinned)]);
        s.accept("d", &key_id(&pinned), "me@mac", Utc::now())
            .unwrap();
        assert_eq!(s.pinned_key("d"), Some(pinned.clone()));

        // A later roster lists the device under the pinned key id, with a
        // different public key.
        let mut lying = entry("d", &forged);
        lying.key_id = key_id(&pinned);
        apply(&mut s, &[lying.clone()]);

        match s.standing("d") {
            Standing::Accepted { key, .. } => {
                assert_eq!(
                    key, pinned,
                    "an accepted device is only ever the pinned key"
                );
                assert_ne!(key, forged);
            }
            // The entry's key does not hash to its id, so it is dropped, and
            // the roster in force no longer lists the device.
            other => assert_eq!(other, Standing::Revoked),
        }
        assert_eq!(s.standing("d"), Standing::Revoked);
        assert_ne!(s.pinned_key("d"), Some(forged.clone()));
        assert!(s.pinned_key("d").is_none());
        assert!(s.is_accepted("d").is_none());
        let (pending, accepted) = halves(s.view(None));
        assert!(
            pending.is_empty() && accepted.is_empty(),
            "nothing is offered or shown"
        );
        match s.report() {
            ClientMsg::DeviceAcceptancesReport { accepted } => assert!(accepted.is_empty()),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            s.accept("d", &lying.key_id, "me@mac", Utc::now()),
            Err(AcceptError::NotInRoster),
            "and it cannot be accepted as a new device either"
        );

        // The honest roster is back: the pinned key, and no other, is the one.
        apply(&mut s, &[entry("d", &pinned)]);
        match s.standing("d") {
            Standing::Accepted { key, .. } => assert_eq!(key, pinned),
            other => panic!("{other:?}"),
        }
        assert_eq!(s.pinned_key("d"), Some(pinned));
    }

    #[test]
    fn a_roster_that_re_keys_an_accepted_device_never_makes_the_new_key_the_accepted_one() {
        let (_d, mut s) = store();
        let (pinned, rekeyed) = (TestKey::new().public(), TestKey::new().public());
        apply(&mut s, &[entry("d", &pinned)]);
        s.accept("d", &key_id(&pinned), "me@mac", Utc::now())
            .unwrap();

        apply(&mut s, &[entry("d", &rekeyed)]);

        assert_eq!(s.standing("d"), Standing::NotAccepted);
        assert!(s.pinned_key("d").is_none());
        // It is offered to the human as a new key to accept, never as accepted.
        let (pending, accepted) = halves(s.view(None));
        assert_eq!(pending.len(), 1);
        assert!(accepted.is_empty());
    }

    // ── a rename on the primary ──────────────────────────────────────────────

    fn named_entry(id: &str, name: &str, key: &PublicKey) -> ActRosterEntry {
        ActRosterEntry {
            name: name.into(),
            ..entry(id, key)
        }
    }

    fn file_json(dir: &tempfile::TempDir) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.path().join("acc.json")).unwrap()).unwrap()
    }

    #[test]
    fn an_accepted_device_renamed_on_the_primary_is_known_by_the_new_name_after_a_restart_too() {
        let k = TestKey::new().public();
        let (d, mut s) = accepted_store(&k);
        let mut expected = file_json(&d);
        expected["accepted"][0]["name"] = "Work phone".into();

        s.apply_roster("b1", 11, &[named_entry("d", "Work phone", &k)])
            .unwrap();

        assert_eq!(s.device_name("d").as_deref(), Some("Work phone"));
        match s.standing("d") {
            Standing::Accepted { name, key, .. } => {
                assert_eq!(name, "Work phone");
                assert_eq!(key, k);
            }
            other => panic!("a rename must not cost the acceptance: {other:?}"),
        }
        assert_eq!(file_json(&d), expected, "only the name changed on disk");
        // Before any roster arrives, the stored record already says so.
        let again = AcceptanceStore::load(d.path().join("acc.json")).unwrap();
        assert_eq!(again.device_name("d").as_deref(), Some("Work phone"));
    }

    #[test]
    fn a_roster_under_another_key_does_not_rename_the_accepted_record() {
        let k = TestKey::new().public();
        let (d, mut s) = accepted_store(&k);
        let before = file_json(&d);
        let other = TestKey::new().public();
        s.apply_roster("b1", 11, &[named_entry("d", "Impostor", &other)])
            .unwrap();
        assert_eq!(s.device_name("d").as_deref(), Some("iPhone"));
        assert_eq!(file_json(&d), before);
    }

    #[test]
    fn a_stale_roster_does_not_bring_back_an_old_name() {
        let k = TestKey::new().public();
        let (_d, mut s) = accepted_store(&k);
        s.apply_roster("b1", 11, &[named_entry("d", "Work phone", &k)])
            .unwrap();
        assert_eq!(
            s.apply_roster("b1", 10, &[entry("d", &k)]),
            Err(RosterRefused::Stale)
        );
        assert_eq!(s.device_name("d").as_deref(), Some("Work phone"));
    }
}
