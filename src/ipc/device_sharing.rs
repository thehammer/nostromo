//! Sharing a Mac's sessions with its owner's paired devices.
//!
//! Everything here is free of locks and of the registry, so the rule can be
//! table-tested: [`device_access`] decides, per tag, whether a paired device
//! may see a session on this Mac and, if not, why. The registry
//! (`peer::SensitiveTags`) owns the state and calls it; the uplink asks the
//! registry. Nothing in this module stores or sends text from a transcript or
//! terminal: reasons are closed codes with a time (and, for a remote shell, the
//! target environment's name from this Mac's own targets config).
//!
//! See `docs/device-sharing.md` for the rule in prose.

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Reasons kept per tag (the first and the latest of each code survive).
pub const MAX_REASONS_PER_TAG: usize = 16;
/// A code already recorded is re-recorded (and the registry re-written) only
/// when its latest entry is older than this.
pub const REASON_REFRESH_SECS: i64 = 60;

// ── marks ────────────────────────────────────────────────────────────────────

/// Why a tag was marked sensitive. Persisted and on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkCode {
    /// M1–M4: remote-shell output, staging or a selection reached the session.
    RemoteShell,
    /// M5: text from another sensitive session.
    Propagated,
    /// M6: a work item was sent.
    WorkItem,
    /// M7: seeded or created by a sensitive session.
    Seeded,
    /// M8: the picks session.
    Restricted,
    /// M9: Fred, Teri or Huey.
    BuiltInAgent,
    /// M10: resumed from a sensitive conversation.
    ResumedSensitive,
    /// M11: resumed while the registry had lost history.
    RecordRecovery,
    /// Back-fill only: marked before reasons were recorded, no audit evidence.
    NoReasonRecorded,
    /// A code written by a newer daemon. Counts as remote-shell class.
    #[serde(other)]
    Unknown,
}

impl MarkCode {
    /// Does this code record no evidence of what the session holds? Back-filled
    /// marks, and marks recreated after the registry lost its history. Both
    /// are absence of evidence, so both hold.
    pub fn is_evidence_free(self) -> bool {
        matches!(self, MarkCode::NoReasonRecorded | MarkCode::RecordRecovery)
    }
}

/// One recorded reason. A closed fact: a code, a time, and facts about the
/// remote-shell target. Never any text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkReason {
    pub code: MarkCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default)]
    pub from_remote_shell: bool,
    pub at: DateTime<Utc>,
}

impl MarkReason {
    pub fn new(code: MarkCode, at: DateTime<Utc>) -> Self {
        Self {
            code,
            env: None,
            from_remote_shell: false,
            at,
        }
    }

    pub fn remote_shell(env: Option<String>, at: DateTime<Utc>) -> Self {
        Self {
            env,
            ..Self::new(MarkCode::RemoteShell, at)
        }
    }

    pub fn with_from_remote_shell(mut self, from_remote_shell: bool) -> Self {
        self.from_remote_shell = from_remote_shell;
        self
    }

    /// Does this reason mean remote-shell text may be in the session? An
    /// unknown code does too: it fails closed.
    pub fn is_remote_shell_class(&self) -> bool {
        match self.code {
            MarkCode::RemoteShell | MarkCode::Unknown => true,
            MarkCode::Propagated | MarkCode::ResumedSensitive => self.from_remote_shell,
            _ => false,
        }
    }

    pub(crate) fn never_shared(&self) -> bool {
        matches!(self.code, MarkCode::Restricted | MarkCode::BuiltInAgent)
    }
}

