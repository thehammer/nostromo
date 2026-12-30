//! Perri's review decisions as **data the daemon holds** (`docs/perri-decisions.md`).
//!
//! Perri (the hidden run session [`PERRI_RUN_TAG`], from job 2) drafts a review
//! for a PR in her queue and proposes it with `perri.propose_decision`; the
//! decision waits here until someone answers it from the Mac (or, from job 4, a
//! device). The daemon then posts exactly the review that answer implies, once
//! ([`post`]).
//!
//! This module holds the record, the two mapping functions every surface uses
//! ([`answers_offered`] and [`review_for`]), auto mode's decision-level rules
//! ([`auto_answer`]) and the validation helpers. The store is [`store`], the
//! posting engine [`post`], the digest of what is posted [`digest`].
//!
//! Every enum here is `snake_case` with a `#[serde(other)] Unknown`, so an
//! older reader decodes a newer value. Nothing in this module logs.

pub mod device;
pub mod digest;
pub mod post;
pub mod store;

pub use digest::review_digest;
pub use post::{AutoGate, Engine, NeverArmed, PostEvent, PostTrigger};
pub use store::{AnswerResult, AutoAnswerResult, DecisionStore, DeviceAnswer, DeviceAnswerResult};

use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::data::authored_prs::snapshot::valid_repo;
use crate::data::authored_prs::verdicts::is_full_sha;
use crate::data::perri_queue::CiState;

/// The MCP `pty_id` of the hidden Perri run session (it lives with the run,
/// [`crate::perri_run`]). The only caller `perri.propose_decision` accepts.
pub use crate::perri_run::PERRI_RUN_TAG;

/// The longest reasoning kept, in characters, after `plain_text`.
pub const MAX_REASONING: usize = 280;
/// The longest review body, in bytes.
pub const MAX_BODY_BYTES: usize = 16 * 1024;
/// The most inline comments one review carries.
pub const MAX_COMMENTS: usize = 30;
/// The longest inline-comment path, in characters.
pub const MAX_PATH: usize = 300;
/// The longest inline-comment body, in bytes.
pub const MAX_COMMENT_BYTES: usize = 4 * 1024;
/// The highest finding count.
pub const MAX_COUNT: u8 = 99;
/// The fewest and the most members of a batch.
pub const MIN_BATCH: usize = 2;
pub const MAX_BATCH: usize = 10;
/// A PR title on a card, in characters.
pub const MAX_TITLE: usize = 200;
/// A PR author on a card, in characters.
pub const MAX_AUTHOR: usize = 64;

macro_rules! wire_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $var:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vm])* $var,)+
            /// A value this build does not know (a newer writer's).
            #[serde(other)]
            Unknown,
        }

        impl $name {
            /// Every known value (not `Unknown`).
            pub const ALL: &'static [$name] = &[$($name::$var),+];

            /// The wire word: a closed code, safe to log.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$var => $s,)+
                    $name::Unknown => "unknown",
                }
            }

            /// The value for a wire word; `None` for anything else.
            pub fn parse(s: &str) -> Option<$name> {
                match s {
                    $($s => Some($name::$var),)+
                    _ => None,
                }
            }
        }
    };
}
/// Auto mode ([`crate::perri_auto`]) declares its closed words the same way.
pub(crate) use wire_enum;

wire_enum!(
    /// One PR, or a batch of 2..=10 PRs answered together.
    DecisionKind { Single => "single", Batch => "batch" }
);

wire_enum!(
    /// What Perri recommends.
    Recommendation {
        Approve => "approve",
        RequestChanges => "request_changes",
        Comment => "comment",
        Discuss => "discuss",
        Skip => "skip",
    }
);

wire_enum!(
    /// Perri's own confidence in her recommendation (a required argument).
    Confidence { High => "high", Medium => "medium", Low => "low" }
);

wire_enum!(
    /// The review event a draft (and a posted review) carries. A pure COMMENT
    /// review is not a decision (decision P2).
    ReviewEvent { Approve => "approve", RequestChanges => "request_changes" }
);

