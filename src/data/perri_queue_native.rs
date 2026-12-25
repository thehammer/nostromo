//! Perri PR queue native data source — uses GitHub API directly.
//!
//! Implements the same three-bucket logic as `~/.claude/lib/perri/render-queue.sh`:
//!
//!   1. **`requested`**    — `review-requested:@me org:Carefeed`
//!   2. **`needs_review`** — `review:required org:Carefeed` (deduplicated against bucket 1)
//!   3. **`changes_req`**  — `reviewed-by:@me org:Carefeed`, filtered to CHANGES_REQUESTED
//!      reviews where the PR was updated >30 s after our review
//!      (i.e. the author has responded)
//!
//! plus the **rule path**, which can add a PR to `needs_review` (or
//! `dependabot` for a bot author) that `review:required` dropped — see below.
//!
//! PRs are excluded if:
//!   - They are drafts
//!   - The author is the authenticated user
//!   - Any GitHub Actions check suite on the HEAD commit has `conclusion = "failure"`
//!     (rule-path PRs go through this drop too)
//!
//! Bot-authored PRs are not excluded: they are routed to the `dependabot`
//! bucket (see [`is_bot`]).
//!
//! The search queries use ETags so a 304 Not Modified response reuses the
//! in-memory cache without re-processing.
//!
//! # The rule path
//!
//! `review:required` drops a PR once the plain approval count is met, and a bot
//! approval meets it — while the repo ruleset's *required reviewers* entry (a
//! member of one team must approve) is still unmet and the PR stays blocked.
//! A fourth search, `review:approved`, lists the candidates; for each one the
//! rule path reads the repo's branch rules and the team's membership and
//! queues the PR when a team rule is unmet and the operator could meet it. It
//! only ever **adds**. Rules and membership are cached (1 h / 24 h, ETag), the
//! per-PR verdict is cached against `updated_at` and the versions of the rules
//! and membership entries it came from, and
//! every read is capped per poll and per hour. When rules or membership are
//! unreadable the fallback is today's behaviour plus "a `Bot` approval does
//! not count". Everything lives in [`perri_review_rules`]; the closed
//! health fact is `PrQueueSnapshot::review_rules`. The approved search is
//! non-fatal: if it fails the other buckets publish as usual.
//!
//! [`perri_review_rules`]: crate::data::perri_review_rules
//!
//! # Shape of a fetch
//!
//! Everything the queue remembers between cycles lives in [`QueueCaches`].
//! A fetch runs the three searches, records what they returned in the
//! **candidate ledger** ([`Candidate`]) — including PRs it will go on to drop —
//! resolves CI and review state for the candidates that warrant a read, and
//! then renders the ledger into the snapshot via [`render_items`]/[`classify`].
//!
//! The ledger records dropped candidates on purpose: a PR hidden by the
//! CI-failure filter or by approval suppression is still a PR the queue knows
//! about, and re-rendering it later must not require re-running a search.
//!
//! Which candidates get a GitHub read is behaviour, not an optimisation
//! detail: drafts, self-authored PRs, and bucket-3 candidates that fail the
//! review-state or new-activity gate cost **zero** requests, and the queue's
//! tests measure that.
//!
//! # Wake sources, and the two update paths
//!
//! [`wait_for_wake`] waits on the poll interval, the dirty-file sentinel, the
//! MCP direct-push channel, the approvals-file watcher, and the typed
//! github-relay channel, and returns a [`Wake`] saying which of two things to
//! do:
//!
//! * [`Wake::Full`] — the fetch described above. Produced by the interval, the
//!   dirty file, the MCP push, the approvals file, and a relay *(re)connect*
//!   (the relay buffers nothing for an absent subscriber, so a reconnect is a
//!   reconciliation and there is no event describing it). A reconnect's own
//!   events are carried in `Wake::Full`'s `deferred` field: the reconciling
//!   fetch runs first, then `deferred` is applied as the very next wake — a
//!   reconnect reconciles first, then applies the batch.
//! * [`Wake::Targeted`] — a batch of relay events, each applied to a single PR
//!   by [`perri_queue_targeted`], with **zero** search requests. No relay
//!   *event* produces a full refresh; an event that can't be settled from
//!   scoped reads changes nothing and is left to the next poll.
//!
//! The poll is therefore not a legacy path but the floor under the targeted
//! one. It is the correctness backstop — relay delivery is at-most-once with no
//! backfill, and real queue changes (suppression expiry, draft toggles, team
//! review requests, branch-protection changes) arrive with no event at all —
//! *and* the audit vantage point: after each poll, every PR a targeted update
//! touched since the last one is diffed against the fresh verdict and any
//! disagreement is logged at `warn` (see `audit_divergence`).
//!
//! `perri_targeted_relay = false` in the config turns the targeted path off
//! entirely, restoring the pre-engine behaviour.
//!
//! [`perri_queue_targeted`]: crate::data::perri_queue_targeted

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::Utc;
use reqwest::header::{HeaderMap, ACCEPT, AUTHORIZATION, IF_NONE_MATCH};
use serde::Deserialize;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

use crate::{
    config::Config,
    data::{
        dirty_file,
        github_client::GithubClient,
        perri_activity::{fetch_activity, ActivityFacts, MyLastVerdict},
        perri_curation::{
            audit::{AuditCause, AuditEntry, AuditEvent},
            dependabot,
            handle::{
                decide, Applied, Command, HandleReceiver, ManualStates, QueueOp, QueueOpError,
                RowView,
            },
            import,
            revision::RevisionTracker,
            rules::{
                bump_verdict, curate, fold_manual, judge_manual, Bump, CandidateFacts,
                ManualVerdict, ResurfaceFacts,
            },
            store::HiddenEntry,
            Curated, ImportNotice, ManualState, MirrorState, MyVerdict, QueueCounts, QueueCuration,
            QueueGroup, QueueReason, Resurface, SetBy, StoreMode,
        },
        perri_pr_native::prefetch_into_cache,
        perri_queue::{
            AbsentReason, CiState, HiddenFacts, PrQueueItem, PrQueueSnapshot, UnlistedPr,
        },
        perri_queue_targeted::{
            apply_relay_event, diff_snapshots, probe_and_upsert, qualifies, remove_candidate,
            ProbeResult, TargetedState,
        },
        perri_review_rules::{
            current_get, evaluate, failure_for_status, fallback_verdict, CachedVerdict,
            MembersLookup, ReadFailure, ReviewFact, ReviewRulesCache, RulesLookup, Source,
            SourceStamp,
        },
        perri_suppress::{unix_now_secs, SuppressStore},
        relay_client::{QueueSignal, RelayEvent},
        ticket_keys::{scan_body, BodyKey, TicketScope},
        tickets::jira::JiraProvider,
        tickets::jira_projects,
        work::credentials::JiraSite,
    },
};

// ── Test-injectable API base URL ─────────────────────────────────────────────
//
// The thread-local is always compiled so that integration tests (which link
// against the library as a separate crate) can set it.  In normal operation it
// is never set, so `api_base()` returns the real GitHub URL.

thread_local! {
    /// Override the GitHub API base URL for tests.  Leave `None` in production.
    pub static API_BASE_OVERRIDE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn api_base() -> String {
    API_BASE_OVERRIDE.with(|o| {
        o.borrow()
            .clone()
            .unwrap_or_else(|| "https://api.github.com".to_owned())
    })
}

/// The queue's actionable row for `repo#number` (`snap.items`: Needs you and
/// ready to approve), or `None` when the PR is hidden (deferred, ignored,
/// held, waiting) or not in the queue. Perri's decisions read the published
/// snapshot through this; nothing is copied.
pub fn find_actionable(snap: &PrQueueSnapshot, repo: &str, number: u64) -> Option<PrQueueItem> {
    snap.items
        .iter()
        .find(|i| i.number == number && i.repo.eq_ignore_ascii_case(repo))
        .cloned()
}

// ── GitHub API response shapes ────────────────────────────────────────────────

#[derive(Deserialize)]
struct SearchResponse {
    items: Vec<SearchIssueItem>,
    /// Matches GitHub found in all, not just on this page.
    total_count: Option<u64>,
}

/// A non-2xx search answer, kept typed so the rule path can name why the
/// approved search failed without parsing text.
#[derive(Debug)]
struct SearchHttpStatus {
    status: reqwest::StatusCode,
    body: String,
}

impl std::fmt::Display for SearchHttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "github search -> {}: {}", self.status, self.body)
    }
}

impl std::error::Error for SearchHttpStatus {}

#[derive(Deserialize, Clone)]
pub struct SearchIssueItem {
    number: u64,
    title: String,
    html_url: String,
    repository_url: String,
    user: Option<GhUser>,
    draft: Option<bool>,
    updated_at: Option<String>,
    /// The keys scanned out of the PR body while it was parsed. The body itself is
    /// dropped there: this item is cached across polls and must not keep it.
    #[serde(default, rename = "body", deserialize_with = "scan_body_field")]
    body_keys: Vec<BodyKey>,
}

fn scan_body_field<'de, D>(d: D) -> Result<Vec<BodyKey>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let body: Option<String> = Deserialize::deserialize(d)?;
    Ok(body.as_deref().map(scan_body).unwrap_or_default())
}

#[derive(Deserialize, Clone)]
pub struct GhUser {
    login: String,
}

#[derive(Deserialize)]
struct AuthenticatedUser {
    login: String,
}

#[derive(Deserialize)]
struct ReviewItem {
    state: String,
    submitted_at: Option<String>,
    /// The commit the review was given on (for `dismiss_stale_reviews_on_push`).
    #[serde(default)]
    commit_id: Option<String>,
    user: Option<ReviewUser>,
}

#[derive(Deserialize)]
struct ReviewUser {
    login: String,
    /// GitHub account type: `User`, `Bot`, ...
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

// ── Check-runs API response shapes ───────────────────────────────────────────

#[derive(Deserialize)]
struct CheckRunsResponse {
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct CheckRun {
    status: Option<String>,
    conclusion: Option<String>,
    app: Option<CheckRunApp>,
}

#[derive(Deserialize)]
struct CheckRunApp {
    slug: Option<String>,
}

/// `GET /commits/{sha}/status` — the *legacy commit status* API. External CI
/// that predates check runs (RWX, many Jenkins/Buildkite setups) reports here,
/// and a check-runs query never sees it.
#[derive(Deserialize)]
struct CommitStatusResponse {
    #[serde(default)]
    statuses: Vec<CommitStatusEntry>,
}

#[derive(Deserialize)]
struct CommitStatusEntry {
    state: Option<String>,
}

/// Map a legacy commit-status `state` onto the check-run rollup. `failure` and
/// `error` are both failed CI; `pending` is in flight; `success` is green.
fn ci_state_from_commit_status(state: Option<&str>) -> CiState {
    match state {
        Some("failure" | "error") => CiState::Failure,
        Some("pending") => CiState::Pending,
        Some("success") => CiState::Success,
        _ => CiState::Unknown,
    }
}

/// Per-context legacy commit statuses in `body` as CI states.
/// An unparseable body yields none (no verdict), never a failure.
fn commit_status_states(body: &str) -> Vec<CiState> {
    serde_json::from_str::<CommitStatusResponse>(body)
        .map(|r| {
            r.statuses
                .iter()
                .map(|e| ci_state_from_commit_status(e.state.as_deref()))
                .collect()
        })
        .unwrap_or_default()
}

// ── Legacy check-suites shapes (kept for fetch_check_suites_failure) ─────────

#[derive(Deserialize)]
struct CheckSuitesResponse {
    check_suites: Vec<CheckSuite>,
}

#[derive(Deserialize)]
struct CheckSuite {
    app: Option<AppInfo>,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct AppInfo {
    name: String,
}

#[derive(Deserialize)]
struct PrDetail {
    head: PrHead,
    /// `"open"`, `"closed"`, or `"merged"`.  `None` when the field is absent
    /// (older daemon-test mocks that predate this field).
    state: Option<String>,
    /// ISO-8601 timestamp set when the PR was merged; `None` for open PRs.
    merged_at: Option<String>,
}

#[derive(Deserialize)]
struct PrHead {
    sha: String,
}

/// Result of fetching a PR's HEAD SHA from the GitHub API.
enum GetPrHeadResult {
    /// PR is open; the `String` is the HEAD commit SHA.
    Open(String),
    /// PR is closed or merged — drop it from the queue regardless of search results.
    Terminal,
}

// ── Queue caches ──────────────────────────────────────────────────────────────

/// Every piece of mutable state the queue carries across fetch cycles, in one
/// place.
///
/// These were eight separate locals in `run()` threaded individually into
/// `fetch()`.  Bundling them means a caller that wants to update the queue
/// reads and writes *the same* state `fetch()` does — a property of the type
/// rather than a promise in a comment.
///
/// The four `Arc<Mutex<…>>` members are shared with the concurrent per-PR
/// futures inside `fetch()`'s `join_all`, which is why they are not plain
/// maps.  The rest are only touched from the single fetch driver.
///
/// Note: the authenticated user login (`me`) is deliberately *not* here — it is
/// a one-shot identity lookup, not a cache the queue mutates per cycle.
#[derive(Default)]
pub struct QueueCaches {
    /// ETag cache per search query string.
    pub etags: HashMap<String, String>,
    /// Item cache per search query (for 304 reuse).
    pub item_cache: HashMap<String, Vec<SearchIssueItem>>,
    /// `updated_at` seen on last fetch per (repo, number) — used to skip review
    /// re-fetches.
    pub last_seen_updated: HashMap<(String, u64), String>,
    /// Cached last review state per (repo, number).
    pub review_state_cache: HashMap<(String, u64), (String, Option<String>)>,
    /// Last-known HEAD SHA per (repo, number).  Persists across loop iterations
    /// so successive cycles skip the check-runs call when HEAD hasn't moved.
    pub head_sha_cache: Arc<Mutex<HashMap<(String, u64), String>>>,
    /// Maps HEAD SHA → (display CiState, Actions-failure filter bool).
    pub ci_state_cache: Arc<Mutex<HashMap<String, (CiState, bool)>>>,
    /// ETag cache for per-endpoint conditional GETs (get_pr_head_sha,
    /// fetch_check_runs_state, get_our_last_review).  Keyed by full URL so a
    /// single map covers all three endpoints without collisions.
    pub endpoint_etags: Arc<Mutex<HashMap<String, String>>>,
    /// Response-body cache paired with `endpoint_etags`, same keying.
    pub endpoint_body_cache: Arc<Mutex<HashMap<String, String>>>,
    /// The candidate ledger — every PR the last fetch's searches returned,
    /// *including* ones the CI filter or approval suppression hide.  New state:
    /// it replaces nothing that existed before.
    pub candidates: HashMap<(String, u64), Candidate>,
    /// Monotonic insertion counter feeding `Candidate::seq`.
    pub next_seq: u64,
    /// PRs the last fetch carried over because the search index hadn't caught
    /// up with a targeted probe yet.  The divergence audit exempts them: their
    /// difference from the poll's raw verdict is explained, not drift.
    pub last_grace_retained: HashSet<(String, u64)>,
    /// The Jira site and project list ticket detection runs against. The
    /// default has no site, so no PR carries tickets.
    pub ticket_scope: TicketScope,
    /// The rule path's caches, budget and health (see [`perri_review_rules`]).
    ///
    /// [`perri_review_rules`]: crate::data::perri_review_rules
    pub review_rules: ReviewRulesCache,
    /// The rule path's per-PR verdicts, valid while `updated_at` and the source
    /// versions are unchanged. Pruned to the PRs the latest approved search
    /// returned.
    pub rule_verdicts: HashMap<(String, u64), CachedVerdict>,
    /// The curated queue's revision; persisted when built with a state root.
    pub revision: RevisionTracker,
    /// Polls that have run an activity pass: the back-off's clock.  A counter
    /// rather than the wall clock, so tests drive it.
    pub activity_polls: u64,
    /// Candidates whose activity read keeps failing, and when to try again.
    pub activity_backoff: HashMap<(String, u64), ReadBackoff>,
    /// The target version a dependabot PR had when it was first placed in
    /// `held`; a later, different one shows as `new_target_version`.  Kept
    /// while the dependabot rule still holds the PR (see
    /// `record_hold_targets`); dropped when the bump turns ready, the PR
    /// closes or leaves the ledger.  Memory only: a retarget while the daemon
    /// is down is not noticed.
    pub hold_targets: HashMap<(String, u64), String>,
    /// The manual states (defer, ignore, hold, shown by hand), their audit
    /// log and the clock they run on.
    pub manual: ManualStates,
}

/// A PR whose activity read failed: skipped until the poll counter reaches
/// `retry_at`, or until its `updated_at` moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadBackoff {
    pub updated_at: String,
    pub failures: u32,
    pub retry_at: u64,
}

/// A PR whose read failed is skipped for 1, 2, 4, … polls, at most this many.
pub const MAX_READ_BACKOFF_POLLS: u64 = 8;

/// How long a targeted probe's verdict outlives a search that doesn't confirm
/// it: two poll cycles.  Long enough for GitHub's index to catch up, short
/// enough that a wrong probe cannot linger.
const SEARCH_LAG_GRACE_SECS: u64 = 120;

/// At most this many grace re-probes per poll, so a pathological ledger can't
/// turn one poll into a probe storm.  Oldest probe first.
const SEARCH_LAG_GRACE_MAX: usize = 5;

/// Which ledger entries a fresh set of search results failed to confirm, but
/// which a targeted probe vouched for recently enough to deserve a re-probe.
fn collect_search_lag_candidates(
    candidates: &HashMap<(String, u64), Candidate>,
    requested: &[SearchIssueItem],
    needs: &[SearchIssueItem],
    reviewed: &[SearchIssueItem],
    approved: &[SearchIssueItem],
    now_secs: u64,
) -> Vec<(String, u64, u64)> {
    let returned: HashSet<(String, u64)> = requested
        .iter()
        .chain(needs)
        .chain(reviewed)
        .chain(approved)
        .map(|i| (repo_from_url(&i.repository_url), i.number))
        .collect();

    // Sorted by `targeted_seen_at` ascending, so the cap below drops the
    // *newest* — those have the most grace left to spend on a later poll.
    let mut fresh: Vec<(u64, (String, u64))> = candidates
        .iter()
        .filter(|(key, _)| !returned.contains(*key))
        .filter_map(|(key, c)| {
            let seen_at = c.targeted_seen_at?;
            (now_secs.saturating_sub(seen_at) <= SEARCH_LAG_GRACE_SECS)
                .then(|| (seen_at, key.clone()))
        })
        .collect();

    fresh.sort();
    if fresh.len() > SEARCH_LAG_GRACE_MAX {
        debug!(
            dropped = fresh.len() - SEARCH_LAG_GRACE_MAX,
            "perri queue: search-lag grace cap reached — some recently-probed candidates dropped"
        );
        fresh.truncate(SEARCH_LAG_GRACE_MAX);
    }
    fresh
        .into_iter()
        .map(|(seen_at, (repo, number))| (repo, number, seen_at))
        .collect()
}

/// One PR the queue knows about, and everything needed to decide whether it
/// belongs in the snapshot — without re-running a search.
///
/// A candidate is recorded whether or not it ships: drafts, self-authored PRs,
/// CI-failed PRs and suppressed PRs all get entries.  [`classify`] is what
/// turns an entry into a [`PrQueueItem`] or into nothing.
pub struct Candidate {
    pub repo: String,
    pub number: u64,
    /// Insertion order, which is snapshot order.
    pub seq: u64,
    pub title: String,
    pub url: String,
    /// REST-shaped login; empty string when the search item had no user.
    pub author: String,
    pub is_bot: bool,
    pub draft: bool,
    pub updated_at: Option<String>,
    /// Empty until a CI read resolves it.
    pub head_sha: String,
    pub ci_state: CiState,
    /// The PR turned out to be closed or merged: the one thing that still drops
    /// a row.  Failing checks no longer do; they place the row in
    /// `ci_not_ready` (see [`curate`]).
    pub closed_or_merged: bool,
    /// Seen in `review-requested:@me` (bucket 1).
    pub in_requested: bool,
    /// Seen in `review:required` (bucket 2).
    pub in_needs_review: bool,
    /// Seen in `reviewed-by:@me`: GitHub says the operator reviewed it, even
    /// when no read has told us the verdict.
    pub in_reviewed_by: bool,
    /// Our most recent review on this PR, as `(state, submitted_at)`.
    pub my_review: Option<(String, Option<String>)>,
    /// Unix seconds of the last targeted probe that wrote this entry, or
    /// `None` if it was written only by a search hit.
    ///
    /// This is what drives the [`SEARCH_LAG_GRACE_SECS`] carry-over window in
    /// [`collect_search_lag_candidates`]: a candidate a targeted probe vouched
    /// for recently enough survives a poll whose search results don't (yet)
    /// confirm it. The non-obvious part is that [`apply_search_lag_grace`]
    /// preserves the *original* stamp across a re-probe rather than re-stamping
    /// it — re-stamping would re-arm the grace window on every poll and let a
    /// PR the search index never confirms be carried forever instead of for two
    /// cycles.
    pub targeted_seen_at: Option<u64>,
    /// Head branch name; empty until a `/pulls/{n}` read or a probe supplies it.
    pub head_ref: String,
    /// Lines added plus deleted, from the same `/pulls/{n}` read or probe.
    pub changed_lines: Option<u64>,
    /// Keys pre-scanned from the PR body. The body itself is never kept.
    pub body_keys: Vec<BodyKey>,
    /// A reviewer rule the operator can satisfy is unmet; set by the rule path,
    /// see `perri_review_rules`.
    pub rule_review: bool,
    /// What happened after our last review, when the activity read has run.
    /// `None` (read failed, over budget, not yet read) falls back to the
    /// coarse [`has_new_activity`] rule: unknown means shown.
    pub activity: Option<ActivityFacts>,
    /// The `updated_at` `activity` was read at; the cache key.  A new
    /// `updated_at` makes the facts stale.
    pub activity_updated_at: Option<String>,
    /// The target version recorded when the PR was first held (see
    /// [`QueueCaches::hold_targets`]); filled in at render time.
    pub held_target: Option<String>,
}

impl Candidate {
    /// Whether a commit by someone other than dependabot is on the branch, only
    /// while the fact is fresh (read at this `updated_at`) and describes the
    /// current head.  Anything else is `None`: unknown, which shows the row.
    pub fn foreign_commits(&self) -> Option<bool> {
        let facts = self.fresh_activity()?;
        let same_head = self.head_sha.is_empty() || facts.head_oid == self.head_sha;
        same_head.then_some(facts.foreign_commits).flatten()
    }

    /// The activity facts, only while they describe the PR's current state
    /// (read at the same `updated_at`).  Older facts may say "no" about a PR
    /// the author has since answered, so they are never trusted.
    pub fn fresh_activity(&self) -> Option<&ActivityFacts> {
        match (&self.activity_updated_at, &self.updated_at) {
            (Some(read_at), Some(now)) if read_at == now => self.activity.as_ref(),
            _ => None,
        }
    }

    /// Record a PR discovered by a search, if it isn't in the ledger already.
    ///
    /// First discovery wins for the descriptive fields *and* for `seq`, so a PR
    /// found by two searches keeps the position of the bucket that found it
    /// first — which is how bucket 1 takes priority over bucket 2.
    fn upsert<'a>(
        candidates: &'a mut HashMap<(String, u64), Candidate>,
        next_seq: &mut u64,
        repo: String,
        item: &SearchIssueItem,
    ) -> &'a mut Candidate {
        let key = (repo.clone(), item.number);
        candidates.entry(key).or_insert_with(|| {
            let author = item
                .user
                .as_ref()
                .map(|u| u.login.clone())
                .unwrap_or_default();
            let seq = *next_seq;
            *next_seq += 1;
            Candidate {
                repo,
                number: item.number,
                seq,
                title: item.title.clone(),
                url: item.html_url.clone(),
                is_bot: is_bot(&author),
                author,
                draft: item.draft.unwrap_or(false),
                updated_at: item.updated_at.clone(),
                head_sha: String::new(),
                ci_state: CiState::Unknown,
                closed_or_merged: false,
                in_requested: false,
                in_needs_review: false,
                in_reviewed_by: false,
                my_review: None,
                targeted_seen_at: None,
                head_ref: String::new(),
                changed_lines: None,
                body_keys: item.body_keys.clone(),
                rule_review: false,
                activity: None,
                activity_updated_at: None,
                held_target: None,
            }
        })
    }
}

