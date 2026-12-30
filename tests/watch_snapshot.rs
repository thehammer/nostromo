//! What `POST /v1/watch/snapshot` carries: a watch is read through the same
//! paired session a phone is, in snapshot-only mode (`docs/device-watch.md`).
//!
//! Real daemon front end (`tests/support/ws_rig.rs`); a raw satellite
//! publishes what the primary keeps and replays (jobs, held-approval counts,
//! focus lists, session states), the primary's own focuses are set directly,
//! and a paired phone is the yardstick: **the "needs you" frames of a snapshot
//! are the frames a connected phone holds for the same state** (its connect
//! replay together with what it was told live), so a watch is never shown what
//! the phone would not be, nor less of it, and only the frame types the Kit
//! store needs for "Needs you" are kept. The primary's own state (its Mother
//! jobs and the approvals it holds) is broadcast live and not retained, so a
//! snapshot reads it from the primary: see the `primary_` tests.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use nostromo::ipc::device_sharing::{MarkCode, MarkReason};
use nostromo::ipc::devices::Egress;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::watch_http::WATCH_SNAPSHOT_FRAMES;
use nostromo::ipc::ws::WsLimits;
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
use projection::{as_the_watch_reads_it, without_null_fields};

// ── fixtures ──────────────────────────────────────────────────────────────────

/// Markers assembled at run time: the literals are nowhere in this file.
fn marker(kind: &str) -> String {
    format!("{kind}{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

fn mother_job(id: &str) -> nostromo::mother::MotherJob {
    serde_json::from_value(json!({
        "id": id, "state": "awaiting", "title": "an ordinary job", "activity": "gate_hold",
    }))
    .expect("a MotherJob")
}

fn approval(tag: &str, host: &str, count: u32) -> ServerMsg {
    ServerMsg::ApprovalPending {
        tag: tag.into(),
        count: count as _,
        host: Some(host.into()),
        devices_may_answer: false,
        agent_class: None,
        repo: None,
        repo_owner: None,
    }
}

fn from_json(v: Value) -> ServerMsg {
    serde_json::from_value(v).expect("a ServerMsg")
}

/// What a personal satellite named `host` publishes, in the five retained
/// shapes plus two the watch does not keep.
async fn publish_personal(
    sat: &mut RawSat,
    host: &str,
    focuses: Vec<nostromo::ipc::protocol::FocusMeta>,
) {
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses,
        host: Some(host.into()),
    })
    .await;
    sat.publish(ServerMsg::MotherJobs {
        jobs: vec![mother_job("job-1"), mother_job("job-2")],
        host: Some(host.into()),
    })
    .await;
    sat.publish(approval("cody-1", host, 2)).await;
    sat.publish(from_json(json!({
        "type": "session_state", "tag": "cody-1", "state": "mid_turn", "host": host,
    })))
    .await;
    sat.publish(from_json(json!({
        "type": "session_bridge", "tag": "cody-1", "connected": true, "host": host,
    })))
    .await;
}

