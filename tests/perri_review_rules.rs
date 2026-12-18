//! Perri's review queue: the "rule path".
//!
//! A PR that is already approved can still be waiting on *you*. When a repo's
//! branch rules require approval from a specific team, and you are on that
//! team, an approval from somebody outside it (or from the CI bot) does not
//! clear the PR. Searching `review:required` never finds such a PR, because
//! GitHub already counts it as approved. The queue gains a fourth search,
//! `review:approved`, and decides for each hit whether the repo's active branch
//! rules still need a review from a team you belong to.
//!
//! Everything here drives `PerriQueueNativeSource::fetch` (and, for the relay
//! path, `apply_relay_event`) against a fake GitHub, and asserts on what a user
//! of the queue can observe: which PRs are listed and in which bucket, how many
//! requests reached GitHub and to which endpoints, and the `review_rules` fact
//! that tells an operator whether the rule path is working.
//!
//! The fixtures under `tests/fixtures/perri_review_rules/` use synthetic logins
//! throughout. `operator-me` is the user running the queue and is a member of
//! the required team (id 10482147); `teammate-a/b/c/z` are other members;
//! `outsider-x` is a human who is not; `carefeed-ci[bot]` is the CI bot.
//!
//! Wiremock detail worth knowing: mocks are matched by priority, then by order
//! of registration. `Rig::mount` gives every mock a lower number than the one
//! before it, so a test can change what GitHub says simply by mounting again —
//! and the request log survives, which request counting depends on.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use tracing_subscriber::layer::SubscriberExt;
use wiremock::matchers::{
    body_string_contains, header, method, path, path_regex, query_param, query_param_is_missing,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

use nostromo::config::Config;
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_queue::{CiState, PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{
    render_with_suppression, PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE,
};
use nostromo::data::perri_queue_targeted::{
    apply_relay_event, classify_event, Action, Outcome, TargetedState,
};
use nostromo::data::perri_review_rules::current_get;
use nostromo::data::perri_suppress::{unix_now_secs, SuppressStore};
use nostromo::data::relay_client::RelayEvent;

const ME: &str = "operator-me";
const OWNER: &str = "Carefeed";
const REPO: &str = "Carefeed/payments";
const REPO_B: &str = "Carefeed/ledger";
const BASE: &str = "main";
const HEAD: &str = "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111";
const TEAM_ID: u64 = 10482147;
const ORG_ID: u64 = 174511399;

const Q_REQUESTED: &str = "is:open is:pr review-requested:@me org:Carefeed archived:false";
const Q_NEEDS: &str = "is:open is:pr review:required org:Carefeed archived:false";
const Q_REVIEWED: &str = "is:open is:pr reviewed-by:@me org:Carefeed archived:false";
const Q_APPROVED: &str = "is:open is:pr review:approved draft:false org:Carefeed archived:false";

const RULES_ETAG: &str = "\"rules-v1\"";
const MEMBERS_ETAG: &str = "\"members-v1\"";

const FIVE_MIN: u64 = 5 * 60;
const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

const RULE_PATH_LOG_TARGET: &str = "nostromo::data::perri_review_rules";

// ── Fixtures ──────────────────────────────────────────────────────────────────

fn fx(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/perri_review_rules")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

// ── Paths ─────────────────────────────────────────────────────────────────────

fn rules_path(repo: &str, base: &str) -> String {
    format!("/repos/{repo}/rules/branches/{base}")
}

fn members_path(team: u64) -> String {
    format!("/organizations/{ORG_ID}/team/{team}/members")
}

fn org_path(owner: &str) -> String {
    format!("/orgs/{owner}")
}

fn pulls_path(repo: &str, number: u64) -> String {
    format!("/repos/{repo}/pulls/{number}")
}

fn reviews_path(repo: &str, number: u64) -> String {
    format!("/repos/{repo}/pulls/{number}/reviews")
}

// ── Request accounting ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Search,
    Graphql,
    Org,
    Members,
    Rules,
    Pulls,
    Reviews,
    Ci,
    Other,
}

fn kind(p: &str) -> Kind {
    let segs: Vec<&str> = p.trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["search", "issues"] => Kind::Search,
        ["graphql"] => Kind::Graphql,
        ["orgs", _] => Kind::Org,
        ["organizations", _, "team", _, "members"] => Kind::Members,
        ["repos", _, _, "rules", "branches", _] => Kind::Rules,
        ["repos", _, _, "pulls", _] => Kind::Pulls,
        ["repos", _, _, "pulls", _, "reviews"] => Kind::Reviews,
        ["repos", _, _, "commits", _, "check-runs" | "status"] => Kind::Ci,
        _ => Kind::Other,
    }
}

/// Requests that reached the fake GitHub, by endpoint.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    search: usize,
    approved_search: usize,
    rules: usize,
    org: usize,
    members: usize,
    reviews: usize,
    ci: usize,
    pulls: usize,
    graphql: usize,
}

impl Counts {
    fn since(self, before: Counts) -> Counts {
        Counts {
            search: self.search - before.search,
            approved_search: self.approved_search - before.approved_search,
            rules: self.rules - before.rules,
            org: self.org - before.org,
            members: self.members - before.members,
            reviews: self.reviews - before.reviews,
            ci: self.ci - before.ci,
            pulls: self.pulls - before.pulls,
            graphql: self.graphql - before.graphql,
        }
    }
}

// ── The rig ───────────────────────────────────────────────────────────────────

struct ApprovedPr {
    repo: String,
    number: u64,
    author: String,
    draft: bool,
}

/// A source, a client, a suppression store and the caches, all pointed at one
/// fake GitHub, plus the helpers that say what that GitHub currently answers.
struct Rig {
    server: MockServer,
    source: PerriQueueNativeSource,
    client: GithubClient,
    suppress: Arc<Mutex<SuppressStore>>,
    caches: QueueCaches,
    state: TargetedState,
    prio: u8,
    tick: u32,
    approved: Vec<ApprovedPr>,
    _dir: tempfile::TempDir,
}

fn json_response(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body, "application/json")
}

fn search_item(
    repo: &str,
    number: u64,
    author: &str,
    draft: bool,
    updated_at: &str,
) -> serde_json::Value {
    json!({
        "number": number,
        "title": format!("PR {number}"),
        "html_url": format!("https://github.com/{repo}/pull/{number}"),
        "repository_url": format!("https://api.github.com/repos/{repo}"),
        "user": { "login": author },
        "draft": draft,
        "updated_at": updated_at,
    })
}

fn ts(tick: u32) -> String {
    format!("2026-06-07T12:{:02}:{:02}Z", tick / 60, tick % 60)
}

impl Rig {
    async fn new() -> Self {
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
        let client = GithubClient::new(Some(&hosts_path)).unwrap();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            dir.path().join("approvals-state.json"),
            Duration::from_secs(900),
        )));

        Rig {
            server,
            source: PerriQueueNativeSource::new(config),
            client,
            suppress,
            caches: QueueCaches::default(),
            state: TargetedState::default(),
            prio: 250,
            tick: 0,
            approved: Vec::new(),
            _dir: dir,
        }
    }

    /// PR 42 (alice) on `payments`' main branch, returned only by the approved
    /// search, with the given reviews, rules (when given) and team members.
    async fn world(reviews_fx: &str, rules_fx: Option<&str>, members_fx: &str) -> Rig {
        let mut rig = Rig::new().await;
        rig.buckets(vec![], vec![], vec![]).await;
        rig.add_approved(REPO, 42, "alice", BASE, reviews_fx).await;
        rig.ci("success").await;
        rig.org(OWNER).await;
        if let Some(rules_fx) = rules_fx {
            rig.rules(REPO, BASE, rules_fx).await;
        }
        rig.members(TEAM_ID, members_fx).await;
        rig
    }

    async fn mount(&mut self, m: Mock) {
        self.prio = self
            .prio
            .checked_sub(1)
            .expect("a test mounted too many mocks");
        m.with_priority(self.prio).mount(&self.server).await;
    }

    // ── searches ──────────────────────────────────────────────────────────────

    async fn search(&mut self, q: &str, items: Vec<serde_json::Value>) {
        let m = Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param("q", q))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": items })));
        self.mount(m).await;
    }

    async fn search_status(&mut self, q: &str, status: u16) {
        let m = Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param("q", q))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message": "no"})));
        self.mount(m).await;
    }

    async fn buckets(
        &mut self,
        requested: Vec<serde_json::Value>,
        needs: Vec<serde_json::Value>,
        reviewed: Vec<serde_json::Value>,
    ) {
        self.search(Q_REQUESTED, requested).await;
        self.search(Q_NEEDS, needs).await;
        self.search(Q_REVIEWED, reviewed).await;
    }

    /// Publish the approved search from `self.approved`, every item stamped
    /// with the current tick as its `updated_at`.
    async fn publish_approved(&mut self) {
        let stamp = ts(self.tick);
        let items: Vec<_> = self
            .approved
            .iter()
            .map(|p| search_item(&p.repo, p.number, &p.author, p.draft, &stamp))
            .collect();
        self.search(Q_APPROVED, items).await;
    }

    /// GitHub says every approved PR was touched: the search shows a newer
    /// `updated_at`, which is what a new review or push does.
    async fn bump(&mut self) {
        self.tick += 1;
        self.publish_approved().await;
    }

    async fn add_approved(
        &mut self,
        repo: &str,
        number: u64,
        author: &str,
        base: &str,
        reviews_fx: &str,
    ) {
        self.approved.push(ApprovedPr {
            repo: repo.to_owned(),
            number,
            author: author.to_owned(),
            draft: false,
        });
        self.pr_detail(repo, number, base, HEAD).await;
        self.reviews(repo, number, reviews_fx).await;
        self.publish_approved().await;
    }

    // ── per-PR reads ──────────────────────────────────────────────────────────

    async fn pr_detail(&mut self, repo: &str, number: u64, base: &str, head: &str) {
        let body = json!({
            "number": number,
            "state": "open",
            "merged_at": null,
            "head": { "sha": head, "ref": format!("feature/pr-{number}") },
            "base": { "ref": base },
        });
        let m = Mock::given(method("GET"))
            .and(path(format!("/repos/{repo}/pulls/{number}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body));
        self.mount(m).await;
    }

    async fn reviews(&mut self, repo: &str, number: u64, fixture: &str) {
        let m = Mock::given(method("GET"))
            .and(path(format!("/repos/{repo}/pulls/{number}/reviews")))
            .respond_with(json_response(fx(fixture)));
        self.mount(m).await;
    }

    /// Check-runs for any SHA, all with `conclusion`, from GitHub Actions.
    async fn ci(&mut self, conclusion: &str) {
        let body = json!({"check_runs": [{
            "name": "build", "status": "completed", "conclusion": conclusion,
            "id": 1, "app": { "slug": "github-actions" }, "output": {}
        }]});
        let m = Mock::given(method("GET"))
            .and(path_regex(r".*/commits/.*/check-runs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body));
        self.mount(m).await;
    }

    /// The legacy commit-status rollup for any SHA.
    async fn commit_status(&mut self, state: &str) {
        let m = Mock::given(method("GET"))
            .and(path_regex(r".*/commits/.*/status"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"state": state, "statuses": [{"state": state}]})),
            );
        self.mount(m).await;
    }

    // ── rules, org, team ──────────────────────────────────────────────────────

    /// A 200 with an ETag, and a 304 for a request that presents that ETag.
    async fn conditional(&mut self, p: String, body: String, etag: &str) {
        let full = Mock::given(method("GET"))
            .and(path(p.clone()))
            .respond_with(json_response(body).insert_header("etag", etag));
        self.mount(full).await;
        let not_modified = Mock::given(method("GET"))
            .and(path(p))
            .and(header("if-none-match", etag))
            .respond_with(ResponseTemplate::new(304).insert_header("etag", etag));
        self.mount(not_modified).await;
    }

    async fn rules(&mut self, repo: &str, base: &str, fixture: &str) {
        self.conditional(rules_path(repo, base), fx(fixture), RULES_ETAG)
            .await;
    }

    async fn rules_with_etag(&mut self, repo: &str, base: &str, fixture: &str, etag: &str) {
        self.conditional(rules_path(repo, base), fx(fixture), etag)
            .await;
    }

    async fn org(&mut self, owner: &str) {
        let m = Mock::given(method("GET"))
            .and(path(org_path(owner)))
            .respond_with(json_response(fx("org.json")));
        self.mount(m).await;
    }

    async fn members(&mut self, team: u64, fixture: &str) {
        self.conditional(members_path(team), fx(fixture), MEMBERS_ETAG)
            .await;
    }

    async fn members_with_etag(&mut self, team: u64, fixture: &str, etag: &str) {
        self.conditional(members_path(team), fx(fixture), etag)
            .await;
    }

    /// Make one endpoint answer with a failure.
    async fn respond(&mut self, p: String, status: u16, headers: &[(&str, &str)], body: &str) {
        let mut t = ResponseTemplate::new(status).set_body_raw(body.to_owned(), "application/json");
        for (k, v) in headers {
            t = t.insert_header(*k, *v);
        }
        let m = Mock::given(method("GET")).and(path(p)).respond_with(t);
        self.mount(m).await;
    }

    async fn rules_fail(&mut self, repo: &str, base: &str, f: &Failure) {
        self.respond(rules_path(repo, base), f.status, &f.headers, f.body)
            .await;
    }

    /// GitHub answers 500 to this PR's `/reviews` from now on (until a later
    /// `reviews()` says otherwise).
    async fn reviews_fail(&mut self, repo: &str, number: u64) {
        self.respond(
            reviews_path(repo, number),
            500,
            &[],
            r#"{"message":"boom"}"#,
        )
        .await;
    }

    /// GitHub answers 500 to this PR's `/pulls/{n}` from now on (until a later
    /// `pr_detail()` says otherwise).
    async fn pr_detail_fail(&mut self, repo: &str, number: u64) {
        self.respond(pulls_path(repo, number), 500, &[], r#"{"message":"boom"}"#)
            .await;
    }

    // ── driving ───────────────────────────────────────────────────────────────

    async fn fetch(&mut self) -> PrQueueSnapshot {
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(self.server.uri()));
        self.source
            .fetch(&self.client, ME, &mut self.caches, &self.suppress)
            .await
            .expect("fetch() must succeed")
    }

    async fn apply(&mut self, ev: &RelayEvent) -> Outcome {
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(self.server.uri()));
        apply_relay_event(
            &self.client,
            ME,
            ev,
            &mut self.caches,
            &self.suppress,
            &mut self.state,
        )
        .await
    }

    /// The snapshot the queue would publish right now, from the ledger alone.
    fn items(&mut self) -> Vec<PrQueueItem> {
        render_with_suppression(&mut self.caches, ME, &self.suppress).visible
    }

    fn age(&mut self, secs: u64) {
        self.caches.review_rules.age_by(secs);
    }

    async fn counts(&self) -> Counts {
        let reqs = self.server.received_requests().await.unwrap();
        let mut c = Counts::default();
        for r in &reqs {
            match kind(r.url.path()) {
                Kind::Search => {
                    c.search += 1;
                    if r.url
                        .query_pairs()
                        .any(|(k, v)| k == "q" && v == Q_APPROVED)
                    {
                        c.approved_search += 1;
                    }
                }
                Kind::Graphql => c.graphql += 1,
                Kind::Org => c.org += 1,
                Kind::Members => c.members += 1,
                Kind::Rules => c.rules += 1,
                Kind::Pulls => c.pulls += 1,
                Kind::Reviews => c.reviews += 1,
                Kind::Ci => c.ci += 1,
                Kind::Other => {}
            }
        }
        c
    }

    async fn requests_of(&self, k: Kind) -> Vec<wiremock::Request> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| kind(r.url.path()) == k)
            .collect()
    }

    /// Every request the approved search received, oldest first.
    async fn approved_search_requests(&self) -> Vec<wiremock::Request> {
        self.requests_of(Kind::Search)
            .await
            .into_iter()
            .filter(|r| {
                r.url
                    .query_pairs()
                    .any(|(k, v)| k == "q" && v == Q_APPROVED)
            })
            .collect()
    }

    /// How many PRs the poll(s) so far opened with a `/pulls/{n}` read: the ones
    /// that were evaluated over the network.
    async fn distinct_prs_read(&self) -> usize {
        self.requests_of(Kind::Pulls)
            .await
            .iter()
            .map(|r| r.url.path().to_owned())
            .collect::<HashSet<_>>()
            .len()
    }

    /// Publish the approved search the way GitHub pages it: `items` are served
    /// 100 to a page, `total_count` is what the search reports, and every page
    /// carries its own ETag and answers 304 to it. A page past the second is
    /// not mounted at all (the fake GitHub answers 404 to it).
    async fn publish_paged(&mut self, items: Vec<Value>, total_count: u64) {
        let (first, rest) = items.split_at(items.len().min(100));
        let second: Vec<Value> = rest.iter().take(100).cloned().collect();
        let tag = self.prio;
        let e1 = format!("\"approved-{tag}-page1\"");
        let e2 = format!("\"approved-{tag}-page2\"");

        let full1 = Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param("q", Q_APPROVED))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "total_count": total_count, "items": first }))
                    .insert_header("etag", e1.as_str()),
            );
        self.mount(full1).await;
        let not_modified1 = Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param("q", Q_APPROVED))
            .and(header("if-none-match", e1.as_str()))
            .respond_with(ResponseTemplate::new(304).insert_header("etag", e1.as_str()));
        self.mount(not_modified1).await;

        if !second.is_empty() {
            let full2 = Mock::given(method("GET"))
                .and(path("/search/issues"))
                .and(query_param("q", Q_APPROVED))
                .and(query_param("page", "2"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "total_count": total_count, "items": second }))
                        .insert_header("etag", e2.as_str()),
                );
            self.mount(full2).await;
            let not_modified2 = Mock::given(method("GET"))
                .and(path("/search/issues"))
                .and(query_param("q", Q_APPROVED))
                .and(query_param("page", "2"))
                .and(header("if-none-match", e2.as_str()))
                .respond_with(ResponseTemplate::new(304).insert_header("etag", e2.as_str()));
            self.mount(not_modified2).await;
        }
    }

    async fn requests_to(&self, p: &str) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == p)
            .count()
    }
}