/// The legacy `bucket` an older client reads, for a row the curated rules
/// placed.  Never `None`: curation decides presence, this only names the bucket.
fn legacy_bucket(c: &Candidate) -> &'static str {
    let asked_changes = c
        .my_review
        .as_ref()
        .is_some_and(|(state, _)| state == "CHANGES_REQUESTED");
    let responded = asked_changes
        && match c.fresh_activity() {
            Some(facts) => facts.author_responded,
            None => has_new_activity(
                c.my_review.as_ref().and_then(|(_, at)| at.as_deref()),
                c.updated_at.as_deref(),
            ),
        };
    if c.is_bot && (c.in_requested || c.in_needs_review || c.rule_review || responded) {
        "dependabot"
    } else if c.in_requested {
        "requested"
    } else if c.in_needs_review || c.rule_review {
        "needs_review"
    } else if responded {
        "changes_req"
    } else if c.is_bot {
        "dependabot"
    } else {
        "needs_review"
    }
}

/// The curated verdict for a ledger entry: its group, reason and whether
/// another reviewer weighed in, or `None` when the PR is absent from the
/// queue on its own merits (closed, draft, own, approved at this head).
///
/// This is everything [`classify`] decides *except* approval suppression, which
/// is time-dependent and therefore separable.  Both the full poll and the
/// targeted path go through here, so they cannot disagree.
pub fn curate_candidate(c: &Candidate, me: &str, my_teams: &[String]) -> Option<Curated> {
    let my_review = c
        .my_review
        .as_ref()
        .map(|(state, at)| (state.as_str(), at.as_deref()));
    // The coarse rule runs off the newest review's time: the facts' if there
    // are any (they know the newest), else the reviews API's.
    let reviewed_at = c
        .activity
        .as_ref()
        .and_then(|a| a.my_last_review.as_ref())
        .map(|r| r.submitted_at.as_str())
        .filter(|t| !t.is_empty())
        .or_else(|| c.my_review.as_ref().and_then(|(_, at)| at.as_deref()));
    let coarse_author_responded =
        reviewed_at.is_some_and(|at| has_new_activity(Some(at), c.updated_at.as_deref()));
    curate(
        &CandidateFacts {
            author: &c.author,
            title: &c.title,
            head_ref: &c.head_ref,
            head_sha: &c.head_sha,
            draft: c.draft,
            closed_or_merged: c.closed_or_merged,
            ci_state: c.ci_state,
            requested: c.in_requested,
            listed: c.in_needs_review || c.rule_review,
            reviewed_by_me: c.in_reviewed_by,
            my_review,
            activity: c.activity.as_ref(),
            coarse_author_responded,
            facts_stale: c.activity.is_some() && c.fresh_activity().is_none(),
            foreign_commits: c.foreign_commits(),
            held_target: c.held_target.as_deref(),
        },
        me,
        my_teams,
    )
}

/// Render one ledger entry into a queue item, or `None` if it doesn't belong in
/// the snapshot.
pub fn classify(
    c: &Candidate,
    me: &str,
    my_teams: &[String],
    suppress: &SuppressStore,
    now_secs: u64,
    scope: &TicketScope,
    manual: Option<(&HiddenEntry, ManualVerdict)>,
) -> Option<PrQueueItem> {
    // A manual state in doubt (see `judge_manual`) does not place the row; it
    // still rides along in `hidden`.
    let auto = curate_candidate(c, me, my_teams)?;
    let entry = manual.map(|(e, _)| e);
    let curated = match manual {
        Some((e, ManualVerdict::Applies)) => fold_manual(auto, Some(e)),
        _ => auto,
    };

    // The short-lived approval suppression (a bridge over search-index lag) is
    // checked after the curated rules.  An unresolved (empty) head_sha never
    // matches a recorded entry.
    if suppress.is_suppressed(&c.repo, c.number, &c.head_sha, now_secs) {
        return None;
    }

    let bucket = legacy_bucket(c);
    let asked_changes = c
        .my_review
        .as_ref()
        .is_some_and(|(state, _)| state == "CHANGES_REQUESTED");
    // Outside `changes_req` (and a bot PR we asked changes on) nothing
    // "responded": facts carried between polls can sit on a row that moved to
    // `requested`.
    let author_responded = (bucket == "changes_req" || (bucket == "dependabot" && asked_changes))
        && match c.fresh_activity() {
            Some(facts) => facts.author_responded,
            None => true,
        };
    let others_reviewed = c.fresh_activity().is_some_and(|f| f.others_reviewed);

    let (my_last_verdict, my_last_reviewed_head) = match &c.activity {
        Some(f) => (
            Some(wire_verdict(f.my_last_verdict)),
            Some(f.my_last_reviewed_head.clone()).filter(|h| !h.is_empty()),
        ),
        None => (
            c.my_review.as_ref().map(|(state, _)| {
                wire_verdict(match state.as_str() {
                    "APPROVED" => MyLastVerdict::Approved,
                    "CHANGES_REQUESTED" => MyLastVerdict::ChangesRequested,
                    "COMMENTED" => MyLastVerdict::Commented,
                    _ => MyLastVerdict::None,
                })
            }),
            None,
        ),
    };

    let dependabot = dependabot::is_dependabot(&c.author).then(|| {
        let mut d = dependabot::facts(&c.title, &c.head_ref, c.foreign_commits());
        d.batch_ready = curated.group == QueueGroup::BumpsReady;
        d
    });

    Some(PrQueueItem {
        repo: c.repo.clone(),
        number: c.number,
        title: c.title.clone(),
        author: c.author.clone(),
        bucket: bucket.to_owned(),
        new_activity: author_responded,
        author_responded,
        others_reviewed,
        url: c.url.clone(),
        ci_state: c.ci_state,
        head_sha: c.head_sha.clone(),
        is_bot: c.is_bot,
        tickets: scope.resolve(&c.title, &c.head_ref, &c.body_keys),
        changed_lines: c.changed_lines,
        group: Some(curated.group),
        reason: Some(curated.reason),
        also_reviewed: Some(curated.also_reviewed),
        my_last_verdict,
        my_last_reviewed_head,
        dependabot,
        hidden: hidden_facts(&curated, entry),
    })
}

/// The row's `hidden`: the manual state when there is one, else the
/// dependabot rule's hold.  `None` for any other row.
fn hidden_facts(curated: &Curated, entry: Option<&HiddenEntry>) -> Option<HiddenFacts> {
    if let Some(e) = entry.filter(|e| e.state != ManualState::Unknown) {
        return Some(HiddenFacts {
            state: e.state,
            reason: e.reason.clone(),
            deferred_to: e.deferred_to.clone(),
            set_by: e.set_by.clone(),
            set_at: Some(e.set_at),
            until: e.until,
            resurface_on: crate::data::perri_curation::audit::resurface_on(e),
        });
    }
    let by_rule = curated.group == QueueGroup::Held
        && matches!(
            curated.reason,
            QueueReason::HeldRuleMajor
                | QueueReason::HeldRuleActions
                | QueueReason::HeldRuleOurCommits
                | QueueReason::HeldRuleUnknownUpdate
                | QueueReason::NewTargetVersion
        );
    by_rule.then(|| HiddenFacts {
        state: ManualState::Held,
        set_by: SetBy::rule(),
        resurface_on: vec![Resurface::TargetVersion],
        ..Default::default()
    })
}

fn wire_verdict(v: MyLastVerdict) -> MyVerdict {
    match v {
        MyLastVerdict::Approved => MyVerdict::Approved,
        MyLastVerdict::ChangesRequested => MyVerdict::ChangesRequested,
        MyLastVerdict::Commented => MyVerdict::Commented,
        MyLastVerdict::Dismissed | MyLastVerdict::None => MyVerdict::None,
    }
}

/// What one bucket-3 probe learned about a PR, folded back into the ledger
/// after the concurrent probes join.
#[derive(Default)]
struct B3Outcome {
    key: (String, u64),
    /// Our last review on the PR, when the probe resolved one (from the cache
    /// or from the API).
    my_review: Option<(String, Option<String>)>,
    /// `(ci_state, closed_or_merged, head_sha)`; present only when the probe
    /// got far enough to read CI.
    ci: Option<(CiState, bool, String)>,
    /// A review-state cache entry to write back, when the API was called.
    new_cache_entry: Option<(String, Option<String>)>,
}

/// Activity reads one poll may spend, oldest-changed first; the rest keep
/// their previous facts.
pub const MAX_ACTIVITY_READS_PER_POLL: usize = 40;

/// The curated queue as one render produced it.
#[derive(Debug, Default)]
pub struct Rendered {
    /// `needs_you` then `bumps_ready`, each in ledger order.
    pub visible: Vec<PrQueueItem>,
    /// `awaiting_author`, `approved_replies`, `held`, `ci_not_ready` (and, from the manual states,
    /// `deferred` and `ignored`), in that order.
    pub hidden: Vec<PrQueueItem>,
    pub curation: QueueCuration,
    /// Ledger PRs in no group (see [`PrQueueSnapshot::unlisted`]).
    pub unlisted: Vec<UnlistedPr>,
}

/// The ledger PRs that `visible` and `hidden` do not carry, with why.
fn unlisted_prs(
    candidates: &HashMap<(String, u64), Candidate>,
    listed: &[&PrQueueItem],
    store: &SuppressStore,
    now_secs: u64,
) -> Vec<UnlistedPr> {
    let mut out: Vec<(u64, UnlistedPr)> = candidates
        .values()
        .filter(|c| {
            !listed
                .iter()
                .any(|i| i.number == c.number && i.repo.eq_ignore_ascii_case(&c.repo))
        })
        .map(|c| {
            let approved_at = |a: &crate::data::perri_activity::ActivityFacts| {
                a.my_last_verdict == MyLastVerdict::Approved
                    && !c.head_sha.is_empty()
                    && a.my_last_reviewed_head == c.head_sha
            };
            let approved_at_head = !c.closed_or_merged
                && !c.draft
                && (c.activity.as_ref().is_some_and(approved_at)
                    || store.is_suppressed(&c.repo, c.number, &c.head_sha, now_secs));
            let last = c.activity.as_ref().map(|f| {
                (
                    wire_verdict(f.my_last_verdict),
                    Some(f.my_last_reviewed_head.clone()).filter(|h| !h.is_empty()),
                )
            });
            (
                c.seq,
                UnlistedPr {
                    repo: c.repo.clone(),
                    number: c.number,
                    absent: if approved_at_head {
                        AbsentReason::ApprovedAtHead
                    } else {
                        AbsentReason::NotListed
                    },
                    my_last_verdict: last
                        .as_ref()
                        .map(|(v, _)| *v)
                        .or(approved_at_head.then_some(MyVerdict::Approved)),
                    my_last_reviewed_head: last.and_then(|(_, h)| h),
                },
            )
        })
        .collect();
    out.sort_by_key(|(seq, _)| *seq);
    out.into_iter().map(|(_, u)| u).collect()
}

/// Render the ledger with the live suppression store: prune expired entries
/// (persisting if anything went), then render.
///
/// Both publish paths go through this so a targeted publish can never resurrect
/// a suppression the full fetch would have pruned, or hide a PR the full fetch
/// would have shown.  One lock acquisition covers the prune and the render.
pub fn render_with_suppression(
    caches: &mut QueueCaches,
    me: &str,
    suppress: &Arc<Mutex<SuppressStore>>,
) -> Rendered {
    let now = unix_now_secs();
    let teams = caches.review_rules.my_team_ids(me);
    accept_reviewed_targets(caches);
    for (key, c) in caches.candidates.iter_mut() {
        c.held_target = caches.hold_targets.get(key).cloned();
    }
    reconcile_manual(caches, me, &teams);
    let mut store = suppress.lock().unwrap();
    if store.prune(now) {
        store.save();
    }
    let suppressed = caches
        .candidates
        .values()
        .filter(|c| {
            curate_candidate(c, me, &teams).is_some()
                && store.is_suppressed(&c.repo, c.number, &c.head_sha, now)
        })
        .count();
    if suppressed > 0 {
        debug!("perri suppress: hid {suppressed} just-approved PR(s) from snapshot");
    }
    let (visible, hidden, counts) = render_items(
        &caches.candidates,
        me,
        &teams,
        &store,
        now,
        &caches.ticket_scope,
        &caches.manual,
    );
    record_hold_targets(caches, me, &teams);
    let unlisted = unlisted_prs(
        &caches.candidates,
        &visible.iter().chain(&hidden).collect::<Vec<_>>(),
        &store,
        now,
    );
    // A replica with no set from the primary applies none: say so.
    let mirror =
        if caches.manual.mode == StoreMode::Replica && !caches.manual.store.mirror_received() {
            MirrorState::Stale
        } else {
            MirrorState::Live
        };
    let revision = caches.revision.observe(
        visible.iter().chain(&hidden),
        &counts,
        caches.manual.store.entries(),
        caches.manual.store.store_revision(),
        mirror,
    );
    Rendered {
        visible,
        hidden,
        curation: QueueCuration {
            revision,
            counts,
            import_notice: import_notice(&caches.manual),
            store: caches.manual.mode,
            mirror,
        },
        unlisted,
    }
}

/// "Imported n holds from Perri's notes", for a day after an import that
/// made any live.
fn import_notice(manual: &ManualStates) -> Option<ImportNotice> {
    let done = manual.store.import_done()?;
    let fresh = manual.clock.now() - done.at < chrono::Duration::hours(import::NOTICE_HOURS);
    (done.imported > 0 && fresh).then_some(ImportNotice {
        imported: done.imported,
        at: done.at,
    })
}

/// Apply the re-surface rules ([`judge_manual`]) to every manual state,
/// before a render, clearing and auditing what an event cleared.  A state in
/// doubt is kept (the render shows its row).  When the dependabot rule holds
/// the PR again after its hold lifted on a new version, that is audited too.
/// A draft keeps its state, and a PR the ledger does not hold is judged on the
/// clock alone (`until`, or a clock that ran ahead).  Closed and merged PRs are
/// retired by [`retire_closed_manual`].
fn reconcile_manual(caches: &mut QueueCaches, me: &str, teams: &[String]) {
    // Only the Mac that keeps the states clears them: a replica's set is the
    // primary's, judged afresh at each render and cleared when the primary
    // clears it.
    if caches.manual.mode != StoreMode::Home {
        return;
    }
    let now = caches.manual.clock.now();
    caches.manual.audit.prune_if_due(now);
    let candidates = &caches.candidates;
    caches
        .manual
        .probed_absent
        .retain(|key| !open_in_ledger(candidates, &key.0, key.1));

    let mut cleared: Vec<(String, u64, AuditEvent, AuditCause)> = Vec::new();
    let mut heads_now_known: Vec<(String, u64, String)> = Vec::new();
    for e in caches.manual.store.entries() {
        let c = find_candidate(&caches.candidates, &e.repo, e.number);
        if let Some(c) = c.filter(|c| {
            e.state == ManualState::ShownByHand
                && e.head_sha.is_empty()
                && !c.head_sha.is_empty()
                && !c.closed_or_merged
        }) {
            heads_now_known.push((e.repo.clone(), e.number, c.head_sha.clone()));
        }
        let verdict = match c {
            Some(c) if !c.draft && !c.closed_or_merged => judge_candidate(e, c, me, teams, now),
            // Not judged against the ledger: the clock alone applies.
            _ => judge_manual(
                e,
                &ResurfaceFacts {
                    now,
                    head_sha: &e.head_sha,
                    requests: &[],
                    mentions: &[],
                    requests_fresh: true,
                    listed_requested: false,
                    updated_at: None,
                    target_version: e.target_version.as_deref(),
                },
            ),
        };
        if let ManualVerdict::Cleared(event, cause) = verdict {
            cleared.push((e.repo.clone(), e.number, event, cause));
        }
    }
    // "Shown by hand" set while the head was unknown learns it now, silently:
    // only a head that differs from a known one clears it.
    for (repo, number, head) in heads_now_known {
        caches.manual.store.record_head(&repo, number, &head);
    }
    for (repo, number, event, cause) in cleared {
        let Some(gone) = caches.manual.clear(&repo, number, event, Some(cause)) else {
            continue;
        };
        debug!(event = ?event, cause = ?cause, state = gone.state.word(), "perri queue: manual state cleared");
        if cause != AuditCause::TargetVersion {
            continue;
        }
        // The hold lifted on a new version: the rule judges it again.
        let Some(c) = find_candidate(&caches.candidates, &repo, number) else {
            continue;
        };
        if let Some(k) = curate_candidate(c, me, teams).filter(|k| k.group == QueueGroup::Held) {
            let mut line = AuditEntry::bare(now, &repo, number, AuditEvent::Set);
            line.state = Some(ManualState::Held);
            line.reason_code = serde_json::to_value(k.reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned));
            line.set_by = Some(SetBy::rule());
            line.head_sha = Some(c.head_sha.clone()).filter(|h| !h.is_empty());
            line.resurface_on = vec![Resurface::TargetVersion];
            caches.manual.audit.append(&line);
        }
    }
}

/// Judge a manual state against what the ledger knows about its PR now.
fn judge_candidate(
    e: &HiddenEntry,
    c: &Candidate,
    me: &str,
    teams: &[String],
    now: chrono::DateTime<Utc>,
) -> ManualVerdict {
    let target = dependabot::is_dependabot(&c.author)
        .then(|| dependabot::target_version(&c.title, &c.head_ref))
        .flatten();
    let requests = requests_of_me(c, me, teams);
    let mentions = mentions_of_me(c);
    judge_manual(
        e,
        &ResurfaceFacts {
            now,
            head_sha: &c.head_sha,
            requests: &requests,
            mentions: &mentions,
            requests_fresh: c.fresh_activity().is_some(),
            listed_requested: c.in_requested,
            updated_at: c.updated_at.as_deref().and_then(parse_time),
            target_version: target.as_deref(),
        },
    )
}

/// When a review was requested of me, or of a team of mine, from the activity
/// read (fresh or not: a request that happened did happen).  A time that does
/// not parse is `None`: the state is then in doubt, never cleared nor ignored.
fn requests_of_me(c: &Candidate, me: &str, teams: &[String]) -> Vec<Option<chrono::DateTime<Utc>>> {
    let Some(facts) = c.activity.as_ref() else {
        return Vec::new();
    };
    facts
        .review_requests
        .iter()
        .filter(|(who, _)| match who.strip_prefix("team:") {
            Some(id) => teams.iter().any(|t| t.eq_ignore_ascii_case(id)),
            None => crate::data::perri_queue_targeted::logins_match(who, me),
        })
        .map(|(_, at)| parse_time(at))
        .collect()
}

/// An RFC 3339 time, or `None` when it does not parse.
fn parse_time(at: &str) -> Option<chrono::DateTime<Utc>> {
    chrono::DateTime::parse_from_rfc3339(at)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// When I was mentioned, from the activity read (fresh or not).  A time that
/// does not parse is `None`: the state is then in doubt, never cleared nor
/// ignored.
fn mentions_of_me(c: &Candidate) -> Vec<Option<chrono::DateTime<Utc>>> {
    let Some(facts) = c.activity.as_ref() else {
        return Vec::new();
    };
    facts.mentions.iter().map(|at| parse_time(at)).collect()
}

/// The ledger entry for `(repo, number)`, the repository case-folded.
fn find_candidate<'a>(
    candidates: &'a HashMap<(String, u64), Candidate>,
    repo: &str,
    number: u64,
) -> Option<&'a Candidate> {
    candidates.get(&(repo.to_owned(), number)).or_else(|| {
        candidates
            .values()
            .find(|c| c.number == number && c.repo.eq_ignore_ascii_case(repo))
    })
}

fn open_in_ledger(candidates: &HashMap<(String, u64), Candidate>, repo: &str, number: u64) -> bool {
    find_candidate(candidates, repo, number).is_some_and(|c| !c.closed_or_merged)
}

/// How long until the soonest `until` of a manual state, if any (zero when one
/// has already passed).
fn next_until_in(manual: &ManualStates) -> Option<std::time::Duration> {
    let now = manual.clock.now();
    manual
        .store
        .entries()
        .iter()
        .filter_map(|e| e.until)
        .min()
        .map(|u| (u - now).to_std().unwrap_or_default())
}

/// Sleep for `d`, or forever without one.
async fn sleep_or_never(d: Option<std::time::Duration>) {
    match d {
        Some(d) => tokio::time::sleep(d).await,
        None => std::future::pending().await,
    }
}

/// At most this many probes per poll find out whether a PR with a manual
/// state that left the ledger closed or merged.
pub const MAX_RETIRE_PROBES_PER_POLL: usize = 10;

/// Retire the manual state of a PR that closed or merged.  A PR with a state
/// that is not open in the ledger is probed once (one GraphQL read, no
/// search); closed or merged, its state goes, audited `retired` with the
/// cause.  Still open (no longer listed for me), it keeps its state and is not
/// probed again until it comes back to the ledger.  A failed probe is tried
/// next poll.
pub async fn retire_closed_manual(client: &GithubClient, me: &str, caches: &mut QueueCaches) {
    if caches.manual.mode != StoreMode::Home {
        return;
    }
    let due: Vec<(String, u64)> = caches
        .manual
        .store
        .entries()
        .iter()
        .filter(|e| !open_in_ledger(&caches.candidates, &e.repo, e.number))
        .map(|e| (e.repo.clone(), e.number))
        .filter(|key| !caches.manual.probed_absent.contains(key))
        .take(MAX_RETIRE_PROBES_PER_POLL)
        .collect();
    for (repo, number) in due {
        match crate::data::perri_queue_targeted::probe_pr(client, &repo, number, me).await {
            crate::data::perri_queue_targeted::ProbeResult::Terminal { merged } => {
                let cause = if merged {
                    AuditCause::Merged
                } else {
                    AuditCause::Closed
                };
                caches
                    .manual
                    .clear(&repo, number, AuditEvent::Retired, Some(cause));
                debug!(cause = ?cause, "perri queue: manual state retired");
            }
            crate::data::perri_queue_targeted::ProbeResult::Open(_) => {
                caches.manual.probed_absent.insert((repo, number));
            }
            crate::data::perri_queue_targeted::ProbeResult::Failed(_) => {}
        }
    }
}

/// Apply one manual-state op against the ledger and re-render (no GitHub
/// read).  The row must be an open PR the queue holds.  Logs the verb and the
/// outcome code only.
pub fn apply_queue_op(
    caches: &mut QueueCaches,
    me: &str,
    suppress: &Arc<Mutex<SuppressStore>>,
    op: &QueueOp,
    actor: &SetBy,
) -> Result<(Applied, Rendered), QueueOpError> {
    let (repo, number) = op.pr();
    let teams = caches.review_rules.my_team_ids(me);
    let row = find_candidate(&caches.candidates, repo, number).and_then(|c| {
        let auto = curate_candidate(c, me, &teams)?;
        let now = caches.manual.clock.now();
        let shown = match caches.manual.store.get(&c.repo, c.number) {
            Some(e) if judge_candidate(e, c, me, &teams, now) == ManualVerdict::Applies => {
                fold_manual(auto, Some(e))
            }
            _ => auto,
        };
        let target_version = dependabot::is_dependabot(&c.author)
            .then(|| dependabot::target_version(&c.title, &c.head_ref))
            .flatten();
        Some(RowView {
            auto: auto.group,
            shown: shown.group,
            head_sha: c.head_sha.clone(),
            target_version,
        })
    });
    let changed = match decide(&mut caches.manual, op, actor, row.as_ref()) {
        Ok(changed) => changed,
        Err(e) => {
            debug!(verb = op.verb(), code = e.code(), "perri queue op refused");
            return Err(e);
        }
    };
    let rendered = render_with_suppression(caches, me, suppress);
    let row_group = rendered
        .visible
        .iter()
        .chain(&rendered.hidden)
        .find(|i| i.number == number && i.repo.eq_ignore_ascii_case(repo))
        .and_then(|i| i.group)
        .or(row.map(|r| r.shown))
        .unwrap_or_default();
    debug!(verb = op.verb(), changed, "perri queue op applied");
    Ok((
        Applied {
            row_group,
            revision: Some(rendered.curation.revision),
            changed,
        },
        rendered,
    ))
}

