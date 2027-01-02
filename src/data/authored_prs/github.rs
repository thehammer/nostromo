//! This feature's own GitHub requests: the discovery search, the GraphQL detail
//! batch, the identity read and the organisation-name lookup.
//!
//! Deliberately not Perri's conditional GET: its errors and logs carry URLs,
//! and a URL names a repo and a PR number. Nothing here puts a URL, a title or
//! a login in an error. Every request carries [`USER_AGENT`] so the feature's
//! traffic can be told from Perri's (in a test, or in GitHub's own logs).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, ETAG, IF_NONE_MATCH, USER_AGENT as UA,
};
use serde::Deserialize;

use super::budget::{parse_retry_after, RateObs, Resource};
use super::classify::{RawMergeQueue, RawPr};
use super::exclude::ExcludedOrgs;
use super::snapshot::{safe_segment, valid_repo};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};

pub const USER_AGENT: &str = "nostromd authored-prs";

/// The discovery query: every open PR the token's user authored, any repo the
/// token can read. Never review-requested, never assigned.
pub const SEARCH_PATH: &str =
    "/search/issues?q=is:pr+is:open+author:@me+archived:false&sort=updated&order=desc&per_page=100";

const SEARCH_QUERY_END: &str = "+archived:false";

/// [`SEARCH_PATH`] with a `-org:<login>` qualifier per excluded owner, so an
/// excluded org can neither cost quota nor fill the 100-result page. Byte for
/// byte [`SEARCH_PATH`] when nothing is excluded.
pub fn search_path(excluded: &ExcludedOrgs) -> String {
    let at = SEARCH_PATH
        .find(SEARCH_QUERY_END)
        .map_or(0, |i| i + SEARCH_QUERY_END.len());
    let (head, tail) = SEARCH_PATH.split_at(at);
    format!("{head}{}{tail}", excluded.search_qualifiers())
}

pub const MAX_ALIASES: usize = 20;
/// GitHub's own advice for a secondary rate limit that names no `Retry-After`:
/// wait at least a minute.
pub const SECONDARY_WAIT: Duration = Duration::from_secs(60);
const MAX_BODY: usize = 16 * 1024 * 1024;
/// Changed files asked for in one page of [`Api::pull_files`].
pub const FILES_PER_PAGE: usize = 100;
/// Everything but the unreserved characters is encoded in a path segment.
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
/// How much of a 403's body is read to tell a secondary limit from a permission
/// refusal. The body is only matched against fixed phrases; it is never kept or logged.
const MAX_403_BODY: usize = 4 * 1024;

/// Why a request failed. No variant carries a URL or any response text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    /// 401.
    Unauthorized,
    /// 403 that is not a limit: the token or its SSO/permissions cannot do this. Not
    /// a pause; retrying every minute would never help.
    Forbidden,
    /// 429, or a 403 that is a limit: stop until `Retry-After`, the reset of an exhausted limit, or a minute.
    /// `wait` is the server's `Retry-After`; `None` means until the reset in `Meta::rate`
    /// (or a minute when there is none). `secondary`: GitHub's own secondary
    /// limit, which backs off further each time it comes again; a stated
    /// `Retry-After` or an exhausted allowance is obeyed as given.
    RateLimited {
        wait: Option<Duration>,
        secondary: bool,
    },
    /// Any other non-success status, or a body that could not be read.
    Status(u16),
    Transport,
    Malformed,
}

impl ApiError {
    /// A class name for logs; never content.
    pub fn class(&self) -> &'static str {
        match self {
            ApiError::Unauthorized => "unauthorized",
            ApiError::RateLimited { .. } => "rate_limited",
            ApiError::Forbidden => "forbidden",
            ApiError::Status(s) if *s >= 500 => "server_error",
            ApiError::Status(_) => "client_error",
            ApiError::Transport => "transport",
            ApiError::Malformed => "malformed",
        }
    }
}

/// What came back, apart from the body.
#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub etag: Option<String>,
    pub rate: Option<(Resource, RateObs)>,
    /// Organisation ids named by `X-GitHub-SSO: partial-results; organizations=…`.
    pub sso_orgs: Vec<u64>,
}

pub struct Reply {
    pub status: u16,
    pub meta: Meta,
    pub body: Vec<u8>,
}

/// A failed request, with whatever rate reading came with it.
pub struct Failure {
    pub error: ApiError,
    pub meta: Meta,
}

/// One pull request as [`Api::pull`] reads it. The body is handed back to be
/// read and is not to be kept.
pub struct Pull {
    /// The head commit: 40 or 64 hex digits.
    pub head: String,
    pub merged: bool,
    pub body: String,
    pub changed_files: Option<u64>,
}

/// One changed file of a pull request, as GitHub lists it.
#[derive(Deserialize)]
pub struct PullFile {
    pub filename: String,
    pub status: String,
    #[serde(default)]
    pub previous_filename: Option<String>,
    #[serde(default)]
    pub patch: Option<String>,
    #[serde(default)]
    pub changes: u64,
}

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    token: String,
    base: String,
    /// Built once: the exclusion list is fixed for the daemon's life, so the
    /// search ETag never belongs to a different query.
    search_path: String,
    /// Reads of GitHub that have started and not yet returned: see
    /// [`Api::in_flight`]. Shared by every clone.
    in_flight: Arc<AtomicUsize>,
    /// The detail and conflict reads ask for what readiness needs.
    ask_readiness: bool,
}