/// The `page` a search request asked for (`None` when it did not say).
fn page_of(r: &wiremock::Request) -> Option<String> {
    r.url
        .query_pairs()
        .find(|(k, _)| k == "page")
        .map(|(_, v)| v.into_owned())
}

fn query_of(r: &wiremock::Request, name: &str) -> Option<String> {
    r.url
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

/// A world with `count` approved PRs (#1000 and up, newest first) in `payments`,
/// every one held only by the CI bot's approval and so the operator's to review.
/// The approved search is paged as GitHub would, with `total_count` as reported.
/// Detail and reviews answer for any of the PRs.
async fn crowded_world(count: usize, total_count: u64) -> Rig {
    let mut rig = Rig::new().await;
    rig.buckets(vec![], vec![], vec![]).await;
    rig.ci("success").await;
    rig.org(OWNER).await;
    rig.rules(REPO, BASE, "rules-team-rule.json").await;
    rig.members(TEAM_ID, "team-members.json").await;

    let detail = Mock::given(method("GET"))
        .and(path_regex(format!(r"^/repos/{REPO}/pulls/\d+$")))
        .respond_with(|req: &wiremock::Request| {
            let number: u64 = req
                .url
                .path()
                .rsplit('/')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            ResponseTemplate::new(200).set_body_json(json!({
                "number": number,
                "state": "open",
                "merged_at": null,
                "head": { "sha": HEAD, "ref": format!("feature/pr-{number}") },
                "base": { "ref": BASE },
            }))
        });
    rig.mount(detail).await;
    let reviews = Mock::given(method("GET"))
        .and(path_regex(format!(r"^/repos/{REPO}/pulls/\d+/reviews$")))
        .respond_with(json_response(fx("reviews-bot-only.json")));
    rig.mount(reviews).await;

    let items: Vec<Value> = (0..count)
        .map(|i| search_item(REPO, 1000 + i as u64, "alice", false, &ts(3000 - i as u32)))
        .collect();
    rig.publish_paged(items, total_count).await;
    rig
}

fn header_of(r: &wiremock::Request, name: &str) -> Option<String> {
    r.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

// ── Failures GitHub can answer a rules read with ──────────────────────────────

struct Failure {
    label: &'static str,
    status: u16,
    headers: Vec<(&'static str, &'static str)>,
    body: &'static str,
    last_failure: &'static str,
    /// The failure pauses every rule-path read, not just this entry.
    pauses_everything: bool,
}

fn forbidden() -> Failure {
    Failure {
        label: "403",
        status: 403,
        headers: vec![],
        body: r#"{"message":"Resource not accessible by integration"}"#,
        last_failure: "forbidden",
        pauses_everything: false,
    }
}

fn not_found() -> Failure {
    Failure {
        label: "404",
        status: 404,
        headers: vec![],
        body: r#"{"message":"Not Found"}"#,
        last_failure: "not_found",
        pauses_everything: false,
    }
}

fn rate_limited_429() -> Failure {
    Failure {
        label: "429",
        // Retry-After is shorter than the five-minute backoff, so a test can
        // age past both with one step.
        status: 429,
        headers: vec![("retry-after", "30")],
        body: r#"{"message":"rate limited"}"#,
        last_failure: "rate_limited",
        pauses_everything: true,
    }
}

fn server_error() -> Failure {
    Failure {
        label: "500",
        status: 500,
        headers: vec![],
        body: r#"{"message":"boom"}"#,
        last_failure: "server",
        pauses_everything: false,
    }
}

fn unparseable() -> Failure {
    Failure {
        label: "200 with a body that is not rules",
        status: 200,
        headers: vec![],
        body: "this is not json {",
        last_failure: "unparseable",
        pauses_everything: false,
    }
}

fn every_failure() -> Vec<Failure> {
    vec![
        forbidden(),
        not_found(),
        rate_limited_429(),
        server_error(),
        unparseable(),
    ]
}

/// The failures the backoff tests loop over: one per way GitHub says no.
fn backoff_failures() -> Vec<Failure> {
    vec![forbidden(), not_found(), rate_limited_429()]
}

// ── Reading snapshots ─────────────────────────────────────────────────────────

fn numbers(items: &[PrQueueItem]) -> Vec<u64> {
    items.iter().map(|i| i.number).collect()
}

fn sorted_numbers(items: &[PrQueueItem]) -> Vec<u64> {
    let mut n = numbers(items);
    n.sort_unstable();
    n
}

fn bucket_of(items: &[PrQueueItem], number: u64) -> Option<&str> {
    items
        .iter()
        .find(|i| i.number == number)
        .map(|i| i.bucket.as_str())
}

fn deferred_of(f: &Value) -> u64 {
    f["deferred"]
        .as_u64()
        .unwrap_or_else(|| panic!("`deferred` must be a count: {f}"))
}

/// The `review_rules` fact, as the JSON an operator would read.
fn fact(snap: &PrQueueSnapshot) -> Value {
    serde_json::to_value(&snap.review_rules).expect("review_rules serialises")
}

fn healthy_fact() -> Value {
    json!({
        "state": "ok",
        "rules_unreadable": 0,
        "teams_unreadable": 0,
        "last_failure": no_failures(),
        "approved_search": "ok",
        "truncated": false,
        "deferred": 0,
        "budget_paused": false,
    })
}

/// `last_failure` when every source is healthy.
fn no_failures() -> Value {
    json!({
        "rules": null,
        "membership": null,
        "reviews": null,
        "search": null,
    })
}

const FACT_KEYS: [&str; 8] = [
    "state",
    "rules_unreadable",
    "teams_unreadable",
    "last_failure",
    "approved_search",
    "truncated",
    "deferred",
    "budget_paused",
];

/// The sources `last_failure` reports on, one value each.
const LAST_FAILURE_KEYS: [&str; 4] = ["rules", "membership", "reviews", "search"];

/// Degraded, with `source`'s last failure (`rules` or `membership`) being
/// `last_failure`.
fn assert_degraded(f: &Value, rules: u64, teams: u64, source: &str, last_failure: &str, ctx: &str) {
    assert_eq!(f["state"], "degraded", "{ctx}: {f}");
    assert_eq!(f["rules_unreadable"], rules, "{ctx}: {f}");
    assert_eq!(f["teams_unreadable"], teams, "{ctx}: {f}");
    assert_eq!(f["last_failure"][source], last_failure, "{ctx}: {f}");
}

/// Which PRs the queue lists for PR 42 under these rules, reviews and members.
async fn listed_with(rules_fx: &str, reviews_fx: &str, members_fx: &str) -> Vec<u64> {
    let mut rig = Rig::world(reviews_fx, Some(rules_fx), members_fx).await;
    numbers(&rig.fetch().await.items)
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-1  An approved PR that still needs the operator's team is queued
// ═════════════════════════════════════════════════════════════════════════════

/// The whole point of the feature. GitHub says the PR is approved (the CI bot
/// approved it) but the repo's rules want a review from a team the operator is
/// on, so it is the operator's to review.
#[tokio::test]
async fn an_approved_pr_whose_only_approval_is_a_bot_is_queued_for_a_member_of_the_required_team() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;

    let snap = rig.fetch().await;

    assert_eq!(numbers(&snap.items), vec![42]);
    let item = &snap.items[0];
    assert_eq!(item.bucket, "needs_review");
    assert_eq!(item.author, "alice");
    assert!(!item.is_bot);
    assert_eq!(item.head_sha, HEAD);
    assert_eq!(item.ci_state, CiState::Success);
    assert_eq!(fact(&snap), healthy_fact(), "a working rule path says so");
}

#[tokio::test]
async fn a_dependabot_pr_in_the_same_position_goes_to_the_dependabot_bucket() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.approved[0].author = "dependabot[bot]".to_owned();
    rig.publish_approved().await;

    let snap = rig.fetch().await;

    // The title names no update and no branch was read: its facts are missing,
    // so it is shown rather than held, in the dependabot bucket for an older
    // client.
    assert!(snap.hidden.is_empty());
    assert_eq!(numbers(&snap.items), vec![42]);
    assert_eq!(snap.items[0].bucket, "dependabot");
    assert!(snap.items[0].is_bot);
}

/// File patterns are not read: the rule is treated as applying to every PR.
#[tokio::test]
async fn a_team_rule_with_narrow_file_patterns_is_treated_as_applying() {
    let listed = listed_with(
        "rules-narrow-patterns.json",
        "reviews-bot-only.json",
        "team-members.json",
    )
    .await;
    assert_eq!(listed, vec![42]);
}

/// Drafts and the operator's own PRs are never the operator's to review, even
/// if the rules and the team say otherwise.
#[tokio::test]
async fn drafts_and_the_operators_own_prs_are_never_queued_by_the_rule_path() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.add_approved(REPO, 50, ME, BASE, "reviews-bot-only.json")
        .await;
    rig.add_approved(REPO, 51, "alice", BASE, "reviews-bot-only.json")
        .await;
    rig.approved.last_mut().unwrap().draft = true;
    rig.publish_approved().await;

    let snap = rig.fetch().await;

    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "neither my own #50 nor the draft #51"
    );
}

