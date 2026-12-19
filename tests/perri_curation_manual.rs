//! The manual states of the curated queue (defer, ignore, hold, "show in Needs
//! you") end to end: a fake GitHub, the daemon's own ledger, and the closed
//! vocabulary an operator or a client sees.
//!
//! The world is the same synthetic 13-PR queue as `perri_curation_queue.rs`
//! (`tests/fixtures/perri_curation/queue_2026_12_15.json`).  Time is a
//! `FixedClock` the test holds: no test reads the machine's clock or zone.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as Span, Utc};
use chrono_tz::Tz;
use serde_json::{json, Value};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use nostromo::config::Config;
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_curation::audit::{AuditCause, AuditEntry, AuditEvent};
use nostromo::data::perri_curation::clock::FixedClock;
use nostromo::data::perri_curation::handle::{
    Applied, Command, HiddenStoreHandle, ManualStates, QueueOp, QueueOpError,
};
use nostromo::data::perri_curation::import::{self, ImportOutcome};
use nostromo::data::perri_curation::revision::RevisionTracker;
use nostromo::data::perri_curation::rules::{
    judge_manual, ManualVerdict, ResurfaceFacts, REREQUEST_SKEW,
};
use nostromo::data::perri_curation::store::{HiddenEntry, HOLDS_FILE, IMPORT_MARKER_FILE};
use nostromo::data::perri_curation::{
    ManualState, QueueCounts, QueueGroup, QueueReason, Resurface, SetBy, SetByKind,
};
use nostromo::data::perri_queue::{PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{
    apply_queue_op, render_with_suppression, republished_snapshot, PerriQueueNativeSource,
    QueueCaches, API_BASE_OVERRIDE, MAX_READ_BACKOFF_POLLS,
};
use nostromo::data::perri_suppress::SuppressStore;

const ME: &str = "operator";
const FIXTURE: &str = include_str!("fixtures/perri_curation/queue_2026_12_15.json");
const REPO: &str = "example-org/app";
const LATER: &str = "2026-12-15T12:00:00Z";
/// The clock when a test begins: after every `updated_at` in the fixture.
const START: &str = "2026-12-15T10:00:00Z";

// Numbers of the fixture's PRs.
const A: u64 = 101;
const B: u64 = 102;
const W1: u64 = 111;
const H1: u64 = 121;
const H2: u64 = 122;
const R1: u64 = 131;

fn ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn rfc(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ── The world ────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct World {
    prs: Vec<Value>,
    /// What the PrProbe read answers for a PR number: `(state, merged)`.
    probes: HashMap<u64, (&'static str, bool)>,
    /// PRs whose `/pulls/{n}` read (the head) fails with an HTTP 500.
    pulls_fail: HashSet<u64>,
    /// PRs whose PrActivity (timeline) read fails with an HTTP 500.
    activity_fail: HashSet<u64>,
}

impl World {
    fn load() -> Self {
        let v: Value = serde_json::from_str(FIXTURE).unwrap();
        World {
            prs: v["prs"].as_array().unwrap().clone(),
            probes: HashMap::new(),
            pulls_fail: HashSet::new(),
            activity_fail: HashSet::new(),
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

    fn touch(&mut self, id: &str) {
        self.pr(id)["updated_at"] = json!(LATER);
    }

    fn push_timeline(&mut self, id: &str, node: Value) {
        self.pr(id)["timeline"].as_array_mut().unwrap().push(node);
        self.touch(id);
    }

    /// The PR left every search and GitHub says it is `state`.
    fn finish(&mut self, id: &str, state: &'static str, merged: bool) {
        let n = self.pr(id)["number"].as_u64().unwrap();
        self.pr(id)["search"] = json!([]);
        self.pr(id)["state"] = json!("closed");
        self.probes.insert(n, (state, merged));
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
                        "draft": false,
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
            let pulls = if self.pulls_fail.contains(&n) {
                ResponseTemplate::new(500)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "head": {"sha": head, "ref": p["head_ref"]},
                    "state": p.get("state").and_then(|s| s.as_str()).unwrap_or("open"),
                    "merged_at": null,
                }))
            };
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/pulls/{n}")))
                .respond_with(pulls)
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
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/pulls/{n}/reviews")))
                .respond_with(ResponseTemplate::new(200).set_body_json(reviews))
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
            let runs = if p["ci"] == "unknown" {
                json!([])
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
            let activity = if self.activity_fail.contains(&n) {
                ResponseTemplate::new(500)
            } else {
                ResponseTemplate::new(200).set_body_json(self.activity(p))
            };
            Mock::given(method("POST"))
                .and(path("/graphql"))
                .and(body_string_contains("PrActivity"))
                .and(body_string_contains(format!("\"number\":{n}")))
                .respond_with(activity)
                .mount(server)
                .await;
        }

        for (n, (state, merged)) in &self.probes {
            Mock::given(method("POST"))
                .and(path("/graphql"))
                .and(body_string_contains("PrProbe"))
                .and(body_string_contains(format!("\"number\":{n}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "data": {"repository": {"pullRequest": {
                        "number": n,
                        "title": "gone",
                        "url": format!("https://github.com/{REPO}/pull/{n}"),
                        "isDraft": false,
                        "state": state,
                        "merged": merged,
                        "updatedAt": LATER,
                        "headRefOid": "sha-gone",
                        "headRefName": "gone",
                        "author": {"login": "carol", "__typename": "User"},
                    }}}
                })))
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
            let nodes: Vec<Value> = commits
                .iter()
                .map(|c| {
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
            pr["commits"] = json!({"totalCount": commits.len(), "nodes": nodes});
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
    clock: Arc<FixedClock>,
    dir: tempfile::TempDir,
    world: World,
}

impl Harness {
    async fn new() -> Self {
        Self::at(START, Tz::UTC).await
    }

    async fn at(now: &str, zone: Tz) -> Self {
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
        let clock = Arc::new(FixedClock::new(ts(now), zone));
        Harness {
            server,
            source: PerriQueueNativeSource::new(config),
            client,
            suppress,
            caches: QueueCaches {
                revision: RevisionTracker::load(&state),
                manual: ManualStates::load(&state, clock.clone()),
                ..Default::default()
            },
            clock,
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

    /// Apply one op the way the handle's run loop does.
    fn apply(&mut self, op: QueueOp) -> Result<(Applied, Rendered), QueueOpError> {
        self.apply_as(op, &SetBy::operator("test-mac"))
    }

    fn apply_as(
        &mut self,
        op: QueueOp,
        actor: &SetBy,
    ) -> Result<(Applied, Rendered), QueueOpError> {
        let (applied, rendered) = apply_queue_op(&mut self.caches, ME, &self.suppress, &op, actor)?;
        let snap = PrQueueSnapshot {
            items: rendered.visible,
            hidden: rendered.hidden,
            curation: Some(rendered.curation),
            ..Default::default()
        };
        Ok((applied, Rendered::new(snap, &self.world)))
    }

    fn ok(&mut self, op: QueueOp) -> (Applied, Rendered) {
        self.apply(op).expect("the op is accepted")
    }

    fn history(&self, number: u64) -> Vec<AuditEntry> {
        self.caches.manual.audit.history(REPO, number)
    }

    fn state_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("state")
    }

    fn audit_lines(&self) -> Vec<Value> {
        std::fs::read_to_string(self.state_dir().join("perri-queue-audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// Nothing the fake GitHub received since the last reset changes anything
    /// on GitHub: every request is a GET, or a GraphQL POST with no mutation.
    async fn assert_no_github_write(&self, when: &str) {
        for r in self.server.received_requests().await.unwrap() {
            let graphql_read = r.method.as_str() == "POST" && r.url.path() == "/graphql";
            assert!(
                r.method.as_str() == "GET" || graphql_read,
                "{when}: {} {}",
                r.method,
                r.url.path()
            );
            if graphql_read {
                let body = String::from_utf8_lossy(&r.body).to_lowercase();
                assert!(!body.contains("mutation"), "{when}: a GraphQL mutation");
            }
        }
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

    fn visible(&self, id: &str) -> bool {
        self.snap.items.iter().any(|i| self.ids[&i.number] == id)
    }

    fn counts(&self) -> QueueCounts {
        self.snap.curation.unwrap().counts
    }

    fn revision(&self) -> u64 {
        self.snap.curation.unwrap().revision
    }
}

use QueueGroup::*;
use QueueReason::*;

// ── The ops, as an operator would type them ──────────────────────────────────

fn defer(n: u64, reason: &str, to: Option<&str>, until: Option<&str>) -> QueueOp {
    QueueOp::Defer {
        repo: REPO.into(),
        number: n,
        reason: reason.into(),
        deferred_to: to.map(Into::into),
        until: until.map(Into::into),
        resurface_on_new_head: None,
    }
}

fn ignore(n: u64, reason: &str, until_head_changes: Option<bool>) -> QueueOp {
    QueueOp::Ignore {
        repo: REPO.into(),
        number: n,
        reason: reason.into(),
        until: None,
        until_head_changes,
    }
}

fn hold(n: u64, reason: &str) -> QueueOp {
    QueueOp::Hold {
        repo: REPO.into(),
        number: n,
        reason: reason.into(),
        until: None,
    }
}

fn unhide(n: u64) -> QueueOp {
    QueueOp::Unhide {
        repo: REPO.into(),
        number: n,
    }
}

fn refused(r: Result<(Applied, Rendered), QueueOpError>) -> QueueOpError {
    match r {
        Ok(_) => panic!("the op should have been refused"),
        Err(e) => e,
    }
}

fn is_invalid_args(e: QueueOpError) -> bool {
    e.code() == "invalid_args"
}

fn rerequest(at: &str) -> Value {
    json!({"__typename": "ReviewRequestedEvent", "createdAt": at,
           "requestedReviewer": {"__typename": "User", "login": ME}})
}

/// Dependabot retargets H1 to `version`: a new head and a moved `updated_at`.
fn retarget_h1(h: &mut Harness, version: &str, updated_at: &str) {
    let p = h.world.pr("H1");
    p["title"] = json!(format!("Bump left-pad from 1.4.2 to {version}"));
    p["head_ref"] = json!(format!("dependabot/npm_and_yarn/left-pad-{version}"));
    p["head"] = json!(format!("sha-h1-{version}-{updated_at}"));
    p["updated_at"] = json!(updated_at);
}

// ── Q2m-1: what brings a hidden PR back ──────────────────────────────────────

#[tokio::test]
async fn a_re_request_brings_back_an_ignore_that_a_new_head_would_not() {
    let mut h = Harness::new().await;
    h.poll().await;

    let (applied, _) = h.ok(ignore(B, "not my area", Some(false)));
    assert!(applied.changed);
    assert_eq!(applied.row_group, Ignored);

    // A new head does not bring it back: the operator said it should not.
    h.world.pr("B")["head"] = json!("sha-b-next");
    h.world.touch("B");
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(Ignored));

    // A request of me from before the ignore was set is old news.
    h.world
        .push_timeline("B", rerequest("2026-12-15T09:30:00Z"));
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(Ignored));

    // A request after it brings the PR back to Needs you, and says why.
    h.world
        .push_timeline("B", rerequest("2026-12-15T10:30:00Z"));
    h.world.pr("B")["updated_at"] = json!("2026-12-15T12:30:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
    let newest = &h.history(B)[0];
    assert_eq!(newest.event, AuditEvent::Resurfaced);
    assert_eq!(newest.cause, Some(AuditCause::Rerequested));
}

#[tokio::test]
async fn a_re_request_brings_back_a_defer_and_a_hold_too() {
    for (what, op) in [
        ("defer", defer(B, "ask later", None, None)),
        ("hold", hold(B, "parked")),
    ] {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        h.world
            .push_timeline("B", rerequest("2026-12-15T10:30:00Z"));
        let r = h.poll().await;
        assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou), "{what}");
        assert_eq!(h.history(B)[0].event, AuditEvent::Resurfaced, "{what}");
    }
}

#[tokio::test]
async fn a_rebase_keeps_the_operators_hold_and_a_newer_target_version_lifts_it_for_the_rule_to_judge(
) {
    let mut h = Harness::new().await;
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));

    h.ok(hold(H1, "waiting for the maintainer's release notes"));
    let r = h.poll().await;
    let facts = r.row("H1").unwrap().hidden.clone().unwrap();
    assert_eq!(facts.state, ManualState::Held);
    assert_eq!(facts.set_by.kind, SetByKind::Operator);

    // A rebase: a new head, the same target version.  The hold stays.
    h.world.pr("H1")["head"] = json!("sha-h1-rebased");
    h.world.touch("H1");
    let r = h.poll().await;
    assert_eq!(r.placed("H1").map(|p| p.0), Some(Held));
    let facts = r.row("H1").unwrap().hidden.clone().unwrap();
    assert_eq!(
        facts.set_by.kind,
        SetByKind::Operator,
        "still the manual hold"
    );
    assert_eq!(facts.reason, "waiting for the maintainer's release notes");

    // Retargeted to a newer version: the manual hold lifts, and the
    // dependabot rule holds it again as a major bump.
    retarget_h1(&mut h, "3.0.0", "2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("H1").map(|p| p.0), Some(Held));
    let facts = r.row("H1").unwrap().hidden.clone().unwrap();
    assert_eq!(facts.state, ManualState::Held);
    assert_eq!(facts.set_by.kind, SetByKind::Rule, "now held by the rule");
    assert!(facts.resurface_on.contains(&Resurface::TargetVersion));

    let history = h.history(H1);
    assert_eq!(history[0].event, AuditEvent::Set);
    assert_eq!(history[0].state, Some(ManualState::Held));
    assert_eq!(
        history[0].set_by.as_ref().map(|s| s.kind),
        Some(SetByKind::Rule)
    );
    assert_eq!(history[1].event, AuditEvent::Resurfaced);
    assert_eq!(history[1].cause, Some(AuditCause::TargetVersion));
    assert_eq!(history[2].event, AuditEvent::Set);
    assert_eq!(
        history[2].set_by.as_ref().map(|s| s.kind),
        Some(SetByKind::Operator)
    );
}

#[tokio::test]
async fn a_hidden_pr_that_merged_is_gone_from_every_group_within_one_poll_and_its_history_says_so()
{
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "not mine", None));
    h.ok(defer(W1, "someone else", Some("dave"), None));
    h.ok(hold(H1, "parked"));
    let r = h.poll().await;
    assert_eq!(r.counts().ignored, 1);
    assert_eq!(r.counts().deferred, 1);

    h.world.finish("B", "MERGED", true);
    h.world.finish("W1", "CLOSED", false);
    h.world.finish("H1", "MERGED", true);
    let r = h.poll().await;

    for id in ["B", "W1", "H1"] {
        assert!(r.row(id).is_none(), "{id} is in no group");
    }
    assert_eq!(r.counts().ignored, 0);
    assert_eq!(r.counts().deferred, 0);

    let retired = |n: u64| {
        let e = h.history(n)[0].clone();
        (e.event, e.cause)
    };
    assert_eq!(retired(B), (AuditEvent::Retired, Some(AuditCause::Merged)));
    assert_eq!(retired(W1), (AuditEvent::Retired, Some(AuditCause::Closed)));
    assert_eq!(retired(H1), (AuditEvent::Retired, Some(AuditCause::Merged)));
    assert!(h.caches.manual.store.entries().is_empty());
}

// ── Q2m-2: the clock ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_defer_comes_back_exactly_at_its_until() {
    let mut h = Harness::new().await;
    h.poll().await;
    let until = ts(START) + Span::hours(5);
    let (applied, _) = h.ok(defer(B, "after lunch", Some("dave"), Some(&rfc(until))));
    assert_eq!(applied.row_group, Deferred);

    h.clock.set(until - Span::seconds(1));
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((Deferred, ManualDefer)));

    h.clock.set(until);
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
    let newest = &h.history(B)[0];
    assert_eq!(newest.event, AuditEvent::Expired);
    assert_eq!(newest.cause, Some(AuditCause::Until));
}

