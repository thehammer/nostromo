//! The report file contract (`docs/standup-reports.md`): a pure parser from a
//! file's bytes to a [`StandupDay`].
//!
//! The file is untrusted. Every string is cleaned (control and bidi characters
//! removed, line breaks flattened where the contract says), checked against
//! its limit (never truncated), and nothing is interpreted as markup or URL.
//! The only links are built here from structured fields. A malformed day is
//! never partially rendered.

use std::collections::HashSet;

use chrono::{DateTime, FixedOffset, NaiveDate};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::central;
use super::wire::{
    Item, MalformedCode, Node, PullRequest, RelatedTicket, Report, Section, StandupDay,
    StandupOutcome, Warning,
};
use crate::data::work::untrusted::{one_line, sanitize_block};

/// Largest file read; a bigger one is `too_large`.
pub const MAX_FILE_BYTES: usize = 512 * 1024;
pub const MAX_ITEMS: usize = 200;
pub const MAX_SECTIONS: usize = 80;
pub const MAX_SECTION_LEVELS: u8 = 3;
const MAX_DETAIL_NODES: usize = 60;
const MAX_DETAIL_LEVELS: usize = 4;
const MAX_LIST: usize = 20;
const MAX_WARNINGS: usize = 20;
/// The largest PR number kept; an entry with a bigger one (or 0) is dropped.
pub const MAX_PR_NUMBER: u64 = 99_999_999;

/// Every flag code a report may carry, with the short name shown to the
/// operator and used in copied text. The one table: the Mac and the copy
/// format take their names from here (see `docs/standup-reports.md`). A code
/// not in it is dropped by the parser, so it never reaches a copy.
pub const FLAG_DISPLAY_NAMES: [(&str, &str); 6] = [
    ("needs_ticket", "Needs a ticket"),
    ("changes_requested", "Changes requested"),
    ("multi_pr_series", "Series"),
    ("security_sensitive", "Security"),
    ("phi_sensitive_change", "PHI-sensitive change"),
    ("touches_my_ticket", "Your ticket"),
];

/// The display name of a flag code; `None` for a code outside the closed set.
pub fn flag_display_name(code: &str) -> Option<&'static str> {
    FLAG_DISPLAY_NAMES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, name)| *name)
}

const KNOWN_LABELS: [&str; 7] = [
    "cause", "fix", "evidence", "next", "decision", "question", "note",
];
const FAILED_REASONS: [&str; 6] = [
    "calendar_unavailable",
    "source_unavailable",
    "timeout",
    "budget_exceeded",
    "phi_check_failed",
    "internal",
];
const SKIPPED_REASONS: [&str; 1] = ["manual"];

/// What the parser needs besides the bytes.
#[derive(Debug, Clone, Default)]
pub struct ParseCtx {
    /// The bare Jira host; with none, tickets carry no link.
    pub jira_host: Option<String>,
    /// A `.md` exists for the day.
    pub has_md: bool,
    /// Its absolute path, when it exists.
    pub md_path: Option<String>,
}

/// Why a file is not rendered.
enum Reject {
    Malformed(MalformedCode),
    TooLarge,
    NewerVersion,
}

impl From<MalformedCode> for Reject {
    fn from(code: MalformedCode) -> Self {
        Reject::Malformed(code)
    }
}

type Check<T> = Result<T, Reject>;

/// Parse the file named `name_date`. `bytes` is what was read, at most
/// [`MAX_FILE_BYTES`] + 1 bytes: one more than the limit means too large.
pub fn parse(name_date: NaiveDate, bytes: &[u8], ctx: &ParseCtx) -> StandupDay {
    let day = |outcome, malformed_code, report| StandupDay {
        date: name_date.to_string(),
        outcome,
        malformed_code,
        has_md: ctx.has_md,
        md_path: ctx.md_path.clone(),
        digest: digest(bytes),
        report,
    };
    if bytes.len() > MAX_FILE_BYTES {
        return day(StandupOutcome::TooLarge, None, None);
    }
    match validate(name_date, bytes, ctx) {
        Ok(report) => {
            let outcome = match report.status.as_str() {
                "ok" => StandupOutcome::Ok,
                "skipped" => StandupOutcome::Skipped,
                _ => StandupOutcome::Failed,
            };
            day(outcome, None, Some(report))
        }
        Err(Reject::Malformed(code)) => day(StandupOutcome::Malformed, Some(code), None),
        Err(Reject::TooLarge) => day(StandupOutcome::TooLarge, None, None),
        Err(Reject::NewerVersion) => day(StandupOutcome::NewerVersion, None, None),
    }
}