/// The rule path only adds. A PR the other searches list stays listed in its
/// own bucket even when the approved search also returns it and the rules are
/// satisfied.
#[tokio::test]
async fn the_rule_path_never_removes_a_pr_another_search_lists() {
    let mut rig = Rig::new().await;
    rig.buckets(
        vec![search_item(REPO, 5, "bob", false, "2026-06-07T11:00:00Z")],
        vec![search_item(REPO, 7, "carol", false, "2026-06-07T11:00:00Z")],
        vec![],
    )
    .await;
    rig.add_approved(REPO, 5, "bob", BASE, "reviews-bot-then-member.json")
        .await;
    rig.add_approved(REPO, 7, "carol", BASE, "reviews-bot-then-member.json")
        .await;
    rig.ci("success").await;
    rig.org(OWNER).await;
    rig.rules(REPO, BASE, "rules-team-rule.json").await;
    rig.members(TEAM_ID, "team-members.json").await;

    let snap = rig.fetch().await;

    assert_eq!(sorted_numbers(&snap.items), vec![5, 7]);
    assert_eq!(bucket_of(&snap.items, 5), Some("requested"));
    assert_eq!(bucket_of(&snap.items, 7), Some("needs_review"));
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-2  A team member's approval clears it
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_team_members_approval_removes_the_pr_on_the_next_poll() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    assert_eq!(numbers(&rig.fetch().await.items), vec![42]);

    // A teammate approves; GitHub bumps `updated_at`.
    rig.reviews(REPO, 42, "reviews-bot-then-member.json").await;
    rig.bump().await;
    let snap = rig.fetch().await;

    assert!(
        snap.items.is_empty(),
        "the rule is met, so the PR is nobody's to review; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(fact(&snap)["state"], "ok");
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-3  Which approvals count
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_approval_from_someone_outside_the_team_does_not_satisfy_the_team_rule() {
    let listed = listed_with(
        "rules-team-rule.json",
        "reviews-bot-then-outsider.json",
        "team-members.json",
    )
    .await;
    assert_eq!(listed, vec![42]);
}

#[tokio::test]
async fn a_member_approval_followed_by_a_comment_still_satisfies_the_rule() {
    let listed = listed_with(
        "rules-team-rule.json",
        "reviews-member-then-comment.json",
        "team-members.json",
    )
    .await;
    assert!(listed.is_empty(), "a comment changes no one's verdict");
}

#[tokio::test]
async fn a_dismissed_member_approval_does_not_satisfy_the_rule() {
    let listed = listed_with(
        "rules-team-rule.json",
        "reviews-member-dismissed.json",
        "team-members.json",
    )
    .await;
    assert_eq!(listed, vec![42]);
}

#[tokio::test]
async fn a_member_who_approved_and_then_requested_changes_no_longer_counts() {
    let listed = listed_with(
        "rules-team-rule.json",
        "reviews-member-then-changes-requested.json",
        "team-members.json",
    )
    .await;
    assert_eq!(listed, vec![42], "their current review is the later one");
}

#[tokio::test]
async fn an_approval_on_an_older_commit_does_not_count_when_the_ruleset_dismisses_stale_reviews() {
    let listed = listed_with(
        "rules-dismiss-stale.json",
        "reviews-member-stale-commit.json",
        "team-members.json",
    )
    .await;
    assert_eq!(listed, vec![42]);
}

#[tokio::test]
async fn an_approval_on_an_older_commit_still_counts_when_the_ruleset_does_not_dismiss_stale_reviews(
) {
    let listed = listed_with(
        "rules-team-rule.json",
        "reviews-member-stale-commit.json",
        "team-members.json",
    )
    .await;
    assert!(listed.is_empty());
}

#[tokio::test]
async fn an_approval_on_the_current_commit_satisfies_a_ruleset_that_dismisses_stale_reviews() {
    let listed = listed_with(
        "rules-dismiss-stale.json",
        "reviews-bot-then-member.json",
        "team-members.json",
    )
    .await;
    assert!(listed.is_empty());
}

#[tokio::test]
async fn reviewer_logins_are_matched_to_team_members_without_regard_to_case() {
    let listed = listed_with(
        "rules-team-rule.json",
        "reviews-member-login-cased.json",
        "team-members.json",
    )
    .await;
    assert!(listed.is_empty());
}

#[tokio::test]
async fn a_rule_asking_for_two_approvals_is_unmet_after_one_member_approves() {
    let listed = listed_with(
        "rules-team-rule-min2.json",
        "reviews-bot-then-member.json",
        "team-members.json",
    )
    .await;
    assert_eq!(listed, vec![42], "the bot never counts toward the two");
}

#[tokio::test]
async fn a_rule_asking_for_two_approvals_is_met_by_two_members() {
    let listed = listed_with(
        "rules-team-rule-min2.json",
        "reviews-two-members.json",
        "team-members.json",
    )
    .await;
    assert!(listed.is_empty());
}

/// A team too big for one page of members is read in full.
#[tokio::test]
async fn team_membership_is_read_across_pages() {
    let mut rig = Rig::world(
        "reviews-member-on-page-two.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    // The approver is on page two; the operator is on page one.
    let next = format!(
        "<{}{}?per_page=100&page=2>; rel=\"next\"",
        rig.server.uri(),
        members_path(TEAM_ID)
    );
    let page_one = Mock::given(method("GET"))
        .and(path(members_path(TEAM_ID)))
        .and(query_param_is_missing("page"))
        .respond_with(json_response(fx("team-members-page1.json")).insert_header("link", &*next));
    rig.mount(page_one).await;
    let page_two = Mock::given(method("GET"))
        .and(path(members_path(TEAM_ID)))
        .and(query_param("page", "2"))
        .respond_with(json_response(fx("team-members-page2.json")));
    rig.mount(page_two).await;

    let snap = rig.fetch().await;

    assert!(
        snap.items.is_empty(),
        "the approver only appears on the second page; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(rig.counts().await.members, 2, "two pages, two requests");
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-4  Not the operator's to review
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_pr_is_not_queued_when_the_operator_is_not_in_the_required_team() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members-without-operator.json",
    )
    .await;

    let snap = rig.fetch().await;

    assert!(
        snap.items.is_empty(),
        "someone else's team owes this review; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(
        fact(&snap),
        healthy_fact(),
        "knowing the operator is not a member is a verdict, not a failure"
    );
    assert_eq!(
        rig.counts().await.reviews,
        0,
        "he cannot satisfy the rule, so the PR's reviews are never read"
    );
}

const TEAM_B: u64 = 10482148;

/// One repo whose rules require two teams (A and B), PR 42 approved by a member
/// of A (and a bot) only. `a` and `b` are the two teams' member fixtures.
async fn two_team_world(a: &str, b: &str) -> Rig {
    let mut rig = Rig::world(
        "reviews-bot-then-member.json",
        Some("rules-two-team-rules.json"),
        a,
    )
    .await;
    rig.members(TEAM_B, b).await;
    rig
}

/// Team A's requirement is met, team B's is not. The operator is on A, which
/// is not the team still owed a review: he cannot satisfy what is missing.
#[tokio::test]
async fn a_pr_is_not_queued_when_the_only_unmet_team_rule_is_for_a_team_the_operator_is_not_in() {
    let mut rig = two_team_world(
        "team-members-a-with-operator.json",
        "team-members-b-without-operator.json",
    )
    .await;

    let snap = rig.fetch().await;

    assert!(
        snap.items.is_empty(),
        "team B owes this review and the operator is not in B; got {:?}",
        numbers(&snap.items)
    );
}

/// The same PR, but the operator is on B, the team still owed a review.
#[tokio::test]
async fn a_pr_is_queued_when_the_unmet_team_rule_is_for_a_team_the_operator_is_in() {
    let mut rig = two_team_world(
        "team-members-a-without-operator.json",
        "team-members-b-with-operator.json",
    )
    .await;

    let snap = rig.fetch().await;

    assert_eq!(numbers(&snap.items), vec![42]);
}

#[tokio::test]
async fn an_unmet_two_approval_rule_stays_out_of_the_queue_once_the_operator_has_approved() {
    let listed = listed_with(
        "rules-team-rule-min2.json",
        "reviews-operator-approved.json",
        "team-members.json",
    )
    .await;
    assert!(
        listed.is_empty(),
        "the operator already gave the review this PR was waiting on from them"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-5  No team rule: nothing changes, and nothing extra is read
// ═════════════════════════════════════════════════════════════════════════════

/// A bucket-2 PR that every poll lists today, plus an approved PR the rules
/// don't gate on any team. Returns the snapshot's items and the request counts.
async fn poll_with_ungated_approved_pr(
    rules_fx: &str,
    approved_search_available: bool,
) -> (Vec<PrQueueItem>, Counts) {
    let mut rig = Rig::world("reviews-bot-only.json", Some(rules_fx), "team-members.json").await;
    rig.buckets(
        vec![],
        vec![search_item(REPO, 7, "carol", false, "2026-06-07T11:00:00Z")],
        vec![],
    )
    .await;
    rig.pr_detail(REPO, 7, BASE, "sha-7").await;
    if !approved_search_available {
        // Today's behaviour: the fourth search does not exist.
        rig.search_status(Q_APPROVED, 404).await;
    }
    let snap = rig.fetch().await;
    let counts = rig.counts().await;
    (snap.items, counts)
}

#[tokio::test]
async fn repos_without_a_team_gate_leave_the_snapshot_exactly_as_it_was_and_read_no_reviews_or_members(
) {
    for rules_fx in [
        "rules-no-team-rule.json",
        "rules-empty.json",
        // Zero approvals means the reviewer is optional, not a gate.
        "rules-optional-team.json",
        // A rule that names a person rather than a team is not a team gate.
        "rules-user-reviewer.json",
    ] {
        let (without, _) = poll_with_ungated_approved_pr(rules_fx, false).await;
        let (with, counts) = poll_with_ungated_approved_pr(rules_fx, true).await;

        assert_eq!(numbers(&with), vec![7], "{rules_fx}: only today's PR");
        assert_eq!(
            with, without,
            "{rules_fx}: the snapshot must equal today's for the same searches"
        );
        assert_eq!(
            counts.approved_search, 1,
            "{rules_fx}: the fourth search ran"
        );
        assert_eq!(
            counts.reviews, 0,
            "{rules_fx}: no /reviews request for an ungated approved PR"
        );
        assert_eq!(
            counts.members, 0,
            "{rules_fx}: no /members request for an ungated approved PR"
        );
    }
}

/// An approved PR that doesn't qualify must not be remembered. If it were, every
/// CI event on its head would become a paid read in the relay path instead of a
/// free ignore.
#[tokio::test]
async fn an_approved_pr_that_does_not_qualify_is_not_a_candidate() {
    let mut rig = Rig::world(
        "reviews-bot-then-member.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;

    let snap = rig.fetch().await;
    assert!(snap.items.is_empty());

    let ci_event = RelayEvent {
        event_type: "ci.completed".to_owned(),
        event_id: Some("evt-ci".to_owned()),
        delivered_at: Some(Utc.with_ymd_and_hms(2026, 6, 7, 12, 0, 0).unwrap()),
        repo: Some(REPO.to_owned()),
        head_sha: Some(HEAD.to_owned()),
        ..Default::default()
    };
    assert_eq!(
        classify_event(&ci_event, ME, &rig.caches),
        Action::Ignore,
        "CI on a PR that is not mine to review costs nothing"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-6  Unreadable rules or membership: fall back, say so, back off
// ═════════════════════════════════════════════════════════════════════════════

/// Rules unreadable, PR 42 held only by the CI bot's approval.
async fn rules_failing(f: &Failure, reviews_fx: &str) -> Rig {
    let mut rig = Rig::world(reviews_fx, None, "team-members.json").await;
    rig.rules_fail(REPO, BASE, f).await;
    rig
}

#[tokio::test]
async fn unreadable_rules_fall_back_to_queueing_a_pr_approved_only_by_a_bot() {
    for f in every_failure() {
        let mut rig = rules_failing(&f, "reviews-bot-only.json").await;

        let snap = rig.fetch().await;

        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: a bot's approval never clears a PR",
            f.label
        );
        let fact = fact(&snap);
        assert_degraded(&fact, 1, 0, "rules", f.last_failure, f.label);
        assert_eq!(fact["approved_search"], "ok", "{}", f.label);
        assert_eq!(
            fact["budget_paused"], f.pauses_everything,
            "{}: {fact}",
            f.label
        );
    }
}

#[tokio::test]
async fn unreadable_rules_fall_back_to_trusting_a_human_approval() {
    for f in every_failure() {
        let mut rig = rules_failing(&f, "reviews-bot-then-outsider.json").await;

        let snap = rig.fetch().await;

        assert!(
            snap.items.is_empty(),
            "{}: with no rules to say otherwise, a human approval clears the PR; got {:?}",
            f.label,
            numbers(&snap.items)
        );
        assert_degraded(&fact(&snap), 1, 0, "rules", f.last_failure, f.label);
    }
}

#[tokio::test]
async fn a_failed_rules_read_is_not_retried_inside_its_backoff_and_is_retried_once_after_it() {
    for f in backoff_failures() {
        let mut rig = rules_failing(&f, "reviews-bot-only.json").await;
        assert_eq!(numbers(&rig.fetch().await.items), vec![42], "{}", f.label);
        let mark = rig.counts().await;

        // The PR changes, so it needs evaluating again — and the rules cannot be
        // asked for yet.
        rig.bump().await;
        let snap = rig.fetch().await;
        assert_eq!(
            rig.counts().await.since(mark).rules,
            0,
            "{}: no rules request inside the backoff",
            f.label
        );
        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: still the fallback verdict",
            f.label
        );

        rig.age(FIVE_MIN + 1);
        rig.bump().await;
        rig.fetch().await;
        assert_eq!(
            rig.counts().await.since(mark).rules,
            1,
            "{}: exactly one retry once the backoff has passed",
            f.label
        );
    }
}

/// Never retry inside one poll: however many PRs hang off the unreadable rules,
/// the poll asks once.
#[tokio::test]
async fn a_failing_rules_read_is_attempted_once_per_poll_however_many_prs_share_it() {
    let mut rig = rules_failing(&forbidden(), "reviews-bot-only.json").await;
    rig.add_approved(REPO, 43, "bob", BASE, "reviews-bot-only.json")
        .await;
    rig.add_approved(REPO, 44, "carol", BASE, "reviews-bot-only.json")
        .await;

    let snap = rig.fetch().await;

    assert_eq!(sorted_numbers(&snap.items), vec![42, 43, 44]);
    assert_eq!(rig.counts().await.rules, 1);
    assert_eq!(
        fact(&snap)["rules_unreadable"],
        1,
        "one entry is unreadable, however many PRs sit on it"
    );
}

#[tokio::test]
async fn retry_backoff_doubles_from_five_minutes_up_to_an_hour() {
    let mut rig = rules_failing(&forbidden(), "reviews-bot-only.json").await;
    rig.fetch().await;

    // The backoff in force after the 1st, 2nd, ... failure.
    for (n, backoff) in [300u64, 600, 1200, 2400, 3600, 3600]
        .into_iter()
        .enumerate()
    {
        let mark = rig.counts().await;

        rig.age(backoff - 60);
        rig.bump().await;
        rig.fetch().await;
        assert_eq!(
            rig.counts().await.since(mark).rules,
            0,
            "failure #{}: a retry before {backoff}s would be too early",
            n + 1
        );

        rig.age(61);
        rig.bump().await;
        rig.fetch().await;
        assert_eq!(
            rig.counts().await.since(mark).rules,
            1,
            "failure #{}: one retry once {backoff}s have passed",
            n + 1
        );
    }
}

#[tokio::test]
async fn rules_that_become_readable_replace_the_fallback_verdict() {
    // A human outsider's approval: the fallback trusts it (not listed), the
    // rules do not (listed).
    let mut rig = rules_failing(&forbidden(), "reviews-bot-then-outsider.json").await;
    let snap = rig.fetch().await;
    assert!(snap.items.is_empty(), "fallback trusts a human approval");
    assert_eq!(fact(&snap)["state"], "degraded");

    rig.rules(REPO, BASE, "rules-team-rule.json").await;
    rig.age(FIVE_MIN + 1);
    rig.bump().await;
    let snap = rig.fetch().await;

    assert_eq!(numbers(&snap.items), vec![42], "now the rules decide");
    let f = fact(&snap);
    assert_eq!(f["state"], "ok", "{f}");
    assert_eq!(f["rules_unreadable"], 0, "{f}");
}

#[tokio::test]
async fn unreadable_membership_falls_back_the_same_way_and_is_counted_separately() {
    for (reviews_fx, listed) in [
        ("reviews-bot-only.json", vec![42]),
        ("reviews-bot-then-outsider.json", vec![]),
    ] {
        let mut rig = Rig::world(
            reviews_fx,
            Some("rules-team-rule.json"),
            "team-members.json",
        )
        .await;
        rig.respond(members_path(TEAM_ID), 500, &[], r#"{"message":"boom"}"#)
            .await;

        let snap = rig.fetch().await;

        assert_eq!(numbers(&snap.items), listed, "{reviews_fx}");
        assert_degraded(&fact(&snap), 0, 1, "membership", "server", reviews_fx);
    }
}

#[tokio::test]
async fn a_failed_membership_read_is_not_retried_inside_its_backoff_and_is_retried_once_after_it() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.respond(members_path(TEAM_ID), 500, &[], r#"{"message":"boom"}"#)
        .await;
    rig.fetch().await;
    let mark = rig.counts().await;

    rig.bump().await;
    rig.fetch().await;
    assert_eq!(rig.counts().await.since(mark).members, 0, "inside backoff");

    rig.age(FIVE_MIN + 1);
    rig.bump().await;
    rig.fetch().await;
    assert_eq!(rig.counts().await.since(mark).members, 1, "one retry");
}

#[tokio::test]
async fn an_unreadable_org_id_falls_back_and_degrades_the_fact() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.respond(org_path(OWNER), 500, &[], r#"{"message":"boom"}"#)
        .await;

    let snap = rig.fetch().await;

    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "fallback: bot-only approval"
    );
    let f = fact(&snap);
    assert_eq!(f["state"], "degraded", "{f}");
    assert_eq!(
        f["last_failure"]["membership"], "server",
        "an org id that cannot be read leaves a team unreadable: {f}"
    );
}

/// A rate limit is everyone's problem: until it lifts, nothing on the rule path
/// reads, including entries that never failed.
#[tokio::test]
async fn a_rate_limited_rules_read_pauses_every_rule_path_read() {
    let mut rig = Rig::world("reviews-bot-only.json", None, "team-members.json").await;
    rig.rules_fail(REPO, BASE, &rate_limited_429()).await;
    let snap = rig.fetch().await;
    assert_eq!(fact(&snap)["budget_paused"], true);
    let mark = rig.counts().await;

    // A second repo shows up. It has never failed and has no backoff.
    rig.add_approved(REPO_B, 51, "bob", BASE, "reviews-bot-only.json")
        .await;
    rig.rules(REPO_B, BASE, "rules-team-rule.json").await;
    rig.bump().await;
    rig.fetch().await;
    assert_eq!(
        rig.counts().await.since(mark).rules,
        0,
        "no rules request of any kind while rate limited"
    );

    // Once the limit and the backoff have passed, everything resumes.
    rig.rules(REPO, BASE, "rules-team-rule.json").await;
    rig.age(FIVE_MIN + 1);
    rig.bump().await;
    let snap = rig.fetch().await;
    assert!(
        rig.requests_to(&rules_path(REPO_B, BASE)).await >= 1,
        "the second repo's rules are read once the pause lifts"
    );
    assert_eq!(fact(&snap)["budget_paused"], false);
}

/// GitHub's secondary limits sometimes arrive as a 403 that says the budget is
/// gone. That is a rate limit, not a permissions problem.
#[tokio::test]
async fn a_403_that_says_the_budget_is_exhausted_is_treated_as_a_rate_limit() {
    let mut rig = Rig::world("reviews-bot-only.json", None, "team-members.json").await;
    let reset = (unix_now_secs() + 120).to_string();
    rig.respond(
        rules_path(REPO, BASE),
        403,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", reset.as_str()),
        ],
        r#"{"message":"API rate limit exceeded"}"#,
    )
    .await;

    let snap = rig.fetch().await;

    let f = fact(&snap);
    assert_eq!(f["last_failure"]["rules"], "rate_limited", "{f}");
    assert_eq!(f["budget_paused"], true, "{f}");
    assert_eq!(numbers(&snap.items), vec![42], "fallback still applies");
}

/// A server that says "come back in a day" does not get to silence the rule
/// path for a day.
#[tokio::test]
async fn a_rate_limit_pause_is_capped_at_an_hour() {
    let mut rig = Rig::world("reviews-bot-only.json", None, "team-members.json").await;
    rig.respond(
        rules_path(REPO, BASE),
        429,
        &[("retry-after", "86400")],
        r#"{"message":"slow down"}"#,
    )
    .await;
    rig.fetch().await;
    let mark = rig.counts().await;

    rig.age(HOUR + 1);
    rig.bump().await;
    rig.fetch().await;

    assert_eq!(
        rig.counts().await.since(mark).rules,
        1,
        "an hour is the longest a pause can last"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-7  How long rules and membership are trusted
// ═════════════════════════════════════════════════════════════════════════════

/// A world where the rules matter to the answer: a human outsider's approval is
/// listed under the rules but would not be under the fallback, so a PR staying
/// listed proves the cached rules are still in use.
async fn warm_world() -> Rig {
    let mut rig = Rig::world(
        "reviews-bot-then-outsider.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    let snap = rig.fetch().await;
    assert_eq!(numbers(&snap.items), vec![42]);
    let c = rig.counts().await;
    assert_eq!(c.rules, 1, "rules are read once per repo and base");
    assert_eq!(c.members, 1, "membership is read once per team");
    assert_eq!(c.org, 1, "the org id is read once");
    rig
}

#[tokio::test]
async fn within_the_hour_neither_rules_nor_membership_nor_org_are_read_again() {
    let mut rig = warm_world().await;
    let mark = rig.counts().await;

    rig.bump().await;
    let snap = rig.fetch().await;

    let d = rig.counts().await.since(mark);
    assert_eq!(
        (d.rules, d.members, d.org),
        (0, 0, 0),
        "even though the PR changed and was evaluated again"
    );
    assert_eq!(numbers(&snap.items), vec![42]);
    assert_eq!(fact(&snap), healthy_fact());
}

#[tokio::test]
async fn after_an_hour_rules_are_re_read_with_a_conditional_get_and_membership_is_not() {
    let mut rig = warm_world().await;
    let mark = rig.counts().await;

    rig.age(HOUR + 1);
    rig.bump().await;
    let snap = rig.fetch().await;

    let d = rig.counts().await.since(mark);
    assert_eq!(d.rules, 1, "rules are due");
    assert_eq!(d.members, 0, "membership is good for a day");
    assert_eq!(d.org, 0);
    let rules_reqs = rig.requests_of(Kind::Rules).await;
    assert_eq!(
        header_of(rules_reqs.last().unwrap(), "if-none-match").as_deref(),
        Some(RULES_ETAG),
        "the re-read is conditional"
    );
    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "a 304 keeps the rules (the fallback would not list this PR)"
    );
    assert_eq!(fact(&snap)["state"], "ok");
}

#[tokio::test]
async fn an_edit_to_the_rules_is_picked_up_once_the_hour_is_up() {
    let mut rig = warm_world().await;

    // The team requirement is removed from the repo.
    rig.rules_with_etag(REPO, BASE, "rules-no-team-rule.json", "\"rules-v2\"")
        .await;
    rig.age(HOUR + 1);
    rig.bump().await;
    let snap = rig.fetch().await;

    assert!(
        snap.items.is_empty(),
        "no team rule, nothing for the operator's team to do; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(fact(&snap)["state"], "ok");
}

#[tokio::test]
async fn membership_is_re_read_after_a_day_and_the_org_id_never_is() {
    let mut rig = warm_world().await;
    let mark = rig.counts().await;

    // Unused for a day, so the entry is dropped (and re-read in full): the org
    // id, kept for the daemon's life, is not.
    rig.age(DAY + 1);
    rig.bump().await;
    let snap = rig.fetch().await;

    let d = rig.counts().await.since(mark);
    assert_eq!(d.members, 1, "membership is due after a day");
    assert_eq!(d.org, 0, "an org's id does not change");
    assert_eq!(numbers(&snap.items), vec![42]);

    // The operator leaves the team; the next re-read notices.
    rig.members_with_etag(
        TEAM_ID,
        "team-members-without-operator.json",
        "\"members-v2\"",
    )
    .await;
    rig.age(DAY + 1);
    rig.bump().await;
    let snap = rig.fetch().await;
    assert!(
        snap.items.is_empty(),
        "no longer on the team, so no longer this operator's PR"
    );
}

#[tokio::test]
async fn a_manual_refresh_re_reads_rules_early_but_at_most_once_every_five_minutes() {
    let mut rig = warm_world().await;

    // Control: past five minutes, but nobody asked for a refresh.
    let mark = rig.counts().await;
    rig.age(FIVE_MIN + 1);
    rig.bump().await;
    rig.fetch().await;
    assert_eq!(
        rig.counts().await.since(mark).rules,
        0,
        "no refresh, no read"
    );

    // Asked for a refresh: the rules are older than five minutes, so re-read.
    let mark = rig.counts().await;
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    rig.bump().await;
    let snap = rig.fetch().await;
    let d = rig.counts().await.since(mark);
    assert_eq!(d.rules, 1, "a manual refresh re-reads early");
    assert_eq!(d.members, 0, "membership is younger than an hour");
    assert_eq!(numbers(&snap.items), vec![42]);

    // Asked again straight away: that read is only moments old.
    let mark = rig.counts().await;
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    rig.bump().await;
    rig.fetch().await;
    assert_eq!(
        rig.counts().await.since(mark).rules,
        0,
        "at most once per five minutes"
    );

    // Five minutes on, it may read again.
    let mark = rig.counts().await;
    rig.age(FIVE_MIN + 1);
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    rig.bump().await;
    rig.fetch().await;
    assert_eq!(rig.counts().await.since(mark).rules, 1);
}

#[tokio::test]
async fn a_manual_refresh_re_reads_membership_only_when_it_is_more_than_an_hour_old() {
    let mut rig = warm_world().await;

    let mark = rig.counts().await;
    rig.age(FIVE_MIN + 1);
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    rig.bump().await;
    rig.fetch().await;
    assert_eq!(
        rig.counts().await.since(mark).members,
        0,
        "a few minutes old is fresh enough"
    );

    let mark = rig.counts().await;
    rig.age(HOUR + 1);
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    rig.bump().await;
    let snap = rig.fetch().await;
    assert_eq!(
        rig.counts().await.since(mark).members,
        1,
        "an hour old and asked to refresh"
    );
    assert_eq!(numbers(&snap.items), vec![42]);
}

/// Rules are cached per repository *and base branch*: a PR into `develop` is
/// judged by `develop`'s rules.
#[tokio::test]
async fn rules_are_read_once_per_repository_and_base_branch() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.add_approved(REPO, 43, "bob", BASE, "reviews-bot-only.json")
        .await;
    rig.add_approved(REPO, 44, "carol", "develop", "reviews-bot-only.json")
        .await;
    rig.rules(REPO, "develop", "rules-no-team-rule.json").await;

    let snap = rig.fetch().await;

    assert_eq!(
        sorted_numbers(&snap.items),
        vec![42, 43],
        "#44 targets a branch with no team rule"
    );
    assert_eq!(rig.requests_to(&rules_path(REPO, BASE)).await, 1);
    assert_eq!(rig.requests_to(&rules_path(REPO, "develop")).await, 1);
}

/// Pages of 100: GitHub's default of 30 would silently miss reviews and
/// members on busy PRs and big teams.
#[tokio::test]
async fn rules_reviews_and_members_are_requested_one_hundred_to_a_page() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.fetch().await;

    for k in [Kind::Rules, Kind::Reviews, Kind::Members] {
        let reqs = rig.requests_of(k).await;
        assert!(!reqs.is_empty(), "{k:?} was never requested");
        for r in reqs {
            assert!(
                r.url
                    .query_pairs()
                    .any(|(key, v)| key == "per_page" && v == "100"),
                "{k:?} request lacks per_page=100: {}",
                r.url.query().unwrap_or("")
            );
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-8  The approved search is allowed to fail
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_failing_approved_search_does_not_fail_the_poll_and_the_other_buckets_publish() {
    for status in [None, Some(500u16)] {
        let mut rig = Rig::new().await;
        rig.buckets(
            vec![search_item(REPO, 5, "bob", false, "2026-06-07T11:00:00Z")],
            vec![search_item(REPO, 7, "carol", false, "2026-06-07T11:00:00Z")],
            vec![],
        )
        .await;
        rig.pr_detail(REPO, 5, BASE, "sha-5").await;
        rig.pr_detail(REPO, 7, BASE, "sha-7").await;
        rig.ci("success").await;
        // `None`: the query is simply not mounted and GitHub answers 404.
        if let Some(status) = status {
            rig.search_status(Q_APPROVED, status).await;
        }

        let snap = rig.fetch().await;

        assert_eq!(
            sorted_numbers(&snap.items),
            vec![5, 7],
            "{status:?}: buckets one to three publish as before"
        );
        assert!(!snap.stale && snap.error.is_none(), "{status:?}");
        assert_eq!(fact(&snap)["approved_search"], "failed", "{status:?}");
    }
}

#[tokio::test]
async fn a_failing_approved_search_keeps_the_rule_prs_cached_verdicts() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.buckets(
        vec![],
        vec![search_item(REPO, 7, "carol", false, "2026-06-07T11:00:00Z")],
        vec![],
    )
    .await;
    rig.pr_detail(REPO, 7, BASE, "sha-7").await;
    let snap = rig.fetch().await;
    assert_eq!(sorted_numbers(&snap.items), vec![7, 42]);
    assert_eq!(fact(&snap)["approved_search"], "ok");

    // The approved search starts failing and the ordinary buckets move on.
    rig.search_status(Q_APPROVED, 500).await;
    rig.buckets(
        vec![],
        vec![search_item(REPO, 9, "dave", false, "2026-06-07T11:05:00Z")],
        vec![],
    )
    .await;
    rig.pr_detail(REPO, 9, BASE, "sha-9").await;
    let snap = rig.fetch().await;

    assert_eq!(
        sorted_numbers(&snap.items),
        vec![9, 42],
        "#7 left, #9 arrived, and the rule PR stays on its last verdict"
    );
    assert_eq!(fact(&snap)["approved_search"], "failed");

    // The search recovers, and now shows a teammate's approval.
    rig.reviews(REPO, 42, "reviews-bot-then-member.json").await;
    rig.bump().await;
    let snap = rig.fetch().await;
    assert_eq!(numbers(&snap.items), vec![9]);
    assert_eq!(fact(&snap)["approved_search"], "ok");
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-9  A rule-path PR with failing checks is not listed
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_rule_path_pr_with_a_failing_check_run_is_not_listed() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.ci("failure").await;

    let snap = rig.fetch().await;

    assert!(
        snap.items.is_empty(),
        "red CI hides a PR from the queue whichever search found it; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(
        fact(&snap),
        healthy_fact(),
        "a failing build is not a failure of the rule path"
    );
}

#[tokio::test]
async fn a_rule_path_pr_with_a_failing_commit_status_is_not_listed() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.commit_status("failure").await;

    let snap = rig.fetch().await;

    assert!(snap.items.is_empty(), "got {:?}", numbers(&snap.items));
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-10  The relay path evaluates from caches and costs one GraphQL request
// ═════════════════════════════════════════════════════════════════════════════

fn review_submitted(reviewer: &str, state: &str) -> RelayEvent {
    RelayEvent {
        event_type: "pr.review_submitted".to_owned(),
        event_id: Some(format!("evt-{reviewer}")),
        delivered_at: Some(Utc.with_ymd_and_hms(2026, 6, 7, 12, 0, 0).unwrap()),
        repo: Some(REPO.to_owned()),
        number: Some(42),
        reviewer: Some(reviewer.to_owned()),
        review_state: Some(state.to_owned()),
        ..Default::default()
    }
}

/// GraphQL's answer for PR 42, with the fields the rule path reads.
fn probe_body(review_decision: &str, reviews: &[(&str, &str, &str, &str)]) -> Value {
    json!({"data": {"repository": {"pullRequest": {
        "number": 42,
        "title": "PR 42",
        "url": format!("https://github.com/{REPO}/pull/42"),
        "isDraft": false,
        "state": "OPEN",
        "merged": false,
        "updatedAt": "2026-06-07T12:30:00Z",
        "headRefOid": HEAD,
        "headRefName": "feature/pr-42",
        "baseRefName": BASE,
        "body": "",
        "reviewDecision": review_decision,
        "author": {"login": "alice", "__typename": "User"},
        "reviewRequests": {"nodes": []},
        "reviews": {"nodes": reviews.iter().map(|(login, ty, state, commit)| json!({
            "state": state,
            "submittedAt": "2026-06-07T12:10:00Z",
            "author": {"login": login, "__typename": ty},
            "commit": {"oid": commit},
        })).collect::<Vec<_>>()},
    }}}})
}

async fn mount_probe(rig: &mut Rig, body: Value) {
    let m = Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("\"number\":42"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body));
    rig.mount(m).await;
}

/// A `tracing` writer that keeps everything in memory.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Warm the caches with a poll that lists PR 42, apply one review event whose
/// probe says `reviews`, and return what the relay path did. Then run the next
/// poll against GitHub's real state and check the divergence audit is silent.
async fn relay_review_then_poll(
    reviewer: &str,
    probe_reviews: &[(&str, &str, &str, &str)],
    poll_reviews_fx: &str,
    still_listed: bool,
) {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    assert_eq!(numbers(&rig.fetch().await.items), vec![42]);

    mount_probe(&mut rig, probe_body("APPROVED", probe_reviews)).await;
    let mark = rig.counts().await;

    rig.apply(&review_submitted(reviewer, "approved")).await;

    let items = rig.items();
    assert_eq!(
        numbers(&items),
        if still_listed { vec![42] } else { vec![] },
        "relay verdict after {reviewer}'s approval"
    );
    if still_listed {
        assert_eq!(bucket_of(&items, 42), Some("needs_review"));
    }
    let d = rig.counts().await.since(mark);
    assert_eq!(d.graphql, 1, "exactly one probe");
    assert_eq!(
        (d.rules, d.members, d.org, d.reviews, d.search),
        (0, 0, 0, 0, 0),
        "the rule path in the relay is evaluated from caches alone"
    );
    assert!(
        rig.state
            .touched_since_poll
            .contains(&(REPO.to_owned(), 42)),
        "the probe put #42 in the audit set"
    );

    // The next full poll sees GitHub's real state.
    rig.reviews(REPO, 42, poll_reviews_fx).await;
    rig.bump().await;
    let poll = rig.fetch().await;
    assert_eq!(
        numbers(&poll.items),
        if still_listed { vec![42] } else { vec![] },
        "the poll must agree with the relay"
    );

    let targeted = PrQueueSnapshot {
        generated_at: Some(Utc.with_ymd_and_hms(2026, 6, 7, 12, 0, 0).unwrap()),
        items,
        stale: false,
        error: None,
        review_rules: Default::default(),
        hidden: vec![],
        curation: None,
        unlisted: Default::default(),
    };
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let touched = rig.state.touched_since_poll.clone();
    tracing::subscriber::with_default(subscriber, || {
        rig.source
            .audit_divergence(&Some(targeted), &poll, &touched, &rig.state);
    });
    assert!(
        logs.text().is_empty(),
        "the divergence audit must find nothing; got:\n{}",
        logs.text()
    );
}

#[tokio::test]
async fn a_team_members_approval_arriving_by_relay_removes_the_pr_for_one_graphql_request() {
    relay_review_then_poll(
        "teammate-a",
        &[
            ("carefeed-ci", "Bot", "APPROVED", HEAD),
            ("teammate-a", "User", "APPROVED", HEAD),
        ],
        "reviews-bot-then-member.json",
        false,
    )
    .await;
}

#[tokio::test]
async fn a_bots_approval_arriving_by_relay_leaves_the_pr_listed_for_one_graphql_request() {
    relay_review_then_poll(
        "carefeed-ci[bot]",
        &[("carefeed-ci", "Bot", "APPROVED", HEAD)],
        "reviews-bot-only.json",
        true,
    )
    .await;
}

/// The relay path is only as good as the commit an approval was given on.
#[tokio::test]
async fn a_stale_commit_approval_arriving_by_relay_is_judged_by_the_rulesets_stale_setting() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-dismiss-stale.json"),
        "team-members.json",
    )
    .await;
    assert_eq!(numbers(&rig.fetch().await.items), vec![42]);

    let old = "bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222";
    mount_probe(
        &mut rig,
        probe_body(
            "APPROVED",
            &[
                ("carefeed-ci", "Bot", "APPROVED", HEAD),
                ("teammate-a", "User", "APPROVED", old),
            ],
        ),
    )
    .await;
    rig.apply(&review_submitted("teammate-a", "approved")).await;

    assert_eq!(
        numbers(&rig.items()),
        vec![42],
        "the ruleset dismisses stale approvals, so this one does not count"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-15  A listed PR stays listed until a new verdict replaces it
//
// The queue's rule: when unsure, show the PR. A PR the previous verdict listed
// is never dropped just because this poll could not re-judge it (the per-poll
// cap, the hourly ceiling, a failed read). It stays in the bucket it was in
// and counts as deferred until a new verdict arrives, and then the new verdict
// is final, including "no longer needs review".
// ═════════════════════════════════════════════════════════════════════════════

/// PR 42, held only by the CI bot's approval, listed after one poll.
async fn listed_42() -> Rig {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    let snap = rig.fetch().await;
    assert_eq!(numbers(&snap.items), vec![42], "setup: #42 is listed");
    rig
}

const MEMBER_APPROVED: &str = "reviews-bot-then-member.json";

/// With candidates that were never listed competing for the eight evaluations
/// of a poll, the PR that was listed is judged first: a change to it is
/// noticed at once instead of waiting behind the newcomers.
#[tokio::test]
async fn a_previously_listed_pr_is_re_evaluated_ahead_of_candidates_that_were_never_listed() {
    let mut rig = listed_42().await;
    for n in 100..120 {
        rig.add_approved(REPO, n, "bob", BASE, "reviews-bot-only.json")
            .await;
    }
    // A teammate approves #42 and GitHub touches everything.
    rig.reviews(REPO, 42, MEMBER_APPROVED).await;
    rig.bump().await;
    let reviews_before = rig.requests_to(&reviews_path(REPO, 42)).await;

    let snap = rig.fetch().await;

    assert!(
        deferred_of(&fact(&snap)) > 0,
        "setup: twenty-one candidates cannot all be judged in one poll"
    );
    assert_eq!(
        rig.requests_to(&reviews_path(REPO, 42)).await,
        reviews_before + 1,
        "#42 was among the eight judged"
    );
    assert!(
        !numbers(&snap.items).contains(&42),
        "the teammate's approval cleared it; got {:?}",
        numbers(&snap.items)
    );
}

/// Ten listed PRs, a cap of eight evaluations a poll, and all ten change: the
/// two the cap could not reach keep their listing (and their bucket) until the
/// next poll judges them.
#[tokio::test]
async fn a_listed_pr_the_per_poll_cap_leaves_unjudged_stays_listed_until_a_verdict_replaces_it() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    for n in 43..52 {
        rig.add_approved(REPO, n, "alice", BASE, "reviews-bot-only.json")
            .await;
    }
    let mut snap = rig.fetch().await;
    for _ in 0..3 {
        if deferred_of(&fact(&snap)) == 0 {
            break;
        }
        snap = rig.fetch().await;
    }
    assert_eq!(
        sorted_numbers(&snap.items),
        (42..52).collect::<Vec<u64>>(),
        "setup: all ten are listed"
    );
    assert_eq!(deferred_of(&fact(&snap)), 0, "setup: nothing outstanding");

    // A teammate approves every one of them; GitHub touches all ten.
    for n in 42..52 {
        rig.reviews(REPO, n, MEMBER_APPROVED).await;
    }
    rig.bump().await;
    let snap = rig.fetch().await;

    assert_eq!(
        snap.items.len(),
        2,
        "eight were judged and cleared; the other two keep their last verdict; got {:?}",
        numbers(&snap.items)
    );
    for item in &snap.items {
        assert_eq!(item.bucket, "needs_review", "#{}", item.number);
    }
    assert_eq!(
        deferred_of(&fact(&snap)),
        2,
        "the two are counted as deferred"
    );

    let snap = rig.fetch().await;
    assert!(
        snap.items.is_empty(),
        "the next poll judges the last two, and the verdict is final; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(deferred_of(&fact(&snap)), 0);
}

/// Poll with every approved PR touched each time until the rule path runs out
/// of its hourly budget. Seven spare PRs a teammate already cleared keep the
/// evaluations (and so the spending) coming.
async fn ceiling_world() -> Rig {
    let mut rig = listed_42().await;
    for n in 100..107 {
        rig.add_approved(REPO, n, "bob", BASE, MEMBER_APPROVED)
            .await;
    }
    rig
}

async fn poll_until_the_rule_path_is_out_of_budget(rig: &mut Rig) -> PrQueueSnapshot {
    for _ in 0..80 {
        rig.bump().await;
        let snap = rig.fetch().await;
        if fact(&snap)["budget_paused"] == true {
            return snap;
        }
    }
    panic!("the hourly ceiling was never reached in eighty polls");
}

#[tokio::test]
async fn a_listed_pr_stays_listed_while_the_hourly_ceiling_stops_reads_and_is_judged_once_the_window_rolls(
) {
    let mut rig = ceiling_world().await;
    let snap = poll_until_the_rule_path_is_out_of_budget(&mut rig).await;
    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "#42 stayed listed all the way to the ceiling"
    );

    // A teammate approves #42. The rule path cannot look: no budget.
    rig.reviews(REPO, 42, MEMBER_APPROVED).await;
    rig.bump().await;
    let mark = rig.counts().await;
    let snap = rig.fetch().await;

    let d = rig.counts().await.since(mark);
    assert_eq!(
        (d.pulls, d.reviews, d.rules, d.members, d.org, d.ci),
        (0, 0, 0, 0, 0, 0),
        "no rule-path read at the ceiling"
    );
    assert_eq!(numbers(&snap.items), vec![42], "unsure, so it stays");
    assert_eq!(bucket_of(&snap.items, 42), Some("needs_review"));
    let f = fact(&snap);
    assert!(deferred_of(&f) >= 1, "{f}");
    assert_eq!(f["budget_paused"], true, "{f}");

    // The window rolls; nothing else needs to change for #42 to be judged.
    rig.age(HOUR + 1);
    let snap = rig.fetch().await;
    assert!(
        snap.items.is_empty(),
        "with budget again, the teammate's approval clears it; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(fact(&snap)["budget_paused"], false);
}

/// A read that fails gives no verdict. The listed PR keeps its listing, and the
/// poll that can read again settles it.
#[tokio::test]
async fn a_listed_pr_whose_re_evaluation_hits_a_failed_read_stays_listed_until_the_read_works() {
    for endpoint in ["/reviews", "/pulls/42"] {
        let mut rig = listed_42().await;

        // A teammate approves #42, but GitHub cannot say so right now.
        rig.reviews(REPO, 42, MEMBER_APPROVED).await;
        match endpoint {
            "/reviews" => rig.reviews_fail(REPO, 42).await,
            _ => rig.pr_detail_fail(REPO, 42).await,
        }
        rig.bump().await;
        let snap = rig.fetch().await;

        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{endpoint}: unsure, so it stays"
        );
        assert_eq!(
            bucket_of(&snap.items, 42),
            Some("needs_review"),
            "{endpoint}: in the bucket it was in"
        );
        assert_eq!(
            deferred_of(&fact(&snap)),
            1,
            "{endpoint}: counted as deferred"
        );

        // The read works again (after its back-off); no further activity needed.
        match endpoint {
            "/reviews" => rig.reviews(REPO, 42, MEMBER_APPROVED).await,
            _ => rig.pr_detail(REPO, 42, BASE, HEAD).await,
        }
        rig.age(FIVE_MIN + 1);
        let snap = rig.fetch().await;

        assert!(
            snap.items.is_empty(),
            "{endpoint}: the new verdict is final; got {:?}",
            numbers(&snap.items)
        );
        assert_eq!(deferred_of(&fact(&snap)), 0, "{endpoint}");
    }
}

#[tokio::test]
async fn a_listed_dependabot_pr_with_an_unsettled_re_evaluation_stays_in_the_dependabot_bucket() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.approved[0].author = "dependabot[bot]".to_owned();
    rig.publish_approved().await;
    let snap = rig.fetch().await;
    assert_eq!(bucket_of(&snap.items, 42), Some("dependabot"), "setup");

    rig.reviews_fail(REPO, 42).await;
    rig.bump().await;
    let snap = rig.fetch().await;

    assert_eq!(bucket_of(&snap.items, 42), Some("dependabot"));
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-16  A verdict is good for as long as the sources it came from are
// ═════════════════════════════════════════════════════════════════════════════

/// #42 (listed: only the bot approved) and #43 (a teammate approved: not the
/// operator's) judged once, with the sources read once.
async fn two_verdicts_world() -> Rig {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.add_approved(REPO, 43, "bob", BASE, MEMBER_APPROVED)
        .await;
    let snap = rig.fetch().await;
    assert_eq!(numbers(&snap.items), vec![42], "setup");
    assert_eq!(rig.counts().await.rules, 1, "setup: rules read once");
    rig
}

/// Nothing about a PR changed, yet the answer changes: its repo's rules gained
/// a team requirement an hour ago and the next poll notices.
#[tokio::test]
async fn a_pr_judged_for_a_repo_without_a_team_rule_is_judged_again_when_the_rules_gain_one() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-no-team-rule.json"),
        "team-members.json",
    )
    .await;
    assert!(rig.fetch().await.items.is_empty(), "setup: no team rule");

    rig.rules_with_etag(REPO, BASE, "rules-team-rule.json", "\"rules-v2\"")
        .await;
    rig.age(HOUR + 1);
    let mark = rig.counts().await;
    let snap = rig.fetch().await;

    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "the rules now want the operator's team, with no activity on the PR"
    );
    assert_eq!(rig.counts().await.since(mark).rules, 1, "one rules read");
    let rules_reqs = rig.requests_of(Kind::Rules).await;
    assert_eq!(
        header_of(rules_reqs.last().unwrap(), "if-none-match").as_deref(),
        Some(RULES_ETAG),
        "and it was conditional"
    );
}

/// The operator was not on the team; a day later membership is read again and
/// they are. Verdicts hold until then, however many polls pass.
#[tokio::test]
async fn a_pr_the_operator_could_not_review_is_judged_again_when_membership_is_re_read_a_day_later()
{
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members-without-operator.json",
    )
    .await;
    assert!(rig.fetch().await.items.is_empty(), "setup: not on the team");

    rig.members_with_etag(TEAM_ID, "team-members.json", "\"members-v2\"")
        .await;
    // A day of hourly polls, no activity on the PR anywhere.
    for hour in 1..=24 {
        rig.age(HOUR);
        let snap = rig.fetch().await;
        if hour < 24 {
            assert!(
                snap.items.is_empty(),
                "hour {hour}: membership is good for a day; got {:?}",
                numbers(&snap.items)
            );
        } else {
            assert_eq!(
                numbers(&snap.items),
                vec![42],
                "a day on, the operator is on the team"
            );
        }
    }
}

/// The hourly check of the rules finds them unchanged: one conditional read,
/// and every verdict (listed or not) stands without a single read for a PR.
#[tokio::test]
async fn an_hour_on_a_not_modified_answer_for_the_rules_costs_one_conditional_read_and_no_pr_reads()
{
    let mut rig = two_verdicts_world().await;
    let mark = rig.counts().await;

    rig.age(HOUR + 1);
    let snap = rig.fetch().await;

    let d = rig.counts().await.since(mark);
    assert_eq!(
        d.rules, 1,
        "one conditional rules read for the repo and branch"
    );
    assert_eq!(
        (d.pulls, d.reviews, d.members, d.org, d.ci),
        (0, 0, 0, 0, 0),
        "304 keeps every verdict valid and causes no further request"
    );
    let rules_reqs = rig.requests_of(Kind::Rules).await;
    assert_eq!(
        header_of(rules_reqs.last().unwrap(), "if-none-match").as_deref(),
        Some(RULES_ETAG)
    );
    assert_eq!(numbers(&snap.items), vec![42]);
    assert_eq!(fact(&snap), healthy_fact());
}

/// The same across a day of hourly polls: rules once an hour, membership once
/// at the day mark, and a PR is never read for it.
#[tokio::test]
async fn a_day_of_not_modified_answers_costs_hourly_rules_reads_and_one_membership_read_and_no_pr_reads(
) {
    let mut rig = two_verdicts_world().await;

    for hour in 1..=24 {
        let mark = rig.counts().await;
        rig.age(HOUR);
        let snap = rig.fetch().await;

        let d = rig.counts().await.since(mark);
        assert_eq!(d.rules, 1, "hour {hour}: one conditional rules read");
        assert_eq!(
            d.members,
            usize::from(hour == 24),
            "hour {hour}: membership is read once, at the day mark"
        );
        assert_eq!(
            (d.pulls, d.reviews, d.org, d.ci),
            (0, 0, 0, 0),
            "hour {hour}: no read for any PR"
        );
        assert_eq!(numbers(&snap.items), vec![42], "hour {hour}");
        if hour == 24 {
            let members_reqs = rig.requests_of(Kind::Members).await;
            assert_eq!(
                header_of(members_reqs.last().unwrap(), "if-none-match").as_deref(),
                Some(MEMBERS_ETAG),
                "the day-mark read is conditional"
            );
        }
    }
    assert_eq!(fact(&rig.fetch().await), healthy_fact());
}

/// A manual refresh asks for the sources to be checked again (rules at most
/// every five minutes), and a PR whose answer changes is re-judged without
/// anyone having touched it.
#[tokio::test]
async fn a_manual_refresh_re_judges_prs_when_the_rules_changed_without_any_activity_on_them() {
    let mut rig = warm_world().await;

    rig.rules_with_etag(REPO, BASE, "rules-no-team-rule.json", "\"rules-v2\"")
        .await;
    rig.age(FIVE_MIN + 1);
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    let mark = rig.counts().await;
    let snap = rig.fetch().await;

    assert_eq!(rig.counts().await.since(mark).rules, 1);
    assert!(
        snap.items.is_empty(),
        "the team requirement is gone; got {:?}",
        numbers(&snap.items)
    );
}

#[tokio::test]
async fn a_manual_refresh_that_finds_the_rules_unchanged_reads_no_pr() {
    let mut rig = two_verdicts_world().await;

    rig.age(FIVE_MIN + 1);
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    let mark = rig.counts().await;
    let snap = rig.fetch().await;

    let d = rig.counts().await.since(mark);
    assert_eq!(d.rules, 1, "one conditional read");
    assert_eq!(
        (d.pulls, d.reviews, d.members, d.org, d.ci),
        (0, 0, 0, 0, 0),
        "unchanged sources invalidate nothing"
    );
    let rules_reqs = rig.requests_of(Kind::Rules).await;
    assert_eq!(
        header_of(rules_reqs.last().unwrap(), "if-none-match").as_deref(),
        Some(RULES_ETAG)
    );
    assert_eq!(numbers(&snap.items), vec![42]);
}

#[tokio::test]
async fn a_manual_refresh_re_judges_prs_when_membership_more_than_an_hour_old_has_changed() {
    let mut rig = warm_world().await;

    // The operator has left the team.
    rig.members_with_etag(
        TEAM_ID,
        "team-members-without-operator.json",
        "\"members-v2\"",
    )
    .await;
    rig.age(HOUR + 1);
    rig.caches.review_rules.note_manual_refresh(unix_now_secs());
    let mark = rig.counts().await;
    let snap = rig.fetch().await;

    assert_eq!(rig.counts().await.since(mark).members, 1);
    assert!(
        snap.items.is_empty(),
        "no longer on the team; got {:?}",
        numbers(&snap.items)
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-17  A failed read is not a verdict
//
// A read that fails must never be answered from the last body GitHub gave: that
// body describes the PR as it was, and judging it as if it were current can hide
// a PR that needs review.
// ═════════════════════════════════════════════════════════════════════════════

/// #42 was judged once on a teammate's approval (not the operator's). The
/// approval is then dismissed and GitHub shows the PR as touched, but /reviews
/// is failing: the old approved body must not be judged as today's.
#[tokio::test]
async fn a_failed_reviews_read_does_not_let_the_old_reviews_hide_a_pr_and_the_pr_is_retried() {
    let mut rig = Rig::world(
        MEMBER_APPROVED,
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    assert!(
        rig.fetch().await.items.is_empty(),
        "setup: judged, not listed"
    );

    rig.reviews(REPO, 42, "reviews-member-dismissed.json").await;
    rig.reviews_fail(REPO, 42).await;
    rig.bump().await;
    rig.fetch().await;

    // /reviews recovers and shows the dismissal. The PR has not changed since
    // the failed poll, so only a retry (not new activity) can list it.
    rig.reviews(REPO, 42, "reviews-member-dismissed.json").await;
    rig.age(FIVE_MIN + 1);
    let snap = rig.fetch().await;

    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "the dismissal is seen once the read works: the failure was not cached as 'not listed'"
    );
}

/// The same for the PR detail: #42 was judged against `develop`, which has no
/// team rule. It is retargeted to `main` (which has one), GitHub shows it as
/// touched, and /pulls/42 fails: the old body that says `develop` must not decide.
#[tokio::test]
async fn a_failed_pr_detail_read_does_not_let_the_old_detail_hide_a_pr_and_the_pr_is_retried() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.rules(REPO, "develop", "rules-no-team-rule.json").await;
    rig.pr_detail(REPO, 42, "develop", HEAD).await;
    assert!(
        rig.fetch().await.items.is_empty(),
        "setup: develop has no team rule"
    );

    rig.pr_detail(REPO, 42, BASE, HEAD).await;
    rig.pr_detail_fail(REPO, 42).await;
    rig.bump().await;
    rig.fetch().await;

    rig.pr_detail(REPO, 42, BASE, HEAD).await;
    rig.age(FIVE_MIN + 1);
    let snap = rig.fetch().await;

    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "the PR targets main now; the failure was not cached as 'not listed'"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-18  The approved search: newest first, a second page at most, truncation
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_approved_search_asks_for_the_most_recently_updated_first_a_hundred_to_a_page() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.fetch().await;

    let reqs = rig.approved_search_requests().await;
    assert!(!reqs.is_empty());
    for r in &reqs {
        assert_eq!(query_of(r, "sort").as_deref(), Some("updated"));
        assert_eq!(query_of(r, "order").as_deref(), Some("desc"));
        assert_eq!(query_of(r, "per_page").as_deref(), Some("100"));
    }
}

/// 101 results: page one is full and the search says there is one more. The
/// second page is read in the same poll, everything is considered, and nothing
/// is truncated.
#[tokio::test]
async fn a_search_one_result_over_a_page_reads_the_second_page_and_misses_nothing() {
    let mut rig = crowded_world(101, 101).await;

    let snap = rig.fetch().await;

    let reqs = rig.approved_search_requests().await;
    assert_eq!(reqs.len(), 2, "page one, and exactly one more page");
    assert_eq!(
        reqs.iter()
            .filter(|r| page_of(r).as_deref() == Some("2"))
            .count(),
        1,
        "the second request asks for page 2"
    );
    for r in &reqs {
        assert_eq!(query_of(r, "per_page").as_deref(), Some("100"));
    }
    let f = fact(&snap);
    assert_eq!(f["truncated"], false, "{f}");
    let evaluated = rig.distinct_prs_read().await as u64;
    assert!(
        deferred_of(&f) + evaluated >= 101 && deferred_of(&f) <= 101,
        "all 101 are either judged or deferred, none ignored: {f}, judged {evaluated}"
    );

    // The backlog drains, and the PR that was only on page two is listed too.
    let mut snap = snap;
    for _ in 0..20 {
        if deferred_of(&fact(&snap)) == 0 {
            break;
        }
        snap = rig.fetch().await;
    }
    assert_eq!(deferred_of(&fact(&snap)), 0, "the backlog drained");
    assert_eq!(snap.items.len(), 101);
    assert!(
        numbers(&snap.items).contains(&1100),
        "the page-two PR is judged like the others"
    );

    // And a quiet poll costs nothing on the core API: both pages answer 304.
    let before = rig.approved_search_requests().await.len();
    let mark = rig.counts().await;
    let snap = rig.fetch().await;
    let reqs = rig.approved_search_requests().await;
    let new = &reqs[before..];
    assert_eq!(new.len(), 2, "still two pages");
    let etags: Vec<Option<String>> = new.iter().map(|r| header_of(r, "if-none-match")).collect();
    assert!(
        etags.iter().all(Option::is_some) && etags[0] != etags[1],
        "each page is a conditional read with its own ETag: {etags:?}"
    );
    let d = rig.counts().await.since(mark);
    assert_eq!(
        (d.pulls, d.reviews, d.rules, d.members, d.org, d.ci),
        (0, 0, 0, 0, 0, 0)
    );
    assert_eq!(snap.items.len(), 101);
    assert_eq!(fact(&snap)["truncated"], false);
}

/// 250 results, 200 readable: the fact says so, and there is never a third page.
#[tokio::test]
async fn a_search_with_more_results_than_two_pages_is_marked_truncated_and_never_reads_a_third_page(
) {
    let mut rig = crowded_world(200, 250).await;

    let snap = rig.fetch().await;

    let f = fact(&snap);
    assert_eq!(f["truncated"], true, "{f}");
    let evaluated = rig.distinct_prs_read().await as u64;
    assert!(
        deferred_of(&f) + evaluated >= 200 && deferred_of(&f) <= 200,
        "the 200 that were read are considered, no more: {f}, judged {evaluated}"
    );

    // A quiet poll: still truncated (the 304s carry no count), still two
    // pages, and no more reads.
    let before = rig.approved_search_requests().await.len();
    let snap = rig.fetch().await;
    assert_eq!(fact(&snap)["truncated"], true, "{}", fact(&snap));
    assert_eq!(rig.approved_search_requests().await.len() - before, 2);

    let reqs = rig.approved_search_requests().await;
    assert_eq!(reqs.len(), 4, "two pages a poll, two polls");
    for r in &reqs {
        let page = page_of(r);
        assert!(
            matches!(page.as_deref(), None | Some("1") | Some("2")),
            "no page beyond the second: {page:?}"
        );
    }
    assert_eq!(
        reqs.iter()
            .filter(|r| page_of(r).as_deref() == Some("2"))
            .count(),
        2,
        "exactly one extra page per poll"
    );
}

#[tokio::test]
async fn no_second_page_is_read_when_the_search_returned_everything_it_reported() {
    // No `total_count` at all: the page's own length is the count.
    let mut plain = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    let snap = plain.fetch().await;
    assert_eq!(fact(&snap)["truncated"], false);
    let reqs = plain.approved_search_requests().await;
    assert_eq!(reqs.len(), 1, "no total_count, one request");

    // A page exactly full, and the search reports exactly that many.
    let mut full = crowded_world(100, 100).await;
    let snap = full.fetch().await;
    assert_eq!(fact(&snap)["truncated"], false);
    let reqs = full.approved_search_requests().await;
    assert_eq!(reqs.len(), 1, "a full page with nothing more reported");
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-19  Each source reports its own last failure
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_failing_reviews_read_is_reported_under_reviews_and_clears_when_it_works() {
    let mut rig = listed_42().await;

    rig.reviews_fail(REPO, 42).await;
    rig.bump().await;
    let snap = rig.fetch().await;
    let f = fact(&snap);
    assert_eq!(
        f["last_failure"],
        json!({"rules": null, "membership": null, "reviews": "server", "search": null}),
        "only the reviews source failed: {f}"
    );

    rig.reviews(REPO, 42, "reviews-bot-only.json").await;
    rig.age(FIVE_MIN + 1);
    let snap = rig.fetch().await;
    assert_eq!(fact(&snap), healthy_fact(), "its next success clears it");
}

#[tokio::test]
async fn a_failing_approved_search_is_reported_under_search_whatever_the_rules_say() {
    for status in [500u16, 404] {
        let want = if status == 500 { "server" } else { "not_found" };
        let mut rig = listed_42().await;
        rig.search_status(Q_APPROVED, status).await;
        let snap = rig.fetch().await;

        let f = fact(&snap);
        assert_eq!(f["approved_search"], "failed", "{status}: {f}");
        assert_eq!(
            f["last_failure"],
            json!({"rules": null, "membership": null, "reviews": null, "search": want}),
            "{status}: {f}"
        );

        rig.bump().await;
        let snap = rig.fetch().await;
        assert_eq!(
            fact(&snap),
            healthy_fact(),
            "{status}: the search recovered"
        );
    }
}

#[tokio::test]
async fn the_sources_report_their_failures_independently_of_each_other() {
    // Rules unreadable (the fallback lists #42) while the search then fails too.
    let mut rig = rules_failing(&forbidden(), "reviews-bot-only.json").await;
    rig.fetch().await;
    rig.search_status(Q_APPROVED, 500).await;
    let snap = rig.fetch().await;

    let f = fact(&snap);
    assert_eq!(
        f["last_failure"],
        json!({"rules": "forbidden", "membership": null, "reviews": null, "search": "server"}),
        "{f}"
    );

    // The search recovers; the rules are still unreadable.
    rig.bump().await;
    let snap = rig.fetch().await;
    let f = fact(&snap);
    assert_eq!(
        f["last_failure"],
        json!({"rules": "forbidden", "membership": null, "reviews": null, "search": null}),
        "{f}"
    );
    assert_eq!(f["state"], "degraded", "{f}");
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-14  What the rule path says about itself, and what it must not say
// ═════════════════════════════════════════════════════════════════════════════

/// Every event and span the process emits, with its target.
#[derive(Clone, Default)]
struct EventLog(Arc<Mutex<Vec<(String, String)>>>);

struct FieldText(String);

impl tracing::field::Visit for FieldText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        let _ = write!(self.0, " {}={:?}", field.name(), value);
    }
}

struct Capture(EventLog);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut text = FieldText(String::new());
        event.record(&mut text);
        self.0
             .0
            .lock()
            .unwrap()
            .push((event.metadata().target().to_owned(), text.0));
    }

    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut text = FieldText(String::new());
        attrs.record(&mut text);
        self.0
             .0
            .lock()
            .unwrap()
            .push((attrs.metadata().target().to_owned(), text.0));
    }
}