/// One read of GitHub in progress; counted from the moment it starts until its
/// reply has been read (or it is dropped).
struct InFlight(Arc<AtomicUsize>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn header_str<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

/// Does this 403's body (read up to [`MAX_403_BODY`] bytes, nothing kept) name a
/// secondary / abuse rate limit?
async fn says_secondary_limit(resp: &mut reqwest::Response) -> bool {
    let mut head: Vec<u8> = Vec::new();
    while head.len() < MAX_403_BODY {
        match resp.chunk().await {
            Ok(Some(c)) => head.extend_from_slice(&c[..c.len().min(MAX_403_BODY - head.len())]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&head).to_lowercase();
    text.contains("secondary rate limit") || text.contains("abuse")
}

/// What a 403 or 429 says about a limit.
enum Limit {
    /// GitHub gave a `Retry-After`.
    Stated(Duration),
    /// The allowance is spent: wait for its reset.
    UntilReset,
    /// A secondary limit that names no wait.
    Secondary,
}

/// A 403 or 429 is a limit when it carries `Retry-After`, shows an allowance
/// of zero, is a 429, or is a 403 whose body names a secondary limit; any
/// other 403 is a permission refusal (`None`) and waiting would not help.
/// One reading for every request, reads and merges alike.
async fn limit_of(
    resp: &mut reqwest::Response,
    status: u16,
    retry_after: Option<Duration>,
    exhausted: bool,
) -> Option<Limit> {
    if let Some(wait) = retry_after {
        Some(Limit::Stated(wait))
    } else if exhausted {
        Some(Limit::UntilReset)
    } else if status == 403 && !says_secondary_limit(resp).await {
        None
    } else {
        Some(Limit::Secondary)
    }
}

/// How long a limit on a merge request says to wait: the server's wait, or
/// else the reset of the spent allowance, or else (neither) a minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitWait {
    pub wait: Option<Duration>,
    pub reset: Option<DateTime<Utc>>,
}

impl LimitWait {
    /// A secondary limit that names no wait.
    pub fn secondary() -> Self {
        LimitWait {
            wait: Some(SECONDARY_WAIT),
            reset: None,
        }
    }

    fn of(limit: Limit, meta: &Meta) -> Self {
        match limit {
            Limit::Stated(w) => LimitWait {
                wait: Some(w),
                reset: None,
            },
            Limit::UntilReset => LimitWait {
                wait: None,
                reset: meta.rate.map(|(_, o)| o.reset),
            },
            Limit::Secondary => LimitWait::secondary(),
        }
    }
}

fn read_meta(h: &HeaderMap) -> Meta {
    let rate = (|| {
        let resource = Resource::from_header(header_str(h, "x-ratelimit-resource")?)?;
        let remaining = header_str(h, "x-ratelimit-remaining")?.parse().ok()?;
        let limit = header_str(h, "x-ratelimit-limit")?.parse().ok()?;
        let reset: i64 = header_str(h, "x-ratelimit-reset")?.parse().ok()?;
        let reset = Utc.timestamp_opt(reset, 0).single()?;
        Some((
            resource,
            RateObs {
                remaining,
                limit,
                reset,
            },
        ))
    })();
    let sso_orgs = header_str(h, "x-github-sso")
        .and_then(|v| v.split("organizations=").nth(1))
        .map(|ids| {
            ids.split(',')
                .filter_map(|i| i.trim().parse::<u64>().ok())
                .take(10)
                .collect()
        })
        .unwrap_or_default();
    Meta {
        etag: h.get(ETAG).and_then(|v| v.to_str().ok()).map(str::to_owned),
        rate,
        sso_orgs,
    }
}

impl Api {
    pub fn new(http: reqwest::Client, token: String, base: String) -> Self {
        Api {
            http,
            token,
            base: base.trim_end_matches('/').to_owned(),
            search_path: SEARCH_PATH.to_owned(),
            in_flight: Arc::new(AtomicUsize::new(0)),
            ask_readiness: false,
        }
    }

    /// How many reads of GitHub this client (and its clones) has started and
    /// not finished: sent, waiting for the reply, or reading it. Zero means
    /// none of the engine's reads is on the wire. The tests' rig waits on it
    /// before moving the clock: a request in flight is invisible from outside
    /// (the fake has not seen it yet, or the engine has not read the answer),
    /// so "nothing observable happened for a moment" is not "idle".
    ///
    /// Reads only (`user`, `org_name`, the search and the detail queries). A
    /// merge or an enqueue is something a person asked for, and whoever asked
    /// waits for its answer.
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    fn begin(&self) -> InFlight {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        InFlight(Arc::clone(&self.in_flight))
    }

    /// The same client, its discovery search leaving `excluded` owners out.
    pub fn excluding(mut self, excluded: &ExcludedOrgs) -> Self {
        self.search_path = search_path(excluded);
        self
    }

    /// The same client, its detail and conflict reads also asking for what
    /// [`super::readiness`] needs. The merge's own read never changes.
    pub fn asking_readiness(mut self, ask: bool) -> Self {
        self.ask_readiness = ask;
        self
    }

    fn headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        h.insert(
            "X-GitHub-Api-Version",
            HeaderValue::from_static("2022-11-28"),
        );
        h.insert(UA, HeaderValue::from_static(USER_AGENT));
        if let Ok(mut v) = HeaderValue::from_str(&format!("Bearer {}", self.token)) {
            v.set_sensitive(true);
            h.insert(AUTHORIZATION, v);
        }
        h
    }

    async fn finish(&self, mut resp: reqwest::Response) -> Result<Reply, Failure> {
        let status = resp.status().as_u16();
        let meta = read_meta(resp.headers());
        let retry_after = header_str(resp.headers(), "retry-after").and_then(parse_retry_after);
        let remaining_zero = meta.rate.is_some_and(|(_, o)| o.remaining == 0);
        if status == 401 {
            return Err(Failure {
                error: ApiError::Unauthorized,
                meta,
            });
        }
        if status == 429 || status == 403 {
            // A 403 with allowance left and no `Retry-After` is a limit only when
            // GitHub's body says so; otherwise the token lacks access (SSO,
            // permission) and waiting a minute will not change that.
            let error = match limit_of(&mut resp, status, retry_after, remaining_zero).await {
                Some(Limit::Stated(wait)) => ApiError::RateLimited {
                    wait: Some(wait),
                    secondary: false,
                },
                Some(Limit::UntilReset) => ApiError::RateLimited {
                    wait: None,
                    secondary: false,
                },
                Some(Limit::Secondary) => ApiError::RateLimited {
                    wait: Some(SECONDARY_WAIT),
                    secondary: true,
                },
                None => ApiError::Forbidden,
            };
            return Err(Failure { error, meta });
        }
        if status == 304 {
            return Ok(Reply {
                status,
                meta,
                body: Vec::new(),
            });
        }
        if !(200..300).contains(&status) {
            return Err(Failure {
                error: ApiError::Status(status),
                meta,
            });
        }
        match resp.bytes().await {
            Ok(b) if b.len() <= MAX_BODY => Ok(Reply {
                status,
                meta,
                body: b.to_vec(),
            }),
            Ok(_) => Err(Failure {
                error: ApiError::Malformed,
                meta,
            }),
            Err(_) => Err(Failure {
                error: ApiError::Transport,
                meta,
            }),
        }
    }

    async fn get(&self, path: &str, etag: Option<&str>) -> Result<Reply, Failure> {
        let mut req = self
            .http
            .get(format!("{}{}", self.base, path))
            .headers(self.headers());
        if let Some(e) = etag {
            if let Ok(v) = HeaderValue::from_str(e) {
                req = req.header(IF_NONE_MATCH, v);
            }
        }
        match req.send().await {
            Ok(r) => self.finish(r).await,
            Err(_) => Err(Failure {
                error: ApiError::Transport,
                meta: Meta::default(),
            }),
        }
    }

    /// The login the token belongs to (`GET /user`, charged 1).
    pub async fn user(&self) -> Result<(String, Meta), Failure> {
        let _in_flight = self.begin();
        #[derive(Deserialize)]
        struct U {
            login: String,
        }
        let reply = self.get("/user", None).await?;
        let u: U = serde_json::from_slice(&reply.body).map_err(|_| Failure {
            error: ApiError::Malformed,
            meta: reply.meta.clone(),
        })?;
        Ok((u.login, reply.meta))
    }

    /// An organisation's login by id (`GET /organizations/{id}`, charged 1).
    pub async fn org_name(&self, id: u64) -> Result<(String, Meta), Failure> {
        let _in_flight = self.begin();
        #[derive(Deserialize)]
        struct O {
            login: String,
        }
        let reply = self.get(&format!("/organizations/{id}"), None).await?;
        let o: O = serde_json::from_slice(&reply.body).map_err(|_| Failure {
            error: ApiError::Malformed,
            meta: reply.meta.clone(),
        })?;
        Ok((o.login, reply.meta))
    }

    /// The discovery search. `None` items means 304: reuse the last list.
    pub async fn search(&self, etag: Option<&str>) -> Result<SearchResult, Failure> {
        let _in_flight = self.begin();
        let reply = self.get(&self.search_path, etag).await?;
        if reply.status == 304 {
            return Ok(SearchResult {
                meta: reply.meta,
                page: None,
            });
        }
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            total_count: u32,
            #[serde(default)]
            items: Vec<RawItem>,
        }
        #[derive(Deserialize)]
        struct RawItem {
            number: u64,
            #[serde(default)]
            title: String,
            updated_at: DateTime<Utc>,
            #[serde(default)]
            draft: Option<bool>,
            #[serde(default)]
            repository_url: String,
            #[serde(default)]
            user: Option<RawUser>,
        }
        #[derive(Deserialize)]
        struct RawUser {
            #[serde(default)]
            login: String,
        }
        let raw: Raw = serde_json::from_slice(&reply.body).map_err(|_| Failure {
            error: ApiError::Malformed,
            meta: reply.meta.clone(),
        })?;
        let items = raw
            .items
            .into_iter()
            .filter_map(|i| {
                let repo = repo_from_url(&i.repository_url)?;
                Some(SearchItem {
                    repo,
                    number: i.number,
                    title: i.title,
                    updated_at: i.updated_at,
                    draft: i.draft.unwrap_or(false),
                    login: i.user.map(|u| u.login).unwrap_or_default(),
                })
            })
            .collect();
        Ok(SearchResult {
            meta: reply.meta,
            page: Some(SearchPage {
                total_count: raw.total_count,
                items,
            }),
        })
    }

    /// One GraphQL detail batch, at most [`MAX_ALIASES`] PRs. Result `i` is
    /// the `i`th target's PR, or `None` when GitHub gave none (no access, gone).
    pub async fn detail(&self, targets: &[Target]) -> Result<DetailBatch, Failure> {
        let query = if self.ask_readiness {
            ready_detail_query(targets)
        } else {
            detail_query(targets)
        };
        self.run_detail(query, targets.len()).await
    }

    /// One PR as the merge needs it, read right now: the detail fields plus
    /// `mergeable` and `mergeStateStatus`. `None` when GitHub gave none.
    pub async fn detail_for_merge(&self, target: &Target) -> Result<Option<RawPr>, Failure> {
        let batch = self
            .run_detail(merge_query(std::slice::from_ref(target)), 1)
            .await?;
        Ok(batch.prs.into_iter().next().flatten())
    }

    /// The engine's conflict check: the detail fields plus `mergeable`,
    /// `mergeStateStatus` and the base tip, for at most [`MAX_ALIASES`] PRs.
    pub async fn mergeability(&self, targets: &[Target]) -> Result<DetailBatch, Failure> {
        let query = if self.ask_readiness {
            ready_mergeability_query(targets)
        } else {
            mergeability_query(targets)
        };
        self.run_detail(query, targets.len()).await
    }

    /// POST one GraphQL query and return the parsed reply once it is known to
    /// carry a `data` object: a transport failure, a malformed body and a
    /// secondary rate limit (a 200 with `errors[].type == RATE_LIMITED`) are
    /// the `Failure`s.
    async fn graphql(&self, query: String) -> Result<(serde_json::Value, Meta), Failure> {
        let req = self
            .http
            .post(format!("{}/graphql", self.base))
            .headers(self.headers())
            .json(&serde_json::json!({ "query": query }));
        let reply = match req.send().await {
            Ok(r) => self.finish(r).await?,
            Err(_) => {
                return Err(Failure {
                    error: ApiError::Transport,
                    meta: Meta::default(),
                })
            }
        };
        let v: serde_json::Value = serde_json::from_slice(&reply.body).map_err(|_| Failure {
            error: ApiError::Malformed,
            meta: reply.meta.clone(),
        })?;
        let rate_limited = v
            .get("errors")
            .and_then(|e| e.as_array())
            .is_some_and(|errs| {
                errs.iter()
                    .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("RATE_LIMITED"))
            });
        if rate_limited {
            let exhausted = reply.meta.rate.is_some_and(|(_, o)| o.remaining == 0);
            return Err(Failure {
                error: ApiError::RateLimited {
                    wait: (!exhausted).then_some(SECONDARY_WAIT),
                    secondary: !exhausted,
                },
                meta: reply.meta,
            });
        }
        if !v.get("data").is_some_and(|d| d.is_object()) {
            return Err(Failure {
                error: ApiError::Malformed,
                meta: reply.meta,
            });
        }
        Ok((v, reply.meta))
    }

    /// The state of up to [`MAX_ALIASES`] PRs and nothing else (no body,
    /// reviews or checks): one entry per target, `None` where GitHub gave none.
    pub async fn pr_states(&self, targets: &[Target]) -> Result<Vec<Option<RawPrState>>, Failure> {
        let _in_flight = self.begin();
        let (v, _meta) = self.graphql(pr_state_query(targets)).await?;
        Ok((0..targets.len().min(MAX_ALIASES))
            .map(|i| {
                v.pointer(&format!("/data/p{i}/pullRequest"))
                    .filter(|p| !p.is_null())
                    .and_then(|p| serde_json::from_value::<RawPrState>(p.clone()).ok())
            })
            .collect())
    }

    /// `GET /repos/{owner}/{repo}/pulls/{number}`: the head, whether it is
    /// merged, and the body.
    pub async fn pull(&self, owner: &str, repo: &str, number: u64) -> Result<Pull, Failure> {
        #[derive(Deserialize)]
        struct P {
            head: Head,
            #[serde(default)]
            merged: bool,
            #[serde(default)]
            body: Option<String>,
            #[serde(default)]
            changed_files: Option<u64>,
        }
        #[derive(Deserialize)]
        struct Head {
            sha: String,
        }
        let (p, meta): (P, Meta) = self.read_pull(owner, repo, number, "").await?;
        let sha = p.head.sha;
        if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Failure {
                error: ApiError::Malformed,
                meta,
            });
        }
        Ok(Pull {
            head: sha,
            merged: p.merged,
            body: p.body.unwrap_or_default(),
            changed_files: p.changed_files,
        })
    }

    /// Page `page` (from 1) of the files a pull request changes,
    /// [`FILES_PER_PAGE`] to a page.
    pub async fn pull_files(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        page: usize,
    ) -> Result<Vec<PullFile>, Failure> {
        let tail = format!("/files?per_page={FILES_PER_PAGE}&page={page}");
        let (files, _meta) = self.read_pull(owner, repo, number, &tail).await?;
        Ok(files)
    }

    async fn read_pull<T: serde::de::DeserializeOwned>(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        tail: &str,
    ) -> Result<(T, Meta), Failure> {
        let _in_flight = self.begin();
        if !safe_segment(owner) || !safe_segment(repo) {
            return Err(Failure {
                error: ApiError::Malformed,
                meta: Meta::default(),
            });
        }
        let path = format!("/repos/{owner}/{repo}/pulls/{number}{tail}");
        let reply = self.get(&path, None).await?;
        match serde_json::from_slice(&reply.body) {
            Ok(value) => Ok((value, reply.meta)),
            Err(_) => Err(Failure {
                error: ApiError::Malformed,
                meta: reply.meta,
            }),
        }
    }

    /// How `head` (a commit oid) stands to the branch `base`: GitHub's compare
    /// `status` (`identical`, `behind`, `ahead` or `diverged`), `None` when it
    /// gave none. `base` may hold any character; `owner` and `repo` must be
    /// safe segments.
    pub async fn compare_status(
        &self,
        owner: &str,
        repo: &str,
        base: &str,
        head: &str,
    ) -> Result<Option<String>, Failure> {
        let _in_flight = self.begin();
        #[derive(Deserialize)]
        struct C {
            status: Option<String>,
        }
        if !safe_segment(owner) || !safe_segment(repo) {
            return Err(Failure {
                error: ApiError::Malformed,
                meta: Meta::default(),
            });
        }
        let base = utf8_percent_encode(base, PATH_SEGMENT);
        // Only the status is read, so the shortest page of commits will do.
        let path = format!("/repos/{owner}/{repo}/compare/{base}...{head}?per_page=1");
        let reply = self.get(&path, None).await?;
        let c: C = serde_json::from_slice(&reply.body).map_err(|_| Failure {
            error: ApiError::Malformed,
            meta: reply.meta.clone(),
        })?;
        Ok(c.status)
    }

    async fn run_detail(&self, query: String, count: usize) -> Result<DetailBatch, Failure> {
        let _in_flight = self.begin();
        let (v, meta) = self.graphql(query).await?;
        let data = v.get("data").expect("graphql checked data");
        let cost = data
            .pointer("/rateLimit/cost")
            .and_then(|c| c.as_u64())
            .unwrap_or(1);
        let errors = v.get("errors").and_then(|e| e.as_array());
        let prs = (0..count)
            .map(|i| {
                data.get(format!("p{i}"))
                    .and_then(|r| r.get("pullRequest"))
                    .filter(|p| !p.is_null())
                    .and_then(|p| serde_json::from_value::<RawPr>(p.clone()).ok())
                    .map(|mut raw| {
                        // A field GitHub could not resolve comes back `null` beside an
                        // error: that is "could not read", never "there is no queue".
                        if errors.is_some_and(|e| queue_field_failed(e, i)) {
                            raw.merge_queue = None;
                            raw.repository.merge_queue = None;
                        }
                        raw.required_unreadable =
                            errors.is_some_and(|e| required_field_failed(e, i));
                        raw
                    })
            })
            .collect::<Vec<_>>();
        let mut prs = prs;
        let extra = self.read_base_queues(&mut prs).await;
        Ok(DetailBatch {
            meta,
            cost: cost + extra,
            prs,
        })
    }

    /// The second read: `repository.mergeQueue(branch: <base>)` for every open PR
    /// whose base is not the default branch (the default branch's queue came
    /// with the first answer). A PR whose read fails keeps `None` (unknown):
    /// nothing here fails the batch. Returns the GraphQL points it cost.
    async fn read_base_queues(&self, prs: &mut [Option<RawPr>]) -> u64 {
        let wanted: Vec<(usize, String, String, String)> = prs
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let p = p.as_ref().filter(|p| p.needs_base_queue_read())?;
                let (owner, name) = p.repository.name_with_owner.split_once('/')?;
                (safe_segment(owner) && safe_segment(name)).then(|| {
                    (
                        i,
                        owner.to_owned(),
                        name.to_owned(),
                        p.base_ref_name.clone(),
                    )
                })
            })
            .collect();
        if wanted.is_empty() {
            return 0;
        }
        let (query, variables) = base_queue_query(&wanted);
        let req = self
            .http
            .post(format!("{}/graphql", self.base))
            .headers(self.headers())
            .json(&serde_json::json!({ "query": query, "variables": variables }));
        let Ok(resp) = req.send().await else {
            return 0;
        };
        let Ok(reply) = self.finish(resp).await else {
            return 0;
        };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&reply.body) else {
            return 0;
        };
        let Some(data) = v.get("data").filter(|d| d.is_object()) else {
            return 0;
        };
        let errors = v.get("errors").and_then(|e| e.as_array());
        for (k, (i, ..)) in wanted.iter().enumerate() {
            let failed = errors.is_some_and(|e| base_queue_failed(e, k));
            let read = data
                .get(format!("b{k}"))
                .and_then(|r| r.as_object())
                .filter(|_| !failed)
                .and_then(|r| r.get("mergeQueue"))
                .and_then(|q| match q {
                    serde_json::Value::Null => Some(None),
                    other => serde_json::from_value::<RawMergeQueue>(other.clone())
                        .ok()
                        .map(Some),
                });
            if let Some(Some(raw)) = prs.get_mut(*i) {
                raw.base_branch_queue = read;
            }
        }
        data.pointer("/rateLimit/cost")
            .and_then(|c| c.as_u64())
            .unwrap_or(1)
    }

    /// Squash-merge the PR, and only if its head is still `sha`
    /// (`PUT /repos/{repo}/pulls/{number}/merge`). The body is the method and
    /// the SHA and nothing else: no admin or bypass parameter, no commit
    /// message. GitHub's reply text is never read: only the status says what
    /// happened.
    pub async fn merge(&self, repo: &str, number: u64, sha: &str) -> Result<(), MergeError> {
        if !valid_repo(repo) {
            return Err(MergeError::NotFound);
        }
        let mut resp = self
            .http
            .put(format!("{}/repos/{repo}/pulls/{number}/merge", self.base))
            .headers(self.headers())
            .json(&serde_json::json!({ "merge_method": "squash", "sha": sha }))
            .send()
            .await
            .map_err(|_| MergeError::Transport)?;
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(());
        }
        if status == 401 {
            return Err(MergeError::Unauthorized);
        }
        if status == 429 || status == 403 {
            // A limit when GitHub says so, and a token without the right to
            // merge otherwise.
            return Err(merge_limit(&mut resp, status).await);
        }
        Err(match status {
            404 => MergeError::NotFound,
            405 => MergeError::NotAllowed,
            409 => MergeError::HeadMoved,
            422 => MergeError::Unmergeable,
            _ => MergeError::Transport,
        })
    }

    /// Add the PR (GraphQL node id `node_id`) to its merge queue, and only if
    /// its head is still `head`. GitHub's reply text is never forwarded or
    /// logged: the HTTP status, the error `type` and, for the one distinction
    /// those cannot make (the head moved), a bounded look at the message decide.
    pub async fn enqueue(&self, node_id: &str, head: &str) -> Result<(), MergeError> {
        if node_id.is_empty()
            || node_id.len() > 100
            || !node_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'=')
        {
            return Err(MergeError::Unmergeable);
        }
        let mut resp = self
            .http
            .post(format!("{}/graphql", self.base))
            .headers(self.headers())
            .json(&serde_json::json!({
                "query": ENQUEUE_MUTATION,
                "variables": { "pr": node_id, "head": head },
            }))
            .send()
            .await
            .map_err(|_| MergeError::Transport)?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => {}
            401 => return Err(MergeError::Unauthorized),
            429 | 403 => return Err(merge_limit(&mut resp, status).await),
            404 => return Err(MergeError::NotFound),
            _ => return Err(MergeError::Transport),
        }
        let body = resp.bytes().await.map_err(|_| MergeError::Transport)?;
        if body.len() > MAX_BODY {
            return Err(MergeError::Transport);
        }
        let v: serde_json::Value =
            serde_json::from_slice(&body).map_err(|_| MergeError::Transport)?;
        if let Some(errors) = v
            .get("errors")
            .and_then(|e| e.as_array())
            .filter(|e| !e.is_empty())
        {
            return Err(classify_enqueue_errors(errors));
        }
        let entry = v.pointer("/data/enqueuePullRequest/mergeQueueEntry");
        if entry.is_some_and(|e| e.is_object()) {
            Ok(())
        } else {
            Err(MergeError::Unmergeable)
        }
    }
}

