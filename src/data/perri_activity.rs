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
pub const PR_ACTIVITY_QUERY: &str = r#"query PrActivity($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      headRefOid
      author { login __typename }
      reviews(last: 100) {
        nodes { state submittedAt author { login __typename } commit { oid } }
      }
      timelineItems(last: 100, itemTypes: [ISSUE_COMMENT, PULL_REQUEST_REVIEW, PULL_REQUEST_COMMIT, HEAD_REF_FORCE_PUSHED_EVENT]) {
        nodes {
          __typename
          ... on IssueComment { author { login __typename } createdAt }
          ... on PullRequestReview { author { login __typename } submittedAt }
          ... on PullRequestCommit { commit { committedDate author { user { login } } } }
          ... on HeadRefForcePushedEvent { actor { login __typename } createdAt }
        }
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineKind {
    IssueComment,
    Review,
    Commit,
    ForcePush,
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
    /// answers are false.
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
        let Some((t, review)) = mine else {
            return ActivityFacts::default();
        };
        let after = |ts: &str| epoch(ts).is_some_and(|e| e > t);

        let new_commits =
            !head_oid.is_empty() && !review.commit_oid.is_empty() && head_oid != review.commit_oid;
        let author_event = timeline
            .iter()
            .any(|e| !e.actor.is_empty() && logins_match(&e.actor, author) && after(&e.at));
        let author_review = reviews.iter().any(|r| {
            logins_match(&r.author, author) && r.submitted_at.as_deref().is_some_and(after)
        });
        let others_reviewed = reviews.iter().any(|r| {
            !r.author_is_bot
                && !logins_match(&r.author, me)
                && !logins_match(&r.author, author)
                && r.submitted_at.as_deref().is_some_and(after)
        });

        ActivityFacts {
            author_responded: new_commits || author_event || author_review,
            others_reviewed,
            my_last_review: Some(MyReview {
                state: review.state.clone(),
                submitted_at: review.submitted_at.clone().unwrap_or_default(),
                commit_oid: review.commit_oid.clone(),
            }),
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
) -> Option<ActivityFacts> {
    let (owner, name) = repo.split_once('/')?;
    let payload = serde_json::json!({
        "query": PR_ACTIVITY_QUERY,
        "variables": { "owner": owner, "name": name, "number": number },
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

fn parse_activity(body: &str, me: &str) -> Option<ActivityFacts> {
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

    let timeline: Vec<TimelineEvent> = pr
        .timeline_items
        .and_then(|t| t.nodes)
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(timeline_event)
        .collect();

    Some(ActivityFacts::compute(
        &timeline,
        &reviews,
        &pr.head_ref_oid,
        me,
        &author,
    ))
}

fn actor_login(a: &GqlActor) -> String {
    normalise_login(&a.login, a.typename.as_deref().unwrap_or(""))
}

fn timeline_event(n: GqlTimelineNode) -> Option<TimelineEvent> {
    let (kind, actor, at) = match n.typename.as_str() {
        "IssueComment" => (
            TimelineKind::IssueComment,
            n.author.as_ref().map(actor_login),
            n.created_at,
        ),
        "PullRequestReview" => (
            TimelineKind::Review,
            n.author.as_ref().map(actor_login),
            n.submitted_at,
        ),
        "PullRequestCommit" => {
            let c = n.commit?;
            (
                TimelineKind::Commit,
                c.author.and_then(|a| a.user).map(|u| u.login),
                c.committed_date,
            )
        }
        "HeadRefForcePushedEvent" => (
            TimelineKind::ForcePush,
            n.actor.as_ref().map(actor_login),
            n.created_at,
        ),
        _ => return None,
    };
    Some(TimelineEvent {
        kind,
        actor: actor.unwrap_or_default(),
        at: at?,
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
    commit: Option<GqlTimelineCommit>,
}

#[derive(Deserialize)]
struct GqlTimelineCommit {
    #[serde(default, rename = "committedDate")]
    committed_date: Option<String>,
    #[serde(default)]
    author: Option<GqlGitActor>,
}

#[derive(Deserialize)]
struct GqlGitActor {
    #[serde(default)]
    user: Option<GqlUser>,
}

#[derive(Deserialize)]
struct GqlUser {
    #[serde(default)]
    login: String,
}
