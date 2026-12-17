//! The curated Perri queue: which PRs need the operator, and which wait.
//!
//! One computation, in the daemon, that every surface reads (PRD
//! `curated-review-queue`).  This module holds the closed vocabulary that
//! travels on the wire; [`rules`] is the pure decision, [`dependabot`] reads a
//! dependabot PR's title and branch, and [`revision`] numbers the result.
//!
//! Every enum is closed, `snake_case` on the wire, and decodes a word it does
//! not know to `Unknown`, so an older client never fails on a newer daemon's
//! frame.  Unknown is **shown**: a client treats a row it cannot place as one
//! that needs the operator.

pub mod dependabot;
pub mod revision;
pub mod rules;

use serde::{Deserialize, Serialize};

/// Where a queue row sits.  `Deferred` and `Ignored` are produced only by the
/// manual states, not by the automatic rules in [`rules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueGroup {
    NeedsYou,
    BumpsReady,
    AwaitingAuthor,
    Held,
    Deferred,
    Ignored,
    CiNotReady,
    #[default]
    #[serde(other)]
    Unknown,
}

/// The one reason chip a row carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueReason {
    ReviewRequested,
    ReviewRequestedAgain,
    NewPr,
    AuthorReplied,
    NewCommits,
    ReviewDismissed,
    MentionedYou,
    ReadyAgain,
    BumpReady,
    WaitingChangesRequested,
    WaitingCommented,
    HeldRuleMajor,
    HeldRuleActions,
    HeldRuleOurCommits,
    HeldRuleUnknownUpdate,
    /// A held PR's target version differs from the one it was held at.
    NewTargetVersion,
    ChecksFailing,
    ChecksRunning,
    /// A fact the rules need could not be read: shown, never held or offered.
    FactsMissing,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Whether another human reviewed after the operator's last review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlsoReviewed {
    None,
    Reviewed,
    ChangesRequested,
    #[default]
    #[serde(other)]
    Unknown,
}

/// The operator's newest verdict on the PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MyVerdict {
    Approved,
    ChangesRequested,
    Commented,
    None,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateType {
    Patch,
    Minor,
    Major,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ecosystem {
    Npm,
    Actions,
    Composer,
    Other,
    #[default]
    #[serde(other)]
    Unknown,
}

/// What the daemon read about a dependabot PR.  `update_type` is absent for a
/// group update or a title it could not read; the rule treats that as major.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DependabotFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_type: Option<UpdateType>,
    #[serde(default)]
    pub ecosystem: Ecosystem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Safe to approve in one sweep: the row is in `bumps_ready`.
    #[serde(default)]
    pub batch_ready: bool,
    /// A commit by someone other than dependabot is on the branch.  Absent
    /// when unknown (not read, or more than 100 commits): the rule treats
    /// anything but a known `false` as "yes".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_foreign_commits: Option<bool>,
}

/// Rows per group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueueCounts {
    #[serde(default)]
    pub needs_you: u32,
    #[serde(default)]
    pub bumps_ready: u32,
    #[serde(default)]
    pub awaiting_author: u32,
    #[serde(default)]
    pub held: u32,
    #[serde(default)]
    pub deferred: u32,
    #[serde(default)]
    pub ignored: u32,
    #[serde(default)]
    pub ci_not_ready: u32,
}

impl QueueCounts {
    pub fn add(&mut self, group: QueueGroup) {
        let slot = match group {
            QueueGroup::NeedsYou | QueueGroup::Unknown => &mut self.needs_you,
            QueueGroup::BumpsReady => &mut self.bumps_ready,
            QueueGroup::AwaitingAuthor => &mut self.awaiting_author,
            QueueGroup::Held => &mut self.held,
            QueueGroup::Deferred => &mut self.deferred,
            QueueGroup::Ignored => &mut self.ignored,
            QueueGroup::CiNotReady => &mut self.ci_not_ready,
        };
        *slot += 1;
    }
}

/// The queue's counts and a revision that moves only when the curated result
/// does, so a surface can tell "same queue" from "changed" without diffing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueueCuration {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub counts: QueueCounts,
}

/// What [`rules::curate`] decided for one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Curated {
    pub group: QueueGroup,
    pub reason: QueueReason,
    pub also_reviewed: AlsoReviewed,
}