/// A day whose file could not be read.
pub fn unreadable(date: NaiveDate, ctx: &ParseCtx) -> StandupDay {
    StandupDay {
        date: date.to_string(),
        outcome: StandupOutcome::Malformed,
        malformed_code: Some(MalformedCode::Unreadable),
        has_md: ctx.has_md,
        md_path: ctx.md_path.clone(),
        digest: String::new(),
        report: None,
    }
}

/// A day with only a `.md`.
pub fn markdown_only(date: NaiveDate, ctx: &ParseCtx) -> StandupDay {
    StandupDay {
        date: date.to_string(),
        outcome: StandupOutcome::MarkdownOnly,
        malformed_code: None,
        has_md: true,
        md_path: ctx.md_path.clone(),
        digest: String::new(),
        report: None,
    }
}

/// Every item in an `ok` day.
pub fn item_count(day: &StandupDay) -> Option<usize> {
    (day.outcome == StandupOutcome::Ok)
        .then_some(day.report.as_ref())
        .flatten()
        .map(|r| r.sections.iter().map(|s| s.count).sum())
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn validate(name_date: NaiveDate, bytes: &[u8], ctx: &ParseCtx) -> Check<Report> {
    let root: Value =
        serde_json::from_slice(bytes).map_err(|_| Reject::from(MalformedCode::InvalidJson))?;
    let root = root.as_object().ok_or(MalformedCode::WrongType)?;

    match required(root, "schema_version")? {
        Value::Number(n) => match n.as_u64() {
            Some(1) => {}
            Some(v) if v > 1 => return Err(Reject::NewerVersion),
            _ => return Err(MalformedCode::WrongType.into()),
        },
        _ => return Err(MalformedCode::WrongType.into()),
    }

    let report_date = required_str(root, "report_date")?;
    let parsed = (report_date.len() == 10)
        .then(|| NaiveDate::parse_from_str(report_date, "%Y-%m-%d").ok())
        .flatten()
        .ok_or(MalformedCode::WrongType)?;
    if parsed != name_date {
        return Err(MalformedCode::DateMismatch.into());
    }

    let status = required_str(root, "status")?;
    if !matches!(status, "ok" | "skipped" | "failed") {
        return Err(MalformedCode::UnknownStatus.into());
    }

    let reason = match optional(root, "reason") {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(MalformedCode::WrongType.into()),
    };
    let known: &[&str] = match status {
        "skipped" => &SKIPPED_REASONS,
        "failed" => &FAILED_REASONS,
        _ => &[],
    };
    let reason = reason.filter(|r| known.contains(r)).map(str::to_string);
    let reason_text = optional_line(root, "reason_text", 200)?;

    let generated_at = timestamp(required(root, "generated_at")?)?;
    let window = match optional(root, "window") {
        Some(v) => Some(window(v)?),
        None if status == "ok" => return Err(MalformedCode::MissingField.into()),
        None => None,
    };
    let warnings = warnings(root)?;

    let sections = if status == "ok" {
        let list = required(root, "sections")?
            .as_array()
            .ok_or(MalformedCode::WrongType)?;
        let mut walker = Walker::new(ctx);
        let sections = walker.sections(list, "", 1)?;
        prune(sections)
    } else {
        Vec::new()
    };

    let late = window.as_ref().is_some_and(|(_, end)| generated_at >= *end);
    let mut generated_line = format!("generated {}", central::time_line(&generated_at));
    if late {
        generated_line.push_str(", after the meeting started");
    }
    Ok(Report {
        status: status.to_string(),
        reason,
        reason_text,
        generated_line,
        late,
        window_line: window
            .as_ref()
            .map(|(start, end)| central::window_line(start, end)),
        date_line: central::date_line(name_date),
        warnings,
        sections,
    })
}

fn optional<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    obj.get(key).filter(|v| !v.is_null())
}