/// A merge request's 403 or 429: the limit it carries (and the wait it gave),
/// or `Forbidden` for a permission refusal.
async fn merge_limit(resp: &mut reqwest::Response, status: u16) -> MergeError {
    let meta = read_meta(resp.headers());
    let retry_after = header_str(resp.headers(), "retry-after").and_then(parse_retry_after);
    let exhausted = meta.rate.is_some_and(|(_, o)| o.remaining == 0);
    match limit_of(resp, status, retry_after, exhausted).await {
        Some(limit) => MergeError::RateLimited(LimitWait::of(limit, &meta)),
        None => MergeError::Forbidden,
    }
}

/// The second read's query: one alias per PR, the branch passed as a variable
/// (a branch name is never spliced into the query text).
fn base_queue_query(wanted: &[(usize, String, String, String)]) -> (String, serde_json::Value) {
    let mut decls = Vec::new();
    let mut body = String::new();
    let mut vars = serde_json::Map::new();
    for (k, (_, owner, name, base)) in wanted.iter().enumerate() {
        decls.push(format!("$b{k}: String!"));
        body.push_str(&format!(
            "  b{k}: repository(owner: \"{owner}\", name: \"{name}\") {{ mergeQueue(branch: $b{k}) {{ id }} }}\n"
        ));
        vars.insert(format!("b{k}"), serde_json::Value::String(base.clone()));
    }
    (
        format!(
            "query AuthoredPrBaseQueue({}) {{\n  rateLimit {{ cost remaining limit resetAt }}\n{body}}}\n",
            decls.join(", ")
        ),
        serde_json::Value::Object(vars),
    )
}

