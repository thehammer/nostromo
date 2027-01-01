//! `nostromo.mark_pr_handled` under the daemon-hosted MCP server, from outside:
//! a real Unix socket, the real tool dispatch, and the store the overview reads.
//!
//! * A registered, tellable focus that owns a PR (a Mother job's, the user's
//!   link, a claim, or the focus on its branch) and was told about it marks its
//!   comments and threads handled: the answer says so, and the store holds who
//!   (`focus`, its tag) and when (no later than the tell), and nothing else; the
//!   told record is not touched.
//! * A focus never told about the PR (a claim alone is no tell, and neither is
//!   another focus's tell) is `not_told`. A call that an existing
//!   acknowledgement already covers succeeds with `handled: false`; a newer
//!   tell lets the focus acknowledge again.
//! * An acknowledgement that cannot be saved is `not_saved` and changes nothing.
//! * Another focus's PR, an ambiguous, unknown or closed owner is `not_your_pr`;
//!   a PR that is not an open listed one, or an excluded owner's, is
//!   `pr_unknown` (no write, no echo of the repo).
//! * Anything off (arguments, a caller that is no registered tellable focus) is
//!   refused and nothing is stored.
//! * A session a network peer is steering is not offered the tool, is refused
//!   when it calls it anyway, and nothing is stored.
//!
//! The harness here wires no head book, so an acknowledgement carries no head.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use nostromo::data::authored_prs::exclude::ExcludedOrgs;
use nostromo::data::authored_prs::links::{key_string, AckBy, AuthoredPrStore, Entry, ToldSource};
use nostromo::data::authored_prs::snapshot::*;
use nostromo::data::authored_prs::{AuthoredPrActions, AuthoredPrsSource, Deps, TokioClock};
use nostromo::data::relay_client::RelayStatus;
use nostromo::ipc::pane_registry::PaneRegistry;
use nostromo::ipc::protocol::{FocusMeta, ServerMsg};
use nostromo::ipc::SessionManager;
use nostromo::mcp::{DaemonMcpBackend, McpServer, McpSharedState, PerriDaemonState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, watch};

const TOOL: &str = "nostromo.mark_pr_handled";
const REPO: &str = "canary-org/canary-repo";
const N: u64 = 424242;
/// A registered, tellable focus (the harness registers it).
const TAG: &str = "cody-ok";
/// Another registered, tellable focus: the "someone else" of a refusal.
const OTHER: &str = "cody-other";
const OTHER_NAME: &str = "Other-Name-Canary";
/// Nobody registered: any local process can claim a name.
const STRANGER: &str = "cody-stranger";
const NET_TAG: &str = "cody-net";
const BUILT_IN: &str = "builtin-1";
const MAIL: &str = "fred-1";
/// An owner the daemon leaves out of the list, and one of its PRs.
const EXCLUDED_REPO: &str = "secret-org/hidden-repo";

fn key() -> String {
    key_string(REPO, N)
}

/// `tag` was told about `REPO#N` half a minute ago by the daemon on its own:
/// a told record, and nothing acknowledged. The time it was told.
fn told(h: &Harness, tag: &str) -> chrono::DateTime<Utc> {
    let at = Utc::now() - chrono::Duration::seconds(30);
    h.store.told(&key(), tag, at, "some-key", ToldSource::Auto);
    at
}

/// Where the engine keeps its links file in this harness.
fn state_root(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("state")
}

// ── the PR list the daemon knows ──────────────────────────────────────────────

fn t0() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 14, 12, 0, 0).unwrap()
}

