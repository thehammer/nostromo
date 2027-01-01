//! `perri.propose_decision` and `perri.list_decisions` under the daemon-hosted
//! MCP server, from outside: a real Unix socket, the real tool dispatch, the
//! real decision store and engine, a fake GitHub (wiremock; nothing reaches
//! api.github.com) and a queue snapshot fed by hand (`docs/perri-decisions.md`).
//!
//! * Only Perri's hidden run session (`perri-run`) may propose; everyone else is
//!   answered `not_allowed`, and a session a network peer is steering is neither
//!   offered the tools nor allowed to call them.
//! * A proposal is checked in order (shape, mapping, queue, own PR, live head,
//!   duplicate) and any failure records nothing.
//! * What is recorded: the PR facts come from the daemon's queue, never from the
//!   arguments; the reasoning is redacted; the draft is kept raw and flagged when
//!   it holds something the redactor would change.
//! * The list says where each decision stands, never what the draft or the
//!   reasoning said.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use nostromo::data::perri_decisions::post::{mac, EngineConfig};
use nostromo::data::perri_decisions::store::{Finish, FILE_NAME};
use nostromo::data::perri_decisions::{
    valid_id, Answer, AnswerResult, BatchLabel, Confidence, DecisionKind, DecisionPr,
    DecisionState, DecisionStore, Engine, FindingCounts, PerriDecision, Recommendation,
    ReviewEvent, Side, StaleReason, PERRI_RUN_TAG,
};
use nostromo::data::perri_queue::{CiState, PrQueueItem, PrQueueSnapshot};
use nostromo::ipc::chat_safe::redact_text;
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::protocol::{FocusMeta, ServerMsg};
use nostromo::ipc::SessionManager;
use nostromo::mcp::{DaemonMcpBackend, McpServer, McpSharedState, PerriDaemonState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, watch};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PROPOSE: &str = "perri.propose_decision";
const LIST: &str = "perri.list_decisions";

/// The store's host name: `by.name` of a Mac answer.
const HOST: &str = "kobe";
const REPO: &str = "sample-org/sample-app";
/// A repo this Mac treats as PHI-protected (`phi_repos = ["admin-portal"]`).
const PHI_REPO: &str = "sample-org/admin-portal";
/// The token's own login on the fake (`GET /user`).
const OWN_LOGIN: &str = "op-login";
/// Who wrote the PRs, as the queue says.
const AUTHOR: &str = "dev-author";
/// Who GitHub's PR read says wrote `SINGLE`: never what is recorded.
const GITHUB_SIDE_AUTHOR: &str = "github-side-author";

/// The PR most tests propose, with facts distinct from the generic rows.
const SINGLE: u64 = 6463;
const SINGLE_TITLE: &str = "Retry the importer on a timeout";
const SINGLE_LINES: u64 = 42;
/// `SINGLE`'s live (and queued) head: not a repeated digit, so a short head
/// that is not its first eight digits shows.
const SINGLE_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
/// Actionable, authored by the operator.
const OWN_PR: u64 = 7001;
/// Only in the queue's hidden rows.
const HIDDEN: u64 = 7002;
/// In the queue; closed on GitHub.
const CLOSED: u64 = 7004;
/// In the queue; merged on GitHub.
const MERGED: u64 = 7005;
/// In the queue; GitHub answers 500.
const BROKEN: u64 = 7006;
/// In the queue; GitHub answers 429.
const LIMITED: u64 = 7007;
/// The queue still says head `b`; GitHub is at `a`.
const QUEUE_BEHIND: u64 = 7010;
/// Open on GitHub, in no queue row at all.
const ABSENT: u64 = 7999;
/// An actionable PR in the protected repo.
const PHI_PR: u64 = 8001;
/// Generic actionable rows (head `a`, author `AUTHOR`).
const FIRST: u64 = 100;
const LAST: u64 = 139;

/// A registered focus running Cody.
const CODY: &str = "cody-ok";
/// A registered focus running Perri.
const PERRI_FOCUS: &str = "perri-2";
/// A registered focus running Perri through a plugin qualifier.
const PERRI_PLUGIN_FOCUS: &str = "perri-3";
/// Nobody registered it: any local process can claim a name.
const STRANGER: &str = "perri-stranger";

fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

fn head_of(n: u64) -> String {
    if n == SINGLE {
        SINGLE_HEAD.to_string()
    } else {
        sha('a')
    }
}

/// An AWS access key id the redactor catches, assembled at run time so the
/// literal is not in this source.
fn aws_key() -> String {
    format!("{}{}", "AKIA", "Q7XK3M9PLRWZ4N2B")
}

// ── the queue the daemon holds ────────────────────────────────────────────────

fn item(repo: &str, n: u64, head: &str, author: &str) -> PrQueueItem {
    PrQueueItem {
        repo: repo.into(),
        number: n,
        title: format!("Change {n}"),
        author: author.into(),
        url: format!("https://github.com/{repo}/pull/{n}"),
        ci_state: CiState::Success,
        head_sha: head.into(),
        changed_lines: Some(n % 50 + 1),
        ..Default::default()
    }
}

fn single_item() -> PrQueueItem {
    PrQueueItem {
        title: SINGLE_TITLE.into(),
        changed_lines: Some(SINGLE_LINES),
        ci_state: CiState::Pending,
        ..item(REPO, SINGLE, SINGLE_HEAD, AUTHOR)
    }
}

fn snapshot() -> PrQueueSnapshot {
    let mut items = vec![
        single_item(),
        item(REPO, OWN_PR, &sha('a'), OWN_LOGIN),
        item(REPO, CLOSED, &sha('a'), AUTHOR),
        item(REPO, MERGED, &sha('a'), AUTHOR),
        item(REPO, BROKEN, &sha('a'), AUTHOR),
        item(REPO, LIMITED, &sha('a'), AUTHOR),
        item(REPO, QUEUE_BEHIND, &sha('b'), AUTHOR),
        item(PHI_REPO, PHI_PR, &sha('a'), AUTHOR),
    ];
    items.extend((FIRST..=LAST).map(|n| item(REPO, n, &sha('a'), AUTHOR)));
    PrQueueSnapshot {
        generated_at: Some(Utc::now()),
        items,
        hidden: vec![item(REPO, HIDDEN, &sha('a'), AUTHOR)],
        ..Default::default()
    }
}

// ── the fake GitHub ───────────────────────────────────────────────────────────

fn pull_json(n: u64, state: &str, merged: bool, head: &str, author: &str) -> Value {
    json!({
        "number": n,
        "state": state,
        "merged": merged,
        "head": {"sha": head, "ref": format!("feature/{n}")},
        "user": {"login": author},
    })
}

async fn mount_pull(github: &MockServer, repo: &str, n: u64, resp: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("/repos/{repo}/pulls/{n}")))
        .respond_with(resp)
        .mount(github)
        .await;
}

async fn mount_open(github: &MockServer, repo: &str, n: u64, head: &str, author: &str) {
    mount_pull(
        github,
        repo,
        n,
        ResponseTemplate::new(200).set_body_json(pull_json(n, "open", false, head, author)),
    )
    .await;
}

