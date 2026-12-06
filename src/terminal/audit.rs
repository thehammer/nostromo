//! The terminal audit trail: `~/.nostromo/audit/terminal.jsonl`.
//!
//! One JSON object per line, appended only by the daemon. The directory is
//! `0700` and the file `0600`. At [`ROTATE_BYTES`] the file is renamed to
//! `terminal-<UTC yyyymmddThhmmss>.jsonl` and at most [`KEEP_ROTATED`] such
//! files are kept. Separate from the approvals audit store
//! (`src/approvals/audit.rs`): different retention and schema.
//!
//! [`AuditEvent`] is a closed, typed enum: no variant has a field that can
//! carry keystrokes, output, a selection or screen text.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::ipc::protocol::{RunGesture, RunOutcome, RunSource, TerminalKind, TerminalTarget};

/// Rotate the live file once it would grow past this.
pub const ROTATE_BYTES: u64 = 10 * 1024 * 1024;
/// How many rotated files are kept.
pub const KEEP_ROTATED: usize = 12;

const LIVE_STEM: &str = "terminal";
const SUFFIX: &str = ".jsonl";

/// The stem rotated files are named after: the live file's own stem
/// (`terminal` for the terminal audit, `mother` for the Mother audit, which
/// reuses this writer).
fn stem_of(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(LIVE_STEM)
        .to_owned()
}

/// The live file under the user's home: `~/.nostromo/audit/terminal.jsonl`.
pub fn default_path() -> PathBuf {
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".nostromo")
        .join("audit")
        .join(format!("{LIVE_STEM}{SUFFIX}"))
}

/// Which way a refused terminal request came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalChannel {
    Mcp,
    Ipc,
    Tcp,
    AppControl,
}

impl RefusalChannel {
    /// The channel named by a `terminal_refusal_report`, if it is one we know.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mcp" => Some(Self::Mcp),
            "ipc" => Some(Self::Ipc),
            "tcp" => Some(Self::Tcp),
            "app_control" => Some(Self::AppControl),
            _ => None,
        }
    }
}

/// How a run ended, as the audit names it: the wire's [`RunOutcome`], and
/// `daemon_restarted` for a run the daemon lost track of (written by the next
/// daemon's start, for a `run_started` that never got its `run_finished`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunAuditOutcome {
    Exit,
    Stopped,
    TimedOut,
    CouldNotStart,
    DaemonRestarted,
}

impl From<RunOutcome> for RunAuditOutcome {
    fn from(o: RunOutcome) -> Self {
        match o {
            RunOutcome::Exit => Self::Exit,
            RunOutcome::Stopped => Self::Stopped,
            RunOutcome::TimedOut => Self::TimedOut,
            RunOutcome::CouldNotStart => Self::CouldNotStart,
        }
    }
}

/// Who asked for a remote shell: `user` or `focus` (with the focus `tag`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditRequester {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