fn pr_of(repo: &str, number: u64, lifecycle: Lifecycle, owner: Owner) -> AuthoredPr {
    AuthoredPr {
        repo: repo.into(),
        number,
        url: format!("https://github.com/{repo}/pull/{number}"),
        title: "A change".into(),
        draft: false,
        updated_at: t0(),
        group: Group::Ready,
        lifecycle,
        ended_at: None,
        base_ref: None,
        base_name: String::new(),
        ready: None,
        conflicts: false,
        conflicts_checked_at: None,
        details_unavailable: false,
        checks: Checks {
            state: ChecksState::Passing,
            passed: 1,
            failed: 0,
            pending: 0,
            failing_names: vec![],
        },
        review: Review {
            state: ReviewState::Approved,
            logins: vec!["alice".into()],
        },
        new_comments: 0,
        unresolved_threads: 0,
        threads_truncated: false,
        acknowledged: None,
        owner,
        told: None,
        pill: false,
        head_sha_short: Some("aaaaaaaa".into()),
        perri: None,
        merge_via: None,
        queue: None,
        attention_key: String::new(),
    }
}

/// `REPO#N`, open, owned as `owner` says.
fn pr(owner: Owner) -> AuthoredPr {
    pr_of(REPO, N, Lifecycle::Open, owner)
}

fn owned(kind: OwnerKind, tag: &str, via: Via) -> Owner {
    Owner {
        kind,
        tag: Some(tag.into()),
        name: Some(if tag == OTHER { OTHER_NAME } else { tag }.into()),
        job_id: (via == Via::MotherJob).then(|| "job-1".to_owned()),
        via: Some(via),
        candidates: Vec::new(),
    }
}

fn ambiguous() -> Owner {
    Owner {
        kind: OwnerKind::Ambiguous,
        tag: None,
        name: None,
        job_id: None,
        via: None,
        candidates: vec![
            Candidate {
                tag: OTHER.into(),
                name: OTHER_NAME.into(),
                via: Via::Claimed,
                job_id: None,
                closed: false,
            },
            Candidate {
                tag: "cody-third".into(),
                name: "Third".into(),
                via: Via::OnBranch,
                job_id: None,
                closed: false,
            },
        ],
    }
}

fn snapshot(prs: Vec<AuthoredPr>) -> AuthoredPrsSnapshot {
    let usage = UsageCounts::default();
    AuthoredPrsSnapshot {
        generated_at: t0(),
        token: TokenState::Connected,
        relay: RelayInfo {
            state: RelayState::NotConfigured,
            since: None,
            org: "Carefeed".into(),
        },
        poll: PollInfo {
            state: PollState::Ok,
            checked_at: None,
            interval_secs: 60,
            resumes_at: None,
            retry_at: None,
        },
        refresh_blocked: None,
        hidden_orgs: vec![],
        total_open: prs.len() as u32,
        shown: prs.len() as u32,
        prs,
        usage: UsageView {
            window_secs: 3600,
            window: usage,
            since_start: usage,
        },
    }
}