/// Did GraphQL report an error on alias `b{index}` of the second read?
fn base_queue_failed(errors: &[serde_json::Value], index: usize) -> bool {
    let alias = format!("b{index}");
    errors.iter().any(|e| {
        e.get("path")
            .and_then(|p| p.as_array())
            .and_then(|p| p.first())
            .and_then(|a| a.as_str())
            == Some(alias.as_str())
    })
}

/// Did GraphQL report an error on one of the merge queue fields of alias `p{index}`?
fn queue_field_failed(errors: &[serde_json::Value], index: usize) -> bool {
    let alias = format!("p{index}");
    errors.iter().any(|e| {
        let Some(path) = e.get("path").and_then(|p| p.as_array()) else {
            return false;
        };
        path.first().and_then(|a| a.as_str()) == Some(alias.as_str())
            && path.iter().any(|seg| {
                matches!(
                    seg.as_str(),
                    Some("mergeQueue" | "isInMergeQueue" | "mergeQueueEntry")
                )
            })
    })
}

/// Did GraphQL report an error on a field of alias `p{index}` that says which
/// checks the base branch requires?
fn required_field_failed(errors: &[serde_json::Value], index: usize) -> bool {
    let alias = format!("p{index}");
    errors.iter().any(|e| {
        let Some(path) = e.get("path").and_then(|p| p.as_array()) else {
            return false;
        };
        path.first().and_then(|a| a.as_str()) == Some(alias.as_str())
            && path.iter().any(|seg| {
                matches!(
                    seg.as_str(),
                    Some("baseRef" | "refUpdateRule" | "branchProtectionRule" | "rules")
                )
            })
    })
}

