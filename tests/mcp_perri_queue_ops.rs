//! Perri's own queue tools, from outside: the real tool dispatch, a daemon-hosted
//! MCP state, and the real queue source's ledger fed by a fake GitHub
//! (the synthetic 13-PR queue of 2026-12-15 in
//! `tests/fixtures/perri_curation/queue_2026_12_15.json`).
//!
//! * The default `perri.list_pr_queue` is the Needs you list; `include_hidden`
//!   is every row in the fixed group order; `perri.get_state` carries the
//!   counts and the queue's revision.
//! * The pane's `pr_list` source carries every row and the counts.
//! * Perri's session defers, ignores, holds and unhides; the row moves, the
//!   next published queue shows it, and the row says who set it.
//! * Nobody else may: another agent's focus is `not_permitted`, a caller no
//!   focus registered is `unidentified_caller`, a session a network peer is
//!   steering is neither offered the tools nor allowed the full list.
//! * Every argument is bounded; a refusal changes nothing.
//! * `perri.load_pr` says where the PR stands in the queue.
//! * Nothing here writes to GitHub, or reads from it.
//!
//! No test reads the machine's clock or zone: time is a `FixedClock`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use nostromo::config::Config;
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_curation::clock::FixedClock;
use nostromo::data::perri_curation::handle::{Command, HiddenStoreHandle, ManualStates};
use nostromo::data::perri_curation::revision::RevisionTracker;
use nostromo::data::perri_queue::PrQueueSnapshot;
use nostromo::data::perri_queue_native::{
    apply_queue_op, republished_snapshot, PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE,
};
use nostromo::data::perri_suppress::SuppressStore;
use nostromo::ipc::pane_registry::{PaneRegistry, SplitPosition};
use nostromo::ipc::protocol::{FocusMeta, PaneContentWire, ServerMsg};
use nostromo::ipc::SessionManager;
use nostromo::mcp::pane_sources::bound_pane_contents;
use nostromo::mcp::tools::{dispatch, tool_descriptors_for, ToolResult};
use nostromo::mcp::{DaemonMcpBackend, McpSharedState, PerriDaemonState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ME: &str = "operator";
const FIXTURE: &str = include_str!("fixtures/perri_curation/queue_2026_12_15.json");
const REPO: &str = "example-org/app";
const START: &str = "2026-12-15T10:00:00Z";

// The fixture's PRs.
const A: u64 = 101;
const B: u64 = 102;
const W1: u64 = 111;
const H1: u64 = 121;
const R1: u64 = 131;
/// Added by the tests that need it: the operator approved it at its head.
const APPROVED: u64 = 141;
/// Approved at its head, and the author only replied since.
const REPLIED: u64 = 142;
/// Approved at its head, and I was mentioned since (a stronger cause).
const MENTIONED: u64 = 143;

/// A registered focus running Perri.
const PERRI: &str = "perri-review";
/// The built-in Perri focus: registered, with no agent name of its own.
const BUILTIN_PERRI: &str = "perri";
/// A registered focus running another agent.
const CODY: &str = "cody-ok";
/// A Perri focus a network peer has been steering.
const NET_PERRI: &str = "perri-net";
/// Nobody registered: any local process can claim a name.
const STRANGER: &str = "cody-stranger";

const FIVE_TOOLS: [&str; 5] = [
    "perri.defer_pr",
    "perri.ignore_pr",
    "perri.hold_pr",
    "perri.unhide_pr",
    "perri.list_hidden",
];

fn ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

// ── The fake GitHub ──────────────────────────────────────────────────────────

struct World {
    prs: Vec<Value>,
}

impl World {
    fn load() -> Self {
        let v: Value = serde_json::from_str(FIXTURE).unwrap();
        World {
            prs: v["prs"].as_array().unwrap().clone(),
        }
    }

    /// A PR the operator approved at its current head, with nothing since.
    fn add_approved_at_head(&mut self) {
        self.prs.push(json!({
            "id": "P", "repo": REPO, "number": APPROVED, "author": "frank",
            "author_type": "User", "title": "feat: already approved",
            "head_ref": "feature/approved", "head": "sha-p",
            "updated_at": "2026-12-14T10:00:05Z",
            "search": ["needs", "reviewed"], "ci": "success",
            "reviews": [{
                "author": ME, "state": "APPROVED",
                "at": "2026-12-14T10:00:00Z", "commit": "sha-p"
            }],
            "timeline": [], "commits": null
        }));
    }

    /// A PR the operator approved at its current head, with `timeline`
    /// events after the approval.
    fn add_approved_with_events(&mut self, number: u64, timeline: Vec<Value>) {
        self.prs.push(json!({
            "id": format!("P{number}"), "repo": REPO, "number": number, "author": "frank",
            "author_type": "User", "title": format!("feat: approved {number}"),
            "head_ref": format!("feature/approved-{number}"), "head": format!("sha-{number}"),
            "updated_at": "2026-12-14T20:00:05Z",
            "search": ["needs", "reviewed"], "ci": "success",
            "reviews": [{
                "author": ME, "state": "APPROVED",
                "at": "2026-12-14T10:00:00Z", "commit": format!("sha-{number}")
            }],
            "timeline": timeline, "commits": null
        }));
    }

    /// The operator approved REPLIED, then its author commented; and MENTIONED,
    /// then someone mentioned the operator.
    fn add_approved_then_replied_and_mentioned(&mut self) {
        let user = |l: &str| json!({"login": l, "__typename": "User"});
        self.add_approved_with_events(
            REPLIED,
            vec![
                json!({"__typename": "IssueComment", "author": user("frank"),
                        "createdAt": "2026-12-14T20:00:00Z"}),
            ],
        );
        self.add_approved_with_events(
            MENTIONED,
            vec![
                json!({"__typename": "IssueComment", "author": user("frank"),
                       "createdAt": "2026-12-14T20:00:00Z"}),
                json!({"__typename": "MentionedEvent", "actor": user(ME),
                       "createdAt": "2026-12-14T20:00:01Z"}),
            ],
        );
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
                .respond_with(ResponseTemplate::new(200).set_body_json(self.activity(p)))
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
}

// ── The rig ──────────────────────────────────────────────────────────────────

fn focus(tag: &str, agent: &str) -> FocusMeta {
    FocusMeta {
        no_codebase: None,
        tag: tag.into(),
        display_name: tag.into(),
        agent_name: agent.into(),
        project_name: None,
        org: None,
        is_built_in: false,
        session_summary: None,
        label: None,
        project_path: None,
        select_for_client: None,
        initial_model: None,
        initial_effort: None,
        cwd: None,
        keep_running: None,
        started_from: None,
    }
}

/// A daemon-hosted MCP state with its focuses registered, and no queue wired.
fn daemon_state(
    dir: &TempDir,
) -> (
    McpSharedState,
    Arc<Mutex<SessionManager>>,
    Arc<Mutex<PaneRegistry>>,
) {
    let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
        dir.path().join("panes.json"),
    )));
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.path().join("sessions.json"),
    )));
    let (broadcast_tx, _rx) = broadcast::channel::<ServerMsg>(64);
    let backend = DaemonMcpBackend {
        pane_registry: Arc::clone(&pane_registry),
        session_mgr: Arc::clone(&session_mgr),
        broadcast_tx,
        perri: PerriDaemonState {
            state_dir: Some(dir.path().join("perri-state")),
            pr_refresh_tx: None,
            queue_refresh_tx: None,
            selected_index: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            settle_timeout: Duration::from_millis(100),
        },
        decisions: Arc::new(Mutex::new(
            nostromo::ipc::decisions::DecisionRegistry::default(),
        )),
        tickets: Default::default(),
        tracker: Default::default(),
        terminals: nostromo::terminal::TerminalAgentApi::in_memory(),
        pane_policy: Default::default(),
        visuals: Default::default(),
    };
    let state = McpSharedState::for_daemon(backend);
    {
        let mut mgr = session_mgr.lock().unwrap();
        mgr.set_focus_registry(vec![
            focus(PERRI, "perri"),
            focus(BUILTIN_PERRI, ""),
            focus(CODY, "cody"),
            focus(NET_PERRI, "perri"),
        ]);
        mgr.sensitive_tags().mark_network_driven(NET_PERRI);
    }
    (state, session_mgr, pane_registry)
}

