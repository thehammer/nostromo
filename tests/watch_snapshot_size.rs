//! A watch is sent a watch-sized snapshot (`docs/device-watch.md`).
//!
//! The watch reads its snapshot through the iPhone, and what the phone can hand
//! it over WatchConnectivity is bounded (`WatchRelay.maxLinkPayload`, 60 KiB).
//! So `POST /v1/watch/snapshot` carries only what the watch reads
//! (`NeedsYou/WatchNeedsYou.swift`): the jobs waiting on the operator with why,
//! the sessions with a problem, the focuses' names and labels, and the waiting
//! list; in the same frames, which every reader can still decode. Every other
//! kind of device is sent what it was before.
//!
//! A satellite's `decision_request` is live-only (the primary retains none), so
//! no snapshot can be made to carry one from outside: its trimming is not
//! covered here beyond its words being nowhere in the body.
//!
//! Real daemon front end (`tests/support/ws_rig.rs`), raw satellites, the push
//! engine with a recording transport. The one stand-in is the `claude` CLI of
//! the primary's own sessions: a script that only stays alive.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use nostromo::ipc::devices::{DeviceKind, Egress};
use nostromo::ipc::protocol::{FocusMeta, ServerMsg};
use nostromo::ipc::session_manager::CLAUDE_BIN_ENV;
use nostromo::mother::MotherJob;
use nostromo::push::PushEngine;
use serde_json::{json, Value};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;
#[path = "support/watch_projection.rs"]
mod projection;
#[path = "support/watch_waiting.rs"]
mod waiting;
use projection::{job_name, FOCUS_KEYS, JOB_KEYS, SESSION_KEYS};

/// `WatchRelay.maxLinkPayload`: the most the phone hands the watch.
const LINK_LIMIT: usize = 60 * 1024;
/// "Comfortably under" it.
const COMFORTABLE: usize = LINK_LIMIT - 4 * 1024;
/// The primary's host label in its waiting items (`waiting::start_engine`).
const PRIMARY: &str = "tokyo";

/// Words that are in the daemon's state and are never anything a watch reads.
const UNREAD_WORDS: &[&str] = &[
    "TITLE-MARK",
    "QUESTION-MARK",
    "PLAN-MARK",
    "NOTES-MARK",
    "STATUS-MARK",
    "CURRENT-MARK",
    "PROMPT-MARK",
    "DETAIL-MARK",
    "CHOICE-MARK",
    "SUMMARY-MARK",
];

// ── what goes over the link ───────────────────────────────────────────────────

/// The length of what the phone sends the watch for `body`: the relay's
/// `{status, headers, body: Data}` as Foundation's `JSONEncoder` writes it,
/// which is the body in base64 with every `/` escaped as `\/`.
fn relayed_len(body: &[u8]) -> usize {
    let encoded = STANDARD.encode(body);
    let wrapper = r#"{"status":200,"headers":{"Content-Type":"application\/json"},"body":""}"#;
    wrapper.len() + encoded.len() + encoded.matches('/').count()
}

struct Snapshot {
    body: Vec<u8>,
    frames: Vec<Value>,
}

/// A served snapshot, every frame of which both readers can decode.
async fn snapshot(rig: &Rig, token: &str) -> Snapshot {
    let resp = http_snapshot(rig.ws_port, token).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let frames = resp.json()["frames"].as_array().expect("frames").clone();
    assert_every_frame_decodes(&frames);
    Snapshot {
        body: resp.body,
        frames,
    }
}

/// Each frame is still a `ServerMsg`, and still has the keys the Swift decoders
/// cannot do without.
fn assert_every_frame_decodes(frames: &[Value]) {
    for f in frames {
        serde_json::from_value::<ServerMsg>(f.clone())
            .unwrap_or_else(|e| panic!("a frame no longer decodes ({e}): {f}"));
        let (list, required): (&str, &[&str]) = match f["type"].as_str().unwrap_or_default() {
            "mother_jobs" => ("jobs", &["id", "state"]),
            "session_list_resp" => (
                "sessions",
                &[
                    "tag",
                    "agent_name",
                    "view_name",
                    "alive",
                    "remote_control",
                    "state",
                ],
            ),
            "focus_list_resp" | "focus_registry_updated" => (
                "focuses",
                &["tag", "display_name", "agent_name", "is_built_in"],
            ),
            "decision_request" => {
                for key in ["tag", "request_id", "prompt", "choices"] {
                    assert!(!f[key].is_null(), "a decision_request without {key}: {f}");
                }
                continue;
            }
            _ => continue,
        };
        let items = f[list]
            .as_array()
            .unwrap_or_else(|| panic!("no `{list}` array: {f}"));
        for item in items {
            for key in required {
                assert!(!item[*key].is_null(), "an entry without {key}: {item}");
            }
        }
    }
}

// ── reading frames ────────────────────────────────────────────────────────────

/// The `key` list of the one `ty` frame of `host` (`None`: the primary's own).
fn list_of<'a>(frames: &'a [Value], ty: &str, host: Option<&str>, key: &str) -> &'a Vec<Value> {
    let found: Vec<&Value> = frames
        .iter()
        .filter(|f| f["type"] == ty && f["host"].as_str() == host)
        .collect();
    assert_eq!(found.len(), 1, "exactly one {ty} of {host:?}: {found:#?}");
    found[0][key].as_array().expect("a list")
}

/// The primary's items name it; its frames carry no host.
fn frame_host(item_host: &str) -> Option<&str> {
    (item_host != PRIMARY).then_some(item_host)
}