/// Wait until the primary has taken in what `sat` published: a phone's replay
/// shows its approval count.
async fn wait_for_replay_to_hold(rig: &Rig, token: &str, ty: &str) {
    let start = Instant::now();
    loop {
        let frames = phone_connect_replay(rig, token).await;
        if frames.iter().any(|f| f["type"] == ty) {
            return;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "the primary never replayed a {ty}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Zero out what is time-dependent: the connected-host list stamps when each
/// host connected and was last heard (`hosts`), so those two keys are not
/// compared; nothing else is normalised.
fn comparable(mut frame: Value) -> Value {
    // The device's own Act state carries the server's clock.
    if frame["type"] == "device_act_state" {
        frame["server_time_ms"] = Value::Null;
    }
    if frame["type"] == "hosts" {
        if let Some(hosts) = frame["hosts"].as_array_mut() {
            for h in hosts {
                h["last_seen"] = Value::Null;
                h["connected_since"] = Value::Null;
            }
        }
    }
    frame
}

struct World {
    rig: Rig,
    sat: RawSat,
    phone: Minted,
    watch: Minted,
}

async fn world(focuses: Vec<nostromo::ipc::protocol::FocusMeta>) -> World {
    let rig = Rig::new().await;
    let mut sat = RawSat::connect(&rig, "kobe", Egress::Personal).await;
    publish_personal(&mut sat, "kobe", vec![focus("cody-1", None, None)]).await;
    rig.session_mgr.lock().unwrap().set_focus_registry(focuses);
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    wait_for_replay_to_hold(&rig, &phone.token, "approval_pending").await;
    World {
        rig,
        sat,
        phone,
        watch,
    }
}

// ── the frame types ───────────────────────────────────────────────────────────

#[tokio::test]
async fn a_snapshot_keeps_only_the_listed_frame_types_and_the_phones_replay_has_more() {
    let w = world(vec![focus("own-1", None, None)]).await;
    let phone_frames = phone_connect_replay(&w.rig, &w.phone.token).await;
    let snapshot = snapshot_frames(w.rig.ws_port, &w.watch.token).await;

    // Control: the phone's replay holds frames of types the watch must not be given.
    let phone_types = types_of(&phone_frames);
    for dropped in [
        "session_state",
        "session_bridge",
        "welcome",
        "withheld",
        "pong",
    ] {
        assert!(
            phone_types.iter().any(|t| t == dropped),
            "control: the phone's replay should carry a {dropped}: {phone_types:?}"
        );
    }
    // The snapshot has none of them, or any other unlisted type.
    for ty in types_of(&snapshot) {
        assert!(
            WATCH_SNAPSHOT_FRAMES.contains(&ty.as_str()),
            "a {ty} frame is not on the watch list {WATCH_SNAPSHOT_FRAMES:?}"
        );
    }
    // And what the Kit store needs is there.
    let types = types_of(&snapshot);
    for needed in [
        "mother_jobs",
        "approval_pending",
        "focus_registry_updated",
        "focus_list_resp",
        "session_list_resp",
        "hosts",
    ] {
        assert!(
            types.iter().any(|t| t == needed),
            "no {needed} in {types:?}"
        );
    }
}

#[test]
fn the_watch_list_is_exactly_what_the_store_needs_and_names_no_text_bearing_frame() {
    let mut list: Vec<&str> = WATCH_SNAPSHOT_FRAMES.to_vec();
    list.sort_unstable();
    assert_eq!(
        list,
        vec![
            "approval_pending",
            "decision_request",
            "decision_resolved",
            "device_act_offer",
            "device_act_state",
            "focus_list_resp",
            "focus_registry_updated",
            "hosts",
            "mother_jobs",
            "push_waiting",
            "session_list_resp",
        ]
    );
    for never in [
        "session_turns",
        "session_turn_delta",
        "pane_content",
        "focus_layout",
        "fred_state",
        "teri_state",
        "approval_request",
        "session_approval_card",
        "device_act_result",
        "device_watch_pairing",
        "devices",
        "perri_state",
        "welcome",
    ] {
        assert!(!list.contains(&never), "{never} is on the watch list");
    }
}

// ── disclosure by construction ────────────────────────────────────────────────

/// The frames of the types a watch is given, in a form two sources can be
/// compared in: the connected-host times and a live frame's topic number are
/// dropped, and the order and repeats of arrival are not part of it.
fn watch_kind(frames: &[Value]) -> std::collections::BTreeSet<String> {
    frames
        .iter()
        .cloned()
        .map(comparable)
        .map(|mut f| {
            if let Some(o) = f.as_object_mut() {
                o.remove("seq");
            }
            f
        })
        .filter(|f| WATCH_SNAPSHOT_FRAMES.contains(&f["type"].as_str().unwrap_or("")))
        // The device's own Act state and offer are about the device, not about
        // what needs the operator: a phone's is not a watch's.
        .filter(|f| {
            !matches!(
                f["type"].as_str(),
                Some("device_act_state" | "device_act_offer")
            )
        })
        .map(|f| f.to_string())
        .collect()
}

fn of_primary<'a>(frames: &'a [Value], ty: &str) -> Vec<&'a Value> {
    frames
        .iter()
        .filter(|f| f["type"] == ty && f["host"].is_null())
        .collect()
}

#[tokio::test]
async fn the_needs_you_frames_of_a_snapshot_are_what_a_connected_phone_holds_for_the_same_state() {
    let label = marker("LBL");
    let w = world(vec![
        focus("own-1", Some(&label), Some("/code/own")),
        focus("own-2", None, None),
    ])
    .await;
    // The phone is connected before the primary's own state exists, as a phone
    // is: it hears that state as it changes, and holds the satellite's from its
    // connect replay.
    let primary = PrimaryState::wire(&w.rig);
    let mut phone = live_phone(&w.rig, &w.phone.token).await;
    primary.publish_jobs(
        &w.rig,
        vec![
            awaiting_job("own-job-1", "an ordinary job"),
            awaiting_job("own-job-2", "another ordinary job"),
        ],
    );
    primary.hold("own-1", "echo one").await;
    primary.hold("mother", "echo two").await;
    let held = read_until(&mut phone, "the primary's own frames", |frames| {
        of_primary(frames, "mother_jobs").len() == 1
            && ["own-1", "mother"].iter().all(|tag| {
                of_primary(frames, "approval_pending")
                    .iter()
                    .any(|f| f["tag"] == *tag)
            })
    })
    .await;
    let snapshot = snapshot_frames(w.rig.ws_port, &w.watch.token).await;

    // Control: the snapshot holds the satellite's frames and the primary's, so
    // this is not a comparison of two thin sets.
    assert_eq!(
        of_primary(&snapshot, "mother_jobs").len(),
        1,
        "{snapshot:#?}"
    );
    assert_eq!(
        of_primary(&snapshot, "approval_pending").len(),
        2,
        "{snapshot:#?}"
    );
    assert!(snapshot
        .iter()
        .any(|f| f["type"] == "approval_pending" && f["host"] == "kobe"));

    // A watch is sent the part of each of those frames it reads (no push engine
    // here, so no waiting item names a job).
    let read_by_a_watch: Vec<Value> = held
        .iter()
        .cloned()
        .map(|f| as_the_watch_reads_it(f, &[]))
        .collect();
    let sent: Vec<Value> = snapshot.into_iter().map(without_null_fields).collect();
    let (watch_has, phone_has) = (watch_kind(&sent), watch_kind(&read_by_a_watch));
    let only_watch: Vec<_> = watch_has.difference(&phone_has).collect();
    let only_phone: Vec<_> = phone_has.difference(&watch_has).collect();
    assert!(
        only_watch.is_empty() && only_phone.is_empty(),
        "the watch and a connected phone disagree about what needs the operator.\n\
         only the watch has: {only_watch:#?}\nonly the phone has: {only_phone:#?}"
    );
}

// ── what the primary itself holds ─────────────────────────────────────────────

#[tokio::test]
async fn primary_a_snapshot_carries_the_primarys_own_current_job_list_with_no_satellite_connected()
{
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let primary = PrimaryState::wire(&rig);

    primary.publish_jobs(&rig, vec![awaiting_job("wait-1", "needs a human")]);
    let snapshot = snapshot_frames(rig.ws_port, &watch.token).await;
    let lists = of_primary(&snapshot, "mother_jobs");
    assert_eq!(lists.len(), 1, "{snapshot:#?}");
    let jobs = lists[0]["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1, "{lists:#?}");
    assert_eq!(jobs[0]["id"], "wait-1");
    assert_eq!(jobs[0]["state"], "awaiting");
    assert!(
        snapshot
            .iter()
            .all(|f| f["host"].is_null() || f["type"] == "hosts"),
        "control: no satellite is connected: {snapshot:#?}"
    );

    // It is the current list: a newer one replaces it.
    primary.publish_jobs(&rig, vec![awaiting_job("wait-2", "needs a human too")]);
    let snapshot = snapshot_frames(rig.ws_port, &watch.token).await;
    let ids: Vec<_> = of_primary(&snapshot, "mother_jobs")
        .iter()
        .flat_map(|f| {
            f["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|j| j["id"].clone())
        })
        .collect();
    assert_eq!(ids, vec![json!("wait-2")], "{snapshot:#?}");

    // And when nothing is left the list is empty, not missing: the watch clears.
    primary.publish_jobs(&rig, vec![]);
    let snapshot = snapshot_frames(rig.ws_port, &watch.token).await;
    let lists = of_primary(&snapshot, "mother_jobs");
    assert_eq!(lists.len(), 1, "{snapshot:#?}");
    assert_eq!(lists[0]["jobs"], json!([]));
}

#[tokio::test]
async fn primary_a_snapshot_carries_the_count_of_approvals_the_primary_holds_for_each_focus() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    rig.session_mgr.lock().unwrap().set_focus_registry(vec![
        focus("own-1", None, None),
        focus("own-2", None, None),
        focus("own-3", None, None),
    ]);
    let primary = PrimaryState::wire(&rig);
    primary.hold("own-1", "echo a").await;
    primary.hold("own-1", "echo b").await;
    primary.hold("own-2", "echo c").await;
    // A built-in focus is only ever a count, like any other.
    primary.hold("mother", "echo d").await;

    let snapshot = snapshot_frames(rig.ws_port, &watch.token).await;
    let counts: std::collections::BTreeMap<String, u64> = of_primary(&snapshot, "approval_pending")
        .iter()
        .map(|f| {
            (
                f["tag"].as_str().unwrap().to_string(),
                f["count"].as_u64().unwrap(),
            )
        })
        .collect();
    let want: std::collections::BTreeMap<String, u64> = [("own-1", 2), ("own-2", 1), ("mother", 1)]
        .into_iter()
        .map(|(t, n)| (t.to_string(), n))
        .collect();
    assert_eq!(
        counts, want,
        "a focus with none held has no count; one with some has how many: {snapshot:#?}"
    );
    assert!(
        snapshot
            .iter()
            .all(|f| f["host"].is_null() || f["type"] == "hosts"),
        "control: no satellite is connected: {snapshot:#?}"
    );
}

#[tokio::test]
async fn primary_a_snapshot_of_a_primary_holding_nothing_carries_no_approval_count() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let _primary = PrimaryState::wire(&rig);
    let snapshot = snapshot_frames(rig.ws_port, &watch.token).await;
    assert!(
        of_primary(&snapshot, "approval_pending").is_empty(),
        "{snapshot:#?}"
    );
}

#[tokio::test]
async fn a_session_the_sharing_rule_withholds_is_agent_and_host_only_to_a_watch_as_to_a_phone() {
    let (label_kept, label_held, label_shell) = (marker("KEPT"), marker("HELD"), marker("SHELL"));
    let (path_kept, path_held) = (
        format!("/Users/x/{}", marker("kept")),
        format!("/Users/x/{}", marker("held")),
    );
    let w = world(vec![
        focus("cody-ok", Some(&label_kept), Some(&path_kept)),
        focus("cody-held", Some(&label_held), Some(&path_held)),
        focus("cody-shell", Some(&label_shell), None),
    ])
    .await;
    {
        let mgr = w.rig.session_mgr.lock().unwrap();
        let tags = mgr.sensitive_tags();
        tags.mark_tag_for("cody-held", MarkReason::new(MarkCode::WorkItem, Utc::now()));
        tags.mark_tag_for(
            "cody-shell",
            MarkReason::remote_shell(Some("production".into()), Utc::now()),
        );
    }
    let phone = phone_connect_replay(&w.rig, &w.phone.token).await;
    let snapshot = snapshot_frames(w.rig.ws_port, &w.watch.token).await;
    let phone_text = serde_json::to_string(&phone).unwrap();
    let watch_text = serde_json::to_string(&snapshot).unwrap();

    // Control: the phone is shown the ordinary session's label (so the watch's absence is the rule).
    assert!(phone_text.contains(&label_kept), "control: {phone_text}");
    for (what, secret) in [
        ("a withheld session's label", &label_held),
        ("a protected session's label", &label_shell),
        ("a withheld session's folder", &path_held),
        ("an ordinary session's folder", &path_kept),
    ] {
        assert!(
            !watch_text.contains(secret.as_str()),
            "the watch was sent {what}"
        );
        assert!(
            !phone_text.contains(secret.as_str()),
            "the phone was sent {what}"
        );
    }
    for real_tag in ["cody-held", "cody-shell"] {
        assert!(
            !watch_text.contains(real_tag),
            "the watch was sent a withheld session's real tag {real_tag}"
        );
    }
    // The withheld ones are still listed: as agent and host only, under an opaque id.
    let list: &Value = snapshot
        .iter()
        .find(|f| f["type"] == "focus_list_resp" && f["host"].is_null())
        .expect("the primary's own focus list");
    let focuses = list["focuses"].as_array().unwrap();
    assert_eq!(focuses.len(), 3, "{list}");
    let opaque: Vec<&Value> = focuses
        .iter()
        .filter(|f| f["tag"].as_str().is_some_and(|t| t.starts_with("focus-")))
        .collect();
    assert_eq!(opaque.len(), 2, "{list}");
    for f in opaque {
        assert!(f.get("label").is_none_or(Value::is_null), "{f}");
        assert!(f.get("session_summary").is_none_or(Value::is_null), "{f}");
        assert_eq!(f["display_name"], f["agent_name"], "{f}");
    }
}

#[tokio::test]
async fn a_snapshot_carries_no_working_folder_whatever_the_focus() {
    let path = format!("/Users/x/{}", marker("folder"));
    let w = world(vec![focus("own-1", Some("a label"), Some(&path))]).await;
    let text =
        serde_json::to_string(&snapshot_frames(w.rig.ws_port, &w.watch.token).await).unwrap();
    assert!(
        !text.contains(&path),
        "a working folder reached the watch: {text}"
    );
    assert!(!text.contains("project_path"), "{text}");
}

// ── seen, not connected ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_snapshot_marks_the_watch_seen_and_never_connected() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let seen = |rig: &Rig| {
        let (devices, _) = rig.registry.summaries(|id| rig.hub.is_connected(id));
        devices
            .into_iter()
            .find(|d| d.id == watch.device_id)
            .map(|d| (d.last_seen_at, d.connected))
            .unwrap()
    };
    assert_eq!(seen(&rig), (None, false));
    let before = Utc::now();
    snapshot_frames(rig.ws_port, &watch.token).await;
    let (last_seen, connected) = seen(&rig);
    let last_seen = last_seen.expect("last_seen_at was set by the snapshot");
    assert!(
        last_seen >= before - chrono::Duration::seconds(1),
        "{last_seen} vs {before}"
    );
    assert!(!connected, "a snapshot is not a live connection");
    assert!(!rig.hub.is_connected(&watch.device_id));

    // A later one moves it on. (Taken after the first one answered: only the
    // second snapshot's own touch can make it this late.)
    let before_second = Utc::now();
    snapshot_frames(rig.ws_port, &watch.token).await;
    let (again, _) = seen(&rig);
    let again = again.unwrap();
    assert!(
        again >= before_second && again > last_seen,
        "a second snapshot did not update last_seen_at ({again} vs {before_second})"
    );
}

