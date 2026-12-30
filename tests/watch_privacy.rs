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
#[path = "support/watch_projection.rs"]
mod projection;
#[path = "support/watch_waiting.rs"]
mod waiting;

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
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: personal,
        })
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
        .send(&ClientMsg::FocusRegistryPush {
            schema: None,
            focuses: on_work,
        })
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
    // The device's own Act state and open offer are its own (a phone is told
    // its own right after `Welcome`), not something the phone's replay holds.
    let own_act = |f: &Value| {
        matches!(
            f["type"].as_str(),
            Some("device_act_state" | "device_act_offer")
        )
    };
    for frame in o
        .snapshot
        .iter()
        .filter(|f| !own_act(f))
        .cloned()
        .map(comparable)
    {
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

// ── what the primary itself holds ─────────────────────────────────────────────
//
// The primary's own jobs and held approvals are written into a snapshot through
// the same filter a live frame to a phone takes. A second scenario with only a
// primary: a session its sharing rule withholds holds an approval whose command
// carries a marker and queued a job; a built-in holds an approval; a job was
// queued from a work item; an ordinary session holds one too. A connected phone
// is the yardstick for what may be said.

struct OwnObserved {
    command_marker: String,
    held_tag: String,
    held_label: String,
    sens_job_title: String,
    focus_job_name: String,
    /// The watch's snapshot, and everything a phone connected beforehand was sent.
    snapshot: Vec<Value>,
    phone: Vec<Value>,
    /// Control: the broker holds the withheld session's request for the Mac, and
    /// the Mac would be shown the command.
    held_for_the_withheld_session: bool,
    app_saw_command: bool,
}

async fn own_state_scenario() -> OwnObserved {
    install_log_capture();
    let command_marker = marker("cmd");
    let held_tag = format!("held-{}", marker("tag"));
    let (held_label, own_label) = (marker("hlabel"), marker("olabel"));
    let (sens_job_title, focus_job_name) = (marker("sjob"), marker("fname"));

    let rig = Rig::new().await;
    let phone = rig.mint_device("iPhone");
    let watch = mint_watch(&rig, "Watch");
    {
        let mut mgr = rig.session_mgr.lock().unwrap();
        mgr.set_focus_registry(vec![
            focus("own-1", Some(&own_label), None),
            focus(&held_tag, Some(&held_label), None),
        ]);
        mgr.sensitive_tags().mark_tag_for(
            &held_tag,
            MarkReason::new(MarkCode::WorkItem, chrono::Utc::now()),
        );
        mgr.sensitive_tags().mark_job("j-sens");
    }
    let state = watch::PrimaryState::wire(&rig);
    let mut live = watch::live_phone(&rig, &phone.token).await;

    // Jobs: an ordinary one; one registered as work-derived; one queued by the
    // withheld session (its focus's name is what must not be read).
    let focus_job: nostromo::mother::MotherJob = serde_json::from_value(json!({
        "id": "j-focus", "state": "awaiting", "title": "an ordinary job",
        "nostromo": { "origin": {
            "kind": "focus", "focus_tag": held_tag,
            "name_snapshot": focus_job_name, "focus_name": focus_job_name,
        }},
    }))
    .unwrap();
    state.publish_jobs(
        &rig,
        vec![
            watch::awaiting_job("j-ok", "an ordinary job"),
            watch::awaiting_job("j-sens", &sens_job_title),
            focus_job,
        ],
    );
    // Approvals: the withheld session's, an ordinary one's, a built-in's; each
    // for a command that carries the marker.
    let command = format!("echo {command_marker}");
    state.hold(&held_tag, &command).await;
    state.hold("own-1", &command).await;
    state.hold("mother", &command).await;
    let app_saw_command = serde_json::to_string(&state.broker.snapshot())
        .unwrap()
        .contains(&command_marker);
    let held_for_the_withheld_session = state.held_on(&held_tag) == 1;

    let phone_frames = watch::read_until(&mut live, "the live frames", |frames| {
        frames
            .iter()
            .any(|f| f["type"] == "mother_jobs" && f["host"].is_null())
            && ["own-1", "mother"].iter().all(|tag| {
                frames
                    .iter()
                    .any(|f| f["type"] == "approval_pending" && f["tag"] == *tag)
            })
    })
    .await;
    let resp = http_snapshot(rig.ws_port, &watch.token).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let snapshot = resp.json()["frames"].as_array().unwrap().clone();
    OwnObserved {
        command_marker,
        held_tag,
        held_label,
        sens_job_title,
        focus_job_name,
        snapshot,
        phone: phone_frames,
        held_for_the_withheld_session,
        app_saw_command,
    }
}

fn of_the_primary<'a>(frames: &'a [Value], ty: &str) -> Vec<&'a Value> {
    frames
        .iter()
        .filter(|f| f["type"] == ty && f["host"].is_null())
        .collect()
}

