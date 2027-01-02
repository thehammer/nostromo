//! What the pull requests of a plan hold, and what is done with it.
//!
//! One `pr_refresh::refresh` is one run: it reads from GitHub what the cache of
//! pull-request contents lacks, refreshes the answers the daemon holds for each
//! pull request, and tells the session that queued a job about new warnings.
//! What must never happen is "clean" for something that was not checked.
//!
//! Every test writes a tiny plan (a goal `demo` and its tasks) into a temp dir,
//! seeds the PR-state cache (the run does not refresh it), serves GitHub from a
//! wiremock and records notices in a fake port. The clock is a test clock.
//! Nothing touches `~/.mother`, `~/.nostromo` or the real network.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::future::Future;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use lambert_core::clock::Clock;
use lambert_core::config::LambertSettings;
use lambert_core::engine::{Engine, EngineConfig};
use lambert_core::loose_ends::{LooseEnd, Report, ASKED_MARKER};
use lambert_core::ops::{self, OpContext};
use lambert_core::pr_names::PrNames;
use lambert_core::sources::{LinkSources, LooseEndsFact, PrNamesFact};
use nostromo::data::authored_prs::github::Api;
use nostromo::data::authored_prs::notice::Joins;
use nostromo::data::pr_contents::{NewRead, PrContents};
use nostromo::data::pr_states::PrStateCache;
use nostromo::ipc::session_manager::{NoticeDelivery, LAMBERT_JOINS_KEY_PREFIX};
use nostromo::lambert_host::notifier::NoticePort;
use nostromo::lambert_host::pr_refresh::refresh;
use nostromo::lambert_host::tasks::start;
use nostromo::lambert_host::{ApiFactory, Availability, LambertHost};
use nostromo::mother::history::JobHistory;
use nostromo::mother::origin::{JobAnnotation, NotifyLevel, OriginKind, OriginView};
use nostromo::mother::plan_fingerprint::FingerprintCache;
use nostromo::mother::MotherJob;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use tokio::sync::watch;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const BODY_MARKER: &str = "zzbodymarker";
const CONTEXT_MARKER: &str = "zzcontextmarker";
const REMOVED_MARKER: &str = "zzremovedmarker";
/// The two words of a comment on an added line.
const ADDED_MARKERS: [&str; 2] = ["zzaddedfirst", "zzaddedsecond"];

// ═════════════════════════════════════════════════════════════════════════════
// The plan
// ═════════════════════════════════════════════════════════════════════════════

/// A task `demo.<name>` that touches `src/<name>.rs`.
#[derive(Clone)]
struct Task {
    name: &'static str,
    creates: &'static [&'static str],
    prs: Vec<u64>,
}

fn task(name: &'static str, prs: &[u64]) -> Task {
    Task {
        name,
        creates: &[],
        prs: prs.to_vec(),
    }
}

impl Task {
    fn creates(mut self, names: &'static [&'static str]) -> Task {
        self.creates = names;
        self
    }
}

fn url(n: u64) -> String {
    format!("https://github.com/acme/widgets/pull/{n}")
}

/// The head commit of PR `n` after `push` pushes.
fn sha(n: u64, push: u64) -> String {
    format!("{:040x}", n * 1000 + push + 1)
}

// ═════════════════════════════════════════════════════════════════════════════
// GitHub
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Copy)]
enum Refusal {
    ServerError,
    TooManyRequests,
    AllowanceSpent,
    Unauthorized,
    /// A 403 with allowance left: the token lacks access.
    Forbidden,
    NotFound,
    /// A 4xx with no meaning of its own here.
    Unprocessable,
    /// A 200 whose body is not a pull request.
    Garbled,
}

impl Refusal {
    fn response(self) -> ResponseTemplate {
        match self {
            Refusal::ServerError => ResponseTemplate::new(500),
            Refusal::TooManyRequests => {
                ResponseTemplate::new(429).insert_header("retry-after", "60")
            }
            Refusal::AllowanceSpent => ResponseTemplate::new(403)
                .insert_header("x-ratelimit-resource", "core")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-limit", "5000")
                .insert_header("x-ratelimit-reset", "1900000000"),
            Refusal::Unauthorized => ResponseTemplate::new(401),
            Refusal::Forbidden => ResponseTemplate::new(403)
                .insert_header("x-ratelimit-resource", "core")
                .insert_header("x-ratelimit-remaining", "4999")
                .insert_header("x-ratelimit-limit", "5000")
                .insert_header("x-ratelimit-reset", "1900000000")
                .set_body_json(json!({ "message": "Resource not accessible" })),
            Refusal::NotFound => ResponseTemplate::new(404),
            Refusal::Unprocessable => ResponseTemplate::new(422),
            Refusal::Garbled => ResponseTemplate::new(200).set_body_string("<html></html>"),
        }
    }
}

#[derive(Clone)]
struct FakePr {
    head: String,
    merged_at: Option<String>,
    body: Option<String>,
    files: Vec<Value>,
    /// How the pull request itself is refused.
    refuse: Option<Refusal>,
    /// The page of the file list that fails.
    failing_page: Option<usize>,
    /// What the pull request says `changed_files` is, if not `files.len()`.
    changed_files: Option<usize>,
}

#[derive(Default)]
struct Hub {
    prs: BTreeMap<u64, FakePr>,
    /// Refuses every pull-request read after this many have been answered.
    limit_after: Option<usize>,
    /// Refuses this many reads, then answers.
    fail_first: usize,
    answered: usize,
}

#[derive(Clone)]
struct Responder(Arc<Mutex<Hub>>);

impl Respond for Responder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut hub = self.0.lock().unwrap();
        let Some(rest) = request
            .url
            .path()
            .strip_prefix("/repos/acme/widgets/pulls/")
        else {
            return ResponseTemplate::new(404);
        };
        let (number, files) = match rest.split_once('/') {
            Some((n, "files")) => (n, true),
            _ => (rest, false),
        };
        let Some(pr) = number
            .parse()
            .ok()
            .and_then(|n: u64| hub.prs.get(&n).cloned())
        else {
            return ResponseTemplate::new(404);
        };
        if !files {
            if hub.fail_first > 0 {
                hub.fail_first -= 1;
                return ResponseTemplate::new(500);
            }
            if hub.limit_after.is_some_and(|limit| hub.answered >= limit) {
                return Refusal::TooManyRequests.response();
            }
            if let Some(refusal) = pr.refuse {
                return refusal.response();
            }
            hub.answered += 1;
            return ResponseTemplate::new(200).set_body_json(json!({
                "head": { "sha": pr.head },
                "state": if pr.merged_at.is_some() { "closed" } else { "open" },
                "merged": pr.merged_at.is_some(),
                "merged_at": pr.merged_at,
                "body": pr.body,
                "changed_files": pr.changed_files.unwrap_or(pr.files.len()),
            }));
        }
        let page: usize = request
            .url
            .query_pairs()
            .find(|(k, _)| k == "page")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(1);
        if pr.failing_page == Some(page) {
            return ResponseTemplate::new(500);
        }
        let from = (page - 1) * 100;
        let items: Vec<&Value> = pr.files.iter().skip(from).take(100).collect();
        ResponseTemplate::new(200).set_body_json(json!(items))
    }
}

/// A file the pull request adds, holding one line.
fn adds(file: &str, line: &str) -> Value {
    json!({
        "filename": file, "status": "added", "changes": 1,
        "patch": format!("@@ -0,0 +1,1 @@\n+{line}"),
    })
}