fn focus_meta(tag: &str, agent: &str, built_in: bool) -> FocusMeta {
    FocusMeta {
        no_codebase: None,
        tag: tag.into(),
        display_name: if tag == OTHER { OTHER_NAME } else { tag }.into(),
        agent_name: agent.into(),
        project_name: None,
        org: None,
        is_built_in: built_in,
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

// ── the harness ───────────────────────────────────────────────────────────────

struct Harness {
    state: McpSharedState,
    dir: TempDir,
    /// The claim store the tool writes to.
    store: Arc<AuthoredPrStore>,
    /// Holds the list the verbs see (the engine itself has no token).
    _feed: watch::Sender<Option<AuthoredPrsSnapshot>>,
    _engine: tokio::task::JoinHandle<()>,
    _jobs: watch::Sender<Vec<nostromo::mother::MotherJob>>,
}

impl Harness {
    /// The list holds `REPO#N` (owned as `owner` says) and a PR of an
    /// excluded owner.
    async fn new(actions_wired: bool, owner: Owner) -> Harness {
        Self::with_rows(
            actions_wired,
            vec![
                pr(owner),
                pr_of(EXCLUDED_REPO, 5, Lifecycle::Open, Owner::unknown()),
            ],
        )
        .await
    }

    async fn with_rows(actions_wired: bool, rows: Vec<AuthoredPr>) -> Harness {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(state_root(dir.path())).unwrap();
        let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
            dir.path().join("panes.json"),
        )));
        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("sessions.json"),
        )));
        let exclude = ExcludedOrgs::new(["secret-org"]);
        // An engine with no token, so the poller never asks GitHub anything.
        let (jobs_tx, jobs_rx) = watch::channel(Vec::new());
        let engine = AuthoredPrsSource::spawn(Deps {
            state_root: Some(state_root(dir.path())),
            exclude_orgs: exclude.clone(),
            ready_notice: false,
            api_base: "http://127.0.0.1:9".into(),
            github: None,
            token_resolver: None,
            relay_status: Arc::new(RelayStatus::new()),
            relay_configured: false,
            relay_rx: None,
            jobs_rx,
            focuses: Arc::new(Vec::new),
            projects_root: dir.path().join("projects"),
            clock: Arc::new(TokioClock::new(Utc::now())),
        });
        let (feed, rx) = watch::channel(Some(snapshot(rows)));
        if actions_wired {
            let actions = AuthoredPrActions::from_parts(
                Arc::clone(&engine.demand),
                rx,
                Arc::clone(&engine.store),
                Arc::clone(&engine.memory),
                dir.path().join("projects"),
                dir.path().join("agents"),
                Arc::new(TokioClock::new(Utc::now())),
            )
            .with_exclusions(exclude);
            session_mgr
                .lock()
                .unwrap()
                .configure_authored_pr_actions(Arc::new(actions));
        }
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
        let state = McpSharedState::for_daemon(backend);
        // The focuses that exist; `STRANGER` is not one of them.
        session_mgr.lock().unwrap().set_focus_registry(vec![
            focus_meta(TAG, "cody", false),
            focus_meta(OTHER, "cody", false),
            focus_meta(NET_TAG, "cody", false),
            focus_meta(BUILT_IN, "cody", true),
            focus_meta(MAIL, "fred", false),
        ]);
        // A session a network peer has been steering.
        session_mgr
            .lock()
            .unwrap()
            .sensitive_tags()
            .mark_network_driven(NET_TAG);
        Harness {
            state,
            dir,
            store: Arc::clone(&engine.store),
            _feed: feed,
            _engine: engine.task,
            _jobs: jobs_tx,
        }
    }

    /// What the store holds for `REPO#N`.
    fn entry(&self) -> Option<Entry> {
        self.store.get(&key())
    }

    /// The links file's bytes (`None`: nothing was ever written).
    fn file_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(state_root(self.dir.path()).join("authored-pr-links.json")).ok()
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