#[tokio::test]
async fn a_defer_with_no_until_comes_back_after_seven_days() {
    let mut h = Harness::new().await;
    h.poll().await;
    let (_, r) = h.ok(defer(B, "later", None, None));
    let facts = r.row("B").unwrap().hidden.clone().unwrap();
    assert_eq!(facts.until, Some(ts(START) + Span::days(7)));

    h.clock.set(ts(START) + Span::days(7) - Span::seconds(1));
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(Deferred));

    h.clock.set(ts(START) + Span::days(7));
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
}

#[tokio::test]
async fn an_until_more_than_30_days_ahead_or_not_in_the_future_is_refused() {
    let mut h = Harness::new().await;
    h.poll().await;
    let now = ts(START);
    for (what, until) in [
        ("31 days", rfc(now + Span::days(31))),
        (
            "30 days and a second",
            rfc(now + Span::days(30) + Span::seconds(1)),
        ),
        ("now", rfc(now)),
        ("a second ago", rfc(now - Span::seconds(1))),
        ("yesterday as a date", "2026-12-14".to_owned()),
        ("not a date", "next tuesday".to_owned()),
    ] {
        let e = refused(h.apply(defer(B, "later", None, Some(&until))));
        assert!(is_invalid_args(e), "{what}: {e:?}");
    }
    assert!(
        h.caches.manual.store.entries().is_empty(),
        "nothing written"
    );

    // 30 days exactly is the limit, and allowed.
    let (applied, _) = h.ok(defer(B, "later", None, Some(&rfc(now + Span::days(30)))));
    assert!(applied.changed);
}

#[tokio::test]
async fn a_bare_date_is_midnight_in_the_clocks_zone() {
    // 2026-12-15T10:00Z is 05:00 in New York (EST) and 19:00 in Tokyo.
    for (zone, date, expect) in [
        (Tz::America__New_York, "2026-12-17", "2026-12-17T05:00:00Z"),
        (Tz::America__New_York, "2026-12-16", "2026-12-16T05:00:00Z"),
        (Tz::Asia__Tokyo, "2026-12-17", "2026-12-16T15:00:00Z"),
        (Tz::Asia__Tokyo, "2026-12-16", "2026-12-15T15:00:00Z"),
        (Tz::UTC, "2026-12-17", "2026-12-17T00:00:00Z"),
    ] {
        let mut h = Harness::at(START, zone).await;
        h.poll().await;
        let (_, r) = h.ok(defer(B, "later", None, Some(date)));
        let until = r.row("B").unwrap().hidden.clone().unwrap().until;
        assert_eq!(until, Some(ts(expect)), "{zone} {date}");
    }
}

#[tokio::test]
async fn a_bare_date_whose_midnight_has_passed_in_the_clocks_zone_is_refused() {
    // Today, 2026-12-15, began at 05:00Z in New York and at 15:00Z the day
    // before in Tokyo: both are already behind a 10:00Z clock.
    for zone in [Tz::America__New_York, Tz::Asia__Tokyo] {
        let mut h = Harness::at(START, zone).await;
        h.poll().await;
        let e = refused(h.apply(defer(B, "later", None, Some("2026-12-15"))));
        assert!(is_invalid_args(e), "{zone}");
    }
}

// ── Q2m-3: bounds ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_reason_longer_than_140_scalars_or_with_a_hidden_character_is_refused() {
    let mut h = Harness::new().await;
    h.poll().await;
    let long = "é".repeat(141);
    let line_break = "first line\nsecond line".to_owned();
    let tab = "a\tb".to_owned();
    let bidi = "looks fine\u{202E}but is not".to_owned();
    let separator = "one\u{2028}two".to_owned();
    for (what, reason) in [
        ("141 scalars", long.as_str()),
        ("a line break", line_break.as_str()),
        ("a tab", tab.as_str()),
        ("a bidi override", bidi.as_str()),
        ("a line separator", separator.as_str()),
        ("empty", ""),
        ("only spaces", "   "),
    ] {
        for op in [
            defer(B, reason, None, None),
            ignore(B, reason, None),
            hold(B, reason),
        ] {
            let verb = op.verb();
            let e = refused(h.apply(op));
            assert!(is_invalid_args(e), "{verb} with {what}: {e:?}");
        }
    }
    assert!(
        h.caches.manual.store.entries().is_empty(),
        "nothing written"
    );
}

#[tokio::test]
async fn a_reason_of_exactly_140_scalars_passes_even_when_they_are_multi_byte() {
    for ch in ["a", "é", "日", "🦀"] {
        let mut h = Harness::new().await;
        h.poll().await;
        let reason = ch.repeat(140);
        let (applied, r) = h.ok(ignore(B, &reason, None));
        assert!(applied.changed, "{ch}");
        assert_eq!(r.row("B").unwrap().hidden.as_ref().unwrap().reason, reason);
    }
}

#[tokio::test]
async fn a_reason_is_trimmed_before_it_is_measured_and_stored() {
    let mut h = Harness::new().await;
    h.poll().await;
    let padded = format!("  {}  ", "x".repeat(140));
    let (_, r) = h.ok(hold(B, &padded));
    assert_eq!(
        r.row("B").unwrap().hidden.as_ref().unwrap().reason,
        "x".repeat(140)
    );
}

#[tokio::test]
async fn deferred_to_is_a_github_login_of_up_to_39_characters() {
    let mut h = Harness::new().await;
    h.poll().await;
    let ok39 = format!("a-{}", "b".repeat(37));
    assert_eq!(ok39.len(), 39);
    let (_, r) = h.ok(defer(B, "later", Some(&ok39), None));
    assert_eq!(
        r.row("B")
            .unwrap()
            .hidden
            .as_ref()
            .unwrap()
            .deferred_to
            .as_deref(),
        Some(ok39.as_str())
    );

    for (what, to) in [
        ("40 characters", "c".repeat(40)),
        ("a space", "a b".to_owned()),
        ("an underscore", "a_b".to_owned()),
        ("empty", String::new()),
        ("only an @", "@".to_owned()),
        ("non-ascii", "dåve".to_owned()),
    ] {
        let e = refused(h.apply(defer(B, "later", Some(&to), None)));
        assert!(is_invalid_args(e), "{what}: {e:?}");
    }
}

#[tokio::test]
async fn a_leading_at_sign_on_deferred_to_is_dropped() {
    let mut h = Harness::new().await;
    h.poll().await;
    let (_, r) = h.ok(defer(B, "later", Some("@dave"), None));
    assert_eq!(
        r.row("B")
            .unwrap()
            .hidden
            .as_ref()
            .unwrap()
            .deferred_to
            .as_deref(),
        Some("dave")
    );
}

#[tokio::test]
async fn a_bad_pr_reference_is_invalid_args_and_an_unknown_pr_is_not_found() {
    let mut h = Harness::new().await;
    h.poll().await;
    let e = refused(h.apply(hold(0, "parked")));
    assert!(is_invalid_args(e));
    let e = refused(h.apply(QueueOp::Hold {
        repo: "not-a-repo".into(),
        number: 5,
        reason: "parked".into(),
        until: None,
    }));
    assert!(is_invalid_args(e));
    assert_eq!(refused(h.apply(hold(9999, "parked"))).code(), "not_found");
    assert_eq!(refused(h.apply(unhide(9999))).code(), "not_found");
}

// ── Q2m-4: two ops on one PR ─────────────────────────────────────────────────

#[tokio::test]
async fn the_later_op_wins_and_both_are_in_the_history() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(defer(B, "ask dave", Some("dave"), None));
    let (applied, r) = h.ok(ignore(B, "not mine after all", None));
    assert!(applied.changed);
    assert_eq!(applied.row_group, Ignored);
    assert_eq!(r.placed("B"), Some((Ignored, ManualIgnore)));
    let facts = r.row("B").unwrap().hidden.clone().unwrap();
    assert_eq!(facts.state, ManualState::Ignored);
    assert_eq!(facts.reason, "not mine after all");
    assert_eq!(facts.deferred_to, None);

    let history = h.history(B);
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].event, AuditEvent::Changed);
    assert_eq!(history[0].state, Some(ManualState::Ignored));
    assert_eq!(history[1].event, AuditEvent::Set);
    assert_eq!(history[1].state, Some(ManualState::Deferred));
    assert_eq!(h.caches.manual.store.entries().len(), 1, "one state per PR");
}

#[tokio::test]
async fn the_same_op_twice_changes_nothing_the_second_time() {
    let mut h = Harness::new().await;
    h.poll().await;
    let (first, _) = h.ok(hold(B, "parked on purpose"));
    assert!(first.changed);
    let (second, r) = h.ok(hold(B, "parked on purpose"));
    assert!(!second.changed);
    assert_eq!(second.revision, first.revision, "the queue did not change");
    assert_eq!(second.row_group, Held);
    assert_eq!(Some(r.revision()), first.revision);
    assert_eq!(h.history(B).len(), 1, "no second entry");

    // The same goes for defers and ignores.
    let (d1, _) = h.ok(defer(A, "later", Some("dave"), None));
    let (d2, _) = h.ok(defer(A, "later", Some("dave"), None));
    assert!(d1.changed && !d2.changed);
    assert_eq!(d1.revision, d2.revision);
    let (i1, _) = h.ok(ignore(W1, "no", None));
    let (i2, _) = h.ok(ignore(W1, "no", None));
    assert!(i1.changed && !i2.changed);
    assert_eq!(i1.revision, i2.revision);
}

#[tokio::test]
async fn a_changed_reason_is_a_change() {
    let mut h = Harness::new().await;
    h.poll().await;
    let (first, _) = h.ok(hold(B, "one"));
    let (second, _) = h.ok(hold(B, "two"));
    assert!(second.changed);
    assert!(second.revision > first.revision);
}

// ── Q2m-5: show in Needs you ─────────────────────────────────────────────────

#[tokio::test]
async fn unhide_on_a_row_waiting_on_its_author_shows_it_in_needs_you_for_this_head_only() {
    let mut h = Harness::new().await;
    let r = h.poll().await;
    assert_eq!(
        r.placed("W1"),
        Some((AwaitingAuthor, WaitingChangesRequested))
    );

    let (applied, r) = h.ok(unhide(W1));
    assert!(applied.changed);
    assert_eq!(applied.row_group, NeedsYou);
    assert_eq!(r.placed("W1"), Some((NeedsYou, ShownByHand)));
    assert!(r.visible("W1"));

    // It stays shown, poll after poll, while the head does not move.
    for _ in 0..2 {
        let r = h.poll().await;
        assert_eq!(r.placed("W1"), Some((NeedsYou, ShownByHand)));
    }
    let (again, _) = h.ok(unhide(W1));
    assert!(!again.changed, "asking twice changes nothing");

    // A new head: the hand-set state is cleared; the rules place it.
    h.world.pr("W1")["head"] = json!("sha-w1-next");
    h.world.touch("W1");
    let r = h.poll().await;
    assert_eq!(r.placed("W1"), Some((NeedsYou, NewCommits)));
    assert!(h.caches.manual.store.get(REPO, W1).is_none());
    let newest = &h.history(W1)[0];
    assert_eq!(newest.event, AuditEvent::Resurfaced);
    assert_eq!(newest.cause, Some(AuditCause::NewHead));
    assert!(h
        .history(W1)
        .iter()
        .any(|e| e.event == AuditEvent::Unhidden));
}

#[tokio::test]
async fn unhide_on_a_row_whose_checks_are_failing_has_no_effect_and_changes_nothing() {
    let mut h = Harness::new().await;
    let before = h.poll().await;
    assert_eq!(before.placed("R1"), Some((CiNotReady, ChecksFailing)));

    let e = refused(h.apply(unhide(R1)));
    assert_eq!(e, QueueOpError::NoEffectOnChecks);
    assert_eq!(e.code(), "no_effect_on_checks");

    let after = h.poll().await;
    assert_eq!(after.placed("R1"), Some((CiNotReady, ChecksFailing)));
    assert_eq!(after.revision(), before.revision());
    assert!(h.caches.manual.store.entries().is_empty());
    assert!(h.history(R1).is_empty());
}

#[tokio::test]
async fn unhide_on_a_rule_hold_is_accepted_and_the_row_stays_held() {
    let mut h = Harness::new().await;
    h.poll().await;
    let (applied, r) = h.ok(unhide(H1));
    assert!(!applied.changed);
    assert_eq!(applied.row_group, Held);
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));
    assert!(h.caches.manual.store.entries().is_empty());
}

#[tokio::test]
async fn unhide_clears_a_manual_ignore_defer_or_hold() {
    for (what, op) in [
        ("ignore", ignore(B, "no", None)),
        ("defer", defer(B, "later", None, None)),
        ("hold", hold(B, "parked")),
    ] {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        let (applied, r) = h.ok(unhide(B));
        assert!(applied.changed, "{what}");
        assert_eq!(applied.row_group, NeedsYou, "{what}");
        assert!(r.visible("B"), "{what}");
        assert!(h.caches.manual.store.get(REPO, B).is_none(), "{what}");
        assert_eq!(h.history(B)[0].event, AuditEvent::Unhidden, "{what}");
    }
}

#[tokio::test]
async fn a_manual_state_never_lifts_a_row_whose_checks_are_not_ready() {
    // R1 has failing checks: an ignore or hold on it leaves it in ci_not_ready.
    let mut h = Harness::new().await;
    h.poll().await;
    let (_, r) = h.ok(hold(R1, "parked"));
    assert_eq!(r.placed("R1").map(|p| p.0), Some(CiNotReady));
}

// ── Q2m-6: the one-time import ───────────────────────────────────────────────

const IMPORT_LINES: &str = concat!(
    r#"{"repo":"example-org/app","number":121,"head":"sha-h1","reason":"major bump, wait for notes","note":"see tracker"}"#,
    "\n",
    r#"{"repo":"example-org/app","number":122,"head_sha":"sha-h2","reason":"actions pin","note":""}"#,
    "\n",
    r#"{"repo":"example-org/app","number":123,"head":"sha-h3","note":"only a note"}"#,
    "\n",
    r#"{"repo":"example-org/app","number":124,"head":"sha-h4-old","reason":"moved on"}"#,
    "\n",
    r#"{"repo":"example-org/app","number":999,"head":"sha-gone","reason":"closed since"}"#,
    "\n",
    r#"{"repo":"example-org/app","number":998,"head":"sha-unreadable","reason":"unreadable"}"#,
    "\n",
    "this is not json\n",
    r#"{"repo":"example-org/app","head":"sha-no-number"}"#,
    "\n",
);

fn write_import_file(h: &Harness, text: &str) -> std::path::PathBuf {
    let p = h.dir.path().join("ignore.jsonl");
    std::fs::write(&p, text).unwrap();
    p
}

async fn run_import(h: &mut Harness) -> ImportOutcome {
    let dir = h.dir.path().to_path_buf();
    import::run(&h.client, ME, &mut h.caches, &dir).await
}