/// Record `reason` in `reasons`. Returns whether anything changed that must be
/// persisted: a new code, or the same code more than [`REASON_REFRESH_SECS`]
/// after its latest entry. Capped at [`MAX_REASONS_PER_TAG`], keeping the
/// first and the latest of each code.
pub fn record_reason(reasons: &mut Vec<MarkReason>, reason: MarkReason) -> bool {
    let latest = reasons.iter().rev().find(|r| r.code == reason.code);
    if let Some(latest) = latest {
        let age = reason.at.signed_duration_since(latest.at).num_seconds();
        if age <= REASON_REFRESH_SECS {
            // A later fact about the same code that tightens it still counts:
            // a `from_remote_shell` the stored entry lacks must be kept.
            let tightens = reason.from_remote_shell && !latest.from_remote_shell
                || (reason.env.is_some() && latest.env.is_none());
            if !tightens {
                return false;
            }
        }
    }
    reasons.push(reason);
    while reasons.len() > MAX_REASONS_PER_TAG {
        let mut seen: BTreeSet<MarkCode> = BTreeSet::new();
        let victim = (0..reasons.len()).find(|&i| {
            let code = reasons[i].code;
            let first = seen.insert(code);
            let latest = !reasons[i + 1..].iter().any(|r| r.code == code);
            !first && !latest
        });
        reasons.remove(victim.unwrap_or(1));
    }
    true
}

// ── setting and choices ──────────────────────────────────────────────────────

/// `[device_sharing]` in `config.toml`, and what the app switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SharingSetting {
    /// "Share sessions with my devices".
    #[serde(default)]
    pub share_sessions_with_devices: bool,
    /// "Also share sessions that have shown remote-shell output".
    #[serde(default)]
    pub also_share_remote_shell_sessions: bool,
    /// Back-filled marks with no evidence (config only).
    #[serde(default)]
    pub also_share_unreasoned_marks: bool,
}

/// What the back-fill did, kept so it runs once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillRecord {
    pub done_at: DateTime<Utc>,
    pub remote_shell: usize,
    pub no_reason: usize,
    /// A terminal-audit file could not be read in full: no evidence was
    /// applied and every old mark was left `no_reason_recorded`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

/// `~/.nostromo/session-sharing.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharingChoices {
    pub version: u32,
    /// Tags the operator shared (override), with when.
    #[serde(default)]
    pub shared: BTreeMap<String, DateTime<Utc>>,
    /// Tags the operator keeps on this Mac, with when.
    #[serde(default)]
    pub kept: BTreeMap<String, DateTime<Utc>>,
    /// The setting as last applied, to audit a change made through the file.
    #[serde(default)]
    pub last_setting: Option<SharingSetting>,
    #[serde(default)]
    pub backfill: Option<BackfillRecord>,
}

impl Default for SharingChoices {
    fn default() -> Self {
        Self {
            version: 1,
            shared: BTreeMap::new(),
            kept: BTreeMap::new(),
            last_setting: None,
            backfill: None,
        }
    }
}

/// Read the choices file. `Ok(None)` when it does not exist.
pub fn load_choices(path: &Path) -> Result<Option<SharingChoices>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<SharingChoices>(&bytes)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Write `bytes` to `path` atomically with mode 0600.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

// ── the decision ─────────────────────────────────────────────────────────────

/// A closed reason a session is withheld from devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerCode {
    RemoteShell,
    RemoteShellFollowing,
    Propagated,
    WorkItem,
    Seeded,
    ResumedSensitive,
    RecordRecovery,
    NoReasonRecorded,
    KeptByYou,
    ProtectedRepo,
    HostNotSharing,
    WorkEgress,
    SensitiveListUnreadable,
    SharingChoicesUnreadable,
    /// Never sent: built-ins are not listed.
    #[serde(skip)]
    BuiltIn,
}

impl BlockerCode {
    /// May the operator override this one with Share?
    pub fn shareable(self) -> bool {
        matches!(
            self,
            BlockerCode::RemoteShell
                | BlockerCode::RemoteShellFollowing
                | BlockerCode::Propagated
                | BlockerCode::WorkItem
                | BlockerCode::Seeded
                | BlockerCode::ResumedSensitive
                | BlockerCode::RecordRecovery
                | BlockerCode::NoReasonRecorded
                | BlockerCode::KeptByYou
        )
    }
}

/// A blocker as shown to the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub code: BlockerCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_remote_shell: Option<bool>,
}

impl Blocker {
    pub fn bare(code: BlockerCode) -> Self {
        Self {
            code,
            at: None,
            env: None,
            repo: None,
            from_remote_shell: None,
        }
    }

    pub fn protected_repo(repo: String) -> Self {
        Self {
            repo: Some(repo),
            ..Self::bare(BlockerCode::ProtectedRepo)
        }
    }

