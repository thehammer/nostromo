//! The privacy proof of the watch's snapshot, in the style of
//! `tests/approval_cards_privacy.rs`: one scenario with real daemons, markers
//! assembled at run time (the literals are nowhere in this file), one channel
//! asserted per `#[test]` so a failure names what leaked.
//!
//! The scenario: a primary; a **personal** satellite with a session that holds a
//! Bash approval whose command carries a marker, a focus whose label and working
//! folder carry markers; a **work**-egress satellite with a focus and a held
//! approval of its own carrying the same markers; a phone on Act that pairs a
//! watch through the real flow (signed request, code, `POST /v1/watch/pair`); and
//! that watch's `POST /v1/watch/snapshot`, with a plain phone's connect replay
//! beside it as the yardstick.
//!
//! The watch may be told: that an approval is held (a count per focus), the
//! focus list as a phone is told it (label of an ordinary personal session,
//! never a folder), and what a work host publishes (no label, no summary, no
//! real tag). It is never told the command, a folder, or a work host's words.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use nostromo::ipc::device_sharing::{MarkCode, MarkReason};
use watch::{focus, http_pair, http_snapshot, mint_watch, phone_connect_replay, types_of};

include!("support/act_world.rs");
include!("support/approvals_helpers.rs");

/// A marker assembled at run time.
fn marker(kind: &str) -> String {
    format!("{kind}{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// Time-dependent keys of the connected-host list are not compared.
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

struct Observed {
    /// The held command (personal and work hold the same one).
    command_marker: String,
    /// The labels and the working folder of the focuses.
    personal_label: String,
    work_label: String,
    /// The label of a session of the primary's own that its sharing rule withholds.
    held_label: String,
    folder: String,
    /// The watch's snapshot, and a plain phone's connect replay.
    snapshot: Vec<Value>,
    phone: Vec<Value>,
    /// The watch's token, as the pairing handed it over.
    token: String,
    /// Every log line of the process.
    logs: String,
    /// Control: the Mac app was shown the command.
    app_saw_command: bool,
}

async fn scenario() -> Observed {
    install_log_capture();
    let command_marker = marker("cmd");
    let (personal_label, work_label) = (marker("plabel"), marker("wlabel"));
    let (own_label, held_label) = (marker("olabel"), marker("hlabel"));
    let folder = format!("/Users/x/{}", marker("dir"));

    let mut w = World::new().await;
    // The personal satellite's focus has a label and a folder, and says so upstream.
    let personal = vec![focus(TAG, Some(&personal_label), Some(&folder))];
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(personal.clone());
    w.app
        .send(&ClientMsg::FocusRegistryPush { focuses: personal })
        .await;

    // The primary's own focuses: an ordinary one and one its sharing rule withholds.
    w.primary
        .session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![
            focus("own-1", Some(&own_label), Some(&folder)),
            focus("own-held", Some(&held_label), Some(&folder)),
        ]);
    w.primary
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag_for(
            "own-held",
            MarkReason::new(MarkCode::WorkItem, chrono::Utc::now()),
        );

    // A work satellite, with a focus of its own and a prompt of its own.
    let work = join_with(&w.primary, "wk", Egress::Work, true, &Opts::default()).await;
    let mut work_app = App::connect(&work.socket).await;
    let work_fake = spawn_fake_session(&work, "cody-w");
    let _work_guard = SatelliteSessions(Arc::clone(&work.session_mgr));
    let on_work = vec![focus("cody-w", Some(&work_label), Some(&folder))];
    work.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(on_work.clone());
    work_app
        .send(&ClientMsg::FocusRegistryPush { focuses: on_work })
        .await;

    // Both hold a Bash approval whose command carries the marker.
    let command = format!("echo {command_marker}");
    let wire = w.hold_bash("canary", &command).await;
    write_fixture(
        &work_fake,
        "canary_w",
        "Bash",
        json!({ "command": command, "description": "d" }),
        None,
    );
    say(&work, "cody-w", "please FIXTURE:canary_w");
    let _ = work_app.next_request().await;
    let app_saw_command = serde_json::to_string(&wire)
        .unwrap()
        .contains(&command_marker);

    // The watch is paired through the real flow: the Act phone signs, is given a
    // code, and the watch redeems it over HTTP.
    let nonce = fresh_nonce_for_world();
    let id = fresh_action_id();
    let proof = w
        .signer()
        .proof("pair_watch", "", "", nonce.as_bytes(), &id, w.now_ms());
    w.phone
        .conn
        .send(&ClientMsg::DeviceActPairWatch { nonce, proof })
        .await;
    let code = match w
        .phone
        .conn
        .next_matching("the watch code", |m| {
            matches!(m, ServerMsg::DeviceWatchPairing { .. })
        })
        .await
    {
        ServerMsg::DeviceWatchPairing { code, .. } => code,
        _ => unreachable!(),
    };
    let paired = http_pair(w.primary.ws_port, &code, "Watch").await;
    assert_eq!(paired.status, 200, "{}", paired.text());
    let token = paired.json()["token"].as_str().unwrap().to_string();

    // Wait until the primary holds the personal host's approval count, then read.
    let plain = w.primary.mint_device("Plain iPhone");
    let started = Instant::now();
    let snapshot = loop {
        let resp = http_snapshot(w.primary.ws_port, &token).await;
        assert_eq!(resp.status, 200, "{}", resp.text());
        let frames = resp.json()["frames"].as_array().unwrap().clone();
        let has_count = frames.iter().any(|f| {
            f["type"] == "approval_pending" && f["host"] == HOST && f["count"].as_u64() >= Some(1)
        });
        let has_work_focus = frames
            .iter()
            .any(|f| f["type"] == "focus_registry_updated" && f["host"] == "wk");
        if has_count && has_work_focus {
            break frames;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the primary never held the counts: {frames:#?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let phone = phone_connect_replay(&w.primary, &plain.token).await;
    Observed {
        command_marker,
        personal_label,
        work_label,
        held_label,
        folder,
        snapshot,
        phone,
        token,
        logs: captured_logs(),
        app_saw_command,
    }
}

fn fresh_nonce_for_world() -> String {
    URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes())
}

fn text(frames: &[Value]) -> String {
    serde_json::to_string(frames).unwrap()
}

// ── the command ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_held_approvals_command_is_never_in_a_watch_snapshot_nor_in_a_phones_replay() {
    let o = scenario().await;
    assert!(
        o.app_saw_command,
        "control: the held request carried the marker"
    );
    assert!(
        !text(&o.snapshot).contains(&o.command_marker),
        "the command reached the watch"
    );
    assert!(
        !text(&o.phone).contains(&o.command_marker),
        "control: nor does a phone's connect replay carry it"
    );
}

#[tokio::test]
async fn a_held_approval_is_only_a_count_per_focus_in_a_snapshot() {
    let o = scenario().await;
    let counts: Vec<&Value> = o
        .snapshot
        .iter()
        .filter(|f| f["type"] == "approval_pending")
        .collect();
    assert!(
        counts
            .iter()
            .any(|f| f["host"] == HOST && f["tag"] == TAG && f["count"].as_u64() >= Some(1)),
        "the held approval shows as a count: {counts:#?}"
    );
    for c in &counts {
        let keys: Vec<&str> = c.as_object().unwrap().keys().map(String::as_str).collect();
        for key in &keys {
            assert!(
                ["type", "tag", "count", "host", "devices_may_answer"].contains(key),
                "an approval_pending carries {key}: {c}"
            );
        }
        assert_ne!(c["devices_may_answer"], true, "{c}");
    }
    for ty in types_of(&o.snapshot) {
        assert!(
            !ty.contains("approval_request")
                && !ty.contains("approval_card")
                && !ty.contains("approval_stall")
                && ty != "session_turns",
            "a snapshot carried a {ty}"
        );
    }
}

// ── the folder, the labels ────────────────────────────────────────────────────

#[tokio::test]
async fn a_working_folder_is_never_in_a_watch_snapshot() {
    let o = scenario().await;
    let t = text(&o.snapshot);
    assert!(!t.contains(&o.folder), "a working folder reached the watch");
    assert!(
        !t.contains("project_path"),
        "a project_path reached the watch: {t}"
    );
}

#[tokio::test]
async fn a_work_hosts_focus_in_a_snapshot_carries_no_label_summary_folder_or_real_tag() {
    let o = scenario().await;
    let t = text(&o.snapshot);
    assert!(
        !t.contains(&o.work_label),
        "a work host's label reached the watch"
    );
    assert!(
        !t.contains("cody-w"),
        "a work host's real tag reached the watch"
    );
    let work_lists: Vec<&Value> = o.snapshot.iter().filter(|f| f["host"] == "wk").collect();
    assert!(
        !work_lists.is_empty(),
        "control: the work host is in the snapshot"
    );
    for frame in work_lists {
        let t = frame.to_string();
        for key in ["\"label\"", "\"session_summary\"", "\"project_path\""] {
            assert!(!t.contains(key), "a work host's frame carries {key}: {t}");
        }
    }
}

#[tokio::test]
async fn a_withheld_sessions_label_and_real_tag_are_never_in_a_watch_snapshot() {
    let o = scenario().await;
    let t = text(&o.snapshot);
    assert!(
        !t.contains(&o.held_label),
        "a withheld session's label reached the watch"
    );
    assert!(
        !t.contains("own-held"),
        "a withheld session's real tag reached the watch"
    );
    assert!(
        !text(&o.phone).contains(&o.held_label),
        "control: nor did it reach the phone"
    );
    // It is still listed, as agent and host only, under an opaque id.
    let list = o
        .snapshot
        .iter()
        .find(|f| f["type"] == "focus_list_resp" && f["host"].is_null())
        .expect("the primary's own focus list");
    assert_eq!(list["focuses"].as_array().unwrap().len(), 2, "{list}");
}

#[tokio::test]
async fn a_personal_sessions_label_reaches_a_watch_exactly_as_it_reaches_a_phone() {
    let o = scenario().await;
    let watch_has = text(&o.snapshot).contains(&o.personal_label);
    let phone_has = text(&o.phone).contains(&o.personal_label);
    assert_eq!(
        watch_has, phone_has,
        "the watch and the phone disagree about the label (watch {watch_has}, phone {phone_has})"
    );
}

#[tokio::test]
async fn every_snapshot_frame_of_the_real_scenario_is_in_the_phones_replay() {
    let o = scenario().await;
    let phone: Vec<Value> = o.phone.iter().cloned().map(comparable).collect();
    assert!(o.snapshot.len() >= 5, "{:#?}", o.snapshot);
    for frame in o.snapshot.iter().cloned().map(comparable) {
        assert!(
            phone.contains(&frame),
            "the watch was sent a frame the phone's replay does not carry: {frame}"
        );
    }
}

// ── the log ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_pairing_token_the_markers_and_the_command_are_in_no_log_line() {
    let o = scenario().await;
    assert!(
        o.logs.contains("watch snapshot served")
            && o.logs.contains("a watch pairing code was issued"),
        "control: the daemon logged the pairing and the snapshot, and this test can read its log"
    );
    assert!(!o.logs.contains(&o.token), "the watch token is in the log");
    assert!(
        !o.logs.contains(&token_hash(&o.token)),
        "the watch token's hash is in the log"
    );
    // INFO and above: nothing a snapshot carried.
    for line in o.logs.lines().filter(|l| {
        let t = l.trim_start();
        t.starts_with("INFO ") || t.starts_with("WARN ") || t.starts_with("ERROR ")
    }) {
        for secret in [&o.personal_label, &o.work_label, &o.folder] {
            assert!(
                !line.contains(secret.as_str()),
                "a focus's own words are in a log line: {line}"
            );
        }
        assert!(
            !line.contains(&o.command_marker),
            "the held command is in an INFO+ log line: {line}"
        );
    }
}