// ── completion is the replay's end, not a delay ───────────────────────────────

/// Hold the session manager's lock for `hold` from another thread: everything in
/// the snapshot's replay that asks the session manager waits, so the replay
/// takes at least that long, from outside.
fn hold_session_manager(rig: &Rig, hold: Duration) -> std::thread::JoinHandle<()> {
    let mgr = Arc::clone(&rig.session_mgr);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let guard = mgr.lock().unwrap_or_else(|e| e.into_inner());
        ready_tx.send(()).unwrap();
        std::thread::sleep(hold);
        drop(guard);
    });
    ready_rx.recv().unwrap();
    handle
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_replay_still_completes_with_the_full_set_never_cut_by_a_timer() {
    let rig = Rig::new().await;
    let mut sat = RawSat::connect(&rig, "kobe", Egress::Personal).await;
    // A lot to replay: a hundred held-approval counts and as many focuses.
    const N: usize = 100;
    for n in 0..N {
        sat.publish(approval(&format!("cody-{n}"), "kobe", 1)).await;
    }
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses: (0..N)
            .map(|n| focus(&format!("cody-{n}"), None, None))
            .collect(),
        host: Some("kobe".into()),
    })
    .await;
    rig.session_mgr.lock().unwrap().set_focus_registry(
        (0..N)
            .map(|n| focus(&format!("own-{n}"), None, None))
            .collect(),
    );
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    // Let the primary take it all in before the measured snapshot.
    let start = Instant::now();
    loop {
        let phone_frames = phone_connect_replay(&rig, &phone.token).await;
        let held = phone_frames
            .iter()
            .filter(|f| f["type"] == "approval_pending")
            .count();
        if held == N {
            break;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "the primary held {held} of {N}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The unhindered snapshot, for what the full set is.
    let full = snapshot_frames(rig.ws_port, &watch.token).await;
    let count = |frames: &[Value], ty: &str| frames.iter().filter(|f| f["type"] == ty).count();
    assert_eq!(count(&full, "approval_pending"), N);
    let focus_list = full
        .iter()
        .find(|f| f["type"] == "focus_list_resp" && f["host"].is_null())
        .unwrap();
    assert_eq!(focus_list["focuses"].as_array().unwrap().len(), N);

    // The same, while the replay is made to take over 700 ms.
    let held = hold_session_manager(&rig, Duration::from_millis(700));
    let started = Instant::now();
    let slow = snapshot_frames(rig.ws_port, &watch.token).await;
    let took = started.elapsed();
    held.join().unwrap();
    assert!(
        took >= Duration::from_millis(500),
        "control: the replay was not slowed ({took:?}), so this test proves nothing"
    );
    assert_eq!(
        count(&slow, "approval_pending"),
        N,
        "a slow replay lost frames"
    );
    assert_eq!(
        types_of(&slow),
        types_of(&full),
        "a slow replay is a different snapshot from a fast one"
    );
    assert_eq!(
        slow.iter().cloned().map(comparable).collect::<Vec<_>>(),
        full.iter().cloned().map(comparable).collect::<Vec<_>>(),
        "a slow replay is a different snapshot from a fast one"
    );
}

/// A snapshot whose session cannot finish within the limit is answered 503, and
/// the session task is ended rather than waited for: it would otherwise stay
/// blocked writing into a pipe nobody reads any more, and the request with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_its_session_cannot_finish_in_time_is_503_snapshot_unavailable_and_never_hangs()
{
    const N: usize = 60;
    // A pipe far smaller than the snapshot, and a limit short of how long the
    // session is held up below.
    let rig = Rig::with_limits(WsLimits {
        watch_snapshot_limit: Duration::from_millis(500),
        watch_snapshot_buffer: 1024,
        ..Default::default()
    })
    .await;
    let mut sat = RawSat::connect(&rig, "kobe", Egress::Personal).await;
    for n in 0..N {
        sat.publish(approval(&format!("cody-{n}"), "kobe", 1)).await;
    }
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    let start = Instant::now();
    loop {
        let held = phone_connect_replay(&rig, &phone.token)
            .await
            .iter()
            .filter(|f| f["type"] == "approval_pending")
            .count();
        if held == N {
            break;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "the primary held {held} of {N}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Control: with the time, the whole snapshot goes through a pipe that small.
    let full = snapshot_frames(rig.ws_port, &watch.token).await;
    assert_eq!(
        full.iter()
            .filter(|f| f["type"] == "approval_pending")
            .count(),
        N
    );
    assert!(
        serde_json::to_string(&full).unwrap().len() > 4 * 1024,
        "control: the snapshot is much bigger than its pipe"
    );

    // The session is held up for three times the limit.
    let held = hold_session_manager(&rig, Duration::from_millis(1500));
    let resp = tokio::time::timeout(
        Duration::from_secs(10),
        http_snapshot(rig.ws_port, &watch.token),
    )
    .await
    .expect("the snapshot hung instead of being answered");
    held.join().unwrap();
    assert_eq!(resp.status, 503, "{}", resp.text());
    assert_eq!(resp.json(), json!({"error": "snapshot_unavailable"}));
    assert!(
        resp.text()
            .starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "{}",
        resp.text()
    );

    // The daemon is as it was: the next snapshot is the whole one.
    let again = snapshot_frames(rig.ws_port, &watch.token).await;
    assert_eq!(
        again.into_iter().map(comparable).collect::<Vec<_>>(),
        full.into_iter().map(comparable).collect::<Vec<_>>()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_snapshots_each_complete_with_the_same_frames() {
    let w = world(vec![focus("own-1", None, None)]).await;
    let port = w.rig.ws_port;
    let tokens: Vec<String> = (0..6)
        .map(|n| mint_watch(&w.rig, &format!("W{n}")).token)
        .collect();
    let runs = futures::future::join_all(tokens.iter().map(|t| snapshot_frames(port, t))).await;
    let first: Vec<Value> = runs[0].iter().cloned().map(comparable).collect();
    assert!(first.len() >= 6);
    for run in &runs[1..] {
        assert_eq!(
            run.iter().cloned().map(comparable).collect::<Vec<_>>(),
            first
        );
    }
}

/// The text of `async fn snapshot` in `src/ipc/watch_http.rs`, without comments.
fn snapshot_fn_source() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/ipc/watch_http.rs");
    let src = std::fs::read_to_string(path).expect("watch_http.rs");
    let start = src
        .find("async fn snapshot(")
        .expect("`async fn snapshot` in watch_http.rs");
    let rest = &src[start..];
    // The function is followed by the `// ── addresses` section.
    let end = rest
        .find("// ── addresses")
        .expect("the section after the snapshot function");
    rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_snapshot_function_decides_nothing_by_sleeping() {
    let body = snapshot_fn_source();
    assert!(
        body.contains("handle_client"),
        "found the wrong function: {body}"
    );
    assert!(
        body.contains("read_frame"),
        "found the wrong function: {body}"
    );
    for banned in [
        "sleep(",
        "sleep_until",
        "tokio::time::interval",
        "Duration::from_millis",
    ] {
        assert!(
            !body.contains(banned),
            "the snapshot function uses `{banned}`: completion must be the replay's end, not a delay"
        );
    }
}

// ── a snapshot is not a live connection ───────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_does_not_register_itself_as_a_live_connection_of_the_device() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let rig = Rig::new().await;
    // A watch may make 30 requests a minute: several watches share the run.
    let watches: Vec<Minted> = (0..4).map(|n| mint_watch(&rig, &format!("W{n}"))).collect();
    let phone = rig.mint_device("iPhone");
    let secret = marker("LIVE");
    let told = || ServerMsg::MotherJobs {
        jobs: vec![awaiting_job(&format!("job-{secret}"), "a job")],
        host: None,
    };

    // Control: what the hub sends to a device reaches a live connection of that
    // device, so it would reach a snapshot that had registered itself as one.
    let mut live = live_phone(&rig, &phone.token).await;
    rig.hub.send_to_device(&phone.device_id, told());
    let heard = read_until(&mut live, "what the hub sent the phone", |frames| {
        frames.iter().any(|f| f.to_string().contains(&secret))
    })
    .await;
    assert!(!heard.is_empty());

    // Something is sent to the watch's device without pause while snapshots run.
    // A snapshot that attached itself would be sent it between its attach and
    // its end; nothing may reach it, and the live phone's attach is its own.
    let stop = Arc::new(AtomicBool::new(false));
    let sender = {
        let ids: Vec<String> = watches.iter().map(|w| w.device_id.clone()).collect();
        let (hub, stop) = (Arc::clone(&rig.hub), Arc::clone(&stop));
        let msg = told();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                for id in &ids {
                    hub.send_to_device(id, msg.clone());
                }
                std::thread::yield_now();
            }
        })
    };
    for n in 1..=40 {
        let frames = snapshot_frames(rig.ws_port, &watches[n % watches.len()].token).await;
        let text = serde_json::to_string(&frames).unwrap();
        if text.contains(&secret) {
            stop.store(true, Ordering::Relaxed);
            sender.join().unwrap();
            panic!("snapshot {n} was sent what the hub sends a live connection of the device: a snapshot registered itself as one");
        }
    }
    stop.store(true, Ordering::Relaxed);
    sender.join().unwrap();
    assert!(watches.iter().all(|w| !rig.hub.is_connected(&w.device_id)));
}

// ── nothing of a snapshot is logged ───────────────────────────────────────────

/// Log lines at INFO, WARN or ERROR (the capture has no timestamps; the level
/// starts the line).
fn lines_at_info_or_above(logs: &str) -> Vec<&str> {
    logs.lines()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with("INFO ") || t.starts_with("WARN ") || t.starts_with("ERROR ")
        })
        .collect()
}

