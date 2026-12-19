//! The curated queue end to end: a fake GitHub, one full poll, the groups.
//!
//! The world is `tests/fixtures/perri_curation/queue_2026_12_15.json`, a
//! synthetic 13-PR queue under a placeholder repository: two PRs that need the
//! operator (A, B), five waiting on their authors (W1-W5), five dependabot PRs
//! held by rule (H1-H5) and one dependabot PR with failing checks (R1).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use nostromo::config::Config;
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_curation::revision::RevisionTracker;
use nostromo::data::perri_curation::{
    AlsoReviewed, Ecosystem, QueueCounts, QueueGroup, QueueReason, UpdateType,
};
use nostromo::data::perri_queue::{PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{
    PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE, MAX_ACTIVITY_READS_PER_POLL,
};
use nostromo::data::perri_suppress::SuppressStore;

const ME: &str = "operator";
const FIXTURE: &str = include_str!("fixtures/perri_curation/queue_2026_12_15.json");
const REPO: &str = "example-org/app";
const LATER: &str = "2026-12-15T12:00:00Z";
const AFTER_REVIEW: &str = "2026-12-14T20:00:00Z";

// ── The world ────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct World {
    prs: Vec<Value>,
    /// Every GraphQL read fails.
    no_facts: bool,
    /// The GraphQL read of these PR numbers fails.
    failing_reads: Vec<u64>,
    /// The reviews read (`/pulls/{n}/reviews`) of these PR numbers fails.
    failing_reviews: Vec<u64>,
}

impl World {
    fn load() -> Self {
        let v: Value = serde_json::from_str(FIXTURE).unwrap();
        World {
            prs: v["prs"].as_array().unwrap().clone(),
            no_facts: false,
            failing_reads: Vec::new(),
            failing_reviews: Vec::new(),
        }
    }

    fn pr(&mut self, id: &str) -> &mut Value {
        self.prs
            .iter_mut()
            .find(|p| p["id"] == id)
            .unwrap_or_else(|| panic!("no PR {id}"))
    }

    fn id_of(&self, number: u64) -> String {
        self.prs.iter().find(|p| p["number"] == number).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// The PR changed at `LATER`: new facts must be read.
    fn touch(&mut self, id: &str) {
        self.pr(id)["updated_at"] = json!(LATER);
    }

    fn push_timeline(&mut self, id: &str, node: Value) {
        self.pr(id)["timeline"].as_array_mut().unwrap().push(node);
        self.touch(id);
    }

    async fn mount(&self, server: &MockServer) {
        let search = |kind: &str| -> Vec<Value> {
            self.prs
                .iter()
                .filter(|p| p["search"].as_array().unwrap().iter().any(|s| s == kind))
                .map(|p| {
                    json!({
                        "number": p["number"],
                        "title": p["title"],
                        "html_url": format!("https://github.com/{REPO}/pull/{}", p["number"]),
                        "repository_url": format!("https://api.github.com/repos/{REPO}"),
                        "user": { "login": p["author"] },
                        "draft": p.get("draft").and_then(|d| d.as_bool()).unwrap_or(false),
                        "updated_at": p["updated_at"],
                    })
                })
                .collect()
        };
        for (q, kind) in [
            (
                "is:open is:pr review-requested:@me org:Carefeed archived:false",
                "requested",
            ),
            (
                "is:open is:pr review:required org:Carefeed archived:false",
                "needs",
            ),
            (
                "is:open is:pr reviewed-by:@me org:Carefeed archived:false",
                "reviewed",
            ),
        ] {
            Mock::given(method("GET"))
                .and(path("/search/issues"))
                .and(query_param("q", q))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"items": search(kind)})),
                )
                .mount(server)
                .await;
        }

        for p in &self.prs {
            let n = p["number"].as_u64().unwrap();
            let head = p["head"].as_str().unwrap();
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/pulls/{n}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "head": {"sha": head, "ref": p["head_ref"]},
                    "state": p.get("state").and_then(|s| s.as_str()).unwrap_or("open"),
                    "merged_at": null,
                })))
                .mount(server)
                .await;
            let reviews: Vec<Value> = p["reviews"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    json!({"state": r["state"], "submitted_at": r["at"],
                           "user": {"login": r["author"]}})
                })
                .collect();
            let reviews_answer = if self.failing_reviews.contains(&n) {
                ResponseTemplate::new(502)
            } else {
                ResponseTemplate::new(200).set_body_json(reviews)
            };
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/pulls/{n}/reviews")))
                .respond_with(reviews_answer)
                .mount(server)
                .await;
            let conclusion = match p["ci"].as_str().unwrap() {
                "failure" => json!("failure"),
                "pending" => Value::Null,
                _ => json!("success"),
            };
            let status = if p["ci"] == "pending" {
                "in_progress"
            } else {
                "completed"
            };
            // "unknown": GitHub reports no check on the head at all.
            // "skipped": every check run finished as skipped, neutral or
            // cancelled, which GitHub's roll-up cannot call a pass.
            let runs = if p["ci"] == "unknown" {
                json!([])
            } else if p["ci"] == "skipped" {
                json!(["skipped", "neutral", "cancelled"]
                    .iter()
                    .enumerate()
                    .map(|(i, c)| json!({
                        "name": format!("job-{i}"), "status": "completed", "conclusion": c,
                        "id": i + 1, "app": {"slug": "github-actions"}, "output": {}
                    }))
                    .collect::<Vec<_>>())
            } else {
                json!([{
                    "name": "build", "status": status, "conclusion": conclusion,
                    "id": 1, "app": {"slug": "github-actions"}, "output": {}
                }])
            };
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/commits/{head}/check-runs")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "check_runs": runs
                })))
                .mount(server)
                .await;
            let answer = if self.no_facts || self.failing_reads.contains(&n) {
                ResponseTemplate::new(502)
            } else {
                ResponseTemplate::new(200).set_body_json(self.activity(p))
            };
            Mock::given(method("POST"))
                .and(path("/graphql"))
                .and(body_string_contains("PrActivity"))
                .and(body_string_contains(format!("\"number\":{n}")))
                .respond_with(answer)
                .mount(server)
                .await;
        }
    }

    fn activity(&self, p: &Value) -> Value {
        let bot = p["author_type"] == "Bot";
        let login = if bot {
            "dependabot"
        } else {
            p["author"].as_str().unwrap()
        };
        let reviews: Vec<Value> = p["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                json!({
                    "state": r["state"], "submittedAt": r["at"],
                    "author": {"login": r["author"], "__typename": "User"},
                    "commit": {"oid": r["commit"]},
                })
            })
            .collect();
        let mut pr = json!({
            "headRefOid": p["head"],
            "headRefName": p["head_ref"],
            "isDraft": false,
            "state": "OPEN",
            "merged": false,
            "author": {"login": login, "__typename": p["author_type"]},
            "reviews": {"nodes": reviews},
            "timelineItems": {"nodes": p["timeline"]},
        });
        if let Some(commits) = p["commits"].as_array() {
            let total = p
                .get("commit_total")
                .and_then(|t| t.as_u64())
                .unwrap_or(commits.len() as u64);
            let nodes: Vec<Value> = commits
                .iter()
                .map(|c| {
                    // `login` null is the shape GitHub probably gives a bot:
                    // no resolved `user`, only a name and an email.
                    let user = if c["login"].is_null() {
                        Value::Null
                    } else {
                        json!({"login": c["login"]})
                    };
                    json!({"commit": {
                        "oid": "c",
                        "signature": {"isValid": true, "wasSignedByGitHub": c["signed_by_github"]},
                        "authors": {"totalCount": 1, "nodes": [{
                            "user": user,
                            "name": c.get("name").cloned().unwrap_or(Value::Null),
                            "email": c.get("email").cloned().unwrap_or(Value::Null),
                        }]},
                    }})
                })
                .collect();
            pr["commits"] = json!({"totalCount": total, "nodes": nodes});
        }
        json!({"data": {"repository": {"pullRequest": pr}}})
    }
}