wire_enum!(
    /// The side of the diff an inline comment is on.
    Side { Left => "left", Right => "right" }
);

wire_enum!(
    /// Where a decision is.
    DecisionState {
        Open => "open",
        Posting => "posting",
        Posted => "posted",
        NotPosted => "not_posted",
        Left => "left",
        Stale => "stale",
        AnsweredOnGithub => "answered_on_github",
    }
);

wire_enum!(
    /// Who answered.
    AnsweredByKind { Mac => "mac", Device => "device", Github => "github", Auto => "auto" }
);

wire_enum!(
    /// An answer to a decision.
    Answer { Approve => "approve", RequestChanges => "request_changes", Leave => "leave" }
);

wire_enum!(
    /// Why auto mode did not post a decision (it stays answerable by a person).
    ///
    /// `repo_not_allowed`, `rate_limit` and `work_host` are kept so an older
    /// record or peer still decodes. **Nothing produces them**: auto mode has no
    /// repository allow-list, no posts-per-hour cap, and runs on a work-egress
    /// Mac (`docs/perri-auto-mode.md`).
    AutoSkip {
        OwnPr => "own_pr",
        /// Never produced.
        RepoNotAllowed => "repo_not_allowed",
        Recommendation => "recommendation",
        LowConfidence => "low_confidence",
        ChecksIncomplete => "checks_incomplete",
        CommandsDenied => "commands_denied",
        SecretInDraft => "secret_in_draft",
        BatchMember => "batch_member",
        CiNotGreen => "ci_not_green",
        TurnedOff => "turned_off",
        /// Never produced.
        RateLimit => "rate_limit",
        /// Never produced.
        WorkHost => "work_host",
        IdentityChanged => "identity_changed",
        AlreadyReviewed => "already_reviewed",
        /// What would be posted holds a mention, a link, an image or HTML.
        UnsafeText => "unsafe_text",
        /// A PR's author is not an owner, member or collaborator (nor
        /// dependabot), or GitHub would not say.
        AuthorNotTrusted => "author_not_trusted",
    }
);

wire_enum!(
    /// Why an answered decision was not posted.
    ///
    /// `turned_off` and `ci_not_green` end a **batch** that auto mode had
    /// already partly posted (a decision with nothing posted goes back to
    /// `open` instead); they are additions to the wire the plan listed.
    NotPosted {
        HeadMoved => "head_moved",
        PrClosed => "pr_closed",
        OwnPr => "own_pr",
        AnchorGone => "anchor_gone",
        GithubUnreachable => "github_unreachable",
        GithubRefused => "github_refused",
        RateLimited => "rate_limited",
        OutcomeUnknown => "outcome_unknown",
        TurnedOff => "turned_off",
        CiNotGreen => "ci_not_green",
        IdentityChanged => "identity_changed",
    }
);

wire_enum!(
    /// Why a decision went stale (kept while `state = stale`).
    StaleReason { HeadMoved => "head_moved", LeftQueue => "left_queue" }
);

wire_enum!(
    /// What a batch is.
    BatchLabel {
        DependencyBumps => "dependency_bumps",
        TrivialChanges => "trivial_changes",
        CleanPrs => "clean_prs",
    }
);

wire_enum!(
    /// What happened to one member of a batch.
    PrResult {
        Posted => "posted",
        AnsweredOnGithub => "answered_on_github",
        HeadMoved => "head_moved",
        PrClosed => "pr_closed",
        OwnPr => "own_pr",
        AnchorGone => "anchor_gone",
        GithubUnreachable => "github_unreachable",
        GithubRefused => "github_refused",
        RateLimited => "rate_limited",
        OutcomeUnknown => "outcome_unknown",
        TurnedOff => "turned_off",
        CiNotGreen => "ci_not_green",
        IdentityChanged => "identity_changed",
    }
);

