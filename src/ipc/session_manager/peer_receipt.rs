//! What the daemon keeps of a peer message a hosted session received: facts
//! only, never its text.
//!
//! Claude Code's own transport carries a message from one session to another;
//! the daemon is not on that path. It hears the message on the receiving
//! session's stdout and reduces the raw line, here, to a [`PeerReceipt`]: who
//! sent it (a focus, by the kernel-verified pid of the sender's process, and
//! only if the daemon spawned that process), how long it was, how long its
//! hop chain was, and whether it began a turn. The receipt type has no field
//! that can hold text, a name, a socket or a session id.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

/// The longest hop chain the CLI keeps; a reported chain is capped to it.
const MAX_HOPS: usize = 32;

/// Facts about one peer message a hosted session received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerReceipt {
    /// The focus that sent it: `Some` only when the verified sender pid is a
    /// running child this daemon spawned. `None` is outside.
    pub from: Option<String>,
    /// The CLI's message id, when it is exactly a uuid.
    pub msg_id: Option<String>,
    /// UTF-8 length of the line's message text, wrapper included.
    pub bytes: u64,
    /// Length of the hop chain the sender reported (display only).
    pub hops: u8,
    /// The session was not mid-turn when the message arrived.
    pub began_turn: bool,
}

#[derive(Default)]
struct BookInner {
    observing: AtomicBool,
    pids: Mutex<HashMap<u32, String>>,
}

/// The pids of the `claude` children this daemon runs, by focus tag, and
/// whether peer observation is on. Cheap to clone.
#[derive(Clone, Default)]
pub struct PeerBook {
    inner: Arc<BookInner>,
}

impl PeerBook {
    pub fn record(&self, pid: u32, tag: &str) {
        self.pids().insert(pid, tag.to_owned());
    }

    /// Forget `pid`, only if it still names `tag`.
    pub fn forget(&self, pid: u32, tag: &str) {
        let mut pids = self.pids();
        if pids.get(&pid).is_some_and(|t| t == tag) {
            pids.remove(&pid);
        }
    }

    pub fn tag_of(&self, pid: u32) -> Option<String> {
        self.pids().get(&pid).cloned()
    }

    pub fn observing(&self) -> bool {
        self.inner.observing.load(Ordering::Relaxed)
    }

    pub fn set_observing(&self) {
        self.inner.observing.store(true, Ordering::Relaxed);
    }

    fn pids(&self) -> std::sync::MutexGuard<'_, HashMap<u32, String>> {
        self.inner.pids.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The receipt for the raw stream line `line`, or `None` when it is not a
/// message from another session (a hand-back or an in-process subagent's
/// message is not). Reads only the verified pid, the message id, the length
/// of the hop chain and the length of the message text.
pub(super) fn receipt_of(line: &str, began_turn: bool, book: &PeerBook) -> Option<PeerReceipt> {
    let value: Value = serde_json::from_str(line).ok()?;
    let origin = value
        .get("origin")
        .or_else(|| value.get("attachment").and_then(|a| a.get("origin")))?;
    if origin.get("kind").and_then(Value::as_str) != Some("peer") {
        return None;
    }
    if origin.get("handback").is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
        || origin.get("senderTaskId").is_some_and(|v| !v.is_null())
    {
        return None;
    }
    let from = origin
        .get("verifiedPeerPid")
        .and_then(Value::as_i64)
        .filter(|pid| (1..=i64::from(i32::MAX)).contains(pid))
        .and_then(|pid| book.tag_of(pid as u32));
    let msg_id = origin
        .get("msg_id")
        .and_then(Value::as_str)
        .filter(|id| is_uuid(id))
        .map(str::to_owned);
    let hops = ["fullHopChain", "hopChain"]
        .iter()
        .find_map(|key| origin.get(*key).and_then(Value::as_array))
        .map_or(0, |chain| chain.len().min(MAX_HOPS)) as u8;
    Some(PeerReceipt {
        from,
        msg_id,
        bytes: message_len(&value) as u64,
        hops,
        began_turn,
    })
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// UTF-8 length of the message text of a user line (a string, or the text
/// parts of a content array), or of a queued-command attachment's prompt.
fn message_len(value: &Value) -> usize {
    let text_len = |v: &Value| -> usize {
        match v {
            Value::String(s) => s.len(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .map(str::len)
                .sum(),
            _ => 0,
        }
    };
    if let Some(content) = value.get("message").and_then(|m| m.get("content")) {
        return text_len(content);
    }
    value
        .get("attachment")
        .and_then(|a| a.get("prompt"))
        .map_or(0, text_len)
}
