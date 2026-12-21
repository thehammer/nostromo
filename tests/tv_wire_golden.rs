//! The golden frames of Apple TV pairing: the two HTTP replies a TV decodes and
//! the six frames the approver (the CLI, the Mac app) sends and reads.
//!
//! `tests/fixtures/tv/*.json` is the exact bytes serde produces for the values
//! built below, so a Swift (tvOS) test and the Mac app's tests can read the same
//! files and never edit them by hand: after an intended change to the wire
//! shape, regenerate them with
//!
//!   UPDATE_GOLDEN=1 cargo test --test tv_wire_golden
//!
//! and review the diff (the TV and the Mac app must still decode them).
//!
//! * `pair-start-response.json`, `pair-poll-approved.json` (and `-no-pin`) are
//!   the daemon's own `tv_http` types, which the daemon's handlers serialise
//!   for the real reply; a last test drives a real daemon over HTTP and checks
//!   its replies carry exactly the fields the goldens do.
//! * `client-device-tv-*.json` are what the approver SENDS (`ClientMsg`).
//! * `frame-device-tv-*.json` are what it must DECODE (`ServerMsg`). Wherever
//!   the daemon has a code path that produces a frame, the fixture is that
//!   frame: a real `DeviceHub` is driven through a request, a listing, an
//!   approval, a denial and two refusals. Only the wall-clock time and the
//!   random ids are replaced by fixed placeholders (their shape is asserted
//!   first, so a change in shape still fails); the change broadcast has no
//!   code path of its own here and is written by hand.
//!
//! * `wall-names.json`, `wall-counts.json`, `wall-privacy.json`, `wall-details.json`
//!   and `wall-unchanged.json` are the two answers of `POST /v1/tv/wall`
//!   (`docs/device-tv.md` T5), written by the daemon's own `TvWall` and
//!   `Unchanged` types: the walls are what `tv_wall::build` makes of a canned
//!   view (hosts `host-a` the primary, `host-b`, `host-c`, `host-d` offline), with
//!   a fixed clock and a fixed tile salt so the opaque ids and the rev are
//!   stable. A last test drives a real daemon's route and checks its answer has
//!   the golden's fields and types.
//!
//! Placeholders only: nothing here is a real host, token, secret or key.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::ipc::device_hub::{DeviceHub, Dispatched};
use nostromo::ipc::devices::{DeviceKind, DeviceRegistry, Level, TvProfile};
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};
use nostromo::ipc::tv_http::{PairStartResponse, PollApproved, PrimaryInfo};
use nostromo::ipc::tv_wall::{self, HostStates, SatelliteState, TvWall, Unchanged};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::mpsc;

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;

const REQUEST_ID: &str = "pair_abcdefghij";
const CODE: &str = "123456";
/// 32 placeholder bytes, base64url without padding (43 characters).
const POLL_SECRET: &str = "cGxhY2Vob2xkZXItcG9sbC1zZWNyZXQtMzItYnl0ZXM";
const TOKEN: &str = "cGxhY2Vob2xkZXItdHYtdG9rZW4tZm9yLWdvbGRlbiE";
const PIN: &str = "sha256/cGxhY2Vob2xkZXItdGxzLWtleS1oYXNoLTMyLWJ5dGU";
const DEVICE_ID: &str = "dev_abcdefghijkl";
const EXPIRES_AT_MS: i64 = 1_795_000_300_000;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tv")
}

/// Pretty JSON with a trailing newline: the committed form.
fn rendered<T: serde::Serialize>(msg: &T) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test tv_wire_golden")
    })
}

