//! The posting engine: posts the review an answer implies to GitHub, exactly
//! once, under the operator's identity (`docs/perri-decisions.md`).
//!
//! One entry, [`Engine::start_posting`], with a [`PostTrigger`]: a person's
//! answer, or auto mode (job 7a is the only production caller of `Auto`). Both
//! run the same steps, in the same code, for each PR of the decision in order:
//!
//! 1. `GET /repos/{repo}/pulls/{n}`: open, the head is the decision's, the
//!    author is not the token's own login.
//!    1a. (auto, approvals only) the head's checks are all passing.
//! 2. `GET …/reviews` (at most 3 pages): an own review on that head, submitted
//!    since the decision was created, ends it `answered_on_github`.
//!    2a. (auto only) [`AutoGate::still_armed`], immediately before the POST.
//! 3. `POST …/reviews` with exactly `review_for(decision, answer)`, pinned to
//!    the head with `commit_id`. Only the status decides; a 422 on a draft with
//!    comments is `anchor_gone`, never retried with the comments in the body.
//! 4. After an APPROVE, the queue's approval signal.
//!
//! The decision was written `posting` before any of this (the store's
//! transition is the only starter, and a set of running ids refuses a second
//! task). A lost outcome is **reconciled** from GitHub's reviews, never
//! re-posted. Nothing GitHub says is logged or forwarded; the engine's only
//! write is a review POST: no merge endpoint, no GraphQL.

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
    DecisionState, NotPosted, PerriDecision, PostedReview, PrResult, ReviewEvent, Side,
};
use crate::data::authored_prs::snapshot::valid_repo;
use crate::data::perri_queue::CiState;

/// Every request carries it, so the engine's traffic can be told apart.
pub const USER_AGENT: &str = "nostromd perri-decisions";
/// Review pages read (100 each) before giving up on finding an own review.
const MAX_REVIEW_PAGES: u32 = 3;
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
/// production implementation is job 7a's; until then only [`NeverArmed`].
pub trait AutoGate: Send + Sync {
    fn still_armed(&self, grant_id: &str) -> bool;
}

/// The only production gate in this job: never armed.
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

/// Broadcast after every engine outcome (job 7a's audit and rate limit).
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

#[derive(Deserialize)]
struct RawUser {
    #[serde(default)]
    login: String,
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
    statuses: Vec<RawStatus>,
}

/// The engine's own small GitHub client.
struct Api {
    http: reqwest::Client,
    base: String,
    token: TokenSource,
    /// Until when GitHub said to wait: no request goes out before then.
    limited_until: Mutex<Option<Instant>>,
}