// ── The harness ──────────────────────────────────────────────────────────────

struct Harness {
    server: MockServer,
    source: PerriQueueNativeSource,
    client: GithubClient,
    suppress: Arc<Mutex<SuppressStore>>,
    caches: QueueCaches,
    dir: tempfile::TempDir,
    world: World,
}

impl Harness {
    async fn new() -> Self {
        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        let dir = tempfile::tempdir().unwrap();
        let hosts_path = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts_path,
            "github.com:\n  oauth_token: test-token\n  user: operator\n  git_protocol: https\n",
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
        let state = dir.path().join("state");
        Harness {
            server,
            source: PerriQueueNativeSource::new(config),
            client,
            suppress,
            caches: QueueCaches {
                revision: RevisionTracker::load(&state),
                ..Default::default()
            },
            dir,
            world: World::load(),
        }
    }

    /// Mount the world and poll once.
    async fn poll(&mut self) -> Rendered {
        self.server.reset().await;
        self.world.mount(&self.server).await;
        let snap = self
            .source
            .fetch(&self.client, ME, &mut self.caches, &self.suppress)
            .await
            .expect("fetch");
        Rendered::new(snap, &self.world)
    }

    /// The PR numbers whose activity was read in the last poll.
    async fn activity_read_numbers(&self) -> Vec<u64> {
        let mut out: Vec<u64> = self
            .server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/graphql")
            .filter_map(|r| {
                let v: Value = serde_json::from_slice(&r.body).ok()?;
                v["query"].as_str()?.contains("PrActivity").then_some(())?;
                v["variables"]["number"].as_u64()
            })
            .collect();
        out.sort_unstable();
        out
    }

    async fn activity_reads(&self) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/graphql")
            .filter(|r| String::from_utf8_lossy(&r.body).contains("PrActivity"))
            .count()
    }
}

struct Rendered {
    snap: PrQueueSnapshot,
    ids: HashMap<u64, String>,
}

impl Rendered {
    fn new(snap: PrQueueSnapshot, world: &World) -> Self {
        let ids = snap
            .items
            .iter()
            .chain(&snap.hidden)
            .map(|i| (i.number, world.id_of(i.number)))
            .collect();
        Rendered { snap, ids }
    }

    fn visible_ids(&self) -> Vec<String> {
        self.snap
            .items
            .iter()
            .map(|i| self.ids[&i.number].clone())
            .collect()
    }

    fn hidden_ids(&self) -> Vec<String> {
        self.snap
            .hidden
            .iter()
            .map(|i| self.ids[&i.number].clone())
            .collect()
    }

    fn row(&self, id: &str) -> Option<&PrQueueItem> {
        self.snap
            .items
            .iter()
            .chain(&self.snap.hidden)
            .find(|i| self.ids[&i.number] == id)
    }

    fn placed(&self, id: &str) -> Option<(QueueGroup, QueueReason)> {
        self.row(id).map(|i| (i.group.unwrap(), i.reason.unwrap()))
    }

    fn counts(&self) -> QueueCounts {
        self.snap.curation.unwrap().counts
    }
}

use QueueGroup::*;
use QueueReason::*;

// ── Q2a-1: the 2026-12-15 queue ──────────────────────────────────────────────

#[tokio::test]
async fn the_13_pr_queue_shows_exactly_a_and_b() {
    let mut h = Harness::new().await;
    let r = h.poll().await;

    assert_eq!(r.visible_ids(), ["A", "B"]);
    assert_eq!(
        r.counts(),
        QueueCounts {
            needs_you: 2,
            bumps_ready: 0,
            awaiting_author: 5,
            approved_replies: 0,
            held: 5,
            deferred: 0,
            ignored: 0,
            ci_not_ready: 1,
        }
    );
    assert_eq!(r.snap.hidden.len(), 11);
    let mut hidden = r.hidden_ids();
    hidden.sort();
    hidden.dedup();
    assert_eq!(hidden.len(), 11, "each hidden PR appears exactly once");

    assert_eq!(r.placed("A"), Some((NeedsYou, ReviewRequested)));
    assert_eq!(r.placed("B"), Some((NeedsYou, NewPr)));
    assert_eq!(
        r.placed("W1"),
        Some((AwaitingAuthor, WaitingChangesRequested))
    );
    assert_eq!(r.placed("W2"), Some((AwaitingAuthor, WaitingCommented)));
    assert_eq!(
        r.placed("W3"),
        Some((AwaitingAuthor, WaitingChangesRequested))
    );
    assert_eq!(
        r.placed("W4"),
        Some((AwaitingAuthor, WaitingChangesRequested))
    );
    assert_eq!(r.placed("W5"), Some((AwaitingAuthor, WaitingCommented)));
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));
    assert_eq!(r.placed("H2"), Some((Held, HeldRuleActions)));
    assert_eq!(r.placed("H3"), Some((Held, HeldRuleUnknownUpdate)));
    assert_eq!(r.placed("H4"), Some((Held, HeldRuleMajor)));
    assert_eq!(r.placed("H5"), Some((Held, HeldRuleOurCommits)));
    assert_eq!(r.placed("R1"), Some((CiNotReady, ChecksFailing)));

    // Other reviewers are reported on the waiting rows.
    let also = |id: &str| r.row(id).unwrap().also_reviewed;
    assert_eq!(also("W1"), Some(AlsoReviewed::None));
    assert_eq!(also("W3"), Some(AlsoReviewed::Reviewed));
    assert_eq!(also("W4"), Some(AlsoReviewed::ChangesRequested));

    // `bucket` is still filled for an older client.
    assert!(r
        .snap
        .items
        .iter()
        .chain(&r.snap.hidden)
        .all(|i| !i.bucket.is_empty()));
}

#[tokio::test]
async fn a_second_identical_poll_reads_no_activity_and_changes_nothing() {
    let mut h = Harness::new().await;
    let first = h.poll().await;
    let second = h.poll().await;
    assert_eq!(second.visible_ids(), first.visible_ids());
    assert_eq!(second.counts(), first.counts());
    assert_eq!(
        h.activity_reads().await,
        0,
        "cached on (repo, number, updated_at)"
    );
}

// ── Q2a-2: approved at this head ─────────────────────────────────────────────

#[tokio::test]
async fn approved_at_the_current_head_is_absent_until_a_new_head() {
    let mut h = Harness::new().await;
    for id in ["A", "B"] {
        let head = h.world.pr(id)["head"].as_str().unwrap().to_owned();
        let p = h.world.pr(id);
        p["reviews"] = json!([{"author": ME, "state": "APPROVED",
                               "at": "2026-12-15T09:30:00Z", "commit": head}]);
        p["search"] = json!(["reviewed"]);
        p["updated_at"] = json!("2026-12-15T09:30:05Z");
    }
    for _ in 0..3 {
        let r = h.poll().await;
        assert!(r.visible_ids().is_empty(), "{:?}", r.visible_ids());
        assert!(r.row("A").is_none() && r.row("B").is_none());
        assert_eq!(r.counts().needs_you, 0);
    }

    h.world.pr("A")["head"] = json!("sha-a-next");
    h.world.touch("A");
    let r = h.poll().await;
    assert_eq!(r.placed("A"), Some((NeedsYou, NewCommits)));
    assert!(r.row("B").is_none());
}