fn check<T: serde::Serialize>(name: &str, msg: &T) {
    let want = rendered(msg);
    if updating() {
        std::fs::create_dir_all(dir()).unwrap();
        std::fs::write(dir().join(name), &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = read(name);
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 cargo test --test tv_wire_golden and check the \
         tvOS and Mac fixture tests still pass.\n--- committed:\n{have}\n--- produced:\n{want}"
    );
}

// ── the two HTTP replies ──────────────────────────────────────────────────────

fn start_response() -> PairStartResponse {
    PairStartResponse {
        request_id: REQUEST_ID.into(),
        code: CODE.into(),
        poll_secret: POLL_SECRET.into(),
        expires_at_ms: EXPIRES_AT_MS,
    }
}

fn approved(pin: Option<&str>) -> PollApproved {
    PollApproved {
        state: "approved".into(),
        device_id: DEVICE_ID.into(),
        token: TOKEN.into(),
        primary: PrimaryInfo {
            name: "Example Mac".into(),
            port: 8443,
            addresses: vec!["192.0.2.10".into()],
        },
        pin: pin.map(str::to_string),
    }
}

// Bites: a renamed, added, removed or retyped field of either reply (the tvOS app decodes these files).
#[test]
fn the_two_http_replies_match_their_committed_golden_files_byte_for_byte() {
    check("pair-start-response.json", &start_response());
    check("pair-poll-approved.json", &approved(Some(PIN)));
    check("pair-poll-approved-no-pin.json", &approved(None));
}

// Bites: a reply type that does not read back (a field that serialises but cannot be decoded).
#[test]
fn the_golden_http_replies_decode_as_the_daemons_own_types_and_reencode_identically() {
    let start: PairStartResponse = serde_json::from_str(&read("pair-start-response.json")).unwrap();
    assert_eq!(start, start_response());
    assert_eq!(rendered(&start), read("pair-start-response.json"));

    let with_pin: PollApproved = serde_json::from_str(&read("pair-poll-approved.json")).unwrap();
    assert_eq!(with_pin, approved(Some(PIN)));
    assert_eq!(rendered(&with_pin), read("pair-poll-approved.json"));

    let without: PollApproved =
        serde_json::from_str(&read("pair-poll-approved-no-pin.json")).unwrap();
    assert_eq!(without, approved(None));
    assert_eq!(rendered(&without), read("pair-poll-approved-no-pin.json"));
}

// Bites: the contract's own arithmetic drifting from the fixtures (a code that is not six
// digits, a secret that is not 32 bytes), which would teach the tvOS app a wrong shape.
#[test]
fn the_golden_values_have_the_shapes_the_wire_contract_names() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let start: Value = serde_json::from_str(&read("pair-start-response.json")).unwrap();
    let code = start["code"].as_str().unwrap();
    assert!(code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()));
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(start["poll_secret"].as_str().unwrap())
            .unwrap()
            .len(),
        32
    );
    assert!(start["expires_at_ms"].is_i64());
    let done: Value = serde_json::from_str(&read("pair-poll-approved.json")).unwrap();
    assert_eq!(done["state"], "approved");
    assert!(done["primary"]["port"].is_u64());
    assert!(done["primary"]["addresses"].is_array());
    assert!(done["pin"].as_str().unwrap().starts_with("sha256/"));
    // The pin is information only and absent when this primary has no TLS key.
    let bare: Value = serde_json::from_str(&read("pair-poll-approved-no-pin.json")).unwrap();
    assert!(bare.get("pin").is_none(), "{bare}");
}

// ── what the approver sends ───────────────────────────────────────────────────

fn client_fixtures() -> Vec<(&'static str, ClientMsg)> {
    vec![
        (
            "client-device-tv-requests.json",
            ClientMsg::DeviceTvRequests {
                request_id: "req-1".into(),
            },
        ),
        (
            "client-device-tv-approve.json",
            ClientMsg::DeviceTvApprove {
                request_id: "req-2".into(),
                code: CODE.into(),
            },
        ),
        (
            "client-device-tv-deny.json",
            ClientMsg::DeviceTvDeny {
                request_id: "req-3".into(),
                code: CODE.into(),
            },
        ),
    ]
}

// Bites: a renamed verb or field (the Mac app sends these bytes).
#[test]
fn every_client_frame_matches_its_committed_golden_file_byte_for_byte() {
    for (name, msg) in client_fixtures() {
        check(name, &msg);
    }
}

// Bites: a verb the daemon cannot read back from what the golden says the app sends.
#[test]
fn the_golden_client_frames_decode_as_the_daemons_own_messages_and_reencode_identically() {
    for (name, want) in client_fixtures() {
        let text = read(name);
        let msg: ClientMsg = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name} does not decode as a ClientMsg: {e}"));
        assert_eq!(
            rendered(&msg),
            text,
            "{name} does not re-encode identically"
        );
        assert_eq!(
            serde_json::to_value(&msg).unwrap(),
            serde_json::to_value(&want).unwrap(),
            "{name}"
        );
    }
}

// ── what the approver reads, from a real hub ──────────────────────────────────

struct World {
    _dir: TempDir,
    registry_path: PathBuf,
    hub: Arc<DeviceHub>,
}

fn world() -> World {
    let dir = TempDir::new().unwrap();
    let registry_path = dir.path().join("devices.json");
    let registry = Arc::new(DeviceRegistry::load(&registry_path).unwrap());
    let hub = DeviceHub::new(registry, Duration::from_secs(300), "127.0.0.1".into(), 8443);
    World {
        _dir: dir,
        registry_path,
        hub,
    }
}

/// Send `msg` as a local admin client and read the one reply.
fn ask(w: &World, msg: &ClientMsg) -> ServerMsg {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handled = w
        .hub
        .dispatch(msg, PeerTrust::LocalOther, None, "conn-golden", &tx);
    assert_eq!(handled, Dispatched::Handled, "{msg:?}");
    rx.try_recv().expect("the hub answered")
}

