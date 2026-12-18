// Shared through `include!` (like `act_world.rs`): the Perri queue as a daemon
// keeps it, for a test that changes it from outside.
//
// The real queue source polls a fake GitHub once (the synthetic 13-PR queue of
// 2026-12-15, `tests/fixtures/perri_curation/queue_2026_12_15.json`, the one
// `tests/mcp_perri_queue_ops.rs` uses), and a stand-in for its run loop serves
// the `HiddenStoreHandle` the way the source does: apply the op to the ledger
// with the daemon's own `apply_queue_op`, publish the re-rendered queue when
// something changed, publish the store. The fake GitHub records every request,
// so a test can say what reached it.
//
// Time is a `FixedClock`: no test reads the machine's clock or zone for the
// queue. The including file brings `Arc`, `Mutex`, `Duration`, `json`, `Value`
// and `TempDir` into scope (as `act_world.rs` does) and imports nothing below.
//
// The queue's loop applies an op synchronously and never touches the network,
// so it may run on any worker; only the first poll (below) needs the fake's
// address, which the test's own thread holds.

use std::sync::atomic::AtomicUsize;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use nostromo::config::Config;
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_curation::clock::FixedClock;
use nostromo::data::perri_curation::handle::{Command, HiddenStoreHandle, ManualStates};
use nostromo::data::perri_curation::revision::RevisionTracker;
use nostromo::data::perri_curation::store::HiddenEntry;
use nostromo::data::perri_curation::QueueGroup;
use nostromo::data::perri_queue::{PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{
    apply_queue_op, republished_snapshot, PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE,
};
use nostromo::data::perri_suppress::SuppressStore;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const OPERATOR: &str = "operator";
const QUEUE_FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/perri_curation/queue_2026_12_15.json"
));
const REPO: &str = "example-org/app";
const QUEUE_START: &str = "2026-12-15T10:00:00Z";

// The fixture's PRs.
/// In Needs you.
const PR_NEEDS_YOU: u64 = 101;
/// In Needs you.
const PR_NEEDS_YOU_TOO: u64 = 102;
/// Waiting on its author, with no manual state.
const PR_AWAITING_AUTHOR: u64 = 111;
/// A dependabot bump the rules hold.
const PR_RULE_HELD: u64 = 121;
/// A dependabot bump whose checks are failing: waiting on its checks.
const PR_WAITING_ON_CHECKS: u64 = 131;
/// In no ledger.
const PR_NOT_IN_LEDGER: u64 = 999;

fn queue_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

/// The fake GitHub's answers for the fixture's PRs.
async fn mount_fake_github(server: &MockServer) {
    let fixture: Value = serde_json::from_str(QUEUE_FIXTURE).unwrap();
    let prs = fixture["prs"].as_array().unwrap().clone();
    let search = |kind: &str| -> Vec<Value> {
        prs.iter()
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
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": search(kind)})))
            .mount(server)
            .await;
    }
    for p in &prs {
        let n = p["number"].as_u64().unwrap();
        let head = p["head"].as_str().unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/repos/{REPO}/pulls/{n}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "head": {"sha": head, "ref": p["head_ref"]},
                "state": "open",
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
        let (status, conclusion) = match p["ci"].as_str().unwrap() {
            "failure" => ("completed", json!("failure")),
            "pending" => ("in_progress", Value::Null),
            _ => ("completed", json!("success")),
        };
        Mock::given(method("GET"))
            .and(path(format!("/repos/{REPO}/commits/{head}/check-runs")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "check_runs": [{
                    "name": "build", "status": status, "conclusion": conclusion,
                    "id": 1, "app": {"slug": "github-actions"}, "output": {}
                }]
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("PrActivity"))
            .and(body_string_contains(format!("\"number\":{n}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(queue_activity(p)))
            .mount(server)
            .await;
    }
}

fn queue_activity(p: &Value) -> Value {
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
                        "name": null,
                        "email": null,
                    }]},
                }})
            })
            .collect();
        pr["commits"] = json!({"totalCount": commits.len(), "nodes": nodes});
    }
    json!({"data": {"repository": {"pullRequest": pr}}})
}

