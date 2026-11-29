//! Terminal follow on the event plane.
//!
//! What a followed terminal sends its follower (a delivery of output, a
//! notice that following started, paused or ended) used to be written
//! straight into the follower's session. It now goes through the hub, in a
//! lane of its own, so the plane sees everything an agent is told and one
//! engine decides when.
//!
//! The lane changes nothing about what follow does:
//!
//! * **When** is still the follow's own decision (`terminal::follow`: output
//!   settled, the flood pause, the hourly limit). The lane has no window, no
//!   cap and no loop guard, and is looked at the moment something is handed
//!   to it.
//! * **What** is the text follow built, byte for byte. Each hand-over is one
//!   entry of the terminal's log; entries that wait for the same turn are
//!   one message, in the order they were produced across terminals, joined
//!   and capped exactly as the session's queue did it
//!   (`session_manager::combine_injected`).
//! * **The switches** for job and PR notices do not apply: a focus follows a
//!   terminal because the operator invited it.
//!
//! Nothing of this lane is stored: a new daemon follows nothing.

use jonesy_core::{Content, Entry, EventItem, Facts, Policy, Trust};

use crate::ipc::session_manager::combine_injected;

/// The hub lane terminal follow is delivered in.
pub const TERMINAL_LANE: &str = "terminal";
/// Every subject of the lane starts with this (then the terminal's id).
pub const SUBJECT_PREFIX: &str = "terminal://";
/// The kind of every entry.
pub const OUTPUT_KIND: &str = "terminal.output";

/// The order entries were handed over in, across every terminal.
const SEQ: &str = "seq";

/// The lane's delivery rules: follow has already decided that now is the time.
pub fn policy() -> Policy {
    Policy {
        window_quiet_ms: 0,
        window_max_ms: 0,
        max_turns_per_hour: usize::MAX,
        chain_limit: u32::MAX,
        ..Policy::default()
    }
}

/// The subject of terminal `terminal_id`.
pub fn subject(terminal_id: &str) -> String {
    format!("{SUBJECT_PREFIX}{terminal_id}")
}

/// One hand-over (`text`, as follow built it) as the next entry of
/// `terminal_id`'s log. `seq` orders it among every hand-over.
pub fn item(terminal_id: &str, seq: u64, text: &str, now: i64) -> EventItem {
    let mut facts = Facts::new();
    facts.insert(SEQ.to_owned(), seq.into());
    EventItem {
        entries: vec![Entry {
            kind: OUTPUT_KIND.to_owned(),
            time_ms: now,
            facts,
            // Terminal output: anything on a screen could have been typed by
            // anyone. Follow has redacted, capped and fenced it already.
            content: Some(Content {
                trust: Trust::Untrusted,
                author: None,
                text: text.to_owned(),
            }),
        }],
        ..EventItem::new(subject(terminal_id))
    }
}

/// The message for `items` (the lane's): every entry's text in the order it
/// was handed over, whichever terminal it came from.
pub fn render_message(items: &[EventItem]) -> String {
    let mut parts: Vec<(u64, &str)> = items
        .iter()
        .flat_map(|item| &item.entries)
        .filter_map(|entry| {
            let seq = entry.facts.get(SEQ).and_then(|v| v.as_u64())?;
            Some((seq, entry.content.as_ref()?.text.as_str()))
        })
        .collect();
    parts.sort_by_key(|(seq, _)| *seq);
    let texts: Vec<String> = parts.into_iter().map(|(_, t)| t.to_owned()).collect();
    let omitted: u32 = items.iter().map(|i| i.entries_omitted).sum();
    combine_injected(&texts, omitted as usize)
}
