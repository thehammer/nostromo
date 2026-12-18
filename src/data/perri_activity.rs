//! What happened on a PR after the operator's last review: did the author
//! respond, and did anyone else review?
//!
//! The queue used to read "the PR's `updated_at` moved" as "the author
//! responded", which also fired on the operator's own later comment, another
//! reviewer's review and any bot comment.  This module reads the PR's review
//! and timeline facts and derives the two answers properly.
//!
//! The query never asks for comment text — only actors, kinds and times.

use serde::Deserialize;
use tracing::debug;

use crate::data::{
    github_client::GithubClient,
    perri_queue_native::{api_base, base_headers},
    perri_queue_targeted::{logins_match, normalise_login},
};

/// One PR's review activity.  No `body`, `bodyText` or comment text anywhere.
///
/// `$bot` gates the commit read: only a bot author's PR needs to know whether
/// someone else pushed to the branch.
pub const PR_ACTIVITY_QUERY: &str = r#"query PrActivity($owner: String!, $name: String!, $number: Int!, $bot: Boolean!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      headRefOid
      headRefName
      isDraft
      state
      merged
      author { login __typename }
      reviews(last: 100) {
        nodes { state submittedAt author { login __typename } commit { oid } }
      }
      timelineItems(last: 100, itemTypes: [ISSUE_COMMENT, PULL_REQUEST_REVIEW, HEAD_REF_FORCE_PUSHED_EVENT, REVIEW_DISMISSED_EVENT, READY_FOR_REVIEW_EVENT, CONVERT_TO_DRAFT_EVENT, REVIEW_REQUESTED_EVENT, MENTIONED_EVENT]) {
        nodes {
          __typename
          ... on IssueComment { author { login __typename } createdAt }
          ... on PullRequestReview { author { login __typename } submittedAt }
          ... on HeadRefForcePushedEvent { actor { login __typename } createdAt }
          ... on ReviewDismissedEvent { createdAt review { author { login __typename } } }
          ... on ReadyForReviewEvent { actor { login __typename } createdAt }
          ... on ConvertToDraftEvent { actor { login __typename } createdAt }
          ... on ReviewRequestedEvent {
            createdAt
            requestedReviewer { __typename ... on User { login } ... on Team { slug databaseId } }
          }
          ... on MentionedEvent { actor { login __typename } createdAt }
        }
      }
      commits(last: 100) @include(if: $bot) {
        totalCount
        nodes { commit { oid signature { isValid wasSignedByGitHub } authors(first: 5) { totalCount nodes { name email user { login } } } } }
      }
    }
  }
}"#;

/// The operator's newest review on the PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MyReview {
    pub state: String,
    pub submitted_at: String,
    pub commit_oid: String,
}

/// The facts the queue derives from a PR's activity since the operator's last
/// review.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActivityFacts {
    /// The author pushed, commented or replied after the operator's review.
    pub author_responded: bool,
    /// Another human reviewed after the operator's review.
    pub others_reviewed: bool,
    pub my_last_review: Option<MyReview>,
    /// My review was dismissed after it was made.
    pub review_dismissed: bool,
    /// The PR went from draft to ready after my last review.
    pub ready_again: bool,
    /// A review was requested of me after my last review.
    pub rerequested: bool,
    /// A review was requested of a team (database ids) after my last review;
    /// the rules check them against the operator's teams.
    pub rerequested_teams: Vec<String>,
    /// I was mentioned after my last review.  GitHub records the mentioned user
    /// as the `MentionedEvent` actor; no comment text is ever read.
    pub mentioned_me: bool,
    /// Another human requested changes after my last review.
    pub others_requested_changes: bool,
    pub my_last_verdict: MyLastVerdict,
    /// The commit my newest review was made on; empty when none.
    pub my_last_reviewed_head: String,
    /// The PR's head when the facts were read.
    pub head_oid: String,
    /// A commit by someone other than the bot author is on a bot PR's branch.
    /// `None` when not asked, or when the branch has more than 100 commits.
    pub foreign_commits: Option<bool>,
    /// Every review request in the timeline the read saw, as `(who, when)`:
    /// `who` is a login or `team:<database id>`, `when` RFC 3339 (empty when
    /// GitHub gave no time).  Whether or
    /// not I reviewed: a manual state is cleared by a request made after it
    /// was set.
    pub review_requests: Vec<(String, String)>,
    /// When I was mentioned (RFC 3339; empty when GitHub gave no time),
    /// whether or not I reviewed: a manual
    /// state is cleared by a mention made after it was set.
    pub mentions: Vec<String>,
    /// What the same read said about the PR's own state.
    pub is_draft: bool,
    pub closed_or_merged: bool,
    pub head_ref: String,
}