/// The snapshot a render made between fetches becomes: the render's rows and
/// curation over `current`'s health facts.  A stale or failed `current` stays
/// stale, with its error and its `generated_at` (the rows are as old as the
/// last fetch that landed); a healthy one is stamped now.
pub fn republished_snapshot(current: &PrQueueSnapshot, rendered: Rendered) -> PrQueueSnapshot {
    let healthy = !current.stale && current.error.is_none();
    PrQueueSnapshot {
        generated_at: if healthy {
            Some(Utc::now())
        } else {
            current.generated_at
        },
        items: rendered.visible,
        stale: current.stale,
        error: current.error.clone(),
        review_rules: current.review_rules.clone(),
        hidden: rendered.hidden,
        curation: Some(rendered.curation),
        unlisted: rendered.unlisted,
    }
}

/// Remember the target version of each PR now in `held` (the first one seen
/// stays).  The record is kept while the PR is still in the ledger and the
/// dependabot rule alone (title, branch, commits) still holds it, so a poll
/// spent in `ci_not_ready`, with unknown checks, or lifted by a request does
/// not lose it.  It is dropped when the bump turns ready, the PR closes, or it
/// leaves the ledger.
fn record_hold_targets(caches: &mut QueueCaches, me: &str, teams: &[String]) {
    let candidates = &caches.candidates;
    caches.hold_targets.retain(|key, _| {
        candidates
            .get(key)
            .is_some_and(|c| !c.closed_or_merged && rule_still_holds(c))
    });
    for (key, c) in candidates {
        let is_held = curate_candidate(c, me, teams).is_some_and(|k| k.group == QueueGroup::Held);
        if !is_held {
            continue;
        }
        if let Some(version) = dependabot::target_version(&c.title, &c.head_ref) {
            caches.hold_targets.entry(key.clone()).or_insert(version);
        }
    }
}

/// A saved target version the operator has since reviewed is seen: when my
/// newest review (fresh facts) is at the PR's current head, the saved version
/// becomes the current one, so `new_target_version` stops showing.
fn accept_reviewed_targets(caches: &mut QueueCaches) {
    for (key, saved) in caches.hold_targets.iter_mut() {
        let Some(c) = caches.candidates.get(key) else {
            continue;
        };
        let reviewed_here = c.fresh_activity().is_some_and(|a| {
            a.my_last_verdict != MyLastVerdict::None
                && !c.head_sha.is_empty()
                && a.my_last_reviewed_head == c.head_sha
        });
        if !reviewed_here {
            continue;
        }
        if let Some(now) = dependabot::target_version(&c.title, &c.head_ref) {
            *saved = now;
        }
    }
}

/// The dependabot rule on its own, without CI or lifts: anything but a known
/// ready bump keeps a saved target version (missing facts are not a release).
fn rule_still_holds(c: &Candidate) -> bool {
    if !dependabot::is_dependabot(&c.author) {
        return false;
    }
    let d = dependabot::facts(&c.title, &c.head_ref, c.foreign_commits());
    bump_verdict(&d, dependabot::is_group_title(&c.title)) != Bump::Ready
}

/// Render the whole ledger, in insertion order, into the visible and hidden
/// item lists and the per-group counts.  An approved-at-head row is in
/// neither.
#[allow(clippy::too_many_arguments)]
pub fn render_items(
    candidates: &HashMap<(String, u64), Candidate>,
    me: &str,
    my_teams: &[String],
    suppress: &SuppressStore,
    now_secs: u64,
    scope: &TicketScope,
    manual: &ManualStates,
) -> (Vec<PrQueueItem>, Vec<PrQueueItem>, QueueCounts) {
    let manual_now = manual.clock.now();
    let mut ordered: Vec<&Candidate> = candidates.values().collect();
    ordered.sort_by_key(|c| c.seq);
    let items: Vec<PrQueueItem> = ordered
        .into_iter()
        .filter_map(|c| {
            let entry = manual
                .store
                .get(&c.repo, c.number)
                .map(|e| (e, judge_candidate(e, c, me, my_teams, manual_now)));
            classify(c, me, my_teams, suppress, now_secs, scope, entry)
        })
        .collect();

    let mut counts = QueueCounts::default();
    for i in &items {
        counts.add(i.group.unwrap_or_default());
    }
    let in_group = |i: &PrQueueItem, g: QueueGroup| i.group.unwrap_or_default() == g;
    let pick = |groups: &[QueueGroup]| -> Vec<PrQueueItem> {
        groups
            .iter()
            .flat_map(|g| items.iter().filter(move |i| in_group(i, *g)))
            .cloned()
            .collect()
    };
    // A group a client cannot place (`Unknown`) is shown with the rows that
    // need the operator.
    let visible = pick(&[
        QueueGroup::NeedsYou,
        QueueGroup::Unknown,
        QueueGroup::BumpsReady,
    ]);
    let hidden = pick(&[
        QueueGroup::AwaitingAuthor,
        QueueGroup::ApprovedReplies,
        QueueGroup::Held,
        QueueGroup::CiNotReady,
        QueueGroup::Deferred,
        QueueGroup::Ignored,
    ]);
    (visible, hidden, counts)
}

// ── Source ────────────────────────────────────────────────────────────────────

pub struct PerriQueueNativeSource {
    config: Config,
    /// Jira site and project list for ticket detection; no site by default.
    ticket_scope: TicketScope,
    /// Where the queue revision is persisted; `None` keeps it in memory.
    state_root: Option<std::path::PathBuf>,
    /// Perri's review decisions: told about every published snapshot, so a
    /// decision whose head moved or whose PR left the queue goes stale.
    decisions: Option<Arc<crate::data::perri_decisions::DecisionStore>>,
}

impl PerriQueueNativeSource {
    /// Build a source without spawning its run loop — for tests and callers
    /// that want to drive one `fetch()` or one targeted update by hand.
    pub fn new(config: Config) -> Self {
        Self {
            config,
            ticket_scope: TicketScope::default(),
            state_root: None,
            decisions: None,
        }
    }

    /// Tell `store` about every snapshot this source publishes.
    pub fn with_decisions(
        mut self,
        store: Arc<crate::data::perri_decisions::DecisionStore>,
    ) -> Self {
        self.decisions = Some(store);
        self
    }

    /// Persist the queue revision under `state_root` (the daemon's state
    /// directory, where the verdict store lives).
    pub fn with_state_root(mut self, state_root: std::path::PathBuf) -> Self {
        self.state_root = Some(state_root);
        self
    }

    /// Spawn the data source.
    ///
    /// Returns `(snapshot_rx, refresh_tx, relay_tx)`.
    ///
    /// `refresh_tx` allows MCP tools to request an immediate queue re-fetch
    /// without touching the dirty-file sentinel (phase 4).
    ///
    /// `relay_tx` is the github-relay subscriber's channel.  A batch of events
    /// on it drives a *targeted* per-PR update that issues no search request; a
    /// (re)connect on it is the one relay signal that still forces a full
    /// refresh.  See the module docs.
    pub fn spawn(
        config: Config,
        state_root: Option<std::path::PathBuf>,
        manual: ManualStates,
        commands: HandleReceiver,
    ) -> (
        watch::Receiver<Option<PrQueueSnapshot>>,
        mpsc::UnboundedSender<()>,
        mpsc::UnboundedSender<QueueSignal>,
    ) {
        Self::spawn_observed(config, state_root, manual, commands, None)
    }

    /// [`Self::spawn`], telling Perri's review decisions about every snapshot
    /// it publishes (see [`Self::publish_snapshot`]).
    pub fn spawn_observed(
        config: Config,
        state_root: Option<std::path::PathBuf>,
        manual: ManualStates,
        commands: HandleReceiver,
        decisions: Option<Arc<crate::data::perri_decisions::DecisionStore>>,
    ) -> (
        watch::Receiver<Option<PrQueueSnapshot>>,
        mpsc::UnboundedSender<()>,
        mpsc::UnboundedSender<QueueSignal>,
    ) {
        let (tx, rx) = watch::channel(None);
        let (dirty_tx, mut dirty_rx) = mpsc::unbounded_channel::<()>();
        let (refresh_tx, mut refresh_rx) = mpsc::unbounded_channel::<()>();
        let (approvals_tx, mut approvals_rx) = mpsc::unbounded_channel::<()>();
        let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<QueueSignal>();

        let state_dir = config.perri_state_dir();
        let dirty_path = state_dir.join("queue.dirty");
        dirty_file::spawn_watcher(dirty_path, dirty_tx);

        // Watch approvals.jsonl without deleting it — the daemon renames and
        // processes it atomically inside consume_approvals_file().
        let approvals_path = state_dir.join("approvals.jsonl");
        dirty_file::spawn_exists_watcher(approvals_path, approvals_tx);

        // Load the suppression store from disk so previously-recorded approvals
        // survive a daemon restart.
        let ttl = std::time::Duration::from_secs(config.pr_approval_suppress_secs);
        let state_path = state_dir.join("approvals-state.json");
        let suppress = Arc::new(Mutex::new(SuppressStore::load(state_path, ttl)));

        let interval_secs = config.pr_queue_poll_secs;

        // The Jira site and project list; starts the 6-hourly refresh when
        // credentials resolve.
        let ticket_scope = jira_projects::spawn(
            JiraProvider::new(&config),
            JiraSite::from_config(&config).lookup(),
            state_dir.join(jira_projects::CACHE_FILE),
        );

        tokio::spawn(async move {
            let source = PerriQueueNativeSource {
                config,
                ticket_scope,
                state_root,
                decisions,
            };
            source
                .run(
                    tx,
                    &mut dirty_rx,
                    &mut refresh_rx,
                    &mut approvals_rx,
                    &mut relay_rx,
                    suppress,
                    interval_secs,
                    manual,
                    commands,
                )
                .await;
        });

        (rx, refresh_tx, relay_tx)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        tx: watch::Sender<Option<PrQueueSnapshot>>,
        dirty_rx: &mut mpsc::UnboundedReceiver<()>,
        refresh_rx: &mut mpsc::UnboundedReceiver<()>,
        approvals_rx: &mut mpsc::UnboundedReceiver<()>,
        relay_rx: &mut mpsc::UnboundedReceiver<QueueSignal>,
        suppress: Arc<Mutex<SuppressStore>>,
        interval_secs: u64,
        manual: ManualStates,
        mut commands: HandleReceiver,
    ) {
        let client = match self.build_client() {
            Ok(c) => c,
            Err(e) => {
                warn!("github client init failed: {e:#}");
                let _ = tx.send(Some(client_init_failed_snapshot(&e)));
                return;
            }
        };

        // All cross-cycle mutable queue state lives here (see `QueueCaches`).
        let mut caches = QueueCaches {
            ticket_scope: self.ticket_scope.clone(),
            revision: self
                .state_root
                .as_deref()
                .map(RevisionTracker::load)
                .unwrap_or_default(),
            manual,
            ..Default::default()
        };
        // The handle and the store agree on where the states live.
        caches.manual.mode = commands.mode();
        commands.publish(&caches.manual.store);
        // Perri's ignore file is imported once, after the first fetch lands.
        let mut import_checked = false;
        // Dedup / ordering / audit bookkeeping for the targeted path.
        let mut tstate = TargetedState::default();
        // Authenticated user login — fetched once and reused.
        let mut me: Option<String> = None;

        // Path to the approvals JSONL signal file.
        let approvals_path = self.config.perri_state_dir().join("approvals.jsonl");
        let targeted_enabled = self.config.perri_targeted_relay;

        // The first pass is always a full fetch — a cold daemon has no ledger to
        // update, and every targeted action is defined relative to one.
        let mut wake = Wake::Full {
            reason: "startup",
            deferred: Vec::new(),
        };

        loop {
            let me_login = match &me {
                Some(m) => m.clone(),
                None => match get_authenticated_user(&client).await {
                    Ok(login) => {
                        me = Some(login.clone());
                        login
                    }
                    Err(e) => {
                        warn!("failed to get authenticated user: {e:#}");
                        let mut snap = tx.borrow().clone().unwrap_or_default();
                        snap.stale = true;
                        snap.error = Some(format!("GitHub auth check failed: {e:#}"));
                        let _ = tx.send(Some(snap));
                        // Ops still get an answer while the login is unknown
                        // (no fetch has landed, so there is no ledger: an op
                        // is `not_found`, a history read works).
                        let retry =
                            tokio::time::sleep(std::time::Duration::from_secs(interval_secs));
                        tokio::pin!(retry);
                        loop {
                            tokio::select! {
                                _ = &mut retry => break,
                                Some(cmd) = commands.recv() => {
                                    self.serve_command(cmd, &client, "", &mut caches, &suppress, &tx);
                                }
                            }
                        }
                        // A reconnect's deferred batch must survive an auth
                        // retry, exactly as the old `pending` local did. A
                        // targeted batch is still not replayed — the full
                        // refresh supersedes it.
                        let deferred = match &mut wake {
                            Wake::Full { deferred, .. } => std::mem::take(deferred),
                            Wake::Targeted(_) => Vec::new(),
                        };
                        wake = Wake::Full {
                            reason: "auth retry",
                            deferred,
                        };
                        continue;
                    }
                },
            };

            let next = match wake {
                Wake::Full { reason, deferred } => {
                    self.run_full_refresh(
                        &client,
                        &me_login,
                        &mut caches,
                        &suppress,
                        &mut tstate,
                        &tx,
                        &approvals_path,
                        reason,
                    )
                    .await;
                    let landed = tx
                        .borrow()
                        .as_ref()
                        .is_some_and(|s| !s.stale && s.error.is_none());
                    if landed && !import_checked {
                        import_checked = true;
                        let state_dir = self.config.perri_state_dir();
                        let outcome = match commands.mode() {
                            StoreMode::Home | StoreMode::Unknown => {
                                import::run(&client, &me_login, &mut caches, &state_dir).await
                            }
                            // Through the primary, which keeps the states.
                            StoreMode::Replica => {
                                let link = Arc::clone(commands.replica_link());
                                let outcome = import::run_replica(
                                    &client,
                                    &me_login,
                                    &mut caches,
                                    &state_dir,
                                    &link,
                                )
                                .await;
                                // The primary's set has not arrived: ask again
                                // at the next fetch.
                                import_checked = !outcome.waiting;
                                outcome
                            }
                            // A work Mac has no manual states to import into.
                            StoreMode::Off => import::ImportOutcome::default(),
                        };
                        if outcome.imported > 0 || outcome.ran {
                            self.republish(&client, &me_login, &mut caches, &suppress, &tx);
                        }
                    }
                    commands.publish(&caches.manual.store);
                    // A reconnect's stashed events are applied on the very
                    // next iteration, so they are never silently dropped.
                    (!deferred.is_empty()).then_some(Wake::Targeted(deferred))
                }

                Wake::Targeted(events) => {
                    self.run_targeted_update(
                        &client,
                        &me_login,
                        &mut caches,
                        &suppress,
                        &mut tstate,
                        &tx,
                        events,
                    )
                    .await;
                    commands.publish(&caches.manual.store);
                    None
                }
            };

            if let Some(next) = next {
                wake = next;
                continue;
            }

            // Between wakes: answer manual-state ops, and re-render when a
            // state's `until` passes.  Neither reads GitHub.
            wake = loop {
                let until = next_until_in(&caches.manual);
                tokio::select! {
                    w = wait_for_wake(
                        dirty_rx,
                        refresh_rx,
                        approvals_rx,
                        relay_rx,
                        interval_secs,
                        targeted_enabled,
                    ) => break w,
                    Some(cmd) = commands.recv() => {
                        self.serve_command(cmd, &client, &me_login, &mut caches, &suppress, &tx);
                        commands.publish(&caches.manual.store);
                    }
                    _ = sleep_or_never(until) => {
                        self.republish(&client, &me_login, &mut caches, &suppress, &tx);
                        commands.publish(&caches.manual.store);
                    }
                }
            };
        }
    }

    /// Answer one manual-state request; publish when the queue changed.
    fn serve_command(
        &self,
        cmd: Command,
        client: &GithubClient,
        me: &str,
        caches: &mut QueueCaches,
        suppress: &Arc<Mutex<SuppressStore>>,
        tx: &watch::Sender<Option<PrQueueSnapshot>>,
    ) {
        match cmd {
            Command::Apply { op, actor, reply } => {
                let result = apply_queue_op(caches, me, suppress, &op, &actor);
                let answer = match result {
                    Ok((applied, rendered)) => {
                        if applied.changed {
                            self.publish_rendered(tx, client, rendered);
                        }
                        Ok(applied)
                    }
                    // An unhide that could not be saved still shows the row.
                    Err(QueueOpError::NotSaved) => {
                        self.republish(client, me, caches, suppress, tx);
                        Err(QueueOpError::NotSaved)
                    }
                    Err(e) => Err(e),
                };
                let _ = reply.send(answer);
            }
            Command::History {
                repo,
                number,
                reply,
            } => {
                let _ = reply.send(Ok(caches.manual.audit.history(&repo, number)));
            }
            Command::MirrorLost => {
                if caches.manual.mode != StoreMode::Replica {
                    return;
                }
                caches.manual.store.drop_mirror();
                self.republish(client, me, caches, suppress, tx);
            }
            Command::Sync {
                store_revision,
                entries,
            } => {
                // Only a replica mirrors; anything else ignores the frame.
                if caches.manual.mode != StoreMode::Replica {
                    return;
                }
                caches.manual.store.replace_mirror(entries, store_revision);
                self.republish(client, me, caches, suppress, tx);
            }
        }
    }

    /// Re-render the ledger (no GitHub read) and publish if the queue moved.
    fn republish(
        &self,
        client: &GithubClient,
        me: &str,
        caches: &mut QueueCaches,
        suppress: &Arc<Mutex<SuppressStore>>,
        tx: &watch::Sender<Option<PrQueueSnapshot>>,
    ) {
        let before = tx
            .borrow()
            .as_ref()
            .and_then(|s| s.curation.map(|c| c.revision));
        let rendered = render_with_suppression(caches, me, suppress);
        if before != Some(rendered.curation.revision) {
            self.publish_rendered(tx, client, rendered);
        }
    }

    /// Publish a render made between wakes (an op, an expiry), keeping the
    /// last snapshot's health facts.  Over a failed fetch it is published too,
    /// still marked stale, so an expiry or an unhide during an outage reaches
    /// every screen.
    fn publish_rendered(
        &self,
        tx: &watch::Sender<Option<PrQueueSnapshot>>,
        client: &GithubClient,
        rendered: Rendered,
    ) {
        let current = tx.borrow().clone();
        let Some(current) = current else {
            return;
        };
        let snap = republished_snapshot(&current, rendered);
        self.publish_snapshot(
            tx,
            client,
            snap,
            PrefetchScope::NewlyTopThree(&current.items),
        );
    }

    /// Re-derive the whole queue and publish it, auditing the targeted path
    /// against the result before the ledger it was measured against is gone.
    ///
    /// One `Wake::Full` arm of the run loop, pulled out only because `run()`
    /// otherwise buries this sequence — fetch, audit, prune, publish — inside
    /// a `match` alongside the targeted arm below.
    #[allow(clippy::too_many_arguments)]
    async fn run_full_refresh(
        &self,
        client: &GithubClient,
        me_login: &str,
        caches: &mut QueueCaches,
        suppress: &Arc<Mutex<SuppressStore>>,
        tstate: &mut TargetedState,
        tx: &watch::Sender<Option<PrQueueSnapshot>>,
        approvals_path: &Path,
        reason: &'static str,
    ) {
        // Consume any approvals that arrived since the last cycle (or since
        // startup).  Belt-and-suspenders: the approvals_rx wake also triggers
        // an immediate re-fetch when the file appears, but we consume here
        // unconditionally so a write that races past the watcher is never
        // missed.
        {
            let mut store = suppress.lock().unwrap();
            let count = store.consume_approvals_file(approvals_path, unix_now_secs());
            if count > 0 {
                store.save();
                debug!("perri suppress: consumed {count} new approval(s) before fetch");
            }
        }

        let prev = tx.borrow().clone();
        // Everything a targeted update claimed a verdict for since the last
        // poll.  Taken *before* the fetch so events that arrive during it are
        // audited by the *next* poll.
        let mut audit_set = std::mem::take(&mut tstate.touched_since_poll);

        debug!(reason, "perri queue full refresh");
        if matches!(reason, "dirty" | "refresh") {
            caches.review_rules.note_manual_refresh(unix_now_secs());
        }
        match self.fetch(client, me_login, caches, suppress).await {
            Ok(snap) => {
                // PRs the search-index-lag grace carried over differ from the
                // poll's raw verdict *by design*.
                for key in &caches.last_grace_retained {
                    audit_set.remove(key);
                }
                self.audit_divergence(&prev, &snap, &audit_set, tstate);
                tstate.prune(&caches.candidates);
                self.publish_snapshot(tx, client, snap, PrefetchScope::TopThree);
            }
            Err(e) => {
                warn!("perri queue fetch failed: {e:#}");
                // A failed poll audited nothing, so the set has to survive to
                // the next one — `extend`, not assign: targeted events may
                // have landed during the failed fetch.
                tstate.touched_since_poll.extend(audit_set);
                let mut snap = tx.borrow().clone().unwrap_or_default();
                snap.stale = true;
                snap.error = Some(e.to_string());
                let _ = tx.send(Some(snap));
            }
        }
    }

    /// Apply a batch of relay events to the ledger and publish only if one of
    /// them actually changed a verdict.
    ///
    /// The other `Wake` arm of the run loop, pulled out for the same reason as
    /// [`Self::run_full_refresh`].
    #[allow(clippy::too_many_arguments)]
    async fn run_targeted_update(
        &self,
        client: &GithubClient,
        me_login: &str,
        caches: &mut QueueCaches,
        suppress: &Arc<Mutex<SuppressStore>>,
        tstate: &mut TargetedState,
        tx: &watch::Sender<Option<PrQueueSnapshot>>,
        events: Vec<RelayEvent>,
    ) {
        // Bound to a local before the `.await`s below: the `watch::Ref` guard
        // `borrow()` returns is not `Send`.
        let current = tx.borrow().clone();
        let Some(current) = current.filter(|s| !s.stale && s.error.is_none()) else {
            // Nothing coherent to mutate.  The next full fetch settles
            // everything anyway, and mutating a broken ledger would only
            // publish a differently-wrong snapshot.
            debug!(
                events = events.len(),
                "perri targeted: no healthy snapshot — deferring to the periodic poll"
            );
            return;
        };

        let mut changed = false;
        for ev in &events {
            changed |= apply_relay_event(client, me_login, ev, caches, suppress, tstate)
                .await
                .is_changed();
        }

        if changed {
            let rendered = render_with_suppression(caches, me_login, suppress);
            let snap = PrQueueSnapshot {
                generated_at: Some(Utc::now()),
                items: rendered.visible,
                stale: false,
                error: None,
                // A targeted update reads nothing the fact describes; keep it.
                review_rules: current.review_rules.clone(),
                hidden: rendered.hidden,
                curation: Some(rendered.curation),
                unlisted: rendered.unlisted,
            };
            self.publish_snapshot(
                tx,
                client,
                snap,
                PrefetchScope::NewlyTopThree(&current.items),
            );
        }
    }