/// `pub struct <name>` added in `src/<file>.rs`.
fn adds_type(file: &str, name: &str) -> Value {
    adds(
        &format!("src/{file}.rs"),
        &format!("pub struct {name} {{}}"),
    )
}

/// A change that adds no name.
fn adds_nothing() -> Value {
    adds("docs/readme.md", "A line of prose.")
}

/// A file renamed with `changes` changed lines and no patch given for them.
fn renames_without_patch(from: &str, to: &str, changes: u64) -> Value {
    json!({
        "filename": to, "previous_filename": from, "status": "renamed",
        "changes": changes,
    })
}

// ═════════════════════════════════════════════════════════════════════════════
// The notice port
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Debug)]
struct Sent {
    tag: String,
    key: String,
    merged: String,
    fresh: String,
}

#[derive(Default)]
struct Port {
    /// Deliveries that succeeded.
    sent: Mutex<Vec<Sent>>,
    /// Every call, failed ones too.
    attempts: Mutex<Vec<Sent>>,
    failing: AtomicBool,
    /// What the next deliveries answer; `Woke` once empty.
    answers: Mutex<VecDeque<NoticeDelivery>>,
}

impl NoticePort for Port {
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery> {
        let sent = Sent {
            tag: tag.to_owned(),
            key: key.to_owned(),
            merged: merged.to_owned(),
            fresh: fresh.to_owned(),
        };
        self.attempts.lock().unwrap().push(sent.clone());
        if self.failing.load(Ordering::SeqCst) {
            anyhow::bail!("no such session");
        }
        self.sent.lock().unwrap().push(sent);
        Ok(self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(NoticeDelivery::Woke))
    }
}

impl Port {
    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    fn attempts(&self) -> usize {
        self.attempts.lock().unwrap().len()
    }

    /// The tags told, in any order, repeats kept.
    fn told(&self) -> Vec<String> {
        let mut tags: Vec<String> = self.sent().into_iter().map(|s| s.tag).collect();
        tags.sort();
        tags
    }

