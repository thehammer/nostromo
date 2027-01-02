//! Tells the session that queued a job about a new join warning on its pull
//! request: once for each warning and session, in one message for all that are
//! new. Which warnings there are, and what each says, is `lambert-core`'s.
//!
//! The session is the one the daemon vouches for (`MotherJob.nostromo`), never
//! the one a job claims. A message is class [`LAMBERT_JOINS_KEY_PREFIX`]: while
//! one waits unwritten behind a busy turn the next replaces its text, which then
//! still says every waiting warning.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use lambert_core::engine::View;
use tracing::warn;

use super::notifier::{escape, NoticePort, Waiting};
use crate::data::pr_contents::{PrContents, Telling};
use crate::data::pr_states::{PrRef, PrStateCache, PrStatus};
use crate::ipc::session_manager::LAMBERT_JOINS_KEY_PREFIX;
use crate::mother::origin::{NotifyLevel, OriginKind};
use crate::mother::MotherJob;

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
    waiting: Waiting,
    sent: AtomicU64,
}

impl JoinNotices {
    pub fn new(port: Arc<dyn NoticePort>) -> Self {
        Self {
            port,
            waiting: Waiting::default(),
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
                if is_due(contents, &warning.key, &tag, now) {
                    new.entry(tag).or_default().push(New {
                        key: warning.key.clone(),
                        line: line_of(&numbers, &warning.line, &root),
                    });
                }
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
        let nth = self.sent.fetch_add(1, Ordering::SeqCst);
        let key = format!(
            "{LAMBERT_JOINS_KEY_PREFIX}{tag}#{}-{nth}",
            now.timestamp_millis()
        );
        let taken = self
            .waiting
            .deliver(&*self.port, tag, &key, render(warnings))
            .is_ok();
        if !taken {
            // The error names the session, which is not for the log.
            warn!("join warnings not delivered; trying again later");
        }
        taken
    }
}

/// Whether `session` is still to be told of the warning `key`. One that has
/// failed to be delivered for too long is given up on here.
fn is_due(contents: &PrContents, key: &str, session: &str, now: DateTime<Utc>) -> bool {
    match contents.telling(key, session) {
        Some(Telling::Done) => false,
        Some(Telling::Failing { since }) if now - since >= give_up_after() => {
            warn!("a join warning could not be delivered for a day; giving up");
            contents.set_telling(session, [key], |_| Telling::Done);
            false
        }
        _ => true,
    }
}

/// What a message says of one warning to a session, whose pull requests in it
/// are `numbers`.
fn line_of(numbers: &BTreeSet<u64>, warning: &str, root: &str) -> String {
    let numbers: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
    format!(
        "PR {}: {} Read it with lambert.joins {{ node_id: \"{}\" }}",
        numbers.join(", "),
        escape(warning),
        escape(root),
    )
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