struct Rig {
    state: McpSharedState,
    queue: Arc<watch::Sender<Option<PrQueueSnapshot>>>,
    handle: HiddenStoreHandle,
    /// Commands the queue source's run loop has been asked to serve.
    commands_seen: Arc<AtomicUsize>,
    server: MockServer,
    _dir: TempDir,
    _loop: JoinHandle<()>,
}

impl Rig {
    async fn new() -> Rig {
        Rig::with_world(World::load()).await
    }

    /// The real queue source polls the fake once; a stand-in for its run loop
    /// then serves the handle the way the source does: apply the op to the
    /// ledger, and publish the re-rendered queue when something changed.
    async fn with_world(world: World) -> Rig {
        let server = MockServer::start().await;
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));
        let dir = TempDir::new().unwrap();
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
        let state_dir = dir.path().join("queue-state");
        let clock = Arc::new(FixedClock::new(ts(START), Tz::UTC));
        let mut caches = QueueCaches {
            revision: RevisionTracker::load(&state_dir),
            manual: ManualStates::load(&state_dir, clock),
            ..Default::default()
        };
        let source = PerriQueueNativeSource::new(config);
        world.mount(&server).await;
        let first = source
            .fetch(&client, ME, &mut caches, &suppress)
            .await
            .expect("the first poll of the fake");

        let (queue_tx, queue_rx) = watch::channel(Some(first));
        let queue = Arc::new(queue_tx);
        let (handle, mut commands) = HiddenStoreHandle::channel("test-mac");
        let commands_seen = Arc::new(AtomicUsize::new(0));
        let served = Arc::clone(&queue);
        let seen = Arc::clone(&commands_seen);
        let run_loop = tokio::spawn(async move {
            while let Some(cmd) = commands.recv().await {
                seen.fetch_add(1, Ordering::SeqCst);
                match cmd {
                    Command::Apply { op, actor, reply } => {
                        let answer = match apply_queue_op(&mut caches, ME, &suppress, &op, &actor) {
                            Ok((applied, rendered)) => {
                                if applied.changed {
                                    let current = served.borrow().clone();
                                    if let Some(current) = current {
                                        let _ = served
                                            .send(Some(republished_snapshot(&current, rendered)));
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

        let (mut state, session_mgr, pane_registry) = daemon_state(&dir);
        state.perri_queue_rx = queue_rx;
        session_mgr
            .lock()
            .unwrap()
            .configure_perri_queue_handle(handle.clone());
        {
            let mut reg = pane_registry.lock().unwrap();
            reg.init_focus("perri");
            reg.create_pane("perri", "queue", SplitPosition::Right, "repl")
                .unwrap();
            reg.bind_source("perri", "queue", "perri.list_pr_queue");
        }
        Rig {
            state,
            queue,
            handle,
            commands_seen,
            server,
            _dir: dir,
            _loop: run_loop,
        }
    }

    fn published(&self) -> PrQueueSnapshot {
        self.queue.borrow().clone().expect("a published queue")
    }

    fn revision(&self) -> u64 {
        self.published().curation.expect("curation").revision
    }

    async fn call(&self, tool: &str, args: Value, tag: Option<&str>) -> Value {
        match dispatch(tool, Some(&args), &self.state, tag).await {
            ToolResult::Ok(content) => parse(&content),
            ToolResult::Forbidden(why) => panic!("{tool} was forbidden: {why}"),
            ToolResult::UnknownTool(n) => panic!("{tool} is unknown: {n}"),
            ToolResult::TerminalForbidden { .. } => panic!("{tool} was taken for a terminal verb"),
        }
    }

    /// A call by Perri's own session.
    async fn perri(&self, tool: &str, args: Value) -> Value {
        self.call(tool, args, Some(PERRI)).await
    }

    /// What the pane source carries right now: the `pr_list` the daemon pushes.
    fn pane(&self) -> (Vec<nostromo::ipc::protocol::PrListItem>, Option<Value>) {
        let frames = bound_pane_contents(&self.state);
        let content = frames
            .into_iter()
            .find_map(|m| match m {
                ServerMsg::PaneContent {
                    tag,
                    pane_id,
                    content,
                    ..
                } if tag == "perri" && pane_id == "queue" => Some(content),
                _ => None,
            })
            .expect("the queue pane has content");
        match content {
            PaneContentWire::PrList { items, curation } => {
                (items, curation.map(|c| serde_json::to_value(c).unwrap()))
            }
            other => panic!("expected a pr_list, got {other:?}"),
        }
    }

    /// Every request the fake GitHub has seen: `(method, path)`.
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

fn parse(content: &[Value]) -> Value {
    let text = content[0]["text"].as_str().expect("text content");
    serde_json::from_str(text).expect("tool content is JSON")
}

fn numbers(rows: &Value) -> Vec<u64> {
    rows.as_array()
        .unwrap_or_else(|| panic!("an array of rows, got {rows}"))
        .iter()
        .map(|r| r["number"].as_u64().unwrap())
        .collect()
}

fn groups(rows: &Value) -> Vec<String> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r["group"].as_str().unwrap().to_owned())
        .collect()
}

fn row(rows: &Value, number: u64) -> Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|r| r["number"] == number)
        .unwrap_or_else(|| panic!("no row {number} in {rows}"))
        .clone()
}

fn args(pr: u64, reason: &str) -> Value {
    json!({ "repo": REPO, "pr": pr, "reason": reason })
}

fn every_row() -> Value {
    json!({ "include_hidden": true })
}

fn names(descriptors: &[Value]) -> Vec<String> {
    descriptors
        .iter()
        .filter_map(|d| d["name"].as_str().map(str::to_owned))
        .collect()
}

/// Nothing changed in the store or the published queue since `revision`.
fn assert_nothing_changed(rig: &Rig, revision: u64, what: &str) {
    assert!(
        rig.handle.snapshot().is_empty(),
        "{what}: the store holds a note"
    );
    assert_eq!(rig.revision(), revision, "{what}: the revision moved");
}

// ── Q3-1: the default list, the full list, the counts ────────────────────────

#[tokio::test]
async fn the_default_list_is_exactly_the_rows_in_needs_you() {
    let rig = Rig::new().await;
    let out = rig.perri("perri.list_pr_queue", json!({})).await;
    let mut got = numbers(&out);
    got.sort_unstable();
    assert_eq!(got, [A, B]);
    assert!(groups(&out).iter().all(|g| g == "needs_you"));
    // Absent arguments and an explicit false are the same default.
    assert_eq!(
        rig.perri("perri.list_pr_queue", json!({ "include_hidden": false }))
            .await,
        out
    );
}

#[tokio::test]
async fn get_state_carries_the_counts_and_the_revision_of_the_published_queue() {
    let rig = Rig::new().await;
    let out = rig.perri("perri.get_state", json!({})).await;
    assert_eq!(
        out["counts"],
        json!({
            "needs_you": 2, "bumps_ready": 0, "awaiting_author": 5,
            "approved_replies": 0, "held": 5, "deferred": 0, "ignored": 0, "ci_not_ready": 1
        })
    );
    assert_eq!(out["queue_revision"], rig.revision());
    let mut queue = numbers(&out["queue"]);
    queue.sort_unstable();
    assert_eq!(queue, [A, B], "queue is the Needs you list");
}

#[tokio::test]
async fn include_hidden_returns_all_thirteen_rows_in_group_order_and_each_hidden_row_says_why() {
    let rig = Rig::new().await;
    let out = rig.perri("perri.list_pr_queue", every_row()).await;
    assert_eq!(numbers(&out).len(), 13);

    // The fixed order: needs_you, bumps_ready, awaiting_author, held,
    // deferred, ignored, ci_not_ready.
    let order = [
        "needs_you",
        "bumps_ready",
        "awaiting_author",
        "held",
        "deferred",
        "ignored",
        "ci_not_ready",
    ];
    let rank = |g: &str| order.iter().position(|o| *o == g).unwrap();
    let seen = groups(&out);
    assert!(
        seen.windows(2).all(|w| rank(&w[0]) <= rank(&w[1])),
        "rows are not in the fixed group order: {seen:?}"
    );
    let count = |g: &str| seen.iter().filter(|s| *s == g).count();
    assert_eq!(
        (
            count("needs_you"),
            count("awaiting_author"),
            count("held"),
            count("ci_not_ready")
        ),
        (2, 5, 5, 1)
    );

    for r in out.as_array().unwrap() {
        if r["group"] == "needs_you" {
            continue;
        }
        assert!(
            r["reason"].as_str().is_some_and(|s| !s.is_empty()),
            "a hidden row says why: {r}"
        );
        assert_eq!(r["reason_code"], r["group"], "{r}");
        assert!(r["chip"].is_string(), "every row carries its chip: {r}");
        // Every hidden row says who and when; an automatic one says the rule,
        // and when the queue last placed it.
        assert!(
            r["set_by"]["kind"].is_string(),
            "a hidden row says who: {r}"
        );
        assert!(r["set_at"].is_string(), "a hidden row says when: {r}");
    }
    // A row a rule holds says it was a rule, and so does one waiting on its author.
    assert_eq!(row(&out, H1)["set_by"]["kind"], "rule");
    assert_eq!(row(&out, W1)["set_by"]["kind"], "rule");
}

#[tokio::test]
async fn a_dependabot_row_carries_its_bump_facts() {
    let rig = Rig::new().await;
    let out = rig.perri("perri.list_pr_queue", every_row()).await;
    let h1 = row(&out, H1);
    assert_eq!(h1["update_type"], "major", "left-pad 1.4.2 to 2.0.0: {h1}");
    assert_eq!(h1["ecosystem"], "npm", "{h1}");
    assert!(
        row(&out, A).get("update_type").is_none(),
        "a human's PR carries no bump facts"
    );
}

// ── Q3-2: the pane keeps every row and the counts ────────────────────────────

#[tokio::test]
async fn the_pane_source_carries_all_thirteen_rows_and_the_curation() {
    let rig = Rig::new().await;
    // The tool's default list is two rows; the pane is not shortened by it.
    assert_eq!(
        numbers(&rig.perri("perri.list_pr_queue", json!({})).await).len(),
        2
    );
    let (items, curation) = rig.pane();
    assert_eq!(items.len(), 13);
    let curation = curation.expect("the pane carries the counts and revision");
    assert_eq!(curation["revision"], rig.revision());
    assert_eq!(curation["counts"]["awaiting_author"], 5);
    assert_eq!(curation["counts"]["needs_you"], 2);

    let mut by_group: HashMap<String, usize> = HashMap::new();
    for i in &items {
        let g = serde_json::to_value(i.group.expect("every pane row has a group")).unwrap();
        *by_group.entry(g.as_str().unwrap().to_owned()).or_default() += 1;
    }
    assert_eq!(by_group["needs_you"], 2);
    assert_eq!(by_group["awaiting_author"], 5);
    assert_eq!(by_group["held"], 5);
    assert_eq!(by_group["ci_not_ready"], 1);
    assert!(
        items
            .iter()
            .filter(|i| i.group != Some(nostromo::data::perri_curation::QueueGroup::NeedsYou))
            .all(|i| i.reason.as_deref().is_some_and(|r| !r.is_empty())),
        "a hidden pane row says why"
    );
}

// ── Q3-3: Perri parks a PR and the queue moves ───────────────────────────────

#[tokio::test]
async fn perri_ignoring_a_pr_moves_it_to_ignored_and_the_next_published_queue_shows_it() {
    let rig = Rig::new().await;
    let before = rig.revision();
    let r = rig
        .perri("perri.ignore_pr", args(A, "not in our area"))
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["group"], "ignored", "{r}");
    assert_eq!(r["row"]["number"], A);
    assert!(r["revision"].as_u64().unwrap() > before, "{r}");
    assert_eq!(r["revision"], rig.revision());

    // list_hidden lists it, and says who and when.
    let hidden = rig.perri("perri.list_hidden", json!({})).await;
    let a = row(&hidden, A);
    assert_eq!(a["state"], "ignored");
    assert_eq!(a["reason"], "not in our area");
    assert_eq!(a["set_by"], json!({ "kind": "perri", "label": PERRI }));
    assert_eq!(a["set_at"], START);

    // The default list no longer has it; the counts and the revision moved.
    let list = rig.perri("perri.list_pr_queue", json!({})).await;
    assert_eq!(numbers(&list), [B]);
    let state = rig.perri("perri.get_state", json!({})).await;
    assert_eq!(state["counts"]["needs_you"], 1);
    assert_eq!(state["counts"]["ignored"], 1);
    assert_eq!(state["queue_revision"], r["revision"]);

    // The full list carries the same facts.
    let all = rig.perri("perri.list_pr_queue", every_row()).await;
    let a = row(&all, A);
    assert_eq!(a["group"], "ignored");
    assert_eq!(a["reason"], "not in our area");
    assert_eq!(a["set_by"], json!({ "kind": "perri", "label": PERRI }));
    assert_eq!(a["set_at"], START);

    // The snapshot the queue published, and the pane's copy of it.
    let published = rig.published();
    assert!(
        published.hidden.iter().any(|i| i.number == A),
        "the next published snapshot has it among the hidden rows"
    );
    assert!(!published.items.iter().any(|i| i.number == A));
    let (items, curation) = rig.pane();
    assert_eq!(items.len(), 13, "the pane still keeps every row");
    let pane_a = items.iter().find(|i| i.number == A).unwrap();
    assert_eq!(
        pane_a.group,
        Some(nostromo::data::perri_curation::QueueGroup::Ignored)
    );
    assert_eq!(curation.unwrap()["counts"]["ignored"], 1);
}

#[tokio::test]
async fn deferring_holding_and_unhiding_each_move_the_row_and_say_who_did_it() {
    let rig = Rig::new().await;

    let r = rig
        .perri(
            "perri.defer_pr",
            json!({ "repo": REPO, "pr": B, "reason": "dave has it", "deferred_to": "dave" }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["group"], "deferred", "{r}");
    assert_eq!(r["row"]["deferred_to"], "dave", "{r}");
    assert!(
        r["row"]["until"].is_string(),
        "a defer with no until has the default one: {r}"
    );
    assert_eq!(r["row"]["set_by"]["label"], PERRI);

    let r = rig
        .perri("perri.hold_pr", args(A, "waiting on design"))
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["group"], "held", "{r}");
    assert_eq!(r["row"]["state"], "held", "{r}");
    assert_eq!(r["row"]["reason"], "waiting on design");

    // Unhide brings each back to Needs you.
    for pr in [A, B] {
        let r = rig
            .perri("perri.unhide_pr", json!({ "repo": REPO, "pr": pr }))
            .await;
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["row"]["group"], "needs_you", "{r}");
    }
    let mut now = numbers(&rig.perri("perri.list_pr_queue", json!({})).await);
    now.sort_unstable();
    assert_eq!(now, [A, B]);
    assert!(rig
        .perri("perri.list_hidden", json!({}))
        .await
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["number"] != A && r["number"] != B));
}

#[tokio::test]
async fn the_built_in_perri_focus_may_change_the_queue_and_is_recorded_under_its_tag() {
    let rig = Rig::new().await;
    let r = rig
        .call("perri.hold_pr", args(B, "parked"), Some(BUILTIN_PERRI))
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["group"], "held");
    assert_eq!(
        r["row"]["set_by"],
        json!({ "kind": "perri", "label": BUILTIN_PERRI })
    );
}