    fn from_reason(r: &MarkReason) -> Self {
        let code = match r.code {
            MarkCode::RemoteShell | MarkCode::Unknown => BlockerCode::RemoteShell,
            MarkCode::Propagated => BlockerCode::Propagated,
            MarkCode::WorkItem => BlockerCode::WorkItem,
            MarkCode::Seeded => BlockerCode::Seeded,
            MarkCode::ResumedSensitive => BlockerCode::ResumedSensitive,
            MarkCode::RecordRecovery => BlockerCode::RecordRecovery,
            MarkCode::NoReasonRecorded => BlockerCode::NoReasonRecorded,
            MarkCode::Restricted | MarkCode::BuiltInAgent => BlockerCode::BuiltIn,
        };
        let carries = matches!(r.code, MarkCode::Propagated | MarkCode::ResumedSensitive);
        Self {
            code,
            at: Some(r.at),
            env: r.env.clone(),
            repo: None,
            from_remote_shell: carries.then_some(r.from_remote_shell),
        }
    }

    pub fn shareable(&self) -> bool {
        self.code.shareable()
    }
}

/// Who opened a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharedKind {
    #[default]
    None,
    ByDefault,
    ByYou,
}

/// Per-tag facts [`device_access`] decides on.
#[derive(Debug, Clone, Copy)]
pub struct AccessInput<'a> {
    pub registry_unreadable: bool,
    pub choices_unreadable: bool,
    pub builtin: bool,
    pub kept: Option<DateTime<Utc>>,
    pub shared: Option<DateTime<Utc>>,
    /// Registered, held, or sensitive by name.
    pub raw_sensitive: bool,
    /// A remote shell is being followed right now.
    pub held: bool,
    pub reasons: &'a [MarkReason],
    pub setting: &'a SharingSetting,
}

/// The decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAccess {
    pub withheld: bool,
    pub shared: SharedKind,
    pub blockers: Vec<Blocker>,
}

impl DeviceAccess {
    fn open(shared: SharedKind) -> Self {
        Self {
            withheld: false,
            shared,
            blockers: Vec::new(),
        }
    }

    fn withheld(blockers: Vec<Blocker>) -> Self {
        Self {
            withheld: true,
            shared: SharedKind::None,
            blockers,
        }
    }

    /// Withheld and every blocker may be overridden with Share.
    pub fn shareable(&self) -> bool {
        self.withheld && !self.blockers.is_empty() && self.blockers.iter().all(Blocker::shareable)
    }

    /// The refusal reason to tell a device: the first non-shareable blocker,
    /// else the first shareable one. `None` for a built-in (not published).
    pub fn kept_wire(&self) -> Option<KeptWire> {
        let blockers: Vec<&Blocker> = self
            .blockers
            .iter()
            .filter(|b| !matches!(b.code, BlockerCode::BuiltIn | BlockerCode::ProtectedRepo))
            .collect();
        if blockers.len() != self.blockers.len() {
            return None;
        }
        let pick = blockers
            .iter()
            .find(|b| !b.shareable())
            .or_else(|| blockers.first())?;
        Some(KeptWire {
            reason: kept_reason(pick).to_string(),
            shareable: pick.shareable(),
        })
    }
}

fn kept_reason(b: &Blocker) -> &'static str {
    match b.code {
        BlockerCode::RemoteShell | BlockerCode::RemoteShellFollowing => "remote_shell",
        BlockerCode::Propagated if b.from_remote_shell == Some(true) => "remote_shell",
        BlockerCode::ResumedSensitive if b.from_remote_shell == Some(true) => "remote_shell",
        BlockerCode::Propagated => "propagated",
        BlockerCode::WorkItem => "work_item",
        BlockerCode::Seeded => "seeded",
        BlockerCode::ResumedSensitive => "resumed_sensitive",
        BlockerCode::RecordRecovery => "record_recovery",
        BlockerCode::NoReasonRecorded => "no_reason_recorded",
        BlockerCode::KeptByYou => "kept_by_you",
        BlockerCode::HostNotSharing | BlockerCode::WorkEgress => "host_not_sharing",
        BlockerCode::SensitiveListUnreadable => "sensitive_list_unreadable",
        BlockerCode::SharingChoicesUnreadable => "sharing_choices_unreadable",
        BlockerCode::ProtectedRepo | BlockerCode::BuiltIn => "stays_on_host",
    }
}

