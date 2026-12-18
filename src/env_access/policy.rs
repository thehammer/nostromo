//! The environment policy: a root-owned TOML file that fixes, per tunnel, its
//! class, AWS identity, target, TTL and database user, and which launcher
//! scripts may ask for it.
//!
//! The file is trusted only when nobody but root (and, for a test or QA
//! daemon, the expected uid) could have written it: opened without following
//! a symlink, a regular file owned by the expected uid, not group- or
//! other-writable, at most [`MAX_POLICY_BYTES`], in a directory chain that is
//! owned by root (or the expected uid) and not writable by others (a
//! root-owned sticky directory such as `/tmp` excepted). Anything else is
//! [`PolicyState::Rejected`], and then no tunnel of any class can open.
//!
//! The location and expected uid can be overridden only in a test build, and
//! there only by an isolated QA instance (see [`InstanceFacts`]); anywhere else
//! the overrides are refused loudly.

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use super::{Access, EnvClass, TunnelId};

/// Where the policy lives on macOS.
pub const MACOS_POLICY_PATH: &str = "/Library/Application Support/Nostromo/environments.toml";
/// Where the policy lives on Linux.
pub const LINUX_POLICY_PATH: &str = "/etc/nostromo/environments.toml";
/// QA only: another policy path. Refused (with a warning) unless
/// [`PolicyLocation::from_env_values`] allows it.
pub const POLICY_PATH_ENV: &str = "NOSTROMO_ENV_POLICY_PATH";
/// QA only: the uid the policy file and its directories must be owned by,
/// instead of root. Refused (with a warning) unless
/// [`PolicyLocation::from_env_values`] allows it.
pub const POLICY_UID_ENV: &str = "NOSTROMO_ENV_POLICY_UID";
/// The env switch that marks a QA daemon.
pub const QA_DAEMON_ENV: &str = "NOSTROMO_QA_DAEMON";
/// The largest policy file read.
pub const MAX_POLICY_BYTES: u64 = 64 * 1024;
/// A role no tunnel may use, whatever the policy's own list says.
pub const ALWAYS_FORBIDDEN_ROLES: [&str; 1] = ["production-admin"];

/// The longest TTL a staging tunnel may have, and its default.
pub const STAGING_MAX_TTL_SECS: u64 = 4 * 3600;
pub const STAGING_DEFAULT_TTL_SECS: u64 = 3600;
/// The longest TTL a production tunnel may have, and its default.
pub const PRODUCTION_MAX_TTL_SECS: u64 = 3600;
pub const PRODUCTION_DEFAULT_TTL_SECS: u64 = 900;
/// The most local ports the policy's range may hold.
pub const MAX_PORTS: u32 = 200;
/// The longest `host_class` label.
pub const MAX_HOST_CLASS_CHARS: usize = 40;

/// Why a policy file was not loaded. A closed set: these codes are all that
/// reaches logs, audit and the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RejectReason {
    /// The file could not be opened for a reason other than its absence (a
    /// path component that is not a directory, a permission error).
    NotFound,
    NotRegularFile,
    Symlink,
    OwnerNotRoot,
    WritableByOthers,
    ParentInsecure,
    TooLarge,
    ParseError,
    SchemaError,
    ForbiddenRole,
    ProductionWrite,
}

impl RejectReason {
    pub const ALL: [RejectReason; 11] = [
        Self::NotFound,
        Self::NotRegularFile,
        Self::Symlink,
        Self::OwnerNotRoot,
        Self::WritableByOthers,
        Self::ParentInsecure,
        Self::TooLarge,
        Self::ParseError,
        Self::SchemaError,
        Self::ForbiddenRole,
        Self::ProductionWrite,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotRegularFile => "not_regular_file",
            Self::Symlink => "symlink",
            Self::OwnerNotRoot => "owner_not_root",
            Self::WritableByOthers => "writable_by_others",
            Self::ParentInsecure => "parent_insecure",
            Self::TooLarge => "too_large",
            Self::ParseError => "parse_error",
            Self::SchemaError => "schema_error",
            Self::ForbiddenRole => "forbidden_role",
            Self::ProductionWrite => "production_write",
        }
    }
}