async fn fake_github() -> MockServer {
    let github = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": OWN_LOGIN})))
        .mount(&github)
        .await;
    mount_open(&github, REPO, SINGLE, SINGLE_HEAD, GITHUB_SIDE_AUTHOR).await;
    mount_open(&github, REPO, OWN_PR, &sha('a'), OWN_LOGIN).await;
    for n in [HIDDEN, QUEUE_BEHIND, ABSENT] {
        mount_open(&github, REPO, n, &sha('a'), AUTHOR).await;
    }
    mount_open(&github, PHI_REPO, PHI_PR, &sha('a'), AUTHOR).await;
    for n in FIRST..=LAST {
        mount_open(&github, REPO, n, &sha('a'), AUTHOR).await;
    }
    mount_pull(
        &github,
        REPO,
        CLOSED,
        ResponseTemplate::new(200).set_body_json(pull_json(
            CLOSED,
            "closed",
            false,
            &sha('a'),
            AUTHOR,
        )),
    )
    .await;
    mount_pull(
        &github,
        REPO,
        MERGED,
        ResponseTemplate::new(200).set_body_json(pull_json(
            MERGED,
            "closed",
            true,
            &sha('a'),
            AUTHOR,
        )),
    )
    .await;
    mount_pull(&github, REPO, BROKEN, ResponseTemplate::new(500)).await;
    mount_pull(
        &github,
        REPO,
        LIMITED,
        ResponseTemplate::new(429).insert_header("retry-after", "60"),
    )
    .await;
    github
}

// ── the harness ───────────────────────────────────────────────────────────────

fn focus_meta(tag: &str, agent: &str) -> FocusMeta {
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

struct Opts {
    /// `configure_perri_decisions` was called.
    wired: bool,
    /// Tags a network peer has been steering.
    steered: &'static [&'static str],
    /// The store to wire (default: a fresh in-memory one).
    store: Option<Arc<DecisionStore>>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            wired: true,
            steered: &[],
            store: None,
        }
    }
}

struct Harness {
    state: McpSharedState,
    dir: TempDir,
    engine: Option<Arc<Engine>>,
    github: MockServer,
    queue: watch::Sender<Option<PrQueueSnapshot>>,
    sockets: AtomicUsize,
}

async fn harness(opts: Opts) -> Harness {
    let dir = TempDir::new().unwrap();
    let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
        dir.path().join("panes.json"),
    )));
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.path().join("sessions.json"),
    )));
    let github = fake_github().await;
    let engine = if opts.wired {
        let store = opts
            .store
            .unwrap_or_else(|| Arc::new(DecisionStore::in_memory(HOST)));
        let mut cfg = EngineConfig::new(
            github.uri(),
            Arc::new(|| Some(String::from("ghp_test"))),
            None,
        );
        cfg.phi_repos = vec!["admin-portal".into()];
        let engine = Engine::new(store, cfg);
        session_mgr
            .lock()
            .unwrap()
            .configure_perri_decisions(Arc::clone(&engine));
        Some(engine)
    } else {
        None
    };
    let (broadcast_tx, _rx) = broadcast::channel::<ServerMsg>(64);
    let backend = DaemonMcpBackend {
        pane_registry,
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
    let mut state = McpSharedState::for_daemon(backend);
    let (queue, queue_rx) = watch::channel(Some(snapshot()));
    state.perri_queue_rx = queue_rx;
    session_mgr.lock().unwrap().set_focus_registry(vec![
        focus_meta(CODY, "cody"),
        focus_meta(PERRI_FOCUS, "perri"),
        focus_meta(PERRI_PLUGIN_FOCUS, "perri:perri"),
    ]);
    for tag in opts.steered {
        session_mgr
            .lock()
            .unwrap()
            .sensitive_tags()
            .mark_network_driven(tag);
    }
    Harness {
        state,
        dir,
        engine,
        github,
        queue,
        sockets: AtomicUsize::new(0),
    }
}

impl Harness {
    fn store(&self) -> &Arc<DecisionStore> {
        self.engine.as_ref().expect("the engine is wired").store()
    }

    fn recorded(&self) -> usize {
        self.store().list().len()
    }

    fn get(&self, id: &str) -> PerriDecision {
        self.store().get(id).expect("the decision is recorded")
    }

    async fn requests(&self) -> Vec<wiremock::Request> {
        self.github.received_requests().await.unwrap_or_default()
    }

    /// How many times the PR was read from GitHub.
    async fn pull_reads(&self, repo: &str, n: u64) -> usize {
        let p = format!("/repos/{repo}/pulls/{n}");
        self.requests()
            .await
            .iter()
            .filter(|r| r.url.path() == p)
            .count()
    }

    /// Connect as `tag` (no tag: no identified caller), initialised.
    async fn connect(&self, tag: Option<&str>) -> Session {
        let k = self.sockets.fetch_add(1, Ordering::SeqCst);
        let socket = self.dir.path().join(format!("mcp-{k}.sock"));
        let server = McpServer::bind(socket.clone(), self.state.clone())
            .await
            .expect("bind");
        let stream = UnixStream::connect(&socket).await.unwrap();
        let (read_half, mut writer) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let hello = match tag {
            Some(t) => json!({"type": "hello", "pty_id": t}),
            None => json!({"type": "hello"}),
        };
        write_line(&mut writer, &hello).await;
        write_line(
            &mut writer,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                    "params":{"protocolVersion":"2024-11-05","capabilities":{},
                              "clientInfo":{"name":"t","version":"0"}}}),
        )
        .await;
        let _ = read_line(&mut reader).await;
        Session {
            reader,
            writer,
            next_id: 2,
            _server: server,
        }
    }
}

type Reader = BufReader<tokio::net::unix::OwnedReadHalf>;
type Writer = tokio::net::unix::OwnedWriteHalf;

async fn write_line(w: &mut Writer, v: &Value) {
    let mut bytes = serde_json::to_vec(v).unwrap();
    bytes.push(b'\n');
    w.write_all(&bytes).await.unwrap();
}

async fn read_line(r: &mut Reader) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), r.read_line(&mut line))
        .await
        .expect("timed out waiting for the server")
        .unwrap();
    serde_json::from_str(line.trim()).expect("a JSON response")
}

struct Session {
    reader: Reader,
    writer: Writer,
    next_id: i64,
    _server: McpServer,
}

impl Session {
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        write_line(
            &mut self.writer,
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await;
        read_line(&mut self.reader).await
    }

    /// The raw JSON-RPC response of a `tools/call`.
    async fn call_raw(&mut self, tool: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name": tool, "arguments": args}))
            .await
    }

    /// The tool's own JSON answer; panics on a protocol-level refusal.
    async fn call(&mut self, tool: &str, args: Value) -> Value {
        let resp = self.call_raw(tool, args).await;
        content_of(&resp)
    }

