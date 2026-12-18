//! Every open focus keeps a session (`docs/session-autostart.md`): the
//! daemon's persisted copy of the operator's focus list (the *book*), the
//! policy that says whether one start may happen now, and the record of what
//! happened. Pure: the only I/O is the book's load and save.
//!
//! The book is written only from the verified app's schema-2 registry push,
//! and every entry is validated on the way in and on load. A hand-edited file
//! gets no further than the same checks.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::memory_pressure::MemorySignal;
use super::peer::is_builtin_focus;
use super::protocol::{
    AutostartEntryState, AutostartHold, AutostartOutcome, AutostartTrigger, FocusMeta,
};
use crate::mother::origin::is_tag_like;

/// The book's file name, next to the session id store.
pub const BOOK_FILE: &str = "session-autostart.json";
/// A larger book is refused.
pub const MAX_BOOK_BYTES: u64 = 256 * 1024;
/// More entries than this are not kept.
pub const MAX_ENTRIES: usize = 200;
/// Consecutive failures that hold a focus as a crash loop.
pub const CRASH_HOLD_AFTER: u32 = 3;
/// A session that lives this long after an auto-start did not fail.
pub const SETTLE_SECS: i64 = 60;
const FLOOR_BASE_MINS: i64 = 5;
const FLOOR_MAX_MINS: i64 = 60;

/// How much the daemon starts on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutostartConfig {
    /// The most auto-started sessions alive at once.
    pub max: u32,
    /// Seconds between two starts.
    pub stagger_secs: u32,
}

impl Default for AutostartConfig {
    fn default() -> Self {
        Self {
            max: 30,
            stagger_secs: 3,
        }
    }
}

impl AutostartConfig {
    /// Clamp what was configured into range. The second value says whether
    /// anything had to change.
    pub fn clamped(max: Option<i64>, stagger_secs: Option<i64>) -> (Self, bool) {
        let d = Self::default();
        let m = max.map_or(i64::from(d.max), |v| v.clamp(1, 100));
        let s = stagger_secs.map_or(i64::from(d.stagger_secs), |v| v.clamp(1, 30));
        let changed = max.is_some_and(|v| v != m) || stagger_secs.is_some_and(|v| v != s);
        (
            Self {
                max: m as u32,
                stagger_secs: s as u32,
            },
            changed,
        )
    }
}

/// One focus the daemon keeps a session for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookEntry {
    pub tag: String,
    pub agent_name: String,
    pub view_name: String,
    pub cwd: String,
    #[serde(default)]
    pub no_codebase: bool,
    #[serde(default = "yes")]
    pub keep_running: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn yes() -> bool {
    true
}

/// What the daemon remembers of its attempts for one focus.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_trigger: Option<AutostartTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<AutostartOutcome>,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<AutostartHold>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The daemon's persisted copy of the operator's focus list, and the facts
/// about its attempts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    pub version: u32,
    #[serde(default)]
    pub registry: Vec<BookEntry>,
    #[serde(default)]
    pub state: BTreeMap<String, TagState>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Book {
    fn default() -> Self {
        Self {
            version: 1,
            registry: Vec::new(),
            state: BTreeMap::new(),
            extra: Map::new(),
        }
    }
}

/// Why an entry was not kept. A closed set: it is what the log says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    BadTag,
    BuiltIn,
    UnknownAgent,
    BadView,
    BadCwd,
    TooMany,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadTag => "bad_tag",
            Self::BuiltIn => "built_in",
            Self::UnknownAgent => "unknown_agent",
            Self::BadView => "bad_view",
            Self::BadCwd => "bad_cwd",
            Self::TooMany => "too_many",
        }
    }
}

fn note_skipped(reason: SkipReason) {
    tracing::warn!(
        target: "session_autostart",
        reason = reason.as_str(),
        "autostart entry skipped"
    );
}