#[tokio::test]
async fn unhide_on_a_row_waiting_on_its_checks_with_no_note_to_clear_has_no_effect() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    let r = rig
        .perri("perri.unhide_pr", json!({ "repo": REPO, "pr": R1 }))
        .await;
    assert_eq!(r["error"], "no_effect_on_checks", "{r}");
    assert_nothing_changed(&rig, revision, "unhide on a checks row");
    let all = rig.perri("perri.list_pr_queue", every_row()).await;
    assert_eq!(row(&all, R1)["group"], "ci_not_ready");
}

#[tokio::test]
async fn unhide_on_a_row_waiting_on_its_author_shows_it_in_needs_you() {
    let rig = Rig::new().await;
    let r = rig
        .perri("perri.unhide_pr", json!({ "repo": REPO, "pr": W1 }))
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["group"], "needs_you", "{r}");
    let list = rig.perri("perri.list_pr_queue", json!({})).await;
    assert!(numbers(&list).contains(&W1));
    let state = rig.perri("perri.get_state", json!({})).await;
    assert_eq!(state["counts"]["needs_you"], 3);
    assert_eq!(state["counts"]["awaiting_author"], 4);
}

#[tokio::test]
async fn an_unknown_pr_is_not_found() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    let r = rig.perri("perri.ignore_pr", args(99999, "who knows")).await;
    assert_eq!(r["error"], "not_found", "{r}");
    assert_nothing_changed(&rig, revision, "ignore of an unknown PR");
}