fn required<'a>(obj: &'a Map<String, Value>, key: &str) -> Check<&'a Value> {
    optional(obj, key).ok_or_else(|| MalformedCode::MissingField.into())
}

fn required_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Check<&'a str> {
    required(obj, key)?
        .as_str()
        .ok_or_else(|| MalformedCode::WrongType.into())
}

/// A one-line string of at most `max` characters (after cleaning).
fn line(raw: &str, max: usize) -> Check<String> {
    let text = one_line(raw, usize::MAX);
    if text.chars().count() > max {
        return Err(MalformedCode::FieldTooLong.into());
    }
    Ok(text)
}

fn optional_line(obj: &Map<String, Value>, key: &str, max: usize) -> Check<Option<String>> {
    match optional(obj, key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(line(s, max)?).filter(|t| !t.is_empty())),
        Some(_) => Err(MalformedCode::WrongType.into()),
    }
}

/// A required one-line string of 1 to `max` characters.
fn required_line(obj: &Map<String, Value>, key: &str, max: usize) -> Check<String> {
    let text = line(required_str(obj, key)?, max)?;
    if text.is_empty() {
        return Err(MalformedCode::MissingField.into());
    }
    Ok(text)
}

fn timestamp(v: &Value) -> Check<DateTime<FixedOffset>> {
    v.as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .ok_or_else(|| MalformedCode::WrongType.into())
}

fn window(v: &Value) -> Check<(DateTime<FixedOffset>, DateTime<FixedOffset>)> {
    let obj = v.as_object().ok_or(MalformedCode::WrongType)?;
    let start = timestamp(required(obj, "start")?)?;
    let end = timestamp(required(obj, "end")?)?;
    if start >= end {
        return Err(MalformedCode::BadWindow.into());
    }
    Ok((start, end))
}

fn warnings(root: &Map<String, Value>) -> Check<Vec<Warning>> {
    let Some(v) = optional(root, "warnings") else {
        return Ok(Vec::new());
    };
    let list = v.as_array().ok_or(MalformedCode::WrongType)?;
    Ok(list
        .iter()
        .take(MAX_WARNINGS)
        .map(|w| {
            let field = |k: &str| w.get(k).and_then(Value::as_str).unwrap_or("");
            warning(field("source"), field("code"))
        })
        .collect())
}

fn warning(source: &str, code: &str) -> Warning {
    let source = Some(source).filter(|s| ["calendar", "jira", "github", "mother"].contains(s));
    let code = Some(code).filter(|c| ["unavailable", "partial"].contains(c));
    let text = match (source, code) {
        (Some("github"), Some("unavailable")) => "GitHub could not be read; PRs may be missing.",
        (Some("github"), Some("partial")) => {
            "GitHub was only partly read; some PRs may be missing."
        }
        (Some("jira"), Some("unavailable")) => "Jira could not be read; tickets may be missing.",
        (Some("jira"), Some("partial")) => {
            "Jira was only partly read; some tickets may be missing."
        }
        (Some("calendar"), Some("unavailable")) => "The calendar could not be read.",
        (Some("calendar"), Some("partial")) => "The calendar was only partly read.",
        (Some("mother"), Some("unavailable")) => {
            "Mother could not be read; background work may be missing."
        }
        (Some("mother"), Some("partial")) => {
            "Mother was only partly read; some background work may be missing."
        }
        _ => "A source could not be read",
    };
    Warning {
        source: source.unwrap_or("unknown").to_string(),
        code: code.unwrap_or("unknown").to_string(),
        text: text.to_string(),
    }
}