/// What the daemon knows about the policy.
#[derive(Debug, Clone, PartialEq)]
pub enum PolicyState {
    Loaded(Arc<Policy>),
    /// No file at the location: nothing is conditional, every tunnel refused.
    Absent,
    /// A file that failed a check: every tunnel refused.
    Rejected(RejectReason),
}

impl PolicyState {
    /// `loaded`, `absent` or `rejected`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Loaded(_) => "loaded",
            Self::Absent => "absent",
            Self::Rejected(_) => "rejected",
        }
    }

    /// The rejection reason's code, when rejected.
    pub fn reason_code(&self) -> Option<&'static str> {
        match self {
            Self::Rejected(r) => Some(r.code()),
            _ => None,
        }
    }

    pub fn policy(&self) -> Option<&Arc<Policy>> {
        match self {
            Self::Loaded(p) => Some(p),
            _ => None,
        }
    }
}

/// Where the policy is read from, and who must own it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyLocation {
    pub path: PathBuf,
    /// The uid the file and its directories must be owned by (root, `0`,
    /// except for a QA daemon or a test). Root-owned directories are always
    /// accepted too.
    pub expected_uid: u32,
}

impl PolicyLocation {
    /// The platform's fixed path, owned by root.
    pub fn platform_default() -> Self {
        let path = if std::env::consts::OS == "macos" {
            MACOS_POLICY_PATH
        } else {
            LINUX_POLICY_PATH
        };
        Self {
            path: PathBuf::from(path),
            expected_uid: 0,
        }
    }

    /// The location from the given environment values: the platform default,
    /// with `path_override` and `uid_override` honoured only when this build
    /// carries the overrides at all ([`OVERRIDES_COMPILED`]) **and** the
    /// daemon is an isolated QA instance ([`InstanceFacts::is_qa_instance`]).
    /// Anywhere else a set override is refused with a warning and the
    /// root-owned platform file is used. A `uid_override` of `"self"` means
    /// the daemon's own uid.
    pub fn from_env_values(
        instance: &InstanceFacts,
        path_override: Option<&str>,
        uid_override: Option<&str>,
    ) -> Self {
        let mut loc = Self::platform_default();
        let path_override = path_override.filter(|p| !p.is_empty());
        let uid_override = uid_override.filter(|u| !u.is_empty());
        if path_override.is_none() && uid_override.is_none() {
            return loc;
        }
        if let Some(why) = override_refusal(instance) {
            for (set, name) in [
                (path_override.is_some(), POLICY_PATH_ENV),
                (uid_override.is_some(), POLICY_UID_ENV),
            ] {
                if set {
                    warn!("{name} refused: {why}; the root-owned policy file is used");
                }
            }
            return loc;
        }
        if let Some(p) = path_override {
            if Path::new(p).is_absolute() {
                loc.path = PathBuf::from(p);
            } else {
                warn!("{POLICY_PATH_ENV} ignored: not an absolute path");
            }
        }
        if let Some(u) = uid_override {
            match u.trim() {
                // SAFETY: getuid(2) has no preconditions and cannot fail.
                "self" => loc.expected_uid = unsafe { libc::getuid() },
                other => match other.parse::<u32>() {
                    Ok(uid) => loc.expected_uid = uid,
                    Err(_) => warn!("{POLICY_UID_ENV} ignored: not a uid"),
                },
            }
        }
        loc
    }

    /// [`Self::from_env_values`] from the process environment.
    pub fn from_env() -> Self {
        Self::from_env_values(
            &InstanceFacts::from_process(),
            std::env::var(POLICY_PATH_ENV).ok().as_deref(),
            std::env::var(POLICY_UID_ENV).ok().as_deref(),
        )
    }
}