fn capture_logs() -> (EventLog, tracing::subscriber::DefaultGuard) {
    let log = EventLog::default();
    let subscriber = tracing_subscriber::registry().with(Capture(log.clone()));
    (log, tracing::subscriber::set_default(subscriber))
}

/// What the rule-path module logged, as text (the target itself excluded).
fn rule_path_logs(log: &EventLog) -> Vec<String> {
    log.0
        .lock()
        .unwrap()
        .iter()
        .filter(|(target, _)| target.starts_with(RULE_PATH_LOG_TARGET))
        .map(|(_, text)| text.clone())
        .collect()
}

/// Logs may carry ids, counts and enums. Nothing a person chose to call
/// something: no login, no team or org or repo name, no URL, no body.
fn assert_private(lines: &[String], scenario: &str) {
    const FORBIDDEN: [&str; 17] = [
        "operator-me",
        "teammate-a",
        "teammate-b",
        "teammate-c",
        "outsider-x",
        "carefeed-ci",
        "dependabot",
        "alice",
        "Carefeed",
        "carefeed",
        "payments",
        "127.0.0.1",
        "http://",
        "https://",
        "/repos/",
        "/orgs/",
        "/organizations/",
    ];
    for line in lines {
        for needle in FORBIDDEN {
            assert!(
                !line.contains(needle),
                "{scenario}: a rule-path log line leaks {needle:?}:\n{line}"
            );
        }
    }
}

