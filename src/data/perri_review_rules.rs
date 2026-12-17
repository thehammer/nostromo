//! The Perri queue's *rule path*: follow each repo's own GitHub review rules.
//!
//! GitHub's `review:required` search drops a PR as soon as the plain approval
//! count is met, and a bot approval (`carefeed-ci[bot]`, `type: "Bot"`) meets
//! it. Carefeed's repo rulesets also carry a **required reviewers** entry — a
//! member of one engineering team must approve — which the bot cannot satisfy,
//! so the PR stays BLOCKED while it is in nobody's queue.
//!
//! The fix is to evaluate the repo's rules, not to special-case bots or keep an
//! account list: a PR returned by the `review:approved` search is queued when a
//! team rule on its base branch is unmet and the operator could meet it.
//!
//! # Pieces
//!
//! * Pure core: [`parse_rules`], [`current_reviews`], [`evaluate`],
//!   [`fallback_verdict`]. The clock is always a `now_secs` parameter.
//! * [`ReviewRulesCache`] (lives in `QueueCaches`): rules per
//!   `(repo, base branch)` (1 h, ETag), team members per team id (24 h, ETag),
//!   org id per owner (daemon life), a per-entry `version`, the per-poll
//!   counters, the rolling-hour window of charged requests and the global
//!   rate-limit pause.
//! * Reads: [`read_rules`], [`read_org_id`], [`read_members`], all through one
//!   conditional-GET helper that logs only closed enums, ids and counts. They
//!   deliberately do **not** use `etag_get_as`, whose failure line prints the
//!   URL (a repo slug and an org login).
//!
//! # Fallback
//!
//! When rules (or the membership a team rule needs) can't be read, today's
//! behaviour applies plus one guard: an approval from an account whose type is
//! `Bot` does not count. The entry is retried after 5 minutes, doubling to a
//! 60 minute cap; a rate-limit answer pauses every rule-path read.
//!
//! # Budget
//!
//! Per poll at most [`RULE_EVAL_MAX_PER_POLL`] candidates are evaluated over the
//! network, with at most [`RULES_READS_MAX_PER_POLL`] rules reads,
//! [`ORG_ID_READS_MAX_PER_POLL`] org-id read and [`TEAM_PAGES_MAX_PER_POLL`]
//! member pages, and never more than [`RULE_CORE_READS_MAX_PER_POLL`] rule-path
//! core requests in total (that overall cap also covers the commit-status read
//! `ci_state_for_sha` makes next to check-runs). Across any rolling hour no more
//! than [`RULE_CHARGED_MAX_PER_HOUR`] charged (non-304) requests go out. Reads
//! of a candidate's own `/pulls` and `/reviews` ([`current_get`]) cannot report
//! a 304 to the budget, so they are charged pessimistically.
//!
//! Steady state (nothing changed): per poll, one search (a 304 is free) and no
//! core reads; per hour, one conditional rules read per repo+branch a live
//! verdict leans on; per day, one conditional members read per team (an
//! unconditional one, up to three pages, for a team past one page). A 304 on
//! any of them keeps every verdict valid. When the approved search reports more
//! than one page of results, one further page is read per poll (conditional).
//!
//! # Verdict validity
//!
//! A cached per-PR verdict records the rules entry and membership entries it
//! was judged from ([`SourceStamp`]: entry key plus entry `version`) and is
//! valid while the PR's `updated_at` is unchanged *and* every one of those
//! versions is current. An entry's version moves when its content or
//! readability changes, never on a 304 or an identical re-read, so a source
//! refresh that finds nothing new costs one conditional read and invalidates
//! nothing. Entries are refreshed on their own clock (rules 1 h, membership
//! 24 h, or early after a manual refresh), not only when some PR is being
//! evaluated: the queue calls [`ReviewRulesCache::rules_due`] /
//! [`ReviewRulesCache::members_due`] for every source a live verdict leans on.
//! A team's members ETag covers page 1 only, so a team known to span more than
//! one page is re-read unconditionally (at most three pages a day).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use reqwest::header::IF_NONE_MATCH;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::data::{
    github_client::GithubClient,
    perri_queue_native::{api_base, base_headers, GITHUB_JSON_ACCEPT},
};

// ── Tunables ─────────────────────────────────────────────────────────────────

/// Candidates evaluated over the network per poll.
pub const RULE_EVAL_MAX_PER_POLL: u32 = 8;
/// Rules reads per poll.
pub const RULES_READS_MAX_PER_POLL: u32 = 3;
/// Org-id reads per poll (an owner's id is cached for the daemon's life).
pub const ORG_ID_READS_MAX_PER_POLL: u32 = 1;
/// Member pages per poll.
pub const TEAM_PAGES_MAX_PER_POLL: u32 = 3;
/// Every rule-path core request in one poll, whatever its kind.
pub const RULE_CORE_READS_MAX_PER_POLL: u32 = 31;
/// Charged (non-304) rule-path core requests in any rolling hour (6% of 5,000).
pub const RULE_CHARGED_MAX_PER_HOUR: usize = 300;

/// How long cached rules are served before a conditional re-read.
pub const RULES_TTL_SECS: u64 = 3600;
/// A manual refresh re-reads rules at most this often per entry.
pub const RULES_MANUAL_MIN_AGE_SECS: u64 = 300;
/// How long a team's membership is served before a conditional re-read.
pub const MEMBERS_TTL_SECS: u64 = 24 * 3600;
/// A manual refresh re-reads membership only when older than this.
pub const MEMBERS_MANUAL_MIN_AGE_SECS: u64 = 3600;
/// First retry delay after an unreadable answer; doubles to the cap.
pub const BACKOFF_BASE_SECS: u64 = 300;
pub const BACKOFF_MAX_SECS: u64 = 3600;
/// A rules entry whose refresh keeps failing is served this long past its last
/// good read; after that it is Unreadable and uses the fallback.
pub const RULES_HARD_LIMIT_SECS: u64 = 24 * 3600;
/// The same for a team's membership.
pub const MEMBERS_HARD_LIMIT_SECS: u64 = 7 * 24 * 3600;
/// Entries unused this long are dropped.
pub const ENTRY_IDLE_DROP_SECS: u64 = 24 * 3600;
/// The longest a rate-limit answer pauses the rule path.
pub const RATE_PAUSE_MAX_SECS: u64 = 3600;
/// Pause used when a rate-limit answer carries neither header.
const RATE_PAUSE_DEFAULT_SECS: u64 = 60;
const WINDOW_SECS: u64 = 3600;
/// `per_page` of the members read.
const MEMBERS_PAGE_SIZE: usize = 100;

// ── The closed fact ──────────────────────────────────────────────────────────

/// Why a rule-path read produced nothing. Closed on purpose: it is logged and
/// surfaced locally, so it can never carry a URL, name or body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFailure {
    Forbidden,
    NotFound,
    RateLimited,
    Server,
    Transport,
    Unparseable,
    TooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulesState {
    #[default]
    NotChecked,
    Ok,
    Degraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovedSearch {
    #[default]
    Ok,
    Failed,
}

/// Which source a failed read belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Rules,
    Membership,
    Reviews,
    Search,
}

/// The last failure per source kind. Enums only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastFailures {
    pub rules: Option<ReadFailure>,
    pub membership: Option<ReadFailure>,
    pub reviews: Option<ReadFailure>,
    pub search: Option<ReadFailure>,
}

/// What the rule path knows about its own health: enums and counts, no text and
/// no names. Visible locally (`perri.get_state`, daemon diagnostics) and never
/// put in a device frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRulesFact {
    pub state: RulesState,
    /// `(repo, branch)` pairs on the fallback because their rules can't be read.
    pub rules_unreadable: u32,
    /// Teams whose membership (or org id) can't be read.
    pub teams_unreadable: u32,
    /// The last failed read of each source kind; `None` while it is healthy.
    pub last_failure: LastFailures,
    pub approved_search: ApprovedSearch,
    /// The approved search reported more results than were read.
    pub truncated: bool,
    /// Candidates this poll that got no verdict (over a cap, or a read refused).
    pub deferred: u32,
    /// At the hourly ceiling, or inside a rate-limit pause.
    pub budget_paused: bool,
}