/// Why a routed attach was refused, when a device may be told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptWire {
    pub reason: String,
    pub shareable: bool,
}

/// May a paired device see this session on this Mac? The eleven steps in
/// `docs/device-sharing.md`, in order. Protected repos, `share_transcripts`
/// and `egress` are applied outside this function.
pub fn device_access(i: &AccessInput<'_>) -> DeviceAccess {
    use BlockerCode as B;
    // 1, 2
    if i.registry_unreadable {
        return DeviceAccess::withheld(vec![Blocker::bare(B::SensitiveListUnreadable)]);
    }
    if i.choices_unreadable {
        return DeviceAccess::withheld(vec![Blocker::bare(B::SharingChoicesUnreadable)]);
    }
    // 3
    if i.builtin || i.reasons.iter().any(MarkReason::never_shared) {
        return DeviceAccess::withheld(vec![Blocker::bare(B::BuiltIn)]);
    }
    let blockers = reason_blockers(i);
    // 4
    if let Some(at) = i.kept {
        let mut all = vec![Blocker {
            at: Some(at),
            ..Blocker::bare(B::KeptByYou)
        }];
        if i.raw_sensitive {
            all.extend(blockers.unwrap_or_default());
        }
        return DeviceAccess::withheld(all);
    }
    // 5
    if !i.raw_sensitive {
        return DeviceAccess::open(SharedKind::None);
    }
    let s = i.setting;
    // 6
    if i.held && !s.also_share_remote_shell_sessions {
        return DeviceAccess::withheld(vec![Blocker::bare(B::RemoteShellFollowing)]);
    }
    // 7
    if i.shared.is_some() {
        return DeviceAccess::open(SharedKind::ByYou);
    }
    // 8..10 (`reason_blockers` is `None` when nothing withholds)
    match blockers {
        Some(b) => DeviceAccess::withheld(b),
        None => DeviceAccess::open(SharedKind::ByDefault),
    }
}

/// Steps 8–11 for a sensitive, unshared, unkept tag: the blockers, or `None`
/// when the tag is open.
fn reason_blockers(i: &AccessInput<'_>) -> Option<Vec<Blocker>> {
    let s = i.setting;
    let latest: Vec<&MarkReason> = {
        let mut codes = Vec::new();
        for r in i.reasons {
            if !codes.contains(&r.code) {
                codes.push(r.code);
            }
        }
        codes
            .into_iter()
            .filter_map(|c| i.reasons.iter().rev().find(|r| r.code == c))
            .collect()
    };
    let all = || -> Vec<Blocker> {
        if latest.is_empty() {
            vec![Blocker::bare(BlockerCode::NoReasonRecorded)]
        } else {
            latest.iter().map(|r| Blocker::from_reason(r)).collect()
        }
    };
    // 8
    if !s.share_sessions_with_devices {
        return Some(all());
    }
    // 9 An unknown future code is never opened by the remote-shell
    // sub-option: only a code this daemon understands can be waved through.
    let unknown = i.reasons.iter().any(|r| r.code == MarkCode::Unknown);
    let remote: Vec<Blocker> = i
        .reasons
        .iter()
        .filter(|r| r.is_remote_shell_class())
        .map(Blocker::from_reason)
        .fold(Vec::new(), |mut acc, b| {
            if let Some(slot) = acc.iter_mut().find(|a: &&mut Blocker| a.code == b.code) {
                *slot = b;
            } else {
                acc.push(b);
            }
            acc
        });
    if !remote.is_empty() && (!s.also_share_remote_shell_sessions || unknown) {
        return Some(remote);
    }
    // 10 Absence of evidence never opens a session: ANY reason that records
    // no evidence (back-filled, or lost with the registry's history) holds the
    // tag, however many openable marks sit beside it.
    // A tag that is only held (a remote shell followed, nothing marked yet)
    // has no unexplained mark: with the sub-option on it is open.
    let held_only = i.held && i.reasons.is_empty();
    if !s.also_share_unreasoned_marks && !held_only {
        let unreasoned: Vec<Blocker> = latest
            .iter()
            .filter(|r| r.code.is_evidence_free())
            .map(|r| Blocker::from_reason(r))
            .collect();
        if i.reasons.is_empty() {
            return Some(vec![Blocker::bare(BlockerCode::NoReasonRecorded)]);
        }
        if !unreasoned.is_empty() {
            return Some(unreasoned);
        }
    }
    // 11
    None
}