/// One audited terminal event (the design's §D10).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AuditEvent {
    Opened {
        terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
        /// `user` or `focus`.
        requested_by: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    Closed {
        terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
        /// `exited`, `user_closed`, `focus_removed`, `daemon_stopped`,
        /// `pane_missing`; for a remote shell `remote_exit`, `sso_expired`,
        /// `network`, `unknown`, or the code of a connect that failed after its
        /// pane appeared (`connect_timeout`, `session_manager_plugin_missing`, …).
        /// Always a code, never output.
        reason: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    Ended {
        terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    /// A local terminal's shell ended because the daemon stopped under it
    /// (written when the next daemon settles the records); its pane stays,
    /// `ended`. A remote terminal's pane goes: that is a `closed` line.
    DaemonStopped {
        terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
    },
    Restarted {
        terminal_id: String,
        previous_terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
    },
    Refused {
        channel: RefusalChannel,
        /// The verb: `open`, `attach`, `input`, `resize`, `close`, `restart`, …
        op: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_pid: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_exe: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    /// A remote shell was asked for (by an agent's focus or by the user).
    /// `reason` is the agent's stated reason, cut to 200 characters.
    RemoteRequested {
        tag: String,
        requested_by: AuditRequester,
        target: TerminalTarget,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// How the confirm request ended: `connect`, `cancelled`, `dismissed`,
    /// `timed_out`, `abandoned` (the agent's call ended first) or
    /// `no_operator` (no app could show the sheet).
    ConfirmOutcome {
        tag: String,
        target: TerminalTarget,
        outcome: String,
        /// Only written when the user ticked it (honoured by the follow slice).
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        invite_follow: bool,
    },
    /// The user clicked Connect; the launcher was called. `pin` is what the
    /// request was pinned to: the ECS data as it was when the user was asked.
    ConnectStarted {
        tag: String,
        target: TerminalTarget,
        #[serde(flatten)]
        pin: AuditPin,
    },
    /// The remote shell is open (with the same `pin` as its `connect_started`).
    Connected {
        terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
        target: TerminalTarget,
        #[serde(flatten)]
        pin: AuditPin,
    },
    /// The launcher could not open the shell. No pane exists. Only a reason
    /// *code* is kept: what the AWS CLI printed is never audited.
    ConnectFailed {
        tag: String,
        target: TerminalTarget,
        reason_code: String,
    },
    /// A channel hit the per-window cap on `refused` lines: until the window
    /// ends, its refusals are counted instead of written. A cap on one focus's
    /// read refusals of one code (they have their own budget, apart from the
    /// channel's) names that `code` and `focus`.
    RefusalLimitReached {
        channel: RefusalChannel,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<String>,
    },
    /// How many of a channel's (or, with `code` and `focus`, of one focus's
    /// read refusals of one code) refusals the cap kept out of the log.
    RefusalsSuppressed {
        channel: RefusalChannel,
        count: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<String>,
    },
    /// The user invited a focus to follow the terminal (`via`: `control`,
    /// `sheet` or `request`).
    FollowInvited {
        terminal_id: String,
        tag: String,
        follower: String,
        include_screen: bool,
        via: String,
        /// What the follower receives: `full` or `staging_only`.
        mode: String,
    },
    /// Following ended: `user_stopped`, `moved_to <focus>`, `pane_closed`,
    /// `terminal_restarted`, `session_ended` or `app_closed`.
    FollowStopped {
        terminal_id: String,
        tag: String,
        follower: String,
        reason: String,
    },
    /// Following paused itself: `too_much_output` or `too_many_deliveries`.
    FollowPaused {
        terminal_id: String,
        tag: String,
        follower: String,
        reason: String,
    },
    FollowResumed {
        terminal_id: String,
        tag: String,
        follower: String,
    },
    /// A remote shell had no keystrokes for the warning time; it closes at
    /// `closes_at` unless kept open.
    IdleWarning {
        terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
        closes_at: DateTime<Utc>,
    },
    /// After an idle warning the shell was kept open: `via` is `keystroke`,
    /// `button` or `stage_insert` (a person placed a staged command at the
    /// prompt; an agent's staging never counts).
    IdleKeptOpen {
        terminal_id: String,
        pane_id: String,
        tag: String,
        via: String,
    },
    /// A remote shell was closed for being idle (the `closed` line follows,
    /// reason `idle_timeout`).
    IdleClosed {
        terminal_id: String,
        pane_id: String,
        tag: String,
        kind: TerminalKind,
    },
    /// One delivery into the follower's conversation: counts and sizes only.
    Delivery {
        terminal_id: String,
        tag: String,
        follower: String,
        /// `lines` or `screen`.
        kind: String,
        lines: usize,
        bytes: usize,
        redactions: usize,
        truncated: bool,
    },
    /// The user sent selected text to a focus, once: counts and sizes only.
    SelectionSent {
        terminal_id: String,
        /// The terminal's own focus.
        tag: String,
        /// The focus the selection went to.
        target: String,
        lines: usize,
        bytes: usize,
        redactions: usize,
    },
    /// The agent following a terminal read its screen: counts and sizes only.
    ScreenRead {
        terminal_id: String,
        /// The agent's focus.
        focus: String,
        lines: usize,
        bytes: usize,
    },
    /// A staging list changed. Counts only: never a command or a note.
    StagingChanged {
        terminal_id: String,
        /// The list's owner (the focus that followed the terminal).
        tag: String,
        /// `stage`, `replace`, `remove`, `archive`, `clear` or `freeze`.
        op: String,
        /// `agent`, `user`, `auto`, `follow_moved`, `follow_started`,
        /// `terminal_closed`, `app_closed`, `disabled` or `enabled`.
        by: String,
        /// Entries in the list after the change.
        entries: usize,
        /// Total command bytes in the list after the change.
        bytes: usize,
        /// Entries this change removed that were never inserted (0 for
        /// stage, replace and archive).
        unused: usize,
    },
    /// The app reported inserting a staged entry at the prompt. `entry_number`
    /// is null when the entry was already gone.
    StagingInserted {
        terminal_id: Option<String>,
        entry_number: Option<u8>,
        bytes: usize,
        confirmed: bool,
        /// This entry's first insert.
        first: bool,
    },
    /// Something the user did in the staging UI that is only counted. Counts
    /// only: `event` is from a fixed set, never text.
    StagingUiEvent {
        terminal_id: Option<String>,
        /// The `event` tag names the line, so the field is `ui_event`.
        ui_event: String,
    },
    /// A staging call was refused.
    StagingRefused {
        terminal_id: Option<String>,
        tag: String,
        op: String,
        code: String,
    },
    /// A command was started with no terminal (Run Command). `sha256` is the
    /// lowercase hex digest of the script; `bytes` and `lines` are its size.
    /// Never the script, the directory or any output.
    RunStarted {
        run_id: String,
        tag: String,
        gesture: RunGesture,
        source: RunSource,
        sha256: String,
        bytes: usize,
        lines: usize,
        /// The offer a `source: offer` run started from.
        #[serde(skip_serializing_if = "Option::is_none")]
        offer_id: Option<String>,
        /// The offer an edited (`typed`) run started as, in review.
        #[serde(skip_serializing_if = "Option::is_none")]
        edited_from_offer: Option<String>,
    },
    /// An agent's focus offered a command (`nostromo.offer_command`) that passed
    /// the rules. Ids, counts and the SHA-256 of the command; never the command.
    OfferMade {
        offer_id: String,
        tag: String,
        agent: String,
        sha256: String,
        bytes: usize,
        lines: usize,
        /// The MCP connection that made the call (a counter of this daemon's,
        /// 0 never appears) and its peer's pid when the OS gave one: the only
        /// record of who sent a call that claims a focus it may not be in.
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_conn: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_pid: Option<i32>,
    },
    /// An offer call was refused. `code` is from the tool's fixed set.
    OfferRefused {
        tag: String,
        code: String,
        /// Who made the call, as on `offer_made`.
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_conn: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_pid: Option<i32>,
    },
    /// An offer call and the tool call in its own conversation met: it can run.
    OfferBound {
        offer_id: String,
        tag: String,
        tool_use_id: String,
    },
    /// An offer call was dropped without ever being seen in the conversation of
    /// the focus it claimed (after 30 s, or pushed out by a newer one).
    OfferUnbound {
        tag: String,
        /// Who made the call, as on `offer_made`.
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_conn: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_pid: Option<i32>,
    },
    /// A tool call seen in one focus matches an offer call another focus
    /// claimed: a session claims a tag that is not its own.
    OfferMismatch {
        observed_tag: String,
        claimed_tag: String,
        /// Who made the claim (not who observed the call).
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_conn: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        caller_pid: Option<i32>,
    },
    /// An offer stopped being runnable: `session`, `ttl` or `replaced`.
    OfferExpired { offer_id: String, reason: String },
    /// A run ended. Counts only.
    RunFinished {
        run_id: String,
        tag: String,
        outcome: RunAuditOutcome,
        exit_code: Option<i32>,
        duration_ms: u64,
        output_bytes: u64,
        output_lines: u64,
    },
    /// A run was refused (or the app reported a gesture its person-only gate
    /// refused: `channel: "app_control"`). `code` is from a fixed set.
    RunRefused {
        tag: Option<String>,
        code: String,
        gesture: Option<RunGesture>,
        channel: RefusalChannel,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_pid: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_exe: Option<String>,
    },
}

/// The digests a remote shell's request was pinned to (lowercase hex SHA-256):
/// the exact bytes read of `config.json` and `ecs-local.json` (absent when
/// there was no such file), and of the resolved command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditPin {
    pub config_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_sha256: Option<String>,
    pub argv_sha256: String,
}

#[derive(Serialize)]
struct Line<'a, E: Serialize> {
    ts: String,
    #[serde(flatten)]
    event: &'a E,
}

/// The clock stamped on each line. Injectable for tests.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Appends audit events to one JSONL file (the terminal's [`AuditEvent`]s, or
/// another subsystem's closed event enum: see `crate::mother::audit`). Cheap
/// to clone; clones share the append lock.
#[derive(Clone)]
pub struct AuditLog {
    path: Option<PathBuf>,
    /// The sink was meant to exist but could not be opened: terminals must
    /// not be opened (see [`AuditLog::check`]).
    unavailable: bool,
    clock: Clock,
    rotate_bytes: u64,
    keep: usize,
    lock: Arc<Mutex<()>>,
}

impl std::fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLog")
            .field("path", &self.path)
            .finish()
    }
}