#[tokio::test]
async fn rule_path_logs_carry_only_ids_counts_and_enums() {
    let (log, _guard) = capture_logs();

    // A healthy poll that lists a PR.
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.fetch().await;
    assert_private(&rule_path_logs(&log), "RR-1 poll");

    // Unreadable rules, a retry, unreadable membership.
    let mut rig = rules_failing(&forbidden(), "reviews-bot-only.json").await;
    rig.fetch().await;
    rig.age(FIVE_MIN + 1);
    rig.bump().await;
    rig.fetch().await;

    let mut rig2 = Rig::world(
        "reviews-bot-then-outsider.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig2.respond(members_path(TEAM_ID), 500, &[], r#"{"message":"boom"}"#)
        .await;
    rig2.fetch().await;

    let lines = rule_path_logs(&log);
    assert!(
        !lines.is_empty(),
        "an unreadable ruleset must leave a trace in the log"
    );
    assert_private(&lines, "RR-6 failures");

    // A candidate's own reads failing: its /reviews, then its /pulls. These
    // reads name a repo and a PR in their URLs; the log may say which kind of
    // read failed and with what status, and nothing else.
    for status in [500u16, 403, 404] {
        let before = rule_path_logs(&log).len();

        let mut rig = Rig::world(
            "reviews-bot-only.json",
            Some("rules-team-rule.json"),
            "team-members.json",
        )
        .await;
        rig.respond(reviews_path(REPO, 42), status, &[], r#"{"message":"no"}"#)
            .await;
        rig.fetch().await;
        rig.age(FIVE_MIN + 1);
        rig.bump().await;
        rig.fetch().await;

        let mut rig = Rig::world(
            "reviews-bot-only.json",
            Some("rules-team-rule.json"),
            "team-members.json",
        )
        .await;
        rig.respond(pulls_path(REPO, 42), status, &[], r#"{"message":"no"}"#)
            .await;
        rig.fetch().await;
        rig.age(FIVE_MIN + 1);
        rig.bump().await;
        rig.fetch().await;

        let lines = rule_path_logs(&log);
        assert!(
            lines.len() > before,
            "{status}: a failed candidate read must leave a trace in the log"
        );
        assert_private(
            &lines,
            &format!("failed /reviews and /pulls reads, {status}"),
        );
    }
}

#[tokio::test]
async fn the_review_rules_fact_has_exactly_the_documented_keys() {
    let mut rig = rules_failing(&forbidden(), "reviews-bot-only.json").await;
    let degraded = fact(&rig.fetch().await);
    let mut ok_rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    let ok = fact(&ok_rig.fetch().await);

    for (label, f) in [("degraded", degraded), ("ok", ok)] {
        let keys: HashSet<String> = f.as_object().expect("an object").keys().cloned().collect();
        let want: HashSet<String> = FACT_KEYS.iter().map(|k| (*k).to_owned()).collect();
        assert_eq!(keys, want, "{label}: {f}");

        let sources: HashSet<String> = f["last_failure"]
            .as_object()
            .unwrap_or_else(|| panic!("{label}: last_failure is an object per source: {f}"))
            .keys()
            .cloned()
            .collect();
        let want: HashSet<String> = LAST_FAILURE_KEYS.iter().map(|k| (*k).to_owned()).collect();
        assert_eq!(sources, want, "{label}: {f}");
    }

    // Before anything has been checked, it says so.
    let untouched = serde_json::to_value(&PrQueueSnapshot::default().review_rules).unwrap();
    assert_eq!(untouched["state"], "not_checked");
}

fn state_with_queue(snap: PrQueueSnapshot) -> nostromo::mcp::state::McpSharedState {
    use tokio::sync::watch;
    let (_q, perri_queue_rx) = watch::channel(Some(snap));
    let (_p, perri_pr_rx) = watch::channel(nostromo::data::perri_pr::no_prs());
    let (_a, mailbox_rx) = watch::channel(None);
    let (_b, calendar_rx) = watch::channel(None);
    let (_c, todos_rx) = watch::channel(None);
    let (_d, jobs_rx) = watch::channel(vec![]);
    let (_e, status_rx) = watch::channel(None);
    let (_f, limits_rx) = watch::channel(None);
    let (_g, posture_rx) = watch::channel(None);
    nostromo::mcp::state::McpSharedState::new(
        perri_queue_rx,
        perri_pr_rx,
        mailbox_rx,
        calendar_rx,
        todos_rx,
        jobs_rx,
        status_rx,
        limits_rx,
        posture_rx,
    )
}

#[tokio::test]
async fn the_fact_is_exposed_by_perri_get_state_and_the_daemon_diagnostics() {
    let mut rig = rules_failing(&forbidden(), "reviews-bot-only.json").await;
    let snap = rig.fetch().await;
    let want = fact(&snap);
    assert_eq!(want["state"], "degraded");
    let state = state_with_queue(snap);

    let got = nostromo::mcp::tools::perri::get_state(
        &state,
        Some(nostromo::data::perri_current_pr::BUILTIN_PERRI_TAG),
    );
    assert_eq!(got["review_rules"], want, "perri.get_state");

    let diag =
        match nostromo::mcp::tools::dispatch("nostromo.get_daemon_diagnostics", None, &state, None)
            .await
        {
            nostromo::mcp::tools::ToolResult::Ok(content) => {
                serde_json::from_str::<Value>(content[0]["text"].as_str().expect("text content"))
                    .expect("valid JSON body")
            }
            _ => panic!("get_daemon_diagnostics should be a known, allowed tool"),
        };
    assert_eq!(
        diag["perri_queue_review_rules"], want,
        "nostromo.get_daemon_diagnostics"
    );
}

/// The device frame carries items and `queue_unfetched` and nothing about how
/// the queue was derived.
#[tokio::test]
async fn the_device_frame_does_not_carry_the_review_rules_fact() {
    let mut rig = rules_failing(&forbidden(), "reviews-bot-only.json").await;
    let snap = rig.fetch().await;
    assert_eq!(fact(&snap)["state"], "degraded");

    let frame =
        nostromo::ipc::perri_state::build_perri_state("f-00000000", Some(&snap), None, None);
    let wire = serde_json::to_string(&frame).unwrap();

    assert!(
        !wire.contains("review_rules"),
        "the frame must not grow the fact: {wire}"
    );
}

/// A candidate whose own read failed is not read again until its back-off has
/// passed, so a persistently failing endpoint cannot eat the hourly budget.
#[tokio::test]
async fn a_candidate_whose_read_failed_is_not_read_again_inside_its_backoff() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    rig.reviews_fail(REPO, 42).await;
    let reviews = format!("/repos/{REPO}/pulls/42/reviews");

    rig.fetch().await;
    assert_eq!(rig.requests_to(&reviews).await, 1, "the first attempt");
    rig.fetch().await;
    rig.fetch().await;
    assert_eq!(
        rig.requests_to(&reviews).await,
        1,
        "no retry inside the back-off"
    );

    rig.age(FIVE_MIN + 1);
    rig.fetch().await;
    assert_eq!(rig.requests_to(&reviews).await, 2, "retried after it");
}

/// A members ETag covers page 1 only, so a team of a full page (it may span
/// more) is re-read without `If-None-Match` at the day mark.
#[tokio::test]
async fn a_team_of_a_full_page_is_re_read_unconditionally_at_the_day_mark() {
    let mut rig = Rig::world(
        "reviews-bot-only.json",
        Some("rules-team-rule.json"),
        "team-members.json",
    )
    .await;
    let mut members = vec![json!({"login": ME})];
    members.extend((1..100).map(|i| json!({"login": format!("member-{i}")})));
    rig.conditional(
        members_path(TEAM_ID),
        Value::Array(members).to_string(),
        MEMBERS_ETAG,
    )
    .await;
    assert_eq!(numbers(&rig.fetch().await.items), vec![42], "setup");

    for _ in 0..24 {
        rig.age(HOUR);
        rig.fetch().await;
    }

    let reqs = rig.requests_of(Kind::Members).await;
    assert_eq!(reqs.len(), 2, "first read, then one at the day mark");
    assert_eq!(
        header_of(reqs.last().unwrap(), "if-none-match"),
        None,
        "a team that may span pages is never trusted to a page-1 ETag"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-17  A source that goes bad keeps serving what it last said, for a while
// ═════════════════════════════════════════════════════════════════════════════
//
// A rules or membership read that worked once and then fails is not the same as
// one that never worked. The last good answer keeps being used (and the failure
// is reported, and retried under the back-off) until it is a day (rules) or a
// week (members) old. Only then does the source count as unreadable and the
// fallback take over, and even then the fallback may add a PR but never takes
// one off the list.

/// A poll `secs` later in which GitHub says the approved PRs were touched.
async fn poll_after(rig: &mut Rig, secs: u64) -> PrQueueSnapshot {
    rig.age(secs);
    rig.bump().await;
    rig.fetch().await
}

/// What `last_failure` says for the two sources a refresh can fail.
fn last_failures_of(f: &Value) -> (Value, Value) {
    (
        f["last_failure"]["rules"].clone(),
        f["last_failure"]["membership"].clone(),
    )
}

#[tokio::test]
async fn a_failed_rules_refresh_keeps_the_pr_listed_and_is_retried_once_after_the_backoff() {
    for f in [server_error(), unparseable(), forbidden(), not_found()] {
        // #42 is listed only because the cached rules count the outsider's
        // approval for nothing; the fallback would trust it and clear the PR.
        let mut rig = warm_world().await;
        let mark = rig.counts().await;

        rig.rules_fail(REPO, BASE, &f).await;
        let snap = poll_after(&mut rig, HOUR + 1).await;
        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: listed after a failed refresh",
            f.label
        );
        let fa = fact(&snap);
        assert_eq!(
            fa["state"], "ok",
            "{}: stale is not degraded: {fa}",
            f.label
        );
        assert_eq!(fa["rules_unreadable"], 0, "{}: {fa}", f.label);
        assert_eq!(fa["teams_unreadable"], 0, "{}: {fa}", f.label);
        assert_eq!(deferred_of(&fa), 0, "{}: {fa}", f.label);
        assert_eq!(
            last_failures_of(&fa),
            (json!(f.last_failure), Value::Null),
            "{}: the failure is reported while it lasts",
            f.label
        );
        assert_eq!(rig.counts().await.since(mark).rules, 1, "{}", f.label);

        // Inside the back-off the PR changes again: judged again, still listed,
        // and the rules are not asked for.
        let snap = poll_after(&mut rig, 60).await;
        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: inside back-off",
            f.label
        );
        assert_eq!(fact(&snap)["state"], "ok", "{}", f.label);
        assert_eq!(
            last_failures_of(&fact(&snap)).0,
            json!(f.last_failure),
            "{}: still reported",
            f.label
        );
        assert_eq!(
            rig.counts().await.since(mark).rules,
            1,
            "{}: no rules request inside the back-off",
            f.label
        );

        // GitHub is back. One retry once the back-off has passed.
        rig.rules(REPO, BASE, "rules-team-rule.json").await;
        let snap = poll_after(&mut rig, FIVE_MIN).await;
        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: after recovery",
            f.label
        );
        assert_eq!(
            fact(&snap),
            healthy_fact(),
            "{}: the failure clears once a read works",
            f.label
        );
        assert_eq!(
            rig.counts().await.since(mark).rules,
            2,
            "{}: exactly one retry",
            f.label
        );
        let rules_reqs = rig.requests_of(Kind::Rules).await;
        assert_eq!(
            header_of(rules_reqs.last().unwrap(), "if-none-match").as_deref(),
            Some(RULES_ETAG),
            "{}: the retry is still conditional on the last good read",
            f.label
        );

        let snap = poll_after(&mut rig, 60).await;
        assert_eq!(numbers(&snap.items), vec![42], "{}", f.label);
        assert_eq!(rig.counts().await.since(mark).rules, 2, "{}", f.label);
    }
}

#[tokio::test]
async fn a_failed_membership_refresh_keeps_the_pr_listed_and_is_retried_once_after_the_backoff() {
    for f in [server_error(), unparseable(), forbidden(), not_found()] {
        let mut rig = warm_world().await;

        // Half a day on: nothing is due yet but the rules (a 304).
        rig.age(12 * HOUR);
        rig.fetch().await;
        let mark = rig.counts().await;

        // A day since the last read of the team: it is due, and fails.
        rig.respond(members_path(TEAM_ID), f.status, &f.headers, f.body)
            .await;
        let snap = poll_after(&mut rig, 12 * HOUR + 1).await;
        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: listed after a failed refresh",
            f.label
        );
        let fa = fact(&snap);
        assert_eq!(
            fa["state"], "ok",
            "{}: stale is not degraded: {fa}",
            f.label
        );
        assert_eq!(fa["teams_unreadable"], 0, "{}: {fa}", f.label);
        assert_eq!(fa["rules_unreadable"], 0, "{}: {fa}", f.label);
        assert_eq!(deferred_of(&fa), 0, "{}: {fa}", f.label);
        assert_eq!(
            last_failures_of(&fa),
            (Value::Null, json!(f.last_failure)),
            "{}",
            f.label
        );
        let d = rig.counts().await.since(mark);
        assert_eq!((d.members, d.org), (1, 0), "{}", f.label);

        let snap = poll_after(&mut rig, 60).await;
        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: inside back-off",
            f.label
        );
        assert_eq!(
            last_failures_of(&fact(&snap)).1,
            json!(f.last_failure),
            "{}",
            f.label
        );
        assert_eq!(
            rig.counts().await.since(mark).members,
            1,
            "{}: no members request inside the back-off",
            f.label
        );

        rig.members(TEAM_ID, "team-members.json").await;
        let snap = poll_after(&mut rig, FIVE_MIN).await;
        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{}: after recovery",
            f.label
        );
        assert_eq!(fact(&snap), healthy_fact(), "{}", f.label);
        assert_eq!(
            rig.counts().await.since(mark).members,
            2,
            "{}: exactly one retry",
            f.label
        );
        let reqs = rig.requests_of(Kind::Members).await;
        assert_eq!(
            header_of(reqs.last().unwrap(), "if-none-match").as_deref(),
            Some(MEMBERS_ETAG),
            "{}",
            f.label
        );
    }
}

