//! The posting engine: posts the review an answer implies to GitHub, exactly
//! once, under the operator's identity (`docs/perri-decisions.md`).
//!
//! One entry, [`Engine::start_posting`], with a [`PostTrigger`]: a person's
//! answer, or auto mode (job 7a is the only production caller of `Auto`). Both
//! run the same steps, in the same code, for each PR of the decision in order:
//!
//! 0. `GET /user`, once per attempt: the login must be the one this engine
//!    first saw (else `identity_changed`, nothing posted).
//! 1. `GET /repos/{repo}/pulls/{n}`: open, the head is the decision's, the
//!    author is not the token's own login.
//!    1a. (auto, approvals only) every check on the head passed, strictly
//!    ([`Api::ci_green`]).
//! 2. `GET …/reviews` (at most 3 pages): an own review on that head, submitted
//!    since the decision was created, ends it `answered_on_github`. For auto, an
//!    own review on that head of **any** date or state refuses it
//!    (`already_reviewed`): nobody meant to replace what the operator said.
//!    2a. The pull again: the head must still be the decision's.
//!    2b. (auto only) [`AutoGate::still_armed`], immediately before the POST.
//! 3. `POST …/reviews` with exactly `review_for(decision, answer)`, pinned to
//!    the head with `commit_id`. Only the status decides; a 422 on a draft with
//!    comments is `anchor_gone`, never retried with the comments in the body.
//!    A transport error or 5xx is followed by one read of the reviews.
//! 4. After an APPROVE, the queue's approval signal.
//!
//! The decision was written `posting` before any of this (the store's
//! transition is the only starter, and a set of running ids refuses a second
//! task). A lost outcome is **reconciled** from GitHub's reviews (an own review
//! whose state is the posted event's), never re-posted. Nothing GitHub says is
//! logged or forwarded; the engine's only write is a review POST: no merge
//! endpoint, no GraphQL.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, USER_AGENT as UA};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use super::digest::review_digest;
use super::store::{AnswerResult, AutoAnswerResult, DecisionStore, Finish};
use super::{
    review_for, short, Answer, AnsweredBy, AnsweredByKind, AutoSkip, DecisionKind, DecisionPr,
    DecisionState, NotPosted, PerriDecision, PostOutcome, PostedReview, PrResult, ReviewEvent,
    Side,
};
use crate::data::authored_prs::snapshot::valid_repo;

/// Every request carries it, so the engine's traffic can be told apart.
pub const USER_AGENT: &str = "nostromd perri-decisions";
/// Review pages read (100 each) before giving up on finding an own review.
const MAX_REVIEW_PAGES: u32 = 3;
/// Check-run pages read (100 each); more check runs than that is not green.
const MAX_CHECK_PAGES: u64 = 5;
/// How long before a decision's `created_at` an own review still counts: this
/// Mac's clock and GitHub's may disagree by seconds, and missing a review is
/// the side that posts twice.
const CLOCK_MARGIN_SECS: i64 = 60;
/// How long a stated `Retry-After` is obeyed at most.
const MAX_LIMIT_WAIT: Duration = Duration::from_secs(15 * 60);
/// A limit with no `Retry-After`: wait a minute (GitHub's own advice).
const DEFAULT_LIMIT_WAIT: Duration = Duration::from_secs(60);

/// What starts a post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostTrigger {
    /// A person's answer (the Mac; a device from job 4).
    Answer,
    /// Auto mode, under the standing permission `grant_id` (job 7a).
    Auto { grant_id: String },
}

impl PostTrigger {
    fn is_auto(&self) -> bool {
        matches!(self, PostTrigger::Auto { .. })
    }
}

/// Auto mode's kill switch, asked immediately before each auto POST. The
/// production one is [`crate::perri_auto::PerriAuto`].
pub trait AutoGate: Send + Sync {
    fn still_armed(&self, grant_id: &str) -> bool;
}

/// Never armed: an engine built without auto mode.
pub struct NeverArmed;

impl AutoGate for NeverArmed {
    fn still_armed(&self, _grant_id: &str) -> bool {
        false
    }
}

/// Which trigger an engine outcome came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostEventTrigger {
    Answer,
    Auto,
}

/// One PR of a [`PostEvent`]. No body, path or title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostEventPr {
    pub repo: String,
    pub number: u64,
    pub head: String,
    pub event: ReviewEvent,
    pub result: PrResult,
    pub review_id: Option<u64>,
    pub digest: Option<String>,
}

/// Broadcast after every engine outcome, for auto mode's audit and trips. A
/// POST whose outcome GitHub would not show is announced at once as
/// `outcome_unknown`, and again, for those PRs only, when a reconcile read ends
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostEvent {
    pub decision_id: String,
    pub trigger: PostEventTrigger,
    pub grant_id: Option<String>,
    pub per_pr: Vec<PostEventPr>,
}

/// Where the engine gets the token: the queue's own token source.
pub type TokenSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// How the engine is built.
pub struct EngineConfig {
    /// The GitHub API base (`https://api.github.com`; a test's fake).
    pub api_base: String,
    pub token: TokenSource,
    /// Perri's state directory, for the approval signal; `None` writes none.
    pub perri_state_dir: Option<PathBuf>,
    pub gate: Arc<dyn AutoGate>,
    /// Between reconcile reads while GitHub is unreadable (5 minutes).
    pub reconcile_retry: Duration,
    /// Reconcile reads before giving up with `outcome_unknown` (12).
    pub reconcile_attempts: u32,
    /// The repos that are PHI-protected on this Mac (after `phi_repos_exempt`).
    pub phi_repos: Vec<String>,
}

impl EngineConfig {
    /// The production defaults around a base, token and state directory.
    pub fn new(api_base: String, token: TokenSource, perri_state_dir: Option<PathBuf>) -> Self {
        EngineConfig {
            api_base,
            token,
            perri_state_dir,
            gate: Arc::new(NeverArmed),
            reconcile_retry: Duration::from_secs(5 * 60),
            reconcile_attempts: 12,
            phi_repos: Vec::new(),
        }
    }
}

/// Why a read failed. No variant carries a URL or any response text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    Unreachable,
    RateLimited,
    /// 401, or a 403 that is not a limit.
    Refused,
    NotFound,
    Malformed,
    /// More reviews than the engine reads: an own review could be among the
    /// unread ones, so nothing is posted on that list.
    Truncated,
}