    fn message_to(&self, tag: &str) -> Sent {
        let mut found: Vec<Sent> = self.sent().into_iter().filter(|s| s.tag == tag).collect();
        assert_eq!(found.len(), 1, "one message to {tag}: {found:#?}");
        found.remove(0)
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Rig
// ═════════════════════════════════════════════════════════════════════════════

/// The engine's clock: moves only when the test moves it.
struct TestClock(Mutex<DateTime<Utc>>);

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

fn base_time() -> DateTime<Utc> {
    "2026-12-24T09:00:00Z".parse().unwrap()
}

/// What the daemon vouches for about a job's origin.
#[derive(Clone, Copy)]
enum Origin {
    Focus(&'static str),
    FocusNotifyOff(&'static str),
    Unverified(&'static str),
    /// The record claims a focus; the daemon said nothing.
    ClaimedOnly(&'static str),
}

struct Rig {
    dir: TempDir,
    clock: Arc<TestClock>,
    server: MockServer,
    hub: Arc<Mutex<Hub>>,
    port: Arc<Port>,
    host: Arc<LambertHost>,
    live: Vec<MotherJob>,
}

impl Rig {
    /// The plan of `tasks`; every linked PR is open, adds nothing and has no
    /// body until a test says otherwise.
    async fn new(tasks: &[Task]) -> Rig {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("root");
        let prds = root.join("docs/prds");
        let nodes = root.join(".claude/lambert/nodes/demo");
        for sub in [&prds, &nodes] {
            fs::create_dir_all(sub).unwrap();
        }
        for sub in ["state", "mother/jobs", "mother/events", "prs", "contents"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        fs::write(
            prds.join("demo.md"),
            "---\nnode_id: demo\ntitle: Probe plan\ngrain: goal\nstatus: ready\n\
             parent_id: null\ncreated: 2026-12-01\nupdated: 2026-12-02\n---\n# Demo\n",
        )
        .unwrap();
        let mut hub = Hub::default();
        for t in tasks {
            let id = format!("demo.{}", t.name);
            let prs: Vec<String> = t.prs.iter().map(|n| url(*n)).collect();
            fs::write(
                nodes.join(format!("{id}.md")),
                format!(
                    "---\nnode_id: {id}\ntitle: Probe task {name}\ngrain: task\n\
                     status: ready\nparent_id: demo\nprs: {prs}\napproach:\n  \
                     summary: Do the probe work.\n  commits_to: []\n  \
                     touches: [\"src/{name}.rs\"]\n  interfaces:\n    creates: {creates}\n    \
                     changes: []\n    uses: []\n  constraints_read: []\n  \
                     committed_at: 2026-12-05\ndone_when: The probe answers.\n\
                     created: 2026-12-03\nupdated: 2026-12-05\n---\n# {id}\n",
                    name = t.name,
                    prs = json!(prs),
                    creates = json!(t.creates),
                ),
            )
            .unwrap();
            for &n in &t.prs {
                hub.prs.insert(
                    n,
                    FakePr {
                        head: sha(n, 0),
                        merged_at: None,
                        body: None,
                        files: vec![adds_nothing()],
                        refuse: None,
                        failing_page: None,
                        changed_files: None,
                    },
                );
            }
        }
        let linked: Vec<u64> = hub.prs.keys().copied().collect();
        let hub = Arc::new(Mutex::new(hub));
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(Responder(Arc::clone(&hub)))
            .mount(&server)
            .await;
        let clock = Arc::new(TestClock(Mutex::new(base_time())));
        let port = Arc::new(Port::default());
        let states: Vec<(u64, &str)> = linked.iter().map(|n| (*n, "open")).collect();
        write_states(&dir, &states);
        let api = api_factory(&server);
        let host = open_host(&dir, &clock, &port, Some(api), Availability::Available);
        Rig {
            dir,
            clock,
            server,
            hub,
            port,
            host,
            live: vec![],
        }
    }

    fn api(&self) -> ApiFactory {
        api_factory(&self.server)
    }

    fn contents_dir(&self) -> PathBuf {
        self.dir.path().join("contents")
    }

    /// A new daemon over the same directories.
    fn restart(&mut self) {
        let api = self.api();
        self.restart_with(Some(api), Availability::Available);
    }

    fn restart_with(&mut self, api: Option<ApiFactory>, availability: Availability) {
        self.host = open_host(&self.dir, &self.clock, &self.port, api, availability);
    }

    /// Rewrites the PR-state cache; takes effect at the next `restart`.
    fn cache_states(&self, states: &[(u64, &str)]) {
        write_states(&self.dir, states);
    }

    fn pr(&self, n: u64, change: impl FnOnce(&mut FakePr)) {
        change(
            self.hub
                .lock()
                .unwrap()
                .prs
                .get_mut(&n)
                .expect("a linked PR"),
        );
    }

    fn files(&self, n: u64, files: Vec<Value>) {
        self.pr(n, |p| p.files = files);
    }

    fn body(&self, n: u64, body: &str) {
        self.pr(n, |p| p.body = Some(body.to_owned()));
    }

    /// PR `n` was pushed to: a new head.
    fn push(&self, n: u64) {
        self.pr(n, |p| p.head = sha(n, 1));
    }

    fn head(&self, n: u64) -> String {
        self.hub.lock().unwrap().prs[&n].head.clone()
    }

    /// A succeeded job of `demo.<task>` that opened PR `n`.
    fn job(&mut self, task: &str, n: u64, origin: Origin) {
        self.job_with_plan(task, n, origin, "Do the work.");
    }

    fn job_with_plan(&mut self, task: &str, n: u64, origin: Origin, plan: &str) {
        let id = format!("job-{n}");
        let mut record = json!({
            "id": id, "title": "A job", "repo": "widgets", "state": "succeeded",
            "created_at": "2026-12-23T09:00:00Z", "started_at": null,
            "finished_at": null, "plan_path": format!("/tmp/plans/{id}.md"),
            "pr_url": url(n),
        });
        let mother = self.dir.path().join("mother");
        fs::write(mother.join(format!("jobs/{id}.json")), record.to_string()).unwrap();
        fs::write(
            mother.join(format!("events/{id}-plan.md")),
            format!("# A job\n\nNode: demo.{task}\n\n{plan}\n"),
        )
        .unwrap();
        if let Origin::ClaimedOnly(tag) = origin {
            record["origin"] = json!({ "focus": tag, "session": "s-1" });
        }
        let mut job: MotherJob = serde_json::from_value(record).expect("a MotherJob");
        let annotated = |kind, tag: &str, notify| {
            Some(JobAnnotation {
                origin: OriginView {
                    kind,
                    focus_tag: Some(tag.to_owned()),
                    ..Default::default()
                },
                notify,
                ..Default::default()
            })
        };
        job.nostromo = match origin {
            Origin::Focus(tag) => annotated(OriginKind::Focus, tag, None),
            Origin::FocusNotifyOff(tag) => {
                annotated(OriginKind::Focus, tag, Some(NotifyLevel::Off))
            }
            Origin::Unverified(tag) => annotated(OriginKind::Unverified, tag, None),
            Origin::ClaimedOnly(_) => None,
        };
        self.live.push(job);
    }

    async fn run(&self) {
        refresh(&self.host, &self.live).await;
    }

    fn joins_of(&self, n: u64) -> Option<Joins> {
        self.host.joins_of(&url(n), &self.head(n))
    }

    fn names(&self, n: u64) -> PrNamesFact {
        self.host.sources(&self.live).pr_names(&url(n))
    }

    fn loose_ends(&self, n: u64) -> LooseEndsFact {
        self.host.sources(&self.live).loose_ends(&url(n))
    }

    fn read(&self, tool: &str, args: Value) -> Value {
        ops::call(
            &self.host.engine,
            &self.host.sources(&self.live),
            tool,
            &args,
            OpContext {
                by: "test",
                now: self.clock.now(),
            },
        )
        .unwrap_or_else(|e| panic!("{tool}: {e:?}"))
    }

    fn lambert_joins(&self) -> Value {
        self.read("lambert.joins", json!({"node_id": "demo"}))
    }

    /// The path of every request GitHub has seen, in order.
    async fn requests(&self) -> Vec<String> {
        self.server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .map(|r| r.url.path().to_owned())
            .collect()
    }

    /// How many pages of changed files were asked for.
    async fn file_pages_asked(&self) -> usize {
        self.requests()
            .await
            .iter()
            .filter(|p| p.ends_with("/files"))
            .count()
    }

    /// The PR numbers whose pull request (not file list) was asked for.
    async fn pulls_asked(&self) -> Vec<u64> {
        self.requests()
            .await
            .iter()
            .filter_map(|p| p.strip_prefix("/repos/acme/widgets/pulls/"))
            .filter_map(|rest| rest.parse().ok())
            .collect()
    }
}

fn api_factory(server: &MockServer) -> ApiFactory {
    let uri = server.uri();
    Arc::new(move || {
        Some(Api::new(
            reqwest::Client::new(),
            "ghp_test".into(),
            uri.clone(),
        ))
    })
}

fn open_host(
    dir: &TempDir,
    clock: &Arc<TestClock>,
    port: &Arc<Port>,
    api: Option<ApiFactory>,
    availability: Availability,
) -> Arc<LambertHost> {
    let clock: Arc<TestClock> = Arc::clone(clock);
    let engine = Engine::open(EngineConfig {
        root: dir.path().join("root"),
        state_dir: dir.path().join("state"),
        clock,
        settings: LambertSettings::default(),
    })
    .expect("the engine opens");
    let port: Arc<Port> = Arc::clone(port);
    Arc::new(
        LambertHost::new(
            engine,
            availability,
            JobHistory::new(dir.path().join("mother")),
            FingerprintCache::default(),
            None,
            PrStateCache::open(dir.path().join("prs")),
            api,
            Arc::new(|| None),
        )
        .with_pr_contents(PrContents::open(dir.path().join("contents")))
        .with_join_notices(port),
    )
}

/// The PR-state cache holding each PR as `open`, `merged` (on the default
/// branch, an hour after the test starts) or `closed`.
fn write_states(dir: &TempDir, states: &[(u64, &str)]) {
    let mut all = Map::new();
    for (n, status) in states {
        let mut entry = json!({
            "url": url(*n), "number": n, "repo": "acme/widgets",
            "title": format!("Cached title {n}"), "status": status,
            "merged_at": null, "updated_at": null, "fetched_at": base_time().to_rfc3339(),
        });
        if *status == "merged" {
            entry["merged_at"] = json!("2026-12-24T10:00:00Z");
            entry["landed"] = json!("yes");
        }
        all.insert(url(*n), entry);
    }
    fs::write(
        dir.path().join("prs/pr-states.json"),
        Value::Object(all).to_string(),
    )
    .unwrap();
}

/// PR 1 (task `ledger`, session `alpha`) and PR 2 (task `store`, session
/// `beta`) both add a type `Ledger`: one warning.
async fn clash() -> Rig {
    let mut rig = Rig::new(&[task("ledger", &[1]), task("store", &[2]), task("idle", &[])]).await;
    rig.files(1, vec![adds_type("ledger", "Ledger")]);
    rig.files(2, vec![adds_type("store", "Ledger")]);
    rig.job("ledger", 1, Origin::Focus("alpha"));
    rig.job("store", 2, Origin::Focus("beta"));
    rig
}

/// PR 1 adds `Ledger` and `Journal`; PR 2 adds `Ledger`, PR 3 `Journal`.
async fn two_clashes() -> Rig {
    let rig = Rig::new(&[
        task("ledger", &[1]),
        task("store", &[2]),
        task("journal", &[3]),
    ])
    .await;
    rig.files(
        1,
        vec![
            adds_type("ledger", "Ledger"),
            adds_type("ledger_log", "Journal"),
        ],
    );
    rig.files(2, vec![adds_type("store", "Ledger")]);
    rig.files(3, vec![adds_type("journal", "Journal")]);
    rig
}

/// One open PR, 1, that adds one type nobody else has.
async fn alone() -> Rig {
    let rig = Rig::new(&[task("ledger", &[1]), task("idle", &[])]).await;
    rig.files(1, vec![adds_type("ledger", "Ledger")]);
    rig
}

#[track_caller]
fn assert_not_checked(rig: &Rig, n: u64) -> String {
    assert_eq!(rig.joins_of(n), Some(Joins::NotChecked));
    match rig.names(n) {
        PrNamesFact::NotChecked { why } => {
            assert!(!why.trim().is_empty(), "it says why");
            why
        }
        other => panic!("PR {n} reads as checked: {other:?}"),
    }
}

/// `lambert.joins` counts the PR as not checked.
#[track_caller]
fn assert_counted_unchecked(rig: &Rig) {
    let report = rig.lambert_joins();
    assert_eq!(report["counts"]["prs_not_checked"], 1, "{report}");
}

#[track_caller]
fn checked_head(fact: &PrNamesFact) -> &str {
    match fact {
        PrNamesFact::Checked { head, .. } => head,
        other => panic!("not checked: {other:?}"),
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-1  one run: the warning is listed and the sessions are told
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_warning_about_newly_opened_prs_is_listed_by_lambert_joins_after_one_run() {
    let rig = clash().await;

    rig.run().await;

    let report = rig.lambert_joins();
    let warnings = report["pr_warnings"].as_array().expect("a list");
    assert_eq!(warnings.len(), 1, "{report}");
    assert_eq!(warnings[0]["names"][0]["name"], "Ledger", "{report}");
    assert_eq!(report["counts"]["prs_not_checked"], 0, "{report}");
}

#[tokio::test]
async fn the_session_that_queued_the_job_gets_one_message_naming_its_pr_and_how_to_look() {
    let mut rig = clash().await;
    rig.body(1, &format!("Adds the ledger. {BODY_MARKER}"));
    rig.live[0].title = "Secret job title".to_owned();

    rig.run().await;

    let sent = rig.port.message_to("alpha");
    assert!(
        sent.key
            .starts_with(&format!("{LAMBERT_JOINS_KEY_PREFIX}alpha#")),
        "{}",
        sent.key
    );
    let text = sent.fresh;
    assert_eq!(
        text.lines().next(),
        Some("<nostromo-lambert-joins count=\"1\"/>"),
        "{text}"
    );
    let lines: Vec<&str> = text.lines().filter(|l| l.contains("PR #1")).collect();
    assert_eq!(lines.len(), 1, "one line for the one warning:\n{text}");
    assert!(lines[0].contains("both have `Ledger`"), "{text}");
    assert!(
        lines[0].contains("lambert.joins { node_id: \"demo\" }"),
        "{text}"
    );
    assert!(text.to_lowercase().contains("warning"), "{text}");
    assert!(text.to_lowercase().contains("does not block"), "{text}");
    for secret in [BODY_MARKER, "Cached title", "Secret job title"] {
        assert!(!text.contains(secret), "{secret:?} in:\n{text}");
    }
}

#[tokio::test]
async fn two_sessions_sharing_a_warning_are_each_told_once() {
    let rig = clash().await;

    rig.run().await;

    assert_eq!(rig.port.told(), ["alpha", "beta"]);
    assert!(rig.port.message_to("beta").fresh.contains("PR #2"));
}

#[tokio::test]
async fn one_session_with_both_prs_of_a_warning_gets_it_once() {
    let mut rig = clash().await;
    rig.live.clear();
    rig.job("ledger", 1, Origin::Focus("alpha"));
    rig.job("store", 2, Origin::Focus("alpha"));

    rig.run().await;

    let sent = rig.port.message_to("alpha");
    assert!(sent.fresh.contains("count=\"1\""), "{}", sent.fresh);
}

#[tokio::test]
async fn all_new_warnings_for_a_session_go_in_one_message() {
    let mut rig = two_clashes().await;
    rig.job("ledger", 1, Origin::Focus("alpha"));

    rig.run().await;

    let text = rig.port.message_to("alpha").fresh;
    assert!(
        text.starts_with("<nostromo-lambert-joins count=\"2\"/>"),
        "{text}"
    );
    assert!(
        text.contains("`Ledger`") && text.contains("`Journal`"),
        "{text}"
    );
}

#[tokio::test]
async fn a_message_still_waiting_is_replaced_by_one_that_says_every_warning() {
    let mut rig = two_clashes().await;
    rig.files(3, vec![adds_nothing()]);
    rig.job("ledger", 1, Origin::Focus("alpha"));
    rig.port
        .answers
        .lock()
        .unwrap()
        .extend([NoticeDelivery::Queued, NoticeDelivery::Replaced]);
    rig.run().await;

    rig.files(3, vec![adds_type("journal", "Journal")]);
    rig.push(3);
    rig.run().await;

    let sent = rig.port.sent();
    assert_eq!(sent.len(), 2, "{sent:#?}");
    let second = &sent[1];
    assert!(second.fresh.contains("`Journal`"), "{}", second.fresh);
    assert!(!second.fresh.contains("`Ledger`"), "{}", second.fresh);
    assert!(
        second.merged.contains("`Ledger`") && second.merged.contains("`Journal`"),
        "{}",
        second.merged
    );
}

#[tokio::test]
async fn a_job_whose_origin_the_daemon_does_not_vouch_for_is_told_nothing() {
    for origin in [Origin::ClaimedOnly("alpha"), Origin::Unverified("alpha")] {
        let mut rig = clash().await;
        rig.live.clear();
        rig.job("ledger", 1, origin);

        rig.run().await;

        assert_eq!(rig.joins_of(1), Some(Joins::Warnings(1)), "there is one");
        assert_eq!(rig.port.attempts(), 0);
    }
}

#[tokio::test]
async fn a_job_with_notify_off_is_told_nothing() {
    let mut rig = clash().await;
    rig.live.clear();
    rig.job("ledger", 1, Origin::FocusNotifyOff("alpha"));

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::Warnings(1)), "there is one");
    assert_eq!(rig.port.attempts(), 0);
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-2  once, and retried until it is delivered
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_warning_is_not_sent_again_by_later_runs_or_after_a_restart() {
    let mut rig = clash().await;
    rig.run().await;
    rig.run().await;
    rig.restart();
    rig.run().await;

    assert_eq!(rig.port.told(), ["alpha", "beta"]);
    assert_eq!(rig.port.attempts(), 2);
}

#[tokio::test]
async fn a_failed_delivery_is_retried_on_a_later_run_and_then_not_again() {
    let mut rig = clash().await;
    rig.port.failing.store(true, Ordering::SeqCst);
    rig.run().await;
    assert!(rig.port.sent().is_empty());

    rig.port.failing.store(false, Ordering::SeqCst);
    rig.restart();
    rig.run().await;
    rig.run().await;

    assert_eq!(rig.port.told(), ["alpha", "beta"]);
}

#[tokio::test]
async fn a_delivery_that_keeps_failing_is_given_up_after_a_day() {
    let rig = clash().await;
    rig.port.failing.store(true, Ordering::SeqCst);
    rig.run().await;
    let first = rig.port.attempts();

    *rig.clock.0.lock().unwrap() += chrono::Duration::hours(23);
    rig.run().await;
    assert!(rig.port.attempts() > first, "still tried at 23 h");

    *rig.clock.0.lock().unwrap() += chrono::Duration::hours(2);
    rig.port.failing.store(false, Ordering::SeqCst);
    rig.run().await;

    assert!(rig.port.sent().is_empty(), "{:#?}", rig.port.sent());
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-10  merged pull requests get no message
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_first_run_over_merged_prs_lists_their_warnings_and_sends_nothing() {
    let mut rig = clash().await;
    rig.cache_states(&[(1, "merged"), (2, "merged")]);
    for n in [1, 2] {
        rig.pr(n, |p| p.merged_at = Some("2026-12-24T10:00:00Z".to_owned()));
    }
    rig.restart();

    rig.run().await;

    let report = rig.lambert_joins();
    assert_eq!(
        report["pr_warnings"].as_array().map(Vec::len),
        Some(1),
        "{report}"
    );
    assert_eq!(rig.port.attempts(), 0);
}

#[tokio::test]
async fn only_the_session_of_the_still_open_pr_is_told() {
    let mut rig = clash().await;
    rig.cache_states(&[(1, "open"), (2, "merged")]);
    rig.pr(2, |p| p.merged_at = Some("2026-12-24T10:00:00Z".to_owned()));
    rig.restart();

    rig.run().await;

    assert_eq!(rig.port.told(), ["alpha"]);
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-3  what was not checked is never clean
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_pr_whose_first_read_fails_or_is_limited_is_not_checked() {
    for refusal in [
        Refusal::ServerError,
        Refusal::TooManyRequests,
        Refusal::AllowanceSpent,
    ] {
        let rig = alone().await;
        rig.pr(1, |p| p.refuse = Some(refusal));

        rig.run().await;

        assert_not_checked(&rig, 1);
        assert_counted_unchecked(&rig);
    }
}

#[tokio::test]
async fn a_pr_with_one_page_of_files_missing_is_not_checked_at_all() {
    let rig = alone().await;
    let mut files = vec![adds_type("ledger", "Ledger")];
    files.extend((0..149).map(|i| adds(&format!("docs/{i}.md"), "prose")));
    rig.pr(1, |p| {
        p.files = files;
        p.failing_page = Some(2);
    });

    rig.run().await;

    assert_not_checked(&rig, 1);
    assert_counted_unchecked(&rig);
}

#[tokio::test]
async fn names_on_a_later_page_of_files_are_read() {
    let rig = clash().await;
    let mut files: Vec<Value> = (0..149)
        .map(|i| adds(&format!("docs/{i}.md"), "prose"))
        .collect();
    files.push(adds_type("ledger", "Ledger"));
    rig.files(1, files);

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::Warnings(1)));
}

#[tokio::test]
async fn a_pr_with_more_files_than_ten_pages_is_not_checked() {
    let rig = alone().await;
    rig.files(
        1,
        (0..1200)
            .map(|i| adds(&format!("docs/{i}.md"), "prose"))
            .collect(),
    );
    // A stale count, under the limit: only reading the list finds there is more.
    rig.pr(1, |p| p.changed_files = Some(900));

    rig.run().await;

    let why = assert_not_checked(&rig, 1);
    assert!(why.contains("too many changed files"), "{why}");
    assert_eq!(rig.file_pages_asked().await, 10);
}

#[tokio::test]
async fn a_pr_that_says_it_changed_over_a_thousand_files_is_not_checked_without_listing_them() {
    let rig = alone().await;
    rig.pr(1, |p| p.changed_files = Some(1001));

    rig.run().await;

    let why = assert_not_checked(&rig, 1);
    assert!(why.contains("too many changed files"), "{why}");
    assert_eq!(rig.file_pages_asked().await, 0);
}

#[tokio::test]
async fn a_pr_whose_file_list_is_shorter_than_it_says_it_changed_is_not_checked() {
    let rig = alone().await;
    rig.pr(1, |p| {
        p.files = vec![adds_type("ledger", "Ledger"), adds_nothing()];
        p.changed_files = Some(3);
    });

    rig.run().await;

    assert_not_checked(&rig, 1);
    assert_counted_unchecked(&rig);
}

#[tokio::test]
async fn a_renamed_file_that_also_changed_but_has_no_patch_is_not_read_as_clean() {
    let rig = alone().await;
    rig.files(
        1,
        vec![renames_without_patch("src/ledger.rs", "src/book.rs", 4000)],
    );

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::NotChecked));
    assert_counted_unchecked(&rig);
}

#[tokio::test]
async fn a_pure_rename_is_clean() {
    let rig = alone().await;
    rig.files(
        1,
        vec![renames_without_patch("src/ledger.rs", "src/book.rs", 0)],
    );

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::Clean));
    assert_eq!(rig.lambert_joins()["counts"]["prs_not_checked"], 0);
}

#[tokio::test]
async fn with_no_github_token_every_pr_is_not_checked() {
    let no_token: [Option<ApiFactory>; 2] = [None, Some(Arc::new(|| None))];
    for api in no_token {
        let mut rig = alone().await;
        rig.restart_with(api, Availability::Available);

        rig.run().await;

        assert_not_checked(&rig, 1);
        assert_counted_unchecked(&rig);
        assert!(rig.requests().await.is_empty());
    }
}

#[tokio::test]
async fn a_head_that_is_not_a_commit_id_fails_the_pr() {
    let rig = alone().await;
    rig.pr(1, |p| p.head = "main; rm -rf".to_owned());

    rig.run().await;

    assert_not_checked(&rig, 1);
}

#[tokio::test]
async fn a_pr_that_was_clean_and_moved_but_cannot_be_read_is_not_checked() {
    let mut rig = alone().await;
    rig.run().await;
    assert_eq!(rig.joins_of(1), Some(Joins::Clean));

    rig.push(1);
    rig.pr(1, |p| p.failing_page = Some(1));
    rig.run().await;

    assert_not_checked(&rig, 1);
    rig.restart();
    assert!(
        matches!(rig.names(1), PrNamesFact::NotChecked { .. }),
        "nor after a restart: {:?}",
        rig.names(1)
    );
}

#[tokio::test]
async fn when_the_pr_cannot_be_read_the_answer_for_its_old_head_is_kept() {
    let rig = alone().await;
    rig.run().await;

    rig.pr(1, |p| p.refuse = Some(Refusal::ServerError));
    rig.run().await;

    assert_eq!(checked_head(&rig.names(1)), sha(1, 0));
    assert_eq!(rig.joins_of(1), Some(Joins::Clean));
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-4  what the daemon answers for a pull request and a head
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn before_the_tree_has_been_read_every_pr_is_not_checked() {
    let rig = alone().await;

    assert_eq!(rig.joins_of(1), Some(Joins::NotChecked));
}

#[tokio::test]
async fn a_host_that_does_not_serve_the_tree_has_no_joins_answer() {
    let mut rig = alone().await;
    rig.restart_with(
        None,
        Availability::NotOnThisHost {
            detail: "elsewhere".to_owned(),
        },
    );

    assert_eq!(rig.joins_of(1), None);
}

#[tokio::test]
async fn a_checked_pr_is_clean_for_its_head_only_and_an_unlinked_pr_has_no_answer() {
    let rig = alone().await;

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::Clean));
    assert_eq!(
        rig.host.joins_of(&url(1), &sha(1, 7)),
        Some(Joins::NotChecked)
    );
    assert_eq!(rig.host.joins_of(&url(999), &sha(999, 0)), None);
}

#[tokio::test]
async fn warnings_are_counted() {
    let rig = two_clashes().await;

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::Warnings(2)));
    assert_eq!(rig.joins_of(2), Some(Joins::Warnings(1)));
}

#[tokio::test]
async fn an_open_join_on_the_prs_task_is_counted_though_its_names_are_clean() {
    let rig = Rig::new(&[
        task("ledger", &[1]).creates(&["Shared"]),
        task("store", &[]).creates(&["Shared"]),
    ])
    .await;
    rig.files(1, vec![adds_type("ledger", "Shared")]);

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::Warnings(1)));
}