/// Whether this build carries the policy location overrides at all. Only test
/// builds do (`cfg(test)`, or the `test-support` feature the crate's own tests
/// enable): `make daemon` and the QA harness build without it, so a release
/// daemon refuses the overrides whatever its environment says.
pub const OVERRIDES_COMPILED: bool = cfg!(any(test, feature = "test-support"));

/// Why the overrides are refused for `instance` (a closed phrase), or `None`
/// when they may be honoured.
fn override_refusal(instance: &InstanceFacts) -> Option<&'static str> {
    if !OVERRIDES_COMPILED {
        Some("not compiled into this build")
    } else if !instance.qa_flag {
        Some("honoured only when NOSTROMO_QA_DAEMON=1")
    } else if !instance.is_qa_instance() {
        Some("this daemon runs on the default HOME or socket, not as an isolated QA instance")
    } else {
        None
    }
}

/// The facts that decide whether this daemon is an isolated QA instance, the
/// only kind that may move the policy or its expected owner.
///
/// `NOSTROMO_QA_DAEMON=1` alone proves nothing: it comes from the daemon's
/// environment, and the user's launchd plist is user-writable. A QA instance
/// (`scripts/qa/lib/qa_instance.py`) also runs with its own `HOME` and its own
/// socket. So the overrides need the flag **and** a `HOME` that is not the
/// account's home directory (read from the user database, which a same-user
/// process cannot change) **and** a socket that is not the account's default
/// one. A daemon that the operator's app can reach (default socket, default
/// `HOME`) never qualifies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceFacts {
    /// `NOSTROMO_QA_DAEMON=1` is set.
    pub qa_flag: bool,
    /// `$HOME` as the daemon sees it.
    pub home: Option<PathBuf>,
    /// The daemon's IPC socket (`NOSTROMD_SOCKET`, else under `$HOME`).
    pub socket: PathBuf,
    /// The account's home directory from the user database (`getpwuid`).
    pub account_home: Option<PathBuf>,
}

impl InstanceFacts {
    /// The facts for this process.
    pub fn from_process() -> Self {
        Self {
            qa_flag: std::env::var(QA_DAEMON_ENV).is_ok_and(|v| v == "1"),
            home: std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
            socket: crate::ipc::protocol::default_socket_path(),
            account_home: account_home(),
        }
    }

    /// True when the QA flag is set and neither `HOME` nor the socket is the
    /// account's default. Unknown facts (no `HOME`, no user-database entry)
    /// count against it.
    pub fn is_qa_instance(&self) -> bool {
        let (Some(home), Some(account_home)) = (&self.home, &self.account_home) else {
            return false;
        };
        let default_socket = account_home.join(".nostromo").join("nostromd.sock");
        self.qa_flag
            && !same_place(home, account_home)
            && !same_place(&self.socket, &default_socket)
    }
}

/// The account's home directory from the user database, or `None`.
fn account_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; 4096];
    // SAFETY: an all-zero `passwd` is a valid out-parameter for getpwuid_r.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call; `buf` outlives `pwd`'s
    // borrowed strings, which are copied out before it is dropped.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so `pw_dir` is a NUL-terminated string in `buf`.
    let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
    let dir = std::ffi::OsStr::from_bytes(dir.to_bytes());
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

/// Whether `a` and `b` name the same place: both resolved through symlinks
/// as far as they exist (the leaf need not), compared component by component.
fn same_place(a: &Path, b: &Path) -> bool {
    resolved(a) == resolved(b)
}

fn resolved(p: &Path) -> PathBuf {
    if let Ok(full) = p.canonicalize() {
        return full;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => resolved(parent).join(name),
        _ => p.components().collect(),
    }
}

// ── the schema ───────────────────────────────────────────────────────────────

