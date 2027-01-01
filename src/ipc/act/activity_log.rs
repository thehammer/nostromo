//! A Mac's **Device activity** log: every device action and every refusal,
//! one JSON line each, in `~/.nostromo/device-activity.jsonl` (mode 0600,
//! `NOSTROMO_DEVICE_ACTIVITY_PATH` overrides it).
//!
//! Never message text: who (device id and name), where (host, tag, the
//! focus's redacted label; a Perri line's label is instead built from the
//! repo name and number, or a batch's count and words, and is not passed
//! through the redactor), what (kind, action id) and how it ended (state,
//! reason). A `received` line is fsynced before the session is touched (see
//! `executor`); the others are ordinary appends. Lines older than 35 days are
//! pruned when the log opens and then daily; past 64 MiB whole lines are
//! dropped, the oldest refusal and status lines first and the lines about real
//! actions last (warned once). No flood can wipe the record of what ran:
//! refusals and status reads are written a few per window and counted past
//! that ([`RefusalGate`]), every field is bounded where a line is made, and no
//! line over 4 KiB is written.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::{ActRefusal, ActivityEntry, ActivityKind};

/// Environment variable that overrides the log's path (tests).
pub const ACTIVITY_PATH_ENV: &str = "NOSTROMO_DEVICE_ACTIVITY_PATH";
/// How long lines are kept (at least the 30 days promised, with slack).
pub const RETENTION: Duration = Duration::from_secs(35 * 24 * 3600);
/// The largest the file may grow before its oldest lines are dropped.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// How often an open log prunes itself.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 3600);
/// The longest line the log will write (a real line is under 1 KiB).
pub const MAX_LINE_BYTES: usize = 4 * 1024;

/// Is this line about a real action (kept longest when the cap forces lines
/// out)? A refusal of something that never ran, and a status read, are not;
/// the last word of an action that was received (delivered, taken back,
/// stopped, lost, dropped by a Stop, ended with the session) is.
pub fn is_action_line(e: &ActivityEntry) -> bool {
    match e.kind {
        ActivityKind::Status => false,
        ActivityKind::RefusedAction => e.reason.is_some_and(is_outcome_reason),
        ActivityKind::SentMessage
        | ActivityKind::StoppedTurn
        | ActivityKind::AnsweredQuestion
        | ActivityKind::ApprovedRequest
        | ActivityKind::DeniedRequest
        | ActivityKind::AnsweredDecision
        | ActivityKind::AddedWatch
        | ActivityKind::ChangedReviewQueue
        | ActivityKind::StartedReview
        | ActivityKind::ApprovedPr
        | ActivityKind::RequestedChanges
        | ActivityKind::LeftReview
        | ActivityKind::AutoModeOn
        | ActivityKind::AutoModeReconfirmed
        | ActivityKind::AutoModeOff
        | ActivityKind::AutoModeTripped
        | ActivityKind::AutoModeLapsed
        | ActivityKind::AutoPosted
        | ActivityKind::AutoSkippedOwnPr
        | ActivityKind::StartedSession => true,
    }
}

/// Reasons only the end of an action that was received can carry. A refusal
/// of something that never ran never has one of these.
pub fn is_outcome_reason(reason: ActRefusal) -> bool {
    matches!(
        reason,
        ActRefusal::StoppedOnHost
            | ActRefusal::SessionEnded
            | ActRefusal::MayHaveReached
            // An approve the broker refused after it was recorded as received.
            | ActRefusal::TimedOut
            | ActRefusal::NotPending
            | ActRefusal::RequestChanged
            | ActRefusal::DenyOnly
    )
}

/// What a flood-limited line is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GateClass {
    Refusal,
    Status,
}

/// The window the gate counts in, and what it lets through in one: lines per
/// device and lines across every device, by class.
pub const GATE_WINDOW: Duration = Duration::from_secs(10 * 60);
const GATE_MAX_DEVICES: usize = 256;

impl GateClass {
    fn per_device(self) -> u32 {
        match self {
            GateClass::Refusal => 5,
            GateClass::Status => 1,
        }
    }

    fn overall(self) -> u32 {
        match self {
            GateClass::Refusal => 15,
            GateClass::Status => 3,
        }
    }
}

#[derive(Debug, Default)]
struct Slot {
    start: Option<Instant>,
    logged: u32,
    suppressed: u32,
}

