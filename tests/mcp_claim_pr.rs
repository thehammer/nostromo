//! `nostromo.claim_pr` under the daemon-hosted MCP server, from outside: a real
//! Unix socket, the real tool dispatch, and the claim store the overview reads.
//!
//! * A registered, tellable focus that opened a PR by hand claims it; claiming
//!   again is the same answer and keeps the first time.
//! * A claim never takes a PR from another owner (the user's link, a Mother
//!   job, another focus on the branch, another focus's claim), never undoes the
//!   user's removal of a claim, and says by what kind of evidence the PR is
//!   owned, never by whom.
//! * Releasing (`claim: false`) removes the caller's own claim and nobody else's.
//! * Anything off (arguments, a caller that is no registered tellable focus, a
//!   PR that is not in the list, an excluded owner's repo) is refused and
//!   nothing is stored.
//! * A session a network peer is steering is not offered the tool, is refused
//!   when it calls it anyway, and nothing is stored.
//! * Two focuses claiming one PR at once: exactly one wins.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use nostromo::data::authored_prs::exclude::ExcludedOrgs;
use nostromo::data::authored_prs::links::{key_string, AuthoredPrStore, Entry};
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

const TOOL: &str = "nostromo.claim_pr";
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
    /// Feeds the list the verbs see (the engine itself has no token).
    feed: watch::Sender<Option<AuthoredPrsSnapshot>>,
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
            state_root: None,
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
            feed,
            _engine: engine.task,
            _jobs: jobs_tx,
        }
    }

    /// What the store holds for `REPO#N`.
    fn entry(&self) -> Option<Entry> {
        self.store.get(&key())
    }

    /// The list changes under the verbs (the engine published again).
    fn relist(&self, rows: Vec<AuthoredPr>) {
        self.feed.send(Some(snapshot(rows))).unwrap();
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

fn claim() -> Value {
    json!({"repo": REPO, "pr": N})
}

/// The same as [`claim`], with `claim: true` said.
fn explicit_claim() -> Value {
    json!({"repo": REPO, "pr": N, "claim": true})
}

fn release() -> Value {
    json!({"repo": REPO, "pr": N, "claim": false})
}

/// `tag` makes `args` against a harness whose list says `owner` owns the PR.
async fn answer(h: &Harness, tag: &str, args: Value) -> Value {
    connect(h, Some(tag)).await.call(args).await
}

fn assert_refused(r: &Value, code: &str, owner_via: Option<&str>) {
    assert_eq!(r["error"], code, "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    assert_eq!(r.get("owner_via").and_then(Value::as_str), owner_via, "{r}");
    // Never by whom.
    let text = r.to_string();
    for who in [OTHER, OTHER_NAME, "cody-third", "Third", "ghost"] {
        assert!(!text.contains(who), "`{who}` leaked: {r}");
    }
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_registered_focus_claims_an_unowned_pr_and_claiming_again_is_the_same_answer() {
    let h = Harness::new(true, Owner::unknown()).await;
    let mut s = connect(&h, Some(TAG)).await;

    let r = s.call(json!({"repo": REPO.to_uppercase(), "pr": N})).await;
    assert_eq!(
        r,
        json!({"ok": true, "repo": REPO, "pr": N, "claimed": true}),
        "the repo is acknowledged in lower case"
    );
    let first = h.entry().expect("a claim was stored");
    let claim = first.claim.clone().expect("a claim");
    assert_eq!(claim.tag, TAG);
    assert!(first.link.is_none() && first.withdrawn.is_none());

    tokio::time::sleep(Duration::from_millis(30)).await;
    // The list has not caught up yet.
    let again = s.call(explicit_claim()).await;
    assert_eq!(again, r);
    // And once it has.
    h.relist(vec![pr(owned(OwnerKind::Linked, TAG, Via::Claimed))]);
    let later = s.call(explicit_claim()).await;
    assert_eq!(later, r);
    assert_eq!(
        h.entry().unwrap().claim.unwrap().at,
        claim.at,
        "the first time is kept"
    );
}

#[tokio::test]
async fn the_tool_is_offered_to_an_ordinary_focus() {
    let h = Harness::new(true, Owner::unknown()).await;
    let mut s = connect(&h, Some(TAG)).await;
    assert!(s.tool_names().await.iter().any(|n| n == TOOL));
}

#[tokio::test]
async fn anything_that_is_not_a_valid_claim_is_refused_and_nothing_is_stored() {
    let h = Harness::new(true, Owner::unknown()).await;
    let mut s = connect(&h, Some(TAG)).await;

    let with = |key: &str, value: Value| {
        let mut args = claim();
        args[key] = value;
        args
    };
    let without = |key: &str| {
        let mut args = claim();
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
        ("claim as a string", with("claim", json!("true"))),
        ("claim as a number", with("claim", json!(1))),
        ("claim as a list", with("claim", json!([true]))),
        ("an extra argument `focus`", with("focus", json!(OTHER))),
        ("an extra argument `tag`", with("tag", json!(OTHER))),
        (
            "an extra argument `origin`",
            with("origin", json!("mother")),
        ),
        ("an extra argument `by`", with("by", json!(OTHER))),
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
        ("a string", json!({"name": TOOL, "arguments": "claim"})),
        ("a number", json!({"name": TOOL, "arguments": 7})),
    ] {
        let resp = s.rpc("tools/call", params).await;
        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
        let r: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        assert_eq!(r["error"], "invalid_args", "{what}: {resp}");
    }
    assert!(h.entry().is_none());

    // The control: the same call, valid, is taken.
    assert_eq!(s.call(claim()).await["claimed"], true);
    assert!(h.entry().unwrap().claim.is_some());
}

#[tokio::test]
async fn a_caller_that_is_no_registered_tellable_focus_stores_nothing() {
    let h = Harness::new(true, Owner::unknown()).await;

    // No Hello pty: the daemon cannot say who is calling.
    let r = connect(&h, None).await.call(claim()).await;
    assert_eq!(r["error"], "unidentified_caller", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    // Any local process can open the socket and claim a name.
    for args in [claim(), release()] {
        let r = answer(&h, STRANGER, args).await;
        assert_eq!(r["error"], "unidentified_caller", "{r}");
        assert!(r.get("ok").is_none(), "{r}");
    }
    // A built-in focus, and a mail/calendar/notes one, are never told about PRs.
    for tag in [BUILT_IN, MAIL] {
        let r = answer(&h, tag, claim()).await;
        assert_eq!(r["error"], "not_eligible", "{tag}: {r}");
        assert!(r.get("ok").is_none(), "{tag}: {r}");
    }
    assert!(h.entry().is_none(), "something was stored");

    // Control: a registered focus is taken.
    assert_eq!(answer(&h, TAG, claim()).await["claimed"], true);
    assert_eq!(h.entry().unwrap().claim.unwrap().tag, TAG);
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
    let r = answer(&h, TAG, claim()).await;
    assert_eq!(r["error"], "pr_unknown", "{r}");
    assert!(r.get("ok").is_none(), "{r}");
    assert!(h.entry().is_none());

    // Listed, but it ended.
    for lifecycle in [Lifecycle::Merged, Lifecycle::Closed] {
        let h = Harness::with_rows(
            true,
            rows(vec![pr_of(REPO, N, lifecycle, Owner::unknown())]),
        )
        .await;
        let r = answer(&h, TAG, claim()).await;
        assert_eq!(r["error"], "pr_unknown", "{lifecycle:?}: {r}");
        assert!(h.entry().is_none(), "{lifecycle:?}: something was stored");
    }

    // Listed on another number.
    let h = Harness::with_rows(
        true,
        rows(vec![pr_of(REPO, N + 1, Lifecycle::Open, Owner::unknown())]),
    )
    .await;
    let r = answer(&h, TAG, claim()).await;
    assert_eq!(r["error"], "pr_unknown", "{r}");
    assert!(h.entry().is_none());
}

#[tokio::test]
async fn an_excluded_owners_repo_is_unknown_and_its_name_is_never_stored_or_echoed() {
    // Even a row for it in the list (the engine never publishes one) does not
    // make it claimable.
    let h = Harness::new(true, Owner::unknown()).await;
    let excluded_key = key_string(EXCLUDED_REPO, 5);
    for args in [
        json!({"repo": EXCLUDED_REPO, "pr": 5}),
        json!({"repo": EXCLUDED_REPO.to_uppercase(), "pr": 5}),
        json!({"repo": EXCLUDED_REPO, "pr": 5, "claim": false}),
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
    }
}

#[tokio::test]
async fn a_pr_a_mother_job_opened_belongs_to_the_focus_that_queued_it() {
    // Another focus's job: refused, and by what kind of evidence only.
    let h = Harness::new(true, owned(OwnerKind::MotherJob, OTHER, Via::MotherJob)).await;
    let r = answer(&h, TAG, claim()).await;
    assert_refused(&r, "already_owned", Some("mother_job"));
    assert!(h.entry().is_none(), "something was stored");

    // The caller's own job: nothing to claim, said so.
    let h = Harness::new(true, owned(OwnerKind::MotherJob, TAG, Via::MotherJob)).await;
    let r = answer(&h, TAG, claim()).await;
    assert_eq!(
        r,
        json!({"ok": true, "repo": REPO, "pr": N, "claimed": false, "already_owner": "mother_job"})
    );
    assert!(h.entry().is_none(), "something was stored");
}

#[tokio::test]
async fn the_users_link_is_never_overridden_by_a_claim() {
    // A link to another focus.
    let h = Harness::new(true, owned(OwnerKind::Linked, OTHER, Via::Linked)).await;
    h.store.link(&key(), OTHER, t0());
    let r = answer(&h, TAG, claim()).await;
    assert_refused(&r, "already_owned", Some("linked"));
    let e = h.entry().unwrap();
    assert!(e.claim.is_none());
    assert_eq!(e.link.unwrap().tag, OTHER, "the link is untouched");

    // A link to the caller: it already owns it.
    let h = Harness::new(true, owned(OwnerKind::Linked, TAG, Via::Linked)).await;
    h.store.link(&key(), TAG, t0());
    let r = answer(&h, TAG, claim()).await;
    assert_eq!(
        r,
        json!({"ok": true, "repo": REPO, "pr": N, "claimed": false, "already_owner": "linked"})
    );
    let e = h.entry().unwrap();
    assert!(e.claim.is_none());
    assert_eq!(e.link.unwrap().tag, TAG);
}

#[tokio::test]
async fn a_focus_on_the_prs_branch_is_not_displaced_by_another_focuss_claim() {
    // Another focus is on the branch.
    let h = Harness::new(true, owned(OwnerKind::OnBranch, OTHER, Via::OnBranch)).await;
    let r = answer(&h, TAG, claim()).await;
    assert_refused(&r, "already_owned", Some("on_branch"));
    assert!(h.entry().is_none(), "something was stored");

    // The caller is: it may still say so, and the claim is stored.
    let h = Harness::new(true, owned(OwnerKind::OnBranch, TAG, Via::OnBranch)).await;
    let r = answer(&h, TAG, claim()).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["claimed"], true, "{r}");
    assert_eq!(h.entry().unwrap().claim.unwrap().tag, TAG);
}

#[tokio::test]
async fn a_pr_with_several_possible_owners_is_ambiguous_and_stores_nothing() {
    let h = Harness::new(true, ambiguous()).await;
    let r = answer(&h, TAG, claim()).await;
    assert_refused(&r, "ambiguous", None);
    assert!(h.entry().is_none(), "something was stored");
}

#[tokio::test]
async fn another_focuss_claim_holds_unless_that_focus_has_closed_and_a_closed_mother_owner_always_holds(
) {
    // Another open focus claimed it.
    let h = Harness::new(true, owned(OwnerKind::Linked, OTHER, Via::Claimed)).await;
    assert_eq!(h.store.claim(&key(), OTHER, t0(), None), Ok(true));
    let r = answer(&h, TAG, claim()).await;
    assert_refused(&r, "already_owned", Some("claimed"));
    assert_eq!(h.entry().unwrap().claim.unwrap().tag, OTHER, "kept");

    // The claimant has closed: the caller's claim replaces it.
    let h = Harness::new(true, owned(OwnerKind::Closed, "ghost", Via::Claimed)).await;
    assert_eq!(h.store.claim(&key(), "ghost", t0(), None), Ok(true));
    let r = answer(&h, TAG, claim()).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["claimed"], true, "{r}");
    assert_eq!(h.entry().unwrap().claim.unwrap().tag, TAG, "replaced");

    // A closed Mother owner is not replaced by a claim.
    let h = Harness::new(true, owned(OwnerKind::Closed, "ghost", Via::MotherJob)).await;
    let r = answer(&h, TAG, claim()).await;
    assert_refused(&r, "already_owned", Some("mother_job"));
    assert!(h.entry().is_none(), "something was stored");
}

#[tokio::test]
async fn a_claim_the_user_removed_may_not_be_made_again_by_any_session() {
    let h = Harness::new(true, Owner::unknown()).await;
    assert_eq!(answer(&h, TAG, claim()).await["claimed"], true);
    // The user unlinks it in the overview.
    assert!(h.store.unlink(&key(), Utc::now()));
    h.relist(vec![pr(Owner::unknown())]);

    for tag in [TAG, OTHER] {
        let r = answer(&h, tag, claim()).await;
        assert_refused(&r, "released_by_user", None);
    }
    let e = h.entry().unwrap();
    assert!(e.claim.is_none(), "no claim came back");
    assert_eq!(e.withdrawn.unwrap().tag, TAG);
}

#[tokio::test]
async fn a_focus_releases_its_own_claim_and_only_its_own() {
    let h = Harness::new(true, Owner::unknown()).await;

    // Nothing to release.
    let r = answer(&h, TAG, release()).await;
    assert_eq!(
        r,
        json!({"ok": true, "repo": REPO, "pr": N, "released": false})
    );
    assert!(h.entry().is_none());

    // Its own claim.
    assert_eq!(answer(&h, TAG, claim()).await["claimed"], true);
    let r = answer(&h, TAG, release()).await;
    assert_eq!(
        r,
        json!({"ok": true, "repo": REPO, "pr": N, "released": true})
    );
    assert!(h.entry().is_none(), "the claim is gone");
    // Releasing is not the user's removal: it may claim again.
    assert_eq!(answer(&h, TAG, claim()).await["claimed"], true);

    // Another's: refused, and kept.
    h.relist(vec![pr(owned(OwnerKind::Linked, TAG, Via::Claimed))]);
    let r = answer(&h, OTHER, release()).await;
    assert_refused(&r, "not_your_claim", None);
    assert_eq!(h.entry().unwrap().claim.unwrap().tag, TAG, "kept");
}

#[tokio::test]
async fn without_the_authored_pr_list_the_tool_says_it_is_not_supported_and_stores_nothing() {
    let h = Harness::new(false, Owner::unknown()).await;
    let mut s = connect(&h, Some(TAG)).await;
    for args in [claim(), release()] {
        let r = s.call(args).await;
        assert_eq!(r["error"], "not_supported", "{r}");
        assert!(r.get("ok").is_none(), "{r}");
    }
    assert!(h.entry().is_none());
}

#[tokio::test]
async fn a_session_a_network_peer_is_steering_is_not_offered_the_tool_and_cannot_call_it() {
    let h = Harness::new(true, Owner::unknown()).await;

    // An ordinary session is offered it.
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
    for args in [claim(), release()] {
        let resp = steered.call_raw(args).await;
        assert_eq!(resp["error"]["code"], -32001, "{resp}");
        assert!(resp.get("result").is_none(), "{resp}");
    }
    assert!(
        h.entry().is_none(),
        "a network-driven call stored something"
    );

    // Control: the ordinary session's claim is kept.
    assert_eq!(ordinary.call(claim()).await["claimed"], true);
    assert_eq!(h.entry().unwrap().claim.unwrap().tag, TAG);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_focuses_claiming_one_pr_at_once_leave_exactly_one_winner() {
    for round in 0..10 {
        let h = Harness::new(true, Owner::unknown()).await;
        let mut a = connect(&h, Some(TAG)).await;
        let mut b = connect(&h, Some(OTHER)).await;

        let (ra, rb) = tokio::join!(a.call(claim()), b.call(claim()));

        let won = |r: &Value| r["ok"] == true && r["claimed"] == true;
        assert_eq!(
            [&ra, &rb].into_iter().filter(|r| won(r)).count(),
            1,
            "round {round}: {ra} / {rb}"
        );
        let (winner, loser, winner_tag) = if won(&ra) {
            (&ra, &rb, TAG)
        } else {
            (&rb, &ra, OTHER)
        };
        assert_eq!(winner["claimed"], true);
        assert_refused_by_claim(loser);
        assert_eq!(
            h.entry().unwrap().claim.unwrap().tag,
            winner_tag,
            "round {round}: the store holds the winner's claim"
        );
    }
}

/// The loser of a race: owned by another's claim, never saying whose.
fn assert_refused_by_claim(r: &Value) {
    assert_eq!(r["error"], "already_owned", "{r}");
    assert_eq!(r["owner_via"], "claimed", "{r}");
    let text = r.to_string();
    assert!(!text.contains(TAG) && !text.contains(OTHER), "{r}");
}