fn ids_of(jobs: &[Value]) -> BTreeSet<String> {
    jobs.iter()
        .map(|j| j["id"].as_str().unwrap().to_string())
        .collect()
}

fn strings_of(list: &[Value], key: &str) -> BTreeSet<String> {
    list.iter()
        .map(|v| v[key].as_str().unwrap_or_default().to_string())
        .collect()
}

fn assert_only_keys(list: &[Value], keys: &[&str], what: &str) {
    for entry in list {
        for key in entry.as_object().expect("an object").keys() {
            assert!(
                keys.contains(&key.as_str()),
                "{what} carries `{key}`, which the watch does not read: {entry}"
            );
        }
    }
}

/// The one `push_waiting` of a snapshot: `(badge, items)`.
fn waiting_in(frames: &[Value]) -> (u64, Vec<Value>) {
    let found = waiting::push_waiting_frames(frames);
    assert_eq!(found.len(), 1, "exactly one push_waiting");
    (
        found[0]["badge"].as_u64().expect("a badge"),
        found[0]["items"].as_array().expect("items").clone(),
    )
}

/// What the engine lists for this watch: the whole list, whatever fits.
fn engine_list(engine: &PushEngine, watch_id: &str, phone_id: &str) -> (u64, Vec<Value>) {
    let msg = engine.waiting_for_watch(watch_id, Some(phone_id), Utc::now());
    let v = serde_json::to_value(msg).unwrap();
    (
        v["badge"].as_u64().unwrap(),
        v["items"].as_array().unwrap().clone(),
    )
}

/// The job a Mother item names, in its own host's frame.
fn job_of<'a>(frames: &'a [Value], item: &Value) -> Option<&'a Value> {
    let host = frame_host(item["host"].as_str().unwrap());
    let name = item["ref"].as_str().expect("a Mother item names its job");
    list_of(frames, "mother_jobs", host, "jobs")
        .iter()
        .find(|j| job_name(j["id"].as_str().unwrap()) == name)
}

fn mother_items(items: &[Value]) -> impl Iterator<Item = &Value> {
    items.iter().filter(|i| i["kind"] == "mother")
}

// ── what the daemon holds ─────────────────────────────────────────────────────

fn job_id(n: u32) -> String {
    format!("20261214T095000Z-{:08x}", 0x3f9a_0000_u32 + n)
}

/// A job the size a real primary keeps: what Mother and the crew fill in.
fn big_job(n: u32, state: &str) -> Value {
    let phase = |agent: &str| {
        json!({
            "agent": agent, "request_type": "implementation", "state": "succeeded",
            "started_at": "2026-12-01T10:00:00Z", "finished_at": "2026-12-01T10:20:00Z",
            "findings": 2,
        })
    };
    json!({
        "id": job_id(n), "state": state, "repo": "widgets", "isolation": "worktree",
        "title": format!("TITLE-MARK {n}: port the importer to the new queue and keep old rows readable"),
        "created_at": "2026-12-01T09:55:00Z", "started_at": "2026-12-01T10:00:00Z",
        "finished_at": "2026-12-01T11:00:00Z",
        "plan_path": format!("/tmp/plans/PLAN-MARK-{n}-port-the-importer-to-the-new-queue.md"),
        "adherence_status": "passed",
        "adherence_notes": format!(
            "NOTES-MARK {}",
            "the reviewer asks for a regression test around the retry path. ".repeat(6)
        ),
        "current_tier": "standard", "kind": "pipeline",
        "current_activity": "CURRENT-MARK running the unit tests",
        "status_line": "STATUS-MARK gating: unit tests, lint and the review wave",
        "pr_url": format!("https://github.com/example/widgets/pull/{}", 100 + n),
        "phases": [phase("redd"), phase("cody"), phase("marty"), phase("perri")],
        "cycles": [{"cycle": 1, "phases": [phase("cody"), phase("perri")]}],
    })
}

/// A job that waits on the operator: `big_job` with why.
fn waiting_job(n: u32, paused_reason: Option<&str>, activity: Option<&str>) -> Value {
    let mut job = big_job(n, "awaiting");
    job["question"] = json!(format!(
        "QUESTION-MARK {}",
        "should the old rows be migrated in place or copied to the new table first? ".repeat(4)
    ));
    job["paused_reason"] = json!(paused_reason);
    job["activity"] = json!(activity);
    job
}

fn mother_jobs(jobs: &[Value]) -> Vec<MotherJob> {
    jobs.iter()
        .map(|j| serde_json::from_value(j.clone()).expect("a MotherJob"))
        .collect()
}

async fn publish_jobs(sat: &mut RawSat, jobs: &[Value]) {
    let host = sat.name.clone();
    sat.publish(ServerMsg::MotherJobs {
        jobs: mother_jobs(jobs),
        host: Some(host),
    })
    .await;
}

fn labelled(tag: &str, label: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "display_name": format!("Cody in Widgets ({tag})"), "agent_name": "cody",
        "is_built_in": false, "label": label, "project_name": "Widgets", "org": "Personal",
        "session_summary": "SUMMARY-MARK porting the importer to the new queue, one table at a time",
    }))
    .expect("a FocusMeta")
}

async fn publish_focuses(sat: &mut RawSat, focuses: Vec<FocusMeta>) {
    let host = sat.name.clone();
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses,
        host: Some(host),
    })
    .await;
}

