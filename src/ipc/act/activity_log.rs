//! A Mac's **Device activity** log: every device action and every refusal,
//! one JSON line each, in `~/.nostromo/device-activity.jsonl` (mode 0600,
//! `NOSTROMO_DEVICE_ACTIVITY_PATH` overrides it).
//!
//! Never message text: who (device id and name), where (host, tag, the
//! focus's redacted label), what (kind, action id) and how it ended (state,
//! reason). A `received` line is fsynced before the session is touched (see
//! `executor`); the others are ordinary appends. Lines older than 35 days are
//! pruned when the log opens and then daily; past 64 MiB the oldest whole
//! lines are dropped (warned once).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::ActivityEntry;

/// Environment variable that overrides the log's path (tests).
pub const ACTIVITY_PATH_ENV: &str = "NOSTROMO_DEVICE_ACTIVITY_PATH";
/// How long lines are kept (at least the 30 days promised, with slack).
pub const RETENTION: Duration = Duration::from_secs(35 * 24 * 3600);
/// The largest the file may grow before its oldest lines are dropped.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// How often an open log prunes itself.
const PRUNE_EVERY: Duration = Duration::from_secs(24 * 3600);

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

    /// Drop the oldest whole lines until the file is down to three quarters
    /// of the cap (so a full log is not rewritten on every append).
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
        let mut first = 0;
        while size > low_water && first < lines.len() {
            size -= lines[first].len() as u64 + 1;
            first += 1;
        }
        if first == 0 {
            return;
        }
        if !st.warned_cap {
            st.warned_cap = true;
            tracing::warn!(
                path = %self.path.display(),
                "the device activity log reached its size cap; its oldest lines are dropped"
            );
        }
        self.rewrite(&lines[first..]);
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
}