/// The structured name of a GraphQL error: GitHub's `type`, or the spec's
/// `extensions.code`, upper-cased.
fn error_kinds(e: &serde_json::Value) -> Vec<String> {
    [
        e.get("type").and_then(|t| t.as_str()),
        e.pointer("/extensions/code").and_then(|t| t.as_str()),
    ]
    .into_iter()
    .flatten()
    .map(|k| k.to_ascii_uppercase())
    .collect()
}

/// What GraphQL errors on an enqueue come to. Anything not recognised is GitHub
/// declining to enqueue (`Unmergeable`: `queue_refused`).
///
/// The structured name (`type` or `extensions.code`) decides wherever GitHub
/// gives one. GitHub's real wording for a moved head is unverified, so the
/// message text is the last resort for that one distinction only, and a miss
/// is a refusal that sends nothing more.
fn classify_enqueue_errors(errors: &[serde_json::Value]) -> MergeError {
    let has = |names: &[&str]| {
        errors
            .iter()
            .any(|e| error_kinds(e).iter().any(|k| names.contains(&k.as_str())))
    };
    if has(&["RATE_LIMITED"]) {
        return MergeError::RateLimited(LimitWait::secondary());
    }
    if has(&["FORBIDDEN", "INSUFFICIENT_SCOPES"]) {
        return MergeError::Forbidden;
    }
    if has(&["NOT_FOUND"]) {
        return MergeError::NotFound;
    }
    if has(&[
        "STALE_HEAD",
        "HEAD_OID_MISMATCH",
        "EXPECTED_HEAD_OID_MISMATCH",
        "HEAD_CHANGED",
    ]) {
        return MergeError::HeadMoved;
    }
    let head_moved = errors.iter().any(|e| {
        let m = e
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        m.contains("head")
            && ["modified", "match", "expected", "changed"]
                .iter()
                .any(|w| m.contains(w))
    });
    if head_moved {
        MergeError::HeadMoved
    } else {
        MergeError::Unmergeable
    }
}

