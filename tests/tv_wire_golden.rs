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
//! Placeholders only: nothing here is a real host, token, secret or key.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use nostromo::ipc::device_hub::{DeviceHub, Dispatched};
use nostromo::ipc::devices::DeviceRegistry;
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};
use nostromo::ipc::tv_http::{PairStartResponse, PollApproved, PrimaryInfo};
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
    hub: Arc<DeviceHub>,
}

fn world() -> World {
    let dir = TempDir::new().unwrap();
    let registry = Arc::new(DeviceRegistry::load(dir.path().join("devices.json")).unwrap());
    let hub = DeviceHub::new(registry, Duration::from_secs(300), "127.0.0.1".into(), 8443);
    World { _dir: dir, hub }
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