fn without_seq(frame: &Value) -> Value {
    let mut f = frame.clone();
    if let Some(o) = f.as_object_mut() {
        o.remove("seq");
    }
    f
}

#[tokio::test]
async fn primary_a_withheld_sessions_approval_and_job_name_are_nothing_readable_in_a_snapshot() {
    let o = own_state_scenario().await;
    // Controls: the request is really held for the withheld session and the
    // Mac would be shown its command; the phone's own view holds the ordinary ones.
    assert!(o.held_for_the_withheld_session, "control");
    assert!(o.app_saw_command, "control: the Mac is shown the command");
    assert!(
        !of_the_primary(&o.phone, "mother_jobs").is_empty(),
        "control: the phone heard the job list"
    );
    let watch_text = text(&o.snapshot);
    let phone_text = text(&o.phone);
    for (what, secret) in [
        ("the held command", &o.command_marker),
        ("the withheld session's real tag", &o.held_tag),
        ("the withheld session's label", &o.held_label),
        ("a work-derived job's title", &o.sens_job_title),
        ("the withheld session's name on its job", &o.focus_job_name),
    ] {
        assert!(
            !watch_text.contains(secret.as_str()),
            "a snapshot carried {what}"
        );
        assert!(
            !phone_text.contains(secret.as_str()),
            "control: nor was the phone sent {what}"
        );
    }
    // The work-derived job is not listed at all; the withheld session's job is
    // listed with its name replaced, as the phone is told.
    let jobs: Vec<String> = of_the_primary(&o.snapshot, "mother_jobs")
        .iter()
        .flat_map(|f| f["jobs"].as_array().unwrap().iter())
        .map(|j| j["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!jobs.iter().any(|id| id == "j-sens"), "{jobs:?}");
    assert!(jobs.iter().any(|id| id == "j-ok"), "{jobs:?}");
}

#[tokio::test]
async fn primary_a_builtins_pending_approval_is_only_the_count_the_phone_is_given() {
    let o = own_state_scenario().await;
    assert!(o.app_saw_command, "control: the Mac is shown the command");
    let counts_of = |frames: &[Value]| -> Vec<Value> {
        let mut v: Vec<Value> = of_the_primary(frames, "approval_pending")
            .into_iter()
            .map(without_seq)
            .collect();
        v.sort_by_key(|f| f["tag"].to_string());
        v
    };
    let (watch_counts, phone_counts) = (counts_of(&o.snapshot), counts_of(&o.phone));
    let mother = |counts: &[Value]| counts.iter().find(|f| f["tag"] == "mother").cloned();
    let heard = mother(&phone_counts).expect("control: the phone is told a built-in's count");
    assert_eq!(heard["count"], 1);
    assert_eq!(
        mother(&watch_counts).as_ref(),
        Some(&heard),
        "the watch is told what the phone is told for a built-in's approval"
    );
    assert_eq!(
        watch_counts, phone_counts,
        "every approval count of the primary is as the phone has it"
    );
    for c in &watch_counts {
        for key in c.as_object().unwrap().keys() {
            assert!(
                ["type", "tag", "count", "host", "devices_may_answer"].contains(&key.as_str()),
                "an approval_pending carries {key}: {c}"
            );
        }
    }
    // Nothing else of an approval: the command, a card, a request.
    assert!(!text(&o.snapshot).contains(&o.command_marker));
    for ty in types_of(&o.snapshot) {
        assert!(
            !ty.contains("approval_request") && !ty.contains("approval_card"),
            "a snapshot carried a {ty}"
        );
    }
}

#[tokio::test]
async fn primary_the_primarys_job_list_in_a_snapshot_is_the_list_the_phone_was_sent() {
    let o = own_state_scenario().await;
    let lists_of = |frames: &[Value]| -> Vec<Value> {
        of_the_primary(frames, "mother_jobs")
            .into_iter()
            .map(without_seq)
            .collect()
    };
    let (watch_lists, phone_lists) = (lists_of(&o.snapshot), lists_of(&o.phone));
    assert_eq!(phone_lists.len(), 1, "control: {phone_lists:#?}");
    // The same jobs, and of each the part a watch reads.
    let read_by_a_watch: Vec<Value> = phone_lists
        .into_iter()
        .map(|f| projection::as_the_watch_reads_it(f, &[]))
        .collect();
    let watch_lists: Vec<Value> = watch_lists
        .into_iter()
        .map(projection::without_null_fields)
        .collect();
    assert_eq!(watch_lists, read_by_a_watch);
}

// ── "Waiting on you" on the wrist: no one is shown more than they may see ─────
//
// The watch's `push_waiting` is computed for the watch's own device id. It is
// never the companion phone's list lent out: what the phone may see and the
// watch may not stays out of the watch's list. The oracle for "what a phone's
// list would hold for this device id" is the engine's own list once the watch's
// id is registered for push the way a phone is (read after the snapshot).

mod waiting_lists {
    use super::rig::*;
    use super::waiting;
    use super::watch::{snapshot_frames, ActPhone, RawSat};
    use nostromo::ipc::devices::Egress;
    use nostromo::ipc::protocol::ServerMsg;
    use serde_json::{json, Value};
    use std::sync::Arc;

    struct Setup {
        rig: Rig,
        engine: Arc<nostromo::push::PushEngine>,
        sat: RawSat,
        phone: ActPhone,
        /// Watches of the phone: one the satellite accepts, one it does not.
        seen: Minted,
        unseen: Minted,
    }

    async fn setup() -> Setup {
        let rig = Rig::new().await;
        let engine = waiting::start_engine(&rig);
        let mut sat = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
        let phone = super::watch::act_phone(&rig, "iPhone");
        let phone_id = phone.minted.device_id.clone();
        waiting::register_for_push(&engine, &phone_id);
        let seen = waiting::paired_watch(&rig, Some(&phone_id));
        let unseen = waiting::paired_watch(&rig, Some(&phone_id));
        waiting::take_to_act(&rig, &seen.device_id);
        waiting::take_to_act(&rig, &unseen.device_id);
        waiting::publishes_sessions(&mut sat, &[waiting::TAG]).await;
        waiting::accepts(
            &rig,
            &mut sat,
            &[phone_id.as_str(), seen.device_id.as_str()],
        )
        .await;
        Setup {
            rig,
            engine,
            sat,
            phone,
            seen,
            unseen,
        }
    }

    async fn watch_list(s: &Setup, watch: &Minted) -> Value {
        let frames = snapshot_frames(s.rig.ws_port, &watch.token).await;
        let found = waiting::push_waiting_frames(&frames);
        assert_eq!(found.len(), 1, "{frames:?}");
        found[0].clone()
    }

    fn phone_list(s: &Setup) -> Value {
        serde_json::to_value(
            s.engine
                .waiting_at(&s.phone.minted.device_id, chrono::Utc::now()),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn an_approval_the_watch_may_not_see_is_absent_from_its_list_though_its_companion_may_see_it(
    ) {
        let mut s = setup().await;
        waiting::holds_approval(&mut s.sat, waiting::TAG, 1).await;
        waiting::wait_for_items(&s.engine, &s.phone.minted.device_id, 1).await;

        let phone = phone_list(&s);
        assert_eq!(phone["badge"], 1, "control: the companion is told: {phone}");
        let seen = watch_list(&s, &s.seen).await;
        assert_eq!(
            seen["badge"], 1,
            "control: a watch the host accepts is told: {seen}"
        );

        let unseen = watch_list(&s, &s.unseen).await;
        assert_eq!(unseen["badge"], 0, "{unseen}");
        assert!(unseen["items"].as_array().unwrap().is_empty(), "{unseen}");
        let text = unseen.to_string();
        assert!(
            !text.contains(waiting::TAG) && !text.contains(waiting::SAT),
            "the held session is named to a watch that may not see it: {text}"
        );
    }

    #[tokio::test]
    async fn a_session_the_host_does_not_share_is_in_nobodys_list_the_shared_one_is() {
        let mut s = setup().await;
        // `held-1` is on the satellite but not in the sessions it publishes.
        waiting::holds_approval(&mut s.sat, "held-1", 1).await;
        waiting::holds_approval(&mut s.sat, waiting::TAG, 1).await;
        waiting::wait_for_items(&s.engine, &s.phone.minted.device_id, 1).await;
        // Give the unshared one the time it would need to show up.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        for (who, list) in [
            ("the phone", phone_list(&s)),
            ("the watch", watch_list(&s, &s.seen).await),
        ] {
            assert_eq!(list["badge"], 1, "{who}: {list}");
            assert!(
                !list.to_string().contains("held-1"),
                "{who} was told of an unshared session: {list}"
            );
        }
    }

    #[tokio::test]
    async fn a_work_hosts_items_reach_the_watch_as_they_reach_a_phone_and_carry_none_of_its_words()
    {
        let mut s = setup().await;
        let words = format!("secret-{}", uuid::Uuid::new_v4().simple());
        let mut work = RawSat::connect(&s.rig, waiting::WORK_SAT, Egress::Work).await;
        // What a work host publishes: metadata only (a pseudonymous tag, no text,
        // fixed choice ids), and the closed fact that devices may answer.
        let metadata: ServerMsg = serde_json::from_value(json!({
            "type": "decision_request", "tag": "f-0a1b2c3d", "request_id": "req-work",
            "prompt": "", "choices": [{"id": "c0", "label": "", "is_default": false}],
            "host": waiting::WORK_SAT, "agent_class": "claudia", "devices_may_answer": true,
        }))
        .unwrap();
        work.publish(metadata).await;
        // A work host that sent its words: the primary drops the frame.
        let with_words: ServerMsg = serde_json::from_value(json!({
            "type": "decision_request", "tag": "w-1", "request_id": format!("req-{words}"),
            "prompt": format!("prompt {words}"), "detail": format!("detail {words}"),
            "choices": [{"id": "a", "label": format!("label {words}"), "is_default": true}],
            "host": waiting::WORK_SAT, "agent_class": "claudia", "devices_may_answer": true,
        }))
        .unwrap();
        work.publish(with_words).await;
        // An approval held on a work host: never a device's to see.
        waiting::holds_approval(&mut work, "f-0a1b2c3d", 1).await;
        waiting::holds_approval(&mut s.sat, waiting::TAG, 1).await;
        waiting::wait_for_items(&s.engine, &s.phone.minted.device_id, 2).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        let phone = phone_list(&s);
        let on_phone = phone["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "decision")
            .unwrap_or_else(|| panic!("control: the phone is told of the work decision: {phone}"))
            .clone();
        let watch = watch_list(&s, &s.seen).await;
        let on_wrist = watch["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "decision")
            .unwrap_or_else(|| panic!("the watch is told of the work decision: {watch}"))
            .clone();

        // What a work item is on the wrist is what it is on a phone.
        for field in [
            "item_ref",
            "kind",
            "host",
            "agent_class",
            "since",
            "deadline",
        ] {
            assert_eq!(on_wrist.get(field), on_phone.get(field), "{field}");
        }
        // And none of the work host's words, nor its session's name.
        let frames = snapshot_frames(s.rig.ws_port, &s.seen.token).await;
        let all = serde_json::to_string(&frames).unwrap();
        assert!(
            !all.contains(&words),
            "a work host's words are in a snapshot"
        );
        assert!(
            !watch.to_string().contains("f-0a1b2c3d"),
            "a work session's tag is in the waiting list: {watch}"
        );
        // The wrist counts what the phone counts (no approval of a work host).
        assert_eq!(
            watch["badge"], phone["badge"],
            "the wrist counts what the phone counts: {watch} vs {phone}"
        );
        assert_eq!(waiting::kinds_of(&watch), waiting::kinds_of(&phone));
    }

    #[tokio::test]
    async fn nothing_is_in_a_watchs_list_that_a_phone_list_for_that_device_id_would_not_hold() {
        let mut s = setup().await;
        s.rig
            .server
            .broadcast(waiting::primary_decision("req-primary"));
        waiting::holds_approval(&mut s.sat, waiting::TAG, 1).await;
        waiting::holds_approval(&mut s.sat, "held-1", 1).await;
        waiting::wait_for_items(&s.engine, &s.phone.minted.device_id, 2).await;

        for watch in [&s.seen, &s.unseen] {
            // What the snapshot says, from a watch the engine has no record of ...
            let on_wrist = watch_list(&s, watch).await;
            // ... against the same single filter for the same device id, once the
            // id is registered for push the way a phone is.
            waiting::register_for_push(&s.engine, &watch.device_id);
            let as_phone =
                serde_json::to_value(s.engine.waiting_at(&watch.device_id, chrono::Utc::now()))
                    .unwrap();
            assert_eq!(
                on_wrist["badge"], as_phone["badge"],
                "{on_wrist} vs {as_phone}"
            );
            assert_eq!(
                waiting::refs_of(&on_wrist),
                waiting::refs_of(&as_phone),
                "{on_wrist} vs {as_phone}"
            );
            assert_eq!(on_wrist["items"], as_phone["items"]);
        }
        // The two watches were told different things: the host accepts one only.
        let (a, b) = (
            watch_list(&s, &s.seen).await["badge"].as_u64().unwrap(),
            watch_list(&s, &s.unseen).await["badge"].as_u64().unwrap(),
        );
        assert!(a > b, "control: the accepted watch sees more ({a} vs {b})");
    }
}