/// The one mutation that adds a PR to its base branch's merge queue. It carries
/// the PR's node id and the head it must still be at (`expectedHeadOid`), and
/// nothing else: `jump` would skip the queue and is never sent, and there is no
/// admin or bypass input.
const ENQUEUE_MUTATION: &str = "mutation EnqueueAuthoredPr($pr: ID!, $head: GitObjectID!) { enqueuePullRequest(input: { pullRequestId: $pr, expectedHeadOid: $head }) { mergeQueueEntry { id } } }";

/// Why a merge request did not merge. No variant carries any response text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeError {
    /// 401.
    Unauthorized,
    /// 403 that is not a rate limit: the token may not merge here.
    Forbidden,
    /// 404.
    NotFound,
    /// 405: GitHub says the PR is not mergeable now (a protection rule).
    NotAllowed,
    /// 409: the head is no longer the SHA that was sent.
    HeadMoved,
    /// 422.
    Unmergeable,
    /// 429, or a 403 that carries a limit, with the wait it gave.
    RateLimited(LimitWait),
    /// No answer, or an unexpected status.
    Transport,
}

pub struct SearchResult {
    pub meta: Meta,
    pub page: Option<SearchPage>,
}

#[derive(Debug, Clone)]
pub struct SearchPage {
    pub total_count: u32,
    pub items: Vec<SearchItem>,
}

#[derive(Debug, Clone)]
pub struct SearchItem {
    /// `owner/name` as GitHub spells it.
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub updated_at: DateTime<Utc>,
    pub draft: bool,
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
}

pub struct DetailBatch {
    pub meta: Meta,
    /// GraphQL points this request cost.
    pub cost: u64,
    pub prs: Vec<Option<RawPr>>,
}

/// `owner/name` from `…/repos/<owner>/<name>`.
fn repo_from_url(url: &str) -> Option<String> {
    let mut parts = url.rsplit('/');
    let name = parts.next()?;
    let owner = parts.next()?;
    (safe_segment(owner) && safe_segment(name)).then(|| format!("{owner}/{name}"))
}

/// The one query this feature sends. It names counts, states, timestamps and
/// logins only: never `body`, `bodyText`, `bodyHTML`, or a check's `output`,
/// `summary` or `text`.
pub fn detail_query(targets: &[Target]) -> String {
    query_with("AuthoredPrDetail", targets, "")
}

/// The detail query plus `mergeable` and `mergeStateStatus`: what the merge reads
/// right before it acts. Never sent by the poll, so the poll's cost is unchanged.
pub fn merge_query(targets: &[Target]) -> String {
    query_with("AuthoredPrDetail", targets, " mergeable mergeStateStatus")
}

/// The detail query plus `mergeable`, `mergeStateStatus` and the base branch's
/// tip: what the engine's conflict check reads for a merge-ready PR. Its own
/// operation name, so a test (or a log) can tell it from the poll's and the
/// Merge verb's reads. Never sent for a PR outside the merge-ready set.
pub fn mergeability_query(targets: &[Target]) -> String {
    query_with(
        "AuthoredPrMergeability",
        targets,
        " mergeable mergeStateStatus baseRef { target { oid } }",
    )
}

/// What [`super::readiness`] reads on top of a detail read: whether GitHub
/// would merge the PR, and which checks the base branch requires. Names,
/// states and counts only.
const READY_FIELDS: &str = " mergeable mergeStateStatus reviewDecision baseRef { target { oid } refUpdateRule { requiredStatusCheckContexts } branchProtectionRule { requiresStatusChecks requiredStatusCheckContexts requiresApprovingReviews requiresConversationResolution requiresCommitSignatures requiresDeployments lockBranch restrictsPushes } rules(first: 50) { totalCount nodes { type parameters { __typename ... on RequiredStatusChecksParameters { requiredStatusChecks { context } } ... on PullRequestParameters { requiredReviewThreadResolution } } } } }";