/// Connect as `tag` (no tag: no identified caller), initialised.
async fn connect(h: &Harness, tag: Option<&str>) -> Session {
    let socket = h
        .dir
        .path()
        .join(format!("mcp-{}.sock", tag.unwrap_or("anon")));
    let server = McpServer::bind(socket.clone(), h.state.clone())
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
    async fn call_raw(&mut self, args: Value) -> Value {
        self.rpc("tools/call", json!({"name": TOOL, "arguments": args}))
            .await
    }

    /// The tool's own JSON answer; panics on a protocol-level refusal.
    async fn call(&mut self, args: Value) -> Value {
        let resp = self.call_raw(args).await;
        assert!(resp.get("error").is_none(), "refused outright: {resp}");
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no content: {resp}"));
        serde_json::from_str(text).expect("tool content is JSON")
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
}

/// `tag` makes `args` against a harness whose list says `owner` owns the PR.
async fn answer(h: &Harness, tag: &str, args: Value) -> Value {
    connect(h, Some(tag)).await.call(args).await
}

fn mark() -> Value {
    json!({"repo": REPO, "pr": N})
}

/// What the tool answers for a PR the caller owns.
fn handled() -> Value {
    json!({"ok": true, "repo": REPO, "pr": N, "handled": true})
}

fn assert_refused(r: &Value, code: &str) {
    assert_eq!(r["error"], code, "{r}");
    assert!(r.get("ok").is_none() && r.get("handled").is_none(), "{r}");
    // Never by whom.
    let text = r.to_string();
    for who in [OTHER, OTHER_NAME, "cody-third", "Third", "ghost"] {
        assert!(!text.contains(who), "`{who}` leaked: {r}");
    }
}

/// `REPO#N` as `owner` says it is owned, in the four ways a focus owns a PR.
fn owners_of(tag: &str) -> Vec<(&'static str, Owner)> {
    vec![
        (
            "a Mother job",
            owned(OwnerKind::MotherJob, tag, Via::MotherJob),
        ),
        (
            "the user's link",
            owned(OwnerKind::Linked, tag, Via::Linked),
        ),
        ("a claim", owned(OwnerKind::Linked, tag, Via::Claimed)),
        ("the branch", owned(OwnerKind::OnBranch, tag, Via::OnBranch)),
    ]
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_focus_that_owns_a_pr_marks_it_handled_whichever_way_it_owns_it() {
    for (how, owner) in owners_of(TAG) {
        let h = Harness::new(true, owner).await;
        let told_at = told(&h, TAG);
        let mut s = connect(&h, Some(TAG)).await;

        let r = s.call(json!({"repo": REPO.to_uppercase(), "pr": N})).await;

        assert_eq!(r, handled(), "{how}: the repo comes back in lower case");
        let acked = h
            .entry()
            .and_then(|e| e.acked)
            .unwrap_or_else(|| panic!("{how}: no acknowledgement"));
        assert_eq!(acked.by, AckBy::Focus, "{how}");
        assert_eq!(acked.tag.as_deref(), Some(TAG), "{how}");
        assert_eq!(acked.head, None, "{how}: this harness knows no head");
        assert_eq!(acked.at, told_at, "{how}: no later than the tell");
        // On disk it is who and when, and nothing else (beside the tell).
        let file: Value = serde_json::from_slice(&h.file_bytes().expect("written")).unwrap();
        let entry = file[key()].as_object().unwrap();
        assert_eq!(entry.keys().collect::<Vec<_>>(), ["acked", "told"], "{how}");
        let mut fields: Vec<_> = entry["acked"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        fields.sort();
        assert_eq!(fields, ["at", "by", "tag"], "{how}");
        assert_eq!(entry["acked"]["by"], "focus");
        assert_eq!(entry["acked"]["tag"], TAG);
    }
}

#[tokio::test]
async fn marking_handled_leaves_the_told_record_and_the_link_as_they_were() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    h.store.link(&key(), TAG, t0());
    h.store
        .told(&key(), TAG, t0(), "some-key", ToldSource::Auto);
    let before = h.entry().unwrap();

    let r = answer(&h, TAG, mark()).await;

    assert_eq!(r, handled());
    let after = h.entry().unwrap();
    assert_eq!(after.told, before.told, "the told record");
    assert_eq!(after.link, before.link, "the link");
    assert!(after.claim.is_none() && after.withdrawn.is_none());
    assert!(after.acked.is_some());
}

#[tokio::test]
async fn marking_it_again_with_nothing_new_succeeds_as_not_handled_and_the_time_stays() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    let told_at = told(&h, TAG);
    let mut s = connect(&h, Some(TAG)).await;
    assert_eq!(s.call(mark()).await, handled());
    let first = h.entry().unwrap().acked.unwrap();
    assert_eq!(first.at, told_at);

    tokio::time::sleep(Duration::from_millis(30)).await;
    let again = s.call(mark()).await;

    assert_eq!(
        again,
        json!({"ok": true, "repo": REPO, "pr": N, "handled": false}),
        "it worked, and moved nothing"
    );
    assert_eq!(
        h.entry().unwrap().acked.unwrap(),
        first,
        "the record is as it was"
    );
}

#[tokio::test]
async fn a_newer_tell_lets_the_focus_acknowledge_again() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    let first_tell = told(&h, TAG);
    let mut s = connect(&h, Some(TAG)).await;
    assert_eq!(s.call(mark()).await, handled());
    assert_eq!(h.entry().unwrap().acked.unwrap().at, first_tell);

    let second_tell = Utc::now() - chrono::Duration::seconds(5);
    h.store
        .told(&key(), TAG, second_tell, "newer-key", ToldSource::Auto);
    let r = s.call(mark()).await;

    assert_eq!(r, handled(), "the acknowledgement advanced");
    assert_eq!(h.entry().unwrap().acked.unwrap().at, second_tell);
}