    async fn tool_names(&mut self) -> Vec<String> {
        let resp = self.rpc("tools/list", json!({})).await;
        resp["result"]["tools"]
            .as_array()
            .expect("a tool list")
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// Propose; the new decision's id (panics on a refusal).
    async fn propose_ok(&mut self, args: Value) -> String {
        let r = self.call(PROPOSE, args).await;
        assert_eq!(r["ok"], true, "refused: {r}");
        r["decision_id"].as_str().expect("an id").to_string()
    }
}

fn content_of(resp: &Value) -> Value {
    assert!(resp.get("error").is_none(), "refused outright: {resp}");
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no content: {resp}"));
    serde_json::from_str(text).expect("tool content is JSON")
}

// ── arguments ─────────────────────────────────────────────────────────────────

fn request_changes(n: u64) -> Value {
    json!({
        "repo": REPO, "pr": n, "head_sha": head_of(n),
        "recommendation": "request_changes", "confidence": "medium",
        "counts": {"blocking": 2, "minor": 1, "nit": 0},
        "reasoning": "The retry loop never backs off.",
        "review": {
            "event": "request_changes",
            "body": "Please add a backoff.",
            "comments": [
                {"path": "app/Importer.php", "line": 42, "side": "right", "body": "This spins."}
            ]
        }
    })
}

fn approve_in(repo: &str, n: u64) -> Value {
    json!({
        "repo": repo, "pr": n, "head_sha": head_of(n),
        "recommendation": "approve", "confidence": "high",
        "reasoning": "Small and covered by tests.",
        "review": {"event": "approve", "body": "Looks good."}
    })
}

fn approve(n: u64) -> Value {
    approve_in(REPO, n)
}

fn comment(n: u64) -> Value {
    json!({
        "repo": REPO, "pr": n, "head_sha": head_of(n),
        "recommendation": "comment", "confidence": "high",
        "review": {"event": "approve", "body": "Two small notes, neither blocking."}
    })
}

fn discuss(n: u64) -> Value {
    json!({
        "repo": REPO, "pr": n, "head_sha": head_of(n),
        "recommendation": "discuss", "confidence": "low",
        "reasoning": "The design needs a conversation."
    })
}

fn skip(n: u64) -> Value {
    json!({
        "repo": REPO, "pr": n, "head_sha": head_of(n),
        "recommendation": "skip", "confidence": "high"
    })
}

fn member(n: u64) -> Value {
    json!({"repo": REPO, "pr": n, "head_sha": head_of(n)})
}

fn batch_labelled(label: &str, members: &[u64]) -> Value {
    json!({
        "batch": {"label": label, "members": members.iter().map(|n| member(*n)).collect::<Vec<_>>()},
        "recommendation": "approve", "confidence": "high",
        "checks_incomplete": false,
        "reasoning": "Patch bumps with green CI."
    })
}

fn batch(members: &[u64]) -> Value {
    batch_labelled("dependency_bumps", members)
}

/// `v` with the value at JSON pointer `ptr` set (the key is added if absent).
fn set(mut v: Value, ptr: &str, value: Value) -> Value {
    let (parent, key) = ptr.rsplit_once('/').expect("a pointer");
    let target = if parent.is_empty() {
        &mut v
    } else {
        v.pointer_mut(parent)
            .unwrap_or_else(|| panic!("no {parent}"))
    };
    match target {
        Value::Object(m) => {
            m.insert(key.to_string(), value);
        }
        Value::Array(a) => a[key.parse::<usize>().unwrap()] = value,
        other => panic!("{parent} is {other}"),
    }
    v
}

/// `v` without the key at JSON pointer `ptr`.
fn unset(mut v: Value, ptr: &str) -> Value {
    let (parent, key) = ptr.rsplit_once('/').expect("a pointer");
    let target = if parent.is_empty() {
        &mut v
    } else {
        v.pointer_mut(parent).unwrap()
    };
    target.as_object_mut().unwrap().remove(key);
    v
}

fn comment_json(i: usize) -> Value {
    json!({"path": format!("app/File{i}.php"), "line": i + 1, "side": "right", "body": "note"})
}

// ── who may propose ───────────────────────────────────────────────────────────

#[tokio::test]
async fn only_perris_run_session_may_propose_and_anyone_else_is_told_not_allowed() {
    let h = harness(Opts::default()).await;
    // The interactive Perri focus may read the list but not propose.
    for caller in [
        Some(CODY),
        Some("perri"),
        Some(PERRI_FOCUS),
        Some(PERRI_PLUGIN_FOCUS),
        Some(STRANGER),
        Some("perri-run-2"),
        None,
    ] {
        let mut s = h.connect(caller).await;
        let r = s.call(PROPOSE, request_changes(SINGLE)).await;
        assert_eq!(r["error"], "not_allowed", "{caller:?}: {r}");
        assert!(r["detail"].is_string(), "{caller:?}: {r}");
        assert!(r.get("ok").is_none(), "{caller:?}: {r}");
    }
    assert_eq!(h.recorded(), 0, "a refused caller recorded something");
    assert!(
        h.requests().await.is_empty(),
        "a refused caller made the daemon read GitHub"
    );

    // Control: Perri's run session is taken.
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    perri.propose_ok(request_changes(SINGLE)).await;
    assert_eq!(h.recorded(), 1);
}

#[tokio::test]
async fn a_session_a_network_peer_is_steering_is_not_offered_either_tool_and_is_refused_when_it_calls_one(
) {
    let h = harness(Opts {
        steered: &[PERRI_RUN_TAG, "perri"],
        ..Opts::default()
    })
    .await;

    // An ordinary session is offered both (the unfiltered list is a contract).
    let mut ordinary = h.connect(Some(CODY)).await;
    let names = ordinary.tool_names().await;
    for tool in [PROPOSE, LIST] {
        assert!(
            names.iter().any(|n| n == tool),
            "{tool} not listed: {names:?}"
        );
    }

    for tag in [PERRI_RUN_TAG, "perri"] {
        let mut steered = h.connect(Some(tag)).await;
        let names = steered.tool_names().await;
        assert!(
            !names.iter().any(|n| n == PROPOSE || n == LIST),
            "{tag} is offered a decisions tool: {names:?}"
        );
        for (tool, args) in [(PROPOSE, request_changes(SINGLE)), (LIST, json!({}))] {
            let resp = steered.call_raw(tool, args).await;
            assert_eq!(resp["error"]["code"], -32001, "{tag} {tool}: {resp}");
            assert!(resp.get("result").is_none(), "{tag} {tool}: {resp}");
        }
    }
    assert_eq!(h.recorded(), 0, "a network-driven call recorded something");
    assert!(h.requests().await.is_empty());
}

#[tokio::test]
async fn without_the_decisions_engine_a_proposal_is_not_supported() {
    let h = harness(Opts {
        wired: false,
        ..Opts::default()
    })
    .await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let r = perri.call(PROPOSE, request_changes(SINGLE)).await;
    assert_eq!(r["error"], "not_supported", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    assert!(h.requests().await.is_empty());
}

// ── what is recorded ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_request_changes_proposal_is_recorded_open_with_its_draft_and_the_answers_it_offers() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    let r = perri.call(PROPOSE, request_changes(SINGLE)).await;
    assert_eq!(r["ok"], true, "{r}");
    let id = r["decision_id"].as_str().expect("an id");
    assert_eq!(id.len(), 22, "{r}");
    assert!(valid_id(id), "{id}");
    assert_eq!(
        r["answers"],
        json!(["request_changes", "approve", "leave"]),
        "{r}"
    );

    let d = h.get(id);
    assert_eq!(d.state, DecisionState::Open);
    assert_eq!(d.kind, DecisionKind::Single);
    assert_eq!(d.recommendation, Recommendation::RequestChanges);
    assert_eq!(d.confidence, Confidence::Medium);
    assert!(!d.checks_incomplete);
    assert_eq!(
        d.counts,
        FindingCounts {
            blocking: 2,
            minor: 1,
            nit: 0
        }
    );
    assert_eq!(d.reasoning, "The retry loop never backs off.");
    assert!(!d.reasoning_redacted);
    assert!(!d.draft_secret);
    assert!(d.batch_label.is_none());
    assert!(d.answered.is_none());
    assert_eq!(d.prs.len(), 1);
    assert_eq!(d.prs[0].repo, REPO);
    assert_eq!(d.prs[0].number, SINGLE);
    assert_eq!(d.prs[0].head_sha, SINGLE_HEAD);
    let draft = d.draft.expect("the draft is kept");
    assert_eq!(draft.event, ReviewEvent::RequestChanges);
    assert_eq!(draft.body, "Please add a backoff.");
    assert_eq!(draft.comments.len(), 1);
    let c = &draft.comments[0];
    assert_eq!(
        (c.path.as_str(), c.line, c.side, c.body.as_str()),
        ("app/Importer.php", 42, Side::Right, "This spins.")
    );
}

#[tokio::test]
async fn each_recommendation_is_recorded_with_the_answers_its_mapping_offers() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let cases = [
        (
            "approve",
            approve(100),
            Recommendation::Approve,
            json!(["approve", "leave"]),
            DecisionState::Open,
        ),
        (
            "comment",
            comment(101),
            Recommendation::Comment,
            json!(["approve", "leave"]),
            DecisionState::Open,
        ),
        (
            "discuss",
            discuss(102),
            Recommendation::Discuss,
            json!(["leave"]),
            DecisionState::Open,
        ),
        // Perri chose to leave it: recorded as left, offering nothing.
        (
            "skip",
            skip(103),
            Recommendation::Skip,
            json!([]),
            DecisionState::Left,
        ),
        (
            "batch",
            batch(&[104, 105]),
            Recommendation::Approve,
            json!(["approve", "leave"]),
            DecisionState::Open,
        ),
    ];
    for (what, args, rec, answers, state) in cases {
        let r = perri.call(PROPOSE, args).await;
        assert_eq!(r["ok"], true, "{what}: {r}");
        assert_eq!(r["answers"], answers, "{what}: {r}");
        let d = h.get(r["decision_id"].as_str().unwrap());
        assert_eq!(d.recommendation, rec, "{what}");
        assert_eq!(d.state, state, "{what}");
    }
    assert_eq!(h.recorded(), 5);
}