#[tokio::test]
async fn a_failed_read_cannot_hide_an_approved_pr_that_has_since_moved() {
    let mut h = Harness::new().await;
    let head = h.world.pr("A")["head"].as_str().unwrap().to_owned();
    let p = h.world.pr("A");
    p["reviews"] = json!([{"author": ME, "state": "APPROVED",
                           "at": "2026-12-15T09:30:00Z", "commit": head}]);
    p["search"] = json!(["needs", "reviewed"]);
    p["updated_at"] = json!("2026-12-15T09:30:05Z");
    let r = h.poll().await;
    assert!(r.row("A").is_none(), "approved at its head: absent");

    // It moves to a new head, GitHub still lists it, and every read of the
    // activity (and so the facts) fails from now on.
    h.world.pr("A")["head"] = json!("sha-a-next");
    h.world.touch("A");
    h.world.no_facts = true;
    let r = h.poll().await;
    assert_eq!(r.placed("A").map(|p| p.0), Some(NeedsYou));
}

// ── Q2a-3: what brings a waiting PR back ─────────────────────────────────────

#[tokio::test]
async fn each_resurface_event_brings_w1_back_with_its_reason() {
    let user = |l: &str| json!({"login": l, "__typename": "User"});
    let cases: Vec<(&str, Value, QueueReason)> = vec![
        (
            "the author commented",
            json!({"__typename": "IssueComment", "author": user("carol"), "createdAt": AFTER_REVIEW}),
            AuthorReplied,
        ),
        (
            "the author pushed over it",
            json!({"__typename": "HeadRefForcePushedEvent", "actor": user("carol"), "createdAt": AFTER_REVIEW}),
            AuthorReplied,
        ),
        (
            "I was mentioned",
            json!({"__typename": "MentionedEvent", "actor": user(ME), "createdAt": AFTER_REVIEW}),
            MentionedYou,
        ),
        (
            "my review was dismissed",
            json!({"__typename": "ReviewDismissedEvent", "createdAt": AFTER_REVIEW,
                   "review": {"author": user(ME)}}),
            ReviewDismissed,
        ),
        (
            "it went from draft to ready",
            json!({"__typename": "ReadyForReviewEvent", "actor": user("carol"), "createdAt": AFTER_REVIEW}),
            ReadyAgain,
        ),
        (
            "a review was requested of me again",
            json!({"__typename": "ReviewRequestedEvent", "createdAt": AFTER_REVIEW,
                   "requestedReviewer": {"__typename": "User", "login": ME}}),
            ReviewRequestedAgain,
        ),
    ];
    for (label, node, reason) in cases {
        let mut h = Harness::new().await;
        h.world.push_timeline("W1", node);
        let r = h.poll().await;
        assert_eq!(r.placed("W1"), Some((NeedsYou, reason)), "{label}");
        assert!(r.visible_ids().contains(&"W1".to_owned()), "{label}");
        assert_eq!(r.counts().awaiting_author, 4, "{label}");
    }
}

#[tokio::test]
async fn things_that_are_not_the_authors_turn_leave_w1_waiting() {
    let user = |l: &str| json!({"login": l, "__typename": "User"});
    let mut h = Harness::new().await;
    // My own comment, a bystander's mention of someone else, a team review
    // request of a team I am not known to be in, and a draft conversion.
    h.world.push_timeline(
        "W1",
        json!({"__typename": "IssueComment", "author": user(ME), "createdAt": AFTER_REVIEW}),
    );
    h.world.push_timeline(
        "W1",
        json!({"__typename": "MentionedEvent", "actor": user("someone"), "createdAt": AFTER_REVIEW}),
    );
    h.world.push_timeline(
        "W1",
        json!({"__typename": "ReviewRequestedEvent", "createdAt": AFTER_REVIEW,
               "requestedReviewer": {"__typename": "Team", "databaseId": 999}}),
    );
    h.world.push_timeline(
        "W1",
        json!({"__typename": "ConvertToDraftEvent", "actor": user("carol"), "createdAt": AFTER_REVIEW}),
    );
    let r = h.poll().await;
    assert_eq!(
        r.placed("W1"),
        Some((AwaitingAuthor, WaitingChangesRequested))
    );
}

#[tokio::test]
async fn a_new_head_brings_w1_back_as_new_commits() {
    let mut h = Harness::new().await;
    h.world.pr("W1")["head"] = json!("sha-w1-next");
    h.world.touch("W1");
    let r = h.poll().await;
    assert_eq!(r.placed("W1"), Some((NeedsYou, NewCommits)));
}

#[tokio::test]
async fn a_rebase_keeps_h1_held_and_a_new_target_version_is_flagged_then_judged_again() {
    let mut h = Harness::new().await;
    // H1 is first held at 2.0.0 (its title and branch).
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    // A rebase: a new head, the same target version.
    h.world.pr("H1")["head"] = json!("sha-h1-rebased");
    h.world.touch("H1");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    // A newer major: still held, and the row says the target moved.
    h.world.pr("H1")["title"] = json!("Bump left-pad from 1.4.2 to 3.0.0");
    h.world.pr("H1")["head_ref"] = json!("dependabot/npm_and_yarn/left-pad-3.0.0");
    h.world.pr("H1")["updated_at"] = json!("2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));
    assert_eq!(
        r.row("H1")
            .unwrap()
            .dependabot
            .as_ref()
            .unwrap()
            .to_version
            .as_deref(),
        Some("3.0.0"),
        "the new version is visible on the row"
    );

    // The chip is remembered against the version the hold began at, so a later
    // poll (and a rebase at 3.0.0) still shows it.
    h.world.pr("H1")["head"] = json!("sha-h1-rebased-again");
    h.world.pr("H1")["updated_at"] = json!("2026-12-15T13:30:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));

    // The bump is lowered to a patch: the rule is evaluated again.
    h.world.pr("H1")["title"] = json!("Bump left-pad from 1.4.2 to 1.4.4");
    h.world.pr("H1")["head_ref"] = json!("dependabot/npm_and_yarn/left-pad-1.4.4");
    h.world.pr("H1")["updated_at"] = json!("2026-12-15T14:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((BumpsReady, BumpReady)));
}

#[tokio::test]
async fn leaving_held_forgets_the_version_the_hold_began_at() {
    let mut h = Harness::new().await;
    h.poll().await; // held at 2.0.0

    // Lowered to a patch: ready, so no longer held.
    h.world.pr("H1")["title"] = json!("Bump left-pad from 1.4.2 to 1.4.4");
    h.world.pr("H1")["head_ref"] = json!("dependabot/npm_and_yarn/left-pad-1.4.4");
    h.world.touch("H1");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((BumpsReady, BumpReady)));

    // A new major later is a new hold: it begins at 4.0.0, not at 2.0.0.
    h.world.pr("H1")["title"] = json!("Bump left-pad from 1.4.2 to 4.0.0");
    h.world.pr("H1")["head_ref"] = json!("dependabot/npm_and_yarn/left-pad-4.0.0");
    h.world.pr("H1")["updated_at"] = json!("2026-12-15T15:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));
}

#[tokio::test]
async fn a_hold_whose_version_cannot_be_read_never_shows_a_version_change() {
    let mut h = Harness::new().await;
    h.poll().await; // H1 held at 2.0.0

    // A pinned SHA instead of a version: cannot be compared.
    h.world.pr("H1")["title"] = json!("Bump left-pad from 1.4.2 to 9f8e7d6");
    h.world.pr("H1")["head_ref"] = json!("dependabot/github_actions/left-pad-9f8e7d6");
    h.world.touch("H1");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleActions)));
}