#[tokio::test]
async fn the_import_makes_live_ignores_of_current_lines_and_audits_the_rest() {
    let mut h = Harness::new().await;
    h.world.probes.insert(999, ("CLOSED", false));
    h.poll().await;
    let file = write_import_file(&h, IMPORT_LINES);
    let bytes_before = std::fs::read(&file).unwrap();
    let mtime_before = std::fs::metadata(&file).unwrap().modified().unwrap();

    let outcome = run_import(&mut h).await;
    assert_eq!(
        outcome,
        ImportOutcome {
            ran: true,
            imported: 3,
            skipped: 3,
            malformed: 2,
            over_limit: 0,
            waiting: false,
            retry: None,
        }
    );

    // The rows: the dependabot rule still holds them, the imported ignore is
    // what the row says about itself.
    let r = h.poll().await;
    assert_eq!(r.placed("H1"), Some((Held, HeldRuleMajor)));
    assert_eq!(r.placed("H2"), Some((Held, HeldRuleActions)));
    assert_eq!(r.placed("H3"), Some((Held, HeldRuleUnknownUpdate)));
    for (id, reason) in [
        ("H1", "major bump, wait for notes · see tracker"),
        ("H2", "actions pin"),
        ("H3", "only a note"),
    ] {
        let facts = r.row(id).unwrap().hidden.clone().unwrap();
        assert_eq!(facts.state, ManualState::Ignored, "{id}");
        assert_eq!(facts.reason, reason, "{id}");
        assert_eq!(facts.set_by.kind, SetByKind::Import, "{id}");
        assert!(facts.resurface_on.contains(&Resurface::NewHead), "{id}");
    }
    // H4's head moved and H5 had no line: the rule alone holds them.
    for id in ["H4", "H5"] {
        let facts = r.row(id).unwrap().hidden.clone().unwrap();
        assert_eq!(facts.set_by.kind, SetByKind::Rule, "{id}");
    }
    let notice = r.snap.curation.unwrap().import_notice.expect("a notice");
    assert_eq!(notice.imported, 3);

    // The audit: imported for the live ones, imported_skipped with a cause for
    // the others, and one counted entry for the lines that did not parse.
    let imported: Vec<_> = [H1, H2, 123]
        .iter()
        .map(|n| h.history(*n)[0].clone())
        .collect();
    assert!(imported.iter().all(|e| e.event == AuditEvent::Imported));
    let skipped = |n: u64| {
        let e = h.history(n)[0].clone();
        (e.event, e.cause)
    };
    assert_eq!(
        skipped(124),
        (AuditEvent::ImportedSkipped, Some(AuditCause::OutOfDate))
    );
    assert_eq!(
        skipped(999),
        (AuditEvent::ImportedSkipped, Some(AuditCause::Closed))
    );
    assert_eq!(
        skipped(998),
        (AuditEvent::ImportedSkipped, Some(AuditCause::Unreadable))
    );
    let counted: Vec<_> = h
        .audit_lines()
        .into_iter()
        .filter(|l| l["cause"] == "malformed")
        .collect();
    assert_eq!(counted.len(), 1);
    assert_eq!(counted[0]["event"], "imported_skipped");
    assert_eq!(counted[0]["count"], 2);
    // A skipped line made no live state.
    for n in [124, 999, 998] {
        assert!(h.caches.manual.store.get(REPO, n).is_none(), "{n}");
    }

    // Perri's file is read-only to us: same bytes, same mtime.
    assert_eq!(std::fs::read(&file).unwrap(), bytes_before);
    assert_eq!(
        std::fs::metadata(&file).unwrap().modified().unwrap(),
        mtime_before
    );
}

#[tokio::test]
async fn the_import_runs_once_and_never_reads_the_file_again() {
    let mut h = Harness::new().await;
    h.poll().await;
    let file = write_import_file(
        &h,
        "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"first\"}\n",
    );
    assert_eq!(run_import(&mut h).await.imported, 1);

    // The file changes; the marker says it was already imported.
    std::fs::write(
        &file,
        "{\"repo\":\"example-org/app\",\"number\":125,\"head\":\"sha-h5\",\"reason\":\"second\"}\n",
    )
    .unwrap();
    assert_eq!(run_import(&mut h).await, ImportOutcome::default());
    assert!(h.caches.manual.store.get(REPO, 125).is_none());
    assert!(h.caches.manual.store.get(REPO, H1).is_some());

    // And the marker survives a restart of the daemon's store.
    let state = h.state_dir();
    h.caches.manual = ManualStates::load(&state, h.clock.clone());
    assert_eq!(run_import(&mut h).await, ImportOutcome::default());
    assert!(h.caches.manual.store.get(REPO, 125).is_none());
}

#[tokio::test]
async fn a_missing_import_file_sets_no_marker_so_a_later_file_is_still_imported() {
    let mut h = Harness::new().await;
    h.poll().await;
    assert_eq!(run_import(&mut h).await, ImportOutcome::default());
    assert!(h.caches.manual.store.import_done().is_none());

    write_import_file(
        &h,
        "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"late\"}\n",
    );
    let outcome = run_import(&mut h).await;
    assert!(outcome.ran);
    assert_eq!(outcome.imported, 1);
}

#[tokio::test]
async fn a_symlinked_import_file_is_refused_and_not_followed() {
    let mut h = Harness::new().await;
    h.poll().await;
    let real = h.dir.path().join("elsewhere.jsonl");
    std::fs::write(
        &real,
        "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"x\"}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&real, h.dir.path().join("ignore.jsonl")).unwrap();

    assert_eq!(run_import(&mut h).await, ImportOutcome::default());
    assert!(h.caches.manual.store.entries().is_empty());
    assert!(h.caches.manual.store.import_done().is_none());
}

#[tokio::test]
async fn the_import_reads_at_most_50_lines_and_counts_the_rest() {
    let mut h = Harness::new().await;
    h.poll().await;
    let mut text = String::new();
    for _ in 0..53 {
        text.push_str(
            "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"r\"}\n",
        );
    }
    write_import_file(&h, &text);
    let outcome = run_import(&mut h).await;
    assert_eq!(outcome.over_limit, 3);
    assert!(outcome.imported >= 1);
    let counted: Vec<_> = h
        .audit_lines()
        .into_iter()
        .filter(|l| l["cause"] == "over_limit")
        .collect();
    assert_eq!(counted.len(), 1);
    assert_eq!(counted[0]["count"], 3);
}

#[tokio::test]
async fn text_an_import_line_carries_cannot_hide_characters_in_a_reason() {
    let mut h = Harness::new().await;
    h.poll().await;
    write_import_file(
        &h,
        "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"fine\\u202Etext\\nnext\"}\n",
    );
    run_import(&mut h).await;
    let reason = h.caches.manual.store.get(REPO, H1).unwrap().reason.clone();
    assert!(!reason.contains('\u{202E}'));
    assert!(!reason.contains('\n'));
    assert!(reason.contains("fine"));
}

// ── Q2m-8: the audit log and the files ───────────────────────────────────────

const AUDIT_KEYS: [&str; 13] = [
    "cause",
    "count",
    "deferred_to",
    "event",
    "head_sha",
    "number",
    "reason",
    "reason_code",
    "repo",
    "resurface_on",
    "set_by",
    "state",
    "ts",
];

#[tokio::test]
async fn every_kind_of_audit_line_carries_exactly_the_same_13_keys() {
    let mut h = Harness::new().await;
    h.world.probes.insert(999, ("CLOSED", false));
    h.poll().await;

    h.ok(ignore(B, "not mine", None));
    h.ok(defer(
        B,
        "after lunch",
        Some("dave"),
        Some(&rfc(ts(START) + Span::hours(1))),
    ));
    h.ok(unhide(W1));
    h.ok(ignore(A, "not mine", Some(false)));
    h.ok(hold(H1, "parked"));
    h.world
        .push_timeline("A", rerequest("2026-12-15T10:30:00Z"));
    h.world.finish("H1", "MERGED", true);
    h.poll().await; // resurfaced (A), retired (H1)

    h.clock.set(ts(START) + Span::hours(2));
    h.poll().await; // expired (B)

    write_import_file(
        &h,
        "{\"repo\":\"example-org/app\",\"number\":122,\"head\":\"sha-h2\",\"reason\":\"r\"}\n\
         {\"repo\":\"example-org/app\",\"number\":999,\"head\":\"sha-gone\",\"reason\":\"r\"}\n\
         garbage\n",
    );
    run_import(&mut h).await;

    let lines = h.audit_lines();
    let mut events: Vec<String> = lines
        .iter()
        .map(|l| l["event"].as_str().unwrap().to_owned())
        .collect();
    events.sort();
    events.dedup();
    assert_eq!(
        events,
        [
            "changed",
            "expired",
            "imported",
            "imported_skipped",
            "resurfaced",
            "retired",
            "set",
            "unhidden"
        ]
    );
    for line in &lines {
        let mut keys: Vec<&str> = line
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, AUDIT_KEYS, "{line}");
    }
}

#[tokio::test]
async fn audit_entries_older_than_90_days_are_pruned_and_newer_ones_kept() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "old", None));
    h.clock.set(ts(START) + Span::days(30));
    h.ok(ignore(A, "newer", None));

    // 91 days after the first entry, 61 after the second.
    h.clock.set(ts(START) + Span::days(91));
    h.poll().await;
    assert!(h.history(B).is_empty(), "past 90 days: gone");
    assert_eq!(h.history(A).len(), 1, "within 90 days: kept");
    let on_disk = h.audit_lines();
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0]["number"], A);
    // The state itself is not the audit's to expire.
    assert!(h.caches.manual.store.get(REPO, B).is_some());
}

#[tokio::test]
async fn the_audit_and_holds_files_are_private_to_the_operator() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "r", None));
    for name in ["perri-queue-audit.jsonl", "perri-queue-holds.json"] {
        let mode = std::fs::metadata(h.state_dir().join(name))
            .unwrap_or_else(|e| panic!("{name}: {e}"))
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

#[tokio::test]
async fn manual_states_survive_a_restart() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(defer(B, "later", Some("dave"), None));
    h.ok(hold(A, "parked"));

    let state = h.state_dir();
    h.caches.manual = ManualStates::load(&state, h.clock.clone());
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((Deferred, ManualDefer)));
    assert_eq!(r.placed("A"), Some((Held, ManualHold)));
    assert_eq!(h.history(B).len(), 1, "the audit survived too");
}

// ── Q2m-9: nothing is written to GitHub ──────────────────────────────────────

#[tokio::test]
async fn defer_ignore_hold_unhide_and_import_write_nothing_to_github() {
    let mut h = Harness::new().await;
    h.world.probes.insert(999, ("CLOSED", false));
    h.poll().await;
    h.assert_no_github_write("first poll").await;

    h.ok(defer(B, "later", Some("dave"), None));
    h.ok(ignore(A, "no", None));
    h.ok(hold(H1, "parked"));
    h.ok(unhide(W1));
    h.ok(unhide(B));
    h.assert_no_github_write("ops").await;

    write_import_file(
        &h,
        "{\"repo\":\"example-org/app\",\"number\":122,\"head\":\"sha-h2\",\"reason\":\"r\"}\n\
         {\"repo\":\"example-org/app\",\"number\":999,\"head\":\"sha-gone\",\"reason\":\"r\"}\n",
    );
    run_import(&mut h).await;
    h.assert_no_github_write("import").await;

    h.world.finish("A", "MERGED", true);
    h.poll().await;
    h.assert_no_github_write("poll with a retirement").await;
    let requests = h.server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .any(|r| String::from_utf8_lossy(&r.body).contains("PrProbe")),
        "the retirement was a read"
    );
}

// ── Q2m-10: what the logs may say ────────────────────────────────────────────

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogWriter;
    fn make_writer(&'a self) -> LogWriter {
        LogWriter(self.0.clone())
    }
}

#[tokio::test]
async fn logs_carry_closed_words_and_counts_never_a_reason_a_title_or_a_login() {
    let mut h = Harness::new().await;
    h.world.probes.insert(999, ("CLOSED", false));
    h.poll().await;
    let title = h.world.pr("B")["title"].as_str().unwrap().to_owned();

    let logs = LogBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("nostromo=trace"))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    h.ok(defer(B, "SECRET-REASON-defer", Some("mallory-9"), None));
    h.ok(ignore(A, "SECRET-REASON-ignore", None));
    h.ok(hold(H1, "SECRET-REASON-hold"));
    h.ok(unhide(W1));
    let _ = h.apply(hold(B, &"SECRET-REASON-too-long ".repeat(10)));
    write_import_file(
        &h,
        "{\"repo\":\"example-org/app\",\"number\":122,\"head\":\"sha-h2\",\"reason\":\"SECRET-REASON-import\",\"note\":\"SECRET-NOTE\"}\n\
         {\"repo\":\"example-org/app\",\"number\":999,\"head\":\"sha-gone\",\"reason\":\"SECRET-REASON-closed\"}\n",
    );
    run_import(&mut h).await;
    h.world.finish("B", "MERGED", true);
    h.poll().await;

    let text = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(!text.is_empty(), "the capture works");
    for secret in ["SECRET-", "mallory-9", title.as_str(), "bob"] {
        assert!(
            !text.contains(secret),
            "the logs contain {secret:?}:\n{text}"
        );
    }
}

// ── The handle ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_handle_answers_through_the_run_loop_and_says_perri_off_without_one() {
    let mut h = Harness::new().await;
    h.poll().await;
    let (handle, mut rx) = HiddenStoreHandle::channel("test-mac");
    assert_eq!(handle.operator_label(), "test-mac");

    let actor = SetBy::operator(handle.operator_label());
    let apply = handle.apply(hold(B, "parked"), actor.clone());
    let history = async {
        // The run loop: take a command, apply it the way the source does, reply.
        match rx.recv().await.expect("a command") {
            Command::Apply { op, actor, reply } => {
                let answer = apply_queue_op(&mut h.caches, ME, &h.suppress, &op, &actor)
                    .map(|(applied, _)| applied);
                let _ = reply.send(answer);
            }
            Command::History { .. } | Command::Sync { .. } | Command::MirrorLost => {
                panic!("an apply was sent")
            }
        }
    };
    let (applied, ()) = tokio::join!(apply, history);
    let applied = applied.expect("accepted");
    assert!(applied.changed);
    assert_eq!(applied.row_group, Held);

    let ask = handle.history(REPO, B);
    let serve = async {
        if let Some(Command::History {
            repo,
            number,
            reply,
        }) = rx.recv().await
        {
            let _ = reply.send(Ok(h.caches.manual.audit.history(&repo, number)));
        }
    };
    let (entries, ()) = tokio::join!(ask, serve);
    let entries = entries.expect("history");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].event, AuditEvent::Set);

    // A refused op comes back as its code.
    let refusal = handle.apply(hold(B, ""), actor.clone());
    let serve = async {
        if let Some(Command::Apply { op, actor, reply }) = rx.recv().await {
            let answer = apply_queue_op(&mut h.caches, ME, &h.suppress, &op, &actor)
                .map(|(applied, _)| applied);
            let _ = reply.send(answer);
        }
    };
    let (refusal, ()) = tokio::join!(refusal, serve);
    assert_eq!(refusal.unwrap_err().code(), "invalid_args");

    // No run loop: perri is off.
    drop(rx);
    assert_eq!(
        handle.apply(hold(B, "again"), actor).await.unwrap_err(),
        QueueOpError::PerriOff
    );
    assert_eq!(
        handle.history(REPO, B).await.unwrap_err(),
        QueueOpError::PerriOff
    );
}

// ── Who set it ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_row_and_the_history_say_who_set_the_state() {
    let mut h = Harness::new().await;
    h.poll().await;
    let (_, r) = h
        .apply_as(hold(B, "parked"), &SetBy::perri("focus-7"))
        .expect("accepted");
    let facts = r.row("B").unwrap().hidden.clone().unwrap();
    assert_eq!(facts.set_by, SetBy::perri("focus-7"));
    assert_eq!(facts.set_at, Some(ts(START)));
    let by = h.history(B)[0].set_by.clone().unwrap();
    assert_eq!(by.kind, SetByKind::Perri);
    assert_eq!(by.label, "focus-7");

    // The same op by someone else is a change, not a repeat.
    let (applied, _) = h
        .apply_as(hold(B, "parked"), &SetBy::operator("test-mac"))
        .expect("accepted");
    assert!(applied.changed);
}