impl From<NotPosted> for PrResult {
    fn from(r: NotPosted) -> PrResult {
        match r {
            NotPosted::HeadMoved => PrResult::HeadMoved,
            NotPosted::PrClosed => PrResult::PrClosed,
            NotPosted::OwnPr => PrResult::OwnPr,
            NotPosted::AnchorGone => PrResult::AnchorGone,
            NotPosted::GithubUnreachable => PrResult::GithubUnreachable,
            NotPosted::GithubRefused => PrResult::GithubRefused,
            NotPosted::RateLimited => PrResult::RateLimited,
            NotPosted::OutcomeUnknown => PrResult::OutcomeUnknown,
            NotPosted::TurnedOff => PrResult::TurnedOff,
            NotPosted::CiNotGreen => PrResult::CiNotGreen,
            NotPosted::IdentityChanged => PrResult::IdentityChanged,
            NotPosted::Unknown => PrResult::Unknown,
        }
    }
}

/// One PR of a decision, filled by the **daemon** from its queue snapshot and
/// a live read, never from Perri's arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionPr {
    /// `owner/name`, lowercased.
    pub repo: String,
    pub number: u64,
    /// 40 lowercase hex, verified live at propose time.
    pub head_sha: String,
    /// From the queue item, plain text, at most [`MAX_TITLE`] characters.
    pub title: String,
    /// From the queue item, at most [`MAX_AUTHOR`] characters.
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_lines: Option<u64>,
    #[serde(default)]
    pub ci: CiState,
    /// The repo is PHI-protected on this Mac (after `phi_repos_exempt`).
    #[serde(default)]
    pub protected: bool,
}

/// The review Perri drafted. Stored raw: it is what will be posted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDraft {
    pub event: ReviewEvent,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub comments: Vec<InlineComment>,
}

/// One inline comment of a draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineComment {
    pub path: String,
    pub line: u32,
    pub side: Side,
    pub body: String,
}

/// How many findings of each weight the review has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FindingCounts {
    #[serde(default)]
    pub blocking: u8,
    #[serde(default)]
    pub minor: u8,
    #[serde(default)]
    pub nit: u8,
}

/// Who answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnsweredBy {
    pub kind: AnsweredByKind,
    /// The Mac's host name, the device's name, or this host's name for
    /// `github` and `auto`.
    pub name: String,
}

/// Who answered a decision, with what, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    pub by: AnsweredBy,
    pub answer: Answer,
    pub at: DateTime<Utc>,
    /// Auto only: the standing permission (job 7a) it was posted under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
}

/// What posting did.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PostOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<NotPosted>,
    /// GitHub review ids posted, one per posted PR.
    #[serde(default)]
    pub review_ids: Vec<u64>,
    /// `review_digest` of each posted review, in the order of `review_ids`.
    #[serde(default)]
    pub posted_digests: Vec<String>,
    /// Batch only: each member's number and result, in order.
    #[serde(default)]
    pub per_pr: Vec<(u64, PrResult)>,
}

/// The decision record (THE LOCAL WIRE in the plan; `docs/perri-decisions.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerriDecision {
    /// 22 characters of base64url (16 random bytes); never reused.
    pub id: String,
    /// 22 characters of base64url; new whenever the decision is (re)offered.
    pub nonce: String,
    /// When it became answerable (or was re-offered), in wall-clock ms.
    pub offered_at_ms: i64,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub kind: DecisionKind,
    pub prs: Vec<DecisionPr>,
    pub recommendation: Recommendation,
    pub confidence: Confidence,
    #[serde(default)]
    pub checks_incomplete: bool,
    #[serde(default)]
    pub denied_commands: u32,
    #[serde(default)]
    pub draft_secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_skip: Option<AutoSkip>,
    #[serde(default)]
    pub counts: FindingCounts,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub reasoning_redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<ReviewDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_label: Option<BatchLabel>,
    pub state: DecisionState,
    /// Why it went stale, while `state = stale`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<StaleReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<Answered>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<PostOutcome>,
    /// When it reached an ended state (`posted`, `not_posted`, `stale`,
    /// `answered_on_github`): the 24-hour list window and the 7-day prune count
    /// from it. An addition to the wire the plan listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
}