impl ApiError {
    fn not_posted(self) -> NotPosted {
        match self {
            ApiError::RateLimited => NotPosted::RateLimited,
            ApiError::Refused | ApiError::NotFound | ApiError::Truncated => {
                NotPosted::GithubRefused
            }
            ApiError::Unreachable | ApiError::Malformed => NotPosted::GithubUnreachable,
        }
    }
}

/// A PR as GitHub says it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePr {
    pub open: bool,
    pub head_sha: String,
    pub author: String,
}

/// A PR's author as GitHub says it is now (auto mode's author rule).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAuthor {
    pub login: String,
    /// `user.type`: `User` or `Bot`.
    pub user_type: String,
    /// `author_association`: `OWNER`, `MEMBER`, `CONTRIBUTOR`, …
    pub association: String,
}

#[derive(Deserialize)]
struct RawUser {
    #[serde(default)]
    login: String,
    #[serde(default, rename = "type")]
    user_type: String,
}

#[derive(Deserialize)]
struct RawHead {
    #[serde(default)]
    sha: String,
}

#[derive(Deserialize)]
struct RawPull {
    #[serde(default)]
    state: String,
    #[serde(default)]
    merged: bool,
    head: RawHead,
    user: Option<RawUser>,
    #[serde(default)]
    author_association: String,
}

#[derive(Deserialize)]
struct RawReview {
    #[serde(default)]
    id: u64,
    user: Option<RawUser>,
    #[serde(default)]
    commit_id: Option<String>,
    #[serde(default)]
    submitted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    state: String,
}

#[derive(Deserialize)]
struct RawCheckRun {
    status: Option<String>,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct RawCheckRuns {
    #[serde(default)]
    total_count: Option<u64>,
    #[serde(default)]
    check_runs: Vec<RawCheckRun>,
}

#[derive(Deserialize)]
struct RawStatus {
    #[serde(default)]
    state: String,
}

#[derive(Deserialize)]
struct RawCombined {
    #[serde(default)]
    total_count: Option<u64>,
    #[serde(default)]
    statuses: Vec<RawStatus>,
}

/// Why a review POST did not give a review id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostError {
    /// GitHub answered, and nothing was created.
    NotPosted(NotPosted),
    /// A transport error or a 5xx: GitHub may have created the review.
    Uncertain,
}

/// The engine's own small GitHub client.
struct Api {
    http: reqwest::Client,
    /// The POST's client: follows no redirect.
    post_http: reqwest::Client,
    base: String,
    token: TokenSource,
    /// Until when GitHub said to wait: no request goes out before then.
    limited_until: Mutex<Option<Instant>>,
}