fn now_wall_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The frames the daemon sends for a request, a listing, a decision of each
/// kind and a refusal of each kind, with the wall-clock time and the random ids
/// replaced by placeholders once their shape has been checked.
async fn server_fixtures() -> Vec<(&'static str, ServerMsg)> {
    let w = world();
    let mut out = Vec::new();

    // Nothing open: the empty listing, and an approval with nothing to approve.
    let empty = ask(
        &w,
        &ClientMsg::DeviceTvRequests {
            request_id: "req-1".into(),
        },
    );
    out.push(("frame-device-tv-requests-resp-empty.json", empty));
    let nothing = ask(
        &w,
        &ClientMsg::DeviceTvApprove {
            request_id: "req-2".into(),
            code: CODE.into(),
        },
    );
    out.push(("frame-device-tv-approve-resp-not-found.json", nothing));

    // One open: the listing.
    let first = w.hub.tv_pair_start("Living Room").expect("a request opens");
    assert!(first.pairing_id.starts_with("pair_"), "{first:?}");
    let mut listing = ask(
        &w,
        &ClientMsg::DeviceTvRequests {
            request_id: "req-3".into(),
        },
    );
    if let ServerMsg::DeviceTvRequestsResp { requests, .. } = &mut listing {
        assert_eq!(requests.len(), 1);
        let left = requests[0].expires_at_ms - now_wall_ms();
        assert!(
            (290_000..=301_000).contains(&left),
            "five minutes left: {left}"
        );
        assert_eq!(requests[0].pairing_id, first.pairing_id);
        requests[0].pairing_id = REQUEST_ID.into();
        requests[0].expires_at_ms = EXPIRES_AT_MS;
    } else {
        panic!("{listing:?}");
    }
    out.push(("frame-device-tv-requests-resp.json", listing));

    // A wrong code against it.
    let wrong = if first.code == "000000" {
        "000001"
    } else {
        "000000"
    };
    let refused = ask(
        &w,
        &ClientMsg::DeviceTvApprove {
            request_id: "req-4".into(),
            code: wrong.into(),
        },
    );
    out.push(("frame-device-tv-approve-resp-wrong-code.json", refused));

    // Approved.
    let mut approved = ask(
        &w,
        &ClientMsg::DeviceTvApprove {
            request_id: "req-5".into(),
            code: first.code.clone(),
        },
    );
    if let ServerMsg::DeviceTvApproveResp { device_id, ok, .. } = &mut approved {
        assert!(*ok);
        assert!(
            device_id
                .as_deref()
                .is_some_and(|d| d.starts_with("dev_") && d.len() == "dev_".len() + 12),
            "{device_id:?}"
        );
        *device_id = Some(DEVICE_ID.into());
    } else {
        panic!("{approved:?}");
    }
    out.push(("frame-device-tv-approve-resp-approved.json", approved));

    // Denied.
    let second = w.hub.tv_pair_start("Living Room").expect("a request opens");
    let denied = ask(
        &w,
        &ClientMsg::DeviceTvDeny {
            request_id: "req-6".into(),
            code: second.code.clone(),
        },
    );
    out.push(("frame-device-tv-approve-resp-denied.json", denied));

    // The right code, but the new device's record cannot be saved (a directory where the
    // registry file goes): nothing is approved and the request stays open.
    let third = w.hub.tv_pair_start("Living Room").expect("a request opens");
    let _ = std::fs::remove_file(&w.registry_path);
    std::fs::create_dir(&w.registry_path).expect("a directory where the registry file goes");
    let unsaved = ask(
        &w,
        &ClientMsg::DeviceTvApprove {
            request_id: "req-7".into(),
            code: third.code.clone(),
        },
    );
    std::fs::remove_dir(&w.registry_path).unwrap();
    out.push(("frame-device-tv-approve-resp-save-failed.json", unsaved));

    // Hand-written: the broadcast has no code path without a connected client.
    out.push((
        "frame-device-tv-requests-changed.json",
        ServerMsg::DeviceTvRequestsChanged {},
    ));
    out
}

// Bites: a renamed or retyped field of any frame the Mac app and the CLI decode, or a
// code or a secret appearing in one.
#[tokio::test]
async fn every_daemon_frame_matches_its_committed_golden_file_byte_for_byte() {
    for (name, msg) in server_fixtures().await {
        check(name, &msg);
    }
}

// Bites: a frame that does not read back.
#[tokio::test]
async fn the_golden_daemon_frames_decode_as_the_daemons_own_messages_and_reencode_identically() {
    for (name, _) in server_fixtures().await {
        let text = read(name);
        let msg: ServerMsg = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name} does not decode as a ServerMsg: {e}"));
        assert_eq!(
            rendered(&msg),
            text,
            "{name} does not re-encode identically"
        );
    }
}