#[tokio::test]
async fn a_manual_state_is_counted_and_a_deferred_row_is_in_the_deferred_group() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(defer(B, "later", None, None));
    h.ok(ignore(A, "no", None));
    h.ok(hold(W1, "parked"));
    let r = h.poll().await;
    let c = r.counts();
    assert_eq!((c.deferred, c.ignored), (1, 1));
    assert_eq!(c.needs_you, 0);
    assert_eq!(c.held, 6, "five by rule and one by hand");
    assert_eq!(c.awaiting_author, 4);
    assert!(!r.visible("A") && !r.visible("B"));
}

#[tokio::test]
async fn an_op_changes_the_revision_and_a_poll_that_changes_nothing_does_not() {
    let mut h = Harness::new().await;
    let before = h.poll().await.revision();
    let (applied, _) = h.ok(hold(B, "parked"));
    assert!(applied.revision.unwrap() > before);
    let after = h.poll().await.revision();
    assert_eq!(Some(after), applied.revision);
}

// ── a state whose PR left the ledger but is still open ───────────────────────

/// GraphQL probes the last poll sent for `number`.
async fn probes_of(h: &Harness, number: u64) -> usize {
    h.server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/graphql")
        .filter(|r| {
            let body = String::from_utf8_lossy(&r.body);
            body.contains("PrProbe") && body.contains(&format!("\"number\":{number}"))
        })
        .count()
}

#[tokio::test]
async fn a_state_whose_pr_left_the_list_but_is_still_open_is_kept_and_probed_once() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "not mine", None));

    // B is no longer listed for me (someone else approved it), but it is open.
    let n = h.world.pr("B")["number"].as_u64().unwrap();
    h.world.pr("B")["search"] = json!([]);
    h.world.probes.insert(n, ("OPEN", false));
    let r = h.poll().await;
    assert!(r.row("B").is_none(), "B is not listed");
    assert_eq!(probes_of(&h, B).await, 1, "one probe finds out it is open");
    assert!(
        h.caches.manual.store.get(REPO, B).is_some(),
        "its state stays"
    );

    h.poll().await;
    assert_eq!(
        probes_of(&h, B).await,
        0,
        "not probed again while it stays away"
    );
    assert!(h.caches.manual.store.get(REPO, B).is_some());

    // Listed again: the ignore still applies.
    h.world.pr("B")["search"] = json!(["needs"]);
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((Ignored, ManualIgnore)));
}

// ── Perri round 1: shared helpers ────────────────────────────────────────────

/// "Restart the daemon": the stores are rebuilt from what is on disk.
fn restart(h: &mut Harness) {
    let state = h.state_dir();
    h.caches.manual = ManualStates::load(&state, h.clock.clone());
}

/// The holds file is garbage: torn, or written by something else.
fn corrupt_holds_file(h: &Harness) {
    std::fs::create_dir_all(h.state_dir()).unwrap();
    std::fs::write(
        h.state_dir().join(HOLDS_FILE),
        b"\x00\xff{ \"entries\": [ {\"repo\": torn",
    )
    .unwrap();
}

/// Make saving the holds file fail, even for root: a non-empty directory sits
/// where the file goes, so the atomic rename onto it cannot succeed.
fn break_saving(h: &Harness) {
    let p = h.state_dir().join(HOLDS_FILE);
    let _ = std::fs::remove_file(&p);
    std::fs::create_dir_all(p.join("in-the-way")).unwrap();
}

fn mend_saving(h: &Harness) {
    std::fs::remove_dir_all(h.state_dir().join(HOLDS_FILE)).unwrap();
}

/// A defer told not to come back on a new head.
fn defer_staying(n: u64) -> QueueOp {
    QueueOp::Defer {
        repo: REPO.into(),
        number: n,
        reason: "ask later".into(),
        deferred_to: None,
        until: None,
        resurface_on_new_head: Some(false),
    }
}

/// A new head for `id`: pushed, and `updated_at` moved.
fn push_new_head(h: &mut Harness, id: &str, head: &str) {
    h.world.pr(id)["head"] = json!(head);
    h.world.touch(id);
}

/// A state as an older daemon, or a test, could have written it.
fn manual_entry(state: ManualState, head: &str, resurface_on_new_head: bool) -> HiddenEntry {
    HiddenEntry {
        repo: REPO.into(),
        number: B,
        state,
        reason: "r".into(),
        deferred_to: None,
        set_by: SetBy::operator("test-mac"),
        set_at: ts(START) - Span::hours(1),
        head_sha: head.into(),
        until: None,
        resurface_on_new_head,
        target_version: None,
    }
}

const B_IMPORT_LINE: &str =
    "{\"repo\":\"example-org/app\",\"number\":102,\"head\":\"sha-b\",\"reason\":\"not mine\"}\n";

// ── Perri round 1: a corrupt store never brings back what was cleared ────────

#[tokio::test]
async fn an_unhidden_row_stays_shown_when_the_store_is_corrupted_and_the_import_is_offered_again() {
    let mut h = Harness::new().await;
    h.poll().await;
    write_import_file(&h, B_IMPORT_LINE);
    let first = run_import(&mut h).await;
    assert!(first.ran);
    assert_eq!(first.imported, 1);
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((Ignored, ManualIgnore)));

    // The operator shows it in Needs you.
    let (applied, r) = h.ok(unhide(B));
    assert_eq!(applied.row_group, NeedsYou);
    assert!(r.visible("B"));

    // The store is torn, the daemon restarts, Perri's file is still there.
    corrupt_holds_file(&h);
    restart(&mut h);
    assert_eq!(run_import(&mut h).await, ImportOutcome::default());

    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
    assert!(h.caches.manual.store.get(REPO, B).is_none());
}

#[tokio::test]
async fn the_import_marker_survives_a_corrupt_holds_file() {
    let mut h = Harness::new().await;
    h.poll().await;
    write_import_file(&h, B_IMPORT_LINE);
    assert_eq!(run_import(&mut h).await.imported, 1);

    corrupt_holds_file(&h);
    restart(&mut h);

    assert!(h.caches.manual.store.unreadable());
    let done = h
        .caches
        .manual
        .store
        .import_done()
        .expect("the marker is still there");
    assert_eq!(done.imported, 1, "the real marker, not a stand-in");
    assert!(h.state_dir().join(IMPORT_MARKER_FILE).exists());
}

#[tokio::test]
async fn a_corrupt_store_with_no_marker_never_runs_the_import() {
    let mut h = Harness::new().await;
    h.poll().await;
    corrupt_holds_file(&h);
    restart(&mut h);
    assert!(h.caches.manual.store.unreadable());

    write_import_file(&h, B_IMPORT_LINE);
    let outcome = run_import(&mut h).await;
    assert!(!outcome.ran);
    assert_eq!(outcome, ImportOutcome::default());
    assert!(h.caches.manual.store.entries().is_empty());
    assert!(h.history(B).is_empty(), "the line was not even read");

    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
}

// ── Perri round 1: a row whose head is unknown is never hidden ───────────────

#[tokio::test]
async fn a_row_whose_head_cannot_be_read_cannot_be_deferred_ignored_or_held_and_is_shown_when_its_head_moves(
) {
    let mut h = Harness::new().await;
    h.world.pulls_fail.insert(B);
    let r = h.poll().await;
    assert!(r.visible("B"), "an unreadable head does not hide the row");

    for (what, op) in [
        ("ignore", ignore(B, "not my area", None)),
        ("defer", defer(B, "later", None, None)),
        ("hold", hold(B, "parked")),
    ] {
        let e = refused(h.apply(op));
        assert_eq!(e, QueueOpError::HeadUnknown, "{what}");
        assert_eq!(e.code(), "head_unknown", "{what}");
    }
    assert!(h.caches.manual.store.entries().is_empty(), "nothing stored");
    assert!(h.history(B).is_empty());

    // The checks run in order: bad arguments, then no such PR, then the head.
    assert!(is_invalid_args(refused(h.apply(ignore(B, "", None)))));
    assert_eq!(
        refused(h.apply(ignore(9999, "x", None))).code(),
        "not_found"
    );

    // Showing a row is never refused for want of a head.
    let (applied, r) = h.ok(unhide(B));
    assert!(!applied.changed);
    assert_eq!(applied.row_group, NeedsYou);
    assert!(r.visible("B"));

    // The head is readable again, and it has moved: the row is shown.
    h.world.pulls_fail.remove(&B);
    push_new_head(&mut h, "B", "sha-b-next");
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
    assert!(h.caches.manual.store.entries().is_empty());

    // With a head known, the same op is accepted.
    let (applied, _) = h.ok(ignore(B, "not my area", None));
    assert!(applied.changed);
    assert_eq!(applied.row_group, Ignored);
}

#[tokio::test]
async fn a_state_an_older_daemon_stored_with_no_head_is_cleared_when_the_head_is_known() {
    for (what, state) in [
        ("ignore", ManualState::Ignored),
        ("defer", ManualState::Deferred),
    ] {
        let mut h = Harness::new().await;
        h.poll().await;
        let mut e = manual_entry(state, "", true);
        e.until = Some(ts(START) + Span::days(7));
        h.caches.manual.put(e).expect("saved");

        let r = h.poll().await;
        assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou), "{what}");
        assert!(r.visible("B"), "{what}");
        assert!(h.caches.manual.store.get(REPO, B).is_none(), "{what}");
        let newest = &h.history(B)[0];
        assert_eq!(newest.event, AuditEvent::Resurfaced, "{what}");
        assert_eq!(newest.cause, Some(AuditCause::NewHead), "{what}");
    }
}

#[tokio::test]
async fn a_hold_stored_with_no_head_stays_a_hold_because_a_hold_ignores_the_head() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.caches
        .manual
        .put(manual_entry(ManualState::Held, "", false))
        .expect("saved");
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((Held, ManualHold)));
}

// ── Perri round 1: the head alone decides, a table ───────────────────────────

const NEW_HEAD: ManualVerdict = ManualVerdict::Cleared(AuditEvent::Resurfaced, AuditCause::NewHead);
const APPLIES: ManualVerdict = ManualVerdict::Applies;
const IN_DOUBT: ManualVerdict = ManualVerdict::InDoubt;

/// What a quiet PR reports: nothing happened but the head.  The timeline read
/// is current, so `updated_at` (set well before any state in these tests) does
/// not matter until a test makes the read stale.
fn quiet_facts(head: &str) -> ResurfaceFacts<'_> {
    ResurfaceFacts {
        now: ts(START),
        head_sha: head,
        requests: &[],
        mentions: &[],
        requests_fresh: true,
        listed_requested: false,
        updated_at: Some(ts(START) - Span::hours(3)),
        target_version: None,
    }
}

#[test]
fn with_nothing_else_going_on_the_stored_and_current_heads_alone_decide_the_verdict() {
    // (stored head, current head), in the order each row's verdicts are listed.
    let heads = [
        ("", ""),
        ("", "sha-1"),
        ("", "sha-2"),
        ("sha-1", ""),
        ("sha-1", "sha-1"),
        ("sha-1", "sha-2"),
    ];
    // (state, comes back on a new head, the verdict for each pair of heads)
    let table: [(ManualState, bool, [ManualVerdict; 6]); 8] = [
        // A defer or ignore that comes back on a new head: an unknown current
        // head is doubt (shown); a known one that differs from the stored one
        // (an empty stored head differs from any) clears it.
        (
            ManualState::Deferred,
            true,
            [IN_DOUBT, NEW_HEAD, NEW_HEAD, IN_DOUBT, APPLIES, NEW_HEAD],
        ),
        (
            ManualState::Ignored,
            true,
            [IN_DOUBT, NEW_HEAD, NEW_HEAD, IN_DOUBT, APPLIES, NEW_HEAD],
        ),
        // One told not to come back on a new head ignores the head.
        (ManualState::Deferred, false, [APPLIES; 6]),
        (ManualState::Ignored, false, [APPLIES; 6]),
        // A hold survives any head.
        (ManualState::Held, true, [APPLIES; 6]),
        (ManualState::Held, false, [APPLIES; 6]),
        // "Shown by hand" is cleared by a known head that differs from a known
        // stored one, and is never in doubt: it only ever lifts a row, so an
        // unknown head costs nothing.  An empty stored head is not a change for
        // it (clearing on a guess would hide the row again): the daemon stores
        // the head into the state once it can read it, so a later, different
        // head clears it.
        (
            ManualState::ShownByHand,
            true,
            [APPLIES, APPLIES, APPLIES, APPLIES, APPLIES, NEW_HEAD],
        ),
        (ManualState::ShownByHand, false, [APPLIES; 6]),
    ];
    for (state, ron, expected) in table {
        for ((stored, current), want) in heads.iter().zip(expected) {
            let got = judge_manual(&manual_entry(state, stored, ron), &quiet_facts(current));
            assert_eq!(
                got, want,
                "{state:?}, comes back on a new head: {ron}, stored {stored:?}, current {current:?}"
            );
        }
    }
}

#[test]
fn the_re_request_margin_is_two_minutes() {
    assert_eq!(REREQUEST_SKEW, Span::minutes(2));
}

// ── A mention of the operator clears a defer, an ignore and a hold ───────────

const MENTIONED_YOU: ManualVerdict =
    ManualVerdict::Cleared(AuditEvent::Resurfaced, AuditCause::MentionedYou);

/// When the one mention in the timeline was made, against `set_at`.
#[derive(Debug, Clone, Copy)]
enum Mention {
    Nothing,
    TenMinutesBefore,
    TwoMinutesBefore,
    OneMinuteBefore,
    SameInstant,
    After,
    TimeUnreadable,
}

impl Mention {
    fn at(self, set_at: DateTime<Utc>) -> Vec<Option<DateTime<Utc>>> {
        match self {
            Mention::Nothing => vec![],
            Mention::TenMinutesBefore => vec![Some(set_at - Span::minutes(10))],
            Mention::TwoMinutesBefore => vec![Some(set_at - Span::minutes(2))],
            Mention::OneMinuteBefore => vec![Some(set_at - Span::minutes(1))],
            Mention::SameInstant => vec![Some(set_at)],
            Mention::After => vec![Some(set_at + Span::hours(1))],
            Mention::TimeUnreadable => vec![None],
        }
    }

    /// Later than the state, the 2-minute margin included.
    fn counts(self) -> bool {
        matches!(
            self,
            Mention::OneMinuteBefore | Mention::SameInstant | Mention::After
        )
    }
}

#[test]
fn a_mention_after_the_state_clears_a_defer_an_ignore_and_a_hold_and_nothing_else_does() {
    let mentions = [
        Mention::Nothing,
        Mention::TenMinutesBefore,
        Mention::TwoMinutesBefore,
        Mention::OneMinuteBefore,
        Mention::SameInstant,
        Mention::After,
        Mention::TimeUnreadable,
    ];
    // (what the daemon knows, the PR's head now, the timeline read is fresh,
    // the review-requested search lists the PR, the PR's `updated_at` as an
    // offset from `set_at`: `None` is unknown)
    let worlds = [
        (
            "head known and unchanged, fresh read",
            "sha-1",
            true,
            false,
            None,
        ),
        (
            "stale read, PR not listed, changed after the state was set",
            "sha-1",
            false,
            false,
            Some(Span::hours(1)),
        ),
        (
            "stale read, PR not listed, when it changed unknown",
            "sha-1",
            false,
            false,
            None,
        ),
        (
            "stale read, PR not listed, nothing touched it since the state was set",
            "sha-1",
            false,
            false,
            Some(-Span::minutes(10)),
        ),
        (
            "stale read, PR listed as requested",
            "sha-1",
            false,
            true,
            Some(-Span::minutes(10)),
        ),
        ("head unreadable", "", true, false, None),
    ];
    for state in [
        ManualState::Deferred,
        ManualState::Ignored,
        ManualState::Held,
        ManualState::ShownByHand,
    ] {
        for (world, head, fresh, listed, updated) in worlds {
            for mention in mentions {
                let entry = manual_entry(state, "sha-1", true);
                let mentions = mention.at(entry.set_at);
                let updated_at = updated.map(|d| entry.set_at + d);
                let got = judge_manual(
                    &entry,
                    &ResurfaceFacts {
                        now: ts(START),
                        head_sha: head,
                        requests: &[],
                        mentions: &mentions,
                        requests_fresh: fresh,
                        listed_requested: listed,
                        updated_at,
                        target_version: None,
                    },
                );
                // What is in doubt when no mention clears the state: an
                // unreadable mention time, a stale read of a PR the search
                // lists or that changed after the state was set (or whose
                // change time is unknown), and, for a state that comes back on
                // a new head, a head that cannot be read.
                let changed_since = updated.is_none_or(|d| d > -Span::minutes(2));
                let in_doubt = matches!(mention, Mention::TimeUnreadable)
                    || (!fresh && (listed || changed_since))
                    || (head.is_empty() && state != ManualState::Held);
                let want = if state == ManualState::ShownByHand {
                    // It only ever lifts a row: a mention neither clears it
                    // nor puts it in doubt.
                    APPLIES
                } else if mention.counts() {
                    MENTIONED_YOU
                } else if in_doubt {
                    IN_DOUBT
                } else {
                    APPLIES
                };
                assert_eq!(got, want, "{state:?}, {world}, mention: {mention:?}");
            }
        }
    }
}

