//! Who is on the other end of an IPC connection, and what they may see.
//!
//! `nostromd` serves the Mac app over a Unix socket and iOS/LAN clients over an
//! **unauthenticated** TCP listener. The server tags every connection with its
//! [`Transport`] and derives a [`PeerTrust`]. Teri/Fred data (mail subjects and
//! senders, todos, work items) is *sensitive*: a network peer must not be able
//! to read it, nor to make the daemon act on it.
//!
//! The model is **allow-list shaped for anything that can carry or act on
//! Teri/Fred-derived data**: it is not enough to block the dedicated frames,
//! because the same text also travels in session transcripts, pane content,
//! notifications, decisions, activity, focus metadata and Mother jobs. Those
//! frames are scoped by a focus tag (or Mother job id), and a network peer only
//! receives/drives them for tags that are not *sensitive* — see
//! [`SensitiveTags`].
//!
//! The classification functions below are deliberately exhaustive `match`es
//! with no wildcard arm: adding a `ServerMsg` or `ClientMsg` variant breaks
//! this module's build until the author decides how a network peer is treated.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::device_sharing::{
    device_access, record_reason, AccessInput, DeviceAccess, MarkCode, MarkReason,
    SharingAuditEvent, SharingChoices, SharingSetting,
};
use super::protocol::{
    ClientMsg, FocusMeta, PaneContentWire, ServerMsg, TaskOutputOutcome, TaskStopOutcome, Topic,
};
use crate::data::authored_prs::wire::AuthoredPrResult;
use crate::data::work::WorkResult;
use crate::ipc::devices::SatelliteAdmin;
use crate::ipc::fred_archive_verbs::FredArchiveReason;

/// Wire transport a connection arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Unix,
    Tcp,
    /// WebSocket, authenticated by a per-device bearer token.
    Ws,
}

/// How far a peer is trusted.
///
/// `OperatorApp` is assigned only by [`super::peer_verify::classify_peer`]
/// after the `Hello`: the verified Nostromo Mac app, the one peer that may
/// answer an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerTrust {
    /// A Unix-socket peer verified to be the Nostromo app (bundle id of the
    /// connecting process plus the `mac_app` claim). See `peer_verify`.
    OperatorApp,
    /// Any other local (Unix-socket) peer.
    LocalOther,
    /// A TCP peer: unauthenticated, possibly anywhere on the LAN.
    Tcp,
    /// A WebSocket peer that presented a valid device token. Gets `Tcp`'s
    /// verbs plus `DeviceUnpairSelf` (allowed in `DeviceHub::dispatch`) and is never
    /// equivalent to `OperatorApp`. The device id travels on the connection,
    /// not here, so this stays `Copy`.
    Paired,
    /// A satellite's uplink: a WebSocket whose token belongs to a satellite
    /// record and whose `Hello` named that record's host and egress. The
    /// `admin` level is the registry's value at admission (a snapshot: the
    /// primary closes the uplink when it changes). Not `Tcp`'s policy: see
    /// [`satellite_allowed`].
    Satellite { admin: SatelliteAdmin },
    /// On a satellite: a read the primary routed down its uplink, injected
    /// under a synthetic connection. Exactly `Tcp`'s policy and sensitivity
    /// rules; it is never a local peer.
    Routed,
}

impl PeerTrust {
    /// The trust a transport alone gives: a TCP peer, or a Unix peer before
    /// its `Hello` (never the operator app; see `peer_verify::classify_peer`).
    pub fn from_transport(transport: Transport) -> Self {
        match transport {
            Transport::Unix => PeerTrust::LocalOther,
            Transport::Tcp => PeerTrust::Tcp,
            Transport::Ws => PeerTrust::Paired,
        }
    }

    /// True for peers reached over the network.
    pub fn is_network(&self) -> bool {
        match self {
            PeerTrust::Tcp
            | PeerTrust::Paired
            | PeerTrust::Routed
            | PeerTrust::Satellite { .. } => true,
            PeerTrust::OperatorApp | PeerTrust::LocalOther => false,
        }
    }

    /// May a focus's `label` and `session_summary` reach a peer of this trust
    /// (after the secret redactor and the length caps; see [`redact_meta`])?
    ///
    /// Only the operator's own devices: a paired phone/iPad, and the routed
    /// read a satellite answers for the primary (whose answer the primary
    /// forwards to such a device). Exhaustive on purpose: a new trust kind
    /// does not compile until someone decides, and the default answer is no.
    /// An unauthenticated `Tcp` peer and a `Satellite` uplink (which is sent
    /// no focus metadata) never get them. A `work` satellite's own egress
    /// never uses this path at all (`redact_for_uplink_metadata`).
    pub fn discloses_focus_text(&self) -> bool {
        match self {
            PeerTrust::Paired | PeerTrust::Routed => true,
            PeerTrust::Tcp
            | PeerTrust::Satellite { .. }
            | PeerTrust::OperatorApp
            | PeerTrust::LocalOther => false,
        }
    }
}

mod sharing;
pub use sharing::SharingView;

// ── sensitive tags ────────────────────────────────────────────────────────────

/// Is `name` one of the agents whose sessions hold mail/calendar/todo tools?
/// Case-insensitive, ignores surrounding whitespace, and looks through a
/// plugin qualifier (`teri:teri` is the same agent as `teri`).
pub fn is_teri_or_fred_agent(name: &str) -> bool {
    let bare = name.trim().rsplit(':').next().unwrap_or("").trim();
    bare.eq_ignore_ascii_case("fred") || bare.eq_ignore_ascii_case("teri")
}

/// Huey's focus tag and the tag of its hidden unattended session. Both carry
/// the digest (personal notes and idea titles), so both are sensitive in v1.
fn is_huey_tag(tag: &str) -> bool {
    let tag = tag.trim();
    tag.eq_ignore_ascii_case("huey") || tag.eq_ignore_ascii_case("huey-run")
}

/// Is `name` the Huey agent? Case-insensitive, through a plugin qualifier.
pub fn is_huey_agent(name: &str) -> bool {
    let bare = name.trim().rsplit(':').next().unwrap_or("").trim();
    bare.eq_ignore_ascii_case("huey")
}

/// Is `name` the Perri agent? Case-insensitive, through a plugin qualifier.
pub fn is_perri_agent(name: &str) -> bool {
    let bare = name.trim().rsplit(':').next().unwrap_or("").trim();
    bare.eq_ignore_ascii_case("perri")
}

/// Is the focus `tag` running `agent` one of the built-in focuses: Teri, Fred,
/// Huey, Mother, Perri, or the picks session? They are never listed to a
/// paired device as sessions (their own tabs stay).
///
/// The rule, which the Swift app copies: the tag is one of `fred`, `teri`,
/// `huey`, `huey-run`, `teri-picks`, `mother`, `perri`, `perri-run` (case-insensitive,
/// trimmed), **or** the bare agent name (trimmed, case-insensitive, after the
/// last `:` plugin qualifier) is one of `fred`, `teri`, `huey`, `mother`,
/// `perri`.
pub fn is_builtin_focus(tag: &str, agent: &str) -> bool {
    const TAGS: [&str; 8] = [
        "fred",
        "teri",
        "huey",
        "huey-run",
        "teri-picks",
        "mother",
        "perri",
        "perri-run",
    ];
    const AGENTS: [&str; 5] = ["fred", "teri", "huey", "mother", "perri"];
    let tag = tag.trim();
    let bare = agent.trim().rsplit(':').next().unwrap_or("").trim();
    TAGS.iter().any(|t| tag.eq_ignore_ascii_case(t))
        || AGENTS.iter().any(|a| bare.eq_ignore_ascii_case(a))
}

/// What tests of "the mark comes before the text" read: every mark, and
/// whatever the code under test then does with text (an injection, an audited
/// screen read, a staging op), in the order they happened. Test-only.
#[cfg(test)]
pub(crate) mod order_log {
    use std::sync::Mutex;

    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub(crate) fn note(what: String) {
        LOG.lock().unwrap_or_else(|p| p.into_inner()).push(what);
    }

    /// The events naming `tag` (`mark:<tag>`, `inject:<tag>`, ...), in order.
    pub(crate) fn for_tag(tag: &str) -> Vec<String> {
        LOG.lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|e| e.rsplit(':').next() == Some(tag))
            .cloned()
            .collect()
    }

    /// Did the first `mark:` of `tag` come before the first of `then`?
    pub(crate) fn marked_before(tag: &str, then: &str) -> bool {
        let log = for_tag(tag);
        let mark = log.iter().position(|e| e.starts_with("mark:"));
        let other = log.iter().position(|e| e.starts_with(then));
        matches!((mark, other), (Some(m), Some(o)) if m < o)
    }
}

/// A built-in focus whose dedicated tab's data (Perri's PR state, Mother's
/// queue) reaches a device as it did before sharing: the raw registry decides,
/// not the sharing rule. The picks session holds Teri's data and is not one.
fn tab_data_flows(tag: &str, agent: &str) -> bool {
    is_builtin_focus(tag, agent) && !tag.trim().eq_ignore_ascii_case("teri-picks")
}

#[derive(Default, Serialize, Deserialize)]
struct Registered {
    /// Why each registered tag was marked (closed codes and times, never text).
    /// Older daemons ignore the field.
    #[serde(default)]
    reasons: BTreeMap<String, Vec<MarkReason>>,
    #[serde(skip)]
    sharing: SharingState,
    /// Each registered tag with the random opaque id shown to network peers in
    /// its place. Random rather than derived from the tag, so the id of a
    /// short slug (a Jira key) cannot be recomputed from a guess.
    #[serde(default)]
    tags: BTreeMap<String, String>,
    #[serde(default)]
    jobs: BTreeSet<String>,
    /// Set (in memory only) when the persisted registry exists but cannot be
    /// read: the daemon can no longer tell which tags are work-derived, so it
    /// fails closed and treats every tag and job as sensitive.
    #[serde(skip)]
    unreadable: bool,
    /// Opaque ids minted in memory for sensitive tags that are not registered
    /// (a tag that merely *looks* like a Fred/Teri agent, or any tag while the
    /// registry is unreadable). Never persisted.
    #[serde(skip)]
    ephemeral: BTreeMap<String, String>,
    /// Bytes held by `ephemeral` (keys plus values), kept so the cap is on
    /// memory, not on entry count.
    #[serde(skip)]
    ephemeral_bytes: usize,
    /// The last write of the registry failed, so what is on disk may lack
    /// recent registrations. Cleared by the next successful write.
    #[serde(skip)]
    degraded: bool,
    /// The registry on disk is known to have lost registrations (a previous
    /// run could not write it, or the disk cannot be written now): which tags
    /// are missing is unknowable, so every resumed session is treated as
    /// sensitive until [`SensitiveTags::settle_lost_history`].
    #[serde(skip)]
    lost_history: bool,
    /// Tags whose session a network peer has written to. In memory only.
    #[serde(skip)]
    network_driven: BTreeSet<String>,
    /// Tags held sensitive for as long as a [`SensitiveHold`] lives, with how
    /// many do. In memory only; unlike a registration, it lapses.
    #[serde(skip)]
    held: BTreeMap<String, usize>,
}

/// Which focus tags and Mother jobs carry Teri/Fred-derived content.
///
/// A tag is sensitive when it is a built-in (`fred`, `teri`), when a session
/// of the `fred`/`teri` agent runs under it, or when it was **registered**
/// because the focus was created from work items (`WorkSend`) or seeded with
/// context by an agent (`nostromo.create_focus` with `initial_context`) — the
/// seeded text can be a mail body or a Jira description. Registration is
/// permanent (a tag is never un-marked) and is persisted next to the session
/// id store so a daemon restart that resumes the session does not forget it.
///
/// Cheap to clone: every clone shares one registry. The session manager owns
/// it; connections hold a clone so the write path never takes the session
/// manager's lock.
#[derive(Clone)]
pub struct SensitiveTags {
    inner: Arc<RwLock<Registered>>,
    path: Option<Arc<PathBuf>>,
    writer: RegistryWriter,
    /// Bumped on every change to what a device may see.
    changes: Arc<tokio::sync::watch::Sender<u64>>,
    /// A view for the uplink: sensitivity answers "withheld from devices".
    devices: bool,
}

/// The sharing setting and the operator's choices. Under the registry's lock,
/// so a mark and a re-keep are one step.
#[derive(Default)]
struct SharingState {
    setting: SharingSetting,
    choices: SharingChoices,
    path: Option<PathBuf>,
    writer: Option<RegistryWriter>,
    audit: Option<Arc<crate::terminal::audit::AuditLog>>,
    /// The choices file could not be read, or a sentinel says a keep was lost.
    unreadable: bool,
    /// The last write of the choices failed.
    save_failed: bool,
}

/// Why a share or keep did not take effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharingError {
    NotOverridable,
    NotSaved,
}

/// A tag held sensitive (see [`SensitiveTags::hold_sensitive`]); released on drop.
pub struct SensitiveHold {
    tags: SensitiveTags,
    tag: String,
}

impl Drop for SensitiveHold {
    fn drop(&mut self) {
        let mut registered = self.tags.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = registered.held.get_mut(&self.tag) {
            *count -= 1;
            if *count == 0 {
                registered.held.remove(&self.tag);
            }
        }
        drop(registered);
        self.tags.bump_changes();
    }
}

impl Default for SensitiveTags {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl SensitiveTags {
    /// A registry that is not persisted (tests, non-daemon use).
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(RwLock::new(Registered::default())),
            path: None,
            writer: Arc::new(write_atomic),
            changes: new_change_signal(),
            devices: false,
        }
    }

    /// A registry persisted at `path`, seeded from it when it exists.
    pub fn persisted(path: PathBuf) -> Self {
        Self::open(path, Arc::new(write_atomic), false)
    }

    /// As [`SensitiveTags::persisted`], told whether the session id store lists
    /// sessions that can be resumed. A registry that is *missing* while
    /// sessions exist has lost whatever it knew about them (see below), so the
    /// start is degraded.
    pub fn persisted_for_sessions(path: PathBuf, has_stored_sessions: bool) -> Self {
        Self::open(path, Arc::new(write_atomic), has_stored_sessions)
    }

    /// As [`SensitiveTags::persisted`], writing through `writer` (tests inject
    /// a failing disk).
    pub fn persisted_with_writer(path: PathBuf, writer: RegistryWriter) -> Self {
        Self::open(path, writer, false)
    }

    /// Startup is **degraded** (see [`SensitiveTags::note_resumed`]) when
    ///
    /// * a `sensitive-tags.dirty` sentinel or a `sensitive-tags.json.stale`
    ///   file is present (a previous run failed to persist a registration;
    ///   the stale file is the registry it moved aside because it could not
    ///   even write the sentinel, and is loaded in place of a missing one);
    /// * the registry is missing while the session store lists sessions (an
    ///   upgrade, or a registry lost with the disk): which of them were
    ///   work-derived is unknowable; or
    /// * the registry cannot be written now.
    ///
    /// The one gap left: a failed registration write on a disk where the
    /// sentinel write fails **and** the registry cannot be renamed aside either
    /// (a read-only file system), followed by a restart on a recovered disk,
    /// looks healthy. The failure is logged loudly at the time.
    fn open(path: PathBuf, writer: RegistryWriter, has_stored_sessions: bool) -> Self {
        let unreadable = |why: &dyn std::fmt::Display| {
            warn!(path = %path.display(), "sensitive-tag registry unreadable ({why}); treating every tag as sensitive");
            Registered {
                unreadable: true,
                ..Registered::default()
            }
        };
        let stale_path = stale_path_beside(&path);
        let mut from_stale = false;
        let read = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::read(&stale_path) {
                    Ok(bytes) => {
                        from_stale = true;
                        Ok(bytes)
                    }
                    Err(_) => Err(e),
                }
            }
            other => other,
        };
        let mut registry_missing = false;
        let mut registered = match read {
            Ok(bytes) => {
                serde_json::from_slice::<Registered>(&bytes).unwrap_or_else(|e| unreadable(&e))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                registry_missing = true;
                Registered::default()
            }
            Err(e) => unreadable(&e),
        };
        let tags = Self {
            inner: Arc::new(RwLock::new(Registered::default())),
            path: Some(Arc::new(path)),
            writer,
            changes: new_change_signal(),
            devices: false,
        };
        if !registered.unreadable {
            // Evaluated in order, the cheap signals first; the probe write
            // (which would create an empty registry) only when none applies.
            let sentinel_present = tags.sentinel_path().is_some_and(|p| p.exists());
            let lost = sentinel_present
                || from_stale
                || stale_path.exists()
                || (registry_missing && has_stored_sessions)
                || !tags.write_registry(&registered);
            if lost {
                warn!("sensitive-tag registry may have lost registrations; resumed sessions are treated as sensitive");
                registered.degraded = true;
                registered.lost_history = true;
                // Registering the resumed sessions writes the registry one tag
                // at a time: leave the sentinel so a crash part-way through
                // is still seen as degraded by the next start.
                if !sentinel_present {
                    tags.write_sentinel();
                }
            }
        }
        *tags.inner.write().unwrap() = registered;
        tags
    }

    /// Does the focus `tag` carry (or can it act on) Teri/Fred-derived data?
    ///
    /// On a [`SensitiveTags::for_devices`] view: is it withheld from the
    /// owner's paired devices (see [`device_access`])?
    pub fn tag_is_sensitive(&self, tag: &str) -> bool {
        let registered = self.inner.read().unwrap();
        if self.devices && !tab_data_flows(tag, "") {
            return self.access_locked(&registered, tag, "").withheld;
        }
        // A built-in focus is not a session a device lists or attaches, but the
        // dedicated tabs' data (Perri's PR state, Teri, Fred, Mother) flows to a
        // device exactly as it did before sharing: the raw registry decides.
        self.raw_sensitive_locked(&registered, tag)
    }

    fn raw_sensitive_locked(&self, registered: &Registered, tag: &str) -> bool {
        is_teri_or_fred_agent(tag)
            || is_huey_tag(tag)
            || registered.unreadable
            || registered.tags.contains_key(tag)
            || registered.held.contains_key(tag)
    }

    fn access_locked(&self, registered: &Registered, tag: &str, agent: &str) -> DeviceAccess {
        let sharing = &registered.sharing;
        let empty: Vec<MarkReason> = Vec::new();
        device_access(&AccessInput {
            registry_unreadable: registered.unreadable,
            choices_unreadable: sharing.unreadable,
            builtin: is_builtin_focus(tag, agent),
            kept: sharing.choices.kept.get(tag).copied(),
            shared: sharing.choices.shared.get(tag).copied(),
            raw_sensitive: self.raw_sensitive_locked(registered, tag),
            held: registered.held.contains_key(tag),
            reasons: registered.reasons.get(tag).unwrap_or(&empty),
            setting: &sharing.setting,
        })
    }

    /// May a paired device see the session `tag` running `agent` on this Mac?
    /// Whatever the view this is called on.
    pub fn device_access(&self, tag: &str, agent: &str) -> DeviceAccess {
        let registered = self.inner.read().unwrap();
        self.access_locked(&registered, tag, agent)
    }

    /// A view of this registry for the uplink's reads and publishes: the same
    /// registry, but `tag_is_sensitive` and `focus_is_sensitive` answer
    /// "withheld from the owner's devices". Hand it to the uplink only; every
    /// other holder keeps the raw registry.
    pub fn for_devices(&self) -> SensitiveTags {
        SensitiveTags {
            devices: true,
            ..self.clone()
        }
    }

    /// A receiver that ticks on every change to what a device may see.
    pub fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn bump_changes(&self) {
        self.changes.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Treat `tag` as sensitive until the returned guard is dropped. Unlike
    /// [`SensitiveTags::mark_tag`] nothing is registered or persisted, so the
    /// tag reverts once nothing holds it.
    pub fn hold_sensitive(&self, tag: &str) -> SensitiveHold {
        *self
            .inner
            .write()
            .unwrap()
            .held
            .entry(tag.to_string())
            .or_insert(0) += 1;
        self.bump_changes();
        SensitiveHold {
            tags: self.clone(),
            tag: tag.to_string(),
        }
    }

    /// Is a focus with this `tag` running `agent_name` sensitive? A session of
    /// the Fred/Teri agent is, whatever tag it runs under.
    pub fn focus_is_sensitive(&self, tag: &str, agent_name: &str) -> bool {
        if self.devices && !tab_data_flows(tag, agent_name) {
            return self.device_access(tag, agent_name).withheld;
        }
        self.tag_is_sensitive(tag) || is_teri_or_fred_agent(agent_name) || is_huey_agent(agent_name)
    }

    /// Was Mother job `job_id` created from a work item?
    pub fn job_is_sensitive(&self, job_id: &str) -> bool {
        let registered = self.inner.read().unwrap();
        registered.unreadable || registered.jobs.contains(job_id)
    }

    /// Register `tag` as sensitive and record `reason`. Idempotent for the
    /// registration; **every** call records its reason, but the registry is
    /// written only when the tag's code is new or its latest entry is older
    /// than a minute (M1 fires on every remote delivery).
    ///
    /// In the same locked step an explicitly shared tag is re-kept when the
    /// reason is remote-shell class (unless the sub-option is on) or the
    /// setting is off. Callers mark **before** they write text into the
    /// session, so a device is cut off before the text exists.
    pub fn mark_tag_for(&self, tag: &str, reason: MarkReason) {
        if is_teri_or_fred_agent(tag) {
            return;
        }
        let mut registered = self.inner.write().unwrap();
        let new_tag = !registered.tags.contains_key(tag);
        if new_tag {
            registered.tags.insert(tag.to_string(), new_opaque_tag());
        }
        let remote = reason.is_remote_shell_class();
        let code_name = super::device_sharing::MarkWire::from_reason(&reason).code;
        let changed = record_reason(
            registered.reasons.entry(tag.to_string()).or_default(),
            reason,
        );
        if new_tag || changed {
            self.persist(&mut registered);
        }
        let setting = registered.sharing.setting;
        let revoke = registered.sharing.choices.shared.contains_key(tag)
            && ((remote && !setting.also_share_remote_shell_sessions)
                || !setting.share_sessions_with_devices);
        if revoke {
            registered.sharing.choices.shared.remove(tag);
            let saved = self.save_choices_locked(&mut registered, true);
            let audit_tag = Self::audit_id_locked(&mut registered, tag);
            Self::audit_locked(
                &registered,
                SharingAuditEvent::AutoRekept {
                    tag: audit_tag,
                    new: vec![code_name],
                },
            );
            let _ = saved;
        }
        #[cfg(test)]
        order_log::note(format!("mark:{tag}"));
        if new_tag || changed || revoke {
            drop(registered);
            self.bump_changes();
        }
    }

    /// `tag`'s id in the sharing audit: the opaque id for a registered tag.
    fn audit_id_locked(registered: &mut Registered, tag: &str) -> String {
        match registered.tags.get(tag) {
            Some(opaque) => opaque.clone(),
            None => tag.to_string(),
        }
    }

    fn audit_locked(registered: &Registered, event: SharingAuditEvent) {
        if let Some(log) = &registered.sharing.audit {
            if let Err(e) = log.append(&event) {
                warn!("sharing audit append failed: {e}");
            }
        }
    }

    /// Append a sharing audit event (closed fields only).
    pub fn audit_sharing(&self, event: SharingAuditEvent) {
        let registered = self.inner.read().unwrap();
        Self::audit_locked(&registered, event);
    }

    /// The id for `tag` in an audit: its opaque id when registered or
    /// otherwise sensitive, else the tag.
    pub fn audit_id(&self, tag: &str) -> String {
        if self.tag_is_sensitive_raw(tag) {
            self.opaque_tag(tag)
        } else {
            tag.to_string()
        }
    }

    fn tag_is_sensitive_raw(&self, tag: &str) -> bool {
        let registered = self.inner.read().unwrap();
        self.raw_sensitive_locked(&registered, tag)
    }

    /// Register `tag` (with a fresh opaque id) and persist, unless it is
    /// already registered. Caller holds the write lock.
    fn register_tag(&self, registered: &mut Registered, tag: &str, reason: MarkReason) {
        let new_tag = !registered.tags.contains_key(tag);
        if new_tag {
            registered.tags.insert(tag.to_string(), new_opaque_tag());
        }
        let changed = record_reason(
            registered.reasons.entry(tag.to_string()).or_default(),
            reason,
        );
        if new_tag || changed {
            self.persist(registered);
        }
    }

    /// Test convenience: mark `tag` for a work item. Nothing in `src` calls it
    /// (every mark site records its own reason); integration tests, which
    /// cannot see `cfg(test)` items of this crate, do.
    #[doc(hidden)]
    pub fn mark_tag(&self, tag: &str) {
        self.mark_tag_for(tag, MarkReason::new(MarkCode::WorkItem, chrono::Utc::now()));
    }

    /// Register every job in `jobs` that was queued from a work item (by its
    /// label) as sensitive, so frames scoped to the job by id alone (its peek)
    /// are withheld too. Called wherever the daemon takes in the job list,
    /// before anything is broadcast from it.
    pub fn note_jobs(&self, jobs: &[crate::mother::MotherJob]) {
        for job in jobs.iter().filter(|j| j.is_work_send()) {
            self.mark_job(&job.id);
        }
    }

    /// Register Mother job `job_id` as sensitive. Idempotent.
    pub fn mark_job(&self, job_id: &str) {
        let mut registered = self.inner.write().unwrap();
        if registered.jobs.insert(job_id.to_string()) {
            self.persist(&mut registered);
        }
    }

    /// A stored session id for `tag` is being resumed. While the registry is
    /// known to have lost registrations (see [`SensitiveTags::persisted_with_writer`])
    /// an unregistered resumed session may have been work-derived, so it is
    /// registered as sensitive. A healthy registry leaves it alone.
    pub fn note_resumed(&self, tag: &str) {
        let mut registered = self.inner.write().unwrap();
        if registered.lost_history && !is_teri_or_fred_agent(tag) {
            let reason = MarkReason::new(MarkCode::RecordRecovery, chrono::Utc::now());
            self.register_tag(&mut registered, tag, reason);
        }
    }

    /// The session manager has now registered every stored session as sensitive
    /// ([`SensitiveTags::note_resumed`]), so the registry no longer lacks
    /// anything that can resume. If it can be written, it is current again:
    /// the degraded state and the sentinel go.
    pub fn settle_lost_history(&self) {
        let mut registered = self.inner.write().unwrap();
        if registered.lost_history {
            // Persist as a healthy registry; `persist` leaves `degraded` set
            // only if the write failed, and then history is still lost for
            // the next restart too.
            registered.lost_history = false;
            self.persist(&mut registered);
            registered.lost_history = registered.degraded;
        }
    }

    /// Did the last attempt to write the registry fail, or did this run start
    /// from a registry that may have lost registrations?
    pub fn is_degraded(&self) -> bool {
        self.inner.read().unwrap().degraded
    }

    /// `tag`'s session is (or may be) steered by an unauthenticated peer, so it
    /// is denied the Teri/Fred/Mother MCP tools and every read tool that can
    /// return their data (see `mcp::tools`). Not persisted: it ends with the
    /// daemon.
    ///
    /// Defense in depth: since `session_send` is refused for network peers
    /// ([`refused_for_network`]) the server no longer marks on that path;
    /// the marking still propagates (a focus a driven session creates is driven
    /// too) and covers any future path that lets a network peer write.
    pub fn mark_network_driven(&self, tag: &str) {
        self.inner
            .write()
            .unwrap()
            .network_driven
            .insert(tag.to_string());
    }

    pub fn is_network_driven(&self, tag: &str) -> bool {
        self.inner.read().unwrap().network_driven.contains(tag)
    }

    /// Total bytes held by the ephemeral opaque-tag map (keys and values).
    pub fn ephemeral_footprint_bytes(&self) -> usize {
        self.inner.read().unwrap().ephemeral_bytes
    }

    /// The tag a stand-in this registry issued stands for: the opaque id of a
    /// registered tag, or of a held or sensitive-by-name one (while this
    /// process remembers it). `None` for an id it never issued, however
    /// opaque-shaped.
    pub(crate) fn tag_for_opaque(&self, opaque: &str) -> Option<String> {
        if !is_opaque_shape(opaque) {
            return None;
        }
        let g = self.inner.read().unwrap();
        g.tags
            .iter()
            .find(|(_, id)| id.as_str() == opaque)
            .map(|(tag, _)| tag.clone())
            .or_else(|| {
                // A digest key cannot be reversed: such a tag stays unknown.
                g.ephemeral
                    .iter()
                    .find(|(key, id)| id.as_str() == opaque && !key.starts_with('\0'))
                    .map(|(key, _)| key.clone())
            })
    }

    /// The stand-in shown to network peers for a sensitive `tag`: stable for
    /// the life of the registration (or, for a tag that is sensitive without
    /// being registered, of this process) and unrelated to the tag's text.
    pub(crate) fn opaque_tag(&self, tag: &str) -> String {
        let mut registered = self.inner.write().unwrap();
        if let Some(opaque) = registered.tags.get(tag) {
            return opaque.clone();
        }
        // Redacting twice is redacting once: a tag that is already a stand-in
        // (this daemon's, or one a satellite's own filter issued) stays as it
        // is. It names nothing, and re-minting it would make the primary
        // change every honest frame a personal satellite already redacted.
        if is_opaque_shape(tag) {
            return tag.to_string();
        }
        // The key is attacker-controlled (a network peer pushes whatever tag it
        // likes), so an oversized tag is remembered by a fixed-size digest.
        let key = ephemeral_key(tag);
        if let Some(opaque) = registered.ephemeral.get(key.as_ref()) {
            return opaque.clone();
        }
        let opaque = new_opaque_tag();
        // Bounded in entries and in bytes: past either cap the map restarts,
        // which only changes the ids shown for these unregistered tags.
        let entry_bytes = key.len() + opaque.len();
        if registered.ephemeral.len() >= MAX_EPHEMERAL_OPAQUE_TAGS
            || registered.ephemeral_bytes + entry_bytes > MAX_EPHEMERAL_OPAQUE_BYTES
        {
            registered.ephemeral.clear();
            registered.ephemeral_bytes = 0;
        }
        registered.ephemeral_bytes += entry_bytes;
        registered
            .ephemeral
            .insert(key.into_owned(), opaque.clone());
        opaque
    }

    /// Write the registry out. Called with the registry's write lock held, so
    /// concurrent registrations are serialised and the last write on disk is
    /// the latest state. (A *failing* write therefore sleeps up to ~15 ms in
    /// [`SensitiveTags::write_registry`] under that lock. That is deliberate:
    /// releasing the lock between attempts would let a later registration
    /// overtake this one on disk, and a failing disk is already an incident.)
    ///
    /// A failed write is retried (bounded). If it still fails the registry is
    /// **degraded**: the registration stays in memory, and a sentinel file is
    /// left beside the registry so the next start knows registrations may be
    /// missing from it. A later successful write clears both.
    fn persist(&self, registered: &mut Registered) -> bool {
        if self.path.is_none() {
            return true;
        }
        if registered.unreadable {
            // Leave the unreadable file for the operator rather than replace
            // it with a registry that forgot everything before this run.
            return false;
        }
        if self.write_registry(registered) {
            // Still degraded while the file is known to lack past registrations.
            registered.degraded = registered.lost_history;
            if !registered.lost_history {
                self.clear_sentinel();
            }
            true
        } else {
            registered.degraded = true;
            if !self.write_sentinel() {
                // A full disk fails both writes. Renaming needs no new blocks,
                // so move the registry aside instead: a restart then finds it
                // missing (or finds the `.stale` copy) and starts degraded.
                self.move_registry_aside();
            }
            false
        }
    }

    /// Leave the degraded sentinel; `false` when it could not be written.
    fn write_sentinel(&self) -> bool {
        let Some(sentinel) = self.sentinel_path() else {
            return true;
        };
        match std::fs::write(
            &sentinel,
            b"registrations may be missing from sensitive-tags.json\n",
        ) {
            Ok(()) => true,
            Err(e) => {
                warn!(path = %sentinel.display(), "sensitive-tag registry: could not write the degraded sentinel: {e}");
                false
            }
        }
    }

    fn move_registry_aside(&self) {
        let Some(path) = &self.path else { return };
        let stale = stale_path_beside(path);
        match std::fs::rename(path.as_path(), &stale) {
            Ok(()) => warn!(stale = %stale.display(), "sensitive-tag registry moved aside so the next start is degraded"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {} // already missing: that is the signal
            Err(e) => warn!(
                "sensitive-tag registry: could not write the registry or the degraded sentinel or move the registry aside ({e}); \
                 a restart on a recovered disk will NOT know registrations are missing"
            ),
        }
    }

    fn clear_sentinel(&self) {
        if let Some(sentinel) = self.sentinel_path() {
            let _ = std::fs::remove_file(sentinel);
        }
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(stale_path_beside(path));
        }
    }

    /// One bounded write attempt sequence; `true` when the registry reached the disk.
    fn write_registry(&self, registered: &Registered) -> bool {
        let Some(path) = &self.path else { return true };
        let json = match serde_json::to_vec(registered) {
            Ok(j) => j,
            Err(e) => {
                warn!("sensitive-tag registry: serialise failed: {e}");
                return false;
            }
        };
        for attempt in 0..PERSIST_ATTEMPTS {
            match (self.writer)(path, &json) {
                Ok(()) => return true,
                Err(e) => {
                    warn!(path = %path.display(), attempt, "sensitive-tag registry: persist failed: {e}");
                    if attempt + 1 < PERSIST_ATTEMPTS {
                        std::thread::sleep(std::time::Duration::from_millis(5 << attempt));
                    }
                }
            }
        }
        false
    }

    fn sentinel_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|p| p.with_file_name("sensitive-tags.dirty"))
    }
}

/// How the registry is written to disk; tests inject a failing writer.
pub type RegistryWriter = Arc<dyn Fn(&Path, &[u8]) -> std::io::Result<()> + Send + Sync>;

tokio::task_local! {
    static WORK_SEND: ();
}

/// Run `fut` as part of a work-item send (`WorkSend`). While it runs,
/// `SessionManager::spawn_session`, `add_or_update_focus` and
/// `send_user_message` register their tag as sensitive **before** anything is
/// spawned, seeded or broadcast, so a network peer can never see the focus a
/// work item is being sent to in the window before `WorkService::send` returns.
///
/// The scope follows the task, not the thread: a [`WorkService`](crate::data::work::WorkService)
/// that hands the work to another task must wrap that task's future in this too.
pub async fn within_work_send<F: std::future::Future>(fut: F) -> F::Output {
    WORK_SEND.scope((), fut).await
}

/// Is the current task inside [`within_work_send`]?
pub fn in_work_send() -> bool {
    WORK_SEND.try_with(|_| ()).is_ok()
}

const MAX_EPHEMERAL_OPAQUE_TAGS: usize = 4096;
/// Total bytes (keys plus ids) the ephemeral map may hold.
const MAX_EPHEMERAL_OPAQUE_BYTES: usize = 256 * 1024;
/// Longest tag kept verbatim as a map key; longer ones are keyed by digest.
const MAX_EPHEMERAL_KEY_LEN: usize = 256;
/// Attempts to write the registry before it is declared degraded.
const PERSIST_ATTEMPTS: u32 = 3;

fn new_change_signal() -> Arc<tokio::sync::watch::Sender<u64>> {
    Arc::new(tokio::sync::watch::channel(0).0)
}

fn ephemeral_key(tag: &str) -> std::borrow::Cow<'_, str> {
    use std::hash::{Hash, Hasher};
    if tag.len() <= MAX_EPHEMERAL_KEY_LEN {
        return std::borrow::Cow::Borrowed(tag);
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    tag.hash(&mut hasher);
    std::borrow::Cow::Owned(format!("\u{0}h{}:{:016x}", tag.len(), hasher.finish()))
}

/// `focus-` and sixteen hex digits: what [`new_opaque_tag`] makes.
pub(crate) fn is_opaque_shape(tag: &str) -> bool {
    tag.strip_prefix("focus-")
        .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn new_opaque_tag() -> String {
    format!("focus-{}", &uuid::Uuid::new_v4().simple().to_string()[..16])
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Where a registry that could not be re-written is moved aside to.
fn stale_path_beside(registry: &Path) -> PathBuf {
    registry.with_file_name("sensitive-tags.json.stale")
}

/// The path of the sensitive-tag registry that sits beside a session id store.
pub fn registry_path_beside(store_path: &Path) -> PathBuf {
    store_path.with_file_name("sensitive-tags.json")
}

// ── server → client classification ───────────────────────────────────────────

/// Whether a message carries Teri/Fred data (or requests it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensitiveClass {
    Sensitive,
    NotSensitive,
}

impl SensitiveClass {
    pub fn is_sensitive(self) -> bool {
        self == SensitiveClass::Sensitive
    }
}

/// How a daemon-to-client frame is scoped, i.e. what decides whether a network
/// peer may receive it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerClass<'a> {
    /// Teri/Fred/work data itself: never delivered to a network peer.
    Sensitive,
    /// Not Teri/Fred-derived (or knowingly left open, see the module-level
    /// list below). Content that can be, such as focus lists, is trimmed by
    /// [`redact_for_network`] instead.
    Open,
    /// Content of one focus (including a per-focus frame like `PerriState`,
    /// whose tag alone names the focus): delivered only if its tag is not
    /// sensitive.
    Focus(&'a str),
    /// Content of one Mother job: delivered only if the job is not work-derived.
    Job(&'a str),
    /// An activity event: its focus tag, or `None` when unattributed.
    /// Unattributed events are withheld: they may belong to a Teri/Fred
    /// session whose session id the daemon could not resolve.
    Activity(Option<&'a str>),
    /// Text derived from a task's output or from the conversation (a preview
    /// line, an agent's summary or prompt): delivered to local peers only,
    /// whatever the focus, so no sensitive-tag bookkeeping can leak it. A
    /// network peer never receives it, even for a tag that is not sensitive.
    LocalOnly,
    /// Device administration (`Devices`, `DevicePairing`, ...): delivered to
    /// local peers only, never to a `Tcp` or `Paired` peer.
    Admin,
    /// The level a satellite holds and the refusal it is answered with
    /// (`DeviceAdminLevel`, `DeviceAdminError`): delivered to local peers and
    /// to a satellite at **every** level (an `off` satellite must still learn
    /// it is off), never to a `Paired`, `Tcp` peer. Only ever written
    /// targeted, never broadcast.
    SatelliteControl,
    /// An approval card of focus `tag`: never delivered to any peer by
    /// broadcast, subscription, replay or snapshot, whatever its trust (see
    /// [`may_receive`]). Only the router's targeted reply path sends it.
    ActCard(&'a str),
    /// Perri's capped device projection (`perri_device_state`): delivered to
    /// local peers and to paired iPhones and iPads (View and Act tier), never
    /// to an unauthenticated `Tcp` peer nor a `Satellite`. Built on the
    /// satellite by `device_card`, the only place a card is made.
    PerriDevice,
    /// A Mac's open PRs, redacted (`changes_device_state`): delivered to
    /// paired iPhones and iPads (View and Act) and to nobody else, local peers
    /// and the Mac app included (they have `authored_prs`). Built only by
    /// `ipc::changes_device`.
    ChangesDevice,
    /// A drafted review's full text (`perri_review_text`): never delivered
    /// to any peer by broadcast, subscription, replay, snapshot or uplink
    /// `Publish`, whatever its trust (see [`may_receive`]). It moves only on
    /// the router's targeted reply path to the one device that asked.
    ActText,
}

// ── What is NOT gated (read this before trusting the exhaustive matches) ─────
//
// The `match`es below force every `ServerMsg`/`ClientMsg` variant to be
// *classified*, which is NOT a security audit of the daemon. The TCP listener
// is unauthenticated and LAN-bound as a whole; fixing that (authentication,
// rebinding the port) is tracked separately in
// `.claude/wip/nostromd-tcp-47100-exposure/index.md`. Until then these families
// are knowingly reachable by any network peer, because gating them one by one
// would be theatre while `pty_spawn` ran arbitrary commands (retired in R2; it is now a tombstone):
//
//   * client → daemon: `focus_registry_push`, `perri_action`, `mother_action`,
//     `mother_resume`, `decision_answer`, `pty_kill`/`pty_attach`/`pty_resize`,
//     `close_pane`, `rendered_shape`, and the read/stop-only `session_*` verbs
//     (attach, detach, interrupt, control) on non-sensitive tags. None of
//     these writes to a session or starts a process.
//   * daemon → client: PTY output (`pty_*`), `mother_statusline`, and the pane
//     content / layout / notifications / decisions / activity / transcripts /
//     Perri state of every focus that is NOT a sensitive tag. Pane content of an
//     ordinary dynamic focus can therefore still show whatever its agent put there.
//   * a Teri/Fred-derived focus is only recognised when it is a built-in, was
//     created through `WorkSend` or `create_focus` with seeded context, or runs
//     the `fred`/`teri` agent. Text an agent pastes into some other focus, or
//     a Mother job started from a shell, is not tracked. A Mother job a work
//     item starts is registered when `WorkService::send` returns (its id is not
//     known sooner), so it can appear in a `mother_jobs` list in that window.
//
// What this module DOES guarantee for network peers: nothing Teri/Fred-derived
// that the daemon can identify (the cases above) is delivered or driven through
// any frame family, on the replay, broadcast and targeted paths, AND a network
// peer cannot spawn, feed or drive ANY session or process: `session_spawn` (any
// agent), `session_send` and `session_answer_permission` (any tag, including
// ordinary sessions the Mac started), `pty_spawn` and `pty_input` are all
// refused with no side effect. An unauthenticated peer therefore cannot use an
// agent session (which has Bash/Read and the MCP bridge) as a proxy to the
// `fred.*`/`teri.*` tools or to the daemon's local sockets. The guarantee is
// bounded by the
// unauthenticated listener: it is not a substitute for authentication or for
// binding the port to loopback (tracked in the wip doc above).

/// Classify a daemon-to-client message. Every variant is listed on purpose.
pub fn classify_server_msg(msg: &ServerMsg) -> ServerClass<'_> {
    match msg {
        // Teri/Fred/work data itself.
        ServerMsg::TeriState { .. }
        | ServerMsg::FredState { .. }
        // Slack's state, a conversation's messages and a verb's result: his
        // Slack stays on the Mac that holds the sign-in.
        | ServerMsg::SlackState { .. }
        | ServerMsg::SlackConversation { .. }
        | ServerMsg::SlackResult { .. }
        | ServerMsg::FredArchiveResult { .. }
        | ServerMsg::WorkSourceStatus { .. }
        | ServerMsg::WorkSnapshot { .. }
        | ServerMsg::TeriPicks { .. }
        | ServerMsg::WorkDetail { .. }
        | ServerMsg::WorkSendPreview { .. }
        | ServerMsg::WorkSendResult { .. }
        // The stand-up reports: third-party text about the operator's work.
        | ServerMsg::StandupState { .. }
        | ServerMsg::StandupDay { .. } => ServerClass::Sensitive,

        // A document pane (Huey's report and digest) holds personal notes and
        // idea titles, whichever focus it is bound in: never to a network peer.
        ServerMsg::PaneContent {
            content: PaneContentWire::Document { .. },
            ..
        } => ServerClass::LocalOnly,

        // Content an agent wrote from a focus that keeps its content home
        // (sensitive, PHI-scoped, or on a work-egress host) is local only,
        // whichever focus's pane it sits in (A2UI PRD rule T7). The author's
        // classification was stamped when the content was sent and travels
        // with every stored copy: this is the frame's own audience, not a
        // lookup against today's tags. (A focus that is sensitive *now* is
        // handled by `may_receive`, which can see the tags.)
        ServerMsg::PaneContent {
            author: Some(author),
            ..
        } if author.local_only => ServerClass::LocalOnly,

        // Scoped to one focus: the transcript, pane content, notifications,
        // decision prompts/details and activity of a focus can all quote
        // mail, todos or Jira text.
        ServerMsg::SessionSpawned { tag, .. }
        | ServerMsg::SessionTurns { tag, .. }
        | ServerMsg::SessionTurnDelta { tag, .. }
        | ServerMsg::SessionTurnOrigin { tag, .. }
        | ServerMsg::SessionState { tag, .. }
        | ServerMsg::SessionBridge { tag, .. }
        // The Act tier's attach frames: a question's state, a tool-permission
        // stall, the per-focus switch. Tag-sensitive like `SessionState`.
        | ServerMsg::SessionQuestionState { tag, .. }
        | ServerMsg::SessionApprovalStall { tag, .. }
        | ServerMsg::SessionDeviceGate { tag, .. }
        | ServerMsg::SessionExited { tag, .. }
        | ServerMsg::SessionDown { tag, .. }
        | ServerMsg::SessionSummaryUpdate { tag, .. }
        | ServerMsg::FocusLayout { tag, .. }
        | ServerMsg::PaneContent { tag, .. }
        | ServerMsg::DecisionRequest { tag, .. }
        | ServerMsg::DecisionResolved { tag, .. }
        | ServerMsg::Notification { tag, .. }
        | ServerMsg::ActivitySnapshot { tag, .. }
        | ServerMsg::PerriState { tag, .. } => ServerClass::Focus(tag),
        // A held tool-permission prompt in full, for one accepted Act device:
        // withheld from every trust on every path (`may_receive` answers false
        // first). It moves only on the routed-attach reply path to the one
        // device that asked, which makes its own Act checks.
        ServerMsg::SessionApprovalCard { tag, .. } => ServerClass::ActCard(tag),
        // A work satellite's decision in full: the same class, the same
        // answer (`may_receive` is false for every trust). It moves only as a
        // targeted write to one paired Act device, after the primary's checks.
        ServerMsg::DeviceDecisionCard { tag, .. } => ServerClass::ActCard(tag),
        // A picture a Show asked for, or the reason it was not: the same
        // class and the same answer (`may_receive` is false for every trust).
        // It moves only as a targeted write to the one requesting paired
        // iPhone or iPad, after the primary's re-checks. Reusing `ActCard`
        // (not a sibling class) keeps every `may_receive` rule identical.
        ServerMsg::VisualData { tag, .. } | ServerMsg::VisualUnavailable { tag, .. } => {
            ServerClass::ActCard(tag)
        }
        // The Mac's "Approvals from devices" switch: the operator app's alone.
        ServerMsg::DeviceApprovalsState { .. } | ServerMsg::DeviceDecisionsState { .. } => {
            ServerClass::LocalOnly
        }
        // Perri's review decisions, drafts and all: the operator app's alone
        // (job 4 adds a separate, capped device projection).
        ServerMsg::PerriDecisions { .. } | ServerMsg::PerriDecisionAnswerResult { .. } => {
            ServerClass::LocalOnly
        }
        // Perri's headless run: the operator app's alone (job 4 adds the
        // device projection).
        ServerMsg::PerriRunStartResult { .. } | ServerMsg::PerriRunState { .. } => {
            ServerClass::LocalOnly
        }
        // The Mac's "Perri from devices" switch: the operator app's alone.
        ServerMsg::DevicePerriState { .. } => ServerClass::LocalOnly,
        // The Mac's "New sessions from devices" switch: the same.
        ServerMsg::DeviceSessionsState { .. } => ServerClass::LocalOnly,
        // Whether a satellite takes part, and why not: no name of anything.
        ServerMsg::DeviceSessionsCard { .. } => ServerClass::PerriDevice,
        // Agent and project names, for the one Act device that asked.
        ServerMsg::NewSessionOptions { .. } => ServerClass::ActText,
        // Perri's capped projection for devices: closed facts, capped and
        // redacted titles and reasoning, never a draft (`device_card`).
        ServerMsg::PerriDeviceState { .. } => ServerClass::PerriDevice,
        // Repository names and PR titles: paired devices alone.
        ServerMsg::ChangesDeviceState { .. } => ServerClass::ChangesDevice,
        // Perri's auto mode in full (the GitHub account) and its audit
        // (repositories, PRs): this Mac's own peers.
        ServerMsg::PerriAutoState { .. } | ServerMsg::PerriAutoLogRows { .. } => {
            ServerClass::LocalOnly
        }
        // Its status card: closed words, times and a count, for the paired
        // iPhones and iPads that can turn it off. Not `Open`, which would also
        // send it to an unauthenticated TCP peer.
        ServerMsg::PerriAutoStatus { .. } => ServerClass::PerriDevice,
        // A drafted review's text for the one Act device that asked.
        ServerMsg::PerriReviewText { .. } => ServerClass::ActText,
        // Client diagnostics: the result goes to the one paired phone that
        // reported, the response to the local asker; neither is ever broadcast
        // or uplinked.
        ServerMsg::ClientDiagnosticsResult { .. } | ServerMsg::ClientDiagnosticsResp { .. } => {
            ServerClass::LocalOnly
        }
        // How many permission requests a focus has held for a human: the count
        // and nothing else. A network peer gets it for a non-sensitive focus only.
        ServerMsg::ApprovalPending { tag, .. } => ServerClass::Focus(tag),

        // The permission-approval frames that carry a command, a reason, a
        // working directory or a guard summary go to the verified Mac app and
        // nobody else: never to a network peer, whatever it subscribed to.
        // (`SessionPermissionRequest` is never constructed; it is classified so
        // that even a stray one stays on the box.)
        ServerMsg::SessionPermissionRequest { .. }
        | ServerMsg::ApprovalRequest { .. }
        | ServerMsg::ApprovalsSnapshot { .. }
        | ServerMsg::ApprovalResolved { .. }
        | ServerMsg::ApprovalSessionRules { .. }
        | ServerMsg::ApprovalRules { .. }
        | ServerMsg::ApprovalGuardBlocked { .. }
        | ServerMsg::ApprovalPreview { .. }
        | ServerMsg::ApprovalsLogPage { .. }
        | ServerMsg::ApprovalsLogDetail { .. }
        | ServerMsg::ApprovalsLogRefused { .. }
        | ServerMsg::ApprovalAnswerRefused { .. } => ServerClass::LocalOnly,
        // Which sessions wait for a Claude sign-in: names tags and the claude
        // path; no content. A network peer has no use for it yet.
        ServerMsg::ClaudeLoginState { .. } => ServerClass::LocalOnly,
        // Which focuses the daemon keeps a session for: tags, outcomes, times.
        // For the verified operator app only.
        ServerMsg::SessionAutostartState { .. } => ServerClass::LocalOnly,
        // The answer to a document action: a reason in plain English and maybe a
        // file URL on this machine. A network peer can never send the action.
        ServerMsg::PaneActionResult { .. } => ServerClass::LocalOnly,
        // The answer to a pane edit: ids and an error code; the operator's own.
        ServerMsg::TrackerEditResult { .. } => ServerClass::LocalOnly,
        // The Mother notice switches and per-focus notice state: focus tags,
        // held counts and wake counts. The operator's own; never a network
        // peer's (SR6), which cannot change them either.
        ServerMsg::MotherNoticeState { .. } => ServerClass::LocalOnly,
        // Whether this Mac is kept awake: local peers only.
        ServerMsg::KeepAwakeState { .. } => ServerClass::LocalOnly,
        // A satellite's link to its primary: its own Mac only.
        ServerMsg::UplinkSecurityState { .. } => ServerClass::LocalOnly,
        // The author's open PRs: repos, titles, check names and the focuses
        // that own them. Local peers only (SP3), and only on request.
        ServerMsg::AuthoredPrs { .. }
        | ServerMsg::AuthoredPrPreview { .. }
        | ServerMsg::AuthoredPrNotifyResult { .. }
        | ServerMsg::AuthoredPrStartSessionResult { .. }
        | ServerMsg::AuthoredPrLinkResult { .. }
        | ServerMsg::AuthoredPrMarkHandledResult { .. }
        | ServerMsg::AuthoredPrMergeResult { .. } => ServerClass::LocalOnly,
        // The Perri queue's manual-state answers (a reason, a person's name,
        // who set it): the verified app asked; local peers only.
        ServerMsg::PerriQueueActResult { .. } | ServerMsg::PerriQueueHistoryResp { .. } => {
            ServerClass::LocalOnly
        }
        // A session's queued messages (their text), the answer to a take-back
        // and what Stop dropped: the operator's own, never a network peer's.
        ServerMsg::SessionQueue { .. }
        | ServerMsg::SessionQueueResult { .. }
        | ServerMsg::SessionQueueReturned { .. } => ServerClass::LocalOnly,
        // A focus's model is withheld exactly like its transcript.
        ServerMsg::SessionModelState(state) => ServerClass::Focus(&state.tag),

        // A session's background tasks: metadata only (`TaskMeta` is a closed
        // struct with no output, preview, summary, prompt or path), so the
        // list follows the transcript rule. The text derived from a task's
        // output or the conversation is a separate frame, local only.
        ServerMsg::SessionTasks { tag, .. } => ServerClass::Focus(tag),
        ServerMsg::SessionTaskDetail { .. } => ServerClass::LocalOnly,
        // The replies to the two task verbs (a network peer can never send
        // them): one carries output, the other answers a local request.
        ServerMsg::SessionTaskStopResult { .. } | ServerMsg::SessionTaskOutputResult { .. } => {
            ServerClass::LocalOnly
        }
        // The answer to an MCP panel request: server names and states.
        ServerMsg::SessionMcpResult { .. } => ServerClass::LocalOnly,
        // The commands a session reports: user skill and plugin names. The
        // operator's own; a network peer can never ask.
        ServerMsg::SessionCommands { .. } => ServerClass::LocalOnly,
        // The conversation history and its frames: titles, projects, first
        // prompts. The operator app's; a network peer never receives one.
        ServerMsg::ConversationHistory { .. }
        | ServerMsg::ConversationResumeResult { .. }
        | ServerMsg::ConversationHistoryChanged { .. }
        | ServerMsg::ConversationResumeFailed { .. } => ServerClass::LocalOnly,

        // The tracker pane's content (title, item text, notes, owners, links,
        // commands, the file path) goes to local clients only. A network peer
        // learns only that a non-sensitive focus has a tracker, and its counts.
        ServerMsg::TrackerBoard { .. } => ServerClass::LocalOnly,
        ServerMsg::TrackerSummary { tag, .. } => ServerClass::Focus(tag),

        // Terminal panes: a network peer gets no terminal frame at all, not
        // even metadata. Output and replay carry what a shell printed (which
        // can be production data); the rest names local paths and panes.
        ServerMsg::TerminalList { .. }
        | ServerMsg::TerminalState { .. }
        | ServerMsg::TerminalClosed(_)
        | ServerMsg::TerminalReplay { .. }
        | ServerMsg::TerminalOutput { .. }
        | ServerMsg::TerminalRemoteSummary { .. }
        | ServerMsg::TerminalRefused { .. }
        // Command staging: commands the agent proposes for a local shell.
        | ServerMsg::TerminalStagingList { .. } => ServerClass::LocalOnly,

        // Offered commands: the command text, its note and its directory. Never
        // any network peer; the daemon only ever sends them targeted, to
        // `command_offers_ui` operator connections.
        ServerMsg::CommandOffers { .. } => ServerClass::LocalOnly,

        // Run Command: the command text, its directory and its output (which
        // can be production data). Never any network peer; and the daemon
        // only ever sends them targeted, to `run_command_ui` operator
        // connections (the class alone would also admit any local peer).
        ServerMsg::RunCommandStarted { .. }
        | ServerMsg::RunCommandOutput { .. }
        | ServerMsg::RunCommandFinished { .. }
        | ServerMsg::RunCommandRefused { .. }
        | ServerMsg::RunCommandSnapshotBegin { .. }
        | ServerMsg::RunCommandSnapshotRun { .. }
        | ServerMsg::RunCommandSnapshotEnd { .. }
        | ServerMsg::RunCommandRunError { .. } => ServerClass::LocalOnly,

        // Remote shells: the vocabulary names clusters' projects and services,
        // and the confirm request and its outcome name a production target and
        // the agent's stated reason. Local clients only.
        ServerMsg::RemoteShellTargets { .. }
        | ServerMsg::RemoteShellConfirmRequest { .. }
        | ServerMsg::RemoteShellResolved { .. }
        | ServerMsg::EnvTunnelConfirmRequest { .. }
        | ServerMsg::EnvTunnelResolved { .. }
        | ServerMsg::EnvTunnelOpened { .. }
        | ServerMsg::EnvTunnelRefused { .. }
        | ServerMsg::EnvTunnelList { .. }
        | ServerMsg::EnvPolicyPreview { .. }
        | ServerMsg::EnvPolicyState { .. }
        | ServerMsg::EnvTunnelUnsanctioned { .. } => ServerClass::LocalOnly,

        ServerMsg::Activity(event) => ServerClass::Activity(event.focus_tag.as_deref()),

        // Scoped to one Mother job. A job started from a work item carries
        // its plan/title/transcript; classified by job id (no focus tag).
        ServerMsg::MotherPeek { job_id, .. } => ServerClass::Job(job_id),
        // A job queued from a work item is work data from the moment it exists,
        // whether or not its id has been registered yet.
        ServerMsg::MotherAwaitDetected(job) if job.is_work_send() => ServerClass::Sensitive,
        ServerMsg::MotherAwaitDetected(job) => ServerClass::Job(&job.id),

        // Lists whose entries are filtered/trimmed by `redact_for_network`.
        ServerMsg::FocusListResp { .. }
        | ServerMsg::FocusRegistryUpdated { .. }
        | ServerMsg::FocusCreated { .. }
        | ServerMsg::SessionListResp { .. }
        | ServerMsg::MotherJobs { .. } => ServerClass::Open,

        // A refused or ended routed attach: it carries only the tag the
        // requester itself sent and a fixed reason, and is written only to the
        // requesting connection (never broadcast, never published).
        ServerMsg::SessionAttachRefused { .. } => ServerClass::Open,

        // No Teri/Fred-derived content: handshake, liveness, counters, health
        // booleans, the withheld notice, and the knowingly-open families
        // listed above.
        ServerMsg::Welcome { .. }
        | ServerMsg::MotherStatusline(_)
        | ServerMsg::Pong
        | ServerMsg::Error { .. }
        | ServerMsg::ActivityHealth { .. }
        | ServerMsg::Withheld { .. }
        | ServerMsg::DaemonReconnected => ServerClass::Open,

        // Pairing replies are written only to the socket that asked (never
        // broadcast; a test asserts it), so they are open.
        ServerMsg::PairOffer { .. }
        | ServerMsg::Paired { .. }
        | ServerMsg::PairRefused { .. }
        | ServerMsg::Unauthorized { .. }
        | ServerMsg::DeviceUnpaired => ServerClass::Open,

        // A rotated token: like `Paired`, written only to the connection that
        // asked (its own token), never broadcast.
        ServerMsg::DeviceTokenRotated { .. } => ServerClass::Open,

        // Push replies (W13): sent only to the one paired device that asked
        // (never broadcast), and carrying counts, host names, vocabulary phrases
        // and the device's own settings.
        ServerMsg::PushSentLog { .. }
        | ServerMsg::PushWaiting { .. }
        | ServerMsg::PushDetail { .. }
        | ServerMsg::PushStatus(_) => ServerClass::Open,

        // The operator's push read-out and test result: written only to the
        // local connection that asked; never to a network or paired peer.
        ServerMsg::PushAdmin { .. } | ServerMsg::PushAdminTestResult { .. } => ServerClass::Admin,

        // Act tier replies: written only to the one paired device they are about
        // (never broadcast), and carrying its own tier, key id, accepting host
        // names and a clock reading.
        ServerMsg::DeviceActOffer { .. } | ServerMsg::DeviceActState { .. } => ServerClass::Open,
        // Where one of its own actions stands: written only to the device that
        // sent it (every live connection of that device), never broadcast, and
        // carrying an action id, a host name, a state and a reason. Never text.
        ServerMsg::DeviceActResult { .. } => ServerClass::Open,
        // A watch pairing code: written only to the one connection of the Act
        // phone that asked (never broadcast), carrying the code, a time and the
        // addresses of this primary's own listener.
        ServerMsg::DeviceWatchPairing { .. } => ServerClass::Open,

        // The roster holds device keys and the acceptance view names devices:
        // never to a network peer. The roster reaches a satellite only as an
        // uplink `server` frame the primary writes itself.
        ServerMsg::DeviceActRoster { .. } | ServerMsg::DeviceActAcceptances { .. } => {
            ServerClass::LocalOnly
        }
        // A primary's audit notice reaches a personal satellite only as an
        // uplink `server` frame; the activity log is the satellite's operator
        // app's alone.
        ServerMsg::DeviceActAudit { .. } | ServerMsg::DeviceActivity { .. } => {
            ServerClass::LocalOnly
        }
        // Who is attached to a focus and which focuses take device messages:
        // the satellite's operator app's alone.
        ServerMsg::FocusDevicePresence { .. }
        | ServerMsg::FocusDeviceGates { .. }
        | ServerMsg::DeviceSharingResult { .. }
        | ServerMsg::DeviceSharingState { .. } => {
            ServerClass::LocalOnly
        }

        // Apple TV pairing requests (names and times, never a code): local admin
        // clients on the primary only.
        ServerMsg::DeviceTvRequestsResp { .. }
        | ServerMsg::DeviceTvApproveResp { .. }
        | ServerMsg::DeviceTvProfileResp { .. }
        | ServerMsg::DeviceTvRequestsChanged { .. } => ServerClass::LocalOnly,

        // Device administration: local peers only.
        ServerMsg::DevicePairing { .. }
        | ServerMsg::DevicePairOutcome { .. }
        | ServerMsg::Devices { .. }
        | ServerMsg::DeviceRevoked { .. }
        | ServerMsg::DeviceRenamed { .. } => ServerClass::Admin,

        // A satellite's level and its refusals: see `ServerClass::SatelliteControl`.
        ServerMsg::DeviceAdminLevel { .. } | ServerMsg::DeviceAdminError { .. } => {
            ServerClass::SatelliteControl
        }

        // The primary's manual states and the answers to a personal
        // satellite's writes: written to that satellite's own uplink only,
        // never broadcast, never accepted from a satellite's publish.
        ServerMsg::PerriHiddenSync { .. }
        | ServerMsg::PerriHiddenWriteResult { .. }
        | ServerMsg::PerriHiddenHistoryResp { .. } => ServerClass::SatelliteControl,

        // Satellite bookkeeping: host names, egress and timestamps only.
        ServerMsg::Hosts { .. } | ServerMsg::HostUnavailable { .. } => ServerClass::Open,

        // A topic name and two numbers: what a connection missed (W12).
        ServerMsg::Gap { .. } => ServerClass::Open,

        // The CLI's model list and the per-agent defaults name agents and
        // models, never focus content. A request result goes only to the
        // connection that asked.
        ServerMsg::ModelCatalog { .. }
        | ServerMsg::ModelDefaults { .. }
        | ServerMsg::ModelRequestResult { .. } => ServerClass::Open,
    }
}

/// Is `msg` Teri/Fred/work data *itself* (as opposed to focus-scoped content)?
pub fn is_sensitive_server_msg(msg: &ServerMsg) -> SensitiveClass {
    match classify_server_msg(msg) {
        ServerClass::Sensitive => SensitiveClass::Sensitive,
        ServerClass::Open
        | ServerClass::Focus(_)
        | ServerClass::Job(_)
        | ServerClass::Activity(_)
        | ServerClass::LocalOnly
        | ServerClass::Admin
        | ServerClass::SatelliteControl
        | ServerClass::ActCard(_)
        | ServerClass::PerriDevice
        | ServerClass::ChangesDevice
        | ServerClass::ActText => SensitiveClass::NotSensitive,
    }
}

/// True for the targeted refusal frames a network peer is answered with.
pub fn is_refusal(msg: &ServerMsg) -> bool {
    let is_secure_refusal = |code: &str| code == "requires_secure_connection";
    match msg {
        ServerMsg::WorkDetail {
            result: WorkResult::Err(e),
            ..
        }
        | ServerMsg::StandupDay {
            result: WorkResult::Err(e),
            ..
        }
        | ServerMsg::WorkSendPreview {
            result: WorkResult::Err(e),
            ..
        }
        | ServerMsg::WorkSendResult {
            result: WorkResult::Err(e),
            ..
        } => is_secure_refusal(&e.code),
        // The refusals of the four PR hand-off verbs, which carry a code and no text.
        ServerMsg::AuthoredPrPreview {
            result: AuthoredPrResult::Err(e),
            ..
        }
        | ServerMsg::AuthoredPrNotifyResult {
            result: AuthoredPrResult::Err(e),
            ..
        }
        | ServerMsg::AuthoredPrStartSessionResult {
            result: AuthoredPrResult::Err(e),
            ..
        }
        | ServerMsg::AuthoredPrLinkResult {
            result: AuthoredPrResult::Err(e),
            ..
        }
        | ServerMsg::AuthoredPrMarkHandledResult {
            result: AuthoredPrResult::Err(e),
            ..
        }
        | ServerMsg::AuthoredPrMergeResult {
            result: AuthoredPrResult::Err(e),
            ..
        } => is_secure_refusal(&e.code),
        // The manual-state verbs' refusals: a code, no text.
        ServerMsg::PerriQueueActResult { outcome, .. }
        | ServerMsg::PerriQueueHistoryResp { outcome, .. }
        | ServerMsg::PerriHiddenWriteResult { outcome, .. }
        | ServerMsg::PerriHiddenHistoryResp { outcome, .. } => is_secure_refusal(outcome),
        ServerMsg::Error { message } => message.starts_with("requires_secure_connection"),
        ServerMsg::ModelRequestResult {
            code: Some(code), ..
        } => is_secure_refusal(code),
        // The typed refusals of the two task verbs: a refusal with no text.
        ServerMsg::SessionTaskStopResult {
            outcome: TaskStopOutcome::Refused,
            message: Some(message),
            ..
        } => message.starts_with("requires_secure_connection"),
        ServerMsg::SessionTaskOutputResult {
            outcome: TaskOutputOutcome::Refused,
            message: Some(message),
            text,
            ..
        } => text.is_empty() && message.starts_with("requires_secure_connection"),
        ServerMsg::SessionMcpResult {
            outcome: crate::ipc::protocol::McpOutcome::Refused,
            message: Some(message),
            servers: None,
            ..
        } => message.starts_with("requires_secure_connection"),
        // A refused token rotation: a closed reason and the asker's own
        // request id, written to that connection only.
        ServerMsg::DeviceAdminError { reason, .. } => {
            crate::ipc::device_hub::ROTATE_REFUSALS.contains(&reason.as_str())
        }
        // A refused archive or undo: a closed reason and the asker's own ids.
        ServerMsg::FredArchiveResult {
            ok: false,
            reason: Some(FredArchiveReason::NotOperatorApp),
            ..
        } => true,
        _ => false,
    }
}

/// May `msg` be written to a peer of this trust, on **any** path (broadcast,
/// targeted, replay)? A local peer may receive everything. A network peer
/// never receives Teri/Fred/work data, nor content scoped to a sensitive focus
/// or work-derived job, whatever topics it subscribed to (an empty list means
/// "everything", which must not include these). Runs before topic matching.
pub fn may_receive(trust: PeerTrust, msg: &ServerMsg, tags: &SensitiveTags) -> bool {
    // A card is withheld from every trust, local included: it has exactly one
    // way out, the router's targeted reply to the device that asked.
    if matches!(
        classify_server_msg(msg),
        ServerClass::ActCard(_) | ServerClass::ActText
    ) {
        return false;
    }
    // Slack's state and conversations go to the installed, pinned Mac app and to
    // no other process, local or not (a `slack_result` refusal still reaches
    // whoever asked, so a local client learns it is not the operator app).
    if matches!(
        msg,
        ServerMsg::SlackState { .. } | ServerMsg::SlackConversation { .. }
    ) && trust != PeerTrust::OperatorApp
    {
        return false;
    }
    // Ahead of the local peers' pass: the Mac app's messages are unchanged.
    if matches!(classify_server_msg(msg), ServerClass::ChangesDevice) {
        return trust == PeerTrust::Paired;
    }
    if !trust.is_network() || is_refusal(msg) {
        return true;
    }
    // A satellite is a publisher: it receives only device administration (at
    // `read_only` or above) and its own level and refusals, nothing else.
    if let PeerTrust::Satellite { admin } = trust {
        return match classify_server_msg(msg) {
            ServerClass::Admin => admin != SatelliteAdmin::Off,
            ServerClass::SatelliteControl => true,
            // Its own rotated token, at every level: only ever written to the
            // uplink that asked for it.
            _ if matches!(msg, ServerMsg::DeviceTokenRotated { .. }) => true,
            _ => false,
        };
    }
    // Pane content is as private as the stricter of its pane's focus and its
    // author's focus (T7). The stamped `local_only` is judged by the
    // classification below; an author whose focus has become sensitive since
    // tightens it here, and one that became ordinary does not relax it.
    if let ServerMsg::PaneContent {
        author: Some(author),
        ..
    } = msg
    {
        if tags.tag_is_sensitive(&author.tag) {
            return false;
        }
    }
    match classify_server_msg(msg) {
        ServerClass::Sensitive => false,
        ServerClass::Open => true,
        ServerClass::Focus(tag) => !tags.tag_is_sensitive(tag),
        ServerClass::Job(job_id) => !tags.job_is_sensitive(job_id),
        ServerClass::Activity(Some(tag)) => !tags.tag_is_sensitive(tag),
        ServerClass::Activity(None) => false,
        ServerClass::LocalOnly => false,
        // Local peers always pass (above); a satellite was handled above; any other network peer: no.
        ServerClass::Admin | ServerClass::SatelliteControl | ServerClass::ActCard(_) => false,
        // A paired iPhone or iPad only: never an unauthenticated TCP peer.
        // The satellite that built it judged its own Perri focus
        // (`uplink::device_perri_gate`); this Mac's registry says nothing of it.
        ServerClass::PerriDevice | ServerClass::ChangesDevice => trust == PeerTrust::Paired,
        ServerClass::ActText => false,
    }
}

/// What a peer of this trust is actually sent for `msg`: `None` when it is
/// withheld, otherwise the frame (trimmed for a network peer). No peer of any
/// trust is sent the push facts of an `approval_pending` ([`without_push_facts`]).
pub fn outbound(trust: PeerTrust, msg: ServerMsg, tags: &SensitiveTags) -> Option<ServerMsg> {
    if !may_receive(trust, &msg, tags) {
        return None;
    }
    Some(match trust {
        // A paired device is the operator's own: it is disclosed conversation
        // text, redacted and capped by the one trimming both paths use.
        PeerTrust::Paired => super::chat_safe::for_device(redact_for_network_as(trust, msg, tags)),
        _ if trust.is_network() => redact_for_network_as(trust, msg, tags),
        PeerTrust::OperatorApp => without_push_facts(msg),
        // Another local process is not the operator's app: it is not told the
        // folders and switches the daemon's auto-start runs on.
        _ => without_slack_rows(without_run_facts(without_push_facts(msg))),
    })
}

/// A `fred_state` without its Slack rows (and every other frame as it is).
/// Slack rows carry message text and sender names, which only the verified Mac
/// app is sent (like `slack_state`); another local process keeps the mail and
/// calendar rows and the counts. Mail rows are not touched here.
pub fn without_slack_rows(mut msg: ServerMsg) -> ServerMsg {
    if let ServerMsg::FredState {
        needs_you: Some(needs_you),
        ..
    } = &mut msg
    {
        needs_you
            .rows
            .retain(|r| r.source != crate::data::fred_needs_you::FredSourceKind::Slack);
    }
    msg
}

/// A focus list frame without `cwd` and `keep_running` (the operator's app's
/// run facts, `docs/session-autostart.md`). Every other frame is returned as it
/// is.
pub fn without_run_facts(msg: ServerMsg) -> ServerMsg {
    fn strip(metas: &mut [FocusMeta]) {
        for m in metas {
            m.cwd = None;
            m.keep_running = None;
        }
    }
    match msg {
        ServerMsg::FocusListResp { mut focuses, host } => {
            strip(&mut focuses);
            ServerMsg::FocusListResp { focuses, host }
        }
        ServerMsg::FocusRegistryUpdated { mut focuses, host } => {
            strip(&mut focuses);
            ServerMsg::FocusRegistryUpdated { focuses, host }
        }
        ServerMsg::FocusCreated { mut meta, host } => {
            strip(std::slice::from_mut(&mut meta));
            ServerMsg::FocusCreated { meta, host }
        }
        other => other,
    }
}

/// An `approval_pending` without the four facts a personal satellite stamps for
/// the primary's push engine (device approvals slice 2): rebuilt with them
/// `false`/`None`; a `decision_request` without `devices_may_answer` and
/// `you_may_answer`. Every other frame is returned as it is. Only the in-process
/// push engine, which reads the broadcast channel, ever sees the facts.
pub fn without_push_facts(msg: ServerMsg) -> ServerMsg {
    match msg {
        ServerMsg::ApprovalPending {
            tag, count, host, ..
        } => ServerMsg::ApprovalPending {
            tag,
            count,
            host,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        },
        // A decision's host-side facts: only the in-process push engine and the
        // primary's own routing read them, never a peer.
        ServerMsg::DecisionRequest {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            context_pane_id,
            host,
            deadline,
            agent_class,
            operator_presence,
            repo,
            repo_owner,
            stays_on_host,
            ..
        } => ServerMsg::DecisionRequest {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            context_pane_id,
            host,
            deadline,
            agent_class,
            operator_presence,
            repo,
            repo_owner,
            devices_may_answer: false,
            stays_on_host,
            you_may_answer: false,
        },
        other => other,
    }
}

/// What the operator's **personal** satellite may publish, and what the
/// primary's ingest check holds a personal host's frame to: the frame a paired
/// device would be sent. Named so the uplink and the router cannot pick a
/// trust (and so a disclosure rule) by accident: a new caller that wants
/// something stricter or looser has to say so.
pub fn outbound_for_personal_host(msg: ServerMsg, tags: &SensitiveTags) -> Option<ServerMsg> {
    outbound(PeerTrust::Paired, msg, tags)
}

// ── client → server classification ───────────────────────────────────────────

pub use super::uplink_redact::{is_uplink_metadata_shape, redact_for_uplink_metadata};

/// What a satellite's uplink may send the primary: its handshake, topic
/// selection, `Ping`, and the device-administration verbs (which
/// `DeviceHub::dispatch` then judges per level; `DeviceUnpairSelf` is a
/// phone's verb and is not here), and `DeviceRotateToken` for its own token. Everything else, in particular every
/// routable read verb, is refused before it reaches `handle_client_msg`, the
/// router or any other dispatch: a satellite publishes, it does not consume
/// another host's state.
pub fn satellite_allowed(msg: &ClientMsg) -> bool {
    matches!(
        msg,
        ClientMsg::Hello { .. }
            | ClientMsg::Subscribe { .. }
            | ClientMsg::Ping
            | ClientMsg::DeviceList { .. }
            | ClientMsg::DeviceRevoke { .. }
            | ClientMsg::DevicePairStart { .. }
            | ClientMsg::DevicePairCancel { .. }
            | ClientMsg::DeviceSetAdmin { .. }
            | ClientMsg::DeviceSetTier { .. }
            | ClientMsg::DeviceAcceptancesReport { .. }
            // A personal satellite's manual-state write and history read,
            // forwarded to the primary that keeps the states. The primary
            // then also checks the satellite's egress (a work satellite is
            // refused `not_on_this_mac`).
            | ClientMsg::PerriHiddenWrite { .. }
            | ClientMsg::PerriHiddenHistory { .. }
            // Its own token, over TLS (judged by `DeviceHub::dispatch`).
            | ClientMsg::DeviceRotateToken { .. }
    )
}

/// May a paired device of `kind` send `msg`? Consulted for every message from
/// a `Paired` peer with a device id, before any other dispatch. A kind that is
/// not `read_only` is allowed everything (its verbs are judged where they were
/// always judged); a `read_only` kind may subscribe, read the lists and
/// unpair itself, and is refused every other verb whatever its tier: every
/// answer, action, send, interrupt, control, attach, `device_act_*` and
/// device-admin request. Default-deny: a new verb is refused for a read-only
/// kind until it is listed here.
pub fn kind_allows(kind: crate::ipc::devices::DeviceKind, msg: &ClientMsg) -> bool {
    if !kind.rules().read_only {
        return true;
    }
    matches!(
        msg,
        ClientMsg::Hello { .. }
            | ClientMsg::Subscribe { .. }
            | ClientMsg::Ping
            | ClientMsg::SessionList { .. }
            | ClientMsg::FocusList { .. }
            | ClientMsg::DeviceUnpairSelf
    )
}

/// May a peer of this trust defer, ignore, hold or unhide a PR in the Perri
/// queue, or read a PR's manual-state history (`PerriQueueAct`,
/// `PerriQueueHistory`)?  The verified Mac app only: it is recorded as the
/// operator on this Mac.  A paired device gets its own path later (the device
/// Act), never this one.  Exhaustive, so a new trust kind is decided here.
pub fn perri_queue_verb_allowed(trust: PeerTrust) -> bool {
    match trust {
        PeerTrust::OperatorApp => true,
        PeerTrust::LocalOther
        | PeerTrust::Tcp
        | PeerTrust::Paired
        | PeerTrust::Satellite { .. }
        | PeerTrust::Routed => false,
    }
}

/// What a network (TCP) peer may do with a client-to-daemon message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    /// Read-only, or no side effect on any session, job, decision, registry or
    /// process. Still subject to [`targets_sensitive_session`].
    Allowed,
    /// Refused with `requires_secure_connection`, before any dispatch.
    Refused,
}

/// The network-peer policy: **a network peer is read-only until the listener is
/// authenticated.** Default-deny: a request is [`NetworkPolicy::Allowed`] only
/// if it is listed in the first arm below, and a variant added to `ClientMsg`
/// must be classified here (the match has no wildcard) *and* in the
/// allow-list-exactness test in this module. Add a verb to the allow list only
/// with a security argument: it must not mutate state, start/drive/kill a
/// process or session, answer a prompt/decision/permission, act on a Mother job
/// or a PR, rewrite the registry, close a pane or inject text, and must not
/// return Teri/Fred-derived data (see [`targets_sensitive_session`]).
///
/// The `Pty*` verbs are retired tombstones (R2): the daemon no longer hosts PTYs,
/// so every one is answered with `pty_host_removed` and does nothing. They keep
/// their entries below (and their ordinals) so the table stays stable; the
/// reasons given for them are historical.
///
/// Why each allowed verb is safe:
/// * `Hello`/`Subscribe`/`Ping`: handshake and topic selection; the outbound
///   filter ([`outbound`]) already withholds sensitive frames.
/// * `SessionList`/`FocusList`/`PtyList`: snapshots, redacted for network peers.
/// * `SessionAttach`/`ActivitySnapshotRequest`: read a session's transcript or
///   activity; refused for a sensitive tag by [`targets_sensitive_session`].
/// * `SessionDetach`/`PtyDetach`: release the peer's own attachment only (a no-op
///   for a peer that is not the attached client).
/// * `ModelCatalogRequest`/`ModelDefaultsRequest`: read the CLI's model list and
///   the per-agent defaults (agent and model names only).
/// * `SessionModelGet`: read one focus's model; refused for a sensitive tag by
///   [`targets_sensitive_session`].
///
/// Everything else is refused, notably: `MotherResume` and every
/// `MotherAction` (feeds attacker text to a job's agent, or cancels/retries it),
/// every `PerriAction` (`approve` posts a GitHub review with the user's
/// credentials), every `DecisionAnswer` (the answer is returned to the asking
/// agent as a trusted tool result), `FocusRegistryPush`, `PtyKill`, `ClosePane`,
/// `SessionControl`, `SessionInterrupt`, `SessionAnswerPermission`,
/// `SessionSend`, `SessionSpawn`, `PtySpawn`, `PtyAttach` (it takes the PTY's
/// single attachment slot from the Mac client and kills its live stream, so it
/// is not read-only), `PtyInput`, `PtyResize`, every model mutation
/// (`SessionModelSet`, `ModelDefaultSet` and `ModelCatalogRefresh`, which
/// starts a process),
/// `RenderedShape` (it overwrites what `get_view_state` reports to agents),
/// `DescribedInterfaceDrawn` (a renderer's report of the interface version it
/// drew; a paired device's is taken by `drawn_reports::dispatch` before this
/// policy applies and changes only that device's own render-state rows, and it
/// is not `Allowed` because this list is every network peer, including an
/// unauthenticated TCP one) and
/// the work/picks/seed verbs, and every `Terminal*` verb (open, attach, detach,
/// input, resize, close, restart, refusal report: a terminal is the operator
/// app's alone). An iOS client over the LAN is therefore read-only until
/// authentication exists.
pub fn network_policy(msg: &ClientMsg) -> NetworkPolicy {
    match msg {
        ClientMsg::Hello { .. }
        | ClientMsg::Subscribe { .. }
        | ClientMsg::Ping
        | ClientMsg::SessionList { .. }
        | ClientMsg::SessionAttach { .. }
        | ClientMsg::SessionDetach { .. }
        | ClientMsg::PtyList
        | ClientMsg::PtyDetach { .. }
        | ClientMsg::FocusList { .. }
        | ClientMsg::ActivitySnapshotRequest { .. }
        | ClientMsg::ModelCatalogRequest {}
        | ClientMsg::SessionModelGet { .. }
        | ClientMsg::ModelDefaultsRequest {} => NetworkPolicy::Allowed,

        ClientMsg::PtySpawn { .. }
        | ClientMsg::PtyAttach { .. }
        | ClientMsg::PtyInput { .. }
        | ClientMsg::PtyResize { .. }
        | ClientMsg::PtyKill { .. }
        | ClientMsg::SessionSpawn { .. }
        | ClientMsg::SessionSend { .. }
        | ClientMsg::SessionInterrupt { .. }
        | ClientMsg::SessionControl { .. }
        | ClientMsg::SessionAnswerPermission { .. }
        | ClientMsg::ClosePane { .. }
        | ClientMsg::FocusRegistryPush { .. }
        | ClientMsg::MotherAction { .. }
        | ClientMsg::MotherResume { .. }
        | ClientMsg::PerriAction { .. }
        | ClientMsg::DecisionAnswer { .. }
        | ClientMsg::ApprovalAnswer { .. }
        | ClientMsg::ApprovalRevokeSessionRule { .. }
        | ClientMsg::ApprovalRemoveRule { .. }
        | ClientMsg::ApprovalRulesKeep { .. }
        | ClientMsg::ApprovalRulesDiscard { .. }
        // Opens views in a focus's panes: the operator's own client only.
        | ClientMsg::TrackerOpenLink { .. }
        // Writes the board as the user (`pane (you)`): the operator app's alone.
        | ClientMsg::TrackerEdit { .. }
        | ClientMsg::ApprovalRefusalReport { .. }
        // Read the audit log, which holds full tool inputs: operator app only.
        | ClientMsg::ApprovalsLogQuery { .. }
        | ClientMsg::ApprovalsLogEntry { .. }
        // Resends or drops a session's held message: it writes to a session.
        | ClientMsg::ClaudeLoginAction { .. }
        // Watches a session's queued messages (their text), and takes one back
        // or removes it: the operator app's alone.
        | ClientMsg::SessionQueueWatch { .. }
        | ClientMsg::SessionQueueTakeBack { .. }
        | ClientMsg::SessionQueueRemove { .. }
        // Acts on a document pane (Huey's setup, regenerate, verdicts): operator app only.
        | ClientMsg::PaneAction { .. }
        | ClientMsg::RenderedShape { .. }
        | ClientMsg::WorkDetailRequest { .. }
        | ClientMsg::StandupDayRequest { .. }
        | ClientMsg::WorkRefresh { .. }
        | ClientMsg::PicksRefresh { .. }
        | ClientMsg::WorkSendPreviewRequest { .. }
        | ClientMsg::WorkSend { .. }
        | ClientMsg::FredSeed { .. }
        | ClientMsg::FredArchiveConsent { .. }
        // Slack: the operator app's alone (the daemon checks the trust again).
        | ClientMsg::SlackConversationRequest { .. }
        | ClientMsg::SlackMarkRead { .. }
        | ClientMsg::FredArchive { .. }
        | ClientMsg::FredUndoArchive { .. }
        | ClientMsg::SlackSignIn { .. }
        | ClientMsg::SlackSignOut { .. }
        | ClientMsg::ModelCatalogRefresh {}
        | ClientMsg::SessionModelSet { .. }
        | ClientMsg::ModelDefaultSet { .. }
        // Stops a background task, and reads a task's output: neither is
        // ever available to a network peer.
        | ClientMsg::SessionTaskStop { .. }
        | ClientMsg::SessionTaskOutput { .. }
        // Reads and changes a session's MCP servers: the app's alone.
        | ClientMsg::SessionMcp { .. }
        // The commands a session's CLI reports (user skills, plugin names).
        | ClientMsg::SessionCommandsGet { .. }
        // The conversation history (titles, projects, first prompts): the
        // operator app's alone, never a network peer's.
        | ClientMsg::ConversationHistoryGet { .. }
        | ClientMsg::ConversationResume { .. }
        | ClientMsg::ConversationResumeRelease { .. }
        | ClientMsg::ConversationHistoryRemove { .. }
        | ClientMsg::ConversationHistoryRename { .. }
        | ClientMsg::ConversationHistoryRestore { .. }
        | ClientMsg::ConversationHistoryPurgeRemoved { .. }
        | ClientMsg::ConversationHistorySettingsSet { .. }
        // Terminal panes: type into, read, resize, close or start a shell.
        // Operator app only; a network peer never reaches the terminal arms.
        | ClientMsg::TerminalOpenLocal { .. }
        | ClientMsg::TerminalAttach { .. }
        | ClientMsg::TerminalDetach { .. }
        | ClientMsg::TerminalInput { .. }
        | ClientMsg::TerminalResize { .. }
        | ClientMsg::TerminalClose { .. }
        | ClientMsg::TerminalRestart { .. }
        | ClientMsg::TerminalKeepAlive { .. }
        | ClientMsg::TerminalRemoteSummaryRequest
        | ClientMsg::TerminalRefusalReport { .. }
        // Remote shells: ask for the vocabulary, open one, answer the confirm
        // sheet. A network peer does none of them.
        | ClientMsg::RemoteShellTargetsRequest
        | ClientMsg::RemoteShellOpen { .. }
        | ClientMsg::RemoteShellAnswer { .. }
        | ClientMsg::EnvTunnelConfirmAnswer { .. }
        | ClientMsg::EnvTunnelOpen { .. }
        | ClientMsg::EnvTunnelClose { .. }
        | ClientMsg::EnvTunnelList
        | ClientMsg::EnvPolicyReloadPreview
        | ClientMsg::EnvPolicyReloadConfirm { .. }
        // Agent follow: invite, stop, resume. A network peer does none of them.
        | ClientMsg::TerminalFollowInvite { .. }
        | ClientMsg::TerminalFollowInviteStagingOnly { .. }
        | ClientMsg::TerminalFollowStop { .. }
        | ClientMsg::TerminalFollowResume { .. }
        // Send selection: terminal text to a model. A network peer never does.
        | ClientMsg::TerminalSendSelection { .. }
        // Command staging: the insert report and the user's removals.
        | ClientMsg::TerminalStagingInserted { .. }
        | ClientMsg::TerminalStagingRemove { .. }
        | ClientMsg::TerminalStagingClear { .. }
        | ClientMsg::TerminalStagingSetEnabled { .. }
        | ClientMsg::TerminalStagingSetGlobal { .. }
        | ClientMsg::TerminalStagingUiEvent { .. }
        // Run Command: run a command on this Mac, stop one, report a refused
        // gesture. The verified app only; a network peer never.
        | ClientMsg::RunCommandStart { .. }
        | ClientMsg::RunCommandStop { .. }
        | ClientMsg::RunCommandRefusalReport { .. }
        // The offers switch: the verified app only; a network peer never.
        | ClientMsg::CommandOffersSetEnabled { .. }
        // Mother notice switches decide what wakes the user's sessions: the
        // operator app only.
        | ClientMsg::MotherNoticeSettingsSet { .. }
        // The keep-awake switch: the verified app only; a network peer never.
        | ClientMsg::KeepAwakeGet { .. }
        | ClientMsg::KeepAwakeSet { .. }
        // What the operator is looking at, and a reconcile: the verified app only.
        | ClientMsg::AuthoredPrsDemand { .. }
        | ClientMsg::AuthoredPrsRefresh { .. }
        // Telling a focus about a PR, starting one, linking one: the verified
        // app only (SP4).
        | ClientMsg::AuthoredPrPreviewRequest { .. }
        | ClientMsg::AuthoredPrNotify { .. }
        | ClientMsg::AuthoredPrStartSession { .. }
        | ClientMsg::AuthoredPrLink { .. }
        | ClientMsg::AuthoredPrMarkHandled { .. }
        // Merging a PR, irreversibly, with the operator's GitHub token: the
        // verified app only.
        | ClientMsg::AuthoredPrMerge { .. }
        // Hiding a PR from the operator's queue, and reading who did: the
        // verified app only (`perri_queue_verb_allowed`).
        | ClientMsg::PerriQueueAct { .. }
        | ClientMsg::PerriQueueHistory { .. }
        // A satellite's forwarded writes: its uplink only, never a network
        // peer's (a satellite's uplink is judged by `satellite_allowed`).
        | ClientMsg::PerriHiddenWrite { .. }
        | ClientMsg::PerriHiddenHistory { .. }
        // Pairing verbs are accepted only on a token-less pairing socket (ws.rs
        // checks before dispatch); `DeviceUnpairSelf` and `DeviceRotateToken`
        // are allowed to a `Paired` peer (and the latter to a satellite, over
        // TLS) by `DeviceHub::dispatch`, not here. Every device-admin verb is
        // refused for every network peer.
        | ClientMsg::PairCheck { .. }
        | ClientMsg::Pair { .. }
        | ClientMsg::DeviceUnpairSelf
        | ClientMsg::DeviceRotateToken { .. }
        | ClientMsg::DevicePairStart { .. }
        | ClientMsg::DevicePairCancel { .. }
        | ClientMsg::DeviceList { .. }
        | ClientMsg::DeviceRevoke { .. }
        | ClientMsg::DeviceRename { .. }
        | ClientMsg::DeviceSetAdmin { .. }
        | ClientMsg::DeviceTvRequests { .. }
        | ClientMsg::DeviceTvApprove { .. }
        | ClientMsg::DeviceTvDeny { .. }
        | ClientMsg::DeviceTvSetLevel { .. }
        | ClientMsg::DeviceTvProfile { .. }
        // Act tier (slice 1). The confirm is a paired phone's, handled by
        // `DeviceHub::act_dispatch` for `(Paired, Some(device_id))` only.
        | ClientMsg::DeviceActConfirm { .. }
        // Raising or withdrawing Act is device administration: local peers and
        // a satellite's uplink (judged by `DeviceHub::dispatch_satellite`).
        | ClientMsg::DeviceSetTier { .. }
        // Accepting a device on this Mac is the verified Mac app's alone,
        // answered by the satellite's own daemon, never by a network peer.
        | ClientMsg::DeviceActAccept { .. }
        | ClientMsg::DeviceActAcceptancesGet { .. }
        // A satellite's uplink report, judged in `dispatch_satellite`; no other
        // network peer may send it.
        | ClientMsg::DeviceAcceptancesReport { .. }
        // Act tier (slice 2): a paired phone's signed send and stop and its
        // status read, handled by `DeviceHub::act_dispatch` for
        // `(Paired, Some(device_id))` only; every other peer is refused (and
        // `handle_client_msg` refuses them for every peer that reaches it).
        | ClientMsg::DeviceActSend { .. }
        | ClientMsg::DeviceActStop { .. }
        | ClientMsg::DeviceActStatus { .. }
        // Agent visuals: a paired iPhone or iPad's Show, handled by
        // `visual_relay::dispatch` for `(Paired, Some(device_id))` only.
        | ClientMsg::VisualShow { .. }
        // An answer to a question is a signed action like the others; a device
        // has no verb that answers a tool-permission prompt.
        | ClientMsg::DeviceActAnswer { .. }
        // An Allow once / Deny of a held tool-permission prompt is a signed
        // action too: checked on the primary, then by the satellite.
        | ClientMsg::DeviceActApprove { .. }
        // A device's answer to an open decision: signed, checked on the primary
        // and again by the satellite.
        | ClientMsg::DeviceActDecide { .. }
        // A device's signed change to the Perri queue: no session is named; the
        // primary runs it itself.
        | ClientMsg::DeviceActPerriQueue { .. }
        // Perri from devices: a signed Start review and a signed answer to one
        // of her decisions, checked on the primary and again by the satellite,
        // and the read of one drafted review's text (routed to the satellite
        // for the one Act device that asked). All taken by `act_dispatch` for
        // `(Paired, Some(device_id))` only.
        | ClientMsg::DeviceActPerriStart { .. }
        | ClientMsg::DeviceActPerriDecide { .. }
        | ClientMsg::PerriReviewRead { .. }
        // A paired iPhone or iPad looking at open PRs: only changes how often
        // GitHub is asked. Taken by `DeviceHub::dispatch_on` for
        // `(Paired, Some(device_id))` only.
        | ClientMsg::ChangesWatch { .. }
        // Auto mode from a device, by the same hook: a signed arm or keep-on
        // (an accepted Act iPhone or iPad, a personal Mac), and the unsigned
        // off (any paired iPhone or iPad, any Mac), the one unsigned device verb
        // that changes a satellite, and it can only stop auto mode.
        | ClientMsg::DeviceActPerriAuto { .. }
        | ClientMsg::DevicePerriAutoOff { .. }
        // A new session from a device: the read of what it may be started with
        // (routed to the satellite) and the signed create, by the same hook.
        | ClientMsg::NewSessionOptionsGet { .. }
        | ClientMsg::DeviceActSessionCreate { .. }
        // The "New sessions from devices" switch: the operator app's alone.
        | ClientMsg::DeviceSessionsSet { .. }
        | ClientMsg::DeviceSessionsGet { .. }
        // Auto mode's own verbs: this Mac's local peers.
        | ClientMsg::PerriAutoGet { .. }
        | ClientMsg::PerriAutoSet { .. }
        | ClientMsg::PerriAutoLog { .. }
        // The "Perri from devices" switch: the operator app's alone.
        | ClientMsg::DevicePerriSet { .. }
        | ClientMsg::DevicePerriGet { .. }
        // A phone's signed request for a watch pairing code: the same hook, for
        // a `Paired` peer that holds Act only.
        | ClientMsg::DeviceActPairWatch { .. }
        // The Mac's per-focus switch: the satellite's operator app's alone.
        | ClientMsg::FocusDeviceSendSet { .. }
        // The "Approvals from devices" switch: the same.
        | ClientMsg::DeviceApprovalsSet { .. }
        | ClientMsg::DeviceApprovalsGet { .. }
        // The "Decisions from devices" switch: the same.
        | ClientMsg::DeviceDecisionsSet { .. }
        | ClientMsg::DeviceDecisionsGet { .. }
        // Perri's review decisions: the operator app's alone.
        | ClientMsg::PerriDecisionsGet { .. }
        | ClientMsg::PerriDecisionAnswer { .. }
        // Perri's headless run: the operator app's alone.
        | ClientMsg::PerriRunStart { .. }
        | ClientMsg::PerriRunStop { .. }
        | ClientMsg::PerriRunGet { .. }
        // Device sharing: the operator app's alone; no network peer may ask or change it.
        | ClientMsg::DeviceSharingGet { .. }
        | ClientMsg::DeviceSharingSet { .. }
        | ClientMsg::SessionSharingSet { .. }
        // A satellite's Device activity log: its operator app's alone.
        | ClientMsg::DeviceActivityQuery { .. }
        // The four push verbs are a paired phone's, scoped to its own device
        // record, and are handled by the push engine's pre-dispatch hook for
        // `(Paired, Some(device_id))` only (W13); `OperatorPresence` is the
        // verified Mac app's, handled in `handle_client_msg`. Neither is a
        // network verb, so a TCP, satellite or routed peer is refused here.
        | ClientMsg::RegisterPush { .. }
        | ClientMsg::SetPushPrefs { .. }
        | ClientMsg::PushSentLog
        | ClientMsg::PushWaiting
        | ClientMsg::PushDetail { .. }
        // The operator's `push status` / `push test`: a shell on the primary's.
        | ClientMsg::PushAdminStatus { .. }
        | ClientMsg::PushAdminTest { .. }
        | ClientMsg::OperatorPresence { .. }
        // A paired device's report of what it drew (A2UI Observe), handled by
        // `drawn_reports::dispatch` for `(Paired, Some(device_id))` only; the
        // verified Mac app's is handled in `handle_client_msg`. Outside Act: it
        // starts, answers, sends and injects nothing and changes only that
        // device's own render-state rows. Not in the `Allowed` list: that list
        // is any network peer, including an unauthenticated TCP one.
        | ClientMsg::DescribedInterfaceDrawn { .. }
        // A paired iPhone's or iPad's numbers-only performance snapshot, taken
        // by `client_diag::dispatch` for `(Paired, Some(device_id))` only, and
        // the local read of what was stored: neither is a network verb.
        | ClientMsg::ClientDiagnosticsReport { .. }
        | ClientMsg::ClientDiagnosticsGet { .. } => NetworkPolicy::Refused,
    }
}

/// Is `msg` refused for a network peer whatever it names? See [`network_policy`].
pub fn refused_for_network(msg: &ClientMsg) -> bool {
    network_policy(msg) == NetworkPolicy::Refused
}

/// Does `msg` read, drive or create a session/focus (or Mother job) that
/// carries Teri/Fred data? A network peer's such request is refused with
/// `requires_secure_connection` before any side effect. Spawning is refused
/// for a sensitive tag *and* for the `fred`/`teri` agent under any tag (that
/// session would have mail/calendar/todo tools). `SessionDetach` is allowed:
/// it only releases the peer's own attachment. `DecisionAnswer` names only a
/// request id; the server resolves it to its tag (see `handle_client_msg`).
pub fn targets_sensitive_session(msg: &ClientMsg, tags: &SensitiveTags) -> bool {
    match msg {
        ClientMsg::SessionSpawn { tag, agent_name, .. } => {
            tags.focus_is_sensitive(tag, agent_name)
        }
        ClientMsg::MotherAction { job_id, .. } | ClientMsg::MotherResume { job_id, .. } => {
            tags.job_is_sensitive(job_id)
        }
        ClientMsg::SessionAttach { tag, .. }
        | ClientMsg::SessionSend { tag, .. }
        | ClientMsg::SessionInterrupt { tag }
        | ClientMsg::SessionControl { tag, .. }
        | ClientMsg::SessionAnswerPermission { tag, .. }
        | ClientMsg::ClosePane { tag, .. }
        | ClientMsg::ActivitySnapshotRequest { tag, .. }
        | ClientMsg::RenderedShape { tag, .. }
        | ClientMsg::DescribedInterfaceDrawn { tag, .. }
        | ClientMsg::SessionModelGet { tag, .. }
        | ClientMsg::SessionModelSet { tag, .. }
        | ClientMsg::ApprovalRevokeSessionRule { tag, .. }
        | ClientMsg::SessionTaskStop { tag, .. }
        | ClientMsg::SessionTaskOutput { tag, .. }
        | ClientMsg::SessionMcp { tag, .. }
        | ClientMsg::SessionCommandsGet { tag, .. }
        | ClientMsg::ClaudeLoginAction { tag, .. }
        | ClientMsg::SessionQueueWatch { tag }
        | ClientMsg::SessionQueueTakeBack { tag, .. }
        | ClientMsg::SessionQueueRemove { tag, .. }
        | ClientMsg::PaneAction { tag, .. }
        | ClientMsg::TrackerOpenLink { tag, .. }
        | ClientMsg::TrackerEdit { tag, .. } => tags.tag_is_sensitive(tag),

        ClientMsg::PairCheck { .. }
        | ClientMsg::Pair { .. }
        | ClientMsg::DeviceUnpairSelf
        | ClientMsg::DeviceRotateToken { .. }
        | ClientMsg::DevicePairStart { .. }
        | ClientMsg::DevicePairCancel { .. }
        | ClientMsg::DeviceList { .. }
        | ClientMsg::DeviceRevoke { .. }
        | ClientMsg::DeviceRename { .. }
        | ClientMsg::DeviceSetAdmin { .. }
        | ClientMsg::DeviceTvRequests { .. }
        | ClientMsg::DeviceTvApprove { .. }
        | ClientMsg::DeviceTvDeny { .. }
        | ClientMsg::DeviceTvSetLevel { .. }
        | ClientMsg::DeviceTvProfile { .. }
        // None of the five Act verbs names a session.
        | ClientMsg::DeviceActConfirm { .. }
        | ClientMsg::DeviceSetTier { .. }
        | ClientMsg::DeviceActAccept { .. }
        | ClientMsg::DeviceActAcceptancesGet { .. }
        | ClientMsg::DeviceAcceptancesReport { .. }
        // A device's action names a focus on a satellite, which judges it
        // (`Forwarder::attach_allowed`); the query names none.
        | ClientMsg::VisualShow { .. }
        | ClientMsg::DeviceActSend { .. }
        | ClientMsg::DeviceActStop { .. }
        | ClientMsg::DeviceActStatus { .. }
        | ClientMsg::DeviceActAnswer { .. }
        | ClientMsg::DeviceActApprove { .. }
        | ClientMsg::DeviceActDecide { .. }
        | ClientMsg::DeviceActPerriQueue { .. }
        | ClientMsg::DeviceActPerriStart { .. }
        | ClientMsg::DeviceActPerriDecide { .. }
        | ClientMsg::PerriReviewRead { .. }
        | ClientMsg::ChangesWatch { .. }
        | ClientMsg::DeviceActPerriAuto { .. }
        | ClientMsg::DevicePerriAutoOff { .. }
        | ClientMsg::NewSessionOptionsGet { .. }
        | ClientMsg::DeviceActSessionCreate { .. }
        | ClientMsg::DeviceSessionsSet { .. }
        | ClientMsg::DeviceSessionsGet { .. }
        | ClientMsg::PerriAutoGet { .. }
        | ClientMsg::PerriAutoSet { .. }
        | ClientMsg::PerriAutoLog { .. }
        | ClientMsg::DevicePerriSet { .. }
        | ClientMsg::DevicePerriGet { .. }
        | ClientMsg::DeviceActPairWatch { .. }
        | ClientMsg::FocusDeviceSendSet { .. }
        | ClientMsg::DeviceApprovalsSet { .. }
        | ClientMsg::DeviceApprovalsGet { .. }
        | ClientMsg::DeviceDecisionsSet { .. }
        | ClientMsg::DeviceDecisionsGet { .. }
        // Perri's review decisions: the operator app's alone.
        | ClientMsg::PerriDecisionsGet { .. }
        | ClientMsg::PerriDecisionAnswer { .. }
        // Perri's headless run: the operator app's alone.
        | ClientMsg::PerriRunStart { .. }
        | ClientMsg::PerriRunStop { .. }
        | ClientMsg::PerriRunGet { .. }
        | ClientMsg::DeviceSharingGet { .. }
        | ClientMsg::DeviceSharingSet { .. }
        | ClientMsg::SessionSharingSet { .. }
        | ClientMsg::DeviceActivityQuery { .. }
        | ClientMsg::RegisterPush { .. }
        | ClientMsg::SetPushPrefs { .. }
        | ClientMsg::PushSentLog
        | ClientMsg::PushWaiting
        | ClientMsg::PushDetail { .. }
        | ClientMsg::PushAdminStatus { .. }
        | ClientMsg::PushAdminTest { .. }
        | ClientMsg::OperatorPresence { .. }
        | ClientMsg::Hello { .. }
        | ClientMsg::Subscribe { .. }
        | ClientMsg::Ping
        | ClientMsg::PtySpawn { .. }
        | ClientMsg::PtyAttach { .. }
        | ClientMsg::PtyDetach { .. }
        | ClientMsg::PtyInput { .. }
        | ClientMsg::PtyResize { .. }
        | ClientMsg::PtyKill { .. }
        | ClientMsg::PtyList
        | ClientMsg::SessionDetach { .. }
        | ClientMsg::SessionList { .. }
        | ClientMsg::FocusRegistryPush { .. }
        | ClientMsg::FocusList { .. }
        | ClientMsg::PerriAction { .. }
        | ClientMsg::DecisionAnswer { .. }
        // Name a request id (or none), never a tag; refused for a network peer anyway.
        | ClientMsg::ApprovalAnswer { .. }
        | ClientMsg::ApprovalRefusalReport { .. }
        // Persisted rules name a rule id or a file hash, never a tag; refused for a network peer anyway.
        | ClientMsg::ApprovalRemoveRule { .. }
        | ClientMsg::ApprovalRulesKeep { .. }
        | ClientMsg::ApprovalRulesDiscard { .. }
        // The log names no session (an optional focus filter, not a target).
        | ClientMsg::ApprovalsLogQuery { .. }
        | ClientMsg::ApprovalsLogEntry { .. }
        | ClientMsg::WorkDetailRequest { .. }
        | ClientMsg::StandupDayRequest { .. }
        | ClientMsg::WorkRefresh { .. }
        | ClientMsg::PicksRefresh { .. }
        | ClientMsg::WorkSendPreviewRequest { .. }
        | ClientMsg::WorkSend { .. }
        | ClientMsg::FredSeed { .. }
        | ClientMsg::FredArchiveConsent { .. }
        | ClientMsg::SlackConversationRequest { .. }
        | ClientMsg::SlackMarkRead { .. }
        | ClientMsg::FredArchive { .. }
        | ClientMsg::FredUndoArchive { .. }
        | ClientMsg::SlackSignIn { .. }
        | ClientMsg::SlackSignOut { .. }
        | ClientMsg::ModelCatalogRequest {}
        | ClientMsg::ModelCatalogRefresh {}
        | ClientMsg::ModelDefaultsRequest {}
        | ClientMsg::ModelDefaultSet { .. }
        // Name a terminal or a focus tag, but are refused for a network peer
        // whatever they name.
        | ClientMsg::TerminalOpenLocal { .. }
        | ClientMsg::TerminalAttach { .. }
        | ClientMsg::TerminalDetach { .. }
        | ClientMsg::TerminalInput { .. }
        | ClientMsg::TerminalResize { .. }
        | ClientMsg::TerminalClose { .. }
        | ClientMsg::TerminalRestart { .. }
        | ClientMsg::TerminalKeepAlive { .. }
        | ClientMsg::TerminalRemoteSummaryRequest
        | ClientMsg::TerminalRefusalReport { .. }
        | ClientMsg::RemoteShellTargetsRequest
        | ClientMsg::RemoteShellOpen { .. }
        | ClientMsg::RemoteShellAnswer { .. }
        | ClientMsg::EnvTunnelConfirmAnswer { .. }
        | ClientMsg::EnvTunnelOpen { .. }
        | ClientMsg::EnvTunnelClose { .. }
        | ClientMsg::EnvTunnelList
        | ClientMsg::EnvPolicyReloadPreview
        | ClientMsg::EnvPolicyReloadConfirm { .. }
        | ClientMsg::TerminalFollowInvite { .. }
        | ClientMsg::TerminalFollowInviteStagingOnly { .. }
        | ClientMsg::TerminalFollowStop { .. }
        | ClientMsg::TerminalFollowResume { .. }
        | ClientMsg::TerminalSendSelection { .. }
        | ClientMsg::TerminalStagingInserted { .. }
        | ClientMsg::TerminalStagingRemove { .. }
        | ClientMsg::TerminalStagingClear { .. }
        | ClientMsg::TerminalStagingSetEnabled { .. }
        | ClientMsg::TerminalStagingSetGlobal { .. }
        | ClientMsg::TerminalStagingUiEvent { .. }
        | ClientMsg::RunCommandStart { .. }
        | ClientMsg::RunCommandStop { .. }
        | ClientMsg::RunCommandRefusalReport { .. }
        | ClientMsg::CommandOffersSetEnabled { .. }
        // Names a focus tag, but is refused for a network peer whatever it names.
        | ClientMsg::MotherNoticeSettingsSet { .. }
        | ClientMsg::KeepAwakeGet { .. }
        | ClientMsg::KeepAwakeSet { .. }
        // Name a conversation id, never a session; refused for a network peer anyway.
        | ClientMsg::ConversationHistoryGet { .. }
        | ClientMsg::ConversationResume { .. }
        | ClientMsg::ConversationResumeRelease { .. }
        | ClientMsg::ConversationHistoryRemove { .. }
        | ClientMsg::ConversationHistoryRename { .. }
        | ClientMsg::ConversationHistoryRestore { .. }
        | ClientMsg::ConversationHistoryPurgeRemoved { .. }
        | ClientMsg::ConversationHistorySettingsSet { .. }
        // Name no session; refused for a network peer anyway.
        | ClientMsg::AuthoredPrsDemand { .. }
        | ClientMsg::AuthoredPrsRefresh { .. }
        | ClientMsg::AuthoredPrPreviewRequest { .. }
        | ClientMsg::AuthoredPrNotify { .. }
        | ClientMsg::AuthoredPrStartSession { .. }
        | ClientMsg::AuthoredPrLink { .. }
        | ClientMsg::AuthoredPrMarkHandled { .. }
        | ClientMsg::AuthoredPrMerge { .. }
        // Name a PR, never a session or focus.
        | ClientMsg::PerriQueueAct { .. }
        | ClientMsg::PerriQueueHistory { .. }
        | ClientMsg::PerriHiddenWrite { .. }
        | ClientMsg::PerriHiddenHistory { .. }
        // Name a device, never a session or focus.
        | ClientMsg::ClientDiagnosticsReport { .. }
        | ClientMsg::ClientDiagnosticsGet { .. } => false,
    }
}

/// Must a network peer's `msg` be refused? Yes unless it is on the allow list
/// ([`network_policy`]) and does not name a sensitive session.
pub fn refuse_for_network(msg: &ClientMsg, tags: &SensitiveTags) -> bool {
    refused_for_network(msg) || targets_sensitive_session(msg, tags)
}

// ── trimming for network peers ───────────────────────────────────────────────

/// Longest focus `label` a network peer is sent, in characters (a Jira key or
/// a short doc title; longer is cut with a trailing `…`).
pub const FOCUS_LABEL_MAX_CHARS: usize = 80;
/// Longest `session_summary` a network peer is sent, in characters: one line.
pub const FOCUS_SUMMARY_MAX_CHARS: usize = 240;

/// Stands in for a focus text the redactor cannot settle on; see [`disclosable_text`].
const UNSTABLE_TEXT_MARKER: &str = "[redacted: unstable-text]";

/// What a disclosed focus text becomes: the secret redactor (the one used for
/// followed-terminal and transcript text) over the whole text, then one line
/// (runs of whitespace become a space), then at most `max` characters (the
/// last is `…` when cut), `None` if nothing is left. A fixed point, which the
/// primary's ingest check (unchanged by the network filter) relies on: the cut
/// can create a secret the first pass did not match (a 20-character key cut
/// at 19 plus `…` now ends a pattern), so the pass is repeated until nothing
/// changes. If it does not settle within the bound (the redactor is not
/// idempotent on every input of its own: `Authorization: Bearer <token>`
/// redacts to `Authorization: Bearer [redacted: bearer-token]`, whose marker
/// it then redacts again, growing each pass) the text is replaced by
/// [`UNSTABLE_TEXT_MARKER`], a fixed point, rather than sent in a form the
/// primary would refuse; the frame carrying it then survives.
pub fn disclosable_text(text: &str, max: usize) -> Option<String> {
    const MAX_PASSES: usize = 6;
    let mut current = text.to_owned();
    for _ in 0..MAX_PASSES {
        let next = disclosable_pass(&current, max)?;
        if next == current {
            return Some(next);
        }
        current = next;
    }
    Some(UNSTABLE_TEXT_MARKER.to_owned())
}

fn disclosable_pass(text: &str, max: usize) -> Option<String> {
    let (redacted, _) = crate::terminal::redact::Redactor::new().redact(text);
    let one_line = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.is_empty() {
        return None;
    }
    if one_line.chars().count() <= max {
        return Some(one_line);
    }
    let mut cut: String = one_line.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    Some(cut)
}

/// Strip from a focus's metadata what a network peer must not see: the
/// absolute project path; the work-item label (a Jira key or doc title) and
/// the first-user-message summary (seeded context), unless `disclose_text`
/// (the operator's own devices, see [`PeerTrust::discloses_focus_text`]), in
/// which case they are redacted and bounded; and, for a sensitive focus, the
/// label and summary whatever the peer, the agent-supplied title and the tag
/// (the tag of a work-derived focus is a slug of that title). A built-in
/// `fred`/`teri` tag is public.
fn redact_meta(meta: &mut FocusMeta, tags: &SensitiveTags, disclose_text: bool) {
    meta.project_path = None;
    // Run facts for the daemon's auto-start: a folder and a switch, for the
    // operator's app only.
    meta.cwd = None;
    meta.started_from = None;
    meta.keep_running = None;
    let sensitive = tags.focus_is_sensitive(&meta.tag, &meta.agent_name);
    if disclose_text && !sensitive {
        meta.label = meta
            .label
            .take()
            .and_then(|l| disclosable_text(&l, FOCUS_LABEL_MAX_CHARS));
        meta.session_summary = meta
            .session_summary
            .take()
            .and_then(|s| disclosable_text(&s, FOCUS_SUMMARY_MAX_CHARS));
    } else {
        meta.label = None;
        meta.session_summary = None;
    }
    if sensitive {
        meta.display_name = meta.agent_name.clone();
        // Only the exact built-in names are public. Every other sensitive tag
        // (registered, alias-looking, or sensitive because the registry is
        // unreadable) is replaced, never passed through.
        if meta.tag != "fred" && meta.tag != "teri" {
            meta.tag = tags.opaque_tag(&meta.tag);
        }
    }
}

/// Trim an otherwise-deliverable frame for a network peer; see
/// [`redact_meta`], plus: session and Mother-job lists drop their sensitive
/// entries, and model frames lose the budget posture, the last request and
/// the agents' declared models and configured defaults.
///
/// This is the strictest form: no label or summary (an unauthenticated peer).
/// [`redact_for_network_as`] is the one that discloses them to a trust that may.
pub fn redact_for_network(msg: ServerMsg, tags: &SensitiveTags) -> ServerMsg {
    redact_frame(msg, tags, false)
}

/// [`redact_for_network`] for a peer of this trust: the focus `label` and
/// `session_summary` survive (redacted and bounded) only where
/// [`PeerTrust::discloses_focus_text`] says so.
pub fn redact_for_network_as(trust: PeerTrust, msg: ServerMsg, tags: &SensitiveTags) -> ServerMsg {
    redact_frame(msg, tags, trust.discloses_focus_text())
}

fn redact_frame(msg: ServerMsg, tags: &SensitiveTags, disclose_text: bool) -> ServerMsg {
    fn redact_all(
        mut metas: Vec<FocusMeta>,
        tags: &SensitiveTags,
        disclose_text: bool,
    ) -> Vec<FocusMeta> {
        for m in &mut metas {
            redact_meta(m, tags, disclose_text);
        }
        metas
    }
    match msg {
        ServerMsg::FocusListResp { focuses, host } => ServerMsg::FocusListResp {
            focuses: redact_all(focuses, tags, disclose_text),
            host,
        },
        ServerMsg::FocusRegistryUpdated { focuses, host } => ServerMsg::FocusRegistryUpdated {
            focuses: redact_all(focuses, tags, disclose_text),
            host,
        },
        ServerMsg::FocusCreated { mut meta, host } => {
            redact_meta(&mut meta, tags, disclose_text);
            ServerMsg::FocusCreated { meta, host }
        }
        ServerMsg::SessionListResp { mut sessions, host } => {
            sessions.retain(|s| !tags.focus_is_sensitive(&s.tag, &s.agent_name));
            ServerMsg::SessionListResp { sessions, host }
        }
        // A task list passes unchanged: it has no sensitive field by
        // construction (see `TaskMeta`, and the key-set test below).
        ServerMsg::SessionTasks { .. } => msg,
        // A tracker summary is a tag, a flag and five counts: nothing to trim.
        ServerMsg::TrackerSummary { .. } => msg,
        // The approval count carries a tag and a number (only a non-sensitive
        // focus's reaches here; see `classify_server_msg`); the push facts a
        // satellite stamped for the primary's engine are removed.
        ServerMsg::ApprovalPending { .. } | ServerMsg::DecisionRequest { .. } => {
            without_push_facts(msg)
        }
        // What a model state says beyond the model itself is not for the LAN:
        // Bishop's budget posture, and who asked for the last change.
        ServerMsg::SessionModelState(mut state) => {
            state.posture = None;
            state.last_request = None;
            ServerMsg::SessionModelState(state)
        }
        // Every agent's name and declared model, read from `~/.claude/agents`,
        // and the agents the user configured a default for (the map's keys
        // are agent names too).
        ServerMsg::ModelDefaults { .. } => ServerMsg::ModelDefaults {
            defaults: Default::default(),
            declared: Default::default(),
        },
        ServerMsg::MotherJobs { mut jobs, host } => {
            // By label as well as by id: `mother add` returns before the daemon
            // has registered the new job's id, and the job feed must not
            // include it in that gap.
            jobs.retain(|j| !j.is_work_send() && !tags.job_is_sensitive(&j.id));
            for job in &mut jobs {
                redact_job(job, tags, disclose_text);
            }
            ServerMsg::MotherJobs { jobs, host }
        }
        ServerMsg::MotherAwaitDetected(mut job) => {
            redact_job(&mut job, tags, disclose_text);
            ServerMsg::MotherAwaitDetected(job)
        }
        other => other,
    }
}

/// What a network peer may see of one Mother job. Who queued it is the
/// daemon's own knowledge: the kind and the names, never the focus tag or the
/// session prefix, and a sensitive focus's name and notice are replaced (SR6).
/// Mother's free-form failure reason is for the local app (a notice names only
/// its class). Mother's `status_line` (gate names, reasons) is free text too:
/// it survives only for a peer that [`PeerTrust::discloses_focus_text`] (the
/// operator's own paired devices), redacted for secrets and bounded; an
/// unauthenticated `Tcp` peer never gets it, so its `mother_jobs` frame is
/// what it was before the field existed.
fn redact_job(job: &mut crate::mother::MotherJob, tags: &SensitiveTags, disclose_text: bool) {
    if let Some(annotation) = &mut job.nostromo {
        annotation.redact_for_network(|tag| tags.tag_is_sensitive(tag));
    }
    job.failure_reason = None;
    job.status_line = job
        .status_line
        .take()
        .filter(|_| disclose_text)
        .and_then(|line| disclosable_text(&line, crate::mother::STATUS_LINE_MAX_CHARS));
}

/// The topics withheld from network peers, as announced in `Withheld`.
pub fn withheld_topics() -> Vec<Topic> {
    vec![Topic::Fred, Topic::Teri, Topic::Work]
}

/// The `Withheld` notice sent once to a legacy TCP peer after it subscribes.
pub fn withheld_msg() -> ServerMsg {
    withheld_msg_for(PeerTrust::Tcp)
}

/// The `Withheld` notice for a network peer of this trust: `Tcp` is told the
/// connection is not secure; a `Paired` device is told the topics are not
/// shared from this Mac in this version (Q2).
pub fn withheld_msg_for(trust: PeerTrust) -> ServerMsg {
    ServerMsg::Withheld {
        topics: withheld_topics(),
        reason: match trust {
            PeerTrust::Paired => "not_shared",
            _ => "requires_secure_connection",
        }
        .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::work::{PicksSnapshot, SourceState, SourceStatus, WorkResult, WorkSource};

    fn perri_queue_messages() -> Vec<ClientMsg> {
        vec![
            ClientMsg::PerriQueueAct {
                request_id: "r".into(),
                op: crate::ipc::protocol::PerriQueueVerb::Defer,
                repo: "example-org/app".into(),
                number: 1,
                reason: Some("later".into()),
                deferred_to: None,
                until: None,
                resurface_on_new_head: None,
                until_head_changes: None,
            },
            ClientMsg::PerriQueueHistory {
                request_id: "r".into(),
                repo: "example-org/app".into(),
                number: 1,
            },
        ]
    }

    #[test]
    fn only_the_verified_mac_app_may_change_or_read_a_prs_manual_state() {
        use crate::ipc::devices::SatelliteAdmin;
        assert!(perri_queue_verb_allowed(PeerTrust::OperatorApp));
        let others = [
            PeerTrust::LocalOther,
            PeerTrust::Tcp,
            PeerTrust::Paired,
            PeerTrust::Routed,
            PeerTrust::Satellite {
                admin: SatelliteAdmin::Full,
            },
            PeerTrust::Satellite {
                admin: SatelliteAdmin::RevokeOnly,
            },
            PeerTrust::Satellite {
                admin: SatelliteAdmin::ReadOnly,
            },
            PeerTrust::Satellite {
                admin: SatelliteAdmin::Off,
            },
        ];
        for trust in others {
            assert!(
                !perri_queue_verb_allowed(trust),
                "{trust:?} must not reach the Perri queue verbs"
            );
        }
    }

    #[test]
    fn the_perri_queue_verbs_are_refused_to_the_network_and_to_satellites_and_name_no_session() {
        let tags = SensitiveTags::in_memory();
        for msg in perri_queue_messages() {
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused);
            assert!(refused_for_network(&msg));
            assert!(!satellite_allowed(&msg));
            assert!(!targets_sensitive_session(&msg, &tags));
        }
    }

    fn a_device_perri_queue() -> ClientMsg {
        ClientMsg::DeviceActPerriQueue {
            host: "example-primary".into(),
            op: crate::ipc::protocol::PerriQueueVerb::Hold,
            repo: "example-org/app".into(),
            number: 1,
            reason: Some("parked".into()),
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
            proof: crate::ipc::act::ActProof {
                action_id: "a".into(),
                created_at_ms: 0,
                sig: "s".into(),
            },
        }
    }

    #[test]
    fn a_devices_signed_perri_queue_is_no_network_verb_and_no_satellite_may_forward_it() {
        let tags = SensitiveTags::in_memory();
        let msg = a_device_perri_queue();
        assert_eq!(network_policy(&msg), NetworkPolicy::Refused);
        assert!(refused_for_network(&msg));
        assert!(!satellite_allowed(&msg));
        // It names no session or focus, so no sensitivity rule can be what lets it by.
        assert!(!targets_sensitive_session(&msg, &tags));
        for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
            assert!(trust.is_network());
            assert!(refuse_for_network(&msg, &tags), "{trust:?}");
        }
    }

    fn perri_hidden_messages() -> Vec<ClientMsg> {
        vec![
            ClientMsg::PerriHiddenWrite {
                request_id: "r".into(),
                op: crate::ipc::protocol::PerriQueueVerb::Hold,
                repo: "example-org/app".into(),
                number: 1,
                reason: Some("later".into()),
                deferred_to: None,
                until: None,
                resurface_on_new_head: None,
                until_head_changes: None,
                actor: crate::data::perri_curation::SetBy::operator("example-satellite"),
            },
            ClientMsg::PerriHiddenHistory {
                request_id: "r".into(),
                repo: "example-org/app".into(),
                number: 1,
            },
        ]
    }

    fn perri_hidden_frames() -> Vec<ServerMsg> {
        vec![
            ServerMsg::PerriHiddenSync {
                store_revision: 3,
                entries: Vec::new(),
            },
            ServerMsg::PerriHiddenWriteResult {
                request_id: "r".into(),
                outcome: "ok".into(),
                revision: Some(4),
                group: None,
            },
            ServerMsg::PerriHiddenHistoryResp {
                request_id: "r".into(),
                entries: Vec::new(),
                outcome: "ok".into(),
            },
        ]
    }

    #[test]
    fn a_satellites_forwarded_manual_state_verbs_are_refused_to_every_network_trust_and_admitted_on_an_uplink(
    ) {
        let tags = SensitiveTags::in_memory();
        for msg in perri_hidden_messages() {
            // The network policy: refused, whatever the peer's trust.
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(refused_for_network(&msg), "{msg:?}");
            for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
                assert!(trust.is_network());
                assert!(refuse_for_network(&msg, &tags), "{trust:?} {msg:?}");
                assert!(!perri_queue_verb_allowed(trust), "{trust:?}");
            }
            // Only a satellite's own uplink carries them, and it is judged by
            // `satellite_allowed`, not by the network policy.
            assert!(satellite_allowed(&msg), "{msg:?}");
            // They name a PR, never a session or focus.
            assert!(!targets_sensitive_session(&msg, &tags));
        }
    }

    #[test]
    fn the_manual_state_frames_to_a_satellite_go_to_that_uplink_and_to_no_network_peer() {
        use crate::ipc::devices::SatelliteAdmin;
        let tags = SensitiveTags::in_memory();
        for frame in perri_hidden_frames() {
            assert!(
                matches!(classify_server_msg(&frame), ServerClass::SatelliteControl),
                "{frame:?}"
            );
            for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
                assert!(!may_receive(trust, &frame, &tags), "{trust:?} {frame:?}");
                assert!(outbound(trust, frame.clone(), &tags).is_none());
            }
            for admin in [
                SatelliteAdmin::Full,
                SatelliteAdmin::RevokeOnly,
                SatelliteAdmin::ReadOnly,
                SatelliteAdmin::Off,
            ] {
                assert!(
                    may_receive(PeerTrust::Satellite { admin }, &frame, &tags),
                    "an uplink is sent {frame:?} at {admin:?}"
                );
            }
        }
    }

    #[test]
    fn a_manual_state_answer_is_a_refusal_only_when_it_says_requires_secure_connection() {
        let result = |outcome: &str| ServerMsg::PerriHiddenWriteResult {
            request_id: "r".into(),
            outcome: outcome.into(),
            revision: None,
            group: None,
        };
        let history = |outcome: &str| ServerMsg::PerriHiddenHistoryResp {
            request_id: "r".into(),
            entries: Vec::new(),
            outcome: outcome.into(),
        };
        let answers: [&dyn Fn(&str) -> ServerMsg; 2] = [&result, &history];
        for answer in answers {
            assert!(is_refusal(&answer("requires_secure_connection")));
            assert!(!is_refusal(&answer("ok")));
            assert!(!is_refusal(&answer("not_on_this_mac")));
        }
        // The primary's set is never a refusal.
        assert!(!is_refusal(&perri_hidden_frames()[0]));
    }

    #[test]
    fn slack_rows_in_fred_state_reach_the_verified_mac_app_alone() {
        use crate::data::fred_needs_you::{
            FredSourceKind, NeedsYouKind, NeedsYouRow, NeedsYouSnapshot,
        };
        let row = |id: &str, source, kind| NeedsYouRow {
            id: id.into(),
            source,
            kind,
            title: "SECRET-MARKER-title".into(),
            from: Some("SECRET-MARKER-sender".into()),
            at: None,
            account: None,
            web_link: None,
            join_url: None,
            dimmed: false,
        };
        let frame = || {
            ServerMsg::fred_state(
                Default::default(),
                Default::default(),
                Some(NeedsYouSnapshot {
                    rows: vec![
                        row("mail:1", FredSourceKind::Mail, NeedsYouKind::UnreadMail),
                        row("slack:1", FredSourceKind::Slack, NeedsYouKind::SlackDm),
                        row(
                            "meeting:1",
                            FredSourceKind::Calendar,
                            NeedsYouKind::MeetingSoon,
                        ),
                    ],
                    count: 3,
                    ..Default::default()
                }),
                Vec::new(),
            )
        };
        let ids = |m: ServerMsg| -> Vec<String> {
            match m {
                ServerMsg::FredState { needs_you, .. } => {
                    needs_you.unwrap().rows.into_iter().map(|r| r.id).collect()
                }
                other => panic!("{other:?}"),
            }
        };
        let tags = SensitiveTags::default();
        assert_eq!(
            ids(outbound(PeerTrust::OperatorApp, frame(), &tags).unwrap()),
            ["mail:1", "slack:1", "meeting:1"]
        );
        // Every other peer that is sent a `fred_state` at all: no Slack row.
        for trust in [PeerTrust::LocalOther, PeerTrust::Routed] {
            if let Some(sent) = outbound(trust, frame(), &tags) {
                let json = serde_json::to_string(&sent).unwrap();
                assert!(!json.contains("slack:1"), "{trust:?}: {json}");
            }
        }
        assert_eq!(
            ids(outbound(PeerTrust::LocalOther, frame(), &tags).unwrap()),
            ["mail:1", "meeting:1"],
            "mail rows keep today's behaviour"
        );
    }

    #[test]
    fn dropping_slack_rows_for_another_local_process_leaves_the_archive_list() {
        use crate::data::fred_needs_you::{
            FredSourceKind, NeedsYouKind, NeedsYouRow, NeedsYouSnapshot,
        };
        use crate::ipc::fred_archive_verbs::{FredArchiveRow, FredArchiveState};
        let rows = vec![FredArchiveRow {
            message_id: "m1".into(),
            state: FredArchiveState::Pending,
        }];
        let mut frame = ServerMsg::fred_state(
            Default::default(),
            Default::default(),
            Some(NeedsYouSnapshot {
                rows: vec![NeedsYouRow {
                    id: "slack:1".into(),
                    source: FredSourceKind::Slack,
                    kind: NeedsYouKind::SlackDm,
                    title: "t".into(),
                    from: None,
                    at: None,
                    account: None,
                    web_link: None,
                    join_url: None,
                    dimmed: false,
                }],
                count: 1,
                ..Default::default()
            }),
            Vec::new(),
        );
        if let ServerMsg::FredState { archive, .. } = &mut frame {
            *archive = rows.clone();
        }
        match outbound(PeerTrust::LocalOther, frame, &SensitiveTags::default()).unwrap() {
            ServerMsg::FredState {
                needs_you, archive, ..
            } => {
                assert!(
                    needs_you.unwrap().rows.is_empty(),
                    "the Slack row is dropped"
                );
                assert_eq!(archive, rows);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn is_perri_agent_matches_the_bare_name_only() {
        for yes in ["perri", "Perri", "mother:perri", " perri "] {
            assert!(is_perri_agent(yes), "{yes}");
        }
        for no in ["perri-lens", "cody", "", "perri:cody"] {
            assert!(!is_perri_agent(no), "{no}");
        }
    }

    #[test]
    fn unix_peers_are_local_and_tcp_peers_are_network() {
        assert_eq!(
            PeerTrust::from_transport(Transport::Unix),
            PeerTrust::LocalOther
        );
        assert_eq!(PeerTrust::from_transport(Transport::Tcp), PeerTrust::Tcp);
        assert!(!PeerTrust::LocalOther.is_network());
        assert!(!PeerTrust::OperatorApp.is_network());
        assert!(PeerTrust::Tcp.is_network());
    }

    #[test]
    fn teri_fred_and_work_broadcasts_are_sensitive() {
        let status = SourceStatus {
            source: WorkSource::Jira,
            state: SourceState::Fresh,
            updated_at: None,
            reason: None,
            retry_at: None,
            count: 0,
            group_errors: vec![],
            complete: false,
        };
        let sensitive = [
            ServerMsg::TeriState {
                todos: Default::default(),
            },
            ServerMsg::fred_state(Default::default(), Default::default(), None, Vec::new()),
            ServerMsg::WorkSourceStatus { status },
            ServerMsg::WorkSnapshot {
                source: WorkSource::Todos,
                group: None,
                items: vec![],
            },
            ServerMsg::TeriPicks {
                picks: PicksSnapshot::default(),
            },
            ServerMsg::WorkDetail {
                request_id: "r".into(),
                result: WorkResult::err("x", "y"),
            },
            ServerMsg::WorkSendPreview {
                request_id: "r".into(),
                result: WorkResult::err("x", "y"),
            },
            ServerMsg::WorkSendResult {
                request_id: "r".into(),
                result: WorkResult::err("x", "y"),
            },
            ServerMsg::StandupState {
                state: crate::data::standup::loading_state(
                    chrono::NaiveDate::from_ymd_opt(2026, 12, 2).unwrap(),
                ),
            },
            ServerMsg::StandupDay {
                request_id: "r".into(),
                result: WorkResult::err("x", "y"),
            },
        ];
        for msg in &sensitive {
            assert!(is_sensitive_server_msg(msg).is_sensitive(), "{msg:?}");
            let tags = SensitiveTags::in_memory();
            assert!(!may_receive(PeerTrust::Tcp, msg, &tags), "{msg:?}");
            assert!(may_receive(PeerTrust::LocalOther, msg, &tags), "{msg:?}");
        }
    }

    #[test]
    fn a_network_peer_may_receive_only_the_fred_archive_refusal() {
        use crate::ipc::fred_archive_verbs::{FredArchiveOp, FredArchiveReason};

        let tags = SensitiveTags::in_memory();
        for (ok, reason, is_the_refusal) in [
            (true, None, false),
            (false, Some(FredArchiveReason::NeedsPermission), false),
            (false, Some(FredArchiveReason::NotOperatorApp), true),
        ] {
            let msg = ServerMsg::FredArchiveResult {
                request_id: "r".into(),
                op: FredArchiveOp::Archive,
                ok,
                reason,
                message_id: Some("m1".into()),
            };
            assert!(is_sensitive_server_msg(&msg).is_sensitive(), "{msg:?}");
            for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
                assert_eq!(
                    may_receive(trust, &msg, &tags),
                    is_the_refusal,
                    "{trust:?} {msg:?}"
                );
            }
            // The requester's own reply still arrives, a refusal included.
            for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
                assert!(may_receive(trust, &msg, &tags), "{trust:?} {msg:?}");
            }
        }
    }

    #[test]
    fn non_sensitive_broadcasts_still_reach_network_peers() {
        let msg = ServerMsg::FocusRegistryUpdated {
            focuses: vec![],
            host: None,
        };
        assert!(!is_sensitive_server_msg(&msg).is_sensitive());
        let tags = SensitiveTags::in_memory();
        assert!(may_receive(PeerTrust::Tcp, &msg, &tags));
        assert!(may_receive(PeerTrust::Tcp, &withheld_msg(), &tags));
    }

    #[test]
    fn the_new_client_requests_are_all_sensitive() {
        let sensitive = [
            ClientMsg::WorkDetailRequest {
                request_id: "r".into(),
                item_id: "i".into(),
            },
            ClientMsg::StandupDayRequest {
                request_id: "r".into(),
                date: "2026-12-02".into(),
            },
            ClientMsg::WorkRefresh {
                source: None,
                fred: false,
                fred_source: None,
                fred_reason: None,
            },
            ClientMsg::PicksRefresh {
                reason: "manual".into(),
            },
            ClientMsg::WorkSendPreviewRequest {
                request_id: "r".into(),
                item_id: "i".into(),
            },
            ClientMsg::WorkSend {
                request_id: "r".into(),
                item_id: "i".into(),
                destination: "focus".into(),
                agent: "cody".into(),
                working_directory: None,
                label: "l".into(),
                instruction: "c".into(),
                allow_duplicate: false,
            },
            ClientMsg::FredSeed {
                request_id: "r".into(),
                text: "t".into(),
            },
            ClientMsg::SlackConversationRequest {
                request_id: "r".into(),
                conversation: "C1".into(),
                thread_ts: None,
                before: None,
                limit: 20,
                operator_nonce: None,
            },
            ClientMsg::SlackMarkRead {
                request_id: "r".into(),
                conversation: "C1".into(),
                thread_ts: None,
                up_to_ts: "1700000000.000100".into(),
                operator_nonce: None,
            },
            ClientMsg::SlackSignIn {
                request_id: "r".into(),
                user_token: crate::data::slack::wire::SignInToken::new("xoxp-FAKE".into()),
                app_token: None,
                operator_nonce: None,
            },
            ClientMsg::SlackSignOut {
                request_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::FredArchive {
                request_id: "r".into(),
                message_id: crate::ipc::fred_archive_verbs::FredArchiveMessageId::Valid(
                    "m1".into(),
                ),
                committed_at_ms: 1,
                operator_nonce: None,
            },
            ClientMsg::FredUndoArchive {
                request_id: "r".into(),
                message_id: crate::ipc::fred_archive_verbs::FredArchiveMessageId::Valid(
                    "m1".into(),
                ),
                requested_at_ms: 1,
                operator_nonce: None,
            },
            ClientMsg::FredArchiveConsent {
                action: crate::data::fred_write_consent::FredArchiveConsentAction::Enable,
                operator_nonce: None,
            },
        ];
        for msg in &sensitive {
            assert!(refused_for_network(msg), "{msg:?}");
        }
        assert!(!refused_for_network(&ClientMsg::Ping));
        assert!(!refused_for_network(&ClientMsg::SessionList { host: None }));
    }

    #[test]
    fn withheld_names_fred_teri_and_work() {
        match withheld_msg() {
            ServerMsg::Withheld { topics, reason } => {
                assert_eq!(topics, vec![Topic::Fred, Topic::Teri, Topic::Work]);
                assert_eq!(reason, "requires_secure_connection");
            }
            other => panic!("expected Withheld, got {other:?}"),
        }
    }
    // ── a focus's label and summary, by kind of peer ─────────────────────────
    //
    // The operator's own devices (a paired phone, the routed read a personal
    // satellite answers, a personal satellite's published frames) are sent a
    // focus's `label` and `session_summary`, redacted, one line and bounded.
    // Everyone else is not: an unauthenticated network peer, a work
    // satellite's egress, and a sensitive focus's text whatever the peer.
    // The absolute project path is never sent to a network peer.

    /// Fake-looking credentials: the right shapes, no real secret.
    const FAKE_GH_TOKEN: &str = "ghp_FAKEfakeFAKEfake0123456789abcd";
    const FAKE_BEARER: &str = "Bearer fakeFAKE0123456789tokenvalue";

    fn text_meta(tag: &str, agent: &str, label: Option<&str>, summary: Option<&str>) -> FocusMeta {
        FocusMeta {
            initial_model: None,
            initial_effort: None,
            no_codebase: None,
            tag: tag.into(),
            display_name: "T".into(),
            agent_name: agent.into(),
            project_name: Some("Repo".into()),
            org: Some("Personal".into()),
            is_built_in: false,
            session_summary: summary.map(String::from),
            label: label.map(String::from),
            project_path: Some("/Users/x/repo".into()),
            select_for_client: None,
            cwd: None,
            keep_running: None,
            started_from: None,
        }
    }

    /// The three frames that carry a focus's metadata.
    fn focus_frames(meta: &FocusMeta) -> Vec<(&'static str, ServerMsg)> {
        vec![
            (
                "FocusCreated",
                ServerMsg::FocusCreated {
                    meta: meta.clone(),
                    host: None,
                },
            ),
            (
                "FocusRegistryUpdated",
                ServerMsg::FocusRegistryUpdated {
                    focuses: vec![meta.clone()],
                    host: None,
                },
            ),
            (
                "FocusListResp",
                ServerMsg::FocusListResp {
                    focuses: vec![meta.clone()],
                    host: None,
                },
            ),
        ]
    }

    fn metas_of(msg: &ServerMsg) -> Vec<FocusMeta> {
        match msg {
            ServerMsg::FocusCreated { meta, .. } => vec![meta.clone()],
            ServerMsg::FocusRegistryUpdated { focuses, .. }
            | ServerMsg::FocusListResp { focuses, .. } => focuses.clone(),
            other => panic!("not a focus frame: {other:?}"),
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum Peer {
        /// A paired phone/iPad (WebSocket with a device token).
        PairedDevice,
        /// A read the primary routed to a personal satellite, which the
        /// satellite answers (and the primary forwards to a paired device).
        RoutedReadOnSatellite,
        /// What a personal satellite publishes upstream.
        PersonalSatellitePublish,
        /// What a work satellite publishes upstream.
        WorkSatellitePublish,
        /// What the primary sends down a satellite's own uplink.
        SatelliteUplinkReceiver,
        /// An unauthenticated TCP peer.
        UnauthenticatedTcp,
        OperatorApp,
        LocalOther,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Sees {
        /// Label and summary survive (redacted, bounded); the path does not.
        Text,
        /// The frame arrives with no label, summary or path.
        NoText,
        /// The frame is not sent at all.
        Nothing,
        /// The frame exactly as it is (a local peer).
        Everything,
    }

    fn shown_to(peer: Peer, msg: ServerMsg, tags: &SensitiveTags) -> Option<ServerMsg> {
        match peer {
            Peer::PairedDevice => outbound(PeerTrust::Paired, msg, tags),
            Peer::RoutedReadOnSatellite => outbound(PeerTrust::Routed, msg, tags),
            Peer::PersonalSatellitePublish => outbound_for_personal_host(msg, tags),
            Peer::WorkSatellitePublish => redact_for_uplink_metadata(msg, &[7u8; 32], tags),
            Peer::SatelliteUplinkReceiver => outbound(
                PeerTrust::Satellite {
                    admin: SatelliteAdmin::Full,
                },
                msg,
                tags,
            ),
            Peer::UnauthenticatedTcp => outbound(PeerTrust::Tcp, msg, tags),
            Peer::OperatorApp => outbound(PeerTrust::OperatorApp, msg, tags),
            Peer::LocalOther => outbound(PeerTrust::LocalOther, msg, tags),
        }
    }

    fn decision_with_facts() -> ServerMsg {
        ServerMsg::DecisionRequest {
            tag: "cody-1".into(),
            request_id: "r".into(),
            prompt: "p".into(),
            detail: None,
            choices: vec![],
            context_pane_id: None,
            host: None,
            deadline: None,
            agent_class: None,
            operator_presence: None,
            repo: None,
            repo_owner: None,
            devices_may_answer: true,
            stays_on_host: Some(crate::ipc::protocol::DecisionStay::TooLong),
            you_may_answer: true,
        }
    }

    #[test]
    fn who_may_answer_a_decision_reaches_no_peer_at_any_trust() {
        let tags = SensitiveTags::in_memory();
        for peer in [
            Peer::PairedDevice,
            Peer::RoutedReadOnSatellite,
            Peer::PersonalSatellitePublish,
            Peer::WorkSatellitePublish,
            Peer::SatelliteUplinkReceiver,
            Peer::UnauthenticatedTcp,
            Peer::OperatorApp,
            Peer::LocalOther,
        ] {
            let Some(shown) = shown_to(peer, decision_with_facts(), &tags) else {
                continue;
            };
            let ServerMsg::DecisionRequest {
                devices_may_answer,
                you_may_answer,
                stays_on_host,
                ..
            } = shown
            else {
                panic!("{peer:?}: not a decision request");
            };
            assert!(!devices_may_answer, "{peer:?} was told devices_may_answer");
            assert!(!you_may_answer, "{peer:?} was told you_may_answer");
            // The reason the card stays on the Mac is for every peer that is shown the
            // card (a work host's metadata frame has no card, so says nothing).
            if !matches!(peer, Peer::WorkSatellitePublish) {
                assert_eq!(
                    stays_on_host,
                    Some(crate::ipc::protocol::DecisionStay::TooLong),
                    "{peer:?}"
                );
            }
        }
    }

    #[test]
    fn without_push_facts_clears_the_decision_facts_and_keeps_the_rest() {
        let ServerMsg::DecisionRequest {
            devices_may_answer,
            you_may_answer,
            stays_on_host,
            prompt,
            ..
        } = without_push_facts(decision_with_facts())
        else {
            panic!("a decision request");
        };
        assert!(!devices_may_answer && !you_may_answer);
        assert_eq!(
            stays_on_host,
            Some(crate::ipc::protocol::DecisionStay::TooLong)
        );
        assert_eq!(prompt, "p");
    }

    #[test]
    fn a_focus_label_and_summary_reach_only_the_peers_that_may_have_them() {
        let tags = SensitiveTags::in_memory();
        let table = [
            (Peer::PairedDevice, Sees::Text),
            (Peer::RoutedReadOnSatellite, Sees::Text),
            (Peer::PersonalSatellitePublish, Sees::Text),
            (Peer::WorkSatellitePublish, Sees::NoText),
            (Peer::SatelliteUplinkReceiver, Sees::Nothing),
            (Peer::UnauthenticatedTcp, Sees::NoText),
            (Peer::OperatorApp, Sees::Everything),
            (Peer::LocalOther, Sees::Everything),
        ];
        let meta = text_meta(
            "t",
            "cody",
            Some("PROJ-123"),
            Some("Fix the flaky router test"),
        );
        for (peer, sees) in table {
            for (frame, msg) in focus_frames(&meta) {
                let ctx = format!("{peer:?} / {frame}");
                let shown = shown_to(peer, msg.clone(), &tags);
                if sees == Sees::Nothing {
                    assert!(shown.is_none(), "{ctx}: sent {shown:?}");
                    continue;
                }
                let shown = shown.unwrap_or_else(|| panic!("{ctx}: withheld"));
                if sees == Sees::Everything {
                    assert_eq!(
                        serde_json::to_value(&shown).unwrap(),
                        serde_json::to_value(&msg).unwrap(),
                        "{ctx}: a local peer is sent the frame as it is"
                    );
                    continue;
                }
                let json = serde_json::to_string(&shown).unwrap();
                let metas = metas_of(&shown);
                assert_eq!(metas.len(), 1, "{ctx}");
                let m = &metas[0];
                if sees == Sees::Text {
                    assert_eq!(m.label.as_deref(), Some("PROJ-123"), "{ctx}");
                    assert_eq!(
                        m.session_summary.as_deref(),
                        Some("Fix the flaky router test"),
                        "{ctx}"
                    );
                } else {
                    assert!(m.label.is_none(), "{ctx}: {json}");
                    assert!(m.session_summary.is_none(), "{ctx}: {json}");
                    assert!(!json.contains("PROJ-123"), "{ctx}: {json}");
                    assert!(!json.contains("flaky"), "{ctx}: {json}");
                }
                // Whatever else a network peer is sent, never the path.
                assert!(m.project_path.is_none(), "{ctx}: {json}");
                assert!(
                    !json.contains("/Users/x/repo"),
                    "{ctx}: path leaked: {json}"
                );
                // A work satellite's metadata is pseudonymised on purpose; the
                // other peers keep an ordinary focus's identity.
                if !matches!(peer, Peer::WorkSatellitePublish) {
                    assert_eq!(m.tag, "t", "{ctx}");
                    assert_eq!(m.agent_name, "cody", "{ctx}");
                    assert_eq!(m.display_name, "T", "{ctx}");
                    assert_eq!(m.project_name.as_deref(), Some("Repo"), "{ctx}");
                    assert_eq!(m.org.as_deref(), Some("Personal"), "{ctx}");
                }
            }
        }
    }

    /// What an operator's paired device is shown of a focus's text.
    fn paired_text(label: Option<&str>, summary: Option<&str>) -> (Option<String>, Option<String>) {
        let msg = ServerMsg::FocusCreated {
            meta: text_meta("t", "cody", label, summary),
            host: None,
        };
        let shown = outbound(PeerTrust::Paired, msg, &SensitiveTags::in_memory())
            .expect("an ordinary focus is sent");
        let m = metas_of(&shown).remove(0);
        (m.label, m.session_summary)
    }

    #[test]
    fn the_label_and_summary_caps_are_what_the_clients_are_built_for() {
        assert_eq!(FOCUS_LABEL_MAX_CHARS, 80);
        assert_eq!(FOCUS_SUMMARY_MAX_CHARS, 240);
    }

    #[test]
    fn a_secret_in_a_focus_label_or_summary_is_redacted_for_every_disclosing_peer() {
        let tags = SensitiveTags::in_memory();
        let label = format!("Deploy with {FAKE_GH_TOKEN} today");
        let summary = format!("curl -H 'Authorization: {FAKE_BEARER}' https://x.invalid");
        let meta = text_meta("t", "cody", Some(&label), Some(&summary));
        for peer in [
            Peer::PairedDevice,
            Peer::RoutedReadOnSatellite,
            Peer::PersonalSatellitePublish,
        ] {
            for (frame, msg) in focus_frames(&meta) {
                let shown = shown_to(peer, msg, &tags).expect("sent");
                let json = serde_json::to_string(&shown).unwrap();
                let m = metas_of(&shown).remove(0);
                for secret in ["FAKEfakeFAKEfake", "fakeFAKE0123456789tokenvalue"] {
                    assert!(
                        !json.contains(secret),
                        "{peer:?} / {frame}: secret leaked: {json}"
                    );
                }
                assert!(
                    m.label.as_deref().unwrap().contains("[redacted"),
                    "{peer:?} / {frame}: {:?}",
                    m.label
                );
                assert!(
                    m.session_summary.as_deref().unwrap().contains("[redacted"),
                    "{peer:?} / {frame}: {:?}",
                    m.session_summary
                );
                // The text around the secret is still there.
                assert!(m.label.as_deref().unwrap().starts_with("Deploy with "));
            }
        }
    }

    #[test]
    fn a_bearer_token_alone_in_a_label_is_redacted() {
        let (label, _) = paired_text(Some(FAKE_BEARER), None);
        let label = label.expect("a redaction marker is not nothing");
        assert!(!label.contains("fakeFAKE0123456789tokenvalue"), "{label}");
        assert!(label.contains("[redacted"), "{label}");
    }

    #[test]
    fn a_multi_line_summary_is_collapsed_to_one_line() {
        let (_, summary) = paired_text(
            None,
            Some("  First line\n\nsecond\tline  \r\n   third line\n"),
        );
        assert_eq!(
            summary.as_deref(),
            Some("First line second line third line")
        );
        let (label, _) = paired_text(Some("Line one\nline two"), None);
        assert_eq!(label.as_deref(), Some("Line one line two"));
    }

    #[test]
    fn an_empty_or_whitespace_label_or_summary_is_not_sent() {
        for blank in ["", " ", "\n\t \r\n"] {
            let (label, summary) = paired_text(Some(blank), Some(blank));
            assert_eq!((label, summary), (None, None), "{blank:?}");
        }
    }

    #[test]
    fn text_within_the_caps_is_sent_as_it_is() {
        let (label, summary) = paired_text(Some("PROJ-123"), Some("Refactor the router"));
        assert_eq!(label.as_deref(), Some("PROJ-123"));
        assert_eq!(summary.as_deref(), Some("Refactor the router"));
    }

    #[test]
    fn a_label_is_kept_at_the_cap_and_cut_with_an_ellipsis_one_past_it() {
        let at_cap = "L".repeat(FOCUS_LABEL_MAX_CHARS);
        let (label, _) = paired_text(Some(&at_cap), None);
        assert_eq!(label.as_deref(), Some(at_cap.as_str()));

        let past_cap = "L".repeat(FOCUS_LABEL_MAX_CHARS + 1);
        let (label, _) = paired_text(Some(&past_cap), None);
        let label = label.expect("a long label is cut, not dropped");
        assert_eq!(label.chars().count(), FOCUS_LABEL_MAX_CHARS);
        assert!(label.ends_with('…'), "{label}");
        assert!(label.starts_with(&"L".repeat(FOCUS_LABEL_MAX_CHARS - 1)));
    }

    #[test]
    fn a_summary_is_kept_at_the_cap_and_cut_with_an_ellipsis_one_past_it() {
        let at_cap = "S".repeat(FOCUS_SUMMARY_MAX_CHARS);
        let (_, summary) = paired_text(None, Some(&at_cap));
        assert_eq!(summary.as_deref(), Some(at_cap.as_str()));

        let past_cap = "S".repeat(FOCUS_SUMMARY_MAX_CHARS + 1);
        let (_, summary) = paired_text(None, Some(&past_cap));
        let summary = summary.expect("a long summary is cut, not dropped");
        assert_eq!(summary.chars().count(), FOCUS_SUMMARY_MAX_CHARS);
        assert!(summary.ends_with('…'), "{summary}");
        assert!(summary.starts_with(&"S".repeat(FOCUS_SUMMARY_MAX_CHARS - 1)));
    }

    #[test]
    fn the_caps_count_characters_not_bytes() {
        let wide_summary = "日".repeat(FOCUS_SUMMARY_MAX_CHARS);
        let (label, summary) = paired_text(
            Some(&"é".repeat(FOCUS_LABEL_MAX_CHARS)),
            Some(&wide_summary),
        );
        assert_eq!(label.unwrap().chars().count(), FOCUS_LABEL_MAX_CHARS);
        assert_eq!(
            summary.as_deref(),
            Some(wide_summary.as_str()),
            "exactly at the cap in characters is kept whole"
        );
        let (label, _) = paired_text(Some(&"é".repeat(FOCUS_LABEL_MAX_CHARS + 1)), None);
        let label = label.unwrap();
        assert_eq!(label.chars().count(), FOCUS_LABEL_MAX_CHARS);
        assert!(label.ends_with('…'));
    }

    #[test]
    fn the_cap_applies_to_the_one_line_form_not_the_raw_text() {
        // 40 + a blank line + 39 collapses to exactly 80 characters.
        let raw = format!("{}\n\n{}", "a".repeat(40), "b".repeat(39));
        let (label, _) = paired_text(Some(&raw), None);
        assert_eq!(
            label.as_deref(),
            Some(format!("{} {}", "a".repeat(40), "b".repeat(39)).as_str())
        );
    }

    #[test]
    fn a_secret_that_straddles_the_cap_does_not_leak_its_prefix() {
        let summary = format!(
            "{} {FAKE_GH_TOKEN}",
            "a".repeat(FOCUS_SUMMARY_MAX_CHARS - 10)
        );
        let (_, shown) = paired_text(None, Some(&summary));
        let shown = shown.unwrap();
        assert!(!shown.contains("ghp_"), "{shown}");
        assert!(!shown.contains("FAKEfake"), "{shown}");
        assert!(shown.chars().count() <= FOCUS_SUMMARY_MAX_CHARS);
    }

    #[test]
    fn disclosing_a_focus_text_twice_is_the_same_as_once() {
        let long = "word ".repeat(200);
        let secret_and_long = format!("{FAKE_GH_TOKEN} {}", "x".repeat(400));
        let multi = "one\n\ntwo   three\n".repeat(30);
        // A cut can create a fixed-length secret the redactor did not match
        // before it: the 20-character AWS key cut at 19 plus `…`.
        let cut_makes_aws = format!("{} AKIAABCDEFGHIJKLMNOPQRSTUV", "a".repeat(58));
        let cut_makes_google = format!("{} AIza{}", "a".repeat(55), "B".repeat(40));
        for text in [
            long.as_str(),
            secret_and_long.as_str(),
            multi.as_str(),
            cut_makes_aws.as_str(),
            cut_makes_google.as_str(),
            "plain",
        ] {
            let (label_once, summary_once) = paired_text(Some(text), Some(text));
            let (label_twice, summary_twice) =
                paired_text(label_once.as_deref(), summary_once.as_deref());
            assert_eq!(label_twice, label_once, "label of {text:.30?}");
            assert_eq!(summary_twice, summary_once, "summary of {text:.30?}");
        }
    }

    #[test]
    fn a_text_the_redactor_cannot_settle_on_becomes_a_stable_marker() {
        let text = format!("curl -H 'Authorization: {FAKE_BEARER}' https://x.invalid");
        let once = disclosable_text(&text, FOCUS_SUMMARY_MAX_CHARS).unwrap();
        assert_eq!(once, UNSTABLE_TEXT_MARKER);
        assert_eq!(
            disclosable_text(&once, FOCUS_SUMMARY_MAX_CHARS).as_deref(),
            Some(UNSTABLE_TEXT_MARKER)
        );
    }

    #[test]
    fn disclosing_is_a_fixed_point_for_secrets_straddling_the_cap() {
        let secrets = [
            "AKIAABCDEFGHIJKLMNOPQRSTUV".to_string(),
            format!("AIza{}", "B".repeat(40)),
        ];
        for max in [FOCUS_LABEL_MAX_CHARS, FOCUS_SUMMARY_MAX_CHARS] {
            for secret in &secrets {
                for pad in (max.saturating_sub(secret.len() + 2))..(max + 3) {
                    let text = format!("{} {secret}", "a".repeat(pad));
                    let once = disclosable_text(&text, max);
                    let twice = once.as_deref().and_then(|o| disclosable_text(o, max));
                    assert_eq!(twice, once, "max {max}, pad {pad}, {secret:.8}");
                    if let Some(o) = &once {
                        assert!(o.chars().count() <= max);
                    }
                }
            }
        }
    }

    #[test]
    fn a_sensitive_focus_never_discloses_its_label_or_summary_to_any_peer() {
        let tags = tags_with("cody-secret-title");
        let meta = text_meta(
            "cody-secret-title",
            "cody",
            Some("LABEL-SECRET"),
            Some("SUMMARY-SECRET"),
        );
        for peer in [
            Peer::PairedDevice,
            Peer::RoutedReadOnSatellite,
            Peer::PersonalSatellitePublish,
            Peer::UnauthenticatedTcp,
        ] {
            for (frame, msg) in focus_frames(&meta) {
                let ctx = format!("{peer:?} / {frame}");
                let shown = shown_to(peer, msg, &tags).unwrap_or_else(|| panic!("{ctx}: withheld"));
                let json = serde_json::to_string(&shown).unwrap();
                assert!(!json.contains("SECRET"), "{ctx}: {json}");
                let m = metas_of(&shown).remove(0);
                assert!(m.label.is_none() && m.session_summary.is_none(), "{ctx}");
                // As before: its agent and an opaque, stable tag.
                assert_eq!(m.display_name, "cody", "{ctx}");
                assert_eq!(m.tag, tags.opaque_tag("cody-secret-title"), "{ctx}");
            }
        }
    }

    #[test]
    fn a_focus_that_is_sensitive_by_its_agent_discloses_no_text_to_a_paired_device() {
        let tags = SensitiveTags::in_memory();
        for (tag, agent) in [("huey", "huey"), ("anything", "huey"), ("x", "fred")] {
            let meta = text_meta(tag, agent, Some("LABEL-SECRET"), Some("SUMMARY-SECRET"));
            for (frame, msg) in focus_frames(&meta) {
                let shown = outbound(PeerTrust::Paired, msg, &tags).expect("masked, not withheld");
                let json = serde_json::to_string(&shown).unwrap();
                assert!(!json.contains("SECRET"), "{tag}/{agent}/{frame}: {json}");
            }
        }
    }

    #[test]
    fn in_a_focus_list_only_the_sensitive_entries_lose_their_text() {
        let tags = tags_with("cody-secret-title");
        let msg = ServerMsg::FocusListResp {
            focuses: vec![
                text_meta("cody-ok", "cody", Some("PROJ-1"), Some("Fine summary")),
                text_meta(
                    "cody-secret-title",
                    "cody",
                    Some("LABEL-SECRET"),
                    Some("SUMMARY-SECRET"),
                ),
            ],
            host: None,
        };
        let shown = outbound(PeerTrust::Paired, msg, &tags).unwrap();
        let metas = metas_of(&shown);
        assert_eq!(metas.len(), 2);
        assert_eq!(metas[0].label.as_deref(), Some("PROJ-1"));
        assert_eq!(metas[0].session_summary.as_deref(), Some("Fine summary"));
        assert!(metas[1].label.is_none() && metas[1].session_summary.is_none());
        assert!(!serde_json::to_string(&shown).unwrap().contains("SECRET"));
    }

    #[test]
    fn a_focus_without_a_label_or_summary_stays_without_one_for_every_peer() {
        let meta = text_meta("t", "cody", None, None);
        for peer in [
            Peer::PairedDevice,
            Peer::RoutedReadOnSatellite,
            Peer::PersonalSatellitePublish,
            Peer::UnauthenticatedTcp,
        ] {
            for (frame, msg) in focus_frames(&meta) {
                let shown = shown_to(peer, msg, &SensitiveTags::in_memory()).unwrap();
                let m = metas_of(&shown).remove(0);
                assert!(
                    m.label.is_none() && m.session_summary.is_none(),
                    "{peer:?} / {frame}"
                );
            }
        }
    }

    fn tags_with(tag: &str) -> SensitiveTags {
        let tags = SensitiveTags::in_memory();
        tags.mark_tag(tag);
        tags
    }

    fn turn_origin_frame(tag: &str) -> ServerMsg {
        ServerMsg::SessionTurnOrigin {
            tag: tag.into(),
            turn_id: "t3".into(),
            origin: crate::ipc::stream_json::TurnOrigin::TaskWake {
                items: vec![crate::ipc::stream_json::TaskWakeItem {
                    task_id: Some("b1".into()),
                    tool_use_id: None,
                    kind: "shell".into(),
                    outcome: "failed".into(),
                    description: "make test".into(),
                }],
                omitted: 0,
            },
            host: None,
        }
    }

    #[test]
    fn a_turn_origin_update_is_classified_with_its_focus() {
        assert_eq!(
            classify_server_msg(&turn_origin_frame("cody-x")),
            ServerClass::Focus("cody-x")
        );
    }

    #[test]
    fn a_turn_origin_update_of_an_ordinary_focus_reaches_a_network_peer_unchanged() {
        let tags = tags_with("cody-sensitive");
        let msg = turn_origin_frame("cody-ordinary");
        let sent = outbound(PeerTrust::Tcp, msg.clone(), &tags)
            .expect("an ordinary focus's origin update is delivered");
        assert_eq!(
            serde_json::to_value(&sent).unwrap(),
            serde_json::to_value(&msg).unwrap()
        );
        assert!(outbound(PeerTrust::LocalOther, msg, &tags).is_some());
    }

    #[test]
    fn a_turn_origin_update_of_a_sensitive_focus_is_withheld_from_a_network_peer() {
        let tags = tags_with("cody-sensitive");
        let msg = turn_origin_frame("cody-sensitive");
        assert!(outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none());
        assert!(
            outbound(PeerTrust::LocalOther, msg, &tags).is_some(),
            "a local client still receives it"
        );
    }

    #[test]
    fn fred_and_teri_are_sensitive_whatever_their_case_and_others_only_once_registered() {
        let tags = SensitiveTags::in_memory();
        for tag in ["fred", "teri", "Fred", "TERI"] {
            assert!(tags.tag_is_sensitive(tag), "{tag}");
        }
        assert!(!tags.tag_is_sensitive("cody-core-1"));
        tags.mark_tag("cody-core-1");
        assert!(tags.tag_is_sensitive("cody-core-1"));
        // A clone shares the registry.
        let clone = tags.clone();
        clone.mark_tag("cody-core-2");
        assert!(tags.tag_is_sensitive("cody-core-2"));
    }

    #[test]
    fn registered_tags_and_jobs_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_path_beside(&dir.path().join("daemon-sessions.json"));
        let first = SensitiveTags::persisted(path.clone());
        first.mark_tag("cody-core-1");
        first.mark_job("job-9");

        let second = SensitiveTags::persisted(path);
        assert!(second.tag_is_sensitive("cody-core-1"));
        assert!(second.job_is_sensitive("job-9"));
        assert!(!second.tag_is_sensitive("cody-other"));
    }

    #[test]
    fn a_held_tag_is_sensitive_until_the_hold_is_dropped() {
        let tags = SensitiveTags::in_memory();
        assert!(!tags.tag_is_sensitive("cody-held"));

        let hold = tags.hold_sensitive("cody-held");
        assert!(tags.tag_is_sensitive("cody-held"));
        assert!(!tags.tag_is_sensitive("cody-other"), "only the held tag");

        drop(hold);
        assert!(!tags.tag_is_sensitive("cody-held"), "it reverts");
    }

    #[test]
    fn a_tag_held_twice_stays_sensitive_until_both_holds_are_dropped() {
        let tags = SensitiveTags::in_memory();
        let first = tags.hold_sensitive("cody-held");
        let second = tags.hold_sensitive("cody-held");

        drop(first);
        assert!(tags.tag_is_sensitive("cody-held"), "one hold remains");
        drop(second);
        assert!(!tags.tag_is_sensitive("cody-held"));
    }

    #[test]
    fn a_hold_is_seen_through_clones_and_a_hold_on_a_clone_counts() {
        let tags = SensitiveTags::in_memory();
        let clone = tags.clone();
        let hold = clone.hold_sensitive("cody-held");
        assert!(tags.tag_is_sensitive("cody-held"));
        drop(hold);
        assert!(!tags.tag_is_sensitive("cody-held"));
    }

    #[test]
    fn a_held_tag_is_not_registered_so_a_restart_does_not_remember_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_path_beside(&dir.path().join("daemon-sessions.json"));
        let tags = SensitiveTags::persisted(path.clone());
        let _hold = tags.hold_sensitive("cody-held");
        // Something that does write the registry while the hold lives.
        tags.mark_tag("cody-registered");

        let restarted = SensitiveTags::persisted(path);
        assert!(restarted.tag_is_sensitive("cody-registered"));
        assert!(
            !restarted.tag_is_sensitive("cody-held"),
            "a hold lapses; it is never persisted"
        );
    }

    #[test]
    fn a_held_tag_can_be_shown_to_others_under_an_opaque_stand_in() {
        let tags = SensitiveTags::in_memory();
        let _hold = tags.hold_sensitive("cody-held");

        let opaque = tags.opaque_tag("cody-held");

        assert!(!opaque.is_empty());
        assert!(!opaque.contains("cody-held"));
        assert_eq!(tags.opaque_tag("cody-held"), opaque, "stable");
    }

    #[test]
    fn session_verbs_on_a_sensitive_tag_or_for_a_fred_teri_agent_are_refused_for_network_peers() {
        let tags = tags_with("cody-core-1");
        let attach = |tag: &str| ClientMsg::SessionAttach {
            tag: tag.into(),
            host: None,
            approval_cards: false,
        };
        assert!(refuse_for_network(&attach("fred"), &tags));
        assert!(refuse_for_network(&attach("cody-core-1"), &tags));
        assert!(!refuse_for_network(&attach("cody-other"), &tags));
        let spawn = |tag: &str, agent: &str| ClientMsg::SessionSpawn {
            tag: tag.into(),
            agent_name: agent.into(),
            view_name: "v".into(),
            cwd: None,
            session_id: None,
            remote_control: false,
            no_codebase: false,
        };
        assert!(refuse_for_network(&spawn("anything", "fred"), &tags));
        assert!(refuse_for_network(&spawn("anything", "Teri"), &tags));
        // A spawn for any agent is refused: an ordinary agent's session is a
        // proxy to the Teri/Fred tools (see `refused_for_network`).
        assert!(refuse_for_network(&spawn("anything", "cody"), &tags));
        // Detaching only releases the peer's own attachment.
        assert!(!refuse_for_network(
            &ClientMsg::SessionDetach {
                tag: "fred".into(),
                host: None
            },
            &tags
        ));
    }

    #[test]
    fn focus_scoped_frames_follow_their_tag_and_unattributed_activity_is_withheld() {
        let tags = tags_with("cody-core-1");
        let notification = |tag: &str| ServerMsg::Notification {
            tag: tag.into(),
            level: crate::ipc::protocol::NotificationLevel::Info,
            message: "m".into(),
        };
        assert!(!may_receive(PeerTrust::Tcp, &notification("fred"), &tags));
        assert!(!may_receive(
            PeerTrust::Tcp,
            &notification("cody-core-1"),
            &tags
        ));
        assert!(may_receive(
            PeerTrust::Tcp,
            &notification("cody-other"),
            &tags
        ));
        assert!(may_receive(
            PeerTrust::LocalOther,
            &notification("fred"),
            &tags
        ));

        let event = |focus_tag: Option<&str>| {
            ServerMsg::Activity(crate::agent_bus::ActivityEvent {
                ts: chrono::Utc::now(),
                agent: "a".into(),
                kind: "tool_use".into(),
                summary: "s".into(),
                focus_tag: focus_tag.map(str::to_string),
                session_id: None,
                agent_id: None,
                agent_type: None,
                parent_agent_id: None,
                tool_name: None,
                tool_use_id: None,
                cwd: None,
                seq: None,
                host: None,
            })
        };
        assert!(may_receive(
            PeerTrust::Tcp,
            &event(Some("cody-other")),
            &tags
        ));
        assert!(!may_receive(PeerTrust::Tcp, &event(Some("teri")), &tags));
        assert!(!may_receive(PeerTrust::Tcp, &event(None), &tags));
        assert!(may_receive(PeerTrust::LocalOther, &event(None), &tags));
    }

    #[test]
    fn refusals_are_always_deliverable() {
        let refusal = ServerMsg::WorkSendResult {
            request_id: "r".into(),
            result: WorkResult::Err(crate::data::work::WorkError::requires_secure_connection()),
        };
        assert!(may_receive(
            PeerTrust::Tcp,
            &refusal,
            &SensitiveTags::in_memory()
        ));
    }

    #[test]
    fn a_sensitive_focus_shows_a_network_peer_only_its_agent_and_an_opaque_tag() {
        let tags = tags_with("cody-secret-jira-title");
        let meta = |tag: &str, agent: &str| FocusMeta {
            initial_model: None,
            initial_effort: None,
            no_codebase: None,
            tag: tag.into(),
            display_name: "Cody on SECRET".into(),
            agent_name: agent.into(),
            project_name: None,
            org: None,
            is_built_in: false,
            session_summary: Some("SUMMARY".into()),
            label: Some("LABEL".into()),
            project_path: Some("/Users/x".into()),
            select_for_client: None,
            cwd: None,
            keep_running: None,
            started_from: None,
        };
        let ServerMsg::FocusCreated { meta: derived, .. } = redact_for_network(
            ServerMsg::FocusCreated {
                meta: meta("cody-secret-jira-title", "cody"),
                host: None,
            },
            &tags,
        ) else {
            panic!("expected FocusCreated");
        };
        assert_eq!(derived.display_name, "cody");
        assert!(!derived.tag.contains("secret"), "{}", derived.tag);
        // The opaque tag is stable, so a client can still tell focuses apart.
        assert_eq!(derived.tag, tags.opaque_tag("cody-secret-jira-title"));
        assert_ne!(derived.tag, tags.opaque_tag("cody-other"));

        let ServerMsg::FocusCreated { meta: fred, .. } = redact_for_network(
            ServerMsg::FocusCreated {
                meta: meta("fred", "fred"),
                host: None,
            },
            &tags,
        ) else {
            panic!("expected FocusCreated");
        };
        assert_eq!(
            (fred.tag.as_str(), fred.display_name.as_str()),
            ("fred", "fred")
        );
        assert!(
            fred.label.is_none() && fred.session_summary.is_none() && fred.project_path.is_none()
        );
    }

    #[test]
    fn session_lists_for_network_peers_omit_sensitive_sessions() {
        use crate::ipc::protocol::SessionInfo;
        use crate::ipc::stream_json::SessionState;
        let info = |tag: &str, agent: &str| SessionInfo {
            tag: tag.into(),
            agent_name: agent.into(),
            view_name: "v".into(),
            session_id: None,
            alive: true,
            remote_control: false,
            state: SessionState::Idle,
            stop_reason: None,
            mcp_bridge_connected: None,
            agent_turns: None,
            agent_messages: None,
            agent_problems: None,
            activity_epoch: None,
            last_problem: None,
        };
        let tags = tags_with("cody-core-1");
        let ServerMsg::SessionListResp { sessions, .. } = redact_for_network(
            ServerMsg::SessionListResp {
                sessions: vec![
                    info("fred", "fred"),
                    info("cody-core-1", "cody"),
                    info("renamed", "teri"),
                    info("cody-ok", "cody"),
                ],
                host: None,
            },
            &tags,
        ) else {
            panic!("expected SessionListResp");
        };
        assert_eq!(
            sessions.iter().map(|s| s.tag.as_str()).collect::<Vec<_>>(),
            vec!["cody-ok"]
        );
    }

    #[test]
    fn an_unreadable_registry_fails_closed_and_is_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_path_beside(&dir.path().join("daemon-sessions.json"));
        std::fs::write(&path, b"{not json").unwrap();

        let tags = SensitiveTags::persisted(path.clone());
        assert!(tags.tag_is_sensitive("cody-anything"));
        assert!(tags.job_is_sensitive("any-job"));
        tags.mark_tag("cody-x");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"{not json",
            "must not overwrite the evidence"
        );
    }

    #[test]
    fn a_sensitive_tag_is_never_passed_through_to_a_network_peer_even_when_unregistered() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_path_beside(&dir.path().join("daemon-sessions.json"));
        std::fs::write(&path, b"{not json").unwrap(); // unreadable: every tag is sensitive
        for tags in [SensitiveTags::persisted(path), SensitiveTags::in_memory()] {
            for (tag, agent) in [
                ("cody-secret-title", "cody"),
                ("x:fred", "cody"),
                ("anything", "teri:teri"),
            ] {
                let meta = FocusMeta {
                    initial_model: None,
                    initial_effort: None,
                    no_codebase: None,
                    tag: tag.into(),
                    display_name: "SECRET".into(),
                    agent_name: agent.into(),
                    project_name: None,
                    org: None,
                    is_built_in: false,
                    session_summary: None,
                    label: None,
                    project_path: None,
                    select_for_client: None,
                    cwd: None,
                    keep_running: None,
                    started_from: None,
                };
                let ServerMsg::FocusCreated { meta, .. } =
                    redact_for_network(ServerMsg::FocusCreated { meta, host: None }, &tags)
                else {
                    panic!("expected FocusCreated");
                };
                let sensitive = tags.tag_is_sensitive(tag) || is_teri_or_fred_agent(agent);
                if sensitive {
                    assert_ne!(meta.tag, tag, "{tag} passed through");
                    assert!(
                        !meta.tag.contains("secret") && !meta.tag.contains("fred"),
                        "{}",
                        meta.tag
                    );
                    assert_eq!(meta.display_name, agent);
                } else {
                    assert_eq!(meta.tag, tag);
                }
            }
        }
    }

    #[test]
    fn mother_verbs_on_a_work_derived_job_are_refused_for_network_peers() {
        let tags = SensitiveTags::in_memory();
        tags.mark_job("job-work");
        let action = |id: &str| ClientMsg::MotherAction {
            job_id: id.into(),
            action: crate::ipc::protocol::MotherActionKind::Cancel,
        };
        let resume = |id: &str| ClientMsg::MotherResume {
            job_id: id.into(),
            answer: "a".into(),
        };
        assert!(refuse_for_network(&action("job-work"), &tags));
        assert!(refuse_for_network(&resume("job-work"), &tags));
        // Default-deny: an ordinary job is refused too (resume feeds the job's
        // agent attacker text; cancel/retry/force-start/archive change it).
        assert!(refuse_for_network(&action("job-plain"), &tags));
        assert!(refuse_for_network(&resume("job-plain"), &tags));
    }

    // ── round 3 ───────────────────────────────────────────────────────────────

    use crate::ipc::protocol::{MotherActionKind, PermissionDecision, SessionAction};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// One of every `ClientMsg` variant, for exhaustive classification checks.
    fn every_client_msg() -> Vec<ClientMsg> {
        vec![
            ClientMsg::Hello {
                capabilities: Vec::new(),
                client_id: "c".into(),
                protocol_version: 4,
                client_kind: None,
                client_build: None,
                role: None,
            },
            ClientMsg::Subscribe {
                topics: vec![],
                renders_decisions: false,
                renders_approvals: false,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            },
            ClientMsg::Ping,
            ClientMsg::PtySpawn {
                pty_id: "p".into(),
                cmd: "/bin/sh".into(),
                args: vec![],
                cols: 80,
                rows: 24,
                cwd: None,
                client_tag: "t".into(),
            },
            ClientMsg::PtyAttach { pty_id: "p".into() },
            ClientMsg::PtyDetach { pty_id: "p".into() },
            ClientMsg::PtyInput {
                pty_id: "p".into(),
                bytes: b"ls\n".to_vec(),
            },
            ClientMsg::PtyResize {
                pty_id: "p".into(),
                cols: 80,
                rows: 24,
            },
            ClientMsg::PtyKill { pty_id: "p".into() },
            ClientMsg::PtyList,
            ClientMsg::SessionSpawn {
                tag: "x1".into(),
                agent_name: "claude".into(),
                view_name: "v".into(),
                cwd: Some("/tmp".into()),
                session_id: None,
                remote_control: false,
                no_codebase: false,
            },
            ClientMsg::SessionAttach {
                tag: "x1".into(),
                host: None,
                approval_cards: false,
            },
            ClientMsg::SessionDetach {
                tag: "x1".into(),
                host: None,
            },
            ClientMsg::SessionSend {
                tag: "x1".into(),
                text: "t".into(),
                images: vec![],
                client_ref: None,
            },
            ClientMsg::ClosePane {
                tag: "x1".into(),
                pane_id: "p".into(),
            },
            ClientMsg::SessionInterrupt { tag: "x1".into() },
            ClientMsg::SessionControl {
                tag: "x1".into(),
                action: SessionAction::Stop,
            },
            ClientMsg::SessionAnswerPermission {
                tag: "x1".into(),
                request_id: "r".into(),
                decision: PermissionDecision::Allow,
            },
            ClientMsg::SessionList { host: None },
            ClientMsg::FocusRegistryPush {
                schema: None,
                focuses: vec![],
            },
            ClientMsg::FocusList { host: None },
            ClientMsg::MotherAction {
                job_id: "j".into(),
                action: MotherActionKind::Cancel,
            },
            ClientMsg::MotherResume {
                job_id: "j".into(),
                answer: "a".into(),
            },
            ClientMsg::PerriAction {
                action: "clear".into(),
                pr_number: None,
                repo: None,
                tag: None,
            },
            ClientMsg::DecisionAnswer {
                request_id: "r".into(),
                choice_id: None,
                operator_nonce: None,
            },
            ClientMsg::ActivitySnapshotRequest {
                tag: "x1".into(),
                host: None,
            },
            ClientMsg::RenderedShape {
                tag: "x1".into(),
                window_id: "w".into(),
                pane_ids: vec![],
                rendered_at: chrono::Utc::now(),
            },
            ClientMsg::DescribedInterfaceDrawn {
                tag: "x1".into(),
                pane_id: "p".into(),
                window_id: "w".into(),
                version: 1,
                errors: 0,
            },
            ClientMsg::ClientDiagnosticsReport {
                seq: 1,
                snapshot: Default::default(),
            },
            ClientMsg::ClientDiagnosticsGet {
                request_id: "r".into(),
                device: None,
                history: false,
            },
            ClientMsg::StandupDayRequest {
                request_id: "r".into(),
                date: "2026-12-02".into(),
            },
            ClientMsg::WorkDetailRequest {
                request_id: "r".into(),
                item_id: "i".into(),
            },
            ClientMsg::WorkRefresh {
                source: None,
                fred: false,
                fred_source: None,
                fred_reason: None,
            },
            ClientMsg::PicksRefresh {
                reason: "manual".into(),
            },
            ClientMsg::WorkSendPreviewRequest {
                request_id: "r".into(),
                item_id: "i".into(),
            },
            ClientMsg::WorkSend {
                request_id: "r".into(),
                item_id: "i".into(),
                destination: "focus".into(),
                agent: "cody".into(),
                working_directory: None,
                label: "l".into(),
                instruction: "c".into(),
                allow_duplicate: false,
            },
            ClientMsg::FredSeed {
                request_id: "r".into(),
                text: "t".into(),
            },
            ClientMsg::SlackConversationRequest {
                request_id: "r".into(),
                conversation: "C1".into(),
                thread_ts: None,
                before: None,
                limit: 20,
                operator_nonce: None,
            },
            ClientMsg::SlackMarkRead {
                request_id: "r".into(),
                conversation: "C1".into(),
                thread_ts: None,
                up_to_ts: "1700000000.000100".into(),
                operator_nonce: None,
            },
            ClientMsg::SlackSignIn {
                request_id: "r".into(),
                user_token: crate::data::slack::wire::SignInToken::new("xoxp-FAKE".into()),
                app_token: None,
                operator_nonce: None,
            },
            ClientMsg::SlackSignOut {
                request_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::ModelCatalogRequest {},
            ClientMsg::ModelCatalogRefresh {},
            ClientMsg::SessionModelGet {
                tag: "x1".into(),
                host: None,
            },
            ClientMsg::SessionModelSet {
                tag: "x1".into(),
                model: Some("opus".into()),
                effort: None,
                set_as_agent_default: false,
                request_id: "r".into(),
                actor: None,
            },
            ClientMsg::ModelDefaultsRequest {},
            ClientMsg::ModelDefaultSet {
                agent: "claudia".into(),
                model: Some("opus".into()),
                effort: None,
                clear: false,
                request_id: "r".into(),
            },
            ClientMsg::ApprovalAnswer {
                request_id: "r".into(),
                decision: crate::approvals::wire::ApprovalDecision {
                    kind: crate::approvals::wire::DecisionKind::AllowOnce,
                    note: None,
                    answers: None,
                    candidate_id: None,
                    rule_text: None,
                    scope: None,
                },
                window_id: "w".into(),
                operator_nonce: None,
            },
            ClientMsg::ApprovalRevokeSessionRule {
                tag: "x1".into(),
                rule_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::ApprovalRemoveRule {
                rule_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::ApprovalRulesKeep {
                file_sha256: "h".into(),
                operator_nonce: None,
            },
            ClientMsg::ApprovalRulesDiscard {
                operator_nonce: None,
            },
            ClientMsg::TrackerOpenLink {
                tag: "x1".into(),
                item_id: "deploy-ap".into(),
                link_index: 0,
            },
            ClientMsg::TrackerEdit {
                tag: "x1".into(),
                request_id: "r".into(),
                base_version: 1,
                base_epoch: None,
                operator_nonce: None,
                ops: vec![crate::ipc::protocol::TrackerPaneOp::Remove {
                    id: "deploy-ap".into(),
                }],
            },
            ClientMsg::ApprovalsLogQuery {
                tag: None,
                outcome: None,
                since_ms: None,
                limit: 50,
                cursor: None,
                request_id: None,
                operator_nonce: None,
            },
            ClientMsg::ApprovalsLogEntry {
                id: "e1".into(),
                ts_ms: None,
                operator_nonce: None,
            },
            ClientMsg::ApprovalRefusalReport {
                request_id: None,
                control: "allow_once".into(),
                channel: crate::approvals::wire::RefusalChannel::Unknown,
            },
            ClientMsg::ClaudeLoginAction {
                action: crate::ipc::protocol::ClaudeLoginActionKind::Retry,
                tag: "x1".into(),
                hold_id: Some("h".into()),
                operator_nonce: None,
            },
            ClientMsg::PaneAction {
                tag: "x1".into(),
                pane_id: "report".into(),
                action_id: "report.today".into(),
                operator_nonce: None,
            },
            ClientMsg::SessionTaskStop {
                request_id: "r".into(),
                tag: "x1".into(),
                task_id: "t1".into(),
            },
            ClientMsg::SessionTaskOutput {
                request_id: "r".into(),
                tag: "x1".into(),
                task_id: "t1".into(),
                offset: None,
                max_bytes: 4096,
            },
            ClientMsg::SessionMcp {
                request_id: "r".into(),
                tag: "x1".into(),
                action: crate::ipc::protocol::McpAction::Status,
                server: None,
                enabled: None,
            },
            ClientMsg::PairCheck {
                code: "123456".into(),
                proof: None,
            },
            ClientMsg::Pair {
                code: "123456".into(),
                name: "iPhone".into(),
                kind: crate::ipc::devices::DeviceKind::Iphone,
                replace: false,
            },
            ClientMsg::DeviceUnpairSelf,
            ClientMsg::DevicePairStart {
                request_id: "r".into(),
                name_hint: None,
                satellite: None,
                admin: None,
                egress: None,
                origin: None,
            },
            ClientMsg::DevicePairCancel {
                request_id: "r".into(),
                pairing_id: "p".into(),
                origin: None,
            },
            ClientMsg::DeviceList {
                request_id: "r".into(),
            },
            ClientMsg::DeviceRevoke {
                request_id: "r".into(),
                device: "d".into(),
            },
            ClientMsg::DeviceSetAdmin {
                request_id: "r".into(),
                host: "h".into(),
                admin: crate::ipc::devices::SatelliteAdmin::Full,
            },
            ClientMsg::DeviceRename {
                request_id: "r".into(),
                device: "d".into(),
                name: "n".into(),
            },
            ClientMsg::DeviceTvRequests {
                request_id: "r".into(),
            },
            ClientMsg::DeviceTvApprove {
                request_id: "r".into(),
                code: "123456".into(),
            },
            ClientMsg::DeviceTvDeny {
                request_id: "r".into(),
                code: "123456".into(),
            },
            ClientMsg::DeviceTvSetLevel {
                request_id: "r".into(),
                device: "d".into(),
                host: "h".into(),
                tag: Some("t".into()),
                level: Some(crate::ipc::devices::Level::Names),
            },
            ClientMsg::DeviceTvProfile {
                request_id: "r".into(),
                device: "d".into(),
            },
            ClientMsg::DeviceActConfirm {
                grant_id: "g".into(),
                public_key: "k".into(),
                signature: "s".into(),
            },
            ClientMsg::DeviceSetTier {
                request_id: "r".into(),
                device: "d".into(),
                tier: crate::ipc::act::ActTierChange::Act,
            },
            ClientMsg::DeviceActAccept {
                request_id: "r".into(),
                device_id: "d".into(),
                key_id: "k".into(),
                accept: true,
                operator_nonce: None,
            },
            ClientMsg::DeviceActAcceptancesGet {
                request_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::DeviceAcceptancesReport { accepted: vec![] },
            ClientMsg::DeviceActSend {
                host: "h".into(),
                tag: "t".into(),
                text: "x".into(),
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
                images: vec![],
            },
            ClientMsg::DeviceActStop {
                host: "h".into(),
                tag: "t".into(),
                turn_id: None,
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::DeviceActStatus {
                host: "h".into(),
                action_ids: vec![],
            },
            ClientMsg::DeviceActAnswer {
                host: "h".into(),
                tag: "t".into(),
                tool_use_id: None,
                turn_id: "t1".into(),
                block_index: 0,
                option_index: 0,
                option_label: "Yes".into(),
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::DeviceActApprove {
                host: "h".into(),
                tag: "t".into(),
                card_id: "c".repeat(43),
                card_digest: "d".repeat(43),
                nonce: "n".repeat(22),
                answer: crate::ipc::protocol::DeviceApproveAnswer::AllowOnce,
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::DeviceActPairWatch {
                nonce: "n".repeat(22),
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::DeviceRotateToken {
                request_id: "r".into(),
                code: "123456".into(),
                proof: None,
            },
            ClientMsg::DeviceApprovalsSet {
                request_id: "r".into(),
                enabled: true,
                operator_nonce: None,
            },
            ClientMsg::DeviceApprovalsGet {
                request_id: "r".into(),
            },
            ClientMsg::DeviceActDecide {
                host: "h".into(),
                tag: "t".into(),
                request_id: "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11".into(),
                card_digest: "d".repeat(43),
                answer: crate::ipc::protocol::DeviceDecisionAnswer::Dismiss,
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::DeviceActPerriQueue {
                host: "h".into(),
                op: crate::ipc::protocol::PerriQueueVerb::Hold,
                repo: "example-org/app".into(),
                number: 1,
                reason: Some("parked".into()),
                deferred_to: None,
                until: None,
                resurface_on_new_head: None,
                until_head_changes: None,
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::DeviceDecisionsSet {
                request_id: "r".into(),
                enabled: true,
                operator_nonce: None,
            },
            ClientMsg::DeviceDecisionsGet {
                request_id: "r".into(),
            },
            ClientMsg::PerriDecisionsGet {
                request_id: "r".into(),
            },
            ClientMsg::PerriDecisionAnswer {
                request_id: "r".into(),
                decision_id: "d".repeat(22),
                answer: crate::data::perri_decisions::Answer::Approve,
                operator_nonce: None,
            },
            ClientMsg::PerriRunStart {
                request_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::PerriRunStop {
                request_id: "r".into(),
            },
            ClientMsg::PerriRunGet {
                request_id: "r".into(),
            },
            ClientMsg::DeviceActPerriStart {
                host: "h".into(),
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::DeviceActPerriDecide {
                host: "h".into(),
                decision_id: "d".repeat(22),
                card_digest: "c".repeat(43),
                review_digest: "r".repeat(43),
                nonce: "n".repeat(22),
                answer: crate::data::perri_decisions::Answer::Approve,
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
            },
            ClientMsg::PerriReviewRead {
                host: "h".into(),
                decision_id: "d".repeat(22),
            },
            ClientMsg::DeviceActPerriAuto {
                host: "h".into(),
                op: crate::perri_auto::AutoOp::Arm,
                scope_digest: "s".repeat(43),
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
                extra: Default::default(),
            },
            ClientMsg::DevicePerriAutoOff {
                host: "h".into(),
                action_id: "a".into(),
                device_name: None,
            },
            ClientMsg::PerriAutoGet {
                request_id: "r".into(),
            },
            ClientMsg::PerriAutoSet {
                request_id: "r".into(),
                enabled: false,
                reconfirm: false,
                scope_digest: None,
                operator_nonce: None,
            },
            ClientMsg::PerriAutoLog {
                request_id: "r".into(),
                since_ms: None,
                limit: 50,
            },
            ClientMsg::DevicePerriSet {
                request_id: "r".into(),
                enabled: true,
                operator_nonce: None,
            },
            ClientMsg::DevicePerriGet {
                request_id: "r".into(),
            },
            ClientMsg::DeviceSessionsSet {
                request_id: "r".into(),
                enabled: true,
                operator_nonce: None,
            },
            ClientMsg::DeviceSessionsGet {
                request_id: "r".into(),
            },
            ClientMsg::NewSessionOptionsGet {
                host: "h".into(),
                request_id: "r".into(),
            },
            ClientMsg::ChangesWatch {
                visible: true,
                refresh: false,
            },
            ClientMsg::DeviceActSessionCreate {
                host: "h".into(),
                agent: "cody".into(),
                project: None,
                model: None,
                effort: None,
                label: None,
                proof: crate::ipc::act::ActProof {
                    action_id: "a".into(),
                    created_at_ms: 0,
                    sig: "s".into(),
                },
                extra: Default::default(),
            },
            ClientMsg::FocusDeviceSendSet {
                request_id: "r".into(),
                tag: "t".into(),
                open: false,
                operator_nonce: None,
            },
            ClientMsg::DeviceActivityQuery {
                request_id: "r".into(),
                since_ms: None,
                limit: None,
                operator_nonce: None,
            },
            ClientMsg::RegisterPush {
                apns_token: "t".into(),
                environment: crate::push::wire::PushEnvironment::Sandbox,
                tz: "UTC".into(),
                capabilities: Default::default(),
            },
            ClientMsg::SetPushPrefs {
                prefs: Default::default(),
            },
            ClientMsg::PushSentLog,
            ClientMsg::PushWaiting,
            ClientMsg::PushDetail {
                item_ref: "0123456789abcdef".into(),
            },
            ClientMsg::PushAdminStatus {
                request_id: "r".into(),
            },
            ClientMsg::PushAdminTest {
                request_id: "r".into(),
                device: "d".into(),
            },
            ClientMsg::OperatorPresence {
                state: crate::push::wire::Presence::Away,
            },
            ClientMsg::SessionCommandsGet {
                request_id: "r".into(),
                tag: "x1".into(),
            },
            ClientMsg::AuthoredPrsDemand {
                level: "visible".into(),
            },
            ClientMsg::AuthoredPrsRefresh {},
            ClientMsg::AuthoredPrPreviewRequest {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
                target: crate::data::authored_prs::wire::PreviewTarget::Focus { tag: "x1".into() },
            },
            ClientMsg::AuthoredPrNotify {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
                tag: "x1".into(),
                digest: "d".into(),
            },
            ClientMsg::AuthoredPrStartSession {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
                folder: "/tmp".into(),
                agent: "claude".into(),
                digest: "d".into(),
            },
            ClientMsg::AuthoredPrLink {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
                tag: Some("x1".into()),
            },
            ClientMsg::AuthoredPrMarkHandled {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
                seen_new_comments: 0,
                seen_unresolved_threads: 1,
            },
            ClientMsg::KeepAwakeGet {},
            ClientMsg::KeepAwakeSet { enabled: false },
            ClientMsg::AuthoredPrMerge {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
                expected_head_sha_short: "abcdef12".into(),
                expected_via: None,
            },
            ClientMsg::PerriQueueAct {
                request_id: "r".into(),
                op: crate::ipc::protocol::PerriQueueVerb::Hold,
                repo: "o/r".into(),
                number: 1,
                reason: Some("r".into()),
                deferred_to: None,
                until: None,
                resurface_on_new_head: None,
                until_head_changes: None,
            },
            ClientMsg::PerriQueueHistory {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
            },
            ClientMsg::PerriHiddenWrite {
                request_id: "r".into(),
                op: crate::ipc::protocol::PerriQueueVerb::Hold,
                repo: "o/r".into(),
                number: 1,
                reason: Some("r".into()),
                deferred_to: None,
                until: None,
                resurface_on_new_head: None,
                until_head_changes: None,
                actor: crate::data::perri_curation::SetBy::operator("example-satellite"),
            },
            ClientMsg::PerriHiddenHistory {
                request_id: "r".into(),
                repo: "o/r".into(),
                number: 1,
            },
            ClientMsg::ConversationHistoryGet {
                request_id: "r".into(),
            },
            ClientMsg::ConversationResume {
                request_id: "r".into(),
                id: "s1".into(),
                new_tag: "t1".into(),
                place: Some("/x".into()),
                no_codebase_folder: Some("/y".into()),
                confirm_active_elsewhere: true,
                agent: None,
            },
            ClientMsg::ConversationHistoryRename {
                request_id: "r".into(),
                id: "s1".into(),
                title: Some("x".into()),
            },
            ClientMsg::ConversationResumeRelease { tag: "t1".into() },
            ClientMsg::ConversationHistoryRemove {
                request_id: "r".into(),
                id: "s1".into(),
            },
            ClientMsg::ConversationHistoryRestore {
                request_id: "r".into(),
                id: "s1".into(),
            },
            ClientMsg::ConversationHistoryPurgeRemoved {
                request_id: "r".into(),
            },
            ClientMsg::ConversationHistorySettingsSet {
                request_id: "r".into(),
                first_prompts_enabled: Some(false),
                include_outside: Some(true),
            },
            ClientMsg::TerminalOpenLocal {
                tag: "x1".into(),
                relative_to: None,
                position: None,
                cwd: None,
                client_request_id: "r".into(),
            },
            ClientMsg::TerminalAttach {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalDetach {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalInput {
                terminal_id: "t".into(),
                bytes: "bHMK".into(),
                auto_reply: false,
                via: None,
            },
            ClientMsg::TerminalResize {
                terminal_id: "t".into(),
                cols: 80,
                rows: 24,
            },
            ClientMsg::TerminalClose {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalRestart {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalKeepAlive {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalRemoteSummaryRequest,
            ClientMsg::TerminalRefusalReport {
                terminal_id: None,
                op: "input".into(),
                channel: "app_control".into(),
            },
            ClientMsg::RemoteShellTargetsRequest,
            ClientMsg::RemoteShellOpen {
                tag: "x1".into(),
                project: "admin-portal".into(),
                environment: "production".into(),
                service: "scheduler".into(),
                shell_type: "shell".into(),
            },
            ClientMsg::RemoteShellAnswer {
                request_id: "r".into(),
                decision: "connect".into(),
                invite_follow: false,
            },
            ClientMsg::TerminalFollowInvite {
                terminal_id: "t".into(),
                follower_tag: "x1".into(),
                include_screen: true,
            },
            ClientMsg::TerminalFollowInviteStagingOnly {
                terminal_id: "t".into(),
                follower_tag: "x1".into(),
            },
            ClientMsg::TerminalFollowStop {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalFollowResume {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalSendSelection {
                terminal_id: "t".into(),
                target_tag: "x1".into(),
                text: "selected".into(),
            },
            ClientMsg::TerminalStagingInserted {
                terminal_id: "t".into(),
                entry_id: "s-00000001".into(),
                bytes: 4,
                confirmed: false,
            },
            ClientMsg::TerminalStagingRemove {
                terminal_id: "t".into(),
                entry_id: "s-00000001".into(),
                archive: None,
            },
            ClientMsg::TerminalStagingClear {
                terminal_id: "t".into(),
            },
            ClientMsg::TerminalStagingSetEnabled {
                terminal_id: "t".into(),
                enabled: false,
            },
            ClientMsg::TerminalStagingSetGlobal { enabled: false },
            ClientMsg::TerminalStagingUiEvent {
                terminal_id: "t".into(),
                event: "just_changed".into(),
            },
            ClientMsg::MotherNoticeSettingsSet {
                scope: crate::mother::notices::NoticeScope::Focus,
                tag: Some("claudia-1".into()),
                mode: Some(crate::mother::origin::NotifyLevel::Quiet),
                enabled: None,
            },
            ClientMsg::SessionQueueWatch { tag: "x1".into() },
            ClientMsg::SessionQueueTakeBack {
                tag: "x1".into(),
                id: "q1-1".into(),
                request_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::SessionQueueRemove {
                tag: "x1".into(),
                id: "q1-1".into(),
                request_id: "r".into(),
                operator_nonce: None,
            },
            ClientMsg::RunCommandStart {
                client_request_id: "c1".into(),
                tag: "x1".into(),
                script: "true".into(),
                cwd: None,
                gesture: crate::ipc::protocol::RunGesture::Modal,
                source: Default::default(),
            },
            ClientMsg::RunCommandStop {
                run_id: "r1".into(),
            },
            ClientMsg::RunCommandRefusalReport {
                op: "run".into(),
                channel: "app_control".into(),
            },
            ClientMsg::CommandOffersSetEnabled { enabled: false },
            ClientMsg::EnvTunnelConfirmAnswer {
                request_id: "r".into(),
                approve: true,
            },
            ClientMsg::EnvTunnelOpen {
                tunnel_id: "staging-portal-read".into(),
            },
            ClientMsg::EnvTunnelClose {
                tunnel_id: "staging-portal-read".into(),
            },
            ClientMsg::EnvTunnelList,
            ClientMsg::EnvPolicyReloadPreview,
            ClientMsg::EnvPolicyReloadConfirm {
                preview_id: "p".into(),
            },
            ClientMsg::VisualShow {
                host: Some("kobe".into()),
                tag: "coordinator".into(),
                visual_id: "v_3q2LxV0dQ6m8f1Zt4bKc9A".into(),
                show_id: "s_3q2LxV0dQ6m8f1Zt4bKc9A".into(),
            },
            ClientMsg::FredArchive {
                request_id: "r".into(),
                message_id: crate::ipc::fred_archive_verbs::FredArchiveMessageId::Valid(
                    "m1".into(),
                ),
                committed_at_ms: 1,
                operator_nonce: None,
            },
            ClientMsg::FredUndoArchive {
                request_id: "r".into(),
                message_id: crate::ipc::fred_archive_verbs::FredArchiveMessageId::Valid(
                    "m1".into(),
                ),
                requested_at_ms: 1,
                operator_nonce: None,
            },
            ClientMsg::FredArchiveConsent {
                action: crate::data::fred_write_consent::FredArchiveConsentAction::Enable,
                operator_nonce: None,
            },
        ]
    }

    /// The allow list, written out independently of [`network_policy`]. A
    /// network peer is read-only: exactly these requests are allowed. Adding a
    /// `ClientMsg` variant that is not listed here defaults to *refused* and
    /// this test (plus the wildcard-free match in `network_policy`) makes the
    /// author classify it with a security argument.
    const NETWORK_ALLOWED: &[&str] = &[
        "ActivitySnapshotRequest",
        "FocusList",
        "Hello",
        "ModelCatalogRequest",
        "ModelDefaultsRequest",
        "Ping",
        "PtyDetach",
        "PtyList",
        "SessionAttach",
        "SessionDetach",
        "SessionList",
        "SessionModelGet",
        "Subscribe",
    ];

    /// The variant name of a `ClientMsg` (its serde `type` tag is snake case, so
    /// use the Debug name, which is the variant identifier).
    fn variant_name(msg: &ClientMsg) -> String {
        let dbg = format!("{msg:?}");
        dbg.split(|c: char| !c.is_alphanumeric())
            .next()
            .unwrap_or_default()
            .to_string()
    }

    /// Number of `ClientMsg` variants. Adding a variant: add an arm to `ordinal` with the next
    /// number, bump this, and add a fixture to `every_client_msg()`; the test below fails
    /// otherwise, so a verb can't be added to the Allowed arm of `network_policy` without the
    /// fixture list (and so the exactness test) covering it.
    const CLIENT_MSG_VARIANTS: usize = 189;

    /// Wildcard-free: a new `ClientMsg` variant does not compile until it gets an ordinal.
    fn ordinal(msg: &ClientMsg) -> usize {
        match msg {
            ClientMsg::Hello { .. } => 0,
            ClientMsg::Subscribe { .. } => 1,
            ClientMsg::Ping => 2,
            ClientMsg::PtySpawn { .. } => 3,
            ClientMsg::PtyInput { .. } => 4,
            ClientMsg::PtyResize { .. } => 5,
            ClientMsg::PtyKill { .. } => 6,
            ClientMsg::PtyAttach { .. } => 7,
            ClientMsg::PtyDetach { .. } => 8,
            ClientMsg::PtyList => 9,
            ClientMsg::SessionSpawn { .. } => 10,
            ClientMsg::SessionAttach { .. } => 11,
            ClientMsg::SessionDetach { .. } => 12,
            ClientMsg::SessionSend { .. } => 13,
            ClientMsg::ClosePane { .. } => 14,
            ClientMsg::SessionInterrupt { .. } => 15,
            ClientMsg::SessionControl { .. } => 16,
            ClientMsg::SessionAnswerPermission { .. } => 17,
            ClientMsg::SessionList { .. } => 18,
            ClientMsg::FocusRegistryPush { .. } => 19,
            ClientMsg::FocusList { .. } => 20,
            ClientMsg::MotherAction { .. } => 21,
            ClientMsg::MotherResume { .. } => 22,
            ClientMsg::PerriAction { .. } => 23,
            ClientMsg::DecisionAnswer { .. } => 24,
            ClientMsg::ActivitySnapshotRequest { .. } => 25,
            ClientMsg::RenderedShape { .. } => 26,
            ClientMsg::WorkDetailRequest { .. } => 27,
            ClientMsg::WorkRefresh { .. } => 28,
            ClientMsg::PicksRefresh { .. } => 29,
            ClientMsg::WorkSendPreviewRequest { .. } => 30,
            ClientMsg::WorkSend { .. } => 31,
            ClientMsg::FredSeed { .. } => 32,
            ClientMsg::ModelCatalogRequest {} => 33,
            ClientMsg::ModelCatalogRefresh {} => 34,
            ClientMsg::SessionModelGet { .. } => 35,
            ClientMsg::SessionModelSet { .. } => 36,
            ClientMsg::ModelDefaultsRequest {} => 37,
            ClientMsg::ModelDefaultSet { .. } => 38,
            ClientMsg::ApprovalAnswer { .. } => 39,
            ClientMsg::ApprovalRefusalReport { .. } => 40,
            ClientMsg::ClaudeLoginAction { .. } => 41,
            ClientMsg::SessionTaskStop { .. } => 42,
            ClientMsg::SessionTaskOutput { .. } => 43,
            ClientMsg::TerminalOpenLocal { .. } => 44,
            ClientMsg::TerminalAttach { .. } => 45,
            ClientMsg::TerminalDetach { .. } => 46,
            ClientMsg::TerminalInput { .. } => 47,
            ClientMsg::TerminalResize { .. } => 48,
            ClientMsg::TerminalClose { .. } => 49,
            ClientMsg::TerminalRestart { .. } => 50,
            ClientMsg::TerminalRefusalReport { .. } => 51,
            ClientMsg::RemoteShellTargetsRequest => 52,
            ClientMsg::RemoteShellOpen { .. } => 53,
            ClientMsg::RemoteShellAnswer { .. } => 54,
            ClientMsg::TerminalFollowInvite { .. } => 55,
            ClientMsg::TerminalFollowStop { .. } => 56,
            ClientMsg::TerminalFollowResume { .. } => 57,
            ClientMsg::TerminalSendSelection { .. } => 58,
            ClientMsg::TerminalKeepAlive { .. } => 59,
            ClientMsg::TerminalRemoteSummaryRequest => 60,
            ClientMsg::PaneAction { .. } => 61,
            ClientMsg::TerminalStagingInserted { .. } => 62,
            ClientMsg::TerminalStagingRemove { .. } => 63,
            ClientMsg::TerminalStagingClear { .. } => 64,
            ClientMsg::MotherNoticeSettingsSet { .. } => 65,
            ClientMsg::TerminalStagingSetEnabled { .. } => 66,
            ClientMsg::TerminalStagingSetGlobal { .. } => 67,
            ClientMsg::TerminalStagingUiEvent { .. } => 68,
            ClientMsg::ApprovalRevokeSessionRule { .. } => 69,
            ClientMsg::ApprovalsLogQuery { .. } => 70,
            ClientMsg::ApprovalsLogEntry { .. } => 71,
            ClientMsg::ApprovalRemoveRule { .. } => 72,
            ClientMsg::ApprovalRulesKeep { .. } => 73,
            ClientMsg::ApprovalRulesDiscard { .. } => 74,
            ClientMsg::TrackerOpenLink { .. } => 75,
            ClientMsg::TerminalFollowInviteStagingOnly { .. } => 76,
            ClientMsg::SessionCommandsGet { .. } => 77,
            ClientMsg::AuthoredPrsDemand { .. } => 78,
            ClientMsg::AuthoredPrsRefresh { .. } => 79,
            ClientMsg::ConversationHistoryGet { .. } => 80,
            ClientMsg::ConversationResume { .. } => 81,
            ClientMsg::ConversationHistoryRemove { .. } => 82,
            ClientMsg::ConversationHistoryRestore { .. } => 83,
            ClientMsg::ConversationHistoryPurgeRemoved { .. } => 84,
            ClientMsg::ConversationHistorySettingsSet { .. } => 85,
            ClientMsg::ConversationResumeRelease { .. } => 86,
            ClientMsg::ConversationHistoryRename { .. } => 87,
            ClientMsg::AuthoredPrPreviewRequest { .. } => 88,
            ClientMsg::AuthoredPrNotify { .. } => 89,
            ClientMsg::AuthoredPrStartSession { .. } => 90,
            ClientMsg::AuthoredPrLink { .. } => 91,
            ClientMsg::TrackerEdit { .. } => 92,
            ClientMsg::AuthoredPrMerge { .. } => 93,
            ClientMsg::SessionQueueWatch { .. } => 94,
            ClientMsg::SessionQueueTakeBack { .. } => 95,
            ClientMsg::SessionQueueRemove { .. } => 96,
            ClientMsg::SessionMcp { .. } => 97,
            ClientMsg::PairCheck { .. } => 98,
            ClientMsg::Pair { .. } => 99,
            ClientMsg::DeviceUnpairSelf => 100,
            ClientMsg::DevicePairStart { .. } => 101,
            ClientMsg::DevicePairCancel { .. } => 102,
            ClientMsg::DeviceList { .. } => 103,
            ClientMsg::DeviceRevoke { .. } => 104,
            ClientMsg::DeviceSetAdmin { .. } => 105,
            ClientMsg::RegisterPush { .. } => 106,
            ClientMsg::SetPushPrefs { .. } => 107,
            ClientMsg::PushSentLog => 108,
            ClientMsg::PushWaiting => 109,
            ClientMsg::OperatorPresence { .. } => 110,
            ClientMsg::PushDetail { .. } => 111,
            ClientMsg::DeviceActConfirm { .. } => 112,
            ClientMsg::DeviceSetTier { .. } => 113,
            ClientMsg::DeviceActAccept { .. } => 114,
            ClientMsg::DeviceActAcceptancesGet { .. } => 115,
            ClientMsg::DeviceAcceptancesReport { .. } => 116,
            ClientMsg::DeviceActSend { .. } => 117,
            ClientMsg::DeviceActStop { .. } => 118,
            ClientMsg::DeviceActStatus { .. } => 119,
            ClientMsg::DeviceActivityQuery { .. } => 120,
            ClientMsg::DeviceActAnswer { .. } => 121,
            ClientMsg::FocusDeviceSendSet { .. } => 122,
            ClientMsg::DeviceSharingGet { .. } => 200,
            ClientMsg::DeviceSharingSet { .. } => 201,
            ClientMsg::SessionSharingSet { .. } => 202,
            ClientMsg::RunCommandStart { .. } => 123,
            ClientMsg::RunCommandStop { .. } => 124,
            ClientMsg::RunCommandRefusalReport { .. } => 125,
            ClientMsg::CommandOffersSetEnabled { .. } => 126,
            ClientMsg::StandupDayRequest { .. } => 127,
            ClientMsg::DescribedInterfaceDrawn { .. } => 128,
            ClientMsg::AuthoredPrMarkHandled { .. } => 129,
            ClientMsg::KeepAwakeGet { .. } => 130,
            ClientMsg::KeepAwakeSet { .. } => 131,
            ClientMsg::DeviceActApprove { .. } => 132,
            ClientMsg::DeviceActDecide { .. } => 139,
            ClientMsg::DeviceDecisionsSet { .. } => 140,
            ClientMsg::DeviceDecisionsGet { .. } => 141,
            ClientMsg::DeviceApprovalsSet { .. } => 133,
            ClientMsg::DeviceApprovalsGet { .. } => 134,
            ClientMsg::DeviceActPairWatch { .. } => 135,
            ClientMsg::DeviceRotateToken { .. } => 136,
            ClientMsg::PushAdminStatus { .. } => 137,
            ClientMsg::PushAdminTest { .. } => 138,
            ClientMsg::SlackConversationRequest { .. } => 142,
            ClientMsg::SlackMarkRead { .. } => 143,
            ClientMsg::SlackSignIn { .. } => 144,
            ClientMsg::SlackSignOut { .. } => 145,
            ClientMsg::EnvTunnelConfirmAnswer { .. } => 146,
            ClientMsg::EnvTunnelOpen { .. } => 147,
            ClientMsg::EnvTunnelClose { .. } => 148,
            ClientMsg::EnvTunnelList => 149,
            ClientMsg::EnvPolicyReloadPreview => 150,
            ClientMsg::EnvPolicyReloadConfirm { .. } => 151,
            ClientMsg::PerriQueueAct { .. } => 152,
            ClientMsg::PerriQueueHistory { .. } => 153,
            ClientMsg::PerriHiddenWrite { .. } => 154,
            ClientMsg::PerriHiddenHistory { .. } => 155,
            ClientMsg::DeviceActPerriQueue { .. } => 156,
            ClientMsg::VisualShow { .. } => 157,
            ClientMsg::DeviceTvRequests { .. } => 158,
            ClientMsg::DeviceTvApprove { .. } => 159,
            ClientMsg::DeviceTvDeny { .. } => 160,
            ClientMsg::DeviceTvSetLevel { .. } => 161,
            ClientMsg::DeviceTvProfile { .. } => 162,
            ClientMsg::ClientDiagnosticsReport { .. } => 163,
            ClientMsg::ClientDiagnosticsGet { .. } => 164,
            ClientMsg::PerriDecisionsGet { .. } => 165,
            ClientMsg::PerriDecisionAnswer { .. } => 166,
            ClientMsg::PerriRunStart { .. } => 167,
            ClientMsg::PerriRunStop { .. } => 168,
            ClientMsg::PerriRunGet { .. } => 169,
            ClientMsg::DeviceActPerriStart { .. } => 170,
            ClientMsg::DeviceActPerriDecide { .. } => 171,
            ClientMsg::PerriReviewRead { .. } => 172,
            ClientMsg::DevicePerriSet { .. } => 173,
            ClientMsg::DevicePerriGet { .. } => 174,
            ClientMsg::FredArchive { .. } => 175,
            ClientMsg::FredUndoArchive { .. } => 176,
            ClientMsg::FredArchiveConsent { .. } => 177,
            ClientMsg::DeviceActPerriAuto { .. } => 178,
            ClientMsg::DevicePerriAutoOff { .. } => 179,
            ClientMsg::PerriAutoGet { .. } => 180,
            ClientMsg::PerriAutoSet { .. } => 181,
            ClientMsg::PerriAutoLog { .. } => 182,
            ClientMsg::DeviceRename { .. } => 183,
            ClientMsg::DeviceSessionsSet { .. } => 184,
            ClientMsg::DeviceSessionsGet { .. } => 185,
            ClientMsg::NewSessionOptionsGet { .. } => 186,
            ClientMsg::DeviceActSessionCreate { .. } => 187,
            ClientMsg::ChangesWatch { .. } => 188,
        }
    }

    #[test]
    fn the_fixture_list_covers_every_client_msg_variant_exactly_once() {
        let mut ords: Vec<usize> = every_client_msg().iter().map(ordinal).collect();
        ords.sort_unstable();
        let expected: Vec<usize> = (0..CLIENT_MSG_VARIANTS).collect();
        assert_eq!(
            ords, expected,
            "every_client_msg() must contain exactly one fixture per ClientMsg variant \
             (ordinal 0..{CLIENT_MSG_VARIANTS}); a new verb needs an `ordinal` arm, a bumped \
             constant and a fixture"
        );
    }

    /// The seven PTY verbs are tombstoned in the daemon but stay on the wire, so their
    /// ordinals (and the variant count) must not shift.
    #[test]
    fn retired_pty_verbs_keep_their_ordinals() {
        let by_name = |name: &str| -> usize {
            let matches: Vec<usize> = every_client_msg()
                .iter()
                .filter(|m| variant_name(m) == name)
                .map(ordinal)
                .collect();
            assert_eq!(matches.len(), 1, "exactly one fixture for {name}");
            matches[0]
        };
        assert_eq!(by_name("PtySpawn"), 3);
        assert_eq!(by_name("PtyInput"), 4);
        assert_eq!(by_name("PtyResize"), 5);
        assert_eq!(by_name("PtyKill"), 6);
        assert_eq!(by_name("PtyAttach"), 7);
        assert_eq!(by_name("PtyDetach"), 8);
        assert_eq!(by_name("PtyList"), 9);
        // 62 since `PaneAction` (H6) was added after the retired verbs, so no ordinal moved;
        // 65 with the three command-staging verbs; 66 with `MotherNoticeSettingsSet`;
        // 69 with the S2 staging frames (set_enabled, set_global, ui_event); 70 with `ApprovalRevokeSessionRule`;
        // 72 with the two Approvals-log requests; 75 with the three persisted-rule verbs (AP6);
        // 76 with `TrackerOpenLink` (T6; expect a trivial conflict on this constant with T3a's tracker verbs);
        // 77 with `TerminalFollowInviteStagingOnly` (S3a); 78 with `SessionCommandsGet`;
        // 80 with the two authored-PR verbs; 87 with the seven conversation-history verbs; 88 with the rename;
        // 92 with the four authored-PR hand-off verbs (preview, notify, start session, link);
        // 93 with `TrackerEdit` (T3a); 94 with `AuthoredPrMerge`; 97 with the three queue verbs; 98 with `SessionMcp`;
        // 106 with the seven pairing and device-admin verbs (W9) and `DeviceSetAdmin`;
        // 111 with the four push verbs and `OperatorPresence` (W13);
        // 112 with `PushDetail` (W16);
        // 117 with the five Act-tier verbs;
        // 121 with send, stop, status and the Device activity query (Act slice 2);
        // 123 with the answer and the per-focus switch (Act slice 3);
        // 126 with the three Run Command verbs;
        // 127 with the offers switch;
        // 128 with `StandupDayRequest`;
        // 129 with `DescribedInterfaceDrawn`.
        // 130 with `AuthoredPrMarkHandled`.
        // 132 with the two keep-awake verbs.
        // 135 with the device-approvals verbs.
        // 136 with `DeviceActPairWatch` (Apple Watch pairing through the phone).
        // 137 with `DeviceRotateToken` (TLS token rotation).
        // 139 with the operator's two push verbs (`PushAdminStatus`, `PushAdminTest`).
        // 142 with `DeviceActDecide` and the decisions switch's two verbs.
        // 146 with the four Slack verbs (S1d), all the operator app's alone.
        // 152 with the six environment-tunnel verbs (G2), none for a network peer.
        // 154 with the Perri queue's two manual-state verbs (Q2m), the verified app's alone.
        // 156 with the satellite's two forwarded manual-state verbs (Q2b), carried on its uplink alone.
        // 157 with the device's signed Perri queue verb (Q2c), the Act hook's alone.
        // 158 with `VisualShow` (agent visuals V-S1), a paired iPhone or iPad's alone.
        // 161 with the three Apple TV pairing verbs (local admin clients only).
        // 163 with the two Apple TV profile verbs (local admin clients only).
        // 165 with the two client diagnostics verbs (a paired iPhone or iPad's report, a local read).
        // 167 with Perri's two review-decision verbs (the verified operator app's alone).
        // 170 with Perri's three run verbs (start, stop, get: the verified operator app's alone).
        // 175 with Perri from devices: the two signed verbs, the review read (the Act hook's
        // alone) and the switch's two verbs (the verified operator app's alone).
        // 177 with Fred's archive and undo verbs (the verified operator app's alone).
        // 178 with `FredArchiveConsent` (the verified operator app's alone).
        // 183 with Perri's auto mode: the signed arm and the unsigned off (the Act hook's
        // alone) and the three local verbs.
        // 184 with `DeviceRename` (local admin clients of the primary only).
        // 188 with new sessions from devices: the switch's two verbs, the
        // options read and the signed create.
        // 189 with `ChangesWatch` (a paired iPhone or iPad looking at open PRs).
        assert_eq!(CLIENT_MSG_VARIANTS, 189);
        assert_eq!(every_client_msg().len(), 189);
    }

    #[test]
    fn fred_archive_and_undo_are_closed_to_network_peers_satellites_and_read_only_kinds() {
        use crate::ipc::devices::DeviceKind;
        let verbs: Vec<ClientMsg> = every_client_msg()
            .into_iter()
            .filter(|m| matches!(variant_name(m).as_str(), "FredArchive" | "FredUndoArchive"))
            .collect();
        assert_eq!(verbs.len(), 2);
        for msg in &verbs {
            assert_eq!(network_policy(msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(!satellite_allowed(msg), "{msg:?}");
            for kind in [DeviceKind::AppleTv, DeviceKind::Unknown] {
                assert!(!kind_allows(kind, msg), "{kind:?}: {msg:?}");
            }
        }
    }

    #[test]
    fn fred_archive_consent_is_refused_to_every_network_peer_paired_devices_included() {
        use crate::data::fred_write_consent::FredArchiveConsentAction;
        use crate::ipc::devices::DeviceKind;
        for action in [
            FredArchiveConsentAction::Enable,
            FredArchiveConsentAction::TurnOff,
        ] {
            let msg = ClientMsg::FredArchiveConsent {
                action,
                operator_nonce: Some("ab12".into()),
            };
            // Tcp, Paired and Routed peers, whatever the sensitive tags say.
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(
                refuse_for_network(&msg, &SensitiveTags::default()),
                "{msg:?}"
            );
            assert!(!satellite_allowed(&msg), "{msg:?}");
            for kind in [DeviceKind::AppleTv, DeviceKind::Unknown] {
                assert!(!kind_allows(kind, &msg), "{kind:?}: {msg:?}");
            }
        }
    }

    #[test]
    fn a_described_interface_report_is_a_paired_devices_verb_not_a_network_one() {
        let report = ClientMsg::DescribedInterfaceDrawn {
            tag: "x1".into(),
            pane_id: "p".into(),
            window_id: "w".into(),
            version: 1,
            errors: 0,
        };
        assert_eq!(network_policy(&report), NetworkPolicy::Refused);
        assert!(!satellite_allowed(&report));
        let tags = SensitiveTags::default();
        assert!(!targets_sensitive_session(&report, &tags));
        tags.mark_tag("x1");
        assert!(targets_sensitive_session(&report, &tags));
        // Bites: the Mac's shape report stays refused too.
        let shape = ClientMsg::RenderedShape {
            tag: "x1".into(),
            window_id: "w".into(),
            pane_ids: vec![],
            rendered_at: chrono::Utc::now(),
        };
        assert_eq!(network_policy(&shape), NetworkPolicy::Refused);
        assert!(!satellite_allowed(&shape));
    }

    fn client_diag_verbs() -> [ClientMsg; 2] {
        [
            ClientMsg::ClientDiagnosticsReport {
                seq: 1,
                snapshot: Default::default(),
            },
            ClientMsg::ClientDiagnosticsGet {
                request_id: "r".into(),
                device: None,
                history: false,
            },
        ]
    }

    #[test]
    fn the_client_diagnostics_verbs_are_never_a_network_or_satellite_verb() {
        for msg in client_diag_verbs() {
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(!satellite_allowed(&msg), "{msg:?}");
            // They name a device, never a session or a focus.
            let tags = SensitiveTags::default();
            tags.mark_tag("x1");
            assert!(!targets_sensitive_session(&msg, &tags), "{msg:?}");
        }
    }

    #[test]
    fn an_apple_tv_or_an_unknown_kind_is_refused_both_client_diagnostics_verbs() {
        use crate::ipc::devices::DeviceKind;
        for kind in [DeviceKind::AppleTv, DeviceKind::Unknown] {
            for msg in client_diag_verbs() {
                assert!(!kind_allows(kind, &msg), "{kind:?} may not send {msg:?}");
            }
        }
        // Bites: a phone and an iPad are not refused here (the report is theirs to send).
        for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
            for msg in client_diag_verbs() {
                assert!(kind_allows(kind, &msg), "{kind:?} may send {msg:?}");
            }
        }
    }

    #[test]
    fn the_client_diagnostics_answers_are_local_only() {
        let result = ServerMsg::ClientDiagnosticsResult {
            seq: 1,
            outcome: crate::ipc::client_diag::ClientDiagOutcome::Stored,
        };
        let resp = ServerMsg::ClientDiagnosticsResp {
            request_id: "r".into(),
            report: serde_json::json!({"devices": []}),
        };
        for msg in [&result, &resp] {
            assert_eq!(classify_server_msg(msg), ServerClass::LocalOnly, "{msg:?}");
            assert!(
                !may_receive(PeerTrust::Tcp, msg, &SensitiveTags::default()),
                "{msg:?}"
            );
        }
    }

    #[test]
    fn the_network_allow_list_is_exactly_the_explicit_read_only_set() {
        let mut allowed: Vec<String> = every_client_msg()
            .iter()
            .filter(|m| network_policy(m) == NetworkPolicy::Allowed)
            .map(variant_name)
            .collect();
        allowed.sort();
        let mut expected: Vec<String> = NETWORK_ALLOWED.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(
            allowed, expected,
            "a new verb must default to refused: classify it deliberately"
        );
    }

    #[test]
    fn every_client_msg_is_covered_by_the_fixture_list_once() {
        let names: Vec<String> = every_client_msg().iter().map(variant_name).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(names.len(), unique.len(), "duplicate fixture: {names:?}");
        // The fixture list must name every allowed verb (so the exactness test
        // above cannot pass vacuously because a fixture is missing).
        for allowed in NETWORK_ALLOWED {
            assert!(
                names.iter().any(|n| n == allowed),
                "no fixture for allowed verb {allowed}"
            );
        }
    }

    /// The only verbs a read-only kind (an Apple TV, a kind this daemon does not
    /// know) may send: subscribe, read the lists, unpair itself. Written out
    /// independently of [`kind_allows`].
    const READ_ONLY_KIND_ALLOWED: &[&str] = &[
        "Hello",
        "Subscribe",
        "Ping",
        "SessionList",
        "FocusList",
        "DeviceUnpairSelf",
    ];

    /// Verbs a read-only kind must be refused, named so a rename of the allow
    /// list cannot quietly widen them.
    const READ_ONLY_KIND_REFUSED: &[&str] = &[
        "DecisionAnswer",
        "MotherAction",
        "PerriAction",
        "SessionInterrupt",
        "SessionControl",
        "SessionAttach",
        "SessionSend",
        "DeviceActAnswer",
        "DeviceActApprove",
        "DeviceActConfirm",
        "DeviceActDecide",
        "DeviceActPerriQueue",
        "DeviceActSend",
        "DeviceActStatus",
        "DeviceActStop",
        "DeviceActPairWatch",
        "DeviceActAccept",
        "DeviceRevoke",
        "DeviceRename",
        "DeviceList",
        "DeviceSetTier",
        "DeviceSetAdmin",
        "DevicePairStart",
        "DevicePairCancel",
        "DeviceRotateToken",
        "DeviceTvRequests",
        "DeviceTvApprove",
        "DeviceTvDeny",
        "DeviceTvSetLevel",
        "DeviceTvProfile",
    ];

    #[test]
    fn an_apple_tv_and_an_unknown_kind_may_only_subscribe_read_the_lists_and_unpair_themselves() {
        use crate::ipc::devices::DeviceKind;
        let msgs = every_client_msg();
        let names: Vec<String> = msgs.iter().map(variant_name).collect();
        for name in READ_ONLY_KIND_ALLOWED.iter().chain(READ_ONLY_KIND_REFUSED) {
            assert!(
                names.iter().any(|n| n == name),
                "no fixture for {name}: the lists above name a verb that does not exist"
            );
        }
        for kind in [DeviceKind::AppleTv, DeviceKind::Unknown] {
            let mut allowed: Vec<String> = msgs
                .iter()
                .filter(|m| kind_allows(kind, m))
                .map(variant_name)
                .collect();
            allowed.sort();
            let mut expected: Vec<String> = READ_ONLY_KIND_ALLOWED
                .iter()
                .map(|s| s.to_string())
                .collect();
            expected.sort();
            assert_eq!(
                allowed, expected,
                "{kind:?}: a new verb must default to refused for a read-only kind"
            );
            for msg in &msgs {
                let name = variant_name(msg);
                if READ_ONLY_KIND_REFUSED.contains(&name.as_str()) {
                    assert!(!kind_allows(kind, msg), "{kind:?} must be refused {name}");
                }
            }
        }
    }

    #[test]
    fn a_phone_an_ipad_a_watch_and_a_satellite_are_refused_nothing_by_the_kind_gate() {
        use crate::ipc::devices::DeviceKind;
        for kind in [
            DeviceKind::Iphone,
            DeviceKind::Ipad,
            DeviceKind::Watch,
            DeviceKind::Satellite,
        ] {
            for msg in every_client_msg() {
                assert!(
                    kind_allows(kind, &msg),
                    "{kind:?} was refused {}",
                    variant_name(&msg)
                );
            }
        }
    }

    /// The only verbs a satellite may send, written out independently of
    /// [`satellite_allowed`].
    const SATELLITE_ALLOWED: &[&str] = &[
        "Hello",
        "Subscribe",
        "Ping",
        "DeviceList",
        "DeviceRevoke",
        "DevicePairStart",
        "DevicePairCancel",
        "DeviceSetAdmin",
        "DeviceSetTier",
        "DeviceAcceptancesReport",
        "DeviceRotateToken",
        // A personal satellite's forwarded manual-state write and history read.
        "PerriHiddenWrite",
        "PerriHiddenHistory",
    ];

    /// The verbs `DeviceHub::act_dispatch` takes, for a `Paired` peer with a
    /// device id, written out independently of the hook (slices 2 and 3 extend it).
    const ACT_DEVICE_VERBS: &[&str] = &[
        "DeviceActAnswer",
        "DeviceActApprove",
        "DeviceActConfirm",
        "DeviceActDecide",
        "DeviceActPerriAuto",
        "DeviceActPerriDecide",
        "DeviceActPerriQueue",
        "DeviceActPerriStart",
        "DeviceActSend",
        "DeviceActStatus",
        "DeviceActStop",
        "DevicePerriAutoOff",
        "PerriReviewRead",
    ];

    /// Device Act verbs the daemon takes that no phone sends yet: the phone job
    /// moves each into [`ACT_DEVICE_VERBS`] (precedent: device approvals slice 1).
    const ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE: &[&str] = &["DeviceActPairWatch"];

    /// Verbs the daemon takes that no phone lists (`tests/ios_policy/test_ios_backplane_policy.py`
    /// holds both halves). The phone's half of a new session adds these.
    const ACT_DEVICE_VERBS_NO_PHONE_SENDS_YET: &[&str] =
        &["DeviceActSessionCreate", "NewSessionOptionsGet"];

    #[test]
    fn the_act_hook_takes_exactly_the_device_act_verbs_for_a_paired_device_only() {
        use crate::ipc::device_hub::{DeviceHub, Dispatched};
        let dir = tempfile::tempdir().unwrap();
        let registry = std::sync::Arc::new(
            crate::ipc::devices::DeviceRegistry::load(dir.path().join("devices.json")).unwrap(),
        );
        let hub = DeviceHub::new(
            registry,
            std::time::Duration::from_secs(300),
            "127.0.0.1".into(),
            1,
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let handled = |msg: &ClientMsg, trust: PeerTrust, dev: Option<&str>| {
            hub.act_dispatch(msg, trust, dev, "conn", &tx) == Dispatched::Handled
        };
        for msg in every_client_msg() {
            let name = variant_name(&msg);
            let expected = ACT_DEVICE_VERBS.contains(&name.as_str())
                || ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE.contains(&name.as_str())
                || ACT_DEVICE_VERBS_NO_PHONE_SENDS_YET.contains(&name.as_str());
            assert_eq!(
                handled(&msg, PeerTrust::Paired, Some("dev_x")),
                expected,
                "{name}"
            );
            assert!(
                !handled(&msg, PeerTrust::Paired, None),
                "{name}: no device id"
            );
            for trust in [
                PeerTrust::OperatorApp,
                PeerTrust::LocalOther,
                PeerTrust::Tcp,
                PeerTrust::Routed,
                PeerTrust::Satellite {
                    admin: SatelliteAdmin::Full,
                },
            ] {
                assert!(!handled(&msg, trust, Some("dev_x")), "{name} for {trust:?}");
            }
        }
        for name in ACT_DEVICE_VERBS
            .iter()
            .chain(ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE)
            .chain(ACT_DEVICE_VERBS_NO_PHONE_SENDS_YET)
        {
            assert!(
                every_client_msg().iter().any(|m| variant_name(m) == *name),
                "no fixture for {name}"
            );
        }
    }

    #[test]
    fn a_satellite_may_send_exactly_the_allowed_verbs_and_no_other_client_message() {
        for msg in every_client_msg() {
            let allowed = SATELLITE_ALLOWED.contains(&variant_name(&msg).as_str());
            assert_eq!(satellite_allowed(&msg), allowed, "{msg:?}");
        }
        for name in SATELLITE_ALLOWED {
            assert!(
                every_client_msg().iter().any(|m| variant_name(m) == *name),
                "no fixture for {name}"
            );
        }
    }

    #[test]
    fn every_refused_verb_is_refused_for_a_network_peer_whatever_the_tag_or_agent() {
        let tags = SensitiveTags::in_memory();
        for msg in every_client_msg() {
            let allowed = NETWORK_ALLOWED.contains(&variant_name(&msg).as_str());
            assert_eq!(!refuse_for_network(&msg, &tags), allowed, "{msg:?}");
        }
        // Still refused for an agent and tag nobody would call sensitive.
        let spawn = ClientMsg::SessionSpawn {
            tag: "x1".into(),
            agent_name: "claude".into(),
            view_name: "v".into(),
            cwd: Some("/tmp".into()),
            session_id: None,
            remote_control: false,
            no_codebase: false,
        };
        assert!(refuse_for_network(&spawn, &tags));
    }

    #[test]
    fn a_network_peer_may_still_attach_detach_and_list_for_an_ordinary_session() {
        let tags = SensitiveTags::in_memory();
        for msg in [
            ClientMsg::SessionAttach {
                tag: "cody-x".into(),
                host: None,
                approval_cards: false,
            },
            ClientMsg::SessionDetach {
                tag: "cody-x".into(),
                host: None,
            },
            ClientMsg::SessionList { host: None },
            ClientMsg::Ping,
        ] {
            assert!(!refuse_for_network(&msg, &tags), "{msg:?}");
        }
        // Allowed verbs stay refused for a sensitive tag.
        let sensitive = tags_with("cody-x");
        assert!(refuse_for_network(
            &ClientMsg::SessionAttach {
                tag: "cody-x".into(),
                host: None,
                approval_cards: false
            },
            &sensitive
        ));
        assert!(refuse_for_network(
            &ClientMsg::ActivitySnapshotRequest {
                tag: "cody-x".into(),
                host: None
            },
            &sensitive
        ));
    }

    #[test]
    fn a_network_peer_cannot_write_to_interrupt_or_answer_a_permission_for_any_session_whatever_its_tag(
    ) {
        let tags = SensitiveTags::in_memory();
        for tag in ["cody-x", "x1", "", "ghost", "claudia"] {
            for msg in [
                ClientMsg::SessionSend {
                    tag: tag.into(),
                    text: "hi".into(),
                    images: vec![],
                    client_ref: None,
                },
                ClientMsg::SessionInterrupt { tag: tag.into() },
                ClientMsg::SessionControl {
                    tag: tag.into(),
                    action: SessionAction::Stop,
                },
                ClientMsg::SessionAnswerPermission {
                    tag: tag.into(),
                    request_id: "r".into(),
                    decision: PermissionDecision::Allow,
                },
            ] {
                assert!(refuse_for_network(&msg, &tags), "{msg:?}");
                assert!(refused_for_network(&msg), "{msg:?}");
            }
        }
    }

    // ── work-send scope ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn the_work_send_scope_is_visible_inside_it_across_awaits_and_only_inside_it() {
        assert!(!in_work_send());
        within_work_send(async {
            assert!(in_work_send());
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            assert!(in_work_send(), "the scope must survive await points");
        })
        .await;
        assert!(!in_work_send(), "the scope ends with the future");
    }

    #[tokio::test]
    async fn within_work_send_returns_the_value_of_the_future_it_wraps() {
        assert_eq!(within_work_send(async { 41 + 1 }).await, 42);
    }

    // ── network-driven sessions ───────────────────────────────────────────────

    #[test]
    fn a_tag_a_network_peer_wrote_to_is_network_driven_but_not_thereby_sensitive() {
        let tags = SensitiveTags::in_memory();
        assert!(!tags.is_network_driven("cody-a"));
        tags.mark_network_driven("cody-a");
        assert!(tags.is_network_driven("cody-a"));
        assert!(!tags.is_network_driven("cody-b"));
        assert!(
            !tags.tag_is_sensitive("cody-a"),
            "a network peer may keep conversing with a session it drove"
        );
        // A clone shares the registry.
        let clone = tags.clone();
        clone.mark_network_driven("cody-c");
        assert!(tags.is_network_driven("cody-c"));
    }

    // ── bounded opaque-tag memory ─────────────────────────────────────────────

    #[test]
    fn an_oversized_tag_never_ends_up_as_a_key_and_its_stand_in_is_short_and_unrelated() {
        let tags = SensitiveTags::in_memory();
        for i in 0..100 {
            let junk = format!("{i:04}{}:fred", "j".repeat(1000));
            assert!(tags.tag_is_sensitive(&junk));
            let opaque = tags.opaque_tag(&junk);
            assert!(opaque.len() <= 64, "stand-in is {} bytes", opaque.len());
            assert!(!opaque.contains("jjjj"), "{opaque}");
        }
        assert!(
            tags.ephemeral_footprint_bytes() < 100 * 256,
            "oversized tags were retained: {} bytes held",
            tags.ephemeral_footprint_bytes()
        );
    }

    #[test]
    fn ordinary_short_tags_keep_a_stable_stand_in() {
        let tags = SensitiveTags::in_memory();
        let first = tags.opaque_tag("x:fred");
        assert_eq!(first, tags.opaque_tag("x:fred"));
        assert_ne!(first, tags.opaque_tag("y:fred"));
    }

    #[test]
    fn the_total_bytes_held_for_stand_ins_stay_capped_even_with_thousands_of_mid_sized_tags() {
        let tags = SensitiveTags::in_memory();
        for i in 0..4096 {
            let mid = format!("{i:05}{}:fred", "m".repeat(190));
            let _ = tags.opaque_tag(&mid);
        }
        assert!(
            tags.ephemeral_footprint_bytes() <= 512 * 1024,
            "4096 x ~200-byte tags hold {} bytes; the total must be capped (512 KiB)",
            tags.ephemeral_footprint_bytes()
        );
    }

    // ── persistence that fails open ───────────────────────────────────────────

    fn registry_in(dir: &Path) -> PathBuf {
        registry_path_beside(&dir.join("daemon-sessions.json"))
    }

    fn sentinel_beside(registry: &Path) -> PathBuf {
        registry.with_file_name("sensitive-tags.dirty")
    }

    /// A writer that really writes while `fail_next` is 0 and fails (and counts
    /// the attempt) while it is positive; `fail_always` overrides.
    struct ScriptedDisk {
        fail_always: Arc<AtomicBool>,
        fail_next: Arc<AtomicUsize>,
        attempts: Arc<AtomicUsize>,
    }

    impl ScriptedDisk {
        fn new() -> (Self, RegistryWriter) {
            let disk = Self {
                fail_always: Arc::new(AtomicBool::new(false)),
                fail_next: Arc::new(AtomicUsize::new(0)),
                attempts: Arc::new(AtomicUsize::new(0)),
            };
            let (always, next, attempts) = (
                Arc::clone(&disk.fail_always),
                Arc::clone(&disk.fail_next),
                Arc::clone(&disk.attempts),
            );
            let writer: RegistryWriter = Arc::new(move |path: &Path, bytes: &[u8]| {
                attempts.fetch_add(1, Ordering::SeqCst);
                if always.load(Ordering::SeqCst) {
                    return Err(std::io::Error::other("disk full"));
                }
                // Hand-rolled decrement-if-positive: `fetch_update` is renamed
                // `try_update` on newer toolchains (deprecated under -D warnings),
                // and older ones lack `try_update`, so avoid both.
                loop {
                    let n = next.load(Ordering::SeqCst);
                    if n == 0 {
                        break;
                    }
                    if next
                        .compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        return Err(std::io::Error::other("transient"));
                    }
                }
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(path, bytes)
            });
            (disk, writer)
        }
        fn attempts(&self) -> usize {
            self.attempts.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn a_registry_that_cannot_be_written_still_protects_the_tag_retries_a_bounded_number_of_times_and_goes_degraded_with_a_sentinel(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        let (disk, writer) = ScriptedDisk::new();
        let tags = SensitiveTags::persisted_with_writer(path.clone(), writer);
        assert!(
            !tags.is_degraded(),
            "a registry on a healthy disk starts healthy"
        );
        assert!(!sentinel_beside(&path).exists());

        disk.fail_always.store(true, Ordering::SeqCst);
        let before = disk.attempts();
        tags.mark_tag("cody-x");

        assert!(
            tags.tag_is_sensitive("cody-x"),
            "a failed write must not un-protect the tag in memory"
        );
        let used = disk.attempts() - before;
        assert!(
            (2..=5).contains(&used),
            "a failing write is retried a bounded number of times, used {used}"
        );
        assert!(tags.is_degraded());
        assert!(
            sentinel_beside(&path).exists(),
            "the sentinel must record that the registry is incomplete"
        );
    }

    #[test]
    fn a_job_registration_that_cannot_be_persisted_is_kept_in_memory_and_degrades_the_registry_too()
    {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        let (disk, writer) = ScriptedDisk::new();
        let tags = SensitiveTags::persisted_with_writer(path.clone(), writer);

        disk.fail_always.store(true, Ordering::SeqCst);
        tags.mark_job("job-9");

        assert!(tags.job_is_sensitive("job-9"));
        assert!(tags.is_degraded());
        assert!(sentinel_beside(&path).exists());
    }

    #[test]
    fn a_transient_write_failure_is_retried_and_leaves_the_registry_healthy_and_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        let (disk, writer) = ScriptedDisk::new();
        let tags = SensitiveTags::persisted_with_writer(path.clone(), writer);

        disk.fail_next.store(1, Ordering::SeqCst);
        let before = disk.attempts();
        tags.mark_tag("cody-x");

        assert!(
            disk.attempts() - before >= 2,
            "the failed write must have been retried"
        );
        assert!(!tags.is_degraded());
        assert!(!sentinel_beside(&path).exists());
        assert!(
            SensitiveTags::persisted(path).tag_is_sensitive("cody-x"),
            "the retried write must have reached the disk"
        );
    }

    #[test]
    fn a_later_successful_write_clears_the_degraded_state_and_removes_the_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        let (disk, writer) = ScriptedDisk::new();
        let tags = SensitiveTags::persisted_with_writer(path.clone(), writer);

        disk.fail_always.store(true, Ordering::SeqCst);
        tags.mark_tag("cody-x");
        assert!(tags.is_degraded());
        assert!(sentinel_beside(&path).exists());

        disk.fail_always.store(false, Ordering::SeqCst);
        tags.mark_tag("cody-y");

        assert!(!tags.is_degraded());
        assert!(
            !sentinel_beside(&path).exists(),
            "a healthy write must remove the sentinel"
        );
        assert!(tags.tag_is_sensitive("cody-x") && tags.tag_is_sensitive("cody-y"));
    }

    #[test]
    fn after_a_failed_write_and_a_restart_a_resumed_session_is_sensitive_and_a_fresh_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        {
            let (disk, writer) = ScriptedDisk::new();
            let tags = SensitiveTags::persisted_with_writer(path.clone(), writer);
            disk.fail_always.store(true, Ordering::SeqCst);
            tags.mark_tag("cody-x");
            assert!(tags.is_degraded());
        }
        // The registry never reached the disk; only the sentinel did.
        let _ = std::fs::remove_file(&path);
        assert!(sentinel_beside(&path).exists());

        let restarted = SensitiveTags::persisted(path.clone());
        assert!(
            restarted.is_degraded(),
            "a present sentinel means the registry may be missing entries"
        );

        restarted.note_resumed("cody-x");
        assert!(
            restarted.tag_is_sensitive("cody-x"),
            "a resumed session of a degraded registry fails closed"
        );
        assert!(
            !restarted.tag_is_sensitive("cody-fresh"),
            "a session that was not resumed is unaffected"
        );
    }

    #[test]
    fn every_session_resumed_after_a_degraded_restart_is_protected_not_only_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        std::fs::write(sentinel_beside(&path), b"dirty").unwrap();

        // The disk is healthy again, so registering the first resumed tag
        // writes fine; the registry is nevertheless still missing whatever was
        // lost before, so the next resumed session must be protected as well.
        let restarted = SensitiveTags::persisted(path);
        restarted.note_resumed("cody-a");
        restarted.note_resumed("cody-b");
        restarted.note_resumed("cody-c");
        for tag in ["cody-a", "cody-b", "cody-c"] {
            assert!(restarted.tag_is_sensitive(tag), "{tag}");
        }
    }

    #[test]
    fn a_registry_whose_probe_write_fails_at_startup_is_degraded_and_protects_resumed_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        let (disk, writer) = ScriptedDisk::new();
        disk.fail_always.store(true, Ordering::SeqCst);

        let tags = SensitiveTags::persisted_with_writer(path, writer);

        assert!(
            tags.is_degraded(),
            "a registry that cannot be written at startup cannot be trusted"
        );
        tags.note_resumed("cody-x");
        assert!(tags.tag_is_sensitive("cody-x"));
        assert!(!tags.tag_is_sensitive("cody-fresh"));
    }

    #[test]
    fn a_healthy_registry_restart_does_not_make_an_ordinary_resumed_session_sensitive() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        SensitiveTags::persisted(path.clone()).mark_tag("cody-x");

        let restarted = SensitiveTags::persisted(path.clone());
        assert!(!restarted.is_degraded());
        restarted.note_resumed("cody-ordinary");

        assert!(!restarted.tag_is_sensitive("cody-ordinary"));
        assert!(
            restarted.tag_is_sensitive("cody-x"),
            "registered tags survive the restart"
        );
        assert!(!sentinel_beside(&path).exists());
    }

    // ── a registry that is missing, or moved aside, while sessions exist ──────

    fn stale_beside(registry: &Path) -> PathBuf {
        registry.with_file_name("sensitive-tags.json.stale")
    }

    #[test]
    fn a_missing_registry_while_the_session_store_lists_sessions_starts_degraded_until_settled() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        assert!(!path.exists());

        let tags = SensitiveTags::persisted_for_sessions(path.clone(), true);
        assert!(
            tags.is_degraded(),
            "sessions exist but the registry that classified them is gone"
        );
        tags.note_resumed("cody-old");
        assert!(
            tags.tag_is_sensitive("cody-old"),
            "an unregistered resumed session fails closed"
        );
        assert!(!tags.tag_is_sensitive("cody-fresh"));
        assert!(
            sentinel_beside(&path).exists(),
            "registering resumed sessions writes the registry piecemeal: a crash part-way must be seen again"
        );

        tags.settle_lost_history();
        assert!(
            !tags.is_degraded(),
            "once every stored session is registered the registry is current"
        );
        assert!(!sentinel_beside(&path).exists());
        assert!(SensitiveTags::persisted(path).tag_is_sensitive("cody-old"));
    }

    #[test]
    fn a_missing_registry_with_no_stored_sessions_is_a_fresh_install_and_starts_healthy() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());

        let tags = SensitiveTags::persisted_for_sessions(path.clone(), false);

        assert!(!tags.is_degraded());
        assert!(path.exists(), "the probe write creates the registry");
        assert!(!tags.tag_is_sensitive("cody-fresh"));
    }

    #[test]
    fn a_present_registry_with_stored_sessions_is_healthy() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        SensitiveTags::persisted(path.clone()).mark_tag("cody-x");

        let tags = SensitiveTags::persisted_for_sessions(path, true);

        assert!(!tags.is_degraded());
        tags.note_resumed("cody-ordinary");
        assert!(!tags.tag_is_sensitive("cody-ordinary"));
    }

    #[test]
    fn when_neither_the_registry_nor_the_sentinel_can_be_written_the_registry_is_moved_aside_so_a_restart_is_degraded(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        let (disk, writer) = ScriptedDisk::new();
        let tags = SensitiveTags::persisted_with_writer(path.clone(), writer);
        tags.mark_tag("cody-a");
        tags.mark_job("job-a");
        // The double fault: a directory squats on the sentinel's name, so
        // writing the sentinel fails exactly as it would on a full disk.
        std::fs::create_dir(sentinel_beside(&path)).unwrap();
        disk.fail_always.store(true, Ordering::SeqCst);

        tags.mark_tag("cody-b");

        assert!(tags.is_degraded());
        assert!(tags.tag_is_sensitive("cody-b"), "still protected in memory");
        assert!(
            !path.exists() && stale_beside(&path).exists(),
            "the registry was moved aside"
        );
        drop(tags);
        std::fs::remove_dir(sentinel_beside(&path)).unwrap();

        // The disk has recovered; no sentinel exists; the probe write works.
        let restarted = SensitiveTags::persisted_for_sessions(path.clone(), false);
        assert!(
            restarted.is_degraded(),
            "a moved-aside registry must not look healthy"
        );
        assert!(
            restarted.tag_is_sensitive("cody-a"),
            "what the stale registry knew is kept"
        );
        assert!(restarted.job_is_sensitive("job-a"));
        restarted.note_resumed("cody-b");
        assert!(
            restarted.tag_is_sensitive("cody-b"),
            "the registration that was lost is covered by the resume rule"
        );

        restarted.settle_lost_history();
        assert!(!restarted.is_degraded());
        assert!(
            !stale_beside(&path).exists(),
            "a healthy write removes the stale copy"
        );
        assert!(path.exists());
    }

    #[test]
    fn a_leftover_stale_registry_beside_a_present_one_still_degrades_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_in(dir.path());
        SensitiveTags::persisted(path.clone()).mark_tag("cody-x");
        std::fs::write(stale_beside(&path), b"{}").unwrap();

        assert!(SensitiveTags::persisted(path).is_degraded());
    }

    #[test]
    fn note_resumed_on_an_already_registered_tag_changes_nothing() {
        let tags = SensitiveTags::in_memory();
        tags.mark_tag("cody-x");
        tags.note_resumed("cody-x");
        assert!(tags.tag_is_sensitive("cody-x"));
        assert!(
            !tags.is_degraded(),
            "an in-memory registry is never degraded"
        );
    }

    // ── model frames over the network ─────────────────────────────────────────

    use crate::ipc::protocol::{
        AgentModelDefault, LastModelRequest, ModelRequestStatus, PendingModel, RecordedModel,
        ReportedModel, SessionModelState, SwitchPhase,
    };
    use crate::model::store::ModelSource;

    fn full_model_state(tag: &str) -> SessionModelState {
        SessionModelState {
            tag: tag.into(),
            recorded: Some(RecordedModel {
                model: "opus".into(),
                effort: Some("high".into()),
                source: ModelSource::Focus,
            }),
            reported: Some(ReportedModel {
                model: "claude-opus-5-5".into(),
                family: Some("opus".into()),
            }),
            effective_effort: Some("high".into()),
            pending: Some(PendingModel {
                model: "haiku".into(),
                effort: None,
            }),
            phase: SwitchPhase::Waiting,
            running: true,
            warnings: vec![],
            last_request: Some(LastModelRequest {
                actor: "agent:cody".into(),
                to: "haiku".into(),
                status: ModelRequestStatus::PendingTurnEnd,
                ts: chrono::Utc::now(),
                request_id: Some("req-1".into()),
            }),
            posture: Some("Pump the Brakes".into()),
        }
    }

    fn model_defaults_msg() -> ServerMsg {
        ServerMsg::ModelDefaults {
            defaults: BTreeMap::from([(
                "cody".to_owned(),
                AgentModelDefault {
                    model: "haiku".into(),
                    effort: None,
                },
            )]),
            declared: BTreeMap::from([
                ("archie".to_owned(), "opus".to_owned()),
                ("fred".to_owned(), "haiku".to_owned()),
            ]),
        }
    }

    #[test]
    fn a_network_peer_is_not_told_the_budget_posture_or_the_last_request_of_a_focus() {
        let original = full_model_state("cody-x");

        let ServerMsg::SessionModelState(seen) = redact_for_network(
            ServerMsg::SessionModelState(original.clone()),
            &SensitiveTags::in_memory(),
        ) else {
            panic!("still a SessionModelState");
        };

        assert_eq!(
            seen.posture, None,
            "the posture says how much budget the operator has left"
        );
        assert_eq!(
            seen.last_request, None,
            "who asked for what, and why, is the operator's business"
        );
        assert_eq!(
            SessionModelState {
                posture: None,
                last_request: None,
                ..original
            },
            seen,
            "everything else about the focus's model is intact"
        );
    }

    #[test]
    fn a_network_peer_is_not_told_which_model_each_agent_declares() {
        let ServerMsg::ModelDefaults { declared, .. } =
            redact_for_network(model_defaults_msg(), &SensitiveTags::in_memory())
        else {
            panic!("still a ModelDefaults");
        };

        assert!(
            declared.is_empty(),
            "the agents installed on this machine are not a network peer's to list: {declared:?}"
        );
    }

    #[test]
    fn a_network_peer_is_not_told_which_agents_the_user_configured_a_default_model_for() {
        let ServerMsg::ModelDefaults { defaults, declared } =
            redact_for_network(model_defaults_msg(), &SensitiveTags::in_memory())
        else {
            panic!("still a ModelDefaults");
        };

        assert!(
            defaults.is_empty(),
            "the keys of the defaults are agent names the user set up: {defaults:?}"
        );
        assert!(declared.is_empty(), "{declared:?}");
        let wire = serde_json::to_string(&ServerMsg::ModelDefaults { defaults, declared }).unwrap();
        assert!(!wire.contains("cody") && !wire.contains("haiku"), "{wire}");
    }

    #[test]
    fn a_local_peer_gets_the_model_frames_exactly_as_they_are() {
        let tags = SensitiveTags::in_memory();
        for trust in [PeerTrust::LocalOther, PeerTrust::OperatorApp] {
            for msg in [
                ServerMsg::SessionModelState(full_model_state("cody-x")),
                model_defaults_msg(),
            ] {
                let sent = outbound(trust, msg.clone(), &tags).expect("a local peer receives it");
                assert_eq!(
                    serde_json::to_string(&sent).unwrap(),
                    serde_json::to_string(&msg).unwrap(),
                    "{trust:?} gets {msg:?} byte for byte"
                );
            }
        }
    }

    #[test]
    fn a_network_peer_is_still_sent_the_redacted_model_frames_of_an_ordinary_focus() {
        let tags = SensitiveTags::in_memory();

        let state = outbound(
            PeerTrust::Tcp,
            ServerMsg::SessionModelState(full_model_state("cody-x")),
            &tags,
        );
        let defaults = outbound(PeerTrust::Tcp, model_defaults_msg(), &tags);

        assert!(
            matches!(state, Some(ServerMsg::SessionModelState(ref s)) if s.posture.is_none() && s.last_request.is_none())
        );
        assert!(
            matches!(defaults, Some(ServerMsg::ModelDefaults { ref declared, ref defaults }) if declared.is_empty() && defaults.is_empty())
        );
    }

    // ── background-task frames (FND-1) ──────────────────────────────────────

    use crate::ipc::protocol::{TaskEndReason, TaskKind, TaskMeta, TaskStatus};

    /// A `TaskMeta` with EVERY optional field set, so its serialisation shows
    /// every key the type can ever put on the wire.
    fn full_task_meta() -> TaskMeta {
        TaskMeta {
            id: "b7k2m9x1a".into(),
            run_id: Some("run-001".into()),
            task_type: "local_bash".into(),
            kind: TaskKind::Monitor,
            tool_name: Some("Monitor".into()),
            description: "Watch the deploy log".into(),
            subagent_type: Some("Explore".into()),
            workflow_name: Some("release-checks".into()),
            tool_use_id: Some("toolu_1".into()),
            parent_task_id: Some("p1".into()),
            is_backgrounded: Some(true),
            housekeeping: false,
            status: TaskStatus::Stopped,
            end_reason: Some(TaskEndReason::SessionEnded),
            started_at_ms: Some(1_000),
            ended_at_ms: Some(2_000),
            duration_ms: Some(1_000),
            total_tokens: Some(10),
            tool_uses: Some(2),
            last_tool_name: Some("Read".into()),
            has_output: true,
        }
    }

    fn session_tasks_msg(tag: &str) -> ServerMsg {
        ServerMsg::SessionTasks {
            tag: tag.into(),
            session_id: Some("sess-1".into()),
            daemon_epoch: "epoch-1".into(),
            stop_supported: Some(true),
            tasks: vec![full_task_meta()],
        }
    }

    fn session_task_detail_msg(tag: &str) -> ServerMsg {
        ServerMsg::SessionTaskDetail {
            tag: tag.into(),
            task_id: "b7k2m9x1a".into(),
            preview: Some("SECRET-OUTPUT-1 last line".into()),
            progress_summary: Some("SECRET-OUTPUT-2 progress".into()),
            completion_summary: Some("SECRET-OUTPUT-3 completion".into()),
            prompt: Some("SECRET-OUTPUT-4 prompt".into()),
        }
    }

    fn wire(msg: &ServerMsg) -> String {
        serde_json::to_string(msg).unwrap()
    }

    #[test]
    fn the_task_list_is_classified_with_its_focus_and_the_task_detail_is_local_only() {
        assert_eq!(
            classify_server_msg(&session_tasks_msg("cody-x")),
            ServerClass::Focus("cody-x")
        );
        assert_eq!(
            classify_server_msg(&session_task_detail_msg("cody-x")),
            ServerClass::LocalOnly
        );
        // The class does not depend on the tag.
        assert_eq!(
            classify_server_msg(&session_task_detail_msg("fred")),
            ServerClass::LocalOnly
        );
    }

    #[test]
    fn a_network_peer_never_receives_a_task_detail_whatever_the_focus() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive", "fred", "teri"] {
            let msg = session_task_detail_msg(tag);
            assert!(!may_receive(PeerTrust::Tcp, &msg, &tags), "{tag}");
            assert!(outbound(PeerTrust::Tcp, msg, &tags).is_none(), "{tag}");
        }
    }

    #[test]
    fn a_local_peer_receives_a_task_detail_exactly_as_it_is() {
        let tags = tags_with("cody-sensitive");
        for trust in [PeerTrust::LocalOther, PeerTrust::OperatorApp] {
            for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
                let msg = session_task_detail_msg(tag);
                assert!(may_receive(trust, &msg, &tags), "{trust:?} {tag}");
                let sent = outbound(trust, msg.clone(), &tags).expect("delivered");
                assert_eq!(wire(&sent), wire(&msg), "{trust:?} {tag}");
            }
        }
    }

    #[test]
    fn the_task_list_of_an_ordinary_focus_reaches_a_network_peer_unchanged() {
        let tags = tags_with("cody-sensitive");
        let msg = session_tasks_msg("cody-ordinary");

        assert!(may_receive(PeerTrust::Tcp, &msg, &tags));
        let sent = outbound(PeerTrust::Tcp, msg.clone(), &tags).expect("delivered");

        assert_eq!(wire(&sent), wire(&msg));
        assert_eq!(
            wire(&redact_for_network(msg.clone(), &tags)),
            wire(&msg),
            "redaction leaves it as it is"
        );
    }

    #[test]
    fn the_task_list_of_a_sensitive_focus_is_withheld_from_a_network_peer() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-sensitive", "fred", "teri", "FRED"] {
            let msg = session_tasks_msg(tag);
            assert!(!may_receive(PeerTrust::Tcp, &msg, &tags), "{tag}");
            assert!(outbound(PeerTrust::Tcp, msg, &tags).is_none(), "{tag}");
        }
    }

    #[test]
    fn a_local_peer_receives_the_task_list_of_every_focus() {
        let tags = tags_with("cody-sensitive");
        for trust in [PeerTrust::LocalOther, PeerTrust::OperatorApp] {
            for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
                assert!(
                    may_receive(trust, &session_tasks_msg(tag), &tags),
                    "{trust:?} {tag}"
                );
            }
        }
    }

    // ── agent tracker frames (T0b) ────────────────────────────────────────────

    use crate::ipc::protocol::TrackerCounts;

    fn tracker_board_msg(tag: &str) -> ServerMsg {
        let source = "# SECRET-TRACKER-1 title\n\n## SECRET-TRACKER-2 section\n- [ ] SECRET-TRACKER-3 item — todo · SECRET-TRACKER-4 <!-- #item-1 1760540000 -->\n  SECRET-TRACKER-5 note\n  Links: SECRET-TRACKER-6\n";
        let parsed = crate::tracker::parse(source.as_bytes()).expect("a readable board");
        ServerMsg::TrackerBoard {
            tag: tag.into(),
            board: Some(crate::tracker::view::build(
                &parsed,
                &crate::tracker::ViewFacts {
                    path: "/repo/SECRET-TRACKER-7/index.md".into(),
                    topic: "secret-tracker-8".into(),
                    version: 3,
                    ..Default::default()
                },
            )),
        }
    }

    fn tracker_summary_msg(tag: &str) -> ServerMsg {
        ServerMsg::TrackerSummary {
            tag: tag.into(),
            has_tracker: true,
            counts: TrackerCounts {
                todo: 1,
                in_progress: 2,
                blocked: 3,
                needs_you: 4,
                done: 5,
            },
            host: None,
        }
    }

    #[test]
    fn the_tracker_board_is_local_only_and_the_tracker_summary_is_classified_with_its_focus() {
        for tag in ["cody-x", "fred", "teri"] {
            assert_eq!(
                classify_server_msg(&tracker_board_msg(tag)),
                ServerClass::LocalOnly,
                "{tag}"
            );
        }
        assert_eq!(
            classify_server_msg(&ServerMsg::TrackerBoard {
                tag: "cody-x".into(),
                board: None
            }),
            ServerClass::LocalOnly,
            "an empty board frame is as local as a full one"
        );
        assert_eq!(
            classify_server_msg(&tracker_summary_msg("cody-x")),
            ServerClass::Focus("cody-x")
        );
        assert_eq!(
            classify_server_msg(&tracker_summary_msg("fred")),
            ServerClass::Focus("fred")
        );
    }

    #[test]
    fn a_network_peer_never_receives_a_tracker_board_whatever_the_focus() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive", "fred", "teri"] {
            let msg = tracker_board_msg(tag);
            assert!(!may_receive(PeerTrust::Tcp, &msg, &tags), "{tag}");
            assert!(outbound(PeerTrust::Tcp, msg, &tags).is_none(), "{tag}");
        }
    }

    #[test]
    fn a_network_peer_receives_the_tracker_summary_of_an_ordinary_focus_only_and_unchanged() {
        let tags = tags_with("cody-sensitive");
        let msg = tracker_summary_msg("cody-ordinary");

        assert!(may_receive(PeerTrust::Tcp, &msg, &tags));
        let sent = outbound(PeerTrust::Tcp, msg.clone(), &tags).expect("delivered");
        assert_eq!(wire(&sent), wire(&msg));
        assert_eq!(
            wire(&redact_for_network(msg.clone(), &tags)),
            wire(&msg),
            "redaction leaves it as it is"
        );

        for tag in ["cody-sensitive", "fred", "teri", "FRED"] {
            let msg = tracker_summary_msg(tag);
            assert!(!may_receive(PeerTrust::Tcp, &msg, &tags), "{tag}");
            assert!(outbound(PeerTrust::Tcp, msg, &tags).is_none(), "{tag}");
        }
    }

    #[test]
    fn a_local_peer_receives_the_tracker_board_and_summary_of_every_focus_exactly_as_they_are() {
        let tags = tags_with("cody-sensitive");
        for trust in [PeerTrust::LocalOther, PeerTrust::OperatorApp] {
            for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
                for msg in [tracker_board_msg(tag), tracker_summary_msg(tag)] {
                    assert!(may_receive(trust, &msg, &tags), "{trust:?} {tag}");
                    let sent = outbound(trust, msg.clone(), &tags).expect("delivered");
                    assert_eq!(wire(&sent), wire(&msg), "{trust:?} {tag}");
                }
            }
        }
    }

    /// The keys of a `tracker_summary` frame. Written out here, not derived: a
    /// new field fails this test until someone has decided it is safe for a
    /// network peer (no title, text, owner, link, command or path).
    #[test]
    fn a_tracker_summary_carries_only_the_tag_a_flag_and_five_counts() {
        let value = serde_json::to_value(tracker_summary_msg("cody-ordinary")).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["counts", "has_tracker", "tag", "type"]);

        let mut count_keys: Vec<&str> = value["counts"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        count_keys.sort_unstable();
        assert_eq!(
            count_keys,
            ["blocked", "done", "in_progress", "needs_you", "todo"]
        );
        for (key, n) in [
            ("todo", 1),
            ("in_progress", 2),
            ("blocked", 3),
            ("needs_you", 4),
            ("done", 5),
        ] {
            assert_eq!(value["counts"][key], n, "{key}");
        }
    }

    #[test]
    fn nothing_a_network_peer_can_receive_of_a_tracker_carries_board_text() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
            // Control: the board frame really holds the sentinels.
            let board_wire = wire(&tracker_board_msg(tag));
            for n in 1..=7 {
                assert!(
                    board_wire
                        .to_lowercase()
                        .contains(&format!("secret-tracker-{n}")),
                    "control: sentinel {n} is in the board frame: {board_wire}"
                );
            }
            let mut received = vec![];
            for frame in [tracker_board_msg(tag), tracker_summary_msg(tag)] {
                if let Some(sent) = outbound(PeerTrust::Tcp, frame, &tags) {
                    received.push(wire(&sent));
                }
            }
            let json = received.join("\n").to_lowercase();
            assert!(!json.contains("secret-tracker"), "{tag}: {json}");
            assert_eq!(
                received.len(),
                usize::from(tag == "cody-ordinary"),
                "{tag}: {received:?}"
            );
        }
    }

    // ── a task list built from a registry that was told secrets ──────────────

    use crate::ipc::tasks::{parse_task_event, TaskHub};

    /// A registry fed what the CLI reports, with a `SECRET-OUTPUT-` sentinel in every text a task
    /// can have: its prompt, its progress and completion summaries, its last output line, and the
    /// path of its output file. The frames below are built from it, so a field that leaks into the
    /// task list is a field this test sees.
    fn hub_told_secrets() -> TaskHub {
        let mut hub = TaskHub::new();
        let lookup = |_: &str| None::<String>;
        let mut now = 1_000;
        let mut feed = |subtype: &str, body: serde_json::Value| {
            let event = parse_task_event(subtype, body.as_object().unwrap()).expect("a task event");
            now += 1;
            hub.on_event(&event, now, &lookup);
        };
        feed(
            "task_started",
            serde_json::json!({"task_id": "agent1", "description": "review the diff", "task_type": "local_agent", "prompt": "SECRET-OUTPUT-PROMPT review the confidential diff"}),
        );
        feed(
            "task_progress",
            serde_json::json!({"task_id": "agent1", "summary": "SECRET-OUTPUT-PROGRESS reading the changed files", "usage": {"total_tokens": 7}}),
        );
        feed(
            "task_started",
            serde_json::json!({"task_id": "shell1", "description": "build watcher", "task_type": "local_bash", "is_backgrounded": true}),
        );
        feed(
            "task_started",
            serde_json::json!({"task_id": "done1", "description": "quick job", "task_type": "local_bash"}),
        );
        feed(
            "task_notification",
            serde_json::json!({
                "task_id": "done1", "status": "completed",
                "summary": "SECRET-OUTPUT-DONE the job finished",
                "output_file": "/private/tmp/claude-501/SECRET-OUTPUT-PATH/-work-repo/sess-1/tasks/done1.output",
            }),
        );
        hub.set_preview(
            "shell1",
            Some("SECRET-OUTPUT-PREVIEW last output line".into()),
            now + 1,
            &lookup,
        );
        hub
    }

    /// The `SessionTasks` frame and the `SessionTaskDetail` frames of `tag`, as the daemon builds
    /// them from the registry's current state.
    fn frames_from_a_registry_told_secrets(tag: &str) -> (ServerMsg, Vec<ServerMsg>) {
        let (tasks, details) = hub_told_secrets().current(&|_: &str| None::<String>);
        let list = ServerMsg::SessionTasks {
            tag: tag.into(),
            session_id: Some("sess-1".into()),
            daemon_epoch: "epoch-1".into(),
            stop_supported: None,
            tasks,
        };
        let details = details
            .into_iter()
            .map(|d| ServerMsg::SessionTaskDetail {
                tag: tag.into(),
                task_id: d.task_id,
                preview: d.preview,
                progress_summary: d.progress_summary,
                completion_summary: d.completion_summary,
                prompt: d.prompt,
            })
            .collect();
        (list, details)
    }

    const SECRET_TEXTS: [&str; 4] = [
        "SECRET-OUTPUT-PROMPT",
        "SECRET-OUTPUT-PROGRESS",
        "SECRET-OUTPUT-DONE",
        "SECRET-OUTPUT-PREVIEW",
    ];

    #[test]
    fn nothing_a_network_peer_can_receive_carries_task_text_or_a_path() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
            let (list, details) = frames_from_a_registry_told_secrets(tag);
            // Positive control: the registry really holds the secrets and the detail frames carry them.
            let detail_wire = details.iter().map(wire).collect::<Vec<_>>().join("\n");
            for secret in SECRET_TEXTS {
                assert!(
                    detail_wire.contains(secret),
                    "the control: {secret} is not in the details of {tag}: {detail_wire}"
                );
            }

            let mut received = vec![];
            for frame in std::iter::once(list.clone()).chain(details.clone()) {
                if let Some(sent) = outbound(PeerTrust::Tcp, frame, &tags) {
                    received.push(sent);
                }
            }

            // The task list of an ordinary tag is delivered, and it is the whole of what is.
            let expected_frames = usize::from(tag == "cody-ordinary");
            assert_eq!(received.len(), expected_frames, "{tag}: {received:?}");
            let json = received.iter().map(wire).collect::<Vec<_>>().join("\n");
            for forbidden in [
                "SECRET-OUTPUT",
                "preview",
                "summary",
                "prompt",
                "output_file",
                "/private/tmp",
            ] {
                assert!(!json.contains(forbidden), "{forbidden} in {json}");
            }
            if tag == "cody-ordinary" {
                for id in ["agent1", "shell1", "done1"] {
                    assert!(
                        json.contains(id),
                        "the delivered list is a real one: {json}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_local_peer_is_sent_the_secret_texts_of_the_same_registry() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive"] {
            let (_, details) = frames_from_a_registry_told_secrets(tag);
            let sent: Vec<String> = details
                .into_iter()
                .map(|d| {
                    wire(
                        &outbound(PeerTrust::LocalOther, d, &tags)
                            .expect("a local peer receives details"),
                    )
                })
                .collect();
            let wire = sent.join("\n");
            for secret in SECRET_TEXTS {
                assert!(wire.contains(secret), "{tag}: {secret}");
            }
            assert!(
                !wire.contains("/private/tmp"),
                "no output path, not even for a local peer: {wire}"
            );
        }
    }

    /// The keys a `TaskMeta` may carry on the wire. This list is deliberately
    /// written out here and not derived from the struct: adding a field to
    /// `TaskMeta` must fail this test until someone has decided, here, that the
    /// new field is safe for a network peer (no output, preview, summary,
    /// prompt or path).
    const TASK_META_ALLOWED_KEYS: &[&str] = &[
        "id",
        "run_id",
        "task_type",
        "kind",
        "tool_name",
        "description",
        "subagent_type",
        "workflow_name",
        "tool_use_id",
        "parent_task_id",
        "is_backgrounded",
        "housekeeping",
        "status",
        "end_reason",
        "started_at_ms",
        "ended_at_ms",
        "duration_ms",
        "total_tokens",
        "tool_uses",
        "last_tool_name",
        "has_output",
    ];

    /// Fails unless `meta` has every `Option` field set. The destructuring is exhaustive on
    /// purpose: a field added to `TaskMeta` does not compile here until it is listed, and a field
    /// left `None` in the fixture would be skipped when serialised (the key-set test below would
    /// then pass without ever seeing it).
    fn assert_every_optional_field_is_set(meta: TaskMeta) {
        let TaskMeta {
            id: _,
            run_id,
            task_type: _,
            kind: _,
            tool_name,
            description: _,
            subagent_type,
            workflow_name,
            tool_use_id,
            parent_task_id,
            is_backgrounded,
            housekeeping: _,
            status: _,
            end_reason,
            started_at_ms,
            ended_at_ms,
            duration_ms,
            total_tokens,
            tool_uses,
            last_tool_name,
            has_output: _,
        } = meta;
        let unset: Vec<&str> = [
            ("run_id", run_id.is_none()),
            ("tool_name", tool_name.is_none()),
            ("subagent_type", subagent_type.is_none()),
            ("workflow_name", workflow_name.is_none()),
            ("tool_use_id", tool_use_id.is_none()),
            ("parent_task_id", parent_task_id.is_none()),
            ("is_backgrounded", is_backgrounded.is_none()),
            ("end_reason", end_reason.is_none()),
            ("started_at_ms", started_at_ms.is_none()),
            ("ended_at_ms", ended_at_ms.is_none()),
            ("duration_ms", duration_ms.is_none()),
            ("total_tokens", total_tokens.is_none()),
            ("tool_uses", tool_uses.is_none()),
            ("last_tool_name", last_tool_name.is_none()),
        ]
        .into_iter()
        .filter_map(|(name, is_none)| is_none.then_some(name))
        .collect();
        assert!(
            unset.is_empty(),
            "full_task_meta() must set every optional field, or its key set proves nothing; unset: {unset:?}"
        );
    }

    #[test]
    fn a_task_meta_with_every_optional_field_set_has_exactly_the_approved_keys() {
        assert_every_optional_field_is_set(full_task_meta());
        let value = serde_json::to_value(full_task_meta()).unwrap();
        let keys: std::collections::BTreeSet<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let allowed: std::collections::BTreeSet<&str> =
            TASK_META_ALLOWED_KEYS.iter().copied().collect();

        assert_eq!(
            keys, allowed,
            "TaskMeta changed on the wire. A new field must be classified for network peers: \
             it may carry no output, preview, summary, prompt or path (those go in SessionTaskDetail, \
             which is LocalOnly). Update TASK_META_ALLOWED_KEYS only once that is true."
        );
    }

    #[test]
    fn the_task_list_frame_has_exactly_the_approved_top_level_keys() {
        let value = serde_json::to_value(session_tasks_msg("cody-x")).unwrap();
        let keys: std::collections::BTreeSet<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let allowed: std::collections::BTreeSet<&str> = [
            "type",
            "tag",
            "session_id",
            "daemon_epoch",
            "stop_supported",
            "tasks",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, allowed);
    }

    #[test]
    fn the_task_list_frame_never_contains_the_text_of_a_detail() {
        let (list, details) = frames_from_a_registry_told_secrets("cody-x");

        // Positive control: the same registry's detail frames carry every secret.
        let detail_wire = details.iter().map(wire).collect::<Vec<_>>().join("\n");
        for secret in SECRET_TEXTS {
            assert!(
                detail_wire.contains(secret),
                "the control: {secret} is not in {detail_wire}"
            );
        }
        // The list is a real one: it names the tasks the registry was told about...
        let json = wire(&list);
        for id in ["agent1", "shell1", "done1"] {
            assert!(json.contains(id), "{json}");
        }
        // ...and carries none of what they said.
        assert!(!json.contains("SECRET-OUTPUT"), "{json}");
        assert!(!json.contains("/private/tmp"), "{json}");
    }

    // ── AP0b: the approval frames ─────────────────────────────────────────────

    /// Every new `ServerMsg` that carries (or can carry) a command, a reason, a working
    /// directory or a guard summary.
    fn approval_content_frames() -> Vec<(&'static str, ServerMsg)> {
        use crate::approvals::display::ApprovalDisplay;
        use crate::approvals::request::{Reason, ReasonKind, ToolKind};
        use crate::approvals::wire::{
            AgentWire, AnswerRefusal, ApprovalFlags, ApprovalRequestWire,
        };
        let wire = ApprovalRequestWire {
            request_id: "r1".into(),
            tag: "cody-plain".into(),
            tool_use_id: "toolu_1".into(),
            agent: AgentWire {
                name: "cody".into(),
                subagent: None,
            },
            tool_name: "Bash".into(),
            display_name: "Bash".into(),
            tool_kind: ToolKind::Bash,
            mcp: None,
            input: serde_json::json!({ "command": "rm -rf /tmp/SECRET-COMMAND" }),
            display: ApprovalDisplay {
                lines: vec![],
                command_count: None,
                invisible_count: 0,
                non_ascii_count: 0,
                unparsed: false,
            },
            cwd: Some("/SECRET/cwd".into()),
            reason: Reason {
                kind: ReasonKind::Other,
                text: "SECRET-REASON".into(),
                rule: None,
            },
            flags: ApprovalFlags::default(),
            description: None,
            options: vec![],
            session_rule_candidates: vec![],
            created_at_ms: 1,
            deadline_at_ms: 2,
            repo_is_git: false,
            repo_root: None,
            preview: None,
            device_nonce: Default::default(),
        };
        vec![
            (
                "approval_request",
                ServerMsg::ApprovalRequest {
                    tag: "cody-plain".into(),
                    request: wire.clone(),
                },
            ),
            (
                "approvals_snapshot",
                ServerMsg::ApprovalsSnapshot {
                    requests: vec![wire],
                },
            ),
            (
                "approval_resolved",
                ServerMsg::ApprovalResolved {
                    tag: "cody-plain".into(),
                    request_id: "r1".into(),
                    outcome: "denied".into(),
                    by_window: None,
                    at_ms: 3,
                    tool_use_id: None,
                    by_device: None,
                },
            ),
            (
                "approval_session_rules",
                ServerMsg::ApprovalSessionRules {
                    tag: "cody-plain".into(),
                    rules: vec![],
                },
            ),
            (
                "approval_rules",
                ServerMsg::ApprovalRules {
                    rules: vec![],
                    quarantined: None,
                    path: "/h/.nostromo/approvals/rules.json".into(),
                },
            ),
            (
                "approval_guard_blocked",
                ServerMsg::ApprovalGuardBlocked {
                    tag: "cody-plain".into(),
                    tool_use_id: "toolu_1".into(),
                    entry_id: "e1".into(),
                    at_ms: 4,
                    summary: "Bash ecs_connect".into(),
                },
            ),
            (
                "approval_preview",
                ServerMsg::ApprovalPreview {
                    tag: "cody-plain".into(),
                    request_id: "r1".into(),
                    preview: crate::approvals::wire::ApprovalPreviewWire {
                        state: crate::approvals::wire::PreviewState::Complete,
                        targets: vec![],
                        more: 0,
                    },
                },
            ),
            (
                "approvals_log_page",
                ServerMsg::ApprovalsLogPage {
                    rows: vec![],
                    next_cursor: None,
                    request_id: None,
                },
            ),
            (
                "approvals_log_detail",
                ServerMsg::ApprovalsLogDetail {
                    id: "e1".into(),
                    detail: None,
                },
            ),
            (
                "approvals_log_refused",
                ServerMsg::ApprovalsLogRefused {
                    code: "not_operator_app".into(),
                    request_id: None,
                },
            ),
            (
                "approval_answer_refused",
                ServerMsg::ApprovalAnswerRefused {
                    request_id: "r1".into(),
                    code: AnswerRefusal::NotOperatorApp,
                    outcome: None,
                    reason: None,
                },
            ),
            (
                "session_permission_request",
                ServerMsg::SessionPermissionRequest {
                    tag: "cody-plain".into(),
                    request_id: "r1".into(),
                    tool: "Bash".into(),
                    input: serde_json::json!({ "command": "rm -rf /tmp/SECRET-COMMAND" }),
                },
            ),
        ]
    }

    fn approval_pending(tag: &str) -> ServerMsg {
        ServerMsg::ApprovalPending {
            tag: tag.into(),
            count: 3,
            host: None,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        }
    }

    #[test]
    fn every_approval_frame_that_carries_content_is_local_only() {
        for (name, msg) in approval_content_frames() {
            assert_eq!(classify_server_msg(&msg), ServerClass::LocalOnly, "{name}");
            assert_eq!(
                is_sensitive_server_msg(&msg),
                SensitiveClass::NotSensitive,
                "{name}: LocalOnly is not Teri/Fred data"
            );
        }
    }

    // ── CL1: Claude sign-in frames ────────────────────────────────────────────

    fn claude_login_state() -> ServerMsg {
        use crate::ipc::protocol::{ClaudeLoginPhase, ClaudeLoginSession, ClaudeLoginWatch};
        ServerMsg::ClaudeLoginState {
            needs_login: true,
            claude_bin: Some("/Users/someone/bin/claude".into()),
            watch: ClaudeLoginWatch::Keychain,
            sessions: vec![ClaudeLoginSession {
                tag: "cody-plain".into(),
                hold_id: Some("h1".into()),
                phase: ClaudeLoginPhase::Waiting,
                queued: 2,
                failed_at: "2026-10-18T20:04:09Z".into(),
                auto_resends_left: 3,
            }],
        }
    }

    #[test]
    fn the_claude_login_state_is_local_only_and_a_network_peer_never_receives_it() {
        let msg = claude_login_state();
        assert_eq!(classify_server_msg(&msg), ServerClass::LocalOnly);
        let tags = SensitiveTags::in_memory();
        assert!(!may_receive(PeerTrust::Tcp, &msg, &tags));
        assert!(outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none());
        for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
            assert!(outbound(trust, msg.clone(), &tags).is_some(), "{trust:?}");
        }
    }

    #[test]
    fn the_claude_login_action_is_refused_for_a_network_peer_and_follows_a_sensitive_tag() {
        use crate::ipc::protocol::ClaudeLoginActionKind;
        let action = |tag: &str| ClientMsg::ClaudeLoginAction {
            action: ClaudeLoginActionKind::Retry,
            tag: tag.into(),
            hold_id: Some("h1".into()),
            operator_nonce: None,
        };
        assert_eq!(
            network_policy(&action("cody-plain")),
            NetworkPolicy::Refused
        );
        let tags = tags_with("cody-work");
        assert!(targets_sensitive_session(&action("cody-work"), &tags));
        assert!(!targets_sensitive_session(&action("cody-plain"), &tags));
        assert!(refuse_for_network(&action("cody-plain"), &tags));
    }

    #[test]
    fn the_approval_count_is_scoped_to_its_focus_and_is_the_only_approval_frame_that_is() {
        assert_eq!(
            classify_server_msg(&approval_pending("cody-plain")),
            ServerClass::Focus("cody-plain")
        );
        assert_eq!(
            classify_server_msg(&approval_pending("fred")),
            ServerClass::Focus("fred")
        );
    }

    #[test]
    fn a_network_peer_is_sent_none_of_the_local_only_approval_frames_in_any_path() {
        let tags = SensitiveTags::in_memory();
        for (name, msg) in approval_content_frames() {
            assert!(!may_receive(PeerTrust::Tcp, &msg, &tags), "{name}");
            assert!(
                outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none(),
                "{name}"
            );
            for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
                assert!(
                    may_receive(trust, &msg, &tags),
                    "{name}: a local peer is not filtered here (routing decides)"
                );
            }
        }
    }

    #[test]
    fn a_network_peer_is_sent_the_approval_count_for_a_non_sensitive_tag_and_not_for_a_sensitive_one(
    ) {
        let tags = SensitiveTags::in_memory();
        tags.mark_tag("cody-work");

        let plain = approval_pending("cody-plain");
        assert!(may_receive(PeerTrust::Tcp, &plain, &tags));
        assert_eq!(
            serde_json::to_value(
                outbound(PeerTrust::Tcp, plain.clone(), &tags).expect("delivered")
            )
            .unwrap(),
            serde_json::to_value(&plain).unwrap(),
            "redaction leaves the count exactly as it is"
        );

        for sensitive in ["cody-work", "fred", "teri"] {
            assert!(
                outbound(PeerTrust::Tcp, approval_pending(sensitive), &tags).is_none(),
                "a network peer must never see the count for {sensitive}"
            );
            assert!(
                outbound(PeerTrust::LocalOther, approval_pending(sensitive), &tags).is_some(),
                "a local peer may: {sensitive}"
            );
        }
    }

    #[test]
    fn when_the_sensitive_registry_is_unreadable_a_network_peer_gets_no_approval_count_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let path = registry_path_beside(&dir.path().join("daemon-sessions.json"));
        std::fs::write(&path, b"{not json").unwrap();
        let tags = SensitiveTags::persisted(path);

        assert!(outbound(PeerTrust::Tcp, approval_pending("cody-anything"), &tags).is_none());
    }

    #[test]
    fn a_network_peer_never_gets_a_jobs_free_form_failure_reason_but_keeps_its_cost() {
        let tags = SensitiveTags::in_memory();
        let job: crate::mother::MotherJob = serde_json::from_value(serde_json::json!({
            "id": "j1",
            "state": "failed",
            "failure_reason": "SECRET-REASON gate output",
            "actual_cost_usd": 2.5,
        }))
        .unwrap();
        assert!(job.failure_reason.is_some(), "the fixture carries a reason");

        let redacted = redact_for_network(
            ServerMsg::MotherJobs {
                jobs: vec![job],
                host: None,
            },
            &tags,
        );

        let wire = serde_json::to_string(&redacted).unwrap();
        assert!(!wire.contains("SECRET-REASON"), "{wire}");
        assert!(!wire.contains("failure_reason"), "{wire}");
        assert!(wire.contains("\"actual_cost_usd\":2.5"), "{wire}");
    }

    #[test]
    fn a_network_peer_never_gets_a_failure_reason_in_an_await_notice_either() {
        let tags = SensitiveTags::in_memory();
        let job: crate::mother::MotherJob = serde_json::from_value(serde_json::json!({
            "id": "j2",
            "state": "awaiting",
            "failure_reason": "SECRET-REASON from an earlier failure",
        }))
        .unwrap();

        let redacted = redact_for_network(ServerMsg::MotherAwaitDetected(Box::new(job)), &tags);

        let wire = serde_json::to_string(&redacted).unwrap();
        assert!(!wire.contains("SECRET-REASON"), "{wire}");
        assert!(wire.contains("\"j2\""), "still the same job: {wire}");
    }

    #[test]
    fn redact_for_network_passes_the_approval_count_through_unchanged() {
        let tags = SensitiveTags::in_memory();
        let msg = approval_pending("cody-plain");

        let redacted = redact_for_network(msg.clone(), &tags);

        assert_eq!(
            serde_json::to_value(&redacted).unwrap(),
            serde_json::to_value(&msg).unwrap()
        );
    }

    #[test]
    fn the_approval_client_messages_and_the_superseded_permission_answer_are_refused_for_network_peers(
    ) {
        let tags = SensitiveTags::in_memory();
        let msgs = vec![
            ClientMsg::ApprovalAnswer {
                request_id: "r".into(),
                decision: crate::approvals::wire::ApprovalDecision {
                    kind: crate::approvals::wire::DecisionKind::AllowOnce,
                    note: None,
                    answers: None,
                    candidate_id: None,
                    rule_text: None,
                    scope: None,
                },
                window_id: "w".into(),
                operator_nonce: Some("n".into()),
            },
            ClientMsg::ApprovalRefusalReport {
                request_id: None,
                control: "allow_once".into(),
                channel: crate::approvals::wire::RefusalChannel::AppControl,
            },
            ClientMsg::SessionAnswerPermission {
                tag: "cody-plain".into(),
                request_id: "r".into(),
                decision: PermissionDecision::Allow,
            },
        ];
        for msg in &msgs {
            assert_eq!(network_policy(msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(refused_for_network(msg), "{msg:?}");
            assert!(refuse_for_network(msg, &tags), "{msg:?}");
        }
    }

    #[test]
    fn nothing_in_src_constructs_session_permission_request_outside_tests() {
        // `SessionPermissionRequest` is superseded by `ApprovalRequest`. It stays in the protocol
        // (an older client decodes it), classified `LocalOnly`, and is never built. Allowed
        // mentions: comments, the enum's own definition, and patterns that name no field
        // (`ServerMsg::SessionPermissionRequest { .. }`). A test module (everything from the
        // first `#[cfg(test)]` module of a file) is not scanned.
        fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    rust_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        assert!(
            files.len() > 50,
            "the source tree was found: {} files",
            files.len()
        );

        let mut offenders = Vec::new();
        let mut mentions = 0;
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let production = text.split("#[cfg(test)]\nmod ").next().unwrap_or(&text);
            for (n, line) in production.lines().enumerate() {
                if !line.contains("SessionPermissionRequest") {
                    continue;
                }
                mentions += 1;
                let t = line.trim();
                let is_comment = t.starts_with("//");
                let is_definition =
                    file.ends_with("ipc/protocol.rs") && t == "SessionPermissionRequest {";
                let is_pattern = t.contains("SessionPermissionRequest { .. }");
                if !(is_comment || is_definition || is_pattern) {
                    offenders.push(format!("{}:{}: {t}", file.display(), n + 1));
                }
            }
        }
        assert!(
            mentions >= 3,
            "the scan finds the definition and the classification arms: {mentions}"
        );
        assert!(
            offenders.is_empty(),
            "something constructs (or destructures) SessionPermissionRequest:\n{}",
            offenders.join("\n")
        );
    }

    // ── BA1: stopping a task and reading its output ───────────────────────────

    use crate::ipc::protocol::TaskOutputSource;

    const STOP_OUTCOMES: [TaskStopOutcome; 5] = [
        TaskStopOutcome::Accepted,
        TaskStopOutcome::Refused,
        TaskStopOutcome::Timeout,
        TaskStopOutcome::Unsupported,
        TaskStopOutcome::NotRunning,
    ];

    const OUTPUT_OUTCOMES: [TaskOutputOutcome; 4] = [
        TaskOutputOutcome::Ok,
        TaskOutputOutcome::Unavailable,
        TaskOutputOutcome::Refused,
        TaskOutputOutcome::Error,
    ];

    fn stop_result(tag: &str, outcome: TaskStopOutcome, message: Option<&str>) -> ServerMsg {
        ServerMsg::SessionTaskStopResult {
            request_id: "r".into(),
            tag: tag.into(),
            task_id: "t1".into(),
            outcome,
            message: message.map(str::to_owned),
        }
    }

    fn output_result(
        tag: &str,
        outcome: TaskOutputOutcome,
        text: &str,
        message: Option<&str>,
    ) -> ServerMsg {
        ServerMsg::SessionTaskOutputResult {
            request_id: "r".into(),
            tag: tag.into(),
            task_id: "t1".into(),
            outcome,
            text: text.into(),
            start_offset: 0,
            end_offset: text.len() as u64,
            total_bytes: text.len() as u64,
            source: Some(TaskOutputSource::File),
            message: message.map(str::to_owned),
        }
    }

    const REFUSAL_MESSAGE: &str = "requires_secure_connection: this needs a secure connection";

    #[test]
    fn both_task_results_are_local_only_whatever_the_tag_and_outcome() {
        for tag in ["cody-ordinary", "cody-sensitive", "fred", "teri", ""] {
            for outcome in STOP_OUTCOMES {
                assert_eq!(
                    classify_server_msg(&stop_result(tag, outcome, None)),
                    ServerClass::LocalOnly,
                    "{tag} {outcome:?}"
                );
            }
            for outcome in OUTPUT_OUTCOMES {
                assert_eq!(
                    classify_server_msg(&output_result(tag, outcome, "SECRET-OUTPUT-1", None)),
                    ServerClass::LocalOnly,
                    "{tag} {outcome:?}"
                );
            }
        }
    }

    #[test]
    fn the_task_results_are_not_teri_or_fred_data_themselves() {
        assert_eq!(
            is_sensitive_server_msg(&stop_result("x", TaskStopOutcome::Accepted, None)),
            SensitiveClass::NotSensitive
        );
        assert_eq!(
            is_sensitive_server_msg(&output_result("x", TaskOutputOutcome::Ok, "t", None)),
            SensitiveClass::NotSensitive
        );
    }

    #[test]
    fn a_network_peer_is_never_sent_a_task_result_for_any_tag_even_an_ordinary_one() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive", "fred", "teri"] {
            let mut frames: Vec<ServerMsg> = Vec::new();
            for outcome in STOP_OUTCOMES {
                frames.push(stop_result(tag, outcome, None));
                frames.push(stop_result(tag, outcome, Some("StopTask: a reason")));
            }
            for outcome in OUTPUT_OUTCOMES {
                frames.push(output_result(tag, outcome, "SECRET-OUTPUT-1\n", None));
                frames.push(output_result(
                    tag,
                    outcome,
                    "SECRET-OUTPUT-2\n",
                    Some("a note"),
                ));
                frames.push(output_result(tag, outcome, "", Some("a note")));
            }
            // Dressed up as the refusal: wrong outcome, wrong message, or carrying text.
            frames.push(stop_result(
                tag,
                TaskStopOutcome::Accepted,
                Some(REFUSAL_MESSAGE),
            ));
            frames.push(stop_result(
                tag,
                TaskStopOutcome::NotRunning,
                Some(REFUSAL_MESSAGE),
            ));
            frames.push(stop_result(
                tag,
                TaskStopOutcome::Refused,
                Some("not requires_secure_connection"),
            ));
            frames.push(stop_result(tag, TaskStopOutcome::Refused, None));
            frames.push(output_result(
                tag,
                TaskOutputOutcome::Ok,
                "",
                Some(REFUSAL_MESSAGE),
            ));
            frames.push(output_result(
                tag,
                TaskOutputOutcome::Refused,
                "SECRET-OUTPUT-3",
                Some(REFUSAL_MESSAGE),
            ));
            frames.push(output_result(
                tag,
                TaskOutputOutcome::Refused,
                "",
                Some("a reason"),
            ));
            frames.push(output_result(tag, TaskOutputOutcome::Refused, "", None));

            for msg in frames {
                let delivered = may_receive(PeerTrust::Tcp, &msg, &tags);
                let is_the_refusal = matches!(
                    &msg,
                    ServerMsg::SessionTaskStopResult { outcome: TaskStopOutcome::Refused, message: Some(m), .. }
                        if m.starts_with("requires_secure_connection")
                ) || matches!(
                    &msg,
                    ServerMsg::SessionTaskOutputResult { outcome: TaskOutputOutcome::Refused, text, message: Some(m), .. }
                        if text.is_empty() && m.starts_with("requires_secure_connection")
                );
                assert_eq!(delivered, is_the_refusal, "{tag}: {}", wire(&msg));
                if !is_the_refusal {
                    assert!(
                        outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none(),
                        "{tag}: {}",
                        wire(&msg)
                    );
                }
            }
        }
    }

    #[test]
    fn the_typed_refusal_of_a_task_verb_is_delivered_to_a_network_peer_for_any_tag() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
            let stop = stop_result(tag, TaskStopOutcome::Refused, Some(REFUSAL_MESSAGE));
            let output = output_result(tag, TaskOutputOutcome::Refused, "", Some(REFUSAL_MESSAGE));
            for msg in [stop, output] {
                assert!(is_refusal(&msg), "{}", wire(&msg));
                assert!(
                    may_receive(PeerTrust::Tcp, &msg, &tags),
                    "{tag}: {}",
                    wire(&msg)
                );
                let sent =
                    outbound(PeerTrust::Tcp, msg.clone(), &tags).expect("the refusal is delivered");
                assert_eq!(
                    wire(&sent),
                    wire(&msg),
                    "{tag}: nothing in the refusal is redacted away or added"
                );
            }
        }
    }

    #[test]
    fn a_local_peer_receives_every_task_result_unchanged() {
        let tags = tags_with("cody-sensitive");
        for trust in [PeerTrust::LocalOther, PeerTrust::OperatorApp] {
            for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
                for msg in [
                    stop_result(tag, TaskStopOutcome::Accepted, None),
                    stop_result(tag, TaskStopOutcome::Refused, Some("StopTask: no")),
                    output_result(tag, TaskOutputOutcome::Ok, "SECRET-OUTPUT-1\n", None),
                ] {
                    assert!(may_receive(trust, &msg, &tags), "{trust:?} {tag}");
                    let sent = outbound(trust, msg.clone(), &tags).expect("delivered");
                    assert_eq!(wire(&sent), wire(&msg), "{trust:?} {tag}");
                }
            }
        }
    }

    #[test]
    fn both_task_verbs_are_refused_for_a_network_peer_whatever_the_tag() {
        let tags = SensitiveTags::in_memory();
        for tag in ["cody-ordinary", "x1", "", "ghost", "fred"] {
            for msg in [
                ClientMsg::SessionTaskStop {
                    request_id: "r".into(),
                    tag: tag.into(),
                    task_id: "t1".into(),
                },
                ClientMsg::SessionTaskOutput {
                    request_id: "r".into(),
                    tag: tag.into(),
                    task_id: "t1".into(),
                    offset: Some(0),
                    max_bytes: 4096,
                },
                ClientMsg::SessionTaskOutput {
                    request_id: "r".into(),
                    tag: tag.into(),
                    task_id: "t1".into(),
                    offset: None,
                    max_bytes: 4096,
                },
            ] {
                assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
                assert!(refused_for_network(&msg), "{msg:?}");
                assert!(refuse_for_network(&msg, &tags), "{msg:?}");
            }
        }
    }

    #[test]
    fn neither_task_verb_is_on_the_network_allow_list() {
        assert!(!NETWORK_ALLOWED.contains(&"SessionTaskStop"));
        assert!(!NETWORK_ALLOWED.contains(&"SessionTaskOutput"));
        let names: Vec<String> = every_client_msg().iter().map(variant_name).collect();
        assert!(
            names.iter().any(|n| n == "SessionTaskStop"),
            "the fixture list names the stop verb"
        );
        assert!(
            names.iter().any(|n| n == "SessionTaskOutput"),
            "the fixture list names the output verb"
        );
    }

    #[test]
    fn both_task_verbs_are_listed_as_targeting_a_sensitive_session_by_their_tag() {
        let tags = tags_with("cody-sensitive");
        let stop = |tag: &str| ClientMsg::SessionTaskStop {
            request_id: "r".into(),
            tag: tag.into(),
            task_id: "t1".into(),
        };
        let output = |tag: &str| ClientMsg::SessionTaskOutput {
            request_id: "r".into(),
            tag: tag.into(),
            task_id: "t1".into(),
            offset: None,
            max_bytes: 4096,
        };
        for tag in ["cody-sensitive", "fred", "teri", "FRED"] {
            assert!(targets_sensitive_session(&stop(tag), &tags), "stop {tag}");
            assert!(
                targets_sensitive_session(&output(tag), &tags),
                "output {tag}"
            );
        }
        for tag in ["cody-ordinary", "x1"] {
            assert!(!targets_sensitive_session(&stop(tag), &tags), "stop {tag}");
            assert!(
                !targets_sensitive_session(&output(tag), &tags),
                "output {tag}"
            );
        }
    }

    // ── conversation history ──────────────────────────────────────────────────

    fn conversation_msgs() -> Vec<ClientMsg> {
        every_client_msg()
            .into_iter()
            .filter(|m| variant_name(m).starts_with("Conversation"))
            .collect()
    }

    #[test]
    fn every_conversation_verb_is_refused_for_a_network_peer() {
        let msgs = conversation_msgs();
        assert_eq!(msgs.len(), 8, "a new Conversation verb needs a policy row");
        let tags = SensitiveTags::in_memory();
        for msg in msgs {
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(refuse_for_network(&msg, &tags), "{msg:?}");
            assert!(!NETWORK_ALLOWED.contains(&variant_name(&msg).as_str()));
        }
    }

    #[test]
    fn no_conversation_frame_reaches_a_network_peer() {
        let tags = SensitiveTags::in_memory();
        let frames = [
            ServerMsg::ConversationHistory {
                request_id: "r".into(),
                entries: vec![],
                first_prompts_enabled: true,
                include_outside: false,
                outside_ready: false,
                degraded_kept: None,
                revision: 1,
                referenced_space_folders: vec![],
                spaces_root: None,
            },
            ServerMsg::ConversationResumeResult {
                request_id: "r".into(),
                outcome: crate::ipc::protocol::ConversationResumeOutcome::Switch,
                tag: Some("t".into()),
                reason: None,
                agent: None,
                project_path: None,
                label: None,
                title: None,
            },
            ServerMsg::ConversationHistoryChanged { revision: 2 },
            ServerMsg::ConversationResumeFailed {
                tag: "t".into(),
                reason: "not_found_here".into(),
            },
        ];
        for frame in frames {
            assert_eq!(
                classify_server_msg(&frame),
                ServerClass::LocalOnly,
                "{frame:?}"
            );
            assert!(
                outbound(PeerTrust::Tcp, frame.clone(), &tags).is_none(),
                "{frame:?}"
            );
        }
    }

    // ── slash commands: the commands verb ─────────────────────────────────────

    fn commands_get(tag: &str) -> ClientMsg {
        ClientMsg::SessionCommandsGet {
            request_id: "r".into(),
            tag: tag.into(),
        }
    }

    fn commands_answer(tag: &str) -> ServerMsg {
        ServerMsg::SessionCommands {
            request_id: "r".into(),
            tag: tag.into(),
            source: "cli".into(),
            commands: vec![crate::ipc::protocol::SlashCommandEntry {
                name: "SECRET-SKILL-NAME".into(),
                description: Some("SECRET-SKILL-DESCRIPTION".into()),
                argument_hint: None,
                aliases: vec![],
                builtin: false,
            }],
        }
    }

    #[test]
    fn the_commands_verb_is_refused_for_a_network_peer_whatever_the_tag() {
        let tags = SensitiveTags::in_memory();
        for tag in ["cody-ordinary", "x1", "", "ghost", "fred"] {
            let msg = commands_get(tag);
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(refused_for_network(&msg), "{msg:?}");
            assert!(refuse_for_network(&msg, &tags), "{msg:?}");
        }
        assert!(!NETWORK_ALLOWED.contains(&"SessionCommandsGet"));
        let names: Vec<String> = every_client_msg().iter().map(variant_name).collect();
        assert!(names.iter().any(|n| n == "SessionCommandsGet"));
    }

    #[test]
    fn the_commands_verb_is_listed_as_targeting_a_sensitive_session_by_its_tag() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-sensitive", "fred", "teri", "FRED"] {
            assert!(
                targets_sensitive_session(&commands_get(tag), &tags),
                "{tag}"
            );
        }
        for tag in ["cody-ordinary", "x1"] {
            assert!(
                !targets_sensitive_session(&commands_get(tag), &tags),
                "{tag}"
            );
        }
    }

    #[test]
    fn the_commands_answer_never_reaches_a_network_peer_but_reaches_a_local_one_unchanged() {
        let tags = tags_with("cody-sensitive");
        for tag in ["cody-ordinary", "cody-sensitive", "fred"] {
            let msg = commands_answer(tag);
            assert!(
                matches!(classify_server_msg(&msg), ServerClass::LocalOnly),
                "{tag}"
            );
            assert!(!may_receive(PeerTrust::Tcp, &msg, &tags), "{tag}");
            assert!(
                outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none(),
                "{tag}"
            );
            for trust in [PeerTrust::LocalOther, PeerTrust::OperatorApp] {
                assert!(may_receive(trust, &msg, &tags), "{trust:?} {tag}");
                let sent = outbound(trust, msg.clone(), &tags).expect("delivered");
                assert_eq!(wire(&sent), wire(&msg), "{trust:?} {tag}");
            }
        }
    }

    // ── 2a: remote shell frames (FND-1) ───────────────────────────────────────

    fn remote_client_frames() -> Vec<(&'static str, ClientMsg)> {
        vec![
            (
                "remote_shell_targets_request",
                ClientMsg::RemoteShellTargetsRequest,
            ),
            (
                "remote_shell_open",
                ClientMsg::RemoteShellOpen {
                    tag: "x1".into(),
                    project: "admin-portal".into(),
                    environment: "production".into(),
                    service: "scheduler".into(),
                    shell_type: "shell".into(),
                },
            ),
            (
                "remote_shell_answer",
                ClientMsg::RemoteShellAnswer {
                    request_id: "r1".into(),
                    decision: "connect".into(),
                    invite_follow: true,
                },
            ),
            (
                "terminal_keep_alive",
                ClientMsg::TerminalKeepAlive {
                    terminal_id: "t1".into(),
                },
            ),
            (
                "terminal_remote_summary_request",
                ClientMsg::TerminalRemoteSummaryRequest,
            ),
        ]
    }

    fn remote_server_frames() -> Vec<(&'static str, ServerMsg)> {
        use crate::ipc::protocol::{
            RemoteRequester, RemoteShellEnvironment, RemoteShellProject, TerminalTarget,
        };
        vec![
            (
                "remote_shell_targets",
                ServerMsg::RemoteShellTargets {
                    configured: true,
                    problem: None,
                    projects: vec![RemoteShellProject {
                        name: "admin-portal".into(),
                        default_service: Some("portal".into()),
                        environments: vec![RemoteShellEnvironment {
                            name: "production".into(),
                            services: vec!["scheduler".into()],
                        }],
                    }],
                    shell_types: vec!["shell".into()],
                    repo_paths: Default::default(),
                },
            ),
            (
                "remote_shell_confirm_request",
                ServerMsg::RemoteShellConfirmRequest {
                    request_id: "r1".into(),
                    tag: Some("cody-plain".into()),
                    target: TerminalTarget {
                        project: "admin-portal".into(),
                        environment: "production".into(),
                        service: "scheduler".into(),
                        shell_type: "shell".into(),
                    },
                    requested_by: RemoteRequester {
                        kind: "focus".into(),
                        tag: Some("cody-plain".into()),
                        agent: Some("cody".into()),
                    },
                    reason: Some("SECRET-REASON".into()),
                    expires_at: "2026-10-25T12:00:00Z".into(),
                    shell_command: Some("SECRET-COMMAND".into()),
                    profile: Some("SECRET-PROFILE".into()),
                    cluster: Some("SECRET-CLUSTER".into()),
                },
            ),
            (
                "terminal_remote_summary",
                ServerMsg::TerminalRemoteSummary {
                    shells: vec![crate::ipc::protocol::RemoteShellSummary {
                        label: "admin-portal production scheduler".into(),
                        target: TerminalTarget {
                            project: "admin-portal".into(),
                            environment: "production".into(),
                            service: "scheduler".into(),
                            shell_type: "shell".into(),
                        },
                        opened_at: chrono::Utc::now(),
                    }],
                },
            ),
            (
                "remote_shell_resolved",
                ServerMsg::RemoteShellResolved {
                    request_id: "r1".into(),
                    outcome: "connect_failed".into(),
                    reason: Some("not_available".into()),
                    remedy: Some("restart".into()),
                    detail: Some("SECRET-DETAIL".into()),
                },
            ),
        ]
    }

    #[test]
    fn every_remote_shell_client_frame_is_refused_to_a_network_peer() {
        for (name, msg) in remote_client_frames() {
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{name}");
        }
    }

    #[test]
    fn every_remote_shell_client_frame_is_in_the_exhaustive_fixture_list() {
        let names: Vec<String> = every_client_msg().iter().map(variant_name).collect();
        for want in [
            "RemoteShellTargetsRequest",
            "RemoteShellOpen",
            "RemoteShellAnswer",
            "TerminalKeepAlive",
            "TerminalRemoteSummaryRequest",
        ] {
            assert!(
                names.iter().any(|n| n == want),
                "{want} is not in every_client_msg()"
            );
        }
    }

    #[test]
    fn every_remote_shell_server_frame_is_local_only_and_never_reaches_a_network_peer() {
        let tags = SensitiveTags::in_memory();
        for (name, msg) in remote_server_frames() {
            assert_eq!(classify_server_msg(&msg), ServerClass::LocalOnly, "{name}");
            assert!(!may_receive(PeerTrust::Tcp, &msg, &tags), "{name}");
            assert!(
                outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none(),
                "{name}"
            );
            // The same frame is delivered to local connections.
            for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
                assert!(
                    outbound(trust, msg.clone(), &tags).is_some(),
                    "{name} {trust:?}"
                );
            }
        }
    }

    /// Every environment-tunnel frame (G2): asked for, answered and reported
    /// on local connections only. A network peer can do none of it and is told
    /// none of it.
    #[test]
    fn every_env_access_frame_stays_off_the_network() {
        use crate::env_access::{Access, EnvClass};
        let client = [
            ClientMsg::EnvTunnelConfirmAnswer {
                request_id: "r".into(),
                approve: true,
            },
            ClientMsg::EnvTunnelOpen {
                tunnel_id: "t-1".into(),
            },
            ClientMsg::EnvTunnelClose {
                tunnel_id: "t-1".into(),
            },
            ClientMsg::EnvTunnelList,
            ClientMsg::EnvPolicyReloadPreview,
            ClientMsg::EnvPolicyReloadConfirm {
                preview_id: "p".into(),
            },
        ];
        for msg in &client {
            assert_eq!(network_policy(msg), NetworkPolicy::Refused, "{msg:?}");
        }
        let server = [
            ServerMsg::EnvTunnelConfirmRequest {
                request_id: "r".into(),
                tunnel_id: "t-1".into(),
                class: EnvClass::Production,
                access: Access::Read,
                host_class: "portal database".into(),
                launcher: "prod-db".into(),
                ttl_secs: 900,
                focus_tag: Some("x1".into()),
                expires_at: "2026-01-01T00:00:00Z".into(),
            },
            ServerMsg::EnvTunnelResolved {
                request_id: "r".into(),
                outcome: "approved".into(),
            },
            ServerMsg::EnvTunnelOpened {
                tunnel_id: "t-1".into(),
                port: 33100,
                expires_at: "2026-01-01T00:00:00Z".into(),
            },
            ServerMsg::EnvTunnelRefused {
                code: "denied".into(),
            },
            ServerMsg::EnvTunnelList { tunnels: vec![] },
            ServerMsg::EnvPolicyPreview {
                preview_id: "p".into(),
                state: "loaded".into(),
                reason: None,
                tunnels: vec![],
                launchers: vec![],
                current: None,
                removed_tunnels: vec![],
                removed_launchers: vec![],
                watcher: None,
                settings_changed: vec![],
            },
            ServerMsg::EnvPolicyState {
                state: "absent".into(),
                reason: None,
                refused: None,
                watcher: None,
            },
        ];
        let tags = SensitiveTags::in_memory();
        for msg in server {
            assert_eq!(classify_server_msg(&msg), ServerClass::LocalOnly, "{msg:?}");
            assert!(
                outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none(),
                "{msg:?}"
            );
            assert!(outbound(PeerTrust::LocalOther, msg, &tags).is_some());
        }
    }

    /// Every Run Command frame the daemon can send (R1-15).
    fn run_command_server_frames() -> Vec<(&'static str, ServerMsg)> {
        use crate::ipc::protocol::{RunGesture, RunInfoWire, RunOutcome, RunOutputWire, RunSource};
        let started_at = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        vec![
            (
                "run_command_started",
                ServerMsg::RunCommandStarted {
                    run_id: "r1".into(),
                    client_request_id: Some("c1".into()),
                    tag: "x1".into(),
                    script: "ls".into(),
                    cwd: "/tmp".into(),
                    started_at,
                    source: RunSource::Typed,
                    gesture: RunGesture::Modal,
                },
            ),
            (
                "run_command_output",
                ServerMsg::RunCommandOutput {
                    run_id: "r1".into(),
                    text: "out".into(),
                    omitted_lines: 0,
                },
            ),
            (
                "run_command_finished",
                ServerMsg::RunCommandFinished {
                    run_id: "r1".into(),
                    outcome: RunOutcome::Exit,
                    exit_code: Some(0),
                    duration_ms: 5,
                    output: RunOutputWire::default(),
                },
            ),
            (
                "run_command_refused",
                ServerMsg::RunCommandRefused {
                    client_request_id: "c1".into(),
                    code: "empty_command".into(),
                    detail: "d".into(),
                },
            ),
            (
                "run_command_snapshot_begin",
                ServerMsg::RunCommandSnapshotBegin { runs: 1 },
            ),
            (
                "run_command_snapshot_run",
                ServerMsg::RunCommandSnapshotRun {
                    run: RunInfoWire {
                        run_id: "r1".into(),
                        tag: "x1".into(),
                        script: "ls".into(),
                        cwd: "/tmp".into(),
                        started_at,
                        source: RunSource::Typed,
                        gesture: RunGesture::Modal,
                        outcome: None,
                        exit_code: None,
                        duration_ms: None,
                        output: RunOutputWire::default(),
                    },
                },
            ),
            (
                "run_command_snapshot_end",
                ServerMsg::RunCommandSnapshotEnd {
                    delivered: 1,
                    failed: 0,
                },
            ),
            (
                "run_command_run_error",
                ServerMsg::RunCommandRunError {
                    run_id: "r1".into(),
                    code: "frame_too_large".into(),
                },
            ),
        ]
    }

    #[test]
    fn every_run_command_server_frame_is_local_only_and_never_reaches_a_network_peer() {
        let tags = SensitiveTags::in_memory();
        let frames = run_command_server_frames();
        assert_eq!(frames.len(), 8, "one fixture per RunCommand server frame");
        for (name, msg) in frames {
            assert_eq!(classify_server_msg(&msg), ServerClass::LocalOnly, "{name}");
            for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
                assert!(!may_receive(trust, &msg, &tags), "{name} {trust:?}");
                assert!(outbound(trust, msg.clone(), &tags).is_none(), "{name}");
            }
            assert!(
                !may_receive(
                    PeerTrust::Satellite {
                        admin: SatelliteAdmin::ReadOnly
                    },
                    &msg,
                    &tags
                ),
                "{name} satellite"
            );
        }
    }

    #[test]
    fn every_run_command_client_frame_is_refused_for_a_network_peer() {
        for msg in every_client_msg() {
            if variant_name(&msg).starts_with("RunCommand") {
                assert_eq!(network_policy(&msg), NetworkPolicy::Refused);
                assert!(refused_for_network(&msg));
            }
        }
        let count = every_client_msg()
            .iter()
            .filter(|m| variant_name(m).starts_with("RunCommand"))
            .count();
        assert_eq!(count, 3);
    }

    #[test]
    fn a_remote_shell_frame_is_not_teri_or_fred_data_and_names_no_session() {
        let tags = tags_with("cody-sensitive");
        for (name, msg) in remote_server_frames() {
            assert_eq!(
                is_sensitive_server_msg(&msg),
                SensitiveClass::NotSensitive,
                "{name}"
            );
        }
        for (name, msg) in remote_client_frames() {
            assert!(!targets_sensitive_session(&msg, &tags), "{name}");
        }
    }
}
// ── H6-3, H6-11: PaneAction is operator-only; Huey is withheld from the LAN ──

#[cfg(test)]
mod huey_surface_tests {
    use super::*;
    use crate::ipc::protocol::FocusMeta;

    fn pane_action(tag: &str) -> ClientMsg {
        ClientMsg::PaneAction {
            tag: tag.into(),
            pane_id: "report".into(),
            action_id: "report.today".into(),
            operator_nonce: None,
        }
    }

    fn result(tag: &str) -> ServerMsg {
        ServerMsg::PaneActionResult {
            tag: tag.into(),
            pane_id: "report".into(),
            action_id: "report.today".into(),
            ok: true,
            message: None,
            open_url: None,
        }
    }

    #[test]
    fn h6_3_a_network_peer_may_not_send_a_pane_action() {
        assert_eq!(
            network_policy(&pane_action("huey")),
            NetworkPolicy::Refused,
            "acting on a document pane is the operator app's alone"
        );
        assert_eq!(
            network_policy(&pane_action("cody-core-1")),
            NetworkPolicy::Refused
        );
        let tags = SensitiveTags::in_memory();
        assert!(refused_for_network(&pane_action("cody-core-1")));
        assert!(
            may_receive(PeerTrust::OperatorApp, &result("huey"), &tags)
                && may_receive(PeerTrust::LocalOther, &result("huey"), &tags),
            "local peers are answered"
        );
        assert!(
            !may_receive(PeerTrust::Tcp, &result("huey"), &tags),
            "a network peer is never sent a pane action's result"
        );
    }

    #[test]
    fn h6_3_a_pane_action_targets_a_sensitive_session_exactly_when_its_tag_is_one() {
        let tags = SensitiveTags::in_memory();
        assert!(targets_sensitive_session(&pane_action("huey"), &tags));
        assert!(targets_sensitive_session(&pane_action("huey-run"), &tags));
        assert!(!targets_sensitive_session(
            &pane_action("cody-core-1"),
            &tags
        ));
        tags.mark_tag("cody-core-1");
        assert!(targets_sensitive_session(
            &pane_action("cody-core-1"),
            &tags
        ));
    }

    #[test]
    fn t6_a_tracker_open_link_targets_a_sensitive_session_exactly_when_its_tag_is_one() {
        let open_link = |tag: &str| ClientMsg::TrackerOpenLink {
            tag: tag.into(),
            item_id: "deploy-ap".into(),
            link_index: 0,
        };
        let tags = SensitiveTags::in_memory();
        assert!(targets_sensitive_session(&open_link("huey"), &tags));
        assert!(refuse_for_network(&open_link("huey"), &tags));
        assert!(!targets_sensitive_session(&open_link("cody-core-1"), &tags));
        tags.mark_tag("cody-core-1");
        assert!(
            targets_sensitive_session(&open_link("cody-core-1"), &tags),
            "opening a link on a sensitive session's board is refused to a peer without access"
        );
        assert!(refuse_for_network(&open_link("cody-core-1"), &tags));
    }

    #[test]
    fn h6_11_the_huey_focus_and_its_hidden_run_session_are_sensitive_whatever_the_case() {
        let tags = SensitiveTags::in_memory();
        for tag in ["huey", "Huey", "HUEY", "huey-run", "Huey-Run", " huey "] {
            assert!(tags.tag_is_sensitive(tag), "{tag:?}");
        }
        assert!(!tags.tag_is_sensitive("hueys-notes"));
        assert!(!tags.tag_is_sensitive("cody-core-1"));
    }

    #[test]
    fn h6_11_a_focus_on_the_huey_tag_is_sensitive_whatever_agent_runs_in_it() {
        let tags = SensitiveTags::in_memory();
        assert!(tags.focus_is_sensitive("anything", "huey"));
        assert!(tags.focus_is_sensitive("huey", "anything"));
        assert!(tags.focus_is_sensitive("huey-run", "claude"));
        assert!(!tags.focus_is_sensitive("cody-core-1", "cody"));
    }

    fn meta(tag: &str, agent: &str) -> FocusMeta {
        FocusMeta {
            initial_model: None,
            initial_effort: None,
            no_codebase: None,
            tag: tag.into(),
            display_name: "Huey on SECRET".into(),
            agent_name: agent.into(),
            project_name: None,
            org: None,
            is_built_in: true,
            session_summary: Some("SUMMARY".into()),
            label: Some("LABEL".into()),
            project_path: Some("/Users/x".into()),
            select_for_client: None,
            cwd: None,
            keep_running: None,
            started_from: None,
        }
    }

    #[test]
    fn h6_11_a_network_peer_sees_the_huey_focus_only_under_an_opaque_tag() {
        let tags = SensitiveTags::in_memory();
        let ServerMsg::FocusCreated { meta: shown, .. } = redact_for_network(
            ServerMsg::FocusCreated {
                meta: meta("huey", "huey"),
                host: None,
            },
            &tags,
        ) else {
            panic!("expected FocusCreated");
        };
        assert_ne!(shown.tag, "huey", "the tag is replaced");
        assert!(!shown.tag.to_lowercase().contains("huey"), "{}", shown.tag);
        assert_eq!(shown.tag, tags.opaque_tag("huey"), "and stable");
        assert_eq!(shown.display_name, "huey", "only the agent name survives");
        assert!(
            shown.label.is_none()
                && shown.session_summary.is_none()
                && shown.project_path.is_none()
        );

        let ServerMsg::FocusCreated {
            meta: hidden_run, ..
        } = redact_for_network(
            ServerMsg::FocusCreated {
                meta: meta("huey-run", "claude"),
                host: None,
            },
            &tags,
        )
        else {
            panic!("expected FocusCreated");
        };
        assert!(!hidden_run.tag.contains("huey"), "{}", hidden_run.tag);
    }

    #[test]
    fn h6_11_session_and_focus_lists_for_a_network_peer_drop_or_mask_huey() {
        use crate::ipc::protocol::SessionInfo;
        use crate::ipc::stream_json::SessionState;
        let info = |tag: &str, agent: &str| SessionInfo {
            tag: tag.into(),
            agent_name: agent.into(),
            view_name: "v".into(),
            session_id: None,
            alive: true,
            remote_control: false,
            state: SessionState::Idle,
            stop_reason: None,
            mcp_bridge_connected: None,
            agent_turns: None,
            agent_messages: None,
            agent_problems: None,
            activity_epoch: None,
            last_problem: None,
        };
        let tags = SensitiveTags::in_memory();
        let ServerMsg::SessionListResp { sessions, .. } = redact_for_network(
            ServerMsg::SessionListResp {
                sessions: vec![
                    info("huey", "huey"),
                    info("huey-run", "claude"),
                    info("cody-ok", "cody"),
                ],
                host: None,
            },
            &tags,
        ) else {
            panic!("expected SessionListResp");
        };
        let kept: Vec<&str> = sessions.iter().map(|s| s.tag.as_str()).collect();
        assert_eq!(kept, vec!["cody-ok"]);

        let ServerMsg::FocusListResp { focuses, .. } = redact_for_network(
            ServerMsg::FocusListResp {
                focuses: vec![meta("huey", "huey"), meta("cody-ok", "cody")],
                host: None,
            },
            &tags,
        ) else {
            panic!("expected FocusListResp");
        };
        assert!(
            focuses.iter().all(|f| f.tag != "huey"),
            "no entry carries the plain huey tag: {focuses:?}"
        );
    }
}

// ── H6-3: a document pane is never sent to a network peer ────────────────────

#[cfg(test)]
mod huey_document_delivery_tests {
    use super::*;
    use crate::ipc::protocol::PaneContentWire;

    fn pane_content(tag: &str, content: PaneContentWire) -> ServerMsg {
        ServerMsg::PaneContent {
            tag: tag.into(),
            pane_id: "report".into(),
            content,
            freshness: None,
            address: None,
            author: None,
        }
    }

    fn document() -> PaneContentWire {
        PaneContentWire::Document {
            title: "Huey, Mon Oct 26, 2026".into(),
            banner: None,
            blocks: vec![],
            actions: vec![],
        }
    }

    #[test]
    fn h6_3_a_document_pane_is_local_only_whatever_the_tag() {
        for tag in ["cody-1", "huey", "perri", "scratch"] {
            let msg = pane_content(tag, document());
            assert!(
                matches!(classify_server_msg(&msg), ServerClass::LocalOnly),
                "{tag}"
            );
        }
    }

    #[test]
    fn h6_3_a_document_under_an_ordinary_tag_reaches_local_peers_and_not_a_network_peer() {
        let tags = SensitiveTags::in_memory();
        assert!(!tags.tag_is_sensitive("cody-1"), "control: an ordinary tag");
        let msg = pane_content("cody-1", document());

        assert!(!may_receive(PeerTrust::Tcp, &msg, &tags));
        assert!(outbound(PeerTrust::Tcp, msg.clone(), &tags).is_none());
        for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
            assert!(may_receive(trust, &msg, &tags), "{trust:?}");
            assert!(outbound(trust, msg.clone(), &tags).is_some(), "{trust:?}");
        }
    }

    #[test]
    fn h6_3_a_text_pane_under_the_same_tag_still_goes_to_a_network_peer() {
        let tags = SensitiveTags::in_memory();
        let msg = pane_content("cody-1", PaneContentWire::Text { text: "hi".into() });
        assert!(may_receive(PeerTrust::Tcp, &msg, &tags));
        assert!(outbound(PeerTrust::Tcp, msg, &tags).is_some());
    }
}

#[cfg(test)]
mod authored_prs_policy_tests {
    //! Who may send and who may receive the author's PR list.

    use super::*;
    use crate::data::authored_prs::snapshot::*;

    fn snapshot_frame() -> ServerMsg {
        let counts = UsageCounts::default();
        ServerMsg::AuthoredPrs {
            snapshot: AuthoredPrsSnapshot {
                generated_at: chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
                token: TokenState::Connected,
                relay: RelayInfo {
                    state: RelayState::Live,
                    since: None,
                    org: "Carefeed".into(),
                },
                poll: PollInfo {
                    state: PollState::Ok,
                    checked_at: None,
                    interval_secs: 60,
                    resumes_at: None,
                    retry_at: None,
                },
                refresh_blocked: None,
                hidden_orgs: vec![],
                total_open: 0,
                shown: 0,
                prs: vec![],
                usage: UsageView {
                    window_secs: 3600,
                    window: counts,
                    since_start: counts,
                },
            },
        }
    }

    #[test]
    fn the_authored_pr_frame_is_for_local_peers_only() {
        assert!(
            matches!(
                classify_server_msg(&snapshot_frame()),
                ServerClass::LocalOnly
            ),
            "repos, titles, check names and who owns each PR are not for the network"
        );
    }

    #[test]
    fn the_demand_and_refresh_verbs_are_refused_to_a_network_peer() {
        for msg in [
            ClientMsg::AuthoredPrsDemand {
                level: "visible".into(),
            },
            ClientMsg::AuthoredPrsDemand {
                level: "idle".into(),
            },
            ClientMsg::AuthoredPrsRefresh {},
        ] {
            assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
            assert!(refused_for_network(&msg), "{msg:?}");
            assert!(
                refuse_for_network(&msg, &SensitiveTags::in_memory()),
                "{msg:?}"
            );
        }
    }

    #[test]
    fn the_verbs_name_no_session_so_they_are_never_about_a_sensitive_one() {
        let tags = SensitiveTags::in_memory();
        assert!(!targets_sensitive_session(
            &ClientMsg::AuthoredPrsDemand {
                level: "visible".into()
            },
            &tags
        ));
        assert!(!targets_sensitive_session(
            &ClientMsg::AuthoredPrsRefresh {},
            &tags
        ));
    }
}