impl Slot {
    /// A new window starts when the last one is `GATE_WINDOW` old (what it
    /// left out is still counted).
    fn roll(&mut self, now: Instant) {
        match self.start {
            Some(s) if now.saturating_duration_since(s) < GATE_WINDOW => {}
            _ => {
                self.start = Some(now);
                self.logged = 0;
            }
        }
    }
}

/// Decides which refusal and status lines get written, so no flood (a copied
/// token, a forged uplink frame) can fill the log: per window, a device gets a
/// few lines and everything else is counted, then reported as one "suppressed
/// K more" line ([`Self::drain_overdue`]). A cap on how many devices are
/// tracked keeps a forged flood of invented device ids from growing it.
#[derive(Debug, Default)]
pub struct RefusalGate {
    devices: std::collections::HashMap<(GateClass, String), Slot>,
    overall: std::collections::HashMap<GateClass, Slot>,
}

impl RefusalGate {
    /// May a line of `class` for `device` be written at `now`? When not, it is
    /// counted against `device`.
    pub fn admit(&mut self, class: GateClass, device: &str, now: Instant) -> bool {
        let key = if self.devices.contains_key(&(class, device.to_string()))
            || self.devices.len() < GATE_MAX_DEVICES
        {
            device.to_string()
        } else {
            "*".to_string()
        };
        let slot = self.devices.entry((class, key)).or_default();
        let all = self.overall.entry(class).or_default();
        slot.roll(now);
        all.roll(now);
        if slot.logged < class.per_device() && all.logged < class.overall() {
            slot.logged += 1;
            all.logged += 1;
            true
        } else {
            slot.suppressed = slot.suppressed.saturating_add(1);
            false
        }
    }

    /// The counts of lines left out in windows that have ended: one
    /// `(class, device, count)` for each, to be written as a line of their
    /// own. Forgets slots with nothing left to say.
    pub fn drain_overdue(&mut self, now: Instant) -> Vec<(GateClass, String, u32)> {
        let mut out = Vec::new();
        self.devices.retain(|(class, device), slot| {
            let over = slot
                .start
                .is_none_or(|s| now.saturating_duration_since(s) >= GATE_WINDOW);
            if !over {
                return true;
            }
            if slot.suppressed > 0 {
                out.push((*class, device.clone(), std::mem::take(&mut slot.suppressed)));
            }
            false
        });
        self.overall.retain(|_, slot| {
            slot.start
                .is_some_and(|s| now.saturating_duration_since(s) < GATE_WINDOW)
        });
        out
    }
}

/// The log's path for a daemon whose uplink tag key is `tag_key_path`:
/// `NOSTROMO_DEVICE_ACTIVITY_PATH`, else beside the tag key (`~/.nostromo` in
/// production, the test's own directory in tests).
pub fn path_beside(tag_key_path: &Path) -> PathBuf {
    if let Some(p) = std::env::var_os(ACTIVITY_PATH_ENV) {
        return PathBuf::from(p);
    }
    tag_key_path
        .parent()
        .map(|d| d.join("device-activity.jsonl"))
        .unwrap_or_else(default_path)
}

/// `~/.nostromo/device-activity.jsonl`, or `NOSTROMO_DEVICE_ACTIVITY_PATH`.
pub fn default_path() -> PathBuf {
    if let Some(p) = std::env::var_os(ACTIVITY_PATH_ENV) {
        return PathBuf::from(p);
    }
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".nostromo")
        .join("device-activity.jsonl")
}

pub struct ActivityLog {
    path: PathBuf,
    max_bytes: u64,
    state: Mutex<State>,
}

struct State {
    last_prune: Instant,
    warned_cap: bool,
}

