//! What `POST /v1/watch/snapshot` carries: a watch is read through the same
//! paired session a phone is, in snapshot-only mode (`docs/device-watch.md`).
//!
//! Real daemon front end (`tests/support/ws_rig.rs`); a raw satellite
//! publishes what the primary keeps and replays (jobs, held-approval counts,
//! focus lists, session states), the primary's own focuses are set directly,
//! and a paired phone's own connect replay is the yardstick: **every frame of a
//! snapshot is a frame that phone's connect replay carries**, so a watch is
//! never shown what the phone would not be, and only the frame types the Kit
//! store needs for "Needs you" are kept.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use nostromo::ipc::device_sharing::{MarkCode, MarkReason};
use nostromo::ipc::devices::Egress;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::watch_http::WATCH_SNAPSHOT_FRAMES;
use serde_json::{json, Value};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;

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
            "focus_list_resp",
            "focus_registry_updated",
            "hosts",
            "mother_jobs",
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
        "device_act_offer",
        "device_watch_pairing",
        "devices",
        "perri_state",
        "welcome",
    ] {
        assert!(!list.contains(&never), "{never} is on the watch list");
    }
}

// ── disclosure by construction ────────────────────────────────────────────────

#[tokio::test]
async fn every_snapshot_frame_is_a_frame_the_phones_own_connect_replay_carries() {
    let label = marker("LBL");
    let w = world(vec![
        focus("own-1", Some(&label), Some("/code/own")),
        focus("own-2", None, None),
    ])
    .await;
    let phone: Vec<Value> = phone_connect_replay(&w.rig, &w.phone.token)
        .await
        .into_iter()
        .map(comparable)
        .collect();
    let snapshot = snapshot_frames(w.rig.ws_port, &w.watch.token).await;
    assert!(
        snapshot.len() >= 6,
        "a snapshot with something in it: {snapshot:#?}"
    );
    for frame in snapshot.into_iter().map(comparable) {
        assert!(
            phone.contains(&frame),
            "the watch was sent a frame the phone's replay does not carry: {frame}\nthe phone's: {phone:#?}"
        );
    }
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

    // A later one moves it on.
    tokio::time::sleep(Duration::from_millis(30)).await;
    snapshot_frames(rig.ws_port, &watch.token).await;
    let (again, _) = seen(&rig);
    assert!(
        again.unwrap() > last_seen,
        "a second snapshot did not update last_seen_at"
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