impl Api {
    fn new(base: String, token: TokenSource) -> Self {
        let builder = || {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(
                    crate::config::GITHUB_CONNECT_TIMEOUT_SECS,
                ))
                .timeout(Duration::from_secs(crate::config::GITHUB_HTTP_TIMEOUT_SECS))
        };
        let http = builder().build().unwrap_or_default();
        let post_http = builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Api {
            http,
            post_http,
            base: base.trim_end_matches('/').to_string(),
            token,
            limited_until: Mutex::new(None),
        }
    }

    fn headers(&self) -> Result<HeaderMap, ApiError> {
        let token = (self.token)().ok_or(ApiError::Refused)?;
        let mut h = HeaderMap::new();
        h.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| ApiError::Refused)?,
        );
        h.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        h.insert(UA, HeaderValue::from_static(USER_AGENT));
        h.insert(
            "X-GitHub-Api-Version",
            HeaderValue::from_static("2022-11-28"),
        );
        Ok(h)
    }

    fn limited(&self) -> bool {
        let mut g = self.limited_until.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                *g = None;
                false
            }
            None => false,
        }
    }

    fn note_limit(&self, wait: Option<Duration>) {
        let wait = wait.unwrap_or(DEFAULT_LIMIT_WAIT).min(MAX_LIMIT_WAIT);
        *self.limited_until.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + wait);
    }

    /// Is this 403/429 a rate limit? A limit when GitHub says so in the headers
    /// (`Retry-After`, an exhausted allowance) or in the first 4 KiB of the body
    /// (matched against fixed phrases, never kept or logged). Records the wait.
    async fn is_limit(&self, resp: reqwest::Response, status: u16) -> bool {
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let exhausted = resp
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            == Some("0");
        let limit = if status == 429 || retry_after.is_some() || exhausted {
            true
        } else {
            let bytes = resp.bytes().await.unwrap_or_default();
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).to_lowercase();
            head.contains("rate limit") || head.contains("abuse")
        };
        if limit {
            self.note_limit(retry_after);
        }
        limit
    }

    async fn get(&self, path: &str) -> Result<Value, ApiError> {
        if self.limited() {
            return Err(ApiError::RateLimited);
        }
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .headers(self.headers()?)
            .send()
            .await
            .map_err(|_| ApiError::Unreachable)?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => resp.json::<Value>().await.map_err(|_| ApiError::Malformed),
            401 => Err(ApiError::Refused),
            403 | 429 => Err(if self.is_limit(resp, status).await {
                ApiError::RateLimited
            } else {
                ApiError::Refused
            }),
            404 => Err(ApiError::NotFound),
            _ => Err(ApiError::Unreachable),
        }
    }

    async fn user(&self) -> Result<String, ApiError> {
        let v = self.get("/user").await?;
        let u: RawUser = serde_json::from_value(v).map_err(|_| ApiError::Malformed)?;
        if u.login.is_empty() {
            return Err(ApiError::Malformed);
        }
        Ok(u.login)
    }

    async fn raw_pull(&self, repo: &str, number: u64) -> Result<RawPull, ApiError> {
        if !valid_repo(repo) {
            return Err(ApiError::NotFound);
        }
        let v = self.get(&format!("/repos/{repo}/pulls/{number}")).await?;
        serde_json::from_value(v).map_err(|_| ApiError::Malformed)
    }

    async fn pull(&self, repo: &str, number: u64) -> Result<LivePr, ApiError> {
        let p = self.raw_pull(repo, number).await?;
        Ok(LivePr {
            open: p.state == "open" && !p.merged,
            head_sha: p.head.sha.to_ascii_lowercase(),
            author: p.user.map(|u| u.login).unwrap_or_default(),
        })
    }

    async fn author(&self, repo: &str, number: u64) -> Result<LiveAuthor, ApiError> {
        let p = self.raw_pull(repo, number).await?;
        let user = p.user.ok_or(ApiError::Malformed)?;
        Ok(LiveAuthor {
            login: user.login,
            user_type: user.user_type,
            association: p.author_association,
        })
    }

    async fn reviews(&self, repo: &str, number: u64) -> Result<Vec<RawReview>, ApiError> {
        if !valid_repo(repo) {
            return Err(ApiError::NotFound);
        }
        let mut all = Vec::new();
        for page in 1..=MAX_REVIEW_PAGES {
            let v = self
                .get(&format!(
                    "/repos/{repo}/pulls/{number}/reviews?per_page=100&page={page}"
                ))
                .await?;
            let batch: Vec<RawReview> =
                serde_json::from_value(v).map_err(|_| ApiError::Malformed)?;
            let n = batch.len();
            all.extend(batch);
            if n < 100 {
                return Ok(all);
            }
        }
        // Every page read was full: the list goes on, unread.
        Err(ApiError::Truncated)
    }

    /// Did every check on the head pass? Strict: every check run `completed`
    /// with `success`, every commit status `success`, and at least one of
    /// either. Cancelled, skipped, neutral, stale, pending and anything this
    /// build does not recognise are not green. Every page of check runs is
    /// read; more than [`MAX_CHECK_PAGES`] pages is `Truncated`.
    async fn ci_green(&self, repo: &str, head: &str) -> Result<bool, ApiError> {
        if !valid_repo(repo) {
            return Err(ApiError::NotFound);
        }
        let runs = self.check_runs(repo, head).await?;
        let combined: RawCombined = serde_json::from_value(
            self.get(&format!("/repos/{repo}/commits/{head}/status?per_page=100"))
                .await?,
        )
        .map_err(|_| ApiError::Malformed)?;
        if combined
            .total_count
            .is_some_and(|t| t > combined.statuses.len() as u64)
        {
            return Err(ApiError::Truncated);
        }
        let runs_green = runs.iter().all(|r| {
            r.status.as_deref() == Some("completed") && r.conclusion.as_deref() == Some("success")
        });
        let statuses_green = combined.statuses.iter().all(|s| s.state == "success");
        Ok((!runs.is_empty() || !combined.statuses.is_empty()) && runs_green && statuses_green)
    }

    /// Every check run on `head`, across pages. `Truncated` when GitHub counts
    /// more runs than [`MAX_CHECK_PAGES`] pages hold, or more than it gave.
    async fn check_runs(&self, repo: &str, head: &str) -> Result<Vec<RawCheckRun>, ApiError> {
        let cap = MAX_CHECK_PAGES * 100;
        let mut runs: Vec<RawCheckRun> = Vec::new();
        for page in 1..=MAX_CHECK_PAGES {
            let batch: RawCheckRuns = serde_json::from_value(
                self.get(&format!(
                    "/repos/{repo}/commits/{head}/check-runs?per_page=100&page={page}"
                ))
                .await?,
            )
            .map_err(|_| ApiError::Malformed)?;
            if batch.total_count.is_some_and(|t| t > cap) {
                return Err(ApiError::Truncated);
            }
            let full = batch.check_runs.len() >= 100;
            runs.extend(batch.check_runs);
            let more = match batch.total_count {
                Some(t) => (runs.len() as u64) < t,
                None => full,
            };
            if !more {
                return Ok(runs);
            }
            if !full {
                // GitHub counts more runs than it gave: some went unread.
                return Err(ApiError::Truncated);
            }
        }
        // Every page was full and the list goes on.
        Err(ApiError::Truncated)
    }

    /// `POST /repos/{repo}/pulls/{n}/reviews`: the review id, or why not. Only
    /// the status decides; no redirect is followed (a 3xx is refused).
    ///
    /// A transport error (a timeout included) or a 5xx may come after GitHub
    /// created the review: `Uncertain`, and the caller reads the reviews before
    /// deciding anything.
    async fn post_review(
        &self,
        repo: &str,
        number: u64,
        body: &Value,
        has_comments: bool,
    ) -> Result<u64, PostError> {
        use PostError::NotPosted as No;
        if !valid_repo(repo) {
            return Err(No(NotPosted::GithubRefused));
        }
        if self.limited() {
            return Err(No(NotPosted::RateLimited));
        }
        let headers = self.headers().map_err(|_| No(NotPosted::GithubRefused))?;
        let resp = self
            .post_http
            .post(format!("{}/repos/{repo}/pulls/{number}/reviews", self.base))
            .headers(headers)
            .json(body)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    // No connection, so nothing was sent.
                    No(NotPosted::GithubUnreachable)
                } else {
                    PostError::Uncertain
                }
            })?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => {
                #[derive(Deserialize)]
                struct Posted {
                    id: u64,
                }
                // Posted, whatever the body says; an unreadable id is 0.
                Ok(resp.json::<Posted>().await.map(|p| p.id).unwrap_or(0))
            }
            422 if has_comments => Err(No(NotPosted::AnchorGone)),
            300..=399 | 401 | 404 | 422 => Err(No(NotPosted::GithubRefused)),
            403 | 429 => Err(No(if self.is_limit(resp, status).await {
                NotPosted::RateLimited
            } else {
                NotPosted::GithubRefused
            })),
            500..=599 => Err(PostError::Uncertain),
            _ => Err(No(NotPosted::GithubUnreachable)),
        }
    }
}

/// The JSON body of a review POST: exactly the review, pinned to `head`. A bare
/// approval sends `"body": ""` and no `comments` key.
pub fn post_body(review: &PostedReview, head: &str) -> Value {
    let event = match review.event {
        ReviewEvent::RequestChanges => "REQUEST_CHANGES",
        _ => "APPROVE",
    };
    let mut body = json!({
        "commit_id": head,
        "event": event,
        "body": review.body,
    });
    if !review.comments.is_empty() {
        body["comments"] = Value::Array(
            review
                .comments
                .iter()
                .map(|c| {
                    json!({
                        "path": c.path,
                        "line": c.line,
                        "side": if c.side == Side::Left { "LEFT" } else { "RIGHT" },
                        "body": c.body,
                    })
                })
                .collect(),
        );
    }
    body
}