/// The operator's newest verdict, as the review says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MyLastVerdict {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    #[default]
    None,
}

impl MyLastVerdict {
    fn from_state(state: &str) -> Self {
        match state {
            "APPROVED" => Self::Approved,
            "CHANGES_REQUESTED" => Self::ChangesRequested,
            "COMMENTED" => Self::Commented,
            "DISMISSED" => Self::Dismissed,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineKind {
    IssueComment,
    Review,
    ForcePush,
    /// `actor` is the dismissed review's author.
    ReviewDismissed,
    ReadyForReview,
    ConvertToDraft,
    /// `actor` is the requested reviewer: a login, or `team:<id>` (the team's
    /// database id, which is what the rule path's membership cache is keyed by).
    ReviewRequested,
    /// `actor` is the mentioned user.
    Mentioned,
}

/// One timeline entry: who did what, and when.
#[derive(Debug, Clone)]
pub struct TimelineEvent {
    pub kind: TimelineKind,
    /// REST-shaped login; empty when GitHub gave none.
    pub actor: String,
    pub at: String,
}

/// One review on the PR.
#[derive(Debug, Clone)]
pub struct ReviewEntry {
    pub state: String,
    pub submitted_at: Option<String>,
    /// REST-shaped login.
    pub author: String,
    pub author_is_bot: bool,
    pub commit_oid: String,
}

fn epoch(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|d| d.timestamp())
}

impl ActivityFacts {
    /// Derive the facts.  `me` is the operator, `author` the PR's author, and
    /// `head_oid` the PR's current head commit.  With no review by `me` both
    /// answers are false.  Comparisons are strict (`>`): a comment in the same
    /// second as the review does not count; a push in that second is still
    /// caught by the head check.  Comments are judged by `createdAt` only, so
    /// an edit of an old comment never counts.
    pub fn compute(
        timeline: &[TimelineEvent],
        reviews: &[ReviewEntry],
        head_oid: &str,
        me: &str,
        author: &str,
    ) -> ActivityFacts {
        let mine = reviews
            .iter()
            .filter(|r| logins_match(&r.author, me))
            .filter_map(|r| Some((epoch(r.submitted_at.as_deref()?)?, r)))
            .max_by_key(|(t, _)| *t);
        let review_requests: Vec<(String, String)> = timeline
            .iter()
            .filter(|e| e.kind == TimelineKind::ReviewRequested && !e.actor.is_empty())
            .map(|e| (e.actor.clone(), e.at.clone()))
            .collect();
        let mentions: Vec<String> = timeline
            .iter()
            .filter(|e| {
                e.kind == TimelineKind::Mentioned
                    && !e.actor.is_empty()
                    && logins_match(&e.actor, me)
            })
            .map(|e| e.at.clone())
            .collect();
        let Some((t, review)) = mine else {
            return ActivityFacts {
                head_oid: head_oid.to_owned(),
                review_requests,
                mentions,
                ..ActivityFacts::default()
            };
        };
        let after = |ts: &str| epoch(ts).is_some_and(|e| e > t);

        let new_commits =
            !head_oid.is_empty() && !review.commit_oid.is_empty() && head_oid != review.commit_oid;
        let author_event = timeline.iter().any(|e| {
            matches!(
                e.kind,
                TimelineKind::IssueComment | TimelineKind::Review | TimelineKind::ForcePush
            ) && !e.actor.is_empty()
                && logins_match(&e.actor, author)
                && after(&e.at)
        });
        let author_review = reviews.iter().any(|r| {
            logins_match(&r.author, author) && r.submitted_at.as_deref().is_some_and(after)
        });
        let human_other_after = |r: &&ReviewEntry| {
            !r.author_is_bot
                && !logins_match(&r.author, me)
                && !logins_match(&r.author, author)
                && r.submitted_at.as_deref().is_some_and(after)
        };
        let others_reviewed = reviews.iter().any(|r| human_other_after(&r));
        let others_requested_changes = reviews
            .iter()
            .filter(human_other_after)
            .any(|r| r.state == "CHANGES_REQUESTED");

        let event_after = |kind: TimelineKind, pred: &dyn Fn(&str) -> bool| {
            timeline
                .iter()
                .any(|e| e.kind == kind && after(&e.at) && pred(&e.actor))
        };
        let mine_actor = |a: &str| !a.is_empty() && logins_match(a, me);
        let rerequested_teams: Vec<String> = timeline
            .iter()
            .filter(|e| e.kind == TimelineKind::ReviewRequested && after(&e.at))
            .filter_map(|e| e.actor.strip_prefix("team:"))
            .map(str::to_ascii_lowercase)
            .collect();

        ActivityFacts {
            author_responded: new_commits || author_event || author_review,
            others_reviewed,
            my_last_review: Some(MyReview {
                state: review.state.clone(),
                submitted_at: review.submitted_at.clone().unwrap_or_default(),
                commit_oid: review.commit_oid.clone(),
            }),
            review_dismissed: event_after(TimelineKind::ReviewDismissed, &mine_actor),
            ready_again: event_after(TimelineKind::ReadyForReview, &|_| true),
            rerequested: event_after(TimelineKind::ReviewRequested, &mine_actor),
            rerequested_teams,
            mentioned_me: event_after(TimelineKind::Mentioned, &mine_actor),
            others_requested_changes,
            my_last_verdict: MyLastVerdict::from_state(&review.state),
            my_last_reviewed_head: review.commit_oid.clone(),
            head_oid: head_oid.to_owned(),
            review_requests,
            mentions,
            ..ActivityFacts::default()
        }
    }
}

/// Read one PR's activity and derive the facts.  `None` on any failure; the
/// caller falls back to the coarse `updated_at` rule.  Logs nothing but the
/// failure kind.
pub async fn fetch_activity(
    client: &GithubClient,
    repo: &str,
    number: u64,
    me: &str,
    bot_author: bool,
) -> Option<ActivityFacts> {
    let (owner, name) = repo.split_once('/')?;
    let payload = serde_json::json!({
        "query": PR_ACTIVITY_QUERY,
        "variables": { "owner": owner, "name": name, "number": number, "bot": bot_author },
    });
    let resp = client
        .http
        .post(format!("{}/graphql", api_base()))
        .headers(base_headers(client))
        .json(&payload)
        .send()
        .await
        .map_err(|_| debug!("perri activity: request failed"))
        .ok()?;
    if !resp.status().is_success() {
        debug!(status = %resp.status(), "perri activity: non-2xx");
        return None;
    }
    let body = resp.text().await.ok()?;
    parse_activity(&body, me)
}

pub fn parse_activity(body: &str, me: &str) -> Option<ActivityFacts> {
    let parsed: GqlResponse = serde_json::from_str(body)
        .map_err(|_| debug!("perri activity: unparseable"))
        .ok()?;
    if parsed.errors.as_ref().is_some_and(|e| !e.is_empty()) {
        debug!("perri activity: graphql errors");
        return None;
    }
    let pr = parsed.data?.repository?.pull_request?;
    let author = pr.author.as_ref().map(actor_login).unwrap_or_default();

    let reviews: Vec<ReviewEntry> = pr
        .reviews
        .and_then(|r| r.nodes)
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let a = n.author?;
            Some(ReviewEntry {
                state: n.state,
                submitted_at: n.submitted_at,
                author_is_bot: a.typename.as_deref() == Some("Bot"),
                author: actor_login(&a),
                commit_oid: n.commit.map(|c| c.oid).unwrap_or_default(),
            })
        })
        .collect();