// ── wire ─────────────────────────────────────────────────────────────────────

/// How a click or key press confirmed a loosening. The app checks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharingGesture {
    Click,
    Key,
    Voiceover,
}

/// What `session_sharing_set` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharingAction {
    Share,
    Keep,
}

/// The codes of `device_sharing_result`.
pub const RESULT_CODES: [&str; 8] = [
    "not_operator_app",
    "gesture_required",
    "not_overridable",
    "unknown_focus",
    "not_saved",
    "sharing_unavailable",
    "work_egress",
    "no_uplink",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvailableWire {
    Yes,
    WorkEgress,
    NoUplink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthWire {
    Ok,
    SensitiveListUnreadable,
    SharingChoicesUnreadable,
    NotSaved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessWire {
    MacOnly,
    Read,
    Send,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionWire {
    Share,
    Keep,
    None,
}

/// One reason on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkWire {
    pub code: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_remote_shell: Option<bool>,
}

impl MarkWire {
    pub fn from_reason(r: &MarkReason) -> Self {
        let code = match r.code {
            MarkCode::RemoteShell => "remote_shell",
            MarkCode::Propagated => "propagated",
            MarkCode::WorkItem => "work_item",
            MarkCode::Seeded => "seeded",
            MarkCode::Restricted => "restricted",
            MarkCode::BuiltInAgent => "built_in_agent",
            MarkCode::ResumedSensitive => "resumed_sensitive",
            MarkCode::RecordRecovery => "record_recovery",
            MarkCode::NoReasonRecorded => "no_reason_recorded",
            // Shown as the class it is treated as.
            MarkCode::Unknown => "remote_shell",
        };
        let carries = matches!(r.code, MarkCode::Propagated | MarkCode::ResumedSensitive);
        Self {
            code: code.to_string(),
            at: r.at,
            env: r.env.clone(),
            from_remote_shell: carries.then_some(r.from_remote_shell),
        }
    }
}

/// One session's sharing state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSharingWire {
    pub tag: String,
    pub access: AccessWire,
    pub shared: SharedKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_at: Option<DateTime<Utc>>,
    pub action: ActionWire,
    pub blockers: Vec<Blocker>,
    pub marks: Vec<MarkWire>,
    pub send_blockers: Vec<String>,
}

/// `device_sharing_state`'s payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSharingStateWire {
    pub setting: SharingSetting,
    pub available: AvailableWire,
    pub health: HealthWire,
    pub uplink_connected: bool,
    pub sessions: Vec<SessionSharingWire>,
}

// ── the audit ────────────────────────────────────────────────────────────────

/// `~/.nostromo/audit/sharing.jsonl`. Closed fields only: no text, label or title.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SharingAuditEvent {
    SettingChanged {
        share_sessions_with_devices: bool,
        also_share_remote_shell_sessions: bool,
        also_share_unreasoned_marks: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        gesture: Option<SharingGesture>,
        via: &'static str,
    },
    /// `[device_sharing]` keys were set on a host whose egress is `work`: they
    /// are ignored there.
    SettingIgnored {
        reason: &'static str,
    },
    SessionShared {
        tag: String,
        overridden: Vec<BlockerCode>,
        #[serde(skip_serializing_if = "Option::is_none")]
        gesture: Option<SharingGesture>,
    },
    SessionKept {
        tag: String,
    },
    AutoRekept {
        tag: String,
        new: Vec<String>,
    },
    ShareRefused {
        #[serde(skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        code: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        gesture: Option<SharingGesture>,
    },
    ReasonsBackfilled {
        remote_shell: usize,
        no_reason: usize,
        /// Lines of the terminal audit that could not be parsed (counted, not read).
        skipped_lines: usize,
        /// A file could not be read in full: every old mark stays `no_reason_recorded`.
        incomplete: bool,
    },
    SharingChoicesUnreadable {},
}

