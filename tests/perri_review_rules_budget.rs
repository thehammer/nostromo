//! What the rule path costs GitHub.
//!
//! The rule path adds a fourth search and, per approved PR, a handful of reads
//! on the core API (the PR, its reviews, the branch rules, the org id, the
//! team's members, and CI for anything that ends up listed). That has to stay
//! cheap in two situations:
//!
//! * **The worst case.** A cold daemon polling an org where twenty approved PRs
//!   changed at once, across five repos with five different teams. One poll must
//!   stay inside a fixed ceiling, spread the rest over later polls rather than
//!   dropping it, and *say* it deferred some (`deferred` in the `review_rules`
//!   fact).
//! * **The steady state.** Nothing changed: the poll is the four searches and
//!   nothing else. A rule-path verdict that has to be re-derived every minute
//!   would spend the budget on answers that cannot have changed. Verdicts do
//!   expire with the sources they came from, but a source that is checked and
//!   found unchanged costs one conditional read and invalidates nothing: across
//!   an hour, one conditional rules read per repo and branch; across a day, one
//!   membership read per team; and no read for any PR either way.
//! * **The hourly ceiling.** The rule path may spend 300 charged reads an hour.
//!   At the ceiling it stops reading, keeps listing what it listed, says it is
//!   paused, and resumes when the window rolls.
//!
//! Requests are counted from the fake GitHub's log by endpoint. A "rule-path
//! core request" is a request for an approved-search PR's detail, reviews,
//! check-runs or status, or for rules, an org or a team's members. Requests the
//! older buckets make for their own PRs are deliberately not in the count, and
//! these tests keep the buckets empty (or their PRs distinct) so there is no
//! doubt which is which.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use wiremock::matchers::{header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use nostromo::config::Config;
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_queue::{PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE};
use nostromo::data::perri_suppress::SuppressStore;

const ME: &str = "operator-me";
const OWNER: &str = "Carefeed";
const ORG_ID: u64 = 174511399;
const BASE: &str = "main";
const TEAM_IN_FIXTURE: &str = "10482147";

const Q_REQUESTED: &str = "is:open is:pr review-requested:@me org:Carefeed archived:false";
const Q_NEEDS: &str = "is:open is:pr review:required org:Carefeed archived:false";
const Q_REVIEWED: &str = "is:open is:pr reviewed-by:@me org:Carefeed archived:false";
const Q_APPROVED: &str = "is:open is:pr review:approved draft:false org:Carefeed archived:false";

/// The most core requests one poll may spend on the rule path.
const POLL_CORE_CEILING: usize = 31;

/// The most charged reads the rule path may spend in a rolling hour.
const HOURLY_CEILING: usize = 300;

const HOUR: u64 = 60 * 60;

const RULES_ETAG: &str = "\"rules-etag\"";
const MEMBERS_ETAG: &str = "\"members-etag\"";

// Per-poll caps the worst case must respect.
const RULE_EVAL_MAX_PER_POLL: usize = 8;
const RULES_READS_MAX_PER_POLL: usize = 3;
const ORG_ID_READS_MAX_PER_POLL: usize = 1;
const TEAM_PAGES_MAX_PER_POLL: usize = 3;