/// Hide sections with nothing below them and no summary.
fn prune(sections: Vec<Section>) -> Vec<Section> {
    sections
        .into_iter()
        .map(|mut s| {
            s.sections = prune(std::mem::take(&mut s.sections));
            s
        })
        .filter(|s| s.count > 0 || s.summary.is_some())
        .collect()
}

struct Walker<'a> {
    ctx: &'a ParseCtx,
    ids: HashSet<String>,
    sections: usize,
    items: usize,
}

impl<'a> Walker<'a> {
    fn new(ctx: &'a ParseCtx) -> Self {
        Walker {
            ctx,
            ids: HashSet::new(),
            sections: 0,
            items: 0,
        }
    }

    fn sections(&mut self, list: &[Value], parent_path: &str, level: u8) -> Check<Vec<Section>> {
        let mut out = Vec::with_capacity(list.len());
        let mut siblings = HashSet::new();
        for v in list {
            let section = self.section(v, parent_path, level, &mut siblings)?;
            out.push(section);
        }
        Ok(out)
    }

    fn section(
        &mut self,
        v: &Value,
        parent_path: &str,
        level: u8,
        siblings: &mut HashSet<String>,
    ) -> Check<Section> {
        if level > MAX_SECTION_LEVELS {
            return Err(MalformedCode::TooDeep.into());
        }
        self.sections += 1;
        if self.sections > MAX_SECTIONS {
            return Err(Reject::TooLarge);
        }
        let obj = v.as_object().ok_or(MalformedCode::WrongType)?;
        let title = required_line(obj, "title", 120)?;
        let key = optional_line(obj, "key", 100)?;
        let summary = optional_line(obj, "summary", 200)?;
        let flags = flags(obj)?;
        // `/` joins path segments, so it (and `%`, its escape) is escaped: two
        // different sections never share a path.
        let segment = key
            .unwrap_or_else(|| format!("t:{title}"))
            .replace('%', "%25")
            .replace('/', "%2F");
        if !siblings.insert(segment.clone()) {
            return Err(MalformedCode::DuplicateId.into());
        }
        let path = if parent_path.is_empty() {
            segment
        } else {
            format!("{parent_path}/{segment}")
        };

        let sub = list_field(obj, "sections")?;
        let items = list_field(obj, "items")?;
        if !sub.is_empty() && !items.is_empty() {
            return Err(MalformedCode::MixedSection.into());
        }
        let sections = self.sections(sub, &path, level + 1)?;
        let mut parsed = Vec::with_capacity(items.len());
        for v in items {
            parsed.push(self.item(v)?);
        }
        let count = parsed.len() + sections.iter().map(|s| s.count).sum::<usize>();
        Ok(Section {
            path,
            level,
            title,
            summary,
            flags,
            count,
            sections,
            items: parsed,
        })
    }

    fn item(&mut self, v: &Value) -> Check<Item> {
        self.items += 1;
        if self.items > MAX_ITEMS {
            return Err(Reject::TooLarge);
        }
        let obj = v.as_object().ok_or(MalformedCode::WrongType)?;
        let id = required_line(obj, "id", 64)?;
        if !self.ids.insert(id.clone()) {
            return Err(MalformedCode::DuplicateId.into());
        }
        let headline = required_line(obj, "headline", 280)?;
        let status = optional_line(obj, "status", 40)?;
        let flags = flags(obj)?;

        let ticket = optional(obj, "ticket")
            .and_then(Value::as_str)
            .filter(|t| valid_ticket(t))
            .map(str::to_string);
        let related = tickets(obj)?;
        let prs = pull_requests(obj)?;
        let mut budget = MAX_DETAIL_NODES;
        let details = match optional(obj, "details") {
            None => Vec::new(),
            Some(Value::Array(list)) => nodes(list, 1, &mut budget)?,
            Some(_) => return Err(MalformedCode::WrongType.into()),
        };

        let link = |key: &str| {
            self.ctx
                .jira_host
                .as_ref()
                .map(|host| format!("https://{host}/browse/{key}"))
        };
        let ticket_line = match &ticket {
            Some(t) => Some(match &status {
                Some(s) => format!("{t} · {s}"),
                None => t.clone(),
            }),
            None if !prs.is_empty() => Some(
                prs.iter()
                    .map(|p| p.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            None => None,
        };
        Ok(Item {
            id,
            headline,
            flags,
            ticket_url: ticket.as_deref().and_then(link),
            ticket,
            status,
            ticket_line,
            related: related
                .into_iter()
                .map(|key| RelatedTicket {
                    url: link(&key),
                    key,
                })
                .collect(),
            prs,
            details,
        })
    }
}

fn list_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Check<&'a [Value]> {
    match optional(obj, key) {
        None => Ok(&[]),
        Some(Value::Array(list)) => Ok(list),
        Some(_) => Err(MalformedCode::WrongType.into()),
    }
}

/// The known flags among a section's or item's `flags`, in order, once each.
fn flags(obj: &Map<String, Value>) -> Check<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for v in list_field(obj, "flags")? {
        if let Some(f) = v.as_str().filter(|f| flag_display_name(f).is_some()) {
            if !out.iter().any(|o| o == f) {
                out.push(f.to_string());
            }
        }
    }
    Ok(out)
}