#[tokio::test]
async fn nothing_from_a_snapshot_is_logged_at_info_or_above() {
    let (label, folder) = (marker("LOGLBL"), format!("/Users/x/{}", marker("logdir")));
    let w = world(vec![focus("own-1", Some(&label), Some(&folder))]).await;
    // Both of the primary's own and the satellite's.
    let sat_label = marker("SATLBL");
    let mut sat = w.sat;
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses: vec![focus("cody-9", Some(&sat_label), Some(&folder))],
        host: Some("kobe".into()),
    })
    .await;
    wait_for_replay_to_hold(&w.rig, &w.phone.token, "focus_registry_updated").await;
    let frames = snapshot_frames(w.rig.ws_port, &w.watch.token).await;
    let body = serde_json::to_string(&frames).unwrap();
    assert!(
        body.contains(&label),
        "control: the label is in the snapshot itself"
    );

    let logs = captured_logs();
    let high = lines_at_info_or_above(&logs);
    assert!(
        high.iter().any(|l| l.contains("watch snapshot served")),
        "control: the snapshot was logged, and this test can read the log"
    );
    for secret in [&label, &sat_label, &folder] {
        for line in &high {
            assert!(
                !line.contains(secret.as_str()),
                "a snapshot's content is in a log line: {line}"
            );
        }
    }
    // What is logged is a count and an id.
    let line = high
        .iter()
        .find(|l| l.contains("watch snapshot served"))
        .unwrap();
    assert!(line.contains("frames="), "{line}");
    assert!(!line.contains(&w.watch.token), "{line}");
}