fn fx(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/perri_review_rules")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

// ── The world ─────────────────────────────────────────────────────────────────

struct RepoSpec {
    name: String,
    team: u64,
    rules_fx: &'static str,
}

struct PrSpec {
    repo: usize,
    number: u64,
    reviews_fx: &'static str,
}

/// Requests the rig must be able to tell apart.
fn segments(p: &str) -> Vec<&str> {
    p.trim_start_matches('/').split('/').collect()
}

/// Is this a rule-path core request? `approved` is the set of PR numbers the
/// approved search returns (their SHAs are `sha-{number}`).
fn is_rule_path_core(p: &str, approved: &HashSet<u64>) -> bool {
    let n = |s: &str| s.parse::<u64>().ok().is_some_and(|n| approved.contains(&n));
    match segments(p).as_slice() {
        ["orgs", _] => true,
        ["organizations", _, "team", _, "members"] => true,
        ["repos", _, _, "rules", "branches", _] => true,
        ["repos", _, _, "pulls", num] => n(num),
        ["repos", _, _, "pulls", num, "reviews"] => n(num),
        ["repos", _, _, "commits", sha, "check-runs" | "status"] => {
            sha.strip_prefix("sha-").is_some_and(n)
        }
        _ => false,
    }
}

struct World {
    server: MockServer,
    source: PerriQueueNativeSource,
    client: GithubClient,
    suppress: Arc<Mutex<SuppressStore>>,
    caches: QueueCaches,
    prio: u8,
    repos: Vec<RepoSpec>,
    prs: Vec<PrSpec>,
    /// Per-PR `updated_at` minute; absent means 0. Bumping one changes only
    /// that PR in the search.
    stamps: HashMap<u64, u32>,
    /// Added to every PR's bump: moves every approved PR's `updated_at`.
    all_bumps: u32,
    search_etag: bool,
    publishes: u32,
    _dir: tempfile::TempDir,
}

fn search_item(repo: &str, number: u64, updated_at: &str) -> Value {
    json!({
        "number": number,
        "title": format!("PR {number}"),
        "html_url": format!("https://github.com/{repo}/pull/{number}"),
        "repository_url": format!("https://api.github.com/repos/{repo}"),
        "user": { "login": "alice" },
        "draft": false,
        "updated_at": updated_at,
    })
}

/// A timestamp `secs` seconds after noon.
fn stamp(secs: u32) -> String {
    format!(
        "2026-06-07T{:02}:{:02}:{:02}Z",
        12 + secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

impl World {
    async fn build(repos: Vec<RepoSpec>, prs: Vec<PrSpec>, search_etag: bool) -> World {
        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        let dir = tempfile::tempdir().unwrap();
        let hosts_path = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts_path,
            "github.com:\n  oauth_token: test-token\n  user: tester\n  git_protocol: https\n",
        )
        .unwrap();
        std::env::remove_var("GITHUB_TOKEN");
        let config = Config {
            github_token_path: Some(hosts_path.clone()),
            perri_state: Some(dir.path().to_path_buf()),
            ..Default::default()
        };

        let mut w = World {
            server,
            source: PerriQueueNativeSource::new(config),
            client: GithubClient::new(Some(&hosts_path)).unwrap(),
            suppress: Arc::new(Mutex::new(SuppressStore::new(
                dir.path().join("approvals-state.json"),
                Duration::from_secs(900),
            ))),
            caches: QueueCaches::default(),
            prio: 250,
            repos,
            prs,
            stamps: HashMap::new(),
            all_bumps: 0,
            search_etag,
            publishes: 0,
            _dir: dir,
        };
        w.mount_everything().await;
        w
    }

    async fn mount(&mut self, m: Mock) {
        self.prio = self.prio.checked_sub(1).expect("too many mocks");
        m.with_priority(self.prio).mount(&self.server).await;
    }

    async fn mount_json(&mut self, p: String, body: String) {
        let m = Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"));
        self.mount(m).await;
    }

    /// A 200 with an ETag, and a 304 for a request that presents that ETag.
    async fn mount_conditional(&mut self, p: String, body: String, etag: &str) {
        let full = Mock::given(method("GET"))
            .and(path(p.clone()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(body, "application/json")
                    .insert_header("etag", etag),
            );
        self.mount(full).await;
        let not_modified = Mock::given(method("GET"))
            .and(path(p))
            .and(header("if-none-match", etag))
            .respond_with(ResponseTemplate::new(304).insert_header("etag", etag));
        self.mount(not_modified).await;
    }

    async fn search(&mut self, q: &str, items: Vec<Value>) {
        let m = Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param("q", q))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": items })));
        self.mount(m).await;
    }

    async fn mount_everything(&mut self) {
        self.search(Q_REQUESTED, vec![]).await;
        self.search(Q_NEEDS, vec![]).await;
        self.search(Q_REVIEWED, vec![]).await;

        self.mount_json(format!("/orgs/{OWNER}"), fx("org.json"))
            .await;

        for i in 0..self.repos.len() {
            let (name, team, rules_fx) = {
                let r = &self.repos[i];
                (r.name.clone(), r.team, r.rules_fx)
            };
            // Every repo's rule names its own team.
            let rules = fx(rules_fx).replace(TEAM_IN_FIXTURE, &team.to_string());
            self.mount_conditional(
                format!("/repos/{name}/rules/branches/{BASE}"),
                rules,
                RULES_ETAG,
            )
            .await;
            self.mount_conditional(
                format!("/organizations/{ORG_ID}/team/{team}/members"),
                fx("team-members.json"),
                MEMBERS_ETAG,
            )
            .await;
        }

        for i in 0..self.prs.len() {
            let (repo, number, reviews_fx) = {
                let p = &self.prs[i];
                (self.repos[p.repo].name.clone(), p.number, p.reviews_fx)
            };
            let detail = json!({
                "number": number, "state": "open", "merged_at": null,
                "head": { "sha": format!("sha-{number}"), "ref": format!("feature/{number}") },
                "base": { "ref": BASE },
            });
            self.mount_json(format!("/repos/{repo}/pulls/{number}"), detail.to_string())
                .await;
            self.mount_json(
                format!("/repos/{repo}/pulls/{number}/reviews"),
                fx(reviews_fx),
            )
            .await;
        }

        let ci = json!({"check_runs": [{
            "name": "build", "status": "completed", "conclusion": "success",
            "id": 1, "app": { "slug": "github-actions" }, "output": {}
        }]});
        let m = Mock::given(method("GET"))
            .and(path_regex(r".*/commits/.*/check-runs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ci));
        self.mount(m).await;

        self.publish().await;
    }

    /// Publish the approved search from `self.prs`, in order, each PR with its
    /// own `updated_at`. Earlier PRs are given later timestamps, so the search's
    /// own order (most recently updated first) matches the order given.
    async fn publish(&mut self) {
        let total = self.prs.len() as u32;
        let items: Vec<Value> = self
            .prs
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                let bump = self.stamps.get(&p.number).copied().unwrap_or(0) + self.all_bumps;
                search_item(
                    &self.repos[p.repo].name,
                    p.number,
                    &stamp(5 + (total - idx as u32) + bump * 60),
                )
            })
            .collect();
        self.publishes += 1;
        if self.search_etag {
            let etag = format!("\"approved-{}\"", self.publishes);
            let full = Mock::given(method("GET"))
                .and(path("/search/issues"))
                .and(query_param("q", Q_APPROVED))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "items": items }))
                        .insert_header("etag", etag.as_str()),
                );
            self.mount(full).await;
            let not_modified = Mock::given(method("GET"))
                .and(path("/search/issues"))
                .and(query_param("q", Q_APPROVED))
                .and(header("if-none-match", etag.as_str()))
                .respond_with(ResponseTemplate::new(304).insert_header("etag", etag.as_str()));
            self.mount(not_modified).await;
        } else {
            self.search(Q_APPROVED, items).await;
        }
    }

    /// Touch one approved PR: its `updated_at` moves, as a new review would.
    async fn touch(&mut self, number: u64) {
        *self.stamps.entry(number).or_insert(0) += 1;
        self.publish().await;
    }

    /// Touch every approved PR at once, as a busy hour on GitHub would.
    async fn touch_all(&mut self) {
        self.all_bumps += 1;
        self.publish().await;
    }

    /// As if `secs` had passed.
    fn age(&mut self, secs: u64) {
        self.caches.review_rules.age_by(secs);
    }

    async fn fetch(&mut self) -> PrQueueSnapshot {
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(self.server.uri()));
        self.source
            .fetch(&self.client, ME, &mut self.caches, &self.suppress)
            .await
            .expect("fetch() must succeed")
    }

    fn approved_numbers(&self) -> HashSet<u64> {
        self.prs.iter().map(|p| p.number).collect()
    }

    async fn log(&self) -> Vec<wiremock::Request> {
        self.server.received_requests().await.unwrap()
    }
}