// ── Rules ────────────────────────────────────────────────────────────────────

/// A required-reviewers entry naming a team, with `minimum_approvals >= 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamRule {
    pub team_id: u64,
    pub minimum_approvals: u32,
}

/// What a branch's `pull_request` rules ask for, as far as the queue cares.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleSet {
    pub team_rules: Vec<TeamRule>,
    /// OR across rules.
    pub dismiss_stale_on_push: bool,
    /// OR across rules. Parsed but **not** honoured (it needs the last pusher).
    pub require_last_push_approval: bool,
}

#[derive(Deserialize)]
struct RawRule {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    parameters: serde_json::Value,
}

#[derive(Deserialize, Default)]
struct RawParams {
    #[serde(default)]
    dismiss_stale_reviews_on_push: bool,
    #[serde(default)]
    require_last_push_approval: bool,
    #[serde(default)]
    required_reviewers: Option<Vec<RawRequiredReviewer>>,
}

#[derive(Deserialize)]
struct RawRequiredReviewer {
    #[serde(default)]
    minimum_approvals: Option<u32>,
    #[serde(default)]
    reviewer: Option<RawReviewer>,
}

#[derive(Deserialize)]
struct RawReviewer {
    #[serde(default)]
    id: u64,
    #[serde(rename = "type", default)]
    kind: String,
}

/// Parse the `rules/branches/{branch}` response. Only `pull_request` rules are
/// read; every other type and every unknown field is ignored. `file_patterns`
/// is ignored too: any pattern is treated as applying (see the module docs of
/// the queue). `None` when the body is not a rules array.
pub fn parse_rules(body: &str) -> Option<RuleSet> {
    let raw: Vec<RawRule> = serde_json::from_str(body).ok()?;
    let mut set = RuleSet::default();
    let mut ignored_reviewer_types = 0usize;
    for rule in raw.into_iter().filter(|r| r.kind == "pull_request") {
        // A malformed `parameters` is one rule we cannot read, not a verdict.
        let params: RawParams = serde_json::from_value(rule.parameters).ok()?;
        set.dismiss_stale_on_push |= params.dismiss_stale_reviews_on_push;
        set.require_last_push_approval |= params.require_last_push_approval;
        for entry in params.required_reviewers.unwrap_or_default() {
            let Some(reviewer) = entry.reviewer else {
                continue;
            };
            if reviewer.kind != "Team" {
                ignored_reviewer_types += 1;
                continue;
            }
            // 0 means "added but optional": not a gate.
            let min = entry.minimum_approvals.unwrap_or(0);
            if min == 0 {
                continue;
            }
            let rule = TeamRule {
                team_id: reviewer.id,
                minimum_approvals: min,
            };
            if !set.team_rules.contains(&rule) {
                set.team_rules.push(rule);
            }
        }
    }
    if ignored_reviewer_types > 0 {
        debug!(
            ignored_reviewer_types,
            "perri review rules: non-team required reviewers ignored"
        );
    }
    Some(set)
}

// ── Reviews ──────────────────────────────────────────────────────────────────

/// One review as the evaluator needs it: the same shape from REST and GraphQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFact {
    /// REST-shaped login (a bot carries the `[bot]` suffix).
    pub login: String,
    /// The account's type is `Bot`.
    pub is_bot: bool,
    /// `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED` or `PENDING`.
    pub state: String,
    pub commit_sha: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentState {
    Approved,
    ChangesRequested,
    Dismissed,
}

/// A reviewer's standing on the PR right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentReview {
    /// Lowercased login.
    pub key: String,
    pub is_bot: bool,
    pub state: CurrentState,
    pub commit_sha: String,
}

/// Per reviewer (login, case-insensitive), the last review whose state is
/// `APPROVED`, `CHANGES_REQUESTED` or `DISMISSED`. `COMMENTED` and `PENDING`
/// change nothing, as on GitHub. Reviewers appear in first-seen order.
pub fn current_reviews(reviews: &[ReviewFact]) -> Vec<CurrentReview> {
    let mut out: Vec<CurrentReview> = Vec::new();
    for r in reviews {
        let state = match r.state.as_str() {
            "APPROVED" => CurrentState::Approved,
            "CHANGES_REQUESTED" => CurrentState::ChangesRequested,
            "DISMISSED" => CurrentState::Dismissed,
            _ => continue,
        };
        let key = r.login.to_ascii_lowercase();
        let current = CurrentReview {
            key: key.clone(),
            is_bot: r.is_bot,
            state,
            commit_sha: r.commit_sha.clone(),
        };
        match out.iter_mut().find(|c| c.key == key) {
            Some(slot) => *slot = current,
            None => out.push(current),
        }
    }
    out
}

/// What the rules say about one PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleVerdict {
    /// No team rule on the branch.
    NoTeamRule,
    /// Every team rule is met.
    Met,
    /// A team rule is unmet and the operator could meet it: queue the PR.
    UnmetOperatorCanSatisfy,
    /// A team rule is unmet but the operator cannot help (not in the team, or
    /// his approval already counts).
    UnmetOperatorCannot,
    /// Membership for a team rule was not available; the bool is
    /// [`fallback_verdict`].
    Fallback(bool),
}

impl RuleVerdict {
    /// Does this verdict put the PR in the queue?
    pub fn lists(self) -> bool {
        matches!(
            self,
            RuleVerdict::UnmetOperatorCanSatisfy | RuleVerdict::Fallback(true)
        )
    }
}

/// The fallback rule: list the PR when no non-Bot reviewer's current review is
/// `APPROVED`. An approval from a `Bot` account never counts.
pub fn fallback_verdict(reviews: &[ReviewFact]) -> bool {
    !current_reviews(reviews)
        .iter()
        .any(|c| c.state == CurrentState::Approved && !c.is_bot)
}

/// Evaluate a branch's rules against one PR's reviews.
///
/// `members_by_team` holds lowercased logins for every team whose membership
/// could be read; a team rule whose team is absent yields
/// [`RuleVerdict::Fallback`]. `me` is the operator's login (any case).
pub fn evaluate(
    rules: &RuleSet,
    members_by_team: &HashMap<u64, HashSet<String>>,
    reviews: &[ReviewFact],
    head_sha: &str,
    me: &str,
) -> RuleVerdict {
    if rules.team_rules.is_empty() {
        return RuleVerdict::NoTeamRule;
    }
    if rules
        .team_rules
        .iter()
        .any(|r| !members_by_team.contains_key(&r.team_id))
    {
        return RuleVerdict::Fallback(fallback_verdict(reviews));
    }

    let current = current_reviews(reviews);
    // An approval counts unless the rules dismiss stale approvals and it was
    // given on an older commit.
    let counts = |c: &CurrentReview| {
        c.state == CurrentState::Approved
            && (!rules.dismiss_stale_on_push || c.commit_sha == head_sha)
    };
    let me = me.to_ascii_lowercase();

    let unmet: Vec<&HashSet<String>> = rules
        .team_rules
        .iter()
        .filter_map(|rule| {
            let members = &members_by_team[&rule.team_id];
            let approvals = current
                .iter()
                .filter(|c| counts(c) && !c.is_bot && members.contains(&c.key))
                .count();
            ((approvals as u64) < u64::from(rule.minimum_approvals)).then_some(members)
        })
        .collect();

    if unmet.is_empty() {
        return RuleVerdict::Met;
    }
    if !unmet.iter().any(|members| members.contains(&me)) {
        return RuleVerdict::UnmetOperatorCannot;
    }
    // He cannot add a second approval.
    if current.iter().any(|c| c.key == me && counts(c)) {
        return RuleVerdict::UnmetOperatorCannot;
    }
    RuleVerdict::UnmetOperatorCanSatisfy
}

/// The cache entries a verdict was judged from, with their versions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceStamp {
    /// `((repo, base), version)`; `None` when no rules entry was consulted.
    pub rules: Option<((String, String), Option<u64>)>,
    /// `(team id, version)` for every team consulted.
    pub teams: Vec<(u64, Option<u64>)>,
}