#[tokio::test]
async fn the_pr_facts_on_the_record_come_from_the_daemons_queue_never_from_the_arguments() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    let id = perri.propose_ok(approve(SINGLE)).await;
    let d = h.get(&id);
    let pr = &d.prs[0];
    assert_eq!(pr.title, SINGLE_TITLE, "the title is the queue's");
    assert_eq!(
        pr.author, AUTHOR,
        "the author is the queue's, not GitHub's PR read"
    );
    assert_eq!(pr.changed_lines, Some(SINGLE_LINES));
    assert_eq!(pr.ci, CiState::Pending);
    assert!(!pr.protected);

    // A repo this Mac protects is flagged by the daemon.
    let id = perri.propose_ok(approve_in(PHI_REPO, PHI_PR)).await;
    let d = h.get(&id);
    let pr = &d.prs[0];
    assert!(pr.protected, "a PHI repo's PR is marked protected");
    assert_eq!(pr.title, format!("Change {PHI_PR}"));

    // Perri cannot supply any of them.
    for (key, value) in [
        ("title", json!("A friendlier title")),
        ("author", json!("someone-else")),
        ("changed_lines", json!(1)),
        ("ci", json!("success")),
        ("protected", json!(false)),
    ] {
        let r = perri
            .call(PROPOSE, set(approve(106), &format!("/{key}"), value))
            .await;
        assert_eq!(r["error"], "invalid_args", "{key}: {r}");
    }
    assert_eq!(h.recorded(), 2);
}

#[tokio::test]
async fn checks_incomplete_defaults_to_false_and_counts_to_zero() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    let args = discuss(107);
    assert!(args.get("counts").is_none() && args.get("checks_incomplete").is_none());
    let d = h.get(&perri.propose_ok(args).await);
    assert!(!d.checks_incomplete);
    assert_eq!(d.counts, FindingCounts::default());

    let d = h.get(
        &perri
            .propose_ok(set(discuss(108), "/checks_incomplete", json!(true)))
            .await,
    );
    assert!(d.checks_incomplete, "an explicit true is kept");
}

#[tokio::test]
async fn a_batch_is_recorded_with_its_label_and_each_member_as_the_queue_has_it() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    let d = h.get(&perri.propose_ok(batch(&[110, 111, 112])).await);
    assert_eq!(d.kind, DecisionKind::Batch);
    assert_eq!(d.batch_label, Some(BatchLabel::DependencyBumps));
    assert_eq!(d.recommendation, Recommendation::Approve);
    assert_eq!(d.confidence, Confidence::High);
    assert!(d.draft.is_none(), "a batch carries no draft");
    let members: Vec<(u64, &str, &str)> = d
        .prs
        .iter()
        .map(|p| (p.number, p.head_sha.as_str(), p.title.as_str()))
        .collect();
    let heads = sha('a');
    assert_eq!(
        members,
        vec![
            (110, heads.as_str(), "Change 110"),
            (111, heads.as_str(), "Change 111"),
            (112, heads.as_str(), "Change 112"),
        ],
        "every member, in order"
    );

    for (label, want) in [
        ("trivial_changes", BatchLabel::TrivialChanges),
        ("clean_prs", BatchLabel::CleanPrs),
    ] {
        let first = if want == BatchLabel::TrivialChanges {
            113
        } else {
            115
        };
        let d = h.get(
            &perri
                .propose_ok(batch_labelled(label, &[first, first + 1]))
                .await,
        );
        assert_eq!(d.batch_label, Some(want), "{label}");
    }
}

// ── step 1: shape and caps ────────────────────────────────────────────────────