#[test]
fn a_mention_is_measured_from_the_earlier_of_set_at_and_now() {
    // The state says it was set an hour from now (a clock that ran ahead).
    // A mention is judged against now, so one a minute ago counts and one ten
    // minutes ago does not.
    let mut entry = manual_entry(ManualState::Deferred, "sha-1", true);
    entry.set_at = ts(START) + Span::hours(1);
    for (mention, want) in [
        (ts(START) - Span::minutes(1), MENTIONED_YOU),
        (ts(START) - Span::minutes(10), APPLIES),
    ] {
        let mentions = [Some(mention)];
        let got = judge_manual(
            &entry,
            &ResurfaceFacts {
                mentions: &mentions,
                ..quiet_facts("sha-1")
            },
        );
        assert_eq!(got, want, "mention at {mention}");
    }
}

// ── Perri round 2: a read that is not current, a table ───────────────────────

const REREQUESTED: ManualVerdict =
    ManualVerdict::Cleared(AuditEvent::Resurfaced, AuditCause::Rerequested);

const EVERY_STATE: [ManualState; 4] = [
    ManualState::Deferred,
    ManualState::Ignored,
    ManualState::Held,
    ManualState::ShownByHand,
];

#[test]
fn a_timeline_read_that_is_not_current_shows_a_defer_an_ignore_and_a_hold_unless_nothing_touched_the_pr_since_the_state_was_set(
) {
    // The PR's `updated_at` against `set_at` (START - 1h; now is START).
    let updated = [
        ("unknown", None),
        ("10 minutes before set_at", Some(-Span::minutes(10))),
        ("exactly 2 minutes before set_at", Some(-Span::minutes(2))),
        ("1 minute before set_at", Some(-Span::minutes(1))),
        ("at set_at", Some(Span::zero())),
        ("an hour after set_at", Some(Span::hours(1))),
    ];
    for state in EVERY_STATE {
        let entry = manual_entry(state, "sha-1", true);
        for fresh in [true, false] {
            for listed in [false, true] {
                for (when, offset) in updated {
                    let got = judge_manual(
                        &entry,
                        &ResurfaceFacts {
                            requests_fresh: fresh,
                            listed_requested: listed,
                            updated_at: offset.map(|d| entry.set_at + d),
                            ..quiet_facts("sha-1")
                        },
                    );
                    // Something may have happened since the state was set that
                    // a stale read has not seen: the search says so, or the PR
                    // changed after it (the 2-minute margin included), or when
                    // it changed is unknown.
                    let touched = offset.is_none_or(|d| d > -Span::minutes(2));
                    let want = if state != ManualState::ShownByHand && !fresh && (listed || touched)
                    {
                        IN_DOUBT
                    } else {
                        APPLIES
                    };
                    assert_eq!(
                        got, want,
                        "{state:?}, fresh read: {fresh}, search lists it: {listed}, updated_at {when}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_stale_read_is_measured_from_the_earlier_of_set_at_and_now() {
    // The state says it was set an hour from now (a clock that ran ahead): a
    // change is judged against now, so one a minute ago counts and one ten
    // minutes ago does not.
    let mut entry = manual_entry(ManualState::Ignored, "sha-1", true);
    entry.set_at = ts(START) + Span::hours(1);
    for (updated_at, want) in [
        (ts(START) - Span::minutes(1), IN_DOUBT),
        (ts(START) - Span::minutes(10), APPLIES),
    ] {
        let got = judge_manual(
            &entry,
            &ResurfaceFacts {
                requests_fresh: false,
                updated_at: Some(updated_at),
                ..quiet_facts("sha-1")
            },
        );
        assert_eq!(got, want, "updated_at {updated_at}");
    }
}

#[test]
fn a_review_request_whose_time_cannot_be_read_shows_a_defer_an_ignore_and_a_hold_and_a_known_later_one_clears_any_state(
) {
    for state in EVERY_STATE {
        let entry = manual_entry(state, "sha-1", true);
        let hides = state != ManualState::ShownByHand;
        let judged = |requests: &[Option<DateTime<Utc>>]| {
            judge_manual(
                &entry,
                &ResurfaceFacts {
                    requests,
                    ..quiet_facts("sha-1")
                },
            )
        };
        let old = Some(entry.set_at - Span::minutes(10));
        let after = Some(entry.set_at + Span::minutes(1));

        // "Shown by hand" only ever lifts a row: nothing to be in doubt about.
        let doubt = if hides { IN_DOUBT } else { APPLIES };
        assert_eq!(judged(&[None]), doubt, "{state:?}: only an unreadable time");
        assert_eq!(
            judged(&[old, None]),
            doubt,
            "{state:?}: an old request does not settle an unreadable one"
        );
        // A request with a known time after the state clears whichever state,
        // an unreadable one beside it or not.
        assert_eq!(judged(&[after]), REREQUESTED, "{state:?}");
        assert_eq!(judged(&[None, after]), REREQUESTED, "{state:?}");
        // A known old request alone is nothing.
        assert_eq!(judged(&[old]), APPLIES, "{state:?}");
    }
}

// ── Perri round 1: a stale or failed fetch does not freeze the screen ────────

#[tokio::test]
async fn a_defer_that_expires_during_an_outage_reaches_the_screen_still_marked_stale() {
    let mut h = Harness::new().await;
    h.poll().await;
    let until = ts(START) + Span::hours(1);
    h.ok(defer(B, "after lunch", Some("dave"), Some(&rfc(until))));
    let last = h.poll().await;
    assert!(!last.visible("B"), "B is deferred before the outage");

    // The next fetch failed: what is on screen is stale and says why.
    let stale = PrQueueSnapshot {
        stale: true,
        error: Some("search failed".into()),
        ..last.snap
    };

    // The defer's `until` passes with no fetch to help.
    h.clock.set(until + Span::seconds(1));
    let rendered = render_with_suppression(&mut h.caches, ME, &h.suppress);
    let published = republished_snapshot(&stale, rendered);

    assert!(published.stale, "still stale");
    assert_eq!(published.error.as_deref(), Some("search failed"));
    let r = Rendered::new(published, &h.world);
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"), "B is on the screen again");
    assert_eq!(h.history(B)[0].event, AuditEvent::Expired);
}

#[tokio::test]
async fn an_unhide_during_an_outage_shows_the_row_and_keeps_the_snapshot_stale() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "not mine", None));
    let last = h.poll().await;
    assert!(!last.visible("B"));
    let stale = PrQueueSnapshot {
        stale: true,
        error: Some("search failed".into()),
        ..last.snap
    };

    let (applied, rendered) = apply_queue_op(
        &mut h.caches,
        ME,
        &h.suppress,
        &unhide(B),
        &SetBy::operator("test-mac"),
    )
    .expect("accepted");
    assert!(applied.changed);
    let published = republished_snapshot(&stale, rendered);

    assert!(published.stale);
    assert_eq!(published.error.as_deref(), Some("search failed"));
    let r = Rendered::new(published, &h.world);
    assert!(r.visible("B"));
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
}

// ── Perri round 1: a clock that ran ahead cannot hide a row for long ─────────

#[tokio::test]
async fn a_state_set_while_the_clock_ran_40_days_ahead_is_cleared_and_shown_once_the_clock_is_right(
) {
    let mut h = Harness::new().await;
    h.poll().await;

    h.clock.set(ts(START) + Span::days(40));
    h.ok(ignore(B, "not mine", None));
    h.clock.set(ts(START));

    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
    assert!(h.caches.manual.store.get(REPO, B).is_none());
    let newest = &h.history(B)[0];
    assert_eq!(newest.event, AuditEvent::Expired);
    assert_eq!(newest.cause, Some(AuditCause::ClockAhead));
    assert!(
        h.audit_lines()
            .iter()
            .any(|l| l["number"] == B && l["event"] == "expired" && l["cause"] == "clock_ahead"),
        "the wire word is clock_ahead"
    );
}

#[tokio::test]
async fn an_until_that_ends_up_more_than_30_days_past_the_clock_is_cleared_and_one_within_30_days_is_kept(
) {
    let mut h = Harness::new().await;
    h.poll().await;

    // The clock ran 20 days ahead when both were set; each `until` was within
    // 30 days of that clock.  Both states were set less than 30 days ahead.
    h.clock.set(ts(START) + Span::days(20));
    h.ok(defer(
        B,
        "later",
        None,
        Some(&rfc(ts(START) + Span::days(45))),
    ));
    h.ok(defer(
        A,
        "later",
        None,
        Some(&rfc(ts(START) + Span::days(28))),
    ));
    h.clock.set(ts(START));

    let r = h.poll().await;
    // B: until is 45 days past the right clock: beyond the 30-day cap.
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    let newest = &h.history(B)[0];
    assert_eq!(newest.event, AuditEvent::Expired);
    assert_eq!(newest.cause, Some(AuditCause::ClockAhead));
    // A: 28 days is within the cap, and its set_at is under 30 days ahead.
    assert_eq!(r.placed("A").map(|p| p.0), Some(Deferred));
    assert!(h.caches.manual.store.get(REPO, A).is_some());
}

#[tokio::test]
async fn a_re_request_just_before_the_state_was_set_counts_as_after_it_within_two_minutes() {
    // The state is set at 10:00 on our clock; GitHub's clock may differ a little.
    for (what, at, clears) in [
        ("1 minute before", "2026-12-15T09:59:00Z", true),
        ("exactly 2 minutes before", "2026-12-15T09:58:00Z", false),
        ("5 minutes before", "2026-12-15T09:55:00Z", false),
    ] {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(ignore(B, "not mine", None));
        h.world.push_timeline("B", rerequest(at));

        let r = h.poll().await;
        if clears {
            assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou), "{what}");
            let newest = &h.history(B)[0];
            assert_eq!(newest.event, AuditEvent::Resurfaced, "{what}");
            assert_eq!(newest.cause, Some(AuditCause::Rerequested), "{what}");
        } else {
            assert_eq!(r.placed("B").map(|p| p.0), Some(Ignored), "{what}");
            assert!(h.caches.manual.store.get(REPO, B).is_some(), "{what}");
        }
    }
}

// ── Perri round 1: the search listing is evidence when the timeline is not ───

#[tokio::test]
async fn a_failed_timeline_read_on_a_pr_the_search_lists_as_requested_shows_it_and_keeps_the_ignore(
) {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "not mine", None));

    // B moves, GitHub lists it as requested of me, and its timeline cannot be
    // read: it may have been re-requested, so it is shown.
    h.world.pr("B")["search"] = json!(["needs", "requested"]);
    h.world.touch("B");
    h.world.activity_fail.insert(B);
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
    assert!(
        h.caches.manual.store.get(REPO, B).is_some(),
        "shown, but the ignore is kept"
    );

    // The timeline reads again and shows no new request: the ignore applies.
    h.world.activity_fail.remove(&B);
    h.world.pr("B")["updated_at"] = json!("2026-12-15T13:00:00Z");
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((Ignored, ManualIgnore)));
    assert!(h.caches.manual.store.get(REPO, B).is_some());
}

#[tokio::test]
async fn a_failed_timeline_read_on_a_pr_that_changed_after_the_state_was_set_shows_it_even_when_the_search_does_not_list_it_and_keeps_the_ignore(
) {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "not mine", None));

    // B moves and its timeline cannot be read: a request or a mention may be
    // hiding behind the failure, listed or not.
    h.world.touch("B");
    h.world.activity_fail.insert(B);
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"), "in doubt, so on the screen");
    assert!(
        h.caches.manual.store.get(REPO, B).is_some(),
        "shown, but the ignore is kept"
    );
    assert!(
        h.history(B)
            .iter()
            .all(|e| e.event != AuditEvent::Resurfaced),
        "nothing resurfaced on a guess"
    );
}

#[tokio::test]
async fn a_timeline_that_was_never_read_on_a_pr_nothing_touched_since_the_state_was_set_keeps_it_hidden(
) {
    // The read fails from the first poll, so the facts are missing (not
    // current), but B's `updated_at` (09:00) is long before the state (10:00):
    // nothing can have happened since, so hiding it is on purpose.
    for (what, op, group) in hiding_ops(B) {
        let mut h = Harness::new().await;
        h.world.activity_fail.insert(B);
        h.poll().await;
        h.ok(op);

        for n in 1..=3 {
            let r = h.poll().await;
            assert_eq!(r.placed("B").map(|p| p.0), Some(group), "{what}, poll {n}");
            assert!(!r.visible("B"), "{what}, poll {n}");
            assert!(h.caches.manual.store.get(REPO, B).is_some(), "{what}");
        }
    }
}

// ── Perri round 2: a state never hides what a failed read may have missed ────

/// Perri's sequence: the state is set, the operator is mentioned (the PR's
/// `updated_at` moves) and the PR's timeline cannot be read.  The row must be
/// on the screen on every poll from then on, through the read's back-off, until
/// the mention is seen and clears the state.
#[tokio::test]
async fn a_mention_behind_a_failed_timeline_read_never_leaves_the_row_hidden_and_clears_the_state_once_the_read_lands(
) {
    for (what, op, group) in hiding_ops(B) {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        let r = h.poll().await;
        assert_eq!(r.placed("B").map(|p| p.0), Some(group), "{what}");
        assert!(!r.visible("B"), "{what}: hidden before the mention");

        h.world.push_timeline("B", mention_of(ME, AFTER_SET));
        h.world.activity_fail.insert(B);
        for n in 1..=6 {
            let r = h.poll().await;
            assert!(r.visible("B"), "{what}: failing read, poll {n}");
            assert_eq!(
                r.placed("B").map(|p| p.0),
                Some(NeedsYou),
                "{what}: failing read, poll {n}"
            );
            assert!(
                h.caches.manual.store.get(REPO, B).is_some(),
                "{what}: the state is kept, poll {n}"
            );
            assert!(
                h.history(B)
                    .iter()
                    .all(|e| e.event != AuditEvent::Resurfaced),
                "{what}: nothing is cleared on a guess, poll {n}"
            );
        }

        // The read heals.  It may be several polls before it is tried again
        // (the back-off); the row stays on the screen on every one of them.
        h.world.activity_fail.remove(&B);
        let mut cleared_on = None;
        for n in 1..=(MAX_READ_BACKOFF_POLLS + 2) {
            let r = h.poll().await;
            assert!(r.visible("B"), "{what}: healed, poll {n}");
            assert_eq!(
                r.placed("B").map(|p| p.0),
                Some(NeedsYou),
                "{what}: healed, poll {n}"
            );
            if h.caches.manual.store.get(REPO, B).is_none() {
                cleared_on = Some(n);
                break;
            }
        }
        assert!(
            cleared_on.is_some(),
            "{what}: the mention is seen once the read lands, and clears the state"
        );
        let newest = &h.history(B)[0];
        assert_eq!(newest.event, AuditEvent::Resurfaced, "{what}");
        assert_eq!(newest.cause, Some(AuditCause::MentionedYou), "{what}");
    }
}