/// `watcher`: what G2w's process watcher does with an unsanctioned tunnel.
/// Absent from a valid policy: `enforce`. With no valid policy at all the
/// watcher only observes (see [`crate::env_access::watcher::effective_mode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatcherMode {
    /// Report what it would kill, never kill.
    Observe,
    /// Kill what an agent session started (and report it).
    #[default]
    Enforce,
    /// Do nothing: no process table is read. Spelled `"none"`.
    #[serde(rename = "none")]
    Off,
}

impl WatcherMode {
    /// The closed word: `observe`, `enforce` or `none`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Enforce => "enforce",
            Self::Off => "none",
        }
    }
}

/// One tunnel the daemon may open.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelEntry {
    pub id: TunnelId,
    pub class: EnvClass,
    pub access: Access,
    /// The label prompts and audit show (`portal database`).
    pub host_class: String,
    /// The operator attests the launcher's database user can only SELECT.
    #[serde(default)]
    pub read_only_db_user: bool,
    pub sso_start_url: String,
    pub sso_region: String,
    pub sso_session: String,
    pub account_id: String,
    pub role_name: String,
    pub region: String,
    /// The bastion instance id.
    pub target: String,
    pub remote_host: String,
    pub remote_port: u16,
    /// Absent: [`STAGING_DEFAULT_TTL_SECS`] / [`PRODUCTION_DEFAULT_TTL_SECS`].
    #[serde(default)]
    ttl_secs: Option<u64>,
}

impl TunnelEntry {
    /// The tunnel's TTL in seconds (the class default when the entry has none).
    pub fn ttl_secs(&self) -> u64 {
        self.ttl_secs.unwrap_or(match self.class {
            EnvClass::Staging => STAGING_DEFAULT_TTL_SECS,
            EnvClass::Production => PRODUCTION_DEFAULT_TTL_SECS,
        })
    }

    /// Does opening this tunnel need a person's click? Production always;
    /// staging unless it reads through a read-only database user.
    pub fn needs_prompt(&self) -> bool {
        match self.class {
            EnvClass::Production => true,
            EnvClass::Staging => !(self.access == Access::Read && self.read_only_db_user),
        }
    }
}

/// A launcher script that may ask for tunnels.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LauncherEntry {
    /// Shown in prompts and audit.
    pub name: String,
    /// The script's absolute path.
    pub path: PathBuf,
    /// The SHA-256 of the script, lowercase hex.
    pub sha256: String,
    /// The tunnel ids it may ask for.
    pub tunnels: Vec<String>,
}

/// The local ports tunnels listen on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortRange {
    pub first: u16,
    pub last: u16,
}

/// A validated policy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u32,
    #[serde(default)]
    pub forbidden_roles: Vec<String>,
    #[serde(default)]
    pub watcher: WatcherMode,
    #[serde(default, rename = "tunnel")]
    pub tunnels: Vec<TunnelEntry>,
    #[serde(default, rename = "launcher")]
    pub launchers: Vec<LauncherEntry>,
    pub ports: PortRange,
}

impl Policy {
    /// The tunnel entry `id`.
    pub fn tunnel(&self, id: &str) -> Option<&TunnelEntry> {
        self.tunnels.iter().find(|t| t.id.as_str() == id)
    }

    /// The launcher entry named `name`.
    pub fn launcher(&self, name: &str) -> Option<&LauncherEntry> {
        self.launchers.iter().find(|l| l.name == name)
    }
}

// ── what a reload changes ────────────────────────────────────────────────────

/// How one entry of a candidate policy compares with the loaded one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryChange {
    Added,
    Removed,
    Changed,
    Unchanged,
}

/// Which part of a tunnel entry changed. Closed words only: `Target` says
/// that where the tunnel connects changed, never what it connects to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelAspect {
    Class,
    Access,
    ReadOnlyDbUser,
    /// The AWS identity (SSO start URL, region and session, account, role,
    /// region), the bastion, the database host or its port.
    Target,
    /// The effective TTL (an explicit value equal to the class default is no
    /// change).
    Ttl,
    /// Which launchers may ask for it.
    LauncherSet,
    /// `host_class`.
    Label,
}

