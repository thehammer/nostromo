//! [`SessionNotifier`]: tells the operator's session that a framer run
//! finished.
//!
//! `lambert-core` renders no message and never reaches a session: it calls a
//! [`FrameNotifier`] with a [`RunNotice`] and records, but never fails on, an
//! error. This is the host's notifier. It writes one notice per finished run
//! to the session whose tag asked for the run, through a [`NoticePort`] (the
//! session manager's [`inject_notice`](SessionManager::inject_notice) in the
//! daemon, a fake in tests).
//!
//! A notice is class [`LAMBERT_FRAME_KEY_PREFIX`]: while one waits unwritten
//! behind a busy turn, the next replaces its text. So the notifier remembers
//! what it left waiting per session and hands the port a `merged` text that
//! still says every waiting run.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use lambert_core::framer::{FrameNotifier, RunNotice};
use tracing::debug;

use crate::ipc::session_manager::{NoticeDelivery, SessionManager, LAMBERT_FRAME_KEY_PREFIX};

/// The most notices kept in one merged text. Older ones fall off first.
const MAX_WAITING: usize = 20;

/// How a notice reaches a session: the shape of
/// [`SessionManager::inject_notice`].
pub trait NoticePort: Send + Sync {
    /// Hand `tag` the notice `key`: `merged` replaces a waiting notice of the
    /// same class, `fresh` is written (or queued) when none waits. Fails when
    /// the session is unknown or not alive.
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery>;
}

/// The session manager as a [`NoticePort`]. Holds it weakly: the notifier
/// never keeps the manager alive.
pub struct ManagerNoticePort(Weak<Mutex<SessionManager>>);

impl ManagerNoticePort {
    pub fn new(sessions: &Arc<Mutex<SessionManager>>) -> Self {
        Self(Arc::downgrade(sessions))
    }
}

impl NoticePort for ManagerNoticePort {
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery> {
        let sessions = self
            .0
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("session manager gone"))?;
        // `inject_notice` is synchronous and does no waiting of its own, so
        // the lock is held only for the call.
        let mut mgr = sessions.lock().unwrap_or_else(|e| e.into_inner());
        mgr.inject_notice(tag, key, merged, fresh)
    }
}

/// Writes one session notice per finished frame run.
pub struct SessionNotifier {
    port: Arc<dyn NoticePort>,
    /// Per session tag: the notices left waiting (oldest first), as the
    /// message each was written as.
    waiting: Mutex<HashMap<String, Vec<String>>>,
}

impl SessionNotifier {
    pub fn new(port: Arc<dyn NoticePort>) -> Self {
        Self {
            port,
            waiting: Mutex::new(HashMap::new()),
        }
    }
}

impl FrameNotifier for SessionNotifier {
    fn run_finished(&self, tag: Option<&str>, notice: RunNotice) -> Result<(), String> {
        let Some(tag) = tag.filter(|t| !t.is_empty()) else {
            debug!(run_id = %notice.run_id, "frame run finished with no session to tell");
            return Ok(());
        };
        let key = format!("{LAMBERT_FRAME_KEY_PREFIX}{tag}#{}", notice.run_id);
        let fresh = render(&notice);

        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = waiting.get(tag).cloned().unwrap_or_default();
        all.push(fresh.clone());
        let skip = all.len().saturating_sub(MAX_WAITING);
        all.drain(..skip);
        let merged = all.join("\n");

        match self.port.deliver(tag, &key, &merged, &fresh) {
            // Still waiting, now with this one folded in.
            Ok(NoticeDelivery::Replaced) => {
                waiting.insert(tag.to_owned(), all);
            }
            // Left waiting behind a turn: only this one is.
            Ok(NoticeDelivery::Queued) => {
                waiting.insert(tag.to_owned(), vec![fresh]);
            }
            // Written to an idle session: nothing waits.
            Ok(NoticeDelivery::Woke) => {
                waiting.remove(tag);
            }
            Err(e) => {
                waiting.remove(tag);
                debug!(error = %e, "frame run notice not delivered");
            }
        }
        Ok(())
    }
}

/// The message for one finished run: an element carrying the facts, then a
/// line saying how to read the result.
fn render(notice: &RunNotice) -> String {
    let state = serde_json::to_value(notice.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let run_id = escape(&notice.run_id);
    let node_id = escape(&notice.node_id);
    format!(
        "<nostromo-lambert-frame run_id=\"{run_id}\" node_id=\"{node_id}\" state=\"{}\" \
         questions=\"{}\"/>\n\
         Read it with lambert.get {{ node_id: \"{node_id}\", include_context: true }}",
        escape(&state),
        notice.questions,
    )
}

/// `s` safe inside a double-quoted attribute or a line of text: markup
/// characters escaped, control characters (a newline could forge a line)
/// replaced by a space.
pub(super) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}