#[tokio::test]
async fn a_dependabot_pr_whose_checks_cannot_be_read_is_shown_not_hidden_or_ready() {
    let mut h = Harness::new().await;
    h.world.pr("R1")["head"] = json!("sha-r1-nochecks");
    h.world.pr("R1")["ci"] = json!("unknown");
    h.world.touch("R1");
    let r = h.poll().await;
    assert_eq!(r.placed("R1"), Some((NeedsYou, FactsMissing)));
    assert!(r.visible_ids().contains(&"R1".to_owned()));
    assert!(
        !r.row("R1")
            .unwrap()
            .dependabot
            .as_ref()
            .unwrap()
            .batch_ready
    );

    // Once the checks report green it is a clean bump again.
    h.world.pr("R1")["head"] = json!("sha-r1-green");
    h.world.pr("R1")["ci"] = json!("success");
    h.world.pr("R1")["updated_at"] = json!("2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("R1"), Some((BumpsReady, BumpReady)));
}

#[tokio::test]
async fn r1_turning_green_is_ready_to_batch_with_patch_npm_facts() {
    let mut h = Harness::new().await;
    h.poll().await;

    h.world.pr("R1")["head"] = json!("sha-r1-fixed");
    h.world.pr("R1")["ci"] = json!("success");
    h.world.touch("R1");
    let r = h.poll().await;

    assert_eq!(r.placed("R1"), Some((BumpsReady, BumpReady)));
    assert_eq!(r.visible_ids(), ["A", "B", "R1"]);
    let d = r.row("R1").unwrap().dependabot.clone().unwrap();
    assert_eq!(d.update_type, Some(UpdateType::Patch));
    assert_eq!(d.ecosystem, Ecosystem::Npm);
    assert_eq!(d.from_version.as_deref(), Some("1.4.2"));
    assert_eq!(d.to_version.as_deref(), Some("1.4.3"));
    assert_eq!(d.package.as_deref(), Some("left-pad"));
    assert_eq!(d.has_foreign_commits, Some(false));
    assert!(d.batch_ready);
    assert_eq!(r.counts().bumps_ready, 1);
}

#[tokio::test]
async fn h5_is_never_batch_ready() {
    let mut h = Harness::new().await;
    let r = h.poll().await;
    let d = r.row("H5").unwrap().dependabot.clone().unwrap();
    assert!(!d.batch_ready);
    assert_eq!(d.has_foreign_commits, Some(true));
    for id in ["H1", "H2", "H3", "H4", "R1"] {
        assert!(
            !r.row(id).unwrap().dependabot.as_ref().unwrap().batch_ready,
            "{id}"
        );
    }
}

// ── Q2a-4: failing checks, closed PRs ────────────────────────────────────────

#[tokio::test]
async fn a_human_pr_with_failing_checks_is_ci_not_ready_and_returns_when_green() {
    let mut h = Harness::new().await;
    h.world.pr("B")["ci"] = json!("failure");
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((CiNotReady, ChecksFailing)));
    assert_eq!(r.visible_ids(), ["A"]);
    assert_eq!(r.counts().ci_not_ready, 2);

    h.world.pr("B")["head"] = json!("sha-b-green");
    h.world.pr("B")["ci"] = json!("success");
    h.world.touch("B");
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((NeedsYou, NewPr)));
}

#[tokio::test]
async fn a_closed_pr_is_absent() {
    let mut h = Harness::new().await;
    h.world.pr("B")["state"] = json!("closed");
    let r = h.poll().await;
    assert!(r.row("B").is_none());
    assert_eq!(r.counts().needs_you, 1);
}

// ── Q2a-5: unknown is shown ──────────────────────────────────────────────────

#[tokio::test]
async fn a_candidate_with_no_facts_is_shown_and_a_clean_bump_is_not_offered() {
    let mut h = Harness::new().await;
    h.world.pr("R1")["head"] = json!("sha-r1-fixed");
    h.world.pr("R1")["ci"] = json!("success");
    h.world.no_facts = true;
    let r = h.poll().await;
    assert_eq!(r.placed("A"), Some((NeedsYou, ReviewRequested)));
    assert_eq!(r.placed("B"), Some((NeedsYou, NewPr)));
    assert_eq!(
        r.placed("R1"),
        Some((NeedsYou, FactsMissing)),
        "not known to be dependabot's alone: not offered for approval, not held"
    );
    // W1 is waiting on its author, but with no facts nothing says so: shown.
    assert_eq!(r.placed("W1").map(|p| p.0), Some(NeedsYou));
}

#[tokio::test]
async fn more_than_100_commits_is_unknown_and_shown() {
    let mut h = Harness::new().await;
    h.world.pr("R1")["head"] = json!("sha-r1-fixed");
    h.world.pr("R1")["ci"] = json!("success");
    h.world.pr("R1")["commit_total"] = json!(150);
    let r = h.poll().await;
    assert_eq!(r.placed("R1"), Some((NeedsYou, FactsMissing)));
    assert_eq!(
        r.row("R1")
            .unwrap()
            .dependabot
            .as_ref()
            .unwrap()
            .has_foreign_commits,
        None
    );
}

#[tokio::test]
async fn an_unsigned_commit_by_the_bots_name_is_foreign() {
    let mut h = Harness::new().await;
    h.world.pr("R1")["head"] = json!("sha-r1-fixed");
    h.world.pr("R1")["ci"] = json!("success");
    h.world.pr("R1")["commits"] = json!([{"login": "dependabot", "signed_by_github": false}]);
    let r = h.poll().await;
    assert_eq!(r.placed("R1"), Some((Held, HeldRuleOurCommits)));
}

/// A fresh bot PR (patch bump, npm) with one commit shaped as given.
fn bump_with_commit(h: &mut Harness, commit: Value) {
    h.world.pr("R1")["head"] = json!("sha-r1-fixed");
    h.world.pr("R1")["ci"] = json!("success");
    h.world.pr("R1")["commits"] = json!([commit]);
}