impl Api {
    fn new(base: String, token: TokenSource) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(
                crate::config::GITHUB_CONNECT_TIMEOUT_SECS,
            ))
            .timeout(Duration::from_secs(crate::config::GITHUB_HTTP_TIMEOUT_SECS))
            .build()
            .unwrap_or_default();
        Api {
            http,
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

    async fn pull(&self, repo: &str, number: u64) -> Result<LivePr, ApiError> {
        if !valid_repo(repo) {
            return Err(ApiError::NotFound);
        }
        let v = self.get(&format!("/repos/{repo}/pulls/{number}")).await?;
        let p: RawPull = serde_json::from_value(v).map_err(|_| ApiError::Malformed)?;
        Ok(LivePr {
            open: p.state == "open" && !p.merged,
            head_sha: p.head.sha.to_ascii_lowercase(),
            author: p.user.map(|u| u.login).unwrap_or_default(),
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

    /// The head's checks rolled up: check runs and commit statuses.
    async fn ci(&self, repo: &str, head: &str) -> Result<CiState, ApiError> {
        if !valid_repo(repo) {
            return Err(ApiError::NotFound);
        }
        let runs: RawCheckRuns = serde_json::from_value(
            self.get(&format!(
                "/repos/{repo}/commits/{head}/check-runs?per_page=100"
            ))
            .await?,
        )
        .map_err(|_| ApiError::Malformed)?;
        let statuses: RawCombined = serde_json::from_value(
            self.get(&format!("/repos/{repo}/commits/{head}/status"))
                .await?,
        )
        .map_err(|_| ApiError::Malformed)?;
        let states = runs
            .check_runs
            .iter()
            .map(|r| CiState::from_check(r.status.as_deref(), r.conclusion.as_deref()))
            .chain(statuses.statuses.iter().map(|s| match s.state.as_str() {
                "success" => CiState::Success,
                "failure" | "error" => CiState::Failure,
                "pending" => CiState::Pending,
                _ => CiState::Unknown,
            }));
        Ok(CiState::rollup(states))
    }

    /// `POST /repos/{repo}/pulls/{n}/reviews`: the review id, or why not. Only
    /// the status decides.
    ///
    /// A transport error or a 5xx may come after GitHub created the review.
    /// Re-offering the decision then is still safe: any later attempt reads
    /// the operator's own reviews on the head (step 2) before it POSTs, and
    /// finds this one.
    async fn post_review(
        &self,
        repo: &str,
        number: u64,
        body: &Value,
        has_comments: bool,
    ) -> Result<u64, NotPosted> {
        if !valid_repo(repo) {
            return Err(NotPosted::GithubRefused);
        }
        if self.limited() {
            return Err(NotPosted::RateLimited);
        }
        let headers = self.headers().map_err(|_| NotPosted::GithubRefused)?;
        let resp = self
            .http
            .post(format!("{}/repos/{repo}/pulls/{number}/reviews", self.base))
            .headers(headers)
            .json(body)
            .send()
            .await
            .map_err(|_| NotPosted::GithubUnreachable)?;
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
            422 if has_comments => Err(NotPosted::AnchorGone),
            422 => Err(NotPosted::GithubRefused),
            401 => Err(NotPosted::GithubRefused),
            403 | 429 => Err(if self.is_limit(resp, status).await {
                NotPosted::RateLimited
            } else {
                NotPosted::GithubRefused
            }),
            _ => Err(NotPosted::GithubUnreachable),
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
}

impl Member {
    fn result(&self) -> PrResult {
        match self {
            Member::Posted { .. } => PrResult::Posted,
            Member::OnGithub(_) => PrResult::AnsweredOnGithub,
            Member::NotPosted(r) => PrResult::from(*r),
            Member::AutoRefused(AutoSkip::CiNotGreen) => PrResult::CiNotGreen,
            Member::AutoRefused(_) => PrResult::TurnedOff,
            Member::Crashed => PrResult::OutcomeUnknown,
        }
    }

    fn failure(&self) -> Option<NotPosted> {
        match self {
            Member::NotPosted(r) => Some(*r),
            Member::AutoRefused(AutoSkip::CiNotGreen) => Some(NotPosted::CiNotGreen),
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

fn answer_of_review_state(state: &str) -> Answer {
    match state {
        "APPROVED" => Answer::Approve,
        "CHANGES_REQUESTED" => Answer::RequestChanges,
        _ => Answer::Unknown,
    }
}

/// The own review on `head` submitted since `since`, if any. GitHub stamps
/// `submitted_at` in whole seconds, so `since` is taken to the start of its
/// second: a review posted within a second of the decision counts (erring
/// toward "already on GitHub", the side that never posts twice).
fn own_review_on_head<'a>(
    reviews: &'a [RawReview],
    me: &str,
    head: &str,
    since: DateTime<Utc>,
) -> Option<&'a RawReview> {
    use chrono::Timelike;
    let since = since.with_nanosecond(0).unwrap_or(since);
    reviews.iter().find(|r| {
        r.user
            .as_ref()
            .is_some_and(|u| u.login.eq_ignore_ascii_case(me))
            && r.commit_id
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(head))
            && r.submitted_at.is_some_and(|at| at >= since)
    })
}

/// The posting engine and the store it drives.
pub struct Engine {
    store: Arc<DecisionStore>,
    api: Api,
    perri_state_dir: Option<PathBuf>,
    gate: Arc<dyn AutoGate>,
    running: Mutex<HashSet<String>>,
    running_count: watch::Sender<usize>,
    own_login: tokio::sync::Mutex<Option<String>>,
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
            own_login: tokio::sync::Mutex::new(None),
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

    /// The token's own login, read once and kept.
    pub async fn own_login(&self) -> Result<String, ApiError> {
        let mut g = self.own_login.lock().await;
        if let Some(login) = g.as_ref() {
            return Ok(login.clone());
        }
        let login = self.api.user().await?;
        *g = Some(login.clone());
        Ok(login)
    }

    /// The PR as GitHub says it is now (one read).
    pub async fn live_pr(&self, repo: &str, number: u64) -> Result<LivePr, ApiError> {
        self.api.pull(repo, number).await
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
        let me = match self.own_login().await {
            Ok(me) => me,
            Err(e) => {
                let members: Vec<Member> = d
                    .prs
                    .iter()
                    .map(|_| Member::NotPosted(e.not_posted()))
                    .collect();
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
        let live = match self.api.pull(&pr.repo, pr.number).await {
            Ok(live) => live,
            Err(e) => return Member::NotPosted(e.not_posted()),
        };
        if !live.open {
            return Member::NotPosted(NotPosted::PrClosed);
        }
        if live.head_sha != pr.head_sha {
            return Member::NotPosted(NotPosted::HeadMoved);
        }
        if live.author.eq_ignore_ascii_case(me) {
            return Member::NotPosted(NotPosted::OwnPr);
        }
        // 1a. Auto approvals need every check passing, live.
        if trigger.is_auto()
            && review.event == ReviewEvent::Approve
            && self.api.ci(&pr.repo, &pr.head_sha).await != Ok(CiState::Success)
        {
            return Member::AutoRefused(AutoSkip::CiNotGreen);
        }
        // 2. The operator's own review on this head, since the decision.
        let reviews = match self.api.reviews(&pr.repo, pr.number).await {
            Ok(r) => r,
            Err(e) => return Member::NotPosted(e.not_posted()),
        };
        if let Some(own) = own_review_on_head(&reviews, me, &pr.head_sha, d.created_at) {
            return Member::OnGithub(answer_of_review_state(&own.state));
        }
        // 2a. The kill switch, immediately before the POST.
        if let PostTrigger::Auto { grant_id } = trigger {
            if !self.gate.still_armed(grant_id) {
                return Member::AutoRefused(AutoSkip::TurnedOff);
            }
        }
        // 3. The POST.
        let body = post_body(review, &pr.head_sha);
        match self
            .api
            .post_review(&pr.repo, pr.number, &body, has_comments)
            .await
        {
            Ok(review_id) => {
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
                        if crate::perri_cli::write_approval_signal(
                            dir,
                            &pr.repo,
                            pr.number,
                            &pr.head_sha,
                        )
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
            Err(reason) => Member::NotPosted(reason),
        }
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
        let (review_ids, digests): (Vec<u64>, Vec<String>) = members
            .iter()
            .filter_map(|m| match m {
                Member::Posted { review_id, digest } => Some((*review_id, digest.clone())),
                _ => None,
            })
            .unzip();
        let on_github = members.iter().find_map(|m| match m {
            Member::OnGithub(a) => Some(*a),
            _ => None,
        });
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
        let per_pr = d
            .prs
            .iter()
            .zip(members)
            .map(|(p, m)| PostEventPr {
                repo: p.repo.clone(),
                number: p.number,
                head: p.head_sha.clone(),
                event: event.unwrap_or(ReviewEvent::Unknown),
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
        let (trigger_kind, grant_id) = match trigger {
            PostTrigger::Answer => (PostEventTrigger::Answer, None),
            PostTrigger::Auto { grant_id } => (PostEventTrigger::Auto, Some(grant_id.clone())),
        };
        self.store.emit(PostEvent {
            decision_id: d.id.clone(),
            trigger: trigger_kind,
            grant_id,
            per_pr,
        });
    }

    // ── reconcile ─────────────────────────────────────────────────────────────

    /// Start-up: every decision left in `posting` is reconciled before anything
    /// else touches it. One read pass runs now, within `budget`; a decision
    /// GitHub could not answer for keeps being read in the background (every
    /// `reconcile_retry`, at most `reconcile_attempts` times) and then ends
    /// `outcome_unknown`. Nothing is ever posted here.
    pub async fn reconcile_on_start(self: &Arc<Self>, budget: Duration) {
        for id in self.store.posting_ids() {
            if !self.claim(&id) {
                continue;
            }
            let known = matches!(
                tokio::time::timeout(budget, self.reconcile_once(&id)).await,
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
        tracing::info!(decision = %d.id, code = "outcome_unknown", "perri decision: not posted");
        let _ = self.store.finish(
            id,
            Finish::NotPosted {
                reason: NotPosted::OutcomeUnknown,
                review_ids: Vec::new(),
                digests: Vec::new(),
                per_pr,
            },
        );
    }

    /// One reconcile read: an own review on each head, submitted since the
    /// decision was created, means it was posted. None found while GitHub was
    /// readable: `outcome_unknown` (terminal, never re-posted).
    async fn reconcile_once(&self, id: &str) -> Reconciled {
        let Some(d) = self.store.get(id) else {
            return Reconciled::Known;
        };
        if d.state != DecisionState::Posting {
            return Reconciled::Known;
        }
        let Ok(me) = self.own_login().await else {
            return Reconciled::Unreadable;
        };
        let mut found: Vec<Option<u64>> = Vec::with_capacity(d.prs.len());
        for pr in &d.prs {
            match self.api.reviews(&pr.repo, pr.number).await {
                Ok(reviews) => found.push(
                    own_review_on_head(&reviews, &me, &pr.head_sha, d.created_at).map(|r| r.id),
                ),
                Err(_) => return Reconciled::Unreadable,
            }
        }
        let digest = d
            .answered
            .as_ref()
            .and_then(|a| review_for(&d, a.answer))
            .map(|r| review_digest(&r));
        let review_ids: Vec<u64> = found.iter().flatten().copied().collect();
        let digests: Vec<String> = match &digest {
            Some(dg) => review_ids.iter().map(|_| dg.clone()).collect(),
            None => Vec::new(),
        };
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
        let how = if found.iter().all(Option::is_some) {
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