// Bites: a code or a poll secret leaking into any frame an approver is sent.
#[tokio::test]
async fn no_golden_daemon_frame_carries_the_poll_secret_and_only_the_decisions_name_a_device() {
    for (name, _) in server_fixtures().await {
        let text = read(name);
        assert!(!text.contains(POLL_SECRET), "{name}");
        assert!(!text.contains(TOKEN), "{name}");
        let frame: Value = serde_json::from_str(&text).unwrap();
        if name.contains("requests-resp") {
            // The listing: ids, names and times, never a code.
            assert!(!text.contains("code"), "{name}: {text}");
        }
        if name.ends_with("approved.json") {
            assert_eq!(frame["ok"], true, "{name}");
            assert_eq!(frame["device_id"], DEVICE_ID, "{name}");
        } else if name.contains("approve-resp") {
            assert!(frame.get("device_id").is_none(), "{name}: {text}");
        }
    }
}

// ── the real daemon agrees with the files ─────────────────────────────────────

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn kind_of_value(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

// Bites: the daemon's HTTP handlers building their replies another way than the types the
// goldens are written from (an extra, renamed or retyped field the tvOS app would not decode).
#[tokio::test]
async fn a_real_daemons_replies_carry_exactly_the_fields_and_types_of_the_golden_files() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![Topic::Devices], false).await;

    let resp = exchange(
        rig.ws_port,
        &post(
            "/v1/tv/pair/start",
            None,
            &json!({ "name": "Living Room" }).to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let real: Value = resp.json();
    let golden: Value = serde_json::from_str(&read("pair-start-response.json")).unwrap();
    assert_eq!(keys(&real), keys(&golden));
    for k in keys(&golden) {
        assert_eq!(kind_of_value(&real[&k]), kind_of_value(&golden[&k]), "{k}");
    }
    // The real reply decodes as the type.
    let decoded: PairStartResponse = serde_json::from_value(real.clone()).unwrap();

    let rid = request_id();
    admin
        .send(&ClientMsg::DeviceTvApprove {
            request_id: rid.clone(),
            code: decoded.code.clone(),
        })
        .await;
    admin
        .next_matching("the approval", |m| {
            matches!(m, ServerMsg::DeviceTvApproveResp { request_id, ok: true, .. } if *request_id == rid)
        })
        .await;
    let body = json!({ "request_id": decoded.request_id, "poll_secret": decoded.poll_secret });
    let resp = exchange(
        rig.ws_port,
        &post("/v1/tv/pair/poll", None, &body.to_string()),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let real: Value = resp.json();
    let polled: PollApproved = serde_json::from_value(real.clone()).unwrap();
    assert_eq!(polled.state, "approved");

    // The golden without a pin is this rig's shape (no TLS key); with one, `pin` is added.
    let golden: Value = serde_json::from_str(&read("pair-poll-approved-no-pin.json")).unwrap();
    assert_eq!(keys(&real), keys(&golden));
    for k in keys(&golden) {
        assert_eq!(kind_of_value(&real[&k]), kind_of_value(&golden[&k]), "{k}");
    }
    assert_eq!(keys(&real["primary"]), keys(&golden["primary"]));
    for k in keys(&golden["primary"]) {
        assert_eq!(
            kind_of_value(&real["primary"][&k]),
            kind_of_value(&golden["primary"][&k]),
            "primary.{k}"
        );
    }
    let with_pin: Value = serde_json::from_str(&read("pair-poll-approved.json")).unwrap();
    let mut with_pin_keys = keys(&with_pin);
    with_pin_keys.retain(|k| k != "pin");
    assert_eq!(
        keys(&real),
        with_pin_keys,
        "the pinned golden is the real one plus `pin`"
    );
}

// ── the wall: what the TV decodes ─────────────────────────────────────────────

const TILE_SALT: &[u8] = b"placeholder-tile-salt-for-goldens";

fn golden_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap()
}

/// A frame as the daemon's own `ServerMsg` writes it.
fn frame(v: Value) -> Value {
    let msg: ServerMsg = serde_json::from_value(v).expect("a real ServerMsg frame");
    serde_json::to_value(&msg).expect("serialise a ServerMsg")
}

fn on(mut v: Value, host: Option<&str>) -> Value {
    if let Some(h) = host {
        v["host"] = json!(h);
    }
    v
}

fn session(tag: &str, state: &str, problem: Option<&str>) -> Value {
    let mut s = json!({
        "tag": tag, "agent_name": "cody", "view_name": "View", "session_id": null,
        "alive": true, "remote_control": false, "state": state,
    });
    if let Some(p) = problem {
        s["last_problem"] = json!(p);
    }
    s
}

fn meta(tag: &str, agent: &str, project: &str) -> Value {
    json!({
        "tag": tag, "agent_name": agent, "display_name": format!("{agent} in {project}"),
        "project_name": project, "org": "Personal", "is_built_in": false,
    })
}

/// Four hosts, placeholders all: `host-a` is the primary, `host-b` and `host-c`
/// are connected, `host-d` is registered and offline (its last frames are still
/// in the view and must not show).
fn wall_view() -> Vec<Value> {
    let mut with_text = meta("tag-c1", "cody", "Project Five");
    with_text["label"] = json!("PORT-12");
    with_text["session_summary"] = json!("Port the importer to the new queue");
    let mut held = json!({"id": "job-a2", "state": "awaiting", "title": "Review the migration",
                          "activity": "gate_hold", "paused_at": "2026-12-14T09:00:00Z"});
    held["status_line"] = json!("held: review gate since 09:00");
    let mut failed = json!({"id": "job-b1", "state": "failed", "title": "Build the exporter",
                            "finished_at": "2026-12-14T08:30:00Z"});
    failed["status_line"] = json!("failed: a gate did not pass");
    vec![
        frame(json!({"type": "hosts", "hosts": [
            {"name": "host-b", "egress": "personal",
             "connected_since": "2026-12-14T07:00:00Z", "last_seen": "2026-12-14T11:59:00Z"},
            {"name": "host-c", "egress": "personal",
             "connected_since": "2026-12-14T07:00:00Z", "last_seen": "2026-12-14T11:59:00Z"},
        ]})),
        // host-a, the primary: one focus blocked on an approval, one working.
        frame(json!({"type": "focus_list_resp", "focuses": [
            meta("tag-a1", "cody", "Project One"), meta("tag-a2", "claudia", "Project Two"),
        ]})),
        frame(json!({"type": "session_list_resp", "sessions": [
            session("tag-a1", "idle", None), session("tag-a2", "mid_turn", None),
        ]})),
        frame(json!({"type": "approval_pending", "tag": "tag-a1", "count": 1})),
        frame(json!({"type": "mother_jobs", "jobs": [
            {"id": "job-a1", "state": "running", "title": "Import the fixtures"}, held,
        ]})),
        // host-b: a crashed session, a decision waiting, a failed job.
        on(
            frame(json!({"type": "focus_list_resp", "focuses": [
                meta("tag-b1", "cody", "Project Three"), meta("tag-b2", "cody", "Project Four"),
            ]})),
            Some("host-b"),
        ),
        on(
            frame(json!({"type": "session_list_resp", "sessions": [
                session("tag-b1", "crashed", Some("crashed")), session("tag-b2", "idle", None),
            ]})),
            Some("host-b"),
        ),
        on(
            frame(
                json!({"type": "decision_request", "tag": "tag-b2", "request_id": "req-b1",
                         "prompt": "Which one?",
                         "choices": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}]}),
            ),
            Some("host-b"),
        ),
        on(
            frame(json!({"type": "mother_jobs", "jobs": [failed]})),
            Some("host-b"),
        ),
        // host-c: a focus with a label and a summary that needs the operator (tracker), a
        // session whose message is held for a sign-in, a running job.
        on(
            frame(json!({"type": "focus_list_resp", "focuses": [
                with_text, meta("tag-c2", "cody", "Project Six"),
            ]})),
            Some("host-c"),
        ),
        on(
            frame(json!({"type": "session_list_resp", "sessions": [
                session("tag-c1", "mid_turn", None), session("tag-c2", "idle", Some("login_hold")),
            ]})),
            Some("host-c"),
        ),
        on(
            frame(
                json!({"type": "tracker_summary", "tag": "tag-c1", "has_tracker": true,
                         "counts": {"todo": 0, "in_progress": 1, "blocked": 0,
                                    "needs_you": 1, "done": 2}}),
            ),
            Some("host-c"),
        ),
        on(
            frame(json!({"type": "mother_jobs", "jobs": [
                {"id": "job-c1", "state": "running", "title": "Index the docs"},
            ]})),
            Some("host-c"),
        ),
        // host-d is offline: what it last said must not count or show.
        on(
            frame(json!({"type": "approval_pending", "tag": "tag-d1", "count": 2})),
            Some("host-d"),
        ),
    ]
}