/// Which part of a launcher entry changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LauncherAspect {
    /// Its path or its pinned SHA-256.
    Script,
    /// The set of tunnels it may ask for (order ignored).
    Tunnels,
}

/// A policy-wide setting that changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicySetting {
    Watcher,
    /// Compared as a case-insensitive set.
    ForbiddenRoles,
    Ports,
}

/// One candidate tunnel against the loaded policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelDiff {
    pub id: String,
    /// `Added`, `Changed` or `Unchanged`.
    pub change: EntryChange,
    /// Sorted, no repeats; empty unless `Changed`.
    pub aspects: Vec<TunnelAspect>,
}

/// One candidate launcher against the loaded policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherDiff {
    pub name: String,
    /// `Added`, `Changed` or `Unchanged`.
    pub change: EntryChange,
    /// Sorted, no repeats; empty unless `Changed`.
    pub aspects: Vec<LauncherAspect>,
}

/// What loading a candidate policy over the loaded one changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PolicyDiff {
    /// One per candidate tunnel, in the candidate's order.
    pub tunnels: Vec<TunnelDiff>,
    /// Loaded tunnel ids the candidate does not have, in the loaded order.
    pub removed_tunnels: Vec<String>,
    /// One per candidate launcher, in the candidate's order.
    pub launchers: Vec<LauncherDiff>,
    /// Loaded launcher names the candidate does not have.
    pub removed_launchers: Vec<String>,
    /// Sorted; empty unless both sides are policies.
    pub settings: Vec<PolicySetting>,
}

/// What loading `candidate` over `current` changes. No current policy: every
/// candidate entry is `Added`. No candidate (the file is absent or rejected):
/// every current entry is removed. Entries are matched by tunnel id and
/// launcher name, so reordering, whitespace and comments change nothing.
pub fn diff(current: Option<&Policy>, candidate: Option<&Policy>) -> PolicyDiff {
    let mut out = PolicyDiff::default();
    if let Some(new) = candidate {
        for t in &new.tunnels {
            let (change, aspects) = match current.and_then(|c| c.tunnel(t.id.as_str())) {
                None => (EntryChange::Added, Vec::new()),
                Some(old) => {
                    let mut aspects = tunnel_aspects(old, t);
                    if launchers_of(current, t.id.as_str())
                        != launchers_of(candidate, t.id.as_str())
                    {
                        aspects.insert(TunnelAspect::LauncherSet);
                    }
                    changed_or_not(aspects)
                }
            };
            out.tunnels.push(TunnelDiff {
                id: t.id.to_string(),
                change,
                aspects,
            });
        }
        for l in &new.launchers {
            let (change, aspects) = match current.and_then(|c| c.launcher(&l.name)) {
                None => (EntryChange::Added, Vec::new()),
                Some(old) => {
                    let mut aspects = BTreeSet::new();
                    if old.path != l.path || old.sha256 != l.sha256 {
                        aspects.insert(LauncherAspect::Script);
                    }
                    let set =
                        |e: &LauncherEntry| e.tunnels.iter().cloned().collect::<BTreeSet<_>>();
                    if set(old) != set(l) {
                        aspects.insert(LauncherAspect::Tunnels);
                    }
                    changed_or_not(aspects)
                }
            };
            out.launchers.push(LauncherDiff {
                name: l.name.clone(),
                change,
                aspects,
            });
        }
    }
    if let Some(old) = current {
        out.removed_tunnels = old
            .tunnels
            .iter()
            .filter(|t| candidate.and_then(|c| c.tunnel(t.id.as_str())).is_none())
            .map(|t| t.id.to_string())
            .collect();
        out.removed_launchers = old
            .launchers
            .iter()
            .filter(|l| candidate.and_then(|c| c.launcher(&l.name)).is_none())
            .map(|l| l.name.clone())
            .collect();
    }
    if let (Some(old), Some(new)) = (current, candidate) {
        let roles = |p: &Policy| {
            p.forbidden_roles
                .iter()
                .map(|r| r.to_ascii_lowercase())
                .collect::<BTreeSet<_>>()
        };
        if old.watcher != new.watcher {
            out.settings.push(PolicySetting::Watcher);
        }
        if roles(old) != roles(new) {
            out.settings.push(PolicySetting::ForbiddenRoles);
        }
        if old.ports != new.ports {
            out.settings.push(PolicySetting::Ports);
        }
    }
    out
}

