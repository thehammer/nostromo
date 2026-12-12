//! Keeps the subscriptions in force equal to the user's `config.toml`.
//!
//! The daemon reads its configuration once at start; subscriptions are the
//! exception: a task (spawned only with `focus_subscriptions` on) looks at the
//! file's modification time every [`POLL_EVERY`] and, when it changed, loads
//! it, resolves `[[subscriptions]]` and applies the new set
//! ([`NoticeEngine::set_subscriptions`]: what changed is claimed or released,
//! and the load is audited with counts only). A file that cannot be read or
//! parsed keeps the last good set and warns once per change; the warning names
//! no value. A missing file keeps the last good set too.
//!
//! **A file read while it is being written must not wipe the subscriptions.**
//! At most [`MAX_CONFIG_BYTES`] are read (a larger file keeps the last good
//! set, one warning per change); a zero-length read is ignored (and looked at
//! again next poll); a set that only **adds** subscriptions or series ids (every
//! one in force is still there, unchanged or widened to name more ids of the
//! same series form) applies at once; a set that **removes or changes**
//! one (an id removed, or anything else edited) applies only when two consecutive polls read the same bytes (a SHA-256
//! of the content; the second poll re-reads even if the modification time did
//! not move), because a release takes back what waits for the subscription and
//! that must not follow a half-written file.
//!
//! The same set is published on a [`watch`] channel for every other reader (the
//! calendar monitor's watched series, a tab that shows a focus's series): there
//! is no second copy of which series matter.

use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::subscription::{self, SubscriptionSet};
use super::NoticeEngine;

/// How often the file's modification time is looked at.
pub const POLL_EVERY: Duration = Duration::from_secs(5);

/// A configuration file larger than this is not read.
pub const MAX_CONFIG_BYTES: usize = 1024 * 1024;

/// The configuration file, as the reloader needs it (injectable for tests).
pub trait ConfigFile: Send {
    /// When the file last changed; `None` when it cannot be told (a missing file).
    fn modified(&self) -> Option<SystemTime>;
    /// At most `max` bytes of the file.
    fn read(&self, max: usize) -> io::Result<Vec<u8>>;
}

/// The file at a path.
struct DiskFile(PathBuf);

impl ConfigFile for DiskFile {
    fn modified(&self) -> Option<SystemTime> {
        std::fs::metadata(&self.0).and_then(|m| m.modified()).ok()
    }

    fn read(&self, max: usize) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        std::fs::File::open(&self.0)?
            .take(max as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// Watch `path` for as long as the daemon runs. `initial` is the set the
/// daemon applied at start (the file as it stood then is not loaded again).
/// Returns the receiver of the set in force.
pub fn spawn(
    path: PathBuf,
    initial: Arc<SubscriptionSet>,
    engine: Arc<NoticeEngine>,
) -> watch::Receiver<Arc<SubscriptionSet>> {
    let (tx, rx) = watch::channel(initial);
    let mut reloader = Reloader::new(Box::new(DiskFile(path)), engine, tx);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(POLL_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tick.tick().await;
            reloader.poll();
        }
    });
    rx
}

struct Reloader {
    file: Box<dyn ConfigFile>,
    /// The modification time of the last content looked at (not set by a
    /// zero-length read, which is looked at again).
    last_modified: Option<SystemTime>,
    /// The hash of a read that removes or changes a subscription and waits for
    /// a second identical read.
    pending: Option<[u8; 32]>,
    engine: Arc<NoticeEngine>,
    tx: watch::Sender<Arc<SubscriptionSet>>,
}

impl Reloader {
    fn new(
        file: Box<dyn ConfigFile>,
        engine: Arc<NoticeEngine>,
        tx: watch::Sender<Arc<SubscriptionSet>>,
    ) -> Self {
        Self {
            last_modified: file.modified(),
            file,
            pending: None,
            engine,
            tx,
        }
    }

