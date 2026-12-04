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
//!   would spend the budget on answers that cannot have changed.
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

fn stamp(minute_of_hour: u32) -> String {
    format!("2026-06-07T12:{:02}:00Z", minute_of_hour)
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
            self.mount_json(format!("/repos/{name}/rules/branches/{BASE}"), rules)
                .await;
            self.mount_json(
                format!("/organizations/{ORG_ID}/team/{team}/members"),
                fx("team-members.json"),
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
                let bump = self.stamps.get(&p.number).copied().unwrap_or(0);
                search_item(
                    &self.repos[p.repo].name,
                    p.number,
                    &stamp(5 + (total - idx as u32) + bump * 20),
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