#[tokio::test]
async fn warnings_and_open_joins_are_counted_together() {
    let rig = Rig::new(&[
        task("ledger", &[1]).creates(&["Shared"]),
        task("store", &[]).creates(&["Shared"]),
        task("journal", &[]).creates(&["Journal"]),
    ])
    .await;
    rig.files(
        1,
        vec![
            adds_type("ledger", "Shared"),
            adds_type("ledger_log", "Journal"),
        ],
    );

    rig.run().await;

    assert_eq!(rig.joins_of(1), Some(Joins::Warnings(2)));
}

#[tokio::test]
async fn the_sync_tick_fills_the_answers_from_the_cache_without_github() {
    let mut rig = alone().await;
    rig.run().await;
    rig.restart_with(None, Availability::Available);
    assert_eq!(rig.joins_of(1), Some(Joins::NotChecked), "not read yet");

    tokio::time::pause();
    let (_tx, rx) = watch::channel(rig.live.clone());
    start(Arc::clone(&rig.host), rx);
    // The start-up warm-up answers first, once; only a tick can answer later.
    eventually("the warm-up answers", || async {
        rig.joins_of(1) == Some(Joins::Clean)
    })
    .await;
    settle().await;

    rig.push(1);
    let read = NewRead {
        head: sha(1, 1),
        names: PrNames::default(),
        left: Report::NoReport,
        merged: false,
    };
    rig.host.contents.store(&url(1), read, rig.clock.now());
    assert_eq!(rig.joins_of(1), Some(Joins::NotChecked), "no tick yet");

    tokio::time::advance(Duration::from_secs(61)).await;

    eventually("the tick answers for the new head", || async {
        rig.joins_of(1) == Some(Joins::Clean)
    })
    .await;
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-6  what a pull request left for another task
// ═════════════════════════════════════════════════════════════════════════════

fn block(entries: &str) -> String {
    format!("Adds the ledger.\n\n```left-for-another-task\n{entries}\n```\n")
}

/// PR 1 of the only task is read while open, then merges onto main.
async fn merged_after_being_read(body: &str, plan: &str) -> Rig {
    let mut rig = Rig::new(&[task("ledger", &[1])]).await;
    rig.job_with_plan("ledger", 1, Origin::Focus("alpha"), plan);
    rig.body(1, body);
    rig.run().await;
    rig.cache_states(&[(1, "merged")]);
    rig.restart_with(None, Availability::Available);
    rig
}

#[track_caller]
fn status(rig: &Rig, node: &str) -> Value {
    rig.read("lambert.get", json!({ "node_id": node }))["status"].clone()
}

#[tokio::test]
async fn an_open_entry_in_a_pr_body_keeps_the_goal_from_being_done() {
    let entry = r#"[{"missing": "No retry yet", "until_then": "The button does nothing"}]"#;

    let rig = merged_after_being_read(&block(entry), "Do the work.").await;

    assert_eq!(status(&rig, "demo.ledger"), "done");
    assert_ne!(status(&rig, "demo"), "done");
}

#[tokio::test]
async fn an_empty_list_in_a_pr_body_lets_the_goal_be_done() {
    let rig = merged_after_being_read(&block("[]"), ASKED_MARKER).await;

    assert_eq!(status(&rig, "demo.ledger"), "done");
    assert_eq!(status(&rig, "demo"), "done");
}

#[tokio::test]
async fn a_plan_that_asked_for_the_list_shows_no_report_for_a_pr_with_no_block() {
    let rig = merged_after_being_read("Adds the ledger.", ASKED_MARKER).await;

    let report = rig.lambert_joins();

    assert_eq!(report["counts"]["loose_ends"]["no_report"], 1, "{report}");
    assert_eq!(report["loose_ends"][0]["state"], "no_report", "{report}");
    assert_ne!(status(&rig, "demo"), "done");
}

#[tokio::test]
async fn an_edited_body_is_picked_up_at_the_same_head_without_reading_the_files() {
    let rig = alone().await;
    rig.run().await;
    assert_eq!(rig.loose_ends(1), LooseEndsFact::Fetched(Report::NoReport));
    let before = rig.requests().await.len();

    rig.body(1, &block("[]"));
    rig.run().await;

    assert_eq!(
        rig.loose_ends(1),
        LooseEndsFact::Fetched(Report::Listed(vec![]))
    );
    assert_eq!(rig.requests().await.len(), before + 1);
}

/// A body that lists one thing left: `missing`.
fn leaves(missing: &str) -> String {
    block(&format!(
        r#"[{{"missing": "{missing}", "until_then": "The button does nothing"}}]"#
    ))
}

/// The answer for a body that [`leaves`] `missing`.
fn left(missing: &str) -> LooseEndsFact {
    LooseEndsFact::Fetched(Report::Listed(vec![LooseEnd {
        missing: missing.to_owned(),
        name: None,
        task: None,
        until_then: "The button does nothing".to_owned(),
    }]))
}

#[track_caller]
fn assert_names_not_checked(rig: &Rig, n: u64) {
    assert!(
        matches!(rig.names(n), PrNamesFact::NotChecked { .. }),
        "{:?}",
        rig.names(n)
    );
}

#[tokio::test]
async fn the_list_in_a_body_is_kept_when_the_file_list_fails_on_the_first_read() {
    let mut rig = alone().await;
    rig.body(1, &leaves("No retry yet"));
    rig.pr(1, |p| p.failing_page = Some(1));

    rig.run().await;

    assert_eq!(rig.loose_ends(1), left("No retry yet"));
    assert_names_not_checked(&rig, 1);
    rig.restart();
    assert_eq!(rig.loose_ends(1), left("No retry yet"), "after a restart");
    assert_names_not_checked(&rig, 1);
    rig.pr(1, |p| p.refuse = Some(Refusal::ServerError));
    rig.run().await;
    assert_eq!(
        rig.loose_ends(1),
        left("No retry yet"),
        "after a failed run"
    );
}

#[tokio::test]
async fn the_list_of_a_merged_pr_with_too_many_files_is_kept_though_it_is_never_read_again() {
    let mut rig = alone().await;
    rig.cache_states(&[(1, "merged")]);
    rig.body(1, &leaves("No retry yet"));
    rig.pr(1, |p| {
        p.merged_at = Some("2026-12-24T10:00:00Z".to_owned());
        p.files = (0..1200)
            .map(|i| adds(&format!("docs/{i}.md"), "prose"))
            .collect();
    });
    rig.restart();
    *rig.clock.0.lock().unwrap() += chrono::Duration::hours(2);

    rig.run().await;
    let first = rig.requests().await.len();

    assert_eq!(rig.loose_ends(1), left("No retry yet"));
    assert_names_not_checked(&rig, 1);
    rig.restart();
    rig.run().await;
    assert_eq!(rig.requests().await.len(), first, "never read again");
    assert_eq!(rig.loose_ends(1), left("No retry yet"), "after reopening");
    assert_names_not_checked(&rig, 1);
}

#[tokio::test]
async fn an_edited_body_is_picked_up_on_an_open_pr_with_too_many_files() {
    let rig = alone().await;
    rig.body(1, &leaves("No retry yet"));
    rig.files(
        1,
        (0..1200)
            .map(|i| adds(&format!("docs/{i}.md"), "prose"))
            .collect(),
    );
    rig.run().await;

    rig.body(1, &leaves("No undo yet"));
    rig.run().await;

    assert_eq!(rig.loose_ends(1), left("No undo yet"));
    assert_names_not_checked(&rig, 1);
}

#[tokio::test]
async fn a_new_head_whose_files_fail_answers_the_list_its_body_has_now() {
    let mut rig = alone().await;
    rig.body(1, &leaves("No retry yet"));
    rig.run().await;

    rig.push(1);
    rig.body(1, &leaves("No undo yet"));
    rig.pr(1, |p| p.failing_page = Some(1));
    rig.run().await;

    assert_eq!(rig.loose_ends(1), left("No undo yet"));
    assert_names_not_checked(&rig, 1);
    rig.restart();
    assert_eq!(rig.loose_ends(1), left("No undo yet"), "after a restart");
    rig.pr(1, |p| p.refuse = Some(Refusal::ServerError));
    rig.run().await;
    assert_eq!(rig.loose_ends(1), left("No undo yet"), "after a failed run");
}

#[tokio::test]
async fn a_new_head_whose_files_fail_does_not_keep_a_list_its_body_has_emptied() {
    let rig = alone().await;
    rig.body(1, &leaves("No retry yet"));
    rig.run().await;

    rig.push(1);
    rig.body(1, &block("[]"));
    rig.pr(1, |p| p.failing_page = Some(1));
    rig.run().await;

    assert_eq!(
        rig.loose_ends(1),
        LooseEndsFact::Fetched(Report::Listed(vec![]))
    );
    assert_names_not_checked(&rig, 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-7  what is asked of GitHub, and when
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_open_pr_that_has_not_moved_costs_exactly_one_request_a_run() {
    let mut rig = alone().await;
    rig.run().await;
    let first = rig.requests().await.len();

    rig.restart();
    rig.run().await;

    let requests = rig.requests().await;
    assert_eq!(
        requests[first..],
        ["/repos/acme/widgets/pulls/1".to_owned()]
    );
}

#[tokio::test]
async fn a_merged_pr_is_read_once_and_never_again() {
    let mut rig = alone().await;
    rig.cache_states(&[(1, "merged")]);
    rig.pr(1, |p| p.merged_at = Some("2026-12-24T10:00:00Z".to_owned()));
    rig.restart();
    *rig.clock.0.lock().unwrap() += chrono::Duration::hours(2);

    rig.run().await;
    let first = rig.requests().await.len();
    assert!(first > 0, "read once");
    assert_eq!(checked_head(&rig.names(1)), sha(1, 0));

    rig.run().await;
    rig.restart();
    rig.run().await;

    assert_eq!(rig.requests().await.len(), first);
}

#[tokio::test]
async fn a_pr_that_merged_after_it_was_read_is_read_once_more() {
    let mut rig = alone().await;
    rig.run().await;

    rig.cache_states(&[(1, "merged")]);
    rig.pr(1, |p| p.merged_at = Some("2026-12-24T10:00:00Z".to_owned()));
    rig.restart();
    *rig.clock.0.lock().unwrap() += chrono::Duration::hours(2);
    let before = rig.pulls_asked().await.len();
    rig.run().await;
    rig.run().await;

    assert_eq!(rig.pulls_asked().await.len(), before + 1);
}

#[tokio::test]
async fn a_closed_pr_is_not_read() {
    let mut rig = alone().await;
    rig.cache_states(&[(1, "closed")]);
    rig.restart();

    rig.run().await;

    assert!(rig.requests().await.is_empty());
}

fn numbers(range: std::ops::RangeInclusive<u64>) -> Vec<u64> {
    range.collect()
}

#[tokio::test]
async fn a_run_reads_at_most_thirty_prs_and_the_next_carries_on() {
    let rig = Rig::new(&[task("ledger", &numbers(1..=35))]).await;

    rig.run().await;
    assert_eq!(rig.pulls_asked().await.len(), 30);
    rig.run().await;

    let read: BTreeSet<u64> = rig.pulls_asked().await.into_iter().collect();
    assert_eq!(read.len(), 35, "{read:?}");
}

#[tokio::test]
async fn open_prs_are_read_before_merged_ones() {
    let linked: Vec<u64> = (1..=30).chain(101..=105).collect();
    let mut rig = Rig::new(&[task("ledger", &linked), task("idle", &[])]).await;
    let states: Vec<(u64, &str)> = linked
        .iter()
        .map(|&n| (n, if n > 100 { "open" } else { "merged" }))
        .collect();
    rig.cache_states(&states);
    rig.restart();

    rig.run().await;

    let read = rig.pulls_asked().await;
    assert_eq!(read.len(), 30, "{read:?}");
    for n in 101..=105 {
        assert!(
            read.contains(&n),
            "open PR {n} waits behind merged: {read:?}"
        );
    }
}

#[tokio::test]
async fn a_run_stops_at_the_first_rate_limit() {
    for refusal in [Refusal::TooManyRequests, Refusal::AllowanceSpent] {
        let rig = Rig::new(&[task("ledger", &numbers(1..=5))]).await;
        for n in 1..=5 {
            rig.pr(n, |p| p.refuse = Some(refusal));
        }

        rig.run().await;

        assert_eq!(rig.requests().await.len(), 1);
    }
}

#[tokio::test]
async fn a_run_stops_at_the_second_failure_in_a_row() {
    let rig = Rig::new(&[task("ledger", &numbers(1..=5))]).await;
    for n in 1..=5 {
        rig.pr(n, |p| p.refuse = Some(Refusal::ServerError));
    }

    rig.run().await;

    assert_eq!(rig.requests().await.len(), 2);
}

#[tokio::test]
async fn one_failure_alone_does_not_stop_a_run() {
    let rig = Rig::new(&[task("ledger", &numbers(1..=5))]).await;
    rig.hub.lock().unwrap().fail_first = 1;

    rig.run().await;

    assert_eq!(rig.pulls_asked().await.len(), 5);
}

#[tokio::test]
async fn a_run_stops_at_the_second_unauthorized_reply_in_a_row() {
    let rig = Rig::new(&[task("ledger", &numbers(1..=5))]).await;
    for n in 1..=5 {
        rig.pr(n, |p| p.refuse = Some(Refusal::Unauthorized));
    }

    rig.run().await;

    assert_eq!(rig.requests().await.len(), 2);
}

#[tokio::test]
async fn a_run_stops_at_the_second_file_list_in_a_row_that_gets_a_server_error() {
    let rig = Rig::new(&[task("ledger", &numbers(1..=5))]).await;
    for n in 1..=5 {
        rig.pr(n, |p| p.failing_page = Some(1));
    }

    rig.run().await;

    assert_eq!(rig.pulls_asked().await.len(), 2);
}

/// Open PRs 1 and 2 are each `broken` in a way that is theirs alone, and PR 3
/// is merged. Open ones are read first, so a run that stopped at those two
/// would never reach PR 3, this time or any other.
async fn assert_merged_pr_is_read_past_two_open_ones(broken: impl Fn(&mut FakePr)) {
    let mut rig = Rig::new(&[task("ledger", &numbers(1..=3))]).await;
    rig.cache_states(&[(1, "open"), (2, "open"), (3, "merged")]);
    rig.pr(1, &broken);
    rig.pr(2, &broken);
    rig.pr(3, |p| p.merged_at = Some("2026-12-24T10:00:00Z".to_owned()));
    rig.restart();
    *rig.clock.0.lock().unwrap() += chrono::Duration::hours(2);

    rig.run().await;

    let asked = rig.pulls_asked().await;
    assert!(asked.contains(&3), "PR 3 was never asked for: {asked:?}");
    assert_eq!(checked_head(&rig.names(3)), sha(3, 0));
    assert_names_not_checked(&rig, 1);
    assert_names_not_checked(&rig, 2);
}

#[tokio::test]
async fn two_prs_that_are_not_found_do_not_stop_a_run() {
    assert_merged_pr_is_read_past_two_open_ones(|p| p.refuse = Some(Refusal::NotFound)).await;
}

#[tokio::test]
async fn two_prs_the_token_has_no_access_to_do_not_stop_a_run() {
    assert_merged_pr_is_read_past_two_open_ones(|p| p.refuse = Some(Refusal::Forbidden)).await;
}

#[tokio::test]
async fn two_prs_refused_with_another_client_error_do_not_stop_a_run() {
    assert_merged_pr_is_read_past_two_open_ones(|p| p.refuse = Some(Refusal::Unprocessable)).await;
}

#[tokio::test]
async fn two_prs_with_malformed_replies_do_not_stop_a_run() {
    assert_merged_pr_is_read_past_two_open_ones(|p| p.refuse = Some(Refusal::Garbled)).await;
}

#[tokio::test]
async fn two_prs_whose_changed_files_are_not_all_listed_do_not_stop_a_run() {
    assert_merged_pr_is_read_past_two_open_ones(|p| p.changed_files = Some(3)).await;
}

#[tokio::test]
async fn what_was_read_before_a_limit_is_saved_and_the_next_run_reads_the_rest() {
    let mut rig = Rig::new(&[task("ledger", &numbers(1..=5))]).await;
    rig.hub.lock().unwrap().limit_after = Some(2);
    rig.run().await;

    rig.restart();
    let checked = |rig: &Rig| {
        (1..=5)
            .filter(|&n| matches!(rig.names(n), PrNamesFact::Checked { .. }))
            .count()
    };
    assert_eq!(checked(&rig), 2, "kept across a restart");

    rig.hub.lock().unwrap().limit_after = None;
    rig.run().await;

    assert_eq!(checked(&rig), 5);
}

#[tokio::test(start_paused = true)]
async fn the_daemon_reads_pr_contents_at_thirty_seconds_though_no_pr_state_is_stale() {
    let rig = alone().await;
    let (_tx, rx) = watch::channel(rig.live.clone());
    start(Arc::clone(&rig.host), rx);
    settle().await;

    tokio::time::advance(Duration::from_secs(29)).await;
    settle().await;
    assert!(
        rig.requests().await.is_empty(),
        "start-up does not read them"
    );

    tokio::time::advance(Duration::from_secs(1)).await;
    eventually("the contents are read", || async {
        rig.pulls_asked().await == [1]
    })
    .await;
    eventually("and answered", || async {
        rig.joins_of(1) == Some(Joins::Clean)
    })
    .await;
    assert!(
        rig.requests().await.iter().all(|p| p != "/graphql"),
        "no state was stale"
    );
}

/// Lets blocking work that is already under way finish, never awaiting a timer.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(5));
    }
}

async fn eventually<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..1000 {
        if cond().await {
            return;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for: {what}");
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-8  nothing of the patches or bodies is kept or logged
// ═════════════════════════════════════════════════════════════════════════════

/// A patch with a marker on an unchanged line and on a removed one (neither is
/// an added line, so neither is any part of a name), and two in a comment on an
/// added line (each word of an added line is kept on its own).
fn marked_patch() -> Value {
    let [first, second] = ADDED_MARKERS;
    json!({
        "filename": "src/ledger.rs", "status": "modified", "changes": 3,
        "patch": format!(
            "@@ -1,2 +1,3 @@\n // {CONTEXT_MARKER}\n-let {REMOVED_MARKER} = 1;\n\
             +// {first} {second}\n+pub struct Ledger {{}}"
        ),
    })
}

#[tokio::test]
async fn the_cache_file_holds_no_patch_and_no_body() {
    let rig = alone().await;
    rig.files(1, vec![marked_patch()]);
    rig.body(1, &format!("{BODY_MARKER}\n\n{}", block("[]")));

    rig.run().await;

    let kept = fs::read_to_string(rig.contents_dir().join("pr-contents.json"))
        .expect("the cache is saved");
    assert!(kept.contains("Ledger"), "the name is kept:\n{kept}");
    // The words of added lines are kept, one by one, comments included.
    for word in ADDED_MARKERS {
        assert!(kept.contains(&format!("\"{word}\"")), "{word}:\n{kept}");
    }
    let [first, second] = ADDED_MARKERS;
    let added_comment = format!("{first} {second}");
    for entry in fs::read_dir(rig.contents_dir()).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        for secret in [
            BODY_MARKER,
            CONTEXT_MARKER,
            REMOVED_MARKER,
            "@@",
            added_comment.as_str(),
            "pub struct Ledger",
        ] {
            assert!(!text.contains(secret), "{secret:?} was kept:\n{text}");
        }
    }
}

/// The permission bits of the saved cache, which must hold what was just read.
#[track_caller]
fn cache_file_mode(rig: &Rig) -> u32 {
    let path = rig.contents_dir().join("pr-contents.json");
    let kept = fs::read_to_string(&path).expect("the cache is saved");
    assert!(kept.contains("Ledger"), "the run's read is saved:\n{kept}");
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn the_cache_file_is_readable_and_writable_by_its_owner_only() {
    let rig = alone().await;

    rig.run().await;

    let mode = cache_file_mode(&rig);
    assert_eq!(mode, 0o600, "mode is {mode:o}");
}

#[tokio::test]
async fn a_leftover_temp_file_that_others_can_read_does_not_open_up_the_cache_file() {
    let rig = alone().await;
    let tmp = rig.contents_dir().join("pr-contents.json.tmp");
    fs::write(&tmp, "left over").unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).unwrap();

    // One PR and no job: the run saves once, so no later save can hide what the
    // leftover did to the first.
    rig.run().await;

    let mode = cache_file_mode(&rig);
    assert_eq!(mode, 0o600, "mode is {mode:o}");
}

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LogBuf {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// Captures what the test's own thread logs until the guard drops.
fn capture_logs() -> (LogBuf, tracing::subscriber::DefaultGuard) {
    // A test with no subscriber that reaches a log line first would otherwise
    // have that line cached as disabled for every thread.
    static EVERY_THREAD: std::sync::Once = std::sync::Once::new();
    EVERY_THREAD.call_once(|| {
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::fmt().with_writer(io::sink).finish(),
        );
    });
    let buf = LogBuf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (buf, tracing::subscriber::set_default(subscriber))
}

#[tokio::test]
async fn logs_of_runs_with_failures_name_no_url_title_name_or_body() {
    let (logs, _guard) = capture_logs();
    let rig = clash().await;
    rig.files(1, vec![marked_patch()]);
    rig.body(1, BODY_MARKER);
    rig.port.failing.store(true, Ordering::SeqCst);
    rig.run().await;

    rig.push(1);
    rig.pr(1, |p| p.failing_page = Some(1));
    rig.pr(2, |p| p.refuse = Some(Refusal::ServerError));
    rig.run().await;

    let logs = logs.text();
    assert!(!logs.is_empty(), "the failures are logged");
    for secret in [
        "github.com",
        "acme/widgets",
        "/pull",
        "Cached title",
        "Probe task",
        "Ledger",
        "ledger.rs",
        BODY_MARKER,
        CONTEXT_MARKER,
        REMOVED_MARKER,
        ADDED_MARKERS[0],
        ADDED_MARKERS[1],
    ] {
        assert!(!logs.contains(secret), "{secret:?} in the logs:\n{logs}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// N2-9  a cache that is not there or not readable
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_missing_broken_or_old_cache_file_starts_empty_and_is_filled_again() {
    let bad: [Option<&[u8]>; 4] = [
        None,
        Some(br#"{"https://github.com/acme/widgets/pull/1": {"he"#),
        Some(b"[1, 2, 3]"),
        Some(br#"{"https://github.com/acme/widgets/pull/1": {"oldshape": true}}"#),
    ];
    for bytes in bad {
        let mut rig = alone().await;
        if let Some(bytes) = bytes {
            fs::write(rig.contents_dir().join("pr-contents.json"), bytes).unwrap();
        }
        let (logs, guard) = capture_logs();
        rig.restart();
        drop(guard);

        assert!(!logs.text().is_empty(), "it says so: {bytes:?}");
        assert!(matches!(rig.names(1), PrNamesFact::NotChecked { .. }));
        assert!(matches!(
            rig.loose_ends(1),
            LooseEndsFact::NotFetched { .. }
        ));
        rig.run().await;
        assert_eq!(rig.joins_of(1), Some(Joins::Clean), "{bytes:?}");
    }
}