    /// Log every field on which a fresh poll disagrees with the
    /// targeted-maintained snapshot, for the PRs a targeted update touched.
    ///
    /// Issues **no** GitHub request: it is a diff of two item lists the daemon
    /// already holds.  Skipped when there is no prior snapshot, when the prior
    /// snapshot was stale or errored (there is nothing trustworthy to compare
    /// against), or when no targeted update has run since the last poll.
    pub fn audit_divergence(
        &self,
        prev: &Option<PrQueueSnapshot>,
        fresh: &PrQueueSnapshot,
        audit_set: &HashSet<(String, u64)>,
        tstate: &TargetedState,
    ) {
        if audit_set.is_empty() {
            return;
        }
        let Some(prev) = prev.as_ref().filter(|p| !p.stale && p.error.is_none()) else {
            return;
        };
        // Visible and hidden rows together: a row moving between groups is a
        // `group` divergence, not a presence one.
        let all = |s: &PrQueueSnapshot| -> Vec<PrQueueItem> {
            s.items.iter().chain(&s.hidden).cloned().collect()
        };
        for d in diff_snapshots(&all(prev), &all(fresh), audit_set) {
            let last = tstate.last_event.get(&(d.repo.clone(), d.number));
            warn!(
                repo = %d.repo,
                number = d.number,
                field = d.field,
                poll_verdict = %d.poll,
                targeted_verdict = %d.targeted,
                last_event_type = last.map(|l| l.event_type.as_str()).unwrap_or("?"),
                last_event_id = last.map(|l| l.event_id.as_str()).unwrap_or("?"),
                last_event_at = last.map(|l| l.at.to_rfc3339()).unwrap_or_else(|| "?".to_owned()),
                "perri queue: targeted update diverged from periodic poll"
            );
        }
    }

    /// Publish a snapshot: write the on-disk queue cache, kick off detail
    /// prefetch, then hand the snapshot to the watch channel.
    ///
    /// Ordering matters — the cache file is written *before* the watch send so
    /// a reader woken by the send always finds a file that already matches.
    ///
    /// **Both** the full-refresh and the targeted paths publish through here, so
    /// no consumer can tell which one produced a snapshot.  They differ only in
    /// `scope`: a full refresh reconsiders the whole top 3, a targeted update
    /// only prefetches PRs that newly entered it.
    pub fn publish_snapshot(
        &self,
        tx: &watch::Sender<Option<PrQueueSnapshot>>,
        client: &GithubClient,
        snap: PrQueueSnapshot,
        scope: PrefetchScope<'_>,
    ) {
        debug!(prs = snap.items.len(), "perri queue refreshed");

        // Perri's decisions follow the actionable rows: a moved head or a PR
        // that left them makes a decision stale. Only a snapshot that fetched
        // says anything (a failed one publishes nothing through here, and one
        // carrying an error is not trusted either).
        if let Some(decisions) = &self.decisions {
            if snapshot_fetched(&snap) {
                decisions.observe_queue(&snap.items);
            }
        }

        // Write the queue cache atomically so Swift reads a complete file.
        let state_dir = self.config.perri_state_dir();
        let cache_path = state_dir.join(".queue.cache.json");
        match serde_json::to_string(&snap) {
            Ok(json) => {
                if let Err(e) = write_json_atomic(&cache_path, &json) {
                    warn!("perri queue cache write failed: {e:#}");
                } else {
                    debug!("perri queue cache written: {}", cache_path.display());
                }
            }
            Err(e) => warn!("perri queue cache serialize failed: {e:#}"),
        }

        // Pre-fetch detail for the selected PRs in bucket-priority order.
        for item in prefetch_targets(&scope, &snap.items) {
            let cfg = self.config.clone();
            let client_clone = client.clone();
            let repo = item.repo.clone();
            let number = item.number;
            let sha = item.head_sha.clone();
            let sd = state_dir.clone();
            tokio::spawn(async move {
                // Skip if a fresh cache file already exists for this (repo, number, sha).
                if cache_is_fresh(&sd, &repo, number, &sha) {
                    debug!("perri prefetch {repo}#{number} cache fresh — skipping");
                    return;
                }
                if let Err(e) = prefetch_into_cache(&cfg, &client_clone, &repo, number).await {
                    debug!("perri prefetch {repo}#{number} failed: {e:#}");
                }
            });
        }

        let _ = tx.send(Some(snap));
    }

    /// Re-derive the whole queue from the three org-wide searches.
    ///
    /// `pub` so integration tests can drive one cycle directly; the daemon only
    /// ever calls it from `run()`.
    pub async fn fetch(
        &self,
        client: &GithubClient,
        me: &str,
        caches: &mut QueueCaches,
        suppress: &Arc<Mutex<SuppressStore>>,
    ) -> Result<PrQueueSnapshot> {
        // Owned handles to the shared caches, so the concurrent futures below
        // don't borrow `caches` (which the search/review paths need mutably).
        let head_sha_cache = Arc::clone(&caches.head_sha_cache);
        let ci_state_cache = Arc::clone(&caches.ci_state_cache);
        let endpoint_etags = Arc::clone(&caches.endpoint_etags);
        let endpoint_body_cache = Arc::clone(&caches.endpoint_body_cache);

        // ── Run the three search queries ──────────────────────────────────────
        let q_requested =
            "is:open is:pr review-requested:@me org:Carefeed archived:false".to_owned();
        let q_needs = "is:open is:pr review:required org:Carefeed archived:false".to_owned();
        let q_reviewed = "is:open is:pr reviewed-by:@me org:Carefeed archived:false".to_owned();
        let q_approved =
            "is:open is:pr review:approved draft:false org:Carefeed archived:false".to_owned();
        let poll_now = unix_now_secs();
        caches.review_rules.begin_poll(poll_now);

        // Searches must run sequentially because they share the mutable ETag
        // and item caches.  This is fine — the poll interval is 60s.
        let requested_items = search_issues(
            client,
            &q_requested,
            &mut caches.etags,
            &mut caches.item_cache,
        )
        .await?;
        let needs_items =
            search_issues(client, &q_needs, &mut caches.etags, &mut caches.item_cache).await?;
        let reviewed_items = search_issues(
            client,
            &q_reviewed,
            &mut caches.etags,
            &mut caches.item_cache,
        )
        .await?;
        // The rule path's candidates. Non-fatal: a failure here must not take
        // down the three buckets that already work.
        let (approved_items, approved_ok) = fetch_approved(
            client,
            &q_approved,
            &mut caches.etags,
            &mut caches.item_cache,
            &mut caches.review_rules,
        )
        .await;

        debug!(
            me,
            requested = requested_items.len(),
            needs = needs_items.len(),
            reviewed = reviewed_items.len(),
            approved = approved_items.len(),
            "perri queue search results"
        );

        // A PR a targeted probe added moments ago can be genuinely absent from
        // the search index (see `apply_search_lag_grace`).  Note which ones
        // *before* the ledger is replaced; they are re-probed at the end.
        let carried = collect_search_lag_candidates(
            &caches.candidates,
            &requested_items,
            &needs_items,
            &reviewed_items,
            &approved_items,
            unix_now_secs(),
        );

        // The ledger describes *this* fetch's search results — a PR the searches
        // no longer return is gone, not stale.  Replace, don't merge.
        // The activity facts survive the replace: they are keyed by the
        // `updated_at` they were read at, and re-reading each poll is what the
        // cache exists to avoid.
        let prior_activity: Vec<_> = caches
            .candidates
            .iter()
            .filter(|(_, c)| c.activity.is_some())
            .map(|(k, c)| (k.clone(), c.activity.clone(), c.activity_updated_at.clone()))
            .collect();
        caches.candidates.clear();

        // ── Record bucket 1 & 2 candidates in the ledger ─────────────────────
        // `requested` is recorded first so it takes priority over `needs_review`
        // for any PR both searches return (first insertion wins the seq and the
        // bucket).  Drafts and self-authored PRs are recorded too, but skip the
        // CI read — resolving CI for a PR we'll never show is wasted budget.
        let mut b12_ci_targets: Vec<(String, u64)> = Vec::new();
        for (item, in_requested) in requested_items
            .iter()
            .map(|i| (i, true))
            .chain(needs_items.iter().map(|i| (i, false)))
        {
            let repo = repo_from_url(&item.repository_url);
            let first_sighting = !caches.candidates.contains_key(&(repo.clone(), item.number));
            let c = Candidate::upsert(
                &mut caches.candidates,
                &mut caches.next_seq,
                repo.clone(),
                item,
            );
            if in_requested {
                c.in_requested = true;
            } else {
                c.in_needs_review = true;
            }
            if !first_sighting {
                // Already queued for (or excluded from) a CI read this cycle.
                continue;
            }
            if is_filtered(item, me) {
                debug!(
                    url = %item.html_url,
                    author = item.user.as_ref().map(|u| u.login.as_str()).unwrap_or("(none)"),
                    draft = item.draft.unwrap_or(false),
                    "is_filtered: dropping"
                );
                continue;
            }
            b12_ci_targets.push((repo, item.number));
        }

        debug!(b12_candidates = b12_ci_targets.len(), "after is_filtered");

        // ── CI-filter buckets 1 & 2 concurrently ─────────────────────────────
        let b12_futures: Vec<_> = b12_ci_targets
            .into_iter()
            .map(|(repo, number)| {
                let client = client.clone();
                let head_sha_cache = Arc::clone(&head_sha_cache);
                let ci_state_cache = Arc::clone(&ci_state_cache);
                let endpoint_etags = Arc::clone(&endpoint_etags);
                let endpoint_body_cache = Arc::clone(&endpoint_body_cache);
                async move {
                    let (ci_state, failed, head_sha) = ci_state_cached(
                        &client,
                        &repo,
                        number,
                        &head_sha_cache,
                        &ci_state_cache,
                        &endpoint_etags,
                        &endpoint_body_cache,
                    )
                    .await;
                    ((repo, number), ci_state, failed, head_sha)
                }
            })
            .collect();

        // URLs already covered by buckets 1 & 2 — skip them in bucket 3.  A
        // candidate the CI filter dropped is deliberately *not* "covered": it
        // still gets a bucket-3 look, exactly as it did before the ledger.
        let mut known_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut b12_survivors = 0usize;
        for (key, ci_state, failed, head_sha) in futures::future::join_all(b12_futures).await {
            if let Some(c) = caches.candidates.get_mut(&key) {
                c.ci_state = ci_state;
                c.closed_or_merged = is_closed_marker(failed, &head_sha);
                c.head_sha = head_sha;
                c.head_ref = cached_head_ref(&endpoint_body_cache, &key.0, key.1);
                c.changed_lines = cached_changed_lines(&endpoint_body_cache, &key.0, key.1);
                if !c.closed_or_merged {
                    known_urls.insert(c.url.clone());
                    b12_survivors += 1;
                }
            }
        }

        debug!(b12_items = b12_survivors, "after CI filter");

        // ── The rule path ─────────────────────────────────────────────────────
        // Approved PRs that buckets 1 & 2 did not already record. Only PRs the
        // rules say we should review enter the ledger: a ledger entry turns
        // every `ci.completed` on its head into a paid `CiOnly` read
        // (`perri_queue_targeted`), and the approved search can return dozens.
        run_rule_pass(
            client,
            me,
            caches,
            &approved_items,
            approved_ok,
            &mut known_urls,
        )
        .await;

        // Prune ci_state_cache: remove SHA entries that are no longer referenced
        // by any current PR head.  Runs after every cycle — the set is tiny.
        {
            let current_shas: std::collections::HashSet<String> =
                head_sha_cache.lock().unwrap().values().cloned().collect();
            ci_state_cache
                .lock()
                .unwrap()
                .retain(|sha, _| current_shas.contains(sha));
        }

        // ── Bucket 3: PRs I reviewed that buckets 1 & 2 don't cover ──────────
        // For each reviewed-by-me PR not already in b1/b2: our last review
        // state (reviews API, cached) and CI.  The activity facts are read for
        // every candidate in one budgeted pass below.
        //
        // Every reviewed PR is recorded in the ledger first, including the ones
        // that don't qualify for a review lookup — the ledger is the record of
        // what the searches saw, not of what shipped.
        let mut b3_candidates: Vec<&SearchIssueItem> = Vec::new();
        for item in &reviewed_items {
            let repo = repo_from_url(&item.repository_url);
            Candidate::upsert(&mut caches.candidates, &mut caches.next_seq, repo, item)
                .in_reviewed_by = true;
            if !known_urls.contains(&item.html_url) && !is_filtered(item, me) {
                b3_candidates.push(item);
            }
        }
        for (key, activity, stamp) in prior_activity {
            if let Some(c) = caches.candidates.get_mut(&key) {
                c.activity = activity;
                c.activity_updated_at = stamp;
            }
        }

        // For each candidate, snapshot the cache state synchronously before spawning
        // futures.  The futures run concurrently via join_all and cannot hold &mut refs
        // to the caches, so we hand each future its own pre-computed Option.
        let b3_futures: Vec<_> = b3_candidates
            .into_iter()
            .map(|item| {
                let client = client.clone();
                let me = me.to_owned();
                let repo = repo_from_url(&item.repository_url);
                let key = (repo.clone(), item.number);

                let cached = review_from_cache(
                    &key,
                    item.updated_at.as_deref(),
                    &caches.last_seen_updated,
                    &caches.review_state_cache,
                );

                let head_sha_cache = Arc::clone(&head_sha_cache);
                let ci_state_cache = Arc::clone(&ci_state_cache);
                let endpoint_etags = Arc::clone(&endpoint_etags);
                let endpoint_body_cache = Arc::clone(&endpoint_body_cache);
                async move {
                    let (my_review, new_cache_entry) = match cached {
                        Some((s, sub)) => {
                            debug!(
                                repo = %repo,
                                number = item.number,
                                "bucket-3 review-state cache hit — skipping get_our_last_review"
                            );
                            (Some((s, sub)), None)
                        }
                        None => match get_our_last_review(
                            &client,
                            &repo,
                            item.number,
                            &me,
                            &endpoint_etags,
                            &endpoint_body_cache,
                        )
                        .await
                        {
                            Some((s, sub)) => {
                                let entry = Some((s.clone(), sub.clone()));
                                (Some((s, sub)), entry)
                            }
                            None => (None, None),
                        },
                    };

                    let (ci_state, closed, head_sha) = ci_state_cached(
                        &client,
                        &repo,
                        item.number,
                        &head_sha_cache,
                        &ci_state_cache,
                        &endpoint_etags,
                        &endpoint_body_cache,
                    )
                    .await;

                    B3Outcome {
                        key,
                        my_review,
                        ci: Some((ci_state, is_closed_marker(closed, &head_sha), head_sha)),
                        new_cache_entry,
                    }
                }
            })
            .collect();

        // Reduce: flush new review-state entries into the cache and fold what
        // each probe learned back into the ledger.
        for outcome in futures::future::join_all(b3_futures).await {
            if let Some(entry) = outcome.new_cache_entry {
                caches.review_state_cache.insert(outcome.key.clone(), entry);
            }
            let Some(c) = caches.candidates.get_mut(&outcome.key) else {
                continue;
            };
            if let Some(review) = outcome.my_review {
                c.my_review = Some(review);
            }
            if let Some((ci_state, closed, head_sha)) = outcome.ci {
                c.ci_state = ci_state;
                c.closed_or_merged = closed;
                c.head_sha = head_sha;
                c.head_ref = cached_head_ref(&endpoint_body_cache, &outcome.key.0, outcome.key.1);
                c.changed_lines =
                    cached_changed_lines(&endpoint_body_cache, &outcome.key.0, outcome.key.1);
            }
        }

        read_activity_facts(client, me, caches).await;

        // Record latest updated_at for every reviewed PR so future cycles can skip
        // unchanged ones (including PRs that fell into b1/b2 this cycle).
        for item in &reviewed_items {
            if let Some(updated_at) = &item.updated_at {
                let repo = repo_from_url(&item.repository_url);
                caches
                    .last_seen_updated
                    .insert((repo, item.number), updated_at.clone());
            }
        }

        self.apply_search_lag_grace(client, me, caches, carried)
            .await;

        // ── Render the ledger into the snapshot ───────────────────────────────
        // Deciding what ships is `classify`'s job; pruning expired suppression
        // entries is a side effect that rides along.  A PR whose current
        // head_sha exactly matches a live suppression entry is hidden — PRs with
        // an empty head_sha (unresolved) never match (is_suppressed() guards it).
        retire_closed_manual(client, me, caches).await;
        let rendered = render_with_suppression(caches, me, suppress);

        Ok(PrQueueSnapshot {
            generated_at: Some(Utc::now()),
            items: rendered.visible,
            stale: false,
            error: None,
            review_rules: caches.review_rules.fact(unix_now_secs()),
            hidden: rendered.hidden,
            curation: Some(rendered.curation),
            unlisted: rendered.unlisted,
        })
    }

    /// Carry over PRs a targeted probe added that this poll's searches did not
    /// return — GitHub's search index lags the events the relay delivers, and
    /// without this a PR that appeared within ~3s of `pr.opened` would be
    /// yanked back out on the very next poll and flicker for a minute.
    ///
    /// Each carried PR is re-probed (1 GraphQL, **zero** search) so the poll's
    /// verdict stays authoritative: it survives only if it still qualifies.
    /// Capped so a pathological ledger can't turn one poll into a probe storm.
    ///
    /// Removals need no equivalent grace — a merged PR the index still lists is
    /// already dropped by `get_pr_head_sha` returning `Terminal`.
    async fn apply_search_lag_grace(
        &self,
        client: &GithubClient,
        me: &str,
        caches: &mut QueueCaches,
        carried: Vec<(String, u64, u64)>,
    ) {
        caches.last_grace_retained.clear();
        for (repo, number, first_seen_at) in carried {
            let key = (repo.clone(), number);
            match probe_and_upsert(client, me, caches, &key).await {
                ProbeResult::Open(_) => {}
                _ => {
                    debug!(
                        %repo, number,
                        "perri queue: recently-probed candidate is gone or unreadable — dropping"
                    );
                    continue;
                }
            }

            // Keep the *original* probe timestamp.  `upsert_from_probe` stamps
            // "now", which would re-arm the grace on every poll — a PR the
            // search index never returns would then be carried forever instead
            // of for two cycles.
            if let Some(c) = caches.candidates.get_mut(&key) {
                c.targeted_seen_at = Some(first_seen_at);
            }

            // The poll stays authoritative: the PR survives only if it still
            // belongs in a bucket.  A missing entry takes this branch too — no
            // direct index, no panic.
            if !qualifies(caches, &key, me) {
                remove_candidate(caches, &key);
                debug!(
                    %repo, number,
                    "perri queue: recently-probed candidate no longer qualifies — dropping"
                );
                continue;
            }

            debug!(
                %repo, number,
                "perri queue: search index has not caught up — carrying targeted candidate over"
            );
            caches.last_grace_retained.insert(key);
        }
    }

    fn build_client(&self) -> Result<GithubClient> {
        let hosts_path = self.config.github_token_path.as_deref();
        GithubClient::new(hosts_path)
    }
}

/// `ci_state_cached` reports a closed or merged PR as `(Unknown, true, "")`:
/// the filter flag set with no head to go with it.  A failed Actions run has
/// a head.  (Failing checks no longer drop a row; they only change its group.)
fn is_closed_marker(filter_flag: bool, head_sha: &str) -> bool {
    filter_flag && head_sha.is_empty()
}

/// Read activity facts for the candidates whose facts are missing or older than
/// their `updated_at`: at most [`MAX_ACTIVITY_READS_PER_POLL`], never-read
/// first and then the longest-unchanged, concurrently.  A draft, a PR of the
/// operator's own and a closed PR cost nothing.  A read that fails or is over
/// budget leaves the previous facts in place; a PR whose read fails is skipped
/// for a growing number of polls (see [`ReadBackoff`]) so it cannot take a read
/// slot every poll and starve the others.
pub async fn read_activity_facts(client: &GithubClient, me: &str, caches: &mut QueueCaches) {
    /// One candidate due a read.  Sorts never-read first, then oldest stamp.
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct Due {
        read_at: Option<String>,
        updated_at: String,
        key: (String, u64),
        bot: bool,
    }
    caches.activity_polls += 1;
    let poll = caches.activity_polls;
    // Forget the back-off of a PR the searches no longer return.
    let candidates = &caches.candidates;
    caches
        .activity_backoff
        .retain(|key, _| candidates.contains_key(key));
    let backoff = &caches.activity_backoff;
    let mut due: Vec<Due> = caches
        .candidates
        .iter()
        .filter(|(_, c)| !c.draft && !c.closed_or_merged && c.author != me)
        .filter_map(|(key, c)| {
            let stamp = c.updated_at.clone()?;
            let backed_off = backoff
                .get(key)
                .is_some_and(|b| b.updated_at == stamp && b.retry_at > poll);
            (!backed_off && c.activity_updated_at.as_deref() != Some(stamp.as_str())).then(|| Due {
                read_at: c.activity_updated_at.clone(),
                updated_at: stamp,
                key: key.clone(),
                bot: c.is_bot,
            })
        })
        .collect();
    due.sort();
    due.truncate(MAX_ACTIVITY_READS_PER_POLL);

    let reads = due.into_iter().map(|d| {
        let client = client.clone();
        let me = me.to_owned();
        async move {
            let facts = fetch_activity(&client, &d.key.0, d.key.1, &me, d.bot).await;
            (d.key, d.updated_at, facts)
        }
    });
    for (key, stamp, facts) in futures::future::join_all(reads).await {
        let Some(facts) = facts else {
            let failures = caches
                .activity_backoff
                .get(&key)
                .filter(|b| b.updated_at == stamp)
                .map_or(0, |b| b.failures)
                + 1;
            let skip = (1u64 << (failures - 1).min(16)).min(MAX_READ_BACKOFF_POLLS);
            caches.activity_backoff.insert(
                key,
                ReadBackoff {
                    updated_at: stamp,
                    failures,
                    retry_at: poll + skip + 1,
                },
            );
            continue;
        };
        caches.activity_backoff.remove(&key);
        let Some(c) = caches.candidates.get_mut(&key) else {
            continue;
        };
        if facts.closed_or_merged {
            c.closed_or_merged = true;
        }
        if facts.is_draft {
            c.draft = true;
        }
        if c.head_ref.is_empty() {
            c.head_ref = facts.head_ref.clone();
        }
        c.activity = Some(facts);
        c.activity_updated_at = Some(stamp);
    }
}

/// Did this snapshot come from a fetch that worked? A client-init failure or
/// an unfetched queue carries an error, no time, or `stale`, and must never
/// make a decision stale.
pub fn snapshot_fetched(snap: &PrQueueSnapshot) -> bool {
    snap.error.is_none() && !snap.stale && snap.generated_at.is_some()
}

/// What the run loop publishes when the GitHub client cannot be built. No fetch
/// has ever succeeded, so it carries no `generated_at`: consumers read its empty
/// queue as "unknown", not "nothing waiting".
fn client_init_failed_snapshot(e: &anyhow::Error) -> PrQueueSnapshot {
    PrQueueSnapshot {
        error: Some(format!("GitHub client init failed: {e:#}")),
        stale: true,
        ..Default::default()
    }
}

// ── Run-loop wake ─────────────────────────────────────────────────────────────

/// Why the run loop woke, and therefore what it should do.
#[derive(Debug)]
pub enum Wake {
    /// Re-derive the whole queue from the three searches.  `reason` is the
    /// wake source, for logs.  `deferred` is a relay reconnect's own events —
    /// empty for every other source.  A reconnect reconciles first: the fetch
    /// this variant drives runs before `deferred` is applied, on the very
    /// next wake, so a reconnect's batch is never silently dropped.
    Full {
        reason: &'static str,
        deferred: Vec<RelayEvent>,
    },
    /// Apply this batch of relay events to the ledger, touching only the PRs
    /// they name.  Never issues a search request.
    Targeted(Vec<RelayEvent>),
}