#[tokio::test]
async fn a_bot_commit_is_recognised_whether_github_gives_a_user_an_email_or_nothing_else() {
    let bot_email = "49699333+dependabot[bot]@users.noreply.github.com";
    // (the commit as the fake gives it, expected placement)
    let cases = [
        (
            "a resolved login",
            json!({"login": "dependabot", "signed_by_github": true}),
            (BumpsReady, BumpReady),
        ),
        (
            "no user, the noreply email only",
            json!({"login": null, "email": bot_email, "signed_by_github": true}),
            (BumpsReady, BumpReady),
        ),
        (
            "no user, email and name",
            json!({"login": null, "email": bot_email, "name": "dependabot[bot]",
                   "signed_by_github": true}),
            (BumpsReady, BumpReady),
        ),
        (
            "no user, the bot's name only: a name proves nothing",
            json!({"login": null, "name": "dependabot[bot]", "signed_by_github": true}),
            (NeedsYou, FactsMissing),
        ),
        (
            "no user, a person's name only",
            json!({"login": null, "name": "Carol", "signed_by_github": true}),
            (Held, HeldRuleOurCommits),
        ),
        (
            "no user, a person's email, the bot's name",
            json!({"login": null, "email": "carol@example.test", "name": "dependabot[bot]",
                   "signed_by_github": true}),
            (Held, HeldRuleOurCommits),
        ),
        (
            "a person's login",
            json!({"login": "carol", "signed_by_github": true}),
            (Held, HeldRuleOurCommits),
        ),
        (
            "the bot's email on an unsigned commit",
            json!({"login": null, "email": bot_email, "signed_by_github": false}),
            (Held, HeldRuleOurCommits),
        ),
        (
            "no user, the bot's bare noreply email, signed by GitHub",
            json!({"login": null, "email": "dependabot[bot]@users.noreply.github.com",
                   "signed_by_github": true}),
            (BumpsReady, BumpReady),
        ),
        (
            "no user, the bot's real email in capitals",
            json!({"login": null, "email": "49699333+Dependabot[bot]@Users.Noreply.GitHub.com",
                   "signed_by_github": true}),
            (BumpsReady, BumpReady),
        ),
        (
            "no user, another account's noreply email that borrows the bot's name",
            json!({"login": null, "email": "12345+dependabot[bot]@users.noreply.github.com",
                   "signed_by_github": true}),
            (Held, HeldRuleOurCommits),
        ),
        (
            "the same borrowed email together with the bot's name",
            json!({"login": null, "email": "12345+dependabot[bot]@users.noreply.github.com",
                   "name": "dependabot[bot]", "signed_by_github": true}),
            (Held, HeldRuleOurCommits),
        ),
        (
            "no user, a noreply email without the [bot] suffix",
            json!({"login": null, "email": "dependabot@users.noreply.github.com",
                   "signed_by_github": true}),
            (Held, HeldRuleOurCommits),
        ),
        (
            "no user, no name, no email: unknown",
            json!({"login": null, "signed_by_github": true}),
            (NeedsYou, FactsMissing),
        ),
    ];
    for (label, commit, want) in cases {
        let mut h = Harness::new().await;
        bump_with_commit(&mut h, commit);
        let r = h.poll().await;
        assert_eq!(r.placed("R1"), Some(want), "{label}");
    }
}

#[tokio::test]
async fn a_hold_survives_a_rebase_on_a_pr_i_reviewed() {
    let mut h = Harness::new().await;
    // I commented on H1 (a held major) at its old head; dependabot rebased and
    // commented since.
    let p = h.world.pr("H1");
    p["reviews"] = json!([{"author": ME, "state": "COMMENTED",
                           "at": "2026-12-14T10:00:00Z", "commit": "sha-h1-old"}]);
    p["search"] = json!(["needs", "reviewed"]);
    h.world.push_timeline(
        "H1",
        json!({"__typename": "IssueComment",
               "author": {"login": "dependabot", "__typename": "Bot"}, "createdAt": AFTER_REVIEW}),
    );
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    // A mention of me lifts it.
    h.world.push_timeline(
        "H1",
        json!({"__typename": "MentionedEvent",
               "actor": {"login": ME, "__typename": "User"}, "createdAt": AFTER_REVIEW}),
    );
    h.world.pr("H1")["updated_at"] = json!("2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((NeedsYou, MentionedYou)));
}

#[tokio::test]
async fn a_bump_whose_branch_was_not_read_is_shown_not_ready() {
    let mut h = Harness::new().await;
    h.world.pr("R1")["head_ref"] = json!("");
    h.world.pr("R1")["head"] = json!("sha-r1-fixed");
    h.world.pr("R1")["ci"] = json!("success");
    let r = h.poll().await;
    assert_eq!(r.placed("R1"), Some((NeedsYou, FactsMissing)));
    let d = r.row("R1").unwrap().dependabot.clone().unwrap();
    assert_eq!(d.ecosystem, Ecosystem::Unknown);
    assert!(!d.batch_ready);
}

#[tokio::test]
async fn a_review_request_shows_a_pr_with_red_checks_and_it_pushes_as_requested() {
    let mut h = Harness::new().await;
    h.world.pr("A")["ci"] = json!("failure");
    let r = h.poll().await;
    assert_eq!(r.placed("A"), Some((NeedsYou, ReviewRequested)));
    assert_eq!(r.row("A").unwrap().bucket, "requested");
}

#[tokio::test]
async fn a_pr_whose_read_always_fails_does_not_starve_the_others() {
    let mut h = Harness::new().await;
    // Read the fixture's own PRs first, so the budget below is the X PRs'.
    h.poll().await;
    let template = h.world.pr("B").clone();
    let total = MAX_ACTIVITY_READS_PER_POLL as u64 + 1;
    for n in 0..total {
        let mut p = template.clone();
        p["id"] = json!(format!("X{n}"));
        p["number"] = json!(500 + n);
        p["head"] = json!(format!("sha-x{n}"));
        h.world.prs.push(p);
    }
    let last = 500 + total - 1;
    h.world.failing_reads = (500..last).collect();

    // Poll 1: the budget goes to 40 PRs that all fail; the 41st waits.
    h.poll().await;
    let first = h.activity_read_numbers().await;
    assert_eq!(first.len(), MAX_ACTIVITY_READS_PER_POLL);
    assert!(!first.contains(&last));

    // Poll 2: they are backed off, so the 41st gets its read.
    h.poll().await;
    assert_eq!(h.activity_read_numbers().await, vec![last]);

    // Poll 3: the first back-off is over; the failing ones are tried again.
    h.poll().await;
    let third = h.activity_read_numbers().await;
    assert_eq!(third.len(), MAX_ACTIVITY_READS_PER_POLL);
    assert!(!third.contains(&last), "its facts are fresh");

    // Poll 4: backed off for longer (2 polls).
    h.poll().await;
    assert!(h.activity_read_numbers().await.is_empty());

    // Poll 5: a PR whose `updated_at` moves is read again at once.
    h.world.touch("X0");
    h.poll().await;
    assert_eq!(h.activity_read_numbers().await, vec![500]);

    // Every row stayed shown throughout.
    let r = h.poll().await;
    for n in 0..total {
        assert_eq!(r.placed(&format!("X{n}")), Some((NeedsYou, NewPr)), "X{n}");
    }
}

#[tokio::test]
async fn one_poll_spends_at_most_the_read_budget_and_the_rest_are_shown() {
    let mut h = Harness::new().await;
    let template = h.world.pr("B").clone();
    for n in 0..(MAX_ACTIVITY_READS_PER_POLL as u64 + 6) {
        let mut p = template.clone();
        p["id"] = json!(format!("X{n}"));
        p["number"] = json!(500 + n);
        p["head"] = json!(format!("sha-x{n}"));
        h.world.prs.push(p);
    }
    let r = h.poll().await;
    assert!(h.activity_reads().await <= MAX_ACTIVITY_READS_PER_POLL);
    for n in 0..(MAX_ACTIVITY_READS_PER_POLL as u64 + 6) {
        assert_eq!(r.placed(&format!("X{n}")), Some((NeedsYou, NewPr)), "X{n}");
    }
}

// ── Q2a-6: the revision ──────────────────────────────────────────────────────

#[tokio::test]
async fn the_revision_moves_only_when_the_queue_does_and_survives_a_restart() {
    let mut h = Harness::new().await;
    let a = h.poll().await.snap.curation.unwrap().revision;
    let b = h.poll().await.snap.curation.unwrap().revision;
    assert_eq!(a, b, "two identical renders keep the revision");
    assert!(a >= 1);

    h.world.pr("W1")["head"] = json!("sha-w1-next");
    h.world.touch("W1");
    let c = h.poll().await.snap.curation.unwrap().revision;
    assert_eq!(c, b + 1);

    // A restart: a fresh tracker over the same directory.
    h.caches = QueueCaches {
        revision: RevisionTracker::load(&h.dir.path().join("state")),
        ..Default::default()
    };
    let d = h.poll().await.snap.curation.unwrap().revision;
    assert_eq!(d, c, "the same queue after a restart keeps its number");

    h.world.pr("A")["head"] = json!("sha-a-next");
    h.world.touch("A");
    let e = h.poll().await.snap.curation.unwrap().revision;
    assert!(e > d, "and a change after a restart goes up, never back");

    let file = std::fs::read(h.dir.path().join("state/perri-queue-revision.json")).unwrap();
    assert!(!file.is_empty());
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(h.dir.path().join("state/perri-queue-revision.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

// ── Q2a-11: no text is read ──────────────────────────────────────────────────

#[test]
fn no_query_asks_for_a_comment_or_review_body() {
    use nostromo::data::perri_activity::PR_ACTIVITY_QUERY;
    use nostromo::data::perri_queue_targeted::PR_PROBE_QUERY;
    for q in [PR_ACTIVITY_QUERY, PR_PROBE_QUERY] {
        for word in ["bodyText", "bodyHTML", "comments(", "message"] {
            assert!(!q.contains(word), "{word} in {q}");
        }
    }
    // A commit author's name and email are read, on a bot PR only, to tell the
    // bot's commits from a person's; they are reduced to a yes or no and never
    // stored or sent.  Nothing else asks for either.
    let line = PR_ACTIVITY_QUERY
        .lines()
        .find(|l| l.contains("email"))
        .expect("the commit-author line");
    assert!(line.contains("authors(first: 5)"));
    assert_eq!(PR_ACTIVITY_QUERY.matches("email").count(), 1);
    assert!(!PR_PROBE_QUERY.contains("email"));
    assert!(!PR_ACTIVITY_QUERY.contains("body"));
    // The probe's one `body` is the PR description the ticket scan reads (not a
    // comment or a review), as it was before this change.
    assert_eq!(PR_PROBE_QUERY.matches("body").count(), 1);
}

// ── The saved target version outlives a stay outside `held` ─────────────────

/// Dependabot retargets H1 to `version`: a new head and a moved `updated_at`.
fn retarget_h1(h: &mut Harness, version: &str, ci: &str, updated_at: &str) {
    let p = h.world.pr("H1");
    p["title"] = json!(format!("Bump left-pad from 1.4.2 to {version}"));
    p["head_ref"] = json!(format!("dependabot/npm_and_yarn/left-pad-{version}"));
    p["head"] = json!(format!("sha-h1-{version}-{ci}-{updated_at}"));
    p["ci"] = json!(ci);
    p["updated_at"] = json!(updated_at);
}

fn to_version(r: &Rendered, id: &str) -> Option<String> {
    r.row(id)?.dependabot.as_ref()?.to_version.clone()
}

#[tokio::test]
async fn a_retarget_while_checks_run_is_still_flagged_once_they_pass() {
    let mut h = Harness::new().await;
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    retarget_h1(&mut h, "3.0.0", "pending", "2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((CiNotReady, ChecksRunning)));

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T14:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));
}

#[tokio::test]
async fn a_retarget_whose_checks_are_briefly_unknown_is_still_flagged() {
    let mut h = Harness::new().await;
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    // GitHub has not created any check run on the new head yet.
    retarget_h1(&mut h, "3.0.0", "unknown", "2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(
        r.placed("H1"),
        Some((Held, NewTargetVersion)),
        "unknown checks do not un-hold a major"
    );

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T14:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));
}

#[tokio::test]
async fn a_re_request_lifts_a_hold_for_one_poll_and_the_flag_is_still_there_after() {
    let mut h = Harness::new().await;
    // I reviewed H1, so a request of me is a re-request.
    let p = h.world.pr("H1");
    p["reviews"] = json!([{"author": ME, "state": "COMMENTED",
                           "at": "2026-12-14T10:00:00Z", "commit": "sha-h1"}]);
    p["search"] = json!(["needs", "reviewed"]);
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T13:00:00Z");
    h.world.pr("H1")["search"] = json!(["needs", "reviewed", "requested"]);
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((NeedsYou, ReviewRequestedAgain)));

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T14:00:00Z");
    h.world.pr("H1")["search"] = json!(["needs", "reviewed"]);
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));
}