impl DecisionState {
    /// No answer or transition will ever move it again (pruned after 7 days).
    pub fn is_ended(self) -> bool {
        matches!(
            self,
            DecisionState::Posted
                | DecisionState::NotPosted
                | DecisionState::Stale
                | DecisionState::AnsweredOnGithub
        )
    }
}

/// A decision as the operator app is sent it (`perri_decisions`): the record
/// without its `nonce` (that is for job 4's device projection), with the
/// answers it offers now. The draft's full text is included: the Mac at this
/// desk shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerriDecisionWire {
    pub id: String,
    pub offered_at_ms: i64,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub kind: DecisionKind,
    pub prs: Vec<DecisionPr>,
    pub recommendation: Recommendation,
    pub confidence: Confidence,
    #[serde(default)]
    pub checks_incomplete: bool,
    #[serde(default)]
    pub denied_commands: u32,
    #[serde(default)]
    pub draft_secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_skip: Option<AutoSkip>,
    #[serde(default)]
    pub counts: FindingCounts,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub reasoning_redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<ReviewDraft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_label: Option<BatchLabel>,
    pub state: DecisionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<StaleReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<Answered>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<PostOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// [`answers_offered`] now.
    #[serde(default)]
    pub answers: Vec<Answer>,
}

impl From<&PerriDecision> for PerriDecisionWire {
    fn from(d: &PerriDecision) -> Self {
        PerriDecisionWire {
            id: d.id.clone(),
            offered_at_ms: d.offered_at_ms,
            created_at: d.created_at,
            run_id: d.run_id.clone(),
            kind: d.kind,
            prs: d.prs.clone(),
            recommendation: d.recommendation,
            confidence: d.confidence,
            checks_incomplete: d.checks_incomplete,
            denied_commands: d.denied_commands,
            draft_secret: d.draft_secret,
            auto_skip: d.auto_skip,
            counts: d.counts,
            reasoning: d.reasoning.clone(),
            reasoning_redacted: d.reasoning_redacted,
            draft: d.draft.clone(),
            batch_label: d.batch_label,
            state: d.state,
            stale_reason: d.stale_reason,
            answered: d.answered.clone(),
            outcome: d.outcome.clone(),
            ended_at: d.ended_at,
            answers: answers_offered(d),
        }
    }
}

/// A review as it is posted to GitHub: what [`review_for`] gives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostedReview {
    pub event: ReviewEvent,
    pub body: String,
    pub comments: Vec<InlineComment>,
}

impl PostedReview {
    /// An approval with an empty body and no comments.
    pub fn bare_approval() -> PostedReview {
        PostedReview {
            event: ReviewEvent::Approve,
            body: String::new(),
            comments: Vec::new(),
        }
    }

    fn from_draft(d: &ReviewDraft) -> PostedReview {
        PostedReview {
            event: d.event,
            body: d.body.clone(),
            comments: d.comments.clone(),
        }
    }
}

// ── the mapping (decision P2) ─────────────────────────────────────────────────

/// The answers the table offers for this kind and recommendation, whatever the
/// state.
fn table_answers(d: &PerriDecision) -> &'static [Answer] {
    use Answer::*;
    match (d.kind, d.recommendation) {
        (DecisionKind::Batch, Recommendation::Approve) => &[Approve, Leave],
        (DecisionKind::Single, Recommendation::Approve | Recommendation::Comment) => {
            &[Approve, Leave]
        }
        (DecisionKind::Single, Recommendation::RequestChanges) => &[RequestChanges, Approve, Leave],
        (DecisionKind::Single, Recommendation::Discuss) => &[Leave],
        _ => &[],
    }
}

/// The answers a decision offers now: the mapping table's, while it is `open`;
/// those minus `leave` while it is `left` (answerable at the Mac only); none in
/// any other state. Every surface uses this.
pub fn answers_offered(d: &PerriDecision) -> Vec<Answer> {
    let table = table_answers(d);
    match d.state {
        DecisionState::Open => table.to_vec(),
        DecisionState::Left => table
            .iter()
            .copied()
            .filter(|a| *a != Answer::Leave)
            .collect(),
        _ => Vec::new(),
    }
}