impl ActivityLog {
    /// Open (or create on first write) the log at `path`, pruning it now.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        Self::with_cap(path, MAX_BYTES)
    }

    /// [`Self::open`] with another size cap (tests).
    pub fn with_cap(path: impl Into<PathBuf>, max_bytes: u64) -> Self {
        let log = Self {
            path: path.into(),
            max_bytes,
            state: Mutex::new(State {
                last_prune: Instant::now(),
                warned_cap: false,
            }),
        };
        log.prune(Utc::now());
        log
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one line (no fsync).
    pub fn append(&self, entry: &ActivityEntry) {
        if let Err(e) = self.write_line(entry, false) {
            tracing::warn!("could not write the device activity log: {e}");
        }
    }

    /// Append one line and fsync it before returning: the record that must
    /// survive a crash (an action received, before it is acted on).
    pub fn append_durable(&self, entry: &ActivityEntry) -> std::io::Result<()> {
        self.write_line(entry, true)
    }

    fn write_line(&self, entry: &ActivityEntry, durable: bool) -> std::io::Result<()> {
        let mut st = self.state.lock().unwrap();
        if st.last_prune.elapsed() >= PRUNE_EVERY {
            st.last_prune = Instant::now();
            self.prune_locked(&mut st, Utc::now());
        }
        let mut line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        // Every field is bounded where the line is made; this is the last
        // guard: no one line may take a large part of the cap.
        if line.len() > MAX_LINE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a device activity line is too long to write",
            ));
        }
        line.push('\n');
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = open_private(&self.path, true)?;
        file.write_all(line.as_bytes())?;
        if durable {
            file.sync_data()?;
        }
        let len = file.metadata()?.len();
        drop(file);
        if len > self.max_bytes {
            self.cap_locked(&mut st);
        }
        Ok(())
    }

    /// Every readable line, oldest first.
    pub fn load(&self) -> Vec<ActivityEntry> {
        let _st = self.state.lock().unwrap();
        read_entries(&self.path)
    }

    /// The newest `limit` lines at or after `since`, oldest first (what the
    /// Mac's Device activity screen shows).
    pub fn query(&self, since: Option<DateTime<Utc>>, limit: usize) -> Vec<ActivityEntry> {
        let all = self.load();
        let kept: Vec<ActivityEntry> = all
            .into_iter()
            .filter(|e| since.is_none_or(|s| e.ts >= s))
            .collect();
        let skip = kept.len().saturating_sub(limit);
        kept.into_iter().skip(skip).collect()
    }

    /// Drop lines older than [`RETENTION`] at `now`, then apply the size cap.
    pub fn prune(&self, now: DateTime<Utc>) {
        let mut st = self.state.lock().unwrap();
        self.prune_locked(&mut st, now);
    }

    fn prune_locked(&self, st: &mut State, now: DateTime<Utc>) {
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return;
        };
        let cutoff = now - chrono::Duration::from_std(RETENTION).unwrap_or(chrono::Duration::MAX);
        let kept: Vec<&str> = raw
            .lines()
            .filter(|l| serde_json::from_str::<ActivityEntry>(l).is_ok_and(|e| e.ts >= cutoff))
            .collect();
        if kept.len() != raw.lines().count() {
            self.rewrite(&kept);
        }
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() > self.max_bytes) {
            self.cap_locked(st);
        }
    }

    /// Drop whole lines until the file is down to three quarters of the cap
    /// (so a full log is not rewritten on every append): the oldest refusal
    /// and status lines first, then, only if that is not enough, the oldest of
    /// the rest. Lines about real actions (see [`is_action_line`]) are kept
    /// longest, so a flood of refusals cannot push the record of what
    /// actually ran out of the 30 days it is kept.
    fn cap_locked(&self, st: &mut State) {
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return;
        };
        let lines: Vec<&str> = raw.lines().collect();
        let mut size: u64 = lines.iter().map(|l| l.len() as u64 + 1).sum();
        if size <= self.max_bytes {
            return;
        }
        let low_water = self.max_bytes / 4 * 3;
        let mut dropped = vec![false; lines.len()];
        // Pass 1: the oldest lines that are not about a real action (a line
        // that does not parse is not one either).
        for (i, line) in lines.iter().enumerate() {
            if size <= low_water {
                break;
            }
            let protected = serde_json::from_str::<ActivityEntry>(line)
                .map(|e| is_action_line(&e))
                .unwrap_or(false);
            if !protected {
                dropped[i] = true;
                size -= line.len() as u64 + 1;
            }
        }
        // Pass 2: still too big, so the oldest action lines go too.
        for (i, line) in lines.iter().enumerate() {
            if size <= low_water {
                break;
            }
            if !dropped[i] {
                dropped[i] = true;
                size -= line.len() as u64 + 1;
            }
        }
        if !dropped.iter().any(|d| *d) {
            return;
        }
        if !st.warned_cap {
            st.warned_cap = true;
            tracing::warn!(
                path = %self.path.display(),
                "the device activity log reached its size cap; its oldest refusal and status lines are dropped first"
            );
        }
        let kept: Vec<&str> = lines
            .iter()
            .zip(&dropped)
            .filter(|(_, d)| !**d)
            .map(|(l, _)| *l)
            .collect();
        self.rewrite(&kept);
    }

    fn rewrite(&self, lines: &[&str]) {
        let tmp = self.path.with_extension("jsonl.tmp");
        let result = (|| -> std::io::Result<()> {
            let mut file = open_private(&tmp, false)?;
            for l in lines {
                file.write_all(l.as_bytes())?;
                file.write_all(b"\n")?;
            }
            file.sync_data()?;
            std::fs::rename(&tmp, &self.path)
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            tracing::warn!("could not rewrite the device activity log: {e}");
        }
    }
}