fn changed_or_not<A>(aspects: BTreeSet<A>) -> (EntryChange, Vec<A>) {
    if aspects.is_empty() {
        (EntryChange::Unchanged, Vec::new())
    } else {
        (EntryChange::Changed, aspects.into_iter().collect())
    }
}

/// The names of the launchers in `policy` that may ask for tunnel `id`.
fn launchers_of<'a>(policy: Option<&'a Policy>, id: &str) -> BTreeSet<&'a str> {
    policy
        .map(|p| {
            p.launchers
                .iter()
                .filter(|l| l.tunnels.iter().any(|t| t == id))
                .map(|l| l.name.as_str())
                .collect()
        })
        .unwrap_or_default()
}

/// Every field of a tunnel entry belongs to exactly one aspect. The entry is
/// destructured in full, so a new field does not compile until it is given one.
fn tunnel_aspects(old: &TunnelEntry, new: &TunnelEntry) -> BTreeSet<TunnelAspect> {
    let TunnelEntry {
        id: _,
        class,
        access,
        host_class,
        read_only_db_user,
        sso_start_url,
        sso_region,
        sso_session,
        account_id,
        role_name,
        region,
        target,
        remote_host,
        remote_port,
        ttl_secs: _,
    } = old;
    let mut aspects = BTreeSet::new();
    if *class != new.class {
        aspects.insert(TunnelAspect::Class);
    }
    if *access != new.access {
        aspects.insert(TunnelAspect::Access);
    }
    if *read_only_db_user != new.read_only_db_user {
        aspects.insert(TunnelAspect::ReadOnlyDbUser);
    }
    let where_it_connects = (
        sso_start_url,
        sso_region,
        sso_session,
        account_id,
        role_name,
        region,
        target,
        remote_host,
        remote_port,
    ) != (
        &new.sso_start_url,
        &new.sso_region,
        &new.sso_session,
        &new.account_id,
        &new.role_name,
        &new.region,
        &new.target,
        &new.remote_host,
        &new.remote_port,
    );
    if where_it_connects {
        aspects.insert(TunnelAspect::Target);
    }
    if old.ttl_secs() != new.ttl_secs() {
        aspects.insert(TunnelAspect::Ttl);
    }
    if *host_class != new.host_class {
        aspects.insert(TunnelAspect::Label);
    }
    aspects
}

/// Parse and validate policy text (no file checks).
pub fn parse(text: &str) -> Result<Policy, RejectReason> {
    // A TOML syntax error is a parse error; a well-formed file with the wrong
    // shape (unknown key, wrong type, bad enum, missing field) a schema error.
    let table: toml::Table = text.parse().map_err(|_| RejectReason::ParseError)?;
    let policy: Policy = toml::Value::Table(table)
        .try_into()
        .map_err(|_| RejectReason::SchemaError)?;
    validate(&policy)?;
    Ok(policy)
}