/// A per-PR verdict kept between polls: valid while the PR's `updated_at` is
/// unchanged and every source it was judged from still has the same version.
#[derive(Debug, Clone)]
pub struct CachedVerdict {
    pub updated_at: Option<String>,
    pub sources: SourceStamp,
    pub head_sha: String,
    pub rule_review: bool,
    /// Kept past its validity because the replacement verdict could not be
    /// settled yet; it lists the PR until that verdict arrives.
    pub stale: bool,
}

// ── Cache ────────────────────────────────────────────────────────────────────

/// A readable entry whose last refresh failed: it keeps serving its previous
/// content and is retried at `retry_at`.
#[derive(Clone, Copy)]
struct Stale {
    retry_at: u64,
    failures: u32,
}

enum RulesEntry {
    Readable {
        rules: RuleSet,
        etag: Option<String>,
        fetched_at: u64,
        stale: Option<Stale>,
    },
    Unreadable {
        retry_at: u64,
        failures: u32,
    },
}

enum MembersEntry {
    Readable {
        logins: HashSet<String>,
        etag: Option<String>,
        fetched_at: u64,
        stale: Option<Stale>,
    },
    Unreadable {
        retry_at: u64,
        failures: u32,
    },
}

struct Slot<T> {
    entry: T,
    last_used: u64,
    /// Moves when the entry's content or readability changes.
    version: u64,
}

/// The answer to "what are the rules for this branch?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesLookup {
    Known(RuleSet),
    /// Unreadable (inside its backoff, or the read just failed): fall back.
    Unreadable,
    /// No answer yet and no read allowed this poll: defer.
    Unknown,
}

/// The answer to "who is on this team?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MembersLookup {
    Known(HashSet<String>),
    Unreadable,
    Unknown,
}

/// Per-poll counters, the rolling-hour window and the rate-limit pause.
#[derive(Default)]
struct Budget {
    rules_reads: u32,
    org_reads: u32,
    team_pages: u32,
    core_reads: u32,
    evals: u32,
    deferred: u32,
    /// Seconds at which charged requests went out, ascending.
    charged: VecDeque<u64>,
    rate_pause_until: u64,
}

impl Budget {
    fn begin_poll(&mut self) {
        self.rules_reads = 0;
        self.org_reads = 0;
        self.team_pages = 0;
        self.core_reads = 0;
        self.evals = 0;
        self.deferred = 0;
    }

    fn window_len(&self, now: u64) -> usize {
        self.charged
            .iter()
            .rev()
            .take_while(|t| t.saturating_add(WINDOW_SECS) > now)
            .count()
    }

    fn at_ceiling(&self, now: u64) -> bool {
        self.window_len(now) >= RULE_CHARGED_MAX_PER_HOUR
    }

    /// At the hourly ceiling, or inside a rate-limit pause.
    fn paused(&self, now: u64) -> bool {
        now < self.rate_pause_until || self.at_ceiling(now)
    }

    /// Reserve `n` requests in this poll's total without charging the window
    /// (the cond-get helper charges after it sees a non-304).
    ///
    /// `rule_read` marks the rules / org-id / members reads, which a rate-limit
    /// pause stops. A candidate's own reads (`/pulls`, `/reviews`, CI) are the
    /// ones the other buckets make anyway: they stop only at the ceiling or the
    /// per-poll cap, because a fallback verdict needs the reviews and the
    /// fallback is exactly what an unreadable-rules answer asks for.
    fn reserve(&mut self, now: u64, n: u32, rule_read: bool) -> bool {
        if self.at_ceiling(now)
            || (rule_read && now < self.rate_pause_until)
            || self.core_reads + n > RULE_CORE_READS_MAX_PER_POLL
        {
            return false;
        }
        self.core_reads += n;
        true
    }

    fn charge(&mut self, now: u64) {
        while self
            .charged
            .front()
            .is_some_and(|t| t.saturating_add(WINDOW_SECS) <= now)
        {
            self.charged.pop_front();
        }
        self.charged.push_back(now);
    }

    fn pause_until(&mut self, until: u64) {
        self.rate_pause_until = self.rate_pause_until.max(until);
    }
}

/// Everything the rule path remembers between polls.
#[derive(Default)]
pub struct ReviewRulesCache {
    rules: HashMap<(String, String), Slot<RulesEntry>>,
    members: HashMap<u64, Slot<MembersEntry>>,
    org_ids: HashMap<String, u64>,
    version_counter: u64,
    manual_refresh_at: Option<u64>,
    budget: Budget,
    last_failures: LastFailures,
    approved_search_failed: bool,
    approved_total: u64,
    approved_truncated: bool,
    /// Candidates whose last network evaluation hit a failed read:
    /// `(repo, number) -> (consecutive failures, retry_at)`.
    read_failures: HashMap<(String, u64), (u32, u64)>,
    checked: bool,
}

fn backoff_secs(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(16);
    BACKOFF_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(BACKOFF_MAX_SECS)
}

/// Past its TTL, or manually refreshed since it was read (and old enough).
fn is_due(fetched_at: u64, manual: Option<u64>, now: u64, ttl: u64, manual_min_age: u64) -> bool {
    let age = now.saturating_sub(fetched_at);
    let early = manual.is_some_and(|m| fetched_at < m) && age >= manual_min_age;
    age >= ttl || early
}

impl ReviewRulesCache {
    /// Start a poll: reset the per-poll counters and drop idle entries.
    pub fn begin_poll(&mut self, now: u64) {
        self.budget.begin_poll();
        self.rules
            .retain(|_, s| now.saturating_sub(s.last_used) <= ENTRY_IDLE_DROP_SECS);
        self.members
            .retain(|_, s| now.saturating_sub(s.last_used) <= ENTRY_IDLE_DROP_SECS);
    }

    fn next_version(&mut self) -> u64 {
        self.version_counter += 1;
        self.version_counter
    }

    /// The version of the rules entry for `(repo, base)`, if there is one.
    pub fn rules_version(&self, repo: &str, base: &str) -> Option<u64> {
        self.rules
            .get(&(repo.to_owned(), base.to_owned()))
            .map(|s| s.version)
    }