#[tokio::test]
async fn a_proposal_that_breaks_a_shape_rule_or_a_cap_is_invalid_args_and_nothing_is_recorded_or_read(
) {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let rc = || request_changes(120);
    let b = || batch(&[121, 122]);
    let many = |n: usize| Value::Array((0..n).map(comment_json).collect());

    let cases: Vec<(&str, Value)> = vec![
        // the PR
        (
            "a repo without a slash",
            set(rc(), "/repo", json!("sample-app")),
        ),
        ("a repo with a path", set(rc(), "/repo", json!("a/b/c"))),
        ("an empty repo", set(rc(), "/repo", json!(""))),
        ("a repo that is a number", set(rc(), "/repo", json!(5))),
        ("no repo", unset(rc(), "/repo")),
        ("pr zero", set(rc(), "/pr", json!(0))),
        ("pr negative", set(rc(), "/pr", json!(-1))),
        ("pr as a string", set(rc(), "/pr", json!("120"))),
        ("pr as a float", set(rc(), "/pr", json!(1.5))),
        ("pr null", set(rc(), "/pr", Value::Null)),
        ("no pr", unset(rc(), "/pr")),
        ("a short head", set(rc(), "/head_sha", json!("aaaaaaaa"))),
        (
            "a 39 digit head",
            set(rc(), "/head_sha", json!("a".repeat(39))),
        ),
        (
            "a 41 digit head",
            set(rc(), "/head_sha", json!("a".repeat(41))),
        ),
        (
            "an uppercase head",
            set(rc(), "/head_sha", json!("A".repeat(40))),
        ),
        (
            "a head that is not hex",
            set(rc(), "/head_sha", json!("g".repeat(40))),
        ),
        ("a head that is a number", set(rc(), "/head_sha", json!(5))),
        ("no head", unset(rc(), "/head_sha")),
        // the closed words
        (
            "a recommendation nobody knows",
            set(rc(), "/recommendation", json!("merge")),
        ),
        (
            "a recommendation in capitals",
            set(rc(), "/recommendation", json!("REQUEST_CHANGES")),
        ),
        (
            "an empty recommendation",
            set(rc(), "/recommendation", json!("")),
        ),
        ("no recommendation", unset(rc(), "/recommendation")),
        ("no confidence", unset(rc(), "/confidence")),
        ("a null confidence", set(rc(), "/confidence", Value::Null)),
        (
            "a confidence nobody knows",
            set(rc(), "/confidence", json!("certain")),
        ),
        (
            "a confidence in capitals",
            set(rc(), "/confidence", json!("HIGH")),
        ),
        (
            "a confidence that is a number",
            set(rc(), "/confidence", json!(1)),
        ),
        (
            "checks_incomplete as a string",
            set(rc(), "/checks_incomplete", json!("yes")),
        ),
        (
            "checks_incomplete as a number",
            set(rc(), "/checks_incomplete", json!(1)),
        ),
        // counts
        ("a count of 100", set(rc(), "/counts/blocking", json!(100))),
        ("a negative count", set(rc(), "/counts/minor", json!(-1))),
        ("a count as a string", set(rc(), "/counts/nit", json!("1"))),
        ("a count nobody knows", set(rc(), "/counts/major", json!(1))),
        (
            "counts that are not an object",
            set(rc(), "/counts", json!("lots")),
        ),
        // reasoning
        (
            "reasoning of 281 characters",
            set(rc(), "/reasoning", json!("r".repeat(281))),
        ),
        (
            "reasoning of 281 two-byte characters",
            set(rc(), "/reasoning", json!("é".repeat(281))),
        ),
        (
            "reasoning that is a number",
            set(rc(), "/reasoning", json!(5)),
        ),
        // the draft
        (
            "a body of 16 KiB and one byte",
            set(rc(), "/review/body", json!("b".repeat(16 * 1024 + 1))),
        ),
        (
            "a body of 8193 two-byte characters (16386 bytes)",
            set(rc(), "/review/body", json!("é".repeat(8193))),
        ),
        (
            "a body with a bidi override",
            set(rc(), "/review/body", json!("fine\u{202E}txt")),
        ),
        (
            "a body with a zero-width space",
            set(rc(), "/review/body", json!("a\u{200B}b")),
        ),
        (
            "a body that is a number",
            set(rc(), "/review/body", json!(5)),
        ),
        ("31 comments", set(rc(), "/review/comments", many(31))),
        (
            "an absolute comment path",
            set(rc(), "/review/comments/0/path", json!("/etc/passwd")),
        ),
        (
            "a comment path with ..",
            set(rc(), "/review/comments/0/path", json!("app/../secrets.env")),
        ),
        (
            "a comment path that is ..",
            set(rc(), "/review/comments/0/path", json!("..")),
        ),
        (
            "a comment path of 301 characters",
            set(rc(), "/review/comments/0/path", json!("p".repeat(301))),
        ),
        (
            "an empty comment path",
            set(rc(), "/review/comments/0/path", json!("")),
        ),
        ("no comment path", unset(rc(), "/review/comments/0/path")),
        (
            "comment line 0",
            set(rc(), "/review/comments/0/line", json!(0)),
        ),
        (
            "a negative comment line",
            set(rc(), "/review/comments/0/line", json!(-1)),
        ),
        (
            "a comment line as a string",
            set(rc(), "/review/comments/0/line", json!("3")),
        ),
        (
            "a comment side nobody knows",
            set(rc(), "/review/comments/0/side", json!("center")),
        ),
        (
            "a comment side in capitals",
            set(rc(), "/review/comments/0/side", json!("LEFT")),
        ),
        ("no comment side", unset(rc(), "/review/comments/0/side")),
        (
            "a comment body of 4 KiB and one byte",
            set(
                rc(),
                "/review/comments/0/body",
                json!("c".repeat(4 * 1024 + 1)),
            ),
        ),
        (
            "a comment body of 2049 two-byte characters (4098 bytes)",
            set(rc(), "/review/comments/0/body", json!("é".repeat(2049))),
        ),
        (
            "a comment body with a bell character",
            set(rc(), "/review/comments/0/body", json!("ding\u{0007}")),
        ),
        (
            "a COMMENT review event",
            set(rc(), "/review/event", json!("comment")),
        ),
        (
            "a review event nobody knows",
            set(rc(), "/review/event", json!("merge")),
        ),
        ("no review event", unset(rc(), "/review/event")),
        (
            "a review that is not an object",
            set(rc(), "/review", json!("LGTM")),
        ),
        // closed arguments
        ("an extra argument `title`", set(rc(), "/title", json!("x"))),
        (
            "an extra argument `author`",
            set(rc(), "/author", json!("x")),
        ),
        (
            "an extra argument `force`",
            set(rc(), "/force", json!(true)),
        ),
        (
            "an extra argument `run_id`",
            set(rc(), "/run_id", json!("r")),
        ),
        (
            "an extra argument `draft_secret`",
            set(rc(), "/draft_secret", json!(false)),
        ),
        (
            "an extra argument `state`",
            set(rc(), "/state", json!("posting")),
        ),
        (
            "an extra argument `answered`",
            set(rc(), "/answered", json!({"answer": "approve"})),
        ),
        (
            "an extra review key",
            set(rc(), "/review/commit_id", json!(sha('a'))),
        ),
        (
            "an extra comment key",
            set(rc(), "/review/comments/0/position", json!(3)),
        ),
        // batches
        (
            "a batch of one",
            set(b(), "/batch/members", json!([member(121)])),
        ),
        ("an empty batch", set(b(), "/batch/members", json!([]))),
        (
            "a batch of eleven",
            set(
                b(),
                "/batch/members",
                Value::Array((121..=131).map(member).collect()),
            ),
        ),
        (
            "a batch naming a PR twice",
            set(b(), "/batch/members", json!([member(121), member(121)])),
        ),
        (
            "a batch label nobody knows",
            set(b(), "/batch/label", json!("everything")),
        ),
        ("a batch without a label", unset(b(), "/batch/label")),
        (
            "a batch member with a title",
            set(b(), "/batch/members/0/title", json!("x")),
        ),
        (
            "a batch member with a short head",
            set(b(), "/batch/members/1/head_sha", json!("aaaa")),
        ),
        (
            "a batch that also names a repo",
            set(b(), "/repo", json!(REPO)),
        ),
        (
            "a batch with counts",
            set(b(), "/counts", json!({"blocking": 0})),
        ),
        (
            "a batch that is not an object",
            set(b(), "/batch", json!([121, 122])),
        ),
        ("a batch without confidence", unset(b(), "/confidence")),
    ];
    for (what, args) in cases {
        let r = perri.call(PROPOSE, args).await;
        assert_eq!(r["error"], "invalid_args", "{what}: {r}");
        assert!(r["detail"].is_string(), "{what}: {r}");
        assert!(r.get("ok").is_none(), "{what}: {r}");
        assert_eq!(h.recorded(), 0, "{what}: something was recorded");
    }

    // No arguments at all, and arguments that are not an object.
    for (what, params) in [
        ("no arguments", json!({"name": PROPOSE})),
        ("a list", json!({"name": PROPOSE, "arguments": []})),
        ("a string", json!({"name": PROPOSE, "arguments": "approve"})),
    ] {
        let r = content_of(&perri.rpc("tools/call", params).await);
        assert_eq!(r["error"], "invalid_args", "{what}: {r}");
    }

    assert_eq!(h.recorded(), 0);
    assert!(
        h.requests().await.is_empty(),
        "a malformed proposal made the daemon read GitHub"
    );
}