/// What happened to one PR.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Member {
    Posted {
        review_id: u64,
        digest: String,
    },
    OnGithub(Answer),
    NotPosted(NotPosted),
    AutoRefused(AutoSkip),
    /// A test's crash point: the POST went out and nothing is recorded.
    Crashed,
    /// The POST may have reached GitHub and the reviews could not be read:
    /// the decision stays `posting` until a reconcile read.
    Unresolved,
}

impl Member {
    fn result(&self) -> PrResult {
        match self {
            Member::Posted { .. } => PrResult::Posted,
            Member::OnGithub(_) | Member::AutoRefused(AutoSkip::AlreadyReviewed) => {
                PrResult::AnsweredOnGithub
            }
            Member::Crashed | Member::Unresolved => PrResult::OutcomeUnknown,
            _ => PrResult::from(self.failure().unwrap_or(NotPosted::Unknown)),
        }
    }

    fn failure(&self) -> Option<NotPosted> {
        match self {
            Member::NotPosted(r) => Some(*r),
            // The PR has its review: like `OnGithub`, no failure.
            Member::AutoRefused(AutoSkip::AlreadyReviewed) => None,
            Member::AutoRefused(AutoSkip::CiNotGreen) => Some(NotPosted::CiNotGreen),
            Member::AutoRefused(AutoSkip::IdentityChanged) => Some(NotPosted::IdentityChanged),
            Member::AutoRefused(_) => Some(NotPosted::TurnedOff),
            _ => None,
        }
    }
}

/// A batch's per-member results in PR order (zipped with `results`); empty for
/// a single PR, which has no per-member outcome.
fn batch_per_pr(
    d: &PerriDecision,
    results: impl Iterator<Item = PrResult>,
) -> Vec<(u64, PrResult)> {
    if d.kind != DecisionKind::Batch {
        return Vec::new();
    }
    d.prs.iter().map(|p| p.number).zip(results).collect()
}

/// The review state GitHub gives a review posted with `event`.
fn review_state_of(event: ReviewEvent) -> Option<&'static str> {
    match event {
        ReviewEvent::Approve => Some("APPROVED"),
        ReviewEvent::RequestChanges => Some("CHANGES_REQUESTED"),
        ReviewEvent::Unknown => None,
    }
}

/// The operator's own reviews on `head` submitted since `since`, in GitHub's
/// (chronological) order. `since` is this Mac's clock and `submitted_at`
/// GitHub's (whole seconds), so a review up to [`CLOCK_MARGIN_SECS`] before
/// `since` counts too (erring toward "already on GitHub", the side that never
/// posts twice).
fn own_reviews_on_head<'a>(
    reviews: &'a [RawReview],
    me: &'a str,
    head: &'a str,
    since: DateTime<Utc>,
) -> impl Iterator<Item = &'a RawReview> {
    let since = since - chrono::Duration::seconds(CLOCK_MARGIN_SECS);
    reviews.iter().filter(move |r| {
        r.user
            .as_ref()
            .is_some_and(|u| u.login.eq_ignore_ascii_case(me))
            && r.commit_id
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(head))
            && r.submitted_at.is_some_and(|at| at >= since)
    })
}

/// Step 2 for auto: is there any own review on the head, whatever its date or
/// state? One GitHub ties to no commit counts too: it may be on this head.
fn ever_reviewed(reviews: &[RawReview], me: &str, head: &str) -> bool {
    reviews.iter().any(|r| {
        r.user
            .as_ref()
            .is_some_and(|u| u.login.eq_ignore_ascii_case(me))
            && r.commit_id
                .as_deref()
                .is_none_or(|c| c.eq_ignore_ascii_case(head))
    })
}

/// Step 2: is any own review on the head since the decision (a thread reply's
/// COMMENTED review included)? `Some(answer)` when there is: the latest
/// approval or change request's answer, or `Unknown` when there is neither.
fn answer_on_github(
    reviews: &[RawReview],
    me: &str,
    head: &str,
    since: DateTime<Utc>,
) -> Option<Answer> {
    let mut any = false;
    let mut answer = Answer::Unknown;
    for r in own_reviews_on_head(reviews, me, head, since) {
        any = true;
        match r.state.as_str() {
            "APPROVED" => answer = Answer::Approve,
            "CHANGES_REQUESTED" => answer = Answer::RequestChanges,
            _ => {}
        }
    }
    any.then_some(answer)
}

/// Reconcile: the id of the latest own review on the head since the decision
/// whose state is the one `event` gives. Only that proves the post.
fn posted_review(
    reviews: &[RawReview],
    me: &str,
    head: &str,
    since: DateTime<Utc>,
    event: ReviewEvent,
) -> Option<u64> {
    let want = review_state_of(event)?;
    own_reviews_on_head(reviews, me, head, since)
        .filter(|r| r.state == want)
        .last()
        .map(|r| r.id)
}

/// The review ids and digests of the members that posted, in order.
fn posted_so_far(members: &[Member]) -> (Vec<u64>, Vec<String>) {
    members
        .iter()
        .filter_map(|m| match m {
            Member::Posted { review_id, digest } => Some((*review_id, digest.clone())),
            _ => None,
        })
        .unzip()
}

/// Why the operator's login could not be used for an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginError {
    Api(ApiError),
    /// The token's login is not the one this engine first saw.
    Changed,
}

/// The posting engine and the store it drives.
pub struct Engine {
    store: Arc<DecisionStore>,
    api: Api,
    perri_state_dir: Option<PathBuf>,
    gate: Arc<dyn AutoGate>,
    running: Mutex<HashSet<String>>,
    running_count: watch::Sender<usize>,
    /// The first login this engine saw; every later attempt must match it.
    own_login: Mutex<Option<String>>,
    crash_after_post: AtomicBool,
    reconcile_retry: Duration,
    reconcile_attempts: u32,
    phi: crate::ipc::uplink::PhiScope,
}

/// Removes a decision from the running set when its task ends, however it
/// ends. A task that ended with the decision still `posting` (it panicked) is
/// reconciled, never re-posted.
struct Running {
    engine: Arc<Engine>,
    id: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        let crashed = self.engine.crash_after_post.load(Ordering::SeqCst);
        let still_posting = self
            .engine
            .store
            .get(&self.id)
            .is_some_and(|d| d.state == DecisionState::Posting);
        self.engine.release(&self.id);
        if still_posting && !crashed {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let engine = Arc::clone(&self.engine);
                let id = self.id.clone();
                rt.spawn(async move { engine.reconcile_until_known(&id).await });
            }
        }
    }
}