#[tokio::test]
async fn a_focus_never_told_about_the_pr_is_refused_not_told_and_nothing_is_stored() {
    for (how, owner) in owners_of(TAG) {
        let h = Harness::new(true, owner).await;

        let r = answer(&h, TAG, mark()).await;

        assert_refused(&r, "not_told");
        assert!(h.entry().is_none(), "{how}: something was stored");
        assert!(h.file_bytes().is_none(), "{how}: something was written");
    }
}

#[tokio::test]
async fn a_claim_alone_is_no_tell() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Claimed)).await;
    assert_eq!(h.store.claim(&key(), TAG, t0(), None), Ok(true));
    let before = h.entry().unwrap();

    let r = answer(&h, TAG, mark()).await;

    assert_refused(&r, "not_told");
    assert_eq!(h.entry().unwrap(), before, "the claim is all there is");
}

#[tokio::test]
async fn a_tell_to_another_focus_is_not_this_focus_tell() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    told(&h, OTHER);
    let before = h.entry().unwrap();

    let r = answer(&h, TAG, mark()).await;

    assert_refused(&r, "not_told");
    assert_eq!(h.entry().unwrap(), before, "nothing was stored");
}

#[tokio::test]
async fn an_acknowledgement_that_cannot_be_saved_is_refused_not_saved_and_changes_nothing() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    let told_at = told(&h, TAG);
    let before = h.entry().unwrap();
    // A directory where the file is: every write of it fails.
    let path = state_root(h.dir.path()).join("authored-pr-links.json");
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir(&path).unwrap();

    let r = answer(&h, TAG, mark()).await;

    assert_refused(&r, "not_saved");
    assert_eq!(h.entry().unwrap(), before, "in memory it is as it was");

    // Once the disk is back the same call works.
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(answer(&h, TAG, mark()).await, handled());
    assert_eq!(h.entry().unwrap().acked.unwrap().at, told_at);
}

#[tokio::test]
async fn the_tool_is_offered_to_an_ordinary_focus() {
    let h = Harness::new(true, Owner::unknown()).await;
    let mut s = connect(&h, Some(TAG)).await;
    assert!(s.tool_names().await.iter().any(|n| n == TOOL));
}

#[tokio::test]
async fn a_pr_another_focus_owns_is_not_yours_and_nothing_is_stored() {
    for (how, owner) in owners_of(OTHER) {
        let h = Harness::new(true, owner).await;

        let r = answer(&h, TAG, mark()).await;

        assert_refused(&r, "not_your_pr");
        assert!(h.entry().is_none(), "{how}: something was stored");
        assert!(h.file_bytes().is_none(), "{how}: something was written");
    }
}

#[tokio::test]
async fn a_pr_with_no_owner_several_owners_or_a_closed_owner_is_not_yours_and_nothing_is_stored() {
    let cases = [
        ("no owner", Owner::unknown()),
        ("several candidates", ambiguous()),
        // The caller's own tag, but the focus is closed: the row cannot be told.
        ("a closed owner", owned(OwnerKind::Closed, TAG, Via::Linked)),
        (
            "a closed Mother owner",
            owned(OwnerKind::Closed, TAG, Via::MotherJob),
        ),
    ];
    for (how, owner) in cases {
        let h = Harness::new(true, owner).await;

        let r = answer(&h, TAG, mark()).await;

        assert_refused(&r, "not_your_pr");
        assert!(h.entry().is_none(), "{how}: something was stored");
        assert!(h.file_bytes().is_none(), "{how}: something was written");
    }
}

