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
//! The same set is published on a [`watch`] channel for every other reader (the
//! calendar monitor's watched series, a tab that shows a focus's series): there
//! is no second copy of which series matter.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::watch;

use super::subscription::{self, SubscriptionSet};
use super::NoticeEngine;

/// How often the file's modification time is looked at.
pub const POLL_EVERY: Duration = Duration::from_secs(5);

/// Watch `path` for as long as the daemon runs. `initial` is the set the
/// daemon applied at start (the file as it stood then is not loaded again).
/// Returns the receiver of the set in force.
pub fn spawn(
    path: PathBuf,
    initial: Arc<SubscriptionSet>,
    engine: Arc<NoticeEngine>,
) -> watch::Receiver<Arc<SubscriptionSet>> {
    let (tx, rx) = watch::channel(initial);
    let mut reloader = Reloader {
        last_modified: modified(&path),
        path,
        engine,
        tx,
    };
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
    path: PathBuf,
    last_modified: Option<SystemTime>,
    engine: Arc<NoticeEngine>,
    tx: watch::Sender<Arc<SubscriptionSet>>,
}

impl Reloader {
    /// Load the file if it changed since the last look.
    fn poll(&mut self) {
        let modified = modified(&self.path);
        if modified.is_none() || modified == self.last_modified {
            return;
        }
        self.last_modified = modified;
        let Some((set, warnings)) = load(&self.path) else {
            tracing::warn!(
                "subscriptions: the configuration could not be read; keeping the last good set"
            );
            return;
        };
        for warning in &warnings {
            tracing::warn!("{warning}");
        }
        self.engine.set_subscriptions(&set, warnings.len());
        self.tx.send_replace(Arc::new(set));
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The subscriptions in the file at `path` and one warning per rejected
/// entry; `None` when the file cannot be read or is not valid TOML.
fn load(path: &Path) -> Option<(SubscriptionSet, Vec<String>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    Some(subscription::resolve(value.get("subscriptions")))
}

#[cfg(test)]
mod tests {
    //! The reloader's step, without the timer.

    use super::*;
    use crate::mother::audit::MotherAudit;
    use crate::mother::notices::{ManualClock, NoticeConfig};

    const ONE: &str = r#"
[[subscriptions]]
name = "standup"
focus = "teri"
calendar = { account = "work" }
action = "/standup-report --instance {instance_id}"
"#;

    fn reloader(dir: &tempfile::TempDir) -> (Reloader, watch::Receiver<Arc<SubscriptionSet>>) {
        let audit = MotherAudit::open(&dir.path().join("audit").join("mother.jsonl")).unwrap();
        let engine = NoticeEngine::new(NoticeConfig {
            store_path: None,
            audit,
            clock: Arc::new(ManualClock::new(1_792_497_600_000)),
            pr_routing: false,
            review_wake: false,
            calendar_lead_minutes: Some(15),
            subscriptions: true,
        });
        let (tx, rx) = watch::channel(Arc::new(SubscriptionSet::default()));
        let path = dir.path().join("config.toml");
        let reloader = Reloader {
            last_modified: modified(&path),
            path,
            engine,
            tx,
        };
        (reloader, rx)
    }

    #[test]
    fn a_changed_file_is_applied_and_published() {
        let dir = tempfile::tempdir().unwrap();
        let (mut reloader, rx) = reloader(&dir);
        std::fs::write(&reloader.path, ONE).unwrap();
        reloader.poll();
        assert_eq!(rx.borrow().subscriptions().len(), 1);
    }

    #[test]
    fn a_file_that_does_not_parse_keeps_the_last_good_set() {
        let dir = tempfile::tempdir().unwrap();
        let (mut reloader, rx) = reloader(&dir);
        std::fs::write(&reloader.path, ONE).unwrap();
        reloader.poll();
        std::fs::write(&reloader.path, "[[subscriptions\n").unwrap();
        // A change the clock of the file system can tell apart.
        reloader.last_modified = None;
        reloader.poll();
        assert_eq!(rx.borrow().subscriptions().len(), 1);
    }

    #[test]
    fn a_missing_file_keeps_the_last_good_set() {
        let dir = tempfile::tempdir().unwrap();
        let (mut reloader, rx) = reloader(&dir);
        std::fs::write(&reloader.path, ONE).unwrap();
        reloader.poll();
        std::fs::remove_file(&reloader.path).unwrap();
        reloader.poll();
        assert_eq!(rx.borrow().subscriptions().len(), 1);
    }
}