impl Engine {
    pub fn new(store: Arc<DecisionStore>, config: EngineConfig) -> Arc<Engine> {
        let (running_count, _) = watch::channel(0);
        // The list nostromd resolved (the satellite's, else `[push]`'s).
        let phi_repos = config.phi_repos;
        Arc::new(Engine {
            store,
            api: Api::new(config.api_base, config.token),
            perri_state_dir: config.perri_state_dir,
            gate: config.gate,
            running: Mutex::new(HashSet::new()),
            running_count,
            own_login: Mutex::new(None),
            crash_after_post: AtomicBool::new(false),
            reconcile_retry: config.reconcile_retry,
            reconcile_attempts: config.reconcile_attempts,
            phi: crate::ipc::uplink::PhiScope::new(phi_repos),
        })
    }

    /// The store.
    pub fn store(&self) -> &Arc<DecisionStore> {
        &self.store
    }

    /// Is `repo` (`owner/name`) PHI-protected on this Mac?
    pub fn is_protected(&self, repo: &str) -> bool {
        let name = repo.rsplit('/').next().unwrap_or(repo);
        self.phi.name_is_phi(name)
    }

    /// After the next successful POST, stop as if the daemon died: nothing is
    /// recorded (tests of the lost outcome).
    #[doc(hidden)]
    pub fn inject_crash_after_post(&self) {
        self.crash_after_post.store(true, Ordering::SeqCst);
    }

    /// The token's own login: the one this engine first saw (read on first
    /// use). Proposals use it; every post attempt and reconcile re-reads it.
    pub async fn own_login(&self) -> Result<String, ApiError> {
        if let Some(login) = self.pinned_login() {
            return Ok(login);
        }
        match self.resolve_login().await {
            Ok(login) => Ok(login),
            Err(LoginError::Api(e)) => Err(e),
            Err(LoginError::Changed) => Err(ApiError::Refused),
        }
    }