    /// One step of the timer: load the file if it changed since the last look
    /// (or if a read is waiting for its second look).
    fn poll(&mut self) {
        let modified = self.file.modified();
        let confirming = self.pending.is_some();
        if modified.is_none() || (modified == self.last_modified && !confirming) {
            return;
        }
        let bytes = match self.file.read(MAX_CONFIG_BYTES + 1) {
            Ok(bytes) => bytes,
            Err(_) => {
                self.last_modified = modified;
                self.pending = None;
                tracing::warn!(
                    "subscriptions: the configuration could not be read; keeping the last good set"
                );
                return;
            }
        };
        if bytes.is_empty() {
            // A writer that truncated the file and has not written it yet: no
            // news. Not remembered, so the file is looked at again.
            self.pending = None;
            return;
        }
        self.last_modified = modified;
        if bytes.len() > MAX_CONFIG_BYTES {
            self.pending = None;
            tracing::warn!(
                "subscriptions: the configuration is larger than {MAX_CONFIG_BYTES} bytes; keeping the last good set"
            );
            return;
        }
        let Some((set, warnings)) = parse(&bytes) else {
            self.pending = None;
            tracing::warn!(
                "subscriptions: the configuration could not be read; keeping the last good set"
            );
            return;
        };
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let adds_only = {
            let current = self.tx.borrow();
            current.subscriptions().iter().all(|held| {
                // Kept as it was, or widened (only ids added: an add takes
                // nothing back, and a half-written file cannot invent an id).
                set.subscriptions().iter().any(|n| {
                    n.name == held.name && (n.definition == held.definition || n.widens(held))
                })
            })
        };
        if !adds_only && self.pending != Some(hash) {
            // The first look at a read that takes something away.
            self.pending = Some(hash);
            return;
        }
        self.pending = None;
        for warning in &warnings {
            tracing::warn!("{warning}");
        }
        self.engine.set_subscriptions(&set, warnings.len());
        self.tx.send_replace(Arc::new(set));
    }
}

/// The subscriptions in `bytes` and one warning per rejected entry; `None`
/// when they are not UTF-8 or not valid TOML.
fn parse(bytes: &[u8]) -> Option<(SubscriptionSet, Vec<String>)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let value: toml::Value = toml::from_str(text).ok()?;
    Some(subscription::resolve(value.get("subscriptions")))
}

#[cfg(test)]
mod tests {
    //! The reloader's step (`poll`), without the timer and without a file
    //! system: a file the test writes to, as an editor or a sync tool would, and
    //! one look at it at a time.
    //!
    //! What a poll did is read from outside: the set published on the watch
    //! channel, the load lines of the audit file (counts only) and the log.

    use std::io;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde_json::Value;
    use tokio::sync::watch;

    use super::*;
    use crate::mother::audit::MotherAudit;
    use crate::mother::notices::subscription::SubscriptionSet;
    use crate::mother::notices::{ManualClock, NoticeConfig, NoticeEngine};
    use crate::test_log::capture_logs;

    const ONE: &str = r#"
[[subscriptions]]
name = "standup"
focus = "teri"
calendar = { account = "work", series_id = "AAMkSeries=" }
action = "/standup-report --instance {instance_id}"
"#;

    /// `ONE` and a second subscription.
    const TWO: &str = r#"
[[subscriptions]]
name = "standup"
focus = "teri"
calendar = { account = "work", series_id = "AAMkSeries=" }
action = "/standup-report --instance {instance_id}"

[[subscriptions]]
name = "retro"
focus = "fred"
calendar = { account = "work", series_id = "AAMkSeries=" }
action = "/retro"
"#;

    /// `ONE` with its action edited.
    const EDITED: &str = r#"
[[subscriptions]]
name = "standup"
focus = "teri"
calendar = { account = "work", series_id = "AAMkSeries=" }
action = "/standup-report-v2 --instance {instance_id}"
"#;

    /// A file with no subscription in it: valid TOML, and what a file cut short
    /// (or a user who deleted them all) leaves.
    const NONE: &str = "# no subscriptions\n";
    /// Another file with none.
    const ALSO_NONE: &str = "# still no subscriptions\n";
    /// A file that is not TOML.
    const GARBAGE: &str = "[[subscriptions\n";

    /// The config file of a test: its bytes and its modification time, which
    /// only [`FakeFile::set`] moves.
    #[derive(Default)]
    struct Disk {
        modified: Option<SystemTime>,
        bytes: Vec<u8>,
        writes: u64,
        /// What each read asked for.
        asked: Vec<usize>,
    }

