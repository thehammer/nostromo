//! The curated Perri queue: which PRs need the operator, and which wait.
//!
//! One computation, in the daemon, that every surface reads (PRD
//! `curated-review-queue`).  This module holds the closed vocabulary that
//! travels on the wire; [`rules`] is the pure decision, [`dependabot`] reads a
//! dependabot PR's title and branch, and [`revision`] numbers the result.
//!
//! The manual states (defer, ignore, hold, and "show in Needs you") live in
//! [`store`], are checked by [`validate`], changed through [`handle`], logged
//! in [`audit`] and timed by [`clock`]; [`import`] reads Perri's old ignore
//! file once.
//!
//! Every enum is closed, `snake_case` on the wire, and decodes a word it does
//! not know to `Unknown`, so an older client never fails on a newer daemon's
//! frame.  Unknown is **shown**: a client treats a row it cannot place as one
//! that needs the operator.

pub mod audit;
pub mod clock;
pub mod dependabot;
pub mod handle;
pub mod import;
pub mod revision;
pub mod rules;
pub mod store;
pub mod validate;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Where a queue row sits.  `Deferred` and `Ignored` are produced only by the
/// manual states, not by the automatic rules in [`rules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueGroup {
    NeedsYou,
    BumpsReady,
    AwaitingAuthor,
    /// Approved at the current head, and the author only replied since: a
    /// quiet group derived by rule on every poll (never a manual state).
    ApprovedReplies,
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
    /// Held by a person or Perri (the row's `hidden` says who and why).
    ManualHold,
    /// Deferred by a person or Perri.
    ManualDefer,
    /// Ignored by a person or Perri.
    ManualIgnore,
    /// Waiting on the author, but shown in Needs you by hand for this head.
    ShownByHand,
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
    pub approved_replies: u32,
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
            QueueGroup::ApprovedReplies => &mut self.approved_replies,
            QueueGroup::Held => &mut self.held,
            QueueGroup::Deferred => &mut self.deferred,
            QueueGroup::Ignored => &mut self.ignored,
            QueueGroup::CiNotReady => &mut self.ci_not_ready,
        };
        *slot += 1;
    }
}

/// Where this Mac's manual states live (see `docs/perri-queue.md`, "Several
/// Macs").  Closed: a word this build does not know decodes to `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreMode {
    /// This daemon keeps the states (the primary, or a daemon with no uplink).
    #[default]
    Home,
    /// A personal satellite: it mirrors the primary's set and forwards writes.
    Replica,
    /// A work satellite: no manual states at all.
    Off,
    #[serde(other)]
    Unknown,
}

impl StoreMode {
    /// The default, left off the wire.
    pub fn is_home(&self) -> bool {
        *self == StoreMode::Home
    }

    /// The mode for a daemon: a satellite mirrors (personal) or has no manual
    /// states (work); anything else keeps them.
    pub fn for_daemon(satellite_egress: Option<crate::ipc::devices::Egress>) -> Self {
        match satellite_egress {
            None => StoreMode::Home,
            Some(crate::ipc::devices::Egress::Personal) => StoreMode::Replica,
            Some(crate::ipc::devices::Egress::Work) => StoreMode::Off,
        }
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
    /// "Imported n holds from Perri's notes", for 24 hours after the one-time
    /// import of the ignore file.  Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_notice: Option<ImportNotice>,
    /// Where the manual states live, so the Mac hides write actions on a work
    /// Mac and words an error on a replica.  A closed word, kept on the work
    /// egress.
    #[serde(default, skip_serializing_if = "StoreMode::is_home")]
    pub store: StoreMode,
    /// Whether the states this Mac applies are the primary's current set.  A
    /// closed word; `live` (the default) is left off the wire.
    #[serde(default, skip_serializing_if = "MirrorState::is_live")]
    pub mirror: MirrorState,
}

/// Whether a replica's copy of the primary's states can be trusted.  Only a
/// replica is ever `stale`: it has not received the set yet, or it lost the
/// uplink for longer than the grace period and dropped the copy, so every row
/// shows with no manual state until the primary sends its set again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MirrorState {
    /// The states are the primary's current set (or this Mac keeps them).
    #[default]
    Live,
    /// The states are out of date: none are applied.
    Stale,
    /// A word this build does not know.  Treat it as `stale`.
    #[serde(other)]
    Unknown,
}

impl MirrorState {
    /// The default, left off the wire.
    pub fn is_live(&self) -> bool {
        *self == MirrorState::Live
    }
}

/// How many lines of Perri's ignore file became live states, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportNotice {
    pub imported: u32,
    pub at: DateTime<Utc>,
}

/// A manual state on one PR.  One PR has at most one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualState {
    /// Someone else has it, or later.
    Deferred,
    /// Not the operator's to review.
    Ignored,
    /// Parked on purpose; survives rebases.
    Held,
    /// "Show in Needs you" on a row waiting on its author: the automatic
    /// `awaiting_author` is suppressed until the head changes.
    ShownByHand,
    /// A word this build does not know (a newer daemon's store or frame).
    #[default]
    #[serde(other)]
    Unknown,
}

impl ManualState {
    /// The wire word.
    pub fn word(self) -> &'static str {
        match self {
            ManualState::Deferred => "deferred",
            ManualState::Ignored => "ignored",
            ManualState::Held => "held",
            ManualState::ShownByHand => "shown_by_hand",
            ManualState::Unknown => "unknown",
        }
    }
}

/// Who set a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetByKind {
    /// The operator, from the Mac app (or, later, a device).
    Operator,
    /// Perri's session, over MCP.
    Perri,
    /// The daemon's own rule (the dependabot hold).
    Rule,
    /// The one-time import of Perri's ignore file.
    Import,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Who set a state: the kind, and a label (the Mac's or device's name for the
/// operator, the focus tag for Perri, empty for a rule and the import).  It
/// records who, it does not prove who.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SetBy {
    pub kind: SetByKind,
    #[serde(default)]
    pub label: String,
    /// The satellite a write came through, when the operator's Mac that took
    /// it is not the one that keeps the states (set by the primary, from the
    /// uplink's own record; never read from a frame).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

impl SetBy {
    pub fn operator(label: &str) -> Self {
        SetBy {
            kind: SetByKind::Operator,
            label: label.to_owned(),
            via: None,
        }
    }

    pub fn perri(tag: &str) -> Self {
        SetBy {
            kind: SetByKind::Perri,
            label: tag.to_owned(),
            via: None,
        }
    }

    pub fn rule() -> Self {
        SetBy {
            kind: SetByKind::Rule,
            label: String::new(),
            via: None,
        }
    }

    /// The same author, reached through satellite `host`.
    pub fn via(mut self, host: &str) -> Self {
        self.via = Some(host.to_owned());
        self
    }

    pub fn import() -> Self {
        SetBy {
            kind: SetByKind::Import,
            label: String::new(),
            via: None,
        }
    }
}

/// What brings a hidden row back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resurface {
    NewHead,
    Until,
    Rerequested,
    TargetVersion,
    AuthorActivity,
    ChecksGreen,
    #[default]
    #[serde(other)]
    Unknown,
}

/// What [`rules::curate`] decided for one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Curated {
    pub group: QueueGroup,
    pub reason: QueueReason,
    pub also_reviewed: AlsoReviewed,
}