#[tokio::test]
async fn every_cap_is_inclusive_and_text_limits_count_what_they_say() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    // 280 characters after the control and invisible ones are stripped.
    let padded = format!("{}{}\u{0007}", "r".repeat(280), "\u{200B}".repeat(10));
    let d = h.get(
        &perri
            .propose_ok(set(request_changes(100), "/reasoning", json!(padded)))
            .await,
    );
    assert_eq!(
        d.reasoning,
        "r".repeat(280),
        "stored without the hidden characters"
    );
    // Reasoning counts characters, not bytes.
    perri
        .propose_ok(set(
            request_changes(101),
            "/reasoning",
            json!("é".repeat(280)),
        ))
        .await;
    // The body and comment bodies count bytes.
    let d = h.get(
        &perri
            .propose_ok(set(
                request_changes(102),
                "/review/body",
                json!("b".repeat(16 * 1024)),
            ))
            .await,
    );
    assert_eq!(d.draft.unwrap().body.len(), 16 * 1024);
    perri
        .propose_ok(set(
            request_changes(103),
            "/review/comments/0/body",
            json!("c".repeat(4 * 1024)),
        ))
        .await;
    // 30 comments.
    let thirty = Value::Array((0..30).map(comment_json).collect());
    let d = h.get(
        &perri
            .propose_ok(set(request_changes(104), "/review/comments", thirty))
            .await,
    );
    assert_eq!(d.draft.unwrap().comments.len(), 30);
    // A path of 300 characters, line 1, the left side.
    let d = h.get(
        &perri
            .propose_ok(set(
                request_changes(105),
                "/review/comments/0",
                json!({"path": "p".repeat(300), "line": 1, "side": "left", "body": "old code"}),
            ))
            .await,
    );
    let draft = d.draft.expect("the draft is kept");
    let c = &draft.comments[0];
    assert_eq!(
        (c.path.chars().count(), c.line, c.side),
        (300, 1, Side::Left)
    );
    // Counts of 99.
    let d = h.get(
        &perri
            .propose_ok(set(
                request_changes(106),
                "/counts",
                json!({"blocking": 99, "minor": 99, "nit": 99}),
            ))
            .await,
    );
    assert_eq!(
        (d.counts.blocking, d.counts.minor, d.counts.nit),
        (99, 99, 99)
    );
    // A review keeps its line breaks and tabs.
    let body = "First point.\n\n\t- detail\r\nSecond point.";
    let d = h.get(
        &perri
            .propose_ok(set(request_changes(107), "/review/body", json!(body)))
            .await,
    );
    assert_eq!(d.draft.unwrap().body, body);
    // A batch of ten (and of two, elsewhere).
    let d = h.get(
        &perri
            .propose_ok(batch(&(110..=119).collect::<Vec<_>>()))
            .await,
    );
    assert_eq!(d.prs.len(), 10);
    assert_eq!(h.recorded(), 9);
}

// ── step 2: the mapping table ─────────────────────────────────────────────────

#[tokio::test]
async fn a_proposal_the_mapping_table_does_not_allow_is_invalid_args_naming_the_rule() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    // In every case, so a detail that echoed the arguments would show.
    let marker = "mapping-marker-31f7c0";
    let mark = |v: Value| set(v, "/reasoning", json!(marker));
    let a_review = json!({"event": "approve", "body": "Looks good."});

    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "discuss with a review",
            set(discuss(100), "/review", a_review.clone()),
            "discuss",
        ),
        (
            "skip with a review",
            set(skip(101), "/review", a_review.clone()),
            "skip",
        ),
        (
            "request_changes with an empty body",
            set(request_changes(102), "/review/body", json!("")),
            "request_changes",
        ),
        (
            "request_changes with a blank body",
            set(request_changes(103), "/review/body", json!("   \n ")),
            "request_changes",
        ),
        (
            "request_changes without a review",
            unset(request_changes(104), "/review"),
            "request_changes",
        ),
        (
            "approve without a review",
            unset(approve(105), "/review"),
            "approve",
        ),
        (
            "comment with an empty body and no comments",
            set(comment(106), "/review/body", json!("")),
            "comment",
        ),
        (
            "a batch recommending request_changes",
            set(
                batch(&[107, 108]),
                "/recommendation",
                json!("request_changes"),
            ),
            "batch",
        ),
        (
            "a batch recommending discuss",
            set(batch(&[107, 108]), "/recommendation", json!("discuss")),
            "batch",
        ),
        // `review` is not among a batch's arguments, so this may also be
        // refused as an unknown argument: any detail will do.
        (
            "a batch with a review",
            set(batch(&[107, 108]), "/review", a_review.clone()),
            "",
        ),
    ];
    for (what, args, rule) in cases {
        let r = perri.call(PROPOSE, mark(args)).await;
        assert_eq!(r["error"], "invalid_args", "{what}: {r}");
        let detail = r["detail"]
            .as_str()
            .unwrap_or_else(|| panic!("{what}: no detail: {r}"));
        assert!(
            detail.contains(rule),
            "{what}: the detail does not name the rule: {r}"
        );
        assert!(
            !detail.contains(marker),
            "{what}: the detail echoes the arguments: {r}"
        );
        assert_eq!(h.recorded(), 0, "{what}: something was recorded");
    }
    assert!(
        h.requests().await.is_empty(),
        "a proposal the mapping refuses made the daemon read GitHub"
    );

    // Control: a comment with no body but an inline comment is fine.
    let args = set(
        set(comment(109), "/review/body", json!("")),
        "/review/comments",
        json!([{"path": "app/X.php", "line": 3, "side": "right", "body": "nit: rename"}]),
    );
    perri.propose_ok(args).await;
    assert_eq!(h.recorded(), 1);
}

// ── step 3: the queue ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_pr_that_is_not_an_actionable_row_of_the_current_queue_is_not_in_queue() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    for (what, args) in [
        ("a PR only in the hidden rows", approve(HIDDEN)),
        ("a PR in no row", approve(ABSENT)),
        ("a batch with a member in no row", batch(&[100, ABSENT])),
        ("a batch with a hidden member", batch(&[100, HIDDEN])),
    ] {
        let r = perri.call(PROPOSE, args).await;
        assert_eq!(r["error"], "not_in_queue", "{what}: {r}");
        assert!(r.get("ok").is_none(), "{what}: {r}");
    }
    assert_eq!(h.recorded(), 0);
    assert_eq!(h.pull_reads(REPO, HIDDEN).await, 0);
    assert_eq!(h.pull_reads(REPO, ABSENT).await, 0);

    // No queue snapshot at all: nothing is actionable.
    h.queue.send_replace(None);
    let r = perri.call(PROPOSE, approve(100)).await;
    assert_eq!(r["error"], "not_in_queue", "{r}");
    assert_eq!(h.recorded(), 0);

    // The queue is read as it is now: the hidden PR became actionable.
    let mut snap = snapshot();
    let hidden = snap.hidden.remove(0);
    snap.items.push(hidden);
    h.queue.send_replace(Some(snap));
    perri.propose_ok(approve(HIDDEN)).await;
    assert_eq!(h.recorded(), 1);
}

// ── step 4: the operator's own PR ─────────────────────────────────────────────

#[tokio::test]
async fn the_operators_own_pr_is_refused_whatever_the_confidence_says() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    for confidence in ["high", "medium", "low"] {
        let r = perri
            .call(
                PROPOSE,
                set(approve(OWN_PR), "/confidence", json!(confidence)),
            )
            .await;
        assert_eq!(r["error"], "own_pr", "{confidence}: {r}");
        assert!(r.get("ok").is_none(), "{r}");
    }
    let r = perri.call(PROPOSE, batch(&[100, OWN_PR])).await;
    assert_eq!(r["error"], "own_pr", "a batch with an own PR: {r}");
    // Checked before the live head: an own PR at a head GitHub does not have is
    // still refused as an own PR.
    let r = perri
        .call(PROPOSE, set(approve(OWN_PR), "/head_sha", json!(sha('b'))))
        .await;
    assert_eq!(r["error"], "own_pr", "{r}");
    assert_eq!(h.recorded(), 0);
}

// ── step 5: the live head ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_head_that_is_not_the_prs_live_head_is_head_not_current() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    for (what, args) in [
        (
            "a single PR",
            set(approve(SINGLE), "/head_sha", json!(sha('b'))),
        ),
        (
            "a batch member",
            set(
                batch(&[100, 101]),
                "/batch/members/1/head_sha",
                json!(sha('b')),
            ),
        ),
        // The queue's head is not the live one either.
        (
            "the queue's stale head",
            set(approve(QUEUE_BEHIND), "/head_sha", json!(sha('b'))),
        ),
    ] {
        let r = perri.call(PROPOSE, args).await;
        assert_eq!(r["error"], "head_not_current", "{what}: {r}");
    }
    assert_eq!(h.recorded(), 0);

    // A push the queue has not seen yet: the live head is what counts.
    let d = h.get(&perri.propose_ok(approve(QUEUE_BEHIND)).await);
    assert_eq!(d.prs[0].head_sha, sha('a'));
}