fn read_entries(path: &Path) -> Vec<ActivityEntry> {
    std::fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Open `path` for writing with mode 0600 (append, or truncate).
fn open_private(path: &Path, append: bool) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(0o600);
        let file = opts.open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }
    #[cfg(not(unix))]
    opts.open(path)
}

#[cfg(test)]
mod tests {
    use super::super::{ActRefusal, ActState, ActivityKind};
    use super::*;

    fn entry(ts: DateTime<Utc>, action: &str) -> ActivityEntry {
        ActivityEntry {
            ts,
            device_id: "dev_a".into(),
            device_name: "iPhone".into(),
            host: "kobe".into(),
            tag: "cody-1".into(),
            focus_label: Some("CORE-12".into()),
            kind: ActivityKind::RefusedAction,
            action_id: action.into(),
            result: Some(ActState::Refused),
            reason: Some(ActRefusal::RateLimited),
            suppressed: 0,
            image_count: 0,
            image_bytes: 0,
            op: None,
            agent: None,
        }
    }

    #[test]
    fn lines_are_appended_in_order_mode_0600_and_queried_newest_last() {
        let dir = tempfile::tempdir().unwrap();
        let log = ActivityLog::open(dir.path().join("a.jsonl"));
        let now = Utc::now();
        for i in 0..5 {
            log.append(&entry(now + chrono::Duration::seconds(i), &format!("a{i}")));
        }
        log.append_durable(&entry(now + chrono::Duration::seconds(9), "d"))
            .unwrap();
        let ids: Vec<String> = log
            .query(None, 3)
            .into_iter()
            .map(|e| e.action_id)
            .collect();
        assert_eq!(ids, ["a3", "a4", "d"]);
        let since = log.query(Some(now + chrono::Duration::seconds(4)), 100);
        assert_eq!(since.len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(log.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn lines_older_than_35_days_are_pruned_and_30_day_old_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let now = Utc::now();
        {
            let log = ActivityLog::open(&path);
            log.append(&entry(now - chrono::Duration::days(36), "old"));
            log.append(&entry(now - chrono::Duration::days(30), "month"));
            log.append(&entry(now, "today"));
        }
        // Opening prunes.
        let log = ActivityLog::open(&path);
        let ids: Vec<String> = log.load().into_iter().map(|e| e.action_id).collect();
        assert_eq!(ids, ["month", "today"]);
        // And a later prune (daily) moves the window on.
        log.prune(now + chrono::Duration::days(6));
        let ids: Vec<String> = log.load().into_iter().map(|e| e.action_id).collect();
        assert_eq!(ids, ["today"]);
    }

    #[test]
    fn past_the_cap_the_oldest_whole_lines_are_dropped_down_to_three_quarters() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let ts = Utc::now();
        let line = serde_json::to_string(&entry(ts, "x0")).unwrap().len() as u64 + 1;
        // Room for four lines; three quarters of it holds three.
        let log = ActivityLog::with_cap(&path, line * 4 + 2);
        for i in 0..4 {
            log.append(&entry(ts, &format!("x{i}")));
        }
        assert_eq!(log.load().len(), 4, "within the cap, nothing is dropped");
        log.append(&entry(ts, "x4"));
        let ids: Vec<String> = log.load().into_iter().map(|e| e.action_id).collect();
        assert_eq!(ids, ["x2", "x3", "x4"]);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.ends_with('\n') && raw.lines().all(|l| l.starts_with('{')));
    }

    // ── what the cap keeps ───────────────────────────────────────────────────

