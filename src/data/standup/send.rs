//! Send to agent for a stand-up report item.
//!
//! The item id is `standup:<YYYY-MM-DD>:<escaped item id>`. Nothing about the
//! item comes from the client: the day is re-read from disk (the file is the
//! truth, and a replaced report may no longer hold the item) and the text is
//! rebuilt here. The agent is given it behind the same untrusted-data fence as
//! every other work item, which `create_focus` adds when it seeds the focus.

use super::standup_service;
use super::wire::{Item, Node, Section, StandupOutcome};
use crate::data::work::model::WorkError;
use crate::data::work::untrusted::{escape_id, one_line, unescape_id, MAX_LINE_CHARS};

/// Id prefix of a stand-up item in the Send to agent requests.
pub const ID_PREFIX: &str = "standup:";

/// Longest label, as for other items (sidebar width).
const MAX_LABEL_CHARS: usize = 32;

/// What Send to agent needs of a stand-up item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandupSubject {
    pub title: String,
    pub label: String,
    /// The item as plain text (unfenced; the focus or job fences it).
    pub material: String,
}

/// `standup:<date>:<escaped item id>`.
pub fn item_id(date: &str, item_id: &str) -> Option<String> {
    Some(format!("{ID_PREFIX}{date}:{}", escape_id(item_id)?))
}

/// The item `id` names, read fresh from disk. `unknown_item` for a malformed
/// id, a missing or unusable day, a missing item or no installed service.
pub async fn subject(id: &str) -> Result<StandupSubject, WorkError> {
    let unknown = || WorkError::new("unknown_item", "That item is no longer in Teri's list");
    let rest = id.strip_prefix(ID_PREFIX).ok_or_else(unknown)?;
    let (date, escaped) = rest.split_once(':').ok_or_else(unknown)?;
    let wanted = unescape_id(escaped);
    let service = standup_service().ok_or_else(unknown)?;
    let day = service.day(date).await.map_err(|_| unknown())?;
    if day.outcome != StandupOutcome::Ok {
        return Err(unknown());
    }
    let item = day
        .report
        .as_ref()
        .and_then(|r| find(&r.sections, &wanted))
        .ok_or_else(unknown)?;
    let title = one_line(&item.headline, MAX_LINE_CHARS);
    let label = match item.ticket.as_deref().filter(|t| !t.is_empty()) {
        Some(ticket) => one_line(ticket, MAX_LABEL_CHARS),
        None => one_line(&item.headline, MAX_LABEL_CHARS),
    };
    Ok(StandupSubject {
        title,
        label,
        material: item_plain_text(item),
    })
}

fn find<'a>(sections: &'a [Section], id: &str) -> Option<&'a Item> {
    sections.iter().find_map(|s| {
        s.items
            .iter()
            .find(|i| i.id == id)
            .or_else(|| find(&s.sections, id))
    })
}

/// The item as plain text, the one copy format (the Mac's Copy matches it):
///
/// 1. the headline, each flag in brackets after it;
/// 2. `ticket_line` (`RM-1221 · Done`, or the PR labels when there is no ticket);
/// 3. `Related: ` the related tickets, and `PRs: ` the PR labels when a ticket
///    took the line above;
/// 4. the details as `- ` bullets, two spaces per level, a label as `Cause: `.
pub fn item_plain_text(item: &Item) -> String {
    let mut headline = item.headline.clone();
    for flag in &item.flags {
        headline.push_str(&format!(" [{flag}]"));
    }
    let mut lines = vec![headline];
    if let Some(line) = item.ticket_line.as_deref().filter(|l| !l.is_empty()) {
        lines.push(line.to_owned());
    }
    if !item.related.is_empty() {
        let keys: Vec<&str> = item.related.iter().map(|r| r.key.as_str()).collect();
        lines.push(format!("Related: {}", keys.join(", ")));
    }
    if item.ticket.is_some() && !item.prs.is_empty() {
        let labels: Vec<&str> = item.prs.iter().map(|p| p.label.as_str()).collect();
        lines.push(format!("PRs: {}", labels.join(", ")));
    }
    push_nodes(&mut lines, &item.details, 0);
    lines.join("\n")
}

fn push_nodes(lines: &mut Vec<String>, nodes: &[Node], depth: usize) {
    for node in nodes {
        let indent = "  ".repeat(depth);
        let text = match node.label.as_deref() {
            Some(label) => format!("{}: {}", capitalised(label), node.text),
            None => node.text.clone(),
        };
        lines.push(format!("{indent}- {text}"));
        push_nodes(lines, &node.children, depth + 1);
    }
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}