/// What an entry is checked against.
#[derive(Clone)]
pub struct Validator {
    /// Does the agent exist on this machine? (Called with the name as pushed.)
    pub agent_exists: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl Validator {
    /// The daemon's: a plain-word agent definition under `~/.claude/agents`
    /// (the bare name, after a plugin's `:`). Only the bare name is checked: the
    /// full name is used only to spawn, which fails for an unknown plugin (a
    /// counted failure); no path or command is built from the prefix.
    pub fn system() -> Self {
        Self {
            agent_exists: Arc::new(|name| {
                let bare = name.rsplit(':').next().unwrap_or("");
                crate::conversations::outside::agent_exists(bare)
            }),
        }
    }

    /// Whether `e` may be kept; the reason when not.
    pub fn check(&self, e: &BookEntry) -> Result<(), SkipReason> {
        if !is_tag_like(&e.tag) {
            return Err(SkipReason::BadTag);
        }
        if is_builtin_focus(&e.tag, &e.agent_name) {
            return Err(SkipReason::BuiltIn);
        }
        if e.view_name.len() > 256 || e.view_name.chars().any(char::is_control) {
            return Err(SkipReason::BadView);
        }
        if !(self.agent_exists)(&e.agent_name) {
            return Err(SkipReason::UnknownAgent);
        }
        if !cwd_ok(&e.cwd) {
            return Err(SkipReason::BadCwd);
        }
        Ok(())
    }
}

/// Absolute, normalised (no `.` or `..`), and an existing directory.
fn cwd_ok(cwd: &str) -> bool {
    if cwd.is_empty() || cwd.contains('\0') {
        return false;
    }
    let p = Path::new(cwd);
    p.is_absolute()
        && p.components()
            .all(|c| !matches!(c, Component::CurDir | Component::ParentDir))
        && p.is_dir()
}

/// A book entry from a pushed focus: `None` when it carries no folder (an
/// older app, or a focus the app could not place) or is a built-in.
pub fn entry_from_meta(m: &FocusMeta) -> Option<BookEntry> {
    let cwd = m.cwd.clone()?;
    Some(BookEntry {
        tag: m.tag.clone(),
        agent_name: m.agent_name.clone(),
        view_name: m.display_name.clone(),
        cwd,
        no_codebase: m.no_codebase == Some(true),
        keep_running: m.keep_running != Some(false),
        extra: Map::new(),
    })
}

impl Book {
    /// Read the book at `path`. A missing file is an empty book; an oversize
    /// or unparsable one is renamed `.bad` and is an empty book. Invalid
    /// entries are skipped.
    pub fn load(path: &Path, v: &Validator) -> Self {
        let mut book = match Self::read(path) {
            Some(b) => b,
            None => return Self::default(),
        };
        let mut seen = HashSet::new();
        let mut kept = Vec::new();
        for e in std::mem::take(&mut book.registry) {
            if kept.len() >= MAX_ENTRIES {
                note_skipped(SkipReason::TooMany);
                continue;
            }
            if !seen.insert(e.tag.clone()) {
                continue;
            }
            match v.check(&e) {
                Ok(()) => kept.push(e),
                Err(r) => note_skipped(r),
            }
        }
        book.state
            .retain(|tag, _| kept.iter().any(|e| e.tag == *tag));
        book.registry = kept;
        book
    }

    fn read(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.len() > MAX_BOOK_BYTES {
            tracing::warn!(target: "session_autostart", reason = "too_large", "autostart book refused");
            set_aside(path);
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(b) => Some(b),
            Err(_) => {
                tracing::warn!(target: "session_autostart", reason = "unparsable", "autostart book refused");
                set_aside(path);
                None
            }
        }
    }