    fn line_of(
        ts: DateTime<Utc>,
        kind: ActivityKind,
        result: Option<ActState>,
        reason: Option<ActRefusal>,
        action: &str,
    ) -> ActivityEntry {
        ActivityEntry {
            ts,
            device_id: "dev_a".into(),
            device_name: "iPhone".into(),
            host: "kobe".into(),
            tag: "cody-1".into(),
            focus_label: Some("CORE-12".into()),
            kind,
            action_id: action.into(),
            result,
            reason,
            suppressed: 0,
            image_count: 0,
            image_bytes: 0,
            op: None,
            agent: None,
        }
    }

    fn refusal(ts: DateTime<Utc>, action: &str) -> ActivityEntry {
        line_of(
            ts,
            ActivityKind::RefusedAction,
            Some(ActState::Refused),
            Some(ActRefusal::BadProof),
            action,
        )
    }

    fn status_read(ts: DateTime<Utc>) -> ActivityEntry {
        line_of(ts, ActivityKind::Status, None, None, "")
    }

    /// The lines a real action leaves, oldest first: sent and delivered, sent
    /// and taken back, stopped, and one a Stop on the host dropped.
    fn action_lines(start: DateTime<Utc>) -> Vec<ActivityEntry> {
        let t = |i: i64| start + chrono::Duration::seconds(i);
        vec![
            line_of(
                t(0),
                ActivityKind::SentMessage,
                Some(ActState::Delivered),
                None,
                "act-0",
            ),
            line_of(
                t(1),
                ActivityKind::SentMessage,
                Some(ActState::TakenBack),
                None,
                "act-1",
            ),
            line_of(
                t(2),
                ActivityKind::StoppedTurn,
                Some(ActState::Stopped),
                None,
                "act-2",
            ),
            line_of(
                t(3),
                ActivityKind::SentMessage,
                Some(ActState::Lost),
                Some(ActRefusal::MayHaveReached),
                "act-3",
            ),
            line_of(
                t(4),
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(ActRefusal::StoppedOnHost),
                "act-4",
            ),
            line_of(
                t(5),
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(ActRefusal::SessionEnded),
                "act-5",
            ),
        ]
    }

    /// Write `lines` into a file at `path` as they are, one per line.
    fn write_raw(path: &Path, lines: &[String]) {
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(path, text).unwrap();
    }

    fn json_lines(entries: &[ActivityEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| serde_json::to_string(e).unwrap())
            .collect()
    }

    fn size_of(lines: &[String]) -> u64 {
        lines.iter().map(|l| l.len() as u64 + 1).sum()
    }

    fn ids_in(log: &ActivityLog) -> Vec<String> {
        log.load().into_iter().map(|e| e.action_id).collect()
    }

    fn file_len(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().len()
    }

    #[test]
    fn the_cap_drops_refusal_and_status_lines_first_and_every_action_line_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let start = Utc::now();
        let mut entries = action_lines(start);
        // A pile of refusals and status reads, all newer than the actions.
        for i in 0..40i64 {
            let ts = start + chrono::Duration::seconds(100 + i);
            entries.push(if i % 3 == 0 {
                status_read(ts)
            } else {
                refusal(ts, &format!("ref-{i:02}"))
            });
        }
        let lines = json_lines(&entries);
        write_raw(&path, &lines);
        // The file is a fifth over the cap.
        let cap = size_of(&lines) / 5 * 4;

        let log = ActivityLog::with_cap(&path, cap);