#[tokio::test]
async fn a_timeline_read_that_keeps_failing_on_a_pr_that_changed_never_hides_the_row() {
    for (what, op, _) in hiding_ops(B) {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        h.poll().await;

        h.world.push_timeline("B", mention_of(ME, AFTER_SET));
        h.world.activity_fail.insert(B);
        for n in 1..=20 {
            let r = h.poll().await;
            assert!(r.visible("B"), "{what}: poll {n}");
            assert!(
                h.caches.manual.store.get(REPO, B).is_some(),
                "{what}: kept, poll {n}"
            );
        }
        assert!(
            h.history(B)
                .iter()
                .all(|e| e.event != AuditEvent::Resurfaced),
            "{what}"
        );
    }
}

// ── Perri round 1: test gaps, the defaults ───────────────────────────────────

#[tokio::test]
async fn a_default_ignore_and_a_default_defer_come_back_on_a_new_head_and_a_defer_told_not_to_stays(
) {
    for (what, op, comes_back) in [
        ("default ignore", ignore(B, "not mine", None), true),
        ("default defer", defer(B, "later", None, None), true),
        ("defer told not to come back", defer_staying(B), false),
    ] {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);

        push_new_head(&mut h, "B", "sha-b-next");
        let r = h.poll().await;
        if comes_back {
            assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou), "{what}");
            assert!(r.visible("B"), "{what}");
            assert!(h.caches.manual.store.get(REPO, B).is_none(), "{what}");
            let newest = &h.history(B)[0];
            assert_eq!(newest.event, AuditEvent::Resurfaced, "{what}");
            assert_eq!(newest.cause, Some(AuditCause::NewHead), "{what}");
        } else {
            assert_eq!(r.placed("B"), Some((Deferred, ManualDefer)), "{what}");
            assert!(!r.visible("B"), "{what}");
        }
    }
}

// ── Perri round 1: show in Needs you on a row whose checks are red ───────────

#[tokio::test]
async fn unhide_on_a_manually_parked_row_with_failing_checks_clears_the_state_and_the_checks_place_it(
) {
    for (what, op) in [
        ("hold", hold(B, "parked")),
        ("ignore", ignore(B, "not mine", Some(false))),
        ("defer", defer_staying(B)),
    ] {
        let mut h = Harness::new().await;
        h.world.pr("B")["ci"] = json!("failure");
        let r = h.poll().await;
        assert_eq!(r.placed("B"), Some((CiNotReady, ChecksFailing)), "{what}");
        h.ok(op);
        assert!(h.caches.manual.store.get(REPO, B).is_some(), "{what}");

        let (applied, r) = h.ok(unhide(B));
        assert!(applied.changed, "{what}");
        assert_eq!(applied.row_group, CiNotReady, "{what}");
        assert_eq!(r.placed("B"), Some((CiNotReady, ChecksFailing)), "{what}");
        assert!(h.caches.manual.store.get(REPO, B).is_none(), "{what}");
        assert_eq!(h.history(B)[0].event, AuditEvent::Unhidden, "{what}");

        // The checks go green on a new head.  Not told to come back on a new
        // head, a state that was not really cleared would still hold the row.
        h.world.pr("B")["ci"] = json!("success");
        push_new_head(&mut h, "B", "sha-b-green");
        let r = h.poll().await;
        assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou), "{what}");
        assert!(r.visible("B"), "{what}");
    }
}

#[tokio::test]
async fn unhide_on_a_row_with_failing_checks_and_no_manual_state_still_has_no_effect() {
    let mut h = Harness::new().await;
    h.world.pr("B")["ci"] = json!("failure");
    h.poll().await;
    let e = refused(h.apply(unhide(B)));
    assert_eq!(e, QueueOpError::NoEffectOnChecks);
}

// ── Perri round 1: a failed save ─────────────────────────────────────────────

#[tokio::test]
async fn when_the_state_cannot_be_saved_defer_ignore_and_hold_say_not_saved_and_apply_nothing() {
    let mut h = Harness::new().await;
    h.poll().await;
    break_saving(&h);

    for op in [
        ignore(B, "not mine", None),
        defer(B, "later", None, None),
        hold(B, "parked"),
    ] {
        let verb = op.verb();
        let e = refused(h.apply(op));
        assert_eq!(e, QueueOpError::NotSaved, "{verb}");
        assert_eq!(e.code(), "not_saved", "{verb}");
    }

    // Not applied: the row is where it was, and nothing is stored.
    assert!(h.caches.manual.store.entries().is_empty());
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));

    // After a restart there is nothing either.
    mend_saving(&h);
    restart(&mut h);
    assert!(h.caches.manual.store.entries().is_empty());
    let r = h.poll().await;
    assert!(r.visible("B"));

    // Once saving works, the same op is accepted.
    let (applied, _) = h.ok(ignore(B, "not mine", None));
    assert!(applied.changed);
}

#[tokio::test]
async fn when_an_unhide_cannot_be_saved_it_says_not_saved_but_the_row_is_shown() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(B, "not mine", None));
    break_saving(&h);

    let e = refused(h.apply(unhide(B)));
    assert_eq!(e, QueueOpError::NotSaved);
    assert_eq!(e.code(), "not_saved");

    // The unhide holds in memory: showing a row is never undone by a failure.
    assert!(h.caches.manual.store.get(REPO, B).is_none());
    let r = h.poll().await;
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
    assert!(r.visible("B"));
}

// ── Perri round 1: a bare date whose midnight does not exist ─────────────────

#[tokio::test]
async fn a_bare_date_whose_midnight_does_not_exist_is_the_first_instant_after_it() {
    // (zone, now, bare date, the until it means)
    for (zone, now, date, expect) in [
        // Havana: clocks go from 00:00 to 01:00 on 2027-03-14.
        (
            Tz::America__Havana,
            "2027-03-01T12:00:00Z",
            "2027-03-14",
            "2027-03-14T05:00:00Z",
        ),
        // The day after has its midnight (UTC-4 by then).
        (
            Tz::America__Havana,
            "2027-03-01T12:00:00Z",
            "2027-03-15",
            "2027-03-15T04:00:00Z",
        ),
        // Santiago: clocks go from 00:00 to 01:00 on 2026-09-06.
        (
            Tz::America__Santiago,
            "2026-08-25T12:00:00Z",
            "2026-09-06",
            "2026-09-06T04:00:00Z",
        ),
        (
            Tz::America__Santiago,
            "2026-08-25T12:00:00Z",
            "2026-09-07",
            "2026-09-07T03:00:00Z",
        ),
    ] {
        let mut h = Harness::at(now, zone).await;
        h.poll().await;
        let (applied, r) = h.ok(defer(B, "later", None, Some(date)));
        assert!(applied.changed, "{zone} {date}");
        let until = r.row("B").unwrap().hidden.clone().unwrap().until;
        assert_eq!(until, Some(ts(expect)), "{zone} {date}");
    }
}

// ── Perri round 1: the import says when it skipped a line for a state ────────

#[tokio::test]
async fn an_import_line_for_a_pr_that_already_has_a_state_is_skipped_and_audited_as_existing() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(ignore(H1, "mine already", None));

    write_import_file(
        &h,
        "{\"repo\":\"example-org/app\",\"number\":121,\"head\":\"sha-h1\",\"reason\":\"theirs\"}\n\
         {\"repo\":\"example-org/app\",\"number\":122,\"head\":\"sha-h2\",\"reason\":\"actions pin\"}\n",
    );
    let outcome = run_import(&mut h).await;
    assert!(outcome.ran);
    assert_eq!(outcome.imported, 1);
    assert_eq!(outcome.skipped, 1);

    // The operator's own state is untouched.
    let kept = h.caches.manual.store.get(REPO, H1).unwrap();
    assert_eq!(kept.reason, "mine already");
    assert_eq!(kept.set_by.kind, SetByKind::Operator);

    // And the skipped line is in the audit, with its cause.
    let newest = &h.history(H1)[0];
    assert_eq!(newest.event, AuditEvent::ImportedSkipped);
    assert_eq!(newest.cause, Some(AuditCause::Existing));
    assert!(
        h.audit_lines().iter().any(|l| l["number"] == H1
            && l["event"] == "imported_skipped"
            && l["cause"] == "existing"),
        "the wire word is existing"
    );
    assert_eq!(h.history(H2)[0].event, AuditEvent::Imported);
}

// ── Perri round 1: nothing the operator would want to see stays hidden ───────

/// One point of the cross product: a manual state and everything the daemon
/// can know about its PR.
#[derive(Debug, Clone, Copy)]
struct Case {
    state: ManualState,
    /// The state comes back on a new head.
    ron: bool,
    /// The head when the state was set; empty when it was not known.
    stored: &'static str,
    /// The PR's head now; empty when it cannot be read.
    current: &'static str,
    /// `until`, as an offset from now.
    until: Option<Span>,
    /// `set_at`, as an offset from now.
    set_at: Span,
    /// A review request of me, as an offset from `set_at`.
    request: Option<Span>,
    /// A mention of me, as an offset from `set_at`: none at all, one whose
    /// time cannot be read (`Some(None)`), or one at that offset.
    mention: Option<Option<Span>>,
    /// The timeline read describes the PR as it is now.
    fresh: bool,
    /// The review-requested search lists the PR.
    listed: bool,
    /// The target version a hold was set at.
    held_tv: Option<&'static str>,
    /// The target version a bump moves to now, when readable.
    now_tv: Option<&'static str>,
    /// The PR's `updated_at`, as an offset from `set_at`; `None` when it is
    /// unknown.  When known, [`Case::updated_at`] never puts it before a
    /// request or a mention that happened: GitHub moves it on every event.
    updated: Option<Span>,
    /// When the timeline read is stale (`!fresh`), it did not see the request
    /// or the mention: both are withheld from `judge_manual`.  When it is
    /// fresh, both are always passed.
    stale_misses_events: bool,
}

/// How many values each dimension of [`Case`] takes, in the order
/// [`case_at`] reads them.
const DIMENSIONS: [usize; 14] = [3, 2, 2, 3, 6, 4, 5, 2, 2, 2, 3, 6, 4, 2];

fn case_at(mut i: usize) -> Case {
    let mut pick = |n: usize| {
        let v = i % n;
        i /= n;
        v
    };
    let state = [
        ManualState::Deferred,
        ManualState::Ignored,
        ManualState::Held,
    ][pick(3)];
    let ron = [true, false][pick(2)];
    let stored = ["", "sha-1"][pick(2)];
    let current = ["", "sha-1", "sha-2"][pick(3)];
    let until = [
        None,
        Some(Span::minutes(-1)),
        Some(Span::zero()),
        Some(Span::days(10)),
        Some(Span::days(30)),
        Some(Span::days(40)),
    ][pick(6)];
    let set_at = [
        -Span::hours(1),
        Span::hours(1),
        Span::days(30),
        Span::days(31),
    ][pick(4)];
    let request = [
        None,
        Some(-Span::minutes(10)),
        Some(-Span::minutes(2)),
        Some(-Span::minutes(1)),
        Some(Span::minutes(1)),
    ][pick(5)];
    let fresh = [true, false][pick(2)];
    let listed = [false, true][pick(2)];
    let held_tv = [None, Some("2.0")][pick(2)];
    let now_tv = [None, Some("2.0"), Some("3.0")][pick(3)];
    let mention = [
        None,
        Some(Some(-Span::minutes(10))),
        Some(Some(-Span::minutes(1))),
        Some(Some(Span::zero())),
        Some(Some(Span::minutes(1))),
        Some(None),
    ][pick(6)];
    let updated = [
        None,
        Some(-Span::minutes(10)),
        Some(-Span::minutes(1)),
        Some(Span::hours(1)),
    ][pick(4)];
    let stale_misses_events = [false, true][pick(2)];
    Case {
        state,
        ron,
        stored,
        current,
        until,
        set_at,
        request,
        mention,
        fresh,
        listed,
        held_tv,
        now_tv,
        updated,
        stale_misses_events,
    }
}

impl Case {
    fn now() -> DateTime<Utc> {
        ts(START)
    }

    fn set_at_time(&self) -> DateTime<Utc> {
        Case::now() + self.set_at
    }

    fn until_time(&self) -> Option<DateTime<Utc>> {
        self.until.map(|d| Case::now() + d)
    }

    fn request_time(&self) -> Option<DateTime<Utc>> {
        self.request.map(|d| self.set_at_time() + d)
    }

    /// When I was mentioned, as the timeline read gives it: `None` is a
    /// mention whose time cannot be read.
    fn mentions(&self) -> Vec<Option<DateTime<Utc>>> {
        self.mention
            .into_iter()
            .map(|m| m.map(|d| self.set_at_time() + d))
            .collect()
    }

    /// A request or a mention counts as after the state when it is later than
    /// this.
    fn request_horizon(&self) -> DateTime<Utc> {
        self.set_at_time().min(Case::now()) - Span::minutes(2)
    }

    /// The PR's `updated_at` as the daemon sees it: unknown, or the later of
    /// the offset and any request or mention that happened (GitHub moves
    /// `updated_at` on each of them), so the facts are never impossible.  A
    /// mention whose time cannot be read adds nothing: it happened no later
    /// than `updated_at`.
    fn updated_at(&self) -> Option<DateTime<Utc>> {
        let base = self.set_at_time() + self.updated?;
        let latest_event = self
            .request_time()
            .into_iter()
            .chain(self.mentions().into_iter().flatten())
            .max();
        Some(latest_event.map_or(base, |t| t.max(base)))
    }

    /// The read is stale and did not see the request nor the mention.
    fn read_misses_events(&self) -> bool {
        !self.fresh && self.stale_misses_events
    }

    /// The requests `judge_manual` is told about.
    fn visible_requests(&self) -> Vec<Option<DateTime<Utc>>> {
        if self.read_misses_events() {
            return Vec::new();
        }
        self.request_time().into_iter().map(Some).collect()
    }

    /// The mentions `judge_manual` is told about.
    fn visible_mentions(&self) -> Vec<Option<DateTime<Utc>>> {
        if self.read_misses_events() {
            return Vec::new();
        }
        self.mentions()
    }

    fn mention_counts(&self) -> bool {
        self.mentions()
            .iter()
            .flatten()
            .any(|t| *t > self.request_horizon())
    }

    fn head_sensitive(&self) -> bool {
        self.state != ManualState::Held && self.ron
    }

    fn head_changed_or_unknown(&self) -> bool {
        self.current.is_empty() || self.current != self.stored
    }

    fn verdict(&self) -> ManualVerdict {
        let mut entry = manual_entry(self.state, self.stored, self.ron);
        entry.set_at = self.set_at_time();
        entry.until = self.until_time();
        entry.target_version = self.held_tv.map(str::to_owned);
        let requests = self.visible_requests();
        let mentions = self.visible_mentions();
        judge_manual(
            &entry,
            &ResurfaceFacts {
                now: Case::now(),
                head_sha: self.current,
                requests: &requests,
                mentions: &mentions,
                requests_fresh: self.fresh,
                listed_requested: self.listed,
                updated_at: self.updated_at(),
                target_version: self.now_tv,
            },
        )
    }
}