#[tokio::test]
async fn a_caller_that_is_no_registered_tellable_focus_stores_nothing() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;

    // No Hello pty: the daemon cannot say who is calling.
    let r = connect(&h, None).await.call(mark()).await;
    assert_eq!(r["error"], "unidentified_caller", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    // Any local process can open the socket and name a focus that is not one.
    let r = answer(&h, STRANGER, mark()).await;
    assert_eq!(r["error"], "unidentified_caller", "{r}");
    // A built-in focus, and a mail/calendar/notes one, are never told about PRs.
    for tag in [BUILT_IN, MAIL] {
        let r = answer(&h, tag, mark()).await;
        assert_eq!(r["error"], "not_eligible", "{tag}: {r}");
        assert!(r.get("ok").is_none(), "{tag}: {r}");
    }
    assert!(h.entry().is_none(), "something was stored");
    assert!(h.file_bytes().is_none());

    // Control: the owning focus, once told, is taken.
    told(&h, TAG);
    assert_eq!(answer(&h, TAG, mark()).await, handled());
}

#[tokio::test]
async fn anything_that_is_not_a_valid_call_is_refused_and_nothing_is_stored() {
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    let mut s = connect(&h, Some(TAG)).await;

    let with = |key: &str, value: Value| {
        let mut args = mark();
        args[key] = value;
        args
    };
    let without = |key: &str| {
        let mut args = mark();
        args.as_object_mut().unwrap().remove(key);
        args
    };
    let cases: Vec<(&str, Value)> = vec![
        ("a repo without a slash", with("repo", json!("canary-repo"))),
        ("an empty repo", with("repo", json!(""))),
        ("a repo with a path", with("repo", json!("a/b/c"))),
        ("a repo that is a number", with("repo", json!(5))),
        ("no repo", without("repo")),
        ("pr zero", with("pr", json!(0))),
        ("pr negative", with("pr", json!(-1))),
        ("pr as a string", with("pr", json!("424242"))),
        ("pr as a float", with("pr", json!(4.5))),
        ("pr null", with("pr", Value::Null)),
        ("no pr", without("pr")),
        ("an extra argument `focus`", with("focus", json!(OTHER))),
        ("an extra argument `tag`", with("tag", json!(OTHER))),
        ("an extra argument `by`", with("by", json!(OTHER))),
        ("an extra argument `claim`", with("claim", json!(true))),
        (
            "an extra argument `at`",
            with("at", json!("2020-01-01T00:00:00Z")),
        ),
    ];
    for (what, args) in cases {
        let r = s.call(args).await;
        assert_eq!(r["error"], "invalid_args", "{what}: {r}");
        assert!(r.get("ok").is_none(), "{what}: {r}");
        assert!(h.entry().is_none(), "{what}: something was stored");
    }

    // No arguments at all, and arguments that are not an object.
    for (what, params) in [
        ("no arguments", json!({"name": TOOL})),
        ("a list", json!({"name": TOOL, "arguments": []})),
        ("a string", json!({"name": TOOL, "arguments": "mark"})),
        ("a number", json!({"name": TOOL, "arguments": 7})),
    ] {
        let resp = s.rpc("tools/call", params).await;
        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
        let r: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        assert_eq!(r["error"], "invalid_args", "{what}: {resp}");
    }
    assert!(h.entry().is_none());
    assert!(h.file_bytes().is_none());

    // The control: the same call, valid, is taken (the focus was told).
    told(&h, TAG);
    assert_eq!(s.call(mark()).await, handled());
    assert!(h.entry().unwrap().acked.is_some());
}