fn wall_states() -> HostStates {
    let seen = |h: &str, t: DateTime<Utc>| SatelliteState {
        host: h.to_string(),
        last_seen: Some(t),
    };
    HostStates {
        primary: "host-a".to_string(),
        satellites: vec![
            seen(
                "host-b",
                Utc.with_ymd_and_hms(2026, 12, 14, 11, 30, 0).unwrap(),
            ),
            seen(
                "host-c",
                Utc.with_ymd_and_hms(2026, 12, 14, 11, 45, 0).unwrap(),
            ),
            seen(
                "host-d",
                Utc.with_ymd_and_hms(2026, 12, 14, 10, 15, 0).unwrap(),
            ),
        ],
        names_hosts: vec!["host-b".to_string()],
        ..Default::default()
    }
}

fn golden_wall(hosts: &[(&str, Level)], focuses: &[(&str, Level)], privacy: bool) -> TvWall {
    let profile = TvProfile {
        hosts: hosts.iter().map(|(h, l)| (h.to_string(), *l)).collect(),
        focuses: focuses.iter().map(|(h, l)| (h.to_string(), *l)).collect(),
    };
    tv_wall::build(
        &wall_view(),
        &wall_states(),
        &profile,
        privacy,
        TILE_SALT,
        golden_now(),
    )
}