/// The queue of a daemon whose manual states live in its own store (`Home`).
struct QueueSide {
    /// What the daemon puts on its session manager.
    handle: HiddenStoreHandle,
    published: Arc<watch::Sender<Option<PrQueueSnapshot>>>,
    /// A published queue has a reader, as the daemon's has: `send` on a watch
    /// with no receiver stores nothing.
    _reader: watch::Receiver<Option<PrQueueSnapshot>>,
    /// How many `Apply` commands the run loop has served.
    applies: Arc<AtomicUsize>,
    server: MockServer,
    _dir: TempDir,
    _loop: JoinHandle<()>,
}

impl QueueSide {
    /// Poll the fake GitHub once and serve the handle from a stand-in run loop.
    /// Needs a multi-thread runtime only because the daemon's apply does.
    async fn start() -> QueueSide {
        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        let dir = TempDir::new().unwrap();
        let hosts_path = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts_path,
            "github.com:\n  oauth_token: test-token\n  user: operator\n  git_protocol: https\n",
        )
        .unwrap();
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
        let state_dir = dir.path().join("queue-state");
        let clock = Arc::new(FixedClock::new(queue_ts(QUEUE_START), Tz::UTC));
        let mut caches = QueueCaches {
            revision: RevisionTracker::load(&state_dir),
            manual: ManualStates::load(&state_dir, clock),
            ..Default::default()
        };
        let source = PerriQueueNativeSource::new(config);
        mount_fake_github(&server).await;
        let first = source
            .fetch(&client, OPERATOR, &mut caches, &suppress)
            .await
            .expect("the first poll of the fake");

        let (queue_tx, reader) = watch::channel(Some(first));
        let published = Arc::new(queue_tx);
        let (handle, mut commands) = HiddenStoreHandle::channel("example-primary");
        let applies = Arc::new(AtomicUsize::new(0));
        let served = Arc::clone(&published);
        let counted = Arc::clone(&applies);
        let run_loop = tokio::spawn(async move {
            while let Some(cmd) = commands.recv().await {
                match cmd {
                    Command::Apply { op, actor, reply } => {
                        counted.fetch_add(1, Ordering::SeqCst);
                        let answer =
                            match apply_queue_op(&mut caches, OPERATOR, &suppress, &op, &actor) {
                                Ok((applied, rendered)) => {
                                    if applied.changed {
                                        let current = served.borrow().clone();
                                        if let Some(current) = current {
                                            let _ = served.send(Some(republished_snapshot(
                                                &current, rendered,
                                            )));
                                        }
                                    }
                                    Ok(applied)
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
                    // A satellite's traffic: this loop is a primary's.
                    Command::Sync { .. } | Command::MirrorLost => {}
                }
                commands.publish(&caches.manual.store);
            }
        });
        QueueSide {
            handle,
            published,
            _reader: reader,
            applies,
            server,
            _dir: dir,
            _loop: run_loop,
        }
    }

    /// The queue as the daemon last published it (what the next state shows).
    fn published(&self) -> PrQueueSnapshot {
        self.published.borrow().clone().expect("a published queue")
    }

    fn revision(&self) -> u64 {
        self.published().curation.expect("curation").revision
    }

    /// The row for `number`, wherever the published queue shows it.
    fn row(&self, number: u64) -> PrQueueItem {
        let queue = self.published();
        queue
            .items
            .into_iter()
            .chain(queue.hidden)
            .find(|i| i.number == number)
            .unwrap_or_else(|| panic!("PR {number} is in no published row"))
    }

    fn group_of(&self, number: u64) -> QueueGroup {
        self.row(number).group.expect("every row has a group")
    }

    /// The manual states the store holds (after the run loop published them).
    fn states(&self) -> Arc<Vec<HiddenEntry>> {
        self.handle.snapshot()
    }

    fn applies(&self) -> usize {
        self.applies.load(Ordering::SeqCst)
    }

    /// Every request the fake GitHub has seen: `(method, path, lowercased body)`.
    async fn github_requests(&self) -> Vec<(String, String, String)> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .map(|r| {
                (
                    r.method.to_string(),
                    r.url.path().to_owned(),
                    String::from_utf8_lossy(&r.body).to_lowercase(),
                )
            })
            .collect()
    }
}