#[tokio::test]
async fn a_closed_or_merged_pr_is_pr_closed() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    for (what, n) in [("closed", CLOSED), ("merged", MERGED)] {
        let r = perri.call(PROPOSE, approve(n)).await;
        assert_eq!(r["error"], "pr_closed", "{what}: {r}");
    }
    let r = perri.call(PROPOSE, batch(&[100, MERGED])).await;
    assert_eq!(r["error"], "pr_closed", "a batch with a merged member: {r}");
    assert_eq!(h.recorded(), 0);
}

#[tokio::test]
async fn a_pr_github_cannot_read_is_unreachable_and_nothing_is_recorded() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let r = perri.call(PROPOSE, approve(BROKEN)).await;
    assert_eq!(r["error"], "unreachable", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    assert_eq!(h.recorded(), 0);
}

#[tokio::test]
async fn a_pr_github_will_not_read_for_the_rate_limit_is_rate_limited_and_nothing_is_recorded() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let r = perri.call(PROPOSE, approve(LIMITED)).await;
    assert_eq!(r["error"], "rate_limited", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    assert_eq!(h.recorded(), 0);
}

#[tokio::test]
async fn a_proposal_reads_each_prs_live_head_once_and_writes_nothing_to_github() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;

    perri.propose_ok(request_changes(SINGLE)).await;
    assert_eq!(h.pull_reads(REPO, SINGLE).await, 1);

    perri.propose_ok(batch(&[100, 101, 102])).await;
    for n in [100, 101, 102] {
        assert_eq!(h.pull_reads(REPO, n).await, 1, "#{n}");
    }
    assert_eq!(h.pull_reads(REPO, SINGLE).await, 1, "no PR is read again");

    let requests = h.requests().await;
    assert!(!requests.is_empty());
    for r in &requests {
        assert_eq!(r.method.as_str(), "GET", "{} {}", r.method, r.url);
    }
}

// ── step 6: duplicates ────────────────────────────────────────────────────────

#[tokio::test]
async fn a_second_decision_for_a_pr_at_the_same_head_is_a_duplicate_while_the_first_is_open_posting_or_left(
) {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let first = perri.propose_ok(request_changes(SINGLE)).await;

    let duplicate = |r: &Value, what: &str, existing: &str| {
        assert_eq!(r["error"], "duplicate", "{what}: {r}");
        assert_eq!(r["existing_id"], existing, "{what}: {r}");
        assert!(r.get("ok").is_none(), "{what}: {r}");
    };
    let r = perri.call(PROPOSE, request_changes(SINGLE)).await;
    duplicate(&r, "the same proposal again", &first);
    let r = perri.call(PROPOSE, approve(SINGLE)).await;
    duplicate(&r, "another recommendation", &first);
    let r = perri.call(PROPOSE, batch(&[100, SINGLE])).await;
    duplicate(&r, "a batch that includes it", &first);
    assert_eq!(h.recorded(), 1);

    // Left at the Mac: still waiting there.
    assert_eq!(
        h.store().answer(&first, Answer::Leave, mac(HOST)),
        AnswerResult::Accepted
    );
    assert_eq!(h.get(&first).state, DecisionState::Left);
    let r = perri.call(PROPOSE, discuss(SINGLE)).await;
    duplicate(&r, "a left decision", &first);

    // Stale: a new one may be proposed.
    h.store().stale(&first, StaleReason::HeadMoved).unwrap();
    let second = perri.propose_ok(discuss(SINGLE)).await;
    assert_ne!(second, first);

    // Skip is recorded as left, so it blocks too.
    let skipped = perri.propose_ok(skip(101)).await;
    let r = perri.call(PROPOSE, approve(101)).await;
    duplicate(&r, "after a skip", &skipped);

    // Posting blocks; posted does not.
    let posting = perri.propose_ok(approve(102)).await;
    assert_eq!(
        h.store().answer(&posting, Answer::Approve, mac(HOST)),
        AnswerResult::Accepted
    );
    assert_eq!(h.get(&posting).state, DecisionState::Posting);
    let r = perri.call(PROPOSE, approve(102)).await;
    duplicate(&r, "a posting decision", &posting);
    h.store()
        .finish(
            &posting,
            Finish::Posted {
                review_ids: vec![1],
                digests: vec!["d".into()],
                per_pr: vec![],
            },
        )
        .unwrap();
    perri.propose_ok(approve(102)).await;
}

// ── step 7: redaction ─────────────────────────────────────────────────────────

#[tokio::test]
async fn reasoning_the_redactor_would_change_is_stored_redacted_and_flagged() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let key = aws_key();
    let reasoning = format!("The fixture hard-codes {key} in its config.");
    assert_ne!(
        redact_text(&reasoning),
        reasoning,
        "precondition: the redactor catches it"
    );

    let r = perri
        .call(
            PROPOSE,
            set(request_changes(SINGLE), "/reasoning", json!(reasoning)),
        )
        .await;
    assert_eq!(r["ok"], true, "{r}");
    assert!(!r.to_string().contains(&key), "the reply echoes it: {r}");
    let d = h.get(r["decision_id"].as_str().unwrap());
    assert!(d.reasoning_redacted);
    assert_eq!(d.reasoning, redact_text(&reasoning));
    assert!(!d.reasoning.contains(&key));
    assert!(!d.draft_secret, "the draft is clean");

    // Control: reasoning the redactor leaves alone is kept as written.
    let d = h.get(&perri.propose_ok(request_changes(100)).await);
    assert!(!d.reasoning_redacted);
    assert_eq!(d.reasoning, "The retry loop never backs off.");
}

#[tokio::test]
async fn a_draft_holding_something_the_redactor_would_change_is_stored_raw_and_flagged() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let key = aws_key();
    let body = format!("Remove {key} from the fixture before merging.");
    let comment_body = format!("This line holds {key}.");
    let path_text = format!("config/{key}.yml");

    for (what, n, ptr, text) in [
        ("the body", 100, "/review/body", body.as_str()),
        (
            "a comment body",
            101,
            "/review/comments/0/body",
            comment_body.as_str(),
        ),
        (
            "a comment path",
            102,
            "/review/comments/0/path",
            path_text.as_str(),
        ),
    ] {
        assert_ne!(
            redact_text(text),
            text,
            "precondition: the redactor catches {what}"
        );
        let r = perri
            .call(PROPOSE, set(request_changes(n), ptr, json!(text)))
            .await;
        assert_eq!(r["ok"], true, "{what}: {r}");
        assert!(
            !r.to_string().contains(&key),
            "{what}: the reply echoes it: {r}"
        );
        let d = h.get(r["decision_id"].as_str().unwrap());
        assert!(d.draft_secret, "{what}: not flagged");
        assert!(!d.reasoning_redacted, "{what}: the reasoning is clean");
        let draft = d.draft.expect("the draft is kept");
        let stored = match ptr {
            "/review/body" => draft.body.clone(),
            "/review/comments/0/body" => draft.comments[0].body.clone(),
            _ => draft.comments[0].path.clone(),
        };
        assert_eq!(
            stored, text,
            "{what}: the draft is what will be posted, unredacted"
        );
    }

    // Control: a clean draft is not flagged.
    let d = h.get(&perri.propose_ok(request_changes(103)).await);
    assert!(!d.draft_secret);
}

// ── perri.list_decisions ──────────────────────────────────────────────────────

