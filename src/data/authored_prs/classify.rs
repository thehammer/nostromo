//! What a pull request's raw GraphQL answer means: checks, review, new
//! comments, unresolved threads, base branch and group. Pure.
//!
//! The raw types hold timestamps, counts, states and logins only. The query
//! never asks for a body or a check's output, so there is nothing else to hold.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::snapshot::{
    safe_segment, valid_login, Checks, ChecksState, Group, Lifecycle, MergeVia, QueueRow,
    QueueState, Review, ReviewState, MAX_BASE_REF, MAX_CHECK_NAME, MAX_FAILING_NAMES, MAX_LOGINS,
    MAX_NEW_COMMENTS, MAX_QUEUE_POSITION,
};
use super::verdicts::is_full_sha;
use crate::data::perri_queue::CiState;
use crate::data::perri_queue_native::is_bot;
use crate::data::work::untrusted::one_line;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Nodes<T> {
    #[serde(default = "Vec::new")]
    pub nodes: Vec<T>,
    #[serde(default, rename = "totalCount")]
    pub total_count: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Actor {
    #[serde(default, rename = "__typename")]
    pub typename: String,
    #[serde(default)]
    pub login: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawContext {
    #[serde(default, rename = "__typename")]
    pub typename: String,
    // CheckRun
    pub name: Option<String>,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    // StatusContext
    pub context: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawRollup {
    /// The rollup's own verdict over *every* check (`SUCCESS`, `FAILURE`,
    /// `ERROR`, `PENDING`, `EXPECTED`), not just the first page of contexts.
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub contexts: Nodes<RawContext>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawCommit {
    #[serde(default, rename = "committedDate")]
    pub committed_date: Option<DateTime<Utc>>,
    #[serde(default, rename = "statusCheckRollup")]
    pub status_check_rollup: Option<RawRollup>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawCommitNode {
    #[serde(default)]
    pub commit: RawCommit,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawReview {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub author: Option<Actor>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawRequested {
    #[serde(default, rename = "requestedReviewer")]
    pub requested_reviewer: Option<RawReviewer>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawReviewer {
    #[serde(default, rename = "__typename")]
    pub typename: String,
    pub login: Option<String>,
    pub slug: Option<String>,
    pub organization: Option<RawOrg>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawOrg {
    #[serde(default)]
    pub login: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawThread {
    #[serde(default, rename = "isResolved")]
    pub is_resolved: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawComment {
    #[serde(default, rename = "createdAt")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub author: Option<Actor>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawReviewEvent {
    #[serde(default, rename = "submittedAt")]
    pub submitted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub author: Option<Actor>,
    #[serde(default)]
    pub comments: Nodes<serde::de::IgnoredAny>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawDefaultBranch {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawRepository {
    #[serde(default, rename = "nameWithOwner")]
    pub name_with_owner: String,
    #[serde(default, rename = "defaultBranchRef")]
    pub default_branch_ref: Option<RawDefaultBranch>,
    /// The merge queue of the repository's DEFAULT branch (`mergeQueue` with no
    /// `branch` argument). Same three states as [`RawPr::merge_queue`].
    #[serde(default, rename = "mergeQueue", deserialize_with = "present_or_null")]
    pub merge_queue: Option<Option<RawMergeQueue>>,
}

/// One pull request as the `AuthoredPrDetail` query returns it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawBaseRef {
    #[serde(default)]
    pub target: Option<RawOid>,
    /// Only a marker: see `readiness`. Asked for with `authored_prs_auto_tell` on.
    #[serde(default, rename = "refUpdateRule")]
    pub ref_update_rule: Option<RawRefUpdateRule>,
    #[serde(default, rename = "branchProtectionRule")]
    pub branch_protection_rule: Option<RawProtectionRule>,
    #[serde(default)]
    pub rules: Option<Nodes<RawBranchRule>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawRefUpdateRule {
    #[serde(default, rename = "requiredStatusCheckContexts")]
    pub required_status_check_contexts: Option<Vec<Option<String>>>,
}

/// Classic branch protection of the base branch.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawProtectionRule {
    #[serde(default, rename = "requiresStatusChecks")]
    pub requires_status_checks: bool,
    #[serde(default, rename = "requiredStatusCheckContexts")]
    pub required_status_check_contexts: Option<Vec<Option<String>>>,
    #[serde(default, rename = "requiresApprovingReviews")]
    pub requires_approving_reviews: bool,
    /// The other settings that can block a merge. `None`: not answered, which
    /// is never read as "off".
    #[serde(default, rename = "requiresConversationResolution")]
    pub requires_conversation_resolution: Option<bool>,
    #[serde(default, rename = "requiresCommitSignatures")]
    pub requires_commit_signatures: Option<bool>,
    #[serde(default, rename = "requiresDeployments")]
    pub requires_deployments: Option<bool>,
    #[serde(default, rename = "lockBranch")]
    pub lock_branch: Option<bool>,
    #[serde(default, rename = "restrictsPushes")]
    pub restricts_pushes: Option<bool>,
}

/// One ruleset rule that applies to the base branch.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawBranchRule {
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub parameters: Option<RawRuleParameters>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawRuleParameters {
    #[serde(default, rename = "requiredStatusChecks")]
    pub required_status_checks: Option<Vec<RawRequiredCheck>>,
    /// Of a `PULL_REQUEST` rule. `None`: not answered.
    #[serde(default, rename = "requiredReviewThreadResolution")]
    pub required_review_thread_resolution: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawRequiredCheck {
    #[serde(default)]
    pub context: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawOid {
    #[serde(default)]
    pub oid: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawPr {
    #[serde(default)]
    pub number: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default, rename = "isDraft")]
    pub is_draft: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub merged: bool,
    #[serde(default, rename = "updatedAt")]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub author: Option<Actor>,
    #[serde(default, rename = "baseRefName")]
    pub base_ref_name: String,
    #[serde(default, rename = "headRefName")]
    pub head_ref_name: String,
    #[serde(default, rename = "headRefOid")]
    pub head_ref_oid: String,
    /// The head branch lives in a fork. Its name says nothing about the base
    /// repo's checkouts, so it is never used to find an owner.
    #[serde(default, rename = "isCrossRepository")]
    pub is_cross_repository: bool,
    #[serde(default)]
    pub repository: RawRepository,
    #[serde(default)]
    pub commits: Nodes<RawCommitNode>,
    #[serde(default, rename = "latestOpinionatedReviews")]
    pub latest_opinionated_reviews: Nodes<RawReview>,
    #[serde(default, rename = "reviewRequests")]
    pub review_requests: Nodes<RawRequested>,
    #[serde(default, rename = "reviewThreads")]
    pub review_threads: Nodes<RawThread>,
    #[serde(default)]
    pub comments: Nodes<RawComment>,
    #[serde(default)]
    pub reviews: Nodes<RawReviewEvent>,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`. Only the merge's own read asks
    /// for it; empty otherwise.
    #[serde(default)]
    pub mergeable: String,
    /// GitHub's own verdict on whether the PR may be merged right now (`CLEAN`,
    /// `HAS_HOOKS`, `BLOCKED`, `BEHIND`, `DIRTY`, `UNSTABLE`, `UNKNOWN`, `DRAFT`).
    /// Only the merge's own read asks for it; empty otherwise.
    #[serde(default, rename = "mergeStateStatus")]
    pub merge_state_status: String,
    /// `REVIEW_REQUIRED`, `CHANGES_REQUESTED` or `APPROVED`; `None` when no
    /// review is required, or it was not asked for or answered.
    #[serde(default, rename = "reviewDecision")]
    pub review_decision: Option<String>,
    /// `baseRef { target { oid } }`: the base branch's tip. Only the engine's
    /// conflict check asks for it; absent otherwise.
    #[serde(default, rename = "baseRef")]
    pub base_ref: Option<RawBaseRef>,
    /// The PR's GraphQL node id (what `enqueuePullRequest` takes).
    #[serde(default)]
    pub id: String,
    /// `isInMergeQueue`.
    #[serde(default, rename = "isInMergeQueue")]
    pub is_in_merge_queue: bool,
    /// The PR's OWN `mergeQueue` field. It is not the base branch's queue (on
    /// admin-portal a PR stacked on `merge/*` answers with `main`'s queue), so
    /// it is only a cross-check. Three states, on purpose: `None` is the key
    /// missing from GitHub's answer (not readable: unknown), `Some(None)` is
    /// `null` and `Some(Some(_))` is a queue.
    #[serde(default, rename = "mergeQueue", deserialize_with = "present_or_null")]
    pub merge_queue: Option<Option<RawMergeQueue>>,
    /// `repository.mergeQueue(branch: <baseRefName>)` for a base that is not the
    /// default branch, read by the daemon's second request (never part of
    /// GitHub's JSON for the PR). Three states like `merge_queue`.
    #[serde(skip)]
    pub base_branch_queue: Option<Option<RawMergeQueue>>,
    #[serde(default, rename = "mergeQueueEntry")]
    pub merge_queue_entry: Option<RawQueueEntry>,
    /// GraphQL reported an error on a field that says which checks are
    /// required (set by the daemon, never part of GitHub's JSON).
    #[serde(skip)]
    pub required_unreadable: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawMergeQueue {
    #[serde(default)]
    pub id: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawQueueEntry {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub position: Option<u64>,
}

/// Keeps "the key was there and null" apart from "the key was missing".
fn present_or_null<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

impl RawPr {
    /// The base branch's tip when the read asked for it and it is a full
    /// 40-hex commit; anything else is `None`.
    pub fn base_tip(&self) -> Option<&str> {
        self.base_ref
            .as_ref()?
            .target
            .as_ref()
            .map(|t| t.oid.as_str())
            .filter(|oid| is_full_sha(oid))
    }

    fn base_is_default(&self) -> bool {
        !self.base_ref_name.is_empty()
            && self
                .repository
                .default_branch_ref
                .as_ref()
                .is_some_and(|d| d.name == self.base_ref_name)
    }

    /// The merge queue of the PR's BASE branch: the authority for how the PR
    /// goes in. For the default branch it is `repository.mergeQueue`; for any
    /// other base, the second read's `mergeQueue(branch: <base>)`. `None` when
    /// it could not be read.
    pub fn base_queue(&self) -> Option<&Option<RawMergeQueue>> {
        if self.base_is_default() {
            self.repository.merge_queue.as_ref()
        } else {
            self.base_branch_queue.as_ref()
        }
    }

    /// Does the base branch's queue need the second request? True for an open
    /// PR whose base is not the default branch.
    pub fn needs_base_queue_read(&self) -> bool {
        !self.base_is_default()
            && !self.base_ref_name.is_empty()
            && self.state.eq_ignore_ascii_case("OPEN")
    }

    /// How GitHub will take this PR in: `None` when it could not be read, or
    /// when the two reads of the queue disagree about a queue existing.
    ///
    /// The BASE branch's queue is the authority. No queue on the base branch is
    /// a direct merge whatever the PR's own field says (GitHub answers that
    /// field with the default branch's queue for a PR stacked on a branch that
    /// has none). A queue on the base branch needs the PR's own field to say so
    /// too; if it does not, we do not know, and nothing is sent.
    pub fn merge_via(&self) -> Option<MergeVia> {
        let pr_says_queue = match self.merge_queue.as_ref()? {
            None => false,
            Some(q) if !q.id.is_empty() => true,
            Some(_) => return None,
        };
        match self.base_queue()? {
            None => Some(MergeVia::Direct),
            Some(q) if q.id.is_empty() => None,
            Some(_) if pr_says_queue => Some(MergeVia::Queue),
            Some(_) => None,
        }
    }

    /// Where the PR is in its queue, as the wire shows it.
    pub fn queue_row(&self) -> Option<QueueRow> {
        if !self.is_in_merge_queue && self.merge_queue_entry.is_none() {
            return None;
        }
        let e = self.merge_queue_entry.as_ref();
        Some(QueueRow {
            state: match e.map(|e| e.state.to_ascii_uppercase()).as_deref() {
                Some("QUEUED") => QueueState::Queued,
                Some("AWAITING_CHECKS") => QueueState::AwaitingChecks,
                Some("MERGEABLE") => QueueState::Mergeable,
                Some("UNMERGEABLE") => QueueState::Unmergeable,
                Some("LOCKED") => QueueState::Locked,
                _ => QueueState::Unknown,
            },
            position: e
                .and_then(|e| e.position)
                .filter(|p| *p >= 1)
                .map(|p| p.min(MAX_QUEUE_POSITION) as u32),
        })
    }
}

/// What the classifier concludes about one PR. Everything the wire row needs
/// except the title, owner and timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub checks: Checks,
    pub review: Review,
    /// The committed date of the newest commit (the approximation of "the last
    /// push" that new comments are counted after).
    pub last_push: Option<DateTime<Utc>>,
    /// Every comment by a human other than the author, kept so an
    /// acknowledgement can be applied later without reading GitHub again:
    /// [`new_comments_since`] and [`threads_acknowledged`] work from these.
    pub comment_events: Vec<CommentEvent>,
    /// The newest comment time after the last push, whether or not the user
    /// has been told or has acknowledged since (neither may move this, or it
    /// would change what "the same state" hashes to).
    pub newest_comment: Option<DateTime<Utc>>,
    pub unresolved_threads: u32,
    pub threads_truncated: bool,
    pub base_ref: Option<String>,
    pub lifecycle: Lifecycle,
    pub merge_via: Option<MergeVia>,
    pub queue: Option<QueueRow>,
}

/// One comment fact by a human other than the PR's author: an issue comment
/// (`weight` 1, `review: false`) or a review carrying comments (`weight` is its
/// comment count, `review: true`). On GitHub a reply in a review thread and a
/// new thread each arrive as such a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentEvent {
    pub at: DateTime<Utc>,
    pub weight: u32,
    pub review: bool,
}

/// A human: a `User`, not a known bot and not a `[bot]` account.
pub fn is_human(actor: &Actor) -> bool {
    actor.typename == "User" && !is_bot(&actor.login) && !actor.login.ends_with("[bot]")
}

/// Map one check context onto Perri's four-way state, so both features call a
/// check the same thing.
pub fn context_state(c: &RawContext) -> CiState {
    if c.typename == "StatusContext" {
        return match c.state.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("success") => CiState::Success,
            Some("failure" | "error") => CiState::Failure,
            Some("pending" | "expected") => CiState::Pending,
            _ => CiState::Unknown,
        };
    }
    let status = c.status.as_deref().map(str::to_ascii_lowercase);
    let conclusion = c.conclusion.as_deref().map(str::to_ascii_lowercase);
    CiState::from_check(status.as_deref(), conclusion.as_deref())
}

/// The rollup's own state as a [`ChecksState`] (`None` when it says nothing usable).
fn rollup_state(state: &str) -> Option<ChecksState> {
    match state.to_ascii_uppercase().as_str() {
        "FAILURE" | "ERROR" => Some(ChecksState::Failing),
        "PENDING" | "EXPECTED" => Some(ChecksState::Pending),
        "SUCCESS" => Some(ChecksState::Passing),
        _ => None,
    }
}

fn severity(s: ChecksState) -> u8 {
    match s {
        ChecksState::Failing => 3,
        ChecksState::Pending => 2,
        ChecksState::Passing => 1,
        _ => 0,
    }
}

/// Classify the checks of a rollup. The query reads the first 100 contexts; a
/// rollup with more (`totalCount` past what came back) is also judged by its own
/// `state`, so a failing check past the 100th never shows as passing.
fn classify_rollup(rollup: &RawRollup) -> Checks {
    let mut checks = classify_checks(&rollup.contexts.nodes);
    let truncated = rollup.contexts.total_count as usize > rollup.contexts.nodes.len();
    if truncated {
        if let Some(rolled) = rollup.state.as_deref().and_then(rollup_state) {
            if severity(rolled) > severity(checks.state) {
                checks.state = rolled;
            }
        }
    }
    checks
}

pub fn classify_checks(contexts: &[RawContext]) -> Checks {
    let mut passed = 0u32;
    let mut failed = 0u32;
    let mut pending = 0u32;
    let mut failing_names = Vec::new();
    let mut states = Vec::new();
    for c in contexts {
        let s = context_state(c);
        states.push(s);
        match s {
            CiState::Success => passed += 1,
            CiState::Failure => {
                failed += 1;
                if failing_names.len() < MAX_FAILING_NAMES {
                    let name = c.name.as_deref().or(c.context.as_deref()).unwrap_or("");
                    let name = one_line(name, MAX_CHECK_NAME);
                    if !name.is_empty() {
                        failing_names.push(name);
                    }
                }
            }
            CiState::Pending => pending += 1,
            CiState::Unknown => {}
        }
    }
    let state = match CiState::rollup(states) {
        CiState::Failure => ChecksState::Failing,
        CiState::Pending => ChecksState::Pending,
        CiState::Success => ChecksState::Passing,
        CiState::Unknown => ChecksState::None,
    };
    Checks {
        state,
        passed,
        failed,
        pending,
        failing_names,
    }
}

fn push_login(out: &mut Vec<String>, login: &str) {
    if valid_login(login) && out.len() < MAX_LOGINS && !out.iter().any(|l| l == login) {
        out.push(login.to_owned());
    }
}

/// Exactly one of changes requested, approved, review requested, none.
pub fn classify_review(pr: &RawPr) -> Review {
    let by_state = |wanted: &str| {
        let mut logins = Vec::new();
        for r in &pr.latest_opinionated_reviews.nodes {
            if r.state.eq_ignore_ascii_case(wanted) {
                if let Some(a) = &r.author {
                    push_login(&mut logins, &a.login);
                }
            }
        }
        logins
    };
    let changes = by_state("CHANGES_REQUESTED");
    if !changes.is_empty() {
        return Review {
            state: ReviewState::ChangesRequested,
            logins: changes,
        };
    }
    let approved = by_state("APPROVED");
    if !approved.is_empty() {
        return Review {
            state: ReviewState::Approved,
            logins: approved,
        };
    }
    let mut requested = Vec::new();
    for req in &pr.review_requests.nodes {
        let Some(r) = &req.requested_reviewer else {
            continue;
        };
        match r.typename.as_str() {
            "Team" => {
                if let (Some(slug), Some(org)) = (&r.slug, &r.organization) {
                    if safe_segment(slug) && safe_segment(&org.login) {
                        let team = format!("{}/{}", org.login, slug);
                        if requested.len() < MAX_LOGINS && !requested.contains(&team) {
                            requested.push(team);
                        }
                    }
                }
            }
            _ => {
                if let Some(login) = &r.login {
                    push_login(&mut requested, login);
                }
            }
        }
    }
    if requested.is_empty() {
        Review::none()
    } else {
        Review {
            state: ReviewState::ReviewRequested,
            logins: requested,
        }
    }
}

/// The committed date of the newest commit: an approximation of "the last
/// push" (a force-push of an old commit does not move it).
fn last_push_of(pr: &RawPr) -> Option<DateTime<Utc>> {
    pr.commits
        .nodes
        .last()
        .and_then(|n| n.commit.committed_date)
}

/// The comment facts the acknowledgement is later applied to: issue comments
/// plus reviews with comments, by a human other than the PR's author, that
/// carry a timestamp.
fn comment_events(pr: &RawPr) -> Vec<CommentEvent> {
    let author = pr.author.as_ref().map(|a| a.login.as_str()).unwrap_or("");
    let counts = |actor: &Option<Actor>| -> bool {
        actor
            .as_ref()
            .is_some_and(|a| is_human(a) && !a.login.eq_ignore_ascii_case(author))
    };
    let mut events = Vec::new();
    for c in &pr.comments.nodes {
        if let (true, Some(at)) = (counts(&c.author), c.created_at) {
            events.push(CommentEvent {
                at,
                weight: 1,
                review: false,
            });
        }
    }
    for r in &pr.reviews.nodes {
        if let (true, Some(at)) = (counts(&r.author), r.submitted_at) {
            if r.comments.total_count > 0 {
                events.push(CommentEvent {
                    at,
                    weight: r.comments.total_count,
                    review: true,
                });
            }
        }
    }
    events
}

/// Comments (issue comments plus review comments) by a human other than the
/// PR's author, posted after the last commit and after `ack`, the time the
/// user last acknowledged this PR (the Tell click, Mark as handled, or an
/// agent's `mark_pr_handled`; never an auto-tell).
///
/// Without a cutoff at all (no commit date, no acknowledgement) every event
/// counts. The count is capped at [`MAX_NEW_COMMENTS`].
pub fn new_comments_since(c: &Classified, ack: Option<DateTime<Utc>>) -> u32 {
    let cutoff = match (c.last_push, ack) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let n: u64 = c
        .comment_events
        .iter()
        .filter(|e| cutoff.is_none_or(|cut| e.at > cut))
        .map(|e| u64::from(e.weight))
        .sum();
    n.min(u64::from(MAX_NEW_COMMENTS)) as u32
}

/// Comments the acknowledgement `ack` is hiding right now: those after the
/// last push (or any, with no push date) but not after `ack`. The counterpart
/// of [`new_comments_since`]; capped like it.
pub fn comments_hidden_by(c: &Classified, ack: Option<DateTime<Utc>>) -> u32 {
    let Some(ack) = ack else { return 0 };
    let n: u64 = c
        .comment_events
        .iter()
        .filter(|e| c.last_push.is_none_or(|p| e.at > p) && e.at <= ack)
        .map(|e| u64::from(e.weight))
        .sum();
    n.min(u64::from(MAX_NEW_COMMENTS)) as u32
}

/// Whether the unresolved threads are acknowledged: there is an
/// acknowledgement and no human other than the author has submitted a review
/// carrying comments after it. This deliberately ignores the last commit: a
/// reply after the acknowledgement but before a later push still brings the
/// threads back, and a commit never acknowledges anything.
pub fn threads_acknowledged(c: &Classified, ack: Option<DateTime<Utc>>) -> bool {
    let Some(ack) = ack else { return false };
    !c.comment_events.iter().any(|e| e.review && e.at > ack)
}

/// The newest time of a comment by a human other than the author after the
/// last push (ignoring any acknowledgement).
fn newest_after_push(
    last_push: Option<DateTime<Utc>>,
    events: &[CommentEvent],
) -> Option<DateTime<Utc>> {
    events
        .iter()
        .filter(|e| last_push.is_none_or(|p| e.at > p))
        .map(|e| e.at)
        .max()
}

/// Unresolved review threads among the first 100, and whether there were more.
pub fn count_unresolved(pr: &RawPr) -> (u32, bool) {
    let n = pr
        .review_threads
        .nodes
        .iter()
        .filter(|t| !t.is_resolved)
        .count() as u32;
    (
        n,
        pr.review_threads.total_count as usize > pr.review_threads.nodes.len(),
    )
}

/// The base branch, only when it is neither `main` nor the repo's default.
pub fn base_ref_to_show(base: &str, default_branch: Option<&str>) -> Option<String> {
    if base.is_empty() || base == "main" || Some(base) == default_branch {
        return None;
    }
    let s = one_line(base, MAX_BASE_REF);
    (!s.is_empty()).then_some(s)
}

pub fn lifecycle_of(pr: &RawPr) -> Lifecycle {
    if pr.merged || pr.state.eq_ignore_ascii_case("MERGED") {
        Lifecycle::Merged
    } else if pr.state.eq_ignore_ascii_case("CLOSED") {
        Lifecycle::Closed
    } else {
        Lifecycle::Open
    }
}

pub fn classify(pr: &RawPr) -> Classified {
    let checks = pr
        .commits
        .nodes
        .last()
        .and_then(|n| n.commit.status_check_rollup.as_ref())
        .map_or_else(Checks::none, classify_rollup);
    let (unresolved_threads, threads_truncated) = count_unresolved(pr);
    let last_push = last_push_of(pr);
    let comment_events = comment_events(pr);
    Classified {
        checks,
        review: classify_review(pr),
        last_push,
        newest_comment: newest_after_push(last_push, &comment_events),
        comment_events,
        unresolved_threads,
        threads_truncated,
        base_ref: base_ref_to_show(
            &pr.base_ref_name,
            pr.repository
                .default_branch_ref
                .as_ref()
                .map(|d| d.name.as_str()),
        ),
        lifecycle: lifecycle_of(pr),
        merge_via: pr.merge_via(),
        queue: pr.queue_row(),
    }
}

/// Draft whatever else; then Needs you (a failing check, changes requested, a
/// new comment, an unresolved thread that holds); then Ready (approved, checks
/// passing or none); else Waiting.
///
/// `unresolved_threads` is the number of unresolved threads that *hold* the PR:
/// the caller passes 0 when [`threads_acknowledged`] says they are acknowledged.
/// A failing check or changes requested is checked first and is never lifted by
/// an acknowledgement.
pub fn group_of(
    draft: bool,
    checks: &Checks,
    review: &Review,
    new_comments: u32,
    unresolved_threads: u32,
) -> Group {
    if draft {
        Group::Draft
    } else if checks.failed > 0
        || review.state == ReviewState::ChangesRequested
        || new_comments > 0
        || unresolved_threads > 0
    {
        Group::NeedsYou
    } else if review.state == ReviewState::Approved
        && matches!(checks.state, ChecksState::Passing | ChecksState::None)
    {
        Group::Ready
    } else {
        Group::Waiting
    }
}

#[cfg(test)]
mod tests {
    //! What a PR's raw GraphQL answer means. Pure: JSON in, a verdict out. The
    //! fixtures are the answer's own JSON (what GitHub sends), so a rename of
    //! an internal type changes nothing here.

    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn the_base_tip_is_a_full_hex_commit_or_nothing() {
        let with = |oid: &str| -> RawPr {
            serde_json::from_value(serde_json::json!({
                "baseRef": { "target": { "oid": oid } }
            }))
            .unwrap()
        };
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(with(full).base_tip(), Some(full));
        assert_eq!(with("abc123").base_tip(), None, "short");
        assert_eq!(
            with(&full.to_uppercase()).base_tip(),
            None,
            "not lowercase hex"
        );
        assert_eq!(with("").base_tip(), None);
        let none: RawPr = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(none.base_tip(), None, "not asked for");
        let null_target: RawPr =
            serde_json::from_value(serde_json::json!({ "baseRef": { "target": null } })).unwrap();
        assert_eq!(null_target.base_tip(), None);
    }

    const ME: &str = "me-author";

    fn at(h: u32, m: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.with_ymd_and_hms(2026, 11, 14, h, m, 0).unwrap()
    }

    fn ts(h: u32, m: u32) -> String {
        at(h, m).to_rfc3339()
    }

    /// An open, ordinary PR with no checks, reviews or comments.
    fn pr_json() -> Value {
        json!({
            "number": 7,
            "title": "A change",
            "isDraft": false,
            "state": "OPEN",
            "merged": false,
            "updatedAt": ts(12, 0),
            "author": {"__typename": "User", "login": ME},
            "baseRefName": "main",
            "headRefName": "feat/x",
            "headRefOid": "abc123",
            "repository": {"nameWithOwner": "Carefeed/app", "defaultBranchRef": {"name": "main"}},
            "commits": {"nodes": [{"commit": {"committedDate": ts(10, 0), "statusCheckRollup": null}}]},
            "latestOpinionatedReviews": {"nodes": []},
            "reviewRequests": {"nodes": []},
            "reviewThreads": {"totalCount": 0, "nodes": []},
            "comments": {"nodes": []},
            "reviews": {"nodes": []},
        })
    }

    fn raw(v: Value) -> RawPr {
        serde_json::from_value(v).expect("a PR answer decodes")
    }

    fn with_contexts(contexts: Vec<Value>) -> Value {
        let mut v = pr_json();
        v["commits"]["nodes"][0]["commit"]["statusCheckRollup"] = json!({
            "contexts": {"totalCount": contexts.len(), "nodes": contexts}
        });
        v
    }

    fn check_run(name: &str, status: &str, conclusion: Option<&str>) -> Value {
        json!({"__typename": "CheckRun", "name": name, "status": status, "conclusion": conclusion})
    }

    fn status_ctx(context: &str, state: &str) -> Value {
        json!({"__typename": "StatusContext", "context": context, "state": state})
    }

    fn checks_of(contexts: Vec<Value>) -> Checks {
        classify(&raw(with_contexts(contexts))).checks
    }

    // ── checks ────────────────────────────────────────────────────────────

    #[test]
    fn a_single_check_is_classified_by_its_status_and_conclusion() {
        use ChecksState as S;
        // (status, conclusion, state, passed, failed, pending)
        type Row<'a> = (&'a str, Option<&'a str>, ChecksState, u32, u32, u32);
        let table: Vec<Row> = vec![
            ("COMPLETED", Some("SUCCESS"), S::Passing, 1, 0, 0),
            ("completed", Some("success"), S::Passing, 1, 0, 0),
            ("COMPLETED", Some("FAILURE"), S::Failing, 0, 1, 0),
            ("COMPLETED", Some("TIMED_OUT"), S::Failing, 0, 1, 0),
            ("COMPLETED", Some("ACTION_REQUIRED"), S::Failing, 0, 1, 0),
            ("COMPLETED", Some("STALE"), S::Failing, 0, 1, 0),
            ("IN_PROGRESS", None, S::Pending, 0, 0, 1),
            ("QUEUED", None, S::Pending, 0, 0, 1),
            ("WAITING", None, S::Pending, 0, 0, 1),
            ("PENDING", None, S::Pending, 0, 0, 1),
            ("REQUESTED", None, S::Pending, 0, 0, 1),
            // Skipped, cancelled and neutral say nothing either way.
            ("COMPLETED", Some("SKIPPED"), S::None, 0, 0, 0),
            ("COMPLETED", Some("CANCELLED"), S::None, 0, 0, 0),
            ("COMPLETED", Some("NEUTRAL"), S::None, 0, 0, 0),
        ];
        for (status, conclusion, state, passed, failed, pending) in table {
            let c = checks_of(vec![check_run("build", status, conclusion)]);
            assert_eq!(
                (c.state, c.passed, c.failed, c.pending),
                (state, passed, failed, pending),
                "{status} / {conclusion:?}"
            );
        }
    }

    #[test]
    fn a_commit_status_context_is_classified_by_its_state() {
        use ChecksState as S;
        for (state, want) in [
            ("SUCCESS", S::Passing),
            ("FAILURE", S::Failing),
            ("ERROR", S::Failing),
            ("PENDING", S::Pending),
            ("EXPECTED", S::Pending),
            ("SOMETHING_NEW", S::None),
        ] {
            let c = checks_of(vec![status_ctx("ci/legacy", state)]);
            assert_eq!(c.state, want, "{state}");
        }
    }

    #[test]
    fn a_failure_outranks_pending_which_outranks_success_and_no_checks_is_none() {
        let failing = checks_of(vec![
            check_run("a", "COMPLETED", Some("SUCCESS")),
            check_run("b", "IN_PROGRESS", None),
            check_run("c", "COMPLETED", Some("FAILURE")),
        ]);
        assert_eq!(failing.state, ChecksState::Failing);
        assert_eq!((failing.passed, failing.failed, failing.pending), (1, 1, 1));

        let pending = checks_of(vec![
            check_run("a", "COMPLETED", Some("SUCCESS")),
            check_run("b", "QUEUED", None),
        ]);
        assert_eq!(pending.state, ChecksState::Pending);

        let passing = checks_of(vec![
            check_run("a", "COMPLETED", Some("SUCCESS")),
            check_run("b", "COMPLETED", Some("SKIPPED")),
            status_ctx("ci/legacy", "SUCCESS"),
        ]);
        assert_eq!(passing.state, ChecksState::Passing);
        assert_eq!(passing.passed, 2);

        assert_eq!(checks_of(vec![]).state, ChecksState::None);
        // No rollup at all (a commit nothing has run on).
        assert_eq!(classify(&raw(pr_json())).checks, Checks::none());
    }

    #[test]
    fn failing_check_names_are_listed_one_line_and_bounded() {
        let mut contexts = vec![
            check_run("unit tests", "COMPLETED", Some("FAILURE")),
            status_ctx("ci/legacy", "FAILURE"),
            check_run(
                &format!("long-{}", "n".repeat(500)),
                "COMPLETED",
                Some("FAILURE"),
            ),
            check_run("multi\nline\u{1b}[31mname", "COMPLETED", Some("FAILURE")),
        ];
        for i in 0..40 {
            contexts.push(check_run(
                &format!("extra-{i}"),
                "COMPLETED",
                Some("FAILURE"),
            ));
        }
        let c = checks_of(contexts);
        assert_eq!(c.failed, 44, "every failure is counted");
        assert!(
            c.failing_names.len() <= MAX_FAILING_NAMES,
            "{}",
            c.failing_names.len()
        );
        assert_eq!(c.failing_names[0], "unit tests");
        assert_eq!(
            c.failing_names[1], "ci/legacy",
            "a status context is named by its context"
        );
        for n in &c.failing_names {
            assert!(n.chars().count() <= MAX_CHECK_NAME, "{n}");
            assert!(!n.chars().any(|ch| ch.is_control()), "{n:?}");
        }
    }

    #[test]
    fn passing_checks_name_nothing() {
        let c = checks_of(vec![check_run("secret-name", "COMPLETED", Some("SUCCESS"))]);
        assert!(c.failing_names.is_empty());
    }

    // ── review ────────────────────────────────────────────────────────────

    fn review_node(state: &str, login: &str) -> Value {
        json!({"state": state, "author": {"__typename": "User", "login": login}})
    }

    fn requested_user(login: &str) -> Value {
        json!({"requestedReviewer": {"__typename": "User", "login": login}})
    }

    fn requested_team(org: &str, slug: &str) -> Value {
        json!({"requestedReviewer": {"__typename": "Team", "slug": slug, "organization": {"login": org}}})
    }

    fn review_of(reviews: Vec<Value>, requests: Vec<Value>) -> Review {
        let mut v = pr_json();
        v["latestOpinionatedReviews"]["nodes"] = json!(reviews);
        v["reviewRequests"]["nodes"] = json!(requests);
        classify(&raw(v)).review
    }

    #[test]
    fn review_state_is_exactly_one_of_changes_requested_approved_review_requested_none() {
        let both = review_of(
            vec![
                review_node("APPROVED", "alice"),
                review_node("CHANGES_REQUESTED", "bob"),
            ],
            vec![requested_user("carol")],
        );
        assert_eq!(
            both.state,
            ReviewState::ChangesRequested,
            "changes outranks approval"
        );
        assert_eq!(both.logins, vec!["bob".to_string()]);

        let approved = review_of(
            vec![review_node("APPROVED", "alice")],
            vec![requested_user("carol")],
        );
        assert_eq!(
            approved.state,
            ReviewState::Approved,
            "approval outranks a pending request"
        );
        assert_eq!(approved.logins, vec!["alice".to_string()]);

        let requested = review_of(vec![], vec![requested_user("carol")]);
        assert_eq!(requested.state, ReviewState::ReviewRequested);
        assert_eq!(requested.logins, vec!["carol".to_string()]);

        let none = review_of(vec![review_node("COMMENTED", "dave")], vec![]);
        assert_eq!(none, Review::none());
    }

    #[test]
    fn a_requested_team_is_named_org_slash_slug_and_an_unsafe_one_is_dropped() {
        let r = review_of(
            vec![],
            vec![
                requested_team("Carefeed", "backend"),
                requested_team("Carefeed", "bad slug"),
                requested_team("Care feed", "ok"),
            ],
        );
        assert_eq!(r.state, ReviewState::ReviewRequested);
        assert_eq!(r.logins, vec!["Carefeed/backend".to_string()]);

        let only_bad = review_of(vec![], vec![requested_team("Carefeed", "bad slug")]);
        assert_eq!(
            only_bad,
            Review::none(),
            "nothing safe to show is no request"
        );
    }

    #[test]
    fn reviewer_logins_are_valid_unique_and_at_most_ten() {
        let mut nodes = vec![
            review_node("APPROVED", "alice"),
            review_node("APPROVED", "alice"),
            review_node("APPROVED", "not a login"),
            review_node("APPROVED", &"x".repeat(60)),
            review_node("APPROVED", "copilot-reviewer[bot]"),
        ];
        for i in 0..30 {
            nodes.push(review_node("APPROVED", &format!("user-{i}")));
        }
        let r = review_of(nodes, vec![]);
        assert_eq!(r.state, ReviewState::Approved);
        assert!(r.logins.len() <= MAX_LOGINS, "{}", r.logins.len());
        assert_eq!(r.logins.iter().filter(|l| *l == "alice").count(), 1);
        assert!(r.logins.contains(&"copilot-reviewer[bot]".to_string()));
        assert!(r.logins.iter().all(|l| valid_login(l)), "{:?}", r.logins);
    }

    // ── new comments ──────────────────────────────────────────────────────

    fn comment(login: &str, typename: &str, when: DateTime<Utc>) -> Value {
        json!({"createdAt": when.to_rfc3339(), "author": {"__typename": typename, "login": login}})
    }

    fn review_event(login: &str, typename: &str, when: DateTime<Utc>, comments: u32) -> Value {
        json!({
            "submittedAt": when.to_rfc3339(),
            "author": {"__typename": typename, "login": login},
            "comments": {"totalCount": comments}
        })
    }

    fn new_comments(comments: Vec<Value>, reviews: Vec<Value>) -> u32 {
        let mut v = pr_json(); // the last push is 10:00
        v["comments"]["nodes"] = json!(comments);
        v["reviews"]["nodes"] = json!(reviews);
        new_comments_since(&classify(&raw(v)), None)
    }

    #[test]
    fn a_comment_by_someone_else_after_the_last_push_is_new() {
        assert_eq!(
            new_comments(vec![comment("alice", "User", at(11, 0))], vec![]),
            1
        );
        assert_eq!(
            new_comments(
                vec![
                    comment("alice", "User", at(11, 0)),
                    comment("bob", "User", at(11, 5))
                ],
                vec![review_event("carol", "User", at(11, 10), 3)],
            ),
            5,
            "issue comments plus a review's comment count"
        );
    }

    #[test]
    fn the_authors_own_comments_do_not_count() {
        assert_eq!(
            new_comments(vec![comment(ME, "User", at(11, 0))], vec![]),
            0
        );
        assert_eq!(
            new_comments(vec![], vec![review_event(ME, "User", at(11, 0), 4)]),
            0
        );
        // Logins compare without regard to case.
        assert_eq!(
            new_comments(vec![comment(&ME.to_uppercase(), "User", at(11, 0))], vec![]),
            0
        );
    }

    #[test]
    fn bots_do_not_count_whether_by_typename_by_suffix_or_by_name() {
        assert_eq!(
            new_comments(vec![comment("some-app", "Bot", at(11, 0))], vec![]),
            0
        );
        assert_eq!(
            new_comments(vec![comment("renovate[bot]", "User", at(11, 0))], vec![]),
            0,
            "a [bot] suffix is a bot whatever the typename says"
        );
        assert_eq!(
            new_comments(vec![comment("dependabot", "User", at(11, 0))], vec![]),
            0
        );
        assert_eq!(
            new_comments(vec![comment("carefeed-ci", "User", at(11, 0))], vec![]),
            0
        );
        assert_eq!(
            new_comments(vec![], vec![review_event("ci[bot]", "Bot", at(11, 0), 9)]),
            0
        );
    }

    #[test]
    fn a_comment_older_than_the_last_push_or_at_the_same_moment_is_not_new() {
        assert_eq!(
            new_comments(vec![comment("alice", "User", at(9, 0))], vec![]),
            0
        );
        assert_eq!(
            new_comments(vec![comment("alice", "User", at(10, 0))], vec![]),
            0,
            "the push moment itself is not after the push"
        );
        assert_eq!(
            new_comments(vec![], vec![review_event("alice", "User", at(9, 59), 6)]),
            0
        );
        assert_eq!(
            new_comments(vec![comment("alice", "User", at(10, 1))], vec![]),
            1
        );
    }

    #[test]
    fn a_comment_with_no_timestamp_is_not_counted_when_there_is_a_push_to_compare_with() {
        let c = json!({"author": {"__typename": "User", "login": "alice"}});
        assert_eq!(new_comments(vec![c], vec![]), 0);
    }

    #[test]
    fn without_a_commit_date_every_human_comment_counts() {
        let mut v = pr_json();
        v["commits"] = json!({"nodes": []});
        v["comments"]["nodes"] = json!([comment("alice", "User", at(1, 0))]);
        assert_eq!(new_comments_since(&classify(&raw(v)), None), 1);
    }

    #[test]
    fn the_acknowledgement_time_raises_the_cutoff_above_the_push() {
        let mut v = pr_json();
        v["comments"]["nodes"] = json!([
            comment("alice", "User", at(11, 0)),
            comment("alice", "User", at(13, 0)),
        ]);
        let c = classify(&raw(v));
        assert_eq!(new_comments_since(&c, None), 2);
        assert_eq!(new_comments_since(&c, Some(at(12, 0))), 1);
        assert_eq!(
            new_comments_since(&c, Some(at(8, 0))),
            2,
            "an older acknowledgement changes nothing"
        );
    }

    // ── what an acknowledgement hides ─────────────────────────────────────

    /// The last push is 10:00. Comments: 9:00 (before it), 11:00 and 13:00 by
    /// an issue comment each; a review with 3 comments at 12:00.
    fn hidden_pr() -> Value {
        let mut v = pr_json();
        v["comments"]["nodes"] = json!([
            comment("alice", "User", at(9, 0)),
            comment("alice", "User", at(11, 0)),
            comment("alice", "User", at(13, 0)),
        ]);
        v["reviews"]["nodes"] = json!([review_event("alice", "User", at(12, 0), 3)]);
        v
    }

    #[test]
    fn an_acknowledgement_hides_the_comments_after_the_push_that_are_not_after_it() {
        let c = classify(&raw(hidden_pr()));
        // 11:00 (1) and the review at 12:00 (3): the 9:00 one is older than the
        // push, the 13:00 one is newer than the acknowledgement.
        assert_eq!(comments_hidden_by(&c, Some(at(12, 0))), 4);
        assert_eq!(comments_hidden_by(&c, Some(at(11, 30))), 1);
        assert_eq!(comments_hidden_by(&c, Some(at(14, 0))), 5);
    }

    #[test]
    fn what_an_acknowledgement_hides_and_what_it_leaves_new_add_up_to_the_comments_since_the_push()
    {
        let c = classify(&raw(hidden_pr()));
        for ack in [
            at(10, 30),
            at(11, 0),
            at(11, 30),
            at(12, 0),
            at(12, 30),
            at(13, 0),
            at(14, 0),
        ] {
            assert_eq!(
                comments_hidden_by(&c, Some(ack)) + new_comments_since(&c, Some(ack)),
                5,
                "{ack}"
            );
        }
    }

    #[test]
    fn nothing_is_hidden_without_an_acknowledgement_or_by_one_older_than_the_push() {
        let c = classify(&raw(hidden_pr()));
        assert_eq!(comments_hidden_by(&c, None), 0);
        assert_eq!(comments_hidden_by(&c, Some(at(8, 0))), 0);
        assert_eq!(
            comments_hidden_by(&c, Some(at(10, 0))),
            0,
            "at the moment of the push there is nothing after the push yet"
        );
    }

    #[test]
    fn without_a_push_date_every_comment_up_to_the_acknowledgement_is_hidden() {
        let mut v = hidden_pr();
        v["commits"] = json!({"nodes": []});
        let c = classify(&raw(v));
        assert_eq!(comments_hidden_by(&c, Some(at(9, 30))), 1);
        assert_eq!(comments_hidden_by(&c, Some(at(14, 0))), 6);
    }

    #[test]
    fn a_bot_or_the_author_hides_nothing_and_the_count_is_capped_at_999() {
        let mut v = pr_json();
        v["comments"]["nodes"] = json!([
            comment("renovate[bot]", "Bot", at(11, 0)),
            comment(ME, "User", at(11, 0)),
        ]);
        assert_eq!(comments_hidden_by(&classify(&raw(v)), Some(at(12, 0))), 0);
        let many: Vec<Value> = (0..1200)
            .map(|_| comment("alice", "User", at(11, 0)))
            .collect();
        let mut v = pr_json();
        v["comments"]["nodes"] = json!(many);
        assert_eq!(comments_hidden_by(&classify(&raw(v)), Some(at(12, 0))), 999);
    }

    // ── acknowledging threads (AT-1 .. AT-5) ──────────────────────────────

    /// An approved PR (checks none) whose only open item is one unresolved
    /// thread, started by `alice` at 11:00 (a review with one comment); the last
    /// push is 10:00.
    fn thread_pr() -> Value {
        let mut v = pr_json();
        v["latestOpinionatedReviews"] = json!({"nodes": [review_node("APPROVED", "bob")]});
        v["reviewThreads"] = json!({"totalCount": 1, "nodes": [{"isResolved": false}]});
        v["reviews"]["nodes"] = json!([review_event("alice", "User", at(11, 0), 1)]);
        v
    }

    /// What the engine does when it builds a row: the group and whether the
    /// threads count as acknowledged.
    fn group_with_ack(v: Value, ack: Option<DateTime<Utc>>) -> (Group, bool) {
        let c = classify(&raw(v));
        let acked = c.unresolved_threads > 0 && threads_acknowledged(&c, ack);
        let holding = if acked { 0 } else { c.unresolved_threads };
        let g = group_of(
            false,
            &c.checks,
            &c.review,
            new_comments_since(&c, ack),
            holding,
        );
        (g, acked)
    }

    #[test]
    fn at1_the_reported_case_leaves_needs_you_once_acknowledged() {
        assert_eq!(group_with_ack(thread_pr(), None), (Group::NeedsYou, false));
        assert_eq!(
            group_with_ack(thread_pr(), Some(at(11, 30))),
            (Group::Ready, true),
            "the comment and the thread are both dealt with"
        );
    }

    #[test]
    fn at2_a_review_with_comments_by_another_human_after_the_ack_brings_the_pr_back() {
        for (login, typename, back) in [
            ("alice", "User", true),
            (ME, "User", false),
            ("renovate[bot]", "Bot", false),
            ("dependabot", "User", false),
        ] {
            let mut v = thread_pr();
            v["reviews"]["nodes"] = json!([
                review_event("alice", "User", at(11, 0), 1),
                review_event(login, typename, at(12, 0), 1),
            ]);
            let want = if back {
                (Group::NeedsYou, false)
            } else {
                (Group::Ready, true)
            };
            assert_eq!(group_with_ack(v, Some(at(11, 30))), want, "{login}");
        }
    }

    #[test]
    fn at2_a_review_without_comments_after_the_ack_changes_nothing() {
        let mut v = thread_pr();
        v["reviews"]["nodes"] = json!([
            review_event("alice", "User", at(11, 0), 1),
            review_event("alice", "User", at(12, 0), 0),
        ]);
        assert_eq!(group_with_ack(v, Some(at(11, 30))), (Group::Ready, true));
    }

    #[test]
    fn an_issue_comment_after_the_ack_is_a_new_comment_but_not_thread_activity() {
        let mut v = thread_pr();
        v["comments"]["nodes"] = json!([comment("alice", "User", at(12, 0))]);
        let c = classify(&raw(v));
        assert!(threads_acknowledged(&c, Some(at(11, 30))));
        assert_eq!(new_comments_since(&c, Some(at(11, 30))), 1);
    }

    #[test]
    fn at3_a_new_thread_after_the_ack_returns_the_pr_also_after_a_later_push() {
        let mut v = thread_pr();
        v["reviewThreads"] =
            json!({"totalCount": 2, "nodes": [{"isResolved": false}, {"isResolved": false}]});
        v["reviews"]["nodes"] = json!([
            review_event("alice", "User", at(11, 0), 1),
            review_event("alice", "User", at(12, 0), 1),
        ]);
        assert_eq!(
            group_with_ack(v.clone(), Some(at(11, 30))),
            (Group::NeedsYou, false)
        );
        // A commit pushed after that review does not hide the thread again.
        v["commits"] =
            json!({"nodes": [{"commit": {"committedDate": ts(13, 0), "statusCheckRollup": null}}]});
        assert_eq!(
            group_with_ack(v, Some(at(11, 30))),
            (Group::NeedsYou, false),
            "the threads comparison ignores the last commit"
        );
    }

    #[test]
    fn at4_a_commit_acknowledges_nothing() {
        // Acknowledged, then a commit with no new comment: still out of Needs you.
        let mut v = thread_pr();
        v["commits"] =
            json!({"nodes": [{"commit": {"committedDate": ts(13, 0), "statusCheckRollup": null}}]});
        assert_eq!(
            group_with_ack(v.clone(), Some(at(11, 30))),
            (Group::Ready, true)
        );
        // Never acknowledged: the commit leaves the thread holding the PR.
        assert_eq!(group_with_ack(v, None), (Group::NeedsYou, false));
    }

    #[test]
    fn at5_resolving_the_last_thread_drops_the_reason_acknowledged_or_not() {
        let mut v = thread_pr();
        v["reviewThreads"] = json!({"totalCount": 1, "nodes": [{"isResolved": true}]});
        // The review's comment (11:00) is after the 10:00 push: a new comment
        // when nothing was acknowledged; the thread itself is no reason.
        let c = classify(&raw(v.clone()));
        assert_eq!(c.unresolved_threads, 0);
        assert_eq!(
            group_with_ack(v.clone(), Some(at(11, 30))),
            (Group::Ready, false)
        );
        v["reviews"]["nodes"] = json!([]);
        assert_eq!(group_with_ack(v, None), (Group::Ready, false));
    }

    #[test]
    fn at5_failing_checks_and_changes_requested_hold_whatever_was_acknowledged() {
        let mut changes = thread_pr();
        changes["latestOpinionatedReviews"] =
            json!({"nodes": [review_node("CHANGES_REQUESTED", "bob")]});
        assert_eq!(
            group_with_ack(changes, Some(at(11, 30))),
            (Group::NeedsYou, true),
            "the threads are acknowledged but changes requested holds the PR"
        );
        let c = classify(&raw(thread_pr()));
        assert_eq!(
            group_of(
                false,
                &checks_with(ChecksState::Failing, 1),
                &c.review,
                0,
                0
            ),
            Group::NeedsYou
        );
    }

    #[test]
    fn an_acknowledgement_never_exists_without_a_time() {
        let c = classify(&raw(thread_pr()));
        assert!(!threads_acknowledged(&c, None));
        // At the very moment of the review is not after it.
        assert!(threads_acknowledged(&c, Some(at(11, 0))));
    }

    #[test]
    fn the_new_comment_count_is_capped_at_999() {
        let many: Vec<Value> = (0..1200)
            .map(|_| comment("alice", "User", at(11, 0)))
            .collect();
        assert_eq!(new_comments(many, vec![]), 999);
        assert_eq!(
            new_comments(
                vec![],
                vec![review_event("alice", "User", at(11, 0), 4_000_000_000)]
            ),
            999,
            "a huge review comment count cannot overflow or exceed the cap"
        );
    }

    // ── threads ───────────────────────────────────────────────────────────

    #[test]
    fn unresolved_threads_are_counted_and_truncation_is_flagged_past_one_hundred() {
        let mut v = pr_json();
        let nodes: Vec<Value> = (0..100)
            .map(|i| json!({"isResolved": i % 4 == 0}))
            .collect();
        v["reviewThreads"] = json!({"totalCount": 100, "nodes": nodes});
        let c = classify(&raw(v.clone()));
        assert_eq!(c.unresolved_threads, 75);
        assert!(!c.threads_truncated, "100 of 100 is everything");

        v["reviewThreads"]["totalCount"] = json!(101);
        let c = classify(&raw(v));
        assert_eq!(c.unresolved_threads, 75, "only the first 100 are seen");
        assert!(c.threads_truncated, "101 threads: one was not read");

        let none = classify(&raw(pr_json()));
        assert_eq!(
            (none.unresolved_threads, none.threads_truncated),
            (0, false)
        );
    }

    // ── base branch ───────────────────────────────────────────────────────

    #[test]
    fn the_base_branch_is_shown_only_when_it_is_neither_main_nor_the_repos_default() {
        assert_eq!(base_ref_to_show("main", Some("main")), None);
        assert_eq!(
            base_ref_to_show("main", Some("develop")),
            None,
            "main is never shown"
        );
        assert_eq!(
            base_ref_to_show("develop", Some("develop")),
            None,
            "the default is not shown"
        );
        assert_eq!(
            base_ref_to_show("release/2026-11", Some("main")),
            Some("release/2026-11".to_string())
        );
        assert_eq!(
            base_ref_to_show("feature/base", None),
            Some("feature/base".to_string())
        );
        assert_eq!(base_ref_to_show("", Some("main")), None);

        let long = base_ref_to_show(&format!("b-{}", "x".repeat(400)), Some("main")).unwrap();
        assert!(
            long.chars().count() <= MAX_BASE_REF,
            "{}",
            long.chars().count()
        );

        let mut v = pr_json();
        v["baseRefName"] = json!("stack/base");
        assert_eq!(classify(&raw(v)).base_ref.as_deref(), Some("stack/base"));
        assert_eq!(classify(&raw(pr_json())).base_ref, None);
    }

    // ── lifecycle ─────────────────────────────────────────────────────────

    #[test]
    fn lifecycle_follows_merged_then_state() {
        let mut v = pr_json();
        assert_eq!(classify(&raw(v.clone())).lifecycle, Lifecycle::Open);
        v["state"] = json!("CLOSED");
        assert_eq!(classify(&raw(v.clone())).lifecycle, Lifecycle::Closed);
        v["state"] = json!("MERGED");
        assert_eq!(classify(&raw(v.clone())).lifecycle, Lifecycle::Merged);
        v["state"] = json!("CLOSED");
        v["merged"] = json!(true);
        assert_eq!(
            classify(&raw(v)).lifecycle,
            Lifecycle::Merged,
            "merged wins over closed"
        );
    }

    // ── groups ────────────────────────────────────────────────────────────

    fn checks_with(state: ChecksState, failed: u32) -> Checks {
        Checks {
            state,
            passed: 0,
            failed,
            pending: 0,
            failing_names: vec![],
        }
    }

    fn review_with(state: ReviewState) -> Review {
        Review {
            state,
            logins: vec![],
        }
    }

    #[test]
    fn a_draft_is_in_drafts_whatever_else_is_true() {
        let g = group_of(
            true,
            &checks_with(ChecksState::Failing, 3),
            &review_with(ReviewState::ChangesRequested),
            5,
            2,
        );
        assert_eq!(g, Group::Draft);
    }

    #[test]
    fn each_thing_that_needs_the_author_puts_the_pr_in_needs_you() {
        let ok = checks_with(ChecksState::Passing, 0);
        let none = review_with(ReviewState::None);
        assert_eq!(
            group_of(false, &checks_with(ChecksState::Failing, 1), &none, 0, 0),
            Group::NeedsYou,
            "a failing check"
        );
        assert_eq!(
            group_of(
                false,
                &ok,
                &review_with(ReviewState::ChangesRequested),
                0,
                0
            ),
            Group::NeedsYou,
            "changes requested"
        );
        assert_eq!(
            group_of(false, &ok, &none, 1, 0),
            Group::NeedsYou,
            "a new comment"
        );
        assert_eq!(
            group_of(false, &ok, &none, 0, 1),
            Group::NeedsYou,
            "an unresolved thread"
        );
        assert_eq!(
            group_of(false, &ok, &review_with(ReviewState::Approved), 0, 1),
            Group::NeedsYou,
            "approval does not outrank an open thread"
        );
        assert_eq!(
            group_of(
                false,
                &checks_with(ChecksState::Failing, 1),
                &review_with(ReviewState::Approved),
                0,
                0
            ),
            Group::NeedsYou,
            "approved but red"
        );
    }

    #[test]
    fn approved_with_passing_or_no_checks_is_ready_and_everything_else_waits() {
        let approved = review_with(ReviewState::Approved);
        assert_eq!(
            group_of(
                false,
                &checks_with(ChecksState::Passing, 0),
                &approved,
                0,
                0
            ),
            Group::Ready
        );
        assert_eq!(
            group_of(false, &checks_with(ChecksState::None, 0), &approved, 0, 0),
            Group::Ready
        );
        assert_eq!(
            group_of(
                false,
                &checks_with(ChecksState::Pending, 0),
                &approved,
                0,
                0
            ),
            Group::Waiting,
            "approved while checks still run"
        );
        for r in [ReviewState::ReviewRequested, ReviewState::None] {
            for c in [
                ChecksState::Passing,
                ChecksState::Pending,
                ChecksState::None,
            ] {
                assert_eq!(
                    group_of(false, &checks_with(c, 0), &review_with(r), 0, 0),
                    Group::Waiting,
                    "{r:?} / {c:?}"
                );
            }
        }
    }

    // ── a whole answer ────────────────────────────────────────────────────

    #[test]
    fn a_whole_answer_is_classified_end_to_end() {
        let mut v = with_contexts(vec![check_run("lint", "COMPLETED", Some("SUCCESS"))]);
        v["latestOpinionatedReviews"]["nodes"] = json!([review_node("APPROVED", "alice")]);
        v["comments"]["nodes"] = json!([comment("bob", "User", at(11, 0))]);
        v["baseRefName"] = json!("release");
        let c = classify(&raw(v));
        assert_eq!(c.checks.state, ChecksState::Passing);
        assert_eq!(c.review.state, ReviewState::Approved);
        assert_eq!(new_comments_since(&c, None), 1);
        assert_eq!(c.base_ref.as_deref(), Some("release"));
        assert_eq!(c.lifecycle, Lifecycle::Open);
    }

    // ── more checks than the query reads ──────────────────────────────────

    /// A rollup over `total` checks of which only `nodes` came back, whose own
    /// verdict is `state`.
    fn rollup_of(state: Option<&str>, total: usize, nodes: Vec<Value>) -> Checks {
        let mut v = pr_json();
        let mut rollup = json!({"contexts": {"totalCount": total, "nodes": nodes}});
        if let Some(state) = state {
            rollup["state"] = json!(state);
        }
        v["commits"]["nodes"][0]["commit"]["statusCheckRollup"] = rollup;
        classify(&raw(v)).checks
    }

    fn hundred_passing() -> Vec<Value> {
        (0..100)
            .map(|i| check_run(&format!("job-{i}"), "COMPLETED", Some("SUCCESS")))
            .collect()
    }

    #[test]
    fn a_failure_past_the_first_hundred_checks_is_not_shown_as_passing() {
        for state in ["FAILURE", "ERROR", "failure"] {
            let c = rollup_of(Some(state), 150, hundred_passing());
            assert_eq!(c.state, ChecksState::Failing, "{state}");
        }
    }

    #[test]
    fn a_check_still_running_past_the_first_hundred_is_not_shown_as_passing() {
        for state in ["PENDING", "EXPECTED"] {
            let c = rollup_of(Some(state), 150, hundred_passing());
            assert_eq!(c.state, ChecksState::Pending, "{state}");
        }
    }

    #[test]
    fn a_rollup_that_says_success_over_more_checks_than_were_read_is_passing() {
        let c = rollup_of(Some("SUCCESS"), 150, hundred_passing());
        assert_eq!(c.state, ChecksState::Passing);
    }

    #[test]
    fn the_rollup_never_makes_what_was_read_look_better() {
        let mut nodes = hundred_passing();
        nodes[3] = check_run("broken", "COMPLETED", Some("FAILURE"));
        let c = rollup_of(Some("SUCCESS"), 150, nodes);
        assert_eq!(
            c.state,
            ChecksState::Failing,
            "a failure that was read stays"
        );

        let mut nodes = hundred_passing();
        nodes[3] = check_run("slow", "IN_PROGRESS", None);
        let c = rollup_of(Some("SUCCESS"), 150, nodes);
        assert_eq!(c.state, ChecksState::Pending);
    }

    #[test]
    fn a_rollup_state_that_is_missing_or_unknown_changes_nothing_when_truncated() {
        for state in [None, Some("SOMETHING_NEW"), Some("")] {
            let c = rollup_of(state, 150, hundred_passing());
            assert_eq!(c.state, ChecksState::Passing, "{state:?}");
        }
    }

    #[test]
    fn when_every_check_was_read_the_rollups_own_state_is_ignored() {
        // Three checks, all read, all passing: the rollup's word adds nothing.
        let three = || {
            vec![
                check_run("a", "COMPLETED", Some("SUCCESS")),
                check_run("b", "COMPLETED", Some("SUCCESS")),
                check_run("c", "COMPLETED", Some("SKIPPED")),
            ]
        };
        for state in ["FAILURE", "PENDING", "ERROR"] {
            let c = rollup_of(Some(state), 3, three());
            assert_eq!(c.state, ChecksState::Passing, "{state}");
        }
        // Exactly a hundred read of a hundred: not truncated either.
        let c = rollup_of(Some("FAILURE"), 100, hundred_passing());
        assert_eq!(c.state, ChecksState::Passing);
    }

    #[test]
    fn a_rollup_with_no_checks_read_and_a_truncated_count_still_takes_the_rollups_word() {
        let c = rollup_of(Some("FAILURE"), 150, Vec::new());
        assert_eq!(c.state, ChecksState::Failing);
    }

    #[test]
    fn a_fork_pr_is_decoded_as_cross_repository_and_the_field_is_optional() {
        let mut v = pr_json();
        assert!(
            !raw(v.clone()).is_cross_repository,
            "absent means not a fork"
        );
        v["isCrossRepository"] = json!(true);
        assert!(raw(v).is_cross_repository);
    }

    // ── how a PR goes in: the BASE branch's queue decides ────────────────────

    /// What one read of a queue field can say.
    #[derive(Clone, Copy, Debug)]
    enum Read {
        /// The field is missing from GitHub's answer: could not be read.
        Unreadable,
        /// `null`: no queue.
        NoQueue,
        /// A queue.
        Queue,
    }

    fn queue_value(r: Read) -> Option<Value> {
        match r {
            Read::Unreadable => None,
            Read::NoQueue => Some(Value::Null),
            Read::Queue => Some(json!({"id": "MQ_x"})),
        }
    }

    /// A PR on `base` (the repo's default branch is `main`); `pr_field` is the
    /// PR's own `mergeQueue`, `base_read` is the base branch's queue as read the
    /// way the daemon reads it (`repository.mergeQueue` for the default branch,
    /// the second request for any other).
    fn pr_on(base: &str, pr_field: Read, base_read: Read) -> RawPr {
        let mut v = pr_json();
        v["baseRefName"] = json!(base);
        if let Some(q) = queue_value(pr_field) {
            v["mergeQueue"] = q;
        }
        let mut pr = if base == "main" {
            if let Some(q) = queue_value(base_read) {
                v["repository"]["mergeQueue"] = q;
            }
            raw(v)
        } else {
            raw(v)
        };
        if base != "main" {
            pr.base_branch_queue = queue_value(base_read).map(|q| {
                if q.is_null() {
                    None
                } else {
                    Some(RawMergeQueue { id: "MQ_b".into() })
                }
            });
        }
        pr
    }

    #[test]
    fn how_a_pr_goes_in_follows_its_base_branchs_queue_checked_against_the_prs_own_field() {
        use MergeVia::{Direct, Queue};
        use Read::{NoQueue, Queue as Q, Unreadable};
        // (base branch's queue, the PR's own field) -> how it goes in
        let table = [
            (Unreadable, Unreadable, None),
            (Unreadable, NoQueue, None),
            (Unreadable, Q, None),
            // No queue on the base: direct, even when the PR's field says a queue
            // (that is `main`'s queue, answered for a PR stacked on another branch).
            (NoQueue, Unreadable, None),
            (NoQueue, NoQueue, Some(Direct)),
            (NoQueue, Q, Some(Direct)),
            // A queue on the base needs the PR's field to agree; if not, we don't know.
            (Q, Unreadable, None),
            (Q, NoQueue, None),
            (Q, Q, Some(Queue)),
        ];
        for base in ["main", "merge/stacked"] {
            for (base_read, pr_field, want) in table {
                let pr = pr_on(base, pr_field, base_read);
                assert_eq!(
                    pr.merge_via(),
                    want,
                    "base {base}: base queue {base_read:?}, PR field {pr_field:?}"
                );
            }
        }
    }

    #[test]
    fn a_queue_with_no_id_is_not_a_queue_we_can_act_on() {
        // An odd shape from GitHub on either read is unknown, never a guess.
        let mut v = pr_json();
        v["mergeQueue"] = json!({"id": "MQ_x"});
        v["repository"]["mergeQueue"] = json!({});
        assert_eq!(raw(v).merge_via(), None, "base queue without an id");
        let mut v = pr_json();
        v["mergeQueue"] = json!({});
        v["repository"]["mergeQueue"] = Value::Null;
        assert_eq!(raw(v).merge_via(), None, "PR queue without an id");
    }

    #[test]
    fn the_default_branchs_queue_is_read_from_the_repository_and_another_base_needs_the_second_read(
    ) {
        // On `main` the first answer carries the base queue: nothing else to read.
        let on_main = pr_on("main", Read::Queue, Read::Queue);
        assert!(!on_main.needs_base_queue_read());
        // On another base, a queue on `main` says nothing about it: with no
        // second read the base queue is unknown, whatever `main` has.
        let mut v = pr_json();
        v["baseRefName"] = json!("merge/stacked");
        v["mergeQueue"] = json!({"id": "MQ_x"});
        v["repository"]["mergeQueue"] = json!({"id": "MQ_main"});
        let stacked = raw(v);
        assert!(stacked.needs_base_queue_read());
        assert_eq!(stacked.merge_via(), None, "main's queue is not its queue");
        // Only an open PR needs it.
        let mut closed = stacked.clone();
        closed.state = "CLOSED".into();
        assert!(!closed.needs_base_queue_read());
    }
}