/// The review an answer posts, from the mapping table; `None` for `leave` and
/// for an answer the table does not offer. Approve on a request-changes
/// recommendation is a bare approval; a batch member always gets one. Nothing
/// else ever composes a review.
pub fn review_for(d: &PerriDecision, answer: Answer) -> Option<PostedReview> {
    if !table_answers(d).contains(&answer) {
        return None;
    }
    match (answer, d.kind, d.recommendation) {
        (Answer::Approve, DecisionKind::Batch, Recommendation::Approve)
        | (Answer::Approve, DecisionKind::Single, Recommendation::RequestChanges) => {
            Some(PostedReview::bare_approval())
        }
        (
            Answer::Approve,
            DecisionKind::Single,
            Recommendation::Approve | Recommendation::Comment,
        ) => d
            .draft
            .as_ref()
            .filter(|dr| dr.event == ReviewEvent::Approve)
            .map(PostedReview::from_draft),
        (Answer::RequestChanges, DecisionKind::Single, Recommendation::RequestChanges) => d
            .draft
            .as_ref()
            .filter(|dr| dr.event == ReviewEvent::RequestChanges)
            .map(PostedReview::from_draft),
        _ => None,
    }
}

/// Auto mode's decision-level rules (A4/A5), in order; the first failure is the
/// skip reason. `Ok` is the **recommended** answer: auto mode posts exactly
/// `review_for(d, that answer)`. A decision that is not `open` is not
/// considered (`Err(Recommendation)`, which the caller ignores). Host rules
/// (repo allowlist, switches, rate limit) are job 7a's.
pub fn auto_answer(d: &PerriDecision) -> Result<Answer, AutoSkip> {
    if d.state != DecisionState::Open {
        return Err(AutoSkip::Recommendation);
    }
    let answer = match (d.kind, d.recommendation) {
        (DecisionKind::Batch, Recommendation::Approve) => Answer::Approve,
        (DecisionKind::Single, Recommendation::Approve | Recommendation::Comment) => {
            Answer::Approve
        }
        (DecisionKind::Single, Recommendation::RequestChanges) => Answer::RequestChanges,
        _ => return Err(AutoSkip::Recommendation),
    };
    if d.confidence != Confidence::High {
        return Err(AutoSkip::LowConfidence);
    }
    if d.checks_incomplete {
        return Err(AutoSkip::ChecksIncomplete);
    }
    if d.denied_commands != 0 {
        return Err(AutoSkip::CommandsDenied);
    }
    if d.draft_secret {
        return Err(AutoSkip::SecretInDraft);
    }
    Ok(answer)
}

// ── validation helpers ────────────────────────────────────────────────────────

/// A relative path of at most [`MAX_PATH`] characters: no leading `/`, no `..`
/// segment, no empty segment, no control or invisible character.
pub fn valid_comment_path(p: &str) -> bool {
    !p.is_empty()
        && p.chars().count() <= MAX_PATH
        && !p.starts_with('/')
        && !p.chars().any(crate::data::work::untrusted::is_invisible)
        && p.split('/').all(|seg| !seg.is_empty() && seg != "..")
}

/// Text with no control character but newline, carriage return and tab, and
/// no invisible, format or blank-rendering character (bidi overrides,
/// zero-width characters, fillers, variation selectors, tags: the work
/// sources' `is_invisible` list, joiners and emoji selectors included), so
/// what the Mac shows is what readers of the posted review see.
pub fn visible_text(s: &str) -> bool {
    s.chars()
        .all(|c| matches!(c, '\n' | '\r' | '\t') || !crate::data::work::untrusted::is_invisible(c))
}