/// [`detail_query`] plus what [`super::readiness`] needs.
pub fn ready_detail_query(targets: &[Target]) -> String {
    query_with("AuthoredPrDetail", targets, READY_FIELDS)
}

/// [`mergeability_query`] plus what [`super::readiness`] needs.
pub fn ready_mergeability_query(targets: &[Target]) -> String {
    query_with("AuthoredPrMergeability", targets, READY_FIELDS)
}

/// Lambert's read of PR state: one alias per target, the fields that decide
/// open / merged / closed and nothing else (no body, comments or checks).
pub fn pr_state_query(targets: &[Target]) -> String {
    let mut q =
        String::from("query LambertPrState {\n  rateLimit { cost remaining limit resetAt }\n");
    for (i, t) in targets.iter().take(MAX_ALIASES).enumerate() {
        if let Some((owner, name)) = t.repo.split_once('/') {
            if safe_segment(owner) && safe_segment(name) {
                q.push_str(&format!(
                    "  p{i}: repository(owner: \"{owner}\", name: \"{name}\") {{ pullRequest(number: {}) {{ ...LambertPr }} }}\n",
                    t.number
                ));
            }
        }
    }
    q.push_str("}\n");
    q.push_str(
        "fragment LambertPr on PullRequest { number title state merged mergedAt updatedAt url baseRefName mergeCommit { oid } repository { defaultBranchRef { name } } }\n",
    );
    q
}

/// One PR's state as [`pr_state_query`] reads it.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawPrState {
    pub number: u64,
    #[serde(default)]
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub merged: bool,
    pub merged_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub url: String,
    pub base_ref_name: Option<String>,
    pub merge_commit: Option<RawCommit>,
    pub repository: Option<RawRepository>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct RawCommit {
    pub oid: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawRepository {
    pub default_branch_ref: Option<RawRef>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct RawRef {
    pub name: String,
}

const FRAGMENT: &str = "fragment AuthoredPr on PullRequest {
  id number title isDraft state merged updatedAt isInMergeQueue mergeQueue { id } mergeQueueEntry { state position }{EXTRA}
  author { __typename login }
  baseRefName headRefName headRefOid isCrossRepository
  repository { nameWithOwner defaultBranchRef { name } mergeQueue { id } }
  commits(last: 1) { nodes { commit { committedDate statusCheckRollup { state contexts(first: 100) { totalCount nodes { __typename ... on CheckRun { name status conclusion } ... on StatusContext { context state } } } } } } }
  latestOpinionatedReviews(first: 20) { nodes { state author { __typename login } } }
  reviewRequests(first: 20) { nodes { requestedReviewer { __typename ... on User { login } ... on Team { slug organization { login } } ... on Bot { login } } } }
  reviewThreads(first: 100) { totalCount nodes { isResolved } }
  comments(last: 100) { nodes { createdAt author { __typename login } } }
  reviews(last: 50) { nodes { submittedAt author { __typename login } comments { totalCount } } }
}
";

fn query_with(operation: &str, targets: &[Target], extra_fields: &str) -> String {
    let mut q = format!("query {operation} {{\n  rateLimit {{ cost remaining limit resetAt }}\n");
    for (i, t) in targets.iter().take(MAX_ALIASES).enumerate() {
        if let Some((owner, name)) = t.repo.split_once('/') {
            if safe_segment(owner) && safe_segment(name) {
                q.push_str(&format!(
                    "  p{i}: repository(owner: \"{owner}\", name: \"{name}\") {{ pullRequest(number: {}) {{ ...AuthoredPr }} }}\n",
                    t.number
                ));
            }
        }
    }
    q.push_str("}\n");
    q.push_str(&FRAGMENT.replacen("{EXTRA}", extra_fields, 1));
    q
}

#[cfg(test)]
mod query_tests {
    use super::*;

    fn one() -> Vec<Target> {
        vec![Target {
            repo: "o/r".to_owned(),
            number: 7,
        }]
    }

    #[test]
    fn the_poll_and_merge_queries_keep_their_operation_and_never_name_the_new_fields() {
        let detail = detail_query(&one());
        assert!(detail.starts_with("query AuthoredPrDetail {\n"));
        assert!(!detail.contains("mergeable"));
        assert!(!detail.contains("baseRef {"));
        let merge = merge_query(&one());
        assert!(merge.starts_with("query AuthoredPrDetail {\n"));
        assert!(merge.contains(" mergeable mergeStateStatus"));
        assert!(!merge.contains("baseRef {"));
        // The merge query is the detail query with exactly one insertion.
        assert_eq!(merge.replacen(" mergeable mergeStateStatus", "", 1), detail);
    }

    #[test]
    fn the_mergeability_query_has_its_own_operation_and_asks_for_mergeable_and_the_base_tip() {
        let q = mergeability_query(&one());
        assert!(q.starts_with("query AuthoredPrMergeability {\n"));
        assert!(q.contains(" mergeable mergeStateStatus baseRef { target { oid } }"));
        assert_eq!(
            q.replacen("AuthoredPrMergeability", "AuthoredPrDetail", 1)
                .replacen(
                    " mergeable mergeStateStatus baseRef { target { oid } }",
                    "",
                    1
                ),
            detail_query(&one())
        );
        for word in ["body", "bodyText", "bodyHTML", "output", "summary", "text"] {
            assert!(
                !q.split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|w| w == word),
                "the query names {word}"
            );
        }
    }

    #[test]
    fn the_ready_queries_keep_their_operations_and_ask_for_what_readiness_reads() {
        let detail = ready_detail_query(&one());
        let mergeability = ready_mergeability_query(&one());
        assert!(detail.starts_with("query AuthoredPrDetail {\n"));
        assert!(mergeability.starts_with("query AuthoredPrMergeability {\n"));
        for q in [&detail, &mergeability] {
            for field in [
                "mergeable",
                "mergeStateStatus",
                "target { oid }",
                "refUpdateRule { requiredStatusCheckContexts }",
                "branchProtectionRule {",
                "requiresStatusChecks",
                "requiresApprovingReviews",
                "reviewDecision",
                "requiresConversationResolution",
                "requiresCommitSignatures",
                "requiresDeployments",
                "lockBranch",
                "restrictsPushes",
                "... on PullRequestParameters { requiredReviewThreadResolution }",
                "rules(first: 50) { totalCount",
                "... on RequiredStatusChecksParameters { requiredStatusChecks { context } }",
            ] {
                assert!(q.contains(field), "the query does not ask for {field}");
            }
            for word in ["body", "bodyText", "bodyHTML", "output", "summary", "text"] {
                assert!(
                    !q.split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|w| w == word),
                    "the query names {word}"
                );
            }
        }
    }
}

