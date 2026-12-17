//! The manual states of the curated queue (defer, ignore, hold, "show in Needs
//! you") end to end: a fake GitHub, the daemon's own ledger, and the closed
//! vocabulary an operator or a client sees.
//!
//! The world is the same synthetic 13-PR queue as `perri_curation_queue.rs`
//! (`tests/fixtures/perri_curation/queue_2026_12_15.json`).  Time is a
//! `FixedClock` the test holds: no test reads the machine's clock or zone.

use std::collections::HashMap;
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
use nostromo::data::perri_curation::{
    ManualState, QueueCounts, QueueGroup, QueueReason, Resurface, SetBy, SetByKind,
};
use nostromo::data::perri_queue::{PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{
    apply_queue_op, PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE,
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
}

impl World {
    fn load() -> Self {
        let v: Value = serde_json::from_str(FIXTURE).unwrap();
        World {
            prs: v["prs"].as_array().unwrap().clone(),
            probes: HashMap::new(),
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
            Mock::given(method("POST"))
                .and(path("/graphql"))
                .and(body_string_contains("PrActivity"))
                .and(body_string_contains(format!("\"number\":{n}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(self.activity(p)))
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
    assert_eq!(r.revision(), first.revision);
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
            Command::History { .. } => panic!("an apply was sent"),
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
    assert!(applied.revision > before);
    let after = h.poll().await.revision();
    assert_eq!(after, applied.revision);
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