#[tokio::test]
async fn list_hidden_is_in_the_panes_order_for_hidden_groups() {
    let rig = Rig::new().await;
    // One in each of deferred and ignored, among the automatic ones.
    rig.perri("perri.ignore_pr", args(A, "not mine")).await;
    rig.perri("perri.defer_pr", args(B, "later")).await;
    let hidden = rig.perri("perri.list_hidden", json!({})).await;

    let seen: Vec<String> = hidden
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reason_code"].as_str().unwrap().to_owned())
        .collect();
    let mut expected = vec!["awaiting_author"; 5];
    expected.extend(["held"; 5]);
    expected.extend(["deferred", "ignored", "ci_not_ready"]);
    assert_eq!(seen, expected);

    // The same rows in the same order as the pane's hidden groups.
    let (items, _) = rig.pane();
    let pane: Vec<u64> = items
        .iter()
        .filter(|i| i.group != Some(nostromo::data::perri_curation::QueueGroup::NeedsYou))
        .map(|i| i.number)
        .collect();
    assert_eq!(numbers(&hidden), pane);

    // Every hidden row says why, and what the row is.
    for r in hidden.as_array().unwrap() {
        assert!(r["reason"].as_str().is_some_and(|s| !s.is_empty()), "{r}");
        assert!(r["state"].is_string(), "{r}");
        assert!(r["title"].is_string(), "{r}");
        assert!(r["head_sha"].is_string(), "{r}");
        assert!(r["resurface_on"].is_array(), "{r}");
    }
    let r = rig
        .perri("perri.list_hidden", json!({ "include_hidden": true }))
        .await;
    assert_eq!(r["error"], "invalid_args", "{r}");
}