    /// The ids (as decimal strings) of every cached team whose membership says
    /// `me` belongs to it.  No request: teams not in the cache are unknown.
    pub fn my_team_ids(&self, me: &str) -> Vec<String> {
        let me = me.to_ascii_lowercase();
        let mut ids: Vec<u64> = self
            .members
            .iter()
            .filter_map(|(id, slot)| match &slot.entry {
                MembersEntry::Readable { logins, .. } if logins.contains(&me) => Some(*id),
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        ids.into_iter().map(|id| id.to_string()).collect()
    }

    /// The version of the members entry for `team_id`, if there is one.
    pub fn members_version(&self, team_id: u64) -> Option<u64> {
        self.members.get(&team_id).map(|s| s.version)
    }

    /// The stamp of the entries a verdict is being judged from.
    pub fn stamp(&self, repo: &str, base: &str, teams: impl Iterator<Item = u64>) -> SourceStamp {
        SourceStamp {
            rules: (!base.is_empty()).then(|| {
                (
                    (repo.to_owned(), base.to_owned()),
                    self.rules_version(repo, base),
                )
            }),
            teams: teams.map(|t| (t, self.members_version(t))).collect(),
        }
    }

    /// Every source `stamp` names still has the version it was judged from.
    pub fn stamp_is_current(&self, stamp: &SourceStamp) -> bool {
        stamp
            .rules
            .as_ref()
            .is_none_or(|((r, b), v)| self.rules_version(r, b) == *v)
            && stamp
                .teams
                .iter()
                .all(|(t, v)| self.members_version(*t) == *v)
    }

    /// Mark the rules entry as in use, so a live verdict's source is never
    /// idle-dropped, and say whether it is due for a conditional re-read (past
    /// its TTL, refreshed manually since it was read, or retry-able).
    pub fn rules_due(&mut self, repo: &str, base: &str, now: u64) -> bool {
        let manual = self.manual_refresh_at;
        let key = (repo.to_owned(), base.to_owned());
        self.expire_rules(&key, now);
        let Some(slot) = self.rules.get_mut(&key) else {
            return false;
        };
        slot.last_used = now;
        match &slot.entry {
            RulesEntry::Readable {
                stale: Some(stale), ..
            } => now >= stale.retry_at,
            RulesEntry::Readable { fetched_at, .. } => is_due(
                *fetched_at,
                manual,
                now,
                RULES_TTL_SECS,
                RULES_MANUAL_MIN_AGE_SECS,
            ),
            RulesEntry::Unreadable { retry_at, .. } => now >= *retry_at,
        }
    }

    /// [`rules_due`](Self::rules_due) for a team's members.
    pub fn members_due(&mut self, team_id: u64, now: u64) -> bool {
        let manual = self.manual_refresh_at;
        self.expire_members(team_id, now);
        let Some(slot) = self.members.get_mut(&team_id) else {
            return false;
        };
        slot.last_used = now;
        match &slot.entry {
            MembersEntry::Readable {
                stale: Some(stale), ..
            } => now >= stale.retry_at,
            MembersEntry::Readable { fetched_at, .. } => is_due(
                *fetched_at,
                manual,
                now,
                MEMBERS_TTL_SECS,
                MEMBERS_MANUAL_MIN_AGE_SECS,
            ),
            MembersEntry::Unreadable { retry_at, .. } => now >= *retry_at,
        }
    }

    /// Record that a read of `source` failed or, with `None`, succeeded.
    pub fn note_read(&mut self, source: Source, failure: Option<ReadFailure>) {
        let f = &mut self.last_failures;
        match source {
            Source::Rules => f.rules = failure,
            Source::Membership => f.membership = failure,
            Source::Reviews => f.reviews = failure,
            Source::Search => f.search = failure,
        }
    }

    /// The approved search's outcome, and (when it succeeded) how many results
    /// it reported against how many were read.
    pub fn note_approved_truncation(&mut self, total: u64, read: usize) {
        self.approved_total = total;
        self.approved_truncated = total > read as u64;
    }

    /// Whether a candidate's evaluation is still inside the back-off a failed
    /// read earned it.
    pub fn read_blocked(&self, key: &(String, u64), now: u64) -> bool {
        self.read_failures
            .get(key)
            .is_some_and(|(_, retry_at)| now < *retry_at)
    }

    /// A candidate's own read (`/pulls`, `/reviews`) failed: no verdict, and no
    /// retry until the back-off has passed.
    pub fn note_read_failure(&mut self, key: (String, u64), now: u64) {
        let failures = self.read_failures.get(&key).map_or(0, |(f, _)| *f) + 1;
        self.read_failures
            .insert(key, (failures, now + backoff_secs(failures)));
    }

    /// The candidate settled, or is no longer a candidate.
    pub fn clear_read_failure(&mut self, key: &(String, u64)) {
        self.read_failures.remove(key);
    }

    /// Forget back-offs of candidates the approved search no longer returns.
    pub fn retain_read_failures(&mut self, keep: impl Fn(&(String, u64)) -> bool) {
        self.read_failures.retain(|k, _| keep(k));
    }

    /// The `total_count` of the last 200 answer (used on a 304).
    pub fn approved_total(&self) -> u64 {
        self.approved_total
    }

    /// A manual full refresh ("dirty" / "refresh") asks for an early re-read of
    /// rules (at most once per 5 minutes per entry) and of membership older than
    /// an hour.
    pub fn note_manual_refresh(&mut self, now: u64) {
        self.manual_refresh_at = Some(now);
    }

    pub fn set_approved_search(&mut self, failure: Option<ReadFailure>) {
        self.approved_search_failed = failure.is_some();
        self.note_read(Source::Search, failure);
    }

    /// Count a candidate the poll could not settle.
    pub fn note_deferred(&mut self, n: u32) {
        self.budget.deferred += n;
    }

    /// Start evaluating one candidate over the network, if the per-poll
    /// candidate cap and the budget allow. Reserves the candidate's first read.
    pub fn try_start_eval(&mut self, now: u64) -> bool {
        if self.budget.evals >= RULE_EVAL_MAX_PER_POLL {
            return false;
        }
        // The candidate's `/pulls/{n}` read is the first of its reads.
        if !self.try_core_reads(now, 1) {
            return false;
        }
        self.budget.evals += 1;
        true
    }

    /// Reserve `n` core reads made through the shared `etag_get` (which cannot
    /// report a 304, so each is charged to the hourly window as if it were
    /// not). `false` when a cap, the hourly ceiling or a rate-limit pause says no.
    pub fn try_core_reads(&mut self, now: u64, n: u32) -> bool {
        if !self.budget.reserve(now, n, false) {
            return false;
        }
        for _ in 0..n {
            self.budget.charge(now);
        }
        true
    }

    /// Rules for `(repo, base)`, reading them when stale and the budget allows.
    pub async fn rules_for(
        &mut self,
        client: &GithubClient,
        repo: &str,
        base: &str,
        now: u64,
    ) -> RulesLookup {
        self.checked = true;
        let key = (repo.to_owned(), base.to_owned());
        let manual = self.manual_refresh_at;
        self.expire_rules(&key, now);

        let (etag, stale_rules, was_readable, prev_version) = match self.rules.get_mut(&key) {
            Some(slot) => {
                slot.last_used = now;
                let version = Some(slot.version);
                match &slot.entry {
                    RulesEntry::Readable {
                        rules,
                        etag,
                        fetched_at,
                        stale,
                    } => {
                        let due = match stale {
                            Some(stale) => now >= stale.retry_at,
                            None => is_due(
                                *fetched_at,
                                manual,
                                now,
                                RULES_TTL_SECS,
                                RULES_MANUAL_MIN_AGE_SECS,
                            ),
                        };
                        if !due {
                            return RulesLookup::Known(rules.clone());
                        }
                        (etag.clone(), Some(rules.clone()), true, version)
                    }
                    RulesEntry::Unreadable { retry_at, .. } => {
                        if now < *retry_at {
                            return RulesLookup::Unreadable;
                        }
                        (None, None, false, version)
                    }
                }
            }
            None => (None, None, false, None),
        };
        let existed = self.rules.contains_key(&key);

        if self.budget.rules_reads >= RULES_READS_MAX_PER_POLL || !self.budget.reserve(now, 1, true)
        {
            return match (stale_rules, existed) {
                (Some(rules), _) => RulesLookup::Known(rules),
                (None, true) => RulesLookup::Unreadable,
                (None, false) => RulesLookup::Unknown,
            };
        }
        self.budget.rules_reads += 1;

        match read_rules(client, &mut self.budget, repo, base, etag.as_deref(), now).await {
            Ok(RulesRead::NotModified) => {
                let rules = stale_rules.unwrap_or_default();
                // Unchanged: the entry keeps its version, so verdicts stay valid.
                let version = prev_version.unwrap_or_else(|| self.next_version());
                self.rules.insert(
                    key,
                    Slot {
                        entry: RulesEntry::Readable {
                            rules: rules.clone(),
                            etag,
                            fetched_at: now,
                            stale: None,
                        },
                        last_used: now,
                        version,
                    },
                );
                self.note_read(Source::Rules, None);
                RulesLookup::Known(rules)
            }
            Ok(RulesRead::Fresh { rules, etag }) => {
                let unchanged = was_readable && stale_rules.as_ref() == Some(&rules);
                let version = match prev_version {
                    Some(v) if unchanged => v,
                    _ => self.next_version(),
                };
                self.rules.insert(
                    key,
                    Slot {
                        entry: RulesEntry::Readable {
                            rules: rules.clone(),
                            etag,
                            fetched_at: now,
                            stale: None,
                        },
                        last_used: now,
                        version,
                    },
                );
                self.note_read(Source::Rules, None);
                RulesLookup::Known(rules)
            }
            Err(failure) => self.rules_failed(key, failure, now),
        }
    }

    /// A rules read failed. A readable entry keeps serving its last good
    /// content (stale, retried under the back-off); an entry never read, or
    /// stale past the hard limit, becomes Unreadable.
    fn rules_failed(
        &mut self,
        key: (String, String),
        failure: ReadFailure,
        now: u64,
    ) -> RulesLookup {
        self.note_read(Source::Rules, Some(failure));
        let (prev_failures, version, was_unreadable) = match self.rules.get(&key) {
            Some(Slot {
                entry: RulesEntry::Readable { stale, .. },
                version,
                ..
            }) => (stale.map_or(0, |s| s.failures), Some(*version), false),
            Some(Slot {
                entry: RulesEntry::Unreadable { failures, .. },
                version,
                ..
            }) => (*failures, Some(*version), true),
            None => (0, None, false),
        };
        let failures = prev_failures + 1;
        let retry_at = self.retry_at(now, failures, failure);
        if let Some(Slot {
            entry:
                RulesEntry::Readable {
                    rules,
                    fetched_at,
                    stale,
                    ..
                },
            ..
        }) = self.rules.get_mut(&key)
        {
            if now.saturating_sub(*fetched_at) < RULES_HARD_LIMIT_SECS {
                *stale = Some(Stale { retry_at, failures });
                return RulesLookup::Known(rules.clone());
            }
        }
        // Still unreadable: same version, so a fallback verdict stays valid
        // across retries. Newly unreadable: a new version.
        let version = match version {
            Some(v) if was_unreadable => v,
            _ => self.next_version(),
        };
        self.rules.insert(
            key,
            Slot {
                entry: RulesEntry::Unreadable { retry_at, failures },
                last_used: now,
                version,
            },
        );
        RulesLookup::Unreadable
    }

    /// A stale rules entry past the hard limit becomes Unreadable.
    fn expire_rules(&mut self, key: &(String, String), now: u64) {
        let Some(Slot {
            entry:
                RulesEntry::Readable {
                    fetched_at,
                    stale: Some(stale),
                    ..
                },
            ..
        }) = self.rules.get(key)
        else {
            return;
        };
        if now.saturating_sub(*fetched_at) < RULES_HARD_LIMIT_SECS {
            return;
        }
        let entry = RulesEntry::Unreadable {
            retry_at: stale.retry_at,
            failures: stale.failures,
        };
        let version = self.next_version();
        if let Some(slot) = self.rules.get_mut(key) {
            slot.entry = entry;
            slot.version = version;
        }
    }

    /// What is cached for `(repo, base)`, with no request and no clock.
    pub fn peek_rules(&self, repo: &str, base: &str) -> RulesLookup {
        match self.rules.get(&(repo.to_owned(), base.to_owned())) {
            Some(Slot {
                entry: RulesEntry::Readable { rules, .. },
                ..
            }) => RulesLookup::Known(rules.clone()),
            Some(_) => RulesLookup::Unreadable,
            None => RulesLookup::Unknown,
        }
    }

    /// Members of `team_id`, reading the org id and the member pages when stale
    /// and the budget allows.
    pub async fn members_for(
        &mut self,
        client: &GithubClient,
        owner: &str,
        team_id: u64,
        now: u64,
    ) -> MembersLookup {
        self.checked = true;
        let manual = self.manual_refresh_at;
        self.expire_members(team_id, now);

        let (etag, stale, was_readable, prev_version) = match self.members.get_mut(&team_id) {
            Some(slot) => {
                slot.last_used = now;
                let version = Some(slot.version);
                match &slot.entry {
                    MembersEntry::Readable {
                        logins,
                        etag,
                        fetched_at,
                        stale,
                    } => {
                        let due = match stale {
                            Some(stale) => now >= stale.retry_at,
                            None => is_due(
                                *fetched_at,
                                manual,
                                now,
                                MEMBERS_TTL_SECS,
                                MEMBERS_MANUAL_MIN_AGE_SECS,
                            ),
                        };
                        if !due {
                            return MembersLookup::Known(logins.clone());
                        }
                        // The ETag covers page 1 only: a team known to span
                        // more than one page is re-read unconditionally.
                        let etag = etag.clone().filter(|_| logins.len() < MEMBERS_PAGE_SIZE);
                        (etag, Some(logins.clone()), true, version)
                    }
                    MembersEntry::Unreadable { retry_at, .. } => {
                        if now < *retry_at {
                            return MembersLookup::Unreadable;
                        }
                        (None, None, false, version)
                    }
                }
            }
            None => (None, None, false, None),
        };
        let existed = self.members.contains_key(&team_id);

        let unavailable = |stale: Option<HashSet<String>>| match (stale, existed) {
            (Some(l), _) => MembersLookup::Known(l),
            (None, true) => MembersLookup::Unreadable,
            (None, false) => MembersLookup::Unknown,
        };

        // The org id, once per owner for the daemon's life.
        let org_id = match self.org_ids.get(owner) {
            Some(id) => *id,
            None => {
                if self.budget.org_reads >= ORG_ID_READS_MAX_PER_POLL
                    || !self.budget.reserve(now, 1, true)
                {
                    return unavailable(stale);
                }
                self.budget.org_reads += 1;
                match read_org_id(client, &mut self.budget, owner, now).await {
                    Ok(id) => {
                        self.org_ids.insert(owner.to_owned(), id);
                        id
                    }
                    Err(failure) => return self.members_failed(team_id, failure, now),
                }
            }
        };

        match read_members(
            client,
            &mut self.budget,
            org_id,
            team_id,
            etag.as_deref(),
            now,
        )
        .await
        {
            Ok(MembersRead::Deferred) => unavailable(stale),
            Ok(MembersRead::NotModified) => {
                let logins = stale.unwrap_or_default();
                let version = prev_version.unwrap_or_else(|| self.next_version());
                self.members.insert(
                    team_id,
                    Slot {
                        entry: MembersEntry::Readable {
                            logins: logins.clone(),
                            etag,
                            fetched_at: now,
                            stale: None,
                        },
                        last_used: now,
                        version,
                    },
                );
                self.note_read(Source::Membership, None);
                MembersLookup::Known(logins)
            }
            Ok(MembersRead::Fresh { logins, etag }) => {
                let unchanged = was_readable && stale.as_ref() == Some(&logins);
                let version = match prev_version {
                    Some(v) if unchanged => v,
                    _ => self.next_version(),
                };
                self.members.insert(
                    team_id,
                    Slot {
                        entry: MembersEntry::Readable {
                            logins: logins.clone(),
                            etag,
                            fetched_at: now,
                            stale: None,
                        },
                        last_used: now,
                        version,
                    },
                );
                self.note_read(Source::Membership, None);
                MembersLookup::Known(logins)
            }
            Err(failure) => self.members_failed(team_id, failure, now),
        }
    }

    /// What is cached for `team_id`, with no request and no clock.
    pub fn peek_members(&self, team_id: u64) -> MembersLookup {
        match self.members.get(&team_id) {
            Some(Slot {
                entry: MembersEntry::Readable { logins, .. },
                ..
            }) => MembersLookup::Known(logins.clone()),
            Some(_) => MembersLookup::Unreadable,
            None => MembersLookup::Unknown,
        }
    }

    /// A membership read failed: the same policy as [`Self::rules_failed`].
    fn members_failed(&mut self, team_id: u64, failure: ReadFailure, now: u64) -> MembersLookup {
        self.note_read(Source::Membership, Some(failure));
        let (prev_failures, version, was_unreadable) = match self.members.get(&team_id) {
            Some(Slot {
                entry: MembersEntry::Readable { stale, .. },
                version,
                ..
            }) => (stale.map_or(0, |s| s.failures), Some(*version), false),
            Some(Slot {
                entry: MembersEntry::Unreadable { failures, .. },
                version,
                ..
            }) => (*failures, Some(*version), true),
            None => (0, None, false),
        };
        let failures = prev_failures + 1;
        let retry_at = self.retry_at(now, failures, failure);
        if let Some(Slot {
            entry:
                MembersEntry::Readable {
                    logins,
                    fetched_at,
                    stale,
                    ..
                },
            ..
        }) = self.members.get_mut(&team_id)
        {
            if now.saturating_sub(*fetched_at) < MEMBERS_HARD_LIMIT_SECS {
                *stale = Some(Stale { retry_at, failures });
                return MembersLookup::Known(logins.clone());
            }
        }
        let version = match version {
            Some(v) if was_unreadable => v,
            _ => self.next_version(),
        };
        self.members.insert(
            team_id,
            Slot {
                entry: MembersEntry::Unreadable { retry_at, failures },
                last_used: now,
                version,
            },
        );
        MembersLookup::Unreadable
    }

    /// A stale members entry past the hard limit becomes Unreadable.
    fn expire_members(&mut self, team_id: u64, now: u64) {
        let Some(Slot {
            entry:
                MembersEntry::Readable {
                    fetched_at,
                    stale: Some(stale),
                    ..
                },
            ..
        }) = self.members.get(&team_id)
        else {
            return;
        };
        if now.saturating_sub(*fetched_at) < MEMBERS_HARD_LIMIT_SECS {
            return;
        }
        let entry = MembersEntry::Unreadable {
            retry_at: stale.retry_at,
            failures: stale.failures,
        };
        let version = self.next_version();
        if let Some(slot) = self.members.get_mut(&team_id) {
            slot.entry = entry;
            slot.version = version;
        }
    }

    fn retry_at(&self, now: u64, failures: u32, failure: ReadFailure) -> u64 {
        let backoff = now + backoff_secs(failures);
        if failure == ReadFailure::RateLimited {
            backoff.max(self.budget.rate_pause_until)
        } else {
            backoff
        }
    }

    /// The closed fact for the snapshot.
    pub fn fact(&self, now: u64) -> ReviewRulesFact {
        let rules_unreadable = self
            .rules
            .values()
            .filter(|s| matches!(s.entry, RulesEntry::Unreadable { .. }))
            .count() as u32;
        let teams_unreadable = self
            .members
            .values()
            .filter(|s| matches!(s.entry, MembersEntry::Unreadable { .. }))
            .count() as u32;
        let rules_stale = self
            .rules
            .values()
            .any(|s| matches!(s.entry, RulesEntry::Readable { stale: Some(_), .. }));
        let teams_stale = self
            .members
            .values()
            .any(|s| matches!(s.entry, MembersEntry::Readable { stale: Some(_), .. }));
        let unreadable = rules_unreadable + teams_unreadable;
        let state = if unreadable > 0 {
            RulesState::Degraded
        } else if self.checked {
            RulesState::Ok
        } else {
            RulesState::NotChecked
        };
        ReviewRulesFact {
            state,
            rules_unreadable,
            teams_unreadable,
            last_failure: LastFailures {
                rules: self
                    .last_failures
                    .rules
                    .filter(|_| rules_unreadable > 0 || rules_stale),
                membership: self
                    .last_failures
                    .membership
                    .filter(|_| teams_unreadable > 0 || teams_stale),
                reviews: self.last_failures.reviews,
                search: self
                    .last_failures
                    .search
                    .filter(|_| self.approved_search_failed),
            },
            truncated: self.approved_truncated,
            approved_search: if self.approved_search_failed {
                ApprovedSearch::Failed
            } else {
                ApprovedSearch::Ok
            },
            deferred: self.budget.deferred,
            budget_paused: self.budget.paused(now),
        }
    }

    /// Shift every stored time back by `secs`, as if that much time had passed.
    /// For tests.
    #[doc(hidden)]
    pub fn age_by(&mut self, secs: u64) {
        for slot in self.rules.values_mut() {
            slot.last_used = slot.last_used.saturating_sub(secs);
            match &mut slot.entry {
                RulesEntry::Readable {
                    fetched_at, stale, ..
                } => {
                    *fetched_at = fetched_at.saturating_sub(secs);
                    if let Some(st) = stale {
                        st.retry_at = st.retry_at.saturating_sub(secs);
                    }
                }
                RulesEntry::Unreadable { retry_at, .. } => {
                    *retry_at = retry_at.saturating_sub(secs)
                }
            }
        }
        for slot in self.members.values_mut() {
            slot.last_used = slot.last_used.saturating_sub(secs);
            match &mut slot.entry {
                MembersEntry::Readable {
                    fetched_at, stale, ..
                } => {
                    *fetched_at = fetched_at.saturating_sub(secs);
                    if let Some(st) = stale {
                        st.retry_at = st.retry_at.saturating_sub(secs);
                    }
                }
                MembersEntry::Unreadable { retry_at, .. } => {
                    *retry_at = retry_at.saturating_sub(secs)
                }
            }
        }
        for (_, retry_at) in self.read_failures.values_mut() {
            *retry_at = retry_at.saturating_sub(secs);
        }
        self.manual_refresh_at = self.manual_refresh_at.map(|t| t.saturating_sub(secs));
        self.budget.rate_pause_until = self.budget.rate_pause_until.saturating_sub(secs);
        for t in &mut self.budget.charged {
            *t = t.saturating_sub(secs);
        }
    }

    #[cfg(test)]
    fn charge_for_test(&mut self, now: u64, n: usize) {
        for _ in 0..n {
            self.budget.charge(now);
        }
    }
}

/// Decide a probed PR's `rule_review` from the caches alone, issuing no request.
/// `None` when the caches can't answer (the caller keeps the previous value).
///
/// `approved` is `reviewDecision == APPROVED`, the per-PR equivalent of the
/// `review:approved` search that feeds the poll's rule path.
pub fn rule_review_from_cache(
    cache: &ReviewRulesCache,
    repo: &str,
    base: &str,
    approved: bool,
    reviews: &[ReviewFact],
    head_sha: &str,
    me: &str,
) -> Option<bool> {
    if !approved {
        return Some(false);
    }
    let rules = match cache.peek_rules(repo, base) {
        RulesLookup::Known(r) => r,
        RulesLookup::Unreadable => return Some(fallback_verdict(reviews)),
        RulesLookup::Unknown => return None,
    };
    if rules.team_rules.is_empty() {
        return Some(false);
    }
    let mut members_by_team = HashMap::new();
    let mut fallback = false;
    for rule in &rules.team_rules {
        match cache.peek_members(rule.team_id) {
            MembersLookup::Known(m) => {
                members_by_team.insert(rule.team_id, m);
            }
            MembersLookup::Unreadable => fallback = true,
            MembersLookup::Unknown => return None,
        }
    }
    if fallback {
        return Some(fallback_verdict(reviews));
    }
    Some(evaluate(&rules, &members_by_team, reviews, head_sha, me).lists())
}

// ── Reads ────────────────────────────────────────────────────────────────────

enum Fetched {
    NotModified,
    Ok {
        etag: Option<String>,
        next: Option<String>,
        body: String,
    },
}

/// One conditional GET. Charges the hourly window for any answer but a 304 and
/// records a rate-limit pause. Logs nothing but a closed enum.
async fn cond_get(
    client: &GithubClient,
    budget: &mut Budget,
    url: &str,
    etag: Option<&str>,
    now: u64,
) -> Result<Fetched, ReadFailure> {
    let mut headers = base_headers(client);
    if let Some(v) = etag.and_then(|e| e.parse().ok()) {
        headers.insert(IF_NONE_MATCH, v);
    }
    let resp = match client.http.get(url).headers(headers).send().await {
        Ok(r) => r,
        Err(_) => return Err(ReadFailure::Transport),
    };
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(Fetched::NotModified);
    }
    budget.charge(now);

    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };

    if status.is_success() {
        let etag = header("etag");
        let next = header("link").and_then(|l| next_link(&l));
        return match resp.text().await {
            Ok(body) => Ok(Fetched::Ok { etag, next, body }),
            Err(_) => Err(ReadFailure::Transport),
        };
    }

    let rate_limited = status.as_u16() == 429
        || (status.as_u16() == 403
            && (header("x-ratelimit-remaining").as_deref() == Some("0")
                || header("retry-after").is_some()));
    if rate_limited {
        let wait = header("retry-after")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .or_else(|| {
                header("x-ratelimit-reset")
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|reset| reset.saturating_sub(now))
            })
            .unwrap_or(RATE_PAUSE_DEFAULT_SECS)
            .min(RATE_PAUSE_MAX_SECS);
        budget.pause_until(now + wait);
        return Err(ReadFailure::RateLimited);
    }
    Err(failure_for_status(status.as_u16()))
}

/// The closed reason for a non-2xx, non-304 answer.
pub fn failure_for_status(status: u16) -> ReadFailure {
    match status {
        429 => ReadFailure::RateLimited,
        401 | 403 => ReadFailure::Forbidden,
        404 | 410 => ReadFailure::NotFound,
        500..=599 => ReadFailure::Server,
        _ => ReadFailure::Unparseable,
    }
}