// ── Reading the request log ───────────────────────────────────────────────────

/// A slice of the request log, from `from` on.
struct Window<'a> {
    reqs: &'a [wiremock::Request],
    approved: &'a HashSet<u64>,
}

impl Window<'_> {
    fn searches(&self) -> usize {
        self.reqs
            .iter()
            .filter(|r| r.url.path() == "/search/issues")
            .count()
    }

    fn core(&self) -> usize {
        self.reqs
            .iter()
            .filter(|r| is_rule_path_core(r.url.path(), self.approved))
            .count()
    }

    fn matching(&self, f: impl Fn(&[&str]) -> bool) -> usize {
        self.reqs
            .iter()
            .filter(|r| f(&segments(r.url.path())))
            .count()
    }

    fn rules(&self) -> usize {
        self.matching(|s| matches!(s, ["repos", _, _, "rules", "branches", _]))
    }

    fn rules_requests(&self) -> Vec<&wiremock::Request> {
        self.reqs
            .iter()
            .filter(|r| {
                matches!(
                    segments(r.url.path()).as_slice(),
                    ["repos", _, _, "rules", "branches", _]
                )
            })
            .collect()
    }

    fn members_requests(&self) -> Vec<&wiremock::Request> {
        self.reqs
            .iter()
            .filter(|r| {
                matches!(
                    segments(r.url.path()).as_slice(),
                    ["organizations", _, "team", _, "members"]
                )
            })
            .collect()
    }

    fn orgs(&self) -> usize {
        self.matching(|s| matches!(s, ["orgs", _]))
    }

    fn members(&self) -> usize {
        self.matching(|s| matches!(s, ["organizations", _, "team", _, "members"]))
    }

    fn pulls_of(&self, number: u64) -> usize {
        let want = number.to_string();
        self.matching(|s| matches!(s, ["repos", _, _, "pulls", n] if *n == want))
    }

    fn reviews_of(&self, number: u64) -> usize {
        let want = number.to_string();
        self.matching(|s| matches!(s, ["repos", _, _, "pulls", n, "reviews"] if *n == want))
    }

    /// Approved-search PRs whose detail was read: the ones that were evaluated.
    fn evaluated(&self) -> usize {
        let mut seen = HashSet::new();
        for r in self.reqs {
            if let ["repos", _, _, "pulls", n] = segments(r.url.path()).as_slice() {
                if let Ok(n) = n.parse::<u64>() {
                    if self.approved.contains(&n) {
                        seen.insert(n);
                    }
                }
            }
        }
        seen.len()
    }
}