fn decision(host: &str, tag: &str, request_id: &str) -> ServerMsg {
    serde_json::from_value(json!({
        "type": "decision_request", "tag": tag, "request_id": request_id, "host": host,
        "prompt": format!("PROMPT-MARK {}", "which database should the importer use? ".repeat(10)),
        "detail": format!("DETAIL-MARK {}", "the old one is read by two other services. ".repeat(20)),
        "choices": [
            {"id": "a", "label": "CHOICE-MARK keep the old one", "is_default": true},
            {"id": "b", "label": "CHOICE-MARK move to the new one", "is_default": false},
        ],
        "agent_class": "claudia", "devices_may_answer": true,
    }))
    .expect("a decision_request")
}

/// The `claude` of the primary's own sessions: it stays alive and says nothing.
/// Needs a sessions rig (the variable is process-wide).
struct QuietCli;

impl QuietCli {
    fn install(rig: &Rig) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let path = rig.tmp.path().join("quiet-claude");
        std::fs::write(&path, "#!/bin/sh\nexec sleep 600\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var(CLAUDE_BIN_ENV, &path);
        QuietCli
    }
}

impl Drop for QuietCli {
    fn drop(&mut self) {
        std::env::remove_var(CLAUDE_BIN_ENV);
    }
}

fn start_session(rig: &Rig, tag: &str, view_name: &str) {
    let work = rig.tmp.path().join(format!("work-{tag}"));
    std::fs::create_dir_all(&work).unwrap();
    rig.session_mgr
        .lock()
        .unwrap()
        .spawn_session(
            tag.into(),
            "cody".into(),
            view_name.into(),
            Some(work),
            None,
            false,
        )
        .expect("the session starts");
}

/// The operator stops `tag`: one problem event on that session.
fn stop_session(rig: &Rig, tag: &str) {
    rig.session_mgr.lock().unwrap().stop(tag);
}

fn tags_with_a_problem(rig: &Rig) -> BTreeSet<String> {
    rig.session_mgr
        .lock()
        .unwrap()
        .list()
        .into_iter()
        .filter(|s| s.agent_problems.unwrap_or(0) > 0)
        .map(|s| s.tag)
        .collect()
}

/// A phone that registered for push and pairs a watch that holds Act.
fn phone_and_watch(rig: &Rig, engine: &PushEngine) -> (ActPhone, Minted) {
    let phone = act_phone(rig, "iPhone");
    waiting::register_for_push(engine, &phone.minted.device_id);
    let watch = waiting::paired_watch(rig, Some(&phone.minted.device_id));
    waiting::take_to_act(rig, &watch.device_id);
    (phone, watch)
}