/// A conditional GET whose answer is always the endpoint's *current* one: a 2xx
/// (stored in the shared caches) or a 304 (served from them). Any other answer
/// is an error: unlike `etag_get`, a non-2xx never serves the last cached body,
/// so a stale body is never judged as if it were fresh. Shares the ETag and
/// body caches (and their keys) with `etag_get`. Logs only `kind` and the
/// status, never the URL.
pub async fn current_get(
    client: &GithubClient,
    url: &str,
    kind: &'static str,
    etags: &Arc<Mutex<HashMap<String, String>>>,
    bodies: &Arc<Mutex<HashMap<String, String>>>,
) -> Result<String, ReadFailure> {
    let key = format!("{GITHUB_JSON_ACCEPT}|{url}");
    let existing = etags.lock().unwrap().get(&key).cloned();
    let mut headers = base_headers(client);
    if let Some(v) = existing.and_then(|e| e.parse().ok()) {
        headers.insert(IF_NONE_MATCH, v);
    }
    let fail = |failure: ReadFailure| {
        debug!(kind, ?failure, "perri review rules: read failed");
        Err(failure)
    };
    let resp = match client.http.get(url).headers(headers).send().await {
        Ok(r) => r,
        Err(_) => return fail(ReadFailure::Transport),
    };
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_MODIFIED {
        let cached = bodies.lock().unwrap().get(&key).cloned();
        return match cached {
            Some(body) => Ok(body),
            None => {
                // An ETag for a body we no longer hold: drop it and read afresh next time.
                etags.lock().unwrap().remove(&key);
                fail(ReadFailure::Unparseable)
            }
        };
    }
    if !status.is_success() {
        return fail(failure_for_status(status.as_u16()));
    }
    // The ETag is stored only together with a fully read body: a body that dies
    // mid-stream must not let a later 304 serve the previous body as current.
    let new_etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    match resp.text().await {
        Ok(body) => {
            if let Some(etag) = new_etag {
                etags.lock().unwrap().insert(key.clone(), etag);
            }
            bodies.lock().unwrap().insert(key, body.clone());
            Ok(body)
        }
        Err(_) => fail(ReadFailure::Transport),
    }
}