    // The query always asks for the timeline: an answer without it is no
    // answer, and "nothing happened" must not be read from one.
    let Some(timeline_nodes) = pr.timeline_items.and_then(|t| t.nodes) else {
        debug!("perri activity: the answer carries no timeline");
        return None;
    };
    let timeline: Vec<TimelineEvent> = timeline_nodes
        .into_iter()
        .flatten()
        .filter_map(timeline_event)
        .collect();

    // The reviews window is the last 100 entries, and every reply in a review
    // thread counts as one.  A full window with no review of ours in it means
    // the window missed it: the facts are unknown, never "no activity".
    let has_mine = reviews.iter().any(|r| {
        logins_match(&r.author, me) && r.submitted_at.as_deref().and_then(epoch).is_some()
    });
    if !has_mine && reviews.len() >= 100 {
        debug!("perri activity: no review by the operator in a full window");
        return None;
    }

    let mut facts = ActivityFacts::compute(&timeline, &reviews, &pr.head_ref_oid, me, &author);
    facts.is_draft = pr.is_draft;
    facts.closed_or_merged = pr.state.as_deref().is_some_and(|s| s != "OPEN") || pr.merged;
    facts.head_ref = pr.head_ref_name;
    facts.foreign_commits = pr.commits.and_then(foreign_commits);
    Some(facts)
}