/// Every reason the operator would want to see the row, written out from the
/// requirements and not from the implementation.  Empty: the state may apply.
fn reasons_to_show(c: &Case) -> Vec<&'static str> {
    let now = Case::now();
    let cap = now + Span::days(30);
    let mut why = Vec::new();
    if c.request_time().is_some_and(|t| t > c.request_horizon()) {
        why.push("a review was requested of me after the state was set");
    }
    if c.mention_counts() {
        why.push("a mention of me after the state was set");
    }
    // Only when `judge_manual` can see the mention: one that a stale read
    // withheld happened no later than `updated_at`, so it is show-worthy only
    // through the staleness reason below, not through its unreadable time.
    if c.mention == Some(None) && !c.read_misses_events() {
        why.push("a mention whose time cannot be read");
    }
    if c.until_time().is_some_and(|u| u <= now) {
        why.push("its until has passed");
    }
    if c.until_time().is_some_and(|u| u > cap) || c.set_at_time() > cap {
        why.push("its dates are more than 30 days past the clock");
    }
    if c.head_sensitive() && c.head_changed_or_unknown() {
        why.push("it comes back on a new head and the head changed or is unknown");
    }
    if !c.fresh && c.listed {
        why.push("the timeline read is not current and the search lists the PR as requested");
    }
    if !c.fresh && c.updated_at().is_none_or(|at| at > c.request_horizon()) {
        why.push(
            "the timeline read is not current and the PR changed after the state was set (or when it changed is unknown)",
        );
    }
    if c.state == ManualState::Held && c.held_tv.is_some() && c.held_tv != c.now_tv {
        why.push("a hold whose target version is unreadable or changed");
    }
    why
}

fn no_event_at_all(c: &Case) -> bool {
    c.request.is_none()
        && c.mention.is_none()
        && c.until.is_none()
        && c.set_at <= Span::zero()
        && c.fresh
        && c.current == c.stored
        && !c.current.is_empty()
        && (c.held_tv.is_none() || c.held_tv == c.now_tv)
}

fn a_hold_whose_head_changed_or_is_unknown(c: &Case) -> bool {
    c.state == ManualState::Held && c.head_changed_or_unknown()
}

fn a_defer_or_ignore_set_not_to_come_back(c: &Case) -> bool {
    c.state != ManualState::Held && !c.ron && c.head_changed_or_unknown()
}

fn a_request_older_than_the_state(c: &Case) -> bool {
    c.request_time().is_some_and(|t| t <= c.request_horizon())
}

fn a_mention_older_than_the_state(c: &Case) -> bool {
    c.mentions()
        .iter()
        .flatten()
        .any(|t| *t <= c.request_horizon())
}

/// Nothing touched the PR since the state was set (its `updated_at` is not
/// later than the horizon: `set_at` minus the 2-minute margin), so a stale read
/// cannot have missed anything, and the search does not list it as requested.
fn a_stale_read_on_an_untouched_unlisted_pr(c: &Case) -> bool {
    !c.fresh && !c.listed && c.updated_at().is_some_and(|at| at <= c.request_horizon())
}

fn a_set_at_ahead_of_the_clock_within_the_cap(c: &Case) -> bool {
    c.set_at_time() > Case::now() && c.set_at_time() <= Case::now() + Span::days(30)
}

fn an_until_still_ahead_within_the_cap(c: &Case) -> bool {
    c.until_time()
        .is_some_and(|u| u > Case::now() && u <= Case::now() + Span::days(30))
}

fn a_target_version_that_means_nothing_to_a_defer_or_ignore(c: &Case) -> bool {
    c.state != ManualState::Held && c.held_tv.is_some() && c.held_tv != c.now_tv
}

/// One named way a manual state may keep a row hidden.
type OnPurpose = (&'static str, fn(&Case) -> bool);

/// The whole allow-list: the ways a manual state may keep a row hidden, by
/// name.  A case the daemon keeps hidden that none of these describes is a bug.
const HIDDEN_ON_PURPOSE: &[OnPurpose] = &[
    ("no event at all", no_event_at_all),
    (
        "a hold whose head changed or is unknown",
        a_hold_whose_head_changed_or_is_unknown,
    ),
    (
        "a defer or ignore set not to come back on a new head",
        a_defer_or_ignore_set_not_to_come_back,
    ),
    (
        "a request older than the state (minus the 2-minute margin)",
        a_request_older_than_the_state,
    ),
    (
        "a mention before the state (beyond the 2-minute margin)",
        a_mention_older_than_the_state,
    ),
    (
        "a stale timeline read on a PR nothing touched since the state was set (updated_at not later than set_at minus the 2-minute margin) and the review-requested search does not list",
        a_stale_read_on_an_untouched_unlisted_pr,
    ),
    (
        "a set_at ahead of the clock by no more than 30 days",
        a_set_at_ahead_of_the_clock_within_the_cap,
    ),
    (
        "an until still ahead, within 30 days",
        an_until_still_ahead_within_the_cap,
    ),
    (
        "a target version means nothing to a defer or an ignore",
        a_target_version_that_means_nothing_to_a_defer_or_ignore,
    ),
];

/// The events that never clear a defer, an ignore or a hold, by name.  The
/// enumeration below cannot take them (`judge_manual` does not see them), so
/// `an_author_reply_a_dismissal_or_ready_again_never_clears_a_manual_state`
/// proves each one at the queue level; `docs/perri-queue.md` names the same list
/// (no test reads the doc: CI policy keeps Rust tests off skippable docs).  A hidden case is hidden on purpose for these too: none of them is a
/// reason to show a row.
const NEVER_CLEARS: [&str; 3] = [
    "the author replying",
    "a dismissal",
    "\"ready for review\" again",
];

/// One example per kind of failure, at most ~60 lines.
fn digest_kinds(failures: &[String]) -> String {
    let mut kinds: std::collections::BTreeMap<&str, (usize, &str)> = Default::default();
    for line in failures {
        let kind = line.split_once(" | ").map_or(line.as_str(), |(k, _)| k);
        kinds.entry(kind).or_insert((0, line.as_str())).0 += 1;
    }
    let mut lines: Vec<String> = kinds
        .values()
        .take(60)
        .map(|(n, first)| format!("{n} x {first}"))
        .collect();
    if kinds.len() > 60 {
        lines.push(format!("... and {} more kinds", kinds.len() - 60));
    }
    lines.join("\n")
}

/// Every manual state, against every way a row can come back or be in doubt,
/// judged in one place.  A pure enumeration of `judge_manual`: nothing the
/// operator would want to see may stay hidden, and what stays hidden must be
/// named in [`HIDDEN_ON_PURPOSE`].
///
/// A read that is not current is enumerated with the PR's `updated_at` (never
/// earlier than a request or a mention that happened) and with whether that
/// read missed the request and the mention.  A PR that changed since the state
/// was set, or whose change time is unknown, is shown on a stale read whether
/// or not the search lists it; only a stale read on a PR nothing touched since
/// the state was set, and the search does not list, may keep it hidden.
///
/// The enumeration cannot reach three cases, which the harness tests cover:
/// - a corrupt or unreadable store: `an_unhidden_row_stays_shown_when_the_store_is_corrupted_and_the_import_is_offered_again`,
///   `the_import_marker_survives_a_corrupt_holds_file` and
///   `a_corrupt_store_with_no_marker_never_runs_the_import`;
/// - a stale or failed fetch whose screen must still change: the stale-publish
///   tests (`a_defer_that_expires_during_an_outage_reaches_the_screen_still_marked_stale`
///   and `an_unhide_during_an_outage_shows_the_row_and_keeps_the_snapshot_stale`),
///   and the read back-off across polls
///   (`a_mention_behind_a_failed_timeline_read_never_leaves_the_row_hidden_and_clears_the_state_once_the_read_lands`);
/// - a failed head read (the head is not merely changed but unreadable):
///   `a_row_whose_head_cannot_be_read_cannot_be_deferred_ignored_or_held_and_is_shown_when_its_head_moves`.
#[test]
fn every_manual_state_with_a_resurface_event_an_expired_date_an_unknown_or_changed_head_or_a_failed_read_is_shown(
) {
    let total: usize = DIMENSIONS.iter().product();
    let mut failures: Vec<String> = Vec::new();
    let mut shown = 0usize;
    let mut applies = 0usize;
    let mut uses = vec![0usize; HIDDEN_ON_PURPOSE.len()];

    for i in 0..total {
        let c = case_at(i);
        let why = reasons_to_show(&c);
        let verdict = c.verdict();
        if verdict == ManualVerdict::Applies {
            applies += 1;
            if let Some(reason) = why.first() {
                failures.push(format!("hidden although: {reason} | {c:?} -> {verdict:?}"));
            }
            let named: Vec<usize> = HIDDEN_ON_PURPOSE
                .iter()
                .enumerate()
                .filter(|(_, (_, holds))| holds(&c))
                .map(|(n, _)| n)
                .collect();
            if named.is_empty() {
                failures.push(format!(
                    "hidden, and on no HIDDEN_ON_PURPOSE entry | {c:?} -> {verdict:?}"
                ));
            }
            for n in named {
                uses[n] += 1;
            }
        } else {
            shown += 1;
            if why.is_empty() {
                failures.push(format!(
                    "shown although nothing says so | {c:?} -> {verdict:?}"
                ));
            }
        }
    }
    for ((name, _), used) in HIDDEN_ON_PURPOSE.iter().zip(&uses) {
        if *used == 0 {
            failures.push(format!("a HIDDEN_ON_PURPOSE entry nothing uses: {name}"));
        }
    }

    assert!(
        failures.is_empty(),
        "{} of {total} cases are wrong ({shown} shown, {applies} hidden):\n{}",
        failures.len(),
        digest_kinds(&failures)
    );
    assert!(shown > 0 && applies > 0, "the enumeration covers both");
}

// ── A mention clears a manual state; three noisy events do not ───────────────

/// After every state in these tests is set (the clock reads `START`).
const AFTER_SET: &str = "2026-12-15T10:30:00Z";
/// Before it, beyond the 2-minute margin.
const BEFORE_SET: &str = "2026-12-15T09:00:00Z";

fn user(login: &str) -> Value {
    json!({"login": login, "__typename": "User"})
}

fn mention_of(who: &str, at: &str) -> Value {
    json!({"__typename": "MentionedEvent", "actor": user(who), "createdAt": at})
}

/// The three manual states that a mention clears, as the ops that set them.
fn hiding_ops(n: u64) -> [(&'static str, QueueOp, QueueGroup); 3] {
    [
        ("defer", defer(n, "ask later", Some("dave"), None), Deferred),
        ("ignore", ignore(n, "not mine", Some(false)), Ignored),
        ("hold", hold(n, "parked"), Held),
    ]
}

#[tokio::test]
async fn a_mention_of_the_operator_after_the_state_brings_a_pr_he_never_reviewed_back_and_says_why()
{
    for (what, op, group) in hiding_ops(B) {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        let r = h.poll().await;
        assert_eq!(r.placed("B").map(|p| p.0), Some(group), "{what}");
        assert!(!r.visible("B"), "{what}: hidden before the mention");

        h.world.push_timeline("B", mention_of(ME, AFTER_SET));
        let r = h.poll().await;
        assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou), "{what}");
        assert!(r.visible("B"), "{what}: shown after the mention");
        assert!(h.caches.manual.store.get(REPO, B).is_none(), "{what}");

        let newest = &h.history(B)[0];
        assert_eq!(newest.event, AuditEvent::Resurfaced, "{what}");
        assert_eq!(newest.cause, Some(AuditCause::MentionedYou), "{what}");
        assert!(
            h.audit_lines().iter().any(|l| l["number"] == B
                && l["event"] == "resurfaced"
                && l["cause"] == "mentioned_you"),
            "{what}: the audit line says mentioned_you"
        );
    }
}

#[tokio::test]
async fn a_mention_after_the_state_brings_back_a_pr_the_operator_reviewed_with_the_reason_mentioned_you(
) {
    for (what, op, group) in hiding_ops(W1) {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        let r = h.poll().await;
        assert_eq!(r.placed("W1").map(|p| p.0), Some(group), "{what}");

        h.world.push_timeline("W1", mention_of(ME, AFTER_SET));
        let r = h.poll().await;
        assert_eq!(r.placed("W1"), Some((NeedsYou, MentionedYou)), "{what}");
        assert!(r.visible("W1"), "{what}");
        let newest = &h.history(W1)[0];
        assert_eq!(newest.event, AuditEvent::Resurfaced, "{what}");
        assert_eq!(newest.cause, Some(AuditCause::MentionedYou), "{what}");
    }
}

#[tokio::test]
async fn a_mention_before_the_state_or_of_someone_else_leaves_the_state_alone() {
    for (what, op, group) in hiding_ops(B) {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        h.world.push_timeline("B", mention_of(ME, BEFORE_SET));
        h.world
            .push_timeline("B", mention_of("someone-else", AFTER_SET));
        let r = h.poll().await;
        assert_eq!(r.placed("B").map(|p| p.0), Some(group), "{what}");
        assert!(!r.visible("B"), "{what}");
        assert!(h.caches.manual.store.get(REPO, B).is_some(), "{what}");
        assert_eq!(h.history(B)[0].event, AuditEvent::Set, "{what}");
    }
}

#[tokio::test]
async fn a_mention_does_not_clear_a_row_the_operator_showed_by_hand() {
    let mut h = Harness::new().await;
    h.poll().await;
    h.ok(unhide(W1));
    let r = h.poll().await;
    assert_eq!(r.placed("W1"), Some((NeedsYou, ShownByHand)));

    h.world.push_timeline("W1", mention_of(ME, AFTER_SET));
    h.poll().await;
    let kept = h.caches.manual.store.get(REPO, W1).expect("still stored");
    assert_eq!(kept.state, ManualState::ShownByHand);
    assert!(
        h.history(W1)
            .iter()
            .all(|e| e.event != AuditEvent::Resurfaced),
        "nothing resurfaced"
    );
}

#[tokio::test]
async fn a_mention_whose_time_cannot_be_read_shows_the_row_and_keeps_the_state() {
    for (what, op, _) in hiding_ops(B) {
        let mut h = Harness::new().await;
        h.poll().await;
        h.ok(op);
        h.world.push_timeline("B", mention_of(ME, "not-a-time"));
        let r = h.poll().await;
        assert!(r.visible("B"), "{what}: in doubt, so on the screen");
        assert!(
            h.caches.manual.store.get(REPO, B).is_some(),
            "{what}: the state is not cleared on a guess"
        );
        assert!(
            h.history(B)
                .iter()
                .all(|e| e.event != AuditEvent::Resurfaced),
            "{what}"
        );
    }
}

/// What each name in [`NEVER_CLEARS`] looks like in the timeline of W1, after
/// the state was set and after the operator's review.
fn never_clearing_events() -> [Value; 3] {
    [
        json!({"__typename": "IssueComment", "author": user("carol"), "createdAt": AFTER_SET}),
        json!({"__typename": "ReviewDismissedEvent", "createdAt": AFTER_SET,
               "review": {"author": user(ME)}}),
        json!({"__typename": "ReadyForReviewEvent", "actor": user("carol"), "createdAt": AFTER_SET}),
    ]
}

#[tokio::test]
async fn an_author_reply_a_dismissal_or_ready_again_never_clears_a_manual_state() {
    for (name, node) in NEVER_CLEARS.iter().zip(never_clearing_events()) {
        // The same event, with no state, does put W1 in front of the operator:
        // the test would notice if it stopped being an event the queue sees.
        let mut control = Harness::new().await;
        control.world.push_timeline("W1", node.clone());
        let r = control.poll().await;
        assert_eq!(
            r.placed("W1").map(|p| p.0),
            Some(NeedsYou),
            "{name}: control"
        );

        for (what, op, group) in hiding_ops(W1) {
            let mut h = Harness::new().await;
            h.poll().await;
            h.ok(op);
            h.world.push_timeline("W1", node.clone());
            let r = h.poll().await;
            assert_eq!(r.placed("W1").map(|p| p.0), Some(group), "{name}, {what}");
            assert!(!r.visible("W1"), "{name}, {what}");
            assert!(
                h.caches.manual.store.get(REPO, W1).is_some(),
                "{name}, {what}"
            );
            assert!(
                h.history(W1)
                    .iter()
                    .all(|e| e.event != AuditEvent::Resurfaced),
                "{name}, {what}"
            );

            // And a mention on top of it still clears the state.
            h.world.push_timeline("W1", mention_of(ME, AFTER_SET));
            // The PR moved again, so its timeline is read again.
            h.world.pr("W1")["updated_at"] = json!("2026-12-15T13:00:00Z");
            let r = h.poll().await;
            assert_eq!(
                r.placed("W1").map(|p| p.0),
                Some(NeedsYou),
                "{name}, {what}"
            );
            assert_eq!(
                h.history(W1)[0].cause,
                Some(AuditCause::MentionedYou),
                "{name}, {what}"
            );
        }
    }
}