impl AuditLog {
    /// A log appending to `path`, creating its directory with mode `0700`.
    pub fn open(path: &Path) -> io::Result<Self> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("audit path has no directory"))?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let log = Self {
            path: Some(path.to_path_buf()),
            ..Self::disabled()
        };
        log.check()?;
        Ok(log)
    }

    /// The stand-in for a log that could not be opened: it records nothing
    /// and [`AuditLog::check`] always fails, so no terminal is opened.
    pub fn unavailable() -> Self {
        Self {
            unavailable: true,
            ..Self::disabled()
        }
    }

    /// Can an event be appended right now? A terminal is opened only when
    /// this says yes: an action nobody can audit must not happen. A disabled
    /// log (tests, no home) passes; an [`AuditLog::unavailable`] one never does.
    pub fn check(&self) -> io::Result<()> {
        if self.unavailable {
            return Err(io::Error::other("audit log unavailable"));
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        open_live(path).map(drop)
    }

    /// A log that records nothing (tests and daemons without a home).
    pub fn disabled() -> Self {
        Self {
            path: None,
            unavailable: false,
            clock: Arc::new(Utc::now),
            rotate_bytes: ROTATE_BYTES,
            keep: KEEP_ROTATED,
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_rotation(mut self, max_bytes: u64, keep: usize) -> Self {
        self.rotate_bytes = max_bytes;
        self.keep = keep;
        self
    }

    /// The live file, if this log records anything.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The files a restart looks back over, oldest first: the newest rotated
    /// file (a run can start just before a rotation) and the live one. Only
    /// those that exist.
    pub fn recent_files(&self) -> Vec<PathBuf> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let stem = stem_of(path);
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let newest = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                rotated_order(&stem, &name).map(|key| (key, e.path()))
            })
            .max();
        newest
            .map(|(_, p)| p)
            .into_iter()
            .chain(path.exists().then(|| path.clone()))
            .collect()
    }

    /// Append one event as one line, rotating first if the line would push
    /// the live file past the threshold.
    pub fn append<E: Serialize>(&self, event: &E) -> io::Result<()> {
        if self.unavailable {
            return Err(io::Error::other("audit log unavailable"));
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        let now = (self.clock)();
        let mut line = serde_json::to_vec(&Line::<E> {
            ts: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            event,
        })
        .map_err(io::Error::other)?;
        line.push(b'\n');

        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
        if current > 0 && current + line.len() as u64 > self.rotate_bytes {
            self.rotate(path, now)?;
        }
        let mut file = open_live(path)?;
        file.write_all(&line)
    }

    /// Move the live file aside under a timestamped name and drop the oldest
    /// rotated files beyond `keep`.
    fn rotate(&self, path: &Path, now: DateTime<Utc>) -> io::Result<()> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let stem = stem_of(path);
        let stamp = now.format("%Y%m%dT%H%M%S").to_string();
        let mut target = dir.join(format!("{stem}-{stamp}{SUFFIX}"));
        let mut n = 1;
        while target.exists() {
            target = dir.join(format!("{stem}-{stamp}-{n}{SUFFIX}"));
            n += 1;
        }
        fs::rename(path, &target)?;

        let mut rotated: Vec<((String, u32), PathBuf)> = fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                rotated_order(&stem, &name).map(|key| (key, e.path()))
            })
            .collect();
        // Oldest first: by stamp, then by collision suffix.
        rotated.sort();
        let excess = rotated.len().saturating_sub(self.keep);
        for (_, old) in rotated.into_iter().take(excess) {
            let _ = fs::remove_file(old);
        }
        Ok(())
    }
}

