//! The frames the Stand-up tab receives. Everything here is already parsed,
//! validated, cleaned and linked by the daemon; the Mac only renders it.

use serde::{Deserialize, Serialize};

use super::day_facts::DerivedDay;

/// State of the stand-up reports folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderState {
    Loading,
    Ready,
    /// The folder does not exist, or is a symbolic link.
    NotSetUp,
    Error,
}

/// Why the folder could not be read (closed list; never a message).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// The folder or a file in it could not be read (permissions, I/O).
    Io,
    /// The source stopped unexpectedly.
    Internal,
}

/// What a day's file came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StandupOutcome {
    Ok,
    Failed,
    Skipped,
    Malformed,
    TooLarge,
    NewerVersion,
    /// Only the `.md` exists.
    MarkdownOnly,
}

/// Closed list of reasons a file is malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MalformedCode {
    InvalidJson,
    MissingField,
    WrongType,
    DateMismatch,
    DuplicateId,
    UnknownStatus,
    MixedSection,
    TooDeep,
    BadWindow,
    FieldTooLong,
    Unreadable,
}

/// `kind` of [`TodayState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodayKind {
    Ok,
    Failed,
    Skipped,
    /// Malformed, too large or from a newer generator.
    Unreadable,
    /// No `.json` for today.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodayState {
    pub kind: TodayKind,
    /// Item count when `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// Only when `kind` is `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived: Option<DerivedDay>,
    /// `10:00 am CT`, only for `upcoming` and `missed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_start_line: Option<String>,
}

/// One entry of [`StandupState::days`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaySummary {
    pub date: String,
    pub outcome: StandupOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_count: Option<usize>,
    pub has_json: bool,
    pub has_md: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandupState {
    pub folder: FolderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<ErrorClass>,
    /// The Central calendar date today.
    pub today: String,
    pub today_state: TodayState,
    /// Newest first, at most [`MAX_DAYS`].
    pub days: Vec<DaySummary>,
    /// Today's day if today's `.json` exists, else the newest `ok` day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<StandupDay>,
    /// The newest `ok` date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_good: Option<String>,
    /// The bare configured Jira host, so the Mac can allowlist link hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jira_host: Option<String>,
}

/// At most this many days are listed.
pub const MAX_DAYS: usize = 365;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandupDay {
    pub date: String,
    pub outcome: StandupOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub malformed_code: Option<MalformedCode>,
    pub has_md: bool,
    /// Absolute path, only when the `.md` exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md_path: Option<String>,
    /// Hash of the file's bytes: a rewrite changes it.
    pub digest: String,
    /// Present for `ok`, `skipped` and `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// `ok`, `skipped` or `failed`.
    pub status: String,
    /// Only a known reason; an unknown one is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_text: Option<String>,
    /// `generated 9:45 am CT`, or `generated 10:31 am CT, after the meeting started`.
    pub generated_line: String,
    pub late: bool,
    /// `Tue 12-1 10:00 am CT → Wed 12-2 10:00 am CT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_line: Option<String>,
    /// `Wed 12-2`.
    pub date_line: String,
    pub warnings: Vec<Warning>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    pub source: String,
    pub code: String,
    /// A fixed sentence per pair.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    /// The key path from the root: `key`, or `t:<title>` with no key, joined with `/`.
    pub path: String,
    pub level: u8,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub flags: Vec<String>,
    /// Every item below this section.
    pub count: usize,
    pub sections: Vec<Section>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub headline: String,
    pub flags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// `RM-1221 · Done`, or the PR labels joined with `, ` when there is no ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_line: Option<String>,
    pub related: Vec<RelatedTicket>,
    pub prs: Vec<PullRequest>,
    pub details: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelatedTicket {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub repo: String,
    pub number: u64,
    /// `<name>#<number>`.
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// One of `cause|fix|evidence|next|decision|question|note`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub text: String,
    pub children: Vec<Node>,
}