/// A source that was never read has nothing to keep serving: it is unreadable
/// at once, the fact says so, and the fallback judges. The fallback adds a PR
/// that only a bot approved and leaves one a human approved.
#[tokio::test]
async fn a_source_never_read_is_unreadable_at_once_and_the_fallback_can_still_add_a_pr() {
    for source in ["rules", "membership"] {
        let mut rig = if source == "rules" {
            rules_failing(&server_error(), "reviews-bot-only.json").await
        } else {
            let mut rig = Rig::world(
                "reviews-bot-only.json",
                Some("rules-team-rule.json"),
                "team-members.json",
            )
            .await;
            rig.respond(members_path(TEAM_ID), 500, &[], r#"{"message":"boom"}"#)
                .await;
            rig
        };
        rig.add_approved(REPO, 43, "bob", BASE, "reviews-bot-then-outsider.json")
            .await;

        let snap = rig.fetch().await;

        assert_eq!(
            numbers(&snap.items),
            vec![42],
            "{source}: the bot-only PR is added, the human-approved one is not"
        );
        let (rules, teams) = if source == "rules" { (1, 0) } else { (0, 1) };
        assert_degraded(&fact(&snap), rules, teams, source, "server", source);
        assert_eq!(deferred_of(&fact(&snap)), 0, "{source}");
    }
}

// ── The hard limits ───────────────────────────────────────────────────────────

/// #42 is listed by cached rules (an outsider's approval does not count), then
/// the rules refresh fails on every poll across 23 hours, polling every six or
/// so. The entry is still served. A poll at 25 hours is the first past the limit.
async fn rules_failing_for_23_hours() -> Rig {
    let mut rig = warm_world().await;
    rig.rules_fail(REPO, BASE, &server_error()).await;
    for step in [6, 6, 6, 5] {
        rig.age(step * HOUR);
        let snap = rig.fetch().await;
        assert_eq!(numbers(&snap.items), vec![42], "still served under 24h");
        let fa = fact(&snap);
        assert_eq!(fa["state"], "ok", "{fa}");
        assert_eq!(fa["rules_unreadable"], 0, "{fa}");
        assert_eq!(last_failures_of(&fa).0, json!("server"), "{fa}");
    }
    rig
}

/// The same for the team's members: a week less eight hours.
async fn members_failing_for_160_hours() -> Rig {
    let mut rig = warm_world().await;
    rig.respond(members_path(TEAM_ID), 500, &[], r#"{"message":"boom"}"#)
        .await;
    for i in 0..8 {
        rig.age(20 * HOUR);
        let snap = rig.fetch().await;
        assert_eq!(numbers(&snap.items), vec![42], "still served under a week");
        let fa = fact(&snap);
        assert_eq!(fa["state"], "ok", "{fa}");
        assert_eq!(fa["teams_unreadable"], 0, "{fa}");
        if i == 0 {
            // Not due yet: nothing has failed.
            assert_eq!(fa, healthy_fact());
        } else {
            assert_eq!(last_failures_of(&fa).1, json!("server"), "{fa}");
        }
    }
    rig
}

/// Past the limit: #43 (an outsider approved, which the rules would list) and
/// #44 (only the bot approved) arrive and are judged by the fallback.
async fn add_fallback_probes(rig: &mut Rig) {
    rig.add_approved(REPO, 43, "bob", BASE, "reviews-bot-then-outsider.json")
        .await;
    rig.add_approved(REPO, 44, "carol", BASE, "reviews-bot-only.json")
        .await;
}

#[tokio::test]
async fn rules_failing_past_a_day_become_unreadable_and_the_fallback_judges() {
    let mut rig = rules_failing_for_23_hours().await;
    let mark = rig.counts().await;
    add_fallback_probes(&mut rig).await;

    rig.age(2 * HOUR);
    let snap = rig.fetch().await;

    let fa = fact(&snap);
    assert_degraded(&fa, 1, 0, "rules", "server", "past the limit");
    assert_eq!(
        sorted_numbers(&snap.items),
        vec![42, 44],
        "the fallback adds the bot-only PR and does not add the human-approved one"
    );
    assert_eq!(
        rig.counts().await.since(mark).rules,
        1,
        "the refresh was attempted once this poll"
    );
}

#[tokio::test]
async fn membership_failing_past_a_week_becomes_unreadable_and_the_fallback_judges() {
    let mut rig = members_failing_for_160_hours().await;
    let mark = rig.counts().await;
    add_fallback_probes(&mut rig).await;

    rig.age(20 * HOUR);
    let snap = rig.fetch().await;

    let fa = fact(&snap);
    assert_degraded(&fa, 0, 1, "membership", "server", "past the limit");
    assert_eq!(
        sorted_numbers(&snap.items),
        vec![42, 44],
        "the fallback adds the bot-only PR and does not add the human-approved one"
    );
    assert_eq!(
        rig.counts().await.since(mark).members,
        1,
        "the refresh was attempted once this poll"
    );
}

// ── The fallback never takes a PR off the list ────────────────────────────────

/// Rules never readable: the bot-only PR is listed by the fallback. A human
/// outsider then approves it. The fallback would call that cleared, but it is a
/// guess, so the PR stays listed (counted as deferred) until the rules can say.
#[tokio::test]
async fn a_listed_pr_stays_listed_when_only_the_fallback_would_clear_it() {
    let mut rig = rules_failing(&server_error(), "reviews-bot-only.json").await;
    assert_eq!(numbers(&rig.fetch().await.items), vec![42], "setup");

    rig.reviews(REPO, 42, "reviews-bot-then-outsider.json")
        .await;
    rig.bump().await;
    let snap = rig.fetch().await;
    assert_eq!(
        numbers(&snap.items),
        vec![42],
        "kept, not removed by a guess"
    );
    assert_eq!(bucket_of(&snap.items, 42), Some("needs_review"));
    let fa = fact(&snap);
    assert_degraded(&fa, 1, 0, "rules", "server", "fallback");
    assert_eq!(deferred_of(&fa), 1, "counted as unsettled: {fa}");

    let snap = rig.fetch().await;
    assert_eq!(numbers(&snap.items), vec![42], "and on the next poll");

    // The rules come back and a teammate has approved: now it is cleared.
    rig.rules(REPO, BASE, "rules-team-rule.json").await;
    rig.reviews(REPO, 42, MEMBER_APPROVED).await;
    let snap = poll_after(&mut rig, FIVE_MIN + 1).await;
    assert!(
        snap.items.is_empty(),
        "the rules' verdict is final; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(fact(&snap), healthy_fact());
}

/// A bot's approval never clears a PR, and a new PR the fallback lists is added:
/// the fallback is not only a brake.
#[tokio::test]
async fn a_pr_the_fallback_lists_is_added_even_though_it_never_removes_one() {
    let mut rig = rules_failing(&server_error(), "reviews-bot-then-outsider.json").await;
    assert!(rig.fetch().await.items.is_empty(), "setup: not listed");

    rig.reviews(REPO, 42, "reviews-bot-only.json").await;
    rig.bump().await;
    let snap = rig.fetch().await;

    assert_eq!(numbers(&snap.items), vec![42]);
    assert_eq!(deferred_of(&fact(&snap)), 0);
}

#[tokio::test]
async fn a_listed_pr_stays_listed_after_its_rules_expire_and_the_rules_decide_again_once_readable()
{
    let mut rig = rules_failing_for_23_hours().await;
    rig.age(2 * HOUR);

    let snap = rig.fetch().await;
    assert_eq!(numbers(&snap.items), vec![42], "kept past the hard limit");
    let fa = fact(&snap);
    assert_degraded(&fa, 1, 0, "rules", "server", "expired");
    assert_eq!(
        deferred_of(&fa),
        1,
        "re-judged by the fallback, which may not clear it: {fa}"
    );

    // The PR changes: the fallback would clear it, but it may not.
    let snap = poll_after(&mut rig, 60).await;
    assert_eq!(numbers(&snap.items), vec![42], "still listed");
    let fa = fact(&snap);
    assert_degraded(&fa, 1, 0, "rules", "server", "expired, changed");
    assert_eq!(deferred_of(&fa), 1, "{fa}");

    // The rules come back; a teammate approved in the meantime.
    rig.rules(REPO, BASE, "rules-team-rule.json").await;
    rig.reviews(REPO, 42, MEMBER_APPROVED).await;
    let snap = poll_after(&mut rig, HOUR + 1).await;
    assert!(
        snap.items.is_empty(),
        "the rules decide; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(fact(&snap), healthy_fact());
}

#[tokio::test]
async fn a_listed_pr_stays_listed_after_its_membership_expires_and_the_team_decides_again_once_readable(
) {
    let mut rig = members_failing_for_160_hours().await;
    rig.age(20 * HOUR);

    let snap = rig.fetch().await;
    assert_eq!(numbers(&snap.items), vec![42], "kept past the hard limit");
    assert_degraded(&fact(&snap), 0, 1, "membership", "server", "expired");

    let snap = poll_after(&mut rig, 60).await;
    assert_eq!(numbers(&snap.items), vec![42], "still listed");
    let fa = fact(&snap);
    assert_degraded(&fa, 0, 1, "membership", "server", "expired, changed");
    assert_eq!(deferred_of(&fa), 1, "{fa}");

    rig.members(TEAM_ID, "team-members.json").await;
    rig.reviews(REPO, 42, MEMBER_APPROVED).await;
    let snap = poll_after(&mut rig, HOUR + 1).await;
    assert!(
        snap.items.is_empty(),
        "the team decides; got {:?}",
        numbers(&snap.items)
    );
    assert_eq!(fact(&snap), healthy_fact());
}

// ═════════════════════════════════════════════════════════════════════════════
// RR-18  A read that dies mid-body is not remembered as read
// ═════════════════════════════════════════════════════════════════════════════

/// A fake GitHub that can cut a body short, which wiremock cannot. It answers
/// one resource whose current version is `B` (ETag "v2"):
///   1st request: `A` in full, ETag "v1".
///   2nd request: ETag "v2" and a Content-Length it never delivers.
///   after that: 304 to "v2", otherwise `B` in full with ETag "v2".
/// Every request's `If-None-Match` is recorded.
async fn start_truncating_server(
    a: &'static str,
    b: &'static str,
) -> (String, Arc<Mutex<Vec<Option<String>>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/repos/Carefeed/payments/pulls/42",
        listener.local_addr().unwrap()
    );
    let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let head = String::from_utf8_lossy(&buf).to_lowercase();
            let inm = head
                .lines()
                .find_map(|l| l.strip_prefix("if-none-match:"))
                .map(|v| v.trim().to_owned());
            let n = {
                let mut seen = log.lock().unwrap();
                seen.push(inm.clone());
                seen.len() - 1
            };
            let full = |body: &str, etag: &str| {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: {etag}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let reply = match (n, inm.as_deref()) {
                (0, _) => full(a, "\"v1\""),
                (1, _) => "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"v2\"\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n[{\"id\"".to_owned(),
                (_, Some("\"v2\"")) => {
                    "HTTP/1.1 304 Not Modified\r\nETag: \"v2\"\r\nConnection: close\r\n\r\n"
                        .to_owned()
                }
                _ => full(b, "\"v2\""),
            };
            let _ = sock.write_all(reply.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (url, seen)
}

/// An ETag whose body never arrived must not be sent back: GitHub would answer
/// 304 and the previous body would be judged as the current one.
#[tokio::test]
async fn a_body_cut_short_does_not_let_a_later_not_modified_serve_the_previous_body() {
    const A: &str = r#"[{"id":1}]"#;
    const B: &str = r#"[{"id":2}]"#;
    let (url, seen) = start_truncating_server(A, B).await;

    let dir = tempfile::tempdir().unwrap();
    let hosts_path = dir.path().join("hosts.yml");
    std::fs::write(
        &hosts_path,
        "github.com:\n  oauth_token: test-token\n  user: tester\n  git_protocol: https\n",
    )
    .unwrap();
    std::env::remove_var("GITHUB_TOKEN");
    let client = GithubClient::new(Some(&hosts_path)).unwrap();
    let etags = Arc::default();
    let bodies = Arc::default();
    let get = || current_get(&client, &url, "pulls", &etags, &bodies);

    assert_eq!(get().await, Ok(A.to_owned()), "setup: a full read");
    assert!(
        get().await.is_err(),
        "a body cut short is a failed read, not an answer"
    );

    assert_eq!(
        get().await,
        Ok(B.to_owned()),
        "the next read gets the current body, not the previous one"
    );
    assert_eq!(
        seen.lock().unwrap()[2].as_deref(),
        Some("\"v1\""),
        "the ETag of the body that never arrived was not remembered"
    );

    assert_eq!(
        get().await,
        Ok(B.to_owned()),
        "and a complete read does remember its ETag"
    );
    assert_eq!(seen.lock().unwrap()[3].as_deref(), Some("\"v2\""));
}