#[tokio::test]
async fn an_empty_primary_still_answers_a_snapshot_with_the_two_lists() {
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Watch");
    let frames = snapshot_frames(rig.ws_port, &watch.token).await;
    let types = types_of(&frames);
    assert!(types.iter().any(|t| t == "focus_list_resp"), "{types:?}");
    assert!(types.iter().any(|t| t == "session_list_resp"), "{types:?}");
    for ty in &types {
        assert!(WATCH_SNAPSHOT_FRAMES.contains(&ty.as_str()), "{ty}");
    }
}

// ── "Waiting on you": the push engine's list, computed for the watch ──────────
//
// A watch has no push registration, so its snapshot session never holds a
// `push_waiting`. The primary computes one for it: the filter a phone's list
// goes through, under the watch's own id, with the settings of the phone that
// paired it (its companion) or the defaults. The yardstick is that companion's
// own list, read from the engine at the same instant.

struct Waiter {
    rig: Rig,
    /// Kept so the satellite stays connected.
    _sat: RawSat,
    engine: Arc<nostromo::push::PushEngine>,
    phone: ActPhone,
    watch: Minted,
}

/// A primary with the engine; a personal satellite holding one approval a device
/// may answer; an Act phone the satellite accepts; and a watch (Act, and accepted
/// by the satellite when `watch_accepted`) paired from that phone's code when
/// `companion`, from a Mac's otherwise.
async fn waiter(companion: bool, watch_accepted: bool, holds: bool) -> Waiter {
    let rig = Rig::new().await;
    let engine = waiting::start_engine(&rig);
    let mut sat = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
    let phone = act_phone(&rig, "iPhone");
    waiting::register_for_push(&engine, &phone.minted.device_id);
    let watch = waiting::paired_watch(&rig, companion.then_some(phone.minted.device_id.as_str()));
    waiting::take_to_act(&rig, &watch.device_id);

    waiting::publishes_sessions(&mut sat, &[waiting::TAG]).await;
    let mut accepted = vec![phone.minted.device_id.as_str()];
    if watch_accepted {
        accepted.push(watch.device_id.as_str());
    }
    waiting::accepts(&rig, &mut sat, &accepted).await;
    if holds {
        waiting::holds_approval(&mut sat, waiting::TAG, 1).await;
        waiting::wait_for_items(&engine, &phone.minted.device_id, 1).await;
    }
    Waiter {
        rig,
        _sat: sat,
        engine,
        phone,
        watch,
    }
}