    #[derive(Clone, Default)]
    struct FakeFile(Arc<Mutex<Disk>>);

    impl FakeFile {
        fn disk(&self) -> std::sync::MutexGuard<'_, Disk> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// The file now holds `bytes`, with a modification time not seen before.
        fn set(&self, bytes: impl AsRef<[u8]>) {
            let mut disk = self.disk();
            disk.writes += 1;
            disk.modified = Some(UNIX_EPOCH + Duration::from_secs(disk.writes));
            disk.bytes = bytes.as_ref().to_vec();
        }

        /// The file now holds `bytes` and its modification time did not move (a
        /// writer within the file system's clock tick).
        fn set_same_mtime(&self, bytes: impl AsRef<[u8]>) {
            self.disk().bytes = bytes.as_ref().to_vec();
        }

        fn remove(&self) {
            let mut disk = self.disk();
            disk.modified = None;
            disk.bytes.clear();
        }

        fn asked(&self) -> Vec<usize> {
            self.disk().asked.clone()
        }
    }

    impl ConfigFile for FakeFile {
        fn modified(&self) -> Option<SystemTime> {
            self.disk().modified
        }

        fn read(&self, max: usize) -> io::Result<Vec<u8>> {
            let mut disk = self.disk();
            disk.asked.push(max);
            if disk.modified.is_none() {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(disk.bytes.iter().copied().take(max).collect())
        }
    }

    /// `text` followed by a comment, so the file is exactly `len` bytes.
    fn padded(text: &str, len: usize) -> Vec<u8> {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\n');
        bytes.resize(len, b'#');
        bytes
    }

    struct Rig {
        reloader: Reloader,
        rx: watch::Receiver<Arc<SubscriptionSet>>,
        file: FakeFile,
        audit: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        /// A daemon that started without a config file, and the reloader that
        /// watches for one.
        fn new() -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let audit_path = dir.path().join("audit").join("mother.jsonl");
            let engine = NoticeEngine::new(NoticeConfig {
                store_path: None,
                audit: MotherAudit::open(&audit_path).unwrap(),
                clock: Arc::new(ManualClock::new(1_792_497_600_000)),
                pr_routing: false,
                review_wake: false,
                calendar_lead_minutes: Some(15),
                subscriptions: true,
                peer_messages: false,
            });
            let (tx, rx) = watch::channel(Arc::new(SubscriptionSet::default()));
            let file = FakeFile::default();
            let reloader = Reloader::new(Box::new(file.clone()), engine, tx);
            Rig {
                reloader,
                rx,
                file,
                audit: audit_path,
                _dir: dir,
            }
        }

        /// The file now holds `bytes` (a new modification time) and the timer
        /// fires once.
        fn write_and_poll(&mut self, bytes: impl AsRef<[u8]>) {
            self.file.set(bytes);
            self.reloader.poll();
        }

        /// The timer fires once, and the file is as it was.
        fn poll(&mut self) {
            self.reloader.poll();
        }

        /// The names of the subscriptions in force, as every reader of the set
        /// sees them.
        fn held(&self) -> Vec<String> {
            self.rx
                .borrow()
                .subscriptions()
                .iter()
                .map(|s| s.name.clone())
                .collect()
        }

        /// The action of the subscription `name` in force.
        fn action_of(&self, name: &str) -> Option<String> {
            self.rx
                .borrow()
                .subscriptions()
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.action.as_str().to_owned())
        }