async fn wait_for_items(engine: &PushEngine, watch: &Minted, phone: &ActPhone, want: usize) {
    let start = Instant::now();
    loop {
        let (_, items) = engine_list(engine, &watch.device_id, &phone.minted.device_id);
        if items.len() == want {
            return;
        }
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for i in &items {
            *seen
                .entry(format!("{}@{}", i["kind"], i["host"]))
                .or_default() += 1;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "the engine lists {} of {want}: {seen:?}",
            items.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait until a phone's connect replay satisfies `done`: the primary has taken
/// in, and retained, what the satellites published.
async fn wait_for_replay(rig: &Rig, token: &str, what: &str, done: impl Fn(&[Value]) -> bool) {
    let start = Instant::now();
    loop {
        let frames = phone_connect_replay(rig, token).await;
        if done(&frames) {
            return;
        }
        let seen: Vec<String> = frames
            .iter()
            .map(|f| {
                format!(
                    "{}@{}:{}",
                    f["type"].as_str().unwrap_or("?"),
                    f["host"].as_str().unwrap_or("-"),
                    f["jobs"].as_array().map_or(0, Vec::len)
                )
            })
            .collect();
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "never replayed: {what}; replayed {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn holds_jobs_of(frames: &[Value], host: &str, count: usize) -> bool {
    frames.iter().any(|f| {
        f["type"] == "mother_jobs"
            && f["host"] == host
            && f["jobs"].as_array().is_some_and(|j| j.len() == count)
    })
}

fn holds(frames: &[Value], ty: &str, host: &str) -> bool {
    frames.iter().any(|f| f["type"] == ty && f["host"] == host)
}

// ── a busy primary ────────────────────────────────────────────────────────────

struct Busy {
    // Dropped before the rig, which holds the process environment.
    _cli: QuietCli,
    rig: Rig,
    _sats: Vec<RawSat>,
    _primary: PrimaryState,
    engine: Arc<PushEngine>,
    phone: ActPhone,
    watch: Minted,
    /// The jobs each host published (`None`: the primary).
    published: BTreeMap<Option<&'static str>, Vec<Value>>,
    problem_tags: BTreeSet<String>,
}

/// Items waiting on the busy primary: 22 jobs, 2 decisions, 5 approval sessions.
const BUSY_WAITING: usize = 29;

/// 200 jobs on four hosts, 40 sessions on the primary (five of them stopped),
/// 58 focuses, held approvals and decisions.
async fn busy_primary() -> Busy {
    let rig = Rig::with_sessions().await;
    let cli = QuietCli::install(&rig);
    let engine = waiting::start_engine(&rig);

    let own_tags: Vec<String> = (0..40).map(|i| format!("cody-widgets-{i}")).collect();
    for (i, tag) in own_tags.iter().enumerate() {
        start_session(
            &rig,
            tag,
            &format!("Cody in Widgets: port the importer queue ({i})"),
        );
    }
    for tag in own_tags.iter().step_by(8) {
        stop_session(&rig, tag);
    }
    let problem_tags = tags_with_a_problem(&rig);
    assert_eq!(
        problem_tags.len(),
        5,
        "control: five sessions have a problem"
    );
    rig.session_mgr.lock().unwrap().set_focus_registry(
        own_tags
            .iter()
            .enumerate()
            .map(|(i, t)| labelled(t, &format!("WID-{} importer queue", 400 + i)))
            .collect(),
    );

    let (phone, watch) = phone_and_watch(&rig, &engine);
    let mut kobe = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
    let mut osaka = RawSat::connect(&rig, "osaka", Egress::Personal).await;
    let mut work = RawSat::connect(&rig, waiting::WORK_SAT, Egress::Work).await;
    let may_answer = [phone.minted.device_id.as_str(), watch.device_id.as_str()];
    for (sat, approvals) in [(&mut kobe, 3), (&mut osaka, 2)] {
        let tags: Vec<String> = (0..6).map(|i| format!("cody-{}-{i}", sat.name)).collect();
        publish_focuses(
            sat,
            tags.iter()
                .enumerate()
                .map(|(i, t)| labelled(t, &format!("SAT-{i} queue work")))
                .collect(),
        )
        .await;
        waiting::accepts(&rig, sat, &may_answer).await;
        for tag in tags.iter().take(approvals) {
            waiting::holds_approval(sat, tag, 1).await;
        }
    }

    let primary = PrimaryState::wire(&rig);
    primary.hold("cody-widgets-2", "echo one").await;
    primary.hold("mother", "echo two").await;

    let mut published: BTreeMap<Option<&'static str>, Vec<Value>> = BTreeMap::new();
    let own: Vec<Value> = (0..100)
        .map(|n| match n % 10 {
            0 => waiting_job(n, Some("user"), Some("gate_hold")),
            _ => big_job(n, "succeeded"),
        })
        .collect();
    primary.publish_jobs(&rig, mother_jobs(&own));
    published.insert(None, own);

    for (sat, base, every) in [(&mut kobe, 100, 8), (&mut osaka, 140, 10)] {
        let jobs: Vec<Value> = (0..40)
            .map(|n| match n % every {
                0 => waiting_job(base + n, Some("adherence_blocked"), None),
                _ => big_job(base + n, "succeeded"),
            })
            .collect();
        publish_jobs(sat, &jobs).await;
        let name = if base == 100 { waiting::SAT } else { "osaka" };
        published.insert(Some(name), jobs);
    }
    // A work host sends metadata only.
    let jobs: Vec<Value> = (0..20)
        .map(|n| {
            let state = if n % 7 == 0 { "awaiting" } else { "succeeded" };
            let id = format!("{:08x}", 0x3f9a_0000_u32 + 180 + n);
            json!({"id": id, "state": state, "paused_reason": "cost_cap"})
        })
        .collect();
    publish_jobs(&mut work, &jobs).await;
    published.insert(Some(waiting::WORK_SAT), jobs);

    rig.server
        .broadcast(waiting::primary_decision("req-primary"));
    kobe.publish(decision(waiting::SAT, "cody-kobe-0", "req-kobe"))
        .await;

    wait_for_items(&engine, &watch, &phone, BUSY_WAITING).await;
    wait_for_replay(&rig, &phone.minted.token, "the satellites' frames", |f| {
        holds_jobs_of(f, waiting::SAT, 40)
            && holds_jobs_of(f, "osaka", 40)
            && holds_jobs_of(f, waiting::WORK_SAT, 20)
            && holds(f, "focus_registry_updated", "osaka")
            && holds(f, "approval_pending", "osaka")
    })
    .await;

    Busy {
        _cli: cli,
        rig,
        _sats: vec![kobe, osaka, work],
        _primary: primary,
        engine,
        phone,
        watch,
        published,
        problem_tags,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_primarys_snapshot_fits_the_watch_link_and_still_says_everything_that_waits() {
    let w = busy_primary().await;
    let snap = snapshot(&w.rig, &w.watch.token).await;

    // It goes through the phone.
    let sent = relayed_len(&snap.body);
    assert!(
        sent <= COMFORTABLE,
        "the phone would have to hand the watch {sent} bytes (a body of {}); \
         the link carries {LINK_LIMIT}",
        snap.body.len()
    );

    // Everything that waits is on the list, and the count is the true one.
    let (badge, items) = engine_list(&w.engine, &w.watch.device_id, &w.phone.minted.device_id);
    assert_eq!(badge as usize, BUSY_WAITING, "control");
    let (shown_badge, shown) = waiting_in(&snap.frames);
    assert_eq!(shown_badge, badge);
    assert_eq!(shown, items, "a snapshot under the budget drops no item");

    // Every Mother item still says why.
    for item in mother_items(&shown) {
        let job = job_of(&snap.frames, item)
            .unwrap_or_else(|| panic!("the job of a waiting item is gone: {item}"));
        let published = w.published[&frame_host(item["host"].as_str().unwrap())]
            .iter()
            .find(|p| p["id"] == job["id"])
            .expect("a published job");
        for key in ["state", "paused_reason", "activity"] {
            assert_eq!(job[key], published[key], "{key} of {}", job["id"]);
        }
    }

    // Only the jobs that wait, and only what the watch reads of them. A host
    // keeps its frame.
    for (host, jobs) in &w.published {
        let listed = list_of(&snap.frames, "mother_jobs", *host, "jobs");
        let waits: Vec<Value> = jobs
            .iter()
            .filter(|j| j["state"] == "awaiting")
            .cloned()
            .collect();
        assert_eq!(ids_of(listed), ids_of(&waits), "the jobs of {host:?}");
        assert_only_keys(listed, JOB_KEYS, "a job");
    }

    // Only the sessions with a problem.
    let sessions = list_of(&snap.frames, "session_list_resp", None, "sessions");
    assert_eq!(strings_of(sessions, "tag"), w.problem_tags);

    // No words the watch has no use for.
    let text = String::from_utf8(snap.body.clone()).unwrap();
    for word in UNREAD_WORDS {
        assert!(!text.contains(word), "{word} reached the watch");
    }
}

// ── more than can fit ─────────────────────────────────────────────────────────

fn since_of(item: &Value) -> DateTime<Utc> {
    item["since"]
        .as_str()
        .unwrap_or_else(|| panic!("an item with no `since`: {item}"))
        .parse()
        .expect("a timestamp")
}

/// An awaiting job that has been paused since `since`.
fn paused_job(n: u32, since: DateTime<Utc>) -> Value {
    json!({
        "id": job_id(n), "state": "awaiting", "repo": "widgets",
        "title": format!("TITLE-MARK {n}: port the importer to the new queue"),
        "question": "QUESTION-MARK should the old rows be migrated in place?",
        "paused_reason": "user", "activity": "gate_hold", "paused_at": since.to_rfc3339(),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_more_waiting_than_fits_the_count_stays_true_and_every_host_is_still_heard() {
    let rig = Rig::new().await;
    let engine = waiting::start_engine(&rig);
    let (phone, watch) = phone_and_watch(&rig, &engine);
    let mut kobe = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
    let mut osaka = RawSat::connect(&rig, "osaka", Egress::Personal).await;
    let may_answer = [phone.minted.device_id.as_str(), watch.device_id.as_str()];

    // Approvals are the newest things waiting; they still come first.
    let tags: Vec<String> = (0..3).map(|i| format!("cody-kobe-{i}")).collect();
    publish_focuses(
        &mut kobe,
        tags.iter().map(|t| labelled(t, "SAT queue work")).collect(),
    )
    .await;
    waiting::accepts(&rig, &mut kobe, &may_answer).await;
    for tag in &tags {
        waiting::holds_approval(&mut kobe, tag, 1).await;
    }

    // The primary's jobs are old and many; the satellites' are all newer, and
    // osaka has no approval either, so "oldest first" alone would leave it out.
    let now = Utc::now();
    let ago = |secs: i64| now - chrono::Duration::seconds(secs);
    let kobe_jobs: Vec<Value> = (0..100)
        .map(|n| paused_job(n, ago(5_000 - i64::from(n))))
        .collect();
    publish_jobs(&mut kobe, &kobe_jobs).await;
    let osaka_jobs = vec![paused_job(100, ago(30))];
    publish_jobs(&mut osaka, &osaka_jobs).await;
    let primary = PrimaryState::wire(&rig);
    let own: Vec<Value> = (0..600)
        .map(|n| paused_job(200 + n, ago(500_000 - i64::from(n))))
        .collect();
    primary.publish_jobs(&rig, mother_jobs(&own));

    let total = 600 + 100 + 1 + 3;
    wait_for_items(&engine, &watch, &phone, total).await;
    wait_for_replay(&rig, &phone.minted.token, "the satellites' jobs", |f| {
        holds_jobs_of(f, waiting::SAT, 100) && holds_jobs_of(f, "osaka", 1)
    })
    .await;

    let snap = snapshot(&rig, &watch.token).await;
    let sent = relayed_len(&snap.body);
    assert!(
        sent <= COMFORTABLE,
        "over budget the answer must still fit: {sent} bytes, the link carries {LINK_LIMIT}"
    );

    let (_, all) = engine_list(&engine, &watch.device_id, &phone.minted.device_id);
    let (badge, shown) = waiting_in(&snap.frames);
    assert_eq!(
        badge as usize, total,
        "the count is what waits, not what fits"
    );
    assert!(
        shown.len() < total,
        "control: they cannot all fit ({} of {total})",
        shown.len()
    );
    assert!(
        shown.len() >= 80,
        "as many as fit are listed, not a handful: {} of {total} in {sent} bytes",
        shown.len()
    );
    for item in &shown {
        assert!(
            all.contains(item),
            "an item the engine does not list: {item}"
        );
    }

    let hosts: BTreeSet<&str> = shown.iter().map(|i| i["host"].as_str().unwrap()).collect();
    assert_eq!(
        hosts,
        BTreeSet::from([waiting::SAT, "osaka", PRIMARY]),
        "a host with something waiting has a row"
    );
    assert_eq!(
        shown.iter().filter(|i| i["kind"] == "approval").count(),
        3,
        "approvals first"
    );

    // Then oldest: nothing left out is older than something listed, except a
    // host's one item that stands for it.
    let shown_refs: BTreeSet<&str> = shown
        .iter()
        .map(|i| i["item_ref"].as_str().unwrap())
        .collect();
    let oldest_left_out = all
        .iter()
        .filter(|i| !shown_refs.contains(i["item_ref"].as_str().unwrap()))
        .map(since_of)
        .min()
        .expect("something was left out");
    for item in shown.iter().filter(|i| i["kind"] != "approval") {
        let alone = shown.iter().filter(|o| o["host"] == item["host"]).count() == 1;
        assert!(
            alone || since_of(item) <= oldest_left_out,
            "a newer item was listed ahead of an older one: {item}"
        );
    }

    // Every listed Mother item still has its job.
    for item in mother_items(&shown) {
        let job = job_of(&snap.frames, item)
            .unwrap_or_else(|| panic!("a listed item's job is gone: {item}"));
        assert_eq!(job["paused_reason"], "user", "{job}");
    }

    // A listed approval keeps the focus its row is labelled from.
    let focuses = list_of(
        &snap.frames,
        "focus_registry_updated",
        Some(waiting::SAT),
        "focuses",
    );
    assert_eq!(strings_of(focuses, "tag"), tags.iter().cloned().collect());
}

// ── a small primary, and what each frame keeps ────────────────────────────────

/// The primary's jobs that wait, by why.
const ASKED: u32 = 1;
const BLOCKED: u32 = 2;
const PIPELINE: u32 = 3;
/// Not `awaiting`: held on an open decision, so it is on the waiting list.
const HELD: u32 = 4;
/// Kobe's waiting job.
const CAPPED: u32 = 10;

const STOPPABLE: &str = "cody-widgets-1";

struct Small {
    _cli: QuietCli,
    rig: Rig,
    _sats: Vec<RawSat>,
    _primary: PrimaryState,
    engine: Arc<PushEngine>,
    phone: ActPhone,
    watch: Minted,
    /// A plain phone connected before the primary's own state existed.
    live: Conn,
    viewer: Minted,
}

const SMALL_WAITING: usize = 9;

async fn small_primary() -> Small {
    let rig = Rig::with_sessions().await;
    let cli = QuietCli::install(&rig);
    let engine = waiting::start_engine(&rig);

    let own_tags = [STOPPABLE, "cody-widgets-2", "cody-portal"];
    for tag in own_tags {
        start_session(&rig, tag, &format!("Cody: {tag}"));
    }
    rig.session_mgr.lock().unwrap().set_focus_registry(vec![
        labelled(STOPPABLE, "WID-1 importer"),
        labelled("cody-widgets-2", "WID-2 exporter"),
        labelled("cody-portal", "POR-3 sign in"),
    ]);

    let (phone, watch) = phone_and_watch(&rig, &engine);
    let mut kobe = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
    let mut osaka = RawSat::connect(&rig, "osaka", Egress::Personal).await;
    publish_focuses(
        &mut kobe,
        vec![
            labelled("cody-k1", "KOB-1 queue"),
            labelled("cody-k2", "KOB-2 cache"),
        ],
    )
    .await;
    publish_focuses(&mut osaka, vec![labelled("cody-o1", "OSA-1 docs")]).await;
    let may_answer = [phone.minted.device_id.as_str(), watch.device_id.as_str()];
    waiting::accepts(&rig, &mut kobe, &may_answer).await;
    waiting::holds_approval(&mut kobe, "cody-k1", 1).await;
    waiting::holds_approval(&mut kobe, "cody-k2", 2).await;

    let viewer = rig.mint_device("Another iPhone");
    let live = live_phone(&rig, &viewer.token).await;

    let primary = PrimaryState::wire(&rig);
    primary.hold("cody-portal", "echo one").await;
    primary.hold("cody-portal", "echo two").await;
    primary.hold("mother", "echo three").await;
    let mut held = big_job(HELD, "running");
    held["decision"] = json!({
        "id": "dec-1", "kind": "gate", "options": [], "opened_at": "2026-12-14T09:00:00Z",
    });
    let own = vec![
        waiting_job(ASKED, Some("user"), None),
        waiting_job(BLOCKED, Some("adherence_blocked"), None),
        waiting_job(PIPELINE, None, Some("pipeline_blocked")),
        held,
        big_job(5, "succeeded"),
        big_job(6, "running"),
        big_job(7, "failed"),
    ];
    primary.publish_jobs(&rig, mother_jobs(&own));
    publish_jobs(
        &mut kobe,
        &[
            waiting_job(CAPPED, Some("cost_cap"), None),
            big_job(11, "succeeded"),
        ],
    )
    .await;
    publish_jobs(&mut osaka, &[big_job(20, "succeeded")]).await;
    rig.server
        .broadcast(waiting::primary_decision("req-primary"));
    kobe.publish(decision(waiting::SAT, "cody-k1", "req-kobe"))
        .await;

    wait_for_items(&engine, &watch, &phone, SMALL_WAITING).await;
    wait_for_replay(&rig, &phone.minted.token, "the satellites' frames", |f| {
        holds_jobs_of(f, waiting::SAT, 2)
            && holds_jobs_of(f, "osaka", 1)
            && holds(f, "focus_registry_updated", "osaka")
            && holds(f, "approval_pending", waiting::SAT)
    })
    .await;

    Small {
        _cli: cli,
        rig,
        _sats: vec![kobe, osaka],
        _primary: primary,
        engine,
        phone,
        watch,
        live,
        viewer,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_row_a_small_primary_showed_on_the_watch_is_still_shown() {
    let w = small_primary().await;
    stop_session(&w.rig, STOPPABLE);
    let snap = snapshot(&w.rig, &w.watch.token).await;

    // The rows.
    let (badge, items) = engine_list(&w.engine, &w.watch.device_id, &w.phone.minted.device_id);
    let (shown_badge, shown) = waiting_in(&snap.frames);
    assert_eq!(shown_badge, badge);
    assert_eq!(shown, items);

    // Why each job stopped.
    let why: BTreeMap<String, (Value, Value)> = mother_items(&shown)
        .map(|item| {
            let job = job_of(&snap.frames, item)
                .unwrap_or_else(|| panic!("the job of a waiting item is gone: {item}"));
            (
                job["id"].as_str().unwrap().to_string(),
                (job["paused_reason"].clone(), job["activity"].clone()),
            )
        })
        .collect();
    let want: BTreeMap<String, (Value, Value)> = [
        (ASKED, json!("user"), Value::Null),
        (BLOCKED, json!("adherence_blocked"), Value::Null),
        (PIPELINE, Value::Null, json!("pipeline_blocked")),
        (HELD, Value::Null, Value::Null),
        (CAPPED, json!("cost_cap"), Value::Null),
    ]
    .into_iter()
    .map(|(n, paused, activity)| (job_id(n), (paused, activity)))
    .collect();
    assert_eq!(why, want);

    // What each waiting session is called.
    let label_of = |host: Option<&str>, ty: &str, tag: &str| -> Value {
        list_of(&snap.frames, ty, host, "focuses")
            .iter()
            .find(|f| f["tag"] == tag)
            .unwrap_or_else(|| panic!("no focus {tag}"))["label"]
            .clone()
    };
    for (tag, label) in [("cody-k1", "KOB-1 queue"), ("cody-k2", "KOB-2 cache")] {
        assert!(
            shown
                .iter()
                .any(|i| i["kind"] == "approval" && i["tag"] == tag),
            "control: {tag} waits for an approval"
        );
        assert_eq!(
            label_of(Some(waiting::SAT), "focus_registry_updated", tag),
            label
        );
    }
    assert_eq!(
        label_of(None, "focus_list_resp", STOPPABLE),
        "WID-1 importer"
    );

    // The session with a problem.
    let sessions = list_of(&snap.frames, "session_list_resp", None, "sessions");
    let troubled = sessions
        .iter()
        .find(|s| s["tag"] == STOPPABLE)
        .expect("the stopped session");
    assert!(
        troubled["agent_problems"].as_u64().unwrap() > 0,
        "{troubled}"
    );
    for key in ["agent_turns", "agent_messages", "activity_epoch"] {
        assert!(
            !troubled[key].is_null(),
            "the watch needs {key}: {troubled}"
        );
    }

    // The held approvals the primary counts.
    let counts: BTreeMap<(Option<&str>, &str), u64> = snap
        .frames
        .iter()
        .filter(|f| f["type"] == "approval_pending")
        .map(|f| {
            (
                (f["host"].as_str(), f["tag"].as_str().unwrap()),
                f["count"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        counts,
        BTreeMap::from([
            ((None, "cody-portal"), 2),
            ((None, "mother"), 1),
            ((Some(waiting::SAT), "cody-k1"), 1),
            ((Some(waiting::SAT), "cody-k2"), 2),
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_is_sent_only_the_jobs_that_wait_and_of_them_only_what_says_why() {
    let w = small_primary().await;
    let snap = snapshot(&w.rig, &w.watch.token).await;

    let listed = |host| list_of(&snap.frames, "mother_jobs", host, "jobs");
    let ids = |ns: &[u32]| ns.iter().map(|n| job_id(*n)).collect::<BTreeSet<_>>();
    // HELD is not `awaiting`; it is listed because the waiting list names it.
    assert_eq!(ids_of(listed(None)), ids(&[ASKED, BLOCKED, PIPELINE, HELD]));
    assert_eq!(ids_of(listed(Some(waiting::SAT))), ids(&[CAPPED]));
    // A host with nothing waiting keeps its frame.
    assert_eq!(listed(Some("osaka")), &Vec::<Value>::new());
    for host in [None, Some(waiting::SAT)] {
        assert_only_keys(listed(host), JOB_KEYS, "a job");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_is_sent_only_the_sessions_with_a_problem_and_only_what_it_reads_of_them() {
    let w = small_primary().await;

    let healthy = snapshot(&w.rig, &w.watch.token).await;
    assert_eq!(
        list_of(&healthy.frames, "session_list_resp", None, "sessions"),
        &Vec::<Value>::new(),
        "with no problem the list is empty, and still there"
    );

    stop_session(&w.rig, STOPPABLE);
    let snap = snapshot(&w.rig, &w.watch.token).await;
    let sessions = list_of(&snap.frames, "session_list_resp", None, "sessions");
    assert_eq!(
        strings_of(sessions, "tag"),
        BTreeSet::from([STOPPABLE.to_string()])
    );
    assert_only_keys(sessions, SESSION_KEYS, "a session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_focus_is_still_listed_with_only_its_names_and_label() {
    let w = small_primary().await;
    let snap = snapshot(&w.rig, &w.watch.token).await;

    for (ty, host, tags) in [
        (
            "focus_list_resp",
            None,
            &[STOPPABLE, "cody-widgets-2", "cody-portal"][..],
        ),
        (
            "focus_registry_updated",
            Some(waiting::SAT),
            &["cody-k1", "cody-k2"][..],
        ),
        ("focus_registry_updated", Some("osaka"), &["cody-o1"][..]),
    ] {
        let focuses = list_of(&snap.frames, ty, host, "focuses");
        assert_eq!(
            strings_of(focuses, "tag"),
            tags.iter().map(|t| t.to_string()).collect(),
            "{ty} of {host:?}"
        );
        assert_only_keys(focuses, FOCUS_KEYS, "a focus");
        for f in focuses {
            assert!(f["label"].is_string(), "{f}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_focus_names_are_cut_and_the_start_of_a_label_the_watch_shows_is_kept() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let phone = rig.mint_device("iPhone");
    // Multi-byte, so a cut in the middle of a character would show.
    let label = format!("WID-77 importer {}", "é".repeat(5_000));
    let name = format!("Cody in Widgets {}", "x".repeat(5_000));
    let long = |tag: &str, label: &str| {
        let mut f = labelled(tag, label);
        f.display_name = name.clone();
        f
    };
    // A satellite sends its labels already cut to what a network peer is told.
    let short: String = label.chars().take(70).collect();
    let mut kobe = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
    publish_focuses(&mut kobe, vec![long("cody-k1", &short)]).await;
    let tags: Vec<String> = (0..20).map(|i| format!("cody-widgets-{i}")).collect();
    rig.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(tags.iter().map(|t| long(t, &label)).collect());
    wait_for_replay(&rig, &phone.token, "kobe's focuses", |f| {
        holds(f, "focus_registry_updated", waiting::SAT)
    })
    .await;

    let snap = snapshot(&rig, &watch.token).await;
    let sent = relayed_len(&snap.body);
    assert!(sent <= COMFORTABLE, "{sent} bytes for 21 focuses");

    let own = list_of(&snap.frames, "focus_list_resp", None, "focuses");
    assert_eq!(strings_of(own, "tag"), tags.iter().cloned().collect());
    let theirs = list_of(
        &snap.frames,
        "focus_registry_updated",
        Some(waiting::SAT),
        "focuses",
    );
    // The watch draws at most 60 characters of a label.
    let start: String = label.chars().take(60).collect();
    for f in own.iter().chain(theirs) {
        for key in ["label", "display_name", "agent_name"] {
            let len = f[key].as_str().unwrap().chars().count();
            assert!(len <= 200, "{key} is {len} characters long");
        }
        assert!(f["label"].as_str().unwrap().starts_with(&start), "{f}");
    }

    // A phone is told what it was before: the whole name, and the label as
    // every network peer gets it (80 characters).
    let replay = phone_connect_replay(&rig, &phone.token).await;
    let full = list_of(&replay, "focus_list_resp", None, "focuses");
    assert_eq!(full[0]["label"].as_str().unwrap().chars().count(), 80);
    assert_eq!(full[0]["display_name"], name.as_str());
}

// ── everyone else ─────────────────────────────────────────────────────────────

/// What a phone or an iPad is told of the small primary, in full.
fn assert_told_everything(replay: &[Value], who: &str) {
    let jobs = list_of(replay, "mother_jobs", Some(waiting::SAT), "jobs");
    assert_eq!(jobs.len(), 2, "{who}: every job of kobe's");
    for job in jobs {
        assert!(
            job["title"].as_str().unwrap().contains("TITLE-MARK"),
            "{who}: {job}"
        );
        assert_eq!(job["phases"].as_array().unwrap().len(), 4, "{who}: {job}");
    }
    assert!(
        jobs.iter().any(|j| j["question"]
            .as_str()
            .is_some_and(|q| q.contains("QUESTION-MARK"))),
        "{who}: the question"
    );
    let sessions = list_of(replay, "session_list_resp", None, "sessions");
    assert_eq!(sessions.len(), 3, "{who}: every session, healthy or not");
    let focuses = list_of(replay, "focus_list_resp", None, "focuses");
    assert_eq!(focuses.len(), 3, "{who}");
    for f in focuses {
        assert!(
            f["session_summary"]
                .as_str()
                .is_some_and(|s| s.contains("SUMMARY-MARK")),
            "{who}: {f}"
        );
        assert_eq!(f["project_name"], "Widgets", "{who}: {f}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phone_and_an_ipad_are_told_everything_they_were_before() {
    let mut w = small_primary().await;
    // After a watch has read its snapshot, so nothing it trimmed is what the
    // daemon keeps.
    snapshot(&w.rig, &w.watch.token).await;

    let replay = phone_connect_replay(&w.rig, &w.viewer.token).await;
    assert_told_everything(&replay, "a phone");
    let ipad = w
        .rig
        .registry
        .redeem("iPad", DeviceKind::Ipad, None, None)
        .expect("an iPad record");
    let replay = phone_connect_replay(&w.rig, &ipad.token).await;
    assert_told_everything(&replay, "an iPad");

    // The primary's own jobs reach a phone live, every one, whole, and so does
    // a satellite's decision, with its words.
    let heard = read_until(&mut w.live, "the job list and the decision", |f| {
        f.iter()
            .any(|f| f["type"] == "mother_jobs" && f["host"].is_null())
            && holds(f, "decision_request", waiting::SAT)
    })
    .await;
    let decision = heard
        .iter()
        .find(|f| f["type"] == "decision_request" && f["request_id"] == "req-kobe")
        .expect("the satellite's decision");
    assert!(
        decision["prompt"].as_str().unwrap().contains("PROMPT-MARK"),
        "{decision}"
    );
    assert_eq!(decision["choices"].as_array().unwrap().len(), 2);
    let own = list_of(&heard, "mother_jobs", None, "jobs");
    assert_eq!(own.len(), 7);
    for job in own {
        assert!(
            job["title"].as_str().unwrap().contains("TITLE-MARK"),
            "{job}"
        );
    }
}