/// The `rel="next"` target of a `Link` header, if it points at the API host.
fn next_link(link: &str) -> Option<String> {
    link.split(',')
        .find(|part| part.contains("rel=\"next\""))
        .and_then(|part| {
            let start = part.find('<')? + 1;
            let end = part.find('>')?;
            part.get(start..end).map(str::to_owned)
        })
}

pub enum RulesRead {
    NotModified,
    Fresh {
        rules: RuleSet,
        etag: Option<String>,
    },
}

async fn read_rules(
    client: &GithubClient,
    budget: &mut Budget,
    repo: &str,
    base: &str,
    etag: Option<&str>,
    now: u64,
) -> Result<RulesRead, ReadFailure> {
    let url = format!(
        "{}/repos/{repo}/rules/branches/{}?per_page=100",
        api_base(),
        url::form_urlencoded::byte_serialize(base.as_bytes()).collect::<String>()
    );
    let result = match cond_get(client, budget, &url, etag, now).await? {
        Fetched::NotModified => Ok(RulesRead::NotModified),
        Fetched::Ok { etag, body, .. } => match parse_rules(&body) {
            Some(rules) => Ok(RulesRead::Fresh { rules, etag }),
            None => Err(ReadFailure::Unparseable),
        },
    };
    if let Err(failure) = &result {
        debug!(?failure, "perri review rules: rules read failed");
    }
    result
}

async fn read_org_id(
    client: &GithubClient,
    budget: &mut Budget,
    owner: &str,
    now: u64,
) -> Result<u64, ReadFailure> {
    #[derive(Deserialize)]
    struct Org {
        id: u64,
    }
    let url = format!("{}/orgs/{owner}", api_base());
    let result = match cond_get(client, budget, &url, None, now).await? {
        // No ETag was sent, so a 304 is not an answer GitHub can give.
        Fetched::NotModified => Err(ReadFailure::Unparseable),
        Fetched::Ok { body, .. } => serde_json::from_str::<Org>(&body)
            .map(|o| o.id)
            .map_err(|_| ReadFailure::Unparseable),
    };
    if let Err(failure) = &result {
        debug!(?failure, "perri review rules: org id read failed");
    }
    result
}

pub enum MembersRead {
    NotModified,
    Fresh {
        logins: HashSet<String>,
        etag: Option<String>,
    },
    /// The per-poll page cap or the budget refused a page; nothing learned.
    Deferred,
}