#[tokio::test]
async fn a_pr_that_leaves_the_list_or_closes_starts_a_new_hold_when_it_returns() {
    // It drops out of every search.
    let mut h = Harness::new().await;
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    h.world.pr("H1")["search"] = json!([]);
    let r = h.poll().await;
    assert!(r.row("H1").is_none());

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T13:00:00Z");
    h.world.pr("H1")["search"] = json!(["needs"]);
    let r = h.poll().await;
    assert_eq!(
        r.placed("H1"),
        Some((Held, HeldRuleMajor)),
        "a new hold: no chip"
    );

    // It closes while the search still lists it.
    let mut h = Harness::new().await;
    h.poll().await;
    h.world.pr("H1")["state"] = json!("closed");
    let r = h.poll().await;
    assert!(r.row("H1").is_none());

    h.world.pr("H1")["state"] = json!("open");
    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)), "reopened");
}

#[tokio::test]
async fn a_second_retarget_keeps_the_flag_and_changes_the_row_for_clients() {
    let mut h = Harness::new().await;
    h.poll().await; // held at 2.0.0

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));
    let revision = r.snap.curation.unwrap().revision;

    // The chip is kept against the version the hold began at (2.0.0); what
    // changes on the row is its new version and head.
    retarget_h1(&mut h, "4.0.0", "success", "2026-12-15T14:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));
    assert_eq!(to_version(&r, "H1").as_deref(), Some("4.0.0"));
    assert!(
        r.snap.curation.unwrap().revision > revision,
        "the change is visible to clients"
    );
}

// ── Unknown checks must not un-hold a held major ─────────────────────────────

#[tokio::test]
async fn h1_rebased_before_github_made_any_checks_stays_held() {
    let mut h = Harness::new().await;
    h.poll().await;
    let p = h.world.pr("H1");
    p["head"] = json!("sha-h1-rebased");
    p["ci"] = json!("unknown");
    h.world.touch("H1");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));
}

#[tokio::test]
async fn skipped_neutral_or_cancelled_checks_leave_h1_held_and_r1_shown() {
    let mut h = Harness::new().await;
    h.poll().await;
    let p = h.world.pr("H1");
    p["head"] = json!("sha-h1-skipped");
    p["ci"] = json!("skipped");
    h.world.touch("H1");
    // R1 is a clean patch whose checks all ended skipped or neutral.
    let p = h.world.pr("R1");
    p["head"] = json!("sha-r1-skipped");
    p["ci"] = json!("skipped");
    h.world.touch("R1");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));
    assert_eq!(r.placed("R1"), Some((NeedsYou, FactsMissing)));
}

// ── A PR I reviewed, with no verdict and no facts, is shown ──────────────────

#[tokio::test]
async fn a_reviewed_pr_whose_reads_all_failed_is_shown_until_a_read_succeeds() {
    // After a restart: a fresh harness, nothing cached.
    let mut h = Harness::new().await;
    let p = h.world.pr("W2");
    p["search"] = json!(["reviewed"]);
    h.world.failing_reviews = vec![112];
    h.world.failing_reads = vec![112];
    let r = h.poll().await;
    assert_eq!(r.placed("W2"), Some((NeedsYou, FactsMissing)));
    assert!(r.visible_ids().contains(&"W2".to_owned()));

    // The reads work again (the PR moved, so the back-off does not apply):
    // my comment is at its current head and nothing came after it.
    h.world.failing_reviews.clear();
    h.world.failing_reads.clear();
    h.world.pr("W2")["updated_at"] = json!("2026-12-14T11:00:10Z");
    let r = h.poll().await;
    assert_eq!(r.placed("W2"), Some((AwaitingAuthor, WaitingCommented)));
    assert!(r.hidden_ids().contains(&"W2".to_owned()));
}