    /// Write the book atomically (a unique temp file in the same folder,
    /// `fsync`, rename), readable by this user only.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write as _;
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = dir.join(format!(".{BOOK_FILE}.{}.{nanos}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let result = (|| {
            let mut f = opts.open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// The entry for `tag`.
    pub fn entry(&self, tag: &str) -> Option<&BookEntry> {
        self.registry.iter().find(|e| e.tag == tag)
    }

    /// The entries that keep a session, in book order.
    pub fn eligible(&self) -> impl Iterator<Item = &BookEntry> {
        self.registry.iter().filter(|e| e.keep_running)
    }

    /// Keep what a verified schema-2 push carries: new entries are added and
    /// known ones updated. Invalid entries are skipped, never stored. Returns
    /// the tags that are newly eligible: not in the book before, or opted back in.
    pub fn upsert(&mut self, pushed: &[FocusMeta], v: &Validator) -> Vec<String> {
        let mut added = Vec::new();
        for m in pushed {
            let Some(entry) = entry_from_meta(m) else {
                continue;
            };
            if let Err(r) = v.check(&entry) {
                if r != SkipReason::BuiltIn {
                    note_skipped(r);
                }
                continue;
            }
            match self.registry.iter_mut().find(|e| e.tag == entry.tag) {
                Some(known) => {
                    // Opting back in is a new want to keep a session.
                    if entry.keep_running && !known.keep_running {
                        added.push(entry.tag.clone());
                    }
                    let extra = std::mem::take(&mut known.extra);
                    *known = BookEntry { extra, ..entry };
                }
                None => {
                    if self.registry.len() >= MAX_ENTRIES {
                        note_skipped(SkipReason::TooMany);
                        continue;
                    }
                    if entry.keep_running {
                        added.push(entry.tag.clone());
                    }
                    self.registry.push(entry);
                }
            }
        }
        added
    }

    /// Forget closed focuses. Whether anything changed.
    pub fn remove(&mut self, tags: &[String]) -> bool {
        let before = self.registry.len() + self.state.len();
        self.registry.retain(|e| !tags.contains(&e.tag));
        self.state.retain(|t, _| !tags.contains(t));
        before != self.registry.len() + self.state.len()
    }

    // ── recording ────────────────────────────────────────────────────────────

    fn state_mut(&mut self, tag: &str) -> &mut TagState {
        self.state.entry(tag.to_owned()).or_default()
    }

    /// An attempt that ended without a start.
    pub fn record_outcome(
        &mut self,
        tag: &str,
        trigger: AutostartTrigger,
        outcome: AutostartOutcome,
        now: DateTime<Utc>,
    ) {
        let s = self.state_mut(tag);
        s.last_attempt_at = Some(now);
        s.last_trigger = Some(trigger);
        s.last_outcome = Some(outcome);
    }

    /// The daemon started the session.
    pub fn record_started(&mut self, tag: &str, trigger: AutostartTrigger, now: DateTime<Utc>) {
        self.record_outcome(tag, trigger, AutostartOutcome::Started, now);
        self.state_mut(tag).last_started_at = Some(now);
    }

    /// A start failed: the spawn errored, the session exited within
    /// [`SETTLE_SECS`] of an auto-start, or the crash guard tripped. Three in
    /// a row hold the focus as a crash loop. Whether it is now held.
    pub fn record_failure(
        &mut self,
        tag: &str,
        trigger: Option<AutostartTrigger>,
        now: DateTime<Utc>,
    ) -> bool {
        let s = self.state_mut(tag);
        if trigger.is_some() {
            s.last_trigger = trigger;
        }
        s.failures = s.failures.saturating_add(1);
        s.consecutive_failures = s.consecutive_failures.saturating_add(1);
        s.last_attempt_at = Some(now);
        if s.consecutive_failures >= CRASH_HOLD_AFTER {
            s.held = Some(AutostartHold::CrashLoop);
            s.last_outcome = Some(AutostartOutcome::CrashLoop);
            true
        } else {
            s.last_outcome = Some(AutostartOutcome::Failed);
            false
        }
    }

    /// The session lived past [`SETTLE_SECS`]: the failure run is over.
    pub fn record_settled(&mut self, tag: &str) {
        if let Some(s) = self.state.get_mut(tag) {
            s.consecutive_failures = 0;
        }
    }

    /// The operator started the session themselves: the hold, the failure
    /// count and the floor are cleared.
    pub fn record_manual_start(&mut self, tag: &str) {
        if let Some(s) = self.state.get_mut(tag) {
            s.held = None;
            s.failures = 0;
            s.consecutive_failures = 0;
            s.last_started_at = None;
        }
    }

    // ── projection ───────────────────────────────────────────────────────────

    /// When `tag`'s floor ends, if one stands (a failed start, not a clean one).
    pub fn floor_ends_at(&self, tag: &str) -> Option<DateTime<Utc>> {
        self.state.get(tag).and_then(floor_ends)
    }

    /// The wire facts for every entry, in book order.
    pub fn entry_states(&self) -> Vec<AutostartEntryState> {
        self.registry
            .iter()
            .map(|e| {
                let s = self.state.get(&e.tag);
                AutostartEntryState {
                    tag: e.tag.clone(),
                    eligible: e.keep_running,
                    last_attempt_at: s.and_then(|s| s.last_attempt_at),
                    last_started_at: s.and_then(|s| s.last_started_at),
                    last_trigger: s.and_then(|s| s.last_trigger),
                    last_outcome: s.and_then(|s| s.last_outcome),
                    held: s.and_then(|s| s.held),
                    failures: s.map_or(0, |s| s.failures),
                    next_attempt_after: s.and_then(floor_ends),
                    waiting: None,
                }
            })
            .collect()
    }
}

fn set_aside(path: &Path) {
    let mut bad: PathBuf = path.to_path_buf().into_os_string().into();
    bad.set_extension("json.bad");
    let _ = std::fs::rename(path, bad);
}

/// The wait after a failed start before the next one, by consecutive
/// failures: 5 min, then doubling (5, 5, 10, 20, 40), 60 at most. It applies
/// only when `consecutive_failures > 0` (see [`floor_ends`]): the floor
/// protects against a crash loop and never delays a restart after a clean start.
pub fn floor_for(consecutive_failures: u32) -> Duration {
    let doublings = consecutive_failures.saturating_sub(1).min(6);
    Duration::minutes((FLOOR_BASE_MINS << doublings).min(FLOOR_MAX_MINS))
}

fn floor_ends(s: &TagState) -> Option<DateTime<Utc>> {
    if s.consecutive_failures == 0 {
        return None;
    }
    s.last_started_at
        .map(|t| t + floor_for(s.consecutive_failures))
}

// ── the policy ───────────────────────────────────────────────────────────────

/// What the policy says about one start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Start,
    NotEligible,
    OptedOut,
    AlreadyRunning,
    CrashLoop,
    StoppedByUser,
    Floor,
    Limit,
    DeferredLowMemory,
}

impl Decision {
    /// How the attempt is recorded and logged.
    pub fn outcome(self) -> AutostartOutcome {
        match self {
            Self::Start => AutostartOutcome::Started,
            Self::NotEligible => AutostartOutcome::NotEligible,
            Self::OptedOut => AutostartOutcome::OptedOut,
            Self::AlreadyRunning => AutostartOutcome::AlreadyRunning,
            Self::CrashLoop => AutostartOutcome::CrashLoop,
            Self::StoppedByUser => AutostartOutcome::StoppedByUser,
            Self::Floor => AutostartOutcome::Floor,
            Self::Limit => AutostartOutcome::Limit,
            Self::DeferredLowMemory => AutostartOutcome::DeferredLowMemory,
        }
    }
}

/// What the policy is told about the world at the moment of one start.
pub struct World {
    pub now: DateTime<Utc>,
    /// Sessions this daemon auto-started that are still alive.
    pub alive_autostarted: u32,
    pub max: u32,
    /// Whether the app has pushed a registry this run.
    pub registry_known: bool,
    /// Whether the tag is in that registry.
    pub in_registry: bool,
    /// Whether the tag has a live session.
    pub live: bool,
    /// Whether the operator stopped the tag this daemon run.
    pub user_stopped: bool,
    pub memory: MemorySignal,
}

/// May `tag` be started now? The first rule that applies wins.
pub fn decide(book: &Book, tag: &str, w: &World) -> Decision {
    let Some(entry) = book.entry(tag) else {
        return Decision::NotEligible;
    };
    if w.registry_known && !w.in_registry {
        return Decision::NotEligible;
    }
    if !entry.keep_running {
        return Decision::OptedOut;
    }
    if w.live {
        return Decision::AlreadyRunning;
    }
    let state = book.state.get(tag);
    if state.is_some_and(|s| s.held == Some(AutostartHold::CrashLoop)) {
        return Decision::CrashLoop;
    }
    if w.user_stopped {
        return Decision::StoppedByUser;
    }
    if state.and_then(floor_ends).is_some_and(|ends| w.now < ends) {
        return Decision::Floor;
    }
    if w.alive_autostarted >= w.max {
        return Decision::Limit;
    }
    if w.memory.is_elevated() {
        return Decision::DeferredLowMemory;
    }
    Decision::Start
}

#[cfg(test)]
#[path = "session_autostart_tests.rs"]
mod tests;