fn validate(p: &Policy) -> Result<(), RejectReason> {
    use RejectReason::{ForbiddenRole, ProductionWrite, SchemaError};
    if p.version != 1 {
        return Err(SchemaError);
    }
    let first = u32::from(p.ports.first);
    let last = u32::from(p.ports.last);
    if first < 1024 || last < first || last - first + 1 > MAX_PORTS {
        return Err(SchemaError);
    }
    if !p.forbidden_roles.iter().all(|r| is_role_name(r)) {
        return Err(SchemaError);
    }
    let forbidden: HashSet<String> = p
        .forbidden_roles
        .iter()
        .map(String::as_str)
        .chain(ALWAYS_FORBIDDEN_ROLES)
        .map(str::to_ascii_lowercase)
        .collect();
    let mut ids = HashSet::new();
    for t in &p.tunnels {
        if !ids.insert(t.id.as_str()) {
            return Err(SchemaError);
        }
        let fields_ok = is_host_class(&t.host_class)
            && t.sso_start_url.starts_with("https://")
            && is_plain(&t.sso_start_url, |c| {
                c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c)
            })
            && is_region(&t.sso_region)
            && is_plain(&t.sso_session, |c| {
                c.is_ascii_alphanumeric() || "-_".contains(c)
            })
            && t.account_id.len() == 12
            && t.account_id.bytes().all(|b| b.is_ascii_digit())
            && is_role_name(&t.role_name)
            && is_region(&t.region)
            && is_instance_id(&t.target)
            && is_hostname(&t.remote_host)
            && t.remote_port > 0;
        if !fields_ok {
            return Err(SchemaError);
        }
        let max_ttl = match t.class {
            EnvClass::Staging => STAGING_MAX_TTL_SECS,
            EnvClass::Production => PRODUCTION_MAX_TTL_SECS,
        };
        if t.ttl_secs.is_some_and(|ttl| ttl == 0 || ttl > max_ttl) {
            return Err(SchemaError);
        }
        if forbidden.contains(&t.role_name.to_ascii_lowercase()) {
            return Err(ForbiddenRole);
        }
        if t.class == EnvClass::Production && (t.access != Access::Read || !t.read_only_db_user) {
            return Err(ProductionWrite);
        }
    }
    let mut names = HashSet::new();
    for l in &p.launchers {
        let name_ok = is_plain(&l.name, |c| c.is_ascii_alphanumeric() || "-_".contains(c))
            && l.name.len() <= 40;
        let sha_ok = l.sha256.len() == 64
            && l.sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let path_ok = l.path.is_absolute() && !l.path.to_string_lossy().contains('\n');
        let tunnels_ok =
            !l.tunnels.is_empty() && l.tunnels.iter().all(|t| ids.contains(t.as_str()));
        if !(name_ok && sha_ok && path_ok && tunnels_ok && names.insert(l.name.as_str())) {
            return Err(SchemaError);
        }
    }
    Ok(())
}

/// Non-empty, at most 255 chars, every char allowed by `ok`.
fn is_plain(s: &str, ok: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && s.len() <= 255 && s.chars().all(ok)
}

fn is_host_class(s: &str) -> bool {
    !s.trim().is_empty()
        && s.chars().count() <= MAX_HOST_CLASS_CHARS
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-')
}

fn is_region(s: &str) -> bool {
    s.len() <= 32
        && is_plain(s, |c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
        })
}

fn is_role_name(s: &str) -> bool {
    s.len() <= 64 && is_plain(s, |c| c.is_ascii_alphanumeric() || "+=,.@_-".contains(c))
}