/// Names for the primary and `host-b`, counts for `host-c`, one focus of it raised to
/// details by the TV's profile, and `host-d` offline.
fn names_wall() -> TvWall {
    golden_wall(&[], &[("host-c/tag-c1", Level::Details)], false)
}

fn wall_fixtures() -> Vec<(&'static str, TvWall)> {
    vec![
        ("wall-names.json", names_wall()),
        (
            "wall-counts.json",
            golden_wall(
                &[("host-a", Level::Counts), ("host-b", Level::Counts)],
                &[],
                false,
            ),
        ),
        (
            "wall-privacy.json",
            golden_wall(&[], &[("host-c/tag-c1", Level::Details)], true),
        ),
        (
            "wall-details.json",
            golden_wall(
                &[("host-b", Level::Details)],
                &[("host-c/tag-c1", Level::Details)],
                false,
            ),
        ),
    ]
}

fn unchanged_fixture() -> Unchanged {
    Unchanged {
        v: 1,
        rev: names_wall().rev,
        as_of_ms: golden_now().timestamp_millis(),
        unchanged: true,
    }
}

// Bites: a renamed, added, removed or retyped field of the wall, a tile id, rev or level
// that changes with no intent (the tvOS app decodes these files).
#[test]
fn the_wall_answers_match_their_committed_golden_files_byte_for_byte() {
    for (name, wall) in wall_fixtures() {
        check(name, &wall);
    }
    check("wall-unchanged.json", &unchanged_fixture());
}

// Bites: a wall type that does not read back, or a rev that is not the one rev_of derives.
#[test]
fn the_golden_walls_decode_as_the_daemons_own_types_and_reencode_identically() {
    for (name, want) in wall_fixtures() {
        let text = read(name);
        let got: TvWall = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name} does not decode as a TvWall: {e}"));
        assert_eq!(
            rendered(&got),
            text,
            "{name} does not re-encode identically"
        );
        assert_eq!(got, want, "{name}");
        assert_eq!(
            tv_wall::rev_of(&got),
            got.rev,
            "{name}: its rev is not the rev of its content"
        );
        assert_eq!(got.as_of_ms, golden_now().timestamp_millis(), "{name}");
    }
    let text = read("wall-unchanged.json");
    let got: Unchanged = serde_json::from_str(&text).expect("an Unchanged");
    assert_eq!(rendered(&got), text);
    assert_eq!(got, unchanged_fixture());
    assert_eq!(
        got.rev,
        names_wall().rev,
        "unchanged says the names wall's rev"
    );
}