        /// The loads the audit file records, counts only.
        fn loads(&self) -> Vec<Value> {
            std::fs::read_to_string(&self.audit)
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).expect("an audit line"))
                .filter(|l| l["event"] == "subscriptions_loaded")
                .collect()
        }

        /// The loads that said no subscription is in force.
        fn loads_of_nothing(&self) -> Vec<Value> {
            self.loads()
                .into_iter()
                .filter(|l| l["count"] == 0)
                .collect()
        }
    }

    // ── what is applied ──────────────────────────────────────────────────────

    #[test]
    fn a_changed_file_is_applied_and_published() {
        let mut rig = Rig::new();
        // The first file only adds a subscription, so it applies at once.
        rig.write_and_poll(ONE);
        assert_eq!(rig.held(), ["standup"]);
        let loads = rig.loads();
        assert_eq!(loads.len(), 1, "{loads:?}");
        assert_eq!(loads[0]["count"], 1);
        assert_eq!(loads[0]["rejected"], 0);
    }

    #[test]
    fn an_addition_applies_at_once() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        rig.write_and_poll(TWO);
        assert_eq!(rig.held(), ["retro", "standup"]);
        assert_eq!(rig.loads().last().unwrap()["count"], 2);
    }

    /// `ONE` naming `ids` as a list.
    fn listing(ids: &[&str], action: &str) -> String {
        let list: Vec<String> = ids.iter().map(|i| format!("\"{i}\"")).collect();
        format!(
            "[[subscriptions]]\nname = \"standup\"\nfocus = \"teri\"\ncalendar = {{ account = \"work\", series_ids = [{}] }}\naction = \"{action}\"\n",
            list.join(", ")
        )
    }

    const ACTION: &str = "/standup-report --instance {instance_id}";

    fn series_held(rig: &Rig) -> usize {
        rig.rx.borrow().calendar_series().len()
    }

    #[test]
    fn adding_an_id_applies_on_the_first_poll() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        assert_eq!(series_held(&rig), 1);
        let loads = rig.loads().len();
        rig.write_and_poll(listing(&["AAMkSeries=", "AAMkNew="], ACTION));
        assert_eq!(series_held(&rig), 2);
        assert_eq!(rig.loads().len(), loads + 1);
    }

    #[test]
    fn removing_an_id_waits_for_two_identical_reads() {
        let mut rig = Rig::new();
        rig.write_and_poll(listing(&["AAMkSeries=", "AAMkNew="], ACTION));
        let loads = rig.loads().len();
        rig.write_and_poll(listing(&["AAMkNew="], ACTION));
        assert_eq!(series_held(&rig), 2, "the old subscription stays in force");
        assert_eq!(rig.loads().len(), loads, "nothing published yet");
        rig.poll();
        assert_eq!(series_held(&rig), 1);
        assert_eq!(rig.loads().len(), loads + 1);
    }

    #[test]
    fn an_id_change_that_also_edits_the_action_waits() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        let loads = rig.loads().len();
        rig.write_and_poll(listing(&["AAMkSeries=", "AAMkNew="], "/other-action"));
        assert_eq!(series_held(&rig), 1);
        assert_eq!(rig.loads().len(), loads);
        rig.poll();
        assert_eq!(series_held(&rig), 2);
    }

    #[test]
    fn a_file_that_does_not_parse_keeps_the_last_good_set() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        rig.write_and_poll(GARBAGE);
        rig.poll();
        rig.poll();
        assert_eq!(rig.held(), ["standup"]);
        assert!(rig.loads_of_nothing().is_empty(), "{:?}", rig.loads());
    }

    #[test]
    fn a_missing_file_keeps_the_last_good_set() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        rig.file.remove();
        rig.poll();
        rig.poll();
        assert_eq!(rig.held(), ["standup"]);
        assert!(rig.loads_of_nothing().is_empty(), "{:?}", rig.loads());
    }

    // ── a read mid-write ─────────────────────────────────────────────────────

    #[test]
    fn a_zero_length_read_changes_nothing() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        let loads = rig.loads().len();

        // An editor truncated the file and has not written it yet.
        rig.write_and_poll("");
        assert_eq!(rig.held(), ["standup"]);
        assert_eq!(rig.loads().len(), loads, "nothing was applied");
        // However many times it is looked at: an empty file is not "no
        // subscriptions", it is no news.
        rig.poll();
        rig.poll();
        assert_eq!(rig.held(), ["standup"]);
        assert!(rig.loads_of_nothing().is_empty(), "{:?}", rig.loads());

        // The writer finishes within the file system's clock tick: the
        // modification time did not move, and the file is looked at again.
        rig.file.set_same_mtime(TWO);
        rig.poll();
        assert_eq!(rig.held(), ["retro", "standup"]);
    }

    #[test]
    fn a_truncated_read_does_not_remove_until_it_is_read_twice() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);

        // The file is read while it is being written: valid, and without the
        // subscriptions.
        rig.write_and_poll(NONE);
        assert_eq!(rig.held(), ["standup"], "the set is never emptied");

        // The rest arrives: the file is whole again.
        rig.write_and_poll(ONE);
        assert_eq!(rig.held(), ["standup"]);

        // Cut short again. The earlier short read is not remembered: this is the
        // first look at it, not the second.
        rig.write_and_poll(NONE);
        assert_eq!(rig.held(), ["standup"]);
        assert!(
            rig.loads_of_nothing().is_empty(),
            "no load of an empty set was ever audited: {:?}",
            rig.loads()
        );
    }

    #[test]
    fn a_real_removal_applies_on_the_second_identical_read() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);

        // The user deleted them: the first look keeps the set ...
        rig.write_and_poll(NONE);
        assert_eq!(rig.held(), ["standup"]);
        assert!(rig.loads_of_nothing().is_empty(), "{:?}", rig.loads());

        // ... and the next one, the modification time being the same, applies it.
        rig.poll();
        assert!(rig.held().is_empty());
        let nothing = rig.loads_of_nothing();
        assert_eq!(nothing.len(), 1, "{:?}", rig.loads());
        assert_eq!(nothing[0]["rejected"], 0);
    }

    #[test]
    fn a_changed_subscription_applies_on_the_second_identical_read() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        let before = rig.action_of("standup").unwrap();

        rig.write_and_poll(EDITED);
        assert_eq!(rig.action_of("standup").as_deref(), Some(before.as_str()));
        rig.poll();
        assert_eq!(
            rig.action_of("standup").as_deref(),
            Some("/standup-report-v2 --instance {instance_id}")
        );
    }

    #[test]
    fn a_second_read_that_differs_starts_the_wait_over() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        rig.write_and_poll(NONE);
        // Not the same bytes as the first look: that look is forgotten.
        rig.write_and_poll(ALSO_NONE);
        assert_eq!(rig.held(), ["standup"]);
        // This one is the second look at ALSO_NONE.
        rig.poll();
        assert!(rig.held().is_empty());
    }

    #[test]
    fn unparsable_content_clears_what_was_pending() {
        let mut rig = Rig::new();
        rig.write_and_poll(ONE);
        rig.write_and_poll(NONE);
        rig.write_and_poll(GARBAGE);
        assert_eq!(rig.held(), ["standup"]);

        // The file that is now NONE again is a first look, whatever was read
        // before the garbage.
        rig.write_and_poll(NONE);
        assert_eq!(rig.held(), ["standup"]);
        assert!(rig.loads_of_nothing().is_empty(), "{:?}", rig.loads());
        rig.poll();
        assert!(rig.held().is_empty());
    }

    // ── a file that is too big ───────────────────────────────────────────────

    #[test]
    fn an_oversized_file_is_ignored() {
        let (logged, _guard) = capture_logs();
        let warnings = || logged.text().lines().filter(|l| l.contains("WARN")).count();
        let mut rig = Rig::new();
        let big = padded(ONE, MAX_CONFIG_BYTES + 1);

        // Valid, with a subscription in it, and one byte too long: not applied.
        rig.write_and_poll(&big);
        assert!(rig.held().is_empty(), "{:?}", rig.held());
        assert_eq!(warnings(), 1, "{}", logged.text());
        // The same file, looked at again: not warned about again.
        rig.poll();
        rig.poll();
        assert_eq!(warnings(), 1, "{}", logged.text());
        assert!(
            rig.file.asked().iter().all(|n| *n == MAX_CONFIG_BYTES + 1),
            "it asks for one byte more than it accepts: {:?}",
            rig.file.asked()
        );

        // A file that fits is read as ever.
        rig.write_and_poll(ONE);
        assert_eq!(rig.held(), ["standup"]);

        // An oversized one never removes what is held, nor adds to it.
        rig.write_and_poll(padded(TWO, MAX_CONFIG_BYTES + 1));
        rig.poll();
        assert_eq!(rig.held(), ["standup"]);
        assert_eq!(warnings(), 2, "one warning per change:\n{}", logged.text());
        assert!(rig.loads_of_nothing().is_empty());
    }

    #[test]
    fn a_file_of_exactly_the_limit_is_read() {
        let mut rig = Rig::new();
        rig.write_and_poll(padded(ONE, MAX_CONFIG_BYTES));
        assert_eq!(rig.held(), ["standup"]);
    }
}