        let kept = ids_in(&log);
        for i in 0..6 {
            assert!(
                kept.contains(&format!("act-{i}")),
                "action line act-{i} was evicted: {kept:?}"
            );
        }
        // What went, went oldest first among the refusals and status reads:
        // the survivors are the newest ones, in order.
        let non_action = &entries[6..];
        let survivors: Vec<DateTime<Utc>> = log
            .load()
            .iter()
            .filter(|e| !e.action_id.starts_with("act-"))
            .map(|e| e.ts)
            .collect();
        assert!(!survivors.is_empty(), "the newest refusals were kept");
        assert!(survivors.len() < non_action.len(), "something was evicted");
        let newest: Vec<DateTime<Utc>> = non_action[non_action.len() - survivors.len()..]
            .iter()
            .map(|e| e.ts)
            .collect();
        assert_eq!(
            survivors, newest,
            "only the oldest refusal and status lines went"
        );
        // Down to three quarters of the cap, whole lines only.
        assert!(
            file_len(&path) <= cap / 4 * 3,
            "{} > 3/4 of {cap}",
            file_len(&path)
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.ends_with('\n') && raw.lines().all(|l| l.starts_with('{')));
    }

    #[test]
    fn a_refusal_that_carries_an_outcome_reason_is_kept_with_the_action_lines() {
        // The last words of an action that was received: dropped by a Stop,
        // ended with the session, may have reached the host.
        for reason in [
            ActRefusal::StoppedOnHost,
            ActRefusal::SessionEnded,
            ActRefusal::MayHaveReached,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("a.jsonl");
            let start = Utc::now();
            let mut entries = vec![line_of(
                start,
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(reason),
                "outcome",
            )];
            for i in 0..30i64 {
                entries.push(refusal(
                    start + chrono::Duration::seconds(10 + i),
                    &format!("ref-{i:02}"),
                ));
            }
            let lines = json_lines(&entries);
            write_raw(&path, &lines);

            let log = ActivityLog::with_cap(&path, size_of(&lines) / 2);

            assert!(
                ids_in(&log).contains(&"outcome".to_string()),
                "{reason:?} line evicted"
            );
        }
    }

    #[test]
    fn when_only_action_lines_are_over_the_cap_the_oldest_of_them_go() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let start = Utc::now();
        let mut entries = Vec::new();
        for i in 0..12i64 {
            entries.push(line_of(
                start + chrono::Duration::seconds(i),
                ActivityKind::SentMessage,
                Some(ActState::Delivered),
                None,
                &format!("act-{i:02}"),
            ));
        }
        let lines = json_lines(&entries);
        write_raw(&path, &lines);
        let cap = size_of(&lines) / 5 * 4;

        let log = ActivityLog::with_cap(&path, cap);

        let kept = ids_in(&log);
        assert!(!kept.is_empty() && kept.len() < 12, "{kept:?}");
        let newest: Vec<String> = (12 - kept.len()..12)
            .map(|i| format!("act-{i:02}"))
            .collect();
        assert_eq!(kept, newest, "the oldest went, the newest stayed");
        assert!(file_len(&path) <= cap / 4 * 3);
    }

    #[test]
    fn when_the_action_lines_alone_are_over_the_low_water_mark_the_refusals_all_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let start = Utc::now();
        let mut entries = action_lines(start);
        entries.extend(
            action_lines(start + chrono::Duration::seconds(10))
                .into_iter()
                .map(|mut e| {
                    e.action_id = format!("b-{}", e.action_id);
                    e
                }),
        );
        entries.push(refusal(start + chrono::Duration::seconds(30), "ref-a"));
        entries.push(status_read(start + chrono::Duration::seconds(31)));
        let lines = json_lines(&entries);
        write_raw(&path, &lines);
        // Room for about half of them.
        let cap = size_of(&lines) / 2;

        let log = ActivityLog::with_cap(&path, cap);

        let kept = ids_in(&log);
        assert!(
            kept.iter()
                .all(|id| id.starts_with("act-") || id.starts_with("b-act-")),
            "no refusal or status line outlives an action line: {kept:?}"
        );
        assert!(
            kept.len() < 12,
            "the oldest action lines went too: {kept:?}"
        );
        // What stayed is the newest of them, in order.
        let all: Vec<String> = entries[..12].iter().map(|e| e.action_id.clone()).collect();
        assert_eq!(
            kept,
            all[12 - kept.len()..],
            "the newest action lines stayed"
        );
    }

    #[test]
    fn a_line_that_does_not_parse_is_not_protected_when_the_cap_forces_lines_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let start = Utc::now();
        let mut lines = vec!["this is not a log line".to_string()];
        lines.extend(json_lines(&action_lines(start)));
        for i in 0..20i64 {
            lines.extend(json_lines(&[refusal(
                start + chrono::Duration::seconds(10 + i),
                &format!("ref-{i:02}"),
            )]));
        }
        let cap = size_of(&lines) / 5 * 4;
        // The log is open when the junk appears (a prune at open would drop it
        // for its own reasons), and the next append makes it go over the cap.
        let log = ActivityLog::with_cap(&path, cap);
        write_raw(&path, &lines);

        log.append(&refusal(start + chrono::Duration::seconds(60), "ref-new"));

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            !raw.contains("this is not a log line"),
            "the junk line went"
        );
        let kept = ids_in(&log);
        for i in 0..6 {
            assert!(kept.contains(&format!("act-{i}")), "act-{i}: {kept:?}");
        }
        assert!(kept.contains(&"ref-new".to_string()));
        assert!(file_len(&path) <= cap / 4 * 3);
    }

    #[test]
    fn appending_a_flood_of_refusals_after_the_actions_never_pushes_an_action_line_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let start = Utc::now();
        let actions = action_lines(start);
        let action_size = size_of(&json_lines(&actions));
        let cap = action_size * 3;
        let log = ActivityLog::with_cap(&path, cap);
        for e in &actions {
            log.append(e);
        }
        for i in 0..2_000i64 {
            let ts = start + chrono::Duration::seconds(100 + i);
            log.append(&if i % 4 == 0 {
                status_read(ts)
            } else {
                refusal(ts, &format!("ref-{i:04}"))
            });
            assert!(
                file_len(&path) <= cap,
                "the file outgrew its cap at line {i}"
            );
        }

        let kept = ids_in(&log);
        for i in 0..6 {
            assert!(kept.contains(&format!("act-{i}")), "act-{i}: {kept:?}");
        }
        assert!(
            kept.contains(&"ref-1999".to_string()),
            "the newest refusal is there"
        );
        assert!(
            !kept.contains(&"ref-0001".to_string()),
            "the oldest refusal went"
        );
    }

    #[test]
    fn only_a_line_about_a_real_action_counts_as_an_action_line() {
        let ts = Utc::now();
        for (kind, result, reason, expect) in [
            (
                ActivityKind::SentMessage,
                Some(ActState::Delivered),
                None,
                true,
            ),
            (
                ActivityKind::SentMessage,
                Some(ActState::Received),
                None,
                true,
            ),
            (
                ActivityKind::StoppedTurn,
                Some(ActState::Stopped),
                None,
                true,
            ),
            (
                ActivityKind::AnsweredQuestion,
                Some(ActState::Delivered),
                None,
                true,
            ),
            (ActivityKind::Status, None, None, false),
            (
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(ActRefusal::BadProof),
                false,
            ),
            (
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(ActRefusal::RateLimited),
                false,
            ),
            (
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                None,
                false,
            ),
            (
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(ActRefusal::StoppedOnHost),
                true,
            ),
            (
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(ActRefusal::SessionEnded),
                true,
            ),
            (
                ActivityKind::RefusedAction,
                Some(ActState::Refused),
                Some(ActRefusal::MayHaveReached),
                true,
            ),
        ] {
            let e = line_of(ts, kind, result, reason, "x");
            assert_eq!(is_action_line(&e), expect, "{kind:?} {result:?} {reason:?}");
        }
    }

    // ── one line is never large ──────────────────────────────────────────────

    /// An entry whose serialised line is exactly `len` bytes.
    fn entry_of_len(len: usize) -> ActivityEntry {
        let mut e = entry(Utc::now(), "x");
        e.tag = String::new();
        let base = serde_json::to_string(&e).unwrap().len();
        assert!(len >= base);
        e.tag = "t".repeat(len - base);
        assert_eq!(serde_json::to_string(&e).unwrap().len(), len);
        e
    }

    #[test]
    fn a_line_longer_than_4_kib_is_not_written_and_one_of_exactly_4_kib_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl");
        let log = ActivityLog::open(&path);
        log.append(&entry(Utc::now(), "first"));
        let before = std::fs::read(&path).unwrap();

        log.append(&entry_of_len(4 * 1024 + 1));
        let err = log.append_durable(&entry_of_len(8 * 1024)).unwrap_err();
        let huge = {
            let mut e = entry(Utc::now(), "huge");
            e.device_name = "N".repeat(3 * 1024 * 1024);
            e
        };
        log.append(&huge);
        assert!(log.append_durable(&huge).is_err());

        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read(&path).unwrap(), before, "nothing was written");

        log.append(&entry_of_len(4 * 1024));
        assert_eq!(log.load().len(), 2, "a line of exactly 4 KiB is written");
        assert!(log.append_durable(&entry_of_len(4 * 1024)).is_ok());
        assert_eq!(log.load().len(), 3);
    }

    #[test]
    fn a_refused_oversized_line_does_not_create_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("a.jsonl");
        let log = ActivityLog::open(&path);

        log.append(&entry_of_len(6_000));

        assert!(log.load().is_empty());
        assert!(
            std::fs::read_to_string(&path).map_or(true, |s| s.is_empty()),
            "no line"
        );
    }

    // ── the flood gate ───────────────────────────────────────────────────────

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_device_gets_five_refusal_lines_a_window_and_the_rest_are_counted_then_reported() {
        let t0 = Instant::now();
        let mut gate = RefusalGate::default();
        let admitted: Vec<bool> = (0..12)
            .map(|_| gate.admit(GateClass::Refusal, "dev", t0))
            .collect();
        assert_eq!(admitted.iter().filter(|a| **a).count(), 5);
        assert!(
            admitted[..5].iter().all(|a| *a),
            "the first five are the ones"
        );
        // Not reported while the window is still open.
        assert!(gate.drain_overdue(t0 + secs(599)).is_empty());
        // Reported exactly once, exactly how many, when it is over.
        assert_eq!(
            gate.drain_overdue(t0 + secs(600)),
            vec![(GateClass::Refusal, "dev".to_string(), 7)]
        );
        assert!(gate.drain_overdue(t0 + secs(601)).is_empty(), "only once");
    }

    #[test]
    fn a_new_window_admits_five_more_and_keeps_counting_what_the_last_left_out() {
        let t0 = Instant::now();
        let mut gate = RefusalGate::default();
        for _ in 0..8 {
            gate.admit(GateClass::Refusal, "dev", t0);
        }
        let later = t0 + secs(601);
        let admitted = (0..6)
            .filter(|_| gate.admit(GateClass::Refusal, "dev", later))
            .count();
        assert_eq!(admitted, 5);
        // 3 from the first window and 1 from the second.
        assert_eq!(
            gate.drain_overdue(later + secs(601)),
            vec![(GateClass::Refusal, "dev".to_string(), 4)]
        );
    }

    #[test]
    fn each_device_has_its_own_five_and_each_class_its_own_count() {
        let t0 = Instant::now();
        let mut gate = RefusalGate::default();
        let a = (0..9)
            .filter(|_| gate.admit(GateClass::Refusal, "a", t0))
            .count();
        let b = (0..9)
            .filter(|_| gate.admit(GateClass::Refusal, "b", t0))
            .count();
        let s = (0..9)
            .filter(|_| gate.admit(GateClass::Status, "a", t0))
            .count();
        assert_eq!((a, b, s), (5, 5, 1));
        let mut over = gate.drain_overdue(t0 + secs(600));
        over.sort_by_key(|(c, d, _)| (*c == GateClass::Status, d.clone()));
        assert_eq!(
            over,
            vec![
                (GateClass::Refusal, "a".to_string(), 4),
                (GateClass::Refusal, "b".to_string(), 4),
                (GateClass::Status, "a".to_string(), 8),
            ]
        );
    }

    #[test]
    fn across_all_devices_at_most_fifteen_refusal_and_three_status_lines_a_window() {
        let t0 = Instant::now();
        let mut gate = RefusalGate::default();
        let refusals = (0..1_000)
            .filter(|i| gate.admit(GateClass::Refusal, &format!("invented-{i}"), t0))
            .count();
        // (A gate of its own: the tracked-device bound is shared by classes.)
        let mut status_gate = RefusalGate::default();
        let statuses = (0..1_000)
            .filter(|i| status_gate.admit(GateClass::Status, &format!("invented-{i}"), t0))
            .count();
        assert_eq!((refusals, statuses), (15, 3));

        // Nothing is lost: every one left out is counted somewhere, and the
        // devices it tracks to count them are bounded (invented ids share one).
        let mut over = gate.drain_overdue(t0 + secs(600));
        over.extend(status_gate.drain_overdue(t0 + secs(600)));
        let counted = |class| -> u32 {
            over.iter()
                .filter(|(c, _, _)| *c == class)
                .map(|(_, _, n)| *n)
                .sum()
        };
        assert_eq!(counted(GateClass::Refusal), 985);
        assert_eq!(counted(GateClass::Status), 997);
        for class in [GateClass::Refusal, GateClass::Status] {
            let entries = over.iter().filter(|(c, _, _)| *c == class).count();
            assert!(entries <= 257, "{entries} tracked keys for {class:?}");
        }
    }

    #[test]
    fn a_new_window_opens_the_overall_limit_again() {
        let t0 = Instant::now();
        let mut gate = RefusalGate::default();
        for i in 0..100 {
            gate.admit(GateClass::Refusal, &format!("d{i}"), t0);
        }
        let later = t0 + secs(601);
        let admitted = (0..100)
            .filter(|i| gate.admit(GateClass::Refusal, &format!("e{i}"), later))
            .count();
        assert_eq!(admitted, 15);
    }
}