#[tokio::test]
async fn a_pr_that_is_not_an_open_listed_pr_is_unknown_and_stores_nothing() {
    let rows = |extra: Vec<AuthoredPr>| {
        let mut v = vec![pr_of(EXCLUDED_REPO, 5, Lifecycle::Open, Owner::unknown())];
        v.extend(extra);
        v
    };
    // Not in the list at all.
    let h = Harness::with_rows(true, rows(vec![])).await;
    let r = answer(&h, TAG, mark()).await;
    assert_eq!(r["error"], "pr_unknown", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    assert!(h.entry().is_none());
    assert!(h.file_bytes().is_none());

    // Listed, but it ended (and its owner is the caller's).
    for lifecycle in [Lifecycle::Merged, Lifecycle::Closed] {
        let h = Harness::with_rows(
            true,
            rows(vec![pr_of(
                REPO,
                N,
                lifecycle,
                owned(OwnerKind::Linked, TAG, Via::Linked),
            )]),
        )
        .await;
        let r = answer(&h, TAG, mark()).await;
        assert_eq!(r["error"], "pr_unknown", "{lifecycle:?}: {r}");
        assert!(h.entry().is_none(), "{lifecycle:?}: something was stored");
    }

    // Listed on another number.
    let h = Harness::with_rows(
        true,
        rows(vec![pr_of(
            REPO,
            N + 1,
            Lifecycle::Open,
            owned(OwnerKind::Linked, TAG, Via::Linked),
        )]),
    )
    .await;
    let r = answer(&h, TAG, mark()).await;
    assert_eq!(r["error"], "pr_unknown", "{r}");
    assert!(h.entry().is_none());
}

#[tokio::test]
async fn an_excluded_owners_repo_is_unknown_and_its_name_is_never_stored_or_echoed() {
    // Even a row for it in the list (the engine never publishes one) does not
    // make it markable, and the file stays exactly as it was.
    let h = Harness::with_rows(
        true,
        vec![
            pr(owned(OwnerKind::Linked, TAG, Via::Linked)),
            pr_of(
                EXCLUDED_REPO,
                5,
                Lifecycle::Open,
                owned(OwnerKind::Linked, TAG, Via::Linked),
            ),
        ],
    )
    .await;
    told(&h, TAG);
    assert_eq!(
        answer(&h, TAG, mark()).await,
        handled(),
        "something is on disk"
    );
    let before = h.file_bytes();
    let excluded_key = key_string(EXCLUDED_REPO, 5);
    for args in [
        json!({"repo": EXCLUDED_REPO, "pr": 5}),
        json!({"repo": EXCLUDED_REPO.to_uppercase(), "pr": 5}),
    ] {
        let r = answer(&h, TAG, args.clone()).await;
        assert_eq!(r["error"], "pr_unknown", "{args}: {r}");
        assert!(r.get("ok").is_none(), "{r}");
        let text = r.to_string().to_ascii_lowercase();
        assert!(
            !text.contains("secret-org") && !text.contains("hidden-repo"),
            "the name was echoed: {r}"
        );
        assert!(h.store.get(&excluded_key).is_none(), "{args}: stored");
        assert_eq!(h.file_bytes(), before, "{args}: the file changed");
    }
}

#[tokio::test]
async fn without_the_authored_pr_list_the_tool_says_it_is_not_supported_and_stores_nothing() {
    let h = Harness::new(false, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    let r = connect(&h, Some(TAG)).await.call(mark()).await;
    assert_eq!(r["error"], "not_supported", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    assert!(h.entry().is_none());
    assert!(h.file_bytes().is_none());
}

#[tokio::test]
async fn a_session_a_network_peer_is_steering_is_not_offered_the_tool_and_cannot_call_it() {
    // The network-driven focus owns the PR: only the peer that steers it is the reason.
    let h = Harness::new(true, owned(OwnerKind::Linked, NET_TAG, Via::Linked)).await;

    let mut ordinary = connect(&h, Some(TAG)).await;
    assert!(
        ordinary.tool_names().await.iter().any(|n| n == TOOL),
        "control: the tool is offered"
    );

    let mut steered = connect(&h, Some(NET_TAG)).await;
    let names = steered.tool_names().await;
    assert!(!names.iter().any(|n| n == TOOL), "{names:?}");
    // The rest are still there: only this one is withheld.
    assert!(
        names.iter().any(|n| n == "perri.get_selected_index"),
        "{names:?}"
    );

    // Calling it by name anyway is refused, with the code a withdrawn tool gets.
    let resp = steered.call_raw(json!({"repo": REPO, "pr": N})).await;
    assert_eq!(resp["error"]["code"], -32001, "{resp}");
    assert!(resp.get("result").is_none(), "{resp}");
    assert!(
        h.entry().is_none(),
        "a network-driven call stored something"
    );
    assert!(h.file_bytes().is_none());
}