// ── Perri round 2: a time that cannot be read, in the timeline itself ────────

#[tokio::test]
async fn a_mention_or_a_review_request_with_no_time_in_the_timeline_shows_the_row_and_keeps_the_state(
) {
    let timeless = [
        (
            "mention",
            json!({"__typename": "MentionedEvent", "actor": user(ME), "createdAt": null}),
        ),
        (
            "review request",
            json!({"__typename": "ReviewRequestedEvent", "createdAt": null,
                   "requestedReviewer": {"__typename": "User", "login": ME}}),
        ),
    ];
    for (event, node) in timeless {
        for (what, op, group) in hiding_ops(B) {
            let mut h = Harness::new().await;
            h.poll().await;
            h.ok(op);
            let r = h.poll().await;
            assert_eq!(r.placed("B").map(|p| p.0), Some(group), "{event}, {what}");
            assert!(!r.visible("B"), "{event}, {what}: hidden before the event");

            h.world.push_timeline("B", node.clone());
            // Twice: the second poll has a current read and the same doubt.
            for n in 1..=2 {
                let r = h.poll().await;
                assert!(
                    r.visible("B"),
                    "{event}, {what}: an event with no time is doubt, so shown (poll {n})"
                );
                assert!(
                    h.caches.manual.store.get(REPO, B).is_some(),
                    "{event}, {what}: the state is not cleared on a guess (poll {n})"
                );
                assert!(
                    h.history(B)
                        .iter()
                        .all(|e| e.event != AuditEvent::Resurfaced),
                    "{event}, {what} (poll {n})"
                );
            }
        }
    }
}

// ── Perri round 2: "show in Needs you" set while the head was unreadable ─────

#[tokio::test]
async fn a_row_shown_by_hand_while_its_head_was_unreadable_learns_the_head_silently_and_only_a_later_different_head_clears_it(
) {
    let mut h = Harness::new().await;
    // The head read fails from the very first poll: a failure after a good
    // read would be served from the last good body, and the head stay known.
    h.world.pulls_fail.insert(W1);
    let r = h.poll().await;
    // The reviewed head comes from the timeline facts, so the rules still say
    // it waits on its author.
    assert_eq!(
        r.placed("W1").map(|p| p.0),
        Some(AwaitingAuthor),
        "W1 waits on its author"
    );

    let (applied, r) = h.ok(unhide(W1));
    assert!(applied.changed);
    assert_eq!(applied.row_group, NeedsYou);
    assert_eq!(r.placed("W1"), Some((NeedsYou, ShownByHand)));
    assert!(r.visible("W1"));
    let stored = h.caches.manual.store.get(REPO, W1).expect("stored");
    assert_eq!(stored.state, ManualState::ShownByHand);
    assert!(stored.head_sha.is_empty(), "set while the head was unknown");

    // While the head cannot be read it stays shown: an empty stored head is
    // not a change.
    for n in 1..=3 {
        let r = h.poll().await;
        assert_eq!(
            r.placed("W1"),
            Some((NeedsYou, ShownByHand)),
            "unreadable head, poll {n}"
        );
        assert!(r.visible("W1"), "unreadable head, poll {n}");
        assert_eq!(
            h.caches.manual.store.get(REPO, W1).map(|e| e.state),
            Some(ManualState::ShownByHand),
            "unreadable head, poll {n}"
        );
    }
    let history_before = h.history(W1).len();
    let audit_before = h.audit_lines().len();

    // The head reads again, the same one as before: still shown, and the state
    // now knows the head, with nothing audited for learning it.
    h.world.pulls_fail.remove(&W1);
    for n in 1..=3 {
        let r = h.poll().await;
        assert_eq!(
            r.placed("W1"),
            Some((NeedsYou, ShownByHand)),
            "head readable again, poll {n}"
        );
        assert!(r.visible("W1"), "head readable again, poll {n}");
    }
    let stored = h.caches.manual.store.get(REPO, W1).expect("still stored");
    assert_eq!(stored.state, ManualState::ShownByHand);
    assert_eq!(stored.head_sha, "sha-w1", "the head is now in the state");
    assert_eq!(h.history(W1).len(), history_before, "learning it is silent");
    assert_eq!(h.audit_lines().len(), audit_before, "nothing written");
    assert!(
        h.history(W1)
            .iter()
            .all(|e| e.event != AuditEvent::Resurfaced),
        "the first known head was not taken for a new one"
    );

    // A genuinely new head clears it, and says so.
    push_new_head(&mut h, "W1", "sha-w1-next");
    let r = h.poll().await;
    assert_eq!(r.placed("W1"), Some((NeedsYou, NewCommits)));
    assert!(h.caches.manual.store.get(REPO, W1).is_none());
    let newest = &h.history(W1)[0];
    assert_eq!(newest.event, AuditEvent::Resurfaced);
    assert_eq!(newest.cause, Some(AuditCause::NewHead));
}

// ── Perri round 2: the import marker ─────────────────────────────────────────

/// The import marker file, parsed, when it is on disk.
fn marker_on_disk(h: &Harness) -> Option<Value> {
    let text = std::fs::read_to_string(h.state_dir().join(IMPORT_MARKER_FILE)).ok()?;
    Some(serde_json::from_str(&text).expect("the marker is JSON"))
}

/// The holds file as the first build wrote it: the import marker rides inside
/// the file, next to the entries, and there is no marker file.
fn write_holds_file_with_in_file_marker(h: &Harness, entries: &[HiddenEntry], imported: u32) {
    std::fs::create_dir_all(h.state_dir()).unwrap();
    let file = json!({
        "entries": entries,
        "import_done": {"at": rfc(ts(START) - Span::hours(2)), "imported": imported},
    });
    std::fs::write(
        h.state_dir().join(HOLDS_FILE),
        serde_json::to_vec(&file).unwrap(),
    )
    .unwrap();
    let _ = std::fs::remove_file(h.state_dir().join(IMPORT_MARKER_FILE));
}

#[tokio::test]
async fn a_marker_an_earlier_build_kept_in_the_holds_file_gets_its_own_file_at_once_and_survives_later_saves(
) {
    let mut h = Harness::new().await;
    h.poll().await;
    write_holds_file_with_in_file_marker(
        &h,
        &[manual_entry(ManualState::Ignored, "sha-b", true)],
        1,
    );
    assert!(marker_on_disk(&h).is_none(), "no marker file yet");

    restart(&mut h);
    let done = h
        .caches
        .manual
        .store
        .import_done()
        .expect("the old marker is read");
    assert_eq!(done.imported, 1);
    assert!(
        h.caches.manual.store.get(REPO, B).is_some(),
        "the entry loaded too"
    );
    let marker = marker_on_disk(&h).expect("the marker file is written at load");
    assert_eq!(marker["imported"], 1);

    // Saving the holds file must not take the marker with it.
    let (applied, r) = h.ok(unhide(B));
    assert!(applied.changed);
    assert!(r.visible("B"));
    restart(&mut h);
    assert_eq!(
        h.caches.manual.store.import_done().map(|d| d.imported),
        Some(1),
        "the marker survives a save of the holds file"
    );
    assert!(marker_on_disk(&h).is_some());
    assert!(h.caches.manual.store.get(REPO, B).is_none());

    // So Perri's file is never imported over what the operator cleared.
    write_import_file(&h, B_IMPORT_LINE);
    let outcome = run_import(&mut h).await;
    assert!(!outcome.ran);
    assert_eq!(outcome, ImportOutcome::default());
    assert!(h.caches.manual.store.get(REPO, B).is_none());
    assert!(h
        .history(B)
        .iter()
        .all(|e| e.event != AuditEvent::Imported && e.event != AuditEvent::ImportedSkipped));
    let r = h.poll().await;
    assert!(r.visible("B"), "B was not hidden again");
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));
}

#[tokio::test]
async fn an_import_whose_marker_cannot_be_saved_imports_nothing_and_runs_once_the_marker_can_be_saved(
) {
    let mut h = Harness::new().await;
    h.poll().await;
    restart(&mut h);
    assert!(h.caches.manual.store.import_done().is_none());

    // Only the marker cannot be written: a non-empty directory sits where the
    // file goes, while the holds file would still save.
    let marker = h.state_dir().join(IMPORT_MARKER_FILE);
    std::fs::create_dir_all(marker.join("in-the-way")).unwrap();
    write_import_file(&h, B_IMPORT_LINE);

    let outcome = run_import(&mut h).await;
    assert!(!outcome.ran);
    assert_eq!(outcome.imported, 0);
    assert_eq!(outcome, ImportOutcome::default());
    assert!(
        h.caches.manual.store.get(REPO, B).is_none(),
        "no state without a marker"
    );
    assert!(h.history(B).is_empty());
    assert!(
        h.audit_lines()
            .iter()
            .all(|l| l["event"] != "imported" && l["event"] != "imported_skipped"),
        "nothing audited as imported or skipped"
    );
    let r = h.poll().await;
    assert!(r.visible("B"));
    assert_eq!(r.placed("B").map(|p| p.0), Some(NeedsYou));

    // The marker can be written again: the import runs, once.
    std::fs::remove_dir_all(&marker).unwrap();
    restart(&mut h);
    let outcome = run_import(&mut h).await;
    assert!(outcome.ran);
    assert_eq!(outcome.imported, 1);
    assert!(marker.is_file(), "the marker is on disk");
    let r = h.poll().await;
    assert_eq!(r.placed("B"), Some((Ignored, ManualIgnore)));

    restart(&mut h);
    assert_eq!(run_import(&mut h).await, ImportOutcome::default());
    assert_eq!(h.caches.manual.store.entries().len(), 1);
    let imported_lines = h
        .audit_lines()
        .into_iter()
        .filter(|l| l["number"] == B && l["event"] == "imported")
        .count();
    assert_eq!(imported_lines, 1, "imported exactly once");
}

// ── Approved replies and the manual states ───────────────────────────────────

/// A is approved at its head, then its author (alice) commented: the rules
/// place it in Approved replies.
fn approve_a_and_let_the_author_reply(h: &mut Harness) {
    let head = h.world.pr("A")["head"].as_str().unwrap().to_owned();
    let p = h.world.pr("A");
    p["reviews"] = json!([{"author": ME, "state": "APPROVED",
                           "at": "2026-12-14T10:00:00Z", "commit": head}]);
    p["search"] = json!(["reviewed"]);
    p["updated_at"] = json!("2026-12-14T10:00:05Z");
    h.world.push_timeline(
        "A",
        json!({"__typename": "IssueComment",
               "author": {"login": "alice", "__typename": "User"},
               "createdAt": "2026-12-14T20:00:00Z"}),
    );
}

async fn harness_with_an_approved_reply() -> Harness {
    let mut h = Harness::new().await;
    approve_a_and_let_the_author_reply(&mut h);
    let r = h.poll().await;
    assert_eq!(
        r.placed("A"),
        Some((QueueGroup::ApprovedReplies, QueueReason::AuthorReplied))
    );
    assert!(!r.visible("A"));
    h
}

#[tokio::test]
async fn a_defer_an_ignore_and_a_hold_each_win_over_approved_replies() {
    for (label, op, group, reason) in [
        (
            "defer",
            defer(A, "later", None, None),
            QueueGroup::Deferred,
            QueueReason::ManualDefer,
        ),
        (
            "ignore",
            ignore(A, "not mine", None),
            QueueGroup::Ignored,
            QueueReason::ManualIgnore,
        ),
        (
            "hold",
            hold(A, "parked"),
            QueueGroup::Held,
            QueueReason::ManualHold,
        ),
    ] {
        let mut h = harness_with_an_approved_reply().await;
        let (applied, r) = h.ok(op);
        assert!(applied.changed, "{label}");
        assert_eq!(applied.row_group, group, "{label}");
        assert_eq!(r.placed("A"), Some((group, reason)), "{label}");
        assert_eq!(r.counts().approved_replies, 0, "{label}");
        // Poll after poll, the manual state still wins.
        for _ in 0..2 {
            let r = h.poll().await;
            assert_eq!(r.placed("A"), Some((group, reason)), "{label}");
            assert_eq!(r.counts().approved_replies, 0, "{label}");
        }
    }
}

#[tokio::test]
async fn unhide_on_an_approved_replies_row_changes_nothing() {
    let mut h = harness_with_an_approved_reply().await;
    let before = h.poll().await.revision();
    let history = h.history(A).len();
    let (applied, r) = h.ok(unhide(A));
    assert!(!applied.changed, "nothing to show or clear");
    assert_eq!(applied.row_group, QueueGroup::ApprovedReplies);
    assert_eq!(applied.revision, Some(before));
    assert_eq!(
        r.placed("A"),
        Some((QueueGroup::ApprovedReplies, QueueReason::AuthorReplied))
    );
    assert!(!r.visible("A"));
    assert!(
        h.caches.manual.store.get(REPO, A).is_none(),
        "no state stored"
    );
    assert_eq!(h.history(A).len(), history);
    // And it stays quiet afterwards.
    let r = h.poll().await;
    assert_eq!(r.counts().approved_replies, 1);
    assert!(!r.visible("A"));
}

#[tokio::test]
async fn unhiding_a_deferred_approved_replies_row_returns_it_to_approved_replies_not_needs_you() {
    let mut h = harness_with_an_approved_reply().await;
    h.ok(defer(A, "later", None, None));
    let (applied, r) = h.ok(unhide(A));
    assert!(applied.changed);
    assert_eq!(applied.row_group, QueueGroup::ApprovedReplies);
    assert_eq!(
        r.placed("A"),
        Some((QueueGroup::ApprovedReplies, QueueReason::AuthorReplied))
    );
    assert!(!r.visible("A"));
    assert_eq!(r.counts().needs_you, 1, "only B");
}

#[tokio::test]
async fn a_mention_after_a_manual_state_still_clears_it_and_shows_an_approved_pr() {
    for (label, op) in [
        ("defer", defer(A, "later", None, None)),
        ("ignore", ignore(A, "not mine", None)),
        ("hold", hold(A, "parked")),
    ] {
        let mut h = harness_with_an_approved_reply().await;
        h.ok(op);
        // The clock stands at START; this mention is after the state was set.
        h.world.push_timeline(
            "A",
            json!({"__typename": "MentionedEvent",
                   "actor": {"login": ME, "__typename": "User"},
                   "createdAt": "2026-12-15T11:00:00Z"}),
        );
        h.world.pr("A")["updated_at"] = json!("2026-12-15T13:00:00Z");
        let r = h.poll().await;
        assert_eq!(
            r.placed("A"),
            Some((QueueGroup::NeedsYou, QueueReason::MentionedYou)),
            "{label}"
        );
        assert!(r.visible("A"), "{label}");
        assert!(h.caches.manual.store.get(REPO, A).is_none(), "{label}");
    }
}

#[tokio::test]
async fn a_new_head_clears_a_defer_on_an_approved_reply_and_the_row_is_new_commits() {
    let mut h = harness_with_an_approved_reply().await;
    h.ok(defer(A, "later", None, None));
    h.world.pr("A")["head"] = json!("sha-a-next");
    h.world.touch("A");
    let r = h.poll().await;
    assert_eq!(
        r.placed("A"),
        Some((QueueGroup::NeedsYou, QueueReason::NewCommits))
    );
}