/// Which PRs a publish should kick off detail prefetch for.
pub enum PrefetchScope<'a> {
    /// The top 3, skipping any whose per-PR cache is already fresh.  What a
    /// full refresh has always done.
    TopThree,
    /// Only PRs that were *not* in the previous snapshot's top 3 and are in
    /// this one's.  A targeted CI-glyph change that doesn't reorder the top 3
    /// therefore prefetches nothing.
    NewlyTopThree(&'a [PrQueueItem]),
}

/// Block until the queue should act, then drain the signal channels and report
/// what to do.
///
/// Two properties here are load-bearing and must not be "simplified":
///
/// 1. **`Some(_) = rx.recv()`, never `_ = rx.recv()`.** `recv()` on a closed
///    channel returns `Poll::Ready(None)` forever; the `_` pattern matches it,
///    so the branch would fire on every poll and spin the loop into a tight
///    hammering of the GitHub search API.  `Some(_)` doesn't match `None`,
///    which makes `tokio::select!` *disable* the branch instead.
///    Regression test: `select_does_not_hot_fire_when_refresh_sender_dropped`.
///
/// 2. **The post-select drain of *all* channels.** One logical change (e.g.
///    `perri.clear_current_pr`) can touch the dirty sentinel *and* send on
///    `refresh_tx`; without the drain that is two wakes and two full fetch
///    cycles for one change.  Regression test:
///    `coalesces_dirty_refresh_and_approvals_signals_into_one_wake`.
///
/// Relay signals are the one wake source that does **not** always mean "full
/// refresh": a batch of events becomes [`Wake::Targeted`], and only a
/// (re)connect — which the relay cannot describe as an event, because it
/// buffers nothing for an absent subscriber — becomes a `Wake::Full`.
pub async fn wait_for_wake(
    dirty_rx: &mut mpsc::UnboundedReceiver<()>,
    refresh_rx: &mut mpsc::UnboundedReceiver<()>,
    approvals_rx: &mut mpsc::UnboundedReceiver<()>,
    relay_rx: &mut mpsc::UnboundedReceiver<QueueSignal>,
    interval_secs: u64,
    targeted_enabled: bool,
) -> Wake {
    /// Which branch won, before any draining.
    ///
    /// Same size trade-off as `QueueSignal` itself: one short-lived stack value
    /// per wake, immediately destructured.  Boxing to flatten the variants would
    /// cost an allocation on a path that runs a few times a minute.
    #[allow(clippy::large_enum_variant)]
    enum First {
        Full(&'static str),
        Relay(QueueSignal),
    }

    let first = tokio::select! {
        _ = tokio::time::sleep(std::time::Duration::from_secs(interval_secs)) => First::Full("interval"),
        Some(_) = dirty_rx.recv() => {
            debug!("perri queue dirty-file signal");
            First::Full("dirty")
        }
        Some(_) = refresh_rx.recv() => {
            debug!("perri queue direct-push refresh signal (MCP)");
            First::Full("refresh")
        }
        Some(_) = approvals_rx.recv() => {
            debug!("perri queue approvals-file signal — re-fetching with new suppression");
            First::Full("approvals")
        }
        Some(signal) = relay_rx.recv() => First::Relay(signal),
    };

    // The non-relay channels are always drained together — one logical change
    // can touch several of them (see property 2 above).
    let drain_non_relay =
        |dirty_rx: &mut mpsc::UnboundedReceiver<()>,
         refresh_rx: &mut mpsc::UnboundedReceiver<()>,
         approvals_rx: &mut mpsc::UnboundedReceiver<()>| {
            while dirty_rx.try_recv().is_ok() {}
            while refresh_rx.try_recv().is_ok() {}
            while approvals_rx.try_recv().is_ok() {}
        };

    let signal = match first {
        First::Full(reason) => {
            drain_non_relay(dirty_rx, refresh_rx, approvals_rx);
            // `relay_rx` is deliberately **not** drained here.  A relay event
            // describes a change GitHub's search index may not have picked up
            // yet, so discarding it because an unrelated dirty-file refresh
            // happened first would lose news the fetch cannot recover.  It costs
            // at most one extra loop iteration.
            return Wake::Full {
                reason,
                deferred: Vec::new(),
            };
        }
        First::Relay(signal) => signal,
    };

    // Drain the relay channel into one batch so a burst of events for the same
    // PR collapses into a single update and a single publish.
    let mut events: Vec<RelayEvent> = Vec::new();
    let mut reconnected = false;
    let mut absorb = |signal: QueueSignal| match signal {
        QueueSignal::Reconnected => reconnected = true,
        QueueSignal::Event(ev) => events.push(ev),
    };
    absorb(signal);
    while let Ok(signal) = relay_rx.try_recv() {
        absorb(signal);
    }

    if !targeted_enabled {
        // Kill switch: behave exactly as the queue did before the targeted
        // engine existed — every relay signal is a full refresh.
        drain_non_relay(dirty_rx, refresh_rx, approvals_rx);
        let reason = if reconnected {
            "relay_reconnect"
        } else {
            "relay_event"
        };
        debug!("perri queue relay signal — full refresh ({reason}, targeted path disabled)");
        return Wake::Full {
            reason,
            deferred: Vec::new(),
        };
    }

    if reconnected {
        // The relay buffered nothing while we were away, so reconcile first —
        // but keep the batch: these events may describe changes the reconciling
        // fetch's searches are still too stale to see.
        debug!(
            events = events.len(),
            "perri queue relay reconnect — reconciling, then applying the batch"
        );
        return Wake::Full {
            reason: "relay_reconnect",
            deferred: events,
        };
    }

    debug!(
        events = events.len(),
        "perri queue relay events — targeted update"
    );
    Wake::Targeted(events)
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Returns `true` if the GitHub login belongs to a known bot that should be
/// routed into the `"dependabot"` bucket rather than the human-review buckets.
///
/// This is the **single source of truth** for bot identity — the `review-prs`
/// skill delegates to the daemon queue's `is_bot` field and does not maintain
/// its own dependabot-discovery query.
pub fn is_bot(author: &str) -> bool {
    matches!(author, "dependabot" | "dependabot[bot]" | "carefeed-ci")
}

/// Returns `true` if the item should be excluded from all buckets:
/// draft PRs and self-authored PRs.
///
/// **Note:** bot-authored PRs are no longer excluded here — they flow through
/// to the `"dependabot"` bucket.  Use `is_bot()` to identify them.
fn is_filtered(item: &SearchIssueItem, me: &str) -> bool {
    if item.draft.unwrap_or(false) {
        return true;
    }
    let author = item.user.as_ref().map(|u| u.login.as_str()).unwrap_or("");
    author == me
}

/// Extract `{owner}/{repo}` from `https://api.github.com/repos/{owner}/{repo}`.
fn repo_from_url(repository_url: &str) -> String {
    repository_url
        .trim_start_matches("https://api.github.com/repos/")
        .to_owned()
}

/// Parse an ISO-8601 UTC timestamp to Unix epoch seconds.
/// Returns 0 on parse failure (safe for comparison purposes).
fn parse_epoch(ts: &str) -> u64 {
    // Strip trailing Z or +00:00 and parse with chrono.
    let ts = ts.trim_end_matches('Z').trim_end_matches("+00:00");
    chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%S")
        .map(|dt| dt.and_utc().timestamp() as u64)
        .unwrap_or(0)
}

/// The bucket-3 grace window: has the PR author responded since we last
/// reviewed?
///
/// `true` only when both timestamps are present and the PR was updated **more
/// than 30 seconds** after our review was submitted.  The window exists so
/// submitting a review — which itself bumps `updated_at` — doesn't immediately
/// re-surface the PR as "the author responded".
///
/// This is the single definition of that rule; nothing recomputes it inline.
pub fn has_new_activity(review_submitted_at: Option<&str>, pr_updated_at: Option<&str>) -> bool {
    match (review_submitted_at, pr_updated_at) {
        (Some(rev_ts), Some(pr_ts)) => {
            let review_epoch = parse_epoch(rev_ts);
            let pr_epoch = parse_epoch(pr_ts);
            pr_epoch.saturating_sub(review_epoch) > 30
        }
        _ => false,
    }
}

/// Returns the cached `(state, submitted_at)` for `key` if the PR's
/// `updated_at` matches the last-seen value (i.e. the PR hasn't changed since
/// the previous cycle).  Returns `None` if a fresh API call is needed.
fn review_from_cache(
    key: &(String, u64),
    updated_at: Option<&str>,
    last_seen_updated: &HashMap<(String, u64), String>,
    review_state_cache: &HashMap<(String, u64), (String, Option<String>)>,
) -> Option<(String, Option<String>)> {
    if last_seen_updated.get(key).map(|s| s.as_str()) == updated_at {
        review_state_cache.get(key).cloned()
    } else {
        None
    }
}

// ── GitHub API calls ──────────────────────────────────────────────────────────

/// Fetch the authenticated user's login. Public so `nostromd` can resolve the
/// login for the review wake (`perri_review_wake`) with the same client.
pub async fn get_authenticated_user(client: &GithubClient) -> Result<String> {
    let resp = client
        .http
        .get(format!("{}/user", api_base()))
        .headers(base_headers(client))
        .send()
        .await
        .context("github /user request")?;
    resp.error_for_status_ref()
        .context("github /user non-2xx")?;
    let user: AuthenticatedUser = resp.json().await.context("parsing /user response")?;
    Ok(user.login)
}

/// Search GitHub issues/PRs.  Uses ETags to avoid re-processing on 304.
async fn search_issues(
    client: &GithubClient,
    query: &str,
    etags: &mut HashMap<String, String>,
    item_cache: &mut HashMap<String, Vec<SearchIssueItem>>,
) -> Result<Vec<SearchIssueItem>> {
    Ok(search_page(client, query, 1, false, etags, item_cache)
        .await?
        .0)
}

/// One page of a search. `sorted` asks for the most recently updated first.
///
/// The `Option` is the answer's `total_count` (the page's length when GitHub
/// sent none); `None` on a 304, which carries no body. Page 1 is cached under
/// the bare query, later pages under the query plus the page number.
async fn search_page(
    client: &GithubClient,
    query: &str,
    page: u32,
    sorted: bool,
    etags: &mut HashMap<String, String>,
    item_cache: &mut HashMap<String, Vec<SearchIssueItem>>,
) -> Result<(Vec<SearchIssueItem>, Option<u64>)> {
    let mut url = format!(
        "{}/search/issues?q={}&per_page=100",
        api_base(),
        urlencoding::encode(query)
    );
    if sorted {
        url.push_str("&sort=updated&order=desc");
    }
    if page > 1 {
        url.push_str(&format!("&page={page}"));
    }
    let key = if page > 1 {
        format!("{query}&page={page}")
    } else {
        query.to_owned()
    };

    let mut headers = base_headers(client);
    if let Some(etag) = etags.get(&key) {
        headers.insert(IF_NONE_MATCH, etag.parse().unwrap());
    }

    let resp = client
        .http
        .get(&url)
        .headers(headers)
        .send()
        .await
        .context("github search request")?;

    if let Some(etag) = resp.headers().get("etag").and_then(|v| v.to_str().ok()) {
        etags.insert(key.clone(), etag.to_owned());
    }

    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        debug!("github search 304 for query: {query}");
        return Ok((item_cache.get(&key).cloned().unwrap_or_default(), None));
    }

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(SearchHttpStatus { status, body }.into());
    }

    let search: SearchResponse = resp
        .json()
        .await
        .context("parsing github search response")?;
    let total = search.total_count.unwrap_or(search.items.len() as u64);
    let items = search.items;
    item_cache.insert(key, items.clone());
    Ok((items, Some(total)))
}

/// Why a search failed, as the closed reason the fact carries.
fn search_failure(e: &anyhow::Error) -> ReadFailure {
    if let Some(status) = e.downcast_ref::<SearchHttpStatus>() {
        failure_for_status(status.status.as_u16())
    } else if e.chain().any(|c| c.is::<reqwest::Error>()) {
        ReadFailure::Transport
    } else {
        ReadFailure::Unparseable
    }
}

/// The rule path's candidates: the approved search, most recently updated
/// first, plus one further page when GitHub reports more matches than the
/// first page held. Non-fatal: on error it logs a closed reason and returns the
/// last successful pages (empty if there never were any), so verdicts already
/// derived from them stay in force. The `bool` is whether the search succeeded.
/// Whether results are still unread is recorded in the fact (`truncated`).
async fn fetch_approved(
    client: &GithubClient,
    query: &str,
    etags: &mut HashMap<String, String>,
    item_cache: &mut HashMap<String, Vec<SearchIssueItem>>,
    rules: &mut ReviewRulesCache,
) -> (Vec<SearchIssueItem>, bool) {
    let result: Result<(Vec<SearchIssueItem>, u64)> = async {
        let (mut items, total) = search_page(client, query, 1, true, etags, item_cache).await?;
        let total = total.unwrap_or_else(|| rules.approved_total());
        if total > items.len() as u64 {
            items.extend(
                search_page(client, query, 2, true, etags, item_cache)
                    .await?
                    .0,
            );
        }
        Ok((items, total))
    }
    .await;
    match result {
        Ok((items, total)) => {
            rules.set_approved_search(None);
            rules.note_approved_truncation(total, items.len());
            (items, true)
        }
        Err(e) => {
            let failure = search_failure(&e);
            warn!(
                ?failure,
                "perri queue: approved search failed — rule path keeps its cached verdicts"
            );
            rules.set_approved_search(Some(failure));
            let mut cached = item_cache.get(query).cloned().unwrap_or_default();
            cached.extend(
                item_cache
                    .get(&format!("{query}&page=2"))
                    .cloned()
                    .unwrap_or_default(),
            );
            (cached, false)
        }
    }
}

/// What evaluating one candidate over the network concluded.
struct RuleEval {
    rule_review: bool,
    head_sha: String,
    /// `(ci_state, actions_failed)`, read only when the PR is to be listed;
    /// only the first is used.
    ci: Option<(CiState, bool)>,
    /// The rules and membership entries this verdict was judged from.
    sources: SourceStamp,
}

/// Why a candidate got no verdict this poll.
enum Unsettled {
    /// A per-poll cap, the hourly ceiling, a rate-limit pause or a source not
    /// yet read: nothing is wrong, the candidate waits for its turn.
    Deferred,
    /// One of the candidate's own reads failed: retried after a back-off.
    ReadFailed,
    /// A fallback verdict wanted to delist a listed PR and was suppressed. The
    /// kept verdict is stored against the PR's current `updated_at` and these
    /// sources, so it is not read again until one of them changes.
    Held(SourceStamp),
}