    /// The login this engine already knows, without asking GitHub.
    pub fn pinned_login(&self) -> Option<String> {
        self.own_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// `GET /user` now: the login, pinned on first sight; `Changed` when it is
    /// not the pinned one (that attempt is refused, the pin stays).
    async fn resolve_login(&self) -> Result<String, LoginError> {
        let login = self.api.user().await.map_err(LoginError::Api)?;
        let mut pinned = self.own_login.lock().unwrap_or_else(|e| e.into_inner());
        match pinned.as_ref() {
            None => {
                *pinned = Some(login.clone());
                Ok(login)
            }
            Some(p) if p.eq_ignore_ascii_case(&login) => Ok(p.clone()),
            Some(_) => Err(LoginError::Changed),
        }
    }

    /// The PR as GitHub says it is now (one read).
    pub async fn live_pr(&self, repo: &str, number: u64) -> Result<LivePr, ApiError> {
        self.api.pull(repo, number).await
    }

    /// The PR's author as GitHub says it is now (one read).
    pub async fn live_author(&self, repo: &str, number: u64) -> Result<LiveAuthor, ApiError> {
        self.api.author(repo, number).await
    }

    /// Is this engine waiting out a rate limit GitHub stated? A strict CI read
    /// that meets one ends `ci_not_green`, which does not say so.
    pub fn rate_limited_now(&self) -> bool {
        self.api.limited()
    }

    /// A person's answer: the store's first-answer-wins transition, then, when
    /// it moved the decision to `posting`, the post.
    pub fn answer(self: &Arc<Self>, id: &str, answer: Answer, by: AnsweredBy) -> AnswerResult {
        let result = self.store.answer(id, answer, by);
        if result == AnswerResult::Accepted && answer != Answer::Leave {
            self.start_posting(id, PostTrigger::Answer);
        }
        result
    }

    /// A device's signed answer: the store's `answer_from_device`, then, when it
    /// moved the decision to `posting`, the post. The executor never builds a
    /// review: `review_for` does, inside the engine.
    pub fn answer_from_device(
        self: &Arc<Self>,
        req: &super::store::DeviceAnswer<'_>,
    ) -> super::store::DeviceAnswerResult {
        let is_protected = |repo: &str| self.is_protected(repo);
        let proj = super::device::Projection {
            is_protected: &is_protected,
        };
        let result = self.store.answer_from_device(req, &proj);
        if result == super::store::DeviceAnswerResult::Accepted && req.answer != Answer::Leave {
            self.start_posting(req.id, PostTrigger::Answer);
        }
        result
    }

    /// Auto mode's answer (job 7a): the store's `answer_auto`, then the post
    /// with [`PostTrigger::Auto`].
    pub fn answer_auto(self: &Arc<Self>, id: &str, grant_id: &str) -> AutoAnswerResult {
        let result = self.store.answer_auto(id, grant_id);
        if matches!(result, AutoAnswerResult::Accepted(_)) {
            self.start_posting(
                id,
                PostTrigger::Auto {
                    grant_id: grant_id.to_string(),
                },
            );
        }
        result
    }

    fn claim(&self, id: &str) -> bool {
        let mut g = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = g.insert(id.to_string());
        self.running_count.send_replace(g.len());
        fresh
    }

    fn release(&self, id: &str) {
        let mut g = self.running.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(id);
        self.running_count.send_replace(g.len());
    }

    /// The one entry: post the `posting` decision `id`. Refused (`false`) when a
    /// task for it is already running, when it is not `posting`, or when the
    /// trigger is not the one its answer came from.
    pub fn start_posting(self: &Arc<Self>, id: &str, trigger: PostTrigger) -> bool {
        let Some(d) = self.store.get(id) else {
            return false;
        };
        let auto_answer = d
            .answered
            .as_ref()
            .is_some_and(|a| a.by.kind == AnsweredByKind::Auto);
        if d.state != DecisionState::Posting || auto_answer != trigger.is_auto() {
            return false;
        }
        if !self.claim(id) {
            return false;
        }
        let guard = Running {
            engine: Arc::clone(self),
            id: id.to_string(),
        };
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let _guard = guard;
            engine.post(&d, &trigger).await;
        });
        true
    }

    /// Wait until no posting or reconcile task is running.
    pub async fn idle(&self) {
        let mut rx = self.running_count.subscribe();
        let _ = rx.wait_for(|n| *n == 0).await;
    }

    async fn post(&self, d: &PerriDecision, trigger: &PostTrigger) {
        let Some(answered) = d.answered.as_ref() else {
            return;
        };
        let Some(review) = review_for(d, answered.answer) else {
            self.end(
                d,
                trigger,
                None,
                Finish::not_posted(NotPosted::GithubRefused),
                &[],
            );
            return;
        };
        let digest = review_digest(&review);
        let body_has_comments = !review.comments.is_empty();
        let me = match self.resolve_login().await {
            Ok(me) => me,
            Err(e) => {
                let refused = match e {
                    LoginError::Changed if trigger.is_auto() => {
                        Member::AutoRefused(AutoSkip::IdentityChanged)
                    }
                    LoginError::Changed => Member::NotPosted(NotPosted::IdentityChanged),
                    LoginError::Api(e) => Member::NotPosted(e.not_posted()),
                };
                let members = d.prs.iter().map(|_| refused.clone()).collect();
                self.conclude(d, trigger, &review, members);
                return;
            }
        };
        let mut members: Vec<Member> = Vec::with_capacity(d.prs.len());
        let mut turned_off = false;
        for pr in &d.prs {
            if turned_off {
                members.push(Member::AutoRefused(AutoSkip::TurnedOff));
                continue;
            }
            let m = self
                .post_one(d, pr, &review, &digest, body_has_comments, trigger, &me)
                .await;
            if m == Member::Crashed {
                return;
            }
            if m == Member::Unresolved {
                self.hold_until_read(d, trigger, review.event, members)
                    .await;
                return;
            }
            turned_off = m == Member::AutoRefused(AutoSkip::TurnedOff);
            members.push(m);
        }
        self.conclude(d, trigger, &review, members);
    }

    #[allow(clippy::too_many_arguments)]
    async fn post_one(
        &self,
        d: &PerriDecision,
        pr: &DecisionPr,
        review: &PostedReview,
        digest: &str,
        has_comments: bool,
        trigger: &PostTrigger,
        me: &str,
    ) -> Member {
        // 1. The PR now.
        if let Some(refused) = self.check_live(pr, me).await {
            return refused;
        }
        // 1a. Auto approvals need every check passing, live.
        if trigger.is_auto()
            && review.event == ReviewEvent::Approve
            && self.api.ci_green(&pr.repo, &pr.head_sha).await != Ok(true)
        {
            return Member::AutoRefused(AutoSkip::CiNotGreen);
        }
        // 2. The operator's own review on this head: any for auto, whose queue
        // row may know nothing of it; since the decision for a person's answer.
        let reviews = match self.api.reviews(&pr.repo, pr.number).await {
            Ok(r) => r,
            Err(e) => return Member::NotPosted(e.not_posted()),
        };
        if trigger.is_auto() && ever_reviewed(&reviews, me, &pr.head_sha) {
            return Member::AutoRefused(AutoSkip::AlreadyReviewed);
        }
        if let Some(answer) = answer_on_github(&reviews, me, &pr.head_sha, d.created_at) {
            return Member::OnGithub(answer);
        }
        // 2a. The head again: it must not have moved since step 1.
        if let Some(refused) = self.check_live(pr, me).await {
            return refused;
        }
        // 2b. The kill switch, immediately before the POST.
        if let PostTrigger::Auto { grant_id } = trigger {
            if !self.gate.still_armed(grant_id) {
                return Member::AutoRefused(AutoSkip::TurnedOff);
            }
        }
        // 3. The POST.
        let body = post_body(review, &pr.head_sha);
        let review_id = match self
            .api
            .post_review(&pr.repo, pr.number, &body, has_comments)
            .await
        {
            Ok(review_id) => review_id,
            Err(PostError::NotPosted(reason)) => return Member::NotPosted(reason),
            // It may be on GitHub: one read decides, never a blind re-offer.
            Err(PostError::Uncertain) => match self.api.reviews(&pr.repo, pr.number).await {
                Ok(reviews) => {
                    match posted_review(&reviews, me, &pr.head_sha, d.created_at, review.event) {
                        Some(id) => id,
                        None => return Member::NotPosted(NotPosted::GithubUnreachable),
                    }
                }
                Err(_) => return Member::Unresolved,
            },
        };
        if self.crash_after_post.load(Ordering::SeqCst) {
            return Member::Crashed;
        }
        tracing::info!(
            pr = %format!("{}#{}", pr.repo, pr.number),
            head = short(&pr.head_sha),
            event = review.event.as_str(),
            review_id,
            auto = trigger.is_auto(),
            "perri decision: review posted"
        );
        // 4. The queue drops an approved PR at once.
        if review.event == ReviewEvent::Approve {
            if let Some(dir) = &self.perri_state_dir {
                if crate::perri_cli::write_approval_signal(dir, &pr.repo, pr.number, &pr.head_sha)
                    .is_err()
                {
                    tracing::warn!("perri decision: approval signal not written");
                }
            }
        }
        Member::Posted {
            review_id,
            digest: digest.to_string(),
        }
    }

    /// Steps 1 and 2a: the PR is open, at the decision's head, and not the
    /// operator's own. `Some(refusal)` when not.
    async fn check_live(&self, pr: &DecisionPr, me: &str) -> Option<Member> {
        let live = match self.api.pull(&pr.repo, pr.number).await {
            Ok(live) => live,
            Err(e) => return Some(Member::NotPosted(e.not_posted())),
        };
        if !live.open {
            return Some(Member::NotPosted(NotPosted::PrClosed));
        }
        if live.head_sha != pr.head_sha {
            return Some(Member::NotPosted(NotPosted::HeadMoved));
        }
        if live.author.eq_ignore_ascii_case(me) {
            return Some(Member::NotPosted(NotPosted::OwnPr));
        }
        None
    }

    /// A POST whose outcome GitHub would not show: keep the decision `posting`
    /// with the reason and the reviews `done` already posted (a batch's earlier
    /// members), and reconcile it (the read just made counts as the first, so
    /// the next waits `reconcile_retry`).
    async fn hold_until_read(
        &self,
        d: &PerriDecision,
        trigger: &PostTrigger,
        event: ReviewEvent,
        mut done: Vec<Member>,
    ) {
        let id = &d.id;
        tracing::info!(decision = %id, code = "github_unreachable", "perri decision: outcome unknown, still posting");
        let (review_ids, digests) = posted_so_far(&done);
        let held = PostOutcome {
            reason: Some(NotPosted::GithubUnreachable),
            review_ids,
            posted_digests: digests,
            per_pr: Vec::new(),
        };
        if self.store.hold_posting(id, held).is_err() {
            tracing::warn!(decision = %id, "perri decision: outcome not recorded");
        }
        done.push(Member::Unresolved);
        self.announce(d, trigger, event, &done);
        self.retry_reconcile(id, 1).await;
    }

    /// Turn the members' results into the decision's outcome.
    fn conclude(
        &self,
        d: &PerriDecision,
        trigger: &PostTrigger,
        review: &PostedReview,
        members: Vec<Member>,
    ) {
        let per_pr = batch_per_pr(d, members.iter().map(Member::result));
        let (review_ids, digests) = posted_so_far(&members);
        // The answer GitHub shows: the members' common one, else unknown.
        let mut answers = members.iter().filter_map(|m| match m {
            Member::OnGithub(a) => Some(*a),
            _ => None,
        });
        let on_github = answers.next().map(|first| {
            if answers.all(|a| a == first) {
                first
            } else {
                Answer::Unknown
            }
        });
        let already = Member::AutoRefused(AutoSkip::AlreadyReviewed);
        let first_failure = members.iter().find(|m| m.failure().is_some());
        let how = match first_failure {
            // Nothing posted and the first refusal is auto's own: back to open.
            Some(Member::AutoRefused(skip)) if review_ids.is_empty() && on_github.is_none() => {
                Finish::AutoRefused(*skip)
            }
            Some(m) => Finish::NotPosted {
                reason: m.failure().unwrap_or(NotPosted::GithubRefused),
                review_ids,
                digests,
                per_pr,
            },
            None if members.contains(&already) && review_ids.is_empty() => {
                Finish::AutoRefused(AutoSkip::AlreadyReviewed)
            }
            None if review_ids.is_empty() => Finish::AnsweredOnGithub {
                answer: on_github.unwrap_or(Answer::Unknown),
                per_pr,
            },
            None => Finish::Posted {
                review_ids,
                digests,
                per_pr,
            },
        };
        self.end(d, trigger, Some(review.event), how, &members);
    }

    /// Record the outcome, log a refusal, emit the event.
    fn end(
        &self,
        d: &PerriDecision,
        trigger: &PostTrigger,
        event: Option<ReviewEvent>,
        how: Finish,
        members: &[Member],
    ) {
        match &how {
            Finish::NotPosted { reason, .. } => {
                tracing::info!(decision = %d.id, code = reason.as_str(), "perri decision: not posted");
            }
            Finish::AutoRefused(skip) => {
                tracing::info!(decision = %d.id, code = skip.as_str(), "perri decision: auto refused");
            }
            Finish::AnsweredOnGithub { .. } => {
                tracing::info!(decision = %d.id, code = "answered_on_github", "perri decision: not posted");
            }
            Finish::Posted { .. } => {}
        }
        if self.store.finish(&d.id, how).is_err() {
            tracing::warn!(decision = %d.id, "perri decision: outcome not recorded");
        }
        self.announce(d, trigger, event.unwrap_or(ReviewEvent::Unknown), members);
    }

    /// Emit the event for `members`, in the order of `d`'s PRs.
    fn announce(
        &self,
        d: &PerriDecision,
        trigger: &PostTrigger,
        event: ReviewEvent,
        members: &[Member],
    ) {
        let per_pr = d
            .prs
            .iter()
            .zip(members)
            .map(|(p, m)| PostEventPr {
                repo: p.repo.clone(),
                number: p.number,
                head: p.head_sha.clone(),
                event,
                result: m.result(),
                review_id: match m {
                    Member::Posted { review_id, .. } => Some(*review_id),
                    _ => None,
                },
                digest: match m {
                    Member::Posted { digest, .. } => Some(digest.clone()),
                    _ => None,
                },
            })
            .collect();
        let grant_id = match trigger {
            PostTrigger::Answer => None,
            PostTrigger::Auto { grant_id } => Some(grant_id.clone()),
        };
        self.emit(d, trigger.is_auto(), grant_id, per_pr);
    }

    fn emit(
        &self,
        d: &PerriDecision,
        auto: bool,
        grant_id: Option<String>,
        per_pr: Vec<PostEventPr>,
    ) {
        self.store.emit(PostEvent {
            decision_id: d.id.clone(),
            trigger: if auto {
                PostEventTrigger::Auto
            } else {
                PostEventTrigger::Answer
            },
            grant_id,
            per_pr,
        });
    }

    /// Emit how a reconcile read (or giving up) ended `d`, whose answer says
    /// what triggered it: each PR's review id when one was found, and `failed`
    /// otherwise. A PR already announced as posted when it was held is left out.
    fn announce_reconciled(&self, d: &PerriDecision, found: &[Option<u64>], failed: PrResult) {
        let Some(answered) = &d.answered else {
            return;
        };
        let review = review_for(d, answered.answer);
        let announced: &[u64] = d.outcome.as_ref().map_or(&[], |o| &o.review_ids);
        let per_pr = d
            .prs
            .iter()
            .zip(found)
            .enumerate()
            // Members are posted in order, so with no id the first ones are it.
            .filter(|(i, (_, id))| match id {
                Some(id) => !announced.contains(id),
                None => *i >= announced.len(),
            })
            .map(|(_, (p, id))| PostEventPr {
                repo: p.repo.clone(),
                number: p.number,
                head: p.head_sha.clone(),
                event: review.as_ref().map_or(ReviewEvent::Unknown, |r| r.event),
                result: if id.is_some() {
                    PrResult::Posted
                } else {
                    failed
                },
                review_id: *id,
                digest: id.and(review.as_ref()).map(review_digest),
            })
            .collect();
        let auto = answered.by.kind == AnsweredByKind::Auto;
        self.emit(d, auto, answered.grant_id.clone(), per_pr);
    }

    // ── reconcile ─────────────────────────────────────────────────────────────

    /// Start-up: every decision left in `posting` is reconciled before anything
    /// else touches it. One read pass runs now, within `budget`; a decision
    /// GitHub could not answer for keeps being read in the background (every
    /// `reconcile_retry`, at most `reconcile_attempts` times) and then ends
    /// `outcome_unknown`. Nothing is ever posted here.
    pub async fn reconcile_on_start(self: &Arc<Self>, budget: Duration) {
        let quarantined = self.store.quarantined_count();
        if quarantined > 0 {
            tracing::warn!(
                quarantined,
                "perri decisions: posting records that do not validate are quarantined, not reconciled"
            );
        }
        // The budget is for the whole pass, not each decision.
        let deadline = tokio::time::Instant::now() + budget;
        for id in self.store.posting_ids() {
            if !self.claim(&id) {
                continue;
            }
            let known = matches!(
                tokio::time::timeout_at(deadline, self.reconcile_once(&id)).await,
                Ok(Reconciled::Known)
            );
            if known {
                self.release(&id);
                continue;
            }
            let engine = Arc::clone(self);
            tokio::spawn(async move {
                engine.retry_reconcile(&id, 1).await;
                engine.release(&id);
            });
        }
    }

    /// A `posting` decision whose task is gone: reconcile it until known.
    async fn reconcile_until_known(self: Arc<Self>, id: &str) {
        if !self.claim(id) {
            return;
        }
        self.retry_reconcile(id, 0).await;
        self.release(id);
    }

    async fn retry_reconcile(&self, id: &str, done: u32) {
        let mut attempts = done;
        loop {
            if attempts > 0 {
                tokio::time::sleep(self.reconcile_retry).await;
            }
            if attempts >= self.reconcile_attempts {
                self.give_up(id);
                return;
            }
            attempts += 1;
            if self.reconcile_once(id).await == Reconciled::Known {
                return;
            }
        }
    }

    fn give_up(&self, id: &str) {
        let Some(d) = self.store.get(id) else {
            return;
        };
        if d.state != DecisionState::Posting {
            return;
        }
        let per_pr = batch_per_pr(&d, std::iter::repeat(PrResult::OutcomeUnknown));
        // A held decision keeps the reviews it knows were posted.
        let held = d.outcome.clone().unwrap_or_default();
        tracing::info!(decision = %d.id, code = "outcome_unknown", "perri decision: not posted");
        let _ = self.store.finish(
            id,
            Finish::NotPosted {
                reason: NotPosted::OutcomeUnknown,
                review_ids: held.review_ids,
                digests: held.posted_digests,
                per_pr,
            },
        );
        self.announce_reconciled(&d, &vec![None; d.prs.len()], PrResult::OutcomeUnknown);
    }

    /// One reconcile read: an own review on each head, submitted since the
    /// decision was created, **in the state the posted event gives** (a
    /// COMMENTED thread reply proves nothing), means it was posted. None found
    /// while GitHub was readable: `outcome_unknown` (terminal, never
    /// re-posted), except for a decision held after a failed POST with nothing
    /// posted, which is re-offered (`github_unreachable`) as the first read
    /// would have. A login that changed reads as unreadable.
    async fn reconcile_once(&self, id: &str) -> Reconciled {
        let Some(d) = self.store.get(id) else {
            return Reconciled::Known;
        };
        if d.state != DecisionState::Posting {
            return Reconciled::Known;
        }
        let me = match self.resolve_login().await {
            Ok(me) => me,
            Err(LoginError::Changed) => {
                tracing::info!(decision = %d.id, code = "identity_changed", "perri decision: not reconciled");
                return Reconciled::Unreadable;
            }
            Err(LoginError::Api(_)) => return Reconciled::Unreadable,
        };
        let review = d.answered.as_ref().and_then(|a| review_for(&d, a.answer));
        let event = review.as_ref().map_or(ReviewEvent::Unknown, |r| r.event);
        let mut found: Vec<Option<u64>> = Vec::with_capacity(d.prs.len());
        for pr in &d.prs {
            match self.api.reviews(&pr.repo, pr.number).await {
                Ok(reviews) => found.push(posted_review(
                    &reviews,
                    &me,
                    &pr.head_sha,
                    d.created_at,
                    event,
                )),
                Err(_) => return Reconciled::Unreadable,
            }
        }
        let digest = review.as_ref().map(review_digest);
        let mut review_ids: Vec<u64> = found.iter().flatten().copied().collect();
        let mut digests: Vec<String> = match &digest {
            Some(dg) => review_ids.iter().map(|_| dg.clone()).collect(),
            None => Vec::new(),
        };
        // Held after a failed POST: what it already knew was posted stays.
        let held = d
            .outcome
            .as_ref()
            .filter(|o| o.reason == Some(NotPosted::GithubUnreachable));
        if let Some(h) = held {
            for (rid, dg) in h.review_ids.iter().zip(&h.posted_digests) {
                if !review_ids.contains(rid) {
                    review_ids.push(*rid);
                    digests.push(dg.clone());
                }
            }
        }
        let per_pr = batch_per_pr(
            &d,
            found.iter().map(|f| {
                if f.is_some() {
                    PrResult::Posted
                } else {
                    PrResult::OutcomeUnknown
                }
            }),
        );
        let mut failed = PrResult::OutcomeUnknown;
        let how = if held.is_some() && review_ids.is_empty() {
            failed = PrResult::GithubUnreachable;
            tracing::info!(decision = %d.id, code = "github_unreachable", "perri decision: not posted");
            Finish::NotPosted {
                reason: NotPosted::GithubUnreachable,
                review_ids,
                digests,
                per_pr: batch_per_pr(&d, std::iter::repeat(PrResult::GithubUnreachable)),
            }
        } else if found.iter().all(Option::is_some) {
            tracing::info!(decision = %d.id, "perri decision: reconciled as posted");
            Finish::Posted {
                review_ids,
                digests,
                per_pr,
            }
        } else {
            tracing::info!(decision = %d.id, code = "outcome_unknown", "perri decision: not posted");
            Finish::NotPosted {
                reason: NotPosted::OutcomeUnknown,
                review_ids,
                digests,
                per_pr,
            }
        };
        let _ = self.store.finish(id, how);
        self.announce_reconciled(&d, &found, failed);
        Reconciled::Known
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reconciled {
    Known,
    Unreadable,
}

impl Finish {
    fn not_posted(reason: NotPosted) -> Finish {
        Finish::NotPosted {
            reason,
            review_ids: Vec::new(),
            digests: Vec::new(),
            per_pr: Vec::new(),
        }
    }
}

/// `by` for the Mac app's answer.
pub fn mac(host: &str) -> AnsweredBy {
    AnsweredBy {
        kind: AnsweredByKind::Mac,
        name: host.to_string(),
    }
}