impl Waiter {
    async fn watch_list(&self) -> Value {
        let frames = snapshot_frames(self.rig.ws_port, &self.watch.token).await;
        let found = waiting::push_waiting_frames(&frames);
        assert_eq!(found.len(), 1, "exactly one push_waiting: {frames:?}");
        found[0].clone()
    }

    /// The companion's own list, as the engine tells the phone.
    fn phone_list(&self) -> Value {
        let msg = self
            .engine
            .waiting_at(&self.phone.minted.device_id, Utc::now());
        serde_json::to_value(msg).unwrap()
    }
}

#[tokio::test]
async fn the_wrist_count_is_the_companion_phones_own_waiting_badge_with_the_same_items() {
    let w = waiter(true, true, true).await;
    let phone = w.phone_list();
    assert_eq!(
        phone["badge"], 1,
        "control: the phone is told of the approval"
    );

    let watch = w.watch_list().await;
    assert_eq!(watch["type"], "push_waiting");
    assert_eq!(watch["badge"], phone["badge"], "{watch} vs {phone}");
    assert_eq!(waiting::refs_of(&watch), waiting::refs_of(&phone));
    assert_eq!(waiting::kinds_of(&watch), vec!["approval"]);
    assert_eq!(
        watch["items"].as_array().unwrap().len() as u64,
        watch["badge"].as_u64().unwrap(),
        "the badge counts the items listed"
    );
}