/// Is someone other than dependabot on the branch?  `None` when it cannot be
/// told: past 100 commits (the window cannot show them all), an answer with no
/// commits, or a commit whose author is not identifiable at all.
///
/// A commit counts as dependabot's only when its author is identifiable as the
/// bot **and** GitHub itself signed it.  The author is read from whichever the
/// answer carries (`GitActor.user` is probably null for a bot, so the login is
/// not the only way): the resolved login, else the commit's email (the
/// dependabot no-reply address).  A login or an email that is somebody else's
/// makes the commit foreign whatever the name says, and a name alone never
/// makes one the bot's (it is unknown).  Emails are whatever the pusher typed,
/// so the signature is what stops a contributor passing as the bot; an
/// unsigned commit is foreign, which holds the row, and a co-author who is not
/// the bot makes the commit foreign.  A commit with nothing to identify its author makes the answer
/// unknown, which shows the row.
fn foreign_commits(c: GqlCommits) -> Option<bool> {
    let nodes = c.nodes?;
    if c.total_count > 100 || nodes.len() < c.total_count as usize {
        return None;
    }
    let mut unknown = false;
    for n in nodes {
        match commit_kind(n.and_then(|n| n.commit)) {
            CommitKind::Foreign => return Some(true),
            CommitKind::Unknown => unknown = true,
            CommitKind::Bot => {}
        }
    }
    (!unknown).then_some(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitKind {
    Bot,
    Foreign,
    Unknown,
}

fn commit_kind(commit: Option<GqlCommit>) -> CommitKind {
    let Some(commit) = commit else {
        return CommitKind::Unknown;
    };
    let authors_total = commit.authors.as_ref().map_or(0, |a| a.total_count);
    let authors = commit.authors.and_then(|a| a.nodes).unwrap_or_default();
    if authors.is_empty() || (authors.len() as u64) < authors_total {
        return CommitKind::Unknown;
    }
    let mut kind = CommitKind::Bot;
    for a in authors {
        match a.map_or(CommitKind::Unknown, |a| author_kind(&a)) {
            CommitKind::Foreign => return CommitKind::Foreign,
            CommitKind::Unknown => kind = CommitKind::Unknown,
            CommitKind::Bot => {}
        }
    }
    let signed = commit
        .signature
        .is_some_and(|s| s.is_valid && s.was_signed_by_github);
    match kind {
        CommitKind::Bot if !signed => CommitKind::Foreign,
        k => k,
    }
}

fn author_kind(a: &GqlGitActor) -> CommitKind {
    fn said(s: &Option<String>) -> Option<&str> {
        s.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    let verdict = |is_bot: bool| {
        if is_bot {
            CommitKind::Bot
        } else {
            CommitKind::Foreign
        }
    };
    if let Some(login) = a
        .user
        .as_ref()
        .map(|u| u.login.trim())
        .filter(|l| !l.is_empty())
    {
        return verdict(crate::data::perri_curation::dependabot::is_dependabot(
            login,
        ));
    }
    if let Some(email) = said(&a.email) {
        return verdict(is_dependabot_email(email));
    }
    // A name alone is whatever the pusher typed: it can rule a commit out (it is
    // somebody else's) but never in.
    if let Some(name) = said(&a.name) {
        return if crate::data::perri_curation::dependabot::is_dependabot(name) {
            CommitKind::Unknown
        } else {
            CommitKind::Foreign
        };
    }
    CommitKind::Unknown
}

/// Dependabot's GitHub noreply address: its numeric id and name, or the bare
/// name.  Any other id is somebody else's address (a collaborator can make a
/// GitHub-signed commit with an arbitrary noreply email), so it is foreign.
fn is_dependabot_email(email: &str) -> bool {
    matches!(
        email.to_ascii_lowercase().as_str(),
        "49699333+dependabot[bot]@users.noreply.github.com"
            | "dependabot[bot]@users.noreply.github.com"
    )
}

fn actor_login(a: &GqlActor) -> String {
    normalise_login(&a.login, a.typename.as_deref().unwrap_or(""))
}

fn timeline_event(n: GqlTimelineNode) -> Option<TimelineEvent> {
    let actor_of = |a: &Option<GqlActor>| a.as_ref().map(actor_login);
    let (kind, actor, at) = match n.typename.as_str() {
        "IssueComment" => (
            TimelineKind::IssueComment,
            actor_of(&n.author),
            n.created_at,
        ),
        "PullRequestReview" => (TimelineKind::Review, actor_of(&n.author), n.submitted_at),
        "HeadRefForcePushedEvent" => (TimelineKind::ForcePush, actor_of(&n.actor), n.created_at),
        "ReviewDismissedEvent" => (
            TimelineKind::ReviewDismissed,
            n.review.as_ref().and_then(|r| actor_of(&r.author)),
            n.created_at,
        ),
        "ReadyForReviewEvent" => (
            TimelineKind::ReadyForReview,
            actor_of(&n.actor),
            n.created_at,
        ),
        "ConvertToDraftEvent" => (
            TimelineKind::ConvertToDraft,
            actor_of(&n.actor),
            n.created_at,
        ),
        "ReviewRequestedEvent" => (
            TimelineKind::ReviewRequested,
            n.requested_reviewer
                .as_ref()
                .and_then(|r| match (r.login.as_deref(), r.database_id) {
                    (Some(l), _) if !l.is_empty() => Some(l.to_owned()),
                    (_, Some(id)) => Some(format!("team:{id}")),
                    _ => None,
                }),
            n.created_at,
        ),
        "MentionedEvent" => (TimelineKind::Mentioned, actor_of(&n.actor), n.created_at),
        _ => return None,
    };
    // A request or a mention with no time is kept with an empty one: it puts
    // a manual state in doubt (shown) rather than vanish.  It never counts as
    // after my review (an empty time is never "after").
    let at = match kind {
        TimelineKind::ReviewRequested | TimelineKind::Mentioned => at.unwrap_or_default(),
        _ => at?,
    };
    Some(TimelineEvent {
        kind,
        actor: actor.unwrap_or_default(),
        at,
    })
}

#[derive(Deserialize)]
struct GqlResponse {
    #[serde(default)]
    data: Option<GqlData>,
    #[serde(default)]
    errors: Option<Vec<serde_json::Value>>,
}

#[derive(Deserialize)]
struct GqlData {
    #[serde(default)]
    repository: Option<GqlRepository>,
}

#[derive(Deserialize)]
struct GqlRepository {
    #[serde(default, rename = "pullRequest")]
    pull_request: Option<GqlPr>,
}

#[derive(Deserialize)]
struct GqlPr {
    #[serde(default, rename = "headRefOid")]
    head_ref_oid: String,
    #[serde(default, rename = "headRefName")]
    head_ref_name: String,
    #[serde(default, rename = "isDraft")]
    is_draft: bool,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    commits: Option<GqlCommits>,
    #[serde(default)]
    author: Option<GqlActor>,
    #[serde(default)]
    reviews: Option<GqlReviews>,
    #[serde(default, rename = "timelineItems")]
    timeline_items: Option<GqlTimeline>,
}

#[derive(Deserialize)]
struct GqlActor {
    #[serde(default)]
    login: String,
    #[serde(default, rename = "__typename")]
    typename: Option<String>,
}

#[derive(Deserialize)]
struct GqlReviews {
    #[serde(default)]
    nodes: Option<Vec<Option<GqlReviewNode>>>,
}

#[derive(Deserialize)]
struct GqlReviewNode {
    #[serde(default)]
    state: String,
    #[serde(default, rename = "submittedAt")]
    submitted_at: Option<String>,
    #[serde(default)]
    author: Option<GqlActor>,
    #[serde(default)]
    commit: Option<GqlOid>,
}

#[derive(Deserialize)]
struct GqlOid {
    #[serde(default)]
    oid: String,
}

#[derive(Deserialize)]
struct GqlTimeline {
    #[serde(default)]
    nodes: Option<Vec<Option<GqlTimelineNode>>>,
}

#[derive(Deserialize)]
struct GqlTimelineNode {
    #[serde(default, rename = "__typename")]
    typename: String,
    #[serde(default)]
    author: Option<GqlActor>,
    #[serde(default)]
    actor: Option<GqlActor>,
    #[serde(default, rename = "createdAt")]
    created_at: Option<String>,
    #[serde(default, rename = "submittedAt")]
    submitted_at: Option<String>,
    #[serde(default)]
    review: Option<GqlDismissedReview>,
    #[serde(default, rename = "requestedReviewer")]
    requested_reviewer: Option<GqlRequested>,
}

#[derive(Deserialize)]
struct GqlDismissedReview {
    #[serde(default)]
    author: Option<GqlActor>,
}

#[derive(Deserialize)]
struct GqlRequested {
    #[serde(default)]
    login: Option<String>,
    #[serde(default, rename = "databaseId")]
    database_id: Option<u64>,
}

#[derive(Deserialize)]
struct GqlCommits {
    #[serde(default, rename = "totalCount")]
    total_count: u64,
    #[serde(default)]
    nodes: Option<Vec<Option<GqlCommitNode>>>,
}

#[derive(Deserialize)]
struct GqlCommitNode {
    #[serde(default)]
    commit: Option<GqlCommit>,
}

#[derive(Deserialize)]
struct GqlCommit {
    #[serde(default)]
    authors: Option<GqlGitActors>,
    #[serde(default)]
    signature: Option<GqlSignature>,
}

#[derive(Deserialize)]
struct GqlSignature {
    #[serde(default, rename = "isValid")]
    is_valid: bool,
    #[serde(default, rename = "wasSignedByGitHub")]
    was_signed_by_github: bool,
}

#[derive(Deserialize)]
struct GqlGitActors {
    #[serde(default, rename = "totalCount")]
    total_count: u64,
    #[serde(default)]
    nodes: Option<Vec<Option<GqlGitActor>>>,
}

#[derive(Deserialize)]
struct GqlGitActor {
    #[serde(default)]
    user: Option<GqlGitUser>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
struct GqlGitUser {
    #[serde(default)]
    login: String,
}