/// Every review on a PR, as the rule evaluator needs it. Shares the
/// `/reviews` ETag and body cache with `get_our_last_review`, but a failed read
/// is an error: the cached body of an earlier answer is never judged.
async fn get_review_facts(
    client: &GithubClient,
    repo: &str,
    number: u64,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> Result<Vec<ReviewFact>, ReadFailure> {
    let url = format!(
        "{}/repos/{repo}/pulls/{number}/reviews?per_page=100",
        api_base()
    );
    let body = current_get(client, &url, "reviews", etags, body_cache).await?;
    let reviews: Vec<ReviewItem> =
        serde_json::from_str(&body).map_err(|_| ReadFailure::Unparseable)?;
    Ok(reviews
        .into_iter()
        .filter_map(|r| {
            let user = r.user?;
            Some(ReviewFact {
                is_bot: user.kind.as_deref() == Some("Bot"),
                login: user.login,
                state: r.state,
                commit_sha: r.commit_id.unwrap_or_default(),
            })
        })
        .collect())
}

/// Evaluate one approved PR against its repo's rules, reading only what the
/// caches don't hold and the budget allows. `Err` means no verdict this poll;
/// see [`Unsettled`].
async fn evaluate_rule_candidate(
    client: &GithubClient,
    me: &str,
    caches: &mut QueueCaches,
    repo: &str,
    number: u64,
    was_listed: bool,
    now: u64,
) -> Result<RuleEval, Unsettled> {
    let etags = Arc::clone(&caches.endpoint_etags);
    let bodies = Arc::clone(&caches.endpoint_body_cache);
    let not_listed = |head_sha: String, sources: SourceStamp| {
        Ok(RuleEval {
            rule_review: false,
            head_sha,
            ci: None,
            sources,
        })
    };
    let read_failed = |caches: &mut QueueCaches, failure: ReadFailure| {
        caches
            .review_rules
            .note_read(Source::Reviews, Some(failure));
        Err(Unsettled::ReadFailed)
    };

    if !caches.review_rules.try_start_eval(now) {
        return Err(Unsettled::Deferred);
    }
    let sha = match get_pr_head_sha_current(client, repo, number, &etags, &bodies).await {
        Ok(GetPrHeadResult::Open(sha)) => sha,
        // Closed or merged while the search index still lists it.
        Ok(GetPrHeadResult::Terminal) => return not_listed(String::new(), SourceStamp::default()),
        Err(failure) => return read_failed(caches, failure),
    };
    let base = cached_base_ref(&bodies, repo, number);
    if base.is_empty() {
        return read_failed(caches, ReadFailure::Unparseable);
    }
    let owner = repo.split('/').next().unwrap_or_default();

    let mut use_fallback = false;
    let rule_set = match caches
        .review_rules
        .rules_for(client, repo, &base, now)
        .await
    {
        RulesLookup::Known(rules) if rules.team_rules.is_empty() => {
            let sources = caches.review_rules.stamp(repo, &base, std::iter::empty());
            return not_listed(sha, sources);
        }
        RulesLookup::Known(rules) => Some(rules),
        RulesLookup::Unreadable => {
            use_fallback = true;
            None
        }
        RulesLookup::Unknown => return Err(Unsettled::Deferred),
    };

    let me_lower = me.to_ascii_lowercase();
    let mut members_by_team = HashMap::new();
    let team_ids: Vec<u64> = rule_set
        .as_ref()
        .map(|r| r.team_rules.iter().map(|t| t.team_id).collect())
        .unwrap_or_default();
    if let Some(rules) = &rule_set {
        for rule in &rules.team_rules {
            if members_by_team.contains_key(&rule.team_id) {
                continue;
            }
            match caches
                .review_rules
                .members_for(client, owner, rule.team_id, now)
                .await
            {
                MembersLookup::Known(members) => {
                    members_by_team.insert(rule.team_id, members);
                }
                MembersLookup::Unreadable => use_fallback = true,
                MembersLookup::Unknown => return Err(Unsettled::Deferred),
            }
        }
        // He can't satisfy a rule for a team he is not in: no review read.
        if !use_fallback && !members_by_team.values().any(|m| m.contains(&me_lower)) {
            let sources = caches
                .review_rules
                .stamp(repo, &base, team_ids.iter().copied());
            return not_listed(sha, sources);
        }
    }

    if !caches.review_rules.try_core_reads(now, 1) {
        return Err(Unsettled::Deferred);
    }
    let facts = match get_review_facts(client, repo, number, &etags, &bodies).await {
        Ok(facts) => facts,
        Err(failure) => return read_failed(caches, failure),
    };
    caches.review_rules.note_read(Source::Reviews, None);
    let sources = caches
        .review_rules
        .stamp(repo, &base, team_ids.iter().copied());
    let rule_review = match (&rule_set, use_fallback) {
        (Some(rules), false) => evaluate(rules, &members_by_team, &facts, &sha, me).lists(),
        _ => fallback_verdict(&facts),
    };
    if !rule_review {
        // A fallback verdict is a guess made without the rules or the team: it
        // may add a PR but never removes one that was listed. Unsettled, like a
        // cap: the PR stays listed on its previous verdict.
        if use_fallback && was_listed {
            return Err(Unsettled::Held(sources));
        }
        return not_listed(sha, sources);
    }

    // CI for a PR we are about to list: `ci_state_for_sha` reads check-runs and
    // the legacy commit status — two requests unless a terminal result is cached.
    let cached = caches
        .ci_state_cache
        .lock()
        .unwrap()
        .get(&sha)
        .is_some_and(|(s, _)| *s != CiState::Pending && *s != CiState::Unknown);
    if !cached && !caches.review_rules.try_core_reads(now, 2) {
        return Err(Unsettled::Deferred);
    }
    let ci = ci_state_for_sha(
        client,
        repo,
        number,
        &sha,
        &caches.head_sha_cache,
        &caches.ci_state_cache,
        &caches.endpoint_etags,
        &caches.endpoint_body_cache,
    )
    .await;
    Ok(RuleEval {
        rule_review: true,
        head_sha: sha,
        ci: Some(ci),
        sources,
    })
}

/// Put a rule-path PR in the ledger, with the same CI facts buckets 1 & 2 record.
fn record_rule_candidate(
    caches: &mut QueueCaches,
    item: &SearchIssueItem,
    repo: &str,
    head_sha: &str,
    ci: (CiState, bool),
    known_urls: &mut HashSet<String>,
) {
    let head_ref = cached_head_ref(&caches.endpoint_body_cache, repo, item.number);
    let changed_lines = cached_changed_lines(&caches.endpoint_body_cache, repo, item.number);
    let c = Candidate::upsert(
        &mut caches.candidates,
        &mut caches.next_seq,
        repo.to_owned(),
        item,
    );
    c.rule_review = true;
    c.ci_state = ci.0;
    // The rule path only evaluates open PRs, and a failing run no longer drops
    // a row: it places it in `ci_not_ready`.
    c.closed_or_merged = false;
    c.head_sha = head_sha.to_owned();
    c.head_ref = head_ref;
    c.changed_lines = changed_lines;
    known_urls.insert(c.url.clone());
}

/// The rule pass: settle every approved PR the other buckets did not record.
///
/// A cached verdict is reused (zero requests) while the PR's `updated_at` is
/// unchanged and every rules / membership entry it was judged from still has
/// the version it saw. Those entries are refreshed on their own clock first
/// (one conditional read each when due; a 304 invalidates nothing). The
/// rest are evaluated over the network, previously listed PRs first, then
/// those never evaluated, then the most recently updated, up to the per-poll
/// caps. A previously listed PR whose re-evaluation can't settle (a cap, the
/// ceiling, a failed read) stays listed on its stale verdict until a new one
/// replaces it; whatever is left unsettled is counted as deferred.
async fn run_rule_pass(
    client: &GithubClient,
    me: &str,
    caches: &mut QueueCaches,
    approved: &[SearchIssueItem],
    approved_ok: bool,
    known_urls: &mut HashSet<String>,
) {
    let now = unix_now_secs();
    if approved_ok {
        let returned: HashSet<(String, u64)> = approved
            .iter()
            .map(|i| (repo_from_url(&i.repository_url), i.number))
            .collect();
        caches.rule_verdicts.retain(|k, _| returned.contains(k));
        caches
            .review_rules
            .retain_read_failures(|k| returned.contains(k));
    }

    let mut live: Vec<(&SearchIssueItem, String)> = Vec::new();
    for item in approved {
        if is_filtered(item, me) {
            continue;
        }
        let repo = repo_from_url(&item.repository_url);
        if caches.candidates.contains_key(&(repo.clone(), item.number)) {
            continue;
        }
        live.push((item, repo));
    }

    // Refresh the sources live verdicts lean on that are due: a conditional
    // read each, at most the per-poll caps' worth.
    let mut due_rules: BTreeSet<(String, String)> = BTreeSet::new();
    let mut due_teams: BTreeSet<(String, u64)> = BTreeSet::new();
    for (item, repo) in &live {
        let Some(v) = caches.rule_verdicts.get(&(repo.clone(), item.number)) else {
            continue;
        };
        if let Some(((r, b), _)) = &v.sources.rules {
            if caches.review_rules.rules_due(r, b, now) {
                due_rules.insert((r.clone(), b.clone()));
            }
        }
        let owner = repo.split('/').next().unwrap_or_default();
        for (team, _) in &v.sources.teams {
            if caches.review_rules.members_due(*team, now) {
                due_teams.insert((owner.to_owned(), *team));
            }
        }
    }
    for (repo, base) in &due_rules {
        caches.review_rules.rules_for(client, repo, base, now).await;
    }
    for (owner, team) in &due_teams {
        caches
            .review_rules
            .members_for(client, owner, *team, now)
            .await;
    }

    let mut cached_hits: Vec<(&SearchIssueItem, String, CachedVerdict)> = Vec::new();
    let mut to_eval: Vec<(&SearchIssueItem, String, Option<CachedVerdict>)> = Vec::new();
    for (item, repo) in live {
        match caches.rule_verdicts.get(&(repo.clone(), item.number)) {
            Some(v)
                if v.updated_at == item.updated_at
                    && caches.review_rules.stamp_is_current(&v.sources) =>
            {
                cached_hits.push((item, repo, v.clone()))
            }
            other => to_eval.push((item, repo, other.cloned())),
        }
    }

    for (item, repo, verdict) in cached_hits {
        if !verdict.rule_review {
            continue;
        }
        let ci = ci_state_for_sha(
            client,
            &repo,
            item.number,
            &verdict.head_sha,
            &caches.head_sha_cache,
            &caches.ci_state_cache,
            &caches.endpoint_etags,
            &caches.endpoint_body_cache,
        )
        .await;
        record_rule_candidate(caches, item, &repo, &verdict.head_sha, ci, known_urls);
    }

    // Previously listed first (they must not drop out behind a backlog), then
    // never evaluated, then the newest `updated_at`.
    let was_listed = |v: &Option<CachedVerdict>| v.as_ref().is_some_and(|v| v.rule_review);
    to_eval.sort_by(|a, b| {
        was_listed(&b.2)
            .cmp(&was_listed(&a.2))
            .then_with(|| a.2.is_some().cmp(&b.2.is_some()))
            .then_with(|| b.0.updated_at.cmp(&a.0.updated_at))
    });
    let mut settled = 0usize;
    for (item, repo, prev) in &to_eval {
        let key = (repo.clone(), item.number);
        let outcome = if caches.review_rules.read_blocked(&key, now) {
            Err(Unsettled::Deferred)
        } else {
            evaluate_rule_candidate(client, me, caches, repo, item.number, was_listed(prev), now)
                .await
        };
        match outcome {
            Ok(eval) => {
                settled += 1;
                caches.review_rules.clear_read_failure(&key);
                caches.rule_verdicts.insert(
                    key,
                    CachedVerdict {
                        updated_at: item.updated_at.clone(),
                        sources: eval.sources,
                        head_sha: eval.head_sha.clone(),
                        rule_review: eval.rule_review,
                        stale: false,
                    },
                );
                if let (true, Some(ci)) = (eval.rule_review, eval.ci) {
                    record_rule_candidate(caches, item, repo, &eval.head_sha, ci, known_urls);
                }
            }
            Err(why) => {
                if matches!(why, Unsettled::ReadFailed) {
                    caches.review_rules.note_read_failure(key.clone(), now);
                }
                let held = match why {
                    Unsettled::Held(sources) => Some(sources),
                    _ => None,
                };
                // When unsure, show it: a PR that was listed stays listed on
                // its previous verdict until a new one replaces it.
                if let Some(prev) = prev {
                    let mut kept = prev.clone();
                    kept.stale = true;
                    if let Some(sources) = held {
                        // Not evaluated again until `updated_at` or a source
                        // version changes. Counted in `deferred` only for this
                        // poll, the one that evaluated it.
                        kept.updated_at = item.updated_at.clone();
                        kept.sources = sources;
                    }
                    if kept.rule_review {
                        let ci = caches
                            .ci_state_cache
                            .lock()
                            .unwrap()
                            .get(&kept.head_sha)
                            .copied()
                            .unwrap_or((CiState::Unknown, false));
                        record_rule_candidate(caches, item, repo, &kept.head_sha, ci, known_urls);
                    }
                    caches.rule_verdicts.insert(key, kept);
                }
            }
        }
    }
    let deferred = to_eval.len() - settled;
    caches.review_rules.note_deferred(deferred as u32);
    debug!(
        evaluated = settled,
        deferred, "perri queue: review rule pass"
    );
}

/// Returns the state and submitted_at of our most recent review on a PR.
/// Returns `None` if we have no reviews or the API call fails.
/// Uses ETag caching so repeated calls for an unchanged PR cost zero rate-limit budget.
async fn get_our_last_review(
    client: &GithubClient,
    repo: &str,
    number: u64,
    me: &str,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> Option<(String, Option<String>)> {
    // `per_page=100` matters for parity, not just for long PRs: without it
    // GitHub returns the *oldest 30* reviews, so on a PR with more than 30 the
    // full fetch would pick a superseded review while the GraphQL probe
    // (`reviews(last: 100)`) picks the current one — the two paths would
    // disagree and this one would be wrong.
    let url = format!(
        "{}/repos/{repo}/pulls/{number}/reviews?per_page=100",
        api_base()
    );
    let body = etag_get(client, &url, etags, body_cache).await?;
    let reviews: Vec<ReviewItem> = serde_json::from_str(&body).ok()?;
    // Find our last review (last in the list wins).
    reviews
        .into_iter()
        .rfind(|r| r.user.as_ref().map(|u| u.login.as_str()) == Some(me))
        .map(|r| (r.state, r.submitted_at))
}

/// Fetch the check-runs for the PR head SHA and return:
///   - the display `CiState` (rollup over ALL runs, D1)
///   - whether a GitHub Actions run has `conclusion == "failure"` (the
///     filter bool — identical semantics to the old check-suites filter, D2)
///   - the resolved HEAD SHA (empty string on failure to resolve)
///
/// Results are cached by HEAD SHA so successive cycles skip the API call when
/// the PR hasn't received a new push.  Mutex guards are never held across
/// `.await` points.
pub async fn ci_state_cached(
    client: &GithubClient,
    repo: &str,
    number: u64,
    head_sha_cache: &Arc<Mutex<HashMap<(String, u64), String>>>,
    ci_state_cache: &Arc<Mutex<HashMap<String, (CiState, bool)>>>,
    endpoint_etags: &Arc<Mutex<HashMap<String, String>>>,
    endpoint_body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> (CiState, bool, String) {
    let sha = match get_pr_head_sha(client, repo, number, endpoint_etags, endpoint_body_cache).await
    {
        Some(GetPrHeadResult::Open(s)) => s,
        // Terminal (closed/merged): treat as a hard drop — same as Actions failure.
        Some(GetPrHeadResult::Terminal) => {
            debug!(%repo, number, "pr is closed/merged — dropping from queue");
            return (CiState::Unknown, true, String::new());
        }
        None => return (CiState::Unknown, false, String::new()),
    };

    let (state, failed) = ci_state_for_sha(
        client,
        repo,
        number,
        &sha,
        head_sha_cache,
        ci_state_cache,
        endpoint_etags,
        endpoint_body_cache,
    )
    .await;
    (state, failed, sha)
}

/// The half of [`ci_state_cached`] that runs once the HEAD SHA is already
/// known — from a relay event, a targeted probe, or the `/pulls/{n}` read
/// [`ci_state_cached`] itself performs.
///
/// Records `sha` in `head_sha_cache`, serves a cached terminal result if one
/// exists for that SHA, and otherwise calls `fetch_check_runs_state` exactly
/// once.  Issues **no** `/pulls/{number}` request — that is the caller's job.
///
/// Only terminal states (Success, Failure) are served from cache; Pending and
/// Unknown are transitional and re-fetch each cycle so completing checks are
/// detected.
#[allow(clippy::too_many_arguments)]
pub async fn ci_state_for_sha(
    client: &GithubClient,
    repo: &str,
    number: u64,
    sha: &str,
    head_sha_cache: &Arc<Mutex<HashMap<(String, u64), String>>>,
    ci_state_cache: &Arc<Mutex<HashMap<String, (CiState, bool)>>>,
    endpoint_etags: &Arc<Mutex<HashMap<String, String>>>,
    endpoint_body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> (CiState, bool) {
    // Record current head SHA (brief lock, no await).
    head_sha_cache
        .lock()
        .unwrap()
        .insert((repo.to_owned(), number), sha.to_owned());

    // Return cached result if the SHA hasn't changed since last cycle.
    {
        let lock = ci_state_cache.lock().unwrap();
        if let Some(&(state, failed)) = lock.get(sha) {
            if state != CiState::Pending && state != CiState::Unknown {
                debug!(%repo, number, "ci_state cache hit (sha unchanged)");
                return (state, failed);
            }
        }
    }

    // Cache miss — fetch check-runs. A failed read (`None`) establishes no
    // verdict, so it must not be cached: caching it would let a transient
    // transport hiccup calcify into a stale `Unknown` for every future cycle
    // that hits this SHA, instead of just retrying next time.
    match fetch_check_runs_state(client, repo, sha, endpoint_etags, endpoint_body_cache).await {
        Some(result) => {
            ci_state_cache
                .lock()
                .unwrap()
                .insert(sha.to_owned(), result);
            result
        }
        None => (CiState::Unknown, false),
    }
}

/// Fetch and parse check-runs for a known HEAD SHA.
///
/// Returns `None` when the read itself failed — a transport error, a non-2xx,
/// or an unparseable body — and `Some((display_state, actions_failure_filter))`
/// when it succeeded, which includes the "nothing configured on this SHA"
/// case (`Some((CiState::Unknown, false))`, from an empty `check_runs` array).
/// The distinction matters to callers: a failed read established no verdict
/// and must not be treated the same as a SHA GitHub has genuinely never run
/// anything on.
///
/// - `display_state` — rolled-up `CiState` over all check-runs (D1)
/// - `actions_failure_filter` — `true` iff a GitHub Actions run has
///   `conclusion == "failure"` (the old check-suites filter semantics, D2)
///   **or** a legacy commit status is `failure`/`error` (RWX and other
///   external CI report there, not as check runs)
pub(crate) async fn fetch_check_runs_state(
    client: &GithubClient,
    repo: &str,
    sha: &str,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> Option<(CiState, bool)> {
    let url = format!(
        "{}/repos/{repo}/commits/{sha}/check-runs?per_page=100",
        api_base()
    );
    let body = etag_get(client, &url, etags, body_cache).await?;

    let resp: CheckRunsResponse = serde_json::from_str(&body).ok()?;

    // Legacy commit statuses (e.g. "RWX: CI") are invisible to check-runs. A
    // failed read here is non-fatal: we simply have no extra evidence.
    let status_url = format!("{}/repos/{repo}/commits/{sha}/status", api_base());
    let status_states = match etag_get(client, &status_url, etags, body_cache).await {
        Some(b) => commit_status_states(&b),
        None => Vec::new(),
    };

    let run_states: Vec<CiState> = resp
        .check_runs
        .iter()
        .map(|r| CiState::from_check(r.status.as_deref(), r.conclusion.as_deref()))
        .collect();

    let display_state = CiState::rollup(
        run_states
            .iter()
            .copied()
            .chain(status_states.iter().copied()),
    );

    // A failed GitHub Actions run, or any failed/errored commit status, drops
    // the PR from the queue.
    let actions_failure = resp.check_runs.iter().any(|r| {
        r.app.as_ref().and_then(|a| a.slug.as_deref()) == Some("github-actions")
            && CiState::from_check(r.status.as_deref(), r.conclusion.as_deref()) == CiState::Failure
    }) || status_states.contains(&CiState::Failure);

    Some((display_state, actions_failure))
}

/// Thin wrapper kept for backwards-compatibility with `tests/ci_failure_cache.rs`.
///
/// The test imports this function directly; rather than update the test we keep
/// this public function that delegates to `ci_state_cached` and returns only
/// the filter bool.  The `ci_state_cache` parameter mirrors the new internal
/// type — callers in the test create a fresh cache of the new type.
pub async fn ci_has_failure_cached(
    client: &GithubClient,
    repo: &str,
    number: u64,
    head_sha_cache: &Arc<Mutex<HashMap<(String, u64), String>>>,
    ci_state_cache: &Arc<Mutex<HashMap<String, (CiState, bool)>>>,
    endpoint_etags: &Arc<Mutex<HashMap<String, String>>>,
    endpoint_body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> bool {
    ci_state_cached(
        client,
        repo,
        number,
        head_sha_cache,
        ci_state_cache,
        endpoint_etags,
        endpoint_body_cache,
    )
    .await
    .1 // .1 is the actions-failure filter bool (index unchanged in the new 3-tuple)
}

/// Fetch the check-suites result for a known HEAD SHA.
///
/// Extracted from the old `ci_has_failure` body so it can be reused by both
/// the cached path and tests.  Uses ETag caching so a 304 on an unchanged SHA
/// consumes zero rate-limit budget.
pub async fn fetch_check_suites_failure(
    client: &GithubClient,
    repo: &str,
    sha: &str,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> bool {
    let url = format!("{}/repos/{repo}/commits/{sha}/check-suites", api_base());
    let body = match etag_get(client, &url, etags, body_cache).await {
        Some(b) => b,
        None => return false,
    };

    let suites: CheckSuitesResponse = match serde_json::from_str(&body) {
        Ok(s) => s,
        Err(_) => return false,
    };

    suites.check_suites.iter().any(|s| {
        s.app.as_ref().map(|a| a.name.as_str()) == Some("GitHub Actions")
            && s.conclusion.as_deref() == Some("failure")
    })
}

/// The PR's head branch, read from the `/pulls/{n}` body `get_pr_head_sha`
/// already cached. Issues no request; empty when that read never succeeded.
fn cached_head_ref(
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
    repo: &str,
    number: u64,
) -> String {
    #[derive(Deserialize)]
    struct Head {
        #[serde(rename = "ref", default)]
        head_ref: String,
    }
    #[derive(Deserialize)]
    struct Pr {
        head: Head,
    }
    let url = format!("{}/repos/{repo}/pulls/{number}", api_base());
    let key = format!("{GITHUB_JSON_ACCEPT}|{url}");
    let body = body_cache.lock().unwrap().get(&key).cloned();
    body.and_then(|b| serde_json::from_str::<Pr>(&b).ok())
        .map(|p| p.head.head_ref)
        .unwrap_or_default()
}

/// The PR's base branch, read from the `/pulls/{n}` body `get_pr_head_sha`
/// already cached. Issues no request; empty when that read never succeeded.
fn cached_base_ref(
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
    repo: &str,
    number: u64,
) -> String {
    #[derive(Deserialize)]
    struct Base {
        #[serde(rename = "ref", default)]
        base_ref: String,
    }
    #[derive(Deserialize)]
    struct Pr {
        base: Option<Base>,
    }
    let url = format!("{}/repos/{repo}/pulls/{number}", api_base());
    let key = format!("{GITHUB_JSON_ACCEPT}|{url}");
    let body = body_cache.lock().unwrap().get(&key).cloned();
    body.and_then(|b| serde_json::from_str::<Pr>(&b).ok())
        .and_then(|p| p.base)
        .map(|b| b.base_ref)
        .unwrap_or_default()
}

/// Lines added plus deleted, from the `/pulls/{n}` body `get_pr_head_sha`
/// already cached. Issues no request (the queue's request counts do not
/// change); `None` when that read never succeeded or GitHub omitted the counts.
fn cached_changed_lines(
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
    repo: &str,
    number: u64,
) -> Option<u64> {
    #[derive(Deserialize)]
    struct Lines {
        additions: Option<u64>,
        deletions: Option<u64>,
    }
    let url = format!("{}/repos/{repo}/pulls/{number}", api_base());
    let key = format!("{GITHUB_JSON_ACCEPT}|{url}");
    let body = body_cache.lock().unwrap().get(&key).cloned()?;
    let lines: Lines = serde_json::from_str(&body).ok()?;
    Some(lines.additions? + lines.deletions?)
}

async fn get_pr_head_sha(
    client: &GithubClient,
    repo: &str,
    number: u64,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> Option<GetPrHeadResult> {
    let url = format!("{}/repos/{repo}/pulls/{number}", api_base());
    let body = etag_get(client, &url, etags, body_cache).await?;
    parse_pr_head(&body)
}

/// [`get_pr_head_sha`] for the rule path: a failed read is an error rather
/// than the last cached body (see [`current_get`]).
async fn get_pr_head_sha_current(
    client: &GithubClient,
    repo: &str,
    number: u64,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> Result<GetPrHeadResult, ReadFailure> {
    let url = format!("{}/repos/{repo}/pulls/{number}", api_base());
    let body = current_get(client, &url, "pulls", etags, body_cache).await?;
    parse_pr_head(&body).ok_or(ReadFailure::Unparseable)
}

fn parse_pr_head(body: &str) -> Option<GetPrHeadResult> {
    let pr: PrDetail = serde_json::from_str(body).ok()?;
    // Drop the item if the PR is already closed or merged — independent of
    // the GitHub search index, which can lag by a cycle after a merge.
    let is_terminal = pr.state.as_deref() == Some("closed")
        || pr.merged_at.as_deref().is_some_and(|s| !s.is_empty());
    if is_terminal {
        Some(GetPrHeadResult::Terminal)
    } else {
        Some(GetPrHeadResult::Open(pr.head.sha))
    }
}

/// Conditional GET helper.
///
/// Sends an `If-None-Match` header if we have a cached ETag for the URL.
/// On 304 Not Modified, returns the cached body (free: does not consume GitHub
/// rate-limit budget).  On 200+, stores the new ETag and body and returns the
/// body.  On network error or non-success non-304 status, returns `None`.
///
/// Bodies are stored as raw strings; callers deserialise with `serde_json::from_str`.
///
/// Callers that need to know *how* the body was obtained — specifically,
/// whether it is the endpoint's current answer or the last cached one served
/// after a failure — must use [`etag_get_as`] and read
/// [`FetchedBody::freshness`]. This wrapper deliberately collapses that
/// distinction, and is only appropriate where a slightly old body is
/// indistinguishable from a current one *to the caller's own output*.
///
/// The Mutex guards are never held across `.await` points.
pub(crate) async fn etag_get(
    client: &GithubClient,
    url: &str,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> Option<String> {
    etag_get_as(client, url, GITHUB_JSON_ACCEPT, etags, body_cache)
        .await
        // `etag_get_as` builds a description of exactly what went wrong — the
        // status and the response body — and its own doc comment calls that
        // the point of the function. Dropping it with a bare `.ok()` threw
        // that away at no gain: the caller sees `None` either way, but nobody
        // could tell a 404 from a DNS failure from a malformed `Accept`.
        .map_err(|e| debug!("{e}"))
        .ok()
        .map(|fetched| fetched.body)
}

/// How the body [`etag_get_as`] returned was actually obtained.
///
/// Only one of these three means "this is what the endpoint is serving right
/// now". A caller that publishes freshness metadata of its own — a
/// `stale` flag, a `generated_at` timestamp — has to be able to tell them
/// apart, because a body that is *usable* is not the same as a body that is
/// *current*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyFreshness {
    /// A 2xx. This body is the endpoint's current answer.
    Fresh,
    /// A 304 Not Modified against a cached ETag. The endpoint answered, and
    /// its answer was "unchanged" — as current as `Fresh`, and free.
    NotModified,
    /// A non-2xx, served from the body cache anyway. The body is the last
    /// known-good one; the status is why it could not be refreshed.
    CachedAfterFailure(reqwest::StatusCode),
}

impl BodyFreshness {
    /// `Some(reason)` when this body is *not* evidence that the endpoint is
    /// healthy, phrased for an operator-visible error field.
    ///
    /// The reason names the status deliberately. A 500 or a secondary rate
    /// limit clears itself on the next poll and barely deserves attention; a
    /// 401 (expired token), 403 (lost SAML grant) or 404 (renamed repo) will
    /// keep failing until a human does something, and the status is the only
    /// thing that distinguishes them.
    pub(crate) fn degraded_reason(self, what: &str) -> Option<String> {
        match self {
            Self::Fresh | Self::NotModified => None,
            Self::CachedAfterFailure(status) => Some(format!(
                "{what} could not be refreshed: GitHub answered {status}; \
                 showing the last response that succeeded"
            )),
        }
    }
}

/// A body from [`etag_get_as`], with the provenance the caller needs to
/// describe it honestly.
pub(crate) struct FetchedBody {
    pub(crate) body: String,
    pub(crate) freshness: BodyFreshness,
}

/// The `Accept` every plain GitHub JSON read uses.
pub(crate) const GITHUB_JSON_ACCEPT: &str = "application/vnd.github+json";

/// The `Accept` that turns `/pulls/{n}` into a raw unified diff rather than
/// the PR's JSON metadata. Two different representations of one URL, which is
/// exactly why [`etag_get_as`] keys its caches on `(accept, url)` and not on
/// the URL alone.
pub(crate) const GITHUB_DIFF_ACCEPT: &str = "application/vnd.github.diff";

/// Conditional GET with an explicit `Accept`, returning the body or a
/// description of why there isn't one.
///
/// Same caching semantics as [`etag_get`] — a 304 or a transient non-2xx both
/// serve the last good cached body, so one bad poll never blanks an endpoint
/// that already has good data — but the failure carries the status and
/// response body, so a caller whose whole fetch depends on this response (the
/// PR diff) can surface a real error instead of silently contributing nothing.
///
/// The returned [`FetchedBody`] says which of those three happened. Serving a
/// cached body after a failure is the right call for the *content* — the
/// alternative is blanking a review mid-cycle — but it is emphatically not a
/// successful fetch, and a caller that stamps its output "current" on the
/// strength of an `Ok` here is publishing a stale body as a fresh one.
///
/// Cache keys are `"{accept}|{url}"`, not the bare URL: `/repos/o/r/pulls/N`
/// serves the PR's JSON *and* its raw diff depending only on `Accept`, and
/// keying on the URL alone would let one representation's ETag be sent for
/// the other's — a 304 whose cached body is the wrong content type.
pub(crate) async fn etag_get_as(
    client: &GithubClient,
    url: &str,
    accept: &str,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
) -> Result<FetchedBody, String> {
    let key = format!("{accept}|{url}");

    // Brief lock — get existing ETag before the HTTP round-trip.
    let existing_etag = etags.lock().unwrap().get(&key).cloned();

    let mut headers = base_headers(client);
    let accept_value = accept
        .parse()
        .map_err(|_| format!("invalid Accept header {accept:?}"))?;
    headers.insert(ACCEPT, accept_value);
    if let Some(ref etag) = existing_etag {
        if let Ok(val) = etag.parse() {
            headers.insert(IF_NONE_MATCH, val);
        }
    }

    let resp = client
        .http
        .get(url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| format!("GET {url}: {e}"))?;

    // Brief lock — update ETag from response.
    if let Some(etag) = resp.headers().get("etag").and_then(|v| v.to_str().ok()) {
        etags.lock().unwrap().insert(key.clone(), etag.to_owned());
    }

    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        // 304 — serve from body cache. A hit is the steady state and the whole
        // point of this function. A *miss* means we sent an ETag for a body we
        // no longer hold (the cache was pruned), so the ETag is worse than
        // useless: keeping it would 304 forever against an empty cache. Drop
        // it, and the caller's next cycle fetches unconditionally.
        return match body_cache.lock().unwrap().get(&key).cloned() {
            Some(body) => Ok(FetchedBody {
                body,
                freshness: BodyFreshness::NotModified,
            }),
            None => {
                etags.lock().unwrap().remove(&key);
                Err(format!("304 for {url} with no cached body"))
            }
        };
    }

    if !resp.status().is_success() {
        // A transient failure (a 500, a secondary rate limit, ...) must not
        // blank an endpoint that has a perfectly good cached body sitting
        // right there from the last successful fetch — that would drop
        // whatever this endpoint contributed (e.g. a PR's inline review
        // threads) for this cycle even though nothing about the data itself
        // changed. Fall back to the cache; an error only when this URL has
        // never been fetched successfully at all.
        //
        // The fallback is the right call for the content and stays. What it
        // must not do is happen *silently*: an `Ok` here previously bound
        // `status` and then dropped it on the floor, so an expired token, a
        // lost SAML grant or a renamed repo produced a cached body with no
        // log line and no signal to the caller — and because `prune_etag_caches`
        // keeps a live pin's body cached, that persisted indefinitely rather
        // than for one cycle. Warn here, once, wherever the fallback is taken,
        // and hand the status to the caller in `freshness`.
        let status = resp.status();
        if let Some(body) = body_cache.lock().unwrap().get(&key).cloned() {
            warn!(
                %status,
                %url,
                "GitHub answered non-2xx; serving the last cached body for this endpoint"
            );
            return Ok(FetchedBody {
                body,
                freshness: BodyFreshness::CachedAfterFailure(status),
            });
        }
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("{url} -> {status}: {body}"));
    }

    let body = resp
        .text()
        .await
        .map_err(|e| format!("reading body of {url}: {e}"))?;
    body_cache.lock().unwrap().insert(key, body.clone());
    Ok(FetchedBody {
        body,
        freshness: BodyFreshness::Fresh,
    })
}

/// Drop every cache entry whose URL doesn't start with one of `live_prefixes`.
///
/// Called once per polling cycle by the multi-tenant PR source: with N focuses
/// each pinning a PR that changes as the queue is worked, these maps would
/// otherwise accumulate every diff body (up to 500 KB each) ever fetched, for
/// the daemon's lifetime.
///
/// Matches on a **prefix** rather than an exact URL set deliberately. The
/// caller knows which PRs are live; it should not also have to keep an exact
/// list of every endpoint under them in sync with the fetchers, which is
/// precisely the kind of duplicated-knowledge drift that silently turns a
/// cache into a no-op (every entry pruned, every request uncached, and no
/// symptom but the rate-limit bill).
pub(crate) fn prune_etag_caches(
    etags: &Arc<Mutex<HashMap<String, String>>>,
    body_cache: &Arc<Mutex<HashMap<String, String>>>,
    live_prefixes: &[String],
) {
    let keep = |key: &String| match key.split_once('|') {
        Some((_, url)) => live_prefixes.iter().any(|p| url.starts_with(p.as_str())),
        None => false,
    };
    etags.lock().unwrap().retain(|k, _| keep(k));
    body_cache.lock().unwrap().retain(|k, _| keep(k));
}

/// Build the standard GitHub API request headers.
pub(crate) fn base_headers(client: &GithubClient) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, "application/vnd.github+json".parse().unwrap());
    headers.insert("X-GitHub-Api-Version", "2022-11-28".parse().unwrap());
    headers.insert(
        AUTHORIZATION,
        format!("Bearer {}", client.token()).parse().unwrap(),
    );
    headers
}

// ── Queue file helpers ────────────────────────────────────────────────────────

/// Write `json` to `path` atomically via a temp-file + rename so a concurrent
/// reader never sees a partial write.
pub fn write_json_atomic(path: &Path, json: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Select the top-3 PRs in bucket-priority order:
/// `requested` → `needs_review` → `changes_req` → `dependabot`; preserve within-bucket order.
///
/// Dependabot PRs sit last — they rarely require reading the diff, so prefetching
/// them over a human-review PR wastes the limited prefetch budget.
pub fn top_three_items(items: &[PrQueueItem]) -> Vec<&PrQueueItem> {
    let bucket_order = |b: &str| match b {
        "requested" => 0usize,
        "needs_review" => 1,
        "changes_req" => 2,
        "dependabot" => 3,
        _ => 4,
    };
    let mut sorted: Vec<&PrQueueItem> = items.iter().collect();
    sorted.sort_by_key(|i| bucket_order(&i.bucket));
    sorted.into_iter().take(3).collect()
}

/// The PRs a publish should prefetch detail for.
///
/// Pure, so the "a glyph change that doesn't reorder the top 3 prefetches
/// nothing" rule is testable without observing spawned tasks.
pub fn prefetch_targets<'a>(
    scope: &PrefetchScope<'_>,
    items: &'a [PrQueueItem],
) -> Vec<&'a PrQueueItem> {
    let next = top_three_items(items);
    match scope {
        PrefetchScope::TopThree => next,
        PrefetchScope::NewlyTopThree(prev) => {
            let was: std::collections::HashSet<(&str, u64)> = top_three_items(prev)
                .into_iter()
                .map(|i| (i.repo.as_str(), i.number))
                .collect();
            next.into_iter()
                .filter(|i| !was.contains(&(i.repo.as_str(), i.number)))
                .collect()
        }
    }
}

/// Returns `true` iff the per-PR cache file for `(repo, number)` exists, its
/// `head_sha` matches `sha`, and it was written within the last 10 minutes.
fn cache_is_fresh(state_dir: &Path, repo: &str, number: u64, sha: &str) -> bool {
    if sha.is_empty() {
        return false;
    }
    let safe = repo.replace('/', "-");
    let path = state_dir
        .join("pr-cache")
        .join(format!("{safe}-{number}.json"));

    // Check mtime first (fast).
    let mtime_ok = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .map(|mt| {
            SystemTime::now()
                .duration_since(mt)
                .map(|d| d.as_secs() < 600)
                .unwrap_or(false)
        })
        .unwrap_or(false);

    if !mtime_ok {
        return false;
    }

    // Decode the cached `head_sha` field and compare.
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(_) => return false,
    };
    // We only need the head_sha field; use a lightweight partial decode.
    #[derive(Deserialize)]
    struct HeadShaOnly {
        #[serde(default)]
        head_sha: String,
    }
    let cached: HeadShaOnly = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return false,
    };
    cached.head_sha == sha
}

// ── URL encoding ──────────────────────────────────────────────────────────────

mod urlencoding {
    pub fn encode(s: &str) -> String {
        url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    #[test]
    fn snapshot_fetched_only_for_a_fetched_snapshot() {
        use super::{client_init_failed_snapshot, snapshot_fetched};
        let fetched = PrQueueSnapshot {
            generated_at: Some(Utc::now()),
            ..Default::default()
        };
        assert!(snapshot_fetched(&fetched));
        assert!(!snapshot_fetched(&client_init_failed_snapshot(
            &anyhow::anyhow!("no token")
        )));
        assert!(
            !snapshot_fetched(&PrQueueSnapshot::default()),
            "never fetched"
        );
        assert!(!snapshot_fetched(&PrQueueSnapshot {
            stale: true,
            ..fetched.clone()
        }));
        assert!(!snapshot_fetched(&PrQueueSnapshot {
            error: Some("search failed".into()),
            ..fetched
        }));
    }

    use super::*;

    /// Regression guard for the refresh-channel hot loop.
    ///
    /// The run loop waits on a `tokio::select!` over four branches:
    /// `sleep(interval)`, `dirty_rx.recv()`, `refresh_rx.recv()`, and
    /// `approvals_rx.recv()`.
    /// When the corresponding sender is dropped, `recv()` returns
    /// `Poll::Ready(None)` on every poll forever.  If the select branch
    /// uses `_ = recv() => ...`, it fires on every iteration, producing
    /// a tight loop that hammers the GitHub search API (~120ms cadence,
    /// 24+ search calls/sec, exhausting the 30/min search bucket in
    /// seconds and triggering 403s repeatedly).
    ///
    /// The fix is `Some(_) = recv() => ...` — the pattern doesn't match
    /// `None`, which causes tokio::select! to *disable* that branch when
    /// the channel is closed, letting the sleep branch win normally.
    ///
    /// This test exercises the exact select! shape used in `run()` to
    /// catch any future regression that swaps the pattern back — including
    /// the newly-added `approvals_rx` branch.
    #[tokio::test]
    async fn select_does_not_hot_fire_when_refresh_sender_dropped() {
        use std::time::Duration;
        use tokio::sync::mpsc;

        let (dirty_tx, mut dirty_rx) = mpsc::unbounded_channel::<()>();
        let (refresh_tx, mut refresh_rx) = mpsc::unbounded_channel::<()>();
        let (approvals_tx, mut approvals_rx) = mpsc::unbounded_channel::<()>();

        // Simulate the bug condition: all senders except dirty_tx are dropped.
        // With the `_ = recv()` form the closed channel's None return would win
        // every iteration; with `Some(_) = recv()` the branch is disabled
        // and the sleep wins.
        drop(refresh_tx);
        drop(approvals_tx);

        // Short interval so the test stays fast — the assertion is that
        // the select waits the full interval, not that any particular
        // duration is held.
        let interval = Duration::from_millis(120);

        let start = std::time::Instant::now();
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            Some(_) = dirty_rx.recv() => {
                panic!("dirty branch fired with no sender activity");
            }
            Some(_) = refresh_rx.recv() => {
                panic!("refresh branch fired when sender was dropped (the regression)");
            }
            Some(_) = approvals_rx.recv() => {
                panic!("approvals branch fired when sender was dropped (the regression)");
            }
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(100),
            "select! returned early ({elapsed:?} < ~100ms) — a closed \
             channel branch is firing on every poll"
        );

        // Keep dirty_tx alive past the select so it's not the closed
        // channel that wins.
        let _ = dirty_tx;
    }

    /// Regression guard for the double-wake coalescing fix (D6).
    ///
    /// `perri.clear_current_pr` touches `queue.dirty` *and* signals
    /// `refresh_tx` for the same logical change. Without the post-select
    /// drain, that produces two pending wakes and two fetch cycles (and two
    /// GitHub search calls) for one change. This exercises the exact
    /// `select!` + drain shape used in `run()`, without touching the
    /// network: queue all three signal channels, confirm the first select
    /// cycle fires immediately, drain the leftovers, then assert a second
    /// select waits the full interval — proving no extra cycle followed.
    #[tokio::test]
    async fn coalesces_dirty_refresh_and_approvals_signals_into_one_wake() {
        use std::time::Duration;
        use tokio::sync::mpsc;

        let (dirty_tx, mut dirty_rx) = mpsc::unbounded_channel::<()>();
        let (refresh_tx, mut refresh_rx) = mpsc::unbounded_channel::<()>();
        let (approvals_tx, mut approvals_rx) = mpsc::unbounded_channel::<()>();

        dirty_tx.send(()).unwrap();
        refresh_tx.send(()).unwrap();
        approvals_tx.send(()).unwrap();

        let interval = Duration::from_millis(200);

        tokio::select! {
            _ = tokio::time::sleep(interval) => panic!("select should fire immediately with signals pending"),
            Some(_) = dirty_rx.recv() => {}
            Some(_) = refresh_rx.recv() => {}
            Some(_) = approvals_rx.recv() => {}
        }
        while dirty_rx.try_recv().is_ok() {}
        while refresh_rx.try_recv().is_ok() {}
        while approvals_rx.try_recv().is_ok() {}

        let start = std::time::Instant::now();
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            Some(_) = dirty_rx.recv() => panic!("dirty branch fired after drain — coalescing failed"),
            Some(_) = refresh_rx.recv() => panic!("refresh branch fired after drain — coalescing failed"),
            Some(_) = approvals_rx.recv() => panic!("approvals branch fired after drain — coalescing failed"),
        }
        assert!(
            start.elapsed() >= Duration::from_millis(150),
            "select returned early — a leftover signal was not drained"
        );

        drop(dirty_tx);
        drop(refresh_tx);
        drop(approvals_tx);
    }

    fn make_item(login: &str, draft: bool, updated_at: Option<&str>) -> SearchIssueItem {
        SearchIssueItem {
            number: 1,
            title: "Test PR".to_owned(),
            html_url: "https://github.com/Carefeed/care/pull/1".to_owned(),
            repository_url: "https://api.github.com/repos/Carefeed/care".to_owned(),
            user: Some(GhUser {
                login: login.to_owned(),
            }),
            draft: Some(draft),
            updated_at: updated_at.map(|s| s.to_owned()),
            body_keys: Vec::new(),
        }
    }

    // ── review_from_cache ──────────────────────────────────────────────────────

    #[test]
    fn review_cache_hit_when_updated_at_unchanged() {
        let key = ("Carefeed/care".to_owned(), 42u64);
        let ts = "2025-01-01T00:00:00Z".to_owned();
        let mut last_seen: HashMap<(String, u64), String> = HashMap::new();
        last_seen.insert(key.clone(), ts.clone());
        let mut rev_cache: HashMap<(String, u64), (String, Option<String>)> = HashMap::new();
        rev_cache.insert(
            key.clone(),
            ("CHANGES_REQUESTED".to_owned(), Some(ts.clone())),
        );

        let result = review_from_cache(&key, Some(&ts), &last_seen, &rev_cache);
        assert!(result.is_some());
        assert_eq!(result.unwrap().0, "CHANGES_REQUESTED");
    }

    #[test]
    fn review_cache_miss_when_updated_at_changed() {
        let key = ("Carefeed/care".to_owned(), 42u64);
        let old_ts = "2025-01-01T00:00:00Z".to_owned();
        let new_ts = "2025-01-02T00:00:00Z".to_owned();
        let mut last_seen: HashMap<(String, u64), String> = HashMap::new();
        last_seen.insert(key.clone(), old_ts.clone());
        let mut rev_cache: HashMap<(String, u64), (String, Option<String>)> = HashMap::new();
        rev_cache.insert(key.clone(), ("CHANGES_REQUESTED".to_owned(), Some(old_ts)));

        // Different updated_at → cache miss, API call needed.
        assert!(review_from_cache(&key, Some(&new_ts), &last_seen, &rev_cache).is_none());
    }

    #[test]
    fn review_cache_miss_for_unseen_pr() {
        let key = ("Carefeed/care".to_owned(), 42u64);
        let ts = "2025-01-01T00:00:00Z";
        let last_seen: HashMap<(String, u64), String> = HashMap::new();
        let rev_cache: HashMap<(String, u64), (String, Option<String>)> = HashMap::new();

        // Never seen before → always a miss.
        assert!(review_from_cache(&key, Some(ts), &last_seen, &rev_cache).is_none());
    }

    // ── bucket-3 inclusion logic ───────────────────────────────────────────────
    //
    // Verifies that the 30-second grace window used to determine new_activity is
    // applied correctly.  PRs updated within 30s of our review are NOT included;
    // PRs updated more than 30s after our review ARE included (state still
    // checked separately by the caller).

    #[test]
    fn new_activity_gate_at_30s_boundary() {
        let review_ts = "2025-01-01T00:00:00Z";
        let review_epoch = parse_epoch(review_ts);

        // Exactly 30s after — still within grace window, not new activity.
        let same = parse_epoch("2025-01-01T00:00:30Z");
        assert!(same.saturating_sub(review_epoch) <= 30);

        // 31s after — beyond grace window, counts as new activity.
        let after = parse_epoch("2025-01-01T00:00:31Z");
        assert!(after.saturating_sub(review_epoch) > 30);
    }

    // ── is_bot ────────────────────────────────────────────────────────────────

    #[test]
    fn is_bot_recognises_all_bot_logins() {
        for login in &["dependabot", "dependabot[bot]", "carefeed-ci"] {
            assert!(
                is_bot(login),
                "expected '{login}' to be recognised as a bot"
            );
        }
    }

    #[test]
    fn is_bot_returns_false_for_humans() {
        for login in &["alice", "hammer", "app/dependabot", "dependabot-bot"] {
            assert!(!is_bot(login), "expected '{login}' not to be a bot");
        }
    }

    // ── is_filtered ───────────────────────────────────────────────────────────

    #[test]
    fn is_filtered_excludes_drafts() {
        assert!(is_filtered(&make_item("alice", true, None), "hammer"));
    }

    #[test]
    fn is_filtered_excludes_self_authored_prs() {
        assert!(is_filtered(&make_item("hammer", false, None), "hammer"));
    }

    #[test]
    fn is_filtered_does_not_exclude_bots() {
        // Bots are no longer dropped by is_filtered — they flow through to the
        // "dependabot" bucket.  is_bot() is the single source of truth.
        for bot in &["dependabot", "dependabot[bot]", "carefeed-ci"] {
            assert!(
                !is_filtered(&make_item(bot, false, None), "hammer"),
                "bot '{bot}' should pass is_filtered (routed to dependabot bucket instead)"
            );
        }
    }

    #[test]
    fn is_filtered_passes_normal_prs() {
        assert!(!is_filtered(&make_item("alice", false, None), "hammer"));
    }

    // ── Suppression integration tests ─────────────────────────────────────────
    //
    // These tests verify the end-to-end suppression filter inside `fetch()`.
    // They are inline (rather than in `tests/`) because `fetch()` is a private
    // method and this gives direct access without exposing it in the public API.
    //
    // Pattern: mock GitHub search + PR detail + check-runs, call `fetch()` with
    // a pre-populated `SuppressStore`, and assert presence/absence in the snapshot.

    /// Build a minimal `PerriQueueNativeSource` pointed at a temp hosts.yml.
    fn make_source() -> (PerriQueueNativeSource, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let hosts_path = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts_path,
            "github.com:\n  oauth_token: test-token\n  user: tester\n  git_protocol: https\n",
        )
        .unwrap();
        std::env::remove_var("GITHUB_TOKEN");
        let cfg = crate::config::Config {
            github_token_path: Some(hosts_path),
            // Point perri_state at the tempdir so suppress-state files land there.
            perri_state: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        (PerriQueueNativeSource::new(cfg), dir)
    }

    // ── a first GitHub failure is "unknown", not "nothing waiting" ────────────
    //
    // Each way the run loop can fail before its first successful fetch publishes
    // a snapshot with an empty queue. The daemon's `PerriState` builder must flag
    // all three as unfetched, or the push engine baselines from the empty queue
    // and pushes every requested review again once GitHub recovers.

    fn is_unfetched(snap: &PrQueueSnapshot) -> bool {
        match crate::ipc::perri_state::build_perri_state("perri", Some(snap), None, None) {
            crate::ipc::protocol::ServerMsg::PerriState {
                queue_unfetched, ..
            } => queue_unfetched,
            other => panic!("{other:?}"),
        }
    }

    /// The first snapshot `run()` publishes against `server`'s GitHub.
    async fn first_published(server: &wiremock::MockServer) -> PrQueueSnapshot {
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        let (source, dir) = make_source();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            dir.path().join("approvals-state.json"),
            std::time::Duration::from_secs(900),
        )));
        let (tx, mut rx) = watch::channel(None);
        let (_dirty_tx, mut dirty_rx) = mpsc::unbounded_channel();
        let (_refresh_tx, mut refresh_rx) = mpsc::unbounded_channel();
        let (_approvals_tx, mut approvals_rx) = mpsc::unbounded_channel();
        let (_relay_tx, mut relay_rx) = mpsc::unbounded_channel();
        let run = source.run(
            tx,
            &mut dirty_rx,
            &mut refresh_rx,
            &mut approvals_rx,
            &mut relay_rx,
            suppress,
            3600,
            ManualStates::default(),
            crate::data::perri_curation::handle::HiddenStoreHandle::channel("test").1,
        );
        tokio::pin!(run);
        tokio::select! {
            _ = &mut run => panic!("run() returned before publishing"),
            changed = rx.changed() => changed.expect("run() published"),
        }
        let snap = rx.borrow().clone();
        snap.expect("a snapshot")
    }

    #[test]
    fn a_github_client_that_cannot_be_built_publishes_an_unfetched_snapshot() {
        let snap = client_init_failed_snapshot(&anyhow::anyhow!("No GitHub token found"));
        assert!(snap.stale && snap.items.is_empty());
        assert!(snap
            .error
            .as_deref()
            .unwrap()
            .contains("client init failed"));
        assert!(is_unfetched(&snap));
    }

    #[tokio::test]
    async fn a_failed_startup_auth_check_publishes_an_unfetched_snapshot() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let snap = first_published(&server).await;
        assert!(snap.stale && snap.items.is_empty());
        assert!(snap.error.as_deref().unwrap().contains("auth check failed"));
        assert!(is_unfetched(&snap), "{snap:?}");
    }

    #[tokio::test]
    async fn a_failed_first_fetch_publishes_an_unfetched_snapshot() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"login": "tester"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let snap = first_published(&server).await;
        assert!(snap.stale && snap.items.is_empty());
        assert!(snap.error.is_some());
        assert!(is_unfetched(&snap), "{snap:?}");
    }

    // ── a frame rendered between fetches reaches the screen in an outage ─────

    /// The run loop itself: a hold, then a fetch that fails, then an unhide.
    /// The unhide's frame is published over the failed snapshot, still stale.
    #[tokio::test]
    async fn an_unhide_while_the_last_fetch_failed_is_published_still_marked_stale() {
        use crate::data::perri_curation::clock::FixedClock;
        use crate::data::perri_curation::handle::HiddenStoreHandle;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        mount_pr_mocks(&server, "sha-1").await;
        let (source, dir) = make_source();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            dir.path().join("approvals-state.json"),
            std::time::Duration::from_secs(900),
        )));
        let clock = Arc::new(FixedClock::new(
            "2026-06-07T13:00:00Z".parse().unwrap(),
            chrono_tz::Tz::UTC,
        ));
        let (handle, commands) = HiddenStoreHandle::channel("test");
        let (tx, mut rx) = watch::channel(None);
        let (_dirty_tx, mut dirty_rx) = mpsc::unbounded_channel();
        let (refresh_tx, mut refresh_rx) = mpsc::unbounded_channel();
        let (_approvals_tx, mut approvals_rx) = mpsc::unbounded_channel();
        let (_relay_tx, mut relay_rx) = mpsc::unbounded_channel();
        let run = source.run(
            tx,
            &mut dirty_rx,
            &mut refresh_rx,
            &mut approvals_rx,
            &mut relay_rx,
            suppress,
            3600,
            ManualStates::in_memory(clock),
            commands,
        );
        tokio::pin!(run);
        let listed = |s: &PrQueueSnapshot| s.items.iter().any(|i| i.number == 42);

        // Drive the run loop until a published snapshot satisfies `pred`.
        macro_rules! published {
            ($pred:expr) => {{
                let deadline = tokio::time::sleep(std::time::Duration::from_secs(20));
                tokio::pin!(deadline);
                loop {
                    tokio::select! {
                        _ = &mut run => panic!("run() returned"),
                        _ = &mut deadline => panic!("no such snapshot was published"),
                        changed = rx.changed() => {
                            changed.expect("published");
                            let snap = rx.borrow().clone().expect("a snapshot");
                            if $pred(&snap) {
                                break snap;
                            }
                        }
                    }
                }
            }};
        }
        // Answer one op through the run loop.
        macro_rules! act {
            ($op:expr) => {{
                let op = handle.apply($op, SetBy::operator("test"));
                tokio::pin!(op);
                loop {
                    tokio::select! {
                        _ = &mut run => panic!("run() returned"),
                        answer = &mut op => break answer,
                    }
                }
            }};
        }

        let snap = published!(|s: &PrQueueSnapshot| !s.stale && listed(s));
        assert!(snap.error.is_none());
        let applied = act!(QueueOp::Hold {
            repo: "Carefeed/admin-portal".into(),
            number: 42,
            reason: "parked".into(),
            until: None,
        })
        .expect("the hold is accepted");
        assert_eq!(applied.row_group, QueueGroup::Held);
        published!(|s: &PrQueueSnapshot| !listed(s));

        // GitHub's searches fail from here on.
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        refresh_tx.send(()).unwrap();
        published!(|s: &PrQueueSnapshot| s.stale);

        let applied = act!(QueueOp::Unhide {
            repo: "Carefeed/admin-portal".into(),
            number: 42,
        })
        .expect("the unhide is accepted");
        assert!(applied.changed);
        let snap = published!(|s: &PrQueueSnapshot| listed(s));
        assert!(snap.stale, "the data is still as old as the last fetch");
        assert!(snap.error.is_some(), "the failure is still said");
    }

    /// Call `fetch()` with the given suppress store, returning the snapshot.
    async fn run_fetch(
        source: &PerriQueueNativeSource,
        suppress: Arc<Mutex<SuppressStore>>,
    ) -> PrQueueSnapshot {
        let client = source.build_client().unwrap();
        let mut caches = QueueCaches::default();
        source
            .fetch(&client, "tester", &mut caches, &suppress)
            .await
            .expect("fetch() should succeed")
    }

    /// Register the three GitHub mock endpoints needed to return PR #42 in
    /// `review:required` with head SHA `head_sha` and passing CI. The PR detail
    /// reports 30 additions and 12 deletions (42 changed lines, W13).
    async fn mount_pr_mocks(server: &wiremock::MockServer, head_sha: &str) {
        mount_pr_mocks_sized(
            server,
            head_sha,
            serde_json::json!({"additions": 30, "deletions": 12}),
        )
        .await;
    }

    /// [`mount_pr_mocks`] with `size` as the line-count keys of the `/pulls/{n}`
    /// body (`{}` is a GitHub that omits them).
    async fn mount_pr_mocks_sized(
        server: &wiremock::MockServer,
        head_sha: &str,
        size: serde_json::Value,
    ) {
        use serde_json::json;
        use wiremock::matchers::{method, path, path_regex, query_param};
        use wiremock::{Mock, ResponseTemplate};

        // /user — authenticated user
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "login": "tester"
            })))
            .mount(server)
            .await;

        // review-requested — empty (PR is only in needs_review)
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review-requested:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(server)
            .await;

        // review:required — returns PR #42
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review:required org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "number": 42,
                    "title": "Add feature X",
                    "html_url": "https://github.com/Carefeed/admin-portal/pull/42",
                    "repository_url": "https://api.github.com/repos/Carefeed/admin-portal",
                    "user": { "login": "alice" },
                    "draft": false,
                    "updated_at": "2026-06-07T12:00:00Z"
                }]
            })))
            .mount(server)
            .await;

        // reviewed-by — empty (no bucket-3 PRs)
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr reviewed-by:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(server)
            .await;

        // PR detail — head SHA and, when GitHub says, the line counts
        let mut detail = json!({ "head": { "sha": head_sha } });
        if let (Some(d), Some(s)) = (detail.as_object_mut(), size.as_object()) {
            d.extend(s.clone());
        }
        Mock::given(method("GET"))
            .and(path("/repos/Carefeed/admin-portal/pulls/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(detail))
            .mount(server)
            .await;

        // Check-runs — passing CI
        Mock::given(method("GET"))
            .and(path_regex(r".*/commits/.*/check-runs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "check_runs": [{
                    "name": "build",
                    "status": "completed",
                    "conclusion": "success",
                    "id": 1,
                    "app": { "slug": "github-actions" },
                    "output": {}
                }]
            })))
            .mount(server)
            .await;
    }

    /// A suppressed PR (matching sha) is absent from the snapshot.
    #[tokio::test]
    async fn fetch_excludes_suppressed_pr() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        let head_sha = "abc123";
        mount_pr_mocks(&server, head_sha).await;

        let (source, _dir) = make_source();
        let ttl = std::time::Duration::from_secs(900);
        let state_path = source.config.perri_state_dir().join("approvals-state.json");
        let mut store = SuppressStore::new(state_path, ttl);
        store.record("Carefeed/admin-portal", 42, head_sha, unix_now_secs());
        let suppress = Arc::new(Mutex::new(store));

        let snap = run_fetch(&source, suppress).await;
        assert!(
            snap.items.is_empty(),
            "suppressed PR should not appear in snapshot, got: {:?}",
            snap.items.iter().map(|i| i.number).collect::<Vec<_>>()
        );
    }

    /// When the head SHA differs from the recorded entry, the PR reappears.
    #[tokio::test]
    async fn fetch_includes_pr_when_sha_differs() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        // GitHub returns sha-new but we recorded sha-old → not suppressed.
        mount_pr_mocks(&server, "sha-new").await;

        let (source, _dir) = make_source();
        let ttl = std::time::Duration::from_secs(900);
        let state_path = source.config.perri_state_dir().join("approvals-state.json");
        let mut store = SuppressStore::new(state_path, ttl);
        store.record("Carefeed/admin-portal", 42, "sha-old", unix_now_secs());
        let suppress = Arc::new(Mutex::new(store));

        let snap = run_fetch(&source, suppress).await;
        assert_eq!(
            snap.items.len(),
            1,
            "PR with different sha should appear in snapshot"
        );
        assert_eq!(snap.items[0].number, 42);
    }

    // ── changed_lines (W13: the size of a review notification) ────────────────

    /// Fetch PR #42 against a GitHub whose `/pulls/42` body carries `size`.
    async fn fetch_with_size(size: serde_json::Value) -> (PrQueueSnapshot, wiremock::MockServer) {
        let server = wiremock::MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        mount_pr_mocks_sized(&server, "sha-size", size).await;
        let (source, dir) = make_source();
        let state_path = source.config.perri_state_dir().join("approvals-state.json");
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            state_path,
            std::time::Duration::from_secs(900),
        )));
        let snap = run_fetch(&source, suppress).await;
        drop(dir);
        (snap, server)
    }

    #[tokio::test]
    async fn changed_lines_are_additions_plus_deletions_from_the_pr_detail() {
        let (snap, _server) =
            fetch_with_size(serde_json::json!({"additions": 30, "deletions": 12})).await;
        assert_eq!(snap.items.len(), 1);
        assert_eq!(snap.items[0].changed_lines, Some(42));
    }

    #[tokio::test]
    async fn the_default_mock_reports_42_changed_lines() {
        let server = wiremock::MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        mount_pr_mocks(&server, "sha-abc").await;
        let (source, _dir) = make_source();
        let state_path = source.config.perri_state_dir().join("approvals-state.json");
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            state_path,
            std::time::Duration::from_secs(900),
        )));
        let snap = run_fetch(&source, suppress).await;
        assert_eq!(snap.items[0].changed_lines, Some(42));
    }

    #[tokio::test]
    async fn changed_lines_are_none_when_github_omits_the_counts_or_gives_only_one() {
        for (size, what) in [
            (serde_json::json!({}), "neither"),
            (serde_json::json!({"additions": 30}), "only additions"),
            (serde_json::json!({"deletions": 12}), "only deletions"),
            (
                serde_json::json!({"additions": null, "deletions": null}),
                "nulls",
            ),
        ] {
            let (snap, _server) = fetch_with_size(size).await;
            assert_eq!(snap.items.len(), 1, "{what}: the PR is still in the queue");
            assert_eq!(snap.items[0].changed_lines, None, "{what}");
        }
    }

    #[tokio::test]
    async fn a_pr_with_no_changed_lines_is_zero_not_unknown() {
        let (snap, _server) =
            fetch_with_size(serde_json::json!({"additions": 0, "deletions": 0})).await;
        assert_eq!(snap.items[0].changed_lines, Some(0));
    }

    #[tokio::test]
    async fn reading_the_line_counts_costs_no_request() {
        // The counts come from the `/pulls/{n}` body the head-SHA read already
        // fetched: the same requests reach GitHub with the counts as without.
        let (with, with_server) =
            fetch_with_size(serde_json::json!({"additions": 30, "deletions": 12})).await;
        let (without, without_server) = fetch_with_size(serde_json::json!({})).await;
        assert_eq!(with.items[0].changed_lines, Some(42));
        assert_eq!(without.items[0].changed_lines, None);
        async fn paths(s: &wiremock::MockServer) -> Vec<String> {
            let mut p: Vec<String> = s
                .received_requests()
                .await
                .unwrap()
                .iter()
                .map(|r| r.url.path().to_string())
                .collect();
            p.sort();
            p
        }
        let a = paths(&with_server).await;
        let b = paths(&without_server).await;
        assert_eq!(a, b, "no request was added for the line counts");
        assert_eq!(
            a.iter()
                .filter(|p| p.as_str() == "/repos/Carefeed/admin-portal/pulls/42")
                .count(),
            1,
            "the PR detail is read once: {a:?}"
        );
        assert!(a.iter().all(|p| !p.ends_with("/files")), "{a:?}");
    }

    /// A PR not in the suppression store always appears normally.
    #[tokio::test]
    async fn fetch_includes_unsuppressed_pr() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        mount_pr_mocks(&server, "sha-abc").await;

        let (source, _dir) = make_source();
        let ttl = std::time::Duration::from_secs(900);
        let state_path = source.config.perri_state_dir().join("approvals-state.json");
        let store = SuppressStore::new(state_path, ttl);
        let suppress = Arc::new(Mutex::new(store));

        let snap = run_fetch(&source, suppress).await;
        assert_eq!(
            snap.items.len(),
            1,
            "unsuppressed PR should appear in snapshot"
        );
        assert_eq!(snap.items[0].number, 42);
        assert_eq!(snap.items[0].head_sha, "sha-abc");
    }

    /// Empty head_sha on a queue item is never suppressed, even if an entry
    /// exists in the store — guards against accidentally hiding PRs whose SHA
    /// couldn't be resolved.
    #[test]
    fn suppression_never_fires_on_empty_head_sha() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SuppressStore::new(
            dir.path().join("state.json"),
            std::time::Duration::from_secs(900),
        );
        let now = unix_now_secs();
        // Record an entry with an empty sha (shouldn't happen in practice but
        // must be safe).
        store.record("acme/repo", 99, "", now);
        // Checking with empty sha should never be suppressed.
        assert!(
            !store.is_suppressed("acme/repo", 99, "", now + 1),
            "empty head_sha must never be suppressed"
        );
    }

    // ── Dependabot grouping integration tests ─────────────────────────────────

    /// Mount mocks for a dependabot-authored PR in the needs_review bucket.
    async fn mount_dependabot_pr_mocks(server: &wiremock::MockServer, head_sha: &str) {
        use serde_json::json;
        use wiremock::matchers::{method, path, path_regex, query_param};
        use wiremock::{Mock, ResponseTemplate};

        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "tester"})))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review-requested:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(server)
            .await;

        let head_sha_owned = head_sha.to_owned();
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review:required org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "number": 100,
                    "title": "chore: bump serde from 1.0.195 to 1.0.196",
                    "html_url": "https://github.com/Carefeed/admin-portal/pull/100",
                    "repository_url": "https://api.github.com/repos/Carefeed/admin-portal",
                    "user": { "login": "dependabot[bot]" },
                    "draft": false,
                    "updated_at": "2026-06-07T12:00:00Z"
                }]
            })))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr reviewed-by:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path("/repos/Carefeed/admin-portal/pulls/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "head": { "sha": head_sha_owned },
                "state": "open",
                "merged_at": null
            })))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path_regex(r".*/commits/.*/check-runs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "check_runs": [{
                    "name": "build", "status": "completed", "conclusion": "success",
                    "id": 1, "app": { "slug": "github-actions" }, "output": {}
                }]
            })))
            .mount(server)
            .await;
    }

    /// A dependabot-authored PR appears in the snapshot with bucket == "dependabot"
    /// and is_bot == true instead of being silently dropped.
    #[tokio::test]
    async fn fetch_routes_dependabot_pr_to_dependabot_bucket() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        mount_dependabot_pr_mocks(&server, "bot-sha-1").await;

        let (source, _dir) = make_source();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            source.config.perri_state_dir().join("approvals-state.json"),
            std::time::Duration::from_secs(900),
        )));

        let snap = run_fetch(&source, suppress).await;

        // Its title names no update, so it is held by rule: hidden, still in
        // the snapshot.
        let all: Vec<_> = snap.items.iter().chain(&snap.hidden).collect();
        assert_eq!(all.len(), 1, "dependabot PR should appear in snapshot");
        let item = all[0];
        assert_eq!(item.number, 100);
        assert_eq!(
            item.bucket, "dependabot",
            "dependabot PR must land in 'dependabot' bucket"
        );
        assert!(item.is_bot, "is_bot must be true for a dependabot PR");
        assert_eq!(item.head_sha, "bot-sha-1");
    }

    // ── Ticket detection ──────────────────────────────────────────────────────

    /// A needs-review PR #42 whose title carries no key, with `body` in the
    /// search response and `head_ref` in `/pulls/42`.
    async fn mount_ticket_pr_mocks(server: &wiremock::MockServer, head_ref: &str, body: &str) {
        use serde_json::json;
        use wiremock::matchers::{method, path, path_regex, query_param};
        use wiremock::{Mock, ResponseTemplate};

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review:required org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "number": 42,
                    "title": "Refund rounding",
                    "html_url": "https://github.com/Carefeed/admin-portal/pull/42",
                    "repository_url": "https://api.github.com/repos/Carefeed/admin-portal",
                    "user": { "login": "alice" },
                    "draft": false,
                    "updated_at": "2026-01-01T00:00:00Z",
                    "body": body
                }]
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/Carefeed/admin-portal/pulls/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "head": { "sha": "sha-42", "ref": head_ref },
                "state": "open",
                "merged_at": null
            })))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r".*/commits/.*/check-runs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"check_runs": []})))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r".*/commits/.*/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"statuses": []})))
            .mount(server)
            .await;
    }

    async fn fetch_with_scope(
        server: &wiremock::MockServer,
        scope: TicketScope,
    ) -> PrQueueSnapshot {
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        let (source, _dir) = make_source();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            source.config.perri_state_dir().join("approvals-state.json"),
            std::time::Duration::from_secs(900),
        )));
        let client = source.build_client().unwrap();
        let mut caches = QueueCaches {
            ticket_scope: scope,
            ..Default::default()
        };
        source
            .fetch(&client, "tester", &mut caches, &suppress)
            .await
            .expect("fetch() should succeed")
    }

    fn jira_scope() -> TicketScope {
        use crate::data::ticket_keys::ProjectFilter;
        TicketScope::fixed(
            Some("carefeed.atlassian.net".into()),
            ProjectFilter::Known(["PAYM", "INT", "CORE"].map(String::from).into()),
        )
    }

    #[tokio::test]
    async fn fetch_fills_tickets_from_branch_and_search_body() {
        let server = wiremock::MockServer::start().await;
        mount_ticket_pr_mocks(
            &server,
            "feature/PAYM-77-refunds",
            "Fixes https://carefeed.atlassian.net/browse/INT-9; also mentions SHA-256.",
        )
        .await;
        let snap = fetch_with_scope(&server, jira_scope()).await;
        assert_eq!(snap.items.len(), 1);
        // Title has none, then branch, then body.
        assert_eq!(snap.items[0].tickets, ["PAYM-77", "INT-9"]);
    }

    #[tokio::test]
    async fn fetch_without_a_site_carries_no_tickets() {
        let server = wiremock::MockServer::start().await;
        mount_ticket_pr_mocks(&server, "feature/PAYM-77-refunds", "INT-9").await;
        let snap = fetch_with_scope(&server, TicketScope::default()).await;
        assert!(snap.items[0].tickets.is_empty());
    }

    #[tokio::test]
    async fn ticket_detection_adds_no_requests_per_cycle() {
        let with = wiremock::MockServer::start().await;
        mount_ticket_pr_mocks(&with, "feature/PAYM-77-refunds", "INT-9").await;
        fetch_with_scope(&with, jira_scope()).await;
        let without = wiremock::MockServer::start().await;
        mount_ticket_pr_mocks(&without, "feature/PAYM-77-refunds", "INT-9").await;
        fetch_with_scope(&without, TicketScope::default()).await;
        let a = with.received_requests().await.unwrap().len();
        let b = without.received_requests().await.unwrap().len();
        assert_eq!(a, b, "detection must not add GitHub requests");
        assert!(a > 0);
    }

    // ── Merged/closed PR exclusion integration tests ──────────────────────────

    /// Mount mocks for a PR that the search index still returns as open but
    /// whose PR detail shows it has been merged.
    async fn mount_merged_pr_mocks(server: &wiremock::MockServer) {
        use serde_json::json;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};

        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "tester"})))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review-requested:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(server)
            .await;

        // Search index still returns PR #55 as open (lag)
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review:required org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "number": 55,
                    "title": "fix: something",
                    "html_url": "https://github.com/Carefeed/admin-portal/pull/55",
                    "repository_url": "https://api.github.com/repos/Carefeed/admin-portal",
                    "user": { "login": "alice" },
                    "draft": false,
                    "updated_at": "2026-06-07T12:00:00Z"
                }]
            })))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr reviewed-by:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(server)
            .await;

        // PR detail shows merged_at is set → terminal
        Mock::given(method("GET"))
            .and(path("/repos/Carefeed/admin-portal/pulls/55"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "head": { "sha": "merged-sha" },
                "state": "closed",
                "merged_at": "2026-06-07T11:58:00Z"
            })))
            .mount(server)
            .await;
    }

    /// A PR that has been merged is dropped from the snapshot even if the
    /// search index still returns it as open.
    #[tokio::test]
    async fn fetch_drops_merged_pr_despite_search_index_lag() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        mount_merged_pr_mocks(&server).await;

        let (source, _dir) = make_source();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            source.config.perri_state_dir().join("approvals-state.json"),
            std::time::Duration::from_secs(900),
        )));

        let snap = run_fetch(&source, suppress).await;
        assert!(
            snap.items.is_empty(),
            "merged PR must not appear in snapshot even if search index lags; \
             got: {:?}",
            snap.items.iter().map(|i| i.number).collect::<Vec<_>>()
        );
    }

    /// A PR whose detail shows state == "closed" but merged_at is null (closed
    /// without merge) is also dropped.
    #[tokio::test]
    async fn fetch_drops_closed_unmerged_pr() {
        use serde_json::json;
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "tester"})))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review-requested:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr review:required org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "number": 66,
                    "title": "wip: abandoned",
                    "html_url": "https://github.com/Carefeed/admin-portal/pull/66",
                    "repository_url": "https://api.github.com/repos/Carefeed/admin-portal",
                    "user": { "login": "bob" },
                    "draft": false,
                    "updated_at": "2026-06-07T12:00:00Z"
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param(
                "q",
                "is:open is:pr reviewed-by:@me org:Carefeed archived:false",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
            .mount(&server)
            .await;

        // Closed (not merged) — state == "closed", merged_at == null
        Mock::given(method("GET"))
            .and(path("/repos/Carefeed/admin-portal/pulls/66"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "head": { "sha": "closed-sha" },
                "state": "closed",
                "merged_at": null
            })))
            .mount(&server)
            .await;

        let (source, _dir) = make_source();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            source.config.perri_state_dir().join("approvals-state.json"),
            std::time::Duration::from_secs(900),
        )));

        let snap = run_fetch(&source, suppress).await;
        assert!(
            snap.items.is_empty(),
            "closed (unmerged) PR must not appear in snapshot; \
             got: {:?}",
            snap.items.iter().map(|i| i.number).collect::<Vec<_>>()
        );
    }

    // ── run_full_refresh: a failed poll must not discard the audit set ────────

    /// `run_full_refresh`'s `Err` arm used to publish a stale snapshot and
    /// return, dropping whatever `touched_since_poll` it had just taken
    /// ownership of on the floor. A poll that fails — a transient GitHub
    /// outage, a rate limit — must not silently erase the record of which PRs a
    /// targeted update touched since the last successful poll: losing that set
    /// means the *next* successful poll's divergence audit runs against an
    /// empty audit set and silently stops checking the very PRs it exists to
    /// check.
    #[tokio::test]
    async fn failed_poll_preserves_the_audit_set_instead_of_dropping_it() {
        use wiremock::MockServer;

        // No mocks mounted at all — the first search call gets an unmatched
        // 404, so `fetch()` returns `Err(...)`.
        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        let (source, dir) = make_source();
        let client = source.build_client().unwrap();
        let mut caches = QueueCaches::default();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            dir.path().join("approvals-state.json"),
            std::time::Duration::from_secs(900),
        )));

        let mut tstate = TargetedState::default();
        let seeded_key = ("Carefeed/admin-portal".to_owned(), 42u64);
        tstate.touched_since_poll.insert(seeded_key.clone());

        // A healthy "previous" snapshot: not stale, no error.
        let (tx, _rx) = watch::channel(Some(PrQueueSnapshot::default()));

        // `consume_approvals_file` early-returns 0 when the path is absent.
        let approvals_path = dir.path().join("does-not-exist-approvals.jsonl");

        source
            .run_full_refresh(
                &client,
                "tester",
                &mut caches,
                &suppress,
                &mut tstate,
                &tx,
                &approvals_path,
                "test",
            )
            .await;

        assert!(
            tstate.touched_since_poll.contains(&seeded_key),
            "a failed poll must not discard the audit set it took ownership of; \
             got {:?}",
            tstate.touched_since_poll
        );

        let published = tx
            .borrow()
            .clone()
            .expect("a snapshot must still be published");
        assert!(
            published.stale,
            "a failed poll must mark the republished snapshot stale"
        );
    }

    // ── etag_get cache fallback on transient failure ─────────────────────────

    /// Build a `GithubClient` from a temp hosts.yml so this test doesn't
    /// require a real `GITHUB_TOKEN`. Mirrors `tests/etag_caching.rs`'s
    /// `make_client` and `perri_pr_native.rs`'s `make_test_client`.
    fn etag_test_client() -> GithubClient {
        let dir = tempfile::tempdir().unwrap();
        let hosts_path = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts_path,
            "github.com:\n  oauth_token: test-token\n  user: tester\n  git_protocol: https\n",
        )
        .unwrap();
        std::env::remove_var("GITHUB_TOKEN");
        let client = GithubClient::new(Some(&hosts_path))
            .expect("client should build from hosts.yml fixture");
        std::mem::forget(dir);
        client
    }

    #[tokio::test]
    async fn etag_get_falls_back_to_the_cached_body_on_a_transient_server_failure() {
        // Regression test: a 500/secondary-rate-limit response used to return
        // None outright, discarding whatever a prior successful fetch had
        // already cached — blanking a healthy endpoint's data for one bad
        // poll instead of quietly reusing what's already known good.
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let url = format!("{}/some/endpoint", server.uri());
        let client = etag_test_client();
        let etags: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
        let body_cache: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));

        // First call: a genuine 200, populating the body cache.
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("healthy cached body"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let first = etag_get(&client, &url, &etags, &body_cache).await;
        assert_eq!(first, Some("healthy cached body".to_string()));

        // Second call: a transient 500. Must fall back to the cached body,
        // not return None and blank an endpoint that was working a moment ago.
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let second = etag_get(&client, &url, &etags, &body_cache).await;
        assert_eq!(
            second,
            Some("healthy cached body".to_string()),
            "a transient failure must fall back to the last known-good cached body, not None"
        );
    }

    #[tokio::test]
    async fn etag_get_returns_none_on_failure_with_no_prior_successful_fetch() {
        // The other half of the same fix: a URL that has *never* succeeded
        // has nothing to fall back to, and must still report failure rather
        // than fabricating an empty success.
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let url = format!("{}/some/endpoint", server.uri());
        let client = etag_test_client();
        let etags: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
        let body_cache: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));

        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let result = etag_get(&client, &url, &etags, &body_cache).await;
        assert_eq!(result, None);
    }
}

#[cfg(test)]
mod commit_status_tests {
    use super::*;

    #[test]
    fn failure_and_error_statuses_are_failed_ci() {
        let body = r#"{"state":"failure","statuses":[{"state":"failure","context":"RWX: CI"},{"state":"success","context":"x"}]}"#;
        assert!(commit_status_states(body).contains(&CiState::Failure));
        let body = r#"{"statuses":[{"state":"error","context":"ci"}]}"#;
        assert!(commit_status_states(body).contains(&CiState::Failure));
    }

    #[test]
    fn success_pending_and_empty_are_not_failures() {
        let body = r#"{"state":"pending","statuses":[]}"#;
        assert!(commit_status_states(body).is_empty());
        let body = r#"{"statuses":[{"state":"success"},{"state":"pending"}]}"#;
        assert!(!commit_status_states(body).contains(&CiState::Failure));
    }

    #[test]
    fn unparseable_body_gives_no_verdict() {
        assert!(commit_status_states("not json").is_empty());
    }
}