fn if_none_match(r: &wiremock::Request) -> Option<String> {
    r.headers
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn fact(snap: &PrQueueSnapshot) -> Value {
    serde_json::to_value(&snap.review_rules).expect("review_rules serialises")
}

fn deferred(snap: &PrQueueSnapshot) -> usize {
    fact(snap)["deferred"]
        .as_u64()
        .unwrap_or_else(|| panic!("`deferred` must be a count: {}", fact(snap))) as usize
}

fn sorted_numbers(items: &[PrQueueItem]) -> Vec<u64> {
    let mut n: Vec<u64> = items.iter().map(|i| i.number).collect();
    n.sort_unstable();
    n
}

// ── Scenario shapes ───────────────────────────────────────────────────────────

const LISTED: &str = "reviews-bot-only.json";
const NOT_LISTED: &str = "reviews-bot-then-member.json";

/// Twenty approved PRs, four in each of five repos, each repo gated by its own
/// team. `interleaved` orders them round-robin across the repos (so the first
/// PRs the poll looks at touch every repo); otherwise repo by repo.
async fn twenty_across_five_repos(
    interleaved: bool,
    reviews_fx: &'static str,
    search_etag: bool,
) -> World {
    let repos: Vec<RepoSpec> = (0..5)
        .map(|i| RepoSpec {
            name: format!("Carefeed/repo-{}", (b'a' + i as u8) as char),
            team: 100_001 + i as u64,
            rules_fx: "rules-team-rule.json",
        })
        .collect();
    let mut prs = Vec::new();
    if interleaved {
        for j in 0..4u64 {
            for i in 0..5usize {
                prs.push(PrSpec {
                    repo: i,
                    number: 1000 + i as u64 * 10 + j,
                    reviews_fx,
                });
            }
        }
    } else {
        for i in 0..5usize {
            for j in 0..4u64 {
                prs.push(PrSpec {
                    repo: i,
                    number: 1000 + i as u64 * 10 + j,
                    reviews_fx,
                });
            }
        }
    }
    World::build(repos, prs, search_etag).await
}

fn assert_per_poll_caps(w: &Window<'_>, label: &str) {
    assert_eq!(w.searches(), 4, "{label}: a poll is exactly four searches");
    assert!(
        w.core() <= POLL_CORE_CEILING,
        "{label}: {} rule-path core requests in one poll, ceiling {POLL_CORE_CEILING}",
        w.core()
    );
    assert!(
        w.evaluated() <= RULE_EVAL_MAX_PER_POLL,
        "{label}: evaluated {}",
        w.evaluated()
    );
    assert!(
        w.rules() <= RULES_READS_MAX_PER_POLL,
        "{label}: rules reads {}",
        w.rules()
    );
    assert!(
        w.orgs() <= ORG_ID_READS_MAX_PER_POLL,
        "{label}: org reads {}",
        w.orgs()
    );
    assert!(
        w.members() <= TEAM_PAGES_MAX_PER_POLL,
        "{label}: team page reads {}",
        w.members()
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-11  The worst case stays inside the ceiling and says what it deferred
// ═════════════════════════════════════════════════════════════════════════════

/// Everything listed: the expensive shape, since a listed PR also needs CI.
#[tokio::test]
async fn twenty_changed_approved_prs_in_five_repos_cost_one_poll_at_most_the_ceiling() {
    let mut w = twenty_across_five_repos(false, LISTED, false).await;

    let snap = w.fetch().await;

    let log = w.log().await;
    let approved = w.approved_numbers();
    let win = Window {
        reqs: &log,
        approved: &approved,
    };
    assert_per_poll_caps(&win, "grouped, all listed");
    assert!(
        deferred(&snap) > 0,
        "twenty candidates cannot all be evaluated in one poll: {}",
        fact(&snap)
    );
    // A PR whose `/pulls` read went out can still end the poll deferred (its
    // repo's rules read was over the cap), so the two can overlap by a few.
    assert!(
        deferred(&snap) + win.evaluated() >= 20 && deferred(&snap) <= 20,
        "every candidate is either evaluated or reported deferred: {}",
        fact(&snap)
    );

    assert!(
        !snap.items.is_empty(),
        "what was evaluated is listed without waiting for the rest"
    );
}

/// The same twenty, but none of them end up listed (a member already approved):
/// no CI reads, so the poll is cheaper, and the accounting is the same.
#[tokio::test]
async fn deferred_and_evaluated_account_for_every_candidate_when_none_qualify() {
    let mut w = twenty_across_five_repos(false, NOT_LISTED, false).await;

    let snap = w.fetch().await;

    let log = w.log().await;
    let approved = w.approved_numbers();
    let win = Window {
        reqs: &log,
        approved: &approved,
    };
    assert_per_poll_caps(&win, "grouped, none listed");
    assert!(snap.items.is_empty());
    assert!(deferred(&snap) > 0);
    assert!(deferred(&snap) + win.evaluated() >= 20, "{}", fact(&snap));
}

/// Round-robin order puts the first eight candidates in all five repos, which
/// is more rules, and more teams, than one poll may read.
#[tokio::test]
async fn the_per_poll_read_caps_hold_when_candidates_span_every_repo_and_team() {
    let mut w = twenty_across_five_repos(true, LISTED, false).await;

    let snap = w.fetch().await;

    let log = w.log().await;
    let approved = w.approved_numbers();
    let win = Window {
        reqs: &log,
        approved: &approved,
    };
    assert_per_poll_caps(&win, "interleaved, all listed");
    assert!(deferred(&snap) > 0, "{}", fact(&snap));
}

/// Deferred is not dropped. Poll after poll the backlog drains, each poll within
/// the ceiling, until every PR that qualifies is listed.
#[tokio::test]
async fn deferred_candidates_are_evaluated_on_later_polls() {
    let mut w = twenty_across_five_repos(false, LISTED, false).await;
    let approved = w.approved_numbers();

    let mut drained = false;
    let mut last_items = Vec::new();
    for poll in 1..=6 {
        let before = w.log().await.len();
        let snap = w.fetch().await;
        let log = w.log().await;
        let win = Window {
            reqs: &log[before..],
            approved: &approved,
        };
        assert_per_poll_caps(&win, &format!("poll {poll}"));
        last_items = snap.items.clone();
        if deferred(&snap) == 0 {
            drained = true;
            break;
        }
    }

    assert!(drained, "the backlog must drain within a handful of polls");
    assert_eq!(
        last_items.len(),
        20,
        "all twenty are the operator's to review, and all are listed in the end"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-12  Steady state: nothing changed, nothing to read
// ═════════════════════════════════════════════════════════════════════════════

/// Repo A is gated by a team: #101 is held by a bot (listed) and #102 has a
/// member's approval (not listed). Repo B has no team rule: #201. And a bucket-2
/// PR, #7, that the older searches list on their own.
async fn mixed_world(search_etag: bool) -> World {
    let repos = vec![
        RepoSpec {
            name: "Carefeed/repo-a".into(),
            team: 100_001,
            rules_fx: "rules-team-rule.json",
        },
        RepoSpec {
            name: "Carefeed/repo-b".into(),
            team: 100_002,
            rules_fx: "rules-no-team-rule.json",
        },
    ];
    let prs = vec![
        PrSpec {
            repo: 0,
            number: 101,
            reviews_fx: LISTED,
        },
        PrSpec {
            repo: 0,
            number: 102,
            reviews_fx: NOT_LISTED,
        },
        PrSpec {
            repo: 1,
            number: 201,
            reviews_fx: LISTED,
        },
    ];
    let mut w = World::build(repos, prs, search_etag).await;

    // PR 7 is not an approved-search PR; it is found by `review:required`.
    w.search(
        Q_NEEDS,
        vec![search_item("Carefeed/repo-a", 7, "2026-06-07T11:00:00Z")],
    )
    .await;
    let detail = json!({
        "number": 7, "state": "open", "merged_at": null,
        "head": { "sha": "sha-bucket-2", "ref": "feature/7" }, "base": { "ref": BASE },
    });
    w.mount_json("/repos/Carefeed/repo-a/pulls/7".into(), detail.to_string())
        .await;
    w
}

async fn assert_unchanged_poll_is_free(search_etag: bool) {
    let mut w = mixed_world(search_etag).await;
    let approved = w.approved_numbers();

    let first = w.fetch().await;
    assert_eq!(
        sorted_numbers(&first.items),
        vec![7, 101],
        "setup: #7 from its bucket, #101 from the rule path"
    );
    let mark = w.log().await.len();

    let second = w.fetch().await;

    let log = w.log().await;
    let win = Window {
        reqs: &log[mark..],
        approved: &approved,
    };
    assert_eq!(win.searches(), 4, "etag={search_etag}: four searches");
    assert_eq!(
        win.core(),
        0,
        "etag={search_etag}: nothing changed, so no rule-path core request at all"
    );
    assert_eq!(
        second.items, first.items,
        "etag={search_etag}: and the same answer"
    );
    assert_eq!(fact(&second)["state"], "ok");
}

#[tokio::test]
async fn a_poll_where_nothing_changed_makes_four_searches_and_no_rule_path_reads() {
    assert_unchanged_poll_is_free(false).await;
}

#[tokio::test]
async fn a_poll_where_the_approved_search_answers_not_modified_makes_no_rule_path_reads() {
    assert_unchanged_poll_is_free(true).await;
}

/// The saving is per PR: when one PR changes, only that PR is looked at again.
#[tokio::test]
async fn when_one_approved_pr_changes_only_that_pr_is_read_again() {
    let mut w = mixed_world(false).await;
    let approved = w.approved_numbers();
    let first = w.fetch().await;
    let mark = w.log().await.len();

    w.touch(101).await;
    let second = w.fetch().await;

    let log = w.log().await;
    let win = Window {
        reqs: &log[mark..],
        approved: &approved,
    };
    assert_eq!(
        win.reviews_of(101),
        1,
        "the changed PR's reviews are re-read"
    );
    assert_eq!(
        (
            win.pulls_of(102),
            win.reviews_of(102),
            win.pulls_of(201),
            win.reviews_of(201)
        ),
        (0, 0, 0, 0),
        "the PRs that did not change cost nothing"
    );
    assert_eq!(
        (win.rules(), win.orgs(), win.members()),
        (0, 0, 0),
        "and the rules and the team are still good"
    );
    assert!(win.core() <= 4, "one PR's worth of reads: {}", win.core());
    assert_eq!(second.items, first.items);
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-12b  Steady state across the hour and the day
//
// Verdicts expire with their sources, but a source found unchanged costs one
// conditional read and nothing more: the PRs are not read again.
// ═════════════════════════════════════════════════════════════════════════════

/// An hour on, with no activity: one conditional rules read per repo and branch
/// (two here), and no read for any PR, listed or not.
#[tokio::test]
async fn across_an_hour_an_unchanged_poll_makes_one_conditional_rules_read_per_repo_and_branch_and_no_pr_reads(
) {
    let mut w = mixed_world(false).await;
    let approved = w.approved_numbers();
    let first = w.fetch().await;
    let mark = w.log().await.len();

    w.age(HOUR + 1);
    let second = w.fetch().await;

    let log = w.log().await;
    let win = Window {
        reqs: &log[mark..],
        approved: &approved,
    };
    let rules = win.rules_requests();
    let distinct: HashSet<String> = rules.iter().map(|r| r.url.path().to_owned()).collect();
    assert_eq!(rules.len(), 2, "one rules read per repo and branch");
    assert_eq!(distinct.len(), 2, "not the same one twice");
    for r in &rules {
        assert_eq!(
            if_none_match(r).as_deref(),
            Some(RULES_ETAG),
            "the re-read of {} is conditional",
            r.url.path()
        );
    }
    assert_eq!((win.members(), win.orgs()), (0, 0));
    for n in [101, 102, 201] {
        assert_eq!(
            (win.pulls_of(n), win.reviews_of(n)),
            (0, 0),
            "#{n} is not read again"
        );
    }
    assert_eq!(win.core(), 2, "the two rules reads and nothing else");
    assert_eq!(second.items, first.items, "and the same answer");
    assert_eq!(fact(&second)["state"], "ok");
}

/// Four approved PRs in two repos, each gated by its own team: two listed (a bot
/// approved) and two cleared by a teammate.
async fn two_teams_world() -> World {
    let repos = vec![
        RepoSpec {
            name: "Carefeed/repo-a".into(),
            team: 100_001,
            rules_fx: "rules-team-rule.json",
        },
        RepoSpec {
            name: "Carefeed/repo-b".into(),
            team: 100_002,
            rules_fx: "rules-team-rule.json",
        },
    ];
    let prs = vec![
        PrSpec {
            repo: 0,
            number: 101,
            reviews_fx: LISTED,
        },
        PrSpec {
            repo: 0,
            number: 102,
            reviews_fx: NOT_LISTED,
        },
        PrSpec {
            repo: 1,
            number: 201,
            reviews_fx: LISTED,
        },
        PrSpec {
            repo: 1,
            number: 202,
            reviews_fx: NOT_LISTED,
        },
    ];
    World::build(repos, prs, false).await
}

/// A day of hourly polls with no activity: the rules are checked every hour
/// (one conditional read per repo and branch), each team's membership once at
/// the day mark, and no PR is read for any of it.
#[tokio::test]
async fn across_a_day_an_unchanged_poll_makes_hourly_rules_reads_and_one_members_read_per_team_and_no_pr_reads(
) {
    let mut w = two_teams_world().await;
    let approved = w.approved_numbers();
    let first = w.fetch().await;
    assert_eq!(sorted_numbers(&first.items), vec![101, 201], "setup");

    for hour in 1..=24 {
        let mark = w.log().await.len();
        w.age(HOUR);
        let snap = w.fetch().await;

        let log = w.log().await;
        let win = Window {
            reqs: &log[mark..],
            approved: &approved,
        };
        let teams = if hour == 24 { 2 } else { 0 };
        assert_eq!(win.rules(), 2, "hour {hour}: one rules read per repo");
        for r in win.rules_requests() {
            assert_eq!(if_none_match(r).as_deref(), Some(RULES_ETAG), "hour {hour}");
        }
        assert_eq!(
            win.members(),
            teams,
            "hour {hour}: membership is read once per team, at the day mark"
        );
        for r in win.members_requests() {
            assert_eq!(
                if_none_match(r).as_deref(),
                Some(MEMBERS_ETAG),
                "hour {hour}: conditional"
            );
        }
        assert_eq!(win.orgs(), 0, "hour {hour}");
        for n in &approved {
            assert_eq!(
                (win.pulls_of(*n), win.reviews_of(*n)),
                (0, 0),
                "hour {hour}: #{n} is not read"
            );
        }
        assert_eq!(
            win.core(),
            2 + teams,
            "hour {hour}: nothing but the sources"
        );
        assert_eq!(snap.items, first.items, "hour {hour}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-13  The hourly ceiling, end to end
// ═════════════════════════════════════════════════════════════════════════════

/// Twenty listed PRs, every one of them touched on every poll, until the rule
/// path runs out of its hour. It then stops reading, keeps every PR it had
/// listed, says it is paused, and picks up again when the window rolls.
#[tokio::test]
async fn at_the_hourly_ceiling_the_rule_path_stops_reading_keeps_its_listings_and_resumes_when_the_window_rolls(
) {
    let mut w = twenty_across_five_repos(false, LISTED, false).await;
    let approved = w.approved_numbers();

    // Settle: the backlog drains and all twenty are listed.
    let mut snap = w.fetch().await;
    for _ in 0..6 {
        if deferred(&snap) == 0 {
            break;
        }
        snap = w.fetch().await;
    }
    assert_eq!(snap.items.len(), 20, "setup: all twenty listed");
    assert_eq!(deferred(&snap), 0, "setup: nothing outstanding");

    // From here on every poll finds every PR touched.
    let mut reached_ceiling = false;
    for poll in 1..=60 {
        w.touch_all().await;
        snap = w.fetch().await;
        assert_eq!(
            snap.items.len(),
            20,
            "poll {poll}: PRs not judged yet keep their listing"
        );
        if fact(&snap)["budget_paused"] == true {
            reached_ceiling = true;
            break;
        }
    }
    assert!(reached_ceiling, "sixty polls never reached the ceiling");
    {
        let log = w.log().await;
        let all = Window {
            reqs: &log,
            approved: &approved,
        };
        assert!(
            all.core() <= HOURLY_CEILING + POLL_CORE_CEILING,
            "{} rule-path core reads in the hour, ceiling {HOURLY_CEILING}",
            all.core()
        );
    }

    // At the ceiling: touched again and again, no reads, nothing delisted.
    for poll in 1..=3 {
        w.touch_all().await;
        let mark = w.log().await.len();
        let snap = w.fetch().await;

        let log = w.log().await;
        let win = Window {
            reqs: &log[mark..],
            approved: &approved,
        };
        assert_eq!(win.searches(), 4, "paused poll {poll}: still four searches");
        assert_eq!(win.core(), 0, "paused poll {poll}: no rule-path core read");
        assert_eq!(snap.items.len(), 20, "paused poll {poll}: still all listed");
        let f = fact(&snap);
        assert_eq!(f["budget_paused"], true, "paused poll {poll}: {f}");
        assert!(deferred(&snap) > 0, "paused poll {poll}: says so: {f}");
    }

    // The window rolls: reads resume, and the budget is no longer exhausted.
    w.age(HOUR + 1);
    w.touch_all().await;
    let mark = w.log().await.len();
    let snap = w.fetch().await;

    let log = w.log().await;
    let win = Window {
        reqs: &log[mark..],
        approved: &approved,
    };
    assert!(win.core() > 0, "reads resume once the window has rolled");
    assert_eq!(snap.items.len(), 20);
    assert_eq!(fact(&snap)["budget_paused"], false, "{}", fact(&snap));
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-14  A suppressed fallback delist is remembered, not re-read every poll
// ═════════════════════════════════════════════════════════════════════════════

const OUTSIDER_APPROVED: &str = "reviews-bot-then-outsider.json";

/// Rules that never read (a 500), PRs listed by the fallback because only a bot
/// approved them. A non-member human then approves each and its `updated_at`
/// moves: the fallback would delist it, which it may not do to a listed PR, so
/// it stays listed. That answer must not cost a `/pulls` and a `/reviews` read
/// on every poll thereafter.
async fn held_fallback_world(n: u64) -> World {
    let repos = vec![RepoSpec {
        name: "Carefeed/repo-a".to_owned(),
        team: 100_001,
        rules_fx: "rules-team-rule.json",
    }];
    let prs: Vec<PrSpec> = (0..n)
        .map(|j| PrSpec {
            repo: 0,
            number: 2000 + j,
            reviews_fx: LISTED,
        })
        .collect();
    let mut w = World::build(repos, prs, false).await;
    let rules = Mock::given(method("GET"))
        .and(path(format!(
            "/repos/Carefeed/repo-a/rules/branches/{BASE}"
        )))
        .respond_with(ResponseTemplate::new(500));
    w.mount(rules).await;

    let mut snap = w.fetch().await;
    for _ in 0..4 {
        if deferred(&snap) == 0 {
            break;
        }
        snap = w.fetch().await;
    }
    assert_eq!(
        snap.items.len(),
        n as usize,
        "setup: listed by the fallback"
    );
    assert_eq!(deferred(&snap), 0, "setup: nothing outstanding");

    // A non-member human approves each PR.
    for j in 0..n {
        let number = 2000 + j;
        w.mount_json(
            format!("/repos/Carefeed/repo-a/pulls/{number}/reviews"),
            fx(OUTSIDER_APPROVED),
        )
        .await;
        w.touch(number).await;
    }
    w
}

async fn held_fallback_scenario(n: u64, idle_polls: usize) {
    let mut w = held_fallback_world(n).await;
    let approved = w.approved_numbers();
    let numbers: Vec<u64> = (0..n).map(|j| 2000 + j).collect();

    // One evaluation each; the PR stays listed.
    let mark = w.log().await.len();
    let snap = w.fetch().await;
    {
        let log = w.log().await;
        let win = Window {
            reqs: &log[mark..],
            approved: &approved,
        };
        for &number in &numbers {
            assert_eq!(win.pulls_of(number), 1, "PR {number} evaluated once");
            assert_eq!(win.reviews_of(number), 1, "PR {number} reviews read once");
        }
    }
    assert_eq!(
        sorted_numbers(&snap.items),
        numbers,
        "a fallback verdict never delists a listed PR"
    );

    // Idle polls: nothing changed, nothing is read for any PR, nothing delists,
    // and the rule path is never driven into its hourly ceiling.
    let mark = w.log().await.len();
    let mut peak_core = 0;
    for poll in 1..=idle_polls {
        let before = w.log().await.len();
        let snap = w.fetch().await;
        assert_eq!(sorted_numbers(&snap.items), numbers, "idle poll {poll}");
        assert_eq!(
            fact(&snap)["budget_paused"],
            false,
            "idle poll {poll}: {}",
            fact(&snap)
        );
        let log = w.log().await;
        peak_core = peak_core.max(
            Window {
                reqs: &log[before..],
                approved: &approved,
            }
            .core(),
        );
    }
    let log = w.log().await;
    let win = Window {
        reqs: &log[mark..],
        approved: &approved,
    };
    for &number in &numbers {
        assert_eq!(win.pulls_of(number), 0, "idle: no /pulls read for {number}");
        assert_eq!(
            win.reviews_of(number),
            0,
            "idle: no /reviews read for {number}"
        );
    }
    assert!(
        win.core() < HOURLY_CEILING,
        "{} rule-path core reads over {idle_polls} idle polls",
        win.core()
    );
    assert!(peak_core <= POLL_CORE_CEILING);

    // The rules become readable (and name no team): the PRs are re-evaluated
    // once each and get the real verdict, which replaces the held one.
    w.mount_json(
        format!("/repos/Carefeed/repo-a/rules/branches/{BASE}"),
        fx("rules-no-team-rule.json"),
    )
    .await;
    w.age(HOUR + 1);
    let mark = w.log().await.len();
    let mut snap = w.fetch().await;
    for _ in 0..3 {
        if snap.items.is_empty() {
            break;
        }
        snap = w.fetch().await;
    }
    assert!(
        snap.items.is_empty(),
        "the real verdict replaces the held one"
    );
    for _ in 0..3 {
        w.fetch().await;
    }
    let log = w.log().await;
    let win = Window {
        reqs: &log[mark..],
        approved: &approved,
    };
    for &number in &numbers {
        assert_eq!(win.pulls_of(number), 1, "PR {number} re-evaluated once");
    }
}

#[tokio::test]
async fn a_suppressed_fallback_delist_is_not_re_read_until_the_pr_or_its_sources_change() {
    held_fallback_scenario(1, 5).await;
}

#[tokio::test]
async fn several_held_fallback_prs_never_drive_the_rule_path_to_its_hourly_ceiling() {
    // 3 PRs x (pulls + reviews) x 60 polls would be 360 reads if re-read every poll.
    held_fallback_scenario(3, 60).await;
}