fn is_instance_id(s: &str) -> bool {
    let hex = s.strip_prefix("i-").or_else(|| s.strip_prefix("mi-"));
    hex.is_some_and(|h| {
        (8..=17).contains(&h.len())
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn is_hostname(s: &str) -> bool {
    s.len() <= 253
        && is_plain(s, |c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && !s.starts_with(['-', '.'])
}

// ── the loader ───────────────────────────────────────────────────────────────

/// A loaded (or refused) policy file, and the SHA-256 of the bytes it was
/// judged on (`None` when it could not be read).
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub state: PolicyState,
    pub digest: Option<[u8; 32]>,
}

/// Read and judge the policy at `loc`.
pub fn load(loc: &PolicyLocation) -> PolicyState {
    load_with_digest(loc).state
}

/// [`load`], with the digest of what was read (so a reload can tell whether
/// the file changed between its preview and its confirm).
pub fn load_with_digest(loc: &PolicyLocation) -> Loaded {
    match read_checked(loc) {
        Ok(bytes) => {
            let digest: [u8; 32] = Sha256::digest(&bytes).into();
            let state = match std::str::from_utf8(&bytes) {
                Err(_) => PolicyState::Rejected(RejectReason::ParseError),
                Ok(text) => match parse(text) {
                    Ok(p) => PolicyState::Loaded(Arc::new(p)),
                    Err(r) => PolicyState::Rejected(r),
                },
            };
            Loaded {
                state,
                digest: Some(digest),
            }
        }
        Err(state) => Loaded {
            state,
            digest: None,
        },
    }
}

/// The file's bytes after every ownership and mode check, or the state that
/// refuses it.
fn read_checked(loc: &PolicyLocation) -> Result<Vec<u8>, PolicyState> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&loc.path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A dangling symlink is still a symlink.
            return Err(match std::fs::symlink_metadata(&loc.path) {
                Ok(m) if m.file_type().is_symlink() => PolicyState::Rejected(RejectReason::Symlink),
                _ => PolicyState::Absent,
            });
        }
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(PolicyState::Rejected(RejectReason::Symlink))
        }
        Err(_) => return Err(PolicyState::Rejected(RejectReason::NotFound)),
    };
    let reject = |r| Err(PolicyState::Rejected(r));
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(_) => return reject(RejectReason::NotFound),
    };
    if !meta.file_type().is_file() {
        return reject(RejectReason::NotRegularFile);
    }
    if meta.uid() != loc.expected_uid {
        return reject(RejectReason::OwnerNotRoot);
    }
    if meta.mode() & 0o022 != 0 {
        return reject(RejectReason::WritableByOthers);
    }
    if meta.len() > MAX_POLICY_BYTES {
        return reject(RejectReason::TooLarge);
    }
    if !parents_secure(&loc.path, loc.expected_uid) {
        return reject(RejectReason::ParentInsecure);
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_POLICY_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return reject(RejectReason::NotFound);
    }
    if bytes.len() as u64 > MAX_POLICY_BYTES {
        return reject(RejectReason::TooLarge);
    }
    Ok(bytes)
}

/// Every directory from the file's (resolved) parent up to `/` is owned by
/// root or `expected_uid` and writable by no one else (a root-owned sticky
/// directory excepted: only an entry's owner can replace it there).
fn parents_secure(path: &Path, expected_uid: u32) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(real) = std::fs::canonicalize(parent) else {
        return false;
    };
    real.ancestors().all(|dir| match std::fs::metadata(dir) {
        Ok(m) => {
            let owner_ok = m.uid() == 0 || m.uid() == expected_uid;
            let sticky_root = m.mode() & 0o1000 != 0 && m.uid() == 0;
            m.is_dir() && owner_ok && (m.mode() & 0o022 == 0 || sticky_root)
        }
        Err(_) => false,
    })
}

/// The SHA-256 of the file at `path`, lowercase hex.
/// Opened non-blocking and refused unless it is a regular file, so a FIFO
/// planted at a launcher path cannot stall the caller.
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hex_lower(&hasher.finalize()))
}

/// Lowercase hex of `bytes`.
pub fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory owned by neither root nor the expected uid is insecure,
    /// however tight its mode.
    #[test]
    fn a_parent_owned_by_someone_else_is_insecure() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("environments.toml");
        // SAFETY: getuid(2) has no preconditions and cannot fail.
        let me = unsafe { libc::getuid() };
        assert!(parents_secure(&file, me));
        // Owned by `me`: only secure for another expected uid when `me` is root.
        assert_eq!(parents_secure(&file, me.wrapping_add(1)), me == 0);
    }

    #[test]
    fn a_fifo_is_not_hashed() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("launcher.sh");
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(file_sha256(&fifo).is_err());
    }
}