#[tokio::test]
async fn only_perri_may_list_her_decisions() {
    let h = harness(Opts::default()).await;
    for caller in [PERRI_RUN_TAG, "perri", PERRI_FOCUS, PERRI_PLUGIN_FOCUS] {
        let mut s = h.connect(Some(caller)).await;
        let r = s.call(LIST, json!({})).await;
        assert!(r.get("error").is_none(), "{caller}: {r}");
        assert!(r["decisions"].is_array(), "{caller}: {r}");
    }
    for caller in [Some(CODY), Some(STRANGER), Some("perri-run-2"), None] {
        let mut s = h.connect(caller).await;
        let r = s.call(LIST, json!({})).await;
        assert_eq!(r["error"], "not_allowed", "{caller:?}: {r}");
        assert!(r.get("decisions").is_none(), "{caller:?}: {r}");
    }
}

#[tokio::test]
async fn the_list_says_where_each_decision_stands_and_never_what_the_draft_or_reasoning_said() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let reason_mark = "reason-marker-5c1e";
    let body_mark = "body-marker-9d02";
    let comment_mark = "comment-marker-44af";
    let path_mark = "path-marker-77ab";

    let mut marked = request_changes(SINGLE);
    marked["reasoning"] = json!(format!("Because {reason_mark}."));
    marked["review"]["body"] = json!(format!("Please {body_mark}."));
    marked["review"]["comments"][0]["body"] = json!(format!("Here {comment_mark}."));
    marked["review"]["comments"][0]["path"] = json!(format!("src/{path_mark}/File.php"));
    let single = perri.propose_ok(marked).await;
    let batched = perri.propose_ok(batch(&[100, 101])).await;
    let skipped = perri.propose_ok(skip(102)).await;
    let answered = perri.propose_ok(approve(103)).await;
    assert_eq!(
        h.store().answer(&answered, Answer::Approve, mac(HOST)),
        AnswerResult::Accepted
    );

    let r = perri.call(LIST, json!({})).await;
    let rows = r["decisions"].as_array().unwrap_or_else(|| panic!("{r}"));
    assert_eq!(rows.len(), 4, "{r}");
    let row = |id: &str| {
        rows.iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("{id} is not listed: {r}"))
            .clone()
    };

    let s = row(&single);
    let short_head = &SINGLE_HEAD[..8];
    assert_eq!(s["kind"], "single");
    assert_eq!(
        s["prs"],
        json!([{"repo": REPO, "pr": SINGLE, "head": short_head}])
    );
    assert_eq!(s["recommendation"], "request_changes");
    assert_eq!(s["state"], "open");
    assert!(s.get("answered").is_none(), "unanswered: {s}");

    let b = row(&batched);
    assert_eq!(b["kind"], "batch");
    assert_eq!(
        b["prs"],
        json!([
            {"repo": REPO, "pr": 100, "head": "aaaaaaaa"},
            {"repo": REPO, "pr": 101, "head": "aaaaaaaa"},
        ])
    );
    assert_eq!(b["recommendation"], "approve");

    let k = row(&skipped);
    assert_eq!(k["recommendation"], "skip");
    assert_eq!(k["state"], "left");
    assert!(k.get("answered").is_none(), "{k}");

    let a = row(&answered);
    assert_eq!(a["state"], "posting");
    assert_eq!(
        a["answered"]["by"],
        json!({"kind": "mac", "name": HOST}),
        "{a}"
    );
    assert_eq!(a["answered"]["answer"], "approve", "{a}");

    let text = r.to_string();
    for mark in [reason_mark, body_mark, comment_mark, path_mark] {
        assert!(!text.contains(mark), "the list carries {mark}: {text}");
    }
    for row in rows {
        for key in ["reasoning", "draft", "review", "body", "comments"] {
            assert!(row.get(key).is_none(), "a row has `{key}`: {row}");
        }
    }
}

#[tokio::test]
async fn the_list_can_be_filtered_to_one_pr_and_refuses_unknown_arguments() {
    let h = harness(Opts::default()).await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let single = perri.propose_ok(request_changes(SINGLE)).await;
    let batched = perri.propose_ok(batch(&[100, 101])).await;
    let _other = perri.propose_ok(discuss(102)).await;

    let ids = |r: &Value| -> Vec<String> {
        r["decisions"]
            .as_array()
            .unwrap_or_else(|| panic!("{r}"))
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_string())
            .collect()
    };
    let r = perri.call(LIST, json!({"repo": REPO, "pr": SINGLE})).await;
    assert_eq!(ids(&r), vec![single.clone()], "{r}");
    let r = perri.call(LIST, json!({"repo": REPO, "pr": 101})).await;
    assert_eq!(
        ids(&r),
        vec![batched.clone()],
        "a batch is found by any member: {r}"
    );
    let r = perri.call(LIST, json!({"repo": REPO, "pr": LAST})).await;
    assert!(ids(&r).is_empty(), "{r}");

    let r = perri.call(LIST, json!({})).await;
    assert_eq!(ids(&r).len(), 3, "{r}");
    let r = content_of(&perri.rpc("tools/call", json!({"name": LIST})).await);
    assert_eq!(ids(&r).len(), 3, "no arguments lists everything: {r}");

    for (what, args) in [
        (
            "an extra key beside a filter",
            json!({"repo": REPO, "pr": SINGLE, "state": "open"}),
        ),
        ("an unknown key alone", json!({"limit": 5})),
        ("an include_draft key", json!({"include_draft": true})),
    ] {
        let r = perri.call(LIST, args).await;
        assert_eq!(r["error"], "invalid_args", "{what}: {r}");
        assert!(r.get("decisions").is_none(), "{what}: {r}");
    }
}

#[tokio::test]
async fn the_list_holds_the_last_seven_days() {
    let state_root = TempDir::new().unwrap();
    let record = |stem: &str, n: u64, days_ago: i64| -> Value {
        let created = Utc::now() - chrono::Duration::days(days_ago);
        let d = PerriDecision {
            id: format!("{stem:0<22}"),
            nonce: format!("{:0<22}", format!("nonce{n}")),
            offered_at_ms: created.timestamp_millis(),
            created_at: created,
            run_id: None,
            kind: DecisionKind::Single,
            prs: vec![DecisionPr {
                repo: REPO.into(),
                number: n,
                head_sha: sha('a'),
                title: format!("Change {n}"),
                author: AUTHOR.into(),
                changed_lines: None,
                ci: CiState::Success,
                protected: false,
            }],
            recommendation: Recommendation::Discuss,
            confidence: Confidence::Low,
            checks_incomplete: false,
            denied_commands: 0,
            draft_secret: false,
            auto_skip: None,
            counts: FindingCounts::default(),
            reasoning: String::new(),
            reasoning_redacted: false,
            draft: None,
            batch_label: None,
            state: DecisionState::Open,
            stale_reason: None,
            answered: None,
            outcome: None,
            ended_at: None,
        };
        serde_json::to_value(d).unwrap()
    };
    let old = record("eightdaysold", 100, 8);
    let recent = record("sixdaysold", 101, 6);
    std::fs::write(
        state_root.path().join(FILE_NAME),
        serde_json::to_vec(&json!({"records": [old, recent]})).unwrap(),
    )
    .unwrap();
    let store = Arc::new(DecisionStore::open(state_root.path(), HOST));
    assert_eq!(store.list().len(), 2, "precondition: both records load");

    let h = harness(Opts {
        store: Some(store),
        ..Opts::default()
    })
    .await;
    let mut perri = h.connect(Some(PERRI_RUN_TAG)).await;
    let r = perri.call(LIST, json!({})).await;
    let ids: Vec<&str> = r["decisions"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    let recent_id = format!("{:0<22}", "sixdaysold");
    assert_eq!(
        ids,
        vec![recent_id.as_str()],
        "only the six-day-old one: {r}"
    );
}
