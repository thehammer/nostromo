//! Send to agent for a stand-up report item.
//!
//! The item id is `standup:<YYYY-MM-DD>:<escaped item id>`. Nothing about the
//! item comes from the client: the day is re-read from disk (the file is the
//! truth, and a replaced report may no longer hold the item) and the text is
//! rebuilt here. The agent is given it behind the same untrusted-data fence as
//! every other work item, which `create_focus` adds when it seeds the focus.

use super::contract::flag_display_name;
use super::standup_service;
use super::wire::{Item, Node, Section, StandupDay, StandupOutcome};
use crate::data::work::model::WorkError;
use crate::data::work::untrusted::{escape_id, one_line, unescape_id, MAX_LINE_CHARS};

/// Id prefix of a stand-up item in the Send to agent requests.
pub const ID_PREFIX: &str = "standup:";

/// Longest label, as for other items (sidebar width).
const MAX_LABEL_CHARS: usize = 32;

/// What Send to agent needs of a stand-up item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandupSubject {
    /// The canonical id of the item found on disk (not the client's spelling).
    pub id: String,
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
    let unknown = || WorkError::new("unknown_item", "That item is no longer in the report");
    let rest = id.strip_prefix(ID_PREFIX).ok_or_else(unknown)?;
    let (date, escaped) = rest.split_once(':').ok_or_else(unknown)?;
    let wanted = unescape_id(escaped);
    let service = standup_service().ok_or_else(unknown)?;
    let day = service.day(date).await.map_err(|_| unknown())?;
    subject_in(&day, date, &wanted).ok_or_else(unknown)
}

/// The sendable subject for item `wanted` of `day`, if `day` is an `ok`
/// report that holds it. The status check is a second guard: the parser
/// already drops the sections of any other day.
pub(crate) fn subject_in(day: &StandupDay, date: &str, wanted: &str) -> Option<StandupSubject> {
    if day.outcome != StandupOutcome::Ok {
        return None;
    }
    let item = day
        .report
        .as_ref()
        .and_then(|r| find(&r.sections, wanted))?;
    let id = item_id(date, &item.id)?;
    let title = one_line(&item.headline, MAX_LINE_CHARS);
    let label = match item.ticket.as_deref().filter(|t| !t.is_empty()) {
        Some(ticket) => one_line(ticket, MAX_LABEL_CHARS),
        None => one_line(&item.headline, MAX_LABEL_CHARS),
    };
    Some(StandupSubject {
        id,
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
    // The parser keeps only known codes; an unknown one is omitted, as the
    // PRD says an unknown flag is ignored.
    for name in item.flags.iter().filter_map(|f| flag_display_name(f)) {
        headline.push_str(&format!(" [{name}]"));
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
        // A detail keeps its line breaks; every continuation line, a blank one
        // too, is indented to the bullet's text (two columns past the `- `),
        // so it stays inside the bullet.
        let mut parts = text.split('\n');
        lines.push(format!("{indent}- {}", parts.next().unwrap_or_default()));
        for part in parts {
            lines.push(format!("{indent}  {part}"));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::standup::wire::{Report, StandupDay};

    fn item(id: &str) -> Item {
        Item {
            id: id.into(),
            headline: "Synthetic: sendable.".into(),
            flags: vec![],
            ticket: None,
            ticket_url: None,
            status: None,
            ticket_line: None,
            related: vec![],
            prs: vec![],
            details: vec![],
        }
    }

    /// A day with `outcome` that carries one item, `it-1`, in a report.
    fn day(outcome: StandupOutcome) -> StandupDay {
        StandupDay {
            date: "2026-12-02".into(),
            outcome,
            malformed_code: None,
            has_md: false,
            md_path: None,
            digest: "d".into(),
            report: Some(Report {
                status: "ok".into(),
                reason: None,
                reason_text: None,
                generated_line: "generated 9:45 am CT".into(),
                late: false,
                window_line: None,
                date_line: "Wed 12-2".into(),
                warnings: vec![],
                sections: vec![Section {
                    path: "s".into(),
                    level: 1,
                    title: "S".into(),
                    summary: None,
                    flags: vec![],
                    count: 1,
                    sections: vec![],
                    items: vec![item("it-1")],
                }],
            }),
        }
    }

    #[test]
    fn an_ok_day_yields_the_item_as_a_subject_with_its_canonical_id() {
        let s = subject_in(&day(StandupOutcome::Ok), "2026-12-02", "it-1").expect("sendable");
        assert_eq!(s.id, "standup:2026-12-02:it-1");
        assert_eq!(s.title, "Synthetic: sendable.");
        assert!(s.material.starts_with("Synthetic: sendable."));
    }

    #[test]
    fn a_day_that_is_not_ok_yields_no_subject_even_when_it_carries_the_item() {
        for outcome in [
            StandupOutcome::Skipped,
            StandupOutcome::Failed,
            StandupOutcome::Malformed,
            StandupOutcome::TooLarge,
            StandupOutcome::NewerVersion,
            StandupOutcome::MarkdownOnly,
        ] {
            assert_eq!(
                subject_in(&day(outcome), "2026-12-02", "it-1"),
                None,
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn an_item_the_day_does_not_hold_yields_no_subject() {
        assert_eq!(
            subject_in(&day(StandupOutcome::Ok), "2026-12-02", "nope"),
            None
        );
    }
}