// ── A PR I only commented on, whose facts cannot be read, is shown ───────────

/// W2 (my COMMENTED review, no change request), after the author pushed and an
/// hour passed.  `read_fails`: its activity read fails; otherwise 41 older
/// PRs take the whole read budget and it is never read.
async fn commented_pr_without_facts(read_fails: bool, listed: bool) -> (Rendered, Vec<u64>) {
    pr_i_reviewed_without_facts("COMMENTED", read_fails, listed).await
}

/// The same, with my newest review in `state` (the reviews API's own word).
async fn pr_i_reviewed_without_facts(
    state: &str,
    read_fails: bool,
    listed: bool,
) -> (Rendered, Vec<u64>) {
    let mut h = Harness::new().await;
    let p = h.world.pr("W2");
    p["reviews"] = json!([{"author": ME, "state": state,
                           "at": "2026-12-14T10:00:00Z", "commit": "sha-w2"}]);
    p["search"] = json!(if listed {
        vec!["needs", "reviewed"]
    } else {
        vec!["reviewed"]
    });
    p["head"] = json!("sha-w2-next");
    p["updated_at"] = json!("2026-12-14T12:30:00Z");
    if read_fails {
        h.world.failing_reads = vec![112];
    } else {
        let template = h.world.pr("B").clone();
        for n in 0..(MAX_ACTIVITY_READS_PER_POLL as u64 + 1) {
            let mut x = template.clone();
            x["id"] = json!(format!("X{n}"));
            x["number"] = json!(500 + n);
            x["head"] = json!(format!("sha-x{n}"));
            x["updated_at"] = json!("2026-12-01T00:00:00Z");
            h.world.prs.push(x);
        }
    }
    let r = h.poll().await;
    let reads = h.activity_read_numbers().await;
    (r, reads)
}

#[tokio::test]
async fn a_pr_i_only_commented_on_is_shown_when_its_activity_read_fails_or_is_skipped() {
    for (read_fails, listed) in [(true, true), (true, false), (false, true), (false, false)] {
        let label = format!("read_fails={read_fails} listed={listed}");
        let (r, reads) = commented_pr_without_facts(read_fails, listed).await;
        assert_eq!(
            reads.contains(&112),
            read_fails,
            "{label}: failed read is attempted, skipped read is not"
        );
        // A PR GitHub lists is not asked about my review, so it reads as new;
        // one only the reviewed-by search returns has the review and moved.
        let reason = if listed { NewPr } else { AuthorReplied };
        assert_eq!(r.placed("W2"), Some((NeedsYou, reason)), "{label}");
        assert!(r.visible_ids().contains(&"W2".to_owned()), "{label}");
    }
}

#[tokio::test]
async fn a_pr_whose_newest_review_of_mine_was_dismissed_is_shown_when_its_activity_read_fails_or_is_skipped(
) {
    for (read_fails, listed) in [(true, true), (true, false), (false, true), (false, false)] {
        let label = format!("read_fails={read_fails} listed={listed}");
        let (r, reads) = pr_i_reviewed_without_facts("DISMISSED", read_fails, listed).await;
        assert_eq!(reads.contains(&112), read_fails, "{label}");
        // A PR GitHub lists is not asked about my review, so it reads as new.
        let reason = if listed { NewPr } else { ReviewDismissed };
        assert_eq!(r.placed("W2"), Some((NeedsYou, reason)), "{label}");
        assert!(r.visible_ids().contains(&"W2".to_owned()), "{label}");
    }
}

// ── Facts read before my review, then my review, then a failed re-read ───────

/// How many times the reviews API was asked about PR `number` in the last poll.
async fn reviews_reads(h: &Harness, number: u64) -> usize {
    let wanted = format!("/repos/{REPO}/pulls/{number}/reviews");
    h.server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == wanted)
        .count()
}

#[tokio::test]
async fn a_review_of_mine_made_after_the_facts_were_read_is_shown_when_the_re_read_fails() {
    const FIRST_SEEN: &str = "2026-12-14T09:00:00Z";
    const MY_REVIEW: &str = "2026-12-14T10:00:00Z";
    // `updated_at` after my review: inside the 30 s grace window (my own review
    // bumps it, so it says nothing), or an hour later (the author may have
    // answered).
    let updates = [
        ("inside the grace window", "2026-12-14T10:00:10Z", false),
        ("an hour later", "2026-12-14T11:00:00Z", true),
    ];
    for state in ["CHANGES_REQUESTED", "COMMENTED", "DISMISSED"] {
        for (when, updated_at, author_may_have_replied) in updates {
            let label = format!("{state}, updated {when}");
            let mut h = Harness::new().await;

            // Poll 1: GitHub lists W2 for me and I have not reviewed it.  Its
            // facts are read, and carry no verdict of mine.
            let p = h.world.pr("W2");
            p["reviews"] = json!([]);
            p["search"] = json!(["needs"]);
            p["updated_at"] = json!(FIRST_SEEN);
            let r = h.poll().await;
            assert_eq!(r.placed("W2"), Some((NeedsYou, NewPr)), "{label}: poll 1");
            assert!(
                h.activity_read_numbers().await.contains(&112),
                "{label}: W2's facts are read at poll 1"
            );

            // Poll 2: I reviewed it, so GitHub no longer lists it (only the
            // reviewed-by search returns it) and it moved.  Its facts cannot be
            // re-read, so the ones from before my review are all there is.
            let p = h.world.pr("W2");
            let head = p["head"].clone();
            p["reviews"] = json!([{"author": ME, "state": state,
                                   "at": MY_REVIEW, "commit": head}]);
            p["search"] = json!(["reviewed"]);
            p["updated_at"] = json!(updated_at);
            h.world.failing_reads = vec![112];
            let r = h.poll().await;
            assert!(
                h.activity_read_numbers().await.contains(&112),
                "{label}: the re-read was attempted (and failed)"
            );
            assert!(
                reviews_reads(&h, 112).await > 0,
                "{label}: the reviews API was asked about my review"
            );

            let reason = if state == "DISMISSED" {
                ReviewDismissed
            } else if author_may_have_replied {
                AuthorReplied
            } else {
                FactsMissing
            };
            assert_eq!(r.placed("W2"), Some((NeedsYou, reason)), "{label}: poll 2");
            assert!(r.visible_ids().contains(&"W2".to_owned()), "{label}");
        }
    }
}

// ── The chip clears once I have reviewed the new version ─────────────────────

fn h1_review_at_current_head(h: &mut Harness, state: &str, at: &str) {
    let p = h.world.pr("H1");
    let head = p["head"].clone();
    p["reviews"] = json!([{"author": ME, "state": state, "at": at, "commit": head}]);
    p["search"] = json!(["needs", "reviewed"]);
    p["updated_at"] = json!(at);
}