// ── Q3-4: who may call ───────────────────────────────────────────────────────

#[tokio::test]
async fn another_agents_focus_may_not_change_or_list_the_hidden_rows_and_nothing_changes() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    for tool in ["perri.defer_pr", "perri.ignore_pr", "perri.hold_pr"] {
        let r = rig.call(tool, args(A, "nope"), Some(CODY)).await;
        assert_eq!(r["error"], "not_permitted", "{tool}: {r}");
    }
    let r = rig
        .call(
            "perri.unhide_pr",
            json!({ "repo": REPO, "pr": W1 }),
            Some(CODY),
        )
        .await;
    assert_eq!(r["error"], "not_permitted", "{r}");
    let r = rig.call("perri.list_hidden", json!({}), Some(CODY)).await;
    assert_eq!(r["error"], "not_permitted", "{r}");

    assert_nothing_changed(&rig, revision, "a Cody focus's calls");
    assert_eq!(
        rig.commands_seen.load(Ordering::SeqCst),
        0,
        "the store was never asked"
    );
    let list = rig.perri("perri.list_pr_queue", json!({})).await;
    assert_eq!(numbers(&list).len(), 2);
}

#[tokio::test]
async fn a_caller_no_focus_registered_is_unidentified_and_nothing_changes() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    for tag in [Some(STRANGER), None] {
        for tool in ["perri.defer_pr", "perri.ignore_pr", "perri.hold_pr"] {
            let r = rig.call(tool, args(A, "nope"), tag).await;
            assert_eq!(r["error"], "unidentified_caller", "{tag:?} {tool}: {r}");
        }
        let r = rig
            .call("perri.unhide_pr", json!({ "repo": REPO, "pr": W1 }), tag)
            .await;
        assert_eq!(r["error"], "unidentified_caller", "{tag:?}: {r}");
        let r = rig.call("perri.list_hidden", json!({}), tag).await;
        assert_eq!(r["error"], "unidentified_caller", "{tag:?}: {r}");
    }
    assert_nothing_changed(&rig, revision, "an unregistered caller's calls");
    assert_eq!(rig.commands_seen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_network_driven_session_is_not_offered_the_five_tools_and_is_forbidden_them() {
    let rig = Rig::new().await;
    let revision = rig.revision();

    let steered = names(&tool_descriptors_for(&rig.state, Some(NET_PERRI)).await);
    for tool in FIVE_TOOLS {
        assert!(
            !steered.iter().any(|n| n == tool),
            "{tool} is offered to a network-driven session"
        );
    }
    assert!(
        steered.iter().any(|n| n == "perri.list_pr_queue"),
        "control: the plain list is still offered"
    );
    // Control: the same agent's ordinary session is offered all five.
    let plain = names(&tool_descriptors_for(&rig.state, Some(PERRI)).await);
    for tool in FIVE_TOOLS {
        assert!(plain.iter().any(|n| n == tool), "control: {tool}");
    }

    for tool in FIVE_TOOLS {
        let a = if tool == "perri.list_hidden" {
            json!({})
        } else if tool == "perri.unhide_pr" {
            json!({ "repo": REPO, "pr": W1 })
        } else {
            args(A, "from a peer")
        };
        let r = dispatch(tool, Some(&a), &rig.state, Some(NET_PERRI)).await;
        assert!(
            matches!(r, ToolResult::Forbidden(_)),
            "{tool} must be refused to a network-driven session"
        );
    }
    assert_nothing_changed(&rig, revision, "a network-driven session's calls");
    assert_eq!(rig.commands_seen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_network_driven_session_may_read_the_default_list_but_not_the_hidden_rows() {
    let rig = Rig::new().await;
    for allowed in [json!({}), json!({ "include_hidden": false })] {
        let r = dispatch(
            "perri.list_pr_queue",
            Some(&allowed),
            &rig.state,
            Some(NET_PERRI),
        )
        .await;
        match r {
            ToolResult::Ok(content) => assert_eq!(numbers(&parse(&content)).len(), 2),
            _ => panic!("the Needs you list is open to a network-driven session: {allowed}"),
        }
    }
    let r = dispatch(
        "perri.list_pr_queue",
        Some(&every_row()),
        &rig.state,
        Some(NET_PERRI),
    )
    .await;
    assert!(
        matches!(r, ToolResult::Forbidden(_)),
        "include_hidden: true is refused to a network-driven session"
    );
    // Control: Perri's ordinary session gets it.
    let all = rig.perri("perri.list_pr_queue", every_row()).await;
    assert_eq!(numbers(&all).len(), 13);
}

// ── Q3-5: bounds, and a refusal changes nothing ──────────────────────────────

#[tokio::test]
async fn a_reason_must_be_one_to_140_visible_characters_on_one_line() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    let too_long = "x".repeat(141);
    for tool in ["perri.defer_pr", "perri.ignore_pr", "perri.hold_pr"] {
        for bad in [
            too_long.as_str(),
            "first line\nsecond line",
            "carriage\rreturn",
            "a bell\u{7}",
            "a zero width\u{200b}space",
            "   ",
            "",
        ] {
            let r = rig.perri(tool, args(A, bad)).await;
            assert_eq!(r["error"], "invalid_args", "{tool} with {bad:?}: {r}");
            assert!(
                !r.to_string().contains(&too_long),
                "a refusal never repeats the reason"
            );
        }
    }
    assert_nothing_changed(&rig, revision, "refused reasons");
    assert_eq!(rig.commands_seen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_reason_of_exactly_140_characters_is_accepted() {
    let rig = Rig::new().await;
    let r = rig
        .perri("perri.ignore_pr", args(A, &"y".repeat(140)))
        .await;
    assert_eq!(r["ok"], true, "{r}");
}

#[tokio::test]
async fn a_missing_reason_an_unknown_argument_or_a_bad_pr_is_invalid_args() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    for tool in ["perri.defer_pr", "perri.ignore_pr", "perri.hold_pr"] {
        for bad in [
            json!({ "repo": REPO, "pr": A }),
            json!({ "repo": REPO, "pr": A, "reason": "ok", "bogus": 1 }),
            json!({ "repo": REPO, "pr": 0, "reason": "ok" }),
            json!({ "repo": "not-a-repo", "pr": A, "reason": "ok" }),
            json!({ "pr": A, "reason": "ok" }),
            json!({ "repo": REPO, "reason": "ok" }),
        ] {
            let r = rig.perri(tool, bad.clone()).await;
            assert_eq!(r["error"], "invalid_args", "{tool} with {bad}: {r}");
        }
    }
    let r = rig
        .perri(
            "perri.unhide_pr",
            json!({ "repo": REPO, "pr": W1, "reason": "unhide takes none" }),
        )
        .await;
    assert_eq!(r["error"], "invalid_args", "{r}");
    assert_nothing_changed(&rig, revision, "refused arguments");
}

#[tokio::test]
async fn deferred_to_is_a_github_login_of_at_most_39_characters() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    let r = rig
        .perri(
            "perri.defer_pr",
            json!({ "repo": REPO, "pr": B, "reason": "later", "deferred_to": "d".repeat(40) }),
        )
        .await;
    assert_eq!(r["error"], "invalid_args", "{r}");
    assert_nothing_changed(&rig, revision, "a 40 character deferred_to");

    let r = rig
        .perri(
            "perri.defer_pr",
            json!({ "repo": REPO, "pr": B, "reason": "later", "deferred_to": "d".repeat(39) }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
}

#[tokio::test]
async fn until_is_at_most_30_days_ahead_and_in_the_future() {
    let rig = Rig::new().await;
    let revision = rig.revision();
    // The clock is 2026-12-15T10:00Z.
    for until in ["2027-01-20T00:00:00Z", "2027-01-20", "2026-12-14T00:00:00Z"] {
        for tool in ["perri.defer_pr", "perri.ignore_pr", "perri.hold_pr"] {
            let r = rig
                .perri(
                    tool,
                    json!({ "repo": REPO, "pr": A, "reason": "later", "until": until }),
                )
                .await;
            assert_eq!(r["error"], "invalid_args", "{tool} until {until}: {r}");
        }
    }
    assert_nothing_changed(&rig, revision, "refused untils");

    let r = rig
        .perri(
            "perri.hold_pr",
            json!({ "repo": REPO, "pr": A, "reason": "a week", "until": "2026-12-22T00:00:00Z" }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["until"], "2026-12-22T00:00:00Z");
}

// ── Q3-6: load_pr says where the PR stands ───────────────────────────────────

#[tokio::test]
async fn load_pr_reports_the_group_of_a_listed_pr() {
    let rig = Rig::new().await;
    for (pr, group) in [
        (A, "needs_you"),
        (W1, "awaiting_author"),
        (R1, "ci_not_ready"),
    ] {
        let r = rig
            .perri(
                "perri.load_pr",
                json!({ "repo": REPO, "number": pr, "highlights": "x" }),
            )
            .await;
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["queue_status"]["group"], group, "{r}");
        assert!(r["queue_status"].get("absent").is_none(), "{r}");
    }
}

#[tokio::test]
async fn load_pr_reports_a_pr_the_operator_already_approved_at_its_head_as_absent() {
    let mut world = World::load();
    world.add_approved_at_head();
    let rig = Rig::with_world(world).await;
    let all = rig.perri("perri.list_pr_queue", every_row()).await;
    assert!(
        !numbers(&all).contains(&APPROVED),
        "an approved PR is in no group"
    );
    let r = rig
        .perri(
            "perri.load_pr",
            json!({ "repo": REPO, "number": APPROVED, "highlights": "x" }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["queue_status"]["absent"], "approved_at_head", "{r}");
    assert_eq!(r["queue_status"]["my_last_verdict"], "approved", "{r}");
    assert!(r["queue_status"].get("group").is_none(), "{r}");
}

#[tokio::test]
async fn load_pr_of_a_pr_the_ledger_does_not_know_has_no_queue_status() {
    let rig = Rig::new().await;
    let r = rig
        .perri(
            "perri.load_pr",
            json!({ "repo": "example-org/other", "number": 4242, "highlights": "x" }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert!(r.get("queue_status").is_none(), "{r}");
}

// ── Q3-7: nothing is written to GitHub, and the tools read nothing ───────────

#[tokio::test]
async fn the_queue_tools_write_nothing_to_github_and_read_nothing_from_it() {
    let rig = Rig::new().await;
    let polled = rig.github_requests().await;
    assert!(!polled.is_empty(), "the first poll read the fake");

    rig.perri("perri.ignore_pr", args(A, "not mine")).await;
    rig.perri(
        "perri.defer_pr",
        json!({ "repo": REPO, "pr": B, "reason": "later", "deferred_to": "dave" }),
    )
    .await;
    rig.perri("perri.hold_pr", args(W1, "parked")).await;
    rig.perri("perri.unhide_pr", json!({ "repo": REPO, "pr": A }))
        .await;
    rig.perri("perri.unhide_pr", json!({ "repo": REPO, "pr": R1 }))
        .await;
    rig.perri("perri.list_hidden", json!({})).await;
    rig.perri("perri.list_pr_queue", every_row()).await;
    rig.perri("perri.get_state", json!({})).await;
    rig.call("perri.hold_pr", args(A, "no"), Some(CODY)).await;

    let after = rig.github_requests().await;
    assert_eq!(
        after.len(),
        polled.len(),
        "the tools asked GitHub for nothing: {after:?}"
    );
    for (verb, path, body) in &after {
        let graphql_read = verb == "POST" && path == "/graphql" && !body.contains("mutation");
        assert!(
            verb == "GET" || graphql_read,
            "a request that is not a read reached GitHub: {verb} {path}"
        );
    }
}

// ── Without a daemon, or without a queue ─────────────────────────────────────

#[tokio::test]
async fn without_a_daemon_the_tools_say_not_supported() {
    let state = McpSharedState::for_test();
    for tool in FIVE_TOOLS {
        let a = if tool == "perri.list_hidden" {
            json!({})
        } else if tool == "perri.unhide_pr" {
            json!({ "repo": REPO, "pr": A })
        } else {
            args(A, "x")
        };
        match dispatch(tool, Some(&a), &state, Some(PERRI)).await {
            ToolResult::Ok(content) => {
                assert_eq!(parse(&content)["error"], "not_supported", "{tool}");
            }
            _ => panic!("{tool} should answer, not be refused outright"),
        }
    }
}

#[tokio::test]
async fn with_a_daemon_but_no_running_queue_the_change_tools_say_not_supported() {
    let dir = TempDir::new().unwrap();
    let (state, _mgr, _panes) = daemon_state(&dir);
    for (tool, a) in [
        ("perri.defer_pr", args(A, "x")),
        ("perri.ignore_pr", args(A, "x")),
        ("perri.hold_pr", args(A, "x")),
        ("perri.unhide_pr", json!({ "repo": REPO, "pr": A })),
    ] {
        match dispatch(tool, Some(&a), &state, Some(PERRI)).await {
            ToolResult::Ok(content) => {
                assert_eq!(parse(&content)["error"], "not_supported", "{tool}");
            }
            _ => panic!("{tool} should answer, not be refused outright"),
        }
    }
    // The reads still answer: an empty queue.
    match dispatch("perri.list_hidden", Some(&json!({})), &state, Some(PERRI)).await {
        ToolResult::Ok(content) => assert_eq!(parse(&content), json!([])),
        _ => panic!("list_hidden answers"),
    }
}

// ── Approved replies: approved at the head, the author only replied ─────────

async fn rig_with_approved_replies() -> Rig {
    let mut world = World::load();
    world.add_approved_then_replied_and_mentioned();
    Rig::with_world(world).await
}

#[tokio::test]
async fn an_approved_pr_the_author_only_replied_on_is_not_in_the_default_list_or_the_needs_you_count(
) {
    let rig = rig_with_approved_replies().await;
    let list = rig.perri("perri.list_pr_queue", json!({})).await;
    assert!(
        !numbers(&list).contains(&REPLIED),
        "the default list is Needs you only: {list}"
    );
    let state = rig.perri("perri.get_state", json!({})).await;
    // The mention is a stronger cause: that PR is in Needs you (2 fixture + 1).
    assert_eq!(state["counts"]["needs_you"], 3, "{state}");
    assert_eq!(state["counts"]["approved_replies"], 1, "{state}");
    assert!(!numbers(&state["queue"]).contains(&REPLIED));
    assert!(numbers(&state["queue"]).contains(&MENTIONED));
}

#[tokio::test]
async fn include_hidden_lists_approved_replies_after_awaiting_author_and_before_held() {
    let rig = rig_with_approved_replies().await;
    let out = rig.perri("perri.list_pr_queue", every_row()).await;
    let r = row(&out, REPLIED);
    assert_eq!(r["group"], "approved_replies", "{r}");
    assert_eq!(r["reason_code"], "approved_replies", "{r}");
    assert_eq!(r["chip"], "author_replied", "{r}");
    assert_eq!(r["my_last_verdict"], "approved", "{r}");
    assert!(r["reason"].as_str().is_some_and(|s| !s.is_empty()), "{r}");
    assert_eq!(r["set_by"]["kind"], "rule", "{r}");
    assert_eq!(row(&out, MENTIONED)["group"], "needs_you");

    let order = [
        "needs_you",
        "bumps_ready",
        "awaiting_author",
        "approved_replies",
        "held",
        "deferred",
        "ignored",
        "ci_not_ready",
    ];
    let rank = |g: &str| order.iter().position(|o| *o == g).unwrap();
    let seen = groups(&out);
    assert!(
        seen.windows(2).all(|w| rank(&w[0]) <= rank(&w[1])),
        "rows are not in the fixed group order: {seen:?}"
    );
    let at = |g: &str| seen.iter().position(|s| s == g).unwrap();
    let last = |g: &str| seen.iter().rposition(|s| s == g).unwrap();
    assert!(last("awaiting_author") < at("approved_replies"));
    assert!(last("approved_replies") < at("held"));
}

#[tokio::test]
async fn list_hidden_and_the_pane_carry_the_approved_replies_row_in_the_same_order() {
    let rig = rig_with_approved_replies().await;
    let hidden = rig.perri("perri.list_hidden", json!({})).await;
    let seen: Vec<String> = hidden
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reason_code"].as_str().unwrap().to_owned())
        .collect();
    let mut expected = vec!["awaiting_author"; 5];
    expected.push("approved_replies");
    expected.extend(["held"; 5]);
    expected.push("ci_not_ready");
    assert_eq!(seen, expected);

    let (items, curation) = rig.pane();
    let pane: Vec<u64> = items
        .iter()
        .filter(|i| i.group != Some(nostromo::data::perri_curation::QueueGroup::NeedsYou))
        .map(|i| i.number)
        .collect();
    assert_eq!(numbers(&hidden), pane);
    let pane_row = items.iter().find(|i| i.number == REPLIED).unwrap();
    assert_eq!(
        pane_row.group,
        Some(nostromo::data::perri_curation::QueueGroup::ApprovedReplies)
    );
    let curation = curation.expect("curation");
    assert_eq!(curation["counts"]["approved_replies"], 1);
    assert_eq!(curation["counts"]["needs_you"], 3);
}

#[tokio::test]
async fn load_pr_says_an_approved_replied_pr_is_in_approved_replies() {
    let rig = rig_with_approved_replies().await;
    let r = rig
        .perri(
            "perri.load_pr",
            json!({ "repo": REPO, "number": REPLIED, "highlights": "x" }),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["queue_status"]["group"], "approved_replies", "{r}");
}

#[tokio::test]
async fn unhide_does_nothing_for_an_approved_replies_row_and_a_deferral_moves_it() {
    let rig = rig_with_approved_replies().await;
    let revision = rig.revision();
    let r = rig
        .perri("perri.unhide_pr", json!({ "repo": REPO, "pr": REPLIED }))
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["group"], "approved_replies", "{r}");
    assert_eq!(
        rig.revision(),
        revision,
        "an unhide that changes nothing moves no revision"
    );
    let all = rig.perri("perri.list_pr_queue", every_row()).await;
    assert_eq!(row(&all, REPLIED)["group"], "approved_replies");
    let list = rig.perri("perri.list_pr_queue", json!({})).await;
    assert!(!numbers(&list).contains(&REPLIED));

    let r = rig.perri("perri.defer_pr", args(REPLIED, "later")).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["row"]["group"], "deferred", "{r}");
    let state = rig.perri("perri.get_state", json!({})).await;
    assert_eq!(state["counts"]["approved_replies"], 0);
    assert_eq!(state["counts"]["deferred"], 1);
}