#[tokio::test]
async fn the_snapshot_ends_with_exactly_one_push_waiting_with_items_and_without() {
    for holds in [true, false] {
        let w = waiter(true, true, holds).await;
        let frames = snapshot_frames(w.rig.ws_port, &w.watch.token).await;
        let types = types_of(&frames);
        assert_eq!(
            types.iter().filter(|t| *t == "push_waiting").count(),
            1,
            "holds={holds}: {types:?}"
        );
        assert_eq!(
            types.last().map(String::as_str),
            Some("push_waiting"),
            "holds={holds}: {types:?}"
        );
        let last = frames.last().unwrap();
        assert_eq!(last["badge"], u32::from(holds), "holds={holds}");
        // Everything before it is still what the watch list allows.
        for ty in &types {
            assert!(WATCH_SNAPSHOT_FRAMES.contains(&ty.as_str()), "{ty}");
        }
    }
}

#[tokio::test]
async fn a_primary_without_the_push_engine_adds_no_push_waiting() {
    let rig = Rig::new().await;
    assert!(rig.server.hub_slot().push().is_none(), "control: no engine");
    let watch = mint_watch(&rig, "Watch");
    let frames = snapshot_frames(rig.ws_port, &watch.token).await;
    assert!(
        waiting::push_waiting_frames(&frames).is_empty(),
        "a count was invented with no engine to count: {frames:?}"
    );
}

