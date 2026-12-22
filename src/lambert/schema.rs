//! The node schema: what a node's front matter means once parsed.
//!
//! Parsing and validation live in [`super::validate`]; this module is only the
//! types. They derive `Serialize` because later slices emit nodes as JSON.

use chrono::{DateTime, FixedOffset, LocalResult, NaiveDate, TimeZone};
use chrono_tz::America::Chicago;
use serde::{Serialize, Serializer};
use std::cmp::Ordering;

/// Whether a node is a goal (has children) or a task (one unit of work).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Grain {
    Goal,
    Task,
}

/// Where a node is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Framing,
    Ready,
    Blocked,
    InProgress,
    Done,
    Abandoned,
}

impl Status {
    /// Every status, in the order error details list them.
    pub const ALL: [Status; 6] = [
        Status::Framing,
        Status::Ready,
        Status::Blocked,
        Status::InProgress,
        Status::Done,
        Status::Abandoned,
    ];

    /// The front-matter spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Framing => "framing",
            Status::Ready => "ready",
            Status::Blocked => "blocked",
            Status::InProgress => "in-progress",
            Status::Done => "done",
            Status::Abandoned => "abandoned",
        }
    }

    /// Done or abandoned: nothing more will happen to the node.
    pub fn is_closed(self) -> bool {
        matches!(self, Status::Done | Status::Abandoned)
    }
}

/// Root-node priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Priority {
    High,
    Medium,
    Low,
    Someday,
}

impl Priority {
    /// Sort rank: lower sorts first.
    pub fn rank(self) -> u8 {
        match self {
            Priority::High => 0,
            Priority::Medium => 1,
            Priority::Low => 2,
            Priority::Someday => 3,
        }
    }

    /// Rank for an optional priority: no priority sorts after `Someday`.
    pub fn rank_of(p: Option<Priority>) -> u8 {
        p.map_or(4, Priority::rank)
    }
}

/// How the framer treats open questions on this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FramerMode {
    StopAndAsk,
    PickAndRecord,
}

/// A date, or an instant with an offset. Ordered by instant; a date is its
/// Chicago midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stamp {
    Date(NaiveDate),
    At(DateTime<FixedOffset>),
}

impl Stamp {
    /// The instant this stamp denotes.
    pub fn instant(&self) -> DateTime<FixedOffset> {
        match self {
            Stamp::At(t) => *t,
            Stamp::Date(d) => {
                let midnight = d.and_hms_opt(0, 0, 0).expect("midnight exists");
                let local = match Chicago.from_local_datetime(&midnight) {
                    LocalResult::Single(t) => t,
                    LocalResult::Ambiguous(t, _) => t,
                    // Chicago never skips midnight, but stay total.
                    LocalResult::None => Chicago.from_utc_datetime(&midnight),
                };
                local.fixed_offset()
            }
        }
    }
}

impl PartialOrd for Stamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Stamp {
    fn cmp(&self, other: &Self) -> Ordering {
        self.instant().cmp(&other.instant())
    }
}

impl Serialize for Stamp {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Stamp::Date(d) => s.serialize_str(&d.format("%Y-%m-%d").to_string()),
            Stamp::At(t) => s.serialize_str(&t.to_rfc3339()),
        }
    }
}

/// One option offered by a [`Question`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuestionOption {
    pub label: String,
    pub summary: String,
}

/// A question the operator is asked (also used by the framer's escalation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Question {
    pub question_id: String,
    pub what: String,
    pub context: String,
    /// At least two.
    pub options: Vec<QuestionOption>,
    pub escalated_from: Option<String>,
    pub escalated_at: Option<Stamp>,
}

/// Why a node is blocked on the operator or a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum BlockedReason {
    Line(String),
    Question(Question),
}

/// Files and interfaces a task changes or relies on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Interfaces {
    pub changes: Vec<String>,
    pub uses: Vec<String>,
}

/// A recorded decision the framer made instead of asking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pick {
    pub question: String,
    pub chose: String,
    pub rejected: Vec<String>,
    pub reason: String,
    pub at: Stamp,
}

/// What a node commits to doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Approach {
    pub summary: String,
    pub commits_to: Vec<String>,
    pub touches: Vec<String>,
    pub interfaces: Option<Interfaces>,
    pub constraints_read: Vec<String>,
    pub committed_at: Option<Stamp>,
    pub pick_reason: Vec<Pick>,
}

/// How a recorded conflict was settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionKind {
    Reorder,
    Merge,
    ResolutionNode,
    Accept,
}

/// What a conflict was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    File,
    Interface,
    Semantic,
}

/// A recorded settlement of a conflict with another node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resolution {
    pub with: String,
    pub kind: ResolutionKind,
    pub conflict: ConflictKind,
    pub detail: String,
    pub at: Stamp,
    pub first: Option<String>,
    pub node: Option<String>,
    pub reason: Option<String>,
}

/// Where the framer created this node from. L1 reads it and never writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Lineage {
    pub session_id: String,
    pub event_index: u64,
    pub epoch: u32,
}

/// A parsed node.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Node {
    pub node_id: String,
    pub title: String,
    pub grain: Grain,
    pub status: Status,
    pub parent_id: Option<String>,
    pub after: Vec<String>,
    pub blocked_on: Vec<String>,
    pub blocked_reason: Option<BlockedReason>,
    pub approach: Option<Approach>,
    pub done_when: Option<String>,
    pub conflicts_with: Vec<String>,
    pub resolution: Vec<Resolution>,
    pub framer_mode: Option<FramerMode>,
    pub lineage: Option<Lineage>,
    pub superseded_by: Option<String>,
    pub mother_jobs: Vec<String>,
    pub prs: Vec<String>,
    pub plan_docs: Vec<String>,
    pub priority: Option<Priority>,
    pub tags: Vec<String>,
    pub created: NaiveDate,
    pub updated: NaiveDate,
}