/// A draft's caps: a known event, a body of at most 16 KiB, at most 30
/// comments, each with a valid path, a line of at least 1, a known side and a
/// body of at most 4 KiB, all of it [`visible_text`]. The error is a fixed
/// text.
pub fn validate_draft(d: &ReviewDraft) -> Result<(), &'static str> {
    if d.event == ReviewEvent::Unknown {
        return Err("review.event must be approve or request_changes");
    }
    if d.body.len() > MAX_BODY_BYTES {
        return Err("review.body is longer than 16 KiB");
    }
    if !visible_text(&d.body) || d.comments.iter().any(|c| !visible_text(&c.body)) {
        return Err("review text must not hold control or invisible characters");
    }
    if d.comments.len() > MAX_COMMENTS {
        return Err("review has more than 30 comments");
    }
    for c in &d.comments {
        if !valid_comment_path(&c.path) {
            return Err("a comment path must be relative, without '..', at most 300 characters");
        }
        if c.line == 0 {
            return Err("a comment line must be at least 1");
        }
        if c.side == Side::Unknown {
            return Err("a comment side must be left or right");
        }
        if c.body.len() > MAX_COMMENT_BYTES {
            return Err("a comment body is longer than 4 KiB");
        }
    }
    Ok(())
}

/// The mapping table's rules for a proposal (decision P2). The error is a fixed
/// text naming the rule.
pub fn check_mapping(
    kind: DecisionKind,
    recommendation: Recommendation,
    draft: Option<&ReviewDraft>,
) -> Result<(), &'static str> {
    match (kind, recommendation) {
        (DecisionKind::Batch, Recommendation::Approve) => match draft {
            None => Ok(()),
            Some(_) => Err("a batch takes no review: every member gets a bare approval"),
        },
        (DecisionKind::Batch, _) => Err("a batch's recommendation must be approve"),
        (DecisionKind::Single, Recommendation::Approve) => match draft {
            Some(d) if d.event == ReviewEvent::Approve => Ok(()),
            Some(_) => Err("an approve recommendation needs review.event = approve"),
            None => Err("an approve recommendation needs a review"),
        },
        (DecisionKind::Single, Recommendation::Comment) => match draft {
            Some(d)
                if d.event == ReviewEvent::Approve
                    && (!d.body.trim().is_empty() || !d.comments.is_empty()) =>
            {
                Ok(())
            }
            Some(d) if d.event != ReviewEvent::Approve => {
                Err("a comment recommendation needs review.event = approve")
            }
            _ => Err("a comment recommendation needs a non-empty body or at least one comment"),
        },
        (DecisionKind::Single, Recommendation::RequestChanges) => match draft {
            Some(d) if d.event == ReviewEvent::RequestChanges && !d.body.trim().is_empty() => {
                Ok(())
            }
            Some(d) if d.event != ReviewEvent::RequestChanges => {
                Err("a request_changes recommendation needs review.event = request_changes")
            }
            _ => Err("a request_changes recommendation needs a non-empty body"),
        },
        (DecisionKind::Single, Recommendation::Discuss | Recommendation::Skip) => match draft {
            None => Ok(()),
            Some(_) => Err("discuss and skip take no review"),
        },
        _ => Err("unknown kind or recommendation"),
    }
}