/// Read a team's members by id, following `Link: rel="next"` up to
/// [`TEAM_PAGES_MAX_PER_POLL`] pages; more than that is `TooLarge`.
async fn read_members(
    client: &GithubClient,
    budget: &mut Budget,
    org_id: u64,
    team_id: u64,
    etag: Option<&str>,
    now: u64,
) -> Result<MembersRead, ReadFailure> {
    #[derive(Deserialize)]
    struct Member {
        login: String,
    }
    let base = api_base();
    let mut url = format!("{base}/organizations/{org_id}/team/{team_id}/members?per_page=100");
    let mut logins = HashSet::new();
    let mut first_etag = None;
    let mut pages = 0u32;
    loop {
        if budget.team_pages >= TEAM_PAGES_MAX_PER_POLL || !budget.reserve(now, 1, true) {
            return Ok(MembersRead::Deferred);
        }
        budget.team_pages += 1;
        pages += 1;
        // Only the first page is conditional; later pages have no ETag of ours.
        let sent = if pages == 1 { etag } else { None };
        let fetched = match cond_get(client, budget, &url, sent, now).await {
            Ok(f) => f,
            Err(failure) => {
                debug!(team_id, ?failure, "perri review rules: members read failed");
                return Err(failure);
            }
        };
        let (page_etag, next, body) = match fetched {
            Fetched::NotModified => return Ok(MembersRead::NotModified),
            Fetched::Ok { etag, next, body } => (etag, next, body),
        };
        let Ok(page) = serde_json::from_str::<Vec<Member>>(&body) else {
            debug!(team_id, failure = ?ReadFailure::Unparseable, "perri review rules: members read failed");
            return Err(ReadFailure::Unparseable);
        };
        if pages == 1 {
            first_etag = page_etag;
        }
        logins.extend(page.into_iter().map(|m| m.login.to_ascii_lowercase()));
        match next {
            None => {
                debug!(
                    team_id,
                    pages,
                    members = logins.len(),
                    "perri review rules: members read"
                );
                return Ok(MembersRead::Fresh {
                    logins,
                    etag: first_etag,
                });
            }
            Some(n) if n.starts_with(&base) => {
                if pages >= TEAM_PAGES_MAX_PER_POLL {
                    debug!(team_id, failure = ?ReadFailure::TooLarge, "perri review rules: members read failed");
                    return Err(ReadFailure::TooLarge);
                }
                url = n;
            }
            // A next link that leaves the API host is not one to follow with a token.
            Some(_) => return Err(ReadFailure::Unparseable),
        }
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(login: &str, state: &str, commit: &str) -> ReviewFact {
        ReviewFact {
            login: login.to_owned(),
            is_bot: login.ends_with("[bot]"),
            state: state.to_owned(),
            commit_sha: commit.to_owned(),
        }
    }

    fn team(ids: &[(u64, &[&str])]) -> HashMap<u64, HashSet<String>> {
        ids.iter()
            .map(|(id, m)| (*id, m.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    fn rules(min: u32, dismiss_stale: bool) -> RuleSet {
        RuleSet {
            team_rules: vec![TeamRule {
                team_id: 7,
                minimum_approvals: min,
            }],
            dismiss_stale_on_push: dismiss_stale,
            require_last_push_approval: false,
        }
    }

    const TEAM_JSON: &str = r#"[
      {"type":"pull_request","ruleset_source_type":"Organization","parameters":{"required_approving_review_count":1}},
      {"type":"pull_request","ruleset_source_type":"Repository","parameters":{"required_approving_review_count":1,
        "dismiss_stale_reviews_on_push":true,"require_last_push_approval":true,
        "required_reviewers":[
          {"minimum_approvals":1,"file_patterns":["src/**"],"reviewer":{"id":10482147,"type":"Team"}},
          {"minimum_approvals":0,"file_patterns":["*"],"reviewer":{"id":5,"type":"Team"}},
          {"minimum_approvals":1,"file_patterns":["*"],"reviewer":{"id":6,"type":"User"}}]}},
      {"type":"required_status_checks","parameters":{"x":1}}
    ]"#;

    #[test]
    fn parse_rules_reads_only_gating_team_rules_and_flags() {
        let set = parse_rules(TEAM_JSON).unwrap();
        assert_eq!(
            set.team_rules,
            vec![TeamRule {
                team_id: 10482147,
                minimum_approvals: 1
            }]
        );
        assert!(set.dismiss_stale_on_push);
        assert!(set.require_last_push_approval);
    }

    #[test]
    fn parse_rules_empty_and_garbage() {
        assert_eq!(parse_rules("[]").unwrap(), RuleSet::default());
        assert!(parse_rules("{}").is_none());
        assert!(parse_rules("nope").is_none());
    }

    #[test]
    fn current_reviews_last_gating_state_wins() {
        let reviews = vec![
            fact("Alice", "APPROVED", "a"),
            fact("alice", "COMMENTED", "b"),
            fact("bob", "APPROVED", "a"),
            fact("bob", "DISMISSED", "a"),
            fact("carol", "CHANGES_REQUESTED", "a"),
            fact("carol", "APPROVED", "c"),
            fact("dave", "PENDING", "a"),
        ];
        let cur = current_reviews(&reviews);
        assert_eq!(cur.len(), 3);
        assert_eq!(cur[0].key, "alice");
        assert_eq!(cur[0].state, CurrentState::Approved);
        assert_eq!(cur[1].state, CurrentState::Dismissed);
        assert_eq!(cur[2].state, CurrentState::Approved);
        assert_eq!(cur[2].commit_sha, "c");
    }

    #[test]
    fn first_review_is_not_the_current_one() {
        let reviews = vec![
            fact("alice", "CHANGES_REQUESTED", "a"),
            fact("alice", "APPROVED", "a"),
        ];
        assert_eq!(current_reviews(&reviews)[0].state, CurrentState::Approved);
    }

    #[test]
    fn bot_approval_never_meets_a_team_rule() {
        // Even a bot account listed as a team member does not count.
        let m = team(&[(7, &["operator", "alice", "carefeed-ci[bot]"])]);
        let r = vec![fact("carefeed-ci[bot]", "APPROVED", "h")];
        assert_eq!(
            evaluate(&rules(1, false), &m, &r, "h", "Operator"),
            RuleVerdict::UnmetOperatorCanSatisfy
        );
    }

    #[test]
    fn member_approval_meets_rule_and_comment_does_not_clear_it() {
        let m = team(&[(7, &["operator", "alice"])]);
        let r = vec![
            fact("carefeed-ci[bot]", "APPROVED", "h"),
            fact("Alice", "APPROVED", "h"),
            fact("alice", "COMMENTED", "h"),
        ];
        assert_eq!(
            evaluate(&rules(1, false), &m, &r, "h", "operator"),
            RuleVerdict::Met
        );
    }

    #[test]
    fn non_member_dismissed_and_stale_do_not_count() {
        let m = team(&[(7, &["operator", "alice"])]);
        let outsider = vec![fact("zed", "APPROVED", "h")];
        assert!(evaluate(&rules(1, false), &m, &outsider, "h", "operator").lists());
        let dismissed = vec![
            fact("alice", "APPROVED", "h"),
            fact("alice", "DISMISSED", "h"),
        ];
        assert!(evaluate(&rules(1, false), &m, &dismissed, "h", "operator").lists());
        let stale = vec![fact("alice", "APPROVED", "old")];
        assert!(evaluate(&rules(1, true), &m, &stale, "new", "operator").lists());
        assert_eq!(
            evaluate(&rules(1, false), &m, &stale, "new", "operator"),
            RuleVerdict::Met
        );
    }

    #[test]
    fn operator_outside_team_or_already_counting_is_not_listed() {
        let m = team(&[(7, &["alice", "bob"])]);
        assert_eq!(
            evaluate(&rules(1, false), &m, &[], "h", "operator"),
            RuleVerdict::UnmetOperatorCannot
        );
        let m = team(&[(7, &["operator", "alice"])]);
        let r = vec![fact("operator", "APPROVED", "h")];
        assert_eq!(
            evaluate(&rules(2, false), &m, &r, "h", "operator"),
            RuleVerdict::UnmetOperatorCannot
        );
        // His approval on a superseded commit does not count under dismissal.
        let r = vec![fact("operator", "APPROVED", "old")];
        assert!(evaluate(&rules(2, true), &m, &r, "new", "operator").lists());
    }

    #[test]
    fn no_team_rule_and_missing_membership() {
        let m = team(&[]);
        assert_eq!(
            evaluate(&RuleSet::default(), &m, &[], "h", "me"),
            RuleVerdict::NoTeamRule
        );
        let r = vec![fact("carefeed-ci[bot]", "APPROVED", "h")];
        assert_eq!(
            evaluate(&rules(1, false), &m, &r, "h", "me"),
            RuleVerdict::Fallback(true)
        );
        let r = vec![fact("human", "APPROVED", "h")];
        assert_eq!(
            evaluate(&rules(1, false), &m, &r, "h", "me"),
            RuleVerdict::Fallback(false)
        );
    }

    #[test]
    fn fallback_ignores_bot_approvals_only() {
        assert!(fallback_verdict(&[]));
        assert!(fallback_verdict(&[fact("x[bot]", "APPROVED", "h")]));
        assert!(!fallback_verdict(&[
            fact("x[bot]", "APPROVED", "h"),
            fact("human", "APPROVED", "h")
        ]));
        assert!(fallback_verdict(&[
            fact("human", "APPROVED", "h"),
            fact("human", "DISMISSED", "h")
        ]));
    }

    #[test]
    fn backoff_doubles_to_the_cap() {
        let secs: Vec<u64> = (1..=6).map(backoff_secs).collect();
        assert_eq!(secs, vec![300, 600, 1200, 2400, 3600, 3600]);
    }

    #[test]
    fn hourly_ceiling_pauses_then_the_window_rolls() {
        let mut c = ReviewRulesCache::default();
        let now = 10_000;
        c.begin_poll(now);
        c.charge_for_test(now, RULE_CHARGED_MAX_PER_HOUR - 1);
        assert!(!c.fact(now).budget_paused);
        assert!(c.try_core_reads(now, 1));
        assert!(c.fact(now).budget_paused);
        c.begin_poll(now);
        assert!(!c.try_core_reads(now, 1), "no read at the ceiling");
        assert!(!c.try_start_eval(now));
        // Spread over the hour, the oldest age out first.
        assert!(c.fact(now + 3599).budget_paused);
        assert!(!c.fact(now + 3600).budget_paused);
        assert!(c.try_core_reads(now + 3600, 1));
    }

    #[test]
    fn per_poll_caps() {
        let mut c = ReviewRulesCache::default();
        c.begin_poll(0);
        for _ in 0..RULE_EVAL_MAX_PER_POLL {
            assert!(c.try_start_eval(0));
        }
        assert!(!c.try_start_eval(0), "candidate cap");
        c.begin_poll(0);
        assert!(c.try_core_reads(0, RULE_CORE_READS_MAX_PER_POLL));
        assert!(!c.try_core_reads(0, 1), "overall core cap");
    }

    #[test]
    fn age_by_shifts_the_window_and_pause() {
        let mut c = ReviewRulesCache::default();
        c.budget.pause_until(5_000);
        assert!(c.fact(4_000).budget_paused);
        c.age_by(2_000);
        assert!(!c.fact(4_000).budget_paused);
    }

    #[test]
    fn next_link_is_parsed() {
        let h = r#"<https://x/a?page=2>; rel="next", <https://x/a?page=9>; rel="last""#;
        assert_eq!(next_link(h).as_deref(), Some("https://x/a?page=2"));
        assert_eq!(next_link(r#"<https://x/a?page=1>; rel="prev""#), None);
    }

    #[test]
    fn default_fact_is_not_checked() {
        let f = ReviewRulesFact::default();
        assert_eq!(f.state, RulesState::NotChecked);
        assert_eq!(f.approved_search, ApprovedSearch::Ok);
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(v["state"], "not_checked");
        assert_eq!(v["last_failure"]["rules"], serde_json::Value::Null);
        assert_eq!(v["truncated"], false);
    }
}