/// Keys an object must have, and keys it may have.
struct Shape {
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

const ROOT: Shape = Shape {
    required: &[
        "v", "rev", "as_of_ms", "privacy", "summary", "hosts", "mother",
    ],
    optional: &[],
};
const SUMMARY: Shape = Shape {
    required: &["state", "now", "waiting"],
    optional: &[],
};
const HOST: Shape = Shape {
    required: &["host", "level", "primary", "online", "dot", "counts"],
    optional: &["offline_since_ms", "tiles", "more"],
};
const COUNTS: Shape = Shape {
    required: &["blocked", "problem", "waiting", "working", "idle"],
    optional: &[],
};
const TILE: Shape = Shape {
    required: &[
        "id",
        "section",
        "state",
        "name",
        "waiting_items",
        "focus_level",
    ],
    optional: &["problem", "since_ms", "label", "summary"],
};
const WAITING_ITEMS: Shape = Shape {
    required: &["approvals", "decisions", "tracker"],
    optional: &[],
};
const MOTHER: Shape = Shape {
    required: &["running", "awaiting", "failed"],
    optional: &["jobs"],
};
const JOB: Shape = Shape {
    required: &["id", "host", "state"],
    optional: &["name", "status_line"],
};

fn on_shape(v: &Value, what: &str, shape: &Shape, seen: &mut std::collections::BTreeSet<String>) {
    for key in shape.required {
        assert!(v.get(*key).is_some(), "{what} lacks `{key}`: {v}");
    }
    for key in keys(v) {
        assert!(
            shape.required.contains(&key.as_str()) || shape.optional.contains(&key.as_str()),
            "{what} has a key T5 does not name: `{key}`: {v}"
        );
        seen.insert(format!("{what}.{key}"));
    }
}

fn one_of(v: &Value, what: &str, allowed: &[&str]) {
    let s = v
        .as_str()
        .unwrap_or_else(|| panic!("{what} is not a string: {v}"));
    assert!(
        allowed.contains(&s),
        "{what} = {s:?} is not one of {allowed:?}"
    );
}

// Bites: a key in any golden wall that T5 does not list (or a T5 key retyped to something the
// closed sets do not allow), or a golden set that no longer shows an optional key the TV
// must be able to decode (offline_since_ms, tiles, problem, label, summary, jobs, name,
// status_line). Since T5 was written the tile's `jobs` became `tracker`, `since_ms` is optional
// and absent for a focus, and `last_activity_ms` and `progress` are gone; the shapes here are
// the contract and the doc follows them.
#[test]
fn the_golden_walls_have_exactly_the_t5_keys_and_closed_values() {
    let mut seen = std::collections::BTreeSet::new();
    for (name, _) in wall_fixtures() {
        let wall: Value = serde_json::from_str(&read(name)).unwrap();
        on_shape(&wall, "wall", &ROOT, &mut seen);
        assert_eq!(wall["v"], 1);
        assert!(wall["rev"].as_str().is_some_and(|r| r.len() == 16));
        assert!(wall["privacy"].is_boolean());
        on_shape(&wall["summary"], "summary", &SUMMARY, &mut seen);
        one_of(
            &wall["summary"]["state"],
            "summary.state",
            &["red", "amber", "green"],
        );
        on_shape(&wall["mother"], "mother", &MOTHER, &mut seen);
        for job in wall["mother"]["jobs"].as_array().into_iter().flatten() {
            on_shape(job, "job", &JOB, &mut seen);
            one_of(
                &job["state"],
                "job.state",
                &["running", "awaiting", "failed"],
            );
            assert_eq!(job["id"].as_str().unwrap().len(), 16, "{job}");
        }
        for host in wall["hosts"].as_array().unwrap() {
            on_shape(host, "host", &HOST, &mut seen);
            one_of(
                &host["level"],
                "host.level",
                &["counts", "names", "details"],
            );
            one_of(&host["dot"], "host.dot", &["red", "amber", "green", "grey"]);
            on_shape(&host["counts"], "counts", &COUNTS, &mut seen);
            for tile in host["tiles"].as_array().into_iter().flatten() {
                on_shape(tile, "tile", &TILE, &mut seen);
                one_of(
                    &tile["section"],
                    "tile.section",
                    &["now", "waiting", "working"],
                );
                one_of(
                    &tile["state"],
                    "tile.state",
                    &["blocked", "problem", "waiting", "working"],
                );
                if let Some(p) = tile.get("problem") {
                    one_of(
                        p,
                        "tile.problem",
                        &["crashed", "errored", "held", "no_reply"],
                    );
                }
                one_of(
                    &tile["focus_level"],
                    "tile.focus_level",
                    &["counts", "names", "details"],
                );
                on_shape(
                    &tile["waiting_items"],
                    "waiting_items",
                    &WAITING_ITEMS,
                    &mut seen,
                );
                assert_eq!(tile["id"].as_str().unwrap().len(), 16, "{tile}");
            }
        }
    }
    for must_show in [
        "host.offline_since_ms",
        "host.tiles",
        "tile.problem",
        "tile.label",
        "tile.summary",
        "mother.jobs",
        "job.name",
        "job.status_line",
    ] {
        assert!(
            seen.contains(must_show),
            "no golden wall shows `{must_show}`"
        );
    }
    // `more` needs more than fifty tiles, and a focus tile has no time: neither is written.
    assert!(!seen.contains("tile.since_ms"));
}

// Bites: any word a level withholds, a raw tag or a raw job id in a golden wall (the files
// are what the tvOS app is built against, so a leak here teaches it to expect one).
#[test]
fn the_golden_walls_carry_only_the_words_their_levels_allow_and_no_tag_or_job_id() {
    for (name, _) in wall_fixtures() {
        let text = read(name);
        for never in [
            "tag-a",
            "tag-b",
            "tag-c",
            "tag-d",
            "job-a",
            "job-b",
            "job-c",
            "req-b1",
            "Which one?",
        ] {
            assert!(!text.contains(never), "{name} carries {never}");
        }
    }
    for name in ["wall-counts.json", "wall-privacy.json"] {
        let text = read(name);
        let wall: Value = serde_json::from_str(&text).unwrap();
        for host in wall["hosts"].as_array().unwrap() {
            assert_eq!(host["level"], "counts", "{name}: {host}");
            assert!(host.get("tiles").is_none(), "{name}: {host}");
        }
        assert!(
            wall["mother"].get("jobs").is_none() || wall["mother"]["jobs"] == json!([]),
            "{name}"
        );
        for word in [
            "Project",
            "Cody",
            "Claudia",
            "PORT-12",
            "Port the importer",
            "Import the",
            "Review the",
            "Build the",
            "Index the",
            "held:",
            "failed:",
        ] {
            assert!(!text.contains(word), "{name} carries {word}");
        }
    }
    let privacy: Value = serde_json::from_str(&read("wall-privacy.json")).unwrap();
    assert_eq!(privacy["privacy"], true);
    let counts: Value = serde_json::from_str(&read("wall-counts.json")).unwrap();
    assert_eq!(counts["privacy"], false);
    // Privacy hides words, not trouble: the same colour and counts as the names wall.
    let names: Value = serde_json::from_str(&read("wall-names.json")).unwrap();
    assert_eq!(privacy["summary"], names["summary"]);
    assert_eq!(privacy["mother"]["awaiting"], names["mother"]["awaiting"]);
    // The offline host is a grey column that counts nothing, in every golden.
    for (name, _) in wall_fixtures() {
        let wall: Value = serde_json::from_str(&read(name)).unwrap();
        let d = wall["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["host"] == "host-d")
            .unwrap_or_else(|| panic!("{name}: no host-d column"));
        assert_eq!(
            (&d["online"], &d["dot"]),
            (&json!(false), &json!("grey")),
            "{name}"
        );
        assert_eq!(d["counts"]["blocked"], 0, "{name}");
        assert!(d.get("tiles").is_none(), "{name}");
    }
}

// Bites: the names golden no longer showing what each level does (the primary and host-b
// named, host-c counts with one raised focus), and the details golden no longer adding the
// status line.
#[test]
fn the_golden_walls_show_each_level_doing_what_t6_says() {
    let names: Value = serde_json::from_str(&read("wall-names.json")).unwrap();
    let level = |w: &Value, h: &str| {
        w["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["host"] == h)
            .unwrap_or_else(|| panic!("no {h}"))
            .clone()
    };
    assert_eq!(names["hosts"][0]["host"], "host-a");
    assert_eq!(names["hosts"][0]["primary"], true);
    assert_eq!(level(&names, "host-a")["level"], "names");
    assert_eq!(level(&names, "host-b")["level"], "names");
    let c = level(&names, "host-c");
    assert_eq!(c["level"], "counts");
    assert_eq!(
        c["tiles"].as_array().unwrap().len(),
        1,
        "only the raised focus: {c}"
    );
    assert_eq!(c["tiles"][0]["focus_level"], "details");
    assert_eq!(c["tiles"][0]["label"], "PORT-12");
    assert_eq!(names["summary"]["state"], "red");
    let details: Value = serde_json::from_str(&read("wall-details.json")).unwrap();
    let rows = details["mother"]["jobs"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|j| j["status_line"] == "failed: a gate did not pass"),
        "{details}"
    );
    assert!(
        names["mother"]["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j.get("status_line").is_none()),
        "a status line is Details only"
    );
}

// Bites: the daemon's route building its answer another way than the types the goldens are
// written from (an extra, renamed or retyped field the tvOS app would not decode), or an
// `unchanged` that is not the `Unchanged` type.
#[tokio::test]
async fn a_real_daemons_wall_carries_exactly_the_fields_and_types_of_the_golden_files() {
    let rig = Rig::new().await;
    let tv = rig
        .registry
        .redeem("Living Room", DeviceKind::AppleTv, None, None)
        .expect("an Apple TV record");
    let resp = exchange(rig.ws_port, &post("/v1/tv/wall", Some(&tv.token), "{}")).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let real: Value = resp.json();
    let decoded: TvWall = serde_json::from_value(real.clone()).expect("the answer is a TvWall");
    assert_eq!(tv_wall::rev_of(&decoded), decoded.rev);

    let golden: Value = serde_json::from_str(&read("wall-names.json")).unwrap();
    assert_eq!(keys(&real), keys(&golden));
    for k in keys(&golden) {
        assert_eq!(kind_of_value(&real[&k]), kind_of_value(&golden[&k]), "{k}");
    }
    assert_eq!(keys(&real["summary"]), keys(&golden["summary"]));
    for k in ["running", "awaiting", "failed"] {
        assert_eq!(
            kind_of_value(&real["mother"][k]),
            kind_of_value(&golden["mother"][k]),
            "mother.{k}"
        );
    }
    // The primary has no focus here, but its column is the golden primary's shape.
    let real_primary = &real["hosts"][0];
    let golden_primary = &golden["hosts"][0];
    assert_eq!(keys(real_primary), keys(golden_primary));
    for k in keys(golden_primary) {
        assert_eq!(
            kind_of_value(&real_primary[&k]),
            kind_of_value(&golden_primary[&k]),
            "hosts[0].{k}"
        );
    }
    assert_eq!(
        keys(&real_primary["counts"]),
        keys(&golden_primary["counts"])
    );

    // And its `unchanged` is the golden's shape.
    tokio::time::sleep(Duration::from_millis(650)).await;
    let body = json!({ "after": real["rev"] });
    let resp = exchange(
        rig.ws_port,
        &post("/v1/tv/wall", Some(&tv.token), &body.to_string()),
    )
    .await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let same: Value = resp.json();
    let unchanged: Unchanged = serde_json::from_value(same.clone()).expect("an Unchanged");
    assert!(unchanged.unchanged);
    let golden_unchanged: Value = serde_json::from_str(&read("wall-unchanged.json")).unwrap();
    assert_eq!(keys(&same), keys(&golden_unchanged));
    for k in keys(&golden_unchanged) {
        assert_eq!(
            kind_of_value(&same[&k]),
            kind_of_value(&golden_unchanged[&k]),
            "{k}"
        );
    }
}