/// A 22-character base64url id: 16 random bytes.
pub fn random_id() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Is `s` shaped like [`random_id`]'s output?
pub fn valid_id(s: &str) -> bool {
    s.len() == 22
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_pr(p: &DecisionPr) -> bool {
    valid_repo(&p.repo)
        && p.repo == p.repo.to_ascii_lowercase()
        && p.number > 0
        && is_full_sha(&p.head_sha)
        && p.title.chars().count() <= MAX_TITLE
        && p.author.chars().count() <= MAX_AUTHOR
}

/// Does a record (read back from the file, which is not trusted) hold
/// together? The same rules a new one is held to.
pub fn is_valid_record(d: &PerriDecision) -> bool {
    let members_ok = match d.kind {
        DecisionKind::Single => d.prs.len() == 1 && d.batch_label.is_none(),
        DecisionKind::Batch => {
            (MIN_BATCH..=MAX_BATCH).contains(&d.prs.len())
                && d.batch_label.is_some_and(|l| l != BatchLabel::Unknown)
        }
        DecisionKind::Unknown => false,
    };
    members_ok
        && valid_id(&d.id)
        && valid_id(&d.nonce)
        && d.prs.iter().all(valid_pr)
        && d.recommendation != Recommendation::Unknown
        && d.confidence != Confidence::Unknown
        && d.state != DecisionState::Unknown
        && d.counts.blocking <= MAX_COUNT
        && d.counts.minor <= MAX_COUNT
        && d.counts.nit <= MAX_COUNT
        && d.reasoning.chars().count() <= MAX_REASONING
        && d.draft.as_ref().is_none_or(|dr| validate_draft(dr).is_ok())
        && check_mapping(d.kind, d.recommendation, d.draft.as_ref()).is_ok()
}

/// The first eight hex digits of a head, for logs.
pub(crate) fn short(head: &str) -> &str {
    head.get(..8).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_wire_word_round_trips_through_serde_and_as_str() {
        fn check<T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug + Copy>(
            all: &[T],
            word: impl Fn(T) -> &'static str,
        ) {
            for v in all {
                let s = serde_json::to_value(v).unwrap();
                assert_eq!(s, serde_json::Value::String(word(*v).to_string()));
                assert_eq!(serde_json::from_value::<T>(s).unwrap(), *v);
            }
        }
        check(DecisionKind::ALL, DecisionKind::as_str);
        check(Recommendation::ALL, Recommendation::as_str);
        check(Confidence::ALL, Confidence::as_str);
        check(ReviewEvent::ALL, ReviewEvent::as_str);
        check(Side::ALL, Side::as_str);
        check(DecisionState::ALL, DecisionState::as_str);
        check(AnsweredByKind::ALL, AnsweredByKind::as_str);
        check(Answer::ALL, Answer::as_str);
        check(AutoSkip::ALL, AutoSkip::as_str);
        check(NotPosted::ALL, NotPosted::as_str);
        check(StaleReason::ALL, StaleReason::as_str);
        check(BatchLabel::ALL, BatchLabel::as_str);
        check(PrResult::ALL, PrResult::as_str);
        assert_eq!(
            serde_json::from_str::<Answer>("\"maybe_later\"").unwrap(),
            Answer::Unknown
        );
    }

    #[test]
    fn a_random_id_is_22_base64url_characters_and_never_repeats() {
        let a = random_id();
        let b = random_id();
        assert!(valid_id(&a) && valid_id(&b));
        assert_ne!(a, b);
    }

    #[test]
    fn review_text_keeps_newlines_and_tabs_but_no_hidden_characters() {
        assert!(visible_text("line one\n\tline two\r\n- ünïcode ✓ ⚠ 🙂"));
        for bad in [
            "a\u{202E}b",
            "a\u{200B}b",
            "a\u{0007}b",
            "a\u{FEFF}",
            "a\u{E0100}",
            "a\u{FE01}",
            "a\u{3164}",
            "a\u{034F}",
            "a\u{2800}",
            "a\u{E0041}",
            "a\u{200D}b",
            "a\u{FE0F}",
        ] {
            assert!(!visible_text(bad), "{bad:?}");
        }
        let draft = |body: &str| ReviewDraft {
            event: ReviewEvent::Approve,
            body: body.to_string(),
            comments: vec![],
        };
        assert!(validate_draft(&draft("fine\n")).is_ok());
        assert!(validate_draft(&draft("evil\u{202E}txt")).is_err());
    }

    #[test]
    fn comment_paths_are_relative_without_dot_dot() {
        for ok in ["app/X.php", "a", "a/b.c/d", "..a/b", "a/..b"] {
            assert!(valid_comment_path(ok), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "a/../b",
            "..",
            "a//b",
            "a/\nb",
            "a/\u{202E}b",
            &"x".repeat(301),
        ] {
            assert!(!valid_comment_path(bad), "{bad}");
        }
    }
}