#[tokio::test]
async fn the_companions_kind_switches_apply_to_the_watch() {
    use nostromo::push::wire::{PushKinds, PushPrefs};
    let w = waiter(true, true, true).await;
    // A held decision of the primary's own: the phone and the watch are both told.
    w.rig.server.broadcast(waiting::primary_decision("req-1"));
    waiting::wait_for_items(&w.engine, &w.phone.minted.device_id, 2).await;

    let all_on = w.watch_list().await;
    assert_eq!(all_on["badge"], 2, "{all_on}");
    assert_eq!(waiting::kinds_of(&all_on), vec!["approval", "decision"]);
    assert_eq!(waiting::refs_of(&all_on), waiting::refs_of(&w.phone_list()));

    // The phone's owner turns decisions off: the wrist count drops them, as the
    // phone's badge does.
    waiting::set_prefs(
        &w.engine,
        &w.phone.minted.device_id,
        PushPrefs {
            kinds: PushKinds {
                decision: false,
                ..PushKinds::default()
            },
            ..PushPrefs::default()
        },
    );
    let phone = w.phone_list();
    assert_eq!(phone["badge"], 1, "control: the phone dropped it: {phone}");
    let no_decisions = w.watch_list().await;
    assert_eq!(no_decisions["badge"], phone["badge"], "{no_decisions}");
    assert_eq!(waiting::kinds_of(&no_decisions), vec!["approval"]);
    assert_eq!(waiting::refs_of(&no_decisions), waiting::refs_of(&phone));

    // And approvals too.
    waiting::set_prefs(
        &w.engine,
        &w.phone.minted.device_id,
        PushPrefs {
            kinds: PushKinds {
                decision: false,
                approval: false,
                ..PushKinds::default()
            },
            ..PushPrefs::default()
        },
    );
    let nothing = w.watch_list().await;
    assert_eq!(nothing["badge"], 0, "{nothing}");
    assert!(nothing["items"].as_array().unwrap().is_empty(), "{nothing}");
}

#[tokio::test]
async fn a_watch_with_no_companion_counts_approvals_and_every_kind_on() {
    use nostromo::push::wire::{PushKinds, PushPrefs};
    let w = waiter(false, true, true).await;
    w.rig.server.broadcast(waiting::primary_decision("req-1"));
    waiting::wait_for_items(&w.engine, &w.phone.minted.device_id, 2).await;
    // Some other phone has switched decisions off: it is not this watch's.
    let other = w.rig.mint_device("Someone else's iPhone");
    waiting::register_for_push(&w.engine, &other.device_id);
    waiting::set_prefs(
        &w.engine,
        &other.device_id,
        PushPrefs {
            kinds: PushKinds {
                decision: false,
                approval: false,
                ..PushKinds::default()
            },
            ..PushPrefs::default()
        },
    );

    let watch = w.watch_list().await;
    assert_eq!(watch["badge"], 2, "{watch}");
    assert_eq!(waiting::kinds_of(&watch), vec!["approval", "decision"]);
}

#[tokio::test]
async fn a_companion_that_is_revoked_or_never_registered_leaves_the_watch_on_defaults() {
    use nostromo::ipc::devices::RevokedBy;
    use nostromo::push::wire::{PushKinds, PushPrefs};

    // Revoked: its switches no longer speak for the watch.
    let w = waiter(true, true, true).await;
    w.rig.server.broadcast(waiting::primary_decision("req-1"));
    waiting::wait_for_items(&w.engine, &w.phone.minted.device_id, 2).await;
    waiting::set_prefs(
        &w.engine,
        &w.phone.minted.device_id,
        PushPrefs {
            kinds: PushKinds {
                decision: false,
                approval: false,
                ..PushKinds::default()
            },
            ..PushPrefs::default()
        },
    );
    assert_eq!(
        w.watch_list().await["badge"],
        0,
        "control: the switches apply"
    );
    w.rig
        .registry
        .revoke(&w.phone.minted.device_id, RevokedBy::Operator)
        .unwrap();
    let after = w.watch_list().await;
    assert_eq!(
        after["badge"], 2,
        "a revoked phone's switches still apply: {after}"
    );

    // Never registered for push: there is no record to take settings from.
    let rig = Rig::new().await;
    let engine = waiting::start_engine(&rig);
    let mut sat = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
    let silent_phone = act_phone(&rig, "iPhone that never registered");
    let watch = waiting::paired_watch(&rig, Some(&silent_phone.minted.device_id));
    waiting::take_to_act(&rig, &watch.device_id);
    waiting::publishes_sessions(&mut sat, &[waiting::TAG]).await;
    waiting::accepts(&rig, &mut sat, &[watch.device_id.as_str()]).await;
    waiting::holds_approval(&mut sat, waiting::TAG, 1).await;
    // (No phone to poll: the watch's own list is what the engine holds for it.)
    rig.server.broadcast(waiting::primary_decision("req-1"));
    Rig::wait_until(
        "the engine to hold the approval for the watch",
        || match engine.waiting_for_watch(&watch.device_id, None, Utc::now()) {
            ServerMsg::PushWaiting { items, .. } => items.len() >= 2,
            _ => false,
        },
    )
    .await;
    let frames = snapshot_frames(rig.ws_port, &watch.token).await;
    let list = waiting::push_waiting_frames(&frames);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["badge"], 2, "{}", list[0]);
}