/// The live file, opened for appending (created `0600`).
fn open_live(path: &Path) -> io::Result<fs::File> {
    // O_NOFOLLOW: a symlink planted at the live path must not redirect it.
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // The umask can only narrow the mode; this keeps an older file private too.
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Every file of the log whose live file is `live`: the rotated ones oldest
/// first, then the live one. A missing directory has none; an unreadable one
/// is an error (a reader must not mistake it for an empty log).
pub fn all_files(live: &Path) -> io::Result<Vec<PathBuf>> {
    let stem = stem_of(live);
    let dir = live.parent().unwrap_or_else(|| Path::new("."));
    let mut rotated: Vec<((String, u32), PathBuf)> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                rotated_order(&stem, &name).map(|key| (key, e.path()))
            })
            .collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    rotated.sort();
    let mut files: Vec<PathBuf> = rotated.into_iter().map(|(_, p)| p).collect();
    // The live file, even when it is not a readable file: opening it is how a
    // reader finds out.
    if fs::symlink_metadata(live).is_ok() {
        files.push(live.to_path_buf());
    }
    Ok(files)
}

/// `terminal-<stamp>[-N].jsonl` → `(stamp, N)` (0 without a suffix); `None`
/// for any other file.
fn rotated_order(stem: &str, name: &str) -> Option<(String, u32)> {
    let rest = name
        .strip_prefix(stem)?
        .strip_prefix('-')?
        .strip_suffix(SUFFIX)?;
    let (stamp, n) = match rest.split_once('-') {
        Some((stamp, n)) => (stamp, n.parse().ok()?),
        None => (rest, 0),
    };
    Some((stamp.to_string(), n))
}