// ── back-fill ────────────────────────────────────────────────────────────────

/// Remote-shell evidence found in the terminal audit, per tag.
pub type Evidence = BTreeMap<String, (Option<String>, DateTime<Utc>)>;

/// Reads terminal-audit files (rotated ones first, the live one last) and
/// remembers which terminals are remote and who read them. Positive evidence
/// only: the audit cannot prove a negative.
#[derive(Default)]
pub struct EvidenceScanner {
    remote: BTreeSet<String>,
    env: BTreeMap<String, String>,
    // Evidence seen before its terminal's `opened`/`connected` line is rare;
    // collect every candidate and resolve once every file has been read.
    candidates: Vec<(String, String, DateTime<Utc>)>,
    /// Lines that could not be parsed. Counted, never silently dropped.
    pub skipped_lines: usize,
}

impl EvidenceScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read every line of `audit`. A line that is not valid UTF-8 is read
    /// lossily (the bad bytes cannot change a JSON key we look for); one that
    /// still does not parse is counted and skipped, and reading goes on. An I/O
    /// error ends this file: the caller must treat the scan as incomplete.
    pub fn feed<R: BufRead>(&mut self, mut audit: R) -> std::io::Result<()> {
        #[derive(Deserialize)]
        struct Target {
            environment: Option<String>,
        }
        #[derive(Deserialize)]
        struct Line {
            ts: Option<DateTime<Utc>>,
            event: Option<String>,
            terminal_id: Option<String>,
            kind: Option<String>,
            target: Option<Target>,
            follower: Option<String>,
            focus: Option<String>,
        }
        let mut buf = Vec::new();
        loop {
            buf.clear();
            if audit.read_until(b'\n', &mut buf)? == 0 {
                return Ok(());
            }
            let line = String::from_utf8_lossy(&buf);
            if line.trim().is_empty() {
                continue;
            }
            let Ok(l) = serde_json::from_str::<Line>(&line) else {
                self.skipped_lines += 1;
                continue;
            };
            let (Some(event), Some(terminal_id), Some(ts)) = (l.event, l.terminal_id, l.ts) else {
                continue;
            };
            match event.as_str() {
                "opened" if l.kind.as_deref() == Some("ecs") => {
                    self.remote.insert(terminal_id);
                }
                "connected" => {
                    if let Some(e) = l.target.and_then(|t| t.environment) {
                        self.env.insert(terminal_id, e);
                    }
                }
                "delivery" => {
                    if let Some(f) = l.follower {
                        self.candidates.push((terminal_id, f, ts));
                    }
                }
                "screen_read" => {
                    if let Some(f) = l.focus {
                        self.candidates.push((terminal_id, f, ts));
                    }
                }
                _ => {}
            }
        }
    }

    /// The earliest evidence time per tag, `to_tag` mapping an audit id (an
    /// opaque id or a real tag) to a registered tag.
    pub fn finish(self, to_tag: impl Fn(&str) -> Option<String>) -> Evidence {
        let mut out = Evidence::new();
        for (terminal_id, id, ts) in self.candidates {
            if !self.remote.contains(&terminal_id) {
                continue;
            }
            let Some(tag) = to_tag(&id) else { continue };
            let e = self.env.get(&terminal_id).cloned();
            out.entry(tag)
                .and_modify(|(env, at)| {
                    if ts < *at {
                        *at = ts;
                        *env = e.clone();
                    }
                })
                .or_insert((e, ts));
        }
        out
    }
}

/// Scan one terminal audit for remote-shell output. A remote terminal is one
/// with an `opened` event of kind `ecs`; its environment comes from its
/// `connected` event. A `delivery` (`follower`) or `screen_read` (`focus`) on a
/// remote terminal is evidence for whichever tag `to_tag` maps the id to.
pub fn scan_audit_evidence<R: BufRead>(
    audit: R,
    to_tag: impl Fn(&str) -> Option<String>,
) -> Evidence {
    let mut scanner = EvidenceScanner::new();
    let _ = scanner.feed(audit);
    scanner.finish(to_tag)
}

#[cfg(test)]
#[path = "device_sharing_tests.rs"]
mod tests;
