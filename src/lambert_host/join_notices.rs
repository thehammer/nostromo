//! Tells the session that queued a job about a new join warning on its pull
//! request: once for each warning and session, in one message for all that are
//! new. Which warnings there are, and what each says, is `lambert-core`'s.
//!
//! The session is the one the daemon vouches for (`MotherJob.nostromo`), never
//! the one a job claims. A message is class [`LAMBERT_JOINS_KEY_PREFIX`]: while
//! one waits unwritten behind a busy turn the next replaces its text, which then
//! still says every waiting warning.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use lambert_core::engine::View;
use tracing::warn;

use super::notifier::{escape, NoticePort};
use crate::data::pr_contents::{PrContents, Telling};
use crate::data::pr_states::{PrRef, PrStateCache, PrStatus};
use crate::ipc::session_manager::{NoticeDelivery, LAMBERT_JOINS_KEY_PREFIX};
use crate::mother::origin::{NotifyLevel, OriginKind};
use crate::mother::MotherJob;

/// The most messages kept in one merged text. Older ones fall off first.
const MAX_WAITING: usize = 20;

/// How long an undelivered warning is tried again.
fn give_up_after() -> Duration {
    Duration::hours(24)
}

/// One warning to be said to one session.
struct New {
    key: String,
    line: String,
}

pub struct JoinNotices {
    port: Arc<dyn NoticePort>,
    /// Per session tag: the messages left waiting, oldest first.
    waiting: Mutex<HashMap<String, Vec<String>>>,
    sent: AtomicU64,
}

impl JoinNotices {
    pub fn new(port: Arc<dyn NoticePort>) -> Self {
        Self {
            port,
            waiting: Mutex::new(HashMap::new()),
            sent: AtomicU64::new(0),
        }
    }

    /// Says every open warning of `view` that a session has not been told.
    /// Only open pull requests are told of; `jobs` is the live feed.
    pub fn tell(
        &self,
        view: &View,
        jobs: &[MotherJob],
        prs: &PrStateCache,
        contents: &PrContents,
        now: DateTime<Utc>,
    ) {
        let mut new: BTreeMap<String, Vec<New>> = BTreeMap::new();
        let mut known = Vec::new();
        for warning in view.built().warnings.iter().filter(|w| w.is_open()) {
            let open: Vec<&str> = warning
                .prs
                .iter()
                .map(|p| p.url.as_str())
                // A PR-state answer can be behind what was just read of it.
                .filter(|url| prs.get(url).is_some_and(|s| s.status == PrStatus::Open))
                .filter(|url| !contents.is_final(url))
                .collect();
            if open.is_empty() {
                known.push(warning.key.as_str());
                continue;
            }
            let root = warning
                .tasks
                .first()
                .and_then(|t| view.tree().root_of(t))
                .map(|r| r.node.node_id.clone())
                .unwrap_or_default();
            for (tag, numbers) in sessions_of(&open, jobs) {
                match contents.telling(&warning.key, &tag) {
                    Some(Telling::Done) => continue,
                    Some(Telling::Failing { since }) if now - since >= give_up_after() => {
                        warn!("a join warning could not be delivered for a day; giving up");
                        contents.set_telling(&tag, [warning.key.as_str()], |_| Telling::Done);
                        continue;
                    }
                    _ => {}
                }
                let numbers: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
                let line = format!(
                    "PR {}: {} Read it with lambert.joins {{ node_id: \"{}\" }}",
                    numbers.join(", "),
                    escape(&warning.line),
                    escape(&root),
                );
                new.entry(tag).or_default().push(New {
                    key: warning.key.clone(),
                    line,
                });
            }
        }
        contents.note_known(known);
        for (tag, warnings) in new {
            let keys = warnings.iter().map(|w| w.key.as_str());
            if self.deliver(&tag, &warnings, now) {
                contents.set_telling(&tag, keys, |_| Telling::Done);
            } else {
                contents.set_telling(&tag, keys, |before| {
                    before.unwrap_or(Telling::Failing { since: now })
                });
            }
        }
    }

    /// Whether the session took the message.
    fn deliver(&self, tag: &str, warnings: &[New], now: DateTime<Utc>) -> bool {
        let fresh = render(warnings);
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = waiting.get(tag).cloned().unwrap_or_default();
        all.push(fresh.clone());
        let skip = all.len().saturating_sub(MAX_WAITING);
        all.drain(..skip);
        let merged = all.join("\n");
        let nth = self.sent.fetch_add(1, Ordering::SeqCst);
        let key = format!(
            "{LAMBERT_JOINS_KEY_PREFIX}{tag}#{}-{nth}",
            now.timestamp_millis()
        );

        match self.port.deliver(tag, &key, &merged, &fresh) {
            Ok(NoticeDelivery::Replaced) => {
                waiting.insert(tag.to_owned(), all);
            }
            Ok(NoticeDelivery::Queued) => {
                waiting.insert(tag.to_owned(), vec![fresh]);
            }
            Ok(NoticeDelivery::Woke) => {
                waiting.remove(tag);
            }
            // The error names the session, which is not for the log.
            Err(_) => {
                waiting.remove(tag);
                warn!("join warnings not delivered; trying again later");
                return false;
            }
        }
        true
    }
}

/// The sessions that queued the jobs of the pull requests at `urls`, each with
/// the numbers of its own. A job that asked for no notices has none.
fn sessions_of(urls: &[&str], jobs: &[MotherJob]) -> BTreeMap<String, BTreeSet<u64>> {
    let mut out: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    for job in jobs {
        let Some(pr) = job.pr_url.as_deref().and_then(PrRef::parse) else {
            continue;
        };
        let Some(annotation) = &job.nostromo else {
            continue;
        };
        if annotation.origin.kind != OriginKind::Focus
            || annotation.notify == Some(NotifyLevel::Off)
            || !urls.contains(&pr.url().as_str())
        {
            continue;
        }
        if let Some(tag) = &annotation.origin.focus_tag {
            out.entry(tag.clone()).or_default().insert(pr.number);
        }
    }
    out
}

fn render(warnings: &[New]) -> String {
    let mut out = format!("<nostromo-lambert-joins count=\"{}\"/>\n", warnings.len());
    for warning in warnings {
        out.push_str(&warning.line);
        out.push('\n');
    }
    out.push_str("Each is a warning about where pieces of the plan meet; it does not block.");
    out
}