#[tokio::test]
async fn commenting_on_the_new_version_clears_the_chip_until_it_moves_again() {
    let mut h = Harness::new().await;
    h.poll().await; // held at 2.0.0

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));

    // I comment at the 3.0.0 head.
    h1_review_at_current_head(&mut h, "COMMENTED", "2026-12-15T13:30:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    // A rebase at 3.0.0 keeps it cleared.
    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T14:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    // A newer target is flagged again.
    retarget_h1(&mut h, "4.0.0", "success", "2026-12-15T15:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));
}

#[tokio::test]
async fn approving_the_new_version_hides_it_and_a_rebase_comes_back_without_a_chip() {
    let mut h = Harness::new().await;
    h.poll().await; // held at 2.0.0

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, NewTargetVersion)));

    h1_review_at_current_head(&mut h, "APPROVED", "2026-12-15T13:30:00Z");
    let r = h.poll().await;
    assert!(r.row("H1").is_none(), "approved at the current head");

    retarget_h1(&mut h, "3.0.0", "success", "2026-12-15T14:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)), "no chip");
}

// ── Approved replies: approved at this head, the author only replied since ──

/// A is approved at its head (and out of GitHub's needs-review list).
fn approve_a_at_its_head(h: &mut Harness) {
    let head = h.world.pr("A")["head"].as_str().unwrap().to_owned();
    let p = h.world.pr("A");
    p["reviews"] = json!([{"author": ME, "state": "APPROVED",
                           "at": "2026-12-14T10:00:00Z", "commit": head}]);
    p["search"] = json!(["reviewed"]);
    p["updated_at"] = json!("2026-12-14T10:00:05Z");
}

fn author_comment() -> Value {
    json!({"__typename": "IssueComment",
           "author": {"login": "alice", "__typename": "User"}, "createdAt": AFTER_REVIEW})
}

#[tokio::test]
async fn an_approved_pr_the_author_only_replied_on_is_quiet_and_not_counted_in_needs_you() {
    let mut h = Harness::new().await;
    approve_a_at_its_head(&mut h);
    let r = h.poll().await;
    assert!(r.row("A").is_none(), "quiet approval: absent");

    h.world.push_timeline("A", author_comment());
    let r = h.poll().await;
    assert_eq!(r.placed("A"), Some((ApprovedReplies, AuthorReplied)));
    assert_eq!(r.visible_ids(), ["B"], "A is not on the Needs you list");
    assert_eq!(r.counts().needs_you, 1);
    assert_eq!(r.counts().approved_replies, 1);
    assert_eq!(r.counts().awaiting_author, 5);
    assert_eq!(r.snap.hidden.len(), 12);
}

#[tokio::test]
async fn approved_replies_sit_in_the_hidden_list_after_awaiting_author_and_before_held() {
    let mut h = Harness::new().await;
    approve_a_at_its_head(&mut h);
    h.world.push_timeline("A", author_comment());
    let r = h.poll().await;
    let groups: Vec<QueueGroup> = r.snap.hidden.iter().map(|i| i.group.unwrap()).collect();
    let first = groups.iter().position(|g| *g == ApprovedReplies).unwrap();
    let last = groups.iter().rposition(|g| *g == ApprovedReplies).unwrap();
    assert_eq!(first, last);
    assert!(
        groups[..first].iter().all(|g| *g == AwaitingAuthor),
        "{groups:?}"
    );
    assert_eq!(first, 5, "after the five waiting rows");
    assert!(groups[first + 1..].iter().all(|g| *g != AwaitingAuthor));
    assert_eq!(groups[first + 1], Held, "{groups:?}");
}

#[tokio::test]
async fn every_other_cause_after_an_approval_brings_the_pr_to_needs_you_with_its_reason() {
    let user = |l: &str| json!({"login": l, "__typename": "User"});
    let cases: Vec<(&str, Value, QueueReason)> = vec![
        (
            "I was mentioned",
            json!({"__typename": "MentionedEvent", "actor": user(ME), "createdAt": AFTER_REVIEW}),
            MentionedYou,
        ),
        (
            "my review was dismissed",
            json!({"__typename": "ReviewDismissedEvent", "createdAt": AFTER_REVIEW,
                   "review": {"author": user(ME)}}),
            ReviewDismissed,
        ),
        (
            "it went from draft to ready",
            json!({"__typename": "ReadyForReviewEvent", "actor": user("alice"), "createdAt": AFTER_REVIEW}),
            ReadyAgain,
        ),
        (
            "a review was requested of me again",
            json!({"__typename": "ReviewRequestedEvent", "createdAt": AFTER_REVIEW,
                   "requestedReviewer": {"__typename": "User", "login": ME}}),
            ReviewRequestedAgain,
        ),
    ];
    for (label, node, reason) in cases {
        for with_reply in [false, true] {
            let mut h = Harness::new().await;
            approve_a_at_its_head(&mut h);
            if with_reply {
                h.world.push_timeline("A", author_comment());
            }
            h.world.push_timeline("A", node.clone());
            let r = h.poll().await;
            assert_eq!(
                r.placed("A"),
                Some((NeedsYou, reason)),
                "{label}, with_reply={with_reply}"
            );
            assert_eq!(r.counts().approved_replies, 0, "{label}");
            assert_eq!(r.counts().needs_you, 2, "{label}");
        }
    }
}

#[tokio::test]
async fn a_new_head_after_an_approved_reply_is_new_commits_in_needs_you() {
    let mut h = Harness::new().await;
    approve_a_at_its_head(&mut h);
    h.world.push_timeline("A", author_comment());
    assert_eq!(
        h.poll().await.placed("A"),
        Some((ApprovedReplies, AuthorReplied))
    );
    h.world.pr("A")["head"] = json!("sha-a-next");
    h.world.touch("A");
    let r = h.poll().await;
    assert_eq!(r.placed("A"), Some((NeedsYou, NewCommits)));
    assert_eq!(r.counts().approved_replies, 0);
}

#[tokio::test]
async fn a_mention_after_an_approved_reply_moves_it_to_needs_you_on_the_next_poll() {
    let mut h = Harness::new().await;
    approve_a_at_its_head(&mut h);
    h.world.push_timeline("A", author_comment());
    assert_eq!(
        h.poll().await.placed("A"),
        Some((ApprovedReplies, AuthorReplied))
    );
    h.world.push_timeline(
        "A",
        json!({"__typename": "MentionedEvent",
               "actor": {"login": ME, "__typename": "User"}, "createdAt": "2026-12-14T21:00:00Z"}),
    );
    h.world.pr("A")["updated_at"] = json!("2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("A"), Some((NeedsYou, MentionedYou)));
}

#[tokio::test]
async fn an_approved_reply_does_not_stay_quiet_when_its_facts_can_no_longer_be_read() {
    let mut h = Harness::new().await;
    approve_a_at_its_head(&mut h);
    h.world.push_timeline("A", author_comment());
    assert_eq!(
        h.poll().await.placed("A"),
        Some((ApprovedReplies, AuthorReplied))
    );
    // The PR moves again and every read fails: nothing can vouch for it.
    h.world.pr("A")["updated_at"] = json!("2026-12-15T13:00:00Z");
    h.world.no_facts = true;
    let r = h.poll().await;
    assert_eq!(r.placed("A").map(|p| p.0), Some(NeedsYou));
    assert_eq!(r.counts().approved_replies, 0);
}

#[tokio::test]
async fn an_unchanged_approved_reply_is_placed_again_without_moving_the_revision() {
    let mut h = Harness::new().await;
    approve_a_at_its_head(&mut h);
    h.world.push_timeline("A", author_comment());
    let first = h.poll().await;
    let rev = first.snap.curation.unwrap().revision;
    let second = h.poll().await;
    assert_eq!(second.placed("A"), Some((ApprovedReplies, AuthorReplied)));
    assert_eq!(second.snap.curation.unwrap().revision, rev);
}