#[cfg(test)]
mod pr_state_query_tests {
    use super::*;

    #[test]
    fn the_pr_state_query_has_its_own_operation_and_never_names_the_body() {
        let targets: Vec<Target> = (1..=25)
            .map(|n| Target {
                repo: "o/r".to_owned(),
                number: n,
            })
            .collect();
        let q = pr_state_query(&targets);
        assert!(q.starts_with("query LambertPrState {\n"));
        assert_eq!(q.matches("repository(owner").count(), MAX_ALIASES);
        for word in [
            "body", "bodyText", "bodyHTML", "comments", "reviews", "commits",
        ] {
            assert!(
                !q.split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|w| w == word),
                "the query names {word}"
            );
        }
    }
}

#[cfg(test)]
mod search_path_tests {
    use super::*;

    #[test]
    fn nothing_excluded_is_the_original_query_byte_for_byte() {
        assert_eq!(search_path(&ExcludedOrgs::default()), SEARCH_PATH);
    }

    #[test]
    fn each_excluded_org_is_a_negative_qualifier_inside_q() {
        let p = search_path(&ExcludedOrgs::new(["Carefeed", "other-org"]));
        assert_eq!(
            p,
            "/search/issues?q=is:pr+is:open+author:@me+archived:false+-org:carefeed+-org:other-org&sort=updated&order=desc&per_page=100"
        );
    }
}

#[cfg(test)]
mod tests {
    //! How GitHub's GraphQL errors on an enqueue come to a `MergeError`. The
    //! fixtures are GitHub's own error JSON.

    use super::*;
    use serde_json::json;

    const HEAD_WORDING: &str = "Head branch was modified. Review the latest changes and try again.";

    fn classify(errors: serde_json::Value) -> MergeError {
        classify_enqueue_errors(errors.as_array().expect("an array of errors"))
    }

    #[test]
    fn a_moved_head_is_head_moved_by_wording_under_an_unprocessable_type() {
        assert_eq!(
            classify(json!([{"type": "UNPROCESSABLE", "message": HEAD_WORDING}])),
            MergeError::HeadMoved
        );
    }

    #[test]
    fn a_moved_head_is_head_moved_by_its_structured_code_whatever_the_message() {
        for e in [
            json!({"extensions": {"code": "STALE_HEAD"}, "message": "Something unrelated"}),
            json!({"extensions": {"code": "stale_head"}}),
            json!({"type": "STALE_HEAD", "message": "Something unrelated"}),
            json!({"type": "UNPROCESSABLE", "extensions": {"code": "STALE_HEAD"}, "message": "x"}),
        ] {
            assert_eq!(classify(json!([e.clone()])), MergeError::HeadMoved, "{e}");
        }
    }

    #[test]
    fn a_moved_head_is_head_moved_by_wording_alone() {
        for m in [
            HEAD_WORDING,
            "Expected head oid does not match the pull request head",
            "the head commit has changed",
        ] {
            assert_eq!(
                classify(json!([{"message": m}])),
                MergeError::HeadMoved,
                "{m}"
            );
        }
    }

    #[test]
    fn any_other_refusal_is_unmergeable_and_none_of_its_words_matter() {
        for e in [
            json!({"type": "UNPROCESSABLE", "message": "Pull request is not mergeable"}),
            json!({"message": "Required status checks have not passed"}),
            json!({"extensions": {"code": "SOMETHING_NEW"}, "message": "nope"}),
            // A "head" mentioned with no word of change in it is not a moved head.
            json!({"type": "UNPROCESSABLE", "message": "The head repository is archived"}),
        ] {
            assert_eq!(classify(json!([e.clone()])), MergeError::Unmergeable, "{e}");
        }
    }

    #[test]
    fn empty_and_odd_shapes_are_unmergeable_never_a_panic() {
        for errors in [
            json!([]),
            json!([{}]),
            json!([null]),
            json!(["a string"]),
            json!([{"type": 7, "message": ["not", "text"]}]),
            json!([{"extensions": "not an object", "message": null}]),
            json!([{"extensions": {"code": 5}}]),
        ] {
            assert_eq!(
                classify(errors.clone()),
                MergeError::Unmergeable,
                "{errors}"
            );
        }
    }

    #[test]
    fn rate_limit_permission_and_missing_node_are_named_by_type_or_by_extensions_code() {
        let cases = [
            (
                "RATE_LIMITED",
                MergeError::RateLimited(LimitWait::secondary()),
            ),
            ("FORBIDDEN", MergeError::Forbidden),
            ("INSUFFICIENT_SCOPES", MergeError::Forbidden),
            ("NOT_FOUND", MergeError::NotFound),
        ];
        for (name, want) in cases {
            for e in [
                json!({"type": name, "message": "x"}),
                json!({"extensions": {"code": name}, "message": "x"}),
                json!({"extensions": {"code": name.to_ascii_lowercase()}}),
            ] {
                assert_eq!(classify(json!([e.clone()])), want, "{e}");
            }
        }
    }

    #[test]
    fn a_rate_limit_outranks_a_moved_head_when_both_are_reported() {
        assert_eq!(
            classify(json!([
                {"type": "UNPROCESSABLE", "message": HEAD_WORDING},
                {"type": "RATE_LIMITED", "message": "slow down"}
            ])),
            MergeError::RateLimited(LimitWait::secondary())
        );
    }

    #[test]
    fn the_base_branch_is_sent_as_a_variable_and_never_spliced_into_the_query_text() {
        let wanted = vec![
            (
                3,
                "o".to_owned(),
                "r".to_owned(),
                "merge/a\"} evil".to_owned(),
            ),
            (5, "o".to_owned(), "r".to_owned(), "main2".to_owned()),
        ];
        let (query, vars) = base_queue_query(&wanted);
        assert!(
            !query.contains("evil") && !query.contains("main2"),
            "{query}"
        );
        assert_eq!(vars["b0"], "merge/a\"} evil");
        assert_eq!(vars["b1"], "main2");
        assert_eq!(vars.as_object().map(|m| m.len()), Some(2));
    }
}