/// `^[A-Z][A-Z0-9]{1,9}-[1-9][0-9]{0,6}$`.
fn valid_ticket(s: &str) -> bool {
    let Some((project, number)) = s.split_once('-') else {
        return false;
    };
    let mut chars = project.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && (2..=10).contains(&project.len())
        && project
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && (1..=7).contains(&number.len())
        && number.starts_with(|c: char| ('1'..='9').contains(&c))
        && number.chars().all(|c| c.is_ascii_digit())
}

fn tickets(obj: &Map<String, Value>) -> Check<Vec<String>> {
    Ok(list_field(obj, "related_tickets")?
        .iter()
        .filter_map(Value::as_str)
        .filter(|t| valid_ticket(t))
        .take(MAX_LIST)
        .map(str::to_string)
        .collect())
}

/// `[A-Za-z0-9_.-]{1,100}`, and not `.` or `..`.
fn valid_repo_part(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn pull_requests(obj: &Map<String, Value>) -> Check<Vec<PullRequest>> {
    Ok(list_field(obj, "prs")?
        .iter()
        .filter_map(|v| {
            let repo = v.get("repo")?.as_str()?;
            let number = v
                .get("number")?
                .as_u64()
                .filter(|n| (1..=MAX_PR_NUMBER).contains(n))?;
            let (owner, name) = repo.split_once('/')?;
            (valid_repo_part(owner) && valid_repo_part(name)).then(|| PullRequest {
                url: format!("https://github.com/{repo}/pull/{number}"),
                label: format!("{name}#{number}"),
                repo: repo.to_string(),
                number,
            })
        })
        .take(MAX_LIST)
        .collect())
}

/// Detail text: line endings normalised, control and bidi characters removed,
/// newlines kept, at most 1,000 characters.
fn block(raw: &str) -> Check<String> {
    let text = sanitize_block(raw);
    if text.chars().count() > 1_000 {
        return Err(MalformedCode::FieldTooLong.into());
    }
    Ok(text)
}

fn nodes(list: &[Value], level: usize, budget: &mut usize) -> Check<Vec<Node>> {
    let mut out = Vec::with_capacity(list.len());
    for v in list {
        if level > MAX_DETAIL_LEVELS {
            return Err(MalformedCode::TooDeep.into());
        }
        if *budget == 0 {
            return Err(MalformedCode::FieldTooLong.into());
        }
        *budget -= 1;
        out.push(match v {
            Value::String(s) => Node {
                label: None,
                text: block(s)?,
                children: Vec::new(),
            },
            Value::Object(obj) => Node {
                label: optional(obj, "label")
                    .and_then(Value::as_str)
                    .filter(|l| KNOWN_LABELS.contains(l))
                    .map(str::to_string),
                text: block(required_str(obj, "text")?)?,
                children: nodes(list_field(obj, "children")?, level + 1, budget)?,
            },
            _ => return Err(MalformedCode::WrongType.into()),
        });
    }
    Ok(out)
}
